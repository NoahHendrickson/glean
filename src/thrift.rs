//! When the capture pool may be down to one free buffer, so that Windows
//! copies one frame for each recorded one instead of every frame the screen
//! shows.
//!
//! With two buffers free, a tick takes the newest frame, and how many it
//! finds tells `crate::frame_wait` whether the game is faster than the
//! recording. On a fast game that costs a copy for every frame thrown away.
//! With one free, the tick gets the first frame composed after the last read,
//! and sees one however many there were.
//!
//! So only while it changes nothing that shows: two seconds in which every
//! tick found a frame, at a rate well above the recording's. The first tick
//! that finds none ends it, before anything else is decided, and the pool is
//! back to two free buffers for at least two seconds more: around a stutter
//! everything is as if this was not here.
//!
//! Pure: the video thread records what each tick took, and has the capture
//! pool keep a spare frame, which takes up the second buffer, when told to.

use crate::busy::BusyWindow;

/// Ticks in a row that found a frame before one buffer is enough, as a
/// multiple of a second's.
const STEADY_SECONDS: u32 = 2;
/// The frames a second's ticks must have taken, as a share of the ticks.
/// Well above the recording rate: the last count stands for the rate while
/// one buffer is free, and a game near the recording rate saves little.
const FAST_PCT: usize = 125;

/// Decides how many buffers stay free. See the module docs.
pub struct Thrift {
    window: BusyWindow,
    steady: u32,
    one_free: bool,
}

impl Thrift {
    /// For video recorded at `fps`.
    pub fn new(fps: u32) -> Self {
        Self { window: BusyWindow::new(fps), steady: 0, one_free: false }
    }

    /// Records the frames a tick took, after waiting if it did, and returns
    /// whether one free buffer is enough until the next.
    pub fn record(&mut self, frames: u32) -> bool {
        if frames == 0 {
            self.window.reset();
            self.steady = 0;
            self.one_free = false;
        } else if !self.one_free {
            self.window.push(frames);
            self.steady += 1;
            let ticks = self.window.ticks();
            self.one_free =
                self.steady as usize >= STEADY_SECONDS as usize * ticks && self.window.frames() * 100 >= ticks * FAST_PCT;
        }
        self.one_free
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
        (0..10 * FPS).find(|&i| thrift.record(frames(i)))
    }

    #[test]
    fn only_a_game_well_above_the_recording_rate_gets_one_buffer() {
        // Two a tick (240 fps), and 150 fps.
        assert_eq!(after(|_| 2), Some(2 * FPS - 1));
        assert_eq!(after(|i| 1 + u32::from(i % 4 == 0)), Some(2 * FPS - 1));
        // 140, 125 and 120 fps.
        assert_eq!(after(|i| 1 + u32::from(i % 6 == 0)), None);
        assert_eq!(after(|i| 1 + u32::from(i % 24 == 0)), None);
        assert_eq!(after(|_| 1), None);
        // Fast, but a tick finds nothing every second.
        assert_eq!(after(|i| if i % FPS == 7 { 0 } else { 2 }), None);
    }

    #[test]
    fn the_first_empty_tick_ends_it_for_two_seconds() {
        let mut thrift = Thrift::new(FPS);
        for _ in 0..2 * FPS {
            thrift.record(2);
        }
        // One frame a tick is all there is to see now.
        for _ in 0..10 * FPS {
            assert!(thrift.record(1));
        }
        assert!(!thrift.record(0));
        let back = (0..10 * FPS).find(|_| thrift.record(2));
        assert_eq!(back, Some(2 * FPS - 1));
    }
}
