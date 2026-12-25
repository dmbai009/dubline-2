//! Frames to RGBA (the preview texture) and to BT.709 studio-range NV12 (the H.264 encoder),
//! scaled on the way: a triangle filter as wide as the scale factor, so downscaling averages
//! instead of skipping. The source matrix, range and chroma siting are honoured; HDR (PQ,
//! HLG) is tone mapped to SDR BT.709 (see [`Decoding`] and [`Tone`], which the GPU preview
//! follows too). Rows are split across threads.
use super::color::{self, ColorInfo, Decoding, Tone};
use super::{Chroma, ChromaLocation, Matrix, PixelFormat, Plane, Samples, Turn, VideoFrame};
use std::sync::Arc;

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
    let color = frame.color.guess(frame.width, frame.height);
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

/// The picture of `frame` turned upright.
pub fn turned(frame: &VideoFrame, turn: Turn) -> VideoFrame {
    // 4:2:2 has chroma for every row and every other column, so half the rows would lack it
    // after a quarter turn: they take the chroma of the row above.
    let doubled = turn.transpose && matches!(frame.format, PixelFormat::Yuv { chroma: Chroma::C422, .. });
    let planes = frame
        .planes
        .iter()
        .enumerate()
        .map(|(index, plane)| {
            let step = match frame.format {
                PixelFormat::Yuv { .. } => 1,
                PixelFormat::Nv12 | PixelFormat::P010 => index + 1,
                PixelFormat::Rgba8 => 4,
            };
            let repeat = if doubled && index > 0 { frame.width.div_ceil(plane.width.max(1)) } else { 1 };
            let (width, height) = turn.size((plane.width / step, plane.height));
            let height = if repeat > 1 { frame.width } else { height };
            let samples = match &plane.samples {
                Samples::U8(data) => Samples::U8(Arc::new(turned_samples(data, plane, step, repeat, turn, width, height))),
                Samples::U16(data) => Samples::U16(Arc::new(turned_samples(data, plane, step, repeat, turn, width, height))),
            };
            Plane::packed(samples, width * step, height)
        })
        .collect();
    let (width, height) = turn.size((frame.width, frame.height));
    // The stored size tells the colours of an untagged video. Turned chroma no longer sits left
    // of its luma; between the two is within a quarter of a sample of every place it may be.
    let color = ColorInfo { chroma_location: ChromaLocation::Center, ..frame.color.guess(frame.width, frame.height) };
    let format = match frame.format {
        PixelFormat::Yuv { bits, .. } if doubled => PixelFormat::Yuv { chroma: Chroma::C444, bits },
        format => format,
    };
    VideoFrame { width, height, format, planes, color, shown: frame.shown.map(|shown| turn.size(shown)), ..*frame }
}

/// The samples of `plane` (`step` to a pixel) turned into `width`×`height` packed pixels, each
/// column of the source making `repeat` rows.
fn turned_samples<T: Copy + Default + Send + Sync>(data: &[T], plane: &Plane, step: usize, repeat: usize, turn: Turn, width: usize, height: usize) -> Vec<T> {
    // Reading down whole columns of a large picture misses the cache on every sample: a few
    // rows are made at once instead.
    const BLOCK: usize = 32;
    let mut out = vec![T::default(); width * height * step];
    let stride = width * step;
    let (last_x, last_y) = ((plane.width / step).saturating_sub(1), plane.height.saturating_sub(1));
    rows(height, 1, &mut out, stride, |first, band| {
        for (block, lines) in band.chunks_mut(BLOCK * stride).enumerate() {
            for x in 0..width {
                let across = if turn.flip_x { width - 1 - x } else { x };
                for (offset, line) in lines.chunks_exact_mut(stride).enumerate() {
                    let y = first + block * BLOCK + offset;
                    let down = if turn.flip_y { height - 1 - y } else { y };
                    let (from_x, from_y) = if turn.transpose { (down / repeat, across) } else { (across, down) };
                    let at = plane.offset + from_y.min(last_y) * plane.stride + from_x.min(last_x) * step;
                    line[x * step..(x + 1) * step].copy_from_slice(&data[at..at + step]);
                }
            }
        }
    });
    out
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

/// Splits `out` into bands of whole rows (`rows` rows of `stride` values, in groups of `unit`)
/// and fills them on several threads: `fill(first row, band)`.
fn rows<T: Send>(rows: usize, unit: usize, out: &mut [T], stride: usize, fill: impl Fn(usize, &mut [T]) + Sync) {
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
    columns: [Taps; 2],
    lines: [Taps; 2],
    decoding: Decoding,
    tone: Option<(Tone, &'static ToneTables)>,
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
        let decoding = Decoding::new(frame.format, frame.color.guess(frame.width, frame.height));
        let (siting_x, siting_y) = decoding.siting;
        let columns = [Taps::new(frame.width, width, 0.0), Taps::new(chroma_width, width, siting_x)];
        let lines = [Taps::new(frame.height, height, 0.0), Taps::new(chroma_height, height, siting_y)];
        let access = match frame.format {
            PixelFormat::Rgba8 => [(0, 4, 0), (0, 4, 1), (0, 4, 2)],
            // Identity matrix (VP9 and AV1 sRGB): the planes are G, B, R.
            PixelFormat::Yuv { .. } if decoding.rgb => [(2, 1, 0), (0, 1, 0), (1, 1, 0)],
            PixelFormat::Yuv { .. } => [(0, 1, 0), (1, 1, 0), (2, 1, 0)],
            PixelFormat::Nv12 | PixelFormat::P010 => [(0, 1, 0), (1, 2, 0), (1, 2, 1)],
        };
        let tone = decoding.tone.map(|tone| (tone, ToneTables::get(tone.hlg)));
        Self { access, columns, lines, decoding, tone }
    }

    /// Fills `row` with the resampled components of output row `y`.
    fn row(&self, frame: &VideoFrame, y: usize, row: &mut Row) {
        let rgb = self.decoding.rgb;
        for component in 0..3 {
            let (plane_index, step, position) = self.access[component];
            let plane = &frame.planes[plane_index];
            let kind = usize::from(component > 0 && !rgb);
            let (lines, columns) = (&self.lines[kind], &self.columns[kind]);
            let (offset, scale) = if component == 0 || rgb { self.decoding.luma } else { self.decoding.chroma };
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
        let rgb = self.decoding.matrix(y, u, v);
        match &self.tone {
            Some((tone, tables)) => tables.apply(*tone, rgb),
            None => rgb,
        }
    }
}

/// [`Tone::apply`] through tables: per-channel light, the tone curve's gain and the display
/// gamma, interpolated.
struct ToneTables {
    hlg: bool,
    /// Signal 0–1 → light in cd/m² (PQ) or scene light 0–1 (HLG).
    linear: Vec<f32>,
    /// √(brightest light ÷ `range`) → the tone curve's gain, relative to SDR white.
    gain: Vec<f32>,
    range: f32,
    /// √(light relative to SDR white, 0–1) → gamma-encoded.
    encode: Vec<f32>,
    gamut: [[f32; 3]; 3],
}

const LUT: usize = 8192;

impl ToneTables {
    /// The tables of PQ or HLG, made once.
    fn get(hlg: bool) -> &'static Self {
        static TABLES: std::sync::OnceLock<[ToneTables; 2]> = std::sync::OnceLock::new();
        &TABLES.get_or_init(|| [Self::new(false), Self::new(true)])[usize::from(hlg)]
    }

    fn new(hlg: bool) -> Self {
        let position = |index: usize| index as f64 / LUT as f64;
        let linear = (0..=LUT).map(|index| if hlg { color::hlg_to_scene(position(index)) } else { color::pq_to_nits(position(index)) } as f32).collect();
        let range = if hlg { color::HDR_PEAK } else { 10_000.0 };
        let gain = (0..=LUT)
            .map(|index| {
                let light = position(index).powi(2) * range;
                (if light > 0.0 { color::tone_curve(light) / light } else { 1.0 } / color::SDR_WHITE) as f32
            })
            .collect();
        let encode = (0..=LUT).map(|index| position(index).powi(2).powf(1.0 / color::DISPLAY_GAMMA) as f32).collect();
        let gamut = color::BT2020_TO_BT709.map(|row| row.map(|value| value as f32));
        Self { hlg, linear, gain, range: range as f32, encode, gamut }
    }

    fn lookup(table: &[f32], value: f32) -> f32 {
        let position = value.clamp(0.0, 1.0) * LUT as f32;
        let index = (position as usize).min(LUT - 1);
        let fraction = position - index as f32;
        table[index] + (table[index + 1] - table[index]) * fraction
    }

    fn apply(&self, tone: Tone, rgb: [f32; 3]) -> [f32; 3] {
        let mut light = rgb.map(|value| Self::lookup(&self.linear, value));
        if self.hlg {
            let [r, g, b] = color::BT2020_LUMA.map(|weight| weight as f32);
            let luminance = r * light[0] + g * light[1] + b * light[2];
            let gain = color::HDR_PEAK as f32 * luminance.max(0.0).powf((color::HLG_GAMMA - 1.0) as f32);
            light = light.map(|value| value * gain);
        }
        let brightest = light[0].max(light[1]).max(light[2]);
        let gain = Self::lookup(&self.gain, (brightest / self.range).sqrt());
        light = light.map(|value| value * gain);
        if tone.gamut {
            let gamut = &self.gamut;
            light = [0, 1, 2].map(|row| gamut[row][0] * light[0] + gamut[row][1] * light[1] + gamut[row][2] * light[2]);
        }
        light.map(|value| Self::lookup(&self.encode, value.clamp(0.0, 1.0).sqrt()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
            shown: None,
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
    fn a_turned_picture_shows_the_same_pixels_elsewhere() {
        let (width, height) = (6, 4);
        // Every pixel its own colour, in full chroma so that each keeps it.
        let rgba: Vec<u8> = (0..width * height).flat_map(|index| [(index * 10) as u8, 200 - (index * 5) as u8, (index * 3) as u8, 255]).collect();
        let upright = VideoFrame {
            width,
            height,
            format: PixelFormat::Rgba8,
            planes: vec![Plane::packed(Samples::U8(Arc::new(rgba.clone())), width * 4, height)],
            pts: 1.0,
            duration: 0.04,
            color: ColorInfo::default(),
            shown: Some((12, 4)),
        };
        for transpose in [false, true] {
            for (flip_x, flip_y) in [(false, false), (true, false), (false, true), (true, true)] {
                let turn = Turn { transpose, flip_x, flip_y };
                let frame = turned(&upright, turn);
                assert_eq!(((frame.width, frame.height), frame.shown), (turn.size((width, height)), Some(turn.size((12, 4)))));
                assert!(frame.is_valid());
                let shown = to_rgba(&frame, frame.width, frame.height);
                for y in 0..height {
                    for x in 0..width {
                        let (mut to_x, mut to_y) = turn.size((x, y));
                        if flip_x {
                            to_x = frame.width - 1 - to_x;
                        }
                        if flip_y {
                            to_y = frame.height - 1 - to_y;
                        }
                        let (from, to) = ((y * width + x) * 4, (to_y * frame.width + to_x) * 4);
                        assert_eq!(shown[to..to + 4], rgba[from..from + 4], "{turn:?}: pixel {x}, {y}");
                    }
                }
            }
        }
    }

    #[test]
    fn every_format_keeps_its_colours_when_turned() {
        let bt709 = ColorInfo::from_codes(1, 1, 1, Some(false));
        // The left half red, the right half blue, in odd sizes.
        let (width, height) = (35usize, 21usize);
        for (chroma, bits) in [(Chroma::C420, 8), (Chroma::C422, 8), (Chroma::C444, 8), (Chroma::C420, 10), (Chroma::C422, 10)] {
            let (sx, sy) = chroma.shifts();
            let plane = |left: u16, right: u16, w: usize, h: usize| {
                let values: Vec<u16> = (0..w * h).map(|index| if index % w < w / 2 { left } else { right } << (bits - 8)).collect();
                Plane::packed(if bits > 8 { Samples::U16(Arc::new(values)) } else { Samples::U8(Arc::new(values.iter().map(|value| *value as u8).collect())) }, w, h)
            };
            let (cw, ch) = (width.div_ceil(1 << sx), height.div_ceil(1 << sy));
            let planes = vec![plane(63, 32, width, height), plane(102, 240, cw, ch), plane(240, 118, cw, ch)];
            let frame = VideoFrame { width, height, format: PixelFormat::Yuv { chroma, bits }, planes, pts: 0.0, duration: 0.04, color: bt709, shown: None };
            let shown = turned(&frame, Turn::clockwise(1));
            assert_eq!((shown.width, shown.height), (height, width));
            assert!(shown.is_valid());
            let rgba = to_rgba(&shown, height, width);
            let at = |x: usize, y: usize| <[u8; 3]>::try_from(&rgba[(y * height + x) * 4..][..3]).unwrap();
            for x in [0, 10, 20] {
                let (above, below) = (at(x, 4), at(x, 30));
                assert!(above[0] > 245 && above[2] < 10 && below[2] > 245 && below[0] < 10, "{chroma:?} {bits} bits: {above:?} {below:?}");
            }
        }
        // Untagged SD stays SD, though the turned picture is higher.
        let tall = turned(&yuv(720, 480, 8, 100, 90, 160, ColorInfo::default()), Turn::clockwise(1));
        assert_eq!((tall.height, tall.color.matrix), (720, Matrix::Bt601));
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
