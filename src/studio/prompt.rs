//! The compact confirmation and text dialog of the original (`dialog.text-prompt`).
use super::layout::semibold;
use super::widgets::{CssButton, Kind};
use super::*;
use egui::{Align, Layout};

#[derive(Clone, Debug, PartialEq)]
pub(super) enum PromptAction {
    RandomCast,
    ResetRoles,
    WatchStart,
}

pub(super) struct Prompt {
    pub title: String,
    /// `None` asks for confirmation, `Some` edits text.
    pub text: Option<String>,
    pub max: usize,
    pub danger: bool,
    pub confirm_key: &'static str,
    pub action: PromptAction,
}

impl Prompt {
    pub(super) fn confirm(title: String, action: PromptAction) -> Self {
        Self {
            title,
            text: None,
            max: 40,
            danger: false,
            confirm_key: "dialog.confirm",
            action,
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
                if let Some(text) = &mut prompt.text {
                    let response = ui.add_sized(
                        [ui.available_width(), 34.0],
                        egui::TextEdit::singleline(text)
                            .char_limit(prompt.max)
                            .margin(Vec2::new(10.0, 8.0))
                            .font(semibold(12.0)),
                    );
                    if !response.has_focus() && !response.lost_focus() {
                        response.request_focus();
                    }
                    submit |= response.lost_focus()
                        && ui.input(|input| input.key_pressed(egui::Key::Enter));
                }
                ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                    ui.spacing_mut().item_spacing.x = 6.0;
                    if ui.add(CssButton::new(Kind::Outline, lang.tr("dialog.cancel"))).clicked() {
                        result = Some(false);
                    }
                    let kind = if prompt.danger { Kind::Delete } else { Kind::Play };
                    let key = if prompt.text.is_some() && prompt.confirm_key == "dialog.confirm" {
                        "save"
                    } else {
                        prompt.confirm_key
                    };
                    let valid = prompt.text.as_ref().is_none_or(|text| !text.trim().is_empty());
                    if ui.add_enabled(valid, CssButton::new(kind, lang.tr(key))).clicked() || submit && valid {
                        result = Some(true);
                    }
                });
            });
        if modal.should_close() && result.is_none() {
            result = Some(false);
        }
        let Some(accepted) = result else {
            return;
        };
        let prompt = self.prompt.take().expect("prompt is open");
        if !accepted {
            return;
        }
        match prompt.action {
            PromptAction::RandomCast => self.edit_room(Edit::RandomCast),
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
