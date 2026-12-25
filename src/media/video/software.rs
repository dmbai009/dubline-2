//! The in-app software decoders, one Cargo feature each (`sw-h264`, `sw-hevc`, `sw-av1`,
//! `sw-vp9`, `sw-vp8`, `sw-mpeg2`, `sw-mpeg4`, `sw-mjpeg`).
//!
//! Presentation times: decoders that pass a tag through each frame get a serial keyed to the
//! packet's times ([`Keyed`]); the others hand out frames in display order, so a frame takes
//! the earliest time still waiting ([`Pending`]). That second way is also right for AVI, whose
//! times count frames in decoding order. H.264 and HEVC frames also carry their place in display
//! order, which finds their own time when pictures before them were lost. After a seek, packets presented before the keyframe
//! (open-GOP leading pictures) are left out: the decoder could not show them.
// A build without some decoders leaves helpers and branches unused.
#![cfg_attr(
    not(all(feature = "sw-h264", feature = "sw-hevc", feature = "sw-av1", feature = "sw-vp9", feature = "sw-vp8", feature = "sw-mpeg2", feature = "sw-mpeg4", feature = "sw-mjpeg")),
    allow(dead_code, unused_imports, unused_variables, unreachable_code)
)]
use super::{Chroma, ColorInfo, PixelFormat, Plane, Samples, VideoDecoder, VideoFrame, nal};
use crate::media::demux::{CodecId, Packet, Track};
use anyhow::{Result, bail};
use std::collections::{BTreeMap, VecDeque};
use std::sync::Arc;

/// Whether this build has a software decoder for `codec`.
pub fn supports(codec: &CodecId) -> bool {
    match codec {
        CodecId::H264 => cfg!(feature = "sw-h264"),
        CodecId::Hevc => cfg!(feature = "sw-hevc"),
        CodecId::Av1 => cfg!(feature = "sw-av1"),
        CodecId::Vp9 => cfg!(feature = "sw-vp9"),
        CodecId::Vp8 => cfg!(feature = "sw-vp8"),
        CodecId::Mpeg2 => cfg!(feature = "sw-mpeg2"),
        CodecId::Mpeg4 => cfg!(feature = "sw-mpeg4"),
        CodecId::Mjpeg => cfg!(feature = "sw-mjpeg"),
        _ => false,
    }
}

/// Opens the software decoder for a track.
pub fn open(track: &Track) -> Result<Box<dyn VideoDecoder>> {
    let decoder: Box<dyn VideoDecoder> = match track.codec {
        #[cfg(feature = "sw-h264")]
        CodecId::H264 => Box::new(h264::H264::new(track)?),
        #[cfg(feature = "sw-hevc")]
        CodecId::Hevc => Box::new(hevc::Hevc::new(track)?),
        #[cfg(feature = "sw-av1")]
        CodecId::Av1 => Box::new(av1::Av1::new(track)),
        #[cfg(feature = "sw-vp9")]
        CodecId::Vp9 => Box::new(vp9::Vp9::new(track)),
        #[cfg(feature = "sw-vp8")]
        CodecId::Vp8 => Box::new(vp8::Vp8::new(track)),
        #[cfg(feature = "sw-mpeg2")]
        CodecId::Mpeg2 => Box::new(mpeg2::Mpeg2::new(track)),
        #[cfg(feature = "sw-mpeg4")]
        CodecId::Mpeg4 => Box::new(mpeg4::Mpeg4::new(track)),
        #[cfg(feature = "sw-mjpeg")]
        CodecId::Mjpeg => Box::new(mjpeg::Mjpeg::new(track)),
        _ => bail!("No software decoder for {}", track.codec.tag()),
    };
    Ok(decoder)
}

/// Presentation times waiting for frames that come out in display order.
#[derive(Default)]
struct Pending {
    times: Vec<Waiting>,
    /// Counts the restarts of the picture order.
    sequence: u32,
    /// The times turned out to count pictures in decoding order.
    decode_order: bool,
}

struct Waiting {
    pts: f64,
    duration: f64,
    /// The sequence and place of the picture, when its header could be read.
    order: Option<(u32, nal::Order)>,
}

impl Pending {
    fn push(&mut self, pts: f64, duration: f64) {
        self.push_ordered(pts, duration, None);
    }

    fn push_ordered(&mut self, pts: f64, duration: f64, order: Option<nal::Order>) {
        self.sequence += u32::from(order.is_some_and(|order| order.restarts));
        self.times.push(Waiting { pts, duration, order: order.map(|order| (self.sequence, order)) });
        // A decoder that swallowed pictures leaves their times: keep the latest few.
        if self.times.len() > 64 {
            self.pop();
        }
    }

    /// The earliest waiting time.
    fn pop(&mut self) -> Option<(f64, f64)> {
        let earliest = (0..self.times.len()).min_by(|a, b| self.times[*a].pts.total_cmp(&self.times[*b].pts))?;
        let waiting = self.times.swap_remove(earliest);
        Some((waiting.pts, waiting.duration))
    }

    /// The time of the picture with this `PicOrderCnt`. Earlier times still waiting belong to
    /// pictures the decoder lost, else those would have come out before.
    fn pop_ordered(&mut self, count: i32) -> Option<(f64, f64)> {
        let own = |waiting: &&Waiting| waiting.order.is_some_and(|(_, order)| count.rem_euclid(order.modulus as i32) as u32 == order.count);
        let found = self.times.iter().filter(own).min_by(|a, b| a.pts.total_cmp(&b.pts)).and_then(|waiting| Some((waiting.pts, waiting.order?)));
        let Some((pts, (sequence, order))) = found.filter(|_| !self.decode_order) else {
            return self.pop();
        };
        let shown_later = |waiting: &Waiting| {
            waiting.order.is_some_and(|(other, place)| {
                let ahead = (place.count + order.modulus - order.count) % order.modulus;
                other > sequence || other == sequence && ahead > 0 && ahead < order.modulus / 2
            })
        };
        if self.times.iter().any(|waiting| waiting.pts < pts && shown_later(waiting)) {
            self.decode_order = true;
            return self.pop();
        }
        self.times.retain(|waiting| waiting.pts >= pts);
        self.pop()
    }

    fn clear(&mut self) {
        self.times.clear();
        self.decode_order = false;
    }
}

/// Packet times by a serial the decoder hands back with each frame.
#[derive(Default)]
struct Keyed {
    next: i64,
    times: BTreeMap<i64, (f64, f64)>,
}

impl Keyed {
    fn insert(&mut self, pts: f64, duration: f64) -> i64 {
        self.next += 1;
        self.times.insert(self.next, (pts, duration));
        while self.times.len() > 256 {
            self.times.pop_first();
        }
        self.next
    }

    fn take(&mut self, key: i64) -> Option<(f64, f64)> {
        self.times.remove(&key)
    }

    fn clear(&mut self) {
        self.times.clear();
    }
}

/// Gives up on a stream after this many failed packets in a row.
const FAILURES: usize = 24;

/// Counts failures; a decoder that only fails is refused so the chain can move on.
#[derive(Default)]
struct Health {
    failures: usize,
}

impl Health {
    fn ok(&mut self) {
        self.failures = 0;
    }

    fn fail(&mut self, what: &str, error: impl std::fmt::Display) -> Result<()> {
        self.failures += 1;
        if self.failures >= FAILURES {
            bail!("The {what} decoder fails on this video: {error}");
        }
        Ok(())
    }
}

/// What to do with a packet after a seek.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Admit {
    Feed,
    /// A leading picture shown before the keyframe: left out.
    Skip,
    /// The same with decoding-order times: its time slot goes to the frame shown before.
    SkipSlot,
}

/// Leaves out the pictures shown before the keyframe decoding started from (open-GOP leading
/// pictures, which need references from before it). With presentation times they are the
/// packets shown earlier than the keyframe; with decoding-order times (AVI) they are the
/// B-pictures right after it.
#[derive(Default)]
struct Start {
    keyframe: Option<f64>,
    leading: bool,
}

impl Start {
    fn admit(&mut self, packet: &Packet, decode_order: bool, is_b: impl FnOnce() -> bool) -> Admit {
        let Some(start) = self.keyframe else {
            self.keyframe = Some(packet.pts);
            self.leading = true;
            return Admit::Feed;
        };
        if decode_order {
            if self.leading && is_b() {
                return Admit::SkipSlot;
            }
            self.leading = false;
            return Admit::Feed;
        }
        if packet.pts + 1e-6 >= start { Admit::Feed } else { Admit::Skip }
    }

    fn reset(&mut self) {
        self.keyframe = None;
    }
}

/// The nominal frame duration of a track.
fn nominal(track: &Track) -> f64 {
    track.frame_rate.map_or(1.0 / 25.0, |fps| 1.0 / fps)
}

fn duration_or(duration: f64, nominal: f64) -> f64 {
    if duration > 0.0 { duration } else { nominal }
}

fn bytes(data: Vec<u8>) -> Samples {
    Samples::U8(Arc::new(data))
}

fn words(data: Vec<u16>) -> Samples {
    Samples::U16(Arc::new(data))
}

/// Little-endian 16-bit samples from bytes.
#[cfg_attr(not(feature = "sw-h264"), allow(dead_code))]
fn words_from_bytes(data: &[u8]) -> Samples {
    words(data.chunks_exact(2).map(|pair| u16::from_le_bytes([pair[0], pair[1]])).collect())
}

/// Grey chroma planes for monochrome pictures.
fn grey(width: usize, height: usize, bits: u8, wide: bool) -> Samples {
    let value = 1u16 << (bits - 1);
    if wide { words(vec![value; width * height]) } else { bytes(vec![value as u8; width * height]) }
}

/// A planar frame from three planes with their strides.
#[allow(clippy::too_many_arguments)]
fn planar(width: usize, height: usize, chroma: Chroma, bits: u8, planes: [(Samples, usize); 3], pts: f64, duration: f64, color: ColorInfo) -> Option<VideoFrame> {
    let (shift_x, shift_y) = chroma.shifts();
    let (chroma_width, chroma_height) = ((width + (1 << shift_x) - 1) >> shift_x, (height + (1 << shift_y) - 1) >> shift_y);
    let [(y, y_stride), (u, u_stride), (v, v_stride)] = planes;
    let frame = VideoFrame {
        width,
        height,
        format: PixelFormat::Yuv { chroma, bits },
        planes: vec![
            Plane { samples: y, offset: 0, stride: y_stride, width, height },
            Plane { samples: u, offset: 0, stride: u_stride, width: chroma_width, height: chroma_height },
            Plane { samples: v, offset: 0, stride: v_stride, width: chroma_width, height: chroma_height },
        ],
        pts,
        duration,
        color,
        shown: None,
    };
    frame.is_valid().then_some(frame)
}

/// Runs a decoder call, turning a panic into an error (the guard catches them too; this keeps
/// a decoder's own state from being used after it broke).
fn caught<T>(call: impl FnOnce() -> T) -> Result<T> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(call)).map_err(|_| anyhow::anyhow!("The video decoder crashed"))
}

#[cfg(feature = "sw-h264")]
mod h264 {
    use super::*;
    use rust_h264::decoder::{ChromaFormat, Frame};
    use rust_h264::error::DecodeError;
    use rust_h264::nal::{NalUnit, NalUnitType, parse_annex_b, parse_avcc};
    use rust_h264::threading::ThreadedDecoder;

    pub struct H264 {
        decoder: ThreadedDecoder,
        threads: usize,
        depth: usize,
        length_size: usize,
        parameter_sets: Vec<u8>,
        configured: bool,
        sps: Option<nal::SpsInfo>,
        times: Pending,
        start: Start,
        out: VecDeque<VideoFrame>,
        color: ColorInfo,
        container: ColorInfo,
        nominal: f64,
        health: Health,
    }

    impl H264 {
        pub fn new(track: &Track) -> Result<Self> {
            let config = nal::avcc(&track.private);
            let mut parameter_sets = Vec::new();
            let mut color = ColorInfo::default();
            let mut depth = 16;
            let mut first = None;
            if let Some(config) = &config {
                nal::to_annex_b(config.parameter_sets.iter().map(Vec::as_slice), &mut parameter_sets);
                if let Some(sps) = config.parameter_sets.iter().find_map(|unit| nal::h264_sps(unit)) {
                    if sps.chroma_format == 3 || !matches!(sps.bit_depth, 8 | 10) {
                        bail!("The software H.264 decoder reads 8- and 10-bit 4:2:0 and 4:2:2 only");
                    }
                    color = sps.color;
                    depth = reorder_depth(sps);
                    first = Some(sps);
                }
            }
            let threads = super::super::decoder_threads(track.width, track.height);
            Ok(Self {
                decoder: ThreadedDecoder::with_max_depth(threads, depth),
                threads,
                depth,
                length_size: config.map_or(0, |config| config.length_size),
                parameter_sets,
                configured: false,
                sps: first,
                times: Pending::default(),
                start: Start::default(),
                out: VecDeque::new(),
                color,
                container: track.color.unwrap_or_default(),
                nominal: nominal(track),
                health: Health::default(),
            })
        }

        fn take(&mut self, frames: Vec<Frame>) {
            for frame in frames {
                let (pts, duration) = self.times.pop_ordered(frame.pic_order_cnt).unwrap_or((f64::NAN, self.nominal));
                if let Some(frame) = convert(frame, pts, duration, self.color.or(self.container)) {
                    self.out.push_back(frame);
                }
            }
        }

        fn feed(&mut self, units: &[NalUnit]) -> Result<()> {
            let mut failure = None;
            for unit in units {
                // The decoder drops the finished pictures it would have returned with an error.
                if matches!(unit.nal_unit_type, NalUnitType::Slice | NalUnitType::SliceIdr) && !nal::h264_slice(&unit.rbsp) {
                    failure = Some("damaged slice header".to_owned());
                    continue;
                }
                match self.decoder.decode_nal(unit) {
                    Ok(frames) => self.take(frames),
                    Err(DecodeError::Unsupported(what)) => bail!("The software H.264 decoder cannot read this video: {what}"),
                    Err(error) => failure = Some(error.to_string()),
                }
            }
            match failure {
                Some(error) => self.health.fail("H.264", error),
                None => {
                    self.health.ok();
                    Ok(())
                }
            }
        }
    }

    /// Frames that may wait for reordering: the SPS says, else the reference count does.
    fn reorder_depth(sps: nal::SpsInfo) -> usize {
        match sps.reorder {
            Some(frames) => (frames as usize).clamp(1, 16),
            None if sps.profile == 66 => 1,
            None => 16,
        }
    }

    fn convert(frame: Frame, pts: f64, duration: f64, color: ColorInfo) -> Option<VideoFrame> {
        let (width, height) = (frame.width as usize, frame.height as usize);
        let (chroma_width, _) = (frame.chroma_width() as usize, frame.chroma_height() as usize);
        let chroma = match frame.chroma_format {
            ChromaFormat::Yuv422 => Chroma::C422,
            _ => Chroma::C420,
        };
        let bits = frame.bit_depth;
        let planes = if bits > 8 {
            [(words_from_bytes(&frame.y), width), (words_from_bytes(&frame.u), chroma_width), (words_from_bytes(&frame.v), chroma_width)]
        } else {
            [(bytes(frame.y), width), (bytes(frame.u), chroma_width), (bytes(frame.v), chroma_width)]
        };
        planar(width, height, chroma, bits, planes, pts, duration, color)
    }

    impl VideoDecoder for H264 {
        fn name(&self) -> String {
            "software H.264".into()
        }

        fn decode(&mut self, packet: &Packet) -> Result<()> {
            if self.start.admit(packet, false, || false) != Admit::Feed {
                return Ok(());
            }
            if !self.configured && !self.parameter_sets.is_empty() {
                self.configured = true;
                let sets = self.parameter_sets.clone();
                let units = parse_annex_b(&sets);
                caught(|| self.feed(&units))??;
            }
            let units = if !nal::looks_annex_b(&packet.data, self.length_size) { parse_avcc(&packet.data, self.length_size) } else { parse_annex_b(&packet.data) };
            for unit in units.iter().filter(|unit| unit.nal_unit_type == NalUnitType::Sps) {
                let mut raw = vec![0x67];
                raw.extend_from_slice(&unit.rbsp);
                if let Some(sps) = nal::h264_sps(&raw) {
                    self.color = sps.color;
                    self.sps = Some(sps);
                }
            }
            if let Some(slice) = units.iter().find(|unit| matches!(unit.nal_unit_type, NalUnitType::Slice | NalUnitType::SliceIdr | NalUnitType::SliceDataA)) {
                let order = self.sps.and_then(|sps| nal::h264_order(&sps, slice.nal_ref_idc, slice.nal_unit_type == NalUnitType::SliceIdr, &slice.rbsp));
                self.times.push_ordered(packet.pts, duration_or(packet.duration, self.nominal), order);
            }
            caught(|| self.feed(&units))?
        }

        fn flush(&mut self) -> Result<()> {
            let frames = caught(|| self.decoder.flush())?;
            self.take(frames);
            Ok(())
        }

        fn receive(&mut self) -> Option<VideoFrame> {
            self.out.pop_front()
        }

        fn reset_for_seek(&mut self) {
            self.decoder = ThreadedDecoder::with_max_depth(self.threads, self.depth);
            self.configured = false;
            self.times.clear();
            self.start.reset();
            self.out.clear();
        }
    }
}

#[cfg(feature = "sw-hevc")]
mod hevc {
    use super::*;
    use rust_h265::{DecodeError, Decoder, Frame, PixelData, parse_annex_b, parse_hvcc};

    pub struct Hevc {
        decoder: Decoder,
        threads: usize,
        length_size: usize,
        parameter_sets: Vec<u8>,
        configured: bool,
        sps: Option<nal::SpsInfo>,
        pps: Option<nal::HevcPps>,
        times: Pending,
        start: Start,
        out: VecDeque<VideoFrame>,
        color: ColorInfo,
        container: ColorInfo,
        nominal: f64,
        health: Health,
    }

    /// The unit type as far as slice headers differ by it.
    fn kind(unit: rust_h265::NalUnitType) -> u8 {
        match unit {
            unit if unit.is_idr() => 19,
            unit if unit.is_cra() => 21,
            unit if unit.is_irap() => 16,
            _ => 1,
        }
    }

    fn fresh(threads: usize) -> Decoder {
        Decoder::new().with_display_order().with_threads(threads)
    }

    impl Hevc {
        pub fn new(track: &Track) -> Result<Self> {
            let config = nal::hvcc(&track.private);
            let mut parameter_sets = Vec::new();
            let mut color = ColorInfo::default();
            let (mut first, mut pps) = (None, None);
            if let Some(config) = &config {
                nal::to_annex_b(config.parameter_sets.iter().map(Vec::as_slice), &mut parameter_sets);
                if let Some(sps) = config.parameter_sets.iter().find_map(|unit| nal::hevc_sps(unit)) {
                    color = sps.color;
                    first = Some(sps);
                }
                pps = config.parameter_sets.iter().filter(|unit| unit.len() > 2 && (unit[0] >> 1) & 0x3F == 34).find_map(|unit| nal::hevc_pps(&nal::unescape(&unit[2..])));
            }
            let threads = super::super::decoder_threads(track.width, track.height);
            Ok(Self {
                decoder: fresh(threads),
                threads,
                length_size: config.map_or(0, |config| config.length_size),
                parameter_sets,
                configured: false,
                sps: first,
                pps,
                times: Pending::default(),
                start: Start::default(),
                out: VecDeque::new(),
                color,
                container: track.color.unwrap_or_default(),
                nominal: nominal(track),
                health: Health::default(),
            })
        }

        fn drain(&mut self) {
            while let Some(frame) = self.decoder.next_output() {
                self.push(frame);
            }
        }

        fn push(&mut self, frame: Frame) {
            let (pts, duration) = self.times.pop_ordered(frame.pic_order_cnt).unwrap_or((f64::NAN, self.nominal));
            if let Some(frame) = convert(frame, pts, duration, self.color.or(self.container)) {
                self.out.push_back(frame);
            }
        }

        fn feed(&mut self, units: &[rust_h265::NalUnit]) -> Result<()> {
            let mut failure = None;
            for unit in units {
                match self.decoder.decode_nal(unit) {
                    Ok(_) => {}
                    Err(DecodeError::Unsupported(what)) => bail!("The software HEVC decoder cannot read this video: {what}"),
                    Err(DecodeError::ResourceLimit(what)) => bail!("The video is too large for the software HEVC decoder: {what}"),
                    Err(error) => failure = Some(error),
                }
                self.drain();
            }
            match failure {
                Some(error) => self.health.fail("HEVC", error),
                None => {
                    self.health.ok();
                    Ok(())
                }
            }
        }
    }

    fn convert(frame: Frame, pts: f64, duration: f64, color: ColorInfo) -> Option<VideoFrame> {
        let (width, height) = (frame.width as usize, frame.height as usize);
        let chroma = match frame.chroma_format_idc {
            2 => Chroma::C422,
            3 => Chroma::C444,
            _ => Chroma::C420,
        };
        let (shift_x, shift_y) = chroma.shifts();
        let chroma_width = (width + (1 << shift_x) - 1) >> shift_x;
        let chroma_height = (height + (1 << shift_y) - 1) >> shift_y;
        let bits = frame.bit_depth;
        let plane = |data: PixelData, w: usize, h: usize| match data {
            PixelData::U8(data) if data.len() >= w * h && !data.is_empty() => bytes(data),
            PixelData::U16(data) if data.len() >= w * h && !data.is_empty() => words(data),
            PixelData::U8(_) => grey(w, h, bits, false),
            PixelData::U16(_) => grey(w, h, bits, true),
        };
        let planes = [(plane(frame.y, width, height), width), (plane(frame.u, chroma_width, chroma_height), chroma_width), (plane(frame.v, chroma_width, chroma_height), chroma_width)];
        planar(width, height, chroma, bits, planes, pts, duration, color)
    }

    impl VideoDecoder for Hevc {
        fn name(&self) -> String {
            "software HEVC".into()
        }

        fn decode(&mut self, packet: &Packet) -> Result<()> {
            if self.start.admit(packet, false, || false) != Admit::Feed {
                return Ok(());
            }
            if !self.configured && !self.parameter_sets.is_empty() {
                self.configured = true;
                let sets = self.parameter_sets.clone();
                let units = parse_annex_b(&sets);
                caught(|| self.feed(&units))??;
            }
            let units = if !nal::looks_annex_b(&packet.data, self.length_size) { parse_hvcc(&packet.data, self.length_size as u8) } else { parse_annex_b(&packet.data) };
            for unit in units.iter().filter(|unit| unit.nuh_layer_id == 0) {
                match unit.nal_unit_type {
                    rust_h265::NalUnitType::Sps => {
                        let mut raw = vec![0x42, 0x01];
                        raw.extend_from_slice(&unit.rbsp);
                        if let Some(sps) = nal::hevc_sps(&raw) {
                            self.color = sps.color;
                            self.sps = Some(sps);
                        }
                    }
                    rust_h265::NalUnitType::Pps => self.pps = nal::hevc_pps(&unit.rbsp).or(self.pps),
                    _ => {}
                }
            }
            if let Some(slice) = units.iter().find(|unit| unit.nuh_layer_id == 0 && unit.nal_unit_type.is_vcl()) {
                let order = self.sps.zip(self.pps).and_then(|(sps, pps)| nal::hevc_order(&sps, pps, kind(slice.nal_unit_type), &slice.rbsp));
                self.times.push_ordered(packet.pts, duration_or(packet.duration, self.nominal), order);
            }
            caught(|| self.feed(&units))?
        }

        fn flush(&mut self) -> Result<()> {
            caught(|| {
                while let Some(frame) = self.decoder.flush() {
                    self.push(frame);
                }
            })
        }

        fn receive(&mut self) -> Option<VideoFrame> {
            self.out.pop_front()
        }

        fn reset_for_seek(&mut self) {
            self.decoder = fresh(self.threads);
            self.configured = false;
            self.times.clear();
            self.start.reset();
            self.out.clear();
        }
    }
}

#[cfg(feature = "sw-av1")]
mod av1 {
    use super::*;
    use filmcraft_av1::{Decoder, Picture};

    pub struct Av1 {
        decoder: Decoder,
        threads: usize,
        config: Vec<u8>,
        configured: bool,
        times: Keyed,
        out: VecDeque<VideoFrame>,
        container: ColorInfo,
        nominal: f64,
        health: Health,
    }

    impl Av1 {
        pub fn new(track: &Track) -> Self {
            let threads = super::super::decoder_threads(track.width, track.height);
            Self {
                decoder: Decoder::with_threads(threads),
                threads,
                // av1C: four bytes, then the sequence header OBU.
                config: track.private.get(4..).unwrap_or_default().to_vec(),
                configured: false,
                times: Keyed::default(),
                out: VecDeque::new(),
                container: track.color.unwrap_or_default(),
                nominal: nominal(track),
                health: Health::default(),
            }
        }

        fn take(&mut self, pictures: Vec<Picture>) {
            for picture in pictures {
                let (pts, duration) = self.times.take(picture.pts).unwrap_or((f64::NAN, self.nominal));
                if let Some(frame) = convert(picture, pts, duration, self.container) {
                    self.out.push_back(frame);
                }
            }
        }
    }

    fn convert(picture: Picture, pts: f64, duration: f64, container: ColorInfo) -> Option<VideoFrame> {
        let chroma = match (picture.subsampling_x, picture.subsampling_y) {
            (1, 1) => Chroma::C420,
            (1, 0) => Chroma::C422,
            _ => Chroma::C444,
        };
        let (width, height) = (picture.width as usize, picture.height as usize);
        let (chroma_width, chroma_height) = (picture.plane_width(1) as usize, picture.plane_height(1) as usize);
        let color = ColorInfo::from_codes(picture.color_primaries, picture.transfer_characteristics, picture.matrix_coefficients, Some(picture.full_range)).or(container);
        let bits = picture.bit_depth;
        let [y, u, v] = picture.planes;
        let chroma_plane = |data: Vec<u16>| if picture.mono_chrome || data.len() < chroma_width * chroma_height { grey(chroma_width, chroma_height, bits, true) } else { words(data) };
        let planes = [(words(y), width), (chroma_plane(u), chroma_width), (chroma_plane(v), chroma_width)];
        planar(width, height, chroma, bits, planes, pts, duration, color)
    }

    impl VideoDecoder for Av1 {
        fn name(&self) -> String {
            "software AV1".into()
        }

        fn decode(&mut self, packet: &Packet) -> Result<()> {
            if !self.configured && !self.config.is_empty() {
                self.configured = true;
                let config = self.config.clone();
                let _ = caught(|| self.decoder.decode_pts(&config, 0))?;
            }
            let key = self.times.insert(packet.pts, duration_or(packet.duration, self.nominal));
            match caught(|| self.decoder.decode_pts(&packet.data, key))? {
                Ok(pictures) => {
                    self.health.ok();
                    self.take(pictures);
                    Ok(())
                }
                Err(filmcraft_av1::Error::Unsupported(what)) => bail!("The software AV1 decoder cannot read this video: {what}"),
                Err(error) => self.health.fail("AV1", error),
            }
        }

        fn flush(&mut self) -> Result<()> {
            let pictures = caught(|| self.decoder.flush())?;
            self.take(pictures);
            Ok(())
        }

        fn receive(&mut self) -> Option<VideoFrame> {
            self.out.pop_front()
        }

        fn reset_for_seek(&mut self) {
            self.decoder = Decoder::with_threads(self.threads);
            self.configured = false;
            self.times.clear();
            self.out.clear();
        }
    }
}

#[cfg(feature = "sw-vp9")]
mod vp9 {
    use super::*;
    use filmcraft_vp9::{Decoder, Picture, Plane as VpPlane};

    pub struct Vp9 {
        decoder: Decoder,
        times: Keyed,
        out: VecDeque<VideoFrame>,
        container: ColorInfo,
        nominal: f64,
        health: Health,
    }

    impl Vp9 {
        pub fn new(track: &Track) -> Self {
            Self {
                decoder: Decoder::with_threads(super::super::decoder_threads(track.width, track.height)),
                times: Keyed::default(),
                out: VecDeque::new(),
                container: track.color.unwrap_or_default(),
                nominal: nominal(track),
                health: Health::default(),
            }
        }

        fn take(&mut self, pictures: Vec<Picture>) {
            for picture in pictures {
                let (pts, duration) = self.times.take(picture.pts).unwrap_or((f64::NAN, self.nominal));
                if let Some(frame) = convert(picture, pts, duration, self.container) {
                    self.out.push_back(frame);
                }
            }
        }
    }

    fn convert(picture: Picture, pts: f64, duration: f64, container: ColorInfo) -> Option<VideoFrame> {
        let chroma = match (picture.subsampling_x, picture.subsampling_y) {
            (true, true) => Chroma::C420,
            (true, false) => Chroma::C422,
            _ => Chroma::C444,
        };
        let matrix = match picture.color.color_space {
            1 | 3 => 6,
            2 => 1,
            4 => 7,
            5 => 9,
            7 => 0,
            _ => 2,
        };
        let color = ColorInfo::from_codes(2, 2, matrix, Some(picture.color.full_range)).or(container);
        let plane = |data: VpPlane| match data {
            VpPlane::U8(data) => bytes(data),
            VpPlane::U16(data) => words(data),
        };
        let (y_stride, uv_stride) = (picture.y_stride, picture.uv_stride);
        let planes = [(plane(picture.y), y_stride), (plane(picture.u), uv_stride), (plane(picture.v), uv_stride)];
        planar(picture.width as usize, picture.height as usize, chroma, picture.bit_depth as u8, planes, pts, duration, color)
    }

    impl VideoDecoder for Vp9 {
        fn name(&self) -> String {
            "software VP9".into()
        }

        fn decode(&mut self, packet: &Packet) -> Result<()> {
            let key = self.times.insert(packet.pts, duration_or(packet.duration, self.nominal));
            match caught(|| self.decoder.decode(&packet.data, key))? {
                Ok(pictures) => {
                    self.health.ok();
                    self.take(pictures);
                    Ok(())
                }
                Err(error) => self.health.fail("VP9", error),
            }
        }

        fn flush(&mut self) -> Result<()> {
            let pictures = caught(|| self.decoder.flush())?;
            self.take(pictures);
            Ok(())
        }

        fn receive(&mut self) -> Option<VideoFrame> {
            self.out.pop_front()
        }

        fn reset_for_seek(&mut self) {
            let _ = caught(|| {
                self.decoder.flush();
                self.decoder.reset();
            });
            self.times.clear();
            self.out.clear();
        }
    }
}

#[cfg(feature = "sw-vp8")]
mod vp8 {
    use super::*;
    use filmcraft_vp8::Decoder;

    pub struct Vp8 {
        decoder: Decoder,
        out: VecDeque<VideoFrame>,
        container: ColorInfo,
        nominal: f64,
        health: Health,
    }

    impl Vp8 {
        pub fn new(track: &Track) -> Self {
            Self { decoder: Decoder::new(), out: VecDeque::new(), container: track.color.unwrap_or_default(), nominal: nominal(track), health: Health::default() }
        }
    }

    impl VideoDecoder for Vp8 {
        fn name(&self) -> String {
            "software VP8".into()
        }

        fn decode(&mut self, packet: &Packet) -> Result<()> {
            match caught(|| self.decoder.decode(&packet.data, 0))? {
                Ok(Some(picture)) => {
                    self.health.ok();
                    // VP8 is BT.601; colour_space 1 only says "reserved".
                    let color = ColorInfo::from_codes(2, 2, 6, Some(false)).or(self.container);
                    let (width, chroma_width) = (picture.width as usize, picture.chroma_width as usize);
                    let planes = [(bytes(picture.y), width), (bytes(picture.u), chroma_width), (bytes(picture.v), chroma_width)];
                    if let Some(frame) = planar(width, picture.height as usize, Chroma::C420, 8, planes, packet.pts, duration_or(packet.duration, self.nominal), color) {
                        self.out.push_back(frame);
                    }
                    Ok(())
                }
                Ok(None) => Ok(()),
                Err(error) => self.health.fail("VP8", error),
            }
        }

        fn flush(&mut self) -> Result<()> {
            Ok(())
        }

        fn receive(&mut self) -> Option<VideoFrame> {
            self.out.pop_front()
        }

        fn reset_for_seek(&mut self) {
            let _ = caught(|| self.decoder.reset());
            self.out.clear();
        }
    }
}

#[cfg(feature = "sw-mpeg2")]
mod mpeg2 {
    use super::*;
    use filmcraft_mpeg2v::{ChromaFormat, Decoder, Picture};

    pub struct Mpeg2 {
        decoder: Decoder,
        config: Vec<u8>,
        configured: bool,
        keyed: Keyed,
        pending: Pending,
        /// Packet times count frames in decoding order (AVI).
        decode_order: bool,
        start: Start,
        out: VecDeque<VideoFrame>,
        container: ColorInfo,
        nominal: f64,
        health: Health,
    }

    impl Mpeg2 {
        pub fn new(track: &Track) -> Self {
            Self {
                decoder: Decoder::new(),
                config: track.private.clone(),
                configured: false,
                keyed: Keyed::default(),
                pending: Pending::default(),
                decode_order: track.decode_order_times,
                start: Start::default(),
                out: VecDeque::new(),
                container: track.color.unwrap_or_default(),
                nominal: nominal(track),
                health: Health::default(),
            }
        }

        fn take(&mut self, pictures: Vec<Picture>) {
            for picture in pictures {
                let times = if self.decode_order { self.pending.pop() } else { self.keyed.take(picture.pts) };
                let (pts, duration) = times.unwrap_or((f64::NAN, self.nominal));
                // MPEG-1/2 forbid the code 0 (H.264's RGB), which the decoder reports for a
                // stream that does not say: it means unspecified here.
                let said = |code: u8| if code == 0 { 2 } else { code };
                let colour = picture.info.colour.map(|(primaries, transfer, matrix)| (said(primaries), said(transfer), said(matrix))).unwrap_or((2, 2, 2));
                let mut color = ColorInfo::from_codes(colour.0, colour.1, colour.2, Some(false)).or(self.container);
                color.chroma_location = if picture.info.mpeg2 { super::super::ChromaLocation::Left } else { super::super::ChromaLocation::Center };
                let chroma = match picture.chroma {
                    ChromaFormat::Yuv420 => Chroma::C420,
                    ChromaFormat::Yuv422 => Chroma::C422,
                    ChromaFormat::Yuv444 => Chroma::C444,
                };
                let (width, chroma_width) = (picture.width as usize, picture.chroma_width() as usize);
                let height = picture.height as usize;
                let planes = [(bytes(picture.y), width), (bytes(picture.cb), chroma_width), (bytes(picture.cr), chroma_width)];
                if let Some(frame) = planar(width, height, chroma, 8, planes, pts, duration, color) {
                    self.out.push_back(frame);
                }
            }
        }
    }

    /// The `picture_coding_type` of the first picture of a packet: 1 I, 2 P, 3 B.
    fn picture_type(data: &[u8]) -> Option<u8> {
        let at = data.windows(4).position(|window| window == [0, 0, 1, 0])?;
        Some((data.get(at + 5)? >> 3) & 7)
    }

    impl VideoDecoder for Mpeg2 {
        fn name(&self) -> String {
            "software MPEG-2".into()
        }

        fn decode(&mut self, packet: &Packet) -> Result<()> {
            let duration = duration_or(packet.duration, self.nominal);
            match self.start.admit(packet, self.decode_order, || picture_type(&packet.data) == Some(3)) {
                Admit::Feed => {}
                Admit::Skip => return Ok(()),
                Admit::SkipSlot => {
                    self.pending.push(packet.pts, duration);
                    self.pending.pop();
                    return Ok(());
                }
            }
            if !self.configured && !self.config.is_empty() {
                self.configured = true;
                let config = self.config.clone();
                let _ = caught(|| self.decoder.decode(&config, 0))?;
            }
            let key = if self.decode_order {
                self.pending.push(packet.pts, duration);
                0
            } else {
                self.keyed.insert(packet.pts, duration)
            };
            match caught(|| self.decoder.decode(&packet.data, key))? {
                Ok(pictures) => {
                    self.health.ok();
                    self.take(pictures);
                    Ok(())
                }
                Err(error) => self.health.fail("MPEG-2", error),
            }
        }

        fn flush(&mut self) -> Result<()> {
            let pictures = caught(|| self.decoder.flush())?;
            self.take(pictures);
            Ok(())
        }

        fn receive(&mut self) -> Option<VideoFrame> {
            self.out.pop_front()
        }

        fn reset_for_seek(&mut self) {
            let _ = caught(|| self.decoder.reset());
            self.configured = false;
            self.keyed.clear();
            self.pending.clear();
            self.start.reset();
            self.out.clear();
        }
    }
}

#[cfg(feature = "sw-mpeg4")]
mod mpeg4 {
    use super::*;
    use oxideav_mpeg4video::decoder::Mpeg4VideoDecoder;
    use oxideav_mpeg4video::framestore::DecodedFrame;

    pub struct Mpeg4 {
        decoder: Mpeg4VideoDecoder,
        threads: usize,
        config: Vec<u8>,
        configured: bool,
        pending: Pending,
        decode_order: bool,
        start: Start,
        out: VecDeque<VideoFrame>,
        size: (usize, usize),
        container: ColorInfo,
        nominal: f64,
        health: Health,
    }

    fn fresh(threads: usize) -> Mpeg4VideoDecoder {
        let mut decoder = Mpeg4VideoDecoder::new();
        decoder.set_threads(threads);
        decoder
    }

    impl Mpeg4 {
        pub fn new(track: &Track) -> Self {
            let threads = super::super::decoder_threads(track.width, track.height).min(4);
            Self {
                decoder: fresh(threads),
                threads,
                config: track.private.clone(),
                configured: false,
                pending: Pending::default(),
                decode_order: track.decode_order_times,
                start: Start::default(),
                out: VecDeque::new(),
                size: (track.width as usize, track.height as usize),
                container: track.color.unwrap_or_default(),
                nominal: nominal(track),
                health: Health::default(),
            }
        }

        fn take(&mut self, frames: Vec<DecodedFrame>) {
            for frame in frames {
                let (pts, duration) = self.pending.pop().unwrap_or((f64::NAN, self.nominal));
                if frame.is_wide() {
                    continue;
                }
                // Decoded frames are padded to whole macroblocks.
                let (coded_width, coded_height) = (frame.width(), frame.height());
                let vol = self.decoder.vol().map(|vol| (usize::from(vol.width), usize::from(vol.height)));
                let (width, height) = vol.filter(|(w, h)| *w > 0 && *h > 0).unwrap_or(self.size);
                let (width, height) = (width.min(coded_width), height.min(coded_height));
                let color = ColorInfo::from_codes(2, 2, 6, Some(false)).or(self.container);
                let planes = [
                    (bytes(frame.luma_samples().to_vec()), coded_width),
                    (bytes(frame.cb_samples().to_vec()), coded_width / 2),
                    (bytes(frame.cr_samples().to_vec()), coded_width / 2),
                ];
                if let Some(frame) = planar(width, height, Chroma::C420, 8, planes, pts, duration, color) {
                    self.out.push_back(frame);
                }
            }
        }
    }

    /// The `vop_coding_type` of the first VOP of a packet (0 I, 1 P, 2 B, 3 S); `None` for
    /// packets without one (configuration only), which make no frame.
    fn vop_type(data: &[u8]) -> Option<u8> {
        let at = data.windows(4).position(|window| window == [0, 0, 1, 0xB6])?;
        Some(data.get(at + 4)? >> 6)
    }

    impl VideoDecoder for Mpeg4 {
        fn name(&self) -> String {
            "software MPEG-4 Part 2".into()
        }

        fn decode(&mut self, packet: &Packet) -> Result<()> {
            let duration = duration_or(packet.duration, self.nominal);
            match self.start.admit(packet, self.decode_order, || vop_type(&packet.data) == Some(2)) {
                Admit::Feed => {}
                Admit::Skip => return Ok(()),
                Admit::SkipSlot => {
                    self.pending.push(packet.pts, duration);
                    self.pending.pop();
                    return Ok(());
                }
            }
            if !self.configured && !self.config.is_empty() {
                self.configured = true;
                let config = self.config.clone();
                let _ = caught(|| self.decoder.decode(&config))?;
            }
            if vop_type(&packet.data).is_some() {
                self.pending.push(packet.pts, duration);
            }
            match caught(|| self.decoder.decode_with_pts(&packet.data, None))? {
                Ok(frames) => {
                    self.health.ok();
                    self.take(frames);
                    Ok(())
                }
                Err(error) => self.health.fail("MPEG-4", format!("{error:?}")),
            }
        }

        fn flush(&mut self) -> Result<()> {
            let frames = caught(|| self.decoder.flush())?;
            self.take(frames);
            Ok(())
        }

        fn receive(&mut self) -> Option<VideoFrame> {
            self.out.pop_front()
        }

        fn reset_for_seek(&mut self) {
            self.decoder = fresh(self.threads);
            self.configured = false;
            self.pending.clear();
            self.start.reset();
            self.out.clear();
        }
    }
}

#[cfg(feature = "sw-mjpeg")]
mod mjpeg {
    use super::*;
    use zune_jpeg::JpegDecoder;
    use zune_jpeg::zune_core::colorspace::ColorSpace;
    use zune_jpeg::zune_core::options::DecoderOptions;

    pub struct Mjpeg {
        out: VecDeque<VideoFrame>,
        nominal: f64,
        health: Health,
    }

    impl Mjpeg {
        pub fn new(track: &Track) -> Self {
            Self { out: VecDeque::new(), nominal: nominal(track), health: Health::default() }
        }
    }

    fn with_tables(data: &[u8]) -> Option<Vec<u8>> {
        // A frame with a DHT segment needs nothing.
        if data.windows(2).any(|window| window == [0xFF, 0xC4]) || data.len() < 2 {
            return None;
        }
        let mut out = Vec::with_capacity(data.len() + 432);
        out.extend_from_slice(&data[..2]);
        out.extend_from_slice(&huffman::SEGMENT);
        out.extend_from_slice(&data[2..]);
        Some(out)
    }

    /// The Huffman tables of JPEG Annex K, which Motion JPEG frames may leave out.
    mod huffman {
        /// DHT segment with the four standard tables (JPEG Annex K.3).
        pub const SEGMENT: [u8; 420] = build();

        const BITS_DC_LUMA: [u8; 16] = [0, 1, 5, 1, 1, 1, 1, 1, 1, 0, 0, 0, 0, 0, 0, 0];
        const VALUES_DC: [u8; 12] = [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11];
        const BITS_DC_CHROMA: [u8; 16] = [0, 3, 1, 1, 1, 1, 1, 1, 1, 1, 1, 0, 0, 0, 0, 0];
        const BITS_AC_LUMA: [u8; 16] = [0, 2, 1, 3, 3, 2, 4, 3, 5, 5, 4, 4, 0, 0, 1, 0x7D];
        const VALUES_AC_LUMA: [u8; 162] = [
            0x01, 0x02, 0x03, 0x00, 0x04, 0x11, 0x05, 0x12, 0x21, 0x31, 0x41, 0x06, 0x13, 0x51, 0x61, 0x07, 0x22, 0x71, 0x14, 0x32, 0x81, 0x91, 0xA1, 0x08, 0x23, 0x42, 0xB1,
            0xC1, 0x15, 0x52, 0xD1, 0xF0, 0x24, 0x33, 0x62, 0x72, 0x82, 0x09, 0x0A, 0x16, 0x17, 0x18, 0x19, 0x1A, 0x25, 0x26, 0x27, 0x28, 0x29, 0x2A, 0x34, 0x35, 0x36, 0x37,
            0x38, 0x39, 0x3A, 0x43, 0x44, 0x45, 0x46, 0x47, 0x48, 0x49, 0x4A, 0x53, 0x54, 0x55, 0x56, 0x57, 0x58, 0x59, 0x5A, 0x63, 0x64, 0x65, 0x66, 0x67, 0x68, 0x69, 0x6A,
            0x73, 0x74, 0x75, 0x76, 0x77, 0x78, 0x79, 0x7A, 0x83, 0x84, 0x85, 0x86, 0x87, 0x88, 0x89, 0x8A, 0x92, 0x93, 0x94, 0x95, 0x96, 0x97, 0x98, 0x99, 0x9A, 0xA2, 0xA3,
            0xA4, 0xA5, 0xA6, 0xA7, 0xA8, 0xA9, 0xAA, 0xB2, 0xB3, 0xB4, 0xB5, 0xB6, 0xB7, 0xB8, 0xB9, 0xBA, 0xC2, 0xC3, 0xC4, 0xC5, 0xC6, 0xC7, 0xC8, 0xC9, 0xCA, 0xD2, 0xD3,
            0xD4, 0xD5, 0xD6, 0xD7, 0xD8, 0xD9, 0xDA, 0xE1, 0xE2, 0xE3, 0xE4, 0xE5, 0xE6, 0xE7, 0xE8, 0xE9, 0xEA, 0xF1, 0xF2, 0xF3, 0xF4, 0xF5, 0xF6, 0xF7, 0xF8, 0xF9, 0xFA,
        ];
        const BITS_AC_CHROMA: [u8; 16] = [0, 2, 1, 2, 4, 4, 3, 4, 7, 5, 4, 4, 0, 1, 2, 0x77];
        const VALUES_AC_CHROMA: [u8; 162] = [
            0x00, 0x01, 0x02, 0x03, 0x11, 0x04, 0x05, 0x21, 0x31, 0x06, 0x12, 0x41, 0x51, 0x07, 0x61, 0x71, 0x13, 0x22, 0x32, 0x81, 0x08, 0x14, 0x42, 0x91, 0xA1, 0xB1, 0xC1,
            0x09, 0x23, 0x33, 0x52, 0xF0, 0x15, 0x62, 0x72, 0xD1, 0x0A, 0x16, 0x24, 0x34, 0xE1, 0x25, 0xF1, 0x17, 0x18, 0x19, 0x1A, 0x26, 0x27, 0x28, 0x29, 0x2A, 0x35, 0x36,
            0x37, 0x38, 0x39, 0x3A, 0x43, 0x44, 0x45, 0x46, 0x47, 0x48, 0x49, 0x4A, 0x53, 0x54, 0x55, 0x56, 0x57, 0x58, 0x59, 0x5A, 0x63, 0x64, 0x65, 0x66, 0x67, 0x68, 0x69,
            0x6A, 0x73, 0x74, 0x75, 0x76, 0x77, 0x78, 0x79, 0x7A, 0x82, 0x83, 0x84, 0x85, 0x86, 0x87, 0x88, 0x89, 0x8A, 0x92, 0x93, 0x94, 0x95, 0x96, 0x97, 0x98, 0x99, 0x9A,
            0xA2, 0xA3, 0xA4, 0xA5, 0xA6, 0xA7, 0xA8, 0xA9, 0xAA, 0xB2, 0xB3, 0xB4, 0xB5, 0xB6, 0xB7, 0xB8, 0xB9, 0xBA, 0xC2, 0xC3, 0xC4, 0xC5, 0xC6, 0xC7, 0xC8, 0xC9, 0xCA,
            0xD2, 0xD3, 0xD4, 0xD5, 0xD6, 0xD7, 0xD8, 0xD9, 0xDA, 0xE2, 0xE3, 0xE4, 0xE5, 0xE6, 0xE7, 0xE8, 0xE9, 0xEA, 0xF2, 0xF3, 0xF4, 0xF5, 0xF6, 0xF7, 0xF8, 0xF9, 0xFA,
        ];

        const fn build() -> [u8; 420] {
            let mut out = [0u8; 420];
            out[0] = 0xFF;
            out[1] = 0xC4;
            out[2] = 0x01;
            out[3] = 0xA2;
            let mut at = 4;
            let tables: [(u8, &[u8; 16], &[u8]); 4] = [(0x00, &BITS_DC_LUMA, &VALUES_DC), (0x10, &BITS_AC_LUMA, &VALUES_AC_LUMA), (0x01, &BITS_DC_CHROMA, &VALUES_DC), (0x11, &BITS_AC_CHROMA, &VALUES_AC_CHROMA)];
            let mut table = 0;
            while table < 4 {
                let (class, bits, values) = tables[table];
                out[at] = class;
                at += 1;
                let mut index = 0;
                while index < 16 {
                    out[at] = bits[index];
                    at += 1;
                    index += 1;
                }
                let mut index = 0;
                while index < values.len() {
                    out[at] = values[index];
                    at += 1;
                    index += 1;
                }
                table += 1;
            }
            out
        }
    }

    impl VideoDecoder for Mjpeg {
        fn name(&self) -> String {
            "software Motion JPEG".into()
        }

        fn decode(&mut self, packet: &Packet) -> Result<()> {
            let patched = with_tables(&packet.data);
            let data: &[u8] = patched.as_deref().unwrap_or(&packet.data);
            let options = DecoderOptions::default().jpeg_set_out_colorspace(ColorSpace::RGBA).set_max_width(16_384).set_max_height(16_384);
            let mut decoder = JpegDecoder::new_with_options(data, options);
            match caught(|| decoder.decode().map(|pixels| (pixels, decoder.info())))? {
                Ok((pixels, Some(info))) => {
                    self.health.ok();
                    let (width, height) = (usize::from(info.width), usize::from(info.height));
                    let frame = VideoFrame {
                        width,
                        height,
                        format: PixelFormat::Rgba8,
                        planes: vec![Plane::packed(bytes(pixels), width * 4, height)],
                        pts: packet.pts,
                        duration: duration_or(packet.duration, self.nominal),
                        color: ColorInfo::from_codes(1, 13, 0, Some(true)),
                        shown: None,
                    };
                    if frame.is_valid() {
                        self.out.push_back(frame);
                    }
                    Ok(())
                }
                Ok((_, None)) => self.health.fail("Motion JPEG", "no picture"),
                Err(error) => self.health.fail("Motion JPEG", error),
            }
        }

        fn flush(&mut self) -> Result<()> {
            Ok(())
        }

        fn receive(&mut self) -> Option<VideoFrame> {
            self.out.pop_front()
        }

        fn reset_for_seek(&mut self) {
            self.out.clear();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn packet(pts: f64) -> Packet {
        Packet { track: 0, pts, dts: None, duration: 0.0, keyframe: false, data: Arc::from(Vec::new()) }
    }

    #[test]
    fn leading_pictures_after_a_seek_are_left_out() {
        // Presentation times: an open GOP opens with its keyframe and the pictures before it.
        let mut start = Start::default();
        let admitted: Vec<Admit> = [1.0, 0.92, 0.96, 1.12, 1.04, 0.99].into_iter().map(|pts| start.admit(&packet(pts), false, || panic!("the times say it"))).collect();
        assert_eq!(admitted, [Admit::Feed, Admit::Skip, Admit::Skip, Admit::Feed, Admit::Feed, Admit::Skip]);
        // Another seek, further back: its own keyframe counts.
        start.reset();
        assert_eq!(start.admit(&packet(0.5), false, || false), Admit::Feed);
        assert_eq!(start.admit(&packet(0.6), false, || false), Admit::Feed);
        assert_eq!(start.admit(&packet(0.4), false, || false), Admit::Skip);
    }

    #[test]
    fn leading_pictures_of_an_avi_give_their_time_slot_away() {
        // Decoding-order times only grow: the B-pictures right after the keyframe lead.
        let run = |start: &mut Start, kinds: &[bool]| -> Vec<Admit> { kinds.iter().enumerate().map(|(index, b)| start.admit(&packet(index as f64), true, || *b)).collect() };
        let mut start = Start::default();
        let kinds = [false, true, true, false, true, true, false];
        let expected = [Admit::Feed, Admit::SkipSlot, Admit::SkipSlot, Admit::Feed, Admit::Feed, Admit::Feed, Admit::Feed];
        assert_eq!(run(&mut start, &kinds), expected);
        start.reset();
        assert_eq!(run(&mut start, &kinds), expected, "The same after another seek");
        // A keyframe followed by a P-picture has no leading ones.
        start.reset();
        assert_eq!(run(&mut start, &[false, false, true]), [Admit::Feed; 3]);
    }

    #[test]
    fn waiting_times_come_out_in_display_order() {
        let mut pending = Pending::default();
        for pts in [0.0, 0.16, 0.08, 0.04, 0.12] {
            pending.push(pts, 0.04);
        }
        let order: Vec<f64> = std::iter::from_fn(|| pending.pop()).map(|(pts, _)| pts).collect();
        assert_eq!(order, [0.0, 0.04, 0.08, 0.12, 0.16]);
        // Times nothing ever takes do not pile up: the latest 64 stay.
        for index in 0..100 {
            pending.push(f64::from(index), 1.0);
        }
        assert_eq!((pending.times.len(), pending.pop()), (64, Some((36.0, 1.0))));
        pending.clear();
        assert_eq!(pending.pop(), None);
    }

    #[test]
    fn keyed_times_belong_to_their_packet_whatever_was_lost() {
        let mut keyed = Keyed::default();
        let keys: Vec<i64> = (0..4).map(|index| keyed.insert(f64::from(index), 0.5)).collect();
        // The picture of the second packet never came out.
        assert_eq!(keyed.take(keys[2]), Some((2.0, 0.5)));
        assert_eq!(keyed.take(keys[0]), Some((0.0, 0.5)));
        assert_eq!(keyed.take(keys[3]), Some((3.0, 0.5)));
        assert_eq!(keyed.take(keys[3]), None, "A time is given once");
        keyed.clear();
        assert_eq!(keyed.take(keys[1]), None);
        // After a seek old serials are not used again.
        assert!(!keys.contains(&keyed.insert(9.0, 0.5)));
        for index in 0..300 {
            keyed.insert(f64::from(index), 0.5);
        }
        assert_eq!(keyed.times.len(), 256);
    }

    #[test]
    fn only_failures_in_a_row_give_a_decoder_up() {
        let mut health = Health::default();
        for _ in 0..3 {
            for failure in 1..FAILURES {
                assert!(health.fail("test", "bad packet").is_ok(), "failure {failure}");
            }
            health.ok();
        }
        for _ in 1..FAILURES {
            assert!(health.fail("test", "bad packet").is_ok());
        }
        let error = health.fail("test", "bad packet").unwrap_err().to_string();
        assert_eq!(error, "The test decoder fails on this video: bad packet");
    }
}
