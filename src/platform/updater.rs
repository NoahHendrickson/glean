//! Installing an update: download and verify the new `glean.exe`, swap it
//! in for the running one, start it, and exit.
//!
//! Everything here touches only glean's own files, in the folder the
//! running exe is in, as the current user. Nothing is elevated: if that
//! folder isn't writable, the update stops with a message saying so.
//!
//! The swap, run on the UI thread after the app has stopped capture:
//! 1. `glean.exe` is renamed to `glean.exe.old` (Windows lets a running
//!    exe be renamed, though not deleted or overwritten);
//! 2. the verified `glean.exe.new` is renamed to `glean.exe`;
//! 3. the new exe is started with `--after-update`, which makes it wait for
//!    this process to exit instead of quitting as a second instance;
//! 4. this process exits. The new one deletes `glean.exe.old` on startup.
//!
//! If a step fails, the renames are undone and the old version keeps
//! running.
//!
//! The checks and the download run on worker threads; their results go
//! back to the tray window as posted messages, like saved clips do.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};

use super::http;
use crate::update::{self, AFTER_UPDATE_ARG, CURRENT_VERSION, MAX_EXE_BYTES, MAX_FEED_BYTES, PUBLIC_KEY, Release};

/// How long the feed and the exe may take to download, start to finish.
const FEED_DEADLINE: Duration = Duration::from_secs(60);
const EXE_DEADLINE: Duration = Duration::from_secs(10 * 60);

/// How long the old version watches the new one after starting it. If the
/// new one exits in this time, it couldn't start, and the update is undone.
const LAUNCH_WATCH: Duration = Duration::from_millis(1500);

/// The files involved, all in the running exe's folder.
#[derive(Clone, Debug)]
pub struct Paths {
    pub dir: PathBuf,
    /// The running exe, normally `glean.exe`.
    pub exe: PathBuf,
    /// The verified download, `glean.exe.new`.
    pub new: PathBuf,
    /// The previous version, `glean.exe.old`, during and after the swap.
    pub old: PathBuf,
}

impl Paths {
    pub fn current() -> Result<Self> {
        let exe = std::env::current_exe().context("finding glean.exe")?;
        let dir = exe.parent().context("finding glean's folder")?.to_path_buf();
        let name = exe.file_name().context("finding glean.exe's name")?.to_string_lossy().into_owned();
        Ok(Self { new: dir.join(format!("{name}.new")), old: dir.join(format!("{name}.old")), exe, dir })
    }

    /// Whether this account can create and rename files in glean's folder.
    /// The message says what to do instead, since glean never elevates.
    pub fn check_writable(&self) -> Result<()> {
        let probe = self.dir.join("glean.update-probe.tmp");
        let result = fs::OpenOptions::new().write(true).create(true).truncate(true).open(&probe);
        match result {
            Ok(f) => {
                drop(f);
                let _ = fs::remove_file(&probe);
                Ok(())
            }
            Err(e) => {
                log::warn!("update: {} is not writable: {e}", self.dir.display());
                // Lines after the first are shown under the status line.
                Err(anyhow!(
                    "glean's folder isn't writable by your account\nglean.exe is in {}, which your account can't change, and glean never asks for admin rights.\nMove glean.exe to a folder you own, such as C:\\Tools\\glean, or download the new version from GitHub.",
                    self.dir.display()
                ))
            }
        }
    }
}

/// Reads `latest.json` and returns the release if it is newer than this
/// build. Runs on a worker thread.
pub fn check() -> Result<Option<Release>> {
    let json = http::get(update::FEED_URL, MAX_FEED_BYTES, FEED_DEADLINE).map_err(|e| {
        // The "latest release" link 404s until a release is published.
        match e.downcast_ref::<http::HttpStatus>() {
            Some(http::HttpStatus(404)) => anyhow!("no release is published on GitHub yet"),
            _ => e,
        }
    })?;
    let release = update::check(&json, CURRENT_VERSION)?;
    match &release {
        Some(r) => log::info!("update: {} is available (running {CURRENT_VERSION})", r.version),
        None => log::info!("update: up to date ({CURRENT_VERSION})"),
    }
    Ok(release)
}

/// Puts a verified copy of `release` at `paths.new`. Runs on a worker
/// thread.
///
/// The download is verified in memory before it is written, so an
/// unverified exe never sits on disk. A verified `.new` left by an earlier
/// attempt (one that waited for a recording to end, say) is reused after
/// verifying it again.
pub fn download(release: &Release, paths: &Paths) -> Result<()> {
    if let Ok(meta) = fs::metadata(&paths.new)
        && meta.len() <= MAX_EXE_BYTES as u64
        && let Ok(bytes) = fs::read(&paths.new)
        && update::verify(&bytes, release, CURRENT_VERSION, PUBLIC_KEY).is_ok()
    {
        log::info!("update: reusing the verified download at {}", paths.new.display());
        return Ok(());
    }
    log::info!("update: downloading {} from {}", release.version, release.url);
    let bytes = http::get(&release.url, MAX_EXE_BYTES, EXE_DEADLINE)?;
    update::verify(&bytes, release, CURRENT_VERSION, PUBLIC_KEY).inspect_err(|e| log::error!("update: verification failed: {e:#}"))?;
    log::info!("update: {} bytes verified (minisign, SHA-256 {}, version {})", bytes.len(), release.sha256, release.version);
    write_synced(&paths.new, &bytes).with_context(|| format!("saving {}", paths.new.display()))?;
    log::info!("update: saved {}", paths.new.display());
    Ok(())
}

fn write_synced(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let result = (|| {
        let mut f = fs::File::create(path)?;
        f.write_all(bytes)?;
        f.sync_all()
    })();
    if result.is_err() {
        let _ = fs::remove_file(path);
    }
    result
}

/// Swaps the verified `.new` in for the running exe and starts it. On
/// success the caller exits; on failure everything is put back and the old
/// version should carry on. Capture must already be stopped.
pub fn swap_and_launch(paths: &Paths) -> Result<()> {
    log::info!("update: installing {} over {}", paths.new.display(), paths.exe.display());
    if !paths.new.is_file() {
        bail!("the downloaded update is missing");
    }
    // A leftover from an earlier update, if one is still there.
    let _ = fs::remove_file(&paths.old);

    retry(|| fs::rename(&paths.exe, &paths.old))
        .with_context(|| format!("couldn't move the running {} aside", file_name(&paths.exe)))?;
    log::info!("update: renamed the running exe to {}", paths.old.display());

    // Antivirus scanners sometimes hold a fresh file for a moment, hence
    // the retries.
    if let Err(e) = retry(|| fs::rename(&paths.new, &paths.exe)) {
        log::error!("update: moving the new exe into place failed: {e}");
        restore(paths, false);
        return Err(anyhow!("couldn't move the new version into place: {e}"));
    }
    log::info!("update: the new exe is in place");

    let mut child = match Command::new(&paths.exe).arg(AFTER_UPDATE_ARG).current_dir(&paths.dir).spawn() {
        Ok(c) => c,
        Err(e) => {
            log::error!("update: starting the new version failed: {e}");
            restore(paths, true);
            return Err(anyhow!("couldn't start the new version: {e}"));
        }
    };
    log::info!("update: started the new version (process {})", child.id());

    // The new version waits for this one to exit, so if it has already
    // exited, it failed to start.
    let step = Duration::from_millis(100);
    let mut waited = Duration::ZERO;
    while waited < LAUNCH_WATCH {
        match child.try_wait() {
            Ok(Some(status)) => {
                log::error!("update: the new version exited at once ({status})");
                restore(paths, true);
                return Err(anyhow!("the new version exited as soon as it started ({status})"));
            }
            Ok(None) => {}
            Err(e) => {
                log::warn!("update: can't watch the new version: {e}");
                break;
            }
        }
        std::thread::sleep(step);
        waited += step;
    }
    log::info!("update: the new version is running; this one exits now");
    Ok(())
}

/// Undoes the swap: the old exe goes back to its name. `new_in_place` says
/// whether the new exe had already been moved to the exe's name.
fn restore(paths: &Paths, new_in_place: bool) {
    if new_in_place {
        // Keep the new exe as `.new` (it is verified, and a retry reuses it).
        if let Err(e) = retry(|| fs::rename(&paths.exe, &paths.new)) {
            log::error!("update: rollback: couldn't move the new exe aside: {e}");
            let _ = fs::remove_file(&paths.exe);
        }
    }
    match retry(|| fs::rename(&paths.old, &paths.exe)) {
        Ok(()) => log::info!("update: rolled back; {} is the old version again", paths.exe.display()),
        Err(e) => log::error!(
            "update: ROLLBACK FAILED: {e}. The previous version is at {}; rename it to {} to restore it.",
            paths.old.display(),
            file_name(&paths.exe)
        ),
    }
}

/// Five tries, 200 ms apart.
fn retry(mut f: impl FnMut() -> std::io::Result<()>) -> std::io::Result<()> {
    let mut last = None;
    for attempt in 0..5 {
        if attempt > 0 {
            std::thread::sleep(Duration::from_millis(200));
        }
        match f() {
            Ok(()) => return Ok(()),
            Err(e) => last = Some(e),
        }
    }
    Err(last.expect("at least one attempt"))
}

fn file_name(p: &Path) -> String {
    p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
}

/// The exe's name before the rename to glean.
const LEGACY_EXE: &str = "rewind.exe";

/// Deletes what an update leaves behind: the previous version and any
/// unfinished download, under this exe's name or rewind's (the update to
/// the first glean was installed as `rewind.exe`). Call once this process
/// holds the single-instance lock, so no other glean is using them. Errors
/// are ignored.
///
/// Right after an update the previous version may take a moment to fully
/// exit (its exe can't be deleted while it runs), so then it keeps trying
/// for a few seconds on a background thread.
pub fn clean_up(after_update: bool) {
    let Ok(paths) = Paths::current() else { return };
    let _ = fs::remove_file(&paths.new);
    let _ = fs::remove_file(paths.dir.join(format!("{LEGACY_EXE}.new")));
    let mut olds: Vec<PathBuf> = vec![paths.old.clone(), paths.dir.join(format!("{LEGACY_EXE}.old"))];
    olds.dedup();
    olds.retain(|old| match fs::remove_file(old) {
        Ok(()) => {
            log::info!("update: removed {}", old.display());
            false
        }
        Err(_) => old.exists(),
    });
    if olds.is_empty() {
        return;
    }
    if !after_update {
        for old in &olds {
            log::warn!("update: couldn't remove {}", old.display());
        }
        return;
    }
    let _ = std::thread::Builder::new().name("update-cleanup".into()).spawn(move || {
        super::background_thread();
        for _ in 0..20 {
            std::thread::sleep(Duration::from_millis(500));
            olds.retain(|old| {
                let gone = fs::remove_file(old).is_ok() || !old.exists();
                if gone {
                    log::info!("update: removed {}", old.display());
                }
                !gone
            });
            if olds.is_empty() {
                return;
            }
        }
        for old in &olds {
            log::warn!("update: couldn't remove {}; it will be removed next start", old.display());
        }
    });
}

/// The first glean is installed over `rewind.exe` by rewind's updater. This
/// renames that file to `glean.exe` and starts it (with `--after-update`, so
/// it waits for this process to let go of the single-instance lock).
/// Returns true when it did, and this process should exit at once.
///
/// Call holding the lock, before capture starts. Nothing changes if the exe
/// has another name, `glean.exe` already exists beside it, or the folder
/// isn't writable; if starting the renamed exe fails, the rename is undone.
/// Either way this process then carries on as normal.
pub fn rename_legacy_exe() -> bool {
    let Ok(paths) = Paths::current() else { return false };
    if !file_name(&paths.exe).eq_ignore_ascii_case(LEGACY_EXE) {
        return false;
    }
    let glean = paths.dir.join("glean.exe");
    if glean.exists() {
        log::warn!("rename: {} already exists, so this stays {}", glean.display(), file_name(&paths.exe));
        return false;
    }
    if let Err(e) = retry(|| fs::rename(&paths.exe, &glean)) {
        log::warn!("rename: couldn't rename {} to glean.exe: {e}", paths.exe.display());
        return false;
    }
    match Command::new(&glean).arg(AFTER_UPDATE_ARG).current_dir(&paths.dir).spawn() {
        Ok(child) => {
            log::info!("rename: renamed {} to glean.exe and started it (process {})", paths.exe.display(), child.id());
            true
        }
        Err(e) => {
            log::error!("rename: starting glean.exe failed: {e}");
            match retry(|| fs::rename(&glean, &paths.exe)) {
                Ok(()) => log::info!("rename: renamed it back to {}", file_name(&paths.exe)),
                Err(e) => log::error!("rename: renaming it back failed: {e}; glean is at {}", glean.display()),
            }
            false
        }
    }
}
