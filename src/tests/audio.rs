//! The in-app audio engine against the synthetic clips of `tests/media` (see its README) and
//! FFmpeg's decoding of them: where every track starts and ends on the file's timeline, how
//! close the sound is, where the channels of surround land, the track list, and damaged
//! files.
use crate::audio::Stereo;
use crate::media::audio::{Engine, decode_native};
use crate::media::decode::{AudioSource, Outcome};
use crate::media::{self, Pick};
use anyhow::{Result, bail};
use std::path::{Path, PathBuf};
use std::time::Duration;

fn media_file(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/media").join(name)
}

/// A clip, its sample rate, the samples the track lasts on the file's timeline, where the
/// reference window (`<clip>.pcm`, 2048 frames of FFmpeg's decode) starts, and the least
/// signal-to-noise ratio against it, in dB.
struct Clip {
    name: &'static str,
    rate: u32,
    end: usize,
    window: usize,
    snr: f64,
}

const fn clip_of(name: &'static str, rate: u32, end: usize, window: usize, snr: f64) -> Clip {
    Clip { name, rate, end, window, snr }
}

const CLIPS: &[Clip] = &[
    // AAC: priming left out by the edit list (and the tail after it), in MP4, QuickTime with a
    // delayed start, fragmented MP4 and a transport stream, 5.1, HE-AAC v1 and v2.
    clip_of("aac.mp4", 48_000, 72_000, 9_120, 70.0),
    // The edit list ends 704 samples before the media; FFmpeg plays them all the same.
    clip_of("aac_delayed.mov", 48_000, 76_800, 13_920, 70.0),
    clip_of("aac_fragmented.mp4", 48_000, 80_704, 17_120, 70.0),
    // Transport streams count from the first picture or sound shown, as Windows does.
    clip_of("aac.ts", 48_000, 73_728, 10_144, 70.0),
    clip_of("aac_51.mkv", 48_000, 72_704, 9_120, 70.0),
    clip_of("he_aac.m4a", 48_000, 72_000, 9_016, 60.0),
    clip_of("he_aac_v2.m4a", 48_000, 72_000, 8_812, 60.0),
    // MPEG audio: MP3 in AVI, MP2 in a transport stream and mono in Matroska.
    clip_of("mp3.avi", 48_000, 73_728, 10_225, 70.0),
    clip_of("mp2.ts", 48_000, 72_576, 9_514, 60.0),
    clip_of("mp2_mono.mkv", 48_000, 72_000, 9_020, 60.0),
    // Opus with its pre-skip (Matroska codec delay, MP4 edit list) and in 5.1.
    clip_of("opus.webm", 48_000, 72_000, 8_843, 60.0),
    // As for the delayed AAC: FFmpeg plays 648 samples past the edit list.
    clip_of("opus.mp4", 48_000, 72_000, 8_843, 60.0),
    clip_of("opus_51.mkv", 48_000, 72_000, 8_850, 15.0),
    clip_of("vorbis.webm", 48_000, 72_000, 9_060, 70.0),
    // Lossless and uncompressed.
    clip_of("flac.mkv", 48_000, 48_000, 9_121, 70.0),
    clip_of("flac_51.mp4", 16_000, 16_000, 3_041, 60.0),
    clip_of("alac.mov", 48_000, 48_000, 9_121, 70.0),
    clip_of("pcm_s24.mov", 8_000, 8_000, 1_521, 70.0),
    clip_of("pcm.avi", 11_025, 11_025, 2_096, 70.0),
    // Dolby and DTS.
    clip_of("ac3.avi", 48_000, 72_192, 9_376, 55.0),
    clip_of("ac3.ts", 48_000, 72_192, 9_376, 55.0),
    clip_of("ac3_51.mkv", 48_000, 71_936, 9_120, 55.0),
    clip_of("eac3_51.mp4", 48_000, 71_936, 9_120, 55.0),
    clip_of("dts_51.mkv", 48_000, 28_800, 9_633, 70.0),
    clip_of("truehd_51.mkv", 48_000, 28_800, 9_121, 60.0),
];

/// The clips whose decoders this build has.
fn built(clip: &Clip) -> bool {
    let codec = clip.name.split(['.', '_']).next().unwrap_or_default();
    match codec {
        "he" => cfg!(feature = "sw-aac"),
        "aac" if clip.name.contains("_51") => cfg!(feature = "sw-aac"),
        "aac" | "mp3" | "opus" | "vorbis" | "flac" | "alac" => cfg!(feature = "sw-symphonia"),
        "mp2" => cfg!(any(feature = "sw-mpa", feature = "sw-symphonia")),
        "ac3" | "eac3" => cfg!(feature = "sw-ac3"),
        "dts" => cfg!(feature = "sw-dts"),
        "truehd" => cfg!(feature = "sw-truehd"),
        _ => true,
    }
}

/// The whole track at its own rate through the engine.
fn decode(name: &str) -> Result<(u32, Vec<Stereo>)> {
    let mut rate = 0;
    let mut frames = Vec::new();
    let outcome = decode_native(&media_file(name), Pick::First, &mut |at, frame| {
        rate = at;
        frames.push(frame);
        Ok(())
    })?;
    if !matches!(outcome, Outcome::Decoded(_)) {
        bail!("{name}: the engine refused the track ({outcome:?})");
    }
    Ok((rate, frames))
}

fn reference(name: &str) -> Result<Vec<Stereo>> {
    let bytes = std::fs::read(media_file(&format!("{name}.pcm")))?;
    Ok(bytes.chunks_exact(4).map(|frame| [i16::from_le_bytes([frame[0], frame[1]]), i16::from_le_bytes([frame[2], frame[3]])].map(|sample| f32::from(sample) / 32_768.0)).collect())
}

/// Signal-to-noise ratio of `ours` against `reference`, both channels, in dB.
fn snr(ours: &[Stereo], reference: &[Stereo]) -> f64 {
    let (mut signal, mut noise) = (0.0f64, 0.0f64);
    for (a, b) in ours.iter().zip(reference) {
        for channel in 0..2 {
            signal += f64::from(b[channel]).powi(2);
            noise += f64::from(a[channel] - b[channel]).powi(2);
        }
    }
    10.0 * (signal.max(1e-20) / noise.max(1e-20)).log10()
}

/// The shift of `ours` against the reference window at `start` that matches it best.
fn best_lag(ours: &[Stereo], reference: &[Stereo], start: usize) -> i64 {
    (-64i64..=64)
        .filter(|lag| start as i64 + lag >= 0)
        .max_by(|a, b| {
            let score = |lag: i64| -> f64 {
                let at = (start as i64 + lag) as usize;
                ours.iter().skip(at).zip(reference).map(|(a, b)| f64::from(a[0] * b[0] + a[1] * b[1])).sum()
            };
            score(*a).total_cmp(&score(*b))
        })
        .unwrap_or(0)
}

#[test]
fn every_codec_starts_lasts_and_sounds_as_ffmpeg_decodes_it() -> Result<()> {
    let mut failures = Vec::new();
    for clip in CLIPS.iter().filter(|clip| built(clip)) {
        let (rate, ours) = decode(clip.name)?;
        let reference = reference(clip.name)?;
        let lag = best_lag(&ours, &reference, clip.window);
        let quality = snr(&ours[clip.window.min(ours.len())..], &reference);
        if rate != clip.rate || ours.len().abs_diff(clip.end) > 2 || lag.abs() > 2 || quality < clip.snr {
            failures.push(format!("{}: rate {rate}, {} samples (expected {}), offset {lag}, SNR {quality:.1} dB", clip.name, ours.len(), clip.end));
        }
    }
    assert!(failures.is_empty(), "{failures:#?}");
    Ok(())
}

/// The level of a tone in a channel, in dB, over a tenth of a second of steady sound (from
/// 60 ms after the sound of `clip` starts).
fn level(frames: &[Stereo], clip: &Clip, channel: usize, frequency: f64) -> f64 {
    let rate = clip.rate;
    let start = clip.window + (0.07 * f64::from(rate)) as usize;
    let length = (0.1 * f64::from(rate)) as usize;
    let samples = &frames[start.min(frames.len())..(start + length).min(frames.len())];
    let count = samples.len() as f64;
    let (mut re, mut im, mut window) = (0.0, 0.0, 0.0);
    for (index, frame) in samples.iter().enumerate() {
        let hann = 0.5 - 0.5 * (2.0 * std::f64::consts::PI * index as f64 / count).cos();
        let phase = 2.0 * std::f64::consts::PI * frequency * index as f64 / f64::from(rate);
        re += f64::from(frame[channel]) * hann * phase.cos();
        im += f64::from(frame[channel]) * hann * phase.sin();
        window += hann;
    }
    20.0 * ((re * re + im * im).sqrt() * 2.0 / window.max(1e-9)).max(1e-9).log10()
}

#[test]
fn surround_channels_land_on_their_side_of_the_stereo_mix() -> Result<()> {
    // The 5.1 clips play a tone of their own in every channel: front left 410 Hz, front
    // right 610, centre 830, LFE 70, surround left 1030, surround right 1270.
    for clip in CLIPS.iter().filter(|clip| clip.name.contains("_51") && built(clip)) {
        let (_, frames) = decode(clip.name)?;
        let [left, right] = [0, 1].map(|channel| [410.0, 610.0, 830.0, 70.0, 1030.0, 1270.0].map(|tone| level(&frames, clip, channel, tone)));
        let name = clip.name;
        for (tone, side, other) in [(0, &left, &right), (1, &right, &left), (4, &left, &right), (5, &right, &left)] {
            assert!(side[tone] > other[tone] + 30.0, "{name}: tone {tone} left {left:?} right {right:?}");
        }
        assert!((left[2] - right[2]).abs() < 1.0 && left[2] > left[0] - 6.0, "{name}: the centre {left:?} {right:?}");
        assert!(left[3] < left[0] - 40.0 && right[3] < right[1] - 40.0, "{name}: the LFE {left:?} {right:?}");
        // The fold-down: a front channel at 1/(1 + 2 * 0.707), so -7.7 dB of its level.
        assert!((left[0] - (-12.0 - 7.66)).abs() < 1.5 || name == "flac_51.mp4" || name == "truehd_51.mkv", "{name}: {left:?}");
    }
    for clip in CLIPS.iter().filter(|clip| !clip.name.contains("_51") && !clip.name.contains("mono") && clip.name != "pcm.avi" && built(clip)) {
        let (_, frames) = decode(clip.name)?;
        let name = clip.name;
        assert!(level(&frames, clip, 0, 440.0) > level(&frames, clip, 1, 440.0) + 20.0, "{name}: left");
        assert!(level(&frames, clip, 1, 660.0) > level(&frames, clip, 0, 660.0) + 20.0, "{name}: right");
    }
    Ok(())
}

#[test]
fn the_app_decodes_every_codec_at_the_project_rate() -> Result<()> {
    for clip in CLIPS.iter().filter(|clip| built(clip)) {
        let path = media_file(clip.name);
        let mut frames = 0u64;
        let decoded = media::decode_audio(&path, |_| {
            frames += 1;
            Ok(())
        })?;
        let expected = clip.end as u64 * u64::from(crate::audio::RATE) / u64::from(clip.rate);
        assert!(decoded == frames && frames.abs_diff(expected) <= 2, "{}: {frames} of {expected}", clip.name);
        assert!(media::decode::supports(&path, Pick::First).is_ok(), "{}", clip.name);
    }
    Ok(())
}

#[test]
fn lists_tracks_with_codec_channels_language_and_name() -> Result<()> {
    let surround = media::audio_streams(&media_file("ac3_51.mkv"))?;
    assert_eq!(surround.len(), 1);
    let track = &surround[0];
    assert_eq!((track.codec.as_str(), track.channels, track.language.as_str(), track.label.as_str()), ("ac3", 6, "ukr", "Dub"));
    let delayed = media::audio_streams(&media_file("aac_delayed.mov"))?;
    assert_eq!((delayed[0].codec.as_str(), delayed[0].channels, delayed[0].language.as_str(), delayed[0].label.as_str()), ("aac", 2, "eng", ""));
    for (name, codec) in [("dts_51.mkv", "dts"), ("truehd_51.mkv", "truehd"), ("eac3_51.mp4", "eac3"), ("mp2.ts", "mp2"), ("pcm.avi", "pcm")] {
        assert_eq!(media::audio_streams(&media_file(name))?.first().map(|track| track.codec.as_str()), Some(codec), "{name}");
    }
    // A track picked from the list decodes.
    if cfg!(feature = "sw-ac3") {
        let mut frames = 0;
        media::decode_audio_stream(&media_file("ac3_51.mkv"), track, |_| {
            frames += 1;
            Ok(())
        })?;
        assert_eq!(frames, 71_936);
    }
    Ok(())
}

#[cfg(feature = "sw-ac3")]
#[test]
fn a_video_with_dolby_sound_needs_no_windows_codec() -> Result<()> {
    for name in ["ac3.avi", "ac3.ts"] {
        let report = media::check(&media_file(name)).map_err(|error| error.context(name))?;
        assert_eq!(report.audio.len(), 1, "{name}");
        assert!(report.audio[0].1.is_none(), "{name}: {:?}", report.audio[0].1);
        assert_eq!(report.playable_audio().count(), 1);
    }
    Ok(())
}

/// Runs `work` on a thread of its own, failing when it takes longer than `limit`.
fn within<T: Send + 'static>(limit: Duration, work: impl FnOnce() -> T + Send + 'static) -> Option<T> {
    let (done, result) = crossbeam_channel::bounded(1);
    std::thread::spawn(move || {
        let _ = done.send(work());
    });
    result.recv_timeout(limit).ok()
}

#[test]
fn damaged_files_never_crash_or_hang() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut seed = 0x9E37_79B9_7F4A_7C15u64;
    let mut random = move || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed
    };
    for clip in CLIPS {
        let bytes = std::fs::read(media_file(clip.name))?;
        let mut versions = vec![("cut", bytes[..bytes.len() * 2 / 5].to_vec()), ("short", bytes[..bytes.len() - 333].to_vec())];
        for flips in [1usize, 50] {
            let mut flipped = bytes.clone();
            for _ in 0..flips * 8 {
                let at = (random() as usize) % flipped.len();
                flipped[at] ^= 1 << (random() % 8);
            }
            versions.push(if flips == 1 { ("few flips", flipped) } else { ("many flips", flipped) });
        }
        for (damage, data) in versions {
            let path = dir.path().join(format!("{damage} {}", clip.name));
            std::fs::write(&path, data)?;
            let finished = within(Duration::from_secs(60), move || {
                let _ = Engine.streams(&path);
                let _ = Engine.supports(&path, Pick::First);
                let _ = Engine.decode(&path, Pick::First, &mut |_| Ok(()));
            });
            assert!(finished.is_some(), "{} ({damage}) hung", clip.name);
        }
    }
    Ok(())
}

#[cfg(feature = "sw-dts")]
#[test]
fn dts_hd_plays_its_core() -> Result<()> {
    use crate::media::demux::{self, TrackKind};
    // DTS-HD frames are a core frame followed by an extension substream, which is left out.
    let mut demuxer = demux::open(&media_file("dts_51.mkv"))?;
    let track = demuxer.tracks().iter().find(|track| track.kind == TrackKind::Audio).cloned().unwrap();
    demuxer.select(&[track.index]);
    let open = crate::media::audio::factories(&track)[0].open;
    let (mut core, mut hd) = (open(&track)?, open(&track)?);
    for _ in 0..8 {
        let packet = demuxer.read()?.unwrap();
        let mut extended = packet.data.to_vec();
        extended.extend_from_slice(&[0x64, 0x58, 0x20, 0x25]);
        extended.extend((0..300).map(|byte| (byte * 7) as u8));
        let (mut plain, mut with_extension) = (Vec::new(), Vec::new());
        core.decode(&packet.data, &mut plain)?;
        hd.decode(&extended, &mut with_extension)?;
        assert!(!plain.is_empty() && plain == with_extension);
    }
    Ok(())
}

#[cfg(all(windows, feature = "sw-ac3"))]
#[test]
fn a_surround_track_is_extracted_for_the_project() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let out = dir.path().join("track.m4a");
    let stream = media::audio_streams(&media_file("ac3_51.mkv"))?.remove(0);
    media::extract_audio_stream(&media_file("ac3_51.mkv"), &stream, &out)?;
    let mut frames = 0u64;
    media::decode_audio(&out, |_| {
        frames += 1;
        Ok(())
    })?;
    assert!(frames.abs_diff(71_936) < 2_048, "{frames}");
    Ok(())
}
