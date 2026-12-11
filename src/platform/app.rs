//! The app's state and actions, owned by the UI thread: the running capture
//! engine, the recording in progress, and everything the tray menu and the
//! overlay can do.

use std::collections::HashMap;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::channel;
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime};

use anyhow::{Context, Result, bail};
use windows::Win32::Foundation::FILETIME;
use windows::Win32::System::SystemInformation::{GetLocalTime, GlobalMemoryStatusEx, MEMORYSTATUSEX};
use windows::Win32::System::Time::{FileTimeToSystemTime, SystemTimeToTzSpecificLocalTime};
use windows::Win32::UI::Shell::{
    FO_DELETE, FOF_ALLOWUNDO, FOF_NOCONFIRMATION, FOF_NOERRORUI, FOF_SILENT, SHFILEOPSTRUCTW, SHFileOperationW,
    ShellExecuteW,
};
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
use windows::core::{HSTRING, PCWSTR, w};

use super::audio::{AudioDevices, AudioNotices};
use super::disk;
use super::game::Game;
use super::overlay::{ClipEntry, Model, StorageInfo};
use super::paths::{self, Dirs};
use super::video::Shared;
use super::{audio, video};
use crate::config::{Config, ReplayStorage, TrackLayout};
use crate::disk_ring::{BLOCK, DiskEntry, DiskRing, QUEUE_BLOCKS, WriteStats, file_bytes};
use crate::media::{AudioParams, HNS_PER_SECOND};
use crate::mux::{Mp4Recorder, mp4_duration};
use crate::replay::{ReplayBuffer, write_clip};
use crate::update::UpdateState;

/// The write totals are logged this often.
const SUMMARY_EVERY: Duration = Duration::from_secs(60 * 60);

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
        let shared = Arc::new(Shared::new(buffer));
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
        Ok(Self { shared, game, audio_notices, threads, disk })
    }

    fn stop(self) {
        self.shared.stop.store(true, Ordering::Relaxed);
        self.shared.tap.lock().unwrap().take();
        for t in self.threads {
            let _ = t.join();
        }
        // Close the buffer file, so the next engine can create it again.
        let _creating = disk::creation_lock();
        self.shared.ring.lock().unwrap().shutdown();
    }

    /// If the SSD was chosen but the buffer is in RAM, and a minute has
    /// passed since the last try, create the file again on a worker thread
    /// and hand it to the buffer, which switches over once it is full.
    fn retry_disk(&self, stats: &Arc<WriteStats>) {
        let Some(target) = self.disk.clone() else { return };
        if !self.shared.ring.lock().unwrap().begin_disk_retry(Instant::now()) {
            return;
        }
        let (shared, stats) = (self.shared.clone(), stats.clone());
        let spawned = std::thread::Builder::new().name("replay-disk-retry".into()).spawn(move || {
            super::background_thread();
            // Held until the ring is installed or closed, so a capture
            // restart can't create the file meanwhile.
            let _creating = disk::creation_lock();
            let result = target.open(&stats);
            let mut buffer = shared.ring.lock().unwrap();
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
            self.shared.ring.lock().unwrap().disk_retry_failed(&format!("starting a thread: {e}"), Instant::now());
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
    /// Ends with the saved path, or why the recording failed.
    writer: JoinHandle<Result<PathBuf>>,
}

pub struct App {
    pub cfg: Config,
    dirs: Dirs,
    output: PathBuf,
    engine: Option<Engine>,
    recording: Option<Recording>,
    clip_cache: Option<(Instant, Vec<ClipEntry>)>,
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
    /// for them, since it exits the process.
    saves_in_flight: Arc<AtomicUsize>,
    /// Update checks and the offered update, for the overlay and tray.
    pub update: UpdateState,
    /// Bytes written to the SSD buffer, this session and today.
    write_stats: Arc<WriteStats>,
    last_summary: Instant,
    /// The buffer's notice at the last `tick`, to notify only new ones.
    last_buffer_notice: Option<String>,
}

/// Result of a background save, delivered back to the UI thread.
pub type SaveResult = Result<PathBuf, String>;

impl App {
    pub fn start(cfg: Config, dirs: Dirs) -> Result<Self> {
        let output = PathBuf::from(paths::expand(&cfg.output.folder));
        std::fs::create_dir_all(&output).with_context(|| format!("creating clip folder {}", output.display()))?;
        let write_stats = Arc::new(WriteStats::new(disk::day_key));
        let engine = Engine::start(&cfg, &dirs, &write_stats)?;
        let notice = replay_fit_notice(&cfg);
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
            update: UpdateState::default(),
            write_stats,
            last_summary: Instant::now(),
            last_buffer_notice: None,
        })
    }

    /// Housekeeping, about once a minute: try the SSD again after a
    /// fallback, and log the write totals every hour. Returns the buffer's
    /// notice when one appears (the buffer just left the SSD), for a tray
    /// notification; later changes to its wording stay in the overlay.
    pub fn tick(&mut self) -> Option<String> {
        if let Some(engine) = &self.engine {
            engine.retry_disk(&self.write_stats);
        }
        if self.last_summary.elapsed() >= SUMMARY_EVERY {
            self.last_summary = Instant::now();
            let mode = match self.shared().map(|s| s.ring.lock().unwrap().status()) {
                Some(st) if st.on_disk => format!("on the SSD ({} MB file)", st.size_bytes / 1_000_000),
                Some(st) => format!("in RAM ({} MB used)", st.ram_bytes / 1_000_000),
                None => "stopped".into(),
            };
            log::info!(
                "replay buffer: {} MB written to the SSD today, {} MB this session; the buffer is {mode}",
                self.write_stats.today() / 1_000_000,
                self.write_stats.session() / 1_000_000,
            );
        }
        let notice = self.shared().and_then(|s| s.ring.lock().unwrap().notice().map(str::to_string));
        let fresh = if self.last_buffer_notice.is_none() { notice.clone() } else { None };
        self.last_buffer_notice = notice;
        fresh
    }

    pub fn shutdown(&mut self) {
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
        let game = self.engine.as_ref().and_then(|e| e.game.lock().unwrap().clone());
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

    fn new_path(&self, suffix: &str) -> PathBuf {
        let name = sanitize(&self.game_name());
        self.output.join(format!("{name} {}{suffix}.mp4", paths::timestamp()))
    }

    pub fn thumbnail_path(&self, clip: &Path) -> PathBuf {
        let stem = clip.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
        self.dirs.thumbs.join(format!("{stem}.jpg"))
    }

    /// Save the replay buffer. Snapshotting and writing happen on a worker
    /// thread; `done` runs there when finished.
    pub fn save_clip(&mut self, done: impl FnOnce(SaveResult) + Send + 'static) {
        let Some(shared) = self.shared().cloned() else {
            done(Err("capture isn't running".into()));
            return;
        };
        let seconds = self.cfg.replay.seconds as i64;
        let path = self.new_path("");
        let audio = Self::audio_tracks(self.cfg.clip_layout().unwrap_or(TrackLayout::CLIP_DEFAULT));
        *shared.thumbnail.lock().unwrap() = Some(self.thumbnail_path(&path));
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
            let tmp = path.with_extension("mp4.part");
            let result = (|| -> Result<PathBuf> {
                // Streamed: from the SSD each payload is read from the file
                // as the MP4 needs it, from RAM it is written straight from
                // the buffer. Capture keeps running. A read that races an
                // overwrite starts the file over (`File::create` truncates).
                let video = || shared.video.lock().unwrap().clone();
                let out = write_clip(&shared.ring, seconds * HNS_PER_SECOND, video, &audio, || {
                    let file = std::fs::File::create(&tmp).with_context(|| format!("creating {}", tmp.display()))?;
                    Ok(std::io::BufWriter::with_capacity(8 << 20, file))
                })?;
                drop(out); // flushed; closes the file before the rename
                std::fs::rename(&tmp, &path)?;
                Ok(path)
            })();
            if result.is_err() {
                let _ = std::fs::remove_file(&tmp);
            }
            match result {
                Ok(p) => {
                    log::info!("saved {}", p.display());
                    done(Ok(p));
                }
                Err(e) => {
                    log::error!("save failed: {e:#}");
                    done(Err(format!("{e:#}")));
                }
            }
        });
    }

    pub fn is_recording(&mut self) -> bool {
        // The video thread ends a recording itself on a resolution change or
        // encoder restart, and the writer ends it on a write error.
        if self.recording.is_some() && !self.shared().is_some_and(|s| s.recording()) {
            if let Some(Err(e)) = self.stop_recording() {
                self.notice = Some(format!("Recording stopped: {e:#}"));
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
        let Some(video) = shared.video.lock().unwrap().clone() else {
            bail!("capture hasn't started yet");
        };
        let path = self.new_path(" recording");
        let thumb = self.thumbnail_path(&path);
        let tmp = path.with_extension("mp4.part");
        let file = std::fs::File::create(&tmp).with_context(|| format!("creating {}", tmp.display()))?;
        let audio = Self::audio_tracks(self.cfg.recording_layout().unwrap_or(TrackLayout::RECORDING_DEFAULT));
        let mut recorder = Mp4Recorder::new(std::io::BufWriter::with_capacity(8 << 20, file), video, audio)?;
        let (tx, rx) = channel();
        let writer = std::thread::Builder::new().name("recording".into()).spawn(move || {
            super::below_normal_thread();
            // On a write error this returns early and drops `rx`, so the next
            // send fails and the video thread ends the recording.
            let result = (|| -> Result<PathBuf> {
                for packet in &rx {
                    recorder.push(&packet)?;
                }
                recorder.finish()?;
                std::fs::rename(&tmp, &path)?;
                Ok(path)
            })();
            match &result {
                Ok(p) => log::info!("recording saved {}", p.display()),
                Err(e) => log::error!("recording failed: {e:#} (partial file kept at {})", tmp.display()),
            }
            result
        })?;
        *shared.thumbnail.lock().unwrap() = Some(thumb);
        // Tap first, then the keyframe request, so the forced keyframe can't
        // be encoded before the recording receives packets.
        *shared.tap.lock().unwrap() = Some(tx);
        shared.force_keyframe.store(true, Ordering::Release);
        self.recording = Some(Recording { started: Instant::now(), writer });
        self.clip_cache = None;
        log::info!("recording started");
        Ok(())
    }

    /// Returns the writer's result, or None if nothing was recording.
    fn stop_recording(&mut self) -> Option<Result<PathBuf>> {
        if let Some(e) = &self.engine {
            // Dropping the sender ends the writer's loop; it finishes the file.
            e.shared.tap.lock().unwrap().take();
        }
        let r = self.recording.take()?;
        // Finishing writes the moov table; this takes well under a second
        // even for long recordings, so joining here is fine.
        self.clip_cache = None;
        Some(r.writer.join().unwrap_or_else(|_| Err(anyhow::anyhow!("the recording writer crashed"))))
    }

    pub fn paused(&self) -> bool {
        self.shared().is_some_and(|s| s.paused.load(Ordering::Relaxed))
    }

    pub fn set_paused(&mut self, paused: bool) {
        let Some(shared) = self.shared() else { return };
        shared.paused.store(paused, Ordering::Relaxed);
        if paused {
            shared.ring.lock().unwrap().clear();
        }
        log::info!("replay {}", if paused { "paused" } else { "resumed" });
    }

    /// Save new settings to disk and restart capture with them.
    pub fn apply_settings(&mut self, cfg: Config) -> Result<()> {
        cfg.validate()?;
        // Only the update settings changed: save them, keep capturing.
        if self.engine.is_some() && !self.cfg.needs_capture_restart(&cfg) {
            paths::save_config(&self.dirs.config_file, &cfg)?;
            self.notice = replay_fit_notice(&cfg);
            self.cfg = cfg;
            log::info!("settings applied (no capture restart)");
            return Ok(());
        }
        let output = PathBuf::from(paths::expand(&cfg.output.folder));
        std::fs::create_dir_all(&output).with_context(|| format!("creating clip folder {}", output.display()))?;
        self.stop_recording();
        if let Some(e) = self.engine.take() {
            e.stop();
        }
        match Engine::start(&cfg, &self.dirs, &self.write_stats) {
            Ok(engine) => self.engine = Some(engine),
            Err(e) => {
                // Keep capturing with the old settings rather than not at all.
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
        log::info!("update: capture stopped");
        Ok(())
    }

    /// Starts capture again after an update that didn't go ahead.
    pub fn resume_capture(&mut self) -> Result<()> {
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
        let (buffered, bytes, status, buffer_notice, capture_label) = match self.shared() {
            Some(shared) => {
                let (buffered, bytes, status, notice) = {
                    let ring = shared.ring.lock().unwrap();
                    (ring.span().max(0), ring.bytes(), ring.status(), ring.notice().map(str::to_string))
                };
                let label = match &*shared.video.lock().unwrap() {
                    Some(v) => format!("{} x {} at {} fps \u{b7} {}", v.width, v.height, v.fps, v.codec.label()),
                    None => "Starting capture".into(),
                };
                (buffered, bytes, status, notice, label)
            }
            None => (0, 0, Default::default(), None, "Capture stopped".into()),
        };
        let game = self.engine.as_ref().and_then(|e| e.game.lock().unwrap().as_ref().map(|g| g.name.clone()));
        Model {
            replay_on: !self.paused(),
            buffered: Duration::from_nanos(buffered as u64 * 100),
            buffer_max: Duration::from_secs(self.cfg.replay.seconds as u64),
            buffer_bytes: bytes as u64,
            recording: self.recording.as_ref().filter(|_| recording).map(|r| r.started.elapsed()),
            capture_label,
            game,
            clips: self.clips(),
            settings: self.cfg.clone(),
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
                let audio = self.engine.as_ref().map(|e| e.audio_notices.lines()).unwrap_or_default();
                let all: Vec<&str> = [&self.hotkey_notice, &self.notice, &buffer_notice]
                    .into_iter()
                    .flatten()
                    .chain(&audio)
                    .map(String::as_str)
                    .collect();
                (!all.is_empty()).then(|| all.join("\n"))
            },
            audio_devices: self.audio_devices(),
            update: self.update.clone(),
        }
    }

    /// The 20 newest clips (five rows of four in the overlay), cached for 2 s (the overlay asks 4x a second).
    fn clips(&mut self) -> Vec<ClipEntry> {
        if let Some((at, list)) = &self.clip_cache {
            if at.elapsed() < Duration::from_secs(2) {
                return list.clone();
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
        self.clip_cache = Some((Instant::now(), list.clone()));
        list
    }
}

/// Physical RAM in MB (8 GB if Windows won't say).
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
            "At {} Mbps, a {} replay needs more RAM than rewind will use ({}). It will hold about {}. Lower the bitrate or the length to fit.",
            cfg.video.bitrate_mbps,
            mins_secs(cfg.replay.seconds),
            if cfg.replay.max_ram_mb == 0 {
                "half of this PC's".to_string()
            } else {
                format!("the {} MB limit in rewind.toml", cfg.replay.max_ram_mb)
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
        fFlags: (FOF_ALLOWUNDO | FOF_NOCONFIRMATION | FOF_SILENT | FOF_NOERRORUI).0 as u16,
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
