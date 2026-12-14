//! The app's state and actions, owned by the UI thread: the running capture
//! engine, the recording in progress, and everything the tray menu and the
//! overlay can do.

use std::collections::HashMap;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::sync_channel;
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime};

use anyhow::{Context, Result, bail};
use windows::Win32::Foundation::FILETIME;
use windows::Win32::System::SystemInformation::{GetLocalTime, GlobalMemoryStatusEx, MEMORYSTATUSEX};
use windows::Win32::System::Time::{FileTimeToSystemTime, SystemTimeToTzSpecificLocalTime};
use windows::Win32::UI::Shell::{
    FO_DELETE, FOF_ALLOWUNDO, FOF_NOCONFIRMATION, FOF_NOERRORUI, FOF_SILENT, FOF_WANTNUKEWARNING, SHFILEOPSTRUCTW,
    SHFileOperationW,
    ShellExecuteW,
};
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
use windows::core::{HSTRING, PCWSTR, w};

use super::audio::{AudioDevices, AudioNotices};
use super::disk;
use super::game::Game;
use super::overlay::{ClipEntry, Model, StorageInfo};
use super::paths::{self, Dirs};
use super::recording::{self, Saved};
use super::video::Shared;
use super::{audio, video};
use crate::config::{Config, ReplayStorage, TrackLayout};
use crate::disk_ring::{BLOCK, DiskEntry, DiskRing, QUEUE_BLOCKS, WriteStats, file_bytes};
use crate::health::{Counter, Counts};
use crate::holds;
use crate::media::{AudioParams, HNS_PER_SECOND, TickSpan, VideoParams};
use crate::mux::{MovieTimes, mp4_duration};
use crate::replay::{ReplayBuffer, write_clip};
use crate::update::UpdateState;

/// The write totals are logged this often.
const SUMMARY_EVERY: Duration = Duration::from_secs(60 * 60);
/// The health line is logged this often.
const HEALTH_EVERY: Duration = Duration::from_secs(60);
/// After capture failed to start, it is tried again this often.
const ENGINE_RETRY_EVERY: Duration = Duration::from_secs(60);
/// A capture crash this soon after the last one doesn't restart capture
/// straight away or show another card: capture is tried again every
/// `ENGINE_RETRY_EVERY` instead, and the tray icon shows it's down.
const CRASH_QUIET: Duration = Duration::from_secs(10 * 60);
/// A video loop that hasn't ticked for this long is stuck. It ticks at the
/// frame rate whenever it runs, paused or not; between failed restarts it
/// doesn't, but a capture error is shown then instead.
const STUCK_AFTER: Duration = Duration::from_secs(5);
/// How long capture may take to deliver its first frame before the tray
/// shows a problem.
const START_GRACE: Duration = Duration::from_secs(15);

/// Something to tell the user (a card, see `tray::notify`).
pub struct Note {
    pub title: String,
    pub text: String,
    pub error: bool,
}

impl Note {
    fn new(title: &str, text: impl Into<String>, error: bool) -> Self {
        Self { title: title.into(), text: text.into(), error }
    }
}

/// The capture threads for one configuration. Settings changes stop it and
/// start a new one.
struct Engine {
    shared: Arc<Shared>,
    game: Arc<Mutex<Option<Game>>>,
    /// A chosen audio device that couldn't be opened.
    audio_notices: Arc<AudioNotices>,
    threads: Vec<JoinHandle<()>>,
    /// The SSD buffer file to (re)create, when the SSD was chosen.
    disk: Option<DiskTarget>,
    started: Instant,
    /// The health counters and held-frame totals at the last health line
    /// (or the engine's start), and when they were read: a restart brings
    /// new counters and a new time together, so the line's bitrate is always
    /// over its own span.
    last: (Counts, holds::Stats, Instant),
    /// The video loop's tick count at the last `tick`, and when it last
    /// moved: a loop that stops ticking is stuck.
    ticks_seen: (u64, Instant),
}

/// An engine's SSD buffer: where its file goes and how big it is.
#[derive(Clone)]
struct DiskTarget {
    path: PathBuf,
    bytes: u64,
    max_duration: i64,
}

impl DiskTarget {
    /// Create the file and its ring. Call with `disk::creation_lock` held.
    fn open(&self, stats: &Arc<WriteStats>) -> Result<(DiskRing, usize)> {
        disk::open(&self.path, self.bytes, self.max_duration, stats.clone())
    }
}

impl Engine {
    fn start(cfg: &Config, dirs: &Dirs, stats: &Arc<WriteStats>) -> Result<Self> {
        let ram = system_ram_mb();
        let limit_mb = cfg.buffer_ram_limit_mb(ram);
        let ram_limit = limit_mb as usize * 1_000_000;
        // One extra GOP so a full-length clip can still start on a keyframe.
        let max_duration = (cfg.replay.seconds as i64 + 2) * HNS_PER_SECOND;
        let (buffer, disk) = match cfg.storage()? {
            ReplayStorage::Memory => {
                log::info!("replay buffer: {} s in RAM, RAM limit {limit_mb} MB of {ram} MB", cfg.replay.seconds);
                (ReplayBuffer::in_memory(max_duration, ram_limit), None)
            }
            ReplayStorage::Disk => {
                let target = DiskTarget {
                    path: dirs.replay_buffer.clone(),
                    bytes: file_bytes(cfg.disk_buffer_mb(), BLOCK),
                    max_duration,
                };
                let opened = {
                    let _creating = disk::creation_lock();
                    target.open(stats)
                };
                let buffer = match opened {
                    Ok((ring, sector)) => {
                        log_disk_buffer(cfg, &target, sector);
                        ReplayBuffer::on_disk(max_duration, ram_limit, ring)
                    }
                    Err(e) => {
                        let reason = format!("{e:#}");
                        log::warn!(
                            "replay buffer: can't use the SSD ({reason}); {} s in RAM instead, RAM limit {limit_mb} MB of {ram} MB",
                            cfg.replay.seconds
                        );
                        ReplayBuffer::disk_unavailable(max_duration, ram_limit, &reason, Instant::now())
                    }
                };
                (buffer, Some(target))
            }
        };
        let shared = Arc::new(Shared::new(buffer, cfg.video.fps));
        let game = Arc::new(Mutex::new(None));
        let audio_notices = Arc::new(AudioNotices::default());
        let mut threads = Vec::new();
        {
            let (cfg, shared) = (cfg.clone(), shared.clone());
            threads.push(std::thread::Builder::new().name("video".into()).spawn(move || video::run(cfg, shared))?);
        }
        {
            let (cfg, shared, game, notices) = (cfg.clone(), shared.clone(), game.clone(), audio_notices.clone());
            threads.push(
                std::thread::Builder::new().name("audio".into()).spawn(move || audio::run(cfg, shared, game, notices))?,
            );
        }
        let now = Instant::now();
        Ok(Self {
            shared,
            game,
            audio_notices,
            threads,
            disk,
            started: now,
            last: (Counts::default(), holds::Stats::EMPTY, now),
            ticks_seen: (0, now),
        })
    }

    /// Never panics, even after one of its threads did (a poisoned lock).
    fn stop(self) {
        self.shared.stop.store(true, Ordering::Relaxed);
        self.shared.take_tap();
        for t in self.threads {
            let _ = t.join();
        }
        // Close the buffer file, so the next engine can create it again.
        let _creating = disk::creation_lock();
        self.shared.ring.lock().unwrap_or_else(PoisonError::into_inner).shutdown();
    }

    /// A capture thread that ended without being asked to, if any: its name
    /// and whether it panicked. The audio thread ends on its own when audio
    /// can't start at all (`Health::audio_off` says why); nothing else does.
    fn ended_thread(&mut self) -> Option<(String, bool)> {
        let i = self.threads.iter().position(|t| t.is_finished())?;
        let t = self.threads.swap_remove(i);
        let name = t.thread().name().unwrap_or("capture").to_string();
        Some((name, t.join().is_err()))
    }

    /// If the SSD was chosen but the buffer is in RAM, and a minute has
    /// passed since the last try, create the file again on a worker thread
    /// and hand it to the buffer, which switches over once it is full.
    fn retry_disk(&self, stats: &Arc<WriteStats>) {
        let Some(target) = self.disk.clone() else { return };
        if !self.shared.ring.lock().unwrap_or_else(PoisonError::into_inner).begin_disk_retry(Instant::now()) {
            return;
        }
        let (shared, stats) = (self.shared.clone(), stats.clone());
        let spawned = std::thread::Builder::new().name("replay-disk-retry".into()).spawn(move || {
            super::background_thread();
            // Held until the ring is installed or closed, so a capture
            // restart can't create the file meanwhile.
            let _creating = disk::creation_lock();
            // Capture restarted while this thread waited: the new engine
            // owns the file now, so don't create (and so delete) it.
            if shared.stop.load(Ordering::Relaxed) {
                return;
            }
            let result = target.open(&stats);
            let mut buffer = shared.ring.lock().unwrap_or_else(PoisonError::into_inner);
            match result {
                Ok((ring, _)) if shared.stop.load(Ordering::Relaxed) => {
                    drop(buffer);
                    ring.shutdown();
                }
                Ok((ring, _)) => buffer.disk_retry_ready(ring),
                Err(e) => buffer.disk_retry_failed(&format!("{e:#}"), Instant::now()),
            }
        });
        if let Err(e) = spawned {
            self.shared.ring.lock().unwrap_or_else(PoisonError::into_inner).disk_retry_failed(&format!("starting a thread: {e}"), Instant::now());
        }
    }
}

/// The startup line for an SSD buffer: its size, and the RAM it costs.
fn log_disk_buffer(cfg: &Config, target: &DiskTarget, sector: usize) {
    // Video frames plus the clip layout's AAC tracks at 48 kHz, 1024
    // samples a frame (recording-only tracks are never buffered).
    let entries_per_second = cfg.video.fps as u64 + cfg.clip_streams().len() as u64 * 48_000 / 1024;
    let index = entries_per_second * (cfg.replay.seconds as u64 + 2) * std::mem::size_of::<DiskEntry>() as u64;
    // The staging block plus up to two kept for reuse.
    let blocks = 3 * BLOCK as u64;
    log::info!(
        "replay buffer: {} s on the SSD, {} MB file {} ({sector}-byte sectors); RAM overhead about {} MB \
         (index {} MB, staging {} MB), up to {} MB more while the SSD catches up",
        cfg.replay.seconds,
        target.bytes / 1_000_000,
        target.path.display(),
        (index + blocks).div_ceil(1_000_000),
        index.div_ceil(1_000_000),
        blocks / 1_000_000,
        (QUEUE_BLOCKS * BLOCK) / 1_000_000,
    );
}

struct Recording {
    started: Instant,
    /// Ends with the saved file, or why the recording failed.
    writer: JoinHandle<Result<Saved>>,
}

pub struct App {
    pub cfg: Config,
    dirs: Dirs,
    output: PathBuf,
    engine: Option<Engine>,
    recording: Option<Recording>,
    /// The listed clips and the size of all of them, from `clips()`.
    clip_cache: Option<(Instant, Vec<ClipEntry>, u64)>,
    /// Audio endpoints for the Settings tab's device pickers, and when they
    /// were listed. Listed when the overlay opens, then at most every few
    /// seconds while it stays open.
    audio_devices: Option<(Instant, AudioDevices)>,
    /// Clip durations by path, with the modification time they were read
    /// at, so the clip list refresh doesn't reopen unchanged files.
    durations: HashMap<PathBuf, (SystemTime, Option<Duration>)>,
    /// Settings problems: a failed apply, or a replay too long for the RAM.
    pub notice: Option<String>,
    /// Hotkeys another app already owns.
    pub hotkey_notice: Option<String>,
    /// Clip saves still writing on their worker threads. An update waits
    /// for them, since it exits the process; so do a capture restart and
    /// Exit.
    saves_in_flight: Arc<AtomicUsize>,
    /// Saved settings whose capture part waits until no recording or clip
    /// save is running (restarting capture would end or spoil them). Their
    /// other parts already apply (`Config::with_capture_of`).
    pending: Option<Config>,
    /// Update checks and the offered update, for the overlay and tray.
    pub update: UpdateState,
    /// Bytes written to the SSD buffer, this session and today.
    write_stats: Arc<WriteStats>,
    last_summary: Instant,
    /// The buffer's notice at the last `tick`, to notify only new ones.
    last_buffer_notice: Option<String>,
    last_health: Instant,
    /// Capture was stopped on purpose (for an update): don't restart it.
    held: bool,
    /// The last try at starting capture, while it isn't running.
    last_engine_try: Instant,
    /// When a capture thread last crashed.
    last_crash: Option<Instant>,
    /// Waiting to be shown; `tick` hands them to the tray. Shared with the
    /// startup recovery thread.
    notes: Arc<Mutex<Vec<Note>>>,
}

/// Result of a background save, delivered back to the UI thread.
pub type SaveResult = Result<PathBuf, String>;

/// What one clip save tells the UI thread, in this order: `Started` at
/// most once, then always `Finished`. Both come from the save's worker
/// thread, or `Finished` alone comes at once when the save is refused
/// before it starts. Saves can overlap; each has its own events.
#[derive(Debug)]
pub enum SaveEvent {
    /// The replay buffer has been snapshotted, so the clip's content is
    /// settled, and the file for `path` is being written. `chime`: play
    /// the clip chime now. Only when the snapshot is fixed
    /// (`ClipSource::is_fixed`), so nothing heard from here on can be in
    /// this clip.
    Started { path: PathBuf, chime: bool },
    /// The save ended. `chime`: play the clip chime now, because the clip
    /// was saved and `Started` didn't play it.
    Finished { result: SaveResult, chime: bool },
}

/// Reports one save's events, with its one chime: at `Started` when the
/// snapshot is fixed, otherwise once the file is written (as before the
/// card moved to the key press), never for a save that failed.
struct SaveFeedback<F: FnMut(SaveEvent)> {
    report: F,
    chimed: bool,
}

impl<F: FnMut(SaveEvent)> SaveFeedback<F> {
    fn new(report: F) -> Self {
        Self { report, chimed: false }
    }

    fn started(&mut self, path: PathBuf, fixed: bool) {
        self.chimed = fixed;
        (self.report)(SaveEvent::Started { path, chime: fixed });
    }

    /// Takes the feedback: nothing is reported after the end.
    fn finished(mut self, result: SaveResult) {
        let chime = result.is_ok() && !self.chimed;
        (self.report)(SaveEvent::Finished { result, chime });
    }
}

impl App {
    pub fn start(cfg: Config, dirs: Dirs) -> Result<Self> {
        let output = PathBuf::from(paths::expand(&cfg.output.folder));
        // A clips folder on a drive that isn't there yet mustn't stop the
        // replay buffer: saves try to create it again (`ensure_output`).
        let folder_problem = std::fs::create_dir_all(&output).err().map(|e| {
            log::error!("clips folder {}: {e}", output.display());
            format!("The clips folder {} isn't available ({e}). Saves will fail until it is.", output.display())
        });
        let write_stats = Arc::new(WriteStats::new(disk::day_key));
        let engine = Engine::start(&cfg, &dirs, &write_stats)?;
        let notice = replay_fit_notice(&cfg);
        let notes = Arc::new(Mutex::new(Vec::new()));
        recover_recordings(&output, notes.clone());
        if let Some(problem) = folder_problem {
            notes.lock().unwrap_or_else(PoisonError::into_inner).push(Note::new("Clips folder missing", problem, true));
        }
        Ok(Self {
            cfg,
            dirs,
            output,
            engine: Some(engine),
            recording: None,
            clip_cache: None,
            audio_devices: None,
            durations: HashMap::new(),
            notice,
            hotkey_notice: None,
            saves_in_flight: Arc::new(AtomicUsize::new(0)),
            pending: None,
            update: UpdateState::default(),
            write_stats,
            last_summary: Instant::now(),
            last_buffer_notice: None,
            last_health: Instant::now(),
            held: false,
            last_engine_try: Instant::now(),
            last_crash: None,
            notes,
        })
    }

    /// Queue something to tell the user at the next `tick`.
    pub fn note(&self, title: &str, text: impl Into<String>, error: bool) {
        self.notes.lock().unwrap_or_else(PoisonError::into_inner).push(Note::new(title, text, error));
    }

    /// Housekeeping, every few seconds: restart capture threads that died,
    /// reap a recording that ended on its own, try the SSD again after a
    /// fallback, log the health line every minute and the write totals
    /// every hour. Returns what to tell the user: a buffer notice when one
    /// appears (the buffer just left the SSD; later changes to its wording
    /// stay in the overlay), and any queued notes.
    pub fn tick(&mut self) -> Vec<Note> {
        let mut notes = self.apply_pending();
        notes.extend(self.tick_inner());
        notes
    }

    /// Restarts capture with settings that waited for a recording or a
    /// clip save, once neither is running.
    fn apply_pending(&mut self) -> Vec<Note> {
        if self.pending.is_none() || self.capture_in_use() {
            return Vec::new();
        }
        let Some(cfg) = self.pending.take() else { return Vec::new() };
        log::info!("applying the settings that waited for the recording");
        match self.apply_settings(cfg) {
            Ok(()) => Vec::new(),
            Err(e) => {
                log::error!("apply settings: {e:#}");
                // The file has the settings that failed; put back the ones
                // running.
                if let Err(e) = paths::save_config(&self.dirs.config_file, &self.cfg) {
                    log::error!("saving settings: {e:#}");
                }
                self.notice = Some(format!("Settings not applied: {e:#}"));
                vec![Note { title: "Settings not applied".into(), text: format!("{e:#}"), error: true }]
            }
        }
    }

    fn tick_inner(&mut self) -> Vec<Note> {
        self.watch();
        self.is_recording();
        if let Some(engine) = &mut self.engine {
            let ticks = engine.shared.health.counts().get(Counter::Ticks);
            if ticks != engine.ticks_seen.0 {
                engine.ticks_seen = (ticks, Instant::now());
            }
        }
        if let Some(engine) = &self.engine {
            engine.retry_disk(&self.write_stats);
        }
        if self.last_health.elapsed() >= HEALTH_EVERY {
            self.last_health = Instant::now();
            let buffer = self.buffer_mode();
            if let Some(engine) = &mut self.engine {
                let (counts, now) = (engine.shared.health.counts(), Instant::now());
                let (last_counts, last_holds, since) = engine.last;
                let seconds = now.duration_since(since).as_secs_f64();
                log::info!("{}", counts.since(&last_counts).summary(&buffer, seconds));
                let totals = engine.shared.held_frame_totals();
                if let Some(line) = holds::minute_line(&totals.since(&last_holds), seconds) {
                    log::info!("{line}");
                }
                engine.last = (counts, totals, now);
            }
        }
        if self.last_summary.elapsed() >= SUMMARY_EVERY {
            self.last_summary = Instant::now();
            log::info!(
                "replay buffer: {} MB written to the SSD today, {} MB this session; the buffer is {}",
                self.write_stats.today() / 1_000_000,
                self.write_stats.session() / 1_000_000,
                self.buffer_mode(),
            );
        }
        let notice = self.shared().and_then(|s| s.ring.lock().unwrap_or_else(PoisonError::into_inner).notice().map(str::to_string));
        if self.last_buffer_notice.is_none()
            && let Some(n) = &notice
        {
            self.note("Replay buffer in RAM", n.clone(), true);
        }
        self.last_buffer_notice = notice;
        std::mem::take(&mut *self.notes.lock().unwrap_or_else(PoisonError::into_inner))
    }

    /// Where the buffer is, for the log.
    fn buffer_mode(&self) -> String {
        let Some(shared) = self.shared() else { return "stopped".into() };
        if shared.paused() {
            return "paused".into();
        }
        match shared.ring.lock().unwrap_or_else(PoisonError::into_inner).status() {
            st if st.on_disk => format!("on the SSD ({} MB file)", st.size_bytes / 1_000_000),
            st => format!("in RAM ({} MB used)", st.ram_bytes / 1_000_000),
        }
    }

    /// The watchdog: a capture thread that crashed restarts capture, and
    /// capture that isn't running (it failed to start) is tried again every
    /// minute, unless it was stopped on purpose for an update.
    fn watch(&mut self) {
        if let Some(engine) = &mut self.engine
            && let Some((name, panicked)) = engine.ended_thread()
        {
            if !panicked {
                log::warn!("the {name} thread stopped on its own");
                return;
            }
            let again = self.last_crash.is_some_and(|t| t.elapsed() < CRASH_QUIET);
            self.last_crash = Some(Instant::now());
            let recording = self.stop_recording();
            if let Some(e) = self.engine.take() {
                e.stop();
            }
            if again {
                log::error!("the {name} thread crashed again; trying capture again in a minute");
                self.last_engine_try = Instant::now();
                return;
            }
            log::error!("the {name} thread crashed; restarting capture");
            let saved = match recording {
                Some(Ok(saved)) => format!(" The recording was saved as {}.", file_name(&saved.path)),
                Some(Err(e)) => format!(" The recording stopped: {e:#}"),
                None => String::new(),
            };
            match Engine::start(&self.cfg, &self.dirs, &self.write_stats) {
                Ok(engine) => {
                    self.engine = Some(engine);
                    self.note("Capture restarted", format!("glean's {name} thread crashed, so the replay buffer started over.{saved}"), true);
                }
                Err(e) => {
                    log::error!("restarting capture failed: {e:#}");
                    self.last_engine_try = Instant::now();
                    self.note("Capture stopped", format!("glean's {name} thread crashed and capture couldn't restart: {e:#}.{saved}"), true);
                }
            }
            return;
        }
        if self.engine.is_none() && !self.held && self.last_engine_try.elapsed() >= ENGINE_RETRY_EVERY {
            self.last_engine_try = Instant::now();
            match Engine::start(&self.cfg, &self.dirs, &self.write_stats) {
                // Quietly: the tray icon goes back to normal.
                Ok(engine) => {
                    log::info!("capture started again");
                    self.engine = Some(engine);
                }
                Err(e) => log::error!("starting capture failed again: {e:#}"),
            }
        }
    }

    /// What's wrong right now, worst first, for the tray icon and tooltip
    /// and the overlay's notices. Empty when all is well.
    pub fn problems(&self) -> Vec<String> {
        let mut out = Vec::new();
        match &self.engine {
            None if !self.held => out.push("Capture isn't running. glean tries again every minute.".to_string()),
            None => {}
            Some(engine) => {
                let shared = &engine.shared;
                let stuck = engine.ticks_seen.1.elapsed();
                if let Some(error) = shared.health.capture_error() {
                    out.push(format!("Capture is restarting: {error}"));
                } else if stuck >= STUCK_AFTER && engine.started.elapsed() >= START_GRACE {
                    out.push(format!("Capture is stuck: the video loop hasn't run for {} s.", stuck.as_secs()));
                } else if shared.active()
                    && shared.video.lock().unwrap_or_else(PoisonError::into_inner).is_none()
                    && engine.started.elapsed() >= START_GRACE
                {
                    out.push("Capture hasn't started: no frames from the monitor yet.".to_string());
                }
                if let Some(why) = shared.health.audio_off() {
                    out.push(format!("Audio is off: {why}"));
                }
                if let Some(n) = shared.ring.lock().unwrap_or_else(PoisonError::into_inner).notice() {
                    out.push(n.to_string());
                }
                out.extend(engine.audio_notices.lines());
            }
        }
        out.extend(self.hotkey_notice.clone());
        out
    }

    /// Whether a recording or a clip save would be cut short by stopping
    /// capture now.
    fn capture_in_use(&self) -> bool {
        self.recording.is_some() || self.saves_in_flight.load(Ordering::SeqCst) > 0
    }

    pub fn shutdown(&mut self) {
        // A clip being saved reads the buffer for a while: let it finish
        // (the process exits after this).
        let deadline = Instant::now() + Duration::from_secs(30);
        while self.saves_in_flight.load(Ordering::SeqCst) > 0 && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(50));
        }
        if self.saves_in_flight.load(Ordering::SeqCst) > 0 {
            log::warn!("exit: a clip save didn't finish in 30 s");
        }
        self.stop_recording();
        if let Some(e) = self.engine.take() {
            e.stop();
        }
        if let Some(r) = self.recording.take() {
            let _ = r.writer.join();
        }
    }

    /// The running engine's shared state. None only while capture is
    /// stopped for an update (or a settings change that failed to restart).
    fn shared(&self) -> Option<&Arc<Shared>> {
        self.engine.as_ref().map(|e| &e.shared)
    }

    fn game_name(&self) -> String {
        let game = self.engine.as_ref().and_then(|e| e.game.lock().unwrap_or_else(PoisonError::into_inner).clone());
        game.map(|g| g.name).unwrap_or_else(|| "Desktop".into())
    }

    /// A file's audio tracks for `layout`, in file order, as (index used in
    /// `StreamId::Audio`, params). The writers skip every other stream the
    /// replay buffer or the recording tap carries.
    fn audio_tracks(layout: TrackLayout) -> Vec<(u8, AudioParams)> {
        layout
            .streams()
            .iter()
            .map(|s| (s.index(), AudioParams { sample_rate: 48_000, channels: 2, name: s.name().into() }))
            .collect()
    }

    /// A new clip or recording's path, not used by any other file.
    fn new_path(&self, suffix: &str) -> PathBuf {
        let name = sanitize(&self.game_name());
        recording::unique_path(&self.output, &format!("{name} {}{suffix}", paths::timestamp()))
    }

    /// Creates the clips folder if it's missing (its drive wasn't there at
    /// startup, or it was deleted).
    fn ensure_output(&self) -> Result<()> {
        std::fs::create_dir_all(&self.output).with_context(|| format!("creating clip folder {}", self.output.display()))
    }

    pub fn thumbnail_path(&self, clip: &Path) -> PathBuf {
        let stem = clip.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
        self.dirs.thumbs.join(format!("{stem}.jpg"))
    }

    /// Save the replay buffer. Snapshotting and writing happen on a worker
    /// thread; `report` runs there with the save's events (see
    /// `SaveEvent`), or here, with `Finished` alone, if the save is refused.
    pub fn save_clip(&mut self, report: impl FnMut(SaveEvent) + Send + 'static) {
        let feedback = SaveFeedback::new(report);
        let Some(shared) = self.shared().cloned() else {
            feedback.finished(Err("capture isn't running".into()));
            return;
        };
        let seconds = self.cfg.replay.seconds as i64;
        if let Err(e) = self.ensure_output() {
            feedback.finished(Err(format!("{e:#}")));
            return;
        }
        let path = self.new_path("");
        // Reserve the name now, on this thread: the next save, even in the
        // same second, then picks another.
        let tmp = recording::part_path(&path);
        if let Err(e) = std::fs::File::create_new(&tmp) {
            feedback.finished(Err(format!("creating {}: {e}", tmp.display())));
            return;
        }
        let audio = Self::audio_tracks(self.cfg.clip_layout().unwrap_or(TrackLayout::CLIP_DEFAULT));
        *shared.thumbnail.lock().unwrap_or_else(PoisonError::into_inner) = Some(self.thumbnail_path(&path));
        self.clip_cache = None;
        let in_flight = self.saves_in_flight.clone();
        in_flight.fetch_add(1, Ordering::SeqCst);
        std::thread::spawn(move || {
            // Counted down however this thread ends.
            super::background_thread();
            struct Done(Arc<AtomicUsize>);
            impl Drop for Done {
                fn drop(&mut self) {
                    self.0.fetch_sub(1, Ordering::SeqCst);
                }
            }
            let _done = Done(in_flight);
            // Audio runs ~150 ms behind video (capture margin + encoder), so
            // wait briefly before snapshotting so the clip's end has sound.
            std::thread::sleep(Duration::from_millis(500));
            let video = || shared.video.lock().unwrap_or_else(PoisonError::into_inner).clone();
            let span = write_clip_file(&shared.ring, seconds * HNS_PER_SECOND, video, &audio, &tmp, path, feedback);
            // Diagnostics: why frames in this clip were held.
            if let Some(span) = span {
                shared.log_held_frames("the saved clip", span);
            }
        });
    }

    pub fn is_recording(&mut self) -> bool {
        // The video thread ends a recording itself on a resolution change or
        // encoder restart, and the writer ends it on a write error or when
        // the drive is nearly full.
        if self.recording.is_some() && !self.shared().is_some_and(|s| s.recording()) {
            match self.stop_recording() {
                Some(Err(e)) => {
                    self.notice = Some(format!("Recording stopped: {e:#}"));
                    self.note("Recording stopped", format!("{e:#}"), true);
                }
                Some(Ok(Saved { path, stopped_early: Some(why) })) => {
                    let text = format!("{why}, so it was saved as {}.", file_name(&path));
                    self.notice = Some(format!("Recording stopped: {text}"));
                    self.note("Recording stopped", text, true);
                }
                // The capture side ended it, and said why.
                Some(Ok(saved)) => {
                    let why = self.shared().and_then(|s| s.tap_end_reason()).unwrap_or("Capture restarted");
                    let text = format!("{why}, so the recording ended. It was saved as {}.", file_name(&saved.path));
                    self.notice = Some(format!("Recording stopped: {text}"));
                    self.note("Recording stopped", text, true);
                }
                None => {}
            }
        }
        self.recording.is_some()
    }

    /// A recording is running, or ended on its own and hasn't been reaped.
    pub fn has_recording(&self) -> bool {
        self.recording.is_some()
    }

    /// Start or stop a full recording. Ok(true) means it started; Ok(false)
    /// means it stopped and the file was saved.
    pub fn toggle_recording(&mut self) -> Result<bool> {
        // `recording`, not `is_recording()`: a recording that already ended on
        // its own must be reaped here so its error reaches the caller, rather
        // than starting a new one.
        if self.has_recording() {
            return match self.stop_recording() {
                Some(Err(e)) => Err(e),
                _ => Ok(false),
            };
        }
        self.start_recording()?;
        Ok(true)
    }

    fn start_recording(&mut self) -> Result<()> {
        let Some(shared) = self.shared().cloned() else {
            bail!("capture isn't running");
        };
        let Some(video) = shared.video.lock().unwrap_or_else(PoisonError::into_inner).clone() else {
            bail!("capture hasn't started yet");
        };
        self.ensure_output()?;
        recording::check_space_to_start(&self.output)?;
        let path = self.new_path(" recording");
        let thumb = self.thumbnail_path(&path);
        let audio = Self::audio_tracks(self.cfg.recording_layout().unwrap_or(TrackLayout::RECORDING_DEFAULT));
        let (tx, rx) = sync_channel(video::TAP_QUEUE);
        let writer = recording::start_writer(path, video, audio, rx)?;
        *shared.thumbnail.lock().unwrap_or_else(PoisonError::into_inner) = Some(thumb);
        shared.set_tap(tx);
        self.recording = Some(Recording { started: Instant::now(), writer });
        self.clip_cache = None;
        log::info!("recording started");
        Ok(())
    }

    /// Returns the writer's result, or None if nothing was recording.
    fn stop_recording(&mut self) -> Option<Result<Saved>> {
        let r = self.recording.take()?;
        // Its first frame and exclusive end in tick time, for the held-frame
        // report. A recording the capture side ended has no tap left here.
        let span = self.shared().and_then(|shared| {
            let end = super::clock::now_hns();
            shared.finish_tap(end).map(|start| TickSpan { start, end })
        });
        // Finishing writes the moov table; this takes well under a second
        // even for long recordings, so joining here is fine.
        self.clip_cache = None;
        let saved = r.writer.join().unwrap_or_else(|_| Err(anyhow::anyhow!("the recording writer crashed")));
        if let (Ok(_), Some(span), Some(shared)) = (&saved, span, self.shared()) {
            shared.log_held_frames("the recording", span);
        }
        Some(saved)
    }

    pub fn paused(&self) -> bool {
        self.shared().is_some_and(|shared| shared.paused())
    }

    pub fn set_paused(&mut self, paused: bool) {
        let Some(shared) = self.shared() else { return };
        shared.set_paused(paused);
        log::info!("replay {}", if paused { "paused" } else { "resumed" });
    }

    /// Save new settings to disk and restart capture with them. While a
    /// recording or a clip save runs, the restart waits for it (`pending`):
    /// the rest applies now and `tick` restarts capture afterwards.
    pub fn apply_settings(&mut self, cfg: Config) -> Result<()> {
        cfg.validate()?;
        let output = PathBuf::from(paths::expand(&cfg.output.folder));
        std::fs::create_dir_all(&output).with_context(|| format!("creating clip folder {}", output.display()))?;
        // Nothing the capture threads use changed (hotkeys, the clips
        // folder, notices, updates), or capture is busy: save, keep
        // capturing. The tray registers new hotkeys after this returns. A
        // recording in progress finishes in the folder it started in.
        let restart = self.cfg.needs_capture_restart(&cfg);
        if self.engine.is_some() && (!restart || self.capture_in_use()) {
            paths::save_config(&self.dirs.config_file, &cfg)?;
            let now = if restart { cfg.with_capture_of(&self.cfg) } else { cfg.clone() };
            self.notice = replay_fit_notice(&cfg);
            if output != self.output {
                log::info!("clips folder is now {}", output.display());
                self.output = output;
                self.clip_cache = None;
            }
            self.cfg = now;
            if restart {
                log::info!("settings saved; the capture restart waits for the recording or clip save");
                self.pending = Some(cfg);
            } else {
                self.pending = None;
                log::info!("settings applied (no capture restart)");
            }
            return Ok(());
        }
        self.pending = None;
        self.stop_recording();
        if let Some(e) = self.engine.take() {
            e.stop();
        }
        match Engine::start(&cfg, &self.dirs, &self.write_stats) {
            Ok(engine) => self.engine = Some(engine),
            Err(e) => {
                // Keep capturing with the old settings rather than not at all
                // (if that fails too, the watchdog keeps trying).
                self.last_engine_try = Instant::now();
                self.engine = Some(Engine::start(&self.cfg, &self.dirs, &self.write_stats)?);
                return Err(e);
            }
        }
        // Saved only once the new settings are running, so a failure above
        // never leaves settings on disk that can't start.
        self.notice = match paths::save_config(&self.dirs.config_file, &cfg) {
            Ok(()) => replay_fit_notice(&cfg),
            Err(e) => {
                log::error!("saving settings: {e:#}");
                Some(format!("Settings are in use but couldn't be saved, so they'll reset next launch: {e:#}"))
            }
        };
        self.cfg = cfg;
        self.output = output;
        self.clip_cache = None;
        log::info!("settings applied");
        Ok(())
    }

    /// Why an update can't be installed right now, if it can't: a
    /// recording is running, or a clip is still being written.
    pub fn update_blocker(&mut self) -> Option<String> {
        if self.is_recording() {
            return Some("a recording is running. Stop it, then click Update again".into());
        }
        if self.saves_in_flight.load(Ordering::SeqCst) > 0 {
            return Some("a clip is still being saved. Click Update again in a moment".into());
        }
        None
    }

    /// Stops capture before the exe is replaced. Refuses while a recording
    /// runs or a clip is saving: an update never cuts either short.
    pub fn stop_capture_for_update(&mut self) -> Result<()> {
        if let Some(why) = self.update_blocker() {
            bail!("{why}");
        }
        // Reap a recording that already ended on its own.
        self.stop_recording();
        if let Some(e) = self.engine.take() {
            e.stop();
        }
        self.held = true;
        log::info!("update: capture stopped");
        Ok(())
    }

    /// Starts capture again after an update that didn't go ahead.
    pub fn resume_capture(&mut self) -> Result<()> {
        self.held = false;
        self.last_engine_try = Instant::now();
        if self.engine.is_none() {
            self.engine = Some(Engine::start(&self.cfg, &self.dirs, &self.write_stats)?);
            log::info!("update: capture restarted");
        }
        Ok(())
    }

    // Paths for shell actions. The tray runs the shell calls itself, after
    // releasing its state borrow: shell APIs can pump window messages.

    pub fn output_dir(&self) -> PathBuf {
        self.output.clone()
    }

    pub fn config_file(&self) -> PathBuf {
        self.dirs.config_file.clone()
    }

    pub fn log_file(&self) -> PathBuf {
        self.dirs.log_file.clone()
    }

    /// Forget the cached clip list (after a delete).
    pub fn refresh_clips(&mut self) {
        self.clip_cache = None;
    }

    /// Forget the cached audio device list, so the next model lists the
    /// devices again (the overlay is opening).
    pub fn refresh_audio_devices(&mut self) {
        self.audio_devices = None;
    }

    /// The active audio endpoints, listed at most every 5 s: the overlay
    /// asks for the model 4x a second.
    fn audio_devices(&mut self) -> AudioDevices {
        if let Some((at, list)) = &self.audio_devices
            && at.elapsed() < Duration::from_secs(5)
        {
            return list.clone();
        }
        // The UI thread's COM apartment, the same one the overlay sets up.
        super::overlay::ensure_com();
        let list = audio::list_devices().unwrap_or_else(|e| {
            log::warn!("audio: listing devices: {e:#}");
            AudioDevices::default()
        });
        self.audio_devices = Some((Instant::now(), list.clone()));
        list
    }

    /// Everything the overlay shows.
    pub fn model(&mut self) -> Model {
        let recording = self.is_recording();
        let (buffered, bytes, status, capture_label, capture_size) = match self.shared() {
            Some(shared) => {
                let (buffered, bytes, status) = {
                    let ring = shared.ring.lock().unwrap_or_else(PoisonError::into_inner);
                    (ring.span().max(0), ring.bytes(), ring.status())
                };
                let video = shared.video.lock().unwrap_or_else(PoisonError::into_inner);
                let size = video.as_ref().filter(|_| shared.health.capture_error().is_none()).map(|v| (v.width, v.height));
                let label = match (&*video, shared.health.capture_error()) {
                    (_, Some(_)) => "Capture restarting".into(),
                    (Some(v), None) if self.cfg.codec().ok() != Some(v.codec) => {
                        format!("{}x{} \u{b7} encoding {}", v.width, v.height, v.codec.label())
                    }
                    (Some(v), None) => format!("{}x{}", v.width, v.height),
                    (None, None) => "Starting capture".into(),
                };
                drop(video);
                (buffered, bytes, status, label, size)
            }
            None => (0, 0, Default::default(), "Capture stopped".into(), None),
        };
        let game = self.engine.as_ref().and_then(|e| e.game.lock().unwrap_or_else(PoisonError::into_inner).as_ref().map(|g| g.name.clone()));
        let (clips, clips_bytes) = self.clips();
        Model {
            replay_on: !self.paused(),
            buffered: Duration::from_nanos(buffered as u64 * 100),
            buffer_max: Duration::from_secs(self.cfg.replay.seconds as u64),
            buffer_bytes: bytes as u64,
            recording: self.recording.as_ref().filter(|_| recording).map(|r| r.started.elapsed()),
            capture_label,
            capture_size,
            game,
            clips,
            clips_bytes,
            autostart: super::tray::autostart_enabled(),
            settings: self.pending.clone().unwrap_or_else(|| self.cfg.clone()),
            settings_pending: self.pending.is_some(),
            system_ram_mb: system_ram_mb(),
            storage: StorageInfo {
                running: self.engine.is_some(),
                on_disk: status.on_disk,
                size_bytes: status.size_bytes,
                fallback: status.fallback,
                written_today: self.write_stats.today(),
                written_session: self.write_stats.session(),
            },
            notice: {
                let all: Vec<String> = self.notice.iter().cloned().chain(self.problems()).collect();
                (!all.is_empty()).then(|| all.join("\n"))
            },
            audio_devices: self.audio_devices(),
            update: self.update.clone(),
        }
    }

    /// The 20 newest clips (five rows of four in the overlay) and the size
    /// of every clip in the folder, cached for 2 s (the overlay asks 4x a
    /// second).
    fn clips(&mut self) -> (Vec<ClipEntry>, u64) {
        if let Some((at, list, total)) = &self.clip_cache {
            if at.elapsed() < Duration::from_secs(2) {
                return (list.clone(), *total);
            }
        }
        let mut files: Vec<(SystemTime, PathBuf, u64)> = std::fs::read_dir(&self.output)
            .map(|dir| {
                dir.filter_map(|e| e.ok())
                    .filter(|e| e.path().extension().is_some_and(|x| x.eq_ignore_ascii_case("mp4")))
                    .filter_map(|e| {
                        let meta = e.metadata().ok()?;
                        meta.is_file().then_some(())?;
                        Some((meta.modified().ok()?, e.path(), meta.len()))
                    })
                    .collect()
            })
            .unwrap_or_default();
        let total = files.iter().map(|f| f.2).sum();
        files.sort_by(|a, b| b.0.cmp(&a.0));
        files.truncate(20);
        self.durations.retain(|p, _| files.iter().any(|f| f.1 == *p));
        let list: Vec<ClipEntry> = files
            .into_iter()
            .map(|(modified, path, size)| {
                let title = path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
                let thumb = self.thumbnail_path(&path);
                let duration = match self.durations.get(&path) {
                    Some((at, d)) if *at == modified => *d,
                    _ => {
                        let d = mp4_duration(&path);
                        self.durations.insert(path.clone(), (modified, d));
                        d
                    }
                };
                ClipEntry {
                    duration,
                    is_recording: title.ends_with(" recording"),
                    thumbnail: thumb.exists().then_some(thumb),
                    when: friendly_time(modified),
                    title,
                    size_bytes: size,
                    path,
                }
            })
            .collect();
        self.clip_cache = Some((Instant::now(), list.clone(), total));
        (list, total)
    }
}

/// Physical RAM in MB (8 GB if Windows won't say).
/// A clip save's work, on its worker thread: writes the clip to `tmp`
/// (truncating it) and renames it to `path`, reporting through `feedback`.
/// Returns where the saved video lies in tick time, if it was saved.
fn write_clip_file(
    buffer: &Mutex<ReplayBuffer>,
    duration: i64,
    video: impl Fn() -> Option<VideoParams>,
    audio: &[(u8, AudioParams)],
    tmp: &Path,
    path: PathBuf,
    mut feedback: SaveFeedback<impl FnMut(SaveEvent)>,
) -> Option<TickSpan> {
    let result = (|| -> Result<(PathBuf, Option<TickSpan>)> {
        // Streamed: from the SSD each payload is read from the file
        // as the MP4 needs it, from RAM it is written straight from
        // the buffer. Capture keeps running. A read that races an
        // overwrite starts the file over (`File::create` truncates).
        // The MP4's creation time: when it is saved.
        let times = MovieTimes::at(SystemTime::now());
        // The snapshot is taken: tell the user now, not when the file is
        // written.
        let snapshotted = |fixed| feedback.started(path.clone(), fixed);
        let (out, span) = write_clip(buffer, duration, video, audio, times, snapshotted, || {
            let file = std::fs::File::create(tmp).with_context(|| format!("creating {}", tmp.display()))?;
            Ok(std::io::BufWriter::with_capacity(8 << 20, file))
        })?;
        drop(out); // flushed; closes the file before the rename
        std::fs::rename(tmp, &path)?;
        Ok((path, span))
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(tmp);
    }
    match result {
        Ok((p, span)) => {
            log::info!("saved {}", p.display());
            feedback.finished(Ok(p));
            span
        }
        Err(e) => {
            log::error!("save failed: {e:#}");
            feedback.finished(Err(format!("{e:#}")));
            None
        }
    }
}

pub fn system_ram_mb() -> u64 {
    let mut status = MEMORYSTATUSEX { dwLength: std::mem::size_of::<MEMORYSTATUSEX>() as u32, ..Default::default() };
    match unsafe { GlobalMemoryStatusEx(&mut status) } {
        Ok(()) => status.ullTotalPhys / (1024 * 1024),
        Err(_) => 8192,
    }
}

/// A warning when the RAM limit makes the replay shorter than asked for.
/// (The SSD buffer is always sized for the full length.)
fn replay_fit_notice(cfg: &Config) -> Option<String> {
    let fits = cfg.effective_replay_seconds(system_ram_mb());
    // Allow a little slack: VBR averages wander a few percent either way.
    (fits + 5 < cfg.replay.seconds).then(|| {
        format!(
            "At {} Mbps, a {} replay needs more RAM than glean will use ({}). It will hold about {}. Lower the bitrate or the length to fit.",
            cfg.video.bitrate_mbps,
            mins_secs(cfg.replay.seconds),
            if cfg.replay.max_ram_mb == 0 {
                "half of this PC's".to_string()
            } else {
                format!("the {} MB limit in glean.toml", cfg.replay.max_ram_mb)
            },
            mins_secs(fits)
        )
    })
}

fn mins_secs(s: u32) -> String {
    match (s / 60, s % 60) {
        (0, s) => format!("{s} s"),
        (m, 0) => format!("{m} min"),
        (m, s) => format!("{m} min {s} s"),
    }
}

impl Drop for App {
    fn drop(&mut self) {
        self.shutdown();
    }
}

trait EncodeWideVec {
    fn encode_wide_vec(&self) -> Vec<u16>;
}

impl EncodeWideVec for std::ffi::OsStr {
    fn encode_wide_vec(&self) -> Vec<u16> {
        use std::os::windows::ffi::OsStrExt;
        self.encode_wide().collect()
    }
}

pub fn play(path: &Path) {
    shell_open(&path.display().to_string(), None);
}

pub fn reveal(path: &Path) {
    shell_open("explorer.exe", Some(&format!("/select,\"{}\"", path.display())));
}

pub fn open_folder(path: &Path) {
    shell_open(&path.display().to_string(), None);
}

pub fn open_in_notepad(path: &Path) {
    shell_open("notepad.exe", Some(&format!("\"{}\"", path.display())));
}

/// Move a clip and its thumbnail to the Recycle Bin. Only a plain .mp4
/// file directly inside the clips folder qualifies.
pub fn delete_clip(output: &Path, path: &Path, thumbnail: &Path) -> Result<()> {
    let plain = path.components().all(|c| matches!(c, Component::Prefix(_) | Component::RootDir | Component::Normal(_)));
    let is_mp4 = path.extension().is_some_and(|x| x.eq_ignore_ascii_case("mp4"));
    // A relative path would make the Recycle Bin flag silently delete for good.
    if !output.is_absolute() || !plain || !is_mp4 || path.parent() != Some(output) {
        bail!("refusing to delete {}: not a clip in the clips folder", path.display());
    }
    if !std::fs::symlink_metadata(path).with_context(|| format!("reading {}", path.display()))?.is_file() {
        bail!("refusing to delete {}: not a file", path.display());
    }
    let mut from: Vec<u16> = path.as_os_str().encode_wide_vec();
    from.extend([0, 0]); // double-null-terminated list
    let mut op = SHFILEOPSTRUCTW {
        wFunc: FO_DELETE,
        pFrom: PCWSTR(from.as_ptr()),
        // No question for the Recycle Bin, but Windows asks before deleting
        // for good (a file too big for the bin, or the bin turned off).
        fFlags: (FOF_ALLOWUNDO | FOF_NOCONFIRMATION | FOF_WANTNUKEWARNING | FOF_SILENT | FOF_NOERRORUI).0 as u16,
        ..Default::default()
    };
    let rc = unsafe { SHFileOperationW(&mut op) };
    if rc != 0 || op.fAnyOperationsAborted.as_bool() {
        bail!("could not move {} to the Recycle Bin (error {rc})", path.display());
    }
    let _ = std::fs::remove_file(thumbnail);
    log::info!("deleted {}", path.display());
    Ok(())
}

fn shell_open(file: &str, args: Option<&str>) {
    let file = HSTRING::from(file);
    let params = args.map(HSTRING::from);
    unsafe {
        ShellExecuteW(
            None,
            w!("open"),
            &file,
            params.as_ref().map_or(PCWSTR::null(), |p| PCWSTR(p.as_ptr())),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        );
    }
}

/// Makes recordings a crash cut short playable, on a background thread, and
/// queues a note for each one recovered. The list is taken here, before any
/// recording can start.
fn recover_recordings(output: &Path, notes: Arc<Mutex<Vec<Note>>>) {
    let journals = recording::unfinished(output);
    if journals.is_empty() {
        return;
    }
    let _ = std::thread::Builder::new().name("recording-recovery".into()).spawn(move || {
        super::background_thread();
        for (path, kept) in recording::recover_all(journals) {
            let text = format!("{} ({}) was cut short last time; it plays up to where it stopped.", file_name(&path), recording::length(kept));
            notes.lock().unwrap_or_else(PoisonError::into_inner).push(Note::new("Recording recovered", text, false));
        }
    });
}

fn file_name(path: &Path) -> String {
    path.file_name().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default()
}

fn sanitize(name: &str) -> String {
    name.chars().map(|c| if c.is_alphanumeric() || c == '-' || c == '_' || c == ' ' { c } else { '_' }).collect()
}

/// "Today 21:03", "Yesterday 18:40" or "Dec 9 18:40", in local time.
fn friendly_time(t: SystemTime) -> String {
    // SystemTime -> FILETIME (100 ns since 1601) -> local SYSTEMTIME.
    let since_unix = t.duration_since(SystemTime::UNIX_EPOCH).unwrap_or_default();
    let ft_value = since_unix.as_nanos() as u64 / 100 + 116_444_736_000_000_000;
    let ft = FILETIME { dwLowDateTime: ft_value as u32, dwHighDateTime: (ft_value >> 32) as u32 };
    let mut utc = Default::default();
    let mut local = Default::default();
    unsafe {
        if FileTimeToSystemTime(&ft, &mut utc).is_err() || SystemTimeToTzSpecificLocalTime(None, &utc, &mut local).is_err()
        {
            return String::new();
        }
    }
    let now = unsafe { GetLocalTime() };
    let day = |y: u16, m: u16, d: u16| y as i64 * 400 + m as i64 * 32 + d as i64;
    let today = day(now.wYear, now.wMonth, now.wDay);
    let that = day(local.wYear, local.wMonth, local.wDay);
    let clock = format!("{:02}:{:02}", local.wHour, local.wMinute);
    if that == today {
        format!("Today {clock}")
    } else if today - that == 1 && now.wMonth == local.wMonth {
        format!("Yesterday {clock}")
    } else {
        const MONTHS: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
        let m = MONTHS.get(local.wMonth.saturating_sub(1) as usize).unwrap_or(&"");
        format!("{m} {} {clock}", local.wDay)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::disk_ring::DiskOptions;
    use crate::disk_ring::tests::{MemStore, audio_tracks, stats, stream, video_params};

    /// A fresh, empty folder for one test's files.
    fn folder(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("glean-save-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn filled(buffer: ReplayBuffer) -> Mutex<ReplayBuffer> {
        let buffer = Mutex::new(buffer);
        for p in stream(240, 30, 300) {
            buffer.lock().unwrap().push(p);
        }
        buffer
    }

    fn ram_buffer() -> Mutex<ReplayBuffer> {
        filled(ReplayBuffer::in_memory(HNS_PER_SECOND, usize::MAX))
    }

    /// One save to `path`, on this thread; its events in order.
    fn save(buffer: &Mutex<ReplayBuffer>, video: Option<VideoParams>, path: &Path) -> Vec<SaveEvent> {
        let mut events = Vec::new();
        let tmp = recording::part_path(path);
        let feedback = SaveFeedback::new(|e| events.push(e));
        write_clip_file(buffer, HNS_PER_SECOND, || video.clone(), &audio_tracks(), &tmp, path.to_path_buf(), feedback);
        events
    }

    #[test]
    fn each_save_chimes_once_and_only_if_saved() {
        let run = |fixed: Option<bool>, result: SaveResult| {
            let mut chimes = Vec::new();
            let mut feedback = SaveFeedback::new(|e| {
                chimes.push(match e {
                    SaveEvent::Started { chime, .. } => ("started", chime),
                    SaveEvent::Finished { chime, .. } => ("finished", chime),
                })
            });
            if let Some(fixed) = fixed {
                feedback.started(PathBuf::from("a.mp4"), fixed);
            }
            feedback.finished(result);
            chimes
        };
        let ok = || Ok(PathBuf::from("a.mp4"));
        let failed = || Err("disk full".to_string());
        assert_eq!(run(Some(true), ok()), [("started", true), ("finished", false)]);
        assert_eq!(run(Some(false), ok()), [("started", false), ("finished", true)]);
        assert_eq!(run(Some(true), failed()), [("started", true), ("finished", false)]);
        assert_eq!(run(Some(false), failed()), [("started", false), ("finished", false)]);
        // Refused before it started: the error alone, no chime.
        assert_eq!(run(None, failed()), [("finished", false)]);
    }

    /// From RAM the snapshot is fixed: the chime comes with "started",
    /// before the file is written, and not again.
    #[test]
    fn a_save_from_ram_chimes_when_it_starts() {
        let dir = folder("ram");
        let path = dir.join("Game 2026-12-14 20-00-00.mp4");
        let events = save(&ram_buffer(), Some(video_params()), &path);
        match &events[..] {
            [
                SaveEvent::Started { path: started, chime: true },
                SaveEvent::Finished { result: Ok(saved), chime: false },
            ] => assert!(started == &path && saved == &path),
            other => panic!("{other:?}"),
        }
        assert!(mp4_duration(&path).is_some());
        assert!(!recording::part_path(&path).exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// From the SSD a save can start over from newer history, so the chime
    /// waits for the file; the card still starts at the snapshot.
    #[test]
    fn a_save_from_the_ssd_chimes_when_it_is_written() {
        let dir = folder("ssd");
        let path = dir.join("Game 2026-12-14 20-00-00.mp4");
        let dur = 10 * HNS_PER_SECOND;
        let ring = DiskRing::new(MemStore::new(256 * 4096, 512), dur, DiskOptions { block: 4096, queue_blocks: 4096 }, stats())
            .unwrap();
        let buffer = filled(ReplayBuffer::on_disk(dur, usize::MAX, ring));
        let events = save(&buffer, Some(video_params()), &path);
        match &events[..] {
            [
                SaveEvent::Started { path: started, chime: false },
                SaveEvent::Finished { result: Ok(saved), chime: true },
            ] => assert!(started == &path && saved == &path),
            other => panic!("{other:?}"),
        }
        assert!(mp4_duration(&path).is_some());
        buffer.lock().unwrap().shutdown();
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A save that fails after it started ends with the error, no chime,
    /// and leaves no file behind.
    #[test]
    fn a_save_that_fails_after_it_started_reports_the_error() {
        let dir = folder("failed");
        // The file can't be made: its folder doesn't exist.
        let path = dir.join("missing").join("Game 2026-12-14 20-00-00.mp4");
        let events = save(&ram_buffer(), Some(video_params()), &path);
        match &events[..] {
            [SaveEvent::Started { chime: true, .. }, SaveEvent::Finished { result: Err(e), chime: false }] => {
                assert!(e.contains("creating"), "{e}")
            }
            other => panic!("{other:?}"),
        }
        assert!(!path.exists() && !recording::part_path(&path).exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Nothing to save: no "started", only the error, as before.
    #[test]
    fn a_save_with_nothing_recorded_reports_only_the_error() {
        let dir = folder("nothing");
        let path = dir.join("Game 2026-12-14 20-00-00.mp4");
        let events = save(&ram_buffer(), None, &path);
        match &events[..] {
            [SaveEvent::Finished { result: Err(e), chime: false }] => assert!(e.contains("nothing recorded yet"), "{e}"),
            other => panic!("{other:?}"),
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A second save while the first is still being written: both go
    /// ahead, and each reports its own start and result, in order.
    #[test]
    fn overlapping_saves_each_report_their_own_events() {
        let dir = folder("overlap");
        let buffer = Arc::new(ram_buffer());
        let both_started = Arc::new(std::sync::Barrier::new(2));
        let (tx, rx) = std::sync::mpsc::channel();
        let threads: Vec<_> = (0..2)
            .map(|i| {
                let (buffer, both_started, tx) = (buffer.clone(), both_started.clone(), tx.clone());
                let path = dir.join(format!("Game 2026-12-14 20-00-0{i}.mp4"));
                std::thread::spawn(move || {
                    let tmp = recording::part_path(&path);
                    let feedback = SaveFeedback::new(move |e| {
                        let started = matches!(e, SaveEvent::Started { .. });
                        tx.send((i, e)).unwrap();
                        // Neither save writes its file until both have
                        // started: they overlap.
                        if started {
                            both_started.wait();
                        }
                    });
                    write_clip_file(&buffer, HNS_PER_SECOND, || Some(video_params()), &audio_tracks(), &tmp, path, feedback);
                })
            })
            .collect();
        drop(tx);
        for t in threads {
            t.join().unwrap();
        }
        let events: Vec<(usize, SaveEvent)> = rx.iter().collect();
        assert_eq!(events.len(), 4, "{events:?}");
        assert!(events[..2].iter().all(|(_, e)| matches!(e, SaveEvent::Started { .. })), "{events:?}");
        for i in 0..2 {
            let mine: Vec<_> = events.iter().filter(|(j, _)| *j == i).map(|(_, e)| e).collect();
            match &mine[..] {
                [
                    SaveEvent::Started { path: started, chime: true },
                    SaveEvent::Finished { result: Ok(saved), chime: false },
                ] => assert!(started == saved && mp4_duration(saved).is_some()),
                other => panic!("save {i}: {other:?}"),
            }
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
