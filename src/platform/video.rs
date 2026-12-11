//! The video thread: paces output at a constant frame rate, copies the
//! newest captured image into an encoder input texture (GPU to GPU), encodes
//! it with NVENC, and pushes packets into the replay buffer.
//!
//! Constant frame rate output: if the screen didn't change since the last
//! tick, the previous image is encoded again (NVENC makes that nearly free),
//! so clips play smoothly in every editor.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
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

use super::capture::{Capture, monitor};
use super::clock::now_hns;
use super::nvenc::{Encoder, EncoderSettings};
use super::thumbs::Thumbnailer;
use crate::config::Config;
use crate::media::{HNS_PER_SECOND, Packet, StreamId, VideoParams};
use crate::pacing::{RateGuard, Verdict};
use crate::replay::ReplayBuffer;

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
    /// Replay buffer paused (a full recording keeps running regardless).
    pub paused: AtomicBool,
    /// While a full recording runs, every packet is also sent here.
    pub tap: Mutex<Option<Sender<Packet>>>,
    /// Ask the encoder for a keyframe now (a recording starts on one).
    pub force_keyframe: AtomicBool,
    /// Write a thumbnail of the next frame to this path.
    pub thumbnail: Mutex<Option<PathBuf>>,
}

impl Shared {
    pub fn new(ring: ReplayBuffer) -> Self {
        Self {
            ring: Mutex::new(ring),
            video: Mutex::new(None),
            stop: AtomicBool::new(false),
            paused: AtomicBool::new(false),
            tap: Mutex::new(None),
            force_keyframe: AtomicBool::new(false),
            thumbnail: Mutex::new(None),
        }
    }

    pub fn recording(&self) -> bool {
        self.tap.lock().unwrap().is_some()
    }

    /// Whether capture should run at all (buffer on, or a recording going).
    pub fn active(&self) -> bool {
        !self.paused.load(Ordering::Relaxed) || self.recording()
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
            let mut tap = self.tap.lock().unwrap();
            // A failed send means the writer stopped (write error): end the recording.
            if let Some(tx) = &*tap
                && tx.send(packet.clone()).is_err()
            {
                *tap = None;
            }
        }
        if to_ring && !self.paused.load(Ordering::Relaxed) {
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

fn create_device() -> Result<(ID3D11Device, ID3D11DeviceContext)> {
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
    // monitor unplugged), with a short backoff.
    while !shared.stop.load(Ordering::Relaxed) {
        if let Err(e) = run_once(&cfg, &shared) {
            log::error!("video pipeline stopped: {e:#}");
            // The restarted encoder may differ, so a recording can't continue.
            if shared.tap.lock().unwrap().take().is_some() {
                log::warn!("recording ended because capture restarted");
            }
            std::thread::sleep(Duration::from_secs(2));
        }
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
    let mut have_image = false;
    let mut next_tick = now_hns();
    // Two seconds of ticks per judgement; see `crate::pacing::RateGuard`.
    let mut rate_guard = RateGuard::new(2 * fps);

    while !shared.stop.load(Ordering::Relaxed) {
        pacer.sleep_until(next_tick);
        let tick = next_tick;
        next_tick += frame;
        // Fell far behind (system stall): skip ahead rather than burst.
        let now = now_hns();
        if now > next_tick + 4 * frame {
            next_tick = now + frame;
        }

        let latest = capture.latest()?;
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
            continue;
        }

        if let Some(f) = &latest {
            let needs_new = encoder.as_ref().is_none_or(|e| e.size() != (f.width & !1, f.height & !1));
            if needs_new {
                // New or changed resolution: start a fresh encoder and clear
                // the buffer (one clip can't mix resolutions).
                drop(encoder.take()); // release the old NVENC session first
                let settings = EncoderSettings {
                    codec: cfg.codec()?,
                    width: f.width & !1,
                    height: f.height & !1,
                    fps,
                    bitrate_bps: cfg.video.bitrate_mbps * 1_000_000,
                    ten_bit: cfg.video.ten_bit,
                    gop: fps, // a keyframe every second
                    b_frames: 2,
                };
                log::info!("starting encoder {}x{} @ {} fps, {} Mbps, {}", settings.width, settings.height, fps, cfg.video.bitrate_mbps, settings.codec.label());
                let enc = Encoder::new(&device, settings.clone())?;
                {
                    let mut ring = shared.ring.lock().unwrap();
                    ring.clear();
                    // Set again when the first key frame brings the config.
                    *shared.video.lock().unwrap() = None;
                }
                // A recording can't change resolution mid-file: end it.
                if shared.tap.lock().unwrap().take().is_some() {
                    log::warn!("resolution changed; the recording in progress was ended");
                }
                encoder = Some(enc);
                have_image = false;
            }
        }
        let Some(enc) = encoder.as_mut() else { continue };

        match &latest {
            Some(f) => unsafe {
                if (f.width, f.height) == enc.size() {
                    context.CopyResource(enc.next_input(), &f.texture);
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
                    context.CopySubresourceRegion(enc.next_input(), 0, 0, 0, 0, &f.texture, 0, Some(&region));
                }
                have_image = true;
            },
            None if have_image => unsafe {
                // Nothing new on screen: repeat the previous image.
                context.CopyResource(enc.next_input(), enc.last_input());
            },
            None => continue,
        }

        if shared.force_keyframe.swap(false, Ordering::Acquire) {
            enc.request_keyframe();
        }
        if let Some(path) = shared.thumbnail.lock().unwrap().take() {
            thumbs.request(&device, &context, enc.next_input(), path);
        }
        let packets = enc.encode(tick)?;
        // Before the packets that brought it go into the ring, so any clip
        // holding them finds their codec config.
        if let Some(config) = enc.new_config() {
            let mut video = shared.video.lock().unwrap();
            if video.is_some() {
                log::warn!("the encoder sent new parameter sets mid-stream; clips include them");
            }
            let (width, height) = enc.size();
            *video = Some(VideoParams { codec: enc.codec(), width, height, fps, config });
        }
        for p in packets {
            shared.push(Packet {
                stream: StreamId::Video,
                pts: p.pts,
                duration: frame,
                keyframe: p.keyframe,
                data: Arc::from(p.data),
            });
        }
    }
    Ok(())
}
