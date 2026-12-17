//! First-run setup on Windows: the files, shortcuts and registry entries
//! behind `crate::setup`, which decides what happens.
//!
//! Everything here is per-user and needs no admin rights: the install
//! folder is `%LOCALAPPDATA%\Programs\Reverie`, the Start menu entry is a
//! `Reverie.lnk` shortcut in the user's own Start menu folder (which is what
//! Windows search finds), and the registry entries are under
//! `HKEY_CURRENT_USER`:
//! - `Software\Reverie`: the record. `Exe` is the home's exe. After an
//!   uninstall, `Removed` (1) and `RemovedStartWithWindows` (0 or 1) are
//!   the note that Reverie was removed with its settings kept: Reverie's
//!   own key, with nothing in it of anyone else's to clean, and gone if a
//!   cleanup tool removes Reverie's leftovers, which then makes the next
//!   download a new user's.
//! - `Software\Microsoft\Windows\CurrentVersion\Uninstall\Reverie`: the
//!   entry in Installed apps, whose Uninstall runs `reverie.exe --uninstall`.
//! - `Software\Microsoft\Windows\CurrentVersion\Run`, value `Reverie`:
//!   "Start with Windows", as `tray` sets it.
//!
//! A second Reverie that finds one running asks it to open the overlay
//! with a message to its tray window (`show_running`). Nothing here opens
//! another process or touches anything that isn't Reverie's (ANTICHEAT.md).

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use windows::Win32::Foundation::{ERROR_FILE_NOT_FOUND, HWND, LPARAM, WPARAM};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoCreateInstance, CoInitializeEx,
    CoTaskMemFree, CoUninitialize, IPersistFile, STGM_READ,
};
use windows::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, KEY_READ, KEY_SET_VALUE, REG_DWORD, REG_OPTION_NON_VOLATILE, REG_SZ, RRF_RT_REG_DWORD, RRF_RT_REG_EXPAND_SZ,
    RRF_RT_REG_SZ, RegCloseKey, RegCreateKeyExW, RegDeleteKeyW, RegDeleteTreeW, RegDeleteValueW, RegGetValueW,
    RegOpenKeyExW, RegQueryInfoKeyW, RegSetValueExW,
};
use windows::Win32::UI::Shell::{
    FOLDERID_LocalAppData, FOLDERID_Programs, FOLDERID_RoamingAppData, FOLDERID_UserProgramFiles,
    IShellLinkW, KF_FLAG_CREATE, KF_FLAG_DEFAULT, KNOWN_FOLDER_FLAG, SHGetKnownFolderPath, ShellLink,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AllowSetForegroundWindow, FindWindowW, GetWindowThreadProcessId, IDYES, MB_DEFBUTTON2, MB_ICONINFORMATION,
    MB_ICONQUESTION, MB_ICONWARNING, MB_OK, MB_SETFOREGROUND, MB_YESNO, MESSAGEBOX_STYLE, MessageBoxW,
    RegisterWindowMessageW, SMTO_ABORTIFHUNG, SendMessageTimeoutW,
};
use windows::core::{GUID, HSTRING, PCWSTR, w};

use super::paths::{Dirs, expand};
use super::tray;
use super::updater::{retry, write_synced};
use crate::setup::{Facts, Plan, Start, is_cargo_build, pack_version, quoted, run_command_exe, same_path};
use crate::update::{CURRENT_VERSION, Version};

/// The message a starting Reverie sends a running one's tray window
/// (`RegisterWindowMessageW`, so every copy gets the same number).
/// WPARAM is a command; LPARAM the sender's version (`pack_version`).
pub const SIGNAL_NAME: &str = "reverie-instance-signal";
/// Open the overlay.
pub const SIGNAL_SHOW: usize = 1;
/// Exit, for the uninstaller.
pub const SIGNAL_EXIT: usize = 2;
/// What a Reverie that understood the message answers. Versions before
/// this message answer 0.
pub const SIGNAL_ANSWER: isize = 0x5245_5645;

/// How long the old copy watches the one it started (as the updater does).
const LAUNCH_WATCH: Duration = Duration::from_millis(1500);

const STATE_KEY: &str = "Software\\Reverie";
const UNINSTALL_KEY: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Uninstall\\Reverie";
const RUN_KEY: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Run";
const SHORTCUT_NAME: &str = "Reverie.lnk";
const SHORTCUT_TIP: &str = "Reverie: always-on replay buffer and recorder";

/// Where setup's files and registry entries are. Tests point these at
/// temporary folders and keys of their own.
#[derive(Clone, Debug)]
pub struct Places {
    pub state_key: String,
    pub uninstall_key: String,
    pub run_key: String,
    pub run_value: String,
    /// The install folder's exe: `%LOCALAPPDATA%\Programs\Reverie\reverie.exe`.
    pub install_exe: PathBuf,
    /// The Start menu shortcut, in the user's Start menu Programs folder.
    pub start_menu: PathBuf,
}

impl Places {
    /// The account's own. If Windows can't say where a folder is, its
    /// usual place under `%LOCALAPPDATA%` or `%APPDATA%` is used.
    pub fn real() -> Self {
        let programs = known_folder(&FOLDERID_UserProgramFiles, KF_FLAG_CREATE)
            .unwrap_or_else(|_| PathBuf::from(expand("%LOCALAPPDATA%")).join("Programs"));
        let start_menu = known_folder(&FOLDERID_Programs, KF_FLAG_DEFAULT)
            .unwrap_or_else(|_| PathBuf::from(expand("%APPDATA%")).join(r"Microsoft\Windows\Start Menu\Programs"));
        Self {
            state_key: STATE_KEY.into(),
            uninstall_key: UNINSTALL_KEY.into(),
            run_key: RUN_KEY.into(),
            run_value: tray::RUN_VALUE.into(),
            install_exe: programs.join("Reverie").join("reverie.exe"),
            start_menu: start_menu.join(SHORTCUT_NAME),
        }
    }
}

fn known_folder(id: &GUID, flags: KNOWN_FOLDER_FLAG) -> Result<PathBuf> {
    unsafe {
        let p = SHGetKnownFolderPath(id, flags, None)?;
        let path = p.to_string();
        CoTaskMemFree(Some(p.0 as *const _));
        Ok(PathBuf::from(path?))
    }
}

/// `p` as a full path without the `\\?\` prefix `canonicalize` adds, or
/// as it is if it can't be resolved.
pub fn full_path(p: &Path) -> PathBuf {
    match fs::canonicalize(p) {
        Ok(c) => {
            let s = c.to_string_lossy();
            match s.strip_prefix(r"\\?\") {
                Some(rest) if !rest.starts_with("UNC\\") => PathBuf::from(rest),
                _ => c,
            }
        }
        Err(_) => p.to_path_buf(),
    }
}

// ---------------------------------------------------------------------------
// The registry.

/// A key under `HKEY_CURRENT_USER`.
struct Key(HKEY);

impl Key {
    /// None if the key doesn't exist.
    fn open(path: &str) -> Result<Option<Self>> {
        let mut key = HKEY::default();
        let r = unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, &HSTRING::from(path), None, KEY_READ | KEY_SET_VALUE, &mut key) };
        if r == ERROR_FILE_NOT_FOUND {
            return Ok(None);
        }
        r.ok().with_context(|| format!("opening HKCU\\{path}"))?;
        Ok(Some(Self(key)))
    }

    fn create(path: &str) -> Result<Self> {
        let mut key = HKEY::default();
        unsafe {
            RegCreateKeyExW(
                HKEY_CURRENT_USER,
                &HSTRING::from(path),
                None,
                PCWSTR::null(),
                REG_OPTION_NON_VOLATILE,
                KEY_READ | KEY_SET_VALUE,
                None,
                &mut key,
                None,
            )
        }
        .ok()
        .with_context(|| format!("creating HKCU\\{path}"))?;
        Ok(Self(key))
    }

    /// A string value (REG_SZ, or REG_EXPAND_SZ expanded).
    fn string(&self, name: &str) -> Option<String> {
        let name = HSTRING::from(name);
        let mut size = 0u32;
        let flags = RRF_RT_REG_SZ | RRF_RT_REG_EXPAND_SZ;
        unsafe { RegGetValueW(self.0, PCWSTR::null(), &name, flags, None, None, Some(&mut size)) }.ok().ok()?;
        let mut buf = vec![0u16; (size as usize).div_ceil(2)];
        let r = unsafe { RegGetValueW(self.0, PCWSTR::null(), &name, flags, None, Some(buf.as_mut_ptr().cast()), Some(&mut size)) };
        r.ok().ok()?;
        let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        Some(String::from_utf16_lossy(&buf[..len]))
    }

    fn set_string(&self, name: &str, value: &str) -> Result<()> {
        let wide: Vec<u16> = value.encode_utf16().chain(std::iter::once(0)).collect();
        let bytes = unsafe { std::slice::from_raw_parts(wide.as_ptr().cast::<u8>(), wide.len() * 2) };
        unsafe { RegSetValueExW(self.0, &HSTRING::from(name), None, REG_SZ, Some(bytes)) }.ok().with_context(|| format!("writing {name}"))?;
        Ok(())
    }

    fn dword(&self, name: &str) -> Option<u32> {
        let mut value = 0u32;
        let mut size = 4u32;
        let r = unsafe {
            RegGetValueW(self.0, PCWSTR::null(), &HSTRING::from(name), RRF_RT_REG_DWORD, None, Some((&raw mut value).cast()), Some(&mut size))
        };
        r.is_ok().then_some(value)
    }

    fn set_dword(&self, name: &str, value: u32) -> Result<()> {
        unsafe { RegSetValueExW(self.0, &HSTRING::from(name), None, REG_DWORD, Some(&value.to_le_bytes())) }
            .ok()
            .with_context(|| format!("writing {name}"))?;
        Ok(())
    }

    /// Whether the key has no values and no subkeys.
    fn is_empty(&self) -> bool {
        let (mut keys, mut values) = (0u32, 0u32);
        let r = unsafe {
            RegQueryInfoKeyW(self.0, None, None, None, Some(&mut keys), None, None, Some(&mut values), None, None, None, None)
        };
        r.is_ok() && keys == 0 && values == 0
    }

    /// Fine if it's already gone.
    fn delete_value(&self, name: &str) -> Result<()> {
        let r = unsafe { RegDeleteValueW(self.0, &HSTRING::from(name)) };
        if r == ERROR_FILE_NOT_FOUND {
            return Ok(());
        }
        r.ok().with_context(|| format!("deleting {name}"))?;
        Ok(())
    }
}

impl Drop for Key {
    fn drop(&mut self) {
        unsafe {
            let _ = RegCloseKey(self.0);
        }
    }
}

/// Deletes a key and everything in it; fine if it's already gone.
fn delete_key(path: &str) -> Result<()> {
    let r = unsafe { RegDeleteTreeW(HKEY_CURRENT_USER, &HSTRING::from(path)) };
    if r == ERROR_FILE_NOT_FOUND {
        return Ok(());
    }
    r.ok().with_context(|| format!("deleting HKCU\\{path}"))?;
    Ok(())
}

/// Deletes the record: its `Exe`, then the key if nothing else is in it
/// (another app may keep settings of its own under the same name).
fn delete_record(places: &Places) -> Result<()> {
    delete_state(places, &["Exe"])
}

const REMOVED: &str = "Removed";
const REMOVED_AUTOSTART: &str = "RemovedStartWithWindows";

/// The note uninstall leaves: Reverie was removed with its settings kept,
/// and whether "Start with Windows" was on (`crate::setup::Facts::removed`).
fn read_removed(places: &Places) -> Option<bool> {
    let key = Key::open(&places.state_key).ok()??;
    (key.dword(REMOVED) == Some(1)).then(|| key.dword(REMOVED_AUTOSTART) == Some(1))
}

fn write_removed(places: &Places, autostart: bool) -> Result<()> {
    let key = Key::create(&places.state_key)?;
    key.set_dword(REMOVED_AUTOSTART, u32::from(autostart))?;
    key.set_dword(REMOVED, 1)
}

fn clear_removed(places: &Places) -> Result<()> {
    delete_state(places, &[REMOVED, REMOVED_AUTOSTART])
}

/// Deletes these values from Reverie's key, then the key if it's empty.
fn delete_state(places: &Places, names: &[&str]) -> Result<()> {
    let Some(key) = Key::open(&places.state_key)? else { return Ok(()) };
    for name in names {
        key.delete_value(name)?;
    }
    if key.is_empty() {
        drop(key);
        let r = unsafe { RegDeleteKeyW(HKEY_CURRENT_USER, &HSTRING::from(places.state_key.as_str())) };
        if r != ERROR_FILE_NOT_FOUND {
            r.ok().with_context(|| format!("deleting HKCU\\{}", places.state_key))?;
        }
    }
    Ok(())
}

/// The home's exe, as recorded.
pub fn read_record(places: &Places) -> Option<PathBuf> {
    let key = Key::open(&places.state_key).ok()??;
    key.string("Exe").filter(|s| !s.is_empty()).map(PathBuf::from)
}

fn write_record(places: &Places, exe: &Path) -> Result<()> {
    Key::create(&places.state_key)?.set_string("Exe", &exe.to_string_lossy())
}

/// The entry in Settings > Apps > Installed apps. An entry of the same name
/// that isn't Reverie's is left alone (`Ok(false)`).
fn write_uninstall_entry(places: &Places, exe: &Path) -> Result<bool> {
    if Key::open(&places.uninstall_key)?.is_some() && uninstall_entry_exe(places).is_none() {
        log::warn!("setup: HKCU\\{} is another app's: left alone", places.uninstall_key);
        return Ok(false);
    }
    let key = Key::create(&places.uninstall_key)?;
    let dir = exe.parent().map(|d| d.to_string_lossy().into_owned()).unwrap_or_default();
    key.set_string("DisplayName", "Reverie")?;
    key.set_string("DisplayVersion", CURRENT_VERSION)?;
    key.set_string("DisplayIcon", &format!("{},0", exe.display()))?;
    key.set_string("InstallLocation", &dir)?;
    key.set_string("UninstallString", &format!("{} {}", quoted(exe), crate::setup::UNINSTALL_ARG))?;
    key.set_string("URLInfoAbout", crate::update::HOME_PAGE)?;
    key.set_dword("NoModify", 1)?;
    key.set_dword("NoRepair", 1)?;
    let kb = fs::metadata(exe).map(|m| m.len().div_ceil(1024)).unwrap_or(0);
    key.set_dword("EstimatedSize", u32::try_from(kb).unwrap_or(u32::MAX))?;
    Ok(true)
}

/// The exe the Installed apps entry removes, if the entry is Reverie's:
/// named Reverie, with an UninstallString of `"<exe>" --uninstall`, as
/// `write_uninstall_entry` writes them.
fn uninstall_entry_exe(places: &Places) -> Option<PathBuf> {
    let key = Key::open(&places.uninstall_key).ok()??;
    let command = key.string("UninstallString")?;
    let exe = run_command_exe(&command)?;
    let ours = key.string("DisplayName").as_deref() == Some("Reverie")
        && command.trim() == format!("{} {}", quoted(&exe), crate::setup::UNINSTALL_ARG);
    ours.then_some(exe)
}

/// The exe "Start with Windows" runs, if the entry exists.
fn run_entry(places: &Places) -> Option<PathBuf> {
    let key = Key::open(&places.run_key).ok()??;
    run_command_exe(&key.string(&places.run_value)?)
}

fn set_run_entry(places: &Places, exe: &Path) -> Result<()> {
    Key::create(&places.run_key)?.set_string(&places.run_value, &quoted(exe))
}

// ---------------------------------------------------------------------------
// Shortcuts.

/// COM for the shell link object, on the calling thread. `setup` runs
/// these on a thread of its own, so the apartment is its to choose.
struct Com;

impl Com {
    fn init() -> Self {
        let _ = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) };
        Com
    }
}

impl Drop for Com {
    fn drop(&mut self) {
        unsafe { CoUninitialize() };
    }
}

/// Writes a shortcut to `exe` at `lnk`, with Reverie's icon. Call with COM
/// initialized.
fn make_shortcut(lnk: &Path, exe: &Path) -> Result<()> {
    unsafe {
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)?;
        link.SetPath(&HSTRING::from(exe.as_os_str()))?;
        if let Some(dir) = exe.parent() {
            link.SetWorkingDirectory(&HSTRING::from(dir.as_os_str()))?;
        }
        link.SetDescription(&HSTRING::from(SHORTCUT_TIP))?;
        link.SetIconLocation(&HSTRING::from(exe.as_os_str()), 0)?;
        let file: IPersistFile = windows::core::Interface::cast(&link)?;
        file.Save(&HSTRING::from(lnk.as_os_str()), true)?;
    }
    Ok(())
}

/// The file a shortcut points at, or None if it can't be read. Call with
/// COM initialized.
fn shortcut_target(lnk: &Path) -> Option<PathBuf> {
    unsafe {
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).ok()?;
        let file: IPersistFile = windows::core::Interface::cast(&link).ok()?;
        file.Load(&HSTRING::from(lnk.as_os_str()), STGM_READ).ok()?;
        let mut buf = [0u16; 1024];
        link.GetPath(&mut buf, std::ptr::null_mut(), 0).ok()?;
        let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        (len > 0).then(|| PathBuf::from(String::from_utf16_lossy(&buf[..len])))
    }
}

fn is_reverie_exe(p: &Path) -> bool {
    let name = p.file_name().map(|n| n.to_string_lossy().to_lowercase()).unwrap_or_default();
    name.starts_with("reverie") && name.ends_with(".exe")
}

/// What `tend_start_menu` found.
#[derive(Debug, PartialEq, Eq)]
enum Entry {
    /// There, opening the home.
    Kept,
    /// There was none: added.
    Added,
    /// It opened another `reverie.exe` (the home moved): pointed here.
    Repointed,
    /// A shortcut of the same name opens something that isn't Reverie, or
    /// can't be read: left alone, and Reverie has no entry.
    Foreign(Option<PathBuf>),
}

/// Makes sure the Start menu entry is there and opens `home`. `prev` is
/// the home recorded before, whose entry this one replaces.
fn tend_start_menu(lnk: &Path, home: &Path, prev: Option<&Path>) -> Result<Entry> {
    // Something that isn't a file there can't be a shortcut: writing fails.
    let exists = lnk.is_file();
    if exists {
        match shortcut_target(lnk) {
            Some(t) if same_path(&t, home) => return Ok(Entry::Kept),
            // Reverie's own: the home before, or an exe called reverie,
            // as a browser may name it (`reverie (1).exe`). A shortcut to
            // anything else, or one that can't be read, is some other app's.
            Some(t) if prev.is_some_and(|p| same_path(&t, p)) || is_reverie_exe(&t) => {}
            other => return Ok(Entry::Foreign(other)),
        }
    }
    make_shortcut(lnk, home).with_context(|| format!("writing {}", lnk.display()))?;
    log::info!("setup: Start menu entry {}: {}", if exists { "pointed here" } else { "added" }, lnk.display());
    Ok(if exists { Entry::Repointed } else { Entry::Added })
}

// ---------------------------------------------------------------------------
// Deciding, at the start.

/// What this start does about where Reverie lives.
pub struct Setup {
    pub places: Places,
    /// This process's exe, as a full path.
    pub me: PathBuf,
    /// The home's exe, as recorded.
    pub record: Option<PathBuf>,
    pub plan: Plan,
    pub start: Start,
    /// A copy in a folder this account can't change, whose place this one
    /// takes: "Start with Windows" moves over from it.
    pub replaces: Option<PathBuf>,
}

/// Looks at where this copy is and what's recorded, and decides. Call
/// holding the single-instance lock, so no other copy is deciding or
/// installing at the same time. None if setup doesn't apply (`exempt`).
pub fn prepare(dirs: &Dirs, start: Start) -> Option<Setup> {
    let me = match this_exe() {
        Ok(me) => me,
        Err(why) => {
            log::info!("setup: skipped: {why}");
            return None;
        }
    };
    let glean = PathBuf::from(expand("%APPDATA%")).join("glean").join("glean.toml");
    Some(decide(Places::real(), me, dirs.config_file.exists(), glean.exists(), start))
}

/// This process's exe, as a full path, or why setup leaves it alone: it
/// runs under redirected settings folders (the benchmark does that, to keep
/// its runs apart from the owner's Reverie) or is a build in cargo's
/// `target` folder. Neither installs, settles or removes anything.
fn this_exe() -> std::result::Result<PathBuf, String> {
    let me = full_path(&std::env::current_exe().map_err(|e| format!("can't find this exe: {e}"))?);
    if let Some(why) = redirected() {
        return Err(why);
    }
    if is_cargo_build(&me) {
        return Err(format!("{} is a cargo build", me.display()));
    }
    Ok(me)
}

/// `prepare` with the facts gathered.
fn decide(places: Places, me: PathBuf, has_settings: bool, glean_settings: bool, start: Start) -> Setup {
    let record = read_record(&places);
    let home = record.as_ref().map(|r| full_path(r)).filter(|p| p.is_file());
    // A Run value of the same name for another app's exe is that app's.
    let run = run_entry(&places).map(|p| full_path(&p)).filter(|p| p.is_file() && is_reverie_exe(p));
    let install_exe = full_path(&places.install_exe);
    // Only asked of another copy, when this one was opened or installed,
    // since it writes a file there.
    let can_write = |p: &Option<PathBuf>| match p {
        Some(p) if matches!(start, Start::Opened | Start::AfterInstall) && !same_path(p, &me) => p.parent().is_some_and(writable),
        _ => true,
    };
    let (home_writable, run_writable) = (can_write(&home), can_write(&run));
    let plan = crate::setup::plan(&Facts {
        me: &me,
        home: home.as_deref(),
        home_writable,
        run_entry: run.as_deref(),
        run_writable,
        install_exe: &install_exe,
        installed: install_exe.is_file(),
        has_settings,
        glean_settings,
        removed: read_removed(&places),
        start,
    });
    log::info!(
        "setup: {plan:?} (this exe {}, recorded {}{}, start with Windows {})",
        me.display(),
        record.as_ref().map_or("nothing".into(), |r| r.display().to_string()),
        if home_writable { "" } else { " in a folder this account can't change" },
        run.as_ref().map_or("off".into(), |p| p.display().to_string()),
    );
    let replaces = match plan {
        Plan::Settle { .. } if !home_writable => home,
        Plan::Settle { .. } if !run_writable => run,
        _ => None,
    };
    Setup { places, me, record, plan, start, replaces }
}

/// Whether this account can create files in `dir`, as the updater checks.
fn writable(dir: &Path) -> bool {
    let probe = dir.join("reverie.setup-probe.tmp");
    match fs::OpenOptions::new().write(true).create(true).truncate(true).open(&probe) {
        Ok(f) => {
            drop(f);
            let _ = fs::remove_file(&probe);
            true
        }
        Err(e) => {
            log::warn!("setup: {} is not writable: {e}", dir.display());
            false
        }
    }
}

/// Whether `%APPDATA%` or `%LOCALAPPDATA%` points somewhere other than the
/// account's real folder, and if so which.
fn redirected() -> Option<String> {
    for (var, id) in [("%APPDATA%", &FOLDERID_RoamingAppData), ("%LOCALAPPDATA%", &FOLDERID_LocalAppData)] {
        let Ok(real) = known_folder(id, KF_FLAG_DEFAULT) else { continue };
        let env = expand(var);
        // Full paths, so a short name (C:\Users\RUNNER~1) is the same folder.
        if !same_path(&full_path(Path::new(&env)), &full_path(&real)) {
            return Some(format!("{var} is {env}, not {}", real.display()));
        }
    }
    None
}

// ---------------------------------------------------------------------------
// Installing and handing off, before Reverie starts.

/// Starts `exe` (Reverie's own, in its own folder) and lets it take the
/// foreground, which this process has as the one the user opened. With
/// `watch`, waits a moment: an exe that exits at once couldn't start.
pub fn launch(exe: &Path, arg: Option<&str>, watch: bool) -> Result<()> {
    let dir = exe.parent().context("finding the folder")?;
    let mut cmd = Command::new(exe);
    cmd.current_dir(dir);
    if let Some(a) = arg {
        cmd.arg(a);
    }
    let mut child = cmd.spawn().with_context(|| format!("starting {}", exe.display()))?;
    log::info!("setup: started {} (process {})", exe.display(), child.id());
    unsafe {
        let _ = AllowSetForegroundWindow(child.id());
    }
    if watch {
        let started = Instant::now();
        while started.elapsed() < LAUNCH_WATCH {
            if let Ok(Some(status)) = child.try_wait() {
                bail!("{} exited as soon as it started ({status})", exe.display());
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }
    Ok(())
}

/// Deletes a copy `install` wrote that didn't start, and its folder if
/// that's empty, so the next start doesn't hand off to it. Call holding the
/// single-instance lock.
pub fn discard(exe: &Path) {
    match retry(|| fs::remove_file(exe)) {
        Ok(()) => log::info!("setup: deleted {}, which didn't start", exe.display()),
        Err(e) => log::error!("setup: {} didn't start and couldn't be deleted: {e}", exe.display()),
    }
    if let Some(dir) = exe.parent() {
        let _ = fs::remove_dir(dir);
    }
}

/// Writes this exe to the install folder and returns the copy's path. The
/// bytes are written fresh, as the updater writes a download: the copy
/// doesn't carry the browser's "downloaded from the internet" mark, which
/// would make Windows ask before each start from the Start menu. Call
/// holding the single-instance lock, so no Reverie runs from there.
pub fn install(places: &Places, me: &Path) -> Result<PathBuf> {
    let target = places.install_exe.clone();
    let dir = target.parent().context("finding the install folder")?;
    fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    let bytes = fs::read(me).with_context(|| format!("reading {}", me.display()))?;
    let new = dir.join("reverie.exe.new");
    write_synced(&new, &bytes).with_context(|| format!("writing {}", new.display()))?;
    if let Err(e) = retry(|| fs::rename(&new, &target)) {
        let _ = fs::remove_file(&new);
        return Err(anyhow!(e)).with_context(|| format!("putting reverie.exe in {}", dir.display()));
    }
    log::info!("setup: copied {} to {}", me.display(), target.display());
    Ok(target)
}

// ---------------------------------------------------------------------------
// Settling in, once the home is up.

/// What `settle` tells the user, as card notes.
pub struct Note {
    pub title: String,
    pub text: String,
    pub error: bool,
}

/// For `Plan::Settle` and `Plan::Refresh`: records this copy as home,
/// writes the Installed apps entry, makes sure the Start menu entry is
/// there and opens this copy, and turns on "Start with Windows" if the plan
/// says so, or repairs an entry whose exe is gone. Runs on a thread of its
/// own (COM), and never stops Reverie: problems come back as a note.
pub fn settle(setup: &Setup, overlay_key: &str) -> Vec<Note> {
    let settle = match setup.plan {
        Plan::Settle { autostart } => Some(autostart),
        Plan::Refresh => None,
        _ => return Vec::new(),
    };
    let (places, me, record, start) = (setup.places.clone(), setup.me.clone(), setup.record.clone(), setup.start);
    let replaces = setup.replaces.clone();
    let overlay_key = overlay_key.to_string();
    let worker = std::thread::Builder::new().name("setup".into()).spawn(move || {
        let _com = Com::init();
        settle_here(&places, &me, record, replaces, settle, start, &overlay_key)
    });
    match worker.map(|t| t.join()) {
        Ok(Ok(notes)) => notes,
        Ok(Err(_)) => vec![problem_note(&setup.me, &["setup crashed".into()])],
        Err(e) => vec![problem_note(&setup.me, &[format!("couldn't start ({e})")])],
    }
}

/// `autostart` is None for a refresh.
fn settle_here(
    places: &Places,
    me: &Path,
    prev: Option<PathBuf>,
    replaces: Option<PathBuf>,
    autostart: Option<bool>,
    start: Start,
    overlay_key: &str,
) -> Vec<Note> {
    let mut problems = Vec::new();
    let mut recorded = true;
    if !prev.as_ref().is_some_and(|p| p == me) {
        match write_record(places, me) {
            Ok(()) => match &prev {
                Some(p) => log::info!("setup: Reverie's home is now {} (it was {})", me.display(), p.display()),
                None => log::info!("setup: Reverie's home is {}", me.display()),
            },
            Err(e) => {
                log::error!("setup: recording {} failed: {e:#}", me.display());
                problems.push(format!("recording where Reverie is failed ({e})"));
                recorded = false;
            }
        }
    }
    if let Err(e) = write_uninstall_entry(places, me) {
        log::error!("setup: the Installed apps entry failed: {e:#}");
        problems.push(format!("the Installed apps entry failed ({e})"));
    }
    let mut notes = Vec::new();
    let entry = match tend_start_menu(&places.start_menu, me, prev.as_deref()) {
        Ok(Entry::Foreign(target)) => {
            let opens = target.map_or("something that can't be read".into(), |t| t.display().to_string());
            log::warn!("setup: {} opens {opens}, not Reverie: left alone", places.start_menu.display());
            // Said once, when this copy first settles.
            if prev.is_none() {
                notes.push(Note {
                    title: "Not in the Start menu".into(),
                    text: format!("Another Start menu entry is called Reverie, so Reverie didn't add its own. It opens {opens}."),
                    error: false,
                });
            }
            None
        }
        Ok(entry) => Some(entry),
        Err(e) => {
            log::error!("setup: the Start menu entry failed: {e:#}");
            problems.push(format!("adding it to the Start menu failed ({e})"));
            None
        }
    };

    // "Start with Windows": on for a new user, or pointed here if its exe
    // is gone (the folder moved). An entry for another copy that exists is
    // the user's choice and stays.
    let run = Key::open(&places.run_key).ok().flatten().and_then(|k| k.string(&places.run_value));
    let run_exe = run.as_deref().and_then(run_command_exe);
    // glean's own entry, with its settings gone: both would start at
    // sign-in, so Reverie's stays off, as for a glean user.
    let glean_starts = Key::open(&places.run_key).ok().flatten().and_then(|k| k.string(crate::rename::GLEAN_RUN_VALUE)).is_some();
    if autostart == Some(true) && glean_starts {
        log::info!("setup: glean starts with Windows, so Reverie doesn't");
    }
    // A value of the same name that runs something else is another app's.
    let foreign = run_exe.as_ref().is_some_and(|p| !is_reverie_exe(p)) || (run.is_some() && run_exe.is_none());
    if autostart == Some(true) && foreign {
        log::info!("setup: the Run value {} is another app's ({}): left alone", places.run_value, run.as_deref().unwrap_or_default());
    }
    let autostart = autostart == Some(true) && !glean_starts && !foreign;
    // Reverie's entry follows the home: from a file that's gone (the folder
    // moved), or from a copy this one took the place of. Another app's
    // value of the same name stays.
    let replaced = |p: &Path| replaces.as_ref().is_some_and(|r| same_path(&full_path(p), r));
    let broken = run_exe.as_ref().is_some_and(|p| is_reverie_exe(p) && (!p.is_file() || replaced(p))) && !glean_starts;
    if autostart || broken {
        match set_run_entry(places, me) {
            Ok(()) if broken => log::info!("setup: Start with Windows pointed here (it named {})", run.unwrap_or_default()),
            Ok(()) => log::info!("setup: Start with Windows turned on"),
            Err(e) => {
                log::error!("setup: Start with Windows failed: {e:#}");
                problems.push(format!("Start with Windows couldn't be turned on ({e})"));
            }
        }
    }

    // Reverie is home again: the note that it was removed has done its job.
    // Kept if the record couldn't be written, so the next start tries again.
    if recorded && read_removed(places).is_some() {
        match clear_removed(places) {
            Ok(()) => log::info!("setup: cleared the note that Reverie was removed"),
            Err(e) => log::error!("setup: clearing the note that Reverie was removed failed: {e:#}"),
        }
    }

    if start == Start::AfterInstall {
        let text = if entry.is_some() {
            format!("Search for Reverie in Start to open it, or press {overlay_key}.")
        } else {
            format!("Press {overlay_key} to open it.")
        };
        notes.insert(0, Note { title: "Reverie is installed".into(), text, error: false });
    } else if prev.is_none() && entry == Some(Entry::Added) {
        notes.push(Note {
            title: "Reverie is in the Start menu".into(),
            text: "Search for Reverie to open it. It stays in its folder.".into(),
            error: false,
        });
    }
    if !problems.is_empty() {
        notes.push(problem_note(me, &problems));
    }
    notes
}

fn problem_note(me: &Path, problems: &[String]) -> Note {
    let dir = me.parent().unwrap_or(me);
    Note {
        title: "Setup didn't finish".into(),
        text: format!("Reverie runs from {}, but {}. The log has the details.", dir.display(), problems.join("; ")),
        error: true,
    }
}

// ---------------------------------------------------------------------------
// A second start.

/// What a running Reverie said to `signal`.
#[derive(Debug, PartialEq, Eq)]
pub enum Answer {
    /// It understood.
    Done,
    /// It's a version from before this message.
    Old,
    /// No tray window turned up in time.
    NoWindow,
}

/// Sends a running Reverie's tray window `command`, waiting up to `wait`
/// for the window (a Reverie that is starting has the lock before it has a
/// window). Lets it take the foreground, which this process has as the one
/// the user opened. `class` is the tray window's class (tests use their own).
pub fn signal(class: &str, command: usize, wait: Duration) -> Answer {
    let class = HSTRING::from(class);
    let deadline = Instant::now() + wait;
    let hwnd = loop {
        match unsafe { FindWindowW(&class, w!("Reverie")) } {
            Ok(h) if !h.is_invalid() => break h,
            _ if Instant::now() >= deadline => return Answer::NoWindow,
            _ => std::thread::sleep(Duration::from_millis(200)),
        }
    };
    send(hwnd, command)
}

fn send(hwnd: HWND, command: usize) -> Answer {
    let msg = unsafe { RegisterWindowMessageW(&HSTRING::from(SIGNAL_NAME)) };
    if msg == 0 {
        return Answer::Old;
    }
    let mut pid = 0u32;
    unsafe {
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        if pid != 0 {
            let _ = AllowSetForegroundWindow(pid);
        }
    }
    let version = Version::parse(CURRENT_VERSION).map_or(0, pack_version);
    let mut answer = 0usize;
    let sent = unsafe {
        SendMessageTimeoutW(hwnd, msg, WPARAM(command), LPARAM(version as isize), SMTO_ABORTIFHUNG, 5000, Some(&mut answer))
    };
    if sent.0 != 0 && answer as isize == SIGNAL_ANSWER { Answer::Done } else { Answer::Old }
}

/// Reverie is already running: ask it to open the overlay. One too old to
/// understand gets a message box instead, so a second start never looks
/// like nothing happened.
pub fn show_running() {
    match signal(tray::CLASS_NAME, SIGNAL_SHOW, Duration::from_secs(10)) {
        Answer::Done => log::info!("asked the running Reverie to open the overlay"),
        answer => {
            log::info!("the running Reverie didn't answer ({answer:?})");
            message(
                "Reverie is already running.\n\nIts icon is in the notification area by the clock (it may be under the ^ arrow). Double-click it to open the overlay.",
                MB_OK | MB_ICONINFORMATION,
            );
        }
    }
}

fn message(text: &str, style: MESSAGEBOX_STYLE) -> bool {
    unsafe { MessageBoxW(None, &HSTRING::from(text), w!("Reverie"), style | MB_SETFOREGROUND) == IDYES }
}

// ---------------------------------------------------------------------------
// Removing Reverie, from Installed apps.

/// `reverie.exe --uninstall`: asks, closes a running Reverie, removes its
/// exe, Start menu entry, "Start with Windows" and registry entries, and
/// keeps clips and settings.
pub fn uninstall() -> Result<()> {
    log::info!("uninstall: asked");
    let me = match this_exe() {
        Ok(me) => me,
        Err(why) => {
            log::info!("uninstall: refused: {why}");
            message(&format!("This copy of Reverie doesn't remove anything: {why}."), MB_OK | MB_ICONWARNING);
            return Ok(());
        }
    };
    let places = Places::real();
    if let Err(home) = removable(&places, &me) {
        log::info!("uninstall: refused: {} isn't the installed copy, {}", me.display(), home.display());
        message(
            &format!("This isn't the Reverie that is installed: that one is in {}.\n\nTo remove Reverie, use Settings > Apps > Installed apps.", home.parent().unwrap_or(&home).display()),
            MB_OK | MB_ICONWARNING,
        );
        return Ok(());
    }
    let asked = "Remove Reverie from this PC?\n\nThis removes Reverie, its Start menu entry and its Start with Windows entry. Your clips and settings are kept.";
    if !message(asked, MB_YESNO | MB_ICONQUESTION | MB_DEFBUTTON2) {
        log::info!("uninstall: cancelled");
        return Ok(());
    }
    // A running Reverie is asked to exit, and given time to save a
    // recording.
    let _instance = match tray::single_instance(Duration::ZERO)? {
        Ok(i) => i,
        // Without the lock, a Reverie could start while this removes it.
        Err(tray::Holder::Glean) => {
            log::info!("uninstall: refused: glean is running");
            message("glean, Reverie's old version, is running, so Reverie wasn't removed.\n\nQuit glean (right-click its icon in the notification area, then Exit) and remove Reverie again.", MB_OK | MB_ICONWARNING);
            return Ok(());
        }
        Err(tray::Holder::Reverie) => {
            // Sent before logging: with no log, `log::info!` skips its
            // arguments.
            let answer = signal(tray::CLASS_NAME, SIGNAL_EXIT, Duration::from_secs(5));
            log::info!("uninstall: asked the running Reverie to exit: {answer:?}");
            match tray::single_instance(Duration::from_secs(30))? {
                Ok(i) => i,
                Err(_) => {
                    message("Reverie is still running, so it wasn't removed.\n\nExit it from its icon in the notification area, then remove it again.", MB_OK | MB_ICONWARNING);
                    return Ok(());
                }
            }
        }
    };
    // Again, holding the lock: nothing installs or records itself now.
    if let Err(home) = removable(&places, &me) {
        log::info!("uninstall: refused: {} is installed now", home.display());
        message(&format!("Reverie was installed in {} meanwhile, so nothing was removed.", home.parent().unwrap_or(&home).display()), MB_OK | MB_ICONWARNING);
        return Ok(());
    }
    let aside = std::env::temp_dir().join(format!("reverie-removed-{}.exe", std::process::id()));
    let problems = remove(&places, &me, &aside);
    if problems.is_empty() {
        log::info!("uninstall: done");
        message(
            "Reverie is removed.\n\nYour clips and settings are kept. To remove the settings too, delete the folders %APPDATA%\\reverie and %LOCALAPPDATA%\\reverie.",
            MB_OK | MB_ICONINFORMATION,
        );
    } else {
        log::error!("uninstall: {}", problems.join("; "));
        message(&format!("Reverie is mostly removed, but:\n\n{}", problems.join("\n")), MB_OK | MB_ICONWARNING);
    }
    Ok(())
}

/// Whether `--uninstall` from `me` may remove Reverie: only the installed
/// copy may. That is the recorded home; with no record, or its file gone,
/// the copy the Installed apps entry names, or else the one in the install
/// folder. With none of those, any copy may remove itself. Otherwise the
/// installed exe, so the user is sent to Installed apps, which runs it.
fn removable(places: &Places, me: &Path) -> std::result::Result<(), PathBuf> {
    let existing = |p: Option<PathBuf>| p.map(|p| full_path(&p)).filter(|p| p.is_file());
    let home = existing(read_record(places))
        .or_else(|| existing(uninstall_entry_exe(places)))
        .or_else(|| existing(Some(places.install_exe.clone())));
    match home {
        Some(home) if !same_path(&home, me) => Err(home),
        _ => Ok(()),
    }
}

/// Removes what setup added, and `me` (the home) with what the updater
/// may have left beside it; returns what couldn't be removed. Entries that
/// open another exe are left alone. `me` is running, so it is moved to
/// `aside`. Call holding the single-instance lock, after `removable`, with
/// COM free to initialize on this thread.
pub fn remove(places: &Places, me: &Path, aside: &Path) -> Vec<String> {
    let _com = Com::init();
    let mut problems = Vec::new();
    let ours = |p: &Path| same_path(p, me);

    let autostart = run_entry(places).is_some_and(|p| ours(&full_path(&p)));
    if autostart {
        match Key::open(&places.run_key).and_then(|k| k.map_or(Ok(()), |k| k.delete_value(&places.run_value))) {
            Ok(()) => log::info!("uninstall: removed Start with Windows"),
            Err(e) => problems.push(format!("Start with Windows: {e:#}")),
        }
    }
    let lnk = &places.start_menu;
    if lnk.exists() && shortcut_target(lnk).is_some_and(|t| ours(&t)) {
        match fs::remove_file(lnk) {
            Ok(()) => log::info!("uninstall: removed {}", lnk.display()),
            Err(e) => problems.push(format!("{}: {e}", lnk.display())),
        }
    }
    // The record and the Installed apps entry go if they name this copy,
    // or a file that's gone; never if they name another copy or nothing.
    let mine_or_gone = |p: &Option<PathBuf>| p.as_ref().map(|p| full_path(p)).is_some_and(|p| !p.is_file() || ours(&p));
    let entry = uninstall_entry_exe(places);
    if mine_or_gone(&entry) {
        if let Err(e) = delete_key(&places.uninstall_key) {
            problems.push(format!("{e:#}"));
        }
    } else if entry.is_some() || Key::open(&places.uninstall_key).ok().flatten().is_some() {
        log::info!("uninstall: kept HKCU\\{}: it isn't this copy's", places.uninstall_key);
    }
    let record = read_record(places);
    if mine_or_gone(&record) {
        if let Err(e) = delete_record(places) {
            problems.push(format!("{e:#}"));
        }
    } else if record.is_some() {
        log::info!("uninstall: kept the record: it names another copy");
    }
    // The settings stay: a download opened later installs again, with them
    // and with "Start with Windows" as it is now (`crate::setup`).
    match write_removed(places, autostart) {
        Ok(()) => log::info!("uninstall: noted that Reverie was removed (Start with Windows {})", if autostart { "on" } else { "off" }),
        Err(e) => log::error!("uninstall: noting that Reverie was removed failed: {e:#}"),
    }
    problems.extend(remove_files(me, aside, &places.install_exe));
    problems
}

/// Moves the running exe out of its folder and deletes what the updater
/// may have left beside it, then the folder if it is the install folder
/// (setup made it) and empty. A running exe can't be deleted, but can be
/// moved: `aside` is in the temp folder, which Windows clears.
fn remove_files(me: &Path, aside: &Path, install_exe: &Path) -> Vec<String> {
    let mut problems = Vec::new();
    let Some(dir) = me.parent() else { return problems };
    let name = me.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    for leftover in [dir.join(format!("{name}.new")), dir.join(format!("{name}.old"))] {
        let _ = fs::remove_file(leftover);
    }
    if me.exists() {
        match retry(|| fs::rename(me, aside)) {
            Ok(()) => log::info!("uninstall: moved {} to {}", me.display(), aside.display()),
            // On another drive than the temp folder, it can't be moved.
            Err(e) => {
                problems.push(format!("{} couldn't be moved out ({e}). Close this message, then delete it", me.display()));
                return problems;
            }
        }
    }
    // Only the install folder, and only empty: a folder the user made, or
    // one shared with other files, stays.
    let ours = install_exe.parent().is_some_and(|d| same_path(&full_path(d), &full_path(dir)));
    if ours && fs::remove_dir(dir).is_ok() {
        log::info!("uninstall: removed {}", dir.display());
    }
    problems
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// Temporary folders and registry keys of this test's own.
    struct Sandbox {
        root: PathBuf,
        places: Places,
    }

    impl Sandbox {
        fn new(name: &str) -> Self {
            let id = format!("{name}-{}", std::process::id());
            let root = std::env::temp_dir().join(format!("reverie-setup-{id}"));
            let _ = fs::remove_dir_all(&root);
            for d in ["Programs", "StartMenu", "Downloads", "Tools"] {
                fs::create_dir_all(root.join(d)).unwrap();
            }
            let root = full_path(&root);
            let base = format!("Software\\Reverie-test-{id}");
            let places = Places {
                state_key: format!("{base}\\State"),
                uninstall_key: format!("{base}\\Uninstall"),
                run_key: format!("{base}\\Run"),
                run_value: "Reverie".into(),
                install_exe: root.join("Programs").join("Reverie").join("reverie.exe"),
                start_menu: root.join("StartMenu").join(SHORTCUT_NAME),
            };
            Self { root, places }
        }

        /// A stand-in exe: any file will do, nothing runs it.
        fn exe(&self, at: &str) -> PathBuf {
            let p = self.root.join(at);
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(&p, b"MZ not really an exe").unwrap();
            p
        }

        fn run_value(&self) -> Option<String> {
            Key::open(&self.places.run_key).unwrap().and_then(|k| k.string("Reverie"))
        }

        fn decide(&self, me: &Path, has_settings: bool, start: Start) -> Setup {
            decide(self.places.clone(), me.to_path_buf(), has_settings, false, start)
        }

        fn settle(&self, setup: &Setup) -> Vec<String> {
            settle(setup, "Alt+O").into_iter().map(|n| format!("{}: {}", n.title, n.text)).collect()
        }

        fn target(&self, lnk: &Path) -> Option<PathBuf> {
            let _com = Com::init();
            shortcut_target(lnk)
        }
    }

    impl Drop for Sandbox {
        fn drop(&mut self) {
            let base = self.places.state_key.trim_end_matches("\\State").to_string();
            let _ = delete_key(&base);
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    #[test]
    fn a_new_install_from_downloads() {
        let s = Sandbox::new("new");
        let download = s.exe("Downloads/reverie.exe");
        // The download: nothing recorded, no settings.
        let setup = s.decide(&download, false, Start::Opened);
        assert_eq!(setup.plan, Plan::Install);
        let installed = install(&s.places, &download).unwrap();
        assert_eq!(installed, s.places.install_exe);
        assert_eq!(fs::read(&installed).unwrap(), fs::read(&download).unwrap());
        assert!(!installed.with_file_name("reverie.exe.new").exists());

        // The installed copy, started by the download.
        let setup = s.decide(&installed, false, Start::AfterInstall);
        assert_eq!(setup.plan, Plan::Settle { autostart: true });
        let notes = s.settle(&setup);
        assert_eq!(notes, ["Reverie is installed: Search for Reverie in Start to open it, or press Alt+O."]);
        assert_eq!(read_record(&s.places), Some(installed.clone()));
        assert_eq!(s.target(&s.places.start_menu), Some(installed.clone()));
        assert_eq!(s.run_value(), Some(quoted(&installed)));
        let entry = Key::open(&s.places.uninstall_key).unwrap().unwrap();
        assert_eq!(entry.string("DisplayName").as_deref(), Some("Reverie"));
        assert_eq!(entry.string("DisplayVersion").as_deref(), Some(CURRENT_VERSION));
        assert_eq!(entry.string("UninstallString"), Some(format!("{} --uninstall", quoted(&installed))));
        assert_eq!(entry.string("DisplayIcon"), Some(format!("{},0", installed.display())));

        // Opening the download again starts the installed copy, and does
        // even if the record is lost: it never writes over it.
        let again = s.decide(&download, true, Start::Opened);
        assert_eq!(again.plan, Plan::HandOff(installed.clone()));
        delete_key(&s.places.state_key).unwrap();
        assert_eq!(s.decide(&download, true, Start::Opened).plan, Plan::HandOff(installed.clone()));
        write_record(&s.places, &installed).unwrap();
        // And the next start there only refreshes, quietly.
        let next = s.decide(&installed, true, Start::Opened);
        assert_eq!(next.plan, Plan::Refresh);
        assert!(s.settle(&next).is_empty());
        assert_eq!(fs::read_dir(s.root.join("StartMenu")).unwrap().count(), 1, "one entry");
    }

    #[test]
    fn install_writes_fresh_bytes_without_the_download_mark() {
        let s = Sandbox::new("motw");
        let download = s.exe("Downloads/reverie.exe");
        let mark = format!("{}:Zone.Identifier", download.display());
        fs::write(&mark, "[ZoneTransfer]\r\nZoneId=3\r\n").unwrap();
        assert!(fs::read(&mark).is_ok(), "the test's mark was written");
        let installed = install(&s.places, &download).unwrap();
        assert!(fs::read(format!("{}:Zone.Identifier", installed.display())).is_err());
        // Over a copy already there, such as one left by an install that
        // didn't finish (the plan starts a complete one instead).
        fs::write(&download, b"MZ a newer one").unwrap();
        install(&s.places, &download).unwrap();
        assert_eq!(fs::read(&installed).unwrap(), b"MZ a newer one");
    }

    #[test]
    fn an_existing_copy_settles_where_it_is() {
        let s = Sandbox::new("existing");
        let tools = s.exe("Tools/reverie.exe");
        set_run_entry(&s.places, &tools).unwrap();
        // 0.6.0 updated itself to this version.
        let setup = s.decide(&tools, true, Start::AfterUpdate);
        assert_eq!(setup.plan, Plan::Settle { autostart: false });
        let notes = s.settle(&setup);
        assert_eq!(notes, ["Reverie is in the Start menu: Search for Reverie to open it. It stays in its folder."]);
        assert!(tools.exists(), "never moved");
        assert!(!s.places.install_exe.exists());
        assert_eq!(read_record(&s.places), Some(tools.clone()));
        assert_eq!(s.target(&s.places.start_menu), Some(tools.clone()));
        assert_eq!(s.run_value(), Some(quoted(&tools)));
        // Its next start refreshes, quietly.
        assert!(s.settle(&s.decide(&tools, true, Start::Opened)).is_empty());
    }

    #[test]
    fn start_with_windows_off_stays_off_for_an_existing_user() {
        let s = Sandbox::new("off");
        let tools = s.exe("Tools/reverie.exe");
        let setup = s.decide(&tools, true, Start::Opened);
        s.settle(&setup);
        assert_eq!(s.run_value(), None);
    }

    #[test]
    fn the_start_menu_entry_comes_back_and_follows_the_home() {
        let s = Sandbox::new("entry");
        let installed = s.exe("Programs/Reverie/reverie.exe");
        s.settle(&s.decide(&installed, false, Start::AfterInstall));
        // Deleted, or pointed somewhere else: each start puts it right.
        fs::remove_file(&s.places.start_menu).unwrap();
        assert!(s.settle(&s.decide(&installed, true, Start::AfterUpdate)).is_empty());
        assert_eq!(s.target(&s.places.start_menu), Some(installed.clone()));
        let stale = s.exe("Tools/reverie.exe");
        {
            let _com = Com::init();
            make_shortcut(&s.places.start_menu, &stale).unwrap();
        }
        assert!(s.settle(&s.decide(&installed, true, Start::Opened)).is_empty());
        assert_eq!(s.target(&s.places.start_menu), Some(installed));
    }

    #[test]
    fn another_app_s_start_menu_entry_is_left_alone() {
        let s = Sandbox::new("foreign");
        let other = s.exe("Elsewhere/dreams.exe");
        {
            let _com = Com::init();
            make_shortcut(&s.places.start_menu, &other).unwrap();
        }
        let installed = s.exe("Programs/Reverie/reverie.exe");
        let notes = s.settle(&s.decide(&installed, false, Start::AfterInstall));
        assert_eq!(notes.len(), 2, "{notes:?}");
        assert_eq!(notes[0], "Reverie is installed: Press Alt+O to open it.");
        assert!(notes[1].starts_with("Not in the Start menu: Another Start menu entry") && notes[1].contains("dreams.exe"), "{notes:?}");
        assert_eq!(s.target(&s.places.start_menu), Some(other.clone()));
        // Said once.
        assert!(s.settle(&s.decide(&installed, true, Start::Opened)).is_empty());
        // And removing Reverie keeps it.
        assert_eq!(remove(&s.places, &installed, &s.root.join("removed.exe")), Vec::<String>::new());
        assert_eq!(s.target(&s.places.start_menu), Some(other));
    }

    #[test]
    fn a_renamed_download_s_entry_follows_it_when_moved() {
        let s = Sandbox::new("renamed");
        let first = s.exe("Downloads/reverie (1).exe");
        s.settle(&s.decide(&first, true, Start::Opened));
        assert_eq!(s.target(&s.places.start_menu), Some(first.clone()));
        let moved = s.exe("Apps/rv.exe");
        fs::remove_file(&first).unwrap();
        assert!(s.settle(&s.decide(&moved, true, Start::Opened)).is_empty());
        assert_eq!(s.target(&s.places.start_menu), Some(moved));
    }

    #[test]
    fn removing_keeps_another_app_s_values_in_the_record_key() {
        let s = Sandbox::new("sharedkey");
        let tools = s.exe("Tools/reverie.exe");
        Key::create(&s.places.state_key).unwrap().set_string("Theme", "dark").unwrap();
        s.settle(&s.decide(&tools, true, Start::Opened));
        // An Installed apps key of the same name with no Reverie in it.
        delete_key(&s.places.uninstall_key).unwrap();
        Key::create(&s.places.uninstall_key).unwrap().set_string("DisplayName", "Other").unwrap();
        assert_eq!(remove(&s.places, &tools, &s.root.join("removed.exe")), Vec::<String>::new());
        assert!(s.root.join("Tools").exists(), "a folder setup didn't make stays, even empty");
        let key = Key::open(&s.places.state_key).unwrap().unwrap();
        assert_eq!(key.string("Theme").as_deref(), Some("dark"));
        assert_eq!(key.string("Exe"), None);
        let other = Key::open(&s.places.uninstall_key).unwrap().unwrap();
        assert_eq!(other.string("DisplayName").as_deref(), Some("Other"));
    }

    #[test]
    fn another_app_s_installed_apps_entry_is_left_alone() {
        let s = Sandbox::new("foreignentry");
        let other = s.exe("Elsewhere/dreams.exe");
        let key = Key::create(&s.places.uninstall_key).unwrap();
        key.set_string("DisplayName", "Dreams").unwrap();
        key.set_string("UninstallString", &format!("{} /uninstall", quoted(&other))).unwrap();
        drop(key);
        let installed = s.exe("Programs/Reverie/reverie.exe");
        s.settle(&s.decide(&installed, false, Start::AfterInstall));
        let entry = Key::open(&s.places.uninstall_key).unwrap().unwrap();
        assert_eq!(entry.string("UninstallString"), Some(format!("{} /uninstall", quoted(&other))));
        drop(entry);
        // Not even one that looks like Reverie's at a glance.
        assert_eq!(uninstall_entry_exe(&s.places), None);
        assert_eq!(remove(&s.places, &installed, &s.root.join("removed.exe")), Vec::<String>::new());
        let key = Key::open(&s.places.uninstall_key).unwrap().unwrap();
        assert_eq!(key.string("DisplayName").as_deref(), Some("Dreams"));
    }

    #[test]
    fn another_app_s_run_value_of_the_same_name_is_left_alone() {
        let s = Sandbox::new("foreignrun");
        let other = s.exe("Elsewhere/dreams.exe");
        set_run_entry(&s.places, &other).unwrap();
        let download = s.exe("Downloads/reverie.exe");
        // Not handed off to, and not taken over.
        assert_eq!(s.decide(&download, false, Start::Opened).plan, Plan::Install);
        let tools = s.exe("Tools/reverie.exe");
        s.settle(&s.decide(&tools, true, Start::Opened));
        fs::remove_file(&other).unwrap();
        s.settle(&s.decide(&tools, true, Start::Opened));
        assert_eq!(s.run_value(), Some(quoted(&other)));
        // Nor does a new install's "Start with Windows" write over it.
        let installed = s.exe("Programs/Reverie/reverie.exe");
        delete_key(&s.places.state_key).unwrap();
        let setup = s.decide(&installed, false, Start::AfterInstall);
        assert_eq!(setup.plan, Plan::Settle { autostart: true });
        s.settle(&setup);
        assert_eq!(s.run_value(), Some(quoted(&other)));
    }

    #[test]
    fn start_with_windows_moves_over_from_a_copy_this_one_replaces() {
        let s = Sandbox::new("replaces");
        let stuck = s.exe("Tools/reverie.exe");
        set_run_entry(&s.places, &stuck).unwrap();
        write_record(&s.places, &stuck).unwrap();
        // As `decide` gives it when the old copy's folder can't be changed.
        let download = s.exe("Downloads/reverie.exe");
        let mut setup = s.decide(&download, true, Start::Opened);
        assert_eq!(setup.plan, Plan::HandOff(stuck.clone()), "its folder is writable here");
        setup.plan = Plan::Settle { autostart: false };
        setup.replaces = Some(stuck.clone());
        s.settle(&setup);
        assert_eq!(s.run_value(), Some(quoted(&download)));
        assert_eq!(read_record(&s.places), Some(download.clone()));
        assert_eq!(s.target(&s.places.start_menu), Some(download));
    }

    #[test]
    fn a_removed_reverie_installs_again_with_its_settings() {
        for was_on in [true, false] {
            let s = Sandbox::new(if was_on { "reinstall-on" } else { "reinstall-off" });
            let download = s.exe("Downloads/reverie.exe");
            let installed = install(&s.places, &download).unwrap();
            s.settle(&s.decide(&installed, false, Start::AfterInstall));
            if !was_on {
                Key::open(&s.places.run_key).unwrap().unwrap().delete_value("Reverie").unwrap();
            }
            assert_eq!(remove(&s.places, &installed, &s.root.join("removed.exe")), Vec::<String>::new());
            assert_eq!(read_removed(&s.places), Some(was_on), "the note says how Start with Windows was");
            assert_eq!(read_record(&s.places), None);

            // The download, with the settings still there, installs again.
            let again = s.decide(&download, true, Start::Opened);
            assert_eq!(again.plan, Plan::Install);
            // An install that didn't finish leaves the note for the next try.
            let installed = install(&s.places, &download).unwrap();
            discard(&installed);
            assert_eq!(s.decide(&download, true, Start::Opened).plan, Plan::Install);
            assert_eq!(read_removed(&s.places), Some(was_on));

            let installed = install(&s.places, &download).unwrap();
            let setup = s.decide(&installed, true, Start::AfterInstall);
            assert_eq!(setup.plan, Plan::Settle { autostart: was_on });
            s.settle(&setup);
            assert_eq!(s.run_value(), was_on.then(|| quoted(&installed)));
            assert_eq!(read_record(&s.places), Some(installed.clone()));
            assert_eq!(read_removed(&s.places), None, "cleared once settled");
            // So the download hands off again, as it did before.
            assert_eq!(s.decide(&download, true, Start::Opened).plan, Plan::HandOff(installed));
        }
    }

    #[test]
    fn the_removed_note_keeps_another_app_s_values_and_goes_when_cleared() {
        let s = Sandbox::new("removednote");
        Key::create(&s.places.state_key).unwrap().set_string("Theme", "dark").unwrap();
        write_removed(&s.places, true).unwrap();
        assert_eq!(read_removed(&s.places), Some(true));
        clear_removed(&s.places).unwrap();
        assert_eq!(read_removed(&s.places), None);
        assert_eq!(Key::open(&s.places.state_key).unwrap().unwrap().string("Theme").as_deref(), Some("dark"));
        // On its own, the key goes with it.
        delete_key(&s.places.state_key).unwrap();
        write_removed(&s.places, false).unwrap();
        assert_eq!(read_removed(&s.places), Some(false));
        clear_removed(&s.places).unwrap();
        assert!(Key::open(&s.places.state_key).unwrap().is_none());
        // Without the note (a cleanup tool took it), nothing is read.
        assert_eq!(read_removed(&s.places), None);
    }

    #[test]
    fn glean_starting_with_windows_keeps_reverie_s_entry_off() {
        let s = Sandbox::new("gleanrun");
        let glean = s.exe("Tools/glean.exe");
        Key::create(&s.places.run_key).unwrap().set_string(crate::rename::GLEAN_RUN_VALUE, &quoted(&glean)).unwrap();
        let installed = s.exe("Programs/Reverie/reverie.exe");
        let setup = s.decide(&installed, false, Start::AfterInstall);
        assert_eq!(setup.plan, Plan::Settle { autostart: true });
        s.settle(&setup);
        assert_eq!(s.run_value(), None);
        // Nor is a Reverie entry whose exe is gone pointed here: both would
        // start at sign-in.
        let gone = s.root.join("Old").join("reverie.exe");
        set_run_entry(&s.places, &gone).unwrap();
        s.settle(&s.decide(&installed, true, Start::Opened));
        assert_eq!(s.run_value(), Some(quoted(&gone)));
    }

    #[test]
    fn a_copy_that_didn_t_start_is_discarded() {
        let s = Sandbox::new("discard");
        let download = s.exe("Downloads/reverie.exe");
        let installed = install(&s.places, &download).unwrap();
        discard(&installed);
        assert!(!installed.exists() && !installed.parent().unwrap().exists());
        // So the next start of the download, now with settings, settles there.
        assert_eq!(s.decide(&download, true, Start::Opened).plan, Plan::Settle { autostart: false });
    }

    #[test]
    fn a_moved_home_takes_its_entries_along() {
        let s = Sandbox::new("moved");
        let tools = s.exe("Tools/reverie.exe");
        set_run_entry(&s.places, &tools).unwrap();
        s.settle(&s.decide(&tools, true, Start::AfterUpdate));
        // The user moves the folder and starts it from the new place.
        let moved = s.exe("Apps/reverie/reverie.exe");
        fs::remove_file(&tools).unwrap();
        let setup = s.decide(&moved, true, Start::Opened);
        assert_eq!(setup.plan, Plan::Settle { autostart: false });
        assert!(s.settle(&setup).is_empty(), "nothing new to say");
        assert_eq!(read_record(&s.places), Some(moved.clone()));
        assert_eq!(s.target(&s.places.start_menu), Some(moved.clone()));
        assert_eq!(fs::read_dir(s.root.join("StartMenu")).unwrap().count(), 1, "still one entry");
        assert_eq!(s.run_value(), Some(quoted(&moved)), "the entry named a file that's gone");
        let entry = Key::open(&s.places.uninstall_key).unwrap().unwrap();
        assert_eq!(entry.string("UninstallString"), Some(format!("{} --uninstall", quoted(&moved))));
    }

    #[test]
    fn a_failed_start_menu_entry_is_said_and_tried_again() {
        let s = Sandbox::new("fail");
        let installed = s.exe("Programs/Reverie/reverie.exe");
        // A folder where the shortcut's file would go.
        fs::create_dir_all(&s.places.start_menu).unwrap();
        let notes = s.settle(&s.decide(&installed, false, Start::AfterInstall));
        assert_eq!(notes.len(), 2, "{notes:?}");
        assert!(notes[1].starts_with("Setup didn't finish: Reverie runs from") && notes[1].contains("Start menu"), "{notes:?}");
        // The rest still happened.
        assert_eq!(read_record(&s.places), Some(installed.clone()));
        assert_eq!(s.run_value(), Some(quoted(&installed)));
        fs::remove_dir(&s.places.start_menu).unwrap();
        assert!(s.settle(&s.decide(&installed, true, Start::Opened)).is_empty());
        assert_eq!(s.target(&s.places.start_menu), Some(installed));
    }

    #[test]
    fn removing_takes_away_only_what_is_reverie_s() {
        let s = Sandbox::new("remove");
        let installed = s.exe("Programs/Reverie/reverie.exe");
        s.settle(&s.decide(&installed, false, Start::AfterInstall));
        fs::write(installed.with_file_name("reverie.exe.old"), b"old").unwrap();
        // Another copy doesn't remove the installed one.
        let elsewhere = s.exe("Downloads/reverie.exe");
        assert_eq!(removable(&s.places, &elsewhere), Err(installed.clone()));
        assert_eq!(removable(&s.places, &installed), Ok(()));
        let aside = s.root.join("removed.exe");
        assert_eq!(remove(&s.places, &installed, &aside), Vec::<String>::new());
        assert_eq!(fs::read(&aside).unwrap(), b"MZ not really an exe");
        assert!(!installed.exists() && !installed.parent().unwrap().exists());
        assert!(!s.places.start_menu.exists());
        assert_eq!(s.run_value(), None);
        assert!(read_record(&s.places).is_none());
        assert!(Key::open(&s.places.uninstall_key).unwrap().is_none());
        assert!(elsewhere.exists(), "only the home is removed");
        // With nothing recorded, any copy may remove itself.
        assert_eq!(removable(&s.places, &elsewhere), Ok(()));
    }

    #[test]
    fn without_a_record_the_installed_copy_is_still_the_one_to_remove() {
        let s = Sandbox::new("unrecorded");
        let installed = s.exe("Programs/Reverie/reverie.exe");
        let tools = s.exe("Tools/reverie.exe");
        let download = s.exe("Downloads/reverie.exe");
        // The install folder's copy, on its own.
        assert_eq!(removable(&s.places, &download), Err(installed.clone()));
        // The copy the Installed apps entry names.
        assert!(write_uninstall_entry(&s.places, &tools).unwrap());
        assert_eq!(removable(&s.places, &download), Err(tools.clone()));
        assert_eq!(removable(&s.places, &tools), Ok(()));
        // remove() itself keeps entries that name another copy.
        write_record(&s.places, &tools).unwrap();
        let aside = s.root.join("removed.exe");
        assert_eq!(remove(&s.places, &download, &aside), Vec::<String>::new());
        assert_eq!(read_record(&s.places), Some(tools.clone()));
        assert_eq!(uninstall_entry_exe(&s.places), Some(tools.clone()));
        assert!(tools.exists() && installed.exists() && !download.exists());
    }

    #[test]
    fn removing_keeps_other_files_and_entries() {
        let s = Sandbox::new("keep");
        let tools = s.exe("Tools/reverie.exe");
        fs::write(s.root.join("Tools").join("notes.txt"), b"mine").unwrap();
        s.settle(&s.decide(&tools, true, Start::Opened));
        // "Start with Windows" and a Start menu entry of the same name for
        // something else stay.
        let other = s.exe("Elsewhere/other.exe");
        set_run_entry(&s.places, &other).unwrap();
        {
            let _com = Com::init();
            make_shortcut(&s.places.start_menu, &other).unwrap();
        }
        let aside = s.root.join("removed.exe");
        assert_eq!(remove(&s.places, &tools, &aside), Vec::<String>::new());
        assert!(!tools.exists() && aside.exists());
        assert!(s.root.join("Tools").join("notes.txt").exists());
        assert_eq!(s.run_value(), Some(quoted(&other)));
        assert!(s.places.start_menu.exists());
        // A record whose file is gone doesn't stop a copy removing itself.
        let moved = s.exe("Apps/reverie.exe");
        write_record(&s.places, &tools).unwrap();
        assert_eq!(removable(&s.places, &moved), Ok(()));
    }

    #[test]
    fn a_redirected_folder_is_noticed() {
        // This test process runs with the account's real folders.
        assert_eq!(redirected(), None);
    }

    /// The tray side of the signal, on a window of the test's own class.
    #[test]
    fn a_running_reverie_answers_the_signal() {
        use windows::Win32::Foundation::LRESULT;
        use windows::Win32::System::LibraryLoader::GetModuleHandleW;
        use windows::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetMessageW, MSG, PostQuitMessage,
            RegisterClassW, WINDOW_EX_STYLE, WNDCLASSW, WS_OVERLAPPED,
        };

        type Proc = unsafe extern "system" fn(HWND, u32, WPARAM, LPARAM) -> LRESULT;
        static GOT: AtomicUsize = AtomicUsize::new(0);
        /// A Reverie from before the message: it doesn't know it.
        unsafe extern "system" fn old(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
        unsafe extern "system" fn proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
            let signal = unsafe { RegisterWindowMessageW(&HSTRING::from(SIGNAL_NAME)) };
            if msg == signal {
                GOT.store(wparam.0, Ordering::SeqCst);
                if wparam.0 == SIGNAL_EXIT {
                    unsafe { PostQuitMessage(0) };
                }
                return LRESULT(SIGNAL_ANSWER);
            }
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }

        let class = format!("reverie_test_tray_{}", std::process::id());
        let old_class = format!("{class}_old");
        assert_eq!(signal(&class, SIGNAL_SHOW, Duration::from_millis(300)), Answer::NoWindow);
        let (c, o) = (class.clone(), old_class.clone());
        let (ready, wait) = std::sync::mpsc::channel();
        let tray = std::thread::spawn(move || unsafe {
            let instance = GetModuleHandleW(None).unwrap();
            let mut windows = Vec::new();
            for (name, wndproc) in [(&c, proc as Proc), (&o, old as Proc)] {
                let name = HSTRING::from(name.as_str());
                let wc = WNDCLASSW { lpfnWndProc: Some(wndproc), hInstance: instance.into(), lpszClassName: PCWSTR(name.as_ptr()), ..Default::default() };
                assert_ne!(RegisterClassW(&wc), 0);
                let hwnd = CreateWindowExW(WINDOW_EX_STYLE(0), &name, w!("Reverie"), WS_OVERLAPPED, 0, 0, 0, 0, None, None, Some(instance.into()), None).unwrap();
                windows.push(hwnd);
            }
            ready.send(()).unwrap();
            let mut msg = MSG::default();
            while GetMessageW(&mut msg, None, 0, 0).as_bool() {
                DispatchMessageW(&msg);
            }
            for h in windows {
                let _ = DestroyWindow(h);
            }
        });
        wait.recv().unwrap();
        assert_eq!(signal(&class, SIGNAL_SHOW, Duration::from_secs(5)), Answer::Done);
        assert_eq!(GOT.load(Ordering::SeqCst), SIGNAL_SHOW);
        // A version from before the message.
        assert_eq!(signal(&old_class, SIGNAL_SHOW, Duration::from_secs(5)), Answer::Old);
        assert_eq!(signal(&class, SIGNAL_EXIT, Duration::from_secs(5)), Answer::Done);
        tray.join().unwrap();
    }
}
