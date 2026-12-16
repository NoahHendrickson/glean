//! Hardware test helpers: decoding what an encoder wrote, the scenes the
//! rate-control test measures, and scoring an encode of a recorded scene.

use std::io::{Read, Write};
use std::path::Path;
use std::process::{Command, Stdio};

use anyhow::{Context, Result, ensure};
use windows::Win32::Graphics::Direct3D11::{ID3D11Device, ID3D11DeviceContext};

use super::{EncodedPacket, Encoder, EncoderSettings};
use crate::media::{HNS_PER_SECOND, Packet, StreamId, VideoParams};
use crate::mux::{Clip, MovieTimes, write_mp4};
use crate::rate_control::RateControl;

/// Writes `outputs`, everything `enc` encoded, into an MP4 and decodes it
/// with ffmpeg through `filter` (which ends in `format=gray`): the frames'
/// raw bytes, in presentation order.
pub(super) fn decode(enc: &mut Encoder, outputs: Vec<EncodedPacket>, filter: &str) -> Result<Vec<u8>> {
    let codec = enc.codec();
    let mp4 = to_mp4(enc, outputs)?;
    let mut decoder = Command::new("ffmpeg")
        .args([
            "-v", "error", "-xerror", "-i", "pipe:0", "-vf", filter, "-fps_mode", "passthrough", "-f", "rawvideo",
            "pipe:1",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()?;
    // Written from another thread, so a full stdout pipe can't stall it.
    let mut stdin = decoder.stdin.take().unwrap();
    let writer = std::thread::spawn(move || stdin.write_all(&mp4));
    let decoded = decoder.wait_with_output()?;
    writer.join().unwrap()?;
    ensure!(decoded.status.success(), "{codec:?} output doesn't decode");
    Ok(decoded.stdout)
}

/// `outputs`, everything `enc` encoded, as an MP4 clip with no audio.
pub(super) fn to_mp4(enc: &mut Encoder, outputs: Vec<EncodedPacket>) -> Result<Vec<u8>> {
    let (codec, width, height, fps) = (enc.codec(), enc.settings.width, enc.settings.height, enc.settings.fps);
    let duration = HNS_PER_SECOND / i64::from(fps);
    let video = VideoParams { codec, width, height, fps, config: enc.samples.config().context("missing codec config")? };
    let packets: Vec<_> = outputs
        .into_iter()
        .map(|packet| Packet {
            stream: StreamId::Video,
            pts: packet.pts,
            duration,
            data: packet.data.into(),
            keyframe: packet.keyframe,
        })
        .collect();
    let mut mp4 = Vec::new();
    let times = MovieTimes::at(std::time::UNIX_EPOCH);
    write_mp4(&mut mp4, &Clip { video: &video, audio: &[], packets: &packets, times })?;
    Ok(mp4)
}

/// The frames of `source` from `start` seconds on, as BGRA in the
/// encoder's size, the way capture hands them over: read from BT.709
/// limited range.
const SOURCE_TO_BGRA: &str = "scale=in_color_matrix=bt709:in_range=tv,format=bgra";

/// A stretch of a recorded scene: `frames` frames of `source` from `start`
/// seconds on, the first `warmup` of them left out of every figure. A
/// fresh encoder starts with a full one-second VBV buffer and may spend it
/// at once, which a running capture has long done: leave a second out to
/// see the rate (and picture) the ceiling allows.
pub(super) struct Stretch<'a> {
    pub source: &'a Path,
    pub start: f64,
    pub frames: usize,
    pub warmup: usize,
}

/// Encodes `stretch`, one frame per tick, and writes it to `out` as an MP4.
/// Gives the bits per second and the stream's H.264 level (0 for other
/// codecs).
pub(super) fn encode_source(
    device: &ID3D11Device,
    context: &ID3D11DeviceContext,
    settings: EncoderSettings,
    stretch: &Stretch,
    out: &Path,
) -> Result<(f64, u8)> {
    let Stretch { source, start, frames, warmup } = *stretch;
    let (w, h, fps) = (settings.width as usize, settings.height as usize, settings.fps);
    let duration = HNS_PER_SECOND / i64::from(fps);
    let codec = settings.codec;
    let mut decoder = Command::new("ffmpeg")
        .args(["-v", "error", "-ss", &start.to_string(), "-i"])
        .arg(source)
        .args(["-frames:v", &frames.to_string(), "-vf", &format!("scale={w}:{h},{SOURCE_TO_BGRA}")])
        .args(["-fps_mode", "passthrough", "-f", "rawvideo", "pipe:1"])
        .stdout(Stdio::piped())
        .spawn()?;
    let mut raw = decoder.stdout.take().context("no decoder output")?;
    let mut pixels = vec![0u8; w * h * 4];
    let asked = settings.rate_control;
    let mut enc = Encoder::new(device, settings)?;
    ensure!(enc.codec() == codec, "asked for {codec:?}, got {:?}", enc.codec());
    // Not flat mode in place of a quality level the driver refused.
    ensure!(enc.rate_control() == asked, "asked for {asked:?}, got {:?}", enc.rate_control());
    let mut outputs = Vec::new();
    for tick in 0..frames {
        raw.read_exact(&mut pixels).with_context(|| format!("source frame {tick}"))?;
        outputs.extend(enc.readback()?);
        let input = enc.next_input()?;
        unsafe { context.UpdateSubresource(input, 0, None, pixels.as_ptr().cast(), w as u32 * 4, 0) };
        enc.encode(tick as i64 * duration)?;
    }
    ensure!(decoder.wait()?.success(), "decoding the source failed");
    outputs.extend(enc.flush()?);
    ensure!(outputs.len() == frames, "{} of {frames} frames came out", outputs.len());
    let bytes: usize = outputs.iter().filter(|p| p.pts >= warmup as i64 * duration).map(|p| p.data.len()).sum();
    let mbps = bytes as f64 * 8.0 / 1e6 / ((frames - warmup) as f64 / f64::from(fps));
    let level = match enc.samples.config() {
        Some(crate::mux::CodecConfig::H264(ps)) => crate::mux::h264::parse_sps(&ps.sps[0])?.level_idc,
        _ => 0,
    };
    std::fs::write(out, to_mp4(&mut enc, outputs)?)?;
    Ok((mbps, level))
}

/// VMAF and luma PSNR (dB) of `encoded` against the frames of `stretch`
/// it was made from (by `encode_source`), both taken through BGRA and back
/// to BT.709 limited 4:2:0, so every codec is scored from the same picture.
pub(super) fn score(encoded: &Path, stretch: &Stretch) -> Result<(f64, f64)> {
    let Stretch { source, start, frames, warmup } = *stretch;
    let (w, h) = (2560, 1440);
    let graph = format!(
        "[0:v]trim=start_frame={warmup},format=yuv420p,settb=1/120,setpts=N,split[d1][d2];\
         [1:v]trim=start_frame={warmup}:end_frame={frames},scale={w}:{h},{SOURCE_TO_BGRA},\
         scale=out_color_matrix=bt709:out_range=tv,format=yuv420p,settb=1/120,setpts=N,split[r1][r2];\
         [d1][r1]libvmaf=n_threads=16;[d2][r2]psnr"
    );
    let out = Command::new("ffmpeg")
        .args(["-hide_banner", "-nostats", "-loglevel", "info", "-i"])
        .arg(encoded)
        .args(["-ss", &start.to_string(), "-i"])
        .arg(source)
        .args(["-filter_complex", &graph, "-f", "null", "-"])
        .output()?;
    let log = String::from_utf8_lossy(&out.stderr);
    ensure!(out.status.success(), "scoring failed: {log}");
    let after = |key: &str| -> Result<f64> {
        let at = log.rfind(key).with_context(|| format!("no {key:?} in {log}"))? + key.len();
        let number: String = log[at..].chars().take_while(|c| c.is_ascii_digit() || *c == '.').collect();
        Ok(number.parse()?)
    };
    Ok((after("VMAF score: ")?, after("PSNR y:")?))
}

/// One encode of an easy stretch (a still picture with a small counter)
/// followed by a hard one (a full-screen zone plate whose rings and
/// centre move every frame: fine detail no motion search can predict).
pub(super) struct SceneRun {
    /// Mbps over the easy stretch without its first second, and over
    /// the three seconds after the cut's.
    pub easy_mbps: f64,
    pub hard_mbps: f64,
    /// Mbps over the hard stretch's last four seconds.
    pub settled_mbps: f64,
    /// The largest one-second (fps-frame) window anywhere in the run.
    pub worst_second_mbps: f64,
    /// The most any stretch of the run spent beyond the ceiling over its
    /// length, in seconds at the ceiling. A one-second VBV buffer at the
    /// ceiling allows up to 1: a stretch of T seconds takes at most T + 1
    /// seconds' worth.
    pub worst_excess_s: f64,
    /// The rate control the encoder actually started with.
    pub applied: RateControl,
}

const SCENE_SECONDS: usize = 4;

pub(super) fn encode_scenes(
    device: &ID3D11Device,
    context: &ID3D11DeviceContext,
    settings: EncoderSettings,
    hard_seconds: usize,
) -> Result<SceneRun> {
    let (w, h, fps) = (settings.width as usize, settings.height as usize, settings.fps as usize);
    let codec = settings.codec;
    let settings_bps = settings.bitrate_bps;
    let duration = HNS_PER_SECOND / settings.fps as i64;
    let easy_frames = SCENE_SECONDS * fps;
    let frames = easy_frames + hard_seconds * fps;
    let wave: Vec<u32> =
        (0..256).map(|i| (127.5 + 127.5 * (i as f64 * std::f64::consts::TAU / 256.0).sin()) as u32).collect();
    let mut pixels = vec![0xff505050u32; w * h];
    let mut enc = Encoder::new(device, settings)?;
    assert_eq!(enc.codec(), codec);
    let applied = enc.rate_control();
    let mut outputs = Vec::new();
    for tick in 0..frames {
        outputs.extend(enc.readback()?);
        if tick < easy_frames {
            // Easy: the same grey picture, a 64x8 counter in the corner.
            for row in pixels.chunks_exact_mut(w).take(8) {
                for bit in 0..8 {
                    row[bit * 8..(bit + 1) * 8].fill(if tick & (1 << bit) == 0 { 0xff000000 } else { 0xffffffff });
                }
            }
        } else {
            let t = tick as f64 / fps as f64;
            let (cx, cy) = (w as f64 * (0.5 + 0.3 * (t * 1.7).cos()), h as f64 * (0.5 + 0.3 * (t * 2.3).sin()));
            let xx: Vec<u64> = (0..w).map(|x| ((x as f64 - cx).powi(2)) as u64).collect();
            let yy: Vec<u64> = (0..h).map(|y| ((y as f64 - cy).powi(2)) as u64).collect();
            let phase = (tick * 23) as u64;
            for (y, row) in pixels.chunks_exact_mut(w).enumerate() {
                for (x, pixel) in row.iter_mut().enumerate() {
                    let r = (xx[x] + yy[y]) >> 6;
                    let at = |shift: u64| wave[((r >> shift).wrapping_add(phase) & 0xff) as usize];
                    *pixel = 0xff000000 | at(0) << 16 | at(1) << 8 | at(2);
                }
            }
        }
        let input = enc.next_input()?;
        unsafe { context.UpdateSubresource(input, 0, None, pixels.as_ptr().cast(), w as u32 * 4, 0) };
        enc.encode(tick as i64 * duration)?;
    }
    outputs.extend(enc.flush()?);
    assert_eq!(outputs.len(), frames);

    let mut bytes = vec![0usize; frames];
    for packet in &outputs {
        bytes[(packet.pts / duration) as usize] += packet.data.len();
    }
    let mbps = |range: std::ops::Range<usize>| {
        bytes[range.clone()].iter().sum::<usize>() as f64 * 8.0 / 1e6 / (range.len() as f64 / fps as f64)
    };
    let half = easy_frames;
    // Prefix sums, then the most bits beyond the ceiling over every stretch.
    let ceiling_per_frame = f64::from(settings_bps) / 8.0 / fps as f64;
    let mut sums = vec![0.0f64; frames + 1];
    for (i, b) in bytes.iter().enumerate() {
        sums[i + 1] = sums[i] + *b as f64 - ceiling_per_frame;
    }
    let mut lowest = f64::MAX;
    let mut worst_excess = 0.0f64;
    for &sum in &sums {
        worst_excess = worst_excess.max(sum - lowest);
        lowest = lowest.min(sum);
    }
    let run = SceneRun {
        easy_mbps: mbps(fps..half),
        hard_mbps: mbps(half + fps..half + 4 * fps),
        settled_mbps: mbps(frames - 4 * fps..frames),
        worst_second_mbps: (0..=frames - fps).map(|start| mbps(start..start + fps)).fold(0.0, f64::max),
        worst_excess_s: worst_excess / (ceiling_per_frame * fps as f64),
        applied,
    };

    let decoded = decode(&mut enc, outputs, "scale=1:1,format=gray")?;
    assert_eq!(decoded.len(), frames, "{codec:?} decoded frame count");
    Ok(run)
}
