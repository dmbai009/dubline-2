//! What the audio setup measures: input levels and the microphone gain to suggest, the
//! test recording's clipping, background noise and signal-to-noise ratio, and the
//! round-trip recording latency found by cross-correlating clicks played through the
//! output with what the microphone heard. The devices are behind [`Devices`], so that
//! everything here runs without hardware.
use crate::audio::{Mixer, Output, RATE, Stereo};
use anyhow::Result;
use std::path::Path;
use std::time::Instant;

/// Speech peaks should land in −12…−6 dBFS; the suggestion aims at the middle.
pub const TARGET_LOW: f32 = -12.0;
pub const TARGET_HIGH: f32 = -6.0;
pub const TARGET: f32 = -9.0;
/// The microphone gain the studio offers (Settings → Microphone gain).
pub const GAIN_MIN: f32 = 0.3;
pub const GAIN_MAX: f32 = 3.0;
/// The silence at the start of the test recording, heard for the noise floor.
pub const QUIET_SECONDS: f64 = 3.0;
/// The longest test recording.
pub const RECORD_SECONDS: f64 = 10.0;
/// How long the gain suggestion listens.
pub const SUGGEST_SECONDS: f64 = 5.0;
/// Clicks played to measure the latency.
pub const CLICKS: usize = 6;
/// Seconds between clicks: longer than the latest lag searched, so that a click is never
/// taken for the one before it.
pub const CLICK_SPACING: f64 = 0.75;
/// The latest lag searched.
const MAX_LAG: f64 = 0.6;
const FLOOR: f32 = -120.0;

/// Decibels relative to full scale; silence is −120.
pub fn db(amplitude: f32) -> f32 {
    if amplitude > 0.0 { (20.0 * amplitude.log10()).max(FLOOR) } else { FLOOR }
}

pub fn amplitude(db: f32) -> f32 {
    10f32.powf(db / 20.0)
}

/// Peak and RMS of some samples, as amplitudes.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Level {
    pub peak: f32,
    pub rms: f32,
}

pub fn level(samples: &[f32]) -> Level {
    if samples.is_empty() {
        return Level::default();
    }
    let (peak, energy) = samples
        .iter()
        .fold((0f32, 0f64), |(peak, energy), &sample| (peak.max(sample.abs()), energy + f64::from(sample) * f64::from(sample)));
    Level { peak, rms: (energy / samples.len() as f64).sqrt() as f32 }
}

/// Levels of consecutive blocks of `seconds`.
pub fn blocks(samples: &[f32], rate: u32, seconds: f64) -> Vec<Level> {
    let size = ((f64::from(rate) * seconds) as usize).max(1);
    samples.chunks(size).map(level).collect()
}

/// What a take would hold at this gain: the microphone's samples amplified and limited
/// to full scale, as a recording stores them.
pub fn with_gain(samples: &[f32], gain: f32) -> Vec<f32> {
    samples.iter().map(|sample| (sample * gain).clamp(-1.0, 1.0)).collect()
}

/// Why a gain is suggested.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GainAdvice {
    /// The current gain already keeps speech peaks in the target range.
    Keep,
    Raise,
    Lower,
    /// Even the highest gain leaves the voice quiet: move closer or raise the level in Windows.
    TooQuiet,
    /// The microphone clips before any gain is applied: lower its level in Windows.
    Clipping,
    /// No speech was heard.
    NoVoice,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GainSuggestion {
    pub gain: f32,
    pub advice: GainAdvice,
    /// The typical speech peak with the suggested gain, in dBFS.
    pub peak_db: f32,
}

/// Suggests a microphone gain from the peaks of short blocks heard at unity gain, so that
/// typical speech peaks land around [`TARGET`] dBFS.
pub fn suggest_gain(raw_peaks: &[f32], current: f32) -> GainSuggestion {
    // Blocks above −50 dBFS are voice; the 90th percentile ignores the odd pop.
    let mut voiced: Vec<f32> = raw_peaks.iter().copied().filter(|peak| db(*peak) > -50.0).collect();
    if voiced.len() < 4 {
        let loudest = raw_peaks.iter().copied().fold(0.0, f32::max);
        return GainSuggestion { gain: current, advice: GainAdvice::NoVoice, peak_db: db(loudest * current) };
    }
    voiced.sort_by(f32::total_cmp);
    let typical = voiced[((voiced.len() - 1) as f32 * 0.9).round() as usize];
    let loudest = voiced[voiced.len() - 1];
    if loudest < 0.99 && (TARGET_LOW..=TARGET_HIGH).contains(&db(typical * current)) {
        return GainSuggestion { gain: current, advice: GainAdvice::Keep, peak_db: db(typical * current) };
    }
    let ideal = amplitude(TARGET) / typical;
    let gain = (ideal.clamp(GAIN_MIN, GAIN_MAX) * 20.0).round() / 20.0;
    let peak_db = db(typical * gain);
    let advice = if loudest >= 0.99 {
        GainAdvice::Clipping
    } else if peak_db < TARGET_LOW {
        GainAdvice::TooQuiet
    } else if gain > current {
        GainAdvice::Raise
    } else {
        GainAdvice::Lower
    };
    GainSuggestion { gain, advice, peak_db }
}

/// The test recording measured: its first [`QUIET_SECONDS`] are the room, the rest speech.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Analysis {
    pub duration: f64,
    pub peak_db: f32,
    /// The 4× oversampled peak of the take's loudness measurement.
    pub true_peak_db: f32,
    /// Samples at full scale.
    pub clipped: usize,
    /// RMS of the silent part.
    pub noise_db: Option<f32>,
    /// RMS of the voiced part.
    pub speech_db: Option<f32>,
    pub snr_db: Option<f32>,
}

pub fn analyze(samples: &[f32], rate: u32, quiet: f64) -> Analysis {
    let rate_f = f64::from(rate);
    let quiet_end = ((quiet * rate_f) as usize).min(samples.len());
    // The click of the button and a first breath are left out of the room's noise.
    let skip = ((0.4 * rate_f) as usize).min(quiet_end);
    let mut silent: Vec<f32> = blocks(&samples[skip..quiet_end], rate, 0.1).iter().map(|block| block.rms).collect();
    silent.sort_by(f32::total_cmp);
    let noise = silent.get(silent.len() / 2).copied();
    // Voice: blocks 10 dB above the room and above −50 dBFS.
    let threshold = noise.unwrap_or(0.0).max(amplitude(-60.0)) * amplitude(10.0);
    let threshold = threshold.max(amplitude(-50.0));
    let voiced: Vec<f32> = blocks(&samples[quiet_end..], rate, 0.1)
        .iter()
        .map(|block| block.rms)
        .filter(|rms| *rms > threshold)
        .collect();
    let speech = (voiced.len() >= 3).then(|| (voiced.iter().map(|rms| f64::from(*rms).powi(2)).sum::<f64>() / voiced.len() as f64).sqrt() as f32);
    let whole = level(samples);
    let stereo: Vec<Stereo> = samples.iter().map(|sample| [*sample, *sample]).collect();
    let true_peak = crate::loudness::level(&stereo, rate).map_or(whole.peak, |level| level.true_peak as f32);
    let noise_db = noise.map(db);
    let speech_db = speech.map(db);
    Analysis {
        duration: samples.len() as f64 / rate_f,
        peak_db: db(whole.peak),
        true_peak_db: db(true_peak),
        clipped: samples.iter().filter(|sample| sample.abs() >= 0.999).count(),
        noise_db,
        speech_db,
        snr_db: noise_db.zip(speech_db).map(|(noise, speech)| speech - noise),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    Good,
    Warning,
    Problem,
}

/// One conclusion about the test recording.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Finding {
    Clipped,
    NearClipping,
    NoClipping,
    NoSpeech,
    TooQuiet,
    LevelGood,
    Noisy,
    SomeNoise,
    QuietRoom,
    LowSnr,
    GoodSnr,
}

impl Finding {
    pub fn verdict(self) -> Verdict {
        match self {
            Finding::Clipped | Finding::NoSpeech | Finding::Noisy => Verdict::Problem,
            Finding::NearClipping | Finding::TooQuiet | Finding::SomeNoise | Finding::LowSnr => Verdict::Warning,
            Finding::NoClipping | Finding::LevelGood | Finding::QuietRoom | Finding::GoodSnr => Verdict::Good,
        }
    }
}

/// Clipping, level, background noise and, when both were heard, the signal-to-noise ratio.
pub fn findings(analysis: &Analysis) -> Vec<Finding> {
    let mut found = vec![if analysis.clipped >= 3 || analysis.true_peak_db > 0.0 {
        Finding::Clipped
    } else if analysis.peak_db > -1.0 {
        Finding::NearClipping
    } else {
        Finding::NoClipping
    }];
    found.push(match analysis.speech_db {
        None => Finding::NoSpeech,
        Some(speech) if analysis.peak_db < -24.0 || speech < -40.0 => Finding::TooQuiet,
        Some(_) => Finding::LevelGood,
    });
    found.push(match analysis.noise_db {
        Some(noise) if noise > -45.0 => Finding::Noisy,
        Some(noise) if noise > -55.0 => Finding::SomeNoise,
        _ => Finding::QuietRoom,
    });
    if let Some(snr) = analysis.snr_db {
        found.push(if snr < 20.0 { Finding::LowSnr } else { Finding::GoodSnr });
    }
    found
}

/// Whether noise reduction is worth turning on for what the test recording heard.
pub fn recommends_noise_reduction(analysis: &Analysis) -> bool {
    analysis.noise_db.is_some_and(|noise| noise > -55.0) || analysis.snr_db.is_some_and(|snr| snr < 25.0)
}

/// The peaks of `columns` slices, for a waveform.
pub fn envelope(samples: &[f32], columns: usize) -> Vec<f32> {
    if samples.is_empty() || columns == 0 {
        return Vec::new();
    }
    let size = samples.len().div_ceil(columns).max(1);
    samples.chunks(size).map(|chunk| level(chunk).peak).collect()
}

/// A soft two-note chime at −18 dBFS: the "Play test sound" of the device step.
pub fn test_tone() -> Vec<Stereo> {
    let rate = f64::from(RATE);
    let note = 0.32;
    [659.25f64, 880.0]
        .into_iter()
        .flat_map(move |frequency| {
            (0..(note * rate) as usize).map(move |i| {
                let t = i as f64 / rate;
                let envelope = (t / 0.01).min(1.0) * (-(t / note) * 4.0).exp();
                let value = ((std::f64::consts::TAU * frequency * t).sin() * envelope * f64::from(amplitude(-18.0))) as f32;
                [value, value]
            })
        })
        .chain(std::iter::repeat_n([0.0; 2], (0.15 * rate) as usize))
        .collect()
}

/// A 15 ms sweep from 1 to 6 kHz, Hann-windowed: short and easy on the ears, with a sharp
/// cross-correlation peak.
pub fn chirp(rate: u32) -> Vec<f32> {
    let rate = f64::from(rate);
    let count = (0.015 * rate) as usize;
    let length = count as f64 / rate;
    (0..count)
        .map(|i| {
            let t = i as f64 / rate;
            let (low, high) = (1000.0, 6000.0);
            let phase = std::f64::consts::TAU * (low * t + (high - low) * t * t / (2.0 * length));
            let window = 0.5 - 0.5 * (std::f64::consts::TAU * i as f64 / (count - 1) as f64).cos();
            (phase.sin() * window) as f32
        })
        .collect()
}

/// The clicks played to measure the latency, and when each starts (seconds).
pub struct Clicks {
    pub samples: Vec<Stereo>,
    pub at: Vec<f64>,
    pub length: f64,
}

pub fn clicks(gain: f32) -> Clicks {
    let template = chirp(RATE);
    let at: Vec<f64> = (0..CLICKS).map(|index| 0.5 + index as f64 * CLICK_SPACING).collect();
    let length = at[CLICKS - 1] + 0.8;
    let mut samples = vec![[0.0; 2]; (length * f64::from(RATE)) as usize];
    for &start in &at {
        let first = (start * f64::from(RATE)).round() as usize;
        for (offset, value) in template.iter().enumerate() {
            samples[first + offset] = [value * gain; 2];
        }
    }
    Clicks { samples, at, length }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Confidence {
    High,
    Medium,
    Low,
}

/// The measured round trip from the output to the microphone.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Latency {
    Measured { ms: f64, spread_ms: f64, hits: usize, of: usize, confidence: Confidence },
    /// Too few clicks reached the microphone (headphones, muted output).
    NotDetected { hits: usize, of: usize },
}

/// Finds each click emitted at `emitted` seconds after the first sample of `recorded`, from
/// 50 ms before to [`MAX_LAG`] after, by normalized cross-correlation with [`chirp`]; the median
/// of the lags that agree is the latency.
pub fn estimate_latency(recorded: &[f32], rate: u32, emitted: &[f64]) -> Latency {
    let template = chirp(rate);
    let length = template.len();
    let norm = template.iter().map(|value| f64::from(*value).powi(2)).sum::<f64>().sqrt();
    let rate_f = f64::from(rate);
    // A window quieter than −70 dBFS holds nothing to find.
    let quiet = f64::from(amplitude(-70.0)).powi(2) * length as f64;
    let mut lags = Vec::new();
    for &at in emitted {
        let last = recorded.len().saturating_sub(length);
        let from = (((at - 0.05) * rate_f).round().max(0.0) as usize).min(last);
        let to = (((at + MAX_LAG) * rate_f).round().max(0.0) as usize).min(last);
        if from >= to {
            continue;
        }
        let square = |index: usize| f64::from(recorded[index]).powi(2);
        let mut energy = 0.0;
        let mut best = (0.0f64, from);
        for start in from..to {
            // Summed again now and then, so the running energy does not drift.
            if start == from || (start - from) % 1024 == 0 {
                energy = (start..start + length).map(square).sum();
            } else {
                energy += square(start + length - 1) - square(start - 1);
            }
            if energy <= quiet {
                continue;
            }
            let dot: f64 = recorded[start..start + length].iter().zip(&template).map(|(a, b)| f64::from(*a) * f64::from(*b)).sum();
            // A speaker or microphone may invert the polarity.
            let score = dot.abs() / (norm * energy.sqrt());
            if score > best.0 {
                best = (score, start);
            }
        }
        if best.0 >= 0.4 {
            lags.push(best.1 as f64 / rate_f - at);
        }
    }
    let of = emitted.len();
    let median = |values: &mut Vec<f64>| {
        values.sort_by(f64::total_cmp);
        values.get(values.len() / 2).copied()
    };
    let Some(center) = median(&mut lags) else {
        return Latency::NotDetected { hits: 0, of };
    };
    let mut agreeing: Vec<f64> = lags.into_iter().filter(|lag| (lag - center).abs() <= 0.003).collect();
    let hits = agreeing.len();
    if hits < 3 {
        return Latency::NotDetected { hits, of };
    }
    let ms = median(&mut agreeing).unwrap_or(center) * 1000.0;
    let spread_ms = agreeing.iter().map(|lag| (lag * 1000.0 - ms).abs()).fold(0.0, f64::max);
    let confidence = if hits * 6 >= of * 5 && spread_ms <= 2.0 {
        Confidence::High
    } else if hits * 3 >= of * 2 && spread_ms <= 5.0 {
        Confidence::Medium
    } else {
        Confidence::Low
    };
    Latency::Measured { ms, spread_ms, hits, of, confidence }
}

/// Writes a test recording as a take stores it: mono 16-bit at the device rate.
pub fn write_wav(path: &Path, samples: &[f32], rate: u32) -> Result<()> {
    let spec = hound::WavSpec { channels: 1, sample_rate: rate, bits_per_sample: 16, sample_format: hound::SampleFormat::Int };
    let mut writer = hound::WavWriter::create(path, spec)?;
    for &sample in samples {
        writer.write_sample(crate::audio::pcm16(sample))?;
    }
    writer.finalize()?;
    Ok(())
}

/// The audio devices the setup uses: the system's, or stand-ins in tests.
pub trait Devices {
    fn inputs(&self) -> Vec<String>;
    fn outputs(&self) -> Vec<String>;
    fn listen(&self, input: &str) -> Result<Box<dyn Listening>>;
    fn play(&self, output: &str, mixer: Mixer) -> Result<Box<dyn Playing>>;
}

/// An open microphone.
pub trait Listening {
    fn rate(&self) -> u32;
    /// The samples heard since the previous call, mono at unity gain.
    fn drain(&mut self) -> Vec<f32>;
    /// When the first sample was captured.
    fn first_frame(&self) -> Option<Instant>;
    fn failed(&self) -> bool;
}

/// Something playing on an output.
pub trait Playing {
    fn done(&self) -> bool;
    fn error(&self) -> Option<String>;
    /// Seconds played.
    fn elapsed(&self) -> f64;
}

/// The computer's own devices.
pub struct System;

impl Devices for System {
    fn inputs(&self) -> Vec<String> {
        crate::audio::audio_devices(true)
    }

    fn outputs(&self) -> Vec<String> {
        crate::audio::audio_devices(false)
    }

    fn listen(&self, input: &str) -> Result<Box<dyn Listening>> {
        Ok(Box::new(crate::audio::Listen::start(input)?))
    }

    fn play(&self, output: &str, mixer: Mixer) -> Result<Box<dyn Playing>> {
        let length = mixer.length();
        Ok(Box::new(Output::start(mixer, 0.0, length, output)?))
    }
}

impl Listening for crate::audio::Listen {
    fn rate(&self) -> u32 {
        crate::audio::Listen::rate(self)
    }

    fn drain(&mut self) -> Vec<f32> {
        crate::audio::Listen::drain(self)
    }

    fn first_frame(&self) -> Option<Instant> {
        crate::audio::Listen::first_frame(self)
    }

    fn failed(&self) -> bool {
        crate::audio::Listen::failed(self)
    }
}

impl Playing for Output {
    fn done(&self) -> bool {
        Output::done(self)
    }

    fn error(&self) -> Option<String> {
        Output::error(self)
    }

    fn elapsed(&self) -> f64 {
        Output::elapsed(self).as_secs_f64()
    }
}

/// Devices for tests: a microphone that hears what the test queues, outputs that finish at
/// once and remember what they were asked to play.
#[cfg(test)]
pub mod fake {
    use super::*;
    use std::sync::{Arc, Mutex};

    #[derive(Clone, Default)]
    pub struct Fake {
        /// What the microphone hears next, at 48 kHz.
        pub heard: Arc<Mutex<Vec<f32>>>,
        /// The outputs asked to play, with the length played.
        pub played: Arc<Mutex<Vec<(String, f64)>>>,
        /// Microphones opened.
        pub opened: Arc<Mutex<Vec<String>>>,
        pub broken_input: bool,
    }

    pub struct Microphone {
        heard: Arc<Mutex<Vec<f32>>>,
        started: Instant,
    }

    impl Devices for Fake {
        fn inputs(&self) -> Vec<String> {
            vec!["Test microphone".into()]
        }

        fn outputs(&self) -> Vec<String> {
            vec!["Test speakers".into()]
        }

        fn listen(&self, input: &str) -> Result<Box<dyn Listening>> {
            anyhow::ensure!(!self.broken_input, "Audio device is unavailable");
            self.opened.lock().unwrap().push(input.to_owned());
            Ok(Box::new(Microphone { heard: self.heard.clone(), started: Instant::now() }))
        }

        fn play(&self, output: &str, mixer: Mixer) -> Result<Box<dyn Playing>> {
            self.played.lock().unwrap().push((output.to_owned(), mixer.length()));
            Ok(Box::new(Finished))
        }
    }

    impl Listening for Microphone {
        fn rate(&self) -> u32 {
            RATE
        }

        fn drain(&mut self) -> Vec<f32> {
            std::mem::take(&mut *self.heard.lock().unwrap())
        }

        fn first_frame(&self) -> Option<Instant> {
            Some(self.started)
        }

        fn failed(&self) -> bool {
            false
        }
    }

    pub struct Finished;

    impl Playing for Finished {
        fn done(&self) -> bool {
            true
        }

        fn error(&self) -> Option<String> {
            None
        }

        fn elapsed(&self) -> f64 {
            0.0
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RATE_TEST: u32 = 48_000;

    fn sine(amplitude: f32, seconds: f64) -> Vec<f32> {
        (0..(seconds * f64::from(RATE_TEST)) as usize)
            .map(|i| amplitude * (std::f32::consts::TAU * 220.0 * i as f32 / RATE_TEST as f32).sin())
            .collect()
    }

    /// Deterministic white noise of this RMS.
    fn noise(rms: f32, seconds: f64, seed: u64) -> Vec<f32> {
        let mut state = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        (0..(seconds * f64::from(RATE_TEST)) as usize)
            .map(|_| {
                state = state.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
                let uniform = (state >> 40) as f32 / (1u64 << 24) as f32 * 2.0 - 1.0;
                uniform * rms * 3f32.sqrt()
            })
            .collect()
    }

    fn mix(a: &[f32], b: &[f32]) -> Vec<f32> {
        (0..a.len().max(b.len())).map(|i| a.get(i).unwrap_or(&0.0) + b.get(i).unwrap_or(&0.0)).collect()
    }

    /// Peaks of 50 ms blocks of a signal.
    fn peaks(samples: &[f32]) -> Vec<f32> {
        blocks(samples, RATE_TEST, 0.05).iter().map(|block| block.peak).collect()
    }

    #[test]
    fn levels_are_measured_in_dbfs() {
        let tone = sine(0.5, 1.0);
        let measured = level(&tone);
        assert!((db(measured.peak) - -6.02).abs() < 0.05);
        assert!((db(measured.rms) - -9.03).abs() < 0.05);
        assert_eq!(db(0.0), -120.0);
        assert_eq!(level(&[]), Level::default());
        assert!((amplitude(db(0.25)) - 0.25).abs() < 1e-6);
    }

    #[test]
    fn the_gain_suggestion_puts_speech_peaks_between_minus_12_and_minus_6() {
        // A quiet voice peaking at −30 dBFS: raise, clamped to the highest gain.
        let quiet = suggest_gain(&peaks(&sine(amplitude(-30.0), 3.0)), 1.0);
        assert_eq!(quiet.advice, GainAdvice::TooQuiet);
        assert_eq!(quiet.gain, GAIN_MAX);
        // A voice peaking at −18 dBFS: raise to about 2.8× (−9 dBFS).
        let soft = suggest_gain(&peaks(&sine(amplitude(-18.0), 3.0)), 1.0);
        assert_eq!(soft.advice, GainAdvice::Raise);
        assert!((soft.gain - 2.8).abs() < 0.06, "{soft:?}");
        assert!((TARGET_LOW..=TARGET_HIGH).contains(&soft.peak_db));
        // A hot voice at −2 dBFS: lower.
        let hot = suggest_gain(&peaks(&sine(amplitude(-2.0), 3.0)), 1.0);
        assert_eq!(hot.advice, GainAdvice::Lower);
        assert!(hot.gain < 0.5 && (TARGET_LOW..=TARGET_HIGH).contains(&hot.peak_db), "{hot:?}");
        // Already right: keep the gain as it is.
        let right = suggest_gain(&peaks(&sine(amplitude(-9.0), 3.0)), 1.0);
        assert_eq!((right.advice, right.gain), (GainAdvice::Keep, 1.0));
        // The current gain counts: −15 dBFS raw at 2× peaks at −9.
        let boosted = suggest_gain(&peaks(&sine(amplitude(-15.0), 3.0)), 2.0);
        assert_eq!(boosted.advice, GainAdvice::Keep);
        // A microphone that clips by itself.
        let clipping = suggest_gain(&peaks(&sine(1.0, 3.0)), 1.0);
        assert_eq!(clipping.advice, GainAdvice::Clipping);
        assert!(clipping.gain < 1.0);
        // Room noise alone and silence are no voice.
        assert_eq!(suggest_gain(&peaks(&noise(amplitude(-65.0), 3.0, 1)), 1.4).advice, GainAdvice::NoVoice);
        assert_eq!(suggest_gain(&peaks(&vec![0.0; 48_000]), 1.4).gain, 1.4);
        assert_eq!(suggest_gain(&[], 1.0).advice, GainAdvice::NoVoice);
        // A single loud pop among quiet speech does not decide.
        let mut popped = peaks(&sine(amplitude(-18.0), 3.0));
        popped[10] = 0.9;
        assert_eq!(suggest_gain(&popped, 1.0).advice, GainAdvice::Raise);
    }

    /// Three seconds of room, then speech.
    fn recording(room: &[f32], speech: &[f32]) -> Vec<f32> {
        let mut samples = room[..(3 * RATE_TEST) as usize].to_vec();
        samples.extend_from_slice(speech);
        samples
    }

    #[test]
    fn a_clean_recording_passes_every_check() {
        let room = noise(amplitude(-70.0), 3.0, 2);
        let speech = mix(&sine(amplitude(-8.0), 4.0), &noise(amplitude(-70.0), 4.0, 3));
        let analysis = analyze(&recording(&room, &speech), RATE_TEST, QUIET_SECONDS);
        assert!((analysis.duration - 7.0).abs() < 1e-6);
        assert!((analysis.noise_db.unwrap() - -70.0).abs() < 1.5, "{analysis:?}");
        assert!((analysis.speech_db.unwrap() - -11.0).abs() < 0.5, "{analysis:?}");
        assert!(analysis.snr_db.unwrap() > 55.0);
        assert_eq!(analysis.clipped, 0);
        assert_eq!(findings(&analysis), vec![Finding::NoClipping, Finding::LevelGood, Finding::QuietRoom, Finding::GoodSnr]);
        assert!(findings(&analysis).iter().all(|finding| finding.verdict() == Verdict::Good));
        assert!(!recommends_noise_reduction(&analysis));
    }

    #[test]
    fn clipping_noise_and_silence_are_found() {
        // Speech amplified into the ceiling.
        let room = noise(amplitude(-70.0), 3.0, 4);
        let clipped = with_gain(&sine(0.8, 3.0), 2.0);
        let analysis = analyze(&recording(&room, &clipped), RATE_TEST, QUIET_SECONDS);
        assert!(analysis.clipped > 1000);
        assert_eq!(findings(&analysis)[0], Finding::Clipped);
        assert_eq!(findings(&analysis)[0].verdict(), Verdict::Problem);
        // Just below full scale.
        let near = analyze(&recording(&room, &sine(amplitude(-0.5), 3.0)), RATE_TEST, QUIET_SECONDS);
        assert_eq!(findings(&near)[0], Finding::NearClipping);
        // A fan behind the speaker: noisy, low SNR, noise reduction recommended.
        let fan = noise(amplitude(-38.0), 7.0, 5);
        let noisy = mix(&fan, &[vec![0.0; (3 * RATE_TEST) as usize], sine(amplitude(-20.0), 4.0)].concat());
        let analysis = analyze(&noisy, RATE_TEST, QUIET_SECONDS);
        assert!((analysis.noise_db.unwrap() - -38.0).abs() < 1.0, "{analysis:?}");
        let found = findings(&analysis);
        assert!(found.contains(&Finding::Noisy) && found.contains(&Finding::LowSnr), "{found:?}");
        assert!(recommends_noise_reduction(&analysis));
        // A little hiss is a warning.
        let hiss = mix(&noise(amplitude(-50.0), 7.0, 6), &[vec![0.0; (3 * RATE_TEST) as usize], sine(amplitude(-8.0), 4.0)].concat());
        assert!(findings(&analyze(&hiss, RATE_TEST, QUIET_SECONDS)).contains(&Finding::SomeNoise));
        // A whisper.
        let whisper = analyze(&recording(&room, &sine(amplitude(-38.0), 4.0)), RATE_TEST, QUIET_SECONDS);
        assert!(findings(&whisper).contains(&Finding::TooQuiet), "{whisper:?}");
        // A muted microphone: no speech, no SNR.
        let silence = analyze(&vec![0.0; 7 * RATE_TEST as usize], RATE_TEST, QUIET_SECONDS);
        assert_eq!(silence.speech_db, None);
        assert_eq!(silence.snr_db, None);
        assert_eq!(findings(&silence), vec![Finding::NoClipping, Finding::NoSpeech, Finding::QuietRoom]);
        // A recording shorter than the quiet part.
        let short = analyze(&noise(0.01, 1.0, 7), RATE_TEST, QUIET_SECONDS);
        assert_eq!(short.speech_db, None);
        assert!(short.noise_db.is_some());
    }

    #[test]
    fn gain_is_applied_and_limited_like_a_take() {
        assert_eq!(with_gain(&[0.25, -0.6, 0.9], 2.0), vec![0.5, -1.0, 1.0]);
        assert_eq!(envelope(&[0.1, -0.5, 0.2, 0.3], 2), vec![0.5, 0.3]);
        assert!(envelope(&[], 10).is_empty());
        let tone = test_tone();
        let loudest = tone.iter().map(|frame| frame[0].abs()).fold(0.0, f32::max);
        assert!(db(loudest) <= -17.9 && db(loudest) > -24.0, "The test sound is soft");
    }

    /// What a microphone hears of [`clicks`] arriving `delay` seconds late, with room noise.
    fn heard(delay: f64, gain: f32, room: f32, seed: u64, inverted: bool) -> (Vec<f32>, Vec<f64>) {
        let clicks = clicks(1.0);
        let shift = (delay * f64::from(RATE_TEST)).round() as usize;
        let mut samples = noise(room, clicks.length + 1.0, seed);
        for (index, frame) in clicks.samples.iter().enumerate() {
            let sign = if inverted { -1.0 } else { 1.0 };
            samples[index + shift] += frame[0] * gain * sign;
        }
        (samples, clicks.at)
    }

    #[test]
    fn the_latency_is_the_lag_of_the_clicks() {
        let (samples, at) = heard(0.137, 0.2, amplitude(-60.0), 8, false);
        let Latency::Measured { ms, spread_ms, hits, of, confidence } = estimate_latency(&samples, RATE_TEST, &at) else {
            panic!("not detected");
        };
        assert!((ms - 137.0).abs() < 0.5, "{ms}");
        assert_eq!((hits, of, confidence), (CLICKS, CLICKS, Confidence::High));
        assert!(spread_ms < 0.5);
        // Faint clicks in a noisy room, through a speaker of the other polarity.
        let (samples, at) = heard(0.052, 0.03, amplitude(-45.0), 9, true);
        match estimate_latency(&samples, RATE_TEST, &at) {
            Latency::Measured { ms, .. } => assert!((ms - 52.0).abs() < 1.0, "{ms}"),
            other => panic!("{other:?}"),
        }
        // A recording that starts after the output: the clicks seem early.
        let (samples, at) = heard(0.03, 0.2, amplitude(-60.0), 10, false);
        let late: Vec<f64> = at.iter().map(|at| at + 0.04).collect();
        match estimate_latency(&samples, RATE_TEST, &late) {
            Latency::Measured { ms, .. } => assert!((ms - -10.0).abs() < 0.5, "{ms}"),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn clicks_that_never_arrive_are_not_detected() {
        let at = clicks(1.0).at;
        // Headphones: the microphone hears only the room.
        let room = noise(amplitude(-50.0), 4.5, 11);
        assert_eq!(estimate_latency(&room, RATE_TEST, &at), Latency::NotDetected { hits: 0, of: CLICKS });
        // A dead microphone.
        assert_eq!(estimate_latency(&vec![0.0; 4 * RATE_TEST as usize], RATE_TEST, &at), Latency::NotDetected { hits: 0, of: CLICKS });
        // Nothing recorded.
        assert_eq!(estimate_latency(&[], RATE_TEST, &at), Latency::NotDetected { hits: 0, of: CLICKS });
        // Only two clicks heard.
        let (mut samples, at) = heard(0.1, 0.2, amplitude(-70.0), 12, false);
        let keep = ((at[2] + 0.05) * f64::from(RATE_TEST)) as usize;
        samples.iter_mut().skip(keep).for_each(|sample| *sample *= 0.0);
        assert!(matches!(estimate_latency(&samples, RATE_TEST, &at), Latency::NotDetected { hits: 2, .. }));
    }

    #[test]
    fn a_test_recording_is_written_as_a_take_would_be() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("check.wav");
        write_wav(&path, &sine(0.5, 0.5), 44_100)?;
        let reader = hound::WavReader::open(&path)?;
        assert_eq!((reader.spec().channels, reader.spec().sample_rate, reader.spec().bits_per_sample), (1, 44_100, 16));
        assert_eq!(reader.len(), 24_000);
        Ok(())
    }

    /// A microphone at `rate` hearing every click of [`clicks`] its `delay` seconds late, by
    /// band-limited interpolation of the 48 kHz clicks.
    fn heard_at(rate: u32, delays: &[f64]) -> (Vec<f32>, Vec<f64>) {
        let clicks = clicks(1.0);
        let template = chirp(RATE);
        let mut samples = vec![0.0; ((clicks.length + 1.0) * f64::from(rate)) as usize];
        for (at, delay) in clicks.at.iter().zip(delays) {
            let first = ((at + delay) * f64::from(rate)).floor() as usize;
            for (index, sample) in samples.iter_mut().enumerate().skip(first).take(rate as usize / 50) {
                let position = (index as f64 / f64::from(rate) - at - delay) * f64::from(RATE);
                let near = position.floor() as i64;
                for tap in near - 15..=near + 16 {
                    let Some(value) = usize::try_from(tap).ok().and_then(|tap| template.get(tap)) else { continue };
                    let x = std::f64::consts::PI * (position - tap as f64);
                    let sinc = if x.abs() < 1e-9 { 1.0 } else { x.sin() / x };
                    *sample += (f64::from(*value) * sinc * (0.5 + 0.5 * (x / 16.0).cos()) * 0.2) as f32;
                }
            }
        }
        (samples, clicks.at)
    }

    #[test]
    fn the_latency_does_not_depend_on_the_microphones_rate() {
        for rate in [44_100, 96_000, 16_000] {
            let (samples, at) = heard_at(rate, &[0.0837; CLICKS]);
            match estimate_latency(&samples, rate, &at) {
                Latency::Measured { ms, spread_ms, hits, confidence, .. } => {
                    assert!((ms - 83.7).abs() < 0.1, "{rate} Hz: {ms}");
                    assert!(spread_ms < 0.1, "{rate} Hz: {spread_ms}");
                    assert_eq!((hits, confidence), (CLICKS, Confidence::High), "{rate} Hz");
                }
                other => panic!("{rate} Hz: {other:?}"),
            }
        }
    }

    #[test]
    fn clicks_that_disagree_lower_the_confidence() {
        let measured = |delays: [f64; CLICKS]| {
            let (samples, at) = heard_at(16_000, &delays);
            match estimate_latency(&samples, 16_000, &at) {
                Latency::Measured { ms, hits, confidence, .. } => (ms.round(), hits, confidence),
                other => panic!("{other:?}"),
            }
        };
        // One stray click is outvoted, two cost certainty, three leave a guess.
        assert_eq!(measured([0.1, 0.1, 0.1, 0.25, 0.1, 0.1]), (100.0, 5, Confidence::High));
        assert_eq!(measured([0.1, 0.02, 0.1, 0.25, 0.1, 0.1]), (100.0, 4, Confidence::Medium));
        assert_eq!(measured([0.1, 0.02, 0.1, 0.25, 0.4, 0.1]), (100.0, 3, Confidence::Low));
        // All agree roughly: one wanders by more than two milliseconds.
        assert_eq!(measured([0.1, 0.1, 0.1, 0.1, 0.1, 0.1026]), (100.0, 6, Confidence::Medium));
        // No two alike.
        let (samples, at) = heard_at(16_000, &[0.02, 0.08, 0.15, 0.22, 0.31, 0.4]);
        assert_eq!(estimate_latency(&samples, 16_000, &at), Latency::NotDetected { hits: 1, of: CLICKS });
    }
}
