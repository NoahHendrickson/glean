//! Moving from glean, Reverie's name until 0.5.0. Reverie is installed by
//! hand next to glean, and on its first start (when its settings folder,
//! `%APPDATA%\reverie`, doesn't exist yet) it copies what it needs from
//! glean's folders:
//!
//! - Settings: `%APPDATA%\glean\glean.toml` is copied, unchanged, to
//!   `%APPDATA%\reverie\reverie.toml`. It keeps `output.folder`, so clips
//!   keep going where they did.
//! - Gallery thumbnails, once the settings came across: glean's
//!   `%LOCALAPPDATA%\glean\thumbs` JPEGs are copied to Reverie's, so the
//!   clips glean saved keep their pictures. Thumbnails are only ever made
//!   when a clip is saved.
//!
//! Everything is copied, never moved: glean keeps working if it is started
//! again. The log isn't copied. "Start with Windows" moves over in
//! `take_over_autostart`, called by the platform code with the registry.
//!
//! Only call this holding the single-instance lock, which also means glean
//! isn't running (see `platform::tray::single_instance`).

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

/// glean's folders: `%APPDATA%\glean` and `%LOCALAPPDATA%\glean`.
pub struct Legacy {
    pub roaming: PathBuf,
    pub local: PathBuf,
}

impl Legacy {
    fn config_file(&self) -> PathBuf {
        self.roaming.join("glean.toml")
    }

    fn thumbs(&self) -> PathBuf {
        self.local.join("thumbs")
    }
}

/// Where Reverie keeps the same things.
pub struct Targets<'a> {
    /// `%APPDATA%\reverie`. Its absence is what makes a first start.
    pub settings_dir: &'a Path,
    pub config_file: &'a Path,
    pub thumbs: &'a Path,
}

/// What the first start brought across.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Carried {
    /// Reverie's settings folder didn't exist; it does now.
    pub first_start: bool,
    /// glean's settings were copied.
    pub settings: bool,
    /// How many thumbnails were copied.
    pub thumbs: usize,
}

/// On a first start, creates Reverie's settings folder and copies glean's
/// files into it (see the module docs). Does nothing on any later start.
/// A step that fails is logged and never stops Reverie: it starts on its
/// default settings instead.
pub fn carry_over(legacy: &Legacy, to: &Targets) -> Carried {
    if to.settings_dir.exists() {
        return Carried::default();
    }
    let mut carried = Carried { first_start: true, ..Carried::default() };
    if let Err(e) = fs::create_dir_all(to.settings_dir) {
        log::error!("rename: creating {} failed: {e}", to.settings_dir.display());
        return carried;
    }
    match copy_settings(&legacy.config_file(), to.config_file) {
        Ok(copied) => carried.settings = copied,
        Err(e) => log::error!("rename: copying glean's settings failed, so Reverie starts on its defaults: {e}"),
    }
    if carried.settings {
        carried.thumbs = copy_thumbs(&legacy.thumbs(), to.thumbs);
    }
    log::info!("rename: first start: {carried:?}");
    carried
}

/// Copies `from` to `to` if `from` is a file. The copy is written beside
/// `to` and renamed into place, so a crash can't leave half a settings
/// file.
fn copy_settings(from: &Path, to: &Path) -> io::Result<bool> {
    if !from.is_file() {
        return Ok(false);
    }
    let tmp = to.with_extension("toml.tmp");
    let copied = fs::copy(from, &tmp).and_then(|_| fs::rename(&tmp, to));
    if copied.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    copied.map(|()| true)
}

/// Copies the `.jpg` files in `from` that `to` doesn't have yet. Returns
/// how many were copied; failures are logged and skipped.
fn copy_thumbs(from: &Path, to: &Path) -> usize {
    let Ok(entries) = fs::read_dir(from) else { return 0 };
    if let Err(e) = fs::create_dir_all(to) {
        log::warn!("rename: creating {} failed: {e}", to.display());
        return 0;
    }
    let mut copied = 0;
    for entry in entries.flatten() {
        let path = entry.path();
        let is_jpg = path.extension().is_some_and(|x| x.eq_ignore_ascii_case("jpg"));
        let target = to.join(entry.file_name());
        if !is_jpg || !path.is_file() || target.exists() {
            continue;
        }
        match fs::copy(&path, &target) {
            Ok(_) => copied += 1,
            Err(e) => log::warn!("rename: copying {} failed: {e}", path.display()),
        }
    }
    copied
}

/// The command Windows runs at sign-in for an entry under
/// `HKCU\Software\Microsoft\Windows\CurrentVersion\Run`, by value name.
pub trait RunEntries {
    fn exists(&self, name: &str) -> bool;
    fn set(&mut self, name: &str, command: &str) -> anyhow::Result<()>;
    fn delete(&mut self, name: &str) -> anyhow::Result<()>;
}

/// The Run entry's value name: Reverie's, and glean's before the rename.
pub const RUN_VALUE: &str = "Reverie";
pub const GLEAN_RUN_VALUE: &str = "glean";

/// What happened to "Start with Windows".
#[derive(Debug, PartialEq, Eq)]
pub enum Autostart {
    /// glean didn't start with Windows; nothing changed.
    Off,
    /// Reverie starts with Windows instead of glean.
    TakenOver,
    /// Nothing changed, so glean (only) still starts with Windows.
    Failed(String),
}

/// glean's "Start with Windows" entry becomes Reverie's, running `command`
/// (this exe), so the two programs don't both start at sign-in. If either
/// step fails, nothing is left changed: glean keeps starting, Reverie
/// doesn't. Call once, on the first start that copied glean's settings.
pub fn take_over_autostart(run: &mut impl RunEntries, command: &str) -> Autostart {
    if !run.exists(GLEAN_RUN_VALUE) {
        return Autostart::Off;
    }
    if let Err(e) = run.set(RUN_VALUE, command) {
        return Autostart::Failed(format!("adding Reverie's entry: {e:#}"));
    }
    if let Err(e) = run.delete(GLEAN_RUN_VALUE) {
        let undone = run.delete(RUN_VALUE).map_or_else(|e| format!("; removing Reverie's again failed too: {e:#}"), |()| String::new());
        return Autostart::Failed(format!("removing glean's entry: {e:#}{undone}"));
    }
    Autostart::TakenOver
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    struct Scratch(PathBuf);

    impl Scratch {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("reverie-rename-{name}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&dir);
            for sub in ["glean/roaming", "glean/local", "new/local"] {
                fs::create_dir_all(dir.join(sub)).unwrap();
            }
            Self(dir)
        }

        fn legacy(&self) -> Legacy {
            Legacy { roaming: self.0.join("glean/roaming"), local: self.0.join("glean/local") }
        }

        fn settings_dir(&self) -> PathBuf {
            self.0.join("new/roaming")
        }

        fn config(&self) -> PathBuf {
            self.settings_dir().join("reverie.toml")
        }

        fn thumbs(&self) -> PathBuf {
            self.0.join("new/local/thumbs")
        }

        fn carry_over(&self) -> Carried {
            let (dir, config, thumbs) = (self.settings_dir(), self.config(), self.thumbs());
            carry_over(&self.legacy(), &Targets { settings_dir: &dir, config_file: &config, thumbs: &thumbs })
        }

        /// glean's folders as they stand: every file's path and contents.
        fn glean_files(&self) -> BTreeMap<PathBuf, Vec<u8>> {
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
            let mut out = BTreeMap::new();
            walk(&self.0.join("glean"), &mut out);
            out
        }

        /// A glean install: settings, a log, two thumbnails and a buffer.
        fn glean_install(&self) -> &'static str {
            let settings = "[output]\nfolder = \"D:\\\\Clips\"\n";
            let legacy = self.legacy();
            fs::write(legacy.config_file(), settings).unwrap();
            fs::write(legacy.local.join("glean.log"), "log").unwrap();
            fs::write(legacy.local.join("replay.buf"), "buffer").unwrap();
            fs::create_dir_all(legacy.thumbs()).unwrap();
            fs::write(legacy.thumbs().join("a.jpg"), b"a").unwrap();
            fs::write(legacy.thumbs().join("b.jpg"), b"b").unwrap();
            settings
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn copies_glean_settings_on_the_first_start_only() {
        let s = Scratch::new("once");
        let settings = s.glean_install();

        assert_eq!(s.carry_over(), Carried { first_start: true, settings: true, thumbs: 2 });
        assert_eq!(fs::read_to_string(s.config()).unwrap(), settings, "copied unchanged");
        assert_eq!(fs::read(s.thumbs().join("a.jpg")).unwrap(), b"a");
        assert_eq!(fs::read(s.thumbs().join("b.jpg")).unwrap(), b"b");
        // No temp file, no log, no buffer.
        let names: Vec<_> = fs::read_dir(s.settings_dir()).unwrap().map(|e| e.unwrap().file_name()).collect();
        assert_eq!(names, ["reverie.toml"]);
        assert!(!s.0.join("new/local/glean.log").exists() && !s.0.join("new/local/reverie.log").exists());
        assert!(!s.0.join("new/local/replay.buf").exists());

        // The second start finds Reverie's folder and does nothing, even
        // after glean's settings changed.
        fs::write(s.legacy().config_file(), "changed").unwrap();
        fs::write(s.config(), "edited in Reverie").unwrap();
        assert_eq!(s.carry_over(), Carried::default());
        assert_eq!(fs::read_to_string(s.config()).unwrap(), "edited in Reverie");
    }

    #[test]
    fn leaves_glean_files_as_they_were() {
        let s = Scratch::new("untouched");
        s.glean_install();
        let before = s.glean_files();
        assert_eq!(before.len(), 5);
        s.carry_over();
        assert_eq!(s.glean_files(), before);
    }

    #[test]
    fn an_existing_reverie_folder_means_no_copy() {
        let s = Scratch::new("exists");
        s.glean_install();
        // Even an empty one: the settings file was deleted to reset them.
        fs::create_dir_all(s.settings_dir()).unwrap();
        assert_eq!(s.carry_over(), Carried::default());
        assert!(!s.config().exists());
        assert!(!s.thumbs().exists());
    }

    #[test]
    fn without_glean_the_first_start_just_makes_the_folder() {
        let s = Scratch::new("none");
        assert_eq!(s.carry_over(), Carried { first_start: true, settings: false, thumbs: 0 });
        assert!(s.settings_dir().is_dir());
        assert!(!s.config().exists());
        assert_eq!(s.carry_over(), Carried::default());
    }

    #[test]
    fn thumbnails_come_only_with_the_settings_and_never_overwrite() {
        let s = Scratch::new("thumbs");
        s.glean_install();
        fs::create_dir_all(s.thumbs()).unwrap();
        fs::write(s.thumbs().join("a.jpg"), b"Reverie's").unwrap();
        fs::write(s.legacy().thumbs().join("notes.txt"), b"not a thumbnail").unwrap();
        assert_eq!(s.carry_over(), Carried { first_start: true, settings: true, thumbs: 1 });
        assert_eq!(fs::read(s.thumbs().join("a.jpg")).unwrap(), b"Reverie's");
        assert!(!s.thumbs().join("notes.txt").exists());

        // Thumbnails without settings stay behind: the clips folder they
        // belong to isn't Reverie's.
        let s = Scratch::new("thumbs-alone");
        s.glean_install();
        fs::remove_file(s.legacy().config_file()).unwrap();
        assert_eq!(s.carry_over(), Carried { first_start: true, settings: false, thumbs: 0 });
        assert!(!s.thumbs().exists());
    }

    #[test]
    fn a_settings_path_that_isnt_a_file_is_skipped() {
        let s = Scratch::new("dir");
        fs::create_dir_all(s.legacy().config_file()).unwrap();
        assert_eq!(s.carry_over(), Carried { first_start: true, settings: false, thumbs: 0 });
        assert!(!s.config().exists());
    }

    /// Holds glean's settings file so it can't be read: on Windows, open
    /// with no sharing; elsewhere, with its permissions removed.
    fn unreadable(path: &Path) -> impl Drop {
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
    fn an_unreadable_settings_file_doesnt_stop_the_start() {
        let s = Scratch::new("unreadable");
        s.glean_install();
        let config = s.legacy().config_file();
        let guard = unreadable(&config);
        if fs::read(&config).is_ok() {
            // Running with rights that read anything (root): nothing to test.
            return;
        }
        assert_eq!(s.carry_over(), Carried { first_start: true, settings: false, thumbs: 0 });
        assert!(s.settings_dir().is_dir());
        assert!(!s.config().exists());
        assert!(!s.config().with_extension("toml.tmp").exists());
        drop(guard);
    }

    /// Run entries in memory, with steps that can be made to fail.
    #[derive(Default)]
    struct FakeRun {
        values: BTreeMap<String, String>,
        fail_set: bool,
        fail_delete: Option<&'static str>,
    }

    impl RunEntries for FakeRun {
        fn exists(&self, name: &str) -> bool {
            self.values.contains_key(name)
        }
        fn set(&mut self, name: &str, command: &str) -> anyhow::Result<()> {
            anyhow::ensure!(!self.fail_set, "access denied");
            self.values.insert(name.into(), command.into());
            Ok(())
        }
        fn delete(&mut self, name: &str) -> anyhow::Result<()> {
            anyhow::ensure!(self.fail_delete != Some(name), "access denied");
            self.values.remove(name);
            Ok(())
        }
    }

    const EXE: &str = "\"C:\\Tools\\reverie\\reverie.exe\"";

    fn with_glean() -> FakeRun {
        let mut run = FakeRun::default();
        run.values.insert(GLEAN_RUN_VALUE.into(), "\"C:\\Tools\\rewind\\glean.exe\"".into());
        run.values.insert("Discord".into(), "Discord.exe".into());
        run
    }

    #[test]
    fn autostart_moves_from_glean_to_reverie() {
        let mut run = with_glean();
        assert_eq!(take_over_autostart(&mut run, EXE), Autostart::TakenOver);
        assert_eq!(run.values.get(RUN_VALUE).map(String::as_str), Some(EXE));
        assert!(!run.exists(GLEAN_RUN_VALUE));
        assert!(run.exists("Discord"), "other entries stay");
    }

    #[test]
    fn autostart_stays_off_when_glean_had_none() {
        let mut run = FakeRun::default();
        assert_eq!(take_over_autostart(&mut run, EXE), Autostart::Off);
        assert!(run.values.is_empty());
    }

    #[test]
    fn a_failed_autostart_step_leaves_glean_starting() {
        let mut run = FakeRun { fail_set: true, ..with_glean() };
        assert!(matches!(take_over_autostart(&mut run, EXE), Autostart::Failed(_)));
        assert!(run.exists(GLEAN_RUN_VALUE) && !run.exists(RUN_VALUE));

        // glean's entry can't be removed: Reverie's is taken back out, so
        // only one of them starts at sign-in.
        let mut run = FakeRun { fail_delete: Some(GLEAN_RUN_VALUE), ..with_glean() };
        assert!(matches!(take_over_autostart(&mut run, EXE), Autostart::Failed(_)));
        assert!(run.exists(GLEAN_RUN_VALUE) && !run.exists(RUN_VALUE));
    }
}
