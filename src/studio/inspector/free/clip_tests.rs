use super::super::super::widgets::bench::{Bench, tracks};
use super::*;
use egui::{Key, Role};

/// The Free scene with these clips selected.
fn chosen(scene: Scene, clips: &[&str]) -> Result<Bench> {
    let mut bench = Bench::new(scene, 20.0)?;
    bench.app.free_view.clips = clips.iter().map(|id| (*id).to_owned()).collect();
    bench.rest();
    Ok(bench)
}

fn track(bench: &Bench, id: &str) -> FreeTrack {
    free::track(&bench.app.scene, id).cloned().expect("a track")
}

fn near(a: f64, b: f64) -> bool {
    (a - b).abs() < 0.15
}

#[test]
fn dragging_a_place_field_changes_the_clip() -> Result<()> {
    // Clip "one" plays 1–3 s of its recording at 1 s; a drag of 100 points is a second.
    type Place = fn(&Clip) -> (f64, f64, f64, f64);
    let place: Place = |clip| (clip.start, clip.end(), clip.source_in, clip.source_out);
    for (label, points, expected) in [
        ("free.start", 100.0, (2.0, 4.0, 1.0, 3.0)),
        ("free.length", 100.0, (1.0, 4.0, 1.0, 4.0)),
        ("free.trimIn", 100.0, (2.0, 3.0, 2.0, 3.0)),
        ("free.trimOut", 100.0, (1.0, 4.0, 1.0, 4.0)),
    ] {
        let mut bench = chosen(tracks(), &["one"])?;
        let field = bench.field(bench.tr(label)).center();
        bench.drag(field, field + Vec2::new(points, 0.0));
        let (start, end, from, to) = place(bench.clip("one"));
        let right = near(start, expected.0) && near(end, expected.1) && near(from, expected.2) && near(to, expected.3);
        assert!(right, "{label}: {:?} instead of {expected:?}", (start, end, from, to));
        bench.undo();
        assert_eq!(place(bench.clip("one")), (1.0, 3.0, 1.0, 3.0), "{label}: one undo reverts the drag");
    }
    Ok(())
}

#[test]
fn dragging_a_fade_field_changes_the_clip() -> Result<()> {
    for (label, out) in [("free.fadeIn", false), ("free.fadeOut", true)] {
        let mut bench = chosen(tracks(), &["one"])?;
        let field = bench.field(bench.tr(label)).center();
        bench.drag(field, field + Vec2::new(50.0, 0.0));
        let clip = bench.clip("one");
        let (fade, other) = if out { (clip.fade_out, clip.fade_in) } else { (clip.fade_in, clip.fade_out) };
        assert!(near(fade, 0.5) && other == 0.0, "{label}: {fade}");
    }
    Ok(())
}

#[test]
fn a_number_typed_into_a_clip_field_is_applied() -> Result<()> {
    let place = |clip: &Clip| [clip.start, clip.end(), clip.source_in, clip.source_out, clip.fade_in, clip.fade_out].map(|value| (value * 1000.0).round() / 1000.0);
    for (label, typed, expected) in [
        ("free.start", "2.5", [2.5, 4.5, 1.0, 3.0, 0.0, 0.0]),
        ("free.length", "1.5", [1.0, 2.5, 1.0, 2.5, 0.0, 0.0]),
        // The clip "two" starts at 5 s, so it cannot grow further.
        ("free.length", "9", [1.0, 5.0, 1.0, 5.0, 0.0, 0.0]),
        ("free.trimIn", "1.5", [1.5, 3.0, 1.5, 3.0, 0.0, 0.0]),
        ("free.trimOut", "2", [1.0, 2.0, 1.0, 2.0, 0.0, 0.0]),
        ("free.fadeIn", "0.4", [1.0, 3.0, 1.0, 3.0, 0.4, 0.0]),
        ("free.fadeOut", "7", [1.0, 3.0, 1.0, 3.0, 0.0, 2.0]),
    ] {
        let mut bench = chosen(tracks(), &["one"])?;
        bench.click(bench.field(bench.tr(label)).center());
        bench.type_text(typed);
        bench.press(Key::Enter);
        bench.rest();
        assert_eq!(place(bench.clip("one")), expected, "{label} {typed}");
        bench.undo();
        assert_eq!(place(bench.clip("one")), [1.0, 3.0, 1.0, 3.0, 0.0, 0.0], "{label} {typed}");
    }
    Ok(())
}

#[test]
fn a_dragged_gain_is_one_edit_for_every_selected_clip() -> Result<()> {
    for ids in [&["one"][..], &["one", "two"]] {
        let mut bench = chosen(tracks(), ids)?;
        // Each slider is followed by its value: it lies left of the only field of its row.
        let value = bench.find_field_of(" dB");
        let row = bench.find(Role::Label, bench.tr("free.gain"));
        let bottom = Pos2::new(row.left() + MIX_LABEL - 20.0, value.center().y);
        bench.drag(Pos2::new(value.left() - 60.0, value.center().y), bottom);
        for id in ["one", "two", "three"] {
            let expected = if ids.contains(&id) { 0.0 } else { 1.0 };
            assert_eq!(bench.clip(id).gain, expected, "{id} of {ids:?}");
        }
        bench.undo();
        assert!(bench.app.scene.clips.iter().all(|clip| clip.gain == 1.0), "{ids:?}");
    }
    Ok(())
}

#[test]
fn a_typed_gain_is_applied_as_one_edit() -> Result<()> {
    let mut bench = chosen(tracks(), &["one"])?;
    bench.click(bench.find_field_of(" dB").center());
    bench.type_text("-6.5");
    bench.press(Key::Enter);
    bench.rest();
    assert!((gain_db(bench.clip("one").gain) + 6.5).abs() < 1e-3, "{}", decibels(bench.clip("one").gain));
    bench.undo();
    assert_eq!(bench.clip("one").gain, 1.0);
    Ok(())
}

#[test]
fn clips_of_someone_else_cannot_be_edited_in_the_inspector() -> Result<()> {
    let mut scene = tracks();
    scene.tracks[1].claimed_by = Some("Olga".into());
    scene.clips[1].recorded_by = "Olga".into();
    let mut bench = Bench::new(scene, 20.0)?;
    bench.join()?;
    for (clip, may) in [("one", true), ("three", false)] {
        bench.app.free_view.clips = BTreeSet::from([clip.to_owned()]);
        bench.rest();
        for label in ["free.delete", "free.ripple"] {
            assert_eq!(bench.enabled(Role::Button, bench.tr(label)), may, "{clip} {label}");
        }
        for label in ["free.start", "free.length", "free.trimIn", "free.trimOut", "free.fadeIn", "free.fadeOut"] {
            assert_eq!(bench.enabled_at(Role::SpinButton, bench.field(bench.tr(label))), may, "{clip} {label}");
        }
    }
    Ok(())
}

#[test]
fn selected_clips_move_to_the_chosen_track_and_keep_their_times() -> Result<()> {
    let mut bench = chosen(tracks(), &["one", "two"])?;
    bench.choose(bench.tr("free.moveTo"), "C");
    bench.click_button(bench.tr("char.apply"));
    for (id, start) in [("one", 1.0), ("two", 5.0)] {
        assert_eq!((bench.clip(id).track.as_str(), bench.clip(id).start), ("c", start));
    }
    assert_eq!(bench.clip("three").track, "b");
    bench.undo();
    assert!(["one", "two"].iter().all(|id| bench.clip(id).track == "a"), "One undo brings both back");
    bench.click_button(bench.tr("multi.clear"));
    assert!(bench.app.free_view.clips.is_empty());
    Ok(())
}

#[test]
fn only_tracks_one_may_use_are_offered_for_a_move() -> Result<()> {
    let mut bench = Bench::new(tracks(), 20.0)?;
    bench.join()?;
    bench.app.free_view.clips = BTreeSet::from(["one".to_owned(), "two".to_owned()]);
    bench.rest();
    bench.click(bench.find(Role::ComboBox, bench.tr("free.moveTo")).center());
    assert_eq!(bench.labels(Role::ListItem), ["A"], "B and C belong to nobody yet");
    Ok(())
}

/// The Free scene with one track in focus and no clip selected.
fn focused(scene: Scene, id: &str) -> Result<Bench> {
    let mut bench = Bench::new(scene, 20.0)?;
    bench.app.free_view.track = Some(id.to_owned());
    bench.rest();
    Ok(bench)
}

/// The slider of the track inspector, which lies right of the timeline's track headers.
fn slider(bench: &Bench, label: &str) -> Rect {
    let row = bench.find(Role::Button, bench.tr("free.selectTrack"));
    bench.rects(Role::Slider, bench.tr(label)).into_iter().find(|rect| rect.right() > row.left() && rect.left() > row.left()).expect("a slider")
}

#[test]
fn the_track_inspector_changes_volume_pan_mute_and_solo() -> Result<()> {
    let mut bench = focused(tracks(), "b")?;
    let end = |rect: Rect| Pos2::new(rect.right() - 1.0, rect.center().y);
    let volume = slider(&bench, "free.volume");
    bench.drag(volume.center(), end(volume));
    let pan = slider(&bench, "free.pan");
    bench.drag(pan.center(), end(pan));
    bench.click(bench.find(Role::CheckBox, bench.tr("free.mute")).center());
    bench.click(bench.find(Role::CheckBox, bench.tr("free.solo")).center());
    let row = track(&bench, "b");
    assert_eq!((row.volume, row.pan, row.muted, row.solo), (free::MAX_TRACK_VOLUME, 1.0, true, true));
    for _ in 0..4 {
        bench.undo();
    }
    assert_eq!(track(&bench, "b"), tracks().tracks[1], "Each control was one edit");
    assert_eq!(track(&bench, "a"), tracks().tracks[0]);
    Ok(())
}

#[test]
fn the_arrow_keys_change_the_mix_of_a_track() -> Result<()> {
    let mut bench = focused(tracks(), "b")?;
    let row = slider(&bench, "free.pan");
    bench.focus_at(Role::Slider, row);
    bench.press(Key::ArrowRight);
    bench.press(Key::ArrowRight);
    // Leaving the slider ends the edit at the latest.
    bench.press(Key::Tab);
    bench.rest();
    bench.app.free_view.track = Some("a".into());
    bench.rest();
    assert_eq!(track(&bench, "b").pan, 0.04);
    Ok(())
}

#[test]
fn the_track_inspector_selects_renames_and_deletes() -> Result<()> {
    let mut bench = focused(tracks(), "a")?;
    bench.click_button(bench.tr("free.rename"));
    let prompt = bench.app.prompt.take().context("a name is asked for")?;
    assert_eq!(prompt.text.as_deref(), Some("A"));
    bench.click_button(bench.tr("free.deleteTrack"));
    let prompt = bench.app.prompt.take().context("deletion is confirmed first")?;
    assert!(track(&bench, "a").deleted.is_none());
    bench.app.answer(prompt, true, false);
    bench.rest();
    assert!(track(&bench, "a").deleted.is_some());
    let mut bench = focused(tracks(), "a")?;
    bench.click_button(bench.tr("free.selectTrack"));
    assert_eq!(bench.app.free_view.clips, BTreeSet::from(["one".to_owned(), "two".to_owned()]));
    let bench = focused(tracks(), "c")?;
    assert!(!bench.enabled(Role::Button, bench.tr("free.selectTrack")), "An empty track has nothing to select");
    Ok(())
}

#[test]
fn a_guest_takes_a_free_track_before_changing_it() -> Result<()> {
    let mut scene = tracks();
    scene.tracks[1].claimed_by = Some("Olga".into());
    let mut bench = Bench::new(scene, 20.0)?;
    let host = bench.join()?;
    // (track, may change, may take, may release)
    for (id, change, take, release) in [("a", true, false, true), ("b", false, false, false), ("c", false, true, false)] {
        bench.app.free_view.track = Some(id.into());
        bench.rest();
        let holder = track(&bench, id).claimed_by.unwrap_or_default();
        let releasing = bench.app.prefs.locale.tf("free.releaseNamed", &[("name", &holder)]);
        assert_eq!(bench.enabled(Role::Button, bench.tr("free.rename")), change, "{id}");
        assert_eq!(bench.enabled(Role::Button, bench.tr("free.deleteTrack")), change, "{id}");
        assert_eq!(bench.shown(Role::Button, bench.tr("free.takeHint")), take, "{id}");
        assert_eq!(bench.shown(Role::Button, &releasing), release, "{id}");
    }
    bench.click_button(bench.tr("free.takeHint"));
    bench.deliver();
    assert_eq!(host.snapshot().scene.tracks[2].claimed_by.as_deref(), Some("Ann"));
    Ok(())
}

#[test]
fn decibels_and_gain_convert_both_ways() {
    for step in -399..=120 {
        let db = f64::from(step) / 10.0;
        assert!((gain_db(db_gain(db)) - db).abs() < 1e-3, "{db}");
    }
    assert_eq!((gain_db(1.0), db_gain(0.0)), (0.0, 1.0));
    assert_eq!((db_gain(-40.0), gain_db(0.0)), (0.0, -40.0), "The bottom of the slider is silence");
    assert_eq!(gain_db(0.001), -40.0, "Quieter than the slider reaches");
    assert!((db_gain(12.0) - 3.981).abs() < 1e-3);
    assert!(db_gain(40.0) <= MAX_GAIN && gain_db(MAX_GAIN) == 12.0);
}

#[test]
fn escape_drops_a_typed_number_and_another_clip_starts_from_its_own() -> Result<()> {
    let mut bench = chosen(tracks(), &["one"])?;
    let before = bench.app.scene.clips.clone();
    let label = bench.tr("free.start");
    bench.click(bench.field(label).center());
    bench.type_text("2.5");
    bench.press(Key::Escape);
    bench.rest();
    assert_eq!(bench.app.scene.clips, before);
    // Escape also cleared the selection.
    bench.app.free_view.clips = BTreeSet::from(["one".to_owned()]);
    bench.rest();
    // An edit whose clip left the inspector unfinished does not come back later.
    bench.click(bench.field(label).center());
    bench.type_text("2.5");
    for clip in ["three", "one"] {
        bench.app.free_view.clips = BTreeSet::from([clip.to_owned()]);
        bench.ctx.memory_mut(|memory| memory.surrender_focus(memory.focused().unwrap_or(egui::Id::NULL)));
        bench.rest();
        bench.rest();
    }
    assert_eq!(bench.app.scene.clips, before);
    Ok(())
}

#[test]
fn quick_changes_of_a_guest_to_a_track_add_up() -> Result<()> {
    let mut bench = Bench::new(tracks(), 20.0)?;
    let host = bench.join()?;
    bench.app.free_view.track = Some("a".into());
    bench.rest();
    let place = slider(&bench, "free.pan");
    bench.focus_at(Role::Slider, place);
    for _ in 0..3 {
        bench.press(Key::ArrowRight);
    }
    bench.click(bench.find(Role::CheckBox, bench.tr("free.mute")).center());
    bench.deliver();
    let scene = host.snapshot().scene;
    assert_eq!((scene.tracks[0].pan, scene.tracks[0].muted), (0.06, true));
    Ok(())
}

/// The point of the whole window at a time (seconds), on the row of a track.
fn whole(bench: &Bench, seconds: f32, name: &str) -> Pos2 {
    let left = 6.0_f32;
    let x = left + bench.app.prefs.layout.role_column(1600.0 - 2.0 * left) + seconds * 60.0;
    let row = [Role::Button, Role::Label].into_iter().flat_map(|role| bench.rects(role, name)).max_by(|a, b| a.top().total_cmp(&b.top())).expect("a track");
    Pos2::new(x, row.center().y + 12.0)
}

/// The inspector of clip "one" with a new start typed and not confirmed.
fn typed() -> Result<Bench> {
    let mut bench = Bench::new(tracks(), 20.0)?;
    bench.app.prefs.zoom = 60.0;
    bench.app.tl.fit = false;
    bench.app.free_view.clips = BTreeSet::from(["one".to_owned()]);
    bench.rest();
    bench.click(bench.field(bench.tr("free.start")).center());
    bench.type_text("2.5");
    Ok(bench)
}

#[test]
fn a_typed_number_survives_a_drag_of_another_clip() -> Result<()> {
    let mut bench = typed()?;
    let from = whole(&bench, 3.0, "B");
    bench.drag(from, from + Vec2::new(240.0, 0.0));
    assert!(bench.clip("three").start > 5.0, "the place is right: {}", bench.clip("three").start);
    bench.click(Pos2::new(5.0, 1890.0));
    assert_eq!(bench.clip("one").start, 2.5);
    Ok(())
}

#[test]
fn a_typed_number_does_not_undo_a_later_drag() -> Result<()> {
    let mut bench = typed()?;
    let from = whole(&bench, 2.0, "A");
    bench.drag(from, from + Vec2::new(480.0, 0.0));
    let dragged = bench.clip("one").start;
    assert!(near(dragged, 10.5), "8 s from where the number put it: {dragged}");
    bench.click(Pos2::new(5.0, 1890.0));
    assert_eq!(bench.clip("one").start, dragged);
    Ok(())
}

#[test]
fn a_typed_number_of_a_guest_is_sent_once_at_a_press_elsewhere() -> Result<()> {
    let mut bench = Bench::new(tracks(), 20.0)?;
    let host = bench.join()?;
    bench.app.free_view.clips = BTreeSet::from(["one".to_owned()]);
    bench.rest();
    bench.click(bench.field(bench.tr("free.start")).center());
    bench.type_text("2.5");
    let elsewhere = Pos2::new(5.0, 1890.0);
    bench.pointer(elsewhere);
    bench.button(elsewhere, egui::PointerButton::Primary, true);
    assert_eq!(bench.app.session.queued_edits(), 1);
    bench.pointer(elsewhere + Vec2::new(60.0, 0.0));
    bench.button(elsewhere, egui::PointerButton::Primary, false);
    bench.rest();
    assert_eq!(bench.app.session.queued_edits(), 1);
    bench.deliver();
    assert_eq!(free::clip(&host.snapshot().scene, "one").map(|clip| clip.start), Some(2.5));
    Ok(())
}
