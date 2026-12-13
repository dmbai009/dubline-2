//! What stream copies read from the bitstream itself: the VP9 colour configuration for `vpcC`,
//! MPEG-4 Part 2 and MPEG-2 picture types (to restore the display order of AVI files), and the
//! decoder configurations that only travel in band.

/// The picture types of MPEG-2 and MPEG-4 Part 2.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Picture {
    /// Intra, predicted or sprite: shown after the B pictures that follow it.
    Anchor,
    /// Bidirectional: shown at once.
    B,
}

/// The positions just after each start code `00 00 01 code` of `data`.
fn start_codes(data: &[u8], code: fn(u8) -> bool) -> impl Iterator<Item = usize> + '_ {
    data.windows(4).enumerate().filter(move |(_, window)| window[..3] == [0, 0, 1] && code(window[3])).map(|(at, _)| at + 4)
}

/// The type of the first MPEG-4 Part 2 VOP of a packet, and whether the packet holds more than
/// one (DivX "packed bitstream", which a copy cannot keep as it is).
pub fn mpeg4_vop(data: &[u8]) -> Option<(Picture, bool)> {
    let mut vops = start_codes(data, |code| code == 0xB6);
    let first = vops.next()?;
    let kind = *data.get(first)? >> 6;
    let packed = vops.next().is_some();
    Some((if kind == 2 { Picture::B } else { Picture::Anchor }, packed))
}

/// The type of the picture of an MPEG-1/2 packet.
pub fn mpeg2_picture(data: &[u8]) -> Option<Picture> {
    let at = start_codes(data, |code| code == 0).next()?;
    let bytes = data.get(at..at + 2)?;
    // temporal_reference (10 bits), picture_coding_type (3 bits).
    let kind = (bytes[1] >> 3) & 7;
    Some(if kind == 3 { Picture::B } else { Picture::Anchor })
}

/// The MPEG-4 Part 2 headers (visual object sequence, object and object layer) in front of the
/// first VOP of a keyframe: the DecoderSpecificInfo of `esds` and Matroska's CodecPrivate.
pub fn mpeg4_headers(data: &[u8]) -> Option<Vec<u8>> {
    let vop = start_codes(data, |code| code == 0xB6).next()? - 4;
    let first = start_codes(data, |code| code == 0xB0 || code <= 0x2F).next()? - 4;
    (first < vop).then(|| data[first..vop].to_vec())
}

/// What a VP9 keyframe says about its colour: profile, bit depth, `vpcC` chroma subsampling,
/// full range and the H.273 matrix of its colour space.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Vp9Color {
    pub profile: u8,
    pub bit_depth: u8,
    pub chroma_subsampling: u8,
    pub full_range: bool,
    pub matrix: u8,
}

/// Reads the uncompressed header of a VP9 keyframe (the first frame of a superframe).
pub fn vp9_color(data: &[u8]) -> Option<Vp9Color> {
    let mut bits = Reader { data, at: 0 };
    if bits.take(2)? != 2 {
        return None;
    }
    let low = bits.take(1)?;
    let profile = (bits.take(1)? << 1 | low) as u8;
    if profile == 3 {
        bits.take(1)?;
    }
    if bits.take(1)? == 1 {
        // show_existing_frame: no header follows.
        return None;
    }
    let keyframe = bits.take(1)? == 0;
    bits.take(2)?; // show_frame, error_resilient_mode
    if !keyframe || bits.take(24)? != 0x49_83_42 {
        return None;
    }
    let bit_depth = if profile >= 2 { if bits.take(1)? == 1 { 12 } else { 10 } } else { 8 };
    let space = bits.take(3)?;
    let (full_range, subsampling) = if space != 7 {
        let full = bits.take(1)? == 1;
        let subsampling = if profile == 1 || profile == 3 { (bits.take(1)?, bits.take(1)?) } else { (1, 1) };
        (full, subsampling)
    } else {
        (true, (0, 0))
    };
    let chroma_subsampling = match subsampling {
        (1, 1) => 0,
        (1, 0) => 2,
        _ => 3,
    };
    let matrix = match space {
        1 | 3 => 6,
        2 => 1,
        4 => 7,
        5 => 9,
        7 => 0,
        _ => 2,
    };
    Some(Vp9Color { profile, bit_depth, chroma_subsampling, full_range, matrix })
}

/// The VP9 level for a picture size and frame rate (the luma picture and sample rate limits of
/// the VP9 levels table).
pub fn vp9_level(width: u32, height: u32, fps: f64) -> u8 {
    const LEVELS: [(u8, f64, f64); 14] = [
        (10, 36_864.0, 829_440.0),
        (11, 73_728.0, 2_764_800.0),
        (20, 122_880.0, 4_608_000.0),
        (21, 245_760.0, 9_216_000.0),
        (30, 552_960.0, 20_736_000.0),
        (31, 983_040.0, 36_864_000.0),
        (40, 2_228_224.0, 83_558_400.0),
        (41, 2_228_224.0, 160_432_128.0),
        (50, 8_912_896.0, 311_951_360.0),
        (51, 8_912_896.0, 588_251_136.0),
        (52, 8_912_896.0, 1_176_502_272.0),
        (60, 35_651_584.0, 1_176_502_272.0),
        (61, 35_651_584.0, 2_353_004_544.0),
        (62, 35_651_584.0, 4_706_009_088.0),
    ];
    let picture = f64::from(width) * f64::from(height);
    let rate = picture * fps.max(1.0);
    LEVELS.iter().find(|(_, size, samples)| picture <= *size && rate <= *samples).map_or(62, |(level, ..)| *level)
}

/// The `avcC` high-profile extension: chroma format and bit depths, no SPS extensions.
pub fn avcc_extension(profile: u8, chroma_format: u32, bit_depth: u32) -> Vec<u8> {
    if !matches!(profile, 100 | 110 | 122 | 144 | 244) {
        return Vec::new();
    }
    let depth = bit_depth.saturating_sub(8).min(7) as u8;
    vec![0xFC | (chroma_format.min(3) as u8), 0xF8 | depth, 0xF8 | depth, 0]
}

struct Reader<'a> {
    data: &'a [u8],
    at: usize,
}

impl Reader<'_> {
    fn take(&mut self, count: usize) -> Option<u32> {
        let mut value = 0;
        for _ in 0..count {
            let byte = *self.data.get(self.at / 8)?;
            value = value << 1 | u32::from(byte >> (7 - self.at % 8) & 1);
            self.at += 1;
        }
        Some(value)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_picture_types() {
        // A VOP start code followed by a B VOP (coding type 2), then a second VOP: packed.
        let packed = [0, 0, 1, 0xB6, 0x80, 0x11, 0, 0, 1, 0xB6, 0x40];
        assert_eq!(mpeg4_vop(&packed), Some((Picture::B, true)));
        assert_eq!(mpeg4_vop(&[0, 0, 1, 0xB6, 0x40, 0x22]), Some((Picture::Anchor, false)));
        assert_eq!(mpeg4_vop(&[1, 2, 3]), None);
        let headers = [0, 0, 1, 0xB0, 1, 0, 0, 1, 0x20, 9, 0, 0, 1, 0xB6, 0];
        assert_eq!(mpeg4_headers(&headers).as_deref(), Some(&headers[..10]));
        // Picture header: temporal reference 1, coding type 3 (B).
        assert_eq!(mpeg2_picture(&[0, 0, 1, 0, 0, 0x58, 0]), Some(Picture::B));
        assert_eq!(mpeg2_picture(&[0, 0, 1, 0xB3, 0, 0, 1, 0, 0, 0x08, 0]), Some(Picture::Anchor));
    }

    #[test]
    fn reads_the_colour_of_a_vp9_keyframe() {
        // Profile 0 keyframe, BT.709 colour space, studio range.
        let frame = [0b1000_0010, 0x49, 0x83, 0x42, 0b0100_0000];
        assert_eq!(vp9_color(&frame), Some(Vp9Color { profile: 0, bit_depth: 8, chroma_subsampling: 0, full_range: false, matrix: 1 }));
        // Profile 2 (low bit 0, high bit 1), 10-bit, BT.2020.
        let frame = [0b1001_0010, 0x49, 0x83, 0x42, 0b0101_0000];
        assert_eq!(vp9_color(&frame).map(|color| (color.profile, color.bit_depth, color.matrix)), Some((2, 10, 9)));
        // An inter frame has no colour configuration.
        assert_eq!(vp9_color(&[0b1000_0110, 0, 0]), None);
        assert_eq!(vp9_level(1920, 1080, 24.0), 40);
        assert_eq!(vp9_level(320, 180, 24.0), 11);
    }
}
