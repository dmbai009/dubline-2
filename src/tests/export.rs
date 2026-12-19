//! Video exports that keep the original picture (`media::mux`): every codec into MP4 and
//! Matroska packet for packet, the new sound in sync, ranges on and off keyframes, playback
//! through Windows and the exported file imported again.
use crate::audio::{Mixer, RATE, Stereo};
use crate::media::demux::{self, CodecId, Packet, TrackKind};
use crate::media::mux::{Format, Refusal};
use crate::media::video::{Player, nal};
use crate::media::{self, Acceleration, VideoOptions};
use anyhow::{Context, Result};
use std::path::{Path, PathBuf};

fn clip(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/media").join(name)
}

/// The picture packets of a file in decoding order.
fn video_packets(path: &Path) -> Result<(demux::Track, Vec<Packet>)> {
    let mut demuxer = demux::open(path)?;
    let track = demuxer.tracks().iter().find(|track| track.kind == TrackKind::Video).context("no video")?.clone();
    demuxer.select(&[track.index]);
    let mut packets = Vec::new();
    while let Some(packet) = demuxer.read()? {
        packets.push(packet);
    }
    Ok((track, packets))
}

/// The NAL units of an H.264 packet, whatever its framing.
fn units(packet: &Packet, annex_b: bool) -> Vec<Vec<u8>> {
    nal::units(&packet.data, if annex_b { 0 } else { 4 }).into_iter().map(<[u8]>::to_vec).collect()
}

fn settings(from: f64, to: f64, copy_video: bool) -> VideoOptions {
    VideoOptions { from, to, width: 320, height: 180, fps: 24, bitrate: 1_000_000, acceleration: Acceleration::Off, copy_video }
}

fn silence() -> Result<Mixer> {
    Mixer::samples(vec![[0.0; 2]; RATE as usize * 2])
}

/// How far two frames of a clip are apart: the mean difference of their RGB on a grid, so
/// that a reader that keeps the coded rows below the picture (Media Foundation does for HEVC
/// in MP4) compares too.
fn difference(a: &media::Frame, b: &media::Frame) -> f64 {
    let at = |frame: &media::Frame, x: usize, y: usize, channel: usize| {
        let (column, row) = (x * frame.width / 32, y * frame.height.min(frame.width * 9 / 16 + 1) / 18);
        f64::from(frame.rgba[(row * frame.width + column) * 4 + channel])
    };
    let mut total = 0.0;
    for y in 0..18 {
        for x in 0..32 {
            total += (0..3).map(|channel| (at(a, x, y, channel) - at(b, x, y, channel)).abs()).sum::<f64>();
        }
    }
    total / (32.0 * 18.0 * 3.0)
}

fn engine_frame(path: &Path, time: f64) -> Result<media::Frame> {
    Player::open(path)?.rgba_at(time, Some((64, 36)))
}

/// The clips of `tests/media` and the file types that hold their picture as it is.
const CLIPS: &[(&str, &[Format])] = &[
    ("h264_main.mp4", &[Format::Mp4, Format::Matroska]),
    ("h264_high10.mkv", &[Format::Mp4, Format::Matroska]),
    ("h264_high422.mkv", &[Format::Mp4, Format::Matroska]),
    ("h264.mov", &[Format::Mp4, Format::Matroska]),
    ("h264_fragmented.mp4", &[Format::Mp4, Format::Matroska]),
    ("h264_ts.ts", &[Format::Mp4, Format::Matroska]),
    ("hevc_main.mp4", &[Format::Mp4, Format::Matroska]),
    ("hevc_main10_cra.mkv", &[Format::Mp4, Format::Matroska]),
    ("hevc_pq.mkv", &[Format::Mp4, Format::Matroska]),
    ("av1_8.webm", &[Format::Mp4, Format::Matroska]),
    ("av1_10.mp4", &[Format::Mp4, Format::Matroska]),
    ("vp9_8.webm", &[Format::Mp4, Format::Matroska]),
    ("vp9_10.mkv", &[Format::Mp4, Format::Matroska]),
    ("vp8.webm", &[Format::Matroska]),
    ("mpeg2.mkv", &[Format::Matroska]),
    ("mpeg2_ts.ts", &[Format::Matroska]),
    ("mpeg4.avi", &[Format::Mp4, Format::Matroska]),
    ("mjpeg.avi", &[Format::Matroska]),
];

#[cfg(windows)]
#[test]
fn every_codec_is_copied_packet_for_packet_where_its_file_type_holds_it() -> Result<()> {
    let dir = tempfile::tempdir()?;
    for (name, formats) in CLIPS {
        let source = clip(name);
        let stream = media::mux::inspect(&source)?;
        assert_eq!((stream.holds(Format::Mp4), stream.holds(Format::Matroska)), (formats.contains(&Format::Mp4), formats.contains(&Format::Matroska)), "{name}");
        let info = media::probe(&source)?;
        // To the end of the picture, which Windows reads short for transport streams.
        let to = info.duration.max(stream.duration);
        let (track, packets) = video_packets(&source)?;
        let annex_b = track.codec == CodecId::H264 && track.private.is_empty();
        for format in [Format::Mp4, Format::Matroska] {
            let out = dir.path().join(format!("{name}.{}", format.extension()));
            media::export(&out, &source, &mut silence()?, settings(0.0, to, true), |_| Ok(()))?;
            let (copied_track, copied) = video_packets(&out).with_context(|| format!("{name} as {format:?}"))?;
            if !formats.contains(&format) {
                // The file type cannot hold the codec: the picture is encoded as H.264.
                assert_eq!(copied_track.codec, CodecId::H264, "{name} as {format:?}");
                assert_eq!(media::copy_refusal(&source, &settings(0.0, to, true), format), Some(Refusal::Container(stream.codec.clone(), Format::Matroska)));
                continue;
            }
            assert_eq!(media::copy_refusal(&source, &settings(0.0, to, true), format), None, "{name}");
            assert_eq!(copied_track.codec, track.codec, "{name} as {format:?}");
            assert_eq!(copied.len(), packets.len(), "{name} as {format:?}");
            for (index, (a, b)) in packets.iter().zip(&copied).enumerate() {
                if annex_b {
                    assert_eq!(units(a, true), units(b, false), "{name} as {format:?}: NAL units of picture {index}");
                } else {
                    assert_eq!(a.data, b.data, "{name} as {format:?}: picture {index}");
                }
                assert_eq!(a.keyframe, b.keyframe, "{name} as {format:?}: keyframe {index}");
                // AVI stores decoding times, which the copy turns into display times.
                if !track.decode_order_times {
                    assert!((a.pts - b.pts).abs() < 0.001, "{name} as {format:?}: picture {index} at {} instead of {}", b.pts, a.pts);
                }
            }
            // The copy carries the new sound and imports again, showing the same pictures.
            let report = media::check(&out)?;
            assert!(report.info.has_audio && report.audio.iter().all(|(stream, problem)| stream.codec == "aac" && problem.is_none()), "{name} as {format:?}");
            assert!((report.info.duration - info.duration).abs() < 0.2, "{name} as {format:?}: {} s", report.info.duration);
            for time in [0.3, 1.25] {
                let gap = difference(&engine_frame(&source, time)?, &engine_frame(&out, time)?);
                assert!(gap < 0.5, "{name} as {format:?}: the picture at {time} s differs by {gap}");
            }
        }
    }
    Ok(())
}

/// Whether Windows shows the picture `source` shows at each time, not one a frame before or
/// after it.
fn windows_shows(path: &Path, source: &Path) -> Result<bool> {
    let mut windows = media::windows_video(path)?;
    for time in [0.5, 1.25] {
        let shown = windows.frame(time, Some((64, 36)))?;
        let gaps: Vec<f64> = [time - 1.0 / 24.0, time, time + 1.0 / 24.0].iter().map(|at| Ok(difference(&shown, &engine_frame(source, *at)?))).collect::<Result<_>>()?;
        // Neighbours may look alike (AV1 at a low bitrate repeats pictures).
        if !(gaps[1] < 25.0 && gaps[1] <= gaps[0].min(gaps[2]) + 0.05) {
            return Ok(false);
        }
    }
    Ok(true)
}

#[cfg(windows)]
#[test]
fn copies_play_in_windows_at_the_times_of_their_source() -> Result<()> {
    let dir = tempfile::tempdir()?;
    // With a file of the same codec and type made by FFmpeg, where there is one: Windows may
    // lack the decoder (HEVC, AV1 and VP9 come from the Store) or misread such files alike
    // (it keeps the coded rows below an HEVC picture in MP4).
    for (name, format, reference) in [
        ("h264_main.mp4", Format::Mp4, Some("h264_main.mp4")),
        ("h264_main.mp4", Format::Matroska, None),
        ("h264.mov", Format::Mp4, Some("h264.mov")),
        ("h264_ts.ts", Format::Mp4, Some("h264_main.mp4")),
        ("hevc_main10_cra.mkv", Format::Mp4, Some("hevc_main.mp4")),
        ("av1_8.webm", Format::Mp4, Some("av1_10.mp4")),
        ("vp9_8.webm", Format::Mp4, None),
        ("mpeg4.avi", Format::Mp4, None),
    ] {
        let source = clip(name);
        if let Some(reference) = reference
            && !windows_shows(&clip(reference), &clip(reference)).unwrap_or(false)
        {
            continue;
        }
        let out = dir.path().join(format!("{name}.{}", format.extension()));
        media::export(&out, &source, &mut silence()?, settings(0.0, media::probe(&source)?.duration, true), |_| Ok(()))?;
        if reference.is_none() && media::windows_video(&out).is_err() {
            continue;
        }
        assert!(windows_shows(&out, &source)?, "{name} as {format:?}: Windows shows other pictures");
    }
    Ok(())
}

/// Two seconds of silence with a click at `at` seconds.
fn click(at: f64) -> Vec<Stereo> {
    let mut sound = vec![[0.0; 2]; RATE as usize * 2];
    let start = (at * f64::from(RATE)) as usize;
    sound[start..start + 48].fill([0.8; 2]);
    sound
}

fn onset(path: &Path) -> Result<f64> {
    let mut frames = 0u64;
    let mut found = None;
    media::decode_audio(path, |[left, _]| {
        if found.is_none() && left.abs() > 0.2 {
            found = Some(frames);
        }
        frames += 1;
        Ok(())
    })?;
    Ok(found.context("no click")? as f64 / f64::from(RATE))
}

#[test]
fn media_stress_copy_keeps_the_same_video_track_as_the_preview() -> Result<()> {
    use filmcraft_matroska as mkv;
    let dir = tempfile::tempdir()?;
    let source = dir.path().join("angles.mkv");
    let (one, a) = video_packets(&clip("vp8.webm"))?;
    let (two, b) = video_packets(&clip("vp9_8.webm"))?;
    let make = |track: &demux::Track| {
        let mut spec = mkv::TrackSpec::new(mkv::TrackKind::Video, track.codec_name.clone());
        spec.video_size = Some((track.width, track.height));
        spec.default_duration_ns = Some(41_666_667);
        spec
    };
    let mut first = make(&one);
    first.name = Some("A".into());
    let mut writer = mkv::MkvWriter::new(std::fs::File::create(&source)?, vec![first, make(&two)], Default::default())?;
    for (one, two) in a.iter().zip(&b) {
        for (index, packet) in [one, two].iter().enumerate() {
            writer.write_frame(index, (packet.pts * 1e9).round() as i64, packet.keyframe, &packet.data, None)?;
        }
    }
    writer.finish()?;
    // TrackSpec omits FlagDefault. Replace the first track's one-byte name
    // with FlagDefault = false, keeping the length of its element.
    let mut bytes = std::fs::read(&source)?;
    let at = bytes.windows(4).position(|w| w == [0x53, 0x6e, 0x81, b'A']).context("track name")?;
    bytes[at..at + 4].copy_from_slice(&[0x88, 0x40, 0x01, 0x00]);
    std::fs::write(&source, bytes)?;
    let preview = Player::open(&source)?;
    assert_eq!(preview.track().codec, CodecId::Vp9);
    let out = dir.path().join("copy.mkv");
    media::mux::copy(&mut std::fs::File::create(&out)?, Format::Matroska, &source, media::mux::Start::Beginning, None, None, false, &|_| Ok(()))?;
    let (copied, packets) = video_packets(&out)?;
    assert_eq!(copied.codec, preview.track().codec);
    assert_eq!(packets[0].data, b[0].data);
    Ok(())
}

#[cfg(windows)]
#[test]
fn media_stress_exact_frame_range_never_appends_an_extra_picture() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let source = clip("h264_main.mp4");
    let out = dir.path().join("range.mp4");
    let mut options = settings(0.1, 0.8, false);
    options.fps = 30;
    media::export(&out, &source, &mut Mixer::samples(click(0.5))?, options, |_| Ok(()))?;
    assert_eq!(video_packets(&out)?.1.len(), 21);
    assert!((onset(&out)? - 0.4).abs() < 0.003);
    Ok(())
}

#[cfg(windows)]
#[test]
fn media_stress_cancel_does_not_start_another_encoder_or_overwrite_output() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let source = clip("h264_main.mp4");
    let out = dir.path().join("previous.mp4");
    for copy in [true, false] {
        std::fs::write(&out, b"previous")?;
        let mut options = settings(0.0, 1.0, copy);
        options.acceleration = Acceleration::Auto;
        let cancelled = std::cell::Cell::new(false);
        let result = media::export(&out, &source, &mut silence()?, options, |progress| {
            if progress > 0.0 && !cancelled.replace(true) {
                anyhow::bail!("cancelled by user");
            }
            Ok(())
        });
        assert_eq!(result.unwrap_err().to_string(), "cancelled by user");
        assert_eq!(std::fs::read(&out)?, b"previous");
    }
    Ok(())
}

#[cfg(windows)]
#[test]
fn the_new_sound_stays_in_sync_with_the_copied_picture() -> Result<()> {
    let dir = tempfile::tempdir()?;
    // h264_main.mp4 has B-frames and an edit list; the copies keep neither offset.
    for name in ["h264_main.mp4", "hevc_main10_cra.mkv"] {
        let source = clip(name);
        for format in [Format::Mp4, Format::Matroska] {
            for (from, to) in [(0.0, 2.0), (0.5, 1.5)] {
                let out = dir.path().join(format!("{name}-{from}.{}", format.extension()));
                media::export(&out, &source, &mut Mixer::samples(click(1.0))?, settings(from, to, true), |_| Ok(()))?;
                assert_eq!(media::copy_refusal(&source, &settings(from, to, true), format), None, "{name} from {from}");
                let at = onset(&out)?;
                assert!((at - (1.0 - from)).abs() < 0.003, "{name} as {format:?} from {from}: the click sounds at {at}");
                // The picture at the click is the source's picture at the click.
                let gap = difference(&engine_frame(&out, 1.0 - from)?, &engine_frame(&source, 1.0)?);
                assert!(gap < 0.5, "{name} as {format:?} from {from}: picture off by {gap}");
            }
        }
    }
    Ok(())
}

#[cfg(windows)]
#[test]
fn ranges_copy_from_a_keyframe_and_are_encoded_from_anywhere_else() -> Result<()> {
    let dir = tempfile::tempdir()?;
    // Keyframes every 12 pictures (0.5 s) at 24 fps.
    let source = clip("h264_main.mp4");
    let (_, packets) = video_packets(&source)?;
    let out = dir.path().join("keyframe.mp4");
    media::export(&out, &source, &mut silence()?, settings(0.5, 1.5, true), |_| Ok(()))?;
    let (_, copied) = video_packets(&out)?;
    let first = packets.iter().position(|packet| packet.keyframe && (packet.pts - 0.5).abs() < 0.01).context("keyframe")?;
    assert_eq!(copied.len(), 24);
    assert!(copied.iter().zip(&packets[first..]).all(|(a, b)| a.data == b.data && (a.pts - (b.pts - 0.5)).abs() < 1e-6));
    assert!((media::probe(&out)?.duration - 1.0).abs() < 0.05);
    // Between keyframes the picture is encoded, from where the range starts.
    let off = settings(0.6, 1.5, true);
    assert_eq!(media::copy_refusal(&source, &off, Format::Mp4), Some(Refusal::Keyframe { before: 0.5, after: Some(1.0) }));
    let out = dir.path().join("between.mp4");
    media::export(&out, &source, &mut silence()?, off, |_| Ok(()))?;
    let (_, encoded) = video_packets(&out)?;
    assert!(!encoded.iter().any(|packet| packets.iter().any(|source| source.data == packet.data)));
    let gap = difference(&engine_frame(&out, 0.2)?, &engine_frame(&source, 0.8)?);
    assert!(gap < 8.0, "The encoded range starts elsewhere ({gap})");
    // An open GOP: the range ends with the pictures shown before the next keyframe, decoded
    // after it, and starts without those of its own keyframe.
    let source = clip("hevc_main10_cra.mkv");
    let out = dir.path().join("open.mkv");
    media::export(&out, &source, &mut silence()?, settings(0.5, 1.5, true), |_| Ok(()))?;
    let mut player = Player::open(&out)?;
    let mut shown = Vec::new();
    while let Some(frame) = player.next_frame()? {
        shown.push(frame.pts);
    }
    let inside = shown.iter().filter(|time| **time < 1.0 - 1e-3).count();
    assert_eq!(inside, 24, "{shown:?}");
    assert!(shown[0].abs() < 1e-3);
    for time in [0.0, 0.95] {
        let gap = difference(&engine_frame(&out, time)?, &engine_frame(&source, time + 0.5)?);
        assert!(gap < 0.5, "Open GOP copy at {time} s: {gap}");
    }
    Ok(())
}

#[cfg(windows)]
#[test]
fn the_rotation_of_the_picture_is_kept() -> Result<()> {
    let dir = tempfile::tempdir()?;
    // h264_main.mp4 turned a quarter: its first `tkhd` (the picture's) gets a rotation matrix.
    let mut bytes = std::fs::read(clip("h264_main.mp4"))?;
    let tkhd = bytes.windows(4).position(|window| window == b"tkhd").context("tkhd")? + 4;
    let matrix: [i32; 9] = [0, 0x10000, 0, -0x10000, 0, 0, 180 << 16, 0, 0x4000_0000];
    let at = tkhd + 40;
    for (index, value) in matrix.iter().enumerate() {
        bytes[at + index * 4..at + index * 4 + 4].copy_from_slice(&value.to_be_bytes());
    }
    let source = dir.path().join("turned.mp4");
    std::fs::write(&source, &bytes)?;
    let out = dir.path().join("copy.mp4");
    media::export(&out, &source, &mut silence()?, settings(0.0, 2.0, true), |_| Ok(()))?;
    let copied = std::fs::read(&out)?;
    let tkhd = copied.windows(4).position(|window| window == b"tkhd").context("tkhd")? + 4;
    let read: Vec<i32> = (0..9).map(|index| i32::from_be_bytes(copied[tkhd + 40 + index * 4..tkhd + 44 + index * 4].try_into().unwrap())).collect();
    assert_eq!(read, matrix);
    Ok(())
}
