//! Crashes: log them, and get Reverie running again so the replay buffer
//! isn't gone until the next login.
//!
//! - A panic on any thread is logged with its backtrace.
//! - A panic on the UI thread ends the process, so the panic hook starts a
//!   new Reverie first (as the updater does, with an argument that makes it
//!   wait for this one to exit).
//! - A capture thread's panic doesn't end the process; the app's watchdog
//!   restarts capture (`App::tick`).
//! - Anything else that kills the process (a crash in a driver, a hang)
//!   is left to Windows: `RegisterApplicationRestart` asks Windows Error
//!   Reporting to start Reverie again.
//!
//! Neither restart happens for a process that crashed within a minute of
//! starting, so a crash at startup can't loop. Everything here is per-user
//! and only ever starts Reverie's own exe (see ANTICHEAT.md).

use std::process::Command;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use windows::Win32::System::Recovery::{
    RESTART_NO_PATCH, RESTART_NO_REBOOT, RegisterApplicationRestart, UnregisterApplicationRestart,
};
use windows::core::HSTRING;

/// The argument a restarted Reverie gets: wait for the crashed one to exit.
pub const AFTER_CRASH_ARG: &str = "--after-crash";

/// A process younger than this isn't restarted (Windows uses the same rule).
const MIN_UPTIME: Duration = Duration::from_secs(60);

static STARTED: OnceLock<Instant> = OnceLock::new();
/// Set once Reverie is quitting on purpose: a panic then doesn't restart it.
static EXITING: AtomicBool = AtomicBool::new(false);

/// Reverie is quitting (Exit, or an update): don't restart after this,
/// whether shutting down panics or crashes outright.
pub fn exiting() {
    EXITING.store(true, Ordering::SeqCst);
    let _ = unsafe { UnregisterApplicationRestart() };
}

/// Installs the panic hook and registers with Windows for a restart. Call
/// once, after the logger is up.
pub fn install() {
    STARTED.get_or_init(Instant::now);
    let default = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let thread = std::thread::current();
        let name = thread.name().unwrap_or("unnamed");
        let backtrace = std::backtrace::Backtrace::force_capture();
        log::error!("crash: thread '{name}' {info}\n{backtrace}");
        if name == "main" && !EXITING.load(Ordering::SeqCst) {
            restart();
        }
        default(info);
    }));
    // Windows passes the same arguments on a restart; no restart after a
    // reboot (the Run key starts Reverie at login) or a Windows update.
    match unsafe { RegisterApplicationRestart(&HSTRING::from(AFTER_CRASH_ARG), RESTART_NO_PATCH | RESTART_NO_REBOOT) } {
        Ok(()) => {}
        Err(e) => log::warn!("crash: couldn't register for a restart by Windows: {e}"),
    }
}

/// Starts a new Reverie that waits for this one to exit.
fn restart() {
    let up = STARTED.get().map_or(Duration::ZERO, Instant::elapsed);
    if up < MIN_UPTIME {
        log::error!("crash: not restarting; Reverie crashed {} s after starting", up.as_secs());
        return;
    }
    let started = std::env::current_exe().and_then(|exe| {
        let dir = exe.parent().map(|d| d.to_path_buf()).unwrap_or_default();
        Command::new(exe).arg(AFTER_CRASH_ARG).current_dir(dir).spawn()
    });
    match started {
        Ok(child) => log::error!("crash: started a new Reverie (process {})", child.id()),
        Err(e) => log::error!("crash: couldn't start a new Reverie: {e}"),
    }
}
