//! Decoded video: frames with their planes and colour description, the decoders that make
//! them from [`Packet`]s, and the chain that picks a decoder per track and falls back to the
//! next one when a decoder refuses a stream or fails in the middle of it.
//!
//! - [`VideoFrame`]: planar YUV (8 to 16 bits, 4:2:0/4:2:2/4:4:4), NV12, P010 or RGBA, with
//!   strides, shared buffers, presentation time and [`ColorInfo`].
//! - [`VideoDecoder`]: packets in, frames out in display order.
//! - [`Backend`] and [`Factory`]: where decoders come from. Hardware backends register in
//!   [`default_factories`]; [`Chain`] tries them in order.
//! - [`Player`]: frame-accurate random access to the video track of a file.
//! - [`convert`]: frames to RGBA (preview) and NV12 (encoding).
use crate::media::demux::{Packet, Track};
use anyhow::Result;
use std::sync::Arc;

pub mod chain;
pub mod color;
pub mod convert;
#[cfg(windows)]
pub(crate) mod d3d;
mod guard;
#[cfg(windows)]
mod mf;
pub(crate) mod nal;
#[cfg(windows)]
pub(crate) mod nvdec;
pub mod player;
mod software;

pub use chain::{Backend, Chain, Factory, default_factories, factories, hardware_allowed, set_hardware};
pub use color::{ChromaLocation, ColorInfo, Matrix, Primaries, Transfer};
pub use player::Player;

/// How the stored picture is turned to stand upright: rows and columns swapped, then the
/// columns or the rows in reverse.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Turn {
    pub transpose: bool,
    pub flip_x: bool,
    pub flip_y: bool,
}

impl Turn {
    /// `quarters` quarter turns clockwise.
    pub fn clockwise(quarters: u32) -> Self {
        let quarters = quarters % 4;
        Self { transpose: quarters % 2 == 1, flip_x: matches!(quarters, 1 | 2), flip_y: matches!(quarters, 2 | 3) }
    }

    pub fn is_none(self) -> bool {
        self == Self::default()
    }

    /// The size of a turned picture.
    pub fn size<T>(self, (width, height): (T, T)) -> (T, T) {
        if self.transpose { (height, width) } else { (width, height) }
    }
}

/// The size with square pixels of a picture whose pixels are `aspect` wide to high. The rows
/// stay, so that the picture is scaled once on the way to a file, and the width is even, as
/// encoders want it. Shapes within half a percent of square come from rounded sizes and count
/// as square, like absurd ones.
pub fn square_size((width, height): (u32, u32), aspect: Option<(u32, u32)>) -> (u32, u32) {
    let Some((across, down)) = aspect.filter(|(across, down)| *across > 0 && *down > 0) else { return (width, height) };
    let near = across.abs_diff(down) <= down / 200;
    let shown = (u64::from(width) * u64::from(across) + u64::from(down)) / (2 * u64::from(down)) * 2;
    if near || !(2..=16_384).contains(&shown) { (width, height) } else { (shown as u32, height) }
}

/// Chroma subsampling of planar YUV.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Chroma {
    C420,
    C422,
    C444,
}

impl Chroma {
    /// Horizontal and vertical shifts from luma to chroma sizes.
    pub fn shifts(self) -> (u32, u32) {
        match self {
            Chroma::C420 => (1, 1),
            Chroma::C422 => (1, 0),
            Chroma::C444 => (0, 0),
        }
    }
}

/// How the samples of a frame are laid out.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PixelFormat {
    /// Three planes Y, Cb, Cr with `bits` significant bits per sample: [`Samples::U8`] for
    /// 8 bits, [`Samples::U16`] (low bits) for more, or for 8 bits kept in 16-bit words.
    Yuv { chroma: Chroma, bits: u8 },
    /// 8-bit 4:2:0: a Y plane and an interleaved CbCr plane.
    Nv12,
    /// 10-bit 4:2:0 in the high bits of 16-bit words: a Y plane and an interleaved CbCr plane.
    P010,
    /// One plane of 8-bit red, green, blue, alpha.
    Rgba8,
}

impl PixelFormat {
    pub fn bit_depth(self) -> u8 {
        match self {
            PixelFormat::Yuv { bits, .. } => bits,
            PixelFormat::Nv12 | PixelFormat::Rgba8 => 8,
            PixelFormat::P010 => 10,
        }
    }
}

/// The samples of a plane (or of several planes sharing one buffer).
#[derive(Clone, Debug)]
pub enum Samples {
    U8(Arc<Vec<u8>>),
    U16(Arc<Vec<u16>>),
}

impl Samples {
    pub fn len(&self) -> usize {
        match self {
            Samples::U8(data) => data.len(),
            Samples::U16(data) => data.len(),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Sample `index` as a number.
    #[inline]
    pub fn get(&self, index: usize) -> u16 {
        match self {
            Samples::U8(data) => u16::from(data[index]),
            Samples::U16(data) => data[index],
        }
    }
}

/// One plane: `height` rows of `width` samples, row `y` starting at `offset + y × stride`
/// (in samples, not bytes). Interleaved planes (NV12 CbCr, RGBA) count each component.
#[derive(Clone, Debug)]
pub struct Plane {
    pub samples: Samples,
    pub offset: usize,
    pub stride: usize,
    /// Samples per row (components included: an NV12 chroma row of a 320-pixel frame has 320).
    pub width: usize,
    pub height: usize,
}

impl Plane {
    /// A tightly packed plane.
    pub fn packed(samples: Samples, width: usize, height: usize) -> Self {
        Self { samples, offset: 0, stride: width, width, height }
    }

    /// Whether the buffer holds every row.
    pub fn is_complete(&self) -> bool {
        self.width > 0 && self.height > 0 && self.stride >= self.width
            && (self.height - 1).checked_mul(self.stride)
                .and_then(|rows| self.offset.checked_add(rows))
                .and_then(|last| last.checked_add(self.width))
                .is_some_and(|end| end <= self.samples.len())
    }
}

/// A decoded picture.
#[derive(Clone, Debug)]
pub struct VideoFrame {
    /// Visible size in pixels.
    pub width: usize,
    pub height: usize,
    pub format: PixelFormat,
    /// Y, Cb, Cr for [`PixelFormat::Yuv`]; Y and CbCr for NV12 and P010; one for RGBA.
    pub planes: Vec<Plane>,
    /// Presentation time in seconds.
    pub pts: f64,
    /// How long it is shown, in seconds (the packet's duration, else one nominal frame).
    pub duration: f64,
    pub color: ColorInfo,
    /// The size with square pixels the picture is meant to be shown at, when it is not its own
    /// (anamorphic video). Whoever scales the frame squares it.
    pub shown: Option<(usize, usize)>,
}

impl VideoFrame {
    /// The size the picture is shown at when nothing scales it.
    pub fn shown_size(&self) -> (usize, usize) {
        self.shown.unwrap_or((self.width, self.height))
    }

    /// Whether the planes hold the frame the format and size describe.
    pub fn is_valid(&self) -> bool {
        if self.width == 0 || self.height == 0 || !self.planes.iter().all(Plane::is_complete) {
            return false;
        }
        // Converters derive the chroma extent from the picture, even when
        // a decoder reports a smaller (but otherwise complete) plane.
        let luma = |plane: &Plane| plane.width >= self.width && plane.height >= self.height;
        match (self.format, self.planes.as_slice()) {
            (PixelFormat::Rgba8, [rgba]) => rgba.width / 4 >= self.width && rgba.height >= self.height,
            (PixelFormat::Nv12 | PixelFormat::P010, [y, uv]) => {
                luma(y) && uv.width / 2 >= self.width.div_ceil(2) && uv.height >= self.height.div_ceil(2)
            }
            (PixelFormat::Yuv { chroma, .. }, [y, u, v]) => {
                let (sx, sy) = chroma.shifts();
                let (width, height) = (self.width.div_ceil(1 << sx), self.height.div_ceil(1 << sy));
                luma(y) && u.width >= width && v.width >= width && u.height >= height && v.height >= height
            }
            _ => false,
        }
    }

    /// When the next frame takes over.
    pub fn end(&self) -> f64 {
        self.pts + self.duration
    }

    /// Whether this frame is the one shown at `time`.
    pub fn covers(&self, time: f64) -> bool {
        self.pts <= time + 1e-6 && time + 1e-6 < self.end()
    }
}

/// Turns the packets of one track into frames.
///
/// Packets go in in decoding order (as the demuxer reads them); frames come out of
/// [`VideoDecoder::receive`] in display order with the presentation times of their packets.
/// Errors are for the packet given (or one before, for decoders that work ahead); the caller
/// may keep feeding or give up on the decoder.
pub trait VideoDecoder: Send {
    /// What decodes, for messages (`software H.264`, `Media Foundation HEVC`…).
    fn name(&self) -> String;
    fn decode(&mut self, packet: &Packet) -> Result<()>;
    /// End of stream: hand out every frame still held.
    fn flush(&mut self) -> Result<()>;
    /// The next frame in display order, if one is ready.
    fn receive(&mut self) -> Option<VideoFrame>;
    /// Forgets every frame and reference before a seek. The next packet is a keyframe.
    fn reset_for_seek(&mut self);
}

/// Worker threads a software decoder may use: enough for 1080p in real time, few enough
/// that the reference frames of every thread fit in memory.
#[cfg_attr(not(any(feature = "sw-h264", feature = "sw-hevc", feature = "sw-av1", feature = "sw-vp9", feature = "sw-mpeg4")), allow(dead_code))]
pub(crate) fn decoder_threads(width: u32, height: u32) -> usize {
    let cores = std::thread::available_parallelism().map_or(1, usize::from);
    let limit = if u64::from(width) * u64::from(height) > 2_500_000 { 6 } else { 8 };
    cores.clamp(1, limit)
}

/// Opens the in-app software decoder for a track, if this build has one for its codec.
pub fn software_decoder(track: &Track) -> Result<Box<dyn VideoDecoder>> {
    software::open(track)
}

/// Whether this build decodes the codec of `track` in software.
pub fn has_software_decoder(track: &Track) -> bool {
    software::supports(&track.codec)
}

/// A 4:2:0 picture read back from a graphics card: 8-bit NV12 or 10-bit P010 (the high bits
/// of 16-bit words), rows packed, chroma interleaved.
#[cfg(windows)]
pub(crate) enum Surface {
    Nv12(Vec<u8>, Vec<u8>),
    P010(Vec<u16>, Vec<u16>),
}

#[cfg(windows)]
impl Surface {
    /// The frame's format and planes.
    pub(crate) fn planes(self, width: usize, height: usize) -> (PixelFormat, Vec<Plane>) {
        let (chroma_width, chroma_height) = (width.div_ceil(2), height.div_ceil(2));
        match self {
            Surface::Nv12(luma, chroma) => {
                (PixelFormat::Nv12, vec![Plane::packed(Samples::U8(Arc::new(luma)), width, height), Plane::packed(Samples::U8(Arc::new(chroma)), chroma_width * 2, chroma_height)])
            }
            Surface::P010(luma, chroma) => {
                let plane = |samples: Vec<u16>, width, height| Plane::packed(Samples::U16(Arc::new(samples)), width, height);
                (PixelFormat::P010, vec![plane(luma, width, height), plane(chroma, chroma_width * 2, chroma_height)])
            }
        }
    }
}

/// What decodes video on the graphics card here: the NVIDIA card's name with the codecs and
/// depths its decoder takes (and their largest sizes), and the Direct3D 11 adapter Windows'
/// decoders use. For diagnostics.
pub fn hardware_decoders() -> Vec<String> {
    let mut found = Vec::new();
    #[cfg(windows)]
    {
        match nvdec::capabilities() {
            Ok((card, codecs)) => {
                let list: Vec<String> = codecs.iter().map(|(codec, bits, width, height)| format!("{codec} {bits}-bit up to {width}×{height}")).collect();
                found.push(format!("NVDEC on {card}: {}", list.join(", ")));
            }
            Err(error) => found.push(format!("NVDEC: {error:#}")),
        }
        match d3d::Device::new() {
            Ok(device) => found.push(format!("Direct3D 11 video on {}", device.adapter)),
            Err(error) => found.push(format!("Direct3D 11 video: {error:#}")),
        }
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pictures_are_shown_with_square_pixels() {
        assert_eq!(square_size((320, 180), None), (320, 180));
        assert_eq!(square_size((720, 576), Some((64, 45))), (1024, 576));
        assert_eq!(square_size((720, 480), Some((32, 27))), (854, 480));
        assert_eq!(square_size((1440, 1080), Some((4, 3))), (1920, 1080));
        // Rounding, nonsense and overflow leave the picture as it is.
        for aspect in [(1, 1), (1001, 1000), (0, 1), (1, 0), (u32::MAX, 1), (1, u32::MAX)] {
            assert_eq!(square_size((1920, 1080), Some(aspect)), (1920, 1080), "{aspect:?}");
        }
    }

    #[test]
    fn four_quarter_turns_make_a_whole_one() {
        assert!(Turn::clockwise(0).is_none() && Turn::clockwise(4).is_none());
        assert_eq!(Turn::clockwise(1), Turn { transpose: true, flip_x: true, flip_y: false });
        assert_eq!(Turn::clockwise(2), Turn { transpose: false, flip_x: true, flip_y: true });
        assert_eq!(Turn::clockwise(3), Turn { transpose: true, flip_x: false, flip_y: true });
        assert_eq!((Turn::clockwise(1).size((16, 9)), Turn::clockwise(2).size((16, 9))), ((9, 16), (16, 9)));
    }
}
