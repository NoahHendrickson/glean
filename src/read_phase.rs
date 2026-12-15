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
//! multiple of the recording's, two or more, and the last second's frames all
//! sat on one refresh grid, which itself moved no more than two clocks drift
//! apart. With a variable refresh rate they don't, however slowly the rate
//! changes, and ticks read on schedule as they always did. And only while the
//! game runs fast and steady (`crate::thrift`): with frames to spare, moving a
//! read can't leave a tick without one. When either ends the read slides back
//! to its schedule rather than jumping.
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
/// How far the grid may move over a quarter second, as a share of the
/// refresh. A monitor at 239.76 Hz that calls itself 240 moves by 6%.
const DRIFT_PCT: i64 = 10;
/// How much earlier each read gets while the offset slides back, as a share
/// of the frame interval.
const SLIDE_PCT: i64 = 1;
/// The latest a read may be put, as a share of the frame interval.
const MAX_OFFSET_PCT: i64 = 30;

/// Chooses how long after its scheduled time a tick reads the pool.
pub struct ReadPhase {
    /// One refresh, 100 ns units; None if the monitor's rate is no multiple
    /// of the recording's.
    refresh: Option<i64>,
    max_offset: i64,
    slide: i64,
    /// Frames in a quarter second: the grid's drift is judged over each, and
    /// it is trusted after four that passed.
    quarter: u32,
    offset: i64,
    last: Option<i64>,
    /// Frames in a row on the grid.
    on_grid: u32,
    /// The first frame of this quarter second.
    anchor: i64,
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
            slide: frame * SLIDE_PCT / 100,
            quarter: (fps / 4).max(1),
            offset: 0,
            last: None,
            on_grid: 0,
            anchor: 0,
            outside: 0,
        }
    }

    /// How long after its scheduled time the next tick reads the pool.
    pub fn offset(&self) -> i64 {
        self.offset
    }

    /// The tick scheduled at `tick` took a frame composed at `composed`.
    /// A tick that took none is not recorded. `steady`: the game runs fast
    /// and steady, as `Thrift::record` says.
    pub fn record(&mut self, tick: i64, composed: i64, steady: bool) {
        let Some(refresh) = self.refresh else { return };
        let part = |pct: i64| refresh * pct / 100;
        let Some(last) = self.last.replace(composed) else { return };
        // How far apart two frames are, beyond whole refreshes.
        let off = |from: i64| {
            let rest = (composed - from).rem_euclid(refresh);
            rest.min(refresh - rest)
        };
        if off(last) > part(GRID_PCT) {
            self.on_grid = 0;
        } else {
            if self.on_grid.is_multiple_of(self.quarter) {
                if self.on_grid > 0 && off(self.anchor) > part(DRIFT_PCT) {
                    self.on_grid = 0;
                }
                self.anchor = composed;
            }
            self.on_grid = self.on_grid.saturating_add(1);
        }
        if !steady || self.on_grid <= 4 * self.quarter {
            self.outside = 0;
            self.offset = (self.offset - self.slide).max(0);
            return;
        }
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
    use crate::thrift::Thrift;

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
            phase.record(tick, start + (next as f64 * refresh) as i64, true);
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
        assert!(steps[150..].iter().all(|&s| s == 2), "{steps:?}");
        assert_eq!(offsets[150..].iter().collect::<std::collections::BTreeSet<_>>().len(), 1);
        assert!(offsets[150] > 0 && offsets[150] <= T * MAX_OFFSET_PCT / 100);
    }

    #[test]
    fn drift_costs_one_uneven_step_a_refresh() {
        // 239.76 and 240.24 Hz: through a whole refresh about every 4 s,
        // eight times in 4000 ticks.
        for refresh in [R as f64 * 1.001, R as f64 * 0.999] {
            let mut phase = ReadPhase::new(240, FPS);
            let (steps, offsets) = run(&mut phase, 0, refresh, 4000, 2_000);
            let uneven = steps[150..].iter().filter(|&&s| s != 2).count();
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
        let (_, offsets) = run(&mut phase, 0, HNS_PER_SECOND as f64 / 170.0, 240, 2_000);
        assert_eq!(phase.offset(), 0);
        // It slid back.
        assert!(offsets.windows(2).all(|o| o[0] - o[1] <= T * SLIDE_PCT / 100));
    }

    /// Frames `gap(i)` apart from `start` on: how many ticks found none,
    /// reading where a `ReadPhase` for `hz` says.
    fn repeats(start: i64, gap: impl Fn(i64) -> i64, hz: u32) -> usize {
        let (mut phase, mut thrift) = (ReadPhase::new(hz, FPS), Thrift::new(FPS));
        let (mut at, mut i, mut repeats, mut one_free) = (start, 0, 0, false);
        for tick in (0..30 * 120).map(|i| i * T) {
            let read = tick + phase.offset();
            let mut taken = Vec::new();
            while at <= read {
                taken.push(at);
                at += gap(i);
                i += 1;
            }
            if one_free {
                taken.truncate(1);
            }
            repeats += usize::from(taken.is_empty());
            one_free = thrift.record(taken.len() as u32);
            if let Some(&composed) = taken.last() {
                phase.record(tick, composed, one_free);
            }
        }
        repeats
    }

    #[test]
    fn a_slowly_varying_refresh_rate_gets_no_repeats() {
        // A 240 Hz monitor with a variable refresh rate, the frame time
        // swinging by up to 5% over a half to eight seconds: every step from
        // one frame to the next is within the grid's margin.
        for fps in [118, 120, 122, 160, 235, 240] {
            for percent in [0.5, 1.0, 2.0, 5.0] {
                for period in [60.0, 120.0, 240.0, 480.0, 960.0] {
                    let gap = |i: i64| {
                        let swing = percent / 100.0 * (i as f64 * std::f64::consts::TAU / period).sin();
                        (HNS_PER_SECOND as f64 / f64::from(fps) * (1.0 + swing)) as i64
                    };
                    for start in (0..10).map(|tenth| tenth * T / 10) {
                        let (with, without) = (repeats(start, gap, 240), repeats(start, gap, 0));
                        assert!(with <= without, "{fps} fps, {percent}% over {period} from {start}: {with}, {without} before");
                    }
                }
            }
        }
    }

    #[test]
    fn one_odd_frame_only_slides() {
        let mut phase = ReadPhase::new(240, FPS);
        for i in 0..200 {
            phase.record(i * T, i * T, true);
        }
        assert!(phase.offset() > 0);
        phase.record(200 * T, 200 * T + R / 4, true);
        for i in 201..600 {
            let before = phase.offset();
            phase.record(i * T, i * T, true);
            // Back once the grid has held for a second.
            assert!(before - phase.offset() <= T * SLIDE_PCT / 100);
        }
        assert!(phase.offset() > 0);
    }
}
