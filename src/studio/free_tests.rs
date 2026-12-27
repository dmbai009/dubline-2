//! Free scenes in the studio, frame by frame: choosing the kind, keys and pointer gestures on
//! the Free timeline, and what a participant without the rights may do.
use super::*;
use crate::model::FreeTrack;

/// A single-player studio, past the launcher.
fn studio(dir: &Path) -> Result<(Studio, Context)> {
    fs::write(dir.join("settings.json"), r#"{"check_updates":false,"name":"Ann"}"#)?;
    let ctx = Context::default();
    let mut app = Studio::new_at(ctx.clone(), "test".into(), None, dir.to_path_buf())?;
    app.launching = false;
    Ok((app, ctx))
}

/// `length` seconds of a ten-second recording of Ann's, from `source_in`, at `start`.
fn clip(id: &str, track: &str, start: f64, source_in: f64, length: f64) -> Clip {
    Clip { id: id.into(), source_in, source_out: source_in + length, ..free::recorded_clip(track, format!("recordings/{id}.wav"), 10.0, start, "Ann", None, None) }
}

/// Track A held by Ann and a free track B; on A, "one" from 1 to 3 s (its recording starts
/// half a second earlier) and "two" from 5 to 7 s.
fn scene() -> Scene {
    let mut scene = Scene::with_kind("Free".into(), SceneKind::Free);
    let mut a = FreeTrack::new("a".into(), "A".into());
    a.claimed_by = Some("Ann".into());
    scene.tracks = vec![a, FreeTrack::new("b".into(), "B".into())];
    scene.clips = vec![clip("one", "a", 1.0, 0.5, 2.0), clip("two", "a", 5.0, 0.0, 2.0)];
    scene.validate().expect("a valid scene");
    scene
}

/// One frame with these events.
fn frame(app: &mut Studio, ctx: &Context, mut events: Vec<egui::Event>, modifiers: egui::Modifiers) -> egui::FullOutput {
    events.insert(0, egui::Event::ModifiersChanged(modifiers));
    let input = egui::RawInput {
        screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(1600.0, 900.0))),
        events,
        ..Default::default()
    };
    let mut output = ctx.run_ui(input, |ui| app.interface(ui));
    output.textures_delta.clear();
    output
}

fn press(app: &mut Studio, ctx: &Context, key: egui::Key, modifiers: egui::Modifiers) {
    let events = vec![egui::Event::ModifiersChanged(modifiers), egui::Event::Key { key, physical_key: None, pressed: true, repeat: false, modifiers }];
    frame(app, ctx, events, modifiers);
}

/// Presses at `from`, moves to `to` in steps and lets go, a frame each.
fn drag(app: &mut Studio, ctx: &Context, from: Pos2, to: Pos2) {
    let none = egui::Modifiers::NONE;
    frame(app, ctx, vec![egui::Event::PointerMoved(from)], none);
    frame(app, ctx, vec![egui::Event::PointerButton { pos: from, button: egui::PointerButton::Primary, pressed: true, modifiers: none }], none);
    for step in 1..=8 {
        frame(app, ctx, vec![egui::Event::PointerMoved(from + (to - from) * step as f32 / 8.0)], none);
    }
    frame(app, ctx, vec![egui::Event::PointerButton { pos: to, button: egui::PointerButton::Primary, pressed: false, modifiers: none }], none);
    frame(app, ctx, Vec::new(), none);
}

fn click(app: &mut Studio, ctx: &Context, at: Pos2) {
    let none = egui::Modifiers::NONE;
    frame(app, ctx, vec![egui::Event::PointerMoved(at)], none);
    frame(app, ctx, vec![egui::Event::PointerButton { pos: at, button: egui::PointerButton::Primary, pressed: true, modifiers: none }], none);
    frame(app, ctx, vec![egui::Event::PointerButton { pos: at, button: egui::PointerButton::Primary, pressed: false, modifiers: none }], none);
    frame(app, ctx, Vec::new(), none);
}

/// Each clip as (track, start, end), in time order.
fn layout(app: &Studio) -> Vec<(String, f64, f64)> {
    let mut clips: Vec<(String, f64, f64)> = app.scene.clips.iter().map(|clip| (clip.track.clone(), (clip.start * 1000.0).round() / 1000.0, (clip.end() * 1000.0).round() / 1000.0)).collect();
    clips.sort_by(|a, b| a.0.cmp(&b.0).then(a.1.total_cmp(&b.1)));
    clips
}

fn on(track: &str, start: f64, end: f64) -> (String, f64, f64) {
    (track.into(), start, end)
}

fn drawn(app: &Studio, id: &str) -> Rect {
    app.free_view.drawn.iter().find(|(clip, _)| clip == id).map(|(_, rect)| *rect).expect("drawn on the timeline")
}

fn toast(app: &Studio) -> String {
    app.overlays.toast.as_ref().map(|toast| toast.text.clone()).unwrap_or_default()
}

/// The labels the frame shows to assistive technology: buttons, tabs and texts.
fn labels(output: &egui::FullOutput) -> Vec<String> {
    output
        .platform_output
        .accesskit_update
        .as_ref()
        .map(|update| update.nodes.iter().filter_map(|(_, node)| node.label().or(node.value()).map(str::to_owned)).collect())
        .unwrap_or_default()
}

/// Complete headless frames, including tessellation, on a full Free timeline.
/// Run with `cargo test --locked --lib free_frame_time -- --ignored --nocapture`.
#[test]
#[ignore]
fn free_frame_time() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let (mut app, ctx) = studio(dir.path())?;
    let mut scene = Scene::with_kind("Benchmark".into(), SceneKind::Free);
    scene.tracks = (0..free::MAX_TRACKS).map(|i| FreeTrack::new(format!("track{i}"), format!("Track {i}"))).collect();
    scene.clips = (0..free::MAX_CLIPS).map(|i| {
        let track = &scene.tracks[i % scene.tracks.len()].id;
        let mut clip = clip(&format!("clip{i}"), track, i as f64 * 0.2, 0.0, 1.0);
        clip.asset = "recordings/one.wav".into();
        clip
    }).collect();
    scene.validate()?;
    app.adopt(scene, Vec::new());
    app.prefs.zoom = 60.0;
    app.tl.fit = false;
    for selected in [false, true] {
        if selected {
            app.free_view.clips.insert("clip0".into());
        }
        let mut times = Vec::new();
        for i in 0..110 {
            let started = Instant::now();
            let output = frame(&mut app, &ctx, Vec::new(), egui::Modifiers::NONE);
            ctx.tessellate(output.shapes, output.pixels_per_point);
            if i >= 10 {
                times.push(started.elapsed());
            }
        }
        times.sort();
        println!("Free, {} tracks, {} clips, selected={selected}: median {:?}, fastest {:?}", app.scene.tracks.len(), app.scene.clips.len(), times[times.len() / 2], times[0]);
    }
    Ok(())
}

#[test]
fn a_new_scene_is_dub_or_free_as_chosen_and_stays_so() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let (mut app, ctx) = studio(dir.path())?;
    app.launching = true;
    app.ask_new_scene(dialogs::NewSceneFrom::Launcher);
    ctx.enable_accesskit();
    // A new window is measured in its first frame and shown in the next.
    frame(&mut app, &ctx, Vec::new(), egui::Modifiers::NONE);
    let output = frame(&mut app, &ctx, Vec::new(), egui::Modifiers::NONE);
    let lang = app.prefs.locale;
    let shown = labels(&output);
    assert!(shown.iter().any(|label| label == lang.tr("kind.free")) && shown.iter().any(|label| label == lang.tr("kind.dub")), "Both kinds are offered");
    // A Free scene starts with one track its maker holds.
    app.start_new_scene(dialogs::NewSceneFrom::Launcher, SceneKind::Free, false);
    assert!(!app.launching && app.scene.free());
    assert_eq!(free::live_tracks(&app.scene).map(|track| track.claimed_by.clone()).collect::<Vec<_>>(), [Some("Ann".to_owned())]);
    // A Dub scene is never made empty: it starts from a video in Files.
    let free_scene = app.scene.clone();
    app.window = Window::None;
    app.start_new_scene(dialogs::NewSceneFrom::Library, SceneKind::Dub, false);
    assert!(app.window == Window::Files && app.dialogs.form.kind == SceneKind::Dub);
    assert_eq!(app.scene, free_scene, "No empty Dub scene was made");
    // A Free scene from subtitles alone: they become captions to read along.
    let srt = dir.path().join("lines.srt");
    fs::write(&srt, "1\n00:00:01,000 --> 00:00:02,000\nHello\n\n2\n00:00:03,000 --> 00:00:04,000\nAgain\n")?;
    app.dialogs.form.kind = SceneKind::Free;
    app.dialogs.form.subtitles = Some(srt);
    app.create_free_scene();
    assert!(app.scene.free() && app.scene.lines.len() == 2 && app.scene.tracks.len() == 1, "{:?}", app.status);
    // Choosing a video in Files keeps the kind for the import.
    app.start_new_scene(dialogs::NewSceneFrom::Library, SceneKind::Free, true);
    assert!(app.window == Window::Files && app.dialogs.form.kind == SceneKind::Free);
    Ok(())
}

#[test]
fn a_free_scene_shows_tracks_instead_of_the_line_tools() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let (mut app, ctx) = studio(dir.path())?;
    ctx.enable_accesskit();
    let lang = app.prefs.locale;
    let mut dub = Scene::new("Dub".into());
    dub.roles = vec!["A".into()];
    dub.lines = vec![Line { id: 1, character: "A".into(), start: 1.0, end: 2.0, ..Line::default() }];
    app.adopt(dub, Vec::new());
    let shown = labels(&frame(&mut app, &ctx, Vec::new(), egui::Modifiers::NONE));
    let has = |shown: &[String], key: &str| shown.iter().any(|label| label == lang.tr(key));
    assert!(has(&shown, "mode.dub") && has(&shown, "mode.edit") && !has(&shown, "free.addTrack"), "{shown:?}");
    app.adopt(scene(), Vec::new());
    let shown = labels(&frame(&mut app, &ctx, Vec::new(), egui::Modifiers::NONE));
    assert!(!has(&shown, "mode.dub") && !has(&shown, "mode.edit") && !has(&shown, "nextLine.title"), "{shown:?}");
    assert!(has(&shown, "free.addTrack") && has(&shown, "free.split") && shown.iter().any(|label| label == "A"), "{shown:?}");
    Ok(())
}

#[test]
fn keys_split_copy_paste_nudge_delete_and_undo_clips() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let (mut app, ctx) = studio(dir.path())?;
    app.adopt(scene(), Vec::new());
    frame(&mut app, &ctx, Vec::new(), egui::Modifiers::NONE);
    let (none, ctrl, shift, alt) = (egui::Modifiers::NONE, egui::Modifiers::COMMAND, egui::Modifiers::SHIFT, egui::Modifiers::ALT);
    // S splits the selected clip at the playhead; the right piece becomes the selection.
    app.free_view.clips = BTreeSet::from(["one".to_owned()]);
    app.transport.position = 2.0;
    press(&mut app, &ctx, egui::Key::S, none);
    assert_eq!(layout(&app), [on("a", 1.0, 2.0), on("a", 2.0, 3.0), on("a", 5.0, 7.0)]);
    assert!(app.free_view.clips.len() == 1 && !app.free_view.clips.contains("one"));
    press(&mut app, &ctx, egui::Key::Z, ctrl);
    assert_eq!(layout(&app), [on("a", 1.0, 3.0), on("a", 5.0, 7.0)], "Undone in one step");
    // Copy "two"; paste on track B at the playhead, then on A where it fits after "one".
    app.free_view.clips = BTreeSet::from(["two".to_owned()]);
    press(&mut app, &ctx, egui::Key::C, ctrl);
    app.free_view.track = Some("b".into());
    app.transport.position = 0.5;
    press(&mut app, &ctx, egui::Key::V, ctrl);
    assert_eq!(layout(&app), [on("a", 1.0, 3.0), on("a", 5.0, 7.0), on("b", 0.5, 2.5)]);
    app.free_view.track = Some("a".into());
    // The system's paste shortcut arrives as a paste event.
    frame(&mut app, &ctx, vec![egui::Event::Paste("Dubline".into())], none);
    assert_eq!(layout(&app), [on("a", 1.0, 3.0), on("a", 3.0, 5.0), on("a", 5.0, 7.0), on("b", 0.5, 2.5)], "Next to the clip in the way");
    // Arrows nudge the selection as far as it fits; Alt+↓ takes it to the next track.
    let pasted = app.free_view.clips.iter().next().cloned().context("selected")?;
    press(&mut app, &ctx, egui::Key::ArrowRight, none);
    assert_eq!(free::clip(&app.scene, &pasted).map(|clip| clip.start), Some(3.0), "Blocked by \"two\"");
    assert!(!toast(&app).is_empty());
    press(&mut app, &ctx, egui::Key::ArrowDown, alt);
    assert_eq!(free::clip(&app.scene, &pasted).map(|clip| (clip.track.clone(), clip.start)), Some(("b".to_owned(), 3.0)));
    press(&mut app, &ctx, egui::Key::ArrowLeft, shift);
    assert_eq!(free::clip(&app.scene, &pasted).map(|clip| clip.start), Some(2.5), "Stops where the first copy ends");
    // Delete removes the selection; Shift+Delete (a cut on Windows) closes the gap.
    app.free_view.clips = BTreeSet::from(["one".to_owned()]);
    frame(&mut app, &ctx, vec![egui::Event::ModifiersChanged(shift), egui::Event::Cut], shift);
    assert_eq!(layout(&app), [on("a", 3.0, 5.0), on("b", 0.5, 2.5), on("b", 2.5, 4.5)], "\"two\" moved left by two seconds");
    app.free_view.clips = BTreeSet::from(["two".to_owned()]);
    press(&mut app, &ctx, egui::Key::Delete, none);
    assert_eq!(layout(&app), [on("b", 0.5, 2.5), on("b", 2.5, 4.5)]);
    press(&mut app, &ctx, egui::Key::Z, ctrl);
    press(&mut app, &ctx, egui::Key::Z, ctrl);
    assert_eq!(layout(&app)[..2], [on("a", 1.0, 3.0), on("a", 5.0, 7.0)], "Both deletions undone");
    press(&mut app, &ctx, egui::Key::Y, ctrl);
    assert_eq!(layout(&app)[0], on("a", 3.0, 5.0), "Redone");
    Ok(())
}

#[test]
fn dragging_moves_trims_and_fades_clips_within_what_fits() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let (mut app, ctx) = studio(dir.path())?;
    app.adopt(scene(), Vec::new());
    frame(&mut app, &ctx, Vec::new(), egui::Modifiers::NONE);
    let zoom = app.prefs.zoom;
    // "two" dragged far left stops where "one" ends.
    let two = drawn(&app, "two");
    drag(&mut app, &ctx, two.center(), two.center() - Vec2::new(zoom * 8.0, 0.0));
    assert_eq!(layout(&app), [on("a", 1.0, 3.0), on("a", 3.0, 5.0)]);
    // Down onto track B, half a second later (snapping off with Alt is not needed there).
    let two = drawn(&app, "two");
    let lane = app.free_view.lanes.iter().find(|(id, _)| id == "b").map(|(_, rect)| *rect).context("lane")?;
    drag(&mut app, &ctx, two.center(), Pos2::new(two.center().x + zoom * 0.5, lane.center().y));
    assert_eq!(layout(&app), [on("a", 1.0, 3.0), on("b", 3.5, 5.5)]);
    // The left edge of "one" trims it, no further than its recording starts.
    let one = drawn(&app, "one");
    drag(&mut app, &ctx, Pos2::new(one.left() + 2.0, one.center().y), Pos2::new(one.left() - zoom * 3.0, one.center().y));
    assert_eq!(layout(&app)[0], on("a", 0.5, 3.0));
    assert_eq!(free::clip(&app.scene, "one").map(|clip| clip.source_in), Some(0.0));
    // A selected clip shows its fade handles: the left one drags a fade in.
    let one = drawn(&app, "one");
    click(&mut app, &ctx, one.center());
    assert!(app.free_view.clips.contains("one"));
    let one = drawn(&app, "one");
    drag(&mut app, &ctx, Pos2::new(one.left() + 1.0, one.top() + 2.0), Pos2::new(one.left() + zoom * 0.5, one.top() + 2.0));
    let fade = free::clip(&app.scene, "one").map(|clip| clip.fade_in).unwrap_or_default();
    assert!((fade - 0.5).abs() < 0.02, "fade in {fade}");
    // Each gesture is one undo step.
    press(&mut app, &ctx, egui::Key::Z, egui::Modifiers::COMMAND);
    assert_eq!(free::clip(&app.scene, "one").map(|clip| clip.fade_in), Some(0.0));
    Ok(())
}

#[test]
fn a_guest_changes_only_what_is_theirs_on_tracks_they_hold() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut room = scene();
    room.tracks[0].claimed_by = Some("Alice".into());
    for clip in &mut room.clips {
        clip.recorded_by = "Alice".into();
    }
    room.clips.push(Clip { recorded_by: "Bob".into(), ..clip("bobs", "b", 2.0, 0.0, 1.0) });
    // The room holds the recordings its clips play.
    let store = Store::new(dir.path().join("host"))?;
    for clip in &mut room.clips {
        let wav = dir.path().join(format!("{}.wav", clip.id));
        let spec = hound::WavSpec { channels: 1, sample_rate: 48_000, bits_per_sample: 16, sample_format: hound::SampleFormat::Int };
        let mut writer = hound::WavWriter::create(&wav, spec)?;
        for index in 0..48_000 {
            writer.write_sample(((index % 100) as i16 - 50) * 100)?;
        }
        writer.finalize()?;
        clip.asset = store.add(&wav, true)?;
    }
    let host = Host::start(0, "Alice".into(), room, store)?;
    let guest = Guest::join(&host.invite("127.0.0.1"), &host.code, "Bob")?;
    let (mut app, ctx) = studio(dir.path())?;
    app.prefs.name = "Bob".into();
    app.session = Session::Joined(Box::new(GuestSession::new(guest)));
    let snapshot = host.snapshot();
    app.adopt(snapshot.scene, snapshot.trash);
    frame(&mut app, &ctx, Vec::new(), egui::Modifiers::NONE);
    let lang = app.prefs.locale;
    let alices = free::clip(&app.scene, "one").cloned().context("clip")?;
    let bobs = free::clip(&app.scene, "bobs").cloned().context("clip")?;
    assert_eq!(app.clip_refusal(&alices), Some("free.notYours"));
    assert_eq!(app.clip_refusal(&bobs), Some("free.takeTrackFirst"), "Track B is free: Bob takes it first");
    // Alice's clip: no edges to grab, and dragging it only selects it with the reason.
    let one = drawn(&app, "one");
    drag(&mut app, &ctx, Pos2::new(one.left() + 2.0, one.center().y), one.center() + Vec2::new(100.0, 0.0));
    assert_eq!(free::clip(&app.scene, "one").map(|clip| clip.start), Some(1.0));
    assert_eq!(toast(&app), lang.tr("free.notYours"));
    press(&mut app, &ctx, egui::Key::Delete, egui::Modifiers::NONE);
    assert_eq!(app.session.queued_edits(), 0, "Nothing is sent");
    // Once Bob takes track B his clip is his to change.
    app.free_edit(FreeOp::ClaimTrack { track: "b".into(), release: false });
    let deadline = Instant::now() + Duration::from_secs(10);
    while free::track(&app.scene, "b").and_then(|track| track.claimed_by.clone()).as_deref() != Some("Bob") {
        assert!(Instant::now() < deadline, "the claim reaches the room");
        std::thread::sleep(Duration::from_millis(20));
        app.flush_edits();
        app.poll();
        app.process_events();
    }
    let bobs = free::clip(&app.scene, "bobs").cloned().context("clip")?;
    assert_eq!(app.clip_refusal(&bobs), None);
    Ok(())
}
