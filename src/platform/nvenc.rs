//! NVENC, driven directly through `nvEncodeAPI64.dll` from the installed
//! NVIDIA driver. Frames stay on the GPU: glean's own D3D11 textures are
//! registered with the encoder and encoded in place.
//!
//! Synchronous mode: read completed P3 submissions five ticks later. With
//! B-frames, read and retire the whole group together in decode order.
//!
//! AV1 (the default) or HEVC. AV1 output is low-overhead OBUs, regrouped
//! into temporal units (see `mux::av1::TemporalUnits`): with B-frames NVENC
//! codes the next P frame as a hidden ALTREF and shows it later with
//! `show_existing_frame`, and a temporal unit (one shown frame) is what MP4
//! stores as a sample. Temporal units come out in presentation order, so
//! each gets the next input timestamp in submission order: pts is
//! monotonic, decode time equals presentation time, and no `ctts` is needed.
//!
//! Every packet leaves here as a finished MP4 sample (`SampleConverter`),
//! converted straight from the locked output buffer, so the replay buffer
//! stores samples and saving a clip never converts or copies a payload.
//! The codec configuration found on the way (`new_config`) goes into the
//! stream's `VideoParams`.

use std::collections::VecDeque;
use std::ffi::c_void;
use std::ptr;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_BIND_RENDER_TARGET, D3D11_BIND_SHADER_RESOURCE, D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT, ID3D11Device,
    ID3D11Texture2D,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC};
use windows::Win32::System::LibraryLoader::{GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW};
use windows::core::{Interface, PCSTR, w};

use super::nvenc_sys::*;
use crate::config::RateControl;
use crate::media::VideoCodec;
use crate::mux::av1::{TemporalUnits, is_sync_sample};
use crate::mux::{CodecConfig, SampleConverter};

const fn struct_version(ver: u32) -> u32 {
    NVENCAPI_MAJOR_VERSION | (NVENCAPI_MINOR_VERSION << 24) | (ver << 16) | (0x7 << 28)
}
const API_VERSION: u32 = NVENCAPI_MAJOR_VERSION | (NVENCAPI_MINOR_VERSION << 24);
const FUNCTION_LIST_VER: u32 = struct_version(2);
const OPEN_SESSION_VER: u32 = struct_version(1);
const CAPS_PARAM_VER: u32 = struct_version(1);
const PRESET_CONFIG_VER: u32 = struct_version(5) | (1 << 31);
const CONFIG_VER: u32 = struct_version(9) | (1 << 31);
const RC_PARAMS_VER: u32 = struct_version(1);
const INITIALIZE_PARAMS_VER: u32 = struct_version(7) | (1 << 31);
const REGISTER_RESOURCE_VER: u32 = struct_version(5);
const MAP_INPUT_RESOURCE_VER: u32 = struct_version(4);
const CREATE_BITSTREAM_VER: u32 = struct_version(1);
const PIC_PARAMS_VER: u32 = struct_version(7) | (1 << 31);
const LOCK_BITSTREAM_VER: u32 = struct_version(2) | (1 << 31);

const fn guid(d1: u32, d2: u16, d3: u16, d4: [u8; 8]) -> GUID {
    GUID { Data1: d1, Data2: d2, Data3: d3, Data4: d4 }
}
const CODEC_AV1: GUID = guid(0x0a352289, 0x0aa7, 0x4759, [0x86, 0x2d, 0x5d, 0x15, 0xcd, 0x16, 0xd2, 0x54]);
const AV1_PROFILE_MAIN: GUID = guid(0x5f2a39f5, 0xf14e, 0x4f95, [0x9a, 0x9e, 0xb7, 0x6d, 0x56, 0x8f, 0xcf, 0x97]);
const CODEC_HEVC: GUID = guid(0x790cdc88, 0x4522, 0x4d7b, [0x94, 0x25, 0xbd, 0xa9, 0x97, 0x5f, 0x76, 0x03]);
const HEVC_PROFILE_MAIN: GUID = guid(0xb514c39a, 0xb55b, 0x40fa, [0x87, 0x8f, 0xf1, 0x25, 0x3b, 0x4d, 0xfd, 0xec]);
const PRESET_P3: GUID = guid(0x36850110, 0x3a07, 0x441f, [0x94, 0xd5, 0x36, 0x70, 0x63, 0x1f, 0x91, 0xf6]);
const PRESET_P4: GUID = guid(0x90a7b826, 0xdf06, 0x4862, [0xb9, 0xd2, 0xcd, 0x6d, 0x73, 0xa0, 0x86, 0x81]);
const PRESET_P5: GUID = guid(0x21c6e6b4, 0x297a, 0x4cba, [0x99, 0x8f, 0xb6, 0xcb, 0xde, 0x72, 0xad, 0xe3]);

mod output_queue;
use output_queue::{OutputQueue, POOL, READBACK_DELAY};

fn same_guid(a: &GUID, b: &GUID) -> bool {
    (a.Data1, a.Data2, a.Data3, a.Data4) == (b.Data1, b.Data2, b.Data3, b.Data4)
}

#[derive(Clone, Debug)]
pub struct EncoderSettings {
    /// The codec asked for. AV1 falls back to HEVC on GPUs without AV1
    /// encode; `Encoder::codec` says which one is in use.
    pub codec: VideoCodec,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    /// The ceiling: every rate-control mode is capped by it.
    pub bitrate_bps: u32,
    pub rate_control: RateControl,
    /// Keyframe interval in frames. Clips start on a keyframe, so this is
    /// the granularity of the clip start.
    pub gop: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Preset {
    P3,
    P4,
    P5,
}

impl Preset {
    fn guid(self) -> GUID {
        match self {
            Self::P3 => PRESET_P3,
            Self::P4 => PRESET_P4,
            Self::P5 => PRESET_P5,
        }
    }
}

#[derive(Clone, Copy)]
struct Caps {
    engines: i32,
    max_b: u32,
    b_ref_middle: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Tuning {
    preset: Preset,
    b_frames: u32,
    b_ref_middle: bool,
    keep: usize,
    rate: RateControl,
}

/// The rate-control numbers NVENC gets, in bits and bits per second.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct RateParams {
    average_bps: u32,
    max_bps: u32,
    vbv_bits: u32,
    vbv_initial_bits: u32,
    /// The constant-quality target (quality mode only; otherwise the
    /// preset's value, automatic, is left alone).
    target_quality: Option<u8>,
}

/// Picks the rate-control numbers for `rate` at `settings`' ceiling.
///
/// The bitrate the user sets is a ceiling in every mode, not a target to
/// overshoot. With `maxBitRate` and a one-second VBV buffer at that rate,
/// a second of video stays close to the setting: on one RTX 5090 and one
/// synthetic scene, at most 3% over with AV1 and 15% with HEVC, on a cut
/// from a still picture to full-screen detail. That fits the replay
/// buffer's 25% margin; a burst past it would only evict the oldest
/// history early.
fn rate_params(settings: &EncoderSettings, rate: RateControl) -> RateParams {
    let ceiling = settings.bitrate_bps;
    let flat = RateParams {
        average_bps: ceiling,
        max_bps: ceiling,
        vbv_bits: ceiling, // one second
        vbv_initial_bits: ceiling,
        target_quality: None,
    };
    match rate {
        // Busy scenes run at the ceiling, and easy ones (the desktop) use less.
        RateControl::Flat => flat,
        // NVENC's VBR keeps the average over the whole run, not over the
        // VBV window: after easy scenes it spends what they saved at up to
        // the ceiling, then settles to the average. A bigger VBV buffer
        // (tried 0.1 to 4 s) made no measurable difference, so it stays at
        // the flat mode's one second, the tightest bound on a burst.
        RateControl::Peak { average_mbps } => {
            RateParams { average_bps: average_mbps.saturating_mul(1_000_000).min(ceiling), ..flat }
        }
        // Constant quality, capped at the ceiling. As FFmpeg does, no
        // average: only the target and the max apply. (An average at the
        // ceiling, or an automatic VBV size, measured identical.)
        RateControl::Quality { level } => {
            let max = RateControl::max_quality(settings.codec);
            RateParams { average_bps: 0, target_quality: Some(level.clamp(1, max) as u8), ..flat }
        }
    }
}

/// Puts `params` into the preset's rate control, leaving the rest of it as
/// the preset set it.
fn configure_rate_control(rc: &mut NV_ENC_RC_PARAMS, params: RateParams) {
    rc.version = RC_PARAMS_VER;
    rc.rateControlMode = NV_ENC_PARAMS_RC_VBR;
    rc.averageBitRate = params.average_bps;
    rc.maxBitRate = params.max_bps;
    rc.vbvBufferSize = params.vbv_bits;
    rc.vbvInitialDelay = params.vbv_initial_bits;
    if let Some(quality) = params.target_quality {
        rc.targetQuality = quality;
        rc.targetQualityLSB = 0;
    }
    rc.multiPass = NV_ENC_MULTI_PASS_DISABLED; // no extra GPU passes
    rc.set_enableLookahead(0);
    rc.set_enableAQ(1);
    rc.set_enableTemporalAQ(0);
}

/// Where NVENC turned a configuration down.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Refusal {
    /// The preset itself (`nvEncGetEncodePresetConfigEx`), before NVENC has
    /// seen any rate control.
    Preset,
    /// The whole configuration (`nvEncInitializeEncoder`): the preset or
    /// the rate control, NVENC doesn't say which.
    Initialize,
}

impl Tuning {
    /// The fast path is chosen from the ceiling in every mode. For peak,
    /// whose average is lower, that is a deliberate choice, to revisit with
    /// the benchmark.
    fn select(settings: &EncoderSettings, caps: Caps) -> Self {
        let pixel_rate = u64::from(settings.width) * u64::from(settings.height) * u64::from(settings.fps);
        if caps.engines <= 1 && pixel_rate > 3840 * 2160 * 100 {
            Self::with_reordering(Preset::P4, caps, settings.rate_control)
        } else if settings.codec == VideoCodec::Av1
            && settings.fps >= 120
            && u64::from(settings.bitrate_bps) * 3 >= pixel_rate
        {
            Self { preset: Preset::P3, b_frames: 0, b_ref_middle: false, keep: READBACK_DELAY - 1, rate: settings.rate_control }
        } else {
            Self::with_reordering(Preset::P5, caps, settings.rate_control)
        }
    }

    fn with_reordering(preset: Preset, caps: Caps, rate: RateControl) -> Self {
        let b_frames = caps.max_b.min(2);
        Self { preset, b_frames, b_ref_middle: b_frames > 0 && caps.b_ref_middle, keep: 0, rate }
    }

    /// What to try when NVENC refuses this, `requested` being the rate
    /// control asked for:
    /// - the preset itself: P5 in place of P3;
    /// - the configuration, with a variable mode: flat with the same preset,
    ///   so a refused mode doesn't also cost the fast path;
    /// - the configuration, with flat at P3: P3 is what failed, so P5.
    ///
    /// Moving to P5 always starts again from the requested mode (then, if
    /// that is refused, P5 flat).
    fn fallback(self, caps: Caps, requested: RateControl, refusal: Refusal) -> Option<Self> {
        match refusal {
            Refusal::Initialize if self.rate != RateControl::Flat => Some(Self { rate: RateControl::Flat, ..self }),
            _ => (self.preset == Preset::P3).then(|| Self::with_reordering(Preset::P5, caps, requested)),
        }
    }
}

pub struct EncodedPacket {
    /// One MP4 sample.
    pub data: Vec<u8>,
    pub pts: i64,
    pub keyframe: bool,
}

type CreateInstanceFn = unsafe extern "system" fn(*mut NV_ENCODE_API_FUNCTION_LIST) -> NVENCSTATUS;
type MaxVersionFn = unsafe extern "system" fn(*mut u32) -> NVENCSTATUS;

struct Slot {
    texture: ID3D11Texture2D,
    registered: NV_ENC_REGISTERED_PTR,
    mapped: NV_ENC_INPUT_PTR,
    bitstream: NV_ENC_OUTPUT_PTR,
}

/// AV1 output state: OBUs waiting for their shown frame, and the input
/// timestamps not yet given to a temporal unit, oldest first.
#[derive(Default)]
struct Av1Output {
    units: TemporalUnits,
    pts: VecDeque<i64>,
    /// One-time log of how NVENC packs AV1 buffers, for checking on the PC.
    logged_layout: bool,
}

/// Per-output lock waits and elapsed time to drain a whole batch.
struct LockWaits {
    since: Instant,
    count: u32,
    total: Duration,
    max: Duration,
    batches: u32,
    batch_total: Duration,
    batch_max: Duration,
    logged_long: bool,
}

const LOCK_WAIT_REPORT_EVERY: Duration = Duration::from_secs(60);
const LONG_LOCK_WAIT: Duration = Duration::from_millis(4);

impl LockWaits {
    fn new() -> Self {
        Self {
            since: Instant::now(),
            count: 0,
            total: Duration::ZERO,
            max: Duration::ZERO,
            batches: 0,
            batch_total: Duration::ZERO,
            batch_max: Duration::ZERO,
            logged_long: false,
        }
    }

    /// One lock that started at `start` and returned at `end`.
    fn add(&mut self, start: Instant, end: Instant) {
        let waited = end.duration_since(start);
        self.count += 1;
        self.total += waited;
        self.max = self.max.max(waited);
        if !self.logged_long && waited > LONG_LOCK_WAIT {
            self.logged_long = true;
            log::info!("nvenc: a lock wait took {:.2} ms (the first over {} ms)", ms(waited), LONG_LOCK_WAIT.as_millis());
        }
    }

    fn finish_batch(&mut self, start: Instant, end: Instant) {
        let elapsed = end.duration_since(start);
        self.batches += 1;
        self.batch_total += elapsed;
        self.batch_max = self.batch_max.max(elapsed);
        if end.duration_since(self.since) >= LOCK_WAIT_REPORT_EVERY {
            log::info!(
                "nvenc: lock wait avg {:.2} ms, max {:.2} ms over {} outputs; drain avg {:.2} ms, max {:.2} ms over {} batches",
                ms(self.total / self.count.max(1)),
                ms(self.max),
                self.count,
                ms(self.batch_total / self.batches),
                ms(self.batch_max),
                self.batches
            );
            *self = Self { since: end, logged_long: self.logged_long, ..Self::new() };
        }
    }
}

fn ms(d: Duration) -> f64 {
    d.as_secs_f64() * 1000.0
}

pub struct Encoder {
    api: NV_ENCODE_API_FUNCTION_LIST,
    session: *mut c_void,
    codec_guid: GUID,
    av1: Option<Av1Output>,
    /// Turns output into MP4 samples and collects `hvcC`/`av1C` material.
    samples: SampleConverter,
    slots: Vec<Slot>,
    queue: OutputQueue,
    settings: EncoderSettings,
    force_idr: bool,
    lock_waits: LockWaits,
}

// The encoder session is used from one thread at a time (the video thread).
unsafe impl Send for Encoder {}

fn check(status: NVENCSTATUS, what: &str) -> Result<()> {
    if status == NV_ENC_SUCCESS { Ok(()) } else { Err(anyhow!("NVENC {what} failed with status {status}")) }
}

macro_rules! call {
    ($self:ident . $f:ident ( $($arg:expr),* $(,)? )) => {{
        let f = $self.api.$f.ok_or_else(|| anyhow!(concat!("driver lacks ", stringify!($f))))?;
        unsafe { f($($arg),*) }
    }};
}

impl Encoder {
    /// Retry rejected P3 initialization with P5 before falling back from AV1 to HEVC.
    pub fn new(device: &ID3D11Device, settings: EncoderSettings) -> Result<Self> {
        let enc = Self::open(device, settings.clone())?;
        match enc.start(device) {
            Err(error) if settings.codec == VideoCodec::Av1 => {
                log::warn!("AV1 encoder failed to start ({error:#}); using HEVC instead");
                let rate_control = settings.rate_control.for_hevc_fallback();
                Self::open(device, EncoderSettings { codec: VideoCodec::Hevc, rate_control, ..settings })?.start(device)
            }
            result => result,
        }
    }

    fn open(device: &ID3D11Device, settings: EncoderSettings) -> Result<Self> {
        let codec = settings.codec;
        let codec_guid = match codec {
            VideoCodec::Av1 => CODEC_AV1,
            VideoCodec::Hevc => CODEC_HEVC,
            VideoCodec::H264 => bail!("H.264 encoding is not supported"),
        };
        let api = load_api()?;
        let mut enc = Encoder {
            api,
            session: ptr::null_mut(),
            codec_guid,
            av1: (codec == VideoCodec::Av1).then(Av1Output::default),
            samples: SampleConverter::new(codec)?,
            slots: Vec::new(),
            queue: OutputQueue::default(),
            settings,
            force_idr: false,
            lock_waits: LockWaits::new(),
        };

        let mut open = NV_ENC_OPEN_ENCODE_SESSION_EX_PARAMS {
            version: OPEN_SESSION_VER,
            deviceType: NV_ENC_DEVICE_TYPE_DIRECTX,
            device: device.as_raw(),
            apiVersion: API_VERSION,
            ..unsafe { std::mem::zeroed() }
        };
        let mut session = ptr::null_mut();
        check(call!(enc.nvEncOpenEncodeSessionEx(&mut open, &mut session)), "open session")?;
        enc.session = session;

        Ok(enc)
    }

    fn start(mut self, device: &ID3D11Device) -> Result<Self> {
        if !self.supports(&self.codec_guid)? {
            bail!("this GPU or driver can't encode {}", self.codec().label());
        }
        let max_b = self.cap(NV_ENC_CAPS_NUM_MAX_BFRAMES).unwrap_or(0).max(0) as u32;
        let b_ref_middle =
            max_b > 0 && self.cap(NV_ENC_CAPS_SUPPORT_BFRAME_REF_MODE)? & NV_ENC_BFRAME_REF_MODE_MIDDLE != 0;
        let engines = self.cap(NV_ENC_CAPS_NUM_ENCODER_ENGINES).unwrap_or(1);
        let caps = Caps { engines, max_b, b_ref_middle };
        let requested = self.settings.rate_control;
        let mut tuning = Tuning::select(&self.settings, caps);
        while let Err((refusal, error)) = self.initialize(tuning, caps) {
            let Some(fallback) = tuning.fallback(caps, requested, refusal) else { return Err(error) };
            let failed = match refusal {
                Refusal::Preset => "preset unavailable",
                Refusal::Initialize => "initialization failed",
            };
            log::warn!(
                "{} {:?} with {} rate control: {failed} ({error:#}); retrying with {:?} and {} rate control",
                self.codec().label(),
                tuning.preset,
                tuning.rate,
                fallback.preset,
                fallback.rate
            );
            let settings = self.settings.clone();
            drop(self);
            self = Self::open(device, settings)?;
            tuning = fallback;
        }
        // What actually runs, which `rate_control` reports.
        self.settings.rate_control = tuning.rate;
        if tuning.rate != requested {
            log::warn!(
                "NVENC refused {requested} rate control; recording with flat at {} Mbps instead",
                self.settings.bitrate_bps / 1_000_000
            );
        }
        self.queue = OutputQueue::new(tuning.keep);
        for _ in 0..POOL {
            let slot = self.make_slot(device)?;
            self.slots.push(slot);
        }
        Ok(self)
    }

    /// Starts the session with `tuning`, or says where NVENC refused it.
    fn initialize(&self, tuning: Tuning, caps: Caps) -> Result<(), (Refusal, anyhow::Error)> {
        let preset = self.preset_config(tuning.preset).map_err(|e| (Refusal::Preset, e))?;
        self.configure(preset, tuning, caps).map_err(|e| (Refusal::Initialize, e))
    }

    fn preset_config(&self, preset: Preset) -> Result<NV_ENC_CONFIG> {
        let mut preset_cfg = NV_ENC_PRESET_CONFIG {
            version: PRESET_CONFIG_VER,
            presetCfg: NV_ENC_CONFIG { version: CONFIG_VER, ..unsafe { std::mem::zeroed() } },
            ..unsafe { std::mem::zeroed() }
        };
        check(
            call!(self.nvEncGetEncodePresetConfigEx(
                self.session,
                self.codec_guid,
                preset.guid(),
                NV_ENC_TUNING_INFO_HIGH_QUALITY,
                &mut preset_cfg
            )),
            "get preset config",
        )?;
        Ok(preset_cfg.presetCfg)
    }

    fn configure(&self, mut cfg: NV_ENC_CONFIG, tuning: Tuning, caps: Caps) -> Result<()> {
        let settings = &self.settings;
        let Caps { engines, max_b, .. } = caps;
        let Tuning { preset, b_frames, b_ref_middle, rate, .. } = tuning;
        let params = rate_params(settings, rate);
        log::info!(
            "NVENC {}: {engines} engine(s), {b_frames} B-frame(s) (max {max_b}), B-frame ref middle: {b_ref_middle}, {preset:?} HQ, \
             {rate} rate control (average {} Mbps, max {} Mbps, VBV {:.1} s at max{})",
            self.codec().label(),
            match params.average_bps {
                0 => "auto".to_string(),
                bps => (bps / 1_000_000).to_string(),
            },
            params.max_bps / 1_000_000,
            f64::from(params.vbv_bits) / f64::from(params.max_bps.max(1)),
            params.target_quality.map(|q| format!(", target quality {q}")).unwrap_or_default(),
        );

        cfg.version = CONFIG_VER;
        cfg.profileGUID = match self.codec() {
            VideoCodec::Av1 => AV1_PROFILE_MAIN,
            _ => HEVC_PROFILE_MAIN,
        };
        cfg.gopLength = settings.gop;
        cfg.frameIntervalP = b_frames as i32 + 1;

        configure_rate_control(&mut cfg.rcParams, params);

        if self.codec() == VideoCodec::Av1 {
            unsafe { configure_av1(&mut cfg.encodeCodecConfig.av1Config, settings, b_ref_middle) };
        } else {
            unsafe { configure_hevc(&mut cfg.encodeCodecConfig.hevcConfig, settings, b_ref_middle) };
        }

        let mut init = NV_ENC_INITIALIZE_PARAMS {
            version: INITIALIZE_PARAMS_VER,
            encodeGUID: self.codec_guid,
            presetGUID: preset.guid(),
            encodeWidth: settings.width,
            encodeHeight: settings.height,
            darWidth: settings.width,
            darHeight: settings.height,
            frameRateNum: settings.fps,
            frameRateDen: 1,
            enableEncodeAsync: 0,
            enablePTD: 1,
            encodeConfig: &mut cfg,
            maxEncodeWidth: settings.width,
            maxEncodeHeight: settings.height,
            tuningInfo: NV_ENC_TUNING_INFO_HIGH_QUALITY,
            bufferFormat: NV_ENC_BUFFER_FORMAT_ARGB,
            ..unsafe { std::mem::zeroed() }
        };
        check(call!(self.nvEncInitializeEncoder(self.session, &mut init)), "initialize")
    }

    /// Whether the GPU can encode `codec`, from the driver's own list.
    fn supports(&self, codec: &GUID) -> Result<bool> {
        let mut count = 0u32;
        check(call!(self.nvEncGetEncodeGUIDCount(self.session, &mut count)), "get codec count")?;
        let mut guids = vec![guid(0, 0, 0, [0; 8]); count as usize];
        let mut filled = 0u32;
        check(
            call!(self.nvEncGetEncodeGUIDs(self.session, guids.as_mut_ptr(), count, &mut filled)),
            "get codecs",
        )?;
        Ok(guids.iter().take(filled as usize).any(|g| same_guid(g, codec)))
    }

    fn cap(&self, cap: NV_ENC_CAPS) -> Result<i32> {
        let mut param = NV_ENC_CAPS_PARAM { version: CAPS_PARAM_VER, capsToQuery: cap, ..unsafe { std::mem::zeroed() } };
        let mut value = 0;
        check(call!(self.nvEncGetEncodeCaps(self.session, self.codec_guid, &mut param, &mut value)), "get caps")?;
        Ok(value)
    }

    /// The codec actually in use (AV1 may have fallen back to HEVC).
    pub fn codec(&self) -> VideoCodec {
        self.settings.codec
    }

    /// The rate control in use: the one asked for, or flat if NVENC refused
    /// it (an AV1 quality level is on HEVC's scale after a fallback).
    pub fn rate_control(&self) -> RateControl {
        self.settings.rate_control
    }

    /// Obtain new codec configuration before publishing the packets that provided it.
    pub fn new_config(&mut self) -> Option<CodecConfig> {
        self.samples.new_config()
    }

    fn make_slot(&mut self, device: &ID3D11Device) -> Result<Slot> {
        let desc = D3D11_TEXTURE2D_DESC {
            Width: self.settings.width,
            Height: self.settings.height,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_SHADER_RESOURCE.0) as u32,
            CPUAccessFlags: 0,
            MiscFlags: 0,
        };
        let mut texture = None;
        unsafe { device.CreateTexture2D(&desc, None, Some(&mut texture)) }.context("creating encoder input texture")?;
        let texture = texture.context("no texture")?;

        let mut reg = NV_ENC_REGISTER_RESOURCE {
            version: REGISTER_RESOURCE_VER,
            resourceType: NV_ENC_INPUT_RESOURCE_TYPE_DIRECTX,
            width: self.settings.width,
            height: self.settings.height,
            pitch: 0,
            resourceToRegister: texture.as_raw(),
            bufferFormat: NV_ENC_BUFFER_FORMAT_ARGB,
            bufferUsage: NV_ENC_INPUT_IMAGE,
            ..unsafe { std::mem::zeroed() }
        };
        check(call!(self.nvEncRegisterResource(self.session, &mut reg)), "register texture")?;

        let mut bs = NV_ENC_CREATE_BITSTREAM_BUFFER { version: CREATE_BITSTREAM_VER, ..unsafe { std::mem::zeroed() } };
        check(call!(self.nvEncCreateBitstreamBuffer(self.session, &mut bs)), "create bitstream buffer")?;

        Ok(Slot { texture, registered: reg.registeredResource, mapped: ptr::null_mut(), bitstream: bs.bitstreamBuffer })
    }

    /// The texture to fill for the next `encode` call.
    pub fn next_input(&self) -> Result<&ID3D11Texture2D> {
        let index = self.queue.input().context("encoder input pool exhausted")?;
        Ok(&self.slots[index].texture)
    }

    /// The texture most recently submitted (to repeat a frame when nothing
    /// new was captured).
    pub fn last_input(&self) -> &ID3D11Texture2D {
        &self.slots[self.queue.previous()].texture
    }

    pub fn size(&self) -> (u32, u32) {
        (self.settings.width, self.settings.height)
    }

    /// Make the next encoded frame an IDR keyframe.
    pub fn request_keyframe(&mut self) {
        self.force_idr = true;
    }

    /// Encode the texture returned by `next_input` with timestamp `pts` (HNS).
    pub fn encode(&mut self, pts: i64) -> Result<()> {
        let i = self.queue.next;
        let mut map = NV_ENC_MAP_INPUT_RESOURCE {
            version: MAP_INPUT_RESOURCE_VER,
            registeredResource: self.slots[i].registered,
            ..unsafe { std::mem::zeroed() }
        };
        check(call!(self.nvEncMapInputResource(self.session, &mut map)), "map input")?;
        self.slots[i].mapped = map.mappedResource;

        let mut pic = NV_ENC_PIC_PARAMS {
            version: PIC_PARAMS_VER,
            inputWidth: self.settings.width,
            inputHeight: self.settings.height,
            inputBuffer: map.mappedResource,
            outputBitstream: self.slots[i].bitstream,
            bufferFmt: map.mappedBufferFmt,
            pictureStruct: NV_ENC_PIC_STRUCT_FRAME,
            inputTimeStamp: pts as u64,
            encodePicFlags: if std::mem::take(&mut self.force_idr) { NV_ENC_PIC_FLAG_FORCEIDR as u32 } else { 0 },
            ..unsafe { std::mem::zeroed() }
        };
        let status = call!(self.nvEncEncodePicture(self.session, &mut pic));
        if status != NV_ENC_SUCCESS && status != NV_ENC_ERR_NEED_MORE_INPUT {
            self.unmap(i)?;
            bail!("NVENC encode failed with status {status}");
        }
        if let Some(av1) = &mut self.av1 {
            av1.pts.push_back(pts);
        }
        self.queue.submitted(status == NV_ENC_SUCCESS);
        Ok(())
    }

    pub fn readback(&mut self) -> Result<Vec<EncodedPacket>> {
        self.drain(self.queue.due())
    }

    pub fn go_idle(&mut self) -> Result<()> {
        self.drain(self.queue.released())?;
        self.request_keyframe();
        Ok(())
    }

    fn unmap(&mut self, index: usize) -> Result<()> {
        check(call!(self.nvEncUnmapInputResource(self.session, self.slots[index].mapped)), "unmap input")?;
        self.slots[index].mapped = ptr::null_mut();
        Ok(())
    }

    fn drain(&mut self, count: usize) -> Result<Vec<EncodedPacket>> {
        if count == 0 {
            return Ok(Vec::new());
        }
        let batch_start = Instant::now();
        let mut out = Vec::with_capacity(count);
        let batch = self.queue.take(count);
        for index in batch.clone() {
            let mut lock = NV_ENC_LOCK_BITSTREAM {
                version: LOCK_BITSTREAM_VER,
                outputBitstream: self.slots[index].bitstream,
                ..unsafe { std::mem::zeroed() }
            };
            // Synchronous mode: this blocks until the frame is encoded.
            let start = Instant::now();
            let locked = call!(self.nvEncLockBitstream(self.session, &mut lock));
            self.lock_waits.add(start, Instant::now());
            check(locked, "lock bitstream")?;
            let data = unsafe {
                std::slice::from_raw_parts(lock.bitstreamBufferPtr as *const u8, lock.bitstreamSizeInBytes as usize)
            };
            let taken = match &mut self.av1 {
                Some(av1) => av1.take(data, &lock, &mut self.samples, &mut out),
                None => self.samples.convert(data).map(|sample| {
                    out.push(EncodedPacket {
                        data: sample,
                        pts: lock.outputTimeStamp as i64,
                        keyframe: lock.pictureType == NV_ENC_PIC_TYPE_IDR,
                    })
                }),
            };
            check(call!(self.nvEncUnlockBitstream(self.session, self.slots[index].bitstream)), "unlock bitstream")?;
            taken?;
        }
        for index in batch {
            self.unmap(index)?;
        }
        self.lock_waits.finish_batch(batch_start, Instant::now());
        Ok(out)
    }

    /// Flush frames held back for B-frame reordering.
    pub fn flush(&mut self) -> Result<Vec<EncodedPacket>> {
        if self.queue.pending() == 0 {
            return Ok(Vec::new());
        }
        let mut pic = NV_ENC_PIC_PARAMS {
            version: PIC_PARAMS_VER,
            encodePicFlags: NV_ENC_PIC_FLAG_EOS as u32,
            ..unsafe { std::mem::zeroed() }
        };
        check(call!(self.nvEncEncodePicture(self.session, &mut pic)), "flush")?;
        let out = self.drain(self.queue.pending())?;
        if let Some(av1) = &mut self.av1 {
            if av1.units.pending() > 0 || !av1.pts.is_empty() {
                log::warn!(
                    "AV1 flush left {} byte(s) with no shown frame and {} timestamp(s) unused",
                    av1.units.pending(),
                    av1.pts.len()
                );
            }
            av1.units.clear();
            av1.pts.clear();
        }
        Ok(out)
    }
}

impl Av1Output {
    /// Regroups one output buffer into temporal units, stamps each with the
    /// oldest unused input timestamp, and converts it to a sample.
    fn take(
        &mut self,
        data: &[u8],
        lock: &NV_ENC_LOCK_BITSTREAM,
        samples: &mut SampleConverter,
        out: &mut Vec<EncodedPacket>,
    ) -> Result<()> {
        let units = samples.convert_av1_buffer(&mut self.units, data).context("reading NVENC AV1 output")?;
        if !self.logged_layout && (units.len() != 1 || self.pts.front() != Some(&(lock.outputTimeStamp as i64))) {
            // Expected with B-frames if NVENC returns one coded frame per
            // buffer; harmless either way, but worth seeing in the log once.
            log::info!(
                "NVENC AV1: a {}-byte buffer (picture type {}, timestamp {}) made {} temporal unit(s); regrouping",
                data.len(),
                lock.pictureType,
                lock.outputTimeStamp,
                units.len()
            );
            self.logged_layout = true;
        }
        for unit in units {
            let pts = self.pts.pop_front().context("NVENC AV1 produced more shown frames than inputs")?;
            let keyframe = is_sync_sample(&unit);
            out.push(EncodedPacket { data: unit, pts, keyframe });
        }
        Ok(())
    }
}

/// HEVC: Main or Main10, a keyframe (IDR with VPS/SPS/PPS) every GOP,
/// BT.709 limited range.
unsafe fn configure_hevc(hevc: &mut NV_ENC_CONFIG_HEVC, settings: &EncoderSettings, b_ref_middle: bool) {
    hevc.idrPeriod = settings.gop;
    hevc.set_repeatSPSPPS(1); // every IDR carries VPS/SPS/PPS, so any clip is self-contained
    hevc.set_chromaFormatIDC(1);
    hevc.inputBitDepth = NV_ENC_BIT_DEPTH_8;
    hevc.outputBitDepth = NV_ENC_BIT_DEPTH_8;
    if b_ref_middle {
        hevc.useBFramesAsRef = NV_ENC_BFRAME_REF_MODE_MIDDLE;
    }
    let vui = &mut hevc.hevcVUIParameters;
    vui.videoSignalTypePresentFlag = 1;
    vui.videoFormat = NV_ENC_VUI_VIDEO_FORMAT_UNSPECIFIED;
    vui.videoFullRangeFlag = 0;
    vui.colourDescriptionPresentFlag = 1;
    vui.colourPrimaries = NV_ENC_VUI_COLOR_PRIMARIES_BT709;
    vui.transferCharacteristics = NV_ENC_VUI_TRANSFER_CHARACTERISTIC_BT709;
    vui.colourMatrix = NV_ENC_VUI_MATRIX_COEFFS_BT709;
}

/// AV1: 8-bit 4:2:0, a key frame every GOP with the sequence header
/// repeated on it (so any clip is self-contained), BT.709 limited range,
/// low-overhead OBUs (not Annex B). Level, tier, tiles and partition sizes
/// stay at the preset's automatic choices: at 1440p one tile is legal, and
/// NVENC picks tiles itself when it splits a frame across engines.
unsafe fn configure_av1(av1: &mut NV_ENC_CONFIG_AV1, settings: &EncoderSettings, b_ref_middle: bool) {
    av1.idrPeriod = settings.gop;
    av1.set_outputAnnexBFormat(0);
    av1.set_disableSeqHdr(0);
    av1.set_repeatSeqHdr(1);
    av1.set_enableIntraRefresh(0);
    av1.set_chromaFormatIDC(1);
    av1.inputBitDepth = NV_ENC_BIT_DEPTH_8;
    av1.outputBitDepth = NV_ENC_BIT_DEPTH_8;
    if b_ref_middle {
        av1.useBFramesAsRef = NV_ENC_BFRAME_REF_MODE_MIDDLE;
    }
    av1.colorPrimaries = NV_ENC_VUI_COLOR_PRIMARIES_BT709;
    av1.transferCharacteristics = NV_ENC_VUI_TRANSFER_CHARACTERISTIC_BT709;
    av1.matrixCoefficients = NV_ENC_VUI_MATRIX_COEFFS_BT709;
    av1.colorRange = 0; // limited (studio swing)
    av1.chromaSamplePosition = 0; // unknown, as the HEVC stream leaves it
}

impl Drop for Encoder {
    fn drop(&mut self) {
        let _ = self.flush();
        unsafe {
            for slot in &self.slots {
                if !slot.mapped.is_null() && let Some(unmap) = self.api.nvEncUnmapInputResource {
                    unmap(self.session, slot.mapped);
                }
                if let Some(f) = self.api.nvEncUnregisterResource {
                    f(self.session, slot.registered);
                }
                if let Some(f) = self.api.nvEncDestroyBitstreamBuffer {
                    f(self.session, slot.bitstream);
                }
            }
            if !self.session.is_null() {
                if let Some(f) = self.api.nvEncDestroyEncoder {
                    f(self.session);
                }
            }
        }
    }
}

fn load_api() -> Result<NV_ENCODE_API_FUNCTION_LIST> {
    unsafe {
        // Only from System32, where the driver installs it.
        let lib = LoadLibraryExW(w!("nvEncodeAPI64.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32)
            .context("NVIDIA encoder (nvEncodeAPI64.dll) not found; is the NVIDIA driver installed?")?;
        let max = GetProcAddress(lib, PCSTR(c"NvEncodeAPIGetMaxSupportedVersion".as_ptr() as _))
            .context("NvEncodeAPIGetMaxSupportedVersion missing")?;
        let max: MaxVersionFn = std::mem::transmute(max);
        let mut version = 0u32;
        check(max(&mut version), "get max version")?;
        let have = (version >> 4, version & 0xf);
        if have < (NVENCAPI_MAJOR_VERSION, NVENCAPI_MINOR_VERSION) {
            bail!(
                "NVIDIA driver supports NVENC API {}.{}; glean needs {}.{} (driver 570 or newer)",
                have.0,
                have.1,
                NVENCAPI_MAJOR_VERSION,
                NVENCAPI_MINOR_VERSION
            );
        }
        let create = GetProcAddress(lib, PCSTR(c"NvEncodeAPICreateInstance".as_ptr() as _))
            .context("NvEncodeAPICreateInstance missing")?;
        let create: CreateInstanceFn = std::mem::transmute(create);
        let mut list: NV_ENCODE_API_FUNCTION_LIST = std::mem::zeroed();
        list.version = FUNCTION_LIST_VER;
        check(create(&mut list), "create instance")?;
        Ok(list)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SETTINGS: EncoderSettings = EncoderSettings {
        codec: VideoCodec::Av1,
        width: 2560,
        height: 1440,
        fps: 120,
        bitrate_bps: 150_000_000,
        rate_control: RateControl::Flat,
        gop: 120,
    };
    const CAPS: Caps = Caps { engines: 3, max_b: 31, b_ref_middle: true };
    const STANDARD: Tuning = Tuning { preset: Preset::P5, b_frames: 2, b_ref_middle: true, keep: 0, rate: RateControl::Flat };
    const FAST: Tuning =
        Tuning { preset: Preset::P3, b_frames: 0, b_ref_middle: false, keep: READBACK_DELAY - 1, rate: RateControl::Flat };

    #[test]
    #[ignore = "requires a Windows NVIDIA adapter with AV1 and HEVC, and ffmpeg"]
    fn hardware_readback_roundtrip() -> Result<()> {
        use crate::media::{HNS_PER_SECOND, Packet, StreamId, VideoParams};
        use crate::mux::{Clip, write_mp4};
        use std::io::Write;
        use std::process::{Command, Stdio};

        let (device, context) = crate::platform::video::create_device()?;
        let duration = HNS_PER_SECOND / i64::from(SETTINGS.fps);
        let mut pixels = vec![0xff303030u32; (SETTINGS.width * SETTINGS.height) as usize];
        for codec in [VideoCodec::Av1, VideoCodec::Hevc] {
            for length in [1usize, 2, 3, 4, 5, 6, 7, 8, 120, 121, 122, 123, 124] {
                let mut enc = Encoder::new(&device, EncoderSettings { codec, ..SETTINGS })?;
                assert_eq!(enc.codec(), codec);
                let mut outputs = Vec::new();
                for tick in 0..length {
                    outputs.extend(enc.readback()?);
                    let input = enc.next_input()?;
                    if tick == 41 {
                        unsafe { context.CopyResource(input, enc.last_input()) };
                    } else {
                        for row in pixels.chunks_exact_mut(SETTINGS.width as usize).take(40) {
                            for bit in 0..8 {
                                let value = if tick & (1 << bit) == 0 { 0xff000000 } else { 0xffffffff };
                                row[bit * 32..(bit + 1) * 32].fill(value);
                            }
                        }
                        unsafe {
                            context.UpdateSubresource(input, 0, None, pixels.as_ptr().cast(), SETTINGS.width * 4, 0);
                        }
                    }
                    if tick == 53 {
                        enc.request_keyframe();
                    }
                    enc.encode(tick as i64 * duration)?;
                }
                let before = outputs.len();
                outputs.extend(enc.flush()?);
                assert!(enc.flush()?.is_empty());
                if codec == VideoCodec::Av1 {
                    assert_eq!(length - before, length.min(READBACK_DELAY));
                }
                assert_eq!(outputs.len(), length);
                assert!(outputs.iter().all(|packet| !packet.data.is_empty()));
                if length > 53 {
                    assert!(outputs.iter().any(|packet| packet.pts == 53 * duration && packet.keyframe));
                }
                let mut pts: Vec<_> = outputs.iter().map(|packet| packet.pts).collect();
                if codec == VideoCodec::Hevc {
                    pts.sort_unstable();
                }
                assert_eq!(pts, (0..length as i64).map(|tick| tick * duration).collect::<Vec<_>>());
                let video = VideoParams {
                    codec, width: SETTINGS.width, height: SETTINGS.height, fps: SETTINGS.fps,
                    config: enc.new_config().context("missing codec config")?,
                };
                let packets: Vec<_> = outputs.into_iter().map(|packet| Packet {
                    stream: StreamId::Video, pts: packet.pts, duration, data: packet.data.into(), keyframe: packet.keyframe,
                }).collect();
                let mut mp4 = Vec::new();
                write_mp4(&mut mp4, &Clip { video: &video, audio: &[], packets: &packets })?;
                let mut decoder = Command::new("ffmpeg").args([
                    "-v", "error", "-xerror", "-i", "pipe:0", "-vf", "crop=256:40:0:0,scale=8:1:flags=area,format=gray",
                    "-fps_mode", "passthrough", "-f", "rawvideo", "pipe:1",
                ]).stdin(Stdio::piped()).stdout(Stdio::piped()).spawn()?;
                decoder.stdin.take().unwrap().write_all(&mp4)?;
                let decoded = decoder.wait_with_output()?;
                assert!(decoded.status.success());
                assert_eq!(decoded.stdout.len(), length * 8);
                for (tick, marker) in decoded.stdout.chunks_exact(8).enumerate() {
                    let expected = if tick == 41 { 40 } else { tick };
                    for (bit, pixel) in marker.iter().enumerate() {
                        let white = expected & (1 << bit) != 0;
                        assert!(if white { *pixel >= 223 } else { *pixel <= 32 }, "{codec:?} {length} tick {tick}: {marker:?}");
                    }
                }
            }
        }
        Ok(())
    }

    /// One encode of an easy stretch (a still picture with a small counter)
    /// followed by a hard one (a full-screen zone plate whose rings and
    /// centre move every frame: fine detail no motion search can predict).
    struct SceneRun {
        /// Mbps over the easy stretch without its first second, and over
        /// the three seconds after the cut's.
        easy_mbps: f64,
        hard_mbps: f64,
        /// Mbps over the hard stretch's last four seconds.
        settled_mbps: f64,
        /// The largest one-second (fps-frame) window anywhere in the run.
        worst_second_mbps: f64,
        /// The rate control the encoder actually started with.
        applied: RateControl,
    }

    const SCENE_SECONDS: usize = 4;

    fn encode_scenes(
        device: &ID3D11Device,
        context: &windows::Win32::Graphics::Direct3D11::ID3D11DeviceContext,
        settings: EncoderSettings,
        hard_seconds: usize,
    ) -> Result<SceneRun> {
        use crate::media::{HNS_PER_SECOND, Packet, StreamId, VideoParams};
        use crate::mux::{Clip, write_mp4};
        use std::io::Write;
        use std::process::{Command, Stdio};

        let (w, h, fps) = (settings.width as usize, settings.height as usize, settings.fps as usize);
        let codec = settings.codec;
        let duration = HNS_PER_SECOND / settings.fps as i64;
        let easy_frames = SCENE_SECONDS * fps;
        let frames = easy_frames + hard_seconds * fps;
        let wave: Vec<u32> =
            (0..256).map(|i| (127.5 + 127.5 * (i as f64 * std::f64::consts::TAU / 256.0).sin()) as u32).collect();
        let mut pixels = vec![0xff505050u32; w * h];
        let mut enc = Encoder::new(device, settings)?;
        assert_eq!(enc.codec(), codec);
        let applied = enc.rate_control();
        let mut outputs = Vec::new();
        for tick in 0..frames {
            outputs.extend(enc.readback()?);
            if tick < easy_frames {
                // Easy: the same grey picture, a 64x8 counter in the corner.
                for row in pixels.chunks_exact_mut(w).take(8) {
                    for bit in 0..8 {
                        row[bit * 8..(bit + 1) * 8].fill(if tick & (1 << bit) == 0 { 0xff000000 } else { 0xffffffff });
                    }
                }
            } else {
                let t = tick as f64 / fps as f64;
                let (cx, cy) = (w as f64 * (0.5 + 0.3 * (t * 1.7).cos()), h as f64 * (0.5 + 0.3 * (t * 2.3).sin()));
                let xx: Vec<u64> = (0..w).map(|x| ((x as f64 - cx).powi(2)) as u64).collect();
                let yy: Vec<u64> = (0..h).map(|y| ((y as f64 - cy).powi(2)) as u64).collect();
                let phase = (tick * 23) as u64;
                for (y, row) in pixels.chunks_exact_mut(w).enumerate() {
                    for (x, pixel) in row.iter_mut().enumerate() {
                        let r = (xx[x] + yy[y]) >> 6;
                        let at = |shift: u64| wave[((r >> shift).wrapping_add(phase) & 0xff) as usize];
                        *pixel = 0xff000000 | at(0) << 16 | at(1) << 8 | at(2);
                    }
                }
            }
            let input = enc.next_input()?;
            unsafe { context.UpdateSubresource(input, 0, None, pixels.as_ptr().cast(), w as u32 * 4, 0) };
            enc.encode(tick as i64 * duration)?;
        }
        outputs.extend(enc.flush()?);
        assert_eq!(outputs.len(), frames);

        let mut bytes = vec![0usize; frames];
        for packet in &outputs {
            bytes[(packet.pts / duration) as usize] += packet.data.len();
        }
        let mbps = |range: std::ops::Range<usize>| {
            bytes[range.clone()].iter().sum::<usize>() as f64 * 8.0 / 1e6 / (range.len() as f64 / fps as f64)
        };
        let half = easy_frames;
        let run = SceneRun {
            easy_mbps: mbps(fps..half),
            hard_mbps: mbps(half + fps..half + 4 * fps),
            settled_mbps: mbps(frames - 4 * fps..frames),
            worst_second_mbps: (0..=frames - fps).map(|start| mbps(start..start + fps)).fold(0.0, f64::max),
            applied,
        };

        let video = VideoParams {
            codec,
            width: w as u32,
            height: h as u32,
            fps: fps as u32,
            config: enc.new_config().context("missing codec config")?,
        };
        let packets: Vec<_> = outputs
            .into_iter()
            .map(|packet| Packet {
                stream: StreamId::Video,
                pts: packet.pts,
                duration,
                data: packet.data.into(),
                keyframe: packet.keyframe,
            })
            .collect();
        let mut mp4 = Vec::new();
        write_mp4(&mut mp4, &Clip { video: &video, audio: &[], packets: &packets })?;
        let mut decoder = Command::new("ffmpeg")
            .args([
                "-v", "error", "-xerror", "-i", "pipe:0", "-vf", "scale=1:1,format=gray", "-fps_mode", "passthrough",
                "-f", "rawvideo", "pipe:1",
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()?;
        let mut stdin = decoder.stdin.take().unwrap();
        let writer = std::thread::spawn(move || stdin.write_all(&mp4));
        let decoded = decoder.wait_with_output()?;
        writer.join().unwrap()?;
        assert!(decoded.status.success(), "{codec:?} output doesn't decode");
        assert_eq!(decoded.stdout.len(), frames, "{codec:?} decoded frame count");
        Ok(run)
    }

    /// Encodes an easy stretch then a hard one in every rate-control mode
    /// at 1440p120 with a 300 Mbps ceiling, and prints the Mbps of each
    /// (run with `--nocapture` to see the table).
    #[test]
    #[ignore = "requires a Windows NVIDIA adapter with AV1 and HEVC, and ffmpeg"]
    fn hardware_rate_control_follows_the_scene() -> Result<()> {
        let (device, context) = crate::platform::video::create_device()?;
        let ceiling_mbps = 300;
        let base = EncoderSettings { bitrate_bps: ceiling_mbps * 1_000_000, ..SETTINGS };
        let ceiling = f64::from(ceiling_mbps);
        let peak = RateControl::Peak { average_mbps: ceiling_mbps / 2 };
        let quality = |level| RateControl::Quality { level };
        // Peak gets a long hard stretch, to see it settle to its average.
        let modes = [
            (VideoCodec::Av1, RateControl::Flat, 4),
            (VideoCodec::Av1, peak, 16),
            (VideoCodec::Av1, quality(15), 4),
            (VideoCodec::Av1, quality(20), 4),
            (VideoCodec::Av1, quality(RateControl::default_quality(VideoCodec::Av1)), 4),
            (VideoCodec::Av1, quality(30), 4),
            (VideoCodec::Av1, quality(40), 4),
            (VideoCodec::Hevc, RateControl::Flat, 4),
            (VideoCodec::Hevc, peak, 16),
            (VideoCodec::Hevc, quality(15), 4),
            (VideoCodec::Hevc, quality(RateControl::default_quality(VideoCodec::Hevc)), 4),
            (VideoCodec::Hevc, quality(30), 4),
        ];
        let mut quality_hard: Vec<(VideoCodec, f64)> = Vec::new();
        println!("codec | mode | hard s | easy Mbps | hard Mbps | last 4 s Mbps | worst second Mbps");
        for (codec, rate_control, hard_seconds) in modes {
            let run = encode_scenes(&device, &context, EncoderSettings { codec, rate_control, ..base.clone() }, hard_seconds)?;
            println!(
                "{} | {rate_control} | {hard_seconds} | {:.1} | {:.1} | {:.1} | {:.1}",
                codec.label(),
                run.easy_mbps,
                run.hard_mbps,
                run.settled_mbps,
                run.worst_second_mbps
            );
            let what = format!("{codec:?} {rate_control}");
            // What ran is what was asked for, not a silent fallback to flat.
            assert_eq!(run.applied, rate_control, "{what}");
            // The easy stretch costs far less than the hard one...
            assert!(run.easy_mbps * 5.0 < run.hard_mbps, "{what}: easy {:.1}, hard {:.1}", run.easy_mbps, run.hard_mbps);
            // ...and no second goes past the ceiling by more than the replay
            // buffer's 25% margin.
            assert!(run.worst_second_mbps <= ceiling * 1.25, "{what}: a second at {:.1} Mbps", run.worst_second_mbps);
            match rate_control {
                // The hard stretch is hard enough to need the whole ceiling.
                RateControl::Flat => assert!(run.hard_mbps >= ceiling * 0.9, "{what}: hard {:.1}", run.hard_mbps),
                // Peak climbs well above its average after the cut, then
                // settles back to it.
                RateControl::Peak { average_mbps } => {
                    let average = f64::from(average_mbps);
                    assert!(run.hard_mbps >= average * 1.5, "{what}: hard {:.1}", run.hard_mbps);
                    assert!((average * 0.8..=average * 1.25).contains(&run.settled_mbps), "{what}: settled {:.1}", run.settled_mbps);
                }
                RateControl::Quality { .. } => quality_hard.push((codec, run.hard_mbps)),
            }
        }
        // Per codec, finest level first: a coarser level never costs more,
        // and the finest costs far more than the coarsest.
        for codec in [VideoCodec::Av1, VideoCodec::Hevc] {
            let hard: Vec<f64> = quality_hard.iter().filter(|q| q.0 == codec).map(|q| q.1).collect();
            assert!(hard.windows(2).all(|pair| pair[1] <= pair[0] * 1.05), "{codec:?} {hard:?}");
            assert!(hard[0] >= hard[hard.len() - 1] * 2.0, "{codec:?} {hard:?}");
        }
        Ok(())
    }

    #[test]
    fn flat_rate_control_writes_what_0_4_3_wrote() {
        let size = std::mem::size_of::<NV_ENC_RC_PARAMS>();
        let bytes = |rc: &NV_ENC_RC_PARAMS| unsafe { std::slice::from_raw_parts(rc as *const _ as *const u8, size) }.to_vec();
        // A preset's rate control with every byte set, in two patterns, its
        // own quality target included, and each flag 0.4.3 sets the other
        // way round: leaving any assignment out shows.
        for fill in [0x5a, 0xa5] {
            let mut seed: NV_ENC_RC_PARAMS = unsafe { std::mem::zeroed() };
            unsafe { ptr::write_bytes(&mut seed as *mut NV_ENC_RC_PARAMS as *mut u8, fill, size) };
            seed.targetQuality = 33;
            seed.targetQualityLSB = 7;
            seed.set_enableLookahead(1);
            seed.set_enableAQ(0);
            seed.set_enableTemporalAQ(1);
            for codec in [VideoCodec::Av1, VideoCodec::Hevc] {
                for bitrate_bps in [1_000_000, 150_000_000, 1_000_000_000] {
                    // 0.4.3's assignments, frozen.
                    let mut expected = seed;
                    let rc = &mut expected;
                    rc.version = RC_PARAMS_VER;
                    rc.rateControlMode = NV_ENC_PARAMS_RC_VBR;
                    rc.averageBitRate = bitrate_bps;
                    rc.maxBitRate = bitrate_bps;
                    rc.vbvBufferSize = bitrate_bps;
                    rc.vbvInitialDelay = bitrate_bps;
                    rc.multiPass = NV_ENC_MULTI_PASS_DISABLED;
                    rc.set_enableLookahead(0);
                    rc.set_enableAQ(1);
                    rc.set_enableTemporalAQ(0);
                    // Every frozen assignment changes the seed.
                    for (field, changed) in [
                        ("version", seed.version != rc.version),
                        ("mode", seed.rateControlMode != rc.rateControlMode),
                        ("multi pass", seed.multiPass != rc.multiPass),
                        ("lookahead", seed.enableLookahead() != rc.enableLookahead()),
                        ("AQ", seed.enableAQ() != rc.enableAQ()),
                        ("temporal AQ", seed.enableTemporalAQ() != rc.enableTemporalAQ()),
                        ("average", seed.averageBitRate != rc.averageBitRate),
                        ("VBV", seed.vbvBufferSize != rc.vbvBufferSize),
                    ] {
                        assert!(changed, "{fill:#x}: the seed already has 0.4.3's {field}");
                    }

                    let settings = EncoderSettings { codec, bitrate_bps, ..SETTINGS };
                    let mut flat = seed;
                    configure_rate_control(&mut flat, rate_params(&settings, RateControl::Flat));
                    assert_eq!(bytes(&flat), bytes(&expected), "{fill:#x} {codec:?} {bitrate_bps}");
                    assert_eq!((flat.targetQuality, flat.targetQualityLSB), (33, 7));

                    // Quality mode sets its own target, and no average.
                    let mut quality = seed;
                    configure_rate_control(&mut quality, rate_params(&settings, RateControl::Quality { level: 25 }));
                    assert_eq!((quality.targetQuality, quality.targetQualityLSB, quality.averageBitRate), (25, 0, 0));
                    assert_eq!((quality.maxBitRate, quality.rateControlMode), (bitrate_bps, NV_ENC_PARAMS_RC_VBR));
                }
            }
        }
    }

    #[test]
    fn flat_rate_params_are_unchanged() {
        for codec in [VideoCodec::Av1, VideoCodec::Hevc] {
            for bitrate_bps in [1_000_000, 150_000_000, 1_000_000_000] {
                let settings = EncoderSettings { codec, bitrate_bps, ..SETTINGS };
                let flat = RateParams {
                    average_bps: bitrate_bps,
                    max_bps: bitrate_bps,
                    vbv_bits: bitrate_bps,
                    vbv_initial_bits: bitrate_bps,
                    target_quality: None,
                };
                assert_eq!(rate_params(&settings, RateControl::Flat), flat);
            }
        }
    }

    #[test]
    fn variable_modes_keep_the_ceiling_as_max() {
        for codec in [VideoCodec::Av1, VideoCodec::Hevc] {
            let settings = EncoderSettings { codec, bitrate_bps: 300_000_000, ..SETTINGS };
            let flat = rate_params(&settings, RateControl::Flat);
            let peak = rate_params(&settings, RateControl::Peak { average_mbps: 150 });
            assert_eq!(peak, RateParams { average_bps: 150_000_000, ..flat });
            let top = rate_params(&settings, RateControl::Peak { average_mbps: 300 });
            assert_eq!(top, flat);

            let quality = rate_params(&settings, RateControl::Quality { level: 30 });
            assert_eq!(quality, RateParams { average_bps: 0, target_quality: Some(30), ..flat });
            // AV1's scale goes to 63, HEVC's to 51: a level from an AV1
            // setting is clamped if the GPU falls back to HEVC.
            let finest = rate_params(&settings, RateControl::Quality { level: 63 }).target_quality;
            assert_eq!(finest, Some(if codec == VideoCodec::Hevc { 51 } else { 63 }));
        }
    }

    #[test]
    fn refused_rate_control_falls_back_to_flat_before_p5() {
        let quality = RateControl::Quality { level: 30 };
        let settings = EncoderSettings { rate_control: quality, ..SETTINGS };
        let first = Tuning::select(&settings, CAPS);
        assert_eq!(first, Tuning { rate: quality, ..FAST });
        let next = |tuning: Tuning, refusal| tuning.fallback(CAPS, quality, refusal);
        // A refused configuration: the fast path survives a refused mode...
        assert_eq!(next(first, Refusal::Initialize), Some(FAST));
        // ...if P3 is refused even with flat, it was the preset: P5 with
        // the mode, then P5 flat.
        assert_eq!(next(FAST, Refusal::Initialize), Some(Tuning { rate: quality, ..STANDARD }));
        assert_eq!(next(Tuning { rate: quality, ..STANDARD }, Refusal::Initialize), Some(STANDARD));
        assert_eq!(next(STANDARD, Refusal::Initialize), None);
        // A preset NVENC won't even describe changes preset, not mode.
        assert_eq!(next(first, Refusal::Preset), Some(Tuning { rate: quality, ..STANDARD }));
        assert_eq!(next(Tuning { rate: quality, ..STANDARD }, Refusal::Preset), None);
        // The mode refused at P3, then the P3 preset itself: P5 still gets
        // the requested mode first.
        assert_eq!(next(FAST, Refusal::Preset), Some(Tuning { rate: quality, ..STANDARD }));
        // Every ladder from the requested mode, whatever each step's refusal,
        // ends at P5 flat after trying P5 with the mode.
        for refusals in [[Refusal::Initialize; 3], [Refusal::Initialize, Refusal::Preset, Refusal::Initialize]] {
            let mut tuning = first;
            let mut tried = vec![tuning];
            for refusal in refusals {
                tuning = next(tuning, refusal).unwrap();
                tried.push(tuning);
            }
            assert_eq!(tried, [first, FAST, Tuning { rate: quality, ..STANDARD }, STANDARD], "{refusals:?}");
            assert_eq!(next(tuning, Refusal::Initialize), None);
        }
        // HEVC (P5 from the start) only drops the mode.
        let peak = RateControl::Peak { average_mbps: 75 };
        let hevc = EncoderSettings { codec: VideoCodec::Hevc, rate_control: peak, ..SETTINGS };
        let first = Tuning::select(&hevc, CAPS);
        assert_eq!(first, Tuning { rate: peak, ..STANDARD });
        assert_eq!(first.fallback(CAPS, peak, Refusal::Initialize), Some(STANDARD));
        assert_eq!(STANDARD.fallback(CAPS, peak, Refusal::Initialize), None);
        // Flat, as asked for, retries P3 as P5 either way.
        for refusal in [Refusal::Preset, Refusal::Initialize] {
            assert_eq!(FAST.fallback(CAPS, RateControl::Flat, refusal), Some(STANDARD));
            assert_eq!(STANDARD.fallback(CAPS, RateControl::Flat, refusal), None);
        }
    }

    #[test]
    fn high_rate_requires_av1_and_at_least_one_bit_per_three_pixels() {
        let select = |settings| Tuning::select(&settings, CAPS);
        assert_eq!(select(SETTINGS), FAST);
        assert_eq!(select(EncoderSettings { bitrate_bps: 147_456_000, ..SETTINGS }), FAST);
        assert_eq!(select(EncoderSettings { bitrate_bps: 147_455_999, ..SETTINGS }), STANDARD);
        assert_eq!(select(EncoderSettings { fps: 119, ..SETTINGS }), STANDARD);
        assert_eq!(select(EncoderSettings { fps: 240, ..SETTINGS }), STANDARD);
        assert_eq!(select(EncoderSettings { fps: 240, bitrate_bps: 300_000_000, ..SETTINGS }), FAST);
        assert_eq!(select(EncoderSettings { codec: VideoCodec::Hevc, ..SETTINGS }), STANDARD);
    }

    #[test]
    fn zero_b_mode_does_not_require_reordering_support() {
        for max_b in 0..=3 {
            let caps = Caps { max_b, b_ref_middle: false, ..CAPS };
            assert_eq!(Tuning::select(&SETTINGS, caps), FAST);
            let retry = FAST.fallback(caps, RateControl::Flat, Refusal::Initialize).unwrap();
            assert_eq!(retry, Tuning { b_frames: max_b.min(2), b_ref_middle: false, ..STANDARD });
        }
    }

    #[test]
    fn only_p3_has_a_distinct_av1_retry() {
        let single = Caps { engines: 1, ..CAPS };
        let uhd = EncoderSettings { width: 3840, height: 2160, bitrate_bps: 400_000_000, ..SETTINGS };
        let tuning = Tuning::select(&uhd, single);
        assert_eq!(tuning, Tuning { preset: Preset::P4, ..STANDARD });
        let flat = |tuning: Tuning, caps| tuning.fallback(caps, RateControl::Flat, Refusal::Initialize);
        assert_eq!(flat(tuning, single), None);
        assert_eq!(flat(STANDARD, CAPS), None);
        assert_eq!(flat(FAST, CAPS), Some(STANDARD));
    }
}
