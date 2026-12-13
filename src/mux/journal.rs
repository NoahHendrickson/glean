//! The recording journal: a small sidecar file that makes a recording cut
//! short by a crash, power cut or full disk playable again.
//!
//! `Mp4Recorder` writes `moov` (the sample tables a player needs) only when
//! a recording finishes, so a `.mp4.part` left by a crash has the samples
//! but no tables. While recording, the recorder also appends each sample's
//! table entry to the journal, about once a second and always after the
//! sample bytes themselves have been written. At the next start,
//! `recover_recording` rebuilds `moov` from the journal for every sample
//! that reached the file, and the file plays up to that point.
//!
//! Layout: `RWJ1`, a little-endian u32 length, a JSON header (the stream
//! parameters and where `mdat` starts), then fixed 30-byte records.

use std::io::{Read, Seek, SeekFrom, Write};
use std::time::Duration;

use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};

use super::movie::{MDAT_HEADER_LEN, MovieTimes, PacketInfo, movie_duration};
use super::stream::{build_tracks, write_tail};
use crate::media::{AudioParams, VideoParams};

const MAGIC: &[u8; 4] = b"RWJ1";
/// track (u8), sync (u8), pts (i64), duration (i64), size (u32), offset (u64).
pub(super) const RECORD_LEN: usize = 30;
/// The `track` byte of a video sample; audio track `n` is `n + 1`.
pub(super) const VIDEO_TRACK: u8 = 0;

#[derive(Serialize, Deserialize)]
pub(super) struct Header {
    pub video: VideoParams,
    pub audio: Vec<(u8, AudioParams)>,
    /// Where the `mdat` box starts in the recording.
    pub mdat_start: u64,
}

/// The journal's opening bytes.
pub(super) fn header_bytes(header: &Header) -> Result<Vec<u8>> {
    let json = serde_json::to_vec(header)?;
    let mut out = Vec::with_capacity(8 + json.len());
    out.extend_from_slice(MAGIC);
    out.extend_from_slice(&u32::try_from(json.len())?.to_le_bytes());
    out.extend_from_slice(&json);
    Ok(out)
}

/// Appends one sample's record.
pub(super) fn push_record(out: &mut Vec<u8>, track: u8, info: &PacketInfo) {
    out.push(track);
    out.push(info.sync as u8);
    out.extend_from_slice(&info.pts.to_le_bytes());
    out.extend_from_slice(&info.duration.to_le_bytes());
    out.extend_from_slice(&info.size.to_le_bytes());
    out.extend_from_slice(&info.offset.to_le_bytes());
}

fn parse_record(r: &[u8; RECORD_LEN]) -> (u8, PacketInfo) {
    let i64_at = |at: usize| i64::from_le_bytes(r[at..at + 8].try_into().expect("8 bytes"));
    let info = PacketInfo {
        sync: r[1] != 0,
        pts: i64_at(2),
        duration: i64_at(10),
        size: u32::from_le_bytes(r[18..22].try_into().expect("4 bytes")),
        offset: u64::from_le_bytes(r[22..30].try_into().expect("8 bytes")),
    };
    (r[0], info)
}

/// Makes a recording cut short playable: keeps every sample its journal
/// lists that is entirely in the file, drops anything after the last of
/// them, and writes `moov` and the `mdat` size as `finish` would have.
/// Video is in decode order, so any prefix of it decodes.
///
/// `times` go into `mvhd`, `tkhd` and `mdhd`. The journal records sample
/// times on the capture clock only, so the caller supplies them (see
/// `platform::recording`, which uses the file's own creation and last-write
/// times: when the recording started and when it was cut short).
///
/// Returns `None` if no video reached the file (there is nothing worth
/// keeping). Otherwise the caller must cut the file to `Recovered::len`:
/// bytes from a sample that was only partly written can follow `moov`.
pub fn recover_recording<F: Read + Write + Seek>(
    file: &mut F,
    journal: &[u8],
    times: MovieTimes,
) -> Result<Option<Recovered>> {
    ensure!(journal.len() >= 8 && &journal[..4] == MAGIC, "not a recording journal");
    let header_len = u32::from_le_bytes(journal[4..8].try_into().expect("4 bytes")) as usize;
    let records_at = 8usize.checked_add(header_len).filter(|&e| e <= journal.len()).context("journal header cut short")?;
    let header: Header = serde_json::from_slice(&journal[8..records_at]).context("reading the journal header")?;

    let file_len = file.seek(SeekFrom::End(0))?;
    let data_start = header.mdat_start + MDAT_HEADER_LEN;
    if file_len <= data_start {
        // Stopped before the first sample reached the file.
        return Ok(None);
    }

    let mut video = Vec::new();
    let mut audio = vec![Vec::new(); header.audio.len()];
    let mut data_end = data_start;
    // A trailing partial record (the journal was cut mid-write) is ignored.
    for r in journal[records_at..].as_chunks::<RECORD_LEN>().0 {
        let (track, info) = parse_record(r);
        let end = info.offset.checked_add(info.size as u64).context("bad sample offset")?;
        // Samples are written in order, so the first one missing from the
        // file ends what can be kept.
        if info.offset < data_end || end > file_len {
            break;
        }
        data_end = end;
        match track {
            VIDEO_TRACK => video.push(info),
            n => match audio.get_mut(n as usize - 1) {
                Some(list) => list.push(info),
                None => bail!("the journal names audio track {n}, which the recording doesn't have"),
            },
        }
    }
    if video.is_empty() {
        return Ok(None);
    }
    let tracks = build_tracks(&header.video, &video, &header.audio, &mut audio)?;
    let len = write_tail(file, header.mdat_start, data_end, &tracks, times)?;
    // What the rebuilt file plays, as its `mvhd` says: the video is cut to
    // the audio's end, so this can be shorter than the video journaled.
    let duration = Duration::from_millis(movie_duration(&tracks));
    Ok(Some(Recovered { duration, len }))
}

/// What `recover_recording` kept.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Recovered {
    /// The rebuilt file's length, as players show it (its `mvhd` duration).
    pub duration: Duration,
    /// Where the rebuilt file ends.
    pub len: u64,
}
