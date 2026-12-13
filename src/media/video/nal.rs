//! H.264 and HEVC bitstream plumbing: `avcC`/`hvcC` records, length-prefixed and Annex B
//! packets, and the sequence parameter set fields the engine needs (profile, chroma format,
//! bit depth, reorder depth, colour description).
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
            bits.skip(1);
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
    bits.ue(); // log2_max_frame_num_minus4
    match bits.ue() {
        0 => {
            bits.ue();
        }
        1 => {
            bits.skip(1);
            bits.se();
            bits.se();
            for _ in 0..bits.ue().min(255) {
                bits.se();
            }
        }
        _ => {}
    }
    bits.ue(); // max_num_ref_frames
    bits.skip(1);
    let width_mbs = bits.ue() + 1;
    let height_units = bits.ue() + 1;
    let frames_only = bits.bit() == 1;
    if !frames_only {
        bits.skip(1);
    }
    bits.skip(1);
    let mut crop = [0u32; 4];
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
    let field = if frames_only { 1 } else { 2 };
    info.width = (width_mbs * 16).saturating_sub(crop_x * (crop[0] + crop[1]));
    info.height = (height_units * 16 * field).saturating_sub(crop_y * field * (crop[2] + crop[3]));
    if bits.bit() == 1 {
        if bits.bit() == 1 && bits.bits(8) == 255 {
            bits.skip(32);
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
    (!bits.overrun || info.width > 0).then_some(info)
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
        bits.skip(1);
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
    let poc_bits = bits.ue() + 4;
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
            bits.skip(poc_bits as usize + 1);
        }
    }
    bits.skip(2);
    if bits.bit() == 1 {
        if bits.bit() == 1 && bits.bits(8) == 255 {
            bits.skip(32);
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
}
