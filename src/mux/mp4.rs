//! A small, non-fragmented MP4 writer for finished clips: one AV1, HEVC or H.264
//! video track plus any number of AAC tracks. The whole clip is known up
//! front, so `moov` is written before `mdat` (fast start).
//!
//! Packets are already MP4 samples (see `sample`), so every sample's size,
//! and therefore the whole layout, comes from the packet index alone. The
//! payloads are then streamed into `mdat` one at a time from wherever they
//! live (`write_mp4_from`): the clip is never held in memory twice, and a
//! clip from the SSD buffer is never held in memory at all.
//!
//! Tracks, timing and boxes come from `movie`, shared with `Mp4Recorder`;
//! this file only decides where each sample's bytes go.

use std::io::Write;

use anyhow::{Context, Result, bail, ensure};

use super::movie::{
    MDAT_HEADER_LEN, MovieTimes, PacketInfo, Track, audio_track, drop_hidden_video_tail, ftyp_box, mdat_header,
    moov_box, presented_video, video_track,
};
use crate::media::{AudioParams, HNS_PER_SECOND, Packet, StreamId, VideoParams};
use crate::ring::RingEntry;

/// Everything needed to write one clip held in memory.
pub struct Clip<'a> {
    pub video: &'a VideoParams,
    /// Audio tracks in file order: (track index used in `StreamId::Audio`, params).
    /// The first is the default-enabled track (the full mix).
    pub audio: &'a [(u8, AudioParams)],
    /// Packets as returned by `ReplayRing::snapshot`: video in decode order,
    /// audio in arrival order.
    pub packets: &'a [Packet],
    /// When the clip was saved.
    pub times: MovieTimes,
}

/// Writes a clip whose payloads are in memory, straight from the packets'
/// shared buffers (nothing is copied).
pub fn write_mp4<W: Write>(mut out: W, clip: &Clip) -> Result<()> {
    write_mp4_from(&mut out, clip.video, clip.audio, clip.packets, clip.times, |p, w| Ok(w.write_all(&p.data)?))
}

/// Writes a clip from its packet index: `entries` as returned by
/// `ReplayRing::snapshot` (video in decode order, audio in arrival order),
/// each `size()` the exact length of its sample. `payload` writes one
/// entry's bytes; it is called once per sample, in `mdat` order (samples of
/// every track interleaved by decode time), after `ftyp` and `moov` are
/// out. Its errors end the write unchanged, so a caller can tell its own
/// apart (see `replay::write_clip`). Video samples that would only be
/// hidden after the audio's end are left out when that is safe (see
/// `drop_hidden_video_tail`); `payload` is then never called for them.
/// `times` go into `mvhd`, `tkhd` and `mdhd`.
pub fn write_mp4_from<W: Write, E: RingEntry>(
    out: &mut W,
    video_params: &VideoParams,
    audio: &[(u8, AudioParams)],
    entries: &[E],
    times: MovieTimes,
    mut payload: impl FnMut(&E, &mut dyn Write) -> Result<()>,
) -> Result<()> {
    let ClipTracks { mut tracks, sources, .. } = clip_tracks(video_params, audio, entries)?;
    drop_hidden_video_tail(&mut tracks);

    let ftyp = ftyp_box(video_params.codec);
    let order = interleave(&tracks);
    // moov's size doesn't depend on offset values (co64 is fixed width), so
    // measure it with zeros, then fill in the real offsets.
    let moov_size = moov_box(&tracks, times).len() as u64;
    let mdat_start = ftyp.len() as u64 + moov_size;
    let mut pos = mdat_start + MDAT_HEADER_LEN;
    for &(t, s) in &order {
        let sample = &mut tracks[t].samples[s];
        sample.offset = pos;
        pos += sample.size as u64;
    }
    let moov = moov_box(&tracks, times);
    debug_assert_eq!(moov.len() as u64, moov_size);

    out.write_all(&ftyp)?;
    out.write_all(&moov)?;
    out.write_all(&mdat_header(pos - mdat_start))?;
    let mut counted = Counted { inner: out, written: 0 };
    for &(t, s) in &order {
        let entry = sources[t][s];
        let before = counted.written;
        payload(entry, &mut counted)?;
        // The layout above trusted the index's sizes; a payload of any
        // other length would misplace every later sample.
        let wrote = counted.written - before;
        ensure!(wrote == entry.size() as u64, "a sample's payload was {wrote} bytes, not {}", entry.size());
    }
    out.flush()?;
    Ok(())
}

/// Where the file `write_mp4_from` makes of `entries` stops showing video,
/// in tick time: where its video edit ends, exactly as the file says it
/// (in whole ms from its first frame). That is the end of the audio when
/// it trails the video by at most a second, else the end of the video
/// (see `movie::presented_durations`).
pub fn presented_video_end<E: RingEntry>(
    video_params: &VideoParams,
    audio: &[(u8, AudioParams)],
    entries: &[E],
) -> Result<i64> {
    let ClipTracks { tracks, start, .. } = clip_tracks(video_params, audio, entries)?;
    let ms = presented_video(&tracks).context("clip has no video")?;
    Ok(start + ms as i64 * (HNS_PER_SECOND / 1000))
}

/// A clip's tracks, video first.
struct ClipTracks<'e, E> {
    tracks: Vec<Track>,
    /// Each track's entries, paired by index with its samples.
    sources: Vec<Vec<&'e E>>,
    /// The clip's start: its first frame's pts.
    start: i64,
}

fn clip_tracks<'e, E: RingEntry>(
    video_params: &VideoParams,
    audio: &[(u8, AudioParams)],
    entries: &'e [E],
) -> Result<ClipTracks<'e, E>> {
    let video: Vec<&E> = entries.iter().filter(|p| p.stream() == StreamId::Video).collect();
    let Some(first) = video.first() else {
        bail!("clip has no video");
    };
    if !first.keyframe() {
        bail!("clip must start on a video keyframe");
    }
    let clip_start = video.iter().map(|p| p.pts()).min().expect("non-empty");

    let mut sources: Vec<Vec<&E>> = Vec::new();
    let infos: Vec<PacketInfo> = video.iter().map(|p| info(*p)).collect::<Result<_>>()?;
    let mut tracks = vec![video_track(video_params, &infos, clip_start)?];
    sources.push(video);

    for (i, (index, params)) in audio.iter().enumerate() {
        let mut packets: Vec<&E> = entries.iter().filter(|p| p.stream() == StreamId::Audio(*index)).collect();
        packets.sort_by_key(|p| p.pts());
        let infos: Vec<PacketInfo> = packets.iter().map(|p| info(*p)).collect::<Result<_>>()?;
        if let Some(track) = audio_track(i, params, &infos, clip_start)? {
            tracks.push(track);
            sources.push(packets);
        }
    }
    Ok(ClipTracks { tracks, sources, start: clip_start })
}

fn info(e: &impl RingEntry) -> Result<PacketInfo> {
    let size = u32::try_from(e.size()).context("sample larger than 4 GiB")?;
    Ok(PacketInfo::new(e, size, 0))
}

/// Counts the bytes written through it.
struct Counted<'a, W: Write> {
    inner: &'a mut W,
    written: u64,
}

impl<W: Write> Write for Counted<'_, W> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        let n = self.inner.write(buf)?;
        self.written += n as u64;
        Ok(n)
    }

    fn write_all(&mut self, buf: &[u8]) -> std::io::Result<()> {
        self.inner.write_all(buf)?;
        self.written += buf.len() as u64;
        Ok(())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.inner.flush()
    }
}

/// The mdat layout: samples of every track interleaved by decode time, so a
/// player reading front to back never seeks far. Returns (track, sample).
fn interleave(tracks: &[Track]) -> Vec<(usize, usize)> {
    let mut order: Vec<(u64, usize, usize)> = Vec::new();
    for (t, track) in tracks.iter().enumerate() {
        for (s, sample) in track.samples.iter().enumerate() {
            order.push((track.dts_micros(sample), t, s));
        }
    }
    order.sort();
    order.into_iter().map(|(_, t, s)| (t, s)).collect()
}
