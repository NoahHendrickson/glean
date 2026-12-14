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
/// The loudest volume; anything above reads as this.
pub const MAX: u8 = 100;

/// The gain at volume 1 and at `MAX`, in dB.
const QUIETEST_DB: f32 = -24.0;
const LOUDEST_DB: f32 = 12.0;

/// The gain at `volume`, in dB; None at 0 (silent).
pub fn gain_db(volume: u8) -> Option<f32> {
    match volume.min(MAX) {
        0 => None,
        v => Some(QUIETEST_DB + (v - 1) as f32 * (LOUDEST_DB - QUIETEST_DB) / (MAX - 1) as f32),
    }
}

/// The gain at `volume` as a factor on the samples: 0 when silent, 1 at
/// `DEFAULT`.
pub fn gain(volume: u8) -> f32 {
    gain_db(volume).map_or(0.0, |db| 10f32.powf(db / 20.0))
}

/// `wav`, a 16-bit PCM WAV file, with its samples scaled to `volume`.
/// Every other byte is kept, so the header stays valid. At `DEFAULT` the
/// file is returned as it is. A WAV that isn't 16-bit PCM (the chimes
/// always are; a test checks) is returned unchanged.
pub fn scale_wav(wav: &[u8], volume: u8) -> Vec<u8> {
    let mut out = wav.to_vec();
    let g = gain(volume);
    if g == 1.0 {
        return out;
    }
    let Some(data) = pcm16_data(wav) else { return out };
    for chunk in out[data].chunks_exact_mut(2) {
        let s = i16::from_le_bytes([chunk[0], chunk[1]]) as f32 * g;
        let scaled = s.round().clamp(i16::MIN as f32, i16::MAX as f32) as i16;
        chunk.copy_from_slice(&scaled.to_le_bytes());
    }
    out
}

/// Where the samples of a 16-bit PCM WAV are, walking its chunks; None if
/// it is anything else.
fn pcm16_data(wav: &[u8]) -> Option<std::ops::Range<usize>> {
    if wav.len() < 12 || &wav[0..4] != b"RIFF" || &wav[8..12] != b"WAVE" {
        return None;
    }
    let u16_at = |at: usize| wav.get(at..at + 2).map(|b| u16::from_le_bytes([b[0], b[1]]));
    let (mut at, mut pcm16, mut data) = (12, false, None);
    while at + 8 <= wav.len() {
        let size = u32::from_le_bytes(wav[at + 4..at + 8].try_into().ok()?) as usize;
        let body = at + 8;
        let end = body.saturating_add(size).min(wav.len());
        match &wav[at..at + 4] {
            b"fmt " => pcm16 = u16_at(body) == Some(1) && u16_at(body + 14) == Some(16),
            b"data" => data = Some(body..body + (end - body) / 2 * 2),
            _ => {}
        }
        // Chunks are padded to an even length.
        at = body.saturating_add(size).saturating_add(size & 1);
    }
    data.filter(|_| pcm16)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chime::Chime;

    fn samples(wav: &[u8]) -> Vec<i16> {
        wav[pcm16_data(wav).unwrap()].chunks_exact(2).map(|c| i16::from_le_bytes([c[0], c[1]])).collect()
    }

    /// A 48 kHz mono 16-bit PCM WAV of `s`.
    fn wav_of(s: &[i16]) -> Vec<u8> {
        let data = (s.len() * 2) as u32;
        let fmt = [1u16.to_le_bytes(), 1u16.to_le_bytes()].concat();
        let rates = [48_000u32.to_le_bytes(), 96_000u32.to_le_bytes()].concat();
        let align = [2u16.to_le_bytes(), 16u16.to_le_bytes()].concat();
        [
            b"RIFF".as_slice(),
            &(36 + data).to_le_bytes(),
            b"WAVEfmt ",
            &16u32.to_le_bytes(),
            &fmt,
            &rates,
            &align,
            b"data",
            &data.to_le_bytes(),
            &s.iter().flat_map(|v| v.to_le_bytes()).collect::<Vec<u8>>(),
        ]
        .concat()
    }

    #[test]
    fn zero_is_silent() {
        assert_eq!(gain_db(0), None);
        assert_eq!(gain(0), 0.0);
        for chime in Chime::ALL {
            let wav = chime.wav();
            let quiet = scale_wav(&wav, 0);
            assert_eq!(quiet.len(), wav.len());
            assert_eq!(quiet[..44], wav[..44], "the header is kept");
            assert!(samples(&quiet).iter().all(|&s| s == 0));
        }
    }

    #[test]
    fn the_default_is_the_chime_as_designed() {
        assert_eq!(DEFAULT, 67);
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
        // Above the maximum reads as the maximum.
        assert_eq!(gain_db(250), gain_db(MAX));
    }

    #[test]
    fn louder_at_every_step() {
        for v in 0..MAX {
            assert!(gain(v + 1) > gain(v), "{v}");
        }
        // And so is each chime's peak, until it reaches full scale.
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
        let out = samples(&scale_wav(&wav_of(&loud), MAX));
        let g = gain(MAX);
        for (&s, &o) in loud.iter().zip(&out) {
            let want = (s as f32 * g).round().clamp(i16::MIN as f32, i16::MAX as f32) as i16;
            assert_eq!(o, want, "{s}");
            // Same sign, never smaller.
            assert!(s.signum() == o.signum() && o.unsigned_abs() >= s.unsigned_abs(), "{s} -> {o}");
        }
        assert_eq!(&out[5..], [i16::MAX, i16::MIN, i16::MAX, i16::MIN]);
        // Quieter: about a quarter at volume 34 (-12 dB).
        let quiet = samples(&scale_wav(&wav_of(&loud), 34));
        assert!((quiet[5] as f32 / 20000.0 - gain(34)).abs() < 0.001);
        assert!((gain_db(34).unwrap() + 12.0).abs() < 1e-4);
    }

    #[test]
    fn a_wav_it_cannot_read_is_left_alone() {
        let mut eight_bit = wav_of(&[1000, -1000]);
        eight_bit[34..36].copy_from_slice(&8u16.to_le_bytes());
        assert_eq!(scale_wav(&eight_bit, 10), eight_bit);
        assert_eq!(scale_wav(b"not a wav", 10), b"not a wav");
        assert_eq!(scale_wav(&[], 10), Vec::<u8>::new());
        // A chunk before the samples is skipped over.
        let mut listed = wav_of(&[1000, -1000]);
        let list = [b"LIST".as_slice(), &3u32.to_le_bytes(), b"abc\0"].concat();
        listed.splice(36..36, list);
        assert_eq!(samples(&scale_wav(&listed, 0)), [0, 0]);
    }
}
