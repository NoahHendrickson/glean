//! The replay buffer on the SSD: one preallocated, fixed-size file used as
//! a loop, with the packet index kept in RAM.
//!
//! Packets are appended to a logical byte stream. The stream is staged in
//! RAM a block (1 MiB) at a time; full blocks go to a bounded queue that a
//! dedicated writer thread drains, so the encoder and audio threads never
//! wait on the disk. Block `n` lands at file offset `n * block % capacity`,
//! so the file is overwritten in place, oldest block first.
//!
//! The index is a `ReplayRing` of `DiskEntry`s (timestamps, keyframe flag,
//! stream, and where the payload sits in the stream), so eviction and clip
//! selection are exactly the RAM ring's. On top of that the index has a
//! floor: when a new block starts filling, entries in the stretch of file it
//! will overwrite are evicted (a whole GOP at a time) before any of it is
//! written.
//!
//! A clip is read back on the saving thread and streamed into its MP4 as
//! the file needs each payload, through a cache of a few blocks (8 MiB at
//! the defaults), so a save never holds the clip in RAM: entries still in
//! the staging block or the queue come from RAM, the rest from the file
//! through the store's separate read handle. The writer publishes how far
//! it has started writing before each write, so a read that raced an
//! overwrite is detected as soon as the block is read, and the save starts
//! again from what is left of the same snapshot (`DiskRing::clip_until`),
//! never from newer packets. A clip read this way is the same packets,
//! byte for byte, that the RAM ring would have returned.
//!
//! Everything here is platform-independent: the file is behind `Store`,
//! which the Windows side implements with unbuffered I/O (`FileStore` over
//! two handles) and tests implement over a temp file or a `Vec`.

use std::alloc::{Layout, alloc_zeroed, dealloc, handle_alloc_error};
use std::collections::VecDeque;
use std::fs::File;
use std::io;
use std::ops::{Deref, DerefMut};
use std::ptr::NonNull;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use crate::media::{Packet, StreamId};
use crate::ring::{ReplayRing, RingEntry};

/// Bytes staged in RAM before a write: one write per block.
pub const BLOCK: usize = 1 << 20;
/// Full blocks allowed to wait for the writer. Past this the SSD is
/// falling behind and the buffer moves to RAM rather than stall capture.
/// 32 MiB is about 2 s at 120 Mbps with VBR peaks.
pub const QUEUE_BLOCKS: usize = 32;
/// Written blocks kept for reuse instead of freed.
const SPARE_BLOCKS: usize = 2;
/// Free space the buffer file must leave on its drive, at least.
pub const MIN_FREE_BYTES: u64 = 20_000_000_000;

/// The buffer file, or anything that behaves like one.
///
/// Every write is one whole block at a block-aligned offset, and every read
/// is one whole block into a buffer aligned to `align()`, so a store opened
/// for unbuffered I/O (sector-aligned offsets, lengths and buffers) works
/// as long as the block size is a multiple of the sector size.
pub trait Store: Send + Sync {
    /// Size of the file in bytes; a multiple of the block size.
    fn capacity(&self) -> u64;
    /// Alignment buffers need, in bytes: the sector size for unbuffered I/O.
    fn align(&self) -> usize;
    /// Called from the writer thread only.
    fn write_at(&self, offset: u64, buf: &[u8]) -> io::Result<()>;
    /// Called from clip saves, concurrently with writes.
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<()>;
}

/// A `Store` over a file opened twice: one handle for the writer thread and
/// one for reads, so a save never queues behind a write (Windows serializes
/// I/O on a synchronous handle).
pub struct FileStore {
    writer: File,
    reader: File,
    capacity: u64,
    align: usize,
}

impl FileStore {
    pub fn new(writer: File, reader: File, capacity: u64, align: usize) -> Self {
        Self { writer, reader, capacity, align }
    }
}

impl Store for FileStore {
    fn capacity(&self) -> u64 {
        self.capacity
    }

    fn align(&self) -> usize {
        self.align
    }

    fn write_at(&self, offset: u64, buf: &[u8]) -> io::Result<()> {
        write_all_at(&self.writer, buf, offset)
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<()> {
        read_exact_at(&self.reader, buf, offset)
    }
}

#[cfg(unix)]
fn write_all_at(f: &File, buf: &[u8], offset: u64) -> io::Result<()> {
    std::os::unix::fs::FileExt::write_all_at(f, buf, offset)
}

#[cfg(unix)]
fn read_exact_at(f: &File, buf: &mut [u8], offset: u64) -> io::Result<()> {
    std::os::unix::fs::FileExt::read_exact_at(f, buf, offset)
}

#[cfg(windows)]
fn write_all_at(f: &File, mut buf: &[u8], mut offset: u64) -> io::Result<()> {
    use std::os::windows::fs::FileExt;
    while !buf.is_empty() {
        match f.seek_write(buf, offset)? {
            0 => return Err(io::ErrorKind::WriteZero.into()),
            n => {
                buf = &buf[n..];
                offset += n as u64;
            }
        }
    }
    Ok(())
}

#[cfg(windows)]
fn read_exact_at(f: &File, mut buf: &mut [u8], mut offset: u64) -> io::Result<()> {
    use std::os::windows::fs::FileExt;
    while !buf.is_empty() {
        match f.seek_read(buf, offset)? {
            0 => return Err(io::ErrorKind::UnexpectedEof.into()),
            n => {
                buf = &mut buf[n..];
                offset += n as u64;
            }
        }
    }
    Ok(())
}

/// The buffer file's size for a buffer of `mb` megabytes: rounded up to
/// whole blocks.
pub fn file_bytes(mb: u64, block: usize) -> u64 {
    (mb * 1_000_000).div_ceil(block as u64) * block as u64
}

/// Whether a buffer file of `file` bytes may be created on a drive with
/// `free` of `total` bytes free: it must leave at least 20 GB, or 10% of
/// the drive if that is more. The error says why not, for the notice.
pub fn check_free_space(file: u64, free: u64, total: u64) -> Result<(), String> {
    let keep = MIN_FREE_BYTES.max(total / 10);
    let left = free.saturating_sub(file);
    if free < file || left < keep {
        return Err(format!(
            "a {} buffer file would leave {} free on the drive, and Reverie keeps at least {} free",
            gb(file),
            gb(left),
            gb(keep)
        ));
    }
    Ok(())
}

fn gb(bytes: u64) -> String {
    format!("{:.1} GB", bytes as f64 / 1e9)
}

/// Bytes written to buffer files, for the whole session and for today
/// (local time). In memory only. Shared by every buffer the app creates.
pub struct WriteStats {
    session: AtomicU64,
    /// (day key, bytes written that day).
    today: Mutex<(i64, u64)>,
    /// The current local day as any number that changes at midnight.
    day: fn() -> i64,
}

impl WriteStats {
    pub fn new(day: fn() -> i64) -> Self {
        Self { session: AtomicU64::new(0), today: Mutex::new((day(), 0)), day }
    }

    pub fn add(&self, bytes: u64) {
        self.session.fetch_add(bytes, Ordering::Relaxed);
        let day = (self.day)();
        let mut t = self.today.lock().unwrap();
        if t.0 != day {
            *t = (day, 0);
        }
        t.1 += bytes;
    }

    pub fn session(&self) -> u64 {
        self.session.load(Ordering::Relaxed)
    }

    pub fn today(&self) -> u64 {
        let t = self.today.lock().unwrap();
        if t.0 == (self.day)() { t.1 } else { 0 }
    }
}

/// A heap buffer with a chosen alignment, for unbuffered I/O.
pub struct AlignedBuf {
    ptr: NonNull<u8>,
    layout: Layout,
}

// It owns its bytes like a Box<[u8]>.
unsafe impl Send for AlignedBuf {}
unsafe impl Sync for AlignedBuf {}

impl AlignedBuf {
    /// `len` zeroed bytes aligned to `align` (a power of two).
    pub fn zeroed(len: usize, align: usize) -> Self {
        let layout = Layout::from_size_align(len.max(1), align).expect("power-of-two alignment");
        // SAFETY: the layout has a non-zero size.
        let ptr = unsafe { alloc_zeroed(layout) };
        let Some(ptr) = NonNull::new(ptr) else { handle_alloc_error(layout) };
        Self { ptr, layout }
    }
}

impl Deref for AlignedBuf {
    type Target = [u8];
    fn deref(&self) -> &[u8] {
        // SAFETY: the allocation holds layout.size() initialized bytes.
        unsafe { std::slice::from_raw_parts(self.ptr.as_ptr(), self.layout.size()) }
    }
}

impl DerefMut for AlignedBuf {
    fn deref_mut(&mut self) -> &mut [u8] {
        // SAFETY: as above, and `&mut self` makes the access unique.
        unsafe { std::slice::from_raw_parts_mut(self.ptr.as_ptr(), self.layout.size()) }
    }
}

impl Drop for AlignedBuf {
    fn drop(&mut self) {
        // SAFETY: allocated in `zeroed` with this layout.
        unsafe { dealloc(self.ptr.as_ptr(), self.layout) }
    }
}

/// One packet in the index: everything but the payload, plus where the
/// payload sits in the buffer's byte stream. The codec configuration isn't
/// per packet: it is the engine's current `VideoParams`, and the buffer is
/// cleared whenever that changes. Decode order is arrival order, as in RAM.
#[derive(Clone, Debug)]
pub struct DiskEntry {
    pub stream: StreamId,
    pub pts: i64,
    pub duration: i64,
    pub keyframe: bool,
    /// Logical stream position of the payload's first byte. The file
    /// offset is `pos % capacity`.
    pub pos: u64,
    pub len: u32,
}

impl RingEntry for DiskEntry {
    fn stream(&self) -> StreamId {
        self.stream
    }
    fn pts(&self) -> i64 {
        self.pts
    }
    fn duration(&self) -> i64 {
        self.duration
    }
    fn keyframe(&self) -> bool {
        self.keyframe
    }
    fn size(&self) -> usize {
        self.len as usize
    }
    fn pos(&self) -> u64 {
        self.pos
    }
}

/// Why the disk buffer can't take more packets. Each means: move to RAM.
#[derive(Debug)]
pub enum DiskError {
    /// The writer thread hit an error (a full disk among them), or a read
    /// from the file failed.
    Failed(String),
    /// The queue of blocks waiting to be written is full.
    Behind { queued_bytes: usize },
    /// A single packet too big for the file to hold safely.
    TooLarge(usize),
}

impl std::fmt::Display for DiskError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            DiskError::Failed(e) => write!(f, "{e}"),
            DiskError::Behind { queued_bytes } => write!(
                f,
                "the SSD fell behind ({} MB were waiting to be written)",
                queued_bytes / 1_000_000
            ),
            DiskError::TooLarge(n) => write!(f, "a {n}-byte packet is too large for the buffer file"),
        }
    }
}

/// Why a clip couldn't be read from the file.
#[derive(Debug)]
pub enum ReadError {
    /// The oldest packets were overwritten while being read; take a new
    /// snapshot and read again.
    Overwritten,
    Io(io::Error),
}

impl std::fmt::Display for ReadError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ReadError::Overwritten => write!(f, "the clip was overwritten while it was being read"),
            ReadError::Io(e) => write!(f, "reading the buffer file failed: {e}"),
        }
    }
}

impl std::error::Error for ReadError {}

/// State shared by the ring (on the capture threads) and its writer thread.
struct Writer {
    queue: Mutex<Queue>,
    /// Wakes the writer: a block was queued, or the ring closed.
    wake: Condvar,
    /// Wakes waiters: the queue emptied, the writer failed, or it exited.
    idle: Condvar,
    /// End (logical position) of the newest block the writer has started
    /// writing. Published before each write, so a reader that sees it
    /// unchanged after reading knows no overwrite raced the read.
    writing_end: AtomicU64,
    failed: AtomicBool,
    error: Mutex<Option<String>>,
}

struct Queue {
    /// Full blocks waiting to be written, oldest first, with their block
    /// numbers. A block leaves only after its write completed, so until
    /// then reads take it from here.
    blocks: VecDeque<(u64, Arc<AlignedBuf>)>,
    spare: Vec<AlignedBuf>,
    closed: bool,
    exited: bool,
}

impl Writer {
    fn fail(&self, reason: String) {
        let mut e = self.error.lock().unwrap();
        if e.is_none() {
            *e = Some(reason);
        }
        drop(e);
        self.failed.store(true, Ordering::Release);
        // Under the queue lock, so a waiter can't miss it between its check
        // and its wait.
        let _q = self.queue.lock().unwrap();
        self.idle.notify_all();
    }

    fn error(&self) -> String {
        self.error.lock().unwrap().clone().unwrap_or_else(|| "the buffer file failed".into())
    }
}

/// Sizes for a disk ring. Production uses the defaults; tests use small
/// blocks so a few packets fill and wrap the file.
#[derive(Clone, Copy, Debug)]
pub struct DiskOptions {
    pub block: usize,
    pub queue_blocks: usize,
}

impl Default for DiskOptions {
    fn default() -> Self {
        Self { block: BLOCK, queue_blocks: QUEUE_BLOCKS }
    }
}

pub struct DiskRing {
    index: ReplayRing<DiskEntry>,
    store: Arc<dyn Store>,
    writer: Arc<Writer>,
    thread: Option<JoinHandle<()>>,
    /// The block being filled, and its number.
    staging: AlignedBuf,
    staging_block: u64,
    fill: usize,
    block: usize,
    queue_blocks: usize,
    capacity: u64,
}

impl DiskRing {
    /// A ring over `store` keeping `max_duration` HNS, with its writer
    /// thread started. Write totals go to `stats`.
    pub fn new(store: Arc<dyn Store>, max_duration: i64, opts: DiskOptions, stats: Arc<WriteStats>) -> io::Result<Self> {
        let (block, capacity, align) = (opts.block, store.capacity(), store.align());
        let invalid = |what: String| Err(io::Error::new(io::ErrorKind::InvalidInput, what));
        if !align.is_power_of_two() || block == 0 || block % align != 0 {
            return invalid(format!("block size {block} isn't a multiple of the sector size {align}"));
        }
        if capacity % block as u64 != 0 || capacity < 8 * block as u64 {
            return invalid(format!("buffer file size {capacity} isn't at least 8 whole blocks of {block}"));
        }
        let writer = Arc::new(Writer {
            queue: Mutex::new(Queue { blocks: VecDeque::new(), spare: Vec::new(), closed: false, exited: false }),
            wake: Condvar::new(),
            idle: Condvar::new(),
            writing_end: AtomicU64::new(0),
            failed: AtomicBool::new(false),
            error: Mutex::new(None),
        });
        let thread = {
            let (store, writer) = (store.clone(), writer.clone());
            std::thread::Builder::new()
                .name("replay-disk".into())
                .spawn(move || write_loop(&*store, &writer, block, &stats))?
        };
        Ok(Self {
            index: ReplayRing::new(max_duration, usize::MAX),
            staging: AlignedBuf::zeroed(block, align),
            store,
            writer,
            thread: Some(thread),
            staging_block: 0,
            fill: 0,
            block,
            queue_blocks: opts.queue_blocks.max(1),
            capacity,
        })
    }

    /// Size of the buffer file in bytes.
    pub fn capacity(&self) -> u64 {
        self.capacity
    }

    pub fn span(&self) -> i64 {
        self.index.span()
    }

    /// Payload bytes the index refers to.
    pub fn bytes(&self) -> usize {
        self.index.bytes()
    }

    pub fn len(&self) -> usize {
        self.index.len()
    }

    pub fn is_empty(&self) -> bool {
        self.index.is_empty()
    }

    /// Forget every packet. The file isn't touched; its old contents just
    /// become unreachable and are overwritten in turn.
    pub fn clear(&mut self) {
        self.index.clear();
    }

    /// RAM this buffer uses: the index, the staging block, and blocks
    /// queued or kept for reuse.
    pub fn ram_bytes(&self) -> u64 {
        let q = self.writer.queue.lock().unwrap();
        let blocks = 1 + q.blocks.len() + q.spare.len();
        (self.index.len() * std::mem::size_of::<DiskEntry>() + blocks * self.block) as u64
    }

    fn head(&self) -> u64 {
        self.staging_block * self.block as u64 + self.fill as u64
    }

    /// Append a packet: copy it into the staging block and index it. Never
    /// waits on the disk. An error means this ring can't continue.
    pub fn push(&mut self, packet: &Packet) -> Result<(), DiskError> {
        if self.writer.failed.load(Ordering::Acquire) {
            return Err(DiskError::Failed(self.writer.error()));
        }
        let len = packet.data.len();
        // Leaves room for the staging block, the queue and a GOP of
        // history even in a pathological case.
        if len as u64 > self.capacity / 8 {
            return Err(DiskError::TooLarge(len));
        }
        let entry = DiskEntry {
            stream: packet.stream,
            pts: packet.pts,
            duration: packet.duration,
            keyframe: packet.keyframe,
            pos: self.head(),
            len: len as u32,
        };
        let mut data = &packet.data[..];
        while !data.is_empty() {
            let n = (self.block - self.fill).min(data.len());
            self.staging[self.fill..self.fill + n].copy_from_slice(&data[..n]);
            self.fill += n;
            data = &data[n..];
            if self.fill == self.block {
                self.submit()?;
            }
        }
        self.index.push(entry);
        Ok(())
    }

    /// Queue the full staging block for writing and start the next one.
    fn submit(&mut self) -> Result<(), DiskError> {
        let spare = {
            let mut q = self.writer.queue.lock().unwrap();
            if q.blocks.len() >= self.queue_blocks {
                return Err(DiskError::Behind { queued_bytes: q.blocks.len() * self.block });
            }
            q.spare.pop()
        };
        let next = spare.unwrap_or_else(|| AlignedBuf::zeroed(self.block, self.store.align()));
        let full = Arc::new(std::mem::replace(&mut self.staging, next));
        self.writer.queue.lock().unwrap().blocks.push_back((self.staging_block, full));
        self.writer.wake.notify_one();
        self.staging_block += 1;
        self.fill = 0;
        // Writing the new block will overwrite the stream's oldest block in
        // the file; nothing in the index may point there from now on.
        let floor = ((self.staging_block + 1) * self.block as u64).saturating_sub(self.capacity);
        self.index.set_floor(floor);
        Ok(())
    }

    /// The packets for a clip of the last `duration` HNS, to read with
    /// `DiskClip::read` once the buffer's lock is released. Cheap: the
    /// index entries, the used part of the staging block, and references
    /// to the queued blocks.
    pub fn clip(&self, duration: i64) -> DiskClip {
        let end = ClipEnd { writer: self.writer.clone(), head: self.head(), newest_end: self.index.newest_end() };
        self.located(self.index.snapshot(duration), end)
    }

    /// The clip of the last `duration` HNS that ended at `end`, taken
    /// again from what this ring still holds: the packets `clip` chose
    /// then, less any evicted (overwritten) since, so it starts later but
    /// still on a keyframe. It holds no packet pushed after `end` was
    /// taken, in any stream (see `ClipEnd`). `None` if `end` is from
    /// another ring. Cheap, like `clip`.
    pub fn clip_until(&self, duration: i64, end: &ClipEnd) -> Option<DiskClip> {
        if !Arc::ptr_eq(&self.writer, &end.writer) {
            return None;
        }
        let entries = self.index.snapshot_before(duration, end.newest_end, end.head);
        Some(self.located(entries, end.clone()))
    }

    /// A `DiskClip` for `entries`, which this ring's index holds.
    fn located(&self, entries: Vec<DiskEntry>, end: ClipEnd) -> DiskClip {
        let staging_start = self.staging_block * self.block as u64;
        let staging = entries
            .iter()
            .any(|e| e.pos + e.len as u64 > staging_start)
            .then(|| self.staging[..self.fill].to_vec());
        let pending = self.writer.queue.lock().unwrap().blocks.iter().map(|(n, b)| (*n, b.clone())).collect();
        DiskClip {
            entries,
            end,
            staging_block: self.staging_block,
            staging,
            pending,
            store: self.store.clone(),
            writer: self.writer.clone(),
            block: self.block,
            capacity: self.capacity,
        }
    }

    /// The writer's error, if it stopped on one.
    pub fn failure(&self) -> Option<String> {
        self.writer.failed.load(Ordering::Acquire).then(|| self.writer.error())
    }

    /// Wait until every queued block is written (or the writer failed).
    /// For tests and orderly shutdown; capture never waits on this.
    pub fn wait_written(&self) {
        let mut q = self.writer.queue.lock().unwrap();
        while !q.blocks.is_empty() && !q.exited && !self.writer.failed.load(Ordering::Acquire) {
            q = self.writer.idle.wait(q).unwrap();
        }
    }

    fn close(&self) {
        self.writer.queue.lock().unwrap().closed = true;
        self.writer.wake.notify_all();
    }

    /// Stop the writer and wait (up to 2 s) for it to let go of the file,
    /// so a new buffer can create it again. Queued blocks are dropped: the
    /// file is scratch space that is deleted on close.
    pub fn shutdown(mut self) {
        self.close();
        let deadline = Instant::now() + Duration::from_secs(2);
        let mut q = self.writer.queue.lock().unwrap();
        while !q.exited {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                log::warn!("replay buffer: the disk writer is still busy; leaving it to finish");
                return;
            }
            q = self.writer.idle.wait_timeout(q, left).unwrap().0;
        }
        drop(q);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

impl Drop for DiskRing {
    /// Tells the writer to stop without waiting for it: this can run on a
    /// capture thread (moving to RAM after an error), which must not block.
    fn drop(&mut self) {
        self.close();
    }
}

fn write_loop(store: &dyn Store, w: &Writer, block: usize, stats: &WriteStats) {
    let capacity = store.capacity();
    loop {
        let next = {
            let mut q = w.queue.lock().unwrap();
            loop {
                if q.closed {
                    break None;
                }
                if let Some((n, buf)) = q.blocks.front() {
                    break Some((*n, buf.clone()));
                }
                w.idle.notify_all();
                q = w.wake.wait(q).unwrap();
            }
        };
        let Some((n, buf)) = next else { break };
        let start = n * block as u64;
        w.writing_end.fetch_max(start + block as u64, Ordering::AcqRel);
        if let Err(e) = store.write_at(start % capacity, &buf) {
            w.fail(format!("writing the buffer file failed: {e}"));
            break;
        }
        stats.add(block as u64);
        let mut q = w.queue.lock().unwrap();
        drop(q.blocks.pop_front());
        // Ours is the last reference unless a save still holds the block.
        if let Ok(b) = Arc::try_unwrap(buf)
            && q.spare.len() < SPARE_BLOCKS
        {
            q.spare.push(b);
        }
    }
    w.queue.lock().unwrap().exited = true;
    w.idle.notify_all();
}

/// Where a clip taken with `DiskRing::clip` ended, so that taking it again
/// (`DiskRing::clip_until`) ends there too. Exact for every stream: each
/// packet's payload starts at the stream position the ring had reached
/// when it was pushed, which only grows, so every packet pushed after the
/// clip was taken starts at or after `head`, and `clip_until` keeps only
/// those starting before it. (A packet with an empty payload pushed last
/// before the clip was taken starts at `head` too, so it is left out as
/// well; it holds no picture or sound.)
#[derive(Clone)]
pub struct ClipEnd {
    /// The ring the clip came from (its writer is its own).
    writer: Arc<Writer>,
    /// The stream position the next packet was to start at.
    head: u64,
    /// The index's newest end then, which places the clip's start.
    newest_end: i64,
}

/// A clip's packets, located. `write_mp4` streams it into an MP4 with
/// only a few blocks in RAM at a time; `read` fetches every payload.
pub struct DiskClip {
    entries: Vec<DiskEntry>,
    /// Where the ring stood when the clip was first taken.
    end: ClipEnd,
    staging_block: u64,
    /// The staging block's filled part, if the clip needs any of it.
    staging: Option<Vec<u8>>,
    pending: Vec<(u64, Arc<AlignedBuf>)>,
    store: Arc<dyn Store>,
    writer: Arc<Writer>,
    block: usize,
    capacity: u64,
}

/// Blocks a `ClipReader` keeps read from the file: 8 MiB at the default
/// block size. An MP4 interleaves tracks by time, and audio reaches the
/// buffer ~150-350 ms after the video of the same moment, so a save reads
/// two places a few MB apart, both moving forward; this holds both.
pub const CACHE_BLOCKS: usize = 8;
/// What the cache may grow to (32 MiB) if it finds itself reading a block
/// it already dropped: a very high bitrate puts the two read positions
/// further apart.
pub const MAX_CACHE_BLOCKS: usize = 32;

impl DiskClip {
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// The clip's index entries, in the order the ring returned them.
    pub fn entries(&self) -> &[DiskEntry] {
        &self.entries
    }

    /// Where the clip ended, to take it again with `DiskRing::clip_until`.
    pub fn end(&self) -> ClipEnd {
        self.end.clone()
    }

    /// A reader for the payloads, in any order.
    pub fn reader(&self) -> ClipReader<'_> {
        ClipReader { clip: self, cache: Vec::new(), cap: CACHE_BLOCKS, dropped: VecDeque::new(), peak: 0 }
    }

    /// Writes the clip as an MP4, streaming each payload from RAM or the
    /// file as `mdat` needs it. A read that races an overwrite fails with
    /// `ReadError::Overwritten` (in the `anyhow` error) as soon as it is
    /// seen; the output is then incomplete and the clip must be taken
    /// again. `times` go into the MP4 (see `mux::write_mp4_from`).
    pub fn write_mp4<W: io::Write>(
        &self,
        out: &mut W,
        video: &crate::media::VideoParams,
        audio: &[(u8, crate::media::AudioParams)],
        times: crate::mux::MovieTimes,
    ) -> anyhow::Result<()> {
        let mut reader = self.reader();
        crate::mux::write_mp4_from(out, video, audio, &self.entries, times, |e, w| reader.copy(e, w))
    }

    /// The clip's packets with their payloads, in the order the ring
    /// returned them. This holds the whole clip in RAM; saving uses
    /// `write_mp4`, which doesn't.
    pub fn read(&self) -> Result<Vec<Packet>, ReadError> {
        let mut reader = self.reader();
        let mut out = Vec::with_capacity(self.entries.len());
        for e in &self.entries {
            let mut data = Vec::with_capacity(e.len as usize);
            reader.each_part(e, |part| data.extend_from_slice(part))?;
            out.push(Packet { stream: e.stream, pts: e.pts, duration: e.duration, keyframe: e.keyframe, data: data.into() });
        }
        Ok(out)
    }
}

/// Reads a clip's payloads through a small cache of whole blocks. `mdat`
/// order reads the file at two positions that both only move forward (the
/// video, and the audio of the same moment a little further on), so when
/// the cache is full the block furthest back goes: everything before the
/// slower position is done with. Every block read from the file is checked
/// against the writer as soon as it is read, so an overwrite is caught
/// before its bytes are used. An I/O error also marks the ring failed, so
/// the next packet moves the buffer to RAM.
pub struct ClipReader<'a> {
    clip: &'a DiskClip,
    /// (block number, contents).
    cache: Vec<(u64, AlignedBuf)>,
    cap: usize,
    /// The most recently dropped block numbers, to notice re-reads.
    dropped: VecDeque<u64>,
    /// The most blocks ever cached at once.
    peak: usize,
}

impl ClipReader<'_> {
    /// Writes one entry's payload to `out`. Read errors are `ReadError`s;
    /// write errors are plain I/O errors.
    pub fn copy(&mut self, e: &DiskEntry, out: &mut dyn io::Write) -> anyhow::Result<()> {
        let mut written = Ok(());
        self.each_part(e, |part| {
            if written.is_ok() {
                written = out.write_all(part);
            }
        })?;
        Ok(written?)
    }

    /// Bytes of file blocks held, at most, so far.
    pub fn peak_cached_bytes(&self) -> usize {
        self.peak * self.clip.block
    }

    /// Calls `f` with the payload's bytes, in order, a block's worth at most
    /// at a time.
    fn each_part(&mut self, e: &DiskEntry, mut f: impl FnMut(&[u8])) -> Result<(), ReadError> {
        let block = self.clip.block as u64;
        let (start, end) = (e.pos, e.pos + e.len as u64);
        let mut at = start;
        while at < end {
            let b = at / block;
            let hi = end.min((b + 1) * block);
            let bytes = self.block(b)?;
            let (lo, hi) = ((at - b * block) as usize, (hi - b * block) as usize);
            let Some(part) = bytes.get(lo..hi) else {
                // Only the staging block can be short, and the index never
                // points past what it holds.
                return Err(ReadError::Io(io::Error::other("the clip index points past the staged data")));
            };
            f(part);
            at = b * block + hi as u64;
        }
        Ok(())
    }

    /// The bytes of block `b`, from RAM if it isn't on disk yet.
    fn block(&mut self, b: u64) -> Result<&[u8], ReadError> {
        let c = self.clip;
        if b == c.staging_block {
            return Ok(c.staging.as_deref().unwrap_or(&[]));
        }
        if let Some((_, buf)) = c.pending.iter().find(|(n, _)| *n == b) {
            return Ok(buf);
        }
        let i = match self.cache.iter().position(|(n, _)| *n == b) {
            Some(i) => i,
            None => self.load(b).inspect_err(|e| {
                if let ReadError::Io(err) = e {
                    c.writer.fail(format!("reading the buffer file failed: {err}"));
                }
            })?,
        };
        Ok(&self.cache[i].1)
    }

    /// Reads block `b` from the file into the cache; returns its slot.
    fn load(&mut self, b: u64) -> Result<usize, ReadError> {
        let c = self.clip;
        if self.dropped.contains(&b) && self.cap < MAX_CACHE_BLOCKS {
            // Read twice: the two read positions are further apart than
            // the cache holds.
            self.cap += 1;
        }
        let mut buf = if self.cache.len() < self.cap {
            AlignedBuf::zeroed(c.block, c.store.align())
        } else {
            let oldest = (0..self.cache.len()).min_by_key(|&i| self.cache[i].0).expect("a full cache");
            let (n, buf) = self.cache.swap_remove(oldest);
            self.dropped.push_back(n);
            if self.dropped.len() > MAX_CACHE_BLOCKS {
                self.dropped.pop_front();
            }
            buf
        };
        c.store.read_at(b * c.block as u64 % c.capacity, &mut buf).map_err(ReadError::Io)?;
        // Block b was intact if the write that replaces it (block b plus a
        // file's worth) hadn't started by the time the read finished.
        let replaced_by_end = b * c.block as u64 + c.capacity + c.block as u64;
        if c.writer.writing_end.load(Ordering::Acquire) >= replaced_by_end {
            return Err(ReadError::Overwritten);
        }
        self.cache.push((b, buf));
        self.peak = self.peak.max(self.cache.len());
        Ok(self.cache.len() - 1)
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::media::{AudioParams, HNS_PER_SECOND, VideoCodec, VideoParams};
    use crate::mux::CodecConfig;

    pub const FRAME: i64 = HNS_PER_SECOND / 120;
    pub const AAC: i64 = 1024 * HNS_PER_SECOND / 48_000;

    /// A `Store` in a `Vec`, with switches to stall or fail the writer.
    pub struct MemStore {
        pub data: Mutex<Vec<u8>>,
        pub align: usize,
        /// While true, writes wait.
        pub stall: Mutex<bool>,
        pub unstall: Condvar,
        pub fail_writes: AtomicBool,
        pub fail_reads: AtomicBool,
        pub writes: AtomicU64,
        /// Reads, the bytes they asked for, and the most any one asked for.
        pub reads: AtomicU64,
        pub read_bytes: AtomicU64,
        pub max_read: AtomicU64,
        /// Runs once, at the start of the next read.
        pub on_read: Mutex<Option<Box<dyn FnOnce() + Send>>>,
    }

    impl MemStore {
        pub fn new(capacity: usize, align: usize) -> Arc<Self> {
            Arc::new(Self {
                data: Mutex::new(vec![0xEE; capacity]),
                align,
                stall: Mutex::new(false),
                unstall: Condvar::new(),
                fail_writes: AtomicBool::new(false),
                fail_reads: AtomicBool::new(false),
                writes: AtomicU64::new(0),
                reads: AtomicU64::new(0),
                read_bytes: AtomicU64::new(0),
                max_read: AtomicU64::new(0),
                on_read: Mutex::new(None),
            })
        }

        pub fn set_stall(&self, on: bool) {
            *self.stall.lock().unwrap() = on;
            self.unstall.notify_all();
        }
    }

    impl Store for MemStore {
        fn capacity(&self) -> u64 {
            self.data.lock().unwrap().len() as u64
        }
        fn align(&self) -> usize {
            self.align
        }
        fn write_at(&self, offset: u64, buf: &[u8]) -> io::Result<()> {
            let mut stall = self.stall.lock().unwrap();
            while *stall {
                stall = self.unstall.wait(stall).unwrap();
            }
            drop(stall);
            if self.fail_writes.load(Ordering::SeqCst) {
                return Err(io::Error::other("disk full"));
            }
            assert_eq!(offset % self.align as u64, 0, "unaligned write offset");
            assert_eq!(buf.len() % self.align, 0, "unaligned write length");
            assert_eq!(buf.as_ptr() as usize % self.align, 0, "unaligned write buffer");
            let o = offset as usize;
            self.data.lock().unwrap()[o..o + buf.len()].copy_from_slice(buf);
            self.writes.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }
        fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<()> {
            let hook = self.on_read.lock().unwrap().take();
            if let Some(hook) = hook {
                hook();
            }
            self.reads.fetch_add(1, Ordering::SeqCst);
            self.read_bytes.fetch_add(buf.len() as u64, Ordering::SeqCst);
            self.max_read.fetch_max(buf.len() as u64, Ordering::SeqCst);
            if self.fail_reads.load(Ordering::SeqCst) {
                return Err(io::Error::other("bad sector"));
            }
            assert_eq!(offset % self.align as u64, 0, "unaligned read offset");
            assert_eq!(buf.len() % self.align, 0, "unaligned read length");
            assert_eq!(buf.as_ptr() as usize % self.align, 0, "unaligned read buffer");
            let o = offset as usize;
            buf.copy_from_slice(&self.data.lock().unwrap()[o..o + buf.len()]);
            Ok(())
        }
    }

    pub fn stats() -> Arc<WriteStats> {
        Arc::new(WriteStats::new(|| 0))
    }

    /// Payload bytes unique to the packet, so a mix-up can't go unnoticed.
    fn payload(seed: i64, len: usize) -> Arc<[u8]> {
        (0..len).map(|i| (seed as usize).wrapping_mul(31).wrapping_add(i * 7) as u8).collect::<Vec<_>>().into()
    }

    pub fn video(i: i64, gop: i64, len: usize) -> Packet {
        Packet { stream: StreamId::Video, pts: i * FRAME, duration: FRAME, keyframe: i % gop == 0, data: payload(i, len) }
    }

    pub fn audio(track: u8, i: i64) -> Packet {
        Packet {
            stream: StreamId::Audio(track),
            pts: i * AAC,
            duration: AAC,
            keyframe: true,
            data: payload(1_000_000 + i * 4 + track as i64, 37 + (i as usize % 50)),
        }
    }

    /// `frames` of 120 fps video (sizes varying around `len`, keyframes 4x
    /// bigger) with two audio tracks interleaved, in arrival order.
    pub fn stream(frames: i64, gop: i64, len: usize) -> Vec<Packet> {
        lagged_stream(frames, gop, len, 0)
    }

    /// As `stream`, with audio arriving `lag` HNS after the video of the
    /// same moment, as live capture delivers it.
    pub fn lagged_stream(frames: i64, gop: i64, len: usize, lag: i64) -> Vec<Packet> {
        let mut out = Vec::new();
        let mut a = 0i64;
        for i in 0..frames {
            let size = if i % gop == 0 { 4 * len } else { len / 2 + (i as usize * 13) % len };
            out.push(video(i, gop, size));
            while a * AAC + lag <= i * FRAME {
                out.push(audio(0, a));
                out.push(audio(2, a));
                a += 1;
            }
        }
        out
    }

    fn same(a: &[Packet], b: &[Packet]) {
        assert_eq!(a.len(), b.len());
        for (x, y) in a.iter().zip(b) {
            assert_eq!((x.stream, x.pts, x.duration, x.keyframe), (y.stream, y.pts, y.duration, y.keyframe));
            assert!(x.data[..] == y.data[..], "payload differs at pts {}", x.pts);
        }
    }

    /// An AV1 sequence header from SVT-AV1 (320x180), enough for `av1C`:
    /// the muxer reads nothing else of the video, so the payloads can be
    /// anything.
    pub const SEQ_OBU: &[u8] = &[
        0x0a, 0x0e, 0x02, 0x00, 0x00, 0x0d, 0x21, 0xe7, 0xf6, 0x62, 0x57, 0xc8, 0x80, 0x80, 0x80, 0x82,
    ];

    pub fn video_params() -> VideoParams {
        VideoParams {
            codec: VideoCodec::Av1,
            width: 320,
            height: 180,
            fps: 120,
            config: CodecConfig::Av1 { seq_obu: SEQ_OBU.to_vec() },
        }
    }

    pub fn audio_tracks() -> Vec<(u8, AudioParams)> {
        [(0, "Mix"), (2, "Mic")]
            .into_iter()
            .map(|(i, name)| (i, AudioParams { sample_rate: 48_000, channels: 2, name: name.into() }))
            .collect()
    }

    /// When the tests' clips are saved.
    pub const SAVED: crate::mux::MovieTimes = crate::mux::MovieTimes::at(std::time::UNIX_EPOCH);

    /// The MP4 `write_mp4` makes from packets in RAM.
    pub fn ram_mp4(packets: &[Packet]) -> Vec<u8> {
        let mut out = Vec::new();
        let (video, audio) = (video_params(), audio_tracks());
        crate::mux::write_mp4(&mut out, &crate::mux::Clip { video: &video, audio: &audio, packets, times: SAVED })
            .unwrap();
        out
    }

    const BLK: usize = 4096;

    /// A queue long enough that a test pushing flat out never outruns the
    /// writer thread on a busy machine, except where a test stalls it.
    fn opts() -> DiskOptions {
        DiskOptions { block: BLK, queue_blocks: 4096 }
    }

    #[test]
    fn clip_matches_the_ram_ring_through_many_wraps() {
        // 64 blocks of file, ~10 s of stream: the file wraps many times.
        let store = MemStore::new(64 * BLK, 512);
        let dur = HNS_PER_SECOND;
        let mut disk = DiskRing::new(store.clone(), dur, opts(), stats()).unwrap();
        let mut ram: ReplayRing = ReplayRing::new(dur, usize::MAX);
        for (n, p) in stream(3600, 30, 300).into_iter().enumerate() {
            disk.push(&p).unwrap();
            ram.push(p);
            // Let the writer keep up, then compare clips along the way:
            // from staging, from queued blocks and from the file.
            if n % 97 == 0 {
                disk.wait_written();
            }
            if n % 211 == 0 {
                for want in [HNS_PER_SECOND / 4, HNS_PER_SECOND / 2, 10 * HNS_PER_SECOND] {
                    same(&disk.clip(want).read().unwrap(), &ram.snapshot(want));
                }
            }
        }
        assert!(store.writes.load(Ordering::SeqCst) > 3 * 64, "the file should have wrapped");
        assert_eq!(disk.span(), ram.span());
        assert_eq!(disk.bytes(), ram.bytes());
        disk.wait_written();
        same(&disk.clip(dur).read().unwrap(), &ram.snapshot(dur));
        disk.shutdown();
    }

    #[test]
    fn packets_bigger_than_a_block_round_trip() {
        // Keyframes of ~3.4 blocks and frames that straddle block edges,
        // as real 1440p keyframes are bigger than the 1 MiB block: each
        // spans several blocks, read back from staging, queue and file.
        // A 1 MiB file holds a second of this ~2.4 MB stream and wraps twice.
        let store = MemStore::new(256 * BLK, 512);
        let dur = HNS_PER_SECOND;
        let mut disk = DiskRing::new(store.clone(), dur, opts(), stats()).unwrap();
        let mut ram: ReplayRing = ReplayRing::new(dur, usize::MAX);
        let packets = stream(600, 30, 3500);
        assert!(packets.iter().any(|p| p.data.len() > 3 * BLK));
        for (n, p) in packets.into_iter().enumerate() {
            disk.push(&p).unwrap();
            ram.push(p);
            if n % 41 == 0 {
                disk.wait_written();
            }
            if n % 67 == 0 {
                same(&disk.clip(dur).read().unwrap(), &ram.snapshot(dur));
            }
        }
        assert!(store.writes.load(Ordering::SeqCst) > 2 * 256, "the file should have wrapped");
        disk.wait_written();
        same(&disk.clip(dur).read().unwrap(), &ram.snapshot(dur));
        disk.shutdown();
    }

    #[test]
    fn streamed_mp4_is_byte_identical_to_ram_and_holds_only_the_cache() {
        // ~2.5 MB of stream over a 256-block (1 MiB) file: it wraps twice,
        // and a 2 s clip is ~60 blocks, far more than the cache.
        let store = MemStore::new(256 * BLK, 512);
        let dur = 2 * HNS_PER_SECOND;
        let mut disk = DiskRing::new(store.clone(), dur, opts(), stats()).unwrap();
        let mut ram: ReplayRing = ReplayRing::new(dur, usize::MAX);
        let lag = HNS_PER_SECOND * 150 / 1000;
        let (video, audio) = (video_params(), audio_tracks());
        let mut checked = 0;
        for (n, p) in lagged_stream(2400, 120, 1000, lag).into_iter().enumerate() {
            disk.push(&p).unwrap();
            ram.push(p);
            if n % 701 != 700 {
                continue;
            }
            // Straight away (newest blocks staged or queued), then from the file.
            for wait in [false, true] {
                if wait {
                    disk.wait_written();
                }
                let want = ram_mp4(&ram.snapshot(dur));
                let clip = disk.clip(dur);
                let (reads, read_bytes) = (store.reads.load(Ordering::SeqCst), store.read_bytes.load(Ordering::SeqCst));
                let mut reader = clip.reader();
                let mut got = Vec::new();
                crate::mux::write_mp4_from(&mut got, &video, &audio, clip.entries(), SAVED, |e, w| reader.copy(e, w))
                    .unwrap();
                assert!(got == want, "differs at packet {n}");
                // Memory: only the cache, never the clip.
                let clip_bytes: u64 = clip.entries().iter().map(|e| e.len as u64).sum();
                assert!(reader.peak_cached_bytes() <= CACHE_BLOCKS * BLK, "{}", reader.peak_cached_bytes());
                assert!(clip_bytes > 4 * (CACHE_BLOCKS * BLK) as u64, "clip of {clip_bytes} too small to tell");
                // Whole blocks, each read once: no more blocks than the clip spans.
                assert_eq!(store.max_read.load(Ordering::SeqCst), BLK as u64);
                let spanned = clip_bytes.div_ceil(BLK as u64) + 2;
                let read = store.reads.load(Ordering::SeqCst) - reads;
                assert!(read <= spanned, "{read} block reads for a clip spanning {spanned}");
                assert_eq!(store.read_bytes.load(Ordering::SeqCst) - read_bytes, read * BLK as u64);
                checked += 1;
            }
        }
        assert!(checked >= 4);
        assert!(store.writes.load(Ordering::SeqCst) > 2 * 256, "the file should have wrapped");
        disk.shutdown();
    }

    #[test]
    fn the_cache_grows_when_audio_lags_further_than_it_holds() {
        // 1.5 s of lag puts the audio read position ~12 blocks ahead of the
        // video's: more than 8 blocks, so the cache grows instead of
        // reading blocks twice, but never past its cap.
        let store = MemStore::new(256 * BLK, 512);
        let dur = 4 * HNS_PER_SECOND;
        let mut disk = DiskRing::new(store.clone(), dur, opts(), stats()).unwrap();
        let mut ram: ReplayRing = ReplayRing::new(dur, usize::MAX);
        for p in lagged_stream(1200, 120, 300, 3 * HNS_PER_SECOND / 2) {
            disk.push(&p).unwrap();
            ram.push(p);
        }
        disk.wait_written();
        let clip = disk.clip(dur);
        let reads = store.reads.load(Ordering::SeqCst);
        let mut reader = clip.reader();
        let mut got = Vec::new();
        let (video, audio) = (video_params(), audio_tracks());
        crate::mux::write_mp4_from(&mut got, &video, &audio, clip.entries(), SAVED, |e, w| reader.copy(e, w)).unwrap();
        assert!(got == ram_mp4(&ram.snapshot(dur)));
        let peak = reader.peak_cached_bytes();
        assert!(peak > CACHE_BLOCKS * BLK && peak <= MAX_CACHE_BLOCKS * BLK, "{peak}");
        let clip_bytes: u64 = clip.entries().iter().map(|e| e.len as u64).sum();
        let spanned = clip_bytes.div_ceil(BLK as u64) + 2;
        let read = store.reads.load(Ordering::SeqCst) - reads;
        // A few re-reads while it grows, then none.
        assert!(read <= spanned + 2 * MAX_CACHE_BLOCKS as u64, "{read} block reads for {spanned}");
        disk.shutdown();
    }

    #[test]
    fn an_overwrite_mid_stream_stops_the_write() {
        let store = MemStore::new(16 * BLK, 512);
        let mut disk = DiskRing::new(store.clone(), 100 * HNS_PER_SECOND, opts(), stats()).unwrap();
        for p in stream(200, 30, 300) {
            disk.push(&p).unwrap();
        }
        disk.wait_written();
        let clip = disk.clip(100 * HNS_PER_SECOND);
        // Simulate the writer lapping the file while the save reads.
        let writer = disk.writer.clone();
        let capacity = disk.capacity();
        *store.on_read.lock().unwrap() = Some(Box::new(move || {
            writer.writing_end.fetch_max(4 * capacity, Ordering::AcqRel);
        }));
        let mut out = Vec::new();
        let e = clip.write_mp4(&mut out, &video_params(), &audio_tracks(), SAVED).unwrap_err();
        assert!(matches!(e.downcast_ref::<ReadError>(), Some(ReadError::Overwritten)), "{e:#}");
        // Stopped at the first block read from the file: only ftyp and moov
        // (and whatever came before) are out.
        let clip_bytes: usize = clip.entries().iter().map(|e| e.len as usize).sum();
        assert!(out.len() < clip_bytes, "{} of {clip_bytes}", out.len());
        disk.shutdown();
    }

    #[test]
    fn reads_queued_blocks_while_the_writer_is_stalled() {
        let store = MemStore::new(64 * BLK, 512);
        let mut disk = DiskRing::new(store.clone(), 10 * HNS_PER_SECOND, opts(), stats()).unwrap();
        let mut ram: ReplayRing = ReplayRing::new(10 * HNS_PER_SECOND, usize::MAX);
        store.set_stall(true);
        // About 5 blocks: all of it in the queue or staging, none on disk.
        for p in stream(60, 30, 300) {
            disk.push(&p).unwrap();
            ram.push(p);
        }
        assert_eq!(store.writes.load(Ordering::SeqCst), 0);
        same(&disk.clip(HNS_PER_SECOND).read().unwrap(), &ram.snapshot(HNS_PER_SECOND));
        store.set_stall(false);
        disk.wait_written();
        same(&disk.clip(HNS_PER_SECOND).read().unwrap(), &ram.snapshot(HNS_PER_SECOND));
    }

    #[test]
    fn a_full_queue_is_an_error_not_a_wait() {
        let store = MemStore::new(64 * BLK, 512);
        let opts = DiskOptions { block: BLK, queue_blocks: 8 };
        let mut disk = DiskRing::new(store.clone(), 10 * HNS_PER_SECOND, opts, stats()).unwrap();
        store.set_stall(true);
        let mut result = Ok(());
        for p in stream(2000, 30, 300) {
            result = disk.push(&p);
            if result.is_err() {
                break;
            }
        }
        assert!(matches!(result, Err(DiskError::Behind { .. })), "{result:?}");
        store.set_stall(false);
    }

    #[test]
    fn write_errors_surface_on_the_next_push() {
        let store = MemStore::new(64 * BLK, 512);
        let mut disk = DiskRing::new(store.clone(), 10 * HNS_PER_SECOND, opts(), stats()).unwrap();
        store.fail_writes.store(true, Ordering::SeqCst);
        let mut failed = None;
        for p in stream(600, 30, 300) {
            if let Err(e) = disk.push(&p) {
                failed = Some(e);
                break;
            }
            disk.wait_written();
        }
        let e = failed.expect("an error");
        assert!(e.to_string().contains("disk full"), "{e}");
        assert!(disk.failure().is_some());
    }

    #[test]
    fn overwrite_during_a_read_is_detected() {
        let store = MemStore::new(16 * BLK, 512);
        let mut disk = DiskRing::new(store.clone(), 100 * HNS_PER_SECOND, opts(), stats()).unwrap();
        let packets = stream(2000, 30, 300);
        let (early, late) = packets.split_at(200);
        for p in early {
            disk.push(p).unwrap();
            disk.wait_written();
        }
        let clip = disk.clip(100 * HNS_PER_SECOND);
        // Enough new data to overwrite the clip's blocks before it is read.
        for p in late {
            disk.push(p).unwrap();
            disk.wait_written();
        }
        assert!(matches!(clip.read(), Err(ReadError::Overwritten)));
        // A new snapshot reads fine: the floor evicted what was overwritten.
        let fresh = disk.clip(100 * HNS_PER_SECOND).read().unwrap();
        assert!(fresh.iter().find(|p| p.stream == StreamId::Video).unwrap().keyframe);
    }

    #[test]
    fn read_errors_mark_the_ring_failed() {
        let store = MemStore::new(64 * BLK, 512);
        let mut disk = DiskRing::new(store.clone(), 10 * HNS_PER_SECOND, opts(), stats()).unwrap();
        for p in stream(240, 30, 300) {
            disk.push(&p).unwrap();
        }
        disk.wait_written();
        store.fail_reads.store(true, Ordering::SeqCst);
        assert!(matches!(disk.clip(HNS_PER_SECOND).read(), Err(ReadError::Io(_))));
        assert!(matches!(disk.push(&video(0, 30, 10)), Err(DiskError::Failed(_))));
    }

    #[test]
    fn index_never_points_at_overwritten_data() {
        // A tiny file and a long duration: the floor, not time, evicts.
        let store = MemStore::new(8 * BLK, 512);
        let mut disk = DiskRing::new(store.clone(), 1000 * HNS_PER_SECOND, opts(), stats()).unwrap();
        for p in stream(3000, 30, 200) {
            disk.push(&p).unwrap();
            disk.wait_written();
            let floor = ((disk.staging_block + 1) * BLK as u64).saturating_sub(disk.capacity());
            let clip = disk.clip(1000 * HNS_PER_SECOND);
            assert!(clip.entries.iter().all(|e| e.pos >= floor));
            if let Some(first) = clip.entries.iter().find(|e| e.stream == StreamId::Video) {
                assert!(first.keyframe);
            }
        }
        let packets = disk.clip(1000 * HNS_PER_SECOND).read().unwrap();
        assert!(!packets.is_empty() && packets.iter().find(|p| p.stream == StreamId::Video).unwrap().keyframe);
    }

    #[test]
    fn counts_bytes_written_per_day() {
        use std::sync::atomic::AtomicI64;
        static DAY: AtomicI64 = AtomicI64::new(1);
        let stats = Arc::new(WriteStats::new(|| DAY.load(Ordering::SeqCst)));
        let store = MemStore::new(64 * BLK, 512);
        let mut disk = DiskRing::new(store.clone(), 10 * HNS_PER_SECOND, opts(), stats.clone()).unwrap();
        for p in stream(120, 30, 300) {
            disk.push(&p).unwrap();
        }
        disk.wait_written();
        let written = store.writes.load(Ordering::SeqCst) * BLK as u64;
        assert!(written > 0);
        assert_eq!((stats.session(), stats.today()), (written, written));
        // Midnight: today starts again at zero, the session total doesn't.
        DAY.store(2, Ordering::SeqCst);
        assert_eq!((stats.session(), stats.today()), (written, 0));
        stats.add(BLK as u64);
        assert_eq!((stats.session(), stats.today()), (written + BLK as u64, BLK as u64));
    }

    #[test]
    fn rejects_bad_layouts() {
        let s = stats();
        assert!(DiskRing::new(MemStore::new(64 * BLK, 512), 1, DiskOptions { block: 1000, queue_blocks: 4 }, s.clone()).is_err());
        assert!(DiskRing::new(MemStore::new(4 * BLK, 512), 1, opts(), s.clone()).is_err());
        assert!(DiskRing::new(MemStore::new(64 * BLK + 1, 512), 1, opts(), s.clone()).is_err());
        assert!(DiskRing::new(MemStore::new(64 * BLK, 8192), 1, opts(), s).is_err());
    }

    #[test]
    fn free_space_floor() {
        const GB: u64 = 1_000_000_000;
        // 1 TB drive: keep 100 GB (10%); 500 GB drive: keep 50 GB; small
        // drives keep 20 GB.
        assert!(check_free_space(3 * GB, 200 * GB, 1000 * GB).is_ok());
        assert!(check_free_space(3 * GB, 102 * GB, 1000 * GB).is_err());
        assert!(check_free_space(3 * GB, 53 * GB, 500 * GB).is_ok());
        assert!(check_free_space(3 * GB, 52 * GB, 500 * GB).is_err());
        assert!(check_free_space(3 * GB, 23 * GB, 120 * GB).is_ok());
        let e = check_free_space(3 * GB, 22 * GB, 120 * GB).unwrap_err();
        assert!(e.contains("19.0 GB free") && e.contains("20.0 GB"), "{e}");
        assert!(check_free_space(30 * GB, 10 * GB, 120 * GB).is_err());
    }

    #[test]
    fn file_size_is_whole_blocks() {
        assert_eq!(file_bytes(2764, BLOCK) % BLOCK as u64, 0);
        assert!(file_bytes(2764, BLOCK) >= 2_764_000_000);
        assert!(file_bytes(2764, BLOCK) < 2_764_000_000 + BLOCK as u64);
    }

    #[test]
    fn file_store_round_trip() {
        let path = std::env::temp_dir().join(format!("reverie-filestore-{}", std::process::id()));
        let capacity = 16 * BLK as u64;
        let w = std::fs::OpenOptions::new().read(true).write(true).create(true).truncate(true).open(&path).unwrap();
        let r = File::open(&path).unwrap();
        let store = Arc::new(FileStore::new(w, r, capacity, 4096));
        let mut disk = DiskRing::new(store, 10 * HNS_PER_SECOND, opts(), stats()).unwrap();
        let mut ram: ReplayRing = ReplayRing::new(10 * HNS_PER_SECOND, usize::MAX);
        for p in stream(300, 30, 100) {
            disk.push(&p).unwrap();
            ram.push(p);
        }
        disk.wait_written();
        same(&disk.clip(HNS_PER_SECOND).read().unwrap(), &ram.snapshot(HNS_PER_SECOND));
        disk.shutdown();
        let _ = std::fs::remove_file(&path);
    }
}
