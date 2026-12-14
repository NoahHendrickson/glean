//! How the encoder spends bits (`video.rate_control`), and the one place
//! the setting and its numbers are checked.

use anyhow::{Result, bail};

use crate::config::VideoConfig;
use crate::media::VideoCodec;

/// The default mode (quality) is never written, whatever its case: a file
/// that never left the defaults stays readable by 0.4.3 and earlier, which
/// refuse a settings file with any of the rate-control keys.
pub(crate) fn is_default_mode(rate_control: &str) -> bool {
    rate_control.eq_ignore_ascii_case(RateControl::QUALITY)
}

/// A resolved `video.rate_control`. In every mode `video.bitrate_mbps` is
/// the ceiling, so the replay buffer, sized for the ceiling, fits any of
/// them. Only `resolve` makes one from settings, so its numbers can be
/// trusted: a peak average is 1 to the ceiling, a quality level is within
/// the codec's scale.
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
    pub const FLAT: &str = "flat";
    pub const PEAK: &str = "peak";
    pub const QUALITY: &str = "quality";

    /// The mode `video` asks for, with its numbers, for `codec`.
    ///
    /// A peak average above the ceiling (set before lowering the ceiling,
    /// say) runs at the ceiling; the setting keeps what was written, so
    /// raising the ceiling again brings it back. A quality level outside
    /// the codec's scale is an error.
    pub fn resolve(video: &VideoConfig, codec: VideoCodec) -> Result<Self> {
        match video.rate_control.to_ascii_lowercase().as_str() {
            Self::FLAT => Ok(Self::Flat),
            Self::PEAK => {
                if video.average_mbps == Some(0) {
                    bail!("video.average_mbps must be at least 1");
                }
                let average_mbps = video.average_mbps.unwrap_or(peak_average(video.bitrate_mbps));
                Ok(Self::Peak { average_mbps: average_mbps.min(video.bitrate_mbps) })
            }
            Self::QUALITY => {
                let range = codec.quality_range();
                let level = video.quality.unwrap_or(QualityOption::DEFAULT.level(codec));
                if !range.contains(&level) {
                    bail!("video.quality must be {}-{} for {}, got {level}", range.start(), range.end(), codec.label());
                }
                Ok(Self::Quality { level })
            }
            other => bail!(
                "video.rate_control must be {:?}, {:?} or {:?}, got {other:?}",
                Self::FLAT,
                Self::PEAK,
                Self::QUALITY
            ),
        }
    }

    /// Suggested average at a given ceiling. Quality mode has no average target.
    pub fn suggested_average_mbps(self, ceiling_mbps: u32) -> Option<u32> {
        match self {
            Self::Flat => Some(ceiling_mbps),
            Self::Peak { .. } => Some(peak_average(ceiling_mbps)),
            Self::Quality { .. } => None,
        }
    }

    /// The same setting for HEVC, when AV1 isn't available.
    pub fn for_hevc_fallback(self) -> Self {
        match self {
            Self::Quality { level } => Self::Quality { level: VideoCodec::Av1.rescale_quality(level, VideoCodec::Hevc) },
            other => other,
        }
    }
}

/// The quality options Settings offers. Each is an AV1 level; other codecs
/// get the same option through `VideoCodec::rescale_quality`.
///
/// Measured in Destiny at 1440p120 with a 300 Mbps maximum on an RTX 5090:
/// High kept fights clean at 180-192 Mbps (finer than NVIDIA Instant Replay
/// at the same bitrate); Ultra ran at the maximum for most of a fight, for
/// the finest picture.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum QualityOption {
    High,
    Ultra,
}

/// Typical bitrates in a busy game, in Mbps: measured in Destiny on 13
/// December 2026 at 2560x1440, 120 fps, AV1, with this build. One game at
/// one resolution, so only a guide (`QualityOption::busy_mbps`).
pub const HIGH_BUSY_MBPS: f64 = 185.0;
pub const ULTRA_BUSY_MBPS: f64 = 285.0;
/// In those Destiny fights, this ceiling left room for High's 180-192 Mbps
/// and let Ultra reach 285 Mbps (AV1, RTX 5090).
const TESTED_CEILING_MBPS: f64 = 300.0;
/// The pixel rate (width x height x fps) they were measured at.
pub const BUSY_PIXEL_RATE: u64 = 2560 * 1440 * 120;

/// Settings stepper (min, max, step) in Mbps. Hand-set values have a wider range.
pub const BITRATE_RANGE: (u32, u32, u32) = (20, 400, 10);

fn peak_average(ceiling_mbps: u32) -> u32 {
    (ceiling_mbps / 2).max(1)
}

pub fn pixel_rate((width, height): (u32, u32), fps: u32) -> u64 {
    u64::from(width) * u64::from(height) * u64::from(fps)
}

fn scale_to(pixel_rate: u64, measured_mbps: f64) -> f64 {
    measured_mbps * pixel_rate as f64 / BUSY_PIXEL_RATE as f64
}

/// Scale the tested ceiling like the clip size estimates, using the same
/// budget for HEVC's matching levels, then round to a Settings step.
pub fn suggested_ceiling_mbps(pixel_rate: u64) -> u32 {
    let (min, max, step) = BITRATE_RANGE;
    let steps = scale_to(pixel_rate, TESTED_CEILING_MBPS) / f64::from(step);
    ((steps.round() * f64::from(step)) as u32).clamp(min, max)
}

/// Bytes `seconds` of video take at `mbps`.
pub fn clip_bytes(mbps: f64, seconds: u32) -> u64 {
    (mbps * 1e6 * f64::from(seconds) / 8.0).round() as u64
}

impl QualityOption {
    pub const ALL: [Self; 2] = [Self::High, Self::Ultra];
    /// What an unset `video.quality` means.
    pub const DEFAULT: Self = Self::High;

    /// The `video.quality` level for `codec`.
    pub fn level(self, codec: VideoCodec) -> u32 {
        let av1 = match self {
            Self::High => 20,
            Self::Ultra => 15,
        };
        VideoCodec::Av1.rescale_quality(av1, codec)
    }

    /// About what a busy game costs with this option, in Mbps, at
    /// `pixel_rate` (width x height x fps): the measured rate in proportion
    /// to 2560x1440 at 120 fps, capped at the maximum bitrate. The same for
    /// HEVC: its matching level spent about the same bits.
    pub fn busy_mbps(self, pixel_rate: u64, max_mbps: u32) -> f64 {
        let measured = match self {
            Self::High => HIGH_BUSY_MBPS,
            Self::Ultra => ULTRA_BUSY_MBPS,
        };
        scale_to(pixel_rate, measured).min(f64::from(max_mbps))
    }

    /// The option `rate` is for `codec`, or none when it is another mode or
    /// level (set by hand in glean.toml).
    pub fn of(rate: RateControl, codec: VideoCodec) -> Option<Self> {
        match rate {
            RateControl::Quality { level } => Self::ALL.into_iter().find(|option| option.level(codec) == level),
            RateControl::Flat | RateControl::Peak { .. } => None,
        }
    }
}

impl std::fmt::Display for RateControl {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Flat => f.write_str(Self::FLAT),
            Self::Peak { average_mbps } => write!(f, "{}, average {average_mbps} Mbps", Self::PEAK),
            Self::Quality { level } => write!(f, "{} {level}", Self::QUALITY),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;

    #[test]
    fn suggestions_follow_the_capture_and_stay_on_the_stepper() {
        for (w, h, fps, expected) in [
            (2560, 1440, 120, 300),
            (2560, 1440, 60, 150),
            (1920, 1080, 60, 80),
            (1920, 1080, 120, 170),
            (1280, 720, 1, 20),
            (3840, 2160, 240, 400),
        ] {
            assert_eq!(suggested_ceiling_mbps(pixel_rate((w, h), fps)), expected);
        }
    }

    #[test]
    fn suggested_average_follows_the_mode_for_both_codecs() {
        for codec in ["av1", "hevc"] {
            for (mode, average) in [("quality", None), ("flat", Some(300)), ("peak", Some(150))] {
                let video = format!("[video]\ncodec = \"{codec}\"\nrate_control = \"{mode}\"\naverage_mbps = 70\n");
                let rate = Config::from_toml(&video).unwrap().rate_control().unwrap();
                assert_eq!(rate.suggested_average_mbps(300), average);
            }
        }
    }

    #[test]
    fn rate_control_settings() {
        let load = |video: &str| Config::from_toml(&format!("[video]\n{video}"));
        // Quality (High) by default, also for a file without the keys, and
        // a default file never gets them written.
        let cfg = Config::default();
        assert_eq!(cfg.rate_control().unwrap(), RateControl::Quality { level: 20 });
        let text = cfg.to_toml();
        assert!(!text.contains("rate_control") && !text.contains("quality") && !text.contains("average_mbps"), "{text}");
        assert_eq!(load("fps = 60\n").unwrap().rate_control().unwrap(), RateControl::Quality { level: 20 });
        assert_eq!(load("rate_control = \"Flat\"\nquality = 99\n").unwrap().rate_control().unwrap(), RateControl::Flat);

        // A file that asks for the default, in any case, saves without the
        // new keys, so an older glean (which refuses them) still reads it.
        for text in ["rate_control = \"quality\"\n", "rate_control = \"Quality\"\n", "rate_control = \"QUALITY\"\n", ""] {
            let cfg = load(text).unwrap();
            assert_eq!(cfg, Config::default(), "{text}");
            let saved = cfg.to_toml();
            for key in ["rate_control", "quality", "average_mbps"] {
                assert!(!saved.contains(key), "{text:?} wrote {key}: {saved}");
            }
        }
        // Flat, set by hand in any case, is saved (lower-cased) and kept.
        let flat = load("rate_control = \"Flat\"\n").unwrap();
        assert_eq!(flat.video.rate_control, "flat");
        assert!(flat.to_toml().contains("rate_control = \"flat\""));
        assert_eq!(Config::from_toml(&flat.to_toml()).unwrap(), flat);
        assert_eq!(flat.rate_control().unwrap(), RateControl::Flat);

        // Peak: half the ceiling unless set; never above it.
        let peak = load("bitrate_mbps = 300\nrate_control = \"peak\"\n").unwrap();
        assert_eq!(peak.rate_control().unwrap(), RateControl::Peak { average_mbps: 150 });
        assert_eq!(Config::from_toml(&peak.to_toml()).unwrap(), peak);
        let set = load("bitrate_mbps = 300\nrate_control = \"peak\"\naverage_mbps = 200\n").unwrap();
        assert_eq!(set.rate_control().unwrap(), RateControl::Peak { average_mbps: 200 });
        assert_eq!(Config::from_toml(&set.to_toml()).unwrap(), set);
        let low = load("bitrate_mbps = 1\nrate_control = \"peak\"\n").unwrap();
        assert_eq!(low.rate_control().unwrap(), RateControl::Peak { average_mbps: 1 });
        let top = load("bitrate_mbps = 300\nrate_control = \"peak\"\naverage_mbps = 300\n").unwrap();
        assert_eq!(top.rate_control().unwrap(), RateControl::Peak { average_mbps: 300 });
        // An average above the ceiling runs at the ceiling, and is saved as
        // written: raising the ceiling brings it back.
        let mut over = load("bitrate_mbps = 300\nrate_control = \"peak\"\naverage_mbps = 301\n").unwrap();
        assert_eq!(over.rate_control().unwrap(), RateControl::Peak { average_mbps: 300 });
        assert_eq!(Config::from_toml(&over.to_toml()).unwrap(), over);
        over.video.bitrate_mbps = 400;
        assert_eq!(over.rate_control().unwrap(), RateControl::Peak { average_mbps: 301 });
        assert!(load("rate_control = \"peak\"\naverage_mbps = 0\n").is_err());
        // The average only matters in peak mode.
        assert!(load("bitrate_mbps = 100\naverage_mbps = 200\n").is_ok());

        // Quality: High unless set (AV1 20, and HEVC its rescale, 16); the
        // range follows the codec.
        let hevc = load("codec = \"hevc\"\n").unwrap();
        assert_eq!(hevc.rate_control().unwrap(), RateControl::Quality { level: 16 });
        // An AV1 level moved to HEVC's scale for a GPU without AV1.
        for (av1, hevc) in [(1, 1), (25, 20), (30, 24), (63, 51)] {
            assert_eq!(RateControl::Quality { level: av1 }.for_hevc_fallback(), RateControl::Quality { level: hevc });
        }
        assert_eq!(RateControl::Flat.for_hevc_fallback(), RateControl::Flat);
        for (hevc, av1) in [(1, 1), (20, 25), (51, 63)] {
            assert_eq!(VideoCodec::Hevc.rescale_quality(hevc, VideoCodec::Av1), av1);
        }
        assert_eq!(VideoCodec::Av1.rescale_quality(40, VideoCodec::Av1), 40);
        // Unchecked levels (another mode in use) can't overflow.
        assert_eq!(VideoCodec::Av1.rescale_quality(u32::MAX, VideoCodec::Hevc), 51);
        assert_eq!(VideoCodec::Hevc.rescale_quality(u32::MAX, VideoCodec::Av1), 63);
        assert_eq!(VideoCodec::Av1.rescale_quality(0, VideoCodec::Hevc), 1);
        assert_eq!(VideoCodec::Hevc.rescale_quality(0, VideoCodec::Av1), 1);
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
        assert!(Config::default().needs_capture_restart(&flat));
    }

    #[test]
    fn quality_options_map_to_levels_for_each_codec() {
        let level = |option: QualityOption, codec| option.level(codec);
        assert_eq!(QualityOption::DEFAULT, QualityOption::High);
        assert_eq!((level(QualityOption::High, VideoCodec::Av1), level(QualityOption::Ultra, VideoCodec::Av1)), (20, 15));
        assert_eq!((level(QualityOption::High, VideoCodec::Hevc), level(QualityOption::Ultra, VideoCodec::Hevc)), (16, 12));
        for codec in [VideoCodec::Av1, VideoCodec::Hevc] {
            for option in QualityOption::ALL {
                let rate = RateControl::Quality { level: option.level(codec) };
                assert_eq!(QualityOption::of(rate, codec), Some(option), "{codec:?} {option:?}");
                // The option survives a codec change and back.
                let other = if codec == VideoCodec::Av1 { VideoCodec::Hevc } else { VideoCodec::Av1 };
                assert_eq!(other.rescale_quality(codec.rescale_quality(option.level(codec), other), codec), option.level(codec));
                assert_eq!(codec.rescale_quality(option.level(codec), other), option.level(other));
            }
            // Anything else is no option ("Custom" in Settings).
            for rate in [RateControl::Flat, RateControl::Peak { average_mbps: 150 }, RateControl::Quality { level: 25 }] {
                assert_eq!(QualityOption::of(rate, codec), None, "{codec:?} {rate}");
            }
        }
        // An unset level is High for either codec; a GPU without AV1 moves
        // AV1's levels onto HEVC's options.
        let hevc = Config::from_toml("[video]\ncodec = \"hevc\"\n").unwrap().rate_control().unwrap();
        assert_eq!(QualityOption::of(hevc, VideoCodec::Hevc), Some(QualityOption::High));
        for option in QualityOption::ALL {
            let av1 = RateControl::Quality { level: option.level(VideoCodec::Av1) };
            assert_eq!(QualityOption::of(av1.for_hevc_fallback(), VideoCodec::Hevc), Some(option));
        }
    }

    #[test]
    fn busy_rates_scale_with_the_pixel_rate_and_stop_at_the_maximum() {
        let (high, ultra) = (QualityOption::High, QualityOption::Ultra);
        assert_eq!((high.busy_mbps(BUSY_PIXEL_RATE, 300), ultra.busy_mbps(BUSY_PIXEL_RATE, 300)), (185.0, 285.0));
        // 1080p60 has 0.28 of 1440p120's pixel rate.
        let p1080_60 = 1920 * 1080 * 60;
        assert_eq!(high.busy_mbps(p1080_60, 300), 185.0 * 0.28125);
        assert_eq!(ultra.busy_mbps(p1080_60, 300), 285.0 * 0.28125);
        // 4K120 would want more than the maximum: both options stop there.
        assert_eq!(high.busy_mbps(3840 * 2160 * 120, 300), 300.0);
        // A low maximum caps both at the same rate.
        assert_eq!((high.busy_mbps(BUSY_PIXEL_RATE, 120), ultra.busy_mbps(BUSY_PIXEL_RATE, 120)), (120.0, 120.0));
        assert_eq!(clip_bytes(185.0, 30), 693_750_000);
        assert_eq!(clip_bytes(300.0, 90), 3_375_000_000);
    }

    #[test]
    fn capture_restarts_only_when_the_resolved_mode_changes() {
        let load = |video: &str| Config::from_toml(&format!("[video]\nbitrate_mbps = 300\n{video}")).unwrap();
        let restarts = |from: &str, to: &str| load(from).needs_capture_restart(&load(to));
        // Numbers a mode doesn't use, or that resolve the same, don't.
        assert!(!restarts("rate_control = \"flat\"\n", "rate_control = \"flat\"\nquality = 30\naverage_mbps = 100\n"));
        assert!(!restarts("", "quality = 20\n"));
        assert!(!restarts("rate_control = \"peak\"\nquality = 10\n", "rate_control = \"peak\"\nquality = 40\n"));
        assert!(!restarts("rate_control = \"quality\"\naverage_mbps = 10\n", "rate_control = \"quality\"\n"));
        assert!(!restarts("rate_control = \"peak\"\n", "rate_control = \"peak\"\naverage_mbps = 150\n"));
        assert!(!restarts("rate_control = \"peak\"\naverage_mbps = 400\n", "rate_control = \"peak\"\naverage_mbps = 500\n"));
        assert!(!restarts("rate_control = \"quality\"\n", "rate_control = \"quality\"\nquality = 20\n"));
        // What the encoder runs does.
        assert!(restarts("", "rate_control = \"peak\"\n"));
        assert!(restarts("rate_control = \"peak\"\n", "rate_control = \"peak\"\naverage_mbps = 200\n"));
        assert!(restarts("rate_control = \"quality\"\n", "rate_control = \"quality\"\nquality = 30\n"));
        assert!(restarts("rate_control = \"quality\"\n", "rate_control = \"peak\"\n"));
        // So does anything else about the video.
        assert!(restarts("rate_control = \"peak\"\n", "rate_control = \"peak\"\nfps = 60\n"));
    }

    #[test]
    fn buffer_is_sized_for_the_ceiling_in_every_mode() {
        let flat = Config::from_toml("[video]\nbitrate_mbps = 300\nrate_control = \"flat\"\n").unwrap();
        for mode in ["rate_control = \"peak\"\n", "rate_control = \"quality\"\nquality = 15\n", ""] {
            let cfg = Config::from_toml(&format!("[video]\nbitrate_mbps = 300\n{mode}")).unwrap();
            assert_eq!(cfg.estimated_buffer_mb(), flat.estimated_buffer_mb());
            assert_eq!(cfg.disk_buffer_mb(), flat.disk_buffer_mb());
            assert_eq!(cfg.buffer_ram_limit_mb(65_536), flat.buffer_ram_limit_mb(65_536));
            assert_eq!(cfg.effective_replay_seconds(16_384), flat.effective_replay_seconds(16_384));
        }
    }
}
