//! What the tracker keeps per second and per hold, and the reports read
//! from it for a span of time.

use super::stats::HoldCounts;
use super::{Cause, Hold, HoldTracker, Stats, HOLD_RING, SLOTS};
use crate::media::{HNS_PER_SECOND, TickSpan};

/// Holds listed for a saved clip or recording.
const LISTED_HOLDS: usize = 60;
/// Holds per listing line.
const HOLDS_PER_LINE: usize = 20;

/// The once-a-minute log line for the last `seconds`, or None when they had
/// no busy picture.
pub fn minute_line(stats: &Stats, seconds: f64) -> Option<String> {
    (stats.ticks.busy > 0).then(|| format!("held frames: last {seconds:.0} s {}", stats.describe()))
}

#[derive(Clone, Copy)]
pub(super) struct Slot {
    /// Which second since `origin` this slot counts; `i64::MIN` if none.
    second: i64,
    stats: Stats,
}

impl Slot {
    pub(super) const EMPTY: Slot = Slot { second: i64::MIN, stats: Stats::EMPTY };
}

impl HoldTracker {
    fn second_of(&mut self, tick: i64) -> i64 {
        let origin = *self.origin.get_or_insert(tick);
        (tick - origin).div_euclid(HNS_PER_SECOND)
    }

    pub(super) fn slot(&mut self, tick: i64) -> &mut Stats {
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
    pub(super) fn add_dropped(&mut self, n: u32, tick: i64) {
        self.totals.dropped = self.totals.dropped.wrapping_add(n);
        let slot = self.slot(tick);
        slot.dropped = slot.dropped.wrapping_add(n);
    }

    /// Holds with a held tick in `[from, to)`, oldest first, at most `max`
    /// of them, and how many there were in all.
    pub(super) fn holds_between(&self, from: i64, to: i64, max: usize) -> (Vec<Hold>, usize) {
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
    fn stats_between(&self, from: i64, to: i64) -> SpanStats {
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
            let mut holds = HoldCounts::EMPTY;
            for h in self.kept() {
                // Only the held frames inside the span count.
                let ticks = self.held_in(h, from, to);
                if ticks > 0 {
                    holds.add(&Hold { ticks, ..*h }, self.frame);
                }
            }
            stats.holds = holds;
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
    pub fn span_report(&self, what: &str, TickSpan { start, end }: TickSpan) -> Vec<String> {
        let span = self.stats_between(start, end);
        let seconds = (end - start) as f64 / HNS_PER_SECOND as f64;
        let mut first = format!("held frames in {what} ({seconds:.1} s): ");
        if span.stats.ticks.busy == 0 && span.stats.holds.count == 0 {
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
        s += match h.cause {
            Cause::Capture => "",
            Cause::LoopLate => " L",
            Cause::Unclear => " L?",
        };
        s
    }
}

/// Counts for a span of time.
#[derive(Clone, Copy, Debug)]
struct SpanStats {
    stats: Stats,
    /// The hold counts came from the kept holds (exact), not the one-second
    /// totals.
    holds_exact: bool,
    /// The one-second totals still reached back to the span's start.
    complete: bool,
    /// The start of the earliest second counted.
    earliest: Option<i64>,
    /// Whole seconds counted for the tick counts.
    seconds: u32,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::holds::Drain;
    use crate::holds::testing::*;

    #[test]
    fn the_ring_keeps_the_newest_holds() {
        let mut t = HoldTracker::new(FPS);
        // A hold every 10 ticks (90% new frames: busy), well past the ring.
        let ticks = 10 * (HOLD_RING as i64 + 500) + FPS as i64;
        let frames: Vec<F> = (0..ticks).filter(|k| k % 10 != 5).map(|k| on_time(k * FRAME - 1_000)).collect();
        run(&mut t, ticks, &frames);
        let total = t.totals().holds.count as usize;
        assert!(total > HOLD_RING + 400, "{total}");
        let holds = all_holds(&t);
        assert_eq!(holds.len(), HOLD_RING);
        assert!(holds.windows(2).all(|w| w[0].tick < w[1].tick));
        assert_eq!(holds.last().unwrap().tick, (ticks - 5) * FRAME);
        // A span reaching back past the ring: counts come from the seconds.
        let all = t.stats_between(0, ticks * FRAME);
        assert!(!all.holds_exact);
        assert_eq!(all.stats.holds.count as usize, total);
        // The last 10 s are all still kept: exact.
        let end = ticks * FRAME;
        let recent = t.stats_between(end - 10 * HNS_PER_SECOND, end);
        assert!(recent.holds_exact && recent.complete);
        assert_eq!(recent.stats.holds.count, 120);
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
        assert_eq!(span.stats.holds.count as usize, expected.len());
        // Whole seconds 9 to 19: the clip starts 40 us before second 10.
        assert_eq!(span.seconds, 11);
        assert!((1200..=1200 + 2 * FPS).contains(&span.stats.ticks.busy), "{}", span.stats.ticks.busy);
        let lines = t.span_report("the saved clip", TickSpan { start, end });
        assert!(lines[0].starts_with(&format!("held frames in the saved clip (10.0 s): {} ticks with busy picture", span.stats.ticks.busy)), "{}", lines[0]);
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
        let lines = t.span_report("the recording", TickSpan { start: 0, end: ticks * FRAME });
        // A summary, three lines of 20, and the rest counted.
        assert_eq!(lines.len(), 5);
        assert!(lines[3].contains("holds 41-60 of"), "{}", lines[3]);
        assert!(lines[4].ends_with("more holds not listed"), "{}", lines[4]);
    }

    #[test]
    fn a_span_shorter_than_a_second_counts_its_ticks() {
        let mut t = HoldTracker::new(FPS);
        let frames: Vec<F> = (0..1000).map(|k| on_time(k * FRAME + if k < 500 { -1_000 } else { 3_000 })).collect();
        run(&mut t, 1000, &frames);
        let span = t.stats_between(498 * FRAME, 503 * FRAME);
        assert_eq!(span.stats.holds.count, 1);
        assert_eq!(span.seconds, 1);
        assert!(span.stats.ticks.busy >= FPS, "{}", span.stats.ticks.busy);
    }

    #[test]
    fn a_span_edge_through_a_two_tick_hold_counts_only_its_own_frame() {
        // Frames 300 and 301 missing: ticks 300 and 301 held.
        let frames: Vec<F> = steady(1000, 1_000).into_iter().enumerate().filter(|(k, _)| !matches!(k, 300 | 301)).map(|(_, f)| f).collect();
        let mut t = HoldTracker::new(FPS);
        run(&mut t, 1000, &frames);
        // A clip ending on tick 300 (exclusive end at tick 301).
        let s = t.stats_between(0, 301 * FRAME).stats;
        assert_eq!((s.holds.count, s.holds.held_ticks), (1, 1));
        // A clip starting on tick 301.
        let s = t.stats_between(301 * FRAME, 1000 * FRAME).stats;
        assert_eq!((s.holds.count, s.holds.held_ticks), (1, 1));
        assert_eq!(t.holds_between(301 * FRAME, 1000 * FRAME, 10).1, 1);
        // The whole of it.
        assert_eq!(t.stats_between(0, 1000 * FRAME).stats.holds.held_ticks, 2);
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
        assert!(t.span_report("the recording", TickSpan { start: 0, end })[0].contains("were still counted"));
    }

    #[test]
    fn a_clip_report_says_the_file_ends_with_its_audio() {
        let mut t = HoldTracker::new(FPS);
        run(&mut t, 600, &steady(600, 1_000));
        let line = &t.span_report("the saved clip", TickSpan { start: 0, end: 600 * FRAME })[0];
        assert!(line.contains("the saved file ends with its audio"), "{line}");
    }
}
