//! Drive the actual export jobs, replacing only the native save dialog.
//! The two participants never share a media directory.
use super::*;
use crate::audio::RATE;
use std::io::{Cursor, Read};

fn tone(store: &Store, hz: f32) -> Result<String> {
    let (asset, mut temp) = store.allocate("wav", true)?;
    let mut out = hound::WavWriter::new(
        temp.as_file_mut(),
        hound::WavSpec {
            channels: 1,
            sample_rate: RATE,
            bits_per_sample: 16,
            sample_format: hound::SampleFormat::Int,
        },
    )?;
    for i in 0..RATE * 3 / 10 {
        let phase = i as f32 * std::f32::consts::TAU * hz / RATE as f32;
        out.write_sample((phase.sin() * 12000.0) as i16)?;
    }
    out.finalize()?;
    store.commit(&asset, temp)?;
    Ok(asset)
}

fn participant(root: &Path, name: &str) -> Result<Studio> {
    let dir = root.join(name);
    fs::create_dir_all(&dir)?;
    fs::write(
        dir.join("settings.json"),
        serde_json::to_vec(&serde_json::json!({"name":name,"check_updates":false}))?,
    )?;
    let mut app = Studio::new_at(Context::default(), "test".into(), None, dir)?;
    app.launching = false;
    app.prefs.acceleration = Acceleration::Off;
    Ok(app)
}

fn room(root: &Path, kind: SceneKind, video: bool, blind: bool) -> Result<[Studio; 2]> {
    let mut a = participant(root, "Alice")?;
    let mut b = participant(root, "Bob")?;
    let mut scene = Scene::with_kind("Экспорт".into(), kind);
    scene.blind_mode = blind;
    if video {
        let work = root.join("work.mp4");
        let original = root.join("original-source.mp4");
        media::write_test_clip(&work, 512, 288, 24, 48, &[])?;
        // The original can include frames lost at the end of a proxy conversion.
        media::write_test_clip(&original, 640, 360, 24, 52, &[])?;
        scene.media.video = Some(a.store.add(&work, false)?);
        scene.media.video_has_audio = Some(false);
        scene.media.original_video = Some(a.store.add(&original, false)?);
        scene.media.backing = Some(tone(&a.store, 660.0)?);
        scene.media.original = Some(tone(&a.store, 330.0)?);
        scene.mix.original.muted = true;
    }
    let first = tone(&a.store, 440.0)?;
    for (i, role) in ["Герой", "Друг"].into_iter().enumerate() {
        scene.roles.push(role.into());
        let start = 0.25 + i as f64;
        scene.lines.push(Line {
            id: i as u64 + 1,
            character: role.into(),
            caption: format!("Фраза {i}"),
            start,
            end: start + 0.5,
            ..Default::default()
        });
        if scene.free() {
            scene
                .tracks
                .push(model::FreeTrack::new(format!("track{i}"), role.into()));
        }
    }
    if scene.free() {
        scene
            .clips
            .push(free::recorded_clip("track0", first, 0.3, 0.25, "Alice", None, None));
    } else {
        scene.lines[0].take = Take {
            id: Some("first".into()),
            asset: Some(first),
            recorded_by: Some("Alice".into()),
            duration: Some(0.3),
            audio_start: Some(0.25),
            ..Default::default()
        };
    }
    if video && !scene.free() {
        scene.lines[0].reference = Some(tone(&a.store, 550.0)?);
    }
    scene.validate()?;
    let host = Host::start(0, "Alice".into(), scene, a.store.clone())?;
    let guest = Guest::join(&host.invite("127.0.0.1"), &host.code, "Bob")?;
    let initial = guest.poll(0)?.context("initial scene")?;
    guest.sync(&b.store, &initial.scene)?;
    a.session = Session::Hosting(Box::new(HostSession::new(host)));
    a.take_snapshot(a.session.host().unwrap().snapshot());
    let second = tone(&b.store, 880.0)?;
    // The host window has not polled since the upload. Export must pick it up.
    if kind == SceneKind::Free {
        guest.upload_clip(
            &b.store,
            free::recorded_clip("track1", second, 0.3, 1.25, "Bob", Some("second".into()), None),
        )?;
    } else {
        guest.edit(Edit::ClaimRole {
            role: "Друг".into(),
            release: false,
        })?;
        guest.upload(
            &b.store,
            2,
            None,
            Take {
                asset: Some(second),
                upload_id: Some("second".into()),
                audio_start: Some(1.25),
                duration: Some(0.3),
                ..Default::default()
            },
        )?;
    }
    let snapshot = guest.poll(0)?.context("updated scene")?;
    guest.sync(&b.store, &snapshot.scene)?;
    b.session = Session::Joined(Box::new(GuestSession::new(guest)));
    b.take_snapshot(snapshot);
    assert!(b.scene.media.original_video.is_none());
    if let Some(asset) = &a.scene.media.original_video {
        assert!(!b.store.path(asset)?.exists());
    }
    Ok([a, b])
}

fn finish(app: &mut Studio) -> Result<()> {
    let deadline = Instant::now() + Duration::from_secs(60);
    while app.task.is_some() {
        ensure!(Instant::now() < deadline, "export timed out");
        std::thread::sleep(Duration::from_millis(5));
        app.process_events();
    }
    ensure!(!app.error, "{}: {}", app.prefs.name, app.status);
    Ok(())
}

fn samples(path: &Path) -> Result<Vec<f32>> {
    let mut data = Vec::new();
    audio::decode(path, |frame| {
        data.push(frame[0]);
        Ok(())
    })?;
    Ok(data)
}

// Measure the component at each performer's frequency, not just non-silence.
fn has_voice(data: &[f32], time: f64, hz: f32) -> bool {
    let start = (time * f64::from(RATE)).round() as usize;
    let Some(window) = data.get(start..start + RATE as usize / 10) else {
        return false;
    };
    let (mut x, mut y) = (0.0, 0.0);
    for (i, sample) in window.iter().enumerate() {
        let (sin, cos) = (i as f32 * std::f32::consts::TAU * hz / RATE as f32).sin_cos();
        x += sample * sin;
        y += sample * cos;
    }
    x.hypot(y) / window.len() as f32 > 0.02
}

fn voices(data: &[f32]) -> (bool, bool) {
    (has_voice(data, 0.35, 440.0), has_voice(data, 1.35, 880.0))
}

#[test]
fn room_wav_and_stems_preserve_both_performers_and_the_range() -> Result<()> {
    for (kind, video) in [
        (SceneKind::Dub, true),
        (SceneKind::Free, true),
        (SceneKind::Free, false),
    ] {
        let dir = tempfile::tempdir()?;
        let mut players = room(dir.path(), kind, video, false)?;
        let mut full = None;
        for app in &mut players {
            // A private monitor must not change the room's exported mix.
            let mut monitor = app.scene.mix.clone();
            monitor.dub.muted = true;
            monitor.backing.muted = true;
            monitor.original.muted = false;
            app.monitor = Some(monitor);
            let path = dir.path().join("Тест микса.wav");
            app.export_media_to(path.clone(), None, false, false, false);
            finish(app)?;
            let data = samples(&path)?;
            assert_eq!(voices(&data), (true, true), "{kind:?} {}", app.prefs.name);
            assert_eq!(has_voice(&data, 0.05, 660.0), video);
            assert!(!has_voice(&data, 0.05, 330.0));
            let duration = if video { 2.0 } else { 1.55 };
            assert_eq!(data.len(), (duration * f64::from(RATE)) as usize);
            if let Some(previous) = full.replace(fs::read(&path)?) {
                assert!(previous == fs::read(&path)?, "host and guest rendered different mixes");
            }
            app.transport.range = Some((1.0, 1.75));
            app.export_media_to(path.clone(), None, false, true, false);
            finish(app)?;
            let cut = samples(&path)?;
            assert_eq!(cut.len(), RATE as usize * 3 / 4);
            assert!(has_voice(&cut, 0.35, 880.0) && !has_voice(&cut, 0.35, 440.0));

            let path = dir.path().join("Дорожки.zip");
            app.export_media_to(path.clone(), None, true, false, false);
            finish(app)?;
            let mut zip = zip::ZipArchive::new(fs::File::open(path)?)?;
            assert_eq!(zip.len(), 3);
            for (name, expected) in [("01 Герой.wav", (true, false)), ("02 Друг.wav", (false, true))] {
                let mut bytes = Vec::new();
                zip.by_name(name)?.read_to_end(&mut bytes)?;
                let mut wav = hound::WavReader::new(Cursor::new(bytes))?;
                assert_eq!(wav.duration() as usize, data.len());
                let audio = wav
                    .samples::<i16>()
                    .step_by(2)
                    .map(|v| v.map(|n| n as f32 / 32768.0))
                    .collect::<hound::Result<Vec<_>>>()?;
                assert_eq!(voices(&audio), expected);
                assert!(!has_voice(&audio, 0.05, 660.0));
            }
            let mut timeline = String::new();
            zip.by_name("timeline.tsv")?.read_to_string(&mut timeline)?;
            assert!(timeline.contains("Герой") && timeline.contains("Друг") && timeline.contains("1.250"));
        }
    }
    Ok(())
}

#[test]
fn room_projects_packs_and_every_subtitle_format_can_be_reopened() -> Result<()> {
    for (kind, video) in [
        (SceneKind::Dub, true),
        (SceneKind::Free, true),
        (SceneKind::Free, false),
    ] {
        let dir = tempfile::tempdir()?;
        let [mut host, mut guest] = room(dir.path(), kind, video, false)?;
        let store = Store::new(dir.path().join("reopened"))?;
        let path = dir.path().join("Проект.dubline");
        host.save_project_to(Some(path.clone()), false);
        finish(&mut host)?;
        let saved = archive::open_checked(&path, &store)?;
        assert_eq!(saved.media.original_video.is_some(), video);
        if saved.free() {
            assert_eq!(saved.clips.len(), 2);
        } else {
            assert_eq!(saved.lines[1].take.recorded_by.as_deref(), Some("Bob"));
        }
        let mut mixer = Mixer::prepare(&saved, &store, None, None)?;
        let mut frames = vec![[0.0; 2]; 2 * RATE as usize];
        mixer.render(0, &mut frames)?;
        assert_eq!(voices(&frames.iter().map(|s| s[0]).collect::<Vec<_>>()), (true, true));

        for app in [&mut host, &mut guest] {
            for format in [Format::Srt, Format::Ass, Format::Vtt] {
                let path = dir.path().join(format!("{}.{}", app.prefs.name, format.extension()));
                app.export_subtitles_to(format, &path);
                let lines = subtitles::parse(&fs::read_to_string(path)?, format)?;
                assert_eq!(lines.len(), 2);
                for (line, expected) in lines.iter().zip(&app.scene.lines) {
                    assert_eq!(
                        (&line.character, &line.caption, line.start, line.end),
                        (&expected.character, &expected.caption, expected.start, expected.end)
                    );
                }
            }
            if kind == SceneKind::Dub {
                let path = dir.path().join(format!("{}-pack.zip", app.prefs.name));
                app.export_pack_to(path.clone());
                finish(app)?;
                let copy = dir.path().join("Копия пака.zip");
                copy_pack(&path, &copy, &AtomicBool::new(false))?;
                assert!(fs::read(&path)? == fs::read(&copy)?);
                let pack = voxalike::import(&copy, &store)?;
                let backing = store.path(pack.backing_audio().context("missing backing")?)?;
                let reference = store.path(pack.lines[0].reference.as_deref().context("missing reference")?)?;
                assert!(has_voice(&samples(&backing)?, 0.05, 660.0));
                assert!(has_voice(&samples(&reference)?, 0.05, 550.0));
                assert_eq!(pack.lines.len(), 2);
                assert_eq!(pack.lines[1].caption, "Фраза 1");
                assert!(pack.lines.iter().all(|line| line.take.asset.is_none()));
                let info = media::probe(&store.path(pack.media.video.as_deref().unwrap())?)?;
                assert_eq!((info.width, info.height), (512, 288));
            }
        }
    }
    Ok(())
}

#[test]
fn room_blind_choices_do_not_leak_audio_between_successive_exports() -> Result<()> {
    for kind in [SceneKind::Dub, SceneKind::Free] {
        let dir = tempfile::tempdir()?;
        for app in &mut room(dir.path(), kind, true, true)? {
            // A hidden take reached the server after the host's last poll.
            assert!(app.confirm_blind_export(None, false, false));
            assert_eq!(app.prompt.take().map(|p| p.confirm_key), Some("blind.exportAll"));
            let mine = (!app.guest(), app.guest());
            for all in [false, true, false] {
                let path = dir.path().join("mix.wav");
                app.export_media_to(path.clone(), None, false, false, all);
                finish(app)?;
                assert_eq!(voices(&samples(&path)?), if all { (true, true) } else { mine });
                let path = dir.path().join("blind-mode.mp4");
                let options = VideoExport {
                    signal: false,
                    ..Default::default()
                };
                app.export_media_to(path.clone(), Some(options), false, false, all);
                finish(app)?;
                assert_eq!(voices(&samples(&path)?), if all { (true, true) } else { mine });
                let path = dir.path().join("exported-stems.zip");
                app.export_media_to(path.clone(), None, true, false, all);
                finish(app)?;
                let mut zip = zip::ZipArchive::new(fs::File::open(path)?)?;
                assert_eq!(zip.len(), if all { 3 } else { 2 });
                let mut text = String::new();
                zip.by_name("timeline.tsv")?.read_to_string(&mut text)?;
                assert_eq!(text.contains("Герой"), all || mine.0);
                assert_eq!(text.contains("Друг"), all || mine.1);
            }
        }
    }
    Ok(())
}

#[test]
fn room_individual_clip_and_local_recovery_wav() -> Result<()> {
    let dir = tempfile::tempdir()?;
    for app in &mut room(dir.path(), SceneKind::Free, false, false)? {
        let clip = app
            .scene
            .clips
            .iter()
            .find(|c| c.recorded_by == app.prefs.name)
            .unwrap()
            .clone();
        let hz = if app.guest() { 880.0 } else { 440.0 };
        let path = dir.path().join("Клип.wav");
        app.export_clip_to(clip, path.clone());
        finish(app)?;
        let sound = samples(&path)?;
        assert_eq!(sound.len(), RATE as usize * 3 / 10);
        assert!(has_voice(&sound, 0.05, hz));
        let asset = tone(&app.store, 660.0)?;
        app.export_unsent_to(&asset, &path);
        assert!(!app.error, "{}", app.status);
        assert_eq!(fs::read(app.store.path(&asset)?)?, fs::read(path)?);
    }
    Ok(())
}

#[test]
fn guests_repair_a_same_size_silent_recording_and_never_export_it() -> Result<()> {
    for kind in [SceneKind::Dub, SceneKind::Free] {
        let dir = tempfile::tempdir()?;
        let [host, mut guest] = room(dir.path(), kind, true, false)?;
        let name = if guest.scene.free() {
            &guest.scene.clips[0].asset
        } else {
            guest.scene.lines[0].take.asset.as_ref().unwrap()
        };
        let src = guest.store.path(name)?;
        let original = fs::read(&src)?;
        let mut silent = original.clone();
        assert_eq!(&silent[36..40], b"data");
        silent[44..].fill(0);
        let modified = fs::metadata(&src)?.modified()?;
        fs::write(&src, &silent)?;
        fs::File::options().write(true).open(&src)?.set_modified(modified)?;
        let path = dir.path().join("mix.wav");
        fs::write(&path, b"last good mix")?;
        guest.export_media_to(path.clone(), None, false, false, false);
        assert!(finish(&mut guest).is_err());
        assert_eq!(fs::read(&path)?, b"last good mix");

        let client = guest.session.guest().unwrap();
        let snapshot = client.poll(0)?.context("scene")?;
        client.sync_on_join(&guest.store, &snapshot, &AtomicBool::new(false), &|_| {})?;
        assert_eq!(fs::read(&src)?, original);
        assert!(fs::read_dir(src.parent().unwrap())?.flatten().any(|entry| {
            entry.path().extension().is_some_and(|ext| ext == "bak") && fs::read(entry.path()).is_ok_and(|bytes| bytes == silent)
        }));
        drop(host);
        guest.export_media_to(path.clone(), None, false, false, false);
        finish(&mut guest)?;
        assert_eq!(voices(&samples(&path)?), (true, true));
    }
    Ok(())
}

#[test]
fn room_missing_recording_never_overwrites_the_last_good_export() -> Result<()> {
    let dir = tempfile::tempdir()?;
    for app in &mut room(dir.path(), SceneKind::Dub, true, false)? {
        let asset = app.scene.lines[0].take.asset.as_ref().unwrap();
        let source = app.store.path(asset)?;
        let absent = source.with_extension("offline");
        fs::rename(&source, &absent)?;
        for (video, stems, name) in [
            (None, false, "mix.wav"),
            (None, true, "exported-stems.zip"),
            (
                Some(VideoExport {
                    signal: false,
                    ..Default::default()
                }),
                false,
                "exported-video.mp4",
            ),
        ] {
            let path = dir.path().join(name);
            fs::write(&path, b"previous export")?;
            app.export_media_to(path.clone(), video, stems, false, true);
            assert!(finish(app).is_err());
            assert_eq!(fs::read(path)?, b"previous export");
        }
        fs::rename(absent, source)?;
        let path = dir.path().join("mix.wav");
        app.export_media_to(path.clone(), None, false, false, true);
        finish(app)?;
        assert_eq!(voices(&samples(&path)?), (true, true));
    }
    Ok(())
}

#[test]
fn room_free_audio_beyond_the_last_frame_and_expired_selection() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let [mut host, mut guest] = room(dir.path(), SceneKind::Free, true, false)?;
    let clip = guest.scene.clips.iter().find(|c| c.recorded_by == "Bob").unwrap();
    let movement = free::ClipMove {
        clip: clip.id.clone(),
        track: clip.track.clone(),
        start: 2.25,
    };
    host.session
        .host()
        .unwrap()
        .apply(Edit::Free(free::FreeOp::MoveClips(vec![movement])))?;
    let snapshot = guest.session.joined().unwrap().guest.poll(0)?.unwrap();
    guest.take_snapshot(snapshot);
    for app in [&mut host, &mut guest] {
        let wav = dir.path().join("mix.wav");
        app.export_media_to(wav.clone(), None, false, false, false);
        finish(app)?;
        let audio = samples(&wav)?;
        assert_eq!(audio.len(), RATE as usize * 255 / 100);
        assert!(has_voice(&audio, 2.35, 880.0));
        let video = Some(VideoExport {
            signal: false,
            ..Default::default()
        });
        let path = dir.path().join("scene.mp4");
        app.export_media_to(path.clone(), video, false, false, false);
        finish(app)?;
        assert!((media::probe(&path)?.duration - 2.0).abs() < 0.1);
        let good = fs::read(&path)?;
        app.transport.range = Some((2.1, 2.7));
        app.export_media_to(path.clone(), video, false, true, false);
        assert!(finish(app).is_err());
        assert!(fs::read(&path)? == good);
        app.export_media_to(wav.clone(), None, false, true, false);
        finish(app)?;
        assert!(has_voice(&samples(&wav)?, 0.25, 880.0));
        app.transport.range = None;
        let cut = fs::read(&wav)?;
        app.export_media_to(wav.clone(), None, false, true, false);
        assert!(finish(app).is_err());
        assert!(fs::read(wav)? == cut);
    }
    Ok(())
}

#[test]
fn new_exports_stay_outside_managed_folders() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let [mut app, _guest] = room(dir.path(), SceneKind::Dub, true, false)?;
    for folder in ["media", "recordings", "scenes", "packs", "recycle", archive::OWNERSHIP, "media/nested"] {
        let path = app.store.root().join(folder).join("final.wav");
        app.error = false;
        app.export_media_to(path.clone(), None, false, false, false);
        assert!(app.error && app.task.is_none() && !path.exists(), "accepted {}", path.display());
    }
    let safe = app.store.root().join("media exports").join("final.wav");
    assert!(app.export_destination(&safe));
    Ok(())
}

#[test]
fn room_exports_cannot_overwrite_their_own_recordings_or_video() -> Result<()> {
    let dir = tempfile::tempdir()?;
    for app in &mut room(dir.path(), SceneKind::Dub, true, false)? {
        let key = app.scene.lines[0].take.asset.clone().unwrap();
        let path = app.store.path(&key)?;
        let original = fs::read(&path)?;
        app.export_unsent_to(&key, &path);
        assert!(app.error);
        assert!(fs::read(&path)? == original);
        app.export_media_to(path.clone(), None, false, false, true);
        assert!(finish(app).is_err());
        assert!(fs::read(&path)? == original);
        let path = app.store.path(app.scene.media.video.as_ref().unwrap())?;
        let original = fs::read(&path)?;
        app.export_media_to(
            path.clone(),
            Some(VideoExport {
                signal: false,
                ..Default::default()
            }),
            false,
            false,
            true,
        );
        assert!(finish(app).is_err());
        assert!(fs::read(path)? == original);
    }
    Ok(())
}

#[test]
fn cancelled_exports_leave_previous_files_and_cannot_complete_a_new_task() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("previous.zip");
    fs::write(&path, b"previous")?;
    for app in &mut room(dir.path(), SceneKind::Dub, true, false)? {
        let old = app.begin("task.exportingPack");
        old.store(true, Ordering::Relaxed);
        assert!(voxalike::export_cancellable(&path, &app.store, &app.scene, &old).is_err());
        assert!(archive::save_cancellable(&path, &app.scene, &app.store, &old).is_err());
        let source = app.store.path(app.scene.media.video.as_ref().unwrap())?;
        assert!(copy_pack(&source, &path, &old).is_err());
        let current = app.begin("task.exportingStems");
        app.events.send(Event::Progress(old.clone(), 1.0))?;
        app.events.send(Event::Operation(old, Ok("wrong job".into()), false))?;
        app.process_events();
        let task = app.task.as_ref().context("late event finished the next task")?;
        assert!(Arc::ptr_eq(&task.cancel, &current));
        assert_eq!(task.progress, 0.0);
        // Cancel after rendering the last stem, while the archive still needs to be written.
        let result = crate::studio::export_stems(&path, &app.scene, &app.store, &app.mix_cache, 2.0, &current, |p| {
            if p >= 1.0 {
                current.store(true, Ordering::Relaxed);
            }
            Ok(())
        });
        assert!(current.load(Ordering::Relaxed));
        assert!(result.is_err());
        assert_eq!(fs::read(&path)?, b"previous");
        let last = AtomicBool::new(false);
        let result = archive::atomic_write_cancellable(&path, &last, |file| {
            file.write_all(b"replacement")?;
            last.store(true, Ordering::Relaxed);
            Ok(())
        });
        assert!(result.is_err());
        assert_eq!(fs::read(&path)?, b"previous");
    }
    Ok(())
}

#[test]
fn room_pack_refuses_empty_and_oversized_sources_before_replacing_a_good_pack() -> Result<()> {
    let dir = tempfile::tempdir()?;
    for app in &mut room(dir.path(), SceneKind::Dub, true, false)? {
        let path = dir.path().join("pack.zip");
        app.export_pack_to(path.clone());
        finish(app)?;
        let good = fs::read(&path)?;
        let backing = app.store.path(app.scene.backing_audio().unwrap())?;
        let sound = fs::read(&backing)?;
        fs::write(&backing, [])?;
        app.export_pack_to(path.clone());
        assert!(finish(app).is_err());
        assert!(fs::read(&path)? == good);
        // No large fixture on disk: check the envelope with a small test limit.
        fs::write(&backing, sound)?;
        let result = voxalike::export_with_limit(&path, &app.store, &app.scene, &AtomicBool::new(false), 1);
        assert!(result.unwrap_err().to_string().contains("too large"));
        assert!(fs::read(&path)? == good);
    }
    Ok(())
}

#[test]
fn room_auto_encoder_and_late_cancel_keep_the_completed_video() -> Result<()> {
    let dir = tempfile::tempdir()?;
    for app in &mut room(dir.path(), SceneKind::Dub, true, false)? {
        app.prefs.acceleration = Acceleration::Auto;
        let path = dir.path().join("auto.mp4");
        let video = VideoExport {
            quality: VideoQuality::Custom,
            signal: false,
            ..Default::default()
        };
        app.export_media_to(path.clone(), Some(video), false, false, false);
        finish(app)?;
        assert_eq!(voices(&samples(&path)?), (true, true));
        let good = fs::read(&path)?;
        let source = app.export_source(VideoQuality::Working).unwrap();
        let settings = video.options(media::probe(&source)?, 0.0, 2.0, Acceleration::Off);
        let mut mixer = Mixer::prepare(&app.scene, &app.store, None, None)?;
        let reached_end = std::cell::Cell::new(false);
        let result = media::export(&path, &source, &mut mixer, settings, |p| {
            if p >= 0.95 && reached_end.replace(true) {
                anyhow::bail!("late cancellation");
            }
            Ok(())
        });
        assert_eq!(result.unwrap_err().to_string(), "late cancellation");
        assert!(fs::read(&path)? == good);
    }
    Ok(())
}

#[test]
fn room_retry_after_lost_reply_and_offline_guest_export_the_same_audio_once() -> Result<()> {
    for kind in [SceneKind::Dub, SceneKind::Free] {
        let dir = tempfile::tempdir()?;
        let [mut host, mut guest] = room(dir.path(), kind, true, false)?;
        let client = guest.session.guest().unwrap();
        if kind == SceneKind::Free {
            let clip = guest.scene.clips.iter().find(|c| c.recorded_by == "Bob").unwrap();
            client.upload_clip(&guest.store, clip.clone())?;
        } else {
            client.upload(&guest.store, 2, None, guest.scene.lines[1].take.clone())?;
        }
        let path = dir.path().join("host-mix.wav");
        host.export_media_to(path.clone(), None, false, false, false);
        finish(&mut host)?;
        assert_eq!(voices(&samples(&path)?), (true, true));
        if kind == SceneKind::Free {
            assert_eq!(host.scene.clips.len(), 2);
        } else {
            assert!(host.scene.lines[1].take_history.is_empty());
        }
        drop(host);
        let local = dir.path().join("offline.wav");
        guest.export_media_to(local.clone(), None, false, false, false);
        finish(&mut guest)?;
        assert!(fs::read(path)? == fs::read(local)?);
    }
    Ok(())
}

#[test]
fn room_export_panel_identifies_available_sources_and_audio_only_ranges() -> Result<()> {
    for video in [true, false] {
        let dir = tempfile::tempdir()?;
        for app in &mut room(dir.path(), SceneKind::Free, video, false)? {
            let lang = app.prefs.locale;
            let ctx = app.ctx.clone();
            app.transport.range = Some((2.5, 3.5));
            app.dialogs.open_export_range();
            let mut frame = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(850.0, 1200.0))),
                    ..Default::default()
                },
                |ui| app.export_tab(ui, true),
            );
            // This headless frame has no graphics backend to consume the texture updates.
            frame.textures_delta.clear();
            let visible = |text: &str| {
                frame
                    .shapes
                    .iter()
                    .any(|s| matches!(&s.shape, egui::Shape::Text(t) if t.galley.text() == text))
            };
            assert!(visible(lang.tr("files.exportAudioMix")));
            assert!(visible(lang.tr("free.stemsZip")));
            assert_eq!(visible(lang.tr("exportVideo.original")), video && !app.guest());
            assert_eq!(visible(lang.tr("files.roomVideo")), video && app.guest());
            assert_eq!(visible(lang.tr("free.exportHelp")), !video);
            if let Some(info) = app.info {
                assert!(visible(&lang.tf("files.videoEnd", &[("time", &clock(info.duration))])));
            }
        }
    }
    Ok(())
}

#[test]
fn room_video_containers_quality_and_range() -> Result<()> {
    for kind in [SceneKind::Dub, SceneKind::Free] {
        let dir = tempfile::tempdir()?;
        let mut players = room(dir.path(), kind, true, false)?;
        // A local preview override must not replace the shared picture on export.
        players[1].set_local_video(Some(dir.path().join("original-source.mp4")));
        for app in &mut players {
            app.transport.range = Some((1.0, 1.75));
            for quality in [VideoQuality::Working, VideoQuality::Original, VideoQuality::Custom] {
                for ext in ["mp4", "mkv"] {
                    for cut in [false, true] {
                        let path = dir
                            .path()
                            .join(format!("{}-{kind:?}-{quality:?}-{cut}.{ext}", app.prefs.name));
                        let video = VideoExport {
                            quality,
                            height: 240,
                            fps: 15,
                            manual_bitrate: true,
                            bitrate_mbps: 1.0,
                            signal: false,
                        };
                        app.export_media_to(path.clone(), Some(video), false, cut, false);
                        finish(app).with_context(|| path.display().to_string())?;
                        let mut reader = media::open_video(&path, false)?;
                        let info = reader.info();
                        let size = match quality {
                            VideoQuality::Original if !app.guest() => (640, 360),
                            VideoQuality::Custom => (426, 240),
                            _ => (512, 288),
                        };
                        assert_eq!((info.width, info.height), size, "{path:?}");
                        let duration = if cut {
                            0.75
                        } else if quality == VideoQuality::Original && !app.guest() {
                            52.0 / 24.0
                        } else {
                            2.0
                        };
                        assert!((info.duration - duration).abs() < 0.08, "{path:?}: {info:?}");
                        if quality == VideoQuality::Custom {
                            use crate::media::demux::{self, TrackKind};
                            let mut demuxer = demux::open(&path)?;
                            let index = demuxer
                                .tracks()
                                .iter()
                                .find(|t| t.kind == TrackKind::Video)
                                .unwrap()
                                .index;
                            demuxer.select(&[index]);
                            let mut pts = Vec::new();
                            while let Some(packet) = demuxer.read()? {
                                pts.push(packet.pts);
                            }
                            pts.sort_by(f64::total_cmp);
                            // A 750 ms range includes twelve frames at 15 fps (the last one is short).
                            assert_eq!(pts.len(), if cut { 12 } else { 30 }, "{path:?}");
                            for (i, t) in pts.iter().enumerate() {
                                assert!((t - pts[0] - i as f64 / 15.0).abs() < 0.002, "{path:?}: {pts:?}");
                            }
                        }
                        reader.frame(0.25, None)?;
                        drop(reader);
                        let data = samples(&path)?;
                        if cut {
                            assert!(
                                has_voice(&data, 0.35, 880.0) && !has_voice(&data, 0.35, 440.0),
                                "{path:?}"
                            );
                        } else {
                            assert_eq!(voices(&data), (true, true), "{path:?}");
                            assert!(has_voice(&data, 0.05, 660.0), "{path:?}");
                            assert!(!has_voice(&data, 0.05, 330.0), "{path:?}");
                        }
                    }
                }
            }
        }
    }
    Ok(())
}
