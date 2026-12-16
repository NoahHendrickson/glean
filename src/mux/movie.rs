//! The parts of an MP4 movie that both writers share: per-sample tables,
//! the timing rules that turn packet timestamps into them, and the boxes
//! that describe them (`ftyp`, `moov`, the `mdat` header).
//!
//! Nothing here holds sample payloads. A writer decides where the bytes live
//! (in memory for `write_mp4`, already on disk for `Mp4Recorder`) and hands
//! over only each sample's size and file offset, so both writers produce the
//! same tracks, timing and metadata from the same packets.

use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, ensure};

use super::aac::audio_specific_config;
use super::av1::av1c_record;
use super::h264::avcc_record;
use super::hevc::hvcc_record;
use super::sample::CodecConfig;
use crate::media::{AudioParams, HNS_PER_SECOND, VideoCodec, VideoParams};
use crate::ring::RingEntry;

const MOVIE_TIMESCALE: u32 = 1000;

/// The most video, in movie units (ms), that may be cut from the end so
/// it ends with the audio. Live audio runs ~150-250 ms behind the video;
/// a bigger gap means the audio stalled, and then the video is kept whole.
const MAX_END_TRIM: u64 = 1000;

/// Seconds from 1904-01-01 (the MP4 epoch) to 1970-01-01 (the Unix epoch),
/// both UTC: 66 years, 17 of them leap years.
const MP4_EPOCH_OFFSET: u64 = (66 * 365 + 17) * 86_400;

/// When a movie was made, for the `creation_time` and `modification_time`
/// of `mvhd` and every track's `tkhd` and `mdhd`. The writers take it from
/// their caller and never read the clock, so the same packets and times
/// always give the same bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MovieTimes {
    pub created: SystemTime,
    pub modified: SystemTime,
}

impl MovieTimes {
    /// Made and last changed at `t`, as a clip is when it is saved.
    pub const fn at(t: SystemTime) -> Self {
        Self { created: t, modified: t }
    }
}

/// Whole seconds since 1904-01-01 UTC, as the version 1 boxes store them.
fn mp4_seconds(t: SystemTime) -> u64 {
    match t.duration_since(UNIX_EPOCH) {
        Ok(since) => MP4_EPOCH_OFFSET + since.as_secs(),
        Err(e) => MP4_EPOCH_OFFSET.saturating_sub(e.duration().as_secs()),
    }
}

/// Size of the `mdat` header: always the 64-bit largesize form, so a clip
/// or recording of any length gets the same layout.
pub(super) const MDAT_HEADER_LEN: u64 = 16;

/// What a writer keeps of each packet: its own timestamps and where its
/// sample bytes are. Never the bytes themselves, so an hours-long recording
/// costs a few dozen bytes per sample.
#[derive(Clone, Copy, Debug)]
pub(super) struct PacketInfo {
    /// Presentation time and duration, HNS.
    pub pts: i64,
    pub duration: i64,
    pub sync: bool,
    /// Sample size in bytes: the packet's length, since packets are
    /// already MP4 samples (see `sample::SampleConverter`).
    pub size: u32,
    /// Absolute file offset. `write_mp4` passes 0 and fills it in after layout.
    pub offset: u64,
}

impl PacketInfo {
    pub fn new(packet: &impl RingEntry, size: u32, offset: u64) -> Self {
        Self { pts: packet.pts(), duration: packet.duration(), sync: packet.keyframe(), size, offset }
    }
}

/// `colr` (nclx) values: (primaries, transfer, matrix, full range).
type Colour = (u16, u16, u16, bool);

/// What NVENC is configured to write: BT.709, limited range.
const BT709_LIMITED: Colour = (1, 1, 1, false);

pub(super) struct Sample {
    pub size: u32,
    pub offset: u64,
    /// Decode time and composition offset, in track timescale units.
    dts: u64,
    cts_offset: u32,
    duration: u32,
    sync: bool,
}

pub(super) struct Track {
    id: u32,
    timescale: u32,
    /// Samples in the same order as the `PacketInfo`s the track was built
    /// from, so a writer can pair them with its own payloads by index.
    pub samples: Vec<Sample>,
    /// Edit list: (empty lead-in in movie units, media start in track units).
    lead_in: u64,
    media_start: u64,
    kind: TrackKind,
    name: String,
}

enum TrackKind {
    Video { width: u32, height: u32, entry: VideoEntry, colour: Colour },
    Audio { sample_rate: u32, channels: u16, asc: [u8; 2] },
}

impl Track {
    /// Decode time of a sample in microseconds, for interleaving samples of
    /// different tracks by time.
    pub fn dts_micros(&self, sample: &Sample) -> u64 {
        rescale(sample.dts, self.timescale as u64, 1_000_000)
    }

    fn media_duration(&self) -> u64 {
        self.samples.last().map_or(0, |s| s.dts + s.duration as u64)
    }

    /// Presented duration (after trimming media_start), in movie units.
    /// Measured on the composition timeline: with B-frames the last frame
    /// presented is not the last one decoded.
    fn presented_duration(&self) -> u64 {
        let comp_end = self
            .samples
            .iter()
            .map(|s| s.dts + s.cts_offset as u64 + s.duration as u64)
            .max()
            .unwrap_or(0);
        let media = comp_end.saturating_sub(self.media_start);
        rescale(media, self.timescale as u64, MOVIE_TIMESCALE as u64)
    }
}

enum VideoEntry {
    Hevc { hvcc: Vec<u8> },
    Av1 { av1c: Vec<u8> },
    Avc { avcc: Vec<u8> },
}

fn rescale(v: u64, from: u64, to: u64) -> u64 {
    ((v as u128 * to as u128 + from as u128 / 2) / from as u128) as u64
}

fn hns_to(v: i64, timescale: u32) -> i64 {
    let ts = timescale as i128;
    let v = v as i128;
    // Round to nearest, symmetric for negatives.
    let n = v * ts;
    let d = HNS_PER_SECOND as i128;
    (if n >= 0 { (n + d / 2) / d } else { (n - d / 2) / d }) as i64
}

/// What the sample entry says about the video, from its codec config.
pub(super) struct VideoInfo {
    entry: VideoEntry,
    /// The picture size from the HEVC or H.264 SPS, if it says (0 if not).
    sps_size: Option<(u32, u32)>,
    colour: Colour,
}

/// The sample entry's codec record (`hvcC`, `avcC` or `av1C`) and colour for
/// `params`. Fails if the config is for another codec or can't be read.
pub(super) fn video_info(params: &VideoParams) -> Result<VideoInfo> {
    ensure!(
        params.config.codec() == params.codec,
        "the video is {} but its codec configuration is {}",
        params.codec.label(),
        params.config.codec().label()
    );
    Ok(match &params.config {
        CodecConfig::Hevc(param_sets) => {
            let (hvcc, sps) = hvcc_record(param_sets).context("building hvcC")?;
            VideoInfo { entry: VideoEntry::Hevc { hvcc }, sps_size: Some((sps.width, sps.height)), colour: BT709_LIMITED }
        }
        CodecConfig::Av1 { seq_obu } => {
            let (av1c, sh) = av1c_record(seq_obu).context("building av1C")?;
            let colour = match sh.color_description {
                Some((p, t, m)) => (p as u16, t as u16, m as u16, sh.full_range),
                None => BT709_LIMITED,
            };
            VideoInfo { entry: VideoEntry::Av1 { av1c }, sps_size: None, colour }
        }
        CodecConfig::H264(param_sets) => {
            let (avcc, sps) = avcc_record(param_sets).context("building avcC")?;
            VideoInfo { entry: VideoEntry::Avc { avcc }, sps_size: Some((sps.width, sps.height)), colour: BT709_LIMITED }
        }
    })
}

/// The video track (always track 1). `packets` are in decode order and
/// non-empty. `clip_start` is the earliest video pts, which becomes time
/// zero.
///
/// AV1 needs no special timing: its packets are temporal units, each with
/// one shown frame in presentation order, so pts never goes backwards and
/// the composition offsets below all come out zero (no `ctts`).
pub(super) fn video_track(params: &VideoParams, packets: &[PacketInfo], clip_start: i64) -> Result<Track> {
    // A timescale of fps * 1000 represents the nominal frame duration
    // exactly and keeps rounding error tiny for variable frame timing.
    let timescale = params.fps.max(1) * 1000;
    let VideoInfo { entry, sps_size, colour } = video_info(params)?;
    let (width, height) = match sps_size {
        Some((w, h)) => (if w > 0 { w } else { params.width }, if h > 0 { h } else { params.height }),
        // The AV1 sequence header only has the maximum coded size, which
        // can be padded; the encoder's own size is the picture's.
        None => (params.width, params.height),
    };

    // Decode order is packet order. Decode timestamps are the sorted
    // presentation timestamps (so they are monotonic and match the frame
    // cadence); composition offsets are pts - dts, made non-negative by a
    // shift that the edit list then removes.
    let pts: Vec<i64> = packets.iter().map(|p| hns_to(p.pts - clip_start, timescale)).collect();
    let mut sorted = pts.clone();
    sorted.sort_unstable();
    let shift = sorted.iter().zip(&pts).map(|(s, p)| s - p).max().unwrap_or(0).max(0);

    let nominal = hns_to(packets[0].duration.max(1), timescale).max(1);
    let mut samples = Vec::with_capacity(packets.len());
    for (i, packet) in packets.iter().enumerate() {
        let dts = sorted[i];
        let next = sorted.get(i + 1).copied().unwrap_or(dts + nominal);
        let duration = (next - dts).max(1);
        let cts_offset = pts[i] + shift - dts;
        debug_assert!(cts_offset >= 0);
        samples.push(Sample {
            size: packet.size,
            offset: packet.offset,
            dts: dts as u64,
            cts_offset: cts_offset as u32,
            duration: duration as u32,
            sync: packet.sync,
        });
    }

    Ok(Track {
        id: 1,
        timescale,
        samples,
        lead_in: 0,
        media_start: shift as u64,
        kind: TrackKind::Video { width, height, entry, colour },
        name: "Video".into(),
    })
}

/// An AAC track, or `None` if it has no packets (the track is skipped).
/// `position` is the track's index in the writer's audio list; ids follow
/// it, so a skipped track leaves a gap rather than renumbering the rest.
/// `packets` must be sorted by pts: callers sort them themselves so that
/// their payloads stay paired with the samples by index.
pub(super) fn audio_track(
    position: usize,
    params: &AudioParams,
    packets: &[PacketInfo],
    clip_start: i64,
) -> Result<Option<Track>> {
    if packets.is_empty() {
        return Ok(None);
    }
    debug_assert!(packets.is_sorted_by_key(|p| p.pts), "audio must be sorted by pts");
    let timescale = params.sample_rate;
    let asc = audio_specific_config(params.sample_rate, params.channels)?;
    let starts: Vec<i64> = packets.iter().map(|p| hns_to(p.pts - clip_start, timescale)).collect();
    let first = starts[0];
    let mut samples = Vec::with_capacity(packets.len());
    for (i, packet) in packets.iter().enumerate() {
        let dts = starts[i] - first;
        let nominal = hns_to(packet.duration, timescale).max(1);
        let duration = match starts.get(i + 1) {
            Some(next) => (next - starts[i]).max(1),
            None => nominal,
        };
        samples.push(Sample {
            size: packet.size,
            offset: packet.offset,
            dts: dts as u64,
            cts_offset: 0,
            duration: duration as u32,
            sync: true,
        });
    }
    // Audio that starts after the video gets an empty lead-in; audio that
    // starts before it (a frame straddling the clip start) is trimmed.
    let (lead_in, media_start) = if first >= 0 {
        (rescale(first as u64, timescale as u64, MOVIE_TIMESCALE as u64), 0)
    } else {
        (0, (-first) as u64)
    };
    Ok(Some(Track {
        id: position as u32 + 2,
        timescale,
        samples,
        lead_in,
        media_start,
        kind: TrackKind::Audio { sample_rate: params.sample_rate, channels: params.channels, asc },
        name: params.name.clone(),
    }))
}

// ---------------------------------------------------------------------------
// Box writing

struct Boxes {
    buf: Vec<u8>,
    open: Vec<usize>,
}

impl Boxes {
    fn new() -> Self {
        Self { buf: Vec::new(), open: Vec::new() }
    }
    fn begin(&mut self, fourcc: &[u8; 4]) {
        self.open.push(self.buf.len());
        self.buf.extend_from_slice(&[0, 0, 0, 0]);
        self.buf.extend_from_slice(fourcc);
    }
    fn begin_full(&mut self, fourcc: &[u8; 4], version: u8, flags: u32) {
        self.begin(fourcc);
        self.u32(((version as u32) << 24) | (flags & 0x00FF_FFFF));
    }
    fn end(&mut self) {
        let start = self.open.pop().expect("unbalanced box");
        let size = (self.buf.len() - start) as u32;
        self.buf[start..start + 4].copy_from_slice(&size.to_be_bytes());
    }
    fn u8(&mut self, v: u8) {
        self.buf.push(v);
    }
    fn u16(&mut self, v: u16) {
        self.buf.extend_from_slice(&v.to_be_bytes());
    }
    fn u32(&mut self, v: u32) {
        self.buf.extend_from_slice(&v.to_be_bytes());
    }
    fn u64(&mut self, v: u64) {
        self.buf.extend_from_slice(&v.to_be_bytes());
    }
    fn bytes(&mut self, v: &[u8]) {
        self.buf.extend_from_slice(v);
    }
    fn zeros(&mut self, n: usize) {
        self.buf.resize(self.buf.len() + n, 0);
    }
    fn matrix(&mut self) {
        for v in [0x0001_0000u32, 0, 0, 0, 0x0001_0000, 0, 0, 0, 0x4000_0000] {
            self.u32(v);
        }
    }
    fn finish(self) -> Vec<u8> {
        assert!(self.open.is_empty(), "unclosed box");
        self.buf
    }
}

pub(super) fn ftyp_box(codec: VideoCodec) -> Vec<u8> {
    let mut b = Boxes::new();
    b.begin(b"ftyp");
    b.bytes(b"isom");
    b.u32(0x200);
    for brand in [b"isom", b"iso2", b"iso6", b"mp41"] {
        b.bytes(brand);
    }
    match codec {
        VideoCodec::Av1 => b.bytes(b"av01"), // the AV1 ISOBMFF binding's brand
        VideoCodec::H264 => b.bytes(b"avc1"), // as FFmpeg and most MP4 writers mark H.264
        VideoCodec::Hevc => {}
    }
    b.end();
    b.finish()
}

/// The `mdat` header for a box of `size` bytes in total (header included).
pub(super) fn mdat_header(size: u64) -> [u8; MDAT_HEADER_LEN as usize] {
    let mut h = [0u8; MDAT_HEADER_LEN as usize];
    h[..4].copy_from_slice(&1u32.to_be_bytes()); // size 1: largesize follows
    h[4..8].copy_from_slice(b"mdat");
    h[8..].copy_from_slice(&size.to_be_bytes());
    h
}

/// The whole `moov` box. Its size depends only on the sample count, never on
/// the offset values (`co64` is fixed width), which `write_mp4` relies on to
/// measure it before laying out `mdat`.
pub(super) fn moov_box(tracks: &[Track], times: MovieTimes) -> Vec<u8> {
    let presented = presented_durations(tracks);
    let created = mp4_seconds(times.created);
    let modified = mp4_seconds(times.modified);
    let duration = movie_duration_of(tracks, &presented);
    let mut b = Boxes::new();
    b.begin(b"moov");

    b.begin_full(b"mvhd", 1, 0);
    b.u64(created);
    b.u64(modified);
    b.u32(MOVIE_TIMESCALE);
    b.u64(duration);
    b.u32(0x0001_0000); // rate 1.0
    b.u16(0x0100); // volume 1.0
    b.zeros(10);
    b.matrix();
    b.zeros(24);
    b.u32(tracks.iter().map(|t| t.id).max().unwrap_or(0) + 1); // next_track_ID: above every id in use
    b.end();

    let mut first_audio = true;
    for (track, &presented) in tracks.iter().zip(&presented) {
        let is_audio = matches!(track.kind, TrackKind::Audio { .. });
        // Only the first audio track (the full mix) is enabled by default;
        // the others share its alternate group, so ordinary players play
        // the mix while editors still import every track.
        let enabled = !is_audio || first_audio;
        trak_box(&mut b, track, enabled, presented, (created, modified));
        if is_audio {
            first_audio = false;
        }
    }

    b.end();
    b.finish()
}

/// The movie's duration in ms, as `mvhd` says it: the latest end of any
/// track's edit list, so what players show as the file's length.
pub(super) fn movie_duration(tracks: &[Track]) -> u64 {
    movie_duration_of(tracks, &presented_durations(tracks))
}

fn movie_duration_of(tracks: &[Track], presented: &[u64]) -> u64 {
    tracks.iter().zip(presented).map(|(t, p)| t.lead_in + p).max().unwrap_or(0)
}

/// Each track's presented duration in movie units, as its edit list says.
///
/// Audio runs ~150 ms behind video when it's captured, so the newest audio
/// in a clip or recording ends a little before the newest video, and the
/// file would end with a moment of silent picture. When there is audio,
/// the video's edit ends where the last audio sample ends instead (to the
/// millisecond: the frame under the cut is shown only up to it). With
/// B-frames every video sample stays in the file, as frames past the cut
/// can be references for frames before it, and players simply stop
/// presenting at the cut; without them `drop_hidden_video_tail` leaves the
/// samples past the cut out first, and the edit is the same.
fn presented_durations(tracks: &[Track]) -> Vec<u64> {
    let is_audio = |t: &Track| matches!(t.kind, TrackKind::Audio { .. });
    let audio_end = tracks.iter().filter(|t| is_audio(t)).map(|t| t.lead_in + t.presented_duration()).max();
    tracks
        .iter()
        .map(|t| {
            let full = t.presented_duration();
            match audio_end {
                Some(end) if !is_audio(t) => {
                    let video_end = t.lead_in + full;
                    if end < video_end && video_end - end <= MAX_END_TRIM {
                        end.saturating_sub(t.lead_in).max(1)
                    } else {
                        full
                    }
                }
                _ => full,
            }
        })
        .collect()
}

/// The video track's presented duration in movie units (ms), as its edit
/// list says (`presented_durations`); `None` without a video track.
pub(super) fn presented_video(tracks: &[Track]) -> Option<u64> {
    let i = tracks.iter().position(|t| matches!(t.kind, TrackKind::Video { .. }))?;
    Some(presented_durations(tracks)[i])
}

/// Leaves out the video samples that the edit list hides after the end of
/// the audio (see `presented_durations`), when that is safe: only when the
/// video is stored in presentation order, every composition offset zero
/// (no `ctts`). Then decode order is presentation order, so the samples
/// that start at or after the cut are the last ones decoded, and what is
/// left is a decode-order prefix, which always decodes: nothing kept can
/// refer to a sample left out. AV1 always qualifies (its temporal units
/// are in presentation order, hidden ALTREFs and all; see `video_track`),
/// as do HEVC and H.264 without B-frames. With B-frames they reorder, so
/// their samples are all kept and only the edit hides the tail, as before.
///
/// The edit list is unchanged by this: the frame under the cut is kept,
/// with its own duration, so the media still reaches the cut (by less than
/// a frame) and the video is presented up to the audio's end exactly as it
/// was with every sample kept. Call it after the tracks are built and
/// before their samples are laid out; it changes only the video track's
/// sample list, never the audio or where anything starts.
pub(super) fn drop_hidden_video_tail(tracks: &mut [Track]) {
    let presented = presented_durations(tracks);
    let Some(i) = tracks.iter().position(|t| matches!(t.kind, TrackKind::Video { .. })) else {
        return;
    };
    let video = &tracks[i];
    let in_presentation_order = video.media_start == 0 && video.samples.iter().all(|s| s.cts_offset == 0);
    // Not cut to the audio's end: nothing is hidden.
    if !in_presentation_order || presented[i] >= video.presented_duration() {
        return;
    }
    // The edit's end on the media timeline. The video timescale is a
    // multiple of the movie's (fps * 1000), so this is exact.
    let cut = rescale(presented[i], MOVIE_TIMESCALE as u64, video.timescale as u64);
    // dts is sorted, and here it is each sample's presentation start.
    let keep = video.samples.partition_point(|s| s.dts < cut).max(1);
    tracks[i].samples.truncate(keep);
    debug_assert_eq!(presented_durations(tracks)[i], presented[i], "leaving out the tail moved the edit");
}

/// `times` is (creation, modification) in seconds since 1904.
fn trak_box(b: &mut Boxes, t: &Track, enabled: bool, presented: u64, (created, modified): (u64, u64)) {
    let is_audio = matches!(t.kind, TrackKind::Audio { .. });
    b.begin(b"trak");

    // tkhd flags: 1 enabled, 2 in movie, 4 in preview.
    b.begin_full(b"tkhd", 1, if enabled { 0x7 } else { 0x6 });
    b.u64(created);
    b.u64(modified);
    b.u32(t.id);
    b.u32(0);
    b.u64(t.lead_in + presented);
    b.zeros(8);
    b.u16(0); // layer
    b.u16(if is_audio { 1 } else { 0 }); // alternate_group
    b.u16(if is_audio { 0x0100 } else { 0 }); // volume
    b.u16(0);
    b.matrix();
    match &t.kind {
        TrackKind::Video { width, height, .. } => {
            b.u32(width << 16);
            b.u32(height << 16);
        }
        TrackKind::Audio { .. } => {
            b.u32(0);
            b.u32(0);
        }
    }
    b.end();

    b.begin(b"edts");
    b.begin_full(b"elst", 1, 0);
    let entries = if t.lead_in > 0 { 2 } else { 1 };
    b.u32(entries);
    if t.lead_in > 0 {
        b.u64(t.lead_in);
        b.u64(u64::MAX); // media_time -1: empty edit
        b.u32(0x0001_0000);
    }
    b.u64(presented);
    b.u64(t.media_start);
    b.u32(0x0001_0000);
    b.end();
    b.end();

    b.begin(b"mdia");
    b.begin_full(b"mdhd", 1, 0);
    b.u64(created);
    b.u64(modified);
    b.u32(t.timescale);
    b.u64(t.media_duration());
    b.u16(0x55C4); // language "und"
    b.u16(0);
    b.end();

    b.begin_full(b"hdlr", 0, 0);
    b.u32(0);
    b.bytes(if is_audio { b"soun" } else { b"vide" });
    b.zeros(12);
    b.bytes(t.name.as_bytes());
    b.u8(0);
    b.end();

    b.begin(b"minf");
    if is_audio {
        b.begin_full(b"smhd", 0, 0);
        b.u32(0);
        b.end();
    } else {
        b.begin_full(b"vmhd", 0, 1);
        b.zeros(8);
        b.end();
    }
    b.begin(b"dinf");
    b.begin_full(b"dref", 0, 0);
    b.u32(1);
    b.begin_full(b"url ", 0, 1); // self-contained
    b.end();
    b.end();
    b.end();

    stbl_box(b, t);

    b.end(); // minf
    b.end(); // mdia
    b.end(); // trak
}

fn stbl_box(b: &mut Boxes, t: &Track) {
    b.begin(b"stbl");

    b.begin_full(b"stsd", 0, 0);
    b.u32(1);
    match &t.kind {
        TrackKind::Video { width, height, entry, colour } => {
            let (fourcc, label, config_box, config): (&[u8; 4], &[u8], &[u8; 4], &[u8]) = match entry {
                VideoEntry::Hevc { hvcc } => (b"hvc1", b"Reverie HEVC", b"hvcC", hvcc),
                VideoEntry::Av1 { av1c } => (b"av01", b"Reverie AV1", b"av1C", av1c),
                VideoEntry::Avc { avcc } => (b"avc1", b"Reverie H.264", b"avcC", avcc),
            };
            b.begin(fourcc);
            b.zeros(6);
            b.u16(1); // data_reference_index
            b.zeros(16);
            b.u16(*width as u16);
            b.u16(*height as u16);
            b.u32(0x0048_0000);
            b.u32(0x0048_0000);
            b.u32(0);
            b.u16(1); // frame_count
            let mut name = [0u8; 32];
            name[0] = label.len() as u8;
            name[1..1 + label.len()].copy_from_slice(label);
            b.bytes(&name);
            b.u16(0x0018);
            b.u16(0xFFFF);
            b.begin(config_box);
            b.bytes(config);
            b.end();
            colr_box(b, *colour);
            b.end();
        }
        TrackKind::Audio { sample_rate, channels, asc } => {
            b.begin(b"mp4a");
            b.zeros(6);
            b.u16(1);
            b.zeros(8);
            b.u16(*channels);
            b.u16(16);
            b.u16(0);
            b.u16(0);
            b.u32(sample_rate << 16);
            esds_box(b, t, asc);
            b.end();
        }
    }
    b.end();

    // stts: run-length (count, delta).
    let mut runs: Vec<(u32, u32)> = Vec::new();
    for s in &t.samples {
        match runs.last_mut() {
            Some((count, delta)) if *delta == s.duration => *count += 1,
            _ => runs.push((1, s.duration)),
        }
    }
    b.begin_full(b"stts", 0, 0);
    b.u32(runs.len() as u32);
    for (count, delta) in runs {
        b.u32(count);
        b.u32(delta);
    }
    b.end();

    if t.samples.iter().any(|s| s.cts_offset != 0) {
        let mut runs: Vec<(u32, u32)> = Vec::new();
        for s in &t.samples {
            match runs.last_mut() {
                Some((count, off)) if *off == s.cts_offset => *count += 1,
                _ => runs.push((1, s.cts_offset)),
            }
        }
        b.begin_full(b"ctts", 0, 0);
        b.u32(runs.len() as u32);
        for (count, off) in runs {
            b.u32(count);
            b.u32(off);
        }
        b.end();
    }

    if !t.samples.iter().all(|s| s.sync) {
        let sync: Vec<u32> =
            t.samples.iter().enumerate().filter(|(_, s)| s.sync).map(|(i, _)| i as u32 + 1).collect();
        b.begin_full(b"stss", 0, 0);
        b.u32(sync.len() as u32);
        for n in sync {
            b.u32(n);
        }
        b.end();
    }

    // One sample per chunk keeps the tables simple and lets samples from
    // different tracks interleave freely in mdat.
    b.begin_full(b"stsc", 0, 0);
    b.u32(1);
    b.u32(1);
    b.u32(1);
    b.u32(1);
    b.end();

    b.begin_full(b"stsz", 0, 0);
    b.u32(0);
    b.u32(t.samples.len() as u32);
    for s in &t.samples {
        b.u32(s.size);
    }
    b.end();

    b.begin_full(b"co64", 0, 0);
    b.u32(t.samples.len() as u32);
    for s in &t.samples {
        b.u64(s.offset);
    }
    b.end();

    b.end();
}

/// `colr` with an `nclx` colour description (ISO/IEC 23091-2 code points).
fn colr_box(b: &mut Boxes, (primaries, transfer, matrix, full_range): Colour) {
    b.begin(b"colr");
    b.bytes(b"nclx");
    b.u16(primaries);
    b.u16(transfer);
    b.u16(matrix);
    b.u8(if full_range { 0x80 } else { 0 });
    b.end();
}

fn esds_box(b: &mut Boxes, t: &Track, asc: &[u8; 2]) {
    let total: u64 = t.samples.iter().map(|s| s.size as u64).sum();
    let secs = t.media_duration() as f64 / t.timescale as f64;
    let avg = if secs > 0.0 { (total as f64 * 8.0 / secs) as u32 } else { 0 };
    let max_frame = t.samples.iter().map(|s| s.size).max().unwrap_or(0);

    // Descriptor lengths here are all < 128, so one length byte each.
    let dsi_len = 2u8;
    let dcd_len = 13 + 2 + dsi_len;
    let sl_len = 1u8;
    let es_len = 3 + 2 + dcd_len + 2 + sl_len;

    b.begin_full(b"esds", 0, 0);
    b.u8(0x03);
    b.u8(es_len);
    b.u16(t.id as u16);
    b.u8(0);
    b.u8(0x04);
    b.u8(dcd_len);
    b.u8(0x40); // MPEG-4 audio
    b.u8(0x15); // audio stream
    b.u8(((max_frame >> 16) & 0xFF) as u8);
    b.u16((max_frame & 0xFFFF) as u16);
    b.u32(avg.max(1));
    b.u32(avg);
    b.u8(0x05);
    b.u8(dsi_len);
    b.bytes(asc);
    b.u8(0x06);
    b.u8(sl_len);
    b.u8(0x02);
    b.end();
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;
    use std::sync::Arc;
    use std::time::Duration;

    use super::*;
    use crate::media::{Packet, StreamId};
    use crate::mux::{Clip, Mp4Recorder, write_mp4};

    /// An AV1 sequence header from SVT-AV1 (320x180), enough for `av1C`.
    /// Nothing here decodes the samples, so their bytes are filler.
    const SEQ_OBU: &[u8] = &[
        0x0a, 0x0e, 0x02, 0x00, 0x00, 0x0d, 0x21, 0xe7, 0xf6, 0x62, 0x57, 0xc8, 0x80, 0x80, 0x80, 0x82,
    ];
    const FPS: u32 = 120;
    const FRAME: i64 = HNS_PER_SECOND / FPS as i64;
    const AAC_FRAME: i64 = 1024 * HNS_PER_SECOND / 48_000;
    /// An arbitrary capture clock: the clip starts here.
    const T0: i64 = 7 * HNS_PER_SECOND;
    /// One second of video, and audio ending 789 ms in (37 AAC frames):
    /// about 200 ms before the last video frame ends, as live capture lags.
    const FRAMES: i64 = 120;
    const AUDIO_FRAMES: i64 = 37;
    const AUDIO_END_MS: u64 = 789;
    /// The frames that start before the audio ends: 0..=94 (frame 94 runs
    /// from 783.3 to 791.7 ms).
    const SHOWN: usize = 95;

    fn video_params() -> VideoParams {
        let config = CodecConfig::Av1 { seq_obu: SEQ_OBU.to_vec() };
        VideoParams { codec: VideoCodec::Av1, width: 320, height: 180, fps: FPS, config }
    }

    fn audio_params() -> Vec<(u8, AudioParams)> {
        [(0, "Mix"), (2, "Mic")]
            .into_iter()
            .map(|(i, name)| (i, AudioParams { sample_rate: 48_000, channels: 2, name: name.into() }))
            .collect()
    }

    /// The order frames are decoded in, by presentation index: in
    /// presentation order, or with two B-frames per P-frame (I0 P3 B1 B2 P6
    /// B4 B5 ...), as HEVC with B-frames is stored.
    fn decode_order(b_frames: bool) -> Vec<i64> {
        if !b_frames {
            return (0..FRAMES).collect();
        }
        let mut order = vec![0];
        let mut g = 1;
        while g < FRAMES {
            let end = (g + 3).min(FRAMES);
            order.push(end - 1);
            order.extend(g..end - 1);
            g = end;
        }
        order
    }

    /// The clip's packets: video in decode order, then both audio tracks.
    /// Every sample has its own size, so a sample left out shows in mdat.
    fn packets(b_frames: bool) -> Vec<Packet> {
        let mut out: Vec<Packet> = decode_order(b_frames)
            .into_iter()
            .map(|i| Packet {
                stream: StreamId::Video,
                pts: T0 + i * FRAME,
                duration: FRAME,
                keyframe: i == 0,
                data: Arc::from(vec![0xAA; 100 + i as usize]),
            })
            .collect();
        for track in [0, 2] {
            out.extend((0..AUDIO_FRAMES).map(|i| Packet {
                stream: StreamId::Audio(track),
                pts: T0 + i * AAC_FRAME,
                duration: AAC_FRAME,
                keyframe: true,
                data: Arc::from(vec![0x55; 10]),
            }));
        }
        out
    }

    fn clip(packets: &[Packet], times: MovieTimes) -> Vec<u8> {
        let mut out = Vec::new();
        write_mp4(&mut out, &Clip { video: &video_params(), audio: &audio_params(), packets, times }).unwrap();
        out
    }

    fn recording(packets: &[Packet], times: MovieTimes) -> Vec<u8> {
        let mut rec = Mp4Recorder::new(Cursor::new(Vec::new()), video_params(), audio_params()).unwrap();
        for p in packets {
            rec.push(p).unwrap();
        }
        rec.finish(times).unwrap().into_inner()
    }

    /// Every box in `data`, and in the containers Reverie writes, as (path
    /// such as "moov/trak/mdia/mdhd", body after the header), in file order.
    fn boxes(data: &[u8]) -> Vec<(String, &[u8])> {
        fn walk<'a>(data: &'a [u8], parent: &str, out: &mut Vec<(String, &'a [u8])>) {
            let mut pos = 0;
            while pos + 8 <= data.len() {
                let size32 = u32::from_be_bytes(data[pos..pos + 4].try_into().unwrap()) as usize;
                let kind = String::from_utf8_lossy(&data[pos + 4..pos + 8]).into_owned();
                let (header, size) = match size32 {
                    1 => (16, u64::from_be_bytes(data[pos + 8..pos + 16].try_into().unwrap()) as usize),
                    n => (8, n),
                };
                assert!(size >= header && pos + size <= data.len(), "bad {kind} box at {pos}");
                let body = &data[pos + header..pos + size];
                let path = if parent.is_empty() { kind.clone() } else { format!("{parent}/{kind}") };
                out.push((path.clone(), body));
                if ["moov", "trak", "edts", "mdia", "minf", "stbl"].contains(&kind.as_str()) {
                    walk(body, &path, out);
                }
                pos += size;
            }
        }
        let mut out = Vec::new();
        walk(data, "", &mut out);
        out
    }

    fn u32_at(b: &[u8], at: usize) -> u32 {
        u32::from_be_bytes(b[at..at + 4].try_into().unwrap())
    }

    fn u64_at(b: &[u8], at: usize) -> u64 {
        u64::from_be_bytes(b[at..at + 8].try_into().unwrap())
    }

    /// The bodies of every `path` box, in file order (one per track for
    /// the track boxes, video first).
    fn find<'a>(all: &[(String, &'a [u8])], path: &str) -> Vec<&'a [u8]> {
        all.iter().filter(|(p, _)| p == path).map(|(_, b)| *b).collect()
    }

    /// What the video track's boxes say. Durations are in track units,
    /// except the tkhd's and the edits' (segment duration, media time),
    /// whose segment durations are in movie units (ms).
    struct VideoTables {
        samples: u32,
        media_duration: u64,
        stts_total: u64,
        timescale: u32,
        tkhd_duration: u64,
        edits: Vec<(u64, u64)>,
        sizes: Vec<u32>,
    }

    fn video_tables(file: &[u8]) -> VideoTables {
        let all = boxes(file);
        let mdhd = find(&all, "moov/trak/mdia/mdhd")[0];
        let tkhd = find(&all, "moov/trak/tkhd")[0];
        let elst = find(&all, "moov/trak/edts/elst")[0];
        let stts = find(&all, "moov/trak/mdia/minf/stbl/stts")[0];
        let stsz = find(&all, "moov/trak/mdia/minf/stbl/stsz")[0];
        let samples = u32_at(stsz, 8);
        let stts_total = (0..u32_at(stts, 4) as usize)
            .map(|i| u32_at(stts, 8 + i * 8) as u64 * u32_at(stts, 12 + i * 8) as u64)
            .sum();
        VideoTables {
            samples,
            media_duration: u64_at(mdhd, 24),
            stts_total,
            timescale: u32_at(mdhd, 20),
            tkhd_duration: u64_at(tkhd, 28),
            edits: (0..u32_at(elst, 4) as usize)
                .map(|i| (u64_at(elst, 8 + i * 20), u64_at(elst, 16 + i * 20)))
                .collect(),
            sizes: (0..samples as usize).map(|i| u32_at(stsz, 12 + i * 4)).collect(),
        }
    }

    fn mdat_len(file: &[u8]) -> u64 {
        find(&boxes(file), "mdat")[0].len() as u64
    }

    #[test]
    fn mp4_seconds_count_from_1904() {
        assert_eq!(mp4_seconds(UNIX_EPOCH), 2_082_844_800);
        // 2026-12-13 12:00:00 UTC.
        assert_eq!(mp4_seconds(UNIX_EPOCH + Duration::from_secs(1_797_163_200)), 3_880_008_000);
        // Fractions of a second are dropped.
        assert_eq!(mp4_seconds(UNIX_EPOCH + Duration::from_millis(1_999)), 2_082_844_801);
    }

    #[test]
    fn every_box_carries_the_times_passed_in() {
        let times = MovieTimes {
            created: UNIX_EPOCH + Duration::from_secs(1_797_159_600),
            modified: UNIX_EPOCH + Duration::from_secs(1_797_163_200),
        };
        let want = (mp4_seconds(times.created), mp4_seconds(times.modified));
        for (what, file) in [("clip", clip(&packets(false), times)), ("recording", recording(&packets(false), times))] {
            let all = boxes(&file);
            let mvhd = find(&all, "moov/mvhd");
            let tkhd = find(&all, "moov/trak/tkhd");
            let mdhd = find(&all, "moov/trak/mdia/mdhd");
            // Video, Mix and Mic.
            assert_eq!((mvhd.len(), tkhd.len(), mdhd.len()), (1, 3, 3), "{what}");
            for body in mvhd.iter().chain(&tkhd).chain(&mdhd) {
                assert_eq!(body[0], 1, "{what}: version 1, 64-bit times");
                assert_eq!((u64_at(body, 4), u64_at(body, 12)), want, "{what}");
            }
        }
        // The times are the only difference: same packets, same times, same bytes.
        assert!(clip(&packets(false), times) == clip(&packets(false), times));
    }

    #[test]
    fn hidden_video_tail_is_left_out_without_b_frames() {
        let packets = packets(false);
        let times = MovieTimes::at(UNIX_EPOCH);
        let video_sizes: Vec<u64> =
            packets.iter().filter(|p| p.stream == StreamId::Video).map(|p| p.size() as u64).collect();
        let audio_bytes: u64 = packets.iter().filter(|p| p.stream != StreamId::Video).map(|p| p.size() as u64).sum();

        let file = clip(&packets, times);
        let v = video_tables(&file);
        assert_eq!(v.timescale, FPS * 1000);
        // The edit's end in track units (fps * 1000 per second).
        let cut = AUDIO_END_MS * FPS as u64;
        // Only the frames that start before the audio ends are stored, the
        // frame under the cut whole, with its own duration...
        assert_eq!(v.samples as usize, SHOWN);
        assert_eq!(v.sizes, video_sizes[..SHOWN].iter().map(|&s| s as u32).collect::<Vec<_>>());
        assert_eq!(v.media_duration, v.stts_total);
        assert_eq!(v.media_duration, SHOWN as u64 * 1000);
        // ...so the media ends after the audio, by less than a frame...
        assert!(v.media_duration >= cut && v.media_duration < cut + 1000, "{}", v.media_duration);
        // ...and the edit still ends at the audio's end, to the millisecond.
        assert_eq!(v.edits, [(AUDIO_END_MS, 0)]);
        assert_eq!(v.tkhd_duration, AUDIO_END_MS);
        let all = boxes(&file);
        assert_eq!(u64_at(find(&all, "moov/mvhd")[0], 24), AUDIO_END_MS);
        // The samples left out are not in mdat either.
        let kept: u64 = video_sizes[..SHOWN].iter().sum();
        assert_eq!(mdat_len(&file), kept + audio_bytes);
        // Audio is untouched: every frame, starting at zero.
        for stsz in &find(&all, "moov/trak/mdia/minf/stbl/stsz")[1..] {
            assert_eq!(u32_at(stsz, 8) as i64, AUDIO_FRAMES);
        }
        for elst in &find(&all, "moov/trak/edts/elst")[1..] {
            assert_eq!((u32_at(elst, 4), u64_at(elst, 16)), (1, 0));
        }

        // A recording of the same packets has the same tables. Its bytes
        // are on disk already, so mdat still holds every sample.
        let rec = recording(&packets, times);
        let r = video_tables(&rec);
        assert_eq!(r.samples as usize, SHOWN);
        assert_eq!(
            (r.media_duration, r.stts_total, r.tkhd_duration),
            (v.media_duration, v.stts_total, v.tkhd_duration)
        );
        assert_eq!(r.edits, v.edits);
        assert_eq!(mdat_len(&rec), video_sizes.iter().sum::<u64>() + audio_bytes);
    }

    #[test]
    fn video_with_b_frames_keeps_every_sample() {
        let packets = packets(true);
        let file = clip(&packets, MovieTimes::at(UNIX_EPOCH));
        let v = video_tables(&file);
        // Every sample stays; the edit alone ends the video with the audio,
        // after the composition shift the B-frames need.
        assert_eq!(v.samples as i64, FRAMES);
        let all = boxes(&file);
        assert!(!find(&all, "moov/trak/mdia/minf/stbl/ctts").is_empty());
        let shift = v.edits[0].1;
        assert!(shift > 0);
        assert_eq!(v.edits, [(AUDIO_END_MS, shift)]);
        let total: u64 = packets.iter().map(|p| p.size() as u64).sum();
        assert_eq!(mdat_len(&file), total);
    }

    /// The moov built with and without `drop_hidden_video_tail`, for the
    /// same packets.
    fn moov_with_and_without_the_tail(packets: &[Packet]) -> (Vec<u8>, Vec<u8>) {
        let info = |p: &Packet| PacketInfo::new(p, p.size() as u32, 0);
        let video: Vec<PacketInfo> = packets.iter().filter(|p| p.stream == StreamId::Video).map(info).collect();
        let start = video.iter().map(|p| p.pts).min().unwrap();
        let mut tracks = vec![video_track(&video_params(), &video, start).unwrap()];
        for (i, (index, params)) in audio_params().iter().enumerate() {
            let audio: Vec<PacketInfo> =
                packets.iter().filter(|p| p.stream == StreamId::Audio(*index)).map(info).collect();
            tracks.extend(audio_track(i, params, &audio, start).unwrap());
        }
        let times = MovieTimes::at(UNIX_EPOCH);
        let before = moov_box(&tracks, times);
        drop_hidden_video_tail(&mut tracks);
        (before, moov_box(&tracks, times))
    }

    #[test]
    fn the_tail_is_only_dropped_when_hidden_and_in_presentation_order() {
        // With B-frames: today's moov, byte for byte.
        let (before, after) = moov_with_and_without_the_tail(&packets(true));
        assert!(before == after);
        // Without them, when the audio lasts as long as the video: nothing
        // is hidden, so nothing changes either.
        let full: Vec<Packet> = packets(false)
            .into_iter()
            .filter(|p| p.stream == StreamId::Video)
            .chain([0, 2].into_iter().flat_map(|track| {
                (0..48).map(move |i| Packet {
                    stream: StreamId::Audio(track),
                    pts: T0 + i * AAC_FRAME,
                    duration: AAC_FRAME,
                    keyframe: true,
                    data: Arc::from(vec![0x55; 10]),
                })
            }))
            .collect();
        let (before, after) = moov_with_and_without_the_tail(&full);
        assert!(before == after);
        // (A stalled audio track, over a second short, doesn't cut the video
        // either: see `clip_ends_with_its_audio` in the round-trip tests.)
        // Hidden and in presentation order: only the sample tables shrink.
        let (before, after) = moov_with_and_without_the_tail(&packets(false));
        assert!(after.len() < before.len());
    }
}
