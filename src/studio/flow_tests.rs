//! What the studio does with work that arrives late, cannot be saved or meets another
//! operation: background results after Cancel, joins during local work, the upload queue,
//! storage folders, the close question and the room connection.
use super::reliability_tests::{joined, queue_take, scene, studio, wait};
use super::workflow_tests::toast;
use super::*;
use crate::room::{LinkEvent, Watch};

/// No device has this name, so nothing here can open the speakers or the microphone.
pub(super) const NO_DEVICE: &str = "(no such device)";

fn caption(app: &Studio, id: &str) -> Result<String> {
    Ok(app.library.read(id)?.scene.lines[0].caption.clone())
}

fn recaption(app: &mut Studio, text: &str) -> Result<()> {
    let line = app.scene.lines[0].clone();
    app.apply_edit(Edit::UpdateLine { expected: line.clone(), line: Line { caption: text.into(), ..line } })
}

/// A studio with a saved scene of two lines, and the id of that scene.
fn local(dir: &Path) -> Result<(Studio, String)> {
    let mut app = studio(dir)?;
    app.launching = false;
    app.prefs.output = NO_DEVICE.into();
    app.prefs.input = NO_DEVICE.into();
    let id = Uuid::new_v4().to_string();
    app.switch_document(id.clone(), scene(), Vec::new())?;
    Ok((app, id))
}

/// Alice's room, and Bob's studio in it with the role claimed.
fn joined_room(dir: &Path) -> Result<(Host, Studio)> {
    let host = Host::start(0, "Alice".into(), scene(), Store::new(dir.join("host"))?)?;
    let mut app = studio(&dir.join("guest"))?;
    app.launching = false;
    app.prefs.output = NO_DEVICE.into();
    app.prefs.input = NO_DEVICE.into();
    enter(&mut app, &host)?;
    Ok((host, app))
}

fn enter(app: &mut Studio, host: &Host) -> Result<()> {
    app.invite_input = host.invite("127.0.0.1");
    app.invite_code = host.code.clone();
    let guest = Guest::join(&app.invite_input, &host.code, "Bob")?;
    guest.edit(Edit::ClaimRole { role: "Narrator".into(), release: false })?;
    app.session = Session::Joined(Box::new(GuestSession::new(guest)));
    app.take_snapshot(host.snapshot());
    Ok(())
}

/// A project file without media, titled `title`.
fn project(dir: &Path, title: &str) -> Result<PathBuf> {
    let mut scene = Scene::with_kind(title.into(), SceneKind::Free);
    scene.tracks = vec![model::FreeTrack::new("a".into(), "A".into())];
    let path = dir.join(format!("{title}.dubline"));
    archive::save(&path, &scene, &Store::new(dir.join("packing"))?)?;
    Ok(path)
}

/// Puts a file where the scenes folder belongs: every save fails until [`unblock`].
fn block(app: &Studio) -> Result<()> {
    let scenes = app.store.root().join("scenes");
    // The cleanup of the start may still read a scene, which keeps the folder in its place.
    let deadline = Instant::now() + Duration::from_secs(10);
    while let Err(error) = fs::rename(&scenes, scenes.with_extension("aside")) {
        anyhow::ensure!(Instant::now() < deadline, "{error}");
        std::thread::sleep(Duration::from_millis(5));
    }
    Ok(fs::write(scenes, b"in the way")?)
}

fn unblock(app: &Studio) -> Result<()> {
    let scenes = app.store.root().join("scenes");
    fs::remove_file(&scenes)?;
    Ok(fs::rename(scenes.with_extension("aside"), scenes)?)
}

/// Whether this is the scene a task opened.
fn brings_scene(event: &Event) -> bool {
    matches!(event, Event::TaskResult(_, result) if matches!(**result, Event::NewScene(_)))
}

/// Waits until the scene being opened in the background is read, without handling it yet.
fn opened(app: &Studio) -> Result<()> {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let event = app.queue.recv_deadline(deadline).context("nothing was opened")?;
        let read = brings_scene(&event);
        app.events.send(event)?;
        if read {
            return Ok(());
        }
    }
}

// Results that come late.

#[test]
fn a_cancelled_project_does_not_replace_the_open_scene() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let (mut app, id) = local(&dir.path().join("data"))?;
    app.open_path(project(dir.path(), "Other")?);
    app.task.as_ref().context("importing")?.cancel.store(true, Ordering::Relaxed);
    wait(&mut app, |app| app.task.is_none());
    assert_eq!((app.scene.title.as_str(), app.prefs.active_scene.as_deref()), ("Studio", Some(id.as_str())));
    Ok(())
}

#[test]
fn an_abandoned_project_leaves_the_next_task_alone() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let (mut app, _) = local(&dir.path().join("data"))?;
    app.open_path(project(dir.path(), "Other")?);
    // The second press of Cancel lets go of the task; the next one starts.
    app.task.take().context("importing")?.cancel.store(true, Ordering::Relaxed);
    let next = app.begin("task.exportingMix");
    opened(&app)?;
    app.process_events();
    assert!(app.task.as_ref().is_some_and(|task| Arc::ptr_eq(&task.cancel, &next)), "The export lost its progress and Cancel");
    assert_eq!(app.scene.title, "Studio");
    Ok(())
}

#[test]
fn an_opened_project_becomes_the_scene_and_the_previous_one_stays_in_the_library() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let (mut app, id) = local(&dir.path().join("data"))?;
    recaption(&mut app, "Kept")?;
    app.open_path(project(dir.path(), "Other")?);
    // While it opens, another file is not taken.
    app.open_path(dir.path().join("missing.dubline"));
    wait(&mut app, |app| app.task.is_none());
    assert_eq!(app.scene.title, "Other");
    assert_eq!(caption(&app, &id)?, "Kept");
    let opened = app.prefs.active_scene.clone().context("scene")?;
    assert_eq!(app.library.read(&opened)?.scene.title, "Other");
    // A broken file changes nothing and says so.
    let broken = dir.path().join("broken.dubline");
    fs::write(&broken, b"not a project")?;
    app.open_path(broken);
    wait(&mut app, |app| app.task.is_none());
    assert!(app.error && app.scene.title == "Other");
    assert_eq!(app.prefs.active_scene, Some(opened));
    Ok(())
}

#[test]
fn a_local_video_prepared_for_an_earlier_scene_is_dropped() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let (host, mut app) = joined_room(dir.path())?;
    let open = |app: &mut Studio, episode: &str| {
        host.set_sessions(Vec::new(), Some(episode.into()));
        let mut snapshot = host.snapshot();
        snapshot.scene.media.video = Some(format!("media/{episode}.mp4"));
        app.take_snapshot(snapshot);
    };
    open(&mut app, "episode-a");
    app.begin("task.preparingVideo");
    open(&mut app, "episode-b");
    app.events.send(Event::LocalVideo(Ok(dir.path().join("better-episode-a.mp4"))))?;
    app.process_events();
    assert_eq!(app.local_video, None);
    Ok(())
}

#[test]
fn a_local_video_stands_in_until_it_is_cleared_or_the_scene_changes() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let (mut app, _) = local(dir.path())?;
    let before = app.scene.clone();
    let video = dir.path().join("better.mp4");
    app.begin("task.preparingVideo");
    app.events.send(Event::LocalVideo(Ok(video.clone())))?;
    app.process_events();
    assert!(app.task.is_none());
    assert_eq!(app.local_video.as_ref(), Some(&video));
    assert!(app.scene == before, "Only this participant's picture changes");
    app.set_local_video(None);
    assert!(app.local_video.is_none());
    app.set_local_video(Some(video));
    app.new_scene(SceneKind::Free)?;
    assert!(app.local_video.is_none());
    // A file that could not be prepared leaves the picture alone.
    app.events.send(Event::LocalVideo(Err(anyhow::anyhow!("no picture"))))?;
    app.process_events();
    assert!(app.error && app.local_video.is_none());
    Ok(())
}

// Updates. The setup given here is missing, so nothing is ever started.

#[test]
fn a_cancelled_update_is_not_installed() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let (mut app, _) = local(dir.path())?;
    let cancelled = app.begin("task.downloadingUpdate");
    cancelled.store(true, Ordering::Relaxed);
    app.task = None;
    let next = app.begin("task.exportingMix");
    app.events.send(Event::TaskResult(cancelled, Box::new(Event::UpdateReady(Ok(dir.path().join("Setup.exe"))))))?;
    app.process_events();
    assert!(!app.error, "The studio tried to start the setup: {}", app.status);
    assert!(app.task.as_ref().is_some_and(|task| Arc::ptr_eq(&task.cancel, &next)));
    Ok(())
}

#[test]
fn an_update_waits_while_the_scene_cannot_be_saved() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let (mut app, _) = local(dir.path())?;
    recaption(&mut app, "Unsaved")?;
    block(&app)?;
    let reason = format!("{:#}", app.persist().expect_err("the scenes folder is blocked"));
    app.events.send(Event::UpdateReady(Ok(dir.path().join("Setup.exe"))))?;
    app.process_events();
    assert!(app.error && !app.close_confirmed);
    assert_eq!(app.status, reason, "The save stops the update, before the setup starts");
    // With the disk back, a setup that cannot start leaves the studio open as well.
    unblock(&app)?;
    app.events.send(Event::UpdateReady(Ok(dir.path().join("Setup.exe"))))?;
    app.process_events();
    assert!(app.error && !app.close_confirmed && app.status != reason);
    Ok(())
}

#[test]
fn a_cancelled_task_ends_when_its_result_comes() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let (mut app, _) = local(dir.path())?;
    app.launch_after_open = true;
    let cancel = app.begin("task.preparingVideo");
    cancel.store(true, Ordering::Relaxed);
    let video = dir.path().join("better.mp4");
    app.job(move || Event::LocalVideo(Ok(video)));
    wait(&mut app, |app| app.task.is_none());
    assert!(app.local_video.is_none() && !app.launch_after_open && !app.error);
    assert_eq!(app.status, app.prefs.locale.tr("media.transfer.state.cancelled"));
    Ok(())
}

#[test]
fn a_room_asked_for_a_project_is_not_opened_for_a_later_one() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let (mut app, _) = local(&dir.path().join("data"))?;
    // Refused because something else runs.
    app.begin("task.exportingMix");
    app.launch_after_open = true;
    app.open_path(project(dir.path(), "Refused")?);
    assert!(!app.launch_after_open && !toast(&app).is_empty());
    app.task = None;
    // Subtitles go to the open scene, which nobody asked to share.
    let subtitles = dir.path().join("lines.srt");
    fs::write(&subtitles, "1\n00:00:01,000 --> 00:00:02,000\nHello\n")?;
    app.launch_after_open = true;
    app.open_path(subtitles);
    assert!(!app.launch_after_open);
    app.task = None;
    app.open_path(project(dir.path(), "Alone")?);
    wait(&mut app, |app| app.task.is_none());
    assert!(app.scene.title == "Alone" && app.local());
    Ok(())
}

#[test]
fn a_finished_update_asks_before_it_closes_unfinished_work() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let (mut app, _) = local(dir.path())?;
    let line = app.scene.lines[0].clone();
    app.remember_line_draft(&line, line.clone(), Line { caption: "Typed".into(), ..line.clone() });
    let setup = dir.path().join("Setup.exe");
    app.events.send(Event::UpdateReady(Ok(setup.clone())))?;
    app.process_events();
    let prompt = app.prompt.take().context("a question")?;
    assert!(prompt.danger && prompt.title.contains(app.prefs.locale.tr("editor.unsavedDrafts")), "{}", prompt.title);
    assert!(prompt.action == prompt::PromptAction::InstallUpdate(setup));
    assert!(!app.error && !app.close_confirmed, "Nothing was started");
    Ok(())
}

// Joining during local work.

/// Bob joins the way the connection dialog does: the room arrives as the result of a task.
pub(super) fn join_result(app: &mut Studio, host: &Host) -> Result<()> {
    app.invite_input = host.invite("127.0.0.1");
    let guest = Guest::join(&app.invite_input, &host.code, "Bob")?;
    let snapshot = guest.poll(0)?.context("snapshot")?;
    let attempt = app.begin("task.joiningRoom");
    app.events.send(Event::Joined(attempt, Ok((guest, snapshot))))?;
    app.process_events();
    assert!(app.guest());
    Ok(())
}

#[test]
fn an_edit_made_just_before_joining_is_there_after_leaving() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let (mut app, id) = local(&dir.path().join("guest"))?;
    let host = Host::start(0, "Alice".into(), scene(), Store::new(dir.path().join("host"))?)?;
    recaption(&mut app, "Just typed")?;
    join_result(&mut app, &host)?;
    app.save_pending(true);
    app.leave_room();
    assert_eq!(app.scene.lines[0].caption, "Just typed");
    assert_eq!(caption(&app, &id)?, "Just typed");
    Ok(())
}

#[test]
fn a_file_arriving_while_recording_keeps_the_playhead_and_only_releases_its_waveform() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let (_host, mut app) = joined_room(dir.path())?;
    let key = "recordings/waiting.wav";
    let other = "recordings/another.wav";
    assert!(app.wave(key).is_none() && app.wave(other).is_none());
    assert!(matches!(app.wave_state(key), Some(waves::WaveState::Waiting)));
    let serial = app.transport.serial;
    let cancel = Arc::new(AtomicBool::new(false));
    app.transport.arming = Some((RecordTarget::Line(1), cancel.clone()));
    app.transport.position = 1.2;
    app.transport.range = Some((1., 2.));
    let progress = live::Progress {
        transfer: crate::room::SyncProgress { files_total: 2, files_done: 1, ..Default::default() },
        installed: Some(key.to_owned()),
        started: Instant::now(),
    };
    app.events.send(Event::Download(app.guest_generation, Some(progress)))?;
    app.process_events();
    assert!(app.wave_state(key).is_none());
    assert!(matches!(app.wave_state(other), Some(waves::WaveState::Waiting)));
    assert_eq!(app.transport.position, 1.2);
    assert_eq!(app.transport.range, Some((1., 2.)));
    assert_eq!(app.transport.serial, serial);
    assert!(app.transport.arming.is_some() && !cancel.load(Ordering::Relaxed));
    Ok(())
}

#[test]
fn a_scene_that_cannot_be_saved_keeps_the_guest_out() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let (mut app, _) = local(&dir.path().join("guest"))?;
    let host = Host::start(0, "Alice".into(), scene(), Store::new(dir.path().join("host"))?)?;
    recaption(&mut app, "Unsaved")?;
    block(&app)?;
    let guest = Guest::join(&host.invite("127.0.0.1"), &host.code, "Bob")?;
    let snapshot = guest.poll(0)?.context("snapshot")?;
    let attempt = app.begin("task.joiningRoom");
    app.events.send(Event::Joined(attempt, Ok((guest, snapshot))))?;
    app.process_events();
    assert!(app.local() && app.error && app.task.is_none());
    assert_eq!(app.scene.lines[0].caption, "Unsaved");
    let deadline = Instant::now() + Duration::from_secs(10);
    while host.snapshot().participants.len() > 1 {
        assert!(Instant::now() < deadline, "Bob is still in the room");
        std::thread::sleep(Duration::from_millis(5));
    }
    Ok(())
}

#[test]
fn a_recording_being_prepared_when_a_room_opens_never_starts_there() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let (mut app, _) = local(&dir.path().join("guest"))?;
    let host = Host::start(0, "Alice".into(), scene(), Store::new(dir.path().join("host"))?)?;
    host.set_sessions(Vec::new(), Some("episode".into()));
    app.select(1, false);
    let cancel = Arc::new(AtomicBool::new(false));
    app.transport.arming = Some((RecordTarget::Line(1), cancel.clone()));
    let serial = app.transport.serial;
    join_result(&mut app, &host)?;
    assert!(app.transport.arming.is_none() && cancel.load(Ordering::Relaxed));
    app.events.send(Event::RecordMix(serial, Err(anyhow::anyhow!("late"))))?;
    app.process_events();
    assert!(app.recording.is_none() && !app.error);
    Ok(())
}

#[test]
fn a_mix_ready_too_late_does_not_start_the_recording() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let cancelled = |app: &mut Studio, target: RecordTarget, case: &str| {
        app.status.clear();
        app.transport.arming = Some((target, Arc::default()));
        app.recording_ready(Err(anyhow::anyhow!("no mix")));
        assert_eq!(app.status, app.prefs.locale.tr("record.prepareCancelled"), "{case}");
        assert!(app.recording.is_none() && app.transport.arming.is_none(), "{case}");
    };
    let (mut app, _) = local(&dir.path().join("local"))?;
    app.select(1, false);
    app.begin("task.exportingMix");
    cancelled(&mut app, RecordTarget::Line(1), "a task started");
    app.task = None;
    app.background.hidden = true;
    cancelled(&mut app, RecordTarget::Line(1), "the window was hidden");
    app.background.hidden = false;
    app.select(2, false);
    cancelled(&mut app, RecordTarget::Line(1), "another line is selected");
    app.select(1, false);
    app.scene.editor_mode = EditorMode::Edit;
    cancelled(&mut app, RecordTarget::Line(1), "the scene went to Edit mode");
    app.new_scene(SceneKind::Free)?;
    app.transport.position = 2.0;
    cancelled(&mut app, RecordTarget::Free(None, 1.0), "the playhead moved");
    // In a room: a screening, or the role given to somebody else.
    let (host, mut app) = joined_room(&dir.path().join("room"))?;
    app.select(1, false);
    app.watch = Some(Watch { serial: 1, playing: true, position: 0.0, rate: 1.0, at: u64::MAX, by: "Alice".into() });
    cancelled(&mut app, RecordTarget::Line(1), "a screening began");
    app.watch = None;
    joined(&mut app).guest.edit(Edit::ClaimRole { role: "Narrator".into(), release: true })?;
    app.take_snapshot(host.snapshot());
    cancelled(&mut app, RecordTarget::Line(1), "the role is no longer theirs");
    Ok(())
}

// The way of takes and edits to the host.

#[test]
fn a_take_without_its_recording_does_not_hold_back_the_next_one() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let (host, mut app) = joined_room(dir.path())?;
    let first = queue_take(&mut app, 1)?;
    let second = queue_take(&mut app, 2)?;
    let lost = app.pending.get(&first).and_then(|entry| entry.take.asset.clone()).context("recording")?;
    fs::remove_file(app.store.path(&lost)?)?;
    for _ in 0..6 {
        app.send_pending(true);
        wait(&mut app, |app| app.upload_in_flight.is_none());
    }
    assert!(app.pending.get(&first).is_some(), "The person decides what happens to it");
    assert_eq!(host.snapshot().scene.lines[1].take.upload_id, Some(second), "Tried in vain {} times", app.upload_failures);
    Ok(())
}

#[test]
fn a_damaged_line_take_can_be_restored_after_the_next_take_arrives() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let (host, mut app) = joined_room(dir.path())?;
    let first = queue_take(&mut app, 1)?;
    let second = queue_take(&mut app, 2)?;
    restore_damaged_upload(&host, &mut app, &first, &second, b"RIFF bad recording")?;
    let lines = host.snapshot().scene.lines;
    assert_eq!(lines[0].take.upload_id, Some(first));
    assert_eq!(lines[1].take.upload_id, Some(second));
    assert!(lines.iter().all(|line| line.take_history.is_empty()));
    Ok(())
}

#[test]
fn an_empty_free_clip_can_be_restored_after_the_next_clip_arrives() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut scene = Scene::with_kind("Free".into(), SceneKind::Free);
    scene.tracks = vec![model::FreeTrack::new("a".into(), "A".into())];
    let host = Host::start(0, "Alice".into(), scene, Store::new(dir.path().join("host"))?)?;
    let mut app = studio(&dir.path().join("guest"))?;
    app.invite_input = host.invite("127.0.0.1");
    let guest = Guest::join(&app.invite_input, &host.code, "Bob")?;
    app.session = Session::Joined(Box::new(GuestSession::new(guest)));
    app.take_snapshot(host.snapshot());
    let mut queue_clip = |at| -> Result<String> {
        let asset = super::reliability_tests::recording(&app.store)?;
        let id = Uuid::new_v4().to_string();
        let clip = free::recorded_clip("a", asset, 0.1, at, "Bob", Some(id.clone()), None);
        let entry = app.pending_clip_entry(clip, Take::default(), None);
        app.pending.push(entry, None)?;
        Ok(id)
    };
    let first = queue_clip(1.0)?;
    let second = queue_clip(3.0)?;
    restore_damaged_upload(&host, &mut app, &first, &second, b"")?;
    let clips = host.snapshot().scene.clips;
    assert_eq!(clips.len(), 2);
    for id in [first, second] {
        assert!(clips.iter().any(|clip| clip.upload_id.as_ref() == Some(&id)));
    }
    Ok(())
}

fn restore_damaged_upload(host: &Host, app: &mut Studio, first: &str, second: &str, damaged: &[u8]) -> Result<()> {
    let first_item = app.pending.get(first).context("first")?.clone();
    let second_item = app.pending.get(second).context("second")?.clone();
    let path = app.store.path(first_item.take.asset.as_deref().context("recording")?)?;
    let original = fs::read(&path)?;
    fs::write(&path, damaged)?;
    app.send_pending(true);
    wait(app, |app| app.upload_in_flight.is_none());
    assert_eq!(app.upload_failures, 0);
    assert_eq!(fs::read(&path)?, damaged);
    // The reason survives a restart. The normal automatic tick skips the held entry.
    app.pending = crate::recovery::PendingTakes::open(&app.data_dir);
    assert_eq!(app.pending.get(first).and_then(|item| item.held.as_deref()), Some("unsent.damaged"));
    app.send_pending(false);
    assert_eq!(app.upload_in_flight.as_deref(), Some(second));
    wait(app, |app| app.upload_in_flight.is_none());
    let scene = host.snapshot().scene;
    assert!(!first_item.installed_in(&scene) && second_item.installed_in(&scene));
    fs::write(&path, original)?;
    app.retry_unsent(first);
    wait(app, |app| app.upload_in_flight.is_none());
    assert!(first_item.installed_in(&host.snapshot().scene));
    assert!(app.pending.is_empty() && crate::recovery::PendingTakes::open(&app.data_dir).is_empty());
    Ok(())
}

#[test]
fn a_truncated_wav_header_or_payload_is_damaged_even_if_the_file_exists() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let store = Store::new(dir.path().to_owned())?;
    let key = super::reliability_tests::recording(&store)?;
    let path = store.path(&key)?;
    let bytes = fs::read(&path)?;
    for len in [0, 8, 44, bytes.len() - 1] {
        fs::write(&path, &bytes[..len])?;
        let error = recording_here(&store, Some(&key)).expect_err("truncated");
        assert!(matches!(error.downcast_ref::<RecordingProblem>(), Some(RecordingProblem::Damaged)), "{len}: {error}");
    }
    Ok(())
}

#[test]
fn recordings_are_looked_for_in_the_upload_job_only() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let (_host, mut app) = joined_room(dir.path())?;
    let id = queue_take(&mut app, 1)?;
    let held = |app: &Studio| app.pending.get(&id).and_then(|entry| entry.held.clone());
    let lost = app.pending.get(&id).and_then(|entry| entry.take.asset.clone()).context("recording")?;
    fs::remove_file(app.store.path(&lost)?)?;
    // The window never waits for the project folder, which may be a share that went away.
    app.send_pending(true);
    assert_eq!((app.upload_in_flight.as_deref(), held(&app)), (Some(id.as_str()), None));
    wait(&mut app, |app| app.upload_in_flight.is_none());
    assert_eq!(held(&app).as_deref(), Some("unsent.missing"));
    assert_eq!(app.upload_failures, 0);
    // While the whole folder is away its takes only wait.
    app.pending.update(&id, |item| item.held = None)?;
    app.storage_problem = Some("away".into());
    app.send_pending(true);
    wait(&mut app, |app| app.upload_in_flight.is_none());
    assert_eq!((held(&app), app.upload_failures), (None, 1));
    app.storage_problem = None;
    let root = app.store.root().to_path_buf();
    let deadline = Instant::now() + Duration::from_secs(10);
    while let Err(error) = fs::rename(&root, root.with_extension("aside")) {
        anyhow::ensure!(Instant::now() < deadline, "{error}");
        std::thread::sleep(Duration::from_millis(5));
    }
    app.send_pending(true);
    wait(&mut app, |app| app.upload_in_flight.is_none());
    assert_eq!((held(&app), app.upload_failures), (None, 2));
    Ok(())
}

#[test]
fn a_recording_mark_left_by_a_crash_does_not_come_back_with_the_guest() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let host = Host::start(0, "Alice".into(), scene(), Store::new(dir.path().join("host"))?)?;
    host.set_sessions(Vec::new(), Some("episode".into()));
    let data = dir.path().join("guest");
    let mut app = studio(&data)?;
    enter(&mut app, &host)?;
    // The connection is down when the recording starts, and the app ends without a word.
    joined(&mut app).edit_in_flight = true;
    app.edit_room(Edit::Recording(Some(1)));
    joined(&mut app).guest.leave()?;
    drop(app);
    let (mut app, _recorder) = super::tray_tests::studio(&data, "Bob")?;
    app.prefs.output = NO_DEVICE.into();
    let mut frame = eframe::Frame::_new_kittest();
    join_result(&mut app, &host)?;
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut settled = 0;
    while settled < 20 {
        assert!(Instant::now() < deadline, "timed out");
        super::tray_tests::tick(&mut app, &mut frame);
        std::thread::sleep(Duration::from_millis(5));
        settled = if app.session.queued_edits() == 0 { settled + 1 } else { 0 };
    }
    assert!(app.recording.is_none());
    assert_eq!(host.snapshot().signals.recording.get("Bob"), None);
    Ok(())
}

// A microphone that goes away.

/// A recording in progress of a tenth of a second, on the Free track or else the first line.
fn record(app: &mut Studio, free: Option<String>, unplugged: bool) -> Result<()> {
    let block: Vec<f32> = (0..480).map(|index| if index % 48 < 24 { 0.2 } else { -0.2 }).collect();
    let (key, input) = Capture::without_microphone(&app.store, vec![block; 10], unplugged)?;
    let previous = app.scene.lines.first().and_then(|line| line.take.id.clone());
    app.recording = Some(Recording { key, input, monitor: None, line: 1, free, previous, start: 1.0, stop: 600.0, clock: Instant::now(), cues: Arc::default() });
    Ok(())
}

#[test]
fn a_microphone_lost_before_the_first_block_preserves_the_previous_take() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let (mut app, _recorder) = super::tray_tests::studio(&dir.path().join("local"), "Bob")?;
    app.prefs.output = NO_DEVICE.into();
    app.switch_document(Uuid::new_v4().to_string(), scene(), Vec::new())?;
    record(&mut app, None, false)?;
    app.stop_recording();
    let previous = app.scene.lines[0].take.clone();
    assert!(previous.asset.is_some());
    let (key, input) = Capture::without_microphone(&app.store, vec![], true)?;
    app.recording = Some(Recording {
        key, input, monitor: None, line: 1, free: None, previous: previous.id.clone(),
        start: 1.0, stop: 600.0, clock: Instant::now(), cues: Arc::default(),
    });
    super::tray_tests::tick(&mut app, &mut eframe::Frame::_new_kittest());
    assert!(app.recording.is_none());
    assert_eq!(app.scene.lines[0].take, previous);
    assert_eq!(toast(&app), app.prefs.locale.tr("record.noInput"));
    Ok(())
}

#[test]
fn a_lost_microphone_ends_the_recording_and_keeps_it() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let (mut app, _recorder) = super::tray_tests::studio(&dir.path().join("local"), "Bob")?;
    app.prefs.output = NO_DEVICE.into();
    app.switch_document(Uuid::new_v4().to_string(), scene(), Vec::new())?;
    let interrupted = app.prefs.locale.tr("status.takeSavedInterrupted");
    let mut frame = eframe::Frame::_new_kittest();
    record(&mut app, None, false)?;
    super::tray_tests::tick(&mut app, &mut frame);
    assert!(app.recording.is_some(), "A working microphone records on");
    app.stop_recording();
    assert_eq!(toast(&app), app.prefs.locale.tr("status.takeSaved"));
    record(&mut app, None, true)?;
    super::tray_tests::tick(&mut app, &mut frame);
    assert!(app.recording.is_none());
    assert_eq!(app.scene.lines[0].take.duration, Some(0.1));
    assert_eq!(toast(&app), interrupted);
    // A guest hears of it as well, and the host gets what there is.
    let (host, mut app) = joined_room(&dir.path().join("room"))?;
    record(&mut app, None, true)?;
    app.stop_recording();
    assert_eq!(toast(&app), interrupted);
    wait(&mut app, |app| app.upload_in_flight.is_none());
    assert_eq!(host.snapshot().scene.lines[0].take.duration, Some(0.1));
    assert_eq!(toast(&app), interrupted, "Sending it does not hide the news");
    // So does one who records in a Free scene.
    let mut free = Scene::with_kind("Free".into(), SceneKind::Free);
    free.tracks = vec![model::FreeTrack::new("a".into(), "A".into())];
    let host = Host::start(0, "Alice".into(), free, Store::new(dir.path().join("free-host"))?)?;
    let mut app = studio(&dir.path().join("free"))?;
    app.launching = false;
    app.invite_input = host.invite("127.0.0.1");
    app.session = Session::Joined(Box::new(GuestSession::new(Guest::join(&app.invite_input, &host.code, "Bob")?)));
    app.take_snapshot(host.snapshot());
    record(&mut app, Some("a".into()), true)?;
    app.stop_recording();
    assert_eq!(toast(&app), interrupted);
    wait(&mut app, |app| app.upload_in_flight.is_none());
    assert_eq!(host.snapshot().scene.clips.len(), 1);
    Ok(())
}

// Saving.

#[test]
fn a_scene_the_disk_refused_is_reported_and_saved_with_the_next_edit() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let (mut app, id) = local(dir.path())?;
    block(&app)?;
    recaption(&mut app, "First")?;
    app.save_pending(false);
    assert!(!app.error && app.unsaved.is_some(), "Edits in quick succession share one write");
    app.save_pending(true);
    assert!(app.error && !toast(&app).is_empty() && app.save_failed.get());
    unblock(&app)?;
    recaption(&mut app, "Second")?;
    app.save_pending(true);
    assert!(!app.save_failed.get());
    assert_eq!(caption(&app, &id)?, "Second");
    Ok(())
}

#[test]
fn a_failed_autosave_is_tried_again() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let (mut app, id) = local(dir.path())?;
    block(&app)?;
    recaption(&mut app, "Kept")?;
    app.save_pending(true);
    assert!(app.save_failed.get());
    unblock(&app)?;
    // Long after the failure.
    app.unsaved = app.unsaved.map(|since| since.checked_sub(Duration::from_secs(600)).unwrap_or(since));
    app.save_pending(false);
    assert_eq!(caption(&app, &id)?, "Kept");
    Ok(())
}

#[test]
fn a_disk_that_keeps_refusing_is_reported_once() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let (mut app, _) = local(dir.path())?;
    block(&app)?;
    recaption(&mut app, "Kept")?;
    app.save_pending(true);
    assert!(app.error);
    app.error = false;
    app.save_pending(false);
    assert!(app.unsaved.is_some_and(|since| since.elapsed() < SAVE_RETRY), "The next try comes later");
    app.unsaved = Instant::now().checked_sub(SAVE_RETRY);
    app.save_pending(false);
    assert!(app.save_failed.get() && app.unsaved.is_some() && !app.error);
    Ok(())
}

#[test]
fn the_close_question_names_each_reason_to_stay() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let (mut app, _recorder) = super::tray_tests::studio(&dir.path().join("local"), "Bob")?;
    app.prefs.tray.close = notify::CloseAction::Quit;
    app.prefs.output = NO_DEVICE.into();
    app.switch_document(Uuid::new_v4().to_string(), scene(), Vec::new())?;
    let lang = app.prefs.locale;
    let mut frame = eframe::Frame::_new_kittest();
    // The reasons the question gives; none when the window simply closes.
    let mut asked = |app: &mut Studio| -> Option<String> {
        let commands = super::tray_tests::close(app, &mut frame);
        let prompt = app.prompt.take();
        assert_eq!(prompt.is_some(), commands.contains(&egui::ViewportCommand::CancelClose), "{commands:?}");
        prompt.map(|prompt| {
            assert!(prompt.danger && prompt.action == prompt::PromptAction::CloseAnyway);
            prompt.title.strip_suffix(&format!("\n\n{}", lang.tr("unload.closeAnyway"))).expect("the question").to_owned()
        })
    };
    let expect = |key: &str| Some(lang.tr_or(key).to_owned());
    assert_eq!(asked(&mut app), None);
    let line = app.scene.lines[0].clone();
    app.remember_line_draft(&line, line.clone(), Line { caption: "Typed".into(), ..line.clone() });
    assert_eq!(asked(&mut app), expect("editor.unsavedDrafts"));
    app.line_drafts.clear();
    app.retake_dirty = Some(Instant::now());
    assert_eq!(asked(&mut app), expect("editor.unsavedDrafts"));
    app.retake_dirty = None;
    app.begin("task.exportingMix");
    assert_eq!(asked(&mut app), expect("unload.pendingTakes"));
    app.task = None;
    app.upload_in_flight = Some("upload".into());
    assert_eq!(asked(&mut app), expect("unload.pendingTakes"));
    app.upload_in_flight = None;
    recaption(&mut app, "Unsaved")?;
    block(&app)?;
    assert_eq!(asked(&mut app), expect("unload.saveFailed"));
    unblock(&app)?;
    assert_eq!(asked(&mut app), None, "Saved on this try");
    // In a room: takes and edits the host does not have yet.
    let host = Host::start(0, "Alice".into(), scene(), Store::new(dir.path().join("host"))?)?;
    enter(&mut app, &host)?;
    assert_eq!(asked(&mut app), None);
    host.apply(Edit::SetEditMode(true))?;
    app.take_snapshot(host.snapshot());
    let id = queue_take(&mut app, 1)?;
    assert_eq!(asked(&mut app), expect("unload.pendingTakes"));
    app.pending.remove(&id);
    joined(&mut app).edit_in_flight = true;
    app.edit_room(Edit::Chat("Later".into()));
    assert_eq!(asked(&mut app), Some(lang.tf("unload.pendingEdits", &[("n", &1)])));
    Ok(())
}

// Starting.

#[test]
fn a_start_with_an_unreadable_scene_says_so() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let (app, id) = local(dir.path())?;
    app.save_prefs()?;
    let file = app.store.root().join("scenes").join(format!("{id}.json"));
    drop(app);
    fs::write(&file, b"{\"scene\":")?;
    let app = Studio::new_at(Context::default(), "test".into(), None, dir.path().to_path_buf())?;
    assert!(app.scene.lines.is_empty());
    assert!(file.exists(), "The damaged file stays for a rescue");
    assert!(app.error || !toast(&app).is_empty(), "Nothing tells the person where the scene went");
    Ok(())
}

#[test]
fn an_unreadable_scene_is_opened_again_once_it_can_be_read() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let (app, id) = local(dir.path())?;
    app.save_prefs()?;
    let file = app.store.root().join("scenes").join(format!("{id}.json"));
    drop(app);
    let whole = fs::read(&file)?;
    fs::write(&file, b"{\"scene\":")?;
    let start = || Studio::new_at(Context::default(), "test".into(), None, dir.path().to_path_buf());
    let mut app = start()?;
    app.save_pending(true);
    app.persist()?;
    drop(app);
    assert_eq!(fs::read(&file)?, b"{\"scene\":", "Nothing is written over it");
    fs::write(&file, whole)?;
    let app = start()?;
    assert_eq!((app.scene.title.as_str(), app.prefs.active_scene.as_deref()), ("Studio", Some(id.as_str())));
    drop(app);
    // A scene made meanwhile is the one to open next.
    fs::write(&file, b"{\"scene\":")?;
    let mut app = start()?;
    app.new_scene(SceneKind::Free)?;
    let made = app.prefs.active_scene.clone();
    drop(app);
    let app = start()?;
    assert_eq!(app.prefs.active_scene, made);
    // A scene without a file is no loss to speak of.
    fs::remove_file(app.store.root().join("scenes").join(format!("{}.json", made.context("scene")?)))?;
    drop(app);
    assert!(!start()?.error);
    Ok(())
}

#[test]
fn a_project_opened_at_launch_opens_although_a_storage_move_is_waiting() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let data = dir.path().join("data");
    let (mut app, _) = local(&data)?;
    app.prefs.pending_workspace = Some(dir.path().join("New place"));
    app.save_prefs()?;
    drop(app);
    let opened = project(dir.path(), "Other")?;
    let mut app = Studio::new_at(Context::default(), "test".into(), Some(opened), data)?;
    // A real move takes far longer than opening a project: let the project come first.
    let mut held = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(3);
    let arrived = |held: &[Event]| {
        (held.iter().any(brings_scene), held.iter().any(|event| matches!(event, Event::WorkspaceCopied(_))))
    };
    while !(arrived(&held).0 && (arrived(&held).1 || !app.workspace_moving)) && Instant::now() < deadline {
        held.extend(app.queue.recv_timeout(Duration::from_millis(50)));
    }
    held.sort_by_key(|event| matches!(event, Event::WorkspaceCopied(_)));
    for event in held {
        app.events.send(event)?;
    }
    wait(&mut app, |app| app.task.is_none() && !app.workspace_moving && app.queue.is_empty());
    assert_eq!(app.scene.title, "Other");
    Ok(())
}

// Project folders.

#[test]
fn another_project_folder_opens_its_newest_scene_and_keeps_the_old_folder() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let data = dir.path().join("data");
    let (mut app, id) = local(&data)?;
    let old = app.store.root().to_path_buf();
    recaption(&mut app, "Last edit")?;
    let unsent = queue_take(&mut app, 2)?;
    let sound = app.store.path(app.pending.items()[0].take.asset.as_deref().context("recording")?)?;
    let other = dir.path().join("Projects");
    let library = Library::open(&Store::new(other.clone())?)?;
    let mut newest = String::new();
    for title in ["Older", "Newest"] {
        newest = Uuid::new_v4().to_string();
        library.save(&newest, &Scene::new(title.into()), &[])?;
        let written = model::timestamp_ms();
        while model::timestamp_ms() == written {
            std::thread::sleep(Duration::from_millis(1));
        }
    }
    // Not while something else runs.
    app.begin("task.exportingMix");
    assert!(app.use_workspace(other.clone()).is_err());
    assert_eq!(app.store.root(), old);
    app.task = None;
    app.selected.insert(1);
    app.selected_role = Some("Narrator".into());
    app.draft = Some(app.scene.lines[0].clone());
    app.local_video = Some(dir.path().join("my-video.mp4"));
    let generation = app.scene_generation;
    app.use_workspace(other.clone())?;
    assert!(app.selected.is_empty() && app.selected_role.is_none() && app.draft.is_none() && app.local_video.is_none());
    assert_ne!(app.scene_generation, generation, "Work for the old scene no longer applies");
    assert_eq!((app.scene.title.as_str(), app.prefs.active_scene.as_ref()), ("Newest", Some(&newest)));
    assert_eq!(app.store.root(), other);
    assert_eq!(app.library_entries.len(), 2);
    // The old folder has the last edit, and the unsent take is neither forgotten nor deleted.
    assert_eq!(Library::open(&Store::new(old)?)?.read(&id)?.scene.lines[0].caption, "Last edit");
    assert!(app.pending.get(&unsent).is_some() && sound.exists());
    drop(app);
    let app = Studio::new_at(Context::default(), "test".into(), None, data)?;
    assert_eq!((app.scene.title.as_str(), app.store.root()), ("Newest", other.as_path()));
    Ok(())
}

#[test]
fn a_project_folder_that_cannot_be_remembered_is_not_used() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let (mut app, id) = local(&dir.path().join("data"))?;
    let waiting = dir.path().join("Later");
    app.prefs.pending_workspace = Some(waiting.clone());
    app.persist()?;
    let (old, settings) = (app.store.root().to_path_buf(), app.settings_path.clone());
    let other = dir.path().join("Projects");
    Library::open(&Store::new(other.clone())?)?.save(&Uuid::new_v4().to_string(), &Scene::new("Other".into()), &[])?;
    app.settings_path = dir.path().join("gone").join("settings.json");
    assert!(app.use_workspace(other).is_err());
    assert_eq!((app.scene.title.as_str(), app.store.root()), ("Studio", old.as_path()));
    assert_eq!((app.prefs.workspace.as_ref(), app.prefs.pending_workspace.as_ref(), app.prefs.active_scene.as_ref()), (None, Some(&waiting), Some(&id)));
    // Work goes on in the old folder.
    app.settings_path = settings;
    recaption(&mut app, "Still here")?;
    app.persist()?;
    assert_eq!(caption(&app, &id)?, "Still here");
    Ok(())
}

// The connection to the room.

#[test]
fn a_lost_connection_is_announced_once_and_so_is_its_return() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let (host, mut app) = joined_room(dir.path())?;
    let lang = app.prefs.locale;
    app.overlays.toast = None;
    for _ in 0..2 {
        app.live_event(LinkEvent::Lost("reset".into()));
    }
    assert_eq!(toast(&app), "", "A short break is not worth a word");
    app.live_event(LinkEvent::Lost("reset".into()));
    assert_eq!(toast(&app), lang.tr("conn.lost"));
    app.overlays.toast = None;
    app.live_event(LinkEvent::Lost("reset".into()));
    assert_eq!(toast(&app), "");
    assert!(app.guest() && app.offline == 4);
    app.live_event(LinkEvent::Snapshot(host.snapshot()));
    assert_eq!((toast(&app).as_str(), app.offline), (lang.tr("conn.restored"), 0));
    app.overlays.toast = None;
    app.live_event(LinkEvent::Clock { ping: 20, offset: 0 });
    assert_eq!(toast(&app), "");
    Ok(())
}

#[test]
fn the_host_clock_is_taken_at_once_and_then_smoothed() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let (_host, mut app) = joined_room(dir.path())?;
    app.live_event(LinkEvent::Clock { ping: 20, offset: 1_000 });
    assert_eq!((app.clock_offset, app.ping), (1_000, Some(20)));
    // One measurement moves the clock by a quarter of the difference.
    app.live_event(LinkEvent::Clock { ping: 400, offset: 3_000 });
    assert_eq!((app.clock_offset, app.ping), (1_500, Some(400)));
    let clock = |app: &Studio| {
        let before = model::timestamp_ms();
        let now = app.host_now();
        (before, now, model::timestamp_ms())
    };
    let (before, now, after) = clock(&app);
    assert!((before + 1_500..=after + 1_500).contains(&now), "{before} {now} {after}");
    app.leave_room();
    let (before, now, after) = clock(&app);
    assert!((before..=after).contains(&now), "Alone, the local clock counts: {before} {now} {after}");
    Ok(())
}

#[test]
fn a_removed_guest_leaves_while_an_expired_one_joins_again() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let (host, mut app) = joined_room(dir.path())?;
    joined(&mut app).guest.leave()?;
    assert!(!host.snapshot().participants.contains(&"Bob".to_owned()));
    app.live_event(LinkEvent::Ended(RoomError::Expired));
    assert!(app.guest() && !app.removed && joined(&mut app).awaiting_snapshot);
    wait(&mut app, |app| app.session.joined().is_some_and(|session| !session.polling));
    assert!(host.snapshot().participants.contains(&"Bob".to_owned()));
    app.live_event(LinkEvent::Ended(RoomError::Removed));
    assert!(app.removed && app.local() && app.launching);
    Ok(())
}

#[test]
fn a_host_without_live_sessions_is_polled() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let (host, mut app) = joined_room(dir.path())?;
    app.live_event(LinkEvent::Unsupported);
    app.poll();
    let session = joined(&mut app);
    assert!(session.link.is_none() && session.live_refused && session.polling);
    host.apply(Edit::Chat("By polling".into()))?;
    let deadline = Instant::now() + Duration::from_secs(10);
    while !app.messages.iter().any(|message| message.text == "By polling") {
        assert!(Instant::now() < deadline, "timed out");
        std::thread::sleep(Duration::from_millis(10));
        app.process_events();
        app.poll();
    }
    assert!(joined(&mut app).link.is_none());
    Ok(())
}

// Files.

#[test]
fn subtitles_join_the_scene_only_when_they_fit_the_video() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let (mut app, _) = local(dir.path())?;
    app.info = Some(VideoInfo { duration: 10.0, width: 16, height: 16, fps: 25.0, has_audio: false });
    let before = app.scene.clone();
    let cue = |start: &str, end: &str| format!("1\n00:00:{start} --> 00:00:{end}\nMia: Hello\n");
    let mut refused = |name: &str, content: Option<&[u8]>| -> Result<()> {
        let path = dir.path().join(name);
        if let Some(content) = content {
            fs::write(&path, content)?;
        }
        app.status.clear();
        app.error = false;
        app.import_subtitles(&path);
        assert!(app.error && !app.status.is_empty(), "{name} needs a message");
        assert!(app.scene == before, "{name} changed the scene");
        Ok(())
    };
    refused("late.srt", Some(cue("09,000", "10,300").as_bytes()))?;
    refused("empty.srt", Some(b""))?;
    refused("prose.srt", Some(b"Once upon a time"))?;
    refused("binary.srt", Some(&[0xff, 0xfe, 0x00, 0xd8]))?;
    refused("missing.srt", None)?;
    refused("notes.txt", Some(cue("01,000", "02,000").as_bytes()))?;
    // A quarter of a second past the picture is a rounding of the subtitle editor.
    let fitting = dir.path().join("fitting.srt");
    fs::write(&fitting, cue("09,000", "10,200"))?;
    app.error = false;
    app.scene.protect_timings = true;
    app.import_subtitles(&fitting);
    assert!(app.error && app.status == app.prefs.locale.tr("editor.timingsProtected") && app.scene.lines == before.lines);
    app.scene.protect_timings = false;
    app.error = false;
    app.import_subtitles(&fitting);
    assert!(!app.error, "{}", app.status);
    let added = app.scene.lines.last().context("line")?;
    assert_eq!((app.scene.lines.len(), added.character.as_str(), added.caption.as_str(), added.end), (3, "Mia", "Hello", 10.2));
    assert!(app.scene.roles.contains(&"Mia".to_owned()));
    Ok(())
}

#[test]
fn dropped_files_open_as_one_thing() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let (app, _) = local(dir.path())?;
    let plan = |names: &[&str]| {
        let paths: Vec<PathBuf> = names.iter().map(PathBuf::from).collect();
        app.drop_plan(&paths).map(|(key, path, subtitles)| {
            let name = |path: PathBuf| path.display().to_string();
            (key, name(path), subtitles.map(name))
        })
    };
    let one = |key: &'static str, path: &str| Some((key, path.to_owned(), None));
    assert_eq!(plan(&["a.srt", "readme.txt", "A.MKV"]), Some(("drop.videoSubtitles", "A.MKV".into(), Some("a.srt".into()))));
    assert_eq!(plan(&["a.mp4", "b.mp4"]), one("drop.video", "a.mp4"));
    // A video wins over a project, a project over subtitles.
    assert_eq!(plan(&["p.dubline", "a.mp4"]), one("drop.video", "a.mp4"));
    assert_eq!(plan(&["a.ass", "p.DUBLINE"]), one("drop.project", "p.DUBLINE"));
    assert_eq!(plan(&["pack.zip"]), one("drop.pack", "pack.zip"));
    assert_eq!(plan(&["a.vtt", "b.srt"]), one("drop.subtitles", "a.vtt"));
    assert_eq!(plan(&["readme.txt", "noextension"]), None);
    assert_eq!(plan(&[]), None);
    Ok(())
}

#[test]
fn dropped_files_wait_for_nobody_and_never_touch_a_hosts_scene() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let subtitles = dir.path().join("new.srt");
    fs::write(&subtitles, "1\n00:00:01,000 --> 00:00:02,000\nHello\n")?;
    let (mut app, _) = local(&dir.path().join("local"))?;
    app.open_dropped(vec![dir.path().join("readme.txt")]);
    assert_eq!(toast(&app), app.prefs.locale.tr("drop.unsupported"));
    let running = app.begin("task.exportingMix");
    app.open_dropped(vec![subtitles.clone()]);
    app.open_dropped(vec![project(dir.path(), "Other")?]);
    assert!(app.task.as_ref().is_some_and(|task| Arc::ptr_eq(&task.cancel, &running)));
    assert_eq!(app.scene.lines.len(), 2);
    app.task = None;
    app.open_dropped(vec![subtitles.clone()]);
    assert_eq!(app.scene.lines.len(), 3);
    let (host, mut app) = joined_room(&dir.path().join("room"))?;
    app.open_dropped(vec![subtitles]);
    assert!(app.guest() && app.session.queued_edits() == 0 && app.task.is_none());
    assert_eq!(host.snapshot().scene.lines.len(), 2);
    Ok(())
}

// Texts.

/// How many seconds local clocks are ahead of UTC on the date of `seconds`, by the rules of
/// that date rather than today's.
#[cfg(windows)]
fn offset_on_date(seconds: u64) -> Result<i64> {
    use windows::Win32::Foundation::{FILETIME, SYSTEMTIME};
    use windows::Win32::System::Time::{FileTimeToSystemTime, SystemTimeToFileTime, SystemTimeToTzSpecificLocalTime};
    let ticks = (seconds + 11_644_473_600) * 10_000_000;
    let (mut utc, mut local, mut shown) = (SYSTEMTIME::default(), SYSTEMTIME::default(), FILETIME::default());
    unsafe {
        FileTimeToSystemTime(&FILETIME { dwLowDateTime: ticks as u32, dwHighDateTime: (ticks >> 32) as u32 }, &mut utc)?;
        SystemTimeToTzSpecificLocalTime(None, &utc, &mut local)?;
        SystemTimeToFileTime(&local, &mut shown)?;
    }
    let shown = (u64::from(shown.dwHighDateTime) << 32) | u64::from(shown.dwLowDateTime);
    Ok((shown as i64 - ticks as i64) / 10_000_000)
}

#[test]
#[cfg(windows)]
fn dates_roll_over_at_midnight_leap_days_and_new_year() -> Result<()> {
    for (local, expected) in [
        (951_782_400u64, "29.02.2000 00:00"),
        (951_868_799, "29.02.2000 23:59"),
        (951_868_800, "01.03.2000 00:00"),
        (1_677_628_800, "01.03.2023 00:00"),
        (1_704_067_199, "31.12.2023 23:59"),
        (1_704_067_200, "01.01.2024 00:00"),
        (1_704_067_200 + 9 * 3_600 + 5 * 60 + 59, "01.01.2024 09:05"),
    ] {
        // This is about the calendar: today's offset from UTC may count as well as that of the date.
        let shown = [panels::local_offset(), offset_on_date(local)?].map(|offset| local_date(((local as i64 - offset) * 1000) as u64));
        assert!(shown.iter().any(|date| date == expected), "{shown:?} instead of {expected}");
    }
    Ok(())
}

#[test]
#[cfg(windows)]
fn dates_use_the_clock_of_their_own_season() -> Result<()> {
    use windows::Win32::Foundation::{FILETIME, SYSTEMTIME};
    use windows::Win32::System::Time::{FileTimeToSystemTime, SystemTimeToTzSpecificLocalTime};
    // Noon UTC in the middle of January and of July 2024.
    for seconds in [1_705_320_000u64, 1_721_044_800] {
        let ticks = (seconds + 11_644_473_600) * 10_000_000;
        let (mut utc, mut local) = (SYSTEMTIME::default(), SYSTEMTIME::default());
        unsafe {
            FileTimeToSystemTime(&FILETIME { dwLowDateTime: ticks as u32, dwHighDateTime: (ticks >> 32) as u32 }, &mut utc)?;
            SystemTimeToTzSpecificLocalTime(None, &utc, &mut local)?;
        }
        let expected = format!("{:02}.{:02}.{} {:02}:{:02}", local.wDay, local.wMonth, local.wYear, local.wHour, local.wMinute);
        assert_eq!(local_date(seconds * 1000), expected);
    }
    Ok(())
}

#[test]
fn an_undone_step_is_named_after_what_it_changed() {
    let mut before = scene();
    before.roles.push("Guest".into());
    let kind = |change: &dyn Fn(&mut Scene)| {
        let mut after = before.clone();
        change(&mut after);
        change_kind(&before, &after)
    };
    assert_eq!(kind(&|scene| scene.lines[1].take.asset = Some("recordings/a.wav".into())), "undo.kind.take");
    assert_eq!(kind(&|scene| scene.lines[0].character = "Guest".into()), "undo.kind.role");
    assert_eq!(kind(&|scene| scene.lines[0].retake_comment = Some("Louder".into())), "undo.kind.retake");
    assert_eq!(kind(&|scene| scene.lines[0].claimed_by = Some("Bob".into())), "undo.kind.line");
    assert_eq!(kind(&|scene| { scene.role_claims.insert("Guest".into(), "Bob".into()); }), "undo.kind.roles");
    assert_eq!(kind(&|scene| scene.editor_mode = EditorMode::Edit), "undo.kind.mode");
    assert_eq!(kind(&|scene| scene.media.backing = Some("media/music.wav".into())), "undo.kind.media");
    assert_eq!(kind(&|scene| scene.title = "Renamed".into()), "undo.kind.scene");
    // A recording made on a line that also moved is about the recording.
    assert_eq!(kind(&|scene| { scene.lines[0].start = 0.5; scene.lines[0].take.asset = Some("recordings/a.wav".into()); }), "undo.kind.take");
}

#[test]
fn an_ended_recording_silences_its_countdown() {
    let started = Instant::now();
    assert!(play_cues(NO_DEVICE, 5.0, 0.3, &AtomicBool::new(true)).is_ok(), "The output is not even opened");
    assert!(started.elapsed() < Duration::from_secs(4));
}

#[test]
fn a_guest_hears_the_scene_without_the_files_the_host_is_missing() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let (host, app) = joined_room(dir.path())?;
    let here = super::reliability_tests::recording(&Store::new(dir.path().join("host"))?)?;
    let mut shared = app.scene.clone();
    shared.lines[0].take.id = Some("available".into());
    shared.lines[0].take.recorded_by = Some("Alice".into());
    shared.lines[0].take.asset = Some(here.clone());
    host.replace(shared.clone(), vec![])?;
    app.session.guest().unwrap().sync(&app.store, &shared)?;
    shared.lines[1].take.asset = Some("recordings/gone.wav".into());
    (shared.media.original, shared.media.backing) = (Some("media/gone.wav".into()), Some(here.clone()));
    let heard = app.playable(shared.clone());
    assert_eq!((heard.lines[0].take.asset.as_deref(), &heard.lines[1].take.asset), (Some(here.as_str()), &None));
    assert_eq!((heard.original_audio(), heard.backing_audio()), (None, Some(here.as_str())));
    // In a scene of one's own a lost file is an error to hear about.
    let (alone, _) = local(&dir.path().join("alone"))?;
    assert_eq!(alone.playable(shared.clone()), shared);
    Ok(())
}

#[test]
fn the_last_scene_is_kept_when_its_folder_is_away_at_the_end_of_a_room() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let (mut app, id) = local(&dir.path().join("guest"))?;
    let host = Host::start(0, "Alice".into(), scene(), Store::new(dir.path().join("host"))?)?;
    join_result(&mut app, &host)?;
    block(&app)?;
    app.leave_room();
    app.save_prefs()?;
    let saved: serde_json::Value = serde_json::from_slice(&fs::read(&app.settings_path)?)?;
    assert_eq!(saved["active_scene"], id.as_str(), "status: {}", app.status);
    assert!(app.error && toast(&app).contains(&id), "The person is told which scene is away");
    // The folder is back at the next start, and so is the scene.
    unblock(&app)?;
    drop(app);
    let app = Studio::new_at(Context::default(), "test".into(), None, dir.path().join("guest"))?;
    assert_eq!((app.prefs.active_scene.as_deref(), app.scene.lines.len()), (Some(id.as_str()), 2));
    Ok(())
}

#[test]
fn an_edit_after_a_failed_save_is_saved_as_soon_as_any_other() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let (mut app, id) = local(dir.path())?;
    block(&app)?;
    recaption(&mut app, "First")?;
    app.save_pending(true);
    assert!(app.save_failed.get());
    unblock(&app)?;
    // The file was locked for a moment only; work goes on.
    recaption(&mut app, "Second")?;
    std::thread::sleep(SAVE_DELAY + Duration::from_millis(200));
    app.save_pending(false);
    assert_eq!(caption(&app, &id)?, "Second");
    Ok(())
}

#[test]
fn edits_the_disk_keeps_refusing_are_mentioned_again() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let (mut app, _) = local(dir.path())?;
    block(&app)?;
    recaption(&mut app, "First")?;
    app.save_pending(true);
    app.error = false;
    app.overlays.toast = None;
    // Ten minutes of further work, none of it on the disk.
    for minute in 0..10 {
        recaption(&mut app, &format!("Edit {minute}"))?;
        app.unsaved = Instant::now().checked_sub(Duration::from_secs(60));
        app.save_pending(false);
    }
    assert!(app.error || !toast(&app).is_empty(), "Nothing says that the last ten minutes are not saved");
    Ok(())
}

#[test]
fn a_question_of_a_room_that_ended_does_not_reach_the_local_scene() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let (mut app, _) = local(&dir.path().join("guest"))?;
    app.edit_room(Edit::SetEditMode(true));
    let host = Host::start(0, "Alice".into(), scene(), Store::new(dir.path().join("host"))?)?;
    host.apply(Edit::SetEditMode(true))?;
    join_result(&mut app, &host)?;
    // The bin of the track menu, then "Move to trash": the last question before it happens.
    app.ask(prompt::Prompt::confirm("Delete?".into(), prompt::PromptAction::TrashTrack("Narrator".into())));
    // The host removes this guest (or the room ends) while the question is open.
    app.removed_from_room();
    assert!(app.local() && app.scene.lines.len() == 2);
    if let Some(prompt) = app.prompt.take() {
        app.answer(prompt, true, false);
    }
    assert_eq!(app.scene.lines.len(), 2, "The answer deleted lines of this person's own scene");
    Ok(())
}

#[test]
fn takes_of_a_folder_away_at_the_start_do_not_hold_back_new_ones() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let (drive, data) = (dir.path().join("drive"), dir.path().join("guest"));
    let chosen = drive.join("Projects");
    fs::create_dir_all(&chosen)?;
    fs::create_dir_all(&data)?;
    let settings = serde_json::json!({ "workspace": chosen, "check_updates": false, "name": "Bob" });
    fs::write(data.join("settings.json"), settings.to_string())?;
    let start = || -> Result<Studio> {
        let mut app = Studio::new_at(Context::default(), "test".into(), None, data.clone())?;
        app.launching = false;
        app.prefs.output = NO_DEVICE.into();
        app.prefs.input = NO_DEVICE.into();
        Ok(app)
    };
    let host = Host::start(0, "Alice".into(), scene(), Store::new(dir.path().join("host"))?)?;
    let mut app = start()?;
    assert_eq!(app.store.root(), chosen.as_path());
    enter(&mut app, &host)?;
    let first = queue_take(&mut app, 1)?;
    let (guest, invite) = (joined(&mut app).guest.clone(), app.invite_input.clone());
    drop(app);
    // The next start is without the external drive: the default folder stands in.
    let deadline = Instant::now() + Duration::from_secs(10);
    while let Err(error) = fs::rename(&drive, dir.path().join("unplugged")) {
        anyhow::ensure!(Instant::now() < deadline, "{error}");
        std::thread::sleep(Duration::from_millis(5));
    }
    fs::write(&drive, b"no drive")?;
    let mut app = start()?;
    assert!(app.storage_problem.is_some() && app.store.root().is_dir());
    app.invite_input = invite;
    app.session = Session::Joined(Box::new(GuestSession::new(guest)));
    app.take_snapshot(host.snapshot());
    let second = queue_take(&mut app, 2)?;
    for _ in 0..6 {
        app.send_pending(true);
        wait(&mut app, |app| app.upload_in_flight.is_none());
    }
    assert!(app.pending.get(&first).is_some());
    assert_eq!(host.snapshot().scene.lines[1].take.upload_id, Some(second), "The new take was never sent, tried in vain {} times", app.upload_failures);
    Ok(())
}
