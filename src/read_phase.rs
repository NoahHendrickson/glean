//! When in its interval a tick of the video loop reads the capture pool.
//!
//! On a monitor at a multiple of the recording rate, frames arrive at fixed
//! times within a tick's interval, and those times drift slowly, because the
//! monitor's clock and this PC's are not the same. While a tick reads the
//! pool at about the moment a frame arrives, chance decides whether it gets
//! that frame or the one before, and the recorded picture moves by uneven
//! steps for as long as the two stay lined up. Reading a little later keeps
//! the two apart; what is left is one uneven step each time the drift has
//! gone through a whole refresh.
//!
//! Only when there is a grid to keep clear of: the monitor's rate is a
//! multiple of the recording's, two or more, and the last quarter second's
//! frames all sat on one refresh grid. With a variable refresh rate they
//! don't, and ticks read on schedule as they always did.
//!
//! The frame keeps the tick's time as its pts; only the read moves, and by
//! at most `MAX_OFFSET_PCT` of the frame interval, which leaves a tick that
//! then waits for a late frame (`crate::frame_wait`) time to submit it.
//!
//! Pure: the video thread says when each frame taken was composed, and reads
//! the pool at the tick plus `offset`.

use crate::media::HNS_PER_SECOND;

/// A read this far into a refresh, counted from the compositor's time for
/// the frame, is clear of arrivals: 35% to 85%, as frames reach the pool a
/// little after that time.
const CLEAR_PCT: std::ops::RangeInclusive<i64> = 35..=85;
/// Where a read that has to move goes: just inside, on the early side, so it
/// moves as little as it can.
const AIM_PCT: i64 = 45;
/// Reads in a row outside the clear part before the offset changes.
const OUTSIDE: u32 = 3;
/// How far off the grid a frame may be, as a share of the refresh.
const GRID_PCT: i64 = 5;
/// The latest a read may be put, as a share of the frame interval.
const MAX_OFFSET_PCT: i64 = 30;

/// Chooses how long after its scheduled time a tick reads the pool.
pub struct ReadPhase {
    /// One refresh, 100 ns units; None if the monitor's rate is no multiple
    /// of the recording's.
    refresh: Option<i64>,
    max_offset: i64,
    /// Frames in a row on the grid before it is trusted.
    trusted: u32,
    offset: i64,
    last: Option<i64>,
    on_grid: u32,
    off_grid: u32,
    outside: u32,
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
        let refresh = (multiple >= 2 && near).then(|| frame / i64::from(multiple));
        Self {
            refresh,
            max_offset: frame * MAX_OFFSET_PCT / 100,
            trusted: (fps / 4).max(1),
            offset: 0,
            last: None,
            on_grid: 0,
            off_grid: 0,
            outside: 0,
        }
    }

    /// How long after its scheduled time the next tick reads the pool.
    pub fn offset(&self) -> i64 {
        self.offset
    }

    /// The tick scheduled at `tick` took a frame composed at `composed`.
    /// A tick that took none is not recorded.
    pub fn record(&mut self, tick: i64, composed: i64) {
        let Some(refresh) = self.refresh else { return };
        let part = |pct: i64| refresh * pct / 100;
        let Some(last) = self.last.replace(composed) else { return };
        let step = (composed - last).rem_euclid(refresh);
        if step.min(refresh - step) > part(GRID_PCT) {
            self.on_grid = 0;
            self.outside = 0;
            self.off_grid += 1;
            // No grid any more, rather than one odd frame.
            if self.off_grid >= self.trusted {
                self.offset = 0;
            }
            return;
        }
        self.on_grid = self.on_grid.saturating_add(1);
        if self.on_grid < self.trusted {
            return;
        }
        self.off_grid = 0;
        let clear = part(*CLEAR_PCT.start())..=part(*CLEAR_PCT.end());
        let phase = |offset: i64| (tick + offset - composed).rem_euclid(refresh);
        if clear.contains(&phase(self.offset)) {
            self.outside = 0;
            return;
        }
        self.outside += 1;
        if self.outside < OUTSIDE {
            return;
        }
        self.outside = 0;
        let wanted = if clear.contains(&phase(0)) { 0 } else { (part(AIM_PCT) - phase(0)).rem_euclid(refresh) };
        self.offset = if wanted <= self.max_offset { wanted } else { 0 };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FPS: u32 = 120;
    const T: i64 = HNS_PER_SECOND / FPS as i64;
    const R: i64 = T / 2;

    /// Reads `ticks` ticks of frames composed every `refresh` from `start`,
    /// taking the first composed after the previous read. Returns the steps
    /// between frames taken, in refreshes, and every offset used. `jitter`
    /// moves each read and arrival by a little, as the real ones do.
    fn run(phase: &mut ReadPhase, start: i64, refresh: f64, ticks: i64, jitter: i64) -> (Vec<i64>, Vec<i64>) {
        let arrives = |j: i64| start + (j as f64 * refresh) as i64 + (j * 7919 % 13 - 6) * jitter / 6;
        let (mut next, mut taken, mut steps, mut offsets) = (0i64, None, Vec::new(), Vec::new());
        for i in 0..ticks {
            let tick = i * T;
            offsets.push(phase.offset());
            let read = tick + phase.offset() + (i * 6151 % 11 - 5) * jitter / 5;
            if arrives(next) > read {
                continue;
            }
            if let Some(before) = taken {
                steps.push(next - before);
            }
            taken = Some(next);
            phase.record(tick, start + (next as f64 * refresh) as i64);
            // The buffer is free from now: the next frame to arrive fills it.
            while arrives(next) <= read {
                next += 1;
            }
        }
        (steps, offsets)
    }

    #[test]
    fn a_read_on_the_arrivals_moves_clear_of_them_and_stays() {
        // Frames arrive exactly at each tick, 0.2 ms of jitter either way.
        let mut still = ReadPhase::new(0, FPS);
        let (uneven, _) = run(&mut still, 0, R as f64, 1200, 2_000);
        assert!(uneven.iter().filter(|&&s| s != 2).count() > 100, "the problem is there without it");
        let mut phase = ReadPhase::new(240, FPS);
        let (steps, offsets) = run(&mut phase, 0, R as f64, 1200, 2_000);
        assert!(steps[60..].iter().all(|&s| s == 2), "{steps:?}");
        assert_eq!(offsets[60..].iter().collect::<std::collections::BTreeSet<_>>().len(), 1);
        assert!(offsets[60] > 0 && offsets[60] <= T * MAX_OFFSET_PCT / 100);
    }

    #[test]
    fn drift_costs_one_uneven_step_a_refresh() {
        // 239.76 and 240.24 Hz: through a whole refresh about every 4 s,
        // eight times in 4000 ticks.
        for refresh in [R as f64 * 1.001, R as f64 * 0.999] {
            let mut phase = ReadPhase::new(240, FPS);
            let (steps, offsets) = run(&mut phase, 0, refresh, 4000, 2_000);
            let uneven = steps[60..].iter().filter(|&&s| s != 2).count();
            assert!(uneven <= 10, "{refresh}: {uneven} uneven steps");
            assert!(offsets.iter().all(|&o| (0..=T * MAX_OFFSET_PCT / 100).contains(&o)));
        }
    }

    #[test]
    fn only_a_multiple_of_the_recording_rate_has_a_grid() {
        for (hz, fps, has) in [
            (240, 120, true), (239, 120, true), (360, 120, true), (480, 120, true), (120, 60, true), (144, 72, true),
            (120, 120, false), (144, 120, false), (165, 120, false), (60, 120, false), (0, 120, false), (144, 60, false),
            (200, 120, false),
        ] {
            assert_eq!(ReadPhase::new(hz, fps).refresh.is_some(), has, "{hz} Hz at {fps} fps");
        }
    }

    #[test]
    fn a_variable_refresh_rate_reads_on_schedule() {
        // A game at 170 fps on a 240 Hz monitor with a variable refresh rate.
        let mut phase = ReadPhase::new(240, FPS);
        let (_, offsets) = run(&mut phase, 0, HNS_PER_SECOND as f64 / 170.0, 2400, 2_000);
        assert!(offsets.iter().all(|&o| o == 0));
        // One that starts after a steady stretch had moved the reads.
        let mut phase = ReadPhase::new(240, FPS);
        run(&mut phase, 0, R as f64, 600, 2_000);
        assert!(phase.offset() > 0);
        run(&mut phase, 0, HNS_PER_SECOND as f64 / 170.0, 240, 2_000);
        assert_eq!(phase.offset(), 0);
    }

    #[test]
    fn one_odd_frame_changes_nothing() {
        let mut phase = ReadPhase::new(240, FPS);
        for i in 0..200 {
            phase.record(i * T, i * T);
        }
        let offset = phase.offset();
        assert!(offset > 0);
        phase.record(200 * T, 200 * T + R / 4);
        for i in 201..400 {
            phase.record(i * T, i * T);
            assert_eq!(phase.offset(), offset);
        }
    }
}
