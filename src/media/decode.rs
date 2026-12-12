//! One way to decode audio for the whole app: Symphonia (pure Rust) first and
//! Media Foundation second, both choosing the same container track.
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
fn backends() -> [&'static dyn AudioSource; 3] {
    // Low-rate AAC may be HE-AAC, whose SBR layer only Media Foundation
    // decodes; Symphonia gets it only when Windows cannot.
    [&Symphonia { lenient: false }, &super::native::MediaFoundation, &Symphonia { lenient: true }]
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

/// The audio tracks of a file in file order. Symphonia knows the container's
/// track identifiers; Media Foundation adds track names and covers the
/// containers Symphonia cannot read.
pub fn streams(path: &Path) -> Result<Vec<AudioStream>> {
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

/// Mixes interleaved frames of any channel count down to stereo. Layouts
/// with a centre follow the WAVE order (FL FR FC LFE BL BR SL SR); the centre
/// and surrounds are folded in at -3 dB and the LFE is dropped.
pub(crate) fn downmix(frame: &[f32]) -> Stereo {
    let clean = |value: f32| if value.is_finite() { value } else { 0.0 };
    match frame {
        [] => [0.0; 2],
        [mono] => [clean(*mono); 2],
        [left, right] => [clean(*left), clean(*right)],
        [left, right, centre, rest @ ..] => {
            const HALF: f32 = std::f32::consts::FRAC_1_SQRT_2;
            let (mut l, mut r) = (clean(*left) + HALF * clean(*centre), clean(*right) + HALF * clean(*centre));
            let (mut wl, mut wr) = (1.0 + HALF, 1.0 + HALF);
            // rest[0] is the LFE.
            for (index, value) in rest.iter().enumerate().skip(1) {
                if index % 2 == 1 {
                    l += HALF * clean(*value);
                    wl += HALF;
                } else {
                    r += HALF * clean(*value);
                    wr += HALF;
                }
            }
            [l / wl, r / wr]
        }
    }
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

fn registry() -> &'static CodecRegistry {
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
            for frame in samples.chunks_exact(channels) {
                resample.push(spec.rate(), downmix(frame), consume)?;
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
    fn downmixes_surround_with_the_centre() {
        assert_eq!(downmix(&[0.5]), [0.5, 0.5]);
        assert_eq!(downmix(&[0.25, -0.25]), [0.25, -0.25]);
        assert_eq!(downmix(&[f32::NAN, 1.0]), [0.0, 1.0]);
        // Dialogue only in the centre of a 5.1 mix stays audible on both sides.
        let [left, right] = downmix(&[0.0, 0.0, 1.0, 1.0, 0.0, 0.0]);
        assert!(left > 0.2 && (left - right).abs() < 1e-6, "{left} {right}");
        // The LFE alone is dropped; a left surround goes left only.
        assert_eq!(downmix(&[0.0, 0.0, 0.0, 1.0, 0.0, 0.0]), [0.0, 0.0]);
        let [left, right] = downmix(&[0.0, 0.0, 0.0, 0.0, 1.0, 0.0]);
        assert!(left > 0.0 && right == 0.0);
        // Full-scale input never exceeds full scale.
        let [left, right] = downmix(&[1.0; 8]);
        assert!(left <= 1.0 + 1e-6 && right <= 1.0 + 1e-6);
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
