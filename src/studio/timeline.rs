use super::*;
use egui::{Align2, Button, CursorIcon, StrokeKind};
use std::collections::BTreeMap;

const RULER: f32 = 23.;
const CLIP: f32 = 46.;
const PAD: f32 = 4.;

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

struct Track {
    first: f32,
    height: f32,
    clips: Vec<(usize, usize)>,
    done: usize,
    count: usize,
}

fn tracks(scene: &Scene, only_missing: bool, filter: &str) -> Vec<Track> {
    let lookup: BTreeMap<_, _> = scene
        .roles
        .iter()
        .enumerate()
        .map(|(index, role)| (role.as_str(), index))
        .collect();
    let mut result: Vec<_> = scene
        .roles
        .iter()
        .map(|_| Track {
            first: 0.,
            height: 0.,
            clips: Vec::new(),
            done: 0,
            count: 0,
        })
        .collect();
    for (index, line) in scene.lines.iter().enumerate() {
        let Some(track) = lookup
            .get(line.character.as_str())
            .and_then(|index| result.get_mut(*index))
        else {
            continue;
        };
        track.count += 1;
        let ready = line.take.asset.is_some() && !line.needs_retake;
        track.done += usize::from(ready);
        if (!only_missing || !ready)
            && (filter.is_empty()
                || line.id.to_string() == filter
                || line.caption.to_lowercase().contains(filter)
                || line.character.to_lowercase().contains(filter))
        {
            track.clips.push((index, 0));
        }
    }
    let mut cursor = RULER;
    for track in &mut result {
        track
            .clips
            .sort_by(|(a, _), (b, _)| scene.lines[*a].start.total_cmp(&scene.lines[*b].start));
        let mut ends: Vec<f64> = Vec::new();
        for (index, lane) in &mut track.clips {
            let line = &scene.lines[*index];
            *lane = ends
                .iter()
                .position(|time| *time <= line.start)
                .unwrap_or(ends.len());
            if *lane == ends.len() {
                ends.push(line.end);
            } else {
                ends[*lane] = line.end;
            }
        }
        track.first = cursor;
        track.height = PAD + ends.len().max(1) as f32 * (CLIP + PAD);
        cursor += track.height;
    }
    result
}

impl Studio {
    pub(super) fn timeline(&mut self, ui: &mut Ui) {
        let palette = self.prefs.theme.palette();
        let lang = self.prefs.locale;
        let edit = self.scene.editor_mode == "edit";
        let timing = self.scene.protect_timings;
        let structural = !self.guest() && edit && !timing && self.recording.is_none();
        ui.horizontal(|ui| {
            for (mode, label) in [("dub", "Dub"), ("edit", "Edit")] {
                let active = self.scene.editor_mode == mode;
                let button = Button::selectable(active, lang.t(label));
                let button = if active && mode == "edit" {
                    button.fill(palette.accent)
                } else {
                    button
                };
                if ui
                    .add_enabled(self.can_moderate() && self.recording.is_none(), button)
                    .clicked()
                    && !active
                {
                    self.edit_room(Edit::SetEditMode(mode == "edit"));
                }
            }
            if ui
                .add_enabled(structural, Button::new(lang.t("Add line")))
                .clicked()
            {
                self.add_line();
            }
            if ui
                .add_enabled(
                    self.can_moderate(),
                    Button::selectable(
                        timing,
                        lang.t(if timing {
                            "Timings protected"
                        } else {
                            "Protect timings"
                        }),
                    ),
                )
                .clicked()
            {
                self.edit_room(Edit::ProtectTimings(!timing));
                self.clip_drag = None;
            }
            if ui
                .add_enabled(
                    !self.undo.is_empty() || edit && !self.local(),
                    Button::new(format!("↶ {}", lang.t("Undo"))),
                )
                .clicked()
            {
                self.undo_edit(false);
            }
            let ready = self
                .scene
                .lines
                .iter()
                .filter(|line| line.take.asset.is_some() && !line.needs_retake)
                .count();
            let total = self.scene.lines.len();
            let count = ready as f32 / total.max(1) as f32;
            if ui.available_width() > 260. {
                ui.separator();
                ui.label(RichText::new(lang.t("Recorded")).color(palette.secondary));
                ui.label(RichText::new(format!("{ready} / {total}")).strong());
                layout::progress_strip(ui, ui.available_width().min(160.) * 0.62, count);
                ui.label(
                    RichText::new(format!("{:.0}%", count * 100.))
                        .small()
                        .color(palette.secondary),
                );
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let trash_count = self
                    .trash
                    .iter()
                    .filter(|deleted| !self.scene.lines.iter().any(|line| line.id == deleted.id))
                    .count();
                if ui
                    .add(
                        Button::new(format!("{} ({trash_count})", lang.t("Trash")))
                            .fill(Color32::from_rgb(63, 46, 23)),
                    )
                    .clicked()
                {
                    self.window = Window::Trash;
                }
            });
        });
        ui.separator();
        ui.horizontal(|ui| {
            egui::ComboBox::from_id_salt("take-filter")
                .selected_text(lang.t(if self.only_missing {
                    "Needs recording"
                } else {
                    "All takes"
                }))
                .show_ui(ui, |ui| {
                    ui.selectable_value(&mut self.only_missing, false, lang.t("All takes"));
                    ui.selectable_value(&mut self.only_missing, true, lang.t("Needs recording"));
                });
            if ui
                .add(Button::selectable(
                    self.show_search,
                    lang.t("Search (Ctrl+F)"),
                ))
                .clicked()
            {
                self.show_search = !self.show_search;
                self.focus_search = self.show_search;
                if !self.show_search {
                    self.filter.clear();
                }
            }
            if self.show_search {
                let search = ui.add(
                    egui::TextEdit::singleline(&mut self.filter)
                        .desired_width(166.)
                        .hint_text(lang.t("Find a caption or role")),
                );
                if std::mem::take(&mut self.focus_search) {
                    search.request_focus();
                }
            }
            if ui
                .add(Button::new(lang.t("Next unrecorded")).fill(Color32::from_rgb(20, 91, 74)))
                .clicked()
            {
                self.next_line();
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.spacing_mut().slider_width = 76.0;
                if ui
                    .add(
                        egui::Slider::new(&mut self.prefs.zoom, 4.0..=250.0)
                            .logarithmic(true)
                            .show_value(false),
                    )
                    .on_hover_text(lang.t("Zoom"))
                    .drag_stopped()
                {
                    let _ = self.save_prefs();
                }
                if let Some((start, end)) = self.range
                    && ui.available_width() > 140.
                {
                    if ui.small_button(lang.t("Clear")).clicked() {
                        self.range = None;
                    }
                    ui.monospace(format!(
                        "{} – {}",
                        transport_clock(start),
                        transport_clock(end)
                    ));
                }
            });
        });
        if edit {
            egui::Frame::new()
                .fill(Color32::from_rgb(68, 48, 22))
                .inner_margin(egui::Margin::symmetric(8, 3))
                .corner_radius(3)
                .show(ui, |ui| {
                    ui.set_min_width(ui.available_width());
                    ui.label(
                        RichText::new(lang.t("Editing mode · shared captions and timings"))
                            .color(Color32::from_rgb(255, 207, 93)),
                    );
                });
        }
        ui.horizontal(|ui| {
            if ui.button(format!("▸ {}", lang.t("Audio"))).clicked() {
                self.mix_draft = None;
                self.window = Window::Audio;
            }
            ui.label(
                RichText::new(lang.t(if self.monitor.is_some() {
                    "Personal monitoring"
                } else {
                    "Project mix"
                }))
                .small()
                .color(palette.secondary),
            );
            if ui.small_button(lang.t("Characters")).clicked() {
                self.window = Window::Characters;
            }
        });
        self.timeline_tracks(ui);
    }

    fn timeline_tracks(&mut self, ui: &mut Ui) {
        let palette = self.prefs.theme.palette();
        let duration = self.duration();
        let zoom = self.prefs.zoom;
        let viewport_width = ui.available_width();
        let label_w = self.prefs.layout.role_column(viewport_width);
        let lang = self.prefs.locale;
        let tracks = tracks(
            &self.scene,
            self.only_missing,
            self.filter.trim().to_lowercase().as_str(),
        );
        let can_edit = self.scene.editor_mode == "edit" && self.recording.is_none();
        let locked = self.scene.protect_timings;
        let mut scroll = egui::ScrollArea::both()
            .id_salt("studio-timeline")
            .auto_shrink([false; 2])
            .scroll_source(
                egui::scroll_area::ScrollSource::SCROLL_BAR
                    | egui::scroll_area::ScrollSource::MOUSE_WHEEL,
            );
        if self.timeline_seek {
            let offset =
                (self.position as f32 * zoom - (ui.available_width() - label_w) * 0.32).max(0.);
            scroll = scroll.horizontal_scroll_offset(offset);
            self.timeline_seek = false;
        }
        scroll.show_viewport(ui, |ui, viewport| {
            let width = (label_w + duration as f32 * zoom + 30.).max(ui.available_width());
            let height = tracks
                .last()
                .map(|track| track.first + track.height)
                .unwrap_or(RULER + 118.)
                .max(ui.available_height());
            let (rect, _) = ui.allocate_exact_size(Vec2::new(width, height), Sense::hover());
            let visible = viewport
                .translate(rect.min.to_vec2())
                .intersect(ui.clip_rect());
            if !visible.is_positive() {
                return;
            }
            let y_head = visible.top() + RULER;
            let x_label = visible.left() + label_w;
            let clip_zone = Rect::from_min_max(Pos2::new(x_label, y_head), visible.max);
            let p = ui.painter().clone();
            let x = |seconds: f64| rect.left() + label_w + seconds as f32 * zoom;
            let time = |x_pos: f32| f64::from((x_pos - x(0.)) / zoom).clamp(0., duration);
            let body = ui.interact(
                clip_zone,
                ui.scope_id().with("blank"),
                Sense::click_and_drag(),
            );
            p.rect_filled(visible, 0, palette.bg);
            let rows: Vec<_> = tracks
                .iter()
                .enumerate()
                .filter(|(_, track)| {
                    let y = rect.top() + track.first;
                    y < visible.bottom() && y + track.height > y_head
                })
                .collect();
            let mut role_fx = None;
            for &(index, track) in &rows {
                let y = rect.top() + track.first;
                let row = Rect::from_min_max(
                    Pos2::new(visible.left(), y),
                    Pos2::new(visible.right(), y + track.height),
                );
                p.rect_filled(
                    row.intersect(visible),
                    0,
                    if index % 2 == 0 {
                        palette.panel
                    } else {
                        Color32::from_rgb(23, 23, 28)
                    },
                );
                p.hline(
                    visible.x_range(),
                    row.bottom(),
                    Stroke::new(1., palette.border),
                );
            }
            let step = [0.1, 0.2, 0.5, 1., 2., 5., 10., 20., 30., 60., 120.]
                .into_iter()
                .find(|step| *step * f64::from(zoom) >= 59.)
                .unwrap_or(120.);
            let first = (time(x_label) / step).floor() as u64;
            let last = (time(visible.right()) / step).ceil() as u64;
            let clip_painter = p.with_clip_rect(clip_zone);
            for mark in first..=last {
                let at = mark as f64 * step;
                clip_painter.vline(
                    x(at),
                    y_head..=visible.bottom(),
                    Stroke::new(1., palette.control.gamma_multiply(0.6)),
                );
            }
            if let Some((from, to)) = self.range {
                clip_painter.rect_filled(
                    Rect::from_min_max(
                        Pos2::new(x(from), y_head),
                        Pos2::new(x(to), visible.bottom()),
                    ),
                    0,
                    palette.accent.gamma_multiply(0.17),
                );
            }
            let mut picked = None;
            let mut begin = None;
            let mut did_drag = false;
            for &(index, track) in &rows {
                let y = rect.top() + track.first + PAD;
                for &(line_index, lane) in &track.clips {
                    let line = &self.scene.lines[line_index];
                    let clip =
                        clip_rect(x(line.start), x(line.end), y + lane as f32 * (CLIP + PAD));
                    if !clip.intersects(clip_zone) {
                        continue;
                    }
                    let shown = clip.intersect(clip_zone);
                    let response = ui.interact(
                        shown,
                        ui.scope_id().with(("clip", line.id)),
                        if can_edit {
                            Sense::click_and_drag()
                        } else {
                            Sense::click()
                        },
                    );
                    draw_clip(
                        &clip_painter,
                        clip,
                        line,
                        self.selected.contains(&line.id),
                        false,
                        palette,
                    );
                    if response.clicked() || response.double_clicked() {
                        picked = Some((line.id, line.start, response.double_clicked()));
                    }
                    if can_edit
                        && response.drag_started()
                        && let Some(pointer) = response.interact_pointer_pos()
                    {
                        let origin = ui
                            .input(|input| input.pointer.press_origin())
                            .unwrap_or(pointer);
                        let edge = if !locked && clip.width() > 18. && origin.x <= clip.left() + 6.
                        {
                            Edge::Start
                        } else if !locked && clip.width() > 18. && origin.x >= clip.right() - 6. {
                            Edge::End
                        } else {
                            Edge::Move
                        };
                        begin = Some((line.clone(), edge, origin));
                    }
                    did_drag |= response.dragged();
                    if response.hovered() || response.dragged() {
                        let edge = response.hover_pos().is_some_and(|pointer| {
                            clip.width() > 18.
                                && (pointer.x < clip.left() + 6. || pointer.x > clip.right() - 6.)
                        });
                        if can_edit {
                            ui.ctx().set_cursor_icon(if edge && !locked {
                                CursorIcon::ResizeHorizontal
                            } else {
                                CursorIcon::Grab
                            });
                        }
                    }
                    response.on_hover_text(format!(
                        "{} · {}–{}\n{}",
                        self.scene.roles[index],
                        clock(line.start),
                        clock(line.end),
                        line.caption
                    ));
                }
            }
            if let Some((line, edge, origin)) = begin {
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
                    offset: 0.,
                });
            }
            let mut release = false;
            if let Some(drag) = &mut self.clip_drag {
                let (pointer, shift, down, cancel) = ui.input(|i| {
                    (
                        i.pointer.interact_pos(),
                        i.modifiers.shift,
                        i.pointer.primary_down(),
                        i.key_pressed(egui::Key::Escape),
                    )
                });
                if let Some(pointer) = pointer {
                    let raw = f64::from((pointer.x - drag.pointer.x) / zoom);
                    drag.offset = if shift {
                        raw.round()
                    } else {
                        (raw * 100.).round() / 100.
                    };
                    drag.hovered_role = rows
                        .iter()
                        .find(|(_, track)| {
                            let y = rect.top() + track.first;
                            pointer.y >= y.max(y_head) && pointer.y < y + track.height
                        })
                        .map(|(index, _)| self.scene.roles[*index].clone());
                    for original in &drag.original {
                        let edited = drag.replacement(original, duration, locked);
                        if let Some((index, _)) = self
                            .scene
                            .roles
                            .iter()
                            .enumerate()
                            .find(|(_, role)| *role == &edited.character)
                        {
                            let track = &tracks[index];
                            let lane = track
                                .clips
                                .iter()
                                .find(|(line_index, _)| {
                                    self.scene.lines[*line_index].id == edited.id
                                })
                                .map_or(0, |(_, lane)| *lane);
                            draw_clip(
                                &clip_painter,
                                clip_rect(
                                    x(edited.start),
                                    x(edited.end),
                                    rect.top() + track.first + PAD + lane as f32 * (CLIP + PAD),
                                ),
                                &edited,
                                true,
                                true,
                                palette,
                            );
                        }
                    }
                }
                if cancel || !can_edit {
                    self.clip_drag = None;
                } else {
                    release = !down;
                }
            }
            if release && let Some(drag) = self.clip_drag.take() {
                self.apply_timeline_drag(drag);
            } else if self.clip_drag.is_none() && !did_drag {
                if let Some((id, start, twice)) = picked {
                    let (multiple, shift) = ui.input(|i| (i.modifiers.command, i.modifiers.shift));
                    if shift {
                        self.select_range(id);
                    } else {
                        self.select(id, multiple);
                    }
                    if twice {
                        self.seek(start);
                    }
                } else if let Some(pointer) = body.interact_pointer_pos() {
                    if body.double_clicked() && can_edit && !locked && !self.guest() {
                        if let Some((index, _)) = rows.iter().find(|(_, track)| {
                            (rect.top() + track.first..rect.top() + track.first + track.height)
                                .contains(&pointer.y)
                        }) {
                            self.selected_role = Some(self.scene.roles[*index].clone());
                            self.seek(time(pointer.x));
                            self.add_line();
                        }
                    } else if body.double_clicked() {
                        self.range = Some((0., duration));
                    } else if body.drag_started() && !can_edit {
                        let origin = ui.input(|i| i.pointer.press_origin()).unwrap_or(pointer);
                        self.timeline_drag = Some(time(origin.x));
                    } else if body.dragged()
                        && let Some(start) = self.timeline_drag
                    {
                        let end = time(pointer.x);
                        if (end - start).abs() > 0.02 {
                            self.range = Some((start.min(end), start.max(end)));
                        }
                    } else if body.clicked() {
                        self.seek(time(pointer.x));
                    }
                }
            }
            if body.drag_stopped() {
                self.timeline_drag = None;
            }

            for &(index, track) in &rows {
                let role = &self.scene.roles[index];
                let y = rect.top() + track.first;
                let label = Rect::from_min_max(
                    Pos2::new(visible.left(), y.max(y_head)),
                    Pos2::new(x_label, (y + track.height).min(visible.bottom())),
                );
                p.rect(
                    label,
                    0,
                    palette.raised,
                    Stroke::new(1., palette.border),
                    StrokeKind::Inside,
                );
                if y >= y_head - 1. {
                    let area = label.shrink2(Vec2::new(5., 4.));
                    let mut role_ui = ui.new_child(
                        egui::UiBuilder::new()
                            .id_salt(("track", index))
                            .max_rect(area),
                    );
                    role_ui.set_clip_rect(label);
                    role_ui.horizontal(|ui| {
                        if ui
                            .small_button("☷")
                            .on_hover_text(lang.t("Role effects…"))
                            .clicked()
                        {
                            role_fx = Some(role.clone());
                        }
                        let text = RichText::new(role).strong().size(11.5);
                        let is_selected = self.selected_role.as_deref() == Some(role);
                        if ui
                            .add(Button::selectable(is_selected, text).frame_when_inactive(false))
                            .clicked()
                        {
                            self.selected_role = Some(role.clone());
                        }
                    });
                    role_ui.horizontal(|ui| {
                        layout::progress_strip(
                            ui,
                            (label_w - 63.).max(26.),
                            track.done as f32 / track.count.max(1) as f32,
                        );
                        ui.label(
                            RichText::new(format!("{}/{}", track.done, track.count))
                                .small()
                                .color(palette.secondary),
                        );
                    });
                }
            }
            if let Some(role) = role_fx {
                self.open_effects(FxTarget::Role(role));
            }
            let header = Rect::from_min_max(visible.min, Pos2::new(visible.right(), y_head));
            let ruler = Rect::from_min_max(Pos2::new(x_label, header.top()), header.max);
            p.rect(
                header,
                0,
                palette.raised,
                Stroke::new(1., palette.border),
                StrokeKind::Inside,
            );
            p.with_clip_rect(
                header.intersect(Rect::from_min_max(header.min, Pos2::new(x_label, y_head))),
            )
            .text(
                header.left_center() + Vec2::new(7., 0.),
                Align2::LEFT_CENTER,
                lang.t("Characters").to_uppercase(),
                FontId::proportional(10.),
                palette.muted,
            );
            let ruler_painter = p.with_clip_rect(ruler);
            for mark in first..=last {
                let at = mark as f64 * step;
                let xx = x(at);
                ruler_painter.vline(
                    xx,
                    header.top()..=header.bottom(),
                    Stroke::new(1., palette.border),
                );
                ruler_painter.text(
                    Pos2::new(xx + 5., header.center().y),
                    Align2::LEFT_CENTER,
                    if step >= 1.0 {
                        transport_clock(at)
                    } else {
                        clock(at)
                    },
                    FontId::monospace(10.),
                    palette.secondary,
                );
            }
            let control = ui.interact(ruler, ui.scope_id().with("ruler"), Sense::click_and_drag());
            if (control.clicked() || control.dragged())
                && let Some(pointer) = control.interact_pointer_pos()
            {
                self.seek(time(pointer.x));
            }
            let edge = Rect::from_min_max(
                Pos2::new(x_label - 3., visible.top()),
                Pos2::new(x_label + 3., visible.bottom()),
            );
            let resize = ui
                .interact(edge, ui.scope_id().with("role-column-width"), Sense::drag())
                .on_hover_and_drag_cursor(CursorIcon::ResizeHorizontal);
            if resize.dragged() {
                self.prefs
                    .layout
                    .resize_role_column(viewport_width, ui.input(|input| input.pointer.delta().x));
                ui.ctx().request_repaint();
            }
            if resize.drag_stopped() {
                let _ = self.save_prefs();
            }
            if x(self.position) >= x_label {
                p.vline(
                    x(self.position),
                    visible.top()..=visible.bottom(),
                    Stroke::new(1.5, RECORD),
                );
            }
        });
    }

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

fn clip_rect(left: f32, right: f32, top: f32) -> Rect {
    Rect::from_min_max(
        Pos2::new(left, top),
        Pos2::new(right.max(left + 7.), top + CLIP),
    )
}

fn draw_clip(
    p: &egui::Painter,
    clip: Rect,
    line: &Line,
    selected: bool,
    ghost: bool,
    palette: Palette,
) {
    let (fill, border) = if selected || ghost {
        (Color32::from_rgb(59, 43, 32), palette.accent)
    } else if line.needs_retake {
        (Color32::from_rgb(52, 30, 32), RECORD.gamma_multiply(0.64))
    } else if line.take.asset.is_some() {
        (
            Color32::from_rgb(27, 44, 43),
            Color32::from_rgb(64, 101, 89),
        )
    } else {
        (Color32::from_rgb(34, 36, 46), Color32::from_rgb(71, 75, 90))
    };
    p.rect(
        clip,
        7,
        fill,
        Stroke::new(if selected { 1.5 } else { 1. }, border),
        StrokeKind::Inside,
    );
    if clip.width() > 10. {
        let painter = p.with_clip_rect(p.clip_rect().intersect(clip.shrink(4.)));
        painter.text(
            clip.left_top() + Vec2::new(6., 6.),
            Align2::LEFT_TOP,
            format!("#{}", line.id),
            FontId::proportional(11.),
            Color32::WHITE,
        );
        painter.text(
            clip.left_bottom() + Vec2::new(6., -6.),
            Align2::LEFT_BOTTOM,
            line.caption.lines().next().unwrap_or_default(),
            FontId::proportional(11.),
            palette.secondary,
        );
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
        let rows = tracks(&scene, false, "");
        assert_eq!(rows[0].clips, [(0, 0), (1, 1), (2, 0)]);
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
