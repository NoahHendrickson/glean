//! When in its interval a tick of the video loop reads the capture pool.
//!
//! On a monitor at a multiple of the recording rate, frames reach the pool
//! at fixed moments within a tick's interval, and those moments drift slowly,
//! because the monitor's clock and this PC's are not the same. While a tick
//! reads the pool at about the moment a frame comes, chance decides whether
//! it gets that frame or the one before, and the recorded picture moves by
//! uneven steps for as long as the two stay lined up: for seconds.
//!
//! Where in the interval that happens can't be told beforehand: from the
//! compositor's time for a frame to the frame being in the pool takes 2 to
//! 3 ms, and differs with what the GPU is doing (measured: 0.53 and 0.75 of a
//! refresh in one recording). So the steps themselves say it: when the frames
//! taken are unevenly apart twice in a quarter second, reads move by half a
//! refresh, as far from the arrivals as they can get, and the next time back.
//!
//! Only while the game gives nearly two frames a tick (`crate::thrift`). A
//! move makes one interval between reads a quarter longer or shorter at most,
//! and with that many frames it still has one. At any other time the reads
//! stay where they are, a whole frame interval apart as ever: that a game
//! slowed down is no reason to move one.
//!
//! The frame keeps the tick's time as its pts; only the read moves, by at
//! most a quarter of the frame interval, which leaves a tick that then waits
//! for a late frame (`crate::frame_wait`) time to submit it.
//!
//! Pure: the video thread says when each frame taken was composed, and reads
//! the pool at the tick plus `offset`.

use crate::media::HNS_PER_SECOND;

/// Uneven steps, each within a quarter second of the last, that move the
/// reads.
const UNEVEN: u32 = 2;

/// Chooses how long after its scheduled time a tick reads the pool.
pub struct ReadPhase {
    /// The recording frame interval, 100 ns units.
    frame: i64,
    /// Ticks in a second: at least that many from one move to the next.
    second: u32,
    /// Half a refresh, 100 ns units; None if the monitor's rate is no
    /// multiple of the recording's, two or more.
    half: Option<i64>,
    offset: i64,
    /// When the last tick's frame was composed.
    last: Option<i64>,
    uneven: u32,
    since_uneven: u32,
    since_move: u32,
}

impl ReadPhase {
    /// For video recorded at `fps` from a monitor at `refresh_hz` (0 if
    /// Windows doesn't say).
    pub fn new(refresh_hz: u32, fps: u32) -> Self {
        let fps = fps.max(1);
        let frame = HNS_PER_SECOND / i64::from(fps);
        // Windows rounds the rate down (239 for 239.76), so near is enough.
        let multiple = (refresh_hz + fps / 2) / fps;
        let near = (multiple * fps).abs_diff(refresh_hz) * 50 <= fps;
        Self {
            frame,
            second: fps,
            half: (multiple >= 2 && near).then(|| frame / i64::from(multiple) / 2),
            offset: 0,
            last: None,
            uneven: 0,
            since_uneven: 0,
            since_move: fps,
        }
    }

    /// How long after its scheduled time the next tick reads the pool.
    pub fn offset(&self) -> i64 {
        self.offset
    }

    /// A tick took the frame composed at `composed`, or none. `fast`: the
    /// game gives nearly two frames a tick, and ticks take the first
    /// (`Buffers::One` and `Buffers::Check`).
    pub fn record(&mut self, composed: Option<i64>, fast: bool) {
        let Some(half) = self.half else { return };
        self.since_move = self.since_move.saturating_add(1);
        let last = std::mem::replace(&mut self.last, composed.filter(|_| fast));
        let (Some(last), Some(composed)) = (last, self.last) else {
            self.uneven = 0;
            return;
        };
        if (composed - last - self.frame).abs() <= half {
            self.since_uneven = self.since_uneven.saturating_add(1);
            return;
        }
        self.uneven = if self.since_uneven < self.second / 4 { self.uneven + 1 } else { 1 };
        self.since_uneven = 0;
        if self.uneven >= UNEVEN && self.since_move >= self.second {
            self.offset = if self.offset == 0 { half } else { 0 };
            self.since_move = 0;
            // The step across the move says nothing.
            self.last = None;
            self.uneven = 0;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FPS: u32 = 120;
    const T: i64 = HNS_PER_SECOND / FPS as i64;
    const R: i64 = T / 2;

    /// Reads `ticks` ticks of frames composed every `refresh` and in the pool
    /// `delay(tick)` later, the first at tick 0, each read and arrival off by
    /// up to `JITTER`, taking the first frame since the previous read.
    /// Returns the steps between frames taken, in refreshes, and the offsets
    /// used.
    fn run(phase: &mut ReadPhase, refresh: f64, ticks: i64, delay: impl Fn(i64) -> i64) -> (Vec<i64>, Vec<i64>) {
        const JITTER: i64 = 2_000;
        let composed = |j: i64| (j as f64 * refresh) as i64 - delay(0);
        let (mut next, mut taken, mut steps, mut offsets) = (0i64, None, Vec::new(), Vec::new());
        for i in 0..ticks {
            let arrives = |j: i64| composed(j) + delay(i) + (j * 7919 % 13 - 6) * JITTER / 6;
            offsets.push(phase.offset());
            let read = i * T + phase.offset() + (i * 6151 % 11 - 5) * JITTER / 5;
            if arrives(next) > read {
                phase.record(None, true);
                continue;
            }
            if let Some(before) = taken {
                steps.push(next - before);
            }
            taken = Some(next);
            phase.record(Some(composed(next)), true);
            while arrives(next) <= read {
                next += 1;
            }
        }
        (steps, offsets)
    }

    fn uneven(steps: &[i64]) -> usize {
        steps.iter().filter(|&&s| s != 2).count()
    }

    fn moves(offsets: &[i64]) -> usize {
        offsets.windows(2).filter(|o| o[0] != o[1]).count()
    }

    #[test]
    fn reads_on_the_arrivals_move_once_wherever_those_are() {
        for tenth in 0..10 {
            // Frames come exactly at each tick, composed up to a refresh before.
            let run = |phase: &mut ReadPhase| run(phase, R as f64, 1200, |_| tenth * R / 10);
            let (steps, _) = run(&mut ReadPhase::new(0, FPS));
            assert!(uneven(&steps) > 100, "the problem is there without it");
            let (steps, offsets) = run(&mut ReadPhase::new(240, FPS));
            assert!(uneven(&steps) <= 4, "{steps:?}");
            assert_eq!(moves(&offsets), 1);
            assert_eq!(offsets.last(), Some(&(R / 2)));
        }
    }

    #[test]
    fn drift_costs_a_few_uneven_steps_each_half_refresh() {
        // 239.76 and 240.24 Hz: a half refresh every two seconds, 17 times in
        // 4000 ticks.
        for refresh in [R as f64 * 1.001, R as f64 * 0.999] {
            let (before, _) = run(&mut ReadPhase::new(0, FPS), refresh, 4000, |_| 0);
            let (after, offsets) = run(&mut ReadPhase::new(240, FPS), refresh, 4000, |_| 0);
            assert!(uneven(&after) * 3 < uneven(&before), "{} uneven steps, {} before", uneven(&after), uneven(&before));
            assert!(moves(&offsets) <= 18, "{} moves", moves(&offsets));
            assert!(offsets.iter().all(|o| [0, R / 2].contains(o)));
        }
    }

    #[test]
    fn a_delay_that_changes_is_followed() {
        // As measured: 0.75 of a refresh, later 0.53, the monitor's clock a
        // little off this PC's.
        let delay = |i: i64| if i < 3600 { R * 75 / 100 } else { R * 53 / 100 };
        let (before, _) = run(&mut ReadPhase::new(0, FPS), R as f64 * 0.99995, 12_000, delay);
        let (after, offsets) = run(&mut ReadPhase::new(240, FPS), R as f64 * 0.99995, 12_000, delay);
        assert!(uneven(&before) > 300, "{}", uneven(&before));
        assert!(uneven(&after) < 20, "{}", uneven(&after));
        assert!(moves(&offsets) <= 4);
    }

    #[test]
    fn only_a_multiple_of_the_recording_rate_moves_reads() {
        for (hz, fps, has) in [
            (240, 120, true), (239, 120, true), (360, 120, true), (480, 120, true), (120, 60, true), (144, 72, true),
            (120, 120, false), (144, 120, false), (165, 120, false), (60, 120, false), (0, 120, false), (144, 60, false),
            (200, 120, false),
        ] {
            let phase = ReadPhase::new(hz, fps);
            assert_eq!(phase.half.is_some(), has, "{hz} Hz at {fps} fps");
            assert!(phase.half.is_none_or(|half| half <= phase.frame / 4));
        }
    }

    #[test]
    fn nothing_moves_unless_the_game_is_fast() {
        let mut phase = ReadPhase::new(240, FPS);
        let uneven = |i: i64| Some(i * T + (i % 2) * R);
        for i in 0..1200 {
            phase.record(uneven(i), false);
            assert_eq!(phase.offset(), 0);
        }
        // Fast: at once, and back no sooner than a second later.
        let mut moved = Vec::new();
        for i in 1200..1500 {
            let before = phase.offset();
            phase.record(uneven(i), true);
            if phase.offset() != before {
                moved.push(i - 1200);
            }
        }
        assert_eq!(moved, [2, 122, 242]);
        // Slower again: the reads stay where they are.
        let at = phase.offset();
        assert!(at > 0);
        for i in 1500..2700 {
            phase.record(uneven(i), false);
            assert_eq!(phase.offset(), at);
        }
    }
}
