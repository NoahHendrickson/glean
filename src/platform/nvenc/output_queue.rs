pub(super) const POOL: usize = 8;
pub(super) const READBACK_DELAY: usize = 5;
const _: () = assert!(READBACK_DELAY >= 1 && POOL > READBACK_DELAY + 1);

#[derive(Default)]
pub(super) struct OutputQueue {
    pub(super) next: usize,
    pending: usize,
    released: usize,
    keep: usize,
    group_end: [bool; POOL],
}

impl OutputQueue {
    pub(super) fn new(keep: usize) -> Self {
        Self { keep, ..Self::default() }
    }

    pub(super) fn input(&self) -> Option<usize> {
        (self.pending < POOL).then_some(self.next)
    }

    pub(super) fn previous(&self) -> usize {
        (self.next + POOL - 1) % POOL
    }

    pub(super) fn submitted(&mut self, success: bool) {
        self.group_end[self.next] = success;
        self.next = (self.next + 1) % POOL;
        self.pending += 1;
        if success {
            self.released = self.pending;
        }
    }

    pub(super) fn pending(&self) -> usize {
        self.pending
    }

    pub(super) fn released(&self) -> usize {
        self.released
    }

    /// Frames in the encoder between ticks on the fixed schedule, or 0 when
    /// groups are read back together.
    pub(super) fn keeps(&self) -> usize {
        if self.keep == 0 { 0 } else { self.keep + 1 }
    }

    fn first(&self) -> usize {
        (self.next + POOL - self.pending) % POOL
    }

    pub(super) fn due(&self) -> usize {
        if self.pending == POOL {
            return self.released;
        }
        let due = self.released.saturating_sub(self.keep);
        (1..=due).rev().find(|count| self.group_end[(self.first() + count - 1) % POOL]).unwrap_or(0)
    }

    pub(super) fn take(&mut self, count: usize) -> impl Iterator<Item = usize> + Clone + use<> {
        let first = self.first();
        self.pending -= count;
        self.released = self.released.saturating_sub(count);
        (0..count).map(move |offset| (first + offset) % POOL)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn both_schedules_preserve_groups_across_wrap_and_eos() {
        for keep in [0, READBACK_DELAY - 1] {
            for group in 1..=4 {
                for length in 1..=4 * POOL {
                    let mut queue = OutputQueue::new(keep);
                    let mut outputs = Vec::new();
                    for tick in 0..length {
                        outputs.extend(queue.take(queue.due()));
                        assert_eq!(outputs.len() % group, 0);
                        assert!(outputs.len() <= tick / group * group);
                        if group == 1 {
                            assert_eq!(outputs.len(), tick.saturating_sub(keep));
                        }
                        assert_eq!(queue.input(), Some(tick % POOL));
                        queue.submitted((tick + 1) % group == 0);
                    }
                    outputs.extend(queue.take(queue.pending()));
                    assert_eq!(queue.pending(), 0);
                    assert!(outputs.into_iter().eq((0..length).map(|tick| tick % POOL)));
                }
            }
        }
    }

    #[test]
    fn pressure_releases_only_complete_groups() {
        let mut queue = OutputQueue::new(READBACK_DELAY - 1);
        for tick in 0..POOL {
            queue.submitted(tick == 2);
        }
        assert_eq!(queue.input(), None);
        assert!(queue.take(queue.due()).eq(0..3));
        assert_eq!(queue.input(), Some(0));
        assert_eq!(queue.due(), 0);
        queue.submitted(true);
        assert_eq!(queue.due(), 0);
        assert_eq!(queue.released(), 6);
    }
}
