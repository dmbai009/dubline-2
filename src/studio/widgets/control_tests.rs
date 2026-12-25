use super::bench::{Bench, dub};
use super::*;
use crate::studio::Studio;
use crate::model::EditorMode;
use anyhow::Result;
use egui::{Key, PointerButton, Role};

const FRUIT: [&str; 4] = ["Apple", "Banana", "Blueberry", "Cherry"];

/// What a test chose last, how often it chose, and the current value.
type Chosen = (usize, usize);

fn chosen(ui: &Ui) -> Chosen {
    ui.data(|data| data.get_temp(egui::Id::unique("chosen"))).unwrap_or((1, 0))
}

fn draw_select(ui: &mut Ui, options: &[String]) {
    let (current, times) = chosen(ui);
    if let Some(index) = select(ui, "test", "Choice", current, options, Some(200.0)) {
        ui.data_mut(|data| data.insert_temp(egui::Id::unique("chosen"), (index, times + 1)));
    }
}

fn short_list(_: &mut Studio, ui: &mut Ui) {
    draw_select(ui, &FRUIT.map(str::to_owned));
}

/// Twelve options, which get a search field.
fn long_list(_: &mut Studio, ui: &mut Ui) {
    let options: Vec<String> = (1..=12).map(|number| format!("Role {number}")).collect();
    draw_select(ui, &options);
}

fn list(part: fn(&mut Studio, &mut Ui)) -> Result<Bench> {
    let mut bench = Bench::new(dub(), 20.0)?;
    bench.part = Some(part);
    bench.rest();
    Ok(bench)
}

fn result(bench: &Bench) -> Chosen {
    bench.ctx.data(|data| data.get_temp(egui::Id::unique("chosen"))).unwrap_or((1, 0))
}

fn open(bench: &Bench) -> bool {
    egui::Popup::is_any_open(&bench.ctx)
}

#[test]
fn a_dropdown_is_worked_with_the_keyboard() -> Result<()> {
    // "Banana" is the current choice.
    for (keys, expected) in [
        (&[Key::ArrowDown][..], 2),
        (&[Key::ArrowUp], 0),
        (&[Key::ArrowDown, Key::ArrowDown, Key::ArrowDown], 0),
        (&[Key::ArrowUp, Key::ArrowUp], 3),
        (&[Key::Home], 0),
        (&[Key::End], 3),
        (&[Key::End, Key::ArrowDown], 0),
        (&[], 1),
    ] {
        for confirm in [Key::Enter, Key::Space] {
            let mut bench = list(short_list)?;
            bench.focus(Role::ComboBox, "Choice");
            bench.press(Key::ArrowDown);
            assert!(open(&bench) && bench.shown(Role::ListItem, "Cherry"));
            for key in keys {
                bench.press(*key);
            }
            assert_eq!(result(&bench).1, 0, "Moving chooses nothing yet");
            bench.press(confirm);
            assert_eq!(result(&bench), (expected, 1), "{keys:?} {confirm:?}");
            assert!(!open(&bench));
        }
    }
    Ok(())
}

#[test]
fn escape_and_tab_close_a_dropdown_without_a_choice() -> Result<()> {
    for key in [Key::Escape, Key::Tab] {
        let mut bench = list(short_list)?;
        bench.focus(Role::ComboBox, "Choice");
        bench.press(Key::ArrowDown);
        bench.press(Key::ArrowDown);
        bench.press(key);
        bench.rest();
        assert!(!open(&bench), "{key:?}");
        assert_eq!(result(&bench), (1, 0));
    }
    Ok(())
}

#[test]
fn typing_finds_an_option_and_a_pause_starts_a_new_word() -> Result<()> {
    let mut bench = list(short_list)?;
    bench.click(bench.find(Role::ComboBox, "Choice").center());
    assert!(open(&bench));
    bench.type_text("bl");
    bench.pause();
    bench.press(Key::Enter);
    assert_eq!(result(&bench), (2, 1), "Blueberry, not the first with a B");
    bench.click(bench.find(Role::ComboBox, "Choice").center());
    bench.type_text("a");
    bench.pause();
    bench.type_text("c");
    bench.press(Key::Enter);
    assert_eq!(result(&bench), (3, 2));
    Ok(())
}

#[test]
fn a_click_chooses_even_the_current_option() -> Result<()> {
    let mut bench = list(short_list)?;
    bench.choose("Choice", "Banana");
    assert_eq!(result(&bench), (1, 1));
    bench.choose("Choice", "Cherry");
    assert_eq!(result(&bench), (3, 2));
    assert!(!open(&bench));
    Ok(())
}

#[test]
fn a_long_dropdown_is_searched() -> Result<()> {
    let mut bench = list(long_list)?;
    bench.click(bench.find(Role::ComboBox, "Choice").center());
    bench.rest();
    bench.type_text("1");
    bench.rest();
    let mut shown = bench.labels(Role::ListItem);
    shown.sort();
    assert_eq!(shown, ["Role 1", "Role 10", "Role 11", "Role 12"]);
    bench.click(bench.find(Role::ListItem, "Role 11").center());
    assert_eq!(result(&bench), (10, 1));
    // The next time it starts without the old search.
    bench.pause();
    bench.click(bench.find(Role::ComboBox, "Choice").center());
    bench.rest();
    assert_eq!(bench.labels(Role::ListItem).len(), 12);
    bench.press(Key::Escape);
    bench.rest();
    assert!(!open(&bench));
    assert_eq!(result(&bench), (10, 1));
    Ok(())
}

#[test]
fn enter_chooses_in_a_long_dropdown() -> Result<()> {
    let mut bench = list(long_list)?;
    bench.click(bench.find(Role::ComboBox, "Choice").center());
    bench.rest();
    bench.type_text("12");
    bench.press(Key::ArrowDown);
    bench.press(Key::Enter);
    assert_eq!(result(&bench), (11, 1));
    Ok(())
}

const RANGE: &str = "Level";

fn number(ui: &Ui) -> f64 {
    ui.data(|data| data.get_temp(egui::Id::unique("number"))).unwrap_or(1.0)
}

/// A range from 0 to 2 whose track is 200 points long, counting the finished edits as the
/// inspector does.
fn draw_range(_: &mut Studio, ui: &mut Ui) {
    let mut value = number(ui);
    let response = range(ui, &mut value, 0.0..=2.0, 216.0, RANGE);
    ui.data_mut(|data| data.insert_temp(egui::Id::unique("number"), value));
    if response.changed() {
        ui.data_mut(|data| *data.get_temp_mut_or(egui::Id::unique("changes"), 0_usize) += 1);
    }
}

fn draw_slider(_: &mut Studio, ui: &mut Ui) {
    ui.spacing_mut().slider_width = 216.0;
    let mut value = ui.data(|data| data.get_temp(egui::Id::unique("count"))).unwrap_or(5_u32);
    ui.horizontal(|ui| slider(ui, &mut value, 0..=20, 0, " s"));
    ui.data_mut(|data| data.insert_temp(egui::Id::unique("count"), value));
}

fn level(bench: &Bench) -> f64 {
    let value: f64 = bench.ctx.data(|data| data.get_temp(egui::Id::unique("number"))).unwrap_or(1.0);
    (value * 1000.0).round() / 1000.0
}

#[test]
fn a_range_follows_the_pointer_and_the_arrow_keys_within_its_limits() -> Result<()> {
    let mut bench = list(draw_range)?;
    let place = bench.find(Role::Slider, RANGE);
    let at = |t: f32| Pos2::new(place.left() + 8.0 + 200.0 * t, place.center().y);
    bench.click(at(0.25));
    assert_eq!(level(&bench), 0.5);
    bench.pause();
    bench.drag(at(0.25), at(0.75));
    assert_eq!(level(&bench), 1.5);
    bench.pause();
    bench.drag(at(0.75), at(3.0));
    assert_eq!(level(&bench), 2.0);
    bench.pause();
    bench.drag(at(1.0), at(-2.0));
    assert_eq!(level(&bench), 0.0);
    // A step is a hundredth of the span.
    bench.focus(Role::Slider, RANGE);
    for _ in 0..3 {
        bench.press(Key::ArrowRight);
    }
    assert_eq!(level(&bench), 0.06);
    for _ in 0..5 {
        bench.press(Key::ArrowLeft);
    }
    assert_eq!(level(&bench), 0.0);
    // The pointer resting on it or a frame without input is no change.
    let changes = |bench: &Bench| bench.ctx.data(|data| data.get_temp::<usize>(egui::Id::unique("changes"))).unwrap_or(0);
    let before = changes(&bench);
    bench.pointer(at(0.5));
    bench.rest();
    assert_eq!(changes(&bench), before);
    Ok(())
}

#[test]
fn a_whole_number_slider_moves_in_steps_and_takes_a_typed_number() -> Result<()> {
    let mut bench = list(draw_slider)?;
    let count = |bench: &Bench| bench.ctx.data(|data| data.get_temp::<u32>(egui::Id::unique("count")));
    let field = bench.fields()[0];
    let left = field.left() - 216.0 - bench.ctx.global_style().spacing.item_spacing.x;
    let at = |t: f32| Pos2::new(left + 8.0 + 200.0 * t, field.center().y);
    bench.click(at(0.33));
    assert_eq!(count(&bench), Some(7), "6.6 rounds to a whole number");
    bench.pause();
    bench.drag(at(0.33), at(1.5));
    assert_eq!(count(&bench), Some(20));
    bench.pause();
    bench.click(field.center());
    bench.type_text("12");
    bench.press(Key::Enter);
    assert_eq!(count(&bench), Some(12));
    bench.pause();
    bench.click(field.center());
    bench.type_text("99");
    bench.press(Key::Enter);
    assert_eq!(count(&bench), Some(20), "A larger number stops at the end");
    Ok(())
}

/// Stock and own controls and a text field, with the ring the studio adds.
fn draw_stock(app: &mut Studio, ui: &mut Ui) {
    ui.add_space(20.0);
    ui.checkbox(&mut false, "Stock");
    ui.add_space(20.0);
    ui.add(CssButton::new(Kind::Outline, "Own"));
    ui.add_space(20.0);
    let field = ui.text_edit_singleline(&mut app.message);
    field.widget_info(|| WidgetInfo::labeled(egui::Role::TextInput, true, "Field"));
    stock_focus_ring(ui.ctx());
}

/// The frames painted in the accent colour, two points wide, around `place`.
fn rings(bench: &Bench, place: Rect) -> usize {
    let accent = Palette::of(&bench.ctx).accent;
    let around = |shape: &egui::Shape| matches!(shape, egui::Shape::Rect(ring) if ring.stroke == Stroke::new(2.0, accent) && place.expand(6.0).contains_rect(ring.rect) && ring.rect.contains_rect(place));
    bench.output.shapes.iter().filter(|clipped| around(&clipped.shape)).count()
}

#[test]
fn a_focused_button_has_one_ring_and_a_text_field_none() -> Result<()> {
    let mut bench = list(draw_stock)?;
    let own = bench.find(Role::Button, "Own");
    assert_eq!(rings(&bench, own), 0);
    bench.focus(Role::Button, "Own");
    assert_eq!(rings(&bench, own), 1);
    let field = bench.find(Role::TextInput, "Field");
    bench.click(field.center());
    assert!(bench.ctx.text_edit_focused());
    assert_eq!((rings(&bench, own), rings(&bench, field)), (0, 0));
    Ok(())
}

#[test]
fn a_focused_stock_control_has_a_ring() -> Result<()> {
    let mut bench = list(draw_stock)?;
    let stock = bench.find(Role::CheckBox, "Stock");
    bench.focus(Role::CheckBox, "Stock");
    assert_eq!(rings(&bench, stock), 1);
    Ok(())
}

/// `guarded_hotkeys` alone, before a button and a short list. The main window calls it only
/// while nothing has the focus, see [`shortcuts_work_after_tab`].
fn draw_guarded(app: &mut Studio, ui: &mut Ui) {
    app.guarded_hotkeys(ui.ctx());
    ui.add(CssButton::new(Kind::Outline, "Own"));
    draw_select(ui, &FRUIT.map(str::to_owned));
}

/// The line N or Shift+N went to, and the place of line 2, which the arrows nudge.
fn acted(bench: &Bench) -> (Option<u64>, f64) {
    (bench.app.draft.as_ref().map(|line| line.id), bench.line(2).start)
}

#[test]
fn guarded_hotkeys_leave_the_arrows_and_an_open_list_to_the_focused_control() -> Result<()> {
    let mut bench = Bench::new(crate::model::Scene { editor_mode: EditorMode::Edit, ..dub() }, 20.0)?;
    bench.part = Some(draw_guarded);
    bench.rest();
    let choose = |bench: &mut Bench| {
        bench.app.draft = Some(bench.line(2).clone());
        bench.app.selected = std::collections::BTreeSet::from([2]);
    };
    choose(&mut bench);
    bench.press(Key::ArrowRight);
    let nudged = bench.line(2).start;
    assert!((nudged - 4.1).abs() < 1e-9, "Without a focus the arrow moves the line: {nudged}");
    bench.focus(Role::Button, "Own");
    choose(&mut bench);
    bench.press(Key::ArrowRight);
    bench.press(Key::ArrowLeft);
    assert_eq!(acted(&bench), (Some(2), nudged));
    bench.press(Key::N);
    assert_eq!(acted(&bench), (Some(4), nudged), "The next line in time");
    // The events the studio did not take are still there for the control.
    bench.focus(Role::ComboBox, "Choice");
    bench.press(Key::ArrowDown);
    assert!(open(&bench));
    bench.app.transport.range = Some((1.0, 2.0));
    bench.press(Key::Escape);
    assert!(!open(&bench));
    assert!(bench.app.transport.range.is_some(), "Escape only closed the list");
    bench.focus(Role::Button, "Own");
    bench.press(Key::Escape);
    assert!(bench.app.transport.range.is_none());
    Ok(())
}

#[test]
fn shortcuts_work_after_tab() -> Result<()> {
    let mut bench = Bench::new(dub(), 20.0)?;
    bench.press(Key::Tab);
    bench.rest();
    assert!(bench.ctx.memory(|memory| memory.focused()).is_some() && !bench.ctx.text_edit_focused());
    bench.press(Key::N);
    assert!(bench.app.draft.is_some());
    Ok(())
}

#[test]
fn letters_typed_in_an_open_list_run_no_shortcut() -> Result<()> {
    let mut bench = list(draw_guarded)?;
    bench.click(bench.find(Role::ComboBox, "Choice").center());
    assert!(open(&bench));
    bench.type_text("n");
    assert!(bench.app.draft.is_none(), "N stepped to a line");
    Ok(())
}

#[test]
fn a_disabled_dropdown_and_range_ignore_the_pointer() -> Result<()> {
    fn draw(app: &mut Studio, ui: &mut Ui) {
        ui.add_enabled_ui(false, |ui| {
            draw_range(app, ui);
            short_list(app, ui);
        });
    }
    let mut bench = list(draw)?;
    let place = bench.find(Role::Slider, RANGE);
    bench.drag(place.center(), place.right_center());
    assert_eq!(level(&bench), 1.0);
    bench.click_with(bench.find(Role::ComboBox, "Choice").center(), PointerButton::Primary);
    assert!(!open(&bench));
    Ok(())
}

#[test]
fn no_shortcut_runs_behind_the_question_about_sharing() -> Result<()> {
    let mut bench = Bench::new(crate::model::Scene { editor_mode: EditorMode::Edit, ..dub() }, 20.0)?;
    let host = bench.join()?;
    bench.app.select(1, false);
    bench.app.joined_sharing();
    bench.rest();
    assert!(bench.shown(Role::Button, bench.tr("p2p.consent.decline")), "the question is open");
    bench.press(Key::Delete);
    bench.deliver();
    assert_eq!(host.snapshot().scene.lines.len(), 6, "Delete reached the studio");
    bench.press(Key::F);
    assert!(!bench.app.fullscreen, "F reached the studio");
    // The question of a new scene's kind keeps its keys as well.
    bench.app.decide_sharing(false);
    bench.app.ask_new_scene(crate::studio::dialogs::NewSceneFrom::Library);
    bench.rest();
    bench.press(Key::Tab);
    bench.press(Key::Delete);
    bench.deliver();
    assert_eq!(host.snapshot().scene.lines.len(), 6, "Delete reached the studio");
    Ok(())
}
