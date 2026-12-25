//! Containers written for the occasion: uneven and very long timelines, missing timestamps,
//! edit lists, compressed and laced Matroska tracks, colour and shape kept by a copy, what a
//! copy refuses, and damaged headers.
use crate::media::demux::{self, CodecId, Container, Packet, Track, TrackKind};
use crate::media::mux::{self, Format, Refusal, Start};
use anyhow::{Context, Result};
use filmcraft_isobmff as iso;
use filmcraft_matroska as mkv;
use std::fs::File;
use std::path::{Path, PathBuf};
use std::time::Duration;

fn clip(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/media").join(name)
}

/// The packets of the first track of a kind, in file order.
fn packets(path: &Path, kind: TrackKind) -> Result<(Track, Vec<Packet>)> {
    let mut demuxer = demux::open(path)?;
    let track = demuxer.tracks().iter().find(|track| track.kind == kind).context("no such track")?.clone();
    demuxer.select(&[track.index]);
    let mut packets = Vec::new();
    while let Some(packet) = demuxer.read()? {
        packets.push(packet);
    }
    Ok((track, packets))
}

fn pictures(path: &Path) -> Result<(Track, Vec<Packet>)> {
    packets(path, TrackKind::Video)
}

/// A picture to store: its time in ticks, whether it is a keyframe, its data.
type Picture = (i64, bool, Vec<u8>);

/// Pictures told apart by their data, a keyframe wherever `keyframes` has the time.
fn marked(ticks: &[i64], keyframes: &[i64]) -> Vec<Picture> {
    ticks.iter().enumerate().map(|(index, &tick)| (tick, keyframes.contains(&tick), vec![index as u8 + 1; 20 + index % 7])).collect()
}

fn vp8() -> mkv::TrackSpec {
    let mut spec = mkv::TrackSpec::new(mkv::TrackKind::Video, "V_VP8");
    spec.video_size = Some((320, 180));
    spec
}

/// A Matroska file with one video track, `scale` nanoseconds to the tick.
fn write_mkv(path: &Path, spec: mkv::TrackSpec, scale: u64, pictures: &[Picture]) -> Result<()> {
    let options = mkv::MuxOptions { timestamp_scale: scale, ..Default::default() };
    let mut writer = mkv::MkvWriter::new(File::create(path)?, vec![spec], options)?;
    for (tick, keyframe, data) in pictures {
        writer.write_frame(0, tick * scale as i64, *keyframe, data, None)?;
    }
    writer.finish()?;
    Ok(())
}

/// Gives the element `id` (its bytes) another one of the same length.
fn rename(path: &Path, id: &[u8], other: &[u8]) -> Result<()> {
    let mut bytes = std::fs::read(path)?;
    let at = bytes.windows(id.len()).position(|window| window == id).context("no such element")?;
    bytes[at..at + other.len()].copy_from_slice(other);
    std::fs::write(path, bytes)?;
    Ok(())
}

fn copy(source: &Path, out: &Path, start: Start, to: Option<f64>, sound: Option<&Path>) -> Result<()> {
    mux::copy(&mut File::create(out)?, Format::of(out), source, start, to, sound, false, &|_| Ok(()))
}

/// Every time the keyframe index gives is where a seek to it lands.
fn assert_seeks_reach_their_keyframes(path: &Path, expected: &[f64]) -> Result<()> {
    let mut demuxer = demux::open(path)?;
    let keyframes = demuxer.keyframes(0).context("no keyframe index")?;
    assert_eq!(keyframes.len(), expected.len());
    for (keyframe, expected) in keyframes.into_iter().zip(expected) {
        assert!((keyframe - expected).abs() < 1e-9, "{keyframe} instead of {expected}");
        let landed = demuxer.seek(0, keyframe)?;
        let packet = demuxer.read()?.context("no packet after a seek")?;
        assert!((landed - keyframe).abs() < 1e-6 && (packet.pts - keyframe).abs() < 1e-6 && packet.keyframe, "Seeking to the keyframe at {keyframe} s landed at {landed} s");
    }
    Ok(())
}

/// Pictures 100 ms apart with these keyframes (ticks of a millisecond).
fn with_keyframes(path: &Path, keyframes: &[i64]) -> Result<()> {
    let mut ticks: Vec<i64> = (0..keyframes[keyframes.len() - 1] / 100 + 3).map(|index| index * 100).chain(keyframes.iter().copied()).collect();
    ticks.sort_unstable();
    ticks.dedup();
    write_mkv(path, vp8(), 1_000_000, &marked(&ticks, keyframes))
}

const UNEVEN: [i64; 5] = [0, 1025, 2054, 4007, 5500];

#[test]
fn a_seek_to_a_matroska_keyframe_lands_on_it() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("cues.mkv");
    with_keyframes(&path, &UNEVEN)?;
    assert_seeks_reach_their_keyframes(&path, &UNEVEN.map(|tick| tick as f64 / 1000.0))
}

#[test]
fn a_seek_in_a_live_matroska_recording_lands_on_its_keyframes() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("live.mkv");
    with_keyframes(&path, &UNEVEN)?;
    // No declared duration: the file is indexed by its blocks instead of its cues.
    rename(&path, &[0x44, 0x89], &[0x44, 0x88])?;
    assert_seeks_reach_their_keyframes(&path, &UNEVEN.map(|tick| tick as f64 / 1000.0))
}

#[test]
fn a_matroska_seek_between_keyframes_lands_on_the_one_before() -> Result<()> {
    let dir = tempfile::tempdir()?;
    for live in [false, true] {
        let path = dir.path().join(format!("{live}.mkv"));
        with_keyframes(&path, &UNEVEN)?;
        if live {
            rename(&path, &[0x44, 0x89], &[0x44, 0x88])?;
        }
        let mut demuxer = demux::open(&path)?;
        for (time, expected) in [(0.0, 0), (1.02, 0), (1.03, 1025), (2.05, 1025), (2.06, 2054), (4.5, 4007), (99.0, 5500), (0.5, 0)] {
            let landed = demuxer.seek(0, time)?;
            let packet = demuxer.read()?.context("no packet")?;
            assert!((landed * 1000.0 - f64::from(expected)).abs() < 1e-6, "live {live}: {time} s lands at {landed}");
            assert!(packet.keyframe && packet.pts == landed, "live {live}: {time} s reads {}", packet.pts);
        }
    }
    Ok(())
}

/// Copies a range that starts on the second keyframe, `tick` milliseconds in, with sound.
fn check_copy_from_keyframe(tick: i64) -> Result<()> {
    let dir = tempfile::tempdir()?;
    let source = dir.path().join("source.mkv");
    let (_, stored) = pictures(&clip("vp9_8.webm"))?;
    // Keyframes are every 12 pictures.
    let ticks: Vec<i64> = (0..48).map(|index| if index < 12 { index * 80 } else { tick + (index - 12) * 42 }).collect();
    let timed: Vec<Picture> = stored.iter().zip(&ticks).map(|(packet, tick)| (*tick, packet.keyframe, packet.data.to_vec())).collect();
    let mut spec = vp8();
    spec.codec_id = "V_VP9".into();
    write_mkv(&source, spec, 1_000_000, &timed)?;
    let sound = clip("aac.mp4");
    let (_, expected_sound) = packets(&sound, TrackKind::Audio)?;
    let from = tick as f64 / 1000.0;
    let stream = mux::inspect(&source)?;
    for format in [Format::Mp4, Format::Matroska] {
        let out = dir.path().join(format!("copy.{}", format.extension()));
        let start = stream.start(format, from)?;
        assert!((start.time() - from).abs() < 1e-9);
        copy(&source, &out, start, None, Some(&sound))?;
        let (_, copied) = pictures(&out)?;
        assert_eq!(copied.len(), 36, "{format:?}: the copy starts {} pictures early", copied.len() as i64 - 36);
        for (index, (picture, original)) in copied.iter().zip(&stored[12..]).enumerate() {
            assert_eq!(picture.data, original.data, "{format:?}: picture {index}");
            let time = (ticks[index + 12] - tick) as f64 / 1000.0;
            assert!((picture.pts - time).abs() < 0.000_6, "{format:?}: picture {index} at {} instead of {time}", picture.pts);
        }
        let (_, copied_sound) = packets(&out, TrackKind::Audio)?;
        assert!(copied_sound.iter().map(|packet| &packet.data).eq(expected_sound.iter().map(|packet| &packet.data)), "{format:?}: sound");
        assert!(copied_sound[0].pts.abs() < 0.022, "{format:?}: the sound starts at {}", copied_sound[0].pts);
        let duration = demux::open(&out)?.duration().context("duration")?;
        assert!((duration - 1.512).abs() < 0.05, "{format:?}: lasts {duration} s");
    }
    Ok(())
}

#[test]
fn a_copy_from_an_uneven_matroska_keyframe_keeps_picture_and_sound_together() -> Result<()> {
    check_copy_from_keyframe(1042)
}

#[test]
fn a_copy_starts_at_the_chosen_keyframe_whatever_its_millisecond() -> Result<()> {
    check_copy_from_keyframe(1025)
}

/// The two shapes of an uneven timeline: a still that lasts, pictures close together and two
/// at one time, stored out of display order.
const TIMELINE: [i64; 12] = [0, 120, 40, 41, 1500, 1500, 1501, 1700, 1610, 3000, 3040, 3041];

#[test]
fn copies_keep_the_times_of_uneven_and_repeated_pictures() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let source = dir.path().join("uneven.mkv");
    let stored = marked(&TIMELINE, &[0, 3000]);
    let mut spec = vp8();
    // A nominal rate none of the pictures follows.
    spec.default_duration_ns = Some(41_666_667);
    write_mkv(&source, spec, 1_000_000, &stored)?;
    // Matroska first, then that copy into MP4 would need another codec: VP8 stays in Matroska.
    let matroska = dir.path().join("copy.mkv");
    copy(&source, &matroska, Start::Beginning, None, None)?;
    let (_, copied) = pictures(&matroska)?;
    assert_eq!(copied.len(), stored.len());
    for (picture, (tick, keyframe, data)) in copied.iter().zip(&stored) {
        assert_eq!((&picture.data[..], picture.keyframe), (&data[..], *keyframe));
        assert!((picture.pts - *tick as f64 / 1000.0).abs() < 0.001_1, "{} instead of {tick} ms", picture.pts);
    }
    // MPEG-4 Part 2 goes into MP4, whose times are differences of decoding times.
    let source = dir.path().join("uneven-asp.mkv");
    let mut spec = mkv::TrackSpec::new(mkv::TrackKind::Video, "V_MPEG4/ISO/ASP");
    spec.video_size = Some((320, 180));
    spec.codec_private = vec![0, 0, 1, 0xB0, 1];
    write_mkv(&source, spec, 1_000_000, &stored)?;
    let mp4 = dir.path().join("copy.mp4");
    copy(&source, &mp4, Start::Beginning, None, None)?;
    let (_, copied) = pictures(&mp4)?;
    assert_eq!(copied.len(), stored.len());
    let mut decoded = f64::MIN;
    for (picture, (tick, keyframe, data)) in copied.iter().zip(&stored) {
        assert_eq!((&picture.data[..], picture.keyframe), (&data[..], *keyframe));
        assert!((picture.pts - *tick as f64 / 1000.0).abs() < 1e-4, "{} instead of {tick} ms", picture.pts);
        let at = picture.dts.context("no decoding time")?;
        assert!(at > decoded, "decoding times go back at {tick} ms");
        decoded = at;
    }
    Ok(())
}

#[test]
fn a_cut_end_keeps_what_is_shown_before_it_and_what_that_needs() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let source = dir.path().join("source.mkv");
    // Decoding order: the picture at 160 is needed by those at 80 and 120.
    let stored = marked(&[0, 160, 80, 120, 320, 240, 280, 400, 360], &[0]);
    write_mkv(&source, vp8(), 1_000_000, &stored)?;
    let out = dir.path().join("cut.mkv");
    for (to, kept) in [(0.13, &[0, 160, 80, 120][..]), (0.16, &[0, 160, 80, 120]), (0.17, &[0, 160, 80, 120]), (0.25, &[0, 160, 80, 120, 320, 240]), (0.081, &[0, 160, 80])] {
        copy(&source, &out, Start::Beginning, Some(to), None)?;
        let times: Vec<i64> = pictures(&out)?.1.iter().map(|picture| (picture.pts * 1000.0).round() as i64).collect();
        assert_eq!(times, kept, "to {to} s");
    }
    Ok(())
}

#[test]
fn the_last_picture_of_an_uneven_video_does_not_stretch_its_copy() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let source = dir.path().join("source.mkv");
    let mut spec = mkv::TrackSpec::new(mkv::TrackKind::Video, "V_MPEG4/ISO/ASP");
    spec.video_size = Some((320, 180));
    spec.codec_private = vec![0, 0, 1, 0xB0, 1];
    write_mkv(&source, spec, 1_000_000, &marked(&[0, 40, 80, 120, 160, 5000], &[0]))?;
    let out = dir.path().join("copy.mp4");
    copy(&source, &out, Start::Beginning, None, None)?;
    let (before, after) = (demux::open(&source)?.duration().context("duration")?, demux::open(&out)?.duration().context("duration")?);
    assert!((after - before).abs() < 0.25, "{before} s became {after} s");
    Ok(())
}

#[test]
fn half_a_day_of_video_copies_with_its_times() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let source = dir.path().join("long.mkv");
    let hour = 3_600_000;
    let mut spec = mkv::TrackSpec::new(mkv::TrackKind::Video, "V_MPEG4/ISO/ASP");
    spec.video_size = Some((320, 180));
    spec.codec_private = vec![0, 0, 1, 0xB0, 1];
    spec.default_duration_ns = Some(40_000_000);
    let stored = marked(&[0, 5 * hour, 10 * hour, 14 * hour + 1], &[0, 10 * hour]);
    write_mkv(&source, spec, 1_000_000, &stored)?;
    for name in ["copy.mp4", "copy.mkv"] {
        let out = dir.path().join(name);
        copy(&source, &out, Start::Beginning, None, None)?;
        let (_, copied) = pictures(&out)?;
        for (picture, (tick, ..)) in copied.iter().zip(&stored) {
            assert!((picture.pts - *tick as f64 / 1000.0).abs() < 0.001, "{name}: {} instead of {tick} ms", picture.pts);
        }
        assert_eq!(copied.len(), 4, "{name}");
        let duration = demux::open(&out)?.duration().context("duration")?;
        assert!((duration - 50_400.041).abs() < 0.01, "{name}: {duration} s");
    }
    Ok(())
}

/// Puts one ContentEncoding on the track of a file whose track has a name of the same length.
fn encode_track(path: &Path, algorithm: u8, settings: &[u8]) -> Result<()> {
    let element = |id: [u8; 2], data: &[u8]| [&id[..], &[0x80 | data.len() as u8], data].concat();
    let compression = element([0x50, 0x34], &[element([0x42, 0x54], &[algorithm]), element([0x42, 0x55], settings)].concat());
    let encoding = element([0x62, 0x40], &[element([0x50, 0x31], &[0]), element([0x50, 0x32], &[1]), element([0x50, 0x33], &[0]), compression].concat());
    let encodings = element([0x6D, 0x80], &encoding);
    let name = "~".repeat(encoding.len());
    rename(path, &element([0x53, 0x6E], name.as_bytes()), &encodings)
}

#[test]
fn matroska_frames_come_back_whole_from_header_stripping_and_zlib() -> Result<()> {
    use std::io::Write;
    let dir = tempfile::tempdir()?;
    let whole: Vec<Picture> = [0i64, 40, 80, 1200].iter().enumerate().map(|(index, tick)| (*tick, index % 3 == 0, [&[0xAA, 0xBB, 0xCC][..], &vec![index as u8; 300 + index]].concat())).collect();
    for (algorithm, settings) in [(3u8, &[0xAA, 0xBB, 0xCC][..]), (0, &[])] {
        let stored: Vec<Picture> = whole
            .iter()
            .map(|(tick, keyframe, data)| {
                let data = if algorithm == 3 {
                    data[3..].to_vec()
                } else {
                    let mut encoder = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
                    encoder.write_all(data)?;
                    encoder.finish()?
                };
                Ok((*tick, *keyframe, data))
            })
            .collect::<Result<_>>()?;
        let path = dir.path().join(format!("{algorithm}.mkv"));
        let mut spec = vp8();
        // As long as the element that takes its place.
        spec.name = Some("~".repeat(25 + settings.len()));
        write_mkv(&path, spec, 1_000_000, &stored)?;
        encode_track(&path, algorithm, settings)?;
        // A copy stores the frames as decoders take them.
        let out = dir.path().join(format!("{algorithm}-copy.mkv"));
        copy(&path, &out, Start::Beginning, None, None)?;
        for path in [&path, &out] {
            let (_, read) = pictures(path)?;
            let read: Vec<Picture> = read.iter().map(|packet| ((packet.pts * 1000.0).round() as i64, packet.keyframe, packet.data.to_vec())).collect();
            assert_eq!(read, whole, "algorithm {algorithm}: {}", path.display());
        }
    }
    Ok(())
}

#[test]
fn laced_matroska_sound_gives_every_frame_its_own_time() -> Result<()> {
    let dir = tempfile::tempdir()?;
    // 32 ms AC-3 frames, eight to a block.
    let sizes: [&dyn Fn(usize) -> usize; 2] = [&|_| 40, &|index| 20 + index * 37 % 600];
    for lacing in [mkv::LacingMode::Xiph, mkv::LacingMode::Ebml, mkv::LacingMode::FixedOrEbml] {
        for size in sizes {
            let path = dir.path().join("laced.mkv");
            let mut spec = mkv::TrackSpec::new(mkv::TrackKind::Audio, "A_AC3");
            spec.audio = Some((48_000.0, 2, None));
            spec.default_duration_ns = Some(32_000_000);
            let options = mkv::MuxOptions { lacing, ..Default::default() };
            let mut writer = mkv::MkvWriter::new(File::create(&path)?, vec![spec], options)?;
            let frames: Vec<Vec<u8>> = (0..60).map(|index| vec![index as u8; size(index)]).collect();
            for (index, frame) in frames.iter().enumerate() {
                writer.write_frame(0, index as i64 * 32_000_000, true, frame, None)?;
            }
            writer.finish()?;
            let (_, read) = packets(&path, TrackKind::Audio)?;
            assert_eq!(read.len(), 60, "{lacing:?}");
            for (index, (packet, frame)) in read.iter().zip(&frames).enumerate() {
                assert_eq!(&packet.data[..], &frame[..], "{lacing:?}: frame {index}");
                assert!((packet.pts - index as f64 * 0.032).abs() < 1e-6 && (packet.duration - 0.032).abs() < 1e-6, "{lacing:?}: frame {index} at {}", packet.pts);
            }
        }
    }
    Ok(())
}

#[test]
fn a_matroska_clock_of_odd_ticks_counts_in_its_own_unit() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("thirds.mkv");
    // A third of a millisecond to the tick.
    let ticks = [0, 100, 200, 3301, 3401, 6655, 6755];
    write_mkv(&path, vp8(), 333_333, &marked(&ticks, &[0, 3301, 6655]))?;
    let (track, read) = pictures(&path)?;
    assert_eq!(track.time_base, (333_333, 1_000_000_000));
    let seconds = |tick: i64| tick as f64 * 333_333.0 / 1e9;
    assert_eq!(read.len(), ticks.len());
    assert!(read.iter().zip(ticks).all(|(packet, tick)| (packet.pts - seconds(tick)).abs() < 1e-8));
    let mut demuxer = demux::open(&path)?;
    let keyframes = demuxer.keyframes(0).context("no cues")?;
    assert!(keyframes.iter().zip([0, 3301, 6655]).all(|(time, tick)| (time - seconds(tick)).abs() < 1e-8), "{keyframes:?}");
    assert!((demuxer.seek(0, seconds(5000))? - seconds(3301)).abs() < 1e-8);
    // The copy keeps the clock.
    let out = dir.path().join("copy.mkv");
    copy(&path, &out, Start::Beginning, None, None)?;
    let (copied, read) = pictures(&out)?;
    assert_eq!(copied.time_base, track.time_base);
    assert!(read.iter().zip(ticks).all(|(packet, tick)| (packet.pts - seconds(tick)).abs() < 1e-8));
    Ok(())
}

fn mp4_file(path: &Path) -> Result<iso::Mp4File> {
    Ok(iso::open(std::fs::read(path)?.as_slice())?)
}

fn mkv_video(path: &Path) -> Result<mkv::VideoInfo> {
    Ok(mkv::open(std::fs::read(path)?.as_slice())?.tracks[0].video.clone().context("no video")?)
}

/// The HEVC pictures of a clip, in a track to be described by the caller.
fn hdr_source() -> Result<(mkv::TrackSpec, Vec<Picture>)> {
    let (track, stored) = pictures(&clip("hevc_pq.mkv"))?;
    let mut spec = mkv::TrackSpec::new(mkv::TrackKind::Video, "V_MPEGH/ISO/HEVC");
    spec.codec_private = track.private;
    spec.video_size = Some((320, 180));
    Ok((spec, stored.iter().map(|packet| ((packet.pts * 1000.0).round() as i64, packet.keyframe, packet.data.to_vec())).collect()))
}

#[test]
fn colour_mastering_and_shape_survive_copies_between_the_file_types() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let (mut spec, stored) = hdr_source()?;
    // BT.2020 PQ mastered on a P3 display, 1000 to 0.005 cd/m², shown as 4:3.
    spec.display_size = Some((240, 180));
    let mastering = mkv::MasteringMetadata { primaries: [(0.68, 0.32), (0.265, 0.69), (0.15, 0.06)], white_point: (0.3127, 0.329), luminance_max: 1000.0, luminance_min: 0.005 };
    spec.colour = Some(mkv::Colour {
        matrix_coefficients: Some(9),
        range: Some(1),
        transfer_characteristics: Some(16),
        primaries: Some(9),
        max_cll: Some(987),
        max_fall: Some(321),
        mastering: Some(mastering.clone()),
        ..Default::default()
    });
    let source = dir.path().join("source.mkv");
    write_mkv(&source, spec, 1_000_000, &stored)?;
    let mp4 = dir.path().join("copy.mp4");
    copy(&source, &mp4, Start::Beginning, None, None)?;
    let file = mp4_file(&mp4)?;
    let video = file.tracks[0].video().context("no picture description")?;
    assert_eq!(video.color, Some(iso::ColorInfo::Nclx { primaries: 9, transfer: 16, matrix: 9, full_range: false }));
    assert_eq!(video.content_light, Some((987, 321)));
    // Steps of 0.00002 in the order green, blue, red, and of 0.0001 cd/m².
    let expected = iso::MasteringDisplay { primaries: [(13_250, 34_500), (7_500, 3_000), (34_000, 16_000)], white_point: (15_635, 16_450), max_luminance: 10_000_000, min_luminance: 50 };
    assert_eq!(video.mastering_display, Some(expected));
    let (h, v) = video.pixel_aspect.context("no pixel shape")?;
    assert_eq!((u64::from(h) * 4, 320, 180), (u64::from(v) * 3, video.width, video.height));
    assert_eq!(file.tracks[0].width, 240);
    // Both kinds of copy of either file say the same.
    let again = dir.path().join("again.mp4");
    copy(&mp4, &again, Start::Beginning, None, None)?;
    assert_eq!(mp4_file(&again)?.tracks[0].video(), Some(video));
    for (from, name) in [(&mp4, "back.mkv"), (&source, "same.mkv")] {
        let out = dir.path().join(name);
        copy(from, &out, Start::Beginning, None, None)?;
        let video = mkv_video(&out)?;
        assert_eq!((video.pixel_width, video.pixel_height, video.display_width, video.display_height), (320, 180, Some(240), Some(180)), "{name}");
        let colour = video.colour.context("no colour")?;
        assert_eq!((colour.primaries, colour.transfer_characteristics, colour.matrix_coefficients, colour.range), (Some(9), Some(16), Some(9), Some(1)), "{name}");
        assert_eq!((colour.max_cll, colour.max_fall), (Some(987), Some(321)), "{name}");
        let kept = colour.mastering.context("no mastering data")?;
        let close = |a: (f64, f64), b: (f64, f64)| (a.0 - b.0).abs() < 0.000_02 && (a.1 - b.1).abs() < 0.000_02;
        assert!(kept.primaries.iter().zip(mastering.primaries).all(|(a, b)| close(*a, b)) && close(kept.white_point, mastering.white_point), "{name}: {kept:?}");
        assert!((kept.luminance_max - 1000.0).abs() < 1e-3 && (kept.luminance_min - 0.005).abs() < 1e-6, "{name}: {kept:?}");
    }
    Ok(())
}

#[test]
fn a_copy_marked_as_bt709_loses_the_hdr_description() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let (mut spec, stored) = hdr_source()?;
    spec.colour = Some(mkv::Colour { matrix_coefficients: Some(9), transfer_characteristics: Some(16), primaries: Some(9), max_cll: Some(987), max_fall: Some(321), ..Default::default() });
    let source = dir.path().join("source.mkv");
    write_mkv(&source, spec, 1_000_000, &stored)?;
    let plain = dir.path().join("plain.mp4");
    copy(&source, &plain, Start::Beginning, None, None)?;
    for (from, name) in [(&source, "a.mp4"), (&plain, "b.mp4"), (&source, "c.mkv"), (&plain, "d.mkv")] {
        let out = dir.path().join(name);
        mux::copy(&mut File::create(&out)?, Format::of(&out), from, Start::Beginning, None, None, true, &|_| Ok(()))?;
        if name.ends_with("mp4") {
            let file = mp4_file(&out)?;
            let video = file.tracks[0].video().context("no picture description")?;
            assert_eq!((video.color.clone(), video.mastering_display, video.content_light), (Some(iso::ColorInfo::Nclx { primaries: 1, transfer: 1, matrix: 1, full_range: false }), None, None), "{name}");
        } else {
            let colour = mkv_video(&out)?.colour.context("no colour")?;
            assert_eq!((colour.primaries, colour.transfer_characteristics, colour.matrix_coefficients, colour.range, colour.max_cll), (Some(1), Some(1), Some(1), Some(1), None), "{name}");
        }
    }
    Ok(())
}

#[test]
fn a_matroska_shape_given_as_a_ratio_survives_a_copy() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let (mut spec, stored) = hdr_source()?;
    spec.display_size = Some((4, 3));
    spec.colour = Some(mkv::Colour { matrix_coefficients: Some(9), ..Default::default() });
    let source = dir.path().join("source.mkv");
    write_mkv(&source, spec, 1_000_000, &stored)?;
    // The Colour element becomes DisplayUnit = 3 (a display aspect ratio) and padding.
    rename(&source, &[0x55, 0xB0, 0x84, 0x55, 0xB1, 0x81, 0x09], &[0x54, 0xB2, 0x81, 0x03, 0xEC, 0x81, 0x00])?;
    // 320 × 180 pixels of 3:4 make a 4:3 picture.
    assert_eq!(mkv_video(&source)?.pixel_aspect(), (3, 4));
    let mp4 = dir.path().join("copy.mp4");
    copy(&source, &mp4, Start::Beginning, None, None)?;
    let file = mp4_file(&mp4)?;
    let (h, v) = file.tracks[0].video().and_then(|video| video.pixel_aspect).unwrap_or((1, 1));
    assert_eq!(h * 4, v * 3, "MP4: pixels of {h}:{v}");
    let out = dir.path().join("copy.mkv");
    copy(&source, &out, Start::Beginning, None, None)?;
    assert_eq!(mkv_video(&out)?.pixel_aspect(), (3, 4));
    Ok(())
}

/// The bytes of a 33-bit time stamp behind its four-bit `prefix`.
fn stamp(prefix: u8, time: i64) -> [u8; 5] {
    [
        prefix << 4 | (((time >> 30) & 7) as u8) << 1 | 1,
        (time >> 22) as u8,
        (((time >> 15) & 0x7F) as u8) << 1 | 1,
        (time >> 7) as u8,
        ((time & 0x7F) as u8) << 1 | 1,
    ]
}

/// An MPEG-2 program stream of pictures, with the time stamps (presentation, decoding) of
/// those that have them: packs of about 2 KB, as DVDs store them.
fn program_stream(pictures: &[(&[u8], Option<(i64, i64)>)]) -> Vec<u8> {
    let mut out = Vec::new();
    for (index, (data, stamps)) in pictures.iter().enumerate() {
        for (part, chunk) in data.chunks(2000).enumerate() {
            let clock = index as i64 * 3000 + part as i64;
            out.extend([0, 0, 1, 0xBA]);
            out.extend([
                0x44 | (((clock >> 30) & 7) as u8) << 3 | ((clock >> 28) & 3) as u8,
                (clock >> 20) as u8,
                0x04 | (((clock >> 15) & 0x1F) as u8) << 3 | ((clock >> 13) & 3) as u8,
                (clock >> 5) as u8,
                0x04 | ((clock & 0x1F) as u8) << 3,
                1,
                0x01,
                0x89,
                0xC3,
                0xF8,
            ]);
            let header: Vec<u8> = stamps.filter(|_| part == 0).map_or(Vec::new(), |(pts, dts)| [stamp(3, pts), stamp(1, dts)].concat());
            out.extend([0, 0, 1, 0xE0]);
            out.extend(((3 + header.len() + chunk.len()) as u16).to_be_bytes());
            out.extend([0x80, if header.is_empty() { 0 } else { 0xC0 }, header.len() as u8]);
            out.extend(header);
            out.extend_from_slice(chunk);
        }
    }
    out.extend([0, 0, 1, 0xB9]);
    out
}

fn ticks(seconds: f64) -> i64 {
    (seconds * 90_000.0).round() as i64
}

/// The pictures of the MPEG-2 clip as a program stream, stamped where `stamped` says.
fn dvd(path: &Path, stamped: impl Fn(usize, &Packet) -> bool) -> Result<Vec<Packet>> {
    let (_, stored) = pictures(&clip("mpeg2_ts.ts"))?;
    let base = 90_000;
    let parts: Vec<(&[u8], Option<(i64, i64)>)> = stored
        .iter()
        .enumerate()
        .map(|(index, packet)| (&packet.data[..], stamped(index, packet).then(|| (base + ticks(packet.pts), base + ticks(packet.dts.unwrap_or(packet.pts))))))
        .collect();
    std::fs::write(path, program_stream(&parts))?;
    Ok(stored)
}

fn assert_same_pictures(read: &[Packet], expected: &[Packet]) {
    assert_eq!(read.len(), expected.len());
    for (index, (a, b)) in read.iter().zip(expected).enumerate() {
        assert_eq!((&a.data, a.keyframe), (&b.data, b.keyframe), "picture {index}");
        assert!((a.pts - b.pts).abs() < 0.002, "picture {index} is shown at {} instead of {}", a.pts, b.pts);
    }
}

#[test]
fn a_program_stream_reads_as_the_transport_stream_it_was_made_from() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("dvd.vob");
    let expected = dvd(&path, |_, _| true)?;
    let mut demuxer = demux::open(&path)?;
    assert_eq!(demuxer.container(), Container::MpegPs);
    let (track, read) = pictures(&path)?;
    assert_eq!((&track.codec, track.width, track.height, track.frame_rate), (&CodecId::Mpeg2, 320, 180, Some(24.0)));
    assert_same_pictures(&read, &expected);
    let keyframes: Vec<f64> = expected.iter().filter(|packet| packet.keyframe).map(|packet| packet.pts).collect();
    let indexed = demuxer.keyframes(0).context("no index")?;
    assert!(indexed.len() == keyframes.len() && indexed.iter().zip(&keyframes).all(|(a, b)| (a - b).abs() < 1e-4), "{indexed:?}");
    for keyframe in keyframes {
        assert!((demuxer.seek(0, keyframe + 0.03)? - keyframe).abs() < 1e-4);
        assert!((demuxer.read()?.context("no picture")?.pts - keyframe).abs() < 1e-4);
    }
    assert!((demuxer.duration().context("duration")? - 2.0).abs() < 0.05);
    // The export copies it into Matroska.
    let out = dir.path().join("copy.mkv");
    copy(&path, &out, Start::Beginning, None, None)?;
    assert_same_pictures(&pictures(&out)?.1, &expected);
    Ok(())
}

#[test]
fn pictures_without_a_time_stamp_are_timed_from_the_keyframes_that_have_one() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("dvd.vob");
    let expected = dvd(&path, |_, packet| packet.keyframe)?;
    let (track, read) = pictures(&path)?;
    assert_same_pictures(&read, &expected);
    assert_eq!(track.frame_rate, Some(24.0));
    Ok(())
}

#[test]
fn unstamped_pictures_of_a_film_on_dvd_are_shown_for_two_and_three_fields_in_turn() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("film.vob");
    let (_, mut stored) = pictures(&clip("mpeg2_ts.ts"))?;
    let mut display: Vec<usize> = (0..stored.len()).collect();
    display.sort_by(|a, b| stored[*a].pts.total_cmp(&stored[*b].pts));
    // 29.97 pictures a second, every other one shown a field longer: 23.976 of film.
    let field = 1001.0 / 60_000.0;
    let mut at = 0.0;
    for (position, index) in display.into_iter().enumerate() {
        let mut data = stored[index].data.to_vec();
        let find = |data: &[u8], code: &[u8]| data.windows(code.len()).position(|window| window == code);
        if let Some(header) = find(&data, &[0, 0, 1, 0xB3]) {
            data[header + 7] = data[header + 7] & 0xF0 | 4;
            // Not a progressive sequence, whose repeats are whole frames.
            let extension = find(&data, &[0, 0, 1, 0xB5, 0x14]).context("no sequence extension")?;
            data[extension + 5] &= !0x08;
        }
        let coding = (0..data.len() - 8).find(|&at| data[at..at + 4] == [0, 0, 1, 0xB5] && data[at + 4] >> 4 == 8).context("no picture extension")?;
        data[coding + 7] = data[coding + 7] & !0x02 | if position % 2 == 1 { 0x02 } else { 0 };
        stored[index].data = data.into();
        stored[index].pts = at;
        at += field * if position % 2 == 1 { 3.0 } else { 2.0 };
    }
    let write = |stamped: &dyn Fn(usize) -> bool| {
        let parts: Vec<(&[u8], Option<(i64, i64)>)> = stored.iter().enumerate().map(|(index, packet)| (&packet.data[..], stamped(index).then(|| (90_000 + ticks(packet.pts), 90_000 + ticks(packet.pts))))).collect();
        std::fs::write(&path, program_stream(&parts))
    };
    let keyframes: Vec<usize> = stored.iter().enumerate().filter(|(_, packet)| packet.keyframe).map(|(index, _)| index).collect();
    write(&|index| keyframes.contains(&index))?;
    let (track, read) = pictures(&path)?;
    assert_same_pictures(&read, &stored);
    assert_eq!(track.frame_rate, Some(23.976));
    assert_eq!(crate::media::video::Player::open(&path)?.info().fps, 23.976);
    // A group without any stamp goes on from the one before.
    write(&|index| index == 0)?;
    assert_same_pictures(&pictures(&path)?.1, &stored);
    Ok(())
}

#[test]
fn a_dvd_cut_inside_a_group_starts_with_its_first_picture() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let (whole, path) = (dir.path().join("whole.vob"), dir.path().join("cut.vob"));
    let stored = dvd(&whole, |_, _| true)?;
    // From the second keyframe on, stamped, with pictures shown before it.
    let from = stored.iter().enumerate().skip(1).find(|(_, packet)| packet.keyframe).map(|(index, _)| index).context("one keyframe")?;
    let parts: Vec<(&[u8], Option<(i64, i64)>)> = stored[from..].iter().map(|packet| (&packet.data[..], packet.keyframe.then(|| (ticks(packet.pts), ticks(packet.pts))))).collect();
    std::fs::write(&path, program_stream(&parts))?;
    let read = pictures(&path)?.1;
    let first = stored[from..].iter().map(|packet| packet.pts).fold(f64::INFINITY, f64::min);
    let expected: Vec<Packet> = stored[from..].iter().map(|packet| Packet { pts: packet.pts - first, ..packet.clone() }).collect();
    assert_same_pictures(&read, &expected);
    Ok(())
}

/// Adds `by` ticks to every time stamp of a transport stream (33 bits, so they start over).
fn shift_stamps(bytes: &mut [u8], by: i64) {
    let read = |b: &[u8]| i64::from((b[0] >> 1) & 7) << 30 | i64::from(b[1]) << 22 | i64::from(b[2] >> 1) << 15 | i64::from(b[3]) << 7 | i64::from(b[4] >> 1);
    for packet in bytes.chunks_exact_mut(188) {
        let start = if packet[3] & 0x20 != 0 { 5 + usize::from(packet[4]) } else { 4 };
        if packet[1] & 0x40 == 0 || packet.get(start..start + 3) != Some(&[0, 0, 1]) {
            continue;
        }
        let flags = packet[start + 7];
        for (flag, at) in [(0x80, start + 9), (0x40, start + 14)] {
            if flags & flag != 0 {
                let time = (read(&packet[at..]) + by) & ((1 << 33) - 1);
                let shifted = stamp(packet[at] >> 4, time);
                packet[at..at + 5].copy_from_slice(&shifted);
            }
        }
    }
}

#[test]
fn a_transport_stream_whose_clock_starts_over_keeps_its_timeline() -> Result<()> {
    let dir = tempfile::tempdir()?;
    for name in ["mpeg2_ts.ts", "h264_ts.ts", "aac.ts", "mp2.ts"] {
        let source = std::fs::read(clip(name))?;
        for after in [0.4, 1.0] {
            // FFmpeg's streams start at 1.4 s.
            let mut bytes = source.clone();
            shift_stamps(&mut bytes, (1 << 33) - ticks(1.4 + after));
            let path = dir.path().join(name);
            std::fs::write(&path, &bytes)?;
            let (mut original, mut wrapped) = (demux::open(&clip(name))?, demux::open(&path)?);
            let (a, b) = (original.duration().context("duration")?, wrapped.duration().context("duration")?);
            assert!((a - b).abs() < 1e-6, "{name}: {b} s instead of {a}");
            loop {
                match (original.read()?, wrapped.read()?) {
                    (None, None) => break,
                    (Some(a), Some(b)) => assert!(a.track == b.track && a.data == b.data && (a.pts - b.pts).abs() < 1e-6, "{name}: {} became {}", a.pts, b.pts),
                    _ => panic!("{name}: packets are missing"),
                }
            }
        }
    }
    Ok(())
}

/// The sound of a clip in an MP4 of its own, shown through `edits`: (start, length) in
/// seconds of the media.
fn edited_sound(path: &Path, edits: &[(f64, f64)]) -> Result<()> {
    let (track, frames) = packets(&clip("aac.mp4"), TrackKind::Audio)?;
    let mut config = iso::TrackConfig::new(iso::SampleEntry::aac(track.private.clone(), 2, 48_000), 48_000);
    config.edits = edits
        .iter()
        // The encoder's first 1024 samples are padding.
        .map(|(start, length)| iso::Edit { segment_duration: (length * 1000.0) as u64, media_time: (start * 48_000.0) as i64 + 1024, media_rate: 0x10000 })
        .collect();
    let mut writer = iso::Mp4Writer::new(File::create(path)?, iso::WriterOptions::new(iso::Brand::Mp4))?;
    let sound = writer.add_track(config)?;
    for frame in &frames {
        writer.write_sample(sound, iso::WriteSample { data: &frame.data, duration: 1024, composition_offset: 0, is_sync: true })?;
    }
    writer.finish()?;
    Ok(())
}

fn loudness(path: &Path, from: f64, to: f64) -> Result<f32> {
    let (mut at, mut peak) = (0usize, 0.0f32);
    let rate = f64::from(crate::audio::RATE);
    crate::media::decode_audio(path, |[left, _]| {
        if (from * rate..to * rate).contains(&(at as f64)) {
            peak = peak.max(left.abs());
        }
        at += 1;
        Ok(())
    })?;
    Ok(peak)
}

#[test]
fn one_edit_of_an_mp4_plays_just_that_part_of_the_sound() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("trimmed.mp4");
    // The tones last from 0.2 to 1.3 s of the media.
    edited_sound(&path, &[(0.1, 0.5)])?;
    assert!(loudness(&path, 0.0, 0.08)? < 0.01);
    assert!(loudness(&path, 0.12, 0.49)? > 0.2);
    assert_eq!(loudness(&path, 0.51, 9.0)?, 0.0);
    Ok(())
}

#[test]
fn sound_goes_on_after_the_first_of_several_edits() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("cut.mp4");
    // 0.1 to 0.6 s, then 0.8 to 1.25 s of the media: 0.95 s without a pause.
    edited_sound(&path, &[(0.1, 0.5), (0.8, 0.45)])?;
    assert!(loudness(&path, 0.12, 0.49)? > 0.2);
    let later = loudness(&path, 0.55, 0.9)?;
    assert!(later > 0.2, "Silent after the first edit ({later})");
    Ok(())
}

#[test]
fn mpeg4_with_two_pictures_in_a_chunk_is_not_copied() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let (_, stored) = pictures(&clip("mpeg4.avi"))?;
    let mut bytes = std::fs::read(clip("mpeg4.avi"))?;
    // A second picture start code inside the second chunk.
    let chunk = &stored[1].data;
    let at = bytes.windows(chunk.len()).position(|window| window == &chunk[..]).context("chunk")? + chunk.len() / 2;
    bytes[at..at + 4].copy_from_slice(&[0, 0, 1, 0xB6]);
    let path = dir.path().join("packed.avi");
    std::fs::write(&path, bytes)?;
    let stream = mux::inspect(&path)?;
    assert!(stream.blocked.is_some());
    for format in [Format::Mp4, Format::Matroska] {
        assert!(!stream.holds(format));
        assert_eq!(stream.start(format, 0.0), Err(Refusal::Codec("MPEG-4 Part 2".into())));
        assert_eq!(mux::inspect(&clip("mpeg4.avi"))?.start(format, 0.0), Ok(Start::Beginning));
    }
    Ok(())
}

#[test]
fn an_avi_without_an_index_copies_from_its_start_only() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("unindexed.avi");
    let mut bytes = std::fs::read(clip("mpeg4.avi"))?;
    for index in [b"idx1", b"indx"] {
        while let Some(at) = bytes.windows(4).position(|window| window == index) {
            bytes[at..at + 4].copy_from_slice(b"JUNK");
        }
    }
    std::fs::write(&path, bytes)?;
    let stream = mux::inspect(&path)?;
    assert_eq!(stream.keyframes, None);
    assert_eq!(stream.start(Format::Mp4, 0.0), Ok(Start::Beginning));
    assert_eq!(stream.start(Format::Mp4, 0.5), Err(Refusal::Unindexed));
    // With its index the same file is copied from its second keyframe.
    let indexed = mux::inspect(&clip("mpeg4.avi"))?;
    let second = indexed.keyframes.as_ref().context("no index")?[1];
    assert_eq!(indexed.start(Format::Mp4, second), Ok(Start::Keyframe(second)));
    let out = dir.path().join("copy.mkv");
    copy(&path, &out, Start::Beginning, None, None)?;
    let data = |path: &Path| -> Result<Vec<_>> { Ok(pictures(path)?.1.into_iter().map(|packet| packet.data).collect()) };
    assert_eq!(data(&out)?, data(&clip("mpeg4.avi"))?);
    Ok(())
}

#[test]
fn a_stream_without_keyframes_is_not_copied_from_its_middle() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("broadcast.ts");
    let mut bytes = std::fs::read(clip("h264_ts.ts"))?;
    // IDR slices become ordinary ones, as broadcasts that refresh the picture gradually have.
    for at in 0..bytes.len() - 4 {
        if bytes[at..at + 3] == [0, 0, 1] && bytes[at + 3] & 0x9F == 5 {
            bytes[at + 3] = bytes[at + 3] & 0xE0 | 1;
        }
    }
    std::fs::write(&path, bytes)?;
    let stream = mux::inspect(&path)?;
    assert_eq!(stream.keyframes, Some(Vec::new()));
    assert_eq!(stream.start(Format::Mp4, 0.0), Ok(Start::Beginning));
    assert_eq!(stream.start(Format::Mp4, 1.0), Err(Refusal::Keyframe { before: 0.0, after: None }));
    // A copy asked for anyway fails instead of starting on a picture nothing can decode.
    let error = copy(&path, &dir.path().join("copy.mp4"), Start::Keyframe(1.0), None, None).unwrap_err();
    assert!(error.to_string().contains("keyframe"), "{error:#}");
    Ok(())
}

/// Reads, checks and copies a file, whatever it holds.
fn exercise(path: &Path, dir: &Path) {
    use crate::media::decode::AudioSource;
    if let Ok(mut demuxer) = demux::open(path) {
        let tracks: Vec<usize> = demuxer.tracks().iter().map(|track| track.index).collect();
        for _ in 0..5000 {
            if !matches!(demuxer.read(), Ok(Some(_))) {
                break;
            }
        }
        for track in tracks {
            let _ = demuxer.keyframes(track);
            for time in [1.0, 0.3, 1e9, 0.0] {
                let _ = demuxer.seek(track, time).and_then(|_| demuxer.read());
            }
        }
    }
    // The in-app reader only: Windows' own can take the process down on a damaged header.
    let engine = crate::media::audio::Engine;
    let _ = engine.streams(path);
    let _ = engine.supports(path, crate::media::Pick::First);
    if let Ok(stream) = mux::inspect(path) {
        let _ = stream.start(Format::Mp4, 0.7);
        for name in ["out.mp4", "out.mkv"] {
            for start in [Start::Beginning, Start::Keyframe(0.5)] {
                let _ = copy(path, &dir.join(name), start, Some(1.5), None);
            }
        }
    }
}

/// Runs `exercise` on every file, away from the test so that a hang fails it.
fn assert_survives(dir: &Path, files: Vec<PathBuf>) {
    let (begin, begun) = crossbeam_channel::unbounded();
    let work = dir.to_owned();
    let worker = std::thread::spawn(move || {
        for path in files {
            let _ = begin.send(path.clone());
            exercise(&path, &work);
        }
    });
    let mut current = PathBuf::new();
    loop {
        // Milliseconds are enough for a file; the time is for a busy computer.
        match begun.recv_timeout(Duration::from_secs(60)) {
            Ok(path) => current = path,
            Err(crossbeam_channel::RecvTimeoutError::Timeout) => panic!("Hung on {}", current.display()),
            Err(crossbeam_channel::RecvTimeoutError::Disconnected) => break,
        }
    }
    assert!(worker.join().is_ok(), "Crashed on {}", current.display());
}

/// The width and height a player shows the picture of an MP4 in.
#[cfg(windows)]
fn shown(path: &Path) -> Result<(f64, f64)> {
    let file = mp4_file(path)?;
    let video = file.tracks.iter().find_map(|track| track.video()).context("no picture")?;
    let (h, v) = video.pixel_aspect.unwrap_or((1, 1));
    Ok((f64::from(video.width) * f64::from(h) / f64::from(v), f64::from(video.height)))
}

/// Encodes a video at the size the app reads from it, as working copies are made.
#[cfg(windows)]
fn encode_at_its_size(source: &Path, out: &Path) -> Result<()> {
    let info = crate::media::probe(source)?;
    let options = crate::media::VideoOptions { from: 0.0, to: 0.5, width: info.width, height: info.height, fps: 24, bitrate: 1_000_000, acceleration: crate::media::Acceleration::Off, copy_video: false };
    let mut silence = crate::audio::Mixer::samples(vec![[0.0; 2]; crate::audio::RATE as usize])?;
    crate::media::export(out, source, &mut silence, options, |_| Ok(()))
}

#[cfg(windows)]
#[test]
fn an_encoded_copy_of_an_anamorphic_video_keeps_its_shape() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut squeezed = Vec::new();
    for (name, codec) in [("h264_main.mp4", "V_MPEG4/ISO/AVC"), ("hevc_pq.mkv", "V_MPEGH/ISO/HEVC")] {
        let (track, stored) = pictures(&clip(name))?;
        let mut spec = mkv::TrackSpec::new(mkv::TrackKind::Video, codec);
        spec.codec_private = track.private;
        spec.video_size = Some((320, 180));
        spec.display_size = Some((240, 180));
        let timed: Vec<Picture> = stored.iter().map(|packet| ((packet.pts * 1000.0).round() as i64, packet.keyframe, packet.data.to_vec())).collect();
        let (matroska, source, out) = (dir.path().join("source.mkv"), dir.path().join("source.mp4"), dir.path().join("out.mp4"));
        write_mkv(&matroska, spec, 1_000_000, &timed)?;
        copy(&matroska, &source, Start::Beginning, None, None)?;
        assert_eq!(shown(&source)?, (240.0, 180.0));
        encode_at_its_size(&source, &out)?;
        let (width, height) = shown(&out)?;
        if (width / height - 240.0 / 180.0).abs() > 0.02 {
            squeezed.push(format!("{name}: {width}x{height}"));
        }
    }
    assert!(squeezed.is_empty(), "Shown 240x180, encoded as {squeezed:?}");
    Ok(())
}

/// Twenty numbered pictures 40 ms apart, the last ten a second later.
#[cfg(windows)]
fn write_paused(dir: &Path) -> Result<PathBuf> {
    let even = dir.join("even.mp4");
    crate::media::write_test_clip(&even, 320, 180, 25, 20, &[])?;
    let (track, stored) = pictures(&even)?;
    let timed: Vec<Picture> = stored
        .iter()
        .map(|packet| {
            let frame = (packet.pts * 25.0).round() as i64;
            (frame * 40 + if frame < 10 { 0 } else { 1000 }, packet.keyframe, packet.data.to_vec())
        })
        .collect();
    let mut spec = mkv::TrackSpec::new(mkv::TrackKind::Video, "V_MPEG4/ISO/AVC");
    spec.codec_private = track.private;
    spec.video_size = Some((320, 180));
    let (matroska, paused) = (dir.join("paused.mkv"), dir.join("paused.mp4"));
    write_mkv(&matroska, spec, 1_000_000, &timed)?;
    copy(&matroska, &paused, Start::Beginning, None, None)?;
    Ok(paused)
}

/// The picture of [`write_paused`] on screen at each time. The tenth stays for a second.
#[cfg(windows)]
const PAUSED: [(f64, f64); 7] = [(0.1, 2.0), (0.37, 9.0), (0.7, 9.0), (1.0, 9.0), (1.3, 9.0), (1.42, 10.0), (1.5, 12.0)];

#[cfg(windows)]
fn assert_paused(what: &str, mut video: Box<dyn crate::media::VideoSource>) -> Result<()> {
    let seen: Vec<f64> = PAUSED.iter().map(|(time, _)| Ok(crate::media::test_clip_frame(&video.frame(*time, None)?))).collect::<Result<_>>()?;
    let right = seen.iter().zip(PAUSED).all(|(seen, (_, expected))| (seen - expected).abs() < 0.45);
    assert!(right, "{what}: at {PAUSED:?} (time, picture) shows {seen:.1?}");
    Ok(())
}

/// The same decoder on every computer, whatever its graphics card.
#[cfg(windows)]
fn software_player(path: &Path) -> Result<crate::media::video::Player> {
    crate::media::video::Player::with_factories(path, vec![crate::media::video::Factory::software()])
}

#[cfg(windows)]
#[test]
fn the_engine_holds_a_picture_through_a_pause() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let paused = write_paused(dir.path())?;
    assert_paused("engine", Box::new(software_player(&paused)?))
}

#[cfg(windows)]
#[test]
fn the_preview_holds_a_picture_through_a_pause() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let paused = write_paused(dir.path())?;
    // With the graphics card too, where there is one.
    for hardware in [false, true] {
        assert_paused("preview", crate::media::open_video(&paused, hardware)?)?;
        // The preview's own frames, forwards and back.
        let mut video = crate::media::open_video(&paused, hardware)?;
        for (time, expected) in PAUSED.into_iter().chain(PAUSED.into_iter().rev()) {
            let frame = video.video_frame(time)?;
            let rgba = crate::media::video::convert::to_rgba(&frame, frame.width, frame.height).into();
            let seen = crate::media::test_clip_frame(&crate::media::Frame { width: frame.width, height: frame.height, rgba });
            assert!((seen - expected).abs() < 0.45, "hardware {hardware}: at {time} s shows {seen:.1} instead of {expected}");
        }
    }
    Ok(())
}

/// Windows says 11.1 pictures a second for the file, the average with the still in it.
#[cfg(windows)]
#[test]
fn a_pause_does_not_lower_the_rate_of_a_video() -> Result<()> {
    let dir = tempfile::tempdir()?;
    assert_eq!(crate::media::probe(&write_paused(dir.path())?)?.fps, 25.0);
    Ok(())
}

#[cfg(windows)]
#[test]
fn an_encoded_export_keeps_the_pictures_around_a_pause() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let (paused, out) = (write_paused(dir.path())?, dir.path().join("out.mp4"));
    let options = crate::media::VideoOptions { from: 0.0, to: 1.72, width: 320, height: 180, fps: 25, bitrate: 2_000_000, acceleration: crate::media::Acceleration::Off, copy_video: false };
    let mut silence = crate::audio::Mixer::samples(vec![[0.0; 2]; crate::audio::RATE as usize * 2])?;
    for acceleration in [crate::media::Acceleration::Off, crate::media::Acceleration::Auto] {
        crate::media::export(&out, &paused, &mut silence, crate::media::VideoOptions { acceleration, ..options }, |_| Ok(()))?;
        assert_paused("export", Box::new(software_player(&out)?))?;
    }
    Ok(())
}

const DAMAGED: [&str; 12] = ["h264_main.mp4", "h264_fragmented.mp4", "hevc_main10_cra.mkv", "av1_10.mp4", "vp9_8.webm", "mpeg2.mkv", "mpeg4.avi", "pcm.avi", "mpeg2_ts.ts", "h264_ts.ts", "opus.mp4", "aac_delayed.mov"];

#[test]
fn damaged_headers_and_cut_files_neither_crash_nor_hang_reading_and_copying() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut files = Vec::new();
    let mut seed = 23u64;
    let mut random = move || {
        seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
        (seed >> 33) as usize
    };
    for name in DAMAGED {
        let bytes = std::fs::read(clip(name))?;
        // MP4 keeps its header where `moov` is, which is the end in these files.
        let header = bytes.windows(4).position(|window| window == b"moov").unwrap_or(0);
        let reach = 1024.min(bytes.len() - header);
        for round in 0..12 {
            let mut broken = bytes.clone();
            for _ in 0..1 + round % 4 {
                let at = header + random() % reach;
                broken[at] = if round % 2 == 0 { broken[at] ^ 1 << (random() % 8) } else { [0, 0x7F, 0x80, 0xFF][random() % 4] };
            }
            let path = dir.path().join(format!("{round}-{name}"));
            std::fs::write(&path, broken)?;
            files.push(path);
        }
        for (index, keep) in [0.02, 0.3, 0.6, 0.99].into_iter().enumerate() {
            let path = dir.path().join(format!("cut{index}-{name}"));
            std::fs::write(&path, &bytes[..(bytes.len() as f64 * keep) as usize])?;
            files.push(path);
        }
    }
    assert_survives(dir.path(), files);
    Ok(())
}

#[test]
fn a_box_size_that_leads_back_in_the_file_does_not_hang() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut files = Vec::new();
    for name in ["aac.mp4", "aac_delayed.mov", "h264_main.mp4"] {
        let bytes = std::fs::read(clip(name))?;
        let first = u32::from_be_bytes(bytes[..4].try_into()?) as usize;
        for back in [first as u64, 8, 1] {
            // Between the first box and the rest, one whose size wraps around 2^64.
            let wrapping = [&1u32.to_be_bytes()[..], b"free", &0u64.wrapping_sub(back).to_be_bytes()].concat();
            let path = dir.path().join(format!("{back}-{name}"));
            std::fs::write(&path, [&bytes[..first], &wrapping, &bytes[first..]].concat())?;
            files.push(path);
        }
    }
    assert_survives(dir.path(), files);
    Ok(())
}

/// Windows' MP4 reader crashes the process it runs in, so the file is read in another one:
/// this test again, told the file.
#[cfg(windows)]
#[test]
fn a_track_header_without_media_does_not_close_the_app() -> Result<()> {
    const FILE: &str = "DUBLINE_TEST_DAMAGED_FILE";
    if let Some(path) = std::env::var_os(FILE) {
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn SetErrorMode(mode: u32) -> u32;
        }
        // No message window for the crash.
        unsafe { SetErrorMode(0x0001 | 0x0002) };
        let _ = crate::media::check(Path::new(&path));
        return Ok(());
    }
    let dir = tempfile::tempdir()?;
    let mut bytes = std::fs::read(clip("h264_main.mp4"))?;
    let at = bytes.windows(4).position(|window| window == b"mdia").context("mdia")?;
    bytes[at] ^= 0x40;
    let path = dir.path().join("damaged.mp4");
    std::fs::write(&path, bytes)?;
    let output = std::process::Command::new(std::env::current_exe()?)
        .args(["--exact", "--include-ignored", "tests::containers::a_track_header_without_media_does_not_close_the_app"])
        .env(FILE, &path)
        .output()?;
    assert!(output.status.success(), "The process reading the file ended with {}", output.status);
    assert!(String::from_utf8_lossy(&output.stdout).contains("1 passed"), "The other process did not run this test");
    Ok(())
}

/// A phone in low light holds one picture in ten for 50 ms: the others are still 33 ms apart, and
/// an export at a lower rate than 30 loses pictures.
#[cfg(windows)]
#[test]
fn a_few_longer_pictures_do_not_lower_the_rate_of_a_phone_video() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let (track, stored) = pictures(&clip("hevc_main.mp4"))?;
    let mut order: Vec<usize> = (0..stored.len()).collect();
    order.sort_by(|a, b| stored[*a].pts.total_cmp(&stored[*b].pts));
    let shown = |index: usize| order.iter().position(|other| *other == index).unwrap() as f64;
    let time = |frame: f64| ((frame + 0.5 * (frame / 10.0).floor()) * 1000.0 / 30.0).round() as i64;
    let timed: Vec<Picture> = stored.iter().enumerate().map(|(index, packet)| (time(shown(index)), packet.keyframe, packet.data.to_vec())).collect();
    let mut spec = mkv::TrackSpec::new(mkv::TrackKind::Video, "V_MPEGH/ISO/HEVC");
    spec.codec_private = track.private;
    spec.video_size = Some((track.width, track.height));
    let (matroska, phone) = (dir.path().join("phone.mkv"), dir.path().join("phone.mp4"));
    write_mkv(&matroska, spec, 1_000_000, &timed)?;
    copy(&matroska, &phone, Start::Beginning, None, None)?;
    let fps = crate::media::probe(&phone)?.fps;
    // The export dialog offers no more than this rate, rounded.
    assert_eq!(fps.round(), 30.0, "probed as {fps}");
    Ok(())
}

/// Film with its pictures shown for two and three fields in turn is 24 pictures a second to
/// both readers.
#[cfg(windows)]
#[test]
fn both_readers_agree_on_the_rate_of_film_with_pulldown() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let even = dir.path().join("even.mp4");
    crate::media::write_test_clip(&even, 320, 180, 25, 96, &[])?;
    let (track, stored) = pictures(&even)?;
    let time = |frame: i64| ((frame * 5 / 2) as f64 * 1001.0 / 60.0).round() as i64;
    let timed: Vec<Picture> = stored.iter().map(|packet| (time((packet.pts * 25.0).round() as i64), packet.keyframe, packet.data.to_vec())).collect();
    let mut spec = mkv::TrackSpec::new(mkv::TrackKind::Video, "V_MPEG4/ISO/AVC");
    spec.codec_private = track.private;
    spec.video_size = Some((320, 180));
    let (matroska, film) = (dir.path().join("film.mkv"), dir.path().join("film.mp4"));
    write_mkv(&matroska, spec, 1_000_000, &timed)?;
    copy(&matroska, &film, Start::Beginning, None, None)?;
    assert_eq!(crate::media::video::Player::open(&film)?.info().fps.round(), 24.0);
    assert_eq!(crate::media::probe(&film)?.fps.round(), 24.0);
    Ok(())
}

/// A seek to the very end of a fragmented file shows its last picture, as it does in others.
#[cfg(windows)]
#[test]
fn a_seek_to_the_end_of_a_fragmented_video_shows_its_last_picture() -> Result<()> {
    let path = clip("h264_fragmented.mp4");
    let duration = crate::media::probe(&path)?.duration;
    let mut played = crate::media::open_video(&path, false)?;
    played.frame(duration - 0.5, None)?;
    let last = played.frame(duration, None)?;
    for before in [0.0, 0.02, 0.04, 0.06] {
        let sought = crate::media::open_video(&path, false)?.frame(duration - before, None)?;
        assert!(sought.rgba == last.rgba, "{before} s before the end");
    }
    Ok(())
}
