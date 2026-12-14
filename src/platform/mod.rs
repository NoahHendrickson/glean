//! The Windows app: a tray icon, global hotkeys, the Alt+P overlay, and the
//! worker threads (video, audio, clip and recording writers). See
//! ANTICHEAT.md for what this code must never do.

mod aac;
mod app;
mod audio;
mod capture;
mod clip_save;
mod clock;
mod crash;
mod disk;
mod feedback;
mod game;
mod http;
mod logger;
mod nvenc;
#[allow(clippy::all)]
mod nvenc_sys;
mod overlay;
mod paths;
mod recording;
mod save_card;
mod thumbs;
mod tray;
mod updater;
mod video;

use std::time::Duration;

use anyhow::{Context, Result};
use windows::Win32::System::Threading::{
    GetCurrentThread, SetThreadPriority, THREAD_MODE_BACKGROUND_BEGIN, THREAD_PRIORITY_BELOW_NORMAL,
};
use windows::Win32::UI::HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext};

/// Puts the calling thread in background mode: low CPU, disk and memory
/// priority. For chores that can take as long as they need (saving a clip,
/// update checks), so they never compete with the game. Only ever applied to
/// Reverie's own threads.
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
    // There is no console: an error that ends Reverie must reach the log.
    if let Err(e) = &result {
        log::error!("Reverie couldn't run: {e:#}");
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
    log::info!("Reverie {} starting", env!("CARGO_PKG_VERSION"));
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
        // leave no Reverie running.
        Duration::from_secs(30)
    } else if after_crash {
        log::warn!("restarted after a crash; waiting for the crashed process to exit");
        Duration::from_secs(10)
    } else {
        Duration::ZERO
    };
    let _instance = match tray::single_instance(wait)? {
        Ok(instance) => instance,
        Err(tray::Holder::Reverie) => {
            log::info!("already running; exiting");
            return Ok(());
        }
        Err(tray::Holder::Glean) => {
            log::warn!("not starting: glean is running");
            tray::say_glean_is_running();
            return Ok(());
        }
    };
    // The first start copies glean's settings and takes over its startup
    // entry (see `crate::rename`).
    let carried = crate::rename::carry_over(&paths::legacy(), &dirs.rename_targets());
    if carried.settings {
        tray::take_over_autostart();
    }
    std::fs::create_dir_all(&dirs.settings_dir).context("creating settings folder")?;
    // Only now, holding the lock, is it safe to delete a replay buffer
    // file a power cut left.
    disk::remove_stale(&dirs.replay_buffer);

    let (cfg, settings_problem) = paths::load_or_create_config(&dirs.config_file)?;
    // The size the monitor is captured at, for an automatic maximum; the
    // replay buffer is sized from the same (`App::start`).
    let capture = capture::monitor_size(cfg.video.monitor);
    log::info!(
        "settings: {}, {} fps, maximum {}, {} s buffer (~{} MB) in {}, save {}, record {}, overlay {}",
        cfg.video.codec,
        cfg.video.fps,
        app::max_for_log(&cfg, capture),
        cfg.replay.seconds,
        cfg.estimated_buffer_mb(cfg.max_mbps(capture)),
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
        app.note("Reverie restarted", "It crashed, so the replay buffer started over. The log has the details.", true);
    }
    if carried.settings {
        app.note(
            "glean is now Reverie",
            "Same app, new name. Your settings came across, and clips still save where they did. glean is still installed and untouched.",
            false,
        );
    }
    let result = tray::run(app, after_update);
    log::info!("Reverie stopped");
    result
}
