//! Line inspector after the original `#inspector` (ui.js `showInspector`,
//! editor.js `showEditorInspector`, inspector-layout.js and inspector.css).
use super::layout::{bold, semibold};
use super::widgets::{CssButton, Fill, Glyph, Kind, keycap, label_in, range, rgba, select};
use super::*;
use egui::{Align, Layout};

mod free;

/// A note belongs to a particular recording. Keep only the fields needed to
/// detect a replacement or concurrent review, never a copy of the whole line.
#[derive(Clone, Serialize, Deserialize)]
pub(super) struct RetakeDraft {
    take: Option<String>,
    asset: Option<String>,
    requested: bool,
    base: Option<String>,
    text: String,
}

impl RetakeDraft {
    pub(super) fn load(root: &Path) -> BTreeMap<(String, u64), Self> {
        fs::read(root.join("retake-drafts.json")).ok()
            .and_then(|bytes| serde_json::from_slice::<Vec<((String, u64), Self)>>(&bytes).ok())
            .unwrap_or_default().into_iter().collect()
    }

    pub(super) fn new(line: &Line, text: String) -> Self {
        Self {
            take: line.take.id.clone(),
            asset: line.take.asset.clone(),
            requested: line.needs_retake,
            base: line.retake_comment.clone(),
            text,
        }
    }

    pub(super) fn same_take(&self, line: &Line) -> bool {
        self.asset.is_some() && self.take == line.take.id && self.asset == line.take.asset
    }

    pub(super) fn conflict(&self, line: &Line) -> bool {
        self.requested != line.needs_retake || self.base != line.retake_comment
    }
}

/// The volume or pan of a take while its slider is held.
#[derive(Clone)]
struct MixDraft {
    /// The id and recording of the take the gesture began on.
    take: (Option<String>, Option<String>),
    volume: Option<f32>,
    pan: Option<f32>,
}

/// Grouped controls of the inspector grid.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Group {
    Editing,
    Recording,
    Voice,
    Mix,
    History,
}

pub(super) enum Command {
    Update(Line),
    /// Replaces a line, as it was expected to be, with another version.
    Change(Box<Line>, Line),
    SaveDraft(Line),
    SaveNote(Line),
    RetryTake(String),
    Claim { role: Option<String>, line: u64, release: bool },
    Record,
    PlayTake(Take),
    Reference,
    DeleteTake,
    Effects,
    BulkEffects,
    Seek(f64),
    DeleteLine,
    Reassign(String),
    Clear,
    DeleteSelected,
    ReleaseSelected,
    Bulk(Vec<Line>),
    /// The volume (0) or the pan (1) of the takes of these lines.
    BulkMix(Vec<u64>, u8, f32),
    AssignSelected(String),
}

fn signed(value: f64, digits: usize) -> String {
    format!("{}{value:.digits$}", if value > 0.0 { "+" } else { "" })
}

/// `Pitch +3 → Robot 50%`, the chain label of `voice-chain-ui.js`.
pub(super) fn chain_label(lang: Locale, effects: &[Effect]) -> String {
    let active: Vec<&Effect> = effects.iter().collect();
    if active.is_empty() {
        return lang.tr("effect.none").to_owned();
    }
    let parts: Vec<String> = active
        .iter()
        .take(3)
        .map(|effect| {
            // U+1FAA8 is missing from older Windows emoji fonts.
            let name = lang.tr(&format!("effect.{}", effect_key(effect.kind))).replace('🪨', "⛰");
            let value = if effect.kind == EffectKind::Pitch {
                signed(f64::from(effect.parameters.semitones.unwrap_or(0.0)), 0)
            } else {
                format!("{}%", (effect.amount * 100.0).round())
            };
            let disabled = if effect.enabled { String::new() } else { format!(" ({})", lang.tr("fx.disabled")) };
            format!("{name} {value}{disabled}")
        })
        .collect();
    let more = if active.len() > 3 { format!(" (+{})", active.len() - 3) } else { String::new() };
    parts.join(" → ") + &more
}

pub(super) fn effect_key(kind: EffectKind) -> &'static str {
    match kind {
        EffectKind::Pitch => "pitch",
        EffectKind::Robot => "robot",
        EffectKind::Radio => "radio",
        EffectKind::Telephone => "telephone",
        EffectKind::Monster => "monster",
        EffectKind::Thoughts => "thoughts",
        EffectKind::Cave => "cave",
        EffectKind::BehindDoor => "behindDoor",
        EffectKind::Megaphone => "megaphone",
        EffectKind::Echo => "echo",
        EffectKind::Equalizer => "equalizer",
    }
}

impl Studio {
    /// Who owns a line ([`Scene::owner`]); working alone, every line is yours.
    pub(super) fn line_owner(&self, line: &Line) -> Option<String> {
        if self.local() {
            return Some(self.prefs.name.clone());
        }
        self.scene.owner(line).map(str::to_owned)
    }

    pub(super) fn can_edit_take(&self, line: &Line) -> bool {
        line.take.asset.is_some()
            && crate::permissions::can_edit_line(&self.scene, line, &self.prefs.name, self.can_moderate())
    }

    pub(super) fn inspector(&mut self, ui: &mut Ui) {
        let lang = self.prefs.locale;
        let palette = self.prefs.theme.palette();
        ui.spacing_mut().item_spacing = Vec2::new(8.0, 8.0);
        // A Free scene shows its clips and tracks instead of lines.
        if self.scene.free() {
            self.free_inspector(ui);
            return;
        }
        if self.selected.len() >= 2 {
            self.multi_inspector(ui);
            return;
        }
        let current = self
            .draft
            .as_ref()
            .and_then(|draft| self.scene.lines.iter().find(|line| line.id == draft.id))
            .cloned();
        let Some(line) = current else {
            self.draft = None;
            self.empty_inspector(ui);
            return;
        };
        let numbers = self.line_numbers();
        let number = numbers.get(&line.id).copied().unwrap_or(0);
        let edit = self.scene.editor_mode == EditorMode::Edit;
        let mut commands = Vec::new();
        let outer = ui.available_width();
        egui::ScrollArea::vertical()
            .id_salt(("inspector", line.id))
            .auto_shrink([false; 2])
            .show(ui, |ui| {
                ui.set_max_width(outer - 6.0);
                ui.spacing_mut().item_spacing = Vec2::new(8.0, 8.0);
                if edit {
                    self.inspector_head(ui, lang.tr("editor.line"), number, Some((lang.tr("mode.edit").to_owned(), palette.success_soft, rgb_hex(0x6ee7b7))));
                } else {
                    let owner = self.line_owner(&line);
                    let role_owner = self.scene.role_claims.get(&line.character).is_some();
                    let chip = match &owner {
                        Some(owner) if *owner == self.prefs.name => (
                            lang.tr(if role_owner { "chip.role" } else { "chip.you" }).to_owned(),
                            palette.success_soft,
                            rgb_hex(0x6ee7b7),
                        ),
                        Some(owner) => (lang.tf("chip.other", &[("owner", owner)]), palette.warning_soft, palette.warning_text),
                        None => (lang.tr("chip.free").to_owned(), palette.control, palette.secondary),
                    };
                    self.inspector_head(ui, &line.character, number, Some(chip));
                    let author = line.take.recorded_by.clone().or(owner);
                    let mut meta = format!(
                        "{}–{} s · {} s",
                        trim_float(line.start),
                        trim_float(line.end),
                        trim_float(((line.end - line.start) * 100.0).round() / 100.0)
                    );
                    if line.take.asset.is_some()
                        && let Some(author) = author
                    {
                        meta += &format!(" · {}", lang.tf("recordedBy", &[("owner", &author)]));
                    }
                    ui.add_space(-4.0);
                    ui.label(RichText::new(meta).size(10.0).color(palette.muted));
                    caption_box(ui, if line.caption.is_empty() { "…" } else { &line.caption }, &palette);
                }
                let width = ui.available_width();
                let columns = if width >= 860.0 { 3 } else if width >= 520.0 { 2 } else { 1 };
                let order: &[Group] = if edit {
                    &[Group::Editing, Group::Voice, Group::Mix, Group::History]
                } else {
                    &[Group::Recording, Group::Voice, Group::Mix, Group::History]
                };
                let groups: Vec<Group> = order
                    .iter()
                    .copied()
                    .filter(|group| self.group_visible(*group, &line))
                    .collect();
                if columns == 1 {
                    for group in groups {
                        self.inspector_group(ui, group, &line, &mut commands);
                    }
                } else {
                    ui.columns(columns, |cols| {
                        for (index, group) in groups.into_iter().enumerate() {
                            self.inspector_group(&mut cols[index % columns], group, &line, &mut commands);
                        }
                    });
                }
                if edit {
                    ui.add(egui::Label::new(RichText::new(lang.tr("editor.dragHint")).size(10.0).color(palette.muted)).wrap());
                }
            });
        for command in commands {
            self.inspector_command(command, &line);
        }
    }

    fn inspector_head(&self, ui: &mut Ui, title: &str, number: usize, chip: Option<(String, Color32, Color32)>) {
        let palette = self.prefs.theme.palette();
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 6.0;
            let chip_width = chip.as_ref().map_or(0.0, |(text, ..)| text.chars().count() as f32 * 7.0 + 26.0);
            ui.allocate_ui_with_layout(
                Vec2::new((ui.available_width() - chip_width).max(40.0), 22.0),
                Layout::left_to_right(Align::Center),
                |ui| {
                    ui.add(egui::Label::new(RichText::new(title).font(bold(14.0)).color(palette.text)).truncate());
                    ui.label(RichText::new(format!("#{number}")).font(semibold(12.0)).color(palette.muted));
                },
            );
            if let Some((text, fill, color)) = chip {
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    egui::Frame::new()
                        .fill(fill)
                        .corner_radius(99)
                        .inner_margin(egui::Margin::symmetric(9, 3))
                        .show(ui, |ui| ui.label(RichText::new(text).font(bold(11.0)).color(color)));
                });
            }
        });
        let rect = ui.cursor();
        ui.painter().hline(rect.x_range(), rect.top() - 1.0, Stroke::new(1.0, palette.border));
        ui.add_space(1.0);
    }

    fn group_visible(&self, group: Group, line: &Line) -> bool {
        match group {
            Group::Mix => line.take.asset.is_some(),
            Group::History => line.take.asset.is_some() && self.can_moderate()
                || line.take.quality.as_ref().is_some_and(|q| !q.warnings.is_empty())
                || self.retake_drafts.contains_key(&(self.draft_scene(), line.id)),
            Group::Voice => line.take.asset.is_some() || self.scene.editor_mode != EditorMode::Edit,
            _ => true,
        }
    }

    fn section(palette: &Palette, ui: &mut Ui, title: Option<&str>, body: impl FnOnce(&mut Ui)) {
        let top = ui.cursor().top();
        ui.painter().hline(ui.available_rect_before_wrap().x_range(), top, Stroke::new(1.0, palette.border));
        ui.add_space(10.0);
        ui.vertical(|ui| {
            ui.spacing_mut().item_spacing.y = 8.0;
            if let Some(title) = title {
                ui.label(RichText::new(title).font(bold(11.0)).color(palette.secondary));
            }
            body(ui);
        });
    }

    fn inspector_group(&mut self, ui: &mut Ui, group: Group, line: &Line, commands: &mut Vec<Command>) {
        let lang = self.prefs.locale;
        let (key, title) = match group {
            Group::Editing => return self.editing_group(ui, line, commands),
            Group::Recording => ("recording", lang.tr("inspector.recording")),
            Group::Voice => ("voice", lang.tr("voice")),
            Group::Mix => ("mix", lang.tr("clip.title")),
            Group::History => ("review", lang.tr("inspector.review")),
        };
        let action = (group == Group::Voice).then(|| {
            (CssButton::new(Kind::Outline, lang.tr("preset.quick.editor")).padding(7.0, 4.0).size(10.0), self.can_edit_voice(line))
        });
        ui.vertical(|ui| {
            let (open, clicked) = self.section_header(ui, key, title, action);
            if clicked {
                commands.push(Command::Effects);
            }
            if open {
                ui.spacing_mut().item_spacing.y = 8.0;
                match group {
                    Group::Recording => self.recording_group(ui, line, commands),
                    Group::Voice => self.voice_group(ui, line, commands),
                    Group::Mix => self.mix_group(ui, line, commands),
                    _ => self.history_group(ui, line, commands),
                }
            }
            ui.add_space(2.0);
        });
    }

    /// A section title that folds the section; what is folded is kept in the preferences.
    /// Returns whether the section is open and whether its action button was pressed.
    fn section_header(&mut self, ui: &mut Ui, key: &str, title: &str, action: Option<(CssButton, bool)>) -> (bool, bool) {
        let lang = self.prefs.locale;
        let palette = self.prefs.theme.palette();
        let top = ui.cursor().top();
        ui.painter().hline(ui.available_rect_before_wrap().x_range(), top, Stroke::new(1.0, palette.border));
        ui.add_space(6.0);
        let mut folded = self.prefs.folded.contains(key);
        let mut pressed = false;
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 6.0;
            let reserved = action.as_ref().map_or(0.0, |(button, _)| button.natural_width(ui) + 6.0);
            let (rect, response) = ui.allocate_exact_size(Vec2::new((ui.available_width() - reserved).max(40.0), 24.0), Sense::click());
            let color = if response.hovered() { palette.text } else { palette.secondary };
            let center = Pos2::new(rect.left() + 5.0, rect.center().y);
            let points = if folded {
                vec![center + Vec2::new(-2.5, -4.0), center + Vec2::new(2.5, 0.0), center + Vec2::new(-2.5, 4.0)]
            } else {
                vec![center + Vec2::new(-4.0, -2.0), center + Vec2::new(4.0, -2.0), center + Vec2::new(0.0, 2.5)]
            };
            ui.painter().add(egui::Shape::convex_polygon(points, color, Stroke::NONE));
            let galley = ui.painter().layout_no_wrap(title.to_owned(), bold(11.0), color);
            ui.painter().galley(Pos2::new(rect.left() + 16.0, rect.center().y - galley.size().y / 2.0), galley, color);
            widgets::focus_ring(ui, &response, rect, 5.0);
            response.widget_info(|| egui::WidgetInfo::selected(egui::Role::Button, true, !folded, title));
            let response = response
                .on_hover_cursor(egui::CursorIcon::PointingHand)
                .on_hover_text(lang.tr(if folded { "inspector.unfold" } else { "inspector.fold" }));
            if response.clicked() {
                folded = !folded;
                if folded {
                    self.prefs.folded.insert(key.to_owned());
                } else {
                    self.prefs.folded.remove(key);
                }
                let _ = self.save_prefs();
            }
            if let Some((button, enabled)) = action {
                pressed = ui.add_enabled(enabled, button).clicked();
            }
        });
        (!folded, pressed)
    }

    /// No line selected: what to do, the main keys and the way to the whole sheet,
    /// centred so a background operation card in the corner never hides it.
    fn empty_inspector(&mut self, ui: &mut Ui) {
        let lang = self.prefs.locale;
        let palette = self.prefs.theme.palette();
        let space = lang.tr("keys.space");
        let keys: [(&[&str], &str); 4] = [
            (&[space], "keys.playPause"),
            (&["R"], "inspector.recording"),
            (&["N", "Shift+N"], "keys.nextLine"),
            (&["J", "L"], "keys.seek"),
        ];
        let height = 210.0;
        ui.add_space(((ui.available_height() - height) / 2.0).max(0.0));
        ui.vertical_centered(|ui| {
            ui.spacing_mut().item_spacing.y = 8.0;
            ui.label(RichText::new(lang.tr("inspector.title")).font(bold(14.0)).color(palette.text));
            ui.add(egui::Label::new(RichText::new(lang.tr("inspector.empty")).size(13.0).color(palette.secondary)).wrap());
            ui.add_space(4.0);
        });
        let width = ui.available_width().min(300.0);
        let left = (ui.available_width() - width) / 2.0;
        ui.horizontal(|ui| {
            ui.add_space(left);
            egui::Grid::new("empty-inspector-keys").num_columns(2).spacing([10.0, 6.0]).show(ui, |ui| {
                for (combo, action) in keys {
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 4.0;
                        for key in combo {
                            keycap(ui, key);
                        }
                    });
                    ui.label(RichText::new(lang.tr(action)).size(12.0).color(palette.secondary));
                    ui.end_row();
                }
            });
        });
        ui.add_space(6.0);
        ui.vertical_centered(|ui| {
            if ui.add(CssButton::new(Kind::Outline, format!("⌨  {}", lang.tr("keys.open"))).padding(10.0, 5.0).size(11.0)).clicked() {
                self.dialogs.help = super::dialogs::HelpTab::Keys;
                self.window = Window::Help;
            }
        });
    }

    fn recording_group(&mut self, ui: &mut Ui, line: &Line, commands: &mut Vec<Command>) {
        let lang = self.prefs.locale;
        let palette = self.prefs.theme.palette();
        let owner = self.line_owner(line);
        let mine = owner.as_deref() == Some(self.prefs.name.as_str());
        let free = owner.is_none();
        let role_owner = self.scene.role_claims.get(&line.character).cloned();
        let roles = self.track_order().to_vec();
        let claims = roles.len() > 1;
        // 🎭 character form for the owner or a moderator.
        if self.can_moderate() || mine {
            let mut names = roles.clone();
            names.sort_by_key(|name| name.to_lowercase());
            let current = names.iter().position(|name| *name == line.character).unwrap_or(0);
            let key = egui::Id::unique(("insp-char", line.id));
            let mut chosen = ui.data(|data| data.get_temp::<usize>(key)).unwrap_or(current).min(names.len().saturating_sub(1));
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                ui.label(RichText::new("🎭").size(13.0));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if ui
                        .add_enabled(chosen != current, CssButton::new(Kind::Outline, lang.tr("char.apply")).min_size(Vec2::new(0.0, 32.0)))
                        .clicked()
                        && let Some(name) = names.get(chosen)
                    {
                        commands.push(Command::Reassign(name.clone()));
                        ui.data_mut(|data| data.remove::<usize>(key));
                    }
                    let width = ui.available_width().max(60.0);
                    if let Some(index) = select(ui, ("insp-character", line.id), lang.tr("char.rename"), chosen, &names, Some(width)) {
                        chosen = index;
                        ui.data_mut(|data| data.insert_temp(key, index));
                    }
                });
            });
        }
        if self.guest() && mine && let Some(item) = self.pending.items().iter()
            .find(|item| item.line == line.id && item.held.is_none() && self.pending_here(item))
        {
            egui::Frame::new()
                .fill(rgba(0xeab308, 0.12))
                .stroke(Stroke::new(1.0, rgba(0xeab308, 0.4)))
                .corner_radius(6)
                .inner_margin(egui::Margin::symmetric(10, 7))
                .show(ui, |ui| {
                    ui.add(egui::Label::new(RichText::new(lang.tr("take.pendingNotice")).size(11.0).color(palette.warning_text)).wrap());
                    if ui
                        .add_enabled(self.upload_in_flight.is_none() && self.recording.is_none(), CssButton::new(Kind::Outline, lang.tr("take.sendNow")).padding(9.0, 4.0).size(11.0))
                        .clicked()
                    {
                        commands.push(Command::RetryTake(item.upload_id.clone()));
                    }
                });
        }
        let recording = self.recording.as_ref().is_some_and(|recording| recording.line == line.id);
        let recorded = line.take.asset.is_some();
        let history_full = !recording && recorded && line.take_history.len() == model::MAX_HISTORY
            && line.take_history.iter().all(|take| take.pinned);
        if mine && history_full {
            ui.add(egui::Label::new(RichText::new(lang.tr("takeHistory.full")).size(12.0).color(palette.warning_text)).wrap());
        }
        // One row of equally tall actions; labels shrink to their icons when the inspector is narrow.
        ui.horizontal(|ui| {
            const GAP: f32 = 5.0;
            const HEIGHT: f32 = 30.0;
            ui.spacing_mut().item_spacing = Vec2::new(GAP, GAP);
            let button = |kind, text: &str| CssButton::new(kind, text).padding(10.0, 6.0).size(11.0).min_size(Vec2::new(0.0, HEIGHT));
            let icon = |glyph| CssButton::new(Kind::Outline, "").glyph(glyph).padding(8.0, 6.0).min_size(Vec2::new(HEIGHT, HEIGHT));
            let reference = self.has_reference(line);
            let take_label = (lang.tr("playTake").to_owned(), "▶".to_owned());
            let original_label = (lang.tr("insp.original").to_owned(), "🎧".to_owned());
            let available = ui.available_width();
            let width_of = |text: &str, ui: &Ui| button(Kind::Outline, text).natural_width(ui);
            if mine {
                let label = if self.transport.arming.is_some() {
                    lang.tr("dialog.cancel").to_owned()
                } else if recording {
                    lang.tr("inspector.stopRecording").to_owned()
                } else if recorded {
                    lang.tr("rerecord").to_owned()
                } else {
                    lang.tr("record").to_owned()
                };
                let record_natural = width_of(&label, ui);
                let icons = if recorded { 2.0 * (HEIGHT + GAP) } else { 0.0 };
                let fixed = |take: &str, original: &str, ui: &Ui| {
                    icons
                        + if recorded { width_of(take, ui) + GAP } else { 0.0 }
                        + if reference { width_of(original, ui) + GAP } else { 0.0 }
                };
                let (mut take_text, mut original_text) = (take_label.0.as_str(), original_label.0.as_str());
                if available - fixed(take_text, original_text, ui) < record_natural {
                    original_text = &original_label.1;
                }
                if available - fixed(take_text, original_text, ui) < record_natural {
                    take_text = &take_label.1;
                }
                let record_width = (available - fixed(take_text, original_text, ui)).max(40.0);
                if recorded
                    && ui
                        .add(button(Kind::Play, take_text).hint(lang.tr("inspector.playTakeKey")))
                        .clicked()
                {
                    commands.push(Command::PlayTake(line.take.clone()));
                }
                let mut record = button(Kind::Record, &label).min_size(Vec2::new(record_width, HEIGHT));
                if recording {
                    record = record.fill(Fill::Diagonal(rgba(0xef4444, 1.0), rgba(0xb91c1c, 1.0)));
                }
                if ui
                    .add_enabled(!history_full && self.task.is_none() && self.scene.editor_mode == EditorMode::Dub, record)
                    .clicked()
                {
                    commands.push(Command::Record);
                }
                if reference
                    && ui
                        .add(button(Kind::Outline, original_text).hint(format!("{}\n\n{}", lang.tr("inspector.originalKey"), lang.tr("reference.help"))))
                        .clicked()
                {
                    commands.push(Command::Reference);
                }
                if recorded {
                    let pinned = line.take.pinned;
                    if ui
                        .add(icon(Glyph::Pin).selected(pinned).hint(lang.tr(if pinned { "takeHistory.unpin" } else { "takeHistory.pin" })))
                        .clicked()
                    {
                        let mut next = line.clone();
                        next.take.pinned = !pinned;
                        commands.push(Command::Update(next));
                    }
                    if ui
                        .add(icon(Glyph::Trash).color(palette.danger).stroke(palette.danger.gamma_multiply(0.55)).hint(lang.tr("inspector.deleteTake")))
                        .clicked()
                    {
                        commands.push(Command::DeleteTake);
                    }
                }
            } else {
                let audible = self.can_hear(line, &line.take);
                let original_text = if reference && available < 260.0 { &original_label.1 } else { &original_label.0 };
                let fixed = if reference { width_of(original_text, ui) + GAP } else { 0.0 };
                let count = usize::from(free) + usize::from(recorded);
                let grow = ((available - fixed - GAP * (count.max(1) as f32 - 1.0)) / count.max(1) as f32).max(40.0);
                if recorded
                    && ui
                        .add_enabled(audible, button(Kind::Play, &take_label.0).min_size(Vec2::new(grow, HEIGHT)).hint(lang.tr("inspector.playTakeKey")))
                        .on_disabled_hover_text(lang.tr("blind.hidden"))
                        .clicked()
                {
                    commands.push(Command::PlayTake(line.take.clone()));
                }
                if free
                    && ui
                        .add(button(Kind::Claim, lang.tr("claim.line")).min_size(Vec2::new(grow, HEIGHT)))
                        .clicked()
                {
                    commands.push(Command::Claim { role: None, line: line.id, release: false });
                }
                if reference
                    && ui
                        .add(button(Kind::Outline, original_text).hint(format!("{}\n\n{}", lang.tr("inspector.originalKey"), lang.tr("reference.help"))))
                        .clicked()
                {
                    commands.push(Command::Reference);
                }
            }
        });
        if recorded && !self.can_hear(line, &line.take) {
            ui.label(RichText::new(format!("🙈 {}", lang.tr("blind.hidden"))).size(11.0).color(palette.muted));
        }
        if !self.local() {
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = Vec2::new(5.0, 5.0);
                let small = |kind, text: String| CssButton::new(kind, text).padding(6.0, 4.0).size(10.0);
                let role = || lang.tf("claim.role", &[("character", &line.character)]);
                if free && claims {
                    if ui.add(small(Kind::Outline, role())).clicked() {
                        commands.push(Command::Claim { role: Some(line.character.clone()), line: line.id, release: false });
                    }
                } else if mine && role_owner.is_none() {
                    if ui.add(small(Kind::Outline, lang.tr("release.line").to_owned())).clicked() {
                        commands.push(Command::Claim { role: None, line: line.id, release: true });
                    }
                    if claims && ui.add(small(Kind::Outline, role())).clicked() {
                        commands.push(Command::Claim { role: Some(line.character.clone()), line: line.id, release: false });
                    }
                } else if mine {
                    if ui
                        .add(small(Kind::Outline, lang.tf("release.role", &[("character", &line.character)])))
                        .clicked()
                    {
                        commands.push(Command::Claim { role: Some(line.character.clone()), line: line.id, release: true });
                    }
                } else if let Some(owner) = &owner
                    && self.can_moderate()
                {
                    let (text, role) = if role_owner.is_some() {
                        (lang.tf("host.releaseRole", &[("owner", owner)]), Some(line.character.clone()))
                    } else {
                        (lang.tf("host.releaseLine", &[("owner", owner)]), None)
                    };
                    if ui.add(small(Kind::Host, text)).clicked() {
                        commands.push(Command::Claim { role, line: line.id, release: true });
                    }
                }
            });
        }
        if recording && let Some(capture) = self.recording.as_ref().map(|recording| recording.input.level()) {
            // Live input meter (`#visualizerCanvas`).
            self.meter.push_back(capture.min(1.0));
            while self.meter.len() > 120 {
                self.meter.pop_front();
            }
            let (rect, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 22.0), Sense::hover());
            ui.painter().rect(rect, 6, palette.bg, Stroke::new(1.0, palette.border), egui::StrokeKind::Inside);
            let step = rect.width() / 120.0;
            for (index, level) in self.meter.iter().enumerate() {
                let height = (level.sqrt() * (rect.height() - 4.0)).max(1.0);
                let x = rect.right() - (self.meter.len() - index) as f32 * step;
                let color = if *level > 0.95 { palette.danger } else if *level > 0.6 { palette.warning } else { palette.success };
                ui.painter().rect_filled(
                    Rect::from_center_size(Pos2::new(x + step / 2.0, rect.center().y), Vec2::new((step - 1.0).max(1.0), height)),
                    1,
                    color,
                );
            }
            ui.ctx().request_repaint_after(std::time::Duration::from_millis(33));
        } else if !self.meter.is_empty() && self.recording.is_none() {
            self.meter.clear();
        }
        if mine && !recorded && self.recording.is_none() {
            ui.add(egui::Label::new(RichText::new(lang.tr("record.hint")).size(10.0).color(palette.muted)).wrap());
        }
        if mine {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 7.0;
                ui.label(RichText::new(lang.tr("inspector.mic")).size(10.0).color(palette.secondary))
                    .on_hover_text(lang.tr("micLevel"));
                let before = f64::from(self.prefs.mic_gain);
                let mut gain = before;
                let response = range(ui, &mut gain, 0.3..=3.0, (ui.available_width() - 44.0).max(35.0), lang.tr("micLevel"));
                ui.allocate_space(Vec2::ZERO);
                if response.double_clicked() {
                    gain = 1.0;
                } else if response.changed() && !response.dragged() && !response.clicked() {
                    // The level has steps of a tenth, wider than those of the arrow keys.
                    gain = (before + (gain - before).signum() * 0.1).clamp(0.3, 3.0);
                }
                if response.changed() || response.double_clicked() {
                    self.prefs.mic_gain = ((gain * 10.0).round() / 10.0) as f32;
                }
                let keyed = response.has_focus() && ui.input(|input| input.key_released(egui::Key::ArrowLeft) || input.key_released(egui::Key::ArrowRight));
                if response.drag_stopped() || response.double_clicked() || response.clicked() || keyed {
                    let _ = self.save_prefs();
                }
                ui.label(RichText::new(format!("{}%", (self.prefs.mic_gain * 100.0).round())).size(11.0).color(palette.muted));
            });
        }
        self.take_history(ui, line, commands);
    }

    pub(super) fn has_reference(&self, line: &Line) -> bool {
        self.scene.reference(line, self.duration()).is_some()
    }

    fn take_history(&mut self, ui: &mut Ui, line: &Line, commands: &mut Vec<Command>) {
        if line.take_history.is_empty() {
            return;
        }
        let lang = self.prefs.locale;
        let palette = self.prefs.theme.palette();
        let editable = self.can_edit_take(line) || line.take.asset.is_none() && self.can_moderate();
        egui::Frame::new()
            .fill(palette.raised)
            .stroke(Stroke::new(1.0, palette.border))
            .corner_radius(5)
            .show(ui, |ui| {
                let pinned = line.take_history.iter().any(|take| take.pinned);
                let header = egui::CollapsingHeader::new(
                    RichText::new(format!(
                        "{}    {}/3{}",
                        lang.tr("takeHistory.title"),
                        line.take_history.len(),
                        if pinned { " · 📌" } else { "" }
                    ))
                    .size(11.0),
                )
                .id_salt(("take-history", line.id));
                header.show(ui, |ui| {
                    let total = line.take_history.len();
                    for (index, take) in line.take_history.iter().enumerate() {
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 3.0;
                            let icon = |text: &str, color: Color32| CssButton::new(Kind::Outline, text).padding(4.0, 4.0).min_size(Vec2::new(26.0, 28.0)).color(color);
                            if ui.add(icon("▶", palette.success).stroke(palette.success).hint(lang.tr("takeHistory.listen"))).clicked() {
                                commands.push(Command::PlayTake(take.clone()));
                            }
                            let duration = take.duration.map(|d| format!(" · {d:.1} {}", lang.tr("takeHistory.seconds"))).unwrap_or_default();
                            let label = lang.tf("takeHistory.variant", &[("n", &(total - index))]) + &duration;
                            ui.vertical(|ui| {
                                ui.spacing_mut().item_spacing.y = 0.0;
                                label_in(ui, [(ui.available_width() - 90.0).max(30.0), 14.0], egui::Label::new(RichText::new(label).size(11.0)).truncate());
                                if let Some(author) = &take.recorded_by {
                                    ui.label(RichText::new(author).size(9.0).color(palette.secondary));
                                }
                            });
                            ui.add_enabled_ui(editable, |ui| {
                                if ui.add(icon("", palette.text).glyph(Glyph::Pin).selected(take.pinned).hint(lang.tr(if take.pinned { "takeHistory.unpin" } else { "takeHistory.pin" }))).clicked() {
                                    let mut next = line.clone();
                                    next.take_history[index].pinned = !take.pinned;
                                    commands.push(Command::Update(next));
                                }
                                if ui.add(icon("☑", palette.accent_text).hint(lang.tr("takeHistory.restore"))).clicked() {
                                    let mut next = line.clone();
                                    match next.restore_take(index) {
                                        Ok(()) => commands.push(Command::Update(next)),
                                        Err(error) => self.failure(error),
                                    }
                                }
                                if ui.add(icon("", palette.danger).glyph(Glyph::Trash).stroke(palette.danger.gamma_multiply(0.55)).hint(lang.tr("takeHistory.delete"))).clicked() {
                                    let mut next = line.clone();
                                    next.take_history.remove(index);
                                    commands.push(Command::Update(next));
                                }
                            });
                        });
                    }
                });
            });
    }

    fn voice_group(&mut self, ui: &mut Ui, line: &Line, commands: &mut Vec<Command>) {
        let lang = self.prefs.locale;
        let palette = self.prefs.theme.palette();
        let editable = line.take.asset.is_some() && self.can_edit_voice(line);
        // Line preset: detach (own chain) or link one of the scene presets.
        ui.label(RichText::new(lang.tr("preset.quick.title")).size(11.0).color(palette.secondary));
        let mut presets: Vec<&Preset> = self.scene.voice_presets.values().filter(|preset| preset.role.is_none()).collect();
        presets.sort_by_key(|preset| preset.name.to_lowercase());
        let mut options = vec![lang.tr("preset.quick.detach").to_owned()];
        options.extend(presets.iter().map(|preset| {
            let modified = line.take.voice_preset_id.as_deref() == Some(preset.id.as_str()) && line.take.preset_modified == Some(true);
            format!("{}{}", preset.name, if modified { format!(" {}", lang.tr("chain.modified")) } else { String::new() })
        }));
        let current = line
            .take
            .voice_preset_id
            .as_ref()
            .and_then(|id| presets.iter().position(|preset| &preset.id == id))
            .map_or(0, |index| index + 1);
        let key = egui::Id::unique(("insp-preset", line.id));
        let mut chosen = ui.data(|data| data.get_temp::<usize>(key)).unwrap_or(current).min(options.len() - 1);
        let preset_ids: Vec<String> = presets.iter().map(|preset| preset.id.clone()).collect();
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 5.0;
            ui.add_enabled_ui(editable && self.recording.is_none(), |ui| ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let modified = line.take.preset_modified == Some(true) && line.take.voice_preset_id.is_some();
                if ui
                    .add_enabled(chosen != current || modified, CssButton::new(Kind::Outline, lang.tr("char.apply")).min_size(Vec2::new(0.0, 32.0)))
                    .clicked()
                {
                    let mut next = line.clone();
                    if chosen == 0 {
                        crate::voice::detach(&self.scene, &mut next.take);
                    } else if let Some(id) = preset_ids.get(chosen - 1) {
                        crate::voice::link(&mut next.take, id, true);
                    }
                    commands.push(Command::Update(next));
                    ui.data_mut(|data| data.remove::<usize>(key));
                }
                let width = ui.available_width().max(60.0);
                if let Some(index) = select(ui, ("insp-preset", line.id), lang.tr("preset.quick.title"), chosen, &options, Some(width)) {
                    chosen = index;
                    ui.data_mut(|data| data.insert_temp(key, index));
                }
            }));
        });
        let modified = line.take.preset_modified == Some(true) && line.take.voice_preset_id.is_some();
        let help = if modified {
            format!("{} · {}", lang.tr("chain.modified"), lang.tr("chain.localHelp"))
        } else {
            lang.tr("chain.quickHelp").to_owned()
        };
        ui.add(egui::Label::new(RichText::new(help).size(10.0).color(palette.secondary)).wrap());
        let effects = self.scene.effects_for(line, &line.take);
        ui.add(egui::Label::new(RichText::new(chain_label(lang, &effects)).size(11.0).color(palette.text)).wrap())
            .on_hover_text(chain_label(lang, &effects));
        // How the role's shared preset reaches this line.
        let role = self.scene.role_effects.get(&line.character).cloned().unwrap_or_default();
        if let Some(preset) = role.voice_preset_id.as_ref().and_then(|id| self.scene.voice_presets.get(id)) {
            let text = format!(
                "{} · {}{}",
                lang.tr(if line.take.inherit_role_effects { "chain.roleOn" } else { "chain.roleOff" }),
                preset.name,
                if role.preset_modified == Some(true) { format!(" {}", lang.tr("chain.modified")) } else { String::new() }
            );
            ui.add(egui::Label::new(RichText::new(text).size(10.0).color(palette.muted)).wrap());
        }
    }

    fn mix_group(&mut self, ui: &mut Ui, line: &Line, commands: &mut Vec<Command>) {
        let lang = self.prefs.locale;
        let palette = self.prefs.theme.palette();
        let editable = self.can_edit_take(line);
        // Only what a gesture changes waits for its end: others may edit the same take meanwhile.
        let newest = self.newest_line(line.id);
        let line = newest.as_ref().unwrap_or(line);
        let key = egui::Id::unique(("insp-mix", line.id));
        let of = (line.take.id.clone(), line.take.asset.clone());
        let mut draft = ui.data(|data| data.get_temp::<MixDraft>(key));
        // A gesture begun on another take changes nothing.
        let replaced = draft.as_ref().is_some_and(|draft| draft.take != of);
        let mut take = line.take.clone();
        if let Some(draft) = draft.as_ref().filter(|_| !replaced) {
            take.volume = draft.volume.unwrap_or(take.volume);
            take.pan = draft.pan.unwrap_or(take.pan);
        }
        let mut editing = false;
        ui.add_enabled_ui(editable, |ui| {
            for (field, label) in [(0, "clip.volume"), (1, "clip.pan")] {
                // Name, slider and value on one row.
                ui.horizontal(|ui| {
                    label_in(ui, [MIX_LABEL, 18.0], egui::Label::new(RichText::new(lang.tr(label)).size(12.0).color(palette.text)).truncate());
                    let (value, span, reset) = if field == 0 {
                        (f64::from(take.volume), 0.0..=3.0, 1.0)
                    } else {
                        (f64::from(take.pan), -1.0..=1.0, 0.0)
                    };
                    let mut next = value;
                    let width = (ui.available_width() - MIX_VALUE - 8.0).max(40.0);
                    let response = range(ui, &mut next, span, width, lang.tr(label));
                    if response.double_clicked() {
                        next = reset;
                    }
                    if (response.changed() || response.double_clicked()) && !replaced {
                        let rounded = ((next * 100.0).round() / 100.0) as f32;
                        let draft = draft.get_or_insert_with(|| MixDraft { take: of.clone(), volume: None, pan: None });
                        if field == 0 {
                            take.volume = rounded;
                            draft.volume = Some(rounded);
                        } else {
                            take.pan = rounded;
                            draft.pan = Some(rounded);
                        }
                    }
                    editing |= widgets::held(ui, &response);
                    let text = mix_value(lang, field, if field == 0 { take.volume } else { take.pan });
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        ui.label(RichText::new(text).size(11.0).color(palette.text));
                    });
                });
            }
            // Trim silence and the take shift (`.take-panel`).
            ui.horizontal_wrapped(|ui| {
                let speech = take.trim_start.zip(take.trim_end);
                ui.add_enabled_ui(speech.is_some(), |ui| {
                    let mut enabled = take.trim_enabled;
                    let response = widgets::toggle(ui, &mut enabled, lang.tr("trim"), true);
                    let hint = match speech {
                        Some((from, to)) => lang.tf("speech", &[("from", &format!("{from:.2}")), ("to", &format!("{to:.2}"))]),
                        None => lang.tr("speechMissing").to_owned(),
                    };
                    if response.on_hover_text(hint).changed() {
                        take.trim_enabled = enabled;
                    }
                });
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.spacing_mut().item_spacing.x = 4.0;
                    let base = take.recorded_start.unwrap_or(line.start);
                    let shift = take.audio_start.unwrap_or(base) - base;
                    if ui
                        .add_enabled(shift.abs() >= 0.005, CssButton::new(Kind::Icon, "⟲").padding(7.0, 2.0).size(11.0).hint(lang.tr("reset")))
                        .clicked()
                    {
                        take.audio_start = Some(base);
                    }
                    if ui.add(CssButton::new(Kind::Icon, "▶").padding(7.0, 2.0).size(11.0).hint(lang.tr("later"))).clicked() {
                        take.audio_start = Some(take.audio_start.unwrap_or(base) + 0.05);
                    }
                    ui.label(RichText::new(format!("{}s", signed(shift, 2))).font(bold(11.0)).color(palette.text))
                        .on_hover_text(lang.tr("shift"));
                    if ui.add(CssButton::new(Kind::Icon, "◀").padding(7.0, 2.0).size(11.0).hint(lang.tr("earlier"))).clicked() {
                        take.audio_start = Some(take.audio_start.unwrap_or(base) - 0.05);
                    }
                });
            });
        });
        if !editable {
            ui.label(RichText::new(lang.tr("clip.readOnly")).size(10.0).color(palette.muted));
        }
        if editing {
            if let Some(draft) = draft {
                ui.data_mut(|data| data.insert_temp(key, draft));
            }
            return;
        }
        if draft.is_some() {
            ui.data_mut(|data| data.remove::<MixDraft>(key));
        }
        if take != line.take {
            commands.push(Command::Change(Box::new(line.clone()), Line { take, ..line.clone() }));
        }
    }

    fn history_group(&mut self, ui: &mut Ui, line: &Line, commands: &mut Vec<Command>) {
        let lang = self.prefs.locale;
        let palette = self.prefs.theme.palette();
        if let Some(quality) = &line.take.quality
            && !quality.warnings.is_empty()
        {
            egui::Frame::new()
                .fill(palette.raised)
                .stroke(Stroke::new(1.0, palette.border))
                .corner_radius(10)
                .inner_margin(egui::Margin::symmetric(12, 11))
                .show(ui, |ui| {
                    for warning in &quality.warnings {
                        ui.label(RichText::new(lang.tr(&format!("quality.{warning}"))).size(11.0).color(palette.secondary));
                    }
                    if ui.add(CssButton::new(Kind::Outline, lang.tr("noise.play"))).clicked() {
                        commands.push(Command::PlayTake(line.take.clone()));
                    }
                });
        }
        let key = (self.draft_scene(), line.id);
        let draft = self.retake_drafts.get(&key).cloned();
        let changed = draft.as_ref().is_some_and(|draft| !draft.same_take(line));
        let conflict = draft.as_ref().is_some_and(|draft| draft.conflict(line));
        if changed || line.take.asset.is_none() || !self.can_moderate() {
            if let Some(draft) = draft {
                let warning = if changed { "retake.audioChanged" } else { "retake.moderatorOnly" };
                ui.label(RichText::new(lang.tr(warning)).color(palette.warning_text));
                ui.label(egui::RichText::new(&draft.text));
                if ui.add(CssButton::new(Kind::Outline, lang.tr("retake.discardDraft"))).clicked() {
                    self.set_retake_draft(key, None);
                }
            }
            return;
        }
        let mut comment = draft.as_ref().map(|d| d.text.clone()).unwrap_or_else(|| line.retake_comment.clone().unwrap_or_default());
        let mut needs = line.needs_retake;
        let toggled = widgets::toggle(ui, &mut needs, lang.tr("retake.label"), false).changed();
        ui.label(RichText::new(lang.tr("retake.comment")).size(11.0).color(palette.text));
        let response = ui.add(
            egui::TextEdit::multiline(&mut comment)
                .id(egui::Id::unique(("retake-comment", &key, &line.take.id, &line.take.asset)))
                .desired_rows(2)
                .char_limit(1000)
                .desired_width(f32::INFINITY),
        );
        if response.changed() {
            let updated = (comment != line.retake_comment.as_deref().unwrap_or_default()).then(|| {
                let mut updated = draft.clone().unwrap_or_else(|| RetakeDraft::new(line, String::new()));
                updated.text.clone_from(&comment);
                updated
            });
            self.set_retake_draft(key.clone(), updated);
        }
        if conflict {
            ui.label(RichText::new(lang.tr("retake.changed")).color(palette.warning_text));
            ui.label(line.retake_comment.as_deref().unwrap_or_default());
        }
        let save = ui.add_enabled(self.retake_drafts.contains_key(&key), CssButton::new(Kind::Outline, lang.tr("retake.save"))).clicked();
        if toggled || save {
            let next = Self::reviewed_line(line, toggled.then_some(needs), &comment);
            if conflict {
                let prompt = prompt::Prompt::confirm(lang.tr("retake.changed").into(),
                    prompt::PromptAction::ReplaceNote(key.0, Box::new(line.clone()), next.retake_comment, next.needs_retake));
                self.ask(prompt);
            } else {
                commands.push(Command::SaveNote(next));
            }
        } else if draft.is_some() && ui.add(CssButton::new(Kind::Outline, lang.tr("retake.discardDraft"))).clicked() {
            self.set_retake_draft(key, None);
        }
    }

    pub(super) fn reviewed_line(line: &Line, toggle: Option<bool>, text: &str) -> Line {
        let mut next = line.clone();
        let needs = toggle.unwrap_or(line.needs_retake || !text.trim().is_empty());
        next.needs_retake = needs;
        next.retake_comment = (needs && !text.trim().is_empty()).then(|| text.trim().to_owned());
        next
    }

    pub(super) fn set_retake_draft(&mut self, key: (String, u64), draft: Option<RetakeDraft>) {
        if let Some(draft) = draft {
            self.retake_drafts.insert(key, draft);
        } else if self.retake_drafts.remove(&key).is_none() {
            return;
        }
        self.retake_dirty.get_or_insert_with(Instant::now);
        self.ctx.request_repaint_after(SAVE_DELAY);
    }

    pub(super) fn save_retake_drafts(&mut self) {
        let path = self.data_dir.join("retake-drafts.json");
        let entries: Vec<_> = self.retake_drafts.iter().collect();
        match archive::atomic_write(&path, |file| Ok(serde_json::to_writer(file, &entries)?)) {
            Ok(()) => self.retake_dirty = None,
            Err(error) => {
                self.retake_dirty = Some(Instant::now());
                self.failure(error);
            }
        }
    }

    /// A queued guest edit was refused. Recover the editable fields without
    /// replacing a newer draft or treating a mix change as a caption edit.
    pub(super) fn restore_rejected_draft(&mut self, expected: Line, line: Line) {
        let key = (self.draft_scene(), expected.id);
        if expected.take.id == line.take.id && expected.take.asset == line.take.asset
            && expected.retake_comment != line.retake_comment && !self.retake_drafts.contains_key(&key)
        {
            self.set_retake_draft(key.clone(), Some(RetakeDraft::new(&expected, line.retake_comment.clone().unwrap_or_default())));
        }
        if expected.caption != line.caption || expected.character != line.character || expected.start != line.start || expected.end != line.end {
            self.line_drafts.entry(key).or_insert((expected, line));
        }
    }

    pub(super) fn draft_scene(&self) -> String {
        if self.guest() {
            format!("guest:{}", self.room_key())
        } else {
            format!("local:{}", self.prefs.active_scene.as_deref().unwrap_or_default())
        }
    }

    pub(super) fn has_scene_drafts(&self) -> bool {
        if self.line_drafts.is_empty() && self.retake_drafts.is_empty() {
            return false;
        }
        let scene = self.draft_scene();
        self.line_drafts.keys().chain(self.retake_drafts.keys())
            .any(|(key, id)| *key == scene && self.scene.lines.iter().any(|line| line.id == *id))
    }

    /// Only restore fields the actor changed. New audio, claims and changes to
    /// other fields must survive reopening and then saving an old draft.
    pub(super) fn line_draft(&self, line: &Line) -> (Line, Line) {
        let mut base = line.clone();
        let mut draft = line.clone();
        if let Some((original, edited)) = self.line_drafts.get(&(self.draft_scene(), line.id)) {
            if original.caption != edited.caption {
                base.caption.clone_from(&original.caption);
                draft.caption.clone_from(&edited.caption);
            }
            if original.character != edited.character {
                base.character.clone_from(&original.character);
                draft.character.clone_from(&edited.character);
            }
            if original.start != edited.start || original.end != edited.end {
                base.start = original.start;
                draft.start = edited.start;
                base.end = original.end;
                draft.end = edited.end;
            }
        }
        (base, draft)
    }

    pub(super) fn remember_line_draft(&mut self, line: &Line, base: Line, draft: Line) {
        let key = (self.draft_scene(), line.id);
        if draft == *line {
            self.line_drafts.remove(&key);
        } else {
            self.line_drafts.insert(key, (base.clone(), draft.clone()));
        }
        self.draft_base = Some(base);
        self.draft = Some(draft);
    }

    fn editing_group(&mut self, ui: &mut Ui, line: &Line, commands: &mut Vec<Command>) {
        let lang = self.prefs.locale;
        let palette = self.prefs.theme.palette();
        let (base, mut draft) = self.line_draft(line);
        let timing = self.scene.protect_timings;
        // Another participant's edit lease on this line (`editor.locked`).
        let locked_by = self
            .remote_presence
            .iter()
            .find(|(_, presence)| presence.editing.contains(&line.id))
            .map(|(name, _)| name.clone());
        egui::Frame::new()
            .fill(palette.raised)
            .stroke(Stroke::new(1.0, palette.border))
            .corner_radius(10)
            .inner_margin(egui::Margin::symmetric(14, 12))
            .show(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 7.0;
                if let Some(name) = &locked_by {
                    ui.label(RichText::new(format!("✎ {}", lang.tf("editor.locked", &[("name", name)]))).size(11.0).color(palette.warning_text));
                    ui.disable();
                }
                ui.label(RichText::new(lang.tr("editor.caption")).size(11.0).color(palette.secondary));
                ui.add(
                    egui::TextEdit::multiline(&mut draft.caption)
                        .id(egui::Id::unique(("caption", self.draft_scene(), line.id)))
                        .desired_rows(4)
                        .char_limit(2000)
                        .desired_width(f32::INFINITY),
                );
                ui.label(RichText::new(lang.tr("editor.track")).size(11.0).color(palette.secondary));
                let mut roles = self.track_order().to_vec();
                if !roles.contains(&draft.character) {
                    roles.push(draft.character.clone());
                }
                let current = roles.iter().position(|role| *role == draft.character).unwrap_or(0);
                if let Some(index) = select(ui, ("editor-character", line.id), lang.tr("editor.track"), current, &roles, Some(ui.available_width())) {
                    draft.character = roles[index].clone();
                }
                ui.columns(2, |columns| {
                    for (column, (key, value)) in [("editor.start", &mut draft.start), ("editor.end", &mut draft.end)].into_iter().enumerate() {
                        let ui = &mut columns[column];
                        ui.label(RichText::new(lang.tr(key)).size(11.0).color(palette.secondary));
                        // A line may end after the video: looking at it does not cut it.
                        ui.add_enabled(
                            !timing,
                            egui::DragValue::new(value).speed(0.01).range(0.0..=self.duration().max(0.0)).clamp_existing_to_range(false).max_decimals(3),
                        );
                    }
                });
                if draft.end <= draft.start {
                    ui.label(RichText::new(lang.tr("editor.timingOrder")).size(11.0).color(palette.danger));
                }
                if base != *line && draft != *line {
                    ui.label(RichText::new(lang.tr("editor.draftConflict")).size(11.0).color(palette.warning_text));
                }
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing.x = 6.0;
                    let width = (ui.available_width() - 190.0).max(60.0);
                    if ui
                        .add_enabled(draft != *line && draft.end > draft.start, CssButton::new(Kind::Play, lang.tr("save")).min_size(Vec2::new(width, 0.0)))
                        .clicked()
                    {
                        commands.push(Command::SaveDraft(draft.clone()));
                    }
                    if draft != *line && ui.add(CssButton::new(Kind::Outline, lang.tr("editor.resetDraft"))).clicked() {
                        draft = line.clone();
                    }
                    if ui.add(CssButton::new(Kind::Outline, lang.tr("editor.seek"))).clicked() {
                        commands.push(Command::Seek(line.start));
                    }
                    if ui
                        .add_enabled(!timing, CssButton::new(Kind::Delete, lang.tr("editor.delete")).hint(lang.tr("inspector.deleteLineKey")))
                        .clicked()
                    {
                        commands.push(Command::DeleteLine);
                    }
                });
            });
        self.remember_line_draft(line, base, draft);
    }

    fn multi_inspector(&mut self, ui: &mut Ui) {
        let lang = self.prefs.locale;
        let palette = self.prefs.theme.palette();
        let numbers = self.line_numbers();
        // Borrowed, not copied: hundreds of selected lines are shown every frame.
        let mut lines: Vec<&Line> = self.scene.lines.iter().filter(|line| self.selected.contains(&line.id)).collect();
        lines.sort_by(|a, b| a.start.total_cmp(&b.start));
        let edit = self.scene.editor_mode == EditorMode::Edit;
        let mut commands = Vec::new();
        let outer = ui.available_width();
        egui::ScrollArea::vertical().id_salt("multi-inspector").auto_shrink([false; 2]).show(ui, |ui| {
            ui.set_max_width(outer - 6.0);
            ui.spacing_mut().item_spacing.y = 8.0;
            ui.label(RichText::new(lang.tf("multi.title", &[("n", &lines.len())])).font(bold(14.0)).color(palette.text));
            let rect = ui.cursor();
            ui.painter().hline(rect.x_range(), rect.top() - 1.0, Stroke::new(1.0, palette.border));
            egui::Frame::new()
                .fill(palette.raised)
                .stroke(Stroke::new(1.0, palette.border))
                .corner_radius(6)
                .inner_margin(egui::Margin::symmetric(10, 7))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.spacing_mut().item_spacing.y = 4.0;
                    for line in lines.iter().take(6) {
                        let mut job = egui::text::LayoutJob::default();
                        let format = |font: FontId, color: Color32| egui::TextFormat { font_id: font, color, ..Default::default() };
                        job.append(&format!("#{} ", numbers.get(&line.id).copied().unwrap_or(0)), 0.0, format(bold(11.0), palette.text));
                        job.append(&format!("{} ", line.character), 0.0, format(semibold(11.0), palette.accent_text));
                        job.append(&line.caption, 0.0, format(FontId::proportional(11.0), palette.secondary));
                        job.wrap.max_rows = 1;
                        job.wrap.break_anywhere = true;
                        ui.label(job);
                    }
                    if lines.len() > 6 {
                        ui.label(RichText::new(lang.tf("multi.more", &[("n", &(lines.len() - 6))])).size(11.0).color(palette.muted));
                    }
                });
            if edit {
                let key = egui::Id::unique("multi-character");
                let mut name = ui.data(|data| data.get_temp::<String>(key)).unwrap_or_default();
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 6.0;
                    let width = (ui.available_width() - 130.0).max(60.0);
                    let response = ui.add_sized([width, 32.0], egui::TextEdit::singleline(&mut name).hint_text(lang.tr("char.placeholder")).char_limit(40).margin(Vec2::new(10.0, 7.0)));
                    if response.changed() {
                        ui.data_mut(|data| data.insert_temp(key, name.clone()));
                    }
                    if ui.add(CssButton::new(Kind::Play, lang.tr("multi.assign"))).clicked() && !name.trim().is_empty() {
                        commands.push(Command::AssignSelected(name.trim().to_owned()));
                        ui.data_mut(|data| data.remove::<String>(key));
                    }
                });
            }
            self.bulk_mix(ui, &lines, &mut commands);
            // The same size as the other actions of the panel.
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = Vec2::new(5.0, 5.0);
                let button = |kind, text: &str| CssButton::new(kind, text).padding(12.0, 6.0).size(12.0).min_size(Vec2::new(0.0, 30.0));
                if self.can_moderate() && !self.local()
                    && ui.add(button(Kind::Host, lang.tr("multi.release"))).clicked()
                {
                    commands.push(Command::ReleaseSelected);
                }
                if edit
                    && ui
                        .add_enabled(!self.scene.protect_timings, button(Kind::Delete, lang.tr("multi.delete")).hint(lang.tr("keys.delete")))
                        .clicked()
                {
                    commands.push(Command::DeleteSelected);
                }
                if ui.add(button(Kind::Outline, lang.tr("multi.clear")).hint("Esc")).clicked() {
                    commands.push(Command::Clear);
                }
            });
            ui.add(egui::Label::new(RichText::new(lang.tr("multi.hint")).size(10.0).color(palette.muted)).wrap());
        });
        let first = lines.first().map(|line| (*line).clone()).unwrap_or_default();
        for command in commands {
            self.inspector_command(command, &first);
        }
    }

    /// Clip mix and preset for several recorded lines (`clip.bulk`, `preset.bulk`).
    fn bulk_mix(&self, ui: &mut Ui, lines: &[&Line], commands: &mut Vec<Command>) {
        let lang = self.prefs.locale;
        let palette = self.prefs.theme.palette();
        let recorded: Vec<&Line> = lines.iter().copied().filter(|line| line.take.asset.is_some()).collect();
        if recorded.is_empty() {
            return;
        }
        let editable: Vec<&Line> = recorded.iter().copied().filter(|line| self.can_edit_take(line)).collect();
        let ids: Vec<u64> = editable.iter().map(|line| line.id).collect();
        // The volume and pan a guest's quick changes add up to before the host has answered.
        let wanted: BTreeSet<u64> = ids.iter().copied().collect();
        let mixes: BTreeMap<u64, [f32; 2]> =
            self.with_newest(|scene| scene.lines.iter().filter(|line| wanted.contains(&line.id)).map(|line| (line.id, [line.take.volume, line.take.pan])).collect());
        Self::section(&palette, ui, Some(lang.tr("clip.title")), |ui| {
            ui.add(egui::Label::new(RichText::new(lang.tf("clip.bulk", &[("n", &editable.len()), ("total", &recorded.len())])).size(10.0).color(palette.muted)).wrap());
            ui.add_enabled_ui(!editable.is_empty(), |ui| {
                for (field, label) in [(0, "clip.volume"), (1, "clip.pan")] {
                    let mut values = ids.iter().filter_map(|id| mixes.get(id)).map(|mix| mix[usize::from(field)]);
                    let first = values.next().unwrap_or(if field == 0 { 1.0 } else { 0.0 });
                    let mixed = values.any(|value| (value - first).abs() > 0.001);
                    let key = egui::Id::unique(("bulk-mix", field));
                    // The value being changed, for these lines only.
                    let draft = ui.data(|data| data.get_temp::<(Vec<u64>, f64)>(key)).filter(|(of, _)| *of == ids).map(|(_, value)| value);
                    let mut current = draft.unwrap_or(f64::from(first));
                    ui.horizontal(|ui| {
                        label_in(ui, [MIX_LABEL, 18.0], egui::Label::new(RichText::new(lang.tr(label)).size(12.0).color(palette.text)).truncate());
                        let span = if field == 0 { 0.0..=3.0 } else { -1.0..=1.0 };
                        let response = range(ui, &mut current, span, (ui.available_width() - MIX_VALUE - 8.0).max(40.0), lang.tr(label));
                        let changed = draft.is_some() || response.changed() || response.clicked();
                        let held = widgets::held(ui, &response);
                        if changed && held {
                            ui.data_mut(|data| data.insert_temp(key, (ids.clone(), current)));
                        }
                        // The same units as a single clip: percent and Left/Center/Right.
                        let text = if mixed && !changed { lang.tr("clip.mixed").to_owned() } else { mix_value(lang, field, current as f32) };
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            ui.label(RichText::new(text).size(11.0).color(palette.text));
                        });
                        if changed && !held {
                            ui.data_mut(|data| data.remove::<(Vec<u64>, f64)>(key));
                            let rounded = ((current * 100.0).round() / 100.0) as f32;
                            commands.push(Command::BulkMix(ids.clone(), field, rounded));
                        }
                    });
                }
                // The voice of a take belongs to whoever recorded it, not to the owner of the line.
                let voiced: Vec<&Line> = recorded.iter().copied().filter(|line| self.can_edit_voice(line)).collect();
                // One preset for every selected clip whose voice may change.
                let mut presets: Vec<&Preset> = self.scene.voice_presets.values().filter(|preset| preset.role.is_none()).collect();
                presets.sort_by_key(|preset| preset.name.to_lowercase());
                if !presets.is_empty() {
                    ui.label(RichText::new(lang.tf("preset.bulk.title", &[("n", &voiced.len()), ("total", &lines.len())])).size(11.0).color(palette.secondary));
                    let mut options = vec![lang.tr("preset.quick.detach").to_owned()];
                    options.extend(presets.iter().map(|preset| preset.name.clone()));
                    let key = egui::Id::unique("bulk-preset");
                    let mut chosen = ui.data(|data| data.get_temp::<usize>(key)).unwrap_or(0).min(options.len() - 1);
                    ui.horizontal(|ui| {
                        let width = (ui.available_width() - 90.0).max(60.0);
                        if let Some(index) = select(ui, "bulk-preset", lang.tr("preset.choose"), chosen, &options, Some(width)) {
                            chosen = index;
                            ui.data_mut(|data| data.insert_temp(key, index));
                        }
                        if ui.add_enabled(!voiced.is_empty(), CssButton::new(Kind::Outline, lang.tr("char.apply")).min_size(Vec2::new(0.0, 32.0))).clicked() {
                            let preset = (chosen > 0).then(|| presets[chosen - 1].id.clone());
                            let next: Vec<Line> = voiced
                                .iter()
                                .map(|line| (*line).clone())
                                .map(|mut line| {
                                    if let Some(id) = &preset {
                                        crate::voice::link(&mut line.take, id, true);
                                    } else {
                                        crate::voice::detach(&self.scene, &mut line.take);
                                    }
                                    line
                                })
                                .collect();
                            commands.push(Command::Bulk(next));
                        }
                    });
                    ui.add(egui::Label::new(RichText::new(lang.tr("preset.bulk.help")).size(10.0).color(palette.muted)).wrap());
                }
                // One effects workspace for every editable selected clip.
                ui.label(RichText::new(lang.tr("fx.take")).font(bold(11.0)).color(palette.secondary));
                let chains: Vec<String> = voiced
                    .iter()
                    .map(|line| format!("{:?}", crate::voice::Voice::of_take(&line.take)))
                    .collect();
                let summary = if chains.windows(2).all(|pair| pair[0] == pair[1]) {
                    voiced
                        .first()
                        .map(|line| chain_label(lang, &crate::voice::own_effects(&self.scene, &crate::voice::Voice::of_take(&line.take))))
                        .unwrap_or_default()
                } else {
                    lang.tr("clip.mixed").to_owned()
                };
                ui.add(egui::Label::new(RichText::new(summary).size(11.0).color(palette.muted)).wrap());
                if ui
                    .add_enabled(!voiced.is_empty(), CssButton::new(Kind::Outline, lang.tf("fx.configureBulk", &[("n", &voiced.len())])).padding(12.0, 6.0).size(12.0).min_size(Vec2::new(0.0, 30.0)))
                    .clicked()
                {
                    commands.push(Command::BulkEffects);
                }
            });
        });
    }

    pub(super) fn inspector_command(&mut self, command: Command, line: &Line) {
        match command {
            Command::SaveNote(next) => {
                match self.apply_edit(Edit::UpdateLine { expected: line.clone(), line: next }) {
                    Ok(()) => self.set_retake_draft((self.draft_scene(), line.id), None),
                    Err(error) => self.failure(error),
                }
            }
            Command::SaveDraft(next) => {
                match self.submit_editor_lines(&[(line, next.clone())]) {
                    Ok(()) => {
                        self.line_drafts.remove(&(self.draft_scene(), line.id));
                        self.draft = Some(next.clone());
                        self.draft_base = Some(next);
                    }
                    Err(error) => self.failure(error),
                }
            }
            Command::Update(next) => self.inspector_command(Command::Change(Box::new(line.clone()), next), line),
            Command::Change(expected, next) => {
                self.edit_room(Edit::UpdateLine { expected: *expected, line: next.clone() });
                self.draft = Some(next.clone());
                self.draft_base = Some(next);
            }
            Command::Claim { role: Some(role), release, .. } => self.edit_room(Edit::ClaimRole { role, release }),
            Command::Claim { role: None, line, release } => self.edit_room(Edit::ClaimLine { id: line, release }),
            Command::Record => self.start_recording(),
            Command::RetryTake(id) => self.retry_unsent(&id),
            Command::PlayTake(take) => self.audition(line.clone(), take),
            Command::Reference => self.reference(line),
            Command::DeleteTake => {
                let mut prompt = prompt::Prompt::confirm(self.prefs.locale.tr("confirm.delete").into(), prompt::PromptAction::DeleteTake(self.draft_scene(), Box::new(line.clone())));
                prompt.danger = true;
                self.ask(prompt);
            }
            Command::Effects => self.open_effects(FxScope::Takes(vec![line.id])),
            Command::BulkEffects => self.open_bulk_effects(),
            Command::Seek(time) => {
                self.seek(time);
                self.tl.follow = true;
            }
            Command::DeleteLine => self.delete_lines(BTreeSet::from([line.id])),
            Command::Reassign(name) => {
                let numbers = self.line_numbers();
                let prompt = prompt::Prompt::confirm(
                    self.prefs.locale.tf(
                        "assignment.confirm",
                        &[("id", &numbers.get(&line.id).copied().unwrap_or(0)), ("from", &line.character), ("to", &name)],
                    ),
                    prompt::PromptAction::Reassign(line.id, name),
                );
                self.ask(prompt);
            }
            Command::ReleaseSelected => {
                let claimed: Vec<Line> = self.scene.lines.iter().filter(|line| self.selected.contains(&line.id) && line.claimed_by.is_some()).cloned().collect();
                if self.guest() {
                    // Blind Mode may hide takes from a moderator, whose copy of the line is then
                    // not the one the host has: a release names only the line.
                    for line in claimed {
                        self.edit_room(Edit::ClaimLine { id: line.id, release: true });
                    }
                } else {
                    self.change_lines(claimed.into_iter().map(|line| Line { claimed_by: None, ..line }).collect());
                }
            }
            Command::Bulk(next) => self.change_lines(next),
            Command::BulkMix(ids, field, value) => {
                let ids: BTreeSet<u64> = ids.into_iter().collect();
                let lines: Vec<Line> = self.with_newest(|scene| scene.lines.iter().filter(|line| ids.contains(&line.id)).cloned().collect());
                let changes = lines.into_iter().map(|line| {
                    let mut next = line.clone();
                    if field == 0 { next.take.volume = value } else { next.take.pan = value }
                    (line, next)
                });
                self.replace_lines(changes.collect());
            }
            Command::Clear => {
                self.selected.clear();
                self.draft = None;
            }
            Command::DeleteSelected => {
                let ids = self.selected.clone();
                self.delete_lines(ids);
            }
            Command::AssignSelected(name) => {
                let ids: Vec<u64> = self.selected.iter().copied().collect();
                let moved = self.scene.lines.iter().filter(|line| self.selected.contains(&line.id) && line.character != name).count();
                match self.apply_edit(Edit::Scene(editor::SceneOp::SetCharacter { ids, character: name.clone() })) {
                    Ok(()) => {
                        self.refresh_draft();
                        self.overlays.toast(self.prefs.locale.tf("multi.done", &[("moved", &moved), ("name", &name)]));
                    }
                    Err(error) => self.failure(error),
                }
            }
        }
    }

    /// Replaces several lines with new versions, as one edit.
    fn change_lines(&mut self, next: Vec<Line>) {
        let mut next: BTreeMap<u64, Line> = next.into_iter().map(|line| (line.id, line)).collect();
        let changes = self.scene.lines.iter().filter_map(|expected| Some((expected.clone(), next.remove(&expected.id)?))).collect();
        self.replace_lines(changes);
    }

    /// The same for lines and their new versions.
    fn replace_lines(&mut self, mut changes: Vec<(Line, Line)>) {
        changes.retain(|(expected, line)| expected != line);
        match <[_; 1]>::try_from(changes) {
            Ok([(expected, line)]) => self.edit_room(Edit::UpdateLine { expected, line }),
            Err(changes) if changes.is_empty() => {}
            Err(changes) => self.edit_room(Edit::UpdateLines(changes)),
        }
    }
}

/// Width of the name and value columns of the volume and pan rows.
const MIX_LABEL: f32 = 72.0;
const MIX_VALUE: f32 = 56.0;

/// `100%` for volume, `Center` / `L 20` / `R 20` for pan.
fn mix_value(lang: Locale, field: u8, value: f32) -> String {
    if field == 0 {
        format!("{}%", (value * 100.0).round())
    } else {
        let pan = (value * 100.0).round() as i32;
        if pan == 0 {
            lang.tr("clip.center").to_owned()
        } else {
            lang.tf(if pan < 0 { "clip.left" } else { "clip.right" }, &[("n", &pan.abs())])
        }
    }
}

fn rgb_hex(hex: u32) -> Color32 {
    widgets::rgb(hex)
}

fn trim_float(value: f64) -> String {
    let text = format!("{value:.3}");
    text.trim_end_matches('0').trim_end_matches('.').to_owned()
}

/// `.insp-caption`: quoted line text with the accent bar on the left.
fn caption_box(ui: &mut Ui, text: &str, palette: &Palette) {
    let frame = egui::Frame::new()
        .fill(palette.control)
        .stroke(Stroke::new(1.0, palette.border_strong))
        .corner_radius(5)
        .inner_margin(egui::Margin { left: 11, right: 9, top: 8, bottom: 8 });
    let response = frame.show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.add(egui::Label::new(RichText::new(text).size(13.0).color(palette.text)).wrap());
    });
    let rect = response.response.rect;
    ui.painter().rect_filled(
        Rect::from_min_size(rect.min, Vec2::new(3.0, rect.height())),
        egui::CornerRadius { nw: 5, sw: 5, ne: 0, se: 0 },
        palette.accent,
    );
}

#[cfg(test)]
mod inspector_tests;
