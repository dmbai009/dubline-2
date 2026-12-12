//! RGBA to NV12 (BT.709, studio range) with nearest-neighbour scaling, for
//! sources the video processor cannot scale. Integer math, index maps built
//! once per size and rows split across threads.
use super::Frame;

/// Converts frames of one size to NV12 of another.
pub struct Converter {
    width: usize,
    height: usize,
    /// Source byte offsets of each output column and source row of each output row.
    columns: Vec<usize>,
    rows: Vec<usize>,
    source: (usize, usize),
}

// BT.709 studio-range coefficients scaled by 256, each chroma row summing to
// zero so greys stay neutral (0.183 0.614 0.062 / -0.101
// -0.339 0.439 / 0.439 -0.399 -0.040).
const Y: [i32; 3] = [47, 157, 16];
const U: [i32; 3] = [-26, -86, 112];
const V: [i32; 3] = [112, -102, -10];

impl Converter {
    pub fn new(width: usize, height: usize) -> Self {
        Self { width, height, columns: Vec::new(), rows: Vec::new(), source: (0, 0) }
    }

    /// Writes `frame` as NV12 of the converter's size into `out`
    /// (`width * height * 3 / 2` bytes).
    pub fn convert(&mut self, frame: &Frame, out: &mut [u8]) {
        let (width, height) = (self.width, self.height);
        assert!(width % 2 == 0 && height % 2 == 0 && out.len() >= width * height * 3 / 2);
        if self.source != (frame.width, frame.height) {
            self.source = (frame.width, frame.height);
            self.columns = (0..width).map(|x| x * frame.width / width * 4).collect();
            self.rows = (0..height).map(|y| y * frame.height / height).collect();
        }
        let (luma, chroma) = out[..width * height * 3 / 2].split_at_mut(width * height);
        let threads = std::thread::available_parallelism().map_or(1, usize::from).clamp(1, 8);
        // Bands of whole row pairs, so each thread owns its luma and chroma lines.
        let pairs = height / 2;
        let band = pairs.div_ceil(threads).max(1);
        let this = &*self;
        std::thread::scope(|scope| {
            for ((index, luma), chroma) in luma.chunks_mut(band * 2 * width).enumerate().zip(chroma.chunks_mut(band * width)) {
                scope.spawn(move || this.band(frame, index * band, luma, chroma));
            }
        });
    }

    fn band(&self, frame: &Frame, first_pair: usize, luma: &mut [u8], chroma: &mut [u8]) {
        let width = self.width;
        let source_row = |y: usize| {
            let start = self.rows[y] * frame.width * 4;
            &frame.rgba[start..start + frame.width * 4]
        };
        for (pair, uv) in chroma.chunks_exact_mut(width).enumerate() {
            let y = (first_pair + pair) * 2;
            let (top, bottom) = (source_row(y), source_row(y + 1));
            let lines = &mut luma[pair * 2 * width..(pair * 2 + 2) * width];
            let (upper, lower) = lines.split_at_mut(width);
            for x in (0..width).step_by(2) {
                let mut sum = [0i32; 3];
                for (line, out) in [(top, &mut *upper), (bottom, &mut *lower)] {
                    for dx in 0..2 {
                        let at = self.columns[x + dx];
                        let rgb = [i32::from(line[at]), i32::from(line[at + 1]), i32::from(line[at + 2])];
                        out[x + dx] = (16 + ((Y[0] * rgb[0] + Y[1] * rgb[1] + Y[2] * rgb[2] + 128) >> 8)) as u8;
                        for channel in 0..3 {
                            sum[channel] += rgb[channel];
                        }
                    }
                }
                let chroma = |k: [i32; 3]| (128 + ((k[0] * sum[0] + k[1] * sum[1] + k[2] * sum[2] + 512) >> 10)).clamp(0, 255) as u8;
                uv[x] = chroma(U);
                uv[x + 1] = chroma(V);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The former floating-point conversion, as the reference.
    fn reference(frame: &Frame, width: usize, height: usize) -> Vec<u8> {
        let mut bytes = vec![0; width * height * 3 / 2];
        let pixel = |x: usize, y: usize| {
            let p = (y * frame.height / height * frame.width + x * frame.width / width) * 4;
            [frame.rgba[p] as f32, frame.rgba[p + 1] as f32, frame.rgba[p + 2] as f32]
        };
        let (luma, chroma) = bytes.split_at_mut(width * height);
        for y in 0..height {
            for x in 0..width {
                let [r, g, b] = pixel(x, y);
                luma[y * width + x] = (16.0 + 0.183 * r + 0.614 * g + 0.062 * b).round() as u8;
                if x % 2 == 0 && y % 2 == 0 {
                    let (mut u, mut v) = (0.0, 0.0);
                    for [r, g, b] in [pixel(x, y), pixel(x + 1, y), pixel(x, y + 1), pixel(x + 1, y + 1)] {
                        u += -0.101 * r - 0.339 * g + 0.439 * b;
                        v += 0.439 * r - 0.399 * g - 0.040 * b;
                    }
                    chroma[y / 2 * width + x] = (128.0 + u * 0.25).round() as u8;
                    chroma[y / 2 * width + x + 1] = (128.0 + v * 0.25).round() as u8;
                }
            }
        }
        bytes
    }

    #[test]
    fn matches_the_floating_point_conversion() {
        let (sw, sh) = (322, 182);
        let rgba: Vec<u8> = (0..sw * sh * 4).map(|i| ((i * 37 + i / 7) % 256) as u8).collect();
        let frame = Frame { width: sw, height: sh, rgba: rgba.into() };
        for (width, height) in [(322, 182), (160, 90), (640, 360), (2, 2)] {
            let mut out = vec![0; width * height * 3 / 2];
            let mut converter = Converter::new(width, height);
            converter.convert(&frame, &mut out);
            let expected = reference(&frame, width, height);
            let worst = out.iter().zip(&expected).map(|(a, b)| (i16::from(*a) - i16::from(*b)).abs()).max().unwrap();
            assert!(worst <= 1, "{width}x{height}: off by {worst}");
            // A second frame reuses the index maps.
            converter.convert(&frame, &mut out);
        }
    }

    #[test]
    fn keeps_primary_colours() {
        let colours = [[255u8, 0, 0], [0, 255, 0], [0, 0, 255], [255, 255, 255], [0, 0, 0]];
        for [r, g, b] in colours {
            let frame = Frame { width: 4, height: 4, rgba: [r, g, b, 255].repeat(16).into() };
            let mut out = vec![0; 24];
            Converter::new(4, 4).convert(&frame, &mut out);
            // Studio range: Y in 16..=235, U and V in 16..=240.
            let y = out[0];
            assert!((16..=235).contains(&y), "{r} {g} {b}: Y {y}");
            assert!((16..=240).contains(&out[16]) && (16..=240).contains(&out[17]));
            if [r, g, b] == [255, 255, 255] {
                assert_eq!((y, out[16], out[17]), (235, 128, 128));
            }
            if [r, g, b] == [0, 0, 0] {
                assert_eq!((y, out[16], out[17]), (16, 128, 128));
            }
        }
    }
}
