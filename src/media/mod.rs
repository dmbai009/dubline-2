use crate::audio::{Mixer, Stereo};
use anyhow::{Result, bail, ensure};
use crossbeam_channel::{Receiver, bounded};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};

pub mod audio;
pub mod codecs;
pub mod decode;
pub mod demux;
pub mod mux;
pub mod video;
#[cfg_attr(not(windows), allow(dead_code))]
mod nv12;

pub use codecs::Unsupported;
pub use decode::Pick;

#[derive(Clone, Copy, Debug, Default)]
pub struct VideoInfo {
    pub duration: f64,
    pub width: u32,
    pub height: u32,
    pub fps: f32,
    pub has_audio: bool,
}

#[derive(Clone)]
pub struct Frame {
    pub width: usize,
    pub height: usize,
    pub rgba: Arc<[u8]>,
}

#[derive(Default)]
struct FrameRequest {
    path: Option<PathBuf>,
    seconds: f64,
    source: u64,
    serial: u64,
    closed: bool,
}

/// A frame the preview shows: RGBA scaled down on the CPU, or the decoded frame as it is for
/// the GPU to convert (see [`Preview::set_planes`]).
#[derive(Clone)]
pub enum PreviewFrame {
    Rgba(Frame),
    Planes(video::VideoFrame),
}

pub struct Preview {
    latest: Arc<(Mutex<FrameRequest>, Condvar)>,
    frames: Receiver<(u64, Result<PreviewFrame>)>,
    source: u64,
    planes: Arc<AtomicBool>,
}

impl Preview {
    pub fn new(wake: impl Fn() + Send + 'static) -> Self {
        let latest = Arc::new((Mutex::new(FrameRequest::default()), Condvar::new()));
        let worker = latest.clone();
        let (tx, frames) = bounded(1);
        let discard_old = frames.clone();
        let planes = Arc::new(AtomicBool::new(false));
        let want_planes = planes.clone();
        std::thread::spawn(move || {
            let (lock, changed) = &*worker;
            let mut last_serial = 0;
            let mut last_source = u64::MAX;
            let mut video = None;
            // The decoded frame sent last, handed out again when the reader makes the same
            // picture anew (so that it is not uploaded again).
            let mut last_planes: Option<video::VideoFrame> = None;
            // The request being answered: a newer one interrupts a long decode.
            let wanted = Arc::new(AtomicU64::new(0));
            loop {
                let (path, time, source) = {
                    let work = changed
                        .wait_while(lock.lock().unwrap(), |work| {
                            work.serial == last_serial && !work.closed
                        })
                        .unwrap();
                    if work.closed {
                        break;
                    }
                    last_serial = work.serial;
                    (work.path.clone(), work.seconds, work.source)
                };
                if source != last_source {
                    video = path.as_ref().map(|path| {
                        open_video(path, true).map(|mut reader| {
                            let (latest, wanted) = (worker.clone(), wanted.clone());
                            reader.set_interrupt(Box::new(move || {
                                let work = latest.0.lock().unwrap();
                                work.serial != wanted.load(Ordering::Relaxed) || work.closed
                            }));
                            reader
                        })
                    });
                    last_source = source;
                    last_planes = None;
                }
                wanted.store(last_serial, Ordering::Relaxed);
                let result = match &mut video {
                    Some(Ok(reader)) if want_planes.load(Ordering::Relaxed) => reader.video_frame(time).map(|frame| {
                        let frame = match last_planes.take() {
                            Some(last) if same_rgba(&last, &frame) => last,
                            _ => frame,
                        };
                        last_planes = Some(frame.clone());
                        PreviewFrame::Planes(frame)
                    }),
                    Some(Ok(reader)) => reader.frame(time, Some((1280, 720))).map(PreviewFrame::Rgba),
                    // Keeps a missing codec recognizable for the Store link.
                    Some(Err(error)) => Err(match Unsupported::find(error) {
                        Some(problem) => problem.clone().into(),
                        None => anyhow::anyhow!("{error:#}"),
                    }),
                    None => continue,
                };
                if result.as_ref().is_err_and(|error| error.is::<video::player::Interrupted>()) {
                    continue;
                }
                if lock.lock().unwrap().source == source {
                    let _ = discard_old.try_recv();
                    let _ = tx.send((source, result));
                    wake();
                }
            }
        });
        Self {
            latest,
            frames,
            source: 0,
            planes,
        }
    }

    /// Hands out decoded frames as they are ([`PreviewFrame::Planes`]) instead of RGBA. The
    /// frame shown is asked for again in the new form.
    pub fn set_planes(&self, planes: bool) {
        if self.planes.swap(planes, Ordering::Relaxed) != planes {
            let (lock, signal) = &*self.latest;
            lock.lock().unwrap().serial += 1;
            signal.notify_one();
        }
    }

    pub fn load(&mut self, path: Option<PathBuf>) {
        self.source += 1;
        let (lock, signal) = &*self.latest;
        let mut work = lock.lock().unwrap();
        work.source = self.source;
        work.path = path;
        work.seconds = 0.0;
        work.serial += 1;
        signal.notify_one();
    }

    pub fn request(&self, seconds: f64) {
        // A small manual seek can still cross a frame boundary.
        self.request_if_changed(seconds, 1e-6);
    }

    /// During playback or capture the live clock can advance on every UI
    /// pass. Throttle these requests until the final, exact pause position.
    pub(crate) fn request_playing(&self, seconds: f64) {
        self.request_if_changed(seconds, 0.01);
    }

    fn request_if_changed(&self, seconds: f64, tolerance: f64) {
        let (lock, signal) = &*self.latest;
        let mut work = lock.lock().unwrap();
        if (work.seconds - seconds).abs() > tolerance {
            work.seconds = seconds;
            work.serial += 1;
            signal.notify_one();
        }
    }

    pub fn frame(&self) -> Option<Result<PreviewFrame>> {
        self.frames
            .try_iter()
            .filter_map(|(source, frame)| (source == self.source).then_some(frame))
            .last()
    }
}

/// Whether two RGBA frames (from readers that make them anew each time) hold the same
/// picture. Planar frames come from the engine, which hands out the very same frame again.
fn same_rgba(a: &video::VideoFrame, b: &video::VideoFrame) -> bool {
    match (a.format, b.format, a.planes.first(), b.planes.first()) {
        (video::PixelFormat::Rgba8, video::PixelFormat::Rgba8, Some(first), Some(second)) => {
            (a.width, a.height, first.offset, first.stride, first.width, first.height) == (b.width, b.height, second.offset, second.stride, second.width, second.height)
                && match (&first.samples, &second.samples) {
                    (video::Samples::U8(first), video::Samples::U8(second)) => first == second,
                    _ => false,
                }
        }
        _ => false,
    }
}

impl Drop for Preview {
    fn drop(&mut self) {
        let (lock, changed) = &*self.latest;
        lock.lock().unwrap().closed = true;
        changed.notify_one();
    }
}

/// Which reader a video is opened with first.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum First {
    /// Media Foundation, with the graphics driver's decoder: the 8-bit H.264 every Windows
    /// PC plays, transport streams (indexing them reads the whole file) and what the
    /// in-app demuxers do not know (WMV, FLV…).
    Windows,
    /// The in-app demuxers and decoders: everything else.
    Engine,
}

/// How to open a video: the reader to try first, whether the app has a decoder of its own
/// for it, and the demuxer already opened to find out.
struct Plan {
    first: First,
    own: bool,
    /// Every Windows PC decodes it, whichever reader comes first here.
    portable: bool,
    demuxer: Option<Box<dyn demux::Demuxer>>,
}

impl Plan {
    fn new(path: &Path) -> Self {
        let windows = Plan { first: First::Windows, own: false, portable: false, demuxer: None };
        let container = std::fs::File::open(path).ok().and_then(|mut file| {
            use std::io::Read;
            let mut head = [0u8; 4096];
            let length = file.read(&mut head).ok()?;
            demux::sniff(&head[..length])
        });
        if matches!(container, None | Some(demux::Container::MpegTs | demux::Container::MpegPs)) {
            return windows;
        }
        let Ok(demuxer) = demux::open(path) else { return windows };
        let Some(track) = demux::video_track(demuxer.tracks()) else { return windows };
        let own = video::has_software_decoder(track);
        // The Windows source reader asks for the first video stream. Use the
        // engine when another angle is marked as the default instead.
        let first_video = demuxer.tracks().iter().find(|t| t.kind == demux::TrackKind::Video);
        let portable = first_video.is_some_and(|t| t.index == track.index)
            && track.codec == demux::CodecId::H264 && (track.private.is_empty() || portable_h264(&track.private));
        // Windows' reader hands out a picture that is turned or has oblong pixels in one shape
        // or another, depending on the graphics card and the output asked for.
        let first = if portable && !track.is_shaped() { First::Windows } else { First::Engine };
        Plan { first, own, portable, demuxer: Some(demuxer) }
    }

    /// The demuxer, opened again when it was used already.
    fn demuxer(&mut self, path: &Path) -> Result<Box<dyn demux::Demuxer>> {
        match self.demuxer.take() {
            Some(demuxer) => Ok(demuxer),
            None => demux::open(path),
        }
    }

    fn player(&mut self, path: &Path, hardware: bool) -> Result<video::Player> {
        video::Player::from_demuxer(self.demuxer(path)?, video::factories(hardware))
    }

    /// What the in-app demuxer reads about the video, without decoding.
    fn probe(&mut self, path: &Path) -> Result<VideoInfo> {
        Ok(video::player::describe(&mut *self.demuxer(path)?)?.1)
    }

    /// Tries `windows` and `engine` in the planned order. With both failed, the in-app
    /// reader's reason counts when the app has a decoder for the codec (the file is at
    /// fault), else Windows' (which names the Store package to install).
    fn run<T>(mut self, path: &Path, windows: impl FnOnce() -> Result<T>, engine: impl FnOnce(&mut Self, &Path) -> Result<T>) -> Result<T> {
        match self.first {
            First::Windows => windows().or_else(|error| engine(&mut self, path).map_err(|_| error)),
            First::Engine => {
                let own = self.own;
                engine(&mut self, path).or_else(|error| windows().map_err(|windows| if own || Unsupported::find(&windows).is_none() { error } else { windows }))
            }
        }
    }
}

/// Whether an `avcC` record describes 8-bit 4:2:0 H.264 of a profile Windows decodes.
fn portable_h264(avcc: &[u8]) -> bool {
    matches!(avcc.get(1), Some(66 | 77 | 100))
}

pub fn probe(path: &Path) -> Result<VideoInfo> {
    Plan::new(path).run(path, || native::probe(path), Plan::probe)
}

/// The largest picture that is encoded, width and height: 4K, lying or upright.
pub fn picture_limits(upright: bool) -> (u32, u32) {
    if upright { (2160, 3840) } else { (3840, 2160) }
}

/// A reader of video frames: Media Foundation's source reader, or the in-app engine
/// ([`video::Player`]: demuxers and decoders of [`demux`] and [`video`]).
pub trait VideoSource {
    fn info(&self) -> VideoInfo;
    /// The frame shown at `time`, scaled down to fit `limit` when given.
    fn frame(&mut self, time: f64, limit: Option<(usize, usize)>) -> Result<Frame>;
    /// The decoded frame shown at `time` at its own size and pixel format, for consumers that
    /// convert it themselves (GPU upload, encoding).
    fn video_frame(&mut self, time: f64) -> Result<video::VideoFrame> {
        let frame = self.frame(time, None)?;
        let rgba = frame.rgba.to_vec();
        let fps = f64::from(self.info().fps.max(1.0));
        Ok(video::VideoFrame {
            width: frame.width,
            height: frame.height,
            format: video::PixelFormat::Rgba8,
            planes: vec![video::Plane::packed(video::Samples::U8(Arc::new(rgba)), frame.width * 4, frame.height)],
            pts: time,
            duration: 1.0 / fps,
            color: video::ColorInfo::from_codes(1, 13, 0, Some(true)),
            shown: None,
        })
    }
    /// Lets a long decode stop early once `interrupt` returns true (a newer request came).
    fn set_interrupt(&mut self, _interrupt: Box<dyn Fn() -> bool + Send>) {}
}

/// Opens a video for frame-by-frame reading, with the reader [`Plan`] picks and the other one
/// when it fails.
/// `hardware` lets the graphics card decode, when the Acceleration setting
/// ([`set_acceleration`]) allows it too.
pub fn open_video(path: &Path, hardware: bool) -> Result<Box<dyn VideoSource>> {
    let hardware = hardware && video::hardware_allowed();
    Plan::new(path).run(
        path,
        || native::Reader::open(path, hardware).map(|reader| Box::new(reader) as Box<dyn VideoSource>),
        |plan, path| plan.player(path, hardware).map(|player| Box::new(player) as Box<dyn VideoSource>),
    )
}

/// Applies the Acceleration setting to the video opened from now on: off keeps decoding on
/// the processor (the preview included).
pub fn set_acceleration(acceleration: Acceleration) {
    video::set_hardware(acceleration != Acceleration::Off);
}

/// Decodes the first audio track of any media file (see [`decode::decode`]).
pub fn decode_audio(path: &Path, consume: impl FnMut(Stereo) -> Result<()>) -> Result<u64> {
    decode::decode(path, Pick::First, consume)
}

/// One audio stream of a video file.
#[derive(Clone, Debug, PartialEq)]
pub struct AudioStream {
    /// The backend's stream number.
    pub stream: u32,
    /// The container's track identifier (MP4 track ID, Matroska track number).
    pub id: u32,
    /// The position among the file's audio tracks.
    pub index: usize,
    pub language: String,
    pub label: String,
    pub codec: String,
    /// Channels, 0 when unknown.
    pub channels: u16,
}

impl AudioStream {
    /// Selects this track for decoding with any backend.
    pub fn pick(&self) -> Pick {
        Pick::Track { id: self.id, index: self.index }
    }
}

/// The audio streams of a media file, in file order.
pub fn audio_streams(path: &Path) -> Result<Vec<AudioStream>> {
    decode::streams(path)
}

/// What a video import needs to know about the codecs of a file.
#[derive(Clone, Debug)]
pub struct Report {
    pub info: VideoInfo,
    pub video: codecs::Codec,
    /// 8-bit 4:2:0 H.264 of a common profile, which every Windows PC decodes.
    pub portable: bool,
    /// Every audio track with the reason it cannot be decoded, if any.
    pub audio: Vec<(AudioStream, Option<Unsupported>)>,
}

impl Report {
    /// Whether to share a compatible working copy instead of the original
    /// (`requiresCompatibleProxy`): the video is not portable H.264 or an audio
    /// track is not AAC, MP3 or Opus.
    pub fn needs_working_copy(&self) -> bool {
        !self.portable || self.audio.iter().any(|(stream, _)| !matches!(stream.codec.as_str(), "aac" | "mp3" | "opus"))
    }

    /// The audio tracks that decode here.
    pub fn playable_audio(&self) -> impl Iterator<Item = &AudioStream> {
        self.audio.iter().filter(|(_, problem)| problem.is_none()).map(|(stream, _)| stream)
    }
}

/// Checks that the video and its audio tracks decode on this PC before
/// anything is copied. A video that cannot be decoded fails with
/// [`Unsupported`], which names the codec and the Store package to install.
pub fn check(path: &Path) -> Result<Report> {
    let (info, video, portable) = check_video(path)?;
    let audio = if info.has_audio {
        audio_streams(path)
            .unwrap_or_default()
            .into_iter()
            .map(|stream| {
                let problem = decode::supports(path, stream.pick()).err().map(|mut problem| {
                    // Media Foundation names the codec even when Symphonia cannot.
                    if problem.codec.tag == "audio" {
                        problem.codec = codecs::audio_tag(&stream.codec);
                    }
                    problem
                });
                (stream, problem)
            })
            .collect()
    } else {
        Vec::new()
    };
    Ok(Report { info, video, portable, audio })
}

/// The video's description, codec and portability, from the reader that decodes it.
fn check_video(path: &Path) -> Result<(VideoInfo, codecs::Codec, bool)> {
    Plan::new(path).run(path, || native::check_video(path), engine_check)
}

/// Checks that the in-app engine decodes the first frame of a video. A decoder that hangs
/// is given up after a deadline.
fn engine_check(plan: &mut Plan, path: &Path) -> Result<(VideoInfo, codecs::Codec, bool)> {
    let (done, result) = bounded(1);
    let demuxer = plan.demuxer(path)?;
    std::thread::spawn(move || {
        let checked = (|| {
            let mut player = video::Player::from_demuxer(demuxer, video::default_factories())?;
            let frame = player.frame_at(0.0)?;
            anyhow::ensure!(frame.is_valid(), "The video decoder produced a damaged frame");
            Ok((player.info(), codecs::video_tag(&player.track().codec.tag())))
        })();
        let _ = done.send(checked);
    });
    let (info, codec) = result.recv_timeout(std::time::Duration::from_secs(30)).unwrap_or_else(|_| Err(anyhow::anyhow!("The video decoder stopped responding")))?;
    Ok((info, codec, plan.portable))
}

/// The ISO 639-2 languages of the sound tracks of an MP4/MOV file, in file order.
fn mp4_sound_languages(path: &Path) -> Option<Vec<String>> {
    use std::io::{Read, Seek, SeekFrom};
    let mut file = std::fs::File::open(path).ok()?;
    let length = file.metadata().ok()?.len();
    // Finds the `moov` box among the top-level boxes.
    let mut at = 0u64;
    let moov = loop {
        if at + 8 > length {
            return None;
        }
        file.seek(SeekFrom::Start(at)).ok()?;
        let mut header = [0u8; 16];
        file.read_exact(&mut header[..8]).ok()?;
        let mut size = u64::from(u32::from_be_bytes(header[..4].try_into().ok()?));
        let mut body = 8;
        if size == 1 {
            file.read_exact(&mut header[8..]).ok()?;
            size = u64::from_be_bytes(header[8..].try_into().ok()?);
            body = 16;
        } else if size == 0 {
            size = length - at;
        }
        if size < body {
            return None;
        }
        if &header[4..8] == b"moov" {
            if size > 64 << 20 {
                return None;
            }
            let mut data = vec![0u8; (size - body) as usize];
            file.read_exact(&mut data).ok()?;
            break data;
        }
        at += size;
    };
    fn boxes(data: &[u8]) -> Vec<([u8; 4], &[u8])> {
        let mut found = Vec::new();
        let mut at = 0;
        while at + 8 <= data.len() {
            let size = u32::from_be_bytes([data[at], data[at + 1], data[at + 2], data[at + 3]]) as usize;
            if size < 8 || at + size > data.len() {
                break;
            }
            found.push(([data[at + 4], data[at + 5], data[at + 6], data[at + 7]], &data[at + 8..at + size]));
            at += size;
        }
        found
    }
    let mut languages = Vec::new();
    for (kind, trak) in boxes(&moov) {
        if &kind != b"trak" {
            continue;
        }
        let Some((_, mdia)) = boxes(trak).into_iter().find(|(kind, _)| kind == b"mdia") else { continue };
        let parts = boxes(mdia);
        let sound = parts.iter().any(|(kind, body)| kind == b"hdlr" && body.get(8..12) == Some(b"soun"));
        if !sound {
            continue;
        }
        let language = parts
            .iter()
            .find(|(kind, _)| kind == b"mdhd")
            .and_then(|(_, body)| {
                let offset = if body.first() == Some(&1) { 4 + 28 } else { 4 + 16 };
                let packed = u16::from_be_bytes([*body.get(offset)?, *body.get(offset + 1)?]);
                let letters: String = [10, 5, 0].iter().map(|shift| char::from(((packed >> shift) & 0x1f) as u8 + 0x60)).collect();
                Some(letters)
            })
            .unwrap_or_default();
        languages.push(language);
    }
    (languages.len() > 1).then_some(languages)
}

/// Frames per second from presentation timestamps (100 ns ticks) in decode
/// order, by the rule of the in-app reader.
#[cfg_attr(not(windows), allow(dead_code))]
fn frame_rate(stamps: &[i64]) -> Option<f32> {
    if stamps.len() < 4 {
        return None;
    }
    let times: Vec<f64> = stamps.iter().map(|stamp| *stamp as f64 / 10_000_000.0).collect();
    demux::rate_from_times(&times).map(|fps| fps as f32)
}

/// Whether a BCP 47 / ISO 639-1 code and an ISO 639-2 code name the same language.
fn same_language(short: &str, long: &str) -> bool {
    // The codes of each language, from ISO 639-1 and both sets of 639-2. The short one often
    // starts the long one of another language (es and est, sl and slk).
    const LANGUAGES: &[&str] = &[
        "aa aar", "ab abk", "ae ave", "af afr", "ak aka", "am amh", "an arg", "ar ara", "as asm", "av ava", "ay aym", "az aze", "ba bak", "be bel", "bg bul",
        "bi bis", "bm bam", "bn ben", "bo bod tib", "br bre", "bs bos", "ca cat", "ce che", "ch cha", "co cos", "cr cre", "cs ces cze", "cu chu", "cv chv",
        "cy cym wel", "da dan", "de deu ger", "dv div", "dz dzo", "ee ewe", "el ell gre", "en eng", "eo epo", "es spa", "et est", "eu eus baq", "fa fas per",
        "ff ful", "fi fin", "fj fij", "fo fao", "fr fra fre", "fy fry", "ga gle", "gd gla", "gl glg", "gn grn", "gu guj", "gv glv", "ha hau", "he iw heb",
        "hi hin", "ho hmo", "hr hrv", "ht hat", "hu hun", "hy hye arm", "hz her", "ia ina", "id in ind", "ie ile", "ig ibo", "ii iii", "ik ipk", "io ido",
        "is isl ice", "it ita", "iu iku", "ja jpn", "jv jav", "ka kat geo", "kg kon", "ki kik", "kj kua", "kk kaz", "kl kal", "km khm", "kn kan", "ko kor",
        "kr kau", "ks kas", "ku kur", "kv kom", "kw cor", "ky kir", "la lat", "lb ltz", "lg lug", "li lim", "ln lin", "lo lao", "lt lit", "lu lub", "lv lav",
        "mg mlg", "mh mah", "mi mri mao", "mk mkd mac", "ml mal", "mn mon", "mr mar", "ms msa may", "mt mlt", "my mya bur", "na nau", "nb nob", "nd nde",
        "ne nep", "ng ndo", "nl nld dut", "nn nno", "no nor", "nr nbl", "nv nav", "ny nya", "oc oci", "oj oji", "om orm", "or ori", "os oss", "pa pan",
        "pi pli", "pl pol", "ps pus", "pt por", "qu que", "rm roh", "rn run", "ro ron rum", "ru rus", "rw kin", "sa san", "sc srd", "sd snd", "se sme",
        "sg sag", "si sin", "sk slk slo", "sl slv", "sm smo", "sn sna", "so som", "sq sqi alb", "sr srp", "ss ssw", "st sot", "su sun", "sv swe", "sw swa",
        "ta tam", "te tel", "tg tgk", "th tha", "ti tir", "tk tuk", "tl tgl", "tn tsn", "to ton", "tr tur", "ts tso", "tt tat", "tw twi", "ty tah", "ug uig",
        "uk ukr", "ur urd", "uz uzb", "ve ven", "vi vie", "vo vol", "wa wln", "wo wol", "xh xho", "yi yid", "yo yor", "za zha", "zh zho chi", "zu zul",
    ];
    let short = short.split(['-', '_']).next().unwrap_or_default().to_ascii_lowercase();
    let long = long.to_ascii_lowercase();
    if short.is_empty() || long == "und" {
        return short.is_empty() && (long.is_empty() || long == "und");
    }
    short == long || LANGUAGES.iter().any(|codes| [&short, &long].into_iter().all(|wanted| codes.split(' ').any(|code| code == wanted)))
}

/// Writes one audio stream of `path` to `out` as AAC in an M4A container.
pub fn extract_audio_stream(path: &Path, stream: &AudioStream, out: &Path) -> Result<()> {
    extract_audio_stream_progress(path, stream, out, &|_| Ok(()))
}

pub(crate) fn extract_audio_stream_progress(
    path: &Path, stream: &AudioStream, out: &Path, progress: &dyn Fn(f64) -> Result<()>,
) -> Result<()> {
    native::extract_audio_stream(path, stream.pick(), out, progress)
}

/// Decodes one audio stream (see [`audio_streams`]) to stereo at the project rate.
pub fn decode_audio_stream(path: &Path, stream: &AudioStream, consume: impl FnMut(Stereo) -> Result<()>) -> Result<u64> {
    decode::decode(path, stream.pick(), consume)
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Acceleration {
    #[default]
    Auto,
    On,
    Off,
}

#[derive(Clone, Copy, Debug)]
pub struct VideoOptions {
    pub from: f64,
    pub to: f64,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub bitrate: u32,
    pub acceleration: Acceleration,
    pub copy_video: bool,
}

/// What a video export may write at most: the picture at its bitrate with room for the
/// encoder to overshoot (or the whole source when it is copied), and the sound.
pub fn video_bytes(settings: &VideoOptions, source_bytes: u64) -> u64 {
    let seconds = (settings.to - settings.from).max(0.0);
    let picture = f64::from(settings.bitrate) / 8.0 * seconds * 1.25;
    let picture = if settings.copy_video { picture.max(source_bytes as f64) } else { picture };
    // AAC at up to 320 kbit/s, and the container.
    let sound = 40_000.0 * seconds;
    (picture + sound) as u64 + (1 << 20)
}

/// Writes the mix with the picture of `source` from `settings.from` to `settings.to` into
/// `path`, as MP4 or (for `.mkv`) Matroska. With `copy_video` the picture is copied as it is
/// when the file type holds its codec and the range starts on a keyframe; otherwise it is
/// encoded as H.264 at the size, rate and bitrate of `settings`.
pub fn export(
    path: &Path,
    source: &Path,
    mixer: &mut Mixer,
    settings: VideoOptions,
    progress: impl Fn(f32) -> Result<()>,
) -> Result<()> {
    crate::audio::check_range(settings.from, settings.to)?;
    let format = mux::Format::of(path);
    if settings.copy_video && try_export(&progress, |report| copy_picture(path, source, mixer, settings, format, report))? {
        return Ok(());
    }
    match format {
        mux::Format::Mp4 => encode_mp4(path, source, mixer, settings, &progress),
        mux::Format::Matroska => {
            // Media Foundation writes MP4 only: the encoded file is then copied into Matroska.
            let dir = tempfile::tempdir_in(crate::archive::parent(path))?;
            let encoded = dir.path().join("encoded.mp4");
            encode_mp4(&encoded, source, mixer, settings, &|value| progress(value * 0.97))?;
            crate::archive::atomic_write(path, |file| {
                mux::copy(file, format, &encoded, mux::Start::Beginning, None, Some(&encoded), false, &|value| progress(0.97 + value * 0.03))
            })
        }
    }
}

/// Retry a failed copy or hardware encoder, but never retry a cancelled job.
/// The caller may consume the cancellation request on the first callback.
fn try_export(progress: &dyn Fn(f32) -> Result<()>, attempt: impl FnOnce(&dyn Fn(f32) -> Result<()>) -> Result<()>) -> Result<bool> {
    let cancelled = std::cell::Cell::new(false);
    match attempt(&|value| progress(value).inspect_err(|_| cancelled.set(true))) {
        Ok(()) => Ok(true),
        Err(error) if cancelled.get() => Err(error),
        Err(_) => {
            progress(0.0)?;
            Ok(false)
        }
    }
}

/// Why `export` would encode the picture of `source` for these settings, or `None` when it
/// copies it.
pub fn copy_refusal(source: &Path, settings: &VideoOptions, format: mux::Format) -> Option<mux::Refusal> {
    let stream = mux::inspect(source).ok()?;
    stream.start(format, settings.from).err()
}

/// The copy of `export`: the sound is encoded first, then muxed with the source's packets.
fn copy_picture(path: &Path, source: &Path, mixer: &mut Mixer, settings: VideoOptions, format: mux::Format, progress: &dyn Fn(f32) -> Result<()>) -> Result<()> {
    let stream = mux::inspect(source)?;
    let start = stream.start(format, settings.from)?;
    let to = (!stream.reaches_end(settings.to)).then_some(settings.to);
    let from = start.time();
    let until = to.unwrap_or(settings.to.max(stream.duration));
    ensure!(until > from, "The range holds no pictures");
    let dir = tempfile::tempdir_in(crate::archive::parent(path))?;
    let sound = dir.path().join("sound.m4a");
    // Encoding the sound takes most of the time; the copy reads and writes the file once.
    native::encode_sound(&sound, mixer, from, until, |value| progress(value * 0.8))?;
    crate::archive::atomic_write(path, |file| mux::copy(file, format, source, start, to, Some(&sound), false, &|value| progress(0.8 + value * 0.2)))
}

/// Encodes the picture as H.264 into an MP4 file, with the graphics driver's encoder first
/// when acceleration is automatic.
fn encode_mp4(path: &Path, source: &Path, mixer: &mut Mixer, settings: VideoOptions, progress: &dyn Fn(f32) -> Result<()>) -> Result<()> {
    if settings.acceleration == Acceleration::Auto {
        if try_export(progress, |report| native::encode(path, source, mixer, settings, report))? {
            return Ok(());
        }
        native::encode(path, source, mixer, VideoOptions { acceleration: Acceleration::Off, ..settings }, progress)
    } else {
        native::encode(path, source, mixer, settings, progress)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn media_stress_pausing_requests_the_exact_time_once() {
        let preview = Preview::new(|| {});
        let requested = || {
            let request = preview.latest.0.lock().unwrap();
            (request.seconds, request.serial)
        };
        preview.request_playing(0.499);
        preview.request_playing(0.501);
        assert_eq!(requested(), (0.499, 1));
        preview.request(0.501);
        preview.request(0.501);
        assert_eq!(requested(), (0.501, 2));
    }

    #[test]
    fn measures_the_frame_rate_from_timestamps() {
        // 24 fps in milliseconds, out of order as B-frames come.
        let mut stamps: Vec<i64> = (0..48).map(|frame| (frame * 1000 / 24) * 10_000).collect();
        stamps.swap(3, 5);
        assert_eq!(frame_rate(&stamps), Some(24.0));
        let ntsc: Vec<i64> = (0..30).map(|frame| (frame as f64 * 10_000_000.0 * 1001.0 / 30_000.0) as i64).collect();
        assert_eq!(frame_rate(&ntsc), Some(29.97));
        // A dropped frame does not skew the rate.
        let gap: Vec<i64> = (0..20).filter(|frame| *frame != 7).map(|frame| frame * 400_000).collect();
        assert_eq!(frame_rate(&gap), Some(25.0));
        assert_eq!(frame_rate(&[0, 1, 2]), None);
    }

    fn element(kind: &[u8; 4], data: &[u8]) -> Vec<u8> {
        [&(data.len() as u32 + 8).to_be_bytes()[..], kind, data].concat()
    }

    /// A track of `handler` in a language of three letters, its times of 8 bytes in version 1.
    fn track(handler: &[u8; 4], language: &str, version: u8) -> Vec<u8> {
        let packed = language.bytes().fold(0u16, |packed, letter| packed << 5 | u16::from(letter - 0x60));
        let header = [&[version, 0, 0, 0][..], &vec![9; if version == 1 { 28 } else { 16 }], &packed.to_be_bytes(), &[0, 0]].concat();
        let media = [element(b"mdhd", &header), element(b"hdlr", &[&[0; 8][..], handler, &[0; 13]].concat())].concat();
        element(b"trak", &[element(b"tkhd", &[0; 84]), element(b"mdia", &media)].concat())
    }

    fn languages(bytes: &[u8]) -> Result<Option<Vec<String>>> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("sound.mp4");
        std::fs::write(&path, bytes)?;
        Ok(mp4_sound_languages(&path))
    }

    #[test]
    fn sound_languages_come_in_file_order_wherever_the_header_is() -> Result<()> {
        let tracks = [element(b"mvhd", &[0; 100]), track(b"vide", "und", 0), track(b"soun", "rus", 0), track(b"text", "fra", 0), track(b"soun", "eng", 1), track(b"soun", "ukr", 0)].concat();
        let expected = Some(vec!["rus".to_owned(), "eng".to_owned(), "ukr".to_owned()]);
        let start = element(b"ftyp", b"isom\0\0\0\0");
        let header = element(b"moov", &tracks);
        let media = element(b"mdat", &[b'x'; 500]);
        let long_media = [&1u32.to_be_bytes()[..], b"mdat", &516u64.to_be_bytes(), &[b'x'; 500]].concat();
        let mut open_header = header.clone();
        open_header[..4].fill(0);
        for file in [[&start[..], &header, &media], [&start, &media, &header], [&start, &long_media, &header], [&start, &media, &open_header]] {
            assert_eq!(languages(&file.concat())?, expected);
        }
        // One sound track has no order to restore.
        assert_eq!(languages(&element(b"moov", &[track(b"vide", "und", 0), track(b"soun", "eng", 0)].concat()))?, None);
        Ok(())
    }

    #[test]
    fn sound_languages_of_a_damaged_file_are_unknown() -> Result<()> {
        let header = element(b"moov", &[track(b"soun", "rus", 0), track(b"soun", "eng", 0)].concat());
        let media = element(b"mdat", &[0; 40]);
        assert_eq!(languages(&[])?, None);
        assert_eq!(languages(&media)?, None);
        // Media that never ends, a header past the end, and sizes too small for a box.
        let mut endless = media.clone();
        endless[..4].fill(0);
        assert_eq!(languages(&[&endless[..], &header].concat())?, None);
        assert_eq!(languages(&[&media[..], &header[..header.len() - 1]].concat())?, None);
        let sized = |size: u32| [&size.to_be_bytes()[..], b"free"].concat();
        assert_eq!(languages(&[&sized(7)[..], &header].concat())?, None);
        assert_eq!(languages(&[&sized(1)[..], &15u64.to_be_bytes(), &header].concat())?, None);
        assert_eq!(languages(&[&sized(u32::MAX)[..], &header].concat())?, None);
        // A second track cut inside its header leaves one: nothing to order.
        let mut cut = header.clone();
        let second = cut.len() - track(b"soun", "eng", 0).len();
        cut[second..second + 4].copy_from_slice(&u32::MAX.to_be_bytes());
        assert_eq!(languages(&cut)?, None);
        Ok(())
    }

    #[test]
    fn two_letter_languages_match_their_three_letter_codes() {
        for (short, long) in [("en", "eng"), ("en-US", "eng"), ("ru", "rus"), ("uk", "ukr"), ("ja", "jpn"), ("ja_JP", "jpn"), ("de", "deu"), ("de", "ger"), ("fr", "fra"), ("fr", "fre"), ("es-419", "spa"), ("pt-BR", "por"), ("zh-Hans", "zho"), ("zh", "chi"), ("ko", "kor"), ("PL", "pol"), ("cs", "cze"), ("fil", "fil")] {
            assert!(same_language(short, long), "{short} and {long}");
        }
        for (short, long) in [("en", "rus"), ("de", "dan"), ("uk", "eng"), ("en", "und"), ("", "eng"), ("ja", "")] {
            assert!(!same_language(short, long), "{short} and {long}");
        }
        assert!(same_language("", "und") && same_language("", ""));
    }

    #[test]
    fn languages_with_similar_codes_are_told_apart() {
        for (short, long) in [("cs", "ces"), ("sk", "slk"), ("sk", "slo"), ("bg", "bul"), ("ro", "rum")] {
            assert!(same_language(short, long), "{short} and {long}");
        }
        for (short, long) in [("es", "est"), ("sl", "slk"), ("ru", "rum"), ("ru", "run"), ("ma", "mar")] {
            assert!(!same_language(short, long), "{short} and {long}");
        }
    }
}

#[cfg(not(windows))]
mod native {
    use super::decode::{AudioSource, Outcome, Pick};
    use super::*;
    pub struct Reader;
    impl Reader {
        pub fn open(_: &Path, _: bool) -> Result<Self> {
            bail!("Video requires Windows Media Foundation")
        }
    }
    impl VideoSource for Reader {
        fn info(&self) -> VideoInfo {
            VideoInfo::default()
        }
        fn frame(&mut self, _: f64, _: Option<(usize, usize)>) -> Result<Frame> {
            bail!("Video requires Windows Media Foundation")
        }
    }
    pub fn probe(_: &Path) -> Result<VideoInfo> {
        bail!("Video requires Windows Media Foundation")
    }
    pub fn check_video(_: &Path) -> Result<(VideoInfo, codecs::Codec, bool)> {
        bail!("Video requires Windows Media Foundation")
    }
    /// Media Foundation stands aside where it does not exist.
    pub struct MediaFoundation;
    impl AudioSource for MediaFoundation {
        fn name(&self) -> &'static str {
            "Media Foundation"
        }
        fn streams(&self, _: &Path) -> Result<Vec<AudioStream>> {
            Ok(Vec::new())
        }
        fn supports(&self, _: &Path, _: Pick) -> Outcome {
            Outcome::Unsupported(None)
        }
        fn decode(&self, _: &Path, _: Pick, _: &mut dyn FnMut(Stereo) -> Result<()>) -> Result<Outcome> {
            Ok(Outcome::Unsupported(None))
        }
    }
    pub fn extract_audio_stream(_: &Path, _: Pick, _: &Path, _: &dyn Fn(f64) -> Result<()>) -> Result<()> {
        bail!("Audio codec is unavailable")
    }
    pub fn encode(
        _: &Path,
        _: &Path,
        _: &mut Mixer,
        _: VideoOptions,
        _: impl Fn(f32) -> Result<()>,
    ) -> Result<()> {
        bail!("Video requires Windows Media Foundation")
    }
    pub fn encode_sound(_: &Path, _: &mut Mixer, _: f64, _: f64, _: impl Fn(f32) -> Result<()>) -> Result<()> {
        bail!("Audio encoding requires Windows Media Foundation")
    }
}

#[cfg(windows)]
mod native {
    use super::decode::{AudioSource, Outcome, Pick};
    use super::*;
    use crate::audio::{RATE, pcm16};
    use anyhow::{Context, ensure};
    use std::os::windows::ffi::OsStrExt;
    use std::ptr;
    use windows::{
        Win32::{
            Foundation::RPC_E_CHANGED_MODE,
            Media::MediaFoundation::*,
            System::Com::{
                COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize,
                CoTaskMemFree,
                StructuredStorage::{PROPVARIANT, PropVariantToStringAlloc, PropVariantToUInt64},
            },
        },
        core::{GUID, Interface, PCWSTR},
    };

    const TICKS: f64 = 10_000_000.0;
    const VIDEO: u32 = MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32;
    const AUDIO: u32 = MF_SOURCE_READER_FIRST_AUDIO_STREAM.0 as u32;

    pub(crate) struct Mf {
        owns_com_init: bool,
    }
    impl Mf {
        pub(crate) fn new() -> Result<Self> {
            // Each reader and writer stays on the thread that initialized COM.
            unsafe {
                let result = CoInitializeEx(None, COINIT_MULTITHREADED);
                if result != RPC_E_CHANGED_MODE {
                    result.ok()?;
                }
                let owns_com_init = result.is_ok();
                if let Err(error) = MFStartup(MF_VERSION, MFSTARTUP_NOSOCKET) {
                    if owns_com_init {
                        CoUninitialize();
                    }
                    return Err(error.into());
                }
                Ok(Self { owns_com_init })
            }
        }
    }
    impl Drop for Mf {
        fn drop(&mut self) {
            unsafe {
                let _ = MFShutdown();
                if self.owns_com_init {
                    CoUninitialize();
                }
            }
        }
    }

    fn wide(path: &Path) -> Vec<u16> {
        // Media Foundation takes `\\?\D:\…` for a network address.
        crate::archive::simplified(path).as_os_str().encode_wide().chain([0]).collect()
    }
    pub(crate) fn pair(a: u32, b: u32) -> u64 {
        u64::from(a) << 32 | u64::from(b)
    }
    pub(crate) fn split(pair: u64) -> (u32, u32) {
        ((pair >> 32) as u32, pair as u32)
    }
    fn ticks(seconds: f64) -> i64 {
        (seconds * TICKS).round() as i64
    }
    fn audio_ticks(frames: u64) -> i64 {
        (frames * 10_000_000 / u64::from(RATE)) as i64
    }

    fn attrs() -> Result<IMFAttributes> {
        let mut result = None;
        unsafe {
            MFCreateAttributes(&mut result, 5)?;
        }
        result.context("Media Foundation attributes unavailable")
    }

    /// Lets a source reader decode on the graphics card: Media Foundation's decoders use the
    /// card only when given a Direct3D device. Without one (or when the card has no video
    /// decoder) they decode on the processor. Returns whether a device was given.
    fn decode_on_gpu(options: &IMFAttributes) -> bool {
        let Ok(device) = super::video::d3d::Device::new() else { return false };
        unsafe { options.SetUnknown(&MF_SOURCE_READER_D3D_MANAGER, device.manager()).is_ok() }
    }

    fn source(path: &Path, processing: bool, hardware: bool) -> Result<IMFSourceReader> {
        ensure!(path.is_file(), "Media file is unavailable");
        super::demux::check(path)?;
        let path = wide(path);
        let options = attrs()?;
        unsafe {
            options.SetUINT32(
                &MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS,
                u32::from(hardware),
            )?;
            let gpu = hardware && decode_on_gpu(&options);
            if processing {
                // The simple video processing works in memory only; with the device the
                // advanced one converts on the card.
                let processing = if gpu { &MF_SOURCE_READER_ENABLE_ADVANCED_VIDEO_PROCESSING } else { &MF_SOURCE_READER_ENABLE_VIDEO_PROCESSING };
                options.SetUINT32(processing, 1)?;
            }
            Ok(MFCreateSourceReaderFromURL(
                PCWSTR(path.as_ptr()),
                &options,
            )?)
        }
    }

    /// Tells Windows' video processor to leave the frames as they are: it would even out the
    /// times of a video with stills, and drop and repeat pictures for that.
    fn keep_every_picture(source: &IMFSourceReader) {
        let Ok(source) = source.cast::<IMFSourceReaderEx>() else { return };
        for index in 0.. {
            let (mut category, mut transform) = (GUID::zeroed(), None);
            if unsafe { source.GetTransformForStream(VIDEO, index, Some(&mut category), &mut transform) }.is_err() {
                return;
            }
            if category == MFT_CATEGORY_VIDEO_PROCESSOR
                && let Some(attributes) = transform.and_then(|transform| unsafe { transform.GetAttributes() }.ok())
            {
                let _ = unsafe { attributes.SetUINT32(&MF_XVP_DISABLE_FRC, 1) };
            }
        }
    }

    pub(crate) fn media_type(major: GUID, subtype: GUID) -> Result<IMFMediaType> {
        unsafe {
            let format = MFCreateMediaType()?;
            format.SetGUID(&MF_MT_MAJOR_TYPE, &major)?;
            format.SetGUID(&MF_MT_SUBTYPE, &subtype)?;
            Ok(format)
        }
    }

    /// The frame rate from the timestamps of the first compressed frames.
    /// Media Foundation's Matroska source halves the declared rate of some
    /// files (24 fps reported as 12).
    fn measured_rate(path: &Path) -> Option<f32> {
        let reader = source(path, false, false).ok()?;
        unsafe {
            reader.SetStreamSelection(MF_SOURCE_READER_ALL_STREAMS.0 as u32, false).ok()?;
            reader.SetStreamSelection(VIDEO, true).ok()?;
        }
        let mut stamps = Vec::new();
        while stamps.len() < 48 {
            match read(&reader, VIDEO) {
                Ok(Some((_, stamp))) => stamps.push(stamp),
                _ => break,
            }
        }
        super::frame_rate(&stamps)
    }

    fn info(reader: &IMFSourceReader, path: &Path) -> Result<VideoInfo> {
        use super::demux::Container;
        let matroska = crate::archive::is_matroska(path);
        let mp4 = !matroska && matches!(super::demux::container(path), Some(Container::Mp4 | Container::QuickTime));
        let mut info = info_declared(reader, path)?;
        // Of an MP4 file Windows reports the average rate, which stills in the video lower: at
        // that rate an export would lose pictures.
        if (matroska || mp4)
            && let Some(measured) = measured_rate(path)
            && (measured - info.fps).abs() > measured * 0.05
            && (matroska || measured > info.fps)
        {
            info.fps = measured;
        }
        Ok(info)
    }

    /// How long the video track lasts, from the timestamps of its compressed frames (no
    /// decoding). Fragmented MP4 files, as web services write them, often declare no duration.
    fn scanned_duration(path: &Path, fps: f64) -> Option<f64> {
        let video = scanned_stream(path, VIDEO, fps)?;
        // The sound may run a little past the last picture.
        Some(scanned_stream(path, AUDIO, 0.0).map_or(video, |audio| audio.max(video)))
    }

    fn scanned_stream(path: &Path, stream: u32, fps: f64) -> Option<f64> {
        let reader = source(path, false, false).ok()?;
        unsafe {
            reader.SetStreamSelection(MF_SOURCE_READER_ALL_STREAMS.0 as u32, false).ok()?;
            reader.SetStreamSelection(stream, true).ok()?;
        }
        let mut last: Option<i64> = None;
        let mut frames = 0u64;
        while let Ok(Some((sample, stamp))) = read(&reader, stream) {
            let length = unsafe { sample.GetSampleDuration() }.unwrap_or(0);
            last = Some(last.map_or(stamp + length, |end| end.max(stamp + length)));
            frames += 1;
            // A day of video at 240 fps; anything longer isn't a scene.
            if frames > 24 * 3600 * 240 {
                return None;
            }
        }
        let end = last? as f64 / TICKS;
        // Without sample durations, add one frame for the last picture.
        Some(if end > 0.0 { end } else { 0.0 } + if fps > 0.0 && frames > 0 && end <= 0.0 { frames as f64 / fps } else { 0.0 })
    }

    fn info_declared(reader: &IMFSourceReader, path: &Path) -> Result<VideoInfo> {
        unsafe {
            let native = reader
                .GetNativeMediaType(VIDEO, 0)
                .context("File has no supported video track")?;
            let (width, height) = Stored::of(&native)?.shown();
            let (fps, den) = split(native.GetUINT64(&MF_MT_FRAME_RATE).unwrap_or(pair(30, 1)));
            let declared = reader
                .GetPresentationAttribute(MF_SOURCE_READER_MEDIASOURCE.0 as u32, &MF_PD_DURATION)
                .ok()
                .and_then(|variant| PropVariantToUInt64(&variant).ok())
                .map(|ticks| ticks as f64 / TICKS)
                .filter(|seconds| *seconds > 0.0);
            let rate = fps as f64 / den.max(1) as f64;
            let duration = match declared {
                Some(seconds) => seconds,
                None => scanned_duration(path, rate).context("The video does not say how long it is")?,
            };
            ensure!(
                duration > 0.0
                    && duration <= crate::model::MAX_DURATION
                    && width > 0
                    && height > 0
                    && width <= 8192
                    && height <= 8192,
                "Unsupported video dimensions or duration"
            );
            Ok(VideoInfo {
                duration,
                width,
                height,
                fps: fps as f32 / den.max(1) as f32,
                has_audio: reader.GetNativeMediaType(AUDIO, 0).is_ok(),
            })
        }
    }

    pub fn probe(path: &Path) -> Result<VideoInfo> {
        let _mf = Mf::new()?;
        info(&source(path, false, false)?, path)
    }

    /// Why the video track cannot be decoded: the codec, and whether Windows
    /// has any decoder for it (`MFTEnumEx`).
    fn video_problem(reader: &IMFSourceReader) -> Unsupported {
        let (subtype, profile) = unsafe {
            reader.GetNativeMediaType(VIDEO, 0).map_or((GUID::zeroed(), 0), |native| {
                (native.GetGUID(&MF_MT_SUBTYPE).unwrap_or_default(), native.GetUINT32(&MF_MT_MPEG2_PROFILE).unwrap_or(0))
            })
        };
        let codec = codecs::video(subtype.to_u128());
        let reason = if decoders(MFT_CATEGORY_VIDEO_DECODER, MFMediaType_Video, subtype) == 0 {
            codecs::Reason::NoDecoder
        } else {
            codecs::Reason::Refused
        };
        let detail = match (codec.tag.as_str(), profile) {
            ("h264", 110) => "High 10",
            ("h264", 122) => "4:2:2",
            ("h264", 244 | 44) => "4:4:4",
            ("hevc", 2) => "10-bit",
            _ => "",
        };
        Unsupported { track: codecs::Track::Video, codec, reason, detail: detail.into() }
    }

    /// How many Media Foundation decoders accept a compressed subtype.
    pub(crate) fn decoders(category: GUID, major: GUID, subtype: GUID) -> u32 {
        let input = MFT_REGISTER_TYPE_INFO { guidMajorType: major, guidSubtype: subtype };
        let mut found: *mut Option<IMFActivate> = ptr::null_mut();
        let mut count = 0u32;
        unsafe {
            if MFTEnumEx(category, MFT_ENUM_FLAG_ALL, Some(&input), None, &mut found, &mut count).is_err() || found.is_null() {
                return 0;
            }
            for index in 0..count as usize {
                drop(ptr::read(found.add(index)));
            }
            CoTaskMemFree(Some(found as *const _));
        }
        count
    }

    /// The codec of the video track, whether it decodes here, and whether
    /// it is 8-bit 4:2:0 H.264 of a common profile.
    pub fn check_video(path: &Path) -> Result<(VideoInfo, codecs::Codec, bool)> {
        let _mf = Mf::new()?;
        let reader = source(path, false, false)?;
        let info = info(&reader, path)?;
        let (subtype, profile) = unsafe {
            let native = reader.GetNativeMediaType(VIDEO, 0)?;
            (native.GetGUID(&MF_MT_SUBTYPE)?, native.GetUINT32(&MF_MT_MPEG2_PROFILE).unwrap_or(0))
        };
        // eAVEncH264VProfile: Baseline 66, Main 77, High 100; 0 when unknown.
        let portable = subtype == MFVideoFormat_H264 && matches!(profile, 0 | 66 | 77 | 100);
        // The first frame must come out, with or without hardware decoding.
        // Some decoders stall on streams they cannot handle (4:2:2 H.264),
        // so the attempt runs on its own thread with a deadline.
        let (done, result) = bounded(1);
        let file = path.to_owned();
        std::thread::spawn(move || {
            let decoded = [true, false].into_iter().any(|hardware| {
                Reader::open_with(&file, hardware).and_then(|mut video| video.frame(0.0, Some((64, 64)))).is_ok()
            });
            let _ = done.send(decoded);
        });
        let decoded = result.recv_timeout(std::time::Duration::from_secs(20)).unwrap_or(false);
        if !decoded {
            return Err(video_problem(&reader).into());
        }
        Ok((info, codecs::video(subtype.to_u128()), portable))
    }

    /// Where the planes of a locked NV12 surface are: rows of the luma plane
    /// before the chroma plane, given the bytes after the first line.
    pub(super) fn nv12_rows(available: usize, pitch: usize, height: usize) -> usize {
        // Some surfaces pad the luma plane (1088 lines for 1080); a buffer
        // holding exactly two padded planes reveals it.
        let padded = available * 2 / (3 * pitch.max(1));
        if padded > height && padded * pitch * 3 / 2 == available { padded } else { height }
    }

    /// What the reader knows about the picture it handed out last.
    struct Shown {
        /// When it appears.
        from: f64,
        /// The one after it, read already; none at the end of the video.
        next: Option<(f64, IMFSample)>,
    }

    /// How the pictures of a file are stored and what turns them into the picture shown.
    #[derive(Clone, Copy)]
    struct Stored {
        size: (u32, u32),
        aspect: Option<(u32, u32)>,
        turn: video::Turn,
    }

    impl Stored {
        fn of(native: &IMFMediaType) -> Result<Self> {
            unsafe {
                Ok(Self {
                    size: split(native.GetUINT64(&MF_MT_FRAME_SIZE)?),
                    aspect: native.GetUINT64(&MF_MT_PIXEL_ASPECT_RATIO).ok().map(split),
                    turn: video::Turn::clockwise(native.GetUINT32(&MF_MT_VIDEO_ROTATION).unwrap_or(0) / 90),
                })
            }
        }

        /// The size upright with square pixels.
        fn shown(&self) -> (u32, u32) {
            self.turn.size(video::square_size(self.size, self.aspect))
        }

        fn is_shaped(&self) -> bool {
            !self.turn.is_none() || self.shown() != self.size
        }
    }

    pub struct Reader {
        source: IMFSourceReader,
        info: VideoInfo,
        shown: Option<Shown>,
        stored: Stored,
        last: Option<(f64, Frame)>,
        stride: i32,
        /// NV12 frames of this size, for encoding (see [`Reader::scaled`]).
        nv12: Option<(usize, usize)>,
        last_nv12: Option<(f64, Vec<u8>)>,
        /// The decoder's own NV12 comes out instead of RGB, once the preview asked for
        /// planes ([`Reader::video_frame`]), with its colour description.
        planar: Option<video::ColorInfo>,
        last_planes: Option<video::VideoFrame>,
        /// Seconds Media Foundation's times run ahead of the file's (see [`presentation_shift`]).
        shift: f64,
        _mf: Mf,
    }

    /// How far Media Foundation's times of a file's pictures run ahead of the times the in-app
    /// demuxer gives them, so that both readers show a file on one timeline: the MPEG-4 source
    /// adds the media time of an edit list (B-frame delay, a cut start) where ISO subtracts it,
    /// Measured on the first picture, so a Windows that agrees gets no shift.
    fn presentation_shift(path: &Path) -> f64 {
        let known = std::fs::File::open(path).ok().and_then(|mut file| {
            use std::io::Read;
            let mut head = [0u8; 4096];
            let length = file.read(&mut head).ok()?;
            super::demux::sniff(&head[..length])
        });
        // Media Foundation's transport stream times jump between keyframes until it decodes.
        if !matches!(known, Some(super::demux::Container::Mp4 | super::demux::Container::QuickTime)) {
            return 0.0;
        }
        let first = (|| {
            let mut demuxer = super::demux::open(path).ok()?;
            let track = demuxer.tracks().iter().find(|track| track.kind == super::demux::TrackKind::Video)?.index;
            demuxer.select(&[track]);
            demuxer.read().ok()?.map(|packet| packet.pts)
        })();
        let windows = source(path, false, false).ok().and_then(|reader| read(&reader, VIDEO).ok().flatten()).map(|(_, stamp)| stamp as f64 / TICKS);
        match (first, windows) {
            (Some(first), Some(windows)) if (windows - first).abs() > 0.002 => windows - first,
            _ => 0.0,
        }
    }

    impl Reader {
        /// A reader of RGB frames; one that decodes on the processor when the graphics card
        /// cannot open the video.
        pub fn open(path: &Path, hardware: bool) -> Result<Self> {
            Self::open_with(path, hardware).or_else(|error| if hardware { Self::open_with(path, false) } else { Err(error) })
        }

        fn open_with(path: &Path, hardware: bool) -> Result<Self> {
            let mf = Mf::new()?;
            let source = source(path, true, hardware)?;
            let info = info(&source, path)?;
            let stored = Stored::of(&unsafe { source.GetNativeMediaType(VIDEO, 0)? })?;
            let stride = unsafe {
                source.SetStreamSelection(MF_SOURCE_READER_ALL_STREAMS.0 as u32, false)?;
                source.SetStreamSelection(VIDEO, true)?;
                let format = media_type(MFMediaType_Video, MFVideoFormat_RGB32)?;
                if source.SetCurrentMediaType(VIDEO, None, &format).is_err() {
                    return Err(anyhow::Error::new(video_problem(&source)).context("Video codec cannot produce RGB frames"));
                }
                let actual = source.GetCurrentMediaType(VIDEO)?;
                actual
                    .GetUINT32(&MF_MT_DEFAULT_STRIDE)
                    .map(|v| v as i32)
                    .unwrap_or(-(stored.size.0 as i32 * 4))
            };
            keep_every_picture(&source);
            Ok(Self {
                source,
                info,
                shown: None,
                stored,
                last: None,
                stride,
                nv12: None,
                last_nv12: None,
                planar: None,
                last_planes: None,
                shift: presentation_shift(path),
                _mf: mf,
            })
        }

        /// Switches the output from RGB to the decoder's NV12 at the video's size.
        fn make_planar(&mut self) -> Result<video::ColorInfo> {
            if let Some(color) = self.planar {
                return Ok(color);
            }
            let (stride, color) = unsafe {
                let format = media_type(MFMediaType_Video, MFVideoFormat_NV12)?;
                self.source.SetCurrentMediaType(VIDEO, None, &format)?;
                let actual = self.source.GetCurrentMediaType(VIDEO)?;
                ensure!(actual.GetGUID(&MF_MT_SUBTYPE)? == MFVideoFormat_NV12, "The video decoder gives no NV12");
                let stride = actual.GetUINT32(&MF_MT_DEFAULT_STRIDE).map_or(self.stored.size.0 as i32, |stride| stride as i32);
                (stride, media_color(&actual))
            };
            keep_every_picture(&self.source);
            self.stride = stride;
            self.last = None;
            self.planar = Some(color);
            Ok(color)
        }

        /// The decoded NV12 frame shown at `time`, as the decoder made it (the preview draws
        /// and converts it on the graphics card).
        pub fn video_frame(&mut self, time: f64) -> Result<video::VideoFrame> {
            let color = self.make_planar()?;
            let target = self.clamp(time);
            // Frames carry the file's times; `target` and the reader count in Media Foundation's.
            let shift = self.shift;
            let (sought, found) = self.locate(target, self.last_planes.as_ref().map(|frame| frame.pts + shift))?;
            if sought {
                self.last_planes = None;
            }
            if let Some((position, sample)) = found {
                let (width, height) = (self.stored.size.0 as usize, self.stored.size.1 as usize);
                let (chroma_width, chroma_height) = (width.div_ceil(2) * 2, height.div_ceil(2));
                let (luma, chroma) = with_video_planes(&sample, width, height, self.stride, |bytes, top, pitch, chroma| {
                    let mut luma = Vec::with_capacity(width * height);
                    for row in 0..height {
                        luma.extend_from_slice(&bytes[top + row * pitch..][..width]);
                    }
                    let mut plane = Vec::with_capacity(chroma_width * chroma_height);
                    for row in 0..chroma_height {
                        // An odd height may leave the last chroma row out of the buffer.
                        let at = chroma + row * pitch;
                        let at = if at + chroma_width <= bytes.len() { at } else { chroma + row.saturating_sub(1) * pitch };
                        ensure!(at + chroma_width <= bytes.len(), "Truncated video frame");
                        plane.extend_from_slice(&bytes[at..at + chroma_width]);
                    }
                    Ok((luma, plane))
                })?;
                let fps = f64::from(self.info.fps.max(1.0));
                let (across, down) = video::square_size(self.stored.size, self.stored.aspect);
                let frame = video::VideoFrame {
                    width,
                    height,
                    format: video::PixelFormat::Nv12,
                    planes: vec![video::Plane::packed(video::Samples::U8(Arc::new(luma)), width, height), video::Plane::packed(video::Samples::U8(Arc::new(chroma)), chroma_width, chroma_height)],
                    pts: (position - shift).max(0.0),
                    duration: 1.0 / fps,
                    color,
                    shown: Some((across as usize, down as usize)).filter(|shown| *shown != (width, height)),
                };
                ensure!(frame.is_valid(), "Truncated video frame");
                // The decoder's own planes come as they are stored.
                let frame = if self.stored.turn.is_none() { frame } else { video::convert::turned(&frame, self.stored.turn) };
                self.last_planes = Some(frame.clone());
                return Ok(frame);
            }
            self.last_planes.clone().context("Video reached its end")
        }

        /// A reader whose frames come out as BT.709 NV12 at `width`×`height`,
        /// scaled and converted by Media Foundation's video processor, ready
        /// for the H.264 encoder.
        pub fn scaled(path: &Path, hardware: bool, width: u32, height: u32) -> Result<Self> {
            Self::scaled_with(path, hardware, width, height).or_else(|error| if hardware { Self::scaled_with(path, false, width, height) } else { Err(error) })
        }

        fn scaled_with(path: &Path, hardware: bool, width: u32, height: u32) -> Result<Self> {
            let mf = Mf::new()?;
            let options = attrs()?;
            ensure!(path.is_file(), "Media file is unavailable");
            super::demux::check(path)?;
            let url = wide(path);
            let source = unsafe {
                options.SetUINT32(&MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS, u32::from(hardware))?;
                if hardware {
                    decode_on_gpu(&options);
                }
                options.SetUINT32(&MF_SOURCE_READER_ENABLE_ADVANCED_VIDEO_PROCESSING, 1)?;
                MFCreateSourceReaderFromURL(PCWSTR(url.as_ptr()), &options)?
            };
            let info = info(&source, path)?;
            let stored = Stored::of(&unsafe { source.GetNativeMediaType(VIDEO, 0)? })?;
            // The video processor fits such a picture between black bars.
            ensure!(!stored.is_shaped(), "The video processor does not keep the shape of the picture");
            unsafe {
                source.SetStreamSelection(MF_SOURCE_READER_ALL_STREAMS.0 as u32, false)?;
                source.SetStreamSelection(VIDEO, true)?;
                let format = media_type(MFMediaType_Video, MFVideoFormat_NV12)?;
                format.SetUINT64(&MF_MT_FRAME_SIZE, pair(width, height))?;
                format.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, pair(1, 1))?;
                format.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
                format.SetUINT32(&MF_MT_YUV_MATRIX, MFVideoTransferMatrix_BT709.0 as u32)?;
                format.SetUINT32(&MF_MT_VIDEO_NOMINAL_RANGE, MFNominalRange_16_235.0 as u32)?;
                if source.SetCurrentMediaType(VIDEO, None, &format).is_err() {
                    return Err(anyhow::Error::new(video_problem(&source)).context("Video codec cannot produce NV12 frames"));
                }
                let actual = source.GetCurrentMediaType(VIDEO)?;
                ensure!(
                    actual.GetGUID(&MF_MT_SUBTYPE)? == MFVideoFormat_NV12
                        && split(actual.GetUINT64(&MF_MT_FRAME_SIZE)?) == (width, height),
                    "Video processor ignored the export size"
                );
            }
            keep_every_picture(&source);
            Ok(Self {
                source,
                info,
                shown: None,
                stored,
                last: None,
                stride: width as i32,
                nv12: Some((width as usize, height as usize)),
                last_nv12: None,
                planar: None,
                last_planes: None,
                shift: presentation_shift(path),
                _mf: mf,
            })
        }

        /// `time`, kept within the video, in Media Foundation's time.
        fn clamp(&self, time: f64) -> f64 {
            let fps = f64::from(self.info.fps.max(1.0));
            (time.clamp(0.0, (self.info.duration - 1.0 / fps).max(0.0)) + self.shift).max(0.0)
        }

        /// Moves the source to the keyframe at or before `time`, in Media Foundation's time.
        fn seek(&self, time: f64) -> Result<()> {
            let position = PROPVARIANT::from(ticks(time));
            unsafe { self.source.SetCurrentPosition(&GUID::zeroed(), &position)? };
            Ok(())
        }

        /// Reads on to the frame shown at `target`, seeking when it lies behind or far ahead of
        /// `last`, the time of the frame handed out before. Returns whether it sought, and the
        /// frame unless `last` still is the one.
        fn locate(&mut self, target: f64, last: Option<f64>) -> Result<(bool, Option<(f64, IMFSample)>)> {
            // Rounded times may put a frame a little late: it counts from almost half a frame
            // before its time, but a long still stays up to its end.
            let frame = 1.0 / f64::from(self.info.fps.max(1.0));
            let appears = |previous: f64, next: f64| next - 0.48 * (next - previous).clamp(0.0, frame);
            let (mut next, mut previous) = (None, None);
            if let (Some(shown), Some(last)) = (self.shown.take(), last)
                && target >= shown.from
            {
                if shown.next.as_ref().is_none_or(|(at, _)| target < appears(last, *at)) {
                    self.shown = Some(shown);
                    return Ok((false, None));
                }
                next = shown.next.filter(|(at, _)| target - at <= 0.5);
                previous = Some(last);
            }
            let seek = next.is_none();
            let mut sought = 0.0;
            if seek {
                previous = None;
                // With a time shift the last pictures lie past the duration Windows reports,
                // and it refuses to seek there: seek earlier and read on.
                sought = target.min((self.info.duration - frame).max(0.0));
                self.seek(sought)?;
            }
            // How far before the target to look next for a picture when there is none after it.
            let mut back = 1.0;
            let mut from = target;
            let mut found: Option<(f64, IMFSample)> = None;
            loop {
                let read = match next.take() {
                    Some(next) => Some(next),
                    None => match read(&self.source, VIDEO) {
                        Ok(read) => read.map(|(sample, stamp)| (stamp as f64 / TICKS, sample)),
                        // Damage after the frame wanted does not hide it.
                        Err(_) if found.as_ref().is_some_and(|(at, _)| target - at < frame) => return Ok((seek, found)),
                        Err(error) => return Err(error),
                    },
                };
                // Fragmented MP4 files give nothing after a seek past the start of their last
                // picture: it is found from further back.
                if read.is_none() && found.is_none() && sought > 0.0 {
                    sought = (target - back).max(0.0);
                    self.seek(sought)?;
                    back *= 2.0;
                    continue;
                }
                let start = match (&read, previous) {
                    // Past the last picture, the last one read stays on screen.
                    (None, _) => f64::INFINITY,
                    (Some((at, _)), Some(previous)) => appears(previous, *at),
                    (Some((at, _)), None) => at.min(target),
                };
                if start > target {
                    self.shown = Some(Shown { from, next: read });
                    return Ok((seek, found));
                }
                from = start;
                previous = read.as_ref().map(|(at, _)| *at);
                found = read;
            }
        }

        /// The NV12 frame at `time` (tightly packed), for a reader made by
        /// [`Reader::scaled`].
        pub fn nv12(&mut self, time: f64) -> Result<&[u8]> {
            let (width, height) = self.nv12.context("Reader does not produce NV12")?;
            let target = self.clamp(time);
            let (sought, found) = self.locate(target, self.last_nv12.as_ref().map(|(when, _)| *when))?;
            if sought && found.is_none() {
                self.last_nv12 = None;
            }
            if let Some((position, sample)) = found {
                let mut pixels = self.last_nv12.take().map(|(_, pixels)| pixels).unwrap_or_default();
                pixels.resize(width * height * 3 / 2, 0);
                with_video_planes(&sample, width, height, self.stride, |bytes, top, pitch, chroma| {
                    let (luma, uv) = pixels.split_at_mut(width * height);
                    for (y, row) in luma.chunks_exact_mut(width).enumerate() {
                        let at = top + y * pitch;
                        row.copy_from_slice(&bytes[at..at + width]);
                    }
                    for (y, row) in uv.chunks_exact_mut(width).enumerate() {
                        let at = chroma + y * pitch;
                        row.copy_from_slice(&bytes[at..at + width]);
                    }
                    Ok(())
                })?;
                self.last_nv12 = Some((position, pixels));
            }
            match &self.last_nv12 {
                Some((_, pixels)) => Ok(pixels),
                None => bail!("Video reached its end"),
            }
        }

        pub fn frame(&mut self, time: f64, limit: Option<(usize, usize)>) -> Result<Frame> {
            // Whether RGB comes out turned and squared depends on the graphics card; the
            // decoder's planes never do.
            if self.planar.is_some() || self.stored.is_shaped() {
                let frame = self.video_frame(time)?;
                let (width, height) = video::player::fit(frame.shown_size(), limit);
                return Ok(Frame { width, height, rgba: video::convert::to_rgba(&frame, width, height).into() });
            }
            let source_width = self.info.width as usize;
            let source_height = self.info.height as usize;
            let (width, height) = video::player::fit((source_width, source_height), limit);
            // The source reader is already past the cached picture. To resize
            // it again, seek back to the original sample instead of reading on.
            if self.last.as_ref().is_some_and(|(_, frame)| (frame.width, frame.height) != (width, height)) {
                self.last = None;
            }
            let target = self.clamp(time);
            let (sought, found) = self.locate(target, self.last.as_ref().map(|(when, _)| *when))?;
            if sought {
                self.last = None;
            }
            if let Some((position, sample)) = found {
                let frame = with_video_rows(
                    &sample,
                    source_width * 4,
                    source_height,
                    self.stride,
                    |bytes, top, pitch| {
                        let mut rgba = vec![0; width * height * 4];
                        for y in 0..height {
                            let row = y * source_height / height;
                            let offset = (top + pitch * row as i64) as usize;
                            let from = &bytes[offset..offset + source_width * 4];
                            let to = &mut rgba[y * width * 4..(y + 1) * width * 4];
                            if source_width == width {
                                for (input, output) in
                                    from.chunks_exact(4).zip(to.chunks_exact_mut(4))
                                {
                                    output.copy_from_slice(&[input[2], input[1], input[0], 255]);
                                }
                            } else {
                                for (x, output) in to.chunks_exact_mut(4).enumerate() {
                                    let offset = (x * source_width / width) * 4;
                                    output.copy_from_slice(&[
                                        from[offset + 2],
                                        from[offset + 1],
                                        from[offset],
                                        255,
                                    ]);
                                }
                            }
                        }
                        Ok(Frame {
                            width,
                            height,
                            rgba: rgba.into(),
                        })
                    },
                )?;
                self.last = Some((position, frame.clone()));
                return Ok(frame);
            }
            if let Some((_, frame)) = &self.last {
                return Ok(frame.clone());
            }
            bail!("Video reached its end")
        }
    }

    impl VideoSource for Reader {
        fn info(&self) -> VideoInfo {
            self.info
        }
        fn frame(&mut self, time: f64, limit: Option<(usize, usize)>) -> Result<Frame> {
            Reader::frame(self, time, limit)
        }
        fn video_frame(&mut self, time: f64) -> Result<video::VideoFrame> {
            if self.nv12.is_some() {
                bail!("A scaled reader gives encoder frames only");
            }
            Reader::video_frame(self, time)
        }
    }

    /// The colour description of a Media Foundation video type, as H.273 code points.
    fn media_color(format: &IMFMediaType) -> video::ColorInfo {
        let get = |key: &GUID| unsafe { format.GetUINT32(key) }.ok();
        let matrix = match get(&MF_MT_YUV_MATRIX) {
            Some(1) => 1,
            Some(2) => 6,
            Some(3) => 7,
            Some(4 | 5) => 9,
            _ => 2,
        };
        let primaries = match get(&MF_MT_VIDEO_PRIMARIES) {
            Some(2) => 1,
            Some(3) => 4,
            Some(4 | 7) => 5,
            Some(5 | 8) => 6,
            Some(6) => 7,
            Some(9) => 9,
            _ => 2,
        };
        let transfer = match get(&MF_MT_TRANSFER_FUNCTION) {
            Some(5) => 1,
            Some(15) => 16,
            Some(16) => 18,
            _ => 2,
        };
        let full_range = match get(&MF_MT_VIDEO_NOMINAL_RANGE) {
            Some(1) => Some(true),
            Some(2) => Some(false),
            _ => None,
        };
        video::ColorInfo::from_codes(primaries, transfer, matrix, full_range)
    }

    /// Locks an NV12 sample and hands over its bytes, the first luma line,
    /// the pitch and the first chroma line.
    fn with_video_planes<T>(
        sample: &IMFSample,
        width: usize,
        height: usize,
        default_pitch: i32,
        consume: impl FnOnce(&[u8], usize, usize, usize) -> Result<T>,
    ) -> Result<T> {
        let read = |bytes: &[u8], top: usize, pitch: usize| {
            ensure!(pitch >= width && top < bytes.len(), "Truncated video frame");
            let rows = nv12_rows(bytes.len() - top, pitch, height);
            let chroma = top + rows * pitch;
            ensure!(chroma + (height / 2 - 1) * pitch + width <= bytes.len(), "Truncated video frame");
            consume(bytes, top, pitch, chroma)
        };
        unsafe {
            if sample.GetBufferCount()? == 1
                && let Ok(surface) = sample.GetBufferByIndex(0)?.cast::<IMF2DBuffer2>()
            {
                let (mut scan, mut start, mut len, mut pitch) = (ptr::null_mut(), ptr::null_mut(), 0, 0);
                if surface.Lock2DSize(MF2DBuffer_LockFlags_Read, &mut scan, &mut pitch, &mut start, &mut len).is_ok() {
                    let outcome = if let Some(top) = scan.addr().checked_sub(start.addr())
                        && !start.is_null()
                        && pitch > 0
                        && top < len as usize
                    {
                        read(std::slice::from_raw_parts(start, len as usize), top, pitch as usize)
                    } else {
                        Err(anyhow::anyhow!("Invalid video surface coordinates"))
                    };
                    surface.Unlock2D()?;
                    return outcome;
                }
            }
        }
        with_sample(sample, |bytes| {
            let lines = height * 3 / 2;
            let pitch = if bytes.len() % lines == 0 && bytes.len() / lines >= width {
                bytes.len() / lines
            } else {
                (default_pitch.unsigned_abs() as usize).max(width)
            };
            read(bytes, 0, pitch)
        })
    }

    fn with_video_rows<T>(
        sample: &IMFSample,
        row_bytes: usize,
        rows: usize,
        default_pitch: i32,
        consume: impl FnOnce(&[u8], i64, i64) -> Result<T>,
    ) -> Result<T> {
        let read = |bytes: &[u8], top: i64, pitch: i64| {
            let last = top + pitch * (rows as i64 - 1);
            ensure!(
                pitch.unsigned_abs() >= row_bytes as u64
                    && top.min(last) >= 0
                    && top.max(last) as u64 + row_bytes as u64 <= bytes.len() as u64,
                "Truncated video frame"
            );
            consume(bytes, top, pitch)
        };
        // Source-reader frames can have padding between lines on the GPU. Query
        // the actual surface pitch before asking for a linear buffer copy.
        unsafe {
            if sample.GetBufferCount()? == 1
                && let Ok(surface) = sample.GetBufferByIndex(0)?.cast::<IMF2DBuffer2>()
            {
                let (mut scan, mut start, mut len, mut pitch) =
                    (ptr::null_mut(), ptr::null_mut(), 0, 0);
                if surface
                    .Lock2DSize(
                        MF2DBuffer_LockFlags_Read,
                        &mut scan,
                        &mut pitch,
                        &mut start,
                        &mut len,
                    )
                    .is_ok()
                {
                    let outcome = if let Some(top) = scan.addr().checked_sub(start.addr())
                        && !start.is_null()
                        && top < len as usize
                    {
                        read(
                            std::slice::from_raw_parts(start, len as usize),
                            top as i64,
                            i64::from(pitch),
                        )
                    } else {
                        Err(anyhow::anyhow!("Invalid video surface coordinates"))
                    };
                    surface.Unlock2D()?;
                    return outcome;
                }
            }
        }
        with_sample(sample, |bytes| {
            let declared = default_pitch.unsigned_abs() as usize;
            let packed = bytes.len() / rows;
            let stride = if bytes.len() == row_bytes * rows {
                row_bytes
            } else if bytes.len() % rows == 0 && packed >= row_bytes && packed <= row_bytes + 1024 {
                packed
            } else {
                declared
            } as i64;
            let (top, pitch) = if default_pitch < 0 {
                ((rows as i64 - 1) * stride, -stride)
            } else {
                (0, stride)
            };
            read(bytes, top, pitch)
        })
    }

    fn read(reader: &IMFSourceReader, stream: u32) -> Result<Option<(IMFSample, i64)>> {
        for _ in 0..100_000 {
            let mut sample = None;
            let mut flags = 0;
            let mut stamp = 0;
            unsafe {
                reader.ReadSample(
                    stream,
                    0,
                    None,
                    Some(&mut flags),
                    Some(&mut stamp),
                    Some(&mut sample),
                )?;
            }
            if let Some(sample) = sample {
                return Ok(Some((sample, stamp)));
            }
            if flags & MF_SOURCE_READERF_ENDOFSTREAM.0 as u32 != 0 {
                return Ok(None);
            }
            ensure!(
                flags & MF_SOURCE_READERF_ERROR.0 as u32 == 0,
                "Media decoder failed"
            );
        }
        bail!("Media decoder produced no data")
    }

    fn with_sample<T>(sample: &IMFSample, consume: impl FnOnce(&[u8]) -> Result<T>) -> Result<T> {
        unsafe {
            let buffer = sample.ConvertToContiguousBuffer()?;
            let mut address = ptr::null_mut();
            let mut len = 0;
            buffer.Lock(&mut address, None, Some(&mut len))?;
            let data = if address.is_null() {
                &[]
            } else {
                std::slice::from_raw_parts(address, len as usize)
            };
            let result = consume(data);
            buffer.Unlock()?;
            result
        }
    }

    fn set_pcm(format: &IMFMediaType, bytes: u32, rate: u32) -> Result<()> {
        unsafe {
            format.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, 2)?;
            format.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, rate)?;
            format.SetUINT32(&MF_MT_AUDIO_BLOCK_ALIGNMENT, bytes * 2)?;
            format.SetUINT32(&MF_MT_AUDIO_AVG_BYTES_PER_SECOND, rate * bytes * 2)?;
            format.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, bytes * 8)?;
            format.SetUINT32(&MF_MT_ALL_SAMPLES_INDEPENDENT, 1)?;
        }
        Ok(())
    }

    fn presentation_text(reader: &IMFSourceReader, stream: u32, key: &GUID) -> String {
        unsafe {
            let Ok(value) = reader.GetPresentationAttribute(stream, key) else {
                return String::new();
            };
            let Ok(text) = PropVariantToStringAlloc(&value) else {
                return String::new();
            };
            let result = text.to_string().unwrap_or_default();
            CoTaskMemFree(Some(text.0 as *const _));
            result
        }
    }

    /// The audio streams of a file in file order: `(stream, id, native type)`.
    fn audio_order(reader: &IMFSourceReader, path: &Path) -> Result<Vec<(u32, u32, IMFMediaType)>> {
        let mut streams = Vec::new();
        for stream in 0..64u32 {
            let native = match unsafe { reader.GetNativeMediaType(stream, 0) } {
                Ok(native) => native,
                Err(error) if error.code() == MF_E_INVALIDSTREAMNUMBER => break,
                Err(_) => continue,
            };
            if unsafe { native.GetGUID(&MF_MT_MAJOR_TYPE)? } != MFMediaType_Audio {
                continue;
            }
            streams.push((stream, identifier(reader, stream).unwrap_or(stream), native));
        }
        streams.sort_by_key(|(_, id, _)| *id);
        // Media Foundation may put the system language first; restore the file order.
        if let Some(order) = super::mp4_sound_languages(path) {
            let mut sorted = Vec::new();
            for language in &order {
                if let Some(index) = streams
                    .iter()
                    .position(|(stream, ..)| super::same_language(&presentation_text(reader, *stream, &MF_SD_LANGUAGE), language))
                {
                    sorted.push(streams.remove(index));
                }
            }
            sorted.append(&mut streams);
            streams = sorted;
        }
        Ok(streams)
    }

    fn audio_codec(native: &IMFMediaType) -> codecs::Codec {
        codecs::audio(unsafe { native.GetGUID(&MF_MT_SUBTYPE).unwrap_or_default() }.to_u128())
    }

    pub fn audio_streams(path: &Path) -> Result<Vec<AudioStream>> {
        let _mf = Mf::new()?;
        let reader = source(path, false, false)?;
        Ok(audio_order(&reader, path)?
            .into_iter()
            .enumerate()
            .map(|(index, (stream, id, native))| AudioStream {
                stream,
                id,
                index,
                language: presentation_text(&reader, stream, &MF_SD_LANGUAGE),
                label: presentation_text(&reader, stream, &MF_SD_STREAM_NAME),
                codec: audio_codec(&native).tag,
                channels: unsafe { native.GetUINT32(&MF_MT_AUDIO_NUM_CHANNELS) }.map_or(0, |channels| channels.min(64) as u16),
            })
            .collect())
    }

    /// The container's track identifier of a source reader stream.
    fn identifier(reader: &IMFSourceReader, stream: u32) -> Result<u32> {
        unsafe {
            let mut raw = ptr::null_mut();
            reader.GetServiceForStream(
                MF_SOURCE_READER_MEDIASOURCE.0 as u32,
                &GUID::zeroed(),
                &IMFMediaSource::IID,
                &mut raw,
            )?;
            let source = IMFMediaSource::from_raw(raw);
            let presentation = source.CreatePresentationDescriptor()?;
            let mut selected = windows::core::BOOL::default();
            let mut descriptor = None;
            presentation.GetStreamDescriptorByIndex(stream, &mut selected, &mut descriptor)?;
            Ok(descriptor.context("No stream descriptor")?.GetStreamIdentifier()?)
        }
    }

    /// The picked audio stream set up for PCM output: `(stream, rate, channels, bits)`,
    /// or the codec Windows cannot decode.
    fn open_pcm(reader: &IMFSourceReader, path: &Path, pick: Pick) -> Result<std::result::Result<(u32, u32, u32, u32), Option<codecs::Codec>>> {
        let streams = audio_order(reader, path)?;
        // Stream identifiers of the MPEG-4 source are not track IDs: pick by
        // the position in file order.
        let at = match pick {
            Pick::First => 0,
            Pick::Track { index, .. } => index,
        };
        let Some((audio, _, native)) = streams.get(at) else { return Ok(Err(None)) };
        let audio = *audio;
        // Windows converts even a rate no sound has.
        if unsafe { native.GetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND) }.is_ok_and(|rate| rate > 0 && !super::decode::RATES.contains(&rate)) {
            return Ok(Err(Some(audio_codec(native))));
        }
        let pcm = media_type(MFMediaType_Audio, MFAudioFormat_PCM)?;
        set_pcm(&pcm, 2, RATE)?;
        unsafe {
            reader.SetStreamSelection(MF_SOURCE_READER_ALL_STREAMS.0 as u32, false)?;
            reader.SetStreamSelection(audio, true)?;
            if reader.SetCurrentMediaType(audio, None, &pcm).is_err() {
                let fallback = media_type(MFMediaType_Audio, MFAudioFormat_PCM)?;
                if reader.SetCurrentMediaType(audio, None, &fallback).is_err() {
                    return Ok(Err(Some(audio_codec(native))));
                }
            }
            let actual = reader.GetCurrentMediaType(audio)?;
            let (rate, channels, bits) = (
                actual.GetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND)?,
                actual.GetUINT32(&MF_MT_AUDIO_NUM_CHANNELS)?,
                actual.GetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE)?,
            );
            if rate == 0 || !(1..=32).contains(&channels) || !matches!(bits, 16 | 24 | 32) {
                return Ok(Err(Some(audio_codec(native))));
            }
            Ok(Ok((audio, rate, channels, bits)))
        }
    }

    /// The audio decoders that ship with Windows or its Store extensions.
    pub struct MediaFoundation;

    impl AudioSource for MediaFoundation {
        fn name(&self) -> &'static str {
            "Media Foundation"
        }

        fn streams(&self, path: &Path) -> Result<Vec<AudioStream>> {
            audio_streams(path)
        }

        fn supports(&self, path: &Path, pick: Pick) -> Outcome {
            let result = (|| {
                let _mf = Mf::new()?;
                open_pcm(&source(path, false, false)?, path, pick)
            })();
            match result {
                Ok(Ok(_)) => Outcome::Decoded(0),
                Ok(Err(codec)) => Outcome::Unsupported(codec),
                Err(_) => Outcome::Unsupported(None),
            }
        }

        fn decode(&self, path: &Path, pick: Pick, consume: &mut dyn FnMut(Stereo) -> Result<()>) -> Result<Outcome> {
            let Ok(mf) = Mf::new() else { return Ok(Outcome::Unsupported(None)) };
            let Ok(reader) = source(path, false, false) else { return Ok(Outcome::Unsupported(None)) };
            let (audio, rate, channels, bits) = match open_pcm(&reader, path, pick) {
                Ok(Ok(format)) => format,
                Ok(Err(codec)) => return Ok(Outcome::Unsupported(codec)),
                Err(_) => return Ok(Outcome::Unsupported(None)),
            };
            let width = bits as usize / 8;
            let mut resample = super::decode::Resample::new();
            let mut frame = vec![0.0_f32; channels as usize];
            let mix = super::audio::Mix::new(&super::audio::layout::wave(channels as usize));
            loop {
                let sample = match read(&reader, audio) {
                    Ok(Some((sample, _))) => sample,
                    Ok(None) => break,
                    Err(_) if resample.written == 0 => return Ok(Outcome::Unsupported(None)),
                    Err(error) => return Err(error),
                };
                with_sample(&sample, |bytes| {
                    for chunk in bytes.chunks_exact(channels as usize * width) {
                        for (value, raw) in frame.iter_mut().zip(chunk.chunks_exact(width)) {
                            *value = match raw {
                                [a, b] => f32::from(i16::from_le_bytes([*a, *b])) / 32768.0,
                                [a, b, c] => (i32::from_le_bytes([0, *a, *b, *c]) >> 8) as f32 / 8_388_608.0,
                                [a, b, c, d] => i32::from_le_bytes([*a, *b, *c, *d]) as f32 / 2_147_483_648.0,
                                _ => 0.0,
                            };
                        }
                        resample.push(rate, mix.apply(&frame), consume)?;
                    }
                    Ok(())
                })?;
            }
            resample.finish(consume)?;
            drop(reader);
            drop(mf);
            Ok(Outcome::Decoded(resample.written))
        }
    }

    pub fn extract_audio_stream(path: &Path, pick: Pick, out: &Path, progress: &dyn Fn(f64) -> Result<()>) -> Result<()> {
        let _mf = Mf::new()?;
        let options = attrs()?;
        unsafe { options.SetUINT32(&MF_SINK_WRITER_DISABLE_THROTTLING, 1)? };
        let writer = Sink::create(out, Some(&options))?;
        let audio = add_aac(&writer)?;
        unsafe { writer.BeginWriting()? };
        let block = RATE as usize / 10;
        let mut bytes = Vec::with_capacity(block * 4);
        let mut written: u64 = 0;
        let flush = |bytes: &mut Vec<u8>, written: &mut u64| -> Result<()> {
            let frames = (bytes.len() / 4) as u64;
            if frames == 0 {
                return Ok(());
            }
            let at = audio_ticks(*written);
            let duration = audio_ticks(*written + frames) - at;
            unsafe { writer.WriteSample(audio, &sink_sample(bytes, at, duration)?)? };
            *written += frames;
            bytes.clear();
            if *written % u64::from(RATE) < frames {
                progress(*written as f64 / f64::from(RATE))?;
            }
            Ok(())
        };
        super::decode::decode(path, pick, |[left, right]| {
            bytes.extend_from_slice(&pcm16(left).to_le_bytes());
            bytes.extend_from_slice(&pcm16(right).to_le_bytes());
            if bytes.len() >= block * 4 {
                flush(&mut bytes, &mut written)?;
            }
            Ok(())
        })?;
        flush(&mut bytes, &mut written)?;
        ensure!(written > 0, "The audio track is empty");
        writer.finish()
    }

    fn sink_sample(bytes: &[u8], at: i64, duration: i64) -> Result<IMFSample> {
        unsafe {
            let buffer = MFCreateMemoryBuffer(bytes.len().try_into()?)?;
            let mut address = ptr::null_mut();
            buffer.Lock(&mut address, None, None)?;
            ptr::copy_nonoverlapping(bytes.as_ptr(), address, bytes.len());
            buffer.Unlock()?;
            buffer.SetCurrentLength(bytes.len().try_into()?)?;
            let sample = MFCreateSample()?;
            sample.SetSampleTime(at)?;
            sample.SetSampleDuration(duration)?;
            sample.AddBuffer(&buffer)?;
            Ok(sample)
        }
    }

    fn video_type(subtype: GUID, settings: VideoOptions) -> Result<IMFMediaType> {
        let format = media_type(MFMediaType_Video, subtype)?;
        unsafe {
            format.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
            format.SetUINT64(&MF_MT_FRAME_SIZE, pair(settings.width, settings.height))?;
            format.SetUINT64(&MF_MT_FRAME_RATE, pair(settings.fps, 1))?;
            format.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, pair(1, 1))?;
        }
        Ok(format)
    }

    fn add_aac(writer: &IMFSinkWriter) -> Result<u32> {
        let aac = media_type(MFMediaType_Audio, MFAudioFormat_AAC)?;
        let pcm = media_type(MFMediaType_Audio, MFAudioFormat_PCM)?;
        set_pcm(&pcm, 2, RATE)?;
        unsafe {
            aac.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, 2)?;
            aac.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, RATE)?;
            aac.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 16)?;
            aac.SetUINT32(&MF_MT_AUDIO_AVG_BYTES_PER_SECOND, 24_000)?;
            let audio = writer.AddStream(&aac)?;
            writer.SetInputMediaType(audio, &pcm, None)?;
            Ok(audio)
        }
    }

    struct AudioMux<'a> {
        mixer: &'a mut Mixer,
        stream: u32,
        source_start: u64,
        cursor: u64,
        mixed: Vec<Stereo>,
        bytes: Vec<u8>,
    }

    impl<'a> AudioMux<'a> {
        fn new(mixer: &'a mut Mixer, stream: u32, source_start: u64) -> Self {
            Self {
                mixer,
                stream,
                source_start,
                cursor: 0,
                mixed: Vec::new(),
                bytes: Vec::new(),
            }
        }

        fn advance(&mut self, writer: &IMFSinkWriter, target: u64) -> Result<()> {
            while self.cursor < target {
                let first = self.cursor;
                let end = target.min(first + 4096);
                self.mixed.resize((end - first) as usize, [0.; 2]);
                self.mixer
                    .render(self.source_start + first, &mut self.mixed)?;
                self.bytes.clear();
                for sample in self.mixed.iter().flatten() {
                    self.bytes.extend(pcm16(*sample).to_le_bytes());
                }
                let audio = sink_sample(
                    &self.bytes,
                    audio_ticks(first),
                    audio_ticks(end) - audio_ticks(first),
                )?;
                unsafe {
                    writer.WriteSample(self.stream, &audio)?;
                }
                self.cursor = end;
            }
            Ok(())
        }
    }

    /// A file being encoded. When the work is given up its encoder still finishes what it was
    /// handed: the one of NVIDIA cards can take the program down when it is released at work.
    struct Sink {
        writer: IMFSinkWriter,
        finished: bool,
    }

    impl Sink {
        fn create(path: &Path, options: Option<&IMFAttributes>) -> Result<Self> {
            let url = wide(path);
            Ok(Self { writer: unsafe { MFCreateSinkWriterFromURL(PCWSTR(url.as_ptr()), None, options)? }, finished: false })
        }

        /// Completes the file.
        fn finish(mut self) -> Result<()> {
            self.finished = true;
            Ok(unsafe { self.writer.Finalize()? })
        }
    }

    impl std::ops::Deref for Sink {
        type Target = IMFSinkWriter;

        fn deref(&self) -> &IMFSinkWriter {
            &self.writer
        }
    }

    impl Drop for Sink {
        fn drop(&mut self) {
            if !self.finished {
                let _ = unsafe { self.writer.Finalize() };
            }
        }
    }

    /// Writes the mix from `from` to `to` (seconds) as AAC in the M4A file `out`.
    pub fn encode_sound(out: &Path, mixer: &mut Mixer, from: f64, to: f64, progress: impl Fn(f32) -> Result<()>) -> Result<()> {
        let _mf = Mf::new()?;
        let options = attrs()?;
        let (writer, stream) = unsafe {
            options.SetUINT32(&MF_SINK_WRITER_DISABLE_THROTTLING, 1)?;
            let writer = Sink::create(out, Some(&options))?;
            let stream = add_aac(&writer)?;
            writer.BeginWriting()?;
            (writer, stream)
        };
        let first = (from * f64::from(RATE)).round() as u64;
        let frames = (((to - from) * f64::from(RATE)).round() as u64).max(1);
        let mut audio = AudioMux::new(mixer, stream, first);
        let mut done = 0;
        while done < frames {
            done = (done + u64::from(RATE)).min(frames);
            audio.advance(&writer, done)?;
            progress(done as f32 / frames as f32)?;
        }
        writer.finish()
    }

    pub fn encode(
        path: &Path,
        source: &Path,
        mixer: &mut Mixer,
        settings: VideoOptions,
        progress: impl Fn(f32) -> Result<()>,
    ) -> Result<()> {
        // On a busy computer Windows now and then finishes a file of a single picture before
        // it has taken the picture in, and reports that there was none: it works the next time.
        let mut tries = 0;
        loop {
            tries += 1;
            match encode_once(path, source, mixer, settings, &progress) {
                Err(error) if tries < 5 && error.downcast_ref::<windows::core::Error>().is_some_and(|error| error.code() == MF_E_SINK_NO_SAMPLES_PROCESSED) => {}
                result => return result,
            }
        }
    }

    fn encode_once(
        path: &Path,
        source: &Path,
        mixer: &mut Mixer,
        settings: VideoOptions,
        progress: impl Fn(f32) -> Result<()>,
    ) -> Result<()> {
        let VideoOptions {
            from,
            to,
            width,
            height,
            fps,
            bitrate,
            acceleration,
            ..
        } = settings;
        let (widest, highest) = super::picture_limits(height > width);
        ensure!(
            (2..=widest).contains(&width)
                && (2..=highest).contains(&height)
                && width % 2 == 0
                && height % 2 == 0
                && (1..=120).contains(&fps)
                && (100_000..=100_000_000).contains(&bitrate)
                && 0.0 <= from
                && from < to,
            "Invalid MP4 settings"
        );
        let hardware = acceleration != Acceleration::Off;
        // The sink writer needs COM and Media Foundation on this thread, whatever reads the frames.
        let _mf = Mf::new()?;
        let mut feed = Feed::open(source, hardware, width, height)?;
        ensure!(
            to <= feed.duration() + 0.05,
            "Export extends past the source"
        );
        let dir = tempfile::tempdir_in(crate::archive::parent(path))?;
        let temp = dir.path().join("export.mp4");
        let options = attrs()?;
        let writer = unsafe {
            options.SetUINT32(
                &MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS,
                u32::from(hardware),
            )?;
            options.SetUINT32(&MF_SINK_WRITER_DISABLE_THROTTLING, 1)?;
            Sink::create(&temp, Some(&options))?
        };
        let h264 = video_type(MFVideoFormat_H264, settings)?;
        let nv12 = video_type(MFVideoFormat_NV12, settings)?;
        let (video_stream, audio_stream) = unsafe {
            h264.SetUINT32(&MF_MT_AVG_BITRATE, bitrate)?;
            let video = writer.AddStream(&h264)?;
            writer.SetInputMediaType(video, &nv12, None)?;
            let audio = add_aac(&writer)?;
            writer.BeginWriting()?;
            (video, audio)
        };
        // A decimal range such as 0.1..0.8 at 30 fps can round to
        // 21.000000000000004 frames. Never append a zero-duration sample.
        let mut count = ((to - from) * f64::from(fps)).ceil() as u64;
        if count > 1 && ticks((count - 1) as f64 / f64::from(fps)) >= ticks(to - from) {
            count -= 1;
        }
        let first_audio = (from * f64::from(RATE)).round() as u64;
        let mut audio = AudioMux::new(mixer, audio_stream, first_audio);
        let last_audio = ((to - from) * f64::from(RATE)).round() as u64;
        for i in 0..count {
            let at = i as f64 / f64::from(fps);
            let next = ((i + 1) as f64 / f64::from(fps)).min(to - from);
            let sample = sink_sample(feed.nv12(from + at)?, ticks(at), ticks(next) - ticks(at))?;
            unsafe {
                writer.WriteSample(video_stream, &sample)?;
            }
            let b = ((i + 1) * u64::from(RATE) / u64::from(fps)).min(last_audio);
            audio.advance(&writer, b)?;
            progress(0.95 * ((i + 1) as f32 / count as f32))?;
        }
        audio.advance(&writer, last_audio)?;
        let bt709 = feed.bt709();
        drop(feed);
        writer.finish()?;
        crate::archive::atomic_write(path, |target| {
            // Finalize and copying large encoded files can take seconds. Keep cancellation
            // live until the replacement file is complete.
            progress(0.95)?;
            if bt709 {
                // Media Foundation's encoder leaves the colour out of the stream: the MP4
                // `colr` box carries it instead.
                super::mux::copy(target, super::mux::Format::Mp4, &temp, super::mux::Start::Beginning, None, Some(&temp), true, &|p| progress(0.95 + p * 0.05))
            } else {
                use std::io::{Read, Write};
                let mut source = std::fs::File::open(&temp)?;
                let size = source.metadata()?.len().max(1);
                let mut buffer = vec![0; 1024 * 1024];
                let mut written = 0u64;
                loop {
                    let n = source.read(&mut buffer)?;
                    if n == 0 { break; }
                    target.write_all(&buffer[..n])?;
                    written += n as u64;
                    progress(0.95 + 0.05 * (written as f32 / size as f32))?;
                }
                progress(1.0)
            }
        })
    }

    /// Where the encoder's NV12 frames come from: Media Foundation's video processor, its RGB
    /// frames converted here, or the in-app engine's frames converted here.
    enum Feed {
        Scaled(Reader),
        Rgb(Reader, super::nv12::Converter, Vec<u8>),
        Engine(super::video::Player, (usize, usize), Vec<u8>),
    }

    impl Feed {
        fn open(source: &Path, hardware: bool, width: u32, height: u32) -> Result<Self> {
            let size = (width as usize, height as usize);
            let engine = |plan: &mut super::Plan, path: &Path| plan.player(path, hardware).map(|player| Feed::Engine(player, size, vec![0; size.0 * size.1 * 3 / 2]));
            let windows = || {
                Reader::scaled(source, hardware, width, height).map(Feed::Scaled).or_else(|_| {
                    Reader::open(source, hardware).map(|reader| Feed::Rgb(reader, super::nv12::Converter::new(size.0, size.1), vec![0; size.0 * size.1 * 3 / 2]))
                })
            };
            // Media Foundation stamps the pictures of transport streams by their keyframes;
            // the engine reads the whole stream to index it, which an encode does anyway.
            let stream = std::fs::File::open(source).ok().and_then(|mut file| {
                use std::io::Read;
                let mut head = [0u8; 4096];
                let length = file.read(&mut head).ok()?;
                super::demux::sniff(&head[..length])
            });
            if matches!(stream, Some(super::demux::Container::MpegTs | super::demux::Container::MpegPs))
                && let Ok(player) = super::demux::open(source).and_then(|demuxer| super::video::Player::from_demuxer(demuxer, super::video::default_factories()))
            {
                return Ok(Feed::Engine(player, size, vec![0; size.0 * size.1 * 3 / 2]));
            }
            super::Plan::new(source).run(source, windows, |plan, path| engine(plan, path))
        }

        /// Whether the frames are converted here, to BT.709 studio range.
        fn bt709(&self) -> bool {
            !matches!(self, Feed::Scaled(_))
        }

        fn duration(&self) -> f64 {
            match self {
                Feed::Scaled(reader) | Feed::Rgb(reader, ..) => reader.info.duration,
                Feed::Engine(player, ..) => player.info().duration,
            }
        }

        /// The NV12 frame shown at `time`.
        fn nv12(&mut self, time: f64) -> Result<&[u8]> {
            match self {
                Feed::Scaled(reader) => reader.nv12(time),
                Feed::Rgb(reader, converter, pixels) => {
                    converter.convert(&reader.frame(time, None)?, pixels);
                    Ok(pixels)
                }
                Feed::Engine(player, (width, height), pixels) => {
                    let frame = player.frame_at(time)?;
                    super::video::convert::to_nv12(&frame, *width, *height, pixels);
                    Ok(pixels)
                }
            }
        }
    }

    #[cfg(test)]
    #[test]
    fn decodes_and_exports_a_synthetic_clip() -> Result<()> {
        const WIDTH: usize = 322;
        const HEIGHT: usize = 240;
        let dir = tempfile::tempdir()?;
        let input = dir.path().join("source.mp4");
        let output = dir.path().join("export.mp4");
        let _mf = Mf::new()?;
        let path = wide(&input);
        let settings = VideoOptions {
            from: 0.0,
            to: 1.0,
            width: WIDTH as u32,
            height: HEIGHT as u32,
            fps: 24,
            bitrate: 1_000_000,
            acceleration: Acceleration::Off,
            copy_video: false,
        };
        let writer = unsafe { MFCreateSinkWriterFromURL(PCWSTR(path.as_ptr()), None, None)? };
        let h264 = video_type(MFVideoFormat_H264, settings)?;
        let nv12 = video_type(MFVideoFormat_NV12, settings)?;
        let stream = unsafe {
            h264.SetUINT32(&MF_MT_AVG_BITRATE, settings.bitrate)?;
            let stream = writer.AddStream(&h264)?;
            writer.SetInputMediaType(stream, &nv12, None)?;
            writer.BeginWriting()?;
            stream
        };
        let mut image = vec![128; WIDTH * HEIGHT * 3 / 2];
        for y in 0..HEIGHT {
            let row = &mut image[y * WIDTH..(y + 1) * WIDTH];
            row[..WIDTH / 2].fill(if y < HEIGHT / 2 { 208 } else { 44 });
            row[WIDTH / 2..].fill(120);
        }
        for i in 0..24 {
            let at = ticks(f64::from(i) / 24.0);
            let end = ticks(f64::from(i + 1) / 24.0);
            unsafe {
                writer.WriteSample(stream, &sink_sample(&image, at, end - at)?)?;
            }
        }
        unsafe {
            writer.Finalize()?;
        }
        drop(writer);
        // The video processor scales to NV12 without shifting levels or planes.
        let mut scaled = Reader::scaled(&input, false, 160, 120)?;
        let nv12 = scaled.nv12(0.3)?.to_vec();
        assert_eq!(nv12.len(), 160 * 120 * 3 / 2);
        let luma = |x: usize, y: usize| i32::from(nv12[y * 160 + x]);
        for (x, y, expected) in [(10, 6, 208), (10, 110, 44), (125, 40, 120)] {
            assert!((luma(x, y) - expected).abs() <= 6, "Luma at {x},{y}: {}", luma(x, y));
        }
        for value in &nv12[160 * 120..] {
            assert!((i32::from(*value) - 128).abs() <= 6, "Chroma {value}");
        }
        let mut reader = Reader::open(&input, false)?;
        let frame = reader.frame(0.3, None)?;
        assert_eq!((frame.width, frame.height), (WIDTH, HEIGHT));
        let sample = |x, y| frame.rgba[(y * WIDTH + x) * 4];
        assert!(sample(20, 12) > sample(20, 220), "Frame is upside down");
        assert!(
            sample(20, 80) > sample(250, 80) + 35,
            "Decoder skewed a row with padded pitch"
        );
        let store = crate::archive::Store::new(dir.path().join("workspace"))?;
        let mut scene = crate::model::Scene::new("Synthetic video".into());
        scene.media.video = Some(store.add(&input, false)?);
        scene.media.video_has_audio = Some(false);
        let mut mixer = Mixer::prepare(&scene, &store, None, None)?;
        let passthrough = dir.path().join("passthrough.mp4");
        super::export(&passthrough, &input, &mut mixer, VideoOptions { copy_video: true, ..settings }, |_| Ok(()))?;
        assert!(probe(&passthrough)?.has_audio);
        let hash = |path: &Path| -> Result<Vec<Vec<u8>>> {
            let reader = source(path, false, false)?;
            let mut samples = Vec::new();
            while let Some((sample, _)) = read(&reader, VIDEO)? {
                samples.push(with_sample(&sample, |bytes| Ok(bytes.to_vec()))?);
            }
            Ok(samples)
        };
        assert_eq!(
            hash(&input)?,
            hash(&passthrough)?,
            "Compressed H.264 transfer changed the video bytes"
        );
        encode(
            &output,
            &input,
            &mut mixer,
            VideoOptions {
                from: 0.25,
                to: 0.8,
                ..settings
            },
            |_| Ok(()),
        )?;
        let exported = probe(&output)?;
        assert!(exported.has_audio);
        assert!(
            (exported.duration - 0.55).abs() < 0.10,
            "Duration {}",
            exported.duration
        );
        // QuickTime (`qt  ` brand) and M4V copies decode, also once stored as `.mp4`.
        let mut quicktime = std::fs::read(&input)?;
        assert_eq!(&quicktime[4..8], b"ftyp");
        quicktime[8..12].copy_from_slice(b"qt  ");
        let mov = dir.path().join("clip.mov");
        let m4v = dir.path().join("clip.m4v");
        std::fs::write(&mov, &quicktime)?;
        std::fs::copy(&input, &m4v)?;
        for path in [&mov, &m4v] {
            let (info, codec, portable) = check_video(path)?;
            assert_eq!((info.width, info.height, codec.tag.as_str(), portable), (WIDTH as u32, HEIGHT as u32, "h264", true));
            let stored = store.path(&store.add(path, false)?)?;
            assert_eq!(crate::archive::extension(&stored).as_deref(), Some("mp4"));
            assert!((probe(&stored)?.duration - 1.0).abs() < 0.1);
            Reader::open(&stored, false)?.frame(0.5, None)?;
        }
        Ok(())
    }

    /// Writes an H.264 clip for tests: `frames` frames at `fps` whose left
    /// half is grey at luma `16 + 8 × frame` (see `test_clip_frame`), with
    /// each of `sounds` as an AAC track.
    #[cfg(test)]
    pub(crate) fn write_test_clip(path: &Path, width: u32, height: u32, fps: u32, frames: u32, sounds: &[&[Stereo]]) -> Result<()> {
        let _mf = Mf::new()?;
        let url = wide(path);
        let settings = VideoOptions {
            from: 0.0,
            to: 1.0,
            width,
            height,
            fps,
            bitrate: 2_000_000,
            acceleration: Acceleration::Off,
            copy_video: false,
        };
        let writer = unsafe { MFCreateSinkWriterFromURL(PCWSTR(url.as_ptr()), None, None)? };
        let h264 = video_type(MFVideoFormat_H264, settings)?;
        let nv12 = video_type(MFVideoFormat_NV12, settings)?;
        let (video, audio) = unsafe {
            h264.SetUINT32(&MF_MT_AVG_BITRATE, settings.bitrate)?;
            let video = writer.AddStream(&h264)?;
            writer.SetInputMediaType(video, &nv12, None)?;
            let audio = sounds.iter().map(|_| add_aac(&writer)).collect::<Result<Vec<_>>>()?;
            writer.BeginWriting()?;
            (video, audio)
        };
        let (w, h) = (width as usize, height as usize);
        let mut image = vec![128u8; w * h * 3 / 2];
        let mut sent = 0usize;
        let mut send_audio = |until: usize| -> Result<()> {
            for (stream, sound) in audio.iter().zip(sounds) {
                let until = until.min(sound.len());
                if until > sent {
                    let bytes: Vec<u8> = sound[sent..until].iter().flatten().flat_map(|value| pcm16(*value).to_le_bytes()).collect();
                    let at = audio_ticks(sent as u64);
                    unsafe { writer.WriteSample(*stream, &sink_sample(&bytes, at, audio_ticks(until as u64) - at)?)? };
                }
            }
            sent = until.min(sounds.iter().map(|sound| sound.len()).max().unwrap_or(0));
            Ok(())
        };
        for frame in 0..frames {
            let level = (16 + 8 * frame).min(235) as u8;
            for y in 0..h {
                image[y * w..y * w + w / 2].fill(level);
                image[y * w + w / 2..(y + 1) * w].fill(if y < h / 2 { 200 } else { 60 });
            }
            let at = ticks(f64::from(frame) / f64::from(fps));
            let end = ticks(f64::from(frame + 1) / f64::from(fps));
            unsafe { writer.WriteSample(video, &sink_sample(&image, at, end - at)?)? };
            send_audio(((u64::from(frame) + 1) * u64::from(RATE) / u64::from(fps)) as usize)?;
        }
        send_audio(usize::MAX)?;
        match unsafe { writer.Finalize() } {
            // Under load Windows now and then misses the picture of a clip that has only one.
            Err(error) if error.code() == MF_E_SINK_NO_SAMPLES_PROCESSED && frames > 0 => write_test_clip(path, width, height, fps, frames, sounds),
            result => Ok(result?),
        }
    }

    /// The compressed video samples of a file, in order.
    #[cfg(test)]
    pub(crate) fn video_packets(path: &Path) -> Result<Vec<Vec<u8>>> {
        let _mf = Mf::new()?;
        let reader = source(path, false, false)?;
        let mut samples = Vec::new();
        while let Some((sample, _)) = read(&reader, VIDEO)? {
            samples.push(with_sample(&sample, |bytes| Ok(bytes.to_vec()))?);
        }
        Ok(samples)
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn padded_luma_planes_are_recognised_by_their_size() {
            // 1088 lines for 1080, with a pitch of its own.
            assert_eq!(nv12_rows(2048 * 1088 * 3 / 2, 2048, 1080), 1088);
            assert_eq!(nv12_rows(1920 * 1080 * 3 / 2, 1920, 1080), 1080);
            // Neither spare bytes at the end nor missing ones make padding.
            assert_eq!(nv12_rows(1920 * 1080 * 3 / 2 + 4096, 1920, 1080), 1080);
            assert_eq!(nv12_rows(1000, 1920, 1080), 1080);
            assert_eq!(nv12_rows(1000, 0, 1080), 1080);
        }

        /// The rows of a picture two pixels (8 bytes) wide and four high.
        fn rows(bytes: &[u8], pitch: i32) -> Result<Vec<u8>> {
            let sample = sink_sample(bytes, 0, 1)?;
            with_video_rows(&sample, 8, 4, pitch, |bytes, top, pitch| Ok((0..4).map(|row| bytes[(top + pitch * row) as usize]).collect()))
        }

        #[test]
        fn picture_rows_are_found_in_packed_padded_and_flipped_buffers() -> Result<()> {
            let _mf = Mf::new()?;
            // Every byte says its row.
            let image = |pitch: usize| -> Vec<u8> { (0..4u8).flat_map(|row| vec![row; pitch]).collect() };
            assert_eq!(rows(&image(8), 8)?, [0, 1, 2, 3]);
            assert_eq!(rows(&image(16), 16)?, [0, 1, 2, 3]);
            // The buffer's own size counts where it disagrees with the declared pitch.
            assert_eq!(rows(&image(12), 8)?, [0, 1, 2, 3]);
            // A negative pitch stores the last row first.
            assert_eq!(rows(&image(8), -8)?, [3, 2, 1, 0]);
            assert_eq!(rows(&image(16), -16)?, [3, 2, 1, 0]);
            // The padding of the last row may be missing.
            assert_eq!(rows(&image(16)[..16 * 3 + 9], 16)?, [0, 1, 2, 3]);
            for (bytes, pitch) in [(&image(8)[..31], 8), (&image(16)[..16 * 3 + 7], 16), (&image(8)[..4], 8), (&image(8)[..31], -8), (&[1][..], 0)] {
                let error = rows(bytes, pitch).unwrap_err();
                assert_eq!(error.to_string(), "Truncated video frame", "{} bytes", bytes.len());
            }
            Ok(())
        }

        #[test]
        fn picture_planes_are_found_in_packed_and_padded_buffers() -> Result<()> {
            let _mf = Mf::new()?;
            let planes = |length: usize, height: usize, pitch: i32| with_video_planes(&sink_sample(&vec![0; length], 0, 1)?, 6, height, pitch, |_, top, pitch, chroma| Ok((top, pitch, chroma)));
            assert_eq!(planes(6 * 15, 10, 6)?, (0, 6, 60));
            assert_eq!(planes(8 * 15, 10, 6)?, (0, 8, 80));
            // Twelve lines of luma for ten.
            assert_eq!(planes(7 * 18, 10, 7)?, (0, 7, 84));
            for length in [1, 6 * 14, 6 * 15 - 1] {
                assert_eq!(planes(length, 10, 6).unwrap_err().to_string(), "Truncated video frame", "{length} bytes");
            }
            Ok(())
        }
    }
}

#[cfg(all(test, windows))]
pub(crate) use native::{video_packets, write_test_clip};

/// A video opened with Media Foundation only, as Windows' own players read it.
#[cfg(all(test, windows))]
pub(crate) fn windows_video(path: &Path) -> Result<Box<dyn VideoSource>> {
    Ok(Box::new(native::Reader::open(path, false)?))
}

/// The frame number a frame of [`write_test_clip`] shows.
#[cfg(all(test, windows))]
pub(crate) fn test_clip_frame(frame: &Frame) -> f64 {
    let red = f64::from(frame.rgba[(frame.height / 2 * frame.width + frame.width / 4) * 4]);
    (red * 219.0 / 255.0) / 8.0
}
