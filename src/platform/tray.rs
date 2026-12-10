//! Tray icon, menu, global hotkeys, notifications and the overlay.
//!
//! The window here is a hidden, ordinary (not topmost) window that only
//! exists to receive messages. Hotkeys use `RegisterHotKey`, the standard
//! Windows hotkey API; nothing hooks the keyboard.

use std::cell::RefCell;

use anyhow::{Result, bail};
use windows::Win32::Foundation::{
    CloseHandle, ERROR_ALREADY_EXISTS, GetLastError, HANDLE, HWND, LPARAM, LRESULT, POINT, WPARAM,
};
use windows::Win32::System::Diagnostics::Debug::MessageBeep;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, KEY_READ, KEY_SET_VALUE, REG_SAM_FLAGS, REG_SZ, RegCloseKey, RegDeleteValueW,
    RegOpenKeyExW, RegQueryValueExW, RegSetValueExW,
};
use windows::Win32::System::Threading::CreateMutexW;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    HOT_KEY_MODIFIERS, MOD_ALT, MOD_CONTROL, MOD_NOREPEAT, MOD_SHIFT, MOD_WIN, RegisterHotKey, UnregisterHotKey,
    VK_END, VK_F1, VK_HOME, VK_INSERT, VK_NEXT, VK_PRIOR, VK_SNAPSHOT,
};
use windows::Win32::UI::Shell::{
    NIF_ICON, NIF_INFO, NIF_MESSAGE, NIF_TIP, NIIF_ERROR, NIIF_INFO, NIM_ADD, NIM_DELETE, NIM_MODIFY,
    NIN_BALLOONUSERCLICK, NOTIFYICONDATAW, Shell_NotifyIconW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyMenu, DestroyWindow, DispatchMessageW,
    GetCursorPos, GetMessageW, IDI_APPLICATION, LoadIconW, MB_ICONHAND, MB_OK, MF_CHECKED, MF_SEPARATOR, MF_STRING,
    MSG, PostMessageW, PostQuitMessage, RegisterClassW, RegisterWindowMessageW, SetForegroundWindow,
    TPM_BOTTOMALIGN, TPM_RIGHTBUTTON, TrackPopupMenu, TranslateMessage, WINDOW_EX_STYLE, WM_APP, WM_COMMAND,
    WM_CONTEXTMENU, WM_HOTKEY, WM_LBUTTONDBLCLK, WM_RBUTTONUP, WNDCLASSW, WS_OVERLAPPED,
};
use windows::core::{HSTRING, PCWSTR, w};

use super::app::{self, App, SaveResult};
use super::overlay::{Action, Model, Overlay};
use crate::config::{Hotkey, Key};

const WM_TRAY: u32 = WM_APP + 1;
const WM_SAVED: u32 = WM_APP + 2;
const WM_OVERLAY_ACTION: u32 = WM_APP + 3;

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

const RUN_KEY: PCWSTR = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run");
const RUN_VALUE: PCWSTR = w!("rewind");

pub struct Instance(HANDLE);

impl Drop for Instance {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

/// Returns None if another rewind is already running.
pub fn single_instance() -> Result<Option<Instance>> {
    unsafe {
        let h = CreateMutexW(None, true, w!("Local\\rewind-replay-buffer"))?;
        if GetLastError() == ERROR_ALREADY_EXISTS {
            let _ = CloseHandle(h);
            return Ok(None);
        }
        Ok(Some(Instance(h)))
    }
}

struct State {
    hwnd: HWND,
    app: App,
    overlay: Option<Overlay>,
    taskbar_created: u32,
}

thread_local! {
    static STATE: RefCell<Option<State>> = const { RefCell::new(None) };
    /// The last model built, served if the overlay asks while STATE is busy.
    static LAST_MODEL: RefCell<Option<Model>> = const { RefCell::new(None) };
}

/// Run `f` with the app state. Returns None if the state is already
/// borrowed (re-entrant window message) or gone.
fn with_state<R>(f: impl FnOnce(&mut State) -> R) -> Option<R> {
    STATE.with(|s| s.try_borrow_mut().ok().and_then(|mut b| b.as_mut().map(f)))
}

pub fn run(app: App) -> Result<()> {
    unsafe {
        let instance = GetModuleHandleW(None)?;
        let class = w!("rewind_tray");
        let wc = WNDCLASSW { lpfnWndProc: Some(wndproc), hInstance: instance.into(), lpszClassName: class, ..Default::default() };
        if RegisterClassW(&wc) == 0 {
            bail!("RegisterClassW failed");
        }
        let hwnd = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            class,
            w!("rewind"),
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

        STATE.with(|s| {
            *s.borrow_mut() = Some(State {
                hwnd,
                app,
                overlay: None,
                taskbar_created: RegisterWindowMessageW(w!("TaskbarCreated")),
            })
        });
        add_icon(hwnd)?;
        register_hotkeys(hwnd);

        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }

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

fn add_icon(hwnd: HWND) -> Result<()> {
    unsafe {
        let mut nid = icon_data(hwnd);
        nid.uFlags = NIF_ICON | NIF_MESSAGE | NIF_TIP;
        nid.uCallbackMessage = WM_TRAY;
        nid.hIcon = LoadIconW(None, IDI_APPLICATION)?;
        nid.szTip = wide(&tooltip());
        if !Shell_NotifyIconW(NIM_ADD, &nid).as_bool() {
            bail!("could not add the tray icon");
        }
    }
    Ok(())
}

fn tooltip() -> String {
    with_state(|st| {
        let recording = st.app.is_recording();
        let h = &st.app.cfg.hotkeys;
        match (st.app.paused(), recording) {
            (_, true) => format!("rewind: recording. {} stops", h.record),
            (true, false) => "rewind: replay paused".to_string(),
            (false, false) => format!("rewind: {} saves a clip, {} opens the overlay", h.save_clip, h.overlay),
        }
    })
    .unwrap_or_else(|| "rewind".to_string())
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

/// A tray notification. Windows hides these during fullscreen games (focus
/// assist), so saves also play a short sound.
fn notify(hwnd: HWND, title: &str, text: &str, error: bool) {
    unsafe {
        let mut nid = icon_data(hwnd);
        nid.uFlags = NIF_INFO;
        nid.szInfoTitle = wide(title);
        nid.szInfo = wide(text);
        nid.dwInfoFlags = if error { NIIF_ERROR } else { NIIF_INFO };
        let _ = Shell_NotifyIconW(NIM_MODIFY, &nid);
    }
}

fn beep(ok: bool) {
    unsafe {
        let _ = MessageBeep(if ok { MB_OK } else { MB_ICONHAND });
    }
}

fn save_clip(hwnd: HWND) {
    let target = hwnd.0 as isize;
    with_state(|st| {
        st.app.save_clip(move |result| {
            let boxed = Box::into_raw(Box::new(result));
            unsafe {
                if PostMessageW(Some(HWND(target as _)), WM_SAVED, WPARAM(0), LPARAM(boxed as isize)).is_err() {
                    drop(Box::from_raw(boxed));
                }
            }
        })
    });
}

fn toggle_recording(hwnd: HWND) {
    match with_state(|st| (st.app.has_recording(), st.app.toggle_recording())) {
        Some((_, Ok(started))) => {
            beep(true);
            notify(hwnd, if started { "Recording started" } else { "Recording saved" }, "", false);
        }
        Some((was_recording, Err(e))) => {
            beep(false);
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

fn overlay_action(hwnd: HWND, action: Action) {
    match action {
        Action::SaveClip => save_clip(hwnd),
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
            for id in [HK_SAVE, HK_RECORD, HK_OVERLAY] {
                unsafe {
                    let _ = UnregisterHotKey(Some(hwnd), id);
                }
            }
            log::info!("hotkeys suspended for capture");
        }
        Action::SuspendHotkeys(false) => register_hotkeys(hwnd),
        Action::OpenClipsFolder => open_clips_folder(),
        Action::ApplySettings(cfg) => {
            match with_state(|st| st.app.apply_settings(*cfg)) {
                Some(Ok(())) => {
                    register_hotkeys(hwnd);
                    update_tip(hwnd);
                }
                Some(Err(e)) => {
                    log::error!("apply settings: {e:#}");
                    with_state(|st| st.app.notice = Some(format!("Settings not applied: {e:#}")));
                    notify(hwnd, "Settings not applied", &format!("{e:#}"), true);
                }
                None => {}
            }
        }
    }
}

fn open_clips_folder() {
    if let Some(dir) = with_state(|st| st.app.output_dir()) {
        app::open_folder(&dir);
    }
}

fn show_menu(hwnd: HWND) {
    let Some((paused, recording, save_key, record_key, overlay_key)) = with_state(|st| {
        let h = st.app.cfg.hotkeys.clone();
        (st.app.paused(), st.app.is_recording(), h.save_clip, h.record, h.overlay)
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
        ID_AUTOSTART => {
            let on = !autostart_enabled();
            match set_autostart(on) {
                Ok(()) => log::info!("start with Windows: {on}"),
                Err(e) => {
                    log::error!("start with Windows: {e:#}");
                    notify(hwnd, "Couldn't change startup setting", &format!("{e:#}"), true);
                }
            }
        }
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
        WM_SAVED => {
            let result = unsafe { Box::from_raw(lparam.0 as *mut SaveResult) };
            match *result {
                Ok(path) => {
                    beep(true);
                    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                    notify(hwnd, "Clip saved", &name, false);
                }
                Err(e) => {
                    beep(false);
                    notify(hwnd, "Clip not saved", &e, true);
                }
            }
            LRESULT(0)
        }
        WM_OVERLAY_ACTION => {
            let action = unsafe { Box::from_raw(lparam.0 as *mut Action) };
            overlay_action(hwnd, *action);
            LRESULT(0)
        }
        _ => {
            // Explorer restarted: put the icon back.
            let taskbar = with_state(|st| (st.taskbar_created, st.hwnd));
            if let Some((tc, h)) = taskbar
                && msg == tc
                && tc != 0
            {
                let _ = add_icon(h);
            }
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
    }
}

// ---------------------------------------------------------------------------
// Start with Windows: a per-user Run entry (no admin, no service).

fn exe_command() -> Result<String> {
    let exe = std::env::current_exe()?;
    Ok(format!("\"{}\"", exe.display()))
}

fn open_run_key(access: REG_SAM_FLAGS) -> Result<HKEY> {
    let mut key = HKEY::default();
    unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, RUN_KEY, None, access, &mut key) }.ok()?;
    Ok(key)
}

fn autostart_enabled() -> bool {
    let Ok(key) = open_run_key(KEY_READ) else { return false };
    let mut size = 0u32;
    let ok = unsafe { RegQueryValueExW(key, RUN_VALUE, None, None, None, Some(&mut size)) }.is_ok();
    unsafe {
        let _ = RegCloseKey(key);
    }
    ok
}

fn set_autostart(on: bool) -> Result<()> {
    let key = open_run_key(KEY_SET_VALUE)?;
    let result = if on {
        let cmd: Vec<u16> = exe_command()?.encode_utf16().chain(std::iter::once(0)).collect();
        let bytes = unsafe { std::slice::from_raw_parts(cmd.as_ptr() as *const u8, cmd.len() * 2) };
        unsafe { RegSetValueExW(key, RUN_VALUE, None, REG_SZ, Some(bytes)) }.ok()
    } else {
        unsafe { RegDeleteValueW(key, RUN_VALUE) }.ok()
    };
    unsafe {
        let _ = RegCloseKey(key);
    }
    Ok(result?)
}
