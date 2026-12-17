use super::*;

const SETTINGS: EncoderSettings = EncoderSettings {
    codec: VideoCodec::Av1,
    width: 2560,
    height: 1440,
    fps: 120,
    bitrate_bps: 150_000_000,
    rate_control: RateControl::Flat,
    gop: 120,
};
const CAPS: Caps = Caps { engines: 3, max_b: 31, b_ref_middle: true };
const STANDARD: Tuning = Tuning { preset: Preset::P5, b_frames: 2, b_ref_middle: true, keep: 0, rate: RateControl::Flat };
const FAST: Tuning =
    Tuning { preset: Preset::P3, b_frames: 0, b_ref_middle: false, keep: READBACK_DELAY - 1, rate: RateControl::Flat };

#[test]
#[ignore = "requires a Windows NVIDIA adapter with AV1, HEVC and H.264, and ffmpeg"]
fn hardware_readback_roundtrip() -> Result<()> {
    use crate::media::HNS_PER_SECOND;

    let (device, context) = crate::platform::video::create_device()?;
    let duration = HNS_PER_SECOND / i64::from(SETTINGS.fps);
    let mut pixels = vec![0xff303030u32; (SETTINGS.width * SETTINGS.height) as usize];
    for codec in [VideoCodec::Av1, VideoCodec::Hevc, VideoCodec::H264] {
        for length in [1usize, 2, 3, 4, 5, 6, 7, 8, 120, 121, 122, 123, 124] {
            let mut enc = Encoder::new(&device, EncoderSettings { codec, ..SETTINGS })?;
            assert_eq!(enc.codec(), codec);
            let mut outputs = Vec::new();
            for tick in 0..length {
                outputs.extend(enc.readback()?);
                let input = enc.next_input()?;
                if tick == 41 {
                    unsafe { context.CopyResource(input, enc.last_input()) };
                } else {
                    for row in pixels.as_chunks_mut::<{ SETTINGS.width as usize }>().0.iter_mut().take(40) {
                        for bit in 0..8 {
                            let value = if tick & (1 << bit) == 0 { 0xff000000 } else { 0xffffffff };
                            row[bit * 32..(bit + 1) * 32].fill(value);
                        }
                    }
                    unsafe {
                        context.UpdateSubresource(input, 0, None, pixels.as_ptr().cast(), SETTINGS.width * 4, 0);
                    }
                }
                if tick == 53 {
                    enc.request_keyframe();
                }
                enc.encode(tick as i64 * duration)?;
            }
            let before = outputs.len();
            outputs.extend(enc.flush()?);
            assert!(enc.flush()?.is_empty());
            if codec == VideoCodec::Av1 {
                assert_eq!(length - before, length.min(READBACK_DELAY));
            }
            assert_eq!(outputs.len(), length);
            assert!(outputs.iter().all(|packet| !packet.data.is_empty()));
            if length > 53 {
                assert!(outputs.iter().any(|packet| packet.pts == 53 * duration && packet.keyframe));
            }
            let mut pts: Vec<_> = outputs.iter().map(|packet| packet.pts).collect();
            if codec != VideoCodec::Av1 {
                // Decode order: B-frames come after the frame they precede.
                pts.sort_unstable();
            }
            assert_eq!(pts, (0..length as i64).map(|tick| tick * duration).collect::<Vec<_>>());
            let decoded = test_support::decode(&mut enc, outputs, "crop=256:40:0:0,scale=8:1:flags=area,format=gray")?;
            assert_eq!(decoded.len(), length * 8);
            for (tick, marker) in decoded.as_chunks::<8>().0.iter().enumerate() {
                let expected = if tick == 41 { 40 } else { tick };
                for (bit, pixel) in marker.iter().enumerate() {
                    let white = expected & (1 << bit) != 0;
                    assert!(if white { *pixel >= 223 } else { *pixel <= 32 }, "{codec:?} {length} tick {tick}: {marker:?}");
                }
            }
        }
    }
    Ok(())
}

/// Stands in for the capture pool: six textures, each written again as
/// soon as the encoder let go of it, so one let go too early comes out
/// with a later picture's marker.
#[test]
#[ignore = "requires a Windows NVIDIA adapter supporting high-rate AV1, and ffmpeg"]
fn hardware_lent_textures_are_kept_until_read() -> Result<()> {
    use crate::media::HNS_PER_SECOND;

    let (device, context) = crate::platform::video::create_device()?;
    let duration = HNS_PER_SECOND / i64::from(SETTINGS.fps);
    let mut enc = Encoder::new(&device, SETTINGS)?;
    assert_eq!(enc.keeps(), READBACK_DELAY);
    let mut desc = D3D11_TEXTURE2D_DESC::default();
    unsafe { enc.next_input()?.GetDesc(&mut desc) };
    let pool = (0..=READBACK_DELAY)
        .map(|_| {
            let mut texture = None;
            unsafe { device.CreateTexture2D(&desc, None, Some(&mut texture)) }?;
            texture.context("no texture")
        })
        .collect::<Result<Vec<ID3D11Texture2D>>>()?;
    let mut pixels = vec![0xff303030u32; (SETTINGS.width * SETTINGS.height) as usize];
    let mut draw = |texture: &ID3D11Texture2D, tick: usize| {
        for row in pixels.chunks_mut(SETTINGS.width as usize).take(40) {
            for bit in 0..8 {
                row[bit * 32..(bit + 1) * 32].fill(if tick & (1 << bit) == 0 { 0xff000000 } else { 0xffffffff });
            }
        }
        unsafe { context.UpdateSubresource(texture, 0, None, pixels.as_ptr().cast(), SETTINGS.width * 4, 0) };
    };
    let (mut outputs, mut expected, mut idled, mut turn) = (Vec::new(), Vec::new(), 0, 0);
    let mut lent = Vec::new();
    for tick in 0..250usize {
        outputs.extend(enc.readback()?);
        let free: Vec<_> =
            pool.iter().cycle().skip(turn).take(pool.len()).filter(|t| !enc.slots.iter().any(|s| s.lent.as_ref().is_some_and(|l| &l.texture == *t))).collect();
        assert!(!free.is_empty(), "tick {tick}: nothing for Windows to write to");
        match tick {
            // Nothing new on screen: the last picture again, twice running.
            30 | 31 | 77 => {
                unsafe { context.CopyResource(enc.next_input()?, enc.last_input()) };
                expected.push(*expected.last().unwrap());
            }
            // The buffer was paused and goes on with the picture it had,
            // after every free texture was written to.
            120 => {
                let before = enc.queue.pending();
                enc.go_idle()?;
                assert_eq!((before, enc.queue.pending()), (READBACK_DELAY - 1, 0));
                idled = before;
                for texture in &pool {
                    if texture != enc.last_input() {
                        draw(texture, 255);
                    }
                }
                unsafe { context.CopyResource(enc.next_input()?, enc.last_input()) };
                expected.push(*expected.last().unwrap());
            }
            _ => {
                // The one given back last, the worst case: the next
                // search starts at it.
                turn = pool.iter().position(|t| t == free[0]).unwrap();
                draw(free[0], tick);
                enc.lend(free[0], free[0].cast()?)?;
                assert_eq!(enc.prepared_input()?, free[0]);
                expected.push(tick);
            }
        }
        lent.push(!matches!(tick, 30 | 31 | 77 | 120));
        enc.encode(tick as i64 * duration)?;
        // Every lent picture still in the encoder has its buffer kept.
        let inside = lent.iter().rev().take(enc.queue.pending()).filter(|&&lent| lent).count();
        let kept = enc.slots.iter().filter(|s| s.lent.is_some()).count();
        assert!(kept >= inside, "tick {tick}: {kept} kept of {inside}");
    }
    outputs.extend(enc.flush()?);
    // `go_idle` drops what it reads back: those pictures come out of no
    // call, so the stream goes on at the keyframe after them.
    let cut = 120 - idled;
    expected.drain(cut..120);
    assert_eq!(outputs.len(), expected.len());
    assert!(outputs[cut].keyframe);
    for (tick, packet) in outputs.iter_mut().enumerate() {
        packet.pts = tick as i64 * duration;
    }
    let decoded = test_support::decode(&mut enc, outputs, "crop=256:40:0:0,scale=8:1:flags=area,format=gray")?;
    let shown: Vec<usize> = decoded
        .chunks(8)
        .map(|marker| marker.iter().enumerate().map(|(bit, p)| usize::from(*p >= 128) << bit).sum())
        .collect();
    assert_eq!(shown, expected);
    Ok(())
}

#[test]
fn refused_rate_control_falls_back_to_flat_before_p5() {
    let quality = RateControl::Quality { level: 30 };
    let settings = EncoderSettings { rate_control: quality, ..SETTINGS };
    let first = Tuning::select(&settings, CAPS);
    assert_eq!(first, Tuning { rate: quality, ..FAST });
    let next = |tuning: Tuning, refusal| tuning.fallback(CAPS, quality, refusal);
    // A refused configuration: the fast path survives a refused mode...
    assert_eq!(next(first, Refusal::Initialize), Some(FAST));
    // ...if P3 is refused even with flat, it was the preset: P5 with
    // the mode, then P5 flat.
    assert_eq!(next(FAST, Refusal::Initialize), Some(Tuning { rate: quality, ..STANDARD }));
    assert_eq!(next(Tuning { rate: quality, ..STANDARD }, Refusal::Initialize), Some(STANDARD));
    assert_eq!(next(STANDARD, Refusal::Initialize), None);
    // A preset NVENC won't even describe changes preset, not mode.
    assert_eq!(next(first, Refusal::Preset), Some(Tuning { rate: quality, ..STANDARD }));
    assert_eq!(next(Tuning { rate: quality, ..STANDARD }, Refusal::Preset), None);
    // The mode refused at P3, then the P3 preset itself: P5 still gets
    // the requested mode first.
    assert_eq!(next(FAST, Refusal::Preset), Some(Tuning { rate: quality, ..STANDARD }));
    // Every ladder from the requested mode, whatever each step's refusal,
    // ends at P5 flat after trying P5 with the mode.
    for refusals in [[Refusal::Initialize; 3], [Refusal::Initialize, Refusal::Preset, Refusal::Initialize]] {
        let mut tuning = first;
        let mut tried = vec![tuning];
        for refusal in refusals {
            tuning = next(tuning, refusal).unwrap();
            tried.push(tuning);
        }
        assert_eq!(tried, [first, FAST, Tuning { rate: quality, ..STANDARD }, STANDARD], "{refusals:?}");
        assert_eq!(next(tuning, Refusal::Initialize), None);
    }
    // HEVC (P5 from the start) only drops the mode.
    let peak = RateControl::Peak { average_mbps: 75 };
    let hevc = EncoderSettings { codec: VideoCodec::Hevc, rate_control: peak, ..SETTINGS };
    let first = Tuning::select(&hevc, CAPS);
    assert_eq!(first, Tuning { rate: peak, ..STANDARD });
    assert_eq!(first.fallback(CAPS, peak, Refusal::Initialize), Some(STANDARD));
    assert_eq!(STANDARD.fallback(CAPS, peak, Refusal::Initialize), None);
    // Flat, as asked for, retries P3 as P5 either way.
    for refusal in [Refusal::Preset, Refusal::Initialize] {
        assert_eq!(FAST.fallback(CAPS, RateControl::Flat, refusal), Some(STANDARD));
        assert_eq!(STANDARD.fallback(CAPS, RateControl::Flat, refusal), None);
    }
}

#[test]
fn high_rate_requires_av1_and_at_least_one_bit_per_three_pixels() {
    let select = |settings| Tuning::select(&settings, CAPS);
    assert_eq!(select(SETTINGS), FAST);
    assert_eq!(select(EncoderSettings { bitrate_bps: 147_456_000, ..SETTINGS }), FAST);
    assert_eq!(select(EncoderSettings { bitrate_bps: 147_455_999, ..SETTINGS }), STANDARD);
    assert_eq!(select(EncoderSettings { fps: 119, ..SETTINGS }), STANDARD);
    assert_eq!(select(EncoderSettings { fps: 240, ..SETTINGS }), STANDARD);
    assert_eq!(select(EncoderSettings { fps: 240, bitrate_bps: 300_000_000, ..SETTINGS }), FAST);
    assert_eq!(select(EncoderSettings { codec: VideoCodec::Hevc, ..SETTINGS }), STANDARD);
}

#[test]
fn zero_b_mode_does_not_require_reordering_support() {
    for max_b in 0..=3 {
        let caps = Caps { max_b, b_ref_middle: false, ..CAPS };
        assert_eq!(Tuning::select(&SETTINGS, caps), FAST);
        let retry = FAST.fallback(caps, RateControl::Flat, Refusal::Initialize).unwrap();
        assert_eq!(retry, Tuning { b_frames: max_b.min(2), b_ref_middle: false, ..STANDARD });
    }
}

#[test]
fn only_p3_has_a_distinct_av1_retry() {
    let single = Caps { engines: 1, ..CAPS };
    let uhd = EncoderSettings { width: 3840, height: 2160, bitrate_bps: 400_000_000, ..SETTINGS };
    let tuning = Tuning::select(&uhd, single);
    assert_eq!(tuning, Tuning { preset: Preset::P4, ..STANDARD });
    let flat = |tuning: Tuning, caps| tuning.fallback(caps, RateControl::Flat, Refusal::Initialize);
    assert_eq!(flat(tuning, single), None);
    assert_eq!(flat(STANDARD, CAPS), None);
    assert_eq!(flat(FAST, CAPS), Some(STANDARD));
}

#[test]
fn a_gpu_without_av1_gets_hevc_then_h264() {
    use std::cell::RefCell;

    use crate::rate_control::QualityOption;
    // `start` stands in for the GPU: it starts only the codecs in `works`
    // and notes each one tried.
    let pick = |asked, works: &[VideoCodec]| {
        let tried = RefCell::new(Vec::new());
        let started = first_to_start(asked, |codec| {
            tried.borrow_mut().push(codec);
            if works.contains(&codec) { Ok(codec) } else { Err(anyhow!("no {}", codec.label())) }
        });
        (started.map_err(|e| e.to_string()), tried.into_inner())
    };
    let (av1, hevc, h264) = (VideoCodec::Av1, VideoCodec::Hevc, VideoCodec::H264);
    let every = [av1, hevc, h264];
    // A card with AV1 keeps AV1; one without it gets HEVC, or H.264 when
    // HEVC can't start either.
    assert_eq!(pick(av1, &every), (Ok(av1), vec![av1]));
    assert_eq!(pick(av1, &[hevc, h264]), (Ok(hevc), vec![av1, hevc]));
    assert_eq!(pick(av1, &[hevc]), (Ok(hevc), vec![av1, hevc]));
    assert_eq!(pick(av1, &[h264]), (Ok(h264), vec![av1, hevc, h264]));
    assert_eq!(pick(av1, &[]), (Err("no H.264".into()), vec![av1, hevc, h264]));
    // HEVC asked for is HEVC only, whatever else the card has.
    assert_eq!(pick(hevc, &every), (Ok(hevc), vec![hevc]));
    assert_eq!(pick(hevc, &[av1, h264]), (Err("no HEVC".into()), vec![hevc]));
    // H.264 asked for, past its limit, still records, in HEVC.
    assert_eq!(pick(h264, &every), (Ok(h264), vec![h264]));
    assert_eq!(pick(h264, &[av1, hevc]), (Ok(hevc), vec![h264, hevc]));
    // A quality level follows the codec that runs.
    let high = RateControl::Quality { level: 20 };
    assert_eq!(high.for_codec(av1, hevc), RateControl::Quality { level: QualityOption::High.level(hevc) });
    assert_eq!(high.for_codec(av1, h264), RateControl::Quality { level: QualityOption::High.level(h264) });
    assert_eq!(high.for_codec(av1, av1), high);
}

#[test]
fn sizes_past_the_encoders_limit_are_refused() {
    let h264_max = (4096, 4096);
    assert!(check_size(VideoCodec::H264, (2560, 1440), h264_max).is_ok());
    assert!(check_size(VideoCodec::H264, (3840, 2160), h264_max).is_ok());
    assert!(check_size(VideoCodec::H264, (4096, 4096), h264_max).is_ok());
    let wide = check_size(VideoCodec::H264, (5120, 1440), h264_max).unwrap_err().to_string();
    assert_eq!(wide, "the capture is 5120x1440; this GPU encodes H.264 up to 4096x4096");
    assert!(check_size(VideoCodec::H264, (1440, 5120), h264_max).is_err());
    assert!(check_size(VideoCodec::Hevc, (5120, 1440), (8192, 8192)).is_ok());
    // A limit the driver doesn't give (0, or a bad value) is left to
    // initialization, as before.
    assert!(check_size(VideoCodec::Hevc, (1920, 1080), (0, 0)).is_ok());
    assert!(check_size(VideoCodec::Hevc, (1920, 1080), (-1, 4096)).is_ok());
    let tall = check_size(VideoCodec::Hevc, (1920, 5000), (-1, 4096)).unwrap_err().to_string();
    assert!(tall.ends_with("HEVC up to 4096 tall"), "{tall}");
}

/// A super-ultrawide capture is wider than the H.264 encoder takes on
/// current NVIDIA cards, so H.264 asked for records HEVC, and says so.
#[test]
#[ignore = "requires a Windows NVIDIA adapter with HEVC and H.264"]
fn hardware_h264_past_its_size_limit_records_hevc() -> Result<()> {
    let (device, _) = crate::platform::video::create_device()?;
    let settings = EncoderSettings { codec: VideoCodec::H264, width: 5120, height: 1440, ..SETTINGS };
    let probe = Encoder::open(&device, settings.clone())?;
    let max = (probe.cap(NV_ENC_CAPS_WIDTH_MAX)?, probe.cap(NV_ENC_CAPS_HEIGHT_MAX)?);
    drop(probe);
    println!("H.264 encoder limit on this GPU: {}x{}", max.0, max.1);
    let enc = Encoder::new(&device, settings.clone())?;
    let expected = if check_size(VideoCodec::H264, (5120, 1440), max).is_ok() { VideoCodec::H264 } else { VideoCodec::Hevc };
    assert_eq!(enc.codec(), expected);
    // A size H.264 takes stays H.264.
    let enc = Encoder::new(&device, EncoderSettings { width: 2560, ..settings })?;
    assert_eq!(enc.codec(), VideoCodec::H264);
    Ok(())
}

/// The H.264 level NVENC writes for common captures with Auto's maximum
/// (`max_bitrate::auto_max_mbps`) and a fixed 400 Mbps: printed (run with
/// `--nocapture`), and 5.2 for 1440p120 at Auto's 300 Mbps, which most
/// hardware decoders take.
#[test]
#[ignore = "requires a Windows NVIDIA adapter with H.264"]
fn hardware_h264_levels() -> Result<()> {
    use crate::max_bitrate::{auto_max_mbps, pixel_rate};
    use crate::media::HNS_PER_SECOND;
    use crate::mux::CodecConfig;
    use crate::mux::h264::parse_sps;

    let (device, _) = crate::platform::video::create_device()?;
    let level_cap = {
        let probe = Encoder::open(&device, EncoderSettings { codec: VideoCodec::H264, ..SETTINGS })?;
        probe.cap(NV_ENC_CAPS_LEVEL_MAX)?
    };
    println!("H.264 encoder level limit: {level_cap}");
    println!("size | fps | max Mbps | level");
    let mut at_1440p120 = None;
    for ((width, height), fps) in
        [((1920, 1080), 60), ((1920, 1080), 120), ((1920, 1080), 240), ((2560, 1440), 120), ((2560, 1440), 144), ((3840, 2160), 60), ((3840, 2160), 120)]
    {
        let auto = auto_max_mbps(pixel_rate((width, height), fps));
        for mbps in [auto, 400] {
            let settings = EncoderSettings {
                codec: VideoCodec::H264,
                width,
                height,
                fps,
                bitrate_bps: mbps * 1_000_000,
                rate_control: RateControl::Quality { level: 15 },
                gop: fps,
            };
            let mut enc = Encoder::new(&device, settings)?;
            if enc.codec() != VideoCodec::H264 {
                println!("{width}x{height} | {fps} | {mbps} | none: {} instead", enc.codec().label());
                continue;
            }
            for tick in 0..3 {
                enc.encode(tick * HNS_PER_SECOND / i64::from(fps))?;
            }
            enc.flush()?;
            let Some(CodecConfig::H264(ps)) = enc.samples.config() else { panic!("no H.264 config") };
            let level = parse_sps(&ps.sps[0])?.level_idc;
            println!("{width}x{height} | {fps} | {mbps} | {}.{}", level / 10, level % 10);
            if (width, fps, mbps) == (2560, 120, auto) {
                at_1440p120 = Some((mbps, level));
            }
        }
    }
    assert_eq!(at_1440p120, Some((300, 52)));
    Ok(())
}
