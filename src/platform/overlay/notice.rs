//! The "Clip saved" card: a small notice shown on a monitor Reverie isn't
//! recording, so it never covers the game or lands in a clip. A clip save
//! shows it twice: "Saving clip" at the key press, then the result, which
//! takes the place of the first in the same window (no flicker; the card
//! has no animation to restart).
//!
//! Per ANTICHEAT.md it is an ordinary window, like the overlay, and never
//! takes focus:
//! - `WS_POPUP` with `WS_EX_TOOLWINDOW` (no taskbar button or Alt-Tab
//!   entry) and `WS_EX_NOACTIVATE` (showing or clicking it never activates
//!   it); not topmost, not layered, not click-through, fully opaque;
//! - it is placed only on a monitor that is neither the recorded one nor
//!   one a fullscreen window covers, so it is never over the game;
//! - it is created for a notice and destroyed a few seconds later (or on
//!   a click); a notice for the same place while it is up only changes
//!   its text, restarts its time and puts it above ordinary windows
//!   again. No sound.
//!
//! It runs on the tray's UI thread. State lives in a thread-local that is
//! never borrowed across a call that can send messages to the window.

use std::cell::{Cell, RefCell};
use std::path::Path;

use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, EndPaint, EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR, InvalidateRect, MONITORINFO,
    PAINTSTRUCT,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, HWND_TOP, IDC_ARROW, LoadCursorW, MA_NOACTIVATE, RegisterClassExW,
    SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_SHOWWINDOW, SetTimer, SetWindowPos, WM_ERASEBKGND, WM_LBUTTONUP, WM_MOUSEACTIVATE,
    WM_NCDESTROY, WM_PAINT, WM_TIMER, WNDCLASSEXW, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_POPUP,
};
use windows::core::{BOOL, PCWSTR, w};

use super::format;
use crate::config::NoticeCorner;
use super::render::{EndResult, Renderer};
use super::theme::{self, Align, Color, Font, Rect};
use super::ui::{apply_dwm_style, monitor_dpi};

const CLASS_NAME: PCWSTR = w!("reverie_notice");
const TIMER_HIDE: usize = 1;
/// How long a notice stays: long enough to glance at, and longer for an
/// error, which has a reason to read.
const SHOW_MS: u32 = 3_000;
const SHOW_ERROR_MS: u32 = 8_000;
/// A notice of work in progress is replaced by its result; this only
/// clears it if the result never comes.
const SHOW_WORKING_MS: u32 = 60_000;

/// The card's size and inset from the work area's corner, in DIPs.
const WIDTH: f32 = 360.0;
const HEIGHT: f32 = 68.0;
const MARGIN: f32 = 24.0;
const ICON: f32 = 22.0;

thread_local! {
    static CLASS_REGISTERED: Cell<bool> = const { Cell::new(false) };
    static NOTICE: RefCell<Option<Notice>> = const { RefCell::new(None) };
}

/// What a notice reports, which sets its icon and how long it stays.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NoticeKind {
    /// Something finished: a check.
    Done,
    /// Something is under way and its result will follow (a clip being
    /// written): three dots.
    Working,
    /// Something failed: an exclamation mark, on red.
    Error,
}

impl NoticeKind {
    pub fn show_ms(self) -> u32 {
        match self {
            NoticeKind::Done => SHOW_MS,
            NoticeKind::Working => SHOW_WORKING_MS,
            NoticeKind::Error => SHOW_ERROR_MS,
        }
    }
}

struct Notice {
    hwnd: HWND,
    renderer: Renderer,
    kind: NoticeKind,
    title: String,
    detail: String,
    /// Where it is: a notice for the same place reuses the window.
    monitor: HMONITOR,
    corner: NoticeCorner,
    work: RECT,
}

/// "Destiny2 · 2:00" for a saved clip: the game and the clip's length.
pub fn clip_detail(path: &Path) -> String {
    let stem = path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    let title = format::clip_title(&stem);
    match crate::mux::mp4_duration(path) {
        Some(d) => format!("{title} · {}", format::clock(d)),
        None => title,
    }
}

/// "Destiny2 · writing the file" while a clip is being saved: the game,
/// as `clip_detail` will show it.
pub fn saving_detail(path: &Path) -> String {
    let stem = path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    format!("{} · writing the file", format::clip_title(&stem))
}

/// Shows a notice in `corner` of a monitor other than `recorded` and the
/// one a fullscreen window covers (`busy`), replacing any notice already
/// up: in the same window if that one is in the same place, so the change
/// doesn't flicker. Returns false, showing nothing, when the corner is
/// `Off`, there is no such monitor, or the window can't be made.
pub fn show_notice(
    recorded: HMONITOR,
    busy: Option<HMONITOR>,
    corner: NoticeCorner,
    title: &str,
    detail: &str,
    kind: NoticeKind,
) -> bool {
    let place = if corner == NoticeCorner::Off { None } else { free_monitor(recorded, busy) };
    let Some(monitor) = place else {
        hide_notice();
        return false;
    };
    let Some(work) = work_area(monitor) else {
        log::warn!("notice: GetMonitorInfoW failed");
        hide_notice();
        return false;
    };
    if replace(monitor, corner, work, title, detail, kind) {
        return true;
    }
    hide_notice();
    match create(monitor, corner, work, title, detail, kind) {
        Ok(()) => true,
        Err(e) => {
            log::warn!("notice: {e:#}");
            false
        }
    }
}

/// Destroys the notice, if one is up.
pub fn hide_notice() {
    // Out of the thread-local first: DestroyWindow sends WM_NCDESTROY,
    // which looks at it.
    let hwnd = NOTICE.with(|n| n.try_borrow_mut().ok().and_then(|mut n| n.take()).map(|n| n.hwnd));
    if let Some(hwnd) = hwnd {
        unsafe {
            let _ = DestroyWindow(hwnd);
        }
    }
}

/// Gives the notice that is up the new text, if it is in the same place,
/// restarts its time and raises it. Returns false if there is no such
/// notice.
fn replace(monitor: HMONITOR, corner: NoticeCorner, work: RECT, title: &str, detail: &str, kind: NoticeKind) -> bool {
    let hwnd = NOTICE.with(|n| {
        let mut guard = n.try_borrow_mut().ok()?;
        let n = guard.as_mut().filter(|n| n.monitor == monitor && n.corner == corner && n.work == work)?;
        n.kind = kind;
        n.title = title.to_string();
        n.detail = detail.to_string();
        Some(n.hwnd)
    });
    let Some(hwnd) = hwnd else { return false };
    unsafe {
        // The same timer id replaces the running timer.
        SetTimer(Some(hwnd), TIMER_HIDE, kind.show_ms(), None);
        // Above other ordinary windows again, as a new card would be (one
        // activated since may cover it), without activating.
        let _ = SetWindowPos(hwnd, Some(HWND_TOP), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
        // Repainted whole, into the window's back buffer: no erase, no
        // blank frame.
        let _ = InvalidateRect(Some(hwnd), None, false);
    }
    true
}

/// The monitor's work area (without its taskbar), in pixels.
fn work_area(monitor: HMONITOR) -> Option<RECT> {
    let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
    unsafe { GetMonitorInfoW(monitor, &mut mi) }.as_bool().then_some(mi.rcWork)
}

/// The first monitor, in enumeration order, that is neither the recorded
/// one nor `busy`.
fn free_monitor(recorded: HMONITOR, busy: Option<HMONITOR>) -> Option<HMONITOR> {
    unsafe extern "system" fn collect(m: HMONITOR, _: HDC, _: *mut RECT, data: LPARAM) -> BOOL {
        let list = unsafe { &mut *(data.0 as *mut Vec<HMONITOR>) };
        list.push(m);
        true.into()
    }
    let mut list: Vec<HMONITOR> = Vec::new();
    unsafe {
        let _ = EnumDisplayMonitors(None, None, Some(collect), LPARAM(&mut list as *mut _ as isize));
    }
    list.into_iter().find(|&m| m != recorded && Some(m) != busy)
}

fn create(
    monitor: HMONITOR,
    corner: NoticeCorner,
    work: RECT,
    title: &str,
    detail: &str,
    kind: NoticeKind,
) -> anyhow::Result<()> {
    unsafe {
        let instance: HINSTANCE = GetModuleHandleW(None)?.into();
        register_class(instance)?;
        let dpi = monitor_dpi(monitor);
        let r = card_rect(work, dpi, corner);
        let hwnd = CreateWindowExW(
            WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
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
        )?;
        // Trust the window's DPI if it differs (as the overlay does).
        let dpi = match GetDpiForWindow(hwnd) {
            0 => dpi,
            d => d,
        };
        let renderer = match Renderer::new(dpi) {
            Ok(r) => r,
            Err(e) => {
                let _ = DestroyWindow(hwnd);
                return Err(e);
            }
        };
        let r = card_rect(work, dpi, corner);
        NOTICE.with(|n| {
            *n.borrow_mut() = Some(Notice {
                hwnd,
                renderer,
                kind,
                title: title.to_string(),
                detail: detail.to_string(),
                monitor,
                corner,
                work,
            })
        });
        apply_dwm_style(hwnd);
        SetTimer(Some(hwnd), TIMER_HIDE, kind.show_ms(), None);
        // Above other ordinary windows on that monitor, without activating.
        let _ = SetWindowPos(
            hwnd,
            Some(HWND_TOP),
            r.left,
            r.top,
            r.right - r.left,
            r.bottom - r.top,
            SWP_NOACTIVATE | SWP_SHOWWINDOW,
        );
    }
    Ok(())
}

/// The card's rectangle in pixels, in `corner` of the work area (that
/// monitor's taskbar is visible, since no fullscreen window covers it, so
/// the card keeps clear of it).
fn card_rect(work: RECT, dpi: u32, corner: NoticeCorner) -> RECT {
    let scale = dpi as f32 / 96.0;
    let w = (WIDTH * scale).round() as i32;
    let h = (HEIGHT * scale).round() as i32;
    let m = (MARGIN * scale).round() as i32;
    let left = match corner {
        NoticeCorner::BottomLeft | NoticeCorner::TopLeft => work.left + m,
        _ => work.right - m - w,
    };
    let top = match corner {
        NoticeCorner::TopLeft | NoticeCorner::TopRight => work.top + m,
        _ => work.bottom - m - h,
    };
    RECT { left, top, right: left + w, bottom: top + h }
}

fn register_class(instance: HINSTANCE) -> anyhow::Result<()> {
    if CLASS_REGISTERED.with(Cell::get) {
        return Ok(());
    }
    let wc = WNDCLASSEXW {
        cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
        lpfnWndProc: Some(wndproc),
        hInstance: instance,
        hCursor: unsafe { LoadCursorW(None, IDC_ARROW)? },
        lpszClassName: CLASS_NAME,
        ..Default::default()
    };
    if unsafe { RegisterClassExW(&wc) } == 0 {
        anyhow::bail!("RegisterClassExW failed for the notice");
    }
    CLASS_REGISTERED.with(|c| c.set(true));
    Ok(())
}

fn paint(hwnd: HWND) {
    let recreated = NOTICE.with(|n| {
        let Ok(mut guard) = n.try_borrow_mut() else { return false };
        let Some(n) = guard.as_mut().filter(|n| n.hwnd == hwnd) else { return false };
        if n.renderer.begin(hwnd).is_none() {
            return false;
        }
        if let Some(t) = n.renderer.target() {
            draw(t, &n.renderer.text, n);
        }
        matches!(n.renderer.end(), EndResult::Recreated)
    });
    if recreated {
        unsafe {
            let _ = InvalidateRect(Some(hwnd), None, false);
        }
    }
}

/// A coloured disc with a check (done), three dots (working) or an
/// exclamation mark (failed), then the title and, below it, the detail.
fn draw(t: &super::render::Target, text: &super::render::Text, n: &Notice) {
    let pad = 2.0 * theme::GRID;
    let (cx, cy) = (pad + ICON / 2.0, HEIGHT / 2.0);
    let disc = if n.kind == NoticeKind::Error { theme::RED } else { theme::ACCENT };
    t.circle(cx, cy, ICON / 2.0, disc);
    let white = Color::rgb(255, 255, 255);
    match n.kind {
        NoticeKind::Error => {
            t.icon_line(cx, cy - 5.0, cx, cy + 1.5, 2.0, white);
            t.circle(cx, cy + 5.0, 1.2, white);
        }
        NoticeKind::Working => {
            for dx in [-5.0, 0.0, 5.0] {
                t.circle(cx + dx, cy, 1.5, white);
            }
        }
        NoticeKind::Done => {
            t.icon_line(cx - 5.0, cy + 0.5, cx - 1.5, cy + 4.0, 2.0, white);
            t.icon_line(cx - 1.5, cy + 4.0, cx + 5.0, cy - 3.5, 2.0, white);
        }
    }
    let x = pad + ICON + 1.5 * theme::GRID;
    let w = WIDTH - x - pad;
    if n.detail.is_empty() {
        t.text(text, &n.title, Rect::new(x, cy - 10.0, w, 20.0), Font::BodyMedium, Align::Leading, theme::TEXT);
    } else {
        t.text(text, &n.title, Rect::new(x, cy - 19.0, w, 20.0), Font::BodyMedium, Align::Leading, theme::TEXT);
        t.text(text, &n.detail, Rect::new(x, cy + 2.0, w, 18.0), Font::Caption, Align::Leading, theme::TEXT_SECONDARY);
    }
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            unsafe { BeginPaint(hwnd, &mut ps) };
            paint(hwnd);
            unsafe {
                let _ = EndPaint(hwnd, &ps);
            }
            LRESULT(0)
        }
        // Everything is drawn by Direct2D; erasing would flicker.
        WM_ERASEBKGND => LRESULT(1),
        // A click never activates it (the game keeps focus); it just
        // dismisses the notice.
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        WM_LBUTTONUP | WM_TIMER => {
            hide_notice();
            LRESULT(0)
        }
        WM_NCDESTROY => {
            // Destroyed some other way (for example at exit): forget it.
            NOTICE.with(|n| {
                if let Ok(mut n) = n.try_borrow_mut()
                    && n.as_ref().is_some_and(|n| n.hwnd == hwnd)
                {
                    *n = None;
                }
            });
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}
