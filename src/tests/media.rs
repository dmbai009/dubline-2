//! The media engine: decoding, mixing, WAV, stems, subtitles and video export.

use crate::archive::Store;
use crate::audio::{Mixer, RATE, Stereo};
use crate::media::{self, Pick};
use crate::model::{Line, Scene};
use anyhow::{Context, Result};
use std::path::Path;

fn tone(seconds: f64, hz: f32, level: f32) -> Vec<Stereo> {
    (0..(seconds * f64::from(RATE)) as usize)
        .map(|i| {
            let value = (i as f32 * hz * std::f32::consts::TAU / RATE as f32).sin() * level;
            [value, value]
        })
        .collect()
}

fn write_wav(path: &Path, channels: u16, rate: u32, frames: usize, sample: impl Fn(usize, u16) -> f32) -> Result<()> {
    let spec = hound::WavSpec { channels, sample_rate: rate, bits_per_sample: 16, sample_format: hound::SampleFormat::Int };
    let mut writer = hound::WavWriter::create(path, spec)?;
    for frame in 0..frames {
        for channel in 0..channels {
            writer.write_sample(crate::audio::pcm16(sample(frame, channel)))?;
        }
    }
    writer.finalize()?;
    Ok(())
}

/// The files a directory holds, by name.
fn names(dir: &Path) -> Result<Vec<String>> {
    let mut names: Vec<String> = std::fs::read_dir(dir)?.map(|entry| Ok(entry?.file_name().to_string_lossy().into_owned())).collect::<Result<_>>()?;
    names.sort();
    Ok(names)
}

fn decode_all(path: &Path, pick: Pick) -> Result<Vec<Stereo>> {
    let mut audio = Vec::new();
    media::decode::decode(path, pick, |frame| {
        audio.push(frame);
        Ok(())
    })?;
    Ok(audio)
}

/// The first frame louder than `threshold`, in seconds.
fn onset(audio: &[Stereo], threshold: f32) -> Option<f64> {
    audio.iter().position(|[left, right]| left.abs().max(right.abs()) > threshold).map(|at| at as f64 / f64::from(RATE))
}

#[cfg(windows)]
mod video {
    use super::*;
    use crate::media::{Acceleration, VideoOptions, test_clip_frame, write_test_clip};
    use std::path::PathBuf;

    fn options(from: f64, to: f64, width: u32, height: u32, fps: u32) -> VideoOptions {
        VideoOptions { from, to, width, height, fps, bitrate: 1_000_000, acceleration: Acceleration::Off, copy_video: false }
    }

    /// A second of 24 fps video at 320×180 with a beep at 0.5 s.
    fn clip(dir: &Path, name: &str, sound: bool) -> Result<PathBuf> {
        let path = dir.join(name);
        let mut beep = vec![[0.0; 2]; RATE as usize / 2];
        beep.extend(tone(0.5, 440.0, 0.5));
        let sounds: &[&[Stereo]] = if sound { &[&beep] } else { &[] };
        write_test_clip(&path, 320, 180, 24, 24, sounds)?;
        Ok(path)
    }

    #[test]
    fn windows_shows_videos_with_an_edit_list_when_the_file_says() -> Result<()> {
        // FFmpeg delays B-frame H.264 by two pictures and takes them back with an edit list,
        // which Windows' MPEG-4 source applies the wrong way round.
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/media/h264_main.mp4");
        let mut windows = media::windows_video(&path)?;
        let mut engine = media::video::Player::open(&path)?;
        let difference = |a: &media::Frame, b: &media::Frame| a.rgba.iter().zip(b.rgba.iter()).map(|(x, y)| f64::from(x.abs_diff(*y))).sum::<f64>() / a.rgba.len() as f64;
        for time in [0.5, 1.0, 1.5] {
            let shown = windows.frame(time, Some((64, 36)))?;
            let gaps: Vec<f64> = [-4.0, -2.0, 0.0, 2.0].iter().map(|frames| Ok(difference(&shown, &engine.rgba_at(time + frames / 24.0, Some((64, 36)))?))).collect::<Result<_>>()?;
            assert!(gaps[2] < gaps[0] && gaps[2] < gaps[1] && gaps[2] < gaps[3], "At {time} s Windows shows another picture: {gaps:?}");
        }
        Ok(())
    }

    #[test]
    fn checks_clips_with_and_without_sound() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let silent = clip(dir.path(), "silent.mp4", false)?;
        let report = media::check(&silent)?;
        assert_eq!((report.info.width, report.info.height, report.info.has_audio), (320, 180, false));
        assert!((report.info.duration - 1.0).abs() < 0.05 && (report.info.fps - 24.0).abs() < 0.1, "{:?}", report.info);
        assert!(report.portable && report.audio.is_empty() && !report.needs_working_copy());
        let sound = clip(dir.path(), "sound.mp4", true)?;
        let report = media::check(&sound)?;
        assert!(report.info.has_audio);
        assert_eq!(report.audio.len(), 1);
        assert_eq!((report.audio[0].0.codec.as_str(), report.audio[0].1.is_none()), ("aac", true));
        assert!(!report.needs_working_copy());
        // Audio alone is not a video, and a missing file is named as missing.
        let wav = dir.path().join("speech.wav");
        write_wav(&wav, 1, RATE, 4800, |_, _| 0.1)?;
        assert!(media::check(&wav).is_err());
        assert!(media::probe(&dir.path().join("gone.mp4")).unwrap_err().to_string().contains("unavailable"));
        Ok(())
    }

    #[test]
    fn exported_sound_stays_in_sync_with_the_picture() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let source = clip(dir.path(), "source.mp4", true)?;
        // The embedded AAC decodes to the clip's length with the beep where it was put.
        let audio = decode_all(&source, Pick::First)?;
        assert!((audio.len() as f64 / f64::from(RATE) - 1.0).abs() < 0.03, "{} frames", audio.len());
        let at = onset(&audio, 0.1).context("beep")?;
        assert!((at - 0.5).abs() < 0.015, "Beep decoded at {at}");
        // An export of 0.25..0.9 starts its sound and picture at 0.25.
        let mut mixer = Mixer::reference(&source, 0.0)?;
        let out = dir.path().join("range.mp4");
        media::export(&out, &source, &mut mixer, options(0.25, 0.9, 320, 180, 24), |_| Ok(()))?;
        let info = media::probe(&out)?;
        assert!((info.duration - 0.65).abs() < 0.06, "Duration {}", info.duration);
        let audio = decode_all(&out, Pick::First)?;
        assert!((audio.len() as f64 / f64::from(RATE) - 0.65).abs() < 0.03, "{} frames", audio.len());
        let at = onset(&audio, 0.1).context("beep")?;
        assert!((at - 0.25).abs() < 0.015, "Beep exported at {at}");
        let mut video = media::open_video(&out, false)?;
        let first = test_clip_frame(&video.frame(0.0, None)?);
        assert!((first - 6.0).abs() < 0.5, "The export starts at frame {first}");
        let last = test_clip_frame(&video.frame(0.6, None)?);
        assert!((last - 20.4).abs() < 1.0, "Frame at 0.6 s of the export is {last}");
        Ok(())
    }

    #[test]
    fn invalid_ranges_and_sizes_leave_no_output() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let source = clip(dir.path(), "source.mp4", false)?;
        let out_dir = dir.path().join("out");
        std::fs::create_dir(&out_dir)?;
        let out = out_dir.join("export.mp4");
        std::fs::write(&out, b"previous export")?;
        for (name, settings) in [
            ("past the end", options(0.5, 1.5, 320, 180, 24)),
            ("empty", options(0.5, 0.5, 320, 180, 24)),
            ("reversed", options(0.8, 0.2, 320, 180, 24)),
            ("negative", options(-0.5, 0.5, 320, 180, 24)),
            ("odd width", options(0.0, 1.0, 321, 180, 24)),
            ("no frame rate", options(0.0, 1.0, 320, 180, 0)),
            ("too large", options(0.0, 1.0, 4096, 2160, 24)),
        ] {
            let mut mixer = Mixer::samples(Vec::new())?;
            let mut auto = settings;
            auto.acceleration = Acceleration::Auto;
            for settings in [settings, auto] {
                assert!(media::export(&out, &source, &mut mixer, settings, |_| Ok(())).is_err(), "{name} was exported");
            }
            assert_eq!(std::fs::read(&out)?, b"previous export", "{name}");
            assert_eq!(names(&out_dir)?, ["export.mp4"], "{name} left temporary files");
        }
        Ok(())
    }

    #[test]
    fn ranges_reach_the_last_frame_and_keep_a_single_frame() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let source = clip(dir.path(), "source.mp4", false)?;
        let duration = media::probe(&source)?.duration;
        let mut mixer = Mixer::samples(Vec::new())?;
        // To the very end: the last frame is the last source frame.
        let tail = dir.path().join("tail.mp4");
        media::export(&tail, &source, &mut mixer, options(duration - 0.25, duration, 320, 180, 24), |_| Ok(()))?;
        let mut video = media::open_video(&tail, false)?;
        assert!((video.info().duration - 0.25).abs() < 0.05, "{:?}", video.info());
        let last = test_clip_frame(&video.frame(10.0, None)?);
        assert!((last - 23.0).abs() < 0.5, "The last exported frame is {last}");
        // Less than one frame still makes a playable one-frame video.
        let short = dir.path().join("short.mp4");
        media::export(&short, &source, &mut mixer, options(0.5, 0.51, 320, 180, 24), |_| Ok(()))?;
        let mut video = media::open_video(&short, false)?;
        assert!(video.info().duration > 0.0 && video.info().duration < 0.06, "{:?}", video.info());
        let frame = test_clip_frame(&video.frame(0.0, None)?);
        assert!((frame - 12.0).abs() < 0.5, "Frame {frame}");
        Ok(())
    }

    #[test]
    fn a_one_frame_clip_reads_and_exports() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("still.mp4");
        write_test_clip(&path, 64, 48, 24, 1, &[])?;
        let info = media::probe(&path)?;
        assert!(info.duration > 0.0 && info.duration < 0.1, "{info:?}");
        let mut video = media::open_video(&path, false)?;
        // Any time, even past the end, shows the only frame.
        for time in [0.0, 0.03, 5.0, -1.0] {
            let frame = video.frame(time, None)?;
            assert_eq!((frame.width, frame.height), (64, 48));
            assert!(test_clip_frame(&frame).abs() < 0.5);
        }
        let out = dir.path().join("out.mp4");
        let mut mixer = Mixer::samples(Vec::new())?;
        media::export(&out, &path, &mut mixer, options(0.0, info.duration, 64, 48, 24), |_| Ok(()))?;
        assert!(media::probe(&out)?.has_audio);
        Ok(())
    }

    #[test]
    fn progress_rises_to_one_for_encoding_and_copying() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let source = clip(dir.path(), "source.mp4", true)?;
        let duration = media::probe(&source)?.duration;
        for copy_video in [false, true] {
            let reports = std::cell::RefCell::new(Vec::new());
            let mut mixer = Mixer::reference(&source, 0.0)?;
            let mut settings = options(0.0, duration, 320, 180, 24);
            settings.copy_video = copy_video;
            let out = dir.path().join(format!("progress-{copy_video}.mp4"));
            media::export(&out, &source, &mut mixer, settings, |value| {
                reports.borrow_mut().push(value);
                Ok(())
            })?;
            let reports = reports.into_inner();
            assert!(reports.len() >= 10, "{reports:?}");
            assert!(reports.windows(2).all(|pair| pair[0] <= pair[1]), "Progress went back: {reports:?}");
            assert!(reports.iter().all(|value| (0.0..=1.0).contains(value)));
            assert_eq!(reports.last(), Some(&1.0));
        }
        Ok(())
    }

    #[test]
    fn whole_unscaled_exports_copy_the_video_and_others_encode_it() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let source = clip(dir.path(), "source.mp4", true)?;
        let duration = media::probe(&source)?.duration;
        let packets = media::video_packets(&source)?;
        let export = |name: &str, from: f64, to: f64| -> Result<PathBuf> {
            let out = dir.path().join(name);
            let mut settings = options(from, to, 320, 180, 24);
            settings.copy_video = true;
            settings.acceleration = Acceleration::Auto;
            media::export(&out, &source, &mut Mixer::reference(&source, 0.0)?, settings, |_| Ok(()))?;
            Ok(out)
        };
        let whole = export("whole.mp4", 0.0, duration)?;
        assert_eq!(media::video_packets(&whole)?, packets, "The whole video is copied packet for packet");
        assert!(media::probe(&whole)?.has_audio);
        // A range from the start (a keyframe) is copied up to its end; one starting between
        // keyframes is encoded, starting where asked.
        let head = media::video_packets(&export("head.mp4", 0.0, 0.5)?)?;
        assert!(head.len() >= 12 && head.len() < packets.len() && head[..] == packets[..head.len()], "{} pictures", head.len());
        for (name, from, to) in [("head.mp4", 0.0, 0.5), ("middle.mp4", 0.25, duration)] {
            let out = export(name, from, to)?;
            assert_ne!(media::video_packets(&out)?, packets, "{name}");
            let mut video = media::open_video(&out, false)?;
            assert!((video.info().duration - (to - from)).abs() < 0.06, "{name}: {:?}", video.info());
            let first = test_clip_frame(&video.frame(0.0, None)?);
            assert!((first - from * 24.0).abs() < 0.5, "{name} starts at frame {first}");
        }
        Ok(())
    }

    #[test]
    fn cancelling_an_export_keeps_the_previous_file() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let source = clip(dir.path(), "source.mp4", true)?;
        let duration = media::probe(&source)?.duration;
        let out_dir = dir.path().join("out");
        std::fs::create_dir(&out_dir)?;
        let out = out_dir.join("export.mp4");
        std::fs::write(&out, b"previous export")?;
        for (acceleration, copy_video) in [(Acceleration::Off, false), (Acceleration::Auto, false), (Acceleration::Auto, true)] {
            let cancelled = std::cell::Cell::new(false);
            let calls = std::cell::Cell::new(0);
            let mut settings = options(0.0, duration, 320, 180, 24);
            settings.acceleration = acceleration;
            settings.copy_video = copy_video;
            let result = media::export(&out, &source, &mut Mixer::reference(&source, 0.0)?, settings, |value| {
                calls.set(calls.get() + 1);
                if value >= 0.4 {
                    cancelled.set(true);
                }
                anyhow::ensure!(!cancelled.get(), "Export canceled");
                Ok(())
            });
            let error = result.expect_err("The export was cancelled");
            assert!(error.to_string().contains("canceled"), "{error:#}");
            // A cancelled first attempt is not retried another way.
            assert!(calls.get() <= 14, "{acceleration:?} {copy_video}: {} progress reports", calls.get());
            assert_eq!(std::fs::read(&out)?, b"previous export");
            assert_eq!(names(&out_dir)?, ["export.mp4"], "Temporary files remain");
        }
        Ok(())
    }

    #[test]
    fn non_ascii_paths_import_and_export() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let folder = dir.path().join("Сцена 🙂 été");
        std::fs::create_dir(&folder)?;
        let source = clip(&folder, "кліп № 1.mp4", true)?;
        let report = media::check(&source)?;
        assert!(report.info.has_audio && report.audio.len() == 1);
        assert_eq!(media::audio_streams(&source)?.len(), 1);
        assert!(!decode_all(&source, Pick::First)?.is_empty());
        let out = folder.join("Экспорт «финал».mp4");
        media::export(&out, &source, &mut Mixer::reference(&source, 0.0)?, options(0.0, 0.5, 320, 180, 24), |_| Ok(()))?;
        assert!((media::probe(&out)?.duration - 0.5).abs() < 0.06);
        Ok(())
    }

    /// The amplitude of a steady tone, from the loudness of its middle half.
    fn peak(audio: &[Stereo]) -> f32 {
        let middle = &audio[audio.len() / 4..audio.len() * 3 / 4];
        let energy: f32 = middle.iter().map(|[left, right]| (left * left + right * right) / 2.0).sum();
        (energy / middle.len().max(1) as f32 * 2.0).sqrt()
    }

    #[test]
    fn every_language_of_a_multitrack_clip_decodes_and_extracts_on_its_own() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("languages.mp4");
        let (quiet, loud) = (tone(1.0, 440.0, 0.2), tone(1.0, 660.0, 0.6));
        write_test_clip(&path, 160, 90, 24, 24, &[&quiet, &loud])?;
        let streams = media::audio_streams(&path)?;
        assert_eq!(streams.len(), 2, "{streams:?}");
        assert_eq!((streams[0].index, streams[1].index), (0, 1));
        assert!(streams.iter().all(|stream| stream.codec == "aac"), "{streams:?}");
        let report = media::check(&path)?;
        assert_eq!(report.playable_audio().count(), 2);
        for (stream, level) in streams.iter().zip([0.2, 0.6]) {
            let mut audio = Vec::new();
            media::decode_audio_stream(&path, stream, |frame| {
                audio.push(frame);
                Ok(())
            })?;
            assert!((peak(&audio) - level).abs() < 0.05, "Track {}: peak {}", stream.index, peak(&audio));
            // The separated track keeps the language's sound and length.
            let out = dir.path().join(format!("track{}.m4a", stream.index));
            media::extract_audio_stream(&path, stream, &out)?;
            let extracted = decode_all(&out, Pick::First)?;
            assert!((peak(&extracted) - level).abs() < 0.05, "Extracted {}: peak {}", stream.index, peak(&extracted));
            assert!((extracted.len() as f64 / f64::from(RATE) - 1.0).abs() < 0.03, "{} frames", extracted.len());
            let mut mixer = Mixer::reference_track(&path, stream.pick(), 0.0)?;
            let mut block = vec![[0.0; 2]; 4800];
            mixer.render(24_000, &mut block)?;
            assert!((peak(&block) - level).abs() < 0.05);
        }
        // The first track is the one a video plays by itself.
        assert!((peak(&decode_all(&path, Pick::First)?) - 0.2).abs() < 0.05);
        Ok(())
    }
}

#[test]
fn decodes_any_rate_and_layout_to_project_stereo() -> Result<()> {
    let dir = tempfile::tempdir()?;
    // One second at any rate becomes exactly one second at the project rate.
    for (rate, channels) in [(8_000, 1), (22_050, 2), (44_100, 2), (48_000, 1), (96_000, 2)] {
        let path = dir.path().join(format!("{rate}-{channels}.wav"));
        write_wav(&path, channels, rate, rate as usize, |frame, channel| if channel == 0 { 0.5 } else { -0.25 } * if frame % 2 == 0 { 1.0 } else { 0.9 })?;
        let audio = decode_all(&path, Pick::First)?;
        assert_eq!(audio.len(), RATE as usize, "{rate} Hz");
        let [left, right] = audio[1000];
        if channels == 1 {
            assert_eq!(left, right, "{rate} Hz mono plays on both sides");
        } else {
            assert!(left > 0.4 && right < -0.2, "{rate} Hz keeps its sides: {left} {right}");
        }
    }
    // 5.1: dialogue in the centre reaches both sides, the LFE is left out.
    for (channel, expected) in [(2u16, "both"), (3, "none"), (0, "left"), (5, "right")] {
        let path = dir.path().join(format!("surround-{channel}.wav"));
        write_wav(&path, 6, 48_000, 4_800, |_, at| if at == channel { 0.8 } else { 0.0 })?;
        let audio = decode_all(&path, Pick::First)?;
        assert_eq!(audio.len(), 4_800);
        let [left, right] = audio[100];
        let found = match (left.abs() > 0.1, right.abs() > 0.1) {
            (true, true) if (left - right).abs() < 1e-4 => "both",
            (false, false) => "none",
            (true, false) => "left",
            (false, true) => "right",
            _ => "uneven",
        };
        assert_eq!(found, expected, "Channel {channel}: {left} {right}");
    }
    Ok(())
}

#[test]
fn damaged_missing_and_empty_audio_fail_clearly_or_decode_what_exists() -> Result<()> {
    let dir = tempfile::tempdir()?;
    // A recording cut short keeps the part that was written.
    let cut = dir.path().join("cut.wav");
    write_wav(&cut, 2, 48_000, 48_000, |_, _| 0.3)?;
    let bytes = std::fs::read(&cut)?;
    std::fs::write(&cut, &bytes[..44 + 4 * 24_000])?;
    let audio = decode_all(&cut, Pick::First)?;
    assert!((audio.len() as i64 - 24_000).abs() <= 1024, "{} frames", audio.len());
    // Missing files and folders are named as unavailable, not as codec problems.
    for path in [dir.path().join("gone.wav"), dir.path().to_path_buf()] {
        let error = decode_all(&path, Pick::First).unwrap_err();
        assert!(media::Unsupported::find(&error).is_none() && error.to_string().contains("unavailable"), "{error:#}");
    }
    // Something that is not audio names the problem for the codec window.
    let text = dir.path().join("notes.mp3");
    std::fs::write(&text, "not audio at all".repeat(100))?;
    let error = decode_all(&text, Pick::First).unwrap_err();
    assert!(media::Unsupported::find(&error).is_some(), "{error:#}");
    // A track that is not there is refused, not replaced by another.
    let one = dir.path().join("one.wav");
    write_wav(&one, 1, 48_000, 480, |_, _| 0.3)?;
    assert!(decode_all(&one, Pick::Track { id: 9, index: 3 }).is_err());
    // An empty recording decodes to nothing and cannot become a take.
    let empty = dir.path().join("empty.wav");
    write_wav(&empty, 1, 48_000, 0, |_, _| 0.0)?;
    assert_eq!(decode_all(&empty, Pick::First)?.len(), 0);
    Ok(())
}

/// An Ogg page (RFC 3533) with its checksum.
fn ogg_page(kind: u8, granule: u64, sequence: u32, packets: &[&[u8]]) -> Vec<u8> {
    let mut lacing = Vec::new();
    for packet in packets {
        lacing.extend(std::iter::repeat_n(255u8, packet.len() / 255));
        lacing.push((packet.len() % 255) as u8);
    }
    let mut page = b"OggS".to_vec();
    page.push(0);
    page.push(kind);
    page.extend(granule.to_le_bytes());
    page.extend(0x0D0B_1135u32.to_le_bytes());
    page.extend(sequence.to_le_bytes());
    page.extend([0; 4]);
    page.push(lacing.len() as u8);
    page.extend(lacing);
    for packet in packets {
        page.extend_from_slice(packet);
    }
    let mut crc = 0u32;
    for byte in &page {
        crc ^= u32::from(*byte) << 24;
        for _ in 0..8 {
            crc = if crc & 0x8000_0000 != 0 { crc << 1 ^ 0x04C1_1DB7 } else { crc << 1 };
        }
    }
    page[22..26].copy_from_slice(&crc.to_le_bytes());
    page
}

#[test]
fn decodes_ogg_opus_without_windows_codecs() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("voice.opus");
    let mut head = b"OpusHead".to_vec();
    head.extend([1, 1]);
    head.extend(312u16.to_le_bytes());
    head.extend(48_000u32.to_le_bytes());
    head.extend([0, 0, 0]);
    let mut tags = b"OpusTags".to_vec();
    tags.extend(4u32.to_le_bytes());
    tags.extend(b"test");
    tags.extend(0u32.to_le_bytes());
    // Fifty 20 ms fullband CELT silence frames: one second.
    let silence: &[u8] = &[0xF8, 0xFF, 0xFE];
    let mut file = ogg_page(2, 0, 0, &[&head]);
    file.extend(ogg_page(0, 0, 1, &[&tags]));
    file.extend(ogg_page(0, 25 * 960, 2, &[silence; 25]));
    file.extend(ogg_page(4, 50 * 960, 3, &[silence; 25]));
    std::fs::write(&path, file)?;
    let streams = media::audio_streams(&path)?;
    assert_eq!(streams.len(), 1);
    assert_eq!(streams[0].codec, "opus");
    assert!(media::decode::supports(&path, Pick::First).is_ok());
    let audio = decode_all(&path, Pick::First)?;
    assert!((audio.len() as i64 - (48_000 - 312)).abs() <= 960, "{} frames", audio.len());
    assert!(audio.iter().flatten().all(|value| value.abs() < 0.01));
    Ok(())
}

/// A little-endian `u32` or `u16` of a WAV header.
fn le32(bytes: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap())
}

fn le16(bytes: &[u8], at: usize) -> u16 {
    u16::from_le_bytes(bytes[at..at + 2].try_into().unwrap())
}

/// Checks a 48 kHz 16-bit stereo WAV and returns its samples.
fn wav_samples(bytes: &[u8]) -> Vec<i16> {
    assert_eq!((&bytes[..4], &bytes[8..12], &bytes[12..16]), (&b"RIFF"[..], &b"WAVE"[..], &b"fmt "[..]));
    assert_eq!(le32(bytes, 4) as usize, bytes.len() - 8, "RIFF size");
    assert_eq!((le16(bytes, 22), le32(bytes, 24), le16(bytes, 34)), (2, RATE, 16));
    let data = bytes.windows(4).position(|window| window == b"data").expect("data chunk");
    assert_eq!(le32(bytes, data + 4) as usize, bytes.len() - data - 8, "data size");
    bytes[data + 8..].chunks_exact(2).map(|pair| i16::from_le_bytes([pair[0], pair[1]])).collect()
}

#[test]
fn mix_wavs_hold_the_exact_range_and_headers() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let samples = tone(1.0, 300.0, 0.5);
    let mut mixer = Mixer::samples(samples.clone())?;
    let path = dir.path().join("mix.wav");
    let mut reports = Vec::new();
    // From a quarter second to half a second past the end of the sound.
    crate::archive::atomic_write(&path, |file| {
        mixer.output_wav(file, 0.25, 1.5, |value| {
            reports.push(value);
            Ok(())
        })
    })?;
    let pcm = wav_samples(&std::fs::read(&path)?);
    assert_eq!(pcm.len(), 60_000 * 2);
    for at in [0, 1, 777, 35_999] {
        assert_eq!(pcm[at * 2], crate::audio::pcm16(samples[12_000 + at][0]), "Frame {at}");
    }
    assert!(pcm[36_000 * 2..].iter().all(|value| *value == 0), "Past the sound is silence");
    assert!(reports.windows(2).all(|pair| pair[0] < pair[1]) && reports.last() == Some(&1.0), "{reports:?}");
    // Empty, reversed, unknown and over-4 GiB ranges are refused before a byte is written.
    for (from, to) in [(0.5, 0.5), (1.0, 0.5), (0.0, f64::NAN), (0.0, 23_000.0)] {
        let mut file = tempfile::tempfile()?;
        assert!(mixer.output_wav(&mut file, from, to, |_| Ok(())).is_err(), "{from}..{to}");
        assert_eq!(file.metadata()?.len(), 0, "{from}..{to}");
    }
    // The largest range that fits (just under 6 h 12 min) is accepted by the check.
    let limit = (f64::from(u32::MAX) - 64.0) / 4.0 / f64::from(RATE);
    let mut file = tempfile::tempfile()?;
    let started = std::cell::Cell::new(false);
    let result = mixer.output_wav(&mut file, 0.0, limit - 0.01, |_| {
        started.set(true);
        anyhow::bail!("stop")
    });
    assert!(result.is_err() && started.get(), "A range under the RIFF limit starts rendering");
    Ok(())
}

#[test]
fn cancelled_or_refused_wav_exports_keep_the_previous_file() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("mix.wav");
    std::fs::write(&path, b"previous mix")?;
    let mut mixer = Mixer::samples(tone(2.0, 300.0, 0.5))?;
    let result = crate::archive::atomic_write(&path, |file| {
        mixer.output_wav(file, 0.0, 2.0, |value| {
            anyhow::ensure!(value < 0.5, "Export canceled");
            Ok(())
        })
    });
    assert!(result.unwrap_err().to_string().contains("canceled"));
    assert_eq!(std::fs::read(&path)?, b"previous mix");
    assert_eq!(names(dir.path())?, ["mix.wav"], "Temporary files remain");
    // A read-only destination is refused and kept.
    let mut permissions = std::fs::metadata(&path)?.permissions();
    permissions.set_readonly(true);
    std::fs::set_permissions(&path, permissions.clone())?;
    let result = crate::archive::atomic_write(&path, |file| mixer.output_wav(file, 0.0, 0.5, |_| Ok(())));
    #[allow(clippy::permissions_set_readonly_false)]
    permissions.set_readonly(false);
    std::fs::set_permissions(&path, permissions)?;
    assert!(result.is_err(), "A read-only file was replaced");
    // The temporary file is gone while the error is still being reported.
    assert_eq!(std::fs::read(&path)?, b"previous mix");
    assert_eq!(names(dir.path())?, ["mix.wav"], "Temporary files remain");
    drop(result);
    // A folder that does not exist is refused without creating it.
    let missing = dir.path().join("gone").join("mix.wav");
    assert!(crate::archive::atomic_write(&missing, |file| mixer.output_wav(file, 0.0, 0.5, |_| Ok(()))).is_err());
    assert!(!dir.path().join("gone").exists());
    Ok(())
}

#[test]
fn non_finite_export_ranges_are_refused_everywhere() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let store = Store::new(dir.path().join("workspace"))?;
    let path = dir.path().join("mix.wav");
    let mut mixer = Mixer::samples(tone(1.0, 300.0, 0.5))?;
    let bad = [(f64::NAN, 1.0), (0.0, f64::NAN), (f64::NEG_INFINITY, 1.0), (0.0, f64::INFINITY), (-0.5, 0.5), (0.5, 0.5)];
    for (from, to) in bad {
        let mut file = std::fs::File::create(&path)?;
        let error = mixer.output_wav(&mut file, from, to, |_| Ok(())).expect_err("A WAV of an invalid range");
        assert!(error.to_string().contains("Invalid export range"), "{from}..{to}: {error}");
        assert_eq!(std::fs::metadata(&path)?.len(), 0, "{from}..{to} wrote audio");
        let settings = media::VideoOptions {
            from,
            to,
            width: 320,
            height: 180,
            fps: 24,
            bitrate: 1_000_000,
            acceleration: media::Acceleration::Off,
            copy_video: true,
        };
        let video = dir.path().join("video.mp4");
        let error = media::export(&video, &path, &mut mixer, settings, |_| Ok(())).expect_err("A video of an invalid range");
        assert!(error.to_string().contains("Invalid export range"), "{from}..{to}: {error}");
        assert!(!video.exists());
    }
    // The whole-scene length of a stem export.
    let scene = recorded_scene(dir.path(), &store, &[("Hero", 0.0, Some(0.3))])?;
    let stems = dir.path().join("Stems.zip");
    for duration in [f64::NAN, f64::INFINITY, 0.0] {
        let error = crate::studio::export_stems(&stems, &scene, &store, &crate::audio::MixCache::default(), duration, &std::sync::atomic::AtomicBool::new(false), |_| Ok(()));
        assert!(error.expect_err("Stems of an invalid length").to_string().contains("Invalid export range"));
        assert!(!stems.exists());
    }
    // A valid range still exports.
    let mut file = std::fs::File::create(&path)?;
    mixer.output_wav(&mut file, 0.25, 0.75, |_| Ok(()))?;
    assert_eq!(std::fs::metadata(&path)?.len(), 44 + (RATE as u64 / 2) * 4);
    Ok(())
}

#[test]
fn exports_refuse_a_drive_without_room_for_their_estimate() -> Result<()> {
    use crate::workspace::{NoSpace, SPACE_MARGIN, check_space};
    // The decision: unknown free space never blocks; the margin is kept.
    assert_eq!(check_space(1 << 30, None), Ok(()));
    assert_eq!(check_space(1 << 30, Some((1 << 30) + SPACE_MARGIN)), Ok(()));
    assert_eq!(check_space(1 << 30, Some(1 << 30)), Err(NoSpace { needed: (1 << 30) + SPACE_MARGIN, free: 1 << 30 }));
    assert_eq!(check_space(u64::MAX, Some(u64::MAX - 1)), Err(NoSpace { needed: u64::MAX, free: u64::MAX - 1 }));
    // A WAV estimate is the exact size of the file.
    let dir = tempfile::tempdir()?;
    let store = Store::new(dir.path().join("workspace"))?;
    let path = dir.path().join("mix.wav");
    let mut mixer = Mixer::samples(tone(1.0, 300.0, 0.5))?;
    mixer.output_wav(&mut std::fs::File::create(&path)?, 0.1, 0.85, |_| Ok(()))?;
    assert_eq!(crate::audio::wav_bytes(0.75), std::fs::metadata(&path)?.len());
    // Two hours of mix need about 1.4 GB: a drive with 1 GB free is refused.
    let two_hours = crate::audio::wav_bytes(7200.0);
    assert!(check_space(two_hours, Some(1 << 30)).is_err() && check_space(two_hours, Some(2 << 30)).is_ok());
    // A stem archive never outgrows its estimate, even where the sound does not compress.
    let scene = recorded_scene(dir.path(), &store, &[("Hero", 0.5, Some(0.3)), ("Villain", 1.0, Some(0.3))])?;
    let stems = dir.path().join("Stems.zip");
    crate::studio::export_stems(&stems, &scene, &store, &crate::audio::MixCache::default(), 3.0, &std::sync::atomic::AtomicBool::new(false), |_| Ok(()))?;
    let written = std::fs::metadata(&stems)?.len();
    let estimate = crate::studio::stems_bytes(2, 3.0);
    assert!(written <= estimate && estimate >= 2 * crate::audio::wav_bytes(3.0), "{written} written, {estimate} estimated");
    // A video is estimated from its bitrate with room for overshoot, or from the copied source.
    let mut video = media::VideoOptions { from: 10.0, to: 70.0, width: 1280, height: 720, fps: 24, bitrate: 8_000_000, acceleration: media::Acceleration::Off, copy_video: false };
    let encoded = media::video_bytes(&video, 5 << 30);
    assert!(encoded >= 60 * 1_000_000 + 60 * 40_000 && encoded < 80 * 1_000_000, "{encoded}");
    video.copy_video = true;
    assert!(media::video_bytes(&video, 5 << 30) > 5 << 30);
    // A working copy is encoded in the temporary folder, then stored next to the original.
    let storage = dir.path().join("workspace");
    let small = crate::studio::import_space(&storage, 100 << 20, false);
    assert_eq!(small, [(storage.clone(), 100 << 20)]);
    let large = crate::studio::import_space(&storage, 2 << 30, true);
    assert_eq!(large.len(), 2);
    assert!(large[0].0 == storage && large[0].1 > (2 << 30) + (300 << 20) && large[1].0 == std::env::temp_dir());
    Ok(())
}

/// A scene whose recorded lines each play a steady tone for half a second.
fn recorded_scene(dir: &Path, store: &Store, lines: &[(&str, f64, Option<f32>)]) -> Result<Scene> {
    let mut scene = Scene::new("Stems".into());
    for (index, (role, start, level)) in lines.iter().enumerate() {
        if !scene.roles.iter().any(|known| known == role) {
            scene.roles.push((*role).into());
        }
        let mut line = Line { id: index as u64 + 1, character: (*role).into(), start: *start, end: start + 0.5, caption: format!("Line {index}"), ..Line::default() };
        if let Some(level) = level {
            let path = dir.join(format!("take{index}.wav"));
            write_wav(&path, 1, RATE, RATE as usize / 2, |frame, _| (frame as f32 * 0.07).sin() * level)?;
            line.take.asset = Some(store.add(&path, true)?);
            line.take.id = Some(format!("take{index}"));
        }
        scene.lines.push(line);
    }
    Ok(scene)
}

/// The loudest sample of `pcm` (interleaved stereo) between two times.
fn loudest(pcm: &[i16], from: f64, to: f64) -> i16 {
    let at = |seconds: f64| (seconds * f64::from(RATE)) as usize * 2;
    pcm[at(from)..at(to).min(pcm.len())].iter().map(|value| value.saturating_abs()).max().unwrap_or(0)
}

#[test]
fn stems_hold_one_timed_wav_per_recorded_role_and_a_timeline() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let store = Store::new(dir.path().join("workspace"))?;
    let mut scene = recorded_scene(
        dir.path(),
        &store,
        &[("Hero", 1.0, Some(0.3)), ("Злодій/Boss?", 2.0, Some(0.5)), ("Extra", 0.5, None), ("Hero", 3.0, Some(0.3))],
    )?;
    scene.lines[3].caption = "Say \"hi\"\tand\nwave".into();
    // Muting or soloing in the mix does not empty a stem.
    scene.mix.dub.muted = true;
    scene.mix.original.solo = true;
    let path = dir.path().join("Stems.zip");
    let reports = std::sync::Mutex::new(Vec::new());
    crate::studio::export_stems(&path, &scene, &store, &crate::audio::MixCache::default(), 4.0, &std::sync::atomic::AtomicBool::new(false), |value| {
        reports.lock().unwrap().push(value);
        Ok(())
    })?;
    let reports = reports.into_inner().unwrap();
    assert!(reports.windows(2).all(|pair| pair[0] <= pair[1]) && reports.last() == Some(&1.0), "{reports:?}");
    let mut zip = zip::ZipArchive::new(std::fs::File::open(&path)?)?;
    let entries: Vec<String> = zip.file_names().map(str::to_owned).collect();
    assert_eq!(entries, ["01 Hero.wav", "02 ЗлодійBoss.wav", "timeline.tsv"], "Roles without takes have no stem");
    let mut read = |name: &str| -> Result<Vec<u8>> {
        let mut bytes = Vec::new();
        std::io::Read::read_to_end(&mut zip.by_name(name)?, &mut bytes)?;
        Ok(bytes)
    };
    let hero = wav_samples(&read("01 Hero.wav")?);
    let villain = wav_samples(&read("02 ЗлодійBoss.wav")?);
    for pcm in [&hero, &villain] {
        assert_eq!(pcm.len(), 4 * RATE as usize * 2, "Every stem lasts the whole scene");
        assert_eq!(loudest(pcm, 0.0, 0.95), 0);
    }
    assert!(loudest(&hero, 1.05, 1.45) > 8_000 && loudest(&hero, 3.05, 3.45) > 8_000);
    assert_eq!(loudest(&hero, 1.55, 2.95), 0, "Another role's line stays out of the stem");
    assert!(loudest(&villain, 2.05, 2.45) > 14_000);
    assert_eq!(loudest(&villain, 2.55, 4.0) + loudest(&villain, 0.0, 1.95), 0);
    let timeline = String::from_utf8(read("timeline.tsv")?)?;
    let rows: Vec<&str> = timeline.split_terminator('\n').collect();
    assert_eq!(rows[0], "line\trole\tstart\tend\ttake_start\tcaption");
    assert_eq!(rows[1], "1\t\"Hero\"\t1.000\t1.500\t1.000\t\"Line 0\"");
    assert_eq!(rows[2], "2\t\"Злодій/Boss?\"\t2.000\t2.500\t2.000\t\"Line 1\"");
    assert_eq!(&rows[3..], ["4\t\"Hero\"\t3.000\t3.500\t3.000\t\"Say \"\"hi\"\"\tand", "wave\""], "Only recorded lines, quoted");
    Ok(())
}

#[test]
fn stems_need_a_recording_and_stop_without_leaving_a_file() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let store = Store::new(dir.path().join("workspace"))?;
    let out = dir.path().join("out");
    std::fs::create_dir(&out)?;
    let path = out.join("Stems.zip");
    let cache = crate::audio::MixCache::default();
    let unrecorded = recorded_scene(dir.path(), &store, &[("Hero", 1.0, None)])?;
    assert!(crate::studio::export_stems(&path, &unrecorded, &store, &cache, 4.0, &std::sync::atomic::AtomicBool::new(false), |_| Ok(())).is_err());
    assert!(names(&out)?.is_empty());
    let scene = recorded_scene(dir.path(), &store, &[("Hero", 1.0, Some(0.3)), ("Villain", 2.0, Some(0.3))])?;
    let result = crate::studio::export_stems(&path, &scene, &store, &cache, 4.0, &std::sync::atomic::AtomicBool::new(false), |value| {
        anyhow::ensure!(value < 0.7, "Export canceled");
        Ok(())
    });
    assert!(result.is_err());
    assert!(names(&out)?.is_empty(), "A cancelled archive is not left behind");
    Ok(())
}

#[test]
fn solo_mute_and_missing_sources_decide_what_the_mix_plays() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let store = Store::new(dir.path().join("workspace"))?;
    // The original sounds in 0..0.5 s, the background in 0.5..1 s, the take at 1.0 s.
    let window = |path: &Path, from: f64, to: f64| {
        write_wav(path, 1, RATE, RATE as usize * 2, |frame, _| {
            let t = frame as f64 / f64::from(RATE);
            if (from..to).contains(&t) { (frame as f32 * 0.05).sin() * 0.4 } else { 0.0 }
        })
    };
    let (original, backing) = (dir.path().join("original.wav"), dir.path().join("backing.wav"));
    window(&original, 0.0, 0.5)?;
    window(&backing, 0.5, 1.0)?;
    let mut scene = recorded_scene(dir.path(), &store, &[("Hero", 1.0, Some(0.4))])?;
    scene.media.original = Some(store.add(&original, false)?);
    scene.mix.auto_duck_enabled = false;
    let heard = |scene: &Scene, role: Option<&str>| -> Result<[bool; 3]> {
        let mut mixer = Mixer::prepare(scene, &store, None, role)?;
        let mut out = vec![[0.0; 2]; RATE as usize * 2];
        mixer.render(0, &mut out)?;
        let loud = |from: f64, to: f64| out[(from * 48_000.0) as usize..(to * 48_000.0) as usize].iter().any(|frame| frame[0].abs() > 0.05);
        Ok([loud(0.05, 0.45), loud(0.55, 0.95), loud(1.05, 1.45)])
    };
    assert_eq!(heard(&scene, None)?, [true, false, true]);
    // A solo on a background that does not exist silences nothing.
    scene.mix.backing.solo = true;
    assert_eq!(heard(&scene, None)?, [true, false, true]);
    scene.media.backing = Some(store.add(&backing, false)?);
    assert_eq!(heard(&scene, None)?, [false, true, false]);
    scene.mix.backing.solo = false;
    assert_eq!(heard(&scene, None)?, [true, true, true]);
    scene.mix.original.muted = true;
    scene.mix.backing.volume = 0.0;
    assert_eq!(heard(&scene, None)?, [false, false, true]);
    scene.mix.dub.solo = true;
    scene.mix.original.muted = false;
    scene.mix.backing.volume = 1.0;
    assert_eq!(heard(&scene, None)?, [false, false, true]);
    // A role's own mix holds only its takes.
    scene.mix.dub.solo = false;
    assert_eq!(heard(&scene, Some("Hero"))?, [false, false, true]);
    assert_eq!(heard(&scene, Some("Nobody"))?, [false, false, false]);
    Ok(())
}

#[test]
fn takes_land_where_latency_trim_and_pan_put_them() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let store = Store::new(dir.path().join("workspace"))?;
    let mut scene = recorded_scene(dir.path(), &store, &[("Hero", 1.0, Some(0.4)), ("Hero", 0.1, Some(0.4))])?;
    scene.mix.auto_duck_enabled = false;
    let render = |scene: &Scene| -> Result<Vec<Stereo>> {
        let mut mixer = Mixer::prepare(scene, &store, None, None)?;
        let mut out = vec![[0.0; 2]; RATE as usize * 2];
        mixer.render(0, &mut out)?;
        Ok(out)
    };
    let first = |audio: &[Stereo], from: f64| onset(&audio[(from * 48_000.0) as usize..], 0.01).map(|at| at + from);
    let audio = render(&scene)?;
    assert!((first(&audio, 0.7).context("take")? - 1.0).abs() < 0.002);
    // Recorded 200 ms late on this actor's PC: played 200 ms earlier, even before zero.
    scene.lines[0].take.recorded_by = Some("Ann".into());
    scene.lines[1].take.recorded_by = Some("Ann".into());
    scene.take_latency.insert("Ann".into(), 200.0);
    // Trimmed to its last 0.3 s: the kept part stays where it was.
    scene.lines[0].take.trim_start = Some(0.2);
    scene.lines[0].take.trim_end = Some(0.5);
    let audio = render(&scene)?;
    assert!((first(&audio, 0.5).context("take")? - 1.0).abs() < 0.002, "{:?}", first(&audio, 0.5));
    // The other take, moved to start before zero, plays from its middle and ends 0.2 s early.
    assert!(onset(&audio, 0.01).context("early take")? < 0.001);
    let end = audio[..(0.9 * 48_000.0) as usize].iter().rposition(|frame| frame[0].abs() > 0.01).context("early take")?;
    assert!((end as f64 / 48_000.0 - 0.4).abs() < 0.002, "Ends at {}", end as f64 / 48_000.0);
    // Panned fully left: nothing on the right.
    scene.lines[0].take.pan = -1.0;
    let audio = render(&scene)?;
    let span = &audio[(1.05 * 48_000.0) as usize..(1.25 * 48_000.0) as usize];
    assert!(span.iter().any(|frame| frame[0].abs() > 0.1) && span.iter().all(|frame| frame[1] == 0.0));
    Ok(())
}

#[test]
fn subtitle_exports_read_back_unchanged_in_every_format() -> Result<()> {
    use crate::subtitles::{Format, parse, serialize};
    let cue = |start: f64, end: f64, character: &str, caption: &str| Line { start, end, character: character.into(), caption: caption.into(), ..Line::default() };
    let role = "Нагито, [сложная роль] &lt; 🙂";
    // Out of order and overlapping, with markup-like text that must stay literal.
    let lines = vec![
        cue(1.3, 2.4, "Голоса на фоне", "Имя: это часть текста\n\nЕщё абзац {\\p1} и буквальное \\N."),
        cue(1.234, 3.567, role, "Первая строка\nВторая строка <i>не тег</i> & \"текст\" a --> b"),
        cue(4.001, 4.004, role, "Короткая реплика"),
    ];
    let mut sorted = lines.clone();
    sorted.sort_by(|a, b| a.start.total_cmp(&b.start));
    let pick = |lines: &[Line]| lines.iter().map(|line| (line.start, line.end, line.character.clone(), line.caption.clone())).collect::<Vec<_>>();
    for format in [Format::Srt, Format::Vtt, Format::Ass] {
        let text = serialize(&lines, format)?;
        // Other editors save with a byte order mark and Windows line ends.
        let saved = format!("\u{feff}{}", text.replace('\n', "\r\n"));
        let restored = parse(&saved, format)?;
        assert_eq!(pick(&restored), pick(&sorted), "{}", format.extension());
        assert_eq!(restored.iter().map(|line| line.id).collect::<Vec<_>>(), [1, 2, 3]);
        assert!(restored.iter().all(|line| line.take.asset.is_none() && line.claimed_by.is_none()));
        if format == Format::Ass {
            // A cue shorter than ASS's centiseconds still ends after it starts.
            assert!(text.contains("Dialogue: 0,0:00:04.00,0:00:04.01,"), "{text}");
            // An edit made in another editor wins over the stored exact cue.
            let edited = parse(&text.replace("Вторая строка", "Edited second line"), format)?;
            assert!(edited.iter().any(|line| line.caption.contains("Edited second line")));
        }
    }
    // Cues that would make a broken file are refused.
    for broken in [cue(-1.0, 2.0, "A", "Text"), cue(1.0, f64::NAN, "A", "Text"), cue(1.234, 1.234, "A", "Text"), cue(5.0, 4.0, "A", "Text"), cue(1.0, 2.0, "A", "   \n ")] {
        for format in [Format::Srt, Format::Vtt, Format::Ass] {
            assert!(serialize(std::slice::from_ref(&broken), format).is_err(), "{broken:?}");
        }
    }
    Ok(())
}

#[test]
fn ducking_anticipates_speech_bridges_short_pauses_and_releases_smoothly() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let store = Store::new(dir.path().join("workspace"))?;
    let original = dir.path().join("original.wav");
    write_wav(&original, 1, RATE, RATE as usize * 8, |_, _| 0.5)?;
    let mut scene = Scene::new("Ducking".into());
    scene.roles.push("Hero".into());
    scene.media.original = Some(store.add(&original, false)?);
    scene.mix.auto_duck_amount = 0.6;
    // Speech at 2–3 s and 3.2–4 s (a short pause) and 4.8–5 s; the last take is audible.
    for (index, (start, end, level)) in [(2.0, 3.0, 0.0), (3.2, 4.0, 0.0), (4.8, 5.0, 0.25)].into_iter().enumerate() {
        let take = dir.path().join(format!("take{index}.wav"));
        write_wav(&take, 1, RATE, ((end - start) * f64::from(RATE)) as usize, |_, _| level)?;
        let mut line = Line { id: index as u64 + 1, character: "Hero".into(), start, end, ..Line::default() };
        line.take.asset = Some(store.add(&take, true)?);
        scene.lines.push(line);
    }
    let render = |scene: &Scene| -> Result<Vec<f32>> {
        let mut out = vec![[0.0; 2]; RATE as usize * 7];
        Mixer::prepare(scene, &store, None, None)?.render(0, &mut out)?;
        Ok(out.into_iter().map(|[left, _]| left).collect())
    };
    let mix = render(&scene)?;
    let at = |seconds: f64| f64::from(mix[(seconds * f64::from(RATE)) as usize]);
    let gain = |seconds: f64| at(seconds) / 0.5;
    assert!((gain(1.0) - 1.0).abs() < 1e-3, "Before speech: {}", gain(1.0));
    assert!(gain(1.85) > 0.4 && gain(1.85) < 0.99, "The duck starts before the line: {}", gain(1.85));
    for seconds in [2.0, 2.5, 3.1, 3.9] {
        assert!((gain(seconds) - 0.4).abs() < 1e-3, "Held through the pause at {seconds}: {}", gain(seconds));
    }
    assert!(gain(4.4) > 0.4 && gain(4.4) < 1.0, "Releasing at 4.4: {}", gain(4.4));
    assert!(gain(4.51) < 0.7, "The next line resumes from the released level: {}", gain(4.51));
    // The voice itself is not ducked.
    assert!((at(4.9) - (0.5 * 0.4 + 0.25)).abs() < 2e-3, "{}", at(4.9));
    assert!((gain(6.1) - 1.0).abs() < 1e-3, "Restored: {}", gain(6.1));
    // No step anywhere: at most a small change per millisecond.
    let jump = mix.chunks_exact(48).zip(mix.chunks_exact(48).skip(1)).filter(|(a, b)| (a[0] - b[0]).abs() < 0.2).map(|(a, b)| (a[0] - b[0]).abs()).fold(0.0, f32::max);
    assert!(jump < 0.004, "Largest step per millisecond: {jump}");
    scene.mix.auto_duck_enabled = false;
    let flat = render(&scene)?;
    assert!(flat[..(4.7 * 48_000.0) as usize].iter().all(|value| (value - 0.5).abs() < 1e-3));
    Ok(())
}

#[test]
fn takes_shifted_entirely_before_zero_do_not_duck_the_opening() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let store = Store::new(dir.path().join("workspace"))?;
    let mut scene = recorded_scene(dir.path(), &store, &[("Hero", 0.0, Some(0.3))])?;
    scene.lines[0].take.recorded_by = Some("Ann".into());
    let original = dir.path().join("original.wav");
    write_wav(&original, 1, RATE, RATE as usize, |_, _| 0.5)?;
    scene.media.original = Some(store.add(&original, false)?);
    scene.mix.auto_duck_enabled = true;
    scene.mix.auto_duck_amount = 0.8;
    // The 500 ms take either ends exactly at zero or overlaps the first 100 ms.
    for (latency, expected) in [(500.0, 0.5), (400.0, 0.1)] {
        scene.take_latency.insert("Ann".into(), latency);
        let mut frame = [[0.0; 2]];
        Mixer::prepare(&scene, &store, None, None)?.render(u64::from(RATE) / 5, &mut frame)?;
        assert!((frame[0][0] - expected).abs() < 1e-3, "Latency {latency}: {frame:?}");
    }
    Ok(())
}

#[test]
fn zero_gain_takes_and_clips_neither_duck_nor_require_decoding() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let store = Store::new(dir.path().join("workspace"))?;
    let mut dub = recorded_scene(dir.path(), &store, &[("Hero", 0.5, Some(0.3))])?;
    let asset = dub.lines[0].take.asset.clone().unwrap();
    dub.lines[0].take.volume = 0.0;
    let mut free = Scene::with_kind("Free".into(), crate::model::SceneKind::Free);
    free.tracks.push(crate::model::FreeTrack::new("Hero".into(), "Hero".into()));
    let mut clip = crate::free::recorded_clip("Hero", asset.clone(), 0.5, 0.5, "Ann", None, None);
    clip.gain = 0.0;
    free.clips.push(clip);
    let original = dir.path().join("original.wav");
    write_wav(&original, 1, RATE, RATE as usize, |_, _| 0.5)?;
    let background = store.add(&original, false)?;
    for scene in [&mut dub, &mut free] {
        scene.media.original = Some(background.clone());
        scene.mix.auto_duck_enabled = true;
        scene.mix.auto_duck_amount = 0.8;
        let mut frame = [[0.0; 2]];
        Mixer::prepare(scene, &store, None, None)?.render(u64::from(RATE) * 3 / 4, &mut frame)?;
        assert!((frame[0][0] - 0.5).abs() < 1e-3, "Silent voice ducked the background: {frame:?}");
    }
    std::fs::remove_file(store.path(&asset)?)?;
    for role in [None, Some("Hero")] {
        Mixer::prepare(&dub, &store, None, role)?;
        Mixer::prepare(&free, &store, None, role)?;
    }
    dub.lines[0].take.volume = 1.0;
    free.clips[0].gain = 1.0;
    for scene in [&dub, &free] {
        assert!(Mixer::prepare(scene, &store, None, None).is_err());
    }
    Ok(())
}

#[test]
fn a_silent_dub_processes_no_take_and_a_missing_take_fails_the_mix() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let store = Store::new(dir.path().join("workspace"))?;
    let mut scene = recorded_scene(dir.path(), &store, &[("Hero", 0.5, Some(0.3)), ("Hero", 1.5, Some(0.3)), ("Villain", 2.5, Some(0.3))])?;
    let cache = crate::audio::MixCache::default();
    for silence in [|scene: &mut Scene| scene.mix.dub.muted = true, |scene: &mut Scene| scene.mix.dub.volume = 0.0, |scene: &mut Scene| scene.mix.original.solo = true] {
        let mut silent = scene.clone();
        silence(&mut silent);
        silent.media.original = None;
        if silent.mix.original.solo {
            // A solo on an original that exists silences the dub.
            let original = dir.path().join("original.wav");
            write_wav(&original, 1, RATE, RATE as usize, |_, _| 0.1)?;
            silent.media.original = Some(store.add(&original, false)?);
        }
        Mixer::prepare_cached(&silent, &store, None, None, &cache)?;
        // Only the original, when it plays, is decoded.
        let original = if silent.mix.original.solo { u64::from(RATE) * 8 } else { 0 };
        assert_eq!(cache.bytes(), original, "A silent dub decoded its takes");
    }
    std::fs::remove_file(store.path(scene.lines[1].take.asset.as_deref().unwrap())?)?;
    let error = Mixer::prepare_cached(&scene, &store, None, None, &cache).err().context("A missing take was ignored")?;
    assert!(format!("{error:#}").contains("unavailable"), "{error:#}");
    // Without the broken line the rest of the scene mixes.
    scene.lines.remove(1);
    Mixer::prepare_cached(&scene, &store, None, None, &cache)?;
    Ok(())
}

#[cfg(windows)]
#[test]
fn the_preview_shows_only_the_latest_video() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let (first, second) = (dir.path().join("first.mp4"), dir.path().join("second.mp4"));
    media::write_test_clip(&first, 64, 48, 24, 24, &[])?;
    media::write_test_clip(&second, 96, 54, 24, 24, &[])?;
    let mut preview = media::Preview::new(|| {});
    let wait = |preview: &media::Preview| -> Option<anyhow::Result<media::Frame>> {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while std::time::Instant::now() < deadline {
            if let Some(frame) = preview.frame() {
                return Some(frame.map(|frame| match frame {
                    media::PreviewFrame::Rgba(frame) => frame,
                    media::PreviewFrame::Planes(_) => unreachable!("The preview hands out RGBA unless asked"),
                }));
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        None
    };
    // Switching videos quickly never shows a frame of the one replaced.
    for _ in 0..5 {
        preview.load(Some(first.clone()));
        preview.request(0.5);
        preview.load(Some(second.clone()));
    }
    preview.request(0.5);
    let frame = wait(&preview).context("No frame")??;
    assert_eq!((frame.width, frame.height), (96, 54));
    assert!((media::test_clip_frame(&frame) - 12.0).abs() < 0.5);
    preview.request(0.0);
    let frame = wait(&preview).context("No frame")??;
    assert!(media::test_clip_frame(&frame).abs() < 0.5);
    // A video that cannot be read reports an error instead of a frame.
    let broken = dir.path().join("broken.mp4");
    std::fs::write(&broken, b"not a video")?;
    preview.load(Some(broken));
    assert!(wait(&preview).context("No answer")?.is_err());
    // No video, no frames.
    preview.load(None);
    preview.request(0.3);
    std::thread::sleep(std::time::Duration::from_millis(100));
    assert!(preview.frame().is_none());
    Ok(())
}

#[test]
fn the_chosen_tracks_feed_the_original_and_background_channels() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let store = Store::new(dir.path().join("workspace"))?;
    let mut scene = Scene::new("Languages".into());
    for (index, level) in [0.2f32, 0.6].into_iter().enumerate() {
        let path = dir.path().join(format!("track{index}.wav"));
        write_wav(&path, 1, RATE, RATE as usize / 2, |_, _| level)?;
        scene.media.audio_tracks.push(crate::model::AudioTrack {
            index,
            asset: store.add(&path, false)?,
            label: String::new(),
            language: ["jpn", "rus"][index].into(),
            codec: "pcm".into(),
        });
    }
    scene.mix.auto_duck_enabled = false;
    let level = |scene: &Scene| -> Result<f32> {
        let mut out = vec![[0.0; 2]; 4_800];
        Mixer::prepare(scene, &store, None, None)?.render(4_800, &mut out)?;
        Ok(out[100][0])
    };
    // Russian as the original and Japanese as the background.
    scene.media.original_track = 1;
    scene.media.backing_track = 0;
    assert!((level(&scene)? - 0.8).abs() < 1e-3);
    scene.mix.backing.muted = true;
    assert!((level(&scene)? - 0.6).abs() < 1e-3, "The original plays the chosen track");
    scene.mix.backing.muted = false;
    scene.mix.original.muted = true;
    assert!((level(&scene)? - 0.2).abs() < 1e-3, "The background plays the other one");
    // No track chosen, or one that is gone, plays nothing there.
    scene.mix.original.muted = false;
    scene.media.backing_track = -1;
    scene.media.original_track = 5;
    assert_eq!(level(&scene)?, 0.0);
    Ok(())
}


/// Opening media from a folder whose path came back from `fs::canonicalize` (`\\?\D:\…`, as
/// after a storage move) and files that declare no duration (fragmented MP4 from web services).
#[cfg(windows)]
mod paths_and_durations {
    use crate::media::{self, write_test_clip};
    use anyhow::Result;
    use std::path::{Path, PathBuf};

    #[test]
    fn long_windows_paths_become_everyday_ones() {
        use crate::archive::simplified;
        assert_eq!(simplified(Path::new(r"\\?\D:\Projects\Dubline")), PathBuf::from(r"D:\Projects\Dubline"));
        assert_eq!(simplified(Path::new(r"\\?\UNC\nas\share\Dubline")), PathBuf::from(r"\\nas\share\Dubline"));
        assert_eq!(simplified(Path::new(r"D:\Projects")), PathBuf::from(r"D:\Projects"));
        assert_eq!(simplified(Path::new(r"\\nas\share")), PathBuf::from(r"\\nas\share"));
        // A store made from a long path keeps the everyday one.
        let dir = tempfile::tempdir().unwrap();
        let store = crate::archive::Store::new(std::fs::canonicalize(dir.path()).unwrap()).unwrap();
        assert!(!store.root().to_string_lossy().starts_with(r"\\?\"));
    }

    #[test]
    fn media_opens_through_a_long_path() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("clip.mp4");
        write_test_clip(&path, 160, 90, 24, 24, &[])?;
        let long = std::fs::canonicalize(&path)?;
        assert!(long.to_string_lossy().starts_with(r"\\?\"));
        assert!((media::probe(&long)?.duration - 1.0).abs() < 0.1);
        media::check(&long)?;
        Ok(())
    }

    /// Zeroes the duration fields of every `mvhd`, `tkhd` and `mdhd` box, as a fragmented MP4
    /// declares them.
    fn forget_durations(bytes: &mut [u8]) {
        for name in [&b"mvhd"[..], b"tkhd", b"mdhd"] {
            let mut at = 0;
            while let Some(found) = bytes[at..].windows(4).position(|window| window == name) {
                let start = at + found + 4;
                let version = bytes[start];
                // version 0: flags(3) created(4) modified(4) [id(4) reserved(4) for tkhd | timescale(4)] duration(4)
                let offset = match (name, version) {
                    (b"tkhd", 0) => start + 4 + 8 + 8,
                    (b"tkhd", _) => start + 4 + 16 + 8,
                    (_, 0) => start + 4 + 8 + 4,
                    _ => start + 4 + 16 + 4,
                };
                let width = if version == 0 { 4 } else { 8 };
                bytes[offset..offset + width].fill(0);
                at = start;
            }
        }
    }

    #[test]
    fn a_video_without_a_declared_duration_is_measured() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("clip.mp4");
        let sound = vec![[0.1f32, 0.1f32]; 48_000 * 2];
        write_test_clip(&path, 160, 90, 24, 48, &[&sound])?;
        let mut bytes = std::fs::read(&path)?;
        forget_durations(&mut bytes);
        let undeclared = dir.path().join("fragmented.mp4");
        std::fs::write(&undeclared, bytes)?;
        let info = media::probe(&undeclared)?;
        assert!((info.duration - 2.0).abs() < 0.1, "{}", info.duration);
        media::check(&undeclared)?;
        Ok(())
    }
}
