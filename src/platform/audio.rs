//! The audio thread: up to four captures on one clock, up to five AAC
//! streams.
//!
//! - System loopback: everything the PC plays, on the output chosen in
//!   Settings (`audio.system_device`) or the Windows default.
//! - Game: WASAPI process loopback including the foreground game's process
//!   tree (Windows 11).
//! - Others: process loopback excluding the game's process tree, or
//!   excluding Reverie itself (which plays nothing) when no game is
//!   detected. Process loopback is device-independent, so this ignores
//!   `audio.system_device`.
//! - Mic: the recording device chosen in Settings (`audio.mic_device`) or
//!   the Windows default.
//!
//! Windows' audio service does the process loopback captures, by process
//! ID; Reverie never opens the game process (see ANTICHEAT.md).
//!
//! A chosen device that is missing or fails to open falls back to the
//! Windows default with a notice, and is retried every few seconds so
//! plugging it back in works.
//!
//! The streams (`AudioStream`): Mix = system + mic, Game, Mic, PC sound =
//! system alone, PC sounds = others. The clip layout's streams are encoded
//! all the time and go to the replay buffer. The recording layout's go to
//! the recording; those the clip layout doesn't share get their encoders
//! when a recording starts and lose them when it stops, and a capture only
//! they need (the game and PC sounds loopbacks, with the defaults) is
//! opened and closed with them. Only the captures some running stream
//! needs are open.

use std::borrow::Cow;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use windows::Win32::Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0};
use windows::Win32::Devices::FunctionDiscovery::PKEY_Device_FriendlyName;
use windows::Win32::Media::Audio::{
    AUDCLNT_BUFFERFLAGS_SILENT, AUDCLNT_BUFFERFLAGS_TIMESTAMP_ERROR, AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM,
    AUDCLNT_STREAMFLAGS_LOOPBACK, AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY, AUDIOCLIENT_ACTIVATION_PARAMS,
    AUDIOCLIENT_ACTIVATION_PARAMS_0, AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK, AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS,
    ActivateAudioInterfaceAsync, DEVICE_STATE_ACTIVE, EDataFlow, IActivateAudioInterfaceAsyncOperation,
    IActivateAudioInterfaceCompletionHandler, IActivateAudioInterfaceCompletionHandler_Impl, IAudioCaptureClient,
    IAudioClient, IMMDevice, IMMDeviceEnumerator, MMDeviceEnumerator, PROCESS_LOOPBACK_MODE,
    PROCESS_LOOPBACK_MODE_EXCLUDE_TARGET_PROCESS_TREE, PROCESS_LOOPBACK_MODE_INCLUDE_TARGET_PROCESS_TREE,
    VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK, WAVE_FORMAT_PCM, WAVEFORMATEX, eCapture, eConsole, eRender,
};
use windows::Win32::System::Com::StructuredStorage::PropVariantClear;
use windows::Win32::System::Com::{
    CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree, STGM_READ,
};
use windows::Win32::System::Threading::{CreateEventW, SetEvent, WaitForSingleObject};
use windows::Win32::System::Variant::VT_LPWSTR;
use windows::core::{HSTRING, IUnknown, Interface, PWSTR, implement};

use super::aac::{AacEncoder, CHANNELS, SAMPLE_RATE, startup};
use super::clock::now_hns;
use super::game::{Game, GameDetector};
use super::video::Shared;
use crate::audio_timeline::{FRAME, Timeline, mix_into};
use crate::config::Config;
use crate::health::Counter;
use crate::media::{AudioStream, HNS_PER_SECOND, Packet};

/// Timelines are advanced to now minus this, so buffers that arrive a bit
/// late still land in place.
const MARGIN_HNS: i64 = 150 * HNS_PER_SECOND / 1000;
const FRAME_HNS: i64 = FRAME * HNS_PER_SECOND / SAMPLE_RATE as i64;
/// The audio loop's wait between passes. Nothing depends on its length:
/// each pass drains every capture and encodes every frame up to now minus
/// `MARGIN_HNS` (about one 21 ms AAC frame a pass), and the 200 ms WASAPI
/// buffers hold ten passes' worth.
const TICK: Duration = Duration::from_millis(20);
/// The most audio frames one pass encodes to catch up (about 2 s). A longer
/// backlog (the PC slept, or the thread was starved) is skipped, as the
/// video loop skips ahead, instead of encoding all of it at once.
const MAX_CATCH_UP: i64 = 2 * SAMPLE_RATE as i64 / FRAME;

fn format() -> WAVEFORMATEX {
    WAVEFORMATEX {
        wFormatTag: WAVE_FORMAT_PCM as u16,
        nChannels: CHANNELS,
        nSamplesPerSec: SAMPLE_RATE,
        nAvgBytesPerSec: SAMPLE_RATE * CHANNELS as u32 * 2,
        nBlockAlign: CHANNELS * 2,
        wBitsPerSample: 16,
        cbSize: 0,
    }
}

/// Which processes a process loopback capture hears.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Loopback {
    /// Only the target process and its children.
    Include,
    /// Everything except the target process and its children.
    Exclude,
}

impl Loopback {
    fn mode(self) -> PROCESS_LOOPBACK_MODE {
        match self {
            Loopback::Include => PROCESS_LOOPBACK_MODE_INCLUDE_TARGET_PROCESS_TREE,
            Loopback::Exclude => PROCESS_LOOPBACK_MODE_EXCLUDE_TARGET_PROCESS_TREE,
        }
    }
}

struct Source {
    client: IAudioClient,
    capture: IAudioCaptureClient,
    /// The endpoint's ID, for noticing a change of Windows default.
    device_id: Option<String>,
    /// Opened as the Windows default (rather than a chosen device), so it
    /// is reopened when the default changes.
    follows_default: bool,
    /// What the log calls it: the device's friendly name.
    name: Option<String>,
}

impl Source {
    /// Capture from an endpoint: loopback for an output, capture for a mic.
    fn endpoint(device: &IMMDevice, render: bool, follows_default: bool) -> Result<Self> {
        unsafe {
            let client: IAudioClient = device.Activate(CLSCTX_ALL, None)?;
            let mut flags = AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY;
            if render {
                flags |= AUDCLNT_STREAMFLAGS_LOOPBACK;
            }
            let fmt = format();
            client.Initialize(AUDCLNT_SHAREMODE_SHARED, flags, 2_000_000, 0, &fmt, None)?;
            let capture: IAudioCaptureClient = client.GetService()?;
            client.Start()?;
            Ok(Self { client, capture, device_id: device_id(device), follows_default, name: friendly_name(device) })
        }
    }

    /// Capture what a process tree plays, or everything but it, by process
    /// ID alone: Windows' audio service does the capture, and no handle to
    /// the process is opened.
    fn process_loopback(pid: u32, which: Loopback) -> Result<Self> {
        unsafe {
            let params = AUDIOCLIENT_ACTIVATION_PARAMS {
                ActivationType: AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK,
                Anonymous: AUDIOCLIENT_ACTIVATION_PARAMS_0 {
                    ProcessLoopbackParams: AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS {
                        TargetProcessId: pid,
                        ProcessLoopbackMode: which.mode(),
                    },
                },
            };
            // A VT_BLOB PROPVARIANT pointing at the params, laid out by hand
            // (x64: vt + 3 reserved u16, then BLOB { cbSize, pBlobData }).
            #[repr(C)]
            struct BlobVariant {
                vt: u16,
                r: [u16; 3],
                size: u32,
                ptr: *const u8,
            }
            const VT_BLOB: u16 = 65;
            let var = BlobVariant {
                vt: VT_BLOB,
                r: [0; 3],
                size: std::mem::size_of::<AUDIOCLIENT_ACTIVATION_PARAMS>() as u32,
                ptr: &params as *const _ as *const u8,
            };
            let done = CreateEventW(None, false, false, None)?;
            let handler: IActivateAudioInterfaceCompletionHandler = Completion { done: done.0 as isize }.into();
            let op = match ActivateAudioInterfaceAsync(
                VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK,
                &IAudioClient::IID,
                Some(&var as *const _ as *const _),
                &handler,
            ) {
                Ok(op) => op,
                Err(e) => {
                    let _ = CloseHandle(done);
                    return Err(e.into());
                }
            };
            if WaitForSingleObject(done, 5000) != WAIT_OBJECT_0 {
                // The completion may still signal the event later, so it
                // stays open: one handle, only after this rare timeout.
                return Err(anyhow!("process loopback activation timed out"));
            }
            let _ = CloseHandle(done);
            let mut hr = windows::core::HRESULT(0);
            let mut unknown: Option<IUnknown> = None;
            op.GetActivateResult(&mut hr, &mut unknown)?;
            hr.ok().context("process loopback activation")?;
            let client: IAudioClient = unknown.context("no audio client")?.cast()?;
            let fmt = format();
            client.Initialize(AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_LOOPBACK, 2_000_000, 0, &fmt, None)?;
            let capture: IAudioCaptureClient = client.GetService()?;
            client.Start()?;
            Ok(Self { client, capture, device_id: None, follows_default: false, name: None })
        }
    }

    /// Move everything WASAPI has buffered into the timeline.
    fn drain(&self, timeline: &mut Timeline) -> Result<()> {
        unsafe {
            loop {
                if self.capture.GetNextPacketSize()? == 0 {
                    return Ok(());
                }
                let mut data = std::ptr::null_mut();
                let mut frames = 0u32;
                let mut flags = 0u32;
                let mut qpc = 0u64;
                self.capture.GetBuffer(&mut data, &mut frames, &mut flags, None, Some(&mut qpc))?;
                let n = frames as usize * CHANNELS as usize;
                let zeros;
                let samples: &[i16] = if flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0 || data.is_null() {
                    zeros = vec![0i16; n];
                    &zeros
                } else {
                    std::slice::from_raw_parts(data as *const i16, n)
                };
                if flags & AUDCLNT_BUFFERFLAGS_TIMESTAMP_ERROR.0 as u32 != 0 {
                    // The timestamp can't be trusted: carry on from the last samples.
                    timeline.append(samples);
                } else {
                    timeline.push(qpc as i64, samples);
                }
                self.capture.ReleaseBuffer(frames)?;
            }
        }
    }
}

impl Drop for Source {
    fn drop(&mut self) {
        unsafe {
            let _ = self.client.Stop();
        }
    }
}

#[implement(IActivateAudioInterfaceCompletionHandler)]
struct Completion {
    // Event handle as an integer so the handler is Send + Sync.
    done: isize,
}

impl IActivateAudioInterfaceCompletionHandler_Impl for Completion_Impl {
    fn ActivateCompleted(
        &self,
        _op: windows_core::Ref<'_, IActivateAudioInterfaceAsyncOperation>,
    ) -> windows_core::Result<()> {
        unsafe { SetEvent(HANDLE(self.done as _)) }
    }
}

/// One capture plus its timeline, reopened automatically after errors
/// (device unplugged, default device changed).
struct Input {
    source: Option<Source>,
    timeline: Timeline,
    retry_at: Instant,
    label: &'static str,
    /// Captures lost since the health counters last took them.
    lost: u32,
}

impl Input {
    fn new(label: &'static str) -> Self {
        Self { source: None, timeline: Timeline::new(SAMPLE_RATE, CHANNELS), retry_at: Instant::now(), label, lost: 0 }
    }

    fn poll(&mut self, open: impl FnOnce() -> Result<Source>) {
        if self.source.is_none() && Instant::now() >= self.retry_at {
            match open() {
                Ok(s) => {
                    match &s.name {
                        Some(name) if s.follows_default => {
                            log::info!("audio: {} = {name} (the Windows default)", self.label)
                        }
                        Some(name) => log::info!("audio: {} = {name}", self.label),
                        None => log::info!("audio: {} capture started", self.label),
                    }
                    self.source = Some(s);
                }
                Err(e) => {
                    log::warn!("audio: {} capture unavailable: {e:#}", self.label);
                    self.retry_at = Instant::now() + Duration::from_secs(3);
                }
            }
        }
        if let Some(s) = &self.source {
            if let Err(e) = s.drain(&mut self.timeline) {
                log::warn!("audio: {} capture lost: {e:#}", self.label);
                self.lost += 1;
                self.source = None;
                self.retry_at = Instant::now() + Duration::from_millis(500);
            }
        }
    }

    /// Stop capturing and forget what was buffered: no running stream
    /// needs this input.
    fn close(&mut self) {
        if self.source.take().is_some() {
            log::info!("audio: {} capture stopped", self.label);
        }
        if self.timeline.write_pos().is_some() {
            self.timeline = Timeline::new(SAMPLE_RATE, CHANNELS);
        }
        self.retry_at = Instant::now();
    }

    /// Frame `k` from this input, or silence if it has none.
    fn frame(&mut self, k: i64) -> Vec<i16> {
        self.timeline.discard_before(k);
        if self.timeline.next_index() == Some(k) {
            if let Some(f) = self.timeline.pop() {
                return f.samples;
            }
        }
        vec![0; FRAME as usize * CHANNELS as usize]
    }
}

/// An audio endpoint, as the overlay's device pickers list it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AudioDevice {
    /// Endpoint ID, as stored in `audio.mic_device` / `audio.system_device`.
    pub id: String,
    /// Friendly name, e.g. "Wave Link MicrophoneFX (Elgato Wave:XLR)".
    pub name: String,
    /// The Windows default for its direction.
    pub is_default: bool,
}

/// The active endpoints, by direction.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AudioDevices {
    /// Playback devices (recorded by loopback as system audio).
    pub outputs: Vec<AudioDevice>,
    /// Recording devices (mics).
    pub inputs: Vec<AudioDevice>,
}

/// Lists the active playback and recording endpoints. Needs COM on the
/// calling thread. Only reads the endpoint list and names, like the
/// Windows sound settings do.
pub fn list_devices() -> Result<AudioDevices> {
    let e = enumerator()?;
    Ok(AudioDevices { outputs: list(&e, true)?, inputs: list(&e, false)? })
}

fn list(e: &IMMDeviceEnumerator, render: bool) -> Result<Vec<AudioDevice>> {
    unsafe {
        let default = e.GetDefaultAudioEndpoint(flow(render), eConsole).ok().and_then(|d| device_id(&d));
        let all = e.EnumAudioEndpoints(flow(render), DEVICE_STATE_ACTIVE)?;
        let mut out = Vec::new();
        for i in 0..all.GetCount()? {
            let Ok(d) = all.Item(i) else { continue };
            let Some(id) = device_id(&d) else { continue };
            let name = friendly_name(&d).unwrap_or_else(|| "Unnamed device".into());
            out.push(AudioDevice { is_default: default.as_ref() == Some(&id), id, name });
        }
        out.sort_by_cached_key(|d| d.name.to_lowercase());
        Ok(out)
    }
}

fn enumerator() -> Result<IMMDeviceEnumerator> {
    Ok(unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) }?)
}

fn flow(render: bool) -> EDataFlow {
    if render { eRender } else { eCapture }
}

/// Takes ownership of a COM-allocated string.
fn take_pwstr(p: PWSTR) -> Option<String> {
    if p.is_null() {
        return None;
    }
    unsafe {
        let s = p.to_string().ok();
        CoTaskMemFree(Some(p.0 as *const _));
        s
    }
}

fn device_id(device: &IMMDevice) -> Option<String> {
    unsafe { device.GetId() }.ok().and_then(take_pwstr)
}

/// The name Windows shows for the device (PKEY_Device_FriendlyName).
fn friendly_name(device: &IMMDevice) -> Option<String> {
    unsafe {
        let store = device.OpenPropertyStore(STGM_READ).ok()?;
        let mut value = store.GetValue(&PKEY_Device_FriendlyName).ok()?;
        let inner = &value.Anonymous.Anonymous;
        let name = if inner.vt == VT_LPWSTR && !inner.Anonymous.pwszVal.is_null() {
            inner.Anonymous.pwszVal.to_string().ok()
        } else {
            None
        };
        let _ = PropVariantClear(&mut value);
        name.filter(|n| !n.is_empty())
    }
}

fn default_device_id(e: &IMMDeviceEnumerator, render: bool) -> Option<String> {
    let device = unsafe { e.GetDefaultAudioEndpoint(flow(render), eConsole) }.ok()?;
    device_id(&device)
}

/// The audio thread's one device enumerator, created when first needed
/// (and again only if that failed), for opening devices and the default
/// device checks every `DEVICE_CHECK`.
#[derive(Default)]
struct Devices(Option<IMMDeviceEnumerator>);

impl Devices {
    fn get(&mut self) -> Result<&IMMDeviceEnumerator> {
        if self.0.is_none() {
            self.0 = Some(enumerator()?);
        }
        Ok(self.0.as_ref().expect("just set"))
    }
}

/// The chosen device, if it is present and active.
fn chosen_device(e: &IMMDeviceEnumerator, id: &str) -> Result<IMMDevice> {
    unsafe {
        let device = e.GetDevice(&HSTRING::from(id))?;
        let state = device.GetState()?;
        if state != DEVICE_STATE_ACTIVE {
            let name = friendly_name(&device).unwrap_or_default();
            bail!("{name} is disconnected or disabled (state {})", state.0);
        }
        Ok(device)
    }
}

/// How often a chosen device that couldn't be opened is tried again.
const CHOSEN_RETRY: Duration = Duration::from_secs(5);
/// How long a new Windows default must hold before capture follows it.
const DEFAULT_SETTLE: Duration = Duration::from_secs(1);
/// How often the device checks run (default changes, a chosen device
/// coming back).
const DEVICE_CHECK: Duration = Duration::from_millis(500);

/// Which device a system or mic input captures, and whether it had to fall
/// back to the Windows default.
struct Choice {
    render: bool,
    /// Endpoint ID; empty follows the Windows default.
    id: String,
    /// The name saved with the choice, for messages while it is missing.
    saved_name: String,
    /// The chosen device couldn't be opened, so the default is in use.
    fallback: bool,
    next_retry: Instant,
    /// A new Windows default seen while following the default, and since
    /// when, until it has held long enough to switch to.
    pending_default: Option<(String, Instant)>,
}

impl Choice {
    fn new(render: bool, id: &str, saved_name: &str) -> Self {
        Self {
            render,
            id: id.trim().to_string(),
            saved_name: saved_name.trim().to_string(),
            fallback: false,
            next_retry: Instant::now(),
            pending_default: None,
        }
    }

    fn what(&self) -> &'static str {
        if self.render { "Output" } else { "Mic" }
    }

    /// Opens the chosen device, or the Windows default when none is chosen
    /// or the chosen one fails. Updates the notice for this input.
    fn open(&mut self, notice: &Mutex<Option<String>>, e: &IMMDeviceEnumerator) -> Result<Source> {
        if !self.id.is_empty() {
            let opened = chosen_device(e, &self.id).and_then(|d| Source::endpoint(&d, self.render, false));
            match opened {
                Ok(s) => {
                    self.fallback = false;
                    *notice.lock().unwrap() = None;
                    return Ok(s);
                }
                Err(err) => {
                    let name = match self.saved_name.as_str() {
                        "" => "the chosen device".to_string(),
                        n => format!("'{n}'"),
                    };
                    if !self.fallback {
                        log::warn!(
                            "audio: {} {name} unavailable, using the Windows default: {err:#}",
                            self.what().to_lowercase()
                        );
                    }
                    *notice.lock().unwrap() = Some(format!("{} {name} not found, using the Windows default.", self.what()));
                    self.fallback = true;
                    self.next_retry = Instant::now() + CHOSEN_RETRY;
                }
            }
        }
        let device = unsafe { e.GetDefaultAudioEndpoint(flow(self.render), eConsole) }?;
        Source::endpoint(&device, self.render, true)
    }

    /// Whether `source` should be closed and reopened: the Windows default
    /// it follows changed, or the chosen device it stood in for is back.
    ///
    /// A pinned device ignores default changes entirely, even while it
    /// stands in with the default: headsets and Wave Link flip the default
    /// often, and every reopen can leave a short gap in the audio. Following
    /// the default, a change counts once the new default has held for
    /// `DEFAULT_SETTLE`.
    fn should_reopen(&mut self, source: &Source, label: &str, e: &IMMDeviceEnumerator) -> bool {
        if !source.follows_default {
            return false;
        }
        if !self.id.is_empty() {
            if self.fallback && Instant::now() >= self.next_retry {
                self.next_retry = Instant::now() + CHOSEN_RETRY;
                if chosen_device(e, &self.id).is_ok() {
                    log::info!("audio: the chosen {label} device is back");
                    return true;
                }
            }
            return false;
        }
        let Some(current) = &source.device_id else { return false };
        let default = default_device_id(e, self.render);
        match default {
            Some(new) if new != *current => match &self.pending_default {
                Some((id, since)) if *id == new => {
                    if since.elapsed() >= DEFAULT_SETTLE {
                        self.pending_default = None;
                        log::info!("audio: default {label} device changed");
                        return true;
                    }
                }
                _ => self.pending_default = Some((new, Instant::now())),
            },
            // Back to the device in use (a flip that undid itself), or no
            // default at all right now: nothing to do.
            _ => self.pending_default = None,
        }
        false
    }
}

/// Problems with the chosen devices, shown in the overlay's notice.
#[derive(Default)]
pub struct AudioNotices {
    pub system: Mutex<Option<String>>,
    pub mic: Mutex<Option<String>>,
}

impl AudioNotices {
    pub fn lines(&self) -> Vec<String> {
        [&self.system, &self.mic].into_iter().filter_map(|m| m.lock().unwrap().clone()).collect()
    }
}

/// One stream's encoder, and where its packets go.
struct StreamOut {
    stream: AudioStream,
    encoder: AacEncoder,
    /// In the clip layout: to the replay buffer.
    clip: bool,
    /// In the recording layout: to the recording, while one runs.
    recording: bool,
}

fn encoders(streams: &[AudioStream], clip: &[AudioStream], recording: &[AudioStream]) -> Result<Vec<StreamOut>> {
    streams
        .iter()
        .map(|&s| {
            Ok(StreamOut { stream: s, encoder: AacEncoder::new()?, clip: clip.contains(&s), recording: recording.contains(&s) })
        })
        .collect()
}

fn names(streams: &[AudioStream]) -> String {
    streams.iter().map(|s| s.name()).collect::<Vec<_>>().join(", ")
}

pub fn run(cfg: Config, shared: Arc<Shared>, current_game: Arc<Mutex<Option<Game>>>, notices: Arc<AudioNotices>) {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
    }
    if let Err(e) = startup() {
        log::error!("audio disabled: {e:#}");
        shared.health.set_audio_off(Some(format!("{e:#}")));
        return;
    }
    // The clip layout's streams run all the time. The recording layout's
    // others get encoders only while a recording runs.
    let clip_streams = cfg.clip_streams();
    let recording_streams = cfg.recording_streams();
    let recording_only: Vec<AudioStream> =
        recording_streams.iter().copied().filter(|s| !clip_streams.contains(s)).collect();
    let mut always = match encoders(clip_streams, clip_streams, recording_streams) {
        Ok(e) => e,
        Err(e) => {
            log::error!("audio disabled: {e:#}");
            shared.health.set_audio_off(Some(format!("{e:#}")));
            return;
        }
    };
    let mut for_recording: Vec<StreamOut> = Vec::new();
    let mut recording = false;

    let mut system = Input::new("system");
    let mut mic = Input::new("mic");
    let mut devices = Devices::default();
    let mut system_choice = Choice::new(true, &cfg.audio.system_device, &cfg.audio.system_device_name);
    let mut mic_choice = Choice::new(false, &cfg.audio.mic_device, &cfg.audio.mic_device_name);
    let mut game_in = Input::new("game");
    let mut others_in = Input::new("PC sounds");
    let mut game: Option<Game> = None;
    let mut games = GameDetector::default();
    let mut last_game_check = Instant::now() - Duration::from_secs(10);
    let mut last_device_check = Instant::now();
    let mut next_k: Option<i64> = None;
    let silence = vec![0i16; FRAME as usize * CHANNELS as usize];

    while !shared.stop.load(Ordering::Relaxed) {
        std::thread::sleep(TICK);

        // A recording started or stopped: start or drop the encoders only it
        // uses (fresh ones each time, so a recording never begins with the
        // tail of the last). Checked every tick, so its tracks start within
        // one; until their captures deliver, they hold silence.
        let now_recording = shared.recording();
        if now_recording != recording {
            recording = now_recording;
            if recording && !recording_only.is_empty() {
                match encoders(&recording_only, clip_streams, recording_streams) {
                    Ok(e) => {
                        for_recording = e;
                        log::info!("audio: recording tracks started ({})", names(&recording_only));
                    }
                    Err(e) => log::warn!("audio: the recording's own tracks are unavailable: {e:#}"),
                }
            } else if !for_recording.is_empty() {
                for_recording.clear();
                log::info!("audio: recording tracks stopped ({})", names(&recording_only));
            }
        }
        let running: Vec<AudioStream> = always.iter().chain(&for_recording).map(|s| s.stream).collect();
        let uses = |s: AudioStream| running.contains(&s);
        // Which captures the running streams need: system audio feeds Mix
        // and PC sound, the mic Mix and Mic, the game and PC sounds
        // loopbacks their own streams. The rest are closed.
        let needs_system = uses(AudioStream::Mix) || uses(AudioStream::PcSound);
        let needs_mic = uses(AudioStream::Mix) || uses(AudioStream::Mic);
        let needs_game = uses(AudioStream::Game);
        let needs_others = uses(AudioStream::PcSounds);
        for (input, needed) in
            [(&mut system, needs_system), (&mut mic, needs_mic), (&mut game_in, needs_game), (&mut others_in, needs_others)]
        {
            if !needed {
                input.close();
            }
        }
        // A closed input's device warning no longer applies.
        if !needs_system {
            *notices.system.lock().unwrap() = None;
        }
        if !needs_mic {
            *notices.mic.lock().unwrap() = None;
        }

        // Follow the foreground game once a second.
        if last_game_check.elapsed() >= Duration::from_secs(1) {
            last_game_check = Instant::now();
            let fg = games.foreground_game();
            let switch = match (&fg, &game) {
                (Some(new), Some(old)) => new.pid != old.pid,
                (Some(_), None) => true,
                // Alt-tabbed away: keep the game's audio while it still runs.
                (None, Some(old)) => !games.is_running(old),
                (None, None) => false,
            };
            if switch {
                if let Some(g) = &fg {
                    log::info!("game: {} (pid {})", g.name, g.pid);
                }
                game = fg.clone();
                // Both process loopbacks target the game: reopen them.
                for input in [&mut game_in, &mut others_in] {
                    input.source = None;
                    input.retry_at = Instant::now();
                }
                *current_game.lock().unwrap() = game.clone();
            } else if fg.is_some() {
                // The same game, perhaps with a new window: keep the newest,
                // which `is_running` checks while it is in the background.
                game = fg;
            }
        }

        // Reopen loopback/mic when the Windows default they follow changes,
        // or when a chosen device they stood in for comes back.
        if last_device_check.elapsed() >= DEVICE_CHECK {
            last_device_check = Instant::now();
            for (input, choice) in [(&mut system, &mut system_choice), (&mut mic, &mut mic_choice)] {
                if let Some(s) = &input.source
                    && let Ok(e) = devices.get()
                    && choice.should_reopen(s, input.label, e)
                {
                    input.source = None;
                    input.retry_at = Instant::now();
                }
            }
        }

        // An input that is needed but can't open (or has no game to
        // follow) stays silent.
        if needs_system {
            system.poll(|| system_choice.open(&notices.system, devices.get()?));
        }
        if needs_mic {
            mic.poll(|| mic_choice.open(&notices.mic, devices.get()?));
        }
        if needs_game && let Some(g) = &game {
            let pid = g.pid;
            game_in.poll(|| Source::process_loopback(pid, Loopback::Include));
        }
        if needs_others {
            // Everything but the game; with no game, everything but Reverie,
            // which plays nothing.
            let pid = game.as_ref().map_or_else(std::process::id, |g| g.pid);
            others_in.poll(|| Source::process_loopback(pid, Loopback::Exclude));
        }

        let until = now_hns() - MARGIN_HNS;
        for input in [&mut system, &mut mic, &mut game_in, &mut others_in] {
            let stats = input.timeline.take_stats();
            shared.health.add(Counter::AudioLate, stats.late as u64);
            shared.health.add(Counter::AudioDrift, stats.drift as u64);
            shared.health.add(Counter::AudioLost, std::mem::take(&mut input.lost) as u64);
        }
        let mut inputs = [
            (&mut system, needs_system),
            (&mut mic, needs_mic),
            (&mut game_in, needs_game),
            (&mut others_in, needs_others),
        ];
        // Closed inputs aren't advanced, so they hold nothing.
        for (input, needed) in &mut inputs {
            if *needed {
                input.timeline.advance_to(until);
            }
        }
        let target = (until as i128 * SAMPLE_RATE as i128 / HNS_PER_SECOND as i128) as i64 / FRAME;
        let mut start = *next_k.get_or_insert(target);
        if target - start > MAX_CATCH_UP {
            log::warn!(
                "audio: skipped {:.1} s of audio after a stall (sleep, or the thread was held up)",
                (target - start) as f64 * FRAME as f64 / SAMPLE_RATE as f64
            );
            for (input, _) in &mut inputs {
                input.timeline.discard_before(target);
            }
            start = target;
        }
        if !shared.active() {
            // Nothing is being kept: drop captured audio so it can't pile up.
            for (input, _) in &mut inputs {
                input.timeline.discard_before(target);
            }
            next_k = Some(target);
            continue;
        }

        for k in start..target {
            // Unneeded inputs lend the shared silence instead of a new buffer.
            let frame =
                |input: &mut Input, needed: bool| if needed { Cow::Owned(input.frame(k)) } else { Cow::Borrowed(&silence[..]) };
            let sys = frame(&mut system, needs_system);
            let mic_pcm = frame(&mut mic, needs_mic);
            let game_pcm = frame(&mut game_in, needs_game);
            let others_pcm = frame(&mut others_in, needs_others);
            let mix = if uses(AudioStream::Mix) {
                let mut mix = sys.to_vec();
                mix_into(&mut mix, &mic_pcm);
                mix
            } else {
                Vec::new()
            };
            let pts = (k as i128 * FRAME as i128 * HNS_PER_SECOND as i128 / SAMPLE_RATE as i128) as i64;

            for out in always.iter_mut().chain(for_recording.iter_mut()) {
                let pcm: &[i16] = match out.stream {
                    AudioStream::Mix => &mix,
                    AudioStream::Game => &game_pcm,
                    AudioStream::Mic => &mic_pcm,
                    AudioStream::PcSound => &sys,
                    AudioStream::PcSounds => &others_pcm,
                };
                match out.encoder.encode(pcm, pts, FRAME_HNS) {
                    Ok(frames) => {
                        for f in frames {
                            let packet = Packet {
                                stream: out.stream.id(),
                                pts: f.pts,
                                duration: FRAME_HNS,
                                keyframe: true,
                                data: Arc::from(f.data),
                            };
                            shared.push_to(packet, out.clip, out.recording && recording);
                        }
                    }
                    Err(e) => log::warn!("audio: encode failed on {}: {e:#}", out.stream.name()),
                }
            }
        }
        next_k = Some(target.max(start));
    }
}
