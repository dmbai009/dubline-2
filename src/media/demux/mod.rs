//! Containers: the tracks of a media file and their compressed packets, for the in-app
//! decoders. Matroska/WebM, MP4/MOV (fragmented MP4 too), AVI (OpenDML too) and MPEG
//! transport and program streams, read through the `filmcraft` demuxers.
//!
//! Times are seconds (`f64`) everywhere: packet and track times, durations, seek targets.
//! A packet's `pts` is its presentation time on the file's timeline (MP4 edit lists applied),
//! so the video and audio of one file line up as a player shows them.
use crate::media::video::{ColorInfo, Turn, nal, square_size};
use anyhow::{Context, Result, bail};
use std::fs::File;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::Path;
use std::sync::Arc;

mod avi;
mod mkv;
mod mp4;
mod ts;

/// What a track carries.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum TrackKind {
    Video,
    Audio,
    Subtitle,
    #[default]
    Other,
}

/// A codec, as far as the containers name it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub enum CodecId {
    H264,
    Hevc,
    Av1,
    Vp8,
    Vp9,
    /// MPEG-1 and MPEG-2 video (one decoder reads both).
    Mpeg2,
    /// MPEG-4 Part 2 (Simple and Advanced Simple: XviD, DivX 4+).
    Mpeg4,
    Mjpeg,
    ProRes,
    Aac,
    Mp3,
    /// MPEG audio layers I and II.
    Mp2,
    Opus,
    Vorbis,
    Flac,
    Alac,
    Ac3,
    Eac3,
    Dts,
    TrueHd,
    Pcm,
    /// Text or bitmap subtitles.
    Subtitle,
    /// Anything else, by the container's name for it (a FourCC or a Matroska CodecID).
    Other(String),
    #[default]
    Unknown,
}

impl CodecId {
    /// The short tag kept in projects and used by [`crate::media::codecs`] (`h264`, `hevc`…).
    pub fn tag(&self) -> String {
        match self {
            CodecId::H264 => "h264",
            CodecId::Hevc => "hevc",
            CodecId::Av1 => "av1",
            CodecId::Vp8 => "vp8",
            CodecId::Vp9 => "vp9",
            CodecId::Mpeg2 => "mpeg2",
            CodecId::Mpeg4 => "mpeg4",
            CodecId::Mjpeg => "mjpeg",
            CodecId::ProRes => "prores",
            CodecId::Aac => "aac",
            CodecId::Mp3 => "mp3",
            CodecId::Mp2 => "mp2",
            CodecId::Opus => "opus",
            CodecId::Vorbis => "vorbis",
            CodecId::Flac => "flac",
            CodecId::Alac => "alac",
            CodecId::Ac3 => "ac3",
            CodecId::Eac3 => "eac3",
            CodecId::Dts => "dts",
            CodecId::TrueHd => "truehd",
            CodecId::Pcm => "pcm",
            CodecId::Subtitle => "subtitle",
            CodecId::Other(name) => return name.trim().to_ascii_lowercase(),
            CodecId::Unknown => "unknown",
        }
        .into()
    }

    /// Names a video codec from an AVI / Matroska VfW FourCC.
    pub(crate) fn from_fourcc(fourcc: [u8; 4]) -> CodecId {
        let upper: Vec<u8> = fourcc.iter().map(u8::to_ascii_uppercase).collect();
        match &upper[..] {
            b"H264" | b"X264" | b"AVC1" | b"DAVC" | b"VSSH" => CodecId::H264,
            b"HEVC" | b"H265" | b"HVC1" | b"HEV1" | b"X265" => CodecId::Hevc,
            b"AV01" => CodecId::Av1,
            b"VP80" => CodecId::Vp8,
            b"VP90" => CodecId::Vp9,
            b"XVID" | b"DIVX" | b"DX50" | b"FMP4" | b"MP4V" | b"M4S2" | b"MP4S" | b"3IV2" | b"DIV4" | b"DIV5" | b"DIV6" | b"BLZ0" | b"XVIX" => {
                CodecId::Mpeg4
            }
            b"MJPG" | b"AVRN" | b"LJPG" | b"JPGL" | b"DMB1" => CodecId::Mjpeg,
            b"MPG2" | b"MPG1" | b"MPEG" | b"MX3P" | b"MX5P" | b"MMES" | b"\x02\0\0\x10" | b"\x01\0\0\x10" => CodecId::Mpeg2,
            _ => CodecId::Other(String::from_utf8_lossy(&fourcc).trim_matches(['\0', ' ']).to_owned()),
        }
    }

    /// Names an audio codec from a WAVEFORMATEX format tag.
    pub(crate) fn from_format_tag(tag: u16) -> CodecId {
        match tag {
            0x0001 | 0x0003 | 0xFFFE => CodecId::Pcm,
            0x0055 => CodecId::Mp3,
            0x0050 => CodecId::Mp2,
            0x00FF | 0x1600 | 0x1610 | 0x706D => CodecId::Aac,
            0x2000 => CodecId::Ac3,
            0x2001 => CodecId::Dts,
            0xF1AC => CodecId::Flac,
            0x704F => CodecId::Opus,
            other => CodecId::Other(format!("0x{other:04x}")),
        }
    }
}

/// The container format of a file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Container {
    Matroska,
    WebM,
    Mp4,
    QuickTime,
    Avi,
    MpegTs,
    MpegPs,
}

/// One track of a file.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Track {
    /// Position in [`Demuxer::tracks`]; [`Packet::track`] refers to it.
    pub index: usize,
    /// The container's own number: Matroska TrackNumber, MP4 track_ID, AVI stream number, TS PID.
    pub id: u32,
    pub kind: TrackKind,
    pub codec: CodecId,
    /// The codec configuration the container stores: `avcC`, `hvcC`, `av1C`, `vpcC`, an
    /// AudioSpecificConfig, MPEG-4 Part 2 or MPEG-2 sequence headers (AVI and Matroska
    /// extradata), Vorbis or Opus headers. Empty when the stream carries it in band (TS).
    pub private: Vec<u8>,
    /// The FourCC or codec name the container uses, for messages.
    pub codec_name: String,
    /// The size of the pictures as they are stored: neither turned nor squared.
    pub width: u32,
    pub height: u32,
    /// Width to height of a pixel, when the file says.
    pub pixel_aspect: Option<(u32, u32)>,
    /// How the stored pictures are turned to stand upright (phones film on their side).
    pub turn: Turn,
    /// Frames per second the container declares (or measured from the first timestamps).
    pub frame_rate: Option<f64>,
    pub sample_rate: u32,
    pub channels: u16,
    /// ISO 639-2 or BCP 47, empty when unknown.
    pub language: String,
    pub name: String,
    /// The container's time base: seconds per tick as `(numerator, denominator)`.
    pub time_base: (u64, u64),
    /// Colour description of the container (Matroska Colour, MP4 `colr`), when it has one.
    /// Decoders prefer what the bitstream says.
    pub color: Option<ColorInfo>,
    pub default: bool,
    pub forced: bool,
    /// How long the track lasts, when known.
    pub duration: Option<f64>,
    /// Packet times count frames in decoding order (AVI): decoders hand them out to frames in
    /// display order instead of keeping each with its packet's picture.
    pub decode_order_times: bool,
    /// Where the presentation of the track ends (an MP4 edit list): what decodes past it is
    /// not played.
    pub end: Option<f64>,
    /// How uncompressed audio samples are stored.
    pub pcm: Option<PcmFormat>,
}

impl Track {
    /// The size the pictures are shown at: upright, with square pixels.
    pub fn shown_size(&self) -> (u32, u32) {
        self.turn.size(square_size((self.width, self.height), self.pixel_aspect))
    }

    /// Whether the pictures are not shown just as they are stored.
    pub fn is_shaped(&self) -> bool {
        !self.turn.is_none() || square_size((self.width, self.height), self.pixel_aspect) != (self.width, self.height)
    }
}

/// The pixel shape a codec configuration states, for files whose container states none.
fn stream_aspect(codec: &CodecId, private: &[u8]) -> Option<(u32, u32)> {
    let sets = |config: Option<nal::Config>| config.map(|config| config.parameter_sets).unwrap_or_default();
    match codec {
        CodecId::H264 => sets(nal::avcc(private)).iter().find_map(|unit| nal::h264_sps(unit)),
        CodecId::Hevc => sets(nal::hvcc(private)).iter().find_map(|unit| nal::hevc_sps(unit)),
        _ => None,
    }?
    .pixel_aspect
}

/// Preview, codec selection and export must use the same camera angle.
pub(super) fn video_track(tracks: &[Track]) -> Option<&Track> {
    let mut video = tracks.iter().filter(|track| track.kind == TrackKind::Video);
    let first = video.next()?;
    if first.default { Some(first) } else { video.find(|track| track.default).or(Some(first)) }
}

/// The sample layout of uncompressed audio: interleaved, every channel `bits` wide.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PcmFormat {
    pub bits: u16,
    pub float: bool,
    pub big_endian: bool,
    /// Signed integers (8-bit WAVE samples are unsigned).
    pub signed: bool,
}

/// One compressed frame (video) or block of frames (audio) of a track.
#[derive(Clone, Debug, PartialEq)]
pub struct Packet {
    /// The track's [`Track::index`].
    pub track: usize,
    /// Presentation time in seconds.
    pub pts: f64,
    /// Decoding time in seconds, when the container has it (MP4, TS).
    pub dts: Option<f64>,
    /// Seconds; 0 when unknown.
    pub duration: f64,
    /// Decoding can start here.
    pub keyframe: bool,
    pub data: Arc<[u8]>,
}

/// Reads the packets of a media file.
pub trait Demuxer: Send {
    fn container(&self) -> Container;
    fn tracks(&self) -> &[Track];
    /// Restricts [`Demuxer::read`] to these tracks (all by default); demuxers that can skip the
    /// data of other tracks do.
    fn select(&mut self, tracks: &[usize]);
    /// The next packet of the selected tracks in file order, `None` at the end.
    fn read(&mut self) -> Result<Option<Packet>>;
    /// Moves to the keyframe of `track` whose presentation time is at or before `time` (or the
    /// track's first keyframe) and returns that keyframe's time. The next [`Demuxer::read`]
    /// returns that keyframe.
    fn seek(&mut self, track: usize, time: f64) -> Result<f64>;
    /// How long the file lasts, also when its headers do not say.
    fn duration(&self) -> Option<f64>;
    /// Presentation times of the keyframes of `track`, ascending, when the file has an index.
    fn keyframes(&self, track: usize) -> Option<Vec<f64>>;
    /// Seconds of decoded audio at the end of the packet [`Demuxer::read`] returned last that
    /// are not played (Matroska `DiscardPadding`, the encoder's padding of the last frame).
    fn discard_padding(&self) -> f64 {
        0.0
    }
}

/// Opens a media file with the demuxer its first bytes call for. A demuxer that panics on a
/// damaged file reports an error instead, and reads nothing more.
pub fn open(path: &Path) -> Result<Box<dyn Demuxer>> {
    let demuxer = catch_unwind(AssertUnwindSafe(|| open_unshielded(path))).unwrap_or_else(|_| Err(damaged()))?;
    Ok(Box::new(Shielded { inner: demuxer, broken: false }))
}

fn damaged() -> anyhow::Error {
    anyhow::anyhow!("The media file is damaged")
}

fn open_unshielded(path: &Path) -> Result<Box<dyn Demuxer>> {
    let file = File::open(crate::archive::simplified(path)).context("Media file is unavailable")?;
    let source = Source::new(file)?;
    let mut head = [0u8; 4096];
    let length = read_head(&source, &mut head)?;
    let container = sniff(&head[..length]).context("Unknown media container")?;
    let demuxer: Box<dyn Demuxer> = match container {
        Container::Matroska | Container::WebM => Box::new(mkv::Mkv::open(source, container)?),
        Container::Mp4 | Container::QuickTime => Box::new(mp4::Mp4::open(source, container)?),
        Container::Avi => Box::new(avi::Avi::open(source)?),
        Container::MpegTs | Container::MpegPs => Box::new(ts::Ts::open(source, container)?),
    };
    Ok(demuxer)
}

/// Turns panics of a demuxer into errors.
struct Shielded {
    inner: Box<dyn Demuxer>,
    broken: bool,
}

impl Shielded {
    fn guard<T>(&mut self, call: impl FnOnce(&mut dyn Demuxer) -> Result<T>) -> Result<T> {
        if self.broken {
            return Err(damaged());
        }
        let inner = &mut *self.inner;
        catch_unwind(AssertUnwindSafe(|| call(inner))).unwrap_or_else(|_| {
            self.broken = true;
            Err(damaged())
        })
    }
}

impl Demuxer for Shielded {
    fn container(&self) -> Container {
        self.inner.container()
    }
    fn tracks(&self) -> &[Track] {
        self.inner.tracks()
    }
    fn select(&mut self, tracks: &[usize]) {
        self.inner.select(tracks);
    }
    fn read(&mut self) -> Result<Option<Packet>> {
        self.guard(|inner| inner.read())
    }
    fn seek(&mut self, track: usize, time: f64) -> Result<f64> {
        self.guard(|inner| inner.seek(track, time))
    }
    fn duration(&self) -> Option<f64> {
        self.inner.duration()
    }
    fn keyframes(&self, track: usize) -> Option<Vec<f64>> {
        catch_unwind(AssertUnwindSafe(|| self.inner.keyframes(track))).ok().flatten()
    }
    fn discard_padding(&self) -> f64 {
        self.inner.discard_padding()
    }
}

fn read_head(source: &Source, head: &mut [u8]) -> Result<usize> {
    let length = source.size().min(head.len() as u64) as usize;
    source.read_exact_at(0, &mut head[..length])?;
    Ok(length)
}

/// Fails on a file that would take Windows' own reader down, and the program with it.
pub(crate) fn check(path: &Path) -> Result<()> {
    mp4::check(&Source::new(File::open(crate::archive::simplified(path)).context("Media file is unavailable")?)?)
}

/// The container of a file.
pub fn container(path: &Path) -> Option<Container> {
    let source = Source::new(File::open(crate::archive::simplified(path)).ok()?).ok()?;
    let mut head = [0u8; 4096];
    let length = read_head(&source, &mut head).ok()?;
    sniff(&head[..length])
}

/// The container of a file from its first bytes.
pub fn sniff(head: &[u8]) -> Option<Container> {
    if head.starts_with(&[0x1A, 0x45, 0xDF, 0xA3]) {
        let webm = head.windows(4).take(64).any(|window| window == b"webm");
        return Some(if webm { Container::WebM } else { Container::Matroska });
    }
    if filmcraft_avi::sniff(head) {
        return Some(Container::Avi);
    }
    if head.len() >= 8 && matches!(&head[4..8], b"ftyp" | b"moov" | b"mdat" | b"free" | b"skip" | b"wide" | b"styp" | b"pnot") {
        let quicktime = &head[4..8] == b"ftyp" && head.get(8..12) == Some(b"qt  ");
        return Some(if quicktime { Container::QuickTime } else { Container::Mp4 });
    }
    match filmcraft_mpegts::sniff(head)? {
        filmcraft_mpegts::Format::Ts { .. } => Some(Container::MpegTs),
        filmcraft_mpegts::Format::Ps { .. } => Some(Container::MpegPs),
    }
}

/// A file read at offsets, shared by the demuxer crates (each declares its own trait).
#[derive(Clone)]
pub(crate) struct Source {
    file: Arc<File>,
    length: u64,
}

impl Source {
    pub fn new(file: File) -> Result<Self> {
        let length = file.metadata()?.len();
        Ok(Self { file: Arc::new(file), length })
    }

    pub fn size(&self) -> u64 {
        self.length
    }

    pub fn read_exact_at(&self, mut offset: u64, mut buf: &mut [u8]) -> std::io::Result<()> {
        if offset.saturating_add(buf.len() as u64) > self.length {
            return Err(std::io::ErrorKind::UnexpectedEof.into());
        }
        while !buf.is_empty() {
            #[cfg(windows)]
            let read = std::os::windows::fs::FileExt::seek_read(&*self.file, buf, offset)?;
            #[cfg(unix)]
            let read = std::os::unix::fs::FileExt::read_at(&*self.file, buf, offset)?;
            if read == 0 {
                return Err(std::io::ErrorKind::UnexpectedEof.into());
            }
            offset += read as u64;
            buf = &mut buf[read..];
        }
        Ok(())
    }
}

macro_rules! byte_source {
    ($($krate:ident),*) => {$(
        impl $krate::ByteSource for Source {
            fn len(&self) -> u64 {
                self.length
            }
            fn read_at(&self, offset: u64, buf: &mut [u8]) -> std::io::Result<()> {
                self.read_exact_at(offset, buf)
            }
        }
    )*};
}
byte_source!(filmcraft_avi, filmcraft_mpegts, filmcraft_matroska, filmcraft_isobmff);

/// Frames per second from presentation times in any order: the mean of the steps near the median,
/// snapped to common rates.
pub(crate) fn rate_from_times(times: &[f64]) -> Option<f64> {
    let mut sorted: Vec<f64> = times.iter().copied().filter(|time| time.is_finite()).collect();
    if sorted.len() < 3 {
        return None;
    }
    sorted.sort_by(f64::total_cmp);
    let mut steps: Vec<f64> = sorted.windows(2).map(|pair| pair[1] - pair[0]).filter(|step| *step > 1e-6).collect();
    steps.sort_by(f64::total_cmp);
    let median = *steps.get(steps.len() / 2)?;
    let within = |least: f64, most: f64| steps.iter().copied().filter(|step| (least..=most).contains(&(step / median))).collect::<Vec<f64>>();
    // Rounded times jitter (42, 41, 42 ms), and a dropped picture makes a step twice as long.
    let close = within(0.75, 1.25);
    // Film on DVD shows its pictures for two and three fields in turn, about as many of each:
    // neither of these steps is the rate, their mean is. A few pictures held for longer, as
    // phones do in low light, leave the rate as it is.
    let turns = within(0.6, 1.6);
    let close = if (turns.len() - close.len()) * 5 > steps.len() * 2 { turns } else { close };
    let step = close.iter().sum::<f64>() / close.len().max(1) as f64;
    snap_rate(1.0 / step)
}

/// A frame rate, snapped to a common one when within half a percent.
pub(crate) fn snap_rate(fps: f64) -> Option<f64> {
    let nearest = [23.976, 24.0, 25.0, 29.97, 30.0, 48.0, 50.0, 59.94, 60.0, 120.0]
        .into_iter()
        .min_by(|a, b| (fps - a).abs().total_cmp(&(fps - b).abs()))
        .unwrap_or(fps);
    let fps = if (fps - nearest).abs() < nearest * 0.005 { nearest } else { fps };
    (1.0..=480.0).contains(&fps).then_some(fps)
}

/// Fails on tracks a decoder could not survive: absurd sizes from damaged headers.
pub(crate) fn check_size(track: &Track) -> Result<()> {
    if track.kind == TrackKind::Video && (track.width > 16_384 || track.height > 16_384) {
        bail!("Unsupported video dimensions");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn knows_containers_by_their_first_bytes() {
        let mkv = [0x1A, 0x45, 0xDF, 0xA3, 0x9F, 0x42, 0x86, 0x81, 0x01, 0x42, 0x82, 0x84, b'w', b'e', b'b', b'm'];
        assert_eq!(sniff(&mkv), Some(Container::WebM));
        assert_eq!(sniff(b"\0\0\0\x18ftypisom\0\0\x02\0"), Some(Container::Mp4));
        assert_eq!(sniff(b"\0\0\0\x14ftypqt  \0\0\x02\0"), Some(Container::QuickTime));
        assert_eq!(sniff(b"RIFF\0\0\0\0AVI LIST"), Some(Container::Avi));
        assert_eq!(sniff(b"RIFF\0\0\0\0WAVEfmt "), None);
        assert_eq!(sniff(b"not a video"), None);
    }

    #[test]
    fn names_fourccs() {
        assert_eq!(CodecId::from_fourcc(*b"XVID"), CodecId::Mpeg4);
        assert_eq!(CodecId::from_fourcc(*b"h264"), CodecId::H264);
        assert_eq!(CodecId::from_fourcc(*b"MJPG"), CodecId::Mjpeg);
        assert_eq!(CodecId::from_fourcc(*b"DIV3").tag(), "div3");
        assert_eq!(CodecId::from_format_tag(0x55), CodecId::Mp3);
    }

    #[test]
    fn measures_rates_from_times() {
        let times: Vec<f64> = (0..48).map(|frame| f64::from(frame) * 1001.0 / 24_000.0).collect();
        assert_eq!(rate_from_times(&times), Some(23.976));
        let rounded: Vec<f64> = (0..48).map(|frame| (f64::from(frame) / 25.0 * 1000.0).round() / 1000.0).collect();
        assert_eq!(rate_from_times(&rounded), Some(25.0));
        assert_eq!(rate_from_times(&[0.0, 1.0]), None);
        let dropped: Vec<f64> = (0..40).filter(|frame| frame % 9 != 5).map(|frame| f64::from(frame) / 25.0).collect();
        assert_eq!(rate_from_times(&dropped), Some(25.0));
        for shown_longer in [0, 1] {
            let film: Vec<f64> = (0..48).map(|frame| f64::from(frame * 5 / 2 + shown_longer * (frame % 2)) * 1001.0 / 60_000.0).collect();
            assert!(rate_from_times(&film).is_some_and(|rate| (rate - 23.976).abs() < 0.15), "{:?}", rate_from_times(&film));
        }
        // One picture in so many is held for half as long again.
        for every in [30, 20, 10, 5, 3] {
            let phone: Vec<f64> = (0..120).map(|frame| (f64::from(frame) + 0.5 * f64::from(frame / every)) / 30.0).collect();
            assert_eq!(rate_from_times(&phone), Some(30.0), "one in {every}");
        }
    }

    #[test]
    fn rates_near_a_common_one_snap_to_it() {
        assert_eq!(snap_rate(24_000.0 / 1001.0), Some(23.976));
        assert_eq!(snap_rate(24.001), Some(24.0));
        assert_eq!(snap_rate(60_000.0 / 1001.0), Some(59.94));
        assert_eq!(snap_rate(119.88), Some(120.0));
        // Other rates stay, from one to 480 pictures a second.
        for rate in [1.0, 12.5, 15.0, 26.0, 90.0, 144.0, 480.0] {
            assert_eq!(snap_rate(rate), Some(rate));
        }
        for rate in [0.0, 0.5, 0.999, 480.1, 90_000.0, -25.0, f64::INFINITY, f64::NAN] {
            assert_eq!(snap_rate(rate), None, "{rate}");
        }
    }

    #[test]
    fn pictures_past_sixteen_thousand_pixels_are_refused() {
        let track = |kind, width, height| Track { kind, width, height, ..sized() };
        assert!(check_size(&track(TrackKind::Video, 16_384, 16_384)).is_ok());
        assert!(check_size(&track(TrackKind::Video, 0, 0)).is_ok());
        for (width, height) in [(16_385, 16), (16, 16_385), (u32::MAX, u32::MAX)] {
            assert!(check_size(&track(TrackKind::Video, width, height)).is_err());
            assert!(check_size(&track(TrackKind::Audio, width, height)).is_ok());
        }
    }

    /// A track to be given a size.
    fn sized() -> Track {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/media/h264_main.mp4");
        open(&path).unwrap().tracks()[0].clone()
    }
}
