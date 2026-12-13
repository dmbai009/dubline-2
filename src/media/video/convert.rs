//! Frames to RGBA (the preview texture) and to BT.709 studio-range NV12 (the H.264 encoder),
//! scaled on the way: a triangle filter as wide as the scale factor, so downscaling averages
//! instead of skipping. The source matrix and range are honoured; HDR (PQ, HLG) is tone
//! mapped to SDR BT.709. Rows are split across threads.
use super::{Chroma, ColorInfo, Matrix, PixelFormat, Primaries, Samples, Transfer, VideoFrame};

/// Converts `frame` to `width`×`height` RGBA (opaque).
pub fn to_rgba(frame: &VideoFrame, width: usize, height: usize) -> Vec<u8> {
    let mut out = vec![0u8; width * height * 4];
    let prepared = Prepared::new(frame, width, height);
    rows(height, 1, &mut out, width * 4, |first, band| {
        let mut row = Row::new(width);
        for (offset, line) in band.chunks_exact_mut(width * 4).enumerate() {
            prepared.row(frame, first + offset, &mut row);
            for (x, pixel) in line.chunks_exact_mut(4).enumerate() {
                let [r, g, b] = prepared.rgb(row.y[x], row.u[x], row.v[x]);
                pixel.copy_from_slice(&[byte(r), byte(g), byte(b), 255]);
            }
        }
    });
    out
}

/// Writes `frame` as BT.709 studio-range NV12 of `width`×`height` (both even) into `out`
/// (`width × height × 3 / 2` bytes).
pub fn to_nv12(frame: &VideoFrame, width: usize, height: usize, out: &mut [u8]) {
    assert!(width % 2 == 0 && height % 2 == 0 && out.len() >= width * height * 3 / 2);
    if copy_nv12(frame, width, height, out) {
        return;
    }
    let prepared = Prepared::new(frame, width, height);
    let (luma, chroma) = out[..width * height * 3 / 2].split_at_mut(width * height);
    // Bands of row pairs: each pair makes one chroma row.
    let threads = threads(height / 2);
    let pairs = (height / 2).div_ceil(threads).max(1);
    std::thread::scope(|scope| {
        for (band, (luma, chroma)) in luma.chunks_mut(pairs * 2 * width).zip(chroma.chunks_mut(pairs * width)).enumerate() {
            let prepared = &prepared;
            scope.spawn(move || {
                let (mut top, mut bottom) = (Row::new(width), Row::new(width));
                for (pair, uv) in chroma.chunks_exact_mut(width).enumerate() {
                    let y = (band * pairs + pair) * 2;
                    prepared.row(frame, y, &mut top);
                    prepared.row(frame, y + 1, &mut bottom);
                    let lines = &mut luma[pair * 2 * width..(pair * 2 + 2) * width];
                    let (upper, lower) = lines.split_at_mut(width);
                    for x in (0..width).step_by(2) {
                        let mut sum = [0.0f32; 3];
                        for (row, line) in [(&top, &mut *upper), (&bottom, &mut *lower)] {
                            for dx in 0..2 {
                                let rgb = prepared.rgb(row.y[x + dx], row.u[x + dx], row.v[x + dx]);
                                line[x + dx] = studio(16.0 + 219.0 * (0.2126 * rgb[0] + 0.7152 * rgb[1] + 0.0722 * rgb[2]));
                                for channel in 0..3 {
                                    sum[channel] += rgb[channel].clamp(0.0, 1.0);
                                }
                            }
                        }
                        let [r, g, b] = sum.map(|value| value * 0.25);
                        uv[x] = studio(128.0 + 224.0 * (-0.114_572 * r - 0.385_428 * g + 0.5 * b));
                        uv[x + 1] = studio(128.0 + 224.0 * (0.5 * r - 0.454_153 * g - 0.045_847 * b));
                    }
                }
            });
        }
    });
}

/// Copies 8-bit BT.709 studio-range 4:2:0 of the same size as it is.
fn copy_nv12(frame: &VideoFrame, width: usize, height: usize, out: &mut [u8]) -> bool {
    let color = frame.color.guess(frame.height);
    if (frame.width, frame.height) != (width, height) || color.matrix != Matrix::Bt709 || color.full_range == Some(true) || color.is_hdr() {
        return false;
    }
    let (luma, chroma) = out[..width * height * 3 / 2].split_at_mut(width * height);
    match (frame.format, &frame.planes[..]) {
        (PixelFormat::Nv12, [y, uv]) => {
            let (Samples::U8(y_data), Samples::U8(uv_data)) = (&y.samples, &uv.samples) else { return false };
            for (row, line) in luma.chunks_exact_mut(width).enumerate() {
                line.copy_from_slice(&y_data[y.offset + row * y.stride..][..width]);
            }
            for (row, line) in chroma.chunks_exact_mut(width).enumerate() {
                line.copy_from_slice(&uv_data[uv.offset + row * uv.stride..][..width]);
            }
            true
        }
        (PixelFormat::Yuv { chroma: Chroma::C420, bits: 8 }, [y, u, v]) => {
            let (Samples::U8(y_data), Samples::U8(u_data), Samples::U8(v_data)) = (&y.samples, &u.samples, &v.samples) else { return false };
            for (row, line) in luma.chunks_exact_mut(width).enumerate() {
                line.copy_from_slice(&y_data[y.offset + row * y.stride..][..width]);
            }
            for (row, line) in chroma.chunks_exact_mut(width).enumerate() {
                let (u_row, v_row) = (&u_data[u.offset + row * u.stride..], &v_data[v.offset + row * v.stride..]);
                for (x, pair) in line.chunks_exact_mut(2).enumerate() {
                    pair[0] = u_row[x];
                    pair[1] = v_row[x];
                }
            }
            true
        }
        _ => false,
    }
}

fn byte(value: f32) -> u8 {
    (value * 255.0 + 0.5).clamp(0.0, 255.0) as u8
}

fn studio(value: f32) -> u8 {
    (value + 0.5).clamp(16.0, 240.0) as u8
}

fn threads(rows: usize) -> usize {
    std::thread::available_parallelism().map_or(1, usize::from).clamp(1, 8).min(rows.max(1))
}

/// Splits `out` into bands of whole rows (`rows` rows of `stride` bytes, in groups of `unit`)
/// and fills them on several threads: `fill(first row, band)`.
fn rows(rows: usize, unit: usize, out: &mut [u8], stride: usize, fill: impl Fn(usize, &mut [u8]) + Sync) {
    let threads = threads(rows / unit.max(1));
    let band = (rows.div_ceil(threads)).div_ceil(unit) * unit;
    std::thread::scope(|scope| {
        for (index, chunk) in out.chunks_mut(band.max(1) * stride).enumerate() {
            let fill = &fill;
            scope.spawn(move || fill(index * band, chunk));
        }
    });
}

/// One output row of normalised samples: luma 0–1, chroma −0.5–0.5 (or R, G, B for RGBA).
struct Row {
    y: Vec<f32>,
    u: Vec<f32>,
    v: Vec<f32>,
    scratch: [Vec<f32>; 3],
}

impl Row {
    fn new(width: usize) -> Self {
        Self { y: vec![0.0; width], u: vec![0.0; width], v: vec![0.0; width], scratch: Default::default() }
    }
}

/// Resampling taps of each output position: `(first source index, weights)`.
struct Taps {
    first: Vec<usize>,
    weights: Vec<Vec<f32>>,
}

impl Taps {
    /// Maps `outputs` positions onto `inputs` (sample centres aligned), averaging over the
    /// scale factor when shrinking.
    fn new(inputs: usize, outputs: usize, offset: f64) -> Self {
        let scale = inputs as f64 / outputs.max(1) as f64;
        let radius = scale.max(1.0);
        let mut first = Vec::with_capacity(outputs);
        let mut weights = Vec::with_capacity(outputs);
        for out in 0..outputs {
            let centre = (out as f64 + 0.5) * scale - 0.5 + offset;
            let start = (centre - radius).ceil().max(0.0) as usize;
            let end = ((centre + radius).floor() as isize).clamp(0, inputs as isize - 1) as usize;
            let start = start.min(end);
            let mut taps: Vec<f32> = (start..=end).map(|index| (1.0 - (index as f64 - centre).abs() / radius).max(0.0) as f32).collect();
            let total: f32 = taps.iter().sum();
            if total <= 0.0 {
                let nearest = centre.round().clamp(0.0, inputs as f64 - 1.0) as usize;
                first.push(nearest);
                weights.push(vec![1.0]);
                continue;
            }
            for tap in &mut taps {
                *tap /= total;
            }
            first.push(start);
            weights.push(taps);
        }
        Self { first, weights }
    }
}

/// How to read and convert one frame at one output size.
struct Prepared {
    /// Per plane component (Y, Cb, Cr or R, G, B): which plane, interleave step and position.
    access: [(usize, usize, usize); 3],
    rgb: bool,
    columns: [Taps; 2],
    lines: [Taps; 2],
    /// Sample value → normalised: `(value − offset) × scale`, luma and chroma.
    luma: (f32, f32),
    chroma: (f32, f32),
    matrix: [f32; 4],
    tone: Option<ToneMap>,
}

impl Prepared {
    fn new(frame: &VideoFrame, width: usize, height: usize) -> Self {
        let (shift_x, shift_y) = match frame.format {
            PixelFormat::Yuv { chroma, .. } => chroma.shifts(),
            PixelFormat::Nv12 | PixelFormat::P010 => (1, 1),
            PixelFormat::Rgba8 => (0, 0),
        };
        let chroma_width = (frame.width + (1 << shift_x) - 1) >> shift_x;
        let chroma_height = (frame.height + (1 << shift_y) - 1) >> shift_y;
        let color = frame.color.guess(frame.height);
        // Left-sited chroma (MPEG-2, H.264, HEVC 4:2:0) sits on even luma columns, a quarter
        // chroma sample left of where centred chroma (JPEG, MPEG-1) would be.
        let left = shift_x == 1 && matches!(color.chroma_location, super::ChromaLocation::Left | super::ChromaLocation::TopLeft | super::ChromaLocation::Unspecified);
        let columns = [Taps::new(frame.width, width, 0.0), Taps::new(chroma_width, width, if left { 0.25 } else { 0.0 })];
        let lines = [Taps::new(frame.height, height, 0.0), Taps::new(chroma_height, height, 0.0)];
        let bits = frame.format.bit_depth();
        let (access, rgb) = match frame.format {
            // Identity matrix (VP9 and AV1 sRGB): the planes are G, B, R.
            PixelFormat::Yuv { chroma: Chroma::C444, .. } if color.matrix == Matrix::Rgb => ([(2, 1, 0), (0, 1, 0), (1, 1, 0)], true),
            PixelFormat::Yuv { .. } => ([(0, 1, 0), (1, 1, 0), (2, 1, 0)], false),
            PixelFormat::Nv12 | PixelFormat::P010 => ([(0, 1, 0), (1, 2, 0), (1, 2, 1)], false),
            PixelFormat::Rgba8 => ([(0, 4, 0), (0, 4, 1), (0, 4, 2)], true),
        };
        // P010 keeps 10 bits in the high bits.
        let top = if frame.format == PixelFormat::P010 { 65_535.0 } else { f32::from((1u32 << bits) as u16 - 1).max(1.0) };
        let unit = if frame.format == PixelFormat::P010 { 64.0 } else { f32::from(1u16 << (bits - 8)) };
        let full = color.full_range == Some(true) || rgb;
        let (luma, chroma) = if full {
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
        let matrix = [2.0 * (1.0 - kr), 2.0 * kb * (1.0 - kb) / kg, 2.0 * kr * (1.0 - kr) / kg, 2.0 * (1.0 - kb)];
        let tone = color.is_hdr().then(|| ToneMap::new(color));
        Self { access, rgb, columns, lines, luma, chroma, matrix, tone }
    }

    /// Fills `row` with the resampled components of output row `y`.
    fn row(&self, frame: &VideoFrame, y: usize, row: &mut Row) {
        for component in 0..3 {
            let (plane_index, step, position) = self.access[component];
            let plane = &frame.planes[plane_index];
            let kind = usize::from(component > 0 && !self.rgb);
            let (lines, columns) = (&self.lines[kind], &self.columns[kind]);
            let (offset, scale) = if component == 0 || self.rgb { self.luma } else { self.chroma };
            let source_width = (plane.width / step).max(1);
            // Vertical pass into a source-wide line, then horizontal taps.
            let scratch = &mut row.scratch[component];
            scratch.clear();
            scratch.resize(source_width, 0.0);
            let first = lines.first[y];
            for (tap, weight) in lines.weights[y].iter().enumerate() {
                let line = (first + tap).min(plane.height.saturating_sub(1));
                let start = plane.offset + line * plane.stride + position;
                match &plane.samples {
                    Samples::U8(data) => {
                        for (x, value) in scratch.iter_mut().enumerate() {
                            *value += weight * f32::from(data[start + x * step]);
                        }
                    }
                    Samples::U16(data) => {
                        for (x, value) in scratch.iter_mut().enumerate() {
                            *value += weight * f32::from(data[start + x * step]);
                        }
                    }
                }
            }
            let target = match component {
                0 => &mut row.y,
                1 => &mut row.u,
                _ => &mut row.v,
            };
            for (x, value) in target.iter_mut().enumerate() {
                let start = columns.first[x];
                let mut sum = 0.0;
                for (tap, weight) in columns.weights[x].iter().enumerate() {
                    sum += weight * scratch[(start + tap).min(source_width - 1)];
                }
                *value = (sum - offset) * scale;
            }
        }
    }

    /// Gamma-encoded BT.709 R′G′B′ (0–1) of normalised Y, Cb, Cr.
    #[inline]
    fn rgb(&self, y: f32, u: f32, v: f32) -> [f32; 3] {
        if self.rgb {
            return [y, u, v];
        }
        let [rv, gu, gv, bu] = self.matrix;
        let rgb = [y + rv * v, y - gu * u - gv * v, y + bu * u];
        match &self.tone {
            Some(tone) => tone.apply(rgb),
            None => rgb,
        }
    }
}

/// HDR to SDR: linear light from PQ or HLG, BT.2020 to BT.709 primaries, a soft shoulder
/// above SDR white (203 cd/m²), gamma 2.4.
struct ToneMap {
    /// Encoded value → linear light relative to SDR white.
    linear: Vec<f32>,
    /// Linear 0–1 → gamma-encoded.
    encode: Vec<f32>,
    gamut: Option<[[f32; 3]; 3]>,
    /// Peak brightness relative to SDR white.
    peak: f32,
    hlg: bool,
}

const LUT: usize = 4096;
/// Where the tone curve starts to bend, relative to SDR white.
const KNEE: f32 = 0.8;
const WHITE: f64 = 203.0;

impl ToneMap {
    fn new(color: ColorInfo) -> Self {
        let hlg = color.transfer == Transfer::Hlg;
        let linear = (0..=LUT)
            .map(|index| {
                let value = index as f64 / LUT as f64;
                let nits = if hlg {
                    // HLG inverse OETF, scene light 0–1 (the OOTF is applied per pixel).
                    let (a, b, c) = (0.178_832_77, 0.284_668_92, 0.559_910_73);
                    if value <= 0.5 { value * value / 3.0 } else { (((value - c) / a).exp() + b) / 12.0 }
                } else {
                    let (m1, m2, c1, c2, c3) = (0.159_301_76, 78.843_75, 0.835_937_5, 18.851_562_5, 18.6875);
                    let power = value.powf(1.0 / m2);
                    10_000.0 * ((power - c1).max(0.0) / (c2 - c3 * power)).powf(1.0 / m1) / WHITE
                };
                nits as f32
            })
            .collect();
        let encode = (0..=LUT).map(|index| (index as f64 / LUT as f64).powf(1.0 / 2.4) as f32).collect();
        let gamut = (color.primaries == Primaries::Bt2020).then_some([
            [1.660_491, -0.587_641_1, -0.072_849_9],
            [-0.124_550_5, 1.132_899_9, -0.008_349_4],
            [-0.018_150_8, -0.100_578_9, 1.118_729_7],
        ]);
        // Mastering displays of both reach about 1000 cd/m².
        Self { linear, encode, gamut, peak: (1000.0 / WHITE) as f32, hlg }
    }

    fn lookup(table: &[f32], value: f32) -> f32 {
        let position = value.clamp(0.0, 1.0) * LUT as f32;
        let index = (position as usize).min(LUT - 1);
        let fraction = position - index as f32;
        table[index] + (table[index + 1] - table[index]) * fraction
    }

    fn apply(&self, rgb: [f32; 3]) -> [f32; 3] {
        let mut light = rgb.map(|value| Self::lookup(&self.linear, value));
        if self.hlg {
            // OOTF for a 1000 cd/m² display: system gamma 1.2.
            let luminance = (0.2627 * light[0] + 0.6780 * light[1] + 0.0593 * light[2]).max(1e-6);
            let gain = 1000.0 / WHITE as f32 * luminance.powf(0.2);
            light = light.map(|value| value * gain);
        }
        if let Some(gamut) = &self.gamut {
            light = [0, 1, 2].map(|row| gamut[row][0] * light[0] + gamut[row][1] * light[1] + gamut[row][2] * light[2]);
        }
        // Below the knee light stays as it is; above, a Reinhard shoulder brings the peak
        // down to white. Scaling every channel by the brightest one keeps hues.
        let brightest = light[0].max(light[1]).max(light[2]);
        if brightest > KNEE {
            let span = 1.0 - KNEE;
            let over = (brightest - KNEE) / span;
            let peak = ((self.peak - KNEE) / span).max(1.0);
            let mapped = KNEE + span * over * (1.0 + over / (peak * peak)) / (1.0 + over);
            let gain = mapped / brightest;
            light = light.map(|value| value * gain);
        }
        light.map(|value| Self::lookup(&self.encode, value.max(0.0)))
    }
}

#[cfg(test)]
mod tests {
    use super::super::{Plane, Samples};
    use super::*;
    use std::sync::Arc;

    fn yuv(width: usize, height: usize, bits: u8, y: u16, u: u16, v: u16, color: ColorInfo) -> VideoFrame {
        let (cw, ch) = (width.div_ceil(2), height.div_ceil(2));
        let plane = |value: u16, w: usize, h: usize| {
            let samples = if bits > 8 { Samples::U16(Arc::new(vec![value; w * h])) } else { Samples::U8(Arc::new(vec![value as u8; w * h])) };
            Plane::packed(samples, w, h)
        };
        VideoFrame {
            width,
            height,
            format: PixelFormat::Yuv { chroma: Chroma::C420, bits },
            planes: vec![plane(y, width, height), plane(u, cw, ch), plane(v, cw, ch)],
            pts: 0.0,
            duration: 0.04,
            color,
        }
    }

    #[test]
    fn converts_studio_range_to_rgba() {
        let bt709 = ColorInfo::from_codes(1, 1, 1, Some(false));
        let white = to_rgba(&yuv(8, 8, 8, 235, 128, 128, bt709), 8, 8);
        assert!(white.chunks(4).all(|pixel| pixel == [255, 255, 255, 255]));
        let black = to_rgba(&yuv(8, 8, 10, 64, 512, 512, bt709), 4, 4);
        assert!(black.chunks(4).all(|pixel| pixel == [0, 0, 0, 255]));
        // BT.709 red: Y 63, Cb 102, Cr 240.
        let red = to_rgba(&yuv(8, 8, 8, 63, 102, 240, bt709), 8, 8);
        assert!(red[0] > 250 && red[1] < 5 && red[2] < 5, "{:?}", &red[..4]);
    }

    #[test]
    fn writes_nv12_and_copies_matching_frames() {
        let bt709 = ColorInfo::from_codes(1, 1, 1, Some(false));
        let frame = yuv(16, 8, 8, 100, 90, 160, bt709);
        let mut out = vec![0; 16 * 8 * 3 / 2];
        to_nv12(&frame, 16, 8, &mut out);
        assert!(out[..128].iter().all(|&y| y == 100));
        assert!(out[128..].chunks(2).all(|pair| pair == [90, 160]));
        // Scaled and from 10 bits, the colour stays within a step.
        let deep = yuv(32, 16, 10, 400, 360, 640, bt709);
        let mut small = vec![0; 8 * 4 * 3 / 2];
        to_nv12(&deep, 8, 4, &mut small);
        assert!(small[..32].iter().all(|&y| (i32::from(y) - 100).abs() <= 1), "{:?}", &small[..32]);
        assert!(small[32..].chunks(2).all(|pair| (i32::from(pair[0]) - 90).abs() <= 1 && (i32::from(pair[1]) - 160).abs() <= 1), "{:?}", &small[32..]);
    }

    #[test]
    fn downscaling_averages() {
        // Alternating black and white columns become grey, not one of them.
        let width = 16;
        let luma: Vec<u8> = (0..width * 4).map(|i| if i % 2 == 0 { 16 } else { 235 }).collect();
        let mut frame = yuv(width, 4, 8, 0, 128, 128, ColorInfo::from_codes(1, 1, 1, Some(false)));
        frame.planes[0] = Plane::packed(Samples::U8(Arc::new(luma)), width, 4);
        let rgba = to_rgba(&frame, 4, 2);
        assert!(rgba.chunks(4).all(|pixel| (100..156).contains(&pixel[0])), "{:?}", rgba);
    }

    #[test]
    fn tone_maps_hdr() {
        let pq = ColorInfo::from_codes(9, 16, 9, Some(false));
        // PQ 0.58 (about 203 cd/m²) is SDR white, near the top but not clipped.
        let code = (64.0 + 0.58 * 876.0) as u16;
        let rgba = to_rgba(&yuv(4, 4, 10, code, 512, 512, pq), 4, 4);
        assert!((200..=250).contains(&rgba[0]), "{:?}", &rgba[..4]);
        // Black stays black.
        assert_eq!(&to_rgba(&yuv(4, 4, 10, 64, 512, 512, pq), 4, 4)[..3], &[0, 0, 0]);
    }
}
