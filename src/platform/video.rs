//! The video thread: paces output at a constant frame rate, copies the
//! newest captured image into an encoder input texture (GPU to GPU), encodes
//! it with NVENC, and pushes packets into the replay buffer.
//!
//! Constant frame rate output: if the screen didn't change since the last
//! tick, the previous image is encoded again (NVENC makes that nearly free),
//! so clips play smoothly in every editor.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{SyncSender, TrySendError};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE_UNKNOWN, D3D_FEATURE_LEVEL_11_0};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_SDK_VERSION, D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext,
    ID3D11Multithread,
};
use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, IDXGIAdapter1, IDXGIFactory1};
use windows::Win32::System::Threading::{
    CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, CreateWaitableTimerExW, INFINITE, SetWaitableTimer,
    TIMER_ALL_ACCESS, WaitForSingleObject,
};
use windows::Win32::System::WinRT::{RO_INIT_MULTITHREADED, RoInitialize};
use windows::core::Interface;

use super::capture::{Capture, Frame, Recovery, device_name, monitor};
use super::clock::now_hns;
use super::nvenc::{EncodedPacket, Encoder, EncoderSettings};
use super::thumbs::Thumbnailer;
use crate::config::Config;
use crate::frame_wait::FrameWait;
use crate::health::{Counter, Health};
use crate::read_phase::ReadPhase;
use crate::thrift::{Buffers, Thrift};
use crate::holds::{Drain, Feed, HoldTracker};
use crate::media::{HNS_PER_SECOND, Packet, StreamId, TickSpan, VideoParams};
use crate::replay::ReplayBuffer;

/// How many packets a recording's writer may fall behind before the
/// recording ends: about 45 s at 120 fps with five audio tracks.
pub const TAP_QUEUE: usize = 16_384;

struct RecordingTap {
    sender: SyncSender<Packet>,
    first_frame: Option<i64>,
    end: Option<i64>,
    closed_gop: bool,
}

pub struct Shared {
    /// The replay buffer, in RAM or on the SSD.
    pub ring: Mutex<ReplayBuffer>,
    /// Parameters of the video currently in the ring, codec configuration
    /// included: None from an encoder's start until its first key frame.
    /// Cleared with the ring locked (lock order: ring, then video), and set
    /// before the packets that brought the config are pushed, so the
    /// parameters read while a clip snapshot holds the ring lock match the
    /// snapshot's packets.
    pub video: Mutex<Option<VideoParams>>,
    pub stop: AtomicBool,
    /// While a full recording runs, every packet is also sent here. The
    /// queue is bounded (`TAP_QUEUE`): a writer that falls that far behind
    /// ends the recording rather than filling RAM.
    tap: Mutex<Option<RecordingTap>>,
    /// Why the capture side ended the recording, if it did.
    tap_ended: Mutex<Option<&'static str>>,
    /// Write a thumbnail of the next frame to this path.
    pub thumbnail: Mutex<Option<PathBuf>>,
    /// Counters and problems, for the health line and the tray icon.
    pub health: Health,
    /// Why ticks found no new frame: diagnostics only (`crate::holds`).
    holds: Mutex<HoldTracker>,
    /// Whether the encoder may read captured frames where they are: not any
    /// more once that failed, however often the pipeline restarts.
    may_lend: AtomicBool,
}

impl Shared {
    /// Shared state for an engine recording at `fps`.
    pub fn new(ring: ReplayBuffer, fps: u32) -> Self {
        Self {
            ring: Mutex::new(ring),
            video: Mutex::new(None),
            stop: AtomicBool::new(false),
            tap: Mutex::new(None),
            tap_ended: Mutex::new(None),
            thumbnail: Mutex::new(None),
            health: Health::default(),
            holds: Mutex::new(HoldTracker::new(fps)),
            may_lend: AtomicBool::new(true),
        }
    }

    /// The held-frame tracker, for reports. It only counts, so a lock
    /// poisoned by a panicking thread is still fine to use. The video thread
    /// never takes this lock in a way that waits (see `holds::Feed`), so it
    /// is held only to copy what a report needs: private, so that the two
    /// methods below are the only ways in.
    fn holds(&self) -> std::sync::MutexGuard<'_, HoldTracker> {
        self.holds.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// The held-frame running totals, for the once-a-minute line.
    pub fn held_frame_totals(&self) -> crate::holds::Stats {
        self.holds().totals()
    }

    /// Logs why frames in `what` (a saved clip or recording spanning `span`)
    /// were held. The tracker is copied under its lock and the report worked
    /// out after it (the video thread never waits for it either way; see
    /// `holds::Feed`).
    pub fn log_held_frames(&self, what: &str, span: TickSpan) {
        let tracker = self.holds().clone();
        for line in tracker.span_report(what, span) {
            log::info!("{line}");
        }
    }

    /// The recording tap. A writer can only ever be set or taken here, so
    /// a lock poisoned by a panicking thread is still safe to use, and
    /// stopping a crashed engine must not panic.
    fn tap(&self) -> std::sync::MutexGuard<'_, Option<RecordingTap>> {
        self.tap.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    pub fn recording(&self) -> bool {
        self.tap().is_some()
    }

    pub fn set_tap(&self, tx: SyncSender<Packet>) {
        *self.tap_ended.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = None;
        *self.tap() = Some(RecordingTap { sender: tx, first_frame: None, end: None, closed_gop: false });
    }

    fn begin_recording_frame(&self, tick: i64) -> bool {
        let mut guard = self.tap();
        let Some(tap) = guard.as_mut() else { return false };
        if tap.first_frame.is_none() {
            tap.first_frame = Some(tick);
            return true;
        }
        if !tap.closed_gop && tap.end.is_some_and(|end| tick >= end) {
            tap.closed_gop = true;
            return true;
        }
        false
    }

    /// Ends the running recording at tick `end`. Returns its first frame's
    /// tick (its time 0) when it has one and so gets that end; a recording
    /// without a frame yet is ended at once.
    pub fn finish_tap(&self, end: i64) -> Option<i64> {
        let mut guard = self.tap();
        let tap = guard.as_mut()?;
        let first = tap.first_frame;
        match first {
            Some(_) => tap.end = Some(end),
            None => *guard = None,
        }
        first
    }

    /// Ends the recording, if one runs: dropping the sender ends its
    /// writer's loop. Returns whether one ran.
    pub fn take_tap(&self) -> bool {
        self.tap().take().is_some()
    }

    /// Ends the recording from the capture side, saying why (for the
    /// user). Returns whether one ran.
    pub fn end_tap(&self, why: &'static str) -> bool {
        let ended = self.take_tap();
        if ended {
            *self.tap_ended.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(why);
        }
        ended
    }

    /// Why the capture side ended the last recording, if it did.
    pub fn tap_end_reason(&self) -> Option<&'static str> {
        *self.tap_ended.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    pub fn paused(&self) -> bool {
        self.ring.lock().unwrap_or_else(std::sync::PoisonError::into_inner).paused()
    }

    pub fn set_paused(&self, paused: bool) {
        let mut ring = self.ring.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if paused {
            ring.pause();
        } else {
            ring.resume();
        }
    }

    /// Whether capture should run at all (buffer on, or a recording going).
    pub fn active(&self) -> bool {
        !self.paused() || self.recording()
    }

    /// Route an encoded packet to the replay ring and any recording.
    pub fn push(&self, packet: Packet) {
        self.push_to(packet, true, true);
    }

    /// Route an encoded packet to the replay ring (unless paused) if
    /// `to_ring`, and to the recording (if one runs) if `to_tap`. Audio
    /// streams go only where their layouts put them: the clip layout's to
    /// the ring, the recording layout's to the recording.
    pub fn push_to(&self, packet: Packet, to_ring: bool, to_tap: bool) {
        // Every encoded video packet passes here once (to the ring, a
        // recording, or both), so this is the encoded bitrate.
        if packet.stream == StreamId::Video {
            self.health.add(Counter::VideoBytes, packet.data.len() as u64);
        }
        if to_tap {
            let mut tap = self.tap();
            let end = tap.as_ref().and_then(|target| target.end);
            if packet.stream == StreamId::Video && end.is_some_and(|end| packet.pts >= end) {
                *tap = None;
            }
            let destination = tap.as_ref().filter(|target| {
                target.first_frame.is_some_and(|start| packet.pts >= start)
                    && end.is_none_or(|end| packet.pts < end)
            });
            match destination.map(|target| target.sender.try_send(packet.clone())) {
                // The writer stopped (a write error, or the drive is nearly
                // full) and says why itself.
                Some(Err(TrySendError::Disconnected(_))) => *tap = None,
                Some(Err(TrySendError::Full(_))) => {
                    *tap = None;
                    log::error!("recording: the writer fell {TAP_QUEUE} packets behind; ending the recording");
                    *self.tap_ended.lock().unwrap_or_else(std::sync::PoisonError::into_inner) =
                        Some("The drive couldn't keep up with the recording");
                }
                _ => {}
            }
        }
        if to_ring {
            self.ring.lock().unwrap().push(packet);
        }
    }
}

/// Find the NVIDIA adapter (vendor 0x10DE) so NVENC is available on the
/// device we create.
fn nvidia_adapter() -> Result<IDXGIAdapter1> {
    let (adapter, name) = find_nvidia()?;
    log::info!("GPU: {name}");
    Ok(adapter)
}

/// The NVIDIA GPU's name, as `nvidia_adapter` finds it, for feedback
/// reports. Only lists the adapters; nothing is created on the GPU.
pub(super) fn gpu_name() -> Option<String> {
    find_nvidia().ok().map(|(_, name)| name)
}

fn find_nvidia() -> Result<(IDXGIAdapter1, String)> {
    let factory: IDXGIFactory1 = unsafe { CreateDXGIFactory1() }?;
    let mut i = 0;
    while let Ok(adapter) = unsafe { factory.EnumAdapters1(i) } {
        let desc = unsafe { adapter.GetDesc1() }?;
        if desc.VendorId == 0x10DE {
            let name = String::from_utf16_lossy(&desc.Description).trim_end_matches('\0').to_string();
            return Ok((adapter, name));
        }
        i += 1;
    }
    bail!("no NVIDIA GPU found")
}

pub(super) fn create_device() -> Result<(ID3D11Device, ID3D11DeviceContext)> {
    let adapter = nvidia_adapter()?;
    let mut device = None;
    let mut context = None;
    unsafe {
        D3D11CreateDevice(
            &adapter,
            D3D_DRIVER_TYPE_UNKNOWN,
            Default::default(),
            D3D11_CREATE_DEVICE_BGRA_SUPPORT,
            Some(&[D3D_FEATURE_LEVEL_11_0]),
            D3D11_SDK_VERSION,
            Some(&mut device),
            None,
            Some(&mut context),
        )
    }
    .context("creating D3D11 device")?;
    let device = device.context("no device")?;
    let context = context.context("no context")?;
    // The capture frame pool uses the device from its own threads.
    let mt: ID3D11Multithread = context.cast()?;
    unsafe {
        let _ = mt.SetMultithreadProtected(true);
    }
    Ok((device, context))
}

/// Sleeps precisely until absolute QPC times (HNS).
struct Pacer(HANDLE);

impl Pacer {
    fn new() -> Result<Self> {
        let h = unsafe { CreateWaitableTimerExW(None, None, CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, TIMER_ALL_ACCESS.0) }
            .context("creating high-resolution timer")?;
        Ok(Self(h))
    }

    fn sleep_until(&self, hns: i64) {
        let wait = hns - now_hns();
        if wait <= 0 {
            return;
        }
        let due = -wait; // negative = relative, in 100 ns units
        unsafe {
            if SetWaitableTimer(self.0, &due, 0, None, None, false).is_ok() {
                WaitForSingleObject(self.0, INFINITE);
            } else {
                std::thread::sleep(Duration::from_nanos(wait as u64 * 100));
            }
        }
    }
}

impl Drop for Pacer {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

/// Reads the capture pool for the tick due to read it at `due`. If it finds
/// nothing while something keeps video, the tick may wait for a frame
/// (`FrameWait`): it looks again when the `Wait` says, and stops early when
/// the pipeline is stopping, the monitor has gone, or the timer woke too far
/// past the deadline (what is in the pool by then is the next tick's).
/// Records the tick in `frame_wait`, and returns the frame if one came, when
/// the pool was last read (or when the timer woke too late to read it again,
/// so that a stalled loop shows as late), and what the tick took, for
/// `crate::holds`. A wait cut short by stopping or a lost monitor is not
/// counted as a wait.
///
/// The budget: the wait's deadline is half a frame interval after `due`,
/// itself at most a quarter of one after the tick (`crate::read_phase`),
/// and the rest of the tick (reading back and submitting to the encoder)
/// takes under a millisecond; NVENC lock waits in the log stay under 0.5 ms.
/// A frame submitted after a wait gives the encoder that much less before it
/// is read back: on the fast AV1 path, five intervals less half; on the
/// B-frame path, read back at the next tick, a group not done by then makes
/// that readback wait for the rest.
fn read_pool(
    capture: &mut Capture,
    pacer: &Pacer,
    shared: &Shared,
    frame_wait: &mut FrameWait,
    due: i64,
) -> Result<(Option<Frame>, i64, Drain)> {
    let mut latest = capture.take()?;
    let mut read_at = now_hns();
    // `active` takes the ring's lock, and only a tick that found nothing
    // asks. The wait is judged from the time after that, so a lock held for
    // long leaves less of it, or none.
    let wait = if latest.is_none() && shared.active() { frame_wait.start(due, now_hns()) } else { None };
    let mut waited = wait.is_some();
    if let Some(wait) = wait {
        while latest.is_none()
            && let Some(look) = wait.next_look(read_at)
        {
            pacer.sleep_until(look);
            if shared.stop.load(Ordering::Relaxed) || capture.is_closed() {
                waited = false;
                break;
            }
            let woke = now_hns();
            if !wait.in_time(woke) {
                read_at = woke;
                break;
            }
            latest = capture.take()?;
            read_at = now_hns();
        }
    }
    let drain = Drain { waited, ..latest.as_ref().map_or(Drain::NONE, |f| f.drain) };
    frame_wait.record(drain.frames, waited, drain.one_buffer);
    Ok((latest, read_at, drain))
}

/// The video thread. `max_mbps` is the ceiling, resolved from the settings
/// when capture started (`Config::max_mbps`): the replay buffer was sized
/// for it, so every encoder this capture starts keeps to it, whatever size
/// the monitor turns out to be. If Auto would want another number for the
/// frames that arrive, the app restarts capture (`Running::drifted`).
pub fn run(cfg: Config, shared: Arc<Shared>, max_mbps: u32) {
    unsafe {
        let _ = RoInitialize(RO_INIT_MULTITHREADED);
    }
    // Restart the whole pipeline on any failure (device lost, driver update,
    // monitor unplugged or powered off), with a short backoff.
    let mut failures = 0u32;
    while !shared.stop.load(Ordering::Relaxed) {
        let started = std::time::Instant::now();
        let Err(e) = run_once(&cfg, &shared, max_mbps) else { continue };
        let error = format!("{e:#}");
        shared.health.bump(Counter::PipelineRestarts);
        shared.health.set_capture_error(Some(error.clone()));
        // A pipeline that ran a while before failing starts a new streak.
        if started.elapsed() > Duration::from_secs(60) {
            failures = 0;
        }
        failures += 1;
        // A monitor that stays off fails every 2 s: log the first few, then
        // one in 30 (about a minute apart).
        if failures <= 3 || failures.is_multiple_of(30) {
            log::error!("video pipeline stopped (attempt {failures}): {error}");
        }
        // The restarted encoder may differ, so a recording can't continue.
        if shared.end_tap("Capture restarted") {
            log::warn!("recording ended because capture restarted");
        }
        std::thread::sleep(Duration::from_secs(2));
    }
}

fn run_once(cfg: &Config, shared: &Shared, max_mbps: u32) -> Result<()> {
    let (device, context) = create_device()?;
    let mut capture = Capture::new(&device, monitor(cfg.video.monitor), 0)?;
    let pacer = Pacer::new()?;
    let fps = cfg.video.fps;
    let frame = HNS_PER_SECOND / fps as i64;

    let mut encoder: Option<Encoder> = None;
    let mut thumbs = Thumbnailer::default();
    let mut sink = VideoSink::new(shared, fps);
    let mut next_tick = now_hns();
    let mut had_error = shared.health.capture_error().is_some();
    let mut ticks: u64 = 0;
    // Diagnostics only: feeds `crate::holds` without ever waiting for it
    // while ticking; when this pipeline ends it applies what is queued and
    // ends the tracker's run.
    let mut holds = Feed::new(&shared.holds);
    let mut frame_wait = FrameWait::new(fps);
    let mut read_phase = ReadPhase::new(capture.refresh_hz(), fps);
    let mut thrift = Thrift::new(fps);
    let mut recovery = Recovery::default();

    while !shared.stop.load(Ordering::Relaxed) {
        let due = next_tick + read_phase.offset();
        pacer.sleep_until(due);
        let tick = next_tick;
        next_tick += frame;
        let health = &shared.health;
        health.bump(Counter::Ticks);
        let now = now_hns();
        if now > next_tick {
            health.bump(Counter::LateTicks);
        }
        // Fell far behind (system stall): skip ahead rather than burst.
        if now > next_tick + 4 * frame {
            next_tick = now + frame;
            health.bump(Counter::Skips);
        }
        if capture.is_closed() {
            bail!("the captured monitor went away (powered off, unplugged or changed mode)");
        }
        // Every 2 s: the setting names a monitor by position (0 = primary).
        // If that is now another monitor (the recorded one came back after
        // another stood in as primary), capture the right one again.
        ticks += 1;
        if ticks.is_multiple_of(2 * fps as u64) {
            // A GPU reset (driver crash or update) can leave capture
            // handing over nothing while NVENC carries on with the old image.
            if let Err(e) = unsafe { device.GetDeviceRemovedReason() } {
                bail!("the GPU was reset ({e})");
            }
            let wanted = device_name(monitor(cfg.video.monitor));
            if wanted.is_some() && wanted.as_deref() != capture.device() {
                bail!(
                    "the monitor to record is now {} (was {})",
                    wanted.unwrap_or_default(),
                    capture.device().unwrap_or("unknown")
                );
            }
        }

        // `read_at` and `drain` are diagnostics only, for `crate::holds`, fed
        // below once `prepare_input` has decided whether anything is kept.
        let (latest, read_at, drain) = read_pool(&mut capture, &pacer, shared, &mut frame_wait, due)?;
        // Only while the encoder keeps frames, and something keeps video:
        // a tick that waited found nothing at first. Before this tick's frame
        // is encoded, so a stutter has both buffers free from here on.
        let buffers = thrift.record(if drain.waited { 0 } else { drain.frames });
        let buffers = if sink.lending && shared.active() { buffers } else { Buffers::Both };
        capture.leave_free(buffers);
        read_phase.record(drain.oldest, buffers != Buffers::Both);
        if had_error && latest.is_some() {
            // Frames are coming in again after a restart.
            had_error = false;
            health.set_capture_error(None);
        }
        // Only the encoder gets the still picture. Timing and holds go by
        // what the main pool delivered, including on the tick it arrives.
        let latest = if shared.stop.load(Ordering::Relaxed) {
            latest
        } else {
            latest.or(recovery.tick(&device, &capture, drain))
        };
        thumbs.poll(&context);
        if let Some(f) = &latest {
            let needs_new = encoder.as_ref().is_none_or(|e| e.size() != (f.width & !1, f.height & !1));
            if needs_new {
                // New or changed resolution: start a fresh encoder and clear
                // the buffer (one clip can't mix resolutions).
                sink.retire_encoder(encoder.take());
                let settings = EncoderSettings {
                    codec: cfg.codec()?,
                    width: f.width & !1,
                    height: f.height & !1,
                    fps,
                    bitrate_bps: max_mbps * 1_000_000,
                    rate_control: cfg.rate_control(max_mbps)?,
                    gop: fps, // a keyframe every second
                };
                let enc = Encoder::new(&device, settings.clone())?;
                // What runs, which may not be what was asked for: HEVC for
                // AV1, or flat for a refused variable mode.
                log::info!(
                    "started encoder {}x{} @ {} fps, {} Mbps ceiling, {} rate control{}, {}",
                    settings.width,
                    settings.height,
                    fps,
                    max_mbps,
                    enc.rate_control(),
                    if enc.rate_control() == settings.rate_control || enc.codec() != settings.codec {
                        String::new()
                    } else {
                        format!(" (asked for {})", settings.rate_control)
                    },
                    enc.codec().label()
                );
                health.bump(Counter::EncoderStarts);
                // An odd-sized screen is cropped, which takes a copy.
                sink.lending = shared.may_lend.load(Ordering::Relaxed) && enc.size() == (f.width, f.height) && enc.keeps() > 0;
                encoder = Some(enc);
            }
        }
        let Some(enc) = encoder.as_mut() else { continue };
        // Whether anything keeps video (the buffer, or a recording).
        let active = shared.active();
        let prepared = match sink.prepare_input(enc, &context, latest, active) {
            Ok(prepared) => prepared,
            Err(e) => return Err(sink.stop_lending_after(&device, e)),
        };
        // The pool's size has to fit what the encoder keeps. Capture starts
        // over for that rather than resizing its pool: a new capture hands
        // over the screen as it is at once, where a resized pool drops what
        // waits in it and a still screen sends nothing more.
        let kept = if sink.lending { enc.keeps() } else { 0 };
        if capture.kept() != kept {
            match Capture::new(&device, monitor(cfg.video.monitor), kept) {
                Ok(new) => capture = new,
                // No room for it (graphics memory): go on with the capture
                // there is, which is sized for copies.
                Err(e) if kept > 0 => sink.stop_lending(&e),
                Err(e) => return Err(e),
            }
            read_phase = ReadPhase::new(capture.refresh_hz(), fps);
            thrift = Thrift::new(fps);
            recovery.reset();
        }
        // Ticks while nothing is kept (buffer paused, no recording) are left
        // out; the gap they leave starts a new run.
        if active {
            holds.tick(tick, read_at, drain);
        }
        if !prepared {
            continue;
        }
        if let Some(path) = shared.thumbnail.lock().unwrap().take() {
            thumbs.request(&device, &context, enc.prepared_input()?, path);
        }
        if let Err(e) = sink.submit(enc, tick) {
            return Err(sink.stop_lending_after(&device, e));
        }
    }
    if let Some(mut enc) = encoder {
        match enc.flush() {
            Ok(packets) => sink.publish(&mut enc, packets),
            Err(error) => log::warn!("flushing video on shutdown: {error:#}"),
        }
    }
    Ok(())
}

#[derive(PartialEq, Eq)]
enum Image {
    Empty,
    Submitted,
    Staged,
}

struct VideoSink<'shared> {
    shared: &'shared Shared,
    fps: u32,
    image: Image,
    /// The encoder reads captured frames where they are, instead of copies.
    lending: bool,
}

impl<'shared> VideoSink<'shared> {
    fn new(shared: &'shared Shared, fps: u32) -> Self {
        Self { shared, fps, image: Image::Empty, lending: false }
    }

    /// `active`: whether anything keeps video (`Shared::active`).
    fn prepare_input(
        &mut self,
        enc: &mut Encoder,
        context: &ID3D11DeviceContext,
        latest: Option<Frame>,
        active: bool,
    ) -> Result<bool> {
        if active {
            self.readback(enc)?;
        } else if self.image == Image::Submitted {
            enc.go_idle()?;
        } else if latest.is_none() {
            return Ok(false);
        }
        if active
            && let Some(f) = &latest
            && self.lend(enc, f)
        {
            self.shared.health.bump(Counter::NewFrames);
            return Ok(true);
        }
        let input = enc.next_input()?;
        match latest {
            Some(f) => unsafe {
                if (f.width, f.height) == enc.size() {
                    context.CopyResource(input, &f.texture);
                } else {
                    // Odd dimension: copy the even-sized region.
                    let (w, h) = enc.size();
                    let region = windows::Win32::Graphics::Direct3D11::D3D11_BOX {
                        left: 0,
                        top: 0,
                        front: 0,
                        right: w,
                        bottom: h,
                        back: 1,
                    };
                    context.CopySubresourceRegion(input, 0, 0, 0, 0, &f.texture, 0, Some(&region));
                }
                if active {
                    self.shared.health.bump(Counter::NewFrames);
                }
            },
            None if self.image == Image::Staged => {}
            None if self.image == Image::Submitted => unsafe {
                // Nothing new on screen: repeat the previous image.
                context.CopyResource(input, enc.last_input());
                if active {
                    self.shared.health.bump(Counter::Repeats);
                }
            },
            None => return Ok(false),
        }

        if !active {
            self.image = Image::Staged;
            return Ok(false);
        }
        Ok(true)
    }

    /// Has the encoder read `f` where it is, if frames are lent and it is the
    /// encoder's size. If the encoder won't take it, this and every later
    /// frame is copied.
    fn lend(&mut self, enc: &mut Encoder, f: &Frame) -> bool {
        // With the pool still sized for copies, keeping a frame would leave
        // Windows short of buffers: the first one is copied.
        if !self.lending || !f.lendable || (f.width, f.height) != enc.size() {
            return false;
        }
        match f.buffer().and_then(|buffer| enc.lend(&f.texture, buffer)) {
            Ok(()) => true,
            Err(e) => {
                self.stop_lending(&e);
                false
            }
        }
    }

    /// Frames are copied from now on, by this pipeline and any after it.
    fn stop_lending(&mut self, error: &anyhow::Error) {
        log::warn!("captured frames can't be encoded in place ({error:#}); copying them from now on");
        self.lending = false;
        self.shared.may_lend.store(false, Ordering::Relaxed);
    }

    /// `error` is about to end the pipeline. If captured frames were lent to
    /// the encoder and the GPU is still there, that may be why.
    fn stop_lending_after(&mut self, device: &ID3D11Device, error: anyhow::Error) -> anyhow::Error {
        if self.lending && unsafe { device.GetDeviceRemovedReason() }.is_ok() {
            self.stop_lending(&error);
        }
        error
    }

    fn readback(&self, enc: &mut Encoder) -> Result<()> {
        let packets = enc.readback()?;
        self.publish(enc, packets);
        Ok(())
    }

    fn submit(&mut self, enc: &mut Encoder, tick: i64) -> Result<()> {
        let resume = self.shared.ring.lock().unwrap().begin_frame(tick);
        if self.shared.begin_recording_frame(tick) || resume {
            enc.request_keyframe();
        }
        enc.encode(tick)?;
        self.image = Image::Submitted;
        Ok(())
    }

    fn retire_encoder(&mut self, encoder: Option<Encoder>) {
        self.image = Image::Empty;
        {
            let mut ring = self.shared.ring.lock().unwrap();
            ring.clear();
            *self.shared.video.lock().unwrap() = None;
        }
        if let Some(mut enc) = encoder && self.shared.recording() {
            match enc.flush() {
                Ok(packets) => {
                    for packet in packets {
                        self.shared.push_to(self.packet(packet), false, true);
                    }
                }
                Err(error) => log::warn!("flushing video on resolution change: {error:#}"),
            }
        }
        if self.shared.end_tap("The screen resolution changed") {
            log::warn!("resolution changed; the recording in progress was ended");
        }
    }

    fn packet(&self, packet: EncodedPacket) -> Packet {
        Packet {
            stream: StreamId::Video,
            pts: packet.pts,
            duration: HNS_PER_SECOND / i64::from(self.fps),
            keyframe: packet.keyframe,
            data: Arc::from(packet.data),
        }
    }

    fn publish(&self, enc: &mut Encoder, packets: Vec<EncodedPacket>) {
        if packets.is_empty() {
            return;
        }
        if let Some(config) = enc.new_config() {
            let mut video = self.shared.video.lock().unwrap();
            if video.is_some() {
                log::warn!("the encoder sent new parameter sets mid-stream; clips include them");
            }
            let (width, height) = enc.size();
            *video = Some(VideoParams { codec: enc.codec(), width, height, fps: self.fps, config });
        }
        for packet in packets {
            self.shared.push(self.packet(packet));
        }
    }
}

impl Drop for VideoSink<'_> {
    fn drop(&mut self) {
        if std::thread::panicking() {
            self.shared.end_tap("Video capture crashed");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rate_control::RateControl;
    use crate::media::VideoCodec;
    use std::sync::mpsc::sync_channel;

    #[test]
    fn resume_excludes_queued_packets_without_interrupting_the_recording() {
        let shared = Shared::new(ReplayBuffer::in_memory(HNS_PER_SECOND, 1 << 20), 120);
        let (sender, receiver) = sync_channel(10);
        shared.set_tap(sender);
        assert!(shared.begin_recording_frame(0));
        let push = |pts| shared.push(Packet {
            stream: StreamId::Video, pts, duration: 1, keyframe: true, data: Arc::from([1]),
        });
        push(1);
        shared.set_paused(true);
        assert!(shared.active());
        push(2);
        shared.set_paused(false);
        push(3);
        assert_eq!(shared.ring.lock().unwrap().bytes(), 0);
        assert!(shared.ring.lock().unwrap().begin_frame(5));
        assert!(!shared.ring.lock().unwrap().begin_frame(6));
        push(4);
        push(5);
        assert_eq!(shared.ring.lock().unwrap().bytes(), 1);
        assert_eq!(receiver.try_iter().count(), 5);
    }

    #[test]
    fn recording_excludes_queued_pictures_from_before_start() {
        let shared = Shared::new(ReplayBuffer::in_memory(HNS_PER_SECOND, 1 << 20), 120);
        let (sender, receiver) = sync_channel(10);
        shared.set_tap(sender);
        let push = |pts| shared.push_to(Packet {
            stream: StreamId::Video, pts, duration: 1, keyframe: true, data: Arc::from([1]),
        }, false, true);
        push(1);
        assert!(shared.begin_recording_frame(5));
        assert!(!shared.begin_recording_frame(6));
        push(4);
        push(5);
        push(6);
        assert!(receiver.try_iter().map(|packet| packet.pts).eq([5, 6]));
    }

    #[test]
    fn stop_uses_exclusive_video_boundary_even_when_audio_arrives_first() {
        let shared = Shared::new(ReplayBuffer::in_memory(HNS_PER_SECOND, 1 << 20), 120);
        let (sender, receiver) = sync_channel(10);
        shared.set_tap(sender);
        shared.set_paused(true);
        assert!(shared.begin_recording_frame(5));
        shared.finish_tap(10);
        let push = |stream, pts| shared.push(Packet {
            stream, pts, duration: 1, keyframe: true, data: Arc::from([1]),
        });
        push(StreamId::Audio(0), 4);
        push(StreamId::Audio(0), 5);
        push(StreamId::Audio(0), 10);
        assert!(shared.active());
        push(StreamId::Video, 9);
        push(StreamId::Video, 10);
        assert!(!shared.active());
        assert!(receiver.try_iter().map(|packet| packet.pts).eq([5, 9]));
        assert!(matches!(receiver.try_recv(), Err(std::sync::mpsc::TryRecvError::Disconnected)));
    }

    #[test]
    fn encoded_video_bytes_count_once_on_every_route() {
        use crate::health::Counter;
        let shared = Shared::new(ReplayBuffer::in_memory(HNS_PER_SECOND, 1 << 20), 120);
        let packet = |stream, pts, len: usize| Packet { stream, pts, duration: 1, keyframe: true, data: Arc::from(vec![0u8; len]) };
        shared.push(packet(StreamId::Video, 0, 100));
        // Only to a recording, as a flush on a resolution change sends it.
        shared.push_to(packet(StreamId::Video, 1, 20), false, true);
        shared.push_to(packet(StreamId::Video, 2, 3), true, false);
        shared.push(packet(StreamId::Audio(0), 0, 1000));
        assert_eq!(shared.health.counts().get(Counter::VideoBytes), 123);
    }

    #[test]
    fn stop_before_first_submission_does_not_wait_for_video() {
        let shared = Shared::new(ReplayBuffer::in_memory(HNS_PER_SECOND, 1 << 20), 120);
        let (sender, receiver) = sync_channel(1);
        shared.set_tap(sender);
        shared.finish_tap(0);
        assert!(matches!(receiver.try_recv(), Err(std::sync::mpsc::TryRecvError::Disconnected)));
    }

    #[test]
    #[ignore = "requires a Windows NVIDIA adapter supporting high-rate AV1"]
    fn hardware_retirement_delivers_only_to_recording() -> Result<()> {
        let (device, context) = create_device()?;
        let shared = Shared::new(ReplayBuffer::in_memory(HNS_PER_SECOND, 32 << 20), 120);
        let (sender, receiver) = sync_channel(32);
        let fps = 120;
        let frame = HNS_PER_SECOND / i64::from(fps);
        let mut enc = Encoder::new(&device, EncoderSettings {
            codec: VideoCodec::Av1, width: 2560, height: 1440, fps, bitrate_bps: 150_000_000, rate_control: RateControl::Flat, gop: fps,
        })?;
        let mut sink = VideoSink::new(&shared, fps);
        let pixels = vec![0xff303030u32; 2560 * 1440];
        shared.set_tap(sender);
        assert!(shared.begin_recording_frame(0));
        for tick in 0..9 {
            sink.readback(&mut enc)?;
            unsafe { context.UpdateSubresource(enc.next_input()?, 0, None, pixels.as_ptr().cast(), 2560 * 4, 0) };
            enc.encode(tick * frame)?;
        }
        assert!(shared.video.lock().unwrap().is_some());
        assert!(shared.ring.lock().unwrap().bytes() > 0);
        sink.retire_encoder(Some(enc));
        assert!(shared.video.lock().unwrap().is_none());
        assert_eq!(shared.ring.lock().unwrap().bytes(), 0);
        assert!(!shared.recording());
        assert!(receiver.try_iter().map(|packet| packet.pts).eq((0..9).map(|tick| tick * frame)));
        Ok(())
    }

    #[test]
    #[ignore = "requires a Windows NVIDIA adapter with AV1 and HEVC"]
    fn hardware_recording_stop_delivers_tail_and_replay_continues() -> Result<()> {
        let (device, context) = create_device()?;
        let fps = 120;
        let frame = HNS_PER_SECOND / i64::from(fps);
        let pixels = vec![0xff303030u32; 2560 * 1440];
        for (codec, mbps) in [(VideoCodec::Av1, 150), (VideoCodec::Av1, 100), (VideoCodec::Hevc, 150)] {
            for end in 20..=22 {
                let shared = Shared::new(ReplayBuffer::in_memory(HNS_PER_SECOND, 32 << 20), 120);
                let (sender, receiver) = sync_channel(32);
                let mut enc = Encoder::new(&device, EncoderSettings {
                    codec, width: 2560, height: 1440, fps, bitrate_bps: mbps * 1_000_000, rate_control: RateControl::Flat, gop: fps,
                })?;
                assert_eq!(enc.codec(), codec);
                let mut sink = VideoSink::new(&shared, fps);
                unsafe { context.UpdateSubresource(enc.next_input()?, 0, None, pixels.as_ptr().cast(), 2560 * 4, 0) };
                sink.submit(&mut enc, 0)?;
                for tick in 1..10 {
                    assert!(sink.prepare_input(&mut enc, &context, None, shared.active())?);
                    sink.submit(&mut enc, tick * frame)?;
                }
                shared.set_paused(true);
                assert!(!sink.prepare_input(&mut enc, &context, None, shared.active())?);
                assert!(!sink.prepare_input(&mut enc, &context, None, shared.active())?);
                shared.set_tap(sender);
                for tick in 10..32 {
                    if tick == 14 {
                        shared.set_paused(false);
                    }
                    if tick == end {
                        shared.finish_tap(end * frame);
                    }
                    assert!(sink.prepare_input(&mut enc, &context, None, shared.active())?);
                    sink.submit(&mut enc, tick * frame)?;
                }
                assert!(!shared.recording());
                let recorded: Vec<_> = receiver.try_iter().collect();
                assert!(recorded[0].keyframe);
                let mut pts: Vec<_> = recorded.iter().map(|packet| packet.pts / frame).collect();
                pts.sort_unstable();
                assert_eq!(pts, (10..end).collect::<Vec<_>>(), "{codec:?} {mbps} Mbps");
                let packets = enc.flush()?;
                sink.publish(&mut enc, packets);
                let replay = shared.ring.lock().unwrap().clip(HNS_PER_SECOND).read().unwrap();
                assert!(replay[0].keyframe);
                let mut pts: Vec<_> = replay.iter().map(|packet| packet.pts / frame).collect();
                pts.sort_unstable();
                assert_eq!(pts, (14..32).collect::<Vec<_>>(), "{codec:?} {mbps} Mbps");
            }
        }
        Ok(())
    }
}
