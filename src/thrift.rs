//! How many of the capture pool's buffers stay free between reads. With one,
//! Windows copies one frame for each recorded one, instead of every frame
//! the screen shows.
//!
//! With two free, a tick takes the newest of up to two frames, and how many
//! it finds tells `crate::frame_wait` whether the game is faster than the
//! recording. On a fast game that costs a copy for every frame thrown away.
//! With one free, the tick gets the first frame after the last read, and sees
//! one however many there were.
//!
//! Start with two steady seconds and nearly two frames per tick in the
//! last second. Go back to two buffers on the first empty tick. To catch a
//! game that slows without leaving a tick empty, look with both buffers free
//! every quarter second. Two single frames in a row there end it too.
//!
//! When reads coincide with arrivals, taking the first frame can make motion
//! less even. Compare the steps between the frames taken with those in the
//! last second with two buffers. A game can be uneven either way. If the
//! screen keeps time, try reading halfway between arrivals before giving
//! back the buffer. On a screen that drifts faster, that can put reads on
//! top of arrivals just when the game slows down and cost repeated pictures.
//!
//! Each switch costs a short or long step. After a short run with one
//! buffer, wait twice as long before trying again.
//!
//! Pure: the video thread records what each tick took, and tells the capture
//! pool (`platform::capture`) what to leave free.

use std::collections::VecDeque;

use crate::busy::BusyWindow;
use crate::holds::Drain;
use crate::media::HNS_PER_SECOND;

/// Steady seconds before trying one buffer, at first and at most.
const STEADY_SECONDS: usize = 2;
const MAX_SECONDS: usize = 30;
/// After this long with one buffer the saving was worth the switch.
const WORTHWHILE: usize = 10;
/// The frames a second's ticks must have taken, as a share of the ticks. Near
/// the two a tick the pool has room for: at 120 fps, a game at 205 or more.
/// Two ticks in a row then always have three frames or more between them, and
/// a slower game saves little.
const FAST_PCT: usize = 170;
/// Checks in a second on whether the game is still that fast.
const CHECKS: u32 = 4;

/// What the pool leaves free until the next read, and which frame that read
/// takes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Buffers {
    /// Two free; the newest frame.
    #[default]
    Both,
    /// One free; the first frame since the last read.
    One,
    /// Two free, to see whether two frames come; still the first frame, so
    /// that a check doesn't show in the recording.
    Check,
}

impl Buffers {
    /// When the frame taken was composed. A check still takes the first
    /// frame so the picture keeps its pace.
    pub(crate) fn composed(self, drain: Drain) -> Option<i64> {
        if self == Self::Both { drain.newest } else { drain.oldest }
    }
}

/// Where the frames we took fell within a refresh. The time they reached
/// the pool varies with the work on the GPU, so use their compositor times.
struct ReadPhase {
    frame: i64,
    multiple: i64,
    phases: VecDeque<i64>,
    span: usize,
    offset: i64,
    /// Ticks with both buffers to see again after a skipped refresh.
    skipped: usize,
    /// A frame that arrived alone while the pool had room for two.
    single: Option<i64>,
}

impl ReadPhase {
    fn new(fps: u32, hz: u32, ticks: usize) -> Self {
        let multiple = if hz.is_multiple_of(fps) && hz / fps >= 2 { hz / fps } else { 0 };
        let span = 2 * ticks;
        Self {
            frame: HNS_PER_SECOND / i64::from(fps),
            multiple: i64::from(multiple),
            phases: VecDeque::with_capacity(span + 1),
            span,
            offset: 0,
            skipped: 0,
            single: None,
        }
    }

    fn record(&mut self, composed: Option<i64>, drain: Drain, both: bool) {
        if self.multiple == 0 || self.frame == 0 {
            return;
        }
        let Some(time) = composed else {
            self.phases.clear();
            self.single = None;
            return;
        };
        // A gap within a pair, or after a frame that left room for
        // another, is a refresh the game skipped. Moving the read won't
        // fix that. Look for two clean seconds with both buffers again.
        if both {
            self.skipped = self.skipped.saturating_sub(1);
        }
        let half = self.frame / self.multiple / 2;
        let gap = |(a, b): (i64, i64)| b.saturating_sub(a) > 3 * half;
        if (drain.frames > 1 && drain.oldest.zip(drain.newest).is_some_and(gap))
            || self.single.zip(drain.oldest).is_some_and(gap) {
            self.skipped = self.span;
        }
        self.single = if both && drain.frames == 1 { drain.oldest } else { None };
        if self.phases.len() > self.span {
            self.phases.pop_front();
        }
        // Scale one refresh to one tick so a fractional refresh interval
        // doesn't round down and look like drift.
        self.phases.push_back(time.rem_euclid(self.frame) * self.multiple % self.frame);
    }

    /// A collision moves the read half a refresh, then back the next
    /// time. Compare with what we saw in the last second with two free.
    fn try_move(&mut self, window: &BusyWindow, uneven: usize) -> bool {
        if self.skipped > 0 || self.phases.len() <= self.span {
            return false;
        }
        // A game at 225 fps on 240 Hz can skip the first frame of a
        // pair. The second still comes on time. If over a tenth of the
        // ticks found just one and fewer steps were uneven, leave it be.
        let singles = (2 * window.ticks()).saturating_sub(window.frames());
        if singles > uneven.max(window.ticks() / 10) {
            return false;
        }
        // In two seconds a drift of 0.024 refreshes a second moves the
        // grid by about 5%, and 0.048 by nearly 10%. Allow for the tick
        // rounding down by up to 0.002 refreshes a second at 480 Hz.
        let first = self.phases[0];
        let distance = |d: i64| (d + self.frame / 2).rem_euclid(self.frame) - self.frame / 2;
        let drift = distance(self.phases[self.span] - first);
        if drift.abs() * 1000 >= 52 * self.frame {
            return false;
        }
        // With no measurable drift, even steps and hardly any single
        // frames before the switch, a new hitch can be the game slowing.
        if drift.abs() * 100 < self.frame && uneven == 0 && singles < 3 {
            return false;
        }
        // Variable refresh can come back to the same phase. Every frame
        // in between must fit that moving grid within 1% of a refresh.
        for (i, phase) in self.phases.iter().enumerate() {
            let expected = first + drift * i as i64 / self.span as i64;
            if distance(phase - expected).abs() * 100 > self.frame {
                return false;
            }
        }
        self.offset = self.frame / self.multiple / 2 - self.offset;
        // A half refresh takes at least 19 seconds to drift back. Another
        // collision within the two seconds we need to measure again means
        // the move didn't help. Give back the buffer then.
        self.phases.clear();
        true
    }
}

/// Decides how many buffers stay free. See the module docs.
pub struct Thrift {
    window: BusyWindow,
    phase: ReadPhase,
    /// Uneven steps in the last second with both buffers free.
    uneven: BusyWindow,
    last: Option<i64>,
    /// Extra uneven steps with one buffer, in units of 1/fps of a step.
    excess: usize,
    /// Steady seconds needed before the next try.
    seconds: usize,
    /// Consecutive ticks with a frame since the last switch.
    steady: usize,
    buffers: Buffers,
    check_every: u32,
    until_check: u32,
    /// The last tick was a check and found a single frame.
    missed: bool,
}

impl Thrift {
    /// For video recorded at `fps`. A rate of zero means the monitor
    /// didn't report one.
    pub fn new(fps: u32, refresh_hz: u32) -> Self {
        let fps = fps.max(1);
        let window = BusyWindow::new(fps);
        Self {
            phase: ReadPhase::new(fps, refresh_hz, window.ticks()),
            window,
            uneven: BusyWindow::new(fps),
            last: None,
            excess: 0,
            seconds: STEADY_SECONDS,
            steady: 0,
            buffers: Buffers::Both,
            check_every: (fps / CHECKS).max(1),
            until_check: 0,
            missed: false,
        }
    }

    /// How long after the tick to read the pool. Keep the offset even
    /// when the game slows down so no read comes early then.
    pub fn offset(&self) -> i64 {
        self.phase.offset
    }

    /// What to leave free until the next read. Only the first read counts
    /// because a tick that waited found nothing at first.
    pub fn record(&mut self, drain: Drain, enabled: bool) -> Buffers {
        let frames = if enabled && !drain.waited { drain.frames } else { 0 };
        let composed = self.buffers.composed(drain);
        self.phase.record(composed.filter(|_| frames > 0), drain, self.buffers == Buffers::Both);
        let last = std::mem::replace(&mut self.last, composed);
        // A tenth of a frame ignores ordinary jitter but catches a step off
        // by one refresh even at 480 Hz and 60 fps.
        let uneven = last.zip(composed).is_some_and(|(a, b)| {
            b.saturating_sub(a).abs_diff(self.phase.frame) > self.phase.frame as u64 / 10
        });
        let ticks = self.window.ticks();
        self.steady += 1;
        let buffers = self.buffers;
        let less_even = frames > 0 && buffers != Buffers::Both && self.less_even(uneven);
        self.buffers = match buffers {
            _ if frames == 0 => self.start_over(),
            Buffers::Check if frames == 1 && self.missed => self.start_over(),
            _ if less_even && !self.phase.try_move(&self.window, self.uneven.frames()) => self.start_over(),
            Buffers::Both => {
                self.window.push(frames);
                self.uneven.push(u32::from(uneven));
                if self.steady >= self.seconds * ticks && self.window.frames() * 100 >= ticks * FAST_PCT {
                    // The short step into the first frame says nothing about the game.
                    self.last = None;
                    self.steady = 0;
                    self.excess = 0;
                    self.one()
                } else {
                    Buffers::Both
                }
            }
            Buffers::One => {
                self.until_check -= 1;
                if self.until_check == 0 { Buffers::Check } else { Buffers::One }
            }
            Buffers::Check if frames > 1 => self.one(),
            Buffers::Check => {
                self.missed = true;
                Buffers::Check
            }
        };
        self.buffers
    }

    /// Allow the old rate to vary by a quarter plus one step a second.
    /// Act at three extra steps. Count down to zero on even ticks so
    /// that a long even run cannot hide a new collision.
    fn less_even(&mut self, uneven: bool) -> bool {
        let before = self.uneven.frames();
        let ticks = self.window.ticks();
        self.excess += usize::from(uneven) * ticks;
        self.excess = self.excess.saturating_sub(before + before / 4 + 1);
        if self.excess < 3 * ticks {
            return false;
        }
        self.excess = 0;
        true
    }

    fn one(&mut self) -> Buffers {
        self.until_check = self.check_every;
        self.missed = false;
        Buffers::One
    }

    fn start_over(&mut self) -> Buffers {
        if self.buffers != Buffers::Both {
            self.seconds = if self.steady > WORTHWHILE * self.window.ticks() {
                STEADY_SECONDS
            } else {
                (2 * self.seconds).min(MAX_SECONDS)
            };
        }
        // Both windows will be full of fresh ticks before the next try.
        self.last = None;
        self.steady = 0;
        Buffers::Both
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FPS: u32 = 120;

    fn drain(frames: u32, composed: Option<i64>) -> Drain {
        Drain { frames, oldest: composed, newest: composed, ..Drain::NONE }
    }

    /// The ticks until one free buffer is enough, if it gets there in ten
    /// seconds, with tick `i` finding `frames(i)`.
    fn after(frames: impl Fn(u32) -> u32) -> Option<u32> {
        let mut thrift = Thrift::new(FPS, 0);
        (0..10 * FPS).find(|&i| thrift.record(drain(frames(i), None), true) == Buffers::One)
    }

    /// One that has just got there.
    fn fast() -> Thrift {
        let mut thrift = Thrift::new(FPS, 0);
        for _ in 0..2 * FPS {
            thrift.record(drain(2, None), true);
        }
        assert_eq!(thrift.buffers, Buffers::One);
        thrift
    }

    /// Two steady seconds with one short step and one long one, then
    /// alternating steps as the reads land on the arrivals.
    fn collision(hz: u32, actual: f64, variable: bool) -> Thrift {
        let mut thrift = Thrift::new(FPS, hz);
        let refresh = HNS_PER_SECOND as f64 / actual;
        for i in 0..2 * FPS + 5 {
            let both = i < 2 * FPS;
            let late = if both { i == FPS + 10 } else { i % 2 == 1 };
            let j = 2 * i + u32::from(late);
            let mut time = (f64::from(j) * refresh).round() as i64;
            // The first and last phases still agree.
            if variable && i == FPS {
                time += refresh as i64 / 4;
            }
            let pair = both && i != FPS + 11;
            let mut taken = drain(if pair { 2 } else { 1 }, Some(time));
            if pair {
                taken.oldest = Some(time - refresh as i64);
            }
            thrift.record(taken, true);
        }
        thrift
    }

    #[test]
    fn a_collision_moves_the_read_and_a_second_one_too_soon_ends_the_run() {
        for hz in [239.976, 239.988, 240.0, 240.012, 240.024] {
            let mut thrift = collision(240, hz, false);
            let half = HNS_PER_SECOND / 480;
            assert_eq!(thrift.offset(), half);
            assert_eq!(thrift.buffers, Buffers::One);
            for i in 245..251 {
                let time = ((2 * i + i % 2) as f64 * HNS_PER_SECOND as f64 / hz) as i64;
                thrift.record(drain(1, Some(time)), true);
            }
            assert_eq!(thrift.buffers, Buffers::Both);
            assert_eq!(thrift.offset(), half);
        }
    }

    #[test]
    fn another_collision_after_two_steady_seconds_moves_back() {
        let mut thrift = collision(240, 240.0, false);
        assert_ne!(thrift.offset(), 0);
        for i in 245..500 {
            let j = 2 * i + if i >= 490 { i % 2 } else { 0 };
            let frames = if thrift.buffers == Buffers::Check { 2 } else { 1 };
            let mut taken = drain(frames, Some(j * HNS_PER_SECOND / 240));
            if frames == 2 {
                taken.newest = Some((j + 1) * HNS_PER_SECOND / 240);
            }
            assert_ne!(thrift.record(taken, true), Buffers::Both);
            if thrift.offset() == 0 {
                return;
            }
        }
        panic!("the reads never moved back");
    }

    #[test]
    fn neither_a_near_multiple_nor_a_screen_that_drifts_moves_reads() {
        for (hz, actual) in [(239, 239.76), (239, 240.0), (240, 239.76), (240, 239.952), (240, 240.048)] {
            let thrift = collision(hz, actual, false);
            assert_eq!(thrift.offset(), 0);
            assert_eq!(thrift.buffers, Buffers::Both);
        }
    }

    #[test]
    fn variable_refresh_cannot_pass_by_returning_to_the_same_phase() {
        let thrift = collision(240, 240.0, true);
        assert_eq!(thrift.offset(), 0);
        assert_eq!(thrift.buffers, Buffers::Both);
    }

    #[test]
    fn a_slowdown_keeps_the_moved_read_until_capture_restarts() {
        let mut thrift = collision(240, 240.0, false);
        for i in 245..365 {
            thrift.record(drain(1, Some(i * HNS_PER_SECOND / i64::from(FPS))), true);
            assert_eq!(thrift.offset(), HNS_PER_SECOND / 480);
        }
        assert_eq!(thrift.buffers, Buffers::Both);
        assert_eq!(Thrift::new(FPS, 240).offset(), 0);
    }

    #[test]
    fn only_a_game_near_two_frames_a_tick_gets_one_buffer() {
        // 240 and 210 fps.
        assert_eq!(after(|_| 2), Some(2 * FPS - 1));
        assert_eq!(after(|i| 1 + u32::from(i % 4 != 0)), Some(2 * FPS - 1));
        // 200, 180, 150 and 120 fps.
        assert_eq!(after(|i| 1 + u32::from(i % 3 != 0)), None);
        assert_eq!(after(|i| 1 + u32::from(i % 2 == 0)), None);
        assert_eq!(after(|i| 1 + u32::from(i % 4 == 0)), None);
        assert_eq!(after(|_| 1), None);
        // Fast, but a tick finds nothing every second.
        assert_eq!(after(|i| if i % FPS == 7 { 0 } else { 2 }), None);
    }

    #[test]
    fn the_first_empty_tick_ends_it_and_doubles_the_wait() {
        for ticks in 0..FPS {
            let mut thrift = fast();
            for _ in 0..ticks {
                // With one buffer free, one frame is all there is to see.
                let frames = if thrift.buffers == Buffers::Check { 2 } else { 1 };
                assert_ne!(thrift.record(drain(frames, None), true), Buffers::Both);
            }
            assert_eq!(thrift.record(Drain::NONE, true), Buffers::Both);
            let back = (0..10 * FPS).find(|_| thrift.record(drain(2, None), true) == Buffers::One);
            assert_eq!(back, Some(4 * FPS - 1));
        }
    }

    #[test]
    fn short_runs_back_off_until_one_lasts() {
        let mut thrift = Thrift::new(FPS, 0);
        for (i, seconds) in [2, 4, 8, 16, 30, 30, 2].into_iter().enumerate() {
            let back = (1..=31 * FPS).find(|_| thrift.record(drain(2, None), true) == Buffers::One);
            assert_eq!(back, Some(seconds * FPS));
            // Stay fast the second time the wait reaches its limit.
            if i == 5 {
                for _ in 0..10 * FPS {
                    let frames = if thrift.buffers == Buffers::Check { 2 } else { 1 };
                    assert_ne!(thrift.record(drain(frames, None), true), Buffers::Both);
                }
            }
            thrift.record(Drain::NONE, true);
        }
    }

    #[test]
    fn a_collision_ends_even_a_long_run_after_a_few_steps() {
        let mut thrift = fast();
        let frame = HNS_PER_SECOND / i64::from(FPS);
        for i in 0..1200 {
            let frames = if thrift.buffers == Buffers::Check { 2 } else { 1 };
            assert_ne!(thrift.record(drain(frames, Some(i * frame + (i % 2) * 2000)), true), Buffers::Both);
        }
        // Alternately one refresh short and one long.
        let ended = (1200..1206).any(|i| thrift.record(drain(1, Some(i * frame + (i % 2) * frame / 2)), true) == Buffers::Both);
        assert!(ended);
    }

    #[test]
    fn a_game_that_slows_to_a_frame_a_tick_is_found_within_a_quarter_second() {
        let mut thrift = fast();
        let ended = (1..10 * FPS).find(|_| thrift.record(drain(1, None), true) == Buffers::Both);
        assert_eq!(ended, Some(FPS / CHECKS + 2));
    }

    #[test]
    fn one_single_frame_at_a_check_is_looked_at_again() {
        // A game at 225 fps: now and then a tick has only one.
        let mut thrift = fast();
        let mut checks = 0;
        for _ in 0..10 * FPS {
            let frames = match thrift.buffers {
                Buffers::Check => {
                    checks += 1;
                    1 + u32::from(checks % 2 == 0)
                }
                _ => 1,
            };
            assert_ne!(thrift.record(drain(frames, None), true), Buffers::Both);
        }
        assert!(checks > 60);
    }
}
