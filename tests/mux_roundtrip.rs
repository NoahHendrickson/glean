//! End-to-end check of the MP4 writer against ffmpeg: encode a real HEVC,
//! AV1 or H.264 + AAC source with ffmpeg, convert its video packets to samples as
//! the encoder wrapper does, feed them through the replay ring and the
//! muxer, then verify ffmpeg decodes our file to the exact same frames and
//! samples. The streaming recorder is held to the same bar.
//! Every check runs for every codec. Outside CI, skipped with a note if
//! ffmpeg/ffprobe aren't installed, or if ffmpeg lacks the encoder a codec's
//! source needs: libx265, libsvtav1 (and an AV1 decoder) or libx264.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

use reverie::media::{AudioParams, HNS_PER_SECOND, Packet, StreamId, VideoCodec, VideoParams};
use reverie::mux::aac::split_adts;
use reverie::mux::av1::{is_sync_sample, split_temporal_units};
use reverie::mux::hevc::split_access_units;
use reverie::mux::h264;
use reverie::mux::{Clip, MovieTimes, Mp4Recorder, SampleConverter, write_mp4};
use reverie::disk_ring::{DiskOptions, DiskRing, FileStore, WriteStats};
use reverie::ring::ReplayRing;

/// Pretend the clip was captured an arbitrary time after boot, like QPC.
const CLOCK_OFFSET: i64 = 123_456_789_012;

/// When the tests' clips are saved and their recordings made: arbitrary,
/// fixed times (2026-12-13 12:00:00 UTC, and an hour before), so each file
/// is the same every run.
const SAVED_UNIX: u64 = 1_797_163_200;

fn at(unix_seconds: u64) -> std::time::SystemTime {
    std::time::UNIX_EPOCH + std::time::Duration::from_secs(unix_seconds)
}

fn saved() -> MovieTimes {
    MovieTimes::at(at(SAVED_UNIX))
}

fn recorded() -> MovieTimes {
    MovieTimes { created: at(SAVED_UNIX - 3600), modified: at(SAVED_UNIX) }
}

/// How far live audio runs behind video: an audio packet arrives alongside
/// video whose pts is this much later.
const AUDIO_LAG: i64 = HNS_PER_SECOND * 150 / 1000;

/// Local runs can opt out of media coverage by leaving the tools off PATH.
/// In CI always run the real encode, probe and decode commands. A missing
/// binary, encoder or decoder then fails at the command that needs it.
fn can_test(codec: VideoCodec) -> bool {
    if std::env::var("REVERIE_REQUIRE_MEDIA").as_deref() == Ok("1") {
        return true;
    }
    for tool in ["ffmpeg", "ffprobe"] {
        if !Command::new(tool).arg("-version").output().is_ok_and(|o| o.status.success()) {
            eprintln!("{tool} unavailable; skipping");
            return false;
        }
    }
    let encoder = match codec {
        VideoCodec::Av1 => "libsvtav1",
        VideoCodec::Hevc => "libx265",
        VideoCodec::H264 => "libx264",
    };
    let encoders = Command::new("ffmpeg").args(["-hide_banner", "-encoders"]).output().unwrap();
    if !String::from_utf8_lossy(&encoders.stdout).contains(encoder) {
        eprintln!("ffmpeg lacks {encoder}; skipping");
        return false;
    }
    true
}

fn run(cmd: &mut Command) -> String {
    let out = cmd.output().unwrap_or_else(|e| panic!("could not run {cmd:?}: {e}"));
    assert!(
        out.status.success(),
        "{cmd:?} failed:\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).expect("utf8")
}

fn ffmpeg() -> Command {
    let mut c = Command::new("ffmpeg");
    c.args(["-hide_banner", "-loglevel", "error", "-y"]);
    c
}

struct Fixture {
    dir: PathBuf,
    src: PathBuf,
    /// Video converted to MP4 samples (as the encoder wrapper does) and
    /// audio, interleaved by timestamp.
    packets: Vec<Packet>,
    /// The video's parameters, with the codec config the conversion found.
    video: VideoParams,
    /// The video packets as the encoder emits them, before conversion.
    raw: Vec<Vec<u8>>,
}

fn tag(codec: VideoCodec) -> &'static str {
    codec.config_name()
}

fn fixture(name: &str, codec: VideoCodec) -> Fixture {
    let dir = std::env::temp_dir().join(format!("reverie-test-{name}-{}-{}", tag(codec), std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let src = dir.join("src.mp4");
    let video_args: &[&str] = match codec {
        VideoCodec::Av1 => &[
            "-c:v", "libsvtav1", "-preset", "10", "-pix_fmt", "yuv420p",
            // Key frames (closed GOPs, irefresh-type=2) every 60 frames and
            // the default random-access structure: 16-frame mini-GOPs with
            // hidden ALTREFs shown later by show_existing_frame, the shape
            // NVENC's AV1 B-frames take. BT.709 limited range, as NVENC
            // is told to write. lp=1: SVT-AV1 4.2's default threading
            // deadlocks when several tests encode at once.
            "-svtav1-params",
            "lp=1:keyint=60:irefresh-type=2:scd=0:color-primaries=bt709:transfer-characteristics=bt709:matrix-coefficients=bt709:color-range=studio",
        ],
        VideoCodec::Hevc => &[
            "-c:v", "libx265", "-pix_fmt", "yuv420p",
            // Closed GOPs (IDR keyframes), like NVENC produces.
            "-x265-params", "bframes=3:b-pyramid=1:keyint=60:min-keyint=60:scenecut=0:open-gop=0:log-level=error",
        ],
        VideoCodec::H264 => &[
            "-c:v", "libx264", "-profile:v", "high", "-pix_fmt", "yuv420p",
            // High profile, closed GOPs (IDR keyframes) and B-frames used
            // as references, like NVENC's H.264 with B-frames. BT.709
            // limited range in the stream, as NVENC is told to write.
            "-x264-params",
            "bframes=3:b-pyramid=normal:keyint=60:min-keyint=60:scenecut=0:open-gop=0:log-level=error:\
             colorprim=bt709:transfer=bt709:colormatrix=bt709:range=tv",
        ],
    };
    run(ffmpeg()
        .args([
            "-f", "lavfi", "-i", "testsrc2=size=320x180:rate=120",
            "-f", "lavfi", "-i", "sine=frequency=440:sample_rate=48000",
            "-f", "lavfi", "-i", "sine=frequency=880:sample_rate=48000",
            "-t", "4",
            "-map", "0:v", "-map", "1:a", "-map", "2:a",
        ])
        .args(video_args)
        .args(["-c:a", "aac", "-b:a", "192k", "-ac", "2", "-video_track_timescale", "120000"])
        .arg(&src));

    let aus = match codec {
        VideoCodec::Av1 => {
            // A raw low-overhead OBU stream, one temporal unit per packet,
            // each starting with a temporal delimiter (as NVENC emits).
            let raw_v = dir.join("v.obu");
            run(ffmpeg().arg("-i").arg(&src).args(["-map", "0:v", "-c", "copy", "-f", "obu"]).arg(&raw_v));
            split_temporal_units(&std::fs::read(&raw_v).unwrap()).unwrap()
        }
        VideoCodec::Hevc => {
            let raw_v = dir.join("v.hevc");
            run(ffmpeg().arg("-i").arg(&src).args(["-map", "0:v", "-c", "copy", "-bsf:v", "hevc_mp4toannexb", "-f", "hevc"]).arg(&raw_v));
            split_access_units(&std::fs::read(&raw_v).unwrap())
        }
        VideoCodec::H264 => {
            let raw_v = dir.join("v.h264");
            run(ffmpeg().arg("-i").arg(&src).args(["-map", "0:v", "-c", "copy", "-bsf:v", "h264_mp4toannexb", "-f", "h264"]).arg(&raw_v));
            h264::split_access_units(&std::fs::read(&raw_v).unwrap())
        }
    };
    let vinfo = probe_packets(&src, "v:0");
    assert_eq!(aus.len(), vinfo.len(), "access unit split must match ffprobe's packet count");
    if codec == VideoCodec::Av1 {
        // Our sync-sample test agrees with the encoder's key flags, and
        // temporal units are in presentation order.
        let ours: Vec<bool> = aus.iter().map(|tu| is_sync_sample(tu)).collect();
        let theirs: Vec<bool> = vinfo.iter().map(|&(_, key)| key).collect();
        assert_eq!(ours, theirs, "AV1 key frames");
        assert_eq!(ours.iter().filter(|&&k| k).count(), 8, "a key frame every 60 frames");
        assert!(vinfo.is_sorted_by_key(|&(pts, _)| pts), "AV1 packets are in presentation order");
    }

    let mut samples = SampleConverter::new(codec).unwrap();
    let mut video: Vec<Packet> = aus
        .iter()
        .zip(vinfo)
        .map(|(au, (pts, key))| Packet {
            stream: StreamId::Video,
            pts: pts + CLOCK_OFFSET,
            duration: HNS_PER_SECOND / 120,
            keyframe: key,
            data: Arc::from(samples.convert(au).unwrap()),
        })
        .collect();
    let video_params =
        VideoParams { codec, width: 320, height: 180, fps: 120, config: samples.new_config().expect("a codec config") };

    let mut audio: Vec<Packet> = Vec::new();
    for (track, sel) in [(0u8, "a:0"), (2u8, "a:1")] {
        let raw = dir.join(format!("a{track}.aac"));
        run(ffmpeg().arg("-i").arg(&src).args(["-map", &format!("0:{sel}"), "-c", "copy", "-f", "adts"]).arg(&raw));
        let bytes = std::fs::read(&raw).unwrap();
        let frames = split_adts(&bytes).unwrap();
        let info = probe_packets(&src, sel);
        assert_eq!(frames.len(), info.len());
        for (frame, (pts, _)) in frames.into_iter().zip(info) {
            audio.push(Packet {
                stream: StreamId::Audio(track),
                pts: pts + CLOCK_OFFSET,
                duration: 1024 * HNS_PER_SECOND / 48_000,
                keyframe: true,
                data: Arc::from(frame),
            });
        }
    }

    // Interleave the way live capture would deliver them: by timestamp.
    // Video stays in decode order relative to itself.
    let mut packets = Vec::new();
    let mut a = 0;
    audio.sort_by_key(|p| p.pts);
    for v in video.drain(..) {
        while a < audio.len() && audio[a].pts <= v.pts {
            packets.push(audio[a].clone());
            a += 1;
        }
        packets.push(v);
    }
    packets.extend(audio.drain(a..));
    Fixture { dir, src, packets, video: video_params, raw: aus }
}

/// Reorder fixture packets the way the live app delivers them to the
/// recorder: video in decode order, audio arriving `AUDIO_LAG` behind it,
/// and every seventh pair of a track's audio packets swapped, so audio is
/// slightly out of pts order.
fn live_order(packets: &[Packet]) -> Vec<Packet> {
    let video: Vec<&Packet> = packets.iter().filter(|p| p.stream == StreamId::Video).collect();
    let mut audio: Vec<Packet> = packets.iter().filter(|p| p.stream != StreamId::Video).cloned().collect();
    audio.sort_by_key(|p| p.pts);
    for track in [StreamId::Audio(0), StreamId::Audio(2)] {
        let idx: Vec<usize> = (0..audio.len()).filter(|&i| audio[i].stream == track).collect();
        for pair in idx.as_chunks::<2>().0.iter().skip(3).step_by(7) {
            audio.swap(pair[0], pair[1]);
        }
    }
    let mut out = Vec::with_capacity(packets.len());
    let mut a = 0;
    for v in video {
        while a < audio.len() && audio[a].pts + AUDIO_LAG <= v.pts {
            out.push(audio[a].clone());
            a += 1;
        }
        out.push(v.clone());
    }
    out.extend(audio.drain(a..));
    out
}

fn record(packets: &[Packet], out: &Path, video: &VideoParams) -> std::time::Duration {
    let mut rec = Mp4Recorder::new(std::fs::File::create(out).unwrap(), video.clone(), tracks()).unwrap();
    for p in packets {
        rec.push(p).unwrap();
    }
    let duration = rec.duration();
    rec.finish(recorded()).unwrap();
    duration
}

/// ffmpeg's error output from decoding every stream; empty when clean.
fn decode_errors(file: &Path) -> String {
    let out = ffmpeg().args(["-v", "error", "-i"]).arg(file).args(["-map", "0", "-f", "null", "-"]).output().unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8_lossy(&out.stderr).into_owned()
}

/// (start_time, duration) in seconds for each stream.
fn stream_times(file: &Path) -> Vec<(f64, f64)> {
    run(Command::new("ffprobe")
        .args(["-v", "error", "-show_entries", "stream=start_time,duration", "-of", "csv=p=0"])
        .arg(file))
    .lines()
    .map(|l| {
        let mut it = l.split(',').map(|v| v.parse::<f64>().unwrap());
        (it.next().unwrap(), it.next().unwrap())
    })
    .collect()
}

/// Every packet's timing as ffprobe reports it, per stream and in pts order,
/// so files with different mdat layouts compare equal when timing matches.
fn packet_timing(file: &Path) -> Vec<String> {
    let out = run(Command::new("ffprobe")
        .args(["-v", "error", "-show_entries", "packet=stream_index,pts,dts,duration,flags", "-of", "csv=p=0"])
        .arg(file));
    let mut rows: Vec<String> = out.lines().map(str::to_string).collect();
    rows.sort_by_key(|r| {
        let mut it = r.split(',');
        let stream: i64 = it.next().unwrap().parse().unwrap();
        (stream, it.next().unwrap().parse::<i64>().unwrap())
    });
    rows
}

/// The `creation_time` ffprobe reports for the file (from `mvhd`), then for
/// each stream (from its `mdhd`).
fn creation_times(file: &Path) -> Vec<String> {
    let mut times = Vec::new();
    for entries in ["format_tags=creation_time", "stream_tags=creation_time"] {
        let out =
            run(Command::new("ffprobe").args(["-v", "error", "-show_entries", entries, "-of", "csv=p=0"]).arg(file));
        times.extend(out.lines().map(|l| l.trim().to_string()));
    }
    times
}

/// (type, size) of each top-level box, checking the sizes cover the file.
fn top_level_boxes(file: &Path) -> Vec<(String, u64)> {
    let bytes = std::fs::read(file).unwrap();
    let mut boxes = Vec::new();
    let mut pos = 0usize;
    while pos < bytes.len() {
        let size32 = u32::from_be_bytes(bytes[pos..pos + 4].try_into().unwrap());
        let kind = String::from_utf8_lossy(&bytes[pos + 4..pos + 8]).into_owned();
        let size = match size32 {
            1 => u64::from_be_bytes(bytes[pos + 8..pos + 16].try_into().unwrap()),
            0 => (bytes.len() - pos) as u64,
            n => n as u64,
        };
        assert!(size >= 8, "bad size {size} for {kind} at {pos}");
        boxes.push((kind, size));
        pos += size as usize;
    }
    assert_eq!(pos, bytes.len(), "boxes must end exactly at the end of the file: {boxes:?}");
    boxes
}

/// (pts in HNS, keyframe) for each packet of a stream, in file (decode) order.
fn probe_packets(file: &Path, sel: &str) -> Vec<(i64, bool)> {
    let out = run(Command::new("ffprobe")
        .args(["-v", "error", "-select_streams", sel, "-show_entries", "packet=pts_time,flags", "-of", "csv=p=0"])
        .arg(file));
    out.lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| {
            let mut parts = l.split(',');
            let pts: f64 = parts.next().unwrap().parse().unwrap();
            let flags = parts.next().unwrap_or("");
            ((pts * HNS_PER_SECOND as f64).round() as i64, flags.contains('K'))
        })
        .collect()
}

fn video_frame_hashes(file: &Path) -> Vec<String> {
    let out = run(ffmpeg().arg("-i").arg(file).args(["-map", "0:v", "-f", "framemd5", "-"]));
    out.lines().filter(|l| !l.starts_with('#')).map(|l| l.rsplit(',').next().unwrap().trim().to_string()).collect()
}

fn audio_md5(file: &Path, sel: &str) -> String {
    run(ffmpeg().arg("-i").arg(file).args(["-map", &format!("0:{sel}"), "-f", "md5", "-"]))
}

fn tracks() -> Vec<(u8, AudioParams)> {
    vec![
        (0, AudioParams { sample_rate: 48_000, channels: 2, name: "Mix".into() }),
        (1, AudioParams { sample_rate: 48_000, channels: 2, name: "Game".into() }), // no packets: skipped
        (2, AudioParams { sample_rate: 48_000, channels: 2, name: "Mic".into() }),
    ]
}

/// One `#[test]` per codec for each check.
macro_rules! every_codec {
    ($check:ident: $hevc:ident, $av1:ident, $h264:ident) => {
        #[test]
        fn $hevc() {
            $check(VideoCodec::Hevc);
        }
        #[test]
        fn $av1() {
            $check(VideoCodec::Av1);
        }
        #[test]
        fn $h264() {
            $check(VideoCodec::H264);
        }
    };
}

every_codec!(full_clip_decodes_identically: full_clip_decodes_identically_hevc, full_clip_decodes_identically_av1, full_clip_decodes_identically_h264);
every_codec!(ring_snapshot_clip_is_clean: ring_snapshot_clip_is_clean_hevc, ring_snapshot_clip_is_clean_av1, ring_snapshot_clip_is_clean_h264);
every_codec!(recorder_full_source_decodes_identically: recorder_full_source_decodes_identically_hevc, recorder_full_source_decodes_identically_av1, recorder_full_source_decodes_identically_h264);
every_codec!(recorder_started_mid_stream_is_clean: recorder_started_mid_stream_is_clean_hevc, recorder_started_mid_stream_is_clean_av1, recorder_started_mid_stream_is_clean_h264);
every_codec!(recorder_writes_moov_after_mdat: recorder_writes_moov_after_mdat_hevc, recorder_writes_moov_after_mdat_av1, recorder_writes_moov_after_mdat_h264);
every_codec!(clip_ends_with_its_audio: clip_ends_with_its_audio_hevc, clip_ends_with_its_audio_av1, clip_ends_with_its_audio_h264);
every_codec!(disk_clip_is_byte_identical: disk_clip_is_byte_identical_hevc, disk_clip_is_byte_identical_av1, disk_clip_is_byte_identical_h264);
every_codec!(recorder_late_track_stays_in_sync: recorder_late_track_stays_in_sync_hevc, recorder_late_track_stays_in_sync_av1, recorder_late_track_stays_in_sync_h264);

/// A recording's own tracks (Game, PC sounds, Mic with the defaults) are
/// only captured once the recording starts, so their first packet can come
/// after the video's first frame. The edit list's empty lead-in places it
/// at its real time: the track starts late, in sync, instead of being
/// pulled forward to time zero.
fn recorder_late_track_stays_in_sync(codec: VideoCodec) {
    if !can_test(codec) {
        return;
    }
    let fx = fixture("late-track", codec);
    let video_start = fx.packets.iter().find(|p| p.stream == StreamId::Video).unwrap().pts;
    let late = HNS_PER_SECOND / 10;
    // The mic track (stream 2) begins 100 ms into the recording, give or
    // take where its frames fall.
    let packets: Vec<Packet> = live_order(&fx.packets)
        .into_iter()
        .filter(|p| p.stream != StreamId::Audio(2) || p.pts >= video_start + late)
        .collect();
    let first_mic = packets.iter().filter(|p| p.stream == StreamId::Audio(2)).map(|p| p.pts).min().unwrap();
    let out = fx.dir.join("recording.mp4");
    record(&packets, &out, &fx.video);

    let errs = decode_errors(&out);
    assert!(errs.is_empty(), "{errs}");
    let rows = stream_times(&out);
    assert_eq!(rows.len(), 3, "{rows:?}");
    // Video and Mix start at zero; Mic where its first frame was captured.
    let mic_start = (first_mic - video_start) as f64 / HNS_PER_SECOND as f64;
    assert!(rows[0].0.abs() < 0.001 && rows[1].0.abs() < 0.001, "{rows:?}");
    assert!((rows[2].0 - mic_start).abs() < 0.0015, "mic starts at {} not {mic_start}: {rows:?}", rows[2].0);
    // Every mic packet is presented at its own capture time.
    let mic = probe_packets(&out, "a:1");
    let want: Vec<i64> = {
        let mut p: Vec<i64> = packets.iter().filter(|p| p.stream == StreamId::Audio(2)).map(|p| p.pts - video_start).collect();
        p.sort();
        p
    };
    assert_eq!(mic.len(), want.len());
    for ((got, _), want) in mic.iter().zip(&want) {
        assert!((got - want).abs() <= 10_000, "mic packet at {got} HNS, captured at {want}");
    }
    // And the mix is untouched.
    assert_eq!(audio_md5(&out, "a:0"), audio_md5(&fx.src, "a:0"));
    let _ = std::fs::remove_dir_all(&fx.dir);
}

/// A clip saved from the SSD buffer is the same file, byte for byte, as one
/// saved from the RAM ring that saw the same packets: with the buffer file
/// wrapped, and with the clip's newest packets still in RAM (staging) or
/// on disk.
fn disk_clip_is_byte_identical(codec: VideoCodec) {
    if !can_test(codec) {
        return;
    }
    let fx = fixture("disk", codec);
    let packets = live_order(&fx.packets);
    let total: usize = packets.iter().map(|p| p.size()).sum();
    // Small blocks, and a file holding about 3 of the source's 4 s: it
    // wraps, but still holds the 1.5 s ring plus a GOP.
    let block = 4096;
    let capacity = ((total * 3 / 4).div_ceil(block) * block) as u64;
    let path = fx.dir.join("replay.buf");
    let writer = std::fs::OpenOptions::new().read(true).write(true).create(true).truncate(true).open(&path).unwrap();
    let reader = std::fs::File::open(&path).unwrap();
    let store = Arc::new(FileStore::new(writer, reader, capacity, 4096));
    let stats = Arc::new(WriteStats::new(|| 0));
    let opts = DiskOptions { block, queue_blocks: 1 << 16 };
    let dur = HNS_PER_SECOND * 3 / 2;
    let mut disk = DiskRing::new(store, dur, opts, stats.clone()).unwrap();
    let mut ram = ReplayRing::new(dur, usize::MAX);

    let audio = tracks();
    let video = fx.video.clone();
    let mp4 = |clip: &[Packet]| {
        let mut out = Vec::new();
        write_mp4(&mut out, &Clip { video: &video, audio: &audio, packets: clip, times: saved() }).unwrap();
        out
    };
    // Saving from the SSD streams each payload from the file (or the blocks
    // still in RAM) straight into the MP4.
    let streamed = |disk: &DiskRing| {
        let mut out = Vec::new();
        disk.clip(HNS_PER_SECOND).write_mp4(&mut out, &video, &audio, saved()).unwrap();
        out
    };
    let mut compared = 0;
    for (i, p) in packets.iter().enumerate() {
        disk.push(p).unwrap();
        ram.push(p.clone());
        // Every so often, once there is video to clip: once straight away
        // (newest blocks still queued or staged), once after the writer
        // caught up.
        if i > 0 && i % 150 == 0 {
            let want = ram.snapshot(HNS_PER_SECOND);
            if !want.iter().any(|p| p.stream == StreamId::Video) {
                continue;
            }
            let from_ram = mp4(&want);
            assert!(streamed(&disk) == from_ram, "differs at packet {i}");
            assert!(mp4(&disk.clip(HNS_PER_SECOND).read().unwrap()) == from_ram, "differs at packet {i}");
            disk.wait_written();
            assert!(streamed(&disk) == from_ram, "differs at packet {i}");
            compared += 1;
        }
    }
    assert!(compared >= 3, "{compared}");
    assert!(stats.session() > capacity, "the buffer file should have wrapped");
    disk.wait_written();
    let out = fx.dir.join("disk.mp4");
    let bytes = streamed(&disk);
    assert!(bytes == mp4(&ram.snapshot(HNS_PER_SECOND)));
    std::fs::write(&out, &bytes).unwrap();
    assert_eq!(decode_errors(&out), "");
    disk.shutdown();
    let _ = std::fs::remove_dir_all(&fx.dir);
}

fn full_clip_decodes_identically(codec: VideoCodec) {
    if !can_test(codec) {
        return;
    }
    let fx = fixture("full", codec);
    let out = fx.dir.join("out.mp4");
    let audio = tracks();
    let video = fx.video.clone();
    write_mp4(
        std::io::BufWriter::new(std::fs::File::create(&out).unwrap()),
        &Clip { video: &video, audio: &audio, packets: &fx.packets, times: saved() },
    )
    .unwrap();

    let bytes = std::fs::read(&out).unwrap();
    let has = |needle: &[u8]| bytes.windows(needle.len()).any(|w| w == needle);
    assert!(has(b"colr"));
    // nclx BT.709 (1, 1, 1), limited range, whatever the stream itself says
    // (newer ffprobe builds report the stream's own colour over colr).
    assert!(has(b"colrnclx\0\x01\0\x01\0\x01\0"), "colr is BT.709 limited");
    if codec == VideoCodec::Av1 {
        assert!(has(b"av1C") && has(b"av01"));
        // Temporal units are in presentation order: no composition offsets.
        assert!(!has(b"ctts"));
        // The source really has hidden frames shown later, like NVENC's
        // AV1 B-frames: some temporal units hold two frames (a hidden one
        // and a shown one), others only a show_existing_frame header.
        let units: Vec<&Packet> = fx.packets.iter().filter(|p| p.stream == StreamId::Video).collect();
        let frames = |p: &Packet| {
            reverie::mux::av1::parse_obus(&p.data)
                .unwrap()
                .iter()
                .filter(|o| matches!(o.obu_type, reverie::mux::av1::OBU_FRAME | reverie::mux::av1::OBU_FRAME_HEADER))
                .count()
        };
        assert!(units.iter().any(|p| frames(p) >= 2), "no hidden frames in the fixture");
        assert!(units.iter().any(|p| p.data.len() < 16 && frames(p) == 1), "no show_existing_frame units");
    }

    let src_frames = video_frame_hashes(&fx.src);
    let out_frames = video_frame_hashes(&out);
    assert_eq!(src_frames.len(), 480);
    assert_eq!(out_frames, src_frames, "every decoded video frame must match");
    assert_eq!(audio_md5(&out, "a:0"), audio_md5(&fx.src, "a:0"), "mix track samples");
    assert_eq!(audio_md5(&out, "a:1"), audio_md5(&fx.src, "a:1"), "mic track samples");

    let streams = run(Command::new("ffprobe")
        .args(["-v", "error", "-show_entries", "stream=codec_name,codec_tag_string,width,height,avg_frame_rate,color_range,color_space,color_transfer,color_primaries:stream_tags=handler_name:stream_disposition=default", "-of", "compact"])
        .arg(&out));
    match codec {
        VideoCodec::Av1 => {
            assert!(streams.contains("codec_name=av1") && streams.contains("codec_tag_string=av01"), "{streams}")
        }
        VideoCodec::Hevc => {
            assert!(streams.contains("codec_name=hevc") && streams.contains("codec_tag_string=hvc1"), "{streams}")
        }
        VideoCodec::H264 => {
            assert!(streams.contains("codec_name=h264") && streams.contains("codec_tag_string=avc1"), "{streams}");
            assert!(has(b"avcC") && has(b"ctts"), "avcC, and composition offsets for the B-frames");
        }
    }
    // The colr box: BT.709, limited range.
    for want in ["color_range=tv", "color_space=bt709", "color_transfer=bt709", "color_primaries=bt709"] {
        assert!(streams.contains(want), "{want} in {streams}");
    }
    assert!(streams.contains("width=320") && streams.contains("height=180"), "{streams}");
    assert!(streams.contains("avg_frame_rate=120/1"), "{streams}");
    assert!(streams.contains("handler_name=Mix") && streams.contains("handler_name=Mic"), "{streams}");
    assert_eq!(streams.matches("codec_name=aac").count(), 2, "{streams}");
    // ffmpeg reads mvhd's and every mdhd's creation time: the save time.
    assert_eq!(creation_times(&out), ["2026-12-13T12:00:00.000000Z"; 4], "format, then each stream");

    let _ = std::fs::remove_dir_all(&fx.dir);
}

fn ring_snapshot_clip_is_clean(codec: VideoCodec) {
    if !can_test(codec) {
        return;
    }
    let fx = fixture("ring", codec);
    // A 3 s ring over a 4 s stream, then ask for the last 1.5 s.
    let mut ring = ReplayRing::new(3 * HNS_PER_SECOND, usize::MAX);
    for p in &fx.packets {
        ring.push(p.clone());
    }
    let clip_packets = ring.snapshot(HNS_PER_SECOND * 3 / 2);
    let n_video = clip_packets.iter().filter(|p| p.stream == StreamId::Video).count();
    let out = fx.dir.join("clip.mp4");
    let audio = tracks();
    let video = fx.video.clone();
    write_mp4(
        std::fs::File::create(&out).unwrap(),
        &Clip { video: &video, audio: &audio, packets: &clip_packets, times: saved() },
    )
    .unwrap();

    // Decodes with no errors at all.
    let errs = ffmpeg().args(["-v", "error", "-i"]).arg(&out).args(["-map", "0", "-f", "null", "-"]).output().unwrap();
    assert!(errs.status.success() && errs.stderr.is_empty(), "{}", String::from_utf8_lossy(&errs.stderr));

    // Every buffered frame is presented, and the clip's video frames are
    // exactly the source's frames from the keyframe onward.
    let src_frames = video_frame_hashes(&fx.src);
    let out_frames = video_frame_hashes(&out);
    assert_eq!(out_frames.len(), n_video);
    assert_eq!(out_frames[..], src_frames[src_frames.len() - n_video..]);

    // Audio and video line up: both start at 0 and durations agree.
    let durs = run(Command::new("ffprobe")
        .args(["-v", "error", "-show_entries", "stream=start_time,duration", "-of", "csv=p=0"])
        .arg(&out));
    let rows: Vec<(f64, f64)> = durs
        .lines()
        .map(|l| {
            let mut it = l.split(',').map(|v| v.parse::<f64>().unwrap());
            (it.next().unwrap(), it.next().unwrap())
        })
        .collect();
    assert_eq!(rows.len(), 3, "{durs}");
    for (start, dur) in &rows {
        assert!(start.abs() < 0.001, "stream start {start} in {durs}");
        assert!((dur - rows[0].1).abs() < 0.03, "durations differ: {durs}");
    }
    assert!(rows[0].1 >= 1.5 && rows[0].1 < 1.5 + 0.5 + 0.01, "{durs}");

    let _ = std::fs::remove_dir_all(&fx.dir);
}

fn recorder_full_source_decodes_identically(codec: VideoCodec) {
    if !can_test(codec) {
        return;
    }
    let fx = fixture("recorder", codec);
    let out = fx.dir.join("recording.mp4");
    let duration = record(&live_order(&fx.packets), &out, &fx.video);
    // 480 frames at 120 fps; the fixture's pts are rounded to microseconds.
    assert!((duration.as_secs_f64() - 4.0).abs() < 0.001, "{duration:?}");

    let src_frames = video_frame_hashes(&fx.src);
    assert_eq!(src_frames.len(), 480);
    assert_eq!(video_frame_hashes(&out), src_frames, "every decoded video frame must match");
    assert_eq!(audio_md5(&out, "a:0"), audio_md5(&fx.src, "a:0"), "mix track samples");
    assert_eq!(audio_md5(&out, "a:1"), audio_md5(&fx.src, "a:1"), "mic track samples");

    // Same timing, track ids and dispositions as `write_mp4` gives the same
    // packets; only the byte layout differs.
    let clip = fx.dir.join("clip.mp4");
    let audio = tracks();
    let video = fx.video.clone();
    write_mp4(
        std::fs::File::create(&clip).unwrap(),
        &Clip { video: &video, audio: &audio, packets: &fx.packets, times: saved() },
    )
    .unwrap();
    assert_eq!(packet_timing(&out), packet_timing(&clip));
    let streams = |f: &Path| {
        run(Command::new("ffprobe")
            .args(["-v", "error", "-show_entries", "stream=index,id,start_time,duration,nb_frames:stream_tags=handler_name:stream_disposition=default", "-of", "compact"])
            .arg(f))
    };
    assert_eq!(streams(&out), streams(&clip));
    // A recording is created when it started (an hour before it finished).
    assert_eq!(creation_times(&out), ["2026-12-13T11:00:00.000000Z"; 4], "format, then each stream");

    let _ = std::fs::remove_dir_all(&fx.dir);
}

fn recorder_started_mid_stream_is_clean(codec: VideoCodec) {
    if !can_test(codec) {
        return;
    }
    let fx = fixture("recorder-mid", codec);
    let packets = live_order(&fx.packets);
    // Start at the 100th video packet, which is mid-GOP (keyint is 60).
    let video_pos: Vec<usize> = (0..packets.len()).filter(|&i| packets[i].stream == StreamId::Video).collect();
    let start = video_pos[100];
    assert!(!packets[start].keyframe);
    let first_key = video_pos[100..].iter().map(|&i| &packets[i]).find(|p| p.keyframe).unwrap();
    let n_video = packets[start..].iter().filter(|p| p.stream == StreamId::Video).skip_while(|p| !p.keyframe).count();

    let out = fx.dir.join("recording.mp4");
    record(&packets[start..], &out, &fx.video);

    let errs = decode_errors(&out);
    assert!(errs.is_empty(), "{errs}");

    // Frames before the first keyframe are dropped; the rest are exactly the
    // source's frames from that keyframe on.
    let src_frames = video_frame_hashes(&fx.src);
    let skipped = fx.packets.iter().filter(|p| p.stream == StreamId::Video && p.pts < first_key.pts).count();
    let out_frames = video_frame_hashes(&out);
    assert_eq!(out_frames.len(), n_video);
    assert_eq!(out_frames[..], src_frames[skipped..]);

    let rows = stream_times(&out);
    assert_eq!(rows.len(), 3, "{rows:?}");
    for (start, dur) in &rows {
        assert!(start.abs() < 0.001, "stream start {start} in {rows:?}");
        assert!((dur - rows[0].1).abs() < 0.03, "durations differ: {rows:?}");
    }

    let _ = std::fs::remove_dir_all(&fx.dir);
}

fn recorder_writes_moov_after_mdat(codec: VideoCodec) {
    if !can_test(codec) {
        return;
    }
    let fx = fixture("recorder-layout", codec);
    let out = fx.dir.join("recording.mp4");
    record(&live_order(&fx.packets), &out, &fx.video);

    // The overlay's duration reader finds moov after mdat and agrees with
    // ffprobe (which reports the same mvhd value, rounded to microseconds).
    let read = reverie::mux::mp4_duration(&out).expect("duration").as_secs_f64();
    let probed: f64 = run(Command::new("ffprobe")
        .args(["-v", "error", "-show_entries", "format=duration", "-of", "csv=p=0"])
        .arg(&out))
    .trim()
    .parse()
    .unwrap();
    assert!((read - probed).abs() < 0.001, "{read} vs ffprobe {probed}");

    let boxes = top_level_boxes(&out);
    let kinds: Vec<&str> = boxes.iter().map(|(k, _)| k.as_str()).collect();
    assert_eq!(kinds, ["ftyp", "mdat", "moov"], "{boxes:?}");
    // The mdat size was patched: it holds every sample byte and nothing else.
    let payload: u64 = fx
        .packets
        .iter()
        .filter(|p| p.stream != StreamId::Audio(1))
        .map(|p| p.size() as u64)
        .sum();
    assert_eq!(boxes[1].1, 16 + payload, "{boxes:?}");

    let _ = std::fs::remove_dir_all(&fx.dir);
}

/// Live audio runs ~150 ms behind the video, so a clip's newest audio ends
/// before its newest video. The video's edit list then ends with the audio,
/// and only the frames presented before the last audio sample ends are
/// shown. The HEVC fixture has B-frames (samples out of presentation
/// order): every sample stays in the file, as frames past the cut can be
/// references for frames before it. AV1 samples are in presentation order
/// (the fixture's hidden ALTREFs included), so the samples past the cut are
/// left out of the file instead, and what is shown is the same. A gap too
/// big to be lag (the audio stalled) is left alone.
fn clip_ends_with_its_audio(codec: VideoCodec) {
    if !can_test(codec) {
        return;
    }
    let fx = fixture("audio-end", codec);
    let video_end = fx.packets.iter().filter(|p| p.stream == StreamId::Video).map(|p| p.pts + p.duration).max().unwrap();
    let clip_start = fx.packets.iter().filter(|p| p.stream == StreamId::Video).map(|p| p.pts).min().unwrap();
    let src_frames = video_frame_hashes(&fx.src);
    let audio = tracks();
    let video = fx.video.clone();

    for (lag, trimmed) in [(AUDIO_LAG, true), (HNS_PER_SECOND / 5, true), (HNS_PER_SECOND * 3 / 2, false)] {
        // The audio a live capture wouldn't have delivered yet.
        let packets: Vec<Packet> = fx
            .packets
            .iter()
            .filter(|p| p.stream == StreamId::Video || p.pts + p.duration <= video_end - lag)
            .cloned()
            .collect();
        let audio_end = packets.iter().filter(|p| p.stream != StreamId::Video).map(|p| p.pts + p.duration).max().unwrap();
        let out = fx.dir.join(format!("lag-{lag}.mp4"));
        let clip = Clip { video: &video, audio: &audio, packets: &packets, times: saved() };
        write_mp4(std::fs::File::create(&out).unwrap(), &clip).unwrap();

        let errs = decode_errors(&out);
        assert!(errs.is_empty(), "{errs}");
        let n_video = packets.iter().filter(|p| p.stream == StreamId::Video).count();
        let stored = probe_packets(&out, "v:0").len();

        let out_frames = video_frame_hashes(&out);
        assert_eq!(out_frames[..], src_frames[..out_frames.len()], "presented frames are the source's, in order");
        let rows = stream_times(&out);
        if trimmed {
            // The frames that start before the audio ends (to the movie's
            // 1 ms precision).
            let end_ms = ((audio_end - clip_start) as f64 / 10_000.0).round();
            let expected = packets
                .iter()
                .filter(|p| p.stream == StreamId::Video && (((p.pts - clip_start) as f64) / 10_000.0) < end_ms)
                .count();
            assert_eq!(out_frames.len(), expected);
            assert!(out_frames.len() < n_video, "nothing was cut");
            for (_, dur) in &rows {
                assert!((dur - rows[0].1).abs() < 0.01, "video and audio must end together: {rows:?}");
            }
            if codec == VideoCodec::Av1 {
                // Only the shown samples are in the file: mdat holds them
                // and the audio, and nothing else.
                assert_eq!(stored, expected, "the samples past the cut are left out");
                let kept: u64 = packets
                    .iter()
                    .filter(|p| p.stream == StreamId::Video)
                    .take(expected)
                    .chain(packets.iter().filter(|p| matches!(p.stream, StreamId::Audio(0 | 2))))
                    .map(|p| p.size() as u64)
                    .sum();
                let mdat = top_level_boxes(&out).into_iter().find(|(k, _)| k == "mdat").unwrap().1;
                assert_eq!(mdat, 16 + kept);
            } else {
                assert_eq!(stored, n_video, "with B-frames every sample stays in the file");
            }
        } else {
            assert_eq!(stored, n_video);
            assert_eq!(out_frames.len(), n_video, "a stalled audio track must not cut the video");
        }
    }

    let _ = std::fs::remove_dir_all(&fx.dir);
}

/// The regrouping the NVENC wrapper applies to AV1 output, on a real
/// stream with hidden frames: however the encoder splits or batches its
/// buffers (one coded frame per buffer, or several units per buffer), the
/// same temporal units come back, in order.
#[test]
fn av1_regrouping_restores_temporal_units() {
    if !can_test(VideoCodec::Av1) {
        return;
    }
    use reverie::mux::av1::{OBU_FRAME, OBU_FRAME_HEADER, TemporalUnits, parse_obus};
    let fx = fixture("regroup", VideoCodec::Av1);
    let units = fx.raw.clone();

    // One buffer per coded frame: split each unit before every frame after
    // its first, so a hidden ALTREF arrives alone.
    let mut per_frame: Vec<Vec<u8>> = Vec::new();
    for unit in &units {
        let mut cut = 0;
        let mut seen_frame = false;
        for obu in parse_obus(unit).unwrap() {
            if matches!(obu.obu_type, OBU_FRAME | OBU_FRAME_HEADER) {
                if seen_frame {
                    per_frame.push(unit[cut..obu.offset].to_vec());
                    cut = obu.offset;
                }
                seen_frame = true;
            }
        }
        per_frame.push(unit[cut..].to_vec());
    }
    assert!(per_frame.len() > units.len());
    // Three units per buffer.
    let batched: Vec<Vec<u8>> = units.chunks(3).map(|c| c.concat()).collect();

    for buffers in [per_frame, batched] {
        let mut tus = TemporalUnits::default();
        let mut out = Vec::new();
        for b in &buffers {
            out.extend(tus.push(b).unwrap());
        }
        assert_eq!(tus.pending(), 0);
        assert_eq!(out.len(), units.len());
        assert!(out == units, "regrouped units differ");
        let keys = out.iter().filter(|u| is_sync_sample(u)).count();
        assert_eq!(keys, 8);

        let mut converter = SampleConverter::new(VideoCodec::Av1).unwrap();
        let mut units = TemporalUnits::default();
        let mut expected = fx.packets.iter().filter(|packet| packet.stream == StreamId::Video);
        for buffer in &buffers {
            for sample in converter.convert_av1_buffer(&mut units, buffer).unwrap() {
                let packet = expected.next().expect("unexpected extra sample");
                assert!(sample.as_slice() == packet.data.as_ref(), "sample differs at {}", packet.pts);
                assert_eq!(is_sync_sample(&sample), packet.keyframe);
            }
        }
        assert!(expected.next().is_none());
        assert_eq!(units.pending(), 0);
        assert_eq!(converter.new_config(), Some(fx.video.config.clone()));
        assert!(converter.new_config().is_none());
    }
    let _ = std::fs::remove_dir_all(&fx.dir);
}

every_codec!(tracks_follow_the_layout: tracks_follow_the_layout_hevc, tracks_follow_the_layout_av1, tracks_follow_the_layout_h264);

/// The replay buffer and the recording tap carry every audio stream either
/// layout needs. Each file gets only its own layout's streams, in the
/// layout's order (not by stream index), and streams it doesn't list are
/// dropped, by `write_mp4` and `Mp4Recorder` alike.
fn tracks_follow_the_layout(codec: VideoCodec) {
    if !can_test(codec) {
        return;
    }
    let fx = fixture("layout-order", codec);
    // Five streams, as the audio thread can produce: copies of the
    // fixture's two tracks stand in for the others.
    let mut packets = Vec::new();
    for p in &fx.packets {
        packets.push(p.clone());
        let copies: &[u8] = match p.stream {
            StreamId::Audio(0) => &[3],
            StreamId::Audio(2) => &[1, 4],
            _ => &[],
        };
        packets.extend(copies.iter().map(|&n| Packet { stream: StreamId::Audio(n), ..p.clone() }));
    }
    let track = |n: u8, name: &str| (n, AudioParams { sample_rate: 48_000, channels: 2, name: name.into() });
    // Mix + separate: Mix, Game, PC sounds, Mic. Stream 3 (PC sound) isn't
    // in it.
    let layout = vec![track(0, "Mix"), track(1, "Game"), track(4, "PC sounds"), track(2, "Mic")];
    let names = |file: &Path| -> Vec<String> {
        run(Command::new("ffprobe")
            .args(["-v", "error", "-select_streams", "a", "-show_entries", "stream_tags=handler_name", "-of", "csv=p=0"])
            .arg(file))
        .lines()
        .map(|l| l.trim().to_string())
        .collect()
    };
    let video = fx.video.clone();

    let clip = fx.dir.join("clip.mp4");
    let layout_clip = Clip { video: &video, audio: &layout, packets: &packets, times: saved() };
    write_mp4(std::fs::File::create(&clip).unwrap(), &layout_clip).unwrap();
    let recording = fx.dir.join("recording.mp4");
    let mut rec = Mp4Recorder::new(std::fs::File::create(&recording).unwrap(), fx.video.clone(), layout.clone()).unwrap();
    for p in live_order(&packets) {
        rec.push(&p).unwrap();
    }
    rec.finish(recorded()).unwrap();

    for file in [&clip, &recording] {
        assert_eq!(names(file), ["Mix", "Game", "PC sounds", "Mic"], "{}", file.display());
        let errs = decode_errors(file);
        assert!(errs.is_empty(), "{errs}");
        // Each track holds its own stream: Mix is the source's first track,
        // and the rest are copies of its second.
        assert_eq!(audio_md5(file, "a:0"), audio_md5(&fx.src, "a:0"));
        for sel in ["a:1", "a:2", "a:3"] {
            assert_eq!(audio_md5(file, sel), audio_md5(&fx.src, "a:1"), "{sel}");
        }
    }
    let _ = std::fs::remove_dir_all(&fx.dir);
}

every_codec!(recording_cut_short_is_recovered: recording_cut_short_is_recovered_hevc, recording_cut_short_is_recovered_av1, recording_cut_short_is_recovered_h264);

/// A recording cut short by a crash (nothing flushed after the last
/// checkpoint, no `moov`) is rebuilt from its journal: it decodes cleanly,
/// its frames are exactly the source's first frames, and every frame the
/// journal reached is kept. Cutting the file mid-sample, as a power cut
/// might, loses only that sample and what follows.
fn recording_cut_short_is_recovered(codec: VideoCodec) {
    use std::io::{BufWriter, Seek, SeekFrom, Write};
    if !can_test(codec) {
        return;
    }
    let fx = fixture("recovery", codec);
    let packets = live_order(&fx.packets);
    let src_frames = video_frame_hashes(&fx.src);
    let part = fx.dir.join("recording.mp4.part");
    let journal_path = fx.dir.join("recording.mp4.journal");

    let journal = BufWriter::new(std::fs::File::create(&journal_path).unwrap());
    let out = BufWriter::new(std::fs::File::create(&part).unwrap());
    let mut rec = Mp4Recorder::with_journal(out, Box::new(journal), fx.video.clone(), tracks()).unwrap();
    // Checkpoint every 50 packets up to about 60% of the source, then keep
    // writing past the last checkpoint and "crash": `forget` skips every
    // flush, as a killed process would.
    let cut = packets.len() * 3 / 5;
    let mut checkpointed_video = 0;
    for (i, p) in packets[..cut].iter().enumerate() {
        rec.push(p).unwrap();
        if i % 50 == 49 {
            rec.checkpoint().unwrap();
            checkpointed_video = packets[..=i].iter().filter(|p| p.stream == StreamId::Video).count();
        }
    }
    for p in &packets[cut..cut + 40] {
        rec.push(p).unwrap();
    }
    std::mem::forget(rec);
    assert!(checkpointed_video > 100, "{checkpointed_video}");

    let recover = |part: &Path| {
        let journal = std::fs::read(&journal_path).unwrap();
        let mut file = std::fs::OpenOptions::new().read(true).write(true).open(part).unwrap();
        let r = reverie::mux::recover_recording(&mut file, &journal, recorded()).unwrap().expect("video was kept");
        file.set_len(r.len).unwrap();
        r
    };
    let r = recover(&part);
    // Recovery takes its times from the caller, as finishing does.
    assert_eq!(creation_times(&part)[0], "2026-12-13T11:00:00.000000Z");
    let errs = decode_errors(&part);
    assert!(errs.is_empty(), "{errs}");
    // The checkpoint flushed every sample before it, and the BufWriter may
    // have written some after it; the journal lists only the former. Shown
    // frames end with the audio, which lags (see `clip_ends_with_its_audio`),
    // and are exactly the source's first ones.
    let stored = probe_packets(&part, "v:0").len();
    let frames = video_frame_hashes(&part);
    if codec == VideoCodec::Av1 {
        // In presentation order: the samples hidden after the audio's end
        // are left out of the tables (their bytes stay in mdat).
        assert_eq!(stored, frames.len(), "only the shown samples are listed");
    } else {
        assert_eq!(stored, checkpointed_video, "every journaled sample is kept");
    }
    assert!(frames.len() + 30 > checkpointed_video, "{} of {checkpointed_video}", frames.len());
    assert_eq!(frames[..], src_frames[..frames.len()]);
    // The length reported kept is what the file plays (its mvhd), not the
    // video journaled: it ends with the audio, inside the last shown frame.
    assert_eq!(Some(r.duration), reverie::mux::mp4_duration(&part));
    let kept = r.duration.as_secs_f64();
    let shown = frames.len() as f64 / 120.0;
    assert!(kept > shown - 1.0 / 120.0 && kept <= shown + 0.001, "{kept} s for {} frames", frames.len());
    assert!(kept < checkpointed_video as f64 / 120.0, "{kept} s for {checkpointed_video} frames journaled");
    let rows = stream_times(&part);
    assert!(rows.len() >= 2, "{rows:?}");
    for (_, dur) in &rows {
        assert!((dur - rows[0].1).abs() < 0.2, "track lengths differ: {rows:?}");
    }
    assert_eq!(top_level_boxes(&part).iter().map(|(k, _)| k.as_str()).collect::<Vec<_>>(), ["ftyp", "mdat", "moov"]);

    // A file cut in the middle of a sample. Start again from the journal,
    // with the data cut 1000 bytes into the 100th video sample's position.
    let cut_file = fx.dir.join("cut.mp4.part");
    {
        let mut rec = Mp4Recorder::with_journal(
            BufWriter::new(std::fs::File::create(&cut_file).unwrap()),
            Box::new(BufWriter::new(std::fs::File::create(&journal_path).unwrap())),
            fx.video.clone(),
            tracks(),
        )
        .unwrap();
        for p in &packets[..cut] {
            rec.push(p).unwrap();
        }
        rec.checkpoint().unwrap();
        std::mem::forget(rec);
    }
    let len = std::fs::metadata(&cut_file).unwrap().len();
    let shorter = len * 2 / 3;
    std::fs::OpenOptions::new().write(true).open(&cut_file).unwrap().set_len(shorter).unwrap();
    // Junk where the moov will go must not survive past the rebuilt file.
    let mut f = std::fs::OpenOptions::new().write(true).open(&cut_file).unwrap();
    f.seek(SeekFrom::End(0)).unwrap();
    drop(f.write_all(&[0xAB; 7]));
    drop(f);
    recover(&cut_file);
    let errs = decode_errors(&cut_file);
    assert!(errs.is_empty(), "{errs}");
    let cut_frames = video_frame_hashes(&cut_file);
    assert!(cut_frames.len() > 50 && cut_frames.len() < checkpointed_video, "{}", cut_frames.len());
    assert_eq!(cut_frames[..], src_frames[..cut_frames.len()]);
    top_level_boxes(&cut_file);

    // A journal from a recording with no video yet keeps nothing.
    let empty = fx.dir.join("empty.mp4.part");
    let mut rec = Mp4Recorder::with_journal(
        BufWriter::new(std::fs::File::create(&empty).unwrap()),
        Box::new(BufWriter::new(std::fs::File::create(&journal_path).unwrap())),
        fx.video.clone(),
        tracks(),
    )
    .unwrap();
    rec.checkpoint().unwrap();
    std::mem::forget(rec);
    let journal = std::fs::read(&journal_path).unwrap();
    let mut file = std::fs::OpenOptions::new().read(true).write(true).open(&empty).unwrap();
    assert_eq!(reverie::mux::recover_recording(&mut file, &journal, recorded()).unwrap(), None);

    let _ = std::fs::remove_dir_all(&fx.dir);
}
