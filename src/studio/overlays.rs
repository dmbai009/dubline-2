//! Toasts and background operation cards (`.toast`, `#backgroundOperations`).
use super::layout::{bold, semibold};
use super::widgets::{CssButton, Kind, progress};
use super::*;
use egui::{Align, Align2, CornerRadius, Layout};

pub(super) struct Toast {
    text: String,
    until: Instant,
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
}

#[derive(Default)]
pub(super) struct Overlays {
    pub toast: Option<Toast>,
    pub operations: Vec<Operation>,
    next: u64,
}

impl Overlays {
    pub(super) fn toast(&mut self, text: impl Into<String>) {
        let text = text.into();
        let seconds = (2.5 + text.chars().count() as f32 / 30.0).min(8.0);
        self.toast = Some(Toast {
            text,
            until: Instant::now() + Duration::from_secs_f32(seconds),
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
            operation.text = text;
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
                    operation.progress = Some(task.progress);
                }
            }
            (Some(task), None) => {
                let title = lang.t(&task.description).to_owned();
                self.operation = Some(self.overlays.begin(title, task.cancel.clone()));
            }
            (None, Some(id)) => {
                let text = if self.error {
                    self.status.clone()
                } else {
                    lang.tr("exportProgress.done").to_owned()
                };
                let text = if self.status.is_empty() || self.status == "Ready" {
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
                                let text = match operation.state {
                                    OperationState::Running => lang.tr("background.running").to_owned(),
                                    _ => operation.text.clone(),
                                };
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
                                ui.label(
                                    RichText::new(lang.tf("exportProgress.elapsed", &[("time", &clock(elapsed))]))
                                        .size(11.0)
                                        .color(palette.secondary),
                                );
                                if let Some(cancel) = &operation.cancel
                                    && ui
                                        .add(CssButton::new(Kind::Outline, lang.tr("background.cancel")).padding(8.0, 4.0).size(11.0))
                                        .clicked()
                                {
                                    cancel.store(true, Ordering::Relaxed);
                                }
                            });
                    }
                });
            if let Some(id) = close {
                self.overlays.operations.retain(|operation| operation.id != id);
            }
            if self.task.is_some() {
                ctx.request_repaint_after(Duration::from_millis(250));
            }
        }

        if let Some(toast) = &self.overlays.toast {
            if Instant::now() >= toast.until {
                self.overlays.toast = None;
            } else {
                let galley = ctx.fonts_mut(|fonts| {
                    fonts.layout(
                        toast.text.clone(),
                        semibold(13.0),
                        palette.text,
                        (screen.width() * 0.9 - 32.0).max(100.0),
                    )
                });
                let size = galley.size() + Vec2::new(32.0, 20.0);
                let rect = Rect::from_center_size(
                    Pos2::new(screen.center().x, screen.bottom() - 28.0 - size.y / 2.0),
                    size,
                );
                let painter = ctx.layer_painter(egui::LayerId::new(
                    egui::Order::Tooltip,
                    egui::Id::unique("dubline-toast"),
                ));
                painter.add(egui::Shape::Rect(
                    egui::epaint::RectShape::filled(rect.translate(Vec2::new(0.0, 10.0)), 99, Color32::from_black_alpha(115))
                        .with_blur_width(30.0),
                ));
                painter.rect(
                    rect,
                    CornerRadius::same(99),
                    palette.panel,
                    Stroke::new(1.0, palette.border_strong),
                    egui::StrokeKind::Inside,
                );
                painter.galley(rect.center() - galley.size() / 2.0, galley, palette.text);
                let _ = Align2::CENTER_CENTER;
                ctx.request_repaint_after(Duration::from_millis(200));
            }
        }
    }
}
