//! Decoding on the graphics card against the synthetic clips of `tests/media`: NVIDIA's
//! decoder and Windows' decoders on a Direct3D 11 device must give FFmpeg's pictures bit for
//! bit (8 and 10 bits), land on the right frame when seeking, refuse what they cannot decode,
//! and hand over to the software decoders when they fail midway.
//!
//! A PC without an NVIDIA card (or without a graphics card that decodes video) skips the
//! tests of that backend with a notice.
#![cfg(windows)]
use crate::media::demux::{Packet, Track};
use crate::media::video::{Backend, Factory, PixelFormat, Player, VideoDecoder, VideoFrame};
use anyhow::{Context, Result, bail};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};

fn clip(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/media").join(name)
}

/// SHA-256 of a frame laid out as FFmpeg's planar formats (Y, Cb, Cr rows; samples deeper
/// than 8 bits as 16-bit little-endian), whatever the frame's own layout: NV12 and P010 are
/// split into planes, P010 shifted down to its 10 bits.
fn hash(frame: &VideoFrame) -> String {
    let mut sha = Sha256::new();
    match frame.format {
        PixelFormat::Nv12 | PixelFormat::P010 => {
            let wide = frame.format == PixelFormat::P010;
            let put = |sha: &mut Sha256, value: u16| if wide { sha.update((value >> 6).to_le_bytes()) } else { sha.update([value as u8]) };
            let luma = &frame.planes[0];
            for row in 0..frame.height {
                for column in 0..frame.width {
                    put(&mut sha, luma.samples.get(luma.offset + row * luma.stride + column));
                }
            }
            let chroma = &frame.planes[1];
            let (width, height) = (frame.width.div_ceil(2), frame.height.div_ceil(2));
            for component in 0..2 {
                for row in 0..height {
                    for column in 0..width {
                        put(&mut sha, chroma.samples.get(chroma.offset + row * chroma.stride + column * 2 + component));
                    }
                }
            }
        }
        _ => {
            let wide = frame.format.bit_depth() > 8;
            for plane in &frame.planes {
                for row in 0..plane.height {
                    let start = plane.offset + row * plane.stride;
                    for index in start..start + plane.width {
                        let value = plane.samples.get(index);
                        if wide {
                            sha.update(value.to_le_bytes());
                        } else {
                            sha.update([value as u8]);
                        }
                    }
                }
            }
        }
    }
    hex::encode(sha.finalize())
}

fn reference_hashes(name: &str) -> Result<Vec<String>> {
    let text = std::fs::read_to_string(clip(name))?;
    Ok(text.lines().filter(|line| !line.starts_with('#')).filter_map(|line| line.rsplit(',').next()).map(|hash| hash.trim().to_owned()).collect())
}

fn decode_all(player: &mut Player) -> Result<Vec<(f64, String)>> {
    let mut frames = Vec::new();
    while let Some(frame) = player.next_frame()? {
        frames.push((frame.pts, hash(&frame)));
    }
    Ok(frames)
}

const CLIPS: &[(&str, &str)] = &[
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

fn nvidia() -> bool {
    let present = crate::media::video::nvdec::available();
    if !present {
        eprintln!("No NVIDIA graphics card: NVDEC tests skipped");
    }
    present
}

fn direct3d() -> bool {
    match crate::media::video::d3d::Device::new() {
        Ok(_) => true,
        Err(error) => {
            eprintln!("No graphics card that decodes video ({error:#}): Media Foundation graphics card tests skipped");
            false
        }
    }
}

/// Decodes every clip a backend takes and checks each frame against FFmpeg's; returns the
/// clips it took.
fn matches_the_reference(factory: Factory) -> Result<Vec<&'static str>> {
    let mut taken = Vec::new();
    for (name, reference) in CLIPS {
        let mut player = match Player::with_factories(&clip(name), vec![factory.clone()]) {
            Ok(player) => player,
            Err(error) => {
                eprintln!("{:?} refuses {name}: {error:#}", factory.backend);
                continue;
            }
        };
        assert_eq!(player.backend(), Some(factory.backend), "{name}");
        let expected = reference_hashes(reference)?;
        let frames = decode_all(&mut player).with_context(|| format!("{name} on {:?}", factory.backend))?;
        assert_eq!(frames.len(), expected.len(), "{name}: frame count");
        let start = frames[0].0;
        for (index, ((pts, got), want)) in frames.iter().zip(&expected).enumerate() {
            assert_eq!(got, want, "{name}: frame {index} differs on {:?}", factory.backend);
            assert!((pts - start - index as f64 / 24.0).abs() < 0.002, "{name}: frame {index} at {pts}");
        }
        // The colour description is the one the software decoder reads.
        let software = Player::with_factories(&clip(name), vec![Factory::software()])?.frame_at(0.5)?;
        let ours = Player::with_factories(&clip(name), vec![factory.clone()])?.frame_at(0.5)?;
        // Windows' decoders report no colour for AV1 and VP9: only what players assume
        // for an unsaid colour has to match there.
        if factory.backend == Backend::Nvdec {
            assert_eq!(ours.color, software.color, "{name}: colour on {:?}", factory.backend);
        } else {
            assert_eq!(ours.color.guess(180), software.color.guess(180), "{name}: colour on {:?}", factory.backend);
        }
        assert_eq!(ours.format.bit_depth(), software.format.bit_depth(), "{name}");
        taken.push(*name);
    }
    Ok(taken)
}

#[test]
fn nvdec_matches_the_reference_decoder_bit_for_bit() -> Result<()> {
    if !nvidia() {
        return Ok(());
    }
    let taken = matches_the_reference(Factory::nvdec())?;
    eprintln!("NVDEC decodes {taken:?}");
    // Every NVIDIA card with NVDEC decodes 8-bit H.264 and HEVC and 10-bit HEVC; none takes
    // 4:2:2 here.
    for name in ["h264_main.mp4", "h264.mov", "h264_fragmented.mp4", "hevc_main.mp4", "hevc_main10_cra.mkv", "hevc_pq.mkv"] {
        assert!(taken.contains(&name), "NVDEC refused {name}");
    }
    assert!(!taken.contains(&"h264_high422.mkv"));
    Ok(())
}

#[test]
fn windows_decoders_on_the_graphics_card_match_the_reference_bit_for_bit() -> Result<()> {
    if !direct3d() {
        return Ok(());
    }
    let taken = matches_the_reference(Factory::media_foundation_gpu())?;
    eprintln!("Media Foundation on the graphics card decodes {taken:?}");
    // Windows itself has the H.264 decoder; the others come with Store extensions.
    assert!(taken.contains(&"h264_main.mp4"), "Windows' H.264 decoder refused the graphics card");
    assert!(!taken.contains(&"h264_high10.mkv") && !taken.contains(&"h264_high422.mkv"));
    Ok(())
}

/// Times to seek to, as the engine tests use them.
fn seek_times() -> Vec<f64> {
    let mut times = vec![1.0, 0.0, 0.49, 0.5, 0.51, 1.99, 0.98, 0.999, 1.0 + 1e-4, 1.5, 0.25, 0.26, 1.2, 0.03, 1.47, 3.0];
    let mut seed = 7u64;
    for _ in 0..24 {
        seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
        times.push((seed >> 11) as f64 / (1u64 << 53) as f64 * 2.0);
    }
    times
}

fn seeks_land_on_the_right_frame(factory: Factory) -> Result<()> {
    for name in ["h264_main.mp4", "h264_fragmented.mp4", "hevc_main10_cra.mkv", "av1_8.webm", "av1_10.mp4", "vp9_8.webm", "vp9_10.mkv"] {
        let Ok(mut player) = Player::with_factories(&clip(name), vec![factory.clone()]) else { continue };
        let frames = decode_all(&mut Player::with_factories(&clip(name), vec![Factory::software()])?)?;
        for time in seek_times() {
            let target = time.min(2.0 - 0.5 / 24.0);
            let expected = frames.iter().rev().find(|(pts, _)| *pts <= target + 1e-6).or(frames.first()).context("no frame")?;
            let frame = player.frame_at(time)?;
            assert_eq!(hash(&frame), expected.1, "{name} on {:?}: at {time} shows {} instead of {}", factory.backend, frame.pts, expected.0);
        }
        assert_eq!(player.backend(), Some(factory.backend), "{name}: no failover while seeking");
    }
    Ok(())
}

#[test]
fn seeking_on_the_graphics_card_lands_on_the_frame_shown_at_that_time() -> Result<()> {
    if nvidia() {
        seeks_land_on_the_right_frame(Factory::nvdec())?;
    }
    if direct3d() {
        seeks_land_on_the_right_frame(Factory::media_foundation_gpu())?;
    }
    Ok(())
}

/// A hardware decoder that fails after some packets, as a card that is lost, reset or out
/// of memory does.
struct Failing {
    inner: Box<dyn VideoDecoder>,
    packets: usize,
    fail_after: usize,
}

impl VideoDecoder for Failing {
    fn name(&self) -> String {
        format!("failing {}", self.inner.name())
    }
    fn decode(&mut self, packet: &Packet) -> Result<()> {
        self.packets += 1;
        if self.packets > self.fail_after {
            bail!("injected graphics card failure");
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
        self.inner.reset_for_seek();
    }
}

fn failing(factory: Factory, fail_after: usize) -> Factory {
    let open = factory.open.clone();
    Factory::new(factory.backend, move |track: &Track| Ok(Box::new(Failing { inner: open(track)?, packets: 0, fail_after }) as Box<dyn VideoDecoder>))
}

fn hands_over_without_losing_frames(factory: Factory) -> Result<()> {
    for name in ["h264_main.mp4", "hevc_main10_cra.mkv", "vp9_8.webm", "av1_10.mp4"] {
        if Player::with_factories(&clip(name), vec![factory.clone()]).is_err() {
            continue;
        }
        let expected = decode_all(&mut Player::with_factories(&clip(name), vec![Factory::software()])?)?;
        // Fails in the middle of the second GOP: the software decoder starts again from its
        // keyframe and no frame is repeated or lost.
        let mut player = Player::with_factories(&clip(name), vec![failing(factory.clone(), 17), Factory::software()])?;
        assert_eq!(player.backend(), Some(factory.backend));
        let frames = decode_all(&mut player)?;
        assert_eq!(player.backend(), Some(Backend::Software), "{name}");
        assert_eq!(frames, expected, "{name} after a failure on {:?}", factory.backend);
        // At the first packet (a decoder the card cannot make, a session limit) and in the
        // middle of a seek.
        for fail_after in [0, 3] {
            let mut player = Player::with_factories(&clip(name), vec![failing(factory.clone(), fail_after), Factory::software()])?;
            let frame = player.frame_at(1.3)?;
            let shown = expected.iter().rev().find(|(pts, _)| *pts <= 1.3 + 1e-6).context("frame")?;
            assert_eq!(hash(&frame), shown.1, "{name}");
            assert_eq!(player.backend(), Some(Backend::Software), "{name}");
            let frame = player.frame_at(0.2)?;
            let shown = expected.iter().rev().find(|(pts, _)| *pts <= 0.2 + 1e-6).context("frame")?;
            assert_eq!(hash(&frame), shown.1, "{name}");
        }
    }
    Ok(())
}

#[test]
fn a_failing_graphics_card_hands_over_to_the_software_decoders() -> Result<()> {
    if nvidia() {
        hands_over_without_losing_frames(Factory::nvdec())?;
    }
    if direct3d() {
        hands_over_without_losing_frames(Factory::media_foundation_gpu())?;
    }
    Ok(())
}

#[test]
fn the_acceleration_setting_picks_the_backends() {
    let backends = |hardware| crate::media::video::factories(hardware).iter().map(|factory| factory.backend).collect::<Vec<_>>();
    // Off: the processor only.
    assert_eq!(backends(false), [Backend::Software, Backend::MediaFoundation]);
    // Auto and On: the graphics card first, the processor after.
    let auto = backends(true);
    assert_eq!(auto[auto.len() - 2..], [Backend::Software, Backend::MediaFoundation]);
    assert!(auto.contains(&Backend::MediaFoundationGpu));
    assert_eq!(auto.contains(&Backend::Nvdec), crate::media::video::nvdec::available());
}

#[test]
fn many_decoders_share_the_graphics_card() -> Result<()> {
    if !nvidia() {
        return Ok(());
    }
    // A preview, an import check and an export can decode at once; each decoder holds the
    // card only while it lives.
    let mut players = Vec::new();
    for _ in 0..6 {
        let mut player = Player::with_factories(&clip("hevc_main10_cra.mkv"), vec![Factory::nvdec(), Factory::software()])?;
        player.frame_at(1.0)?;
        players.push(player);
    }
    let reference = Player::with_factories(&clip("hevc_main10_cra.mkv"), vec![Factory::software()])?.frame_at(1.0)?;
    for player in &mut players {
        assert_eq!(hash(&player.frame_at(1.0)?), hash(&reference));
    }
    drop(players);
    // And opens again after the last one closed.
    let mut player = Player::with_factories(&clip("hevc_main10_cra.mkv"), vec![Factory::nvdec()])?;
    assert_eq!(hash(&player.frame_at(1.0)?), hash(&reference));
    Ok(())
}

#[test]
fn windows_reads_video_on_the_graphics_card_like_on_the_processor() -> Result<()> {
    if !direct3d() {
        return Ok(());
    }
    // The source reader (8-bit H.264 that every Windows PC plays) with the Direct3D device:
    // the same picture as without, give or take the colour conversion.
    let path = clip("h264_main.mp4");
    let mut gpu = crate::media::open_video(&path, true)?;
    let mut cpu = crate::media::open_video(&path, false)?;
    for time in [0.0, 0.5, 1.3, 0.2] {
        let (a, b) = (gpu.frame(time, None)?, cpu.frame(time, None)?);
        assert_eq!((a.width, a.height), (b.width, b.height));
        // The card's video processor filters chroma differently at sharp colour edges (and
        // Windows' processor converter leaves a few odd pixels in the corner); 8×8 block
        // averages show the same picture.
        let mean = a.rgba.iter().zip(b.rgba.iter()).map(|(x, y)| f64::from(x.abs_diff(*y))).sum::<f64>() / a.rgba.len() as f64;
        assert!(mean < 4.0, "at {time}: mean difference {mean}");
        let mut differing = 0;
        let block = |frame: &crate::media::Frame, bx: usize, by: usize| {
            let mut sum = 0.0;
            for y in by * 8..by * 8 + 8 {
                for x in bx * 8..bx * 8 + 8 {
                    let at = (y * frame.width + x) * 4;
                    let [r, g, b] = [0, 1, 2].map(|channel| f64::from(frame.rgba[at + channel]));
                    sum += 0.299 * r + 0.587 * g + 0.114 * b;
                }
            }
            sum / 64.0
        };
        let mut worst: f64 = 0.0;
        for by in 0..a.height / 8 {
            for bx in 0..a.width / 8 {
                let difference = (block(&a, bx, by) - block(&b, bx, by)).abs();
                worst = worst.max(difference);
                differing += usize::from(difference >= 6.0);
            }
        }
        assert!(differing <= 3, "at {time}: {differing} blocks differ in brightness (worst {worst})");
    }
    Ok(())
}

#[test]
fn damaged_files_on_the_graphics_card_fail_or_play_but_never_crash_or_hang() -> Result<()> {
    let mut backends = Vec::new();
    if nvidia() {
        backends.push(Factory::nvdec());
    }
    if direct3d() {
        backends.push(Factory::media_foundation_gpu());
    }
    if backends.is_empty() {
        return Ok(());
    }
    let dir = tempfile::tempdir()?;
    let mut damaged = Vec::new();
    let mut seed = 23u64;
    let mut random = move || {
        seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
        (seed >> 33) as usize
    };
    for name in ["h264_main.mp4", "hevc_main10_cra.mkv", "av1_10.mp4", "vp9_8.webm", "vp8.webm"] {
        let bytes = std::fs::read(clip(name))?;
        let extension = Path::new(name).extension().and_then(|ext| ext.to_str()).unwrap_or("bin");
        let path = dir.path().join(format!("{name}.cut.{extension}"));
        std::fs::write(&path, &bytes[..bytes.len() / 2])?;
        damaged.push(path);
        for round in 0..3 {
            let mut flipped = bytes.clone();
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
        for factory in backends {
            for path in &damaged {
                // The hardware decoder alone, and with the software decoders to fall back on.
                for factories in [vec![factory.clone()], vec![factory.clone(), Factory::software()]] {
                    let Ok(mut player) = Player::with_factories(path, factories) else { continue };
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
                }
            }
        }
        let _ = done.send(());
    });
    assert!(finished.recv_timeout(std::time::Duration::from_secs(240)).is_ok(), "A damaged file hung a graphics card decoder");
    assert!(worker.join().is_ok(), "A damaged file crashed a graphics card decoder");
    Ok(())
}

