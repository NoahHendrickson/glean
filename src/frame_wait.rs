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
//! frames). The half interval is the deadline asked of the timer, not a hard
//! bound on the time spent: a look the timer wakes for up to one `POLL` past
//! it still reads the pool, and one later than that does not (`Wait`).
//!
//! Only when it can pay off: the last second's ticks were busy (`busy`) and
//! took at least as many frames as there were ticks. (While the capture pool
//! has one buffer free, `crate::thrift`, a tick can't see how many came; the
//! count from before stands until a tick finds nothing.) A still desktop, a
//! 60 fps video recorded at 120, and a game slower than the recording (whose
//! repeats no wait can remove) do not wait once that second has passed. When
//! the picture stops, the first two ticks wait in vain, then ticks stop
//! waiting until a frame comes again.
//!
//! Pure: the video thread starts a `Wait`, looks at the pool when it says,
//! and records what each tick took.

use crate::busy::BusyWindow;
use crate::media::HNS_PER_SECOND;

/// How often a waiting tick looks at the pool: 0.5 ms.
const POLL: i64 = HNS_PER_SECOND / 2000;
/// Waits in a row that got nothing, after which ticks stop waiting until a
/// frame comes. Two: when a screen gap leaves two ticks without a frame
/// (five refreshes from just before a tick on a monitor at twice the
/// recording rate), the second still gets its frame by waiting; a third
/// empty tick in a row means the picture stopped.
const MAX_VAIN: u8 = 2;

/// Decides which ticks wait for a frame. See the module docs.
pub struct FrameWait {
    /// The recording frame interval, 100 ns units.
    frame: i64,
    /// The last second's ticks, every one of them.
    window: BusyWindow,
    /// Ticks in a row that waited and got nothing.
    vain: u8,
}

/// One tick's wait for a frame, from `FrameWait::start`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Wait {
    deadline: i64,
}

impl Wait {
    /// After reading the pool at `read_at` and finding nothing: when to look
    /// again, every `POLL` and last at the deadline, or None once the
    /// deadline was reached.
    pub fn next_look(&self, read_at: i64) -> Option<i64> {
        (read_at < self.deadline).then(|| (read_at + POLL).min(self.deadline))
    }

    /// Whether a look the timer woke for at `woke_at` may still read the
    /// pool: not more than one `POLL` past the deadline. Later, the timer
    /// overslept, and a frame in the pool by now belongs to the next tick.
    pub fn in_time(&self, woke_at: i64) -> bool {
        woke_at <= self.deadline + POLL
    }
}

impl FrameWait {
    /// For video recorded at `fps`.
    pub fn new(fps: u32) -> Self {
        let fps = fps.max(1);
        Self { frame: HNS_PER_SECOND / i64::from(fps), window: BusyWindow::new(fps), vain: 0 }
    }

    /// For the tick due to read the pool at `due` (its scheduled time, or a
    /// little later: `crate::read_phase`) that found no frame there: its
    /// wait, until half a frame interval after `due`, or None to repeat the
    /// previous picture at once. `now` is the time the tick is ready to wait;
    /// one that is too late by then gets None.
    pub fn start(&self, due: i64, now: i64) -> Option<Wait> {
        let deadline = due + self.frame / 2;
        (self.pays_off() && now < deadline).then_some(Wait { deadline })
    }

    fn pays_off(&self) -> bool {
        let w = &self.window;
        self.vain < MAX_VAIN && w.busy() && w.frames() >= w.ticks()
    }

    /// Records what a tick took from the pool in the end (after waiting,
    /// if it did): `frames`, 0 if it repeated the previous picture. `one_free`:
    /// the pool had one buffer free, so `frames` is 1 however many came.
    pub fn record(&mut self, frames: u32, waited: bool, one_free: bool) {
        if one_free && frames > 0 {
            self.window.push_same();
        } else {
            self.window.push(frames);
        }
        if frames > 0 {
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
    //! and when it finds nothing and `FrameWait` starts a `Wait`, reads it again
    //! when the `Wait` says, as the video loop does. It assumes a frame
    //! can be read the moment it arrives, the timer wakes exactly when asked,
    //! and reading the pool takes no time.

    use super::*;
    use crate::read_phase::ReadPhase;
    use crate::thrift::Thrift;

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
        simulate_with(arrivals, ticks, wait, false, None).0
    }

    /// As `simulate`. `thrifty`: the pool is down to one free buffer when
    /// `Thrift` says so; `hz`: ticks read when `ReadPhase` says for a monitor
    /// at that rate; both as the video loop has it. Also returns how many
    /// ticks read the pool with one buffer free.
    fn simulate_with(arrivals: &[i64], ticks: i64, wait: bool, thrifty: bool, hz: Option<u32>) -> (Vec<Tick>, usize) {
        let mut fw = FrameWait::new(FPS);
        let mut phase = ReadPhase::new(hz.unwrap_or(0), FPS);
        let mut thrift = Thrift::new(FPS);
        let (mut one_free, mut thrifty_ticks) = (false, 0);
        let mut next = 0;
        let mut take = |read: i64, one_free: bool| {
            let start = next;
            while next < arrivals.len() && arrivals[next] <= read {
                next += 1;
            }
            let frames = (next - start).min(if one_free { 1 } else { usize::MAX });
            (frames as u32, (start + frames).checked_sub(1).map(|taken| arrivals[taken]))
        };
        let mut out = Vec::new();
        for i in 0..ticks {
            let tick = i * T;
            let due = tick + phase.offset();
            let mut read = due + WAKE;
            let (mut frames, mut composed) = take(read, one_free);
            let mut waited = false;
            if frames == 0 && wait && let Some(w) = fw.start(due, read) {
                waited = true;
                while frames == 0 && let Some(look) = w.next_look(read) {
                    // The timer wakes exactly when asked.
                    assert!(w.in_time(look));
                    read = look;
                    (frames, composed) = take(read, one_free);
                    assert!(read < tick + T, "a wait ran into the next tick");
                }
            }
            fw.record(frames, waited, one_free);
            thrifty_ticks += usize::from(one_free);
            one_free = thrifty && thrift.record(if waited { 0 } else { frames });
            if let Some(composed) = composed.filter(|_| frames > 0) {
                phase.record(tick, composed, one_free);
            }
            out.push(Tick { frames, waited, read });
        }
        (out, thrifty_ticks)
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

    /// Twelve seconds of games at every rate from 60 to 240, steady or with
    /// stutters of one to five missing frames, each frame up to 0.25 ms off
    /// its time: shown as they come (a variable refresh rate), or on the
    /// refreshes of a 240 Hz monitor or one at 239.76. Calls `check` with the
    /// arrivals and a description.
    fn games(mut check: impl FnMut(&[i64], &str)) {
        let mut seed = 1u64;
        let mut random = |below: i64| {
            seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
            ((seed >> 33) as i64) % below
        };
        for fps in (60..=240).step_by(5) {
            for stutter_every in [i64::MAX, 5 * fps, fps, fps / 10] {
                for refresh_hz in [None, Some(240.0), Some(239.76)] {
                    let start = random(T);
                    let (mut at, mut arrivals) = (start, Vec::new());
                    while at < 12 * HNS_PER_SECOND {
                        let gap = if random(stutter_every) == 0 { 2 + random(5) } else { 1 };
                        at += gap * HNS_PER_SECOND / fps + random(MS / 2) - MS / 4;
                        arrivals.push(match refresh_hz {
                            None => at,
                            Some(hz) => {
                                let refresh = HNS_PER_SECOND as f64 / hz;
                                start + (((at - start) as f64 / refresh).ceil() * refresh) as i64
                            }
                        });
                    }
                    arrivals.dedup();
                    check(&arrivals, &format!("{fps} fps, a stutter every {stutter_every}, {refresh_hz:?} Hz"));
                }
            }
        }
    }

    #[test]
    fn one_free_buffer_changes_no_wait_and_no_repeat() {
        // Ticks find, wait for and repeat exactly what they did.
        let mut saved = 0;
        games(|arrivals, game| {
            let two = simulate(arrivals, 12 * 120 - 1, true);
            let (one, thrifty) = simulate_with(arrivals, 12 * 120 - 1, true, true, None);
            let seen = |t: &[Tick]| t.iter().map(|t| (t.frames > 0, t.waited, t.read)).collect::<Vec<_>>();
            assert_eq!(seen(&one), seen(&two), "{game}");
            saved += thrifty;
        });
        assert!(saved > 10_000, "it was hardly ever down to one buffer: {saved} ticks");
    }

    #[test]
    fn moving_the_read_adds_no_repeats() {
        let (mut before, mut after) = (0, 0);
        games(|arrivals, game| {
            let old = held(&simulate(arrivals, 12 * 120 - 1, true), 1).len();
            let new = held(&simulate_with(arrivals, 12 * 120 - 1, true, true, Some(240)).0, 1).len();
            // Where a stutter falls against a read is chance either way.
            assert!(new <= old + 5 + old / 10, "{game}: {new} repeats, {old} before");
            before += old;
            after += new;
        });
        assert!(after <= before + before / 200, "{after} repeats, {before} before");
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
            fw.record(2, false, false);
        }
        let tick = 1000 * T;
        let deadline = tick + T / 2;
        assert_eq!(fw.start(tick, tick + WAKE), Some(Wait { deadline }));
        // A tick that woke half an interval late does not wait at all.
        assert_eq!(fw.start(tick, deadline), None);
        // Looks every poll, the last one exactly at the deadline.
        let w = Wait { deadline };
        assert_eq!(w.next_look(tick + WAKE), Some(tick + WAKE + POLL));
        assert_eq!(w.next_look(deadline - 1), Some(deadline));
        assert_eq!(w.next_look(deadline), None);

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
        assert!(w.in_time(deadline + POLL));
        assert!(!w.in_time(deadline + POLL + 1));
        // Exactly at the deadline: taken.
        *arrivals.iter_mut().find(|a| **a == 120 * T + T / 2 + 1_000).unwrap() = 120 * T + T / 2;
        let ticks = simulate(&arrivals, 240, true);
        assert_eq!(held(&ticks, 1), Vec::<usize>::new());
    }
}
