use crate::{
    archive::Store,
    model::{Clip, FreeTrack, Line, Mix, Quality, Scene, Take, timestamp_ms},
};
use anyhow::{Context, Result, bail, ensure};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use crossbeam_channel::{Receiver, RecvTimeoutError, Sender, TrySendError, bounded};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::Path;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering},
};
use std::time::{Duration, Instant};
use uuid::Uuid;

pub const RATE: u32 = 48_000;
pub const BLOCK: usize = 4096;
pub type Stereo = [f32; 2];

/// The last stream formats opened by the app. Diagnostics never need to open
/// a device, query a driver or retain a device name.
static LAST_FORMAT: [AtomicU64; 2] = [AtomicU64::new(0), AtomicU64::new(0)];

fn remember_format(input: bool, config: &cpal::StreamConfig) {
    let value = u64::from(config.sample_rate.0) << 16 | u64::from(config.channels);
    LAST_FORMAT[usize::from(input)].store(value, Ordering::Relaxed);
}

pub(crate) fn last_format(input: bool) -> Option<(u32, u16)> {
    let value = LAST_FORMAT[usize::from(input)].load(Ordering::Relaxed);
    (value != 0).then_some(((value >> 16) as u32, value as u16))
}

/// Decodes the first audio track of a file (see [`crate::media::decode`]).
pub fn decode(path: &Path, consume: impl FnMut(Stereo) -> Result<()>) -> Result<u64> {
    crate::media::decode::decode(path, crate::media::Pick::First, consume)
}

pub fn audio_devices(input: bool) -> Vec<String> {
    let host = cpal::default_host();
    let devices = if input {
        host.input_devices().map(|d| d.collect::<Vec<_>>())
    } else {
        host.output_devices().map(|d| d.collect::<Vec<_>>())
    };
    devices
        .unwrap_or_default()
        .into_iter()
        .filter_map(|device| device.name().ok())
        .collect()
}

fn device(input: bool, name: &str) -> Result<cpal::Device> {
    let host = cpal::default_host();
    if name.is_empty() {
        return if input {
            host.default_input_device()
        } else {
            host.default_output_device()
        }
        .context("No default audio device");
    }
    let devices = if input {
        host.input_devices()?.collect::<Vec<_>>()
    } else {
        host.output_devices()?.collect::<Vec<_>>()
    };
    devices
        .into_iter()
        .find(|device| device.name().is_ok_and(|device| device == name))
        .context("Audio device is unavailable")
}

/// The name a recording has while it is captured: startup finds these after a crash.
pub const PARTIAL: &str = ".partial.wav";
/// Context the studio keeps next to a partial recording (which line it was for).
pub const PARTIAL_NOTE: &str = ".partial.json";

/// The in-progress file of the recording `key` (`recordings/<id>.wav`).
pub fn partial_path(store: &Store, key: &str) -> Result<std::path::PathBuf> {
    let stem = key.strip_suffix(".wav").context("Recordings are WAV files")?;
    store.path(&format!("{stem}{PARTIAL}"))
}

/// Where the studio notes what a partial recording was for.
pub fn partial_note(store: &Store, key: &str) -> Result<std::path::PathBuf> {
    Ok(partial_path(store, key)?.with_extension("json"))
}

/// Streams a recording to disk so that a crash loses at most the last second or two: the
/// header is brought up to date about every 1.5 s.
pub struct PartialWriter {
    writer: hound::WavWriter<std::io::BufWriter<File>>,
    since_flush: u64,
    flush_every: u64,
    pub frames: u64,
}

impl PartialWriter {
    pub fn create(path: &Path, rate: u32) -> Result<Self> {
        let file = File::options().write(true).create_new(true).open(path)?;
        let writer = hound::WavWriter::new(
            std::io::BufWriter::with_capacity(1 << 20, file),
            hound::WavSpec {
                channels: 1,
                sample_rate: rate,
                bits_per_sample: 16,
                sample_format: hound::SampleFormat::Int,
            },
        )?;
        Ok(Self { writer, since_flush: 0, flush_every: u64::from(rate) * 3 / 2, frames: 0 })
    }

    pub fn write(&mut self, samples: &[f32]) -> Result<()> {
        for &sample in samples {
            self.writer.write_sample(pcm16(sample))?;
            self.frames += 1;
        }
        self.since_flush += samples.len() as u64;
        if self.since_flush >= self.flush_every {
            self.since_flush = 0;
            self.writer.flush()?;
        }
        Ok(())
    }

    pub fn finalize(self) -> Result<()> {
        Ok(self.writer.finalize()?)
    }
}

/// Makes the header of a WAV file that was cut off match the audio it holds; returns the
/// frames it holds (0 when nothing reached the disk).
pub fn repair_wav(path: &Path) -> Result<u64> {
    let mut file = File::options().read(true).write(true).open(path)?;
    let length = file.metadata()?.len();
    if length == 0 {
        return Ok(0);
    }
    let mut head = vec![0u8; length.min(4096) as usize];
    file.read_exact(&mut head)?;
    ensure!(head.len() >= 12 && &head[..4] == b"RIFF" && &head[8..12] == b"WAVE", "Not a WAV file");
    let mut offset = 12usize;
    let mut align = 0u64;
    while offset + 8 <= head.len() {
        let id = &head[offset..offset + 4];
        let size = u32::from_le_bytes(head[offset + 4..offset + 8].try_into()?) as usize;
        if id == b"fmt " && offset + 8 + 14 <= head.len() {
            align = u64::from(u16::from_le_bytes(head[offset + 20..offset + 22].try_into()?));
        }
        if id == b"data" {
            ensure!(align > 0, "The WAV format is missing");
            let start = (offset + 8) as u64;
            let data = (length.saturating_sub(start) / align) * align;
            file.set_len(start + data)?;
            file.seek(SeekFrom::Start(4))?;
            file.write_all(&((start + data - 8) as u32).to_le_bytes())?;
            file.seek(SeekFrom::Start(offset as u64 + 4))?;
            file.write_all(&(data as u32).to_le_bytes())?;
            file.sync_all()?;
            return Ok(data / align);
        }
        offset += 8 + size + size % 2;
    }
    bail!("The WAV audio is missing")
}

/// A recording found half-written at startup, repaired and given its final name.
pub struct Recovered {
    pub key: String,
    pub duration: f64,
    /// What the studio noted about it when recording started.
    pub note: Option<Vec<u8>>,
}

/// Repair partials and rediscover finalized WAVs whose placement hasn't been
/// committed. The studio retires the note after the scene or queue is durable.
pub fn recover_partials(store: &Store) -> Vec<Recovered> {
    let mut found = Vec::new();
    let dir = store.root().join("recordings");
    if !crate::archive::plain_dir(&dir) {
        return found;
    }
    let Ok(files) = std::fs::read_dir(dir) else {
        return found;
    };
    // Take a single inventory: renaming partials during enumeration can yield
    // both the note and the new WAV for the same recording.
    let ids: std::collections::BTreeSet<_> = files.flatten().filter_map(|file| {
        if !file.file_type().ok()?.is_file() { return None; }
        let name = file.file_name().to_string_lossy().into_owned();
        let id = name.strip_suffix(PARTIAL).or_else(|| name.strip_suffix(PARTIAL_NOTE))?;
        // The recorder always uses hyphenated UUIDs. A person's song.partial.wav
        // must never be rewritten, renamed or deleted when the studio starts.
        (id.len() == 36 && Uuid::parse_str(id).is_ok()).then(|| id.to_owned())
    }).collect();
    for id in ids {
        let key = format!("recordings/{id}.wav");
        let (Ok(target), Ok(path), Ok(note_path)) = (store.path(&key), partial_path(store, &key), partial_note(store, &key)) else {
            continue;
        };
        let regular = |file: &Path| match file.symlink_metadata() {
            Ok(meta) if meta.is_file() => Some(true),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Some(false),
            _ => None,
        };
        let (Some(finished), Some(partial), Some(annotated)) = (regular(&target), regular(&path), regular(&note_path)) else {
            continue;
        };
        if finished {
            // A crash can occur after the WAV rename but before the queue write.
            // Never repair or replace an existing finalized file.
            if !partial && let Ok(note) = std::fs::read(&note_path)
                && let Ok(reader) = hound::WavReader::open(&target)
            {
                let duration = f64::from(reader.duration()) / f64::from(reader.spec().sample_rate.max(1));
                found.push(Recovered { key, duration, note: Some(note) });
            }
            continue;
        }
        // Files that cannot be read now are left for a later start.
        if !partial { continue; }
        let note = if annotated {
            let Ok(note) = std::fs::read(&note_path) else { continue };
            Some(note)
        } else { None };
        let Ok(frames) = repair_wav(&path) else { continue };
        let rate = hound::WavReader::open(&path).map(|reader| reader.spec().sample_rate).unwrap_or(RATE).max(1);
        if frames == 0 {
            let _ = std::fs::remove_file(&path);
            if annotated { let _ = std::fs::remove_file(&note_path); }
            continue;
        }
        // A second crash between rename and queue commit must be recoverable
        // even if the original crash preceded the studio's first note.
        if !annotated && File::create_new(&note_path)
            .and_then(|mut file| { file.write_all(b"{}")?; file.sync_all() }).is_err()
        {
            continue;
        }
        if std::fs::rename(&path, &target).is_err() {
            continue;
        }
        store.register(&key);
        found.push(Recovered { key, duration: frames as f64 / f64::from(rate), note });
    }
    found
}

const MAX_TAKE_SECONDS: u64 = 215;

/// The monitor and playhead run up to the safety limit. Only the microphone
/// decides whether the actor has actually finished before that limit.
#[derive(Clone, Copy)]
pub(crate) struct LineTiming {
    pub start: f64,
    pub stop: f64,
    preroll: f64,
    earliest_stop: f64,
}

impl LineTiming {
    pub fn new(line: &Line, preroll: f64, video_end: f64) -> Self {
        let start = (line.start - preroll).max(0.0);
        let overrun = (line.end - line.start).max(4.0);
        Self {
            start,
            stop: (line.end + overrun).min(video_end).min(start + MAX_TAKE_SECONDS as f64),
            preroll: line.start - start,
            earliest_stop: line.end - start + 0.6,
        }
    }
}

/// Measure contiguous 50 ms windows on the capture worker, independent of
/// the device's callback size and the UI's reset-on-read peak meter.
struct LineTail {
    window: u64,
    calibrate_until: u64,
    earliest_stop: u64,
    silence: u64,
    noise: f64,
    noise_windows: u64,
    energy: f64,
    frames: u64,
    last_voice: u64,
}

impl LineTail {
    fn new(timing: LineTiming, rate: u32) -> Self {
        let frames = |seconds: f64| (seconds * f64::from(rate)).round() as u64;
        Self {
            window: frames(0.05).max(1),
            calibrate_until: frames((timing.preroll - 0.6).max(0.0)),
            earliest_stop: frames(timing.earliest_stop),
            silence: frames(0.8),
            noise: 0.0,
            noise_windows: 0,
            energy: 0.0,
            frames: 0,
            last_voice: 0,
        }
    }

    fn observe(&mut self, mut samples: &[f32]) -> bool {
        while !samples.is_empty() {
            let left = (self.window - self.frames % self.window) as usize;
            let (block, rest) = samples.split_at(left.min(samples.len()));
            samples = rest;
            self.energy += block.iter().map(|&s| f64::from(s).powi(2)).sum::<f64>();
            self.frames += block.len() as u64;
            if block.len() < left {
                break;
            }
            let rms = (self.energy / self.window as f64).sqrt();
            self.energy = 0.0;
            if self.frames <= self.calibrate_until {
                self.noise += rms;
                self.noise_windows += 1;
            }
            let floor = if self.noise_windows == 0 { 0.003 } else { self.noise / self.noise_windows as f64 };
            if rms > (floor * 2.5).max(0.004) {
                self.last_voice = self.frames;
            }
        }
        let complete = self.frames - self.frames % self.window;
        complete >= self.earliest_stop && complete - self.last_voice >= self.silence
    }
}

/// What the device callback and the writer of a recording tell the studio.
#[derive(Default)]
struct Signals {
    first: std::sync::OnceLock<Instant>,
    level: AtomicU32,
    line_finished: AtomicBool,
    /// Some of the sound is missing.
    interrupted: AtomicBool,
    /// Nothing more will be recorded: the microphone is gone, or the disk refuses the sound.
    lost: AtomicBool,
}

impl Signals {
    /// Hands a block to the writer, without waiting for it.
    fn deliver(&self, tx: &Sender<Vec<f32>>, block: Vec<f32>) {
        // A callback without frames is not evidence that the stream has started.
        if block.is_empty() {
            return;
        }
        // The writer goes away only once it has all it may record, or has said why it stopped.
        if let Err(TrySendError::Full(_)) = tx.try_send(block) {
            self.interrupted.store(true, Ordering::Relaxed);
        }
    }

    fn lose(&self) {
        self.interrupted.store(true, Ordering::Relaxed);
        self.lost.store(true, Ordering::Relaxed);
    }
}

/// A working microphone delivers blocks even in a quiet room. Bound the wait for the first
/// block too: an open driver may never call either the data or the error callback.
const MICROPHONE_SILENT: Duration = Duration::from_secs(3);

#[derive(Debug)]
pub(crate) struct NoMicrophoneInput;

impl std::fmt::Display for NoMicrophoneInput {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Microphone returned no samples")
    }
}

impl std::error::Error for NoMicrophoneInput {}

/// Writes the blocks of a recording to its file until the microphone closes or `most` frames
/// are in it, and measures them.
fn write_recording(
    rx: &Receiver<Vec<f32>>,
    mut output: PartialWriter,
    path: &Path,
    most: u64,
    mut tail: Option<LineTail>,
    signals: &Signals,
    silent: Duration,
) -> Result<Stats> {
    let mut stats = Stats::default();
    let mut failed = false;
    loop {
        let data = match rx.recv_timeout(silent) {
            Ok(data) => data,
            Err(RecvTimeoutError::Timeout) => {
                signals.lose();
                break;
            }
            Err(RecvTimeoutError::Disconnected) => break,
        };
        // A full disk keeps what was captured so far.
        if output.write(&data).is_err() {
            failed = true;
            signals.lose();
            break;
        }
        signals.line_finished.store(stats.add_block(&data, tail.as_mut()), Ordering::Relaxed);
        if stats.count >= most {
            break;
        }
    }
    if output.finalize().is_err() || failed {
        signals.interrupted.store(true, Ordering::Relaxed);
        let frames = repair_wav(path).unwrap_or(0);
        stats.count = stats.count.min(frames);
    }
    ensure!(stats.count > 0 || !failed, "Failed to write the recording");
    ensure!(stats.count > 0, NoMicrophoneInput);
    File::options().write(true).open(path)?.sync_all()?;
    Ok(stats)
}

pub struct Capture {
    /// The open microphone; tests record without one.
    stream: Option<cpal::Stream>,
    path: std::path::PathBuf,
    worker: std::thread::JoinHandle<Result<(Quality, Option<(f64, f64)>)>>,
    pub started: Instant,
    signals: Arc<Signals>,
}

impl Capture {
    /// Peak input level since the previous call, for the live meter.
    pub fn level(&self) -> f32 {
        f32::from_bits(self.signals.level.swap(0, Ordering::Relaxed))
    }

    /// The recording cannot go on: the microphone was unplugged or taken away, or the disk
    /// is full. [`Self::finish`] keeps what was recorded until then.
    pub(crate) fn failed(&self) -> bool {
        self.signals.lost.load(Ordering::Relaxed)
    }

    /// Records a take: at most 215 seconds, what a take upload carries.
    pub fn start(store: &Store, microphone: &str, gain: f32) -> Result<(String, Self)> {
        Self::start_limited(store, microphone, gain, MAX_TAKE_SECONDS)
    }

    pub(crate) fn start_line(store: &Store, microphone: &str, gain: f32, timing: LineTiming) -> Result<(String, Self)> {
        Self::start_inner(store, microphone, gain, MAX_TAKE_SECONDS, Some(timing))
    }

    pub(crate) fn line_finished(&self) -> bool {
        self.signals.line_finished.load(Ordering::Relaxed)
    }

    /// Records at most `seconds` (Free recordings run up to [`crate::free::MAX_RECORDING`]).
    pub fn start_limited(store: &Store, microphone: &str, gain: f32, seconds: u64) -> Result<(String, Self)> {
        Self::start_inner(store, microphone, gain, seconds, None)
    }

    fn start_inner(store: &Store, microphone: &str, gain: f32, seconds: u64, timing: Option<LineTiming>) -> Result<(String, Self)> {
        let device = device(true, microphone)?;
        let supported = device.default_input_config()?;
        let config = supported.config();
        let channels = usize::from(config.channels);
        let rate = config.sample_rate.0;
        let (name, file) = Self::create(store, rate)?;
        let (tx, rx) = bounded::<Vec<f32>>(64);
        let signals = Arc::new(Signals::default());
        macro_rules! input {
            ($ty:ty, $convert:expr) => {{
                let stream_signals = signals.clone();
                let signals = signals.clone();
                device.build_input_stream(
                    &config,
                    move |data: &[$ty], info| {
                        let stamp = info.timestamp();
                        let timestamp = Instant::now();
                        let _ = signals.first.set(
                            timestamp
                                .checked_sub(
                                    stamp
                                        .callback
                                        .duration_since(&stamp.capture)
                                        .unwrap_or_default(),
                                )
                                .unwrap_or(timestamp),
                        );
                        let mono = data
                            .chunks_exact(channels)
                            .map(|frame| {
                                frame.iter().map(|&sample| ($convert)(sample)).sum::<f32>()
                                    / channels as f32
                                    * gain
                            })
                            .collect::<Vec<f32>>();
                        let peak = mono.iter().fold(0.0_f32, |peak, sample| peak.max(sample.abs()));
                        if peak > f32::from_bits(signals.level.load(Ordering::Relaxed)) {
                            signals.level.store(peak.to_bits(), Ordering::Relaxed);
                        }
                        signals.deliver(&tx, mono);
                    },
                    // The stream ends with its first error.
                    move |_| stream_signals.lose(),
                    None,
                )?
            }};
        }
        let stream = match supported.sample_format() {
            cpal::SampleFormat::F32 => input!(f32, |s: f32| s),
            cpal::SampleFormat::I16 => input!(i16, |s: i16| s as f32 / 32768.0),
            cpal::SampleFormat::U16 => input!(u16, |s: u16| (s as f32 - 32768.0) / 32768.0),
            cpal::SampleFormat::I32 => input!(i32, |s: i32| s as f32 / 2147483648.0),
            format => bail!("Unsupported microphone format {format:?}"),
        };
        let started = Instant::now();
        stream.play()?;
        remember_format(true, &config);
        Ok((name, Self { started, ..Self::write(Some(stream), rx, file, rate, seconds, timing, signals) }))
    }

    /// Records the blocks of `rx` into `file` on a thread of its own.
    fn write(
        stream: Option<cpal::Stream>,
        rx: Receiver<Vec<f32>>,
        (path, output): (std::path::PathBuf, PartialWriter),
        rate: u32,
        seconds: u64,
        timing: Option<LineTiming>,
        signals: Arc<Signals>,
    ) -> Self {
        let (worker_path, worker_signals) = (path.clone(), signals.clone());
        let worker = std::thread::spawn(move || {
            let tail = timing.map(|timing| LineTail::new(timing, rate));
            let stats = write_recording(&rx, output, &worker_path, u64::from(rate) * seconds, tail, &worker_signals, MICROPHONE_SILENT)?;
            Ok((stats.quality(rate), stats.trim(rate)))
        });
        Self { stream, path, worker, started: Instant::now(), signals }
    }

    /// A Free recording at [`RATE`] of these blocks, without a microphone, which is then
    /// closed or lost.
    #[cfg(test)]
    pub(crate) fn without_microphone(store: &Store, blocks: Vec<Vec<f32>>, unplugged: bool) -> Result<(String, Self)> {
        let (name, file) = Self::create(store, RATE)?;
        let (tx, rx) = bounded(blocks.len().max(1));
        let signals = Arc::new(Signals::default());
        let _ = signals.first.set(Instant::now());
        blocks.into_iter().for_each(|block| signals.deliver(&tx, block));
        if unplugged {
            signals.lose();
        }
        Ok((name, Self::write(None, rx, file, RATE, crate::free::MAX_RECORDING as u64, None, signals)))
    }

    /// The name and the file of a new recording.
    fn create(store: &Store, rate: u32) -> Result<(String, (std::path::PathBuf, PartialWriter))> {
        let name = format!("recordings/{}.wav", Uuid::new_v4());
        let path = partial_path(store, &name)?;
        std::fs::create_dir_all(crate::archive::parent(&path))?;
        let output = PartialWriter::create(&path, rate)?;
        Ok((name, (path, output)))
    }

    pub fn first_frame(&self) -> Option<Instant> {
        self.signals.first.get().copied()
    }

    pub fn finish(
        self,
        key: String,
        store: &Store,
        author: &str,
        position: f64,
        playback_started: Instant,
    ) -> Result<(Take, bool)> {
        drop(self.stream);
        // A failed capture keeps its partial file: the next start offers what it holds.
        let (quality, trim) = self
            .worker
            .join()
            .map_err(|_| anyhow::anyhow!("Capture worker failed"))??;
        let first = *self.signals.first.get().unwrap_or(&self.started);
        let target = store.path(&key)?;
        ensure!(!target.exists(), "Recording already exists");
        std::fs::rename(&self.path, &target)?;
        store.register(&key);
        let shift = if first >= playback_started {
            first.duration_since(playback_started).as_secs_f64()
        } else {
            -playback_started.duration_since(first).as_secs_f64()
        };
        let start = position + shift;
        Ok((
            Take {
                asset: Some(key),
                id: Some(Uuid::new_v4().to_string()),
                created_at: Some(timestamp_ms()),
                duration: Some(quality.duration),
                recorded_by: Some(author.into()),
                audio_start: Some(start),
                recorded_start: Some(start),
                trim_start: trim.map(|x| x.0),
                trim_end: trim.map(|x| x.1),
                quality: Some(quality),
                ..Take::default()
            },
            self.signals.interrupted.load(Ordering::Relaxed),
        ))
    }
}

/// The microphone heard without recording a take: mono blocks at the device rate, kept in
/// memory for meters and measurements (the audio setup). Nothing is written anywhere.
pub struct Listen {
    _stream: cpal::Stream,
    rx: Receiver<Vec<f32>>,
    rate: u32,
    first: Arc<std::sync::OnceLock<Instant>>,
    error: Arc<AtomicBool>,
}

impl Listen {
    pub fn start(microphone: &str) -> Result<Self> {
        let device = device(true, microphone)?;
        let supported = device.default_input_config()?;
        let config = supported.config();
        let channels = usize::from(config.channels);
        // About a minute of blocks; a reader that falls behind loses the newest ones.
        let (tx, rx) = bounded::<Vec<f32>>(1024);
        let error = Arc::new(AtomicBool::new(false));
        let first = Arc::new(std::sync::OnceLock::new());
        macro_rules! input {
            ($ty:ty, $convert:expr) => {{
                let stream_error = error.clone();
                let first = first.clone();
                device.build_input_stream(
                    &config,
                    move |data: &[$ty], info| {
                        // The same clock as a take's first frame ([`Capture::first_frame`]).
                        let stamp = info.timestamp();
                        let now = Instant::now();
                        let _ = first.set(now.checked_sub(stamp.callback.duration_since(&stamp.capture).unwrap_or_default()).unwrap_or(now));
                        let mono = data
                            .chunks_exact(channels)
                            .map(|frame| frame.iter().map(|&sample| ($convert)(sample)).sum::<f32>() / channels as f32)
                            .collect::<Vec<f32>>();
                        let _ = tx.try_send(mono);
                    },
                    move |_| stream_error.store(true, Ordering::Relaxed),
                    None,
                )?
            }};
        }
        let stream = match supported.sample_format() {
            cpal::SampleFormat::F32 => input!(f32, |s: f32| s),
            cpal::SampleFormat::I16 => input!(i16, |s: i16| s as f32 / 32768.0),
            cpal::SampleFormat::U16 => input!(u16, |s: u16| (s as f32 - 32768.0) / 32768.0),
            cpal::SampleFormat::I32 => input!(i32, |s: i32| s as f32 / 2147483648.0),
            format => bail!("Unsupported microphone format {format:?}"),
        };
        stream.play()?;
        remember_format(true, &config);
        Ok(Self { _stream: stream, rx, rate: config.sample_rate.0, first, error })
    }

    pub fn rate(&self) -> u32 {
        self.rate
    }

    /// The samples heard since the previous call.
    pub fn drain(&self) -> Vec<f32> {
        self.rx.try_iter().flatten().collect()
    }

    /// When the first sample was captured, on the clock takes use.
    pub fn first_frame(&self) -> Option<Instant> {
        self.first.get().copied()
    }

    /// The device stopped (unplugged, taken by another application).
    pub fn failed(&self) -> bool {
        self.error.load(Ordering::Relaxed)
    }
}

#[derive(Default)]
struct Stats {
    count: u64,
    sum: f64,
    peak: f32,
    clipped: u64,
    quiet: u64,
    first: Option<u64>,
    last: u64,
}

impl Stats {
    fn add_block(&mut self, samples: &[f32], tail: Option<&mut LineTail>) -> bool {
        for &sample in samples {
            self.add(sample);
        }
        let Some(tail) = tail else { return false };
        let finished = tail.observe(samples);
        // The peak-based trim alone can miss a quiet final syllable.
        self.last = self.last.max(tail.last_voice.saturating_sub(1));
        finished
    }

    fn add(&mut self, sample: f32) {
        let sample = sample.abs();
        self.sum += f64::from(sample) * f64::from(sample);
        self.peak = self.peak.max(sample.min(1.0));
        self.clipped += u64::from(sample >= 0.999);
        self.quiet += u64::from(sample < 0.015);
        if sample >= 0.025 {
            self.first.get_or_insert(self.count);
            self.last = self.count;
        }
        self.count += 1;
    }
    fn trim(&self, rate: u32) -> Option<(f64, f64)> {
        let start = (self.first? as f64 / f64::from(rate) - 0.035).max(0.0);
        let end = ((self.last + 1) as f64 / f64::from(rate) + 0.08)
            .min(self.count as f64 / f64::from(rate));
        (end - start >= 0.05).then_some((start, end))
    }
    fn quality(&self, rate: u32) -> Quality {
        let rms = (self.sum / self.count as f64).sqrt().min(1.0) as f32;
        let silence = self.quiet as f32 / self.count as f32;
        let mut warnings = Vec::new();
        if self.clipped > 0 {
            warnings.push("clipped".into());
        }
        if rms < 0.01 {
            warnings.push("empty".into());
        } else if rms < 0.03 {
            warnings.push("quiet".into());
        }
        if silence > 0.9 {
            warnings.push("longPause".into());
        }
        Quality {
            version: 1,
            duration: self.count as f64 / f64::from(rate),
            peak: self.peak,
            rms,
            silence_ratio: silence,
            clipped_samples: self.clipped,
            warnings,
        }
    }
}

#[derive(Clone, Debug)]
struct Source {
    file: Arc<Mutex<File>>,
    frames: u64,
    offset: i64,
    gain: Stereo,
    role: Option<String>,
}

#[derive(Clone)]
pub struct Mixer {
    sources: Vec<Source>,
    intervals: Vec<(f64, f64)>,
    duck_amount: f32,
    scratch: Vec<u8>,
    duck: Vec<f32>,
}

/// Decoded sources and processed takes kept between mixes, so that preparing playback
/// after an edit only decodes and processes what changed. Entries live in temporary files;
/// the least recently used ones go once they hold more than [`CACHE_BYTES`].
#[derive(Clone, Default)]
pub struct MixCache(Arc<Mutex<CacheState>>);

#[derive(Default)]
struct CacheState {
    entries: std::collections::HashMap<String, Cached>,
    clock: u64,
}

#[derive(Clone)]
struct Cached {
    file: Arc<Mutex<File>>,
    frames: u64,
    /// Voice leveling gain of a processed take (1 for plain sources).
    level: f32,
    used: u64,
}

const CACHE_BYTES: u64 = 3 << 30;

/// Every batch can leave completed files behind, including auditions and
/// preparations that were cancelled or failed partway through.
struct CacheBatch<'a> {
    cache: &'a MixCache,
    keep: std::collections::HashSet<String>,
}

impl Drop for CacheBatch<'_> {
    fn drop(&mut self) {
        self.cache.trim(&self.keep);
    }
}

impl MixCache {
    fn batch(&self) -> CacheBatch<'_> {
        CacheBatch { cache: self, keep: Default::default() }
    }

    fn state(&self) -> std::sync::MutexGuard<'_, CacheState> {
        self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn get(&self, key: &str) -> Option<Cached> {
        let mut state = self.state();
        state.clock += 1;
        let clock = state.clock;
        state.entries.get_mut(key).map(|entry| {
            entry.used = clock;
            entry.clone()
        })
    }

    fn insert(&self, key: String, file: Arc<Mutex<File>>, frames: u64, level: f32) -> Cached {
        let mut state = self.state();
        state.clock += 1;
        let entry = Cached { file, frames, level, used: state.clock };
        state.entries.insert(key, entry.clone());
        entry
    }

    /// Drops the least recently used entries over the size limit, except those in `keep`.
    fn trim(&self, keep: &std::collections::HashSet<String>) {
        self.trim_to(keep, CACHE_BYTES);
    }

    fn trim_to(&self, keep: &std::collections::HashSet<String>, limit: u64) {
        let mut state = self.state();
        let mut total: u64 = state.entries.values().map(|entry| entry.frames * 8).sum();
        if total <= limit {
            return;
        }
        let mut old: Vec<(u64, String, u64)> = state
            .entries
            .iter()
            .filter(|(key, _)| !keep.contains(*key))
            .map(|(key, entry)| (entry.used, key.clone(), entry.frames * 8))
            .collect();
        old.sort();
        for (_, key, bytes) in old {
            if total <= limit {
                break;
            }
            state.entries.remove(&key);
            total -= bytes;
        }
    }

    /// Bytes of audio the cache holds.
    pub fn bytes(&self) -> u64 {
        self.state().entries.values().map(|entry| entry.frames * 8).sum()
    }

    /// A decoded file, from the cache when it was decoded before. A canceled decode
    /// leaves no entry.
    fn source(&self, path: &Path, cancel: &AtomicBool) -> Result<(String, Cached)> {
        let key = format!("source|{}", recording_source(path));
        if let Some(entry) = self.get(&key) {
            return Ok((key, entry));
        }
        let source = source_from_file(path, crate::media::Pick::First, 0.0, [1.0; 2], cancel)?;
        Ok((key.clone(), self.insert(key, source.file, source.frames, 1.0)))
    }
}

/// How many takes to process at the same time.
fn workers(count: usize) -> usize {
    std::thread::available_parallelism()
        .map_or(2, |threads| threads.get())
        .clamp(1, 8)
        .min(count.max(1))
}

impl Mixer {
    pub fn prepare(
        scene: &Scene,
        store: &Store,
        monitor: Option<&Mix>,
        role: Option<&str>,
    ) -> Result<Self> {
        Self::prepare_cached(scene, store, monitor, role, &MixCache::default())
    }

    /// Prepares the mix, reusing and filling `cache`. Takes are processed in parallel.
    pub fn prepare_cached(
        scene: &Scene,
        store: &Store,
        monitor: Option<&Mix>,
        role: Option<&str>,
        cache: &MixCache,
    ) -> Result<Self> {
        Self::prepare_cancellable(scene, store, monitor, role, cache, &AtomicBool::new(false))
    }

    /// [`Self::prepare_cached`] that stops between takes, and while decoding, once `cancel`
    /// is set, failing with [`PREPARATION_CANCELED`]. Takes finished by then stay cached;
    /// nothing half-done does.
    ///
    /// `role` makes a stem: the takes of that role, or in a Free scene the clips of the
    /// track with that id, without the scene audio and whatever is muted or soloed.
    pub fn prepare_cancellable(
        scene: &Scene,
        store: &Store,
        monitor: Option<&Mix>,
        role: Option<&str>,
        cache: &MixCache,
        cancel: &AtomicBool,
    ) -> Result<Self> {
        ensure!(!cancel.load(Ordering::Relaxed), PREPARATION_CANCELED);
        let mix = monitor.unwrap_or(&scene.mix);
        let original = scene.original_audio();
        let backing = scene.backing_audio();
        let tracks: std::collections::BTreeMap<&str, &FreeTrack> =
            crate::free::live_tracks(scene).map(|track| (track.id.as_str(), track)).collect();
        let track_solo = tracks.values().any(|track| track.solo);
        let solo = (original.is_some() && mix.original.solo)
            || (backing.is_some() && mix.backing.solo)
            || mix.dub.solo
            || track_solo;
        let gain = |channel: &crate::model::Channel| {
            if channel.muted || (solo && !channel.solo) {
                0.0
            } else {
                channel.volume
            }
        };
        let mut batch = cache.batch();
        let mut plain = Vec::new();
        if role.is_none() {
            for (asset, channel) in [(original, &mix.original), (backing, &mix.backing)] {
                if let Some(asset) = asset.filter(|_| gain(channel) > 0.0) {
                    let tolerated = scene.media.video.as_deref() == Some(asset)
                        && scene.media.video_has_audio.is_none();
                    plain.push((asset, store.path(asset)?, channel, tolerated));
                }
            }
        }
        let dub_gain = if role.is_some() {
            mix.dub.volume
        } else {
            gain(&mix.dub)
        };
        // Zero-gain voices need neither decoding nor a ducking interval, even in stems.
        let lines: Vec<&Line> = if dub_gain > 0.0 {
            scene
                .lines
                .iter()
                .filter(|line| line.take.volume > 0.0 && role.is_none_or(|role| line.character == role))
                .collect()
        } else {
            Vec::new()
        };
        // Free clips play through their track: its voice, volume, pan, mute and solo.
        let track_gain = |track: &FreeTrack| -> f32 {
            if role.is_some() {
                mix.dub.volume * track.volume
            } else if mix.dub.muted || track.muted || solo && !track.solo && !(mix.dub.solo && !track_solo) {
                0.0
            } else {
                mix.dub.volume * track.volume
            }
        };
        let clips = scene.clips.iter().zip(crate::free::mix_fades(scene)).filter_map(|(clip, fades)| {
            let track = *tracks.get(clip.track.as_str())?;
            (clip.gain > 0.0 && role.is_none_or(|role| clip.track == role) && track_gain(track) > 0.0)
                .then_some(Voice::Clip(clip, track, fades))
        });
        let voices: Vec<Voice> = lines.into_iter().map(Voice::Take).chain(clips).collect();
        let keys = voices
            .iter()
            .map(|voice| voice.key(scene, store, mix.normalize_voices))
            .collect::<Result<Vec<_>>>()?;
        // Everything missing from the cache is decoded and processed at the same time:
        // the original and backing tracks on their own threads, takes and clips on a small
        // pool. The recordings of Free clips are prepared first, each once, however many
        // clips share them.
        // Schedule one job per sound. On a cold cache the workers would
        // otherwise all miss and keep a separate temporary file per copy.
        // Later placements use the same cached file with their own gains.
        let missing: Vec<usize> = {
            let mut scheduled = std::collections::HashSet::new();
            keys.iter().enumerate().filter_map(|(index, key)| {
                let key = key.as_deref()?;
                (scheduled.insert(key) && cache.get(key).is_none()).then_some(index)
            }).collect()
        };
        let recordings: Vec<(String, std::path::PathBuf, Option<f32>)> = {
            let mut seen = std::collections::BTreeSet::new();
            missing
                .iter()
                .filter_map(|&index| match voices[index] {
                    Voice::Clip(clip, ..) => {
                        let path = store.path(&clip.asset).ok()?;
                        let noise = clip_noise(scene, clip);
                        let key = recording_key(&path, noise, mix.normalize_voices);
                        (cache.get(&key).is_none() && seen.insert(key.clone())).then_some((key, path, noise))
                    }
                    Voice::Take(_) => None,
                })
                .collect()
        };
        let (decoded, processed) = std::thread::scope(|scope| {
            let decoding: Vec<_> = plain
                .iter()
                .map(|(_, path, _, _)| scope.spawn(move || cache.source(path, cancel)))
                .collect();
            let prepared = parallel(recordings.len(), cancel, |index| {
                let (key, path, noise) = &recordings[index];
                let (file, frames, level) = prepare_recording(path, *noise, mix.normalize_voices, cancel)?;
                Ok(cache.insert(key.clone(), file, frames, level))
            });
            let failed = (0..recordings.len()).find_map(|index| match prepared.get(&index) {
                Some(Err(error)) => Some(anyhow::anyhow!("{error:#}")),
                _ => None,
            });
            let processed = match failed {
                Some(error) => {
                    // A recording that cannot be read fails the first clip that needs it.
                    let first = missing.iter().copied().find(|&index| matches!(voices[index], Voice::Clip(..)));
                    first.map(|index| (index, Err(error))).into_iter().collect()
                }
                None => parallel(missing.len(), cancel, |slot| {
                    let index = missing[slot];
                    // A finished take is cached at once, so that it survives a cancel.
                    let (file, frames, level) = voices[index].process(scene, store, mix.normalize_voices, cache, cancel)?;
                    Ok(cache.insert(keys[index].clone().unwrap_or_default(), file, frames, level))
                })
                .into_iter()
                .map(|(slot, result)| (missing[slot], result))
                .collect(),
            };
            let decoded: Vec<Result<(String, Cached)>> = decoding
                .into_iter()
                .map(|handle| handle.join().unwrap_or_else(|_| Err(anyhow::anyhow!("Audio decoder failed"))))
                .collect();
            (decoded, processed)
        });
        ensure!(!cancel.load(Ordering::Relaxed), PREPARATION_CANCELED);
        let mut sources = Vec::new();
        for ((asset, _, channel, tolerated), result) in plain.into_iter().zip(decoded) {
            match result {
                Ok((key, entry)) => {
                    batch.keep.insert(key);
                    sources.push(Source {
                        file: entry.file,
                        frames: entry.frames,
                        offset: (channel.offset * f64::from(RATE)).round() as i64,
                        gain: [gain(channel); 2],
                        role: None,
                    });
                }
                Err(_) if tolerated => {}
                Err(error) => return Err(error).with_context(|| format!("Decoding {asset}")),
            }
        }
        let mut processed: std::collections::HashMap<usize, Result<Cached>> = processed;
        let mut intervals = Vec::new();
        for (index, (voice, key)) in voices.iter().zip(keys).enumerate() {
            let Some(key) = key else { continue };
            let entry = match processed.remove(&index) {
                Some(result) => result?,
                None => match cache.get(&key) {
                    Some(entry) => entry,
                    // Evicted meanwhile by another mix: process it here.
                    None => {
                        let (file, frames, level) = voice.process(scene, store, mix.normalize_voices, cache, cancel)?;
                        cache.insert(key.clone(), file, frames, level)
                    }
                },
            };
            batch.keep.insert(key);
            if let Voice::Clip(clip, ..) = voice
                && let Ok(path) = store.path(&clip.asset)
            {
                batch.keep.insert(recording_key(&path, clip_noise(scene, clip), mix.normalize_voices));
            }
            let source = match voice {
                Voice::Take(line) => place_take(scene, line, &line.take, &entry, dub_gain),
                Voice::Clip(clip, track, _) => place_clip(clip, track, &entry, track_gain(track)),
            };
            // Latency correction can place the entire take before the first audible frame.
            let end = source.offset + source.frames as i64;
            if end > 0 {
                intervals.push((source.offset.max(0) as f64 / f64::from(RATE), end as f64 / f64::from(RATE)));
            }
            sources.push(source);
        }
        intervals.sort_by(|a, b| a.0.total_cmp(&b.0));
        let mut merged: Vec<(f64, f64)> = Vec::new();
        for (start, end) in intervals {
            if let Some(last) = merged.last_mut().filter(|last| start <= last.1 + 0.35) {
                last.1 = last.1.max(end);
            } else {
                merged.push((start, end));
            }
        }
        Ok(Self {
            sources,
            intervals: merged,
            scratch: Vec::new(),
            duck: Vec::new(),
            duck_amount: if mix.auto_duck_enabled {
                mix.auto_duck_amount
            } else {
                0.0
            },
        })
    }

    /// Plays samples generated in memory.
    pub fn samples(samples: Vec<Stereo>) -> Result<Self> {
        let mut file = tempfile::tempfile()?;
        {
            let mut stream = std::io::BufWriter::with_capacity(256 * 1024, &mut file);
            for &frame in &samples {
                write_frame(&mut stream, frame)?;
            }
            stream.flush()?;
        }
        Ok(Self {
            sources: vec![Source {
                file: Arc::new(Mutex::new(file)),
                frames: samples.len() as u64,
                offset: 0,
                gain: [1.0; 2],
                role: None,
            }],
            intervals: Vec::new(),
            duck_amount: 0.0,
            scratch: Vec::new(),
            duck: Vec::new(),
        })
    }

    /// [`Self::reference`] that decodes the file once per cache.
    pub fn reference_cached(path: &Path, offset: f64, cache: &MixCache) -> Result<Self> {
        let mut batch = cache.batch();
        let (key, entry) = cache.source(path, &AtomicBool::new(false))?;
        batch.keep.insert(key);
        Ok(Self {
            sources: vec![Source {
                file: entry.file,
                frames: entry.frames,
                offset: (offset * f64::from(RATE)).round() as i64,
                gain: [1.0; 2],
                role: None,
            }],
            intervals: Vec::new(),
            duck_amount: 0.0,
            scratch: Vec::new(),
            duck: Vec::new(),
        })
    }

    pub fn reference(path: &Path, offset: f64) -> Result<Self> {
        Self::reference_track(path, crate::media::Pick::First, offset)
    }

    /// Plays one audio track of a file, such as a video's second language.
    pub fn reference_track(path: &Path, track: crate::media::Pick, offset: f64) -> Result<Self> {
        Ok(Self {
            sources: vec![source_from_file(path, track, offset, [1.0; 2], &AtomicBool::new(false))?],
            intervals: Vec::new(),
            duck_amount: 0.0,
            scratch: Vec::new(),
            duck: Vec::new(),
        })
    }

    /// Seconds until the last source ends.
    pub fn length(&self) -> f64 {
        self.sources
            .iter()
            .map(|source| (source.offset + source.frames as i64).max(0) as f64 / f64::from(RATE))
            .fold(0.0, f64::max)
    }

    pub fn take(scene: &Scene, store: &Store, line: &Line, take: &Take) -> Result<Self> {
        Self::take_cached(scene, store, line, take, &MixCache::default())
    }

    /// [`Self::take`] that reuses and fills `cache`.
    pub fn take_cached(scene: &Scene, store: &Store, line: &Line, take: &Take, cache: &MixCache) -> Result<Self> {
        let mut batch = cache.batch();
        let normalize = scene.mix.normalize_voices;
        let key = take_key(scene, store, line, take, normalize)?.context("No take")?;
        let entry = match cache.get(&key) {
            Some(entry) => entry,
            None => {
                let (file, frames, level) = process_take(scene, store, line, take, normalize, &AtomicBool::new(false))?;
                cache.insert(key.clone(), file, frames, level)
            }
        };
        batch.keep.insert(key);
        let mut source = place_take(scene, line, take, &entry, 1.0);
        source.offset = 0;
        Ok(Self {
            sources: vec![source],
            intervals: Vec::new(),
            duck_amount: 0.0,
            scratch: Vec::new(),
            duck: Vec::new(),
        })
    }

    /// One Free clip as its track plays it, from the clip's start (auditioning a clip).
    pub fn clip_cached(scene: &Scene, store: &Store, clip: &Clip, cache: &MixCache) -> Result<Self> {
        Self::clip_cached_cancellable(scene, store, clip, cache, &AtomicBool::new(false))
    }

    pub(crate) fn clip_cached_cancellable(scene: &Scene, store: &Store, clip: &Clip, cache: &MixCache, cancel: &AtomicBool) -> Result<Self> {
        let mut batch = cache.batch();
        let track = crate::free::track(scene, &clip.track).context("Track is unavailable")?;
        let normalize = scene.mix.normalize_voices;
        let voice = Voice::Clip(clip, track, crate::free::edge_fades(scene, clip));
        let key = voice.key(scene, store, normalize)?.context("No clip")?;
        let entry = match cache.get(&key) {
            Some(entry) => entry,
            None => {
                let (file, frames, level) = voice.process(scene, store, normalize, cache, cancel)?;
                cache.insert(key.clone(), file, frames, level)
            }
        };
        batch.keep.insert(key);
        let mut source = place_clip(clip, track, &entry, track.volume);
        source.offset = 0;
        Ok(Self { sources: vec![source], intervals: Vec::new(), duck_amount: 0.0, scratch: Vec::new(), duck: Vec::new() })
    }

    pub fn render(&mut self, first: u64, out: &mut [Stereo]) -> Result<()> {
        out.fill([0.0; 2]);
        let end = first as i64 + out.len() as i64;
        self.duck.resize(out.len(), 1.0);
        self.duck.fill(1.0);
        if self.duck_amount > 0.0 {
            let from = first as f64 / f64::from(RATE);
            let to = end as f64 / f64::from(RATE);
            let candidate = self.intervals.partition_point(|(_, end)| *end + 1.0 < from);
            for &(start, end) in self.intervals[candidate..]
                .iter()
                .take_while(|(start, _)| *start - 0.3 <= to)
            {
                for (index, gain) in self.duck.iter_mut().enumerate() {
                    let t = from + index as f64 / f64::from(RATE);
                    let q = ((t - start + 0.3) / 0.3)
                        .min((end + 1.0 - t) / 0.85)
                        .clamp(0.0, 1.0) as f32;
                    *gain = f32::min(*gain, 1.0 - self.duck_amount * q * q * (3.0 - 2.0 * q));
                }
            }
        }
        for source in &mut self.sources {
            let a = (first as i64).max(source.offset);
            let b = end.min(source.offset + source.frames as i64);
            if a >= b {
                continue;
            }
            let start = (a - first as i64) as usize;
            let count = (b - a) as usize;
            self.scratch.resize(count * 8, 0);
            {
                let mut file = source
                    .file
                    .lock()
                    .map_err(|_| anyhow::anyhow!("Audio source lock failed"))?;
                file.seek(SeekFrom::Start((a - source.offset) as u64 * 8))?;
                file.read_exact(&mut self.scratch)?;
            }
            for (index, (frame, bytes)) in out[start..start + count]
                .iter_mut()
                .zip(self.scratch.chunks_exact(8))
                .enumerate()
            {
                let envelope = if source.role.is_none() {
                    self.duck[start + index]
                } else {
                    1.0
                };
                frame[0] += f32::from_le_bytes(bytes[..4].try_into()?) * source.gain[0] * envelope;
                frame[1] += f32::from_le_bytes(bytes[4..].try_into()?) * source.gain[1] * envelope;
            }
        }
        Ok(())
    }

    pub fn output_wav(
        &mut self,
        file: &mut File,
        from: f64,
        to: f64,
        mut progress: impl FnMut(f32) -> Result<()>,
    ) -> Result<()> {
        check_range(from, to)?;
        let first = (from * f64::from(RATE)).round() as u64;
        let end = (to * f64::from(RATE)).round() as u64;
        ensure!(
            end > first && (end - first) * 4 < u64::from(u32::MAX) - 64,
            "Invalid WAV range or RIFF size limit"
        );
        // One write call per megabyte instead of one per sample; `finalize` flushes it.
        let mut writer = hound::WavWriter::new(
            std::io::BufWriter::with_capacity(1 << 20, file),
            hound::WavSpec {
                channels: 2,
                sample_rate: RATE,
                bits_per_sample: 16,
                sample_format: hound::SampleFormat::Int,
            },
        )?;
        let mut block = vec![[0.0; 2]; BLOCK];
        let mut cursor = first;
        while cursor < end {
            let count = (end - cursor).min(BLOCK as u64) as usize;
            self.render(cursor, &mut block[..count])?;
            for sample in block[..count].iter().flatten() {
                writer.write_sample(pcm16(*sample))?;
            }
            cursor += count as u64;
            progress((cursor - first) as f32 / (end - first) as f32)?;
        }
        writer.finalize()?;
        Ok(())
    }
}

/// The size of a mix WAV of `seconds`: 16-bit stereo and its header.
pub fn wav_bytes(seconds: f64) -> u64 {
    44 + (seconds.max(0.0) * f64::from(RATE)).ceil() as u64 * 4
}

/// Refuses an export range that is not a finite, non-negative span: a NaN or infinite
/// bound would otherwise turn into 0 or the largest frame number.
pub fn check_range(from: f64, to: f64) -> Result<()> {
    ensure!(from.is_finite() && to.is_finite() && from >= 0.0 && to > from, "Invalid export range");
    Ok(())
}

#[cfg(test)]
mod processing_tests;

#[cfg(test)]
mod stretch_tests {
    use super::*;

    #[test]
    fn wsola_shortens_audio_by_the_speed() {
        let input: Vec<Stereo> = (0..48_000)
            .map(|i| {
                let v = (i as f32 * 440.0 * std::f32::consts::TAU / 48_000.0).sin() * 0.5;
                [v, v]
            })
            .collect();
        let mut wsola = Wsola::new(2.0);
        wsola.input = input;
        let mut output = Vec::new();
        while let Some(hop) = wsola.hop(true) {
            output.extend(hop);
        }
        let expected = 24_000.0;
        assert!((output.len() as f64 - expected).abs() < 4096.0, "{}", output.len());
        let peak = output[4096..20_000].iter().map(|s| s[0].abs()).fold(0.0, f32::max);
        assert!(peak > 0.3 && peak < 0.8, "{peak}");
    }
}

#[cfg(test)]
mod cache_tests {
    use super::*;
    use crate::model::{Effect, EffectKind};

    /// A scene with `count` recorded lines, every third with the Cave reverb.
    fn scene(store: &Store, count: usize) -> Result<Scene> {
        let dir = tempfile::tempdir()?;
        let mut scene = Scene::new("Cache".into());
        scene.roles.push("Hero".into());
        for index in 0..count {
            let path = dir.path().join(format!("take{index}.wav"));
            let mut writer = hound::WavWriter::create(
                &path,
                hound::WavSpec { channels: 1, sample_rate: RATE, bits_per_sample: 16, sample_format: hound::SampleFormat::Int },
            )?;
            for i in 0..RATE as usize {
                let value = (i as f32 * (180.0 + index as f32 * 7.0) * std::f32::consts::TAU / RATE as f32).sin() * 0.3;
                writer.write_sample(pcm16(value))?;
            }
            writer.finalize()?;
            let start = index as f64 * 1.5;
            let mut line = Line { id: index as u64 + 1, character: "Hero".into(), start, end: start + 1.0, ..Line::default() };
            line.take.asset = Some(store.add(&path, true)?);
            line.take.id = Some(format!("take{index}"));
            if index % 3 == 0 {
                line.take.effects = Some(vec![Effect {
                    id: "cave".into(),
                    kind: EffectKind::Cave,
                    enabled: true,
                    amount: 1.0,
                    parameters: Default::default(),
                }]);
            }
            scene.lines.push(line);
        }
        Ok(scene)
    }

    fn render(mixer: &mut Mixer) -> Result<Vec<Stereo>> {
        let mut out = vec![[0.0; 2]; (mixer.length() * f64::from(RATE)) as usize];
        mixer.render(0, &mut out)?;
        Ok(out)
    }

    #[test]
    fn media_stress_cache_evicts_unused_files_after_auditions_and_failed_preparations() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let store = Store::new(dir.path().join("workspace"))?;
        let mut scene = scene(&store, 2)?;
        let cache = MixCache::default();
        // Account for a full cache without writing gigabytes of silence.
        let fill = || cache.insert("old".into(), Arc::new(Mutex::new(tempfile::tempfile().unwrap())), CACHE_BYTES / 8, 1.0);
        fill();
        let line = &scene.lines[1];
        let mut preview = Mixer::take_cached(&scene, &store, line, &line.take, &cache)?;
        assert!(cache.bytes() <= CACHE_BYTES, "Audition left the cache over budget");
        fill();
        scene.lines[1].take.asset = Some("recordings/missing.wav".into());
        assert!(Mixer::prepare_cached(&scene, &store, None, None, &cache).is_err());
        assert!(cache.bytes() <= CACHE_BYTES, "Failed preparation left the cache over budget");
        assert!(render(&mut preview)?.iter().any(|sample| sample[0] != 0.0));
        Ok(())
    }

    #[test]
    fn a_replaced_or_missing_backing_does_not_play_from_the_old_cache() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let store = Store::new(dir.path().join("workspace"))?;
        let mut scene = Scene::new("Backing".into());
        let asset = "media/backing.wav";
        scene.media.backing = Some(asset.into());
        let path = store.path(asset)?;
        let cache = MixCache::default();
        let play = || Mixer::prepare_cached(&scene, &store, None, None, &cache);
        let write = |samples: usize, amplitude| -> Result<()> {
            let mut wav = PartialWriter::create(&path, RATE)?;
            wav.write(&vec![amplitude; samples])?;
            wav.finalize()
        };
        write(9600, 0.3)?;
        let old = render(&mut play()?)?;
        assert_eq!(old.len(), 9600);
        assert!(old[100][0] > 0.1);
        std::fs::remove_file(&path)?;
        assert!(play().is_err(), "The backing is gone");
        write(4800, -0.4)?;
        let new = render(&mut play()?)?;
        assert_eq!(new.len(), 4800);
        assert!(new[100][0] < -0.1);
        assert_eq!(render(&mut Mixer::reference_cached(&path, 0.0, &cache)?)?.len(), 4800);
        Ok(())
    }

    #[test]
    fn streaming_a_trimmed_free_clip_keeps_fades_and_observes_cancel_between_blocks() -> Result<()> {
        let first = 37;
        let count = 3 * BLOCK + 129;
        let samples: Vec<_> = (0..first + count + 10).map(|i| {
            let x = i as f32 / count as f32;
            [x, -x * 0.5]
        }).collect();
        let mixer = Mixer::samples(samples.clone())?;
        let src = &mixer.sources[0];
        let recording = Cached { file: src.file.clone(), frames: src.frames, level: 1.0, used: 0 };
        let (start, end) = (first as u64, (first + count) as u64);
        let cancel = AtomicBool::new(false);
        let mut actual = Vec::new();
        stream_clip(&recording, start, end, (0.1, 0.12), &cancel, |sample| {
            actual.push(sample);
            Ok(())
        })?;
        assert_eq!(actual.len(), count);
        for (i, sample) in actual.iter().enumerate() {
            let gain = crate::free::envelope(i as f64 / RATE as f64, count as f64 / RATE as f64, 0.1, 0.12) as f32;
            assert_eq!(*sample, samples[first + i].map(|x| x * gain));
        }
        let mut read = 0;
        let error = stream_clip(&recording, start, end, (0.0, 0.0), &cancel, |_| {
            read += 1;
            if read == BLOCK { cancel.store(true, Ordering::Relaxed); }
            Ok(())
        }).unwrap_err();
        assert_eq!(read, BLOCK);
        assert_eq!(error.to_string(), PREPARATION_CANCELED);
        Ok(())
    }

    #[test]
    fn cached_and_parallel_mixes_sound_like_a_fresh_one() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let store = Store::new(dir.path().join("workspace"))?;
        let mut scene = scene(&store, 7)?;
        scene.mix.normalize_voices = true;
        let fresh = render(&mut Mixer::prepare(&scene, &store, None, None)?)?;
        let cache = MixCache::default();
        let first = render(&mut Mixer::prepare_cached(&scene, &store, None, None, &cache)?)?;
        let entries = cache.state().entries.len();
        assert_eq!(entries, 7);
        // A caption edit and a volume change reuse every processed take.
        scene.lines[2].caption = "Changed".into();
        scene.lines[4].take.volume = 0.5;
        let second = render(&mut Mixer::prepare_cached(&scene, &store, None, None, &cache)?)?;
        assert_eq!(cache.state().entries.len(), entries);
        assert!(fresh == first, "The cached mix matches the uncached one");
        assert!(second != first);
        assert!(second == render(&mut Mixer::prepare(&scene, &store, None, None)?)?);
        // An effect change processes only that take again.
        scene.lines[1].take.effects = Some(vec![Effect {
            id: "echo".into(),
            kind: EffectKind::Echo,
            enabled: true,
            amount: 1.0,
            parameters: Default::default(),
        }]);
        Mixer::prepare_cached(&scene, &store, None, None, &cache)?;
        assert_eq!(cache.state().entries.len(), entries + 1);
        Ok(())
    }

    #[test]
    fn a_canceled_preparation_stops_between_takes_and_keeps_the_cache_sound() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let store = Store::new(dir.path().join("workspace"))?;
        let mut scene = scene(&store, 48)?;
        scene.mix.normalize_voices = true;
        let cache = MixCache::default();
        // Canceled before it starts: nothing is processed.
        let error = Mixer::prepare_cancellable(&scene, &store, None, None, &cache, &AtomicBool::new(true)).err().context("canceled")?;
        assert_eq!(error.to_string(), PREPARATION_CANCELED);
        assert_eq!(cache.state().entries.len(), 0);
        // Canceled once the first take is ready.
        let cancel = AtomicBool::new(false);
        let (result, stopped) = std::thread::scope(|scope| {
            let watcher = scope.spawn(|| {
                while cache.bytes() == 0 {
                    std::thread::yield_now();
                }
                cancel.store(true, Ordering::Relaxed);
                Instant::now()
            });
            let result = Mixer::prepare_cancellable(&scene, &store, None, None, &cache, &cancel);
            (result, watcher.join().map(|at| at.elapsed()))
        });
        let error = result.err().context("A canceled preparation finished")?;
        assert_eq!(error.to_string(), PREPARATION_CANCELED);
        let stopped = stopped.map_err(|_| anyhow::anyhow!("watcher"))?;
        let kept = cache.state().entries.len();
        // Takes in progress finish; no new one starts.
        assert!(kept < scene.lines.len() && kept <= workers(48) * 2, "{kept} takes were processed after the cancel");
        assert!(stopped < Duration::from_secs(5), "{stopped:?}");
        // The takes it finished are whole: the next preparation sounds like a fresh one.
        let next = render(&mut Mixer::prepare_cached(&scene, &store, None, None, &cache)?)?;
        assert_eq!(cache.state().entries.len(), scene.lines.len());
        assert!(next == render(&mut Mixer::prepare(&scene, &store, None, None)?)?);
        Ok(())
    }

    /// `cargo test --release --lib mix_preparation_speed -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn mix_preparation_speed() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let store = Store::new(dir.path().join("workspace"))?;
        let mut scene = scene(&store, 60)?;
        scene.mix.normalize_voices = true;
        let started = Instant::now();
        Mixer::prepare(&scene, &store, None, None)?;
        println!("cold prepare of 60 takes: {:?}", started.elapsed());
        let cache = MixCache::default();
        Mixer::prepare_cached(&scene, &store, None, None, &cache)?;
        scene.lines[5].caption = "Edited".into();
        let started = Instant::now();
        Mixer::prepare_cached(&scene, &store, None, None, &cache)?;
        println!("prepare after a caption edit: {:?}", started.elapsed());
        Ok(())
    }

    #[test]
    fn each_processing_setting_keys_its_own_cached_take() -> Result<()> {
        use crate::model::{NoiseSetting, PitchMode};
        let dir = tempfile::tempdir()?;
        let store = Store::new(dir.path().join("workspace"))?;
        let mut scene = scene(&store, 1)?;
        scene.lines[0].take.effects = None;
        let cache = MixCache::default();
        // Prepares the mix through the cache, checks it against an uncached one and
        // returns the number of processed takes kept.
        let mix = |scene: &Scene| -> Result<usize> {
            let cached = render(&mut Mixer::prepare_cached(scene, &store, None, None, &cache)?)?;
            assert!(cached == render(&mut Mixer::prepare(scene, &store, None, None)?)?, "A cached take sounds different");
            Ok(cache.state().entries.len())
        };
        assert_eq!(mix(&scene)?, 1);
        // Placement and level reuse the processed take.
        let take = &mut scene.lines[0].take;
        take.volume = 0.5;
        take.pan = -0.4;
        take.audio_start = Some(2.0);
        take.recorded_by = Some("Ann".into());
        scene.take_latency.insert("Ann".into(), 120.0);
        scene.lines[0].caption = "Edited".into();
        assert_eq!(mix(&scene)?, 1);
        let changes: [(&str, fn(&mut Scene)); 7] = [
            ("trim", |scene| {
                scene.lines[0].take.trim_start = Some(0.1);
                scene.lines[0].take.trim_end = Some(0.6);
            }),
            ("trim end", |scene| scene.lines[0].take.trim_end = Some(0.8)),
            ("noise reduction", |scene| {
                scene.noise_reduction.actors.insert("Ann".into(), NoiseSetting { enabled: true, strength: 0.8 });
            }),
            ("noise strength", |scene| scene.noise_reduction.actors.get_mut("Ann").unwrap().strength = 0.3),
            ("effect", |scene| {
                scene.lines[0].take.effects = Some(vec![Effect {
                    id: "robot".into(),
                    kind: EffectKind::Robot,
                    enabled: true,
                    amount: 1.0,
                    parameters: Default::default(),
                }]);
            }),
            ("pitch", |scene| {
                scene.lines[0].take.pitch_mode = PitchMode::Override;
                scene.lines[0].take.pitch = 3.0;
            }),
            ("voice leveling", |scene| scene.mix.normalize_voices = true),
        ];
        let mut expected = 1;
        let mut states = vec![scene.clone()];
        for (name, change) in changes {
            change(&mut scene);
            expected += 1;
            assert_eq!(mix(&scene)?, expected, "{name} must process the take again");
            states.push(scene.clone());
        }
        // Going back to any earlier setting finds its take again.
        for state in states.iter().rev() {
            assert_eq!(mix(state)?, expected);
        }
        // A disabled trim plays the whole recording, as before trimming.
        let mut untrimmed = states[0].clone();
        untrimmed.lines[0].take.trim_start = Some(0.2);
        untrimmed.lines[0].take.trim_end = Some(0.4);
        untrimmed.lines[0].take.trim_enabled = false;
        assert_eq!(mix(&untrimmed)?, expected);
        // Another role's effects reach this take only when they are active.
        let mut inherited = states[0].clone();
        inherited.role_effects.entry("Hero".into()).or_default().effects.push(Effect {
            id: "off".into(),
            kind: EffectKind::Echo,
            enabled: false,
            amount: 1.0,
            parameters: Default::default(),
        });
        assert_eq!(mix(&inherited)?, expected, "A disabled role effect changes nothing");
        inherited.role_effects.get_mut("Hero").unwrap().effects[0].enabled = true;
        assert_eq!(mix(&inherited)?, expected + 1);
        Ok(())
    }

    #[test]
    fn the_cache_forgets_the_least_recently_used_takes_first() -> Result<()> {
        let cache = MixCache::default();
        let add = |key: &str, frames: u64| -> Result<()> {
            cache.insert(key.into(), Arc::new(Mutex::new(tempfile::tempfile()?)), frames, 1.0);
            Ok(())
        };
        // Four entries of 800 bytes each.
        for key in ["a", "b", "c", "d"] {
            add(key, 100)?;
        }
        assert_eq!(cache.bytes(), 3_200);
        // Using "a" makes "b" the oldest; the current mix needs "b" and "c".
        assert!(cache.get("a").is_some());
        let keep: std::collections::HashSet<String> = ["b".into(), "c".into()].into();
        cache.trim_to(&keep, 3_200);
        assert_eq!(cache.bytes(), 3_200, "Nothing goes while within the limit");
        cache.trim_to(&keep, 2_400);
        assert!(cache.get("d").is_none() && cache.get("a").is_some(), "The oldest unused entry goes first");
        assert_eq!(cache.bytes(), 2_400);
        // What the current mix needs stays even over the limit.
        cache.trim_to(&keep, 0);
        assert!(cache.get("a").is_none() && cache.get("b").is_some() && cache.get("c").is_some());
        assert_eq!(cache.bytes(), 1_600);
        Ok(())
    }
}

pub fn pcm16(sample: f32) -> i16 {
    (sample.clamp(-1.0, 1.0) * 32767.0).round() as i16
}

fn write_frame(file: &mut impl Write, sample: Stereo) -> std::io::Result<()> {
    let mut bytes = [0; 8];
    bytes[..4].copy_from_slice(&sample[0].to_le_bytes());
    bytes[4..].copy_from_slice(&sample[1].to_le_bytes());
    file.write_all(&bytes)
}

/// The error of a mix preparation stopped by its task.
pub const PREPARATION_CANCELED: &str = "Mix preparation canceled";

/// Checks `cancel` every few thousand frames of a decode.
fn decode_guard(cancel: &AtomicBool) -> impl FnMut() -> Result<()> + '_ {
    let mut frames = 0u32;
    move || {
        frames = frames.wrapping_add(1);
        ensure!(frames % 4096 != 0 || !cancel.load(Ordering::Relaxed), PREPARATION_CANCELED);
        Ok(())
    }
}

/// Decodes a file into an anonymous temporary file, removed with its last handle.
fn source_from_file(path: &Path, track: crate::media::Pick, offset: f64, gain: Stereo, cancel: &AtomicBool) -> Result<Source> {
    let (file, frames) = decode_to_file(path, track, u64::MAX, cancel)?;
    Ok(Source {
        file,
        frames,
        offset: (offset * f64::from(RATE)).round() as i64,
        gain,
        role: None,
    })
}

fn decode_to_file(path: &Path, track: crate::media::Pick, limit: u64, cancel: &AtomicBool) -> Result<(Arc<Mutex<File>>, u64)> {
    let mut file = tempfile::tempfile()?;
    let mut guard = decode_guard(cancel);
    let frames = {
        let mut stream = std::io::BufWriter::with_capacity(256 * 1024, &mut file);
        let mut remaining = limit;
        let frames = crate::media::decode::decode(path, track, |sample| {
            guard()?;
            ensure!(remaining > 0, "A recording exceeds the length limit");
            remaining -= 1;
            Ok(write_frame(&mut stream, sample)?)
        })?;
        stream.flush()?;
        frames
    };
    Ok((Arc::new(Mutex::new(file)), frames))
}

/// The noise reduction applied to a take of its recording actor, if any.
fn noise_strength(scene: &Scene, take: &Take) -> Option<f32> {
    take.recorded_by
        .as_ref()
        .and_then(|name| scene.noise_reduction.actors.get(name))
        .filter(|setting| setting.enabled && setting.strength > 0.0)
        .map(|setting| setting.strength)
}

/// The part of a take that trimming keeps, in seconds of the recording.
fn trim_span(take: &Take) -> Option<(f64, f64)> {
    take.trim_enabled.then_some(take.trim_start.zip(take.trim_end)).flatten()
}

/// Identifies everything [`process_take`] depends on; `None` without a recording.
fn take_key(scene: &Scene, store: &Store, line: &Line, take: &Take, normalize: bool) -> Result<Option<String>> {
    let Some(asset) = &take.asset else {
        return Ok(None);
    };
    let path = store.path(asset)?;
    let (pitch, chain) = crate::voice::resolve(scene, line, take);
    let active = crate::voice::active(&chain);
    Ok(Some(format!(
        "take|{}|{:?}|{:?}|{}|{}|{}",
        recording_source(&path),
        trim_span(take),
        noise_strength(scene, take),
        pitch,
        normalize,
        serde_json::to_string(&active)?
    )))
}

/// Decodes, trims, cleans, applies the voice effects to and measures a take; returns the
/// processed audio in a temporary file, its length and the voice leveling gain.
fn process_take(
    scene: &Scene,
    store: &Store,
    line: &Line,
    take: &Take,
    normalize: bool,
    cancel: &AtomicBool,
) -> Result<(Arc<Mutex<File>>, u64, f32)> {
    let asset = take.asset.as_ref().context("No take")?;
    let file = store.path(asset)?;
    let mut audio = Vec::new();
    let mut guard = decode_guard(cancel);
    decode(&file, |sample: Stereo| {
        guard()?;
        ensure!(
            audio.len() < RATE as usize * 600,
            "Individual take exceeds ten minutes"
        );
        audio.push(sample);
        Ok(())
    })?;
    // The original denoises the whole decoded take, before trimming.
    if let Some(strength) = noise_strength(scene, take) {
        denoise_cancellable(&mut audio, strength, cancel);
        ensure!(!cancel.load(Ordering::Relaxed), PREPARATION_CANCELED);
    }
    if let Some((from, to)) = trim_span(take) {
        let lo = ((from * f64::from(RATE)) as usize).min(audio.len());
        let hi = ((to * f64::from(RATE)) as usize).min(audio.len());
        audio = audio[lo..hi.max(lo)].to_vec();
    }
    ensure!(!audio.is_empty(), "Take audio is empty");
    // The original's effect graphs, rendered on the mono take (`renderChain`).
    let (pitch, chain) = crate::voice::resolve(scene, line, take);
    let active = crate::voice::active(&chain);
    if pitch != 0.0 || !active.is_empty() {
        let mono: Vec<f32> = audio.iter().map(|[left, right]| (left + right) * 0.5).collect();
        audio = crate::fx::render_chain(&mono, pitch, &active, RATE as f32)
            .into_iter()
            .map(|sample| [sample, sample])
            .collect();
    }
    // Post-effect voice leveling (`project-audio` normalizeVoices).
    let level = if normalize { crate::loudness::gain(crate::loudness::level(&audio, RATE)) } else { 1.0 };
    let frames = audio.len() as u64;
    let mut file = tempfile::tempfile()?;
    {
        let mut stream = std::io::BufWriter::with_capacity(256 * 1024, &mut file);
        for frame in audio {
            write_frame(&mut stream, frame)?;
        }
        stream.flush()?;
    }
    Ok((Arc::new(Mutex::new(file)), frames, level))
}

/// A take or a Free clip, processed into the mix.
#[derive(Clone, Copy)]
enum Voice<'a> {
    Take(&'a Line),
    Clip(&'a Clip, &'a FreeTrack, (f64, f64)),
}

impl Voice<'_> {
    /// Identifies everything processing depends on; `None` without a recording.
    fn key(&self, scene: &Scene, store: &Store, normalize: bool) -> Result<Option<String>> {
        match *self {
            Voice::Take(line) => take_key(scene, store, line, &line.take, normalize),
            Voice::Clip(clip, track, fades) => clip_key(scene, store, clip, track, normalize, fades).map(Some),
        }
    }

    fn process(&self, scene: &Scene, store: &Store, normalize: bool, cache: &MixCache, cancel: &AtomicBool) -> Result<(Arc<Mutex<File>>, u64, f32)> {
        match *self {
            Voice::Take(line) => process_take(scene, store, line, &line.take, normalize, cancel),
            Voice::Clip(clip, track, fades) => process_clip(scene, store, clip, track, normalize, cache, cancel, fades),
        }
    }
}

/// Runs `work` for `0..count` on a small pool; stops handing out work after the first
/// failure or once `cancel` is set. Returns what was done by index.
fn parallel<T: Send>(count: usize, cancel: &AtomicBool, work: impl Fn(usize) -> Result<T> + Sync) -> std::collections::HashMap<usize, Result<T>> {
    let next = std::sync::atomic::AtomicUsize::new(0);
    std::thread::scope(|scope| {
        let pool: Vec<_> = (0..workers(count).min(count))
            .map(|_| {
                scope.spawn(|| {
                    let mut done = Vec::new();
                    loop {
                        if cancel.load(Ordering::Relaxed) {
                            break;
                        }
                        let index = next.fetch_add(1, Ordering::Relaxed);
                        if index >= count {
                            break;
                        }
                        let result = work(index);
                        let failed = result.is_err();
                        done.push((index, result));
                        if failed {
                            // The first failure in order fails the mix; stop early.
                            next.store(count, Ordering::Relaxed);
                            break;
                        }
                    }
                    done
                })
            })
            .collect();
        let mut finished = std::collections::HashMap::new();
        for handle in pool {
            for (index, result) in handle.join().unwrap_or_default() {
                finished.insert(index, result);
            }
        }
        finished
    })
}

/// The noise reduction of a clip's recorder, if any.
fn clip_noise(scene: &Scene, clip: &Clip) -> Option<f32> {
    scene
        .noise_reduction
        .actors
        .get(&clip.recorded_by)
        .filter(|setting| setting.enabled && setting.strength > 0.0)
        .map(|setting| setting.strength)
}

/// Repairing a guest's cached recording replaces the file at the same path.
fn recording_source(path: &Path) -> String {
    let version = std::fs::metadata(path).ok().map(|meta| (meta.len(), meta.modified().ok(), meta.created().ok()));
    format!("{}|{version:?}", path.display())
}

fn recording_key(path: &Path, noise: Option<f32>, normalize: bool) -> String {
    format!("recording|{}|{noise:?}|{normalize}", recording_source(path))
}

/// The frames of a clip's recording that play: from `source_in` to `source_out`.
fn clip_frames(clip: &Clip) -> (u64, u64) {
    let frame = |seconds: f64| (seconds.max(0.0) * f64::from(RATE)).round() as u64;
    let first = frame(clip.source_in);
    (first, frame(clip.source_out).max(first))
}

/// Identifies everything [`process_clip`] depends on. The clip gain, the track's volume and
/// pan apply when the clip is placed, so they are not part of it: copies and gain changes
/// reuse the processed audio.
fn clip_key(scene: &Scene, store: &Store, clip: &Clip, track: &FreeTrack, normalize: bool, (fade_in, fade_out): (f64, f64)) -> Result<String> {
    let path = store.path(&clip.asset)?;
    let (pitch, chain) = crate::free::track_voice(scene, track);
    let active = crate::voice::active(&chain);
    Ok(format!(
        "clip|{}|{:?}|{fade_in:?}|{fade_out:?}|{pitch}|{}",
        recording_key(&path, clip_noise(scene, clip), normalize),
        clip_frames(clip),
        serde_json::to_string(&active)?
    ))
}

/// Decodes a Free recording whole and cleans it with its recorder's noise reduction; the
/// leveling gain is measured on the whole recording, so that every piece cut from it plays
/// at the same level.
fn prepare_recording(path: &Path, noise: Option<f32>, normalize: bool, cancel: &AtomicBool) -> Result<(Arc<Mutex<File>>, u64, f32)> {
    let limit = RATE as usize * (crate::free::MAX_RECORDING as usize + 60);
    if noise.is_none() && !normalize {
        let (file, frames) = decode_to_file(path, crate::media::Pick::First, limit as u64, cancel)?;
        ensure!(frames > 0, "The recording is empty");
        return Ok((file, frames, 1.0));
    }
    let mut audio = Vec::new();
    let mut guard = decode_guard(cancel);
    decode(path, |sample: Stereo| {
        guard()?;
        ensure!(audio.len() < limit, "A recording exceeds the length limit");
        audio.push(sample);
        Ok(())
    })?;
    ensure!(!audio.is_empty(), "The recording is empty");
    if let Some(strength) = noise {
        denoise_cancellable(&mut audio, strength, cancel);
        ensure!(!cancel.load(Ordering::Relaxed), PREPARATION_CANCELED);
    }
    let level = if normalize { crate::loudness::gain(crate::loudness::level(&audio, RATE)) } else { 1.0 };
    let frames = audio.len() as u64;
    let mut file = tempfile::tempfile()?;
    {
        let mut stream = std::io::BufWriter::with_capacity(256 * 1024, &mut file);
        for frame in audio {
            write_frame(&mut stream, frame)?;
        }
        stream.flush()?;
    }
    Ok((Arc::new(Mutex::new(file)), frames, level))
}

/// Cuts a clip from its prepared recording, fades it and runs it through its track's
/// voice. Fades shape the voice before the effects, as clip fades do in a studio, so that
/// an echo or a room rings on past the clip's end instead of being cut off by its fade.
#[allow(clippy::too_many_arguments)]
fn process_clip(
    scene: &Scene,
    store: &Store,
    clip: &Clip,
    track: &FreeTrack,
    normalize: bool,
    cache: &MixCache,
    cancel: &AtomicBool,
    fades: (f64, f64),
) -> Result<(Arc<Mutex<File>>, u64, f32)> {
    let path = store.path(&clip.asset)?;
    let noise = clip_noise(scene, clip);
    let key = recording_key(&path, noise, normalize);
    let recording = match cache.get(&key) {
        Some(entry) => entry,
        None => {
            let (file, frames, level) = prepare_recording(&path, noise, normalize, cancel)?;
            cache.insert(key, file, frames, level)
        }
    };
    let (first, end) = clip_frames(clip);
    let (first, end) = (first.min(recording.frames), end.min(recording.frames));
    ensure!(end > first, "The clip lies outside its recording");
    let (pitch, chain) = crate::free::track_voice(scene, track);
    let active = crate::voice::active(&chain);
    let mut file = tempfile::tempfile()?;
    let frames = {
        let mut stream = std::io::BufWriter::with_capacity(256 * 1024, &mut file);
        let frames = if pitch == 0.0 && active.is_empty() {
            stream_clip(&recording, first, end, fades, cancel, |sample| write_frame(&mut stream, sample))?;
            end - first
        } else {
            let mut mono = Vec::with_capacity((end - first) as usize);
            stream_clip(&recording, first, end, fades, cancel, |[left, right]| {
                mono.push((left + right) * 0.5);
                Ok(())
            })?;
            let audio = crate::fx::render_chain(&mono, pitch, &active, RATE as f32);
            let mut guard = decode_guard(cancel);
            for &sample in &audio {
                guard()?;
                write_frame(&mut stream, [sample, sample])?;
            }
            audio.len() as u64
        };
        stream.flush()?;
        frames
    };
    Ok((Arc::new(Mutex::new(file)), frames, recording.level))
}

/// Fade in clip time across blocks. Release the shared recording while
/// writing the output so another piece of the same take can run in parallel.
fn stream_clip(
    recording: &Cached,
    first: u64,
    end: u64,
    (fade_in, fade_out): (f64, f64),
    cancel: &AtomicBool,
    mut consume: impl FnMut(Stereo) -> std::io::Result<()>,
) -> Result<()> {
    let length = (end - first) as f64 / f64::from(RATE);
    let mut bytes = [0u8; BLOCK * 8];
    let mut pos = first;
    while pos < end {
        ensure!(!cancel.load(Ordering::Relaxed), PREPARATION_CANCELED);
        let frames = (end - pos).min(BLOCK as u64) as usize;
        let block = &mut bytes[..frames * 8];
        {
            let mut file = recording.file.lock().map_err(|_| anyhow::anyhow!("Audio source lock failed"))?;
            file.seek(SeekFrom::Start(pos * 8))?;
            file.read_exact(block)?;
        }
        for (i, frame) in block.chunks_exact(8).enumerate() {
            let time = (pos - first + i as u64) as f64 / f64::from(RATE);
            let gain = crate::free::envelope(time, length, fade_in, fade_out) as f32;
            let left = f32::from_le_bytes(frame[..4].try_into()?);
            let right = f32::from_le_bytes(frame[4..].try_into()?);
            consume([left * gain, right * gain])?;
        }
        pos += frames as u64;
    }
    Ok(())
}

/// Places a processed clip on the timeline with its gain and its track's pan; `track_gain`
/// is the track's volume through the mix (0 when muted or soloed out).
fn place_clip(clip: &Clip, track: &FreeTrack, processed: &Cached, track_gain: f32) -> Source {
    let base = track_gain * clip.gain * processed.level;
    Source {
        file: processed.file.clone(),
        frames: processed.frames,
        offset: (clip.start * f64::from(RATE)).round() as i64,
        gain: [base * (1.0 - track.pan.max(0.0)).sqrt(), base * (1.0 + track.pan.min(0.0)).sqrt()],
        role: Some(track.id.clone()),
    }
}

/// Places a processed take on the timeline with its volume and pan.
fn place_take(scene: &Scene, line: &Line, take: &Take, processed: &Cached, channel_gain: f32) -> Source {
    let mut start = take.audio_start.unwrap_or(line.start);
    start -= take
        .recorded_by
        .as_ref()
        .and_then(|name| scene.take_latency.get(name))
        .copied()
        .unwrap_or(0.0)
        / 1000.0;
    if let Some((from, _)) = trim_span(take) {
        start += from;
    }
    let base = channel_gain * take.volume * processed.level;
    let gain = [
        base * (1.0 - take.pan.max(0.0)).sqrt(),
        base * (1.0 + take.pan.min(0.0)).sqrt(),
    ];
    Source {
        file: processed.file.clone(),
        frames: processed.frames,
        offset: (start * f64::from(RATE)).round() as i64,
        gain,
        role: Some(line.character.clone()),
    }
}

/// RNNoise noise reduction as the original applies it (`rnnoise-dsp.mjs` `processPCM`
/// at 48 kHz, then `noise-audio.js` `mix`): every channel through its own state, the
/// network's 960-sample delay removed, and a per-channel dry/wet blend.
/// Non-finite input or output leaves the take dry, like the original's fallback.
pub fn denoise(audio: &mut [Stereo], strength: f32) {
    denoise_cancellable(audio, strength, &AtomicBool::new(false));
}

fn denoise_cancellable(audio: &mut [Stereo], strength: f32, cancel: &AtomicBool) {
    if audio.is_empty() || !strength.is_finite() || strength <= 0.0 || cancel.load(Ordering::Relaxed)
        || audio.iter().flatten().any(|sample| !sample.is_finite())
    {
        return;
    }
    // Read both channels straight from the dry audio. Keep only the wet
    // samples until we know every frame is usable, once for a mono take.
    let (left, right) = if audio.iter().all(|[l, r]| l.to_bits() == r.to_bits()) {
        (rnnoise_channel(audio, 0, cancel), None)
    } else {
        std::thread::scope(|scope| {
            let worker = scope.spawn(|| rnnoise_channel(audio, 1, cancel));
            let left = rnnoise_channel(audio, 0, cancel);
            (left, Some(worker.join().expect("denoise worker panicked")))
        })
    };
    let incomplete = |samples: &[f32]| samples.len() != audio.len() || samples.iter().any(|v| !v.is_finite());
    if cancel.load(Ordering::Relaxed) || incomplete(&left) || right.as_deref().is_some_and(incomplete) {
        return;
    }
    let wet = [&left, right.as_ref().unwrap_or(&left)];
    let strength = f64::from(strength.clamp(0.0, 1.0));
    for (index, frame) in audio.iter_mut().enumerate() {
        for (sample, wet) in frame.iter_mut().zip(&wet) {
            *sample = if strength >= 1.0 {
                wet[index]
            } else {
                ((1.0 - strength) * f64::from(*sample) + strength * f64::from(wet[index])) as f32
            };
        }
    }
}

/// Fully wet RNNoise output for one channel, aligned with its input.
fn rnnoise_channel(input: &[Stereo], channel: usize, cancel: &AtomicBool) -> Vec<f32> {
    use crate::rnnoise::{Denoiser, FRAME};
    const DELAY: usize = 960;
    let mut state = Denoiser::new();
    let mut output = Vec::with_capacity(input.len());
    let mut frame = [0.0; FRAME];
    let mut processed = [0.0; FRAME];
    // `ceil((n + DELAY + 64) / FRAME)` frames, zero-padded past the end.
    let frames = (input.len() + DELAY + 64).div_ceil(FRAME);
    for index in 0..frames {
        if cancel.load(Ordering::Relaxed) {
            break;
        }
        let at = index * FRAME;
        for (offset, sample) in frame.iter_mut().enumerate() {
            *sample = input.get(at + offset).map_or(0.0, |value| value[channel] * 32768.0);
        }
        state.process(&mut processed, &frame);
        let skip = DELAY.saturating_sub(at).min(FRAME);
        let remaining = input.len() - output.len();
        output.extend(processed[skip..].iter().take(remaining).map(|sample| sample / 32768.0));
        if output.len() >= input.len() {
            break;
        }
    }
    output
}

#[cfg(test)]
mod denoise_tests {
    use super::*;

    /// A harmonic voice gliding from `f0` by `glide` Hz/s with a 4 Hz syllable envelope,
    /// starting at `from`.
    fn voice(len: usize, f0: f32, glide: f32, from: usize) -> Vec<f32> {
        (0..len)
            .map(|index| {
                let Some(at) = index.checked_sub(from) else { return 0.0 };
                let t = at as f32 / RATE as f32;
                let phase = std::f32::consts::TAU * (f0 * t + 0.5 * glide * t * t);
                let tone: f32 = (1..=30).map(|n| 0.25 / n as f32 * (phase * n as f32).sin()).sum();
                tone * (0.55 + 0.45 * (std::f32::consts::TAU * 4.0 * t).sin())
            })
            .collect()
    }

    fn noise(len: usize, mut seed: u32, amplitude: f32) -> Vec<f32> {
        (0..len)
            .map(|_| {
                seed ^= seed << 13;
                seed ^= seed >> 17;
                seed ^= seed << 5;
                (seed as f32 / u32::MAX as f32 * 2.0 - 1.0) * amplitude
            })
            .collect()
    }

    fn stereo(left: &[f32], right: &[f32]) -> Vec<Stereo> {
        left.iter().zip(right).map(|(&l, &r)| [l, r]).collect()
    }

    fn energy(samples: impl Iterator<Item = f32>) -> f32 {
        samples.map(|sample| sample * sample).sum()
    }

    #[test]
    fn output_stays_aligned_with_the_input() {
        let len = RATE as usize * 2;
        let onset = RATE as usize / 2 + 123;
        let mono = voice(len, 110.0, 60.0, onset);
        let mut audio = stereo(&mono, &mono);
        denoise(&mut audio, 1.0);
        let wet: Vec<f32> = audio.iter().map(|frame| frame[0]).collect();
        // The voice appears within the overlap window of the frame holding the onset
        // (one 480-sample frame of spread at most), and is there right after it.
        let window = onset / 480 * 480 - 480;
        assert!(energy(wet[..window].iter().copied()) < 1e-6);
        let first = wet.iter().position(|sample| sample.abs() > 1e-3).unwrap();
        assert!((window..=onset).contains(&first), "voice starts at {first}, onset {onset}");
        assert!(energy(wet[onset..onset + 960].iter().copied()) > 0.01 * energy(mono[onset..onset + 960].iter().copied()));
        // The cross-correlation with the input peaks at lag zero, give or take the couple
        // of samples RNNoise's pitch filter moves it (the original's output is identical);
        // a missing or doubled delay compensation would put it at ±960.
        let range = RATE as usize..RATE as usize + 24_000;
        let correlation = |lag: isize| -> f32 {
            let shifted = |index: usize| wet[(index as isize + lag) as usize];
            let dot: f32 = range.clone().map(|index| mono[index] * shifted(index)).sum();
            dot / energy(range.clone().map(shifted)).sqrt()
        };
        let best = (-1200..=1200).max_by(|&a, &b| correlation(a).total_cmp(&correlation(b))).unwrap();
        assert!(best.abs() <= 4, "best lag {best}");
    }

    #[test]
    fn channels_are_processed_independently() {
        let len = RATE as usize;
        let left: Vec<f32> =
            voice(len, 150.0, 0.0, 0).iter().zip(noise(len, 7, 0.05)).map(|(v, n)| v + n).collect();
        let mut mono = stereo(&left, &left);
        denoise(&mut mono, 1.0);
        let mut split = stereo(&left, &vec![0.0; len]);
        denoise(&mut split, 1.0);
        for (a, b) in mono.iter().zip(&split) {
            assert_eq!(a[0], a[1]);
            assert_eq!(a[0], b[0]);
            assert!(b[1].abs() < 1e-6);
        }
    }

    #[test]
    fn strength_blends_dry_and_wet_per_channel() {
        let len = RATE as usize;
        let left: Vec<f32> =
            voice(len, 150.0, 0.0, 0).iter().zip(noise(len, 3, 0.05)).map(|(v, n)| v + n).collect();
        let right = noise(len, 9, 0.2);
        let dry = stereo(&left, &right);
        let mut wet = dry.clone();
        denoise(&mut wet, 1.0);
        let mut half = dry.clone();
        denoise(&mut half, 0.6);
        for ((dry, wet), half) in dry.iter().zip(&wet).zip(&half) {
            for channel in 0..2 {
                let expected = 0.4 * dry[channel] + 0.6 * wet[channel];
                assert!((half[channel] - expected).abs() < 1e-6);
            }
        }
        assert!(energy(wet.iter().map(|frame| frame[1])) < 0.5 * energy(right.iter().copied()));
    }

    #[test]
    fn silence_stays_silent() {
        let mut audio = vec![[0.0; 2]; 12_345];
        denoise(&mut audio, 1.0);
        assert!(audio.iter().flatten().all(|sample| sample.abs() < 1e-6));
    }

    #[test]
    fn cancelled_or_invalid_denoising_keeps_the_original_samples() {
        let dry = vec![[0.1, -0.7]; 12_345];
        let mut audio = dry.clone();
        denoise(&mut audio, f32::NAN);
        assert_eq!(audio, dry);
        let stop = AtomicBool::new(true);
        assert!(rnnoise_channel(&audio, 0, &stop).is_empty());
        denoise_cancellable(&mut audio, 1.0, &stop);
        assert_eq!(audio, dry);
    }

    #[test]
    fn output_is_finite_and_bad_input_stays_dry() {
        let loud: Vec<f32> = noise(RATE as usize, 11, 1.0).iter().map(|x| x.signum()).collect();
        let mut audio = stereo(&loud, &noise(RATE as usize, 12, 4.0));
        denoise(&mut audio, 0.8);
        assert!(audio.iter().flatten().all(|sample| sample.is_finite()));
        let mut broken = vec![[0.1, 0.2], [f32::NAN, 0.0], [0.3, 0.4]];
        denoise(&mut broken, 1.0);
        assert_eq!(broken[0], [0.1, 0.2]);
        assert_eq!(broken[2], [0.3, 0.4]);
    }
}

/// Pitch-preserving time stretch (WSOLA) for preview speeds above 1×.
struct Wsola {
    speed: f64,
    input: Vec<Stereo>,
    /// Absolute input position of `input[0]`.
    base: f64,
    /// Ideal analysis position of the next frame.
    analysis: f64,
    /// Start of the previous chosen frame, if any.
    previous: Option<usize>,
    tail: Vec<Stereo>,
    window: Vec<f32>,
    /// Absolute end of the real input once the source is exhausted.
    end: Option<f64>,
}

const WSOLA_FRAME: usize = 2048;
const WSOLA_HOP: usize = WSOLA_FRAME / 2;
const WSOLA_SEEK: usize = 384;

impl Wsola {
    fn new(speed: f64) -> Self {
        let window = (0..WSOLA_FRAME)
            .map(|i| {
                (std::f32::consts::PI * i as f32 / WSOLA_FRAME as f32)
                    .sin()
                    .powi(2)
            })
            .collect();
        Self {
            speed,
            input: Vec::new(),
            base: 0.0,
            analysis: 0.0,
            previous: None,
            tail: vec![[0.0; 2]; WSOLA_HOP],
            window,
            end: None,
        }
    }

    /// Input samples still required before the next hop can be produced.
    fn needs(&self) -> usize {
        let start = (self.analysis - self.base).max(0.0) as usize;
        (start + WSOLA_SEEK + WSOLA_FRAME + WSOLA_HOP).saturating_sub(self.input.len())
    }

    /// Produces one synthesis hop, or `None` when more input is required.
    fn hop(&mut self, finished: bool) -> Option<Vec<Stereo>> {
        let ideal = (self.analysis - self.base).max(0.0) as usize;
        let lowest = ideal.saturating_sub(WSOLA_SEEK);
        let highest = ideal + WSOLA_SEEK;
        if highest + WSOLA_FRAME > self.input.len() {
            let end = self.end.get_or_insert(self.base + self.input.len() as f64);
            if !finished || self.analysis >= *end {
                return None;
            }
            self.input.resize(highest + WSOLA_FRAME, [0.0; 2]);
        }
        let chosen = match self.previous {
            Some(previous) if previous + WSOLA_HOP + WSOLA_FRAME <= self.input.len() => {
                let target = previous + WSOLA_HOP;
                let mono = |i: usize| self.input[i][0] + self.input[i][1];
                let mut best = ideal;
                let mut score = f32::MIN;
                for candidate in (lowest..=highest).step_by(2) {
                    let mut sum = 0.0;
                    for i in (0..WSOLA_HOP).step_by(4) {
                        sum += mono(target + i) * mono(candidate + i);
                    }
                    if sum > score {
                        score = sum;
                        best = candidate;
                    }
                }
                best
            }
            _ => ideal,
        };
        let mut frame: Vec<Stereo> = (0..WSOLA_FRAME)
            .map(|i| {
                let w = self.window[i];
                let [l, r] = self.input[chosen + i];
                [l * w, r * w]
            })
            .collect();
        for (out, tail) in frame.iter_mut().zip(&self.tail) {
            out[0] += tail[0];
            out[1] += tail[1];
        }
        self.tail = frame.split_off(WSOLA_HOP);
        self.previous = Some(chosen);
        self.analysis += WSOLA_HOP as f64 * self.speed;
        // Drop consumed input while keeping room for the search window.
        let keep_from = chosen.min((self.analysis - self.base) as usize).saturating_sub(WSOLA_SEEK);
        if keep_from > 0 {
            self.input.drain(..keep_from);
            self.base += keep_from as f64;
            self.previous = Some(chosen - keep_from);
        }
        Some(frame)
    }
}

/// Renders `from..to` at `speed` times real time for a device at `rate`, in blocks for
/// `send`; stops, giving `false`, once `send` does.
fn render_feed(mixer: &mut Mixer, from: f64, to: f64, speed: f64, rate: u32, mut send: impl FnMut(Vec<Stereo>) -> bool) -> Result<bool> {
    let mut position = (from * f64::from(RATE)).round() as u64;
    let stop = (to * f64::from(RATE)).round() as u64;
    let mut buffer = vec![[0.0, 0.0]; BLOCK];
    let mut stretch = (speed != 1.0).then(|| Wsola::new(speed));
    let mut resample = crate::media::decode::Resample::to(rate);
    let mut emit = |samples: &[Stereo]| -> Result<bool> {
        let mut output = Vec::with_capacity(samples.len() * rate.max(RATE) as usize / RATE as usize + 1);
        for &sample in samples {
            resample.push(RATE, sample, &mut |frame| {
                output.push(frame);
                Ok(())
            })?;
        }
        Ok(output.is_empty() || send(output))
    };
    loop {
        if let Some(wsola) = &mut stretch {
            while wsola.needs() > 0 && position < stop {
                let count = (stop - position).min(BLOCK as u64) as usize;
                mixer.render(position, &mut buffer[..count])?;
                wsola.input.extend_from_slice(&buffer[..count]);
                position += count as u64;
            }
            match wsola.hop(position >= stop) {
                Some(hop) => {
                    if !emit(&hop)? {
                        return Ok(false);
                    }
                }
                None => break,
            }
        } else {
            if position >= stop {
                break;
            }
            let count = (stop - position).min(BLOCK as u64) as usize;
            mixer.render(position, &mut buffer[..count])?;
            if !emit(&buffer[..count])? {
                return Ok(false);
            }
            position += count as u64;
        }
    }
    // The converter looks ahead of what it gives: the last frames are still in it.
    let mut rest = Vec::new();
    resample.finish(&mut |frame| {
        rest.push(frame);
        Ok(())
    })?;
    Ok(rest.is_empty() || send(rest))
}

/// A seek replaces the clock together with the samples. A callback already
/// running on the device can only advance or finish its own clock.
#[derive(Default)]
struct PlaybackFeed {
    frames: AtomicU64,
    done: AtomicBool,
    cancelled: AtomicBool,
    error: Mutex<Option<String>>,
}

type DeviceBlock = (Arc<PlaybackFeed>, Option<Vec<Stereo>>);

impl PlaybackFeed {
    fn send(self: &Arc<Self>, tx: &Sender<DeviceBlock>, block: Option<Vec<Stereo>>) -> bool {
        let mut message = (self.clone(), block);
        while !self.cancelled.load(Ordering::Acquire) {
            match tx.send_timeout(message, Duration::from_millis(100)) {
                Ok(()) => return true,
                Err(crossbeam_channel::SendTimeoutError::Disconnected(_)) => break,
                Err(crossbeam_channel::SendTimeoutError::Timeout(back)) => message = back,
            }
        }
        false
    }
}

fn device_samples(rx: Receiver<DeviceBlock>) -> impl FnMut() -> Stereo {
    let mut current: Option<(Arc<PlaybackFeed>, std::vec::IntoIter<Stereo>)> = None;
    move || loop {
        if let Some((feed, samples)) = &mut current
            && !feed.cancelled.load(Ordering::Acquire)
            && let Some(frame) = samples.next()
        {
            feed.frames.fetch_add(1, Ordering::Relaxed);
            return frame;
        }
        current = None;
        match rx.try_recv() {
            Ok((feed, Some(block))) => current = Some((feed, block.into_iter())),
            Ok((feed, None)) => feed.done.store(true, Ordering::Release),
            Err(_) => return [0.0; 2],
        }
    }
}

pub struct Output {
    _stream: cpal::Stream,
    feed: Arc<PlaybackFeed>,
    rx_error: Receiver<String>,
    rate: u32,
    volume: Arc<AtomicU32>,
    speed: f64,
    tx: Sender<DeviceBlock>,
    mixer: Mixer,
}

impl Output {
    pub fn start(mixer: Mixer, from: f64, to: f64, destination: &str) -> Result<Self> {
        Self::start_at(mixer, from, to, destination, 1.0)
    }

    /// Plays `from..to` at `speed` times real time, keeping the pitch.
    pub fn start_at(
        mixer: Mixer,
        from: f64,
        to: f64,
        destination: &str,
        speed: f64,
    ) -> Result<Self> {
        let output = Self::open(mixer, destination, speed)?;
        output.spawn_feed(from, to);
        output._stream.play()?;
        Ok(output)
    }

    /// Open the listening device before microphone capture. The callback plays
    /// silence until the recorder starts its clock and supplies the first span.
    pub(crate) fn recording_monitor(mixer: Mixer, destination: &str, volume: f32) -> Result<Option<Self>> {
        if mixer.sources.is_empty() {
            return Ok(None);
        }
        let output = Self::open(mixer, destination, 1.0)?;
        output.set_volume(volume);
        output._stream.play()?;
        Ok(Some(output))
    }

    fn open(mixer: Mixer, destination: &str, speed: f64) -> Result<Self> {
        let speed = speed.clamp(0.25, 4.0);
        let device = device(false, destination)?;
        let supported = device.default_output_config()?;
        let config = supported.config();
        let channels = usize::from(config.channels);
        let rate = config.sample_rate.0;
        let (tx, rx) = bounded(6);
        let (errors, rx_error) = bounded(4);
        let volume = Arc::new(AtomicU32::new(1.0f32.to_bits()));
        let callback_volume = volume.clone();
        let mut provide = device_samples(rx);
        macro_rules! output {
            ($ty:ty, $convert:expr) => {
                device.build_output_stream(
                    &config,
                    move |out: &mut [$ty], _| {
                        let gain = f32::from_bits(callback_volume.load(Ordering::Relaxed));
                        for slot in out.chunks_exact_mut(channels) {
                            let [left, right] = provide().map(|sample| sample * gain);
                            if channels == 1 {
                                slot[0] = ($convert)((left + right) * 0.5);
                            } else {
                                slot.fill(($convert)(0.0));
                                slot[0] = ($convert)(left);
                                slot[1] = ($convert)(right);
                            }
                        }
                    },
                    move |error| {
                        let _ = errors.try_send(format!("Audio output: {error}"));
                    },
                    None,
                )?
            };
        }
        let stream = match supported.sample_format() {
            cpal::SampleFormat::F32 => output!(f32, |s: f32| s.clamp(-1.0, 1.0)),
            cpal::SampleFormat::I16 => output!(i16, pcm16),
            cpal::SampleFormat::U16 => output!(u16, |s: f32| (pcm16(s) as i32 + 32768) as u16),
            cpal::SampleFormat::I32 => {
                output!(i32, |s: f32| (s.clamp(-1.0, 1.0) * i32::MAX as f32) as i32)
            }
            format => bail!("Unsupported output format {format:?}"),
        };
        remember_format(false, &config);
        let output = Self {
            _stream: stream,
            feed: Arc::default(),
            rx_error,
            rate,
            volume,
            speed,
            tx,
            mixer,
        };
        Ok(output)
    }

    /// Continues from `from` until `to` on the open device, without reopening it.
    pub fn seek(&mut self, from: f64, to: f64) {
        self.feed.cancelled.store(true, Ordering::Release);
        self.feed = Arc::default();
        self.spawn_feed(from, to);
    }

    fn spawn_feed(&self, from: f64, to: f64) {
        let (tx, feed) = (self.tx.clone(), self.feed.clone());
        let (mut mixer, rate, speed) = (self.mixer.clone(), self.rate, self.speed);
        std::thread::spawn(move || {
            let send = |block| feed.send(&tx, Some(block));
            match render_feed(&mut mixer, from, to, speed, rate, send) {
                Ok(true) => {
                    feed.send(&tx, None);
                }
                Ok(false) => {}
                Err(error) => {
                    *feed.error.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(format!("{error:#}"));
                }
            }
        });
    }

    pub fn set_volume(&self, gain: f32) {
        self.volume
            .store(gain.clamp(0.0, 1.0).to_bits(), Ordering::Relaxed);
    }
    /// Media time played so far, scaled by the playback speed.
    pub fn elapsed(&self) -> Duration {
        Duration::from_secs_f64(
            self.feed.frames.load(Ordering::Relaxed) as f64 / f64::from(self.rate) * self.speed,
        )
    }
    pub fn done(&self) -> bool {
        self.feed.done.load(Ordering::Acquire)
    }
    pub fn error(&self) -> Option<String> {
        self.rx_error.try_recv().ok().or_else(|| {
            self.feed.error.lock().unwrap_or_else(std::sync::PoisonError::into_inner).take()
        })
    }
}

#[cfg(test)]
mod capture_tests {
    use super::*;

    #[test]
    fn a_seek_discards_old_samples_and_late_end_markers_without_resetting_the_new_clock() {
        let (tx, rx) = bounded(6);
        let mut sample = device_samples(rx);
        let old = Arc::new(PlaybackFeed::default());
        let new = Arc::new(PlaybackFeed::default());
        assert!(old.send(&tx, Some(vec![[0.1; 2]; 2])));
        assert_eq!(sample(), [0.1; 2]);
        old.cancelled.store(true, Ordering::Release);
        assert!(new.send(&tx, Some(vec![[0.2; 2]])));
        // The old producer was blocked when the UI sought to another position.
        tx.send((old.clone(), Some(vec![[0.3; 2]]))).unwrap();
        tx.send((old.clone(), None)).unwrap();
        assert_eq!(sample(), [0.2; 2]);
        assert_eq!(sample(), [0.0; 2]);
        assert!(old.done.load(Ordering::Acquire));
        assert!(!new.done.load(Ordering::Acquire));
        assert_eq!(new.frames.load(Ordering::Relaxed), 1);
        assert!(new.send(&tx, None));
        assert_eq!(sample(), [0.0; 2]);
        assert!(new.done.load(Ordering::Acquire));
    }

    #[test]
    fn cancelled_seek_releases_a_producer_blocked_on_a_stalled_device() {
        let (tx, _rx) = bounded(0);
        let feed = Arc::new(PlaybackFeed::default());
        let writer = feed.clone();
        let (result, wait) = bounded(1);
        let worker = std::thread::spawn(move || result.send(writer.send(&tx, None)).unwrap());
        feed.cancelled.store(true, Ordering::Release);
        assert_eq!(wait.recv_timeout(Duration::from_secs(2)), Ok(false));
        worker.join().unwrap();
    }

    #[test]
    fn line_recording_waits_for_a_full_pause_even_after_a_retake() {
        let line = Line { start: 2.0, end: 3.0, take: Take { asset: Some("recordings/old.wav".into()), ..Take::default() }, ..Line::default() };
        let timing = LineTiming::new(&line, 0.0, 20.0);
        for rate in [44_100, 48_000, 96_000] {
            let mut tail = LineTail::new(timing, rate);
            let mut stats = Stats::default();
            let mut feed = |frames, level| {
                let samples = vec![level; frames];
                let mut stopped = false;
                for chunk in samples.chunks(317) {
                    stopped |= stats.add_block(chunk, Some(&mut tail));
                }
                stopped
            };
            let window = rate as usize / 20;
            assert!(!feed(30 * window, 0.1)); // speaking past the old cutoff
            assert!(!feed(15 * window, 0.0)); // breath
            assert!(!feed(7 * window, 0.01)); // quiet ending, below the peak trim threshold
            assert!(!feed(16 * window - 1, 0.0));
            assert!(feed(1, 0.0)); // exactly 800 ms of silence
            assert!((stats.trim(rate).unwrap().1 - 2.68).abs() < 0.001);
        }
    }

    #[test]
    fn line_recording_quiet_ending_is_audible_in_the_mix_past_the_subtitle() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let store = Store::new(dir.path().to_owned())?;
        let asset = "recordings/take.wav";
        let mut wav = PartialWriter::create(&store.path(asset)?, RATE)?;
        let mut line = Line { id: 1, character: "Hero".into(), start: 1.0, end: 2.0, ..Line::default() };
        let timing = LineTiming::new(&line, 1.0, 10.0);
        let mut tail = LineTail::new(timing, RATE);
        let mut stats = Stats::default();
        // Silence for the countdown, normal speech, then a soft ending until 2.7 s.
        for i in 0..35 {
            let level = match i { 10..=19 => 0.12, 20..=26 => 0.006, _ => 0.0 };
            let block: Vec<_> = (0..RATE / 10).map(|j| if j % 100 < 50 { level } else { -level }).collect();
            wav.write(&block)?;
            assert_eq!(stats.add_block(&block, Some(&mut tail)), i == 34);
        }
        wav.finalize()?;
        let (from, to) = stats.trim(RATE).context("speech was detected")?;
        line.take = Take {
            asset: Some(asset.into()), audio_start: Some(timing.start), duration: Some(3.5),
            trim_start: Some(from), trim_end: Some(to), ..Take::default()
        };
        let mut scene = Scene::new("Test".into());
        scene.roles.push(line.character.clone());
        scene.lines.push(line);
        let mut mixer = Mixer::prepare(&scene, &store, None, None)?;
        let mut frames = [[0.0; 2]; 256];
        mixer.render(u64::from(RATE) * 26 / 10, &mut frames)?;
        assert!(frames.iter().any(|frame| frame[0].abs() > 0.004));
        Ok(())
    }

    #[test]
    fn line_recording_uses_preroll_noise_and_keeps_a_minimum_tail() {
        let line = Line { start: 1.0, end: 2.0, ..Line::default() };
        let timing = LineTiming::new(&line, 3.0, 20.0);
        assert_eq!(timing.start, 0.0);
        let mut tail = LineTail::new(timing, RATE);
        let mut stats = Stats::default();
        let room_noise = vec![0.012; RATE as usize / 20];
        for _ in 0..51 {
            assert!(!stats.add_block(&room_noise, Some(&mut tail)));
        }
        assert!(stats.add_block(&room_noise, Some(&mut tail))); // video time 2.6
        let mut free = Stats::default();
        assert!(!free.add_block(&vec![0.0; 5 * RATE as usize], None));
    }

    #[test]
    fn line_recording_limits_constant_noise_long_lines_and_the_last_frame() {
        let mut line = Line { start: 8.0, end: 9.0, ..Line::default() };
        assert_eq!(LineTiming::new(&line, 2.0, 30.0).stop, 13.0);
        assert_eq!(LineTiming::new(&line, 2.0, 9.1).stop, 9.1);
        line.end = 15.0;
        assert_eq!(LineTiming::new(&line, 2.0, 30.0).stop, 22.0);
        line.end = 150.0;
        assert_eq!(LineTiming::new(&line, 2.0, 500.0).stop, 6.0 + MAX_TAKE_SECONDS as f64);
    }

    #[test]
    fn a_recording_cut_off_by_a_crash_is_recovered_nearly_whole() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let store = Store::new(dir.path().join("workspace"))?;
        let key = format!("recordings/{}.wav", Uuid::new_v4());
        let path = partial_path(&store, &key)?;
        std::fs::write(partial_note(&store, &key)?, b"{\"line\":3}")?;
        let mut writer = PartialWriter::create(&path, RATE)?;
        // 3.2 seconds arrive in device-sized blocks, then the process dies: no finalize, no drop.
        let block: Vec<f32> = (0..480).map(|i| ((i as f32) * 0.05).sin() * 0.5).collect();
        for _ in 0..320 {
            writer.write(&block)?;
        }
        std::mem::forget(writer);
        let recovered = recover_partials(&store);
        assert_eq!(recovered.len(), 1);
        let take = &recovered[0];
        assert_eq!(take.key, key);
        assert!(take.duration >= 3.0 && take.duration <= 3.2, "{}", take.duration);
        assert_eq!(take.note.as_deref(), Some(&b"{\"line\":3}"[..]));
        let reader = hound::WavReader::open(store.path(&key)?)?;
        assert_eq!(u64::from(reader.duration()), (take.duration * f64::from(RATE)).round() as u64);
        assert_eq!(reader.into_samples::<i16>().count() as u32, (take.duration * f64::from(RATE)).round() as u32);
        assert!(!path.exists() && partial_note(&store, &key)?.exists());
        let retry = recover_partials(&store);
        assert_eq!(retry.len(), 1);
        assert_eq!(retry[0].key, key);
        std::fs::remove_file(partial_note(&store, &key)?)?;
        assert!(recover_partials(&store).is_empty());
        Ok(())
    }

    /// Records `blocks` with a limit of `most` frames; what is left out of the writer's sight
    /// stays in the channel.
    fn written(store: &Store, blocks: &[Vec<f32>], most: u64, signals: &Signals, keep_open: bool) -> Result<(u64, Stats)> {
        let (_, (path, output)) = Capture::create(store, RATE)?;
        let (tx, rx) = bounded(64);
        let stats = std::thread::scope(|scope| {
            let path = &path;
            // The writer owns its end of the channel, as in a recording.
            let writer = scope.spawn(move || write_recording(&rx, output, path, most, None, signals, Duration::from_millis(50)));
            for block in blocks {
                signals.deliver(&tx, block.clone());
                std::thread::sleep(Duration::from_millis(5));
            }
            let deadline = Instant::now() + Duration::from_secs(10);
            while keep_open && !signals.lost.load(Ordering::Relaxed) {
                assert!(Instant::now() < deadline, "The silence went unnoticed");
                std::thread::sleep(Duration::from_millis(5));
            }
            drop(tx);
            writer.join().expect("writer")
        })?;
        Ok((u64::from(hound::WavReader::open(&path)?.duration()), stats))
    }

    #[test]
    fn the_longest_recording_ends_without_an_interruption() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let store = Store::new(dir.path().to_owned())?;
        // Blocks keep coming after the last one that fits.
        let signals = Signals::default();
        let (frames, stats) = written(&store, &vec![vec![0.1; 480]; 12], 4_800, &signals, false)?;
        assert_eq!((frames, stats.count), (4_800, 4_800));
        assert!(!signals.interrupted.load(Ordering::Relaxed) && !signals.lost.load(Ordering::Relaxed));
        // A writer that falls behind loses sound, and the recording says so but goes on.
        let (tx, _rx) = bounded(1);
        signals.deliver(&tx, vec![0.1; 480]);
        assert!(!signals.interrupted.load(Ordering::Relaxed));
        signals.deliver(&tx, vec![0.1; 480]);
        assert!(signals.interrupted.load(Ordering::Relaxed) && !signals.lost.load(Ordering::Relaxed));
        Ok(())
    }

    #[test]
    fn a_microphone_that_never_starts_times_out_but_silent_audio_is_valid() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let store = Store::new(dir.path().to_owned())?;
        let signals = Signals::default();
        let error = written(&store, &[], 48_000, &signals, true).err().context("Missing input must fail")?;
        assert!(error.is::<NoMicrophoneInput>());
        assert!(signals.lost.load(Ordering::Relaxed));
        assert!(recover_partials(&store).is_empty());
        let signals = Signals::default();
        let (frames, _) = written(&store, &[vec![0.0; 480]], 480, &signals, false)?;
        assert_eq!(frames, 480);
        assert!(!signals.lost.load(Ordering::Relaxed));
        Ok(())
    }

    #[test]
    fn a_microphone_that_falls_silent_is_lost_and_its_sound_kept() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let store = Store::new(dir.path().to_owned())?;
        let signals = Signals::default();
        let (frames, _) = written(&store, &vec![vec![0.1; 480]; 5], 48_000, &signals, true)?;
        assert_eq!(frames, 2_400);
        assert!(signals.interrupted.load(Ordering::Relaxed));
        Ok(())
    }

    #[test]
    fn empty_partial_recordings_are_removed() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let store = Store::new(dir.path().join("workspace"))?;
        let key = format!("recordings/{}.wav", Uuid::new_v4());
        let path = partial_path(&store, &key)?;
        std::mem::forget(PartialWriter::create(&path, RATE)?);
        assert!(recover_partials(&store).is_empty());
        assert!(!path.exists() && !store.path(&key)?.exists());
        Ok(())
    }
}

#[cfg(test)]
mod mix_tests {
    use super::*;
    use crate::model::{Effect, EffectKind, NoiseSetting};

    fn scene() -> Scene {
        let mut scene = Scene::new("Mix".into());
        scene.roles.push("Hero".into());
        scene.lines.push(Line { id: 1, character: "Hero".into(), start: 2.0, end: 4.0, ..Line::default() });
        scene
    }

    fn recorded(by: &str) -> Take {
        Take { asset: Some("recordings/take.wav".into()), id: Some("take".into()), recorded_by: Some(by.into()), ..Take::default() }
    }

    #[test]
    fn a_take_is_placed_with_its_volume_pan_delay_and_trim() -> Result<()> {
        let processed = Cached { file: Arc::new(Mutex::new(tempfile::tempfile()?)), frames: 48_000, level: 0.5, used: 0 };
        let mut scene = scene();
        let line = scene.lines[0].clone();
        let near = |a: Stereo, b: Stereo| (a[0] - b[0]).abs() < 1e-6 && (a[1] - b[1]).abs() < 1e-6;
        let mut take = Take { volume: 0.8, ..recorded("Ann") };
        // Centred, the leveled clip plays at its volume on both sides from the line start.
        let placed = place_take(&scene, &line, &take, &processed, 0.9);
        assert!(near(placed.gain, [0.36, 0.36]));
        assert_eq!((placed.offset, placed.frames, placed.role.as_deref()), (96_000, 48_000, Some("Hero")));
        // Panning fades only the opposite side, with equal power.
        for (pan, expected) in [(1.0, [0.0, 0.36]), (-1.0, [0.36, 0.0]), (0.5, [0.36 * 0.5f32.sqrt(), 0.36])] {
            take.pan = pan;
            assert!(near(place_take(&scene, &line, &take, &processed, 0.9).gain, expected), "pan {pan}");
        }
        // The actor's microphone delay moves it earlier, a trim later by what it cuts.
        scene.take_latency.insert("Ann".into(), 30.0);
        take.trim_start = Some(0.25);
        take.trim_end = Some(1.0);
        assert_eq!(place_take(&scene, &line, &take, &processed, 1.0).offset, (2.22f64 * 48_000.0).round() as i64);
        take.trim_enabled = false;
        assert_eq!(place_take(&scene, &line, &take, &processed, 1.0).offset, (1.97f64 * 48_000.0).round() as i64);
        // A dragged take starts where it was put; another actor's delay does not apply.
        take.audio_start = Some(1.5);
        take.recorded_by = Some("Bob".into());
        assert_eq!(place_take(&scene, &line, &take, &processed, 1.0).offset, 72_000);
        take.audio_start = Some(-0.5);
        assert_eq!(place_take(&scene, &line, &take, &processed, 1.0).offset, -24_000);
        Ok(())
    }

    /// `seconds` of a tone, 0.5 loud on the left and 0.25 on the right.
    fn tone(hertz: f64, seconds: f64) -> Result<Mixer> {
        let count = (seconds * f64::from(RATE)).round() as u64;
        Mixer::samples((0..count).map(|n| (std::f64::consts::TAU * hertz * n as f64 / f64::from(RATE)).sin() as f32).map(|value| [value * 0.5, value * 0.25]).collect())
    }

    /// Everything a device at `rate` gets.
    fn played(mut mixer: Mixer, from: f64, to: f64, speed: f64, rate: u32) -> Result<Vec<Stereo>> {
        let mut out = Vec::new();
        let ended = render_feed(&mut mixer, from, to, speed, rate, |block| {
            assert!(!block.is_empty());
            out.extend(block);
            true
        })?;
        assert!(ended);
        Ok(out)
    }

    #[test]
    fn playback_at_another_device_rate_is_clean_and_exactly_as_long() -> Result<()> {
        for rate in [16_000u32, 32_000, 44_100, 88_200, 96_000, 192_000] {
            for hertz in [1_000.0, 6_000.0] {
                // The feed starts inside the sound, as after a seek.
                let out = played(tone(hertz, 1.0)?, 0.25, 0.8, 1.0, rate)?;
                assert_eq!(out.len() as u64, u64::from(rate) * 55 / 100, "{rate} Hz");
                let (mut signal, mut noise) = (0.0, 0.0);
                for (k, [left, right]) in out.iter().enumerate().skip(400).take(out.len() - 800) {
                    let ideal = (std::f64::consts::TAU * hertz * (0.25 + k as f64 / f64::from(rate))).sin() * 0.5;
                    signal += ideal * ideal;
                    noise += (f64::from(*left) - ideal).powi(2);
                    assert!((left * 0.5 - right).abs() < 1e-6);
                }
                let snr = 10.0 * (signal / noise).log10();
                assert!(snr > 70.0, "{hertz} Hz at {rate} Hz: {snr:.1} dB");
            }
        }
        // What the device cannot play is left out instead of folded back.
        let out = played(tone(11_000.0, 0.5)?, 0.0, 0.5, 1.0, 16_000)?;
        let level = out[200..out.len() - 200].iter().map(|[left, _]| left.abs()).fold(0.0, f32::max);
        assert!(level < 1e-3, "{level}");
        Ok(())
    }

    #[test]
    fn playback_at_the_project_rate_is_untouched_and_a_replaced_feed_stops() -> Result<()> {
        let mut mixer = tone(1_000.0, 0.5)?;
        let mut expected = vec![[0.0; 2]; 12_000];
        mixer.render(4_800, &mut expected)?;
        assert_eq!(played(mixer.clone(), 0.1, 0.35, 1.0, RATE)?, expected);
        // Half speed lasts twice as long at every rate, up to one step of the stretcher.
        let half = |rate| played(mixer.clone(), 0.0, 0.5, 0.5, rate).map(|out| out.len());
        let (own, other) = (half(RATE)?, half(44_100)?);
        assert!((48_000..=48_000 + WSOLA_HOP).contains(&own), "{own}");
        assert_eq!(other, own * 441 / 480);
        let mut blocks = 0;
        let ended = render_feed(&mut mixer, 0.0, 0.5, 1.0, 44_100, |_| {
            blocks += 1;
            blocks < 2
        })?;
        assert!(!ended && blocks == 2);
        Ok(())
    }

    #[test]
    fn processing_depends_on_sound_settings_but_not_on_the_mix() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let store = Store::new(dir.path().to_path_buf())?;
        let mut scene = scene();
        let line = scene.lines[0].clone();
        let base = recorded("Ann");
        let key = |scene: &Scene, take: &Take, normalize: bool| take_key(scene, &store, &line, take, normalize).expect("key").expect("recorded");
        let plain = key(&scene, &base, false);
        assert!(take_key(&scene, &store, &line, &Take::default(), false)?.is_none());
        // Volume, pan, placement and delay are applied while mixing: the processed take is reused.
        scene.take_latency.insert("Ann".into(), 40.0);
        for take in [
            Take { volume: 0.2, pan: -1.0, ..base.clone() },
            Take { audio_start: Some(9.0), recorded_start: Some(8.0), ..base.clone() },
            Take { trim_start: Some(0.1), trim_end: Some(0.9), trim_enabled: false, ..base.clone() },
            Take { effects: Some(vec![Effect { enabled: false, ..Effect::new(EffectKind::Cave) }]), ..base.clone() },
        ] {
            assert_eq!(key(&scene, &take, false), plain);
        }
        // Trim, pitch, each effect's amount and leveling change the processed sound.
        let echo = |amount: f32| Take { effects: Some(vec![Effect { id: "echo".into(), amount, ..Effect::new(EffectKind::Echo) }]), ..base.clone() };
        let variants = [
            key(&scene, &Take { trim_start: Some(0.1), trim_end: Some(0.9), ..base.clone() }, false),
            key(&scene, &Take { pitch: 2.0, pitch_mode: crate::model::PitchMode::Override, ..base.clone() }, false),
            key(&scene, &echo(1.0), false),
            key(&scene, &echo(0.5), false),
            key(&scene, &base, true),
        ];
        assert!(variants.iter().all(|variant| *variant != plain));
        assert_ne!(variants[2], variants[3]);
        // Noise reduction follows the recording's author, and only when it does something.
        for (actor, setting) in [("Bob", NoiseSetting { enabled: true, strength: 0.6 }), ("Ann", NoiseSetting { enabled: false, strength: 0.6 }), ("Ann", NoiseSetting { enabled: true, strength: 0.0 })] {
            scene.noise_reduction.actors.insert(actor.into(), setting);
            assert_eq!(noise_strength(&scene, &base), None);
            assert_eq!(key(&scene, &base, false), plain);
        }
        scene.noise_reduction.actors.insert("Ann".into(), NoiseSetting { enabled: true, strength: 0.25 });
        assert_eq!(noise_strength(&scene, &base), Some(0.25));
        assert_eq!(noise_strength(&scene, &Take { recorded_by: Some("Bob".into()), ..base.clone() }), Some(0.6));
        assert_eq!(noise_strength(&scene, &Take { recorded_by: None, ..base.clone() }), None);
        assert_ne!(key(&scene, &base, false), plain);
        Ok(())
    }

    #[test]
    fn noise_reduction_keeps_every_length_and_bypasses_at_zero() {
        // Partial frames, one frame, just over a frame and the network delay itself.
        for length in [1, 99, 480, 481, 960, 4_801] {
            let dry: Vec<Stereo> = (0..length).map(|index| [(index as f32 * 0.07).sin() * 0.1, (index as f32 * 0.13).cos() * 0.2]).collect();
            let mut wet = dry.clone();
            denoise(&mut wet, 1.0);
            assert_eq!(wet.len(), length);
            assert!(wet.iter().flatten().all(|sample| sample.is_finite()));
            let mut bypassed = dry.clone();
            denoise(&mut bypassed, 0.0);
            assert_eq!(bypassed, dry, "{length} samples");
        }
        let mut nothing: Vec<Stereo> = Vec::new();
        denoise(&mut nothing, 1.0);
        assert!(nothing.is_empty());
    }

    fn stored_wav(store: &Store, recording: bool) -> Result<String> {
        let (name, mut temp) = store.allocate("wav", recording)?;
        {
            let spec = hound::WavSpec { channels: 1, sample_rate: RATE, bits_per_sample: 16, sample_format: hound::SampleFormat::Int };
            let mut writer = hound::WavWriter::new(temp.as_file_mut(), spec)?;
            for index in 0..4_800 {
                writer.write_sample(((index % 48) as i16 - 24) * 300)?;
            }
            writer.finalize()?;
        }
        store.commit(&name, temp)?;
        Ok(name)
    }

    #[test]
    fn mute_solo_volume_and_offsets_shape_the_mix_and_the_stems() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let store = Store::new(dir.path().to_path_buf())?;
        let mut scene = scene();
        scene.media.original = Some(stored_wav(&store, false)?);
        scene.media.backing = Some(stored_wav(&store, false)?);
        scene.lines[0].take = Take { volume: 0.5, ..recorded("Ann") };
        scene.lines[0].take.asset = Some(stored_wav(&store, true)?);
        scene.mix.original = crate::model::Channel { volume: 1.5, offset: -1.42, ..Default::default() };
        scene.mix.backing.volume = 0.25;
        scene.mix.auto_duck_enabled = false;
        // (original, backing, dub) gains as mixed; a missing channel is absent.
        let gains = |scene: &Scene, role: Option<&str>| -> Result<Vec<(Option<String>, f32, i64)>> {
            let mixer = Mixer::prepare(scene, &store, None, role)?;
            Ok(mixer.sources.iter().map(|source| (source.role.clone(), source.gain[0], source.offset)).collect())
        };
        assert_eq!(gains(&scene, None)?, [(None, 1.5, -68_160), (None, 0.25, 0), (Some("Hero".into()), 0.5, 96_000)]);
        // Solo keeps only the soloed channels; a muted one is left out altogether.
        scene.mix.dub.solo = true;
        assert_eq!(gains(&scene, None)?, [(Some("Hero".into()), 0.5, 96_000)]);
        scene.mix.backing.solo = true;
        scene.mix.dub.muted = true;
        assert_eq!(gains(&scene, None)?, [(None, 0.25, 0)]);
        // A solo on a channel the scene does not have silences nothing.
        scene.mix = Mix { auto_duck_enabled: false, ..Mix::default() };
        scene.media.backing = None;
        scene.mix.backing.solo = true;
        assert_eq!(gains(&scene, None)?.len(), 2);
        // Character stems hold only that role's takes at the dub volume, whatever is muted.
        scene.mix.dub = crate::model::Channel { volume: 0.8, muted: true, ..Default::default() };
        assert_eq!(gains(&scene, Some("Hero"))?, [(Some("Hero".into()), 0.4, 96_000)]);
        assert!(gains(&scene, Some("Nobody"))?.is_empty());
        Ok(())
    }
}
