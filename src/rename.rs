//! Moving from rewind, glean's name before the rename, to glean: the files
//! rewind kept in its own folders come across on glean's first start.
//!
//! - Settings: `%APPDATA%\rewind\rewind.toml` is copied to glean's settings
//!   file, unless glean already has one. The copy keeps `output.folder`, so
//!   clips keep going where they did (`Videos\rewind` for a default setup).
//!   The old file stays as it was, as a backup.
//! - Gallery thumbnails: rewind's `thumbs` folder is moved to glean's.
//! - A replay buffer file a power cut left in rewind's folder is deleted:
//!   it is rewind's own scratch file, and can be gigabytes.
//!
//! Nothing else is touched: the old log stays where it is. Only call this
//! holding the single-instance lock, which also keeps rewind from running.
//! The exe and the startup entry are renamed in `platform`.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

/// rewind's folders: `%APPDATA%\rewind` and `%LOCALAPPDATA%\rewind`.
pub struct Legacy {
    pub roaming: PathBuf,
    pub local: PathBuf,
}

/// Where glean keeps the same things.
pub struct Targets<'a> {
    pub config_file: &'a Path,
    pub thumbs: &'a Path,
}

/// What came across.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Moved {
    pub settings: bool,
    pub thumbs: bool,
    pub stale_buffer: bool,
}

impl Legacy {
    fn config_file(&self) -> PathBuf {
        self.roaming.join("rewind.toml")
    }

    fn thumbs(&self) -> PathBuf {
        self.local.join("thumbs")
    }

    fn replay_buffer(&self) -> PathBuf {
        self.local.join("replay.buf")
    }
}

/// Brings rewind's files across. Each step is independent: one failing
/// (logged) doesn't stop the others, and none of them ever stops glean.
pub fn migrate(legacy: &Legacy, to: &Targets) -> Moved {
    let mut moved = Moved::default();
    match copy_settings(&legacy.config_file(), to.config_file) {
        Ok(copied) => moved.settings = copied,
        Err(e) => log::error!("rename: copying rewind's settings failed: {e}"),
    }
    let old_thumbs = legacy.thumbs();
    if old_thumbs.is_dir() && !to.thumbs.exists() {
        match fs::rename(&old_thumbs, to.thumbs) {
            Ok(()) => moved.thumbs = true,
            Err(e) => log::warn!("rename: moving rewind's thumbnails failed: {e}"),
        }
    }
    let buffer = legacy.replay_buffer();
    if buffer.is_file() {
        match fs::remove_file(&buffer) {
            Ok(()) => moved.stale_buffer = true,
            Err(e) => log::warn!("rename: deleting rewind's leftover {} failed: {e}", buffer.display()),
        }
    }
    if moved != Moved::default() {
        log::info!("rename: brought rewind's files across: {moved:?}");
    }
    moved
}

/// Copies `from` to `to` unless `to` exists or `from` doesn't. The copy is
/// written beside `to` and renamed into place, so a crash can't leave half
/// a settings file.
fn copy_settings(from: &Path, to: &Path) -> io::Result<bool> {
    if to.exists() || !from.is_file() {
        return Ok(false);
    }
    let tmp = to.with_extension("toml.tmp");
    fs::copy(from, &tmp)?;
    if let Err(e) = fs::rename(&tmp, to) {
        let _ = fs::remove_file(&tmp);
        return Err(e);
    }
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Scratch(PathBuf);

    impl Scratch {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("glean-rename-{name}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&dir);
            for sub in ["old/roaming", "old/local", "new/roaming", "new/local"] {
                fs::create_dir_all(dir.join(sub)).unwrap();
            }
            Self(dir)
        }

        fn legacy(&self) -> Legacy {
            Legacy { roaming: self.0.join("old/roaming"), local: self.0.join("old/local") }
        }

        fn config(&self) -> PathBuf {
            self.0.join("new/roaming/glean.toml")
        }

        fn thumbs(&self) -> PathBuf {
            self.0.join("new/local/thumbs")
        }

        fn migrate(&self) -> Moved {
            let (config, thumbs) = (self.config(), self.thumbs());
            migrate(&self.legacy(), &Targets { config_file: &config, thumbs: &thumbs })
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn brings_everything_across_once() {
        let s = Scratch::new("all");
        let settings = "[output]\nfolder = \"%USERPROFILE%\\\\Videos\\\\rewind\"\n";
        fs::write(s.legacy().config_file(), settings).unwrap();
        fs::create_dir_all(s.legacy().thumbs()).unwrap();
        fs::write(s.legacy().thumbs().join("clip.jpg"), b"jpg").unwrap();
        fs::write(s.legacy().replay_buffer(), b"stale").unwrap();

        assert_eq!(s.migrate(), Moved { settings: true, thumbs: true, stale_buffer: true });
        assert_eq!(fs::read_to_string(s.config()).unwrap(), settings);
        assert_eq!(fs::read(s.thumbs().join("clip.jpg")).unwrap(), b"jpg");
        assert!(!s.legacy().replay_buffer().exists());
        // The old settings stay, as a backup; no temp file is left.
        assert!(s.legacy().config_file().is_file());
        assert!(!s.config().with_extension("toml.tmp").exists());

        // The second start finds nothing to do.
        assert_eq!(s.migrate(), Moved::default());
    }

    #[test]
    fn never_overwrites_glean_files() {
        let s = Scratch::new("keep");
        fs::write(s.legacy().config_file(), "old").unwrap();
        fs::create_dir_all(s.legacy().thumbs()).unwrap();
        fs::write(s.config(), "new").unwrap();
        fs::create_dir_all(s.thumbs()).unwrap();

        assert_eq!(s.migrate(), Moved::default());
        assert_eq!(fs::read_to_string(s.config()).unwrap(), "new");
        assert!(s.legacy().thumbs().is_dir());
    }

    #[test]
    fn nothing_to_bring() {
        let s = Scratch::new("none");
        assert_eq!(s.migrate(), Moved::default());
        assert!(!s.config().exists());
    }
}
