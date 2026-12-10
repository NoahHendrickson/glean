//! A small, non-fragmented MP4 writer for finished clips held in memory:
//! one HEVC or AV1 video track plus any number of AAC tracks. The whole clip is
//! known up front, so `moov` is written before `mdat` (fast start).
//! Tracks, timing and boxes come from `movie`, shared with `Mp4Recorder`;
//! this file only decides where each sample's bytes go.

use std::io::Write;

use anyhow::{Result, bail};

use super::movie::{
    MDAT_HEADER_LEN, PacketInfo, Track, VideoSamples, audio_track, ftyp_box, mdat_header, moov_box, video_track,
};
use crate::media::{AudioParams, Packet, StreamId, VideoParams};

/// Everything needed to write one clip.
pub struct Clip<'a> {
    pub video: &'a VideoParams,
    /// Audio tracks in file order: (track index used in `StreamId::Audio`, params).
    /// The first is the default-enabled track (the full mix).
    pub audio: &'a [(u8, AudioParams)],
    /// Packets as returned by `ReplayRing::snapshot`: video in decode order,
    /// audio in arrival order.
    pub packets: &'a [Packet],
}

pub fn write_mp4<W: Write>(mut out: W, clip: &Clip) -> Result<()> {
    let mut samples = VideoSamples::new(clip.video.codec)?;
    let video: Vec<&Packet> = clip.packets.iter().filter(|p| p.stream == StreamId::Video).collect();
    let Some(first) = video.first() else {
        bail!("clip has no video");
    };
    if !first.keyframe {
        bail!("clip must start on a video keyframe");
    }
    let clip_start = video.iter().map(|p| p.pts).min().expect("non-empty");

    // Payloads per track, paired by index with each track's samples.
    let mut payloads: Vec<Vec<&[u8]>> = Vec::new();
    let video_data: Vec<Vec<u8>> = video.iter().map(|p| samples.convert(&p.data)).collect::<Result<_>>()?;
    let infos: Vec<PacketInfo> =
        video.iter().zip(&video_data).map(|(p, d)| PacketInfo::new(p, d.len() as u32, 0)).collect();
    let mut tracks = vec![video_track(clip.video, &samples, &infos, clip_start)?];
    payloads.push(video_data.iter().map(Vec::as_slice).collect());

    for (i, (index, params)) in clip.audio.iter().enumerate() {
        let mut packets: Vec<&Packet> =
            clip.packets.iter().filter(|p| p.stream == StreamId::Audio(*index)).collect();
        packets.sort_by_key(|p| p.pts);
        let infos: Vec<PacketInfo> = packets.iter().map(|p| PacketInfo::new(p, p.size() as u32, 0)).collect();
        if let Some(track) = audio_track(i, params, &infos, clip_start)? {
            tracks.push(track);
            payloads.push(packets.iter().map(|p| &p.data[..]).collect());
        }
    }

    let ftyp = ftyp_box(clip.video.codec);
    let order = interleave(&tracks);
    // moov's size doesn't depend on offset values (co64 is fixed width), so
    // measure it with zeros, then fill in the real offsets.
    let moov_size = moov_box(&tracks).len() as u64;
    let mdat_start = ftyp.len() as u64 + moov_size;
    let mut pos = mdat_start + MDAT_HEADER_LEN;
    for &(t, s) in &order {
        let sample = &mut tracks[t].samples[s];
        sample.offset = pos;
        pos += sample.size as u64;
    }
    let moov = moov_box(&tracks);
    debug_assert_eq!(moov.len() as u64, moov_size);

    out.write_all(&ftyp)?;
    out.write_all(&moov)?;
    out.write_all(&mdat_header(pos - mdat_start))?;
    for &(t, s) in &order {
        out.write_all(payloads[t][s])?;
    }
    out.flush()?;
    Ok(())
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
