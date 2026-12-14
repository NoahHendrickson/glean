//! The replay ring: the last N seconds of encoded packets for every stream.
//! Eviction happens a whole video GOP at a time so the oldest retained video
//! packet is always a keyframe. A clip is a cheap snapshot.
//!
//! The ring is generic over its entries so the same eviction and clip rules
//! serve both buffers: in RAM the entries are the packets themselves
//! (payloads reference-counted, never copied); on the SSD they are index
//! entries pointing into the buffer file (see `disk_ring`).

use std::collections::VecDeque;

use crate::media::{HNS_PER_SECOND, Packet, StreamId};

/// How far past a cut `drop_audio_before` looks for audio older than it.
/// Audio arrives at most ~150 ms plus WASAPI's buffering behind the video
/// of the same moment, so anything older than the cut sits within a few
/// hundred ms of the front; this is a generous bound on that.
const LATE_AUDIO_SPAN: i64 = 5 * HNS_PER_SECOND;

/// What the ring needs to know about an entry.
pub trait RingEntry: Clone {
    fn stream(&self) -> StreamId;
    /// Presentation time, HNS.
    fn pts(&self) -> i64;
    fn duration(&self) -> i64;
    fn keyframe(&self) -> bool;
    /// Payload bytes.
    fn size(&self) -> usize;
    /// Where the payload starts in a disk buffer's byte stream. Entries
    /// below the ring's floor are about to be overwritten and are evicted.
    /// RAM entries are all at 0 and the floor stays 0, so it never applies.
    fn pos(&self) -> u64 {
        0
    }
}

impl RingEntry for Packet {
    fn stream(&self) -> StreamId {
        self.stream
    }
    fn pts(&self) -> i64 {
        self.pts
    }
    fn duration(&self) -> i64 {
        self.duration
    }
    fn keyframe(&self) -> bool {
        self.keyframe
    }
    fn size(&self) -> usize {
        self.data.len()
    }
}

#[derive(Debug)]
pub struct ReplayRing<E: RingEntry = Packet> {
    packets: VecDeque<E>,
    max_duration: i64,
    max_bytes: usize,
    bytes: usize,
    /// Max of pts + duration over everything pushed.
    newest_end: i64,
    /// Entries with `pos()` below this must go (disk buffers only).
    floor: u64,
}

impl<E: RingEntry> ReplayRing<E> {
    /// `max_duration` in HNS; `max_bytes` is a hard cap on payload bytes.
    pub fn new(max_duration: i64, max_bytes: usize) -> Self {
        Self {
            packets: VecDeque::new(),
            max_duration,
            max_bytes,
            bytes: 0,
            newest_end: i64::MIN,
            floor: 0,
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
            Some(front) => self.newest_end - front.pts(),
            None => 0,
        }
    }

    pub fn push(&mut self, packet: E) {
        // Video packets arrive in decode order, which with B-frames is not
        // pts order, so track the max instead of the last.
        self.newest_end = self.newest_end.max(packet.pts() + packet.duration());
        self.bytes += packet.size();
        self.packets.push_back(packet);
        self.evict();
    }

    /// Raise the floor: entries whose payload starts below `floor` are
    /// evicted, whole GOPs at a time like any other eviction.
    pub fn set_floor(&mut self, floor: u64) {
        if floor > self.floor {
            self.floor = floor;
            self.evict();
        }
    }

    fn below_floor(&self) -> bool {
        self.packets.front().is_some_and(|p| p.pos() < self.floor)
    }

    fn pop_front(&mut self) {
        if let Some(p) = self.packets.pop_front() {
            self.bytes -= p.size();
        }
    }

    /// Drop whole GOPs from the front while the remainder still covers
    /// `max_duration`, while over the byte cap, or while the front is below
    /// the floor.
    fn evict(&mut self) {
        // Index of the second video keyframe; everything before it is the
        // oldest GOP (plus audio interleaved with it).
        while let Some(cut) = self.second_keyframe_index() {
            let cut_pts = self.packets[cut].pts();
            let span_after = self.newest_end - cut_pts;
            let over_time = span_after >= self.max_duration;
            let over_bytes = self.bytes > self.max_bytes;
            if !(over_time || over_bytes || self.below_floor()) {
                break;
            }
            for _ in 0..cut {
                self.pop_front();
            }
            // Audio packets that were pushed after the cut keyframe but carry
            // earlier timestamps are now older than the oldest video; drop
            // them so the clip starts cleanly.
            self.drop_audio_before(cut_pts);
        }
        // Without a second keyframe we can't drop a GOP. Before any video
        // has arrived, bound audio-only buffering by time.
        if !self.packets.iter().any(|p| p.stream() == StreamId::Video) {
            let limit = self.newest_end - self.max_duration;
            while self.packets.front().is_some_and(|p| p.pts() < limit) {
                self.pop_front();
            }
        }
        // The floor is a hard limit: data below it is being overwritten.
        // Only a buffer holding less than one GOP gets here; drop entries
        // one by one, then up to the next keyframe so a clip still starts
        // on one.
        if self.below_floor() {
            while self.below_floor() {
                self.pop_front();
            }
            match self.packets.iter().position(|p| p.stream() == StreamId::Video && p.keyframe()) {
                Some(k) => {
                    let pts = self.packets[k].pts();
                    for _ in 0..k {
                        self.pop_front();
                    }
                    self.drop_audio_before(pts);
                }
                None => {
                    let before = self.bytes;
                    let mut removed = 0usize;
                    self.packets.retain(|p| {
                        let video = p.stream() == StreamId::Video;
                        if video {
                            removed += p.size();
                        }
                        !video
                    });
                    self.bytes = before - removed;
                }
            }
        }
    }

    fn second_keyframe_index(&self) -> Option<usize> {
        let mut seen_first = false;
        for (i, p) in self.packets.iter().enumerate() {
            if p.stream() == StreamId::Video && p.keyframe() {
                if seen_first {
                    return Some(i);
                }
                seen_first = true;
            }
        }
        None
    }

    /// Drops audio that ends at or before `pts`. Only the front of the
    /// ring can hold any: entries arrive in time order, give or take the
    /// audio's lag, so only the prefix up to the first entry more than
    /// `LATE_AUDIO_SPAN` past `pts` is examined, and only it is touched.
    /// This runs under the ring's lock on every GOP eviction.
    fn drop_audio_before(&mut self, pts: i64) {
        let is_old = |p: &E| matches!(p.stream(), StreamId::Audio(_)) && p.pts() + p.duration() <= pts;
        let limit = pts.saturating_add(LATE_AUDIO_SPAN);
        let end = self.packets.iter().position(|p| p.pts() > limit).unwrap_or(self.packets.len());
        if !self.packets.range(..end).any(is_old) {
            return;
        }
        let mut removed = 0usize;
        let kept: Vec<E> = self
            .packets
            .drain(..end)
            .filter(|p| {
                let old = is_old(p);
                if old {
                    removed += p.size();
                }
                !old
            })
            .collect();
        for p in kept.into_iter().rev() {
            self.packets.push_front(p);
        }
        self.bytes -= removed;
    }

    /// Entries for a clip covering (at least) the last `duration` HNS, starting
    /// on a video keyframe. Returns entries in arrival (decode) order.
    /// If less than `duration` is buffered, returns everything from the first
    /// keyframe.
    pub fn snapshot(&self, duration: i64) -> Vec<E> {
        self.snapshot_of(self.packets.len(), self.newest_end, duration)
    }

    /// Max of pts + duration over everything pushed (`i64::MIN` when
    /// nothing has been since the last `clear`).
    pub fn newest_end(&self) -> i64 {
        self.newest_end
    }

    /// The clip `snapshot(duration)` chose when the ring's newest end was
    /// `newest_end` and its next entry was to start at stream position
    /// `pos` (disk buffers), from the entries it still holds: only those
    /// whose payload starts before `pos`. Positions only grow in arrival
    /// order, so every entry pushed since then starts at or after `pos`,
    /// and those before it are a prefix of the ring. The start is chosen
    /// against `newest_end` as it was then; if that keyframe has been
    /// evicted since, the clip starts at the oldest keyframe left, as
    /// `snapshot` does when less is buffered.
    pub fn snapshot_before(&self, duration: i64, newest_end: i64, pos: u64) -> Vec<E> {
        let count = self.packets.partition_point(|p| p.pos() < pos);
        self.snapshot_of(count, newest_end, duration)
    }

    /// `snapshot` over the ring's first `count` entries, whose newest end
    /// is `newest_end`.
    fn snapshot_of(&self, count: usize, newest_end: i64, duration: i64) -> Vec<E> {
        if count == 0 {
            return Vec::new();
        }
        let packets = self.packets.range(..count);
        let want_start = newest_end.saturating_sub(duration);
        // Latest keyframe at or before want_start; else the earliest keyframe.
        let mut start: Option<(usize, i64)> = None;
        for (i, p) in packets.clone().enumerate() {
            if p.stream() == StreamId::Video && p.keyframe() {
                match start {
                    None => start = Some((i, p.pts())),
                    Some(_) if p.pts() <= want_start => start = Some((i, p.pts())),
                    Some(_) => break,
                }
            }
        }
        let Some((start_idx, start_pts)) = start else {
            return Vec::new();
        };
        let mut out = Vec::new();
        for (i, p) in packets.enumerate() {
            match p.stream() {
                StreamId::Video if i >= start_idx => out.push(p.clone()),
                // Audio is interleaved by arrival, not strictly by pts, so
                // select it by time instead of index. Keep a frame that
                // straddles the start; the muxer trims it with an edit list.
                StreamId::Audio(_) if p.pts() + p.duration() > start_pts => out.push(p.clone()),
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

    /// `secs` of 120 fps video with two audio tracks arriving `lag` HNS
    /// behind it, as live capture delivers them.
    fn fill_lagged(ring: &mut ReplayRing, secs: i64, gop: i64, lag: i64) {
        let mut a = 0i64;
        for i in 0..secs * 120 {
            ring.push(video(i, gop));
            while a * AAC + lag <= i * FRAME {
                ring.push(audio(0, a));
                ring.push(audio(2, a));
                a += 1;
            }
        }
    }

    #[test]
    fn late_audio_past_the_cut_is_dropped_and_the_rest_kept() {
        // Audio 300 ms behind: every eviction leaves audio older than the
        // new front keyframe just behind it, which must go.
        let lag = HNS_PER_SECOND * 3 / 10;
        let mut ring = ReplayRing::new(5 * HNS_PER_SECOND, usize::MAX);
        let mut evictions = 0;
        let mut front = 0;
        let mut a = 0i64;
        for i in 0..30 * 120 {
            ring.push(video(i, 120));
            while a * AAC + lag <= i * FRAME {
                ring.push(audio(0, a));
                ring.push(audio(2, a));
                a += 1;
            }
            let first = ring.packets.iter().find(|p| p.stream == StreamId::Video).unwrap().pts;
            if first != front {
                evictions += 1;
                front = first;
                assert!(ring.packets.front().unwrap().keyframe && ring.packets.front().unwrap().stream == StreamId::Video);
                // Nothing older than the cut is left, anywhere...
                assert!(ring.packets.iter().all(|p| p.pts + p.duration > first), "audio before the cut at {first}");
                // ...and everything newer is: each track's audio is a
                // contiguous run from the first frame ending after the cut.
                for track in [0u8, 2] {
                    let idx: Vec<i64> =
                        ring.packets.iter().filter(|p| p.stream == StreamId::Audio(track)).map(|p| p.pts / AAC).collect();
                    let want_first = (first / AAC..).find(|&k| k * AAC + AAC > first).unwrap();
                    assert_eq!(idx.first(), Some(&want_first));
                    assert!(idx.windows(2).all(|w| w[1] == w[0] + 1), "a gap in track {track}");
                }
            }
            assert_eq!(ring.bytes(), ring.packets.iter().map(|p| p.size()).sum::<usize>());
        }
        assert!(evictions >= 20, "{evictions}");
    }

    #[test]
    fn audio_far_past_the_cut_is_left_alone() {
        // Audio older than the cut but arriving more than LATE_AUDIO_SPAN
        // of video after it isn't looked for; nothing else is disturbed.
        let mut ring = ReplayRing::new(8 * HNS_PER_SECOND, usize::MAX);
        fill_lagged(&mut ring, 12, 120, 0);
        let first = ring.packets.front().unwrap().pts;
        assert!(ring.span() > LATE_AUDIO_SPAN + HNS_PER_SECOND);
        let stray = Packet { pts: first - 10 * AAC, ..audio(0, 0) };
        let count = ring.len();
        // Directly: push() would evict around it first.
        ring.packets.push_back(stray);
        ring.bytes += 100;
        ring.drop_audio_before(first);
        assert_eq!(ring.len(), count + 1);
        // Within the span it does go.
        let mut ring = ReplayRing::new(2 * HNS_PER_SECOND, usize::MAX);
        fill_lagged(&mut ring, 4, 120, HNS_PER_SECOND);
        let first = ring.packets.iter().find(|p| p.stream == StreamId::Video).unwrap().pts;
        assert!(ring.packets.iter().all(|p| p.pts + p.duration > first));
    }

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
        let ring: ReplayRing = ReplayRing::new(HNS_PER_SECOND, usize::MAX);
        assert!(ring.snapshot(HNS_PER_SECOND).is_empty());
    }

    /// An index entry that sits at a byte position, like the disk ring's.
    #[derive(Clone)]
    struct At(Packet, u64);

    impl RingEntry for At {
        fn stream(&self) -> StreamId {
            self.0.stream
        }
        fn pts(&self) -> i64 {
            self.0.pts
        }
        fn duration(&self) -> i64 {
            self.0.duration
        }
        fn keyframe(&self) -> bool {
            self.0.keyframe
        }
        fn size(&self) -> usize {
            self.0.size()
        }
        fn pos(&self) -> u64 {
            self.1
        }
    }

    #[test]
    fn floor_evicts_whole_gops() {
        let mut ring: ReplayRing<At> = ReplayRing::new(60 * HNS_PER_SECOND, usize::MAX);
        let mut pos = 0u64;
        for i in 0..600 {
            let p = video(i, 120);
            let n = p.size() as u64;
            ring.push(At(p, pos));
            pos += n;
        }
        assert_eq!(ring.len(), 600);
        // A floor inside the second GOP drops the first two GOPs whole.
        ring.set_floor(130 * 1000);
        let front = ring.packets.front().unwrap();
        assert!(front.keyframe() && front.pos() >= 130 * 1000, "front at {}", front.pos());
        assert_eq!(front.pts(), 240 * FRAME);
        assert_eq!(ring.bytes(), ring.len() * 1000);
        // Lowering it again does nothing.
        ring.set_floor(0);
        assert_eq!(ring.packets.front().unwrap().pts(), 240 * FRAME);
    }

    #[test]
    fn floor_inside_the_only_gop_trims_to_a_keyframe() {
        let mut ring: ReplayRing<At> = ReplayRing::new(60 * HNS_PER_SECOND, usize::MAX);
        let mut pos = 0u64;
        for i in 0..200 {
            let p = video(i, 120);
            let n = p.size() as u64;
            ring.push(At(p, pos));
            pos += n;
        }
        // Inside the last GOP: no second keyframe to cut at, and no keyframe
        // after the floor, so the partial GOP goes too rather than leave a
        // clip that can't start on a keyframe.
        ring.set_floor(150 * 1000);
        assert!(ring.packets.iter().all(|p| p.pos() >= 150 * 1000));
        assert!(ring.is_empty() && ring.bytes() == 0);
        assert!(ring.snapshot(HNS_PER_SECOND).is_empty());
        // The next keyframe starts a clean buffer.
        for i in 240..250 {
            ring.push(At(video(i, 120), pos));
            pos += 1000;
        }
        assert_eq!(ring.snapshot(HNS_PER_SECOND).len(), 10);
    }
}
