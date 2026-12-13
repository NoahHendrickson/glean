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
//!   that a frame was thrown away (a repeat-then-skip: a phase problem).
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
//! Compositor times are `Direct3D11CaptureFrame::SystemRelativeTime`, QPC in
//! 100 ns units, the same clock as the tick (`platform::clock::now_hns`).
//!
//! The tick path does no allocation and no logging: a few additions into
//! fixed arrays allocated when the tracker is made. The video thread feeds
//! the tracker through a `Feed`, which never waits for the tracker's lock.

use std::sync::{Mutex, TryLockError};

use crate::media::HNS_PER_SECOND;

const HNS_PER_MS: i64 = 10_000;
/// Frame-age buckets are this wide: 0.5 ms.
const AGE_STEP: i64 = 5_000;
/// Frame-age buckets: [0] is a frame stamped after the tick read the pool
/// (only possible if the clocks disagree), then 0.5 ms each from 0 to 24 ms,
/// then one for anything older.
pub const AGE_BUCKETS: usize = 50;
/// Lateness buckets: composed before the tick, 0-1 ms after, 1-2, 2-4, and
/// over 4 ms after.
pub const LATENESS_BUCKETS: usize = 5;
/// Holds kept for listing, newest last.
pub const HOLD_RING: usize = 4096;
/// One-second totals kept for span queries: a little over the longest
/// replay (1800 s).
pub const SLOTS: usize = 2048;
/// The longest run of ticks without a new frame that counts as a hold.
/// Longer runs are the picture stopping, not a missed frame.
pub const MAX_HOLD_TICKS: u32 = 2;
/// A hold whose screen gap is under this many frame intervals counts as
/// "about one".
const GAP_ONE_LIMIT: f64 = 1.5;
/// The busy window never exceeds this many ticks.
const WINDOW_MAX: usize = 512;
/// Holds listed for a saved clip or recording.
pub const LISTED_HOLDS: usize = 60;
/// Holds per listing line.
const HOLDS_PER_LINE: usize = 20;
/// Ticks a `Feed` keeps while the tracker is locked: 2 s at 120 fps.
pub const FEED_BACKLOG: usize = 256;

/// What one tick took from the capture pool.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Drain {
    /// Frames taken. 0: nothing new on screen since the last tick. More than
    /// one: all but the newest were thrown away.
    pub frames: u32,
    /// Compositor time of the oldest frame taken, if Windows gave it.
    pub oldest: Option<i64>,
    /// Compositor time of the newest frame taken (the one encoded).
    pub newest: Option<i64>,
}

impl Drain {
    pub const NONE: Drain = Drain { frames: 0, oldest: None, newest: None };
}

/// One hold during busy picture.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Hold {
    /// The tick (the encoded frame's pts) of the first held frame.
    pub tick: i64,
    /// Held ticks in a row: 1 or 2.
    pub ticks: u8,
    /// The first frame after the hold's compositor time minus when the last
    /// held tick read the pool, in 100 ns units.
    pub lateness: Option<i32>,
    /// The first frame after the hold's compositor time minus the last
    /// frame before it, in 100 ns units.
    pub gap: Option<i32>,
    /// A tick either side took more than one frame.
    pub near_thrown: bool,
    /// The video loop itself was late: a held tick or the tick before the
    /// hold read the pool a frame or more after its scheduled time, or the
    /// tick before read late enough to take the next tick's frame as well as
    /// its own.
    pub loop_late: bool,
    /// Unclear: the tick before the hold read late and took a frame composed
    /// nearer the next tick, but its own frame was never captured, or its
    /// frames had no compositor time.
    pub loop_maybe: bool,
}

/// Counts over some span of ticks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Stats {
    pub ticks: u32,
    /// Ticks while the picture was busy: most of the last second's ticks had
    /// a new frame.
    pub busy_ticks: u32,
    /// Frames taken from the pool and not encoded (a newer one was there).
    pub thrown: u32,
    pub holds: u32,
    /// Ticks held, over all holds (a hold is one or two).
    pub held_ticks: u32,
    /// Holds while the video loop itself was late. They count in `holds`
    /// and `held_ticks` only, not in the buckets below.
    pub loop_late: u32,
    /// Holds whose cause is unclear (see `Hold::loop_maybe`), counted like
    /// `loop_late`.
    pub loop_maybe: u32,
    /// Ticks never counted: the video thread's backlog was full while a
    /// report held the tracker (see `Feed`).
    pub dropped: u32,
    pub lateness: [u32; LATENESS_BUCKETS],
    pub gap_one: u32,
    pub gap_more: u32,
    /// Holds missing a compositor time (Windows didn't give one).
    pub unstamped: u32,
    pub near_thrown: u32,
    /// Frame age at busy ticks that took a frame: tick read time minus the
    /// encoded frame's compositor time.
    pub age: [u32; AGE_BUCKETS],
}

impl Default for Stats {
    fn default() -> Self {
        Self::EMPTY
    }
}

/// What a tick adds to the counts, worked out once and added to the running
/// totals and the second's slot.
struct TickFacts {
    busy: bool,
    thrown: u32,
    age_bucket: Option<usize>,
}

impl Stats {
    pub const EMPTY: Stats = Stats {
        ticks: 0,
        busy_ticks: 0,
        thrown: 0,
        holds: 0,
        held_ticks: 0,
        loop_late: 0,
        loop_maybe: 0,
        dropped: 0,
        lateness: [0; LATENESS_BUCKETS],
        gap_one: 0,
        gap_more: 0,
        unstamped: 0,
        near_thrown: 0,
        age: [0; AGE_BUCKETS],
    };

    fn add_tick(&mut self, facts: &TickFacts) {
        self.ticks = self.ticks.wrapping_add(1);
        self.busy_ticks = self.busy_ticks.wrapping_add(u32::from(facts.busy));
        self.thrown = self.thrown.wrapping_add(facts.thrown);
        if let Some(bucket) = facts.age_bucket {
            self.age[bucket] = self.age[bucket].wrapping_add(1);
        }
    }

    fn add_hold(&mut self, hold: &Hold, frame: i64) {
        self.holds = self.holds.wrapping_add(1);
        self.held_ticks = self.held_ticks.wrapping_add(u32::from(hold.ticks));
        if hold.loop_late {
            self.loop_late = self.loop_late.wrapping_add(1);
            return;
        }
        if hold.loop_maybe {
            self.loop_maybe = self.loop_maybe.wrapping_add(1);
            return;
        }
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

    fn clear_holds(&mut self) {
        self.holds = 0;
        self.held_ticks = 0;
        self.loop_late = 0;
        self.loop_maybe = 0;
        self.lateness = [0; LATENESS_BUCKETS];
        self.gap_one = 0;
        self.gap_more = 0;
        self.unstamped = 0;
        self.near_thrown = 0;
    }

    fn add(&mut self, other: &Stats) {
        self.combine(other, u32::wrapping_add);
    }

    /// What happened between `earlier` and these running totals.
    pub fn since(&self, earlier: &Stats) -> Stats {
        let mut out = *self;
        out.combine(earlier, u32::wrapping_sub);
        out
    }

    fn combine(&mut self, other: &Stats, op: fn(u32, u32) -> u32) {
        self.ticks = op(self.ticks, other.ticks);
        self.busy_ticks = op(self.busy_ticks, other.busy_ticks);
        self.thrown = op(self.thrown, other.thrown);
        self.holds = op(self.holds, other.holds);
        self.held_ticks = op(self.held_ticks, other.held_ticks);
        self.loop_late = op(self.loop_late, other.loop_late);
        self.loop_maybe = op(self.loop_maybe, other.loop_maybe);
        self.dropped = op(self.dropped, other.dropped);
        for (a, b) in self.lateness.iter_mut().zip(other.lateness) {
            *a = op(*a, b);
        }
        self.gap_one = op(self.gap_one, other.gap_one);
        self.gap_more = op(self.gap_more, other.gap_more);
        self.unstamped = op(self.unstamped, other.unstamped);
        self.near_thrown = op(self.near_thrown, other.near_thrown);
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

    /// The counts in plain words, for the log.
    pub fn describe(&self) -> String {
        let l = &self.lateness;
        let mut s = format!(
            "{} ticks with busy picture, {} holds ({} held frames); {} holds while the video loop itself was late \
             (a tick ran a frame late, or read late and took the next tick's frame) and {} with an unclear cause \
             (a tick read late and took the next tick's frame, but its own was never captured), \
             both not counted below; of the other holds, the frame each missed was composed \
             {} before the tick read the pool (delivered late), {} 0-1 ms after the tick, {} 1-2 ms after, \
             {} 2-4 ms after, {} over 4 ms after; time between the frames either side of the hold: \
             {} under 1.5 frame intervals (frames kept coming, one just missed its tick), \
             {} 1.5 or more (no frame captured in between: the screen did not update, or capture did not deliver one); \
             {} holds next to a thrown-away frame; {} frames thrown away (a newer one was in the pool)",
            self.busy_ticks,
            self.holds,
            self.held_ticks,
            self.loop_late,
            self.loop_maybe,
            l[0],
            l[1],
            l[2],
            l[3],
            l[4],
            self.gap_one,
            self.gap_more,
            self.near_thrown,
            self.thrown,
        );
        if self.dropped > 0 {
            s += &format!(
                "; INCOMPLETE: {} ticks were not counted (the video thread's backlog was full while a report held the tracker)",
                self.dropped
            );
        }
        if self.unstamped > 0 {
            s += &format!("; {} holds without a compositor time", self.unstamped);
        }
        match (self.age_percentile(10), self.age_percentile(50), self.age_percentile(90)) {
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
        if self.age[0] > 0 {
            s += &format!("; {} frames stamped after the tick that took them (clocks disagree?)", self.age[0]);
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

fn age_bucket(age: i64) -> usize {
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

fn clamp_i32(v: i64) -> i32 {
    v.clamp(i32::MIN.into(), i32::MAX.into()) as i32
}

/// The once-a-minute log line for the last `seconds`, or None when they had
/// no busy picture.
pub fn minute_line(stats: &Stats, seconds: f64) -> Option<String> {
    (stats.busy_ticks > 0).then(|| format!("held frames: last {seconds:.0} s {}", stats.describe()))
}

#[derive(Clone, Copy)]
struct Slot {
    /// Which second since `origin` this slot counts; `i64::MIN` if none.
    second: i64,
    stats: Stats,
}

impl Slot {
    const EMPTY: Slot = Slot { second: i64::MIN, stats: Stats::EMPTY };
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
}

/// Counts held frames and why they happened. See the module docs.
#[derive(Clone)]
pub struct HoldTracker {
    /// The recording frame interval, 100 ns units.
    frame: i64,
    fps: u32,
    // Busy window: whether each of the last `window` ticks had a new frame.
    window: usize,
    bits: [u64; WINDOW_MAX / 64],
    pos: usize,
    filled: usize,
    new_in_window: usize,
    // The run of ticks without a new frame.
    last_tick: Option<i64>,
    before: Option<Before>,
    empty_run: u32,
    first_empty: i64,
    last_empty_read: i64,
    /// A tick in the current run read the pool more than a frame late.
    run_late: bool,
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
    pub fn new(fps: u32) -> Self {
        let mut t = Self {
            frame: 0,
            fps: 0,
            window: 1,
            bits: [0; WINDOW_MAX / 64],
            pos: 0,
            filled: 0,
            new_in_window: 0,
            last_tick: None,
            before: None,
            empty_run: 0,
            first_empty: 0,
            last_empty_read: 0,
            run_late: false,
            totals: Stats::EMPTY,
            origin: None,
            slots: vec![Slot::EMPTY; SLOTS].into_boxed_slice(),
            holds: vec![Hold::default(); HOLD_RING].into_boxed_slice(),
            stored: 0,
            lost_until: None,
            lost_second: None,
        };
        t.configure(fps);
        t
    }

    /// Sets the recording rate. Call when the video pipeline (re)starts:
    /// the next tick starts a fresh busy window and run. Changing the rate
    /// forgets everything counted (the units differ).
    pub fn configure(&mut self, fps: u32) {
        let fps = fps.max(1);
        if fps != self.fps {
            self.fps = fps;
            self.frame = HNS_PER_SECOND / i64::from(fps);
            self.window = (fps as usize).clamp(1, WINDOW_MAX);
            self.totals = Stats::EMPTY;
            self.origin = None;
            self.slots.fill(Slot::EMPTY);
            self.stored = 0;
            self.lost_until = None;
            self.lost_second = None;
        }
        self.reset_run();
    }

    /// The recording frame interval, 100 ns units.
    pub fn frame(&self) -> i64 {
        self.frame
    }

    /// Running totals since the tracker was made (they wrap; use
    /// `Stats::since` for an interval).
    pub fn totals(&self) -> Stats {
        self.totals
    }

    fn reset_run(&mut self) {
        self.bits = [0; WINDOW_MAX / 64];
        self.pos = 0;
        self.filled = 0;
        self.new_in_window = 0;
        self.last_tick = None;
        self.before = None;
        self.empty_run = 0;
    }

    /// Records one tick. `tick` is the encoded frame's scheduled time,
    /// `read_at` when the pool was read, `drain` what it held. A tick read
    /// a frame or more after `tick` means the video loop was running late.
    pub fn tick(&mut self, tick: i64, read_at: i64, drain: Drain) {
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
        let busy = self.push_window(new);
        let facts = TickFacts {
            busy,
            thrown: drain.frames.saturating_sub(1),
            age_bucket: if new && busy { drain.newest.map(|t| age_bucket(read_at - t)) } else { None },
        };
        self.totals.add_tick(&facts);
        self.slot(tick).add_tick(&facts);

        if !new {
            self.empty_run = self.empty_run.saturating_add(1);
            if self.empty_run == 1 {
                self.first_empty = tick;
                self.run_late = false;
            }
            self.run_late |= late;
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
                // The tick before read late and took this tick's frame too.
                loop_late: before.late || self.run_late || (before.frames > 1 && before.took_next == Some(true)),
                // It took only the next tick's frame (its own was never
                // captured), or its frames have no time to tell.
                loop_maybe: before.took_next == Some(true)
                    || (before.frames > 1 && before.took_next.is_none() && before.half_late),
            };
            let hold = Hold { loop_maybe: hold.loop_maybe && !hold.loop_late, ..hold };
            self.push_hold(hold);
        }
        self.before = Some(Before {
            newest: drain.newest,
            frames: drain.frames,
            late,
            half_late: read_at - tick >= self.frame / 2,
            took_next: drain.newest.map(|n| n - tick >= self.frame / 2),
        });
        self.empty_run = 0;
    }

    /// Adds a tick to the busy window; returns whether the picture is busy:
    /// a full window with at least 85% new frames, as `pacing::RateGuard`
    /// judges it.
    fn push_window(&mut self, new: bool) -> bool {
        let (word, bit) = (self.pos / 64, 1u64 << (self.pos % 64));
        let old = self.bits[word] & bit != 0;
        if old != new {
            self.bits[word] ^= bit;
        }
        self.new_in_window = self.new_in_window + usize::from(new) - usize::from(old);
        self.filled = (self.filled + 1).min(self.window);
        self.pos = (self.pos + 1) % self.window;
        self.filled == self.window && self.new_in_window * 100 >= self.window * 85
    }

    fn second_of(&mut self, tick: i64) -> i64 {
        let origin = *self.origin.get_or_insert(tick);
        (tick - origin).div_euclid(HNS_PER_SECOND)
    }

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

    fn push_hold(&mut self, hold: Hold) {
        let frame = self.frame;
        self.totals.add_hold(&hold, frame);
        self.slot(hold.tick).add_hold(&hold, frame);
        let at = (self.stored % HOLD_RING as u64) as usize;
        if self.stored >= HOLD_RING as u64 {
            self.lost_until = Some(self.holds[at].tick);
        }
        self.holds[at] = hold;
        self.stored += 1;
    }

    /// Holds still kept, oldest first.
    fn kept(&self) -> impl Iterator<Item = &Hold> {
        let n = self.stored.min(HOLD_RING as u64) as usize;
        let start = if self.stored > HOLD_RING as u64 { (self.stored % HOLD_RING as u64) as usize } else { 0 };
        (0..n).map(move |i| &self.holds[(start + i) % HOLD_RING])
    }

    /// How many of a hold's held ticks fall in `[from, to)` (a span's edge
    /// can cut a two-tick hold).
    fn held_in(&self, h: &Hold, from: i64, to: i64) -> u8 {
        (0..i64::from(h.ticks)).filter(|i| (from..to).contains(&(h.tick + i * self.frame))).count() as u8
    }

    /// Records ticks a `Feed` had to drop, from `tick` on.
    fn add_dropped(&mut self, n: u32, tick: i64) {
        self.totals.dropped = self.totals.dropped.wrapping_add(n);
        let slot = self.slot(tick);
        slot.dropped = slot.dropped.wrapping_add(n);
    }

    /// Holds with a held tick in `[from, to)`, oldest first, at most `max`
    /// of them, and how many there were in all.
    pub fn holds_between(&self, from: i64, to: i64, max: usize) -> (Vec<Hold>, usize) {
        let mut list = Vec::new();
        let mut total = 0;
        for h in self.kept().filter(|h| self.held_in(h, from, to) > 0) {
            total += 1;
            if list.len() < max {
                list.push(*h);
            }
        }
        (list, total)
    }

    /// Counts for ticks in `[from, to)`.
    ///
    /// Tick counts (busy ticks, frames thrown away, frame ages) come from
    /// one-second totals over every whole second the span touches, so they
    /// can include up to a second of ticks beyond each end; even a span
    /// shorter than a second counts the ticks around its holds. Hold counts
    /// are exact while every hold in the span is still kept (`HOLD_RING`),
    /// and otherwise come from the one-second totals as well.
    pub fn stats_between(&self, from: i64, to: i64) -> SpanStats {
        let mut stats = Stats::EMPTY;
        let mut earliest: Option<i64> = None;
        let mut seconds = 0;
        if let Some(origin) = self.origin {
            for slot in self.slots.iter().filter(|s| s.second != i64::MIN) {
                let start = origin + slot.second * HNS_PER_SECOND;
                if start < to && start + HNS_PER_SECOND > from {
                    stats.add(&slot.stats);
                    seconds += 1;
                    earliest = Some(earliest.map_or(start, |e| e.min(start)));
                }
            }
        }
        let holds_exact = self.lost_until.is_none_or(|lost| lost < from);
        if holds_exact {
            stats.clear_holds();
            for h in self.kept() {
                // Only the held frames inside the span count.
                let ticks = self.held_in(h, from, to);
                if ticks > 0 {
                    stats.add_hold(&Hold { ticks, ..*h }, self.frame);
                }
            }
        }
        // Complete unless a second the span touches was overwritten.
        let complete = match (self.origin, self.lost_second) {
            (Some(origin), Some(lost)) => origin + (lost + 1) * HNS_PER_SECOND <= from,
            _ => true,
        };
        SpanStats { stats, holds_exact, complete, earliest, seconds }
    }

    /// The log lines for a saved clip or recording spanning `[start, end)`
    /// in tick time, `start` being its first frame: a summary, then up to
    /// `LISTED_HOLDS` holds by position and offset from `start`.
    pub fn span_report(&self, what: &str, start: i64, end: i64) -> Vec<String> {
        let span = self.stats_between(start, end);
        let seconds = (end - start) as f64 / HNS_PER_SECOND as f64;
        let mut first = format!("held frames in {what} ({seconds:.1} s): ");
        if span.stats.busy_ticks == 0 && span.stats.holds == 0 {
            first += "no busy picture";
        } else {
            first += &span.stats.describe();
        }
        if span.seconds > 0 {
            first += &format!(
                "; busy ticks, frames thrown away and ages are counted over the {} whole seconds it touches",
                span.seconds
            );
        }
        if !span.complete {
            first += &format!(
                "; only its last {} s were still counted",
                span.earliest.map_or(0, |e| (end - e) / HNS_PER_SECOND)
            );
        }
        if !span.holds_exact {
            first += "; its oldest holds were no longer kept, so hold counts are per whole second";
        }
        first += "; the saved file ends with its audio, so holds in the last part of this span \
                  (usually about 250 ms, at most 1 s) may fall after the file's end";
        let mut lines = vec![first];
        let (holds, total) = self.holds_between(start, end, LISTED_HOLDS);
        for (i, chunk) in holds.chunks(HOLDS_PER_LINE).enumerate() {
            let from = i * HOLDS_PER_LINE + 1;
            let mut line = format!(
                "held frames in {what}, holds {from}-{} of {total} (#position from the start counted in frame intervals \
                 (nominal: after a stall it is not the file's frame number), ms from the start: \
                 missed frame composed ms after the tick, frame intervals between the frames captured either side; \
                 x2 = two frames held, T = next to a thrown-away frame, L = the video loop itself was late, \
                 L? = unclear: the loop read late, but no frame was captured for that tick either):",
                from + chunk.len() - 1
            );
            for h in chunk {
                line += &format!(" {};", self.describe_hold(h, start));
            }
            line.pop();
            lines.push(line);
        }
        if total > holds.len() {
            lines.push(format!("held frames in {what}: {} more holds not listed", total - holds.len()));
        }
        lines
    }

    fn describe_hold(&self, h: &Hold, start: i64) -> String {
        let offset = h.tick - start;
        let number = (offset as f64 / self.frame as f64).round() as i64;
        let late = h.lateness.map_or("?".into(), |l| format!("{:+.2}", f64::from(l) / 1e4));
        let gap = h.gap.map_or("?".into(), |g| format!("{:.2}", f64::from(g) / self.frame as f64));
        let mut s = format!("#{number} {:.1} ms: {late}, {gap}", offset as f64 / 1e4);
        if h.ticks > 1 {
            s += " x2";
        }
        if h.near_thrown {
            s += " T";
        }
        if h.loop_late {
            s += " L";
        }
        if h.loop_maybe {
            s += " L?";
        }
        s
    }
}

/// Counts for a span of time.
#[derive(Clone, Copy, Debug)]
pub struct SpanStats {
    pub stats: Stats,
    /// The hold counts came from the kept holds (exact), not the one-second
    /// totals.
    pub holds_exact: bool,
    /// The one-second totals still reached back to the span's start.
    pub complete: bool,
    /// The start of the earliest second counted.
    pub earliest: Option<i64>,
    /// Whole seconds counted for the tick counts.
    pub seconds: u32,
}

#[derive(Clone, Copy, Default)]
struct Sample {
    tick: i64,
    read_at: i64,
    drain: Drain,
}

/// The video thread's side of a `HoldTracker`: it never waits for the
/// tracker's lock while ticking. Each tick is queued in a fixed backlog and
/// the backlog is applied whenever `try_lock` succeeds, so a report holding
/// the lock only delays the counting, never the tick. If the lock stays taken
/// for longer than `FEED_BACKLOG` ticks, later ticks are dropped and counted
/// in the tracker's `Stats::dropped`, which marks the reports incomplete; the
/// tracker sees the gap and starts a new run, so no hold is made up across
/// it. When the feed is dropped (the pipeline ends), it waits for the lock
/// once and applies what is still queued.
pub struct Feed<'a> {
    tracker: &'a Mutex<HoldTracker>,
    /// A rate to set before the next ticks are applied.
    configure: Option<u32>,
    backlog: Box<[Sample]>,
    len: usize,
    /// Ticks dropped since the backlog was last applied, from `first_dropped`.
    dropped: u32,
    first_dropped: i64,
}

impl<'a> Feed<'a> {
    /// A feed for a video pipeline recording at `fps`; the tracker is set to
    /// that rate (and starts a new run) with the first ticks applied.
    pub fn new(tracker: &'a Mutex<HoldTracker>, fps: u32) -> Self {
        Self {
            tracker,
            configure: Some(fps),
            backlog: vec![Sample::default(); FEED_BACKLOG].into_boxed_slice(),
            len: 0,
            dropped: 0,
            first_dropped: 0,
        }
    }

    /// Records one tick (see `HoldTracker::tick`) without waiting: applied
    /// now if the tracker is free, else with a later tick.
    pub fn tick(&mut self, tick: i64, read_at: i64, drain: Drain) {
        let mut guard = match self.tracker.try_lock() {
            Ok(guard) => guard,
            // The tracker only counts: a panic elsewhere left it usable.
            Err(TryLockError::Poisoned(poisoned)) => poisoned.into_inner(),
            Err(TryLockError::WouldBlock) => {
                if self.len < self.backlog.len() {
                    self.backlog[self.len] = Sample { tick, read_at, drain };
                    self.len += 1;
                } else {
                    if self.dropped == 0 {
                        self.first_dropped = tick;
                    }
                    self.dropped += 1;
                }
                return;
            }
        };
        Self::apply(&mut guard, &mut self.configure, &self.backlog[..self.len], &mut self.dropped, self.first_dropped);
        self.len = 0;
        guard.tick(tick, read_at, drain);
    }

    /// Applies what is queued, oldest first, then the count of dropped ticks.
    fn apply(
        guard: &mut HoldTracker,
        configure: &mut Option<u32>,
        backlog: &[Sample],
        dropped: &mut u32,
        first_dropped: i64,
    ) {
        if let Some(fps) = configure.take() {
            guard.configure(fps);
        }
        for s in backlog {
            guard.tick(s.tick, s.read_at, s.drain);
        }
        if *dropped > 0 {
            guard.add_dropped(*dropped, first_dropped);
            *dropped = 0;
        }
    }
}

impl Drop for Feed<'_> {
    /// The pipeline ended: outside the timing loop, so waiting is fine.
    fn drop(&mut self) {
        let mut guard = self.tracker.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        Self::apply(&mut guard, &mut self.configure, &self.backlog[..self.len], &mut self.dropped, self.first_dropped);
        self.len = 0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FPS: u32 = 120;
    const FRAME: i64 = HNS_PER_SECOND / FPS as i64;
    /// The tick reads the pool this long after its scheduled time.
    const WAKE: i64 = 50;

    /// A frame the screen produced: when the compositor stamped it, and when
    /// it reached the pool.
    #[derive(Clone, Copy)]
    struct F {
        stamp: i64,
        arrival: i64,
    }

    fn on_time(stamp: i64) -> F {
        F { stamp, arrival: stamp }
    }

    /// Ticks `0..ticks` at the recording rate, each taking everything that
    /// had reached the pool. `frames` must be in arrival order.
    fn run(tracker: &mut HoldTracker, ticks: i64, frames: &[F]) {
        run_from(tracker, 0, ticks, frames);
    }

    fn run_from(tracker: &mut HoldTracker, first: i64, ticks: i64, frames: &[F]) {
        run_reads(tracker, first, ticks, frames, |tick| tick + WAKE);
    }

    /// As `run_from`, with tick `t` reading the pool at `read(t)`.
    fn run_reads(tracker: &mut HoldTracker, first: i64, ticks: i64, frames: &[F], read: impl Fn(i64) -> i64) {
        for (tick, read, drain) in samples(first, ticks, frames, read) {
            tracker.tick(tick, read, drain);
        }
    }

    /// What ticks `first..first + ticks` find, tick `t` reading the pool at
    /// `read(t)` and taking everything that had reached it.
    fn samples(first: i64, ticks: i64, frames: &[F], read: impl Fn(i64) -> i64) -> Vec<(i64, i64, Drain)> {
        let mut next = frames.iter().position(|f| f.arrival > first * FRAME + WAKE - FRAME).unwrap_or(frames.len());
        let mut out = Vec::new();
        for i in first..first + ticks {
            let tick = i * FRAME;
            let read = read(tick);
            let mut drain = Drain::NONE;
            while next < frames.len() && frames[next].arrival <= read {
                let f = frames[next];
                drain.oldest = drain.oldest.or(Some(f.stamp));
                drain.newest = Some(f.stamp);
                drain.frames += 1;
                next += 1;
            }
            out.push((tick, read, drain));
        }
        out
    }

    /// One frame per tick, composed `lead` before it.
    fn steady(count: i64, lead: i64) -> Vec<F> {
        (0..count).map(|k| on_time(k * FRAME - lead)).collect()
    }

    fn all_holds(t: &HoldTracker) -> Vec<Hold> {
        t.holds_between(i64::MIN, i64::MAX, usize::MAX).0
    }

    #[test]
    fn steady_capture_has_no_holds() {
        let mut t = HoldTracker::new(FPS);
        run(&mut t, 1200, &steady(1200, 1_000));
        let s = t.totals();
        assert_eq!(s.ticks, 1200);
        // The first second fills the busy window.
        assert_eq!(s.busy_ticks, 1200 - FPS + 1);
        assert_eq!((s.holds, s.thrown), (0, 0));
        // Every busy tick took a frame 0.1 ms + the wake-up old: 0-0.5 ms.
        assert_eq!(s.age[1], s.busy_ticks);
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
        assert_eq!((s.holds, s.held_ticks, s.gap_one, s.gap_more, s.near_thrown, s.thrown), (1, 1, 1, 0, 0, 0));
        assert_eq!(s.lateness, [0, 1, 0, 0, 0]);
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
        assert_eq!((s.gap_one, s.gap_more, s.near_thrown), (0, 1, 0));
        assert_eq!(s.lateness, [0, 0, 0, 0, 1]);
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
        assert_eq!((s.lateness[0], s.thrown, s.near_thrown), (1, 1, 1));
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
        assert_eq!((s.thrown, s.near_thrown, s.gap_one), (1, 1, 1));
        // A pile-up of ages right at the tick.
        assert!(s.age[1] >= s.busy_ticks - 1);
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
        assert_eq!(t.totals().held_ticks, 2);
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
        assert_eq!(s.ticks, 2400);
        assert_eq!((s.busy_ticks, s.holds), (0, 0));
        assert!(s.age.iter().all(|&n| n == 0));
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
        assert_eq!(s.holds, 0);
        assert_eq!(s.busy_ticks, (600 - FPS + 1) + (590 - FPS + 1));
    }

    #[test]
    fn the_ring_keeps_the_newest_holds() {
        let mut t = HoldTracker::new(FPS);
        // A hold every 10 ticks (90% new frames: busy), well past the ring.
        let ticks = 10 * (HOLD_RING as i64 + 500) + FPS as i64;
        let frames: Vec<F> = (0..ticks).filter(|k| k % 10 != 5).map(|k| on_time(k * FRAME - 1_000)).collect();
        run(&mut t, ticks, &frames);
        let total = t.totals().holds as usize;
        assert!(total > HOLD_RING + 400, "{total}");
        let holds = all_holds(&t);
        assert_eq!(holds.len(), HOLD_RING);
        assert!(holds.windows(2).all(|w| w[0].tick < w[1].tick));
        assert_eq!(holds.last().unwrap().tick, (ticks - 5) * FRAME);
        // A span reaching back past the ring: counts come from the seconds.
        let all = t.stats_between(0, ticks * FRAME);
        assert!(!all.holds_exact);
        assert_eq!(all.stats.holds as usize, total);
        // The last 10 s are all still kept: exact.
        let end = ticks * FRAME;
        let recent = t.stats_between(end - 10 * HNS_PER_SECOND, end);
        assert!(recent.holds_exact && recent.complete);
        assert_eq!(recent.stats.holds, 120);
    }

    #[test]
    fn a_clip_span_lists_its_own_holds() {
        let mut t = HoldTracker::new(FPS);
        // 30 s of play with a hold every 2 s (just-missed frames) and a
        // real gap every 3 s.
        let ticks = 30 * FPS as i64;
        let frames: Vec<F> = (0..ticks)
            .filter(|k| k % 360 != 200)
            .map(|k| on_time(k * FRAME + if k % 240 == 100 { 2_000 } else { -1_000 }))
            .collect();
        run(&mut t, ticks, &frames);
        // The clip: seconds 10 to 20, starting on tick 1200.
        let (start, end) = (1200 * FRAME, 2400 * FRAME);
        let (holds, total) = t.holds_between(start, end, LISTED_HOLDS);
        let expected: Vec<i64> = (1200..2400).filter(|k| k % 240 == 100 || k % 360 == 200).map(|k| k * FRAME).collect();
        assert_eq!(holds.iter().map(|h| h.tick).collect::<Vec<_>>(), expected);
        assert_eq!(total, expected.len());
        let span = t.stats_between(start, end);
        assert!(span.holds_exact && span.complete);
        assert_eq!(span.stats.holds as usize, expected.len());
        // Whole seconds 9 to 19: the clip starts 40 us before second 10.
        assert_eq!(span.seconds, 11);
        assert!((1200..=1200 + 2 * FPS).contains(&span.stats.busy_ticks), "{}", span.stats.busy_ticks);
        let lines = t.span_report("the saved clip", start, end);
        assert!(lines[0].starts_with(&format!("held frames in the saved clip (10.0 s): {} ticks with busy picture", span.stats.busy_ticks)), "{}", lines[0]);
        assert!(lines[0].contains("counted over the 11 whole seconds it touches"), "{}", lines[0]);
        // Tick 1300 (k % 240 == 100) is frame 100 of the clip, 833.3 ms in:
        // composed 0.2 ms after its tick, so tick 1301 throws one away.
        assert!(lines[1].contains(" #100 833.3 ms: +0.20, 1.04 T;"), "{}", lines[1]);
        // Tick 1640 (k % 360 == 200): a real two-interval gap.
        assert!(lines[1].contains(" #440 3666.7 ms: +8.23, 2.00;"), "{}", lines[1]);
    }

    #[test]
    fn a_long_listing_is_capped() {
        let mut t = HoldTracker::new(FPS);
        let ticks = 100 * FPS as i64;
        let frames: Vec<F> = (0..ticks).filter(|k| k % 20 != 7).map(|k| on_time(k * FRAME - 1_000)).collect();
        run(&mut t, ticks, &frames);
        let lines = t.span_report("the recording", 0, ticks * FRAME);
        // A summary, three lines of 20, and the rest counted.
        assert_eq!(lines.len(), 5);
        assert!(lines[3].contains("holds 41-60 of"), "{}", lines[3]);
        assert!(lines[4].ends_with("more holds not listed"), "{}", lines[4]);
    }

    #[test]
    fn missing_timestamps_still_count_holds() {
        let mut t = HoldTracker::new(FPS);
        for i in 0..1000i64 {
            let frames = u32::from(i != 500);
            t.tick(i * FRAME, i * FRAME + WAKE, Drain { frames, oldest: None, newest: None });
        }
        let s = t.totals();
        assert_eq!((s.holds, s.unstamped, s.gap_one + s.gap_more), (1, 1, 0));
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
        assert_eq!((minute.ticks, minute.busy_ticks, minute.holds), (1200, 1200, 1));
        let line = minute_line(&minute, 10.04).unwrap();
        assert!(
            line.starts_with("held frames: last 10 s 1200 ticks with busy picture, 1 holds (1 held frames); 0 holds while the video loop itself was late"),
            "{line}"
        );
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
        assert!(holds[0].loop_late);
        let s = t.totals();
        assert_eq!((s.holds, s.held_ticks, s.loop_late, s.thrown), (1, 2, 1, 2));
        // Not blamed on phase, delivery or the screen.
        assert_eq!(s.lateness, [0; LATENESS_BUCKETS]);
        assert_eq!((s.gap_one, s.gap_more, s.near_thrown, s.unstamped), (0, 0, 0, 0));
        assert!(s.describe().contains("1 holds while the video loop itself was late"), "{}", s.describe());
        let lines = t.span_report("the saved clip", 0, 1000 * FRAME);
        assert!(lines[1].contains(" #501 ") && lines[1].ends_with(" x2 T L"), "{}", lines[1]);

        // Late by one tick only: the late tick takes two frames, the next
        // (on time) finds nothing. Still the loop's doing.
        let mut t = HoldTracker::new(FPS);
        let read = |tick: i64| if tick == 500 * FRAME { 501 * FRAME + WAKE } else { tick + WAKE };
        run_reads(&mut t, 0, 1000, &steady(1000, 1_000), read);
        let holds = all_holds(&t);
        assert_eq!(holds.len(), 1);
        assert!(holds[0].loop_late && holds[0].near_thrown);
        assert_eq!((t.totals().loop_late, t.totals().near_thrown), (1, 0));
    }

    #[test]
    fn a_skipped_tick_starts_a_new_run() {
        // Tick 500 finds nothing, tick 501 isn't fed (capture paused for a
        // tick), tick 502 finds a frame: no hold across the gap.
        let mut t = HoldTracker::new(FPS);
        let frames: Vec<F> = steady(1000, 1_000).into_iter().enumerate().filter(|(k, _)| *k != 500).map(|(_, f)| f).collect();
        run(&mut t, 501, &frames);
        run_from(&mut t, 502, 498, &frames);
        assert_eq!(t.totals().holds, 0);
    }

    #[test]
    fn a_span_shorter_than_a_second_counts_its_ticks() {
        let mut t = HoldTracker::new(FPS);
        let frames: Vec<F> = (0..1000).map(|k| on_time(k * FRAME + if k < 500 { -1_000 } else { 3_000 })).collect();
        run(&mut t, 1000, &frames);
        let span = t.stats_between(498 * FRAME, 503 * FRAME);
        assert_eq!(span.stats.holds, 1);
        assert_eq!(span.seconds, 1);
        assert!(span.stats.busy_ticks >= FPS, "{}", span.stats.busy_ticks);
    }

    #[test]
    fn the_feed_never_waits_and_catches_up() {
        let frames: Vec<F> = steady(1000, 1_000).into_iter().enumerate().filter(|(k, _)| *k != 500).map(|(_, f)| f).collect();
        let ticks = samples(0, 1000, &frames, |tick| tick + WAKE);
        // Straight through, as a reference.
        let mut direct = HoldTracker::new(FPS);
        for &(tick, read, d) in &ticks {
            direct.tick(tick, read, d);
        }
        // Through a feed, with the tracker locked from tick 450 to 649 (a
        // report copying it): those ticks wait in the backlog.
        let tracker = Mutex::new(HoldTracker::new(30));
        let mut feed = Feed::new(&tracker, FPS);
        for &(tick, read, d) in &ticks[..450] {
            feed.tick(tick, read, d);
        }
        {
            let held = tracker.lock().unwrap();
            for &(tick, read, d) in &ticks[450..650] {
                feed.tick(tick, read, d);
            }
            assert_eq!(held.totals().ticks, 450);
        }
        for &(tick, read, d) in &ticks[650..] {
            feed.tick(tick, read, d);
        }
        drop(feed);
        let t = tracker.lock().unwrap();
        assert_eq!(t.frame(), FRAME);
        assert_eq!(t.totals(), direct.totals());
        assert_eq!(t.totals().dropped, 0);
        assert_eq!(all_holds(&t), all_holds(&direct));
        assert_eq!(all_holds(&t).len(), 1);
    }

    #[test]
    fn a_full_feed_backlog_drops_ticks_and_says_so() {
        let tracker = Mutex::new(HoldTracker::new(FPS));
        let mut feed = Feed::new(&tracker, FPS);
        let drain = |frames| Drain { frames, oldest: Some(0), newest: Some(0) };
        for i in 0..200 {
            feed.tick(i * FRAME, i * FRAME + WAKE, drain(1));
        }
        {
            let _held = tracker.lock().unwrap();
            // The last queued tick finds nothing...
            for i in 200..200 + FEED_BACKLOG as i64 + 10 {
                let frames = u32::from(i != 200 + FEED_BACKLOG as i64 - 1);
                feed.tick(i * FRAME, i * FRAME + WAKE, drain(frames));
            }
        }
        // ...and the next applied tick has one, but ten ticks were lost in
        // between: no hold, and the counts say they are incomplete.
        let next = 200 + FEED_BACKLOG as i64 + 10;
        feed.tick(next * FRAME, next * FRAME + WAKE, drain(1));
        drop(feed);
        let t = tracker.lock().unwrap();
        let s = t.totals();
        assert_eq!((s.ticks, s.dropped, s.holds), (200 + FEED_BACKLOG as u32 + 1, 10, 0));
        assert!(minute_line(&s, 3.0).unwrap().contains("INCOMPLETE: 10 ticks were not counted"));
        let report = t.span_report("the recording", 0, (next + 1) * FRAME);
        assert!(report[0].contains("INCOMPLETE: 10 ticks were not counted"), "{}", report[0]);
    }

    #[test]
    fn the_backlog_is_applied_when_the_pipeline_ends() {
        let tracker = Mutex::new(HoldTracker::new(FPS));
        let mut feed = Feed::new(&tracker, FPS);
        let held = tracker.lock().unwrap();
        for i in 0..50 {
            feed.tick(i * FRAME, i * FRAME + WAKE, Drain { frames: 1, oldest: Some(0), newest: Some(0) });
        }
        drop(held);
        // Ending the pipeline drops the feed, which waits for the lock once.
        drop(feed);
        assert_eq!(tracker.lock().unwrap().totals().ticks, 50);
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
        assert!(holds[0].loop_late && !holds[0].loop_maybe);
        assert_eq!((t.totals().loop_late, t.totals().gap_one, t.totals().lateness), (1, 0, [0; LATENESS_BUCKETS]));

        // Exactly one frame late counts as late.
        let mut t = HoldTracker::new(FPS);
        let read = |tick: i64| tick + if tick == 500 * FRAME { FRAME } else { WAKE };
        run_reads(&mut t, 0, 1000, &steady(1000, 10_000), read);
        assert_eq!((t.totals().holds, t.totals().loop_late), (1, 1));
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
        assert!(holds[0].loop_maybe && !holds[0].loop_late);
        let s = t.totals();
        assert_eq!((s.loop_maybe, s.loop_late, s.gap_one + s.gap_more), (1, 0, 0));
        assert!(s.describe().contains("0 holds while the video loop itself was late"));
        assert!(s.describe().contains("and 1 with an unclear cause"));
        let lines = t.span_report("the saved clip", 0, 1000 * FRAME);
        assert!(lines[1].ends_with(" L?"), "{}", lines[1]);
    }

    #[test]
    fn a_span_edge_through_a_two_tick_hold_counts_only_its_own_frame() {
        // Frames 300 and 301 missing: ticks 300 and 301 held.
        let frames: Vec<F> = steady(1000, 1_000).into_iter().enumerate().filter(|(k, _)| !matches!(k, 300 | 301)).map(|(_, f)| f).collect();
        let mut t = HoldTracker::new(FPS);
        run(&mut t, 1000, &frames);
        // A clip ending on tick 300 (exclusive end at tick 301).
        let s = t.stats_between(0, 301 * FRAME).stats;
        assert_eq!((s.holds, s.held_ticks), (1, 1));
        // A clip starting on tick 301.
        let s = t.stats_between(301 * FRAME, 1000 * FRAME).stats;
        assert_eq!((s.holds, s.held_ticks), (1, 1));
        assert_eq!(t.holds_between(301 * FRAME, 1000 * FRAME, 10).1, 1);
        // The whole of it.
        assert_eq!(t.stats_between(0, 1000 * FRAME).stats.held_ticks, 2);
    }

    #[test]
    fn overwritten_seconds_mark_a_long_span_incomplete() {
        // 10 fps keeps this quick: the slots hold 2048 s.
        let fps = 10;
        let frame = HNS_PER_SECOND / fps;
        let mut t = HoldTracker::new(fps as u32);
        let seconds = SLOTS as i64 + 100;
        for i in 0..seconds * fps {
            t.tick(i * frame, i * frame + WAKE, Drain { frames: 1, oldest: Some(i * frame), newest: Some(i * frame) });
        }
        let end = seconds * HNS_PER_SECOND;
        assert!(!t.stats_between(0, end).complete);
        // The span starting just after the last overwritten second is whole.
        assert!(t.stats_between(100 * HNS_PER_SECOND, end).complete);
        assert!(!t.stats_between(99 * HNS_PER_SECOND, end).complete);
        assert!(t.span_report("the recording", 0, end)[0].contains("were still counted"));
    }

    #[test]
    fn a_clip_report_says_the_file_ends_with_its_audio() {
        let mut t = HoldTracker::new(FPS);
        run(&mut t, 600, &steady(600, 1_000));
        let line = &t.span_report("the saved clip", 0, 600 * FRAME)[0];
        assert!(line.contains("the saved file ends with its audio"), "{line}");
    }
}
