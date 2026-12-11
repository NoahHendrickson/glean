//! The Windows app: a tray icon, global hotkeys, the Alt+P overlay, and the
//! worker threads (video, audio, clip and recording writers). See
//! ANTICHEAT.md for what this code must never do.

mod aac;
mod app;
mod audio;
mod capture;
mod clock;
mod crash;
mod disk;
mod game;
mod http;
mod logger;
mod nvenc;
#[allow(clippy::all)]
mod nvenc_sys;
mod overlay;
mod paths;
mod recording;
mod thumbs;
mod tray;
mod updater;
mod video;

use std::time::Duration;

use anyhow::Result;
use windows::Win32::System::Threading::{
    GetCurrentThread, SetThreadPriority, THREAD_MODE_BACKGROUND_BEGIN, THREAD_PRIORITY_BELOW_NORMAL,
};
use windows::Win32::UI::HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext};

/// Puts the calling thread in background mode: low CPU, disk and memory
/// priority. For chores that can take as long as they need (saving a clip,
/// update checks), so they never compete with the game. Only ever applied to
/// rewind's own threads.
pub(crate) fn background_thread() {
    unsafe {
        let _ = SetThreadPriority(GetCurrentThread(), THREAD_MODE_BACKGROUND_BEGIN);
    }
}

/// Lowers the calling thread's CPU priority one step, keeping normal disk
/// priority. For work that must keep up but can yield to the game, like
/// writing a recording.
pub(crate) fn below_normal_thread() {
    unsafe {
        let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL);
    }
}

pub fn run() -> Result<()> {
    let result = start();
    // There is no console: an error that ends rewind must reach the log.
    if let Err(e) = &result {
        log::error!("rewind couldn't run: {e:#}");
    }
    result
}

fn start() -> Result<()> {
    // Per-monitor DPI awareness: the overlay renders at the monitor's real
    // scale and Windows never bitmap-stretches it. This only affects our own
    // windows; it does not touch the mouse or system settings.
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }

    let dirs = paths::Dirs::resolve()?;
    logger::init(&dirs.log_file);
    log::info!("rewind {} starting", env!("CARGO_PKG_VERSION"));
    crash::install();

    // Started by the previous version at the end of an update, or after a
    // crash: that process is exiting now, so wait for it to let go of the
    // single-instance lock.
    let has_arg = |arg: &str| std::env::args().skip(1).any(|a| a == arg);
    let after_update = has_arg(crate::update::AFTER_UPDATE_ARG);
    let after_crash = has_arg(crash::AFTER_CRASH_ARG);
    let wait = if after_update {
        log::info!("started by an update; waiting for the previous version to exit");
        // Generous: the files are already swapped, so giving up here would
        // leave no rewind running.
        Duration::from_secs(30)
    } else if after_crash {
        log::warn!("restarted after a crash; waiting for the crashed process to exit");
        Duration::from_secs(10)
    } else {
        Duration::ZERO
    };
    let Some(_instance) = tray::single_instance(wait)? else {
        log::info!("already running; exiting");
        return Ok(());
    };
    // Only now, holding the lock, is it safe to delete a replay buffer
    // file a power cut left.
    disk::remove_stale(&dirs.replay_buffer);

    let (cfg, settings_problem) = paths::load_or_create_config(&dirs.config_file)?;
    log::info!(
        "settings: {}, {} fps, {} Mbps, {} s buffer (~{} MB) in {}, save {}, record {}, overlay {}",
        cfg.video.codec,
        cfg.video.fps,
        cfg.video.bitrate_mbps,
        cfg.replay.seconds,
        cfg.estimated_buffer_mb(),
        cfg.replay.storage,
        cfg.hotkeys.save_clip,
        cfg.hotkeys.record,
        cfg.hotkeys.overlay,
    );

    let app = app::App::start(cfg, dirs)?;
    // And what an update left, once this version has started: until then,
    // the previous version is still there to go back to.
    updater::clean_up(after_update);
    if let Some(problem) = settings_problem {
        app.note("Settings reset", problem, true);
    }
    if after_crash {
        app.note("rewind restarted", "It crashed, so the replay buffer started over. The log has the details.", true);
    }
    let result = tray::run(app, after_update);
    log::info!("rewind stopped");
    result
}
