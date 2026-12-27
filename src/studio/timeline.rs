use super::layout::{bold, semibold};
use super::panels::player_color;
use super::widgets::{CssButton, Fill, Kind, paint_fill, progress, rgb, rgba, select};
use super::*;
use egui::{Align, Align2, CornerRadius, CursorIcon, Layout, Shape, StrokeKind, UiBuilder};

pub(super) mod free;
#[cfg(test)]
mod gesture_tests;

const RULER: f32 = 26.;
const AUDIO_HEADER: f32 = 34.;
const AUDIO_SOURCES: f32 = 34.;
const AUDIO_ROW: f32 = 88.;
const ADD_ROW: f32 = 40.;
const TAIL: f64 = 5.;
const MIN_TILE: f32 = 22.;
pub(super) const ZOOM_DEFAULT: f32 = 60.;
const ZOOM_MAX: f32 = 120.;
const SCROLLBAR: f32 = 10.;
const FOOTER: f32 = 40.;

// egui distributes a single wheel notch over multiple frames. Preserve
// the size of each delta instead of applying a full step on every frame.
fn timeline_zoom_factor(delta: f32) -> f32 {
    delta.powf(0.35).clamp(1.0 / 1.12, 1.12)
}

/// Default and compact heights of one subtitle lane.
pub(super) const LANE_DEFAULT: f32 = 48.;
const LANE_COMPACT: f32 = 28.;
const LANE_RANGE: std::ops::RangeInclusive<f32> = 24.0..=96.0;

/// Visible-line scope of the original filter row.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(super) enum Scope {
    #[default]
    All,
    Mine,
    Choose,
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(super) enum Status {
    #[default]
    All,
    Recorded,
    Unrecorded,
    Retake,
}

/// Per-device timeline state: scroll, filters, search and gestures.
#[derive(Default)]
pub(super) struct TimelineView {
    pub scroll: Vec2,
    pub fit: bool,
    pub audio_open: bool,
    pub scope: Scope,
    pub status: Status,
    pub roles: BTreeSet<String>,
    pub overrides: BTreeMap<u64, bool>,
    pub picker: bool,
    pub picker_line: usize,
    pub results: Option<usize>,
    pub reveal: Option<u64>,
    pub heights: BTreeMap<String, f32>,
    role_drag: Option<RoleDrag>,
    height_drag: Option<(String, f32, f32)>,
    map_drag: Option<MapDrag>,
    pub selecting: Option<f64>,
    pub(super) take_drag: Option<TakeDrag>,
    pub follow: bool,
    /// Where the lane context menu was opened: time and role.
    menu_at: Option<(f64, Option<String>)>,
}

/// Dragging a recorded take in Dub mode; Shift moves all of your takes (microphone delay).
/// Near the take's edges the drag trims it instead.
#[derive(Clone, Copy)]
pub(super) struct TakeDrag {
    line: u64,
    origin: f32,
    start: f64,
    latency: Option<f64>,
    delta: f64,
    /// `Some(false)`: trim start, `Some(true)`: trim end; `start` is then the trim value.
    trim: Option<bool>,
    /// The take's length, which bounds the trim.
    length: f64,
}

impl TakeDrag {
    /// The trim value a trim drag sets: snapped to 10 ms and kept inside the take.
    fn trim_value(&self, take: &Take) -> f64 {
        let (from, to) = trim_bounds(take, self.length);
        let value = ((self.start + self.delta) * 100.0).round() / 100.0;
        match self.trim {
            Some(true) => value.clamp(from + 0.05, self.length),
            _ => value.clamp(0.0, to - 0.05),
        }
    }
}

/// The audible part of a take in seconds from its start.
fn trim_bounds(take: &Take, length: f64) -> (f64, f64) {
    match (take.trim_enabled, take.trim_start, take.trim_end) {
        (true, Some(from), Some(to)) => (from.max(0.0), to.min(length).max(from)),
        _ => (0.0, length),
    }
}

struct RoleDrag {
    role: String,
    origin: f32,
    pointer: f32,
}

#[derive(Clone, Copy)]
struct MapDrag {
    edge: Option<bool>,
    origin_x: f32,
    scroll: f32,
    left: f64,
    right: f64,
    zoom: f32,
}

/// Padding around and between the lanes of a track.
fn lane_padding(lane: f32) -> f32 {
    if lane < LANE_DEFAULT { 4.0 } else { 6.0 }
}

/// Row geometry of a role track (`laneGeometry` in the original); `lane` is the preferred
/// lane height, shorter in compact mode.
fn lane_geometry(count: usize, preferred: Option<f32>, lane: f32) -> (f32, f32, f32) {
    let count = count.max(1) as f32;
    let padding = lane_padding(lane);
    let floor = if lane >= LANE_DEFAULT { 80.0 } else { lane + padding * 2.0 };
    let minimum = (padding * 2.0 + count * lane + (count - 1.0) * padding).max(floor);
    let height = preferred.map_or(minimum, |value| value.min(600.0)).max(minimum);
    let cue = (height - padding * 2.0 - (count - 1.0) * padding) / count;
    (height, cue, minimum)
}

/// Greedy lanes: each line takes the first lane whose previous line has ended.
fn lanes(lines: &[&Line]) -> BTreeMap<u64, usize> {
    let mut sorted: Vec<&&Line> = lines.iter().collect();
    sorted.sort_by(|a, b| a.start.total_cmp(&b.start).then(a.id.cmp(&b.id)));
    let mut ends: Vec<f64> = Vec::new();
    let mut result = BTreeMap::new();
    for line in sorted {
        let lane = ends
            .iter()
            .position(|end| *end <= line.start + 0.001)
            .unwrap_or_else(|| {
                ends.push(0.0);
                ends.len() - 1
            });
        ends[lane] = line.end.max(line.start + 0.05);
        result.insert(line.id, lane);
    }
    result
}

/// Sequential numbers by start time (`DublineTimeline.numbers`).
pub(super) fn numbers(lines: &[Line]) -> BTreeMap<u64, usize> {
    let mut sorted: Vec<&Line> = lines.iter().collect();
    sorted.sort_by(|a, b| a.start.total_cmp(&b.start).then(a.id.cmp(&b.id)));
    sorted
        .into_iter()
        .enumerate()
        .map(|(index, line)| (line.id, index + 1))
        .collect()
}

/// Track order: declared roles first, then characters that only appear on lines.
pub(super) fn characters(scene: &Scene) -> Vec<String> {
    let mut names: Vec<String> = Vec::new();
    let mut seen = BTreeSet::new();
    for name in scene
        .roles
        .iter()
        .chain(scene.lines.iter().map(|line| &line.character))
    {
        if !name.is_empty() && seen.insert(name) {
            names.push(name.clone());
        }
    }
    names
}

/// Numbers, track order and lanes of the open scene: computed once per scene change instead
/// of every frame.
#[derive(Default)]
pub(super) struct Derived {
    key: Option<(u64, usize, usize, usize)>,
    numbers: std::rc::Rc<BTreeMap<u64, usize>>,
    characters: std::rc::Rc<Vec<String>>,
    tracks: std::rc::Rc<BTreeMap<String, Track>>,
}

/// The lines of one role track and their lanes.
pub(super) struct Track {
    lines: Vec<usize>,
    lanes: std::rc::Rc<BTreeMap<u64, usize>>,
    recorded: usize,
}

impl Studio {
    /// The derived data of the open scene, refreshed when the scene changed.
    fn derived(&self) -> std::cell::Ref<'_, Derived> {
        let scene = &self.scene;
        let key = (self.scene_generation, scene.lines.as_ptr() as usize, scene.lines.len(), scene.roles.len());
        if self.derived.borrow().key != Some(key) {
            let characters = characters(scene);
            let mut grouped: BTreeMap<&str, Vec<usize>> = BTreeMap::new();
            for (index, line) in scene.lines.iter().enumerate() {
                grouped.entry(&line.character).or_default().push(index);
            }
            let tracks = characters
                .iter()
                .map(|role| {
                    let lines = grouped.remove(role.as_str()).unwrap_or_default();
                    let refs: Vec<&Line> = lines.iter().map(|index| &scene.lines[*index]).collect();
                    let recorded = refs.iter().filter(|line| line.take.asset.is_some()).count();
                    let lanes = std::rc::Rc::new(lanes(&refs));
                    (role.clone(), Track { lines, lanes, recorded })
                })
                .collect();
            *self.derived.borrow_mut() = Derived {
                key: Some(key),
                numbers: std::rc::Rc::new(numbers(&scene.lines)),
                characters: std::rc::Rc::new(characters),
                tracks: std::rc::Rc::new(tracks),
            };
        }
        self.derived.borrow()
    }

    /// Sequential line numbers of the open scene ([`numbers`]).
    pub(super) fn line_numbers(&self) -> std::rc::Rc<BTreeMap<u64, usize>> {
        self.derived().numbers.clone()
    }

    /// Track order of the open scene ([`characters`]).
    pub(super) fn track_order(&self) -> std::rc::Rc<Vec<String>> {
        self.derived().characters.clone()
    }
}

struct Row {
    role: String,
    top: f32,
    height: f32,
    cue: f32,
    /// Padding around and between lanes.
    pad: f32,
    lanes: std::rc::Rc<BTreeMap<u64, usize>>,
    lines: Vec<usize>,
    recorded: usize,
    total: usize,
}

enum Action {
    Select(u64, bool, bool),
    Seek(f64),
    Range(Option<(f64, f64)>),
    BeginDrag(Line, Edge, Pos2),
    CreateLine(String, f64),
    RoleEffects(String),
    ClaimRole(String, bool),
    RenameRole(String),
    DeleteRole(String),
    AddRole,
    MoveRole(String, usize),
    ToggleAudio,
    Mix(Box<model::Mix>, bool),
    MixMode(bool),
    ResetMonitor,
    ImportBacking,
    AudioTracks(i32, i32),
    RemoveBacking,
    TakeShift(u64, f64, Option<f64>, f64),
    /// Sets the trim start (`false`) or end (`true`) of a take; `None` removes that trim.
    TakeTrim(u64, bool, Option<f64>),
    Clip(ClipCommand),
    /// Lane menu: selects every visible line of a role.
    SelectRole(String),
}

/// Commands of the clip context menu.
pub(super) enum ClipCommand {
    Inspector(u64, inspector::Command),
    Retake(u64, bool),
    Copy(u64),
    Duplicate(u64),
    MoveTo(u64, String),
    Select(u64),
}

impl Studio {
    /// `DublineTimelineFilters.visible`.
    pub(super) fn line_visible(&self, line: &Line) -> bool {
        if self.tl.reveal == Some(line.id) {
            return true;
        }
        let view = &self.tl;
        let owned = view.scope != Scope::Mine || self.line_owner(line).as_deref() == Some(&self.prefs.name);
        let chosen = view.scope != Scope::Choose
            || view
                .overrides
                .get(&line.id)
                .copied()
                .unwrap_or_else(|| view.roles.contains(&line.character));
        let recorded = line.take.asset.is_some();
        owned
            && chosen
            && match view.status {
                Status::All => true,
                Status::Recorded => recorded,
                Status::Unrecorded => !recorded,
                Status::Retake => recorded && line.needs_retake,
            }
    }

    fn timeline_seconds(&self) -> f64 {
        // A Free timeline is as long as its video or its clips, and grows while recording.
        if self.scene.free() {
            return self.duration();
        }
        let last = self.scene.lines.iter().map(|line| line.end).fold(0.0, f64::max);
        last.max(self.info.map_or(0.0, |info| info.duration)).max(30.0)
    }

    pub(super) fn timeline(&mut self, ui: &mut Ui) {
        let palette = self.prefs.theme.palette();
        let rect = ui.max_rect();
        let edit = self.scene.editor_mode == EditorMode::Edit;
        let mut y = rect.top();
        let band = |top: f32, height: f32| {
            Rect::from_min_size(Pos2::new(rect.left(), top), Vec2::new(rect.width(), height))
        };
        // One toolbar row: mode, edit tools, history, filters and the scene progress.
        let toolbar = band(y, 44.0);
        y += 44.0;
        ui.painter().rect_filled(
            toolbar,
            CornerRadius { nw: 9, ne: 9, sw: 0, se: 0 },
            palette.raised,
        );
        ui.painter().hline(toolbar.x_range(), toolbar.bottom() - 0.5, Stroke::new(1.0, palette.border));
        let free = self.scene.free();
        if free {
            self.free_toolbar(&mut row_ui(ui, toolbar.shrink2(Vec2::new(12.0, 6.0)), "tl-toolbar"));
        } else {
            self.timeline_toolbar(&mut row_ui(ui, toolbar.shrink2(Vec2::new(12.0, 6.0)), "tl-toolbar"));
        }
        if edit && !free {
            let banner = band(y, 24.0);
            y += 24.0;
            paint_fill(
                ui,
                banner,
                0,
                Fill::Horizontal(rgba(0xf59e0b, 0.22), rgba(0xf59e0b, 0.06)),
            );
            ui.painter().hline(banner.x_range(), banner.bottom() - 0.5, Stroke::new(1.0, rgba(0xf59e0b, 0.4)));
            ui.painter().text(
                banner.left_center() + Vec2::new(12.0, 0.0),
                Align2::LEFT_CENTER,
                self.prefs.locale.tr("editor.banner"),
                semibold(12.0),
                palette.warning_text,
            );
        }
        if self.show_search && !free {
            let search = band(y, 42.0);
            y += 42.0;
            self.timeline_search(&mut row_ui(ui, search.shrink2(Vec2::new(10.0, 5.0)), "tl-search"));
        }
        let footer = Rect::from_min_max(Pos2::new(rect.left(), rect.bottom() - FOOTER), rect.max);
        let container = Rect::from_min_max(Pos2::new(rect.left(), y), Pos2::new(rect.right(), footer.top()));
        if container.height() > 20.0 {
            if free {
                self.free_body(ui, container);
            } else {
                self.timeline_body(ui, container);
            }
        }
        ui.painter().rect_filled(
            footer,
            CornerRadius { nw: 0, ne: 0, sw: 9, se: 9 },
            palette.raised,
        );
        ui.painter().hline(footer.x_range(), footer.top() + 0.5, Stroke::new(1.0, palette.border));
        self.timeline_footer(&mut row_ui(ui, footer.shrink2(Vec2::new(10.0, 2.0)), "tl-footer"), container);
    }

    fn timeline_toolbar(&mut self, ui: &mut Ui) {
        let lang = self.prefs.locale;
        let palette = self.prefs.theme.palette();
        let edit = self.scene.editor_mode == EditorMode::Edit;
        ui.spacing_mut().item_spacing.x = 8.0;
        let can_switch = self.can_moderate() && self.recording.is_none() && self.info.is_some();
        egui::Frame::new()
            .fill(palette.panel)
            .stroke(Stroke::new(1.0, palette.border))
            .corner_radius(99)
            .inner_margin(3)
            .show(ui, |ui| {
                ui.spacing_mut().item_spacing.x = 3.0;
                ui.add_enabled_ui(can_switch, |ui| {
                    for (mode, key) in [(EditorMode::Dub, "mode.dub"), (EditorMode::Edit, "mode.edit")] {
                        let active = self.scene.editor_mode == mode;
                        let mut button = CssButton::new(Kind::Plain, lang.tr(key))
                            .padding(9.0, 4.0)
                            .radius(99.0)
                            .selected(active);
                        button = if active {
                            button.fill(Fill::Solid(palette.accent)).color(Color32::WHITE)
                        } else {
                            button.color(palette.secondary)
                        };
                        let button = if mode == EditorMode::Edit { button.hint(lang.tr("editor.banner")) } else { button };
                        if ui.add(button).clicked() && !active {
                            self.edit_room(Edit::SetEditMode(mode == EditorMode::Edit));
                        }
                    }
                });
            });
        if edit {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                let timing = self.scene.protect_timings;
                let structural = !timing && self.recording.is_none();
                if ui
                    .add_enabled(structural, CssButton::new(Kind::Icon, lang.tr("editor.addLine")))
                    .clicked()
                {
                    self.add_line();
                }
                let label = lang.tr(if timing { "editor.timingsProtected" } else { "editor.protectTimings" });
                if ui
                    .add_enabled(
                        self.can_moderate(),
                        CssButton::new(Kind::Icon, label)
                            .selected(timing)
                            .hint(lang.tr("editor.protectTimingsHelp")),
                    )
                    .clicked()
                {
                    self.edit_room(Edit::ProtectTimings(!timing));
                    self.clip_drag = None;
                }
            });
        }
        // Undo and redo in both modes; rooms undo and redo your own edits only.
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 2.0;
            let idle = self.recording.is_none();
            let can_undo = idle && self.can_undo(false);
            let can_redo = idle && self.can_undo(true);
            if ui
                .add_enabled(can_undo, CssButton::new(Kind::Icon, "↶").padding(8.0, 3.0).hint(lang.tr("editor.undoTitle")))
                .clicked()
            {
                self.undo_edit(false);
            }
            if ui
                .add_enabled(can_redo, CssButton::new(Kind::Icon, "↷").padding(8.0, 3.0).hint(lang.tr("undo.redoTitle")))
                .clicked()
            {
                self.undo_edit(true);
            }
        });
        self.timeline_filters(ui);
        let ready = self.scene.lines.iter().filter(|line| line.take.asset.is_some()).count();
        let total = self.scene.lines.len();
        let fraction = if total == 0 { 0.0 } else { ready as f32 / total as f32 };
        let trash = self
            .trash
            .iter()
            .filter(|deleted| !self.scene.lines.iter().any(|line| line.id == deleted.id))
            .count();
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            // The scene progress doubles as the "Check scene" button.
            let reviewable = self.info.is_some();
            let summary = lang.tf("review.summary", &[("n", &ready), ("total", &total)]);
            let trash_width = if trash > 0 { 110.0 } else { 0.0 };
            let group = ui.scope(|ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                ui.label(
                    RichText::new(format!("{}%", (fraction * 100.0).round()))
                        .size(12.0)
                        .color(palette.secondary),
                );
                let width = (ui.available_width() - trash_width - 120.0).clamp(24.0, 200.0);
                progress(ui, width, fraction, None);
                ui.label(RichText::new(format!("{ready} / {total}")).font(bold(12.0)).color(palette.text));
                if ui.available_width() > trash_width + 120.0 {
                    ui.label(RichText::new(lang.tr("progress.scene")).size(12.0).color(palette.secondary));
                }
            });
            let response = ui.interact(group.response.rect.expand(4.0), ui.scope_id().with("tl-review"), if reviewable { Sense::click() } else { Sense::hover() });
            response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, reviewable, &summary));
            if reviewable {
                if response.hovered() {
                    ui.painter().rect_stroke(group.response.rect.expand(4.0), 6, Stroke::new(1.0, palette.border_strong), StrokeKind::Inside);
                    ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
                }
                let response = response.on_hover_text(format!("{summary}\n{}", lang.tr("review.title")));
                if response.clicked() {
                    self.dialogs.review_files = None;
                    self.window = Window::Review;
                }
            }
            if trash > 0
                && ui
                    .add(
                        CssButton::new(Kind::Host, lang.tf("trash.button", &[("n", &trash)]))
                            .hint(lang.tr("trash.hint")),
                    )
                    .clicked()
            {
                self.window = Window::Trash;
            }
        });
    }

    fn timeline_filters(&mut self, ui: &mut Ui) {
        let lang = self.prefs.locale;
        ui.spacing_mut().item_spacing.x = 6.0;
        let scopes = [Scope::All, Scope::Mine, Scope::Choose];
        let names: Vec<String> = ["filter.all", "filter.mine", "filter.choose"]
            .iter()
            .map(|key| lang.tr(key).to_owned())
            .collect();
        let current = scopes.iter().position(|scope| *scope == self.tl.scope).unwrap_or(0);
        if let Some(index) = select(ui, "tl-scope", lang.tr("filter.scope"), current, &names, None) {
            self.tl.scope = scopes[index];
            self.tl.reveal = None;
            if self.tl.scope != Scope::Choose {
                self.tl.picker = false;
            }
        }
        if self.tl.scope == Scope::Choose {
            let response = ui.add(CssButton::new(Kind::Outline, lang.tr("filter.choose")));
            if response.clicked() {
                self.tl.picker = !self.tl.picker;
            }
            if self.tl.picker {
                self.filter_picker(ui, response.rect);
            }
        }
        let statuses = [Status::All, Status::Recorded, Status::Unrecorded, Status::Retake];
        let names: Vec<String> = ["find.all", "find.recorded", "find.unrecorded", "find.retake"]
            .iter()
            .map(|key| lang.tr(key).to_owned())
            .collect();
        let current = statuses.iter().position(|status| *status == self.tl.status).unwrap_or(0);
        if let Some(index) = select(ui, "tl-status", lang.tr("filter.status"), current, &names, None) {
            self.tl.status = statuses[index];
            self.tl.reveal = None;
        }
        if ui
            .add(
                CssButton::new(Kind::Outline, "🔍")
                    .min_size(Vec2::new(32.0, 32.0))
                    .selected(self.show_search)
                    .hint(lang.tr("find.open")),
            )
            .clicked()
        {
            self.show_search = !self.show_search;
            self.focus_search = self.show_search;
            if !self.show_search {
                self.filter.clear();
            }
        }
        let retakes = self
            .scene
            .lines
            .iter()
            .filter(|line| line.take.asset.is_some() && line.needs_retake && self.line_owner(line).as_deref() == Some(self.prefs.name.as_str()))
            .count();
        if retakes > 0
            && ui
                .add(CssButton::new(Kind::Outline, lang.tf("retake.counter", &[("n", &retakes)])).min_size(Vec2::new(0.0, 32.0)).hint(lang.tf("retake.summary", &[("n", &retakes)])))
                .clicked()
        {
            self.tl.scope = Scope::Mine;
            self.tl.status = Status::Retake;
        }
        if self.info.is_some() {
            let next = self.next_line_candidate();
            let busy = self.recording.is_some() || self.watching() && self.session.host().is_none();
            if ui
                .add_enabled(
                    next.is_some() && !busy,
                    CssButton::new(Kind::Play, lang.tr("nextLine.title"))
                        .size(11.0)
                        .padding(9.0, 5.0)
                        .hint(format!("{}\n{}", lang.tr("nextLine.help"), lang.tr("keys.nextLineHint"))),
                )
                .clicked()
                && let Some(id) = next
            {
                self.reveal_line(id);
                if let Some(start) = self.scene.lines.iter().find(|line| line.id == id).map(|line| line.start) {
                    self.seek(start);
                }
            }
        }
    }

    fn filter_picker(&mut self, ui: &Ui, anchor: Rect) {
        let lang = self.prefs.locale;
        let palette = self.prefs.theme.palette();
        let roles = self.track_order();
        let mut close = false;
        // A click that chooses in the open list lies outside the picker, but belongs to it.
        let listing = egui::Popup::is_any_open(ui.ctx());
        let area = egui::Area::new(egui::Id::unique("timeline-filter-picker"))
            .order(egui::Order::Foreground)
            .fixed_pos(anchor.left_bottom() + Vec2::new(0.0, 5.0))
            .show(ui.ctx(), |ui| {
                egui::Frame::new()
                    .fill(palette.panel)
                    .stroke(Stroke::new(1.0, palette.border))
                    .corner_radius(10)
                    .inner_margin(10)
                    .shadow(egui::Shadow { offset: [0, 10], blur: 30, spread: 0, color: Color32::from_black_alpha(115) })
                    .show(ui, |ui| {
                        ui.set_width(300.0);
                        ui.horizontal_wrapped(|ui| {
                            if ui.add(CssButton::new(Kind::Outline, lang.tr("filter.allRoles"))).clicked() {
                                self.tl.roles = roles.iter().cloned().collect();
                                self.tl.overrides.clear();
                            }
                            if ui.add(CssButton::new(Kind::Outline, lang.tr("filter.reset"))).clicked() {
                                self.tl.roles.clear();
                                self.tl.overrides.clear();
                                self.tl.scope = Scope::All;
                                self.tl.status = Status::All;
                                close = true;
                            }
                        });
                        for role in roles.iter() {
                            let mut on = self.tl.roles.contains(role);
                            if dialogs::switch(ui, &mut on, role).changed() {
                                if on {
                                    self.tl.roles.insert(role.clone());
                                } else {
                                    self.tl.roles.remove(role);
                                }
                            }
                        }
                        let numbers = self.line_numbers();
                        let lines: Vec<String> = self
                            .scene
                            .lines
                            .iter()
                            .map(|line| {
                                let caption: String = line.caption.chars().take(60).collect();
                                format!("#{} · {} · {caption}", numbers.get(&line.id).copied().unwrap_or(0), line.character)
                            })
                            .collect();
                        if !lines.is_empty() {
                            let current = self.tl.picker_line.min(lines.len() - 1);
                            if let Some(index) = select(ui, "tl-line", lang.tr("filter.line"), current, &lines, Some(280.0)) {
                                self.tl.picker_line = index;
                            }
                            let id = self.scene.lines[current].id;
                            ui.horizontal(|ui| {
                                if ui.add(CssButton::new(Kind::Outline, lang.tr("filter.include"))).clicked() {
                                    self.tl.overrides.insert(id, true);
                                }
                                if ui.add(CssButton::new(Kind::Outline, lang.tr("filter.exclude"))).clicked() {
                                    self.tl.overrides.insert(id, false);
                                }
                            });
                        }
                        let overrides: Vec<(u64, bool)> = self.tl.overrides.iter().map(|(id, on)| (*id, *on)).collect();
                        ui.horizontal_wrapped(|ui| {
                            for (id, on) in overrides {
                                let number = numbers.get(&id).copied().unwrap_or(0);
                                if ui
                                    .add(
                                        CssButton::new(Kind::Outline, format!("{} #{number} ×", if on { "+" } else { "−" }))
                                            .hint(lang.tr("filter.clearOverride")),
                                    )
                                    .clicked()
                                {
                                    self.tl.overrides.remove(&id);
                                }
                            }
                        });
                    });
            });
        if close
            || ui.input(|input| input.key_pressed(egui::Key::Escape))
            || !listing && area.response.clicked_elsewhere() && !ui.rect_contains_pointer(anchor)
        {
            self.tl.picker = false;
        }
    }

    fn timeline_search(&mut self, ui: &mut Ui) {
        let lang = self.prefs.locale;
        let palette = self.prefs.theme.palette();
        ui.spacing_mut().item_spacing.x = 8.0;
        let width = (ui.available_width() - 190.0).max(80.0);
        let input = ui.add_sized(
            [width, 32.0],
            egui::TextEdit::singleline(&mut self.filter)
                .hint_text(lang.tr("find.placeholder"))
                .margin(Vec2::new(10.0, 7.0)),
        );
        if std::mem::take(&mut self.focus_search) {
            input.request_focus();
        }
        if input.changed() {
            self.tl.results = None;
        }
        let results = self.search_results();
        let count = match self.tl.results {
            Some(index) if !results.is_empty() => format!("{} / {}", index + 1, results.len()),
            _ => lang.tf("find.matches", &[("n", &results.len())]),
        };
        ui.label(RichText::new(count).size(12.0).color(palette.text));
        let enter = input.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
        let shift = ui.input(|i| i.modifiers.shift);
        let mut step = None;
        ui.add_enabled_ui(!results.is_empty(), |ui| {
            if ui.add(CssButton::new(Kind::Icon, "↑").hint(lang.tr("find.previous"))).clicked() {
                step = Some(-1);
            }
            if ui.add(CssButton::new(Kind::Icon, "↓").hint(lang.tr("find.next"))).clicked() {
                step = Some(1);
            }
        });
        if enter {
            step = Some(if shift { -1 } else { 1 });
            input.request_focus();
        }
        if ui.add(CssButton::new(Kind::Icon, "×").hint(lang.tr("find.close"))).clicked()
            // egui takes the focus from the field as Escape arrives.
            || (input.has_focus() || input.lost_focus()) && ui.input(|i| i.key_pressed(egui::Key::Escape))
        {
            self.show_search = false;
            self.filter.clear();
        }
        if let Some(step) = step
            && !results.is_empty()
        {
            let len = results.len() as i64;
            let next = match self.tl.results {
                None => if step < 0 { len - 1 } else { 0 },
                Some(index) => (index as i64 + step).rem_euclid(len),
            } as usize;
            self.tl.results = Some(next);
            self.reveal_line(results[next]);
        }
    }

    fn search_results(&self) -> Vec<u64> {
        let query = self.filter.trim().to_lowercase();
        let numbers = self.line_numbers();
        let mut lines: Vec<&Line> = self
            .scene
            .lines
            .iter()
            .filter(|line| self.line_visible(line))
            .filter(|line| {
                if query.is_empty() {
                    return true;
                }
                if let Some(number) = query.strip_prefix('#').and_then(|n| n.parse::<usize>().ok()) {
                    return numbers.get(&line.id) == Some(&number);
                }
                format!("{}\n{}", line.caption, line.character).to_lowercase().contains(&query)
            })
            .collect();
        lines.sort_by(|a, b| a.start.total_cmp(&b.start).then(a.id.cmp(&b.id)));
        lines.into_iter().map(|line| line.id).collect()
    }

    /// `DublineNextLineModel.next`: the current role first, then other owned roles.
    pub(super) fn next_line_candidate(&self) -> Option<u64> {
        let mut unavailable: BTreeSet<u64> = self.live.values().copied().collect();
        unavailable.extend(self.pending.items().iter()
            .filter(|item| item.held.is_none() && self.pending_here(item))
            .map(|item| item.line));
        // The toolbar asks every frame. Rank in one pass, wrapping within
        // the current role before offering the earliest line of another role.
        let current = self.draft.as_ref().and_then(|draft| self.scene.lines.iter().find(|line| line.id == draft.id));
        let order = |a: &Line, b: &Line| a.start.total_cmp(&b.start).then(a.id.cmp(&b.id));
        let priority = |line: &Line| match current {
            Some(now) if now.character == line.character => u8::from(order(line, now).is_lt()),
            _ => 2,
        };
        let local = self.local();
        self.scene.lines.iter()
            .filter(|line| current.is_none_or(|now| now.id != line.id) && line.take.asset.is_none())
            .filter(|line| local || self.scene.owner(line) == Some(self.prefs.name.as_str()))
            .filter(|line| !unavailable.contains(&line.id))
            .min_by(|a, b| priority(a).cmp(&priority(b)).then_with(|| order(a, b)))
            .map(|line| line.id)
    }

    /// Selects a line, temporarily showing it through filters, and scrolls it into view.
    pub(super) fn reveal_line(&mut self, id: u64) {
        if let Some(line) = self.scene.lines.iter().find(|line| line.id == id) {
            if !self.line_visible(line) {
                self.tl.reveal = Some(id);
            }
            self.select(id, false);
            self.tl.follow = true;
        }
    }

    fn zoom_floor(&self, container: Rect) -> f32 {
        let label = self.prefs.layout.role_column(container.width());
        let available = (container.width() - label - 16.0).max(1.0);
        let fit = (available / (self.timeline_seconds() + TAIL) as f32).min(ZOOM_MAX);
        ZOOM_DEFAULT.min(fit)
    }

    fn fit_zoom(&self, container: Rect) -> f32 {
        let label = self.prefs.layout.role_column(container.width());
        let available = (container.width() - label - 16.0).max(1.0);
        (available / (self.timeline_seconds() + TAIL) as f32).min(ZOOM_MAX)
    }

    /// Changes the zoom keeping `anchor_time` under the screen x `anchor_x` (relative to the tracks).
    fn set_zoom(&mut self, container: Rect, next: f32, anchor_x: f32, anchor_time: Option<f64>) {
        let label = self.prefs.layout.role_column(container.width());
        let old = self.prefs.zoom;
        let time = anchor_time.unwrap_or_else(|| f64::from((self.tl.scroll.x + anchor_x - label).max(0.0) / old));
        let zoom = next.clamp(self.zoom_floor(container), ZOOM_MAX);
        self.tl.fit = false;
        self.prefs.zoom = zoom;
        self.tl.scroll.x = (time as f32 * zoom + label - anchor_x).max(0.0);
    }

    /// The footer row: the scene overview on the left, range and zoom controls on the right.
    fn timeline_footer(&mut self, ui: &mut Ui, container: Rect) {
        let lang = self.prefs.locale;
        let palette = self.prefs.theme.palette();
        let hint = lang.tr("timeline.hint");
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            ui.spacing_mut().item_spacing.x = 4.0;
            if ui.add(CssButton::new(Kind::Icon, lang.tr("zoom.fit")).hint(hint)).clicked() {
                let fit = self.fit_zoom(container);
                self.prefs.zoom = fit;
                self.tl.fit = true;
                self.tl.scroll.x = 0.0;
                let _ = self.save_prefs();
            }
            if ui.add(CssButton::new(Kind::Icon, "+").hint(format!("{}\n{hint}", lang.tr("zoom.in")))).clicked() {
                self.set_zoom(container, self.prefs.zoom * 1.25, container.width() / 2.0, None);
                let _ = self.save_prefs();
            }
            let percent = self.prefs.zoom / ZOOM_DEFAULT * 100.0;
            let text = if percent < 1.0 { format!("{percent:.2}%") } else { format!("{}%", (percent * 10.0).round() / 10.0) };
            ui.add_sized([46.0, 20.0], egui::Label::new(RichText::new(text).size(11.0).color(palette.secondary)))
                .on_hover_text(hint);
            if ui.add(CssButton::new(Kind::Icon, "−").hint(format!("{}\n{hint}", lang.tr("zoom.out")))).clicked() {
                self.set_zoom(container, self.prefs.zoom / 1.25, container.width() / 2.0, None);
                let _ = self.save_prefs();
            }
            // Compact lanes: more roles fit on screen; Alt+wheel sets any height.
            let free = self.scene.free();
            let compact = if free { self.prefs.track_height < free::TRACK_DEFAULT } else { self.prefs.lane_height < LANE_DEFAULT };
            if ui
                .add(
                    CssButton::new(Kind::Icon, "☰")
                        .selected(compact)
                        .hint(lang.tr(if free { "free.compactHint" } else { "lanes.compactHint" })),
                )
                .clicked()
            {
                if free {
                    self.prefs.track_height = if compact { free::TRACK_DEFAULT } else { free::TRACK_COMPACT };
                } else {
                    self.prefs.lane_height = if compact { LANE_DEFAULT } else { LANE_COMPACT };
                    self.tl.heights.clear();
                }
                let _ = self.save_prefs();
            }
            if let Some((start, end)) = self.transport.range {
                ui.add_space(8.0);
                if ui
                    .add(CssButton::new(Kind::Outline, lang.tr("range.clear")).padding(8.0, 4.0).size(11.0))
                    .clicked()
                {
                    self.transport.range = None;
                }
                if ui
                    .add_enabled(
                        self.recording.is_none() && self.task.is_none(),
                        CssButton::new(Kind::Outline, lang.tr("range.export")).padding(8.0, 4.0).size(11.0),
                    )
                    .clicked()
                {
                    self.dialogs.open_export_range();
                    self.window = Window::Files;
                }
                ui.add(
                    egui::Label::new(
                        RichText::new(lang.tf(
                            "range.selection",
                            &[
                                ("start", &range_clock(start)),
                                ("end", &range_clock(end)),
                                ("duration", &range_clock(end - start)),
                            ],
                        ))
                        .size(11.0)
                        .color(palette.text),
                    )
                    .truncate(),
                );
            }
            ui.add_space(6.0);
            let rest = ui.available_rect_before_wrap();
            let map = Rect::from_min_max(Pos2::new(rest.left(), rest.top() + 2.0), Pos2::new(rest.right(), rest.bottom() - 2.0));
            if map.width() > 40.0 {
                self.minimap(ui, map, container);
            }
        });
    }

    fn minimap(&mut self, ui: &mut Ui, rect: Rect, container: Rect) {
        let palette = self.prefs.theme.palette();
        let total = self.timeline_seconds() + TAIL;
        let label = self.prefs.layout.role_column(container.width());
        let zoom = self.prefs.zoom;
        let painter = ui.painter_at(rect);
        painter.rect(rect, 4, palette.panel, Stroke::new(1.0, palette.border), StrokeKind::Inside);
        let x_of = |seconds: f64| rect.left() + (seconds / total) as f32 * rect.width();
        let mut mesh = egui::epaint::Mesh::default();
        // A Free scene shows its clips, one row per track.
        if self.scene.free() {
            let index = self.free_index();
            let band = (rect.height() - 8.0) / index.rows.len().max(1) as f32;
            let color = palette.success.gamma_multiply(0.65);
            mesh.reserve_vertices(index.by_id.len() * 4);
            mesh.reserve_triangles(index.by_id.len() * 2);
            for (row, clips) in index.rows.iter().enumerate() {
                let top = rect.top() + 4.0 + row as f32 * band;
                for &i in clips {
                    let clip = &self.scene.clips[i];
                    let left = x_of(clip.start);
                    let right = x_of(clip.end()).max(left + 1.0);
                    mesh.add_colored_rect(Rect::from_min_max(Pos2::new(left, top), Pos2::new(right, top + band.max(1.0))), color);
                }
            }
        }
        for line in self.scene.lines.iter().filter(|line| !self.scene.free() && self.line_visible(line)) {
            let color = if line.needs_retake {
                palette.warning
            } else if line.take.asset.is_some() {
                palette.success
            } else {
                palette.accent
            };
            let left = x_of(line.start);
            let right = x_of(line.end).max(left + 1.0);
            mesh.add_colored_rect(
                Rect::from_min_max(Pos2::new(left, rect.top() + 5.0), Pos2::new(right, rect.bottom() - 5.0)),
                color.gamma_multiply(0.65),
            );
        }
        painter.add(egui::Shape::mesh(mesh));
        let available = (container.width() - label - SCROLLBAR).max(0.0);
        let left_time = f64::from(self.tl.scroll.x / zoom).min(total);
        let right_time = (left_time + f64::from(available / zoom)).min(total);
        let view = Rect::from_min_max(
            Pos2::new(x_of(left_time), rect.top() + 1.0),
            Pos2::new(x_of(right_time).max(x_of(left_time) + 1.0), rect.bottom() - 1.0),
        );
        painter.rect(view, 0, palette.accent_soft, Stroke::new(1.0, palette.text), StrokeKind::Inside);
        painter.rect_filled(
            Rect::from_min_size(Pos2::new(x_of(self.transport.position), rect.top()), Vec2::new(2.0, rect.height())),
            0,
            palette.danger,
        );
        let response = ui
            .interact(rect, ui.scope_id().with("minimap"), Sense::click_and_drag())
            .on_hover_text(self.prefs.locale.tr("find.minimap"));
        let near_edge = |x: f32| -> Option<bool> {
            let (a, b) = ((x - view.left()).abs(), (x - view.right()).abs());
            (a.min(b) <= 7.0).then_some(a > b)
        };
        if let Some(pointer) = response.hover_pos() {
            ui.ctx().set_cursor_icon(if near_edge(pointer.x).is_some() {
                CursorIcon::ResizeHorizontal
            } else if response.dragged() {
                CursorIcon::Grabbing
            } else {
                CursorIcon::Grab
            });
        }
        let primary = egui::PointerButton::Primary;
        if response.drag_started_by(primary) || response.clicked() {
            let press = ui.input(|i| i.pointer.press_origin()).or_else(|| response.interact_pointer_pos());
            if let Some(pointer) = press {
                let edge = near_edge(pointer.x);
                let time = f64::from((pointer.x - rect.left()) / rect.width()) * total;
                let within = time >= left_time && time <= right_time;
                if edge.is_none() && !within {
                    let span = right_time - left_time;
                    self.tl.scroll.x = (((time - span / 2.0) * f64::from(zoom)) as f32).max(0.0);
                }
                self.tl.map_drag = response.drag_started().then_some(MapDrag {
                    edge,
                    origin_x: pointer.x,
                    scroll: self.tl.scroll.x,
                    left: left_time,
                    right: right_time,
                    zoom,
                });
            }
        }
        if (response.dragged_by(primary) || response.drag_stopped_by(primary))
            && let (Some(drag), Some(pointer)) = (self.tl.map_drag, ui.input(|i| i.pointer.interact_pos()))
        {
            let delta = f64::from((pointer.x - drag.origin_x) / rect.width()) * total;
            match drag.edge {
                Some(right) => {
                    let (anchor, span) = if right {
                        (drag.left, (drag.right + delta).clamp(drag.left + 0.01, total) - drag.left)
                    } else {
                        (drag.right, drag.right - (drag.left + delta).clamp(0.0, drag.right - 0.01))
                    };
                    let next = available / span.max(f64::from(available / ZOOM_MAX)) as f32;
                    if right {
                        self.set_zoom(container, next, label, Some(anchor));
                    } else {
                        self.set_zoom(container, next, label + available, Some(anchor));
                    }
                }
                None => {
                    self.tl.scroll.x = (drag.scroll + (delta * f64::from(drag.zoom)) as f32).max(0.0);
                }
            }
        }
        if response.drag_stopped_by(primary) {
            self.tl.map_drag = None;
            let _ = self.save_prefs();
        }
    }
}

/// `m:ss.mmm` of a time on the timeline.
pub(super) fn clock_text(seconds: f64) -> String {
    range_clock(seconds)
}

fn range_clock(seconds: f64) -> String {
    let ms = (seconds * 1000.0).round().max(0.0) as u64;
    format!("{}:{:02}.{:03}", ms / 60_000, ms / 1000 % 60, ms % 1000)
}

fn row_ui(ui: &mut Ui, rect: Rect, id: &str) -> Ui {
    let mut child = ui.new_child(
        UiBuilder::new()
            .id_salt(id)
            .max_rect(rect)
            .layout(Layout::left_to_right(Align::Center)),
    );
    child.set_clip_rect(rect.expand(3.0).intersect(ui.clip_rect()));
    child
}

#[derive(Clone, Copy, PartialEq)]
enum Edge {
    Move,
    Start,
    End,
}

pub(super) struct Drag {
    original: Vec<Line>,
    primary: u64,
    edge: Edge,
    pointer: Pos2,
    hovered_role: Option<String>,
    offset: f64,
    /// A move pulled away sideways: the time follows the pointer even while it also goes up or
    /// down (see [`Drag::axis_locked`]).
    released: bool,
    /// The move keeps its time and only changes role (`axis-locked`).
    locked: bool,
}

/// Horizontal distance, in points, past which a move that went up or down follows the pointer
/// in time again, and back within which the time locks once more.
const AXIS_RELEASE: f32 = 14.0;
const AXIS_RELOCK: f32 = 6.0;
/// Vertical distance past which a move counts as going to another role.
const AXIS_VERTICAL: f32 = 6.0;

impl Drag {
    /// Follows the pointer: a move that goes up or down to another role keeps its time until the
    /// pointer is pulled clearly sideways, and locks again near where it started.
    fn axis_locked(&mut self, dx: f32, dy: f32) -> bool {
        if dx.abs() >= AXIS_RELEASE {
            self.released = true;
        } else if dx.abs() <= AXIS_RELOCK {
            self.released = false;
        }
        self.locked = self.edge == Edge::Move && !self.released && dy.abs() > AXIS_VERTICAL;
        self.locked
    }

    /// The lines this drag moves.
    pub(super) fn lines(&self) -> impl Iterator<Item = u64> + '_ {
        self.original.iter().map(|line| line.id)
    }

    fn replacement(&self, original: &Line, duration: f64, locked: bool) -> Line {
        let mut edited = original.clone();
        let offset = if locked { 0. } else { self.offset };
        let min_len = (edited.end - edited.start).min(0.1);
        match self.edge {
            Edge::Start => edited.start = (edited.start + offset).clamp(0., edited.end - min_len),
            Edge::End => {
                edited.end = (edited.end + offset)
                    .max(edited.start + min_len)
                    .min(duration.max(edited.end))
            }
            Edge::Move => {
                let min = self
                    .original
                    .iter()
                    .map(|line| line.start)
                    .fold(f64::INFINITY, f64::min);
                let max = self.original.iter().map(|line| line.end).fold(0., f64::max);
                let delta = offset.clamp(-min, (duration - max).max(0.));
                edited.start += delta;
                edited.end += delta;
                if let Some(target) = &self.hovered_role
                    && self
                        .original
                        .iter()
                        .all(|line| line.character == original.character)
                    && *target != original.character
                {
                    edited.character = target.clone();
                    edited.claimed_by = None;
                }
            }
        }
        edited
    }
}


impl Studio {
    /// Different scenes may reuse the same line, track and recording ids.
    pub(super) fn reset_timeline(&mut self) {
        self.clip_drag = None;
        self.free_view = free::FreeView::default();
        self.free_leases.clear();
        self.tl = TimelineView { audio_open: self.tl.audio_open, fit: self.tl.fit, ..Default::default() };
    }

    /// A room update can arrive between pressing and releasing a handle.
    /// Never apply the old gesture to a replacement take or a moved clip.
    pub(super) fn reconcile_timeline_drag(&mut self, scene: &Scene) {
        if let Some(drag) = self.tl.take_drag {
            let old = self.scene.lines.iter().find(|line| line.id == drag.line);
            let new = scene.lines.iter().find(|line| line.id == drag.line);
            let same_take = old.zip(new).is_some_and(|(a, b)| a.take == b.take && a.start == b.start && a.end == b.end);
            if !same_take || scene.editor_mode != self.scene.editor_mode {
                self.tl.take_drag = None;
            }
        }
        if self.free_view.gesture.as_ref().is_some_and(|gesture| {
            gesture.clips.iter().any(|clip| crate::free::clip(scene, &clip.id) != Some(clip))
                || crate::free::live_tracks(&self.scene).map(|t| &t.id).ne(crate::free::live_tracks(scene).map(|t| &t.id))
        }) {
            self.free_view.gesture = None;
        }
    }

    fn can_mix(&self) -> bool {
        crate::permissions::can_mix(&self.scene, self.can_moderate())
    }

    fn can_add_track(&self) -> bool {
        self.info.is_some() && crate::permissions::can_add_track(&self.scene, !self.guest())
    }

    fn timeline_body(&mut self, ui: &mut Ui, container: Rect) {
        let palette = self.prefs.theme.palette();
        let lang = self.prefs.locale;
        let label_w = self.prefs.layout.role_column(container.width());
        if self.tl.fit {
            self.prefs.zoom = self.fit_zoom(container);
        } else {
            self.prefs.zoom = self.prefs.zoom.clamp(self.zoom_floor(container), ZOOM_MAX);
        }
        let zoom = self.prefs.zoom;
        let seconds = self.timeline_seconds();
        let duration = self.duration();
        let edit = self.scene.editor_mode == EditorMode::Edit;
        let can_edit = edit && self.recording.is_none();
        let locked = self.scene.protect_timings;
        let single = self.local();
        let numbers = self.line_numbers();
        let roles = self.track_order();
        let tracks = self.derived().tracks.clone();
        let claims_enabled = roles.len() > 1 && !edit && !single;
        let filtering = self.tl.scope != Scope::All || self.tl.status != Status::All;

        // Rows below the ruler, in content coordinates.
        let has_backing = self.scene.backing_audio().is_some();
        let audio_rows: Vec<(&str, &str)> = if !self.tl.audio_open {
            Vec::new()
        } else if has_backing {
            vec![("original", "studio.original"), ("backing", "studio.backing"), ("dub", "studio.dub")]
        } else {
            vec![("original", "studio.backing"), ("dub", "studio.dub")]
        };
        let audio_h = AUDIO_HEADER + if self.tl.audio_open { AUDIO_SOURCES + audio_rows.len() as f32 * AUDIO_ROW } else { 0.0 };
        let mut rows = Vec::new();
        let mut cursor = audio_h;
        for role in roles.iter() {
            let Some(track) = tracks.get(role) else { continue };
            let visible: Vec<usize> = track
                .lines
                .iter()
                .copied()
                .filter(|index| self.line_visible(&self.scene.lines[*index]))
                .collect();
            if filtering && visible.is_empty() {
                continue;
            }
            let count = track.lanes.values().max().map_or(1, |lane| lane + 1);
            let lane_height = self.prefs.lane_height.clamp(*LANE_RANGE.start(), *LANE_RANGE.end());
            let (height, cue, _) = lane_geometry(count, self.tl.heights.get(role).copied(), lane_height);
            rows.push(Row {
                role: role.clone(),
                top: cursor,
                height,
                cue,
                pad: lane_padding(lane_height),
                lanes: track.lanes.clone(),
                lines: visible,
                recorded: track.recorded,
                total: track.lines.len(),
            });
            cursor += height;
        }
        let add_row = self.can_add_track();
        let content_h = RULER + cursor + if add_row { ADD_ROW } else { 0.0 } + 40.0;
        let view = Rect::from_min_max(container.min, container.max - Vec2::splat(SCROLLBAR));
        let max_y = (content_h - view.height()).max(0.0);

        // Keep a revealed line or the moving playhead in view.
        if std::mem::take(&mut self.tl.follow)
            && let Some(draft) = &self.draft
            && let Some(row) = rows.iter().find(|row| row.role == draft.character)
        {
            let x = label_w + draft.start as f32 * zoom;
            if x - self.tl.scroll.x < label_w || x - self.tl.scroll.x > view.width() - 40.0 {
                self.tl.scroll.x = x - label_w - (view.width() - label_w) / 2.0;
            }
            let top = RULER + row.top - self.tl.scroll.y;
            if top < RULER || top + row.height > view.height() {
                self.tl.scroll.y = row.top - (view.height() - RULER - row.height).max(0.0) / 2.0;
            }
        }
        let playing = self.transport.playback.as_ref().is_some_and(|playback| playback.update_position);
        if playing {
            let at = label_w + self.transport.position as f32 * zoom;
            if at > self.tl.scroll.x + view.width() - 200.0 {
                self.tl.scroll.x = at - 300.0;
            }
        }

        // Wheel: Ctrl zooms around the pointer, Shift scrolls sideways, Alt sets the lane height.
        if ui.rect_contains_pointer(container) {
            let (delta, factor, shift, alt, pointer, raw) = ui.input(|input| {
                let raw: f32 = input
                    .raw
                    .events
                    .iter()
                    .filter_map(|event| match event {
                        egui::Event::MouseWheel { delta, .. } => Some(delta.y + delta.x),
                        _ => None,
                    })
                    .sum();
                (input.smooth_scroll_delta, input.zoom_delta(), input.modifiers.shift, input.modifiers.alt, input.pointer.hover_pos(), raw)
            });
            if alt {
                if raw != 0.0 {
                    let next = (self.prefs.lane_height + 4.0_f32.copysign(raw)).clamp(*LANE_RANGE.start(), *LANE_RANGE.end());
                    if next != self.prefs.lane_height {
                        self.prefs.lane_height = next;
                        self.tl.heights.clear();
                        let _ = self.save_prefs();
                    }
                }
            } else if factor != 1.0 {
                if let Some(pointer) = pointer {
                    let factor = timeline_zoom_factor(factor);
                    self.set_zoom(container, zoom * factor, pointer.x - container.left(), None);
                    self.save_prefs_later();
                }
            } else if delta != Vec2::ZERO {
                if shift {
                    self.tl.scroll.x -= delta.y + delta.x;
                } else {
                    self.tl.scroll.x -= delta.x;
                    self.tl.scroll.y -= delta.y;
                }
            }
        }
        let zoom = self.prefs.zoom;
        let content_w = label_w + ((seconds + TAIL) as f32 * zoom).max(1.0);
        let max_x = (content_w - view.width()).max(0.0);
        self.tl.scroll.x = self.tl.scroll.x.clamp(0.0, max_x);
        self.tl.scroll.y = self.tl.scroll.y.clamp(0.0, max_y);
        let scroll = self.tl.scroll;

        let painter = ui.painter_at(container);
        painter.rect_filled(container, 0, palette.panel);
        let origin = view.left() + label_w - scroll.x;
        let x = |time: f64| origin + time as f32 * zoom;
        let time_at = |px: f32| f64::from((px - origin) / zoom).clamp(0.0, duration.max(0.0));
        let body_top = view.top() + RULER;
        let row_y = |top: f32| body_top + top - scroll.y;
        let tracks_area = Rect::from_min_max(Pos2::new(view.left() + label_w, body_top), view.max);
        let label_area = Rect::from_min_max(Pos2::new(view.left(), body_top), Pos2::new(view.left() + label_w, view.bottom()));
        let mut actions: Vec<Action> = Vec::new();

        // Track backgrounds and the region past the end of the video.
        let tracks_painter = painter.with_clip_rect(tracks_area);
        for (index, row) in rows.iter().enumerate() {
            let top = row_y(row.top);
            let band = Rect::from_min_size(Pos2::new(view.left(), top), Vec2::new(view.width(), row.height));
            if band.bottom() < body_top || band.top() > view.bottom() {
                continue;
            }
            painter
                .with_clip_rect(Rect::from_min_max(Pos2::new(view.left(), body_top), view.max))
                .rect_filled(band, 0, if index % 2 == 1 { palette.track_even } else { palette.panel });
            painter
                .with_clip_rect(Rect::from_min_max(Pos2::new(view.left(), body_top), view.max))
                .hline(band.x_range(), band.bottom() - 0.5, Stroke::new(1.0, palette.border));
        }
        if duration > 0.0 && duration < 43_200.0 {
            let outside = Rect::from_min_max(
                Pos2::new(x(duration), row_y(audio_h)),
                Pos2::new(view.right(), row_y(cursor)),
            );
            if outside.width() > 0.0 {
                hatch(&tracks_painter, outside);
                tracks_painter.vline(outside.left(), outside.y_range(), Stroke::new(2.0, palette.warning));
            }
        }

        // Range selection overlay.
        if let Some((from, to)) = self.transport.range
            && !edit
        {
            let overlay = Rect::from_min_max(Pos2::new(x(from), body_top), Pos2::new(x(to), view.bottom()));
            tracks_painter.rect_filled(overlay, 0, palette.accent_soft);
            tracks_painter.vline(overlay.left(), overlay.y_range(), Stroke::new(2.0, palette.accent));
            tracks_painter.vline(overlay.right(), overlay.y_range(), Stroke::new(2.0, palette.accent));
        }

        // Empty-space gestures on the tracks.
        let body = ui.interact(tracks_area, ui.scope_id().with("tl-body"), Sense::click_and_drag());

        // Clips (and the peaks their waveforms need).
        let mut wanted: Vec<String> = Vec::new();
        let mut clip_hit = false;
        let mut begin_drag = None;
        let mut menu: Option<ClipCommand> = None;
        for row in &rows {
            let top = row_y(row.top);
            if top > view.bottom() || top + row.height < body_top {
                continue;
            }
            for &index in &row.lines {
                let line = &self.scene.lines[index];
                let lane = row.lanes.get(&line.id).copied().unwrap_or(0) as f32;
                let left = x(line.start);
                let width = ((line.end - line.start) as f32 * zoom).max(MIN_TILE);
                let clip = Rect::from_min_size(Pos2::new(left, top + row.pad + lane * (row.cue + row.pad)), Vec2::new(width, row.cue));
                if !clip.intersects(tracks_area) {
                    continue;
                }
                if let Some(asset) = line.take.asset.as_ref().or(line.reference.as_ref())
                    && self.wave_state(asset).is_none()
                {
                    wanted.push(asset.clone());
                }
                let take_draggable = !edit && line.take.asset.is_some() && self.recording.is_none() && self.can_edit_take(line);
                let response = ui.interact(
                    clip.intersect(tracks_area),
                    ui.scope_id().with(("clip", line.id)),
                    if can_edit || take_draggable { Sense::click_and_drag() } else { Sense::click() },
                );
                let gesture = self.tl.take_drag.is_some() || self.clip_drag.is_some();
                if take_draggable {
                    // The take's audible edges trim it; the rest of the clip shifts it.
                    let edge = response.hover_pos().and_then(|pointer| self.trim_handle(line, clip, zoom, pointer.x));
                    if response.hovered() && !gesture {
                        ui.ctx().set_cursor_icon(if edge.is_some() { CursorIcon::ResizeHorizontal } else { CursorIcon::Grab });
                    }
                    if response.double_clicked()
                        && let Some(end) = edge
                    {
                        actions.push(Action::TakeTrim(line.id, end, None));
                    }
                    if response.drag_started_by(egui::PointerButton::Primary)
                        && let Some(pointer) = response.interact_pointer_pos()
                    {
                        let shift = ui.input(|i| i.modifiers.shift);
                        let mine = line.take.recorded_by.as_deref() == Some(self.prefs.name.as_str());
                        let origin = ui.input(|i| i.pointer.press_origin()).unwrap_or(pointer);
                        let trim = self.trim_handle(line, clip, zoom, origin.x).filter(|_| !shift);
                        let length = self.take_length(line).unwrap_or(0.0);
                        if let Some(end) = trim {
                            let (from, to) = trim_bounds(&line.take, length);
                            self.tl.take_drag = Some(TakeDrag {
                                line: line.id,
                                origin: origin.x,
                                start: if end { to } else { from },
                                latency: None,
                                delta: 0.0,
                                trim: Some(end),
                                length,
                            });
                        } else if !shift || mine {
                            self.tl.take_drag = Some(TakeDrag {
                                line: line.id,
                                origin: origin.x,
                                start: line.take.audio_start.unwrap_or(line.start),
                                latency: shift.then(|| self.scene.take_latency.get(&self.prefs.name).copied().unwrap_or(0.0)),
                                delta: 0.0,
                                trim: None,
                                length,
                            });
                        }
                    }
                }
                clip_hit |= response.hovered() || response.dragged() || response.context_menu_opened();
                let dragging = self.clip_drag.as_ref().is_some_and(|drag| drag.original.iter().any(|row| row.id == line.id));
                let number = numbers.get(&line.id).copied().unwrap_or(0);
                if !dragging {
                    let hovered = response.hovered();
                    self.draw_clip(&tracks_painter, clip, line, number, hovered, false);
                    self.remote_selection(&tracks_painter, clip, line.id);
                }
                if response.secondary_clicked() && !self.selected.contains(&line.id) {
                    actions.push(Action::Select(line.id, false, false));
                }
                let response = if gesture { response } else { response.on_hover_ui(|ui| self.clip_tooltip(ui, line, number)) };
                response.context_menu(|ui| self.clip_menu(ui, line, &mut menu));
                if response.clicked() {
                    let (command, shift) = ui.input(|input| (input.modifiers.command, input.modifiers.shift));
                    actions.push(Action::Select(line.id, command, shift));
                    if !command && !shift && self.can_transport() && let Some(pointer) = response.interact_pointer_pos() {
                        actions.push(Action::Range(None));
                        actions.push(Action::Seek(time_at(pointer.x)));
                    }
                }
                if can_edit
                    && response.drag_started_by(egui::PointerButton::Primary)
                    && let Some(pointer) = response.interact_pointer_pos()
                {
                    let origin = ui.input(|input| input.pointer.press_origin()).unwrap_or(pointer);
                    let edge = if !locked && clip.width() > 18.0 && origin.x <= clip.left() + 8.0 {
                        Edge::Start
                    } else if !locked && clip.width() > 18.0 && origin.x >= clip.right() - 8.0 {
                        Edge::End
                    } else {
                        Edge::Move
                    };
                    begin_drag = Some((line.clone(), edge, origin));
                }
                if can_edit
                    && let Some(pointer) = response.hover_pos()
                {
                    let edge = clip.width() > 18.0 && (pointer.x < clip.left() + 8.0 || pointer.x > clip.right() - 8.0);
                    ui.ctx().set_cursor_icon(if edge && !locked { CursorIcon::ResizeHorizontal } else { CursorIcon::Grab });
                }
            }
        }
        if let Some((line, edge, origin)) = begin_drag {
            actions.push(Action::BeginDrag(line, edge, origin));
        }
        for asset in wanted {
            self.wave(&asset);
        }
        if let Some(command) = menu {
            actions.push(Action::Clip(command));
        }
        // Take shift / microphone delay gesture.
        if let Some(mut drag) = self.tl.take_drag {
            let (pointer, down, cancel) = ui.input(|i| (i.pointer.interact_pos(), i.pointer.primary_down(), i.key_pressed(egui::Key::Escape)));
            if let Some(pointer) = pointer {
                drag.delta = f64::from((pointer.x - drag.origin) / zoom);
                ui.ctx().set_cursor_icon(if drag.trim.is_some() { CursorIcon::ResizeHorizontal } else { CursorIcon::Grabbing });
            }
            if cancel || edit {
                self.tl.take_drag = None;
            } else if down {
                self.tl.take_drag = Some(drag);
            } else {
                self.tl.take_drag = None;
                if let Some(end) = drag.trim {
                    if drag.delta.abs() * f64::from(zoom) >= 2.0
                        && let Some(line) = self.scene.lines.iter().find(|line| line.id == drag.line)
                    {
                        actions.push(Action::TakeTrim(drag.line, end, Some(drag.trim_value(&line.take))));
                    }
                } else if drag.delta.abs() * f64::from(zoom) >= 4.0 {
                    actions.push(Action::TakeShift(drag.line, drag.start, drag.latency, drag.delta));
                }
            }
        }

        // Live editor drag preview.
        let mut release = false;
        if let Some(drag) = &mut self.clip_drag {
            let (pointer, shift, down, cancel) = ui.input(|i| {
                (i.pointer.interact_pos(), i.modifiers.shift, i.pointer.primary_down(), i.key_pressed(egui::Key::Escape))
            });
            if let Some(pointer) = pointer {
                let (dx, dy) = (pointer.x - drag.pointer.x, pointer.y - drag.pointer.y);
                let raw = f64::from(dx / zoom);
                drag.offset = if drag.axis_locked(dx, dy) {
                    0.0
                } else if shift {
                    raw.round()
                } else {
                    (raw * 1000.0).round() / 1000.0
                };
                drag.hovered_role = rows
                    .iter()
                    .find(|row| {
                        let top = row_y(row.top);
                        pointer.y >= top.max(body_top) && pointer.y < top + row.height
                    })
                    .map(|row| row.role.clone());
                ui.ctx().set_cursor_icon(CursorIcon::Grabbing);
            }
            if cancel || !can_edit {
                self.clip_drag = None;
            } else {
                release = !down;
            }
        }
        if let Some(drag) = &self.clip_drag {
            // Guides where the dragged line was, solid while a move keeps its time.
            if let Some(primary) = drag.original.iter().find(|line| line.id == drag.primary) {
                let stroke = if drag.locked { Stroke::new(2.0, palette.accent) } else { Stroke::new(1.0, palette.accent.gamma_multiply(0.5)) };
                for time in [primary.start, primary.end] {
                    let guide = [Pos2::new(x(time), tracks_area.top()), Pos2::new(x(time), tracks_area.bottom())];
                    if drag.locked {
                        tracks_painter.line_segment(guide, stroke);
                    } else {
                        tracks_painter.extend(Shape::dashed_line(&guide, stroke, 3.0, 3.0));
                    }
                }
            }
            for original in &drag.original {
                let mut edited = drag.replacement(original, duration, locked);
                // A moved line carries its takes along, as the edit will: the waveform moves too.
                let shift = edited.start - original.start;
                if shift != 0.0 && (edited.end - original.end - shift).abs() <= 1e-8 {
                    for take in std::iter::once(&mut edited.take).chain(&mut edited.take_history) {
                        if let Some(start) = &mut take.audio_start {
                            *start += shift;
                        }
                    }
                }
                if let Some(row) = rows.iter().find(|row| row.role == edited.character) {
                    let lane = row.lanes.get(&edited.id).copied().unwrap_or(0) as f32;
                    let top = row_y(row.top) + row.pad + lane * (row.cue + row.pad);
                    let width = ((edited.end - edited.start) as f32 * zoom).max(MIN_TILE);
                    let clip = Rect::from_min_size(Pos2::new(x(edited.start), top), Vec2::new(width, row.cue));
                    self.draw_clip(&tracks_painter, clip, &edited, numbers.get(&edited.id).copied().unwrap_or(0), false, true);
                }
            }
            if let Some(row) = drag.hovered_role.as_ref().and_then(|role| rows.iter().find(|row| &row.role == role))
                && drag.edge == Edge::Move
                && drag.original.iter().all(|line| &line.character != &row.role)
            {
                let band = Rect::from_min_size(Pos2::new(view.left() + label_w, row_y(row.top)), Vec2::new(view.width(), row.height));
                tracks_painter.rect(band, 0, palette.accent_soft, Stroke::new(2.0, palette.accent), StrokeKind::Inside);
            }
        }
        if release && let Some(drag) = self.clip_drag.take() {
            self.apply_timeline_drag(drag);
        }

        // Lane context menu: remembers where it was opened.
        if body.secondary_clicked()
            && let Some(pointer) = body.interact_pointer_pos()
        {
            let role = rows
                .iter()
                .find(|row| (row_y(row.top)..row_y(row.top) + row.height).contains(&pointer.y))
                .map(|row| row.role.clone());
            self.tl.menu_at = Some((time_at(pointer.x), role));
        }
        body.context_menu(|ui| self.lane_menu(ui, can_edit && !locked, &mut actions));
        if (!clip_hit || body.dragged() || body.drag_stopped()) && self.clip_drag.is_none() {
            if !edit && self.can_transport() {
                self.range_input(&body, time_at, duration, &mut actions);
            }
            if let Some(pointer) = body.interact_pointer_pos() {
                let row = rows.iter().find(|row| {
                    let top = row_y(row.top);
                    (top..top + row.height).contains(&pointer.y)
                });
                if edit && body.double_clicked() {
                    if let Some(row) = row && can_edit && !locked {
                        actions.push(Action::CreateLine(row.role.clone(), time_at(pointer.x)));
                    }
                } else if body.dragged() && self.tl.selecting.is_some() {
                    if pointer.x > view.right() - 16.0 {
                        self.tl.scroll.x += 12.0;
                    } else if pointer.x < view.left() + label_w + 16.0 {
                        self.tl.scroll.x -= 12.0;
                    }
                } else if edit && body.clicked() && self.can_transport() {
                    actions.push(Action::Range(None));
                    actions.push(Action::Seek(time_at(pointer.x)));
                }
            }
        }

        // Source lanes of the audio group.
        if self.tl.audio_open {
            let mut top = row_y(AUDIO_HEADER + AUDIO_SOURCES);
            for (channel, _) in &audio_rows {
                let lane = Rect::from_min_size(Pos2::new(view.left() + label_w, top), Vec2::new(view.width() - label_w, AUDIO_ROW));
                tracks_painter.rect_filled(lane, 0, palette.panel);
                tracks_painter.hline(view.x_range(), lane.bottom() - 0.5, Stroke::new(1.0, palette.border));
                self.audio_lane(&tracks_painter, lane, channel, origin, zoom);
                top += AUDIO_ROW;
            }
        }

        // Role labels (sticky on the left).
        let label_painter = painter.with_clip_rect(label_area);
        let mut role_drag_target = None;
        for row in &rows {
            let top = row_y(row.top);
            let label = Rect::from_min_size(Pos2::new(view.left(), top), Vec2::new(label_w, row.height));
            if label.bottom() < body_top || label.top() > view.bottom() {
                continue;
            }
            label_painter.add(egui::Shape::Rect(
                egui::epaint::RectShape::filled(label.translate(Vec2::new(4.0, 0.0)), 0, Color32::from_black_alpha(89))
                    .with_blur_width(10.0),
            ));
            label_painter.rect_filled(label, 0, palette.raised);
            label_painter.vline(label.right() - 0.5, label.y_range(), Stroke::new(1.0, palette.border_strong));
            label_painter.hline(label.x_range(), label.bottom() - 0.5, Stroke::new(1.0, palette.border));
            if let Some(drag) = &self.tl.role_drag
                && drag.role == row.role
            {
                label_painter.rect_stroke(label, 0, Stroke::new(1.0, palette.accent), StrokeKind::Inside);
            }
            // The whole label opens the role menu; its controls sit on top.
            let background = ui.interact(label.intersect(label_area), ui.scope_id().with(("role-menu", &row.role)), Sense::click());
            background.context_menu(|ui| self.role_menu(ui, &row.role, edit, claims_enabled && row.total > 0, &mut actions));
            let pad = if row.height < 60.0 { 4.0 } else { 6.0 };
            let inner_top = top + pad;
            let inner = Rect::from_min_max(
                Pos2::new(label.left() + 10.0, inner_top.min(label.bottom() - 60.0).max(top + pad)),
                Pos2::new(label.right() - 10.0, label.bottom() - pad),
            );
            let mut child = ui.new_child(
                UiBuilder::new()
                    .id_salt(("role-label", &row.role))
                    .max_rect(inner)
                    .layout(Layout::top_down(Align::Min)),
            );
            child.set_clip_rect(label.intersect(label_area));
            self.role_label(&mut child, row, edit, claims_enabled, &mut actions);
            // Height handle at the bottom of the label.
            let handle = Rect::from_min_max(Pos2::new(label.left() + 4.0, label.bottom() - 6.0), Pos2::new(label.right() - 4.0, label.bottom()));
            let resize = ui
                .interact(handle.intersect(label_area), ui.scope_id().with(("role-height", &row.role)), Sense::click_and_drag())
                .on_hover_and_drag_cursor(CursorIcon::ResizeVertical)
                .on_hover_text(lang.tr("splitter.hint"));
            label_painter.rect_filled(
                handle,
                0,
                palette.border.gamma_multiply(if resize.hovered() || resize.dragged() { 1.0 } else { 0.45 }),
            );
            if resize.double_clicked() {
                self.tl.heights.remove(&row.role);
            } else if resize.drag_started() {
                self.tl.height_drag = Some((row.role.clone(), row.height, ui.input(|i| i.pointer.press_origin().map_or(0.0, |p| p.y))));
            } else if resize.dragged()
                && let Some((role, height, origin)) = &self.tl.height_drag
                && role == &row.role
                && let Some(pointer) = resize.interact_pointer_pos()
            {
                let next = (height + pointer.y - origin).clamp(36.0, 600.0);
                self.tl.heights.insert(role.clone(), next);
            }
            if resize.drag_stopped() {
                self.tl.height_drag = None;
            }
            if let Some(drag) = &self.tl.role_drag
                && drag.pointer >= top
                && drag.pointer < top + row.height
            {
                let after = drag.pointer > top + row.height / 2.0;
                role_drag_target = Some((row.role.clone(), after));
                let y = if after { top + row.height } else { top };
                painter.hline(view.x_range(), y, Stroke::new(3.0, palette.accent));
            }
        }
        if let Some(drag) = &mut self.tl.role_drag {
            match ui.input(|i| (i.pointer.interact_pos(), i.pointer.primary_down())) {
                (Some(pointer), true) => drag.pointer = pointer.y,
                _ => {
                    let drag = self.tl.role_drag.take().expect("role drag");
                    if (drag.pointer - drag.origin).abs() > 4.0
                        && let Some((target, after)) = role_drag_target
                        && target != drag.role
                    {
                        let order: Vec<String> = roles.iter().filter(|role| **role != drag.role).cloned().collect();
                        let mut index = order.iter().position(|role| *role == target).unwrap_or(order.len());
                        if after {
                            index += 1;
                        }
                        actions.push(Action::MoveRole(drag.role, index));
                    }
                }
            }
        }

        // "Add role" row under the last track.
        if add_row {
            let top = row_y(cursor);
            let label = Rect::from_min_size(Pos2::new(view.left(), top), Vec2::new(label_w, ADD_ROW));
            if label.intersects(label_area) {
                label_painter.rect_filled(label, 0, palette.raised);
                label_painter.vline(label.right() - 0.5, label.y_range(), Stroke::new(1.0, palette.border_strong));
                let mut child = ui.new_child(
                    UiBuilder::new()
                        .id_salt("add-role")
                        .max_rect(label.shrink2(Vec2::new(10.0, 4.0)))
                        .layout(Layout::left_to_right(Align::Center)),
                );
                child.set_clip_rect(label.intersect(label_area));
                let text = lang.tr("editor.addRole");
                let galley = child.painter().layout_no_wrap(text.to_owned(), FontId::proportional(12.0), palette.secondary);
                let (rect, response) = child.allocate_exact_size(galley.size() + Vec2::new(16.0, 10.0), Sense::click());
                response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, text));
                let hovered = response.hovered();
                dashed_rect(child.painter(), rect, if hovered { palette.accent } else { palette.border_strong });
                child.painter().galley(rect.center() - galley.size() / 2.0, galley, if hovered { palette.text } else { palette.secondary });
                if response.clicked() {
                    actions.push(Action::AddRole);
                }
            }
        }

        // The audio group header and sources stay at the left edge.
        self.audio_group(ui, view, row_y(0.0), body_top, label_w, &audio_rows, &mut actions);

        // Ruler.
        let title = lang.tr(if roles.len() > 1 { "rolesTrack" } else { "linesTrack" });
        self.ruler(ui, &painter, view, label_w, origin, seconds, duration, edit, title, &mut actions);

        // Playhead.
        let head = x(self.transport.position);
        if head >= view.left() + label_w - 1.0 && head <= view.right() {
            painter.with_clip_rect(Rect::from_min_max(Pos2::new(view.left() + label_w, view.top()), view.max)).rect_filled(
                Rect::from_min_size(Pos2::new(head - 1.0, view.top()), Vec2::new(2.0, view.height())),
                0,
                rgb(0xef4444),
            );
        }

        // Role column handle.
        self.column_handle(ui, &painter, view, container, label_w);

        // Scrollbars.
        self.tl.scroll.x = scrollbar(ui, "tl-hscroll", Rect::from_min_max(Pos2::new(container.left(), container.bottom() - SCROLLBAR), Pos2::new(container.right() - SCROLLBAR, container.bottom())), self.tl.scroll.x, content_w, view.width(), false);
        self.tl.scroll.y = scrollbar(ui, "tl-vscroll", Rect::from_min_max(Pos2::new(container.right() - SCROLLBAR, container.top()), Pos2::new(container.right(), container.bottom() - SCROLLBAR)), self.tl.scroll.y, content_h, view.height(), true);
        painter.rect_filled(Rect::from_min_max(container.max - Vec2::splat(SCROLLBAR), container.max), 0, palette.raised);

        // Collaborators: this participant's pointer out, everyone else's in (Edit mode).
        let audio_top = AUDIO_HEADER + AUDIO_SOURCES;
        let row_rect = |kind: &str, key: &str| -> Option<Rect> {
            let band = |top: f32, height: f32| Rect::from_min_size(Pos2::new(view.left() + label_w, row_y(top)), Vec2::new(view.width() - label_w, height));
            match kind {
                "ruler" => Some(Rect::from_min_size(Pos2::new(view.left() + label_w, view.top()), Vec2::new(view.width() - label_w, RULER))),
                "audio" => audio_rows.iter().position(|(channel, _)| *channel == key).map(|index| band(audio_top + index as f32 * AUDIO_ROW, AUDIO_ROW)),
                _ => rows.iter().find(|row| row.role == key).map(|row| band(row.top, row.height)),
            }
        };
        self.pointer = None;
        if edit
            && let Some(pointer) = ui.input(|input| input.pointer.hover_pos())
            && ui.rect_contains_pointer(Rect::from_min_max(Pos2::new(view.left() + label_w, view.top()), view.max))
        {
            let found = if pointer.y < body_top {
                Some(("ruler".to_owned(), "ruler".to_owned()))
            } else {
                audio_rows
                    .iter()
                    .map(|(channel, _)| ("audio".to_owned(), (*channel).to_owned()))
                    .chain(rows.iter().map(|row| ("role".to_owned(), row.role.clone())))
                    .find(|(kind, key)| row_rect(kind, key).is_some_and(|rect| rect.y_range().contains(pointer.y)))
            };
            if let Some((row_type, row_key)) = found
                && let Some(rect) = row_rect(&row_type, &row_key)
            {
                self.pointer = Some(crate::room::Cursor {
                    time: time_at(pointer.x),
                    y: ((pointer.y - rect.top()) / rect.height().max(1.0)).clamp(0.0, 1.0),
                    row_type,
                    row_key,
                });
            }
        }
        if edit && self.prefs.show_cursors {
            let overlay = ui.painter().with_clip_rect(Rect::from_min_max(Pos2::new(view.left() + label_w, view.top()), view.max));
            for (name, presence) in &self.remote_presence {
                let Some(cursor) = &presence.cursor else { continue };
                let Some(rect) = row_rect(&cursor.row_type, &cursor.row_key) else { continue };
                let at = Pos2::new(x(cursor.time), rect.top() + rect.height() * cursor.y);
                let color = panels::player_color(name);
                let galley = overlay.layout_no_wrap(format!("↖ {name}"), FontId::proportional(11.0), Color32::WHITE);
                let label = Rect::from_min_size(at, galley.size() + Vec2::new(8.0, 4.0));
                overlay.rect_filled(label, 3, color);
                overlay.galley(label.min + Vec2::new(4.0, 2.0), galley, Color32::WHITE);
            }
        }

        for action in actions {
            self.timeline_action(action);
        }
    }

    /// Chips naming the collaborators who have this line selected (`selection-presence`).
    fn remote_selection(&self, painter: &egui::Painter, clip: Rect, id: u64) {
        let names: Vec<String> = self
            .remote_presence
            .iter()
            .filter(|(_, presence)| presence.selection.contains(&id) || presence.editing.contains(&id))
            .map(|(name, presence)| if presence.editing.contains(&id) { format!("✎ {name}") } else { name.clone() })
            .collect();
        if names.is_empty() {
            return;
        }
        let plain = |name: &str| name.trim_start_matches("✎ ").to_owned();
        let first = panels::player_color(&plain(&names[0]));
        painter.rect_stroke(clip, 6, Stroke::new(2.0, first), egui::StrokeKind::Outside);
        let mut right = clip.right() - 2.0;
        for name in names {
            let color = panels::player_color(&plain(&name));
            let galley = painter.layout_no_wrap(name.clone(), FontId::proportional(9.5), Color32::WHITE);
            let chip = Rect::from_min_size(Pos2::new(right - galley.size().x - 8.0, clip.bottom() - galley.size().y - 6.0), galley.size() + Vec2::new(8.0, 3.0));
            if chip.left() < clip.left() + 2.0 {
                break;
            }
            painter.rect_filled(chip, 4, color);
            painter.galley(chip.min + Vec2::new(4.0, 1.5), galley, Color32::WHITE);
            right = chip.left() - 3.0;
        }
    }

    /// Deleting a track asks where its lines go; an empty one is only confirmed.
    pub(super) fn ask_role_deletion(&mut self, role: String) {
        let lang = self.prefs.locale;
        let lines = self.scene.lines.iter().filter(|line| line.character == role).count();
        if lines == 0 {
            let mut prompt = prompt::Prompt::confirm(
                lang.tf("track.deleteEmpty", &[("name", &role)]),
                prompt::PromptAction::DeleteRole(role),
            );
            prompt.danger = true;
            self.ask(prompt);
        } else {
            let takes = self.scene.lines.iter().filter(|line| line.character == role && line.take.asset.is_some()).count();
            let mut choices: Vec<String> = self.track_order().iter().filter(|name| **name != role).cloned().collect();
            choices.push(lang.tr("track.new").to_owned());
            let mut prompt = prompt::Prompt::confirm(
                format!("{}\n\n{}", lang.tf("track.deleteTitle", &[("name", &role)]), lang.tf("track.deleteCounts", &[("n", &lines), ("m", &takes)])),
                prompt::PromptAction::DeleteTrack(role),
            );
            prompt.choices = Some((choices, 0));
            prompt.text = Some(String::new());
            prompt.confirm_key = "track.transfer";
            self.ask(prompt);
        }
    }

    fn timeline_action(&mut self, action: Action) {
        let lang = self.prefs.locale;
        match action {
            Action::Select(id, command, shift) => {
                if shift && self.draft.is_some() {
                    self.select_range(id);
                } else {
                    self.select(id, command);
                }
                self.tl.reveal = self.tl.reveal.filter(|reveal| *reveal == id);
            }
            Action::Seek(time) => self.seek(time),
            Action::Range(range) => self.transport.range = range,
            Action::BeginDrag(line, edge, origin) => {
                if !self.selected.contains(&line.id) || edge != Edge::Move {
                    self.select(line.id, false);
                }
                let original = self
                    .scene
                    .lines
                    .iter()
                    .filter(|row| self.selected.contains(&row.id))
                    .cloned()
                    .collect();
                self.clip_drag = Some(Drag {
                    original,
                    primary: line.id,
                    edge,
                    pointer: origin,
                    hovered_role: None,
                    offset: 0.0,
                    released: false,
                    locked: false,
                });
            }
            Action::CreateLine(role, time) => {
                self.selected_role = Some(role);
                self.transport.position = time;
                self.add_line();
            }
            Action::RoleEffects(role) => self.open_effects(FxScope::Role(role)),
            Action::ClaimRole(role, release) => self.edit_room(Edit::ClaimRole { role, release }),
            Action::RenameRole(role) => {
                let mut prompt = prompt::Prompt::confirm(
                    lang.tf("char.renameTrack", &[("name", &role)]),
                    prompt::PromptAction::RenameRole(role.clone()),
                );
                prompt.text = Some(role);
                self.ask(prompt);
            }
            Action::DeleteRole(role) => self.ask_role_deletion(role),
            Action::AddRole => {
                let mut prompt = prompt::Prompt::confirm(lang.tr("editor.trackPrompt").into(), prompt::PromptAction::AddRole);
                prompt.text = Some(String::new());
                self.ask(prompt);
            }
            Action::MoveRole(role, index) => {
                self.scene_op(editor::SceneOp::MoveTrack { role, index });
            }
            Action::ToggleAudio => {
                self.tl.audio_open = !self.tl.audio_open;
                self.prefs.audio_open = self.tl.audio_open;
                let _ = self.save_prefs();
            }
            Action::Mix(mix, personal) => {
                if personal {
                    self.monitor = Some(*mix);
                    self.prefs.monitor_mix = self.monitor.clone();
                    let _ = self.save_prefs();
                    self.invalidate_mix();
                } else {
                    self.scene_op(editor::SceneOp::ProjectMix(*mix));
                }
            }
            Action::MixMode(personal) => {
                if personal && self.monitor.is_none() {
                    self.monitor = Some(self.scene.mix.clone());
                } else if !personal {
                    self.monitor = None;
                }
                self.prefs.monitor_mix = self.monitor.clone();
                let _ = self.save_prefs();
                self.invalidate_mix();
            }
            Action::ResetMonitor => {
                if self.monitor.is_some() {
                    self.monitor = Some(self.scene.mix.clone());
                    self.prefs.monitor_mix = self.monitor.clone();
                    let _ = self.save_prefs();
                    self.invalidate_mix();
                }
            }
            Action::AudioTracks(original, backing) => {
                self.scene_op(editor::SceneOp::AudioTracks { original, backing });
            }
            Action::ImportBacking => {
                if let Some(path) = rfd::FileDialog::new()
                    .add_filter("Audio", archive::AUDIO_EXTENSIONS)
                    .pick_file()
                {
                    match self.store.add(&path, false) {
                        Ok(asset) => {
                            let name = path.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default();
                            let size = std::fs::metadata(&path).map(|meta| meta.len()).unwrap_or(0);
                            self.edit_room(Edit::SetBacking(Some((asset, model::SourceMetadata { name, duration: 0.0, size }))))
                        }
                        Err(error) => self.failure(error),
                    }
                }
            }
            Action::TakeShift(id, start, latency, delta) => {
                if let Some(latency) = latency {
                    // Dragging right makes takes sound later, so the correction decreases.
                    let ms = (latency - delta * 1000.0).round().clamp(-1000.0, 1000.0);
                    let noise = self.with_newest(|scene| scene.noise_reduction.actors.get(&self.prefs.name).cloned()).unwrap_or_default();
                    self.edit_room(Edit::ActorAudio { noise, delay: ms });
                } else if let Some(line) = self.newest_line(id) {
                    let mut next = line.clone();
                    next.take.audio_start = Some(((start + delta).max(0.0) * 1000.0).round() / 1000.0);
                    self.edit_room(Edit::UpdateLine { expected: line, line: next.clone() });
                    if self.draft.as_ref().is_some_and(|draft| draft.id == id) {
                        self.draft = Some(next);
                    }
                }
            }
            Action::TakeTrim(id, end, value) => {
                let Some(line) = self.newest_line(id) else { return };
                let Some(length) = self.take_length(&line) else { return };
                let (mut from, mut to) = trim_bounds(&line.take, length);
                if end {
                    to = value.unwrap_or(length);
                } else {
                    from = value.unwrap_or(0.0);
                }
                let mut next = line.clone();
                next.take.trim_start = Some(from.clamp(0.0, length));
                next.take.trim_end = Some(to.clamp(from + 0.01, length.max(from + 0.01)));
                next.take.trim_enabled = true;
                if next != line {
                    self.inspector_command(inspector::Command::Update(next), &line);
                }
            }
            Action::Clip(command) => self.clip_command(command),
            Action::SelectRole(role) => {
                let ids: Vec<u64> = self.scene.lines.iter().filter(|line| line.character == role && self.line_visible(line)).map(|line| line.id).collect();
                if let Some(first) = ids.first() {
                    self.select(*first, false);
                    self.selected.extend(ids);
                }
            }
            Action::RemoveBacking => {
                let mut prompt = prompt::Prompt::confirm(lang.tr("backing.removeConfirm").into(), prompt::PromptAction::RemoveBacking);
                prompt.danger = true;
                self.ask(prompt);
            }
        }
    }

    /// The sticky label of a role track. Short (compact) tracks keep the name and the count;
    /// every action stays available from the label's context menu.
    fn role_label(&mut self, ui: &mut Ui, row: &Row, edit: bool, claims: bool, actions: &mut Vec<Action>) {
        let lang = self.prefs.locale;
        let palette = self.prefs.theme.palette();
        let available = ui.available_height();
        let second_row = available >= 40.0;
        // The claim sits on the progress row: a row of its own was cut by a default lane's edge.
        let claim = claims && row.total > 0 && !edit;
        let tools = self.can_moderate() || edit;
        ui.spacing_mut().item_spacing = Vec2::new(6.0, 4.0);
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 6.0;
            if edit {
                let handle = ui.add(CssButton::new(Kind::Icon, "⠿").padding(4.0, 2.0).hint(lang.tr("track.reorder")));
                if handle.drag_started() || handle.is_pointer_button_down_on() && self.tl.role_drag.is_none() {
                    let y = ui.input(|i| i.pointer.interact_pos().map_or(0.0, |p| p.y));
                    self.tl.role_drag = Some(RoleDrag { role: row.role.clone(), origin: y, pointer: y });
                }
            } else if tools {
                self.role_effects_button(ui, row, &palette, actions);
            }
            let count = format!("{} / {}", row.recorded, row.total);
            let trailing = if second_row { 0.0 } else { ui.painter().layout_no_wrap(count.clone(), FontId::proportional(10.0), palette.secondary).size().x + 6.0 };
            let name = widgets::label_in(
                ui,
                [(ui.available_width() - trailing).max(20.0), 20.0],
                egui::Label::new(RichText::new(&row.role).font(bold(12.0)).color(palette.text))
                    .truncate()
                    .sense(Sense::click()),
            );
            if name.clicked() {
                self.selected_role = Some(row.role.clone());
            }
            name.context_menu(|ui| self.role_menu(ui, &row.role, edit, claims && row.total > 0, actions));
            if !second_row {
                ui.label(RichText::new(count).size(10.0).color(palette.secondary));
            }
        });
        if !second_row {
            return;
        }
        // Role progress: bar and "n / total". In Edit mode the track tools lead this row so
        // that the name above is never squeezed.
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 4.0;
            if edit {
                self.role_effects_button(ui, row, &palette, actions);
                if ui
                    .add(
                        CssButton::new(Kind::Icon, "✎")
                            .padding(6.0, 2.0)
                            .color(palette.secondary)
                            .hint(lang.tf("char.renameTrack", &[("name", &row.role)])),
                    )
                    .clicked()
                {
                    actions.push(Action::RenameRole(row.role.clone()));
                }
                if ui
                    .add(CssButton::new(Kind::Icon, "×").padding(6.0, 2.0).color(palette.secondary).hint(lang.tr("track.delete")))
                    .clicked()
                {
                    actions.push(Action::DeleteRole(row.role.clone()));
                }
                ui.add_space(2.0);
            }
            let count = format!("{} / {}", row.recorded, row.total);
            let galley = ui.painter().layout_no_wrap(count.clone(), FontId::proportional(10.0), palette.secondary);
            let claim_width = if claim { self.claim_width(ui, row) } else { 0.0 };
            let reserve = if claim { claim_width } else { galley.size().x } + 6.0;
            let (bar, response) = ui.allocate_exact_size(Vec2::new((ui.available_width() - reserve).max(12.0), 12.0), Sense::hover());
            let track = Rect::from_center_size(bar.center(), Vec2::new(bar.width(), 3.0));
            ui.painter().rect_filled(track, 3, palette.border_strong);
            let fraction = if row.total == 0 { 0.0 } else { row.recorded as f32 / row.total as f32 };
            ui.painter().rect_filled(Rect::from_min_size(track.min, Vec2::new(track.width() * fraction, 3.0)), 3, palette.accent);
            response.on_hover_text(lang.tf(
                "role.progress",
                &[("name", &row.role), ("recorded", &row.recorded), ("remaining", &(row.total - row.recorded)), ("total", &row.total)],
            ));
            ui.add_space(2.0);
            if claim {
                self.claim_chip(ui, row, &palette, actions);
            } else {
                ui.label(RichText::new(count).size(10.0).color(palette.secondary));
            }
        });
    }

    /// The width [`Self::claim_chip`] takes.
    fn claim_width(&self, ui: &Ui, row: &Row) -> f32 {
        let lang = self.prefs.locale;
        let text = match self.scene.role_claims.get(&row.role) {
            None => lang.tr("claimRoleShort").to_owned(),
            Some(owner) if *owner == self.prefs.name => format!("🎭 {}", lang.tr("you")),
            Some(owner) => format!("🔒 {owner}"),
        };
        let release = self.scene.role_claims.get(&row.role).is_some_and(|owner| *owner == self.prefs.name || self.can_moderate());
        let width = ui.painter().layout_no_wrap(text, bold(10.0), Color32::WHITE).size().x + 16.0;
        width + if release { 26.0 } else { 0.0 }
    }

    /// Who holds the role, with claim / release buttons.
    fn claim_chip(&mut self, ui: &mut Ui, row: &Row, palette: &Palette, actions: &mut Vec<Action>) {
        let lang = self.prefs.locale;
        let palette = *palette;
        {
            let owner = self.scene.role_claims.get(&row.role).cloned();
            {
                ui.spacing_mut().item_spacing.x = 4.0;
                match owner {
                    None => {
                        if ui
                            .add(
                                CssButton::new(Kind::Icon, lang.tr("claimRoleShort"))
                                    .size(10.0)
                                    .padding(7.0, 2.0)
                                    .radius(99.0)
                                    .stroke(palette.border_strong)
                                    .color(palette.secondary),
                            )
                            .clicked()
                        {
                            actions.push(Action::ClaimRole(row.role.clone(), false));
                        }
                    }
                    Some(owner) if owner == self.prefs.name => {
                        role_badge(ui, &format!("🎭 {}", lang.tr("you")), palette.accent_soft, palette.accent_text, rgba(0x8b5cf6, 0.45));
                        if ui.add(CssButton::new(Kind::Icon, "✖").size(10.0).padding(6.0, 1.0).radius(99.0)).clicked() {
                            actions.push(Action::ClaimRole(row.role.clone(), true));
                        }
                    }
                    Some(owner) => {
                        role_badge(ui, &format!("🔒 {owner}"), palette.warning_soft, palette.warning_text, rgba(0xf59e0b, 0.4));
                        if self.can_moderate()
                            && ui
                                .add(
                                    CssButton::new(Kind::Icon, "✖")
                                        .size(10.0)
                                        .padding(6.0, 1.0)
                                        .radius(99.0)
                                        .hint(lang.tf("host.releaseRole", &[("owner", &owner)])),
                                )
                                .clicked()
                        {
                            actions.push(Action::ClaimRole(row.role.clone(), true));
                        }
                    }
                }
            }
        }
    }

    /// The sliders button that opens the role's effects (`.track-fx`).
    fn role_effects_button(&self, ui: &mut Ui, row: &Row, palette: &Palette, actions: &mut Vec<Action>) {
        let lang = self.prefs.locale;
        let (rect, response) = ui.allocate_exact_size(Vec2::new(26.0, 24.0), Sense::click());
        sliders_icon(ui, rect, &response, palette);
        let response = response.on_hover_text(lang.tr("fx.configureRole"));
        response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, lang.tr("fx.configureRole")));
        if response.clicked() {
            actions.push(Action::RoleEffects(row.role.clone()));
        }
    }

    /// Right-click menu of a role label: the track tools, claims and selection.
    fn role_menu(&self, ui: &mut Ui, role: &str, edit: bool, claims: bool, actions: &mut Vec<Action>) {
        let lang = self.prefs.locale;
        ui.set_min_width(200.0);
        if (self.can_moderate() || edit) && ui.button(lang.tr("fx.configureRole")).clicked() {
            actions.push(Action::RoleEffects(role.to_owned()));
            ui.close();
        }
        if ui.button(lang.tr("menu.selectRole")).clicked() {
            actions.push(Action::SelectRole(role.to_owned()));
            ui.close();
        }
        if edit {
            ui.separator();
            if ui.button(lang.tf("char.renameTrack", &[("name", &role)])).clicked() {
                actions.push(Action::RenameRole(role.to_owned()));
                ui.close();
            }
            let order = characters(&self.scene);
            if let Some(index) = order.iter().position(|name| name == role) {
                if ui.add_enabled(index > 0, egui::Button::new(lang.tr("menu.moveUp"))).clicked() {
                    actions.push(Action::MoveRole(role.to_owned(), index - 1));
                    ui.close();
                }
                if ui.add_enabled(index + 1 < order.len(), egui::Button::new(lang.tr("menu.moveDown"))).clicked() {
                    actions.push(Action::MoveRole(role.to_owned(), index + 1));
                    ui.close();
                }
            }
            if ui.button(lang.tr("track.delete")).clicked() {
                actions.push(Action::DeleteRole(role.to_owned()));
                ui.close();
            }
        }
        if claims {
            ui.separator();
            match self.scene.role_claims.get(role) {
                None => {
                    if ui.button(lang.tf("claim.role", &[("character", &role)])).clicked() {
                        actions.push(Action::ClaimRole(role.to_owned(), false));
                        ui.close();
                    }
                }
                Some(owner) if *owner == self.prefs.name => {
                    if ui.button(lang.tf("release.role", &[("character", &role)])).clicked() {
                        actions.push(Action::ClaimRole(role.to_owned(), true));
                        ui.close();
                    }
                }
                Some(owner) => {
                    if self.can_moderate() && ui.button(lang.tf("host.releaseRole", &[("owner", owner)])).clicked() {
                        actions.push(Action::ClaimRole(role.to_owned(), true));
                        ui.close();
                    }
                }
            }
        }
    }

    /// Right-click menu of the empty lane space.
    fn lane_menu(&self, ui: &mut Ui, structural: bool, actions: &mut Vec<Action>) {
        let lang = self.prefs.locale;
        let Some((time, role)) = self.tl.menu_at.clone() else {
            ui.close();
            return;
        };
        ui.set_min_width(200.0);
        let edit = self.scene.editor_mode == EditorMode::Edit;
        if edit
            && let Some(role) = &role
            && ui.add_enabled(structural, egui::Button::new(lang.tr("menu.addLineHere"))).clicked()
        {
            actions.push(Action::CreateLine(role.clone(), time));
            ui.close();
        }
        if self.can_transport() {
            if ui.button(lang.tr("menu.seekHere")).clicked() {
                actions.push(Action::Seek(time));
                ui.close();
            }
            if !edit && ui.button(lang.tr("menu.rangeHere")).clicked() {
                let (from, to) = (self.transport.position.min(time), self.transport.position.max(time));
                actions.push(Action::Range((to - from > 0.01).then_some((from, to))));
                ui.close();
            }
        }
        if let Some(role) = role
            && ui.button(lang.tr("menu.selectRole")).clicked()
        {
            actions.push(Action::SelectRole(role));
            ui.close();
        }
    }

    /// The length of a line's take in seconds, from the take or its decoded waveform.
    fn take_length(&self, line: &Line) -> Option<f64> {
        line.take.duration.filter(|length| *length > 0.0).or_else(|| {
            match self.wave_state(line.take.asset.as_deref()?) {
                Some(waves::WaveState::Ready(wave)) => Some(wave.duration),
                _ => None,
            }
        })
    }

    /// Whether the pointer at `x` is on a trim grip of the take: `Some(true)` for the end.
    fn trim_handle(&self, line: &Line, clip: Rect, zoom: f32, x: f32) -> Option<bool> {
        if clip.width() < 24.0 || line.take.asset.is_none() {
            return None;
        }
        let length = self.take_length(line)?;
        let latency = line.take.recorded_by.as_ref().and_then(|name| self.scene.take_latency.get(name)).copied().unwrap_or(0.0) / 1000.0;
        let origin = clip.left() + ((line.take.audio_start.unwrap_or(line.start) - latency - line.start) as f32) * zoom;
        let (from, to) = trim_bounds(&line.take, length);
        let left = (origin + from as f32 * zoom).clamp(clip.left() + 2.0, clip.right() - 2.0);
        let right = (origin + to as f32 * zoom).clamp(clip.left() + 2.0, clip.right() - 2.0);
        let (near_left, near_right) = ((x - left).abs(), (x - right).abs());
        if near_left.min(near_right) > 6.0 || right - left < 8.0 {
            return None;
        }
        Some(near_right < near_left)
    }

    /// The hover card of a clip: full caption, role, author, take length, retake note, history.
    fn clip_tooltip(&self, ui: &mut Ui, line: &Line, number: usize) {
        let lang = self.prefs.locale;
        let palette = self.prefs.theme.palette();
        ui.set_max_width(320.0);
        ui.label(RichText::new(format!("#{number} · {}", line.character)).font(bold(12.0)).color(palette.text));
        let caption = if line.caption.is_empty() { lang.tr("lineFallback") } else { line.caption.as_str() };
        ui.add(egui::Label::new(RichText::new(caption).size(12.0).color(palette.text)).wrap());
        let clock = |seconds: f64| {
            let tenths = (seconds * 10.0).round().max(0.0) as u64;
            format!("{}:{:02}.{}", tenths / 600, tenths / 10 % 60, tenths % 10)
        };
        let mut facts = vec![format!("{}–{}", clock(line.start), clock(line.end))];
        if line.take.asset.is_some() {
            if let Some(author) = &line.take.recorded_by {
                facts.push(lang.tf("recordedBy", &[("owner", author)]));
            }
            if let Some(length) = self.take_length(line) {
                facts.push(lang.tf("tip.take", &[("seconds", &format!("{length:.1}"))]));
            }
        } else {
            facts.push(lang.tr("tip.noTake").to_owned());
        }
        if !line.take_history.is_empty() {
            facts.push(lang.tf("tip.history", &[("n", &line.take_history.len())]));
        }
        ui.label(RichText::new(facts.join(" · ")).size(11.0).color(palette.secondary));
        if line.needs_retake {
            let note = line.retake_comment.as_deref().filter(|note| !note.trim().is_empty());
            let text = match note {
                Some(note) => format!("↻ {} — {note}", lang.tr("retake.label")),
                None => format!("↻ {}", lang.tr("retake.label")),
            };
            ui.add(egui::Label::new(RichText::new(text).size(11.0).color(palette.warning_text)).wrap());
        }
    }

    /// Right-click menu of a clip. Every item follows the rules of the matching inspector
    /// button, and runs through the same commands.
    fn clip_menu(&self, ui: &mut Ui, line: &Line, out: &mut Option<ClipCommand>) {
        use inspector::Command;
        let lang = self.prefs.locale;
        ui.set_min_width(220.0);
        let id = line.id;
        let edit = self.scene.editor_mode == EditorMode::Edit;
        let recorded = line.take.asset.is_some();
        let idle = self.recording.is_none();
        let roles: Vec<String> = characters(&self.scene).into_iter().filter(|role| *role != line.character).collect();
        let audible = self.can_hear(line, &line.take);
        if edit {
            // Another participant's edit lease locks the line, as in the inspector.
            let leased = self.remote_presence.iter().any(|(_, presence)| presence.editing.contains(&id));
            let structural = !self.scene.protect_timings && idle && !leased;
            menu_item(ui, true, lang.tr("menu.editLine"), ClipCommand::Select(id), out);
            menu_item(ui, self.can_transport(), lang.tr("editor.seek"), ClipCommand::Inspector(id, Command::Seek(line.start)), out);
            menu_item(ui, structural, lang.tr("menu.duplicate"), ClipCommand::Duplicate(id), out);
            role_submenu(ui, idle && !leased, lang.tr("menu.moveTo"), &roles, out, |role| ClipCommand::MoveTo(id, role));
            if recorded {
                menu_item(ui, audible, lang.tr("playTake"), ClipCommand::Inspector(id, Command::PlayTake(line.take.clone())), out);
            }
            menu_item(ui, true, lang.tr("menu.copyText"), ClipCommand::Copy(id), out);
            ui.separator();
            menu_item(ui, structural, lang.tr("editor.delete"), ClipCommand::Inspector(id, Command::DeleteLine), out);
            return;
        }
        let owner = self.line_owner(line);
        let mine = owner.as_deref() == Some(self.prefs.name.as_str());
        let role_owner = self.scene.role_claims.get(&line.character).cloned();
        let recording = self.recording.as_ref().is_some_and(|recording| recording.line == id);
        if mine {
            let label = if recording {
                lang.tr("inspector.stopRecording")
            } else if recorded {
                lang.tr("rerecord")
            } else {
                lang.tr("record")
            };
            menu_item(ui, self.task.is_none() && (recording || idle), label, ClipCommand::Inspector(id, Command::Record), out);
        }
        if recorded {
            menu_item(ui, audible, lang.tr("playTake"), ClipCommand::Inspector(id, Command::PlayTake(line.take.clone())), out);
        }
        if self.has_reference(line) {
            menu_item(ui, true, lang.tr("insp.original"), ClipCommand::Inspector(id, Command::Reference), out);
        }
        if recorded && self.can_moderate() {
            ui.separator();
            if line.needs_retake {
                menu_item(ui, true, lang.tr("menu.retakeNote"), ClipCommand::Retake(id, true), out);
                menu_item(ui, true, lang.tr("menu.retakeClear"), ClipCommand::Retake(id, false), out);
            } else {
                menu_item(ui, true, lang.tr("menu.retake"), ClipCommand::Retake(id, true), out);
            }
        }
        menu_item(ui, self.can_edit_voice(line), lang.tr("menu.effects"), ClipCommand::Inspector(id, Command::Effects), out);
        if self.can_moderate() || mine {
            role_submenu(ui, idle, lang.tr("menu.assignRole"), &roles, out, |role| ClipCommand::Inspector(id, Command::Reassign(role)));
        }
        // Claims, as in the inspector (rooms only).
        if !self.local() {
            let claims = roles.len() + 1 > 1;
            let role = || lang.tf("claim.role", &[("character", &line.character)]);
            let claim = |role: Option<String>, release: bool| ClipCommand::Inspector(id, Command::Claim { role, line: id, release });
            ui.separator();
            if owner.is_none() {
                menu_item(ui, true, lang.tr("claim.line"), claim(None, false), out);
                if claims {
                    menu_item(ui, true, &role(), claim(Some(line.character.clone()), false), out);
                }
            } else if mine && role_owner.is_none() {
                menu_item(ui, true, lang.tr("release.line"), claim(None, true), out);
                if claims {
                    menu_item(ui, true, &role(), claim(Some(line.character.clone()), false), out);
                }
            } else if mine {
                menu_item(ui, true, &lang.tf("release.role", &[("character", &line.character)]), claim(Some(line.character.clone()), true), out);
            } else if let Some(owner) = &owner
                && self.can_moderate()
            {
                let (text, role) = if role_owner.is_some() {
                    (lang.tf("host.releaseRole", &[("owner", owner)]), Some(line.character.clone()))
                } else {
                    (lang.tf("host.releaseLine", &[("owner", owner)]), None)
                };
                menu_item(ui, true, &text, claim(role, true), out);
            }
        }
        ui.separator();
        menu_item(ui, true, lang.tr("menu.copyText"), ClipCommand::Copy(id), out);
        if recorded && mine {
            menu_item(ui, idle, lang.tr("menu.deleteTake"), ClipCommand::Inspector(id, Command::DeleteTake), out);
        }
    }

    fn clip_command(&mut self, command: ClipCommand) {
        let find = |studio: &Self, id: u64| studio.scene.lines.iter().find(|line| line.id == id).cloned();
        match command {
            ClipCommand::Inspector(id, command) => {
                let Some(line) = find(self, id) else { return };
                if matches!(command, inspector::Command::Record) {
                    self.select(id, false);
                }
                self.inspector_command(command, &line);
            }
            ClipCommand::Select(id) => self.reveal_line(id),
            ClipCommand::Copy(id) => {
                if let Some(line) = find(self, id) {
                    self.ctx.copy_text(line.caption);
                    self.overlays.toast(self.prefs.locale.tr("menu.copied"));
                }
            }
            ClipCommand::Retake(id, mark) => {
                let Some(line) = find(self, id) else { return };
                if mark {
                    let action = prompt::PromptAction::RetakeNote(self.draft_scene(), Box::new(line.clone()));
                    let mut prompt = prompt::Prompt::confirm(self.prefs.locale.tr("retake.comment").into(), action);
                    prompt.text = Some(line.retake_comment.clone().unwrap_or_default());
                    prompt.max = 1000;
                    prompt.confirm_key = "menu.retake";
                    self.ask(prompt);
                } else {
                    let mut next = line.clone();
                    next.needs_retake = false;
                    next.retake_comment = None;
                    self.inspector_command(inspector::Command::Update(next), &line);
                }
            }
            ClipCommand::Duplicate(id) => {
                let Some(line) = find(self, id) else { return };
                let length = line.end - line.start;
                let duration = self.duration();
                let start = if line.end + length <= duration { line.end } else { line.start };
                let copy = Line { id: 0, start, end: start + length, claimed_by: None, take: Take::default(), take_history: Vec::new(), needs_retake: false, retake_comment: None, ..line };
                if let Some(created) = self.scene_op(editor::SceneOp::CreateLine(copy)) {
                    self.select(created, false);
                }
            }
            ClipCommand::MoveTo(id, role) => {
                self.scene_op(editor::SceneOp::SetCharacter { ids: vec![id], character: role });
                self.refresh_draft();
                self.tl.follow = true;
            }
        }
    }

    fn draw_clip(&self, painter: &egui::Painter, clip: Rect, line: &Line, number: usize, hovered: bool, ghost: bool) {
        let palette = self.prefs.theme.palette();
        let lang = self.prefs.locale;
        let clip = if hovered && !ghost { clip.translate(Vec2::new(0.0, -2.0)) } else { clip };
        let owner = self.line_owner(line);
        let edit = self.scene.editor_mode == EditorMode::Edit;
        let recorded = line.take.asset.is_some();
        let light = palette.light;
        let (fill, border) = if recorded && line.needs_retake {
            (
                Fill::Vertical(mix(palette.warning, palette.panel, 0.32), mix(palette.warning, palette.panel, 0.20)),
                palette.warning,
            )
        } else if recorded {
            if light {
                (Fill::Vertical(rgb(0xd1fae5), rgb(0xa7f3d0)), rgb(0x10b981))
            } else {
                (Fill::Vertical(rgb(0x0b5a3c), rgb(0x07402b)), rgb(0x10b981))
            }
        } else if !edit && owner.as_deref() == Some(self.prefs.name.as_str()) {
            if light {
                (Fill::Vertical(rgb(0xede9fe), rgb(0xddd6fe)), rgb(0x8b5cf6))
            } else {
                (Fill::Vertical(rgb(0x3a2466), rgb(0x2a1a4a)), rgb(0x8b5cf6))
            }
        } else if !edit && owner.is_some() {
            if light {
                (Fill::Vertical(rgb(0xfef3c7), rgb(0xfde68a)), rgb(0xd97706))
            } else {
                (Fill::Vertical(rgb(0x4a2a0a), rgb(0x351d06)), rgb(0xd97706))
            }
        } else if light {
            (Fill::Vertical(rgb(0xf5f3ff), rgb(0xede9fe)), palette.border_strong)
        } else {
            (Fill::Vertical(rgb(0x262633), rgb(0x1f1f2a)), palette.border_strong)
        };
        let border = if ghost {
            rgb(0x34d399)
        } else if hovered {
            rgb(0x6b6b80)
        } else {
            border
        };
        let radius = CornerRadius::same(8);
        let selected = self.selected.contains(&line.id) && self.selected.len() == 1 || self.draft.as_ref().is_some_and(|draft| draft.id == line.id);
        let multi = self.selected.len() > 1 && self.selected.contains(&line.id);
        let shape_fill = |fill: Fill| -> Shape {
            let mut mesh = egui::epaint::Mesh::default();
            let mut tessellator = egui::epaint::Tessellator::new(
                painter.ctx().pixels_per_point(),
                egui::epaint::TessellationOptions::default(),
                [1, 1],
                Vec::new(),
            );
            tessellator.tessellate_rect(&egui::epaint::RectShape::filled(clip, radius, Color32::WHITE), &mut mesh);
            let (top, bottom) = match fill {
                Fill::Vertical(a, b) => (a, b),
                Fill::Solid(c) => (c, c),
                _ => (palette.raised, palette.raised),
            };
            for vertex in &mut mesh.vertices {
                let t = ((vertex.pos.y - clip.top()) / clip.height().max(1.0)).clamp(0.0, 1.0);
                vertex.color = widgets::lerp_color(top, bottom, t).gamma_multiply(vertex.color.a() as f32 / 255.0);
            }
            Shape::mesh(mesh)
        };
        painter.add(shape_fill(fill));
        // Waveform of the take, or of the reference voice.
        let asset = line.take.asset.as_ref().or(line.reference.as_ref());
        if let Some(asset) = asset
            && let Some(Some(waves::WaveState::Ready(wave))) = Some(self.wave_state(asset))
        {
            let zoom = self.prefs.zoom;
            let (offset, bounds) = if recorded {
                let mut latency = line
                    .take
                    .recorded_by
                    .as_ref()
                    .and_then(|name| self.scene.take_latency.get(name))
                    .copied()
                    .unwrap_or(0.0)
                    / 1000.0;
                let mut raw = line.take.audio_start.unwrap_or(line.start);
                if let Some(drag) = self.tl.take_drag {
                    match drag.latency {
                        Some(ms) if line.take.recorded_by.as_deref() == Some(self.prefs.name.as_str()) => {
                            latency = (ms - drag.delta * 1000.0).clamp(-1000.0, 1000.0) / 1000.0;
                        }
                        None if drag.line == line.id => raw = (drag.start + drag.delta).max(0.0),
                        _ => {}
                    }
                }
                let start = raw - latency;
                let mut bounds = trim_bounds(&line.take, self.take_length(line).unwrap_or(f64::INFINITY));
                if let Some(drag) = self.tl.take_drag.filter(|drag| drag.line == line.id)
                    && let Some(end) = drag.trim
                {
                    let value = drag.trim_value(&line.take);
                    if end { bounds.1 = value } else { bounds.0 = value }
                }
                (start - line.start, bounds)
            } else {
                (0.0, (0.0, f64::INFINITY))
            };
            let active = if recorded { Color32::from_rgba_unmultiplied(52, 211, 153, 140) } else { Color32::from_rgba_unmultiplied(161, 161, 170, 56) };
            let trimmed = Color32::from_rgba_unmultiplied(161, 161, 170, 31);
            let origin = clip.left() + offset as f32 * zoom;
            let area = Rect::from_min_max(Pos2::new(origin, clip.top()), Pos2::new(origin + wave.duration as f32 * zoom, clip.bottom()));
            waves::paint(
                &painter.with_clip_rect(painter.clip_rect().intersect(clip.shrink(1.0))),
                area,
                wave,
                zoom,
                origin,
                |t| if t >= bounds.0 && t <= bounds.1 { active } else { trimmed },
                clip.height() - 6.0,
            );
            // Trim grips at the audible edges of an editable take.
            let trimming = self.tl.take_drag.is_some_and(|drag| drag.line == line.id && drag.trim.is_some());
            if recorded && !edit && !ghost && (hovered || trimming) && self.can_edit_take(line) && clip.width() >= 24.0 {
                for edge in [bounds.0, bounds.1.min(wave.duration)] {
                    let x = (origin + edge as f32 * zoom).clamp(clip.left() + 2.0, clip.right() - 2.0);
                    let grip = Rect::from_center_size(Pos2::new(x, clip.center().y), Vec2::new(4.0, (clip.height() - 10.0).max(8.0)));
                    painter.rect_filled(grip, 2, palette.success);
                }
            }
        }
        painter.rect_stroke(clip, radius, Stroke::new(1.0, border), StrokeKind::Inside);
        if selected {
            painter.rect_stroke(clip.expand(1.0), CornerRadius::same(9), Stroke::new(2.0, if light { palette.accent } else { Color32::WHITE }), StrokeKind::Outside);
        } else if multi {
            dashed_rect(painter, clip.expand(2.0), palette.accent_text);
        }
        if self.recording.as_ref().is_some_and(|recording| recording.line == line.id) || self.live.values().any(|id| *id == line.id) {
            painter.rect_stroke(clip.expand(1.0), CornerRadius::same(9), Stroke::new(2.0, rgba(0xef4444, 0.6)), StrokeKind::Outside);
        }
        let inner = clip.shrink2(Vec2::new(8.0, 4.0));
        if inner.width() < 4.0 {
            return;
        }
        let text_painter = painter.with_clip_rect(painter.clip_rect().intersect(clip.shrink(1.0)));
        let text = if light { palette.text } else { Color32::WHITE };
        let head = text_painter.layout_no_wrap(format!("#{number}"), bold(11.0), text);
        let head_h = head.size().y;
        let head_right = inner.left() + head.size().x;
        text_painter.galley(inner.left_top(), head, text);
        // Owner or live badge on the right of the header row.
        let live = self.recording.as_ref().is_some_and(|recording| recording.line == line.id);
        let other_live = self.live.iter().find(|(name, id)| **id == line.id && **name != self.prefs.name).map(|(name, _)| name.clone());
        let badge = if live {
            Some((format!("🔴 {}", lang.tr("you")), palette.danger))
        } else if let Some(name) = &other_live {
            Some((format!("🔴 {name}"), palette.danger))
        } else {
            owner.as_ref().map(|owner| {
                if *owner == self.prefs.name {
                    (lang.tr("you").to_owned(), palette.accent)
                } else {
                    (owner.clone(), player_color(owner))
                }
            })
        };
        let mut right = inner.right();
        if let Some((label, color)) = badge {
            let galley = text_painter.layout_no_wrap(label, bold(9.0), Color32::WHITE);
            let size = galley.size() + Vec2::new(10.0, 2.0);
            let pill = Rect::from_min_size(
                Pos2::new((inner.right() - size.x).max(head_right + 4.0), inner.top() + (head_h - size.y) / 2.0),
                size,
            );
            text_painter.rect_filled(pill, CornerRadius::same(99), color);
            text_painter.galley(pill.center() - galley.size() / 2.0, galley, Color32::WHITE);
            right = pill.left() - 4.0;
        }
        if recorded && line.needs_retake {
            text_painter.text(
                Pos2::new(right, inner.top() + head_h / 2.0),
                Align2::RIGHT_CENTER,
                "↻",
                FontId::proportional(11.0),
                palette.warning_text,
            );
        }
        if let Some(drag) = self.tl.take_drag {
            let label = match drag.latency {
                Some(ms) if drag.line == line.id => Some((
                    lang.tf("latency.value", &[("ms", &format!("{:+}", (ms - drag.delta * 1000.0).round().clamp(-1000.0, 1000.0) as i64))]),
                    (rgb(0x155e75), rgb(0xcffafe)),
                )),
                None if drag.line == line.id => {
                    let base = line.take.recorded_start.unwrap_or(drag.start);
                    Some((format!("{:+.2}s", drag.start + drag.delta - base), (rgb(0x065f46), rgb(0xd1fae5))))
                }
                _ => None,
            };
            if let Some((label, (fill, color))) = label {
                let galley = text_painter.layout_no_wrap(label, bold(10.0), color);
                let pill = Rect::from_min_size(clip.right_bottom() - galley.size() - Vec2::new(14.0, 7.0), galley.size() + Vec2::new(10.0, 2.0));
                text_painter.rect_filled(pill, CornerRadius::same(4), fill);
                text_painter.galley(pill.min + Vec2::new(5.0, 1.0), galley, color);
            }
            let outline = match drag.latency {
                Some(_) if line.take.recorded_by.as_deref() == Some(self.prefs.name.as_str()) => Some(rgb(0x22d3ee)),
                None if drag.line == line.id => Some(rgb(0x34d399)),
                _ => None,
            };
            if let Some(color) = outline {
                painter.rect_stroke(clip.expand(1.0), CornerRadius::same(9), Stroke::new(2.0, color.gamma_multiply(0.6)), StrokeKind::Outside);
            }
        }
        // The caption, elided with "…"; short (compact) clips keep it on the number's row.
        let caption = if line.caption.is_empty() { lang.tr("lineFallback") } else { line.caption.lines().next().unwrap_or_default() };
        let single = inner.height() < head_h * 2.0 + 2.0;
        let (left, width) = if single {
            (head_right + 6.0, right - head_right - 6.0)
        } else {
            (inner.left(), inner.width())
        };
        if width >= 12.0 {
            let mut job = egui::text::LayoutJob::single_section(
                caption.to_owned(),
                egui::TextFormat::simple(FontId::proportional(11.0), text.gamma_multiply(0.9)),
            );
            job.wrap = egui::text::TextWrapping::truncate_at_width(width);
            let galley = text_painter.layout_job(job);
            let pos = if single {
                Pos2::new(left, inner.top() + (head_h - galley.size().y) / 2.0)
            } else {
                Pos2::new(left, inner.bottom() - galley.size().y)
            };
            text_painter.with_clip_rect(text_painter.clip_rect().intersect(inner)).galley(pos, galley, text.gamma_multiply(0.9));
        }
    }

    fn audio_group(&mut self, ui: &mut Ui, view: Rect, top: f32, body_top: f32, label_w: f32, rows: &[(&str, &str)], actions: &mut Vec<Action>) {
        let palette = self.prefs.theme.palette();
        let lang = self.prefs.locale;
        let clip = Rect::from_min_max(Pos2::new(view.left(), body_top), view.max);
        let header = Rect::from_min_size(Pos2::new(view.left(), top), Vec2::new(view.width(), AUDIO_HEADER));
        if header.intersects(clip) {
            ui.painter().with_clip_rect(clip).rect_filled(header, 0, palette.raised);
            let mut child = ui.new_child(UiBuilder::new().id_salt("audio-header").max_rect(header.shrink2(Vec2::new(8.0, 4.0))).layout(Layout::left_to_right(Align::Center)));
            child.set_clip_rect(header.intersect(clip));
            child.spacing_mut().item_spacing.x = 8.0;
            let open = self.tl.audio_open;
            if child
                .add(CssButton::new(Kind::Icon, format!("{} {}", if open { "▼" } else { "▶" }, lang.tr("studio.audio"))))
                .clicked()
            {
                actions.push(Action::ToggleAudio);
            }
            let modes = vec![lang.tr("studio.projectMix").to_owned(), lang.tr("studio.monitor").to_owned()];
            let personal = self.monitor.is_some();
            if let Some(index) = select(&mut child, "mix-mode", lang.tr("studio.mixMode"), usize::from(personal), &modes, None) {
                actions.push(Action::MixMode(index == 1));
            }
            if child.add(CssButton::new(Kind::Icon, "⟲").hint(lang.tr("studio.monitorReset"))).clicked() {
                actions.push(Action::ResetMonitor);
            }
            let note = if personal {
                "studio.monitorHelp"
            } else if self.can_mix() {
                "studio.projectHelp"
            } else {
                "studio.mixLocked"
            };
            child.add(egui::Label::new(RichText::new(lang.tr(note)).size(11.0).color(palette.secondary)).truncate());
        }
        if !self.tl.audio_open {
            return;
        }
        let sources = Rect::from_min_size(Pos2::new(view.left(), header.bottom()), Vec2::new(view.width(), AUDIO_SOURCES));
        if sources.intersects(clip) {
            ui.painter().with_clip_rect(clip).rect_filled(sources, 0, palette.raised);
            let mut child = ui.new_child(UiBuilder::new().id_salt("audio-sources").max_rect(sources.shrink2(Vec2::new(8.0, 4.0))).layout(Layout::left_to_right(Align::Center)));
            child.set_clip_rect(sources.intersect(clip));
            child.spacing_mut().item_spacing.x = 6.0;
            let can = !self.guest() && self.can_mix();
            // Video audio tracks heard as the original and the background (host only).
            let tracks = &self.scene.media.audio_tracks;
            if tracks.len() >= 2 {
                let host = self.local() || self.session.host().is_some();
                let mut options = vec![lang.tr("tracks.none").to_owned()];
                options.extend(tracks.iter().map(|track| {
                    let name = if track.label.is_empty() { lang.language_name(&track.language) } else { track.label.clone() };
                    lang.tf("tracks.label", &[("n", &(track.index + 1)), ("name", &if name.is_empty() { "?".to_owned() } else { name })])
                }));
                let (original, backing) = (self.scene.media.original_track, self.scene.media.backing_track);
                let external = self.scene.media.original.is_some();
                for (key, value, id) in [("tracks.original", original, "original-track"), ("tracks.backing", backing, "backing-track")] {
                    child.label(RichText::new(lang.tr(key)).size(11.0).color(palette.text));
                    let enabled = host && !(id == "original-track" && external);
                    let chosen = child.add_enabled_ui(enabled, |ui| select(ui, id, lang.tr(key), (value + 1).max(0) as usize, &options, Some(150.0))).inner;
                    if let Some(index) = chosen {
                        let next = index as i32 - 1;
                        actions.push(if id == "original-track" { Action::AudioTracks(next, backing) } else { Action::AudioTracks(original, next) });
                    }
                }
                if !host {
                    child.label(RichText::new(lang.tr("tracks.onlyHost")).size(11.0).color(palette.secondary));
                }
                child.add_space(6.0);
            }
            if let Some(name) = self.scene.media.backing.as_ref().map(|asset| {
                self.scene.audio_metadata.get("backing").map(|meta| meta.name.clone()).unwrap_or_else(|| asset.rsplit('/').next().unwrap_or(asset).to_owned())
            }) {
                child.label(RichText::new(lang.tf("backing.current", &[("name", &name)])).size(11.0).color(palette.secondary));
                child.add_enabled_ui(can, |ui| {
                    if ui.add(CssButton::new(Kind::Outline, lang.tr("backing.replace")).padding(8.0, 3.0).size(11.0)).clicked() {
                        actions.push(Action::ImportBacking);
                    }
                    if ui.add(CssButton::new(Kind::Outline, lang.tr("backing.remove")).padding(8.0, 3.0).size(11.0)).clicked() {
                        actions.push(Action::RemoveBacking);
                    }
                });
            } else {
                child.label(RichText::new(lang.tr("backing.noFile")).size(11.0).color(palette.secondary));
                child.add_enabled_ui(can, |ui| {
                    if ui.add(CssButton::new(Kind::Outline, lang.tr("backing.add")).padding(8.0, 3.0).size(11.0)).clicked() {
                        actions.push(Action::ImportBacking);
                    }
                });
            }
        }
        let personal = self.monitor.is_some();
        let mut mix = self.monitor.clone().unwrap_or_else(|| self.with_newest(|scene| scene.mix.clone()));
        let mut commit = false;
        let mut y = sources.bottom();
        for (channel, name) in rows {
            let label = Rect::from_min_size(Pos2::new(view.left(), y), Vec2::new(label_w, AUDIO_ROW));
            y += AUDIO_ROW;
            if !label.intersects(clip) {
                continue;
            }
            ui.painter().with_clip_rect(clip).rect_filled(label, 0, palette.raised);
            ui.painter().with_clip_rect(clip).vline(label.right() - 0.5, label.y_range(), Stroke::new(1.0, palette.border_strong));
            ui.painter().with_clip_rect(clip).hline(label.x_range(), label.bottom() - 0.5, Stroke::new(1.0, palette.border));
            let mut child = ui.new_child(UiBuilder::new().id_salt(("audio-row", *channel)).max_rect(label.shrink2(Vec2::new(8.0, 6.0))).layout(Layout::top_down(Align::Min)));
            child.set_clip_rect(label.intersect(clip));
            child.spacing_mut().item_spacing.y = 5.0;
            let channel_mix = match *channel {
                "original" => &mut mix.original,
                "backing" => &mut mix.backing,
                _ => &mut mix.dub,
            };
            child.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 4.0;
                let width = (ui.available_width() - 64.0).max(20.0);
                widgets::label_in(ui, [width, 18.0], egui::Label::new(RichText::new(lang.tr(name)).font(bold(12.0)).color(palette.text)).truncate());
                for (field, letter, key) in [(0, "M", "studio.mute"), (1, "S", "studio.solo")] {
                    let value = if field == 0 { channel_mix.muted } else { channel_mix.solo };
                    let mut button = CssButton::new(Kind::Icon, letter).font(bold(12.0)).padding(0.0, 3.0).min_size(Vec2::new(28.0, 0.0)).selected(value).hint(lang.tr(key));
                    if value {
                        button = button.fill(Fill::Solid(palette.accent)).color(Color32::WHITE);
                    }
                    if ui.add(button).clicked() {
                        if field == 0 {
                            channel_mix.muted = !value;
                        } else {
                            channel_mix.solo = !value;
                        }
                        commit = true;
                    }
                }
            });
            child.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 4.0;
                let draft = self.mix_draft.as_ref().filter(|(of, changed, _)| *of == personal && changed == channel).map(|(.., volume)| *volume);
                let mut volume = f64::from(draft.unwrap_or(channel_mix.volume));
                let width = (ui.available_width() - 40.0).max(30.0);
                let response = widgets::range(ui, &mut volume, 0.0..=1.5, width, &format!("{} volume", lang.tr(name)));
                if response.double_clicked() {
                    volume = 1.0;
                }
                if response.changed() || response.double_clicked() {
                    self.mix_draft = Some((personal, (*channel).to_owned(), volume as f32));
                }
                if !widgets::held(ui, &response)
                    && let Some((_, _, volume)) = self.mix_draft.take_if(|(of, changed, _)| *of == personal && changed == channel)
                {
                    channel_mix.volume = volume;
                    commit = true;
                }
                ui.label(RichText::new(format!("{}%", (volume * 100.0).round())).size(11.0).color(palette.text));
            });
            if *channel != "dub" {
                child.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 4.0;
                    ui.label(RichText::new(lang.tr("studio.offset")).size(11.0).color(palette.text));
                    let enabled = self.can_mix() && !personal;
                    let offset = ui.add_enabled_ui(enabled, |ui| {
                        widgets::number(ui, ("channel-offset", *channel), channel_mix.offset, |field| field.speed(0.01).range(-43_200.0..=43_200.0).max_decimals(3))
                    });
                    if let Some(offset) = offset.inner {
                        channel_mix.offset = offset;
                        commit = true;
                    }
                    ui.label(RichText::new("s").size(11.0).color(palette.text));
                });
            }
        }
        if commit {
            let personal = personal || !self.can_mix();
            actions.push(Action::Mix(Box::new(mix), personal));
        }
    }

    fn audio_lane(&mut self, painter: &egui::Painter, lane: Rect, channel: &str, origin: f32, zoom: f32) {
        let palette = self.prefs.theme.palette();
        let lang = self.prefs.locale;
        let mix = self.monitor.clone().unwrap_or_else(|| self.scene.mix.clone());
        let caption_pos = Pos2::new(lane.left().max(origin) + 10.0, lane.bottom() - 18.0);
        if channel == "dub" {
            let numbers = self.line_numbers();
            for line in self.scene.lines.iter().filter(|line| line.take.asset.is_some()) {
                let start = line.take.audio_start.unwrap_or(line.start)
                    + if line.take.trim_enabled { line.take.trim_start.unwrap_or(0.0) } else { 0.0 };
                let length = if line.take.trim_enabled && line.take.trim_end.is_some() {
                    line.take.trim_end.unwrap_or(0.0) - line.take.trim_start.unwrap_or(0.0)
                } else {
                    (line.end - line.start).max(0.1)
                };
                let left = origin + start as f32 * zoom;
                let width = (length as f32 * zoom).max(2.0);
                let block = Rect::from_min_size(Pos2::new(left, lane.top() + 35.0), Vec2::new(width, 18.0));
                if !block.intersects(painter.clip_rect()) {
                    continue;
                }
                painter.rect_filled(block, 4, palette.success.gamma_multiply(0.25));
                painter.rect_filled(Rect::from_min_size(block.min, Vec2::new(width.min(3.0), 18.0)), 0, palette.success);
                if width > 35.0 {
                    painter.with_clip_rect(block.intersect(painter.clip_rect())).text(
                        block.left_center() + Vec2::new(6.0, 1.0),
                        Align2::LEFT_CENTER,
                        format!("#{}", numbers.get(&line.id).copied().unwrap_or(0)),
                        FontId::proportional(10.0),
                        palette.success,
                    );
                }
            }
            painter.text(caption_pos, Align2::LEFT_TOP, lang.tr("studio.coverage"), FontId::proportional(11.0), palette.secondary);
            return;
        }
        // `sourceCaption`: video audio, a video track or a separate file.
        let tracks = &self.scene.media.audio_tracks;
        let caption = |asset: &str, channel: &str| -> String {
            if let Some(track) = tracks.iter().find(|track| track.asset == asset) {
                let name = if track.label.is_empty() { lang.language_name(&track.language) } else { track.label.clone() };
                let detail = lang.tf("tracks.label", &[("n", &(track.index + 1)), ("name", &if name.is_empty() { "?".to_owned() } else { name })]);
                return if tracks.len() > 1 { format!("{} · {detail}", lang.tr("studio.videoAudio")) } else { lang.tr("studio.videoAudio").to_owned() };
            }
            if channel == "original" && self.scene.media.original.is_none() {
                return lang.tr("studio.videoAudio").to_owned();
            }
            self.scene.audio_metadata.get(channel).map(|meta| meta.name.clone()).unwrap_or_else(|| lang.tr("studio.separateAudio").to_owned())
        };
        let (asset, offset) = if channel == "backing" {
            (self.scene.backing_audio().map(str::to_owned), mix.backing.offset)
        } else {
            (self.scene.original_audio().map(str::to_owned), mix.original.offset)
        };
        let caption = asset.as_deref().map(|asset| caption(asset, channel)).unwrap_or_default();
        let Some(asset) = asset else {
            painter.text(Pos2::new(lane.left().max(origin) + 10.0, lane.top() + 25.0), Align2::LEFT_TOP, lang.tr("studio.noSource"), FontId::proportional(11.0), palette.secondary);
            return;
        };
        match self.wave(&asset) {
            Some(wave) => {
                let start = origin + offset as f32 * zoom;
                let area = Rect::from_min_max(Pos2::new(start, lane.top() + 8.0), Pos2::new(start + wave.duration as f32 * zoom, lane.top() + 80.0));
                waves::paint_source(painter, area, &wave, zoom, start, palette.accent, 72.0);
            }
            None => {
                let failed = matches!(self.wave_state(&asset), Some(waves::WaveState::Failed));
                painter.text(
                    Pos2::new(lane.left().max(origin) + 10.0, lane.top() + 25.0),
                    Align2::LEFT_TOP,
                    lang.tr(if failed { "studio.noWave" } else { "studio.waveLoading" }),
                    FontId::proportional(11.0),
                    palette.secondary,
                );
            }
        }
        painter.text(caption_pos, Align2::LEFT_TOP, caption, FontId::proportional(11.0), palette.secondary);
    }
}


impl Studio {
    /// The ruler over the tracks, with the corner title; clicks seek and drags select a
    /// range (outside Edit mode).
    #[allow(clippy::too_many_arguments)]
    fn ruler(&mut self, ui: &mut Ui, painter: &egui::Painter, view: Rect, label_w: f32, origin: f32, seconds: f64, duration: f64, edit: bool, title: &str, actions: &mut Vec<Action>) {
        let palette = self.prefs.theme.palette();
        let zoom = self.prefs.zoom;
        let x = |time: f64| origin + time as f32 * zoom;
        let time_at = |px: f32| f64::from((px - origin) / zoom).clamp(0.0, duration.max(0.0));
        let ruler = Rect::from_min_size(view.min, Vec2::new(view.width(), RULER));
        painter.rect_filled(ruler, 0, palette.raised);
        painter.hline(ruler.x_range(), ruler.bottom() - 0.5, Stroke::new(1.0, palette.border));
        let ticks = Rect::from_min_max(Pos2::new(view.left() + label_w, ruler.top()), ruler.max);
        let step = [1.0, 2.0, 5.0, 10.0, 15.0, 30.0, 60.0]
            .into_iter()
            .find(|step| step * f64::from(zoom) >= 70.0)
            .unwrap_or(120.0)
            .max((seconds / 1500.0).ceil());
        let tick_painter = painter.with_clip_rect(ticks);
        let first = (f64::from((ticks.left() - origin) / zoom) / step).floor().max(0.0) as u64;
        let last = (f64::from((ticks.right() - origin) / zoom) / step).ceil() as u64;
        for mark in first..=last {
            let at = mark as f64 * step;
            if at > seconds + TAIL {
                break;
            }
            let px = x(at);
            tick_painter.vline(px, ticks.y_range(), Stroke::new(1.0, palette.border_strong));
            let total = at as u64;
            tick_painter.text(
                Pos2::new(px + 4.0, ticks.center().y),
                Align2::LEFT_CENTER,
                format!("{}:{:02}", total / 60, total % 60),
                FontId::proportional(10.0),
                palette.secondary,
            );
        }
        if let Some((from, to)) = self.transport.range
            && !edit
        {
            let band = Rect::from_min_max(Pos2::new(x(from), ticks.top()), Pos2::new(x(to), ticks.bottom()));
            tick_painter.rect(band, 0, palette.accent_soft, Stroke::new(2.0, palette.accent), StrokeKind::Inside);
        }
        let corner = Rect::from_min_size(ruler.min, Vec2::new(label_w, RULER));
        painter.rect_filled(corner, 0, palette.raised);
        painter.vline(corner.right() - 0.5, corner.y_range(), Stroke::new(1.0, palette.border_strong));
        painter.with_clip_rect(corner).text(
            corner.left_center() + Vec2::new(12.0, 0.0),
            Align2::LEFT_CENTER,
            title.to_uppercase(),
            bold(10.0),
            palette.muted,
        );
        let ruler_input = ui.interact(ticks, ui.scope_id().with("tl-ruler"), Sense::click_and_drag());
        if self.can_transport() {
            if !edit {
                self.range_input(&ruler_input, time_at, duration, actions);
            } else if (ruler_input.clicked() || ruler_input.dragged_by(egui::PointerButton::Primary)
                || ruler_input.drag_stopped_by(egui::PointerButton::Primary))
                && let Some(pointer) = ruler_input.interact_pointer_pos()
            {
                actions.push(Action::Range(None));
                actions.push(Action::Seek(time_at(pointer.x)));
            }
        }
    }

    /// The last pointer move and release may arrive together. Use the final
    /// position for both the selection and playback, even on a two-frame drag.
    fn range_input(&mut self, response: &egui::Response, time_at: impl Fn(f32) -> f64, duration: f64, actions: &mut Vec<Action>) {
        let primary = egui::PointerButton::Primary;
        if response.ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
            if self.tl.selecting.take().is_some() {
                actions.push(Action::Range(None));
            }
            return;
        }
        if response.double_clicked() {
            actions.push(Action::Range(Some((0.0, duration))));
            actions.push(Action::Seek(0.0));
        } else if response.clicked() && let Some(pos) = response.interact_pointer_pos() {
            actions.push(Action::Range(None));
            actions.push(Action::Seek(time_at(pos.x)));
        } else if response.dragged_by(primary) || response.drag_stopped_by(primary) {
            if response.drag_started_by(primary) {
                self.tl.selecting = response.ctx.input(|i| i.pointer.press_origin().map(|pos| time_at(pos.x)));
            }
            let Some(anchor) = self.tl.selecting else { return };
            let released = response.drag_stopped();
            if released {
                self.tl.selecting = None;
            }
            let Some(pos) = response.interact_pointer_pos().or_else(|| response.ctx.input(|i| i.pointer.interact_pos())) else { return };
            let end = time_at(pos.x);
            let range = ((end - anchor).abs() > 0.01).then_some((anchor.min(end), anchor.max(end)));
            actions.push(Action::Range(range));
            if released {
                actions.push(Action::Seek(range.map_or(anchor, |(start, _)| start)));
            }
        }
    }

    /// The handle that resizes the role (track label) column.
    fn column_handle(&mut self, ui: &mut Ui, painter: &egui::Painter, view: Rect, container: Rect, label_w: f32) {
        let palette = self.prefs.theme.palette();
        let handle = Rect::from_min_max(Pos2::new(view.left() + label_w - 6.0, view.top()), Pos2::new(view.left() + label_w, view.bottom()));
        let resize = ui
            .interact(handle, ui.scope_id().with("role-column"), Sense::click_and_drag())
            .on_hover_and_drag_cursor(CursorIcon::ResizeColumn);
        if resize.hovered() || resize.dragged() {
            painter.rect_filled(handle, 0, palette.accent_soft);
            painter.vline(handle.right() - 1.0, handle.y_range(), Stroke::new(2.0, palette.accent));
        }
        if resize.double_clicked() {
            self.prefs.layout.reset_role_column();
            let _ = self.save_prefs();
        } else if resize.dragged() {
            let dx = ui.input(|i| i.pointer.delta().x);
            self.prefs.layout.resize_role_column(container.width(), dx);
        }
        if resize.drag_stopped() {
            let _ = self.save_prefs();
        }

    }
}

/// One context-menu entry that closes the menu and reports its command.
fn menu_item(ui: &mut Ui, enabled: bool, text: &str, command: ClipCommand, out: &mut Option<ClipCommand>) {
    if ui.add_enabled(enabled, egui::Button::new(text)).clicked() {
        *out = Some(command);
        ui.close();
    }
}

/// A submenu listing the other roles of the scene.
fn role_submenu(ui: &mut Ui, enabled: bool, text: &str, roles: &[String], out: &mut Option<ClipCommand>, command: impl Fn(String) -> ClipCommand) {
    if roles.is_empty() {
        return;
    }
    ui.add_enabled_ui(enabled, |ui| {
        ui.menu_button(text, |ui| {
            for role in roles {
                if ui.button(role).clicked() {
                    *out = Some(command(role.clone()));
                    ui.close();
                }
            }
        });
    });
}

fn mix(a: Color32, b: Color32, amount: f32) -> Color32 {
    widgets::lerp_color(b, a, amount)
}

fn role_badge(ui: &mut Ui, text: &str, fill: Color32, color: Color32, stroke: Color32) {
    egui::Frame::new()
        .fill(fill)
        .stroke(Stroke::new(1.0, stroke))
        .corner_radius(99)
        .inner_margin(egui::Margin::symmetric(7, 2))
        .show(ui, |ui| ui.label(RichText::new(text).font(bold(10.0)).color(color)));
}

/// The sliders icon of the role effects button (`.track-fx`).
fn sliders_icon(ui: &Ui, rect: Rect, response: &egui::Response, palette: &Palette) {
    let painter = ui.painter();
    painter.rect(
        rect,
        CornerRadius::same(6),
        palette.control,
        Stroke::new(1.0, if response.hovered() { palette.border_strong } else { palette.border }),
        StrokeKind::Inside,
    );
    let scale = 16.0 / 24.0;
    let origin = rect.center() - Vec2::splat(8.0);
    let p = |x: f32, y: f32| origin + Vec2::new(x, y) * scale;
    let stroke = Stroke::new(1.5, palette.text);
    painter.line_segment([p(4.0, 7.0), p(20.0, 7.0)], stroke);
    painter.line_segment([p(4.0, 17.0), p(20.0, 17.0)], stroke);
    painter.line_segment([p(9.0, 4.0), p(9.0, 10.0)], stroke);
    painter.line_segment([p(15.0, 14.0), p(15.0, 20.0)], stroke);
}

fn dashed_rect(painter: &egui::Painter, rect: Rect, color: Color32) {
    let stroke = Stroke::new(1.0, color);
    let corners = [rect.left_top(), rect.right_top(), rect.right_bottom(), rect.left_bottom(), rect.left_top()];
    for pair in corners.windows(2) {
        painter.add(Shape::dashed_line(&[pair[0], pair[1]], stroke, 4.0, 3.0));
    }
}

/// `repeating-linear-gradient(135deg, #8881 0 6px, #0002 6px 12px)` beyond the video end.
fn hatch(painter: &egui::Painter, rect: Rect) {
    // Long clips can span millions of pixels. Preserve the phase of the stripes
    // when panning, but build only the ones intersecting the viewport.
    let visible = painter.clip_rect().intersect(rect);
    if !visible.is_positive() {
        return;
    }
    let delta = visible.min - rect.min;
    let mut offset = -(delta.x + delta.y).rem_euclid(12.0);
    let rect = visible;
    painter.rect_filled(rect, 0, Color32::from_black_alpha(20));
    let stripe = Stroke::new(4.0, Color32::from_rgba_unmultiplied(136, 136, 136, 14));
    let span = rect.width() + rect.height();
    let clipped = painter.with_clip_rect(rect);
    while offset < span + 3.0 {
        clipped.line_segment(
            [Pos2::new(rect.left() + offset, rect.top()), Pos2::new(rect.left() + offset - rect.height(), rect.bottom())],
            stripe,
        );
        offset += 12.0;
    }
}

/// Thin native-looking scrollbar; returns the new scroll offset.
fn scrollbar(ui: &mut Ui, id: &str, track: Rect, offset: f32, content: f32, viewport: f32, vertical: bool) -> f32 {
    let palette = Palette::of(ui.ctx());
    ui.painter().rect_filled(track, 0, palette.panel);
    let length = if vertical { track.height() } else { track.width() };
    if content <= viewport + 0.5 || length < 20.0 {
        return 0.0;
    }
    let thumb_len = (length * viewport / content).max(24.0);
    let range = content - viewport;
    let position = (offset / range).clamp(0.0, 1.0) * (length - thumb_len);
    let thumb = if vertical {
        Rect::from_min_size(Pos2::new(track.left(), track.top() + position), Vec2::new(track.width(), thumb_len))
    } else {
        Rect::from_min_size(Pos2::new(track.left() + position, track.top()), Vec2::new(thumb_len, track.height()))
    };
    let response = ui.interact(track, ui.scope_id().with(id), Sense::click_and_drag());
    let mut next = offset;
    if response.dragged() {
        let delta = ui.input(|i| i.pointer.delta());
        let moved = if vertical { delta.y } else { delta.x };
        next = offset + moved / (length - thumb_len).max(1.0) * range;
    } else if response.clicked()
        && let Some(pointer) = response.interact_pointer_pos()
    {
        let at = if vertical { pointer.y - track.top() } else { pointer.x - track.left() };
        next = (at - thumb_len / 2.0) / (length - thumb_len).max(1.0) * range;
    }
    let hovered = response.hovered() || response.dragged();
    ui.painter().rect_filled(
        thumb.shrink(2.0),
        CornerRadius::same(10),
        if hovered { rgb(0x3c3c4e) } else { rgb(0x2c2c3a) },
    );
    next.clamp(0.0, range)
}

impl Studio {
    fn apply_timeline_drag(&mut self, mut drag: Drag) {
        // A guest's quick moves add up before the host has answered the first.
        for original in &mut drag.original {
            if self.scene.lines.contains(original)
                && let Some(newest) = self.newest_line(original.id)
            {
                *original = newest;
            }
        }
        let candidates: Vec<_> = drag
            .original
            .iter()
            .filter_map(|original| {
                let edited =
                    drag.replacement(original, self.duration(), self.scene.protect_timings);
                (&edited != original).then_some((original, edited))
            })
            .collect();
        if candidates.is_empty() {
            return;
        }
        if let Err(error) = self.submit_editor_lines(&candidates) {
            self.failure(error);
            return;
        }
        self.select(drag.primary, false);
        self.selected = drag.original.iter().map(|line| line.id).collect();
    }

    /// Alt+↑/↓: every selected line moves to the track just above or below its own
    /// (`DublineTimeline.roles`), as one edit. Should any of them have no such track,
    /// nothing moves and the boundary is explained.
    pub(super) fn shift_tracks(&mut self, direction: isize) {
        let Some(primary) = self.draft.as_ref().map(|line| line.id) else {
            return;
        };
        let original: Vec<Line> = self.newest_scene().lines.iter().filter(|line| self.selected.contains(&line.id)).cloned().collect();
        let Some(targets) = track_shift(&original, &self.scene.roles, direction) else {
            self.overlays.toast(self.prefs.locale.tr("timeline.trackBoundary"));
            return;
        };
        let candidates: Vec<(&Line, Line)> = original
            .iter()
            .map(|line| {
                let mut edited = line.clone();
                edited.character = targets[&line.id].clone();
                edited.claimed_by = None;
                (line, edited)
            })
            .collect();
        if let Err(error) = self.submit_editor_lines(&candidates) {
            self.failure(error);
            return;
        }
        self.select(primary, false);
        self.selected = original.iter().map(|line| line.id).collect();
    }

    pub(super) fn nudge_selection(&mut self, offset: f64, hovered_role: Option<String>) {
        let Some(primary) = self.draft.as_ref().map(|line| line.id) else {
            return;
        };
        let original = self
            .scene
            .lines
            .iter()
            .filter(|line| self.selected.contains(&line.id))
            .cloned()
            .collect();
        self.apply_timeline_drag(Drag {
            original,
            primary,
            edge: Edge::Move,
            pointer: Pos2::ZERO,
            hovered_role,
            offset,
            released: false,
            locked: false,
        });
    }
}

/// The track each line lands on when it moves `delta` tracks from its own, in the order
/// of `tracks`; `None` when one of them would leave the list (or has no known track).
pub(super) fn track_shift(lines: &[Line], tracks: &[String], delta: isize) -> Option<BTreeMap<u64, String>> {
    lines
        .iter()
        .map(|line| {
            let index = tracks.iter().position(|track| *track == line.character)?;
            let target = tracks.get(index.checked_add_signed(delta)?)?;
            Some((line.id, target.clone()))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hatching_a_long_clip_only_submits_visible_stripes() {
        let ctx = Context::default();
        let mut frame = ctx.run_ui(egui::RawInput::default(), |ui| {
            let viewport = Rect::from_min_size(Pos2::ZERO, Vec2::new(360.0, 80.0));
            let clip = Rect::from_min_max(Pos2::new(-60_000.0, 0.0), Pos2::new(60_000.0, 80.0));
            hatch(&ui.painter_at(viewport), clip);
        });
        frame.textures_delta.clear();
        let count = frame.shapes.iter().filter(|item| matches!(item.shape, Shape::LineSegment { .. })).count();
        assert!((35..=40).contains(&count), "{count} stripes");
    }

    #[test]
    fn each_line_moves_relative_to_its_own_track() {
        let tracks: Vec<String> = ["A", "B", "C"].map(String::from).into();
        let line = |id: u64, character: &str| Line { id, character: character.into(), ..Line::default() };
        let group = [line(1, "A"), line(2, "B")];
        let moved = |delta| track_shift(&group, &tracks, delta).map(|map| map.into_iter().collect::<Vec<_>>());
        assert_eq!(moved(1), Some(vec![(1, "B".into()), (2, "C".into())]));
        assert_eq!(moved(-1), None, "The first track has nothing above");
        assert_eq!(track_shift(&[line(1, "B"), line(2, "C")], &tracks, 1), None, "The last has nothing below");
        assert_eq!(track_shift(&[line(1, "Gone")], &tracks, 1), None);
        assert_eq!(track_shift(&[], &tracks, 1), Some(BTreeMap::new()));
    }

    #[test]
    fn overlapping_subtitles_have_distinct_lanes() {
        let mut scene = Scene::new("Scene".into());
        scene.roles.push("A".into());
        for (id, start, end) in [(1, 0., 2.), (2, 1., 3.), (3, 2., 4.)] {
            scene.lines.push(Line {
                id,
                start,
                end,
                character: "A".into(),
                ..Default::default()
            });
        }
        let lines: Vec<&Line> = scene.lines.iter().collect();
        let lanes = lanes(&lines);
        assert_eq!(lanes.into_iter().collect::<Vec<_>>(), [(1, 0), (2, 1), (3, 0)]);
    }

    #[test]
    fn lane_geometry_matches_the_original() {
        assert_eq!(lane_geometry(1, None, LANE_DEFAULT), (80.0, 68.0, 80.0));
        assert_eq!(lane_geometry(2, None, LANE_DEFAULT).0, 114.0);
        assert_eq!(lane_geometry(1, Some(900.0), LANE_DEFAULT).0, 600.0);
        // Compact lanes: one lane is the lane plus its padding.
        assert_eq!(lane_geometry(1, None, LANE_COMPACT), (36.0, 28.0, 36.0));
        assert_eq!(lane_geometry(2, None, LANE_COMPACT).0, 68.0);
    }

    #[test]
    fn a_move_up_or_down_keeps_its_time_until_pulled_sideways() {
        let mut drag = Drag { original: Vec::new(), primary: 1, edge: Edge::Move, pointer: Pos2::ZERO, hovered_role: None, offset: 0.0, released: false, locked: false };
        // A small wobble sideways while going to another role keeps the time.
        assert!(drag.axis_locked(3.0, 20.0));
        // Pulled clearly sideways, the time follows the pointer, also back near 10 points.
        assert!(!drag.axis_locked(40.0, 20.0));
        assert!(!drag.axis_locked(10.0, 20.0));
        // Back near where it started, the time locks again.
        assert!(drag.axis_locked(4.0, 20.0));
        // A move along the same role follows the pointer from the first point.
        assert!(!drag.axis_locked(5.0, 2.0));
        // Resizing an edge never locks.
        let mut edge = Drag { edge: Edge::End, ..drag };
        assert!(!edge.axis_locked(2.0, 30.0));
    }

    #[test]
    fn trim_drags_snap_to_10_ms_and_stay_inside_the_take() {
        let take = Take { trim_start: Some(0.5), trim_end: Some(2.3), trim_enabled: true, ..Take::default() };
        let near = |a: f64, b: f64| (a - b).abs() < 1e-9;
        let mut end = TakeDrag { line: 1, origin: 0.0, start: 2.3, latency: None, delta: -0.437, trim: Some(true), length: 3.0 };
        assert!(near(end.trim_value(&take), 1.86));
        end.delta = -5.0;
        assert!(near(end.trim_value(&take), 0.55));
        end.delta = 5.0;
        assert!(near(end.trim_value(&take), 3.0));
        let start = TakeDrag { start: 0.5, delta: -1.0, trim: Some(false), ..end };
        assert!(near(start.trim_value(&take), 0.0));
        let start = TakeDrag { start: 0.5, delta: 4.0, trim: Some(false), ..end };
        assert!(near(start.trim_value(&take), 2.25));
    }

    #[test]
    fn a_disabled_trim_keeps_the_whole_take() {
        let take = Take { trim_start: Some(0.5), trim_end: Some(2.3), trim_enabled: false, ..Take::default() };
        assert_eq!(trim_bounds(&take, 3.0), (0.0, 3.0));
        let take = Take { trim_enabled: true, ..take };
        assert_eq!(trim_bounds(&take, 2.0), (0.5, 2.0));
    }

    #[test]
    fn undo_names_the_kind_of_edit() {
        let mut scene = Scene::new("Scene".into());
        scene.lines.push(Line { id: 1, start: 1.0, end: 2.0, character: "A".into(), caption: "Hi".into(), ..Default::default() });
        let mut moved = scene.clone();
        moved.lines[0].start = 1.5;
        assert_eq!(change_kind(&scene, &moved), "undo.kind.timing");
        let mut renamed = scene.clone();
        renamed.lines[0].caption = "Hello".into();
        assert_eq!(change_kind(&scene, &renamed), "undo.kind.caption");
        let mut trimmed = scene.clone();
        trimmed.lines[0].take.trim_enabled = false;
        assert_eq!(change_kind(&scene, &trimmed), "undo.kind.takeSettings");
        let mut removed = scene.clone();
        removed.lines.clear();
        assert_eq!(change_kind(&scene, &removed), "undo.kind.lines");
        let mut mixed = scene.clone();
        mixed.mix.dub.volume = 0.5;
        assert_eq!(change_kind(&scene, &mixed), "undo.kind.mix");
    }

    #[test]
    fn numbers_follow_start_time() {
        let lines = [(1, 5.0), (2, 1.0), (3, 3.0)]
            .map(|(id, start)| Line { id, start, end: start + 1.0, ..Default::default() });
        let numbers = numbers(&lines);
        assert_eq!((numbers[&2], numbers[&3], numbers[&1]), (1, 2, 3));
    }

    #[test]
    fn multi_clip_move_respects_both_boundaries() {
        let a = Line {
            id: 1,
            start: 2.,
            end: 3.,
            character: "A".into(),
            ..Default::default()
        };
        let b = Line {
            id: 2,
            start: 5.,
            end: 7.,
            character: "A".into(),
            ..Default::default()
        };
        let drag = Drag {
            original: vec![a.clone(), b.clone()],
            primary: 1,
            edge: Edge::Move,
            pointer: Pos2::ZERO,
            hovered_role: Some("B".into()),
            offset: 5.,
            released: false,
            locked: false,
        };
        let left = drag.replacement(&a, 8., false);
        let right = drag.replacement(&b, 8., false);
        assert_eq!((left.start, right.end), (3., 8.));
        assert_eq!(left.character, "B");
        assert_eq!(drag.replacement(&a, 8., true).start, 2.);
    }

    #[test]
    fn resize_handles_stay_inside_the_media_and_keep_a_minimum_length() {
        let line = Line { id: 1, start: 1.0, end: 2.0, character: "A".into(), ..Default::default() };
        let resize = |edge: Edge, offset: f64, locked: bool, line: &Line| {
            let drag = Drag { original: vec![line.clone()], primary: 1, edge, pointer: Pos2::ZERO, hovered_role: None, offset, released: false, locked: false };
            let edited = drag.replacement(line, 8.0, locked);
            (edited.start, edited.end)
        };
        assert_eq!(resize(Edge::Start, -50.0, false, &line), (0.0, 2.0));
        assert_eq!(resize(Edge::End, 50.0, false, &line), (1.0, 8.0));
        assert_eq!(resize(Edge::Start, 50.0, false, &line), (1.9, 2.0));
        assert_eq!(resize(Edge::End, -50.0, false, &line), (1.0, 1.1));
        assert_eq!(resize(Edge::Start, -0.5, true, &line), (1.0, 2.0), "Protected timings do not move");
        // A cue shorter than the minimum keeps its own length; one past the media end is not cut.
        let short = Line { start: 3.0, end: 3.05, ..line.clone() };
        assert_eq!(resize(Edge::End, -1.0, false, &short), (3.0, 3.05));
        let late = Line { start: 7.5, end: 9.0, ..line.clone() };
        assert_eq!(resize(Edge::End, 1.0, false, &late), (7.5, 9.0));
        // A move never resizes, and a group stops where its first or last line meets an edge.
        let pair = vec![line.clone(), Line { id: 2, start: 4.0, end: 6.0, ..line.clone() }];
        for (offset, expected) in [(-50.0, -1.0), (50.0, 2.0), (0.25, 0.25)] {
            let drag = Drag { original: pair.clone(), primary: 1, edge: Edge::Move, pointer: Pos2::ZERO, hovered_role: None, offset, released: false, locked: false };
            let moved: Vec<(f64, f64)> = pair.iter().map(|line| drag.replacement(line, 8.0, false)).map(|line| (line.start, line.end)).collect();
            assert_eq!(moved, [(1.0 + expected, 2.0 + expected), (4.0 + expected, 6.0 + expected)], "offset {offset}");
        }
    }
}

#[cfg(test)]
mod tool_tests;
