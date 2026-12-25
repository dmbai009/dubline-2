//! Subtitle files, subtitles inside Matroska videos, and the update that replaces the program.
use super::import::{Embedded, VideoImport, import_video};
use super::*;

fn captions(lines: &[Line]) -> Vec<&str> {
    lines.iter().map(|line| line.caption.as_str()).collect()
}

const HELLO: &str = "1\r\n00:00:01,000 --> 00:00:02,000\r\nПривет\r\n";

#[test]
fn subtitle_files_in_utf_16_open() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("unicode.srt");
    for big in [false, true] {
        let bytes: Vec<u8> = "\u{feff}".encode_utf16().chain(HELLO.encode_utf16()).flat_map(|unit| if big { unit.to_be_bytes() } else { unit.to_le_bytes() }).collect();
        fs::write(&path, bytes)?;
        assert_eq!(captions(&read_subtitles(&path)?), ["Привет"]);
    }
    Ok(())
}

#[test]
fn subtitle_files_in_windows_1251_open() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("cyrillic.srt");
    let bytes: Vec<u8> = HELLO.chars().map(|c| if c.is_ascii() { c as u8 } else { (c as u32 - 0x410 + 0xC0) as u8 }).collect();
    fs::write(&path, bytes)?;
    assert_eq!(captions(&read_subtitles(&path)?), ["Привет"]);
    Ok(())
}

#[test]
fn subtitle_files_are_told_by_their_extension_and_limited_in_size() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let write = |name: &str| -> Result<PathBuf> {
        let path = dir.path().join(name);
        fs::write(&path, format!("\u{feff}{HELLO}"))?;
        Ok(path)
    };
    assert_eq!(captions(&read_subtitles(&write("Серия 1.SRT")?)?), ["Привет"]);
    for (name, reason) in [("notes.txt", "Unsupported subtitles"), ("notes", "Missing subtitle extension")] {
        let error = read_subtitles(&write(name)?).expect_err(name);
        assert!(error.to_string().contains(reason), "{error:#}");
    }
    let large = write("large.srt")?;
    let file = fs::File::options().write(true).open(&large)?;
    file.set_len(20 * 1024 * 1024 + 1)?;
    drop(file);
    let error = read_subtitles(&large).expect_err("Over 20 MB");
    assert!(error.to_string().contains("too large"), "{error:#}");
    assert!(read_subtitles(&dir.path().join("missing.srt")).is_err());
    Ok(())
}

const ASS_HEADER: &str = "[Script Info]\nScriptType: v4.00+\n\n[Events]\nFormat: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text";

/// A short H.264 video in Matroska with one ASS track of these cues: start and length in
/// milliseconds, and the fields from the style on.
fn matroska(dir: &Path, name: &str, cues: &[(i64, u64, &str)]) -> Result<PathBuf> {
    use filmcraft_matroska as mkv;
    let mut demuxer = media::demux::open(&Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/media/h264_main.mp4"))?;
    let track = demuxer.tracks().iter().find(|track| track.kind == media::demux::TrackKind::Video).context("no video")?.clone();
    demuxer.select(&[track.index]);
    let mut video = mkv::TrackSpec::new(mkv::TrackKind::Video, "V_MPEG4/ISO/AVC");
    video.codec_private = track.private.clone();
    video.video_size = Some((track.width, track.height));
    video.default_duration_ns = Some(41_666_667);
    let mut subtitles = mkv::TrackSpec::new(mkv::TrackKind::Subtitle, "S_TEXT/ASS");
    subtitles.codec_private = ASS_HEADER.as_bytes().to_vec();
    let path = dir.join(name);
    let mut writer = mkv::MkvWriter::new(fs::File::create(&path)?, vec![video, subtitles], Default::default())?;
    let mut waiting = cues.iter().enumerate().peekable();
    while let Some(packet) = demuxer.read()? {
        while let Some((index, (start, length, text))) = waiting.next_if(|(_, cue)| cue.0 as f64 / 1000.0 <= packet.pts) {
            writer.write_frame(1, start * 1_000_000, true, format!("{index},0,{text}").as_bytes(), Some(length * 1_000_000))?;
        }
        writer.write_frame(0, (packet.pts * 1e9).round() as i64, packet.keyframe, &packet.data, None)?;
    }
    anyhow::ensure!(waiting.peek().is_none(), "A cue starts after the video");
    writer.finish()?;
    Ok(path)
}

fn import(store: &Store, path: &Path, embedded: Embedded) -> Result<Scene> {
    let form = VideoImport { embedded, ..VideoImport::default() };
    import_video(store, path, form, media::Acceleration::Off, &|_, _| Ok(()), &|problem| panic!("{problem:?}"))
}

#[cfg(windows)]
#[test]
fn a_video_whose_subtitle_track_is_damaged_still_imports() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let store = Store::new(dir.path().join("workspace"))?;
    let path = matroska(dir.path(), "damaged.mkv", &[(0, 500, "Default,Mia,0,0,0,,Unreadable")])?;
    let mut bytes = fs::read(&path)?;
    // The block now claims Xiph lacing whose sizes run past its end.
    let at = bytes.windows(4).position(|bytes| bytes == b"0,0,").context("the cue")?;
    bytes[at - 1] = 0x02;
    bytes[at..at + 4].copy_from_slice(&[1, 255, 255, 254]);
    fs::write(&path, bytes)?;
    assert!(crate::mkv::embedded_subtitles(&path).is_err());
    let scene = import(&store, &path, Embedded::Default)?;
    assert!(scene.lines.is_empty() && scene.media.video.is_some());
    // Asked for by number, the same track is not silently left out.
    assert!(import(&store, &path, Embedded::Track(2)).is_err());
    Ok(())
}

#[cfg(windows)]
#[test]
fn a_video_with_unusable_embedded_subtitles_still_imports() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let store = Store::new(dir.path().join("workspace"))?;
    let signs = vec![(0, 500, "Sign,,0,0,0,,Sign"); model::MAX_LINES + 1];
    let drawing = [(0, 500, "Sign,,0,0,0,,{\\p1}m 0 0 l 100 0 100 100{\\p0}")];
    let mut failed = Vec::new();
    for (name, cues) in [("signs.mkv", &signs[..]), ("drawing.mkv", &drawing[..])] {
        match import(&store, &matroska(dir.path(), name, cues)?, Embedded::Default) {
            Ok(scene) => assert!(scene.media.video.is_some()),
            Err(error) => failed.push(format!("{name}: {error:#}")),
        }
    }
    assert!(failed.is_empty(), "{failed:?}");
    Ok(())
}

#[cfg(windows)]
#[test]
fn a_last_cue_that_outlives_the_picture_does_not_stop_the_import() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let store = Store::new(dir.path().join("workspace"))?;
    // Muxers count the subtitles into the length of the file.
    let path = matroska(dir.path(), "credits.mkv", &[(900, 6_000, "Default,Mia,0,0,0,,Credits")])?;
    let scene = import(&store, &path, Embedded::Default)?;
    assert_eq!((scene.lines[0].start, scene.lines[0].end), (0.9, 6.9));
    Ok(())
}

// ----- Updates ------------------------------------------------------------------------------

fn studio(dir: &Path) -> Result<Studio> {
    fs::write(dir.join("settings.json"), r#"{"check_updates":false,"name":"Ann"}"#)?;
    let mut app = Studio::new_at(Context::default(), "test".into(), None, dir.to_path_buf())?;
    app.launching = false;
    app.scene.title = "Work in progress".into();
    Ok(app)
}

fn saved_title(app: &Studio) -> Option<String> {
    app.library.read(app.prefs.active_scene.as_deref()?).ok().map(|document| document.scene.title)
}

/// A downloaded setup that is gone again, so that installing it starts nothing, and what the
/// studio then says about the attempt.
fn missing_setup(dir: &Path) -> (PathBuf, String) {
    let path = dir.join("Dubline-2-9.9.9-Setup.exe");
    let error = std::process::Command::new(&path).spawn().expect_err("there is nothing to start");
    (path, error.to_string())
}

#[test]
fn an_update_that_cannot_be_downloaded_leaves_the_studio_running() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut app = studio(dir.path())?;
    // Refused by its address, before any connection.
    let setup = crate::desktop::ReleaseAsset { name: "Dubline-2-9.9.9-Setup.exe".into(), url: "https://example.invalid/setup.exe".into(), size: 1, sha256: None };
    app.release = Some(crate::desktop::Release { version: "9.9.9".into(), setup: None });
    app.download_update();
    assert!(app.task.is_none(), "Without a setup there is nothing to download");
    app.release = Some(crate::desktop::Release { version: "9.9.9".into(), setup: Some(setup) });
    app.download_update();
    assert!(app.task.is_some());
    let deadline = Instant::now() + Duration::from_secs(10);
    while app.task.is_some() {
        assert!(Instant::now() < deadline, "timed out");
        std::thread::sleep(Duration::from_millis(5));
        app.process_events();
    }
    assert!(app.error && app.status.contains("example.invalid"), "{}", app.status);
    assert!(!app.close_confirmed && app.release.is_some(), "It can be tried again");
    Ok(())
}

#[test]
fn a_downloaded_update_saves_the_scene_before_its_setup_starts() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut app = studio(dir.path())?;
    let (setup, attempt) = missing_setup(dir.path());
    assert_ne!(saved_title(&app).as_deref(), Some("Work in progress"));
    app.begin("task.downloadingUpdate");
    app.events.send(Event::UpdateReady(Ok(setup)))?;
    app.process_events();
    assert!(app.error && app.status.contains(&attempt), "The setup was not tried: {}", app.status);
    assert_eq!(saved_title(&app).as_deref(), Some("Work in progress"));
    assert!(!app.close_confirmed && app.task.is_none(), "Without its setup the studio stays open");
    Ok(())
}

#[test]
fn a_canceled_update_is_not_installed() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut app = studio(dir.path())?;
    let (setup, attempt) = missing_setup(dir.path());
    let cancel = app.begin("task.downloadingUpdate");
    // What Cancel on the progress card does.
    cancel.store(true, Ordering::Relaxed);
    app.events.send(Event::TaskResult(cancel, Box::new(Event::UpdateReady(Ok(setup)))))?;
    app.process_events();
    assert!(!app.close_confirmed && !app.status.contains(&attempt), "Dubline went on to install an update that was called off");
    Ok(())
}

#[test]
fn an_update_does_not_discard_unsaved_text() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut app = studio(dir.path())?;
    let (setup, attempt) = missing_setup(dir.path());
    app.scene.roles = vec!["Mia".into()];
    let line = Line { id: 1, character: "Mia".into(), caption: "Old".into(), start: 0.0, end: 1.0, ..Line::default() };
    app.scene.lines = vec![line.clone()];
    app.remember_line_draft(&line, line.clone(), Line { caption: "New words".into(), ..line.clone() });
    app.begin("task.downloadingUpdate");
    app.events.send(Event::UpdateReady(Ok(setup)))?;
    app.process_events();
    // The text is saved first, or the setup waits.
    let saved = app.prefs.active_scene.as_deref().and_then(|id| app.library.read(id).ok());
    let kept = saved.is_some_and(|document| document.scene.lines.iter().any(|line| line.caption == "New words"));
    let installing = app.close_confirmed || app.status.contains(&attempt);
    assert!(kept || !installing, "Dubline went on to install the update and the draft is not saved");
    Ok(())
}
