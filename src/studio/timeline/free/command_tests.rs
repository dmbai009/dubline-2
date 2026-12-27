use super::super::super::widgets::bench::{Bench, tracks};
use super::*;
use egui::{Key, Modifiers, PointerButton, Role};

const CTRL: Modifiers = Modifiers { alt: false, ctrl: true, shift: false, mac_cmd: false, command: true };
/// Where [`strip`] draws the timeline.
const STRIP: Rect = Rect::from_min_max(Pos2::ZERO, Pos2::new(1600.0, 700.0));

fn draw_strip(app: &mut Studio, ui: &mut Ui) {
    app.free_body(ui, STRIP);
}

/// The timeline of a Free scene alone, at 60 points a second.
fn strip(scene: Scene) -> Result<Bench> {
    let mut bench = Bench::new(scene, 40.0)?;
    bench.app.prefs.zoom = 60.0;
    bench.app.tl.fit = false;
    bench.part = Some(draw_strip);
    bench.rest();
    Ok(bench)
}

/// The point at a time and at a height (0 to 1) of a track's row.
fn at(bench: &Bench, seconds: f32, row: usize, height: f32) -> Pos2 {
    let track = bench.app.prefs.track_height;
    Pos2::new(bench.app.prefs.layout.role_column(1600.0) + seconds * 60.0, RULER + AUDIO_HEADER + (row as f32 + height) * track)
}

fn ids(names: &[&str]) -> BTreeSet<String> {
    names.iter().map(|name| (*name).to_owned()).collect()
}

/// Clips as (track, start, end), by time.
fn places(scene: &Scene) -> Vec<(String, f64, f64)> {
    let mut places: Vec<_> = scene.clips.iter().map(|clip| (clip.track.clone(), (clip.start * 1e3).round() / 1e3, (clip.end() * 1e3).round() / 1e3)).collect();
    places.sort_by(|a, b| a.1.total_cmp(&b.1).then(a.0.cmp(&b.0)));
    places
}

fn place(track: &str, start: f64, end: f64) -> (String, f64, f64) {
    (track.to_owned(), start, end)
}

/// Track B, with the clip "three" from 2 to 4 s, is in the trash.
fn trashed() -> Scene {
    let mut scene = tracks();
    scene.tracks[1].deleted = Some(1);
    scene
}

#[test]
fn stepping_walks_the_clips_of_the_focused_track() -> Result<()> {
    let mut bench = Bench::new(tracks(), 20.0)?;
    bench.app.free_view.track = Some("a".into());
    let mut step = |key: Modifiers| {
        bench.key(Key::N, key);
        (bench.app.free_view.clips.clone(), bench.app.transport.position)
    };
    assert_eq!(step(Modifiers::NONE), (ids(&["one"]), 1.0));
    assert_eq!(step(Modifiers::NONE), (ids(&["two"]), 5.0));
    assert_eq!(step(Modifiers::NONE), (ids(&["two"]), 5.0), "The last clip is the end");
    assert_eq!(step(Modifiers::SHIFT), (ids(&["one"]), 1.0));
    assert_eq!(step(Modifiers::SHIFT), (ids(&["one"]), 1.0));
    // Without a track in focus every track counts, from the playhead on.
    bench.app.free_view.clips.clear();
    bench.app.free_view.track = None;
    bench.app.transport.position = 1.5;
    bench.app.free_step(true);
    assert_eq!((bench.app.free_view.clips.clone(), bench.app.free_view.track.as_deref()), (ids(&["three"]), Some("b")));
    Ok(())
}

#[test]
fn stepping_leaves_out_deleted_tracks() -> Result<()> {
    let mut bench = Bench::new(trashed(), 20.0)?;
    bench.app.transport.position = 1.5;
    bench.press(Key::N);
    assert_eq!(bench.app.free_view.clips, ids(&["two"]));
    assert_eq!(bench.app.transport.position, 5.0);
    Ok(())
}

#[test]
fn trashing_a_track_removes_its_clips_from_the_active_selection() -> Result<()> {
    let mut bench = strip(tracks())?;
    bench.app.free_view.track = Some("b".into());
    bench.app.free_view.clips = ids(&["one", "three"]);
    bench.app.wheel_gain("three", 1.0);
    assert!(bench.app.free_view.wheel_gain.is_some());
    bench.app.adopt(trashed(), Vec::new());
    // A hotkey can run before the timeline draws another frame.
    assert!(bench.app.free_view.wheel_gain.is_none());
    assert_eq!(bench.app.free_view.track, None);
    assert_eq!(bench.app.free_view.clips, ids(&["one"]));
    bench.app.free_delete(false);
    assert!(free::clip(&bench.app.scene, "one").is_none());
    assert!(free::clip(&bench.app.scene, "three").is_some());
    Ok(())
}

#[test]
fn free_index_tracks_scene_edits_while_the_video_clock_stays_live() -> Result<()> {
    let mut bench = strip(tracks())?;
    let app = &mut bench.app;
    let first = app.free_index();
    assert_eq!(first.rows, [vec![0, 2], vec![1], vec![]]);
    assert_eq!(app.duration(), 40.0);
    app.info = None;
    assert_eq!(app.duration(), 7.0 + free::HEADROOM);
    assert!(std::rc::Rc::ptr_eq(&first, &app.free_index()));
    let mut scene = tracks();
    scene.tracks[0].voice.effects.push(model::Effect::new(model::EffectKind::Cave));
    scene.tracks.swap(0, 1);
    app.adopt(scene, Vec::new());
    assert_eq!(app.duration(), 9.0 + free::HEADROOM);
    assert_eq!(app.free_index().rows, [vec![1], vec![0, 2], vec![]]);
    app.adopt(trashed(), Vec::new());
    assert_eq!(app.free_index().rows, [vec![0, 2], vec![]]);
    assert_eq!(app.duration(), free::timeline_length(&app.scene, None, None));
    Ok(())
}

#[test]
fn clips_snap_to_other_clips_the_playhead_and_the_start() -> Result<()> {
    let mut bench = Bench::new(tracks(), 20.0)?;
    bench.app.transport.position = 7.5;
    let mut targets = bench.app.free_rules(&ids(&["one"]), 0.1).targets;
    targets.sort_by(f64::total_cmp);
    assert_eq!(targets, [0.0, 2.0, 4.0, 5.0, 7.0, 7.5]);
    Ok(())
}

#[test]
fn clips_do_not_snap_to_deleted_tracks() -> Result<()> {
    let bench = Bench::new(trashed(), 20.0)?;
    let mut targets = bench.app.free_rules(&ids(&["one"]), 0.1).targets;
    targets.sort_by(f64::total_cmp);
    // The playhead is at the start.
    targets.dedup();
    assert_eq!(targets, [0.0, 5.0, 7.0]);
    Ok(())
}

#[test]
fn a_split_takes_the_selected_clips_else_the_focused_or_held_track() -> Result<()> {
    // The playhead at 2.5 s is inside "one" on A (held by Ann) and "three" on B.
    let cut_a = [place("a", 1.0, 2.5), place("b", 2.0, 4.0), place("a", 2.5, 3.0), place("a", 5.0, 7.0)];
    let cut_b = [place("a", 1.0, 3.0), place("b", 2.0, 2.5), place("b", 2.5, 4.0), place("a", 5.0, 7.0)];
    let cut_both = [place("a", 1.0, 2.5), place("b", 2.0, 2.5), place("a", 2.5, 3.0), place("b", 2.5, 4.0), place("a", 5.0, 7.0)];
    for (selected, focus, expected) in [
        (&["one"][..], Some("b"), &cut_a[..]),
        (&["one", "three"], None, &cut_both),
        // A selected clip that is elsewhere does not count.
        (&["two"], Some("b"), &cut_b),
        (&[], Some("b"), &cut_b),
        (&[], None, &cut_a),
    ] {
        let mut bench = Bench::new(tracks(), 20.0)?;
        bench.app.free_view.clips = ids(selected);
        bench.app.free_view.track = focus.map(str::to_owned);
        bench.app.transport.position = 2.5;
        bench.press(Key::S);
        assert_eq!(places(&bench.app.scene), expected, "{selected:?} {focus:?}");
        // The right-hand pieces are selected next.
        assert!(bench.app.selected_clips().iter().all(|clip| clip.start == 2.5));
        assert_eq!(bench.app.free_view.clips.len(), expected.len() - 3);
    }
    Ok(())
}

#[test]
fn a_split_that_is_not_possible_says_why() -> Result<()> {
    let mut bench = Bench::new(tracks(), 20.0)?;
    bench.app.free_view.track = Some("c".into());
    bench.app.transport.position = 2.5;
    bench.press(Key::S);
    assert_eq!(bench.toast(), bench.tr("free.nothingToSplit"));
    // Too close to an edge for two pieces.
    bench.app.free_view.clips = ids(&["one"]);
    bench.app.free_split(1.01, None);
    assert_eq!(bench.app.scene.clips.len(), 3);
    let mut scene = tracks();
    scene.tracks[1].claimed_by = Some("Olga".into());
    scene.clips[1].recorded_by = "Olga".into();
    let mut bench = Bench::new(scene, 20.0)?;
    bench.join()?;
    bench.app.free_view.clips = ids(&["one", "three"]);
    bench.app.free_split(2.5, None);
    assert_eq!(bench.toast(), bench.tr("free.notYours"));
    assert_eq!(bench.app.session.queued_edits(), 0, "Not even Ann's own clip is split");
    Ok(())
}

#[test]
fn a_split_of_several_clips_is_undone_in_one_step() -> Result<()> {
    let mut bench = Bench::new(tracks(), 20.0)?;
    bench.app.free_view.clips = ids(&["one", "three"]);
    bench.app.free_split(2.5, None);
    assert_eq!(bench.app.scene.clips.len(), 5);
    bench.undo();
    assert_eq!(places(&bench.app.scene), places(&tracks()));
    Ok(())
}

#[test]
fn cut_clips_come_back_with_paste_or_undo() -> Result<()> {
    let mut bench = Bench::new(tracks(), 20.0)?;
    bench.app.free_view.clips = ids(&["one", "two"]);
    bench.frame(vec![egui::Event::Cut]);
    bench.rest();
    assert_eq!(places(&bench.app.scene), [place("b", 2.0, 4.0)]);
    assert!(bench.app.free_view.clips.is_empty());
    bench.app.free_view.track = Some("c".into());
    bench.app.transport.position = 8.0;
    bench.frame(vec![egui::Event::Paste(String::new())]);
    assert_eq!(places(&bench.app.scene), [place("b", 2.0, 4.0), place("c", 8.0, 10.0), place("c", 12.0, 14.0)]);
    assert_eq!(bench.app.free_view.clips.len(), 2);
    bench.undo();
    bench.undo();
    assert_eq!(places(&bench.app.scene), places(&tracks()));
    Ok(())
}

#[test]
fn a_duplicate_follows_the_clip_and_spares_the_clipboard() -> Result<()> {
    let mut bench = Bench::new(tracks(), 20.0)?;
    bench.app.free_view.clips = ids(&["three"]);
    bench.key(Key::C, CTRL);
    bench.app.free_view.clips = ids(&["one"]);
    bench.key(Key::D, CTRL);
    assert_eq!(places(&bench.app.scene), [place("a", 1.0, 3.0), place("b", 2.0, 4.0), place("a", 3.0, 5.0), place("a", 5.0, 7.0)]);
    assert!(bench.app.selected_clips().iter().map(|clip| clip.start).eq([3.0]), "The copy is selected");
    assert_eq!(bench.app.free_clipboard.iter().map(|clip| clip.id.as_str()).collect::<Vec<_>>(), ["three"]);
    Ok(())
}

#[test]
fn select_all_and_escape_change_only_the_selection() -> Result<()> {
    let mut bench = Bench::new(trashed(), 20.0)?;
    bench.key(Key::A, CTRL);
    assert_eq!(bench.app.free_view.clips, ids(&["one", "two"]), "Not the clip in the trash");
    bench.press(Key::Escape);
    assert!(bench.app.free_view.clips.is_empty());
    assert_eq!(places(&bench.app.scene), places(&tracks()));
    // During a drag Escape gives up the drag and keeps the selection.
    let mut bench = strip(tracks())?;
    let (from, to) = (at(&bench, 2.0, 0, 0.6), at(&bench, 9.0, 0, 0.6));
    bench.pull(from, to);
    assert!(bench.app.free_view.gesture.is_some());
    bench.press(Key::Escape);
    bench.button(to, PointerButton::Primary, false);
    assert!(bench.app.free_view.gesture.is_none());
    assert_eq!(bench.app.free_view.clips, ids(&["one"]));
    assert_eq!(places(&bench.app.scene), places(&tracks()));
    Ok(())
}

#[test]
fn quick_nudges_of_a_guest_add_up() -> Result<()> {
    let mut bench = Bench::new(tracks(), 20.0)?;
    let host = bench.join()?;
    bench.app.free_view.clips = ids(&["one"]);
    for _ in 0..3 {
        bench.press(Key::ArrowRight);
    }
    bench.deliver();
    let scene = host.snapshot().scene;
    assert_eq!((free::clip(&scene, "one").context("the clip")?.start * 1000.0).round(), 1300.0);
    Ok(())
}

fn wheel(up: f32) -> egui::Event {
    egui::Event::MouseWheel {
        unit: egui::MouseWheelUnit::Line,
        delta: Vec2::new(0.0, up),
        phase: egui::TouchPhase::Move,
        source: egui::MouseWheelSource::Unknown,
        modifiers: Modifiers::ALT,
    }
}

#[test]
fn the_wheel_changes_the_gain_in_half_decibels_and_saves_it_after_a_pause() -> Result<()> {
    for (selected, changed) in [(&[][..], &["one"][..]), (&["one", "two"], &["one", "two"]), (&["two"], &["one"])] {
        let mut bench = strip(tracks())?;
        bench.app.free_view.clips = ids(selected);
        bench.pointer(at(&bench, 2.0, 0, 0.6));
        bench.held = Modifiers::ALT;
        for up in [1.0, 1.0, 1.0, 1.0, -1.0] {
            bench.frame(vec![wheel(up)]);
        }
        assert!(bench.app.scene.clips.iter().all(|clip| clip.gain == 1.0), "Nothing is saved while the wheel turns");
        // As if the wheel had rested for a while.
        bench.app.free_view.wheel_gain.as_mut().context("a gain under way")?.2 = Instant::now() - Duration::from_secs(1);
        bench.rest();
        for clip in &bench.app.scene.clips {
            let db = 20.0 * clip.gain.log10();
            let expected = if changed.contains(&clip.id.as_str()) { 1.5 } else { 0.0 };
            assert!((db - expected).abs() < 1e-3, "{} of {selected:?}: {db}", clip.id);
        }
        bench.undo();
        assert!(bench.app.scene.clips.iter().all(|clip| clip.gain == 1.0), "One undo reverts it");
    }
    Ok(())
}

#[test]
fn the_wheel_reaches_silence_and_the_loudest_gain() -> Result<()> {
    let mut bench = Bench::new(tracks(), 20.0)?;
    let gain = |bench: &mut Bench, steps: usize, direction: f32| {
        for _ in 0..steps {
            bench.app.wheel_gain("one", direction);
        }
        bench.app.commit_wheel_gain(true);
        bench.clip("one").gain
    };
    assert_eq!(gain(&mut bench, 200, -1.0), 0.0);
    let audible = 20.0 * gain(&mut bench, 1, 1.0).log10();
    assert!((audible + 39.5).abs() < 1e-3, "One step up from silence is heard again: {audible}");
    assert_eq!(gain(&mut bench, 200, 1.0), MAX_GAIN);
    Ok(())
}

#[test]
fn small_clips_offer_fewer_grips() -> Result<()> {
    let mut bench = strip(tracks())?;
    let zoom = 60.0;
    let hit = |bench: &Bench, x: f32, y: f32| {
        let view = Rect::from_min_max(STRIP.min, STRIP.max - Vec2::splat(SCROLLBAR));
        let label = bench.app.prefs.layout.role_column(STRIP.width());
        let layout = bench.app.free_layout(view, label, AUDIO_HEADER, 0.0, bench.app.prefs.track_height, &bench.app.track_ids());
        let rect = layout.clip_rect(0, bench.clip("one"));
        let x = if x < 0.0 { rect.right() + x } else { rect.left() + x };
        match bench.app.free_hit(&layout, Pos2::new(x, rect.top() + y * rect.height())) {
            Hit::Clip(id, grip) => {
                assert_eq!(id, "one");
                grip
            }
            other => panic!("{other:?} at {x}"),
        }
    };
    let width = |bench: &mut Bench, points: f64, selected: bool| {
        let clip = bench.app.scene.clips.iter_mut().find(|clip| clip.id == "one").expect("the clip");
        clip.source_out = clip.source_in + points / zoom;
        bench.app.free_view.clips = if selected { ids(&["one"]) } else { ids(&[]) };
    };
    // Unity gain lies 12 of 52 decibels from the top.
    let line = gain_height(1.0);
    width(&mut bench, 120.0, true);
    assert_eq!([hit(&bench, 1.0, 0.02), hit(&bench, -1.0, 0.02)], [Grip::FadeIn, Grip::FadeOut]);
    assert_eq!([hit(&bench, 3.0, 0.7), hit(&bench, -3.0, 0.7), hit(&bench, 60.0, 0.7)], [Grip::Start, Grip::End, Grip::Body]);
    assert_eq!(hit(&bench, 60.0, line), Grip::Gain);
    width(&mut bench, 120.0, false);
    assert_eq!(hit(&bench, 60.0, line), Grip::Body, "The gain line only holds on a selected clip");
    // Under 30 points there is no gain line, under 24 no fades, under 18 no edges.
    width(&mut bench, 29.0, true);
    assert_eq!([hit(&bench, 14.0, line), hit(&bench, 1.0, 0.02)], [Grip::Body, Grip::FadeIn]);
    width(&mut bench, 23.0, true);
    assert_eq!([hit(&bench, 1.0, 0.02), hit(&bench, -1.0, 0.7), hit(&bench, 11.0, 0.7)], [Grip::Start, Grip::End, Grip::Body]);
    width(&mut bench, 16.0, true);
    assert_eq!([hit(&bench, 1.0, 0.7), hit(&bench, -1.0, 0.7)], [Grip::Body, Grip::Body]);
    Ok(())
}

#[test]
fn a_band_over_empty_space_selects_the_clips_it_touches() -> Result<()> {
    let mut bench = strip(tracks())?;
    let (from, to) = (at(&bench, 8.0, 2, 0.5), at(&bench, 3.5, 1, 0.5));
    bench.drag(from, to);
    assert_eq!(bench.app.free_view.clips, ids(&["three"]));
    // With Ctrl it adds to the selection.
    bench.held = CTRL;
    let (from, to) = (at(&bench, 8.0, 0, 0.5), at(&bench, 6.0, 0, 0.6));
    bench.drag(from, to);
    assert_eq!(bench.app.free_view.clips, ids(&["two", "three"]));
    bench.held = Modifiers::NONE;
    let (from, to) = (at(&bench, 9.0, 0, 0.5), at(&bench, 8.0, 1, 0.5));
    bench.drag(from, to);
    assert!(bench.app.free_view.clips.is_empty(), "A band over nothing clears the selection");
    assert_eq!(places(&bench.app.scene), places(&tracks()));
    Ok(())
}

/// Olga's clip "three" is hidden from Ann until it is revealed.
fn hidden() -> Result<Bench> {
    let mut scene = tracks();
    scene.blind_mode = true;
    scene.clips[1].recorded_by = "Olga".into();
    let mut bench = strip(scene)?;
    bench.join()?;
    bench.app.prefs.zoom = 60.0;
    let clip = bench.clip("three");
    assert!(!free::can_hear(&bench.app.scene, clip, "Ann", bench.app.local()), "The clip has to be hidden");
    Ok(bench)
}

#[test]
fn a_hidden_clip_is_not_offered_for_export() -> Result<()> {
    let mut bench = hidden()?;
    let place = at(&bench, 3.0, 1, 0.6);
    bench.click_with(place, PointerButton::Secondary);
    assert!(!bench.enabled(Role::Button, bench.tr("free.audition")));
    let export = bench.tr("free.exportClip");
    assert!(!bench.shown(Role::Button, export) || !bench.enabled(Role::Button, export));
    Ok(())
}

#[test]
fn a_guest_splits_clip_by_clip_for_hosts_that_know_no_other_way() -> Result<()> {
    let mut scene = tracks();
    scene.tracks[1].claimed_by = Some("Ann".into());
    let mut bench = Bench::new(scene, 20.0)?;
    let host = bench.join()?;
    bench.app.free_view.clips = ids(&["one", "three"]);
    bench.app.free_split(2.5, None);
    let queue = &bench.app.session.joined().context("the room")?.edit_queue;
    assert!(queue.len() == 2 && queue.iter().all(|(_, edit)| matches!(edit, Edit::Free(FreeOp::SplitClip { .. }))));
    bench.deliver();
    assert_eq!(host.snapshot().scene.clips.len(), 5);
    Ok(())
}
