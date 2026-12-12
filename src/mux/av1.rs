//! AV1 in the low-overhead OBU format (what NVENC emits with
//! `outputAnnexBFormat = 0`): split OBUs, parse the sequence header for the
//! `av1C` record, find key frames, and turn temporal units into MP4 samples
//! as the AV1 ISOBMFF binding requires.
//!
//! It also regroups encoder output into temporal units (`TemporalUnits`):
//! with B-frames NVENC codes future frames as hidden ALTREFs and shows them
//! later with `show_existing_frame`, and each output buffer is not
//! guaranteed to be exactly one temporal unit. A temporal unit always holds
//! exactly one shown frame, and temporal units are in presentation order,
//! so after regrouping every packet is one shown frame, in order.

use anyhow::{Context, Result, bail, ensure};

use super::bits::BitReader;

pub const OBU_SEQUENCE_HEADER: u8 = 1;
pub const OBU_TEMPORAL_DELIMITER: u8 = 2;
pub const OBU_FRAME_HEADER: u8 = 3;
pub const OBU_TILE_GROUP: u8 = 4;
pub const OBU_METADATA: u8 = 5;
pub const OBU_FRAME: u8 = 6;
pub const OBU_REDUNDANT_FRAME_HEADER: u8 = 7;
pub const OBU_TILE_LIST: u8 = 8;
pub const OBU_PADDING: u8 = 15;

const KEY_FRAME: u8 = 0;

/// One OBU, borrowed from the buffer it was parsed from.
#[derive(Clone, Copy, Debug)]
pub struct Obu<'a> {
    pub obu_type: u8,
    /// `obu_header()` (1 byte, or 2 with the extension), as in the stream.
    pub header: &'a [u8],
    pub payload: &'a [u8],
    /// Where the OBU starts in the parsed buffer, and its whole length.
    pub offset: usize,
    pub len: usize,
}

impl Obu<'_> {
    /// The OBU with `obu_has_size_field = 1`, which MP4 samples and `av1C`
    /// want (and which lets OBUs from separate buffers be concatenated).
    pub fn write_sized(&self, out: &mut Vec<u8>) {
        out.push(self.header[0] | 0x02);
        out.extend_from_slice(&self.header[1..]);
        write_leb128(self.payload.len() as u64, out);
        out.extend_from_slice(self.payload);
    }
}

/// Reads a `leb128()` value: (value, bytes used).
pub fn read_leb128(data: &[u8]) -> Result<(u64, usize)> {
    let mut value = 0u64;
    for i in 0..8 {
        let Some(&byte) = data.get(i) else { bail!("leb128 truncated") };
        value |= ((byte & 0x7f) as u64) << (i * 7);
        if byte & 0x80 == 0 {
            ensure!(value <= u32::MAX as u64, "leb128 value too large");
            return Ok((value, i + 1));
        }
    }
    bail!("leb128 longer than 8 bytes")
}

/// Writes `v` as `leb128()` in the fewest bytes.
pub fn write_leb128(mut v: u64, out: &mut Vec<u8>) {
    loop {
        let byte = (v & 0x7f) as u8;
        v >>= 7;
        if v == 0 {
            out.push(byte);
            return;
        }
        out.push(byte | 0x80);
    }
}

/// Splits a buffer of OBUs. An OBU without a size field runs to the end of
/// the buffer, as the low-overhead format allows for the last OBU.
pub fn parse_obus(data: &[u8]) -> Result<Vec<Obu<'_>>> {
    let mut obus = Vec::new();
    let mut pos = 0;
    while pos < data.len() {
        let first = data[pos];
        ensure!(first & 0x80 == 0, "OBU forbidden bit set at byte {pos}");
        let obu_type = (first >> 3) & 0x0f;
        let has_extension = first & 0x04 != 0;
        let has_size = first & 0x02 != 0;
        let header_len = 1 + has_extension as usize;
        ensure!(pos + header_len <= data.len(), "OBU header truncated");
        let header = &data[pos..pos + header_len];
        let mut cursor = pos + header_len;
        let size = if has_size {
            let (size, used) = read_leb128(&data[cursor..]).context("OBU size")?;
            cursor += used;
            size as usize
        } else {
            data.len() - cursor
        };
        ensure!(cursor + size <= data.len(), "OBU of type {obu_type} runs past the end of its buffer");
        obus.push(Obu { obu_type, header, payload: &data[cursor..cursor + size], offset: pos, len: cursor + size - pos });
        pos = cursor + size;
    }
    Ok(obus)
}

/// The fields of a sequence header that `av1C` and the sample entry need.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SequenceHeader {
    pub seq_profile: u8,
    pub still_picture: bool,
    pub reduced_still_picture_header: bool,
    pub seq_level_idx_0: u8,
    pub seq_tier_0: u8,
    pub max_frame_width: u32,
    pub max_frame_height: u32,
    pub high_bitdepth: bool,
    pub twelve_bit: bool,
    pub monochrome: bool,
    pub chroma_subsampling_x: bool,
    pub chroma_subsampling_y: bool,
    pub chroma_sample_position: u8,
    /// (colour_primaries, transfer_characteristics, matrix_coefficients) when
    /// `color_description_present_flag` is set.
    pub color_description: Option<(u8, u8, u8)>,
    pub full_range: bool,
}

impl SequenceHeader {
    pub fn bit_depth(&self) -> u8 {
        match (self.high_bitdepth, self.twelve_bit) {
            (false, _) => 8,
            (true, false) => 10,
            (true, true) => 12,
        }
    }
}

/// `uvlc()` from the AV1 spec.
fn uvlc(r: &mut BitReader) -> Result<u32> {
    let mut zeros = 0;
    while r.bit()? == 0 {
        zeros += 1;
        if zeros >= 32 {
            return Ok(u32::MAX);
        }
    }
    Ok(((1u64 << zeros) - 1 + r.bits(zeros)?) as u32)
}

/// Parses `sequence_header_obu()` (the OBU payload, without its header).
pub fn parse_sequence_header(payload: &[u8]) -> Result<SequenceHeader> {
    let mut r = BitReader::new(payload);
    let seq_profile = r.bits(3)? as u8;
    ensure!(seq_profile <= 2, "unknown AV1 seq_profile {seq_profile}");
    let still_picture = r.bit()? == 1;
    let reduced_still_picture_header = r.bit()? == 1;
    let (seq_level_idx_0, seq_tier_0);
    if reduced_still_picture_header {
        seq_level_idx_0 = r.bits(5)? as u8;
        seq_tier_0 = 0;
    } else {
        let mut decoder_model_info_present = false;
        let mut buffer_delay_length = 0;
        if r.bit()? == 1 {
            // timing_info()
            r.skip(64)?; // num_units_in_display_tick, time_scale
            if r.bit()? == 1 {
                uvlc(&mut r)?; // num_ticks_per_picture_minus_1
            }
            decoder_model_info_present = r.bit()? == 1;
            if decoder_model_info_present {
                buffer_delay_length = r.bits(5)? as usize + 1;
                r.skip(32 + 5 + 5)?; // num_units_in_decoding_tick, two lengths
            }
        }
        let initial_display_delay_present = r.bit()? == 1;
        let operating_points = r.bits(5)? as usize + 1;
        let mut first = None;
        for _ in 0..operating_points {
            r.skip(12)?; // operating_point_idc
            let level = r.bits(5)? as u8;
            let tier = if level > 7 { r.bit()? as u8 } else { 0 };
            if decoder_model_info_present && r.bit()? == 1 {
                // operating_parameters_info(): two delays and low_delay_mode_flag.
                r.skip(2 * buffer_delay_length + 1)?;
            }
            if initial_display_delay_present && r.bit()? == 1 {
                r.skip(4)?;
            }
            first.get_or_insert((level, tier));
        }
        (seq_level_idx_0, seq_tier_0) = first.expect("at least one operating point");
    }
    let width_bits = r.bits(4)? as u32 + 1;
    let height_bits = r.bits(4)? as u32 + 1;
    let max_frame_width = r.bits(width_bits)? as u32 + 1;
    let max_frame_height = r.bits(height_bits)? as u32 + 1;
    if !reduced_still_picture_header && r.bit()? == 1 {
        r.skip(4 + 3)?; // delta_frame_id_length_minus_2, additional_frame_id_length_minus_1
    }
    r.skip(3)?; // use_128x128_superblock, enable_filter_intra, enable_intra_edge_filter
    if !reduced_still_picture_header {
        r.skip(4)?; // interintra_compound, masked_compound, warped_motion, dual_filter
        let enable_order_hint = r.bit()? == 1;
        if enable_order_hint {
            r.skip(2)?; // enable_jnt_comp, enable_ref_frame_mvs
        }
        let seq_force_screen_content_tools = if r.bit()? == 1 { 2 } else { r.bit()? };
        if seq_force_screen_content_tools > 0 && r.bit()? == 0 {
            r.skip(1)?; // seq_force_integer_mv
        }
        if enable_order_hint {
            r.skip(3)?; // order_hint_bits_minus_1
        }
    }
    r.skip(3)?; // enable_superres, enable_cdef, enable_restoration

    // color_config()
    let high_bitdepth = r.bit()? == 1;
    let twelve_bit = seq_profile == 2 && high_bitdepth && r.bit()? == 1;
    let monochrome = seq_profile != 1 && r.bit()? == 1;
    let color_description = if r.bit()? == 1 {
        Some((r.bits(8)? as u8, r.bits(8)? as u8, r.bits(8)? as u8))
    } else {
        None
    };
    let (full_range, ssx, ssy, csp);
    if monochrome {
        full_range = r.bit()? == 1;
        (ssx, ssy, csp) = (true, true, 0);
    } else if color_description == Some((1, 13, 0)) {
        // sRGB: 4:4:4, full range, nothing more coded.
        (full_range, ssx, ssy, csp) = (true, false, false, 0);
    } else {
        full_range = r.bit()? == 1;
        (ssx, ssy) = match seq_profile {
            0 => (true, true),
            1 => (false, false),
            _ if twelve_bit => {
                let x = r.bit()? == 1;
                (x, x && r.bit()? == 1)
            }
            _ => (true, false),
        };
        csp = if ssx && ssy { r.bits(2)? as u8 } else { 0 };
    }

    Ok(SequenceHeader {
        seq_profile,
        still_picture,
        reduced_still_picture_header,
        seq_level_idx_0,
        seq_tier_0,
        max_frame_width,
        max_frame_height,
        high_bitdepth,
        twelve_bit,
        monochrome,
        chroma_subsampling_x: ssx,
        chroma_subsampling_y: ssy,
        chroma_sample_position: csp,
        color_description,
        full_range,
    })
}

/// The body of an `av1C` box (AV1CodecConfigurationRecord) for `seq_obu`, a
/// complete sequence header OBU with its size field, which becomes the
/// record's `configOBUs`.
pub fn av1c_record(seq_obu: &[u8]) -> Result<(Vec<u8>, SequenceHeader)> {
    let obus = parse_obus(seq_obu)?;
    let [obu] = obus[..] else { bail!("configOBUs must be exactly one sequence header") };
    ensure!(obu.obu_type == OBU_SEQUENCE_HEADER, "not a sequence header OBU");
    let sh = parse_sequence_header(obu.payload).context("parsing the AV1 sequence header")?;
    let mut b = Vec::with_capacity(4 + seq_obu.len());
    b.push(0x81); // marker 1, version 1
    b.push((sh.seq_profile << 5) | (sh.seq_level_idx_0 & 0x1f));
    b.push(
        (sh.seq_tier_0 << 7)
            | ((sh.high_bitdepth as u8) << 6)
            | ((sh.twelve_bit as u8) << 5)
            | ((sh.monochrome as u8) << 4)
            | ((sh.chroma_subsampling_x as u8) << 3)
            | ((sh.chroma_subsampling_y as u8) << 2)
            | (sh.chroma_sample_position & 3),
    );
    b.push(0); // no initial_presentation_delay
    b.extend_from_slice(seq_obu);
    Ok((b, sh))
}

/// The leading fields of a frame header: (show_existing_frame, frame_type,
/// show_frame). `frame_type` and `show_frame` are meaningless when
/// `show_existing_frame` is set (the frame is shown either way).
fn frame_header_flags(payload: &[u8], reduced_still_picture_header: bool) -> Result<(bool, u8, bool)> {
    if reduced_still_picture_header {
        return Ok((false, KEY_FRAME, true));
    }
    let mut r = BitReader::new(payload);
    let show_existing = r.bit()? == 1;
    if show_existing {
        return Ok((true, 0, true));
    }
    let frame_type = r.bits(2)? as u8;
    let show_frame = r.bit()? == 1;
    Ok((false, frame_type, show_frame))
}

fn is_frame_header(obu_type: u8) -> bool {
    matches!(obu_type, OBU_FRAME | OBU_FRAME_HEADER)
}

/// True if a temporal unit is a random access point, an AV1 sync sample:
/// its first frame is a shown key frame and a sequence header comes before
/// it, so a decoder can start here with nothing earlier.
pub fn is_sync_sample(tu: &[u8]) -> bool {
    let Ok(obus) = parse_obus(tu) else { return false };
    let mut reduced = None;
    for obu in &obus {
        match obu.obu_type {
            OBU_SEQUENCE_HEADER => {
                let Ok(sh) = parse_sequence_header(obu.payload) else { return false };
                reduced = Some(sh.reduced_still_picture_header);
            }
            t if is_frame_header(t) => {
                let Some(reduced) = reduced else { return false };
                return matches!(frame_header_flags(obu.payload, reduced), Ok((false, KEY_FRAME, true)));
            }
            _ => {}
        }
    }
    false
}

fn keep_in_sample(obu_type: u8) -> bool {
    !matches!(obu_type, OBU_TEMPORAL_DELIMITER | OBU_PADDING | OBU_REDUNDANT_FRAME_HEADER | OBU_TILE_LIST)
}

/// Converts one temporal unit to an MP4 sample: temporal delimiters,
/// padding, redundant frame headers and tile lists are dropped (the AV1
/// ISOBMFF binding forbids or discourages them in samples), and every OBU
/// gets a size field. The first sequence header seen is kept in `seq_obu`
/// for `av1C`; sequence headers also stay in the sample, which sync
/// samples need.
pub fn tu_to_sample(tu: &[u8], seq_obu: &mut Option<Vec<u8>>) -> Result<Vec<u8>> {
    let mut out = Vec::with_capacity(tu.len());
    for obu in parse_obus(tu)? {
        if !keep_in_sample(obu.obu_type) {
            continue;
        }
        let start = out.len();
        obu.write_sized(&mut out);
        if obu.obu_type == OBU_SEQUENCE_HEADER && seq_obu.is_none() {
            *seq_obu = Some(out[start..].to_vec());
        }
    }
    Ok(out)
}

/// Splits a raw OBU stream (as `ffmpeg -f obu` writes) into temporal units
/// at each temporal delimiter. Used by tests and tooling.
pub fn split_temporal_units(stream: &[u8]) -> Result<Vec<Vec<u8>>> {
    let mut units: Vec<Vec<u8>> = Vec::new();
    for obu in parse_obus(stream)? {
        if obu.obu_type == OBU_TEMPORAL_DELIMITER || units.is_empty() {
            units.push(Vec::new());
        }
        units.last_mut().expect("non-empty").extend_from_slice(&stream[obu.offset..obu.offset + obu.len]);
    }
    Ok(units)
}

/// Regroups encoder output buffers into temporal units, each holding
/// exactly one shown frame. Hidden frames (ALTREFs) are carried over until
/// the frame shown with them arrives; a buffer holding two shown frames is
/// split in two. A new unit starts at a temporal delimiter, a sequence
/// header, or a frame header once the current unit already shows a frame.
#[derive(Default)]
pub struct TemporalUnits {
    /// Sized OBUs not yet part of a finished unit.
    carry: Vec<u8>,
    reduced_still_picture_header: bool,
}

impl TemporalUnits {
    /// Adds one encoder output buffer; returns the units it completed.
    pub fn push(&mut self, buffer: &[u8]) -> Result<Vec<Vec<u8>>> {
        self.push_filtered(buffer, |_| true)
    }

    pub(super) fn push_samples(&mut self, buffer: &[u8]) -> Result<Vec<Vec<u8>>> {
        self.push_filtered(buffer, keep_in_sample)
    }

    fn push_filtered(&mut self, buffer: &[u8], keep: fn(u8) -> bool) -> Result<Vec<Vec<u8>>> {
        let mut units = Vec::new();
        let mut shown = false;
        for obu in parse_obus(buffer)? {
            let starts_unit = matches!(obu.obu_type, OBU_TEMPORAL_DELIMITER | OBU_SEQUENCE_HEADER)
                || is_frame_header(obu.obu_type);
            if shown && starts_unit {
                units.push(std::mem::take(&mut self.carry));
                shown = false;
            }
            match obu.obu_type {
                OBU_SEQUENCE_HEADER => {
                    self.reduced_still_picture_header =
                        parse_sequence_header(obu.payload)?.reduced_still_picture_header;
                }
                t if is_frame_header(t) => {
                    let (existing, _, show) = frame_header_flags(obu.payload, self.reduced_still_picture_header)?;
                    shown |= existing || show;
                }
                _ => {}
            }
            if keep(obu.obu_type) {
                self.carry.reserve(obu.len);
                obu.write_sized(&mut self.carry);
            }
        }
        // A buffer ends a unit once it has shown a frame: the encoder never
        // splits one frame's OBUs across buffers.
        if shown {
            units.push(std::mem::take(&mut self.carry));
        }
        Ok(units)
    }

    /// Bytes held back waiting for a shown frame.
    pub fn pending(&self) -> usize {
        self.carry.len()
    }

    /// Drops anything held back (after a flush, a hidden frame with no shown
    /// frame after it can never be displayed).
    pub fn clear(&mut self) {
        self.carry.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A sequence header from SVT-AV1 (320x180, Main, 8-bit 4:2:0, level 2.1,
    /// BT.709 limited range), as a complete OBU with its size field.
    const SEQ_OBU: &[u8] = &[
        0x0a, 0x0e, 0x02, 0x00, 0x00, 0x0d, 0x21, 0xe7, 0xf6, 0x62, 0x57, 0xc8, 0x80, 0x80, 0x80, 0x82,
    ];

    fn obu(obu_type: u8, payload: &[u8]) -> Vec<u8> {
        let mut v = vec![(obu_type << 3) | 0x02];
        write_leb128(payload.len() as u64, &mut v);
        v.extend_from_slice(payload);
        v
    }

    const TD: [u8; 2] = [0x12, 0x00];

    /// A frame OBU whose header says: key / inter, shown or hidden. The
    /// remaining payload bytes are filler.
    fn frame(key: bool, show: bool, filler: u8) -> Vec<u8> {
        let frame_type = if key { 0 } else { 1 };
        obu(OBU_FRAME, &[(frame_type << 5) | ((show as u8) << 4), filler, filler])
    }

    fn show_existing(idx: u8) -> Vec<u8> {
        obu(OBU_FRAME_HEADER, &[0x80 | (idx << 4)])
    }

    fn cat(parts: &[&[u8]]) -> Vec<u8> {
        parts.concat()
    }

    #[test]
    fn leb128_round_trips() {
        for v in [0u64, 1, 127, 128, 300, 16_383, 16_384, u32::MAX as u64] {
            let mut b = Vec::new();
            write_leb128(v, &mut b);
            assert_eq!(read_leb128(&b).unwrap(), (v, b.len()));
        }
        // Non-minimal encodings are legal.
        assert_eq!(read_leb128(&[0x85, 0x80, 0x00]).unwrap(), (5, 3));
        assert!(read_leb128(&[0x80]).is_err());
    }

    #[test]
    fn parses_obus_with_and_without_sizes() {
        let mut data = TD.to_vec();
        // Extension header, sized.
        data.extend_from_slice(&[(OBU_METADATA << 3) | 0x06, 0x08, 0x02, 0xAA, 0xBB]);
        // Unsized: runs to the end.
        data.extend_from_slice(&[OBU_PADDING << 3, 1, 2, 3]);
        let obus = parse_obus(&data).unwrap();
        assert_eq!(obus.len(), 3);
        assert_eq!(obus[0].obu_type, OBU_TEMPORAL_DELIMITER);
        assert_eq!(obus[1].header, &[(OBU_METADATA << 3) | 0x06, 0x08]);
        assert_eq!(obus[1].payload, &[0xAA, 0xBB]);
        assert_eq!(obus[2].payload, &[1, 2, 3]);
        let mut sized = Vec::new();
        obus[2].write_sized(&mut sized);
        assert_eq!(sized, [(OBU_PADDING << 3) | 0x02, 3, 1, 2, 3]);
        assert!(parse_obus(&[0x0a, 0x05, 0x00]).is_err(), "size past the end");
        assert!(parse_obus(&[0x80]).is_err(), "forbidden bit");
    }

    #[test]
    fn parses_sequence_header() {
        let obus = parse_obus(SEQ_OBU).unwrap();
        let sh = parse_sequence_header(obus[0].payload).unwrap();
        assert_eq!(sh.seq_profile, 0);
        assert!(!sh.still_picture && !sh.reduced_still_picture_header);
        assert_eq!((sh.seq_level_idx_0, sh.seq_tier_0), (1, 0));
        assert_eq!((sh.max_frame_width, sh.max_frame_height), (320, 180));
        assert_eq!(sh.bit_depth(), 8);
        assert!(!sh.monochrome && sh.chroma_subsampling_x && sh.chroma_subsampling_y);
        assert_eq!(sh.chroma_sample_position, 0);
        assert_eq!(sh.color_description, Some((1, 1, 1)));
        assert!(!sh.full_range);
    }

    #[test]
    fn builds_av1c() {
        let (av1c, _) = av1c_record(SEQ_OBU).unwrap();
        // marker+version, profile 0 / level 1, tier 0, 8-bit, 4:2:0, csp 0.
        assert_eq!(&av1c[..4], &[0x81, 0x01, 0b0000_1100, 0x00]);
        assert_eq!(&av1c[4..], SEQ_OBU);
        assert!(av1c_record(&TD).is_err());
    }

    #[test]
    fn sample_drops_delimiters_and_keeps_the_sequence_header() {
        let tu = cat(&[&TD, SEQ_OBU, &frame(true, true, 7), &obu(OBU_PADDING, &[0; 4])]);
        let mut seq = None;
        let sample = tu_to_sample(&tu, &mut seq).unwrap();
        assert_eq!(sample, cat(&[SEQ_OBU, &frame(true, true, 7)]));
        assert_eq!(seq.as_deref(), Some(SEQ_OBU));
        assert!(is_sync_sample(&tu));
        assert!(is_sync_sample(&sample));
    }

    #[test]
    fn sync_samples_need_a_shown_key_frame_after_a_sequence_header() {
        assert!(!is_sync_sample(&cat(&[&TD, &frame(true, true, 0)])), "no sequence header");
        assert!(!is_sync_sample(&cat(&[&TD, SEQ_OBU, &frame(false, true, 0)])), "inter frame");
        assert!(!is_sync_sample(&cat(&[&TD, SEQ_OBU, &frame(true, false, 0), &frame(false, true, 0)])), "hidden key");
        assert!(!is_sync_sample(&cat(&[&TD, SEQ_OBU, &show_existing(0)])), "shown existing frame");
    }

    #[test]
    fn regroups_buffers_into_temporal_units() {
        let key = cat(&[&TD, SEQ_OBU, &frame(true, true, 1)]);
        let hidden = cat(&[&TD, &frame(false, false, 2)]);
        let b1 = frame(false, true, 3);
        let b2 = cat(&[&TD, &frame(false, true, 4)]);
        let show = cat(&[&TD, &show_existing(1)]);
        let mut tus = TemporalUnits::default();
        // Buffer per coded frame, as with HEVC: the hidden ALTREF alone.
        assert_eq!(tus.push(&key).unwrap(), std::slice::from_ref(&key));
        assert!(tus.push(&hidden).unwrap().is_empty());
        assert!(tus.pending() > 0);
        assert_eq!(tus.push(&b1).unwrap(), [cat(&[&hidden, &b1])]);
        // Two shown frames in one buffer become two units.
        assert_eq!(tus.push(&cat(&[&b2, &show])).unwrap(), [b2.clone(), show.clone()]);
        assert_eq!(tus.pending(), 0);
        // A buffer ending in the next unit's hidden frame keeps it back.
        assert_eq!(tus.push(&cat(&[&b2, &hidden])).unwrap(), std::slice::from_ref(&b2));
        assert_eq!(tus.push(&b1).unwrap(), [cat(&[&hidden, &b1])]);
    }

    #[test]
    fn splits_a_stream_at_delimiters() {
        let a = cat(&[&TD, SEQ_OBU, &frame(true, true, 1)]);
        let b = cat(&[&TD, &frame(false, false, 2), &frame(false, true, 3)]);
        assert_eq!(split_temporal_units(&cat(&[&a, &b])).unwrap(), [a, b]);
    }
}
