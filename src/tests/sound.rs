//! Scenario tests: how sound reaches the mix from recordings, rooms and damaged media.
use crate::archive::Store;
use crate::audio::{self, RATE};
use crate::editor::{PresetOp, SceneOp};
use crate::free::{self, FreeOp};
use crate::media::Pick;
use crate::media::audio::decode_native;
use crate::media::demux;
use crate::model::{Chain, Effect, EffectKind, FreeTrack, Line, Scene, SceneKind, Take};
use crate::room::{Edit, Error, Guest, Host, State};
use anyhow::{Context, Result, ensure};
use std::path::{Path, PathBuf};

fn media_file(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/media").join(name)
}

/// `seconds` of near silence as a mono 16-bit WAV at `rate`, as a microphone records it.
fn recording(store: &Store, rate: u32, seconds: u32) -> Result<String> {
    let (name, mut temp) = store.allocate("wav", true)?;
    let data = seconds * rate * 2;
    let mut bytes = b"RIFF".to_vec();
    bytes.extend((36 + data).to_le_bytes());
    bytes.extend(b"WAVEfmt ");
    bytes.extend(16u32.to_le_bytes());
    bytes.extend([1u16, 1].iter().flat_map(|field| field.to_le_bytes()));
    bytes.extend([rate, rate * 2].iter().flat_map(|field| field.to_le_bytes()));
    bytes.extend([2u16, 16].iter().flat_map(|field| field.to_le_bytes()));
    bytes.extend(b"data");
    bytes.extend(data.to_le_bytes());
    bytes.resize(bytes.len() + data as usize, 0);
    std::io::Write::write_all(&mut temp, &bytes)?;
    store.commit(&name, temp)?;
    Ok(name)
}

/// A room of Hal's with Bob in it, his store and the folder of both.
fn room(scene: Scene) -> Result<(Host, Guest, Store, tempfile::TempDir)> {
    let directory = tempfile::tempdir()?;
    let host = Host::start(0, "Hal".into(), scene, Store::new(directory.path().join("host"))?)?;
    let bob = Guest::join(&host.invite("127.0.0.1"), &host.code, "Bob")?;
    let store = Store::new(directory.path().join("bob"))?;
    Ok((host, bob, store, directory))
}

fn dub_scene() -> Scene {
    let mut scene = Scene::new("Room".into());
    scene.roles = vec!["Hero".into()];
    scene.lines.push(Line { id: 1, character: "Hero".into(), start: 1.0, end: 150.0, ..Line::default() });
    scene
}

fn free_scene() -> Scene {
    let mut scene = Scene::with_kind("Free".into(), SceneKind::Free);
    scene.tracks = vec![FreeTrack::new("a".into(), "A".into())];
    scene
}

// ----- Recordings in a room ---------------------------------------------------------------

#[test]
fn a_take_of_the_longest_length_at_48_khz_reaches_the_host() -> Result<()> {
    let (host, bob, store, _directory) = room(dub_scene())?;
    bob.edit(Edit::ClaimRole { role: "Hero".into(), release: false })?;
    let take = Take { asset: Some(recording(&store, RATE, 215)?), audio_start: Some(1.0), ..Take::default() };
    bob.upload(&store, 1, None, take)?;
    assert_eq!(host.snapshot().scene.lines[0].take.duration, Some(215.0));
    Ok(())
}

#[test]
fn the_host_refuses_a_line_take_too_long_for_the_mix() -> Result<()> {
    let (host, bob, store, _directory) = room(dub_scene())?;
    bob.edit(Edit::ClaimRole { role: "Hero".into(), release: false })?;
    let take = Take { asset: Some(recording(&store, 8_000, 700)?), audio_start: Some(1.0), ..Take::default() };
    let refused = bob.upload(&store, 1, None, take).err().context("The host took a take of 700 seconds")?;
    // The host's answer, whatever its reason, and not a broken connection.
    assert!(Error::find(&refused).is_some(), "{refused:#}");
    assert!(host.snapshot().scene.lines[0].take.asset.is_none());
    Ok(())
}

// ----- Voices -----------------------------------------------------------------------------

#[test]
fn deleting_a_preset_leaves_the_free_tracks_that_use_it_their_sound() -> Result<()> {
    let mut state = State::new("Ann".into(), free_scene(), Vec::new());
    let mut edit = |edit: Edit| state.edit("Ann", edit, true).map(|_| state.scene().clone());
    let effects = vec![Effect { id: "robot".into(), ..Effect::new(EffectKind::Robot) }];
    let preset = PresetOp::Create { id: "bot".into(), name: "Bot".into(), icon: None, effects, pitch: Some(3.0), created_by: "Ann".into() };
    edit(Edit::Scene(SceneOp::Preset(preset)))?;
    let voice = Chain { voice_preset_id: Some("bot".into()), use_preset_pitch: true, preset_modified: Some(false), ..Chain::default() };
    let before = edit(Edit::Free(FreeOp::TrackVoice { track: "a".into(), voice }))?;
    let sound = |scene: &Scene| {
        let (pitch, effects) = free::track_voice(scene, &scene.tracks[0]);
        (pitch, effects.iter().map(|effect| effect.kind).collect::<Vec<_>>())
    };
    assert_eq!(sound(&before), (3.0, vec![EffectKind::Robot]));
    let after = edit(Edit::Scene(SceneOp::Preset(PresetOp::Delete { id: "bot".into() })))?;
    assert!(after.voice_presets.is_empty() && after.tracks[0].voice.voice_preset_id.is_none());
    assert_eq!(sound(&after), sound(&before));
    Ok(())
}

// ----- Damaged media ----------------------------------------------------------------------

/// Offset of the audio stream's header fields in an AVI file.
fn audio_header(avi: &[u8]) -> Result<usize> {
    avi.windows(12).position(|window| &window[..4] == b"strh" && &window[8..] == b"auds").map(|at| at + 8).context("The audio stream header")
}

#[test]
fn a_broken_first_time_does_not_become_hours_of_silence() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("late.avi");
    let mut avi = std::fs::read(media_file("pcm.avi"))?;
    let header = audio_header(&avi)?;
    let field = |at: usize| u32::from_le_bytes(avi[header + at..header + at + 4].try_into().expect("four bytes"));
    // dwScale, dwRate and dwStart of AVISTREAMHEADER; the clip lasts a second and a half.
    let start = (f64::from(field(24)) / f64::from(field(20)) * 100.0 * 3_600.0) as u32;
    avi[header + 28..header + 32].copy_from_slice(&start.to_le_bytes());
    std::fs::write(&path, avi)?;
    let mut silence = 0u32;
    let mut sound = false;
    let decoded = decode_native(&path, Pick::First, &mut |rate, [left, right]| {
        sound |= left != 0.0 || right != 0.0;
        silence += u32::from(!sound);
        ensure!(silence < 60 * rate, "Only silence for a minute");
        Ok(())
    });
    // Either the file is refused or its sound comes at once.
    assert!(!decoded.is_err_and(|error| error.to_string().contains("Only silence")), "{silence} silent frames");
    Ok(())
}

#[test]
fn media_with_an_impossible_sample_rate_is_refused() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let store = Store::new(dir.path().join("store"))?;
    let wav = std::fs::read(store.path(&recording(&store, 8_000, 1)?)?)?;
    let avi = std::fs::read(media_file("pcm.avi"))?;
    // nSamplesPerSec of the WAVEFORMATEX after the stream header.
    let format = audio_header(&avi)? + avi[audio_header(&avi)?..].windows(4).position(|window| window == b"strf").context("The audio format")? + 12;
    let mut accepted = Vec::new();
    // Far from any real rate, yet cheap enough to resample.
    for rate in [10u32, 10_000_000] {
        for (name, bytes, at) in [("rate.wav", &wav, 24), ("rate.avi", &avi, format)] {
            let mut bytes = bytes.clone();
            bytes[at..at + 4].copy_from_slice(&rate.to_le_bytes());
            let path = dir.path().join(name);
            std::fs::write(&path, bytes)?;
            let mut frames = 0u32;
            let decoded = audio::decode(&path, |_| {
                frames += 1;
                ensure!(frames < 50_000, "Decoded");
                Ok(())
            });
            if frames > 0 || decoded.is_ok() {
                accepted.push(format!("{name} at {rate} Hz"));
            }
        }
    }
    assert!(accepted.is_empty(), "{accepted:?}");
    Ok(())
}

/// `clip` with every presentation and decoding time `seconds` later.
fn later(clip: &[u8], seconds: u64) -> Vec<u8> {
    let mut out = clip.to_vec();
    for packet in out.chunks_exact_mut(188).filter(|packet| packet[0] == 0x47 && packet[1] & 0x40 != 0 && packet[3] & 0x10 != 0) {
        let pes = if packet[3] & 0x20 != 0 { 5 + usize::from(packet[4]) } else { 4 };
        if pes + 19 > 188 || packet[pes..pes + 3] != [0, 0, 1] || packet[pes + 3] < 0xBD {
            continue;
        }
        for field in 0..usize::from(packet[pes + 7] >> 6).saturating_sub(1) {
            let at = pes + 9 + field * 5;
            let b: Vec<u64> = packet[at..at + 5].iter().map(|b| u64::from(*b)).collect();
            let time = ((b[0] >> 1 & 7) << 30 | b[1] << 22 | (b[2] >> 1) << 15 | b[3] << 7 | b[4] >> 1) + seconds * 90_000;
            packet[at] = (b[0] & 0xF0) as u8 | (time >> 30 & 7) as u8 * 2 | 1;
            packet[at + 1] = (time >> 22) as u8;
            packet[at + 2] = (time >> 15 & 0x7F) as u8 * 2 | 1;
            packet[at + 3] = (time >> 7) as u8;
            packet[at + 4] = (time & 0x7F) as u8 * 2 | 1;
        }
    }
    out
}

#[test]
fn a_recording_with_a_long_hole_keeps_the_time_of_the_sound_after_it() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let clip = std::fs::read(media_file("ac3.ts"))?;
    let seconds = |bytes: &[u8]| -> Result<f64> {
        let path = dir.path().join("hole.ts");
        std::fs::write(&path, bytes)?;
        native_length(&path)
    };
    let alone = seconds(&clip)?;
    for hole in [20, 40] {
        let whole = seconds(&[&clip[..], &vec![0; 188 * 20_000], &later(&clip, hole)].concat())?;
        assert!((whole - alone - hole as f64).abs() < 0.1, "The sound after {hole} s ends at {whole:.2} s instead of {:.2} s", alone + hole as f64);
    }
    Ok(())
}

/// AVI has no packet times: the damaged bytes themselves say how long the hole lasts.
#[test]
fn a_damaged_stretch_of_an_avi_keeps_the_time_of_the_sound_after_it() -> Result<()> {
    let dir = tempfile::tempdir()?;
    for name in ["ac3.avi", "mp3.avi"] {
        let mut bytes = std::fs::read(media_file(name))?;
        let mut demuxer = demux::open(&media_file(name))?;
        let sound = demuxer.tracks().iter().find(|track| track.kind == demux::TrackKind::Audio).context("no sound")?.index;
        demuxer.select(&[sound]);
        let mut packets = Vec::new();
        while let Some(packet) = demuxer.read()? {
            packets.push(packet.data);
        }
        let whole = native_length(&media_file(name))?;
        // The second quarter of the sound is zeros; the index still lists its chunks.
        for data in &packets[packets.len() / 4..packets.len() / 2] {
            let at = bytes.windows(data.len()).position(|window| window == &data[..]).context("no such chunk")?;
            bytes[at..at + data.len()].fill(0);
        }
        let path = dir.path().join(name);
        std::fs::write(&path, &bytes)?;
        let damaged = native_length(&path)?;
        assert!((damaged - whole).abs() < 0.03, "{name}: {damaged:.3} s instead of {whole:.3} s");
    }
    Ok(())
}

/// How many seconds of sound the in-app decoders give for a file.
fn native_length(path: &Path) -> Result<f64> {
    let (mut frames, mut at) = (0u32, 1);
    decode_native(path, Pick::First, &mut |rate, _| {
        (frames, at) = (frames + 1, rate);
        Ok(())
    })?;
    Ok(f64::from(frames) / f64::from(at))
}
