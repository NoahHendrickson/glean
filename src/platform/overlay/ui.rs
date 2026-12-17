//! The overlay window: creation, focus, corner styling and the message
//! handler. Drawing and UI state live in `render.rs`, `view.rs` and
//! `panel.rs`.
//!
//! Per ANTICHEAT.md this is an ordinary window:
//! - `WS_POPUP` with `WS_EX_TOOLWINDOW` (no taskbar button), nothing else;
//!   not topmost, not layered, not click-through, and fully opaque;
//! - it takes focus the way alt-tabbing to any app does, and on close
//!   hands focus back to the window that had it;
//! - it uses the standard arrow and hand cursors and never moves, clips or
//!   draws a cursor; keys are read from its own `WM_KEYDOWN`, not a hook.
//!
//! It runs on the tray's UI thread, inside the tray's `GetMessageW` loop,
//! so nothing here blocks except the folder picker, which is a standard
//! modal dialog with its own message loop.
//!
//! Ownership: the window and the `Overlay` handle share one `Rc<Shared>`.
//! The window's reference is stored in `GWLP_USERDATA` and released on
//! `WM_NCDESTROY`. Every message takes its own temporary reference first,
//! so the app can close the overlay from inside an action callback (which
//! destroys the window mid-message) without freeing state still in use.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use anyhow::{Result, bail};
use windows::Win32::Foundation::{COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{
    DWMWA_BORDER_COLOR, DWMWA_USE_IMMERSIVE_DARK_MODE, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND,
    DwmSetWindowAttribute,
};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, EndPaint, GetMonitorInfoW, HMONITOR, InvalidateRect, MONITOR_DEFAULTTOPRIMARY, MONITORINFO,
    MonitorFromPoint, MonitorFromWindow, PAINTSTRUCT,
};
use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoInitializeEx};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::WM_MOUSELEAVE;
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, GetDpiForWindow, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, ReleaseCapture, SetCapture, TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent, VK_CONTROL, VK_LWIN, VK_MENU,
    VK_RWIN, VK_SHIFT,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CS_DBLCLKS, CreateWindowExW, DefWindowProcW, DestroyWindow, GWLP_USERDATA, GetClientRect, GetForegroundWindow, GetWindowLongPtrW,
    HTCLIENT, IDC_ARROW, IDC_HAND, IDC_IBEAM, IsWindow, KillTimer, LoadCursorW, PostMessageW, RegisterClassExW, SW_SHOW,
    SWP_NOACTIVATE, SWP_NOZORDER, SetCursor, SetForegroundWindow, SetTimer, SetWindowLongPtrW, SetWindowPos,
    ShowWindow, WA_INACTIVE, WM_ACTIVATE, WM_APP, WM_CHAR, WM_CLOSE, WM_DESTROY, WM_DPICHANGED, WM_ERASEBKGND,
    WM_CAPTURECHANGED, WM_KEYDOWN, WM_KEYUP, WM_LBUTTONDBLCLK, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE,
    WM_MOUSEWHEEL, WM_NCDESTROY, WM_PAINT, WM_SETCURSOR, WM_SIZE, WM_SYSCHAR, WM_SYSKEYDOWN, WM_SYSKEYUP, WM_TIMER,
    WNDCLASSEXW, WS_EX_TOOLWINDOW, WS_POPUP,
};
use windows::core::{BOOL, PCWSTR, w};

use super::format::Mods;
use super::panel::{Effect, Panel, Redraw};
use super::render::{EndResult, Renderer};
use super::theme::{self, PANEL_HEIGHT, PANEL_WIDTH};
use super::thumbnails::Thumbnails;
use super::{Action, Model, clipboard, dialogs};
use crate::config::OverlayMonitor;

const CLASS_NAME: PCWSTR = w!("reverie_overlay");
const TIMER_REFRESH: usize = 1;
/// Model refresh interval: often enough for the buffer and recording
/// clocks to tick smoothly by the second.
const REFRESH_MS: u32 = 250;
/// Posted to ourselves on deactivation; see `WM_ACTIVATE`.
const WM_DEFERRED_DEACTIVATE: u32 = WM_APP + 40;
/// Gap kept between the panel and the monitor edges on small screens.
const SCREEN_MARGIN_DIPS: f32 = 32.0;

thread_local! {
    static CLASS_REGISTERED: Cell<bool> = const { Cell::new(false) };
    static COM_READY: Cell<bool> = const { Cell::new(false) };
}

/// Handle to an open (or closed) overlay. Dropping it closes the overlay.
pub struct Overlay {
    shared: Rc<Shared>,
}

impl Overlay {
    /// Create and show the panel and take focus. Remember the previous
    /// foreground window and give focus back to it on close.
    ///
    /// Call from the UI thread while handling the hotkey, so Windows lets
    /// this process take the foreground.
    pub fn open(model: Box<dyn Fn() -> Model>, on_action: Box<dyn FnMut(Action)>) -> Result<Overlay> {
        unsafe {
            ensure_com();
            let prev = GetForegroundWindow();
            let instance = GetModuleHandleW(None)?;
            register_class(instance.into())?;

            // Open on the primary monitor, or (if chosen in Settings) on
            // the one the user was looking at.
            let first = model();
            let focused = first.settings.overlay_monitor().is_ok_and(|m| m == OverlayMonitor::Focused);
            let monitor = if prev.is_invalid() || !focused {
                MonitorFromPoint(POINT::default(), MONITOR_DEFAULTTOPRIMARY)
            } else {
                MonitorFromWindow(prev, MONITOR_DEFAULTTOPRIMARY)
            };
            let area = monitor_rect(monitor);
            let dpi = monitor_dpi(monitor);
            let renderer = Renderer::new(dpi)?;
            let thumbs = Thumbnails::new()?;

            let r = panel_rect(area, dpi);
            let hwnd = create_window(instance.into(), r)?;

            // If the process isn't per-monitor aware the window reports a
            // different DPI than the monitor; trust the window.
            let window_dpi = match GetDpiForWindow(hwnd) {
                0 => dpi,
                d => d,
            };
            let shared = Rc::new(Shared {
                hwnd: Cell::new(hwnd),
                prev_foreground: prev,
                model,
                on_action: RefCell::new(on_action),
                queued: RefCell::new(Vec::new()),
                panel: RefCell::new(Panel::new(first, (PANEL_WIDTH, PANEL_HEIGHT), super::SYSTEM)),
                renderer: RefCell::new(renderer),
                thumbs: RefCell::new(thumbs),
                dpi: Cell::new(window_dpi),
                closing: Cell::new(false),
                modal: Cell::new(false),
                close_after_modal: Cell::new(false),
                was_active: Cell::new(false),
                tracking_mouse: Cell::new(false),
                utf16: RefCell::new(Utf16Join::default()),
            });
            if window_dpi != dpi {
                if let Ok(mut r) = shared.renderer.try_borrow_mut() {
                    r.set_dpi(window_dpi);
                }
                let r = panel_rect(area, window_dpi);
                let _ = SetWindowPos(hwnd, None, r.left, r.top, r.right - r.left, r.bottom - r.top, SWP_NOZORDER | SWP_NOACTIVATE);
            }

            apply_dwm_style(hwnd);
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, Rc::into_raw(shared.clone()) as isize);
            shared.sync_size();

            SetTimer(Some(hwnd), TIMER_REFRESH, REFRESH_MS, None);
            let _ = ShowWindow(hwnd, SW_SHOW);
            if !SetForegroundWindow(hwnd).as_bool() {
                log::warn!("overlay: Windows refused to bring the panel to the foreground");
            }
            Ok(Overlay { shared })
        }
    }

    pub fn is_open(&self) -> bool {
        !self.shared.hwnd.get().is_invalid()
    }

    /// Brings the open panel to the front. Windows allows it only when the
    /// user just started something, as another start of Reverie does.
    pub fn focus(&self) {
        let hwnd = self.shared.hwnd.get();
        if !hwnd.is_invalid() {
            unsafe {
                let _ = SetForegroundWindow(hwnd);
            }
        }
    }

    pub fn close(&mut self) {
        self.shared.close();
    }
}

impl Drop for Overlay {
    fn drop(&mut self) {
        self.shared.close();
    }
}

/// Creates the (hidden) window with the only styles ANTICHEAT.md allows
/// for the overlay. Kept in one place so the styles are easy to audit.
fn create_window(instance: HINSTANCE, r: RECT) -> Result<HWND> {
    let hwnd = unsafe {
        CreateWindowExW(
            WS_EX_TOOLWINDOW,
            CLASS_NAME,
            w!("Reverie"),
            WS_POPUP,
            r.left,
            r.top,
            r.right - r.left,
            r.bottom - r.top,
            None,
            None,
            Some(instance),
            None,
        )?
    };
    Ok(hwnd)
}

/// WIC and the folder picker need COM on this thread. The tray thread
/// never initializes it, so do it once and never uninitialize: the thread
/// lives as long as the app, and uninitializing while anything else on it
/// still holds a COM pointer would be worse than leaving it initialized.
/// An apartment mismatch (`RPC_E_CHANGED_MODE`) still leaves COM usable.
pub fn ensure_com() {
    COM_READY.with(|ready| {
        if !ready.get() {
            let hr = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) };
            if hr.is_err() {
                log::debug!("overlay: CoInitializeEx: {hr:?}");
            }
            ready.set(true);
        }
    });
}

fn register_class(instance: HINSTANCE) -> Result<()> {
    if CLASS_REGISTERED.with(Cell::get) {
        return Ok(());
    }
    let wc = WNDCLASSEXW {
        cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
        // Double clicks arrive as WM_LBUTTONDBLCLK and are treated as a
        // second click, so fast clicking on steppers isn't lost.
        style: CS_DBLCLKS,
        lpfnWndProc: Some(wndproc),
        hInstance: instance,
        // No class cursor: WM_SETCURSOR picks arrow or hand.
        lpszClassName: CLASS_NAME,
        ..Default::default()
    };
    if unsafe { RegisterClassExW(&wc) } == 0 {
        bail!("RegisterClassExW failed for the overlay");
    }
    CLASS_REGISTERED.with(|c| c.set(true));
    Ok(())
}

fn monitor_rect(monitor: HMONITOR) -> RECT {
    let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
    if unsafe { GetMonitorInfoW(monitor, &mut mi) }.as_bool() {
        mi.rcMonitor
    } else {
        RECT { left: 0, top: 0, right: 1920, bottom: 1080 }
    }
}

pub(super) fn monitor_dpi(monitor: HMONITOR) -> u32 {
    let (mut x, mut y) = (0u32, 0u32);
    match unsafe { GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut x, &mut y) } {
        Ok(()) if x > 0 => x,
        _ => 96,
    }
}

/// The panel's rectangle in pixels: the preferred size, shrunk to fit the
/// monitor, centred on it. Centred on the whole monitor rather than the
/// work area, because over a fullscreen game the taskbar isn't visible.
fn panel_rect(area: RECT, dpi: u32) -> RECT {
    let scale = dpi as f32 / 96.0;
    let (aw, ah) = ((area.right - area.left) as f32, (area.bottom - area.top) as f32);
    let margin = SCREEN_MARGIN_DIPS * scale;
    let w = (PANEL_WIDTH * scale).min(aw - 2.0 * margin).max(320.0).round() as i32;
    let h = (PANEL_HEIGHT * scale).min(ah - 2.0 * margin).max(240.0).round() as i32;
    let left = area.left + ((aw as i32 - w) / 2);
    let top = area.top + ((ah as i32 - h) / 2);
    RECT { left, top, right: left + w, bottom: top + h }
}

/// Rounded corners and a hairline border on Windows 11. Both calls fail
/// harmlessly on Windows 10, which keeps square corners; the panel paints
/// its own hairline as well, so the border is there either way. The panel
/// is solid: no system backdrop, no frame extended into the client area.
pub(super) fn apply_dwm_style(hwnd: HWND) {
    fn set<T>(hwnd: HWND, attr: windows::Win32::Graphics::Dwm::DWMWINDOWATTRIBUTE, value: &T) -> bool {
        unsafe {
            DwmSetWindowAttribute(hwnd, attr, value as *const T as *const _, std::mem::size_of::<T>() as u32).is_ok()
        }
    }
    set(hwnd, DWMWA_USE_IMMERSIVE_DARK_MODE, &BOOL(1));
    set(hwnd, DWMWA_WINDOW_CORNER_PREFERENCE, &DWMWCP_ROUND);
    // The system border follows the rounded corners, which the painted
    // hairline can't. Same colour: the 8% white hairline over the panel.
    let c = theme::BORDER_ON_PANEL;
    set(hwnd, DWMWA_BORDER_COLOR, &COLORREF(c.0 as u32 | (c.1 as u32) << 8 | (c.2 as u32) << 16));
}

struct Shared {
    /// Null once the window is destroyed.
    hwnd: Cell<HWND>,
    prev_foreground: HWND,
    model: Box<dyn Fn() -> Model>,
    on_action: RefCell<Box<dyn FnMut(Action)>>,
    /// Actions raised while `on_action` was already running (for example
    /// the hotkey release when the app closes the overlay from inside a
    /// callback). Delivered as soon as the running callback returns.
    queued: RefCell<Vec<Action>>,
    panel: RefCell<Panel>,
    renderer: RefCell<Renderer>,
    thumbs: RefCell<Thumbnails>,
    dpi: Cell<u32>,
    closing: Cell<bool>,
    /// The folder picker is open. Losing activation to it must not close
    /// the overlay, and closing must wait until it returns.
    modal: Cell<bool>,
    close_after_modal: Cell<bool>,
    /// Only close on deactivation after having been active, so a refused
    /// `SetForegroundWindow` doesn't make the panel vanish.
    was_active: Cell<bool>,
    tracking_mouse: Cell<bool>,
    /// A character outside the BMP arrives as two `WM_CHAR`s.
    utf16: RefCell<Utf16Join>,
}

impl Shared {
    fn scale(&self) -> f32 {
        self.dpi.get() as f32 / 96.0
    }

    fn invalidate(&self) {
        let hwnd = self.hwnd.get();
        if !hwnd.is_invalid() {
            unsafe {
                let _ = InvalidateRect(Some(hwnd), None, false);
            }
        }
    }

    fn relayout(&self) {
        if let (Ok(mut p), Ok(r)) = (self.panel.try_borrow_mut(), self.renderer.try_borrow()) {
            p.relayout(&r.text);
        }
        self.invalidate();
    }

    /// Read the client size into the renderer and the panel.
    fn sync_size(&self) {
        let hwnd = self.hwnd.get();
        let mut rc = RECT::default();
        if unsafe { GetClientRect(hwnd, &mut rc) }.is_err() {
            return;
        }
        let (pw, ph) = ((rc.right - rc.left).max(1) as u32, (rc.bottom - rc.top).max(1) as u32);
        if let Ok(mut r) = self.renderer.try_borrow_mut() {
            r.resize(pw, ph);
        }
        let scale = self.scale();
        if let Ok(mut p) = self.panel.try_borrow_mut() {
            p.size = (pw as f32 / scale, ph as f32 / scale);
        }
        self.relayout();
    }

    fn refresh_model(&self) {
        let model = (self.model)();
        if let Ok(mut thumbs) = self.thumbs.try_borrow_mut() {
            thumbs.retain(model.clips.iter().filter_map(|c| c.thumbnail.as_deref()));
        }
        let effects = match self.panel.try_borrow_mut() {
            Ok(mut p) => {
                p.set_model(model);
                p.tick()
            }
            Err(_) => Vec::new(),
        };
        self.relayout();
        // An autosave, sent once the panel is no longer borrowed. `run`
        // refreshes again; by then nothing is pending, so this ends.
        if !effects.is_empty() {
            self.run(effects);
        }
    }

    fn send(&self, action: Action) {
        let Ok(mut f) = self.on_action.try_borrow_mut() else {
            self.queued.borrow_mut().push(action);
            return;
        };
        f(action);
        loop {
            let next = {
                let mut q = self.queued.borrow_mut();
                (!q.is_empty()).then(|| q.remove(0))
            };
            match next {
                Some(a) => f(a),
                None => break,
            }
        }
    }

    fn run(&self, effects: Vec<Effect>) {
        let mut sent = false;
        for effect in effects {
            match effect {
                Effect::Send(a) => {
                    self.send(a);
                    sent = true;
                }
                Effect::PickFolder => self.pick_folder(),
                Effect::Close => self.close(),
                Effect::Paste => self.paste(),
                Effect::Copy(s) => {
                    clipboard::set_text(self.hwnd.get(), &s);
                }
                Effect::Cut => self.cut(),
            }
        }
        // Reflect the action at once (a paused replay, a new recording)
        // rather than at the next timer tick.
        if sent && !self.hwnd.get().is_invalid() {
            self.refresh_model();
        }
    }

    fn paste(&self) {
        let hwnd = self.hwnd.get();
        if hwnd.is_invalid() {
            return;
        }
        if let Some(s) = clipboard::get_text(hwnd)
            && let Ok(mut p) = self.panel.try_borrow_mut()
        {
            p.form_paste(&s);
        }
        self.relayout();
    }

    fn cut(&self) {
        let hwnd = self.hwnd.get();
        if hwnd.is_invalid() {
            return;
        }
        if let Ok(mut p) = self.panel.try_borrow_mut() {
            p.form_cut(|s| clipboard::set_text(hwnd, s));
        }
        self.relayout();
    }

    fn pick_folder(&self) {
        let hwnd = self.hwnd.get();
        if hwnd.is_invalid() || self.modal.get() {
            return;
        }
        let initial = self
            .panel
            .try_borrow()
            .ok()
            .map(|p| crate::platform::paths::expand(&p.settings().output.folder));
        self.modal.set(true);
        let picked = dialogs::pick_folder(hwnd, initial.as_deref());
        self.modal.set(false);
        if let Some(folder) = picked
            && let Ok(mut p) = self.panel.try_borrow_mut()
        {
            p.set_output_folder(folder);
        }
        self.relayout();
        if self.close_after_modal.take() {
            self.close();
        } else if !self.hwnd.get().is_invalid() {
            // If the user switched to another app while the dialog was
            // open, the panel is no longer active: close it now.
            unsafe {
                let _ = PostMessageW(Some(hwnd), WM_DEFERRED_DEACTIVATE, WPARAM(0), LPARAM(0));
            }
        }
    }

    /// Hand focus back to the previous window (only if we still have it:
    /// if the user clicked elsewhere, leave their choice alone), then
    /// destroy the window. Focus goes first so Windows never activates an
    /// unrelated window in between, which could minimise a fullscreen game.
    fn close(&self) {
        let hwnd = self.hwnd.get();
        if hwnd.is_invalid() || self.closing.get() {
            return;
        }
        if self.modal.get() {
            self.close_after_modal.set(true);
            return;
        }
        self.closing.set(true);
        let release = self.panel.try_borrow_mut().map(|mut p| p.on_close()).unwrap_or_default();
        for effect in release {
            if let Effect::Send(a) = effect {
                self.send(a);
            }
        }
        unsafe {
            let _ = KillTimer(Some(hwnd), TIMER_REFRESH);
            let prev = self.prev_foreground;
            if GetForegroundWindow() == hwnd && !prev.is_invalid() && prev != hwnd && IsWindow(Some(prev)).as_bool() {
                let _ = SetForegroundWindow(prev);
            }
            if let Err(e) = DestroyWindow(hwnd) {
                log::warn!("overlay: DestroyWindow: {e}");
            }
        }
    }

    fn paint(&self, hwnd: HWND) {
        let (Ok(mut renderer), Ok(panel), Ok(mut thumbs)) =
            (self.renderer.try_borrow_mut(), self.panel.try_borrow(), self.thumbs.try_borrow_mut())
        else {
            return;
        };
        thumbs.begin_frame();
        let Some(fresh) = renderer.begin(hwnd) else { return };
        if fresh {
            thumbs.drop_device_bitmaps();
        }
        if let Some(target) = renderer.target() {
            panel.paint(target, &renderer.text, &mut thumbs);
        }
        let mut again = thumbs.pending;
        if let EndResult::Recreated = renderer.end() {
            thumbs.drop_device_bitmaps();
            again = true;
        }
        drop((renderer, panel, thumbs));
        if again {
            self.invalidate();
        }
    }

    fn mouse_point(&self, lparam: LPARAM) -> (f32, f32) {
        let x = (lparam.0 & 0xFFFF) as u16 as i16 as f32;
        let y = ((lparam.0 >> 16) & 0xFFFF) as u16 as i16 as f32;
        let s = self.scale();
        (x / s, y / s)
    }

    fn track_leave(&self, hwnd: HWND) {
        if self.tracking_mouse.get() {
            return;
        }
        let mut tme = TRACKMOUSEEVENT {
            cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
            dwFlags: TME_LEAVE,
            hwndTrack: hwnd,
            dwHoverTime: 0,
        };
        if unsafe { TrackMouseEvent(&mut tme) }.is_ok() {
            self.tracking_mouse.set(true);
        }
    }

    fn handle(&self, hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
        match msg {
            WM_PAINT => {
                let mut ps = PAINTSTRUCT::default();
                unsafe { BeginPaint(hwnd, &mut ps) };
                self.paint(hwnd);
                unsafe {
                    let _ = EndPaint(hwnd, &ps);
                }
                LRESULT(0)
            }
            // Everything is drawn by Direct2D; erasing would flicker.
            WM_ERASEBKGND => LRESULT(1),
            WM_SIZE => {
                self.sync_size();
                LRESULT(0)
            }
            WM_DPICHANGED => {
                self.dpi.set((wparam.0 & 0xFFFF) as u32);
                if let Ok(mut r) = self.renderer.try_borrow_mut() {
                    r.set_dpi(self.dpi.get());
                }
                // Windows suggests a rectangle that keeps the panel the same
                // physical size on the new monitor.
                let suggested = unsafe { *(lparam.0 as *const RECT) };
                unsafe {
                    let _ = SetWindowPos(
                        hwnd,
                        None,
                        suggested.left,
                        suggested.top,
                        suggested.right - suggested.left,
                        suggested.bottom - suggested.top,
                        SWP_NOZORDER | SWP_NOACTIVATE,
                    );
                }
                self.sync_size();
                LRESULT(0)
            }
            WM_TIMER if wparam.0 == TIMER_REFRESH => {
                self.refresh_model();
                LRESULT(0)
            }
            WM_MOUSEMOVE => {
                self.track_leave(hwnd);
                let (x, y) = self.mouse_point(lparam);
                match self.panel.try_borrow_mut().map(|mut p| p.mouse_move(x, y)) {
                    Ok(Redraw::Layout) => self.relayout(),
                    Ok(Redraw::Paint) => self.invalidate(),
                    Ok(Redraw::None) | Err(_) => {}
                }
                LRESULT(0)
            }
            WM_MOUSELEAVE => {
                self.tracking_mouse.set(false);
                if let Ok(mut p) = self.panel.try_borrow_mut() {
                    p.mouse_leave();
                }
                self.invalidate();
                LRESULT(0)
            }
            WM_LBUTTONDOWN | WM_LBUTTONDBLCLK => {
                let (x, y) = self.mouse_point(lparam);
                let (effects, dragging) = self
                    .panel
                    .try_borrow_mut()
                    .map(|mut p| (p.mouse_down(x, y), p.volume_grab.is_some()))
                    .unwrap_or_default();
                // The volume slider follows the pointer, and hears the
                // button let go, outside the window too.
                if dragging {
                    unsafe { SetCapture(hwnd) };
                }
                self.relayout();
                self.run(effects);
                LRESULT(0)
            }
            WM_LBUTTONUP => {
                let (x, y) = self.mouse_point(lparam);
                let effects = self.panel.try_borrow_mut().map(|mut p| p.mouse_up(x, y)).unwrap_or_default();
                unsafe {
                    let _ = ReleaseCapture();
                }
                self.relayout();
                self.run(effects);
                LRESULT(0)
            }
            // Capture taken away mid-drag (another window, Alt+Tab): the
            // drag ends where it is, as if the button were let go.
            WM_CAPTURECHANGED => {
                let effects = self.panel.try_borrow_mut().map(|mut p| p.end_volume_drag()).unwrap_or_default();
                if !effects.is_empty() {
                    self.relayout();
                    self.run(effects);
                }
                LRESULT(0)
            }
            WM_MOUSEWHEEL => {
                let delta = ((wparam.0 >> 16) & 0xFFFF) as u16 as i16;
                if let Ok(mut p) = self.panel.try_borrow_mut() {
                    p.wheel(delta as f32 / 120.0);
                }
                self.relayout();
                LRESULT(0)
            }
            WM_SETCURSOR if (lparam.0 & 0xFFFF) as u32 == HTCLIENT => {
                let (hand, ibeam) = self.panel.try_borrow().map(|p| (p.wants_hand_cursor(), p.wants_ibeam())).unwrap_or_default();
                let shape = if ibeam {
                    IDC_IBEAM
                } else if hand {
                    IDC_HAND
                } else {
                    IDC_ARROW
                };
                unsafe {
                    if let Ok(cursor) = LoadCursorW(None, shape) {
                        SetCursor(Some(cursor));
                    }
                }
                LRESULT(1)
            }
            WM_KEYDOWN | WM_SYSKEYDOWN => {
                let vk = (wparam.0 & 0xFFFF) as u16;
                // Bit 30: the key was already down (auto-repeat).
                let repeat = lparam.0 & (1 << 30) != 0;
                let used = self.panel.try_borrow_mut().ok().and_then(|mut p| {
                    if repeat { p.key_repeat(vk, mods()) } else { p.key_down(vk, mods()) }
                });
                match used {
                    Some(effects) => {
                        self.relayout();
                        self.run(effects);
                        LRESULT(0)
                    }
                    // Swallow unused Alt combinations: the default handler
                    // would beep or enter menu mode, and the panel has no
                    // menu.
                    None if msg == WM_SYSKEYDOWN => LRESULT(0),
                    None => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
                }
            }
            WM_KEYUP | WM_SYSKEYUP => {
                let vk = (wparam.0 & 0xFFFF) as u16;
                if let Some(effects) = self.panel.try_borrow_mut().ok().and_then(|mut p| p.key_up(vk, mods())) {
                    self.relayout();
                    self.run(effects);
                }
                LRESULT(0)
            }
            WM_CHAR => {
                let c = self.utf16.try_borrow_mut().ok().and_then(|mut j| j.push(wparam.0 as u16));
                if let Some(c) = c {
                    let used = self.panel.try_borrow_mut().map(|mut p| p.char_input(c)).unwrap_or(false);
                    if used {
                        self.relayout();
                    }
                }
                LRESULT(0)
            }
            // No menu, so Alt+letter has nothing to open; this avoids the
            // default "no such menu item" beep.
            WM_SYSCHAR => LRESULT(0),
            WM_ACTIVATE => {
                if (wparam.0 & 0xFFFF) as u32 == WA_INACTIVE {
                    // Don't close from inside the activation change itself:
                    // post, and close once it has settled if we're still
                    // inactive. The folder picker is the one expected
                    // reason to lose activation and stay open.
                    if self.was_active.get() && !self.modal.get() && !self.closing.get() {
                        unsafe {
                            let _ = PostMessageW(Some(hwnd), WM_DEFERRED_DEACTIVATE, WPARAM(0), LPARAM(0));
                        }
                    }
                } else {
                    self.was_active.set(true);
                }
                unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
            }
            WM_DEFERRED_DEACTIVATE => {
                if !self.modal.get() && unsafe { GetForegroundWindow() } != hwnd {
                    self.close();
                }
                LRESULT(0)
            }
            // Alt+F4 from the default handler, or anyone asking us to close.
            WM_CLOSE => {
                self.close();
                LRESULT(0)
            }
            WM_DESTROY => {
                unsafe {
                    let _ = KillTimer(Some(hwnd), TIMER_REFRESH);
                }
                // Lets the app drop its handle, freeing the render target and
                // thumbnails now rather than at the next Alt+O.
                self.send(Action::Closed);
                LRESULT(0)
            }
            _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
        }
    }
}

/// Modifier state for the key being processed, from our own message
/// queue's key state (not a global keyboard read).
fn mods() -> Mods {
    let down = |vk: i32| unsafe { GetKeyState(vk) } < 0;
    Mods {
        ctrl: down(VK_CONTROL.0 as i32),
        alt: down(VK_MENU.0 as i32),
        shift: down(VK_SHIFT.0 as i32),
        win: down(VK_LWIN.0 as i32) || down(VK_RWIN.0 as i32),
    }
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const Shared;
    if ptr.is_null() {
        // Messages during CreateWindowExW, before the state is attached,
        // and after WM_NCDESTROY.
        return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
    }
    // A temporary strong reference for the duration of this message, so a
    // nested WM_NCDESTROY (the app closing the overlay from inside an
    // action) can't free the state under us.
    let shared = unsafe {
        Rc::increment_strong_count(ptr);
        Rc::from_raw(ptr)
    };
    if msg == WM_NCDESTROY {
        shared.hwnd.set(HWND::default());
        unsafe {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            // Release the window's own reference.
            drop(Rc::from_raw(ptr));
        }
        return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
    }
    shared.handle(hwnd, msg, wparam, lparam)
}

/// Joins the UTF-16 units `WM_CHAR` delivers into characters: one outside
/// the Basic Multilingual Plane arrives as two messages, a high surrogate
/// and then a low one.
#[derive(Default)]
struct Utf16Join(Option<u16>);

impl Utf16Join {
    fn push(&mut self, unit: u16) -> Option<char> {
        match unit {
            0xD800..=0xDBFF => {
                self.0 = Some(unit);
                None
            }
            0xDC00..=0xDFFF => {
                let high = self.0.take()?;
                char::decode_utf16([high, unit]).next()?.ok()
            }
            _ => {
                self.0 = None;
                char::from_u32(unit as u32)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn surrogate_pairs_join() {
        let mut j = Utf16Join::default();
        let units: Vec<u16> = "a\u{1D11E}\u{e9}".encode_utf16().collect();
        let out: Vec<char> = units.into_iter().filter_map(|u| j.push(u)).collect();
        assert_eq!(out, ['a', '\u{1D11E}', '\u{e9}']);
        // A lone low surrogate is dropped; a lone high one is forgotten.
        assert_eq!(j.push(0xDC00), None);
        assert_eq!(j.push(0xD83D), None);
        assert_eq!(j.push(b'x' as u16), Some('x'));
    }
}
