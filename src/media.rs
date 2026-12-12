use crate::audio::{Mixer, Stereo};
use anyhow::{Result, bail};
use crossbeam_channel::{Receiver, bounded};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex};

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

pub struct Preview {
    latest: Arc<(Mutex<FrameRequest>, Condvar)>,
    frames: Receiver<(u64, Result<Frame>)>,
    source: u64,
}

impl Preview {
    pub fn new(wake: impl Fn() + Send + 'static) -> Self {
        let latest = Arc::new((Mutex::new(FrameRequest::default()), Condvar::new()));
        let worker = latest.clone();
        let (tx, frames) = bounded(1);
        let discard_old = frames.clone();
        std::thread::spawn(move || {
            let (lock, changed) = &*worker;
            let mut last_serial = 0;
            let mut last_source = u64::MAX;
            let mut video = None;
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
                    video = path.as_ref().map(|path| native::Reader::open(path, true));
                    last_source = source;
                }
                let result = match &mut video {
                    Some(Ok(reader)) => reader.frame(time, Some((1280, 720))),
                    Some(Err(error)) => Err(anyhow::anyhow!("{error:#}")),
                    None => continue,
                };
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
        let (lock, signal) = &*self.latest;
        let mut work = lock.lock().unwrap();
        if (work.seconds - seconds).abs() > 0.01 {
            work.seconds = seconds;
            work.serial += 1;
            signal.notify_one();
        }
    }

    pub fn frame(&self) -> Option<Result<Frame>> {
        self.frames
            .try_iter()
            .filter_map(|(source, frame)| (source == self.source).then_some(frame))
            .last()
    }
}

impl Drop for Preview {
    fn drop(&mut self) {
        let (lock, changed) = &*self.latest;
        lock.lock().unwrap().closed = true;
        changed.notify_one();
    }
}

pub fn probe(path: &Path) -> Result<VideoInfo> {
    native::probe(path)
}

pub fn decode_audio(path: &Path, consume: impl FnMut(Stereo) -> Result<()>) -> Result<u64> {
    native::decode_audio_stream(path, None, consume)
}

/// One audio stream of a video file.
#[derive(Clone, Debug, PartialEq)]
pub struct AudioStream {
    pub stream: u32,
    pub language: String,
    pub label: String,
    pub codec: String,
}

/// The audio streams of a media file, in file order.
pub fn audio_streams(path: &Path) -> Result<Vec<AudioStream>> {
    native::audio_streams(path)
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

/// Whether a BCP 47 / ISO 639-1 code and an ISO 639-2 code name the same language.
fn same_language(short: &str, long: &str) -> bool {
    const PAIRS: &[(&str, &str)] = &[
        ("ja", "jpn"), ("es", "spa"), ("pt", "por"), ("pl", "pol"), ("nl", "nld"), ("nl", "dut"), ("de", "ger"), ("fr", "fre"),
        ("zh", "chi"), ("cs", "cze"), ("el", "gre"), ("sv", "swe"), ("da", "dan"), ("fi", "fin"), ("hu", "hun"), ("he", "heb"),
        ("ar", "ara"), ("tr", "tur"), ("vi", "vie"), ("th", "tha"), ("id", "ind"), ("ko", "kor"), ("no", "nor"), ("nb", "nob"),
    ];
    let short = short.split(['-', '_']).next().unwrap_or_default().to_ascii_lowercase();
    let long = long.to_ascii_lowercase();
    if short.is_empty() || long == "und" {
        return short.is_empty() && (long.is_empty() || long == "und");
    }
    short == long || long.starts_with(&short) || PAIRS.iter().any(|(a, b)| *a == short && *b == long)
}

/// Writes one audio stream of `path` to `out` as AAC in an M4A container.
pub fn extract_audio_stream(path: &Path, stream: u32, out: &Path) -> Result<()> {
    native::extract_audio_stream(path, stream, out)
}

/// Decodes one audio stream (see [`audio_streams`]) to stereo at the project rate.
pub fn decode_audio_stream(path: &Path, stream: u32, consume: impl FnMut(Stereo) -> Result<()>) -> Result<u64> {
    native::decode_audio_stream(path, Some(stream), consume)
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

pub fn export(
    path: &Path,
    source: &Path,
    mixer: &mut Mixer,
    settings: VideoOptions,
    progress: impl Fn(f32) -> Result<()>,
) -> Result<()> {
    if settings.copy_video && settings.from == 0.0 {
        match native::copy_h264(path, source, mixer, settings.to, &progress) {
            Ok(()) => return Ok(()),
            Err(_) => progress(0.0)?,
        }
    }
    if settings.acceleration == Acceleration::Auto {
        match native::encode(path, source, mixer, settings, &progress) {
            Ok(()) => return Ok(()),
            Err(_) => progress(0.0)?,
        }
        native::encode(
            path,
            source,
            mixer,
            VideoOptions {
                acceleration: Acceleration::Off,
                ..settings
            },
            progress,
        )
    } else {
        native::encode(path, source, mixer, settings, progress)
    }
}

#[cfg(not(windows))]
mod native {
    use super::*;
    pub struct Reader;
    impl Reader {
        pub fn open(_: &Path, _: bool) -> Result<Self> {
            bail!("Video requires Windows Media Foundation")
        }
        pub fn frame(&mut self, _: f64, _: Option<(usize, usize)>) -> Result<Frame> {
            bail!("Video requires Windows Media Foundation")
        }
    }
    pub fn probe(_: &Path) -> Result<VideoInfo> {
        bail!("Video requires Windows Media Foundation")
    }
    pub fn decode_audio_stream(_: &Path, _: Option<u32>, _: impl FnMut(Stereo) -> Result<()>) -> Result<u64> {
        bail!("Audio codec is unavailable")
    }
    pub fn audio_streams(_: &Path) -> Result<Vec<AudioStream>> {
        Ok(Vec::new())
    }
    pub fn extract_audio_stream(_: &Path, _: u32, _: &Path) -> Result<()> {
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
    pub fn copy_h264(
        _: &Path,
        _: &Path,
        _: &mut Mixer,
        _: f64,
        _: impl Fn(f32) -> Result<()>,
    ) -> Result<()> {
        bail!("Video requires Windows Media Foundation")
    }
}

#[cfg(windows)]
mod native {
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

    struct Mf {
        owns_com_init: bool,
    }
    impl Mf {
        fn new() -> Result<Self> {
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
        path.as_os_str().encode_wide().chain([0]).collect()
    }
    fn pair(a: u32, b: u32) -> u64 {
        u64::from(a) << 32 | u64::from(b)
    }
    fn split(pair: u64) -> (u32, u32) {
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

    fn source(path: &Path, processing: bool, hardware: bool) -> Result<IMFSourceReader> {
        ensure!(path.is_file(), "Media file is unavailable");
        let path = wide(path);
        let options = attrs()?;
        unsafe {
            options.SetUINT32(
                &MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS,
                u32::from(hardware),
            )?;
            if processing {
                options.SetUINT32(&MF_SOURCE_READER_ENABLE_VIDEO_PROCESSING, 1)?;
            }
            Ok(MFCreateSourceReaderFromURL(
                PCWSTR(path.as_ptr()),
                &options,
            )?)
        }
    }

    fn media_type(major: GUID, subtype: GUID) -> Result<IMFMediaType> {
        unsafe {
            let format = MFCreateMediaType()?;
            format.SetGUID(&MF_MT_MAJOR_TYPE, &major)?;
            format.SetGUID(&MF_MT_SUBTYPE, &subtype)?;
            Ok(format)
        }
    }

    fn info(reader: &IMFSourceReader) -> Result<VideoInfo> {
        unsafe {
            let native = reader
                .GetNativeMediaType(VIDEO, 0)
                .context("File has no supported video track")?;
            let (width, height) = split(native.GetUINT64(&MF_MT_FRAME_SIZE)?);
            let (fps, den) = split(native.GetUINT64(&MF_MT_FRAME_RATE).unwrap_or(pair(30, 1)));
            let variant = reader
                .GetPresentationAttribute(MF_SOURCE_READER_MEDIASOURCE.0 as u32, &MF_PD_DURATION)?;
            let duration = PropVariantToUInt64(&variant)? as f64 / TICKS;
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
        info(&source(path, false, false)?)
    }

    pub struct Reader {
        source: IMFSourceReader,
        info: VideoInfo,
        last: Option<(f64, Frame)>,
        stride: i32,
        _mf: Mf,
    }

    impl Reader {
        pub fn open(path: &Path, hardware: bool) -> Result<Self> {
            let mf = Mf::new()?;
            let source = source(path, true, hardware)?;
            let info = info(&source)?;
            let stride = unsafe {
                source.SetStreamSelection(MF_SOURCE_READER_ALL_STREAMS.0 as u32, false)?;
                source.SetStreamSelection(VIDEO, true)?;
                let format = media_type(MFMediaType_Video, MFVideoFormat_RGB32)?;
                source
                    .SetCurrentMediaType(VIDEO, None, &format)
                    .context("Video codec cannot produce RGB frames")?;
                let actual = source.GetCurrentMediaType(VIDEO)?;
                actual
                    .GetUINT32(&MF_MT_DEFAULT_STRIDE)
                    .map(|v| v as i32)
                    .unwrap_or(-(info.width as i32 * 4))
            };
            Ok(Self {
                source,
                info,
                last: None,
                stride,
                _mf: mf,
            })
        }

        pub fn frame(&mut self, time: f64, limit: Option<(usize, usize)>) -> Result<Frame> {
            let target = time.clamp(
                0.0,
                (self.info.duration - 1.0 / f64::from(self.info.fps.max(1.0))).max(0.0),
            );
            let tolerance = 0.48 / f64::from(self.info.fps.max(1.0));
            if let Some((when, frame)) = &self.last
                && (target - when).abs() < tolerance
            {
                return Ok(frame.clone());
            }
            if self
                .last
                .as_ref()
                .is_none_or(|(when, _)| target < *when || target - *when > 0.5)
            {
                let position = PROPVARIANT::from(ticks(target));
                unsafe {
                    self.source.SetCurrentPosition(&GUID::zeroed(), &position)?;
                }
                self.last = None;
            }
            while let Some((sample, stamp)) = read(&self.source, VIDEO)? {
                let position = stamp as f64 / TICKS;
                if position + tolerance < target {
                    continue;
                }
                let source_width = self.info.width as usize;
                let source_height = self.info.height as usize;
                let (width, height) =
                    limit.map_or((source_width, source_height), |(max_width, max_height)| {
                        let scale = (max_width as f64 / source_width as f64)
                            .min(max_height as f64 / source_height as f64)
                            .min(1.0);
                        (
                            (scale * source_width as f64).round().max(1.0) as usize,
                            (scale * source_height as f64).round().max(1.0) as usize,
                        )
                    });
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
        loop {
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

    pub fn audio_streams(path: &Path) -> Result<Vec<AudioStream>> {
        let _mf = Mf::new()?;
        let reader = source(path, false, false)?;
        let mut streams = Vec::new();
        for stream in 0..64u32 {
            let native = match unsafe { reader.GetNativeMediaType(stream, 0) } {
                Ok(native) => native,
                Err(error) if error.code() == MF_E_INVALIDSTREAMNUMBER => break,
                Err(_) => continue,
            };
            let (major, subtype) = unsafe { (native.GetGUID(&MF_MT_MAJOR_TYPE)?, native.GetGUID(&MF_MT_SUBTYPE).unwrap_or_default()) };
            if major != MFMediaType_Audio {
                continue;
            }
            let codec = [
                (MFAudioFormat_AAC, "aac"),
                (MFAudioFormat_MP3, "mp3"),
                (MFAudioFormat_Dolby_AC3, "ac3"),
                (MFAudioFormat_Dolby_DDPlus, "eac3"),
                (MFAudioFormat_PCM, "pcm"),
                (MFAudioFormat_Float, "pcm"),
                (MFAudioFormat_FLAC, "flac"),
                (MFAudioFormat_Opus, "opus"),
                (MFAudioFormat_WMAudioV8, "wma"),
            ]
            .into_iter()
            .find(|(guid, _)| *guid == subtype)
            .map_or("audio", |(_, name)| name);
            streams.push((identifier(&reader, stream).unwrap_or(stream), AudioStream {
                stream,
                language: presentation_text(&reader, stream, &MF_SD_LANGUAGE),
                label: presentation_text(&reader, stream, &MF_SD_STREAM_NAME),
                codec: codec.into(),
            }));
        }
        streams.sort_by_key(|(id, _)| *id);
        let mut streams: Vec<AudioStream> = streams.into_iter().map(|(_, stream)| stream).collect();
        // Media Foundation may put the system language first; restore the file order.
        if let Some(order) = super::mp4_sound_languages(path) {
            let mut sorted = Vec::new();
            for language in &order {
                if let Some(index) = streams.iter().position(|stream| super::same_language(&stream.language, language)) {
                    sorted.push(streams.remove(index));
                }
            }
            sorted.append(&mut streams);
            streams = sorted;
        }
        Ok(streams)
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

    pub fn decode_audio_stream(path: &Path, stream: Option<u32>, mut consume: impl FnMut(Stereo) -> Result<()>) -> Result<u64> {
        let _mf = Mf::new()?;
        let reader = source(path, false, false)?;
        let audio = stream.unwrap_or(AUDIO);
        let pcm = media_type(MFMediaType_Audio, MFAudioFormat_PCM)?;
        set_pcm(&pcm, 2, RATE)?;
        unsafe {
            reader.SetStreamSelection(MF_SOURCE_READER_ALL_STREAMS.0 as u32, false)?;
            reader.SetStreamSelection(audio, true)?;
            if reader.SetCurrentMediaType(audio, None, &pcm).is_err() {
                let fallback = media_type(MFMediaType_Audio, MFAudioFormat_PCM)?;
                reader.SetCurrentMediaType(audio, None, &fallback)?;
            }
        }
        let actual = unsafe { reader.GetCurrentMediaType(audio)? };
        let (rate, channels, bits) = unsafe {
            (
                actual.GetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND)?,
                actual.GetUINT32(&MF_MT_AUDIO_NUM_CHANNELS)?,
                actual.GetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE)?,
            )
        };
        ensure!(
            rate > 0 && (1..=32).contains(&channels) && bits == 16,
            "Unsupported PCM layout"
        );
        let mut written = 0;
        let mut phase = 0;
        while let Some((sample, _)) = read(&reader, audio)? {
            with_sample(&sample, |bytes| {
                for frame in bytes.chunks_exact(channels as usize * 2) {
                    let a = i16::from_le_bytes([frame[0], frame[1]]) as f32 / 32768.0;
                    let b = if channels == 1 {
                        a
                    } else {
                        i16::from_le_bytes([frame[2], frame[3]]) as f32 / 32768.0
                    };
                    phase += RATE;
                    while phase >= rate {
                        phase -= rate;
                        consume([a, b])?;
                        written += 1;
                    }
                }
                Ok(())
            })?;
        }
        Ok(written)
    }

    pub fn extract_audio_stream(path: &Path, stream: u32, out: &Path) -> Result<()> {
        let _mf = Mf::new()?;
        let url = wide(out);
        let writer = unsafe { MFCreateSinkWriterFromURL(PCWSTR(url.as_ptr()), None, None)? };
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
            Ok(())
        };
        decode_audio_stream(path, Some(stream), |[left, right]| {
            bytes.extend_from_slice(&pcm16(left).to_le_bytes());
            bytes.extend_from_slice(&pcm16(right).to_le_bytes());
            if bytes.len() >= block * 4 {
                flush(&mut bytes, &mut written)?;
            }
            Ok(())
        })?;
        flush(&mut bytes, &mut written)?;
        ensure!(written > 0, "The audio track is empty");
        unsafe { writer.Finalize()? };
        Ok(())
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

    pub fn copy_h264(
        path: &Path,
        input: &Path,
        mixer: &mut Mixer,
        duration: f64,
        progress: impl Fn(f32) -> Result<()>,
    ) -> Result<()> {
        let _mf = Mf::new()?;
        let reader = source(input, false, false)?;
        let info = info(&reader)?;
        ensure!(
            (info.duration - duration).abs() < 0.12,
            "Video-copy export requires the complete source"
        );
        let format = unsafe { reader.GetNativeMediaType(VIDEO, 0)? };
        unsafe {
            ensure!(
                format.GetGUID(&MF_MT_SUBTYPE)? == MFVideoFormat_H264,
                "Video-copy export currently requires H.264"
            );
            reader.SetStreamSelection(MF_SOURCE_READER_ALL_STREAMS.0 as u32, false)?;
            reader.SetStreamSelection(VIDEO, true)?;
            reader.SetCurrentMediaType(VIDEO, None, &format)?;
        }
        let dir = tempfile::tempdir_in(crate::archive::parent(path))?;
        let temp = dir.path().join("copy.mp4");
        let url = wide(&temp);
        let options = attrs()?;
        let (writer, video, audio) = unsafe {
            options.SetUINT32(&MF_SINK_WRITER_DISABLE_THROTTLING, 1)?;
            let writer = MFCreateSinkWriterFromURL(PCWSTR(url.as_ptr()), None, &options)?;
            let video = writer.AddStream(&format)?;
            writer.SetInputMediaType(video, &format, None)?;
            let audio = add_aac(&writer)?;
            writer.BeginWriting()?;
            (writer, video, audio)
        };
        let mut audio = AudioMux::new(mixer, audio, 0);
        let last_audio = (duration * f64::from(RATE)).round() as u64;
        let mut samples = 0;
        while let Some((sample, stamp)) = read(&reader, VIDEO)? {
            unsafe {
                writer.WriteSample(video, &sample)?;
            }
            let seconds = stamp as f64 / TICKS;
            let frames = ((seconds * f64::from(RATE)).round() as u64).min(last_audio);
            audio.advance(&writer, frames)?;
            progress((seconds / duration).clamp(0., 1.) as f32)?;
            samples += 1;
        }
        ensure!(samples > 0, "Source video has no samples");
        audio.advance(&writer, last_audio)?;
        progress(1.0)?;
        finish_mp4(path, &temp, writer)
    }

    pub fn encode(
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
        ensure!(
            (2..=3840).contains(&width)
                && (2..=2160).contains(&height)
                && width % 2 == 0
                && height % 2 == 0
                && (1..=120).contains(&fps)
                && (100_000..=100_000_000).contains(&bitrate)
                && 0.0 <= from
                && from < to,
            "Invalid MP4 settings"
        );
        let hardware = acceleration != Acceleration::Off;
        let mut reader = Reader::open(source, hardware)?;
        ensure!(
            to <= reader.info.duration + 0.05,
            "Export extends past the source"
        );
        let dir = tempfile::tempdir_in(crate::archive::parent(path))?;
        let temp = dir.path().join("export.mp4");
        let url = wide(&temp);
        let options = attrs()?;
        let writer = unsafe {
            options.SetUINT32(
                &MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS,
                u32::from(hardware),
            )?;
            options.SetUINT32(&MF_SINK_WRITER_DISABLE_THROTTLING, 1)?;
            MFCreateSinkWriterFromURL(PCWSTR(url.as_ptr()), None, &options)?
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
        let count = ((to - from) * f64::from(fps)).ceil() as u64;
        let mut pixels = vec![0; (width * height * 3 / 2) as usize];
        let first_audio = (from * f64::from(RATE)).round() as u64;
        let mut audio = AudioMux::new(mixer, audio_stream, first_audio);
        let last_audio = ((to - from) * f64::from(RATE)).round() as u64;
        for i in 0..count {
            let at = i as f64 / f64::from(fps);
            let next = ((i + 1) as f64 / f64::from(fps)).min(to - from);
            let frame = reader.frame(from + at, None)?;
            nv12_pixels(&frame, width as usize, height as usize, &mut pixels);
            let sample = sink_sample(&pixels, ticks(at), ticks(next) - ticks(at))?;
            unsafe {
                writer.WriteSample(video_stream, &sample)?;
            }
            let b = ((i + 1) * u64::from(RATE) / u64::from(fps)).min(last_audio);
            audio.advance(&writer, b)?;
            progress((i + 1) as f32 / count as f32)?;
        }
        audio.advance(&writer, last_audio)?;
        finish_mp4(path, &temp, writer)
    }

    fn finish_mp4(path: &Path, temp: &Path, writer: IMFSinkWriter) -> Result<()> {
        unsafe {
            writer.Finalize()?;
        }
        drop(writer);
        crate::archive::atomic_write(path, |target| {
            std::io::copy(&mut std::fs::File::open(temp)?, target)?;
            Ok(())
        })
    }

    fn nv12_pixels(frame: &Frame, width: usize, height: usize, bytes: &mut [u8]) {
        let pixel = |x: usize, y: usize| {
            let x = x * frame.width / width;
            let y = y * frame.height / height;
            let p = (y * frame.width + x) * 4;
            [
                frame.rgba[p] as f32,
                frame.rgba[p + 1] as f32,
                frame.rgba[p + 2] as f32,
            ]
        };
        let (luma, chroma) = bytes.split_at_mut(width * height);
        for y in 0..height {
            for x in 0..width {
                let [r, g, b] = pixel(x, y);
                luma[y * width + x] = (16.0 + 0.183 * r + 0.614 * g + 0.062 * b).round() as u8;
                if x % 2 == 0 && y % 2 == 0 {
                    let offset = y / 2 * width + x;
                    let mut u = 0.0;
                    let mut v = 0.0;
                    for [r, g, b] in [
                        pixel(x, y),
                        pixel(x + 1, y),
                        pixel(x, y + 1),
                        pixel(x + 1, y + 1),
                    ] {
                        u += -0.101 * r - 0.339 * g + 0.439 * b;
                        v += 0.439 * r - 0.399 * g - 0.040 * b;
                    }
                    chroma[offset] = (128.0 + u * 0.25).round() as u8;
                    chroma[offset + 1] = (128.0 + v * 0.25).round() as u8;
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
        copy_h264(&passthrough, &input, &mut mixer, 1., |_| Ok(()))?;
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
        Ok(())
    }
}
