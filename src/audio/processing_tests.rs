//! What takes and clips are refused for, what is processed again after an edit, how a long
//! decode is cancelled, and the stretched preview.
use super::*;
use crate::model::{Chain, Effect, EffectKind, NoiseSetting, SceneKind};

/// A mono 16-bit recording at 48 kHz in `store`.
fn recorded(store: &Store, samples: &[f32]) -> Result<String> {
    let (name, mut temp) = store.allocate("wav", true)?;
    crate::soundcheck::write_wav(temp.path(), samples, RATE)?;
    temp.as_file_mut().sync_all()?;
    store.commit(&name, temp)?;
    Ok(name)
}

/// `seconds` of silence as a mono 16-bit WAV at 48 kHz.
fn silence(store: &Store, seconds: u32) -> Result<String> {
    let (name, mut temp) = store.allocate("wav", true)?;
    let mut writer = hound::WavWriter::new(
        &mut temp,
        hound::WavSpec { channels: 1, sample_rate: RATE, bits_per_sample: 16, sample_format: hound::SampleFormat::Int },
    )?;
    writer.write_sample(0i16)?;
    writer.finalize()?;
    // Only the sizes in the header and of the file say how long it lasts.
    let data = seconds * RATE * 2;
    let file = temp.as_file_mut();
    file.set_len(44 + u64::from(data))?;
    file.seek(SeekFrom::Start(4))?;
    file.write_all(&(36 + data).to_le_bytes())?;
    file.seek(SeekFrom::Start(40))?;
    file.write_all(&data.to_le_bytes())?;
    store.commit(&name, temp)?;
    Ok(name)
}

fn tone(hz: f32, frames: usize) -> Vec<f32> {
    (0..frames).map(|index| (index as f32 * hz * std::f32::consts::TAU / RATE as f32).sin() * 0.5).collect()
}

fn dub_scene(take: Take) -> Scene {
    let mut scene = Scene::new("Takes".into());
    scene.roles.push("Hero".into());
    scene.lines.push(Line { id: 1, character: "Hero".into(), start: 1.0, end: 2.0, take, ..Line::default() });
    scene
}

/// A Free scene with one track and one clip of `asset`.
fn free_scene(asset: &str, seconds: f64) -> Scene {
    let mut scene = Scene::with_kind("Free".into(), SceneKind::Free);
    scene.tracks = vec![FreeTrack::new("a".into(), "A".into())];
    scene.clips = vec![crate::free::recorded_clip("a", asset.into(), seconds, 0.0, "Ann", None, None)];
    scene
}

fn failure<T>(result: Result<T>) -> String {
    format!("{:#}", result.err().expect("refused"))
}

#[test]
fn a_take_longer_than_ten_minutes_stops_the_mix_with_its_reason() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let store = Store::new(dir.path().to_owned())?;
    let scene = dub_scene(Take { asset: Some(silence(&store, 601)?), ..Take::default() });
    assert_eq!(failure(Mixer::prepare(&scene, &store, None, None)), "Individual take exceeds ten minutes");
    Ok(())
}

#[test]
fn a_free_recording_longer_than_eleven_minutes_stops_the_mix_with_its_reason() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let store = Store::new(dir.path().to_owned())?;
    let scene = free_scene(&silence(&store, 661)?, 600.0);
    assert_eq!(failure(Mixer::prepare(&scene, &store, None, None)), "A recording exceeds the length limit");
    Ok(())
}

#[test]
fn a_trim_past_the_end_and_a_clip_outside_its_recording_are_refused() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let store = Store::new(dir.path().to_owned())?;
    let asset = recorded(&store, &tone(440.0, 4_800))?;
    let trimmed = |from: f64, to: f64| dub_scene(Take { asset: Some(asset.clone()), trim_start: Some(from), trim_end: Some(to), ..Take::default() });
    assert_eq!(failure(Mixer::prepare(&trimmed(5.0, 6.0), &store, None, None)), "Take audio is empty");
    // A trim that only ends past the recording plays what there is.
    assert_eq!(Mixer::prepare(&trimmed(0.05, 6.0), &store, None, None)?.sources[0].frames, 2_400);
    let mut free = free_scene(&asset, 0.1);
    free.clips[0].source_out = 5.0;
    assert_eq!(Mixer::prepare(&free, &store, None, None)?.sources[0].frames, 4_800);
    free.clips[0].source_in = 4.0;
    assert_eq!(failure(Mixer::prepare(&free, &store, None, None)), "The clip lies outside its recording");
    Ok(())
}

#[test]
fn free_clips_are_processed_again_only_when_their_sound_changes() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let store = Store::new(dir.path().to_owned())?;
    let base = free_scene(&recorded(&store, &tone(440.0, 48_000))?, 1.0);
    let key = |scene: &Scene| {
        let clip = &scene.clips[0];
        clip_key(scene, &store, clip, &scene.tracks[0], scene.mix.normalize_voices, crate::free::edge_fades(scene, clip)).expect("key")
    };
    let plain = key(&base);
    let changed = |edit: fn(&mut Scene)| {
        let mut scene = base.clone();
        edit(&mut scene);
        key(&scene)
    };
    // Applied while mixing, or somebody else's.
    let reused: [(&str, fn(&mut Scene)); 9] = [
        ("gain", |scene| scene.clips[0].gain = 2.0),
        ("position", |scene| scene.clips[0].start = 7.5),
        ("track volume", |scene| scene.tracks[0].volume = 0.3),
        ("track pan", |scene| scene.tracks[0].pan = -1.0),
        ("track name", |scene| scene.tracks[0].name = "Renamed".into()),
        ("another clip of the recording", |scene| scene.clips[0].id = "copy".into()),
        ("a disabled effect", |scene| scene.tracks[0].voice.effects = vec![Effect { enabled: false, ..Effect::new(EffectKind::Cave) }]),
        ("noise reduction of another recorder", |scene| {
            scene.noise_reduction.actors.insert("Bob".into(), NoiseSetting { enabled: true, strength: 0.8 });
        }),
        ("noise reduction turned off", |scene| {
            scene.noise_reduction.actors.insert("Ann".into(), NoiseSetting { enabled: false, strength: 0.8 });
        }),
    ];
    for (name, edit) in reused {
        assert_eq!(changed(edit), plain, "{name} needs no processing");
    }
    let processed: [(&str, fn(&mut Scene)); 9] = [
        ("start of the source", |scene| scene.clips[0].source_in = 0.25),
        ("end of the source", |scene| scene.clips[0].source_out = 0.75),
        ("fade in", |scene| scene.clips[0].fade_in = 0.1),
        ("fade out", |scene| scene.clips[0].fade_out = 0.1),
        ("track pitch", |scene| scene.tracks[0].voice = Chain { pitch: 3.0, ..Chain::default() }),
        ("track effect", |scene| scene.tracks[0].voice.effects = vec![Effect { id: "fx".into(), ..Effect::new(EffectKind::Echo) }]),
        ("effect amount", |scene| scene.tracks[0].voice.effects = vec![Effect { id: "fx".into(), amount: 0.5, ..Effect::new(EffectKind::Echo) }]),
        ("noise reduction of the recorder", |scene| {
            scene.noise_reduction.actors.insert("Ann".into(), NoiseSetting { enabled: true, strength: 0.8 });
        }),
        ("voice leveling", |scene| scene.mix.normalize_voices = true),
    ];
    let mut keys = std::collections::BTreeSet::from([plain]);
    for (name, edit) in processed {
        assert!(keys.insert(changed(edit)), "{name} must be processed");
    }
    Ok(())
}

#[test]
fn cold_mix_processes_each_distinct_clip_once_even_with_many_copies() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let store = Store::new(dir.path().to_owned())?;
    let mut scene = free_scene(&recorded(&store, &tone(440.0, 24_000))?, 0.5);
    for i in 1..64 {
        scene.clips.push(Clip {
            id: format!("copy{i}"), start: i as f64, gain: 0.5,
            fade_in: if i % 2 == 0 { 0.0 } else { 0.1 },
            ..scene.clips[0].clone()
        });
    }
    let mut mixer = Mixer::prepare(&scene, &store, None, None)?;
    assert_eq!(mixer.sources.len(), 64);
    assert!(!Arc::ptr_eq(&mixer.sources[0].file, &mixer.sources[1].file));
    for (i, source) in mixer.sources.iter().enumerate() {
        assert!(Arc::ptr_eq(&source.file, &mixer.sources[i % 2].file), "duplicate temporary file for clip {i}");
    }
    let mut a = [[0.0; 2]; 128];
    let mut b = a;
    mixer.render(1_000, &mut a)?;
    mixer.render(62 * u64::from(RATE) + 1_000, &mut b)?;
    assert!(a.iter().any(|sample| sample[0] != 0.0));
    assert_eq!(a.map(|frame| frame.map(|v| v * 0.5)), b);
    Ok(())
}

#[test]
fn copies_and_gains_of_a_free_clip_share_one_processed_sound() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let store = Store::new(dir.path().to_owned())?;
    let mut scene = free_scene(&recorded(&store, &tone(440.0, 24_000))?, 0.5);
    let cache = MixCache::default();
    let kept = |scene: &Scene| -> Result<usize> {
        Mixer::prepare_cached(scene, &store, None, None, &cache)?;
        Ok(cache.state().entries.len())
    };
    // The prepared recording and the clip cut from it.
    assert_eq!(kept(&scene)?, 2);
    let copy = Clip { id: "copy".into(), start: 3.0, gain: 0.5, ..scene.clips[0].clone() };
    scene.clips.push(copy);
    assert_eq!(kept(&scene)?, 2);
    // Another fade cuts a new clip from the same prepared recording.
    scene.clips[1].fade_in = 0.1;
    assert_eq!(kept(&scene)?, 3);
    // Noise reduction prepares the recording again, and both clips from it.
    scene.noise_reduction.actors.insert("Ann".into(), NoiseSetting { enabled: true, strength: 0.5 });
    assert_eq!(kept(&scene)?, 6);
    Ok(())
}

#[test]
fn a_decode_stops_soon_after_it_is_cancelled() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let store = Store::new(dir.path().to_owned())?;
    let path = store.path(&silence(&store, 60)?)?;
    let cancel = AtomicBool::new(false);
    let mut guard = decode_guard(&cancel);
    let mut frames = 0u32;
    let stopped = decode(&path, |_| {
        guard()?;
        frames += 1;
        if frames == 100_000 {
            cancel.store(true, Ordering::Relaxed);
        }
        Ok(())
    });
    assert_eq!(failure(stopped), PREPARATION_CANCELED);
    assert!((100_000..=104_096).contains(&frames), "stopped after {frames} frames");
    // The cancelled decode of a whole track is not kept; the next one is.
    let cache = MixCache::default();
    assert_eq!(failure(cache.source(&path, &cancel)), PREPARATION_CANCELED);
    assert!(cache.state().entries.is_empty());
    let (_, cached) = cache.source(&path, &AtomicBool::new(false))?;
    assert_eq!(cached.frames, 60 * u64::from(RATE));
    assert_eq!(cache.state().entries.len(), 1);
    Ok(())
}

/// Stretches `input` as the device feed does, `block` frames at a time.
fn stretched(input: &[Stereo], speed: f64, block: usize) -> Vec<Stereo> {
    let mut wsola = Wsola::new(speed);
    let mut position = 0;
    let mut out = Vec::new();
    loop {
        while wsola.needs() > 0 && position < input.len() {
            let end = (position + block).min(input.len());
            wsola.input.extend_from_slice(&input[position..end]);
            position = end;
        }
        match wsola.hop(position >= input.len()) {
            Some(hop) => out.extend(hop),
            None => return out,
        }
    }
}

#[test]
fn stretched_playback_keeps_the_pitch_and_lasts_as_long_as_its_speed_says() {
    let input: Vec<Stereo> = tone(440.0, 2 * RATE as usize).into_iter().map(|sample| [sample, sample * 0.5]).collect();
    for speed in [0.25, 0.5, 0.75, 1.25, 1.5, 2.0, 3.0, 4.0] {
        let out = stretched(&input, speed, BLOCK);
        let expected = input.len() as f64 / speed;
        assert!((out.len() as f64 - expected).abs() <= 2.0 * WSOLA_HOP as f64, "{speed}x lasts {} of {expected}", out.len());
        // The steady middle, without the first and the last window.
        let steady = &out[WSOLA_FRAME..out.len() - 2 * WSOLA_FRAME];
        let crossings = steady.windows(2).filter(|pair| pair[0][0] < 0.0 && pair[1][0] >= 0.0).count();
        let pitch = crossings as f64 * f64::from(RATE) / steady.len() as f64;
        assert!((pitch - 440.0).abs() < 440.0 * 0.01 + f64::from(RATE) / steady.len() as f64, "{speed}x plays {pitch:.1} Hz");
        let level = (steady.iter().map(|frame| f64::from(frame[0]).powi(2)).sum::<f64>() / steady.len() as f64).sqrt();
        assert!((level - 0.5 / 2f64.sqrt()).abs() < 0.02, "{speed}x level {level:.3}");
        assert!(steady.iter().all(|[left, right]| (left * 0.5 - right).abs() < 1e-6), "{speed}x keeps the channels in step");
    }
}

#[test]
fn stretched_playback_does_not_depend_on_how_its_input_arrives() {
    let input: Vec<Stereo> = tone(330.0, 40_000).into_iter().enumerate().map(|(index, sample)| [sample * (index as f32 / 40_000.0), sample]).collect();
    for speed in [0.5, 1.5, 4.0] {
        let whole = stretched(&input, speed, input.len());
        for block in [480, BLOCK] {
            assert!(stretched(&input, speed, block) == whole, "{speed}x in blocks of {block}");
        }
    }
}

#[test]
fn stretched_playback_ends_with_the_sound_and_not_with_an_echo_of_it() {
    // Speech up to the middle, then silence until the end.
    let mut input: Vec<Stereo> = tone(300.0, 24_000).into_iter().map(|sample| [sample; 2]).collect();
    input.resize(48_000, [0.0; 2]);
    for speed in [0.5, 2.0] {
        let out = stretched(&input, speed, BLOCK);
        let last = out.iter().rposition(|frame| frame[0].abs() > 0.01).expect("sound") as f64;
        let expected = 24_000.0 / speed;
        assert!((last - expected).abs() <= WSOLA_FRAME as f64 + WSOLA_SEEK as f64 / speed, "{speed}x: sound until {last} of {expected}");
    }
    assert!(stretched(&[], 1.5, BLOCK).is_empty());
}
