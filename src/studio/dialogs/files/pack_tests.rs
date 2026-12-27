//! Packs, Free scenes from files and what the export tab offers, through the real jobs.
use super::*;

fn studio(dir: &Path) -> Result<Studio> {
    fs::create_dir_all(dir)?;
    fs::write(dir.join("settings.json"), r#"{"name":"Ann","check_updates":false}"#)?;
    let mut app = Studio::new_at(Context::default(), "test".into(), None, dir.to_path_buf())?;
    app.launching = false;
    Ok(app)
}

/// Waits for the running task and takes its result.
fn finish(app: &mut Studio) -> Result<()> {
    let until = Instant::now() + Duration::from_secs(20);
    while app.task.is_some() {
        ensure!(Instant::now() < until, "The task is still running");
        app.process_events();
        std::thread::sleep(Duration::from_millis(5));
    }
    Ok(())
}

/// A Voxalike pack with a one-second video and one line.
fn pack(path: &Path, title: &str) -> Result<()> {
    let dir = tempfile::tempdir()?;
    let store = Store::new(dir.path().join("workspace"))?;
    let clip = dir.path().join("short-clip.mp4");
    media::write_test_clip(&clip, 160, 90, 24, 24, &[])?;
    let mut scene = Scene::new(title.into());
    scene.media.video = Some(store.add(&clip, false)?);
    scene.roles = vec!["Hero".into()];
    scene.lines = vec![Line { id: 1, character: "Hero".into(), caption: title.into(), start: 0.1, end: 0.6, ..Line::default() }];
    voxalike::export(path, &store, &scene)
}

#[test]
fn imported_packs_are_kept_under_their_own_names() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut app = studio(&dir.path().join("data"))?;
    let packs = app.store.root().join("packs");
    let mut contents = BTreeSet::new();
    // Two different packs with the same file name.
    for title in ["First", "Second"] {
        let source = dir.path().join(title).join("pack.zip");
        fs::create_dir_all(source.parent().context("folder")?)?;
        pack(&source, title)?;
        contents.insert(fs::read(&source)?);
        // The list was open before.
        app.dialogs.saved_packs = Some(saved_packs(&app.store));
        app.import_pack(source.clone());
        finish(&mut app)?;
        assert!(!app.error, "{}", app.status);
        assert_eq!((app.scene.title.as_str(), app.scene.lines[0].caption.as_str()), (title, title));
        assert!(app.dialogs.saved_packs.is_none(), "The list is read again");
        assert!(source.exists(), "The person's file stays");
    }
    let saved = saved_packs(&app.store);
    assert_eq!(saved.len(), 2);
    assert!(saved.iter().any(|(path, _)| *path == packs.join("pack.zip")));
    let kept: BTreeSet<Vec<u8>> = saved.iter().map(|(path, _)| fs::read(path)).collect::<std::io::Result<_>>()?;
    assert_eq!(kept, contents, "Neither replaced the other");
    assert!(saved.iter().all(|(path, size)| fs::metadata(path).is_ok_and(|file| file.len() == *size)));
    Ok(())
}

#[test]
fn a_pack_with_unreadable_video_leaves_no_media_or_receipts() -> Result<()> {
    use std::io::Write;
    let dir = tempfile::tempdir()?;
    let mut app = studio(&dir.path().join("data"))?;
    let path = dir.path().join("bad-video.zip");
    let mut zip = zip::ZipWriter::new(fs::File::create(&path)?);
    zip.start_file("dub_video.mp4", archive::options(false, 0))?;
    zip.write_all(b"unreadable video")?;
    zip.finish()?;
    let before = archive::ownership_files(app.store.root());
    app.import_pack(path);
    finish(&mut app)?;
    assert!(app.error);
    assert_eq!(fs::read_dir(app.store.root().join("media"))?.count(), 0);
    assert_eq!(archive::ownership_files(app.store.root()), before);
    Ok(())
}

#[test]
fn a_damaged_pack_leaves_the_open_scene_and_the_saved_packs_alone() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut app = studio(&dir.path().join("data"))?;
    app.switch_document(Uuid::new_v4().to_string(), Scene::new("Mine".into()), Vec::new())?;
    let whole = dir.path().join("whole.zip");
    pack(&whole, "Whole")?;
    let bytes = fs::read(&whole)?;
    for (name, content) in [("cut.zip", &bytes[..bytes.len() / 2]), ("empty.zip", &[][..]), ("text.zip", b"not a pack")] {
        let path = dir.path().join(name);
        fs::write(&path, content)?;
        app.error = false;
        app.import_pack(path);
        finish(&mut app)?;
        assert!(app.error && !app.status.is_empty(), "{name}");
        assert_eq!(app.scene.title, "Mine", "{name}");
        assert_eq!(saved_packs(&app.store), [], "{name}");
    }
    Ok(())
}

#[test]
fn a_workshop_import_without_a_usable_link_or_folder_says_why() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut app = studio(dir.path())?;
    let scene = app.scene.clone();
    app.dialogs.workshop = "not a pack page".into();
    app.import_workshop();
    finish(&mut app)?;
    assert!(app.error && !app.status.is_empty());
    // With the projects folder missing nothing is started at all.
    app.error = false;
    app.storage_problem = Some("E: is not connected".into());
    app.import_workshop();
    assert!(app.task.is_none() && app.error && app.status.contains("E: is not connected"), "{}", app.status);
    assert_eq!(app.scene, scene);
    Ok(())
}

#[test]
fn a_free_scene_needs_readable_subtitles_and_is_named_after_them() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut app = studio(&dir.path().join("data"))?;
    app.switch_document(Uuid::new_v4().to_string(), Scene::new("Mine".into()), Vec::new())?;
    app.window = Window::Files;
    let file = |name: &str, content: &[u8]| -> Result<PathBuf> {
        let path = dir.path().join(name);
        fs::write(&path, content)?;
        Ok(path)
    };
    let cue = b"1\n00:00:01,000 --> 00:00:02,000\nHello\n";
    for path in [
        dir.path().join("gone.srt"),
        file("empty.srt", b"")?,
        file("no cues.srt", b"Just a letter.\n")?,
        file("binary.srt", &[0xff, 0xfe, 0x00, 0xd8, 0x41])?,
        file("notes.txt", cue)?,
    ] {
        app.error = false;
        app.dialogs.form = SceneForm { subtitles: Some(path.clone()), title: "Song".into(), kind: crate::model::SceneKind::Free, ..Default::default() };
        app.create_free_scene();
        assert!(app.error && !app.status.is_empty(), "{path:?}");
        assert_eq!(app.scene.title, "Mine", "{path:?}");
        assert!(app.window == Window::Files && app.dialogs.form.subtitles.as_ref() == Some(&path) && app.dialogs.form.title == "Song");
    }
    // The title typed, else the file's, else the usual one.
    let untitled = app.prefs.locale.tr("studio.untitledScene");
    let subtitles = file("Opening song.srt", cue)?;
    for (typed, subtitles, title) in [("  Duet ", Some(&subtitles), "Duet"), ("  ", Some(&subtitles), "Opening song"), ("", None, untitled)] {
        app.window = Window::Files;
        app.dialogs.form = SceneForm { subtitles: subtitles.cloned(), title: typed.into(), kind: crate::model::SceneKind::Free, ..Default::default() };
        app.create_free_scene();
        assert!(!app.error, "{}", app.status);
        assert_eq!((app.scene.title.as_str(), app.scene.lines.len()), (title, usize::from(subtitles.is_some())));
        assert!(app.window == Window::None && app.dialogs.form.subtitles.is_none() && app.dialogs.form.title.is_empty());
    }
    Ok(())
}

#[test]
fn the_export_offers_the_file_type_that_keeps_the_picture_first() -> Result<()> {
    use crate::media::mux::Format;
    let dir = tempfile::tempdir()?;
    let mut app = studio(&dir.path().join("data"))?;
    let corpus = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/media");
    let first = |app: &Studio, quality| app.video_file_types(quality)[0].0;
    for (name, format, output) in [
        ("h264_main.mp4", Format::Mp4, "MP4 · H.264 / AAC"),
        ("hevc_main.mp4", Format::Mp4, "MP4 · HEVC / AAC"),
        ("vp9_8.webm", Format::Mp4, "MP4 · VP9 / AAC"),
        ("vp8.webm", Format::Matroska, "MKV · VP8 / AAC"),
    ] {
        let source = corpus.join(name);
        app.scene.media.video = Some(app.store.add(&source, false)?);
        app.scene.media.original_video = None;
        app.info = Some(media::check(&source)?.info);
        app.dialogs.export = VideoExport::default();
        let path = app.export_source(VideoQuality::Working).context("source")?;
        // Until the file was looked at, MP4 is a safe answer.
        assert_eq!((first(&app, VideoQuality::Working), app.export_output().as_str()), (Format::Mp4, "MP4 · H.264 / AAC"), "{name}");
        let ctx = app.ctx.clone();
        let until = Instant::now() + Duration::from_secs(20);
        while app.dialogs.picture.check(&path, &ctx).is_none() {
            ensure!(Instant::now() < until, "{name}: no answer");
            std::thread::sleep(Duration::from_millis(5));
        }
        for quality in [VideoQuality::Working, VideoQuality::Original] {
            assert_eq!(first(&app, quality), format, "{name}");
        }
        let types: Vec<Format> = app.video_file_types(VideoQuality::Working).iter().map(|(format, _)| *format).collect();
        assert!(types.contains(&Format::Mp4) && types.contains(&Format::Matroska));
        assert_eq!(app.export_output(), output, "{name}");
        // A picture encoded anew is H.264, for which MP4 is the usual file.
        assert_eq!(first(&app, VideoQuality::Custom), Format::Mp4, "{name}");
        app.dialogs.export.quality = VideoQuality::Custom;
        assert_eq!(app.export_output(), "MP4 · H.264 / AAC", "{name}");
        // So is a range that starts between keyframes.
        app.dialogs.export = VideoExport::default();
        app.transport.range = Some((0.05, 1.0));
        assert_eq!(app.export_output(), output, "{name}: a range that is not exported changes nothing");
        app.dialogs.export_range = true;
        assert_eq!(app.export_output(), "MP4 · H.264 / AAC", "{name}");
        app.dialogs.export_range = false;
    }
    Ok(())
}
