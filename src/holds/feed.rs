//! How the video thread feeds the tracker without waiting for it.

use std::sync::{Mutex, TryLockError};

use super::{Drain, HoldTracker};

/// Ticks a `Feed` keeps while the tracker is locked: 2 s at 120 fps.
const FEED_BACKLOG: usize = 256;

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
/// once, applies what is still queued, and ends the tracker's run.
pub struct Feed<'a> {
    tracker: &'a Mutex<HoldTracker>,
    backlog: Box<[Sample]>,
    len: usize,
    /// Ticks dropped since the backlog was last applied, from `first_dropped`.
    dropped: u32,
    first_dropped: i64,
}

impl<'a> Feed<'a> {
    /// A feed for one video pipeline.
    pub fn new(tracker: &'a Mutex<HoldTracker>) -> Self {
        Self {
            tracker,
            backlog: vec![Sample::default(); FEED_BACKLOG].into_boxed_slice(),
            len: 0,
            dropped: 0,
            first_dropped: 0,
        }
    }

    /// Records one tick (see `HoldTracker::tick`) without waiting: applied
    /// now if the tracker is free, else with a later tick.
    pub fn tick(&mut self, tick: i64, read_at: i64, drain: Drain) {
        let tracker = self.tracker;
        let mut guard = match tracker.try_lock() {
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
        self.flush(&mut guard);
        guard.tick(tick, read_at, drain);
    }

    /// Applies what is queued, oldest first, then the count of dropped ticks.
    fn flush(&mut self, tracker: &mut HoldTracker) {
        for s in &self.backlog[..self.len] {
            tracker.tick(s.tick, s.read_at, s.drain);
        }
        self.len = 0;
        if self.dropped > 0 {
            tracker.add_dropped(self.dropped, self.first_dropped);
            self.dropped = 0;
        }
    }
}

impl Drop for Feed<'_> {
    /// The pipeline ended: outside the timing loop, so waiting is fine. The
    /// next pipeline starts a new run: its first ticks are not neighbours of
    /// this one's last, however soon it starts.
    fn drop(&mut self) {
        let tracker = self.tracker;
        let mut guard = tracker.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        self.flush(&mut guard);
        guard.reset_run();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::holds::minute_line;
    use crate::holds::testing::*;
    use crate::media::TickSpan;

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
        let tracker = Mutex::new(HoldTracker::new(FPS));
        let mut feed = Feed::new(&tracker);
        for &(tick, read, d) in &ticks[..450] {
            feed.tick(tick, read, d);
        }
        {
            let held = tracker.lock().unwrap();
            for &(tick, read, d) in &ticks[450..650] {
                feed.tick(tick, read, d);
            }
            assert_eq!(held.totals().ticks.count, 450);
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
        let mut feed = Feed::new(&tracker);
        let drain = |frames| Drain { frames, oldest: Some(0), newest: Some(0), waited: false, one_buffer: false };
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
        assert_eq!((s.ticks.count, s.dropped, s.holds.count), (200 + FEED_BACKLOG as u32 + 1, 10, 0));
        assert!(minute_line(&s, 3.0).unwrap().contains("INCOMPLETE: 10 ticks were not counted"));
        let report = t.span_report("the recording", TickSpan { start: 0, end: (next + 1) * FRAME });
        assert!(report[0].contains("INCOMPLETE: 10 ticks were not counted"), "{}", report[0]);
    }

    #[test]
    fn the_backlog_is_applied_when_the_pipeline_ends() {
        let tracker = Mutex::new(HoldTracker::new(FPS));
        let mut feed = Feed::new(&tracker);
        let held = tracker.lock().unwrap();
        for i in 0..50 {
            feed.tick(i * FRAME, i * FRAME + WAKE, Drain { frames: 1, oldest: Some(0), newest: Some(0), waited: false, one_buffer: false });
        }
        drop(held);
        // Ending the pipeline drops the feed, which waits for the lock once.
        drop(feed);
        assert_eq!(tracker.lock().unwrap().totals().ticks.count, 50);
    }
}
