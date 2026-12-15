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
//! So only while the game gives nearly two frames a tick: two seconds in
//! which every tick found a frame, and a last second near two each. From then
//! on the first tick that finds none ends it, before anything else is
//! decided. A game that slows down without ever leaving a tick empty is found
//! by a check every quarter second, with both buffers free for that tick; two
//! ticks in a row with a single frame end it too. Each time the pool is back
//! to two free buffers for at least two seconds.
//!
//! Pure: the video thread records what each tick took, and tells the capture
//! pool (`platform::capture`) what to leave free.

use crate::busy::BusyWindow;

/// Ticks in a row that found a frame before one buffer is enough, as a
/// multiple of a second's.
const STEADY_SECONDS: usize = 2;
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

/// Decides how many buffers stay free. See the module docs.
pub struct Thrift {
    window: BusyWindow,
    /// Ticks in a row that found a frame.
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
            steady: 0,
            buffers: Buffers::Both,
            check_every: (fps / CHECKS).max(1),
            until_check: 0,
            missed: false,
        }
    }

    /// Records the frames a tick found at its first read, and returns what to
    /// leave free until the next.
    pub fn record(&mut self, frames: u32) -> Buffers {
        self.buffers = match self.buffers {
            _ if frames == 0 => self.start_over(),
            Buffers::Both => {
                self.window.push(frames);
                self.steady += 1;
                let ticks = self.window.ticks();
                if self.steady >= STEADY_SECONDS * ticks && self.window.frames() * 100 >= ticks * FAST_PCT {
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

    fn one(&mut self) -> Buffers {
        self.until_check = self.check_every;
        self.missed = false;
        Buffers::One
    }

    fn start_over(&mut self) -> Buffers {
        self.window.reset();
        self.steady = 0;
        Buffers::Both
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FPS: u32 = 120;

    /// The ticks until one free buffer is enough, if it gets there in ten
    /// seconds, with tick `i` finding `frames(i)`.
    fn after(frames: impl Fn(u32) -> u32) -> Option<u32> {
        let mut thrift = Thrift::new(FPS);
        (0..10 * FPS).find(|&i| thrift.record(frames(i)) == Buffers::One)
    }

    /// One that has just got there.
    fn fast() -> Thrift {
        let mut thrift = Thrift::new(FPS);
        for _ in 0..2 * FPS {
            thrift.record(2);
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
    fn the_first_empty_tick_ends_it_for_two_seconds() {
        for ticks in 0..FPS {
            let mut thrift = fast();
            for _ in 0..ticks {
                // With one buffer free, one frame is all there is to see.
                let frames = if thrift.buffers == Buffers::Check { 2 } else { 1 };
                assert_ne!(thrift.record(frames), Buffers::Both);
            }
            assert_eq!(thrift.record(0), Buffers::Both);
            let back = (0..10 * FPS).find(|_| thrift.record(2) == Buffers::One);
            assert_eq!(back, Some(2 * FPS - 1));
        }
    }

    #[test]
    fn a_game_that_slows_to_a_frame_a_tick_is_found_within_a_quarter_second() {
        let mut thrift = fast();
        let ended = (1..10 * FPS).find(|_| thrift.record(1) == Buffers::Both);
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
            assert_ne!(thrift.record(frames), Buffers::Both);
        }
        assert!(checks > 60);
    }
}
