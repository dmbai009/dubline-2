//! The in-app video engine against the synthetic clips of `tests/media` (see its README):
//! every frame of every codec, frame-accurate seeking, durations, packet counts, colour,
//! fallback between decoders, and damaged files.
use crate::media::demux::{self, Packet, Track, TrackKind};
use crate::media::video::{Backend, ColorInfo, Factory, Matrix, PixelFormat, Player, Primaries, Samples, Transfer, VideoDecoder, VideoFrame};
use anyhow::{Context, Result, bail};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::time::Duration;

fn clip(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/media").join(name)
}

/// SHA-256 of a frame laid out as FFmpeg's planar formats: Y, Cb, Cr rows, 16-bit samples
/// little-endian. NV12 and P010 (from graphics card decoders) are split into planes, P010
/// shifted down to its 10 bits, so that a picture hashes the same in every layout.
pub(super) fn hash(frame: &VideoFrame) -> String {
    let mut sha = Sha256::new();
    let wide = frame.format.bit_depth() > 8;
    let put = |sha: &mut Sha256, value: u16| if wide { sha.update(value.to_le_bytes()) } else { sha.update([value as u8]) };
    if let PixelFormat::Nv12 | PixelFormat::P010 = frame.format {
        let shift = if frame.format == PixelFormat::P010 { 6 } else { 0 };
        let luma = &frame.planes[0];
        for row in 0..frame.height {
            for column in 0..frame.width {
                put(&mut sha, luma.samples.get(luma.offset + row * luma.stride + column) >> shift);
            }
        }
        let chroma = &frame.planes[1];
        for component in 0..2 {
            for row in 0..frame.height.div_ceil(2) {
                for column in 0..frame.width.div_ceil(2) {
                    put(&mut sha, chroma.samples.get(chroma.offset + row * chroma.stride + column * 2 + component) >> shift);
                }
            }
        }
        return hex::encode(sha.finalize());
    }
    for plane in &frame.planes {
        for row in 0..plane.height {
            let start = plane.offset + row * plane.stride;
            match &plane.samples {
                Samples::U8(data) => sha.update(&data[start..start + plane.width]),
                Samples::U16(data) => {
                    for &value in &data[start..start + plane.width] {
                        put(&mut sha, value);
                    }
                }
            }
        }
    }
    hex::encode(sha.finalize())
}

/// The per-frame hashes FFmpeg wrote with `-f framehash -hash sha256`.
fn reference_hashes(name: &str) -> Result<Vec<String>> {
    let text = std::fs::read_to_string(clip(name))?;
    Ok(text.lines().filter(|line| !line.starts_with('#')).filter_map(|line| line.rsplit(',').next()).map(|hash| hash.trim().to_owned()).collect())
}

/// Every frame in display order with its time and hash.
fn decode_all(player: &mut Player) -> Result<Vec<(f64, String)>> {
    let mut frames = Vec::new();
    while let Some(frame) = player.next_frame()? {
        frames.push((frame.pts, hash(&frame)));
    }
    Ok(frames)
}

/// Clips whose decoders match FFmpeg bit for bit.
const EXACT: &[(&str, &str)] = &[
    ("h264_main.mp4", "h264_main.sha256"),
    ("h264_high10.mkv", "h264_high10.sha256"),
    ("h264_high422.mkv", "h264_high422.sha256"),
    ("h264.mov", "h264.sha256"),
    ("h264_fragmented.mp4", "h264_fragmented.sha256"),
    ("hevc_main.mp4", "hevc_main.sha256"),
    ("hevc_main10_cra.mkv", "hevc_main10_cra.sha256"),
    ("hevc_pq.mkv", "hevc_pq.sha256"),
    ("av1_8.webm", "av1_8.sha256"),
    ("av1_10.mp4", "av1_10.sha256"),
    ("vp9_8.webm", "vp9_8.sha256"),
    ("vp9_10.mkv", "vp9_10.sha256"),
    ("vp8.webm", "vp8.sha256"),
];

fn software() -> Vec<Factory> {
    vec![Factory::software()]
}

#[test]
fn every_frame_matches_the_reference_decoder() -> Result<()> {
    for (name, reference) in EXACT {
        let expected = reference_hashes(reference)?;
        let mut player = Player::with_factories(&clip(name), software())?;
        assert_eq!(player.backend(), Some(Backend::Software), "{name}");
        let frames = decode_all(&mut player)?;
        assert_eq!(frames.len(), expected.len(), "{name}: frame count");
        // Fragmented MP4 has no edit list to take out the B-frame delay: its video starts
        // two frames in.
        let start = frames[0].0;
        assert!(start == 0.0 || name.contains("fragmented") && (start - 2.0 / 24.0).abs() < 1e-3, "{name}: starts at {start}");
        for (index, ((pts, got), want)) in frames.iter().zip(&expected).enumerate() {
            assert_eq!(got, want, "{name}: frame {index} differs");
            assert!((pts - start - index as f64 / 24.0).abs() < 0.002, "{name}: frame {index} at {pts}");
        }
        let info = player.info();
        assert_eq!((info.width, info.height, info.fps), (320, 180, 24.0), "{name}");
        assert!((info.duration - 2.0).abs() < 0.1, "{name}: duration {}", info.duration);
    }
    Ok(())
}

/// Box averages of 10×10 luma blocks: the luma of the 32×18 4:2:0 thumbnails FFmpeg wrote
/// with `scale=32:18:flags=area` (864 bytes a frame, luma first).
fn thumbnail(frame: &VideoFrame) -> Vec<f64> {
    let mut out = vec![0.0; 32 * 18];
    let plane = &frame.planes[0];
    for (index, value) in out.iter_mut().enumerate() {
        let (bx, by) = (index % 32, index / 32);
        let mut sum = 0.0;
        for y in by * 10..by * 10 + 10 {
            for x in bx * 10..bx * 10 + 10 {
                sum += match frame.format {
                    PixelFormat::Rgba8 => {
                        let at = plane.offset + y * plane.stride + x * 4;
                        let [r, g, b] = [0, 1, 2].map(|channel| f64::from(plane.samples.get(at + channel)));
                        0.299 * r + 0.587 * g + 0.114 * b
                    }
                    _ => f64::from(plane.samples.get(plane.offset + y * plane.stride + x)),
                };
            }
        }
        *value = sum / 100.0;
    }
    out
}

#[test]
fn decoders_of_older_codecs_stay_within_a_step_of_the_reference() -> Result<()> {
    for (name, reference, frames) in [("mpeg2.mkv", "mpeg2.thumbs", 48), ("mpeg4.avi", "mpeg4.thumbs", 48), ("mjpeg.avi", "mjpeg.thumbs", 12), ("mpeg2_ts.ts", "mpeg2_ts.thumbs", 48)] {
        let expected = std::fs::read(clip(reference))?;
        let mut player = Player::with_factories(&clip(name), software())?;
        let mut count = 0;
        while let Some(frame) = player.next_frame()? {
            let thumb = &expected[count * 864..count * 864 + 576];
            let ours = thumbnail(&frame);
            let worst = ours.iter().zip(thumb).map(|(a, b)| (a - f64::from(*b)).abs()).fold(0.0, f64::max);
            // Motion JPEG comes out as RGB: its luma is computed back, a little off at colour edges.
            let limit = if frame.format == PixelFormat::Rgba8 { 6.0 } else { 3.0 };
            assert!(worst <= limit, "{name}: frame {count} is off by {worst}");
            assert!((frame.pts - count as f64 / 24.0).abs() < 0.002 || name.ends_with(".ts"), "{name}: frame {count} at {}", frame.pts);
            count += 1;
        }
        assert_eq!(count, frames, "{name}: frame count");
    }
    Ok(())
}

/// Times to seek to: forwards and backwards, on and just before keyframes (every 12 frames),
/// between frames, the start and the end.
fn seek_times() -> Vec<f64> {
    let mut times = vec![1.0, 0.0, 0.49, 0.5, 0.51, 1.99, 0.98, 0.999, 1.0 + 1e-4, 1.5, 0.25, 0.26, 1.2, 0.03, 1.47, 3.0];
    let mut seed = 7u64;
    for _ in 0..24 {
        seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
        times.push((seed >> 11) as f64 / (1u64 << 53) as f64 * 2.0);
    }
    times
}

#[test]
fn seeking_lands_on_the_frame_shown_at_that_time() -> Result<()> {
    // B-frames, open-GOP CRA keyframes, AV1 and VP9 hidden frames, MPEG B-pictures.
    for name in ["h264_main.mp4", "h264_high10.mkv", "hevc_main10_cra.mkv", "av1_8.webm", "vp9_8.webm", "vp8.webm", "mpeg2.mkv", "mpeg4.avi", "h264_fragmented.mp4"] {
        let frames = decode_all(&mut Player::with_factories(&clip(name), software())?)?;
        let mut player = Player::with_factories(&clip(name), software())?;
        for time in seek_times() {
            let target = time.min(2.0 - 0.5 / 24.0);
            // Before the first frame (fragmented MP4 starts two frames in) the first one shows.
            let expected = frames.iter().rev().find(|(pts, _)| *pts <= target + 1e-6).or(frames.first()).context("no frame")?;
            let frame = player.frame_at(time)?;
            assert_eq!(hash(&frame), expected.1, "{name}: at {time} shows {} instead of {}", frame.pts, expected.0);
        }
    }
    Ok(())
}

#[test]
fn containers_report_their_packets_keyframes_and_durations() -> Result<()> {
    // (clip, video packets, video keyframes, other packets, duration)
    let expected: &[(&str, usize, usize, usize, f64)] = &[
        ("h264_main.mp4", 48, 4, 95, 2.0),
        ("h264_fragmented.mp4", 48, 4, 0, 2.0),
        ("h264.mov", 48, 4, 0, 2.0),
        ("hevc_main10_cra.mkv", 48, 4, 101, 2.008),
        ("av1_8.webm", 48, 4, 0, 2.0),
        ("vp9_10.mkv", 48, 4, 0, 2.0),
        ("mpeg2.mkv", 48, 5, 0, 2.0),
        ("mpeg4.avi", 48, 5, 0, 2.0),
        ("mjpeg.avi", 12, 12, 0, 0.5),
        ("mpeg2_ts.ts", 48, 5, 0, 2.0),
    ];
    for (name, video, keyframes, other, duration) in expected {
        let mut demuxer = demux::open(&clip(name))?;
        let track = demuxer.tracks().iter().position(|track| track.kind == TrackKind::Video).context("video")?;
        let (mut packets, mut keys, mut rest) = (0, 0, 0);
        while let Some(packet) = demuxer.read()? {
            if packet.track == track {
                packets += 1;
                keys += usize::from(packet.keyframe);
            } else {
                rest += 1;
            }
        }
        assert_eq!((packets, keys, rest), (*video, *keyframes, *other), "{name}");
        let measured = demuxer.duration().context("duration")?;
        assert!((measured - duration).abs() < 0.05, "{name}: duration {measured}");
        if let Some(times) = demuxer.keyframes(track) {
            assert_eq!(times.len(), *keyframes, "{name}: keyframe index");
        }
    }
    Ok(())
}

#[test]
fn a_matroska_file_without_a_declared_duration_is_measured() -> Result<()> {
    // Renames the Info/Duration element (0x4489) to an unknown one of the same size.
    let mut bytes = std::fs::read(clip("vp9_8.webm"))?;
    let at = bytes.windows(2).position(|window| window == [0x44, 0x89]).context("Duration element")?;
    bytes[at + 1] = 0x88;
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("live.webm");
    std::fs::write(&path, &bytes)?;
    let player = Player::with_factories(&path, software())?;
    assert!((player.info().duration - 2.0).abs() < 0.05, "{}", player.info().duration);
    assert!((crate::media::probe(&path)?.duration - 2.0).abs() < 0.05);
    Ok(())
}

#[test]
fn colour_comes_from_the_bitstream_with_the_container_as_fallback() -> Result<()> {
    let mut player = Player::with_factories(&clip("hevc_pq.mkv"), software())?;
    // The container says only the matrix and range; the HEVC VUI says the rest.
    assert_eq!(player.track().color.map(|color| color.matrix), Some(Matrix::Bt2020Ncl));
    let frame = player.frame_at(0.5)?;
    assert_eq!(frame.format, PixelFormat::Yuv { chroma: crate::media::video::Chroma::C420, bits: 10 });
    assert_eq!((frame.color.primaries, frame.color.transfer, frame.color.matrix, frame.color.full_range), (Primaries::Bt2020, Transfer::Pq, Matrix::Bt2020Ncl, Some(false)));
    assert!(frame.color.is_hdr());
    // SDR clips that say nothing are BT.709 for HD-like sizes once guessed.
    let sdr = Player::with_factories(&clip("vp9_8.webm"), software())?.frame_at(0.5)?;
    assert!(!sdr.color.is_hdr());
    assert_eq!(ColorInfo::default().guess(1280, 720).matrix, Matrix::Bt709);
    Ok(())
}

/// A decoder that works for a few packets and then fails, as a hardware decoder might.
struct Failing {
    inner: Box<dyn VideoDecoder>,
    packets: usize,
    fail_after: Option<usize>,
    seeks: usize,
}

impl VideoDecoder for Failing {
    fn name(&self) -> String {
        "failing test decoder".into()
    }
    fn decode(&mut self, packet: &Packet) -> Result<()> {
        self.packets += 1;
        if self.fail_after.map_or(self.seeks >= 2, |limit| self.packets > limit) {
            bail!("injected failure");
        }
        self.inner.decode(packet)
    }
    fn flush(&mut self) -> Result<()> {
        self.inner.flush()
    }
    fn receive(&mut self) -> Option<VideoFrame> {
        self.inner.receive()
    }
    fn reset_for_seek(&mut self) {
        self.seeks += 1;
        self.inner.reset_for_seek();
    }
}

/// With no packet limit, fail on the first packet after the second seek.
fn failing_after(packets: Option<usize>) -> Factory {
    Factory::new(Backend::Nvdec, move |track: &Track| {
        Ok(Box::new(Failing { inner: crate::media::video::software_decoder(track)?, packets: 0, fail_after: packets, seeks: 0 }) as Box<dyn VideoDecoder>)
    })
}

#[test]
#[cfg(windows)]
fn media_stress_resizing_a_paused_windows_picture_honours_the_new_size() -> Result<()> {
    let mut reader = crate::media::windows_video(&clip("h264_main.mp4"))?;
    let full = reader.frame(0.5, None)?;
    let thumbnail = reader.frame(0.5, Some((160, 90)))?;
    assert_eq!((thumbnail.width, thumbnail.height), (160, 90));
    assert_eq!(reader.frame(0.5, None)?.rgba, full.rgba);
    Ok(())
}

#[test]
fn media_stress_decoder_failure_on_the_first_packet_after_rewinding() -> Result<()> {
    let path = clip("vp9_8.webm");
    let mut player = Player::with_factories(&path, vec![failing_after(None), Factory::software()])?;
    let first = player.frame_at(1.5)?;
    assert_eq!(player.backend(), Some(Backend::Nvdec));
    assert!((first.pts - 1.5).abs() < 1e-3);
    let expected = Player::with_factories(&path, software())?.frame_at(0.0)?;
    let rewound = player.frame_at(0.0)?;
    assert_eq!(player.backend(), Some(Backend::Software));
    assert_eq!(rewound.pts, expected.pts);
    assert_eq!(hash(&rewound), hash(&expected));
    Ok(())
}

#[test]
fn a_failing_decoder_hands_over_to_the_next_one_without_losing_frames() -> Result<()> {
    for name in ["h264_main.mp4", "hevc_main10_cra.mkv", "vp9_8.webm"] {
        let expected = decode_all(&mut Player::with_factories(&clip(name), software())?)?;
        // Fails in the middle of the second GOP: the software decoder starts again from its
        // keyframe and the frames already handed out are not repeated.
        let mut player = Player::with_factories(&clip(name), vec![failing_after(Some(17)), Factory::software()])?;
        assert_eq!(player.backend(), Some(Backend::Nvdec));
        let frames = decode_all(&mut player)?;
        assert_eq!(player.backend(), Some(Backend::Software), "{name}");
        assert_eq!(frames, expected, "{name}");
        // A failure during a seek still lands on the right frame.
        let mut player = Player::with_factories(&clip(name), vec![failing_after(Some(3)), Factory::software()])?;
        let frame = player.frame_at(1.3)?;
        let shown = expected.iter().rev().find(|(pts, _)| *pts <= 1.3 + 1e-6).context("frame")?;
        assert_eq!(hash(&frame), shown.1, "{name}");
    }
    // A backend that refuses the track is skipped; none left is an error that says why.
    let refusing = Factory::new(Backend::D3d11va, |_: &Track| bail!("no device"));
    let mut player = Player::with_factories(&clip("av1_8.webm"), vec![refusing.clone(), Factory::software()])?;
    assert_eq!(player.backend(), Some(Backend::Software));
    player.frame_at(0.2)?;
    let error = Player::with_factories(&clip("av1_8.webm"), vec![refusing]).err().context("no decoder")?;
    assert!(format!("{error:#}").contains("no device"), "{error:#}");
    Ok(())
}

/// Decodes and seeks through a file, whatever it holds.
fn exercise(path: &Path) {
    let Ok(mut player) = Player::with_factories(path, software()) else { return };
    let mut frames = 0;
    while let Ok(Some(_)) = player.next_frame() {
        frames += 1;
        if frames > 200 {
            break;
        }
    }
    for time in [1.5, 0.2, 1.0, 0.7] {
        let _ = player.frame_at(time);
    }
    let _ = crate::media::probe(path);
}

#[test]
fn damaged_files_fail_or_play_but_never_crash_or_hang() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let names = ["h264_main.mp4", "h264_high10.mkv", "hevc_main10_cra.mkv", "av1_10.mp4", "vp9_10.mkv", "vp8.webm", "mpeg2.mkv", "mpeg4.avi", "mjpeg.avi", "mpeg2_ts.ts"];
    let mut damaged = Vec::new();
    let mut seed = 11u64;
    let mut random = move || {
        seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
        (seed >> 33) as usize
    };
    for name in names {
        let bytes = std::fs::read(clip(name))?;
        let extension = Path::new(name).extension().and_then(|ext| ext.to_str()).unwrap_or("bin");
        for (index, keep) in [0.07, 0.5, 0.93].into_iter().enumerate() {
            let path = dir.path().join(format!("{name}.cut{index}.{extension}"));
            std::fs::write(&path, &bytes[..(bytes.len() as f64 * keep) as usize])?;
            damaged.push(path);
        }
        for round in 0..3 {
            let mut flipped = bytes.clone();
            // Leave the first kilobyte (container headers) mostly alone so decoders get to work.
            for _ in 0..(20 + round * 40) {
                let at = 1024 + random() % (flipped.len() - 1024);
                flipped[at] ^= 1 << (random() % 8);
            }
            let path = dir.path().join(format!("{name}.flip{round}.{extension}"));
            std::fs::write(&path, &flipped)?;
            damaged.push(path);
        }
    }
    let (done, finished) = crossbeam_channel::bounded(1);
    let worker = std::thread::spawn(move || {
        for path in &damaged {
            exercise(path);
        }
        let _ = done.send(());
    });
    assert!(finished.recv_timeout(Duration::from_secs(240)).is_ok(), "A damaged file hung the engine");
    assert!(worker.join().is_ok(), "A damaged file crashed the engine");
    Ok(())
}

#[test]
fn imports_check_and_preview_the_new_formats() -> Result<()> {
    for (name, codec) in [("hevc_main10_cra.mkv", "hevc"), ("av1_10.mp4", "av1"), ("vp9_10.mkv", "vp9"), ("h264_high422.mkv", "h264"), ("mpeg4.avi", "mpeg4"), ("vp8.webm", "vp8")] {
        let path = clip(name);
        let report = crate::media::check(&path)?;
        assert_eq!(report.video.tag, codec, "{name}");
        assert!(!report.portable && report.needs_working_copy(), "{name}");
        assert!((report.info.duration - 2.0).abs() < 0.05 && report.info.width == 320, "{name}: {:?}", report.info);
        let mut video = crate::media::open_video(&path, false)?;
        let frame = video.frame(1.0, Some((160, 90)))?;
        assert_eq!((frame.width, frame.height), (160, 90), "{name}");
        // testsrc2 is bright and colourful, never black.
        let mean = frame.rgba.iter().map(|byte| f64::from(*byte)).sum::<f64>() / frame.rgba.len() as f64;
        assert!(mean > 60.0, "{name}: mean {mean}");
    }
    Ok(())
}

#[test]
fn media_stress_a_small_seek_crosses_a_frame_boundary_while_paused() -> Result<()> {
    let path = clip("vp9_8.webm");
    let mut reference = Player::with_factories(&path, software())?;
    let mut preview = crate::media::Preview::new(|| {});
    preview.set_planes(true);
    preview.load(Some(path));
    for at in [0.499, 0.501, 0.499] {
        let expected = reference.frame_at(at)?.pts;
        preview.request(at);
        let deadline = std::time::Instant::now() + Duration::from_secs(3);
        loop {
            if let Some(result) = preview.frame()
                && let crate::media::PreviewFrame::Planes(frame) = result?
                && (frame.pts - expected).abs() < 1e-6
            {
                break;
            }
            assert!(std::time::Instant::now() < deadline, "Preview missed {expected} after seeking to {at}");
            std::thread::sleep(Duration::from_millis(5));
        }
    }
    Ok(())
}

#[test]
fn the_preview_settles_on_the_latest_request_while_scrubbing() -> Result<()> {
    let path = clip("hevc_main10_cra.mkv");
    let expected = crate::media::open_video(&path, false)?.frame(0.7, Some((1280, 720)))?;
    let mut preview = crate::media::Preview::new(|| {});
    preview.load(Some(path));
    // Requests faster than frames decode: older ones are dropped or interrupted.
    for step in 0..40 {
        preview.request(f64::from(step) * 0.05);
    }
    preview.request(0.7);
    let deadline = std::time::Instant::now() + Duration::from_secs(20);
    let mut settled = false;
    while std::time::Instant::now() < deadline && !settled {
        if let Some(frame) = preview.frame() {
            settled = matches!(frame?, crate::media::PreviewFrame::Rgba(frame) if frame.rgba == expected.rgba);
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(settled, "The preview did not show the frame at 0.7 s");
    Ok(())
}

#[test]
fn the_preview_settles_on_the_latest_request_while_scrubbing_decoded_frames() -> Result<()> {
    let path = clip("hevc_main10_cra.mkv");
    let expected = crate::media::open_video(&path, false)?.video_frame(0.7)?;
    let mut preview = crate::media::Preview::new(|| {});
    preview.set_planes(true);
    preview.load(Some(path));
    for step in 0..40 {
        preview.request(f64::from(step) * 0.05);
    }
    preview.request(0.7);
    let deadline = std::time::Instant::now() + Duration::from_secs(20);
    let mut settled = false;
    while std::time::Instant::now() < deadline && !settled {
        if let Some(frame) = preview.frame() {
            settled = matches!(frame?, crate::media::PreviewFrame::Planes(frame) if frame.pts == expected.pts && hash(&frame) == hash(&expected));
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(settled, "The preview did not show the frame at 0.7 s");
    // Back to RGBA: the frame shown comes again in that form.
    preview.set_planes(false);
    let deadline = std::time::Instant::now() + Duration::from_secs(20);
    let mut rgba = false;
    while std::time::Instant::now() < deadline && !rgba {
        rgba = matches!(preview.frame(), Some(Ok(crate::media::PreviewFrame::Rgba(_))));
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(rgba, "The preview did not switch back to RGBA");
    Ok(())
}

/// Of the frames near `time`, how many frames away the one most like `frame` is.
fn offset_of(engine: &mut Player, frame: &crate::media::Frame, time: f64, rate: f64) -> Result<i32> {
    let mut best = (f64::MAX, 0);
    for step in -6i32..=6 {
        let at = time + f64::from(step) / rate;
        let Ok(other) = engine.rgba_at(at.max(0.0), Some((frame.width, frame.height))) else { continue };
        if other.rgba.len() != frame.rgba.len() {
            continue;
        }
        let distance = frame.rgba.iter().zip(other.rgba.iter()).map(|(a, b)| f64::from(a.abs_diff(*b))).sum::<f64>() / frame.rgba.len() as f64;
        if distance < best.0 {
            best = (distance, step);
        }
    }
    Ok(best.1)
}

/// H.264 with B-frames in MP4 and MOV carries an edit list that moves the picture two frames
/// earlier; Windows' source reader ignored it and showed every frame four frames late.
#[test]
fn every_video_shows_the_frame_its_time_says() -> Result<()> {
    for name in ["h264_main.mp4", "h264.mov", "h264_fragmented.mp4", "hevc_main.mp4"] {
        let path = clip(name);
        for hardware in [false, true] {
            let mut video = crate::media::open_video(&path, hardware)?;
            let mut engine = Player::open(&path)?;
            for time in [0.5, 1.0, 1.5] {
                let frame = video.frame(time, Some((160, 90)))?;
                assert_eq!(offset_of(&mut engine, &frame, time, 24.0)?, 0, "{name} at {time} s");
            }
        }
    }
    Ok(())
}
