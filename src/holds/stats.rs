//! Counts of ticks and holds, and how they read in the log.

use super::{Cause, Hold};

const HNS_PER_MS: i64 = 10_000;
/// Frame-age buckets are this wide: 0.5 ms.
const AGE_STEP: i64 = 5_000;
/// Frame-age buckets: [0] is a frame stamped after the tick read the pool
/// (only possible if the clocks disagree), then 0.5 ms each from 0 to 24 ms,
/// then one for anything older.
pub(super) const AGE_BUCKETS: usize = 50;
/// Lateness buckets: composed before the tick, 0-1 ms after, 1-2, 2-4, and
/// over 4 ms after.
pub(super) const LATENESS_BUCKETS: usize = 5;
/// A hold whose screen gap is under this many frame intervals counts as
/// "about one".
const GAP_ONE_LIMIT: f64 = 1.5;

/// Counts over some span of ticks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Stats {
    pub(super) ticks: TickCounts,
    pub(super) holds: HoldCounts,
    /// Ticks never counted: the video thread's backlog was full while a
    /// report held the tracker (see `Feed`).
    pub(super) dropped: u32,
}

/// What every tick adds to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct TickCounts {
    pub(super) count: u32,
    /// Ticks while the picture was busy: most of the last second's ticks had
    /// a new frame.
    pub(super) busy: u32,
    /// Frames taken from the pool and not encoded (a newer one was there).
    pub(super) thrown: u32,
    /// Ticks that found no frame and waited for one (`crate::frame_wait`).
    pub(super) waited: u32,
    /// Of those, the ticks that got one.
    pub(super) waited_got: u32,
    /// Frame age at busy ticks that took a frame: tick read time minus the
    /// encoded frame's compositor time.
    pub(super) age: [u32; AGE_BUCKETS],
}

/// What every hold adds to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct HoldCounts {
    pub(super) count: u32,
    /// Ticks held, over all holds (a hold is one or two).
    pub(super) held_ticks: u32,
    /// Holds while the video loop itself was late (`Cause::LoopLate`). They
    /// count in `count` and `held_ticks` only, not in the buckets below.
    pub(super) loop_late: u32,
    /// Holds whose cause is unclear (`Cause::Unclear`), counted like
    /// `loop_late`.
    pub(super) unclear: u32,
    pub(super) lateness: [u32; LATENESS_BUCKETS],
    pub(super) gap_one: u32,
    pub(super) gap_more: u32,
    /// Holds missing a compositor time (Windows didn't give one).
    pub(super) unstamped: u32,
    pub(super) near_thrown: u32,
}

impl Default for Stats {
    fn default() -> Self {
        Self::EMPTY
    }
}

/// What a tick adds to the counts, worked out once and added to the running
/// totals and the second's slot.
pub(super) struct TickFacts {
    pub(super) busy: bool,
    pub(super) thrown: u32,
    pub(super) waited: bool,
    pub(super) waited_got: bool,
    pub(super) age_bucket: Option<usize>,
}

impl TickCounts {
    pub(super) const EMPTY: TickCounts = TickCounts { count: 0, busy: 0, thrown: 0, waited: 0, waited_got: 0, age: [0; AGE_BUCKETS] };

    pub(super) fn add(&mut self, facts: &TickFacts) {
        self.count = self.count.wrapping_add(1);
        self.busy = self.busy.wrapping_add(u32::from(facts.busy));
        self.thrown = self.thrown.wrapping_add(facts.thrown);
        self.waited = self.waited.wrapping_add(u32::from(facts.waited));
        self.waited_got = self.waited_got.wrapping_add(u32::from(facts.waited_got));
        if let Some(bucket) = facts.age_bucket {
            self.age[bucket] = self.age[bucket].wrapping_add(1);
        }
    }

    fn combine(&mut self, other: &TickCounts, op: fn(u32, u32) -> u32) {
        self.count = op(self.count, other.count);
        self.busy = op(self.busy, other.busy);
        self.thrown = op(self.thrown, other.thrown);
        self.waited = op(self.waited, other.waited);
        self.waited_got = op(self.waited_got, other.waited_got);
        for (a, b) in self.age.iter_mut().zip(other.age) {
            *a = op(*a, b);
        }
    }

    /// The age bucket at percentile `p` (0-100), if any age was counted.
    fn age_percentile(&self, p: u32) -> Option<usize> {
        let total: u64 = self.age.iter().map(|&n| u64::from(n)).sum();
        if total == 0 {
            return None;
        }
        // The smallest bucket with at least p% of ages at or below it.
        let want = (total * u64::from(p)).div_ceil(100).max(1);
        let mut seen = 0u64;
        self.age.iter().position(|&n| {
            seen += u64::from(n);
            seen >= want
        })
    }
}

impl HoldCounts {
    pub(super) const EMPTY: HoldCounts = HoldCounts {
        count: 0,
        held_ticks: 0,
        loop_late: 0,
        unclear: 0,
        lateness: [0; LATENESS_BUCKETS],
        gap_one: 0,
        gap_more: 0,
        unstamped: 0,
        near_thrown: 0,
    };

    /// Counts `hold`; `frame` is the recording frame interval.
    pub(super) fn add(&mut self, hold: &Hold, frame: i64) {
        self.count = self.count.wrapping_add(1);
        self.held_ticks = self.held_ticks.wrapping_add(u32::from(hold.ticks));
        match hold.cause {
            Cause::LoopLate => self.loop_late = self.loop_late.wrapping_add(1),
            Cause::Unclear => self.unclear = self.unclear.wrapping_add(1),
            Cause::Capture => {
                self.near_thrown = self.near_thrown.wrapping_add(u32::from(hold.near_thrown));
                if hold.lateness.is_none() || hold.gap.is_none() {
                    self.unstamped = self.unstamped.wrapping_add(1);
                }
                if let Some(late) = hold.lateness {
                    let b = lateness_bucket(i64::from(late));
                    self.lateness[b] = self.lateness[b].wrapping_add(1);
                }
                if let Some(gap) = hold.gap {
                    if (gap as f64) < GAP_ONE_LIMIT * frame as f64 {
                        self.gap_one = self.gap_one.wrapping_add(1);
                    } else {
                        self.gap_more = self.gap_more.wrapping_add(1);
                    }
                }
            }
        }
    }

    fn combine(&mut self, other: &HoldCounts, op: fn(u32, u32) -> u32) {
        self.count = op(self.count, other.count);
        self.held_ticks = op(self.held_ticks, other.held_ticks);
        self.loop_late = op(self.loop_late, other.loop_late);
        self.unclear = op(self.unclear, other.unclear);
        for (a, b) in self.lateness.iter_mut().zip(other.lateness) {
            *a = op(*a, b);
        }
        self.gap_one = op(self.gap_one, other.gap_one);
        self.gap_more = op(self.gap_more, other.gap_more);
        self.unstamped = op(self.unstamped, other.unstamped);
        self.near_thrown = op(self.near_thrown, other.near_thrown);
    }
}

impl Stats {
    pub const EMPTY: Stats = Stats { ticks: TickCounts::EMPTY, holds: HoldCounts::EMPTY, dropped: 0 };

    pub(super) fn add(&mut self, other: &Stats) {
        self.combine(other, u32::wrapping_add);
    }

    /// What happened between `earlier` and these running totals.
    pub fn since(&self, earlier: &Stats) -> Stats {
        let mut out = *self;
        out.combine(earlier, u32::wrapping_sub);
        out
    }

    fn combine(&mut self, other: &Stats, op: fn(u32, u32) -> u32) {
        self.ticks.combine(&other.ticks, op);
        self.holds.combine(&other.holds, op);
        self.dropped = op(self.dropped, other.dropped);
    }

    /// The counts in plain words, for the log.
    pub(super) fn describe(&self) -> String {
        let (t, h) = (&self.ticks, &self.holds);
        let l = &h.lateness;
        let mut s = format!(
            "{} ticks with busy picture, {} holds ({} held frames); {} holds while the video loop itself was late \
             (a tick ran a frame late, or read late and took the next tick's frame) and {} with an unclear cause \
             (a tick read late and took the next tick's frame, but its own was never captured), \
             both not counted below; of the other holds, the frame each missed was composed \
             {} before the held tick last read the pool (delivered late), {} 0-1 ms after that read, {} 1-2 ms after, \
             {} 2-4 ms after, {} over 4 ms after; time between the frames either side of the hold: \
             {} under 1.5 frame intervals (frames kept coming, one just missed its tick), \
             {} 1.5 or more (no frame captured in between: the screen did not update, or capture did not deliver one); \
             {} holds next to a thrown-away frame (routine when the monitor is faster than the recording); \
             {} frames thrown away (a newer one was in the pool); \
             {} ticks found no frame and waited for one (until about half a frame interval after the tick), {} of them got it",
            t.busy,
            h.count,
            h.held_ticks,
            h.loop_late,
            h.unclear,
            l[0],
            l[1],
            l[2],
            l[3],
            l[4],
            h.gap_one,
            h.gap_more,
            h.near_thrown,
            t.thrown,
            t.waited,
            t.waited_got,
        );
        if self.dropped > 0 {
            s += &format!(
                "; INCOMPLETE: {} ticks were not counted (the video thread's backlog was full while a report held the tracker)",
                self.dropped
            );
        }
        if h.unstamped > 0 {
            s += &format!("; {} holds without a compositor time", h.unstamped);
        }
        match (t.age_percentile(10), t.age_percentile(50), t.age_percentile(90)) {
            (Some(p10), Some(p50), Some(p90)) => {
                s += &format!(
                    "; age of the frame a busy tick took: 10% {}, half {}, 90% {}",
                    age_bound(p10),
                    age_bound(p50),
                    age_bound(p90)
                );
            }
            _ => s += "; no frame ages",
        }
        if t.age[0] > 0 {
            s += &format!("; {} frames stamped after the tick that took them (clocks disagree?)", t.age[0]);
        }
        s
    }
}

/// "under 2.0 ms" for an age bucket: its upper edge.
fn age_bound(bucket: usize) -> String {
    match bucket {
        0 => "under 0 ms".into(),
        b if b == AGE_BUCKETS - 1 => format!("over {:.1} ms", ((AGE_BUCKETS - 2) as i64 * AGE_STEP) as f64 / 1e4),
        b => format!("under {:.1} ms", (b as i64 * AGE_STEP) as f64 / 1e4),
    }
}

pub(super) fn age_bucket(age: i64) -> usize {
    if age < 0 { 0 } else { (1 + (age / AGE_STEP) as usize).min(AGE_BUCKETS - 1) }
}

fn lateness_bucket(late: i64) -> usize {
    match late {
        l if l < 0 => 0,
        l if l < HNS_PER_MS => 1,
        l if l < 2 * HNS_PER_MS => 2,
        l if l < 4 * HNS_PER_MS => 3,
        _ => 4,
    }
}

#[cfg(test)]
mod tests {
    use crate::holds::testing::*;
    use crate::holds::{minute_line, Drain, HoldTracker};

    #[test]
    fn missing_timestamps_still_count_holds() {
        let mut t = HoldTracker::new(FPS);
        for i in 0..1000i64 {
            let frames = u32::from(i != 500);
            t.tick(i * FRAME, i * FRAME + WAKE, Drain { frames, oldest: None, newest: None, waited: false, one_buffer: false });
        }
        let s = t.totals();
        assert_eq!((s.holds.count, s.holds.unstamped, s.holds.gap_one + s.holds.gap_more), (1, 1, 0));
        assert!(s.describe().contains("1 holds without a compositor time"));
        assert!(s.describe().contains("no frame ages"));
    }

    #[test]
    fn minute_totals_subtract() {
        let mut t = HoldTracker::new(FPS);
        let frames: Vec<F> = (0..2400).filter(|k| *k != 1500).map(|k| on_time(k * FRAME - 1_000)).collect();
        run(&mut t, 1200, &frames);
        let first = t.totals();
        run_from(&mut t, 1200, 1200, &frames);
        let minute = t.totals().since(&first);
        assert_eq!((minute.ticks.count, minute.ticks.busy, minute.holds.count), (1200, 1200, 1));
        let line = minute_line(&minute, 10.04).unwrap();
        assert!(
            line.starts_with("held frames: last 10 s 1200 ticks with busy picture, 1 holds (1 held frames); 0 holds while the video loop itself was late"),
            "{line}"
        );
    }
}
