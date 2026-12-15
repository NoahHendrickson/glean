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
//! has one buffer free, `crate::thrift`, a tick can't see how many came. That
//! is only while there are about two, so it counts as two: if the game has
//! just slowed down, ticks may wait a little longer than they need to, never
//! too little.) A still desktop, a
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
        self.window.push(if one_free && frames > 0 { 2 } else { frames });
        if frames > 0 {
            self.vain = 0;
        } else if waited {
            self.vain = self.vain.saturating_add(1);
        }
    }
}

#[cfg(test)]
mod tests {
    //! The simulation: frames reach the pool at given times, as far as it
    //! has a buffer free for them; each tick reads the pool `WAKE` after its
    //! scheduled time, and when it finds nothing and `FrameWait` starts a
    //! `Wait`, reads it again when the `Wait` says, as the video loop does. It
    //! assumes a frame can be read the moment it arrives, the timer wakes
    //! exactly when asked, and reading the pool takes no time.

    use super::*;
    use crate::read_phase::ReadPhase;
    use crate::thrift::{Buffers, Thrift};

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

    /// The capture pool, as `platform::capture` uses it.
    struct Pool<'a> {
        arrivals: &'a [i64],
        next: usize,
        buffers: Buffers,
        spare: bool,
    }

    impl Pool<'_> {
        /// How many frames a read at `read` finds, and which it takes.
        fn read(&mut self, read: i64) -> (u32, Option<i64>) {
            let came = self.arrivals[self.next..].iter().take_while(|&&a| a <= read).count();
            let found = &self.arrivals[self.next..][..came.min(2 - usize::from(self.spare))];
            self.next += came;
            let taken = if self.buffers == Buffers::Both { found.last() } else { found.first() };
            self.spare |= self.buffers != Buffers::Both && found.len() > 1;
            (found.len() as u32, taken.copied())
        }

        fn leave_free(&mut self, buffers: Buffers) {
            self.buffers = buffers;
            self.spare &= buffers == Buffers::One;
        }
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
        let mut pool = Pool { arrivals, next: 0, buffers: Buffers::Both, spare: false };
        let mut thrifty_ticks = 0;
        let mut out = Vec::new();
        for i in 0..ticks {
            let tick = i * T;
            let due = tick + phase.offset();
            let mut read = due + WAKE;
            let one_free = pool.spare;
            let (mut frames, mut composed) = pool.read(read);
            let mut waited = false;
            if frames == 0 && wait && let Some(w) = fw.start(due, read) {
                waited = true;
                while frames == 0 && let Some(look) = w.next_look(read) {
                    // The timer wakes exactly when asked.
                    assert!(w.in_time(look));
                    read = look;
                    (frames, composed) = pool.read(read);
                    assert!(read < tick + T, "a wait ran into the next tick");
                }
            }
            fw.record(frames, waited, one_free);
            thrifty_ticks += usize::from(one_free);
            if thrifty {
                let buffers = thrift.record(if waited { 0 } else { frames });
                pool.leave_free(buffers);
                phase.record(composed, buffers != Buffers::Both);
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

    /// The same numbers every time, the first below `below`.
    fn random(seed: &mut u64, below: i64) -> i64 {
        *seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
        ((*seed >> 33) as i64) % below
    }

    /// One stretch of a game: `fps` for `frames` frames, the frame time
    /// swinging by `swing` either way over `period` seconds, with a stutter of
    /// one to five missing frames every `stutter` frames or so.
    #[derive(Clone, Copy, Debug)]
    struct Stretch {
        fps: f64,
        frames: i64,
        swing: f64,
        period: f64,
        stutter: i64,
    }

    /// `fps` for `frames` frames, as steady as can be.
    fn steady(fps: f64, frames: i64) -> Stretch {
        Stretch { fps, frames, swing: 0.0, period: 1.0, stutter: i64::MAX }
    }

    /// When the frames of a game come, the first at `start`: each when it is
    /// made (a variable refresh rate), or at the next refresh of a monitor at
    /// `refresh_hz`. Up to `jitter` off either way.
    fn play(game: &[Stretch], start: i64, refresh_hz: Option<f64>, jitter: i64, seed: &mut u64) -> Vec<i64> {
        let mut arrivals = Vec::new();
        let mut at = start as f64;
        for s in game {
            let from = at;
            for _ in 0..s.frames {
                let shown = match refresh_hz {
                    None => at,
                    Some(hz) => {
                        let refresh = HNS_PER_SECOND as f64 / hz;
                        start as f64 + ((at - start as f64) / refresh - 1e-6).ceil() * refresh
                    }
                };
                arrivals.push(shown as i64 + random(seed, 2 * jitter + 1) - jitter);
                let turn = (at - from) / HNS_PER_SECOND as f64 / s.period;
                let gap = if random(seed, s.stutter) == 0 { 2 + random(seed, 5) } else { 1 };
                at += gap as f64 * HNS_PER_SECOND as f64 / s.fps * (1.0 + s.swing * (turn * std::f64::consts::TAU).sin());
            }
        }
        arrivals.sort_unstable();
        arrivals.dedup_by(|b, a| *b - *a < MS / 2);
        arrivals
    }

    /// Games whose frame rate changes every half to four seconds, between
    /// 60 and 240, some stretches at rates where it is close: the recording's,
    /// twice that, and a little off either. Steady, swinging or stuttering,
    /// on a variable refresh rate or a monitor at 240 or 239.76 Hz. Calls
    /// `check` with the arrivals, the ticks they last, and a description.
    fn changing_games(count: u64, mut check: impl FnMut(&[i64], i64, &str)) {
        const CLOSE: [f64; 12] = [240.0, 240.0, 239.8, 225.0, 205.0, 150.0, 122.0, 120.5, 120.0, 119.9, 119.0, 110.0];
        for n in 0..count {
            let seed = &mut (n * 2 + 1);
            for _ in 0..4 {
                random(seed, 2);
            }
            let game: Vec<Stretch> = (0..8)
                .map(|i| {
                    let fps = match random(seed, 3) {
                        // Often fast, or little would be saved, or tested.
                        0 if i % 2 == 0 => 240.0,
                        0 => 60.0 + random(seed, 1801) as f64 / 10.0,
                        _ => CLOSE[random(seed, CLOSE.len() as i64) as usize],
                    };
                    Stretch {
                        fps,
                        frames: (fps * (500 + random(seed, 3500)) as f64 / 1000.0) as i64,
                        swing: [0.0, 0.001, 0.005, 0.02][random(seed, 4) as usize],
                        period: 0.5 + random(seed, 60) as f64 / 10.0,
                        stutter: [i64::MAX, i64::MAX, 1000, 100][random(seed, 4) as usize],
                    }
                })
                .collect();
            let refresh_hz = [None, None, Some(240.0), Some(239.76)][random(seed, 4) as usize];
            let jitter = [0, 500, 2500][random(seed, 3) as usize];
            let start = random(seed, T);
            let arrivals = play(&game, start, refresh_hz, jitter, seed);
            let ticks = arrivals.last().unwrap() / T;
            check(&arrivals, ticks, &format!("game {n}: {refresh_hz:?} Hz, {jitter} off, {game:?}"));
        }
    }

    #[test]
    fn one_free_buffer_adds_no_repeats() {
        let (mut saved, mut all) = (0, 0);
        let (mut repeats, mut repeats_before) = (0, 0);
        let (mut waited, mut waited_before) = (0, 0);
        changing_games(3000, |arrivals, ticks, game| {
            let two = simulate(arrivals, ticks, true);
            let (one, thrifty) = simulate_with(arrivals, ticks, true, true, None);
            let (now, before) = (held(&one, 1).len(), held(&two, 1).len());
            // A tick that waits where it didn't can put a repeat off to the
            // next stretch, and one there with it.
            assert!(now <= before + 2, "{now} repeats, {before} before: {game}");
            repeats += now;
            repeats_before += before;
            waited += waits(&one).0;
            waited_before += waits(&two).0;
            saved += thrifty;
            all += two.len();
        });
        assert!(repeats <= repeats_before, "{repeats} repeats, {repeats_before} before");
        assert!(saved * 10 > all, "it was hardly ever down to one buffer: {saved} of {all} ticks");
        // Counting two for a while after a game slowed costs a few waits.
        assert!(waited * 100 <= waited_before * 105, "{waited} waits, {waited_before} before");
    }

    #[test]
    fn a_game_that_slows_down_step_by_step_is_seen_to() {
        // From 240 fps down past the recording's rate, with no tick left
        // empty on the way, and up and down around it.
        for game in [
            [steady(240.0, 720), steady(120.0, 480), steady(110.0, 440), steady(110.0, 440)],
            [steady(150.0, 360), steady(240.0, 180), steady(110.0, 99), steady(125.0, 180)],
            [steady(240.0, 720), steady(119.0, 119), steady(120.0, 480), steady(240.0, 480)],
            [steady(240.0, 720), steady(150.0, 600), steady(110.0, 440), steady(240.0, 480)],
        ] {
            for start in (0..20).map(|k| k * T / 20) {
                let arrivals = play(&game, start, None, 0, &mut 1);
                let ticks = arrivals.last().unwrap() / T;
                let two = simulate(&arrivals, ticks, true);
                let (one, _) = simulate_with(&arrivals, ticks, true, true, None);
                assert!(held(&one, 1).len() <= held(&two, 1).len(), "from {start}: {game:?}");
                assert!(waits(&one).0 <= waits(&two).0 + FPS as usize / 4, "from {start}: {game:?}");
            }
        }
    }

    #[test]
    fn moving_the_read_adds_no_repeats() {
        // In one game where a frame falls against a read is chance, and reads
        // that have moved have their own. Over many it evens out.
        let (mut repeats, mut before) = (0, 0);
        changing_games(3000, |arrivals, ticks, _| {
            before += held(&simulate(arrivals, ticks, true), 1).len();
            repeats += held(&simulate_with(arrivals, ticks, true, true, Some(240)).0, 1).len();
        });
        assert!(repeats <= before + before / 500, "{repeats} repeats, {before} before");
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
