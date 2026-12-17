//! First-run setup: where Reverie's exe lives, and what a copy opened from
//! somewhere else does. The Windows half, which touches files, shortcuts
//! and the registry, is `platform::setup`.
//!
//! - A new user downloads `reverie.exe` and opens it. That copy writes
//!   itself to `%LOCALAPPDATA%\Programs\Reverie\reverie.exe`, starts the
//!   copy there and exits (`Plan::Install`). The copy there becomes
//!   Reverie's home (`Plan::Settle`): it records itself, adds itself to the
//!   Start menu (so searching for Reverie finds it) and to Installed apps,
//!   and turns on "Start with Windows".
//! - A copy that finds Reverie's settings already there belongs to someone
//!   who used Reverie before this existed. It is never moved: it becomes
//!   home where it is, in the Start menu and Installed apps, with "Start
//!   with Windows" as it was.
//! - Opening any other copy later starts the home instead and exits
//!   (`Plan::HandOff`), so there is never a second install and an older
//!   download never replaces a newer one. With nothing recorded, the copy
//!   "Start with Windows" runs, or else one already in the install folder,
//!   is the one started. The home offers a newer version, if there is
//!   one, through its own signed update.
//! - Uninstalling keeps settings, and leaves a note that Reverie was
//!   removed. A download opened while that note and the settings are there
//!   installs again, as for a new user, but keeps the settings and puts
//!   "Start with Windows" back as it was. The installed copy clears the
//!   note once it has settled.
//! - Each start of the home puts its Start menu entry back if it's gone,
//!   and points it at the home if the home moved: there is one entry, and
//!   it opens the copy that runs.
//!
//! A copy that runs under redirected settings folders (the benchmark's) or
//! from cargo's `target` folder skips all of this (`platform::setup`).

use std::path::{Path, PathBuf};

use crate::update::Version;

/// Started by a copy that just put this one in the install folder: wait
/// for that copy to exit, then say Reverie is installed.
pub const AFTER_INSTALL_ARG: &str = "--after-install";

/// Started from Installed apps: remove Reverie.
pub const UNINSTALL_ARG: &str = "--uninstall";

/// How this process was started.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Start {
    /// By the user, a shortcut or "Start with Windows".
    Opened,
    /// By the previous version, at the end of an update.
    AfterUpdate,
    /// After a crash, by Reverie or by Windows.
    AfterCrash,
    /// By the copy that installed this one (`AFTER_INSTALL_ARG`).
    AfterInstall,
}

/// What a starting copy knows about where Reverie is.
#[derive(Debug)]
pub struct Facts<'a> {
    /// This process's exe.
    pub me: &'a Path,
    /// The home's exe as recorded, if one is recorded and its file exists.
    pub home: Option<&'a Path>,
    /// This account can write in the home's folder, so it can update
    /// itself there.
    pub home_writable: bool,
    /// The exe "Start with Windows" runs, if the entry exists, its file
    /// does too, and it is Reverie's.
    pub run_entry: Option<&'a Path>,
    /// This account can write in `run_entry`'s folder.
    pub run_writable: bool,
    /// Where a new install goes: `%LOCALAPPDATA%\Programs\Reverie\reverie.exe`.
    pub install_exe: &'a Path,
    /// `install_exe` exists: a copy is installed there, recorded or not.
    pub installed: bool,
    /// Reverie's settings file exists: Reverie ran on this account before.
    pub has_settings: bool,
    /// glean's settings file exists: its import brings "Start with
    /// Windows" across as glean had it (`crate::rename`).
    pub glean_settings: bool,
    /// The note uninstall leaves: Reverie was removed, and whether "Start
    /// with Windows" was on then. It counts only while the settings are
    /// still there; without them this is a new user.
    pub removed: Option<bool>,
    pub start: Start,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Plan {
    /// Another copy is Reverie's: start it and exit.
    HandOff(PathBuf),
    /// Write this exe to the install folder, start it there and exit.
    Install,
    /// This copy becomes Reverie's home, where it is. `autostart` turns on
    /// "Start with Windows": only for a new user who isn't coming from
    /// glean, on a start they made (an update or a crash restart never
    /// turns it on).
    Settle { autostart: bool },
    /// This copy is the home: keep its entries up to date.
    Refresh,
    /// Run here and change nothing: another copy is home, but this one was
    /// started by an update or after a crash, so it is the one running.
    Stay,
}

pub fn plan(f: &Facts) -> Plan {
    let opened = f.start == Start::Opened;
    // A copy in a folder this account can't change can't update itself:
    // the copy the user opened (a newer download, or a copy moved somewhere
    // they own) takes its place, as if it weren't there, and so does the
    // copy that one installs.
    if let Some(home) = f.home {
        if same_path(home, f.me) {
            return Plan::Refresh;
        }
        if f.home_writable {
            return if opened { Plan::HandOff(home.to_path_buf()) } else { Plan::Stay };
        }
        if !opened && f.start != Start::AfterInstall {
            return Plan::Stay;
        }
    }
    let stuck = |p: &Path| {
        (!f.home_writable && f.home.is_some_and(|h| same_path(h, p)))
            || (!f.run_writable && f.run_entry.is_some_and(|r| same_path(r, p)))
    };
    // No home recorded: "Start with Windows" names the copy a user of an
    // earlier version runs, if it is on. Without it, a copy already in the
    // install folder is the one to start: it is never written over, so an
    // older download can't replace it.
    if opened {
        match f.run_entry.filter(|run| !stuck(run)) {
            Some(run) if !same_path(run, f.me) => return Plan::HandOff(run.to_path_buf()),
            None if f.installed && !same_path(f.install_exe, f.me) && !stuck(f.install_exe) => {
                return Plan::HandOff(f.install_exe.to_path_buf());
            }
            _ => {}
        }
    }
    // A copy "Start with Windows" runs is an existing one, settings or not:
    // it isn't moved, and doesn't write over the install folder. Settings
    // make an existing user too, unless Reverie was removed since.
    let removed = f.removed.filter(|_| f.has_settings);
    let starts_with_windows = f.run_entry.is_some_and(|run| same_path(run, f.me));
    let existing = f.has_settings && removed.is_none();
    if !opened || existing || starts_with_windows || same_path(f.me, f.install_exe) {
        let asked = matches!(f.start, Start::Opened | Start::AfterInstall);
        let autostart = match removed {
            Some(was_on) => was_on,
            None => !f.has_settings && !f.glean_settings,
        };
        return Plan::Settle { autostart: asked && autostart };
    }
    Plan::Install
}

/// Whether two Windows paths name the same file: case and slashes aside.
/// Both should be full paths, as `std::fs::canonicalize` gives them.
pub fn same_path(a: &Path, b: &Path) -> bool {
    let norm = |p: &Path| {
        let s = p.to_string_lossy().replace('/', "\\").to_lowercase();
        let s = s.strip_prefix("\\\\?\\").map(str::to_string).unwrap_or(s);
        s.trim_end_matches('\\').to_string()
    };
    norm(a) == norm(b)
}

/// The exe a Run entry's command starts: `"C:\path\reverie.exe"`, with or
/// without quotes and arguments.
pub fn run_command_exe(command: &str) -> Option<PathBuf> {
    let c = command.trim();
    let exe = if let Some(rest) = c.strip_prefix('"') {
        &rest[..rest.find('"')?]
    } else {
        let end = c.to_ascii_lowercase().find(".exe")? + 4;
        &c[..end]
    };
    (!exe.is_empty()).then(|| PathBuf::from(exe))
}

/// The command a Run entry or the Installed apps entry uses to start `exe`.
pub fn quoted(exe: &Path) -> String {
    format!("\"{}\"", exe.display())
}

/// Whether `exe` is a build in cargo's `target` folder, such as
/// `target\release\reverie.exe`: a developer's copy, which never installs
/// itself or hands off to the installed one.
pub fn is_cargo_build(exe: &Path) -> bool {
    let s = exe.to_string_lossy().to_lowercase();
    let parts: Vec<&str> = s.split(['\\', '/']).filter(|p| !p.is_empty()).collect();
    let Some((_, dirs)) = parts.split_last() else { return false };
    let in_profile = dirs.last().is_some_and(|d| *d == "debug" || *d == "release");
    in_profile && dirs.contains(&"target")
}

/// A version in a message's 64-bit argument, 20 bits each.
pub fn pack_version(v: Version) -> u64 {
    let part = |n: u64| n.min(0xF_FFFF);
    (part(v.major) << 40) | (part(v.minor) << 20) | part(v.patch)
}

pub fn unpack_version(n: u64) -> Version {
    Version { major: (n >> 40) & 0xF_FFFF, minor: (n >> 20) & 0xF_FFFF, patch: n & 0xF_FFFF }
}

#[cfg(test)]
mod tests {
    use super::*;

    const INSTALL: &str = r"C:\Users\a\AppData\Local\Programs\Reverie\reverie.exe";
    const DOWNLOAD: &str = r"C:\Users\a\Downloads\reverie.exe";
    const TOOLS: &str = r"C:\Tools\reverie\reverie.exe";

    struct F {
        me: &'static str,
        home: Option<&'static str>,
        stuck: bool,
        run: Option<&'static str>,
        run_stuck: bool,
        installed: bool,
        settings: bool,
        glean: bool,
        removed: Option<bool>,
        start: Start,
    }

    impl F {
        fn new(me: &'static str) -> Self {
            Self { me, home: None, stuck: false, run: None, run_stuck: false, installed: false, settings: false, glean: false, removed: None, start: Start::Opened }
        }

        fn plan(&self) -> Plan {
            let (me, install) = (PathBuf::from(self.me), PathBuf::from(INSTALL));
            let home = self.home.map(PathBuf::from);
            let run = self.run.map(PathBuf::from);
            plan(&Facts {
                me: &me,
                home: home.as_deref(),
                home_writable: !self.stuck,
                run_entry: run.as_deref(),
                run_writable: !self.run_stuck,
                install_exe: &install,
                installed: self.installed || self.me == INSTALL,
                has_settings: self.settings,
                glean_settings: self.glean,
                removed: self.removed,
                start: self.start,
            })
        }
    }

    const NEW: Plan = Plan::Settle { autostart: true };
    const EXISTING: Plan = Plan::Settle { autostart: false };

    #[test]
    fn a_new_user_installs_then_settles_in_the_install_folder() {
        assert_eq!(F::new(DOWNLOAD).plan(), Plan::Install);
        // The installed copy, started by the download.
        assert_eq!(F { start: Start::AfterInstall, ..F::new(INSTALL) }.plan(), NEW);
        // Put there by hand, or the record was lost: settles there too.
        assert_eq!(F::new(INSTALL).plan(), NEW);
    }

    #[test]
    fn a_glean_user_installs_without_turning_on_start_with_windows() {
        assert_eq!(F { glean: true, ..F::new(DOWNLOAD) }.plan(), Plan::Install);
        let installed = F { glean: true, start: Start::AfterInstall, ..F::new(INSTALL) };
        assert_eq!(installed.plan(), EXISTING);
    }

    #[test]
    fn an_existing_copy_stays_where_it_is() {
        // Updated in place from 0.6.0, with or without "Start with Windows".
        for run in [None, Some(TOOLS)] {
            let updated = F { settings: true, run, start: Start::AfterUpdate, ..F::new(TOOLS) };
            assert_eq!(updated.plan(), EXISTING);
            assert_eq!(F { settings: true, run, ..F::new(TOOLS) }.plan(), EXISTING);
        }
        // An existing user's copy in Downloads is not moved either.
        assert_eq!(F { settings: true, ..F::new(DOWNLOAD) }.plan(), EXISTING);
        // Restarted after a crash before anything was recorded.
        assert_eq!(F { settings: true, start: Start::AfterCrash, ..F::new(TOOLS) }.plan(), EXISTING);
    }

    #[test]
    fn only_a_start_the_user_made_turns_on_start_with_windows() {
        // No settings yet, but an update or a crash restart started it: the
        // user didn't just open Reverie, so it stays as it is.
        for start in [Start::AfterUpdate, Start::AfterCrash] {
            assert_eq!(F { start, ..F::new(TOOLS) }.plan(), EXISTING);
            assert_eq!(F { start, ..F::new(INSTALL) }.plan(), EXISTING);
        }
        assert_eq!(F::new(INSTALL).plan(), NEW);
    }

    #[test]
    fn an_unrecorded_install_is_started_not_written_over() {
        // The record is gone, or another download is opened while the first
        // one installs: the copy in the install folder is the one to start.
        for settings in [false, true] {
            let f = F { installed: true, settings, ..F::new(DOWNLOAD) };
            assert_eq!(f.plan(), Plan::HandOff(PathBuf::from(INSTALL)));
        }
        // "Start with Windows" names the copy to start, when it is on.
        let f = F { installed: true, run: Some(TOOLS), settings: true, ..F::new(DOWNLOAD) };
        assert_eq!(f.plan(), Plan::HandOff(PathBuf::from(TOOLS)));
        // The copy it names settles where it is, even without settings,
        // and never writes over the install folder.
        let f = F { installed: true, run: Some(TOOLS), settings: true, ..F::new(TOOLS) };
        assert_eq!(f.plan(), EXISTING);
        for installed in [false, true] {
            let f = F { installed, run: Some(DOWNLOAD), ..F::new(DOWNLOAD) };
            assert!(matches!(f.plan(), Plan::Settle { .. }), "{:?}", f.plan());
        }
    }

    #[test]
    fn opening_another_copy_starts_the_home() {
        for home in [INSTALL, TOOLS] {
            for settings in [false, true] {
                let f = F { home: Some(home), settings, ..F::new(DOWNLOAD) };
                assert_eq!(f.plan(), Plan::HandOff(PathBuf::from(home)));
            }
        }
        // Started by its own update or after its own crash, it is the copy
        // running: it runs and changes nothing.
        for start in [Start::AfterUpdate, Start::AfterCrash] {
            assert_eq!(F { home: Some(INSTALL), settings: true, start, ..F::new(DOWNLOAD) }.plan(), Plan::Stay);
        }
    }

    #[test]
    fn a_home_that_can_t_update_itself_gives_way_to_the_copy_opened() {
        // In a folder the account can't change, with "Start with Windows"
        // naming it too: an existing user's download settles where it is.
        let f = F { home: Some(TOOLS), stuck: true, run: Some(TOOLS), settings: true, ..F::new(DOWNLOAD) };
        assert_eq!(f.plan(), EXISTING);
        // Or goes to the install folder, for someone with no settings.
        assert_eq!(F { home: Some(TOOLS), stuck: true, ..F::new(DOWNLOAD) }.plan(), Plan::Install);
        // An update or crash restart of another copy still just runs.
        let f = F { home: Some(TOOLS), stuck: true, settings: true, start: Start::AfterCrash, ..F::new(DOWNLOAD) };
        assert_eq!(f.plan(), Plan::Stay);
        // The home itself refreshes.
        assert_eq!(F { home: Some(TOOLS), stuck: true, settings: true, ..F::new(TOOLS) }.plan(), Plan::Refresh);
        // The copy a new user's download installs settles in its place.
        let f = F { home: Some(TOOLS), stuck: true, start: Start::AfterInstall, ..F::new(INSTALL) };
        assert_eq!(f.plan(), NEW);
        // Nor is an unrecorded copy that can't update handed off to: a 0.6.0
        // user's, which "Start with Windows" runs from a folder they can't
        // change, or one in the install folder.
        let f = F { run: Some(TOOLS), run_stuck: true, settings: true, ..F::new(DOWNLOAD) };
        assert_eq!(f.plan(), EXISTING);
        let f = F { run: Some(INSTALL), run_stuck: true, installed: true, settings: true, ..F::new(DOWNLOAD) };
        assert_eq!(f.plan(), EXISTING);
    }

    #[test]
    fn a_removed_reverie_installs_again_with_its_settings() {
        // Opened after an uninstall that kept the settings: it installs, and
        // the installed copy puts "Start with Windows" back as it was.
        for was_on in [false, true] {
            let f = F { settings: true, removed: Some(was_on), ..F::new(DOWNLOAD) };
            assert_eq!(f.plan(), Plan::Install);
            let installed = F { start: Start::AfterInstall, ..F { me: INSTALL, ..f } };
            assert_eq!(installed.plan(), Plan::Settle { autostart: was_on });
        }
        // The settings were cleaned away too: a new user, as without the note.
        let f = F { removed: Some(false), start: Start::AfterInstall, ..F::new(INSTALL) };
        assert_eq!(f.plan(), NEW);
        // Started by an update or after a crash, a copy still isn't moved, and
        // doesn't turn "Start with Windows" on.
        for start in [Start::AfterUpdate, Start::AfterCrash] {
            let f = F { settings: true, removed: Some(true), start, ..F::new(TOOLS) };
            assert_eq!(f.plan(), EXISTING);
        }
        // A working copy to start is still started.
        let f = F { home: Some(TOOLS), settings: true, removed: Some(true), ..F::new(DOWNLOAD) };
        assert_eq!(f.plan(), Plan::HandOff(PathBuf::from(TOOLS)));
        let f = F { run: Some(TOOLS), settings: true, removed: Some(true), ..F::new(DOWNLOAD) };
        assert_eq!(f.plan(), Plan::HandOff(PathBuf::from(TOOLS)));
        let f = F { installed: true, settings: true, removed: Some(true), ..F::new(DOWNLOAD) };
        assert_eq!(f.plan(), Plan::HandOff(PathBuf::from(INSTALL)));
    }

    #[test]
    fn the_home_refreshes() {
        for start in [Start::Opened, Start::AfterUpdate, Start::AfterCrash, Start::AfterInstall] {
            assert_eq!(F { home: Some(TOOLS), settings: true, start, ..F::new(TOOLS) }.plan(), Plan::Refresh);
        }
        // Case and slashes don't make it another copy.
        let f = F { home: Some(r"c:/tools/REVERIE/reverie.exe"), settings: true, ..F::new(TOOLS) };
        assert_eq!(f.plan(), Plan::Refresh);
    }

    #[test]
    fn an_unrecorded_copy_that_starts_with_windows_is_the_one_to_start() {
        // An existing user's 0.6.0, still not updated, and a new download.
        assert_eq!(F { run: Some(TOOLS), settings: true, ..F::new(DOWNLOAD) }.plan(), Plan::HandOff(PathBuf::from(TOOLS)));
        // An update of the download itself doesn't hand off: it's running.
        let updated = F { run: Some(TOOLS), settings: true, start: Start::AfterUpdate, ..F::new(DOWNLOAD) };
        assert_eq!(updated.plan(), EXISTING);
    }

    #[test]
    fn a_hand_off_never_hands_back() {
        // Whatever this copy hands off to settles or refreshes there.
        let cases = [
            F { home: Some(INSTALL), ..F::new(DOWNLOAD) },
            F { run: Some(TOOLS), settings: true, ..F::new(DOWNLOAD) },
            F { installed: true, ..F::new(DOWNLOAD) },
            F { installed: true, ..F::new(TOOLS) },
            F { installed: true, run: Some(TOOLS), settings: true, ..F::new(DOWNLOAD) },
            F { installed: true, run: Some(TOOLS), settings: true, ..F::new(INSTALL) },
        ];
        for f in cases {
            let Plan::HandOff(to) = f.plan() else { panic!("{} hands off", f.me) };
            let to: &'static str = Box::leak(to.to_string_lossy().into_owned().into_boxed_str());
            let there = F { me: to, ..f };
            assert!(matches!(there.plan(), Plan::Refresh | Plan::Settle { .. }), "{:?}", there.plan());
        }
    }

    #[test]
    fn same_path_ignores_case_slashes_and_the_long_path_prefix() {
        let p = |s: &str| PathBuf::from(s);
        assert!(same_path(&p(r"C:\Tools\reverie\reverie.exe"), &p(r"c:\tools\Reverie\REVERIE.EXE")));
        assert!(same_path(&p(r"\\?\C:\Tools\reverie\reverie.exe"), &p("C:/Tools/reverie/reverie.exe")));
        assert!(!same_path(&p(r"C:\Tools\reverie\reverie.exe"), &p(r"C:\Tools\reverie2\reverie.exe")));
        assert!(!same_path(&p(r"C:\Tools\reverie\reverie.exe"), &p(r"C:\Tools\reverie\reverie (1).exe")));
    }

    #[test]
    fn reads_the_exe_from_a_run_command() {
        let exe = |s: &str| run_command_exe(s).map(|p| p.to_string_lossy().into_owned());
        assert_eq!(exe(r#""C:\Tools\reverie\reverie.exe""#).as_deref(), Some(r"C:\Tools\reverie\reverie.exe"));
        assert_eq!(exe(r#""C:\My Apps\reverie.exe" --flag"#).as_deref(), Some(r"C:\My Apps\reverie.exe"));
        assert_eq!(exe(r"C:\Tools\reverie\reverie.EXE --flag").as_deref(), Some(r"C:\Tools\reverie\reverie.EXE"));
        assert_eq!(exe(""), None);
        assert_eq!(exe(r#""""#), None);
        assert_eq!(exe(r#""C:\unterminated"#), None);
        assert_eq!(exe("notepad"), None);
        assert_eq!(quoted(Path::new(r"C:\My Apps\reverie.exe")), r#""C:\My Apps\reverie.exe""#);
    }

    #[test]
    fn knows_a_cargo_build() {
        assert!(is_cargo_build(Path::new(r"C:\Tools\reverie-build\target\release\reverie.exe")));
        assert!(is_cargo_build(Path::new(r"C:\src\reverie\target\x86_64-pc-windows-msvc\debug\reverie.exe")));
        assert!(is_cargo_build(Path::new("/home/x/reverie/target/debug/reverie.exe")));
        assert!(!is_cargo_build(Path::new(INSTALL)));
        assert!(!is_cargo_build(Path::new(TOOLS)));
        assert!(!is_cargo_build(Path::new(r"C:\release\reverie.exe")));
        assert!(!is_cargo_build(Path::new(r"C:\target\reverie.exe")));
    }

    #[test]
    fn versions_survive_a_message() {
        for v in ["0.6.0", "0.7.12", "1.0.0", "1048575.1048575.1048575"] {
            let v = Version::parse(v).unwrap();
            assert_eq!(unpack_version(pack_version(v)), v);
        }
        let v = unpack_version(pack_version(Version::parse("0.7.0").unwrap()));
        assert!(v > Version::parse("0.6.9").unwrap());
    }
}
