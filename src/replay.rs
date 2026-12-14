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

use crate::disk_ring::{ClipEnd, DiskClip, DiskRing, ReadError};
use crate::media::{AudioParams, Packet, StreamId, TickSpan, VideoParams};
use crate::mux::{Clip, MovieTimes, presented_video_end, write_mp4};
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
                        "The replay buffer moved to RAM because {e}.\nHistory before that was cleared. Reverie tries the SSD again every minute."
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

    /// The clip of the last `duration` HNS that ended at `end` (from
    /// `ClipSource::end`), taken again: what is left of it in its SSD ring
    /// (`DiskRing::clip_until`), with nothing captured after it. `None` if
    /// that ring no longer holds the buffer (it moved to RAM, perhaps on to
    /// a new SSD ring since): everything buffered now came after the clip.
    pub fn clip_until(&self, duration: i64, end: &ClipEnd) -> Option<ClipSource> {
        match &self.mode {
            Mode::Disk(disk) => disk.clip_until(duration, end).map(ClipSource::Disk),
            Mode::Memory(_) | Mode::Warming { .. } => None,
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
    format!("The replay buffer is in RAM, not on the SSD: {reason}.\nReverie tries the SSD again every minute.")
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

    /// Where the file `write_mp4` makes of the clip stops showing video, in
    /// tick time, as the muxer works it out (`mux::presented_video_end`).
    pub fn presented_end(&self, video: &VideoParams, audio: &[(u8, AudioParams)]) -> Result<i64> {
        match self {
            ClipSource::Ready(packets) => presented_video_end(video, audio, packets),
            ClipSource::Disk(clip) => presented_video_end(video, audio, clip.entries()),
        }
    }

    /// Where a clip from the SSD ended, to take it again with
    /// `ReplayBuffer::clip_until`. `None` from RAM: the clip holds the
    /// packets themselves, so it is never taken again.
    pub fn end(&self) -> Option<ClipEnd> {
        match self {
            ClipSource::Ready(_) => None,
            ClipSource::Disk(clip) => Some(clip.end()),
        }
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
/// A read that races an overwrite of the clip's oldest packets (SSD only)
/// is noticed as soon as the block is read. The save then starts again,
/// with a new writer from `create` (which must start the file over, e.g.
/// by truncating it), up to three times in all, from what is left of the
/// first snapshot (`ReplayBuffer::clip_until`): the same packets less the
/// overwritten ones, so the file starts later, still on a keyframe, and
/// ends where the first snapshot ended in every stream, as a save that
/// did not start over does (except that a trailing packet with an empty
/// payload can be dropped; see `ClipEnd`). Every try is written with the
/// video parameters read with the first snapshot. A retried save is
/// shorter than `duration` by what was overwritten; it never holds
/// anything captured after the first snapshot. If none of the first
/// snapshot's video is left, or what is left starts where the first
/// snapshot's file would already have stopped showing video
/// (`ClipSource::presented_end`), or would show video more than 1 ms past
/// that (it lost the audio that cut the first file short), or the buffer
/// has moved to RAM since, the save fails.
///
/// `times` go into the MP4's `mvhd`, `tkhd` and `mdhd`: when it was saved.
///
/// `snapshotted` runs once, after the first snapshot is taken (with the
/// buffer unlocked) and before anything is written; not at all if there is
/// nothing to save. From then on the content of the file is settled:
/// nothing captured after that moment can be in it. Nothing to save means
/// no video parameters yet, or an empty buffer (it is cleared on a pause).
///
/// Returns the writer and where the saved video lies in tick time (see
/// `ClipSource::video_span`).
pub fn write_clip<W: Write>(
    buffer: &Mutex<ReplayBuffer>,
    duration: i64,
    video: impl Fn() -> Option<VideoParams>,
    audio: &[(u8, AudioParams)],
    times: MovieTimes,
    snapshotted: impl FnOnce(),
    mut create: impl FnMut() -> Result<W>,
) -> Result<(W, Option<TickSpan>)> {
    let lost = "the replay buffer overwrote or cleared the clip while it was being read";
    let (mut source, params) = {
        let buffer = buffer.lock().unwrap();
        (buffer.clip(duration), video())
    };
    let params = params.context("nothing recorded yet")?;
    // An empty snapshot (the buffer was just cleared, by a pause say) has
    // nothing to save.
    if source.video_span().is_none() {
        bail!("nothing recorded yet");
    }
    // Where the first snapshot ended, to take it again.
    let end = source.end();
    snapshotted();
    // Where the first snapshot's file would stop showing video, to check a
    // retry against. Only a save from the SSD is ever retried.
    let presented_end = match end {
        Some(_) => Some(source.presented_end(&params, audio)?),
        None => None,
    };
    let mut tries = 0;
    loop {
        tries += 1;
        let mut out = create()?;
        let Err(e) = source.write_mp4(&mut out, &params, audio, times) else {
            return Ok((out, source.video_span()));
        };
        match e.downcast_ref::<ReadError>() {
            Some(ReadError::Overwritten) => {
                log::warn!("replay buffer: the clip's oldest packets were overwritten while reading; reading again");
                if tries == 3 {
                    bail!("the replay buffer kept overwriting the clip while it was being read");
                }
            }
            // The ring is marked failed; the next packet moves to RAM.
            Some(ReadError::Io(e)) => bail!("reading the replay buffer file failed: {e}"),
            None => return Err(e),
        }
        let left = end.as_ref().and_then(|end| buffer.lock().unwrap().clip_until(duration, end));
        source = match (left, presented_end) {
            (Some(left), Some(presented_end)) if still_shown(&left, presented_end, &params, audio)? => left,
            _ => bail!(lost),
        };
    }
}

/// Whether what is left of a clip, taken again after an overwrite, still
/// starts before `presented_end`, where the first snapshot's file would
/// have stopped showing video, and its own file would stop showing video
/// no more than 1 ms (the file's rounding) past it. If not (or no video is
/// left) it is lost: it would hold only silent picture that file never
/// showed, or picture past it because its audio was overwritten.
fn still_shown(
    left: &ClipSource,
    presented_end: i64,
    video: &VideoParams,
    audio: &[(u8, AudioParams)],
) -> Result<bool> {
    if !left.video_span().is_some_and(|v| v.start < presented_end) {
        return Ok(false);
    }
    let ms = crate::media::HNS_PER_SECOND / 1000;
    Ok(left.presented_end(video, audio)? <= presented_end + ms)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::disk_ring::DiskOptions;
    use crate::disk_ring::tests::{
        AAC, FRAME, MemStore, SAVED, audio_tracks, lagged_stream, ram_mp4, stats, stream, video_params,
    };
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

    /// One save of the last `dur` with the test codecs, into a `Vec`. What
    /// it did goes to `steps`, in order: "snapshot" from the snapshot
    /// hook, "create" for each new file.
    fn save_steps(
        buf: &Mutex<ReplayBuffer>,
        dur: i64,
        steps: &mut Vec<&'static str>,
    ) -> Result<(Vec<u8>, Option<TickSpan>)> {
        save_with(buf, dur, || Some(video_params()), steps)
    }

    /// `save_steps` with the video parameters from `video`.
    fn save_with(
        buf: &Mutex<ReplayBuffer>,
        dur: i64,
        video: impl Fn() -> Option<VideoParams>,
        steps: &mut Vec<&'static str>,
    ) -> Result<(Vec<u8>, Option<TickSpan>)> {
        let steps = std::cell::RefCell::new(steps);
        write_clip(
            buf,
            dur,
            video,
            &audio_tracks(),
            SAVED,
            || steps.borrow_mut().push("snapshot"),
            || {
                steps.borrow_mut().push("create");
                Ok(Vec::new())
            },
        )
    }

    /// At the store's next read, `late` is pushed into `buf` and written
    /// out, as if capture ran on while the save read the file.
    fn push_at_next_read(store: &MemStore, buf: &std::sync::Arc<Mutex<ReplayBuffer>>, late: Vec<Packet>) {
        let weak = std::sync::Arc::downgrade(buf);
        *store.on_read.lock().unwrap() = Some(Box::new(move || {
            let buf = weak.upgrade().unwrap();
            for p in late {
                buf.lock().unwrap().push(p);
            }
            wait_written(&buf);
        }));
    }

    /// Saving from the SSD streams the same file as from RAM. A save that
    /// finds all of its clip overwritten mid-file fails: what is left in
    /// the buffer is all newer than the key press.
    #[test]
    fn a_save_whose_clip_is_all_overwritten_fails() {
        let dur = 100 * HNS_PER_SECOND;
        let store = MemStore::new(32 * BLK, 512);
        let buf = std::sync::Arc::new(Mutex::new(ReplayBuffer::on_disk(dur, usize::MAX, disk(&store, dur, 4096))));
        let packets = stream(3000, 30, 300);
        let (early, late) = packets.split_at(300);
        for p in early {
            buf.lock().unwrap().push(p.clone());
        }
        wait_written(&buf);
        // Nothing interferes: one file, the same as from RAM, and the hook
        // runs before the file is made.
        let mut steps = Vec::new();
        let want = ram_mp4(&buf.lock().unwrap().clip(dur).read().unwrap());
        assert!(save_steps(&buf, dur, &mut steps).unwrap().0 == want);
        assert_eq!(steps, ["snapshot", "create"]);
        // The SSD's index places the video where its packets do.
        let source = buf.lock().unwrap().clip(dur);
        let packets = buf.lock().unwrap().clip(dur).read().unwrap();
        assert!(source.video_span().is_some());
        assert_eq!(source.video_span(), ClipSource::Ready(packets).video_span());

        // At the save's first read from the file, the stream laps the file
        // several times over: nothing of the first snapshot is left, and
        // the save fails instead of saving newer history.
        push_at_next_read(&store, &buf, late.to_vec());
        let mut steps = Vec::new();
        let e = save_steps(&buf, dur, &mut steps).unwrap_err();
        assert!(e.to_string().contains("overwrote or cleared the clip"), "{e:#}");
        assert_eq!(steps, ["snapshot", "create"]);
        assert!(store.on_read.lock().unwrap().is_none(), "the hook didn't run");
        assert!(buf.lock().unwrap().status().on_disk);
        buf.lock().unwrap().shutdown();
    }

    /// The last pts in `packets` of each stream.
    fn last_pts(packets: &[Packet]) -> Vec<(StreamId, i64)> {
        let mut last: Vec<(StreamId, i64)> = Vec::new();
        for p in packets {
            match last.iter_mut().find(|(s, _)| *s == p.stream) {
                Some((_, pts)) => *pts = (*pts).max(p.pts),
                None => last.push((p.stream, p.pts)),
            }
        }
        last.sort_by_key(|(s, _)| match s {
            StreamId::Video => -1,
            StreamId::Audio(t) => i32::from(*t),
        });
        last
    }

    /// A save that finds its oldest blocks overwritten mid-file starts over
    /// in a fresh file from what is left of its first snapshot: it starts
    /// later, on a keyframe, and ends where the first snapshot ended in
    /// every stream, although packets were appended in between. The audio
    /// arrives 300 ms behind the video, so at the snapshot it ends earlier
    /// than the video, and the audio appended afterwards includes sound
    /// from before the video's end: none of it may be in the file.
    #[test]
    fn a_retried_save_ends_where_its_first_snapshot_ended() {
        let dur = 100 * HNS_PER_SECOND;
        let store = MemStore::new(64 * BLK, 512);
        let buf = std::sync::Arc::new(Mutex::new(ReplayBuffer::on_disk(dur, usize::MAX, disk(&store, dur, 4096))));
        let lag = 3 * HNS_PER_SECOND / 10;
        let packets = lagged_stream(800, 30, 300, lag);
        // About 46 blocks of the file's 64 before the save, 28 more while
        // it reads: the oldest dozen are overwritten, not the rest.
        let split = packets.iter().position(|p| p.stream == StreamId::Video && p.pts == 500 * FRAME).unwrap();
        let (early, late) = packets.split_at(split);
        for p in early {
            buf.lock().unwrap().push(p.clone());
        }
        wait_written(&buf);
        // What the save's first snapshot holds (read before the hook is set).
        let first = buf.lock().unwrap().clip(dur).read().unwrap();
        let first_video_end = first.iter().filter(|p| p.stream == StreamId::Video).map(|p| p.pts + p.duration).max();
        let first_audio_end = first.iter().filter(|p| p.stream != StreamId::Video).map(|p| p.pts + p.duration).max();
        assert!(first_video_end.unwrap() - first_audio_end.unwrap() >= lag / 2, "the ends should differ");

        push_at_next_read(&store, &buf, late.to_vec());
        let mut steps = Vec::new();
        let (got, span) = save_steps(&buf, dur, &mut steps).unwrap();
        // Started over once; the hook still ran only once, before the
        // first file was made.
        assert_eq!(steps, ["snapshot", "create", "create"], "the save should have started over once");
        assert!(store.on_read.lock().unwrap().is_none(), "the hook didn't run");

        // The buffer now starts at a later keyframe, and goes on past the
        // first snapshot in every stream.
        let now = buf.lock().unwrap().clip(dur).read().unwrap();
        let front = now[0].clone();
        assert!(front.stream == StreamId::Video && front.keyframe);
        assert!(front.pts > first[0].pts, "nothing was overwritten");
        let (before, after) = (last_pts(&first), last_pts(&now));
        assert_eq!(before.len(), 3);
        assert!(before.iter().zip(&after).all(|(b, a)| b.0 == a.0 && a.1 > b.1), "{before:?} {after:?}");

        // The file is the first snapshot from that keyframe on, by the
        // ring's rules: video from the keyframe in arrival order, audio
        // ending after it.
        let k = first.iter().position(|p| p.stream == StreamId::Video && p.pts == front.pts).unwrap();
        let want: Vec<Packet> = first
            .iter()
            .enumerate()
            .filter(|(i, p)| match p.stream {
                StreamId::Video => *i >= k,
                StreamId::Audio(_) => p.pts + p.duration > front.pts,
            })
            .map(|(_, p)| p.clone())
            .collect();
        assert!(want[0].stream == StreamId::Video && want[0].keyframe, "the file must start on a keyframe");
        assert_eq!(last_pts(&want), before, "the file must end where the first snapshot did, in every stream");
        assert!(got == ram_mp4(&want));
        assert_eq!(span, Some(TickSpan { start: front.pts, end: first_video_end.unwrap() }));
        assert!(buf.lock().unwrap().status().on_disk);
        buf.lock().unwrap().shutdown();
    }

    /// A retry whose first keyframe left starts after the first snapshot's
    /// audio has ended fails: the file would have been cut at that audio's
    /// end, so the retry would hold only silent video it never showed.
    #[test]
    fn a_retry_with_only_video_past_the_clips_end_fails() {
        let dur = 100 * HNS_PER_SECOND;
        let store = MemStore::new(64 * BLK, 512);
        let buf = std::sync::Arc::new(Mutex::new(ReplayBuffer::on_disk(dur, usize::MAX, disk(&store, dur, 4096))));
        let lag = 3 * HNS_PER_SECOND / 10;
        // As above, with more appended while the save reads: all but the
        // video after the audio's end is overwritten.
        let packets = lagged_stream(1150, 30, 300, lag);
        let split = packets.iter().position(|p| p.stream == StreamId::Video && p.pts == 500 * FRAME).unwrap();
        let (early, late) = packets.split_at(split);
        for p in early {
            buf.lock().unwrap().push(p.clone());
        }
        wait_written(&buf);
        let first = buf.lock().unwrap().clip(dur);
        let (end, presented_end) = (first.end().unwrap(), first.presented_end(&video_params(), &audio_tracks()).unwrap());
        let first = first.read().unwrap();
        let audio_end = first.iter().filter(|p| p.stream != StreamId::Video).map(|p| p.pts + p.duration).max();
        // In whole ms, as the file says it.
        let ms = HNS_PER_SECOND / 1000;
        assert!((presented_end - audio_end.unwrap()).abs() <= ms, "the file is cut at the audio's end");

        push_at_next_read(&store, &buf, late.to_vec());
        let mut steps = Vec::new();
        let e = save_steps(&buf, dur, &mut steps).unwrap_err();
        assert!(e.to_string().contains("overwrote or cleared the clip"), "{e:#}");
        assert_eq!(steps, ["snapshot", "create"], "the retry must not make a file");
        // The case at hand: video of the first snapshot is left, but all of
        // it after where that file would have ended.
        let left = buf.lock().unwrap().clip_until(dur, &end).unwrap();
        let span = left.video_span().expect("some of the first snapshot's video is left");
        assert!(span.start >= presented_end && span.end > span.start, "{span:?} {presented_end}");
        buf.lock().unwrap().shutdown();
    }

    /// The setup of `a_retried_save_ends_where_its_first_snapshot_ended`:
    /// an SSD buffer, and what capture appends while a save reads, which
    /// overwrites the oldest dozen blocks of the save's clip.
    fn overwritten_mid_save(dur: i64) -> (std::sync::Arc<MemStore>, std::sync::Arc<Mutex<ReplayBuffer>>, Vec<Packet>) {
        let store = MemStore::new(64 * BLK, 512);
        let buf = std::sync::Arc::new(Mutex::new(ReplayBuffer::on_disk(dur, usize::MAX, disk(&store, dur, 4096))));
        let packets = lagged_stream(800, 30, 300, 3 * HNS_PER_SECOND / 10);
        let split = packets.iter().position(|p| p.stream == StreamId::Video && p.pts == 500 * FRAME).unwrap();
        let (early, late) = packets.split_at(split);
        for p in early {
            buf.lock().unwrap().push(p.clone());
        }
        wait_written(&buf);
        (store, buf, late.to_vec())
    }

    /// A retried save is written with the video parameters read with its
    /// first snapshot, although the encoder's have changed since: the
    /// packets are the first snapshot's.
    #[test]
    fn a_retry_keeps_the_first_snapshots_video_parameters() {
        let dur = 100 * HNS_PER_SECOND;
        let (store, buf, late) = overwritten_mid_save(dur);
        let end = buf.lock().unwrap().clip(dur).end().unwrap();
        push_at_next_read(&store, &buf, late);
        let reads = std::cell::Cell::new(0);
        let video = || {
            reads.set(reads.get() + 1);
            let changed = VideoParams { width: 640, height: 360, ..video_params() };
            Some(if reads.get() == 1 { video_params() } else { changed })
        };
        let mut steps = Vec::new();
        let (got, _) = save_with(&buf, dur, video, &mut steps).unwrap();
        assert_eq!(steps, ["snapshot", "create", "create"], "the save should have started over once");
        let left = buf.lock().unwrap().clip_until(dur, &end).unwrap().read().unwrap();
        assert!(got == ram_mp4(&left), "the retry must be written with the first snapshot's parameters");
        buf.lock().unwrap().shutdown();
    }

    /// A resolution change while a save reads clears the buffer and its
    /// video parameters (as `retire_encoder` does): nothing of the first
    /// snapshot is left, so the retry fails as lost.
    #[test]
    fn a_retry_after_the_encoder_was_retired_is_lost() {
        let dur = 100 * HNS_PER_SECOND;
        let (store, buf, late) = overwritten_mid_save(dur);
        let retired = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let (weak, flag) = (std::sync::Arc::downgrade(&buf), retired.clone());
        *store.on_read.lock().unwrap() = Some(Box::new(move || {
            let buf = weak.upgrade().unwrap();
            for p in late {
                buf.lock().unwrap().push(p);
            }
            wait_written(&buf);
            buf.lock().unwrap().clear();
            flag.store(true, Ordering::SeqCst);
        }));
        let mut steps = Vec::new();
        let video = || (!retired.load(Ordering::SeqCst)).then(video_params);
        let e = save_with(&buf, dur, video, &mut steps).unwrap_err();
        assert!(e.to_string().contains("overwrote or cleared the clip"), "{e:#}");
        assert_eq!(steps, ["snapshot", "create"], "the retry must not make a file");
        assert!(store.on_read.lock().unwrap().is_none(), "the hook didn't run");
        buf.lock().unwrap().shutdown();
    }

    /// A retry whose first keyframe left lies after the end of the audio
    /// but inside the rounding of the first file's cut keeps none of the
    /// audio (it all ends at or before that keyframe), so its file would
    /// show silent video well past where the first one stopped: it is lost.
    #[test]
    fn a_retry_that_lost_its_audio_is_not_shown() {
        let video = VideoParams { fps: 60, ..video_params() };
        // The keyframe at frame 90 at 1499.8 ms, the audio's end at 1499.6
        // ms: the first file is cut at the audio's end, which it rounds to
        // 1500 ms, past that keyframe.
        let keyframe = 14_998_000;
        let frame = |k: i64| if k == 90 { keyframe } else { k * HNS_PER_SECOND / 60 };
        let packet = |stream, pts: i64, end: i64, keyframe| Packet {
            stream,
            pts,
            duration: end - pts,
            keyframe,
            data: vec![0u8; 50].into(),
        };
        let mut packets: Vec<Packet> =
            (0..120).map(|k| packet(StreamId::Video, frame(k), frame(k + 1), k % 30 == 0)).collect();
        let aac = |j: i64| if j == 69 { 14_996_000 - AAC } else { j * AAC };
        packets.extend((0..70).map(|j| packet(StreamId::Audio(0), aac(j), aac(j) + AAC, true)));
        let presented_end = ClipSource::Ready(packets.clone()).presented_end(&video, &audio_tracks()).unwrap();
        assert_eq!(presented_end, 15_000_000);
        // What is left from that keyframe on, by the ring's rules: no audio.
        let from = |start: i64| {
            let left = packets.iter().filter(|p| match p.stream {
                StreamId::Video => p.pts >= start,
                StreamId::Audio(_) => p.pts + p.duration > start,
            });
            ClipSource::Ready(left.cloned().collect())
        };
        let left = from(keyframe);
        assert!(left.video_span().unwrap().start < presented_end, "it starts before the cut");
        assert!(left.presented_end(&video, &audio_tracks()).unwrap() > presented_end + HNS_PER_SECOND / 10);
        assert!(!still_shown(&left, presented_end, &video, &audio_tracks()).unwrap());
        // From the keyframe at 1000 ms the audio is kept and so is the cut.
        assert!(still_shown(&from(frame(60)), presented_end, &video, &audio_tracks()).unwrap());
    }

    /// A save from RAM is never taken again, so where its file would stop
    /// showing video is never worked out: video parameters the muxer
    /// refuses fail the save only when it writes, after the snapshot hook.
    #[test]
    fn a_save_from_ram_reports_its_snapshot_before_building_tracks() {
        let buf = Mutex::new(ReplayBuffer::in_memory(HNS_PER_SECOND, usize::MAX));
        for p in stream(240, 30, 300) {
            buf.lock().unwrap().push(p);
        }
        let mismatched = VideoParams { codec: crate::media::VideoCodec::Hevc, ..video_params() };
        let mut steps = Vec::new();
        let e = save_with(&buf, HNS_PER_SECOND, || Some(mismatched.clone()), &mut steps).unwrap_err();
        assert!(e.to_string().contains("codec configuration"), "{e:#}");
        assert_eq!(steps, ["snapshot", "create"]);
    }

    /// Where the file stops showing video is the muxer's own figure, in its
    /// whole ms. At 60 fps, video ending at 2499.99 ms and audio at 1499.8
    /// ms are just over a second apart in ticks but exactly a second in the
    /// file, so the file is cut at 1500 ms; what is left from the keyframe
    /// at 1999.992 ms on would be only silent picture past that.
    #[test]
    fn the_presented_end_is_where_the_file_stops_showing_video() {
        let ms = HNS_PER_SECOND / 1000;
        let video = VideoParams { fps: 60, ..video_params() };
        let frame = |k: i64| match k {
            120 => 19_999_920,
            150 => 24_999_900,
            k => k * HNS_PER_SECOND / 60,
        };
        let packet = |stream, pts: i64, end: i64, keyframe| Packet {
            stream,
            pts,
            duration: end - pts,
            keyframe,
            data: vec![0u8; 50].into(),
        };
        let mut packets: Vec<Packet> =
            (0..150).map(|k| packet(StreamId::Video, frame(k), frame(k + 1), k % 30 == 0)).collect();
        let aac = |j: i64| if j == 69 { 14_998_000 - AAC } else { j * AAC };
        packets.extend((0..70).map(|j| packet(StreamId::Audio(0), aac(j), aac(j) + AAC, true)));
        let first = ClipSource::Ready(packets.clone());
        assert_eq!(first.video_span().map(|v| v.end), Some(24_999_900));
        let presented_end = first.presented_end(&video, &audio_tracks()).unwrap();
        assert_eq!(presented_end, 1500 * ms);
        // The file says so too.
        let mut file = Vec::new();
        let audio = audio_tracks();
        write_mp4(&mut file, &Clip { video: &video, audio: &audio, packets: &packets, times: SAVED }).unwrap();
        let shown = crate::mux::read_duration(&mut std::io::Cursor::new(&file)).unwrap();
        assert_eq!(shown, Duration::from_millis(1500));
        // From the keyframe at 1999.992 ms: no audio ends after it.
        let k = packets.iter().position(|p| p.pts == 19_999_920).unwrap();
        let left = ClipSource::Ready(packets[k..150].to_vec());
        assert!(!still_shown(&left, presented_end, &video, &audio).unwrap());
        // From the keyframe at 1000 ms (with the audio ending after it, as
        // the ring keeps it) it is still shown; from 1500 ms not.
        let kept = |p: &&Packet| p.stream == StreamId::Video || p.pts + p.duration > frame(60);
        let from_1000_ms = ClipSource::Ready(packets[60..].iter().filter(kept).cloned().collect());
        assert!(still_shown(&from_1000_ms, presented_end, &video, &audio).unwrap());
        assert!(!still_shown(&ClipSource::Ready(packets[90..150].to_vec()), presented_end, &video, &audio).unwrap());
    }

    /// Taking a clip again never reaches past where it first ended: not
    /// after more packets, not after a clear, and not once the buffer has
    /// left that SSD ring.
    #[test]
    fn clip_until_holds_nothing_newer_than_the_first_snapshot() {
        let dur = 100 * HNS_PER_SECOND;
        let store = MemStore::new(256 * BLK, 512);
        let mut buf = ReplayBuffer::on_disk(dur, usize::MAX, disk(&store, dur, 4096));
        let packets = lagged_stream(600, 30, 300, HNS_PER_SECOND / 5);
        let (early, late) = packets.split_at(packets.len() / 2);
        for p in early {
            buf.push(p.clone());
        }
        let first = buf.clip(dur);
        let end = first.end().unwrap();
        let first = first.read().unwrap();
        // Nothing changed: the same clip.
        let again = buf.clip_until(dur, &end).unwrap().read().unwrap();
        assert_eq!(again.len(), first.len());
        assert!(again.iter().zip(&first).all(|(a, b)| a.stream == b.stream && a.pts == b.pts && a.data == b.data));
        // More packets, none overwriting: still the same clip, while a
        // fresh one goes on.
        for p in late {
            buf.push(p.clone());
        }
        let again = buf.clip_until(dur, &end).unwrap().read().unwrap();
        assert_eq!(last_pts(&again), last_pts(&first));
        assert_eq!(again.len(), first.len());
        assert!(buf.clip(dur).read().unwrap().len() > first.len());
        // Cleared: nothing of it is left, whatever came after.
        buf.clear();
        for p in stream(300, 30, 300) {
            buf.push(p);
        }
        assert!(buf.clip_until(dur, &end).unwrap().video_span().is_none());
        // From RAM a clip is never taken again.
        let ram = ReplayBuffer::in_memory(dur, usize::MAX);
        assert!(ram.clip(dur).end().is_none());
        // Moved to RAM: everything there is newer.
        let end = buf.clip(dur).end().unwrap();
        store.fail_writes.store(true, Ordering::SeqCst);
        for p in stream(3000, 30, 300) {
            buf.push(p);
            if !buf.status().on_disk {
                break;
            }
            std::thread::sleep(Duration::from_micros(50));
        }
        assert!(!buf.status().on_disk, "never fell back");
        assert!(buf.clip_until(dur, &end).is_none());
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
        let snapshots = std::cell::Cell::new(0);
        let hook = || snapshots.set(snapshots.get() + 1);
        let e = write_clip(&buf, HNS_PER_SECOND, || None, &audio_tracks(), SAVED, hook, || Ok(Vec::new())).unwrap_err();
        assert!(e.to_string().contains("nothing recorded yet"), "{e:#}");
        assert_eq!(snapshots.get(), 0, "nothing to save: no snapshot reported");
        // Parameters but an empty buffer (cleared by a pause): the same.
        let empty = Mutex::new(ReplayBuffer::in_memory(HNS_PER_SECOND, usize::MAX));
        for p in stream(240, 30, 300) {
            empty.lock().unwrap().push(p);
        }
        empty.lock().unwrap().clear();
        let e = write_clip(&empty, HNS_PER_SECOND, || Some(video_params()), &audio_tracks(), SAVED, hook, || {
            Ok(Vec::new())
        })
        .unwrap_err();
        assert!(e.to_string().contains("nothing recorded yet"), "{e:#}");
        assert_eq!(snapshots.get(), 0, "nothing to save: no snapshot reported");
        let (out, span) =
            write_clip(&buf, HNS_PER_SECOND, || Some(video_params()), &audio_tracks(), SAVED, hook, || Ok(Vec::new()))
                .unwrap();
        assert_eq!(snapshots.get(), 1);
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
