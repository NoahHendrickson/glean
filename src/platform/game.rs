//! Finds the game the user is playing, without touching it.
//!
//! Per ANTICHEAT.md this never opens a handle to another process:
//! - the process ID comes from the foreground window (`GetWindowThreadProcessId`);
//! - the executable name comes from a Toolhelp32 process list snapshot, which
//!   is a system-wide list read from the kernel, not from the game.

use windows::Win32::Foundation::{CloseHandle, HWND, RECT};
use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromWindow};
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
};
use windows::Win32::System::Threading::GetCurrentProcessId;
use windows::Win32::UI::WindowsAndMessaging::{
    GetClassNameW, GetForegroundWindow, GetShellWindow, GetWindowRect, GetWindowThreadProcessId,
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Game {
    pub pid: u32,
    /// Executable name without ".exe", for clip file names.
    pub name: String,
}

/// Fullscreen apps that are not games.
const NOT_GAMES: &[&str] = &[
    "explorer", "chrome", "msedge", "firefox", "opera", "brave", "vlc", "mpc-hc64", "mpv", "discord",
    "applicationframehost", "searchhost", "startmenuexperiencehost", "shellexperiencehost", "lockapp", "rewind",
];

/// The foreground window's process, if it covers its whole monitor
/// (borderless or fullscreen) and isn't on the not-a-game list.
pub fn foreground_game() -> Option<Game> {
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
        let name = process_name(pid)?;
        if NOT_GAMES.contains(&name.to_ascii_lowercase().as_str()) {
            return None;
        }
        Some(Game { pid, name })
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
