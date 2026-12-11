//! HEVC Annex B handling: split NAL units, pull out parameter sets, build
//! the `hvcC` configuration record, and convert access units to the
//! length-prefixed form MP4 samples use.

use anyhow::{Context, Result, bail};

use super::bits::{BitReader, nal_to_rbsp};

pub const NAL_VPS: u8 = 32;
pub const NAL_SPS: u8 = 33;
pub const NAL_PPS: u8 = 34;
pub const NAL_AUD: u8 = 35;

pub fn nal_type(nal: &[u8]) -> u8 {
    (nal[0] >> 1) & 0x3f
}

/// Split an Annex B byte stream into NAL units (without start codes).
pub fn split_annexb(data: &[u8]) -> Vec<&[u8]> {
    let mut starts = Vec::new();
    let mut i = 0;
    while i + 3 <= data.len() {
        if data[i] == 0 && data[i + 1] == 0 && data[i + 2] == 1 {
            starts.push(i + 3);
            i += 3;
        } else {
            i += 1;
        }
    }
    let mut nals = Vec::with_capacity(starts.len());
    for (k, &s) in starts.iter().enumerate() {
        let mut end = if k + 1 < starts.len() { starts[k + 1] - 3 } else { data.len() };
        // Trailing zero bytes belong to the next start code (4-byte form)
        // or are trailing_zero_8bits; neither is part of this NAL.
        while end > s && data[end - 1] == 0 {
            end -= 1;
        }
        if end > s {
            nals.push(&data[s..end]);
        }
    }
    nals
}

/// Parameter sets seen in the stream, raw NAL bytes (header included).
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ParamSets {
    pub vps: Vec<Vec<u8>>,
    pub sps: Vec<Vec<u8>>,
    pub pps: Vec<Vec<u8>>,
}

impl ParamSets {
    pub fn is_complete(&self) -> bool {
        !self.vps.is_empty() && !self.sps.is_empty() && !self.pps.is_empty()
    }

    fn add(list: &mut Vec<Vec<u8>>, nal: &[u8]) {
        if !list.iter().any(|n| n == nal) {
            list.push(nal.to_vec());
        }
    }
}

/// Convert one Annex B access unit to an MP4 sample (4-byte big-endian NAL
/// lengths). Parameter sets go to `params` (they live in `hvcC`), and access
/// unit delimiters are dropped.
pub fn annexb_to_sample(au: &[u8], params: &mut ParamSets) -> Vec<u8> {
    let mut out = Vec::with_capacity(au.len() + 16);
    for nal in split_annexb(au) {
        match nal_type(nal) {
            NAL_VPS => ParamSets::add(&mut params.vps, nal),
            NAL_SPS => ParamSets::add(&mut params.sps, nal),
            NAL_PPS => ParamSets::add(&mut params.pps, nal),
            NAL_AUD => {}
            _ => {
                out.extend_from_slice(&(nal.len() as u32).to_be_bytes());
                out.extend_from_slice(nal);
            }
        }
    }
    out
}

/// The fields of an SPS the `hvcC` record needs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SpsInfo {
    pub max_sub_layers_minus1: u8,
    pub temporal_id_nesting: bool,
    pub profile_space: u8,
    pub tier: u8,
    pub profile_idc: u8,
    pub compat_flags: u32,
    pub constraint_flags: u64, // 48 bits
    pub level_idc: u8,
    pub chroma_format_idc: u8,
    pub width: u32,
    pub height: u32,
    pub bit_depth_luma: u8,
    pub bit_depth_chroma: u8,
}

pub fn parse_sps(nal: &[u8]) -> Result<SpsInfo> {
    if nal.len() < 3 || nal_type(nal) != NAL_SPS {
        bail!("not an SPS NAL");
    }
    let rbsp = nal_to_rbsp(&nal[2..]);
    let mut r = BitReader::new(&rbsp);
    r.skip(4)?; // sps_video_parameter_set_id
    let max_sub_layers_minus1 = r.bits(3)? as u8;
    let temporal_id_nesting = r.bit()? == 1;

    // profile_tier_level(1, max_sub_layers_minus1)
    let profile_space = r.bits(2)? as u8;
    let tier = r.bits(1)? as u8;
    let profile_idc = r.bits(5)? as u8;
    let compat_flags = r.bits(32)? as u32;
    let constraint_flags = r.bits(48)?;
    let level_idc = r.bits(8)? as u8;
    let mut profile_present = [false; 8];
    let mut level_present = [false; 8];
    for i in 0..max_sub_layers_minus1 as usize {
        profile_present[i] = r.bit()? == 1;
        level_present[i] = r.bit()? == 1;
    }
    if max_sub_layers_minus1 > 0 {
        for _ in max_sub_layers_minus1..8 {
            r.skip(2)?;
        }
    }
    for i in 0..max_sub_layers_minus1 as usize {
        if profile_present[i] {
            r.skip(88)?;
        }
        if level_present[i] {
            r.skip(8)?;
        }
    }

    r.ue()?; // sps_seq_parameter_set_id
    let chroma_format_idc = r.ue()? as u8;
    if chroma_format_idc == 3 {
        r.skip(1)?; // separate_colour_plane_flag
    }
    let mut width = r.ue()?;
    let mut height = r.ue()?;
    if r.bit()? == 1 {
        // Conformance window, in chroma sample units.
        let (sub_w, sub_h) = match chroma_format_idc {
            1 => (2, 2),
            2 => (2, 1),
            _ => (1, 1),
        };
        let left = r.ue()?;
        let right = r.ue()?;
        let top = r.ue()?;
        let bottom = r.ue()?;
        width = width.saturating_sub(sub_w * (left + right));
        height = height.saturating_sub(sub_h * (top + bottom));
    }
    let bit_depth_luma = r.ue()? as u8 + 8;
    let bit_depth_chroma = r.ue()? as u8 + 8;

    Ok(SpsInfo {
        max_sub_layers_minus1,
        temporal_id_nesting,
        profile_space,
        tier,
        profile_idc,
        compat_flags,
        constraint_flags,
        level_idc,
        chroma_format_idc,
        width,
        height,
        bit_depth_luma,
        bit_depth_chroma,
    })
}

/// Build the body of an `hvcC` box (HEVCDecoderConfigurationRecord).
pub fn hvcc_record(params: &ParamSets) -> Result<(Vec<u8>, SpsInfo)> {
    if !params.is_complete() {
        bail!("missing VPS/SPS/PPS; the first video packet must be a keyframe with parameter sets");
    }
    let sps = parse_sps(&params.sps[0]).context("parsing SPS")?;
    let mut b = Vec::new();
    b.push(1); // configurationVersion
    b.push((sps.profile_space << 6) | (sps.tier << 5) | sps.profile_idc);
    b.extend_from_slice(&sps.compat_flags.to_be_bytes());
    b.extend_from_slice(&sps.constraint_flags.to_be_bytes()[2..8]);
    b.push(sps.level_idc);
    b.extend_from_slice(&0xF000u16.to_be_bytes()); // min_spatial_segmentation_idc = 0
    b.push(0xFC); // parallelismType = 0 (unknown)
    b.push(0xFC | (sps.chroma_format_idc & 3));
    b.push(0xF8 | ((sps.bit_depth_luma - 8) & 7));
    b.push(0xF8 | ((sps.bit_depth_chroma - 8) & 7));
    b.extend_from_slice(&0u16.to_be_bytes()); // avgFrameRate unspecified
    let temporal_layers = (sps.max_sub_layers_minus1 + 1) & 7;
    b.push((temporal_layers << 3) | ((sps.temporal_id_nesting as u8) << 2) | 3); // lengthSizeMinusOne = 3
    b.push(3); // numOfArrays
    for (ty, list) in [(NAL_VPS, &params.vps), (NAL_SPS, &params.sps), (NAL_PPS, &params.pps)] {
        b.push(0x80 | ty); // array_completeness = 1
        b.extend_from_slice(&(list.len() as u16).to_be_bytes());
        for nal in list {
            b.extend_from_slice(&(nal.len() as u16).to_be_bytes());
            b.extend_from_slice(nal);
        }
    }
    Ok((b, sps))
}

/// True if this NAL starts a new picture (first slice segment of a VCL NAL).
pub fn is_first_slice(nal: &[u8]) -> bool {
    nal_type(nal) < 32 && nal.len() > 2 && (nal[2] & 0x80) != 0
}

/// Split a raw Annex B elementary stream into access units. Used by tests
/// and tooling; the live encoder already delivers one access unit per packet.
pub fn split_access_units(stream: &[u8]) -> Vec<Vec<u8>> {
    let mut aus: Vec<Vec<u8>> = Vec::new();
    let mut cur: Vec<u8> = Vec::new();
    let mut cur_has_vcl = false;
    for nal in split_annexb(stream) {
        let ty = nal_type(nal);
        let starts_new = cur_has_vcl
            && (is_first_slice(nal) || matches!(ty, NAL_VPS | NAL_SPS | NAL_PPS | NAL_AUD | 39));
        if starts_new {
            aus.push(std::mem::take(&mut cur));
            cur_has_vcl = false;
        }
        cur.extend_from_slice(&[0, 0, 0, 1]);
        cur.extend_from_slice(nal);
        if ty < 32 {
            cur_has_vcl = true;
        }
    }
    if !cur.is_empty() {
        aus.push(cur);
    }
    aus
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_three_and_four_byte_start_codes() {
        let data = [0, 0, 0, 1, 0x40, 1, 0xAA, 0, 0, 1, 0x42, 1, 0xBB, 0, 0, 0, 1, 0x44, 1];
        let nals = split_annexb(&data);
        assert_eq!(nals.len(), 3);
        assert_eq!(nals[0], &[0x40, 1, 0xAA]);
        assert_eq!(nals[1], &[0x42, 1, 0xBB]);
        assert_eq!(nals[2], &[0x44, 1]);
        assert_eq!(nal_type(nals[0]), NAL_VPS);
        assert_eq!(nal_type(nals[1]), NAL_SPS);
        assert_eq!(nal_type(nals[2]), NAL_PPS);
    }

    #[test]
    fn sample_conversion_moves_parameter_sets_out() {
        let au = [
            0, 0, 0, 1, 0x46, 1, 0x50, // AUD
            0, 0, 0, 1, 0x40, 1, 0xAA, // VPS
            0, 0, 0, 1, 0x26, 1, 0xAF, 0x11, // IDR slice
        ];
        let mut ps = ParamSets::default();
        let sample = annexb_to_sample(&au, &mut ps);
        assert_eq!(ps.vps.len(), 1);
        assert_eq!(sample, vec![0, 0, 0, 4, 0x26, 1, 0xAF, 0x11]);
    }
}
