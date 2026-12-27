//! The compact confirmation and text dialog of the original (`dialog.text-prompt`).
use super::layout::semibold;
use super::widgets::{CssButton, Kind};
use super::*;

#[derive(Clone, Debug, PartialEq)]
pub(super) enum PromptAction {
    RandomCast,
    ResetRoles,
    WatchStart,
    RenameRole(String),
    DeleteRole(String),
    AddRole,
    RemoveBacking,
    DeleteTake(String, Box<Line>),
    Reassign(u64, String),
    /// Delete a non-empty track: move its lines (`choices`) or trash them.
    DeleteTrack(String),
    TrashTrack(String),
    PurgeTrash(Vec<u64>),
    ForcePause,
    RenameScene(String),
    DeleteScene(String),
    CloseAnyway,
    /// Install the downloaded update although something is unfinished.
    InstallUpdate(PathBuf),
    ClearData,
    Fx(super::effects::FxPrompt),
    /// Save the project although some participants are not ready (third: check again).
    SaveAnyway(Option<PathBuf>),
    /// Export with (confirm) or without (cancel) the takes hidden by Blind Mode.
    ExportBlind(Option<super::dialogs::VideoExport>, bool, bool),
    /// Forget an unsent take (by upload id); its recording goes to the recycle folder.
    DiscardTake(String),
    /// Work from a folder that already holds Dubline projects, without copying.
    UseWorkspace(std::path::PathBuf),
    /// Mark a line for a retake with an optional note (timeline menu).
    RetakeNote(String, Box<Line>),
    ReplaceNote(String, Box<Line>, Option<String>, bool),
    /// Play a line's Original from the Background (its asset), which may hold only music.
    ReferenceBacking(u64, String),
    /// Rename a Free track (by id).
    RenameFreeTrack(String),
    /// Move a Free track and its clips to the trash.
    TrashFreeTrack(String),
    /// Remove a trashed Free track and its clips for good.
    PurgeFreeTrack(String),
}

impl PromptAction {
    /// Whether the answer changes or names something of the scene the question was asked in,
    /// without checking that it is still open.
    pub(super) fn about_scene(&self) -> bool {
        matches!(
            self,
            PromptAction::RandomCast
                | PromptAction::ResetRoles
                | PromptAction::RenameRole(_)
                | PromptAction::DeleteRole(_)
                | PromptAction::AddRole
                | PromptAction::RemoveBacking
                | PromptAction::Reassign(..)
                | PromptAction::DeleteTrack(_)
                | PromptAction::TrashTrack(_)
                | PromptAction::PurgeTrash(_)
                | PromptAction::Fx(_)
                | PromptAction::ExportBlind(..)
                | PromptAction::ReferenceBacking(..)
                | PromptAction::RenameFreeTrack(_)
                | PromptAction::TrashFreeTrack(_)
                | PromptAction::PurgeFreeTrack(_)
        )
    }
}

pub(super) struct Prompt {
    pub title: String,
    /// `None` asks for confirmation, `Some` edits text.
    pub text: Option<String>,
    /// Give a newly shown field the focus once, then let Tab reach the buttons.
    pub(super) focus_text: bool,
    pub max: usize,
    pub danger: bool,
    pub confirm_key: &'static str,
    pub cancel_key: &'static str,
    /// An extra answer between cancel and confirm (e.g. "Do not save").
    pub third: Option<&'static str>,
    pub action: PromptAction,
    /// Destination choices for track deletion; the last entry creates a new track.
    pub choices: Option<(Vec<String>, usize)>,
}

impl Prompt {
    pub(super) fn confirm(title: String, action: PromptAction) -> Self {
        Self {
            title,
            text: None,
            focus_text: true,
            max: 40,
            danger: false,
            confirm_key: "dialog.confirm",
            cancel_key: "dialog.cancel",
            third: None,
            action,
            choices: None,
        }
    }
}

impl Studio {
    pub(super) fn ask(&mut self, prompt: Prompt) {
        self.prompt = Some(prompt);
    }

    pub(super) fn prompt_dialog(&mut self, ctx: &Context) {
        let Some(prompt) = &mut self.prompt else {
            return;
        };
        let lang = self.prefs.locale;
        let palette = self.prefs.theme.palette();
        let width = 420.0_f32.min(ctx.content_rect().width() * 0.9);
        let mut result = None;
        let mut trash_track: Option<String> = None;
        let mut third = false;
        let modal = egui::Modal::new(egui::Id::unique("text-prompt"))
            .backdrop_color(Color32::from_black_alpha(153))
            .frame(
                egui::Frame::new()
                    .fill(palette.panel)
                    .stroke(Stroke::new(1.0, palette.border))
                    .corner_radius(12)
                    .inner_margin(24),
            )
            .show(ctx, |ui| {
                ui.set_width(width - 48.0);
                ui.spacing_mut().item_spacing.y = 16.0;
                ui.add(
                    egui::Label::new(
                        RichText::new(&prompt.title)
                            .font(FontId::proportional(13.0))
                            .color(palette.text),
                    )
                    .wrap(),
                );
                let mut submit = false;
                let mut new_track = true;
                let optional = matches!(prompt.action, PromptAction::RetakeNote(..));
                if let Some((choices, chosen)) = &mut prompt.choices {
                    ui.label(RichText::new(lang.tr("track.destination")).size(12.0).color(palette.secondary));
                    if let Some(index) = widgets::select(ui, "track-destination", lang.tr("track.destination"), *chosen, choices, Some(ui.available_width())) {
                        *chosen = index;
                    }
                    new_track = *chosen + 1 == choices.len();
                }
                if let Some(text) = prompt.text.as_mut().filter(|_| new_track) {
                    let response = ui.add_sized(
                        [ui.available_width(), 34.0],
                        egui::TextEdit::singleline(text)
                            .char_limit(prompt.max)
                            .margin(Vec2::new(10.0, 8.0))
                            .font(semibold(12.0)),
                    );
                    submit |= response.lost_focus()
                        && ui.input(|input| input.key_pressed(egui::Key::Enter));
                    if prompt.focus_text || (submit && !optional && text.trim().is_empty()) {
                        response.request_focus();
                    }
                    prompt.focus_text = false;
                } else {
                    prompt.focus_text = true;
                }
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing.x = 6.0;
                    if ui.add(CssButton::new(Kind::Outline, lang.tr(prompt.cancel_key))).clicked() {
                        result = Some(false);
                    }
                    if let Some(key) = prompt.third
                        && ui.add(CssButton::new(Kind::Outline, lang.tr(key))).clicked()
                    {
                        third = true;
                        result = Some(false);
                    }
                    let kind = if prompt.danger { Kind::Delete } else { Kind::Play };
                    let key = if prompt.text.is_some() && prompt.confirm_key == "dialog.confirm" {
                        "save"
                    } else {
                        prompt.confirm_key
                    };
                    let valid = !new_track || optional || prompt.text.as_ref().is_none_or(|text| !text.trim().is_empty());
                    if ui.add_enabled(valid, CssButton::new(kind, lang.tr(key))).clicked() || submit && valid {
                        result = Some(true);
                    }
                    if let PromptAction::DeleteTrack(role) = &prompt.action
                        && ui
                            .add_enabled(!self.scene.protect_timings, CssButton::new(Kind::Delete, lang.tr("track.trash")))
                            .clicked()
                    {
                        trash_track = Some(role.clone());
                    }
                });
            });
        if let Some(role) = trash_track {
            self.prompt = None;
            let lines: Vec<&Line> = self.scene.lines.iter().filter(|line| line.character == role).collect();
            let takes = lines.iter().filter(|line| line.take.asset.is_some()).count();
            let mut confirm = Prompt::confirm(
                lang.tf("track.trashConfirm", &[("n", &lines.len()), ("m", &takes)]),
                PromptAction::TrashTrack(role),
            );
            confirm.danger = true;
            self.ask(confirm);
            return;
        }
        if modal.should_close() && result.is_none() {
            result = Some(false);
        }
        let Some(accepted) = result else {
            return;
        };
        let prompt = self.prompt.take().expect("prompt is open");
        self.answer(prompt, accepted, third);
    }

    /// Carries out what the person answered to `prompt` (`third`: the extra answer).
    pub(super) fn answer(&mut self, prompt: Prompt, accepted: bool, third: bool) {
        if let PromptAction::Fx(action) = prompt.action {
            let choice = if accepted { 1 } else if third { 2 } else { 0 };
            self.fx_prompt(action, choice, prompt.text.unwrap_or_default());
            return;
        }
        if let PromptAction::SaveAnyway(path) = prompt.action {
            if accepted || third {
                self.save_project_to(path, accepted);
            }
            return;
        }
        if let PromptAction::ExportBlind(video, stems, selected) = prompt.action {
            if accepted || third {
                self.export_media_with(video, stems, selected, accepted);
            }
            return;
        }
        if !accepted {
            return;
        }
        let text = prompt.text.clone().unwrap_or_default();
        let name = text.trim().chars().take(40).collect::<String>();
        let destination = prompt
            .choices
            .as_ref()
            .filter(|(choices, chosen)| chosen + 1 < choices.len())
            .map(|(choices, chosen)| choices[*chosen].clone())
            .unwrap_or_else(|| name.clone());
        match prompt.action {
            PromptAction::DeleteTrack(role) => {
                self.scene_op(editor::SceneOp::DeleteTrack { role, transfer: Some(destination) });
            }
            PromptAction::TrashTrack(role) => {
                self.scene_op(editor::SceneOp::DeleteTrack { role, transfer: None });
            }
            PromptAction::PurgeTrash(ids) => {
                self.scene_op(editor::SceneOp::PurgeLines(ids));
            }
            PromptAction::RenameFreeTrack(track) => {
                if !name.is_empty() {
                    self.free_edit(crate::free::FreeOp::RenameTrack { track, name });
                }
            }
            PromptAction::TrashFreeTrack(track) => {
                self.free_edit(crate::free::FreeOp::DeleteTrack { track });
            }
            PromptAction::PurgeFreeTrack(track) => {
                self.free_edit(crate::free::FreeOp::PurgeTrack { track });
            }
            PromptAction::RenameRole(role) => {
                if !name.is_empty() {
                    self.scene_op(editor::SceneOp::RenameTrack { from: role.clone(), to: name.clone() });
                    if self.selected_role.as_deref() == Some(role.as_str()) {
                        self.selected_role = Some(name);
                    }
                }
            }
            // Lines that came to the track since the question need the one about their fate.
            PromptAction::DeleteRole(role) if self.scene.lines.iter().any(|line| line.character == role) => {
                self.ask_role_deletion(role);
            }
            PromptAction::DeleteRole(role) => {
                self.scene_op(editor::SceneOp::DeleteTrack { role, transfer: None });
            }
            PromptAction::AddRole => {
                if !name.is_empty() {
                    self.scene_op(editor::SceneOp::AddTrack(name));
                }
            }
            PromptAction::RemoveBacking => self.edit_room(Edit::SetBacking(None)),
            PromptAction::DeleteTake(scene, expected) => {
                if scene == self.draft_scene() && self.scene.lines.iter().any(|line| line == expected.as_ref()) {
                    let mut next = (*expected).clone();
                    next.take = Take::default();
                    next.needs_retake = false;
                    next.retake_comment = None;
                    self.edit_room(Edit::UpdateLine { expected: *expected, line: next.clone() });
                    self.draft = Some(next);
                } else {
                    self.failure(RoomError::Conflict.into());
                }
            }
            PromptAction::Reassign(id, character) => {
                self.scene_op(editor::SceneOp::SetCharacter { ids: vec![id], character });
                self.refresh_draft();
                self.tl.follow = true;
            }
            PromptAction::ReplaceNote(scene, expected, comment, needs) => {
                if scene == self.draft_scene() && self.scene.lines.iter().any(|line| line == expected.as_ref()) {
                    let next = Self::reviewed_line(&expected, Some(needs), comment.as_deref().unwrap_or_default());
                    self.inspector_command(super::inspector::Command::SaveNote(next), &expected);
                } else {
                    self.failure(RoomError::Conflict.into());
                }
            }
            PromptAction::RetakeNote(scene, expected) => {
                if scene == self.draft_scene() && self.scene.lines.iter().any(|line| line == expected.as_ref()) {
                    let next = Self::reviewed_line(&expected, Some(true), &text);
                    self.inspector_command(super::inspector::Command::Update(next), &expected);
                } else {
                    if !text.trim().is_empty() && !self.retake_drafts.contains_key(&(scene.clone(), expected.id)) {
                        self.set_retake_draft((scene, expected.id), Some(inspector::RetakeDraft::new(&expected, text)));
                    }
                    self.failure(RoomError::Conflict.into());
                }
            }
            PromptAction::ReferenceBacking(id, asset) => {
                self.reference_backing.insert(asset);
                if let Some(line) = self.scene.lines.iter().find(|line| line.id == id).cloned() {
                    self.reference(&line);
                }
            }
            PromptAction::RandomCast => self.edit_room(Edit::RandomCast),
            PromptAction::ForcePause => self.edit_room(Edit::ForcePause),
            PromptAction::CloseAnyway => {
                self.close_confirmed = true;
                self.stop_recording();
                self.ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
            PromptAction::InstallUpdate(setup) => {
                self.stop_recording();
                self.install_update(&setup);
            }
            PromptAction::ClearData => self.clear_all_data(),
            PromptAction::DiscardTake(id) => {
                self.pending.remove(&id);
            }
            PromptAction::UseWorkspace(dir) => {
                if let Err(error) = self.use_workspace(dir) {
                    let lang = self.prefs.locale;
                    self.failure(anyhow::anyhow!(lang.tf("storage.error.io", &[("message", &format!("{error:#}"))])));
                }
            }
            PromptAction::Fx(_) | PromptAction::ExportBlind(..) | PromptAction::SaveAnyway(_) => {}
            PromptAction::RenameScene(id) => {
                let title = text.trim().to_owned();
                if !title.is_empty() {
                    if self.prefs.active_scene.as_deref() == Some(id.as_str()) {
                        self.edit_room(Edit::SetTitle(title));
                    } else if let Err(error) = self.library.read(&id).and_then(|mut document| {
                        document.scene.title = title;
                        self.library.save(&id, &document.scene, &document.trash)
                    }) {
                        self.failure(error);
                    }
                    self.refresh_library();
                }
            }
            PromptAction::DeleteScene(id) => {
                if self.prefs.active_scene.as_deref() != Some(id.as_str()) {
                    match self.library.delete(&id) {
                        Ok(()) => {
                            self.refresh_library();
                            self.collect_garbage();
                        }
                        Err(error) => self.failure(error),
                    }
                }
            }
            PromptAction::ResetRoles => self.edit_room(Edit::ResetClaims),
            PromptAction::WatchStart => {
                self.stop();
                self.edit_room(Edit::WatchStart {
                    position: 0.0,
                    rate: 1.0,
                });
            }
        }
    }
}

#[cfg(test)]
mod answer_tests;
