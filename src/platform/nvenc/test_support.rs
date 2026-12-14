//! Hardware test helpers: decoding what an encoder wrote, and the scenes
//! the rate-control test measures.

use std::io::Write;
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
    let (codec, width, height, fps) = (enc.codec(), enc.settings.width, enc.settings.height, enc.settings.fps);
    let duration = HNS_PER_SECOND / i64::from(fps);
    let video = VideoParams { codec, width, height, fps, config: enc.new_config().context("missing codec config")? };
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
    let run = SceneRun {
        easy_mbps: mbps(fps..half),
        hard_mbps: mbps(half + fps..half + 4 * fps),
        settled_mbps: mbps(frames - 4 * fps..frames),
        worst_second_mbps: (0..=frames - fps).map(|start| mbps(start..start + fps)).fold(0.0, f64::max),
        applied,
    };

    let decoded = decode(&mut enc, outputs, "scale=1:1,format=gray")?;
    assert_eq!(decoded.len(), frames, "{codec:?} decoded frame count");
    Ok(run)
}
