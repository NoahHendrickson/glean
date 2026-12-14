//! The short chimes Reverie plays for a clip save and once a recording is
//! saved, so a save is noticed even when the card is hidden behind other
//! windows, and the sound of a clip save that failed after its chime.
//! They are synthesised here as WAV files (two soft sine notes, about a
//! third of a second), so nothing extra ships with the app.
//!
//! A chime never plays before the content of the file it announces is
//! settled, so that file never contains it:
//! - a clip's chime plays once, as soon as the replay buffer has been
//!   snapshotted (`clip_save::SaveEvent::Started`), from RAM and from the
//!   SSD alike: the file holds only packets captured before that snapshot.
//!   From RAM they are the snapshot's own packets; from the SSD a save
//!   that starts over after an overwrite takes what is left of the same
//!   snapshot, never newer packets (`replay::write_clip`). A save that
//!   then fails has had its chime, so the failure sound follows (lower,
//!   falling, as loud and as long) and its card says "Clip not saved";
//! - a recording's chime plays after the recording is stopped and its file
//!   written.
//!
//! The PC sound capture hears them like any other sound, so one can be
//! heard in a later clip (even a clip saved while this one is still being
//! written), or in a recording that is still running when a clip is saved.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Chime {
    /// A clip was saved: two notes going up.
    ClipSaved,
    /// A recording was stopped and saved: the same notes going down.
    RecordingSaved,
    /// A clip save failed after its `ClipSaved` chime: two lower notes
    /// going down, a tritone apart, so it can't pass for either chime.
    ClipFailed,
}

impl Chime {
    pub const ALL: [Chime; 3] = [Chime::ClipSaved, Chime::RecordingSaved, Chime::ClipFailed];

    /// How long the chime plays: the length of its WAV.
    pub fn duration(self) -> std::time::Duration {
        std::time::Duration::from_secs_f32(LENGTH_S)
    }

    /// The chime as a complete WAV file: 48 kHz, mono, 16-bit.
    pub fn wav(self) -> Vec<u8> {
        // G5 and D6, a fifth apart: bright but soft.
        let (low, high) = (783.99, 1174.66);
        let notes = match self {
            Chime::ClipSaved => [(low, 0.0), (high, 0.09)],
            Chime::RecordingSaved => [(high, 0.0), (low, 0.09)],
            // B4 down to F4, below both notes above.
            Chime::ClipFailed => [(493.88, 0.0), (349.23, 0.09)],
        };
        wav(&synth(&notes))
    }
}

const RATE: u32 = 48_000;
/// Peak level, well below full scale: a notification, not an alarm.
const LEVEL: f32 = 0.2;
const LENGTH_S: f32 = 0.34;

/// Notes as (frequency in Hz, start in seconds), each a sine with a little
/// second harmonic, a 5 ms attack and an exponential decay.
fn synth(notes: &[(f32, f32)]) -> Vec<i16> {
    let n = (RATE as f32 * LENGTH_S) as usize;
    (0..n)
        .map(|i| {
            let t = i as f32 / RATE as f32;
            let v: f32 = notes
                .iter()
                .filter(|(_, start)| t >= *start)
                .map(|&(f, start)| {
                    let dt = t - start;
                    let attack = (dt / 0.005).min(1.0);
                    let env = attack * (-dt / 0.07).exp();
                    let phase = std::f32::consts::TAU * f * dt;
                    env * (phase.sin() + 0.15 * (2.0 * phase).sin())
                })
                .sum();
            // A 10 ms fade at the very end so it never clicks.
            let tail = ((LENGTH_S - t) / 0.01).clamp(0.0, 1.0);
            ((v * tail * LEVEL / 1.15).clamp(-1.0, 1.0) * i16::MAX as f32) as i16
        })
        .collect()
}

/// A canonical 44-byte-header PCM WAV.
fn wav(samples: &[i16]) -> Vec<u8> {
    let data_len = (samples.len() * 2) as u32;
    let mut out = Vec::with_capacity(44 + data_len as usize);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(36 + data_len).to_le_bytes());
    out.extend_from_slice(b"WAVEfmt ");
    out.extend_from_slice(&16u32.to_le_bytes()); // fmt chunk size
    out.extend_from_slice(&1u16.to_le_bytes()); // PCM
    out.extend_from_slice(&1u16.to_le_bytes()); // mono
    out.extend_from_slice(&RATE.to_le_bytes());
    out.extend_from_slice(&(RATE * 2).to_le_bytes()); // bytes per second
    out.extend_from_slice(&2u16.to_le_bytes()); // block align
    out.extend_from_slice(&16u16.to_le_bytes()); // bits per sample
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data_len.to_le_bytes());
    for s in samples {
        out.extend_from_slice(&s.to_le_bytes());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chimes_are_short_quiet_valid_wavs() {
        for chime in Chime::ALL {
            let w = chime.wav();
            assert_eq!(&w[0..4], b"RIFF");
            assert_eq!(&w[8..16], b"WAVEfmt ");
            assert_eq!(u32::from_le_bytes(w[4..8].try_into().unwrap()) as usize, w.len() - 8);
            assert_eq!(u32::from_le_bytes(w[40..44].try_into().unwrap()) as usize, w.len() - 44);
            let samples: Vec<i16> = w[44..].as_chunks::<2>().0.iter().map(|&c| i16::from_le_bytes(c)).collect();
            let secs = samples.len() as f32 / RATE as f32;
            assert!((0.3..0.4).contains(&secs), "{secs}");
            assert!((chime.duration().as_secs_f32() - secs).abs() < 0.001, "{secs}");
            let peak = samples.iter().map(|s| s.unsigned_abs()).max().unwrap();
            assert!(peak > 2_000 && peak < (i16::MAX as f32 * 0.25) as u16, "{peak}");
            // Starts and ends at silence: no clicks.
            assert_eq!(samples[0], 0);
            assert!(samples.last().unwrap().unsigned_abs() < 50);
        }
        assert_ne!(Chime::ClipSaved.wav(), Chime::RecordingSaved.wav());
    }

    /// The pitch around `at` seconds, from the zero crossings in 60 ms.
    fn pitch(samples: &[i16], at: f32) -> f32 {
        let window = &samples[(at * RATE as f32) as usize..((at + 0.06) * RATE as f32) as usize];
        let crossings = window.windows(2).filter(|w| (w[0] < 0) != (w[1] < 0)).count();
        crossings as f32 / 2.0 / 0.06
    }

    /// The failure sound is as long and about as loud as the clip chime,
    /// and its two notes fall, both below the chime's lower one.
    #[test]
    fn the_failure_sound_is_lower_and_falls() {
        let samples = |c: Chime| -> Vec<i16> {
            c.wav()[44..].as_chunks::<2>().0.iter().map(|&s| i16::from_le_bytes(s)).collect()
        };
        let (failed, saved) = (samples(Chime::ClipFailed), samples(Chime::ClipSaved));
        assert_eq!(failed.len(), saved.len());
        let peak = |s: &[i16]| s.iter().map(|s| s.unsigned_abs()).max().unwrap() as f32;
        let ratio = peak(&failed) / peak(&saved);
        assert!((0.8..1.25).contains(&ratio), "{ratio}");
        // The first note alone, then the second (the first has decayed).
        let (first, second) = (pitch(&failed, 0.015), pitch(&failed, 0.2));
        assert!((first - 493.88).abs() < 25.0, "{first}");
        assert!((second - 349.23).abs() < 25.0, "{second}");
        // The clip chime, measured the same way, starts on G5.
        let saved_low = pitch(&saved, 0.015);
        assert!((saved_low - 783.99).abs() < 25.0, "{saved_low}");
        assert!(first < saved_low && second < first);
        assert!(Chime::ALL.iter().all(|&c| c == Chime::ClipFailed || c.wav() != Chime::ClipFailed.wav()));
    }
}
