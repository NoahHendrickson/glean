//! The Windows app: a tray icon, global hotkeys, the Alt+O overlay, and the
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
pub(crate) mod overlay;
mod paths;
mod rename;
mod recording;
mod save_card;
mod setup;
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
    let has_arg = |arg: &str| std::env::args().skip(1).any(|a| a == arg);
    // From Installed apps. Before the crash handler: removing Reverie must
    // never start it again.
    if has_arg(crate::setup::UNINSTALL_ARG) {
        return setup::uninstall();
    }
    crash::install();

    // Started by the previous version at the end of an update, by the copy
    // that installed this one, or after a crash: that process is exiting
    // now, so wait for it to let go of the single-instance lock.
    let after_update = has_arg(crate::update::AFTER_UPDATE_ARG);
    let after_install = has_arg(crate::setup::AFTER_INSTALL_ARG);
    let after_crash = has_arg(crash::AFTER_CRASH_ARG);
    let start = if after_update {
        crate::setup::Start::AfterUpdate
    } else if after_install {
        crate::setup::Start::AfterInstall
    } else if after_crash {
        crate::setup::Start::AfterCrash
    } else {
        crate::setup::Start::Opened
    };
    let wait = if after_update || after_install {
        log::info!("started by {}; waiting for it to exit", if after_update { "an update" } else { "the copy that installed this one" });
        // Generous: the files are already in place, so giving up here would
        // leave no Reverie running.
        Duration::from_secs(30)
    } else if after_crash {
        log::warn!("restarted after a crash; waiting for the crashed process to exit");
        Duration::from_secs(10)
    } else {
        Duration::ZERO
    };
    let mut instance = match tray::single_instance(wait)? {
        Ok(instance) => instance,
        Err(tray::Holder::Reverie) => {
            // Opened by the user while it runs: show it. A restart after a
            // crash or an update that finds one running just exits.
            if start == crate::setup::Start::Opened {
                log::info!("already running; asking it to open the overlay, then exiting");
                setup::show_running();
            } else {
                log::info!("already running; exiting");
            }
            return Ok(());
        }
        Err(tray::Holder::Glean) => {
            log::warn!("not starting: glean is running");
            // Said only to someone who just opened Reverie, not after an
            // update or a crash.
            if start == crate::setup::Start::Opened {
                rename::say_glean_is_running();
            }
            return Ok(());
        }
    };
    // Where Reverie lives: this copy, or another one to start instead
    // (`crate::setup`). Decided holding the lock, so two copies opened at
    // once don't both install, and before the settings folder exists, since
    // a settings file there means Reverie ran on this account before.
    let setup = setup::prepare(&dirs, start);
    // Another copy is Reverie's home, or this one goes into the install
    // folder: start that copy and exit. If it doesn't start, Reverie runs
    // from here and says why.
    let mut setup_problem = None;
    match setup.as_ref().map(|s| &s.plan) {
        Some(crate::setup::Plan::HandOff(home)) => {
            // It takes the lock itself, so let go first.
            drop(instance);
            match setup::launch(home, None, true) {
                Ok(()) => return Ok(()),
                Err(e) => {
                    log::error!("setup: {e:#}");
                    setup_problem = Some((
                        "Reverie didn't start",
                        format!("The copy at {} didn't start ({e:#}), so this one runs instead.", home.display()),
                    ));
                }
            }
            instance = match tray::single_instance(Duration::ZERO)? {
                Ok(i) => i,
                Err(_) => return Ok(()),
            };
        }
        Some(crate::setup::Plan::Install) => {
            let s = setup.as_ref().expect("a plan");
            // The installed copy waits for this one to exit.
            // A copy that didn't start goes, so the next start doesn't hand
            // off to it.
            let started = setup::install(&s.places, &s.me).and_then(|exe| {
                setup::launch(&exe, Some(crate::setup::AFTER_INSTALL_ARG), true).inspect_err(|_| setup::discard(&exe))
            });
            match started {
                Ok(()) => return Ok(()),
                Err(e) => {
                    log::error!("setup: installing failed: {e:#}");
                    let dir = s.me.parent().unwrap_or(&s.me).display().to_string();
                    setup_problem = Some(("Reverie couldn't install itself", format!("It runs from {dir} for now: {e:#}.")));
                }
            }
        }
        _ => {}
    }
    let _instance = instance;
    std::fs::create_dir_all(&dirs.settings_dir).context("creating settings folder")?;
    // A first start copies glean's settings, and finishes what a cut-short
    // one left (see `crate::rename`).
    let import = rename::begin_import(&dirs);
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
    if let Some((title, text)) = setup_problem {
        app.note(title, text, true);
    }
    // The home records itself, and adds its shortcuts and entries.
    if let Some(s) = &setup {
        for note in setup::settle(s, &app.cfg.hotkeys.overlay) {
            app.note(&note.title, note.text, note.error);
        }
    }
    if let Some(problem) = settings_problem {
        app.note("Settings reset", problem, true);
    }
    if after_crash {
        app.note("Reverie restarted", "It crashed, so the replay buffer started over. The log has the details.", true);
    }
    // glean's "Start with Windows" moves only once nothing can stop the
    // start, so a Reverie that can't start leaves glean starting at sign-in.
    let result = tray::run(app, after_update, after_install, |app| {
        if let Some(notice) = import.finish(rename::take_over_autostart) {
            app.note(notice.title, notice.text, notice.error);
        }
    });
    log::info!("Reverie stopped");
    result
}
