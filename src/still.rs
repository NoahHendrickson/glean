//! A game can stop on a picture Windows had no room to deliver. With one
//! buffer free the pool kept the first picture between reads, and if there
//! was a second and the screen stays still, it never comes again. The same
//! goes for a tick that finds two and encodes the first (`crate::thrift`).
//!
//! After two empty ticks ask a fresh capture for the screen as it is. The
//! first frame from the main pool, even on the tick the answer comes, makes
//! the answer obsolete.

use crate::holds::Drain;

#[derive(Default)]
pub enum Still {
    #[default]
    Idle,
    /// There may be a newer picture than the one encoded.
    Behind,
    FirstEmpty,
    Asked,
}

impl Still {
    /// Whether to ask now. Count only whole ticks, including any wait for
    /// a late frame. An old request must finish before another can start.
    pub fn record(&mut self, drain: Drain, busy: bool) -> bool {
        if drain.frames > 0 {
            // Going by the oldest, two with no time from Windows count too.
            let behind = drain.one_buffer || (drain.frames > 1 && drain.encoded == drain.oldest);
            *self = if behind { Self::Behind } else { Self::Idle };
        } else {
            match self {
                Self::Behind => *self = Self::FirstEmpty,
                Self::FirstEmpty if !busy => {
                    *self = Self::Asked;
                    return true;
                }
                _ => {}
            }
        }
        false
    }

    /// The request ended, with or without a picture. Use it only if the
    /// screen has stayed still since we asked.
    pub fn finish(&mut self) -> bool {
        if matches!(self, Self::Asked) {
            *self = Self::Idle;
            true
        } else {
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ONE: Drain = Drain { frames: 1, one_buffer: true, ..Drain::NONE };
    const BOTH: Drain = Drain { frames: 1, ..Drain::NONE };
    /// Found two and encoded the first, then the newest.
    const FIRST: Drain = Drain { frames: 2, oldest: Some(1), newest: Some(2), encoded: Some(1), ..Drain::NONE };
    const NEWEST: Drain = Drain { encoded: Some(2), ..FIRST };
    const UNTIMED: Drain = Drain { frames: 2, ..Drain::NONE };

    #[test]
    fn asks_once_after_two_empty_ticks_and_only_if_a_picture_may_be_missing() {
        for last in [Drain::NONE, BOTH, NEWEST, ONE, FIRST, UNTIMED] {
            let missing = [ONE, FIRST, UNTIMED].contains(&last);
            let mut still = Still::default();
            assert!(!still.record(last, false));
            assert!(!still.record(Drain::NONE, false));
            assert_eq!(still.record(Drain::NONE, false), missing);
            assert_eq!(still.finish(), missing);
            for _ in 0..600 {
                assert!(!still.record(Drain::NONE, false));
            }
        }
    }

    #[test]
    fn a_frame_even_at_the_end_of_a_wait_rules_out_the_answer() {
        for empty in 0..10 {
            let mut still = Still::default();
            still.record(ONE, false);
            still.record(Drain::NONE, false);
            assert!(still.record(Drain::NONE, false));
            assert!(!still.record(Drain { waited: true, ..BOTH }, true));
            for _ in 0..empty {
                assert!(!still.record(Drain::NONE, true));
            }
            assert!(!still.finish());
            assert!(!still.record(Drain::NONE, false));
        }
    }

    #[test]
    fn a_second_stop_cannot_take_the_first_answer() {
        let mut still = Still::default();
        still.record(ONE, false);
        still.record(Drain::NONE, false);
        assert!(still.record(Drain::NONE, false));
        still.record(ONE, true);
        for _ in 0..5 {
            assert!(!still.record(Drain::NONE, true));
        }
        assert!(!still.finish());
        assert!(still.record(Drain::NONE, false));
        assert!(still.finish());
    }
}
