//! The short chimes Reverie plays for a clip save and once a recording is
//! saved, so a save is noticed even when the card is hidden behind other
//! windows, and the sound of a clip save that failed after its chime.
//! They are soft marimba notes with a little room, WAV files built into
//! the .exe from `assets/chimes/` (made by `assets/chimes/make_chimes.py`,
//! which can make them again byte for byte).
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
//!   falling and a little softer) and its card says "Clip not saved";
//! - a recording's chime plays after the recording is stopped and its file
//!   written.
//!
//! The PC sound capture hears them like any other sound, so one can be
//! heard in a later clip (even a clip saved while this one is still being
//! written), or in a recording that is still running when a clip is saved.

use std::time::Duration;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Chime {
    /// A clip was saved: two notes rising a fourth (A4, D5).
    ClipSaved,
    /// A recording was stopped and saved: the same rise with a low note in
    /// front (D4, A4, D5).
    RecordingSaved,
    /// A clip save failed after its `ClipSaved` chime: two lower notes
    /// falling a minor third (F4, D4) with a softer mallet, so it can't
    /// pass for either chime.
    ClipFailed,
}

impl Chime {
    pub const ALL: [Chime; 3] = [Chime::ClipSaved, Chime::RecordingSaved, Chime::ClipFailed];

    /// How long the chime plays, room tail included: the length of its
    /// samples, from its WAV header.
    pub fn duration(self) -> Duration {
        let file = self.file();
        let (bytes_per_second, data_len) = (u32_at(file, 28) as u64, u32_at(file, 40) as u64);
        Duration::from_micros(data_len * 1_000_000 / bytes_per_second)
    }

    /// A copy of the chime's WAV file: 48 kHz, 16-bit, stereo PCM, with a
    /// canonical 44-byte header (the samples start at byte 44).
    pub fn wav(self) -> Vec<u8> {
        self.file().to_vec()
    }

    fn file(self) -> &'static [u8] {
        match self {
            Chime::ClipSaved => include_bytes!("../assets/chimes/clip-saved.wav"),
            Chime::RecordingSaved => include_bytes!("../assets/chimes/recording-saved.wav"),
            Chime::ClipFailed => include_bytes!("../assets/chimes/clip-failed.wav"),
        }
    }
}

fn u32_at(bytes: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn u16_at(bytes: &[u8], at: usize) -> u16 {
        u16::from_le_bytes(bytes[at..at + 2].try_into().unwrap())
    }

    /// The tray plays the files as they are, and anything that changes the
    /// samples in place needs them to start at byte 44.
    #[test]
    fn each_file_is_48k_16_bit_stereo_pcm_with_a_canonical_header() {
        for chime in Chime::ALL {
            let w = chime.wav();
            assert_eq!(&w[0..4], b"RIFF", "{chime:?}");
            assert_eq!(u32_at(&w, 4) as usize, w.len() - 8, "{chime:?}");
            assert_eq!(&w[8..16], b"WAVEfmt ", "{chime:?}");
            assert_eq!(u32_at(&w, 16), 16, "{chime:?}: fmt chunk size");
            assert_eq!(u16_at(&w, 20), 1, "{chime:?}: PCM");
            assert_eq!(u16_at(&w, 22), 2, "{chime:?}: channels");
            assert_eq!(u32_at(&w, 24), 48_000, "{chime:?}: sample rate");
            assert_eq!(u32_at(&w, 28), 48_000 * 4, "{chime:?}: bytes per second");
            assert_eq!(u16_at(&w, 32), 4, "{chime:?}: block align");
            assert_eq!(u16_at(&w, 34), 16, "{chime:?}: bits per sample");
            assert_eq!(&w[36..40], b"data", "{chime:?}");
            assert_eq!(u32_at(&w, 40) as usize, w.len() - 44, "{chime:?}");
            assert_eq!((w.len() - 44) % 4, 0, "{chime:?}: whole frames");
        }
    }

    /// `save_card` holds clip chimes back for the failure sound's whole
    /// `duration`, so these are the lengths it waits.
    #[test]
    fn lengths_include_the_room_tail() {
        assert_eq!(Chime::ClipSaved.duration(), Duration::from_millis(700));
        assert_eq!(Chime::RecordingSaved.duration(), Duration::from_millis(850));
        assert_eq!(Chime::ClipFailed.duration(), Duration::from_millis(800));
    }

    #[test]
    fn quiet_and_silent_at_both_ends() {
        for chime in Chime::ALL {
            let w = chime.wav();
            let samples: Vec<i16> = w[44..].as_chunks::<2>().0.iter().map(|&c| i16::from_le_bytes(c)).collect();
            // Peaks about -24 to -20 dBFS: a notification, not an alarm.
            let peak = samples.iter().map(|s| s.unsigned_abs()).max().unwrap();
            assert!((2_000..3_300).contains(&peak), "{chime:?}: {peak}");
            // The first and last frames, both channels, are zero: no click.
            assert_eq!(samples[..2], [0, 0], "{chime:?}");
            assert_eq!(samples[samples.len() - 2..], [0, 0], "{chime:?}");
        }
    }

    #[test]
    fn the_three_differ() {
        let [a, b, c] = Chime::ALL.map(Chime::wav);
        assert!(a != b && b != c && a != c);
    }
}
