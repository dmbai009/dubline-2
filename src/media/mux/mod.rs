//! Stream copy: the compressed picture of a video, untouched, with a new sound track, written
//! as MP4 (`filmcraft-isobmff`) or Matroska (`filmcraft-matroska`).
//!
//! Timing follows the source as the demuxer presents it (MP4 edit lists applied). MP4 output
//! takes its decoding times from the sorted presentation times and keeps the difference as
//! signed composition offsets (`ctts` version 1), with no edit list: Media Foundation moves
//! a track by an edit list's media time the wrong way, and every reader agrees on a file
//! without one.
use super::demux::{self, CodecId, Container, Packet, Track, TrackKind};
use super::video::{ColorInfo, nal};
use anyhow::{Context, Result, bail, ensure};
use filmcraft_isobmff as iso;
use filmcraft_matroska as mkv;
use std::cmp::Reverse;
use std::collections::{BinaryHeap, VecDeque};
use std::fs::File;
use std::io::{BufWriter, Read, Seek, SeekFrom, Write};
use std::path::Path;
use std::sync::Arc;

mod bits;

/// The file types an export writes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Format {
    Mp4,
    Matroska,
}

impl Format {
    /// The format a file name asks for: Matroska for `.mkv` (and `.webm`), MP4 otherwise.
    pub fn of(path: &Path) -> Self {
        match crate::archive::extension(path).as_deref() {
            Some("mkv" | "webm") => Format::Matroska,
            _ => Format::Mp4,
        }
    }

    pub fn extension(self) -> &'static str {
        match self {
            Format::Mp4 => "mp4",
            Format::Matroska => "mkv",
        }
    }
}

/// Why the picture of a video cannot be copied as it is.
#[derive(Clone, Debug, PartialEq)]
pub enum Refusal {
    /// The codec, or the way this file stores it, cannot be copied: the picture is encoded.
    Codec(String),
    /// The chosen file type cannot hold the codec (named first); the other one can.
    Container(String, Format),
    /// The range starts between keyframes: the keyframes before and after its start.
    Keyframe { before: f64, after: Option<f64> },
    /// The file does not say where its keyframes are: only exports from the start copy.
    Unindexed,
}

impl std::fmt::Display for Refusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Refusal::Codec(codec) => write!(f, "{codec} video from this file cannot be copied"),
            Refusal::Container(codec, format) => write!(f, "{codec} video needs a {} file to be copied", format.extension().to_uppercase()),
            Refusal::Keyframe { before, .. } => write!(f, "The range does not start on a keyframe (the one before is at {before:.3} s)"),
            Refusal::Unindexed => write!(f, "The video has no keyframe index"),
        }
    }
}

impl std::error::Error for Refusal {}

/// Where a copy starts.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Start {
    /// At the start of the file, with every packet.
    Beginning,
    /// At this keyframe (seconds); pictures shown before it are left out.
    Keyframe(f64),
}

impl Start {
    /// The source time that becomes time 0 of the copy.
    pub fn time(self) -> f64 {
        match self {
            Start::Beginning => 0.0,
            Start::Keyframe(time) => time,
        }
    }
}

/// What the picture of a video allows a copy to do.
#[derive(Clone, Debug, PartialEq)]
pub struct Stream {
    /// The codec as people know it (`H.264`, `VP9`…).
    pub codec: String,
    pub mp4: bool,
    pub matroska: bool,
    /// Why nothing copies this picture, when that is so.
    pub blocked: Option<String>,
    /// Presentation times of the keyframes, when the file has an index.
    pub keyframes: Option<Vec<f64>>,
    /// Seconds per frame.
    pub step: f64,
    /// When the picture ends.
    pub duration: f64,
    /// 8-bit 4:2:0 H.264 of a profile every Windows PC decodes.
    pub portable: bool,
    /// Formats the stored codec suits best: MP4 for the codecs it is made for.
    preferred: Format,
}

impl Stream {
    pub fn holds(&self, format: Format) -> bool {
        self.blocked.is_none()
            && match format {
                Format::Mp4 => self.mp4,
                Format::Matroska => self.matroska,
            }
    }

    /// The file type to offer first.
    pub fn preferred(&self) -> Format {
        self.preferred
    }

    /// Where a copy into `format` of the range starting at `from` starts, or why there is none.
    pub fn start(&self, format: Format, from: f64) -> std::result::Result<Start, Refusal> {
        if self.blocked.is_some() {
            return Err(Refusal::Codec(self.codec.clone()));
        }
        if !self.holds(format) {
            let other = if format == Format::Mp4 { Format::Matroska } else { Format::Mp4 };
            return Err(Refusal::Container(self.codec.clone(), other));
        }
        if from <= 1e-6 {
            return Ok(Start::Beginning);
        }
        let keyframes = self.keyframes.as_ref().ok_or(Refusal::Unindexed)?;
        let tolerance = (self.step / 2.0).min(0.05);
        if let Some(keyframe) = keyframes.iter().find(|time| (**time - from).abs() <= tolerance) {
            return Ok(Start::Keyframe(*keyframe));
        }
        let before = keyframes.iter().rev().find(|time| **time < from).or(keyframes.first()).copied().unwrap_or(0.0);
        let after = keyframes.iter().find(|time| **time > from).copied();
        Err(Refusal::Keyframe { before, after })
    }

    /// Whether a copy reaching `to` needs no cut at the end: `to` is within a frame of the
    /// end, as readers disagree that much on where a video ends.
    pub fn reaches_end(&self, to: f64) -> bool {
        to >= self.duration - self.step * 1.5
    }
}

fn video_track(demuxer: &dyn demux::Demuxer) -> Result<&Track> {
    demux::video_track(demuxer.tracks()).context("The file has no video")
}

/// The name of a codec for the export dialog.
fn codec_name(codec: &CodecId) -> String {
    match codec {
        CodecId::H264 => "H.264".into(),
        CodecId::Hevc => "HEVC".into(),
        CodecId::Av1 => "AV1".into(),
        CodecId::Vp8 => "VP8".into(),
        CodecId::Vp9 => "VP9".into(),
        CodecId::Mpeg2 => "MPEG-2".into(),
        CodecId::Mpeg4 => "MPEG-4 Part 2".into(),
        CodecId::Mjpeg => "Motion JPEG".into(),
        CodecId::ProRes => "ProRes".into(),
        other => other.tag().to_uppercase(),
    }
}

/// Looks at the picture of a video: its codec, the file types that hold it as it is and its
/// keyframes. Reads only the headers and the index (and a few packets of AVI files).
pub fn inspect(path: &Path) -> Result<Stream> {
    let mut demuxer = demux::open(path)?;
    let container = demuxer.container();
    let track = video_track(&*demuxer)?.clone();
    let from_mp4 = matches!(container, Container::Mp4 | Container::QuickTime);
    let blocked = |reason: &str| Some(reason.to_owned());
    let (mp4, matroska, mut blocked) = match (&track.codec, container) {
        (CodecId::H264 | CodecId::Hevc, Container::Avi) => (false, false, blocked("AVI keeps no display order for it")),
        (CodecId::Hevc, Container::MpegTs | Container::MpegPs) => (false, false, blocked("HEVC in MPEG streams")),
        (CodecId::H264 | CodecId::Hevc | CodecId::Av1, Container::Matroska | Container::WebM) if track.private.is_empty() => {
            (false, false, blocked("The file stores no decoder configuration"))
        }
        (CodecId::Av1 | CodecId::Vp9 | CodecId::Vp8, Container::Avi | Container::MpegTs | Container::MpegPs) => (false, false, blocked("Unusual container")),
        (CodecId::H264 | CodecId::Hevc | CodecId::Av1 | CodecId::Vp9 | CodecId::Mpeg4, _) => (true, true, None),
        // MP4 holds these too, but players expect them in Matroska unless they came in MP4.
        (CodecId::Vp8 | CodecId::Mpeg2 | CodecId::Mjpeg, _) => (from_mp4, true, None),
        (CodecId::ProRes, _) => (from_mp4, false, None),
        _ => (false, false, blocked("No copy for this codec")),
    };
    // Only the copy from MP4 to MP4 takes the turn of the picture along.
    let matroska = matroska && track.turn.is_none();
    if !track.turn.is_none() && !from_mp4 && blocked.is_none() {
        blocked = Some("Turned picture".into());
    }
    let mut portable = track.codec == CodecId::H264 && matches!(track.private.get(1), Some(66 | 77 | 100));
    if track.codec == CodecId::H264 && track.private.is_empty() && blocked.is_none() {
        // MPEG streams carry the parameter sets in band.
        demuxer.select(&[track.index]);
        if let Some(packet) = demuxer.read()? {
            portable = nal::annex_b(&packet.data).into_iter().find_map(nal::h264_sps).is_some_and(|sps| matches!(sps.profile, 66 | 77 | 100));
        }
    }
    if track.decode_order_times && blocked.is_none() && track.codec == CodecId::Mpeg4 {
        // DivX packs two pictures into one AVI chunk, which no other container keeps.
        demuxer.select(&[track.index]);
        for _ in 0..64 {
            let Some(packet) = demuxer.read()? else { break };
            if bits::mpeg4_vop(&packet.data).is_some_and(|(_, packed)| packed) {
                blocked = Some("Packed MPEG-4 bitstream".into());
                break;
            }
        }
    }
    let preferred = if mp4 && (from_mp4 || matches!(track.codec, CodecId::H264 | CodecId::Hevc | CodecId::Av1 | CodecId::Vp9 | CodecId::Mpeg4)) {
        Format::Mp4
    } else if matroska {
        Format::Matroska
    } else {
        Format::Mp4
    };
    let step = 1.0 / track.frame_rate.filter(|fps| *fps > 0.0).unwrap_or(25.0);
    Ok(Stream {
        codec: codec_name(&track.codec),
        mp4,
        matroska,
        blocked,
        keyframes: demuxer.keyframes(track.index),
        step,
        duration: demuxer.duration().or(track.duration).unwrap_or(0.0),
        portable,
        preferred,
    })
}

/// The container's own description of the picture track, kept as it is where the output is
/// of the same kind.
enum Native {
    Mp4 { entry: iso::SampleEntry, matrix: [i32; 9] },
    Mkv(Box<mkv::Track>),
    None,
}

impl Native {
    fn read(path: &Path, container: Container, index: usize) -> Result<Self> {
        let source = || -> Result<demux::Source> { demux::Source::new(File::open(crate::archive::simplified(path))?) };
        Ok(match container {
            Container::Mp4 | Container::QuickTime => {
                let file = iso::open(source()?).map_err(|error| anyhow::anyhow!("MP4: {error}"))?;
                let track = file.tracks.get(index).context("The video track is gone")?;
                ensure!(track.entries.len() == 1, "The video changes its description midway");
                let entry = track.entries.first().cloned().context("The video track has no description")?;
                Native::Mp4 { entry, matrix: track.matrix }
            }
            Container::Matroska | Container::WebM => {
                let options = mkv::OpenOptions { index: false, verify_crc: false };
                let demuxer = mkv::Demuxer::with_options(source()?, options).map_err(|error| anyhow::anyhow!("Matroska: {error}"))?;
                Native::Mkv(Box::new(demuxer.tracks().get(index).context("The video track is gone")?.clone()))
            }
            _ => Native::None,
        })
    }
}

/// H.273 code points of a colour description (2 = unspecified).
fn color_codes(color: &ColorInfo) -> (u8, u8, u8) {
    use super::video::color::{Matrix, Primaries, Transfer};
    let primaries = match color.primaries {
        Primaries::Bt709 => 1,
        Primaries::Bt470M => 4,
        Primaries::Bt601Pal => 5,
        Primaries::Bt601Ntsc => 6,
        Primaries::Film => 8,
        Primaries::Bt2020 => 9,
        Primaries::Xyz => 10,
        Primaries::DciP3 => 11,
        Primaries::DisplayP3 => 12,
        Primaries::Unspecified => 2,
    };
    let transfer = match color.transfer {
        Transfer::Sdr => 1,
        Transfer::Linear => 8,
        Transfer::Pq => 16,
        Transfer::Hlg => 18,
        Transfer::Unspecified => 2,
    };
    let matrix = match color.matrix {
        Matrix::Rgb => 0,
        Matrix::Bt709 => 1,
        Matrix::Fcc => 4,
        Matrix::Bt601 => 6,
        Matrix::Smpte240 => 7,
        Matrix::YCgCo => 8,
        Matrix::Bt2020Ncl => 9,
        Matrix::Bt2020Cl => 10,
        Matrix::Unspecified => 2,
    };
    (primaries, transfer, matrix)
}

/// The parts of a colour description both containers carry.
#[derive(Clone, Debug, Default)]
struct Colour {
    codes: Option<(u8, u8, u8)>,
    full_range: Option<bool>,
    mastering: Option<iso::MasteringDisplay>,
    light: Option<(u16, u16)>,
}

impl Colour {
    fn of(track: &Track, native: &Native) -> Self {
        match native {
            Native::Mp4 { entry, .. } => {
                let video = entry.video.as_ref();
                let (codes, full_range) = match video.and_then(|video| video.color.as_ref()) {
                    Some(iso::ColorInfo::Nclx { primaries, transfer, matrix, full_range }) => (Some((*primaries as u8, *transfer as u8, *matrix as u8)), Some(*full_range)),
                    Some(iso::ColorInfo::Nclc { primaries, transfer, matrix }) => (Some((*primaries as u8, *transfer as u8, *matrix as u8)), None),
                    _ => (None, None),
                };
                Colour { codes, full_range, mastering: video.and_then(|video| video.mastering_display), light: video.and_then(|video| video.content_light) }
            }
            Native::Mkv(source) => {
                let Some(colour) = source.video.as_ref().and_then(|video| video.colour.as_ref()) else { return Colour::default() };
                let code = |value: Option<u64>| value.map_or(2, |value| value.min(255) as u8);
                let codes = (colour.primaries.is_some() || colour.transfer_characteristics.is_some() || colour.matrix_coefficients.is_some())
                    .then(|| (code(colour.primaries), code(colour.transfer_characteristics), code(colour.matrix_coefficients)));
                let full_range = match colour.range {
                    Some(1) => Some(false),
                    Some(2) => Some(true),
                    _ => None,
                };
                let mastering = colour.mastering.as_ref().map(|mastering| {
                    let chroma = |value: f64| (value / 0.00002).round().clamp(0.0, 65_535.0) as u16;
                    let [red, green, blue] = mastering.primaries;
                    iso::MasteringDisplay {
                        primaries: [green, blue, red].map(|(x, y)| (chroma(x), chroma(y))),
                        white_point: (chroma(mastering.white_point.0), chroma(mastering.white_point.1)),
                        max_luminance: (mastering.luminance_max * 10_000.0).round() as u32,
                        min_luminance: (mastering.luminance_min * 10_000.0).round() as u32,
                    }
                });
                let light = colour.max_cll.map(|cll| (cll.min(65_535) as u16, colour.max_fall.unwrap_or(0).min(65_535) as u16));
                Colour { codes, full_range, mastering, light }
            }
            Native::None => Colour { codes: track.color.map(|color| color_codes(&color)), full_range: track.color.and_then(|color| color.full_range), ..Colour::default() },
        }
    }

    fn matroska(&self) -> Option<mkv::Colour> {
        if self.codes.is_none() && self.full_range.is_none() && self.mastering.is_none() && self.light.is_none() {
            return None;
        }
        let (primaries, transfer, matrix) = self.codes.unwrap_or((2, 2, 2));
        Some(mkv::Colour {
            matrix_coefficients: Some(u64::from(matrix)),
            range: Some(match self.full_range {
                Some(false) => 1,
                Some(true) => 2,
                None => 0,
            }),
            transfer_characteristics: Some(u64::from(transfer)),
            primaries: Some(u64::from(primaries)),
            max_cll: self.light.map(|(cll, _)| u64::from(cll)),
            max_fall: self.light.map(|(_, fall)| u64::from(fall)),
            mastering: self.mastering.map(|mastering| {
                let chroma = |value: u16| f64::from(value) * 0.00002;
                let [green, blue, red] = mastering.primaries;
                mkv::MasteringMetadata {
                    primaries: [red, green, blue].map(|(x, y)| (chroma(x), chroma(y))),
                    white_point: (chroma(mastering.white_point.0), chroma(mastering.white_point.1)),
                    luminance_max: f64::from(mastering.max_luminance) / 10_000.0,
                    luminance_min: f64::from(mastering.min_luminance) / 10_000.0,
                }
            }),
            ..mkv::Colour::default()
        })
    }
}

/// How packets of the source become packets of the copy.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Framing {
    AsStored,
    /// Annex B start codes to four-byte lengths (H.264 in MPEG streams).
    AnnexB,
}

impl Framing {
    fn apply(self, data: Arc<[u8]>) -> Arc<[u8]> {
        match self {
            Framing::AsStored => data,
            Framing::AnnexB => {
                let mut out = Vec::with_capacity(data.len() + 16);
                for unit in nal::annex_b(&data) {
                    out.extend_from_slice(&(unit.len() as u32).to_be_bytes());
                    out.extend_from_slice(unit);
                }
                out.into()
            }
        }
    }
}

/// The `avcC` of an Annex B stream, from the parameter sets of its first keyframe.
fn avcc_in_band(keyframe: &[u8]) -> Result<iso::AvcConfig> {
    let units = nal::annex_b(keyframe);
    let sets = |kind: u8| -> Vec<Vec<u8>> { units.iter().filter(|unit| unit.first().is_some_and(|byte| byte & 0x1F == kind)).map(|unit| unit.to_vec()).collect() };
    let (sps, pps) = (sets(7), sets(8));
    ensure!(!sps.is_empty() && !pps.is_empty(), "The first keyframe carries no parameter sets");
    let info = nal::h264_sps(&sps[0]).context("Unreadable sequence parameter set")?;
    let mut config = iso::AvcConfig::new(sps, pps, 4);
    config.ext = bits::avcc_extension(config.profile, info.chroma_format, info.bit_depth);
    Ok(config)
}

/// The `mp4v` sample entry of MPEG-4 Part 2 video: a visual sample entry with an `esds`,
/// written as raw bytes.
fn mp4v_entry(width: u16, height: u16, headers: &[u8]) -> iso::SampleEntry {
    let mut raw = vec![0u8; 6];
    raw.extend_from_slice(&1u16.to_be_bytes());
    raw.extend_from_slice(&[0; 16]);
    raw.extend_from_slice(&width.to_be_bytes());
    raw.extend_from_slice(&height.to_be_bytes());
    raw.extend_from_slice(&0x0048_0000u32.to_be_bytes());
    raw.extend_from_slice(&0x0048_0000u32.to_be_bytes());
    raw.extend_from_slice(&[0; 4]);
    raw.extend_from_slice(&1u16.to_be_bytes());
    raw.extend_from_slice(&[0; 32]);
    raw.extend_from_slice(&0x18u16.to_be_bytes());
    raw.extend_from_slice(&(-1i16).to_be_bytes());
    let descriptor = |tag: u8, body: &[u8]| -> Vec<u8> {
        let length = body.len() as u32;
        let mut out = vec![tag, 0x80 | (length >> 21) as u8 & 0x7F, 0x80 | (length >> 14) as u8 & 0x7F, 0x80 | (length >> 7) as u8 & 0x7F, length as u8 & 0x7F];
        out.extend_from_slice(body);
        out
    };
    let mut config = vec![0x20, 0x11, 0, 0, 0];
    config.extend_from_slice(&[0; 8]);
    config.extend(descriptor(5, headers));
    let mut es = vec![0, 1, 0];
    es.extend(descriptor(4, &config));
    es.extend(descriptor(6, &[2]));
    let esds = descriptor(3, &es);
    raw.extend_from_slice(&(esds.len() as u32 + 12).to_be_bytes());
    raw.extend_from_slice(b"esds");
    raw.extend_from_slice(&[0; 4]);
    raw.extend(esds);
    iso::SampleEntry {
        format: iso::FourCc(*b"mp4v"),
        data_reference_index: 1,
        codec: iso::CodecConfig::Unknown { fourcc: iso::FourCc(*b"mp4v"), raw },
        video: None,
        audio: None,
        bitrate: None,
    }
}

fn video_params(track: &Track, colour: &Colour, native: &Native) -> iso::VideoParams {
    let pixel_aspect = match native {
        Native::Mkv(source) => source.video.as_ref().map(|video| video.pixel_aspect()).filter(|(h, v)| h != v),
        _ => None,
    };
    iso::VideoParams {
        width: track.width.min(65_535) as u16,
        height: track.height.min(65_535) as u16,
        horiz_resolution: 0x0048_0000,
        vert_resolution: 0x0048_0000,
        frame_count: 1,
        depth: 0x18,
        color: colour.codes.map(|(primaries, transfer, matrix)| iso::ColorInfo::Nclx {
            primaries: u16::from(primaries),
            transfer: u16::from(transfer),
            matrix: u16::from(matrix),
            full_range: colour.full_range.unwrap_or(false),
        }),
        pixel_aspect,
        mastering_display: colour.mastering,
        content_light: colour.light,
        ..iso::VideoParams::default()
    }
}

/// The MP4 sample entry of the picture.
fn mp4_entry(track: &Track, native: &Native, colour: &Colour, framing: Framing, keyframe: &[u8], retag: bool) -> Result<iso::SampleEntry> {
    if let Native::Mp4 { entry, .. } = native {
        let mut entry = entry.clone();
        // Entries kept as raw bytes still need the picture size, for `tkhd` and the handler.
        if entry.video.is_none() {
            entry.video = Some(video_params(track, colour, native));
        }
        if retag && let Some(video) = &mut entry.video {
            let fresh = video_params(track, colour, native);
            (video.color, video.mastering_display, video.content_light) = (fresh.color, None, None);
        }
        return Ok(entry);
    }
    let error = |error: iso::Error| anyhow::anyhow!("Decoder configuration: {error}");
    let (format, codec) = match track.codec {
        CodecId::H264 if framing == Framing::AnnexB => (*b"avc1", iso::CodecConfig::Avc(avcc_in_band(keyframe)?)),
        CodecId::H264 => (*b"avc1", iso::CodecConfig::Avc(iso::AvcConfig::parse(&track.private).map_err(error)?)),
        CodecId::Hevc => (*b"hvc1", iso::CodecConfig::Hevc(iso::HevcConfig::parse(&track.private).map_err(error)?)),
        CodecId::Av1 => (*b"av01", iso::CodecConfig::Av1(iso::Av1Config::parse(&track.private).map_err(error)?)),
        CodecId::Vp9 => {
            let stream = bits::vp9_color(keyframe).context("The first VP9 frame is no keyframe")?;
            let (primaries, transfer, matrix) = colour.codes.unwrap_or((2, 2, stream.matrix));
            let fps = 1.0 / track.frame_rate.map_or(1.0 / 30.0, |fps| 1.0 / fps);
            let config = iso::VpcConfig {
                profile: stream.profile,
                level: bits::vp9_level(track.width, track.height, fps),
                bit_depth: stream.bit_depth,
                chroma_subsampling: stream.chroma_subsampling,
                full_range: colour.full_range.unwrap_or(stream.full_range),
                colour_primaries: primaries,
                transfer_characteristics: transfer,
                matrix_coefficients: if matrix == 2 { stream.matrix } else { matrix },
                codec_init: Vec::new(),
            };
            (*b"vp09", iso::CodecConfig::Vp9(config))
        }
        CodecId::Mpeg4 => {
            let headers = if track.private.is_empty() { bits::mpeg4_headers(keyframe).unwrap_or_default() } else { track.private.clone() };
            let mut entry = mp4v_entry(track.width.min(65_535) as u16, track.height.min(65_535) as u16, &headers);
            entry.video = Some(video_params(track, colour, native));
            return Ok(entry);
        }
        _ => bail!("MP4 cannot hold {} from this file", codec_name(&track.codec)),
    };
    Ok(iso::SampleEntry {
        format: iso::FourCc(format),
        data_reference_index: 1,
        codec,
        video: Some(video_params(track, colour, native)),
        audio: None,
        bitrate: None,
    })
}

/// The Matroska track of the picture.
fn matroska_track(track: &Track, native: &Native, colour: &Colour, framing: Framing, keyframe: &[u8], frame_ns: Option<u64>, retag: bool) -> Result<mkv::TrackSpec> {
    if let Native::Mkv(source) = native {
        let video = source.video.as_ref();
        let mut spec = mkv::TrackSpec::new(mkv::TrackKind::Video, source.codec_id.clone());
        spec.codec_private = source.codec_private.clone();
        spec.default_duration_ns = source.default_duration_ns;
        spec.video_size = Some(video.map_or((track.width, track.height), |video| (video.pixel_width, video.pixel_height)));
        spec.display_size = video.and_then(|video| match video.display_unit {
            0 => Some((video.display_width?, video.display_height?)),
            // A shape given as a ratio (unit 3) becomes a size in pixels, the only unit written.
            _ => stretched(video.pixel_width, video.pixel_height, video.pixel_aspect()),
        });
        spec.colour = if retag { colour.matroska() } else { video.and_then(|video| video.colour.clone()) };
        return Ok(spec);
    }
    let (id, private) = match track.codec {
        CodecId::H264 if framing == Framing::AnnexB => ("V_MPEG4/ISO/AVC", avcc_in_band(keyframe)?.to_bytes()),
        CodecId::H264 => ("V_MPEG4/ISO/AVC", track.private.clone()),
        CodecId::Hevc => ("V_MPEGH/ISO/HEVC", track.private.clone()),
        CodecId::Av1 => ("V_AV1", track.private.clone()),
        CodecId::Vp9 => ("V_VP9", Vec::new()),
        CodecId::Vp8 => ("V_VP8", Vec::new()),
        CodecId::Mpeg2 => ("V_MPEG2", track.private.clone()),
        CodecId::Mpeg4 => ("V_MPEG4/ISO/ASP", if track.private.is_empty() { bits::mpeg4_headers(keyframe).unwrap_or_default() } else { track.private.clone() }),
        CodecId::Mjpeg => ("V_MJPEG", Vec::new()),
        _ => bail!("Matroska copies of {} are not made", codec_name(&track.codec)),
    };
    ensure!(!private.is_empty() || !matches!(track.codec, CodecId::H264 | CodecId::Hevc | CodecId::Av1), "The decoder configuration is missing");
    let mut spec = mkv::TrackSpec::new(mkv::TrackKind::Video, id);
    spec.codec_private = private;
    spec.default_duration_ns = frame_ns;
    spec.video_size = Some((track.width, track.height));
    if let Some(aspect) = track.pixel_aspect {
        spec.display_size = stretched(track.width, track.height, aspect);
    }
    spec.colour = colour.matroska();
    Ok(spec)
}

/// The size a picture of pixels `h` wide and `v` high is shown at, when they are not square.
fn stretched(width: u32, height: u32, (h, v): (u32, u32)) -> Option<(u32, u32)> {
    (h > 0 && v > 0 && h != v).then(|| ((u64::from(width) * u64::from(h) / u64::from(v)) as u32, height))
}

/// Frame rates whose frames fall on an exact grid of 1/120 000 s, as fractions.
fn exact_rate(fps: f64) -> Option<(u64, u64)> {
    [(24_000, 1001), (30_000, 1001), (60_000, 1001), (24, 1), (25, 1), (30, 1), (48, 1), (50, 1), (60, 1), (120, 1)]
        .into_iter()
        .find(|(num, den)| (fps - *num as f64 / *den as f64).abs() < 0.002)
}

/// Rounded Matroska times back on the frame grid they were rounded from.
struct Grid(Option<(u64, u64)>);

impl Grid {
    fn snap(&self, time: f64) -> f64 {
        let Some((num, den)) = self.0 else { return time };
        let frames = (time * num as f64 / den as f64).round();
        let exact = frames * den as f64 / num as f64;
        if (time - exact).abs() < 0.000_6 { exact } else { time }
    }
}

/// A picture on its way to the muxer: presentation time in seconds of the source.
struct Picture {
    data: Arc<[u8]>,
    pts: f64,
    keyframe: bool,
    duration: f64,
}

/// Restores the display order of AVI video, whose chunks carry decoding times only, from the
/// picture types of MPEG-4 Part 2 and MPEG-2: B pictures are shown at once, every other one
/// after the B pictures that follow it.
struct Reorder {
    codec: CodecId,
    /// Decoding times seen, which in display order become presentation times.
    times: Vec<f64>,
    shown: usize,
    /// The anchor picture waiting for the next one, then the B pictures after it.
    waiting: Vec<(Packet, Option<f64>)>,
}

impl Reorder {
    fn push(&mut self, packet: Packet, out: &mut Vec<Picture>) {
        self.times.push(packet.pts);
        let kind = match self.codec {
            CodecId::Mpeg4 => bits::mpeg4_vop(&packet.data).map(|(kind, _)| kind),
            _ => bits::mpeg2_picture(&packet.data),
        };
        if kind == Some(bits::Picture::B) && !self.waiting.is_empty() {
            let time = self.next();
            self.waiting.push((packet, Some(time)));
            return;
        }
        self.flush(out);
        self.waiting.push((packet, None));
    }

    fn next(&mut self) -> f64 {
        let time = self.times[self.shown.min(self.times.len() - 1)];
        self.shown += 1;
        time
    }

    fn flush(&mut self, out: &mut Vec<Picture>) {
        if self.waiting.is_empty() {
            return;
        }
        let anchor = self.next();
        for (index, (packet, time)) in self.waiting.drain(..).enumerate() {
            let pts = if index == 0 { anchor } else { time.unwrap_or(anchor) };
            out.push(Picture { data: packet.data, pts, keyframe: packet.keyframe, duration: packet.duration });
        }
    }
}

/// How far decoding runs ahead of display at most, in pictures (H.264 and HEVC allow 16).
const LOOKAHEAD: usize = 34;

/// Decoding times for pictures in decoding order: the presentation times in ascending order,
/// so that the first picture shown is the first decoded and no edit list is needed.
#[derive(Default)]
struct Timing {
    waiting: VecDeque<(Picture, i64)>,
    times: BinaryHeap<Reverse<i64>>,
    last: Option<i64>,
    /// The shortest time a picture stayed, for the last one when it has no duration of its own:
    /// the one before it may have stood still for long.
    shortest: Option<i64>,
}

/// A picture ready for the muxer, its times in ticks of the output track.
struct Timed {
    data: Arc<[u8]>,
    pts: i64,
    dts: i64,
    duration: i64,
    keyframe: bool,
}

impl Timing {
    fn push(&mut self, picture: Picture, pts: i64, out: &mut VecDeque<Timed>, scale: f64) {
        self.times.push(Reverse(pts));
        self.waiting.push_back((picture, pts));
        while self.waiting.len() > LOOKAHEAD {
            self.release(out, scale);
        }
    }

    fn finish(&mut self, out: &mut VecDeque<Timed>, scale: f64) {
        while !self.waiting.is_empty() {
            self.release(out, scale);
        }
    }

    fn release(&mut self, out: &mut VecDeque<Timed>, scale: f64) {
        let Some((picture, pts)) = self.waiting.pop_front() else { return };
        let Reverse(earliest) = self.times.pop().unwrap_or(Reverse(pts));
        let dts = self.last.map_or(earliest, |last| earliest.max(last + 1));
        let duration = match self.times.peek() {
            Some(Reverse(next)) => (*next - dts).max(1),
            None if picture.duration > 0.0 => ((picture.duration * scale).round() as i64).max(1),
            None => self.shortest.unwrap_or(1),
        };
        self.last = Some(dts);
        // One tick is what pictures at the same time get.
        if duration > 1 {
            self.shortest = Some(self.shortest.map_or(duration, |shortest| shortest.min(duration)));
        }
        out.push_back(Timed { data: picture.data, pts, dts, duration, keyframe: picture.keyframe });
    }
}

type Output<'a> = BufWriter<&'a mut File>;

enum Writer<'a> {
    Mp4 { writer: iso::Mp4Writer<Output<'a>>, video: usize, audio: Option<usize> },
    Mkv(mkv::MkvWriter<Output<'a>>),
}

impl Writer<'_> {
    /// Writes the indexes and headers; true for MP4.
    fn finish(self) -> Result<bool> {
        match self {
            Writer::Mp4 { writer, .. } => {
                writer.finish().map_err(mp4_error)?.flush()?;
                Ok(true)
            }
            Writer::Mkv(writer) => {
                writer.finish().map_err(mkv_error)?.flush()?;
                Ok(false)
            }
        }
    }
}

/// The sound track of a copy: the first audio track of a file, from its start.
struct Sound {
    demuxer: Box<dyn demux::Demuxer>,
    track: Track,
    next: Option<Packet>,
}

impl Sound {
    fn open(path: &Path) -> Result<Self> {
        let mut demuxer = demux::open(path)?;
        let track = demuxer.tracks().iter().find(|track| track.kind == TrackKind::Audio).context("The sound has no audio track")?.clone();
        ensure!(track.codec == CodecId::Aac && !track.private.is_empty() && track.sample_rate > 0, "The sound is not AAC");
        demuxer.select(&[track.index]);
        let next = demuxer.read()?;
        Ok(Self { demuxer, track, next })
    }

    fn mp4_entry(&self) -> iso::SampleEntry {
        iso::SampleEntry {
            format: iso::FourCc(*b"mp4a"),
            data_reference_index: 1,
            codec: iso::CodecConfig::Aac(iso::AacConfig::from_asc(self.track.private.clone())),
            video: None,
            audio: Some(iso::AudioParams { channels: u32::from(self.track.channels.max(1)), sample_size: 16, sample_rate: f64::from(self.track.sample_rate), ..iso::AudioParams::default() }),
            bitrate: None,
        }
    }

    /// Writes the sound packets that start before `until` (seconds).
    fn write_until(&mut self, writer: &mut Writer, until: f64) -> Result<()> {
        while let Some(packet) = self.next.take() {
            if packet.pts > until {
                self.next = Some(packet);
                break;
            }
            let rate = f64::from(self.track.sample_rate);
            match writer {
                Writer::Mp4 { writer, audio: Some(audio), .. } => {
                    let duration = if packet.duration > 0.0 { (packet.duration * rate).round() as u32 } else { 1024 };
                    writer.write_sample(*audio, iso::WriteSample { data: &packet.data, duration, composition_offset: 0, is_sync: true }).map_err(mp4_error)?;
                }
                Writer::Mkv(writer) => {
                    let pts = (packet.pts.max(0.0) * 1e9).round() as i64;
                    writer.write_frame(1, pts, true, &packet.data, None).map_err(mkv_error)?;
                }
                Writer::Mp4 { audio: None, .. } => {}
            }
            self.next = self.demuxer.read()?;
        }
        Ok(())
    }
}

fn mp4_error(error: iso::Error) -> anyhow::Error {
    anyhow::anyhow!("MP4: {error}")
}

fn mkv_error(error: mkv::Error) -> anyhow::Error {
    anyhow::anyhow!("Matroska: {error}")
}

/// Ticks per second of the picture track of an MP4 copy: the source's own clock where it has
/// one, else one that holds every common frame rate and millisecond exactly.
fn mp4_timescale(track: &Track, container: Container) -> u32 {
    match container {
        Container::Mp4 | Container::QuickTime | Container::Avi => u32::try_from(track.time_base.1).unwrap_or(90_000).max(1),
        Container::MpegTs | Container::MpegPs => 90_000,
        Container::Matroska | Container::WebM => 120_000,
    }
}

/// Copies the picture of `source` from `start` up to `to` (source seconds; `None` for all of
/// it) with the first audio track of `sound` into `out` as `format`. Pictures that follow
/// `to` in decoding order but are needed by pictures before it are kept. `bt709` marks the
/// picture as BT.709 studio range, whatever the source says.
#[allow(clippy::too_many_arguments)]
pub fn copy(out: &mut File, format: Format, source: &Path, start: Start, to: Option<f64>, sound: Option<&Path>, bt709: bool, progress: &dyn Fn(f32) -> Result<()>) -> Result<()> {
    let mut demuxer = demux::open(source)?;
    let container = demuxer.container();
    let track = video_track(&*demuxer)?.clone();
    demuxer.select(&[track.index]);
    let grid = Grid(match container {
        Container::Matroska | Container::WebM => track.frame_rate.and_then(exact_rate),
        _ => None,
    });
    let origin = match start {
        Start::Beginning => 0.0,
        Start::Keyframe(time) => {
            let found = demuxer.seek(track.index, time)?;
            // The sound is mixed from `time` on: pictures from elsewhere would not match it.
            let tolerance = 0.5 / track.frame_rate.unwrap_or(25.0).max(1.0);
            ensure!((found - time).abs() <= tolerance, "The video has no keyframe at {time:.3} s");
            grid.snap(found)
        }
    };
    let framing = if matches!(container, Container::MpegTs | Container::MpegPs) && track.codec == CodecId::H264 { Framing::AnnexB } else { Framing::AsStored };
    let mut first = demuxer.read()?.context("The video has no pictures")?;
    if let Start::Keyframe(_) = start {
        ensure!(first.keyframe, "The copy does not start on a keyframe");
    }
    // The decoder configuration of streams that carry it in band comes from the raw keyframe.
    let keyframe = first.data.clone();
    first.data = framing.apply(first.data);
    let native = Native::read(source, container, track.index)?;
    let mut colour = Colour::of(&track, &native);
    if bt709 {
        colour = Colour { codes: Some((1, 1, 1)), full_range: Some(false), ..Colour::default() };
    }
    let frame_ns = track.frame_rate.filter(|fps| *fps > 0.0).map(|fps| (1e9 / fps).round() as u64);
    let mut sound = sound.map(Sound::open).transpose()?;
    let end = to.unwrap_or(f64::INFINITY);
    let length = to.or(demuxer.duration()).map_or(0.0, |end| end - origin).max(0.001);
    let buffered = BufWriter::with_capacity(1 << 20, &mut *out);
    let scale = match format {
        Format::Mp4 => f64::from(mp4_timescale(&track, container)),
        Format::Matroska => 1e9,
    };
    let mut writer = match format {
        Format::Mp4 => {
            let mut options = iso::WriterOptions::new(iso::Brand::Mp4);
            options.metadata.push(("©too".into(), "Dubline".into()));
            let mut writer = iso::Mp4Writer::new(buffered, options).map_err(mp4_error)?;
            let mut video_config = iso::TrackConfig::new(mp4_entry(&track, &native, &colour, framing, &keyframe, bt709)?, scale as u32);
            video_config.handler_name = Some("VideoHandler".into());
            let video = writer.add_track(video_config).map_err(mp4_error)?;
            let audio = match &sound {
                Some(sound) => Some(writer.add_track(iso::TrackConfig::new(sound.mp4_entry(), sound.track.sample_rate)).map_err(mp4_error)?),
                None => None,
            };
            Writer::Mp4 { writer, video, audio }
        }
        Format::Matroska => {
            let mut tracks = vec![matroska_track(&track, &native, &colour, framing, &keyframe, frame_ns, bt709)?];
            if let Some(sound) = &sound {
                let mut audio = mkv::TrackSpec::new(mkv::TrackKind::Audio, "A_AAC");
                audio.codec_private = sound.track.private.clone();
                audio.audio = Some((f64::from(sound.track.sample_rate), u64::from(sound.track.channels.max(1)), None));
                tracks.push(audio);
            }
            let timestamp_scale = match container {
                Container::Matroska | Container::WebM => track.time_base.0.max(1),
                _ => 1_000_000,
            };
            let options = mkv::MuxOptions { timestamp_scale, writing_app: "Dubline".into(), ..mkv::MuxOptions::default() };
            Writer::Mkv(mkv::MkvWriter::new(buffered, tracks, options).map_err(mkv_error)?)
        }
    };
    let mut reorder = (track.decode_order_times && matches!(track.codec, CodecId::Mpeg4 | CodecId::Mpeg2))
        .then(|| Reorder { codec: track.codec.clone(), times: Vec::new(), shown: 0, waiting: Vec::new() });
    let mut timing = Timing::default();
    let mut ready = VecDeque::new();
    let mut pictures = Vec::new();
    // Pictures shown after the end that later ones before the end may still need.
    let mut tail: Vec<Picture> = Vec::new();
    let mut past_keyframes = 0;
    let mut ended = false;
    let mut pending = Some(first);
    let mut written = 0usize;
    let mut first_dts = None;
    let mut reported = 0.0f32;
    while let Some(packet) = pending.take() {
        match &mut reorder {
            Some(reorder) => reorder.push(packet, &mut pictures),
            None => pictures.push(Picture { data: packet.data, pts: packet.pts, keyframe: packet.keyframe, duration: packet.duration }),
        }
        let upcoming = match demuxer.read()? {
            Some(mut packet) => {
                packet.data = framing.apply(packet.data);
                Some(packet)
            }
            None => None,
        };
        if upcoming.is_none()
            && let Some(reorder) = &mut reorder
        {
            reorder.flush(&mut pictures);
        }
        for mut picture in pictures.drain(..) {
            if ended {
                continue;
            }
            picture.pts = grid.snap(picture.pts);
            // Pictures shown before the keyframe a range starts on cannot be decoded without
            // what comes before it.
            if start != Start::Beginning && picture.pts < origin - 1e-6 {
                continue;
            }
            ensure!(format == Format::Mp4 || picture.pts >= -1e-6, "The video has pictures before its start");
            if picture.pts >= end - 1e-6 {
                // An open GOP shows pictures decoded after its keyframe before it: the copy
                // ends at the keyframe after that, or when no more can come.
                past_keyframes += usize::from(picture.keyframe);
                if past_keyframes >= 2 || tail.len() >= LOOKAHEAD {
                    ended = true;
                    continue;
                }
                tail.push(picture);
                continue;
            }
            past_keyframes = 0;
            for picture in tail.drain(..).chain(std::iter::once(picture)) {
                let pts = ((picture.pts - origin) * scale).round() as i64;
                timing.push(picture, pts, &mut ready, scale);
            }
        }
        if upcoming.is_none() || ended {
            timing.finish(&mut ready, scale);
        }
        while let Some(timed) = ready.pop_front() {
            if let Some(sound) = &mut sound {
                sound.write_until(&mut writer, timed.dts as f64 / scale)?;
            }
            match &mut writer {
                Writer::Mp4 { writer, video, .. } => {
                    // Decoding starts at 0: the offsets keep each picture at its own time.
                    let base = *first_dts.get_or_insert(timed.dts);
                    let duration = u32::try_from(timed.duration).context("A picture lasts too long")?;
                    let composition_offset = i32::try_from(timed.pts - (timed.dts - base)).context("Pictures are too far out of order")?;
                    writer.write_sample(*video, iso::WriteSample { data: &timed.data, duration, composition_offset, is_sync: timed.keyframe }).map_err(mp4_error)?;
                }
                Writer::Mkv(writer) => writer.write_frame(0, timed.pts, timed.keyframe, &timed.data, None).map_err(mkv_error)?,
            }
            written += 1;
            let done = ((timed.pts as f64 / scale) / length).clamp(0.0, 1.0) as f32;
            if done >= reported + 0.01 {
                reported = done;
                progress(done)?;
            }
        }
        if !ended {
            pending = upcoming;
        }
    }
    ensure!(written > 0, "The range holds no pictures");
    if let Some(sound) = &mut sound {
        sound.write_until(&mut writer, f64::INFINITY)?;
    }
    if writer.finish()? && let Native::Mp4 { matrix, .. } = native {
        rotate(out, matrix)?;
    }
    progress(1.0)?;
    Ok(())
}

/// Puts the rotation of the source's picture track on the copy's (its `tkhd` matrix), when it
/// only turns the picture by quarter turns.
fn rotate(file: &mut File, matrix: [i32; 9]) -> Result<()> {
    const IDENTITY: [i32; 9] = [0x10000, 0, 0, 0, 0x10000, 0, 0, 0, 0x4000_0000];
    let unit = |value: i32| matches!(value, 0 | 0x10000 | -0x10000);
    let turn = matrix[..2].iter().chain(&matrix[3..5]).all(|value| unit(*value)) && matrix[2] == 0 && matrix[5] == 0 && matrix[8] == 0x4000_0000;
    if matrix == IDENTITY || !turn {
        return Ok(());
    }
    let length = file.seek(SeekFrom::End(0))?;
    let header = |file: &mut File, at: u64| -> Result<(u64, [u8; 4], u64)> {
        let mut bytes = [0u8; 16];
        file.seek(SeekFrom::Start(at))?;
        file.read_exact(&mut bytes[..8])?;
        let mut size = u64::from(u32::from_be_bytes(bytes[..4].try_into()?));
        let mut body = 8;
        if size == 1 {
            file.read_exact(&mut bytes[8..])?;
            size = u64::from_be_bytes(bytes[8..].try_into()?);
            body = 16;
        }
        ensure!(size >= body, "Damaged box");
        Ok((size, bytes[4..8].try_into()?, body))
    };
    let find = |file: &mut File, mut at: u64, end: u64, kind: &[u8; 4]| -> Result<(u64, u64)> {
        while at + 8 <= end {
            let (size, found, body) = header(file, at)?;
            if &found == kind {
                return Ok((at + body, at + size));
            }
            at += size;
        }
        bail!("No {} box", String::from_utf8_lossy(kind))
    };
    let (moov, moov_end) = find(file, 0, length, b"moov")?;
    let (trak, trak_end) = find(file, moov, moov_end, b"trak")?;
    let (tkhd, _) = find(file, trak, trak_end, b"tkhd")?;
    let mut version = [0u8; 1];
    file.seek(SeekFrom::Start(tkhd))?;
    file.read_exact(&mut version)?;
    let at = tkhd + if version[0] == 1 { 52 } else { 40 };
    file.seek(SeekFrom::Start(at))?;
    let bytes: Vec<u8> = matrix.iter().flat_map(|value| value.to_be_bytes()).collect();
    file.write_all(&bytes)?;
    file.seek(SeekFrom::End(0))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn picture(pts: f64) -> Picture {
        Picture { data: Arc::from(&[0u8][..]), pts, keyframe: false, duration: 0.0 }
    }

    #[test]
    fn decoding_times_are_the_sorted_presentation_times() {
        // I0 P3 B1 B2 P6 B4 B5 at one tick per picture.
        let mut timing = Timing::default();
        let mut out = VecDeque::new();
        for pts in [0, 3, 1, 2, 6, 4, 5] {
            timing.push(picture(pts as f64), pts, &mut out, 1.0);
        }
        timing.finish(&mut out, 1.0);
        let times: Vec<(i64, i64, i64)> = out.iter().map(|timed| (timed.pts, timed.dts, timed.duration)).collect();
        assert_eq!(times, [(0, 0, 1), (3, 1, 1), (1, 2, 1), (2, 3, 1), (6, 4, 1), (4, 5, 1), (5, 6, 1)]);
    }

    #[test]
    fn avi_pictures_get_their_display_times_back() {
        // Decoding order I P B B P B: shown as I B B P B P.
        let mut reorder = Reorder { codec: CodecId::Mpeg2, times: Vec::new(), shown: 0, waiting: Vec::new() };
        let mut out = Vec::new();
        let picture = |kind: u8, index: u32| Packet {
            track: 0,
            pts: f64::from(index),
            dts: None,
            duration: 1.0,
            keyframe: kind == 1,
            data: Arc::from(&[0, 0, 1, 0, 0, kind << 3, 0][..]),
        };
        for (index, kind) in [1u8, 2, 3, 3, 2, 3].into_iter().enumerate() {
            reorder.push(picture(kind, index as u32), &mut out);
        }
        reorder.flush(&mut out);
        let times: Vec<f64> = out.iter().map(|picture| picture.pts).collect();
        assert_eq!(times, [0.0, 3.0, 1.0, 2.0, 5.0, 4.0]);
    }

    #[test]
    fn rounded_matroska_times_return_to_the_frame_grid() {
        let grid = Grid(exact_rate(23.976));
        assert_eq!(grid.snap(0.042), 1001.0 / 24_000.0);
        assert_eq!((grid.snap(1.001) * 120_000.0).round(), 120_120.0);
        // Times off the grid stay as they are.
        assert_eq!(grid.snap(0.02), 0.02);
        assert_eq!(Grid(None).snap(0.042), 0.042);
    }

    #[test]
    fn ranges_copy_from_their_keyframe() {
        let stream = Stream {
            codec: "H.264".into(),
            mp4: true,
            matroska: true,
            blocked: None,
            keyframes: Some(vec![0.0, 2.0, 4.0]),
            step: 1.0 / 24.0,
            duration: 6.0,
            portable: true,
            preferred: Format::Mp4,
        };
        assert_eq!(stream.start(Format::Mp4, 0.0), Ok(Start::Beginning));
        assert_eq!(stream.start(Format::Mp4, 2.01), Ok(Start::Keyframe(2.0)));
        assert_eq!(stream.start(Format::Matroska, 3.0), Err(Refusal::Keyframe { before: 2.0, after: Some(4.0) }));
        let vp8 = Stream { codec: "VP8".into(), mp4: false, preferred: Format::Matroska, ..stream.clone() };
        assert_eq!(vp8.start(Format::Mp4, 0.0), Err(Refusal::Container("VP8".into(), Format::Matroska)));
        let unindexed = Stream { keyframes: None, ..stream };
        assert_eq!(unindexed.start(Format::Mp4, 2.0), Err(Refusal::Unindexed));
        assert!(unindexed.reaches_end(5.95) && !unindexed.reaches_end(5.9));
    }

    const QUARTER_TURN: [i32; 9] = [0, 0x10000, 0, -0x10000, 0, 0, 180 << 16, 0, 0x4000_0000];

    fn element(kind: &[u8; 4], data: &[u8]) -> Vec<u8> {
        [&(data.len() as u32 + 8).to_be_bytes()[..], kind, data].concat()
    }

    /// A file with media before its header, and where the matrix of its picture track is.
    /// `version` is that of the track header, whose times take 8 bytes in version 1.
    fn movie(version: u8, long_media: bool) -> (Vec<u8>, usize) {
        let times = if version == 1 { 32 } else { 20 };
        let track_header = [&[version, 0, 0, 7][..], &vec![0xEE; times], &[0xEE; 16], &[0x5A; 36], &[0xEE; 8]].concat();
        // The bytes of a `tkhd` in the media must not be taken for the box.
        let media = element(b"tkhd", &[0x5A; 60]);
        let media = if long_media {
            [&1u32.to_be_bytes()[..], b"mdat", &(media.len() as u64 + 16).to_be_bytes(), &media].concat()
        } else {
            element(b"mdat", &media)
        };
        let track = element(b"trak", &[element(b"tref", &[1; 9]), element(b"tkhd", &track_header), element(b"mdia", &[2; 5])].concat());
        let sound = element(b"trak", &element(b"tkhd", &track_header));
        let file = [element(b"ftyp", b"isom\0\0\0\0"), media, element(b"moov", &[element(b"mvhd", &[3; 100]), track, sound].concat())].concat();
        let header = file.windows(track_header.len()).position(|window| window == track_header).unwrap();
        (file, header + 4 + times + 16)
    }

    fn rotated(bytes: &[u8], matrix: [i32; 9]) -> Result<Vec<u8>> {
        let mut file = tempfile::tempfile()?;
        file.write_all(bytes)?;
        rotate(&mut file, matrix)?;
        // What is written next goes to the end.
        assert_eq!(file.stream_position()?, file.metadata()?.len());
        let mut out = Vec::new();
        file.seek(SeekFrom::Start(0))?;
        file.read_to_end(&mut out)?;
        Ok(out)
    }

    #[test]
    fn a_quarter_turn_goes_into_both_kinds_of_track_header() -> Result<()> {
        for (version, long_media) in [(0, false), (1, false), (0, true), (1, true)] {
            let (bytes, at) = movie(version, long_media);
            let mut expected = bytes.clone();
            let matrix: Vec<u8> = QUARTER_TURN.iter().flat_map(|value| value.to_be_bytes()).collect();
            expected[at..at + 36].copy_from_slice(&matrix);
            assert!(rotated(&bytes, QUARTER_TURN)? == expected, "version {version}, long media {long_media}");
        }
        Ok(())
    }

    #[test]
    fn a_matrix_that_is_not_a_plain_turn_is_left_out() -> Result<()> {
        let (bytes, _) = movie(0, false);
        const ONE: i32 = 0x10000;
        for matrix in [
            [ONE, 0, 0, 0, ONE, 0, 0, 0, 0x4000_0000],
            // Scaled, slanted, in perspective and damaged.
            [ONE * 2, 0, 0, 0, ONE, 0, 0, 0, 0x4000_0000],
            [ONE, ONE / 2, 0, 0, ONE, 0, 0, 0, 0x4000_0000],
            [0, ONE, 5, -ONE, 0, 0, 0, 0, 0x4000_0000],
            [0, ONE, 0, -ONE, 0, 0, 0, 0, 0],
        ] {
            assert!(rotated(&bytes, matrix)? == bytes, "{matrix:?}");
        }
        // A file without the header says so instead of being written into.
        assert!(rotated(&element(b"mdat", &[0; 30]), QUARTER_TURN).is_err());
        Ok(())
    }
}
