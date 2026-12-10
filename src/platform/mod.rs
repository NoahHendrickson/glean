//! The Windows app: a tray icon, global hotkeys, the Alt+P overlay, and the
//! worker threads (video, audio, clip and recording writers). See
//! ANTICHEAT.md for what this code must never do.

mod aac;
mod app;
mod audio;
mod capture;
mod clock;
mod game;
mod logger;
mod nvenc;
#[allow(clippy::all)]
mod nvenc_sys;
mod overlay;
mod paths;
mod thumbs;
mod tray;
mod video;

use anyhow::Result;
use windows::Win32::UI::HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext};

pub fn run() -> Result<()> {
    // Per-monitor DPI awareness: the overlay renders at the monitor's real
    // scale and Windows never bitmap-stretches it. This only affects our own
    // windows; it does not touch the mouse or system settings.
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }

    let dirs = paths::Dirs::resolve()?;
    logger::init(&dirs.log_file);
    log::info!("rewind {} starting", env!("CARGO_PKG_VERSION"));

    let Some(_instance) = tray::single_instance()? else {
        log::info!("already running; exiting");
        return Ok(());
    };

    let cfg = paths::load_or_create_config(&dirs.config_file)?;
    log::info!(
        "settings: {}, {} fps, {} Mbps, {} s buffer (~{} MB RAM), save {}, record {}, overlay {}",
        cfg.video.codec,
        cfg.video.fps,
        cfg.video.bitrate_mbps,
        cfg.replay.seconds,
        cfg.estimated_buffer_mb(),
        cfg.hotkeys.save_clip,
        cfg.hotkeys.record,
        cfg.hotkeys.overlay,
    );

    let app = app::App::start(cfg, dirs)?;
    let result = tray::run(app);
    log::info!("rewind stopped");
    result
}
