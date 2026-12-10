//! AAC helpers: the AudioSpecificConfig for `esds`, and ADTS splitting for
//! tests and tooling (the live encoder produces raw AAC frames).

use anyhow::{Result, bail};

const SAMPLE_RATES: [u32; 13] = [
    96000, 88200, 64000, 48000, 44100, 32000, 24000, 22050, 16000, 12000, 11025, 8000, 7350,
];

/// AAC-LC AudioSpecificConfig (2 bytes).
pub fn audio_specific_config(sample_rate: u32, channels: u16) -> Result<[u8; 2]> {
    let Some(freq_index) = SAMPLE_RATES.iter().position(|&r| r == sample_rate) else {
        bail!("unsupported AAC sample rate {sample_rate}");
    };
    if !(1..=7).contains(&channels) {
        bail!("unsupported AAC channel count {channels}");
    }
    let object_type = 2u16; // AAC LC
    let v = (object_type << 11) | ((freq_index as u16) << 7) | (channels << 3);
    Ok(v.to_be_bytes())
}

/// Split an ADTS stream into raw AAC frames.
pub fn split_adts(data: &[u8]) -> Result<Vec<&[u8]>> {
    let mut frames = Vec::new();
    let mut i = 0;
    while i + 7 <= data.len() {
        if data[i] != 0xFF || data[i + 1] & 0xF0 != 0xF0 {
            bail!("lost ADTS sync at byte {i}");
        }
        let protection_absent = data[i + 1] & 1 == 1;
        let header = if protection_absent { 7 } else { 9 };
        let len = (((data[i + 3] & 0x03) as usize) << 11)
            | ((data[i + 4] as usize) << 3)
            | ((data[i + 5] as usize) >> 5);
        if len < header || i + len > data.len() {
            bail!("bad ADTS frame length at byte {i}");
        }
        frames.push(&data[i + header..i + len]);
        i += len;
    }
    Ok(frames)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn asc_for_48k_stereo() {
        // LC (2), index 3, 2 channels: 00010 0011 0010 000 -> 0x11 0x90
        assert_eq!(audio_specific_config(48_000, 2).unwrap(), [0x11, 0x90]);
        assert!(audio_specific_config(47_999, 2).is_err());
    }
}
