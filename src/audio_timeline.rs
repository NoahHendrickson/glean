//! Turns bursty capture buffers into a continuous, clock-aligned PCM stream.
//!
//! WASAPI delivers buffers stamped with the QPC time of their first sample,
//! but a loopback stream goes completely silent (no buffers at all) when
//! nothing is playing, and every device's clock drifts slightly against
//! QPC. Each source therefore feeds a `Timeline` that:
//!
//! - places samples by absolute sample index (`qpc * rate / 1e7`), so every
//!   source shares one sample grid and frames from different sources line
//!   up exactly (mixing is plain addition);
//! - fills real gaps with silence and drops overlapping samples;
//! - absorbs small drift one sample at a time (inaudible) instead of with
//!   periodic jumps;
//! - is advanced to "now minus a margin" by a clock, so a silent source still
//!   produces frames and never stalls the mix.

use std::collections::VecDeque;

use crate::media::HNS_PER_SECOND;

/// Samples per AAC frame.
pub const FRAME: i64 = 1024;

/// Gaps or overlaps larger than this are treated as real discontinuities
/// (inserted silence / dropped samples). Smaller ones are drift and are
/// corrected one sample per buffer.
const DISCONTINUITY_HNS: i64 = 20 * HNS_PER_SECOND / 1000;
/// Drift below this is left alone (jitter).
const DRIFT_DEADBAND_HNS: i64 = HNS_PER_SECOND / 1000;
/// A gap longer than this (the PC slept, or a bad timestamp) isn't filled
/// with silence: the timeline starts again where the new samples are.
/// Filling 8 hours of sleep would take gigabytes.
const MAX_FILL_HNS: i64 = HNS_PER_SECOND;

pub struct Timeline {
    rate: i64,
    channels: usize,
    /// Absolute sample index of `buf[0]`. Always a multiple of FRAME.
    buf_start: Option<i64>,
    buf: VecDeque<i16>,
    stats: TimelineStats,
}

/// What `push` had to correct, since the last `take_stats`. Silence filled
/// into a gap isn't counted: a loopback source sends nothing while nothing
/// plays, so gaps are normal.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TimelineStats {
    /// Buffers that arrived after their place had already been filled
    /// (more than 20 ms late), so some or all of their samples were dropped.
    pub late: u32,
    /// One-sample drift corrections.
    pub drift: u32,
}

/// One frame of interleaved samples on the shared grid.
#[derive(Clone, Debug, PartialEq)]
pub struct PcmFrame {
    /// Frame number: the frame covers samples `index * FRAME ..` on the
    /// absolute grid.
    pub index: i64,
    pub samples: Vec<i16>,
}

impl PcmFrame {
    pub fn pts_hns(&self, rate: u32) -> i64 {
        self.index * FRAME * HNS_PER_SECOND / rate as i64
    }
}

impl Timeline {
    pub fn new(rate: u32, channels: u16) -> Self {
        Self {
            rate: rate as i64,
            channels: channels as usize,
            buf_start: None,
            buf: VecDeque::new(),
            stats: TimelineStats::default(),
        }
    }

    /// The corrections made since the last call.
    pub fn take_stats(&mut self) -> TimelineStats {
        std::mem::take(&mut self.stats)
    }

    /// Nearest sample index. Rounding (not truncating) matters: HNS is not
    /// an integer number of samples at 48 kHz, so a truncating round trip
    /// would lose one sample and look like a tiny gap.
    fn to_index(&self, hns: i64) -> i64 {
        round_div(hns as i128 * self.rate as i128, HNS_PER_SECOND as i128)
    }

    fn to_hns(&self, samples: i64) -> i64 {
        round_div(samples as i128 * HNS_PER_SECOND as i128, self.rate as i128)
    }

    /// Absolute index of the next sample to be written.
    pub fn write_pos(&self) -> Option<i64> {
        self.buf_start.map(|s| s + (self.buf.len() / self.channels) as i64)
    }

    fn start_at(&mut self, idx: i64) {
        let start = idx.div_euclid(FRAME) * FRAME;
        self.buf_start = Some(start);
        self.buf.clear();
        self.push_silence((idx - start) as usize);
    }

    fn push_silence(&mut self, frames: usize) {
        self.buf.extend(std::iter::repeat_n(0i16, frames * self.channels));
    }

    /// Add a capture buffer whose first sample was taken at `qpc_hns`.
    /// `samples` is interleaved; a partial trailing frame is ignored.
    pub fn push(&mut self, qpc_hns: i64, samples: &[i16]) {
        let n = samples.len() / self.channels;
        if n == 0 {
            return;
        }
        let idx = self.to_index(qpc_hns);
        let Some(pos) = self.write_pos() else {
            self.start_at(idx);
            self.buf.extend(&samples[..n * self.channels]);
            return;
        };
        let diff = self.to_hns(idx - pos); // + means the buffer starts after our write head
        let mut skip = 0usize;
        if diff > MAX_FILL_HNS {
            self.start_at(idx);
        } else if diff > DISCONTINUITY_HNS {
            self.push_silence((idx - pos) as usize);
        } else if diff < -DISCONTINUITY_HNS {
            skip = ((pos - idx) as usize).min(n);
            self.stats.late += 1;
        } else if diff > DRIFT_DEADBAND_HNS {
            self.stats.drift += 1;
            // Device clock running slow vs QPC: stretch by one sample.
            let last = self.buf.len().saturating_sub(self.channels);
            let dup: Vec<i16> = self.buf.range(last..).copied().collect();
            if dup.len() == self.channels {
                self.buf.extend(dup);
            } else {
                self.push_silence(1);
            }
        } else if diff < -DRIFT_DEADBAND_HNS {
            // Device clock running fast: drop one sample.
            skip = 1;
            self.stats.drift += 1;
        }
        self.buf.extend(&samples[skip * self.channels..n * self.channels]);
    }

    /// Fill silence so the timeline reaches at least `hns` (call with
    /// "now minus a safety margin" so late buffers still land in time).
    pub fn advance_to(&mut self, hns: i64) {
        let idx = self.to_index(hns);
        match self.write_pos() {
            None => self.start_at(idx),
            Some(pos) if self.to_hns(idx - pos) > MAX_FILL_HNS => self.start_at(idx),
            Some(pos) if idx > pos => self.push_silence((idx - pos) as usize),
            _ => {}
        }
    }

    /// Add samples right after the last ones, for a buffer whose timestamp
    /// Windows flagged as wrong. Dropped if nothing has been placed yet.
    pub fn append(&mut self, samples: &[i16]) {
        if self.buf_start.is_some() {
            let n = samples.len() / self.channels;
            self.buf.extend(&samples[..n * self.channels]);
        }
    }

    /// Next complete frame, if one is buffered.
    pub fn pop(&mut self) -> Option<PcmFrame> {
        let start = self.buf_start?;
        let len = FRAME as usize * self.channels;
        if self.buf.len() < len {
            return None;
        }
        let samples: Vec<i16> = self.buf.drain(..len).collect();
        self.buf_start = Some(start + FRAME);
        Some(PcmFrame { index: start / FRAME, samples })
    }

    /// Index of the next frame `pop` would return.
    pub fn next_index(&self) -> Option<i64> {
        self.buf_start.map(|s| s / FRAME)
    }

    /// Drop buffered frames before `index` (used to line sources up).
    pub fn discard_before(&mut self, index: i64) {
        while let Some(next) = self.next_index() {
            if next >= index {
                break;
            }
            if self.pop().is_none() {
                // Not a full frame yet; restart at the target boundary.
                self.start_at(index * FRAME);
                break;
            }
        }
    }
}

fn round_div(n: i128, d: i128) -> i64 {
    (if n >= 0 { (n + d / 2) / d } else { (n - d / 2) / d }) as i64
}

/// Sum two aligned frames with saturation.
pub fn mix_into(dst: &mut [i16], src: &[i16]) {
    for (d, s) in dst.iter_mut().zip(src) {
        *d = d.saturating_add(*s);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RATE: u32 = 48_000;

    fn hns(samples: i64) -> i64 {
        samples * HNS_PER_SECOND / RATE as i64
    }

    fn ramp(start: i16, n: usize) -> Vec<i16> {
        // Stereo, both channels carry the same counter.
        (0..n).flat_map(|i| {
            let v = start.wrapping_add(i as i16);
            [v, v]
        }).collect()
    }

    #[test]
    fn contiguous_buffers_pass_through_on_the_grid() {
        let mut t = Timeline::new(RATE, 2);
        // Start mid-frame: 100 samples into frame 5.
        let start = 5 * FRAME + 100;
        t.push(hns(start), &ramp(1, 480));
        t.push(hns(start + 480), &ramp(481, 480));
        t.push(hns(start + 960), &ramp(961, 480));
        let f = t.pop().unwrap();
        assert_eq!(f.index, 5);
        assert!(f.samples[..200].iter().all(|&s| s == 0), "lead-in silence");
        assert_eq!(f.samples[200], 1);
        assert_eq!(f.samples[2 * 1023], (1023 - 100 + 1) as i16);
        let f2 = t.pop();
        assert!(f2.is_none(), "only 1540 samples written so far");
    }

    #[test]
    fn real_gap_becomes_silence() {
        let mut t = Timeline::new(RATE, 2);
        t.push(hns(0), &ramp(1, 1024));
        // 50 ms later (2400 samples) the source resumes.
        t.push(hns(1024 + 2400), &ramp(1, 1024));
        assert_eq!(t.write_pos(), Some(1024 + 2400 + 1024));
        let frames: Vec<_> = std::iter::from_fn(|| t.pop()).collect();
        assert_eq!(frames.len(), 4);
        assert!(frames[1].samples.iter().all(|&s| s == 0));
        // A gap is normal (loopback sends nothing while nothing plays).
        assert_eq!(t.take_stats(), TimelineStats::default());
    }

    #[test]
    fn a_long_gap_starts_over_instead_of_filling() {
        let mut t = Timeline::new(RATE, 2);
        t.push(hns(0), &ramp(1, 1024));
        // Eight hours later (the PC slept): no 8 hours of silence.
        let later = 8 * 3600 * RATE as i64;
        t.advance_to(hns(later));
        assert!(t.buf.len() < 2 * 2048, "{} samples buffered", t.buf.len());
        assert_eq!(t.write_pos(), Some(later));
        // Samples after a long gap start a new run too.
        let much_later = later + 10 * RATE as i64;
        t.push(hns(much_later), &ramp(1, 1024));
        assert_eq!(t.write_pos(), Some(much_later + 1024));
        assert!(t.buf.len() < 2 * 4096);
        // A gap under a second is still filled, so it stays in place.
        let mut t = Timeline::new(RATE, 2);
        t.push(hns(0), &ramp(1, 1024));
        t.advance_to(hns(1024 + RATE as i64 / 2));
        assert_eq!(t.write_pos(), Some(1024 + RATE as i64 / 2));
    }

    #[test]
    fn append_continues_at_the_write_head() {
        let mut t = Timeline::new(RATE, 2);
        t.append(&ramp(1, 100));
        assert_eq!(t.write_pos(), None, "nothing placed yet: dropped");
        t.push(hns(0), &ramp(1, 1000));
        t.append(&ramp(1, 24));
        assert_eq!(t.write_pos(), Some(1024));
    }

    #[test]
    fn overlap_is_dropped() {
        let mut t = Timeline::new(RATE, 2);
        t.push(hns(0), &ramp(1, 2048));
        // A buffer claiming to start 30 ms in the past overlaps 1440 samples.
        t.push(hns(2048 - 1440), &ramp(5000, 1440 + 100));
        assert_eq!(t.write_pos(), Some(2048 + 100));
        assert_eq!(t.take_stats(), TimelineStats { late: 1, drift: 0 });
        assert_eq!(t.take_stats(), TimelineStats::default());
    }

    #[test]
    fn small_drift_is_absorbed_one_sample_at_a_time() {
        let mut t = Timeline::new(RATE, 2);
        // Device clock 0.1% slow (real devices are usually within 0.05%):
        // each 480-sample buffer actually spans 480.48 samples of QPC time.
        // Uncorrected, that is 48 samples (1 ms) of drift per second. One
        // sample per 10 ms buffer can absorb up to 0.2%.
        let mut clock = 0.0f64;
        for i in 0..6000 {
            t.push(hns(clock.round() as i64), &ramp(i as i16, 480));
            clock += 480.48;
        }
        let pos = t.write_pos().unwrap();
        let err_ms = (clock - pos as f64) * 1000.0 / RATE as f64;
        assert!(err_ms.abs() < 2.0, "drift not corrected: {err_ms} ms");
        let stats = t.take_stats();
        assert_eq!(stats.late, 0);
        assert!(stats.drift > 0);
    }

    #[test]
    fn silent_source_keeps_up_with_the_clock() {
        let mut t = Timeline::new(RATE, 2);
        t.advance_to(hns(10 * FRAME + 5));
        let frames: Vec<_> = std::iter::from_fn(|| t.pop()).collect();
        assert_eq!(frames.len(), 0, "starts at the frame containing the clock");
        t.advance_to(hns(13 * FRAME));
        let frames: Vec<_> = std::iter::from_fn(|| t.pop()).collect();
        assert_eq!(frames.iter().map(|f| f.index).collect::<Vec<_>>(), vec![10, 11, 12]);
        // Real audio then arrives right on time.
        t.push(hns(13 * FRAME), &ramp(7, 1024));
        assert_eq!(t.pop().unwrap().samples[0], 7);
    }

    #[test]
    fn two_sources_share_frame_indices() {
        let mut a = Timeline::new(RATE, 2);
        let mut b = Timeline::new(RATE, 2);
        a.push(hns(3000), &ramp(1, 4096));
        b.push(hns(3500), &ramp(1, 4096));
        a.advance_to(hns(9000));
        b.advance_to(hns(9000));
        let target = a.next_index().unwrap().max(b.next_index().unwrap());
        a.discard_before(target);
        b.discard_before(target);
        let (fa, fb) = (a.pop().unwrap(), b.pop().unwrap());
        assert_eq!(fa.index, fb.index);
        assert_eq!(fa.pts_hns(RATE), fb.pts_hns(RATE));
        let mut mixed = fa.samples.clone();
        mix_into(&mut mixed, &fb.samples);
        assert_eq!(mixed.len(), fa.samples.len());
    }

    #[test]
    fn mixing_saturates() {
        let mut d = vec![30_000i16, -30_000];
        mix_into(&mut d, &[10_000, -10_000]);
        assert_eq!(d, vec![i16::MAX, i16::MIN]);
    }
}
