//! User settings, stored as `glean.toml` next to the executable (or in
//! `%APPDATA%\glean\` on Windows). Every field has a default, so a missing
//! or partial file still loads.

use anyhow::{Context, Result, bail};
use serde::de::IgnoredAny;
use serde::{Deserialize, Serialize};

use crate::media::{AudioStream, VideoCodec};

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
#[derive(Default)]
pub struct Config {
    pub video: VideoConfig,
    pub replay: ReplayConfig,
    pub audio: AudioConfig,
    pub hotkeys: HotkeyConfig,
    pub output: OutputConfig,
    pub notice: NoticeConfig,
    pub overlay: OverlayConfig,
    pub updates: UpdatesConfig,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct VideoConfig {
    /// "av1" (the default) or "hevc". If the GPU can't encode AV1, glean
    /// falls back to HEVC. "h264" is not supported.
    pub codec: String,
    /// Output frame rate. Frames are paced to this rate (constant frame rate).
    pub fps: u32,
    /// Bitrate ceiling in megabits per second. With the default
    /// `rate_control` ("flat") busy scenes run at it; every mode is capped
    /// by it.
    pub bitrate_mbps: u32,
    /// How the bitrate follows the picture: "flat" (the default), "peak" or
    /// "quality". See `RateControl`.
    #[serde(skip_serializing_if = "is_flat")]
    pub rate_control: String,
    /// The quality level for `rate_control = "quality"`: 1-63 for AV1,
    /// 1-51 for HEVC, lower is finer. Unset means
    /// `RateControl::default_quality` for the codec.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub quality: Option<u32>,
    /// The average for `rate_control = "peak"`, in Mbps, at most
    /// `bitrate_mbps`. Unset means half the ceiling.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub average_mbps: Option<u32>,
    /// The retired `ten_bit` setting (video is always 8-bit, like NVIDIA's
    /// SDR capture). Settings files from 0.3.7 and earlier have the key,
    /// so it is still read, and ignored; it is never written back.
    #[serde(rename = "ten_bit", skip_serializing)]
    retired_ten_bit: IgnoredAny,
    /// Monitor index, 0 = primary.
    pub monitor: u32,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct ReplayConfig {
    /// How much history the replay buffer keeps.
    pub seconds: u32,
    /// Where the buffer lives: "disk" (the default), a fixed-size file on
    /// the SSD, or "memory", in RAM. If the SSD can't be used, glean keeps
    /// the buffer in RAM instead and says so.
    pub storage: String,
    /// RAM cap for the buffer when it is in RAM (in memory mode, or after a
    /// fallback from the SSD), in megabytes. 0 (the default) means
    /// automatic: enough for `seconds` at this bitrate. Either way the
    /// buffer never uses more than half of the PC's memory.
    pub max_ram_mb: u32,
}

/// Older versions (0.4.3 and earlier) refuse a settings file with any of
/// the rate-control keys, so the default mode is never written, whatever its
/// case.
fn is_flat(rate_control: &str) -> bool {
    rate_control.eq_ignore_ascii_case(RateControl::FLAT)
}

/// How the encoder spends bits (`video.rate_control`). In every mode
/// `video.bitrate_mbps` is the ceiling, so the replay buffer, sized for the
/// ceiling, fits any of them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RateControl {
    /// Busy scenes run at the ceiling; easy ones use less.
    Flat,
    /// Averages `average_mbps` and climbs toward the ceiling in hard scenes.
    Peak { average_mbps: u32 },
    /// Holds a constant quality `level` (lower is finer), spending only what
    /// the scene needs, up to the ceiling.
    Quality { level: u32 },
}

impl RateControl {
    const FLAT: &str = "flat";

    /// The quality level used when `video.quality` is unset. Provisional,
    /// until a benchmark on real games settles it: on an RTX 5090, a
    /// full-screen moving zone plate at 1440p120 (harder than games; flat
    /// mode needs all of 300 Mbps for it) came to about 140 Mbps with
    /// either. The codecs' scales differ: HEVC 20 spends about what AV1 25
    /// does.
    pub fn default_quality(codec: VideoCodec) -> u32 {
        match codec {
            VideoCodec::Hevc => 20,
            _ => 25,
        }
    }

    /// The finest-to-coarsest range of `video.quality` for `codec`.
    pub fn max_quality(codec: VideoCodec) -> u32 {
        if codec == VideoCodec::Hevc { 51 } else { 63 }
    }

    /// A quality level moved from `from`'s scale (AV1 1-63, HEVC 1-51) to
    /// `to`'s, rounded: stretched in proportion, which in the same
    /// measurement spends about the same bits (AV1 25 and HEVC 20).
    /// A level outside `from`'s range (an unchecked one, while another
    /// mode is in use) is first taken as its nearest end.
    pub fn convert_quality(level: u32, from: VideoCodec, to: VideoCodec) -> u32 {
        let (a, b) = (Self::max_quality(from), Self::max_quality(to));
        ((level.clamp(1, a) * b + a / 2) / a).clamp(1, b)
    }

    /// The same setting for HEVC, when AV1 isn't available.
    pub fn for_hevc_fallback(self) -> Self {
        match self {
            RateControl::Quality { level } => {
                RateControl::Quality { level: Self::convert_quality(level, VideoCodec::Av1, VideoCodec::Hevc) }
            }
            other => other,
        }
    }
}

impl std::fmt::Display for RateControl {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            RateControl::Flat => f.write_str("flat"),
            RateControl::Peak { average_mbps } => write!(f, "peak, average {average_mbps} Mbps"),
            RateControl::Quality { level } => write!(f, "quality {level}"),
        }
    }
}

/// Where the replay buffer lives (`replay.storage`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReplayStorage {
    /// A preallocated file on the SSD, with a small index in RAM.
    Disk,
    /// Packets in RAM.
    Memory,
}

impl ReplayStorage {
    /// The value written to glean.toml.
    pub fn as_str(self) -> &'static str {
        match self {
            ReplayStorage::Disk => "disk",
            ReplayStorage::Memory => "memory",
        }
    }
}

/// Which audio tracks a file gets, and in what order (`audio.clip_tracks`
/// and `audio.recording_tracks`). Players, YouTube and Discord play only
/// the first track, so every layout that has a Mix puts it first.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TrackLayout {
    /// Mix: everything in one track. Plays the same anywhere.
    One,
    /// PC sound, Mic: everything the PC plays, then the mic apart.
    Two,
    /// Game, PC sounds, Mic: the game, everything else, then the mic.
    Three,
    /// Mix, Game, PC sounds, Mic: the mix for players, then each part for
    /// editing.
    MixSeparate,
}

impl TrackLayout {
    pub const ALL: [TrackLayout; 4] = [TrackLayout::One, TrackLayout::Two, TrackLayout::Three, TrackLayout::MixSeparate];
    pub const CLIP_DEFAULT: TrackLayout = TrackLayout::One;
    pub const RECORDING_DEFAULT: TrackLayout = TrackLayout::MixSeparate;

    /// The value written to glean.toml.
    pub fn as_str(self) -> &'static str {
        match self {
            TrackLayout::One => "one",
            TrackLayout::Two => "two",
            TrackLayout::Three => "three",
            TrackLayout::MixSeparate => "mix_separate",
        }
    }

    /// Parses `value`, the setting called `key`.
    fn parse(key: &str, value: &str) -> Result<Self> {
        let lower = value.to_ascii_lowercase();
        match TrackLayout::ALL.into_iter().find(|l| l.as_str() == lower) {
            Some(l) => Ok(l),
            None => bail!("{key} must be \"one\", \"two\", \"three\" or \"mix_separate\", got {value:?}"),
        }
    }

    /// The streams in the file, in file order.
    pub fn streams(self) -> &'static [AudioStream] {
        use AudioStream::*;
        match self {
            TrackLayout::One => &[Mix],
            TrackLayout::Two => &[PcSound, Mic],
            TrackLayout::Three => &[Game, PcSounds, Mic],
            TrackLayout::MixSeparate => &[Mix, Game, PcSounds, Mic],
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct AudioConfig {
    /// The tracks of saved replay clips: "one" (the default), "two",
    /// "three" or "mix_separate". See `TrackLayout`.
    pub clip_tracks: String,
    /// The tracks of recordings: "mix_separate" (the default), or any
    /// other layout.
    pub recording_tracks: String,
    /// The mic: a Windows endpoint ID (from `IMMDevice::GetId`). Empty
    /// (the default) follows the Windows default recording device.
    pub mic_device: String,
    /// The mic's friendly name when it was chosen, shown while the device
    /// is unplugged. Display only.
    pub mic_device_name: String,
    /// The output whose sound is recorded (loopback), as an endpoint ID.
    /// Empty (the default) follows the Windows default playback device.
    pub system_device: String,
    /// The output's friendly name when it was chosen. Display only.
    pub system_device_name: String,
    /// The per-track switches of 0.2.x settings files. Read, so those files
    /// still load and their layout carries over to `clip_tracks`, then
    /// cleared by `Config::from_toml`; never written.
    #[serde(skip_serializing)]
    pub mix_track: Option<bool>,
    #[serde(skip_serializing)]
    pub game_track: Option<bool>,
    #[serde(skip_serializing)]
    pub mic_track: Option<bool>,
    #[serde(skip_serializing)]
    pub system_track: Option<bool>,
}

impl AudioConfig {
    /// The 0.2.x layout the old switches describe: One (mix only, their
    /// default) or Two (system and mic). None if they were never set or
    /// describe another combination.
    fn legacy_layout(&self) -> Option<TrackLayout> {
        let old = [self.mix_track, self.game_track, self.mic_track, self.system_track];
        if old.iter().all(Option::is_none) {
            return None;
        }
        // The 0.2.x defaults: the mix only.
        match (
            self.mix_track.unwrap_or(true),
            self.game_track.unwrap_or(false),
            self.mic_track.unwrap_or(false),
            self.system_track.unwrap_or(false),
        ) {
            (true, false, false, false) => Some(TrackLayout::One),
            (false, false, true, true) => Some(TrackLayout::Two),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct HotkeyConfig {
    /// Save the replay buffer, e.g. "Alt+F10".
    pub save_clip: String,
    /// Start or stop a full recording.
    pub record: String,
    /// Open or close the overlay panel.
    pub overlay: String,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct OutputConfig {
    /// Folder for saved clips. Environment variables like %USERPROFILE% expand.
    pub folder: String,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct NoticeConfig {
    /// Where the "Clip saved" card appears on a monitor that isn't
    /// recorded: "bottom_left" (the default), "bottom_right", "top_left",
    /// "top_right", or "off" for no card (then a tray notification, only
    /// while nothing is fullscreen).
    pub corner: String,
    /// A short chime once a clip or a recording is saved (`crate::chime`).
    pub sound: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct OverlayConfig {
    /// Which monitor the overlay (Alt+P) opens on: "primary" (the default)
    /// or "focused", the monitor of the window you were using.
    pub monitor: String,
}

/// Which monitor the overlay opens on (`overlay.monitor`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OverlayMonitor {
    Primary,
    Focused,
}

impl OverlayMonitor {
    pub const ALL: [OverlayMonitor; 2] = [OverlayMonitor::Primary, OverlayMonitor::Focused];
    pub const DEFAULT: OverlayMonitor = OverlayMonitor::Primary;

    /// The value written to glean.toml.
    pub fn as_str(self) -> &'static str {
        match self {
            OverlayMonitor::Primary => "primary",
            OverlayMonitor::Focused => "focused",
        }
    }
}

/// Where the notice card goes (`notice.corner`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NoticeCorner {
    BottomLeft,
    BottomRight,
    TopLeft,
    TopRight,
    Off,
}

impl NoticeCorner {
    pub const ALL: [NoticeCorner; 5] =
        [NoticeCorner::BottomLeft, NoticeCorner::BottomRight, NoticeCorner::TopLeft, NoticeCorner::TopRight, NoticeCorner::Off];
    pub const DEFAULT: NoticeCorner = NoticeCorner::BottomLeft;

    /// The value written to glean.toml.
    pub fn as_str(self) -> &'static str {
        match self {
            NoticeCorner::BottomLeft => "bottom_left",
            NoticeCorner::BottomRight => "bottom_right",
            NoticeCorner::TopLeft => "top_left",
            NoticeCorner::TopRight => "top_right",
            NoticeCorner::Off => "off",
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct UpdatesConfig {
    /// Look for a new version about 30 s after startup and then once a day.
    /// Updates are only ever installed when you click "Update".
    pub check_automatically: bool,
}

impl Default for VideoConfig {
    fn default() -> Self {
        Self {
            codec: "av1".into(),
            fps: 120,
            bitrate_mbps: 120,
            rate_control: RateControl::FLAT.into(),
            quality: None,
            average_mbps: None,
            retired_ten_bit: IgnoredAny,
            monitor: 0,
        }
    }
}

impl Default for ReplayConfig {
    fn default() -> Self {
        Self { seconds: 60, storage: "disk".into(), max_ram_mb: 0 }
    }
}

impl Default for AudioConfig {
    fn default() -> Self {
        Self {
            clip_tracks: TrackLayout::CLIP_DEFAULT.as_str().into(),
            recording_tracks: TrackLayout::RECORDING_DEFAULT.as_str().into(),
            mic_device: String::new(),
            mic_device_name: String::new(),
            system_device: String::new(),
            system_device_name: String::new(),
            mix_track: None,
            game_track: None,
            mic_track: None,
            system_track: None,
        }
    }
}

impl Default for HotkeyConfig {
    fn default() -> Self {
        Self { save_clip: "Alt+F10".into(), record: "Alt+F9".into(), overlay: "Alt+P".into() }
    }
}

impl Default for OutputConfig {
    fn default() -> Self {
        Self { folder: "%USERPROFILE%\\Videos\\glean".into() }
    }
}

impl Default for NoticeConfig {
    fn default() -> Self {
        Self { corner: NoticeCorner::DEFAULT.as_str().into(), sound: true }
    }
}

impl Default for OverlayConfig {
    fn default() -> Self {
        Self { monitor: OverlayMonitor::DEFAULT.as_str().into() }
    }
}

impl Default for UpdatesConfig {
    fn default() -> Self {
        Self { check_automatically: true }
    }
}

impl Config {
    pub fn from_toml(text: &str) -> Result<Self> {
        let mut cfg: Config = toml::from_str(text).context("reading glean.toml")?;
        // A 0.2.x file: its clip layout carries over if the old switches
        // describe one; recordings get the new default either way.
        let a = &mut cfg.audio;
        let has_clip_tracks = text
            .parse::<toml::Table>()
            .ok()
            .and_then(|t| t.get("audio")?.get("clip_tracks").cloned())
            .is_some();
        if !has_clip_tracks && let Some(layout) = a.legacy_layout() {
            a.clip_tracks = layout.as_str().into();
        }
        (a.mix_track, a.game_track, a.mic_track, a.system_track) = (None, None, None, None);
        // Any case reads ("Quality"); saved lower-case, so "Flat" is the
        // default and isn't written back.
        cfg.video.rate_control.make_ascii_lowercase();
        cfg.validate()?;
        Ok(cfg)
    }

    pub fn to_toml(&self) -> String {
        toml::to_string_pretty(self).expect("config always serializes")
    }

    pub fn validate(&self) -> Result<()> {
        self.codec()?;
        if !(1..=360).contains(&self.video.fps) {
            bail!("video.fps must be 1-360, got {}", self.video.fps);
        }
        if !(1..=1000).contains(&self.video.bitrate_mbps) {
            bail!("video.bitrate_mbps must be 1-1000, got {}", self.video.bitrate_mbps);
        }
        self.rate_control()?;
        if !(5..=1800).contains(&self.replay.seconds) {
            bail!("replay.seconds must be 5-1800, got {}", self.replay.seconds);
        }
        self.storage()?;
        self.clip_layout()?;
        self.recording_layout()?;
        self.notice_corner()?;
        self.overlay_monitor()?;
        if self.replay.max_ram_mb != 0 && self.replay.max_ram_mb < 64 {
            bail!("replay.max_ram_mb must be 0 (automatic) or at least 64");
        }
        let keys = [&self.hotkeys.save_clip, &self.hotkeys.record, &self.hotkeys.overlay];
        let parsed: Vec<Hotkey> = keys.iter().map(|k| Hotkey::parse(k)).collect::<Result<_>>()?;
        // The overlay's rules, also for a hand-edited file: a global hotkey
        // takes its key from every app.
        for (text, hk) in keys.iter().zip(&parsed) {
            let mods = hk.ctrl || hk.alt || hk.shift || hk.win;
            if matches!(hk.key, Key::Char(_)) && !mods {
                bail!("hotkey {text:?} needs Ctrl, Alt or Shift: a bare letter or digit would be taken from every app");
            }
            if hk.key == Key::F(4) && hk.alt && !hk.ctrl && !hk.shift && !hk.win {
                bail!("hotkey {text:?}: Alt+F4 closes windows");
            }
        }
        if !folder_is_absolute(&self.output.folder) {
            bail!(
                "output.folder must be a full path like C:\\Users\\you\\Videos\\glean or %USERPROFILE%\\Videos\\glean, got {:?}",
                self.output.folder
            );
        }
        for i in 0..parsed.len() {
            for j in i + 1..parsed.len() {
                if parsed[i] == parsed[j] {
                    bail!("hotkeys {:?} and {:?} are the same", keys[i], keys[j]);
                }
            }
        }
        Ok(())
    }

    /// Whether going from these settings to `new` means restarting capture
    /// (and clearing the replay buffer). The update, notice, overlay,
    /// hotkey and clips folder settings change without a restart.
    pub fn needs_capture_restart(&self, new: &Config) -> bool {
        // The capture threads never read these: hotkeys are registered by
        // the tray, and the clips folder is only used when a file is saved.
        let same_otherwise = Config {
            updates: self.updates.clone(),
            notice: self.notice.clone(),
            overlay: self.overlay.clone(),
            hotkeys: self.hotkeys.clone(),
            output: self.output.clone(),
            ..new.clone()
        };
        same_otherwise != *self
    }

    /// These settings with the capture threads' part (video, replay buffer,
    /// audio) taken from `running`: what applies at once while a change
    /// that needs a capture restart waits.
    pub fn with_capture_of(&self, running: &Config) -> Config {
        Config { video: running.video.clone(), replay: running.replay.clone(), audio: running.audio.clone(), ..self.clone() }
    }

    pub fn codec(&self) -> Result<VideoCodec> {
        match self.video.codec.to_ascii_lowercase().as_str() {
            "hevc" | "h265" => Ok(VideoCodec::Hevc),
            "av1" => Ok(VideoCodec::Av1),
            "h264" | "avc" => bail!("video.codec = \"h264\" is not supported; use \"av1\" or \"hevc\""),
            other => bail!("unknown video.codec {other:?}"),
        }
    }

    /// `video.rate_control` with its numbers, checked against the codec
    /// and the ceiling.
    pub fn rate_control(&self) -> Result<RateControl> {
        let v = &self.video;
        match v.rate_control.to_ascii_lowercase().as_str() {
            RateControl::FLAT => Ok(RateControl::Flat),
            "peak" => {
                let average_mbps = v.average_mbps.unwrap_or((v.bitrate_mbps / 2).max(1));
                if !(1..=v.bitrate_mbps).contains(&average_mbps) {
                    bail!("video.average_mbps must be 1-{} (at most video.bitrate_mbps), got {average_mbps}", v.bitrate_mbps);
                }
                Ok(RateControl::Peak { average_mbps })
            }
            "quality" => {
                let max = RateControl::max_quality(self.codec()?);
                let level = v.quality.unwrap_or(RateControl::default_quality(self.codec()?));
                if !(1..=max).contains(&level) {
                    bail!("video.quality must be 1-{max} for {}, got {level}", self.codec()?.label());
                }
                Ok(RateControl::Quality { level })
            }
            other => bail!("video.rate_control must be \"flat\", \"peak\" or \"quality\", got {other:?}"),
        }
    }

    pub fn storage(&self) -> Result<ReplayStorage> {
        match self.replay.storage.to_ascii_lowercase().as_str() {
            "disk" => Ok(ReplayStorage::Disk),
            "memory" => Ok(ReplayStorage::Memory),
            other => bail!("replay.storage must be \"disk\" or \"memory\", got {other:?}"),
        }
    }

    pub fn notice_corner(&self) -> Result<NoticeCorner> {
        let lower = self.notice.corner.to_ascii_lowercase();
        match NoticeCorner::ALL.into_iter().find(|c| c.as_str() == lower) {
            Some(c) => Ok(c),
            None => bail!(
                "notice.corner must be \"bottom_left\", \"bottom_right\", \"top_left\", \"top_right\" or \"off\", got {:?}",
                self.notice.corner
            ),
        }
    }

    pub fn overlay_monitor(&self) -> Result<OverlayMonitor> {
        let lower = self.overlay.monitor.to_ascii_lowercase();
        match OverlayMonitor::ALL.into_iter().find(|m| m.as_str() == lower) {
            Some(m) => Ok(m),
            None => bail!("overlay.monitor must be \"primary\" or \"focused\", got {:?}", self.overlay.monitor),
        }
    }

    pub fn clip_layout(&self) -> Result<TrackLayout> {
        TrackLayout::parse("audio.clip_tracks", &self.audio.clip_tracks)
    }

    pub fn recording_layout(&self) -> Result<TrackLayout> {
        TrackLayout::parse("audio.recording_tracks", &self.audio.recording_tracks)
    }

    /// The audio streams the replay buffer keeps: the clip layout's, in
    /// file order. They are captured and encoded all the time. A layout
    /// that doesn't parse counts as its default (`validate` rejects it
    /// anyway).
    pub fn clip_streams(&self) -> &'static [AudioStream] {
        self.clip_layout().unwrap_or(TrackLayout::CLIP_DEFAULT).streams()
    }

    /// The audio streams a recording gets: the recording layout's, in file
    /// order. Those the clip layout doesn't share (and any capture only
    /// they need) run only while a recording does.
    pub fn recording_streams(&self) -> &'static [AudioStream] {
        self.recording_layout().unwrap_or(TrackLayout::RECORDING_DEFAULT).streams()
    }

    /// Bytes per second the buffer takes: the video bitrate plus one AAC
    /// track at ~192 kbps per audio stream kept (the clip layout's).
    fn buffer_bytes_per_second(&self) -> u64 {
        (self.video.bitrate_mbps as u64 * 1_000_000 + self.clip_streams().len() as u64 * 192_000) / 8
    }

    /// Estimated bytes the replay buffer holds at these settings, in MB.
    pub fn estimated_buffer_mb(&self) -> u64 {
        self.buffer_bytes_per_second() * self.replay.seconds as u64 / 1_000_000
    }

    /// The RAM the replay buffer may use, in MB, on a PC with
    /// `system_ram_mb` of memory. Automatic mode allows 1.25x the estimate:
    /// every rate-control mode is capped at the bitrate setting (a single
    /// second ran up to 15% over in one GPU's tests), so the margin mainly
    /// covers the extra keyframe interval the buffer keeps and audio. If a
    /// burst ever outruns it, the ring evicts its oldest GOPs early: less
    /// history, nothing corrupted. Never more than half
    /// of the PC's RAM, so a long buffer can't starve games of memory.
    pub fn buffer_ram_limit_mb(&self, system_ram_mb: u64) -> u64 {
        let wanted = match self.replay.max_ram_mb {
            0 => self.auto_buffer_mb(),
            mb => mb as u64,
        };
        wanted.min((system_ram_mb / 2).max(64))
    }

    /// The automatic buffer size: 1.25x the estimate plus 64 MB.
    fn auto_buffer_mb(&self) -> u64 {
        self.estimated_buffer_mb() * 5 / 4 + 64
    }

    /// Size of the SSD buffer file, in MB: the automatic RAM formula
    /// without the half-of-RAM cap (disk space is checked separately, when
    /// the file is created). `max_ram_mb` doesn't apply; it sizes the RAM
    /// buffer only.
    pub fn disk_buffer_mb(&self) -> u64 {
        self.auto_buffer_mb()
    }

    /// The buffer's size limit for the chosen storage, in MB.
    pub fn buffer_limit_mb(&self, system_ram_mb: u64) -> u64 {
        match self.storage() {
            Ok(ReplayStorage::Disk) => self.disk_buffer_mb(),
            _ => self.buffer_ram_limit_mb(system_ram_mb),
        }
    }

    /// Seconds of replay that fit in the buffer limit for the chosen
    /// storage at the average bitrate: `replay.seconds`, or less if the
    /// limit cuts it short (only the RAM limit can).
    pub fn effective_replay_seconds(&self, system_ram_mb: u64) -> u32 {
        let fits = self.buffer_limit_mb(system_ram_mb) * 1_000_000 / self.buffer_bytes_per_second().max(1);
        fits.min(self.replay.seconds as u64) as u32
    }
}

/// A parsed hotkey, independent of the platform's key codes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Hotkey {
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
    pub win: bool,
    pub key: Key,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Key {
    /// F1-F24.
    F(u8),
    /// A-Z or 0-9, uppercase.
    Char(char),
    PrintScreen,
    Insert,
    Home,
    End,
    PageUp,
    PageDown,
}

impl Hotkey {
    pub fn parse(s: &str) -> Result<Self> {
        let mut hk = Hotkey { ctrl: false, alt: false, shift: false, win: false, key: Key::F(10) };
        let mut key = None;
        for part in s.split('+').map(|p| p.trim()) {
            match part.to_ascii_lowercase().as_str() {
                "ctrl" | "control" => hk.ctrl = true,
                "alt" => hk.alt = true,
                "shift" => hk.shift = true,
                "win" | "super" => hk.win = true,
                other => {
                    if key.is_some() {
                        bail!("hotkey {s:?} has more than one key");
                    }
                    key = Some(parse_key(other).with_context(|| format!("hotkey {s:?}"))?);
                }
            }
        }
        let Some(key) = key else { bail!("hotkey {s:?} has no key") };
        hk.key = key;
        Ok(hk)
    }
}

/// A Windows path that doesn't depend on the working directory: `C:\...`,
/// `\\server\...`, or one starting with an environment variable.
fn folder_is_absolute(folder: &str) -> bool {
    let f = folder.trim();
    let b = f.as_bytes();
    (b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && (b[2] == b'\\' || b[2] == b'/'))
        || f.starts_with("\\\\")
        || (f.starts_with('%') && f[1..].contains('%'))
}

fn parse_key(k: &str) -> Result<Key> {
    if let Some(n) = k.strip_prefix('f').and_then(|n| n.parse::<u8>().ok())
        && (1..=24).contains(&n) {
            return Ok(Key::F(n));
        }
    let mut chars = k.chars();
    if let (Some(c), None) = (chars.next(), chars.next())
        && c.is_ascii_alphanumeric() {
            return Ok(Key::Char(c.to_ascii_uppercase()));
        }
    Ok(match k {
        "printscreen" | "prtsc" => Key::PrintScreen,
        "insert" | "ins" => Key::Insert,
        "home" => Key::Home,
        "end" => Key::End,
        "pageup" | "pgup" => Key::PageUp,
        "pagedown" | "pgdn" => Key::PageDown,
        _ => bail!("unknown key {k:?}"),
    })
}

#[cfg(test)]
mod tests {
    #[test]
    fn retired_ten_bit_is_read_and_dropped() {
        for v in ["true", "false"] {
            let cfg = Config::from_toml(&format!("[video]\nfps = 60\nten_bit = {v}\n")).unwrap();
            assert_eq!(cfg.video.fps, 60);
            assert!(!toml::to_string(&cfg).unwrap().contains("ten_bit"));
        }
    }

    use super::*;

    #[test]
    fn replay_length_sizes_the_ram_limit() {
        let mut cfg = Config::default(); // 120 Mbps
        cfg.replay.seconds = 120;
        cfg.replay.storage = "memory".into();
        // 64 GB PC: the auto limit covers the full length with VBR headroom.
        assert_eq!(cfg.buffer_ram_limit_mb(65_536), cfg.estimated_buffer_mb() * 5 / 4 + 64);
        assert_eq!(cfg.effective_replay_seconds(65_536), 120);
        // 20 minutes needs ~18 GB; on a 16 GB PC it is capped at 8 GB.
        cfg.replay.seconds = 1200;
        assert_eq!(cfg.buffer_ram_limit_mb(16_384), 8192);
        let fits = cfg.effective_replay_seconds(16_384);
        assert!((500..600).contains(&fits), "{fits}");
        // An explicit cap wins, but still never above half the RAM.
        cfg.replay.max_ram_mb = 2048;
        assert_eq!(cfg.buffer_ram_limit_mb(65_536), 2048);
        cfg.replay.max_ram_mb = 60_000;
        assert_eq!(cfg.buffer_ram_limit_mb(65_536), 32_768);
        cfg.replay.max_ram_mb = 32;
        assert!(cfg.validate().is_err());
        cfg.replay.max_ram_mb = 0;
        assert!(cfg.validate().is_ok());
    }

    #[test]
    fn storage_setting() {
        // SSD by default; settings files from before the setting still load.
        let cfg = Config::default();
        assert_eq!(cfg.storage().unwrap(), ReplayStorage::Disk);
        assert_eq!(Config::from_toml("[replay]\nseconds = 60\n").unwrap().storage().unwrap(), ReplayStorage::Disk);
        let mem = Config::from_toml("[replay]\nstorage = \"memory\"\n").unwrap();
        assert_eq!(mem.storage().unwrap(), ReplayStorage::Memory);
        assert_eq!(Config::from_toml(&mem.to_toml()).unwrap(), mem);
        assert_eq!(Config::from_toml("[replay]\nstorage = \"Disk\"\n").unwrap().storage().unwrap(), ReplayStorage::Disk);
        assert!(Config::from_toml("[replay]\nstorage = \"ssd\"\n").is_err());
        assert!(Config::from_toml("[replay]\nstorage = \"\"\n").is_err());
        assert!(Config::from_toml("[replay]\nstorage = 1\n").is_err(), "not a string");
        assert!(Config::from_toml("[replay]\nstorag = \"disk\"\n").is_err(), "typo");
        assert_eq!(ReplayStorage::Memory.as_str(), "memory");
        assert_eq!(ReplayStorage::Disk.as_str(), "disk");
        // Changing it restarts capture (and so clears the buffer).
        assert!(cfg.needs_capture_restart(&mem));
    }

    #[test]
    fn disk_buffer_size() {
        let mut cfg = Config::default(); // 120 Mbps
        cfg.replay.seconds = 120; // ~1.8 GB of data
        // Same formula as the automatic RAM limit...
        assert_eq!(cfg.disk_buffer_mb(), cfg.estimated_buffer_mb() * 5 / 4 + 64);
        // ...but never capped by the PC's RAM, and max_ram_mb doesn't apply.
        cfg.replay.seconds = 1200;
        cfg.replay.max_ram_mb = 2048;
        assert_eq!(cfg.disk_buffer_mb(), cfg.estimated_buffer_mb() * 5 / 4 + 64);
        assert_eq!(cfg.buffer_limit_mb(16_384), cfg.disk_buffer_mb());
        assert_eq!(cfg.effective_replay_seconds(16_384), 1200);
        // In memory mode the RAM limit still cuts a long buffer short.
        cfg.replay.storage = "memory".into();
        assert_eq!(cfg.buffer_limit_mb(16_384), 2048);
        assert!(cfg.effective_replay_seconds(16_384) < 1200);
    }

    #[test]
    fn defaults_round_trip() {
        let cfg = Config::default();
        let text = cfg.to_toml();
        assert_eq!(Config::from_toml(&text).unwrap(), cfg);
    }

    #[test]
    fn codecs() {
        assert_eq!(Config::default().codec().unwrap(), VideoCodec::Av1);
        assert_eq!(Config::from_toml("[video]\ncodec = \"AV1\"\n").unwrap().codec().unwrap(), VideoCodec::Av1);
        assert_eq!(Config::from_toml("[video]\ncodec = \"hevc\"\n").unwrap().codec().unwrap(), VideoCodec::Hevc);
        assert_eq!(Config::from_toml("[video]\ncodec = \"h265\"\n").unwrap().codec().unwrap(), VideoCodec::Hevc);
        assert!(Config::from_toml("[video]\ncodec = \"h264\"\n").is_err());
    }

    #[test]
    fn rate_control_settings() {
        let load = |video: &str| Config::from_toml(&format!("[video]\n{video}"));
        // Flat by default, and files without the keys never get them written.
        let cfg = Config::default();
        assert_eq!(cfg.rate_control().unwrap(), RateControl::Flat);
        let text = cfg.to_toml();
        assert!(!text.contains("rate_control") && !text.contains("quality") && !text.contains("average_mbps"), "{text}");
        assert_eq!(load("fps = 60\n").unwrap().rate_control().unwrap(), RateControl::Flat);
        assert_eq!(load("rate_control = \"Flat\"\nquality = 99\n").unwrap().rate_control().unwrap(), RateControl::Flat);

        // A file that asks for the default, in any case, saves without the
        // new keys, so an older glean (which refuses them) still reads it.
        for text in ["rate_control = \"flat\"\n", "rate_control = \"Flat\"\n", "rate_control = \"FLAT\"\n", ""] {
            let cfg = load(text).unwrap();
            assert_eq!(cfg, Config::default(), "{text}");
            let saved = cfg.to_toml();
            for key in ["rate_control", "quality", "average_mbps"] {
                assert!(!saved.contains(key), "{text:?} wrote {key}: {saved}");
            }
        }
        assert!(!Config::default().to_toml().contains("quality"));
        let mixed = load("rate_control = \"Quality\"\n").unwrap();
        assert_eq!(mixed.video.rate_control, "quality");
        assert_eq!(Config::from_toml(&mixed.to_toml()).unwrap(), mixed);

        // Peak: half the ceiling unless set; never above it.
        let peak = load("bitrate_mbps = 300\nrate_control = \"peak\"\n").unwrap();
        assert_eq!(peak.rate_control().unwrap(), RateControl::Peak { average_mbps: 150 });
        assert_eq!(Config::from_toml(&peak.to_toml()).unwrap(), peak);
        let set = load("bitrate_mbps = 300\nrate_control = \"peak\"\naverage_mbps = 200\n").unwrap();
        assert_eq!(set.rate_control().unwrap(), RateControl::Peak { average_mbps: 200 });
        assert_eq!(Config::from_toml(&set.to_toml()).unwrap(), set);
        let low = load("bitrate_mbps = 1\nrate_control = \"peak\"\n").unwrap();
        assert_eq!(low.rate_control().unwrap(), RateControl::Peak { average_mbps: 1 });
        assert!(load("bitrate_mbps = 300\nrate_control = \"peak\"\naverage_mbps = 300\n").is_ok());
        assert!(load("bitrate_mbps = 300\nrate_control = \"peak\"\naverage_mbps = 301\n").is_err());
        assert!(load("rate_control = \"peak\"\naverage_mbps = 0\n").is_err());
        // The average only matters in peak mode.
        assert!(load("bitrate_mbps = 100\naverage_mbps = 200\n").is_ok());

        // Quality: the provisional default unless set; the range follows the codec.
        let quality = load("rate_control = \"quality\"\n").unwrap();
        assert_eq!(quality.rate_control().unwrap(), RateControl::Quality { level: 25 });
        let hevc = load("codec = \"hevc\"\nrate_control = \"quality\"\n").unwrap();
        assert_eq!(hevc.rate_control().unwrap(), RateControl::Quality { level: 20 });
        // An AV1 level moved to HEVC's scale for a GPU without AV1.
        for (av1, hevc) in [(1, 1), (25, 20), (30, 24), (63, 51)] {
            assert_eq!(RateControl::Quality { level: av1 }.for_hevc_fallback(), RateControl::Quality { level: hevc });
        }
        assert_eq!(RateControl::Flat.for_hevc_fallback(), RateControl::Flat);
        for (hevc, av1) in [(1, 1), (20, 25), (51, 63)] {
            assert_eq!(RateControl::convert_quality(hevc, VideoCodec::Hevc, VideoCodec::Av1), av1);
        }
        assert_eq!(RateControl::convert_quality(40, VideoCodec::Av1, VideoCodec::Av1), 40);
        // Unchecked levels (another mode in use) can't overflow.
        assert_eq!(RateControl::convert_quality(u32::MAX, VideoCodec::Av1, VideoCodec::Hevc), 51);
        assert_eq!(RateControl::convert_quality(u32::MAX, VideoCodec::Hevc, VideoCodec::Av1), 63);
        assert_eq!(RateControl::convert_quality(0, VideoCodec::Av1, VideoCodec::Hevc), 1);
        assert_eq!(RateControl::convert_quality(0, VideoCodec::Hevc, VideoCodec::Av1), 1);
        assert_eq!(RateControl::Quality { level: u32::MAX }.for_hevc_fallback(), RateControl::Quality { level: 51 });
        for (codec, level, ok) in
            [("av1", 1, true), ("av1", 63, true), ("av1", 64, false), ("av1", 0, false), ("hevc", 51, true), ("hevc", 52, false)]
        {
            let cfg = load(&format!("codec = \"{codec}\"\nrate_control = \"quality\"\nquality = {level}\n"));
            assert_eq!(cfg.is_ok(), ok, "{codec} {level}");
            if let Ok(cfg) = cfg {
                assert_eq!(cfg.rate_control().unwrap(), RateControl::Quality { level });
                assert_eq!(Config::from_toml(&cfg.to_toml()).unwrap(), cfg);
            }
        }

        assert!(load("rate_control = \"cbr\"\n").is_err());
        assert!(load("rate_control = \"\"\n").is_err());
        assert!(load("rate_control = 1\n").is_err(), "not a string");
        assert!(load("rate_contrl = \"peak\"\n").is_err(), "typo");
        // A different mode restarts capture.
        assert!(Config::default().needs_capture_restart(&quality));
    }

    #[test]
    fn buffer_is_sized_for_the_ceiling_in_every_mode() {
        let flat = Config::from_toml("[video]\nbitrate_mbps = 300\n").unwrap();
        for mode in ["rate_control = \"peak\"\n", "rate_control = \"quality\"\nquality = 20\n"] {
            let cfg = Config::from_toml(&format!("[video]\nbitrate_mbps = 300\n{mode}")).unwrap();
            assert_eq!(cfg.estimated_buffer_mb(), flat.estimated_buffer_mb());
            assert_eq!(cfg.disk_buffer_mb(), flat.disk_buffer_mb());
            assert_eq!(cfg.buffer_ram_limit_mb(65_536), flat.buffer_ram_limit_mb(65_536));
            assert_eq!(cfg.effective_replay_seconds(16_384), flat.effective_replay_seconds(16_384));
        }
    }

    #[test]
    fn partial_file_fills_defaults() {
        let cfg = Config::from_toml("[video]\nbitrate_mbps = 200\n").unwrap();
        assert_eq!(cfg.video.bitrate_mbps, 200);
        assert_eq!(cfg.video.fps, 120);
        assert_eq!(cfg.video.codec, "av1");
        assert_eq!(cfg.replay.seconds, 60);
    }

    #[test]
    fn rejects_typos_and_bad_values() {
        assert!(Config::from_toml("[video]\nbitrat_mbps = 200\n").is_err());
        assert!(Config::from_toml("[video]\nfps = 0\n").is_err());
        assert!(Config::from_toml("[video]\ncodec = \"vp9\"\n").is_err());
        assert!(Config::from_toml("[hotkeys]\nsave_clip = \"Alt+\"\n").is_err());
        assert!(Config::from_toml("[hotkeys]\noverlay = \"Alt+F10\"\n").is_err(), "duplicate hotkey");
    }

    #[test]
    fn audio_devices() {
        // Empty means "follow the Windows default", and is the default.
        let cfg = Config::default();
        assert!(cfg.audio.mic_device.is_empty() && cfg.audio.system_device.is_empty());
        // Settings files from before device selection still load.
        let old = Config::from_toml("[audio]\nmix_track = false\nmic_device = \"\"\n").unwrap();
        assert!(old.audio.system_device.is_empty());
        // A chosen device round-trips, endpoint ID and name both.
        let mut cfg = Config::default();
        cfg.audio.mic_device = "{0.0.1.00000000}.{6f1b2c3d-0000-4000-8000-000000000001}".into();
        cfg.audio.mic_device_name = "Wave Link MicrophoneFX (Elgato Wave:XLR)".into();
        cfg.audio.system_device = "{0.0.0.00000000}.{6f1b2c3d-0000-4000-8000-000000000002}".into();
        cfg.audio.system_device_name = "Speakers (Realtek(R) Audio)".into();
        assert_eq!(Config::from_toml(&cfg.to_toml()).unwrap(), cfg);
        assert!(Config::from_toml("[audio]\nsystem_devic = \"x\"\n").is_err(), "typo");
    }

    #[test]
    fn update_settings() {
        // On by default, and settings files from before updates still load.
        assert!(Config::default().updates.check_automatically);
        assert!(Config::from_toml("[video]\nfps = 60\n").unwrap().updates.check_automatically);
        let off = Config::from_toml("[updates]\ncheck_automatically = false\n").unwrap();
        assert!(!off.updates.check_automatically);
        assert_eq!(Config::from_toml(&off.to_toml()).unwrap(), off);
        assert!(Config::from_toml("[updates]\ncheck_automaticaly = false\n").is_err(), "typo");
        assert!(Config::from_toml("[updates]\ncheck_automatically = \"yes\"\n").is_err(), "not a bool");

        // Turning checks on or off doesn't restart capture; anything else does.
        let base = Config::default();
        assert!(!base.needs_capture_restart(&base));
        assert!(!base.needs_capture_restart(&off));
        let mut faster = off.clone();
        faster.video.fps = 60;
        assert!(base.needs_capture_restart(&faster));
        // Hand-edited files follow the overlay's hotkey rules, and the clips
        // folder must be a full path.
        for (key, ok) in [("S", false), ("5", false), ("Alt+F4", false), ("F10", true), ("Alt+S", true), ("Ctrl+Alt+F4", true)] {
            let mut c = base.clone();
            c.hotkeys.save_clip = key.into();
            assert_eq!(c.validate().is_ok(), ok, "{key}");
        }
        for (folder, ok) in [
            ("", false),
            ("clips", false),
            ("\\\\nas\\clips", true),
            ("D:\\Clips", true),
            ("%USERPROFILE%\\Videos\\glean", true),
        ] {
            let mut c = base.clone();
            c.output.folder = folder.into();
            assert_eq!(c.validate().is_ok(), ok, "{folder:?}");
        }
        // Nor do new hotkeys or a new clips folder: the buffer keeps running.
        let mut moved = base.clone();
        moved.hotkeys.save_clip = "Alt+F9".into();
        moved.output.folder = "D:\\Clips".into();
        assert!(!base.needs_capture_restart(&moved));
        moved.audio.mic_device = "{0.0.1.00000000}.{mic}".into();
        assert!(base.needs_capture_restart(&moved));
    }

    #[test]
    fn notice_corner() {
        // Bottom left by default, and older files without the section load.
        assert_eq!(Config::default().notice_corner().unwrap(), NoticeCorner::BottomLeft);
        assert_eq!(Config::from_toml("[video]\nfps = 60\n").unwrap().notice_corner().unwrap(), NoticeCorner::BottomLeft);
        let top = Config::from_toml("[notice]\ncorner = \"top_right\"\n").unwrap();
        assert_eq!(top.notice_corner().unwrap(), NoticeCorner::TopRight);
        assert_eq!(Config::from_toml(&top.to_toml()).unwrap(), top);
        assert!(Config::from_toml("[notice]\ncorner = \"middle\"\n").is_err());
        // Moving the card doesn't restart capture.
        assert!(!Config::default().needs_capture_restart(&top));
    }

    #[test]
    fn overlay_monitor() {
        // The primary monitor by default, also for files from before the setting.
        assert_eq!(Config::default().overlay_monitor().unwrap(), OverlayMonitor::Primary);
        assert_eq!(Config::from_toml("[video]\nfps = 60\n").unwrap().overlay_monitor().unwrap(), OverlayMonitor::Primary);
        let focused = Config::from_toml("[overlay]\nmonitor = \"focused\"\n").unwrap();
        assert_eq!(focused.overlay_monitor().unwrap(), OverlayMonitor::Focused);
        assert_eq!(Config::from_toml(&focused.to_toml()).unwrap(), focused);
        assert!(Config::from_toml("[overlay]\nmonitor = \"second\"\n").is_err());
        assert!(!Config::default().needs_capture_restart(&focused));
    }

    #[test]
    fn buffer_estimate() {
        // 120 Mbps for the default minute is 0.9 GB of video.
        let mb = Config::default().estimated_buffer_mb();
        assert!((900..910).contains(&mb), "{mb}");
    }

    #[test]
    fn parses_hotkeys() {
        let hk = Hotkey::parse("Alt+F10").unwrap();
        assert!(hk.alt && !hk.ctrl && !hk.shift && !hk.win);
        assert_eq!(hk.key, Key::F(10));
        let hk = Hotkey::parse("ctrl + shift + s").unwrap();
        assert!(hk.ctrl && hk.shift);
        assert_eq!(hk.key, Key::Char('S'));
        assert_eq!(Hotkey::parse("PrtSc").unwrap().key, Key::PrintScreen);
        assert!(Hotkey::parse("Alt+F10+F11").is_err());
        assert!(Hotkey::parse("Alt+F25").is_err());
    }

    #[test]
    fn layouts_map_to_tracks_in_file_order() {
        use AudioStream::*;
        let names = |l: TrackLayout| l.streams().iter().map(|s| s.name()).collect::<Vec<_>>();
        assert_eq!(names(TrackLayout::One), ["Mix"]);
        assert_eq!(names(TrackLayout::Two), ["PC sound", "Mic"]);
        assert_eq!(names(TrackLayout::Three), ["Game", "PC sounds", "Mic"]);
        // File order follows the layout, not the stream indices.
        assert_eq!(TrackLayout::MixSeparate.streams(), [Mix, Game, PcSounds, Mic]);
        let indices: Vec<u8> = TrackLayout::MixSeparate.streams().iter().map(|s| s.index()).collect();
        assert_eq!(indices, [0, 1, 4, 2]);
        // Every layout with a Mix plays it first.
        for l in TrackLayout::ALL {
            assert!(!l.streams().contains(&Mix) || l.streams()[0] == Mix, "{l:?}");
        }
        // Stream indices are distinct and match StreamId::Audio.
        let all: Vec<u8> = AudioStream::ALL.iter().map(|s| s.index()).collect();
        assert_eq!(all, [0, 1, 2, 3, 4]);
        assert_eq!(PcSounds.id(), crate::media::StreamId::Audio(4));
    }

    #[test]
    fn track_layout_settings() {
        let cfg = Config::default();
        assert_eq!(cfg.clip_layout().unwrap(), TrackLayout::One);
        assert_eq!(cfg.recording_layout().unwrap(), TrackLayout::MixSeparate);
        for l in TrackLayout::ALL {
            let mut c = Config::default();
            c.audio.clip_tracks = l.as_str().into();
            c.audio.recording_tracks = l.as_str().into();
            let back = Config::from_toml(&c.to_toml()).unwrap();
            assert_eq!((back.clip_layout().unwrap(), back.recording_layout().unwrap()), (l, l));
        }
        let mixed_case = Config::from_toml("[audio]\nclip_tracks = \"Mix_Separate\"\n").unwrap();
        assert_eq!(mixed_case.clip_layout().unwrap(), TrackLayout::MixSeparate);
        assert!(Config::from_toml("[audio]\nclip_tracks = \"four\"\n").is_err());
        assert!(Config::from_toml("[audio]\nrecording_tracks = \"\"\n").is_err());
        assert!(Config::from_toml("[audio]\nrecording_tracks = 2\n").is_err(), "not a string");
        // The old switches are never written.
        let text = Config::default().to_toml();
        assert!(!text.contains("_track ") && !text.contains("_track="), "{text}");
        assert!(text.contains("clip_tracks") && text.contains("recording_tracks"));
    }

    #[test]
    fn the_buffer_keeps_only_the_clip_streams() {
        use AudioStream::*;
        let mut cfg = Config::default(); // One + Mix + separate
        assert_eq!(cfg.clip_streams(), [Mix]);
        assert_eq!(cfg.recording_streams(), [Mix, Game, PcSounds, Mic]);
        cfg.audio.clip_tracks = "two".into();
        cfg.audio.recording_tracks = "three".into();
        assert_eq!(cfg.clip_streams(), [PcSound, Mic]);
        assert_eq!(cfg.recording_streams(), [Game, PcSounds, Mic]);
        // A layout that doesn't parse counts as its default.
        cfg.audio.clip_tracks = "five".into();
        assert_eq!(cfg.clip_streams(), [Mix]);
        // The buffer estimate counts one AAC track per clip stream: the
        // recording's own tracks are never buffered.
        let one = Config::default();
        let solo = Config::from_toml("[audio]\nrecording_tracks = \"one\"\n").unwrap();
        assert_eq!(one.buffer_bytes_per_second(), solo.buffer_bytes_per_second());
        let four = Config::from_toml("[audio]\nclip_tracks = \"mix_separate\"\n").unwrap();
        assert_eq!(four.buffer_bytes_per_second(), one.buffer_bytes_per_second() + 3 * 192_000 / 8);
        assert!(four.estimated_buffer_mb() > one.estimated_buffer_mb());
    }

    #[test]
    fn old_track_switches_migrate() {
        let load = |audio: &str| Config::from_toml(&format!("[audio]\n{audio}")).unwrap();
        // 0.2.x Two tracks (system + mic) carries over to clips.
        let two = load("mix_track = false\nsystem_track = true\nmic_track = true\ngame_track = false\n");
        assert_eq!(two.clip_layout().unwrap(), TrackLayout::Two);
        assert_eq!(two.recording_layout().unwrap(), TrackLayout::MixSeparate);
        // 0.2.x One track, written out or left to the old default.
        assert_eq!(load("mix_track = true\n").clip_layout().unwrap(), TrackLayout::One);
        // Combinations no layout matches get the defaults.
        let custom = load("mix_track = true\ngame_track = true\nmic_track = true\n");
        assert_eq!(custom.clip_layout().unwrap(), TrackLayout::One);
        assert_eq!(load("mix_track = false\n").clip_layout().unwrap(), TrackLayout::One);
        // An explicit clip_tracks wins over the old switches.
        let both = load("clip_tracks = \"three\"\nmix_track = false\nsystem_track = true\nmic_track = true\n");
        assert_eq!(both.clip_layout().unwrap(), TrackLayout::Three);
        // The switches are dropped once read, so saving never writes them
        // and the loaded config equals what it saves.
        assert_eq!(two.audio.mix_track, None);
        assert!(!two.to_toml().contains("system_track"));
        assert_eq!(Config::from_toml(&two.to_toml()).unwrap(), two);
        assert!(Config::from_toml("[audio]\nmix_track = \"yes\"\n").is_err(), "not a bool");
    }

    #[test]
    fn capture_part_can_wait() {
        let running = Config::default();
        let mut new = running.clone();
        new.video.bitrate_mbps += 10;
        new.replay.seconds = 90;
        new.hotkeys.save_clip = "Alt+F11".into();
        new.notice.sound = false;
        assert!(running.needs_capture_restart(&new));
        let now = new.with_capture_of(&running);
        assert!(!running.needs_capture_restart(&now));
        assert_eq!(now.video, running.video);
        assert_eq!(now.replay, running.replay);
        assert_eq!(now.hotkeys, new.hotkeys);
        assert_eq!(now.notice, new.notice);
    }
}
