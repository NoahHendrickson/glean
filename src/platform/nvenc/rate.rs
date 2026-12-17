//! A resolved `RateControl` in NVENC's terms.
//!
//! The bitrate the user sets is a ceiling in every mode, not a target to
//! overshoot. With `maxBitRate` and a one-second VBV buffer at that rate,
//! a stretch of T seconds never takes more than T + 1 seconds at the
//! ceiling. AV1 and HEVC stay well inside that: on one RTX 5090 and one
//! synthetic scene, a cut from a still picture to full-screen detail, a
//! single second was at most 3% over with AV1 and 15% with HEVC. H.264
//! spends most of the buffer the still picture saved: one second up to 64% over,
//! four at 21% (0.85 s beyond the ceiling in all). Over a replay of five
//! seconds or more that still fits the replay buffer's 25% margin; a burst
//! past it would only evict the oldest history early.

use std::fmt;

use super::RC_PARAMS_VER;
use crate::platform::nvenc_sys::{NV_ENC_MULTI_PASS_DISABLED, NV_ENC_PARAMS_RC_VBR, NV_ENC_RC_PARAMS};
use crate::rate_control::RateControl;

/// A rate control at a ceiling: what goes into the preset's rate control,
/// and the encoder log's description of it. The mode chooses only the
/// average and the quality target; the ceiling, and the VBV buffer at it,
/// come straight from `ceiling_bps` in every mode.
#[derive(Clone, Copy, Debug)]
pub(super) struct RateSetup {
    /// Bits per second.
    pub ceiling_bps: u32,
    /// As resolved from the settings, so within its limits.
    pub rate: RateControl,
}

impl RateSetup {
    /// The average NVENC aims for; 0 for none.
    fn average_bps(self) -> u32 {
        match self.rate {
            // Busy scenes run at the ceiling, and easy ones (the desktop) use less.
            RateControl::Flat => self.ceiling_bps,
            // NVENC's VBR keeps the average over the whole run, not over the
            // VBV window: after easy scenes it spends what they saved at up to
            // the ceiling, then settles to the average. A bigger VBV buffer
            // (tried 0.1 to 4 s) made no measurable difference, so it stays at
            // the flat mode's one second, the tightest bound on a burst.
            RateControl::Peak { average_mbps } => average_mbps.saturating_mul(1_000_000),
            // Constant quality, capped at the ceiling. As FFmpeg does, no
            // average: only the target and the max apply. (An average at the
            // ceiling, or an automatic VBV size, measured identical.)
            RateControl::Quality { .. } => 0,
        }
    }

    /// The constant-quality target (quality mode only; otherwise the
    /// preset's value, automatic, is left alone).
    fn target_quality(self) -> Option<u8> {
        match self.rate {
            // Resolved: within the codec's scale, at most 63.
            RateControl::Quality { level } => Some(level as u8),
            RateControl::Flat | RateControl::Peak { .. } => None,
        }
    }

    /// Puts this into the preset's rate control `rc`, leaving the rest of
    /// it as the preset set it.
    pub fn apply(self, rc: &mut NV_ENC_RC_PARAMS) {
        rc.version = RC_PARAMS_VER;
        rc.rateControlMode = NV_ENC_PARAMS_RC_VBR;
        rc.averageBitRate = self.average_bps();
        rc.maxBitRate = self.ceiling_bps;
        rc.vbvBufferSize = self.ceiling_bps; // one second
        rc.vbvInitialDelay = self.ceiling_bps;
        if let Some(quality) = self.target_quality() {
            rc.targetQuality = quality;
            rc.targetQualityLSB = 0;
        }
        rc.multiPass = NV_ENC_MULTI_PASS_DISABLED; // no extra GPU passes
        rc.set_enableLookahead(0);
        rc.set_enableAQ(1);
        rc.set_enableTemporalAQ(0);
    }
}

impl fmt::Display for RateSetup {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} rate control (average ", self.rate)?;
        match self.average_bps() {
            0 => f.write_str("auto")?,
            bps => write!(f, "{}", bps / 1_000_000)?,
        }
        write!(f, " Mbps, max {} Mbps, VBV 1.0 s at max", self.ceiling_bps / 1_000_000)?;
        if let Some(quality) = self.target_quality() {
            write!(f, ", target quality {quality}")?;
        }
        f.write_str(")")
    }
}

#[cfg(test)]
mod tests {
    use super::super::test_support::encode_scenes;
    use super::super::EncoderSettings;
    use super::*;
    use crate::media::VideoCodec;
    use anyhow::Result;
    use std::ptr;

    /// Encodes an easy stretch then a hard one in every rate-control mode
    /// at 1440p120 with a 300 Mbps ceiling, and prints the Mbps of each
    /// (run with `--nocapture` to see the table).
    #[test]
    #[ignore = "requires a Windows NVIDIA adapter with AV1, HEVC and H.264, and ffmpeg"]
    fn hardware_rate_control_follows_the_scene() -> Result<()> {
        let (device, context) = crate::platform::video::create_device()?;
        let ceiling_mbps = 300;
        let base = EncoderSettings {
            codec: VideoCodec::Av1,
            width: 2560,
            height: 1440,
            fps: 120,
            bitrate_bps: ceiling_mbps * 1_000_000,
            rate_control: RateControl::Flat,
            gop: 120,
        };
        let ceiling = f64::from(ceiling_mbps);
        let peak = RateControl::Peak { average_mbps: ceiling_mbps / 2 };
        let quality = |level| RateControl::Quality { level };
        // Peak gets a long hard stretch, to see it settle to its average.
        let modes = [
            (VideoCodec::Av1, RateControl::Flat, 4),
            (VideoCodec::Av1, peak, 16),
            (VideoCodec::Av1, quality(15), 4),
            (VideoCodec::Av1, quality(20), 4),
            (VideoCodec::Av1, quality(25), 4),
            (VideoCodec::Av1, quality(30), 4),
            (VideoCodec::Av1, quality(40), 4),
            (VideoCodec::Hevc, RateControl::Flat, 4),
            (VideoCodec::Hevc, peak, 16),
            (VideoCodec::Hevc, quality(15), 4),
            (VideoCodec::Hevc, quality(20), 4),
            (VideoCodec::Hevc, quality(30), 4),
            (VideoCodec::H264, RateControl::Flat, 4),
            (VideoCodec::H264, peak, 16),
            (VideoCodec::H264, quality(12), 4),
            (VideoCodec::H264, quality(15), 4),
            (VideoCodec::H264, quality(20), 4),
            (VideoCodec::H264, quality(30), 4),
        ];
        let mut quality_hard: Vec<(VideoCodec, f64)> = Vec::new();
        println!("codec | mode | hard s | easy Mbps | hard Mbps | last 4 s Mbps | worst second Mbps | most over the ceiling, s");
        for (codec, rate_control, hard_seconds) in modes {
            let run = encode_scenes(&device, &context, EncoderSettings { codec, rate_control, ..base.clone() }, hard_seconds)?;
            println!(
                "{} | {rate_control} | {hard_seconds} | {:.1} | {:.1} | {:.1} | {:.1} | {:.2}",
                codec.label(),
                run.easy_mbps,
                run.hard_mbps,
                run.settled_mbps,
                run.worst_second_mbps,
                run.worst_excess_s
            );
            let what = format!("{codec:?} {rate_control}");
            // What ran is what was asked for, not a silent fallback to flat.
            assert_eq!(run.applied, rate_control, "{what}");
            // The easy stretch costs far less than the hard one...
            assert!(run.easy_mbps * 5.0 < run.hard_mbps, "{what}: easy {:.1}, hard {:.1}", run.easy_mbps, run.hard_mbps);
            // ...and no stretch of the run takes more than the one-second
            // VBV buffer allows: a second's worth beyond the ceiling.
            assert!(run.worst_excess_s <= 1.02, "{what}: {:.2} s beyond the ceiling", run.worst_excess_s);
            // AV1 and HEVC stay well inside that: no second goes past the
            // ceiling by more than the replay buffer's 25% margin. H.264
            // spends most of the buffer after an easy stretch (one second at up to
            // 492 Mbps with a 300 Mbps ceiling, 4 s averaging 362).
            if codec != VideoCodec::H264 {
                assert!(run.worst_second_mbps <= ceiling * 1.25, "{what}: a second at {:.1} Mbps", run.worst_second_mbps);
            }
            match rate_control {
                // The hard stretch is hard enough to need the whole ceiling.
                RateControl::Flat => assert!(run.hard_mbps >= ceiling * 0.9, "{what}: hard {:.1}", run.hard_mbps),
                // Peak climbs well above its average after the cut, then
                // settles back to it.
                RateControl::Peak { average_mbps } => {
                    let average = f64::from(average_mbps);
                    assert!(run.hard_mbps >= average * 1.5, "{what}: hard {:.1}", run.hard_mbps);
                    assert!((average * 0.8..=average * 1.25).contains(&run.settled_mbps), "{what}: settled {:.1}", run.settled_mbps);
                }
                RateControl::Quality { .. } => quality_hard.push((codec, run.hard_mbps)),
            }
        }
        // Per codec, finest level first: a coarser level never costs more,
        // and the finest costs far more than the coarsest. H.264 12 and 15
        // are both held at the ceiling, where each spends what the VBV
        // buffer allows, so which costs more there is noise.
        for codec in [VideoCodec::Av1, VideoCodec::Hevc, VideoCodec::H264] {
            let hard: Vec<f64> = quality_hard.iter().filter(|q| q.0 == codec).map(|q| q.1).collect();
            let at_ceiling = |mbps: f64| codec == VideoCodec::H264 && mbps >= ceiling * 0.95;
            let coarser_costs_less = |pair: &[f64]| pair[1] <= pair[0] * 1.05 || at_ceiling(pair[0]);
            assert!(hard.windows(2).all(coarser_costs_less), "{codec:?} {hard:?}");
            assert!(hard[0] >= hard[hard.len() - 1] * 2.0, "{codec:?} {hard:?}");
        }
        Ok(())
    }

    /// Scores each codec's quality levels on a recorded scene, at 1440p120
    /// with a 300 Mbps ceiling (Auto's there), and prints a table (run with
    /// `--nocapture`): the measurement H.264's High and Insane (then Ultra) levels come
    /// from. `REVERIE_QUALITY_SOURCE` names the recording (at least
    /// 2560x1440 and 120 fps), `REVERIE_QUALITY_STARTS` the seconds where
    /// each stretch starts (default 0): one second to settle, then two
    /// scored. `REVERIE_QUALITY_RUNS` picks runs, e.g. "h26415,hevc16";
    /// with `REVERIE_QUALITY_KEEP` set, the clips are kept.
    #[test]
    #[ignore = "requires a Windows NVIDIA adapter with AV1, HEVC and H.264, ffmpeg with libvmaf, and a recording"]
    fn hardware_quality_levels_across_codecs() -> Result<()> {
        use super::super::test_support::{Stretch, encode_source, score};
        let source = std::path::PathBuf::from(std::env::var("REVERIE_QUALITY_SOURCE")?);
        let starts: Vec<f64> = std::env::var("REVERIE_QUALITY_STARTS")
            .unwrap_or_else(|_| "0".into())
            .split(',')
            .map(|s| s.trim().parse())
            .collect::<Result<_, _>>()?;
        let only: Option<Vec<String>> = std::env::var("REVERIE_QUALITY_RUNS").ok().map(|v| v.split(',').map(String::from).collect());
        let (device, context) = crate::platform::video::create_device()?;
        let (frames, warmup) = (360, 120);
        let dir = std::env::temp_dir().join(format!("reverie-quality-{}", std::process::id()));
        std::fs::create_dir_all(&dir)?;
        let base = EncoderSettings {
            codec: VideoCodec::Av1,
            width: 2560,
            height: 1440,
            fps: 120,
            bitrate_bps: 300_000_000,
            rate_control: RateControl::Flat,
            gop: 120,
        };
        let mut runs = vec![(VideoCodec::Av1, 20), (VideoCodec::Av1, 15), (VideoCodec::Hevc, 16), (VideoCodec::Hevc, 12)];
        runs.extend((10..=17).map(|level| (VideoCodec::H264, level)));
        println!("codec | level | start s | Mbps | VMAF | PSNR-Y dB | H.264 level");
        for (codec, level) in runs {
            if only.as_ref().is_some_and(|only| !only.contains(&format!("{}{level}", codec.config_name()))) {
                continue;
            }
            for &start in &starts {
                let out = dir.join(format!("{}-{level}-{start}.mp4", codec.config_name()));
                let settings = EncoderSettings { codec, rate_control: RateControl::Quality { level }, ..base.clone() };
                let stretch = Stretch { source: &source, start, frames, warmup };
                let (mbps, h264_level) = encode_source(&device, &context, settings, &stretch, &out)?;
                let (vmaf, psnr) = score(&out, &stretch)?;
                println!("{} | {level} | {start} | {mbps:.1} | {vmaf:.2} | {psnr:.2} | {h264_level}", codec.label());
            }
        }
        match std::env::var_os("REVERIE_QUALITY_KEEP") {
            Some(_) => println!("clips kept in {}", dir.display()),
            None => drop(std::fs::remove_dir_all(&dir)),
        }
        Ok(())
    }

    #[test]
    fn flat_rate_control_writes_what_0_4_3_wrote() {
        let size = std::mem::size_of::<NV_ENC_RC_PARAMS>();
        let bytes = |rc: &NV_ENC_RC_PARAMS| unsafe { std::slice::from_raw_parts(rc as *const _ as *const u8, size) }.to_vec();
        // A preset's rate control with every byte set, in two patterns, its
        // own quality target included, and each flag 0.4.3 sets the other
        // way round: leaving any assignment out shows.
        for fill in [0x5a, 0xa5] {
            let mut seed: NV_ENC_RC_PARAMS = unsafe { std::mem::zeroed() };
            unsafe { ptr::write_bytes(&mut seed as *mut NV_ENC_RC_PARAMS as *mut u8, fill, size) };
            seed.targetQuality = 33;
            seed.targetQualityLSB = 7;
            seed.set_enableLookahead(1);
            seed.set_enableAQ(0);
            seed.set_enableTemporalAQ(1);
            for bitrate_bps in [1_000_000, 150_000_000, 1_000_000_000] {
                // 0.4.3's assignments, frozen.
                let mut expected = seed;
                let rc = &mut expected;
                rc.version = RC_PARAMS_VER;
                rc.rateControlMode = NV_ENC_PARAMS_RC_VBR;
                rc.averageBitRate = bitrate_bps;
                rc.maxBitRate = bitrate_bps;
                rc.vbvBufferSize = bitrate_bps;
                rc.vbvInitialDelay = bitrate_bps;
                rc.multiPass = NV_ENC_MULTI_PASS_DISABLED;
                rc.set_enableLookahead(0);
                rc.set_enableAQ(1);
                rc.set_enableTemporalAQ(0);
                // Every frozen assignment changes the seed.
                for (field, changed) in [
                    ("version", seed.version != rc.version),
                    ("mode", seed.rateControlMode != rc.rateControlMode),
                    ("multi pass", seed.multiPass != rc.multiPass),
                    ("lookahead", seed.enableLookahead() != rc.enableLookahead()),
                    ("AQ", seed.enableAQ() != rc.enableAQ()),
                    ("temporal AQ", seed.enableTemporalAQ() != rc.enableTemporalAQ()),
                    ("average", seed.averageBitRate != rc.averageBitRate),
                    ("VBV", seed.vbvBufferSize != rc.vbvBufferSize),
                ] {
                    assert!(changed, "{fill:#x}: the seed already has 0.4.3's {field}");
                }

                let mut flat = seed;
                RateSetup { ceiling_bps: bitrate_bps, rate: RateControl::Flat }.apply(&mut flat);
                assert_eq!(bytes(&flat), bytes(&expected), "{fill:#x} {bitrate_bps}");
                assert_eq!((flat.targetQuality, flat.targetQualityLSB), (33, 7));

                // Quality mode sets its own target, and no average.
                let mut quality = seed;
                RateSetup { ceiling_bps: bitrate_bps, rate: RateControl::Quality { level: 25 } }.apply(&mut quality);
                assert_eq!((quality.targetQuality, quality.targetQualityLSB, quality.averageBitRate), (25, 0, 0));
                assert_eq!((quality.maxBitRate, quality.rateControlMode), (bitrate_bps, NV_ENC_PARAMS_RC_VBR));
            }
        }
    }

    #[test]
    fn modes_differ_only_in_average_and_target() {
        let ceiling_bps = 300_000_000;
        let applied = |rate| {
            let mut rc: NV_ENC_RC_PARAMS = unsafe { std::mem::zeroed() };
            RateSetup { ceiling_bps, rate }.apply(&mut rc);
            rc
        };
        let flat = applied(RateControl::Flat);
        let mut peak = applied(RateControl::Peak { average_mbps: 150 });
        assert_eq!(peak.averageBitRate, 150_000_000);
        peak.averageBitRate = flat.averageBitRate;
        let mut quality = applied(RateControl::Quality { level: 63 });
        assert_eq!((quality.averageBitRate, quality.targetQuality), (0, 63));
        (quality.averageBitRate, quality.targetQuality) = (flat.averageBitRate, flat.targetQuality);
        let size = std::mem::size_of::<NV_ENC_RC_PARAMS>();
        let bytes = |rc: &NV_ENC_RC_PARAMS| unsafe { std::slice::from_raw_parts(rc as *const _ as *const u8, size) }.to_vec();
        assert_eq!(bytes(&peak), bytes(&flat));
        assert_eq!(bytes(&quality), bytes(&flat));

        let described = |rate| RateSetup { ceiling_bps, rate }.to_string();
        assert_eq!(described(RateControl::Flat), "flat rate control (average 300 Mbps, max 300 Mbps, VBV 1.0 s at max)");
        assert_eq!(
            described(RateControl::Quality { level: 25 }),
            "quality 25 rate control (average auto Mbps, max 300 Mbps, VBV 1.0 s at max, target quality 25)"
        );
    }
}
