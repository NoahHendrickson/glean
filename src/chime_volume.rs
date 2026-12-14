//! The chime's volume, `notice.volume`: a whole-number percent from 0 to
//! 100, applied to the chimes' WAVs (`crate::chime`) as a gain on their
//! samples, so the sounds themselves are synthesised the same way at any
//! volume.
//!
//! 0 is silent. From 1 to 100 the gain runs evenly in decibels from
//! -24 dB to +12 dB, so each step is the same audible change (36/99 dB).
//! The default, 67, is exactly 0 dB: the chime as designed. Above it the
//! chime gets louder than designed; samples that would pass full scale
//! are clamped there rather than wrapping round.

/// The default volume: the chime as designed (0 dB).
pub const DEFAULT: u8 = 67;
/// The loudest volume.
const MAX: u8 = 100;

/// The gain at volume 1 and at `MAX`, in dB.
const QUIETEST_DB: f32 = -24.0;
const LOUDEST_DB: f32 = 12.0;

/// The chimes' WAVs (`crate::chime`) have a canonical 44-byte header, then
/// 16-bit PCM samples, interleaved if there is more than one channel.
const HEADER: usize = 44;

/// The gain at `volume`, in dB; None at 0 (silent).
fn gain_db(volume: u8) -> Option<f32> {
    match volume {
        0 => None,
        v => Some(QUIETEST_DB + (v - 1) as f32 * (LOUDEST_DB - QUIETEST_DB) / (MAX - 1) as f32),
    }
}

/// The gain at `volume` as a factor on the samples: 0 when silent, 1 at
/// `DEFAULT`.
fn gain(volume: u8) -> f32 {
    gain_db(volume).map_or(0.0, |db| 10f32.powf(db / 20.0))
}

/// `wav`, one of the chimes' WAVs, with its samples scaled to `volume`.
/// The header is kept as it is.
pub fn scale_wav(wav: &[u8], volume: u8) -> Vec<u8> {
    let g = gain(volume);
    let mut out = wav.to_vec();
    for chunk in out[HEADER..].as_chunks_mut::<2>().0 {
        let s = i16::from_le_bytes(*chunk) as f32 * g;
        let scaled = s.round().clamp(i16::MIN as f32, i16::MAX as f32) as i16;
        chunk.copy_from_slice(&scaled.to_le_bytes());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chime::Chime;

    fn samples(wav: &[u8]) -> Vec<i16> {
        wav[HEADER..].as_chunks::<2>().0.iter().map(|&c| i16::from_le_bytes(c)).collect()
    }

    #[test]
    fn zero_is_silent() {
        assert_eq!(gain_db(0), None);
        assert_eq!(gain(0), 0.0);
        for chime in Chime::ALL {
            let wav = chime.wav();
            let quiet = scale_wav(&wav, 0);
            assert_eq!(quiet.len(), wav.len());
            assert_eq!(quiet[..HEADER], wav[..HEADER], "the header is kept");
            assert!(samples(&quiet).iter().all(|&s| s == 0));
        }
    }

    #[test]
    fn the_default_is_the_chime_as_designed() {
        assert_eq!(gain_db(DEFAULT), Some(0.0));
        assert_eq!(gain(DEFAULT), 1.0);
        for chime in Chime::ALL {
            assert_eq!(scale_wav(&chime.wav(), DEFAULT), chime.wav());
        }
    }

    #[test]
    fn runs_evenly_in_db_from_minus_24_to_plus_12() {
        assert_eq!(gain_db(1), Some(-24.0));
        assert!((gain_db(MAX).unwrap() - 12.0).abs() < 1e-4);
        assert!((gain(MAX) - 3.981).abs() < 0.001, "{}", gain(MAX));
        let step = 36.0 / 99.0;
        for v in 1..MAX {
            let d = gain_db(v + 1).unwrap() - gain_db(v).unwrap();
            assert!((d - step).abs() < 1e-4, "{v}: {d}");
        }
    }

    #[test]
    fn the_peak_never_drops_as_the_volume_rises() {
        let peak = |wav: &[u8]| samples(wav).iter().map(|s| s.unsigned_abs()).max().unwrap();
        let wav = Chime::ClipSaved.wav();
        let peaks: Vec<u16> = (0..=MAX).map(|v| peak(&scale_wav(&wav, v))).collect();
        assert!(peaks.windows(2).all(|w| w[0] <= w[1]), "{peaks:?}");
        assert_eq!(peaks[0], 0);
        assert_eq!(peaks[DEFAULT as usize], peak(&wav));
    }

    #[test]
    fn scaled_samples_are_clamped_never_wrapped() {
        let loud = [0, 1000, -1000, 9000, -9000, 20000, -20000, i16::MAX, i16::MIN];
        let body: Vec<u8> = loud.iter().flat_map(|v| v.to_le_bytes()).collect();
        let wav = [&Chime::ClipSaved.wav()[..HEADER], &body].concat();
        let out = samples(&scale_wav(&wav, MAX));
        for (&s, &o) in loud.iter().zip(&out) {
            // Same sign, never smaller.
            assert!(s.signum() == o.signum() && o.unsigned_abs() >= s.unsigned_abs(), "{s} -> {o}");
        }
        assert_eq!(&out[5..], [i16::MAX, i16::MIN, i16::MAX, i16::MIN]);
    }
}
