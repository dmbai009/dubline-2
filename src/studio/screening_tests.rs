//! Watching together as one participant's studio lives it: the countdown, the shared start,
//! the host's pauses and jumps, and the transport once the screening or the room is over.
//! Starting playback only queues the mix, and the output chosen here does not exist.
use super::flow_tests::{NO_DEVICE, join_result};
use super::reliability_tests::{recording, scene};
use super::workflow_tests::press;
use super::*;
use crate::room::WATCH_COUNTDOWN_MS;

/// The scene of these rooms has no video: it lasts ten seconds.
const LENGTH: f64 = 10.0;

/// A room of Alice's and Bob's studio in it, showing the room as it is now.
fn joined_room(dir: &Path) -> Result<(Host, Studio)> {
    let host = Host::start(0, "Alice".into(), scene(), Store::new(dir.join("host"))?)?;
    let mut app = super::reliability_tests::studio(&dir.join("guest"))?;
    app.launching = false;
    app.prefs.output = NO_DEVICE.into();
    app.invite_input = host.invite("127.0.0.1");
    let guest = Guest::join(&app.invite_input, &host.code, "Bob")?;
    app.session = Session::Joined(Box::new(GuestSession::new(guest)));
    app.take_snapshot(host.snapshot());
    Ok((host, app))
}

/// Ann's studio hosting its scene, with the watch button's edit applied and the countdown over.
fn hosted_screening(dir: &Path) -> Result<(Studio, Context)> {
    let (mut app, ctx) = super::workflow_tests::studio(dir)?;
    app.prefs.output = NO_DEVICE.into();
    app.switch_document(Uuid::new_v4().to_string(), scene(), Vec::new())?;
    app.port = 0;
    assert!(app.start_host(), "{}", app.status);
    app.edit_room(Edit::WatchStart { position: 0.0, rate: 1.0 });
    countdown_over(&mut app);
    follow(&mut app);
    assert!(app.transport.playing(), "The host starts its own screening");
    Ok((app, ctx))
}

/// Lets the countdown of the screening this studio knows end now.
fn countdown_over(app: &mut Studio) {
    let now = app.host_now();
    app.watch.as_mut().expect("a screening").at = now;
}

fn follow(app: &mut Studio) {
    let ctx = app.ctx.clone();
    app.follow_watch(&ctx);
}

/// The span of the playback that was asked for last.
fn requested_span(app: &Studio) -> Result<(f64, f64)> {
    let serial = app.transport.serial;
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        if let Event::Output { serial: answered, from, until, .. } = app.queue.recv_timeout(left).context("No playback was requested")?
            && answered == serial
        {
            return Ok((from, until));
        }
    }
}

/// Whether `value` is `expected` or as much further as a screening at `rate` can have run
/// since `started`, however slow this computer is.
fn near(value: f64, expected: f64, started: Instant, rate: f64) -> bool {
    (expected - 0.01..=expected + started.elapsed().as_secs_f64() * rate + 0.01).contains(&value)
}

#[test]
fn a_guest_waits_out_the_countdown_and_starts_where_the_host_is() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let (host, mut app) = joined_room(dir.path())?;
    let started = Instant::now();
    host.apply(Edit::WatchStart { position: 2.0, rate: 1.5 })?;
    app.take_snapshot(host.snapshot());
    assert_eq!(app.transport.position, 2.0, "The first picture shows during the countdown");
    follow(&mut app);
    assert!(app.watching() && !app.transport.playing(), "Nobody starts before the countdown ends");
    // Two seconds into the screening by the host's clock, three seconds of the video passed.
    app.clock_offset = WATCH_COUNTDOWN_MS as i64 + 2_000;
    follow(&mut app);
    assert!(app.transport.playing());
    assert_eq!(app.transport.rate, 1.5);
    let (from, until) = requested_span(&app)?;
    assert!(near(from, 5.0, started, 1.5) && until == LENGTH, "{from}..{until}");
    Ok(())
}

#[test]
fn a_guest_follows_the_hosts_pause_jump_and_end_of_the_screening() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let (host, mut app) = joined_room(dir.path())?;
    host.apply(Edit::WatchStart { position: 0.0, rate: 1.0 })?;
    app.take_snapshot(host.snapshot());
    app.clock_offset = WATCH_COUNTDOWN_MS as i64 + 500;
    follow(&mut app);
    assert!(app.transport.playing());
    app.clock_offset = 0;
    host.apply(Edit::WatchSync { playing: false, position: 4.0, rate: 1.0 })?;
    app.take_snapshot(host.snapshot());
    follow(&mut app);
    assert!(!app.transport.playing());
    assert_eq!(app.transport.position, 4.0, "Everyone stops at the same picture");
    let started = Instant::now();
    host.apply(Edit::WatchSync { playing: true, position: 6.0, rate: 1.0 })?;
    app.take_snapshot(host.snapshot());
    follow(&mut app);
    let (from, _) = requested_span(&app)?;
    assert!(app.transport.playing() && near(from, 6.0, started, 1.0), "{from}");
    host.apply(Edit::WatchStop)?;
    app.take_snapshot(host.snapshot());
    follow(&mut app);
    assert!(!app.watching() && !app.transport.playing());
    app.toggle_play();
    assert!(app.transport.playing(), "The guest has the controls again");
    Ok(())
}

#[test]
fn a_guest_who_left_the_screening_plays_alone_until_the_next_one() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let (host, mut app) = joined_room(dir.path())?;
    host.apply(Edit::WatchStart { position: 0.0, rate: 1.0 })?;
    app.take_snapshot(host.snapshot());
    app.clock_offset = WATCH_COUNTDOWN_MS as i64 + 500;
    follow(&mut app);
    // What the "Leave" button of the viewer does.
    app.watch_left = true;
    app.stop();
    follow(&mut app);
    assert!(!app.watching() && !app.transport.playing());
    app.transport.position = 3.0;
    app.toggle_play();
    assert!(app.transport.playing());
    // The host's further commands of that screening pass this guest by.
    host.apply(Edit::WatchSync { playing: false, position: 8.0, rate: 1.0 })?;
    app.take_snapshot(host.snapshot());
    follow(&mut app);
    assert!(app.transport.playing() && app.transport.position == 3.0);
    // Its end does not stop what the guest plays, and the next one asks everybody again.
    host.apply(Edit::WatchStop)?;
    app.take_snapshot(host.snapshot());
    assert!(app.transport.playing());
    host.apply(Edit::WatchStart { position: 1.0, rate: 1.0 })?;
    app.take_snapshot(host.snapshot());
    assert!(app.watching() && !app.transport.playing());
    assert_eq!(app.transport.position, 1.0);
    Ok(())
}

#[test]
fn a_screening_blocks_the_guests_transport_keys_only_while_it_is_followed() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let (host, mut app) = joined_room(dir.path())?;
    let ctx = app.ctx.clone();
    host.apply(Edit::WatchStart { position: 0.0, rate: 1.0 })?;
    host.apply(Edit::WatchSync { playing: false, position: 1.0, rate: 1.0 })?;
    app.take_snapshot(host.snapshot());
    app.scene.lines[0].take = Take { asset: Some("recordings/one.wav".into()), recorded_by: Some("Bob".into()), ..Take::default() };
    app.select(1, false);
    for key in [egui::Key::Space, egui::Key::Enter, egui::Key::N] {
        press(&mut app, &ctx, &[(key, egui::Modifiers::NONE)]);
        assert!(!app.transport.playing(), "{key:?}");
        assert_eq!(app.draft.as_ref().map(|line| line.id), Some(1), "{key:?}");
    }
    app.watch_left = true;
    press(&mut app, &ctx, &[(egui::Key::N, egui::Modifiers::NONE)]);
    assert_eq!(app.draft.as_ref().map(|line| line.id), Some(2));
    press(&mut app, &ctx, &[(egui::Key::Space, egui::Modifiers::NONE)]);
    assert!(app.transport.playing());
    Ok(())
}

#[test]
fn the_host_pauses_its_own_screening_without_being_restarted() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let (mut app, _) = hosted_screening(dir.path())?;
    app.toggle_play();
    follow(&mut app);
    assert!(!app.transport.playing());
    // The viewer's button also tells the room.
    app.watch_sync();
    let watch = app.session.host().context("host")?.snapshot().signals.watch.context("screening")?;
    assert!(!watch.playing);
    Ok(())
}

#[test]
fn a_guest_stays_at_the_end_when_the_screening_has_played_through() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let (host, mut app) = joined_room(dir.path())?;
    host.apply(Edit::WatchStart { position: 0.0, rate: 1.0 })?;
    app.take_snapshot(host.snapshot());
    app.clock_offset = WATCH_COUNTDOWN_MS as i64 + LENGTH as i64 * 1_000 + 30_000;
    follow(&mut app);
    assert_eq!(app.transport.position, LENGTH);
    if app.transport.playing() {
        let (from, until) = requested_span(&app)?;
        panic!("The scene plays again from {from} to {until}");
    }
    Ok(())
}

#[test]
fn a_selected_range_does_not_change_where_a_guest_joins_the_screening() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let (host, mut app) = joined_room(dir.path())?;
    app.transport.range = Some((6.0, 8.0));
    let started = Instant::now();
    host.apply(Edit::WatchStart { position: 0.0, rate: 1.0 })?;
    app.take_snapshot(host.snapshot());
    app.clock_offset = WATCH_COUNTDOWN_MS as i64 + 1_000;
    follow(&mut app);
    let (from, until) = requested_span(&app)?;
    assert!(near(from, 1.0, started, 1.0) && until == LENGTH, "The screening is at 1 s of 10, this guest plays {from}..{until}");
    Ok(())
}

#[test]
fn pausing_everyone_also_pauses_a_screening() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let (host, mut app) = joined_room(dir.path())?;
    host.apply(Edit::WatchStart { position: 0.0, rate: 1.0 })?;
    app.take_snapshot(host.snapshot());
    app.clock_offset = WATCH_COUNTDOWN_MS as i64 + 500;
    follow(&mut app);
    assert!(app.transport.playing());
    host.apply(Edit::ForcePause)?;
    app.take_snapshot(host.snapshot());
    assert!(!app.transport.playing(), "The pause itself arrives");
    follow(&mut app);
    assert!(!app.transport.playing(), "The guest started again by itself");
    Ok(())
}

#[test]
fn the_hosts_transport_keys_control_the_screening_for_everyone() -> Result<()> {
    let shared = |app: &Studio| app.session.host().and_then(|host| host.snapshot().signals.watch).context("screening");
    let mut deaf = Vec::new();
    for key in [egui::Key::Space, egui::Key::K] {
        let dir = tempfile::tempdir()?;
        let (mut app, ctx) = hosted_screening(dir.path())?;
        press(&mut app, &ctx, &[(key, egui::Modifiers::NONE)]);
        follow(&mut app);
        assert!(!app.transport.playing(), "{key:?} pauses the host");
        if shared(&app)?.playing {
            deaf.push(key);
        }
    }
    for (key, target) in [(egui::Key::J, 2.0), (egui::Key::L, 8.0)] {
        let dir = tempfile::tempdir()?;
        let (mut app, ctx) = hosted_screening(dir.path())?;
        app.seek(5.0);
        app.watch_sync();
        press(&mut app, &ctx, &[(key, egui::Modifiers::NONE)]);
        follow(&mut app);
        assert!((app.transport.position - target).abs() < 1.0, "{key:?} moves the host to {}", app.transport.position);
        if (shared(&app)?.position - target).abs() >= 1.0 {
            deaf.push(key);
        }
    }
    assert!(deaf.is_empty(), "The room was not told about {deaf:?}");
    Ok(())
}

/// Whether the studio starts playing by itself, and whether its play button works.
fn transport_after_leaving(app: &mut Studio) -> (bool, bool) {
    assert!(app.local());
    // Time goes on past the countdown; the clock of the host no longer matters.
    if let Some(watch) = &mut app.watch {
        watch.at = 0;
    }
    follow(app);
    let by_itself = app.transport.playing();
    app.stop();
    app.toggle_play();
    (by_itself, app.transport.playing())
}

#[test]
fn a_guest_who_leaves_the_room_during_a_screening_gets_the_transport_back() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let (host, mut app) = joined_room(dir.path())?;
    host.apply(Edit::WatchStart { position: 0.0, rate: 1.0 })?;
    app.take_snapshot(host.snapshot());
    app.leave_room();
    assert_eq!(transport_after_leaving(&mut app), (false, true), "(plays by itself, Play works)");
    Ok(())
}

#[test]
fn a_host_who_closes_the_room_during_a_screening_gets_the_transport_back() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let (mut app, _) = hosted_screening(dir.path())?;
    app.leave_room();
    assert_eq!(transport_after_leaving(&mut app), (false, true), "(plays by itself, Play works)");
    Ok(())
}

#[test]
fn nobody_records_on_a_track_after_the_room_is_closed() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let (mut app, _) = super::workflow_tests::studio(dir.path())?;
    let mut free = Scene::with_kind("Free".into(), SceneKind::Free);
    free.tracks = vec![model::FreeTrack::new("a".into(), "A".into())];
    app.switch_document(Uuid::new_v4().to_string(), free, Vec::new())?;
    app.port = 0;
    assert!(app.start_host(), "{}", app.status);
    let host = app.session.host().context("host")?;
    let guest = Guest::join(&host.invite("127.0.0.1"), &host.code, "Bob")?;
    guest.edit(Edit::Free(FreeOp::Recording(Some(FreeRecording { track: "a".into(), start: 0.0 }))))?;
    let snapshot = host.snapshot();
    app.take_snapshot(snapshot);
    assert_eq!(app.track_recorder("a").as_deref(), Some("Bob"));
    app.leave_room();
    assert_eq!(app.track_recorder("a"), None);
    Ok(())
}

#[test]
fn leaving_a_room_gives_back_the_local_scene_and_forgets_the_room() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut app = super::reliability_tests::studio(dir.path())?;
    app.prefs.output = NO_DEVICE.into();
    let mut own = scene();
    own.title = "Mine".into();
    app.switch_document(Uuid::new_v4().to_string(), own.clone(), Vec::new())?;
    let mut shared = scene();
    shared.title = "Theirs".into();
    let host = Host::start(0, "Alice".into(), shared, Store::new(dir.path().join("host"))?)?;
    host.apply(Edit::Chat("Hello".into()))?;
    app.invite_input = host.invite("127.0.0.1");
    app.session = Session::Joined(Box::new(GuestSession::new(Guest::join(&app.invite_input, &host.code, "Bob")?)));
    app.take_snapshot(host.snapshot());
    app.ping = Some(20);
    app.remote_presence = vec![("Alice".into(), Default::default())];
    app.select(2, false);
    app.transport.range = Some((1.0, 2.0));
    assert_eq!((app.scene.title.as_str(), app.participants.len(), app.messages.len()), ("Theirs", 2, 1));
    let generation = app.guest_generation;
    app.leave_room();
    assert!(app.local() && app.launching);
    assert_eq!(app.scene, own);
    assert!(app.participants.is_empty() && app.messages.is_empty() && app.moderators.is_empty() && app.remote_presence.is_empty());
    assert!(app.ping.is_none() && app.selected.is_empty() && app.draft.is_none() && app.transport.range.is_none());
    assert!(app.guest_generation > generation, "Late answers of that visit are ignored");
    // The host's scene never lands in the library.
    app.save_pending(true);
    assert!(app.library.list()?.iter().all(|entry| entry.title == "Mine"));
    Ok(())
}

#[test]
fn the_first_retake_request_of_the_next_room_is_announced() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let request = |host: &Host, comment: &str| -> Result<()> {
        let line = host.snapshot().scene.lines[0].clone();
        host.apply(Edit::UpdateLine { expected: line.clone(), line: Line { needs_retake: true, retake_comment: Some(comment.into()), ..line } })
    };
    // A room whose first line Bob has recorded.
    let recorded_room = |folder: &str| -> Result<Host> {
        let store = Store::new(dir.path().join(folder))?;
        let mut scene = scene();
        scene.lines[0].take = Take { asset: Some(recording(&store)?), id: Some("take".into()), recorded_by: Some("Bob".into()), ..Take::default() };
        Host::start(0, "Alice".into(), scene, store)
    };
    let mut app = super::reliability_tests::studio(&dir.path().join("guest"))?;
    let host = recorded_room("host")?;
    join_result(&mut app, &host)?;
    for comment in ["Louder", "Slower"] {
        request(&host, comment)?;
        app.take_snapshot(host.snapshot());
        assert!(super::workflow_tests::toast(&app).contains(comment));
    }
    app.leave_room();
    // The host restarted and numbers its requests from one again.
    let next = recorded_room("next")?;
    join_result(&mut app, &next)?;
    request(&next, "Brighter")?;
    app.take_snapshot(next.snapshot());
    let toast = super::workflow_tests::toast(&app);
    assert!(toast.contains("Brighter"), "Shown instead: {toast}");
    Ok(())
}

#[test]
fn playback_covers_the_range_or_the_rest_of_the_scene() {
    let at = |position: f64, range: Option<(f64, f64)>| Transport { position, range, ..Transport::default() };
    // From the playhead to the end; from the start again once the end is reached.
    assert_eq!(at(0.0, None).span(LENGTH), (0.0, LENGTH));
    assert_eq!(at(9.5, None).span(LENGTH), (9.5, LENGTH));
    assert_eq!(at(LENGTH, None).span(LENGTH), (0.0, LENGTH));
    assert_eq!(at(12.0, None).span(LENGTH), (0.0, LENGTH));
    assert_eq!(at(0.0, None).span(0.0), (0.0, 0.0));
    // Inside the range from the playhead, from anywhere else (its end included) from its start.
    let range = Some((2.0, 4.0));
    for (position, from) in [(0.0, 2.0), (2.0, 2.0), (3.5, 3.5), (4.0, 2.0), (9.0, 2.0)] {
        assert_eq!(at(position, range).span(LENGTH), (from, 4.0), "playhead at {position}");
    }
}

#[test]
fn stopping_drops_what_was_being_prepared() {
    let cancel = Arc::new(AtomicBool::new(false));
    let mut transport = Transport { pending: true, arming: Some((RecordTarget::Line(1), cancel.clone())), ..Transport::default() };
    let serial = transport.serial;
    assert!(!transport.seek_playing(3.0, LENGTH), "Nothing plays yet, so nothing moves on the device");
    transport.invalidate();
    assert!(!transport.playing() && transport.arming.is_none() && cancel.load(Ordering::Relaxed));
    assert_ne!(transport.serial, serial, "The mix prepared for the old start is not played");
}

#[test]
fn a_restarted_host_is_heard_from_its_first_request_and_pause() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let (host, mut app) = joined_room(dir.path())?;
    // What was seen before the host restarted.
    (app.pause_serial, app.notice_serial) = (Some(7), Some(9));
    app.toggle_play();
    app.take_snapshot(host.snapshot());
    assert!(app.transport.playing(), "The restart itself pauses nobody");
    host.apply(Edit::ForcePause)?;
    app.take_snapshot(host.snapshot());
    assert!(!app.transport.playing());
    assert_eq!((app.pause_serial, app.notice_serial), (Some(1), Some(0)));
    Ok(())
}

#[test]
fn everyone_rests_on_the_picture_a_screening_was_paused_at() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let (host, mut app) = joined_room(dir.path())?;
    let started = Instant::now();
    host.apply(Edit::WatchStart { position: 3.0, rate: 1.0 })?;
    host.apply(Edit::ForcePause)?;
    let watch = host.snapshot().signals.watch.context("screening")?;
    assert!(!watch.playing && near(watch.position, 3.0, started, 1.0), "{watch:?}");
    app.take_snapshot(host.snapshot());
    app.transport.position = 8.0;
    follow(&mut app);
    assert!(!app.transport.playing());
    assert_eq!(app.transport.position, watch.position);
    Ok(())
}

#[test]
fn moving_the_playhead_in_the_countdown_does_not_call_the_screening_off() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let (mut app, ctx) = super::workflow_tests::studio(dir.path())?;
    app.prefs.output = NO_DEVICE.into();
    app.switch_document(Uuid::new_v4().to_string(), scene(), Vec::new())?;
    app.port = 0;
    assert!(app.start_host(), "{}", app.status);
    app.launching = false;
    app.edit_room(Edit::WatchStart { position: 0.0, rate: 1.0 });
    let announced = app.watch.clone().context("announced")?;
    press(&mut app, &ctx, &[(egui::Key::L, egui::Modifiers::NONE)]);
    let watch = app.session.host().and_then(|host| host.snapshot().signals.watch).context("screening")?;
    assert!(watch.playing, "The countdown is over and everyone stays paused: {watch:?}");
    assert_eq!((watch.at, watch.position), (announced.at, announced.position), "It starts as it was going to");
    // K stops the screening on purpose.
    press(&mut app, &ctx, &[(egui::Key::K, egui::Modifiers::NONE)]);
    let watch = app.session.host().and_then(|host| host.snapshot().signals.watch).context("screening")?;
    assert!(!watch.playing);
    Ok(())
}
