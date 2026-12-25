//! Colour description of video (ITU-T H.273 code points, as H.264/HEVC VUI, AV1, VP9,
//! Matroska and MP4 `colr` carry them), and the arithmetic that turns samples into the
//! colours of an SDR BT.709 screen. [`Decoding`] and the transfer functions here are the one
//! definition both the CPU conversion ([`super::convert`]) and the GPU shader of the preview
//! ([`crate::display`]) follow.
use super::{Chroma, PixelFormat};

/// The YCbCr ↔ RGB matrix.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Matrix {
    /// Identity: the planes are G, B, R.
    Rgb,
    Bt709,
    /// BT.601 (BT.470 BG and SMPTE 170M share it).
    Bt601,
    Fcc,
    Smpte240,
    YCgCo,
    Bt2020Ncl,
    Bt2020Cl,
    #[default]
    Unspecified,
}

/// The colour primaries.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Primaries {
    Bt709,
    /// BT.470 M.
    Bt470M,
    /// BT.601 625 lines (BT.470 BG).
    Bt601Pal,
    /// BT.601 525 lines (SMPTE 170M and 240M).
    Bt601Ntsc,
    Film,
    Bt2020,
    Xyz,
    DciP3,
    DisplayP3,
    #[default]
    Unspecified,
}

/// The transfer characteristics.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Transfer {
    /// The gamma curves of SDR video (BT.709, BT.601, BT.2020 10/12-bit, sRGB, gamma 2.2/2.8).
    Sdr,
    Linear,
    /// SMPTE ST 2084 (HDR10, Dolby Vision).
    Pq,
    /// ARIB STD-B67 hybrid log-gamma.
    Hlg,
    #[default]
    Unspecified,
}

/// Where chroma samples sit relative to luma (H.273 chroma_sample_loc_type).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum ChromaLocation {
    /// MPEG-2 and H.264 4:2:0 (type 0).
    Left,
    /// MPEG-1, JPEG (type 1).
    Center,
    /// BT.2020 / DCI (type 2).
    TopLeft,
    #[default]
    Unspecified,
}

/// How to turn the samples of a frame into colours.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct ColorInfo {
    pub matrix: Matrix,
    pub primaries: Primaries,
    pub transfer: Transfer,
    /// Full-range (0–255) samples rather than studio range (16–235); `None` when unsaid.
    pub full_range: Option<bool>,
    pub chroma_location: ChromaLocation,
}

impl ColorInfo {
    /// From H.273 code points (2 = unspecified).
    pub fn from_codes(primaries: u8, transfer: u8, matrix: u8, full_range: Option<bool>) -> Self {
        let matrix = match matrix {
            0 => Matrix::Rgb,
            1 => Matrix::Bt709,
            4 => Matrix::Fcc,
            5 | 6 => Matrix::Bt601,
            7 => Matrix::Smpte240,
            8 => Matrix::YCgCo,
            9 => Matrix::Bt2020Ncl,
            10 => Matrix::Bt2020Cl,
            _ => Matrix::Unspecified,
        };
        let primaries = match primaries {
            1 => Primaries::Bt709,
            4 => Primaries::Bt470M,
            5 => Primaries::Bt601Pal,
            6 | 7 => Primaries::Bt601Ntsc,
            8 => Primaries::Film,
            9 => Primaries::Bt2020,
            10 => Primaries::Xyz,
            11 => Primaries::DciP3,
            12 => Primaries::DisplayP3,
            _ => Primaries::Unspecified,
        };
        let transfer = match transfer {
            1 | 4 | 5 | 6 | 7 | 13 | 14 | 15 => Transfer::Sdr,
            8 => Transfer::Linear,
            16 => Transfer::Pq,
            18 => Transfer::Hlg,
            _ => Transfer::Unspecified,
        };
        Self { matrix, primaries, transfer, full_range, chroma_location: ChromaLocation::Unspecified }
    }

    /// With every unspecified field taken from `fallback` (the bitstream first, then the
    /// container).
    pub fn or(self, fallback: ColorInfo) -> ColorInfo {
        ColorInfo {
            matrix: if self.matrix == Matrix::Unspecified { fallback.matrix } else { self.matrix },
            primaries: if self.primaries == Primaries::Unspecified { fallback.primaries } else { self.primaries },
            transfer: if self.transfer == Transfer::Unspecified { fallback.transfer } else { self.transfer },
            full_range: self.full_range.or(fallback.full_range),
            chroma_location: if self.chroma_location == ChromaLocation::Unspecified { fallback.chroma_location } else { self.chroma_location },
        }
    }

    /// What players assume for a picture of this size when nothing is said: BT.601 up to
    /// PAL height, BT.709 above and for wide pictures (films cropped to less than that
    /// height), studio range, SDR.
    pub fn guess(self, width: usize, height: usize) -> ColorInfo {
        let sd = width < 1280 && height <= 576;
        let matrix = match (self.matrix, self.primaries) {
            (Matrix::Unspecified, Primaries::Bt2020) => Matrix::Bt2020Ncl,
            (Matrix::Unspecified, _) if sd => Matrix::Bt601,
            (Matrix::Unspecified, _) => Matrix::Bt709,
            (matrix, _) => matrix,
        };
        let primaries = match (self.primaries, matrix) {
            (Primaries::Unspecified, Matrix::Bt2020Ncl | Matrix::Bt2020Cl) => Primaries::Bt2020,
            (Primaries::Unspecified, Matrix::Bt601) => Primaries::Bt601Ntsc,
            (Primaries::Unspecified, _) => Primaries::Bt709,
            (primaries, _) => primaries,
        };
        ColorInfo {
            matrix,
            primaries,
            transfer: if self.transfer == Transfer::Unspecified { Transfer::Sdr } else { self.transfer },
            full_range: Some(self.full_range.unwrap_or(false)),
            chroma_location: self.chroma_location,
        }
    }

    /// High dynamic range: PQ or HLG.
    pub fn is_hdr(&self) -> bool {
        matches!(self.transfer, Transfer::Pq | Transfer::Hlg)
    }
}

/// Light of SDR white in an HDR picture (BT.2408 HDR reference white), in cd/m².
pub const SDR_WHITE: f64 = 203.0;
/// Peak an HDR picture is assumed to be mastered for when nothing says otherwise: the
/// common HDR10 mastering display, and HLG's nominal display.
pub const HDR_PEAK: f64 = 1000.0;
/// HLG system gamma for a display of [`HDR_PEAK`] (BT.2100).
pub const HLG_GAMMA: f64 = 1.2;
/// The gamma of the SDR screen tone-mapped light is encoded for (BT.1886).
pub const DISPLAY_GAMMA: f64 = 2.4;
/// BT.2020 luma weights of R, G, B (HLG's OOTF works on this luminance).
pub const BT2020_LUMA: [f64; 3] = [0.2627, 0.6780, 0.0593];
/// Linear BT.2020 RGB to linear BT.709 RGB.
pub const BT2020_TO_BT709: [[f64; 3]; 3] = [
    [1.660_491_002, -0.587_641_138, -0.072_849_864],
    [-0.124_550_475, 1.132_899_897, -0.008_349_422],
    [-0.018_150_763, -0.100_578_898, 1.118_729_661],
];

/// SMPTE ST 2084 constants m1, m2, c1, c2, c3.
pub const PQ: [f64; 5] = [0.159_301_757_812_5, 78.843_75, 0.835_937_5, 18.851_562_5, 18.687_5];
/// BT.2100 HLG constants a, b, c.
pub const HLG: [f64; 3] = [0.178_832_77, 0.284_668_92, 0.559_910_73];

/// SMPTE ST 2084 (PQ) signal 0–1 to light in cd/m².
pub fn pq_to_nits(signal: f64) -> f64 {
    let [m1, m2, c1, c2, c3] = PQ;
    let power = signal.clamp(0.0, 1.0).powf(1.0 / m2);
    10_000.0 * ((power - c1).max(0.0) / (c2 - c3 * power)).powf(1.0 / m1)
}

/// Light in cd/m² to its PQ signal 0–1.
pub fn nits_to_pq(nits: f64) -> f64 {
    let [m1, m2, c1, c2, c3] = PQ;
    let power = (nits / 10_000.0).clamp(0.0, 1.0).powf(m1);
    ((c1 + c2 * power) / (1.0 + c3 * power)).powf(m2)
}

/// HLG signal 0–1 to scene light 0–1 (the inverse OETF of BT.2100).
pub fn hlg_to_scene(signal: f64) -> f64 {
    let [a, b, c] = HLG;
    let signal = signal.clamp(0.0, 1.0);
    if signal <= 0.5 { signal * signal / 3.0 } else { (((signal - c) / a).exp() + b) / 12.0 }
}

/// The BT.2390 EETF: light of an HDR picture mastered up to [`HDR_PEAK`] to the light an SDR
/// screen whose white is [`SDR_WHITE`] shows, in cd/m². Below the knee (about 92 cd/m²)
/// light stays as it is; above, a Hermite spline in the PQ domain rolls the highlights off
/// so the mastering peak lands on white.
pub fn tone_curve(nits: f64) -> f64 {
    let [source, target, knee] = tone_knots();
    let e = (nits_to_pq(nits) / source).min(1.0);
    if e <= knee {
        return nits;
    }
    let t = (e - knee) / (1.0 - knee);
    let (t2, t3) = (t * t, t * t * t);
    let mapped = (2.0 * t3 - 3.0 * t2 + 1.0) * knee + (t3 - 2.0 * t2 + t) * (1.0 - knee) + (-2.0 * t3 + 3.0 * t2) * target;
    pq_to_nits(mapped * source)
}

/// The knots of [`tone_curve`]: the PQ signal of [`HDR_PEAK`], SDR white relative to it, and
/// where the roll-off starts (relative too).
pub fn tone_knots() -> [f64; 3] {
    let source = nits_to_pq(HDR_PEAK);
    let target = nits_to_pq(SDR_WHITE) / source;
    [source, target, 1.5 * target - 0.5]
}

/// Everything needed to turn the samples of one frame into gamma-encoded BT.709 R′G′B′.
///
/// A sample `s` of a plane becomes `(s − offset) × scale`: luma (or R′, G′, B′) 0–1, chroma
/// −0.5–0.5. Y′CbCr then gives R′G′B′ through `matrix`; HDR goes on through [`Tone`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Decoding {
    /// The planes hold R′G′B′ (identity matrix, RGBA): no matrix, full range.
    pub rgb: bool,
    /// `(offset, scale)` of luma samples (and of R′G′B′ samples).
    pub luma: (f32, f32),
    pub chroma: (f32, f32),
    /// Cr → R′, Cb → G′, Cr → G′, Cb → B′: R′ = Y′ + m₀Cr, G′ = Y′ − m₁Cb − m₂Cr, B′ = Y′ + m₃Cb.
    pub matrix: [f32; 4],
    /// Cb → R′ and Cr → B′, which only YCgCo has: R′ += c₀Cb, B′ += c₁Cr.
    pub cross: [f32; 2],
    /// How far chroma sits from where centred chroma would, in chroma samples (x, y): a
    /// quarter sample right for left-sited (co-sited) 4:2:x, a quarter down for top-sited 4:2:0.
    pub siting: (f64, f64),
    /// HDR to SDR.
    pub tone: Option<Tone>,
}

/// HDR to SDR: linear light from PQ or HLG, the BT.2390 [`tone_curve`] on the brightest
/// component (which keeps hues), BT.2020 to BT.709 primaries, BT.1886 gamma.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Tone {
    pub hlg: bool,
    /// From BT.2020 primaries to BT.709 ones.
    pub gamut: bool,
}

impl Tone {
    /// Gamma-encoded BT.709 R′G′B′ 0–1 of HDR R′G′B′ (exact; the CPU uses tables of this).
    pub fn apply(&self, rgb: [f64; 3]) -> [f64; 3] {
        let light = self.light(rgb);
        let brightest = light[0].max(light[1]).max(light[2]);
        let gain = if brightest > 0.0 { tone_curve(brightest) / brightest / SDR_WHITE } else { 0.0 };
        self.finish(light.map(|value| value * gain))
    }

    /// Display light in cd/m² of HDR R′G′B′.
    pub fn light(&self, rgb: [f64; 3]) -> [f64; 3] {
        if self.hlg {
            let scene = rgb.map(hlg_to_scene);
            let luminance = BT2020_LUMA[0] * scene[0] + BT2020_LUMA[1] * scene[1] + BT2020_LUMA[2] * scene[2];
            let gain = HDR_PEAK * luminance.max(0.0).powf(HLG_GAMMA - 1.0);
            scene.map(|value| value * gain)
        } else {
            rgb.map(pq_to_nits)
        }
    }

    /// Light relative to SDR white (tone-mapped) to gamma-encoded BT.709.
    pub fn finish(&self, light: [f64; 3]) -> [f64; 3] {
        let light = if self.gamut { [0, 1, 2].map(|row| BT2020_TO_BT709[row][0] * light[0] + BT2020_TO_BT709[row][1] * light[1] + BT2020_TO_BT709[row][2] * light[2]) } else { light };
        light.map(|value| value.clamp(0.0, 1.0).powf(1.0 / DISPLAY_GAMMA))
    }
}

impl Decoding {
    /// How to decode `format` described by `color` (already [guessed](ColorInfo::guess)).
    pub fn new(format: PixelFormat, color: ColorInfo) -> Self {
        let (shift_x, shift_y) = match format {
            PixelFormat::Yuv { chroma, .. } => chroma.shifts(),
            PixelFormat::Nv12 | PixelFormat::P010 => (1, 1),
            PixelFormat::Rgba8 => (0, 0),
        };
        let rgb = format == PixelFormat::Rgba8 || (matches!(format, PixelFormat::Yuv { chroma: Chroma::C444, .. }) && color.matrix == Matrix::Rgb);
        let bits = format.bit_depth();
        // P010 keeps 10 bits in the high bits of 16 (sample = code × 64); planar formats keep
        // them in the low bits. `unit` is the sample step of one 8-bit code.
        let (top, unit) = if format == PixelFormat::P010 {
            (1023.0 * 64.0, 256.0)
        } else {
            (((1u32 << bits.min(16)) - 1).max(1) as f32, (1u32 << bits.clamp(8, 16) - 8) as f32)
        };
        let (luma, chroma) = if color.full_range == Some(true) || rgb {
            ((0.0, 1.0 / top), (128.0 * unit, 1.0 / top))
        } else {
            ((16.0 * unit, 1.0 / (219.0 * unit)), (128.0 * unit, 1.0 / (224.0 * unit)))
        };
        let (kr, kb) = match color.matrix {
            Matrix::Bt601 => (0.299, 0.114),
            Matrix::Fcc => (0.30, 0.11),
            Matrix::Smpte240 => (0.212, 0.087),
            Matrix::Bt2020Ncl | Matrix::Bt2020Cl => (0.2627, 0.0593),
            _ => (0.2126, 0.0722),
        };
        let kg = 1.0 - kr - kb;
        let (matrix, cross) = if color.matrix == Matrix::YCgCo {
            // Cb holds Cg and Cr holds Co: R′ = Y′ − Cg + Co, G′ = Y′ + Cg, B′ = Y′ − Cg − Co.
            ([1.0, -1.0, 0.0, -1.0], [-1.0, -1.0])
        } else {
            ([2.0 * (1.0 - kr), 2.0 * kb * (1.0 - kb) / kg, 2.0 * kr * (1.0 - kr) / kg, 2.0 * (1.0 - kb)], [0.0, 0.0])
        };
        // Left-sited chroma (MPEG-2, H.264, HEVC, the default) sits on even luma columns, a
        // quarter chroma sample left of centred chroma (JPEG, MPEG-1); top-left 4:2:0 (BT.2020
        // UHD) also sits on even rows.
        let left = matches!(color.chroma_location, ChromaLocation::Left | ChromaLocation::TopLeft | ChromaLocation::Unspecified);
        let siting = (
            if shift_x == 1 && left { 0.25 } else { 0.0 },
            if shift_y == 1 && color.chroma_location == ChromaLocation::TopLeft { 0.25 } else { 0.0 },
        );
        let tone = color.is_hdr().then(|| Tone { hlg: color.transfer == Transfer::Hlg, gamut: color.primaries == Primaries::Bt2020 });
        Self { rgb, luma, chroma, matrix, cross, siting, tone }
    }

    /// Gamma-encoded R′G′B′ (SDR, not clamped) of normalised Y′, Cb, Cr.
    #[inline]
    pub fn matrix(&self, y: f32, u: f32, v: f32) -> [f32; 3] {
        if self.rgb {
            return [y, u, v];
        }
        let [rv, gu, gv, bu] = self.matrix;
        let [ru, bv] = self.cross;
        [y + ru * u + rv * v, y - gu * u - gv * v, y + bu * u + bv * v]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_code_points_and_fills_the_gaps() {
        let hdr = ColorInfo::from_codes(9, 16, 9, Some(false));
        assert_eq!((hdr.primaries, hdr.transfer, hdr.matrix), (Primaries::Bt2020, Transfer::Pq, Matrix::Bt2020Ncl));
        assert!(hdr.is_hdr());
        let unsaid = ColorInfo::from_codes(2, 2, 2, None);
        assert_eq!(unsaid, ColorInfo::default());
        let container = ColorInfo::from_codes(1, 1, 1, Some(true));
        assert_eq!(unsaid.or(container).matrix, Matrix::Bt709);
        assert_eq!(unsaid.guess(640, 480).matrix, Matrix::Bt601);
        assert_eq!(unsaid.guess(1920, 1080).matrix, Matrix::Bt709);
        assert_eq!(unsaid.guess(1920, 1080).full_range, Some(false));
        assert_eq!(ColorInfo { primaries: Primaries::Bt2020, ..unsaid }.guess(3840, 2160).matrix, Matrix::Bt2020Ncl);
    }

    #[test]
    fn untagged_pictures_are_sd_up_to_pal_height() {
        let guess = |height| ColorInfo::default().guess(720, height);
        assert_eq!((guess(576).matrix, guess(576).primaries), (Matrix::Bt601, Primaries::Bt601Ntsc));
        assert_eq!((guess(577).matrix, guess(577).primaries), (Matrix::Bt709, Primaries::Bt709));
        // Cropping leaves a wide film lower than that.
        assert_eq!(ColorInfo::default().guess(1280, 536).matrix, Matrix::Bt709);
        assert_eq!(ColorInfo::default().guess(1279, 536).matrix, Matrix::Bt601);
        assert_eq!((guess(1).transfer, guess(1).full_range), (Transfer::Sdr, Some(false)));
        // What the file says stays, whatever the size.
        let tagged = ColorInfo { matrix: Matrix::Bt709, full_range: Some(true), transfer: Transfer::Hlg, ..ColorInfo::default() };
        let guessed = tagged.guess(640, 480);
        assert_eq!((guessed.matrix, guessed.full_range, guessed.transfer), (Matrix::Bt709, Some(true), Transfer::Hlg));
        // A BT.2020 matrix alone means BT.2020 primaries.
        assert_eq!(ColorInfo { matrix: Matrix::Bt2020Ncl, ..ColorInfo::default() }.guess(640, 480).primaries, Primaries::Bt2020);
    }

    #[test]
    fn each_field_comes_from_the_bitstream_first_and_the_container_second() {
        let container = ColorInfo { matrix: Matrix::Bt709, primaries: Primaries::Bt709, transfer: Transfer::Sdr, full_range: Some(true), chroma_location: ChromaLocation::Center };
        let unsaid = ColorInfo::default();
        assert_eq!(unsaid.or(container), container);
        assert_eq!(container.or(unsaid), container);
        let stream = ColorInfo { matrix: Matrix::Bt2020Ncl, primaries: Primaries::Bt2020, transfer: Transfer::Pq, full_range: Some(false), chroma_location: ChromaLocation::TopLeft };
        assert_eq!(stream.or(container), stream);
        // One field said by the bitstream leaves the others to the container.
        assert_eq!(ColorInfo { matrix: stream.matrix, ..unsaid }.or(container), ColorInfo { matrix: stream.matrix, ..container });
        assert_eq!(ColorInfo { primaries: stream.primaries, ..unsaid }.or(container), ColorInfo { primaries: stream.primaries, ..container });
        assert_eq!(ColorInfo { transfer: stream.transfer, ..unsaid }.or(container), ColorInfo { transfer: stream.transfer, ..container });
        assert_eq!(ColorInfo { full_range: stream.full_range, ..unsaid }.or(container), ColorInfo { full_range: stream.full_range, ..container });
        assert_eq!(ColorInfo { chroma_location: stream.chroma_location, ..unsaid }.or(container), ColorInfo { chroma_location: stream.chroma_location, ..container });
    }
}
