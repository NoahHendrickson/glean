//! NVENC, driven directly through `nvEncodeAPI64.dll` from the installed
//! NVIDIA driver. Frames stay on the GPU: glean's own D3D11 textures are
//! registered with the encoder and encoded in place.
//!
//! Synchronous mode: `encode` returns the packets that became ready, in
//! decode order (with B-frames, some calls return nothing and a later one
//! returns several).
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

/// Input textures in flight. Must exceed the B-frame reorder depth.
const POOL: usize = 8;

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
    pub bitrate_bps: u32,
    /// Keyframe interval in frames. Clips start on a keyframe, so this is
    /// the granularity of the clip start.
    pub gop: u32,
}

impl EncoderSettings {
    fn pixel_rate(&self) -> u64 {
        u64::from(self.width) * u64::from(self.height) * u64::from(self.fps)
    }

    fn high_rate_av1(&self) -> bool {
        self.codec == VideoCodec::Av1 && self.fps >= 120 && u64::from(self.bitrate_bps) * 3 >= self.pixel_rate()
    }
}

fn preset_and_b_frames(
    pixel_rate: u64,
    engines: i32,
    high_rate_av1: bool,
    max_b: u32,
    b_ref_middle: bool,
) -> (GUID, &'static str, u32) {
    if engines <= 1 && pixel_rate > 3840 * 2160 * 100 {
        (PRESET_P4, "P4", max_b.min(2))
    } else if high_rate_av1 && max_b >= 3 && b_ref_middle {
        (PRESET_P3, "P3", 3)
    } else {
        (PRESET_P5, "P5", max_b.min(2))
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

/// How long `nvEncLockBitstream` blocks, measured to decide whether async
/// mode is worth it: a line a minute, and one line the first time a single
/// wait exceeds `LONG_LOCK_WAIT`. Two `Instant::now` calls per output.
struct LockWaits {
    since: Instant,
    count: u32,
    total: Duration,
    max: Duration,
    logged_long: bool,
}

const LOCK_WAIT_REPORT_EVERY: Duration = Duration::from_secs(60);
const LONG_LOCK_WAIT: Duration = Duration::from_millis(4);

impl LockWaits {
    fn new() -> Self {
        Self { since: Instant::now(), count: 0, total: Duration::ZERO, max: Duration::ZERO, logged_long: false }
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
        if end.duration_since(self.since) >= LOCK_WAIT_REPORT_EVERY {
            log::info!(
                "nvenc: lock wait avg {:.2} ms, max {:.2} ms over {} outputs",
                ms(self.total / self.count.max(1)),
                ms(self.max),
                self.count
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
    codec: VideoCodec,
    codec_guid: GUID,
    av1: Option<Av1Output>,
    /// Turns output into MP4 samples and collects `hvcC`/`av1C` material.
    samples: SampleConverter,
    slots: Vec<Slot>,
    next: usize,
    /// Slots submitted but not yet read back, oldest first.
    pending: Vec<usize>,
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
    /// Opens an encoder for `settings.codec`. AV1 falls back to HEVC, with a
    /// warning, if the GPU doesn't list AV1 or the AV1 session won't start.
    pub fn new(device: &ID3D11Device, settings: EncoderSettings) -> Result<Self> {
        if settings.high_rate_av1() {
            match Self::open(device, settings.clone(), true) {
                Ok(enc) => return Ok(enc),
                Err(e) => log::warn!("High-rate AV1 failed to start ({e:#}); retrying with the standard preset"),
            }
        }
        match Self::open(device, settings.clone(), false) {
            Err(e) if settings.codec == VideoCodec::Av1 => {
                log::warn!("AV1 encoder failed to start ({e:#}); using HEVC instead");
                Self::open(device, EncoderSettings { codec: VideoCodec::Hevc, ..settings }, false)
            }
            result => result,
        }
    }

    fn open(device: &ID3D11Device, settings: EncoderSettings, high_rate_av1: bool) -> Result<Self> {
        let api = load_api()?;
        let mut enc = Encoder {
            api,
            session: ptr::null_mut(),
            codec: VideoCodec::Hevc,
            codec_guid: CODEC_HEVC,
            av1: None,
            samples: SampleConverter::new(VideoCodec::Hevc)?,
            slots: Vec::new(),
            next: 0,
            pending: Vec::new(),
            settings: settings.clone(),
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

        enc.codec = match settings.codec {
            VideoCodec::Av1 if enc.supports(&CODEC_AV1)? => VideoCodec::Av1,
            VideoCodec::Av1 => {
                log::warn!("this GPU or driver can't encode AV1; using HEVC instead");
                VideoCodec::Hevc
            }
            VideoCodec::Hevc => VideoCodec::Hevc,
            VideoCodec::H264 => bail!("H.264 encoding is not supported"),
        };
        enc.samples = SampleConverter::new(enc.codec)?;
        if enc.codec == VideoCodec::Av1 {
            enc.codec_guid = CODEC_AV1;
            enc.av1 = Some(Av1Output::default());
        } else if !enc.supports(&CODEC_HEVC)? {
            bail!("this GPU or driver can't encode HEVC");
        }

        let max_b = enc.cap(NV_ENC_CAPS_NUM_MAX_BFRAMES).unwrap_or(0).max(0) as u32;
        let b_ref_middle =
            max_b > 0 && enc.cap(NV_ENC_CAPS_SUPPORT_BFRAME_REF_MODE)? & NV_ENC_BFRAME_REF_MODE_MIDDLE != 0;
        let engines = enc.cap(NV_ENC_CAPS_NUM_ENCODER_ENGINES).unwrap_or(1);
        let (preset, name, b_frames) = preset_and_b_frames(
            settings.pixel_rate(),
            engines,
            high_rate_av1 && enc.codec == VideoCodec::Av1,
            max_b,
            b_ref_middle,
        );
        log::info!(
            "NVENC {}: {engines} engine(s), {b_frames} B-frame(s) (max {max_b}), B-frame ref middle: {b_ref_middle}, {name} HQ",
            enc.codec.label()
        );

        let mut preset_cfg = NV_ENC_PRESET_CONFIG {
            version: PRESET_CONFIG_VER,
            presetCfg: NV_ENC_CONFIG { version: CONFIG_VER, ..unsafe { std::mem::zeroed() } },
            ..unsafe { std::mem::zeroed() }
        };
        check(
            call!(enc.nvEncGetEncodePresetConfigEx(
                enc.session,
                enc.codec_guid,
                preset,
                NV_ENC_TUNING_INFO_HIGH_QUALITY,
                &mut preset_cfg
            )),
            "get preset config",
        )?;
        let mut cfg = preset_cfg.presetCfg;
        cfg.version = CONFIG_VER;
        cfg.profileGUID = match enc.codec {
            VideoCodec::Av1 => AV1_PROFILE_MAIN,
            _ => HEVC_PROFILE_MAIN,
        };
        cfg.gopLength = settings.gop;
        cfg.frameIntervalP = b_frames as i32 + 1;

        let rc = &mut cfg.rcParams;
        rc.version = RC_PARAMS_VER;
        rc.rateControlMode = NV_ENC_PARAMS_RC_VBR;
        rc.averageBitRate = settings.bitrate_bps;
        // The bitrate the user sets is a ceiling, not a target to overshoot:
        // busy scenes run at it, and easy ones (the desktop) use less.
        // With a one-second VBV buffer at that rate, no second of video is
        // bigger than the setting allows.
        rc.maxBitRate = settings.bitrate_bps;
        rc.vbvBufferSize = settings.bitrate_bps; // one second
        rc.vbvInitialDelay = settings.bitrate_bps;
        rc.multiPass = NV_ENC_MULTI_PASS_DISABLED; // no extra GPU passes
        rc.set_enableLookahead(0);
        rc.set_enableAQ(1);
        rc.set_enableTemporalAQ(0);

        if enc.codec == VideoCodec::Av1 {
            unsafe { configure_av1(&mut cfg.encodeCodecConfig.av1Config, &settings, b_ref_middle) };
        } else {
            unsafe { configure_hevc(&mut cfg.encodeCodecConfig.hevcConfig, &settings, b_ref_middle) };
        }

        let mut init = NV_ENC_INITIALIZE_PARAMS {
            version: INITIALIZE_PARAMS_VER,
            encodeGUID: enc.codec_guid,
            presetGUID: preset,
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
        check(call!(enc.nvEncInitializeEncoder(enc.session, &mut init)), "initialize")?;

        for _ in 0..POOL {
            let slot = enc.make_slot(device)?;
            enc.slots.push(slot);
        }
        Ok(enc)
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
        self.codec
    }

    /// The stream's codec configuration, when it is complete and new: after
    /// the call to `encode` that returned the first key frame (call it
    /// before storing that call's packets), and again only if the stream
    /// ever brings a parameter set not seen before.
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
    pub fn next_input(&self) -> &ID3D11Texture2D {
        &self.slots[self.next].texture
    }

    /// The texture most recently submitted (to repeat a frame when nothing
    /// new was captured).
    pub fn last_input(&self) -> &ID3D11Texture2D {
        &self.slots[(self.next + POOL - 1) % POOL].texture
    }

    pub fn size(&self) -> (u32, u32) {
        (self.settings.width, self.settings.height)
    }

    /// Make the next encoded frame an IDR keyframe.
    pub fn request_keyframe(&mut self) {
        self.force_idr = true;
    }

    /// Encode the texture returned by `next_input` with timestamp `pts` (HNS).
    pub fn encode(&mut self, pts: i64) -> Result<Vec<EncodedPacket>> {
        let i = self.next;
        if self.pending.contains(&i) {
            bail!("encoder input pool exhausted");
        }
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
        self.pending.push(i);
        self.next = (i + 1) % POOL;
        if let Some(av1) = &mut self.av1 {
            av1.pts.push_back(pts);
        }
        let status = call!(self.nvEncEncodePicture(self.session, &mut pic));
        match status {
            s if s == NV_ENC_SUCCESS => self.drain(),
            s if s == NV_ENC_ERR_NEED_MORE_INPUT => Ok(Vec::new()),
            s => Err(anyhow!("NVENC encode failed with status {s}")),
        }
    }

    /// Read back every pending output, in submission (decode) order.
    fn drain(&mut self) -> Result<Vec<EncodedPacket>> {
        let mut out = Vec::with_capacity(self.pending.len());
        for i in std::mem::take(&mut self.pending) {
            let mut lock = NV_ENC_LOCK_BITSTREAM {
                version: LOCK_BITSTREAM_VER,
                outputBitstream: self.slots[i].bitstream,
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
            // Converted while locked: the sample is the only copy made.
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
            check(call!(self.nvEncUnlockBitstream(self.session, self.slots[i].bitstream)), "unlock bitstream")?;
            taken?;
        }
        // Inputs whose outputs are done can be unmapped and reused.
        for slot in &mut self.slots {
            if !slot.mapped.is_null() {
                let f = self.api.nvEncUnmapInputResource;
                if let Some(f) = f {
                    unsafe { f(self.session, slot.mapped) };
                }
                slot.mapped = ptr::null_mut();
            }
        }
        Ok(out)
    }

    /// Flush frames held back for B-frame reordering.
    pub fn flush(&mut self) -> Result<Vec<EncodedPacket>> {
        if self.pending.is_empty() {
            return Ok(Vec::new());
        }
        let mut pic = NV_ENC_PIC_PARAMS {
            version: PIC_PARAMS_VER,
            encodePicFlags: NV_ENC_PIC_FLAG_EOS as u32,
            ..unsafe { std::mem::zeroed() }
        };
        check(call!(self.nvEncEncodePicture(self.session, &mut pic)), "flush")?;
        let out = self.drain()?;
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
        let units = self.units.push(data).context("reading NVENC AV1 output")?;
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
            out.push(EncodedPacket { data: samples.convert(&unit)?, pts, keyframe });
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

    #[test]
    fn high_rate_requires_av1_and_at_least_one_bit_per_three_pixels() {
        let settings = EncoderSettings {
            codec: VideoCodec::Av1,
            width: 2560,
            height: 1440,
            fps: 120,
            bitrate_bps: 150_000_000,
            gop: 120,
        };
        assert!(settings.high_rate_av1());
        assert!(EncoderSettings { bitrate_bps: 147_456_000, ..settings }.high_rate_av1());
        assert!(!EncoderSettings { bitrate_bps: 147_455_999, ..settings }.high_rate_av1());
        assert!(!EncoderSettings { fps: 119, ..settings }.high_rate_av1());
        assert!(!EncoderSettings { fps: 240, ..settings }.high_rate_av1());
        assert!(!EncoderSettings { codec: VideoCodec::Hevc, ..settings }.high_rate_av1());
    }

    #[test]
    fn faster_preset_requires_the_full_reference_pattern() {
        let rate = 2560 * 1440 * 120;
        let (preset, _, count) = preset_and_b_frames(rate, 3, true, 31, true);
        assert!(same_guid(&preset, &PRESET_P3));
        assert_eq!(count, 3);
        assert!((count as usize) < POOL);

        for (high_rate, max_b, middle) in [(false, 31, true), (true, 31, false), (true, 2, true), (true, 0, false)] {
            let (preset, _, count) = preset_and_b_frames(rate, 3, high_rate, max_b, middle);
            assert!(same_guid(&preset, &PRESET_P5));
            assert_eq!(count, max_b.min(2));
        }
        let (preset, _, count) = preset_and_b_frames(3840 * 2160 * 120, 1, true, 31, true);
        assert!(same_guid(&preset, &PRESET_P4));
        assert_eq!(count, 2);
    }
}
