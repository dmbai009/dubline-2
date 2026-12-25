use super::super::widgets::bench::{Bench, dub};
use super::*;
use egui::{Key, Modifiers, PointerButton, Role};

const CTRL: Modifiers = Modifiers { alt: false, ctrl: true, shift: false, mac_cmd: false, command: true };

/// Where [`strip`] draws the timeline: 60 points a second, rows of 80 points from 60 down.
const STRIP: Rect = Rect::from_min_max(Pos2::ZERO, Pos2::new(1600.0, 700.0));

fn draw_strip(app: &mut Studio, ui: &mut Ui) {
    app.timeline_body(ui, STRIP);
}

/// The timeline alone.
fn strip(scene: Scene) -> Result<Bench> {
    let mut bench = Bench::new(scene, 40.0)?;
    bench.app.prefs.zoom = 60.0;
    bench.app.tl.fit = false;
    bench.part = Some(draw_strip);
    bench.rest();
    Ok(bench)
}

fn editing() -> Scene {
    Scene { editor_mode: EditorMode::Edit, ..dub() }
}

/// The point of the strip at a time, in the middle of a role's row.
fn at(bench: &Bench, seconds: f32, row: usize) -> Pos2 {
    Pos2::new(bench.app.prefs.layout.role_column(1600.0) + seconds * 60.0, 100.0 + 80.0 * row as f32)
}

fn set(ids: &[u64]) -> BTreeSet<u64> {
    ids.iter().copied().collect()
}

fn starts(bench: &Bench) -> Vec<f64> {
    bench.app.scene.lines.iter().map(|line| (line.start * 1000.0).round() / 1000.0).collect()
}

/// Grabs the handle of a role by row and lets it go at the height `y`.
fn move_role(bench: &mut Bench, row: usize, y: f32) {
    let mut handles = bench.rects(Role::Button, "⠿");
    handles.sort_by(|a, b| a.top().total_cmp(&b.top()));
    let from = handles[row].center();
    bench.drag(from, Pos2::new(from.x, y));
}

#[test]
fn a_role_dropped_on_another_lands_above_or_below_it() -> Result<()> {
    // Rows of A, B and C: 60–140, 140–220 and 220–300.
    for (row, y, expected) in [
        (0, 290.0, ["B", "C", "A"]),
        (0, 230.0, ["B", "A", "C"]),
        (0, 210.0, ["B", "A", "C"]),
        (2, 70.0, ["C", "A", "B"]),
        (2, 130.0, ["A", "C", "B"]),
        (1, 500.0, ["A", "B", "C"]),
        (1, 10.0, ["A", "B", "C"]),
    ] {
        let mut bench = strip(editing())?;
        move_role(&mut bench, row, y);
        assert_eq!(*bench.app.track_order(), expected, "row {row} to {y}");
        assert!(bench.app.tl.role_drag.is_none());
    }
    Ok(())
}

#[test]
fn a_role_dropped_on_its_own_row_stays_in_place() -> Result<()> {
    for y in [66.0, 130.0] {
        let mut bench = strip(editing())?;
        move_role(&mut bench, 0, y);
        assert_eq!(*bench.app.track_order(), ["A", "B", "C"], "let go at {y}");
    }
    Ok(())
}

#[test]
fn the_role_menu_moves_a_role_one_place() -> Result<()> {
    let mut bench = strip(editing())?;
    let menu = |bench: &mut Bench, role: &str| {
        let name = bench.find(Role::Label, role).center();
        bench.click_with(name, PointerButton::Secondary);
    };
    let (up, down) = (bench.tr("menu.moveUp"), bench.tr("menu.moveDown"));
    menu(&mut bench, "B");
    bench.click_button(up);
    assert_eq!(*bench.app.track_order(), ["B", "A", "C"]);
    menu(&mut bench, "B");
    assert!(!bench.enabled(Role::Button, up));
    bench.click_button(down);
    assert_eq!(*bench.app.track_order(), ["A", "B", "C"]);
    menu(&mut bench, "C");
    assert!(!bench.enabled(Role::Button, down));
    assert!(bench.enabled(Role::Button, up));
    Ok(())
}

#[test]
fn ctrl_and_shift_clicks_build_a_selection() -> Result<()> {
    let mut bench = strip(editing())?;
    bench.click(at(&bench, 1.5, 0));
    assert_eq!(bench.app.selected, set(&[1]));
    bench.held = CTRL;
    bench.click(at(&bench, 7.5, 1));
    bench.click(at(&bench, 13.5, 2));
    assert_eq!(bench.app.selected, set(&[1, 4, 6]));
    bench.click(at(&bench, 7.5, 1));
    assert_eq!(bench.app.selected, set(&[1, 6]));
    bench.held = Modifiers::NONE;
    bench.click(at(&bench, 1.5, 0));
    assert_eq!(bench.app.selected, set(&[1]));
    bench.held = Modifiers::SHIFT;
    bench.click(at(&bench, 7.5, 1));
    assert_eq!(bench.app.selected, set(&[1, 2, 3, 4]), "Everything between the two on both roles");
    // The keys act on what is selected.
    bench.held = Modifiers::NONE;
    bench.part = None;
    bench.app.tl.fit = true;
    bench.press(Key::Delete);
    assert_eq!(bench.app.scene.lines.iter().map(|line| line.id).collect::<Vec<_>>(), [5, 6]);
    Ok(())
}

#[test]
fn a_line_taken_out_of_the_selection_stays_out() -> Result<()> {
    let mut bench = strip(editing())?;
    bench.click(at(&bench, 1.5, 0));
    bench.held = CTRL;
    bench.click(at(&bench, 4.5, 0));
    bench.click(at(&bench, 4.5, 0));
    assert_eq!(bench.app.selected, set(&[1]));
    bench.held = Modifiers::NONE;
    bench.part = None;
    bench.press(Key::ArrowRight);
    bench.press(Key::ArrowRight);
    assert_eq!(starts(&bench)[..2], [1.2, 4.0]);
    assert_eq!(bench.app.selected, set(&[1]));
    Ok(())
}

#[test]
fn a_line_taken_out_of_the_selection_keeps_its_role() -> Result<()> {
    let mut bench = Bench::new(editing(), 40.0)?;
    for id in [1, 2, 2] {
        bench.app.select(id, true);
    }
    assert_eq!(bench.app.selected, set(&[1]));
    bench.key(Key::ArrowDown, Modifiers::ALT);
    bench.key(Key::ArrowDown, Modifiers::ALT);
    assert_eq!((bench.line(1).character.as_str(), bench.line(2).character.as_str()), ("C", "A"));
    Ok(())
}

#[test]
fn shift_click_selects_only_the_lines_shown() -> Result<()> {
    let mut bench = strip(editing())?;
    // Hides the recorded lines 2 and 5.
    bench.app.tl.status = Status::Unrecorded;
    bench.rest();
    bench.click(at(&bench, 1.5, 0));
    bench.held = Modifiers::SHIFT;
    bench.click(at(&bench, 7.5, 1));
    assert_eq!(bench.app.selected, set(&[1, 3, 4]));
    Ok(())
}

#[test]
fn quick_nudges_of_a_guest_add_up() -> Result<()> {
    let mut bench = Bench::new(editing(), 40.0)?;
    let host = bench.join()?;
    bench.app.select(1, false);
    for _ in 0..3 {
        bench.press(Key::ArrowRight);
    }
    bench.deliver();
    let line = &host.snapshot().scene.lines[0];
    assert_eq!(((line.start * 1000.0).round(), (line.end * 1000.0).round()), (1300.0, 2300.0));
    assert!(!bench.app.has_scene_drafts());
    Ok(())
}

#[test]
fn a_nudge_of_a_guest_reaches_the_host() -> Result<()> {
    let mut bench = Bench::new(editing(), 40.0)?;
    let host = bench.join()?;
    bench.app.select(1, false);
    for round in 1..=3 {
        bench.press(Key::ArrowRight);
        bench.deliver();
        bench.app.take_snapshot(host.snapshot());
        assert_eq!((host.snapshot().scene.lines[0].start * 10.0).round(), f64::from(10 + round));
    }
    assert!(!bench.app.has_scene_drafts());
    Ok(())
}

#[test]
fn filters_decide_which_lines_are_shown() -> Result<()> {
    let mut scene = dub();
    scene.lines[1].needs_retake = true;
    scene.role_claims.insert("B".into(), "Ann".into());
    scene.lines[5].claimed_by = Some("Ann".into());
    scene.lines[0].claimed_by = Some("Olga".into());
    let mut bench = Bench::new(scene, 20.0)?;
    bench.join()?;
    let shown = |bench: &Bench| -> Vec<u64> { bench.app.scene.lines.iter().filter(|line| bench.app.line_visible(line)).map(|line| line.id).collect() };
    let filter = |bench: &mut Bench, scope, status| (bench.app.tl.scope, bench.app.tl.status) = (scope, status);
    for (scope, status, expected) in [
        (Scope::All, Status::All, &[1, 2, 3, 4, 5, 6][..]),
        (Scope::All, Status::Recorded, &[2, 5]),
        (Scope::All, Status::Unrecorded, &[1, 3, 4, 6]),
        (Scope::All, Status::Retake, &[2]),
        (Scope::Mine, Status::All, &[3, 4, 5, 6]),
        (Scope::Mine, Status::Unrecorded, &[3, 4, 6]),
        (Scope::Choose, Status::All, &[]),
    ] {
        filter(&mut bench, scope, status);
        assert_eq!(shown(&bench), expected);
    }
    bench.app.tl.roles = BTreeSet::from(["A".to_owned()]);
    assert_eq!(shown(&bench), [1, 2]);
    bench.app.tl.overrides = BTreeMap::from([(1, false), (6, true)]);
    assert_eq!(shown(&bench), [2, 6]);
    filter(&mut bench, Scope::Choose, Status::Recorded);
    assert_eq!(shown(&bench), [2]);
    // A line that was looked up shows through every filter until another is chosen.
    bench.app.reveal_line(3);
    assert_eq!(shown(&bench), [2, 3]);
    bench.app.timeline_action(Action::Select(2, false, false));
    assert_eq!(shown(&bench), [2]);
    Ok(())
}

#[test]
fn search_finds_captions_roles_and_numbers_in_order_of_time() -> Result<()> {
    let mut scene = dub();
    for (index, caption) in ["Привет, мир", "Good night", "мир", "GOOD morning", "", "a #2 b"].into_iter().enumerate() {
        scene.lines[index].caption = caption.into();
    }
    scene.lines[2].start = 0.5;
    let mut bench = Bench::new(scene, 20.0)?;
    let mut find = |text: &str| {
        bench.app.filter = text.into();
        bench.app.search_results()
    };
    assert_eq!(find(""), [3, 1, 2, 4, 5, 6]);
    assert_eq!(find("  МИР "), [3, 1], "Case and outer spaces do not matter");
    assert_eq!(find("good"), [2, 4]);
    assert_eq!(find("c"), [6], "The role C");
    assert_eq!(find("#2"), [1], "The second line, not a caption with that text");
    assert!(find("#9").is_empty());
    assert!(find("nothing").is_empty());
    bench.app.tl.status = Status::Recorded;
    bench.app.filter = "good".into();
    assert_eq!(bench.app.search_results(), [2]);
    Ok(())
}

#[test]
fn enter_walks_the_search_results_in_a_circle() -> Result<()> {
    let mut bench = Bench::new(dub(), 20.0)?;
    bench.key(Key::F, CTRL);
    bench.rest();
    bench.type_text("line");
    assert!(bench.app.draft.is_none(), "Typing selects nothing and presses no shortcut");
    let mut walk = |modifiers| {
        bench.key(Key::Enter, modifiers);
        bench.rest();
        bench.app.draft.as_ref().map(|line| line.id)
    };
    let there: Vec<_> = (0..7).map(|_| walk(Modifiers::NONE)).collect();
    // By start time, then id.
    assert_eq!(there, [1, 3, 2, 4, 5, 6, 1].map(Some));
    assert_eq!([walk(Modifiers::SHIFT), walk(Modifiers::SHIFT)], [6, 5].map(Some));
    bench.press(Key::Escape);
    bench.rest();
    assert!(!bench.app.show_search && bench.app.filter.is_empty());
    Ok(())
}

#[test]
fn dragging_a_take_shifts_its_sound_in_one_edit() -> Result<()> {
    let mut bench = strip(dub())?;
    let (from, to) = (at(&bench, 4.5, 0), at(&bench, 5.25, 0));
    bench.drag(from, to);
    let start = bench.line(2).take.audio_start.context("a start")?;
    assert!((start - 4.75).abs() < 0.002, "{start}");
    assert_eq!((bench.line(2).start, bench.line(2).end), (4.0, 5.0), "The line itself stays");
    bench.undo();
    assert_eq!(bench.app.scene.lines, dub().lines);
    // Never before the video.
    bench.app.timeline_action(Action::TakeShift(2, 4.0, None, -9.0));
    assert_eq!(bench.line(2).take.audio_start, Some(0.0));
    Ok(())
}

#[test]
fn shift_dragging_a_take_sets_the_microphone_delay_within_a_second() -> Result<()> {
    for (seconds, before, expected) in [(0.25, 100.0, -150.0), (-0.25, 0.0, 250.0), (3.0, 0.0, -1000.0), (-3.0, 0.0, 1000.0)] {
        let mut scene = dub();
        scene.take_latency.insert("Ann".into(), before);
        let mut bench = strip(scene)?;
        bench.held = Modifiers::SHIFT;
        let (from, to) = (at(&bench, 4.5, 0), at(&bench, 4.5 + seconds, 0));
        bench.drag(from, to);
        let delay = bench.app.scene.take_latency.get("Ann").copied().unwrap_or_default();
        assert!((delay - expected).abs() < 1.5, "{seconds} s from {before} ms: {delay}");
        assert_eq!(bench.app.scene.lines, dub().lines, "The takes themselves stay");
    }
    Ok(())
}

#[test]
fn a_guests_new_delay_keeps_the_noise_reduction_just_chosen() -> Result<()> {
    let mut scene = dub();
    scene.noise_reduction.actors.insert("Ann".into(), model::NoiseSetting { enabled: false, strength: 0.3 });
    let mut bench = strip(scene)?;
    let host = bench.join()?;
    let noise = model::NoiseSetting { enabled: true, strength: 0.8 };
    bench.app.edit_room(Edit::ActorAudio { noise: noise.clone(), delay: 0.0 });
    bench.app.timeline_action(Action::TakeShift(2, 4.0, Some(0.0), -0.1));
    bench.deliver();
    let scene = host.snapshot().scene;
    assert_eq!((scene.noise_reduction.actors.get("Ann"), scene.take_latency.get("Ann")), (Some(&noise), Some(&100.0)));
    Ok(())
}

#[test]
fn the_edges_of_a_take_trim_it_and_a_double_click_brings_them_back() -> Result<()> {
    let mut bench = strip(dub())?;
    let trim = |bench: &Bench| {
        let take = &bench.line(2).take;
        (take.trim_enabled, take.trim_start.unwrap_or(-1.0), take.trim_end.unwrap_or(-1.0))
    };
    let near = |(on, from, to): (bool, f64, f64), start: f64, end: f64| on && (from - start).abs() < 0.021 && (to - end).abs() < 0.021;
    let (from, to) = (at(&bench, 5.0, 0) - Vec2::new(2.0, 0.0), at(&bench, 4.75, 0));
    bench.drag(from, to);
    assert!(near(trim(&bench), 0.0, 0.78), "{:?}", trim(&bench));
    let (from, to) = (at(&bench, 4.0, 0) + Vec2::new(2.0, 0.0), at(&bench, 4.25, 0));
    bench.drag(from, to);
    assert!(near(trim(&bench), 0.22, 0.78), "{:?}", trim(&bench));
    assert_eq!((bench.line(2).start, bench.line(2).take.audio_start), (4.0, Some(4.0)));
    bench.double_click(at(&bench, 4.78, 0));
    assert!(near(trim(&bench), 0.22, 1.0), "{:?}", trim(&bench));
    bench.double_click(at(&bench, 4.22, 0));
    assert!(near(trim(&bench), 0.0, 1.0), "{:?}", trim(&bench));
    Ok(())
}

#[test]
fn zooming_keeps_the_time_under_the_pointer() -> Result<()> {
    let mut bench = Bench::new(dub(), 600.0)?;
    let label = bench.app.prefs.layout.role_column(STRIP.width());
    let time = |bench: &Bench, x: f32| (bench.app.tl.scroll.x + x - label) / bench.app.prefs.zoom;
    bench.app.prefs.zoom = 60.0;
    bench.app.tl.scroll.x = 6000.0;
    let x = label + 300.0;
    for next in [90.0, 30.0, 1e6] {
        let before = time(&bench, x);
        bench.app.set_zoom(STRIP, next, x, None);
        assert!((time(&bench, x) - before).abs() < 0.01, "to {next}");
        assert!(!bench.app.tl.fit);
    }
    bench.app.set_zoom(STRIP, 0.0, x, None);
    // Out as far as the whole scene fits, in as far as the limit.
    assert_eq!(bench.app.prefs.zoom, bench.app.fit_zoom(STRIP));
    bench.app.set_zoom(STRIP, 1e6, x, Some(100.0));
    assert_eq!(bench.app.prefs.zoom, ZOOM_MAX);
    assert!((time(&bench, x) - 100.0).abs() < 0.01);
    // At the very start there is nothing to scroll back to.
    bench.app.tl.scroll.x = 0.0;
    bench.app.set_zoom(STRIP, 40.0, label, None);
    assert_eq!(bench.app.tl.scroll.x, 0.0);
    Ok(())
}

#[test]
fn ctrl_and_the_wheel_zoom_around_the_pointer() -> Result<()> {
    let mut bench = strip(dub())?;
    let pointer = at(&bench, 10.0, 0);
    bench.pointer(pointer);
    bench.held = CTRL;
    let wheel = |y: f32| egui::Event::MouseWheel { unit: egui::MouseWheelUnit::Line, delta: Vec2::new(0.0, y), phase: egui::TouchPhase::Move, source: egui::MouseWheelSource::Unknown, modifiers: CTRL };
    for _ in 0..3 {
        bench.frame(vec![wheel(1.0)]);
    }
    for _ in 0..30 {
        bench.rest();
    }
    let zoom = bench.app.prefs.zoom;
    assert!(zoom > 61.0 && zoom <= ZOOM_MAX, "{zoom}");
    let label = bench.app.prefs.layout.role_column(STRIP.width());
    assert!(((bench.app.tl.scroll.x + pointer.x - label) / zoom - 10.0).abs() < 0.05);
    Ok(())
}

#[test]
fn the_whole_scene_fits_whatever_its_length() -> Result<()> {
    for (lines, duration) in [(false, 0.5), (true, 20.0), (true, 7200.0)] {
        let mut scene = dub();
        if !lines {
            scene.lines.clear();
        }
        let bench = Bench::new(scene, duration)?;
        let zoom = bench.app.fit_zoom(STRIP);
        let tracks = STRIP.width() - bench.app.prefs.layout.role_column(STRIP.width());
        assert!(zoom > 0.0 && zoom <= ZOOM_MAX, "{duration}: {zoom}");
        assert!(duration as f32 * zoom <= tracks, "{duration} s at {zoom}");
        assert!(bench.app.zoom_floor(STRIP) <= zoom);
    }
    Ok(())
}

#[test]
fn a_line_is_duplicated_after_itself_without_its_take() -> Result<()> {
    let mut bench = strip(editing())?;
    bench.app.clip_command(ClipCommand::Duplicate(2));
    let copy = bench.app.scene.lines.last().context("a copy")?.clone();
    assert_eq!((copy.id, copy.start, copy.end, copy.character.as_str(), copy.caption.as_str()), (7, 5.0, 6.0, "A", "Line 2"));
    assert!(copy.take.asset.is_none() && copy.claimed_by.is_none());
    assert_eq!(bench.app.selected, set(&[7]));
    // No room behind the last line of the video: the copy lies over it.
    bench.app.info = Some(media::VideoInfo { duration: 14.5, ..Default::default() });
    bench.app.clip_command(ClipCommand::Duplicate(6));
    let copy = bench.app.scene.lines.last().context("a copy")?;
    assert_eq!((copy.start, copy.end), (13.0, 14.0));
    Ok(())
}

#[test]
fn the_line_menu_offers_what_the_mode_and_the_owner_allow() -> Result<()> {
    let open = |bench: &mut Bench, seconds: f32, row: usize| {
        bench.press(Key::Escape);
        bench.click(at(bench, 30.0, 4));
        let place = at(bench, seconds, row);
        bench.click_with(place, PointerButton::Secondary);
    };
    let mut bench = strip(editing())?;
    open(&mut bench, 1.5, 0);
    for key in ["menu.editLine", "menu.duplicate", "editor.delete", "menu.copyText"] {
        assert!(bench.enabled(Role::Button, bench.tr(key)), "{key}");
    }
    assert!(!bench.shown(Role::Button, bench.tr("playTake")), "There is no take yet");
    bench.app.scene.protect_timings = true;
    open(&mut bench, 1.5, 0);
    for (key, on) in [("menu.editLine", true), ("menu.duplicate", false), ("editor.delete", false), ("menu.copyText", true)] {
        assert_eq!(bench.enabled(Role::Button, bench.tr(key)), on, "{key} with protected timings");
    }
    // In a room's Dub mode: Ann's own take, and a line of Olga.
    let mut scene = dub();
    scene.lines[1].claimed_by = Some("Ann".into());
    scene.lines[2].claimed_by = Some("Olga".into());
    let mut bench = strip(scene)?;
    bench.join()?;
    bench.app.prefs.zoom = 60.0;
    open(&mut bench, 4.5, 0);
    assert!(bench.enabled(Role::Button, bench.tr("menu.deleteTake")));
    assert!(bench.enabled(Role::Button, bench.tr("release.line")));
    assert!(!bench.shown(Role::Button, bench.tr("menu.retake")), "Only moderators ask for a new take");
    open(&mut bench, 1.5, 1);
    for key in ["menu.deleteTake", "release.line", "claim.line", "menu.duplicate"] {
        assert!(!bench.shown(Role::Button, bench.tr(key)), "{key} on a line of Olga");
    }
    Ok(())
}

#[test]
fn menu_commands_reach_the_line_they_were_opened_on() -> Result<()> {
    let mut scene = dub();
    scene.lines[1].needs_retake = true;
    scene.lines[1].retake_comment = Some("louder".into());
    let mut bench = strip(scene)?;
    bench.app.select(1, false);
    bench.app.clip_command(ClipCommand::Retake(2, false));
    assert_eq!((bench.line(2).needs_retake, bench.line(2).retake_comment.as_deref()), (false, None));
    bench.app.clip_command(ClipCommand::Retake(2, true));
    let prompt = bench.app.prompt.take().context("a note is asked for")?;
    bench.app.answer(prompt::Prompt { text: Some("slower".into()), ..prompt }, true, false);
    assert_eq!((bench.line(2).needs_retake, bench.line(2).retake_comment.as_deref()), (true, Some("slower")));
    bench.app.clip_command(ClipCommand::Inspector(2, inspector::Command::Reassign("C".into())));
    let prompt = bench.app.prompt.take().context("the move is confirmed")?;
    assert_eq!(bench.line(2).character, "A");
    bench.app.answer(prompt, true, false);
    assert_eq!(bench.line(2).character, "C");
    bench.app.clip_command(ClipCommand::Copy(3));
    bench.rest();
    assert_eq!(bench.toast(), bench.tr("menu.copied"));
    Ok(())
}

/// The whole studio with the picker of roles and lines open.
fn picking() -> Result<Bench> {
    let mut bench = Bench::new(dub(), 20.0)?;
    bench.app.tl.scope = Scope::Choose;
    bench.rest();
    bench.click_button(bench.tr("filter.choose"));
    assert!(bench.app.tl.picker);
    Ok(bench)
}

#[test]
fn the_picker_chooses_roles_and_single_lines() -> Result<()> {
    let mut bench = picking()?;
    let shown = |bench: &Bench| -> Vec<u64> { bench.app.scene.lines.iter().filter(|line| bench.app.line_visible(line)).map(|line| line.id).collect() };
    assert!(shown(&bench).is_empty());
    bench.click(bench.find(Role::CheckBox, "A").center());
    assert_eq!(shown(&bench), [1, 2]);
    // The first line in the list is line 1.
    bench.click_button(bench.tr("filter.exclude"));
    assert_eq!(shown(&bench), [2]);
    bench.click_button("− #1 ×");
    assert_eq!(shown(&bench), [1, 2]);
    bench.click(bench.find(Role::CheckBox, "A").center());
    bench.click_button(bench.tr("filter.include"));
    assert_eq!(shown(&bench), [1]);
    bench.click_button(bench.tr("filter.allRoles"));
    assert_eq!(shown(&bench).len(), 6);
    bench.click_button(bench.tr("filter.reset"));
    assert!(!bench.app.tl.picker && bench.app.tl.scope == Scope::All && bench.app.tl.roles.is_empty());
    Ok(())
}

#[test]
fn the_picker_closes_on_escape_and_on_a_click_beside_it() -> Result<()> {
    let mut bench = picking()?;
    bench.press(Key::Escape);
    assert!(!bench.app.tl.picker);
    let mut bench = picking()?;
    bench.click(Pos2::new(5.0, 1890.0));
    assert!(!bench.app.tl.picker);
    Ok(())
}

#[test]
fn choosing_a_line_keeps_the_picker_open() -> Result<()> {
    let mut bench = picking()?;
    // Numbers follow time: line 4 is the fourth.
    bench.choose(bench.tr("filter.line"), "#4 · B · Line 4");
    assert_eq!(bench.app.tl.picker_line, 3);
    assert!(bench.app.tl.picker);
    Ok(())
}

/// The strip with the audio lanes open: "original" at 94–182 and "dub" at 182–270.
fn mixing(scene: Scene) -> Result<Bench> {
    let mut bench = strip(scene)?;
    bench.app.tl.audio_open = true;
    bench.rest();
    Ok(bench)
}

fn channel(bench: &Bench, key: &str) -> Rect {
    bench.find(Role::Slider, &format!("{} volume", bench.tr(key)))
}

#[test]
fn a_channel_gesture_is_one_edit_of_the_project_mix() -> Result<()> {
    let mut bench = mixing(dub())?;
    let slider = channel(&bench, "studio.dub");
    let end = Pos2::new(slider.right() - 1.0, slider.center().y);
    bench.pull(slider.center(), end);
    assert_eq!(bench.app.scene.mix, dub().mix, "Nothing is saved while the pointer holds the slider");
    bench.button(end, PointerButton::Primary, false);
    bench.rest();
    assert_eq!(bench.app.scene.mix.dub.volume, 1.5);
    let mute = bench.beside(Role::Button, "M", bench.find(Role::Label, bench.tr("studio.dub")));
    bench.click(mute.center());
    assert!(bench.app.scene.mix.dub.muted);
    let offset = bench.fields()[0].center();
    bench.drag(offset, offset + Vec2::new(50.0, 0.0));
    let moved = bench.app.scene.mix.original.offset;
    assert!((moved - 0.5).abs() < 0.1, "{moved}");
    for _ in 0..3 {
        bench.undo();
    }
    assert_eq!(bench.app.scene.mix, dub().mix);
    assert!(bench.app.monitor.is_none());
    Ok(())
}

#[test]
fn a_typed_channel_offset_is_applied() -> Result<()> {
    let mut bench = mixing(dub())?;
    bench.click(bench.fields()[0].center());
    bench.type_text("1.5");
    bench.press(Key::Enter);
    bench.rest();
    assert_eq!(bench.app.scene.mix.original.offset, 1.5);
    Ok(())
}

#[test]
fn the_arrow_keys_change_the_volume_of_a_channel() -> Result<()> {
    let mut bench = mixing(dub())?;
    let before = bench.app.scene.mix.dub.volume;
    let place = channel(&bench, "studio.dub");
    bench.focus_at(Role::Slider, place);
    bench.press(Key::ArrowLeft);
    // Leaving the slider ends the edit at the latest.
    bench.press(Key::Tab);
    bench.rest();
    let volume = bench.app.scene.mix.dub.volume;
    assert!((before - volume - 0.015).abs() < 1e-4, "{before} to {volume}");
    Ok(())
}

#[test]
fn a_personal_mix_leaves_the_project_mix_alone() -> Result<()> {
    let mut bench = mixing(dub())?;
    bench.choose(bench.tr("studio.mixMode"), bench.tr("studio.monitor"));
    let slider = channel(&bench, "studio.dub");
    bench.click(slider.right_center() - Vec2::new(1.0, 0.0));
    assert_eq!(bench.app.monitor.as_ref().map(|mix| mix.dub.volume), Some(1.5));
    assert_eq!(bench.app.scene.mix, dub().mix);
    assert!(!bench.enabled_at(Role::SpinButton, bench.fields()[0]), "The offset belongs to the project");
    bench.click(bench.find(Role::Button, "⟲").center());
    assert_eq!(bench.app.monitor.as_ref(), Some(&dub().mix));
    // A guest without the right to mix moves only what they hear themselves.
    let mut bench = mixing(dub())?;
    bench.join()?;
    let slider = channel(&bench, "studio.dub");
    bench.click(slider.right_center() - Vec2::new(1.0, 0.0));
    assert_eq!(bench.app.monitor.as_ref().map(|mix| mix.dub.volume), Some(1.5));
    assert_eq!(bench.app.session.queued_edits(), 0);
    Ok(())
}

#[test]
fn a_nudge_and_a_change_of_role_by_a_guest_add_up() -> Result<()> {
    let mut bench = Bench::new(editing(), 40.0)?;
    let host = bench.join()?;
    bench.app.select(1, false);
    bench.press(Key::ArrowRight);
    bench.key(Key::ArrowDown, Modifiers::ALT);
    bench.key(Key::ArrowDown, Modifiers::ALT);
    // The host answered, but no snapshot came yet.
    bench.deliver();
    bench.press(Key::ArrowRight);
    bench.deliver();
    let line = &host.snapshot().scene.lines[0];
    assert_eq!(((line.start * 1000.0).round(), line.character.as_str()), (1200.0, "C"));
    bench.app.take_snapshot(host.snapshot());
    assert_eq!(bench.line(1), &host.snapshot().scene.lines[0]);
    assert!(!bench.app.has_scene_drafts());
    Ok(())
}

#[test]
fn a_channel_gesture_keeps_what_others_changed_in_the_mix() -> Result<()> {
    let mut bench = mixing(dub())?;
    bench.host()?;
    let slider = channel(&bench, "studio.dub");
    let end = Pos2::new(slider.right() - 1.0, slider.center().y);
    bench.pull(slider.center(), end);
    let host = bench.app.session.host().context("the room")?;
    let mut mix = host.snapshot().scene.mix;
    mix.original.offset = 2.0;
    host.apply(Edit::Scene(editor::SceneOp::ProjectMix(mix)))?;
    let snapshot = host.snapshot();
    bench.app.take_snapshot(snapshot);
    bench.button(end, PointerButton::Primary, false);
    bench.rest();
    assert_eq!((bench.app.scene.mix.original.offset, bench.app.scene.mix.dub.volume), (2.0, 1.5));
    Ok(())
}

/// The point of the whole window at a time, in the middle of a role's row.
fn whole(bench: &Bench, seconds: f32, row: usize) -> Pos2 {
    let mut handles = bench.rects(Role::Button, "⠿");
    handles.sort_by(|a, b| a.top().total_cmp(&b.top()));
    let left = 6.0_f32;
    Pos2::new(left + bench.app.prefs.layout.role_column(1600.0 - 2.0 * left) + seconds * 60.0, handles[row].center().y)
}

#[test]
fn escape_during_a_drag_keeps_the_selection() -> Result<()> {
    let mut bench = Bench::new(editing(), 40.0)?;
    bench.app.prefs.zoom = 60.0;
    bench.app.tl.fit = false;
    bench.rest();
    bench.click(whole(&bench, 1.5, 0));
    assert_eq!(bench.app.selected, set(&[1]), "the place is right");
    bench.held = CTRL;
    bench.click(whole(&bench, 4.5, 0));
    bench.held = Modifiers::NONE;
    assert_eq!(bench.app.selected, set(&[1, 2]));
    let from = whole(&bench, 1.5, 0);
    bench.pull(from, from + Vec2::new(120.0, 0.0));
    assert!(bench.app.clip_drag.is_some());
    bench.press(Key::Escape);
    assert!(bench.app.clip_drag.is_none());
    assert_eq!(starts(&bench)[..2], [1.0, 4.0], "nothing moved");
    assert_eq!(bench.app.selected, set(&[1, 2]), "only the drag is cancelled");
    Ok(())
}

#[test]
fn escape_in_the_picker_keeps_the_selection() -> Result<()> {
    let mut bench = picking()?;
    bench.app.selected = set(&[1, 2]);
    bench.rest();
    bench.press(Key::Escape);
    assert!(!bench.app.tl.picker);
    assert_eq!(bench.app.selected, set(&[1, 2]), "only the picker closes");
    Ok(())
}
