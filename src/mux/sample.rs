//! Turning encoder output into MP4 video samples, once, when it is encoded.
//!
//! The replay buffer and the recording tap carry finished samples, so a
//! sample's size is the stored packet's length and saving a clip never has
//! to convert (or copy) a payload: `write_mp4` can lay out the whole file
//! from the packet index alone and stream the bytes straight from the
//! buffer. What the sample entry needs (`hvcC`, `avcC` or `av1C`) is collected
//! during the conversion and travels with the stream's `VideoParams`.

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

use super::av1::{OBU_SEQUENCE_HEADER, TemporalUnits, parse_obus, tu_to_sample};
use super::h264::{self, AvcParamSets};
use super::hevc::{ParamSets, annexb_to_sample};
use crate::media::VideoCodec;

/// What a video track's sample entry is built from, taken from the stream
/// as it was converted.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum CodecConfig {
    /// Every distinct VPS, SPS and PPS seen, in order (for `hvcC`). They
    /// are not in the samples.
    Hevc(ParamSets),
    /// The first sequence header OBU seen, with its size field (for
    /// `av1C`). Sequence headers also stay in the samples, as sync
    /// samples need.
    Av1 { seq_obu: Vec<u8> },
    /// Every distinct SPS and PPS seen, in order (for `avcC`). They are not
    /// in the samples.
    H264(AvcParamSets),
}

impl CodecConfig {
    pub fn codec(&self) -> VideoCodec {
        match self {
            CodecConfig::Hevc(_) => VideoCodec::Hevc,
            CodecConfig::Av1 { .. } => VideoCodec::Av1,
            CodecConfig::H264(_) => VideoCodec::H264,
        }
    }
}

/// Converts one stream's encoder packets to MP4 samples, in order, and
/// collects its `CodecConfig`.
///
/// - HEVC and H.264: one Annex B access unit becomes 4-byte length-prefixed
///   NAL units; parameter sets move to the config and access unit
///   delimiters go.
/// - AV1: one temporal unit loses its temporal delimiter, padding,
///   redundant frame headers and tile lists, and every OBU gets a size
///   field. Key frames are still recognised by `av1::is_sync_sample`.
///
/// Converting a converted AV1 sample again gives the same bytes.
pub struct SampleConverter {
    state: State,
    /// The config gained something since `new_config` last returned it.
    changed: bool,
}

enum State {
    Hevc(ParamSets),
    Av1(Option<Vec<u8>>),
    H264(AvcParamSets),
}

impl SampleConverter {
    pub fn new(codec: VideoCodec) -> Result<Self> {
        let state = match codec {
            VideoCodec::Hevc => State::Hevc(ParamSets::default()),
            VideoCodec::Av1 => State::Av1(None),
            VideoCodec::H264 => State::H264(AvcParamSets::default()),
        };
        Ok(Self { state, changed: false })
    }

    /// One packet's sample bytes.
    pub fn convert(&mut self, data: &[u8]) -> Result<Vec<u8>> {
        match &mut self.state {
            State::Hevc(ps) => {
                let before = (ps.vps.len(), ps.sps.len(), ps.pps.len());
                let sample = annexb_to_sample(data, ps);
                self.changed |= before != (ps.vps.len(), ps.sps.len(), ps.pps.len());
                Ok(sample)
            }
            State::Av1(seq_obu) => {
                let had = seq_obu.is_some();
                let sample = tu_to_sample(data, seq_obu).context("reading an AV1 temporal unit")?;
                self.changed |= !had && seq_obu.is_some();
                Ok(sample)
            }
            State::H264(ps) => {
                let before = (ps.sps.len(), ps.pps.len());
                let sample = h264::annexb_to_sample(data, ps);
                self.changed |= before != (ps.sps.len(), ps.pps.len());
                Ok(sample)
            }
        }
    }

    pub fn convert_av1_buffer(&mut self, units: &mut TemporalUnits, data: &[u8]) -> Result<Vec<Vec<u8>>> {
        let State::Av1(seq_obu) = &mut self.state else { bail!("AV1 buffer sent to another codec's converter") };
        let samples = units.push_samples(data)?;
        if seq_obu.is_none() {
            for sample in &samples {
                if let Some(seq) = parse_obus(sample)?.into_iter().find(|obu| obu.obu_type == OBU_SEQUENCE_HEADER) {
                    *seq_obu = Some(sample[seq.offset..seq.offset + seq.len].to_vec());
                    self.changed = true;
                    break;
                }
            }
        }
        Ok(samples)
    }

    /// The configuration collected so far, once it is complete: HEVC needs
    /// a VPS, an SPS and a PPS, H.264 an SPS and a PPS, AV1 a sequence
    /// header.
    pub fn config(&self) -> Option<CodecConfig> {
        match &self.state {
            State::Hevc(ps) => ps.is_complete().then(|| CodecConfig::Hevc(ps.clone())),
            State::Av1(seq_obu) => seq_obu.clone().map(|seq_obu| CodecConfig::Av1 { seq_obu }),
            State::H264(ps) => ps.is_complete().then(|| CodecConfig::H264(ps.clone())),
        }
    }

    /// The configuration, when it is complete and has changed since the
    /// last call: once after the first key frame, and again only if the
    /// stream ever brings a parameter set not seen before.
    pub fn new_config(&mut self) -> Option<CodecConfig> {
        if !self.changed {
            return None;
        }
        let config = self.config()?;
        self.changed = false;
        Some(config)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hevc_config_arrives_with_the_first_keyframe_and_only_changes_once() {
        let key = [
            0, 0, 0, 1, 0x46, 1, 0x50, // AUD
            0, 0, 0, 1, 0x40, 1, 0xAA, // VPS
            0, 0, 0, 1, 0x42, 1, 0xBB, // SPS
            0, 0, 0, 1, 0x44, 1, 0xCC, // PPS
            0, 0, 0, 1, 0x26, 1, 0xAF, 0x11, // IDR slice
        ];
        let inter = [0, 0, 0, 1, 0x02, 1, 0xAF, 0x22];
        let mut conv = SampleConverter::new(VideoCodec::Hevc).unwrap();
        assert_eq!(conv.convert(&inter).unwrap(), [0, 0, 0, 4, 0x02, 1, 0xAF, 0x22]);
        assert!(conv.new_config().is_none());
        assert_eq!(conv.convert(&key).unwrap(), [0, 0, 0, 4, 0x26, 1, 0xAF, 0x11]);
        let Some(CodecConfig::Hevc(ps)) = conv.new_config() else { panic!("no config") };
        assert_eq!((ps.vps.len(), ps.sps.len(), ps.pps.len()), (1, 1, 1));
        // The same parameter sets again change nothing.
        conv.convert(&key).unwrap();
        assert!(conv.new_config().is_none());
        assert_eq!(conv.config().unwrap().codec(), VideoCodec::Hevc);
    }

    #[test]
    fn h264_config_arrives_with_the_first_keyframe_and_only_changes_once() {
        let key = [
            0, 0, 0, 1, 0x09, 0x10, // AUD
            0, 0, 0, 1, 0x67, 0x64, 0, 0x34, // SPS
            0, 0, 0, 1, 0x68, 0xeb, // PPS
            0, 0, 0, 1, 0x65, 0x88, 0x84, // IDR slice
        ];
        let inter = [0, 0, 0, 1, 0x41, 0x9a, 0x22];
        let mut conv = SampleConverter::new(VideoCodec::H264).unwrap();
        assert_eq!(conv.convert(&inter).unwrap(), [0, 0, 0, 3, 0x41, 0x9a, 0x22]);
        assert!(conv.new_config().is_none());
        assert_eq!(conv.convert(&key).unwrap(), [0, 0, 0, 3, 0x65, 0x88, 0x84]);
        let Some(CodecConfig::H264(ps)) = conv.new_config() else { panic!("no config") };
        assert_eq!((ps.sps.len(), ps.pps.len()), (1, 1));
        conv.convert(&key).unwrap();
        assert!(conv.new_config().is_none());
        assert_eq!(conv.config().unwrap().codec(), VideoCodec::H264);
    }

    #[test]
    fn av1_conversion_is_idempotent() {
        // TD, sequence header (SVT-AV1 320x180), a key frame, padding.
        let seq: &[u8] = &[0x0a, 0x0e, 0x02, 0x00, 0x00, 0x0d, 0x21, 0xe7, 0xf6, 0x62, 0x57, 0xc8, 0x80, 0x80, 0x80, 0x82];
        let mut tu = vec![0x12, 0x00];
        tu.extend_from_slice(seq);
        tu.extend_from_slice(&[0x32, 0x03, 0x10, 7, 7]);
        tu.extend_from_slice(&[0x7a, 0x02, 0, 0]);
        let mut conv = SampleConverter::new(VideoCodec::Av1).unwrap();
        let sample = conv.convert(&tu).unwrap();
        assert_eq!(conv.new_config(), Some(CodecConfig::Av1 { seq_obu: seq.to_vec() }));
        assert_eq!(conv.convert(&sample).unwrap(), sample);
        assert!(conv.new_config().is_none());
        assert!(crate::mux::av1::is_sync_sample(&sample));

        let mut streamed = SampleConverter::new(VideoCodec::Av1).unwrap();
        let mut units = TemporalUnits::default();
        let (header, frame) = tu.split_at(2 + seq.len());
        assert!(streamed.convert_av1_buffer(&mut units, header).unwrap().is_empty());
        assert!(streamed.new_config().is_none());
        assert_eq!(streamed.convert_av1_buffer(&mut units, frame).unwrap(), [sample]);
        assert_eq!(streamed.new_config(), conv.config());
        assert!(streamed.new_config().is_none());
    }
}
