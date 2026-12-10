//! The parts of an MP4 movie that both writers share: per-sample tables,
//! the timing rules that turn packet timestamps into them, and the boxes
//! that describe them (`ftyp`, `moov`, the `mdat` header).
//!
//! Nothing here holds sample payloads. A writer decides where the bytes live
//! (in memory for `write_mp4`, already on disk for `Mp4Recorder`) and hands
//! over only each sample's size and file offset, so both writers produce the
//! same tracks, timing and metadata from the same packets.

use anyhow::{Context, Result};

use anyhow::bail;

use super::aac::audio_specific_config;
use super::av1::{av1c_record, tu_to_sample};
use super::hevc::{ParamSets, annexb_to_sample, hvcc_record};
use crate::media::{AudioParams, HNS_PER_SECOND, Packet, VideoCodec, VideoParams};

const MOVIE_TIMESCALE: u32 = 1000;

/// The most video, in movie units (ms), that may be cut from the end so
/// it ends with the audio. Live audio runs ~150-250 ms behind the video;
/// a bigger gap means the audio stalled, and then the video is kept whole.
const MAX_END_TRIM: u64 = 1000;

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
    /// Sample size in bytes, after any conversion (Annex B to length-prefixed).
    pub size: u32,
    /// Absolute file offset. `write_mp4` passes 0 and fills it in after layout.
    pub offset: u64,
}

impl PacketInfo {
    pub fn new(packet: &Packet, size: u32, offset: u64) -> Self {
        Self { pts: packet.pts, duration: packet.duration, sync: packet.keyframe, size, offset }
    }
}

/// Turns encoder packets into MP4 video samples and collects what the
/// sample entry needs from them: HEVC parameter sets for `hvcC`, or the AV1
/// sequence header for `av1C`.
pub(super) enum VideoSamples {
    Hevc(ParamSets),
    Av1 { seq_obu: Option<Vec<u8>> },
}

impl VideoSamples {
    pub fn new(codec: VideoCodec) -> Result<Self> {
        match codec {
            VideoCodec::Hevc => Ok(Self::Hevc(ParamSets::default())),
            VideoCodec::Av1 => Ok(Self::Av1 { seq_obu: None }),
            VideoCodec::H264 => bail!("H.264 clips are not supported"),
        }
    }

    /// One packet's sample bytes: HEVC Annex B becomes length-prefixed NAL
    /// units; an AV1 temporal unit loses its temporal delimiter.
    pub fn convert(&mut self, data: &[u8]) -> Result<Vec<u8>> {
        match self {
            Self::Hevc(ps) => Ok(annexb_to_sample(data, ps)),
            Self::Av1 { seq_obu } => tu_to_sample(data, seq_obu).context("reading an AV1 temporal unit"),
        }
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

/// The video track (always track 1). `packets` are in decode order and
/// non-empty; `samples` converted them. `clip_start` is the earliest video
/// pts, which becomes time zero.
///
/// AV1 needs no special timing: its packets are temporal units, each with
/// one shown frame in presentation order, so pts never goes backwards and
/// the composition offsets below all come out zero (no `ctts`).
pub(super) fn video_track(
    params: &VideoParams,
    samples: &VideoSamples,
    packets: &[PacketInfo],
    clip_start: i64,
) -> Result<Track> {
    // A timescale of fps * 1000 represents the nominal frame duration
    // exactly and keeps rounding error tiny for variable frame timing.
    let timescale = params.fps.max(1) * 1000;
    let (width, height, entry, colour) = match samples {
        VideoSamples::Hevc(param_sets) => {
            let (hvcc, sps) = hvcc_record(param_sets).context("building hvcC")?;
            let width = if sps.width > 0 { sps.width } else { params.width };
            let height = if sps.height > 0 { sps.height } else { params.height };
            (width, height, VideoEntry::Hevc { hvcc }, BT709_LIMITED)
        }
        VideoSamples::Av1 { seq_obu } => {
            let Some(seq_obu) = seq_obu else {
                bail!("no AV1 sequence header; the first video packet must be a key frame with one");
            };
            let (av1c, sh) = av1c_record(seq_obu).context("building av1C")?;
            let colour = match sh.color_description {
                Some((p, t, m)) => (p as u16, t as u16, m as u16, sh.full_range),
                None => BT709_LIMITED,
            };
            // The sequence header only has the maximum coded size, which
            // can be padded; the encoder's own size is the picture's.
            (params.width, params.height, VideoEntry::Av1 { av1c }, colour)
        }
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
    if codec == VideoCodec::Av1 {
        b.bytes(b"av01"); // the AV1 ISOBMFF binding's brand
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
pub(super) fn moov_box(tracks: &[Track]) -> Vec<u8> {
    let presented = presented_durations(tracks);
    let duration = tracks.iter().zip(&presented).map(|(t, p)| t.lead_in + p).max().unwrap_or(0);
    let mut b = Boxes::new();
    b.begin(b"moov");

    b.begin_full(b"mvhd", 1, 0);
    b.u64(0); // creation_time
    b.u64(0); // modification_time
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
        trak_box(&mut b, track, enabled, presented);
        if is_audio {
            first_audio = false;
        }
    }

    b.end();
    b.finish()
}

/// Each track's presented duration in movie units, as its edit list says.
///
/// Audio runs ~150 ms behind video when it's captured, so the newest audio
/// in a clip or recording ends a little before the newest video, and the
/// file would end with a moment of silent picture. When there is audio,
/// the video's edit ends where the last audio sample ends instead. Only the
/// edit is shortened: every video sample stays in the file, so B-frames
/// past the cut still decode as references, and players simply stop
/// presenting at the cut.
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

fn trak_box(b: &mut Boxes, t: &Track, enabled: bool, presented: u64) {
    let is_audio = matches!(t.kind, TrackKind::Audio { .. });
    b.begin(b"trak");

    // tkhd flags: 1 enabled, 2 in movie, 4 in preview.
    b.begin_full(b"tkhd", 1, if enabled { 0x7 } else { 0x6 });
    b.u64(0);
    b.u64(0);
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
    b.u64(0);
    b.u64(0);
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
                VideoEntry::Hevc { hvcc } => (b"hvc1", b"rewind HEVC", b"hvcC", hvcc),
                VideoEntry::Av1 { av1c } => (b"av01", b"rewind AV1", b"av1C", av1c),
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
