//! H.264 (AVC) Annex B handling: pull out parameter sets, build the `avcC`
//! configuration record, and convert access units to the length-prefixed
//! form MP4 samples use. NAL units are split as for HEVC
//! (`hevc::split_annexb`); only the one-byte NAL header differs.

use anyhow::{Context, Result, bail, ensure};

use super::bits::{BitReader, nal_to_rbsp};
use super::hevc::split_annexb;

pub const NAL_SLICE: u8 = 1;
pub const NAL_IDR: u8 = 5;
pub const NAL_SEI: u8 = 6;
pub const NAL_SPS: u8 = 7;
pub const NAL_PPS: u8 = 8;
pub const NAL_AUD: u8 = 9;

pub fn nal_type(nal: &[u8]) -> u8 {
    nal[0] & 0x1f
}

/// Sequence and picture parameter sets seen in the stream, raw NAL bytes
/// (header included).
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct AvcParamSets {
    pub sps: Vec<Vec<u8>>,
    pub pps: Vec<Vec<u8>>,
}

impl AvcParamSets {
    pub fn is_complete(&self) -> bool {
        !self.sps.is_empty() && !self.pps.is_empty()
    }

    fn add(list: &mut Vec<Vec<u8>>, nal: &[u8]) {
        if !list.iter().any(|n| n == nal) {
            list.push(nal.to_vec());
        }
    }
}

/// Convert one Annex B access unit to an MP4 sample (4-byte big-endian NAL
/// lengths). Parameter sets go to `params` (they live in `avcC`, as the
/// `avc1` sample entry has them), and access unit delimiters are dropped.
pub fn annexb_to_sample(au: &[u8], params: &mut AvcParamSets) -> Vec<u8> {
    let mut out = Vec::with_capacity(au.len() + 16);
    for nal in split_annexb(au) {
        match nal_type(nal) {
            NAL_SPS => AvcParamSets::add(&mut params.sps, nal),
            NAL_PPS => AvcParamSets::add(&mut params.pps, nal),
            NAL_AUD => {}
            _ => {
                out.extend_from_slice(&(nal.len() as u32).to_be_bytes());
                out.extend_from_slice(nal);
            }
        }
    }
    out
}

/// The fields of an SPS that `avcC` and the sample entry need.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SpsInfo {
    pub profile_idc: u8,
    /// The constraint_set flags byte (`profile_compatibility` in `avcC`).
    pub constraint_flags: u8,
    pub level_idc: u8,
    pub chroma_format_idc: u8,
    pub bit_depth_luma: u8,
    pub bit_depth_chroma: u8,
    /// The picture size after the SPS's cropping (1080p is coded as 1088
    /// rows and cropped to 1080).
    pub width: u32,
    pub height: u32,
}

/// Profiles whose SPS carries chroma format, bit depths and scaling lists.
fn has_chroma_info(profile_idc: u8) -> bool {
    matches!(profile_idc, 100 | 110 | 122 | 244 | 44 | 83 | 86 | 118 | 128 | 138 | 139 | 134 | 135)
}

fn skip_scaling_list(r: &mut BitReader, size: usize) -> Result<()> {
    let (mut last, mut next) = (8i32, 8i32);
    for _ in 0..size {
        if next != 0 {
            let delta = r.se()?;
            ensure!((-128..=127).contains(&delta), "H.264 SPS: scaling list delta {delta}");
            next = (last + delta + 256).rem_euclid(256);
        }
        if next != 0 {
            last = next;
        }
    }
    Ok(())
}

pub fn parse_sps(nal: &[u8]) -> Result<SpsInfo> {
    if nal.len() < 4 || nal_type(nal) != NAL_SPS {
        bail!("not an H.264 SPS NAL");
    }
    let rbsp = nal_to_rbsp(&nal[1..]);
    let mut r = BitReader::new(&rbsp);
    let profile_idc = r.bits(8)? as u8;
    let constraint_flags = r.bits(8)? as u8;
    let level_idc = r.bits(8)? as u8;
    r.ue()?; // seq_parameter_set_id

    let (mut chroma_format_idc, mut separate_planes, mut bit_depth_luma, mut bit_depth_chroma) = (1u32, false, 8, 8);
    if has_chroma_info(profile_idc) {
        chroma_format_idc = r.ue()?;
        ensure!(chroma_format_idc <= 3, "H.264 SPS: chroma_format_idc {chroma_format_idc}");
        if chroma_format_idc == 3 {
            separate_planes = r.bit()? == 1;
        }
        let (luma_minus8, chroma_minus8) = (r.ue()?, r.ue()?);
        ensure!(luma_minus8 <= 6 && chroma_minus8 <= 6, "H.264 SPS: bit depth");
        (bit_depth_luma, bit_depth_chroma) = (luma_minus8 + 8, chroma_minus8 + 8);
        r.skip(1)?; // qpprime_y_zero_transform_bypass_flag
        if r.bit()? == 1 {
            // seq_scaling_matrix_present_flag: lists 0-5 are 4x4, the rest 8x8.
            for i in 0..if chroma_format_idc == 3 { 12 } else { 8 } {
                if r.bit()? == 1 {
                    skip_scaling_list(&mut r, if i < 6 { 16 } else { 64 })?;
                }
            }
        }
    }
    r.ue()?; // log2_max_frame_num_minus4
    match r.ue()? {
        0 => {
            r.ue()?; // log2_max_pic_order_cnt_lsb_minus4
        }
        1 => {
            r.skip(1)?; // delta_pic_order_always_zero_flag
            r.se()?; // offset_for_non_ref_pic
            r.se()?; // offset_for_top_to_bottom_field
            for _ in 0..r.ue()? {
                r.se()?; // offset_for_ref_frame
            }
        }
        _ => {}
    }
    r.ue()?; // max_num_ref_frames
    r.skip(1)?; // gaps_in_frame_num_value_allowed_flag
    let width_mbs = r.ue()? + 1;
    let height_map_units = r.ue()? + 1;
    // Level 6.2's largest frame is 139,264 macroblocks; far past any width
    // or height, so a damaged SPS can't overflow the sums below.
    ensure!(width_mbs <= 8192 && height_map_units <= 8192, "H.264 SPS: {width_mbs}x{height_map_units} macroblocks");
    let frame_mbs_only = r.bit()? == 1;
    if !frame_mbs_only {
        r.skip(1)?; // mb_adaptive_frame_field_flag
    }
    r.skip(1)?; // direct_8x8_inference_flag
    let field_factor = if frame_mbs_only { 1 } else { 2 };
    let mut width = width_mbs * 16;
    let mut height = height_map_units * 16 * field_factor;
    if r.bit()? == 1 {
        // Cropping, in chroma sample units (luma samples without chroma).
        let (unit_x, unit_y) = match (chroma_format_idc, separate_planes) {
            (0, _) | (3, true) => (1, field_factor),
            (1, _) => (2, 2 * field_factor),
            (2, _) => (2, field_factor),
            _ => (1, field_factor),
        };
        let (left, right, top, bottom) = (r.ue()?, r.ue()?, r.ue()?, r.ue()?);
        let crop = |unit: u32, a: u32, b: u32| a.checked_add(b).and_then(|sum| sum.checked_mul(unit));
        let (crop_x, crop_y) = (crop(unit_x, left, right), crop(unit_y, top, bottom));
        match (crop_x, crop_y) {
            (Some(x), Some(y)) if x < width && y < height => (width, height) = (width - x, height - y),
            _ => bail!("H.264 SPS: cropping {left}+{right}, {top}+{bottom} from {width}x{height}"),
        }
    }

    // An MP4 sample entry holds 16-bit sizes.
    ensure!(width <= 0xffff && height <= 0xffff, "H.264 SPS: {width}x{height} pictures");

    Ok(SpsInfo {
        profile_idc,
        constraint_flags,
        level_idc,
        chroma_format_idc: chroma_format_idc as u8,
        bit_depth_luma: bit_depth_luma as u8,
        bit_depth_chroma: bit_depth_chroma as u8,
        width,
        height,
    })
}

/// Build the body of an `avcC` box (AVCDecoderConfigurationRecord, ISO/IEC
/// 14496-15), with 4-byte NAL lengths.
pub fn avcc_record(params: &AvcParamSets) -> Result<(Vec<u8>, SpsInfo)> {
    if !params.is_complete() {
        bail!("missing SPS/PPS; the first video packet must be a keyframe with parameter sets");
    }
    ensure!(params.sps.len() <= 31 && params.pps.len() <= 255, "too many H.264 parameter sets");
    let all = params.sps.iter().chain(&params.pps);
    ensure!(all.into_iter().all(|nal| nal.len() <= usize::from(u16::MAX)), "an H.264 parameter set is too long for avcC");
    let sps = parse_sps(&params.sps[0]).context("parsing SPS")?;
    let mut b = vec![1, sps.profile_idc, sps.constraint_flags, sps.level_idc];
    b.push(0xFC | 3); // lengthSizeMinusOne = 3
    b.push(0xE0 | params.sps.len() as u8);
    for nal in &params.sps {
        b.extend_from_slice(&(nal.len() as u16).to_be_bytes());
        b.extend_from_slice(nal);
    }
    b.push(params.pps.len() as u8);
    for nal in &params.pps {
        b.extend_from_slice(&(nal.len() as u16).to_be_bytes());
        b.extend_from_slice(nal);
    }
    if matches!(sps.profile_idc, 100 | 110 | 122 | 144) {
        b.push(0xFC | (sps.chroma_format_idc & 3));
        b.push(0xF8 | ((sps.bit_depth_luma - 8) & 7));
        b.push(0xF8 | ((sps.bit_depth_chroma - 8) & 7));
        b.push(0); // numOfSequenceParameterSetExt
    }
    Ok((b, sps))
}

/// True if this NAL is a slice that starts a new picture
/// (first_mb_in_slice is 0, a lone 1 bit).
fn is_first_slice(nal: &[u8]) -> bool {
    matches!(nal_type(nal), NAL_SLICE | NAL_IDR) && nal.len() > 1 && (nal[1] & 0x80) != 0
}

/// Split a raw Annex B elementary stream into access units. Used by tests
/// and tooling; the live encoder already delivers one access unit per packet.
pub fn split_access_units(stream: &[u8]) -> Vec<Vec<u8>> {
    let mut aus: Vec<Vec<u8>> = Vec::new();
    let mut cur: Vec<u8> = Vec::new();
    let mut cur_has_vcl = false;
    for nal in split_annexb(stream) {
        let ty = nal_type(nal);
        // A new access unit starts at the first slice of the next picture,
        // or at whatever may only come before it (H.264 7.4.1.2.3).
        let starts_new =
            cur_has_vcl && (is_first_slice(nal) || matches!(ty, NAL_SEI | NAL_SPS | NAL_PPS | NAL_AUD | 14..=18));
        if starts_new {
            aus.push(std::mem::take(&mut cur));
            cur_has_vcl = false;
        }
        cur.extend_from_slice(&[0, 0, 0, 1]);
        cur.extend_from_slice(nal);
        if matches!(ty, NAL_SLICE | NAL_IDR) {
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

    /// An SPS and PPS from libx264 (High, level 5.2, 1920x1080 coded as
    /// 1088 rows and cropped).
    const SPS_1080: &[u8] = &[
        0x67, 0x64, 0x00, 0x34, 0xac, 0xd9, 0x40, 0x78, 0x02, 0x27, 0xe5, 0xc0, 0x44, 0x00, 0x00, 0x03, 0x00, 0x04,
        0x00, 0x00, 0x03, 0x01, 0xe0, 0x3c, 0x60, 0xc6, 0x58,
    ];
    const PPS: &[u8] = &[0x68, 0xeb, 0xe3, 0xcb, 0x22, 0xc0];

    #[test]
    fn sps_gives_profile_level_and_cropped_size() {
        let sps = parse_sps(SPS_1080).unwrap();
        assert_eq!((sps.profile_idc, sps.level_idc, sps.chroma_format_idc), (100, 52, 1));
        assert_eq!((sps.bit_depth_luma, sps.bit_depth_chroma), (8, 8));
        assert_eq!((sps.width, sps.height), (1920, 1080));
        assert!(parse_sps(PPS).is_err(), "a PPS is not an SPS");
    }

    /// A Baseline SPS for `width_mbs` x 1 macroblocks with `crop` (left,
    /// right) in chroma units, written bit by bit.
    fn baseline_sps(width_mbs: u32, crop: Option<(u32, u32)>) -> Vec<u8> {
        let mut bits = Vec::new();
        let mut put = |value: u64, n: u32| bits.extend((0..n).rev().map(|i| (value >> i) & 1 == 1));
        let ue = |put: &mut dyn FnMut(u64, u32), v: u32| {
            let n = 64 - u64::from(v + 1).leading_zeros();
            put(0, n - 1);
            put(u64::from(v + 1), n);
        };
        put(0x67, 8);
        put(66, 8); // profile_idc
        put(0, 8); // constraint flags
        put(30, 8); // level_idc
        for v in [0, 0, 0, 0, 0] {
            ue(&mut put, v); // sps id, log2_max_frame_num, poc type 0, its lsb, max refs
        }
        put(0, 1); // gaps_in_frame_num
        ue(&mut put, width_mbs - 1);
        ue(&mut put, 0); // one macroblock tall
        put(0b11, 2); // frame_mbs_only, direct_8x8_inference
        put(u64::from(crop.is_some()), 1);
        if let Some((left, right)) = crop {
            for v in [left, right, 0, 0] {
                ue(&mut put, v);
            }
        }
        put(0b01, 2); // no VUI, then the stop bit
        bits.resize(bits.len().div_ceil(8) * 8, false);
        bits.chunks(8).map(|byte| byte.iter().fold(0u8, |acc, &bit| acc << 1 | u8::from(bit))).collect()
    }

    #[test]
    fn a_damaged_sps_is_refused_not_overflowed() {
        let sps = parse_sps(&baseline_sps(120, Some((4, 4)))).unwrap();
        assert_eq!((sps.profile_idc, sps.width, sps.height), (66, 1904, 16));
        assert!(parse_sps(&baseline_sps(1 << 28, None)).is_err(), "too wide");
        assert!(parse_sps(&baseline_sps(4096, None)).is_err(), "too wide for an MP4 sample entry");
        assert_eq!(parse_sps(&baseline_sps(4095, None)).unwrap().width, 65520);
        assert!(parse_sps(&baseline_sps(120, Some((u32::MAX - 1, 4)))).is_err(), "crop overflows");
        assert!(parse_sps(&baseline_sps(120, Some((480, 480)))).is_err(), "crops everything");
    }

    #[test]
    fn avcc_record_has_both_parameter_sets_and_the_high_profile_fields() {
        let params = AvcParamSets { sps: vec![SPS_1080.to_vec()], pps: vec![PPS.to_vec()] };
        let (avcc, _) = avcc_record(&params).unwrap();
        let mut want = vec![1, 0x64, 0x00, 0x34, 0xFF, 0xE1, 0, SPS_1080.len() as u8];
        want.extend_from_slice(SPS_1080);
        want.extend_from_slice(&[1, 0, PPS.len() as u8]);
        want.extend_from_slice(PPS);
        want.extend_from_slice(&[0xFD, 0xF8, 0xF8, 0]);
        assert_eq!(avcc, want);
        assert!(avcc_record(&AvcParamSets { pps: vec![vec![0x68; 70_000]], ..params.clone() }).is_err(), "too long");
        assert!(avcc_record(&AvcParamSets { pps: vec![], ..params }).is_err());
    }

    #[test]
    fn sample_conversion_moves_parameter_sets_out() {
        let au = [
            0, 0, 0, 1, 0x09, 0x10, // AUD
            0, 0, 0, 1, 0x67, 0x64, 0x00, 0x34, // SPS
            0, 0, 1, 0x68, 0xee, 0x3c, 0x80, // PPS
            0, 0, 0, 1, 0x06, 0x05, 0x01, // SEI
            0, 0, 0, 1, 0x65, 0x88, 0x84, // IDR slice
        ];
        let mut ps = AvcParamSets::default();
        let sample = annexb_to_sample(&au, &mut ps);
        assert_eq!((ps.sps.len(), ps.pps.len()), (1, 1));
        assert_eq!(sample, [0, 0, 0, 3, 0x06, 0x05, 0x01, 0, 0, 0, 3, 0x65, 0x88, 0x84]);
        // The same parameter sets again add nothing.
        annexb_to_sample(&au, &mut ps);
        assert_eq!((ps.sps.len(), ps.pps.len()), (1, 1));
    }

    #[test]
    fn access_units_split_at_each_new_picture() {
        let stream = [
            0, 0, 0, 1, 0x67, 0x64, 0, 0x34, 0, 0, 0, 1, 0x68, 0xee, // SPS, PPS
            0, 0, 0, 1, 0x65, 0x88, 0x84, // IDR, first slice
            0, 0, 0, 1, 0x65, 0x40, 0x84, // IDR, a second slice of the same picture
            0, 0, 0, 1, 0x41, 0x9a, 0x01, // P
            0, 0, 0, 1, 0x06, 0x01, 0x01, 0, 0, 0, 1, 0x01, 0x9e, 0x02, // SEI, then a B
        ];
        let aus = split_access_units(&stream);
        assert_eq!(aus.len(), 3);
        assert_eq!(split_annexb(&aus[0]).len(), 4);
        assert_eq!(split_annexb(&aus[1]), [&[0x41, 0x9a, 0x01][..]]);
        assert_eq!(split_annexb(&aus[2]).len(), 2);
    }
}
