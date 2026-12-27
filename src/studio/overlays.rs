//! Toasts and background operation cards (`.toast`, `#backgroundOperations`).
use super::layout::{bold, semibold};
use super::widgets::{CssButton, Kind, progress};
use super::*;
use egui::{Align, Align2, CornerRadius, Layout};

pub(super) struct Toast {
    pub(super) text: String,
    until: Instant,
    action: Option<(String, ToastAction)>,
}

/// What the button of a toast does.
#[derive(Clone, Copy)]
pub(super) enum ToastAction {
    OpenLine(u64),
    /// Opens the chat at the message with this time stamp.
    OpenChat(u64),
    Undo,
    Redo,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum OperationState {
    Running,
    Success,
    Error,
}

pub(super) struct Operation {
    pub id: u64,
    pub title: String,
    pub text: String,
    pub state: OperationState,
    pub started: Instant,
    pub finished: Option<Instant>,
    pub progress: Option<f32>,
    pub cancel: Option<Arc<AtomicBool>>,
    /// When the progress last moved (`background.quiet`).
    pub moved: Instant,
    /// The full error, shown on request (`background.details`).
    pub details: Option<String>,
    pub expanded: bool,
    /// A saved file to show in its folder (`background.reveal`).
    pub reveal: Option<std::path::PathBuf>,
}

#[derive(Default)]
pub(super) struct Overlays {
    pub toast: Option<Toast>,
    pub operations: Vec<Operation>,
    next: u64,
    installed: Option<bool>,
}

impl Overlays {
    pub(super) fn toast(&mut self, text: impl Into<String>) {
        let text = text.into();
        let seconds = (2.5 + text.chars().count() as f32 / 30.0).min(8.0);
        self.toast = Some(Toast {
            text,
            until: Instant::now() + Duration::from_secs_f32(seconds),
            action: None,
        });
    }

    /// A toast with a button that opens a line, kept for 7 seconds like the original.
    pub(super) fn toast_action(&mut self, text: String, label: String, line: u64) {
        self.toast = Some(Toast {
            text,
            until: Instant::now() + Duration::from_secs(7),
            action: Some((label, ToastAction::OpenLine(line))),
        });
    }

    /// A mention, with a button that opens the chat at it.
    pub(super) fn toast_chat(&mut self, text: String, label: String, stamp: u64) {
        self.toast = Some(Toast {
            text,
            until: Instant::now() + Duration::from_secs(7),
            action: Some((label, ToastAction::OpenChat(stamp))),
        });
    }

    /// "Undone: …" with a button that reverses it.
    pub(super) fn toast_history(&mut self, text: String, label: String, action: ToastAction) {
        self.toast = Some(Toast {
            text,
            until: Instant::now() + Duration::from_secs(6),
            action: Some((label, action)),
        });
    }

    pub(super) fn begin(&mut self, title: String, cancel: Arc<AtomicBool>) -> u64 {
        self.next += 1;
        self.operations.retain(|operation| operation.state == OperationState::Running);
        self.operations.push(Operation {
            id: self.next,
            title,
            text: String::new(),
            state: OperationState::Running,
            started: Instant::now(),
            finished: None,
            progress: Some(0.0),
            cancel: Some(cancel),
            moved: Instant::now(),
            details: None,
            expanded: false,
            reveal: None,
        });
        self.next
    }

    pub(super) fn finish(&mut self, id: u64, ok: bool, text: String) {
        if let Some(operation) = self.operations.iter_mut().find(|operation| operation.id == id) {
            operation.state = if ok {
                OperationState::Success
            } else {
                OperationState::Error
            };
            if let Some(path) = text.strip_prefix("Saved ") {
                operation.reveal = Some(path.into());
            }
            if !ok && text.chars().count() > 90 {
                operation.details = Some(text.clone());
                operation.text = text.chars().take(90).collect::<String>() + "…";
            } else {
                operation.text = text;
            }
            operation.finished = Some(Instant::now());
            operation.cancel = None;
        }
    }
}

fn clock(seconds: u64) -> String {
    format!("{}:{:02}", seconds / 60, seconds % 60)
}

impl Studio {
    /// Mirrors the active task into its operation card and draws all overlays.
    pub(super) fn overlays(&mut self, ctx: &Context) {
        let lang = self.prefs.locale;
        let palette = self.prefs.theme.palette();
        // Keep the running card in step with the task.
        match (&self.task, self.operation) {
            (Some(task), Some(id)) => {
                if let Some(operation) = self
                    .overlays
                    .operations
                    .iter_mut()
                    .find(|operation| operation.id == id)
                {
                    if operation.progress != Some(task.progress) {
                        operation.moved = Instant::now();
                    }
                    operation.progress = Some(task.progress);
                    let percent = (task.progress * 100.0).round();
                    if matches!(task.description, TaskLabel::VerifyingMove { .. }) {
                        operation.cancel = None;
                    }
                    operation.text = if matches!(task.description, TaskLabel::Moving { .. } | TaskLabel::VerifyingMove { .. }) {
                        task.description.text(lang)
                    } else if let TaskLabel::Import(stage) = task.description {
                        let key = match stage {
                            import::Stage::Video => "proxy.compressing",
                            import::Stage::Audio => "proxy.audioProgress",
                            import::Stage::Saving => "proxy.saving",
                        };
                        lang.tf(key, &[("percent", &percent)])
                    } else if task.progress <= 0.0 {
                        String::new()
                    } else {
                        format!("{percent}%")
                    };
                }
            }
            (Some(task), None) => {
                let title = task.description.text(lang);
                let id = self.overlays.begin(title, task.cancel.clone());
                if matches!(task.description, TaskLabel::VerifyingMove { .. })
                    && let Some(operation) = self.overlays.operations.iter_mut().find(|item| item.id == id)
                {
                    operation.cancel = None;
                }
                self.operation = Some(id);
            }
            (None, Some(id)) => {
                let text = if self.error {
                    self.status.clone()
                } else {
                    lang.tr("exportProgress.done").to_owned()
                };
                let text = if self.status.is_empty() {
                    text
                } else {
                    self.status.clone()
                };
                self.overlays.finish(id, !self.error, text);
                self.operation = None;
            }
            (None, None) => {}
        }

        let screen = ctx.content_rect();
        if !self.overlays.operations.is_empty() {
            let width = 320.0_f32.min(screen.width() - 24.0);
            let mut close = None;
            let mut expand = None;
            let mut abandon = false;
            egui::Area::new(egui::Id::unique("background-operations"))
                .order(egui::Order::Foreground)
                .fixed_pos(Pos2::new(screen.right() - width - 12.0, screen.top() + panels::HEADER + 8.0))
                .show(ctx, |ui| {
                    ui.set_width(width);
                    ui.spacing_mut().item_spacing.y = 8.0;
                    for operation in &self.overlays.operations {
                        let border = match operation.state {
                            OperationState::Running => palette.border,
                            OperationState::Success => palette.success,
                            OperationState::Error => palette.warning_text,
                        };
                        egui::Frame::new()
                            .fill(palette.raised)
                            .stroke(Stroke::new(1.0, border))
                            .corner_radius(6)
                            .inner_margin(egui::Margin::symmetric(12, 10))
                            .shadow(egui::Shadow {
                                offset: [0, 6],
                                blur: 20,
                                spread: 0,
                                color: Color32::from_black_alpha(51),
                            })
                            .show(ui, |ui| {
                                ui.set_width(width - 24.0);
                                ui.horizontal(|ui| {
                                    ui.label(
                                        RichText::new(&operation.title)
                                            .font(bold(12.0))
                                            .color(palette.text),
                                    );
                                    if operation.state != OperationState::Running {
                                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                            if ui
                                                .add(CssButton::new(Kind::Outline, "×").padding(8.0, 4.0).size(11.0))
                                                .on_hover_text(lang.tr("close"))
                                                .clicked()
                                            {
                                                close = Some(operation.id);
                                            }
                                        });
                                    }
                                });
                                let text = operation.text.clone();
                                if !text.is_empty() {
                                    ui.add_space(2.0);
                                    ui.add(
                                        egui::Label::new(RichText::new(text).size(12.0).color(
                                            if operation.state == OperationState::Error {
                                                palette.warning_text
                                            } else {
                                                palette.text
                                            },
                                        ))
                                        .wrap(),
                                    );
                                }
                                if operation.state == OperationState::Running {
                                    progress(ui, ui.available_width(), operation.progress.unwrap_or(0.0), None);
                                }
                                let elapsed = operation
                                    .finished
                                    .unwrap_or_else(Instant::now)
                                    .duration_since(operation.started)
                                    .as_secs();
                                let quiet = operation.moved.elapsed().as_secs();
                                let mut time = lang.tf("exportProgress.elapsed", &[("time", &clock(elapsed))]);
                                if operation.state == OperationState::Running && quiet >= 15 {
                                    time = format!("{time} · {}", lang.tf("background.quiet", &[("seconds", &quiet)]));
                                }
                                ui.label(RichText::new(time).size(11.0).color(palette.secondary));
                                if operation.expanded
                                    && let Some(details) = &operation.details
                                {
                                    ui.add(egui::Label::new(RichText::new(details).size(11.0).color(palette.secondary)).wrap().selectable(true));
                                }
                                ui.horizontal_wrapped(|ui| {
                                    let button = |text: &str| CssButton::new(Kind::Outline, text).padding(8.0, 4.0).size(11.0);
                                    if operation.details.is_some() && ui.add(button(lang.tr("background.details"))).clicked() {
                                        expand = Some(operation.id);
                                    }
                                    if let Some(cancel) = &operation.cancel
                                        && ui.add(button(lang.tr("background.cancel"))).clicked()
                                    {
                                        // Canceling again lets go of a task whose job no longer answers.
                                        abandon = cancel.swap(true, Ordering::Relaxed);
                                    }
                                    if let Some(path) = &operation.reveal
                                        && ui.add(button(lang.tr("background.reveal"))).clicked()
                                    {
                                        crate::desktop::reveal(path);
                                    }
                                });
                            });
                    }
                });
            if let Some(id) = close {
                self.overlays.operations.retain(|operation| operation.id != id);
            }
            if abandon {
                self.diagnostic_log.finish("cancelled");
                self.task = None;
                if let Some(id) = self.operation.take() {
                    self.overlays.finish(id, false, lang.tr("background.cancelled").to_owned());
                }
                self.workspace_moving = false;
                self.launch_after_open = false;
                self.dialogs.importing_form = false;
            }
            if let Some(id) = expand
                && let Some(operation) = self.overlays.operations.iter_mut().find(|operation| operation.id == id)
            {
                operation.expanded = !operation.expanded;
            }
            if self.task.is_some() {
                ctx.request_repaint_after(Duration::from_millis(250));
            }
        }

        if let Some(release) = self.release.clone() {
            let version = release.version.clone();
            // Read the setup manifest once per studio, not once per frame.
            let installable = release.setup.is_some()
                && *self.overlays.installed.get_or_insert_with(|| {
                    std::env::current_exe().is_ok_and(|exe| crate::install::is_installed(&exe))
                });
            let mut install = false;
            let mut close = false;
            egui::Area::new(egui::Id::unique("app-update-banner"))
                .order(egui::Order::Foreground)
                .anchor(Align2::RIGHT_BOTTOM, Vec2::new(-18.0, -18.0))
                .show(ctx, |ui| {
                    egui::Frame::new()
                        .fill(if palette.light { palette.panel } else { widgets::rgb(0x191329) })
                        .stroke(Stroke::new(1.0, palette.accent.gamma_multiply(0.65)))
                        .corner_radius(10)
                        .inner_margin(13)
                        .shadow(egui::Shadow { offset: [0, 10], blur: 30, spread: 0, color: Color32::from_black_alpha(115) })
                        .show(ui, |ui| {
                            ui.set_width(364.0);
                            ui.horizontal(|ui| {
                                ui.label(RichText::new("⬇").size(21.0).color(palette.accent_text));
                                ui.vertical(|ui| {
                                    ui.label(RichText::new(lang.tr("desktop.update.title")).font(bold(13.0)).color(palette.text));
                                    ui.label(RichText::new(lang.tf("desktop.update.version", &[("version", &version)])).size(11.0).color(palette.secondary));
                                    ui.horizontal(|ui| {
                                        if installable
                                            && ui
                                                .add_enabled(self.task.is_none(), CssButton::new(Kind::Accent, lang.tr("task.installUpdate")).padding(9.0, 6.0).size(11.0))
                                                .clicked()
                                        {
                                            install = true;
                                        }
                                        let kind = if installable { Kind::Outline } else { Kind::Accent };
                                        if ui.add(CssButton::new(kind, lang.tr("desktop.update.download")).padding(9.0, 6.0).size(11.0)).clicked() {
                                            ui.ctx().open_url(egui::OpenUrl::new_tab("https://github.com/dmbai009/dubline-2/releases/latest"));
                                        }
                                        if ui.add(CssButton::new(Kind::Outline, lang.tr("desktop.update.later")).padding(9.0, 6.0).size(11.0)).clicked() {
                                            close = true;
                                        }
                                    });
                                });
                            });
                        });
                });
            if install {
                self.download_update();
            }
            if close {
                self.prefs.dismissed_update = version;
                self.release = None;
                let _ = self.save_prefs();
            }
        }
        self.unsent_takes(ctx);
        if let Some(toast) = &self.overlays.toast {
            if Instant::now() >= toast.until {
                self.overlays.toast = None;
            } else {
                let text = toast.text.clone();
                let action = toast.action.clone();
                let mut open = None;
                let area = egui::Area::new(egui::Id::unique("dubline-toast"))
                    .order(egui::Order::Tooltip)
                    .anchor(Align2::CENTER_BOTTOM, Vec2::new(0.0, -28.0))
                    .show(ctx, |ui| {
                        egui::Frame::new()
                            .fill(palette.panel)
                            .stroke(Stroke::new(1.0, palette.border_strong))
                            .corner_radius(CornerRadius::same(99))
                            .inner_margin(egui::Margin::symmetric(16, 10))
                            .shadow(egui::Shadow { offset: [0, 10], blur: 30, spread: 0, color: Color32::from_black_alpha(115) })
                            .show(ui, |ui| {
                                ui.set_max_width((screen.width() * 0.9 - 32.0).max(100.0));
                                ui.horizontal(|ui| {
                                    ui.add(egui::Label::new(RichText::new(text).font(semibold(13.0)).color(palette.text)).wrap());
                                    if let Some((label, kind)) = &action {
                                        let button = match kind {
                                            ToastAction::OpenLine(_) | ToastAction::OpenChat(_) => CssButton::new(Kind::Record, label.clone()),
                                            _ => CssButton::new(Kind::Outline, label.clone()),
                                        };
                                        if ui.add(button.padding(10.0, 3.0)).clicked() {
                                            open = Some(*kind);
                                        }
                                    }
                                });
                            });
                    });
                let _ = area;
                match open {
                    Some(ToastAction::OpenLine(line)) => {
                        self.overlays.toast = None;
                        self.reveal_line(line);
                    }
                    Some(ToastAction::OpenChat(stamp)) => {
                        self.overlays.toast = None;
                        self.open_target(super::notify::Target::Chat(stamp));
                    }
                    Some(ToastAction::Undo) => self.undo_edit(false),
                    Some(ToastAction::Redo) => self.undo_edit(true),
                    None => {}
                }
                ctx.request_repaint_after(Duration::from_millis(200));
            }
        }
    }

    /// Takes that are not on their line: held by the room, recovered after a crash, or
    /// waiting for a room that is not open. Each can be sent again, exported or discarded.
    fn unsent_takes(&mut self, ctx: &Context) {
        let room = self.room_sessions.1.clone();
        let shown: Vec<crate::recovery::PendingTake> = self
            .pending
            .items()
            .iter()
            .filter(|item| item.held.is_some() || !self.guest() || !item.belongs_to(room.as_deref(), &self.invite_input))
            .cloned()
            .collect();
        if shown.is_empty() {
            return;
        }
        let lang = self.prefs.locale;
        let palette = self.prefs.theme.palette();
        let mut retry = None;
        let mut export = None;
        let mut place: Option<(String, String, f64)> = None;
        let mut discard = None;
        let mut toggle = false;
        egui::Area::new(egui::Id::unique("unsent-takes"))
            .order(egui::Order::Foreground)
            .anchor(Align2::LEFT_BOTTOM, Vec2::new(18.0, -18.0))
            .show(ctx, |ui| {
                egui::Frame::new()
                    .fill(palette.raised)
                    .stroke(Stroke::new(1.0, palette.warning_text.gamma_multiply(0.6)))
                    .corner_radius(8)
                    .inner_margin(egui::Margin::symmetric(12, 9))
                    .show(ui, |ui| {
                        let title = format!("{} · {}", lang.tr("unsent.title"), shown.len());
                        let arrow = if self.unsent_open { "▾" } else { "▸" };
                        if ui
                            .add(egui::Label::new(RichText::new(format!("{arrow} {title}")).font(bold(12.0)).color(palette.warning_text)).sense(Sense::click()))
                            .clicked()
                        {
                            toggle = true;
                        }
                        if !self.unsent_open {
                            return;
                        }
                        ui.set_max_width(360.0);
                        // An area anchored to the bottom offers little height of its own.
                        let height = (shown.len() as f32 * 96.0).min(300.0);
                        egui::ScrollArea::vertical().max_height(height).min_scrolled_height(height).show(ui, |ui| {
                            for item in &shown {
                                ui.separator();
                                let mut caption: String = item.caption.chars().take(60).collect();
                                if let Some(clip) = &item.clip {
                                    caption = format!("{} · {:.1} s", super::timeline::clock_text(clip.start), clip.length());
                                }
                                let name = if item.character.is_empty() { format!("#{}", item.line) } else { item.character.clone() };
                                ui.label(RichText::new(format!("{name} · {}", local_date(item.recorded_at))).font(semibold(11.0)).color(palette.text));
                                if !caption.is_empty() {
                                    ui.add(egui::Label::new(RichText::new(caption).size(11.0).color(palette.secondary)).wrap());
                                }
                                let reason = match item.held.as_deref() {
                                    Some(key) if key.starts_with("unsent.") => lang.tr(key).to_owned(),
                                    Some(reason) => reason.to_owned(),
                                    None => lang.tr("unsent.waiting").to_owned(),
                                };
                                ui.add(egui::Label::new(RichText::new(reason).size(10.0).color(palette.warning_text)).wrap());
                                ui.horizontal_wrapped(|ui| {
                                    let button = |text: &str| CssButton::new(Kind::Outline, text).padding(8.0, 4.0).size(11.0);
                                    let label = if self.guest() { lang.tr("unsent.retry") } else { lang.tr("unsent.place") };
                                    let actionable = self.unsent_actionable(item) && self.upload_in_flight.is_none() && self.recording.is_none();
                                    let response = ui.add_enabled(actionable, button(label));
                                    if response.clicked() {
                                        retry = Some(item.upload_id.clone());
                                    }
                                    if !actionable {
                                        response.on_disabled_hover_text(lang.tr("unsent.otherScene"));
                                    }
                                    // A Free recording can go anywhere: at the playhead on a track of
                                    // the person's choice, in the nearest gap that fits it.
                                    if let Some(clip) = &item.clip
                                        && self.scene.free()
                                    {
                                        let tracks: Vec<crate::model::FreeTrack> = crate::free::live_tracks(&self.scene)
                                            .filter(|track| track.claimed_by.as_deref().is_none_or(|holder| holder == self.prefs.name))
                                            .cloned()
                                            .collect();
                                        let enabled = self.upload_in_flight.is_none() && self.recording.is_none() && !tracks.is_empty();
                                        ui.add_enabled_ui(enabled, |ui| {
                                            ui.menu_button(RichText::new(format!("{} ▾", lang.tr("unsent.placeHere"))).size(11.0), |ui| {
                                                for track in &tracks {
                                                    if ui.button(&track.name).clicked() {
                                                        let spans: Vec<(f64, f64)> = crate::free::clips_on(&self.scene, &track.id).map(|other| (other.start, other.end())).collect();
                                                        let at = self.transport.position;
                                                        let start = at + super::timeline::free::free_shift(&[(at, clip.length(), spans)], 0.0);
                                                        place = Some((item.upload_id.clone(), track.id.clone(), start));
                                                        ui.close();
                                                    }
                                                }
                                            });
                                        });
                                    }
                                    if ui.add(button(lang.tr("unsent.export"))).clicked() {
                                        export = Some(item.upload_id.clone());
                                    }
                                    if ui.add(button(lang.tr("unsent.discard"))).clicked() {
                                        discard = Some(item.upload_id.clone());
                                    }
                                });
                            }
                        });
                    });
            });
        if toggle {
            self.unsent_open = !self.unsent_open;
        }
        if let Some(id) = retry {
            self.retry_unsent(&id);
        }
        if let Some((id, track, start)) = place {
            self.place_unsent_clip(&id, track, start);
        }
        if let Some(id) = export {
            self.export_unsent(&id);
        }
        if let Some(id) = discard {
            let mut prompt = prompt::Prompt::confirm(lang.tr("unsent.discardConfirm").into(), prompt::PromptAction::DiscardTake(id));
            prompt.danger = true;
            self.ask(prompt);
        }
    }
}

#[cfg(test)]
mod notice_tests;
