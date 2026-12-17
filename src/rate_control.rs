//! How the encoder spends bits (`video.rate_control`), and the one place
//! the setting and its numbers are checked.

use anyhow::{Result, bail};

use crate::config::{Config, VideoConfig};
use crate::media::VideoCodec;

/// The default mode (quality) is never written, whatever its case: a file
/// that never left the defaults stays readable by 0.4.3 and earlier, which
/// refuse a settings file with any of the rate-control keys.
pub(crate) fn is_default_mode(rate_control: &str) -> bool {
    rate_control.eq_ignore_ascii_case(RateControl::QUALITY)
}

/// A resolved `video.rate_control`. In every mode the maximum bitrate
/// (`Config::max_mbps`) is the ceiling, so the replay buffer, sized for the
/// ceiling, fits any of them. Only `resolve` makes one from settings, so its numbers can be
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

    /// The mode `video` asks for, with its numbers, for `codec` under a
    /// ceiling of `max_mbps` (`Config::max_mbps`).
    ///
    /// A peak average above the ceiling (set before lowering the ceiling,
    /// say) runs at the ceiling; the setting keeps what was written, so
    /// raising the ceiling again brings it back. A quality level outside
    /// the codec's scale is an error.
    pub fn resolve(video: &VideoConfig, codec: VideoCodec, max_mbps: u32) -> Result<Self> {
        match video.rate_control.to_ascii_lowercase().as_str() {
            Self::FLAT => Ok(Self::Flat),
            Self::PEAK => {
                if video.average_mbps == Some(0) {
                    bail!("video.average_mbps must be at least 1");
                }
                let average_mbps = video.average_mbps.unwrap_or((max_mbps / 2).max(1));
                Ok(Self::Peak { average_mbps: average_mbps.min(max_mbps) })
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

    /// The same setting for `to`, when the encoder runs `to` in place of
    /// `from`, the codec asked for (a GPU without AV1). A quality level
    /// moves with `QualityOption::move_level`; the other modes are in Mbps
    /// and stay as they are.
    pub fn for_codec(self, from: VideoCodec, to: VideoCodec) -> Self {
        match self {
            Self::Quality { level } => Self::Quality { level: QualityOption::move_level(level, from, to) },
            other => other,
        }
    }
}

impl Config {
    /// `video.rate_control` with its numbers, checked against the codec,
    /// under the ceiling `max_mbps` (as resolved by `Config::max_mbps`: a
    /// running capture's is fixed when it starts). See `RateControl::resolve`.
    pub fn rate_control(&self, max_mbps: u32) -> Result<RateControl> {
        RateControl::resolve(&self.video, self.codec()?, max_mbps)
    }

    /// The Quality option these settings hold, or None for another mode or
    /// level (Custom in Settings). The maximum doesn't come into it.
    pub fn quality_option(&self) -> Option<QualityOption> {
        QualityOption::of(self.rate_control(self.max_mbps(None)).ok()?, self.codec().ok()?)
    }
}

/// The quality options Settings offers, coarsest first, a level for each
/// codec (`QualityOption::level`).
///
/// Measured in Destiny at 1440p120 with a 300 Mbps maximum on an RTX 5090:
/// High kept fights clean at 180-192 Mbps (finer than NVIDIA Instant Replay
/// at the same bitrate); level 15, then called Ultra and now Insane, ran at
/// the maximum for most of a fight, for the finest picture. Normal and
/// Ultra (level 17) were never recorded live: their levels were picked by
/// re-encoding two of those level 15 clips (`NORMAL_BUSY_MBPS`,
/// `ULTRA_BUSY_MBPS`). Insane keeps level 15, so a settings file that chose
/// Ultra before Ultra became 17 keeps its picture and shows Insane.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum QualityOption {
    Normal,
    High,
    Ultra,
    Insane,
}

/// H.264's High and Insane levels: (High, Insane). Insane was called Ultra
/// when this was measured, so the table says Ultra for level 15.
///
/// Measured on 16 December 2026 on an RTX 5090 at 2560x1440, 120 fps,
/// with a 300 Mbps maximum, on the benchmark's recorded scene (one
/// synthetic scene): luma PSNR against the frames encoded, over a busy and
/// a calm two-second stretch, each after a second to settle
/// (`hardware_quality_levels_across_codecs`). The coarsest H.264 level at
/// least as fine as both AV1's and HEVC's option on both stretches:
///
/// | | busy dB | calm dB | busy Mbps | calm Mbps |
/// |---|---|---|---|---|
/// | High: AV1 20 / HEVC 16 / H.264 15 | 42.1 / 42.0 / 42.3 | 47.9 / 47.4 / 48.4 | 222 / 241 / 275 | 109 / 97 / 126 |
/// | Ultra: AV1 15 / HEVC 12 / H.264 12 | 44.7 / 44.2 / 45.1 | 50.0 / 50.2 / 50.4 | 294 / 304 / 354 | 161 / 171 / 180 |
///
/// H.264 16 fell 0.8 dB short of HEVC 16 on the busy stretch, and 13 just
/// short of HEVC 12. Busy H.264 at Ultra wants more than 300 Mbps: in a
/// long busy scene the maximum holds it to 300, as it does AV1's Ultra.
const H264_MATCH: (u32, u32) = (15, 12);

/// About how many more bits H.264 spends than AV1 at the matching level:
/// 1.12 to 1.24 in the measurement above. HEVC spent about the same as AV1.
const H264_BITS_OVER_AV1: f64 = 1.2;

/// Typical bitrates in a busy game, in Mbps: recorded live in Destiny on 13
/// December 2026 at 2560x1440, 120 fps, AV1, with this build, at level 20
/// (High) and level 15 (then called Ultra, now Insane). One game at one
/// resolution, so only a guide (`QualityOption::busy_mbps`).
pub const HIGH_BUSY_MBPS: f64 = 185.0;
pub const INSANE_BUSY_MBPS: f64 = 285.0;
/// Ultra's, not from a live recording: the two level 15 Destiny clips
/// Normal's figure below comes from, re-encoded offline the same way at
/// level 17, came to 245 Mbps each (1.30 times level 20's 187-189 there;
/// about 551 GB for five hours of those fights). Scored against the level
/// 15 source, mean PSNR-Y over each clip's busiest 12 seconds was about
/// 2.5-2.6 dB above level 20's and about 1 dB under level 15's. Not watched in
/// play.
pub const ULTRA_BUSY_MBPS: f64 = 245.0;
/// Normal's, not from a live recording: two of those Destiny level 15 clips
/// (90 s each) were re-encoded offline on 16 December 2026 with ffmpeg's
/// AV1 NVENC set up as Reverie sets it at 1440p120 (P3, no B-frames, VBR
/// with a quality target, 300 Mbps maximum, spatial AQ), at levels 15 to
/// 30. Level 20 came to 187-189 Mbps and 15 to 277-278, close to the live
/// figures above; 25 came to 0.61-0.62 of 20's bitrate, so 185 x 0.62.
/// Scored against the level 15 source on every second frame, its
/// fifth-percentile VMAF was 98.3 and 98.8 (PSNR-Y about 3 dB under level
/// 20's); 27 saved another tenth of High's bits for about 1 dB more, and 30
/// scored clearly lower (first-percentile VMAF about 95).
pub const NORMAL_BUSY_MBPS: f64 = 115.0;
/// Normal's AV1 level: about 40% smaller files than High in those clips,
/// stopping short of the coarser levels for the picture's sake
/// (`NORMAL_BUSY_MBPS`). HEVC's is the same level moved along the scales
/// (`VideoCodec::rescale_quality`), as the others' are; not measured.
const NORMAL_AV1: u32 = 25;
const NORMAL_HEVC: u32 = 20;
/// Normal's H.264 level, by the rule `H264_MATCH` follows: the coarsest
/// level at least as fine as AV1's Normal, here on luma PSNR, mean and
/// fifth percentile, in both clips. Against AV1 only: HEVC's Normal wasn't
/// measured. The same two level 15 clips were
/// re-encoded offline on 16 December 2026 with ffmpeg's H.264 NVENC set up
/// as Reverie sets it at 1440p120 (P5, two B-frames, VBR with a quality
/// target, 300 Mbps maximum, spatial AQ) and scored the same way:
///
/// | | PSNR-Y mean dB | PSNR-Y 5th pct dB | Mbps | vs H.264 15 |
/// |---|---|---|---|---|
/// | AV1 25 | 44.9 / 45.2 | 41.7 / 41.8 | 115 / 118 | |
/// | H.264 18 | 45.4 / 45.5 | 42.0 / 41.9 | 170 / 172 | 0.70 |
/// | H.264 19 | 44.7 / 44.8 | 41.3 / 41.2 | 150 / 153 | 0.62 |
///
/// 19 would save as much over High as AV1's Normal does, but scored under
/// it (VMAF's fifth percentile too, by about 0.4); 18 is about 30%
/// smaller than High. Scores only: not compared by eye.
const NORMAL_H264: u32 = 18;
/// Normal's busy rate in H.264: High's (`H264_BITS_OVER_AV1`) times the
/// 0.70 measured between H.264 18 and 15 above, so the two keep their
/// measured ratio. The re-encodes themselves ran at 170-172 Mbps, where
/// H.264 15 ran at 243-245, 1.3 times AV1 20.
pub const NORMAL_H264_BUSY_MBPS: f64 = HIGH_BUSY_MBPS * H264_BITS_OVER_AV1 * 0.7;
/// Ultra's AV1 level: the owner's pick from the re-encodes above
/// (`ULTRA_BUSY_MBPS`), between High's 20 and Insane's 15. HEVC's is the
/// same level moved along the scales (`VideoCodec::rescale_quality`), as
/// the others' are; not measured.
const ULTRA_AV1: u32 = 17;
const ULTRA_HEVC: u32 = 14;
/// Ultra's H.264 level. The two clips above were no longer on the PC, so
/// AV1 17 and H.264 12-15 were re-encoded offline on 16 December 2026 from
/// another Destiny clip (NVIDIA Instant Replay, AV1 1440p120 at about 300
/// Mbps, 60 s of it), set up and scored as above:
///
/// | | PSNR-Y mean dB | PSNR-Y 5th pct dB | Mbps | vs H.264 15 |
/// |---|---|---|---|---|
/// | AV1 17 | 47.3 | 45.6 | 270 | |
/// | H.264 15 | 45.0 | 42.6 | 266 | 1.00 |
/// | H.264 14 | 45.7 | 43.2 | 296 | 1.11 |
/// | H.264 13 / 12 | 45.8 | 42.9 | 301 | 1.13 |
///
/// No tested H.264 level reached AV1 17: 13 and 12 averaged about 301 Mbps,
/// at the maximum, and scored alike to this precision, so `NORMAL_H264`'s
/// rule has no answer here. 14 was the finest tested level averaging under
/// the maximum, a step between High and Insane; 13 behaved like Insane.
/// One busy clip; scores only.
const ULTRA_H264: u32 = 14;
/// Ultra's busy rate in H.264: High's times the 1.11 measured between
/// H.264 14 and 15 above, as Normal's keeps its ratio to High.
pub const ULTRA_H264_BUSY_MBPS: f64 = HIGH_BUSY_MBPS * H264_BITS_OVER_AV1 * 1.11;
/// The pixel rate (width x height x fps) they were measured at.
pub const BUSY_PIXEL_RATE: u64 = 2560 * 1440 * 120;

/// How bitrates follow the pixel rate away from the one measured: as its
/// power `PIXEL_RATE_EXPONENT`, so half the pixels per second get about 59%
/// of the bits, not 50%. A rule of thumb, not a measurement: smaller and
/// slower video needs more bits per pixel to look as clean, and the only
/// figures Reverie has are Destiny 2 at 2560x1440, 120 fps (High 180-192
/// Mbps, level 15 285 in fights). Used for Auto's maximum and for the clip
/// size estimates alike, so the two agree.
const PIXEL_RATE_EXPONENT: f64 = 0.75;

/// `measured_mbps`, a rate at `BUSY_PIXEL_RATE`, moved to `pixel_rate`.
pub(crate) fn scale(pixel_rate: u64, measured_mbps: f64) -> f64 {
    measured_mbps * (pixel_rate as f64 / BUSY_PIXEL_RATE as f64).powf(PIXEL_RATE_EXPONENT)
}

/// Bytes `seconds` of video take at `mbps`.
pub fn clip_bytes(mbps: f64, seconds: u32) -> u64 {
    (mbps * 1e6 * f64::from(seconds) / 8.0).round() as u64
}

impl QualityOption {
    /// In the order Settings lists them.
    pub const ALL: [Self; 4] = [Self::Normal, Self::High, Self::Ultra, Self::Insane];
    /// What an unset `video.quality` means.
    pub const DEFAULT: Self = Self::High;

    /// The `video.quality` level for `codec`. HEVC's are AV1's moved along
    /// the scales (`VideoCodec::rescale_quality`), which spent about the
    /// same bits. H.264's were measured against the others' picture: High
    /// and Insane against AV1's and HEVC's (`H264_MATCH`), Normal and Ultra
    /// against AV1's (`NORMAL_H264`, `ULTRA_H264`).
    pub fn level(self, codec: VideoCodec) -> u32 {
        match (self, codec) {
            (Self::Normal, VideoCodec::Av1) => NORMAL_AV1,
            (Self::High, VideoCodec::Av1) => 20,
            (Self::Ultra, VideoCodec::Av1) => ULTRA_AV1,
            (Self::Insane, VideoCodec::Av1) => 15,
            (Self::Normal, VideoCodec::Hevc) => NORMAL_HEVC,
            (Self::High, VideoCodec::Hevc) => 16,
            (Self::Ultra, VideoCodec::Hevc) => ULTRA_HEVC,
            (Self::Insane, VideoCodec::Hevc) => 12,
            (Self::Normal, VideoCodec::H264) => NORMAL_H264,
            (Self::High, VideoCodec::H264) => H264_MATCH.0,
            (Self::Ultra, VideoCodec::H264) => ULTRA_H264,
            (Self::Insane, VideoCodec::H264) => H264_MATCH.1,
        }
    }

    /// A quality level for `from` moved to `to`'s scale: an option's level
    /// becomes that option's level for `to`, so an option stays the same
    /// option; any other level is stretched along the scales
    /// (`VideoCodec::rescale_quality`).
    pub fn move_level(level: u32, from: VideoCodec, to: VideoCodec) -> u32 {
        match Self::ALL.into_iter().find(|option| option.level(from) == level) {
            Some(option) => option.level(to),
            None => from.rescale_quality(level, to),
        }
    }

    /// About what a busy game costs with this option in `codec`, in Mbps,
    /// at `pixel_rate` (width x height x fps): the AV1 rate measured at
    /// 2560x1440, 120 fps, moved along the same curve as Auto's maximum
    /// (`PIXEL_RATE_EXPONENT`), capped at the maximum bitrate. Used for
    /// HEVC too, an assumption: Destiny was recorded live in AV1 only, and on the
    /// synthetic benchmark scene HEVC's matching levels spent about the same
    /// bits. H.264 spends more: a fifth more for High and Insane
    /// (`H264_BITS_OVER_AV1`), and Normal and Ultra have their own figures
    /// (`NORMAL_H264_BUSY_MBPS`, `ULTRA_H264_BUSY_MBPS`).
    pub fn busy_mbps(self, pixel_rate: u64, max_mbps: u32, codec: VideoCodec) -> f64 {
        let measured = match (self, codec) {
            (Self::Normal, VideoCodec::H264) => NORMAL_H264_BUSY_MBPS,
            (Self::Normal, _) => NORMAL_BUSY_MBPS,
            (Self::High, VideoCodec::H264) => HIGH_BUSY_MBPS * H264_BITS_OVER_AV1,
            (Self::High, _) => HIGH_BUSY_MBPS,
            (Self::Ultra, VideoCodec::H264) => ULTRA_H264_BUSY_MBPS,
            (Self::Ultra, _) => ULTRA_BUSY_MBPS,
            (Self::Insane, VideoCodec::H264) => INSANE_BUSY_MBPS * H264_BITS_OVER_AV1,
            (Self::Insane, _) => INSANE_BUSY_MBPS,
        };
        scale(pixel_rate, measured).min(f64::from(max_mbps))
    }

    /// The option `rate` is for `codec`, or none when it is another mode or
    /// level (set by hand in reverie.toml).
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
    use crate::max_bitrate::{auto_max_mbps, pixel_rate};

    #[test]
    fn flat_and_peak_run_against_the_resolved_maximum() {
        let load = |video: &str| Config::from_toml(&format!("[video]\n{video}")).unwrap();
        let (p1440, p1080) = (Some((2560, 1440)), Some((1920, 1080)));
        // Auto: peak averages half of what Auto picked for the capture.
        let peak = load("rate_control = \"peak\"\n");
        assert_eq!(peak.rate_control(peak.max_mbps(p1440)).unwrap(), RateControl::Peak { average_mbps: 150 });
        assert_eq!(peak.rate_control(peak.max_mbps(p1080)).unwrap(), RateControl::Peak { average_mbps: 95 });
        // A set average runs at the resolved maximum when above it, and is
        // kept as written.
        let set = load("rate_control = \"peak\"\naverage_mbps = 250\n");
        assert_eq!(set.rate_control(set.max_mbps(p1440)).unwrap(), RateControl::Peak { average_mbps: 250 });
        assert_eq!(set.rate_control(set.max_mbps(p1080)).unwrap(), RateControl::Peak { average_mbps: 190 });
        assert_eq!(set.video.average_mbps, Some(250));
        // A fixed maximum is the ceiling whatever the capture.
        let fixed = load("max_mbps = 200\nrate_control = \"peak\"\n");
        assert_eq!(fixed.rate_control(fixed.max_mbps(p1080)).unwrap(), RateControl::Peak { average_mbps: 100 });
        let flat = load("max_mbps = 200\nrate_control = \"flat\"\n");
        assert_eq!(flat.rate_control(flat.max_mbps(p1440)).unwrap(), RateControl::Flat);
        // The engine's ceiling is fixed when capture starts.
        assert_eq!(peak.rate_control(300).unwrap(), RateControl::Peak { average_mbps: 150 });
    }

    #[test]
    fn rate_control_settings() {
        let load = |video: &str| Config::from_toml(&format!("[video]\n{video}"));
        // Quality (High) by default, also for a file without the keys, and
        // a default file never gets them written.
        let cfg = Config::default();
        assert_eq!(cfg.rate_control(cfg.max_mbps(None)).unwrap(), RateControl::Quality { level: 20 });
        let text = cfg.to_toml();
        assert!(!text.contains("rate_control") && !text.contains("quality") && !text.contains("average_mbps"), "{text}");
        let fps60 = load("fps = 60\n").unwrap();
        assert_eq!(fps60.rate_control(fps60.max_mbps(None)).unwrap(), RateControl::Quality { level: 20 });
        let flat99 = load("rate_control = \"Flat\"\nquality = 99\n").unwrap();
        assert_eq!(flat99.rate_control(flat99.max_mbps(None)).unwrap(), RateControl::Flat);

        // A file that asks for the default, in any case, saves without the
        // new keys, so an older version (which refuses them) still reads it.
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
        assert_eq!(flat.rate_control(flat.max_mbps(None)).unwrap(), RateControl::Flat);

        // Peak: half the ceiling unless set; never above it.
        let peak = load("bitrate_mbps = 300\nrate_control = \"peak\"\n").unwrap();
        assert_eq!(peak.rate_control(peak.max_mbps(None)).unwrap(), RateControl::Peak { average_mbps: 150 });
        assert_eq!(Config::from_toml(&peak.to_toml()).unwrap(), peak);
        let set = load("bitrate_mbps = 300\nrate_control = \"peak\"\naverage_mbps = 200\n").unwrap();
        assert_eq!(set.rate_control(set.max_mbps(None)).unwrap(), RateControl::Peak { average_mbps: 200 });
        assert_eq!(Config::from_toml(&set.to_toml()).unwrap(), set);
        let low = load("bitrate_mbps = 1\nrate_control = \"peak\"\n").unwrap();
        assert_eq!(low.rate_control(low.max_mbps(None)).unwrap(), RateControl::Peak { average_mbps: 1 });
        let top = load("bitrate_mbps = 300\nrate_control = \"peak\"\naverage_mbps = 300\n").unwrap();
        assert_eq!(top.rate_control(top.max_mbps(None)).unwrap(), RateControl::Peak { average_mbps: 300 });
        // An average above the ceiling runs at the ceiling, and is saved as
        // written: raising the ceiling brings it back.
        let mut over = load("bitrate_mbps = 300\nrate_control = \"peak\"\naverage_mbps = 301\n").unwrap();
        assert_eq!(over.rate_control(over.max_mbps(None)).unwrap(), RateControl::Peak { average_mbps: 300 });
        assert_eq!(Config::from_toml(&over.to_toml()).unwrap(), over);
        over.video.max_mbps = Some(400);
        assert_eq!(over.rate_control(over.max_mbps(None)).unwrap(), RateControl::Peak { average_mbps: 301 });
        assert!(load("rate_control = \"peak\"\naverage_mbps = 0\n").is_err());
        // The average only matters in peak mode.
        assert!(load("bitrate_mbps = 100\naverage_mbps = 200\n").is_ok());

        // Quality: High unless set (AV1 20, and HEVC its rescale, 16); the
        // range follows the codec.
        let hevc = load("codec = \"hevc\"\n").unwrap();
        assert_eq!(hevc.rate_control(hevc.max_mbps(None)).unwrap(), RateControl::Quality { level: 16 });
        // An AV1 level moved to HEVC's scale for a GPU without AV1.
        for (av1, hevc) in [(1, 1), (25, 20), (30, 24), (63, 51)] {
            assert_eq!(RateControl::Quality { level: av1 }.for_codec(VideoCodec::Av1, VideoCodec::Hevc), RateControl::Quality { level: hevc });
        }
        assert_eq!(RateControl::Flat.for_codec(VideoCodec::Av1, VideoCodec::Hevc), RateControl::Flat);
        for (hevc, av1) in [(1, 1), (20, 25), (51, 63)] {
            assert_eq!(VideoCodec::Hevc.rescale_quality(hevc, VideoCodec::Av1), av1);
        }
        assert_eq!(VideoCodec::Av1.rescale_quality(40, VideoCodec::Av1), 40);
        // Unchecked levels (another mode in use) can't overflow.
        assert_eq!(VideoCodec::Av1.rescale_quality(u32::MAX, VideoCodec::Hevc), 51);
        assert_eq!(VideoCodec::Hevc.rescale_quality(u32::MAX, VideoCodec::Av1), 63);
        assert_eq!(VideoCodec::Av1.rescale_quality(0, VideoCodec::Hevc), 1);
        assert_eq!(VideoCodec::Hevc.rescale_quality(0, VideoCodec::Av1), 1);
        assert_eq!(RateControl::Quality { level: u32::MAX }.for_codec(VideoCodec::Av1, VideoCodec::Hevc), RateControl::Quality { level: 51 });
        for (codec, level, ok) in
            [("av1", 1, true), ("av1", 63, true), ("av1", 64, false), ("av1", 0, false), ("hevc", 51, true), ("hevc", 52, false)]
        {
            let cfg = load(&format!("codec = \"{codec}\"\nrate_control = \"quality\"\nquality = {level}\n"));
            assert_eq!(cfg.is_ok(), ok, "{codec} {level}");
            if let Ok(cfg) = cfg {
                assert_eq!(cfg.rate_control(cfg.max_mbps(None)).unwrap(), RateControl::Quality { level });
                assert_eq!(Config::from_toml(&cfg.to_toml()).unwrap(), cfg);
            }
        }

        assert!(load("rate_control = \"cbr\"\n").is_err());
        assert!(load("rate_control = \"\"\n").is_err());
        assert!(load("rate_control = 1\n").is_err(), "not a string");
        assert!(load("rate_contrl = \"peak\"\n").is_err(), "typo");
        // A different mode restarts capture.
        assert!(Config::default().needs_capture_restart(&flat, None));
    }

    #[test]
    fn quality_options_map_to_levels_for_each_codec() {
        let level = |option: QualityOption, codec| option.level(codec);
        assert_eq!(QualityOption::DEFAULT, QualityOption::High);
        let levels = |codec| QualityOption::ALL.map(|option| level(option, codec));
        // Normal, High, Ultra, Insane. The levels settings files have held
        // since High and Ultra came keep their picture: 20 is High, and 15,
        // Ultra until 17 took that name, is Insane.
        assert_eq!(levels(VideoCodec::Av1), [25, 20, 17, 15]);
        assert_eq!(levels(VideoCodec::Hevc), [20, 16, 14, 12]);
        assert_eq!(levels(VideoCodec::H264), [18, 15, 14, 12]);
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
            for rate in [RateControl::Flat, RateControl::Peak { average_mbps: 150 }, RateControl::Quality { level: 30 }] {
                assert_eq!(QualityOption::of(rate, codec), None, "{codec:?} {rate}");
            }
        }
        // An unset level is High for either codec; a GPU without AV1 moves
        // AV1's levels onto HEVC's options.
        let hevc = Config::from_toml("[video]\ncodec = \"hevc\"\n").unwrap();
        let hevc = hevc.rate_control(hevc.max_mbps(None)).unwrap();
        assert_eq!(QualityOption::of(hevc, VideoCodec::Hevc), Some(QualityOption::High));
        for option in QualityOption::ALL {
            let av1 = RateControl::Quality { level: option.level(VideoCodec::Av1) };
            for to in [VideoCodec::Hevc, VideoCodec::H264] {
                assert_eq!(QualityOption::of(av1.for_codec(VideoCodec::Av1, to), to), Some(option), "{to:?}");
            }
        }
    }

    #[test]
    fn h264_has_its_own_measured_levels_and_moves_like_the_others() {
        let level = |option: QualityOption| option.level(VideoCodec::H264);
        assert_eq!((level(QualityOption::High), level(QualityOption::Insane)), H264_MATCH);
        assert_eq!((level(QualityOption::Normal), level(QualityOption::Ultra)), (NORMAL_H264, ULTRA_H264));
        assert!(level(QualityOption::Insane) < level(QualityOption::Ultra) && level(QualityOption::Ultra) < level(QualityOption::High));
        // HEVC's are still AV1's stretched along the scales.
        for option in QualityOption::ALL {
            assert_eq!(VideoCodec::Av1.rescale_quality(option.level(VideoCodec::Av1), VideoCodec::Hevc), option.level(VideoCodec::Hevc));
        }
        let codecs = [VideoCodec::Av1, VideoCodec::Hevc, VideoCodec::H264];
        for from in codecs {
            for to in codecs {
                for option in QualityOption::ALL {
                    // An option stays the option, and comes back exactly.
                    let moved = QualityOption::move_level(option.level(from), from, to);
                    assert_eq!(moved, option.level(to), "{option:?} {from:?} to {to:?}");
                    assert_eq!(QualityOption::move_level(moved, to, from), option.level(from));
                }
                // Another level stretches along the scales and stays in range.
                for custom in [1, 25, 40, u32::MAX] {
                    if QualityOption::ALL.iter().all(|o| o.level(from) != custom) {
                        let moved = QualityOption::move_level(custom, from, to);
                        assert_eq!(moved, from.rescale_quality(custom, to));
                        assert!(to.quality_range().contains(&moved));
                    }
                }
            }
        }
        // H.264 takes HEVC's 1-51 scale.
        let cfg = Config::from_toml("[video]\ncodec = \"h264\"\nrate_control = \"quality\"\nquality = 51\n").unwrap();
        assert_eq!(cfg.rate_control(cfg.max_mbps(None)).unwrap(), RateControl::Quality { level: 51 });
        assert!(Config::from_toml("[video]\ncodec = \"h264\"\nquality = 52\n").is_err());
        let unset = Config::from_toml("[video]\ncodec = \"h264\"\n").unwrap();
        assert_eq!(unset.rate_control(unset.max_mbps(None)).unwrap(), RateControl::Quality { level: H264_MATCH.0 });
        assert_eq!(unset.quality_option(), Some(QualityOption::High));
    }

    #[test]
    fn ultra_before_17_shows_as_insane_and_keeps_its_level() {
        // A file saved when Ultra was level 15 (HEVC 12, H.264 12) keeps that
        // level, so the same picture, and now shows Insane; 17 (HEVC 14,
        // H.264's Ultra) shows Ultra, where it was Custom.
        for (video, option, level) in [
            ("quality = 15\n", QualityOption::Insane, 15),
            ("codec = \"hevc\"\nquality = 12\n", QualityOption::Insane, 12),
            ("codec = \"h264\"\nquality = 12\n", QualityOption::Insane, 12),
            ("quality = 17\n", QualityOption::Ultra, 17),
            ("codec = \"hevc\"\nquality = 14\n", QualityOption::Ultra, 14),
            ("codec = \"h264\"\nquality = 14\n", QualityOption::Ultra, 14),
        ] {
            let cfg = Config::from_toml(&format!("[video]\n{video}")).unwrap();
            assert_eq!(cfg.quality_option(), Some(option), "{video:?}");
            assert_eq!(cfg.rate_control(cfg.max_mbps(None)).unwrap(), RateControl::Quality { level }, "{video:?}");
            // Another codec keeps the option, at that codec's level.
            let codec = cfg.codec().unwrap();
            for to in [VideoCodec::Av1, VideoCodec::Hevc, VideoCodec::H264] {
                let moved = QualityOption::move_level(level, codec, to);
                assert_eq!((moved, QualityOption::of(RateControl::Quality { level: moved }, to)), (option.level(to), Some(option)));
            }
        }
        // The default is still High, and unset stays unset.
        let unset = Config::from_toml("[video]\n").unwrap();
        assert_eq!((unset.quality_option(), unset.video.quality), (Some(QualityOption::High), None));
    }

    #[test]
    fn busy_rates_follow_the_auto_curve_and_stop_at_the_maximum() {
        let (normal, high, ultra, insane) = (QualityOption::Normal, QualityOption::High, QualityOption::Ultra, QualityOption::Insane);
        let busy = |max, codec| QualityOption::ALL.map(|option| option.busy_mbps(BUSY_PIXEL_RATE, max, codec));
        assert_eq!(busy(300, VideoCodec::Av1), [NORMAL_BUSY_MBPS, 185.0, 245.0, 285.0]);
        let [normal_mbps, high_mbps, ..] = busy(300, VideoCodec::Av1);
        assert!(normal_mbps < 0.7 * high_mbps, "Normal is clearly smaller than High");
        // 1080p60 has 0.28 of 1440p120's pixel rate, and gets 0.39 of its
        // bits, as Auto's maximum does (116 of 300 Mbps before rounding).
        let p1080_60 = 1920 * 1080 * 60;
        let share = 0.28125_f64.powf(0.75);
        assert!((high.busy_mbps(p1080_60, 300, VideoCodec::Av1) - 185.0 * share).abs() < 1e-9);
        assert!((ultra.busy_mbps(p1080_60, 300, VideoCodec::Av1) - 245.0 * share).abs() < 1e-9);
        assert!((insane.busy_mbps(p1080_60, 300, VideoCodec::Av1) - 285.0 * share).abs() < 1e-9);
        assert!((normal.busy_mbps(p1080_60, 300, VideoCodec::Av1) - NORMAL_BUSY_MBPS * share).abs() < 1e-9);
        assert!((71.0..72.0).contains(&high.busy_mbps(p1080_60, 300, VideoCodec::Av1)));
        // Insane stays under Auto's maximum at every pixel rate below 400.
        for fps in [30, 60, 120, 144, 240] {
            let rate = pixel_rate((1920, 1080), fps);
            assert!(insane.busy_mbps(rate, 1000, VideoCodec::Av1) < f64::from(auto_max_mbps(rate)) + 5.0, "{fps}");
        }
        // 4K120 has 2.25 times 1440p120's pixel rate: High, Ultra and Insane
        // would want more than the maximum and stop there; Normal stays under.
        let [normal_4k, rest @ ..] = QualityOption::ALL.map(|o| o.busy_mbps(3840 * 2160 * 120, 300, VideoCodec::Av1));
        assert_eq!(rest, [300.0; 3]);
        assert!((normal_4k - NORMAL_BUSY_MBPS * 2.25_f64.powf(0.75)).abs() < 1e-9 && normal_4k < 300.0);
        // A low maximum caps every option at the same rate.
        assert_eq!(busy(100, VideoCodec::Av1), [100.0; 4]);
        // HEVC as AV1; H.264 more, still capped, Normal and Ultra on their
        // own figures.
        assert_eq!(busy(300, VideoCodec::Hevc), busy(300, VideoCodec::Av1));
        let [normal_h264, high_h264, ultra_h264, insane_h264] = busy(300, VideoCodec::H264);
        assert!((high_h264 - 222.0).abs() < 1e-9);
        assert_eq!((normal_h264, ultra_h264, insane_h264), (NORMAL_H264_BUSY_MBPS, ULTRA_H264_BUSY_MBPS, 300.0));
        assert!((normal_h264 / high_h264 - 0.7).abs() < 1e-9, "Normal is clearly smaller than High in H.264 too");
        assert!((ultra_h264 / high_h264 - 1.11).abs() < 1e-9, "Ultra keeps its measured ratio to High in H.264");
        assert!(ultra_h264 < 300.0);
        assert_eq!(clip_bytes(185.0, 30), 693_750_000);
        assert_eq!(clip_bytes(300.0, 90), 3_375_000_000);
    }

    #[test]
    fn capture_restarts_only_when_the_resolved_mode_changes() {
        let load = |video: &str| Config::from_toml(&format!("[video]\nbitrate_mbps = 300\n{video}")).unwrap();
        let restarts = |from: &str, to: &str| load(from).needs_capture_restart(&load(to), None);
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
            let (max, flat_max) = (cfg.max_mbps(None), flat.max_mbps(None));
            assert_eq!((max, flat_max), (300, 300));
            assert_eq!(cfg.estimated_buffer_mb(max), flat.estimated_buffer_mb(flat_max));
            assert_eq!(cfg.disk_buffer_mb(max), flat.disk_buffer_mb(flat_max));
            assert_eq!(cfg.buffer_ram_limit_mb(65_536, max), flat.buffer_ram_limit_mb(65_536, flat_max));
            assert_eq!(cfg.effective_replay_seconds(16_384, max), flat.effective_replay_seconds(16_384, flat_max));
        }
    }
}
