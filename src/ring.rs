//! The replay ring: encoded packets for every stream, kept in RAM for the
//! last N seconds. Eviction happens a whole video GOP at a time so the oldest
//! retained video packet is always a keyframe. A clip is a cheap snapshot
//! (payloads are reference-counted, never copied).

use std::collections::VecDeque;

use crate::media::{Packet, StreamId};

#[derive(Debug)]
pub struct ReplayRing {
    packets: VecDeque<Packet>,
    max_duration: i64,
    max_bytes: usize,
    bytes: usize,
    /// Max of pts + duration over everything pushed.
    newest_end: i64,
}

impl ReplayRing {
    /// `max_duration` in HNS; `max_bytes` is a hard RAM cap on payload bytes.
    pub fn new(max_duration: i64, max_bytes: usize) -> Self {
        Self {
            packets: VecDeque::new(),
            max_duration,
            max_bytes,
            bytes: 0,
            newest_end: i64::MIN,
        }
    }

    /// Drop everything (e.g. when the video format changes mid-session).
    pub fn clear(&mut self) {
        self.packets.clear();
        self.bytes = 0;
        self.newest_end = i64::MIN;
    }

    pub fn bytes(&self) -> usize {
        self.bytes
    }

    pub fn len(&self) -> usize {
        self.packets.len()
    }

    pub fn is_empty(&self) -> bool {
        self.packets.is_empty()
    }

    /// Retained span from the oldest packet to the newest packet's end, HNS.
    pub fn span(&self) -> i64 {
        match self.packets.front() {
            Some(front) => self.newest_end - front.pts,
            None => 0,
        }
    }

    pub fn push(&mut self, packet: Packet) {
        // Video packets arrive in decode order, which with B-frames is not
        // pts order, so track the max instead of the last.
        self.newest_end = self.newest_end.max(packet.pts + packet.duration);
        self.bytes += packet.size();
        self.packets.push_back(packet);
        self.evict();
    }

    /// Drop whole GOPs from the front while the remainder still covers
    /// `max_duration`, or while over the byte cap.
    fn evict(&mut self) {
        loop {
            // Index of the second video keyframe; everything before it is
            // the oldest GOP (plus audio interleaved with it).
            let Some(cut) = self.second_keyframe_index() else {
                break;
            };
            let cut_pts = self.packets[cut].pts;
            let span_after = self.newest_end - cut_pts;
            let over_time = span_after >= self.max_duration;
            let over_bytes = self.bytes > self.max_bytes;
            if !(over_time || over_bytes) {
                break;
            }
            for _ in 0..cut {
                let p = self.packets.pop_front().expect("cut is in range");
                self.bytes -= p.size();
            }
            // Audio packets that were pushed after the cut keyframe but carry
            // earlier timestamps are now older than the oldest video; drop
            // them so the clip starts cleanly.
            self.drop_audio_before(cut_pts);
        }
        // Without a second keyframe we can't drop a GOP. Before any video
        // has arrived, bound audio-only buffering by time.
        if !self.packets.iter().any(|p| p.stream == StreamId::Video) {
            let limit = self.newest_end - self.max_duration;
            while self.packets.front().is_some_and(|p| p.pts < limit) {
                let p = self.packets.pop_front().expect("front exists");
                self.bytes -= p.size();
            }
        }
    }

    fn second_keyframe_index(&self) -> Option<usize> {
        let mut seen_first = false;
        for (i, p) in self.packets.iter().enumerate() {
            if p.stream == StreamId::Video && p.keyframe {
                if seen_first {
                    return Some(i);
                }
                seen_first = true;
            }
        }
        None
    }

    fn drop_audio_before(&mut self, pts: i64) {
        let before = self.packets.len();
        let mut removed = 0usize;
        self.packets.retain(|p| {
            let drop = matches!(p.stream, StreamId::Audio(_)) && p.pts + p.duration <= pts;
            if drop {
                removed += p.size();
            }
            !drop
        });
        if self.packets.len() != before {
            self.bytes -= removed;
        }
    }

    /// Packets for a clip covering (at least) the last `duration` HNS, starting
    /// on a video keyframe. Returns packets in arrival (decode) order.
    /// If less than `duration` is buffered, returns everything from the first
    /// keyframe.
    pub fn snapshot(&self, duration: i64) -> Vec<Packet> {
        if self.packets.is_empty() {
            return Vec::new();
        }
        let want_start = self.newest_end.saturating_sub(duration);
        // Latest keyframe at or before want_start; else the earliest keyframe.
        let mut start: Option<(usize, i64)> = None;
        for (i, p) in self.packets.iter().enumerate() {
            if p.stream == StreamId::Video && p.keyframe {
                match start {
                    None => start = Some((i, p.pts)),
                    Some(_) if p.pts <= want_start => start = Some((i, p.pts)),
                    Some(_) => break,
                }
            }
        }
        let Some((start_idx, start_pts)) = start else {
            return Vec::new();
        };
        let mut out = Vec::new();
        for (i, p) in self.packets.iter().enumerate() {
            match p.stream {
                StreamId::Video if i >= start_idx => out.push(p.clone()),
                // Audio is interleaved by arrival, not strictly by pts, so
                // select it by time instead of index. Keep a frame that
                // straddles the start; the muxer trims it with an edit list.
                StreamId::Audio(_) if p.pts + p.duration > start_pts => out.push(p.clone()),
                _ => {}
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::media::HNS_PER_SECOND;
    use std::sync::Arc;

    const FRAME: i64 = HNS_PER_SECOND / 120;
    const AAC: i64 = 1024 * HNS_PER_SECOND / 48_000;

    fn video(i: i64, gop: i64) -> Packet {
        Packet {
            stream: StreamId::Video,
            pts: i * FRAME,
            duration: FRAME,
            keyframe: i % gop == 0,
            data: Arc::from(vec![0u8; 1000]),
        }
    }

    fn audio(track: u8, i: i64) -> Packet {
        Packet {
            stream: StreamId::Audio(track),
            pts: i * AAC,
            duration: AAC,
            keyframe: true,
            data: Arc::from(vec![0u8; 100]),
        }
    }

    /// Feed `secs` of 120 fps video with a keyframe every `gop` frames, plus
    /// two interleaved audio tracks, in timestamp order.
    fn fill(ring: &mut ReplayRing, secs: i64, gop: i64) {
        let frames = secs * 120;
        let mut a = 0i64;
        for i in 0..frames {
            ring.push(video(i, gop));
            while a * AAC <= i * FRAME {
                ring.push(audio(0, a));
                ring.push(audio(2, a));
                a += 1;
            }
        }
    }

    #[test]
    fn keeps_at_least_max_duration_and_starts_on_keyframe() {
        let mut ring = ReplayRing::new(10 * HNS_PER_SECOND, usize::MAX);
        fill(&mut ring, 30, 120);
        let span = ring.span();
        assert!(span >= 10 * HNS_PER_SECOND, "span {span}");
        // Never more than one GOP beyond the target.
        assert!(span < 11 * HNS_PER_SECOND + FRAME, "span {span}");
        let first_video = ring.packets.iter().find(|p| p.stream == StreamId::Video).unwrap();
        assert!(first_video.keyframe);
    }

    #[test]
    fn byte_cap_evicts_even_within_duration() {
        let mut ring = ReplayRing::new(60 * HNS_PER_SECOND, 500_000);
        fill(&mut ring, 10, 60);
        // Can exceed the cap by at most about one GOP of payload.
        assert!(ring.bytes() <= 500_000 + 60 * 1000 + 50 * 200, "bytes {}", ring.bytes());
        assert!(ring.packets.front().unwrap().pts > 0);
    }

    #[test]
    fn snapshot_starts_at_keyframe_covering_request() {
        let mut ring = ReplayRing::new(20 * HNS_PER_SECOND, usize::MAX);
        fill(&mut ring, 30, 120);
        let clip = ring.snapshot(5 * HNS_PER_SECOND);
        let first = clip.iter().find(|p| p.stream == StreamId::Video).unwrap();
        assert!(first.keyframe);
        let end = ring.newest_end;
        let covered = end - first.pts;
        assert!((5 * HNS_PER_SECOND..6 * HNS_PER_SECOND + FRAME).contains(&covered));
        // Audio for both tracks is present and none ends before the video starts.
        for track in [0u8, 2] {
            let a: Vec<_> = clip.iter().filter(|p| p.stream == StreamId::Audio(track)).collect();
            assert!(!a.is_empty());
            assert!(a.iter().all(|p| p.pts + p.duration > first.pts));
        }
    }

    #[test]
    fn snapshot_with_short_history_returns_everything() {
        let mut ring = ReplayRing::new(60 * HNS_PER_SECOND, usize::MAX);
        fill(&mut ring, 3, 120);
        let clip = ring.snapshot(30 * HNS_PER_SECOND);
        assert_eq!(clip.iter().find(|p| p.stream == StreamId::Video).unwrap().pts, 0);
        assert_eq!(clip.iter().filter(|p| p.stream == StreamId::Video).count(), 360);
    }

    #[test]
    fn snapshot_shares_payloads() {
        let mut ring = ReplayRing::new(5 * HNS_PER_SECOND, usize::MAX);
        fill(&mut ring, 2, 120);
        let clip = ring.snapshot(HNS_PER_SECOND);
        let first = clip.iter().find(|p| p.stream == StreamId::Video).unwrap();
        let original = ring.packets.iter().find(|p| p.pts == first.pts && p.stream == StreamId::Video).unwrap();
        assert!(Arc::ptr_eq(&original.data, &first.data));
    }

    #[test]
    fn empty_ring_snapshot_is_empty() {
        let ring = ReplayRing::new(HNS_PER_SECOND, usize::MAX);
        assert!(ring.snapshot(HNS_PER_SECOND).is_empty());
    }
}
