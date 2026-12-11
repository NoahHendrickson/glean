//! Finds the game the user is playing, without touching it.
//!
//! Per ANTICHEAT.md this never opens a handle to another process:
//! - the process ID comes from the foreground window (`GetWindowThreadProcessId`);
//! - the executable name comes from a Toolhelp32 process list snapshot, which
//!   is a system-wide list read from the kernel, not from the game;
//! - whether the game still runs, while it isn't in the foreground, comes
//!   from its window (`IsWindow`), with the snapshot only once that is gone.
//!
//! The snapshot is the costly part, so `GameDetector` takes one only when
//! a fullscreen window of a process it hasn't just looked up comes to the
//! foreground.

use windows::Win32::Foundation::{CloseHandle, HWND, RECT};
use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, HMONITOR, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromWindow};
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
};
use windows::Win32::System::Threading::GetCurrentProcessId;
use windows::Win32::UI::WindowsAndMessaging::{
    GetClassNameW, GetForegroundWindow, GetShellWindow, GetWindowRect, GetWindowThreadProcessId, IsWindow,
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Game {
    pub pid: u32,
    /// Executable name without ".exe", for clip file names.
    pub name: String,
    /// The window that made it the foreground game, as its handle value.
    /// Only ever asked whether it still exists and whose it is.
    window: isize,
}

/// Fullscreen apps that are not games.
const NOT_GAMES: &[&str] = &[
    "explorer", "chrome", "msedge", "firefox", "opera", "brave", "vlc", "mpc-hc64", "mpv", "discord",
    "applicationframehost", "searchhost", "startmenuexperiencehost", "shellexperiencehost", "lockapp", "glean",
    // glean's name before the rename.
    "rewind",
];

/// Finds the foreground game, remembering the last process it looked up.
#[derive(Default)]
pub struct GameDetector {
    /// The (window, process) last looked up, and the executable name the
    /// snapshot gave for it.
    last: Option<((isize, u32), String)>,
}

impl GameDetector {
    /// The foreground window's process, if it covers its whole monitor
    /// (borderless or fullscreen) and isn't on the not-a-game list. The
    /// process snapshot runs only for a window or process other than the
    /// last one looked up; the other checks run every time.
    pub fn foreground_game(&mut self) -> Option<Game> {
        unsafe {
            let hwnd = GetForegroundWindow();
            if hwnd.is_invalid() || hwnd == GetShellWindow() || is_shell_class(hwnd) {
                return None;
            }
            let mut pid = 0u32;
            GetWindowThreadProcessId(hwnd, Some(&mut pid));
            if pid == 0 || pid == GetCurrentProcessId() {
                return None;
            }
            if !covers_monitor(hwnd) {
                return None;
            }
            // The window is part of the key so a recycled process ID (a new
            // process, so a new window) is looked up again.
            let key = (hwnd.0 as isize, pid);
            let name = match &self.last {
                Some((k, name)) if *k == key => name.clone(),
                _ => {
                    // A failed lookup isn't cached, so a transient failure is
                    // retried on the next check.
                    let name = process_name(pid)?;
                    self.last = Some((key, name.clone()));
                    name
                }
            };
            if NOT_GAMES.contains(&name.to_ascii_lowercase().as_str()) {
                return None;
            }
            Some(Game { pid, name, window: key.0 })
        }
    }

    /// Whether `game` is still running: its window still exists and still
    /// belongs to it, or, once that window is gone, the process snapshot
    /// still lists it.
    pub fn is_running(&self, game: &Game) -> bool {
        let hwnd = HWND(game.window as _);
        let mut pid = 0u32;
        let window_alive = unsafe { IsWindow(Some(hwnd)).as_bool() && GetWindowThreadProcessId(hwnd, Some(&mut pid)) != 0 };
        if window_alive && pid == game.pid {
            return true;
        }
        is_running(game.pid)
    }
}

/// The monitor the foreground window covers, if it is fullscreen or
/// borderless (not the desktop or taskbar): where a game would be. Any
/// app, not only a detected game.
pub fn fullscreen_monitor() -> Option<HMONITOR> {
    unsafe {
        let hwnd = GetForegroundWindow();
        if hwnd.is_invalid() || hwnd == GetShellWindow() || is_shell_class(hwnd) || !covers_monitor(hwnd) {
            return None;
        }
        Some(MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST))
    }
}

unsafe fn is_shell_class(hwnd: HWND) -> bool {
    let mut buf = [0u16; 64];
    let n = unsafe { GetClassNameW(hwnd, &mut buf) } as usize;
    let class = String::from_utf16_lossy(&buf[..n]);
    matches!(class.as_str(), "Progman" | "WorkerW" | "Shell_TrayWnd" | "Shell_SecondaryTrayWnd")
}

unsafe fn covers_monitor(hwnd: HWND) -> bool {
    let mut rect = RECT::default();
    if unsafe { GetWindowRect(hwnd, &mut rect) }.is_err() {
        return false;
    }
    let mon = unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) };
    let mut info = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
    if !unsafe { GetMonitorInfoW(mon, &mut info) }.as_bool() {
        return false;
    }
    let m = info.rcMonitor;
    rect.left <= m.left && rect.top <= m.top && rect.right >= m.right && rect.bottom >= m.bottom
}

/// Executable name for a PID from the process snapshot (no process handle).
pub fn process_name(pid: u32) -> Option<String> {
    find_process(|e| e.th32ProcessID == pid).map(|e| exe_name(&e))
}

pub fn is_running(pid: u32) -> bool {
    find_process(|e| e.th32ProcessID == pid).is_some()
}

fn exe_name(e: &PROCESSENTRY32W) -> String {
    let len = e.szExeFile.iter().position(|&c| c == 0).unwrap_or(e.szExeFile.len());
    let name = String::from_utf16_lossy(&e.szExeFile[..len]);
    name.strip_suffix(".exe").or_else(|| name.strip_suffix(".EXE")).unwrap_or(&name).to_string()
}

fn find_process(pred: impl Fn(&PROCESSENTRY32W) -> bool) -> Option<PROCESSENTRY32W> {
    unsafe {
        let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0).ok()?;
        let mut entry = PROCESSENTRY32W { dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
        let mut found = None;
        if Process32FirstW(snap, &mut entry).is_ok() {
            loop {
                if pred(&entry) {
                    found = Some(entry);
                    break;
                }
                if Process32NextW(snap, &mut entry).is_err() {
                    break;
                }
            }
        }
        let _ = CloseHandle(snap);
        found
    }
}
