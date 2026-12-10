//! How often the screen capture should hand us frames.
//!
//! Windows' capture delivers a frame every time the screen updates, up to the
//! monitor's refresh rate. At 240 Hz and 120 fps recording, half of those are
//! copied by the compositor and then thrown away. On Windows 11 24H2 a
//! capture session can ask for a minimum interval between frames; this module
//! picks that interval and decides when to give it up.

use crate::media::HNS_PER_SECOND;

/// The minimum capture interval, in 100 ns units, for a monitor refreshing at
/// `refresh_hz` recorded at `fps`, or `None` to take every frame.
///
/// Frames arrive on refresh boundaries, so the interval is set halfway
/// between two boundaries: with `k` refreshes per recorded frame, it is
/// `k - 0.5` refreshes. That lands on exactly every `k`-th refresh with half a
/// refresh of slack for timing jitter. Only applies when the monitor refreshes
/// at least twice per recorded frame; at, say, 144 Hz and 120 fps there is
/// nothing to skip.
pub fn min_capture_interval_hns(refresh_hz: u32, fps: u32) -> Option<i64> {
    if refresh_hz == 0 || fps == 0 {
        return None;
    }
    // A 239.76 Hz mode reports 239: allow a little under the exact multiple.
    let k = (refresh_hz as f64 / fps as f64 + 0.02).floor() as i64;
    if k < 2 {
        return None;
    }
    Some(((k as f64 - 0.5) * HNS_PER_SECOND as f64 / refresh_hz as f64).round() as i64)
}

/// What the video thread should do about the capture limit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    Fine,
    /// Move the encoder's tick half a frame later.
    ShiftPhase,
    /// Stop limiting and take every frame.
    RemoveLimit,
}

/// Watches whether the capture limit costs us frames, and says what to do.
///
/// With the limit, frames arrive once per recorded frame, on the display's
/// clock, and the encoder samples them on its own timer at the same rate. If
/// the two happen to line up, jitter makes a tick sometimes land just before
/// its frame: that frame is repeated and the next one skipped. Moving the tick
/// half a frame later puts it as far from the arrivals as it can be, and since
/// the two clocks drift apart only slowly, that holds for a long time.
///
/// With variable refresh (G-Sync, or Windows' VRR for windowed games), the
/// screen updates at the game's frame rate instead. A game at 216 fps then
/// delivers a frame only every second update after the interval, about 108 a
/// second, and no phase fixes that. If frames are still missing right after a
/// shift, the limit goes.
///
/// "Missing" means a busy screen (at least 85% of ticks got a new frame) that
/// still missed 1% or more. A static desktop or a 60 fps video sits well
/// below the busy line; a game faster than the recording fills every tick.
#[derive(Debug)]
pub struct RateGuard {
    ticks: u32,
    new_frames: u32,
    window: u32,
    /// Whole windows judged since the last phase shift, if there was one.
    since_shift: Option<u32>,
}

impl RateGuard {
    /// `window` is the number of encoder ticks judged together (2 s worth is
    /// a good size).
    pub fn new(window: u32) -> Self {
        Self { ticks: 0, new_frames: 0, window: window.max(1), since_shift: None }
    }

    /// Records one encoder tick.
    pub fn tick(&mut self, had_new_frame: bool) -> Verdict {
        self.ticks += 1;
        self.new_frames += u32::from(had_new_frame);
        if self.ticks < self.window {
            return Verdict::Fine;
        }
        let (ticks, new) = (self.ticks as f64, self.new_frames as f64);
        self.ticks = 0;
        self.new_frames = 0;
        let missing = new >= 0.85 * ticks && new <= 0.99 * ticks;
        if !missing {
            self.since_shift = self.since_shift.map(|n| n.saturating_add(1));
            return Verdict::Fine;
        }
        match self.since_shift {
            // A shift a window or two ago didn't help: not a phase problem.
            Some(n) if n <= 1 => Verdict::RemoveLimit,
            _ => {
                self.since_shift = Some(0);
                Verdict::ShiftPhase
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn interval_lands_between_refreshes() {
        // 240 Hz, 120 fps: every 2nd refresh, interval 1.5 refreshes = 6.25 ms.
        assert_eq!(min_capture_interval_hns(240, 120), Some(62_500));
        // 239.76 Hz reported as 239 still counts as 2 refreshes per frame.
        assert_eq!(min_capture_interval_hns(239, 120), Some(62_762));
        // 360 Hz, 120 fps: every 3rd refresh.
        assert_eq!(min_capture_interval_hns(360, 120), Some(69_444));
        // 144 Hz, 60 fps: every 2nd refresh (144 / 60 = 2.4).
        assert_eq!(min_capture_interval_hns(144, 60), Some(104_167));
    }

    #[test]
    fn no_interval_without_frames_to_skip() {
        assert_eq!(min_capture_interval_hns(144, 120), None);
        assert_eq!(min_capture_interval_hns(120, 120), None);
        assert_eq!(min_capture_interval_hns(60, 120), None);
        assert_eq!(min_capture_interval_hns(0, 120), None);
        assert_eq!(min_capture_interval_hns(240, 0), None);
    }

    #[test]
    fn interval_never_drops_below_the_recording_rate() {
        // On a fixed refresh, frames land on every k-th refresh, which must
        // be at most one recorded frame apart.
        for refresh in [60, 75, 100, 120, 144, 165, 170, 180, 200, 239, 240, 280, 300, 360, 480, 500] {
            for fps in [30, 60, 90, 120, 144, 240] {
                if let Some(min) = min_capture_interval_hns(refresh, fps) {
                    let period = HNS_PER_SECOND as f64 / refresh as f64;
                    let k = (min as f64 / period).ceil();
                    let delivered = k * period;
                    assert!(delivered <= HNS_PER_SECOND as f64 / fps as f64 * 1.01, "{refresh} Hz {fps} fps");
                }
            }
        }
    }

    fn run(guard: &mut RateGuard, ticks: u32, pattern: impl Fn(u32) -> bool) -> Vec<Verdict> {
        (0..ticks).map(|i| guard.tick(pattern(i))).filter(|v| *v != Verdict::Fine).collect()
    }

    #[test]
    fn guard_leaves_healthy_capture_alone() {
        // A game faster than the recording: every tick has a new frame.
        assert!(run(&mut RateGuard::new(240), 2400, |_| true).is_empty());
        // A static desktop: nothing new.
        assert!(run(&mut RateGuard::new(240), 2400, |_| false).is_empty());
        // A 60 fps video recorded at 120: every other tick.
        assert!(run(&mut RateGuard::new(240), 2400, |i| i % 2 == 0).is_empty());
    }

    #[test]
    fn guard_shifts_phase_once_when_that_fixes_it() {
        let mut g = RateGuard::new(240);
        // Lined up with the arrivals: about one miss in fifty.
        assert_eq!(run(&mut g, 240, |i| i % 50 != 7), vec![Verdict::ShiftPhase]);
        // After the shift every tick gets its frame.
        assert!(run(&mut g, 2400, |_| true).is_empty());
        // Much later the clocks have drifted back into line: shift again.
        assert_eq!(run(&mut g, 240, |i| i % 50 != 7), vec![Verdict::ShiftPhase]);
    }

    #[test]
    fn guard_removes_the_limit_when_shifting_does_not_help() {
        let mut g = RateGuard::new(240);
        // Variable refresh: about 108 new frames per 120 ticks, whatever the phase.
        assert_eq!(run(&mut g, 480, |i| i % 10 != 0), vec![Verdict::ShiftPhase, Verdict::RemoveLimit]);
    }

    #[test]
    fn guard_judges_whole_windows() {
        let mut g = RateGuard::new(10);
        for i in 0..9 {
            assert_eq!(g.tick(i != 0), Verdict::Fine);
        }
        assert_eq!(g.tick(true), Verdict::ShiftPhase); // 9 of 10: busy but missing
        for _ in 0..10 {
            assert_eq!(g.tick(true), Verdict::Fine); // the next window is full
        }
    }
}
