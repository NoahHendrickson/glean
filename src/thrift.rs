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
//! last second with two buffers. A game can be uneven either way.
//!
//! Each switch costs a short or long step. After a short run with one
//! buffer, wait twice as long before trying again.
//!
//! Pure: the video thread records what each tick took, and tells the capture
//! pool (`platform::capture`) what to leave free.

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

/// Decides how many buffers stay free. See the module docs.
pub struct Thrift {
    window: BusyWindow,
    /// Uneven steps in the last second with both buffers free.
    uneven: BusyWindow,
    frame: i64,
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
    /// For video recorded at `fps`.
    pub fn new(fps: u32) -> Self {
        Self {
            window: BusyWindow::new(fps),
            uneven: BusyWindow::new(fps),
            frame: HNS_PER_SECOND / i64::from(fps.max(1)),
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

    /// What to leave free until the next read. Only the first read counts
    /// because a tick that waited found nothing at first.
    pub fn record(&mut self, drain: Drain, enabled: bool) -> Buffers {
        let frames = if enabled && !drain.waited { drain.frames } else { 0 };
        let composed = self.buffers.composed(drain);
        let last = std::mem::replace(&mut self.last, composed);
        // A tenth of a frame ignores ordinary jitter but catches a step off
        // by one refresh even at 480 Hz and 60 fps.
        let uneven = last.zip(composed).is_some_and(|(a, b)| {
            b.saturating_sub(a).abs_diff(self.frame) > self.frame as u64 / 10
        });
        let ticks = self.window.ticks();
        self.steady += 1;
        let buffers = self.buffers;
        let less_even = frames > 0 && buffers != Buffers::Both && self.less_even(uneven);
        self.buffers = match buffers {
            _ if frames == 0 || less_even => self.start_over(),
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
            Buffers::Check if self.missed => self.start_over(),
            Buffers::Check => {
                self.missed = true;
                Buffers::Check
            }
        };
        self.buffers
    }

    /// Allow the old rate to vary by a quarter plus one step a second.
    /// Stop at three extra steps. Count down to zero on even ticks so
    /// that a long even run cannot hide a new collision.
    fn less_even(&mut self, uneven: bool) -> bool {
        let before = self.uneven.frames();
        let ticks = self.window.ticks();
        self.excess += usize::from(uneven) * ticks;
        self.excess = self.excess.saturating_sub(before + before / 4 + 1);
        self.excess >= 3 * ticks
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
        let mut thrift = Thrift::new(FPS);
        (0..10 * FPS).find(|&i| thrift.record(drain(frames(i), None), true) == Buffers::One)
    }

    /// One that has just got there.
    fn fast() -> Thrift {
        let mut thrift = Thrift::new(FPS);
        for _ in 0..2 * FPS {
            thrift.record(drain(2, None), true);
        }
        assert_eq!(thrift.buffers, Buffers::One);
        thrift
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
        let mut thrift = Thrift::new(FPS);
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
