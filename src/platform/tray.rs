//! Tray icon, menu, global hotkeys, notifications and the overlay.
//!
//! The window here is a hidden, ordinary (not topmost) window that only
//! exists to receive messages. Hotkeys use `RegisterHotKey`, the standard
//! Windows hotkey API; nothing hooks the keyboard.

use std::cell::RefCell;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use windows::Win32::Foundation::{
    CloseHandle, ERROR_ALREADY_EXISTS, GetLastError, HANDLE, HWND, LPARAM, LRESULT, POINT, WPARAM,
};
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CreateBitmap, CreateDIBSection, DIB_RGB_COLORS, DeleteObject,
};
use windows::Win32::Media::Audio::{PlaySoundW, SND_ASYNC, SND_FLAGS, SND_MEMORY, SND_NODEFAULT};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, KEY_READ, KEY_SET_VALUE, REG_SAM_FLAGS, REG_SZ, RRF_RT_REG_DWORD, RegCloseKey,
    RegDeleteValueW, RegGetValueW, RegOpenKeyExW, RegQueryValueExW, RegSetValueExW,
};
use windows::Win32::System::Threading::CreateMutexW;
use windows::Win32::UI::HiDpi::{GetDpiForSystem, GetSystemMetricsForDpi};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    HOT_KEY_MODIFIERS, MOD_ALT, MOD_CONTROL, MOD_NOREPEAT, MOD_SHIFT, MOD_WIN, RegisterHotKey, UnregisterHotKey,
    VK_END, VK_F1, VK_HOME, VK_INSERT, VK_NEXT, VK_PRIOR, VK_SNAPSHOT,
};
use windows::Win32::UI::Shell::{
    NIF_ICON, NIF_INFO, NIF_MESSAGE, NIF_TIP, NIIF_ERROR, NIIF_INFO, NIM_ADD, NIM_DELETE, NIM_MODIFY,
    NIN_BALLOONUSERCLICK, NOTIFYICONDATAW, Shell_NotifyIconW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreateIconIndirect, CreatePopupMenu, DestroyIcon, HICON, ICONINFO, SM_CXSMICON, WM_SETTINGCHANGE, CreateWindowExW, DefWindowProcW, DestroyMenu, DestroyWindow, DispatchMessageW,
    GetCursorPos, GetMessageW, IDI_APPLICATION, IDI_WARNING, LoadIconW, MF_CHECKED, MF_SEPARATOR, MF_STRING,
    KillTimer, MF_GRAYED, MSG, PostMessageW, PostQuitMessage, RegisterClassW, RegisterWindowMessageW, SetForegroundWindow,
    SetTimer, TPM_BOTTOMALIGN, TPM_RIGHTBUTTON, TrackPopupMenu, TranslateMessage, WINDOW_EX_STYLE, WM_APP, WM_COMMAND,
    WM_CONTEXTMENU, WM_HOTKEY, WM_LBUTTONDBLCLK, WM_RBUTTONUP, WM_TIMER, WNDCLASSW, WS_OVERLAPPED,
};
use windows::core::{HSTRING, PCWSTR, w};

use super::app::{self, App, Notice};
use super::clip_save::SaveEvent;
use super::overlay::{Action, Model, NoticeKind, Overlay, show_notice};
use super::save_card::{SaveCards, Step};
use super::updater;
use crate::chime::Chime;
use crate::config::NoticeCorner;
use crate::feedback::{MSG_GENERIC, Outcome, Report};
use crate::hotkey::{Hotkey, Key};
use crate::update::{CURRENT_VERSION, Release};

const WM_TRAY: u32 = WM_APP + 1;
/// A clip save's `SaveEvent`, with the save's id.
const WM_SAVE_EVENT: u32 = WM_APP + 2;
const WM_OVERLAY_ACTION: u32 = WM_APP + 3;
/// An update check finished on its worker thread.
const WM_UPDATE_CHECKED: u32 = WM_APP + 4;
/// An update download finished (verified, or failed).
const WM_UPDATE_DOWNLOADED: u32 = WM_APP + 5;
/// A feedback report's send finished: its id and outcome.
const WM_FEEDBACK_SENT: u32 = WM_APP + 6;
/// Another start asked for the overlay (`setup::SIGNAL_SHOW`), with its
/// version as LPARAM.
const WM_SHOW_OVERLAY: u32 = WM_APP + 7;

/// The tray window's class. A second start finds the running Reverie's
/// window by it (`setup::signal`).
pub(super) const CLASS_NAME: &str = "reverie_tray";

/// The background update check: first about 30 s after startup, so it
/// never competes with starting capture, then once a day.
const TIMER_UPDATE_CHECK: usize = 1;
const FIRST_CHECK_MS: u32 = 30_000;
const CHECK_EVERY_MS: u32 = 24 * 60 * 60 * 1000;

/// Housekeeping (`App::tick`): the watchdog, the health line, retrying the
/// SSD after a fallback, notes for the user, and the tray icon's state.
const TIMER_TICK: usize = 2;
const TICK_MS: u32 = 5_000;

/// A clip save's error card has been up its time (`SaveCards::expire`).
const TIMER_SAVE_CARD: usize = 3;

const HK_SAVE: i32 = 1;
const HK_RECORD: i32 = 2;
const HK_OVERLAY: i32 = 3;

const ID_SAVE: usize = 1;
const ID_OPEN_FOLDER: usize = 2;
const ID_PAUSE: usize = 3;
const ID_AUTOSTART: usize = 4;
const ID_SETTINGS: usize = 5;
const ID_LOG: usize = 6;
const ID_EXIT: usize = 7;
const ID_RECORD: usize = 8;
const ID_OVERLAY: usize = 9;
const ID_UPDATE: usize = 10;

const RUN_KEY: PCWSTR = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run");
/// Reverie's value under it.
pub(super) const RUN_VALUE: &str = "Reverie";

/// The single-instance lock's name.
const LOCK: &str = "Local\\reverie-replay-buffer";
/// glean's lock (Reverie's name until 0.5.0). Reverie holds it too, so
/// glean and Reverie never run together: they would fight over the
/// hotkeys and the encoder.
const GLEAN_LOCK: &str = "Local\\glean-replay-buffer";

/// The single-instance lock: Reverie's mutex and glean's.
pub struct Instance([HANDLE; 2]);

impl Drop for Instance {
    fn drop(&mut self) {
        for h in self.0 {
            unsafe {
                let _ = CloseHandle(h);
            }
        }
    }
}

/// Who holds the lock when `single_instance` can't take it.
#[derive(Debug, PartialEq, Eq)]
pub enum Holder {
    Reverie,
    Glean,
}

/// Takes the lock, or says who has it: another Reverie, or a glean. With
/// a `wait`, keeps trying for that long first: right after an update, the
/// previous version is still exiting and holds the lock for a moment.
pub fn single_instance(wait: Duration) -> Result<std::result::Result<Instance, Holder>> {
    take_lock(LOCK, GLEAN_LOCK, wait)
}

fn take_lock(own: &str, glean: &str, wait: Duration) -> Result<std::result::Result<Instance, Holder>> {
    let deadline = Instant::now() + wait;
    loop {
        let holder = match mutex(own)? {
            None => Holder::Reverie,
            Some(mine) => match mutex(glean) {
                Ok(Some(gleans)) => return Ok(Ok(Instance([mine, gleans]))),
                result => {
                    unsafe {
                        let _ = CloseHandle(mine);
                    }
                    result?;
                    Holder::Glean
                }
            },
        };
        if Instant::now() >= deadline {
            return Ok(Err(holder));
        }
        std::thread::sleep(Duration::from_millis(200));
    }
}

/// Creates and owns the named mutex, or None if it already exists.
fn mutex(name: &str) -> Result<Option<HANDLE>> {
    let name = HSTRING::from(name);
    unsafe {
        let h = CreateMutexW(None, true, &name)?;
        if GetLastError() == ERROR_ALREADY_EXISTS {
            let _ = CloseHandle(h);
            return Ok(None);
        }
        Ok(Some(h))
    }
}

struct State {
    hwnd: HWND,
    app: App,
    overlay: Option<Overlay>,
    taskbar_created: u32,
    /// The problem the tray icon shows, if any (see `App::problems`).
    problem: Option<String>,
    /// The tray icon is in the notification area. Adding it fails while
    /// Explorer isn't ready (at sign-in, say): `tick` tries again.
    icon_added: bool,
    /// The overlay has the global hotkeys suspended (`SuspendHotkeys`):
    /// they are registered when it restores them, not before.
    hotkeys_suspended: bool,
    /// The message another start sends (`setup::SIGNAL_NAME`).
    signal: u32,
}

thread_local! {
    static STATE: RefCell<Option<State>> = const { RefCell::new(None) };
    /// The last model built, served if the overlay asks while STATE is busy.
    static LAST_MODEL: RefCell<Option<Model>> = const { RefCell::new(None) };
    /// The clip saves the card follows. Apart from STATE, so no event is
    /// lost while STATE is busy; borrowed only to decide.
    static SAVE_CARDS: RefCell<SaveCards> =
        RefCell::new(SaveCards::new(Duration::from_millis(NoticeKind::Error.show_ms().into())));
    /// A failed save's note for the overlay that couldn't be set while
    /// STATE was busy; the housekeeping tick sets it (`set_note`).
    static UNSET_NOTE: RefCell<Option<String>> = const { RefCell::new(None) };
}

/// Run `f` with the app state. Returns None if the state is already
/// borrowed (re-entrant window message) or gone.
fn with_state<R>(f: impl FnOnce(&mut State) -> R) -> Option<R> {
    STATE.with(|s| s.try_borrow_mut().ok().and_then(|mut b| b.as_mut().map(f)))
}

/// Runs the tray until Exit. `updated` is true when this process was just
/// installed by an update, so it says so once. `show` opens the overlay
/// once the tray is up (a new install). `ready` runs once the tray's window
/// exists, the last step that can stop the start, before the first tick
/// shows the notes queued so far.
pub fn run(app: App, updated: bool, show: bool, ready: impl FnOnce(&App)) -> Result<()> {
    unsafe {
        let instance = GetModuleHandleW(None)?;
        let class_name = HSTRING::from(CLASS_NAME);
        let class = PCWSTR(class_name.as_ptr());
        let wc = WNDCLASSW { lpfnWndProc: Some(wndproc), hInstance: instance.into(), lpszClassName: class, ..Default::default() };
        if RegisterClassW(&wc) == 0 {
            bail!("RegisterClassW failed");
        }
        let hwnd = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            class,
            w!("Reverie"),
            WS_OVERLAPPED,
            0,
            0,
            0,
            0,
            None,
            None,
            Some(instance.into()),
            None,
        )?;
        ready(&app);

        STATE.with(|s| {
            *s.borrow_mut() = Some(State {
                hwnd,
                app,
                overlay: None,
                taskbar_created: RegisterWindowMessageW(w!("TaskbarCreated")),
                problem: None,
                icon_added: false,
                hotkeys_suspended: false,
                signal: RegisterWindowMessageW(&HSTRING::from(super::setup::SIGNAL_NAME)),
            })
        });
        // Capture and hotkeys run without the icon; `tick` keeps trying.
        try_add_icon(hwnd);
        register_hotkeys(hwnd);
        if updated {
            notify(hwnd, "Reverie updated", &format!("Now running Reverie {CURRENT_VERSION}."), false);
        }
        // Checks run only if enabled when the timer fires, so turning them
        // on or off needs no timer changes.
        SetTimer(Some(hwnd), TIMER_UPDATE_CHECK, FIRST_CHECK_MS, None);
        SetTimer(Some(hwnd), TIMER_TICK, TICK_MS, None);
        // A buffer that started in RAM instead of on the SSD says so now.
        tick(hwnd);
        if show {
            show_overlay(hwnd);
        }

        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        super::crash::exiting();

        // Close the overlay outside any STATE borrow (it may send messages).
        let overlay = with_state(|st| st.overlay.take()).flatten();
        if let Some(mut o) = overlay {
            o.close();
        }
        for id in [HK_SAVE, HK_RECORD, HK_OVERLAY] {
            let _ = UnregisterHotKey(Some(hwnd), id);
        }
        remove_icon(hwnd);
        let _ = DestroyWindow(hwnd);
        if let Some(mut st) = STATE.with(|s| s.borrow_mut().take()) {
            st.app.shutdown();
        }
        Ok(())
    }
}

/// (Re)register all three hotkeys from the current settings, and surface
/// any that another app already owns.
fn register_hotkeys(hwnd: HWND) {
    let Some(keys) = with_state(|st| {
        let h = &st.app.cfg.hotkeys;
        [(HK_SAVE, h.save_clip.clone()), (HK_RECORD, h.record.clone()), (HK_OVERLAY, h.overlay.clone())]
    }) else {
        return;
    };
    let mut taken = Vec::new();
    for (id, text) in keys {
        unsafe {
            let _ = UnregisterHotKey(Some(hwnd), id);
        }
        let Ok(hk) = Hotkey::parse(&text) else { continue };
        let (mods, vk) = hotkey_codes(&hk);
        if unsafe { RegisterHotKey(Some(hwnd), id, mods | MOD_NOREPEAT, vk) }.is_ok() {
            log::info!("hotkey {text} registered");
        } else {
            log::warn!("hotkey {text} is taken by another app");
            taken.push(text);
        }
    }
    let notice = (!taken.is_empty())
        .then(|| format!("{} already used by another app. Change it in Settings.", taken.join(", ")));
    with_state(|st| st.app.hotkey_notice = notice.clone());
    if let Some(n) = notice {
        notify(hwnd, "Hotkey unavailable", &n, true);
    }
}

fn hotkey_codes(h: &Hotkey) -> (HOT_KEY_MODIFIERS, u32) {
    let mut mods = HOT_KEY_MODIFIERS(0);
    if h.alt {
        mods |= MOD_ALT;
    }
    if h.ctrl {
        mods |= MOD_CONTROL;
    }
    if h.shift {
        mods |= MOD_SHIFT;
    }
    if h.win {
        mods |= MOD_WIN;
    }
    let vk = match h.key {
        Key::F(n) => VK_F1.0 as u32 + n as u32 - 1,
        Key::Char(c) => c as u32, // VK codes for A-Z and 0-9 are their ASCII values
        Key::PrintScreen => VK_SNAPSHOT.0 as u32,
        Key::Insert => VK_INSERT.0 as u32,
        Key::Home => VK_HOME.0 as u32,
        Key::End => VK_END.0 as u32,
        Key::PageUp => VK_PRIOR.0 as u32,
        Key::PageDown => VK_NEXT.0 as u32,
    };
    (mods, vk)
}

fn wide<const N: usize>(s: &str) -> [u16; N] {
    let mut out = [0u16; N];
    for (i, c) in s.encode_utf16().take(N - 1).enumerate() {
        out[i] = c;
    }
    out
}

fn icon_data(hwnd: HWND) -> NOTIFYICONDATAW {
    NOTIFYICONDATAW { cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32, hWnd: hwnd, uID: 1, ..Default::default() }
}

/// The tray icon: the logo at the taskbar's icon size, white on a dark
/// taskbar and near-black on a light one, amber while something is wrong.
/// The mark is wide: it fills the square's width, centred.
/// The caller destroys it once the shell has copied it. If drawing it
/// fails, the stock icons stand in (shared: never destroyed).
fn icon(problem: bool) -> Option<TrayIcon> {
    match logo_icon(problem) {
        Ok(h) => Some(TrayIcon { handle: h, owned: true }),
        Err(e) => {
            log::warn!("tray: drawing the logo icon failed: {e}");
            let stock = unsafe { LoadIconW(None, if problem { IDI_WARNING } else { IDI_APPLICATION }) };
            stock.ok().map(|handle| TrayIcon { handle, owned: false })
        }
    }
}

struct TrayIcon {
    handle: HICON,
    owned: bool,
}

impl Drop for TrayIcon {
    fn drop(&mut self) {
        if self.owned {
            unsafe {
                let _ = DestroyIcon(self.handle);
            }
        }
    }
}

fn logo_icon(problem: bool) -> windows::core::Result<HICON> {
    let size = unsafe { GetSystemMetricsForDpi(SM_CXSMICON, GetDpiForSystem()) }.clamp(16, 64) as usize;
    let logo = crate::icons::Icon::Logo;
    let alpha = crate::icons::coverage(&logo.segments(), logo.view_box(), size);
    let [r, g, b] = if problem {
        // theme::NOTICE.
        [0xc6, 0x8e, 0x2f]
    } else if light_taskbar() {
        [0x1c, 0x1c, 0x1c]
    } else {
        [0xff, 0xff, 0xff]
    };
    unsafe {
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: size as i32,
                // Negative: rows from the top, as `coverage` gives them.
                biHeight: -(size as i32),
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits = std::ptr::null_mut();
        let color = CreateDIBSection(None, &info, DIB_RGB_COLORS, &mut bits, None, 0)?;
        // Straight (not premultiplied) alpha, as icons use.
        let pixels = std::slice::from_raw_parts_mut(bits as *mut u8, size * size * 4);
        for (px, &a) in pixels.as_chunks_mut::<4>().0.iter_mut().zip(&alpha) {
            px.copy_from_slice(&[b, g, r, a]);
        }
        // The AND mask is all zeros: the alpha channel decides. Rows of a
        // 1-bit bitmap are padded to 16 bits.
        let zeros = vec![0u8; size.div_ceil(16) * 2 * size];
        let mask = CreateBitmap(size as i32, size as i32, 1, 1, Some(zeros.as_ptr().cast()));
        if mask.is_invalid() {
            let _ = DeleteObject(color.into());
            return Err(windows::core::Error::from_thread());
        }
        let icon = CreateIconIndirect(&ICONINFO { fIcon: true.into(), hbmMask: mask, hbmColor: color, ..Default::default() });
        let _ = DeleteObject(color.into());
        let _ = DeleteObject(mask.into());
        icon
    }
}

/// Whether the taskbar is light (Settings > Personalization > Colors).
/// Read-only; dark when the value is missing.
fn light_taskbar() -> bool {
    let mut value = 0u32;
    let mut size = std::mem::size_of::<u32>() as u32;
    let read = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            w!("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize"),
            w!("SystemUsesLightTheme"),
            RRF_RT_REG_DWORD,
            None,
            Some(&mut value as *mut u32 as *mut std::ffi::c_void),
            Some(&mut size),
        )
    };
    read.is_ok() && value == 1
}

/// Redraws the tray icon (a problem came or went, or the theme changed).
fn refresh_icon(hwnd: HWND) {
    let problem = with_state(|st| st.problem.is_some()).unwrap_or(false);
    let Some(icon) = icon(problem) else { return };
    unsafe {
        let mut nid = icon_data(hwnd);
        nid.uFlags = NIF_ICON;
        nid.hIcon = icon.handle;
        let _ = Shell_NotifyIconW(NIM_MODIFY, &nid);
    }
}

fn add_icon(hwnd: HWND) -> Result<()> {
    let problem = with_state(|st| st.problem.is_some()).unwrap_or(false);
    unsafe {
        let mut nid = icon_data(hwnd);
        nid.uFlags = NIF_ICON | NIF_MESSAGE | NIF_TIP;
        nid.uCallbackMessage = WM_TRAY;
        let icon = icon(problem).context("no tray icon")?;
        nid.hIcon = icon.handle;
        nid.szTip = wide(&tooltip());
        if !Shell_NotifyIconW(NIM_ADD, &nid).as_bool() {
            bail!("could not add the tray icon");
        }
    }
    Ok(())
}

/// Adds the tray icon, recording whether it worked.
fn try_add_icon(hwnd: HWND) {
    let added = match add_icon(hwnd) {
        Ok(()) => true,
        Err(e) => {
            log::warn!("tray: {e:#}; trying again shortly");
            false
        }
    };
    with_state(|st| st.icon_added = added);
}

fn tick(hwnd: HWND) {
    if with_state(|st| !st.icon_added).unwrap_or(false) {
        try_add_icon(hwnd);
    }
    let Some((notes, problem, changed, recording_ended)) = with_state(|st| {
        let was_recording = st.app.has_recording();
        let notes = st.app.tick();
        let problem = st.app.problems().into_iter().next();
        let changed = problem != st.problem;
        st.problem = problem.clone();
        (notes, problem, changed, was_recording && !st.app.has_recording())
    }) else {
        return;
    };
    for note in notes {
        notify(hwnd, &note.title, &note.text, note.error);
    }
    // A recording that ended on its own: the tooltip still says recording.
    if recording_ended && !changed {
        update_tip(hwnd);
    }
    if changed {
        match &problem {
            Some(p) => log::warn!("tray: showing a problem: {p}"),
            None => log::info!("tray: no problems"),
        }
        unsafe {
            let mut nid = icon_data(hwnd);
            nid.uFlags = NIF_ICON | NIF_TIP;
            let icon = icon(problem.is_some());
            if let Some(icon) = &icon {
                nid.hIcon = icon.handle;
            }
            nid.szTip = wide(&tooltip());
            let _ = Shell_NotifyIconW(NIM_MODIFY, &nid);
        }
    }
}

fn tooltip() -> String {
    with_state(|st| {
        if let Some(p) = &st.problem {
            return format!("Reverie: {p}");
        }
        let recording = st.app.is_recording();
        let h = &st.app.cfg.hotkeys;
        match (st.app.paused(), recording) {
            (_, true) => format!("Reverie: recording. {} stops", h.record),
            (true, false) => "Reverie: replay paused".to_string(),
            (false, false) => format!("Reverie: {} saves a clip, {} opens the overlay", h.save_clip, h.overlay),
        }
    })
    .unwrap_or_else(|| "Reverie".to_string())
}

fn update_tip(hwnd: HWND) {
    unsafe {
        let mut nid = icon_data(hwnd);
        nid.uFlags = NIF_TIP;
        nid.szTip = wide(&tooltip());
        let _ = Shell_NotifyIconW(NIM_MODIFY, &nid);
    }
}

fn remove_icon(hwnd: HWND) {
    unsafe {
        let nid = icon_data(hwnd);
        let _ = Shell_NotifyIconW(NIM_DELETE, &nid);
    }
}

/// A chime for a save, unless `notice.sound` is off, at `notice.volume`.
fn chime(chime: Chime) {
    if app::NOTICE_SOUND.load(Ordering::Relaxed) {
        play_chime(chime, app::NOTICE_VOLUME.load(Ordering::Relaxed));
    }
}

/// Until when the last failure chime plays.
static FAILURE_UNTIL: Mutex<Option<Instant>> = Mutex::new(None);

/// The Settings panel's preview: the clip chime at the volume being
/// chosen, before it is saved. The panel asks only while the sound is on
/// in what it shows, so the saved `notice.sound` is not asked again: a
/// chime just unmuted is heard before its save lands. Not while a failure
/// chime plays, which it would cut off.
fn preview_chime(volume: u8) {
    if FAILURE_UNTIL.lock().unwrap_or_else(PoisonError::into_inner).is_some_and(|until| Instant::now() < until) {
        return;
    }
    play_chime(Chime::ClipSaved, volume);
}

/// `chime` at `volume` (`crate::chime_volume`), silent at 0. Windows
/// plays it asynchronously from these static copies of the embedded WAVs
/// (`crate::chime`) at that volume, so they are rebuilt for a new volume
/// only after stopping any chime still playing.
fn play_chime(chime: Chime, volume: u8) {
    if volume == 0 {
        return;
    }
    type Wavs = [Box<[u8]>; Chime::ALL.len()];
    static WAVS: Mutex<Option<(u8, Wavs)>> = Mutex::new(None);
    let mut cache = WAVS.lock().unwrap_or_else(PoisonError::into_inner);
    let wavs = match &mut *cache {
        Some((v, wavs)) if *v == volume => wavs,
        slot => {
            // The order matters: Windows may still be reading the old copies,
            // so they are freed (by `insert`, which drops them) only after
            // the sound has stopped. With no sound named, PlaySound stops the
            // one playing. If that fails they stay, and nothing new plays.
            if slot.is_some() && !unsafe { PlaySoundW(PCWSTR::null(), None, SND_FLAGS(0)) }.as_bool() {
                log::warn!("chime: couldn't stop the chime playing, so the volume stays as it was");
                return;
            }
            &mut slot.insert((volume, Chime::ALL.map(|c| crate::chime_volume::scale_wav(c.wav(), volume).into_boxed_slice()))).1
        }
    };
    let wav = &wavs[Chime::ALL.iter().position(|&c| c == chime).unwrap_or(0)];
    // SND_MEMORY takes the bytes through the string pointer.
    let ok = unsafe { PlaySoundW(PCWSTR(wav.as_ptr().cast()), None, SND_MEMORY | SND_ASYNC | SND_NODEFAULT) };
    if !ok.as_bool() {
        log::warn!("chime: PlaySound failed");
    } else if chime == Chime::ClipFailed {
        *FAILURE_UNTIL.lock().unwrap_or_else(PoisonError::into_inner) = Some(Instant::now() + chime.duration());
    }
}

/// Tells the user something without taking focus: as a
/// card in the chosen corner of a monitor that isn't recorded and has no
/// fullscreen window (see `overlay::notice`). With the card off or no such
/// monitor, a tray notification, but
/// only when nothing is fullscreen, so it never draws over a game; over a
/// game it is only logged (the overlay still shows the result).
fn notify(hwnd: HWND, title: &str, text: &str, error: bool) {
    notify_as(hwnd, title, text, if error { NoticeKind::Error } else { NoticeKind::Done });
}

/// `notify` for any kind of notice. One of work in progress is shown only
/// as the card: its result follows, and a tray notification for each
/// would be two per clip.
fn notify_as(hwnd: HWND, title: &str, text: &str, kind: NoticeKind) {
    let (index, corner) = with_state(|st| (st.app.cfg.video.monitor, st.app.cfg.notice_corner()))
        .unwrap_or((0, Ok(NoticeCorner::DEFAULT)));
    let recorded = super::capture::monitor(index);
    let busy = super::game::fullscreen_monitor();
    if show_notice(recorded, busy, corner.unwrap_or(NoticeCorner::DEFAULT), title, text, kind) {
        return;
    }
    let error = kind == NoticeKind::Error;
    if kind == NoticeKind::Working {
        log::debug!("no card for: {title} {text}");
    } else if busy.is_none() {
        balloon(hwnd, title, text, error);
    } else {
        log::info!("notice not shown over a fullscreen window: {title} {text}");
    }
}

/// A tray notification.
fn balloon(hwnd: HWND, title: &str, text: &str, error: bool) {
    unsafe {
        let mut nid = icon_data(hwnd);
        nid.uFlags = NIF_INFO;
        nid.szInfoTitle = wide(title);
        nid.szInfo = wide(text);
        nid.dwInfoFlags = if error { NIIF_ERROR } else { NIIF_INFO };
        let _ = Shell_NotifyIconW(NIM_MODIFY, &nid);
    }
}

/// Saves a clip. Its events come back as `WM_SAVE_EVENT`, posted from the
/// save's thread in order, so the card and the chime follow the save
/// (`save_event`), each with the save's id.
fn save_clip(hwnd: HWND) {
    static NEXT_ID: AtomicU64 = AtomicU64::new(0);
    let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    let target = hwnd.0 as isize;
    with_state(|st| {
        st.app.save_clip(move |event| {
            let boxed = Box::into_raw(Box::new((id, event)));
            unsafe {
                if PostMessageW(Some(HWND(target as _)), WM_SAVE_EVENT, WPARAM(0), LPARAM(boxed as isize)).is_err() {
                    let (id, event) = *Box::from_raw(boxed);
                    // An end must arrive, or the save stays "writing".
                    if matches!(event, SaveEvent::Finished { .. }) {
                        UNPOSTED.lock().unwrap_or_else(PoisonError::into_inner).push((id, event));
                    }
                }
            }
        })
    });
}

/// Save ends that couldn't be posted (a full message queue); `tick`'s
/// timer hands them to `save_event`.
static UNPOSTED: Mutex<Vec<(u64, SaveEvent)>> = Mutex::new(Vec::new());

fn save_event(hwnd: HWND, id: u64, event: SaveEvent) {
    let step = SAVE_CARDS.with(|c| c.borrow_mut().event(id, event, Instant::now()));
    save_step(hwnd, step);
}

/// Carries out what `SaveCards` decided: the chime when a clip's content
/// is settled, so it is never in the clip it announces (`crate::chime`).
fn save_step(hwnd: HWND, step: Step) {
    if let Some(sound) = step.sound {
        chime(sound);
    }
    if let Some(note) = step.note {
        set_note(note);
    }
    if let Some(card) = step.card {
        let (title, text, kind) = card.text();
        notify_as(hwnd, &title, &text, kind);
    }
    if let Some(at) = step.expire_at {
        let ms = at.saturating_duration_since(Instant::now()).as_millis().clamp(1, u32::MAX as u128) as u32;
        unsafe {
            SetTimer(Some(hwnd), TIMER_SAVE_CARD, ms, None);
        }
    }
}

/// Keeps a failed save's error in the overlay's notice, or, while STATE
/// is busy, leaves it for the housekeeping tick to set; a newer note
/// replaces one still waiting.
fn set_note(note: String) {
    let mut note = Some(note);
    if with_state(|st| st.app.notice = note.take().map(Notice::Other)).is_none() {
        UNSET_NOTE.with(|n| *n.borrow_mut() = note);
    } else {
        UNSET_NOTE.with(|n| n.borrow_mut().take());
    }
}

fn toggle_recording(hwnd: HWND) {
    match with_state(|st| (st.app.has_recording(), st.app.toggle_recording())) {
        Some((_, Ok(started))) => {
            // A balloon with no text never shows, so each has a line.
            let (title, text) = if started {
                ("Recording started", "Press the record hotkey again to stop.")
            } else {
                ("Recording saved", "It's in the clips folder.")
            };
            if !started {
                chime(Chime::RecordingSaved);
            }
            notify(hwnd, title, text, false);
        }
        Some((was_recording, Err(e))) => {
            let title = if was_recording { "Recording failed" } else { "Couldn't start recording" };
            notify(hwnd, title, &format!("{e:#}"), true);
        }
        None => {}
    }
    update_tip(hwnd);
}

fn toggle_overlay(hwnd: HWND) {
    // Close if open. Take it out of STATE first: closing may dispatch
    // messages that ask for the model.
    let existing = with_state(|st| st.overlay.take()).flatten();
    if let Some(mut o) = existing
        && o.is_open()
    {
        o.close();
        // Closing waits while the folder picker is open; keep the handle so
        // the next press doesn't open a second panel.
        if o.is_open() {
            with_state(|st| st.overlay = Some(o));
        }
        return;
    }
    let target = hwnd.0 as isize;
    let model: Box<dyn Fn() -> Model> = Box::new(|| {
        let fresh = with_state(|st| st.app.model());
        if let Some(m) = &fresh {
            LAST_MODEL.with(|l| *l.borrow_mut() = Some(m.clone()));
        }
        fresh.or_else(|| LAST_MODEL.with(|l| l.borrow().clone())).expect("model available")
    });
    // Actions are posted back to the tray window and handled after the
    // overlay's own message returns, so the overlay is never re-entered.
    let on_action: Box<dyn FnMut(Action)> = Box::new(move |action| {
        let boxed = Box::into_raw(Box::new(action));
        unsafe {
            if PostMessageW(Some(HWND(target as _)), WM_OVERLAY_ACTION, WPARAM(0), LPARAM(boxed as isize)).is_err() {
                drop(Box::from_raw(boxed));
            }
        }
    });
    // Prime the cached model so the overlay's first paint has data, with a
    // fresh audio device list.
    let _ = with_state(|st| {
        st.app.refresh_audio_devices();
        st.app.model()
    }).map(|m| LAST_MODEL.with(|l| *l.borrow_mut() = Some(m)));
    match Overlay::open(model, on_action) {
        Ok(o) => {
            with_state(|st| st.overlay = Some(o));
        }
        Err(e) => {
            log::error!("overlay: {e:#}");
            notify(hwnd, "Couldn't open the overlay", &format!("{e:#}"), true);
        }
    }
}

/// Opens the overlay, or brings it to the front if it's open: for another
/// start of Reverie, which shouldn't look like nothing happened.
fn show_overlay(hwnd: HWND) {
    let open = with_state(|st| st.overlay.as_ref().filter(|o| o.is_open()).map(Overlay::focus)).flatten();
    if open.is_none() {
        toggle_overlay(hwnd);
    }
}

fn overlay_action(hwnd: HWND, action: Action) {
    match action {
        Action::SaveClip => save_clip(hwnd),
        Action::PreviewChime(volume) => preview_chime(volume),
        Action::ToggleRecording => toggle_recording(hwnd),
        Action::ToggleReplay => {
            with_state(|st| {
                let p = !st.app.paused();
                st.app.set_paused(p);
            });
            update_tip(hwnd);
        }
        // Shell calls run outside `with_state`: they can pump messages, and a
        // message handled meanwhile must still find the state available.
        Action::PlayClip(p) => app::play(&p),
        Action::RevealClip(p) => app::reveal(&p),
        Action::DeleteClip(p) => {
            let Some((output, thumb)) = with_state(|st| (st.app.output_dir(), st.app.thumbnail_path(&p))) else {
                return;
            };
            if let Err(e) = app::delete_clip(&output, &p, &thumb) {
                notify(hwnd, "Couldn't delete the clip", &format!("{e:#}"), true);
            }
            with_state(|st| st.app.refresh_clips());
        }
        Action::Closed => {
            // Drop the closed overlay, unless a newer one has replaced it.
            let o = with_state(|st| st.overlay.take()).flatten();
            if let Some(o) = o.filter(|o| o.is_open()) {
                with_state(|st| st.overlay = Some(o));
            }
        }
        // The overlay is capturing a new hotkey: release ours so the keypress
        // reaches it instead of triggering the action.
        Action::SuspendHotkeys(true) => {
            with_state(|st| st.hotkeys_suspended = true);
            for id in [HK_SAVE, HK_RECORD, HK_OVERLAY] {
                unsafe {
                    let _ = UnregisterHotKey(Some(hwnd), id);
                }
            }
            log::info!("hotkeys suspended for capture");
        }
        Action::SuspendHotkeys(false) => {
            with_state(|st| st.hotkeys_suspended = false);
            register_hotkeys(hwnd);
        }
        Action::OpenClipsFolder => open_clips_folder(),
        Action::SetAutostart(on) => change_autostart(hwnd, on),
        Action::CheckForUpdates => check_for_updates(hwnd, false),
        Action::InstallUpdate => install_update(hwnd),
        Action::SendReport { id, started, report } => send_report(hwnd, id, started, *report),
        Action::KeepFeedback { draft, seen } => {
            with_state(|st| st.app.feedback.keep(*draft, seen));
        }
        Action::ApplySettings(cfg) => {
            match with_state(|st| st.app.apply_settings(*cfg)) {
                Some(Ok(())) => {
                    // While the overlay holds them suspended, restoring them
                    // registers the new ones: once.
                    if with_state(|st| st.hotkeys_suspended) == Some(false) {
                        register_hotkeys(hwnd);
                    }
                    update_tip(hwnd);
                }
                Some(Err(e)) => {
                    log::error!("apply settings: {e:#}");
                    with_state(|st| st.app.notice = Some(Notice::Other(format!("Settings not applied: {e:#}"))));
                    notify(hwnd, "Settings not applied", &format!("{e:#}"), true);
                }
                None => {}
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Updates. Checks and downloads run on worker threads and post their results
// back here; the swap itself runs on this thread, after capture has stopped.

/// Posts a boxed result to the tray window, from any thread.
fn post_boxed<T: Send + 'static>(target: isize, msg: u32, value: T) {
    let boxed = Box::into_raw(Box::new(value));
    unsafe {
        if PostMessageW(Some(HWND(target as _)), msg, WPARAM(0), LPARAM(boxed as isize)).is_err() {
            drop(Box::from_raw(boxed));
        }
    }
}

/// Sends a feedback report on a worker thread, which posts its outcome
/// back here. If it can't be posted (the app is quitting), the form's
/// deadline ends the wait.
fn send_report(hwnd: HWND, id: u64, started: Instant, report: Report) {
    with_state(|st| st.app.feedback.begin(id, started, &report.text));
    let target = hwnd.0 as isize;
    if let Err(e) = super::feedback::spawn(report, move |outcome| post_boxed(target, WM_FEEDBACK_SENT, (id, outcome))) {
        log::error!("feedback: couldn't start the worker thread: {e}");
        with_state(|st| st.app.feedback.finish(id, Outcome::Failed(MSG_GENERIC.into())));
    }
}

/// Starts a check on a worker thread, unless one is already running.
/// `background` checks are the timed ones: they only run when enabled, and
/// stay quiet (no notification) whatever they find.
fn check_for_updates(hwnd: HWND, background: bool) {
    let started = with_state(|st| {
        if background && !st.app.cfg.updates.check_automatically {
            return false;
        }
        st.app.update.begin_check()
    });
    if started != Some(true) {
        return;
    }
    log::info!("update: checking{}", if background { " (scheduled)" } else { "" });
    let target = hwnd.0 as isize;
    let spawned = std::thread::Builder::new().name("update-check".into()).spawn(move || {
        super::background_thread();
        let result = updater::check().map_err(|e| {
            log::warn!("update: check failed: {e:#}");
            format!("{e}")
        });
        post_boxed(target, WM_UPDATE_CHECKED, result);
    });
    if let Err(e) = spawned {
        with_state(|st| st.app.update.finish_check(Err(format!("{e}"))));
    }
}

/// "Update to X.Y.Z" was clicked: check the folder, then download and
/// verify on a worker thread. The install follows in `install_downloaded`.
fn install_update(hwnd: HWND) {
    let Some(blocker) = with_state(|st| st.app.update_blocker()) else { return };
    if let Some(why) = blocker {
        update_failed(hwnd, why);
        return;
    }
    let paths = match updater::Paths::current() {
        Ok(p) => p,
        Err(e) => return update_failed(hwnd, format!("{e:#}")),
    };
    if let Err(e) = paths.check_writable() {
        return update_failed(hwnd, format!("{e}"));
    }
    let Some(Some(release)) = with_state(|st| st.app.update.begin_download()) else { return };
    log::info!("update: installing {} was requested", release.version);
    let target = hwnd.0 as isize;
    let spawned = std::thread::Builder::new().name("update-download".into()).spawn(move || {
        super::background_thread();
        let result = updater::download(&release, &paths).map(|()| (release, paths)).map_err(|e| {
            log::error!("update: download failed: {e:#}");
            format!("{e}")
        });
        post_boxed(target, WM_UPDATE_DOWNLOADED, result);
    });
    if let Err(e) = spawned {
        update_failed(hwnd, format!("{e}"));
    }
}

type Downloaded = std::result::Result<(Release, updater::Paths), String>;

/// The download is verified: stop capture, swap the exe, start the new one
/// and quit. Any failure puts everything back and leaves this version
/// running.
fn install_downloaded(hwnd: HWND, result: Downloaded) {
    let (release, paths) = match result {
        Ok(r) => r,
        Err(e) => return update_failed(hwnd, e),
    };
    with_state(|st| st.app.update.download_finished());
    // A recording may have started while the download ran. The verified
    // file stays, so clicking Update again doesn't download it again.
    if let Some(Some(why)) = with_state(|st| st.app.update_blocker()) {
        return update_failed(hwnd, why);
    }
    // Close the overlay first, outside any state borrow (closing can send
    // messages). It can't close while the folder picker is up.
    let overlay = with_state(|st| st.overlay.take()).flatten();
    if let Some(mut o) = overlay {
        o.close();
        if o.is_open() {
            with_state(|st| st.overlay = Some(o));
            return update_failed(hwnd, "close the folder picker, then click Update again".into());
        }
    }
    match with_state(|st| st.app.stop_capture_for_update()) {
        Some(Ok(())) => {}
        Some(Err(e)) => return update_failed(hwnd, format!("{e:#}")),
        None => return,
    }
    log::info!("update: installing {}", release.version);
    match updater::swap_and_launch(&paths) {
        Ok(()) => {
            // Let go of the hotkeys now; the new version registers them once
            // this one has exited.
            for id in [HK_SAVE, HK_RECORD, HK_OVERLAY] {
                unsafe {
                    let _ = UnregisterHotKey(Some(hwnd), id);
                }
            }
            unsafe { PostQuitMessage(0) };
        }
        Err(e) => {
            log::error!("update: install failed: {e:#}");
            if let Some(Err(e)) = with_state(|st| st.app.resume_capture()) {
                log::error!("update: restarting capture failed: {e:#}");
                with_state(|st| st.app.notice = Some(Notice::Other(format!("Capture didn't restart after the failed update: {e:#}"))));
            }
            update_failed(hwnd, format!("{e:#}"));
        }
    }
}

/// An install didn't go ahead: show why in the overlay and as a
/// notification (the user asked for it, so this isn't noise).
fn update_failed(hwnd: HWND, reason: String) {
    log::warn!("update: not installed: {}", reason.replace('\n', " "));
    with_state(|st| st.app.update.install_failed(reason.clone()));
    notify(hwnd, "Update not installed", &reason.replace('\n', " "), true);
}

fn open_clips_folder() {
    if let Some(dir) = with_state(|st| st.app.output_dir()) {
        app::open_folder(&dir);
    }
}

fn show_menu(hwnd: HWND) {
    let Some((paused, recording, save_key, record_key, overlay_key, update)) = with_state(|st| {
        let h = st.app.cfg.hotkeys.clone();
        let update = st.app.update.available.as_ref().map(|r| (r.version.clone(), st.app.update.busy()));
        (st.app.paused(), st.app.is_recording(), h.save_clip, h.record, h.overlay, update)
    }) else {
        return;
    };
    unsafe {
        let Ok(menu) = CreatePopupMenu() else { return };
        let item = |flags, id: usize, text: &str| {
            let t = HSTRING::from(text);
            let _ = AppendMenuW(menu, flags, id, &t);
        };
        item(MF_STRING, ID_OVERLAY, &format!("Open overlay\t{overlay_key}"));
        item(MF_STRING, ID_SAVE, &format!("Save clip\t{save_key}"));
        item(MF_STRING, ID_RECORD, &format!("{}\t{record_key}", if recording { "Stop recording" } else { "Start recording" }));
        item(MF_STRING, ID_PAUSE, if paused { "Resume replay" } else { "Pause replay" });
        item(MF_STRING, ID_OPEN_FOLDER, "Open clips folder");
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
        item(if autostart_enabled() { MF_STRING | MF_CHECKED } else { MF_STRING }, ID_AUTOSTART, "Start with Windows");
        item(MF_STRING, ID_SETTINGS, "Edit settings file");
        item(MF_STRING, ID_LOG, "Open log");
        if let Some((version, busy)) = update {
            // Greyed while recording: an update never interrupts one.
            let flags = if recording || busy { MF_STRING | MF_GRAYED } else { MF_STRING };
            let label = if recording { format!("Update to {version} (after recording)") } else { format!("Update to {version}") };
            item(flags, ID_UPDATE, &label);
        }
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
        item(MF_STRING, ID_EXIT, "Exit");
        let mut pt = POINT::default();
        let _ = GetCursorPos(&mut pt);
        // Required so the menu closes when clicking elsewhere.
        let _ = SetForegroundWindow(hwnd);
        let _ = TrackPopupMenu(menu, TPM_RIGHTBUTTON | TPM_BOTTOMALIGN, pt.x, pt.y, Some(0), hwnd, None);
        let _ = DestroyMenu(menu);
    }
}

fn command(hwnd: HWND, id: usize) {
    match id {
        ID_OVERLAY => toggle_overlay(hwnd),
        ID_SAVE => save_clip(hwnd),
        ID_RECORD => toggle_recording(hwnd),
        ID_OPEN_FOLDER => open_clips_folder(),
        ID_PAUSE => overlay_action(hwnd, Action::ToggleReplay),
        ID_AUTOSTART => change_autostart(hwnd, !autostart_enabled()),
        ID_SETTINGS => {
            if let Some(f) = with_state(|st| st.app.config_file()) {
                app::open_in_notepad(&f);
            }
        }
        ID_LOG => {
            if let Some(f) = with_state(|st| st.app.log_file()) {
                app::open_in_notepad(&f);
            }
        }
        ID_UPDATE => install_update(hwnd),
        ID_EXIT => unsafe { PostQuitMessage(0) },
        _ => {}
    }
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        WM_HOTKEY => {
            match wparam.0 as i32 {
                HK_SAVE => save_clip(hwnd),
                HK_RECORD => toggle_recording(hwnd),
                HK_OVERLAY => toggle_overlay(hwnd),
                _ => {}
            }
            LRESULT(0)
        }
        WM_TRAY => {
            match (lparam.0 & 0xFFFF) as u32 {
                WM_RBUTTONUP | WM_CONTEXTMENU => show_menu(hwnd),
                WM_LBUTTONDBLCLK => toggle_overlay(hwnd),
                NIN_BALLOONUSERCLICK => command(hwnd, ID_OPEN_FOLDER),
                _ => {}
            }
            LRESULT(0)
        }
        WM_COMMAND => {
            command(hwnd, wparam.0 & 0xFFFF);
            LRESULT(0)
        }
        WM_SAVE_EVENT => {
            let (id, event) = *unsafe { Box::from_raw(lparam.0 as *mut (u64, SaveEvent)) };
            save_event(hwnd, id, event);
            LRESULT(0)
        }
        WM_TIMER if wparam.0 == TIMER_SAVE_CARD => {
            unsafe {
                let _ = KillTimer(Some(hwnd), TIMER_SAVE_CARD);
            }
            let step = SAVE_CARDS.with(|c| c.borrow_mut().expire(Instant::now()));
            save_step(hwnd, step);
            LRESULT(0)
        }
        WM_OVERLAY_ACTION => {
            let action = unsafe { Box::from_raw(lparam.0 as *mut Action) };
            overlay_action(hwnd, *action);
            LRESULT(0)
        }
        WM_UPDATE_CHECKED => {
            let result = unsafe { Box::from_raw(lparam.0 as *mut std::result::Result<Option<Release>, String>) };
            // Quiet either way: the overlay and the tray menu show the
            // result; nothing pops up.
            with_state(|st| st.app.update.finish_check(*result));
            LRESULT(0)
        }
        WM_UPDATE_DOWNLOADED => {
            let result = unsafe { Box::from_raw(lparam.0 as *mut Downloaded) };
            install_downloaded(hwnd, *result);
            LRESULT(0)
        }
        WM_SHOW_OVERLAY => {
            log::info!("another start asked for the overlay");
            show_overlay(hwnd);
            // A newer copy was opened: look for the update now, so the
            // overlay offers it.
            let theirs = crate::setup::unpack_version(lparam.0 as u64);
            if crate::update::Version::parse(CURRENT_VERSION).is_some_and(|mine| theirs > mine) {
                log::info!("update: Reverie {theirs} was opened; checking now");
                check_for_updates(hwnd, false);
            }
            LRESULT(0)
        }
        WM_FEEDBACK_SENT => {
            let sent = unsafe { Box::from_raw(lparam.0 as *mut (u64, Outcome)) };
            let (id, outcome) = *sent;
            if with_state(|st| st.app.feedback.finish(id, outcome)) == Some(false) {
                log::info!("feedback: the outcome of an older send was dropped");
            }
            LRESULT(0)
        }
        WM_TIMER if wparam.0 == TIMER_TICK => {
            let unposted = std::mem::take(&mut *UNPOSTED.lock().unwrap_or_else(PoisonError::into_inner));
            for (id, event) in unposted {
                save_event(hwnd, id, event);
            }
            if let Some(note) = UNSET_NOTE.with(|n| n.borrow_mut().take()) {
                set_note(note);
            }
            tick(hwnd);
            LRESULT(0)
        }
        WM_SETTINGCHANGE => {
            // Light or dark taskbar: the icon follows.
            refresh_icon(hwnd);
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
        WM_TIMER if wparam.0 == TIMER_UPDATE_CHECK => {
            // After the first, once a day (re-arming replaces the timer).
            unsafe {
                SetTimer(Some(hwnd), TIMER_UPDATE_CHECK, CHECK_EVERY_MS, None);
            }
            check_for_updates(hwnd, true);
            LRESULT(0)
        }
        _ => {
            let ids = with_state(|st| (st.taskbar_created, st.signal, st.hwnd));
            // Another start of Reverie (`setup::signal`). Answered at once;
            // the work happens after the sender has its answer.
            if let Some((_, signal, h)) = ids
                && msg == signal
                && signal != 0
            {
                let next = match wparam.0 {
                    super::setup::SIGNAL_SHOW => Some((WM_SHOW_OVERLAY, WPARAM(0), lparam)),
                    super::setup::SIGNAL_EXIT => {
                        log::info!("asked to exit (Reverie is being removed)");
                        Some((WM_COMMAND, WPARAM(ID_EXIT), LPARAM(0)))
                    }
                    _ => None,
                };
                if let Some((m, w, l)) = next {
                    unsafe {
                        let _ = PostMessageW(Some(h), m, w, l);
                    }
                }
                return LRESULT(super::setup::SIGNAL_ANSWER);
            }
            // Explorer restarted: put the icon back.
            if let Some((tc, _, h)) = ids
                && msg == tc
                && tc != 0
            {
                try_add_icon(h);
            }
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
    }
}

// ---------------------------------------------------------------------------
// Start with Windows: a per-user Run entry (no admin, no service).

pub(super) fn exe_command() -> Result<String> {
    let exe = std::env::current_exe()?;
    Ok(format!("\"{}\"", exe.display()))
}

/// The per-user Run key, open for reading or changing.
pub(super) struct RunKey(pub(super) HKEY);

impl RunKey {
    pub(super) fn open(access: REG_SAM_FLAGS) -> Result<Self> {
        let mut key = HKEY::default();
        unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, RUN_KEY, None, access, &mut key) }.ok()?;
        Ok(Self(key))
    }

    fn exists(&self, name: &str) -> bool {
        let mut size = 0u32;
        unsafe { RegQueryValueExW(self.0, &HSTRING::from(name), None, None, None, Some(&mut size)) }.is_ok()
    }

    /// Makes the value run `command`.
    pub(super) fn set(&mut self, name: &str, command: &str) -> Result<()> {
        let cmd: Vec<u16> = command.encode_utf16().chain(std::iter::once(0)).collect();
        let bytes = unsafe { std::slice::from_raw_parts(cmd.as_ptr() as *const u8, cmd.len() * 2) };
        Ok(unsafe { RegSetValueExW(self.0, &HSTRING::from(name), None, REG_SZ, Some(bytes)) }.ok()?)
    }

    pub(super) fn delete(&mut self, name: &str) -> Result<()> {
        Ok(unsafe { RegDeleteValueW(self.0, &HSTRING::from(name)) }.ok()?)
    }
}

impl Drop for RunKey {
    fn drop(&mut self) {
        unsafe {
            let _ = RegCloseKey(self.0);
        }
    }
}

/// Whether the Run entry exists. Read from the registry each time, so the
/// tray menu and the overlay agree even if it was removed elsewhere (Task
/// Manager's Startup apps).
pub(super) fn autostart_enabled() -> bool {
    RunKey::open(KEY_READ).is_ok_and(|key| key.exists(RUN_VALUE))
}

/// From the tray menu or the overlay's Settings.
fn change_autostart(hwnd: HWND, on: bool) {
    match set_autostart(on) {
        Ok(()) => log::info!("start with Windows: {on}"),
        Err(e) => {
            log::error!("start with Windows: {e:#}");
            notify(hwnd, "Couldn't change startup setting", &format!("{e:#}"), true);
        }
    }
}

fn set_autostart(on: bool) -> Result<()> {
    // While glean's startup entry is there, turning this on moves it over
    // instead, so the two never both start (see `super::rename`).
    if on && let Some(result) = super::rename::enable_autostart() {
        return result;
    }
    let mut key = RunKey::open(KEY_SET_VALUE)?;
    if on { key.set(RUN_VALUE, &exe_command()?) } else { key.delete(RUN_VALUE) }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Lock names of this test's own, so a Reverie or glean running on the
    /// PC doesn't change the outcome.
    fn names(test: &str) -> (String, String) {
        let id = std::process::id();
        (format!("Local\\reverie-test-{test}-{id}"), format!("Local\\glean-test-{test}-{id}"))
    }

    #[test]
    fn a_second_reverie_finds_the_lock_taken() {
        let (own, glean) = names("second");
        let first = take_lock(&own, &glean, Duration::ZERO).unwrap().expect("the lock is free");
        assert_eq!(take_lock(&own, &glean, Duration::ZERO).unwrap().err(), Some(Holder::Reverie));
        // glean, which takes only its own lock, can't start either.
        assert!(mutex(&glean).unwrap().is_none());
        drop(first);
        assert!(take_lock(&own, &glean, Duration::ZERO).unwrap().is_ok(), "free again once dropped");
    }

    #[test]
    fn a_running_glean_keeps_reverie_from_starting() {
        let (own, glean) = names("glean");
        let gleans = mutex(&glean).unwrap().expect("glean's lock is free");
        assert_eq!(take_lock(&own, &glean, Duration::ZERO).unwrap().err(), Some(Holder::Glean));
        // Refusing let go of Reverie's own lock.
        let own_free = mutex(&own).unwrap().expect("Reverie's lock was let go");
        unsafe {
            let _ = CloseHandle(own_free);
        }
        // Still glean after a wait, so the wait ends.
        let started = Instant::now();
        assert_eq!(take_lock(&own, &glean, Duration::from_millis(500)).unwrap().err(), Some(Holder::Glean));
        assert!(started.elapsed() >= Duration::from_millis(500));
        unsafe {
            let _ = CloseHandle(gleans);
        }
        assert!(take_lock(&own, &glean, Duration::ZERO).unwrap().is_ok());
    }

    #[test]
    fn waiting_takes_the_lock_once_let_go() {
        let (own, glean) = names("wait");
        // The previous version, exiting: it holds the lock for a moment.
        let (taken, wait_for_it) = std::sync::mpsc::channel();
        let previous = {
            let (own, glean) = (own.clone(), glean.clone());
            std::thread::spawn(move || {
                let lock = take_lock(&own, &glean, Duration::ZERO).unwrap().expect("the lock is free");
                taken.send(()).unwrap();
                std::thread::sleep(Duration::from_millis(300));
                drop(lock);
            })
        };
        wait_for_it.recv().unwrap();
        assert_eq!(take_lock(&own, &glean, Duration::ZERO).unwrap().err(), Some(Holder::Reverie));
        assert!(take_lock(&own, &glean, Duration::from_secs(5)).unwrap().is_ok());
        previous.join().unwrap();
    }
}
