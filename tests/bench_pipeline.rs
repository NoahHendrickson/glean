//! The benchmark's software half (see bench/README.md): Reverie's replay ring
//! and both MP4 writers handle the benchmark's own stream, and the
//! benchmark then scores the files they wrote exactly as it scores a real
//! capture: every frame present and in order, sound in step with picture,
//! no footage missing at either end, and the picture untouched.
//!
//! `node bench/bench.cjs selftest --pipeline` runs this test, giving it
//! the source clip in REVERIE_BENCH_SOURCE and a folder for the results in
//! REVERIE_BENCH_OUT. It is ignored in a plain `cargo test`, which has no
//! clip to give it.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

use reverie::media::{AudioParams, HNS_PER_SECOND, Packet, StreamId, VideoCodec, VideoParams};
use reverie::mux::aac::split_adts;
use reverie::mux::av1::split_temporal_units;
use reverie::mux::{Clip, MovieTimes, Mp4Recorder, SampleConverter, write_mp4};
use reverie::ring::ReplayRing;

/// Pretend the stream was captured an arbitrary time after boot, like QPC.
const CLOCK_OFFSET: i64 = 123_456_789_012;

/// How far live audio runs behind video: an audio packet arrives alongside
/// video whose pts is this much later.
const AUDIO_LAG: i64 = HNS_PER_SECOND * 150 / 1000;

/// How much replay is asked for, in seconds.
const REPLAY_SECONDS: f64 = 1.5;

/// The recording starts when this video frame arrives (mid-GOP, so Reverie
/// asks for and waits on a key frame) and stops after `RECORD_LAST`.
const RECORD_FROM: usize = 100;
const RECORD_LAST: usize = 300;

fn run(cmd: &mut Command) -> String {
    let out = cmd.output().unwrap_or_else(|e| panic!("could not run {cmd:?}: {e}"));
    assert!(out.status.success(), "{cmd:?} failed:\n{}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8(out.stdout).expect("utf8")
}

fn ffmpeg() -> Command {
    let mut c = Command::new("ffmpeg");
    c.args(["-hide_banner", "-loglevel", "error", "-y"]);
    c
}

/// (pts in HNS, keyframe) for each packet of a stream, in file order.
fn probe_packets(file: &Path, sel: &str) -> Vec<(i64, bool)> {
    let out = run(Command::new("ffprobe")
        .args(["-v", "error", "-select_streams", sel, "-show_entries", "packet=pts_time,flags", "-of", "csv=p=0"])
        .arg(file));
    out.lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| {
            let mut parts = l.split(',');
            let pts: f64 = parts.next().unwrap().parse().unwrap();
            ((pts * HNS_PER_SECOND as f64).round() as i64, parts.next().unwrap_or("").contains('K'))
        })
        .collect()
}

fn size(file: &Path) -> (u32, u32, u32) {
    let out = run(Command::new("ffprobe")
        .args(["-v", "error", "-select_streams", "v:0", "-show_entries", "stream=width,height,r_frame_rate", "-of", "csv=p=0"])
        .arg(file));
    let mut it = out.trim().split(',');
    let width = it.next().unwrap().parse().unwrap();
    let height = it.next().unwrap().parse().unwrap();
    let fps = it.next().unwrap().split('/').next().unwrap().parse().unwrap();
    (width, height, fps)
}

#[test]
#[ignore = "run by `node bench/bench.cjs selftest --pipeline`, which supplies the clip"]
fn bench_stream_through_ring_and_writers() {
    let source = PathBuf::from(std::env::var("REVERIE_BENCH_SOURCE").expect("REVERIE_BENCH_SOURCE: the clip to push through"));
    let out = PathBuf::from(std::env::var("REVERIE_BENCH_OUT").expect("REVERIE_BENCH_OUT: a folder for the results"));
    std::fs::create_dir_all(&out).unwrap();

    // The video as the encoder emits it: a raw OBU stream, one temporal
    // unit per frame, converted to MP4 samples as the encoder wrapper does.
    let obu = out.join("v.obu");
    run(ffmpeg().arg("-i").arg(&source).args(["-map", "0:v", "-c", "copy", "-f", "obu"]).arg(&obu));
    let units = split_temporal_units(&std::fs::read(&obu).unwrap()).unwrap();
    let timing = probe_packets(&source, "v:0");
    assert_eq!(units.len(), timing.len(), "temporal units must match ffprobe's packet count");
    let (width, height, fps) = size(&source);
    let frame = HNS_PER_SECOND / fps as i64;
    let mut samples = SampleConverter::new(VideoCodec::Av1).unwrap();
    let video: Vec<Packet> = units
        .iter()
        .zip(&timing)
        .map(|(unit, &(pts, key))| Packet {
            stream: StreamId::Video,
            pts: pts + CLOCK_OFFSET,
            duration: frame,
            keyframe: key,
            data: Arc::from(samples.convert(unit).unwrap()),
        })
        .collect();
    let params = VideoParams { codec: VideoCodec::Av1, width, height, fps, config: samples.new_config().expect("a codec config") };
    assert!(video.len() > RECORD_LAST + 1, "the source is too short: {} frames", video.len());
    assert!(!video[RECORD_FROM].keyframe, "the recording must start between key frames");

    let adts = out.join("a.aac");
    run(ffmpeg().arg("-i").arg(&source).args(["-map", "0:a:0", "-c", "copy", "-f", "adts"]).arg(&adts));
    let bytes = std::fs::read(&adts).unwrap();
    let frames = split_adts(&bytes).unwrap();
    let audio_timing = probe_packets(&source, "a:0");
    assert_eq!(frames.len(), audio_timing.len());
    let audio: Vec<Packet> = frames
        .into_iter()
        .zip(audio_timing)
        .map(|(data, (pts, _))| Packet {
            stream: StreamId::Audio(0),
            pts: pts + CLOCK_OFFSET,
            duration: 1024 * HNS_PER_SECOND / 48_000,
            keyframe: true,
            data: Arc::from(data),
        })
        .collect();

    // Arrival order of a live capture: audio comes in behind the video.
    let mut live = Vec::with_capacity(video.len() + audio.len());
    let mut a = 0;
    for v in &video {
        while a < audio.len() && audio[a].pts + AUDIO_LAG <= v.pts {
            live.push(audio[a].clone());
            a += 1;
        }
        live.push(v.clone());
    }
    live.extend(audio[a..].iter().cloned());
    let tracks = vec![(0u8, AudioParams { sample_rate: 48_000, channels: 2, name: "Mix".into() })];

    // The replay: everything goes through the ring, then its newest
    // footage is saved.
    let mut ring = ReplayRing::new(3 * HNS_PER_SECOND, usize::MAX);
    for p in &live {
        ring.push(p.clone());
    }
    let clip = ring.snapshot((REPLAY_SECONDS * HNS_PER_SECOND as f64) as i64);
    // The benchmark does not read the files' creation times.
    let times = MovieTimes::at(std::time::UNIX_EPOCH);
    write_mp4(std::fs::File::create(out.join("replay.mp4")).unwrap(), &Clip { video: &params, audio: &tracks, packets: &clip, times }).unwrap();

    // The recording: started and stopped while the stream runs. Stopped
    // like this, its sound ends `AUDIO_LAG` before its newest frame, and
    // Reverie ends a file with its sound, so that much video is cut.
    let start = live.iter().position(|p| p.stream == StreamId::Video && p.pts == video[RECORD_FROM].pts).unwrap();
    let stop = live.iter().position(|p| p.stream == StreamId::Video && p.pts == video[RECORD_LAST].pts).unwrap();
    let mut recorder = Mp4Recorder::new(std::fs::File::create(out.join("recording.mp4")).unwrap(), params.clone(), tracks.clone()).unwrap();
    for p in &live[start..=stop] {
        recorder.push(p).unwrap();
    }
    recorder.finish(times).unwrap();
    let first_key = (RECORD_FROM..video.len()).find(|&i| video[i].keyframe).expect("a key frame after the recording starts");

    let _ = std::fs::remove_file(&obu);
    let _ = std::fs::remove_file(&adts);
    let facts = serde_json::json!({
        "recordFirstFrame": first_key,
        "recordLastFrame": RECORD_LAST,
        "replaySeconds": REPLAY_SECONDS,
        "audioLagMs": AUDIO_LAG * 1000 / HNS_PER_SECOND,
    });
    std::fs::write(out.join("pipeline.json"), facts.to_string()).unwrap();
}
