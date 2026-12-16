//! Diagnostics for held frames: ticks of the video loop that found no new
//! screen image, so the previous picture was encoded again, while the
//! picture was moving.
//!
//! Nothing here changes what is captured or encoded. The video thread feeds
//! the tracker once per tick with what it took from the capture pool; the
//! app reads a summary once a minute and when a clip or recording is saved.
//!
//! For every hold during busy picture the tracker keeps:
//! - **lateness**: when the frame the hold missed was composed, relative to
//!   when the held tick read the pool. Small and positive: it was composed
//!   just after the tick. Negative: it was composed before the tick but had
//!   not reached the pool yet (a delivery delay).
//! - **capture gap**: the compositor time between the last frame captured
//!   before the hold and the first frame after it. About one frame interval:
//!   frames kept coming and one just missed its tick. Two or more: no frame
//!   was captured in between, which may be the screen not updating (the
//!   game's or the compositor's gap) or capture not delivering one.
//! - whether a tick next to it took more than one frame from the pool, so
//!   that a frame was thrown away. On a monitor faster than the recording
//!   that is routine and says little; on one at the recording rate it is a
//!   repeat-then-skip, the tick landing on the frame arrivals.
//!
//! A tick that finds nothing may wait a little for a frame (`crate::frame_wait`).
//! One that got its frame that way is not a hold, and the read time it reports
//! is when it last read the pool; the counts say how many ticks waited and how
//! many of those got a frame, and a hold whose ticks waited in vain is marked.
//! Such a tick read late on purpose, so how late it read and what it took by
//! then is not held against the video loop when the next tick holds.
//!
//! A hold where the video loop itself ran late is counted on its own:
//! overdue ticks run back to back, the first takes every queued frame and the
//! next find nothing, which says nothing about phase or delivery. That is a
//! tick next to it reading the pool a frame or more after its scheduled
//! time, or the tick before it reading late enough to take more than one
//! frame, the newest composed nearer the next tick than its own. When that
//! tick took only that one frame (its own was never captured), the cause is
//! unclear, and the hold is counted as such.
//!
//! While a game runs fast and steady the pool may have one buffer free between
//! ticks (`crate::thrift`). A tick then takes one frame at most, the first
//! composed after the last read, so none is thrown away, its age is nearer a
//! frame interval, and the capture gap of a hold that follows reads longer by
//! as much. There a tick that reads half a frame late frees the buffer late,
//! and the hold after it is the video loop's.
//!
//! Compositor times are `Direct3D11CaptureFrame::SystemRelativeTime`, QPC in
//! 100 ns units, the same clock as the tick (`platform::clock::now_hns`).
//!
//! The tick path does no allocation and no logging: a few additions into
//! fixed arrays allocated when the tracker is made. The video thread feeds
//! the tracker through a `Feed`, which never waits for the tracker's lock.

mod feed;
mod report;
mod stats;
#[cfg(test)]
mod testing;

pub use feed::Feed;
pub use report::minute_line;
pub use stats::Stats;
use stats::{age_bucket, TickFacts};

use crate::busy::BusyWindow;
use crate::media::HNS_PER_SECOND;

/// Holds kept for listing, newest last.
const HOLD_RING: usize = 4096;
/// One-second totals kept for span queries: a little over the longest
/// replay (1800 s).
const SLOTS: usize = 2048;
/// The longest run of ticks without a new frame that counts as a hold.
/// Longer runs are the picture stopping, not a missed frame.
const MAX_HOLD_TICKS: u32 = 2;

/// What one tick took from the capture pool.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Drain {
    /// Frames taken. 0: nothing new on screen since the last tick. More than
    /// one: all but one were thrown away.
    pub frames: u32,
    /// Compositor time of the oldest frame taken, if Windows gave it.
    pub oldest: Option<i64>,
    /// Compositor time of the newest frame taken.
    pub newest: Option<i64>,
    /// Compositor time of the frame encoded: the newest, but for a tick that
    /// finds two while `crate::thrift` wants the first.
    pub encoded: Option<i64>,
    /// The tick found nothing at first and waited for a frame
    /// (`crate::frame_wait`); `frames` is what it had in the end. Set by the
    /// video loop, never by `Capture::latest`.
    pub waited: bool,
    /// The pool had one buffer free since the last tick, so Windows kept
    /// only the first frame after that tick's read: `frames` is 1 at most,
    /// and none was thrown away.
    pub one_buffer: bool,
}

impl Drain {
    pub const NONE: Drain = Drain { frames: 0, oldest: None, newest: None, encoded: None, waited: false, one_buffer: false };
}

/// One hold during busy picture.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Hold {
    /// The tick (the encoded frame's pts) of the first held frame.
    tick: i64,
    /// Held ticks in a row: 1 or 2.
    ticks: u8,
    /// The first frame after the hold's compositor time minus when the last
    /// held tick read the pool, in 100 ns units.
    lateness: Option<i32>,
    /// The first frame after the hold's compositor time minus the last
    /// frame before it, in 100 ns units.
    gap: Option<i32>,
    /// A tick either side took more than one frame.
    near_thrown: bool,
    /// A held tick waited for the frame (`crate::frame_wait`) in vain.
    waited: bool,
    cause: Cause,
}

/// Whose doing a hold was.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Cause {
    /// Not the video loop's: the frame the hold missed came too late for
    /// its tick, or was never captured.
    #[default]
    Capture,
    /// The video loop itself was late: a held tick or the tick before the
    /// hold read the pool a frame or more after its scheduled time, or the
    /// tick before read late enough to take the next tick's frame as well as
    /// its own.
    LoopLate,
    /// Unclear: the tick before the hold read late and took a frame composed
    /// nearer the next tick, but its own frame was never captured, or its
    /// frames had no compositor time.
    Unclear,
}

fn clamp_i32(v: i64) -> i32 {
    v.clamp(i32::MIN.into(), i32::MAX.into()) as i32
}

/// The last tick that found a frame, before a run of ticks that didn't.
#[derive(Clone, Copy)]
struct Before {
    newest: Option<i64>,
    frames: u32,
    /// It read the pool a frame or more after its scheduled time.
    late: bool,
    /// It read the pool half a frame or more after its scheduled time.
    half_late: bool,
    /// Its newest frame was composed half a frame or more after its
    /// scheduled time, nearer the next tick: None without a compositor time.
    took_next: Option<bool>,
    /// It found nothing at first and waited for its frame
    /// (`crate::frame_wait`): it read late on purpose, so `half_late` and
    /// `took_next` say nothing about the video loop.
    waited: bool,
    /// `Drain::one_buffer`.
    one_buffer: bool,
}

/// Counts held frames and why they happened. See the module docs.
#[derive(Clone)]
pub struct HoldTracker {
    /// The recording frame interval, 100 ns units.
    frame: i64,
    /// The last second of this run's ticks, for whether the picture is busy.
    /// It starts over when the run does.
    window: BusyWindow,
    // The run of ticks without a new frame.
    last_tick: Option<i64>,
    before: Option<Before>,
    empty_run: u32,
    first_empty: i64,
    last_empty_read: i64,
    /// A tick in the current run read the pool more than a frame late.
    run_late: bool,
    /// A tick in the current run waited for a frame.
    run_waited: bool,
    // What has been counted.
    totals: Stats,
    origin: Option<i64>,
    slots: Box<[Slot]>,
    holds: Box<[Hold]>,
    /// Holds ever recorded; the next goes at `stored % HOLD_RING`.
    stored: u64,
    /// The tick of the newest hold pushed out of the ring.
    lost_until: Option<i64>,
    /// The newest second whose totals were overwritten by a later one.
    lost_second: Option<i64>,
}

impl HoldTracker {
    /// A tracker for video recorded at `fps`.
    pub fn new(fps: u32) -> Self {
        let fps = fps.max(1);
        Self {
            frame: HNS_PER_SECOND / i64::from(fps),
            window: BusyWindow::new(fps),
            last_tick: None,
            before: None,
            empty_run: 0,
            first_empty: 0,
            last_empty_read: 0,
            run_late: false,
            run_waited: false,
            totals: Stats::EMPTY,
            origin: None,
            slots: vec![Slot::EMPTY; SLOTS].into_boxed_slice(),
            holds: vec![Hold::default(); HOLD_RING].into_boxed_slice(),
            stored: 0,
            lost_until: None,
            lost_second: None,
        }
    }

    /// The recording frame interval, 100 ns units.
    #[cfg(test)]
    fn frame(&self) -> i64 {
        self.frame
    }

    /// Running totals since the tracker was made (they wrap; use
    /// `Stats::since` for an interval).
    pub fn totals(&self) -> Stats {
        self.totals
    }

    /// Starts a new run: the next tick has no neighbour before it.
    fn reset_run(&mut self) {
        self.window.reset();
        self.last_tick = None;
        self.before = None;
        self.empty_run = 0;
    }

    /// Records one tick. `tick` is the encoded frame's scheduled time,
    /// `read_at` when the pool was last read (or, for a wait that woke too
    /// late to read it again, when it woke), `drain` what it held. A tick read
    /// a frame or more after `tick` means the video loop was running late.
    fn tick(&mut self, tick: i64, read_at: i64, drain: Drain) {
        // A stall that skipped ticks, or a restart: the ticks either side
        // aren't neighbours.
        if let Some(last) = self.last_tick
            && (tick <= last || tick - last > self.frame * 7 / 4)
        {
            self.reset_run();
        }
        self.last_tick = Some(tick);
        let late = read_at - tick >= self.frame;
        let new = drain.frames > 0;
        self.window.push(drain.frames);
        let busy = self.window.busy();
        let facts = TickFacts {
            busy,
            thrown: drain.frames.saturating_sub(1),
            waited: drain.waited,
            waited_got: drain.waited && new,
            age_bucket: if new && busy { drain.encoded.map(|t| age_bucket(read_at - t)) } else { None },
        };
        self.totals.ticks.add(&facts);
        self.slot(tick).ticks.add(&facts);

        if !new {
            self.empty_run = self.empty_run.saturating_add(1);
            if self.empty_run == 1 {
                self.first_empty = tick;
                self.run_late = false;
                self.run_waited = false;
            }
            self.run_late |= late;
            self.run_waited |= drain.waited;
            self.last_empty_read = read_at;
            return;
        }
        if (1..=MAX_HOLD_TICKS).contains(&self.empty_run)
            && busy
            && let Some(before) = self.before
        {
            let after = drain.oldest;
            let hold = Hold {
                tick: self.first_empty,
                ticks: self.empty_run as u8,
                lateness: after.map(|a| clamp_i32(a - self.last_empty_read)),
                gap: before.newest.zip(after).map(|(b, a)| clamp_i32(a - b)),
                near_thrown: before.frames > 1 || drain.frames > 1,
                waited: self.run_waited,
                cause: if before.late
                    || self.run_late
                    || (!before.waited && before.frames > 1 && before.took_next == Some(true))
                    || (!before.waited && before.one_buffer && before.half_late)
                {
                    // The tick before read late and took this tick's frame
                    // too, or freed the buffer too late for it.
                    Cause::LoopLate
                } else if !before.waited
                    && (before.took_next == Some(true)
                        || (before.frames > 1 && before.took_next.is_none() && before.half_late))
                {
                    // It took only the next tick's frame (its own was never
                    // captured), or its frames have no time to tell.
                    Cause::Unclear
                } else {
                    Cause::Capture
                },
            };
            self.push_hold(hold);
        }
        self.before = Some(Before {
            newest: drain.newest,
            frames: drain.frames,
            late,
            half_late: read_at - tick >= self.frame / 2,
            took_next: drain.newest.map(|n| n - tick >= self.frame / 2),
            waited: drain.waited,
            one_buffer: drain.one_buffer,
        });
        self.empty_run = 0;
    }

    fn push_hold(&mut self, hold: Hold) {
        let frame = self.frame;
        self.totals.holds.add(&hold, frame);
        self.slot(hold.tick).holds.add(&hold, frame);
        let at = (self.stored % HOLD_RING as u64) as usize;
        if self.stored >= HOLD_RING as u64 {
            self.lost_until = Some(self.holds[at].tick);
        }
        self.holds[at] = hold;
        self.stored += 1;
    }

    /// Records ticks a `Feed` had to drop, from `tick` on.
    fn add_dropped(&mut self, n: u32, tick: i64) {
        self.totals.dropped = self.totals.dropped.wrapping_add(n);
        let slot = self.slot(tick);
        slot.dropped = slot.dropped.wrapping_add(n);
    }

    fn second_of(&mut self, tick: i64) -> i64 {
        let origin = *self.origin.get_or_insert(tick);
        (tick - origin).div_euclid(HNS_PER_SECOND)
    }

    /// The counts for `tick`'s second, started afresh if the slot still
    /// held an older second.
    fn slot(&mut self, tick: i64) -> &mut Stats {
        let second = self.second_of(tick);
        let slot = &mut self.slots[second.rem_euclid(SLOTS as i64) as usize];
        if slot.second != second {
            if slot.second != i64::MIN {
                self.lost_second = Some(self.lost_second.map_or(slot.second, |l| l.max(slot.second)));
            }
            *slot = Slot { second, stats: Stats::EMPTY };
        }
        &mut slot.stats
    }
}

/// One second's counts, for span queries.
#[derive(Clone, Copy)]
struct Slot {
    /// Which second since `origin` this slot counts; `i64::MIN` if none.
    second: i64,
    stats: Stats,
}

impl Slot {
    const EMPTY: Slot = Slot { second: i64::MIN, stats: Stats::EMPTY };
}

#[cfg(test)]
mod tests {
    use super::stats::LATENESS_BUCKETS;
    use super::testing::*;
    use super::*;
    use crate::media::TickSpan;

    #[test]
    fn steady_capture_has_no_holds() {
        let mut t = HoldTracker::new(FPS);
        run(&mut t, 1200, &steady(1200, 1_000));
        let s = t.totals();
        assert_eq!(s.ticks.count, 1200);
        // The first second fills the busy window.
        assert_eq!(s.ticks.busy, 1200 - FPS + 1);
        assert_eq!((s.holds.count, s.ticks.thrown), (0, 0));
        // Every busy tick took a frame 0.1 ms + the wake-up old: 0-0.5 ms.
        assert_eq!(s.ticks.age[1], s.ticks.busy);
        assert!(minute_line(&s, 10.0).unwrap().contains("10% under 0.5 ms, half under 0.5 ms, 90% under 0.5 ms"));
    }

    #[test]
    fn a_frame_composed_just_after_its_tick() {
        // The game's frames drift from just before the ticks to just after
        // them at frame 500: tick 500 finds nothing, tick 501 takes frame
        // 500, and nothing is thrown away.
        let mut t = HoldTracker::new(FPS);
        let frames: Vec<F> =
            (0..1000).map(|k| on_time(k * FRAME + if k < 500 { -1_000 } else { 3_000 })).collect();
        run(&mut t, 1000, &frames);
        let holds = all_holds(&t);
        assert_eq!(holds.len(), 1);
        let h = holds[0];
        assert_eq!((h.tick, h.ticks, h.near_thrown), (500 * FRAME, 1, false));
        // Composed 0.3 ms after the tick, read 5 us after it.
        assert_eq!(h.lateness, Some(3_000 - WAKE as i32));
        // Frame 499 to frame 500: one interval and 0.4 ms.
        assert_eq!(h.gap, Some((FRAME + 4_000) as i32));
        let s = t.totals();
        assert_eq!((s.holds.count, s.holds.held_ticks, s.holds.gap_one, s.holds.gap_more, s.holds.near_thrown, s.ticks.thrown), (1, 1, 1, 0, 0, 0));
        assert_eq!(s.holds.lateness, [0, 1, 0, 0, 0]);
    }

    #[test]
    fn a_real_gap_on_screen() {
        // The game skipped frame 500: nothing on screen changed for two
        // intervals.
        let mut t = HoldTracker::new(FPS);
        let frames: Vec<F> = steady(1000, 20_000).into_iter().enumerate().filter(|(k, _)| *k != 500).map(|(_, f)| f).collect();
        run(&mut t, 1000, &frames);
        let holds = all_holds(&t);
        assert_eq!(holds.len(), 1);
        assert_eq!(holds[0].gap, Some(2 * FRAME as i32));
        // Frame 501 was composed 2 ms before tick 501: 6.3 ms after tick 500.
        assert_eq!(holds[0].lateness, Some((FRAME - 20_000 - WAKE) as i32));
        let s = t.totals();
        assert_eq!((s.holds.gap_one, s.holds.gap_more, s.holds.near_thrown), (0, 1, 0));
        assert_eq!(s.holds.lateness, [0, 0, 0, 0, 1]);
    }

    #[test]
    fn a_frame_delivered_late() {
        // Frame 500 was composed before its tick but reached the pool after
        // it: the lateness is negative.
        let mut t = HoldTracker::new(FPS);
        let mut frames = steady(1000, 1_000);
        frames[500].arrival = 500 * FRAME + 2_000;
        run(&mut t, 1000, &frames);
        let holds = all_holds(&t);
        assert_eq!(holds.len(), 1);
        assert_eq!(holds[0].lateness, Some(-1_000 - WAKE as i32));
        // Tick 501 took frames 500 and 501, throwing 500 away.
        assert!(holds[0].near_thrown);
        assert_eq!(holds[0].gap, Some(FRAME as i32));
        let s = t.totals();
        assert_eq!((s.holds.lateness[0], s.ticks.thrown, s.holds.near_thrown), (1, 1, 1));
    }

    #[test]
    fn a_repeat_then_skip_counts_the_thrown_frame() {
        // Every frame lands right on its tick; one comes 0.3 ms late, so the
        // next tick finds two frames and throws one away.
        let mut t = HoldTracker::new(FPS);
        let mut frames = steady(1000, 100);
        frames[700] = on_time(700 * FRAME + 300);
        run(&mut t, 1000, &frames);
        let holds = all_holds(&t);
        assert_eq!(holds.len(), 1);
        assert!(holds[0].near_thrown);
        assert_eq!(holds[0].lateness, Some(300 - WAKE as i32));
        let s = t.totals();
        assert_eq!((s.ticks.thrown, s.holds.near_thrown, s.holds.gap_one), (1, 1, 1));
        // A pile-up of ages right at the tick.
        assert!(s.ticks.age[1] >= s.ticks.busy - 1);
    }

    #[test]
    fn two_held_ticks_count_as_one_hold_and_three_do_not() {
        let mut t = HoldTracker::new(FPS);
        // Frames 300-301 missing: two held ticks. Frames 600-602: three.
        let frames: Vec<F> =
            steady(1000, 1_000).into_iter().enumerate().filter(|(k, _)| !matches!(k, 300 | 301 | 600..=602)).map(|(_, f)| f).collect();
        run(&mut t, 1000, &frames);
        let holds = all_holds(&t);
        assert_eq!(holds.len(), 1);
        assert_eq!((holds[0].tick, holds[0].ticks), (300 * FRAME, 2));
        assert_eq!(holds[0].gap, Some(3 * FRAME as i32));
        // Lateness against the last held tick (301).
        assert_eq!(holds[0].lateness, Some((FRAME - 1_000 - WAKE) as i32));
        assert_eq!(t.totals().holds.held_ticks, 2);
    }

    #[test]
    fn a_static_screen_and_a_60_fps_video_are_not_busy() {
        let mut t = HoldTracker::new(FPS);
        // The desktop: a cursor blink now and then.
        let frames: Vec<F> = (0..20).map(|k| on_time(k * 60 * FRAME - 1_000)).collect();
        run(&mut t, 1200, &frames);
        // A 60 fps video: every other tick.
        let frames: Vec<F> = (600..1200).map(|k| on_time(k * 2 * FRAME - 1_000)).collect();
        run_from(&mut t, 1200, 1200, &frames);
        let s = t.totals();
        assert_eq!(s.ticks.count, 2400);
        assert_eq!((s.ticks.busy, s.holds.count), (0, 0));
        assert!(s.ticks.age.iter().all(|&n| n == 0));
        assert_eq!(minute_line(&s, 20.0), None);
    }

    #[test]
    fn a_game_slower_than_the_recording_is_busy_but_a_stall_resets() {
        let mut t = HoldTracker::new(FPS);
        run(&mut t, 600, &steady(600, 1_000));
        // A stall skips ten ticks: no hold across it, and the busy window
        // starts over.
        let frames: Vec<F> = (610..1200).map(|k| on_time(k * FRAME - 1_000)).collect();
        run_from(&mut t, 610, 590, &frames);
        let s = t.totals();
        assert_eq!(s.holds.count, 0);
        assert_eq!(s.ticks.busy, (600 - FPS + 1) + (590 - FPS + 1));
    }

    #[test]
    fn holds_from_a_late_video_loop_get_their_own_bucket() {
        // The loop falls behind at tick 500: ticks 500 to 502 all run when
        // tick 502 is due. Tick 500 takes frames 500-502, ticks 501 and 502
        // find nothing.
        let mut t = HoldTracker::new(FPS);
        let read = |tick: i64| if (500 * FRAME..=502 * FRAME).contains(&tick) { 502 * FRAME + WAKE } else { tick + WAKE };
        run_reads(&mut t, 0, 1000, &steady(1000, 1_000), read);
        let holds = all_holds(&t);
        assert_eq!(holds.len(), 1);
        assert_eq!((holds[0].tick, holds[0].ticks), (501 * FRAME, 2));
        assert_eq!(holds[0].cause, Cause::LoopLate);
        let s = t.totals();
        assert_eq!((s.holds.count, s.holds.held_ticks, s.holds.loop_late, s.ticks.thrown), (1, 2, 1, 2));
        // Not blamed on phase, delivery or the screen.
        assert_eq!(s.holds.lateness, [0; LATENESS_BUCKETS]);
        assert_eq!((s.holds.gap_one, s.holds.gap_more, s.holds.near_thrown, s.holds.unstamped), (0, 0, 0, 0));
        assert!(s.describe().contains("1 holds while the video loop itself was late"), "{}", s.describe());
        let lines = t.span_report("the saved clip", TickSpan { start: 0, end: 1000 * FRAME });
        assert!(lines[1].contains(" #501 ") && lines[1].ends_with(" x2 T L"), "{}", lines[1]);

        // Late by one tick only: the late tick takes two frames, the next
        // (on time) finds nothing. Still the loop's doing.
        let mut t = HoldTracker::new(FPS);
        let read = |tick: i64| if tick == 500 * FRAME { 501 * FRAME + WAKE } else { tick + WAKE };
        run_reads(&mut t, 0, 1000, &steady(1000, 1_000), read);
        let holds = all_holds(&t);
        assert_eq!(holds.len(), 1);
        assert!(holds[0].cause == Cause::LoopLate && holds[0].near_thrown);
        assert_eq!((t.totals().holds.loop_late, t.totals().holds.near_thrown), (1, 0));
    }

    #[test]
    fn a_skipped_tick_starts_a_new_run() {
        // Tick 500 finds nothing, tick 501 isn't fed (capture paused for a
        // tick), tick 502 finds a frame: no hold across the gap.
        let mut t = HoldTracker::new(FPS);
        let frames: Vec<F> = steady(1000, 1_000).into_iter().enumerate().filter(|(k, _)| *k != 500).map(|(_, f)| f).collect();
        run(&mut t, 501, &frames);
        run_from(&mut t, 502, 498, &frames);
        assert_eq!(t.totals().holds.count, 0);
    }

    #[test]
    fn a_late_drain_that_took_the_next_ticks_frame_is_the_loops_doing() {
        // Frames arrive 1 ms before their ticks. Tick 500 runs 7.83 ms late,
        // under a frame, and takes frames 500 and 501; tick 501 finds nothing.
        let late = 78_300;
        let mut t = HoldTracker::new(FPS);
        let read = |tick: i64| tick + if tick == 500 * FRAME { late } else { WAKE };
        run_reads(&mut t, 0, 1000, &steady(1000, 10_000), read);
        let holds = all_holds(&t);
        assert_eq!(holds.len(), 1);
        assert_eq!(holds[0].tick, 501 * FRAME);
        assert_eq!(holds[0].cause, Cause::LoopLate);
        assert_eq!((t.totals().holds.loop_late, t.totals().holds.gap_one, t.totals().holds.lateness), (1, 0, [0; LATENESS_BUCKETS]));

        // Exactly one frame late counts as late.
        let mut t = HoldTracker::new(FPS);
        let read = |tick: i64| tick + if tick == 500 * FRAME { FRAME } else { WAKE };
        run_reads(&mut t, 0, 1000, &steady(1000, 10_000), read);
        assert_eq!((t.totals().holds.count, t.totals().holds.loop_late), (1, 1));
    }

    #[test]
    fn a_late_read_after_a_missing_frame_has_an_unclear_cause() {
        // Frame 500 was never captured, and tick 500 read 7.83 ms late and
        // took frame 501 alone: the screen gap or the late read could each
        // have caused the hold at tick 501.
        let frames: Vec<F> = steady(1000, 10_000).into_iter().enumerate().filter(|(k, _)| *k != 500).map(|(_, f)| f).collect();
        let mut t = HoldTracker::new(FPS);
        let read = |tick: i64| tick + if tick == 500 * FRAME { 78_300 } else { WAKE };
        run_reads(&mut t, 0, 1000, &frames, read);
        let holds = all_holds(&t);
        assert_eq!(holds.len(), 1);
        assert_eq!(holds[0].cause, Cause::Unclear);
        let s = t.totals();
        assert_eq!((s.holds.unclear, s.holds.loop_late, s.holds.gap_one + s.holds.gap_more), (1, 0, 0));
        assert!(s.describe().contains("0 holds while the video loop itself was late"));
        assert!(s.describe().contains("and 1 with an unclear cause"));
        let lines = t.span_report("the saved clip", TickSpan { start: 0, end: 1000 * FRAME });
        assert!(lines[1].ends_with(" L?"), "{}", lines[1]);
    }

    #[test]
    fn a_tick_that_waited_for_its_frame_is_not_a_hold() {
        // Frame 300 reached the pool 2 ms after its tick, which waited and
        // took it at 2.5 ms. Frame 600 never came: tick 600 waited in vain
        // until half a frame interval and held.
        let mut frames: Vec<F> =
            steady(1000, 10_000).into_iter().enumerate().filter(|(k, _)| *k != 600).map(|(_, f)| f).collect();
        frames[300].arrival = 300 * FRAME + 20_000;
        let waited = |tick: i64| tick == 300 * FRAME || tick == 600 * FRAME;
        let read = |tick: i64| match tick {
            t if t == 300 * FRAME => t + 25_000,
            t if t == 600 * FRAME => t + FRAME / 2,
            t => t + WAKE,
        };
        let mut t = HoldTracker::new(FPS);
        for (tick, read, drain) in samples(0, 1000, &frames, read) {
            t.tick(tick, read, Drain { waited: waited(tick), ..drain });
        }
        let holds = all_holds(&t);
        assert_eq!(holds.len(), 1);
        let h = holds[0];
        assert_eq!((h.tick, h.waited, h.cause), (600 * FRAME, true, Cause::Capture));
        // Frame 601 came 1 ms before its tick: against the last read, at
        // half an interval after tick 600.
        assert_eq!(h.lateness, Some((FRAME - FRAME / 2 - 10_000) as i32));
        let s = t.totals();
        assert_eq!((s.ticks.waited, s.ticks.waited_got, s.holds.count), (2, 1, 1));
        assert!(s.describe().contains("2 ticks found no frame and waited for one (until about half a frame interval after the tick), 1 of them got it"));
        let lines = t.span_report("the saved clip", TickSpan { start: 0, end: 1000 * FRAME });
        assert!(lines[1].ends_with(" W"), "{}", lines[1]);
    }

    #[test]
    fn a_hold_after_a_tick_that_waited_is_not_the_loops_doing() {
        // Tick 500 waits and, at its last look just past half an interval,
        // takes frame 501, composed a moment before; tick 501 finds nothing.
        // Frame 500 either reached the pool late and was taken with it, or
        // was never captured. The loop was on time both ways: read without a
        // wait, the same would be the loop's doing, or unclear.
        for (frame_500_came, unwaited) in [(true, Cause::LoopLate), (false, Cause::Unclear)] {
            let mut frames = steady(1000, 10_000);
            frames[500].arrival = 500 * FRAME + FRAME / 2;
            frames[501] = on_time(500 * FRAME + FRAME / 2 + 1_000);
            if !frame_500_came {
                frames.remove(500);
            }
            let read = |tick: i64| tick + if tick == 500 * FRAME { FRAME / 2 + 4_000 } else { WAKE };
            for (waited, cause) in [(true, Cause::Capture), (false, unwaited)] {
                let mut t = HoldTracker::new(FPS);
                for (tick, read, drain) in samples(0, 1000, &frames, read) {
                    t.tick(tick, read, Drain { waited: waited && tick == 500 * FRAME, ..drain });
                }
                let holds = all_holds(&t);
                assert_eq!(holds.len(), 1);
                assert_eq!((holds[0].tick, holds[0].cause), (501 * FRAME, cause), "{frame_500_came} {waited}");
                // The held tick itself did not wait.
                assert!(!holds[0].waited);
            }
        }
    }
}
