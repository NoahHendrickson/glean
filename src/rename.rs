//! Moving from glean, Reverie's name until 0.5.0. Reverie is installed by
//! hand next to glean, and its first start brings across what it needs
//! from glean's folders, which it never changes:
//!
//! 1. Settings: `%APPDATA%\glean\glean.toml` is copied, unchanged, to
//!    `%APPDATA%\reverie\reverie.toml`, unless that file already exists. It
//!    keeps `output.folder`, so clips keep going where they did.
//! 2. Only if the copy loads: glean's gallery thumbnails
//!    (`%LOCALAPPDATA%\glean\thumbs`), each one Reverie doesn't have yet;
//! 3. once Reverie is up, glean's "Start with Windows" entry, moved to
//!    Reverie (`take_over_autostart`); then a card says it's done.
//!
//! A marker file in Reverie's settings folder, `glean-import`, says how far
//! it got: "pending" from just before the copy until the last step, "done"
//! after it (or when there was nothing to bring across). A start that was
//! cut short leaves "pending", and the next start finishes the steps left,
//! using the settings file already there if it is still glean's, byte
//! for byte (otherwise it stops there). With no marker, an existing
//! `reverie.toml` means there is nothing to do. A marker that can't be
//! read or written, or says anything else, fails closed: nothing more is
//! carried over, and there is no takeover and no card. The log isn't
//! copied.
//!
//! Only use this holding the single-instance lock, which also means glean
//! isn't running (see `platform::tray::single_instance`).

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use crate::config::Config;

/// glean's folders, under `%APPDATA%` and `%LOCALAPPDATA%`.
pub struct GleanDirs {
    roaming: PathBuf,
    local: PathBuf,
}

impl GleanDirs {
    pub fn under(appdata: &Path, local_appdata: &Path) -> Self {
        Self { roaming: appdata.join("glean"), local: local_appdata.join("glean") }
    }

    fn config_file(&self) -> PathBuf {
        self.roaming.join("glean.toml")
    }

    fn thumbs(&self) -> PathBuf {
        self.local.join("thumbs")
    }
}

/// Where Reverie keeps the same things.
pub struct Targets {
    /// `%APPDATA%\reverie`, which holds the marker. It must exist.
    pub settings_dir: PathBuf,
    pub config_file: PathBuf,
    pub thumbs: PathBuf,
}

/// Something to tell the owner once Reverie is up. The card shows each
/// of `title` and `text` on one line, 294 DIPs wide, so both are short;
/// the log has the details.
#[derive(Debug, PartialEq, Eq)]
pub struct Notice {
    pub title: &'static str,
    pub text: &'static str,
    pub error: bool,
}

const MARKER: &str = "glean-import";
const PENDING: &str = "pending";
const DONE: &str = "done";

/// The first start's carry-over, from before the settings load
/// (`Import::begin`) until Reverie is up (`Import::finish`).
#[must_use]
pub struct Import {
    to: Targets,
    step: Step,
}

#[derive(Debug, PartialEq, Eq)]
enum Step {
    /// Nothing left to do.
    Nothing,
    /// Reverie's settings file is glean's and loads, and the thumbnails
    /// came across: "Start with Windows" and the card follow in `finish`.
    Loaded,
    /// glean's settings didn't come across: their file couldn't be looked
    /// at, the "pending" marker couldn't be written, or the copy failed.
    /// Reverie starts on its defaults; the log says why.
    Failed,
}

impl Import {
    /// Before the settings load: copies glean's settings if Reverie has no
    /// settings file, or picks up a carry-over a previous start cut short.
    /// Never stops Reverie: whatever fails, it starts on its own settings
    /// file, or on the defaults the loader writes.
    pub fn begin(glean: GleanDirs, to: Targets) -> Self {
        let step = match fs::read_to_string(to.settings_dir.join(MARKER)) {
            Ok(marker) if marker == PENDING => resume(&glean, &to),
            Ok(marker) if marker == DONE => Step::Nothing,
            Err(e) if e.kind() == io::ErrorKind::NotFound => no_marker(&glean, &to),
            // Fails closed: nothing more is carried over, no takeover, no card.
            Ok(marker) => {
                log::error!("rename: the marker says {marker:?}, so nothing is carried over");
                Step::Nothing
            }
            Err(e) => {
                log::error!("rename: reading the marker failed, so nothing is carried over: {e}");
                Step::Nothing
            }
        };
        log::info!("rename: {step:?}");
        Self { to, step }
    }

    /// Once Reverie is up: moves "Start with Windows" over with
    /// `take_over`, marks the carry-over done, and says how it went.
    pub fn finish(self, take_over: impl FnOnce() -> Autostart) -> Option<Notice> {
        match self.step {
            Step::Nothing => None,
            Step::Failed => Some(Notice {
                title: "glean's settings didn't come across",
                text: "Reverie is using its defaults. The log says why.",
                error: true,
            }),
            Step::Loaded => {
                let autostart = take_over();
                if !mark(&self.to, DONE) {
                    // Fails closed: no card until a start can say it's done.
                    return None;
                }
                Some(match autostart {
                    // Which entries are left isn't known for sure: the log says.
                    Autostart::Failed(_) => Notice {
                        title: "Start with Windows didn't move",
                        text: "Turn it on in the tray. Your settings came across.",
                        error: true,
                    },
                    Autostart::Off | Autostart::TakenOver => Notice {
                        title: "glean is now Reverie",
                        text: "Your settings and clips folder came across.",
                        error: false,
                    },
                })
            }
        }
    }
}

/// No marker yet: copies glean's settings, unless Reverie has its own.
fn no_marker(glean: &GleanDirs, to: &Targets) -> Step {
    if to.config_file.exists() {
        mark(to, DONE);
        return Step::Nothing;
    }
    let from = glean.config_file();
    match fs::metadata(&from) {
        Ok(m) if m.is_file() => {}
        Ok(_) => {
            log::warn!("rename: {} isn't a file, so nothing is copied", from.display());
            mark(to, DONE);
            return Step::Nothing;
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            mark(to, DONE);
            return Step::Nothing;
        }
        Err(e) => return failed(to, &e),
    }
    if let Err(e) = write_marker(to, PENDING) {
        return failed(to, &e);
    }
    resume(glean, to)
}

/// The marker says "pending": copies glean's settings if a previous start
/// was cut short before they were in place, then checks that they load
/// and, if they do, brings the thumbnails across.
fn resume(glean: &GleanDirs, to: &Targets) -> Step {
    if !to.config_file.exists()
        && let Err(e) = copy_file(&glean.config_file(), &to.config_file)
    {
        return failed(to, &e);
    }
    // One read decides, before the loader can replace a file that doesn't
    // load. The carry-over goes on only while Reverie's settings file is
    // glean's, unchanged, and loads: a file made any other way (defaults
    // the loader wrote while the marker couldn't be read or written, say)
    // is never taken for glean's.
    let check = match (fs::read(&to.config_file), fs::read(glean.config_file())) {
        (Ok(ours), Ok(glean)) if ours == glean => Config::from_file(&ours).map(|_| ()),
        _ => Err(anyhow::anyhow!("reverie.toml isn't glean's settings file as it is")),
    };
    match check {
        Ok(()) => {
            let (copied, failed) = copy_thumbs(&glean.thumbs(), &to.thumbs);
            log::info!("rename: {copied} thumbnails copied, {failed} failed");
            Step::Loaded
        }
        Err(e) => {
            log::warn!("rename: {e:#}, so nothing else is carried over");
            mark(to, DONE);
            Step::Nothing
        }
    }
}

/// glean's settings can't be brought across: Reverie starts on the
/// defaults, and later starts don't try again (they would take the
/// defaults for glean's).
fn failed(to: &Targets, e: &io::Error) -> Step {
    log::error!(
        "rename: glean's settings couldn't be brought across ({e}), so Reverie starts on its defaults. To try again, quit Reverie, delete {} and start it.",
        to.settings_dir.display()
    );
    mark(to, DONE);
    Step::Failed
}

/// Whether the marker now says `state`.
fn mark(to: &Targets, state: &str) -> bool {
    let written = write_marker(to, state);
    if let Err(e) = &written {
        log::error!("rename: marking the carry-over {state} failed: {e}");
    }
    written.is_ok()
}

/// Written beside and renamed into place, so it is never half there.
fn write_marker(to: &Targets, state: &str) -> io::Result<()> {
    let marker = to.settings_dir.join(MARKER);
    let tmp = marker.with_extension("tmp");
    fs::write(&tmp, state).and_then(|()| fs::rename(&tmp, &marker))
}

/// Copies `from` to `to` through a file beside `to` and a rename, so `to`
/// only ever appears complete. Doesn't check whether `to` exists.
fn copy_file(from: &Path, to: &Path) -> io::Result<()> {
    let mut tmp = to.as_os_str().to_owned();
    tmp.push(".tmp");
    let tmp = PathBuf::from(tmp);
    // The rename replaces a file that appeared at `to` since the caller
    // checked; accepted, since Reverie holds the single-instance lock and
    // only the owner, by hand, could make one in that moment.
    let copied = fs::copy(from, &tmp).and_then(|_| fs::rename(&tmp, to));
    if copied.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    copied
}

/// Copies the `.jpg` files in `from` that `to` doesn't have, never
/// replacing one. Returns how many were copied and how many failed (those
/// are logged and skipped).
fn copy_thumbs(from: &Path, to: &Path) -> (usize, usize) {
    let Ok(entries) = fs::read_dir(from) else { return (0, 0) };
    if let Err(e) = fs::create_dir_all(to) {
        log::warn!("rename: creating {} failed: {e}", to.display());
        return (0, 0);
    }
    let (mut copied, mut failed) = (0, 0);
    for entry in entries.flatten() {
        let path = entry.path();
        let is_jpg = path.extension().is_some_and(|x| x.eq_ignore_ascii_case("jpg"));
        let target = to.join(entry.file_name());
        if !is_jpg || !path.is_file() || target.exists() {
            continue;
        }
        match copy_file(&path, &target) {
            Ok(()) => copied += 1,
            Err(e) => {
                log::warn!("rename: copying {} failed: {e}", path.display());
                failed += 1;
            }
        }
    }
    (copied, failed)
}

/// A Run value as the registry holds it, to put back unchanged.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RunValue {
    pub kind: u32,
    pub data: Vec<u8>,
}

/// The values under `HKCU\Software\Microsoft\Windows\CurrentVersion\Run`:
/// what Windows starts at sign-in.
pub trait RunEntries {
    /// The value, or None if there is none; an error if it can't be read.
    fn get(&self, name: &str) -> anyhow::Result<Option<RunValue>>;
    /// Makes the value run `command`.
    fn set(&mut self, name: &str, command: &str) -> anyhow::Result<()>;
    /// Puts back a value as `get` returned it.
    fn restore(&mut self, name: &str, value: &RunValue) -> anyhow::Result<()>;
    fn delete(&mut self, name: &str) -> anyhow::Result<()>;
}

/// glean's Run value.
pub const GLEAN_RUN_VALUE: &str = "glean";

/// What happened to "Start with Windows".
#[derive(Debug, PartialEq, Eq)]
pub enum Autostart {
    /// glean didn't start with Windows; nothing changed.
    Off,
    /// Reverie starts with Windows instead of glean.
    TakenOver,
    /// Nothing changed (unless putting things back failed too, which
    /// the text says), so glean still starts with Windows.
    Failed(String),
}

/// glean's "Start with Windows" entry becomes Reverie's: `own`, running
/// `command`. Both never start at sign-in. If a step fails, the entries are
/// put back as they were: glean keeps starting, and an entry Reverie
/// already had is restored as it was.
pub fn take_over_autostart(run: &mut impl RunEntries, own: &str, command: &str) -> Autostart {
    match run.get(GLEAN_RUN_VALUE) {
        Ok(Some(_)) => {}
        Ok(None) => return Autostart::Off,
        Err(e) => return Autostart::Failed(format!("reading glean's entry: {e:#}")),
    }
    let earlier = match run.get(own) {
        Ok(earlier) => earlier,
        Err(e) => return Autostart::Failed(format!("reading Reverie's entry: {e:#}")),
    };
    if let Err(e) = run.set(own, command) {
        return Autostart::Failed(format!("adding Reverie's entry: {e:#}"));
    }
    if let Err(e) = run.delete(GLEAN_RUN_VALUE) {
        let undone = match &earlier {
            Some(value) => run.restore(own, value),
            None => run.delete(own),
        };
        let undone = undone.map_or_else(|e| format!("; putting Reverie's back failed too: {e:#}"), |()| String::new());
        return Autostart::Failed(format!("removing glean's entry: {e:#}{undone}"));
    }
    Autostart::TakenOver
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    /// glean's and Reverie's folders under a temporary one.
    struct Scratch(PathBuf);

    impl Scratch {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("reverie-rename-{name}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&dir);
            for sub in ["roaming/glean", "local/glean", "local/reverie"] {
                fs::create_dir_all(dir.join(sub)).unwrap();
            }
            Self(dir)
        }

        fn glean(&self) -> GleanDirs {
            GleanDirs::under(&self.0.join("roaming"), &self.0.join("local"))
        }

        fn settings_dir(&self) -> PathBuf {
            self.0.join("roaming/reverie")
        }

        fn config(&self) -> PathBuf {
            self.settings_dir().join("reverie.toml")
        }

        fn marker(&self) -> Option<String> {
            fs::read_to_string(self.settings_dir().join(MARKER)).ok()
        }

        fn thumbs(&self) -> PathBuf {
            self.0.join("local/reverie/thumbs")
        }

        fn targets(&self) -> Targets {
            Targets { settings_dir: self.settings_dir(), config_file: self.config(), thumbs: self.thumbs() }
        }

        /// Up to the settings folder, as `platform::start` does.
        fn make_folder(&self) {
            fs::create_dir_all(self.settings_dir()).unwrap();
        }

        /// As a start leaves it when cut short right after the settings
        /// copy: "pending" and glean's settings in place, no thumbnails.
        fn cut_after_copy(&self) {
            self.make_folder();
            fs::write(self.settings_dir().join(MARKER), PENDING).unwrap();
            fs::copy(self.glean().config_file(), self.config()).unwrap();
        }

        /// Up to `Import::begin`.
        fn begin(&self) -> Import {
            self.make_folder();
            Import::begin(self.glean(), self.targets())
        }

        /// Up to the settings loading, which returns what the loader would
        /// tell the owner.
        fn load(&self) -> (Import, Option<String>) {
            let import = self.begin();
            let problem = load(&self.config());
            (import, problem)
        }

        /// A whole start: what it shows (the loader's notice, then the
        /// carry-over's), with `run` as the Run key.
        fn start(&self, run: &mut FakeRun) -> Vec<String> {
            let (import, problem) = self.load();
            let notice = import.finish(|| take_over_autostart(run, OWN, EXE));
            problem.into_iter().chain(notice.map(|n| n.title.to_string())).collect()
        }

        /// glean's folders as they stand: every file's path and contents.
        fn glean_files(&self) -> BTreeMap<PathBuf, Vec<u8>> {
            let mut out = BTreeMap::new();
            for dir in ["roaming/glean", "local/glean"] {
                walk(&self.0.join(dir), &mut out);
            }
            out
        }

        /// A glean install: settings, a log, two thumbnails and a buffer.
        fn glean_install(&self) -> &'static str {
            let glean = self.glean();
            fs::write(glean.config_file(), SETTINGS).unwrap();
            fs::write(glean.local.join("glean.log"), "log").unwrap();
            fs::write(glean.local.join("replay.buf"), "buffer").unwrap();
            fs::create_dir_all(glean.thumbs()).unwrap();
            fs::write(glean.thumbs().join("a.jpg"), b"a").unwrap();
            fs::write(glean.thumbs().join("b.jpg"), b"b").unwrap();
            SETTINGS
        }

        fn names(&self, dir: &Path) -> Vec<String> {
            let mut names: Vec<_> = fs::read_dir(dir).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
            names.sort();
            names
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn walk(dir: &Path, out: &mut BTreeMap<PathBuf, Vec<u8>>) {
        for entry in fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                walk(&path, out);
            } else {
                out.insert(path.clone(), fs::read(&path).unwrap());
            }
        }
    }

    const SETTINGS: &str = "[output]\nfolder = \"D:\\\\Clips\"\n";
    const DEFAULTS: &str = "# defaults\n";
    const CARD: &str = "glean is now Reverie";

    /// `platform::paths::load_or_create_config` in short: a file that
    /// doesn't load is moved aside and replaced with the defaults, with a
    /// notice; a missing one is written with the defaults.
    fn load(path: &Path) -> Option<String> {
        match fs::read(path) {
            Ok(bytes) if Config::from_file(&bytes).is_ok() => None,
            Ok(_) => {
                fs::rename(path, path.with_extension("toml.bad")).unwrap();
                fs::write(path, DEFAULTS).unwrap();
                Some("Settings reset".into())
            }
            Err(_) => {
                fs::write(path, DEFAULTS).unwrap();
                None
            }
        }
    }

    #[test]
    fn the_first_start_brings_glean_across_once() {
        let s = Scratch::new("once");
        s.glean_install();
        let mut run = with_glean();

        assert_eq!(s.start(&mut run), [CARD]);
        assert_eq!(fs::read_to_string(s.config()).unwrap(), SETTINGS, "copied unchanged");
        assert_eq!(fs::read(s.thumbs().join("a.jpg")).unwrap(), b"a");
        assert_eq!(fs::read(s.thumbs().join("b.jpg")).unwrap(), b"b");
        assert_eq!(s.names(&s.thumbs()), ["a.jpg", "b.jpg"], "no temporary files");
        assert_eq!(s.names(&s.settings_dir()), [MARKER, "reverie.toml"]);
        assert_eq!(s.marker().as_deref(), Some(DONE));
        assert_eq!(s.names(&s.0.join("local/reverie")), ["thumbs"], "no log, no buffer");
        assert!(run.exists(OWN) && !run.exists(GLEAN_RUN_VALUE));

        // Later starts do nothing, even after glean's settings changed.
        fs::write(s.glean().config_file(), "changed").unwrap();
        fs::write(s.config(), "[video]\nfps = 60\n").unwrap();
        fs::write(s.glean().thumbs().join("c.jpg"), b"c").unwrap();
        let mut run = with_glean();
        assert!(s.start(&mut run).is_empty());
        assert_eq!(fs::read_to_string(s.config()).unwrap(), "[video]\nfps = 60\n");
        assert!(!s.thumbs().join("c.jpg").exists());
        assert!(run.exists(GLEAN_RUN_VALUE) && !run.exists(OWN), "Start with Windows is left alone");
    }

    #[test]
    fn leaves_glean_files_as_they_were() {
        let s = Scratch::new("untouched");
        s.glean_install();
        let before = s.glean_files();
        assert_eq!(before.len(), 5);
        s.start(&mut with_glean());
        assert_eq!(s.glean_files(), before);
    }

    #[test]
    fn without_glean_nothing_is_carried_over() {
        let s = Scratch::new("none");
        let mut run = FakeRun::default();
        assert!(s.start(&mut run).is_empty());
        assert_eq!(fs::read_to_string(s.config()).unwrap(), DEFAULTS);
        assert_eq!(s.marker().as_deref(), Some(DONE));
        // glean installed later: still nothing.
        s.glean_install();
        assert!(s.start(&mut with_glean()).is_empty());
        assert_eq!(fs::read_to_string(s.config()).unwrap(), DEFAULTS);
    }

    #[test]
    fn an_existing_reverie_toml_is_never_overwritten() {
        let s = Scratch::new("exists");
        s.glean_install();
        s.make_folder();
        fs::write(s.config(), "[video]\nfps = 30\n").unwrap();
        let mut run = with_glean();
        assert!(s.start(&mut run).is_empty());
        assert_eq!(fs::read_to_string(s.config()).unwrap(), "[video]\nfps = 30\n");
        assert!(!s.thumbs().exists());
        assert!(run.exists(GLEAN_RUN_VALUE) && !run.exists(OWN));
        assert_eq!(s.marker().as_deref(), Some(DONE));

        // A start cut short after the copy, then the file edited by hand,
        // or glean's changed: the next start keeps Reverie's file as it is
        // and stops there, since it is no longer glean's as copied.
        for edited in ["reverie", "glean"] {
            let s = Scratch::new(&format!("exists-pending-{edited}"));
            s.glean_install();
            s.cut_after_copy();
            let file = if edited == "reverie" { s.config() } else { s.glean().config_file() };
            fs::write(file, "[video]\nfps = 30\n").unwrap();
            let before = fs::read(s.config()).unwrap();
            let mut run = with_glean();
            assert!(s.start(&mut run).is_empty(), "{edited}");
            assert_eq!(fs::read(s.config()).unwrap(), before);
            assert!(run.exists(GLEAN_RUN_VALUE) && !run.exists(OWN));
            assert_eq!(s.marker().as_deref(), Some(DONE));
        }
    }

    #[test]
    fn cut_short_after_the_folder_is_made() {
        let s = Scratch::new("cut-folder");
        s.glean_install();
        s.make_folder();
        // Next start:
        let mut run = with_glean();
        assert_eq!(s.start(&mut run), [CARD]);
        assert_eq!(fs::read_to_string(s.config()).unwrap(), SETTINGS);
        assert_eq!(s.names(&s.thumbs()), ["a.jpg", "b.jpg"]);
        assert!(run.exists(OWN) && !run.exists(GLEAN_RUN_VALUE));
    }

    #[test]
    fn cut_short_during_the_settings_copy() {
        let s = Scratch::new("cut-copy");
        s.glean_install();
        s.make_folder();
        // The marker written and half a copy beside the settings file.
        fs::write(s.settings_dir().join(MARKER), PENDING).unwrap();
        fs::write(s.settings_dir().join("reverie.toml.tmp"), "[outp").unwrap();
        let mut run = with_glean();
        assert_eq!(s.start(&mut run), [CARD]);
        assert_eq!(fs::read_to_string(s.config()).unwrap(), SETTINGS);
        assert_eq!(s.names(&s.settings_dir()), [MARKER, "reverie.toml"]);
        assert!(run.exists(OWN));
    }

    #[test]
    fn cut_short_after_the_settings_copy() {
        let s = Scratch::new("cut-settings");
        s.glean_install();
        s.cut_after_copy();
        let mut run = with_glean();
        assert_eq!(s.start(&mut run), [CARD]);
        assert_eq!(fs::read_to_string(s.config()).unwrap(), SETTINGS);
        assert_eq!(s.names(&s.thumbs()), ["a.jpg", "b.jpg"]);
        assert!(run.exists(OWN) && !run.exists(GLEAN_RUN_VALUE));
        assert_eq!(s.marker().as_deref(), Some(DONE));
    }

    #[test]
    fn cut_short_during_the_thumbnails() {
        let s = Scratch::new("cut-thumbs");
        s.glean_install();
        s.cut_after_copy();
        // One copied, one half copied.
        fs::create_dir_all(s.thumbs()).unwrap();
        fs::write(s.thumbs().join("a.jpg"), b"a").unwrap();
        fs::write(s.thumbs().join("b.jpg.tmp"), b"").unwrap();
        // And one Reverie saved since, under a name glean has too.
        fs::write(s.glean().thumbs().join("c.jpg"), b"glean's c").unwrap();
        fs::write(s.thumbs().join("c.jpg"), b"Reverie's c").unwrap();
        let mut run = with_glean();
        assert_eq!(s.start(&mut run), [CARD]);
        assert_eq!(fs::read(s.thumbs().join("b.jpg")).unwrap(), b"b");
        assert_eq!(fs::read(s.thumbs().join("c.jpg")).unwrap(), b"Reverie's c", "never replaced");
        assert!(run.exists(OWN) && !run.exists(GLEAN_RUN_VALUE));
    }

    #[test]
    fn cut_short_before_start_with_windows() {
        // Reverie stopped (or failed to start) once the settings loaded and
        // the thumbnails came across: glean still starts with Windows, and
        // the next start moves it over and shows the card.
        let s = Scratch::new("cut-autostart");
        s.glean_install();
        drop(s.load());
        assert_eq!(s.marker().as_deref(), Some(PENDING));
        assert_eq!(s.names(&s.thumbs()), ["a.jpg", "b.jpg"]);
        let mut run = with_glean();
        assert_eq!(s.start(&mut run), [CARD]);
        assert!(run.exists(OWN) && !run.exists(GLEAN_RUN_VALUE));
        assert_eq!(s.marker().as_deref(), Some(DONE));
        assert!(s.start(&mut run).is_empty(), "and only once");
    }

    #[test]
    fn copied_settings_that_dont_load() {
        for (name, bad) in [
            ("toml", b"[video\nfps = 60\n".to_vec()),
            ("utf16", "[video]\nfps = 60\n".encode_utf16().flat_map(u16::to_le_bytes).collect()),
        ] {
            let s = Scratch::new(&format!("bad-{name}"));
            s.glean_install();
            fs::write(s.glean().config_file(), &bad).unwrap();
            let mut run = with_glean();
            // The loader's notice, no card, and glean keeps starting.
            assert_eq!(s.start(&mut run), ["Settings reset"], "{name}");
            assert_eq!(fs::read(s.config().with_extension("toml.bad")).unwrap(), bad);
            assert_eq!(fs::read_to_string(s.config()).unwrap(), DEFAULTS);
            assert!(!s.thumbs().exists());
            assert!(run.exists(GLEAN_RUN_VALUE) && !run.exists(OWN));
            assert_eq!(s.marker().as_deref(), Some(DONE));
            // The defaults are never taken for glean's settings later.
            assert!(s.start(&mut run).is_empty());
            assert!(run.exists(GLEAN_RUN_VALUE) && !run.exists(OWN));
        }
    }

    #[test]
    fn a_settings_path_that_isnt_a_file_is_skipped() {
        let s = Scratch::new("dir");
        fs::create_dir_all(s.glean().config_file()).unwrap();
        let mut run = with_glean();
        assert!(s.start(&mut run).is_empty());
        assert_eq!(fs::read_to_string(s.config()).unwrap(), DEFAULTS);
        assert!(run.exists(GLEAN_RUN_VALUE));
    }

    #[test]
    fn a_failed_takeover_says_so_on_the_card() {
        let s = Scratch::new("takeover-failed");
        s.glean_install();
        let mut run = FakeRun { fail_delete: Some(GLEAN_RUN_VALUE), ..with_glean() };
        let (import, _) = s.load();
        let notice = import.finish(|| take_over_autostart(&mut run, OWN, EXE)).unwrap();
        let failed = Notice {
            title: "Start with Windows didn't move",
            text: "Turn it on in the tray. Your settings came across.",
            error: true,
        };
        assert_eq!(notice, failed);
        assert!(run.exists(GLEAN_RUN_VALUE) && !run.exists(OWN));
        assert_eq!(s.marker().as_deref(), Some(DONE));
    }

    /// Writes of the marker fail while its temporary file is a folder.
    fn block_marker_writes(s: &Scratch) -> PathBuf {
        let tmp = s.settings_dir().join(MARKER).with_extension("tmp");
        fs::create_dir_all(&tmp).unwrap();
        tmp
    }

    #[test]
    fn an_unreadable_marker_fails_closed() {
        // Cut short after "pending", with and without the settings copy.
        for copied in [true, false] {
            let s = Scratch::new(&format!("marker-unreadable-{copied}"));
            s.glean_install();
            if copied {
                s.cut_after_copy();
            } else {
                s.make_folder();
                fs::write(s.settings_dir().join(MARKER), PENDING).unwrap();
            }
            let marker = s.settings_dir().join(MARKER);
            let guard = unreadable(&marker);
            if fs::read(&marker).is_ok() {
                return; // Rights that read anything (root): nothing to test.
            }
            let mut run = with_glean();
            assert!(s.start(&mut run).is_empty(), "{copied}");
            assert!(run.exists(GLEAN_RUN_VALUE) && !run.exists(OWN));
            assert!(!s.thumbs().exists());
            // Readable again: glean's copy is finished; the defaults written
            // meanwhile are never taken for it.
            drop(guard);
            if copied {
                assert_eq!(s.start(&mut run), [CARD]);
                assert!(run.exists(OWN) && !run.exists(GLEAN_RUN_VALUE));
            } else {
                assert!(s.start(&mut run).is_empty());
                assert_eq!(fs::read_to_string(s.config()).unwrap(), DEFAULTS);
                assert!(run.exists(GLEAN_RUN_VALUE) && !run.exists(OWN));
            }
        }
    }

    #[test]
    fn an_unknown_marker_fails_closed() {
        let s = Scratch::new("marker-unknown");
        s.glean_install();
        s.cut_after_copy();
        fs::write(s.settings_dir().join(MARKER), "pending\r\n").unwrap();
        let mut run = with_glean();
        for _ in 0..2 {
            assert!(s.start(&mut run).is_empty());
            assert!(run.exists(GLEAN_RUN_VALUE) && !run.exists(OWN));
            assert_eq!(s.marker().as_deref(), Some("pending\r\n"), "left as it is");
        }
    }

    #[test]
    fn a_marker_that_cant_be_written_fails_closed() {
        // "pending": nothing is copied, and the notice says so.
        let s = Scratch::new("write-pending");
        s.glean_install();
        s.make_folder();
        let blocked = block_marker_writes(&s);
        let mut run = with_glean();
        assert_eq!(s.start(&mut run), ["glean's settings didn't come across"]);
        assert_eq!(fs::read_to_string(s.config()).unwrap(), DEFAULTS);
        assert!(run.exists(GLEAN_RUN_VALUE) && !run.exists(OWN));
        fs::remove_dir(&blocked).unwrap();
        assert!(s.start(&mut run).is_empty(), "and never later");
        assert!(run.exists(GLEAN_RUN_VALUE) && !run.exists(OWN));

        // "done", after a copy that doesn't load: the loader's notice only.
        let s = Scratch::new("write-done-bad");
        s.glean_install();
        fs::write(s.glean().config_file(), "[video\n").unwrap();
        s.make_folder();
        fs::write(s.settings_dir().join(MARKER), PENDING).unwrap();
        let blocked = block_marker_writes(&s);
        let mut run = with_glean();
        assert_eq!(s.start(&mut run), ["Settings reset"]);
        assert!(run.exists(GLEAN_RUN_VALUE) && !run.exists(OWN));
        // Still "pending", over the defaults: they are never taken for
        // glean's settings.
        fs::remove_dir(&blocked).unwrap();
        assert!(s.start(&mut run).is_empty());
        assert_eq!(fs::read_to_string(s.config()).unwrap(), DEFAULTS);
        assert!(run.exists(GLEAN_RUN_VALUE) && !run.exists(OWN));

        // "done", after the takeover: no card.
        let s = Scratch::new("write-done-last");
        s.glean_install();
        s.make_folder();
        fs::write(s.settings_dir().join(MARKER), PENDING).unwrap();
        let blocked = block_marker_writes(&s);
        let mut run = with_glean();
        assert!(s.start(&mut run).is_empty());
        assert_eq!(s.marker().as_deref(), Some(PENDING));
        // The next start that can write it shows the card.
        fs::remove_dir(&blocked).unwrap();
        assert_eq!(s.start(&mut run), [CARD]);
        assert!(run.exists(OWN) && !run.exists(GLEAN_RUN_VALUE));

        // "done", after a copy that fails: the notice, and later starts
        // never take the defaults for glean's settings.
        let s = Scratch::new("write-done-failed");
        s.glean_install();
        s.make_folder();
        fs::write(s.settings_dir().join(MARKER), PENDING).unwrap();
        let blocked = block_marker_writes(&s);
        let guard = unreadable(&s.glean().config_file());
        if fs::read(s.glean().config_file()).is_ok() {
            return; // Rights that read anything (root): nothing to test.
        }
        let mut run = with_glean();
        assert_eq!(s.start(&mut run), ["glean's settings didn't come across"]);
        drop(guard);
        fs::remove_dir(&blocked).unwrap();
        assert!(s.start(&mut run).is_empty());
        assert_eq!(fs::read_to_string(s.config()).unwrap(), DEFAULTS);
        assert!(run.exists(GLEAN_RUN_VALUE) && !run.exists(OWN));
    }

    /// Holds a file so it can't be read: on Windows, open with no
    /// sharing; elsewhere, with its permissions removed.
    fn unreadable(path: &Path) -> impl Drop + use<> {
        #[allow(dead_code)]
        struct Guard(fs::File, PathBuf);
        impl Drop for Guard {
            fn drop(&mut self) {
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    let _ = fs::set_permissions(&self.1, fs::Permissions::from_mode(0o644));
                }
            }
        }
        #[cfg(windows)]
        let file = {
            use std::os::windows::fs::OpenOptionsExt;
            fs::OpenOptions::new().read(true).share_mode(0).open(path).unwrap()
        };
        #[cfg(not(windows))]
        let file = {
            use std::os::unix::fs::PermissionsExt;
            let f = fs::File::open(path).unwrap();
            fs::set_permissions(path, fs::Permissions::from_mode(0o000)).unwrap();
            f
        };
        Guard(file, path.to_path_buf())
    }

    #[test]
    fn a_copy_that_fails_says_so() {
        let s = Scratch::new("unreadable");
        s.glean_install();
        let config = s.glean().config_file();
        let guard = unreadable(&config);
        if fs::read(&config).is_ok() {
            // Running with rights that read anything (root): nothing to test.
            return;
        }
        let mut run = with_glean();
        let (import, problem) = s.load();
        assert_eq!(problem, None);
        let notice = import.finish(|| take_over_autostart(&mut run, OWN, EXE)).unwrap();
        assert_eq!(notice.title, "glean's settings didn't come across");
        assert!(notice.error);
        assert_eq!(fs::read_to_string(s.config()).unwrap(), DEFAULTS);
        assert_eq!(s.names(&s.settings_dir()), [MARKER, "reverie.toml"], "no temporary file");
        assert!(!s.thumbs().exists());
        assert!(run.exists(GLEAN_RUN_VALUE) && !run.exists(OWN));
        // Not tried again: the defaults now in place aren't glean's.
        drop(guard);
        assert!(s.start(&mut run).is_empty());
        assert_eq!(fs::read_to_string(s.config()).unwrap(), DEFAULTS);
    }

    /// Run values in memory, with steps that can be made to fail.
    #[derive(Clone, Default)]
    struct FakeRun {
        values: BTreeMap<String, RunValue>,
        fail_get: Option<&'static str>,
        fail_set: bool,
        fail_delete: Option<&'static str>,
    }

    impl FakeRun {
        fn exists(&self, name: &str) -> bool {
            self.values.contains_key(name)
        }
    }

    impl RunEntries for FakeRun {
        fn get(&self, name: &str) -> anyhow::Result<Option<RunValue>> {
            anyhow::ensure!(self.fail_get != Some(name), "access denied");
            Ok(self.values.get(name).cloned())
        }
        fn set(&mut self, name: &str, command: &str) -> anyhow::Result<()> {
            anyhow::ensure!(!self.fail_set, "access denied");
            self.values.insert(name.into(), sz(command));
            Ok(())
        }
        fn restore(&mut self, name: &str, value: &RunValue) -> anyhow::Result<()> {
            anyhow::ensure!(!self.fail_set, "access denied");
            self.values.insert(name.into(), value.clone());
            Ok(())
        }
        fn delete(&mut self, name: &str) -> anyhow::Result<()> {
            anyhow::ensure!(self.fail_delete != Some(name), "access denied");
            self.values.remove(name);
            Ok(())
        }
    }

    fn sz(command: &str) -> RunValue {
        RunValue { kind: 1, data: command.as_bytes().to_vec() }
    }

    const OWN: &str = "Reverie";
    const EXE: &str = "\"C:\\Tools\\reverie\\reverie.exe\"";

    fn with_glean() -> FakeRun {
        let mut run = FakeRun::default();
        run.values.insert(GLEAN_RUN_VALUE.into(), sz("\"C:\\Tools\\glean\\glean.exe\""));
        run.values.insert("Discord".into(), sz("Discord.exe"));
        run
    }

    #[test]
    fn autostart_moves_from_glean_to_reverie() {
        let mut run = with_glean();
        assert_eq!(take_over_autostart(&mut run, OWN, EXE), Autostart::TakenOver);
        assert_eq!(run.values.get(OWN), Some(&sz(EXE)));
        assert!(!run.exists(GLEAN_RUN_VALUE));
        assert!(run.exists("Discord"), "other entries stay");
    }

    #[test]
    fn autostart_stays_off_when_glean_had_none() {
        let mut run = FakeRun::default();
        assert_eq!(take_over_autostart(&mut run, OWN, EXE), Autostart::Off);
        assert!(run.values.is_empty());
    }

    #[test]
    fn a_failed_autostart_step_leaves_glean_starting() {
        let mut run = FakeRun { fail_set: true, ..with_glean() };
        let before = run.values.clone();
        assert!(matches!(take_over_autostart(&mut run, OWN, EXE), Autostart::Failed(_)));
        assert_eq!(run.values, before);

        // glean's entry can't be removed: Reverie's is taken back out, so
        // only one of them starts at sign-in.
        let mut run = FakeRun { fail_delete: Some(GLEAN_RUN_VALUE), ..with_glean() };
        let before = run.values.clone();
        assert!(matches!(take_over_autostart(&mut run, OWN, EXE), Autostart::Failed(_)));
        assert_eq!(run.values, before);

        // An entry that can't be read: nothing is written.
        for name in [GLEAN_RUN_VALUE, OWN] {
            let mut run = FakeRun { fail_get: Some(name), ..with_glean() };
            let before = run.values.clone();
            assert!(matches!(take_over_autostart(&mut run, OWN, EXE), Autostart::Failed(_)), "{name}");
            assert_eq!(run.values, before);
        }
    }

    #[test]
    fn a_rollback_puts_back_reveries_earlier_entry() {
        // Both entries there, Reverie's with another command and type.
        let mut run = FakeRun { fail_delete: Some(GLEAN_RUN_VALUE), ..with_glean() };
        let earlier = RunValue { kind: 2, data: b"%LOCALAPPDATA%\\reverie.exe".to_vec() };
        run.values.insert(OWN.into(), earlier);
        let before = run.values.clone();
        assert!(matches!(take_over_autostart(&mut run, OWN, EXE), Autostart::Failed(_)));
        assert_eq!(run.values, before);

        // Without the failure, Reverie's entry runs this exe.
        run.fail_delete = None;
        assert_eq!(take_over_autostart(&mut run, OWN, EXE), Autostart::TakenOver);
        assert_eq!(run.values.get(OWN), Some(&sz(EXE)));
    }

    #[test]
    fn turning_start_with_windows_on_after_a_failed_takeover() {
        // The first start's takeover failed: only glean starts.
        let mut run = FakeRun { fail_delete: Some(GLEAN_RUN_VALUE), ..with_glean() };
        assert!(matches!(take_over_autostart(&mut run, OWN, EXE), Autostart::Failed(_)));
        assert!(run.exists(GLEAN_RUN_VALUE) && !run.exists(OWN));
        // Turned on in Reverie (`platform::rename::enable_autostart`): the
        // same takeover, so the two never both start.
        run.fail_delete = None;
        assert_eq!(take_over_autostart(&mut run, OWN, EXE), Autostart::TakenOver);
        assert!(run.exists(OWN) && !run.exists(GLEAN_RUN_VALUE));
        // Off, then on again: glean is gone, so it's Reverie's entry alone.
        run.delete(OWN).unwrap();
        assert_eq!(take_over_autostart(&mut run, OWN, EXE), Autostart::Off);
        run.set(OWN, EXE).unwrap();
        assert!(run.exists(OWN) && !run.exists(GLEAN_RUN_VALUE));
    }
}
