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

use super::capture::{Capture, device_name, monitor};
use super::clock::now_hns;
use super::nvenc::{EncodedPacket, Encoder, EncoderSettings};
use super::thumbs::Thumbnailer;
use crate::config::Config;
use crate::health::{Counter, Health};
use crate::media::{HNS_PER_SECOND, Packet, StreamId, VideoParams};
use crate::pacing::{RateGuard, Verdict};
use crate::replay::ReplayBuffer;

/// How many packets a recording's writer may fall behind before the
/// recording ends: about 45 s at 120 fps with five audio tracks.
pub const TAP_QUEUE: usize = 16_384;

struct RecordingTap {
    sender: SyncSender<Packet>,
    first_frame: Option<i64>,
    end: Option<i64>,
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
}

impl Shared {
    pub fn new(ring: ReplayBuffer) -> Self {
        Self {
            ring: Mutex::new(ring),
            video: Mutex::new(None),
            stop: AtomicBool::new(false),
            tap: Mutex::new(None),
            tap_ended: Mutex::new(None),
            thumbnail: Mutex::new(None),
            health: Health::default(),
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
        *self.tap() = Some(RecordingTap { sender: tx, first_frame: None, end: None });
    }

    fn begin_recording_frame(&self, tick: i64) -> bool {
        let mut guard = self.tap();
        let Some(tap) = guard.as_mut() else { return false };
        if tap.first_frame.is_some() {
            return false;
        }
        tap.first_frame = Some(tick);
        true
    }

    pub fn finish_tap(&self, end: i64) {
        let mut guard = self.tap();
        let Some(tap) = guard.as_mut() else { return };
        if tap.first_frame.is_none() {
            *guard = None;
        } else {
            tap.end = Some(end);
        }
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
            ring.resume(now_hns());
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
    let factory: IDXGIFactory1 = unsafe { CreateDXGIFactory1() }?;
    let mut i = 0;
    while let Ok(adapter) = unsafe { factory.EnumAdapters1(i) } {
        let desc = unsafe { adapter.GetDesc1() }?;
        if desc.VendorId == 0x10DE {
            let name = String::from_utf16_lossy(&desc.Description).trim_end_matches('\0').to_string();
            log::info!("GPU: {name}");
            return Ok(adapter);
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

pub fn run(cfg: Config, shared: Arc<Shared>) {
    unsafe {
        let _ = RoInitialize(RO_INIT_MULTITHREADED);
    }
    // Restart the whole pipeline on any failure (device lost, driver update,
    // monitor unplugged or powered off), with a short backoff.
    let mut failures = 0u32;
    while !shared.stop.load(Ordering::Relaxed) {
        let started = std::time::Instant::now();
        let Err(e) = run_once(&cfg, &shared) else { continue };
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

fn run_once(cfg: &Config, shared: &Shared) -> Result<()> {
    let (device, context) = create_device()?;
    let mut capture = Capture::new(&device, monitor(cfg.video.monitor), cfg.video.fps)?;
    let pacer = Pacer::new()?;
    let fps = cfg.video.fps;
    let frame = HNS_PER_SECOND / fps as i64;

    let mut encoder: Option<Encoder> = None;
    let mut thumbs = Thumbnailer::default();
    let mut sink = VideoSink { shared, fps, have_image: false };
    let mut next_tick = now_hns();
    // Two seconds of ticks per judgement; see `crate::pacing::RateGuard`.
    let mut rate_guard = RateGuard::new(2 * fps);
    let mut had_error = shared.health.capture_error().is_some();
    let mut ticks: u64 = 0;

    while !shared.stop.load(Ordering::Relaxed) {
        pacer.sleep_until(next_tick);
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

        let latest = capture.latest()?;
        if had_error && latest.is_some() {
            // Frames are coming in again after a restart.
            had_error = false;
            health.set_capture_error(None);
        }
        if capture.is_limited() {
            match rate_guard.tick(latest.is_some()) {
                Verdict::Fine => {}
                Verdict::ShiftPhase => {
                    // Ticks were landing right on the frame arrivals.
                    log::info!("capture: ticks lined up with frame arrivals; moving them half a frame");
                    next_tick += frame / 2;
                }
                Verdict::RemoveLimit => {
                    log::info!("capture: frame interval was skipping frames (variable refresh?); taking every frame");
                    capture.remove_limit();
                }
            }
        }
        thumbs.poll(&context);
        if !shared.active() {
            sink.go_idle(encoder.as_mut())?;
            continue;
        }

        if let Some(f) = &latest {
            let needs_new = encoder.as_ref().is_none_or(|e| e.size() != (f.width & !1, f.height & !1));
            if needs_new {
                // New or changed resolution: start a fresh encoder and clear
                // the buffer (one clip can't mix resolutions).
                sink.retire_encoder(encoder.take())?;
                let settings = EncoderSettings {
                    codec: cfg.codec()?,
                    width: f.width & !1,
                    height: f.height & !1,
                    fps,
                    bitrate_bps: cfg.video.bitrate_mbps * 1_000_000,
                    gop: fps, // a keyframe every second
                };
                log::info!("starting encoder {}x{} @ {} fps, {} Mbps, {}", settings.width, settings.height, fps, cfg.video.bitrate_mbps, settings.codec.label());
                let enc = Encoder::new(&device, settings.clone())?;
                health.bump(Counter::EncoderStarts);
                encoder = Some(enc);
            }
        }
        let Some(enc) = encoder.as_mut() else { continue };
        sink.readback(enc)?;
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
                sink.have_image = true;
                health.bump(Counter::NewFrames);
            },
            None if sink.have_image => unsafe {
                // Nothing new on screen: repeat the previous image.
                context.CopyResource(input, enc.last_input());
                health.bump(Counter::Repeats);
            },
            None => continue,
        }

        if let Some(path) = shared.thumbnail.lock().unwrap().take() {
            thumbs.request(&device, &context, input, path);
        }
        if shared.begin_recording_frame(tick) {
            enc.request_keyframe();
        }
        enc.encode(tick)?;
    }
    if let Some(mut enc) = encoder {
        let packets = enc.flush()?;
        sink.publish(&mut enc, packets);
    }
    Ok(())
}

struct VideoSink<'shared> {
    shared: &'shared Shared,
    fps: u32,
    have_image: bool,
}

impl VideoSink<'_> {
    fn readback(&self, enc: &mut Encoder) -> Result<()> {
        let packets = enc.readback()?;
        self.publish(enc, packets);
        Ok(())
    }

    fn go_idle(&mut self, encoder: Option<&mut Encoder>) -> Result<()> {
        if let Some(enc) = encoder && std::mem::take(&mut self.have_image) {
            enc.go_idle()?;
        }
        Ok(())
    }

    fn retire_encoder(&mut self, encoder: Option<Encoder>) -> Result<()> {
        self.have_image = false;
        {
            let mut ring = self.shared.ring.lock().unwrap();
            ring.clear();
            *self.shared.video.lock().unwrap() = None;
        }
        if let Some(mut enc) = encoder && self.shared.recording() {
            for packet in enc.flush()? {
                self.shared.push_to(self.packet(packet), false, true);
            }
        }
        if self.shared.end_tap("The screen resolution changed") {
            log::warn!("resolution changed; the recording in progress was ended");
        }
        Ok(())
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
    use crate::media::VideoCodec;
    use std::sync::mpsc::sync_channel;

    #[test]
    fn resume_excludes_queued_packets_without_interrupting_the_recording() {
        let shared = Shared::new(ReplayBuffer::in_memory(HNS_PER_SECOND, 1 << 20));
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
        push(now_hns());
        assert_eq!(shared.ring.lock().unwrap().bytes(), 1);
        assert_eq!(receiver.try_iter().count(), 4);
    }

    #[test]
    fn recording_excludes_queued_pictures_from_before_start() {
        let shared = Shared::new(ReplayBuffer::in_memory(HNS_PER_SECOND, 1 << 20));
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
        let shared = Shared::new(ReplayBuffer::in_memory(HNS_PER_SECOND, 1 << 20));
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
    fn stop_before_first_submission_does_not_wait_for_video() {
        let shared = Shared::new(ReplayBuffer::in_memory(HNS_PER_SECOND, 1 << 20));
        let (sender, receiver) = sync_channel(1);
        shared.set_tap(sender);
        shared.finish_tap(0);
        assert!(matches!(receiver.try_recv(), Err(std::sync::mpsc::TryRecvError::Disconnected)));
    }

    #[test]
    #[ignore = "requires a Windows NVIDIA adapter supporting high-rate AV1"]
    fn hardware_retirement_delivers_only_to_recording() -> Result<()> {
        let (device, context) = create_device()?;
        let shared = Shared::new(ReplayBuffer::in_memory(HNS_PER_SECOND, 32 << 20));
        let (sender, receiver) = sync_channel(32);
        let fps = 120;
        let frame = HNS_PER_SECOND / i64::from(fps);
        let mut enc = Encoder::new(&device, EncoderSettings {
            codec: VideoCodec::Av1, width: 2560, height: 1440, fps, bitrate_bps: 150_000_000, gop: fps,
        })?;
        let mut sink = VideoSink { shared: &shared, fps, have_image: true };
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
        sink.retire_encoder(Some(enc))?;
        assert!(shared.video.lock().unwrap().is_none());
        assert_eq!(shared.ring.lock().unwrap().bytes(), 0);
        assert!(!shared.recording());
        assert!(receiver.try_iter().map(|packet| packet.pts).eq((0..9).map(|tick| tick * frame)));
        Ok(())
    }

    #[test]
    #[ignore = "requires a Windows NVIDIA adapter supporting high-rate AV1"]
    fn hardware_recording_stop_delivers_tail_and_replay_continues() -> Result<()> {
        let (device, context) = create_device()?;
        let shared = Shared::new(ReplayBuffer::in_memory(HNS_PER_SECOND, 32 << 20));
        let (sender, receiver) = sync_channel(32);
        let fps = 120;
        let frame = HNS_PER_SECOND / i64::from(fps);
        let mut enc = Encoder::new(&device, EncoderSettings {
            codec: VideoCodec::Av1, width: 2560, height: 1440, fps, bitrate_bps: 150_000_000, gop: fps,
        })?;
        let pixels = vec![0xff303030u32; 2560 * 1440];
        let sink = VideoSink { shared: &shared, fps, have_image: true };
        let submit = |enc: &mut Encoder, tick| -> Result<()> {
            sink.readback(enc)?;
            unsafe { context.UpdateSubresource(enc.next_input()?, 0, None, pixels.as_ptr().cast(), 2560 * 4, 0) };
            if shared.begin_recording_frame(tick * frame) {
                enc.request_keyframe();
            }
            enc.encode(tick * frame)
        };
        for tick in 0..10 {
            submit(&mut enc, tick)?;
        }
        shared.set_tap(sender);
        for tick in 10..20 {
            submit(&mut enc, tick)?;
        }
        shared.finish_tap(20 * frame);
        assert!(shared.recording());
        for tick in 20..32 {
            submit(&mut enc, tick)?;
        }
        assert!(!shared.recording());
        let recorded: Vec<_> = receiver.try_iter().collect();
        assert!(recorded.iter().map(|packet| packet.pts).eq((10..20).map(|tick| tick * frame)));
        assert!(recorded[0].keyframe);
        let packets = enc.flush()?;
        assert_eq!(packets.len(), 5);
        sink.publish(&mut enc, packets);
        let replay = shared.ring.lock().unwrap().clip(HNS_PER_SECOND).read().unwrap();
        assert!(replay.iter().map(|packet| packet.pts).eq((0..32).map(|tick| tick * frame)));
        Ok(())
    }
}
