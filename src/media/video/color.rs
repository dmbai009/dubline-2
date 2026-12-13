//! Colour description of video (ITU-T H.273 code points, as H.264/HEVC VUI, AV1, VP9,
//! Matroska and MP4 `colr` carry them).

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

    /// What players assume for a picture of this height when nothing is said: BT.601 up to
    /// PAL height, BT.709 above, studio range, SDR.
    pub fn guess(self, height: usize) -> ColorInfo {
        let sd = height <= 576;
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
        assert_eq!(unsaid.guess(480).matrix, Matrix::Bt601);
        assert_eq!(unsaid.guess(1080).matrix, Matrix::Bt709);
        assert_eq!(unsaid.guess(1080).full_range, Some(false));
        assert_eq!(ColorInfo { primaries: Primaries::Bt2020, ..unsaid }.guess(2160).matrix, Matrix::Bt2020Ncl);
    }
}
