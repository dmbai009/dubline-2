//! Scenario tests: which picture is shown when, how much is decoded for it, what damaged
//! streams and failing decoders do to the rest of a video, and how a picture's shape, size
//! and colours reach the screen and the exported file.
use super::engine::hash;
use crate::display::Offscreen;
use crate::media::demux::{self, CodecId, Container, Demuxer, Packet, Track, TrackKind};
use crate::media::video::player::Interrupted;
use crate::media::video::{Backend, Chroma, ColorInfo, Factory, Matrix, PixelFormat, Plane, Player, Samples, VideoDecoder, VideoFrame, convert, nal};
use anyhow::{Context, Result, bail};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

const FRAME: f64 = 1.0 / 24.0;

fn clip(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/media").join(name)
}

fn software() -> Vec<Factory> {
    vec![Factory::software()]
}

/// The picture packets of a clip in memory, to be changed before they are played.
struct Reel {
    track: Track,
    packets: Vec<Packet>,
    next: usize,
    duration: f64,
}

impl Reel {
    fn read(path: &Path) -> Result<Self> {
        let mut demuxer = demux::open(path)?;
        let track = demuxer.tracks().iter().find(|track| track.kind == TrackKind::Video).context("no video")?.clone();
        let duration = demuxer.duration().context("no duration")?;
        demuxer.select(&[track.index]);
        let mut packets = Vec::new();
        while let Some(packet) = demuxer.read()? {
            packets.push(packet);
        }
        Ok(Self { track, packets, next: 0, duration })
    }

    fn play(self, factories: Vec<Factory>) -> Result<Player> {
        Player::from_demuxer(Box::new(self), factories)
    }

    /// Zeroes everything after the unit headers of a packet, as a lost block of a file does.
    fn wipe(&mut self, index: usize) {
        let length_size = match self.track.codec {
            CodecId::H264 => nal::avcc(&self.track.private).map_or(0, |config| config.length_size),
            CodecId::Hevc => nal::hvcc(&self.track.private).map_or(0, |config| config.length_size),
            _ => 0,
        };
        let packet = &mut self.packets[index];
        let mut data = packet.data.to_vec();
        if length_size == 0 {
            data[4..].fill(0);
        } else {
            let header = if self.track.codec == CodecId::H264 { 1 } else { 2 };
            let units: Vec<(usize, usize)> = nal::units(&packet.data, length_size).iter().map(|unit| (unit.as_ptr() as usize - packet.data.as_ptr() as usize, unit.len())).collect();
            for (start, length) in units {
                data[start + header..start + length].fill(0);
            }
        }
        packet.data = data.into();
    }
}

impl Demuxer for Reel {
    fn container(&self) -> Container {
        Container::Matroska
    }
    fn tracks(&self) -> &[Track] {
        std::slice::from_ref(&self.track)
    }
    fn select(&mut self, _tracks: &[usize]) {}
    fn read(&mut self) -> Result<Option<Packet>> {
        self.next += 1;
        Ok(self.packets.get(self.next - 1).cloned())
    }
    fn seek(&mut self, _track: usize, time: f64) -> Result<f64> {
        self.next = self.packets.iter().rposition(|packet| packet.keyframe && packet.pts <= time + 1e-9).unwrap_or(0);
        Ok(self.packets[self.next].pts)
    }
    fn duration(&self) -> Option<f64> {
        Some(self.duration)
    }
    fn keyframes(&self, _track: usize) -> Option<Vec<f64>> {
        Some(self.packets.iter().filter(|packet| packet.keyframe).map(|packet| packet.pts).collect())
    }
}

/// What a test decoder does with a packet before the software decoder gets it.
type Check = Arc<dyn Fn(&Packet) -> Result<()> + Send + Sync>;

/// The software decoder behind a check.
struct Checked {
    inner: Box<dyn VideoDecoder>,
    check: Check,
}

impl VideoDecoder for Checked {
    fn name(&self) -> String {
        "checked".into()
    }
    fn decode(&mut self, packet: &Packet) -> Result<()> {
        (self.check)(packet)?;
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

fn checked(check: impl Fn(&Packet) -> Result<()> + Send + Sync + 'static) -> Factory {
    let check: Check = Arc::new(check);
    Factory::new(Backend::Software, move |track: &Track| Ok(Box::new(Checked { inner: crate::media::video::software_decoder(track)?, check: check.clone() }) as Box<dyn VideoDecoder>))
}

/// A software decoder with the number of packets it was given.
fn counting() -> (Vec<Factory>, Arc<AtomicUsize>) {
    let fed = Arc::new(AtomicUsize::new(0));
    let count = fed.clone();
    let factory = checked(move |_| {
        count.fetch_add(1, Ordering::Relaxed);
        Ok(())
    });
    (vec![factory], fed)
}

/// Every picture of a video in order.
fn pictures(player: &mut Player) -> Result<Vec<(f64, String)>> {
    let mut shown = Vec::new();
    while let Some(frame) = player.next_frame()? {
        shown.push((frame.pts, hash(&frame)));
    }
    Ok(shown)
}

fn near(a: f64, b: f64) -> bool {
    (a - b).abs() < 2e-3
}

// How much is decoded for a picture.

#[test]
fn a_picture_costs_only_the_packets_it_needs() -> Result<()> {
    let (factories, fed) = counting();
    let mut player = Player::with_factories(&clip("h264_main.mp4"), factories)?;
    // Picture by picture nothing is decoded twice.
    for index in 0..24 {
        let frame = player.frame_at((f64::from(index) + 0.5) * FRAME)?;
        assert!(near(frame.pts, f64::from(index) * FRAME), "picture {index} at {}", frame.pts);
    }
    let played = fed.load(Ordering::Relaxed);
    assert!((24..=48).contains(&played), "{played} packets for 24 pictures");
    // The same picture again costs nothing.
    player.frame_at(23.8 * FRAME)?;
    assert_eq!(fed.load(Ordering::Relaxed), played);
    // Back, then far ahead: only the packets from the keyframe on.
    assert!(near(player.frame_at(0.0)?.pts, 0.0));
    fed.store(0, Ordering::Relaxed);
    assert!(near(player.frame_at(1.9)?.pts, 45.0 * FRAME));
    let fed = fed.load(Ordering::Relaxed);
    assert!(fed <= 12, "{fed} packets for a jump to the last keyframe");
    Ok(())
}

#[test]
fn switching_between_sequential_and_timed_reads_preserves_the_cursor() -> Result<()> {
    let (factories, fed) = counting();
    let mut player = Player::with_factories(&clip("h264_main.mp4"), factories)?;
    let first = player.next_frame()?.context("first picture")?;
    let second = player.next_frame()?.context("second picture")?;
    let count = fed.load(Ordering::Relaxed);
    let same = player.frame_at(second.pts + FRAME * 0.5)?;
    assert_eq!(hash(&same), hash(&second));
    assert_eq!(fed.load(Ordering::Relaxed), count, "the current picture is already decoded");
    let third = player.next_frame()?.context("third picture")?;
    assert!(near(third.pts, 2.0 * FRAME));
    assert_eq!(hash(&player.frame_at(first.pts)?), hash(&first));
    assert_eq!(hash(&player.next_frame()?.context("second picture after rewind")?), hash(&second));
    Ok(())
}

#[test]
fn the_end_of_a_video_is_decoded_once() -> Result<()> {
    let (factories, fed) = counting();
    let mut player = Player::with_factories(&clip("h264_main.mp4"), factories)?;
    for index in 0..48 {
        let frame = player.frame_at((f64::from(index) + 0.5) * FRAME)?;
        assert!(near(frame.pts, f64::from(index) * FRAME), "picture {index} at {}", frame.pts);
    }
    // The twelve packets of the last group may be decoded a second time, once.
    let fed = fed.load(Ordering::Relaxed);
    assert!((48..=60).contains(&fed), "{fed} packets decoded to play a video of 48 from start to end");
    Ok(())
}

#[test]
fn an_interrupted_request_goes_on_from_where_it_stopped() -> Result<()> {
    let expected = Player::with_factories(&clip("h264_main.mp4"), software())?.frame_at(1.4)?;
    let fed = Arc::new(Mutex::new(Vec::new()));
    let (list, packets) = (fed.clone(), fed.clone());
    let factory = checked(move |packet| {
        list.lock().unwrap().push((packet.pts / FRAME).round() as i64);
        Ok(())
    });
    let mut player = Player::with_factories(&clip("h264_main.mp4"), vec![factory])?;
    let once = AtomicBool::new(true);
    player.set_interrupt(Box::new(move || packets.lock().unwrap().len() == 4 && once.swap(false, Ordering::Relaxed)));
    let error = player.frame_at(1.4).err().context("The request was interrupted")?;
    assert!(error.is::<Interrupted>(), "{error:#}");
    let frame = player.frame_at(1.4)?;
    assert_eq!((frame.pts, hash(&frame)), (expected.pts, hash(&expected)));
    let mut fed = std::mem::take(&mut *fed.lock().unwrap());
    let count = fed.len();
    fed.sort_unstable();
    fed.dedup();
    assert_eq!((fed.first(), fed.len()), (Some(&24), count), "From the keyframe at 1 s on, no packet twice");
    Ok(())
}

#[test]
fn a_jump_after_an_interrupted_seek_starts_at_the_nearest_keyframe() -> Result<()> {
    let (factories, fed) = counting();
    let mut player = Player::with_factories(&clip("h264_main.mp4"), factories)?;
    let once = AtomicBool::new(true);
    player.set_interrupt(Box::new(move || once.swap(false, Ordering::Relaxed)));
    let error = player.frame_at(0.0).err().context("The first request was interrupted")?;
    assert!(error.is::<Interrupted>(), "{error:#}");
    let frame = player.frame_at(1.9)?;
    assert!(near(frame.pts, 45.0 * FRAME), "{}", frame.pts);
    // Keyframes lie every twelve packets, the last at 1.5 s.
    let fed = fed.load(Ordering::Relaxed);
    assert!(fed <= 12, "{fed} packets decoded for a picture at most 12 after a keyframe");
    Ok(())
}

#[test]
fn past_the_last_picture_it_stays_on_screen() -> Result<()> {
    // Sound that goes on for a second after the picture.
    let mut reel = Reel::read(&clip("h264_main.mp4"))?;
    reel.duration += 1.0;
    let mut player = reel.play(software())?;
    let last = Player::with_factories(&clip("h264_main.mp4"), software())?.frame_at(1.99)?;
    for time in [2.2, 2.5, 2.97, 60.0] {
        let frame = player.frame_at(time)?;
        assert_eq!((frame.pts, hash(&frame)), (last.pts, hash(&last)), "at {time}");
    }
    assert!(near(player.frame_at(1.0)?.pts, 1.0), "Back into the video");
    // A file cut off in the middle: what is left plays, then its last picture stays.
    let dir = tempfile::tempdir()?;
    let bytes = std::fs::read(clip("hevc_main10_cra.mkv"))?;
    let cut = dir.path().join("cut.mkv");
    std::fs::write(&cut, &bytes[..bytes.len() / 2])?;
    let intact = pictures(&mut Player::with_factories(&clip("hevc_main10_cra.mkv"), software())?)?;
    let mut player = Player::with_factories(&cut, software())?;
    assert!(near(player.info().duration, 2.008), "The header still says {}", player.info().duration);
    let left = pictures(&mut player)?;
    assert!(left.len() > 12 && left.len() < 40, "{} pictures left", left.len());
    let tail = player.frame_at(1.9)?;
    assert_eq!(Some(&(tail.pts, hash(&tail))), left.last());
    assert!(near(player.frame_at(0.25)?.pts, intact[6].0));
    Ok(())
}

#[test]
fn the_last_picture_is_not_decoded_again_for_every_request_after_it() -> Result<()> {
    let mut reel = Reel::read(&clip("h264_main.mp4"))?;
    reel.duration += 1.0;
    let (factories, fed) = counting();
    let mut player = reel.play(factories)?;
    let last = player.frame_at(2.1)?.pts;
    assert!(near(last, 47.0 * FRAME), "{last}");
    fed.store(0, Ordering::Relaxed);
    for step in 1..=10 {
        assert_eq!(player.frame_at(2.1 + f64::from(step) * FRAME)?.pts, last);
    }
    assert_eq!(fed.load(Ordering::Relaxed), 0, "packets decoded again for ten requests of a picture at hand");
    Ok(())
}

/// `mpeg4.avi` at two frames a second (24 s long) without its index, as an interrupted
/// download leaves it.
fn avi_without_index(dir: &Path) -> Result<PathBuf> {
    let mut bytes = std::fs::read(clip("mpeg4.avi"))?;
    let rate = bytes.windows(4).position(|window| window == b"strh").context("strh")? + 8 + 24;
    assert_eq!(bytes[rate..rate + 4], 24u32.to_le_bytes());
    bytes[rate..rate + 4].copy_from_slice(&2u32.to_le_bytes());
    let index = bytes.windows(4).rposition(|window| window == b"idx1").context("idx1")?;
    bytes[index..index + 4].copy_from_slice(b"JUNK");
    let path = dir.join("noindex.avi");
    std::fs::write(&path, bytes)?;
    Ok(path)
}

#[test]
fn an_avi_without_an_index_still_shows_the_right_pictures() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = avi_without_index(dir.path())?;
    assert_eq!(demux::open(&path)?.keyframes(0), None);
    let expected = pictures(&mut Player::with_factories(&clip("mpeg4.avi"), software())?)?;
    let mut player = Player::with_factories(&path, software())?;
    assert!(near(player.info().duration, 24.0), "{}", player.info().duration);
    for (time, index) in [(10.0, 20), (13.2, 26), (4.0, 8), (23.9, 47)] {
        let frame = player.frame_at(time)?;
        assert!(near(frame.pts, index as f64 / 2.0) && hash(&frame) == expected[index].1, "at {time}: {}", frame.pts);
    }
    Ok(())
}

#[test]
fn skipping_ahead_in_an_avi_without_an_index_decodes_on() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let (factories, fed) = counting();
    let mut player = Player::with_factories(&avi_without_index(dir.path())?, factories)?;
    assert!(near(player.frame_at(10.0)?.pts, 10.0));
    fed.store(0, Ordering::Relaxed);
    assert!(near(player.frame_at(13.0)?.pts, 13.0));
    // Only the first frame is a known place to start: going on costs six frames (and what the
    // decoder works ahead), starting over costs 27.
    let fed = fed.load(Ordering::Relaxed);
    assert!(fed <= 16, "{fed} packets decoded to move six pictures on");
    Ok(())
}

// Damaged streams and failing decoders.

/// Plays `name` with three of its B-pictures wiped and returns how far the times of the
/// pictures that survived moved, in frames.
fn shift_after_lost_pictures(name: &str) -> Result<f64> {
    let intact: BTreeMap<String, f64> = pictures(&mut Player::with_factories(&clip(name), software())?)?.into_iter().map(|(pts, hash)| (hash, pts)).collect();
    assert_eq!(intact.len(), 48, "{name}: every picture is different");
    let mut reel = Reel::read(&clip(name))?;
    // B-pictures no other picture refers to: their loss harms nothing else.
    let length_size = 4;
    let disposable: Vec<usize> = (0..reel.packets.len())
        .filter(|&index| {
            nal::units(&reel.packets[index].data, length_size).iter().all(|unit| match reel.track.codec {
                CodecId::H264 => !matches!(unit[0] & 0x1F, 1..=5) || unit[0] & 0x1F == 1 && unit[0] >> 5 == 0,
                _ => (unit[0] >> 1) & 0x3F >= 32 || matches!((unit[0] >> 1) & 0x3F, 0 | 8),
            })
        })
        .collect();
    assert!(disposable.len() > 6, "{name}: {disposable:?}");
    for &index in &disposable[1..4] {
        reel.wipe(index);
    }
    let shown = pictures(&mut reel.play(software())?)?;
    let survivors: Vec<(f64, f64)> = shown.iter().filter_map(|(pts, hash)| Some((*pts, *intact.get(hash)?))).collect();
    assert!(survivors.len() >= 40, "{name}: {} of {} pictures are intact", survivors.len(), shown.len());
    Ok(survivors.iter().map(|(got, want)| ((got - want) / FRAME).abs()).fold(0.0, f64::max))
}

#[test]
fn lost_h264_pictures_leave_the_times_of_the_others_alone() -> Result<()> {
    let shift = shift_after_lost_pictures("h264_main.mp4")?;
    assert!(shift < 0.1, "Pictures are shown up to {shift:.1} frames off");
    Ok(())
}

#[test]
fn lost_hevc_pictures_leave_the_times_of_the_others_alone() -> Result<()> {
    let shift = shift_after_lost_pictures("hevc_main.mp4")?;
    assert!(shift < 0.1, "Pictures are shown up to {shift:.1} frames off");
    Ok(())
}

#[test]
fn a_seek_past_lost_pictures_shows_the_right_ones_again() -> Result<()> {
    for name in ["h264_main.mp4", "hevc_main.mp4"] {
        let intact = pictures(&mut Player::with_factories(&clip(name), software())?)?;
        let mut reel = Reel::read(&clip(name))?;
        // The second group of pictures is lost.
        let keys: Vec<usize> = (0..reel.packets.len()).filter(|&index| reel.packets[index].keyframe).collect();
        for index in keys[1]..keys[2] {
            reel.wipe(index);
        }
        let mut player = reel.play(software())?;
        let _ = player.frame_at(0.9)?;
        for index in [44, 30, 40] {
            let frame = player.frame_at((index as f64 + 0.5) * FRAME)?;
            assert_eq!((frame.pts, hash(&frame)), intact[index], "{name}: picture {index}");
        }
    }
    Ok(())
}

#[test]
fn up_to_23_failures_in_a_row_do_not_end_a_video_and_more_do_not_end_it_silently() -> Result<()> {
    let damaged = |count: usize| -> Result<Player> {
        let mut reel = Reel::read(&clip("h264_main.mp4"))?;
        for index in 12..12 + count {
            reel.wipe(index);
        }
        reel.play(software())
    };
    let shown = pictures(&mut damaged(23)?)?;
    assert!((12..=25).contains(&shown.len()), "{} pictures around the damage", shown.len());
    // One more gives the only decoder up: the playback says why it ends, or goes on behind the
    // damage.
    match pictures(&mut damaged(24)?) {
        Ok(shown) => assert!(shown.len() > 12, "Only {} pictures and no reason", shown.len()),
        Err(error) => {
            let text = format!("{error:#}");
            assert!(text.contains("H.264 decoder fails on this video") && text.contains("No decoder can play this h264 video"), "{text}");
        }
    }
    Ok(())
}

#[test]
fn asking_for_a_damaged_stretch_again_does_not_give_the_decoder_up() -> Result<()> {
    // Twelve damaged packets each time: together far more than 24, but never in a row.
    let mut reel = Reel::read(&clip("h264_main.mp4"))?;
    for index in 12..24 {
        reel.wipe(index);
    }
    let mut player = reel.play(software())?;
    for _ in 0..5 {
        let _ = player.frame_at(0.9)?;
        let shown = player.frame_at(0.1)?.pts;
        assert!(near(shown, 2.0 * FRAME), "{shown}");
    }
    assert!(near(player.frame_at(1.8)?.pts, 43.0 * FRAME));
    Ok(())
}

#[test]
fn a_video_no_decoder_can_play_says_why_every_time() -> Result<()> {
    let mut player = Player::with_factories(&clip("vp9_8.webm"), vec![checked(|_| bail!("first is broken")), checked(|_| bail!("second is broken"))])?;
    let error = format!("{:#}", player.frame_at(0.5).err().context("no decoder")?);
    assert!(error.contains("first is broken") && error.contains("second is broken") && error.contains("vp9"), "{error}");
    // Asking again fails too, without hanging or showing a stale picture.
    assert!(player.frame_at(1.5).is_err());
    assert!(player.next_frame().is_err());
    Ok(())
}

#[test]
fn intact_parts_play_after_the_last_decoder_gave_up_on_a_damaged_one() -> Result<()> {
    let intact = Player::with_factories(&clip("h264_main.mp4"), software())?.frame_at(1.8)?;
    let mut reel = Reel::read(&clip("h264_main.mp4"))?;
    for index in 12..36 {
        reel.wipe(index);
    }
    let mut player = reel.play(software())?;
    // Playing through the damaged second may give the last decoder up or not.
    let _ = pictures(&mut player);
    let frame = player.frame_at(1.8).context("The last half second is intact")?;
    assert_eq!((frame.pts, hash(&frame)), (intact.pts, hash(&intact)));
    Ok(())
}

// The Windows decoders on the processor.

/// An SPS of a progressive Main profile H.264 stream with another cropping rectangle, in
/// units of two pixels: left, right, top, bottom.
fn recropped(sps: &[u8], crop: [u32; 4]) -> Vec<u8> {
    let bits: Vec<bool> = nal::unescape(&sps[1..]).iter().flat_map(|byte| (0..8).rev().map(move |bit| byte >> bit & 1 == 1)).collect();
    assert_eq!(sps[1], 77, "Main profile");
    let mut at = 24;
    let ue = |at: &mut usize| {
        let zeros = bits[*at..].iter().take_while(|bit| !**bit).count();
        let value = bits[*at + zeros..*at + 2 * zeros + 1].iter().fold(0u32, |value, bit| value << 1 | u32::from(*bit)) - 1;
        *at += 2 * zeros + 1;
        value
    };
    ue(&mut at);
    ue(&mut at);
    match ue(&mut at) {
        0 => {
            ue(&mut at);
        }
        kind => assert_eq!(kind, 2, "picture order count type"),
    }
    ue(&mut at);
    at += 1;
    ue(&mut at);
    ue(&mut at);
    assert!(bits[at], "frames only");
    at += 2;
    let mut out = bits[..at].to_vec();
    let cropped = bits[at];
    at += 1;
    if cropped {
        for _ in 0..4 {
            ue(&mut at);
        }
    }
    out.push(true);
    for value in crop {
        let code = value + 1;
        let length = code.ilog2();
        out.extend((0..length).map(|_| false));
        out.extend((0..=length).rev().map(|bit| code >> bit & 1 == 1));
    }
    out.extend(&bits[at..]);
    let mut unit = vec![sps[0]];
    let mut zeros = 0;
    for byte in out.chunks(8).map(|byte| byte.iter().enumerate().fold(0u8, |value, (index, bit)| value | u8::from(*bit) << (7 - index))) {
        if zeros >= 2 && byte <= 3 {
            unit.push(3);
            zeros = 0;
        }
        zeros = if byte == 0 { zeros + 1 } else { 0 };
        unit.push(byte);
    }
    unit
}

/// `h264_main.mp4` shown through another cropping rectangle.
fn cropped_reel(crop: [u32; 4]) -> Result<Reel> {
    let mut reel = Reel::read(&clip("h264_main.mp4"))?;
    let config = nal::avcc(&reel.track.private).context("avcC")?;
    let [sps, pps] = &config.parameter_sets[..] else { bail!("one SPS and one PPS") };
    let sps = recropped(sps, crop);
    let info = nal::h264_sps(&sps).context("SPS")?;
    (reel.track.width, reel.track.height) = (info.width, info.height);
    let mut record = vec![1, sps[1], sps[2], sps[3], 0xFF, 0xE1];
    for (index, unit) in [&sps, pps].into_iter().enumerate() {
        if index == 1 {
            record.push(1);
        }
        record.extend((unit.len() as u16).to_be_bytes());
        record.extend(unit);
    }
    reel.track.private = record;
    Ok(reel)
}

#[cfg(windows)]
#[test]
fn windows_shows_the_same_pictures_as_the_software_decoder() -> Result<()> {
    // The usual cropping: rows padded at the bottom.
    let ours = pictures(&mut cropped_reel([0, 0, 0, 6])?.play(software())?)?;
    let windows = pictures(&mut cropped_reel([0, 0, 0, 6])?.play(vec![Factory::media_foundation()])?)?;
    assert_eq!(ours.len(), 48);
    assert_eq!(windows, ours);
    Ok(())
}

#[cfg(windows)]
#[test]
fn windows_leaves_out_what_the_stream_crops_at_the_left_and_top() -> Result<()> {
    let ours = cropped_reel([2, 0, 2, 4])?.play(software())?.frame_at(0.5)?;
    assert_eq!((ours.width, ours.height), (316, 180));
    let whole = Player::with_factories(&clip("h264_main.mp4"), software())?.frame_at(0.5)?;
    let sample = |frame: &VideoFrame, x: usize, y: usize| frame.planes[0].samples.get(frame.planes[0].offset + y * frame.planes[0].stride + x);
    assert!((0..316).all(|x| sample(&ours, x, 10) == sample(&whole, x + 4, 14)), "The software decoder starts four pixels in");
    let windows = cropped_reel([2, 0, 2, 4])?.play(vec![Factory::media_foundation()])?.frame_at(0.5)?;
    assert_eq!((windows.width, windows.height), (316, 180));
    let off = (0..316).filter(|&x| sample(&windows, x, 10) != sample(&ours, x, 10)).count();
    assert_eq!(off, 0, "pixels of row 10 differ from the cropped picture");
    Ok(())
}

#[cfg(windows)]
#[test]
fn windows_keeps_the_chroma_of_an_odd_last_column() -> Result<()> {
    let mut reel = Reel::read(&clip("h264_main.mp4"))?;
    (reel.track.width, reel.track.height) = (319, 179);
    let frame = reel.play(vec![Factory::media_foundation()])?.frame_at(0.5)?;
    assert_eq!((frame.width, frame.height, frame.format), (319, 179, PixelFormat::Nv12));
    // 160 pairs of Cb and Cr cover 319 columns.
    assert_eq!((frame.planes[1].width, frame.planes[1].height), (320, 90));
    Ok(())
}

/// A stream whose picture grows from 160×120 to 320×240 after half a second, as broadcasts
/// change between programmes.
#[cfg(windows)]
fn growing_reel(dir: &Path) -> Result<Reel> {
    let mut reel: Option<Reel> = None;
    for (index, (width, height)) in [(160, 120), (320, 240)].into_iter().enumerate() {
        let path = dir.join(format!("{width}.mp4"));
        crate::media::write_test_clip(&path, width, height, 24, 12, &[])?;
        let mut part = Reel::read(&path)?;
        let config = nal::avcc(&part.track.private).context("avcC")?;
        for packet in &mut part.packets {
            let mut data = Vec::new();
            if packet.keyframe {
                nal::to_annex_b(config.parameter_sets.iter().map(Vec::as_slice), &mut data);
            }
            nal::to_annex_b(nal::units(&packet.data, config.length_size), &mut data);
            packet.data = data.into();
            packet.pts += index as f64 * 0.5;
        }
        match &mut reel {
            None => {
                part.track.private.clear();
                part.duration = 1.0;
                reel = Some(part);
            }
            Some(reel) => reel.packets.append(&mut part.packets),
        }
    }
    reel.context("two parts")
}

/// The luma near the right edge of the test clip's picture: 200 above, 60 below.
#[cfg(windows)]
fn right_edge(frame: &VideoFrame) -> [u16; 2] {
    let luma = &frame.planes[0];
    [frame.height / 8, frame.height * 7 / 8].map(|y| luma.samples.get(luma.offset + y * luma.stride + frame.width - 8))
}

#[cfg(windows)]
#[test]
fn a_change_of_size_in_the_stream_shows_the_whole_new_picture() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut player = growing_reel(dir.path())?.play(software())?;
    let small = player.frame_at(0.2)?;
    assert_eq!((small.width, small.height), (160, 120));
    let large = player.frame_at(0.8)?;
    assert_eq!((large.width, large.height), (320, 240));
    for frame in [&small, &large] {
        let [above, below] = right_edge(frame);
        assert!(above.abs_diff(200) < 8 && below.abs_diff(60) < 8, "{above} {below}");
    }
    Ok(())
}

#[cfg(windows)]
#[test]
fn windows_shows_the_whole_picture_after_the_stream_grows() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut player = growing_reel(dir.path())?.play(vec![Factory::media_foundation()])?;
    let [above, below] = right_edge(&player.frame_at(0.2)?);
    assert!(above.abs_diff(200) < 8 && below.abs_diff(60) < 8, "before the change: {above} {below}");
    let large = player.frame_at(0.8)?;
    let [above, below] = right_edge(&large);
    assert!(above.abs_diff(200) < 8 && below.abs_diff(60) < 8, "after the change ({}x{}): {above} {below}", large.width, large.height);
    Ok(())
}

// Shape, size and colours on the way to the screen and into files.

const UPRIGHT: [i32; 9] = [0x10000, 0, 0, 0, 0x10000, 0, 0, 0, 0x4000_0000];
/// A quarter turn clockwise, as phones held upright write it.
const TURNED: [i32; 9] = [0, 0x10000, 0, -0x10000, 0, 0, 180 << 16, 0, 0x4000_0000];

/// Where the display matrix of an MP4's first track is.
fn matrix_at(bytes: &[u8]) -> Result<usize> {
    let tkhd = bytes.windows(4).position(|window| window == b"tkhd").context("tkhd")? + 4;
    Ok(tkhd + if bytes[tkhd] == 1 { 52 } else { 40 })
}

fn matrix(path: &Path) -> Result<[i32; 9]> {
    let bytes = std::fs::read(path)?;
    let at = matrix_at(&bytes)?;
    Ok(std::array::from_fn(|index| i32::from_be_bytes(bytes[at + index * 4..at + index * 4 + 4].try_into().expect("four bytes"))))
}

fn turned_clockwise(frame: &crate::media::Frame) -> crate::media::Frame {
    let (width, height) = (frame.height, frame.width);
    let rgba: Vec<u8> = (0..width * height)
        .flat_map(|index| {
            let (x, y) = (index % width, index / width);
            let at = ((frame.height - 1 - x) * frame.width + y) * 4;
            <[u8; 4]>::try_from(&frame.rgba[at..at + 4]).expect("a pixel")
        })
        .collect();
    crate::media::Frame { width, height, rgba: rgba.into() }
}

/// The picture a player that follows the file's display matrix shows. A reader that already
/// turned the picture hands it out upright.
fn as_shown(path: &Path, time: f64) -> Result<crate::media::Frame> {
    let frame = Player::with_factories(path, software())?.rgba_at(time, None)?;
    Ok(if matrix(path)? == TURNED && frame.width > frame.height { turned_clockwise(&frame) } else { frame })
}

#[cfg(windows)]
fn encode_at_its_size(source: &Path, out: &Path) -> Result<()> {
    use crate::media::{Acceleration, VideoOptions};
    let info = crate::media::probe(source)?;
    let mut silence = crate::audio::Mixer::samples(vec![[0.0; 2]; crate::audio::RATE as usize])?;
    let options = VideoOptions { from: 0.0, to: 0.5, width: info.width, height: info.height, fps: 24, bitrate: 2_000_000, acceleration: Acceleration::Off, copy_video: false };
    crate::media::export(out, source, &mut silence, options, |_| Ok(()))
}

/// A copy of a clip that says to show it turned clockwise, as phones write portrait videos.
fn portrait(dir: &Path, name: &str) -> Result<PathBuf> {
    let mut bytes = std::fs::read(clip(name))?;
    let at = matrix_at(&bytes)?;
    for (index, value) in TURNED.iter().enumerate() {
        bytes[at + index * 4..at + index * 4 + 4].copy_from_slice(&value.to_be_bytes());
    }
    let path = dir.join(format!("portrait-{name}"));
    std::fs::write(&path, &bytes)?;
    Ok(path)
}

/// How far two pictures of one shape are apart on average, in steps of 255.
fn distance(a: &crate::media::Frame, b: &crate::media::Frame) -> f64 {
    let points = (0..18 * 18).map(|index| ((index % 18) as f64 / 18.0 + 0.027, (index / 18) as f64 / 18.0 + 0.027));
    let at = |frame: &crate::media::Frame, x: f64, y: f64| ((y * frame.height as f64) as usize * frame.width + (x * frame.width as f64) as usize) * 4;
    points.map(|(x, y)| (0..3).map(|channel| f64::from(a.rgba[at(a, x, y) + channel].abs_diff(b.rgba[at(b, x, y) + channel]))).sum::<f64>() / 3.0).sum::<f64>() / f64::from(18 * 18)
}

#[cfg(windows)]
#[test]
fn every_reader_shows_a_portrait_video_upright_once() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let source = portrait(dir.path(), "h264_main.mp4")?;
    let want = turned_clockwise(&Player::with_factories(&clip("h264_main.mp4"), software())?.rgba_at(0.25, None)?);
    let info = crate::media::probe(&source)?;
    assert_eq!((info.width, info.height), (180, 320));
    for (reader, mut video) in [("app", crate::media::open_video(&source, false)?), ("Windows", crate::media::windows_video(&source)?)] {
        assert_eq!((video.info().width, video.info().height), (180, 320), "{reader}");
        let shown = video.frame(0.25, None)?;
        assert_eq!((shown.width, shown.height), (180, 320), "{reader}");
        assert!(distance(&shown, &want) < 8.0, "{reader}: {:.1} steps off", distance(&shown, &want));
        let planes = video.video_frame(0.25)?;
        assert_eq!((planes.width, planes.height, planes.shown), (180, 320, None), "{reader}");
        let shown = crate::media::Frame { width: 180, height: 320, rgba: convert::to_rgba(&planes, 180, 320).into() };
        assert!(distance(&shown, &want) < 8.0, "{reader}: planes {:.1} steps off", distance(&shown, &want));
    }
    Ok(())
}

#[test]
fn a_matroska_video_with_a_roll_is_shown_upright() -> Result<()> {
    // The colour description makes room for a projection with a roll of a quarter turn.
    let mut bytes = std::fs::read(clip("hevc_pq.mkv"))?;
    let at = bytes.windows(2).position(|window| window == [0x55, 0xB0]).context("no colour description")?;
    let bytes_of_size = bytes[at + 2].leading_zeros() as usize + 1;
    let length = bytes[at + 3..at + 2 + bytes_of_size].iter().fold(usize::from(bytes[at + 2]) & (0xFF >> bytes_of_size), |length, byte| length << 8 | usize::from(*byte));
    let body = at + 2 + bytes_of_size;
    bytes[at..at + 2].copy_from_slice(&[0x76, 0x70]);
    // The length of the roll takes two bytes to fill the place exactly.
    anyhow::ensure!(length == 8, "a description of {length} bytes");
    bytes[body..body + 4].copy_from_slice(&[0x76, 0x75, 0x40, 0x04]);
    bytes[body + 4..body + 8].copy_from_slice(&(-90.0f32).to_be_bytes());
    let dir = tempfile::tempdir()?;
    let source = dir.path().join("rolled.mkv");
    std::fs::write(&source, bytes)?;
    let stored = Player::with_factories(&clip("hevc_pq.mkv"), software())?.frame_at(0.25)?;
    let mut player = Player::with_factories(&source, software())?;
    assert_eq!((player.info().width, player.info().height), (180, 320));
    let frame = player.frame_at(0.25)?;
    assert_eq!((frame.width, frame.height), (180, 320));
    let (Samples::U16(stored), Samples::U16(turned)) = (&stored.planes[0].samples, &frame.planes[0].samples) else { bail!("10-bit pictures expected") };
    // The top left corner goes to the top right one.
    assert_eq!((turned[179], turned[179 + 180 * 319]), (stored[0], stored[319]));
    // Asked again, the picture is not turned again.
    let again = player.frame_at(0.25)?;
    let Samples::U16(again) = &again.planes[0].samples else { bail!("10-bit pictures expected") };
    assert!(Arc::ptr_eq(again, turned));
    // No copy of the picture would take the roll along.
    let stream = crate::media::mux::inspect(&source)?;
    for format in [crate::media::mux::Format::Mp4, crate::media::mux::Format::Matroska] {
        assert!(matches!(stream.start(format, 0.0), Err(crate::media::mux::Refusal::Codec(_))));
    }
    Ok(())
}

#[test]
fn only_an_mp4_copy_of_a_portrait_mp4_keeps_its_picture() -> Result<()> {
    use crate::media::mux::{Format, Refusal, Start};
    let dir = tempfile::tempdir()?;
    let source = portrait(dir.path(), "hevc_main.mp4")?;
    let stream = crate::media::mux::inspect(&source)?;
    assert_eq!(stream.start(Format::Mp4, 0.0), Ok(Start::Beginning));
    assert_eq!(stream.start(Format::Matroska, 0.0), Err(Refusal::Container("HEVC".into(), Format::Mp4)));
    let out = dir.path().join("copy.mp4");
    crate::media::mux::copy(&mut std::fs::File::options().read(true).write(true).create_new(true).open(&out)?, Format::Mp4, &source, Start::Beginning, None, None, false, &|_| Ok(()))?;
    let (mut source, mut copy) = (Player::with_factories(&source, software())?, Player::with_factories(&out, software())?);
    assert_eq!((copy.info().width, copy.info().height), (180, 320));
    assert_eq!(hash(&copy.frame_at(0.25)?), hash(&source.frame_at(0.25)?));
    Ok(())
}

#[test]
fn an_mpeg2_stream_and_its_copy_are_shown_in_the_shape_it_says() -> Result<()> {
    use crate::media::mux::{Format, Start};
    // Every sequence header says that the picture is 4:3.
    let mut bytes = std::fs::read(clip("mpeg2_ts.ts"))?;
    for at in 0..bytes.len() - 8 {
        if bytes[at..at + 4] == [0, 0, 1, 0xB3] {
            bytes[at + 7] = 0x20 | bytes[at + 7] & 0x0F;
        }
    }
    let dir = tempfile::tempdir()?;
    let (source, out) = (dir.path().join("wide.ts"), dir.path().join("wide.mkv"));
    std::fs::write(&source, bytes)?;
    crate::media::mux::copy(&mut std::fs::File::create(&out)?, Format::Matroska, &source, Start::Beginning, None, None, false, &|_| Ok(()))?;
    for path in [&source, &out] {
        let mut player = Player::with_factories(path, software())?;
        assert_eq!((player.info().width, player.info().height), (240, 180), "{path:?}");
        let frame = player.frame_at(0.25)?;
        assert_eq!((frame.width, frame.height, frame.shown), (320, 180, Some((240, 180))), "{path:?}");
        let shown = player.rgba_at(0.25, None)?;
        assert_eq!((shown.width, shown.height), (240, 180), "{path:?}");
    }
    Ok(())
}

/// Exports a portrait phone video with its picture encoded anew and checks how it stands.
#[cfg(windows)]
fn portrait_export_stands_upright(name: &str) -> Result<()> {
    let dir = tempfile::tempdir()?;
    let source = portrait(dir.path(), name)?;
    let want = turned_clockwise(&Player::with_factories(&clip(name), software())?.rgba_at(0.25, None)?);
    let out = dir.path().join("out.mp4");
    encode_at_its_size(&source, &out)?;
    let shown = as_shown(&out, 0.25)?;
    assert!(shown.width < shown.height, "{name}: a portrait video came out {}x{} (matrix kept: {})", shown.width, shown.height, matrix(&out)? != UPRIGHT);
    let far = (0..18 * 32)
        .map(|index| {
            let (x, y) = ((index % 18 * 10 + 5), (index / 18 * 10 + 5));
            let at = |frame: &crate::media::Frame| ((y * frame.height / 320) * frame.width + x * frame.width / 180) * 4;
            (0..3).map(|channel| f64::from(shown.rgba[at(&shown) + channel].abs_diff(want.rgba[at(&want) + channel]))).sum::<f64>() / 3.0
        })
        .sum::<f64>()
        / f64::from(18 * 32);
    assert!(far < 20.0, "{name}: the picture is {far:.1} steps from the upright one");
    Ok(())
}

#[cfg(windows)]
#[test]
fn an_encoded_portrait_hevc_video_stands_upright() -> Result<()> {
    portrait_export_stands_upright("hevc_main.mp4")
}

#[cfg(windows)]
#[test]
fn an_encoded_portrait_h264_video_stands_upright() -> Result<()> {
    portrait_export_stands_upright("h264_main.mp4")
}

#[cfg(windows)]
#[test]
fn an_encoded_portrait_av1_video_stands_upright() -> Result<()> {
    portrait_export_stands_upright("av1_10.mp4")
}

fn plain(width: usize, height: usize, format: PixelFormat, samples: [u8; 3], color: ColorInfo) -> VideoFrame {
    let PixelFormat::Yuv { chroma, .. } = format else { panic!("planar pictures only") };
    let (sx, sy) = chroma.shifts();
    let sizes = [(width, height), (width.div_ceil(1 << sx), height.div_ceil(1 << sy)), (width.div_ceil(1 << sx), height.div_ceil(1 << sy))];
    let planes = sizes.iter().zip(samples).map(|(&(w, h), value)| Plane::packed(Samples::U8(Arc::new(vec![value; w * h])), w, h)).collect();
    VideoFrame { width, height, format, planes, pts: 0.0, duration: FRAME, color, shown: None }
}

const YUV420: PixelFormat = PixelFormat::Yuv { chroma: Chroma::C420, bits: 8 };
const YUV444: PixelFormat = PixelFormat::Yuv { chroma: Chroma::C444, bits: 8 };

#[test]
fn a_cropped_720p_film_without_tags_has_hd_colours() {
    let green = [150, 60, 40];
    let untagged = convert::to_rgba(&plain(1280, 536, YUV420, green, ColorInfo::default()), 16, 8);
    let tagged = |matrix| convert::to_rgba(&plain(1280, 536, YUV420, green, ColorInfo::from_codes(2, 2, matrix, None)), 16, 8);
    assert_ne!(tagged(1)[..3], tagged(6)[..3], "The two matrices differ on this colour");
    assert_eq!(untagged[..3], tagged(1)[..3], "BT.601 gives {:?}", &tagged(6)[..3]);
}

#[test]
fn ycgco_pictures_are_decoded_with_their_own_matrix() {
    // Full range Y = 128, Cg = +64, Co = 0: green rises by Cg, red and blue fall by it.
    let color = ColorInfo::from_codes(1, 1, 8, Some(true));
    assert_eq!(color.matrix, Matrix::YCgCo);
    let mut gpu = Offscreen::headless().map(|(gpu, _)| gpu);
    // With Co raised as well, red and blue part.
    for (samples, want) in [([128, 192, 128], [64u8, 192, 64]), ([128, 160, 168], [136, 160, 56])] {
        let frame = plain(16, 16, YUV444, samples, color);
        let cpu = convert::to_rgba(&frame, 16, 16);
        let card = gpu.as_mut().map(|gpu| gpu.to_rgba(&frame, 16, 16).expect("a picture"));
        for shown in [Some(cpu), card].into_iter().flatten() {
            assert!(shown[..3].iter().zip(want).all(|(value, want)| value.abs_diff(want) <= 1), "{:?} instead of {want:?}", &shown[..3]);
        }
    }
}

#[test]
fn a_picture_larger_than_the_card_takes_does_not_crash() {
    let Some((mut gpu, _)) = Offscreen::headless() else { return };
    // Just past 8192, the limit this device and the window's are asked for.
    let frame = plain(8200, 16, YUV420, [128, 128, 128], ColorInfo::from_codes(1, 1, 1, Some(true)));
    // Shown smaller or not at all: either is fine.
    let drawn = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| gpu.to_rgba(&frame, 820, 2)));
    match drawn {
        Ok(None) => {}
        Ok(Some(pixels)) => assert!(pixels[0].abs_diff(128) <= 1, "{:?}", &pixels[..4]),
        Err(panic) => panic!("Showing it panicked: {}", crate::recovery::panic_message(panic.as_ref()).lines().take(4).collect::<Vec<_>>().join(" ")),
    }
}

#[test]
fn pictures_of_changing_size_and_format_replace_each_other_on_the_card() {
    let Some((mut gpu, _)) = Offscreen::headless() else { return };
    gpu.dither = Some(false);
    let bt709 = ColorInfo::from_codes(1, 1, 1, Some(false));
    for (width, height, format, samples) in [
        (64, 36, YUV420, [81, 90, 240]),
        (128, 72, YUV420, [145, 54, 34]),
        (128, 72, YUV444, [41, 240, 110]),
        (31, 17, YUV420, [200, 100, 150]),
        (64, 36, YUV420, [81, 90, 240]),
    ] {
        let frame = plain(width, height, format, samples, bt709);
        let cpu = convert::to_rgba(&frame, 40, 20);
        let shown = gpu.to_rgba(&frame, 40, 20).expect("a picture");
        let worst = cpu.iter().zip(&shown).map(|(a, b)| a.abs_diff(*b)).max();
        assert!(worst <= Some(1), "{width}x{height} {format:?}: {worst:?} off");
    }
}

#[test]
fn an_rgb_picture_followed_by_a_ycbcr_one_of_the_same_size_shows_right() {
    let Some((mut gpu, _)) = Offscreen::headless() else { return };
    gpu.dither = Some(false);
    let rgb = plain(64, 36, YUV444, [200, 40, 90], ColorInfo::from_codes(1, 13, 0, Some(true)));
    let ycbcr = plain(64, 36, YUV444, [81, 90, 240], ColorInfo::from_codes(1, 1, 1, Some(false)));
    for (name, frame) in [("RGB", &rgb), ("YCbCr", &ycbcr)] {
        let cpu = convert::to_rgba(frame, 64, 36);
        let shown = gpu.to_rgba(frame, 64, 36).expect("a picture");
        assert!(cpu[..3].iter().zip(&shown[..3]).all(|(a, b)| a.abs_diff(*b) <= 1), "{name}: {:?} instead of {:?}", &shown[..3], &cpu[..3]);
    }
}

/// Cancels exports that use the graphics card's encoder, two at a time. About one in a thousand
/// closed the program inside NVIDIA's encoder: run it until it does.
#[cfg(windows)]
#[test]
#[ignore = "takes minutes and needs an NVIDIA card"]
fn a_cancelled_export_does_not_close_the_app() -> Result<()> {
    use crate::media::{Acceleration, VideoOptions};
    let dir = tempfile::tempdir()?;
    for round in 0..2000 {
        std::thread::scope(|scope| {
            for job in 0..2 {
                let out = dir.path().join(format!("{job}.mp4"));
                scope.spawn(move || {
                    let mut silence = crate::audio::Mixer::samples(vec![[0.0; 2]; crate::audio::RATE as usize]).expect("silence");
                    let options = VideoOptions { from: 0.0, to: 0.5, width: 1280, height: 720, fps: 24, bitrate: 2_000_000, acceleration: Acceleration::Auto, copy_video: false };
                    let (calls, stop) = (std::cell::Cell::new(0), 1 + (round + job) % 8);
                    let cancelled = crate::media::export(&out, &clip("h264_main.mp4"), &mut silence, options, |_| {
                        calls.set(calls.get() + 1);
                        anyhow::ensure!(calls.get() < stop, "cancelled");
                        Ok(())
                    });
                    assert!(cancelled.is_err());
                });
            }
        });
        println!("round {round}");
    }
    Ok(())
}

/// An upright 4K picture is encoded at its full size, by the graphics card and by the processor.
#[cfg(windows)]
#[test]
fn an_upright_4k_picture_is_encoded_whole() -> Result<()> {
    use crate::media::{Acceleration, VideoOptions};
    let dir = tempfile::tempdir()?;
    for acceleration in [Acceleration::Off, Acceleration::Auto] {
        let out = dir.path().join("upright.mp4");
        let mut silence = crate::audio::Mixer::samples(vec![[0.0; 2]; crate::audio::RATE as usize])?;
        let options = VideoOptions { from: 0.0, to: 0.25, width: 2160, height: 3840, fps: 24, bitrate: 20_000_000, acceleration, copy_video: false };
        crate::media::export(&out, &clip("h264_main.mp4"), &mut silence, options, |_| Ok(()))?;
        let info = crate::media::probe(&out)?;
        assert_eq!((info.width, info.height), (2160, 3840), "{acceleration:?}");
        let frame = crate::media::open_video(&out, false)?.frame(0.1, None)?;
        assert_eq!((frame.width, frame.height), (2160, 3840), "{acceleration:?}");
    }
    Ok(())
}
