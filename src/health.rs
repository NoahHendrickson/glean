//! Self-monitoring: counters the capture threads bump as they run, the
//! problems they report, and the once-a-minute summary the app logs.
//!
//! Counters are relaxed atomics, a few per frame, so they cost nothing
//! measurable on the hot path.

use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

/// One capture engine's counters and problems. Shared by its threads.
#[derive(Default)]
pub struct Health {
    counters: [AtomicU64; Counter::COUNT],
    /// Why the video pipeline last stopped, while it restarts. Cleared once
    /// it encodes again.
    capture_error: Mutex<Option<String>>,
    /// Why audio is off for this engine, if it is.
    audio_off: Mutex<Option<String>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Counter {
    /// Frame-rate ticks of the video loop.
    Ticks,
    /// Ticks that encoded a new screen image.
    NewFrames,
    /// Ticks that encoded the previous image again (nothing changed).
    Repeats,
    /// Ticks that started more than a frame late.
    LateTicks,
    /// Times the loop fell so far behind that it skipped ticks.
    Skips,
    /// Encoders started (at start, and on a resolution change or restart).
    EncoderStarts,
    /// Times the video pipeline stopped on an error and was restarted.
    PipelineRestarts,
    /// Bytes of encoded video handed on (to the replay buffer, a recording).
    VideoBytes,
    /// Audio buffers that arrived after their place was filled, so some or
    /// all of their samples were dropped.
    AudioLate,
    /// One-sample corrections for a device clock drifting against QPC.
    AudioDrift,
    /// Audio captures that failed and were reopened.
    AudioLost,
}

impl Counter {
    const COUNT: usize = 11;
}

/// A snapshot of every counter.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Counts([u64; Counter::COUNT]);

impl Health {
    pub fn add(&self, counter: Counter, n: u64) {
        if n > 0 {
            self.counters[counter as usize].fetch_add(n, Ordering::Relaxed);
        }
    }

    pub fn bump(&self, counter: Counter) {
        self.add(counter, 1);
    }

    pub fn counts(&self) -> Counts {
        Counts(std::array::from_fn(|i| self.counters[i].load(Ordering::Relaxed)))
    }

    pub fn set_capture_error(&self, error: Option<String>) {
        *lock(&self.capture_error) = error;
    }

    pub fn capture_error(&self) -> Option<String> {
        lock(&self.capture_error).clone()
    }

    pub fn set_audio_off(&self, why: Option<String>) {
        *lock(&self.audio_off) = why;
    }

    pub fn audio_off(&self) -> Option<String> {
        lock(&self.audio_off).clone()
    }
}

/// These mutexes only ever hold a string, so one poisoned by a panic
/// elsewhere is still fine to use.
fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl Counts {
    pub fn get(&self, counter: Counter) -> u64 {
        self.0[counter as usize]
    }

    /// What happened between `earlier` and this snapshot.
    pub fn since(&self, earlier: &Counts) -> Counts {
        Counts(std::array::from_fn(|i| self.0[i].saturating_sub(earlier.0[i])))
    }

    /// The log line for an interval `seconds` long, with where the buffer
    /// is.
    pub fn summary(&self, buffer: &str, seconds: f64) -> String {
        use Counter::*;
        let c = |k| self.get(k);
        format!(
            "health: video {} ticks ({} new frames, {} repeats, {} late, {} skips), {:.1} Mbps encoded, \
             {} encoder starts, {} pipeline restarts; audio {} late buffers, {} drift fixes, {} captures lost; buffer {buffer}",
            c(Ticks),
            c(NewFrames),
            c(Repeats),
            c(LateTicks),
            c(Skips),
            c(VideoBytes) as f64 * 8.0 / 1e6 / seconds.max(1e-3),
            c(EncoderStarts),
            c(PipelineRestarts),
            c(AudioLate),
            c(AudioDrift),
            c(AudioLost),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_and_intervals() {
        let h = Health::default();
        h.bump(Counter::Ticks);
        h.add(Counter::NewFrames, 3);
        let first = h.counts();
        h.add(Counter::Ticks, 119);
        h.bump(Counter::PipelineRestarts);
        h.add(Counter::VideoBytes, 750_000_000);
        let d = h.counts().since(&first);
        assert_eq!(d.get(Counter::Ticks), 119);
        assert_eq!(d.get(Counter::NewFrames), 0);
        assert_eq!(d.get(Counter::PipelineRestarts), 1);
        let line = d.summary("on the SSD", 60.0);
        assert!(line.starts_with("health: video 119 ticks (0 new frames"), "{line}");
        assert!(line.contains("0 skips), 100.0 Mbps encoded, 0 encoder starts"), "{line}");
        assert!(line.contains("1 pipeline restarts"), "{line}");
        assert!(line.ends_with("buffer on the SSD"), "{line}");
    }

    #[test]
    fn counter_indices_fit() {
        // The last variant indexes the last slot.
        assert_eq!(Counter::AudioLost as usize, Counter::COUNT - 1);
    }

    #[test]
    fn problems() {
        let h = Health::default();
        assert_eq!(h.capture_error(), None);
        h.set_capture_error(Some("device lost".into()));
        h.set_audio_off(Some("no AAC encoder".into()));
        assert_eq!(h.capture_error().as_deref(), Some("device lost"));
        assert_eq!(h.audio_off().as_deref(), Some("no AAC encoder"));
        h.set_capture_error(None);
        assert_eq!(h.capture_error(), None);
    }
}
