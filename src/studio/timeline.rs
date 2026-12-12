use super::layout::{bold, semibold};
use super::panels::player_color;
use super::widgets::{CssButton, Fill, Kind, paint_fill, progress, rgb, rgba, select};
use super::*;
use egui::{Align, Align2, CornerRadius, CursorIcon, Layout, Shape, StrokeKind, UiBuilder};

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
    selecting: Option<f64>,
    pub(super) take_drag: Option<TakeDrag>,
    pub follow: bool,
}

/// Dragging a recorded take in Dub mode; Shift moves all of your takes (microphone delay).
#[derive(Clone, Copy)]
pub(super) struct TakeDrag {
    line: u64,
    origin: f32,
    start: f64,
    latency: Option<f64>,
    delta: f64,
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

/// Row geometry of a role track (`laneGeometry` in the original).
fn lane_geometry(count: usize, preferred: Option<f32>) -> (f32, f32, f32) {
    let count = count.max(1) as f32;
    let (padding, gap) = (6.0, 6.0);
    let minimum = (padding * 2.0 + count * 48.0 + (count - 1.0) * gap).max(80.0);
    let height = preferred.map_or(minimum, |value| value.min(600.0)).max(minimum);
    let cue = (height - padding * 2.0 - (count - 1.0) * gap) / count;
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
    for name in scene
        .roles
        .iter()
        .chain(scene.lines.iter().map(|line| &line.character))
    {
        if !name.is_empty() && !names.contains(name) {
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
            let tracks = characters
                .iter()
                .map(|role| {
                    let lines: Vec<usize> = scene
                        .lines
                        .iter()
                        .enumerate()
                        .filter(|(_, line)| &line.character == role)
                        .map(|(index, _)| index)
                        .collect();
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
    lanes: std::rc::Rc<BTreeMap<u64, usize>>,
    lines: Vec<usize>,
    recorded: usize,
    total: usize,
}

enum Action {
    Select(u64, bool, bool),
    Seek(f64),
    SeekAndCenter(f64),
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
}

impl Studio {
    fn owner_of(&self, line: &Line) -> Option<String> {
        if self.local() {
            return Some(self.prefs.name.clone());
        }
        self.scene
            .role_claims
            .get(&line.character)
            .cloned()
            .or_else(|| line.claimed_by.clone())
    }

    /// `DublineTimelineFilters.visible`.
    pub(super) fn line_visible(&self, line: &Line) -> bool {
        if self.tl.reveal == Some(line.id) {
            return true;
        }
        let view = &self.tl;
        let owned = view.scope != Scope::Mine || self.owner_of(line).as_deref() == Some(&self.prefs.name);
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
        let last = self.scene.lines.iter().map(|line| line.end).fold(0.0, f64::max);
        last.max(self.info.map_or(0.0, |info| info.duration)).max(30.0)
    }

    pub(super) fn timeline(&mut self, ui: &mut Ui) {
        let palette = self.prefs.theme.palette();
        let rect = ui.max_rect();
        let edit = self.scene.editor_mode == "edit";
        let mut y = rect.top();
        let band = |top: f32, height: f32| {
            Rect::from_min_size(Pos2::new(rect.left(), top), Vec2::new(rect.width(), height))
        };
        let toolbar = band(y, 44.0);
        y += 44.0;
        ui.painter().rect_filled(
            toolbar,
            CornerRadius { nw: 9, ne: 9, sw: 0, se: 0 },
            palette.raised,
        );
        ui.painter().hline(toolbar.x_range(), toolbar.bottom() - 0.5, Stroke::new(1.0, palette.border));
        self.timeline_toolbar(&mut row_ui(ui, toolbar.shrink2(Vec2::new(12.0, 6.0)), "tl-toolbar"));
        if edit {
            let banner = band(y, 28.0);
            y += 28.0;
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
        let filters = band(y, 42.0);
        y += 42.0;
        self.timeline_filters(&mut row_ui(ui, filters.shrink2(Vec2::new(10.0, 5.0)), "tl-filters"));
        if self.show_search {
            let search = band(y, 42.0);
            y += 42.0;
            self.timeline_search(&mut row_ui(ui, search.shrink2(Vec2::new(10.0, 5.0)), "tl-search"));
        }
        let footer = Rect::from_min_max(Pos2::new(rect.left(), rect.bottom() - 72.0), rect.max);
        let container = Rect::from_min_max(Pos2::new(rect.left(), y), Pos2::new(rect.right(), footer.top()));
        if container.height() > 20.0 {
            self.timeline_body(ui, container);
        }
        ui.painter().rect_filled(
            footer,
            CornerRadius { nw: 0, ne: 0, sw: 9, se: 9 },
            palette.raised,
        );
        ui.painter().hline(footer.x_range(), footer.top() + 0.5, Stroke::new(1.0, palette.border));
        let map = Rect::from_min_size(footer.min + Vec2::new(0.0, 1.0), Vec2::new(footer.width(), 36.0));
        self.minimap(ui, map, container);
        let controls = Rect::from_min_max(Pos2::new(footer.left(), map.bottom()), footer.max);
        self.timeline_footer(&mut row_ui(ui, controls.shrink2(Vec2::new(10.0, 4.0)), "tl-footer"), container);
    }

    fn timeline_toolbar(&mut self, ui: &mut Ui) {
        let lang = self.prefs.locale;
        let palette = self.prefs.theme.palette();
        let edit = self.scene.editor_mode == "edit";
        ui.spacing_mut().item_spacing.x = 14.0;
        let can_switch = self.can_moderate() && self.recording.is_none() && self.info.is_some();
        egui::Frame::new()
            .fill(palette.panel)
            .stroke(Stroke::new(1.0, palette.border))
            .corner_radius(99)
            .inner_margin(3)
            .show(ui, |ui| {
                ui.spacing_mut().item_spacing.x = 3.0;
                ui.add_enabled_ui(can_switch, |ui| {
                    for (mode, key) in [("dub", "mode.dub"), ("edit", "mode.edit")] {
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
                        if ui.add(button).clicked() && !active {
                            self.edit_room(Edit::SetEditMode(mode == "edit"));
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
                if ui
                    .add(CssButton::new(Kind::Icon, lang.tr("editor.undo")).hint(lang.tr("editor.undoTitle")))
                    .clicked()
                {
                    self.undo_edit(false);
                }
            });
        }
        let ready = self.scene.lines.iter().filter(|line| line.take.asset.is_some()).count();
        let total = self.scene.lines.len();
        let fraction = if total == 0 { 0.0 } else { ready as f32 / total as f32 };
        let trash = self
            .trash
            .iter()
            .filter(|deleted| !self.scene.lines.iter().any(|line| line.id == deleted.id))
            .count();
        let trash_width = if trash > 0 { 120.0 } else { 0.0 };
        ui.scope(|ui| {
            ui.spacing_mut().item_spacing.x = 10.0;
            ui.label(RichText::new(lang.tr("progress.scene")).size(12.0).color(palette.secondary));
            ui.label(RichText::new(format!("{ready} / {total}")).font(bold(12.0)).color(palette.text));
            let width = (ui.available_width() - trash_width - 60.0).clamp(20.0, 260.0);
            progress(ui, width, fraction, None);
            ui.label(
                RichText::new(format!("{}%", (fraction * 100.0).round()))
                    .size(12.0)
                    .color(palette.secondary),
            );
        });
        if trash > 0 {
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui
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
    }

    fn timeline_filters(&mut self, ui: &mut Ui) {
        let lang = self.prefs.locale;
        ui.spacing_mut().item_spacing.x = 8.0;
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
            .add(CssButton::new(Kind::Outline, lang.tr("find.open")).min_size(Vec2::new(0.0, 32.0)))
            .clicked()
        {
            self.show_search = true;
            self.focus_search = true;
        }
        let retakes = self
            .scene
            .lines
            .iter()
            .filter(|line| line.take.asset.is_some() && line.needs_retake && self.owner_of(line).as_deref() == Some(self.prefs.name.as_str()))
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
            let recorded = self.scene.lines.iter().filter(|line| line.take.asset.is_some()).count();
            if ui
                .add(
                    CssButton::new(
                        Kind::Outline,
                        lang.tf("review.summary", &[("n", &recorded), ("total", &self.scene.lines.len())]),
                    )
                    .min_size(Vec2::new(0.0, 32.0))
                    .hint(lang.tr("review.title")),
                )
                .clicked()
            {
                self.dialogs.review_files = None;
                self.window = Window::Review;
            }
            let next = self.next_line_candidate();
            let busy = self.recording.is_some() || self.watching() && self.host.is_none();
            if ui
                .add_enabled(
                    next.is_some() && !busy,
                    CssButton::new(Kind::Play, lang.tr("nextLine.title"))
                        .size(11.0)
                        .padding(9.0, 5.0)
                        .hint(lang.tr("nextLine.help")),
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
            || area.response.clicked_elsewhere() && !ui.rect_contains_pointer(anchor)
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
            || input.has_focus() && ui.input(|i| i.key_pressed(egui::Key::Escape))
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
    fn next_line_candidate(&self) -> Option<u64> {
        let mut ordered: Vec<&Line> = self.scene.lines.iter().collect();
        ordered.sort_by(|a, b| a.start.total_cmp(&b.start).then(a.id.cmp(&b.id)));
        let current = self.draft.as_ref().map(|line| line.id);
        let me = &self.prefs.name;
        let eligible: Vec<&Line> = ordered
            .iter()
            .copied()
            .filter(|line| Some(line.id) != current && line.take.asset.is_none())
            .filter(|line| self.owner_of(line).as_deref() == Some(me.as_str()))
            .collect();
        let index = current.and_then(|id| ordered.iter().position(|line| line.id == id));
        if let Some(index) = index {
            let role = &ordered[index].character;
            let same: Vec<&Line> = eligible.iter().copied().filter(|line| &line.character == role).collect();
            if let Some(line) = same
                .iter()
                .find(|line| ordered.iter().position(|other| other.id == line.id) > Some(index))
                .or(same.first())
            {
                return Some(line.id);
            }
        }
        eligible.first().map(|line| line.id)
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

    fn timeline_footer(&mut self, ui: &mut Ui, container: Rect) {
        let lang = self.prefs.locale;
        let palette = self.prefs.theme.palette();
        ui.spacing_mut().item_spacing.x = 8.0;
        let zoom_width = 260.0;
        let range_width = if self.range.is_some() { 330.0 } else { 0.0 };
        let hint_width = (ui.available_width() - zoom_width - range_width).max(0.0);
        widgets::label_in(
            ui,
            [hint_width, 20.0],
            egui::Label::new(RichText::new(lang.tr("timeline.hint")).size(11.0).color(palette.muted)).truncate(),
        );
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            ui.spacing_mut().item_spacing.x = 4.0;
            if ui.add(CssButton::new(Kind::Icon, lang.tr("zoom.fit"))).clicked() {
                let fit = self.fit_zoom(container);
                self.prefs.zoom = fit;
                self.tl.fit = true;
                self.tl.scroll.x = 0.0;
                let _ = self.save_prefs();
            }
            if ui.add(CssButton::new(Kind::Icon, "+").hint(lang.tr("zoom.in"))).clicked() {
                self.set_zoom(container, self.prefs.zoom * 1.25, container.width() / 2.0, None);
                let _ = self.save_prefs();
            }
            let percent = self.prefs.zoom / ZOOM_DEFAULT * 100.0;
            let text = if percent < 1.0 { format!("{percent:.2}%") } else { format!("{}%", (percent * 10.0).round() / 10.0) };
            ui.add_sized([46.0, 20.0], egui::Label::new(RichText::new(text).size(11.0).color(palette.secondary)));
            if ui.add(CssButton::new(Kind::Icon, "−").hint(lang.tr("zoom.out"))).clicked() {
                self.set_zoom(container, self.prefs.zoom / 1.25, container.width() / 2.0, None);
                let _ = self.save_prefs();
            }
            if let Some((start, end)) = self.range {
                ui.add_space(8.0);
                if ui
                    .add(CssButton::new(Kind::Outline, lang.tr("range.clear")).padding(8.0, 4.0).size(11.0))
                    .clicked()
                {
                    self.range = None;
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
                ui.label(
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
                );
            }
        });
    }

    fn minimap(&mut self, ui: &mut Ui, rect: Rect, container: Rect) {
        let palette = self.prefs.theme.palette();
        let total = self.timeline_seconds() + TAIL;
        let label = self.prefs.layout.role_column(container.width());
        let zoom = self.prefs.zoom;
        let painter = ui.painter_at(rect);
        painter.rect_filled(rect, 0, palette.raised);
        let x_of = |seconds: f64| rect.left() + (seconds / total) as f32 * rect.width();
        let mut mesh = egui::epaint::Mesh::default();
        for line in self.scene.lines.iter().filter(|line| self.line_visible(line)) {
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
            Rect::from_min_size(Pos2::new(x_of(self.position), rect.top()), Vec2::new(2.0, rect.height())),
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
        if response.drag_started() || response.clicked() {
            if let Some(pointer) = response.interact_pointer_pos() {
                let edge = near_edge(pointer.x);
                let time = f64::from((pointer.x - rect.left()) / rect.width()) * total;
                let within = time >= left_time && time <= right_time;
                if edge.is_none() && !within {
                    let span = right_time - left_time;
                    self.tl.scroll.x = (((time - span / 2.0) * f64::from(zoom)) as f32).max(0.0);
                }
                self.tl.map_drag = Some(MapDrag {
                    edge,
                    origin_x: pointer.x,
                    scroll: self.tl.scroll.x,
                    left: left_time,
                    right: right_time,
                    zoom,
                });
            }
        }
        if response.dragged()
            && let (Some(drag), Some(pointer)) = (self.tl.map_drag, response.interact_pointer_pos())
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
                        self.set_zoom(container, next, container.width(), Some(anchor));
                    }
                }
                None => {
                    self.tl.scroll.x = (drag.scroll + (delta * f64::from(drag.zoom)) as f32).max(0.0);
                }
            }
        }
        if response.drag_stopped() {
            self.tl.map_drag = None;
            let _ = self.save_prefs();
        }
    }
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
}

impl Drag {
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
    fn can_mix(&self) -> bool {
        self.host.is_some() || self.local() || self.moderators.contains(&self.prefs.name) || self.scene.editor_mode == "edit"
    }

    fn can_add_track(&self) -> bool {
        self.info.is_some() && (self.scene.editor_mode == "edit" || self.host.is_some() || self.local())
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
        let track_w = ((seconds + TAIL) as f32 * zoom).max(1.0);
        let duration = self.duration();
        let edit = self.scene.editor_mode == "edit";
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
            let (height, cue, _) = lane_geometry(count, self.tl.heights.get(role).copied());
            rows.push(Row {
                role: role.clone(),
                top: cursor,
                height,
                cue,
                lanes: track.lanes.clone(),
                lines: visible,
                recorded: track.recorded,
                total: track.lines.len(),
            });
            cursor += height;
        }
        let add_row = self.can_add_track();
        let content_h = RULER + cursor + if add_row { ADD_ROW } else { 0.0 } + 40.0;
        let content_w = label_w + track_w;
        let view = Rect::from_min_max(container.min, container.max - Vec2::splat(SCROLLBAR));
        let max_x = (content_w - view.width()).max(0.0);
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
        let playing = self.playback.as_ref().is_some_and(|playback| playback.update_position);
        if playing {
            let at = label_w + self.position as f32 * zoom;
            if at > self.tl.scroll.x + view.width() - 200.0 {
                self.tl.scroll.x = at - 300.0;
            }
        }

        // Wheel: Ctrl zooms around the pointer, Shift scrolls sideways.
        if ui.rect_contains_pointer(container) {
            let (delta, factor, shift, pointer) = ui.input(|input| {
                (input.smooth_scroll_delta, input.zoom_delta(), input.modifiers.shift, input.pointer.hover_pos())
            });
            if (factor - 1.0).abs() > 0.001 {
                if let Some(pointer) = pointer {
                    let factor = if factor > 1.0 { 1.15 } else { 1.0 / 1.15 };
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
        if let Some((from, to)) = self.range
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
                let clip = Rect::from_min_size(Pos2::new(left, top + 6.0 + lane * (row.cue + 6.0)), Vec2::new(width, row.cue));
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
                if take_draggable {
                    if response.hovered() && self.tl.take_drag.is_none() {
                        ui.ctx().set_cursor_icon(CursorIcon::Grab);
                    }
                    if response.drag_started()
                        && let Some(pointer) = response.interact_pointer_pos()
                    {
                        let shift = ui.input(|i| i.modifiers.shift);
                        let mine = line.take.recorded_by.as_deref() == Some(self.prefs.name.as_str());
                        if !shift || mine {
                            let origin = ui.input(|i| i.pointer.press_origin()).unwrap_or(pointer);
                            self.tl.take_drag = Some(TakeDrag {
                                line: line.id,
                                origin: origin.x,
                                start: line.take.audio_start.unwrap_or(line.start),
                                latency: shift.then(|| self.scene.take_latency.get(&self.prefs.name).copied().unwrap_or(0.0)),
                                delta: 0.0,
                            });
                        }
                    }
                }
                clip_hit |= response.hovered() || response.dragged();
                let dragging = self.clip_drag.as_ref().is_some_and(|drag| drag.original.iter().any(|row| row.id == line.id));
                if !dragging {
                    let hovered = response.hovered();
                    self.draw_clip(&tracks_painter, clip, line, numbers.get(&line.id).copied().unwrap_or(0), hovered, false);
                    self.remote_selection(&tracks_painter, clip, line.id);
                }
                if response.clicked() {
                    let (command, shift) = ui.input(|input| (input.modifiers.command, input.modifiers.shift));
                    actions.push(Action::Select(line.id, command, shift));
                }
                if can_edit
                    && response.drag_started()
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
        // Take shift / microphone delay gesture.
        if let Some(mut drag) = self.tl.take_drag {
            let (pointer, down, cancel) = ui.input(|i| (i.pointer.interact_pos(), i.pointer.primary_down(), i.key_pressed(egui::Key::Escape)));
            if let Some(pointer) = pointer {
                drag.delta = f64::from((pointer.x - drag.origin) / zoom);
                ui.ctx().set_cursor_icon(CursorIcon::Grabbing);
            }
            if cancel || edit {
                self.tl.take_drag = None;
            } else if down {
                self.tl.take_drag = Some(drag);
            } else {
                self.tl.take_drag = None;
                if drag.delta.abs() * f64::from(zoom) >= 4.0 {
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
                let raw = f64::from((pointer.x - drag.pointer.x) / zoom);
                drag.offset = if shift { raw.round() } else { (raw * 1000.0).round() / 1000.0 };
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
            for original in &drag.original {
                let edited = drag.replacement(original, duration, locked);
                if let Some(row) = rows.iter().find(|row| row.role == edited.character) {
                    let lane = row.lanes.get(&edited.id).copied().unwrap_or(0) as f32;
                    let top = row_y(row.top) + 6.0 + lane * (row.cue + 6.0);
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

        if !clip_hit && self.clip_drag.is_none() {
            if let Some(pointer) = body.interact_pointer_pos() {
                let row = rows.iter().find(|row| {
                    let top = row_y(row.top);
                    (top..top + row.height).contains(&pointer.y)
                });
                if body.double_clicked() {
                    if edit {
                        if let Some(row) = row
                            && can_edit
                            && !locked
                        {
                            actions.push(Action::CreateLine(row.role.clone(), time_at(pointer.x)));
                        }
                    } else if self.can_transport() {
                        actions.push(Action::Range(Some((0.0, duration))));
                        actions.push(Action::Seek(0.0));
                    }
                } else if body.drag_started() && !edit && self.can_transport() {
                    let origin = ui.input(|i| i.pointer.press_origin()).unwrap_or(pointer);
                    self.tl.selecting = Some(time_at(origin.x));
                } else if body.dragged()
                    && let Some(anchor) = self.tl.selecting
                {
                    let end = time_at(pointer.x);
                    if (end - anchor).abs() > 0.01 {
                        actions.push(Action::Range(Some((anchor.min(end), anchor.max(end)))));
                    }
                    if pointer.x > view.right() - 16.0 {
                        self.tl.scroll.x += 12.0;
                    } else if pointer.x < view.left() + label_w + 16.0 {
                        self.tl.scroll.x -= 12.0;
                    }
                } else if body.clicked() && self.can_transport() {
                    if !edit {
                        actions.push(Action::Range(None));
                    }
                    actions.push(Action::Seek(time_at(pointer.x)));
                }
            }
            if body.drag_stopped()
                && let Some(anchor) = self.tl.selecting.take()
            {
                let start = self.range.map_or(anchor, |(start, _)| start);
                actions.push(Action::Seek(start));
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
            let inner_top = top.max(body_top + 6.0 - 6.0).max(top) + 6.0;
            let inner = Rect::from_min_max(
                Pos2::new(label.left() + 10.0, inner_top.min(label.bottom() - 60.0).max(top + 6.0)),
                Pos2::new(label.right() - 10.0, label.bottom() - 6.0),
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
                let next = (height + pointer.y - origin).clamp(80.0, 600.0);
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
        if let Some((from, to)) = self.range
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
            lang.tr(if roles.len() > 1 { "rolesTrack" } else { "linesTrack" }).to_uppercase(),
            bold(10.0),
            palette.muted,
        );
        let ruler_input = ui.interact(ticks, ui.scope_id().with("tl-ruler"), Sense::click_and_drag());
        if let Some(pointer) = ruler_input.interact_pointer_pos()
            && self.can_transport()
        {
            if !edit {
                if ruler_input.drag_started() {
                    let origin = ui.input(|i| i.pointer.press_origin()).unwrap_or(pointer);
                    self.tl.selecting = Some(time_at(origin.x));
                } else if ruler_input.dragged()
                    && let Some(anchor) = self.tl.selecting
                {
                    let end = time_at(pointer.x);
                    if (end - anchor).abs() > 0.01 {
                        actions.push(Action::Range(Some((anchor.min(end), anchor.max(end)))));
                    }
                } else if ruler_input.clicked() {
                    actions.push(Action::Range(None));
                    actions.push(Action::Seek(time_at(pointer.x)));
                } else if ruler_input.double_clicked() {
                    actions.push(Action::Range(Some((0.0, duration))));
                }
            } else if ruler_input.clicked() || ruler_input.dragged() {
                actions.push(Action::Seek(time_at(pointer.x)));
            }
        }
        if ruler_input.drag_stopped()
            && let Some(anchor) = self.tl.selecting.take()
        {
            actions.push(Action::Seek(self.range.map_or(anchor, |(start, _)| start)));
        }

        // Playhead.
        let head = x(self.position);
        if head >= view.left() + label_w - 1.0 && head <= view.right() {
            painter.with_clip_rect(Rect::from_min_max(Pos2::new(view.left() + label_w, view.top()), view.max)).rect_filled(
                Rect::from_min_size(Pos2::new(head - 1.0, view.top()), Vec2::new(2.0, view.height())),
                0,
                rgb(0xef4444),
            );
        }

        // Role column handle.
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
            Action::SeekAndCenter(time) => {
                self.seek(time);
                self.tl.follow = true;
            }
            Action::Range(range) => self.range = range,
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
                });
            }
            Action::CreateLine(role, time) => {
                self.selected_role = Some(role);
                self.position = time;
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
            Action::DeleteRole(role) => {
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
            Action::AddRole => {
                let mut prompt = prompt::Prompt::confirm(lang.tr("editor.trackPrompt").into(), prompt::PromptAction::AddRole);
                prompt.text = Some(String::new());
                self.ask(prompt);
            }
            Action::MoveRole(role, index) => {
                self.scene_op(editor::SceneOp::MoveTrack { role, index });
            }
            Action::ToggleAudio => self.tl.audio_open = !self.tl.audio_open,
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
                            self.edit_scene(|scene| {
                                scene.media.backing = Some(asset);
                                scene.audio_metadata.insert(
                                    "backing".into(),
                                    model::SourceMetadata { name, duration: 0.0, size },
                                );
                                Ok(())
                            })
                        }
                        Err(error) => self.failure(error),
                    }
                }
            }
            Action::TakeShift(id, start, latency, delta) => {
                if let Some(latency) = latency {
                    // Dragging right makes takes sound later, so the correction decreases.
                    let ms = (latency - delta * 1000.0).round().clamp(-1000.0, 1000.0);
                    let noise = self.scene.noise_reduction.actors.get(&self.prefs.name).cloned().unwrap_or_default();
                    self.edit_room(Edit::ActorAudio { noise, delay: ms });
                } else if let Some(line) = self.scene.lines.iter().find(|line| line.id == id).cloned() {
                    let mut next = line.clone();
                    next.take.audio_start = Some(((start + delta).max(0.0) * 1000.0).round() / 1000.0);
                    self.edit_room(Edit::UpdateLine { expected: line, line: next.clone() });
                    if self.draft.as_ref().is_some_and(|draft| draft.id == id) {
                        self.draft = Some(next);
                    }
                }
            }
            Action::RemoveBacking => {
                let mut prompt = prompt::Prompt::confirm(lang.tr("backing.removeConfirm").into(), prompt::PromptAction::RemoveBacking);
                prompt.danger = true;
                self.ask(prompt);
            }
        }
    }

    fn role_label(&mut self, ui: &mut Ui, row: &Row, edit: bool, claims: bool, actions: &mut Vec<Action>) {
        let lang = self.prefs.locale;
        let palette = self.prefs.theme.palette();
        ui.spacing_mut().item_spacing = Vec2::new(6.0, 4.0);
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 6.0;
            if edit {
                let handle = ui.add(CssButton::new(Kind::Icon, "⠿").padding(4.0, 2.0).hint(lang.tr("track.reorder")));
                if handle.drag_started() || handle.is_pointer_button_down_on() && self.tl.role_drag.is_none() {
                    let y = ui.input(|i| i.pointer.interact_pos().map_or(0.0, |p| p.y));
                    self.tl.role_drag = Some(RoleDrag { role: row.role.clone(), origin: y, pointer: y });
                }
            }
            if self.can_moderate() || edit {
                let (rect, response) = ui.allocate_exact_size(Vec2::new(26.0, 24.0), Sense::click());
                sliders_icon(ui, rect, &response, &palette);
                let response = response.on_hover_text(lang.tr("fx.configureRole"));
                response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, lang.tr("fx.configureRole")));
                if response.clicked() {
                    actions.push(Action::RoleEffects(row.role.clone()));
                }
            }
            let trailing = if edit { 52.0 } else { 0.0 };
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
            if edit {
                if ui
                    .add(
                        CssButton::new(Kind::Plain, "✎")
                            .color(palette.muted)
                            .padding(3.0, 0.0)
                            .hint(lang.tf("char.renameTrack", &[("name", &row.role)])),
                    )
                    .clicked()
                {
                    actions.push(Action::RenameRole(row.role.clone()));
                }
                if ui
                        .add(CssButton::new(Kind::Icon, "×").padding(4.0, 2.0).color(palette.secondary).hint(lang.tr("track.delete")))
                        .clicked()
                {
                    actions.push(Action::DeleteRole(row.role.clone()));
                }
            }
        });
        // Role progress: bar and "n / total".
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 6.0;
            let count = format!("{} / {}", row.recorded, row.total);
            let galley = ui.painter().layout_no_wrap(count.clone(), FontId::proportional(10.0), palette.secondary);
            let (bar, response) = ui.allocate_exact_size(Vec2::new((ui.available_width() - galley.size().x - 6.0).max(12.0), 12.0), Sense::hover());
            let track = Rect::from_center_size(bar.center(), Vec2::new(bar.width(), 3.0));
            ui.painter().rect_filled(track, 3, palette.border_strong);
            let fraction = if row.total == 0 { 0.0 } else { row.recorded as f32 / row.total as f32 };
            ui.painter().rect_filled(Rect::from_min_size(track.min, Vec2::new(track.width() * fraction, 3.0)), 3, palette.accent);
            response.on_hover_text(lang.tf(
                "role.progress",
                &[("name", &row.role), ("recorded", &row.recorded), ("remaining", &(row.total - row.recorded)), ("total", &row.total)],
            ));
            ui.label(RichText::new(count).size(10.0).color(palette.secondary));
        });
        if claims && row.total > 0 {
            let owner = self.scene.role_claims.get(&row.role).cloned();
            ui.horizontal(|ui| {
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
            });
        }
    }

    fn draw_clip(&self, painter: &egui::Painter, clip: Rect, line: &Line, number: usize, hovered: bool, ghost: bool) {
        let palette = self.prefs.theme.palette();
        let lang = self.prefs.locale;
        let clip = if hovered && !ghost { clip.translate(Vec2::new(0.0, -2.0)) } else { clip };
        let owner = self.owner_of(line);
        let edit = self.scene.editor_mode == "edit";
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
                let bounds = if line.take.trim_enabled {
                    (line.take.trim_start.unwrap_or(0.0), line.take.trim_end.unwrap_or(f64::INFINITY))
                } else {
                    (0.0, f64::INFINITY)
                };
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
        let caption = if line.caption.is_empty() { lang.tr("lineFallback") } else { line.caption.lines().next().unwrap_or_default() };
        let galley = text_painter.layout_no_wrap(caption.to_owned(), FontId::proportional(11.0), text.gamma_multiply(0.9));
        let pos = Pos2::new(inner.left(), inner.bottom() - galley.size().y);
        text_painter.with_clip_rect(text_painter.clip_rect().intersect(inner)).galley(pos, galley, text.gamma_multiply(0.9));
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
                let host = self.local() || self.host.is_some();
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
        let mut mix = self.monitor.clone().unwrap_or_else(|| self.scene.mix.clone());
        let mut changed = false;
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
                        changed = true;
                        commit = true;
                    }
                }
            });
            child.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 4.0;
                let mut volume = f64::from(channel_mix.volume);
                let width = (ui.available_width() - 40.0).max(30.0);
                let response = widgets::range(ui, &mut volume, 0.0..=1.5, width, &format!("{} volume", lang.tr(name)));
                if response.double_clicked() {
                    volume = 1.0;
                }
                if response.changed() || response.double_clicked() {
                    channel_mix.volume = volume as f32;
                    changed = true;
                }
                commit |= response.drag_stopped() || response.clicked() || response.double_clicked();
                ui.label(RichText::new(format!("{}%", (volume * 100.0).round())).size(11.0).color(palette.text));
            });
            if *channel != "dub" {
                child.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 4.0;
                    ui.label(RichText::new(lang.tr("studio.offset")).size(11.0).color(palette.text));
                    let enabled = self.can_mix() && !personal;
                    let response = ui.add_enabled(
                        enabled,
                        egui::DragValue::new(&mut channel_mix.offset).speed(0.01).range(-43_200.0..=43_200.0).max_decimals(3),
                    );
                    if response.changed() {
                        changed = true;
                    }
                    commit |= response.drag_stopped() || response.lost_focus();
                    ui.label(RichText::new("s").size(11.0).color(palette.text));
                });
            }
        }
        if changed {
            self.mix_draft = Some((personal, mix.clone()));
        }
        if commit && let Some((personal, mix)) = self.mix_draft.take() {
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
                waves::paint(painter, area, &wave, zoom, start, |_| palette.accent, 72.0);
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
    painter.rect_filled(rect, 0, Color32::from_black_alpha(20));
    let stripe = Stroke::new(4.0, Color32::from_rgba_unmultiplied(136, 136, 136, 14));
    let span = rect.width() + rect.height();
    let mut offset = 0.0;
    let clipped = painter.with_clip_rect(painter.clip_rect().intersect(rect));
    while offset < span {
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
    fn apply_timeline_drag(&mut self, drag: Drag) {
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
        self.selected
            .extend(drag.original.iter().map(|line| line.id));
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
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
        assert_eq!(lane_geometry(1, None), (80.0, 68.0, 80.0));
        assert_eq!(lane_geometry(2, None).0, 114.0);
        assert_eq!(lane_geometry(1, Some(900.0)).0, 600.0);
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
        };
        let left = drag.replacement(&a, 8., false);
        let right = drag.replacement(&b, 8., false);
        assert_eq!((left.start, right.end), (3., 8.));
        assert_eq!(left.character, "B");
        assert_eq!(drag.replacement(&a, 8., true).start, 2.);
    }
}
