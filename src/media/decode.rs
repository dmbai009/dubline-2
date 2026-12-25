//! One way to decode audio for the whole app: the in-app engine (the demuxers of
//! [`super::demux`] and the decoders of [`super::audio`]) first, then Symphonia reading the
//! file itself and Media Foundation, all choosing the same container track.
//!
//! Backends sit behind [`AudioSource`], so another decoder can be added later
//! without touching the callers.
use super::AudioStream;
use super::codecs::{self, Codec, Reason, Track, Unsupported};
use crate::audio::{RATE, Stereo};
use anyhow::{Result, ensure};
use std::path::Path;
use std::sync::OnceLock;
use symphonia::core::{
    codecs::{audio::AudioDecoderOptions, registry::CodecRegistry},
    common::Tier,
    errors::Error,
    formats::{FormatOptions, FormatReader, probe::Hint},
    io::MediaSourceStream,
    meta::MetadataOptions,
};

/// Which audio track of a file to decode.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Pick {
    /// The first audio track in file order.
    #[default]
    First,
    /// A track by its container identifier (MP4 track ID, Matroska track
    /// number), or else by its position among the audio tracks.
    Track { id: u32, index: usize },
}

/// Chooses a track from `(container id, is audio)` pairs in file order.
pub(crate) fn select(tracks: &[(u32, bool)], pick: Pick) -> Option<usize> {
    let mut audio = tracks.iter().enumerate().filter(|(_, (_, audio))| *audio);
    match pick {
        Pick::First => audio.next().map(|(at, _)| at),
        Pick::Track { id, index } => {
            let audio: Vec<_> = audio.collect();
            audio
                .iter()
                .find(|(_, (track, _))| *track == id)
                .or_else(|| audio.get(index))
                .map(|(at, _)| *at)
        }
    }
}

/// What a backend made of a decode request.
#[derive(Debug)]
pub enum Outcome {
    /// Every frame was handed to the consumer.
    Decoded(u64),
    /// The backend cannot decode this track; nothing was consumed.
    Unsupported(Option<Codec>),
}

/// An audio decoder backend.
pub trait AudioSource: Sync {
    fn name(&self) -> &'static str;
    /// The audio tracks of a file in file order.
    fn streams(&self, path: &Path) -> Result<Vec<AudioStream>>;
    /// Whether the track can be decoded, without decoding it.
    fn supports(&self, path: &Path, pick: Pick) -> Outcome;
    /// Decodes the track to stereo at [`RATE`]. Errors after the first frame
    /// are final; a refusal before it lets the next backend try.
    fn decode(&self, path: &Path, pick: Pick, consume: &mut dyn FnMut(Stereo) -> Result<()>) -> Result<Outcome>;
}

/// The backends in the order they are tried.
fn backends() -> [&'static dyn AudioSource; 4] {
    // Symphonia reading the file itself covers audio files the demuxers do not read (MP3,
    // WAVE, Ogg, FLAC, ADTS). Low-rate AAC may be HE-AAC, whose SBR layer it would drop:
    // there Windows goes first.
    [&super::audio::Engine, &Symphonia { lenient: false }, &super::native::MediaFoundation, &Symphonia { lenient: true }]
}

/// Decodes one audio track of any supported file to stereo at [`RATE`].
pub fn decode(path: &Path, pick: Pick, mut consume: impl FnMut(Stereo) -> Result<()>) -> Result<u64> {
    let mut codec = None;
    for backend in backends() {
        match backend.decode(path, pick, &mut consume)? {
            Outcome::Decoded(frames) => return Ok(frames),
            Outcome::Unsupported(found) => codec = codec.or(found),
        }
    }
    Err(unsupported(path, codec))
}

/// Whether one audio track can be decoded here, naming its codec when not.
pub fn supports(path: &Path, pick: Pick) -> std::result::Result<(), Unsupported> {
    let mut codec = None;
    for backend in backends() {
        match backend.supports(path, pick) {
            Outcome::Decoded(_) => return Ok(()),
            Outcome::Unsupported(found) => codec = codec.or(found),
        }
    }
    Err(problem(codec))
}

/// The audio tracks of a file in file order: the in-app demuxers' list for the containers
/// they read. Otherwise Symphonia knows the container's track identifiers; Media Foundation
/// adds track names and covers the containers Symphonia cannot read.
pub fn streams(path: &Path) -> Result<Vec<AudioStream>> {
    if let Ok(streams) = super::audio::Engine.streams(path) {
        return Ok(streams);
    }
    let windows = super::native::MediaFoundation.streams(path);
    let own = Symphonia { lenient: true }.streams(path).unwrap_or_default();
    Ok(match windows {
        Ok(windows) if !windows.is_empty() => merge(own, windows),
        Ok(_) | Err(_) if !own.is_empty() => own,
        other => other?,
    })
}

/// Joins the two backends' lists of the same tracks.
fn merge(own: Vec<AudioStream>, windows: Vec<AudioStream>) -> Vec<AudioStream> {
    if own.len() != windows.len() {
        // The lists disagree: keep Windows' tracks, chosen by position only.
        return windows.into_iter().map(|stream| AudioStream { id: u32::MAX, ..stream }).collect();
    }
    own.into_iter()
        .zip(windows)
        .map(|(own, windows)| AudioStream {
            stream: windows.stream,
            language: if !own.language.is_empty() {
                own.language
            } else if windows.language.eq_ignore_ascii_case("und") {
                String::new()
            } else {
                windows.language
            },
            label: windows.label,
            // Windows names a few codecs Symphonia only knows as numbers.
            codec: if own.codec == "audio" { windows.codec } else { own.codec },
            channels: if own.channels == 0 { windows.channels } else { own.channels },
            ..own
        })
        .collect()
}

fn problem(codec: Option<Codec>) -> Unsupported {
    Unsupported {
        track: Track::Audio,
        codec: codec.unwrap_or_else(|| Codec { name: "an unknown codec".into(), tag: "audio".into(), extensions: &[] }),
        reason: Reason::NoDecoder,
        detail: String::new(),
    }
}

fn unsupported(path: &Path, codec: Option<Codec>) -> anyhow::Error {
    if codec.is_none() && !path.is_file() {
        return anyhow::anyhow!("Media file is unavailable");
    }
    problem(codec).into()
}

/// The sample rates sound can have. A header that claims another is damaged, and its filter
/// or its output would not fit in memory or on the disk.
pub(crate) const RATES: std::ops::RangeInclusive<u32> = 1_000..=768_000;

/// Converts any source rate to [`RATE`] (or to a sound device's rate) with a windowed-sinc
/// filter.
///
/// Output frame `k` sits at source time `k × rate / RATE`, so the first output is the first
/// input and nothing shifts in time. [`Resample::finish`] writes the frames held back for the
/// filter's look-ahead, making the total exactly `inputs × RATE / rate` (rounded down): as many
/// frames as the source lasts. A source already at [`RATE`] passes through untouched.
pub(crate) struct Resample {
    /// The rate of the output.
    to: u32,
    /// Frames handed to the consumer.
    pub written: u64,
    filter: Option<Filter>,
}

/// Source frames on each side of an output frame the kernel reaches when upsampling.
const HALF_WIDTH: usize = 32;
/// The passband as a share of the lower of the two Nyquist rates.
const CUTOFF: f64 = 0.91;
/// The Kaiser window's shape: about 80 dB of stopband.
const BETA: f64 = 8.0;
/// Most kernel phases kept; a ratio that needs more uses the nearest one.
const PHASES: u64 = 4096;

struct Filter {
    rate: u32,
    to: u32,
    /// Source frames on each side of an output frame.
    half: usize,
    /// Kernel phases: the source frame is cut in `phases` steps.
    phases: u64,
    /// `phases + 1` kernels of `2 × half` taps.
    kernels: Vec<f32>,
    /// Source frames from absolute index `start`; silence stands before the first.
    frames: Vec<Stereo>,
    start: i64,
    /// Source frames pushed.
    inputs: u64,
    /// Output frames written.
    outputs: u64,
}

impl Filter {
    fn new(rate: u32, to: u32) -> Self {
        let scale = (f64::from(to) / f64::from(rate)).min(1.0);
        let half = (HALF_WIDTH as f64 / scale).ceil() as usize;
        let phases = (u64::from(to) / gcd(u64::from(rate), u64::from(to))).min(PHASES);
        let cutoff = CUTOFF * scale;
        let taps = 2 * half;
        let peak = bessel0(BETA);
        let mut kernels = Vec::with_capacity((phases as usize + 1) * taps);
        for phase in 0..=phases {
            let fraction = phase as f64 / phases as f64;
            let first = kernels.len();
            for tap in 0..taps {
                // The source frame's distance from the output's time, in source frames.
                let x = tap as f64 + 1.0 - half as f64 - fraction;
                let edge = 1.0 - (x / half as f64).powi(2);
                let weight = if edge <= 0.0 {
                    0.0
                } else {
                    let arg = std::f64::consts::PI * cutoff * x;
                    let sinc = if arg.abs() < 1e-12 { 1.0 } else { arg.sin() / arg };
                    cutoff * sinc * bessel0(BETA * edge.sqrt()) / peak
                };
                kernels.push(weight as f32);
            }
            // Every phase passes a constant level unchanged.
            let sum: f32 = kernels[first..].iter().sum();
            if sum != 0.0 {
                kernels[first..].iter_mut().for_each(|weight| *weight /= sum);
            }
        }
        Self { rate, to, half, phases, kernels, frames: vec![[0.0; 2]; half], start: -(half as i64), inputs: 0, outputs: 0 }
    }

    /// Output frames the source makes so far.
    fn total(&self) -> u64 {
        self.inputs * u64::from(self.to) / u64::from(self.rate)
    }

    /// The source frame an output frame starts in, and its phase within it.
    fn place(&self, k: u64) -> (i64, u64) {
        let position = k * u64::from(self.rate);
        let rate = u64::from(self.to);
        let whole = (position / rate) as i64;
        let phase = ((position % rate) * self.phases + rate / 2) / rate;
        if phase == self.phases { (whole + 1, 0) } else { (whole, phase) }
    }

    /// Writes every output frame whose kernel the kept source frames cover.
    fn drain(&mut self, consume: &mut dyn FnMut(Stereo) -> Result<()>, written: &mut u64) -> Result<()> {
        let last = self.start + self.frames.len() as i64 - 1;
        let taps = 2 * self.half;
        while self.outputs < self.total() {
            let (whole, phase) = self.place(self.outputs);
            if whole + self.half as i64 > last {
                break;
            }
            let kernel = &self.kernels[phase as usize * taps..][..taps];
            let first = (whole + 1 - self.half as i64 - self.start) as usize;
            let mut sum = [0.0_f32; 2];
            for (weight, frame) in kernel.iter().zip(&self.frames[first..first + taps]) {
                sum[0] += weight * frame[0];
                sum[1] += weight * frame[1];
            }
            consume(sum)?;
            *written += 1;
            self.outputs += 1;
        }
        // Source frames no later output reaches.
        let (whole, _) = self.place(self.outputs);
        let unused = (whole - self.half as i64 - self.start).max(0) as usize;
        if unused >= 8192 {
            self.frames.drain(..unused);
            self.start += unused as i64;
        }
        Ok(())
    }
}

impl Resample {
    pub fn new() -> Self {
        Self::to(RATE)
    }

    pub fn to(rate: u32) -> Self {
        Self { to: rate, written: 0, filter: None }
    }

    pub fn push(&mut self, rate: u32, frame: Stereo, consume: &mut dyn FnMut(Stereo) -> Result<()>) -> Result<()> {
        if self.filter.as_ref().is_some_and(|filter| filter.rate != rate) {
            self.finish(consume)?;
        }
        if rate == self.to || rate == 0 {
            consume(frame)?;
            self.written += 1;
            return Ok(());
        }
        ensure!(RATES.contains(&rate), "Unsupported sample rate {rate} Hz");
        let filter = self.filter.get_or_insert_with(|| Filter::new(rate, self.to));
        filter.frames.push(frame);
        filter.inputs += 1;
        filter.drain(consume, &mut self.written)
    }

    /// Writes the frames held back for the filter's look-ahead, as if silence followed.
    pub fn finish(&mut self, consume: &mut dyn FnMut(Stereo) -> Result<()>) -> Result<()> {
        let Some(mut filter) = self.filter.take() else { return Ok(()) };
        filter.frames.extend(std::iter::repeat_n([0.0; 2], filter.half + 2));
        filter.drain(consume, &mut self.written)
    }
}

fn gcd(mut a: u64, mut b: u64) -> u64 {
    while b != 0 {
        (a, b) = (b, a % b);
    }
    a.max(1)
}

/// The zeroth-order modified Bessel function of the first kind.
fn bessel0(x: f64) -> f64 {
    let (mut sum, mut term, mut k) = (1.0_f64, 1.0_f64, 1.0_f64);
    while term > sum * 1e-15 {
        term *= (x / (2.0 * k)).powi(2);
        sum += term;
        k += 1.0;
    }
    sum
}

pub(crate) fn registry() -> &'static CodecRegistry {
    static REGISTRY: OnceLock<CodecRegistry> = OnceLock::new();
    REGISTRY.get_or_init(|| {
        let mut registry = CodecRegistry::new();
        symphonia::default::register_enabled_codecs(&mut registry);
        // Pure-Rust Opus; a future first-party Symphonia decoder would win.
        registry.register_audio_decoder_at_tier::<symphonia_opus::OpusDecoder>(Tier::Fallback);
        registry
    })
}

/// The pure-Rust decoders of Symphonia.
pub struct Symphonia {
    /// Whether to decode AAC that may carry an SBR layer Symphonia would drop.
    pub lenient: bool,
}

impl Symphonia {
    fn open(path: &Path) -> Option<Box<dyn FormatReader>> {
        // Symphonia reads neither AVI nor MPEG streams: what it finds in them is a sync word
        // by chance.
        let mut head = [0u8; 4096];
        let length = std::io::Read::read(&mut std::fs::File::open(path).ok()?, &mut head).ok()?;
        if matches!(super::demux::sniff(&head[..length]), Some(super::demux::Container::Avi | super::demux::Container::MpegTs | super::demux::Container::MpegPs)) {
            return None;
        }
        let mut hint = Hint::new();
        if let Some(ext) = crate::archive::extension(path) {
            hint.with_extension(&ext);
        }
        let media = MediaSourceStream::new(Box::new(std::fs::File::open(path).ok()?), Default::default());
        symphonia::default::get_probe()
            .probe(&hint, media, FormatOptions::default(), MetadataOptions::default())
            .ok()
    }

    /// The chosen track's id, codec parameters and name.
    fn track(
        format: &dyn FormatReader,
        pick: Pick,
    ) -> Option<(u32, symphonia::core::codecs::audio::AudioCodecParameters)> {
        let tracks: Vec<(u32, bool)> = format
            .tracks()
            .iter()
            .map(|track| (track.id, track.codec_params.as_ref().is_some_and(|params| params.audio().is_some())))
            .collect();
        let at = select(&tracks, pick)?;
        let track = &format.tracks()[at];
        Some((track.id, track.codec_params.as_ref()?.audio()?.clone()))
    }

    fn refuses(&self, params: &symphonia::core::codecs::audio::AudioCodecParameters) -> bool {
        use symphonia::core::codecs::audio::well_known::CODEC_ID_AAC;
        params.sample_rate.is_some_and(|rate| !RATES.contains(&rate) || !self.lenient && params.codec == CODEC_ID_AAC && rate <= 24_000)
    }
}

impl AudioSource for Symphonia {
    fn name(&self) -> &'static str {
        "Symphonia"
    }

    fn streams(&self, path: &Path) -> Result<Vec<AudioStream>> {
        let Some(format) = Self::open(path) else { return Ok(Vec::new()) };
        Ok(format
            .tracks()
            .iter()
            .filter_map(|track| Some((track, track.codec_params.as_ref()?.audio()?)))
            .enumerate()
            .map(|(index, (track, params))| AudioStream {
                stream: index as u32,
                id: track.id,
                index,
                language: track.language.clone().filter(|language| language != "und").unwrap_or_default(),
                label: String::new(),
                codec: codecs::symphonia(params.codec).tag,
                channels: params.channels.as_ref().map_or(0, |channels| channels.count() as u16),
            })
            .collect())
    }

    fn supports(&self, path: &Path, pick: Pick) -> Outcome {
        let Some(format) = Self::open(path) else { return Outcome::Unsupported(None) };
        let Some((_, params)) = Self::track(format.as_ref(), pick) else { return Outcome::Unsupported(None) };
        if self.refuses(&params) || registry().make_audio_decoder(&params, &AudioDecoderOptions::default()).is_err() {
            return Outcome::Unsupported(Some(codecs::symphonia(params.codec)));
        }
        Outcome::Decoded(0)
    }

    fn decode(&self, path: &Path, pick: Pick, consume: &mut dyn FnMut(Stereo) -> Result<()>) -> Result<Outcome> {
        let Some(mut format) = Self::open(path) else { return Ok(Outcome::Unsupported(None)) };
        let Some((id, params)) = Self::track(format.as_ref(), pick) else { return Ok(Outcome::Unsupported(None)) };
        let codec = codecs::symphonia(params.codec);
        if self.refuses(&params) {
            return Ok(Outcome::Unsupported(Some(codec)));
        }
        let Ok(mut decoder) = registry().make_audio_decoder(&params, &AudioDecoderOptions::default()) else {
            return Ok(Outcome::Unsupported(Some(codec)));
        };
        let mut resample = Resample::new();
        let mut samples: Vec<f32> = Vec::new();
        let mut mix = None;
        let mut failures = 0u32;
        loop {
            let packet = match format.next_packet() {
                Ok(Some(packet)) => packet,
                Ok(None) => break,
                Err(Error::IoError(error)) if error.kind() == std::io::ErrorKind::UnexpectedEof => break,
                Err(_) if resample.written == 0 => return Ok(Outcome::Unsupported(Some(codec))),
                Err(error) => return Err(error.into()),
            };
            if packet.track_id != id {
                continue;
            }
            let decoded = match decoder.decode(&packet) {
                Ok(decoded) => decoded,
                // A damaged packet is skipped, as players do; a stream that never decodes is refused.
                Err(Error::DecodeError(_)) | Err(Error::IoError(_)) => {
                    failures += 1;
                    if resample.written == 0 && failures >= 16 {
                        return Ok(Outcome::Unsupported(Some(codec)));
                    }
                    continue;
                }
                Err(_) if resample.written == 0 => return Ok(Outcome::Unsupported(Some(codec))),
                Err(error) => return Err(error.into()),
            };
            let spec = decoded.spec().clone();
            let channels = spec.channels().count();
            if !RATES.contains(&spec.rate()) || channels == 0 {
                if resample.written == 0 {
                    return Ok(Outcome::Unsupported(Some(codec)));
                }
                anyhow::bail!("Invalid audio track");
            }
            decoded.copy_to_vec_interleaved(&mut samples);
            let layout = match spec.channels() {
                symphonia::core::audio::Channels::Positioned(positions) => super::audio::layout::from_mask(positions.bits(), channels),
                _ => super::audio::layout::wave(channels),
            };
            if mix.as_ref().is_none_or(|mix: &super::audio::Mix| mix.layout() != layout) {
                mix = Some(super::audio::Mix::new(&layout));
            }
            if let Some(mix) = &mix {
                for frame in samples.chunks_exact(channels) {
                    resample.push(spec.rate(), mix.apply(frame), consume)?;
                }
            }
        }
        resample.finish(consume)?;
        if resample.written == 0 && failures > 0 {
            return Ok(Outcome::Unsupported(Some(codec)));
        }
        Ok(Outcome::Decoded(resample.written))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn selects_the_same_track_everywhere() {
        // Video 1, English audio 2, subtitles 3, Russian audio 4.
        let tracks = [(1, false), (2, true), (3, false), (4, true)];
        assert_eq!(select(&tracks, Pick::First), Some(1));
        assert_eq!(select(&tracks, Pick::Track { id: 4, index: 0 }), Some(3));
        // Another backend numbers the tracks from zero: fall back to the position.
        let zero_based = [(0, false), (1, true), (2, false), (3, true)];
        assert_eq!(select(&zero_based, Pick::Track { id: 9, index: 1 }), Some(3));
        assert_eq!(select(&zero_based, Pick::Track { id: 9, index: 2 }), None);
        assert_eq!(select(&[(1, false)], Pick::First), None);
        // The first audio track, not the first decodable one.
        assert_eq!(select(&[(7, true), (8, true)], Pick::First), Some(0));
    }

    #[test]
    fn merges_track_lists_by_position() {
        let track = |id, index, language: &str, label: &str, codec: &str| AudioStream {
            stream: id,
            id,
            index,
            language: language.into(),
            label: label.into(),
            codec: codec.into(),
            channels: 2,
        };
        let own = vec![track(2, 0, "en", "", "aac"), track(3, 1, "", "", "audio")];
        let windows = vec![track(7, 0, "", "Main", "aac"), track(8, 1, "ru", "Dub", "ac3")];
        let merged = merge(own.clone(), windows.clone());
        assert_eq!(merged[0], track(2, 0, "en", "Main", "aac").with_stream(7));
        assert_eq!(merged[1], track(3, 1, "ru", "Dub", "ac3").with_stream(8));
        let fewer = merge(own[..1].to_vec(), windows);
        assert_eq!((fewer.len(), fewer[1].id), (2, u32::MAX));
        assert_eq!(select(&[(1, false), (2, true), (3, true)], fewer[1].pick()), Some(2));
    }

    impl AudioStream {
        fn with_stream(self, stream: u32) -> Self {
            Self { stream, ..self }
        }
    }

    /// Resamples a mono signal of `inputs` frames, finishing the stream.
    fn resampled(rate: u32, inputs: usize, signal: impl Fn(f64) -> f32) -> Result<Vec<f32>> {
        let mut resample = Resample::new();
        let mut out = Vec::new();
        for n in 0..inputs {
            let value = signal(n as f64 / f64::from(rate));
            resample.push(rate, [value, value], &mut |frame| {
                out.push(frame[0]);
                Ok(())
            })?;
        }
        resample.finish(&mut |frame| {
            out.push(frame[0]);
            Ok(())
        })?;
        assert_eq!(resample.written, out.len() as u64);
        Ok(out)
    }

    #[test]
    fn resamples_to_the_project_rate() -> Result<()> {
        // As many frames as the source lasts, at every common rate.
        for (rate, inputs, frames) in [(44_100, 44_100, 48_000), (22_050, 1_000, 2_176), (96_000, 9_601, 4_800), (8_000, 3, 18), (48_000, 7, 7), (44_056, 5_000, 5_447)] {
            assert_eq!(resampled(rate, inputs, |_| 0.0)?.len(), frames, "{rate} Hz");
        }
        Ok(())
    }

    #[test]
    fn resamples_cleanly_and_on_time() -> Result<()> {
        use std::f64::consts::TAU;
        for rate in [44_100, 32_000, 22_050, 88_200, 96_000, 11_025] {
            // A tone well inside both bands comes out as the same tone, with no time shift.
            let tone = 997.0;
            let out = resampled(rate, rate as usize / 2, |t| (TAU * tone * t).sin() as f32 * 0.5)?;
            let (mut signal, mut noise) = (0.0, 0.0);
            for (k, value) in out.iter().enumerate().skip(200).take(out.len() - 400) {
                let ideal = (TAU * tone * k as f64 / f64::from(RATE)).sin() * 0.5;
                signal += ideal * ideal;
                noise += (f64::from(*value) - ideal).powi(2);
            }
            let snr = 10.0 * (signal / noise).log10();
            assert!(snr > 70.0, "{rate} Hz: {snr:.1} dB");
        }
        // A tone above the project's band is removed, not folded back into it.
        let out = resampled(96_000, 48_000, |t| (TAU * 30_000.0 * t).sin() as f32)?;
        let level = out[200..out.len() - 200].iter().map(|value| value.abs()).fold(0.0, f32::max);
        assert!(level < 1e-3, "{level}");
        // A click lands where its time says.
        let out = resampled(44_100, 4_410, |t| if (t * 44_100.0).round() as u32 == 2_205 { 1.0 } else { 0.0 })?;
        let peak = out.iter().enumerate().max_by(|a, b| a.1.total_cmp(b.1)).map(|(at, _)| at);
        assert_eq!(peak, Some(2_400));
        Ok(())
    }

    #[test]
    fn decodes_wav_with_symphonia_and_names_missing_codecs() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("tone.wav");
        let mut writer = hound::WavWriter::create(&path, hound::WavSpec { channels: 1, sample_rate: 24_000, bits_per_sample: 16, sample_format: hound::SampleFormat::Int })?;
        for i in 0..24_000 {
            writer.write_sample(((i as f32 * 0.05).sin() * 10_000.0) as i16)?;
        }
        writer.finalize()?;
        let mut peak = 0.0_f32;
        let frames = decode(&path, Pick::First, |[left, right]| {
            assert_eq!(left, right);
            peak = peak.max(left.abs());
            Ok(())
        })?;
        assert_eq!(frames, 48_000);
        assert!(peak > 0.25 && peak < 0.35, "{peak}");
        assert!(supports(&path, Pick::First).is_ok());
        let text = dir.path().join("notes.wav");
        std::fs::write(&text, b"not audio")?;
        assert!(supports(&text, Pick::First).is_err());
        Ok(())
    }

    #[test]
    fn a_rate_change_in_the_middle_keeps_every_part_as_long_as_it_was() -> Result<()> {
        let mut resample = Resample::new();
        let mut out = Vec::new();
        for (rate, inputs) in [(44_100, 4_410), (48_000, 1_000), (22_050, 2_205), (96_000, 9_600)] {
            for _ in 0..inputs {
                resample.push(rate, [0.5, -0.25], &mut |frame| {
                    out.push(frame);
                    Ok(())
                })?;
            }
        }
        resample.finish(&mut |frame| {
            out.push(frame);
            Ok(())
        })?;
        // 100 ms, 1,000 frames, 100 ms and 100 ms.
        assert_eq!((out.len(), resample.written), (4_800 + 1_000 + 4_800 + 4_800, 15_400));
        // Away from the joints the level is the source's.
        for middle in [2_400, 5_300, 8_200, 13_000] {
            assert!((out[middle][0] - 0.5).abs() < 1e-3 && (out[middle][1] + 0.25).abs() < 1e-3, "{middle}: {:?}", out[middle]);
        }
        Ok(())
    }

    #[test]
    fn resamples_the_lowest_and_highest_real_rates() -> Result<()> {
        for (rate, inputs) in [(4_000, 400), (384_000, 38_400), (768_000, 76_800)] {
            let out = resampled(rate, inputs, |_| 0.5)?;
            assert_eq!(out.len(), 4_800, "{rate} Hz");
            assert!((out[2_400] - 0.5).abs() < 1e-3, "{rate} Hz: {}", out[2_400]);
        }
        Ok(())
    }
}
