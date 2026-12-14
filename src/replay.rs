//! The replay buffer the capture threads push into: the RAM ring or the
//! SSD ring, and the rules for moving between them.
//!
//! The SSD can never stop the buffer. If the disk ring fails (a write or
//! read error, a full disk, or the writer falling behind), the next packet
//! goes into a fresh RAM ring at the RAM limit instead, the reason becomes a
//! notice, and the stream carries on. About once a minute the app tries the
//! SSD again (`begin_disk_retry`); a new disk ring then fills alongside the
//! RAM ring until it holds the full replay length, and only then replaces
//! it, so going back to the SSD loses no history.

use std::io::Write;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};

use crate::disk_ring::{DiskClip, DiskRing, ReadError};
use crate::media::{AudioParams, Packet, StreamId, TickSpan, VideoParams};
use crate::mux::{Clip, MovieTimes, write_mp4};
use crate::ring::ReplayRing;

/// How often to try the SSD again after it failed or was refused.
pub const RETRY_EVERY: Duration = Duration::from_secs(60);

pub struct ReplayBuffer {
    mode: Mode,
    intake: Intake,
    /// What every ring keeps, HNS.
    max_duration: i64,
    /// The RAM ring's byte cap.
    ram_limit: usize,
    /// The SSD was chosen (`replay.storage = "disk"`).
    disk_wanted: bool,
    /// Why the buffer is in RAM although the SSD was chosen.
    notice: Option<String>,
    /// When the SSD last failed, was refused, or was tried again.
    last_disk_try: Option<Instant>,
    /// A new disk ring is being created off the capture threads.
    retrying: bool,
}

enum Intake {
    Open,
    Paused,
    Resuming,
    From(i64),
}

enum Mode {
    Memory(ReplayRing),
    Disk(DiskRing),
    /// Back from a fallback: still serving from RAM while a new disk ring
    /// fills up behind it.
    Warming { ram: ReplayRing, disk: DiskRing },
}

/// What the overlay shows about the buffer.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct BufferStatus {
    /// The buffer is in its SSD file.
    pub on_disk: bool,
    /// The file's size, or the RAM ring's limit.
    pub size_bytes: u64,
    /// The SSD was chosen but the buffer is in RAM.
    pub fallback: bool,
    /// RAM the buffer uses right now.
    pub ram_bytes: u64,
}

/// A clip's packets: already in hand (RAM), or located in the file.
pub enum ClipSource {
    Ready(Vec<Packet>),
    Disk(DiskClip),
}

impl ReplayBuffer {
    pub fn in_memory(max_duration: i64, ram_limit: usize) -> Self {
        Self::with(Mode::Memory(ReplayRing::new(max_duration, ram_limit)), max_duration, ram_limit, false)
    }

    pub fn on_disk(max_duration: i64, ram_limit: usize, disk: DiskRing) -> Self {
        Self::with(Mode::Disk(disk), max_duration, ram_limit, true)
    }

    /// The SSD was chosen but couldn't be used (`reason`): start in RAM and
    /// try again later.
    pub fn disk_unavailable(max_duration: i64, ram_limit: usize, reason: &str, now: Instant) -> Self {
        let mut b = Self::with(Mode::Memory(ReplayRing::new(max_duration, ram_limit)), max_duration, ram_limit, true);
        b.notice = Some(unavailable_notice(reason));
        b.last_disk_try = Some(now);
        b
    }

    fn with(mode: Mode, max_duration: i64, ram_limit: usize, disk_wanted: bool) -> Self {
        Self { mode, intake: Intake::Open, max_duration, ram_limit, disk_wanted, notice: None, last_disk_try: None, retrying: false }
    }

    pub fn paused(&self) -> bool {
        matches!(self.intake, Intake::Paused)
    }

    pub fn pause(&mut self) {
        self.intake = Intake::Paused;
        self.clear();
    }

    pub fn resume(&mut self) {
        if self.paused() {
            self.intake = Intake::Resuming;
        }
    }

    pub fn begin_frame(&mut self, tick: i64) -> bool {
        if !matches!(self.intake, Intake::Resuming) {
            return false;
        }
        self.intake = Intake::From(tick);
        true
    }

    pub fn push(&mut self, packet: Packet) {
        match self.intake {
            Intake::Paused | Intake::Resuming => return,
            Intake::From(start) if packet.pts < start => return,
            _ => {}
        }
        match &mut self.mode {
            Mode::Memory(ring) => ring.push(packet),
            Mode::Disk(disk) => {
                if let Err(e) = disk.push(&packet) {
                    let mut ring = ReplayRing::new(self.max_duration, self.ram_limit);
                    ring.push(packet);
                    // Dropping the disk ring stops its writer without waiting.
                    self.mode = Mode::Memory(ring);
                    self.last_disk_try = Some(Instant::now());
                    log::error!(
                        "replay buffer: {e}; moved to RAM (limit {} MB). Earlier history was cleared",
                        self.ram_limit / 1_000_000
                    );
                    // Two lines: the overlay shows each on one line.
                    self.notice = Some(format!(
                        "The replay buffer moved to RAM because {e}.\nHistory before that was cleared. glean tries the SSD again every minute."
                    ));
                }
            }
            Mode::Warming { ram, disk } => {
                let result = disk.push(&packet);
                ram.push(packet);
                let warm = disk.span() >= self.max_duration;
                match result {
                    Err(e) => {
                        log::warn!("replay buffer: the SSD failed again ({e}); staying in RAM");
                        self.notice = Some(unavailable_notice(&e.to_string()));
                        self.last_disk_try = Some(Instant::now());
                        self.settle(false);
                    }
                    Ok(()) if warm => {
                        log::info!("replay buffer: back on the SSD");
                        self.notice = None;
                        self.settle(true);
                    }
                    Ok(()) => {}
                }
            }
        }
    }

    /// End warming up: keep the disk ring, or the RAM ring.
    fn settle(&mut self, keep_disk: bool) {
        let placeholder = Mode::Memory(ReplayRing::new(0, 0));
        if let Mode::Warming { ram, disk } = std::mem::replace(&mut self.mode, placeholder) {
            self.mode = if keep_disk { Mode::Disk(disk) } else { Mode::Memory(ram) };
        }
    }

    pub fn clear(&mut self) {
        match &mut self.mode {
            Mode::Memory(ring) => ring.clear(),
            Mode::Disk(disk) => disk.clear(),
            Mode::Warming { ram, disk } => {
                ram.clear();
                disk.clear();
            }
        }
    }

    /// Buffered span, HNS.
    pub fn span(&self) -> i64 {
        match &self.mode {
            Mode::Memory(ring) | Mode::Warming { ram: ring, .. } => ring.span(),
            Mode::Disk(disk) => disk.span(),
        }
    }

    /// Payload bytes buffered (in RAM or on the SSD).
    pub fn bytes(&self) -> usize {
        match &self.mode {
            Mode::Memory(ring) | Mode::Warming { ram: ring, .. } => ring.bytes(),
            Mode::Disk(disk) => disk.bytes(),
        }
    }

    /// The packets for a clip of the last `duration` HNS, chosen exactly as
    /// `ReplayRing::snapshot` chooses them. Cheap: payloads are fetched
    /// later, outside the buffer's lock (see `write_clip`).
    pub fn clip(&self, duration: i64) -> ClipSource {
        match &self.mode {
            Mode::Memory(ring) | Mode::Warming { ram: ring, .. } => ClipSource::Ready(ring.snapshot(duration)),
            Mode::Disk(disk) => ClipSource::Disk(disk.clip(duration)),
        }
    }

    pub fn status(&self) -> BufferStatus {
        match &self.mode {
            Mode::Memory(ring) => BufferStatus {
                on_disk: false,
                size_bytes: self.ram_limit as u64,
                fallback: self.disk_wanted,
                ram_bytes: ring.bytes() as u64,
            },
            Mode::Disk(disk) => {
                BufferStatus { on_disk: true, size_bytes: disk.capacity(), fallback: false, ram_bytes: disk.ram_bytes() }
            }
            Mode::Warming { ram, disk } => BufferStatus {
                on_disk: false,
                size_bytes: self.ram_limit as u64,
                fallback: true,
                ram_bytes: ram.bytes() as u64 + disk.ram_bytes(),
            },
        }
    }

    /// Why the buffer isn't on the SSD as chosen, for the user.
    pub fn notice(&self) -> Option<&str> {
        self.notice.as_deref()
    }

    /// Whether to try the SSD again now: it was chosen, the buffer is in
    /// RAM, and the last try was at least `RETRY_EVERY` ago. A true result
    /// counts as the try; report back with `disk_retry_ready` or
    /// `disk_retry_failed`.
    pub fn begin_disk_retry(&mut self, now: Instant) -> bool {
        let due = self.last_disk_try.is_none_or(|t| now.duration_since(t) >= RETRY_EVERY);
        if !(self.disk_wanted && matches!(self.mode, Mode::Memory(_)) && !self.retrying && due) {
            return false;
        }
        self.retrying = true;
        self.last_disk_try = Some(now);
        true
    }

    /// The retry created a disk ring: fill it alongside the RAM ring.
    pub fn disk_retry_ready(&mut self, disk: DiskRing) {
        self.retrying = false;
        let placeholder = Mode::Memory(ReplayRing::new(0, 0));
        match std::mem::replace(&mut self.mode, placeholder) {
            Mode::Memory(ram) => {
                log::info!(
                    "replay buffer: the SSD works again; filling it for {} s before leaving RAM",
                    self.max_duration / crate::media::HNS_PER_SECOND
                );
                self.mode = Mode::Warming { ram, disk };
            }
            other => {
                self.mode = other;
                disk.shutdown();
            }
        }
    }

    pub fn disk_retry_failed(&mut self, reason: &str, now: Instant) {
        self.retrying = false;
        self.last_disk_try = Some(now);
        let notice = unavailable_notice(reason);
        // Logged once per distinct reason, not every minute.
        if self.notice.as_deref() != Some(notice.as_str()) {
            log::warn!("replay buffer: the SSD still can't be used: {reason}");
            self.notice = Some(notice);
        }
    }

    /// Stop any disk writer and wait briefly for it to close the file.
    /// The buffer is empty afterwards.
    pub fn shutdown(&mut self) {
        let placeholder = Mode::Memory(ReplayRing::new(self.max_duration, self.ram_limit));
        match std::mem::replace(&mut self.mode, placeholder) {
            Mode::Disk(disk) | Mode::Warming { disk, .. } => disk.shutdown(),
            Mode::Memory(_) => {}
        }
    }
}

fn unavailable_notice(reason: &str) -> String {
    format!("The replay buffer is in RAM, not on the SSD: {reason}.\nglean tries the SSD again every minute.")
}

impl ClipSource {
    /// Every packet with its payload. From the SSD this holds the whole
    /// clip in RAM; saving uses `write_mp4`, which doesn't.
    pub fn read(self) -> Result<Vec<Packet>, ReadError> {
        match self {
            ClipSource::Ready(packets) => Ok(packets),
            ClipSource::Disk(clip) => clip.read(),
        }
    }

    /// Where the clip's video lies in tick time: its earliest frame's pts,
    /// which is the MP4's time 0, and the end of its last frame. The saved
    /// file can stop showing video a little before that end: it ends with
    /// the audio, which runs about 150-250 ms behind (at most 1 s is cut;
    /// see `mux::movie`). The start is not affected.
    pub fn video_span(&self) -> Option<TickSpan> {
        fn span(frames: impl Iterator<Item = (i64, i64)>) -> Option<TickSpan> {
            frames.fold(None, |acc, (pts, duration)| {
                let TickSpan { start, end } = acc.unwrap_or(TickSpan { start: pts, end: pts + duration });
                Some(TickSpan { start: start.min(pts), end: end.max(pts + duration) })
            })
        }
        match self {
            ClipSource::Ready(packets) => {
                span(packets.iter().filter(|p| p.stream == StreamId::Video).map(|p| (p.pts, p.duration)))
            }
            ClipSource::Disk(clip) => {
                span(clip.entries().iter().filter(|e| e.stream == StreamId::Video).map(|e| (e.pts, e.duration)))
            }
        }
    }

    /// Whether a save from this snapshot always writes exactly these
    /// packets. From RAM it does: the snapshot holds the packets
    /// themselves, whose payloads never change. From the SSD it may not:
    /// a read that races an overwrite makes `write_clip` take a fresh
    /// snapshot, which holds newer history.
    pub fn is_fixed(&self) -> bool {
        matches!(self, ClipSource::Ready(_))
    }

    /// Writes the clip as an MP4: from RAM straight out of the packets'
    /// shared buffers, from the SSD through a few blocks of cache.
    pub fn write_mp4<W: Write>(
        &self,
        out: &mut W,
        video: &VideoParams,
        audio: &[(u8, AudioParams)],
        times: MovieTimes,
    ) -> Result<()> {
        match self {
            ClipSource::Ready(packets) => write_mp4(out, &Clip { video, audio, packets, times }),
            ClipSource::Disk(clip) => clip.write_mp4(out, video, audio, times),
        }
    }
}

/// Saves a clip of the last `duration` HNS from whichever ring holds the
/// buffer, as an MP4 written to what `create` returns. The buffer is locked
/// only to locate the packets (`video` is read under the same lock, so the
/// codec configuration matches them); payloads are read and written after,
/// so capture never waits on the save.
///
/// A read that races an overwrite of the clip's oldest packets is noticed
/// as soon as the block is read. The save then starts again from a fresh
/// snapshot, with a new writer from `create` (which must start the file
/// over, e.g. by truncating it), up to three times in all.
///
/// `times` go into the MP4's `mvhd`, `tkhd` and `mdhd`: when it was saved.
///
/// `snapshotted` runs once, after the first snapshot is taken (with the
/// buffer unlocked) and before anything is written; not at all if there is
/// nothing to save. Its argument is `ClipSource::is_fixed` for that
/// snapshot: true means nothing captured from then on can be in the file.
///
/// Returns the writer and where the saved video lies in tick time (see
/// `ClipSource::video_span`).
pub fn write_clip<W: Write>(
    buffer: &Mutex<ReplayBuffer>,
    duration: i64,
    video: impl Fn() -> Option<VideoParams>,
    audio: &[(u8, AudioParams)],
    times: MovieTimes,
    snapshotted: impl FnOnce(bool),
    mut create: impl FnMut() -> Result<W>,
) -> Result<(W, Option<TickSpan>)> {
    let mut snapshotted = Some(snapshotted);
    for _ in 0..3 {
        let (source, params) = {
            let buffer = buffer.lock().unwrap();
            (buffer.clip(duration), video())
        };
        let params = params.context("nothing recorded yet")?;
        if let Some(snapshotted) = snapshotted.take() {
            snapshotted(source.is_fixed());
        }
        let mut out = create()?;
        let Err(e) = source.write_mp4(&mut out, &params, audio, times) else {
            return Ok((out, source.video_span()));
        };
        match e.downcast_ref::<ReadError>() {
            Some(ReadError::Overwritten) => {
                log::warn!("replay buffer: the clip's oldest packets were overwritten while reading; reading again");
            }
            // The ring is marked failed; the next packet moves to RAM.
            Some(ReadError::Io(e)) => bail!("reading the replay buffer file failed: {e}"),
            None => return Err(e),
        }
    }
    bail!("the replay buffer kept overwriting the clip while it was being read")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::disk_ring::DiskOptions;
    use crate::disk_ring::tests::{MemStore, SAVED, audio_tracks, ram_mp4, stats, stream, video_params};
    use crate::media::HNS_PER_SECOND;
    use std::sync::atomic::Ordering;

    const BLK: usize = 4096;

    fn disk(store: &std::sync::Arc<MemStore>, dur: i64, queue_blocks: usize) -> DiskRing {
        DiskRing::new(store.clone(), dur, DiskOptions { block: BLK, queue_blocks }, stats()).unwrap()
    }

    #[test]
    fn write_error_falls_back_to_ram_without_losing_the_stream() {
        let dur = 2 * HNS_PER_SECOND;
        let store = MemStore::new(64 * BLK, 512);
        let mut buf = ReplayBuffer::on_disk(dur, usize::MAX, disk(&store, dur, 4096));
        let packets = stream(1200, 30, 300);
        let (before, after) = packets.split_at(400);
        for p in before {
            buf.push(p.clone());
        }
        assert!(buf.status().on_disk && buf.notice().is_none());
        store.fail_writes.store(true, Ordering::SeqCst);
        let mut ram: ReplayRing = ReplayRing::new(dur, usize::MAX);
        let mut moved_at = None;
        for (i, p) in after.iter().enumerate() {
            buf.push(p.clone());
            if moved_at.is_none() && !buf.status().on_disk {
                moved_at = Some(i);
            }
            if moved_at.is_some() {
                ram.push(p.clone());
            }
            std::thread::sleep(Duration::from_micros(50));
        }
        assert!(moved_at.is_some(), "never fell back");
        let st = buf.status();
        assert!(!st.on_disk && st.fallback);
        assert!(buf.notice().unwrap().contains("disk full"), "{:?}", buf.notice());
        // Every packet from the failure on is in the RAM ring.
        let clip = buf.clip(HNS_PER_SECOND).read().unwrap();
        assert_eq!(clip.len(), ram.snapshot(HNS_PER_SECOND).len());
    }

    #[test]
    fn falling_behind_falls_back_instead_of_blocking() {
        let dur = 10 * HNS_PER_SECOND;
        let store = MemStore::new(64 * BLK, 512);
        let mut buf = ReplayBuffer::on_disk(dur, usize::MAX, disk(&store, dur, 8));
        store.set_stall(true);
        for p in stream(2000, 30, 300) {
            buf.push(p);
        }
        assert!(!buf.status().on_disk);
        assert!(buf.notice().unwrap().contains("fell behind"), "{:?}", buf.notice());
        assert!(buf.span() > 0);
        store.set_stall(false);
    }

    #[test]
    fn retries_every_minute_and_returns_to_disk_once_warm() {
        let dur = HNS_PER_SECOND;
        let t0 = Instant::now();
        let mut buf = ReplayBuffer::disk_unavailable(dur, usize::MAX, "no space", t0);
        assert!(buf.notice().unwrap().contains("no space"));
        assert!(buf.status().fallback);
        assert!(!buf.begin_disk_retry(t0 + Duration::from_secs(30)));
        assert!(buf.begin_disk_retry(t0 + RETRY_EVERY));
        // One retry at a time.
        assert!(!buf.begin_disk_retry(t0 + 3 * RETRY_EVERY));
        buf.disk_retry_failed("still no space", t0 + RETRY_EVERY);
        assert!(buf.notice().unwrap().contains("still no space"));
        assert!(!buf.begin_disk_retry(t0 + RETRY_EVERY + Duration::from_secs(1)));
        assert!(buf.begin_disk_retry(t0 + 2 * RETRY_EVERY));

        let packets = stream(600, 30, 300);
        let (before, after) = packets.split_at(300);
        for p in before {
            buf.push(p.clone());
        }
        let store = MemStore::new(256 * BLK, 512);
        buf.disk_retry_ready(disk(&store, dur, 4096));
        // Warming: still RAM (and clips from RAM) until the disk ring has a
        // full replay's worth.
        assert!(!buf.status().on_disk);
        let mut ram: ReplayRing = ReplayRing::new(dur, usize::MAX);
        for p in &packets {
            ram.push(p.clone());
        }
        let mut switched = false;
        for p in after {
            buf.push(p.clone());
            switched |= buf.status().on_disk;
        }
        assert!(switched && buf.status().on_disk && buf.notice().is_none());
        assert!(!buf.begin_disk_retry(t0 + 10 * RETRY_EVERY), "no retries while on disk");
        // Same clip as a RAM ring that saw everything.
        let m = Mutex::new(buf);
        let clip = m.lock().unwrap().clip(HNS_PER_SECOND / 2).read().unwrap();
        let want = ram.snapshot(HNS_PER_SECOND / 2);
        assert_eq!(clip.len(), want.len());
        assert!(clip.iter().zip(&want).all(|(a, b)| a.pts == b.pts && a.data[..] == b.data[..]));
        m.lock().unwrap().shutdown();
    }

    /// Saving from the SSD streams the same file as from RAM, and a save
    /// that finds its oldest blocks overwritten mid-file starts over from a
    /// fresh snapshot in a fresh file.
    #[test]
    fn write_clip_starts_over_after_an_overwrite() {
        let dur = 100 * HNS_PER_SECOND;
        let store = MemStore::new(32 * BLK, 512);
        let buf = std::sync::Arc::new(Mutex::new(ReplayBuffer::on_disk(dur, usize::MAX, disk(&store, dur, 4096))));
        let packets = stream(3000, 30, 300);
        let (early, late) = packets.split_at(300);
        for p in early {
            buf.lock().unwrap().push(p.clone());
        }
        wait_written(&buf);
        let (video, audio) = (video_params(), audio_tracks());
        // What the save did, in order: "fixed" or "not fixed" from the
        // snapshot hook, "create" for each new file.
        let save = |steps: &mut Vec<&str>| {
            let steps = std::cell::RefCell::new(steps);
            write_clip(
                &buf,
                dur,
                || Some(video.clone()),
                &audio,
                SAVED,
                |fixed| steps.borrow_mut().push(if fixed { "fixed" } else { "not fixed" }),
                || {
                    steps.borrow_mut().push("create");
                    Ok(Vec::new())
                },
            )
            .map(|(out, _)| out)
        };
        // Nothing interferes: one file, the same as from RAM. From the SSD
        // the snapshot isn't fixed, and the hook runs before the file is
        // made.
        let mut steps = Vec::new();
        let want = ram_mp4(&buf.lock().unwrap().clip(dur).read().unwrap());
        assert!(save(&mut steps).unwrap() == want);
        assert_eq!(steps, ["not fixed", "create"]);
        // The SSD's index places the video where its packets do.
        let source = buf.lock().unwrap().clip(dur);
        let packets = buf.lock().unwrap().clip(dur).read().unwrap();
        assert!(source.video_span().is_some());
        assert_eq!(source.video_span(), ClipSource::Ready(packets).video_span());

        // At the save's first read from the file, the stream laps the file.
        let weak = std::sync::Arc::downgrade(&buf);
        let late = late.to_vec();
        *store.on_read.lock().unwrap() = Some(Box::new(move || {
            let buf = weak.upgrade().unwrap();
            for p in late {
                buf.lock().unwrap().push(p);
            }
            wait_written(&buf);
        }));
        let mut steps = Vec::new();
        let got = save(&mut steps).unwrap();
        // Started over once; the hook still ran only once, for the first
        // snapshot.
        assert_eq!(steps, ["not fixed", "create", "create"], "the save should have started over once");
        assert!(store.on_read.lock().unwrap().is_none(), "the hook didn't run");
        // The second try is the newest history, whole.
        assert!(got == ram_mp4(&buf.lock().unwrap().clip(dur).read().unwrap()));
        assert!(buf.lock().unwrap().status().on_disk);
        buf.lock().unwrap().shutdown();
    }

    fn wait_written(buf: &Mutex<ReplayBuffer>) {
        match &buf.lock().unwrap().mode {
            Mode::Disk(disk) => disk.wait_written(),
            _ => panic!("not on disk"),
        }
    }

    #[test]
    fn write_clip_needs_video_params() {
        let buf = Mutex::new(ReplayBuffer::in_memory(HNS_PER_SECOND, usize::MAX));
        for p in stream(240, 30, 300) {
            buf.lock().unwrap().push(p);
        }
        let snapshots = std::cell::Cell::new(Vec::new());
        let hook = |fixed| snapshots.set([snapshots.take(), vec![fixed]].concat());
        let e = write_clip(&buf, HNS_PER_SECOND, || None, &audio_tracks(), SAVED, hook, || Ok(Vec::new())).unwrap_err();
        assert!(e.to_string().contains("nothing recorded yet"), "{e:#}");
        assert!(snapshots.take().is_empty(), "nothing to save: no snapshot reported");
        let (out, span) =
            write_clip(&buf, HNS_PER_SECOND, || Some(video_params()), &audio_tracks(), SAVED, hook, || Ok(Vec::new()))
                .unwrap();
        // From RAM the snapshot is fixed.
        assert_eq!(snapshots.take(), [true]);
        let clip = buf.lock().unwrap().clip(HNS_PER_SECOND).read().unwrap();
        assert!(out == ram_mp4(&clip));
        // The span runs from the first video frame to the end of the last.
        let video: Vec<_> = clip.iter().filter(|p| p.stream == StreamId::Video).collect();
        let (first, last) = (video.first().unwrap(), video.last().unwrap());
        assert_eq!(span, Some(TickSpan { start: first.pts, end: last.pts + last.duration }));
    }

    #[test]
    fn memory_mode_never_retries() {
        let mut buf = ReplayBuffer::in_memory(HNS_PER_SECOND, usize::MAX);
        assert!(!buf.begin_disk_retry(Instant::now() + 10 * RETRY_EVERY));
        let st = buf.status();
        assert!(!st.on_disk && !st.fallback && buf.notice().is_none());
    }
}
