//! H.264 and HEVC bitstream plumbing: `avcC`/`hvcC` records, length-prefixed and Annex B
//! packets, and the sequence parameter set fields the engine needs (profile, chroma format,
//! bit depth, reorder depth, colour description, picture order).
use super::ColorInfo;

/// The parameter sets and NAL length size of an `avcC` or `hvcC` record.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Config {
    pub length_size: usize,
    /// SPS, PPS (and VPS for HEVC) NAL units without start codes.
    pub parameter_sets: Vec<Vec<u8>>,
}

/// Reads an `AVCDecoderConfigurationRecord`.
pub fn avcc(record: &[u8]) -> Option<Config> {
    if record.len() < 7 || record[0] != 1 {
        return None;
    }
    let length_size = usize::from(record[4] & 3) + 1;
    let mut sets = Vec::new();
    let mut at = 5;
    let count = usize::from(*record.get(at)? & 0x1F);
    at += 1;
    for _ in 0..count {
        let (unit, next) = sized(record, at)?;
        sets.push(unit.to_vec());
        at = next;
    }
    let count = usize::from(*record.get(at)?);
    at += 1;
    for _ in 0..count {
        let (unit, next) = sized(record, at)?;
        sets.push(unit.to_vec());
        at = next;
    }
    Some(Config { length_size, parameter_sets: sets })
}

/// Reads an `HEVCDecoderConfigurationRecord`.
pub fn hvcc(record: &[u8]) -> Option<Config> {
    if record.len() < 23 {
        return None;
    }
    let length_size = usize::from(record[21] & 3) + 1;
    let arrays = usize::from(record[22]);
    let mut at = 23;
    let mut sets = Vec::new();
    for _ in 0..arrays {
        at += 1; // array_completeness, NAL unit type
        let count = usize::from(u16::from_be_bytes([*record.get(at)?, *record.get(at + 1)?]));
        at += 2;
        for _ in 0..count {
            let (unit, next) = sized(record, at)?;
            sets.push(unit.to_vec());
            at = next;
        }
    }
    Some(Config { length_size, parameter_sets: sets })
}

fn sized(data: &[u8], at: usize) -> Option<(&[u8], usize)> {
    let length = usize::from(u16::from_be_bytes([*data.get(at)?, *data.get(at + 1)?]));
    let unit = data.get(at + 2..at + 2 + length)?;
    Some((unit, at + 2 + length))
}

/// The NAL units of a packet with `length_size`-byte big-endian lengths, or of an Annex B
/// packet when `length_size` is 0. Damaged lengths end the list.
pub fn units(data: &[u8], length_size: usize) -> Vec<&[u8]> {
    if length_size == 0 {
        return annex_b(data);
    }
    let mut found = Vec::new();
    let mut at = 0;
    while at + length_size <= data.len() {
        let length = data[at..at + length_size].iter().fold(0usize, |value, byte| value << 8 | usize::from(*byte));
        at += length_size;
        if length == 0 {
            continue;
        }
        let Some(unit) = data.get(at..at + length) else { break };
        found.push(unit);
        at += length;
    }
    found
}

/// Splits an Annex B byte stream at its start codes.
pub fn annex_b(data: &[u8]) -> Vec<&[u8]> {
    let mut starts = Vec::new();
    let mut at = 0;
    while at + 3 <= data.len() {
        if data[at] == 0 && data[at + 1] == 0 && data[at + 2] == 1 {
            starts.push(at + 3);
            at += 3;
        } else {
            at += 1;
        }
    }
    let mut found = Vec::with_capacity(starts.len());
    for (index, &start) in starts.iter().enumerate() {
        let mut end = starts.get(index + 1).map_or(data.len(), |next| next - 3);
        // A four-byte start code leaves one zero behind.
        while end > start && data[end - 1] == 0 && index + 1 < starts.len() {
            end -= 1;
        }
        if end > start {
            found.push(&data[start..end]);
        }
    }
    found
}

/// Whether a packet holds Annex B rather than `length_size`-byte length-prefixed units (some
/// muxers store start codes in MP4 and Matroska). Lengths that tile the packet exactly win:
/// a length such as `00 00 01 EA` also starts like a start code.
pub fn looks_annex_b(data: &[u8], length_size: usize) -> bool {
    if length_size == 0 {
        return true;
    }
    let mut at = 0;
    while at + length_size <= data.len() {
        let length = data[at..at + length_size].iter().fold(0usize, |value, byte| value << 8 | usize::from(*byte));
        at += length_size + length;
    }
    at != data.len() && (data.starts_with(&[0, 0, 1]) || data.starts_with(&[0, 0, 0, 1]))
}

/// Writes NAL units as an Annex B stream.
pub fn to_annex_b<'a>(units: impl IntoIterator<Item = &'a [u8]>, out: &mut Vec<u8>) {
    for unit in units {
        out.extend_from_slice(&[0, 0, 0, 1]);
        out.extend_from_slice(unit);
    }
}

/// The RBSP of a NAL unit payload: emulation prevention bytes removed.
pub fn unescape(payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(payload.len());
    let mut zeros = 0;
    for &byte in payload {
        if zeros >= 2 && byte == 3 {
            zeros = 0;
            continue;
        }
        zeros = if byte == 0 { zeros + 1 } else { 0 };
        out.push(byte);
    }
    out
}

/// An exp-Golomb bit reader; reads past the end yield zeros and set `overrun`.
pub struct Bits<'a> {
    data: &'a [u8],
    at: usize,
    pub overrun: bool,
}

impl<'a> Bits<'a> {
    pub fn new(data: &'a [u8]) -> Self {
        Self { data, at: 0, overrun: false }
    }

    pub fn bit(&mut self) -> u32 {
        let Some(byte) = self.data.get(self.at / 8) else {
            self.overrun = true;
            return 0;
        };
        let bit = (byte >> (7 - self.at % 8)) & 1;
        self.at += 1;
        u32::from(bit)
    }

    pub fn bits(&mut self, count: u32) -> u32 {
        (0..count).fold(0, |value, _| value << 1 | self.bit())
    }

    pub fn skip(&mut self, count: usize) {
        self.at += count;
        if self.at > self.data.len() * 8 {
            self.overrun = true;
        }
    }

    pub fn ue(&mut self) -> u32 {
        let mut zeros = 0;
        while self.bit() == 0 {
            zeros += 1;
            if zeros > 31 || self.overrun {
                self.overrun = true;
                return 0;
            }
        }
        ((1u64 << zeros) - 1 + u64::from(self.bits(zeros))).min(u64::from(u32::MAX)) as u32
    }

    pub fn se(&mut self) -> i32 {
        let value = self.ue();
        if value & 1 == 1 { (value / 2 + 1) as i32 } else { -((value / 2) as i32) }
    }
}

/// What the engine reads from a sequence parameter set.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct SpsInfo {
    pub profile: u8,
    /// 0 monochrome, 1 4:2:0, 2 4:2:2, 3 4:4:4.
    pub chroma_format: u32,
    pub bit_depth: u32,
    pub width: u32,
    pub height: u32,
    pub color: ColorInfo,
    /// Frames that may wait for reordering (`max_num_reorder_frames`), when said.
    pub reorder: Option<u32>,
    /// Width to height of a pixel, when said.
    pub pixel_aspect: Option<(u32, u32)>,
    order: OrderSyntax,
    /// Columns and rows cropped at the left and top, and the bits of an H.264 parameter set
    /// that say so.
    crop: (u32, u32),
    crop_bits: (usize, usize),
}

/// What of a sequence parameter set the picture order in a slice header depends on.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct OrderSyntax {
    /// Bits of `frame_num` (H.264).
    frame_bits: u32,
    /// Bits of `pic_order_cnt_lsb`, when slices carry it.
    count_bits: Option<u32>,
    /// H.264 pictures are shown in the order they are coded in (`pic_order_cnt_type` 2).
    coded_order: bool,
    frames_only: bool,
    separate_planes: bool,
}

/// Where a picture stands in display order, by its slice header. A decoder's
/// `PicOrderCnt` agrees with `count` modulo `modulus`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Order {
    pub count: u32,
    pub modulus: u32,
    /// Counting starts over: every picture from here on is shown after the ones before.
    pub restarts: bool,
}

/// An H.264 SPS without its cropping, and the part of the coded picture it shows (left, top,
/// width, height), when it crops at the left or top.
pub fn h264_whole(unit: &[u8]) -> Option<(Vec<u8>, (u32, u32, u32, u32))> {
    let info = h264_sps(unit).filter(|info| info.crop != (0, 0))?;
    let rbsp = unescape(&unit[1..]);
    let (start, end) = info.crop_bits;
    let bit = |at: usize| (rbsp[at / 8] >> (7 - at % 8)) & 1;
    let bits: Vec<u8> = (0..start).map(bit).chain([0]).chain((end..rbsp.len() * 8).map(bit)).collect();
    let mut bytes: Vec<u8> = bits.chunks(8).map(|bits| bits.iter().enumerate().fold(0, |byte, (index, bit)| byte | bit << (7 - index))).collect();
    // The stop bit is the last one set: nothing follows its byte.
    bytes.truncate(bytes.iter().rposition(|byte| *byte != 0)? + 1);
    let mut whole = vec![unit[0]];
    let mut zeros = 0;
    for byte in bytes {
        if zeros >= 2 && byte <= 3 {
            whole.push(3);
            zeros = 0;
        }
        zeros = if byte == 0 { zeros + 1 } else { 0 };
        whole.push(byte);
    }
    Some((whole, (info.crop.0, info.crop.1, info.width, info.height)))
}

/// Whether the unescaped payload of an H.264 slice starts like one.
pub fn h264_slice(rbsp: &[u8]) -> bool {
    let mut bits = Bits::new(rbsp);
    let (_first_mb, kind, pps) = (bits.ue(), bits.ue(), bits.ue());
    !bits.overrun && kind <= 9 && pps <= 255
}

/// The order of the picture a slice of H.264 belongs to, from the fields of the unit's header
/// and its unescaped payload. None for damaged headers and the rare order type 1.
pub fn h264_order(sps: &SpsInfo, ref_idc: u8, idr: bool, rbsp: &[u8]) -> Option<Order> {
    let syntax = sps.order;
    let mut bits = Bits::new(rbsp);
    bits.ue(); // first_mb_in_slice
    bits.ue(); // slice_type
    bits.ue(); // pic_parameter_set_id
    if syntax.separate_planes {
        bits.skip(2);
    }
    let frame = bits.bits(syntax.frame_bits);
    if !syntax.frames_only && bits.bit() == 1 {
        bits.skip(1);
    }
    if idr {
        bits.ue();
    }
    let (count, modulus) = match syntax.count_bits {
        Some(count_bits) => (bits.bits(count_bits), 1 << count_bits),
        None if syntax.coded_order => {
            let modulus = 2 << syntax.frame_bits;
            ((2 * frame + modulus - u32::from(ref_idc == 0)) % modulus, modulus)
        }
        None => return None,
    };
    (!bits.overrun).then_some(Order { count, modulus, restarts: idr })
}

/// What of an HEVC picture parameter set its slice headers depend on:
/// `num_extra_slice_header_bits` and `output_flag_present_flag`.
pub type HevcPps = (u32, bool);

/// Reads the start of an unescaped HEVC picture parameter set.
pub fn hevc_pps(rbsp: &[u8]) -> Option<HevcPps> {
    let mut bits = Bits::new(rbsp);
    bits.ue();
    bits.ue();
    bits.skip(1); // dependent_slice_segments_enabled_flag
    let output_flag = bits.bit() == 1;
    let extra = bits.bits(3);
    (!bits.overrun).then_some((extra, output_flag))
}

/// The order of the picture an HEVC slice starts, from its unit type and unescaped payload.
/// None for damaged headers and slices that continue a picture.
pub fn hevc_order(sps: &SpsInfo, (extra, output_flag): HevcPps, kind: u8, rbsp: &[u8]) -> Option<Order> {
    let count_bits = sps.order.count_bits?;
    let mut bits = Bits::new(rbsp);
    if bits.bit() == 0 {
        return None;
    }
    if (16..=23).contains(&kind) {
        bits.skip(1);
    }
    bits.ue(); // slice_pic_parameter_set_id
    bits.skip(extra as usize);
    bits.ue(); // slice_type
    if output_flag {
        bits.skip(1);
    }
    if sps.order.separate_planes {
        bits.skip(2);
    }
    // IDR pictures count from zero without saying so.
    let count = if matches!(kind, 19 | 20) { 0 } else { bits.bits(count_bits) };
    (!bits.overrun).then_some(Order { count, modulus: 1 << count_bits, restarts: (16..=20).contains(&kind) })
}

/// The width to height of a pixel from the codes H.264 and HEVC share, 255 spelling it out.
fn sample_aspect(bits: &mut Bits) -> Option<(u32, u32)> {
    const RATIOS: [(u32, u32); 16] =
        [(1, 1), (12, 11), (10, 11), (16, 11), (40, 33), (24, 11), (20, 11), (32, 11), (80, 33), (18, 11), (15, 11), (64, 33), (160, 99), (4, 3), (3, 2), (2, 1)];
    match bits.bits(8) {
        255 => Some((bits.bits(16), bits.bits(16))),
        code => RATIOS.get((code as usize).checked_sub(1)?).copied(),
    }
}

fn video_signal(bits: &mut Bits, color: &mut ColorInfo) {
    bits.skip(3); // video_format
    let full_range = bits.bit() == 1;
    let (mut primaries, mut transfer, mut matrix) = (2, 2, 2);
    if bits.bit() == 1 {
        primaries = bits.bits(8) as u8;
        transfer = bits.bits(8) as u8;
        matrix = bits.bits(8) as u8;
    }
    *color = ColorInfo::from_codes(primaries, transfer, matrix, Some(full_range));
}

fn chroma_location(code: u32) -> super::ChromaLocation {
    match code {
        0 => super::ChromaLocation::Left,
        1 => super::ChromaLocation::Center,
        2 => super::ChromaLocation::TopLeft,
        _ => super::ChromaLocation::Unspecified,
    }
}

/// Parses an H.264 SPS NAL unit (with its one-byte header).
pub fn h264_sps(unit: &[u8]) -> Option<SpsInfo> {
    if unit.first()? & 0x1F != 7 {
        return None;
    }
    let rbsp = unescape(&unit[1..]);
    let mut bits = Bits::new(&rbsp);
    let mut info = SpsInfo { profile: bits.bits(8) as u8, chroma_format: 1, bit_depth: 8, ..SpsInfo::default() };
    bits.skip(16); // constraint flags, level
    bits.ue();
    if matches!(info.profile, 100 | 110 | 122 | 244 | 44 | 83 | 86 | 118 | 128 | 138 | 139 | 134 | 135) {
        info.chroma_format = bits.ue();
        if info.chroma_format == 3 {
            info.order.separate_planes = bits.bit() == 1;
        }
        info.bit_depth = bits.ue() + 8;
        bits.ue();
        bits.skip(1);
        if bits.bit() == 1 {
            for list in 0..if info.chroma_format == 3 { 12 } else { 8 } {
                if bits.bit() == 1 {
                    let size = if list < 6 { 16 } else { 64 };
                    let (mut last, mut next) = (8i32, 8i32);
                    for _ in 0..size {
                        if next != 0 {
                            next = (last + bits.se() + 256).rem_euclid(256);
                        }
                        last = if next == 0 { last } else { next };
                    }
                }
            }
        }
    }
    info.order.frame_bits = bits.ue().min(12) + 4;
    match bits.ue() {
        0 => info.order.count_bits = Some(bits.ue().min(12) + 4),
        1 => {
            bits.skip(1);
            bits.se();
            bits.se();
            for _ in 0..bits.ue().min(255) {
                bits.se();
            }
        }
        _ => info.order.coded_order = true,
    }
    bits.ue(); // max_num_ref_frames
    bits.skip(1);
    let width_mbs = bits.ue() + 1;
    let height_units = bits.ue() + 1;
    let frames_only = bits.bit() == 1;
    info.order.frames_only = frames_only;
    if !frames_only {
        bits.skip(1);
    }
    bits.skip(1);
    let mut crop = [0u32; 4];
    info.crop_bits.0 = bits.at;
    if bits.bit() == 1 {
        for value in &mut crop {
            *value = bits.ue();
        }
    }
    let (crop_x, crop_y) = match info.chroma_format {
        1 => (2, 2),
        2 => (2, 1),
        _ => (1, 1),
    };
    info.crop_bits.1 = bits.at;
    let field = if frames_only { 1 } else { 2 };
    info.crop = (crop[0].saturating_mul(crop_x), crop[2].saturating_mul(crop_y * field));
    info.width = (width_mbs * 16).saturating_sub(crop_x * (crop[0] + crop[1]));
    info.height = (height_units * 16 * field).saturating_sub(crop_y * field * (crop[2] + crop[3]));
    // Reading on past the end gives zeros, which would pass for a tiny picture.
    if bits.overrun {
        return None;
    }
    if bits.bit() == 1 {
        if bits.bit() == 1 {
            info.pixel_aspect = sample_aspect(&mut bits).filter(|_| !bits.overrun);
        }
        if bits.bit() == 1 {
            bits.skip(1);
        }
        if bits.bit() == 1 {
            video_signal(&mut bits, &mut info.color);
        }
        if bits.bit() == 1 {
            info.color.chroma_location = chroma_location(bits.ue());
            bits.ue();
        }
        if bits.bit() == 1 {
            bits.skip(65);
        }
        let hrd = |bits: &mut Bits| {
            let count = bits.ue().min(31) + 1;
            bits.skip(8);
            for _ in 0..count {
                bits.ue();
                bits.ue();
                bits.skip(1);
            }
            bits.skip(20);
        };
        let nal_hrd = bits.bit() == 1;
        if nal_hrd {
            hrd(&mut bits);
        }
        let vcl_hrd = bits.bit() == 1;
        if vcl_hrd {
            hrd(&mut bits);
        }
        if nal_hrd || vcl_hrd {
            bits.skip(1);
        }
        bits.skip(1);
        if bits.bit() == 1 {
            bits.skip(1);
            for _ in 0..4 {
                bits.ue();
            }
            let reorder = bits.ue();
            bits.ue();
            if !bits.overrun {
                info.reorder = Some(reorder);
            }
        }
    }
    Some(info)
}

/// Parses an HEVC SPS NAL unit (with its two-byte header).
pub fn hevc_sps(unit: &[u8]) -> Option<SpsInfo> {
    if unit.len() < 3 || (unit[0] >> 1) & 0x3F != 33 {
        return None;
    }
    let rbsp = unescape(&unit[2..]);
    let mut bits = Bits::new(&rbsp);
    bits.skip(4);
    let sub_layers = bits.bits(3) as usize;
    bits.skip(1);
    // profile_tier_level
    bits.skip(3);
    let profile = bits.bits(5) as u8;
    bits.skip(88 - 8 + 8);
    let mut present = [(false, false); 8];
    for flags in present.iter_mut().take(sub_layers) {
        *flags = (bits.bit() == 1, bits.bit() == 1);
    }
    if sub_layers > 0 {
        bits.skip(2 * (8 - sub_layers));
    }
    for (profile_present, level_present) in present.iter().take(sub_layers) {
        if *profile_present {
            bits.skip(88);
        }
        if *level_present {
            bits.skip(8);
        }
    }
    bits.ue();
    let mut info = SpsInfo { profile, chroma_format: bits.ue(), ..SpsInfo::default() };
    if info.chroma_format == 3 {
        info.order.separate_planes = bits.bit() == 1;
    }
    info.width = bits.ue();
    info.height = bits.ue();
    if bits.bit() == 1 {
        let (unit_x, unit_y) = match info.chroma_format {
            1 => (2, 2),
            2 => (2, 1),
            _ => (1, 1),
        };
        let (left, right, top, bottom) = (bits.ue(), bits.ue(), bits.ue(), bits.ue());
        info.width = info.width.saturating_sub(unit_x * (left + right));
        info.height = info.height.saturating_sub(unit_y * (top + bottom));
    }
    info.bit_depth = bits.ue() + 8;
    bits.ue();
    let count_bits = bits.ue().min(12) + 4;
    info.order.count_bits = (!bits.overrun).then_some(count_bits);
    let ordering = bits.bit() == 1;
    let mut reorder = None;
    for layer in if ordering { 0 } else { sub_layers }..=sub_layers {
        bits.ue();
        let frames = bits.ue();
        bits.ue();
        if layer == sub_layers {
            reorder = Some(frames);
        }
    }
    for _ in 0..6 {
        bits.ue();
    }
    if bits.bit() == 1 && bits.bit() == 1 {
        for size in 0..4 {
            let mut matrix = 0;
            while matrix < 6 {
                if bits.bit() == 0 {
                    bits.ue();
                } else {
                    let coefficients = 64.min(1 << (4 + (size << 1)));
                    if size > 1 {
                        bits.se();
                    }
                    for _ in 0..coefficients {
                        bits.se();
                    }
                }
                matrix += if size == 3 { 3 } else { 1 };
            }
        }
    }
    bits.skip(2); // amp, sao
    if bits.bit() == 1 {
        bits.skip(8);
        bits.ue();
        bits.ue();
        bits.skip(1);
    }
    let sets = bits.ue().min(64) as usize;
    let mut deltas = vec![0u32; sets];
    for set in 0..sets {
        let predicted = set != 0 && bits.bit() == 1;
        if predicted {
            bits.skip(1);
            bits.ue();
            let mut count = 0;
            for _ in 0..=deltas[set - 1] {
                let used = bits.bit() == 1;
                if used || bits.bit() == 1 {
                    count += 1;
                }
            }
            deltas[set] = count;
        } else {
            let negative = bits.ue().min(32);
            let positive = bits.ue().min(32);
            for _ in 0..negative + positive {
                bits.ue();
                bits.skip(1);
            }
            deltas[set] = negative + positive;
        }
        if bits.overrun {
            return Some(info);
        }
    }
    if bits.bit() == 1 {
        for _ in 0..bits.ue().min(32) {
            bits.skip(count_bits as usize + 1);
        }
    }
    bits.skip(2);
    if bits.bit() == 1 {
        if bits.bit() == 1 {
            info.pixel_aspect = sample_aspect(&mut bits).filter(|_| !bits.overrun);
        }
        if bits.bit() == 1 {
            bits.skip(1);
        }
        if bits.bit() == 1 {
            video_signal(&mut bits, &mut info.color);
        }
        if bits.bit() == 1 {
            info.color.chroma_location = chroma_location(bits.ue());
            bits.ue();
        }
    }
    if !bits.overrun {
        info.reorder = reorder;
    }
    Some(info)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_packets_both_ways() {
        let annex = [0, 0, 0, 1, 0x67, 1, 2, 0, 0, 1, 0x68, 3, 0, 0, 0, 1, 0x65, 4];
        assert_eq!(annex_b(&annex), [&[0x67, 1, 2][..], &[0x68, 3], &[0x65, 4]]);
        let prefixed = [0, 0, 0, 2, 0x67, 1, 0, 0, 0, 1, 0x68, 0, 0, 0, 9];
        assert_eq!(units(&prefixed, 4), [&[0x67, 1][..], &[0x68]]);
        assert!(looks_annex_b(&annex, 4) && !looks_annex_b(&prefixed[..10], 4));
        // A length of 0x1EA reads like a start code but tiles the packet.
        let mut tiled = vec![0, 0, 1, 0xEA];
        tiled.extend(std::iter::repeat_n(7, 0x1EA));
        assert!(!looks_annex_b(&tiled, 4));
        assert_eq!(unescape(&[0, 0, 3, 1, 0, 0, 3]), [0, 0, 1, 0, 0]);
    }

    #[test]
    fn reads_exp_golomb() {
        // 1 → 0, 010 → 1, 011 → 2, 00100 → 3
        let mut bits = Bits::new(&[0b1010_0110, 0b0100_0000]);
        assert_eq!((bits.ue(), bits.ue(), bits.ue(), bits.ue()), (0, 1, 2, 3));
        assert!(!bits.overrun);
        let mut empty = Bits::new(&[]);
        assert_eq!(empty.ue(), 0);
        assert!(empty.overrun);
    }

    /// Writes the bits of a parameter set.
    #[derive(Clone, Default)]
    struct Writer(Vec<bool>);

    impl Writer {
        fn u(&mut self, count: u32, value: u32) -> &mut Self {
            self.0.extend((0..count).rev().map(|bit| value.checked_shr(bit).unwrap_or(0) & 1 == 1));
            self
        }
        fn ue(&mut self, value: u32) -> &mut Self {
            let zeros = (value + 1).ilog2();
            self.u(zeros, 0).u(zeros + 1, value + 1)
        }
        fn se(&mut self, value: i32) -> &mut Self {
            self.ue(if value > 0 { value as u32 * 2 - 1 } else { value.unsigned_abs() * 2 })
        }
        fn ues(&mut self, values: &[u32]) -> &mut Self {
            for value in values {
                self.ue(*value);
            }
            self
        }
        /// The NAL unit: header, bits, the stop bit, emulation prevention.
        fn unit(&self, header: &[u8]) -> Vec<u8> {
            let mut bits = self.0.clone();
            bits.push(true);
            let mut out = header.to_vec();
            let mut zeros = 0;
            for byte in bits.chunks(8).map(|byte| byte.iter().enumerate().fold(0u8, |value, (at, bit)| value | u8::from(*bit) << (7 - at))) {
                if zeros == 2 && byte <= 3 {
                    out.push(3);
                    zeros = 0;
                }
                zeros = if byte == 0 { zeros + 1 } else { 0 };
                out.push(byte);
            }
            out
        }
    }

    /// The colour and reorder part of an H.264 VUI, with timing whose zeros need emulation
    /// prevention bytes, and an HRD.
    fn h264_vui(bits: &mut Writer, codes: [u32; 3], full: bool, reorder: u32) {
        bits.u(1, 1).u(1, 1).u(8, 255).u(16, 4).u(16, 3); // aspect ratio
        bits.u(1, 0); // overscan
        bits.u(1, 1).u(3, 5).u(1, u32::from(full)).u(1, 1).u(8, codes[0]).u(8, codes[1]).u(8, codes[2]);
        bits.u(1, 1).ues(&[2, 2]); // chroma location
        bits.u(1, 1).u(32, 1).u(32, 48).u(1, 1); // timing
        bits.u(1, 1).ue(0).u(8, 0).ues(&[100, 200]).u(1, 0).u(20, 0); // HRD
        bits.u(1, 0).u(1, 0).u(1, 0);
        bits.u(1, 1).u(1, 1).ues(&[0, 0, 10, 10, reorder, 4]);
    }

    fn h264_1080p() -> Vec<u8> {
        let mut bits = Writer::default();
        bits.u(8, 77).u(8, 0).u(8, 40).ue(0);
        bits.ues(&[4, 0, 4, 4]).u(1, 0).ues(&[119, 67]).u(1, 1).u(1, 1); // sizes, frames only
        bits.u(1, 1).ues(&[0, 0, 0, 4]);
        h264_vui(&mut bits, [1, 1, 1], false, 2);
        bits.unit(&[0x67])
    }

    #[test]
    fn reads_the_h264_sequence_parameter_set() -> anyhow::Result<()> {
        use super::super::{ChromaLocation, Matrix, Primaries, Transfer};
        use anyhow::Context;
        let sps = h264_1080p();
        assert!(sps.windows(3).any(|window| window == [0, 0, 3]), "The timing needs emulation prevention");
        let info = h264_sps(&sps).context("SPS")?;
        assert_eq!((info.profile, info.chroma_format, info.bit_depth, info.width, info.height, info.reorder), (77, 1, 8, 1920, 1080, Some(2)));
        assert_eq!((info.color.matrix, info.color.primaries, info.color.transfer, info.color.full_range), (Matrix::Bt709, Primaries::Bt709, Transfer::Sdr, Some(false)));
        assert_eq!(info.color.chroma_location, ChromaLocation::TopLeft);
        // Interlaced 10-bit 4:2:2 with a scaling list: heights and crops count field pairs.
        let mut bits = Writer::default();
        bits.u(8, 122).u(8, 0).u(8, 41).ue(0).ues(&[2, 2, 2]).u(1, 0);
        bits.u(1, 1).u(1, 1);
        for _ in 0..16 {
            bits.se(1);
        }
        bits.u(1, 1).se(-8).u(6, 0); // the second list falls back at its first step
        bits.ues(&[0, 1]).u(1, 0).se(-3).se(4).ue(2).se(1).se(-1); // picture order by cycle
        bits.ue(4).u(1, 0).ues(&[119, 33]).u(1, 0).u(1, 1).u(1, 1);
        bits.u(1, 1).ues(&[2, 3, 1, 3]).u(1, 0);
        let info = h264_sps(&bits.unit(&[0x67])).context("4:2:2")?;
        assert_eq!((info.profile, info.chroma_format, info.bit_depth, info.width, info.height, info.reorder), (122, 2, 10, 1910, 1080, None));
        assert_eq!(info.color, ColorInfo::default());
        // 4:4:4 crops by single pixels, and says whether its planes are coded apart.
        let mut bits = Writer::default();
        bits.u(8, 244).u(8, 0).u(8, 41).ue(0).ue(3).u(1, 0).ues(&[0, 0]).u(1, 0).u(1, 0);
        bits.ues(&[0, 2, 1]).u(1, 0).ues(&[9, 4]).u(1, 1).u(1, 1).u(1, 1).ues(&[1, 2, 0, 5]).u(1, 0);
        let info = h264_sps(&bits.unit(&[0x67])).context("4:4:4")?;
        assert_eq!((info.chroma_format, info.bit_depth, info.width, info.height), (3, 8, 157, 75));
        Ok(())
    }

    fn hevc_2160p() -> Vec<u8> {
        let mut bits = Writer::default();
        bits.u(4, 0).u(3, 1).u(1, 1); // two sub-layers
        bits.u(3, 0).u(5, 2).u(32, 0x2000_0000).u(32, 0x9000_0000).u(16, 0).u(8, 153);
        bits.u(2, 0b11).u(14, 0).u(32, 1).u(32, 2).u(24, 3).u(8, 120); // the sub-layer's own profile and level
        bits.ue(0).ue(1).ues(&[3840, 2176]).u(1, 1).ues(&[0, 0, 0, 8]);
        bits.ues(&[2, 2, 4]).u(1, 1).ues(&[1, 0, 0]).ues(&[4, 3, 0]);
        bits.ues(&[0, 3, 0, 3, 0, 0]);
        // Scaling lists: every one predicted, but for a small one with its own steps.
        bits.u(1, 1).u(1, 1).u(1, 1);
        for _ in 0..16 {
            bits.se(1);
        }
        for _ in 1..6 + 6 + 6 + 2 {
            bits.u(1, 0).ue(0);
        }
        bits.u(2, 0b11);
        bits.u(1, 1).u(8, 0x77).ues(&[0, 0]).u(1, 0); // PCM
        // Three reference sets: two explicit, the last predicted from the second.
        bits.ue(3);
        bits.ues(&[2, 1]).ue(0).u(1, 1).ue(1).u(1, 1).ue(0).u(1, 1);
        bits.u(1, 0).ues(&[1, 0]).ue(3).u(1, 1);
        bits.u(1, 1).u(1, 0).ue(0).u(1, 1).u(2, 0b01);
        bits.u(1, 1).ue(1).u(8 + 1, 5); // a long-term picture
        bits.u(2, 0b11);
        bits.u(1, 1).u(1, 0).u(1, 0).u(1, 1).u(3, 5).u(1, 0).u(1, 1).u(8, 9).u(8, 16).u(8, 9).u(1, 1).ues(&[2, 2]);
        bits.u(1, 0).u(1, 0);
        bits.unit(&[0x42, 0x01])
    }

    #[test]
    fn reads_the_hevc_sequence_parameter_set() -> anyhow::Result<()> {
        use super::super::{ChromaLocation, Matrix, Primaries, Transfer};
        use anyhow::Context;
        let info = hevc_sps(&hevc_2160p()).context("SPS")?;
        assert_eq!((info.profile, info.chroma_format, info.bit_depth, info.width, info.height, info.reorder), (2, 1, 10, 3840, 2160, Some(3)));
        assert_eq!((info.color.matrix, info.color.primaries, info.color.transfer, info.color.full_range), (Matrix::Bt2020Ncl, Primaries::Bt2020, Transfer::Pq, Some(false)));
        assert_eq!(info.color.chroma_location, ChromaLocation::TopLeft);
        // 4:4:4 and 4:2:2 crop by their own chroma steps.
        for (chroma, width, height) in [(3, 1270, 715), (2, 1260, 715)] {
            let mut bits = Writer::default();
            bits.u(4, 0).u(3, 0).u(1, 1).u(3, 0).u(5, 4).u(32, 0).u(32, 0).u(16, 0).u(8, 93);
            bits.ue(0).ue(chroma);
            if chroma == 3 {
                bits.u(1, 0);
            }
            bits.ues(&[1280, 720]).u(1, 1).ues(&[4, 6, 2, 3]).ues(&[0, 0, 4]).u(1, 0).ues(&[1, 0, 0]).ues(&[0; 6]);
            bits.u(1, 0).u(2, 0).u(1, 0).ue(0).u(1, 0).u(2, 0).u(1, 0).u(1, 0);
            let info = hevc_sps(&bits.unit(&[0x42, 0x01])).context("SPS")?;
            assert_eq!((info.chroma_format, info.bit_depth, info.width, info.height, info.reorder), (chroma, 8, width, height, Some(0)));
        }
        Ok(())
    }

    #[test]
    fn cut_parameter_sets_are_refused_or_leave_the_rest_unsaid() {
        let sps = h264_1080p();
        // With the size read, a cut VUI only loses what it would have said.
        for length in 12..sps.len() - 1 {
            let info = h264_sps(&sps[..length]).expect("The size is there");
            assert_eq!((info.width, info.height, info.reorder), (1920, 1080, None), "{length} bytes");
        }
        let sps = hevc_2160p();
        for length in 0..sps.len() {
            if let Some(info) = hevc_sps(&sps[..length]) {
                assert!(info.reorder.is_none() || length + 3 > sps.len(), "{length} bytes");
            }
        }
        // Other units are not parameter sets.
        assert_eq!(h264_sps(&[0x68, 77, 0, 40, 0xFF, 0xFF, 0xFF]), None);
        assert_eq!(hevc_sps(&[0x44, 1, 0xFF, 0xFF, 0xFF, 0xFF]), None);
    }

    #[test]
    fn a_parameter_set_cut_before_the_size_gives_none() {
        let sps = h264_1080p();
        // The height ends in the tenth byte.
        for length in 0..10 {
            let size = h264_sps(&sps[..length]).map(|info| (info.width, info.height));
            assert_eq!(size, None, "cut to {length} bytes");
        }
    }

    #[test]
    fn a_configuration_record_gives_its_sets_and_length_size() {
        let (sps, pps) = (h264_1080p(), vec![0x68, 1, 2, 3]);
        let avc = |length_size: u8, sets: u8, tail: &[u8]| {
            let mut record = vec![1, 77, 0, 40, 0xFC | (length_size - 1), 0xE0 | sets];
            record.extend((sps.len() as u16).to_be_bytes());
            record.extend(&sps);
            record.push(1);
            record.extend([0, 4]);
            record.extend(&pps);
            record.extend(tail);
            record
        };
        for length_size in [1, 2, 4] {
            let config = avcc(&avc(length_size, 1, &[])).expect("a whole record");
            assert_eq!(config, Config { length_size: usize::from(length_size), parameter_sets: vec![sps.clone(), pps.clone()] });
        }
        // High profiles add their chroma format and depths at the end.
        assert!(avcc(&avc(4, 1, &[0xFD, 0xF8, 0xF8, 0])).is_some_and(|config| config.parameter_sets.len() == 2));
        let whole = avc(4, 1, &[]);
        for length in 0..whole.len() {
            assert_eq!(avcc(&whole[..length]), None, "cut to {length} bytes");
        }
        assert_eq!(avcc(&avc(4, 3, &[])), None, "more sets promised than there are");
        let mut other = whole.clone();
        other[0] = 0;
        assert_eq!(avcc(&other), None, "not version 1");

        let hevc = |length_size: u8, arrays: u8| {
            let mut record = vec![1; 23];
            record[21] = 0xFC | (length_size - 1);
            record[22] = arrays;
            for (kind, units) in [(32u8, &[&[0x40, 1, 9][..], &[0x40, 1]][..]), (34, &[&[0x44, 1, 7]])] {
                record.push(0x80 | kind);
                record.extend((units.len() as u16).to_be_bytes());
                for unit in units {
                    record.extend((unit.len() as u16).to_be_bytes());
                    record.extend(*unit);
                }
            }
            record
        };
        for length_size in [1, 2, 4] {
            let config = hvcc(&hevc(length_size, 2)).expect("a whole record");
            assert_eq!(config, Config { length_size: usize::from(length_size), parameter_sets: vec![vec![0x40, 1, 9], vec![0x40, 1], vec![0x44, 1, 7]] });
        }
        assert_eq!(hvcc(&hevc(4, 0)).map(|config| config.parameter_sets.len()), Some(0));
        let whole = hevc(4, 2);
        for length in 0..whole.len() {
            assert_eq!(hvcc(&whole[..length]), None, "cut to {length} bytes");
        }
        assert_eq!(hvcc(&hevc(4, 9)), None, "more arrays promised than there are");
    }

    #[test]
    fn packets_are_told_apart_for_every_length_size() {
        let (first, second) = ([0x65u8, 1, 2, 3, 4], [0x41u8, 9]);
        let annex: Vec<u8> = [&[0, 0, 0, 1][..], &first, &[0, 0, 1], &second].concat();
        for length_size in [1usize, 2, 4] {
            let mut packet = Vec::new();
            for unit in [&first[..], &second] {
                packet.extend(&(unit.len() as u32).to_be_bytes()[4 - length_size..]);
                packet.extend(unit);
            }
            assert!(!looks_annex_b(&packet, length_size), "{length_size}");
            assert_eq!(units(&packet, length_size), [&first[..], &second], "{length_size}");
            assert!(looks_annex_b(&annex, length_size), "start codes in a file of {length_size}-byte lengths");
            // A cut last unit is left out, the ones before it stay.
            assert_eq!(units(&packet[..packet.len() - 1], length_size), [&first[..]], "{length_size}");
        }
        assert_eq!(units(&annex, 0), [&first[..], &second]);
        // A damaged length-prefixed packet without a start code is not taken for Annex B.
        assert!(!looks_annex_b(&[0, 0, 0, 9, 0x65, 1], 4));
        // Without lengths only start codes can part units.
        assert!(looks_annex_b(&[], 0) && !looks_annex_b(&[], 4));
        let mut round = Vec::new();
        to_annex_b([&first[..], &second], &mut round);
        assert_eq!(annex_b(&round), [&first[..], &second]);
    }
}
