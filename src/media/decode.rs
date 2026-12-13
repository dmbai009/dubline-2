//! One way to decode audio for the whole app: the in-app engine (the demuxers of
//! [`super::demux`] and the decoders of [`super::audio`]) first, then Symphonia reading the
//! file itself and Media Foundation, all choosing the same container track.
//!
//! Backends sit behind [`AudioSource`], so another decoder can be added later
//! without touching the callers.
use super::AudioStream;
use super::codecs::{self, Codec, Reason, Track, Unsupported};
use crate::audio::{RATE, Stereo};
use anyhow::Result;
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

/// Converts any source rate to [`RATE`] by holding samples (the app's
/// established resampling, fast and sync-exact).
pub(crate) struct Resample {
    phase: u32,
    pub written: u64,
}

impl Resample {
    pub fn new() -> Self {
        Self { phase: 0, written: 0 }
    }

    pub fn push(&mut self, rate: u32, frame: Stereo, consume: &mut dyn FnMut(Stereo) -> Result<()>) -> Result<()> {
        self.phase += RATE;
        while self.phase >= rate {
            self.phase -= rate;
            consume(frame)?;
            self.written += 1;
        }
        Ok(())
    }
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
        !self.lenient && params.codec == CODEC_ID_AAC && params.sample_rate.is_some_and(|rate| rate <= 24_000)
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
            if spec.rate() == 0 || channels == 0 {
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

    #[test]
    fn resamples_to_the_project_rate() -> Result<()> {
        let mut resample = Resample::new();
        let mut frames = 0;
        for _ in 0..44_100 {
            resample.push(44_100, [0.0; 2], &mut |_| {
                frames += 1;
                Ok(())
            })?;
        }
        assert_eq!((frames, resample.written), (48_000, 48_000));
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
}
