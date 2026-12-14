//! Reads a finished MP4's duration from `moov/mvhd`, cheaply: it seeks from
//! one top-level box header to the next and never reads `mdat`, so it costs
//! a few small reads even for an hours-long recording (which has `moov` at
//! the end, after `mdat`).

use std::fs::File;
use std::io::{BufReader, Read, Seek, SeekFrom};
use std::path::Path;
use std::time::Duration;

/// Gives up after this many top-level boxes; our files have three.
const MAX_TOP_LEVEL_BOXES: usize = 64;
/// Gives up after this many boxes inside `moov` before `mvhd` (which our
/// writers put first).
const MAX_MOOV_CHILDREN: usize = 64;

/// The movie duration of the MP4 at `path`. None if the file can't be read,
/// isn't an MP4, or is still being written (a recording in progress has no
/// `moov` yet and its `mdat` size is still zero).
pub fn mp4_duration(path: &Path) -> Option<Duration> {
    let file = File::open(path).ok()?;
    read_duration(&mut BufReader::with_capacity(256, file))
}

/// As `mp4_duration`, from any seekable reader.
pub fn read_duration<R: Read + Seek>(r: &mut R) -> Option<Duration> {
    let end = r.seek(SeekFrom::End(0)).ok()?;
    let mut pos = 0u64;
    for _ in 0..MAX_TOP_LEVEL_BOXES {
        let (kind, header, size) = box_header(r, pos, end)?;
        if &kind == b"moov" {
            return moov_duration(r, pos + header, pos + size);
        }
        pos += size;
        if pos >= end {
            return None;
        }
    }
    None
}

/// Reads the box header at `pos`: (type, header length, total size). The
/// size is checked to fit inside `limit`.
fn box_header<R: Read + Seek>(r: &mut R, pos: u64, limit: u64) -> Option<([u8; 4], u64, u64)> {
    r.seek(SeekFrom::Start(pos)).ok()?;
    let mut h = [0u8; 8];
    r.read_exact(&mut h).ok()?;
    let kind: [u8; 4] = h[4..8].try_into().ok()?;
    let (header, size) = match u32::from_be_bytes(h[..4].try_into().ok()?) {
        // Extends to the end of the file (or the enclosing box).
        0 => (8, limit - pos),
        1 => {
            let mut large = [0u8; 8];
            r.read_exact(&mut large).ok()?;
            (16, u64::from_be_bytes(large))
        }
        n => (8, n as u64),
    };
    // A size that doesn't cover its own header (an unpatched `mdat`) or runs
    // past the limit means the file is incomplete.
    (size >= header && pos.checked_add(size)? <= limit).then_some((kind, header, size))
}

fn moov_duration<R: Read + Seek>(r: &mut R, start: u64, end: u64) -> Option<Duration> {
    let mut pos = start;
    for _ in 0..MAX_MOOV_CHILDREN {
        if pos >= end {
            return None;
        }
        let (kind, header, size) = box_header(r, pos, end)?;
        if &kind == b"mvhd" {
            return mvhd_duration(r, size - header);
        }
        pos += size;
    }
    None
}

/// Parses an `mvhd` body; the reader sits just after the box header.
fn mvhd_duration<R: Read>(r: &mut R, body_len: u64) -> Option<Duration> {
    let mut version = [0u8; 4]; // version and flags
    r.read_exact(&mut version).ok()?;
    let (timescale, duration) = match version[0] {
        0 if body_len >= 4 + 16 => {
            let mut b = [0u8; 16]; // creation, modification, timescale, duration
            r.read_exact(&mut b).ok()?;
            let duration = u32::from_be_bytes(b[12..16].try_into().ok()?);
            // All ones means "unknown".
            (u32::from_be_bytes(b[8..12].try_into().ok()?), (duration != u32::MAX).then_some(duration as u64)?)
        }
        1 if body_len >= 4 + 28 => {
            let mut b = [0u8; 28]; // creation and modification (u64), timescale, duration (u64)
            r.read_exact(&mut b).ok()?;
            let duration = u64::from_be_bytes(b[20..28].try_into().ok()?);
            (u32::from_be_bytes(b[16..20].try_into().ok()?), (duration != u64::MAX).then_some(duration)?)
        }
        _ => return None,
    };
    if timescale == 0 {
        return None;
    }
    let ts = timescale as u128;
    let nanos = duration as u128 * 1_000_000_000 / ts;
    Some(Duration::from_nanos(u64::try_from(nanos).ok()?))
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;
    use std::sync::Arc;

    use super::*;
    use crate::media::{AudioParams, HNS_PER_SECOND, Packet, StreamId, VideoCodec, VideoParams};
    use crate::mux::{Clip, MovieTimes, Mp4Recorder, SampleConverter, write_mp4};

    /// Real HEVC parameter sets (x265, 64x64), so the writers can build
    /// `hvcC`. The slices are placeholders: nothing here decodes them.
    const VPS: &[u8] = &[
        0x40, 0x01, 0x0c, 0x01, 0xff, 0xff, 0x01, 0x60, 0x00, 0x00, 0x03, 0x00, 0x90, 0x00, 0x00, 0x03, 0x00, 0x00, 0x03,
        0x00, 0x1e, 0x95, 0x98, 0x09,
    ];
    const SPS: &[u8] = &[
        0x42, 0x01, 0x01, 0x01, 0x60, 0x00, 0x00, 0x03, 0x00, 0x90, 0x00, 0x00, 0x03, 0x00, 0x00, 0x03, 0x00, 0x1e, 0xa0,
        0x20, 0x81, 0x05, 0x96, 0x56, 0x69, 0x24, 0xca, 0xf0, 0x16, 0x80, 0x80, 0x00, 0x00, 0x03, 0x00, 0x80, 0x00, 0x00,
        0x0f, 0x04,
    ];
    const PPS: &[u8] = &[0x44, 0x01, 0xc1, 0x72, 0xb4, 0x22, 0x40];

    fn video_params() -> VideoParams {
        let config = crate::mux::CodecConfig::Hevc(crate::mux::hevc::ParamSets {
            vps: vec![VPS.to_vec()],
            sps: vec![SPS.to_vec()],
            pps: vec![PPS.to_vec()],
        });
        VideoParams { codec: VideoCodec::Hevc, width: 64, height: 64, fps: 30, config }
    }

    /// `seconds` of 30 fps video, a keyframe (with parameter sets) every
    /// second, converted to samples as the encoder does.
    fn packets(seconds: i64) -> Vec<Packet> {
        let frame = HNS_PER_SECOND / 30;
        let mut samples = SampleConverter::new(VideoCodec::Hevc).unwrap();
        (0..seconds * 30)
            .map(|i| {
                let key = i % 30 == 0;
                let mut au = Vec::new();
                if key {
                    for nal in [VPS, SPS, PPS] {
                        au.extend_from_slice(&[0, 0, 0, 1]);
                        au.extend_from_slice(nal);
                    }
                }
                // IDR_W_RADL or TRAIL_R slice header bytes, then filler.
                au.extend_from_slice(&[0, 0, 0, 1, if key { 0x26 } else { 0x02 }, 0x01, 0xaf, 0x11, 0x22]);
                Packet {
                    stream: StreamId::Video,
                    // An arbitrary capture clock: time zero is the first packet.
                    pts: 5 * HNS_PER_SECOND + i * frame,
                    duration: frame,
                    keyframe: key,
                    data: Arc::from(samples.convert(&au).unwrap()),
                }
            })
            .collect()
    }

    #[test]
    fn reads_write_mp4_duration() {
        let packets = packets(3);
        let mut out = Cursor::new(Vec::new());
        let audio: Vec<(u8, AudioParams)> = Vec::new();
        let times = MovieTimes::at(std::time::UNIX_EPOCH);
        write_mp4(&mut out, &Clip { video: &video_params(), audio: &audio, packets: &packets, times }).unwrap();
        let d = read_duration(&mut Cursor::new(out.into_inner())).unwrap();
        assert_eq!(d, Duration::from_secs(3));
    }

    #[test]
    fn reads_recorder_duration_with_moov_last() {
        let mut rec = Mp4Recorder::new(Cursor::new(Vec::new()), video_params(), Vec::new()).unwrap();
        for p in packets(4) {
            rec.push(&p).unwrap();
        }
        let bytes = rec.finish(MovieTimes::at(std::time::UNIX_EPOCH)).unwrap().into_inner();
        assert_eq!(&bytes[4..8], b"ftyp");
        let d = read_duration(&mut Cursor::new(bytes)).unwrap();
        assert_eq!(d, Duration::from_secs(4));
    }

    #[test]
    fn unfinished_recording_has_no_duration() {
        // What is on disk mid-recording: ftyp, then an mdat whose size is
        // still the zero placeholder.
        let mut partial = Vec::new();
        partial.extend_from_slice(&[0, 0, 0, 16]);
        partial.extend_from_slice(b"ftypisom");
        partial.extend_from_slice(&[0, 0, 0, 0]);
        partial.extend_from_slice(&[0, 0, 0, 1]);
        partial.extend_from_slice(b"mdat");
        partial.extend_from_slice(&0u64.to_be_bytes());
        partial.extend_from_slice(&[0xAB; 500]);
        assert_eq!(read_duration(&mut Cursor::new(partial)), None);
        assert_eq!(read_duration(&mut Cursor::new(b"not an mp4".to_vec())), None);
        assert_eq!(read_duration(&mut Cursor::new(Vec::new())), None);
    }

    #[test]
    fn reads_version_0_mvhd() {
        let mut mvhd = Vec::new();
        mvhd.extend_from_slice(&[0, 0, 0, 0]); // version 0, flags
        mvhd.extend_from_slice(&[0; 8]); // creation, modification
        mvhd.extend_from_slice(&600u32.to_be_bytes());
        mvhd.extend_from_slice(&(600u32 * 75 + 300).to_be_bytes()); // 75.5 s
        mvhd.extend_from_slice(&[0; 80]);
        let mut file = Vec::new();
        file.extend_from_slice(&16u32.to_be_bytes());
        file.extend_from_slice(b"ftypqt  ");
        file.extend_from_slice(&[0; 4]);
        file.extend_from_slice(&(8 + 8 + mvhd.len() as u32).to_be_bytes());
        file.extend_from_slice(b"moov");
        file.extend_from_slice(&(8 + mvhd.len() as u32).to_be_bytes());
        file.extend_from_slice(b"mvhd");
        file.extend_from_slice(&mvhd);
        assert_eq!(read_duration(&mut Cursor::new(file)), Some(Duration::from_millis(75_500)));
    }
}
