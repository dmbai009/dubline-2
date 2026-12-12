use crate::{
    archive::{self, Store},
    model::{Effect, EffectKind, Line, Mix, Quality, Scene, Take, timestamp_ms},
};
use anyhow::{Context, Result, bail, ensure};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use crossbeam_channel::{Receiver, Sender, bounded};
use std::f32::consts::TAU;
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
use tempfile::NamedTempFile;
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

pub struct Capture {
    stream: cpal::Stream,
    worker: std::thread::JoinHandle<Result<(NamedTempFile, Quality, Option<(f64, f64)>, Instant)>>,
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
        let (name, temp) = store.allocate("wav", true)?;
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
        let worker = std::thread::spawn(move || {
            let mut temp = temp;
            let mut writer = hound::WavWriter::new(
                temp.as_file_mut(),
                hound::WavSpec {
                    channels: 1,
                    sample_rate: rate,
                    bits_per_sample: 16,
                    sample_format: hound::SampleFormat::Int,
                },
            )?;
            let mut stats = Stats::default();
            while let Ok(data) = rx.recv() {
                for sample in data {
                    stats.add(sample);
                    writer.write_sample((sample.clamp(-1.0, 1.0) * 32767.0) as i16)?;
                }
                if stats.count >= u64::from(rate) * 215 {
                    break;
                }
            }
            writer.finalize()?;
            ensure!(stats.count > 0, "Microphone returned no samples");
            let trim = stats.trim(rate);
            Ok((
                temp,
                stats.quality(rate),
                trim,
                *worker_first.get().unwrap_or(&started),
            ))
        });
        Ok((
            name,
            Self {
                stream,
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
        let (temp, quality, trim, first) = self
            .worker
            .join()
            .map_err(|_| anyhow::anyhow!("Capture worker failed"))??;
        store.commit(&key, temp)?;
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
    for effect in scene
        .effects_for(line, take)
        .iter()
        .filter(|effect| effect.enabled && effect.amount > 0.0)
    {
        process(&mut audio, effect);
    }
    let rms = (audio
        .iter()
        .map(|[l, r]| f64::from(l * l + r * r))
        .sum::<f64>()
        / (2 * audio.len()) as f64)
        .sqrt() as f32;
    let inferred = if normalize && rms > 0.008 {
        (0.14 / rms).clamp(0.4, 2.2)
    } else {
        1.0
    };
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

fn process(audio: &mut Vec<Stereo>, effect: &Effect) {
    let p = &effect.parameters;
    let wet = effect.amount;
    match effect.kind {
        EffectKind::Pitch => pitch(audio, p.semitones.unwrap_or_default()),
        EffectKind::Monster => {
            pitch(audio, -6.0 * wet);
            tone(audio, 1300.0, 65.0, 1.8, wet);
        }
        EffectKind::BehindDoor => tone(audio, 560.0, 75.0, 1.0, wet),
        EffectKind::Megaphone => tone(audio, 3900.0, 610.0, 4.0, wet),
        EffectKind::Telephone => tone(audio, 3000.0, 350.0, 1.6, wet),
        EffectKind::Radio => tone(audio, 2400.0, 430.0, 2.4, wet),
        EffectKind::Robot => {
            for (index, frame) in audio.iter_mut().enumerate() {
                let ring = (TAU * 47.0 * index as f32 / RATE as f32).sin();
                for sample in frame {
                    *sample *= 1.0 - wet + wet * (0.35 + 0.75 * ring);
                }
            }
        }
        EffectKind::Echo => echo(
            audio,
            p.delay.unwrap_or(0.22),
            p.feedback.unwrap_or(0.35),
            wet,
        ),
        EffectKind::Thoughts => {
            tone(audio, 5100.0, 200.0, 1.0, wet);
            echo(audio, 0.108, 0.46, wet * 0.37);
        }
        EffectKind::Cave => {
            echo(audio, 0.15, 0.54, wet * 0.43);
            echo(audio, 0.087, 0.32, wet * 0.28);
        }
        EffectKind::Equalizer => {
            for (hz, gain) in [120.0, 400.0, 1200.0, 3500.0, 9000.0]
                .into_iter()
                .zip(p.gains.unwrap_or_default())
            {
                equalizer(audio, hz, gain);
            }
        }
    }
}

fn tone(audio: &mut [Stereo], low_cutoff: f32, high_cutoff: f32, drive: f32, wet: f32) {
    let low_alpha = 1.0 - (-TAU * low_cutoff / RATE as f32).exp();
    let high_alpha = 1.0 - (-TAU * high_cutoff / RATE as f32).exp();
    let mut low = [0.0; 2];
    let mut dc = [0.0; 2];
    for frame in audio {
        for ch in 0..2 {
            low[ch] += low_alpha * (frame[ch] - low[ch]);
            dc[ch] += high_alpha * (low[ch] - dc[ch]);
            let processed = ((low[ch] - dc[ch]) * drive).tanh() * 1.25;
            frame[ch] += (processed - frame[ch]) * wet;
        }
    }
}

fn echo(audio: &mut Vec<Stereo>, delay: f32, feedback: f32, wet: f32) {
    let skip = (delay * RATE as f32) as usize;
    let decay = if feedback > 0.0 {
        (0.005f32.ln() / feedback.ln()).ceil() as usize
    } else {
        1
    };
    audio.resize(audio.len() + skip * decay, [0.0; 2]);
    let mut ring = vec![[0.0; 2]; skip];
    for (index, frame) in audio.iter_mut().enumerate() {
        let prior = &mut ring[index % skip];
        for ch in 0..2 {
            let tap = prior[ch];
            prior[ch] = frame[ch] + tap * feedback;
            frame[ch] += tap * wet;
        }
    }
}

fn equalizer(audio: &mut [Stereo], hz: f32, gain: f32) {
    if gain.abs() < 0.001 {
        return;
    }
    let a = 10.0f32.powf(gain / 40.0);
    let w = TAU * hz / RATE as f32;
    let alpha = w.sin() / 2.0;
    let a0 = 1.0 + alpha / a;
    let b = [
        (1.0 + alpha * a) / a0,
        -2.0 * w.cos() / a0,
        (1.0 - alpha * a) / a0,
    ];
    let a = [-2.0 * w.cos() / a0, (1.0 - alpha / a) / a0];
    let mut state = [[0.0; 2]; 2];
    for frame in audio {
        for (sample, state) in frame.iter_mut().zip(&mut state) {
            let out = b[0] * *sample + state[0];
            *state = [
                b[1] * *sample - a[0] * out + state[1],
                b[2] * *sample - a[1] * out,
            ];
            *sample = out;
        }
    }
}

fn pitch(audio: &mut Vec<Stereo>, semitones: f32) {
    if semitones.abs() < 0.001 {
        return;
    }
    let ratio = 2.0f64.powf(f64::from(semitones) / 12.0);
    let window = 2048usize;
    let hop = window / 4;
    let mut wet = vec![[0.0; 2]; audio.len()];
    let mut weights = vec![0.0; audio.len()];
    for anchor in (-(window as isize)..audio.len() as isize).step_by(hop) {
        let center = anchor as f64 + window as f64 / 2.0;
        for i in 0..window {
            let pos = anchor + i as isize;
            if pos < 0 || pos as usize >= audio.len() {
                continue;
            }
            let source = center + (pos as f64 - center) * ratio;
            if source < 0.0 || source >= audio.len().saturating_sub(1) as f64 {
                continue;
            }
            let left = source as usize;
            let f = source.fract() as f32;
            let weight = 0.5 - 0.5 * (TAU * i as f32 / window as f32).cos();
            let frame = &mut wet[pos as usize];
            for ch in 0..2 {
                frame[ch] += (audio[left][ch] * (1.0 - f) + audio[left + 1][ch] * f) * weight;
            }
            weights[pos as usize] += weight;
        }
    }
    for (frame, weight) in wet.iter_mut().zip(weights) {
        if weight > 0.0001 {
            frame[0] /= weight;
            frame[1] /= weight;
        }
    }
    *audio = wet;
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
