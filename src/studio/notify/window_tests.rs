//! The notification area and notifications, driven through whole logic passes.
use super::*;
use crate::room::{Host, LinkEvent, Message, Notice, Watch};
use crate::tray::Recorder;
use eframe::App as _;

/// A studio past the launcher whose notification area icon only records.
fn studio(dir: &Path, name: &str) -> Result<(Studio, Recorder)> {
    fs::create_dir_all(dir)?;
    fs::write(dir.join("settings.json"), serde_json::json!({ "check_updates": false, "name": name }).to_string())?;
    let mut app = Studio::new_at(Context::default(), "test".into(), None, dir.to_path_buf())?;
    app.launching = false;
    app.prefs.tray.explained = true;
    let recorder = Recorder::default();
    app.background.port = Some(Box::new(recorder.clone()));
    Ok((app, recorder))
}

/// One logic pass of a window that has the given state; returns what it asks of the window.
fn pass(app: &mut Studio, focused: bool, minimized: bool) -> Vec<egui::ViewportCommand> {
    let mut input = egui::RawInput { focused, ..egui::RawInput::default() };
    if let Some(root) = input.viewports.get_mut(&egui::ViewportId::ROOT) {
        root.focused = Some(focused);
        root.minimized = Some(minimized);
    }
    let ctx = app.ctx.clone();
    let mut frame = eframe::Frame::_new_kittest();
    let output = ctx.run_logic(&input, |ctx| app.logic(ctx, &mut frame));
    output.viewport_commands.into_values().flatten().collect()
}

fn tick(app: &mut Studio) -> Vec<egui::ViewportCommand> {
    pass(app, true, false)
}

fn notes(recorder: &Recorder) -> Vec<Note> {
    recorder.log.lock().unwrap().notes.clone()
}

/// The notifications shown since the last call.
fn news(recorder: &Recorder) -> Vec<Note> {
    std::mem::take(&mut recorder.log.lock().unwrap().notes)
}

fn click(recorder: &Recorder, event: TrayEvent) {
    recorder.log.lock().unwrap().pending.push(event);
}

/// Lets every kind notify again at once, as after a long pause.
fn rested(app: &mut Studio) {
    app.background.notifier.last.clear();
}

fn scene() -> Scene {
    let mut scene = Scene::new("Studio".into());
    scene.roles.push("Narrator".into());
    for id in [1, 2] {
        scene.lines.push(Line { id, character: "Narrator".into(), start: id as f64, end: id as f64 + 0.5, ..Line::default() });
    }
    scene
}

#[test]
fn minimizing_hides_the_window_only_when_chosen() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let (mut app, _recorder) = studio(dir.path(), "Ann")?;
    let commands = pass(&mut app, false, true);
    assert!(!app.background.hidden && !commands.contains(&egui::ViewportCommand::Visible(false)), "{commands:?}");
    app.prefs.tray.minimize = true;
    let commands = pass(&mut app, false, true);
    assert!(app.background.hidden && commands.contains(&egui::ViewportCommand::Visible(false)), "{commands:?}");
    // Without an icon the window stays on the taskbar: nothing could bring it back.
    let (mut app, _recorder) = studio(&dir.path().join("other"), "Ann")?;
    app.background.port = None;
    app.prefs.tray.minimize = true;
    pass(&mut app, false, true);
    assert!(!app.background.hidden);
    Ok(())
}

#[test]
fn one_click_brings_back_a_window_hidden_by_minimizing() -> Result<()> {
    for event in [TrayEvent::Activate, TrayEvent::Menu(menu::TOGGLE), TrayEvent::NoteClicked] {
        let dir = tempfile::tempdir()?;
        let (mut app, recorder) = studio(dir.path(), "Ann")?;
        app.prefs.tray.minimize = true;
        pass(&mut app, false, true);
        assert!(app.background.hidden);
        // The window is still minimized in the pass that handles the click.
        click(&recorder, event);
        let commands = pass(&mut app, false, true);
        assert!(commands.contains(&egui::ViewportCommand::Visible(true)), "{event:?}: {commands:?}");
        assert!(!commands.contains(&egui::ViewportCommand::Visible(false)), "{event:?} hides it again: {commands:?}");
        assert!(!app.background.hidden, "{event:?}");
        tick(&mut app);
        assert!(!app.background.hidden, "{event:?}");
    }
    Ok(())
}

#[test]
fn news_held_back_in_the_background_shows_once_its_pause_ends() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let (mut app, recorder) = studio(dir.path(), "Ann")?;
    pass(&mut app, false, false);
    for number in 1..=3 {
        app.attend(Attention { kind: Kind::Mention, title: format!("Mention {number}"), body: String::new(), target: Target::Studio });
    }
    pass(&mut app, false, false);
    assert_eq!(notes(&recorder).len(), 1, "The first shows, the rest wait");
    let last = app.background.notifier.last.get_mut(&Kind::Mention).context("shown")?;
    *last = last.checked_sub(Duration::from_secs(11)).context("clock")?;
    pass(&mut app, false, false);
    pass(&mut app, false, false);
    let summary = app.prefs.locale.tf("notify.many.mention", &[("n", &2)]);
    assert_eq!(notes(&recorder).iter().map(|note| note.title.as_str()).collect::<Vec<_>>(), ["Mention 1", summary.as_str()]);
    Ok(())
}

#[test]
fn news_held_back_in_front_shows_once_its_pause_ends() -> Result<()> {
    let dir = tempfile::tempdir()?;
    // Notifications also in front, or only in the background.
    for background_only in [false, true] {
        let (mut app, recorder) = studio(&dir.path().join(background_only.to_string()), "Ann")?;
        app.prefs.notifications.background_only = false;
        tick(&mut app);
        for number in 1..=3 {
            app.attend(Attention { kind: Kind::Mention, title: format!("Mention {number}"), body: String::new(), target: Target::Studio });
        }
        app.prefs.notifications.background_only = background_only;
        tick(&mut app);
        let last = app.background.notifier.last.get_mut(&Kind::Mention).context("shown")?;
        *last = last.checked_sub(Duration::from_secs(11)).context("clock")?;
        tick(&mut app);
        tick(&mut app);
        let summary = app.prefs.locale.tf("notify.many.mention", &[("n", &2)]);
        let expected: &[&str] = if background_only { &["Mention 1"] } else { &["Mention 1", &summary] };
        assert_eq!(notes(&recorder).iter().map(|note| note.title.as_str()).collect::<Vec<_>>(), expected);
        assert_eq!(app.background.notifier.unread, 0);
    }
    Ok(())
}

#[test]
fn room_events_notify_the_person_they_concern() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let host = Host::start(0, "Alice".into(), scene(), Store::new(dir.path().join("host"))?)?;
    let mut room = host.snapshot();
    room.participants = vec!["Alice".into(), "Ann".into(), "Bob".into()];
    room.signals.pause = 4;
    let stamp = model::timestamp_ms() + 1;
    let start = |by: &str| {
        let mut next = room.clone();
        next.signals.pause += 1;
        next.signals.pause_by = by.into();
        next.signals.watch = Some(Watch { serial: 1, playing: true, position: 0.0, rate: 1.0, at: 0, by: by.into() });
        next.scene.role_claims.insert("Narrator".into(), "Ann".into());
        next.chat.push(Message {
            author: by.into(),
            text: "cast".into(),
            stamp,
            system: Some("system.randomCast".into()),
            params: BTreeMap::from([("nick".to_owned(), by.to_owned())]),
        });
        next
    };
    let (mut app, recorder) = studio(&dir.path().join("guest"), "Ann")?;
    let lang = app.prefs.locale;
    app.hide_to_tray();
    // Everything already there when joining is no news.
    app.take_snapshot(start("Alice"));
    assert_eq!(news(&recorder), []);
    // One's own actions neither.
    let (mut app, recorder) = studio(&dir.path().join("own"), "Ann")?;
    app.hide_to_tray();
    app.take_snapshot(room.clone());
    app.take_snapshot(start("Ann"));
    assert_eq!(news(&recorder), []);
    // What others do is.
    let (mut app, recorder) = studio(&dir.path().join("other"), "Ann")?;
    app.hide_to_tray();
    app.take_snapshot(room.clone());
    app.take_snapshot(start("Alice"));
    let shown = news(&recorder);
    let cast = shown.iter().find(|note| note.title == lang.tf("notify.cast", &[("name", &"Alice")])).context("cast")?;
    assert_eq!(cast.body, lang.tf("notify.castRoles", &[("roles", &"Narrator")]));
    assert!(shown.iter().any(|note| note.title == lang.tf("notify.pause", &[("name", &"Alice")])), "{shown:?}");
    assert_eq!(shown.last().map(|note| note.title.clone()), Some(lang.tf("notify.watch", &[("name", &"Alice")])));
    assert_eq!((shown.len(), app.background.target.clone()), (3, Some(Target::Watch)));
    // The same room state again brings nothing new.
    rested(&mut app);
    app.take_snapshot(start("Alice"));
    assert_eq!(news(&recorder), []);
    Ok(())
}

#[test]
fn a_retake_request_reaches_only_its_addressee_and_opens_the_line() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let host = Host::start(0, "Alice".into(), scene(), Store::new(dir.path().join("host"))?)?;
    let mut room = host.snapshot();
    room.participants = vec!["Alice".into(), "Ann".into(), "Bob".into()];
    let request = |serial: u64, to: &str, line: u64| Notice { serial, to: to.into(), line, by: "Alice".into(), comment: "Louder".into() };
    room.signals.notices = vec![request(1, "Ann", 1)];
    let (mut app, recorder) = studio(&dir.path().join("guest"), "Ann")?;
    let lang = app.prefs.locale;
    app.hide_to_tray();
    app.take_snapshot(room.clone());
    assert_eq!(news(&recorder), [], "A request from before joining");
    room.signals.notices.push(request(2, "Bob", 1));
    app.take_snapshot(room.clone());
    assert_eq!(news(&recorder), [], "A request to somebody else");
    room.signals.notices.push(request(3, "Ann", 2));
    app.take_snapshot(room.clone());
    let shown = news(&recorder);
    assert_eq!(shown.len(), 1, "{shown:?}");
    assert_eq!(shown[0].title, lang.tf("notify.retake", &[("name", &"Alice")]));
    assert!(shown[0].body.contains("Louder") && shown[0].body.contains("Narrator"), "{}", shown[0].body);
    click(&recorder, TrayEvent::NoteClicked);
    tick(&mut app);
    assert!(!app.background.hidden && app.selected.contains(&2) && app.selected.len() == 1);
    Ok(())
}

#[test]
fn only_the_host_hears_who_joins() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let host = Host::start(0, "Alice".into(), scene(), Store::new(dir.path().join("host"))?)?;
    let alone = host.snapshot();
    let mut joined = alone.clone();
    joined.participants.push("Bob".into());
    let (mut guest, guest_notes) = studio(&dir.path().join("guest"), "Ann")?;
    guest.prefs.notifications.set(Kind::Joined, true);
    guest.hide_to_tray();
    guest.take_snapshot(alone.clone());
    guest.take_snapshot(joined.clone());
    assert_eq!(news(&guest_notes), []);
    let (mut app, recorder) = studio(&dir.path().join("app"), "Alice")?;
    let lang = app.prefs.locale;
    app.session = Session::Hosting(Box::new(HostSession::new(host)));
    app.prefs.notifications.set(Kind::Joined, true);
    app.hide_to_tray();
    app.take_snapshot(alone);
    assert_eq!(news(&recorder), [], "The host is no guest");
    app.take_snapshot(joined.clone());
    let shown = news(&recorder);
    assert_eq!(shown.len(), 1, "{shown:?}");
    assert_eq!((shown[0].title.clone(), shown[0].body.clone()), (lang.tf("notify.joined", &[("name", &"Bob")]), lang.tf("notify.online", &[("n", &2)])));
    assert_eq!(app.background.target, Some(Target::Room));
    rested(&mut app);
    app.take_snapshot(joined);
    assert_eq!(news(&recorder), [], "Bob was there already");
    Ok(())
}

#[test]
fn a_lost_connection_notifies_once_and_its_return_only_after_a_loss() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let (mut app, recorder) = studio(dir.path(), "Ann")?;
    let lang = app.prefs.locale;
    app.hide_to_tray();
    let back = || LinkEvent::Clock { ping: 20, offset: 0 };
    // A hiccup shorter than three tries says nothing, going or coming.
    app.live_event(LinkEvent::Lost("reset".into()));
    app.live_event(LinkEvent::Lost("reset".into()));
    app.live_event(back());
    assert_eq!(news(&recorder), []);
    for _ in 0..6 {
        app.live_event(LinkEvent::Lost("reset".into()));
    }
    assert_eq!(news(&recorder).iter().map(|note| note.title.as_str()).collect::<Vec<_>>(), [lang.tr("notify.lost")]);
    assert_eq!(app.background.target, Some(Target::Room));
    rested(&mut app);
    app.live_event(back());
    app.live_event(back());
    assert_eq!(news(&recorder).iter().map(|note| note.title.as_str()).collect::<Vec<_>>(), [lang.tr("notify.restored")]);
    Ok(())
}

#[test]
fn a_loss_in_a_room_that_was_left_says_nothing_in_the_next_one() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let (mut app, recorder) = studio(&dir.path().join("guest"), "Ann")?;
    let host = Host::start(0, "Alice".into(), scene(), Store::new(dir.path().join("host"))?)?;
    // The way the connection dialog does: the room arrives as the result of a task.
    let join = |app: &mut Studio, name: &str| -> Result<()> {
        app.invite_input = host.invite("127.0.0.1");
        let guest = Guest::join(&app.invite_input, &host.code, name)?;
        let snapshot = guest.poll(0)?.context("snapshot")?;
        let attempt = app.begin("task.joiningRoom");
        app.events.send(Event::Joined(attempt, Ok((guest, snapshot))))?;
        app.process_events();
        assert!(app.guest());
        Ok(())
    };
    join(&mut app, "Ann")?;
    app.hide_to_tray();
    for _ in 0..3 {
        app.live_event(LinkEvent::Lost("reset".into()));
    }
    assert_eq!(news(&recorder).len(), 1);
    app.leave_room();
    rested(&mut app);
    // The next room answers from its first heartbeat on. The host may not have noticed yet
    // that Ann left, so the name is another one.
    join(&mut app, "Ann 2")?;
    app.live_event(LinkEvent::Clock { ping: 20, offset: 0 });
    assert_eq!(news(&recorder), []);
    Ok(())
}

#[test]
fn a_removed_guest_leaves_the_room_and_is_told() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let (mut app, recorder) = studio(&dir.path().join("guest"), "Ann")?;
    let host = Host::start(0, "Alice".into(), scene(), Store::new(dir.path().join("host"))?)?;
    let guest = Guest::join(&host.invite("127.0.0.1"), &host.code, "Ann")?;
    app.session = Session::Joined(Box::new(GuestSession::new(guest)));
    app.take_snapshot(host.snapshot());
    assert!(!app.local() && !app.participants.is_empty());
    app.hide_to_tray();
    news(&recorder);
    app.live_event(LinkEvent::Ended(RoomError::Removed));
    assert!(app.local() && app.participants.is_empty() && app.removed, "The window explains it too");
    let lang = app.prefs.locale;
    assert_eq!(news(&recorder).iter().map(|note| note.title.as_str()).collect::<Vec<_>>(), [lang.tr("kicked.title")]);
    Ok(())
}

#[test]
fn a_task_says_whether_it_worked_whatever_happened_before() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let (mut app, recorder) = studio(dir.path(), "Ann")?;
    let lang = app.prefs.locale;
    app.hide_to_tray();
    let file = dir.path().join("Mix.wav");
    fs::write(&file, b"half a file")?;
    let task = lang.tr("task.exportingVideo").trim_end_matches('…');
    let cancel = app.begin("task.exportingVideo");
    app.task_output(&file);
    tick(&mut app);
    app.events.send(Event::Operation(cancel, Err(anyhow::anyhow!("The drive is gone")), false))?;
    tick(&mut app);
    let shown = news(&recorder);
    assert_eq!(shown.len(), 1, "{shown:?}");
    assert_eq!(shown[0].title, lang.tf("notify.taskFailed", &[("task", &task)]));
    assert!(shown[0].body.contains("The drive is gone"), "{}", shown[0].body);
    assert_eq!(app.background.target, Some(Target::Studio), "A failed export has no file to show");
    // The next one works.
    rested(&mut app);
    let cancel = app.begin("task.exportingVideo");
    app.task_output(&file);
    tick(&mut app);
    app.events.send(Event::Operation(cancel, Ok("Exported".into()), false))?;
    tick(&mut app);
    let shown = news(&recorder);
    assert_eq!(shown.len(), 1, "{shown:?}");
    assert_eq!(shown[0].title, lang.tf("notify.taskDone", &[("task", &task)]));
    assert!(!shown[0].body.contains("The drive is gone"), "{}", shown[0].body);
    assert_eq!(app.background.target, Some(Target::Reveal(file)));
    Ok(())
}

#[test]
fn choosing_a_good_video_after_a_bad_one_is_reported_as_done() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let (mut app, recorder) = studio(dir.path(), "Ann")?;
    let lang = app.prefs.locale;
    app.hide_to_tray();
    app.begin("task.preparingVideo");
    tick(&mut app);
    app.events.send(Event::LocalVideo(Err(anyhow::anyhow!("Damaged file"))))?;
    tick(&mut app);
    assert_eq!(news(&recorder).len(), 1);
    rested(&mut app);
    let video = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/media/h264_main.mp4");
    app.begin("task.preparingVideo");
    tick(&mut app);
    app.events.send(Event::LocalVideo(Ok(video.clone())))?;
    tick(&mut app);
    assert_eq!(app.local_video, Some(video));
    let shown = news(&recorder);
    assert_eq!(shown.len(), 1, "{shown:?}");
    let task = lang.tr("task.preparingVideo").trim_end_matches('…');
    assert_eq!((shown[0].title.clone(), app.error), (lang.tf("notify.taskDone", &[("task", &task)]), false), "{shown:?}");
    assert!(!shown[0].body.contains("Damaged file"), "{shown:?}");
    Ok(())
}

#[test]
fn the_icon_menu_hides_shows_and_leads_to_the_room() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let (mut app, recorder) = studio(dir.path(), "Alice")?;
    let lang = app.prefs.locale;
    let entry = |id: u32| {
        let state = recorder.log.lock().unwrap().state.clone().expect("icon shown");
        state.menu.iter().chain(state.menu.iter().flat_map(|entry| &entry.children)).find(|entry| entry.id == id).cloned()
    };
    tick(&mut app);
    assert_eq!(entry(menu::TOGGLE).map(|entry| entry.label), Some(lang.tr("tray.hide").into()));
    assert!(entry(menu::LEAVE).is_none(), "No room to leave");
    click(&recorder, TrayEvent::Menu(menu::TOGGLE));
    let commands = tick(&mut app);
    assert!(app.background.hidden && commands.contains(&egui::ViewportCommand::Visible(false)), "{commands:?}");
    assert_eq!(entry(menu::TOGGLE).map(|entry| entry.label), Some(lang.tr("tray.open").into()));
    click(&recorder, TrayEvent::Menu(menu::TOGGLE));
    let commands = tick(&mut app);
    assert!(!app.background.hidden && commands.contains(&egui::ViewportCommand::Visible(true)), "{commands:?}");
    // Leaving asks in the room window; the room stays open until then.
    let host = Host::start(0, "Alice".into(), scene(), Store::new(dir.path().join("host"))?)?;
    app.session = Session::Hosting(Box::new(HostSession::new(host)));
    app.hide_to_tray();
    tick(&mut app);
    assert_eq!(entry(menu::LEAVE).map(|entry| entry.label), Some(lang.tr("tray.closeRoom").into()));
    click(&recorder, TrayEvent::Menu(menu::LEAVE));
    tick(&mut app);
    assert!(!app.background.hidden && app.window == Window::Room && app.session.host().is_some());
    Ok(())
}

#[test]
fn do_not_disturb_from_the_icon_is_saved_shown_and_ends_at_its_time() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let (mut app, recorder) = studio(dir.path(), "Ann")?;
    let lang = app.prefs.locale;
    let checked = || {
        let state = recorder.log.lock().unwrap().state.clone().expect("icon shown");
        let menu = state.menu.iter().find(|entry| !entry.children.is_empty()).cloned().expect("submenu");
        let chosen: Vec<u32> = menu.children.iter().filter(|entry| entry.checked).map(|entry| entry.id).collect();
        (menu.checked, chosen, state.tooltip)
    };
    let clock = |ms: u64| {
        let minutes = (ms as i64 / 1_000 + panels::local_offset()).div_euclid(60).rem_euclid(1_440);
        format!("{:02}:{:02}", minutes / 60, minutes % 60)
    };
    assert_eq!(app.quiet_end(), None);
    for (index, choice) in Quiet::ALL.into_iter().enumerate().rev() {
        click(&recorder, TrayEvent::Menu(menu::QUIET + index as u32));
        tick(&mut app);
        let until = app.prefs.notifications.quiet_until;
        let marked = app.quiet_choice();
        // Less than an hour before 8:00 the morning may be shown as the hour it is.
        let last_hour = choice == Quiet::Morning && until.saturating_sub(model::timestamp_ms()) <= 3_600_000;
        assert!(marked == choice || last_hour && marked == Quiet::Hour, "{choice:?} shows as {marked:?}");
        let marked = menu::QUIET + Quiet::ALL.iter().position(|quiet| *quiet == marked).context("listed")? as u32;
        let (on, chosen, tooltip) = checked();
        assert_eq!((on, chosen), (choice != Quiet::Off, vec![marked]), "{choice:?}");
        let expected = match choice {
            Quiet::Off | Quiet::Manual => None,
            Quiet::Hour => Some(clock(until)),
            Quiet::Morning => Some("08:00".to_owned()),
        };
        assert_eq!(app.quiet_end(), expected, "{choice:?}");
        match (&expected, choice) {
            (Some(time), _) => assert!(tooltip.contains(&lang.tf("notify.dndUntil", &[("time", time)])), "{tooltip}"),
            (None, Quiet::Manual) => assert!(tooltip.contains(lang.tr("notify.dndOn")), "{tooltip}"),
            _ => assert!(!tooltip.contains(lang.tr("notify.dndOn")), "{tooltip}"),
        }
        let saved: serde_json::Value = serde_json::from_slice(&fs::read(dir.path().join("settings.json"))?)?;
        assert_eq!(saved["notifications"]["quiet_until"].as_u64(), Some(until), "{choice:?}");
    }
    // A time that has passed is over without being turned off.
    app.prefs.notifications.quiet_until = model::timestamp_ms() - 1;
    assert_eq!((app.quiet_end(), app.quiet_choice()), (None, Quiet::Off));
    Ok(())
}
