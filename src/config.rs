//! User settings, stored as `rewind.toml` next to the executable (or in
//! `%APPDATA%\rewind\` on Windows). Every field has a default, so a missing
//! or partial file still loads.

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

use crate::media::VideoCodec;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
#[derive(Default)]
pub struct Config {
    pub video: VideoConfig,
    pub replay: ReplayConfig,
    pub audio: AudioConfig,
    pub hotkeys: HotkeyConfig,
    pub output: OutputConfig,
    pub updates: UpdatesConfig,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct VideoConfig {
    /// "av1" (the default) or "hevc". If the GPU can't encode AV1, rewind
    /// falls back to HEVC. "h264" is not supported.
    pub codec: String,
    /// Output frame rate. Frames are paced to this rate (constant frame rate).
    pub fps: u32,
    /// Target bitrate in megabits per second.
    pub bitrate_mbps: u32,
    /// 10-bit (Main10) encode. Needed for HDR; optional for SDR.
    pub ten_bit: bool,
    /// Monitor index, 0 = primary.
    pub monitor: u32,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct ReplayConfig {
    /// How much history the replay buffer keeps.
    pub seconds: u32,
    /// Where the buffer lives: "disk" (the default), a fixed-size file on
    /// the SSD, or "memory", in RAM. If the SSD can't be used, rewind keeps
    /// the buffer in RAM instead and says so.
    pub storage: String,
    /// RAM cap for the buffer when it is in RAM (in memory mode, or after a
    /// fallback from the SSD), in megabytes. 0 (the default) means
    /// automatic: enough for `seconds` at this bitrate. Either way the
    /// buffer never uses more than half of the PC's memory.
    pub max_ram_mb: u32,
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
    /// The value written to rewind.toml.
    pub fn as_str(self) -> &'static str {
        match self {
            ReplayStorage::Disk => "disk",
            ReplayStorage::Memory => "memory",
        }
    }
}

/// How a clip's audio is laid out, as the overlay offers it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TrackLayout {
    /// One track with the game, other apps and the mic mixed together.
    One,
    /// Everything the PC plays on track 1 and the mic on track 2, for
    /// editing. Players play only the first; editors (and Clipster's
    /// exports) mix both. Track 1 is the same sound as One without the mic,
    /// so it is never silent the way a game-only track is on the desktop.
    Two,
}

impl AudioConfig {
    /// The layout these tracks match, or `None` for another combination
    /// (set by hand in rewind.toml).
    pub fn layout(&self) -> Option<TrackLayout> {
        match (self.mix_track, self.system_track, self.game_track, self.mic_track) {
            (true, false, false, false) => Some(TrackLayout::One),
            (false, true, false, true) => Some(TrackLayout::Two),
            _ => None,
        }
    }

    pub fn set_layout(&mut self, layout: TrackLayout) {
        let two = layout == TrackLayout::Two;
        self.mix_track = !two;
        self.system_track = two;
        self.game_track = false;
        self.mic_track = two;
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct AudioConfig {
    /// Track 1: everything the PC plays plus the mic (what normal players hear).
    pub mix_track: bool,
    /// Track 2: the foreground game's audio only (Windows 11 process loopback).
    pub game_track: bool,
    /// Track 3: the mic only.
    pub mic_track: bool,
    /// Track 4: everything the PC plays, without the mic.
    pub system_track: bool,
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
pub struct UpdatesConfig {
    /// Look for a new version about 30 s after startup and then once a day.
    /// Updates are only ever installed when you click "Update".
    pub check_automatically: bool,
}

impl Default for VideoConfig {
    fn default() -> Self {
        Self { codec: "av1".into(), fps: 120, bitrate_mbps: 120, ten_bit: false, monitor: 0 }
    }
}

impl Default for ReplayConfig {
    fn default() -> Self {
        Self { seconds: 120, storage: "disk".into(), max_ram_mb: 0 }
    }
}

impl Default for AudioConfig {
    fn default() -> Self {
        Self {
            // One mixed track: plays the same in any player.
            mix_track: true,
            game_track: false,
            mic_track: false,
            system_track: false,
            mic_device: String::new(),
            mic_device_name: String::new(),
            system_device: String::new(),
            system_device_name: String::new(),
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
        Self { folder: "%USERPROFILE%\\Videos\\rewind".into() }
    }
}

impl Default for UpdatesConfig {
    fn default() -> Self {
        Self { check_automatically: true }
    }
}

impl Config {
    pub fn from_toml(text: &str) -> Result<Self> {
        let cfg: Config = toml::from_str(text).context("reading rewind.toml")?;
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
        if !(5..=1800).contains(&self.replay.seconds) {
            bail!("replay.seconds must be 5-1800, got {}", self.replay.seconds);
        }
        self.storage()?;
        if self.replay.max_ram_mb != 0 && self.replay.max_ram_mb < 64 {
            bail!("replay.max_ram_mb must be 0 (automatic) or at least 64");
        }
        let keys = [&self.hotkeys.save_clip, &self.hotkeys.record, &self.hotkeys.overlay];
        let parsed: Vec<Hotkey> = keys.iter().map(|k| Hotkey::parse(k)).collect::<Result<_>>()?;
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
    /// (and clearing the replay buffer). Only the update settings can
    /// change without a restart.
    pub fn needs_capture_restart(&self, new: &Config) -> bool {
        let same_but_updates = Config { updates: self.updates.clone(), ..new.clone() };
        same_but_updates != *self
    }

    pub fn codec(&self) -> Result<VideoCodec> {
        match self.video.codec.to_ascii_lowercase().as_str() {
            "hevc" | "h265" => Ok(VideoCodec::Hevc),
            "av1" => Ok(VideoCodec::Av1),
            "h264" | "avc" => bail!("video.codec = \"h264\" is not supported; use \"av1\" or \"hevc\""),
            other => bail!("unknown video.codec {other:?}"),
        }
    }

    pub fn storage(&self) -> Result<ReplayStorage> {
        match self.replay.storage.to_ascii_lowercase().as_str() {
            "disk" => Ok(ReplayStorage::Disk),
            "memory" => Ok(ReplayStorage::Memory),
            other => bail!("replay.storage must be \"disk\" or \"memory\", got {other:?}"),
        }
    }

    /// Estimated bytes the replay buffer holds at these settings, in MB.
    pub fn estimated_buffer_mb(&self) -> u64 {
        let video = self.video.bitrate_mbps as u64 * 1_000_000 / 8 * self.replay.seconds as u64;
        // Three AAC tracks at ~192 kbps each.
        let audio = 3 * 192_000 / 8 * self.replay.seconds as u64;
        (video + audio) / 1_000_000
    }

    /// The RAM the replay buffer may use, in MB, on a PC with
    /// `system_ram_mb` of memory. Automatic mode allows 1.5x the estimate,
    /// because VBR peaks reach 1.5x the average bitrate. Never more than half
    /// of the PC's RAM, so a long buffer can't starve games of memory.
    pub fn buffer_ram_limit_mb(&self, system_ram_mb: u64) -> u64 {
        let wanted = match self.replay.max_ram_mb {
            0 => self.auto_buffer_mb(),
            mb => mb as u64,
        };
        wanted.min((system_ram_mb / 2).max(64))
    }

    /// The automatic buffer size: 1.5x the estimate plus 64 MB.
    fn auto_buffer_mb(&self) -> u64 {
        self.estimated_buffer_mb() * 3 / 2 + 64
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
        let per_second = (self.video.bitrate_mbps as u64 * 1_000_000 + 3 * 192_000) / 8;
        let fits = self.buffer_limit_mb(system_ram_mb) * 1_000_000 / per_second.max(1);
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
    use super::*;

    #[test]
    fn replay_length_sizes_the_ram_limit() {
        let mut cfg = Config::default(); // 120 Mbps, 120 s
        cfg.replay.storage = "memory".into();
        // 64 GB PC: the auto limit covers the full length with VBR headroom.
        assert_eq!(cfg.buffer_ram_limit_mb(65_536), cfg.estimated_buffer_mb() * 3 / 2 + 64);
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
        let mut cfg = Config::default(); // 120 Mbps, 120 s: ~1.8 GB of data
        // Same formula as the automatic RAM limit...
        assert_eq!(cfg.disk_buffer_mb(), cfg.estimated_buffer_mb() * 3 / 2 + 64);
        // ...but never capped by the PC's RAM, and max_ram_mb doesn't apply.
        cfg.replay.seconds = 1200;
        cfg.replay.max_ram_mb = 2048;
        assert_eq!(cfg.disk_buffer_mb(), cfg.estimated_buffer_mb() * 3 / 2 + 64);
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
    fn partial_file_fills_defaults() {
        let cfg = Config::from_toml("[video]\nbitrate_mbps = 200\n").unwrap();
        assert_eq!(cfg.video.bitrate_mbps, 200);
        assert_eq!(cfg.video.fps, 120);
        assert_eq!(cfg.video.codec, "av1");
        assert_eq!(cfg.replay.seconds, 120);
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
        // Mix off with nothing else on matches neither layout.
        assert_eq!(old.audio.layout(), None);
        assert!(!old.audio.mix_track && old.audio.system_device.is_empty());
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
    }

    #[test]
    fn buffer_estimate() {
        // 120 Mbps for 120 s is 1.8 GB of video.
        let mb = Config::default().estimated_buffer_mb();
        assert!((1800..1820).contains(&mb), "{mb}");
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
    fn track_layouts_round_trip() {
        let mut a = Config::default().audio;
        assert_eq!(a.layout(), Some(TrackLayout::One));
        a.set_layout(TrackLayout::Two);
        assert_eq!((a.mix_track, a.system_track, a.game_track, a.mic_track), (false, true, false, true));
        assert_eq!(a.layout(), Some(TrackLayout::Two));
        a.set_layout(TrackLayout::One);
        assert_eq!((a.mix_track, a.system_track, a.game_track, a.mic_track), (true, false, false, false));
        // The old three-track default and 0.2.1's game + mic are custom now.
        a.game_track = true;
        a.mic_track = true;
        assert_eq!(a.layout(), None);
        a.mix_track = false;
        assert_eq!(a.layout(), None);
    }
}
