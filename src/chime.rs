//! The short chimes glean plays for a clip save and once a recording is
//! saved, so a save is noticed even when the card is hidden behind other
//! windows. They are synthesised here as WAV files (two soft sine notes,
//! about a third of a second), so nothing extra ships with the app.
//!
//! A chime never plays before the content of the file it announces is
//! settled, so that file never contains it:
//! - a clip's chime plays once, as soon as the replay buffer has been
//!   snapshotted (`app::SaveEvent::Started`), from RAM and from the SSD
//!   alike: the file holds only packets captured before that snapshot.
//!   From RAM they are the snapshot's own packets; from the SSD a save
//!   that starts over after an overwrite takes what is left of the same
//!   snapshot, never newer packets (`replay::write_clip`). A save that
//!   then fails has had its chime, and its card says "Clip not saved";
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
}

impl Chime {
    pub const ALL: [Chime; 2] = [Chime::ClipSaved, Chime::RecordingSaved];

    /// The chime as a complete WAV file: 48 kHz, mono, 16-bit.
    pub fn wav(self) -> Vec<u8> {
        // G5 and D6, a fifth apart: bright but soft.
        let (low, high) = (783.99, 1174.66);
        let notes = match self {
            Chime::ClipSaved => [(low, 0.0), (high, 0.09)],
            Chime::RecordingSaved => [(high, 0.0), (low, 0.09)],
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
            let peak = samples.iter().map(|s| s.unsigned_abs()).max().unwrap();
            assert!(peak > 2_000 && peak < (i16::MAX as f32 * 0.25) as u16, "{peak}");
            // Starts and ends at silence: no clicks.
            assert_eq!(samples[0], 0);
            assert!(samples.last().unwrap().unsigned_abs() < 50);
        }
        assert_ne!(Chime::ClipSaved.wav(), Chime::RecordingSaved.wav());
    }
}
