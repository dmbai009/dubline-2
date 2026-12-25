use super::super::widgets::bench::{Bench, dub};
use super::*;
use crate::model::EffectParameters;
use egui::{Key, Role};

fn preset(id: &str, name: &str, semitones: f32) -> (String, Preset) {
    let effects = vec![Effect::new(EffectKind::Robot)];
    let preset = Preset { id: id.into(), name: name.into(), revision: 1, icon: None, effects, pitch: Some(semitones), role: None, created_by: "Ann".into() };
    (id.to_owned(), preset)
}

/// The scene in Edit mode with one line selected and its editor drawn.
fn editing(id: u64, duration: f64) -> Result<Bench> {
    let mut scene = dub();
    scene.editor_mode = EditorMode::Edit;
    let mut bench = Bench::new(scene, duration)?;
    bench.app.select(id, false);
    bench.rest();
    Ok(bench)
}

/// The scene with these lines selected.
fn chosen(scene: Scene, ids: &[u64]) -> Result<Bench> {
    let mut bench = Bench::new(scene, 20.0)?;
    for id in ids {
        bench.app.select(*id, true);
    }
    bench.rest();
    Ok(bench)
}

#[test]
fn looking_at_a_line_leaves_no_draft() -> Result<()> {
    let mut bench = editing(1, 20.0)?;
    let scene = bench.app.scene.clone();
    for protected in [true, false] {
        bench.app.scene.protect_timings = protected;
        for id in 1..=6 {
            bench.app.select(id, false);
            bench.rest();
            assert!(!bench.app.has_scene_drafts(), "line {id}, protected {protected}");
        }
    }
    assert_eq!(bench.app.scene.lines, scene.lines);
    Ok(())
}

#[test]
fn looking_at_a_line_past_the_video_end_leaves_no_draft() -> Result<()> {
    for protected in [false, true] {
        // Line 6 lasts from 13 to 14 s.
        let mut bench = editing(1, 13.8)?;
        bench.app.scene.protect_timings = protected;
        bench.app.select(6, false);
        bench.rest();
        assert_eq!(bench.app.draft.as_ref().map(|line| line.end), Some(14.0), "protected {protected}");
        assert!(!bench.app.has_scene_drafts(), "protected {protected}");
    }
    Ok(())
}

#[test]
fn an_edited_line_waits_for_save_or_reset() -> Result<()> {
    let mut bench = editing(1, 20.0)?;
    let (save, reset) = (bench.tr("save"), bench.tr("editor.resetDraft"));
    assert!(!bench.enabled(Role::Button, save));
    bench.click(bench.find(Role::MultilineTextInput, "Line 1").center());
    bench.type_text("a");
    assert!(bench.app.has_scene_drafts());
    assert_eq!(bench.line(1).caption, "Line 1");
    bench.click_button(reset);
    assert!(!bench.app.has_scene_drafts());
    bench.click(bench.find(Role::MultilineTextInput, "Line 1").center());
    bench.type_text("b");
    bench.click_button(save);
    assert_eq!(bench.line(1).caption, "Line 1b");
    assert!(!bench.app.has_scene_drafts());
    bench.undo();
    assert_eq!(bench.line(1).caption, "Line 1");
    Ok(())
}

#[test]
fn a_line_that_would_end_before_it_starts_cannot_be_saved() -> Result<()> {
    let mut bench = editing(2, 20.0)?;
    let save = bench.tr("save");
    // Start and end stand side by side: 4 and 5 s.
    let end = bench.fields()[1].center();
    bench.click(end);
    bench.type_text("3");
    bench.press(Key::Enter);
    bench.rest();
    assert!(bench.shown(Role::Label, bench.tr("editor.timingOrder")));
    assert!(!bench.enabled(Role::Button, save));
    bench.click(bench.fields()[1].center());
    bench.type_text("6");
    bench.press(Key::Enter);
    bench.rest();
    assert!(!bench.shown(Role::Label, bench.tr("editor.timingOrder")));
    bench.click_button(save);
    assert_eq!((bench.line(2).start, bench.line(2).end), (4.0, 6.0));
    Ok(())
}

#[test]
fn a_mix_gesture_is_one_edit() -> Result<()> {
    let mut bench = chosen(dub(), &[2])?;
    let before = bench.app.scene.clone();
    for (label, side) in [("clip.volume", 0), ("clip.pan", 1)] {
        let slider = bench.find(Role::Slider, bench.tr(label));
        bench.pull(slider.center(), Pos2::new(slider.right() - 1.0, slider.center().y));
        assert_eq!(bench.app.scene.lines, before.lines, "Nothing is sent while the pointer holds {label}");
        bench.button(Pos2::new(slider.right() - 1.0, slider.center().y), egui::PointerButton::Primary, false);
        bench.rest();
        let take = &bench.line(2).take;
        assert_eq!((take.volume, take.pan), if side == 0 { (3.0, 0.0) } else { (1.0, 1.0) }, "{label}");
        bench.undo();
        assert_eq!(bench.app.scene.lines, before.lines, "One undo reverts {label}");
    }
    let slider = bench.find(Role::Slider, bench.tr("clip.volume"));
    bench.click(slider.left_center() + Vec2::new(8.0, 0.0));
    assert_eq!(bench.line(2).take.volume, 0.0);
    bench.double_click(slider.center());
    assert_eq!(bench.line(2).take.volume, 1.0, "A double click resets");
    Ok(())
}

#[test]
fn the_shift_buttons_move_a_take_by_fifty_milliseconds_and_reset_it() -> Result<()> {
    let mut bench = chosen(dub(), &[2])?;
    let earlier = bench.find(Role::Button, "◀");
    let (later, reset) = (bench.beside(Role::Button, "▶", earlier), bench.beside(Role::Button, "⟲", earlier));
    let start = |bench: &Bench| bench.line(2).take.audio_start.map(|start| (start * 1000.0).round() / 1000.0);
    bench.click(earlier.center());
    bench.click(earlier.center());
    assert_eq!(start(&bench), Some(3.9));
    bench.click(later.center());
    assert_eq!(start(&bench), Some(3.95));
    bench.click(reset.center());
    assert_eq!(start(&bench), Some(4.0));
    Ok(())
}

#[test]
fn silence_can_be_trimmed_only_where_speech_was_found() -> Result<()> {
    let trim = |bench: &Bench| format!("{}", bench.tr("trim"));
    let bench = chosen(dub(), &[2])?;
    assert!(!bench.enabled(Role::CheckBox, &trim(&bench)));
    let mut scene = dub();
    let take = &mut scene.lines[1].take;
    (take.trim_start, take.trim_end, take.trim_enabled) = (Some(0.2), Some(0.8), false);
    let mut bench = chosen(scene, &[2])?;
    let label = trim(&bench);
    bench.click(bench.find(Role::CheckBox, &label).center());
    assert!(bench.line(2).take.trim_enabled);
    bench.undo();
    assert!(!bench.line(2).take.trim_enabled);
    Ok(())
}

#[test]
fn the_arrow_keys_change_the_mix_of_a_take() -> Result<()> {
    let mut bench = chosen(dub(), &[2])?;
    let volume = bench.tr("clip.volume");
    bench.focus(Role::Slider, volume);
    bench.press(Key::ArrowRight);
    bench.press(Key::ArrowRight);
    assert!(bench.shown(Role::Label, "106%"), "The new volume is shown");
    // Leaving the slider ends the edit at the latest.
    bench.press(Key::Tab);
    bench.rest();
    bench.app.select(1, false);
    bench.rest();
    assert_eq!(bench.line(2).take.volume, 1.06);
    Ok(())
}

#[test]
fn a_mix_gesture_keeps_what_others_changed_meanwhile() -> Result<()> {
    let mut bench = chosen(dub(), &[2])?;
    let host = bench.join()?;
    bench.app.select(2, false);
    bench.rest();
    let pan = bench.find(Role::Slider, bench.tr("clip.pan"));
    let end = Pos2::new(pan.right() - 1.0, pan.center().y);
    bench.pull(pan.center(), end);
    // Olga makes the same take quieter while Ann still holds its pan.
    let expected = host.snapshot().scene.lines[1].clone();
    let mut line = expected.clone();
    line.take.volume = 0.5;
    host.apply(Edit::UpdateLine { expected, line })?;
    bench.app.take_snapshot(host.snapshot());
    bench.pointer(end);
    bench.button(end, egui::PointerButton::Primary, false);
    bench.rest();
    bench.deliver();
    let take = &host.snapshot().scene.lines[1].take;
    assert_eq!((take.volume, take.pan), (0.5, 1.0));
    Ok(())
}

#[test]
fn another_actors_take_cannot_be_mixed() -> Result<()> {
    let mut scene = dub();
    scene.lines[1].take.recorded_by = Some("Olga".into());
    scene.role_claims.insert("A".into(), "Olga".into());
    let mut bench = Bench::new(scene, 20.0)?;
    bench.join()?;
    for (id, may) in [(2, false), (5, true)] {
        bench.app.select(id, false);
        bench.rest();
        for label in ["clip.volume", "clip.pan"] {
            assert_eq!(bench.enabled(Role::Slider, bench.tr(label)), may, "line {id}, {label}");
        }
    }
    Ok(())
}

#[test]
fn the_owner_of_a_line_cannot_pick_a_voice_for_someone_elses_take() -> Result<()> {
    let mut scene = dub();
    scene.voice_presets.extend([preset("p", "Deep", -3.0)]);
    // Line 2 is Ann's with a take by Olga; line 5 is Olga's with a take by Ann.
    scene.lines[1].take.recorded_by = Some("Olga".into());
    scene.role_claims.extend([("A".into(), "Ann".into()), ("B".into(), "Olga".into())]);
    let mut bench = Bench::new(scene, 20.0)?;
    bench.join()?;
    for (id, may) in [(2, false), (5, true)] {
        bench.app.select(id, false);
        bench.rest();
        assert_eq!(bench.enabled(Role::ComboBox, bench.tr("preset.quick.title")), may, "line {id}");
        assert!(bench.enabled(Role::Slider, bench.tr("clip.volume")), "Line {id} can be mixed");
    }
    // Of both, only her own take gets the preset.
    bench.app.select(2, true);
    bench.rest();
    let title = bench.app.prefs.locale.tf("preset.bulk.title", &[("n", &1), ("total", &2)]);
    assert!(bench.shown(Role::Label, &title));
    Ok(())
}

#[test]
fn several_lines_are_assigned_and_named_in_the_message() -> Result<()> {
    let mut scene = dub();
    scene.lines[0].claimed_by = Some("Bob".into());
    let mut bench = chosen(scene.clone(), &[1, 2])?;
    let first = bench.line(1).clone();
    bench.app.inspector_command(Command::AssignSelected("C".into()), &first);
    let moved: Vec<(u64, &str, Option<&str>)> = bench.app.scene.lines.iter().take(3).map(|line| (line.id, line.character.as_str(), line.claimed_by.as_deref())).collect();
    assert_eq!(moved, [(1, "C", None), (2, "C", None), (3, "B", None)]);
    assert_eq!(bench.toast(), bench.app.prefs.locale.tf("multi.done", &[("moved", &2), ("name", &"C")]));
    bench.undo();
    assert_eq!(bench.app.scene.lines, scene.lines);
    Ok(())
}

#[test]
fn a_refused_assignment_is_not_reported_as_done() -> Result<()> {
    // Both lines already belong to the role: nothing moves.
    let mut bench = chosen(dub(), &[1, 2])?;
    let first = bench.line(1).clone();
    let before = bench.app.scene.clone();
    bench.app.inspector_command(Command::AssignSelected("A".into()), &first);
    assert_eq!(bench.app.scene.lines, before.lines);
    assert_ne!(bench.toast(), bench.app.prefs.locale.tf("multi.done", &[("moved", &2), ("name", &"A")]));
    Ok(())
}

#[test]
fn releasing_several_lines_leaves_the_others_claimed() -> Result<()> {
    let mut scene = dub();
    for id in [0, 2, 3] {
        scene.lines[id].claimed_by = Some("Bob".into());
    }
    let mut bench = Bench::new(scene, 20.0)?;
    bench.host()?;
    for id in [1, 2, 3] {
        bench.app.select(id, true);
    }
    let first = bench.line(1).clone();
    bench.app.inspector_command(Command::ReleaseSelected, &first);
    let host = &bench.app.session.host().context("the room")?;
    let claimed: Vec<u64> = host.snapshot().scene.lines.iter().filter(|line| line.claimed_by.is_some()).map(|line| line.id).collect();
    assert_eq!(claimed, [4]);
    Ok(())
}

#[test]
fn the_mix_of_several_takes_reaches_only_the_recorded_ones() -> Result<()> {
    let mut scene = dub();
    scene.lines[1].take.volume = 2.0;
    let before = scene.clone();
    let mut bench = chosen(scene, &[2, 3, 5])?;
    assert!(bench.shown(Role::Label, bench.tr("clip.mixed")), "Different volumes are not shown as one");
    let slider = bench.find(Role::Slider, bench.tr("clip.volume"));
    bench.drag(slider.center(), Pos2::new(slider.right() - 1.0, slider.center().y));
    assert_eq!((bench.line(2).take.volume, bench.line(5).take.volume), (3.0, 3.0));
    assert!(!bench.shown(Role::Label, bench.tr("clip.mixed")));
    for line in [1, 3, 4, 6] {
        assert_eq!(*bench.line(line), before.lines[line as usize - 1]);
    }
    // The next selection starts from its own values.
    let mut scene = dub();
    scene.lines[2].take = bench.line(5).take.clone();
    (scene.lines[2].take.volume, scene.lines[2].take.asset) = (0.5, Some("recordings/3.wav".into()));
    scene.lines[2].take.id = Some("take-3".into());
    bench.app.adopt(scene, Vec::new());
    bench.app.selected = BTreeSet::from([3, 1]);
    bench.rest();
    assert!(bench.shown(Role::Label, "50%"));
    Ok(())
}

#[test]
fn a_change_to_several_lines_is_undone_in_one_step() -> Result<()> {
    let mut bench = chosen(dub(), &[2, 5])?;
    let before = bench.app.scene.clone();
    let slider = bench.find(Role::Slider, bench.tr("clip.volume"));
    bench.drag(slider.center(), Pos2::new(slider.right() - 1.0, slider.center().y));
    assert_eq!((bench.line(2).take.volume, bench.line(5).take.volume), (3.0, 3.0));
    bench.undo();
    assert_eq!((bench.line(2).take.volume, bench.line(5).take.volume), (1.0, 1.0));
    assert_eq!(bench.app.scene.lines, before.lines);
    Ok(())
}

#[test]
fn one_preset_is_linked_to_every_selected_take_and_detached_again() -> Result<()> {
    let mut scene = dub();
    scene.voice_presets.extend([preset("p", "Deep", -3.0), preset("q", "High", 4.0)]);
    let mut bench = chosen(scene, &[2, 3, 5])?;
    let (choose, apply) = (bench.tr("preset.choose"), bench.tr("char.apply"));
    bench.choose(choose, "High");
    assert!(bench.line(2).take.voice_preset_id.is_none(), "Choosing alone changes nothing");
    bench.click_button(apply);
    for id in [2, 5] {
        let line = bench.line(id);
        assert_eq!(line.take.voice_preset_id.as_deref(), Some("q"), "line {id}");
        assert_eq!(crate::voice::resolve(&bench.app.scene, line, &line.take).0, 4.0);
    }
    assert!(bench.line(3).take.voice_preset_id.is_none());
    bench.choose(choose, bench.tr("preset.quick.detach"));
    bench.click_button(apply);
    for id in [2, 5] {
        let line = bench.line(id);
        assert!(line.take.voice_preset_id.is_none(), "line {id}");
        assert_eq!(crate::voice::resolve(&bench.app.scene, line, &line.take).0, 4.0, "Detaching keeps the sound");
    }
    Ok(())
}

#[test]
fn escape_clears_a_selection_of_lines() -> Result<()> {
    let mut bench = chosen(dub(), &[1, 2])?;
    assert!(bench.shown(Role::Button, bench.tr("multi.clear")));
    bench.press(Key::Escape);
    assert!(bench.app.selected.is_empty());
    Ok(())
}

#[test]
fn the_clear_button_empties_a_selection_of_lines() -> Result<()> {
    let mut bench = chosen(dub(), &[1, 2])?;
    bench.click_button(bench.tr("multi.clear"));
    assert!(bench.app.selected.is_empty() && bench.app.draft.is_none());
    Ok(())
}

#[test]
fn chain_labels_name_the_first_three_effects() {
    let lang = Locale::English;
    let effect = |kind, amount: f32| Effect { amount, ..Effect::new(kind) };
    assert_eq!(chain_label(lang, &[]), lang.tr("effect.none"));
    let pitch = Effect { parameters: EffectParameters { semitones: Some(3.0), ..Default::default() }, ..Effect::new(EffectKind::Pitch) };
    let robot = effect(EffectKind::Robot, 0.5);
    let name = |key: &str| lang.tr(key);
    assert_eq!(chain_label(lang, &[pitch.clone(), robot.clone()]), format!("{} +3 → {} 50%", name("effect.pitch"), name("effect.robot")));
    let off = Effect { enabled: false, ..effect(EffectKind::Echo, 0.254) };
    assert_eq!(chain_label(lang, std::slice::from_ref(&off)), format!("{} 25% ({})", name("effect.echo"), name("fx.disabled")));
    let long = [robot.clone(), robot.clone(), robot.clone(), pitch, off];
    let label = chain_label(lang, &long);
    assert!(label.ends_with(" (+2)"), "{label}");
    assert_eq!(label.matches(name("effect.robot")).count(), 3);
}

#[test]
fn volume_reads_in_percent_and_pan_by_side() {
    let lang = Locale::English;
    let texts = [(0, 1.0), (0, 0.0), (0, 2.996), (1, 0.0), (1, 0.004), (1, -0.2), (1, 1.0)].map(|(field, value)| mix_value(lang, field, value));
    let side = |key: &str, n: i32| lang.tf(key, &[("n", &n)]);
    let center = lang.tr("clip.center").to_owned();
    assert_eq!(texts, ["100%".into(), "0%".into(), "300%".into(), center.clone(), center, side("clip.left", 20), side("clip.right", 100)]);
    assert_eq!([0.0, 1.0, 1.5, 2.0004, 10.25, 100.0].map(trim_float), ["0", "1", "1.5", "2", "10.25", "100"]);
    assert_eq!([signed(0.0, 0), signed(3.0, 0), signed(-0.05, 2)], ["0", "+3", "-0.05"]);
}

#[test]
fn quick_changes_of_a_guest_to_one_take_add_up() -> Result<()> {
    let mut bench = chosen(dub(), &[2])?;
    let host = bench.join()?;
    bench.app.select(2, false);
    bench.rest();
    let later = bench.beside(Role::Button, "▶", bench.find(Role::Button, "◀"));
    bench.click(later.center());
    bench.click(later.center());
    let volume = bench.tr("clip.volume");
    bench.focus(Role::Slider, volume);
    bench.press(Key::ArrowRight);
    bench.press(Key::ArrowRight);
    assert!(bench.app.session.queued_edits() > 1 && bench.shown(Role::Label, "106%"));
    bench.deliver();
    let take = host.snapshot().scene.lines[1].take.clone();
    assert_eq!((take.audio_start.map(|start| (start * 1000.0).round()), take.volume), (Some(4100.0), 1.06));
    // The host has it all, but no snapshot came yet: the next change still builds on it.
    assert_eq!(bench.line(2).take.volume, 1.0);
    bench.press(Key::ArrowRight);
    bench.deliver();
    assert_eq!(host.snapshot().scene.lines[1].take.volume, 1.09);
    bench.app.take_snapshot(host.snapshot());
    assert_eq!(bench.app.newest_line(2).as_ref(), Some(bench.line(2)));
    assert_eq!(bench.line(2).take.volume, 1.09);
    Ok(())
}

#[test]
fn a_change_to_several_lines_keeps_what_a_guest_just_changed_in_one() -> Result<()> {
    let mut bench = chosen(dub(), &[2])?;
    let host = bench.join()?;
    let first = bench.line(2).clone();
    let panned = |line: &Line| Line { take: Take { pan: 0.5, ..line.take.clone() }, ..line.clone() };
    bench.app.inspector_command(Command::Update(panned(&first)), &first);
    let louder = |line: &Line| Line { take: Take { volume: 2.0, ..line.take.clone() }, ..line.clone() };
    let both = vec![louder(bench.line(2)), louder(bench.line(5))];
    bench.app.inspector_command(Command::Bulk(both), &first);
    bench.deliver();
    let scene = host.snapshot().scene;
    assert_eq!((scene.lines[1].take.pan, scene.lines[1].take.volume, scene.lines[4].take.volume), (0.5, 2.0, 2.0));
    assert!(!bench.app.has_scene_drafts());
    Ok(())
}

#[test]
fn an_outdated_copy_of_a_line_is_still_refused() -> Result<()> {
    let mut bench = editing(1, 20.0)?;
    let host = bench.join()?;
    let shown = bench.line(1).clone();
    host.apply(Edit::UpdateLine { expected: shown.clone(), line: Line { caption: "Olga's".into(), ..shown.clone() } })?;
    bench.app.inspector_command(Command::SaveDraft(Line { caption: "Ann's".into(), ..shown.clone() }), &shown);
    bench.deliver();
    assert_eq!(host.snapshot().scene.lines[0].caption, "Olga's");
    assert!(bench.app.has_scene_drafts(), "The text waits as a draft");
    Ok(())
}

#[test]
fn releasing_several_lines_is_undone_in_one_step() -> Result<()> {
    let mut scene = dub();
    for id in [0, 2] {
        scene.lines[id].claimed_by = Some("Bob".into());
    }
    let mut bench = Bench::new(scene.clone(), 20.0)?;
    bench.host()?;
    bench.app.selected = [1, 2, 3].into();
    let first = bench.line(1).clone();
    bench.app.inspector_command(Command::ReleaseSelected, &first);
    assert!(bench.app.scene.lines.iter().all(|line| line.claimed_by.is_none()));
    bench.undo();
    assert_eq!(bench.app.scene.lines, scene.lines);
    Ok(())
}

#[test]
fn the_arrow_keys_change_the_microphone_level() -> Result<()> {
    let mut bench = chosen(dub(), &[1])?;
    let before = bench.app.prefs.mic_gain;
    bench.focus(Role::Slider, bench.tr("micLevel"));
    bench.press(Key::ArrowRight);
    bench.press(Key::ArrowRight);
    assert!((bench.app.prefs.mic_gain - before - 0.2).abs() < 1e-4, "{before} to {}", bench.app.prefs.mic_gain);
    let saved = std::fs::read_to_string(bench.path().join("settings.json"))?;
    let saved: serde_json::Value = serde_json::from_str(&saved)?;
    assert!((saved["mic_gain"].as_f64().context("the level")? - f64::from(bench.app.prefs.mic_gain)).abs() < 1e-4);
    Ok(())
}

#[test]
fn quick_changes_of_a_guest_to_several_takes_add_up() -> Result<()> {
    let mut bench = chosen(dub(), &[2, 5])?;
    let host = bench.join()?;
    bench.app.selected = [2, 5].into();
    bench.rest();
    let volume = bench.tr("clip.volume");
    bench.focus(Role::Slider, volume);
    for _ in 0..3 {
        bench.press(Key::ArrowRight);
    }
    bench.deliver();
    let scene = host.snapshot().scene;
    assert_eq!((scene.lines[1].take.volume, scene.lines[4].take.volume), (1.09, 1.09));
    // Back to the value still on screen.
    for _ in 0..3 {
        bench.press(Key::ArrowLeft);
    }
    bench.deliver();
    let scene = host.snapshot().scene;
    assert_eq!((scene.lines[1].take.volume, scene.lines[4].take.volume), (1.0, 1.0));
    Ok(())
}

/// Two changes of a line made one after the other by a guest, both from what the inspector
/// shows: the host's answer to the first is not on screen yet. Returns the line in the room.
fn two_quick_changes(first: impl FnOnce(&mut Line), second: impl FnOnce(&mut Line)) -> Result<(Bench, Line)> {
    let mut scene = dub();
    for name in ["older", "oldest"] {
        scene.lines[1].take_history.push(Take { asset: Some(format!("recordings/{name}.wav")), id: Some(name.into()), recorded_by: Some("Ann".into()), ..Take::default() });
    }
    let mut bench = chosen(scene, &[2])?;
    let host = bench.join()?;
    let shown = bench.line(2).clone();
    let mut next = shown.clone();
    first(&mut next);
    bench.app.inspector_command(Command::Update(next), &shown);
    let mut next = shown.clone();
    second(&mut next);
    bench.app.inspector_command(Command::Update(next), &shown);
    bench.deliver();
    let line = host.snapshot().scene.lines[1].clone();
    Ok((bench, line))
}

/// The takes of a line by name, the active one first.
fn names(line: &Line) -> Vec<&str> {
    std::iter::once(&line.take).chain(&line.take_history).filter_map(|take| take.id.as_deref()).collect()
}

fn restore(line: &mut Line, index: usize) {
    line.restore_take(index).expect("a previous take");
}

#[test]
fn quick_changes_of_a_guest_to_different_previous_takes_add_up() -> Result<()> {
    let (_, line) = two_quick_changes(|line| line.take_history[0].pinned = true, |line| drop(line.take_history.remove(1)))?;
    assert_eq!((names(&line), line.take_history[0].pinned), (vec!["take-2", "older"], true));
    let (_, line) = two_quick_changes(|line| line.take_history[0].pinned = true, |line| line.take_history[1].pinned = true)?;
    assert!(line.take_history.iter().all(|take| take.pinned));
    let (_, line) = two_quick_changes(|line| drop(line.take_history.remove(0)), |line| drop(line.take_history.remove(1)))?;
    assert_eq!(names(&line), ["take-2"]);
    let (_, line) = two_quick_changes(|line| restore(line, 0), |line| drop(line.take_history.remove(1)))?;
    assert_eq!(names(&line), ["older", "take-2"]);
    Ok(())
}

#[test]
fn removing_a_previous_take_that_was_just_restored_is_refused() -> Result<()> {
    let (bench, line) = two_quick_changes(|line| restore(line, 0), |line| drop(line.take_history.remove(0)))?;
    assert_eq!(names(&line), ["older", "take-2", "oldest"], "The recording that was active stays");
    assert!(!bench.toast().is_empty(), "The guest is told");
    // Nor does a second restore act on another active take than the one shown.
    let (_, line) = two_quick_changes(|line| restore(line, 0), |line| restore(line, 1))?;
    assert_eq!(names(&line), ["older", "take-2", "oldest"]);
    Ok(())
}

#[test]
fn a_take_keeps_its_volume_when_another_one_is_restored_right_after() -> Result<()> {
    let (_, line) = two_quick_changes(|line| line.take.volume = 2.0, |line| restore(line, 0))?;
    assert_eq!(names(&line), ["older", "take-2", "oldest"]);
    assert_eq!((line.take.volume, line.take_history[0].volume), (1.0, 2.0));
    let (_, line) = two_quick_changes(|line| line.take_history[1].pinned = true, |line| restore(line, 1))?;
    assert_eq!((names(&line), line.take.pinned), (vec!["oldest", "take-2", "older"], true));
    Ok(())
}
