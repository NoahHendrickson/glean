//! Whether a tick of the video loop that found no new frame waits a little
//! for one, and until when.
//!
//! A tick that finds nothing in the capture pool encodes the previous
//! picture again: a held frame. While a game runs faster than the recording,
//! most of those ticks miss a frame that comes a few milliseconds later: the
//! game skipped a refresh or two, or a frame reached the pool just after the
//! tick read it. Such a tick looks again every `POLL` until half a frame
//! interval after its scheduled time, and takes the frame if it comes. The
//! frame keeps the tick's time as its pts, and the next tick stays on
//! schedule.
//!
//! Half a frame interval: on a monitor at twice the recording rate, a frame
//! taken by then still leaves the game's next frame time to reach the pool
//! before the next tick. A screen gap of three refreshes or fewer never needs
//! a repeat; one of four needs one about half the time; one of five or more
//! always needs one (the screen showed one picture across two recorded
//! frames). It also bounds the tick: the wait ends half an interval after the
//! scheduled time at the latest, and the rest of a tick's work (reading back
//! and submitting to the encoder, under a millisecond: the log's NVENC lock
//! waits stay under 0.5 ms) fits in the half left. A frame submitted after a
//! wait leaves the encoder half an interval less before it is read back: five
//! intervals less half on the fast AV1 path, which reads back five frames
//! later; on the B-frame path, read back at the next tick, a group not done by
//! then makes that tick's readback wait for the rest.
//!
//! Only when it can pay off: the last second's ticks were busy (85% or more
//! found a frame, as `holds` counts it) and took at least as many frames as
//! there were ticks. A still desktop, a 60 fps video recorded at 120, and a
//! game slower than the recording (whose repeats no wait can remove) do not
//! wait once that second has passed. When the picture stops, the first two
//! ticks wait in vain, then ticks stop waiting until a frame comes again.
//!
//! Pure: the video thread asks for a deadline, polls the pool until then,
//! and records what each tick took.

use crate::media::HNS_PER_SECOND;

/// How often a waiting tick looks at the pool: 0.5 ms.
pub const POLL: i64 = HNS_PER_SECOND / 2000;
/// Waits in a row that got nothing, after which ticks stop waiting until a
/// frame comes: the picture stopped. Two is the longest hold the held-frame
/// diagnostics count (`holds`).
const MAX_VAIN: u8 = 2;
/// The window never exceeds this many ticks.
const WINDOW_MAX: usize = 512;

/// Whether a waiting tick that woke at `now` is too far past its `deadline`
/// to read the pool: more than one `POLL`. The timer overslept, and a frame
/// in the pool by now belongs to the next tick.
pub fn overslept(deadline: i64, now: i64) -> bool {
    now > deadline + POLL
}

/// Decides which ticks wait for a frame. See the module docs.
pub struct FrameWait {
    /// The recording frame interval, 100 ns units.
    frame: i64,
    /// Frames each of the last second's ticks took from the pool (at most
    /// 255), the oldest at `pos` once the window is full.
    taken: Box<[u8]>,
    pos: usize,
    filled: usize,
    /// Frames taken in the window.
    frames: u32,
    /// Ticks in the window that took a frame.
    new_ticks: u32,
    /// Ticks in a row that waited and got nothing.
    vain: u8,
}

impl FrameWait {
    /// For video recorded at `fps`.
    pub fn new(fps: u32) -> Self {
        let fps = fps.max(1);
        Self {
            frame: HNS_PER_SECOND / i64::from(fps),
            taken: vec![0; (fps as usize).min(WINDOW_MAX)].into_boxed_slice(),
            pos: 0,
            filled: 0,
            frames: 0,
            new_ticks: 0,
            vain: 0,
        }
    }

    /// For the tick scheduled at `tick` that found no frame when it read the
    /// pool at `now`: until when it may wait for one, or None to repeat the
    /// previous picture at once. A tick that woke too late to wait gets None.
    pub fn deadline(&self, tick: i64, now: i64) -> Option<i64> {
        let deadline = tick + self.frame / 2;
        (self.pays_off() && now < deadline).then_some(deadline)
    }

    fn pays_off(&self) -> bool {
        let window = self.taken.len() as u32;
        self.vain < MAX_VAIN
            && self.filled == self.taken.len()
            && self.new_ticks * 100 >= window * 85
            && self.frames >= window
    }

    /// Records what a tick took from the pool in the end (after waiting,
    /// if it did): `frames`, 0 if it repeated the previous picture.
    pub fn record(&mut self, frames: u32, waited: bool) {
        let taken = frames.min(255) as u8;
        // Slots not yet filled are 0, so this is right before the window is full.
        let old = std::mem::replace(&mut self.taken[self.pos], taken);
        self.frames = self.frames - u32::from(old) + u32::from(taken);
        self.new_ticks = self.new_ticks - u32::from(old > 0) + u32::from(taken > 0);
        self.pos = (self.pos + 1) % self.taken.len();
        self.filled = (self.filled + 1).min(self.taken.len());
        if taken > 0 {
            self.vain = 0;
        } else if waited {
            self.vain = self.vain.saturating_add(1);
        }
    }
}

#[cfg(test)]
mod tests {
    //! The simulation: frames reach the pool at given times; each tick reads
    //! the pool `WAKE` after its scheduled time and takes everything there,
    //! and when it finds nothing and `FrameWait` allows, reads it again every
    //! `POLL` until the deadline, as the video loop does. It assumes a frame
    //! can be read the moment it arrives, the timer wakes exactly when asked,
    //! and reading the pool takes no time.

    use super::*;

    const FPS: u32 = 120;
    const T: i64 = HNS_PER_SECOND / FPS as i64;
    /// One refresh of a 240 Hz monitor.
    const R: i64 = T / 2;
    const WAKE: i64 = 50;
    const MS: i64 = 10_000;

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    struct Tick {
        frames: u32,
        waited: bool,
        /// When the tick last read the pool.
        read: i64,
    }

    /// Ticks `0..ticks` over frames arriving at `arrivals` (sorted), with or
    /// without waiting.
    fn simulate(arrivals: &[i64], ticks: i64, wait: bool) -> Vec<Tick> {
        let mut fw = FrameWait::new(FPS);
        let mut next = 0;
        let mut take = |read: i64| {
            let start = next;
            while next < arrivals.len() && arrivals[next] <= read {
                next += 1;
            }
            (next - start) as u32
        };
        let mut out = Vec::new();
        for i in 0..ticks {
            let tick = i * T;
            let mut read = tick + WAKE;
            let mut frames = take(read);
            let mut waited = false;
            if frames == 0 && wait && let Some(deadline) = fw.deadline(tick, read) {
                waited = true;
                while frames == 0 && read < deadline {
                    read = (read + POLL).min(deadline);
                    frames = take(read);
                }
            }
            fw.record(frames, waited);
            out.push(Tick { frames, waited, read });
        }
        out
    }

    /// The ticks that took no frame, from `from` on (the start of a
    /// simulation holds until the first frame).
    fn held(ticks: &[Tick], from: usize) -> Vec<usize> {
        (from..ticks.len()).filter(|&i| ticks[i].frames == 0).collect()
    }

    /// (ticks that waited, those of them that got a frame).
    fn waits(ticks: &[Tick]) -> (usize, usize) {
        let waited = ticks.iter().filter(|t| t.waited);
        (waited.clone().count(), waited.filter(|t| t.frames > 0).count())
    }

    /// A 240 Hz refresh grid, refresh `j` arriving 1 ms before tick `j / 2`
    /// (even `j`) or 3.17 ms after it (odd `j`).
    fn refresh(j: i64) -> i64 {
        j * R - MS
    }

    #[test]
    fn steady_240_frames_a_second_never_wait() {
        let arrivals: Vec<i64> = (0..2400).map(refresh).collect();
        let ticks = simulate(&arrivals, 1199, true);
        assert_eq!(held(&ticks, 0), Vec::<usize>::new());
        assert_eq!(waits(&ticks), (0, 0));
    }

    #[test]
    fn a_game_at_220_keeps_only_the_holds_the_screen_made() {
        // About 220 frames a second: every 12th refresh skipped (a gap of two
        // refreshes, one frame interval, which on its own never holds).
        // One event a second, at tick m = 120 s + 20, which keeps clear of
        // those skips.
        let m = |s: i64| 120 * s + 20;
        let mut skip: Vec<i64> = Vec::new();
        let mut delayed: Vec<(i64, i64)> = Vec::new();
        // 1: a refresh skipped and the next frame delivered 1.3 ms late, just
        //    after its tick read the pool (gap 1.0 in the log).
        skip.push(2 * m(1) - 1);
        delayed.push((2 * m(1), 13_000));
        // 2: three refreshes from a frame just before a tick (gap 1.5).
        skip.extend([2 * m(2) + 1, 2 * m(2) + 2]);
        // 3: four refreshes from a frame just after a tick (gap 2.0).
        skip.extend([2 * m(3) + 2, 2 * m(3) + 3, 2 * m(3) + 4]);
        // 4: four refreshes from a frame just before a tick (gap 2.0).
        skip.extend([2 * m(4) + 1, 2 * m(4) + 2, 2 * m(4) + 3]);
        // 5: five refreshes from a frame just before a tick (gap 2.5, x2).
        skip.extend((1..=4).map(|k| 2 * m(5) + k));
        // 6: five refreshes from a frame just after a tick (gap 2.5).
        skip.extend((2..=5).map(|k| 2 * m(6) + k));
        let mut arrivals: Vec<i64> = (0..8 * 240)
            .filter(|j| j % 12 != 11 && !skip.contains(j))
            .map(|j| refresh(j) + delayed.iter().find(|d| d.0 == j).map_or(0, |d| d.1))
            .collect();
        arrivals.sort_unstable();
        let rate = arrivals.len() as f64 / 8.0;
        assert!((215.0..=225.0).contains(&rate), "{rate}");
        let m = |s: i64| m(s) as usize;

        let before = simulate(&arrivals, 8 * 120 - 1, false);
        assert_eq!(
            held(&before, 1),
            [m(1), m(2) + 1, m(3) + 2, m(4) + 1, m(5) + 1, m(5) + 2, m(6) + 2],
        );

        let after = simulate(&arrivals, 8 * 120 - 1, true);
        // Left: a gap of four refreshes from just before a tick, and one
        // held frame for each gap of five.
        assert_eq!(held(&after, 1), [m(4) + 1, m(5) + 1, m(6) + 2]);
        // Every tick that found nothing waited; four got their frame.
        assert_eq!(waits(&after), (7, 4));
        // The late delivery was taken at the first look after it came.
        assert_eq!(after[m(1)].read, m(1) as i64 * T + WAKE + POLL);
        // Gap 1.5: the frame came 3.17 ms after the tick, seen at 3.5 ms.
        assert_eq!(after[m(2) + 1].read, (m(2) + 1) as i64 * T + WAKE + 7 * POLL);
        // A tick that took its frame by waiting leaves the next one its own.
        for i in [m(1), m(2) + 1, m(3) + 2, m(5) + 2] {
            assert!(after[i + 1].frames > 0 && !after[i + 1].waited, "tick {i}");
        }
    }

    #[test]
    fn a_still_screen_waits_twice_then_not_at_all() {
        // Two seconds of a game, then nothing for three, then the game again.
        let arrivals: Vec<i64> = (0..480).chain(1200..1680).map(refresh).collect();
        let ticks = simulate(&arrivals, 839, true);
        assert_eq!(waits(&ticks), (2, 0));
        assert!(ticks[241].waited && ticks[242].waited && !ticks[243].waited);
        // Once the game has run for a second again, a tick that finds
        // nothing waits again: refresh 1681 comes 3.17 ms after tick 840.
        let arrivals: Vec<i64> =
            (0..480).chain(1200..1920).filter(|j| !(1679..=1680).contains(j)).map(refresh).collect();
        let ticks = simulate(&arrivals, 900, true);
        assert_eq!(waits(&ticks), (3, 1));
        assert!(ticks[840].waited && ticks[840].frames == 1);
        // A desktop that never moved: no waits at all.
        let ticks = simulate(&[], 600, true);
        assert_eq!(waits(&ticks), (0, 0));
    }

    #[test]
    fn content_slower_than_the_recording_never_waits() {
        // A 60 fps video: a frame every other tick, half the ticks held.
        let arrivals: Vec<i64> = (0..600).map(|k| k * 2 * T - MS).collect();
        let ticks = simulate(&arrivals, 1200, true);
        assert_eq!(held(&ticks, 1).len(), 600);
        assert_eq!(waits(&ticks), (0, 0));
        // A game at 110 fps: busy (92% of ticks find a frame), but its ten
        // repeats a second are its own and no wait can remove them.
        let arrivals: Vec<i64> = (0..330).map(|k| k * HNS_PER_SECOND / 110 + MS).collect();
        let ticks = simulate(&arrivals, 360, true);
        assert_eq!(waits(&ticks), (0, 0));
    }

    #[test]
    fn a_wait_ends_at_half_a_frame_interval() {
        let mut fw = FrameWait::new(FPS);
        for _ in 0..FPS {
            fw.record(2, false);
        }
        let tick = 1000 * T;
        assert_eq!(fw.deadline(tick, tick + WAKE), Some(tick + T / 2));
        // A tick that woke half an interval late does not wait at all.
        assert_eq!(fw.deadline(tick, tick + T / 2), None);

        // A frame 0.1 ms after the deadline: the tick looks one last time
        // exactly at the deadline, holds, and the next tick takes it.
        let mut arrivals: Vec<i64> = (0..480).filter(|j| !(239..=241).contains(j)).map(refresh).collect();
        arrivals.push(120 * T + T / 2 + 1_000);
        arrivals.sort_unstable();
        let ticks = simulate(&arrivals, 240, true);
        assert_eq!(held(&ticks, 1), [120]);
        assert_eq!(ticks[120].read, 120 * T + T / 2);
        // The frame that came too late, and refresh 242 with it.
        assert_eq!(ticks[121].frames, 2);

        // The timer waking more than one poll past the deadline is a stall.
        assert!(!overslept(tick + T / 2, tick + T / 2 + POLL));
        assert!(overslept(tick + T / 2, tick + T / 2 + POLL + 1));
        // Exactly at the deadline: taken.
        *arrivals.iter_mut().find(|a| **a == 120 * T + T / 2 + 1_000).unwrap() = 120 * T + T / 2;
        let ticks = simulate(&arrivals, 240, true);
        assert_eq!(held(&ticks, 1), Vec::<usize>::new());
    }
}
