use crate::{
    archive::{self, Store},
    model::{Line, Mix, Quality, Scene, Take, timestamp_ms},
};
use anyhow::{Context, Result, bail, ensure};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use crossbeam_channel::{Receiver, Sender, bounded};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::Path;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering},
};
use std::time::{Duration, Instant};
use symphonia::core::{
    audio::SampleBuffer, codecs::DecoderOptions, errors::Error, formats::FormatOptions,
    io::MediaSourceStream, meta::MetadataOptions, probe::Hint,
};
use uuid::Uuid;

pub const RATE: u32 = 48_000;
pub const BLOCK: usize = 4096;
pub type Stereo = [f32; 2];

pub fn decode(path: &Path, mut consume: impl FnMut(Stereo) -> Result<()>) -> Result<u64> {
    let mut hint = Hint::new();
    if let Some(ext) = archive::extension(path) {
        hint.with_extension(&ext);
    }
    let media = MediaSourceStream::new(Box::new(File::open(path)?), Default::default());
    let mut format = symphonia::default::get_probe()
        .format(
            &hint,
            media,
            &FormatOptions::default(),
            &MetadataOptions::default(),
        )?
        .format;
    let (id, mut decoder) = format
        .tracks()
        .iter()
        .find_map(|track| {
            symphonia::default::get_codecs()
                .make(&track.codec_params, &DecoderOptions::default())
                .ok()
                .map(|decoder| (track.id, decoder))
        })
        .context("No supported audio track")?;
    let mut written = 0;
    let mut phase = 0;
    loop {
        let packet = match format.next_packet() {
            Ok(packet) => packet,
            Err(Error::IoError(error)) if error.kind() == std::io::ErrorKind::UnexpectedEof => {
                break;
            }
            Err(error) => return Err(error.into()),
        };
        if packet.track_id() != id {
            continue;
        }
        let decoded = decoder.decode(&packet)?;
        let spec = *decoded.spec();
        ensure!(
            spec.rate > 0 && spec.channels.count() > 0,
            "Invalid audio track"
        );
        let mut samples = SampleBuffer::<f32>::new(decoded.capacity() as u64, spec);
        samples.copy_interleaved_ref(decoded);
        for frame in samples.samples().chunks_exact(spec.channels.count()) {
            let stereo = [frame[0], frame.get(1).copied().unwrap_or(frame[0])]
                .map(|v| if v.is_finite() { v } else { 0.0 });
            phase += RATE;
            while phase >= spec.rate {
                phase -= spec.rate;
                consume(stereo)?;
                written += 1;
            }
        }
    }
    Ok(written)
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

/// Repairs the recordings a crash left unfinished and names them like finished ones; empty
/// ones are deleted.
pub fn recover_partials(store: &Store) -> Vec<Recovered> {
    let mut found = Vec::new();
    let Ok(files) = std::fs::read_dir(store.root().join("recordings")) else {
        return found;
    };
    for file in files.flatten() {
        let name = file.file_name().to_string_lossy().into_owned();
        let Some(id) = name.strip_suffix(PARTIAL) else { continue };
        let key = format!("recordings/{id}.wav");
        let (Ok(target), Ok(path), Ok(note_path)) = (store.path(&key), partial_path(store, &key), partial_note(store, &key)) else {
            continue;
        };
        // Files that cannot be read now are left for a later start.
        let Ok(frames) = repair_wav(&path) else { continue };
        let rate = hound::WavReader::open(&path).map(|reader| reader.spec().sample_rate).unwrap_or(RATE).max(1);
        let note = std::fs::read(&note_path).ok();
        if frames == 0 {
            let _ = std::fs::remove_file(&path);
            let _ = std::fs::remove_file(&note_path);
            continue;
        }
        if target.exists() || std::fs::rename(&path, &target).is_err() {
            continue;
        }
        let _ = std::fs::remove_file(&note_path);
        found.push(Recovered { key, duration: frames as f64 / f64::from(rate), note });
    }
    found
}

pub struct Capture {
    stream: cpal::Stream,
    path: std::path::PathBuf,
    worker: std::thread::JoinHandle<Result<(Quality, Option<(f64, f64)>, Instant)>>,
    pub started: Instant,
    first: Arc<std::sync::OnceLock<Instant>>,
    error: Arc<AtomicBool>,
    level: Arc<AtomicU32>,
}

impl Capture {
    /// Peak input level since the previous call, for the live meter.
    pub fn level(&self) -> f32 {
        f32::from_bits(self.level.swap(0, Ordering::Relaxed))
    }

    pub fn start(store: &Store, microphone: &str, gain: f32) -> Result<(String, Self)> {
        let device = device(true, microphone)?;
        let supported = device.default_input_config()?;
        let config = supported.config();
        let channels = usize::from(config.channels);
        let rate = config.sample_rate.0;
        let name = format!("recordings/{}.wav", Uuid::new_v4());
        let path = partial_path(store, &name)?;
        std::fs::create_dir_all(archive::parent(&path))?;
        let mut output = PartialWriter::create(&path, rate)?;
        let (tx, rx) = bounded::<Vec<f32>>(64);
        let error = Arc::new(AtomicBool::new(false));
        let first = Arc::new(std::sync::OnceLock::new());
        let level = Arc::new(AtomicU32::new(0));
        macro_rules! input {
            ($ty:ty, $convert:expr) => {{
                let meter = level.clone();
                let stream_error = error.clone();
                let callback_error = error.clone();
                let first = first.clone();
                device.build_input_stream(
                    &config,
                    move |data: &[$ty], info| {
                        let stamp = info.timestamp();
                        let timestamp = Instant::now();
                        let _ = first.set(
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
                        if peak > f32::from_bits(meter.load(Ordering::Relaxed)) {
                            meter.store(peak.to_bits(), Ordering::Relaxed);
                        }
                        if tx.try_send(mono).is_err() {
                            callback_error.store(true, Ordering::Relaxed);
                        }
                    },
                    move |_| {
                        stream_error.store(true, Ordering::Relaxed);
                    },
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
        let worker_first = first.clone();
        let worker_error = error.clone();
        let worker_path = path.clone();
        let worker = std::thread::spawn(move || {
            let mut stats = Stats::default();
            let mut failed = false;
            while let Ok(data) = rx.recv() {
                // A full disk keeps what was captured so far.
                if output.write(&data).is_err() {
                    failed = true;
                    break;
                }
                for &sample in &data {
                    stats.add(sample);
                }
                if stats.count >= u64::from(rate) * 215 {
                    break;
                }
            }
            if output.finalize().is_err() || failed {
                worker_error.store(true, Ordering::Relaxed);
                let frames = repair_wav(&worker_path).unwrap_or(0);
                stats.count = stats.count.min(frames);
            }
            ensure!(stats.count > 0, "Microphone returned no samples");
            File::options().write(true).open(&worker_path)?.sync_all()?;
            let trim = stats.trim(rate);
            Ok((
                stats.quality(rate),
                trim,
                *worker_first.get().unwrap_or(&started),
            ))
        });
        Ok((
            name,
            Self {
                stream,
                path,
                worker,
                started,
                first,
                error,
                level,
            },
        ))
    }

    pub fn first_frame(&self) -> Option<Instant> {
        self.first.get().copied()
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
        let (quality, trim, first) = self
            .worker
            .join()
            .map_err(|_| anyhow::anyhow!("Capture worker failed"))??;
        let target = store.path(&key)?;
        ensure!(!target.exists(), "Recording already exists");
        std::fs::rename(&self.path, &target)?;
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
            self.error.load(Ordering::Relaxed),
        ))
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

impl Mixer {
    pub fn prepare(
        scene: &Scene,
        store: &Store,
        monitor: Option<&Mix>,
        role: Option<&str>,
    ) -> Result<Self> {
        let mix = monitor.unwrap_or(&scene.mix);
        let original = scene.original_audio();
        let backing = scene.backing_audio();
        let solo = (original.is_some() && mix.original.solo)
            || (backing.is_some() && mix.backing.solo)
            || mix.dub.solo;
        let gain = |channel: &crate::model::Channel| {
            if channel.muted || (solo && !channel.solo) {
                0.0
            } else {
                channel.volume
            }
        };
        let mut sources = Vec::new();
        if role.is_none() {
            for (asset, channel) in [(original, &mix.original), (backing, &mix.backing)] {
                if let Some(asset) = asset.filter(|_| gain(channel) > 0.0) {
                    let path = store.path(asset)?;
                    match source_from_file(&path, channel.offset, [gain(channel); 2]) {
                        Ok(source) => sources.push(source),
                        Err(_)
                            if scene.media.video.as_deref() == Some(asset)
                                && scene.media.video_has_audio.is_none() => {}
                        Err(error) => {
                            return Err(error).with_context(|| format!("Decoding {asset}"));
                        }
                    }
                }
            }
        }
        let dub_gain = if role.is_some() {
            mix.dub.volume
        } else {
            gain(&mix.dub)
        };
        let mut intervals = Vec::new();
        if dub_gain > 0.0 {
            for line in scene
                .lines
                .iter()
                .filter(|line| role.is_none_or(|role| line.character == role))
            {
                if let Some(mut source) = prepare_take(
                    scene,
                    store,
                    line,
                    &line.take,
                    dub_gain,
                    mix.normalize_voices,
                )? {
                    let start = source.offset as f64 / f64::from(RATE);
                    intervals.push((start, start + source.frames as f64 / f64::from(RATE)));
                    source.role = Some(line.character.clone());
                    sources.push(source);
                }
            }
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

    pub fn reference(path: &Path, offset: f64) -> Result<Self> {
        Ok(Self {
            sources: vec![source_from_file(path, offset, [1.0; 2])?],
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
        let mut source = prepare_take(scene, store, line, take, 1.0, scene.mix.normalize_voices)?
            .context("No take")?;
        source.offset = 0;
        Ok(Self {
            sources: vec![source],
            intervals: Vec::new(),
            duck_amount: 0.0,
            scratch: Vec::new(),
            duck: Vec::new(),
        })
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
        let first = (from * f64::from(RATE)).round() as u64;
        let end = (to * f64::from(RATE)).round() as u64;
        ensure!(
            end > first && (end - first) * 4 < u64::from(u32::MAX) - 64,
            "Invalid WAV range or RIFF size limit"
        );
        let mut writer = hound::WavWriter::new(
            file,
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

pub fn pcm16(sample: f32) -> i16 {
    (sample.clamp(-1.0, 1.0) * 32767.0).round() as i16
}

fn write_frame(file: &mut impl Write, sample: Stereo) -> std::io::Result<()> {
    let mut bytes = [0; 8];
    bytes[..4].copy_from_slice(&sample[0].to_le_bytes());
    bytes[4..].copy_from_slice(&sample[1].to_le_bytes());
    file.write_all(&bytes)
}

fn source_from_file(path: &Path, offset: f64, gain: Stereo) -> Result<Source> {
    let mut file = tempfile::tempfile()?;
    let frames = {
        let mut stream = std::io::BufWriter::with_capacity(256 * 1024, &mut file);
        let frames = match decode(path, |sample| Ok(write_frame(&mut stream, sample)?)) {
            Ok(frames) => frames,
            Err(error) => {
                drop(stream);
                file.set_len(0)?;
                file.seek(SeekFrom::Start(0))?;
                let mut fallback = std::io::BufWriter::with_capacity(256 * 1024, &mut file);
                let frames = crate::media::decode_audio(path, |sample| {
                    Ok(write_frame(&mut fallback, sample)?)
                })
                .with_context(|| format!("{error:#}"))?;
                fallback.flush()?;
                drop(fallback);
                return Ok(Source {
                    file: Arc::new(Mutex::new(file)),
                    frames,
                    offset: (offset * f64::from(RATE)).round() as i64,
                    gain,
                    role: None,
                });
            }
        };
        stream.flush()?;
        frames
    };
    Ok(Source {
        file: Arc::new(Mutex::new(file)),
        frames,
        offset: (offset * f64::from(RATE)).round() as i64,
        gain,
        role: None,
    })
}

fn prepare_take(
    scene: &Scene,
    store: &Store,
    line: &Line,
    take: &Take,
    channel_gain: f32,
    normalize: bool,
) -> Result<Option<Source>> {
    let Some(asset) = &take.asset else {
        return Ok(None);
    };
    let file = store.path(asset)?;
    let mut audio = Vec::new();
    let mut collect = |sample: Stereo| {
        ensure!(
            audio.len() < RATE as usize * 600,
            "Individual take exceeds ten minutes"
        );
        audio.push(sample);
        Ok(())
    };
    if decode(&file, &mut collect).is_err() {
        audio.clear();
        crate::media::decode_audio(&file, |sample| {
            ensure!(
                audio.len() < RATE as usize * 600,
                "Individual take exceeds ten minutes"
            );
            audio.push(sample);
            Ok(())
        })?;
    }
    let mut start = take.audio_start.unwrap_or(line.start);
    start -= take
        .recorded_by
        .as_ref()
        .and_then(|name| scene.take_latency.get(name))
        .copied()
        .unwrap_or(0.0)
        / 1000.0;
    if take.trim_enabled
        && let (Some(from), Some(to)) = (take.trim_start, take.trim_end)
    {
        let lo = ((from * f64::from(RATE)) as usize).min(audio.len());
        let hi = ((to * f64::from(RATE)) as usize).min(audio.len());
        audio = audio[lo..hi.max(lo)].to_vec();
        start += from;
    }
    ensure!(!audio.is_empty(), "Take audio is empty");
    if let Some(noise) = take
        .recorded_by
        .as_ref()
        .and_then(|name| scene.noise_reduction.actors.get(name))
        .filter(|setting| setting.enabled && setting.strength > 0.0)
    {
        denoise(&mut audio, noise.strength);
    }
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
    let inferred = if normalize { crate::loudness::gain(crate::loudness::level(&audio, RATE)) } else { 1.0 };
    let base = channel_gain * take.volume * inferred;
    let gain = [
        base * (1.0 - take.pan.max(0.0)).sqrt(),
        base * (1.0 + take.pan.min(0.0)).sqrt(),
    ];
    let frames = audio.len() as u64;
    let mut file = tempfile::tempfile()?;
    {
        let mut stream = std::io::BufWriter::new(&mut file);
        for frame in audio {
            write_frame(&mut stream, frame)?;
        }
        stream.flush()?;
    }
    Ok(Some(Source {
        file: Arc::new(Mutex::new(file)),
        frames,
        offset: (start * f64::from(RATE)).round() as i64,
        gain,
        role: Some(line.character.clone()),
    }))
}

fn denoise(audio: &mut [Stereo], strength: f32) {
    let mut state = nnnoiseless::DenoiseState::new();
    let mut input = [0.0; nnnoiseless::DenoiseState::FRAME_SIZE];
    let mut output = input;
    let size = input.len();
    let mut last = vec![0.0; audio.len()];
    let len = audio.len();
    for (block_index, index) in (0..len + size).step_by(size).enumerate() {
        input.fill(0.0);
        for (dst, frame) in input.iter_mut().zip(audio.iter().skip(index)) {
            *dst = (frame[0] + frame[1]) * 16384.0;
        }
        state.process_frame(&mut output, &input);
        if block_index > 0 {
            for (dst, sample) in last.iter_mut().skip(index - size).zip(output) {
                *dst = sample / 32768.0;
            }
        }
    }
    for (frame, wet) in audio.iter_mut().zip(last) {
        let delta = (wet - (frame[0] + frame[1]) * 0.5) * strength;
        frame[0] += delta;
        frame[1] += delta;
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

pub struct Output {
    _stream: cpal::Stream,
    frames: Arc<AtomicU64>,
    done: Arc<AtomicBool>,
    rx_error: Receiver<String>,
    rate: u32,
    volume: Arc<AtomicU32>,
    speed: f64,
}

impl Output {
    pub fn start(mixer: Mixer, from: f64, to: f64, destination: &str) -> Result<Self> {
        Self::start_at(mixer, from, to, destination, 1.0)
    }

    /// Plays `from..to` at `speed` times real time, keeping the pitch.
    pub fn start_at(
        mut mixer: Mixer,
        from: f64,
        to: f64,
        destination: &str,
        speed: f64,
    ) -> Result<Self> {
        let speed = speed.clamp(0.25, 4.0);
        let device = device(false, destination)?;
        let supported = device.default_output_config()?;
        let config = supported.config();
        let channels = usize::from(config.channels);
        let rate = config.sample_rate.0;
        let (tx, rx) = bounded::<Vec<Stereo>>(6);
        let (tx_error, rx_error) = bounded(4);
        let frames = Arc::new(AtomicU64::new(0));
        let done = Arc::new(AtomicBool::new(false));
        let callback_frames = frames.clone();
        let callback_done = done.clone();
        let volume = Arc::new(AtomicU32::new(1.0f32.to_bits()));
        let callback_volume = volume.clone();
        let errors = tx_error.clone();
        let mut block = Vec::new();
        let mut cursor = 0;
        let mut provide = move || {
            if cursor >= block.len() {
                match rx.try_recv() {
                    Ok(next) => {
                        block = next;
                        cursor = 0;
                    }
                    Err(crossbeam_channel::TryRecvError::Disconnected) => {
                        callback_done.store(true, Ordering::Relaxed);
                        return [0.0; 2];
                    }
                    Err(crossbeam_channel::TryRecvError::Empty) => return [0.0; 2],
                }
            }
            let frame = block[cursor];
            cursor += 1;
            callback_frames.fetch_add(1, Ordering::Relaxed);
            frame
        };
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
        let start = (from * f64::from(RATE)).round() as u64;
        let stop = (to * f64::from(RATE)).round() as u64;
        let mut send = move |tx: Sender<Vec<Stereo>>| -> Result<()> {
            let mut position = start;
            let mut phase = 0;
            let mut buffer = vec![[0.0, 0.0]; BLOCK];
            let mut stretch = (speed != 1.0).then(|| Wsola::new(speed));
            let mut emit = |samples: &[Stereo]| -> bool {
                let mut output =
                    Vec::with_capacity(samples.len() * rate.max(RATE) as usize / RATE as usize + 1);
                for &sample in samples {
                    phase += rate;
                    while phase >= RATE {
                        phase -= RATE;
                        output.push(sample);
                    }
                }
                output.is_empty() || tx.send(output).is_ok()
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
                            if !emit(&hop) {
                                break;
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
                    if !emit(&buffer[..count]) {
                        break;
                    }
                    position += count as u64;
                }
            }
            Ok(())
        };
        std::thread::spawn(move || {
            if let Err(error) = send(tx) {
                let _ = tx_error.try_send(format!("{error:#}"));
            }
        });
        stream.play()?;
        Ok(Self {
            _stream: stream,
            frames,
            done,
            rx_error,
            rate,
            volume,
            speed,
        })
    }
    pub fn set_volume(&self, gain: f32) {
        self.volume
            .store(gain.clamp(0.0, 1.0).to_bits(), Ordering::Relaxed);
    }
    /// Media time played so far, scaled by the playback speed.
    pub fn elapsed(&self) -> Duration {
        Duration::from_secs_f64(
            self.frames.load(Ordering::Relaxed) as f64 / f64::from(self.rate) * self.speed,
        )
    }
    pub fn done(&self) -> bool {
        self.done.load(Ordering::Relaxed)
    }
    pub fn error(&self) -> Option<String> {
        self.rx_error.try_recv().ok()
    }
}

#[cfg(test)]
mod capture_tests {
    use super::*;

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
        assert!(!path.exists() && !partial_note(&store, &key)?.exists());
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
