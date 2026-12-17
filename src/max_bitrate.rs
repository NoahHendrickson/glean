//! The maximum bitrate (`video.max_mbps`), the ceiling every rate-control
//! mode stays under and what the replay buffer is sized for: a fixed number,
//! or Auto, which picks it from the capture's resolution and frame rate.

use std::ops::RangeInclusive;

use anyhow::{Result, bail};

use crate::config::{Config, VideoConfig};
use crate::rate_control::scale;

/// Fixed maximums `validate` accepts, in Mbps (Settings offers 100-400).
const MAX_MBPS_RANGE: RangeInclusive<u32> = 1..=1000;
/// The `bitrate_mbps` every settings file had unless changed, up to 0.4.6.
const RETIRED_DEFAULT_MBPS: u32 = 120;

/// In the Destiny fights `rate_control::HIGH_BUSY_MBPS` was measured in,
/// this maximum left room for High's 180-192 Mbps and let level 15 (then Ultra, now Insane) reach 285
/// Mbps (AV1, RTX 5090): Auto's figure there.
const TESTED_MAX_MBPS: f64 = 300.0;

/// Auto's maximum stays within this range, in Mbps, and is a multiple of
/// `AUTO_STEP_MBPS`.
pub const AUTO_RANGE_MBPS: (u32, u32) = (20, 400);
const AUTO_STEP_MBPS: u32 = 10;

pub fn pixel_rate((width, height): (u32, u32), fps: u32) -> u64 {
    u64::from(width) * u64::from(height) * u64::from(fps)
}

/// The automatic maximum bitrate for a capture of `pixel_rate` (width x
/// height x fps), the same for AV1 and HEVC: the tested 300 Mbps moved
/// along the curve, rounded to the nearest 10 within `AUTO_RANGE_MBPS`.
/// Read through `Config::max_mbps`, never directly.
pub fn auto_max_mbps(pixel_rate: u64) -> u32 {
    let (min, max) = AUTO_RANGE_MBPS;
    let step = f64::from(AUTO_STEP_MBPS);
    (((scale(pixel_rate, TESTED_MAX_MBPS) / step).round() * step) as u32).clamp(min, max)
}

/// What capture runs with, for deciding whether settings or a new capture
/// size restart it. The app makes it (`App::running`) and the overlay gets
/// the same one in its model, so both decide alike.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Running {
    /// The maximum it was started with (`Config::max_mbps`): the encoder's
    /// ceiling and what the replay buffer was sized for.
    pub max_mbps: u32,
    /// The size being captured: the frames being encoded, else the size it
    /// started for, if known.
    pub size: Option<(u32, u32)>,
}

impl Running {
    /// Whether `cfg` resolves to another maximum for this size than the one
    /// running: Auto wants another number now that the size is known, or
    /// has changed. The app then restarts capture under the same rules as
    /// for a maximum changed by hand (`App::follow_capture_size`).
    pub fn drifted(&self, cfg: &Config) -> bool {
        cfg.max_mbps(self.size) != self.max_mbps
    }
}

impl VideoConfig {
    /// A file from 0.4.6 or earlier, which always wrote `bitrate_mbps` (120
    /// by default): read only when `max_mbps` is absent, by
    /// `Config::from_toml`. 120, the old default, becomes Auto, any other
    /// number that fixed maximum. Cleared once read and never written, so a
    /// fixed 120 chosen later is saved as `max_mbps` and stays fixed. Read
    /// as any value, so a bad one can't fail a file whose `max_mbps` makes
    /// it moot.
    pub(crate) fn carry_over_retired_max(&mut self) -> Result<()> {
        if let Some(old) = self.retired_bitrate_mbps.take()
            && self.max_mbps.is_none()
        {
            let number = old.as_integer().and_then(|n| u32::try_from(n).ok()).filter(|n| MAX_MBPS_RANGE.contains(n));
            let Some(number) = number else {
                bail!("video.bitrate_mbps must be {}-{}, got {old}", MAX_MBPS_RANGE.start(), MAX_MBPS_RANGE.end());
            };
            self.max_mbps = (number != RETIRED_DEFAULT_MBPS).then_some(number);
        }
        Ok(())
    }

    /// A fixed maximum must be within `MAX_MBPS_RANGE` (`Config::validate`).
    pub(crate) fn check_max(&self) -> Result<()> {
        if let Some(mbps) = self.max_mbps
            && !MAX_MBPS_RANGE.contains(&mbps)
        {
            bail!("video.max_mbps must be {}-{}, got {mbps}", MAX_MBPS_RANGE.start(), MAX_MBPS_RANGE.end());
        }
        Ok(())
    }
}

impl Config {
    /// The maximum bitrate in Mbps for a capture of `capture` (width,
    /// height) at `video.fps`: the fixed `video.max_mbps`, or Auto's
    /// (`auto_max_mbps`). Everything that needs the maximum as a number
    /// gets it here: the encoder's ceiling, the replay buffer's size, the
    /// peak average, the log and the Settings panel.
    ///
    /// Auto with the size not known gives the top of Auto's range: a buffer
    /// sized from it holds whatever Auto later picks. The app sizes the
    /// buffer from the monitor's mode before capture starts, so this is a
    /// fallback.
    pub fn max_mbps(&self, capture: Option<(u32, u32)>) -> u32 {
        self.max_mbps_at(capture.map(|size| pixel_rate(size, self.video.fps)))
    }

    /// The same for a capture of `pixel_rate` (width x height x fps), to
    /// ask about a capture other than these settings' own.
    pub fn max_mbps_at(&self, pixel_rate: Option<u64>) -> u32 {
        self.video.max_mbps.or_else(|| pixel_rate.map(auto_max_mbps)).unwrap_or(AUTO_RANGE_MBPS.1)
    }

    /// What Auto picks for a capture of `capture` at `video.fps`, whether
    /// or not the maximum is Auto now (Settings lists it); None when the
    /// size isn't known.
    pub fn auto_mbps(&self, capture: Option<(u32, u32)>) -> Option<u32> {
        capture.map(|size| auto_max_mbps(pixel_rate(size, self.video.fps)))
    }

    /// Whether going from these settings to `new` changes the maximum or
    /// the rate control that capture, running as `running`, would encode
    /// with (`needs_capture_restart`).
    ///
    /// What runs can differ from what these settings resolve to: after the
    /// size changes, an automatic maximum follows only once capture is free
    /// to restart (`Running::drifted`, `App::follow_capture_size`). That
    /// catching up is not this function's business: settings that leave
    /// the maximum and the rate control as they were never restart capture
    /// for it (an edit to a hotkey must not). Settings that do change them
    /// restart capture unless it already runs with what they ask for.
    pub(crate) fn encoder_changes(&self, new: &Config, running: Option<Running>) -> bool {
        let size = running.and_then(|r| r.size);
        let (old_max, new_max) = (self.max_mbps(size), new.max_mbps(size));
        let wanted = new.rate_control(new_max).ok();
        let changed = old_max != new_max || self.rate_control(old_max).ok() != wanted;
        let running = running.map_or(old_max, |r| r.max_mbps);
        let runs_already = running == new_max && self.rate_control(running).ok() == wanted;
        changed && !runs_already
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn auto_maximum_follows_the_curve() {
        for (w, h, fps, expected) in [
            (1280, 720, 60, 60),
            (1920, 1080, 60, 120),
            (1920, 1080, 120, 190),
            (1920, 1080, 144, 220),
            (1920, 1080, 240, 330),
            (2560, 1440, 60, 180),
            (2560, 1440, 120, 300),
            (2560, 1440, 144, 340),
            (2560, 1440, 165, 380),
            (2560, 1440, 240, 400),
            (3840, 2160, 60, 330),
            (3840, 2160, 120, 400),
        ] {
            assert_eq!(auto_max_mbps(pixel_rate((w, h), fps)), expected, "{w}x{h} at {fps}");
        }
        // Within 20-400 at the extremes, and on the 10 Mbps grid.
        assert_eq!(auto_max_mbps(pixel_rate((640, 480), 1)), 20);
        assert_eq!(auto_max_mbps(pixel_rate((7680, 4320), 360)), 400);
        for fps in 1..=360 {
            assert_eq!(auto_max_mbps(pixel_rate((1920, 1080), fps)) % 10, 0, "{fps}");
        }
    }

    #[test]
    fn old_maximums_load_and_120_becomes_auto() {
        let load = |video: &str| Config::from_toml(&format!("[video]\n{video}")).unwrap();
        // Every release up to 0.4.6 wrote bitrate_mbps, 120 unless changed:
        // the old default becomes Auto, any other number stays fixed.
        assert_eq!(load("bitrate_mbps = 120\n").video.max_mbps, None);
        assert_eq!(load("bitrate_mbps = 300\n").video.max_mbps, Some(300));
        assert_eq!(load("bitrate_mbps = 250\n").video.max_mbps, Some(250));
        assert_eq!(load("bitrate_mbps = 1\n").video.max_mbps, Some(1));
        assert_eq!(load("bitrate_mbps = 1000\n").video.max_mbps, Some(1000));
        // No key at all, or a new file: Auto, the default for a new install.
        assert_eq!(load("fps = 60\n").video.max_mbps, None);
        assert_eq!(Config::default().video.max_mbps, None);
        // The new key wins over the old one, whatever the old one says.
        assert_eq!(load("bitrate_mbps = 300\nmax_mbps = 120\n").video.max_mbps, Some(120));
        assert_eq!(load("bitrate_mbps = 120\nmax_mbps = 200\n").video.max_mbps, Some(200));
        for old in ["-1", "1001", "\"fast\"", "1.5"] {
            assert_eq!(load(&format!("bitrate_mbps = {old}\nmax_mbps = 200\n")).video.max_mbps, Some(200), "{old}");
        }
        // The old key is never written back, and a loaded file equals what
        // it saves.
        for video in ["bitrate_mbps = 120\n", "bitrate_mbps = 300\n", ""] {
            let cfg = load(video);
            let text = cfg.to_toml();
            assert!(!text.contains("bitrate_mbps"), "{text}");
            assert_eq!(Config::from_toml(&text).unwrap(), cfg, "{video:?}");
        }
        // Auto writes nothing, so the file stays as a release before it
        // would write it.
        assert!(!Config::default().to_toml().contains("max_mbps"));
        assert!(load("bitrate_mbps = 300\n").to_toml().contains("max_mbps = 300"));
        // Out of range, under either name.
        for video in [
            "bitrate_mbps = 0\n",
            "bitrate_mbps = 1001\n",
            "bitrate_mbps = -1\n",
            "bitrate_mbps = \"fast\"\n",
            "bitrate_mbps = 1.5\n",
            "max_mbps = 0\n",
            "max_mbps = 1001\n",
        ] {
            assert!(Config::from_toml(&format!("[video]\n{video}")).is_err(), "{video:?}");
        }
        assert!(Config::from_toml("[video]\nmax_mbps = \"auto\"\n").is_err(), "not a number");
        assert!(Config::from_toml("[video]\nmax_mbp = 100\n").is_err(), "typo");
    }

    #[test]
    fn a_fixed_120_chosen_by_hand_stays_fixed() {
        let mut cfg = Config::default();
        cfg.video.max_mbps = Some(120);
        let text = cfg.to_toml();
        assert!(text.contains("max_mbps = 120"), "{text}");
        let back = Config::from_toml(&text).unwrap();
        assert_eq!(back.video.max_mbps, Some(120));
        assert_eq!(back, cfg);
        // And again, as a second save and load would.
        assert_eq!(Config::from_toml(&back.to_toml()).unwrap().video.max_mbps, Some(120));
    }

    #[test]
    fn the_maximum_resolves_from_the_capture_and_frame_rate() {
        let mut cfg = Config::default();
        assert_eq!(cfg.max_mbps(Some((2560, 1440))), 300);
        assert_eq!(cfg.max_mbps(Some((1920, 1080))), 190);
        cfg.video.fps = 60;
        assert_eq!(cfg.max_mbps(Some((1920, 1080))), 120);
        // Size not known yet: the top of Auto's range, which every Auto
        // figure fits under.
        assert_eq!(cfg.max_mbps(None), 400);
        // Asked for another pixel rate than the settings' own (1440p120
        // while they say 60 fps).
        assert_eq!(cfg.max_mbps_at(Some(pixel_rate((2560, 1440), 120))), 300);
        assert_eq!(cfg.max_mbps_at(None), 400);
        // A fixed maximum is that number, whatever the capture.
        cfg.video.max_mbps = Some(250);
        for capture in [None, Some((1280, 720)), Some((3840, 2160))] {
            assert_eq!(cfg.max_mbps(capture), 250);
        }
        assert_eq!(cfg.max_mbps_at(Some(pixel_rate((2560, 1440), 120))), 250);
    }

    #[test]
    fn the_buffer_is_sized_for_the_resolved_maximum() {
        let auto = Config::default();
        let fixed = |mbps| {
            let mut cfg = Config::default();
            cfg.video.max_mbps = Some(mbps);
            cfg
        };
        // Auto at 1440p120 sizes the buffer as a fixed 300 Mbps does, and
        // at 1080p120 as a fixed 190 does.
        for (capture, mbps) in [((2560, 1440), 300), ((1920, 1080), 190)] {
            let max = auto.max_mbps(Some(capture));
            assert_eq!(max, mbps);
            let same = fixed(mbps);
            let same_max = same.max_mbps(Some(capture));
            assert_eq!(auto.estimated_buffer_mb(max), same.estimated_buffer_mb(same_max));
            assert_eq!(auto.disk_buffer_mb(max), same.disk_buffer_mb(same_max));
            assert_eq!(auto.buffer_ram_limit_mb(65_536, max), same.buffer_ram_limit_mb(65_536, same_max));
        }
        // 300 Mbps for a minute is 2.25 GB of video.
        assert!((2250..2260).contains(&auto.estimated_buffer_mb(auto.max_mbps(Some((2560, 1440))))));
        // Before the size is known the buffer is sized for Auto's top, so
        // it is never smaller than what Auto later lets the encoder spend.
        for capture in [(1280, 720), (2560, 1440), (3840, 2160)] {
            assert!(auto.disk_buffer_mb(auto.max_mbps(None)) >= auto.disk_buffer_mb(auto.max_mbps(Some(capture))));
        }
    }

    /// Capture running at `size` with the maximum `cfg` resolves to there,
    /// as it does unless Auto has drifted.
    fn as_resolved(cfg: &Config, size: (u32, u32)) -> Option<Running> {
        Some(Running { max_mbps: cfg.max_mbps(Some(size)), size: Some(size) })
    }

    #[test]
    fn a_new_capture_size_restarts_capture_only_when_auto_moves() {
        let auto = Config::default();
        let mut fixed = Config::default();
        fixed.video.max_mbps = Some(300);
        // Capture running at 1440p120: Auto picked 300 Mbps.
        let max_mbps = auto.max_mbps(Some((2560, 1440)));
        let at = |size| Running { max_mbps, size: Some(size) };
        assert!(!at((2560, 1440)).drifted(&auto));
        // The monitor goes to 1080p: Auto wants 190, so capture restarts
        // with it, as for a new maximum set by hand.
        assert!(at((1920, 1080)).drifted(&auto));
        // A rotated monitor has the same pixels: nothing changes.
        assert!(!at((1440, 2560)).drifted(&auto));
        // A fixed maximum never follows the capture.
        assert!(!at((1920, 1080)).drifted(&fixed));
        // Settings that resolve to the same maximum don't restart capture;
        // ones that don't, do.
        assert!(!auto.needs_capture_restart(&fixed, as_resolved(&auto, (2560, 1440))));
        assert!(!fixed.needs_capture_restart(&auto, as_resolved(&fixed, (2560, 1440))));
        assert!(auto.needs_capture_restart(&fixed, as_resolved(&auto, (1920, 1080))));
        let mut fixed_120 = Config::default();
        fixed_120.video.max_mbps = Some(120);
        assert!(fixed.needs_capture_restart(&fixed_120, as_resolved(&fixed, (2560, 1440))));
        // Capture still runs at the maximum it started with (400, for a
        // larger size) while a recording or a pause keeps it from following
        // the new size, where Auto picks 300.
        let mut fixed_400 = Config::default();
        fixed_400.video.max_mbps = Some(400);
        let mut fixed_200 = Config::default();
        fixed_200.video.max_mbps = Some(200);
        let size = Some((2560, 1440));
        let drifted = Some(Running { max_mbps: 400, size });
        // Settings that leave the maximum alone don't restart capture to
        // catch up (a hotkey edit must not): following the size does that.
        assert!(!auto.needs_capture_restart(&auto, drifted));
        let mut other_hotkey = auto.clone();
        other_hotkey.hotkeys.save_clip = "F9".into();
        assert!(!auto.needs_capture_restart(&other_hotkey, drifted));
        // Nor does a fixed maximum of the number Auto picks now.
        assert!(!auto.needs_capture_restart(&fixed, drifted));
        // A fixed maximum of what already runs is in effect as it is.
        assert!(!auto.needs_capture_restart(&fixed_400, drifted));
        // Any other maximum is a change.
        assert!(auto.needs_capture_restart(&fixed_200, drifted));
        assert!(!auto.needs_capture_restart(&auto, Some(Running { max_mbps: 300, size })));
        // The same for the rate control: peak's default average is half the
        // maximum, so it moves with it.
        let peak = |max: Option<u32>| {
            let mut cfg = Config::default();
            (cfg.video.rate_control, cfg.video.max_mbps) = ("peak".into(), max);
            cfg
        };
        assert!(!peak(None).needs_capture_restart(&peak(None), drifted));
        assert!(!peak(None).needs_capture_restart(&peak(Some(400)), drifted));
        assert!(peak(None).needs_capture_restart(&peak(Some(200)), drifted));
        // A new frame rate restarts capture anyway; Auto's maximum moves
        // with it.
        let mut faster = auto.clone();
        faster.video.fps = 240;
        assert!(auto.needs_capture_restart(&faster, as_resolved(&auto, (2560, 1440))));
        assert_eq!(faster.max_mbps(Some((2560, 1440))), 400);
    }

    #[test]
    fn running_drifts_only_from_what_the_settings_resolve_to() {
        let auto = Config::default();
        // Started before the size was known: 400, and the frames are 1440p.
        let unknown = Running { max_mbps: 400, size: None };
        assert!(!unknown.drifted(&auto));
        assert!(Running { size: Some((2560, 1440)), ..unknown }.drifted(&auto));
        // A fixed maximum set while that runs drifts too unless it is 400.
        let mut fixed = Config::default();
        fixed.video.max_mbps = Some(300);
        assert!(Running { max_mbps: 400, size: Some((2560, 1440)) }.drifted(&fixed));
        fixed.video.max_mbps = Some(400);
        assert!(!Running { max_mbps: 400, size: Some((2560, 1440)) }.drifted(&fixed));
    }
}
