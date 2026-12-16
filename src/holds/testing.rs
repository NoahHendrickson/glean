//! What the tracker's tests share: a screen that produces frames, and
//! ticks that read them.

use super::{Drain, Hold, HoldTracker, HNS_PER_SECOND};

pub(super) const FPS: u32 = 120;
pub(super) const FRAME: i64 = HNS_PER_SECOND / FPS as i64;
/// The tick reads the pool this long after its scheduled time.
pub(super) const WAKE: i64 = 50;

/// A frame the screen produced: when the compositor stamped it, and when
/// it reached the pool.
#[derive(Clone, Copy)]
pub(super) struct F {
    pub(super) stamp: i64,
    pub(super) arrival: i64,
}

pub(super) fn on_time(stamp: i64) -> F {
    F { stamp, arrival: stamp }
}

/// Ticks `0..ticks` at the recording rate, each taking everything that
/// had reached the pool. `frames` must be in arrival order.
pub(super) fn run(tracker: &mut HoldTracker, ticks: i64, frames: &[F]) {
    run_from(tracker, 0, ticks, frames);
}

pub(super) fn run_from(tracker: &mut HoldTracker, first: i64, ticks: i64, frames: &[F]) {
    run_reads(tracker, first, ticks, frames, |tick| tick + WAKE);
}

/// As `run_from`, with tick `t` reading the pool at `read(t)`.
pub(super) fn run_reads(tracker: &mut HoldTracker, first: i64, ticks: i64, frames: &[F], read: impl Fn(i64) -> i64) {
    for (tick, read, drain) in samples(first, ticks, frames, read) {
        tracker.tick(tick, read, drain);
    }
}

/// What ticks `first..first + ticks` find, tick `t` reading the pool at
/// `read(t)` and taking everything that had reached it.
pub(super) fn samples(first: i64, ticks: i64, frames: &[F], read: impl Fn(i64) -> i64) -> Vec<(i64, i64, Drain)> {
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
            drain.encoded = drain.newest;
            drain.frames += 1;
            next += 1;
        }
        out.push((tick, read, drain));
    }
    out
}

/// One frame per tick, composed `lead` before it.
pub(super) fn steady(count: i64, lead: i64) -> Vec<F> {
    (0..count).map(|k| on_time(k * FRAME - lead)).collect()
}

pub(super) fn all_holds(t: &HoldTracker) -> Vec<Hold> {
    t.holds_between(i64::MIN, i64::MAX, usize::MAX).0
}
