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
    /// The ceiling: every rate-control mode stays under it.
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

/// How long peak mode may run at the ceiling, in seconds of the ceiling.
const PEAK_VBV_SECONDS: u32 = 2;

/// `seconds` of `bps`, in bits, saturating at what NVENC can take.
fn seconds_at(bps: u32, seconds: u32) -> u32 {
    bps.saturating_mul(seconds)
}

/// Picks the rate-control numbers for `rate` at `settings`' ceiling.
fn rate_params(settings: &EncoderSettings, rate: RateControl) -> RateParams {
    let ceiling = settings.bitrate_bps;
    match rate {
        // The bitrate the user sets is a ceiling, not a target to
        // overshoot: busy scenes run at it, and easy ones (the desktop) use
        // less. With a one-second VBV buffer at that rate, no second of
        // video is bigger than the setting allows.
        RateControl::Flat => RateParams {
            average_bps: ceiling,
            max_bps: ceiling,
            vbv_bits: ceiling,
            vbv_initial_bits: ceiling,
            target_quality: None,
        },
        RateControl::Peak { average_mbps } => {
            let window = seconds_at(ceiling, PEAK_VBV_SECONDS);
            RateParams {
                average_bps: average_mbps.saturating_mul(1_000_000).min(ceiling),
                max_bps: ceiling,
                vbv_bits: window,
                vbv_initial_bits: window,
                target_quality: None,
            }
        }
        RateControl::Quality { level } => {
            let max = if settings.codec == VideoCodec::Hevc { 51 } else { 63 };
            RateParams {
                average_bps: 0,
                max_bps: ceiling,
                vbv_bits: ceiling,
                vbv_initial_bits: ceiling,
                target_quality: Some(level.clamp(1, max) as u8),
            }
        }
    }
}

impl Tuning {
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

    /// What to try when NVENC refuses this: first flat rate control with
    /// the same preset (so a refused variable mode doesn't also cost the
    /// fast path), then P5 in place of P3.
    fn fallback(self, caps: Caps) -> Option<Self> {
        if self.rate != RateControl::Flat {
            return Some(Self { rate: RateControl::Flat, ..self });
        }
        (self.preset == Preset::P3).then(|| Self::with_reordering(Preset::P5, caps, RateControl::Flat))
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
                Self::open(device, EncoderSettings { codec: VideoCodec::Hevc, ..settings })?.start(device)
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
        let mut tuning = Tuning::select(&self.settings, caps);
        while let Err(error) = self.initialize(tuning, caps) {
            let Some(fallback) = tuning.fallback(caps) else { return Err(error) };
            if fallback.rate != tuning.rate {
                log::warn!(
                    "NVENC refused {} rate control ({error:#}); using flat at {} Mbps instead",
                    tuning.rate,
                    self.settings.bitrate_bps / 1_000_000
                );
            } else {
                log::warn!("AV1 P3 initialization failed ({error:#}); retrying with P5");
            }
            let settings = self.settings.clone();
            drop(self);
            self = Self::open(device, settings)?;
            tuning = fallback;
        }
        self.queue = OutputQueue::new(tuning.keep);
        for _ in 0..POOL {
            let slot = self.make_slot(device)?;
            self.slots.push(slot);
        }
        Ok(self)
    }

    fn initialize(&self, tuning: Tuning, caps: Caps) -> Result<()> {
        let settings = &self.settings;
        let Caps { engines, max_b, .. } = caps;
        let Tuning { preset, b_frames, b_ref_middle, rate, .. } = tuning;
        let params = rate_params(settings, rate);
        #[cfg(test)]
        let params = experiment::apply(params);
        log::info!(
            "NVENC {}: {engines} engine(s), {b_frames} B-frame(s) (max {max_b}), B-frame ref middle: {b_ref_middle}, {preset:?} HQ,              {rate} rate control (average {} Mbps, max {} Mbps, VBV {:.1} s at max{})",
            self.codec().label(),
            params.average_bps / 1_000_000,
            params.max_bps / 1_000_000,
            f64::from(params.vbv_bits) / f64::from(params.max_bps.max(1)),
            params.target_quality.map(|q| format!(", target quality {q}")).unwrap_or_default(),
        );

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
        let mut cfg = preset_cfg.presetCfg;
        cfg.version = CONFIG_VER;
        cfg.profileGUID = match self.codec() {
            VideoCodec::Av1 => AV1_PROFILE_MAIN,
            _ => HEVC_PROFILE_MAIN,
        };
        cfg.gopLength = settings.gop;
        cfg.frameIntervalP = b_frames as i32 + 1;

        let rc = &mut cfg.rcParams;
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
mod experiment {
    // TEMPORARY: GLEAN_RC_EXP="avg,max,vbv,init,tq" overrides (empty = keep).
    pub fn apply(mut p: super::RateParams) -> super::RateParams {
        let Ok(v) = std::env::var("GLEAN_RC_EXP") else { return p };
        let f: Vec<&str> = v.split(',').collect();
        let g = |i: usize| f.get(i).filter(|x| !x.is_empty()).map(|x| x.parse::<u32>().unwrap());
        if let Some(x) = g(0) { p.average_bps = x }
        if let Some(x) = g(1) { p.max_bps = x }
        if let Some(x) = g(2) { p.vbv_bits = x }
        if let Some(x) = g(3) { p.vbv_initial_bits = x }
        if let Some(x) = g(4) { p.target_quality = Some(x as u8) }
        p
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
            let retry = FAST.fallback(caps).unwrap();
            assert_eq!(retry, Tuning { b_frames: max_b.min(2), b_ref_middle: false, ..STANDARD });
        }
    }

    #[test]
    fn only_p3_has_a_distinct_av1_retry() {
        let single = Caps { engines: 1, ..CAPS };
        let uhd = EncoderSettings { width: 3840, height: 2160, bitrate_bps: 400_000_000, ..SETTINGS };
        let tuning = Tuning::select(&uhd, single);
        assert_eq!(tuning, Tuning { preset: Preset::P4, ..STANDARD });
        assert_eq!(tuning.fallback(single), None);
        assert_eq!(STANDARD.fallback(CAPS), None);
        assert_eq!(FAST.fallback(CAPS), Some(STANDARD));
    }

    /// Bits per one-second stretch of a synthetic recording: an easy,
    /// almost still desktop, then a hard scene (fine detail panning fast
    /// under fresh grain every frame).
    struct Measured {
        easy_mbps: f64,
        hard_mbps: f64,
        /// The largest one-second window anywhere, in Mbps.
        peak_window_mbps: f64,
        /// Mbps of each second, in order.
        seconds: Vec<f64>,
    }

    const EASY_SECONDS: usize = 3;
    const HARD_SECONDS: usize = 6;

    struct Scene {
        width: usize,
        height: usize,
        detail: Vec<u32>,
        grain: Vec<Vec<u32>>,
        desktop: Vec<u32>,
    }

    const PAN: usize = 256;

    impl Scene {
        fn new(width: usize, height: usize, grain_mask: u32) -> Self {
            let mut state = 0x9e3779b97f4a7c15u64;
            let mut next = move || {
                state ^= state << 13;
                state ^= state >> 7;
                state ^= state << 17;
                state
            };
            let (w, h) = (width + PAN, height + PAN);
            // Fine detail: noise blurred over two pixels, like foliage or gravel.
            let raw: Vec<u32> = (0..w * h).map(|_| next() as u32).collect();
            let detail = (0..w * h)
                .map(|i| {
                    let j = if i % w + 1 < w { i + 1 } else { i };
                    let k = if i + w < w * h { i + w } else { i };
                    let mut px = 0xff000000u32;
                    for shift in [0, 8, 16] {
                        let c = |v: u32| (v >> shift) & 0xff;
                        px |= ((c(raw[i]) * 2 + c(raw[j]) + c(raw[k])) / 4) << shift;
                    }
                    px
                })
                .collect();
            let grain = (0..7).map(|_| (0..width * height).map(|_| next() as u32 & grain_mask).collect()).collect();
            let desktop = (0..width * height)
                .map(|i| {
                    let (x, y) = (i % width, i / width);
                    if y < 40 { 0xff202020 } else if (x / 160 + y / 90) % 5 == 0 { 0xffd0d0d0 } else { 0xff3a5f8a }
                })
                .collect();
            Self { width, height, detail, grain, desktop }
        }

        fn easy(&self, tick: usize, out: &mut [u32]) {
            out.copy_from_slice(&self.desktop);
            // A blinking cursor: the screen is almost, not entirely, still.
            if tick / 60 % 2 == 0 {
                for row in out.chunks_exact_mut(self.width).skip(600).take(20) {
                    row[1200..1202].fill(0xffffffff);
                }
            }
        }

        fn hard(&self, tick: usize, out: &mut [u32]) {
            let w = self.width + PAN;
            let (dx, dy) = (tick * 7 % PAN, tick * 3 % PAN);
            let grain = &self.grain[tick % self.grain.len()];
            for (y, row) in out.chunks_exact_mut(self.width).enumerate() {
                let src = &self.detail[(y + dy) * w + dx..][..self.width];
                let g = &grain[y * self.width..][..self.width];
                for ((o, s), g) in row.iter_mut().zip(src).zip(g) {
                    *o = s ^ g;
                }
            }
        }
    }

    fn measure(device: &ID3D11Device, context: &windows::Win32::Graphics::Direct3D11::ID3D11DeviceContext, scene: &Scene, settings: EncoderSettings) -> Result<Measured> {
        use crate::media::{HNS_PER_SECOND, Packet, StreamId, VideoParams};
        use crate::mux::{Clip, write_mp4};
        use std::io::Write;
        use std::process::{Command, Stdio};

        let fps = settings.fps as usize;
        let duration = HNS_PER_SECOND / settings.fps as i64;
        let mut enc = Encoder::new(device, settings.clone())?;
        assert_eq!(enc.codec(), settings.codec);
        let mut pixels = vec![0u32; scene.width * scene.height];
        let total = (EASY_SECONDS + HARD_SECONDS) * fps;
        let mut outputs = Vec::new();
        for tick in 0..total {
            outputs.extend(enc.readback()?);
            if tick < EASY_SECONDS * fps { scene.easy(tick, &mut pixels) } else { scene.hard(tick, &mut pixels) }
            let input = enc.next_input()?;
            unsafe { context.UpdateSubresource(input, 0, None, pixels.as_ptr().cast(), scene.width as u32 * 4, 0) };
            enc.encode(tick as i64 * duration)?;
        }
        outputs.extend(enc.flush()?);
        assert_eq!(outputs.len(), total);
        let mut bytes = vec![0usize; total];
        for packet in &outputs {
            bytes[(packet.pts / duration) as usize] += packet.data.len();
        }
        let mbps = |frames: &[usize]| frames.iter().sum::<usize>() as f64 * 8.0 / (frames.len() as f64 / fps as f64) / 1e6;
        let seconds = bytes.chunks(fps).map(mbps).collect();
        let peak_window_mbps = bytes.windows(fps).map(mbps).fold(0.0, f64::max);
        // The first second of each stretch settles; measure the rest.
        let easy_mbps = mbps(&bytes[fps..EASY_SECONDS * fps]);
        let hard_mbps = mbps(&bytes[(EASY_SECONDS + 1) * fps..]);

        let video = VideoParams {
            codec: settings.codec, width: settings.width, height: settings.height, fps: settings.fps,
            config: enc.new_config().context("missing codec config")?,
        };
        let packets: Vec<_> = outputs.into_iter().map(|packet| Packet {
            stream: StreamId::Video, pts: packet.pts, duration, data: packet.data.into(), keyframe: packet.keyframe,
        }).collect();
        let mut mp4 = Vec::new();
        write_mp4(&mut mp4, &Clip { video: &video, audio: &[], packets: &packets })?;
        let mut decoder = Command::new("ffmpeg").args([
            "-v", "error", "-xerror", "-i", "pipe:0", "-vf", "scale=8:1,format=gray", "-fps_mode", "passthrough", "-f", "rawvideo", "pipe:1",
        ]).stdin(Stdio::piped()).stdout(Stdio::piped()).spawn()?;
        let mut stdin = decoder.stdin.take().unwrap();
        let writer = std::thread::spawn(move || stdin.write_all(&mp4));
        let decoded = decoder.wait_with_output()?;
        writer.join().unwrap()?;
        assert!(decoded.status.success(), "{:?} {}: decode failed", settings.codec, settings.rate_control);
        assert_eq!(decoded.stdout.len(), total * 8, "{:?} {}: decoded frames", settings.codec, settings.rate_control);
        Ok(Measured { easy_mbps, hard_mbps, peak_window_mbps, seconds })
    }

    #[test]
    #[ignore = "exploration"]
    fn hardware_explore() -> Result<()> {
        let (device, context) = crate::platform::video::create_device()?;
        let grain = u32::from_str_radix(&std::env::var("GRAIN").unwrap_or("0f0f0f".into()), 16)?;
        let scene = Scene::new(2560, 1440, grain);
        let codec = if std::env::var("HEVC").is_ok() { VideoCodec::Hevc } else { VideoCodec::Av1 };
        let mode = std::env::var("MODE").unwrap_or("flat".into());
        let ceiling: u32 = std::env::var("CEIL").map(|v| v.parse().unwrap()).unwrap_or(300);
        let rate_control = match mode.as_str() {
            "flat" => RateControl::Flat,
            "peak" => RateControl::Peak { average_mbps: std::env::var("AVG").map(|v| v.parse().unwrap()).unwrap_or(ceiling / 2) },
            q => RateControl::Quality { level: q.parse()? },
        };
        let settings = EncoderSettings { codec, width: 2560, height: 1440, fps: 120, bitrate_bps: ceiling * 1_000_000, rate_control, gop: 120 };
        let m = measure(&device, &context, &scene, settings)?;
        println!(
            "RESULT {codec:?} {mode} exp={:?}: easy {:.1} hard {:.1} peak1s {:.1} seconds {:?}",
            std::env::var("GLEAN_RC_EXP").ok(), m.easy_mbps, m.hard_mbps, m.peak_window_mbps,
            m.seconds.iter().map(|s| s.round() as i64).collect::<Vec<_>>()
        );
        Ok(())
    }
}
