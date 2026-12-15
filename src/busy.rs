//! Whether the picture is busy: a sliding window over the last second's
//! ticks of the video loop, counting the frames each took from the capture
//! pool. Busy means the window is full and 85% or more of its ticks took a
//! frame.
//!
//! The ring is allocated once in `new`; `push` does no allocation.

/// The window never exceeds this many ticks.
const WINDOW_MAX: usize = 512;

/// The last second's ticks. See the module docs.
#[derive(Clone)]
pub struct BusyWindow {
    /// Frames each tick took (at most 255), the oldest at `pos` once full.
    taken: Box<[u8]>,
    pos: usize,
    filled: usize,
    /// Frames taken in the window.
    frames: u32,
    /// Ticks in the window that took a frame.
    new_ticks: u32,
}

impl BusyWindow {
    /// A window of one second of ticks at `fps` (1 to `WINDOW_MAX` ticks).
    pub fn new(fps: u32) -> Self {
        let len = (fps as usize).clamp(1, WINDOW_MAX);
        Self { taken: vec![0; len].into_boxed_slice(), pos: 0, filled: 0, frames: 0, new_ticks: 0 }
    }

    /// Adds a tick that took `frames` from the pool, dropping the oldest
    /// once the window is full.
    pub fn push(&mut self, frames: u32) {
        let taken = frames.min(255) as u8;
        // Slots not yet filled are 0, so this is right before the window is full.
        let old = std::mem::replace(&mut self.taken[self.pos], taken);
        self.frames = self.frames - u32::from(old) + u32::from(taken);
        self.new_ticks = self.new_ticks - u32::from(old > 0) + u32::from(taken > 0);
        self.pos = (self.pos + 1) % self.taken.len();
        self.filled = (self.filled + 1).min(self.taken.len());
    }

    /// Adds a tick that took a frame when how many came can't be seen: as
    /// many as the tick a window ago, so the window's count stands.
    pub fn push_same(&mut self) {
        self.push(u32::from(self.taken[self.pos]).max(1));
    }

    /// The window is full and 85% or more of its ticks took a frame.
    pub fn busy(&self) -> bool {
        self.filled == self.taken.len() && self.new_ticks as usize * 100 >= self.taken.len() * 85
    }

    /// Frames taken by the ticks in the window (each counted up to 255).
    pub fn frames(&self) -> usize {
        self.frames as usize
    }

    /// Ticks the window holds when full.
    pub fn ticks(&self) -> usize {
        self.taken.len()
    }

    /// Empties the window: busy again only once it is full.
    pub fn reset(&mut self) {
        self.taken.fill(0);
        self.pos = 0;
        self.filled = 0;
        self.frames = 0;
        self.new_ticks = 0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn busy_once_full_with_85_percent_new() {
        let mut w = BusyWindow::new(20);
        for _ in 0..19 {
            w.push(1);
        }
        assert!(!w.busy(), "not full yet");
        w.push(1);
        assert!(w.busy());
        // 17 of 20 ticks with a frame is 85%: still busy; 16 is not.
        for _ in 0..3 {
            w.push(0);
        }
        assert!(w.busy());
        w.push(0);
        assert!(!w.busy());
        assert_eq!((w.ticks(), w.frames()), (20, 16));
    }

    #[test]
    fn the_oldest_tick_leaves_and_counts_cap_at_255() {
        let mut w = BusyWindow::new(3);
        w.push(2);
        w.push(300);
        w.push(0);
        assert_eq!(w.frames(), 257);
        w.push(1);
        assert_eq!(w.frames(), 256);
        w.push(1);
        assert_eq!(w.frames(), 2);
    }

    #[test]
    fn reset_empties_and_the_length_is_clamped() {
        let mut w = BusyWindow::new(4);
        for _ in 0..4 {
            w.push(2);
        }
        assert!(w.busy());
        w.reset();
        assert!(!w.busy());
        assert_eq!(w.frames(), 0);
        for _ in 0..4 {
            w.push(1);
        }
        assert_eq!((w.busy(), w.frames()), (true, 4));
        assert_eq!(BusyWindow::new(0).ticks(), 1);
        assert_eq!(BusyWindow::new(1000).ticks(), WINDOW_MAX);
    }
}
