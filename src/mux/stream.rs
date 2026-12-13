//! A streaming MP4 writer for full-session recordings, which can run for
//! hours (about 54 GB per hour at 120 Mbps), far too much to hold in memory
//! like `write_mp4` does. Sample bytes go to disk as each packet arrives;
//! only the per-sample tables stay in memory. `moov` is written at the end,
//! after `mdat`, and the `mdat` size is patched in place.
//!
//! The tracks are built by the same code as `write_mp4`'s, so a recording
//! and a clip of the same packets have identical timing and metadata.
//!
//! With a journal (`with_journal`), each sample's table entry also goes to a
//! sidecar file, so a recording cut short can be made playable later (see
//! `journal`).

use std::io::{Seek, SeekFrom, Write};
use std::time::Duration;

use anyhow::{Context, Result, bail, ensure};

use super::aac::audio_specific_config;
use super::journal::{self, Header, VIDEO_TRACK};
use super::movie::{
    MDAT_HEADER_LEN, MovieTimes, PacketInfo, Track, audio_track, drop_hidden_video_tail, ftyp_box, mdat_header,
    moov_box, video_info, video_track,
};
use crate::media::{AudioParams, HNS_PER_SECOND, Packet, StreamId, VideoParams};

/// How far behind the newest timestamp audio is kept while waiting for the
/// first keyframe. Audio runs ~150 ms behind video and the first keyframe
/// is at or after the newest video seen (closed GOPs), so older audio would
/// be dropped anyway; this only bounds memory if the keyframe is slow.
const PENDING_AUDIO_SPAN: i64 = 2 * HNS_PER_SECOND;

/// Writes one recording. Pass a buffered writer (`BufWriter<File>`):
/// every packet is a separate write.
pub struct Mp4Recorder<W: Write + Seek> {
    out: W,
    video_params: VideoParams,
    audio_params: Vec<(u8, AudioParams)>,
    /// Where `mdat` starts, and where the next sample will be written.
    mdat_start: u64,
    pos: u64,
    /// Set while a write is in flight. A failed write leaves `pos` unknown,
    /// so every later sample offset would be wrong; refuse to go on.
    broken: bool,
    video: Vec<PacketInfo>,
    /// Parallel to `audio_params`.
    audio: Vec<Vec<PacketInfo>>,
    /// Presentation time of the first keyframe; nothing is written before it.
    start_pts: Option<i64>,
    /// Audio that arrived before the first keyframe, as (track position,
    /// packet). Its pts may still reach past that keyframe.
    pending_audio: Vec<(usize, Packet)>,
    newest_pts: i64,
    /// Earliest pts and latest pts + duration of the video written.
    video_span: Option<(i64, i64)>,
    /// The journal, if there is one, and its records not yet written.
    journal: Option<Box<dyn Write + Send>>,
    journal_pending: Vec<u8>,
}

impl<W: Write + Seek> Mp4Recorder<W> {
    /// Writes `ftyp` and a placeholder `mdat` header. `audio` lists tracks in
    /// file order as (index used in `StreamId::Audio`, params); the first is
    /// the default-enabled track, and tracks that never get a packet are
    /// left out of the file, as with `write_mp4`. Packets are MP4 samples
    /// already, and `video.config` describes them.
    pub fn new(mut out: W, video: VideoParams, audio: Vec<(u8, AudioParams)>) -> Result<Self> {
        // Fail now rather than after an hour of recording.
        video_info(&video)?;
        for (_, params) in &audio {
            audio_specific_config(params.sample_rate, params.channels)?;
        }
        let ftyp = ftyp_box(video.codec);
        let file_start = out.stream_position()?;
        out.write_all(&ftyp)?;
        let mdat_start = file_start + ftyp.len() as u64;
        out.write_all(&mdat_header(0))?;
        Ok(Self {
            out,
            video_params: video,
            audio: vec![Vec::new(); audio.len()],
            audio_params: audio,
            mdat_start,
            pos: mdat_start + MDAT_HEADER_LEN,
            broken: false,
            video: Vec::new(),
            start_pts: None,
            pending_audio: Vec::new(),
            newest_pts: i64::MIN,
            video_span: None,
            journal: None,
            journal_pending: Vec::new(),
        })
    }

    /// As `new`, also keeping a journal (see `journal`) in `journal`, which
    /// should be a buffered file. Its header is written and flushed now.
    /// Call `checkpoint` about once a second.
    pub fn with_journal(out: W, journal: Box<dyn Write + Send>, video: VideoParams, audio: Vec<(u8, AudioParams)>) -> Result<Self> {
        let mut rec = Self::new(out, video, audio)?;
        let header = Header { video: rec.video_params.clone(), audio: rec.audio_params.clone(), mdat_start: rec.mdat_start };
        let mut journal = journal;
        journal.write_all(&journal::header_bytes(&header)?)?;
        journal.flush()?;
        rec.journal = Some(journal);
        Ok(rec)
    }

    /// Hands everything written so far to the OS: the sample bytes first,
    /// then their journal records, so the journal never lists a sample the
    /// file doesn't have. Survives this process crashing; a power cut can
    /// still lose the last few seconds.
    pub fn checkpoint(&mut self) -> Result<()> {
        let Some(journal) = &mut self.journal else { return Ok(()) };
        if self.journal_pending.is_empty() {
            return Ok(());
        }
        self.broken = true;
        self.out.flush()?;
        self.broken = false;
        journal.write_all(&self.journal_pending)?;
        journal.flush()?;
        self.journal_pending.clear();
        Ok(())
    }

    /// Packets in the order the app produces them: video in decode order
    /// (B-frames), audio interleaved by arrival and typically ~150 ms behind
    /// the video timestamps. Video before the first keyframe is dropped, as
    /// is audio that ends before the first keyframe's pts.
    pub fn push(&mut self, packet: &Packet) -> Result<()> {
        ensure!(!self.broken, "an earlier write failed; the recording can't continue");
        match packet.stream {
            StreamId::Video => self.push_video(packet),
            StreamId::Audio(index) => {
                // Packets for a track that isn't recorded are ignored, as
                // `write_mp4` ignores them.
                match self.audio_params.iter().position(|(i, _)| *i == index) {
                    Some(track) => self.push_audio(track, packet),
                    None => Ok(()),
                }
            }
        }
    }

    /// Seconds of video written so far (for the UI).
    pub fn duration(&self) -> Duration {
        let hns = self.video_span.map_or(0, |(start, end)| end - start).max(0);
        Duration::from_nanos(hns as u64 * 100)
    }

    /// Writes `moov` at the end, patches the `mdat` size, returns the writer.
    /// `times` go into `mvhd`, `tkhd` and `mdhd`: when the recording started
    /// and when it finished.
    pub fn finish(mut self, times: MovieTimes) -> Result<W> {
        ensure!(!self.broken, "an earlier write failed; the recording can't be finished");
        let tracks = build_tracks(&self.video_params, &self.video, &self.audio_params, &mut self.audio)?;
        write_tail(&mut self.out, self.mdat_start, self.pos, &tracks, times)?;
        Ok(self.out)
    }

    fn push_video(&mut self, packet: &Packet) -> Result<()> {
        let first = self.start_pts.is_none();
        if first {
            self.newest_pts = self.newest_pts.max(packet.pts);
            if !packet.keyframe {
                self.prune_pending_audio();
                return Ok(());
            }
            self.start_pts = Some(packet.pts);
        }
        let info = self.write_sample(packet, VIDEO_TRACK)?;
        self.video.push(info);
        let end = packet.pts + packet.duration;
        self.video_span = Some(match self.video_span {
            Some((start, last)) => (start.min(packet.pts), last.max(end)),
            None => (packet.pts, end),
        });
        if first {
            self.flush_pending_audio()?;
        }
        Ok(())
    }

    fn push_audio(&mut self, track: usize, packet: &Packet) -> Result<()> {
        let Some(start) = self.start_pts else {
            self.newest_pts = self.newest_pts.max(packet.pts);
            self.pending_audio.push((track, packet.clone()));
            self.prune_pending_audio();
            return Ok(());
        };
        // A frame straddling the start is kept; the edit list trims it.
        if packet.pts + packet.duration <= start {
            return Ok(());
        }
        let info = self.write_sample(packet, track as u8 + 1)?;
        self.audio[track].push(info);
        Ok(())
    }

    fn prune_pending_audio(&mut self) {
        let limit = self.newest_pts.saturating_sub(PENDING_AUDIO_SPAN);
        self.pending_audio.retain(|(_, p)| p.pts + p.duration > limit);
    }

    /// Writes audio held back while waiting for the first keyframe, now
    /// that it's known which of it ends before the recording starts.
    fn flush_pending_audio(&mut self) -> Result<()> {
        for (track, packet) in std::mem::take(&mut self.pending_audio) {
            self.push_audio(track, &packet)?;
        }
        Ok(())
    }

    /// Appends one sample to `mdat` and returns its table entry. `track`
    /// is its journal track number.
    fn write_sample(&mut self, packet: &Packet, track: u8) -> Result<PacketInfo> {
        let size = u32::try_from(packet.data.len()).context("sample larger than 4 GiB")?;
        self.broken = true;
        self.out.write_all(&packet.data)?;
        self.broken = false;
        let info = PacketInfo::new(packet, size, self.pos);
        self.pos += size as u64;
        if self.journal.is_some() {
            journal::push_record(&mut self.journal_pending, track, &info);
        }
        Ok(info)
    }
}

/// The sample tables for `moov`, built exactly as `write_mp4` builds them.
/// Video samples left out of the tables (`drop_hidden_video_tail`) stay in
/// `mdat`: their bytes are already on disk, between audio samples that
/// arrived after them, so the tables match a clip's but the file is no
/// smaller.
pub(super) fn build_tracks(
    video_params: &VideoParams,
    video: &[PacketInfo],
    audio_params: &[(u8, AudioParams)],
    audio: &mut [Vec<PacketInfo>],
) -> Result<Vec<Track>> {
    let Some(clip_start) = video.iter().map(|p| p.pts).min() else {
        bail!("recording has no video");
    };
    let mut tracks = vec![video_track(video_params, video, clip_start)?];
    for (i, ((_, params), packets)) in audio_params.iter().zip(audio).enumerate() {
        // Audio can arrive slightly out of pts order. Sorting the table
        // entries keeps each one's own file offset, so the bytes on disk
        // don't move.
        packets.sort_by_key(|p| p.pts);
        tracks.extend(audio_track(i, params, packets, clip_start)?);
    }
    drop_hidden_video_tail(&mut tracks);
    Ok(tracks)
}

/// Writes `moov` at `mdat_end` and patches the `mdat` size. Returns where
/// the file now ends.
pub(super) fn write_tail<W: Write + Seek>(
    out: &mut W,
    mdat_start: u64,
    mdat_end: u64,
    tracks: &[Track],
    times: MovieTimes,
) -> Result<u64> {
    out.seek(SeekFrom::Start(mdat_end))?;
    out.write_all(&moov_box(tracks, times))?;
    let file_end = out.stream_position()?;
    out.seek(SeekFrom::Start(mdat_start))?;
    out.write_all(&mdat_header(mdat_end - mdat_start))?;
    out.seek(SeekFrom::Start(file_end))?;
    out.flush()?;
    Ok(file_end)
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;
    use std::sync::Arc;

    use super::*;
    use crate::media::VideoCodec;
    use crate::mux::CodecConfig;

    /// An AV1 sequence header from SVT-AV1 (320x180), enough for `av1C`.
    const SEQ_OBU: &[u8] = &[
        0x0a, 0x0e, 0x02, 0x00, 0x00, 0x0d, 0x21, 0xe7, 0xf6, 0x62, 0x57, 0xc8, 0x80, 0x80, 0x80, 0x82,
    ];

    fn video() -> VideoParams {
        VideoParams {
            codec: VideoCodec::Av1,
            width: 320,
            height: 180,
            fps: 120,
            config: CodecConfig::Av1 { seq_obu: SEQ_OBU.to_vec() },
        }
    }

    fn audio_packet(pts: i64) -> Packet {
        Packet { stream: StreamId::Audio(0), pts, duration: 213_333, keyframe: true, data: Arc::from(&[1u8, 2, 3][..]) }
    }

    #[test]
    fn finish_without_video_fails() {
        let audio = vec![(0, AudioParams { sample_rate: 48_000, channels: 2, name: "Mix".into() })];
        let mut rec = Mp4Recorder::new(Cursor::new(Vec::new()), video(), audio).unwrap();
        rec.push(&audio_packet(0)).unwrap();
        // A non-keyframe is dropped, so there is still no video.
        rec.push(&Packet { stream: StreamId::Video, keyframe: false, ..audio_packet(10) }).unwrap();
        assert_eq!(rec.duration(), Duration::ZERO);
        assert!(rec.finish(MovieTimes::at(std::time::UNIX_EPOCH)).is_err());
    }

    #[test]
    fn pending_audio_is_bounded() {
        let mut rec = Mp4Recorder::new(Cursor::new(Vec::new()), video(), vec![(
            0,
            AudioParams { sample_rate: 48_000, channels: 2, name: "Mix".into() },
        )])
        .unwrap();
        for i in 0..1000 {
            rec.push(&audio_packet(i * 213_333)).unwrap();
        }
        let span = PENDING_AUDIO_SPAN / 213_333 + 2;
        assert!(rec.pending_audio.len() as i64 <= span, "{}", rec.pending_audio.len());
    }

    #[test]
    fn rejects_a_config_for_another_codec_up_front() {
        let wrong = VideoParams { codec: VideoCodec::Hevc, ..video() };
        assert!(Mp4Recorder::new(Cursor::new(Vec::new()), wrong, Vec::new()).is_err());
        let incomplete = VideoParams { codec: VideoCodec::Hevc, config: CodecConfig::Hevc(Default::default()), ..video() };
        assert!(Mp4Recorder::new(Cursor::new(Vec::new()), incomplete, Vec::new()).is_err());
    }

    #[test]
    fn rejects_bad_audio_params_up_front() {
        let audio = vec![(0, AudioParams { sample_rate: 47_999, channels: 2, name: "Mix".into() })];
        assert!(Mp4Recorder::new(Cursor::new(Vec::new()), video(), audio).is_err());
    }
}
