//! The studio header, after the original `<header>` (base.css, ui-cleanup.css).
use super::layout::{bold, semibold};
use super::widgets::{CssButton, Kind, rgba};
use super::*;
use egui::{Align, CornerRadius, Layout, UiBuilder};

impl Studio {
    pub(super) fn header(&mut self, ui: &mut Ui) {
        let lang = self.prefs.locale;
        let palette = self.prefs.theme.palette();
        let rect = ui.max_rect();
        let single = self.local();
        let host = self.session.host().is_some();
        ui.spacing_mut().item_spacing.x = 10.0;

        // Left group: brand, invitation, connection settings and the room badge.
        let mut left = ui.new_child(
            UiBuilder::new()
                .max_rect(rect)
                .layout(Layout::left_to_right(Align::Center)),
        );
        left.spacing_mut().item_spacing.x = 10.0;
        self.brand(&mut left);
        if host {
            let toggle = CssButton::new(Kind::Plain, format!("🔗  {}   ▸", lang.tr("desktop.invite")))
                .padding(7.0, 4.0)
                .stroke(palette.border)
                .radius(10.0)
                .hint(lang.tr("desktop.toggle"));
            let response = left.add(toggle);
            // Stays open while its buttons and fields are used; a click outside closes it.
            egui::Popup::from_toggle_button_response(&response)
                .id(egui::Id::unique("desktop-invite-popover"))
                .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
                .width(420.0)
                .frame(
                    egui::Frame::new()
                        .fill(palette.panel)
                        .stroke(egui::Stroke::new(1.0, palette.border_strong))
                        .corner_radius(12)
                        .inner_margin(14)
                        .shadow(egui::Shadow {
                            offset: [0, 8],
                            blur: 28,
                            spread: 0,
                            color: egui::Color32::from_black_alpha(110),
                        }),
                )
                .show(|ui| self.invitation_popup(ui));
        }
        if left
            .add(
                CssButton::new(Kind::Header, "⚙")
                    .padding(11.0, 7.0)
                    .hint(lang.tr("desktop.connectionSettings")),
            )
            .clicked()
        {
            self.window = Window::Connection;
        }
        self.room_badge(&mut left, single);
        if self.guest() {
            let online = self.participants.len().max(1);
            pill_label(
                &mut left,
                &format!("{} {online}", lang.tr("online")),
                palette.success_soft,
                palette.success,
                Vec2::new(10.0, 5.0),
                semibold(11.0),
            );
        }
        let left_end = left.min_rect().right();

        // Right group, laid out from the window edge.
        let mut right = ui.new_child(
            UiBuilder::new()
                .max_rect(rect)
                .layout(Layout::right_to_left(Align::Center)),
        );
        right.spacing_mut().item_spacing.x = 6.0;
        self.notifications_button(&mut right);
        if !single {
            let chat = self.prefs.layout.chat;
            let mut toggle = CssButton::new(Kind::Header, lang.tr("chat"));
            if chat {
                toggle = toggle
                    .fill(widgets::Fill::Solid(palette.accent_soft))
                    .stroke(palette.accent.gamma_multiply(0.5))
                    .color(palette.accent_text);
            }
            if right.add(toggle.selected(chat)).clicked() {
                self.prefs.layout.chat = !chat;
                let _ = self.save_prefs();
            }
        }
        if right.add(CssButton::new(Kind::Header, lang.tr("settings"))).clicked() {
            self.refresh_devices();
            self.dialogs.nickname = self.prefs.name.clone();
            self.window = Window::Settings;
        }
        if right.add(CssButton::new(Kind::Header, lang.tr("files"))).clicked() {
            self.window = Window::Files;
        }
        let title = truncate_chars(&self.scene.title, 22);
        if right
            .add(
                CssButton::new(Kind::Header, format!("{}  {title}  ▾", if self.scene.free() { "🎙" } else { "🎬" }))
                    .hint(format!("{}\n{}", lang.tr("sessions.title"), lang.tr(if self.scene.free() { "kind.free" } else { "kind.dub" }))),
            )
            .clicked()
        {
            self.refresh_library();
            self.scene_title = self.scene.title.clone();
            self.window = Window::Scenes;
        }
        if right
            .add(
                CssButton::new(Kind::Header, "❓")
                    .padding(11.0, 7.0)
                    .hint(format!("{} (F1 — {})", lang.tr("help.title"), lang.tr("keys.title"))),
            )
            .clicked()
        {
            self.dialogs.help = super::dialogs::HelpTab::Guide;
            self.window = Window::Help;
        }
        let right_start = right.min_rect().left();

        // Center: the host panel fills the space between both groups.
        if !single {
            let center = Rect::from_min_max(
                Pos2::new(left_end + 12.0, rect.top()),
                Pos2::new(right_start - 12.0, rect.bottom()),
            );
            if center.width() > 120.0 {
                let mut middle = ui.new_child(
                    UiBuilder::new()
                        .max_rect(center)
                        .layout(Layout::left_to_right(Align::Center)),
                );
                middle.set_clip_rect(center);
                self.host_panel(&mut middle);
            }
        }
    }

    /// The bell: hiding in the notification area, Do not disturb and the settings.
    fn notifications_button(&mut self, ui: &mut Ui) {
        use super::notify::Quiet;
        let lang = self.prefs.locale;
        let palette = self.prefs.theme.palette();
        let quiet = self.quiet_choice();
        let glyph = if quiet == Quiet::Off { widgets::Glyph::Bell } else { widgets::Glyph::BellOff };
        let mut button = CssButton::new(Kind::Header, "").glyph(glyph).padding(11.0, 7.0).hint(lang.tr("notify.button"));
        if quiet != Quiet::Off {
            button = button.color(palette.warning_text);
        }
        let response = ui.add(button);
        let mut hide = false;
        let mut settings = false;
        let mut chosen = None;
        egui::Popup::from_toggle_button_response(&response)
            .id(egui::Id::unique("notifications-popover"))
            .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
            .width(280.0)
            .frame(
                egui::Frame::new()
                    .fill(palette.panel)
                    .stroke(egui::Stroke::new(1.0, palette.border_strong))
                    .corner_radius(12)
                    .inner_margin(12)
                    .shadow(egui::Shadow { offset: [0, 8], blur: 28, spread: 0, color: egui::Color32::from_black_alpha(110) }),
            )
            .show(|ui| {
                ui.spacing_mut().item_spacing.y = 6.0;
                hide = ui
                    .add_enabled(
                        self.background.port.is_some(),
                        CssButton::new(Kind::Accent, lang.tr("tray.hideNow")).full_width().hint(lang.tr("tray.hideHint")),
                    )
                    .clicked();
                ui.label(RichText::new(lang.tr("tray.hideHint")).size(11.0).color(palette.secondary));
                ui.separator();
                ui.label(RichText::new(lang.tr("notify.dnd")).font(semibold(12.0)).color(palette.text));
                for choice in Quiet::ALL {
                    if ui.radio(quiet == choice, lang.tr(choice.label())).clicked() {
                        chosen = Some(choice);
                    }
                }
                if let Some(time) = self.quiet_end() {
                    ui.label(RichText::new(lang.tf("notify.dndUntil", &[("time", &time)])).size(11.0).color(palette.warning_text));
                }
                ui.separator();
                settings = ui.add(CssButton::new(Kind::Outline, lang.tr("tray.settings")).full_width()).clicked();
            });
        if let Some(choice) = chosen {
            self.set_quiet(choice);
        }
        if hide || settings {
            egui::Popup::close_all(ui.ctx());
        }
        if hide {
            self.hide_to_tray();
        }
        if settings {
            self.open_notification_settings();
        }
    }

    fn brand(&self, ui: &mut Ui) {
        let palette = self.prefs.theme.palette();
        ui.spacing_mut().item_spacing.x = 8.0;
        if let Some(logo) = &self.logo {
            let (rect, _) = ui.allocate_exact_size(Vec2::splat(28.0), Sense::hover());
            ui.painter().add(egui::Shape::Rect(
                egui::epaint::RectShape::filled(
                    rect.translate(Vec2::new(0.0, 4.0)),
                    8,
                    rgba(0xf59e0b, 0.25),
                )
                .with_blur_width(14.0),
            ));
            egui::Image::new((logo.id(), Vec2::splat(28.0)))
                .corner_radius(8)
                .paint_at(ui, rect);
        }
        ui.label(RichText::new("Dubline").font(bold(17.0)).color(palette.text));
        ui.label(
            RichText::new("STUDIO")
                .font(semibold(10.0))
                .extra_letter_spacing(1.0)
                .color(palette.accent_text),
        );
        ui.spacing_mut().item_spacing.x = 10.0;
    }

    fn room_badge(&mut self, ui: &mut Ui, single: bool) {
        let lang = self.prefs.locale;
        let palette = self.prefs.theme.palette();
        let frame = egui::Frame::new()
            .fill(palette.raised)
            .stroke(Stroke::new(1.0, palette.border))
            .corner_radius(CornerRadius::same(99))
            .inner_margin(egui::Margin {
                left: 12,
                right: 6,
                top: 4,
                bottom: 4,
            });
        let mut open_room = false;
        frame.show(ui, |ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            if single {
                ui.label(
                    RichText::new(lang.tr("single.title"))
                        .font(semibold(12.0))
                        .color(palette.text),
                );
                open_room = ui
                    .add(CssButton::new(Kind::Share, lang.tr("single.host")))
                    .clicked();
            } else {
                ui.label(RichText::new(lang.tr("room")).font(semibold(12.0)).color(palette.text));
                ui.label(RichText::new("main").font(semibold(12.0)).color(palette.accent_text));
                if self.session.host().is_some() {
                    ui.label(RichText::new("🔒").size(12.0))
                        .on_hover_text(lang.tr("pw.statusOn"));
                } else {
                    // `sync.*`: whether the host confirmed this guest's edits.
                    let pending = self.session.queued_edits();
                    let (text, color) = if self.offline > 0 {
                        (lang.tr("sync.offline").to_owned(), palette.warning_text)
                    } else if pending > 0 {
                        (format!("{} · {}", lang.tr("sync.pending"), lang.tf("editor.pending", &[("n", &pending)])), palette.secondary)
                    } else {
                        (lang.tr("sync.confirmed").to_owned(), palette.success)
                    };
                    let response = ui.label(RichText::new(text).size(11.0).color(color));
                    if pending == 0 && self.offline == 0 {
                        response.on_hover_text(lang.tr("sync.confirmedHelp"));
                    }
                    if ui
                        .add(CssButton::new(Kind::Share, lang.tr("share")).hint(lang.tr("share.title")))
                        .clicked()
                    {
                        ui.ctx().copy_text(self.invite_input.clone());
                    }
                }
            }
        });
        if open_room {
            self.window = Window::Room;
        }
    }

    fn host_panel(&mut self, ui: &mut Ui) {
        let lang = self.prefs.locale;
        let palette = self.prefs.theme.palette();
        let editing = self.scene.editor_mode == EditorMode::Edit;
        let moderator = self.can_moderate() && self.session.host().is_none();
        let host = self.session.host().is_some();
        let (fill, stroke, color) = (
            rgba(0xf59e0b, 0.08),
            rgba(0xf59e0b, 0.25),
            palette.warning_text,
        );
        let mut command = None;
        egui::Frame::new()
            .fill(fill)
            .stroke(Stroke::new(1.0, stroke))
            .corner_radius(CornerRadius::same(99))
            .inner_margin(egui::Margin::symmetric(12, 4))
            .show(ui, |ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                let text = if host {
                    lang.tr("host.you").to_owned()
                } else if moderator {
                    lang.tr("moderator.title").to_owned()
                } else {
                    lang.tf("host.name", &[("name", &self.host_name())])
                };
                ui.label(RichText::new(text).font(semibold(12.0)).color(color));
                if !(host || moderator) {
                    return;
                }
                let watching = self.watching();
                let mut buttons: Vec<(Kind, String, &'static str, HostCommand)> = Vec::new();
                if host && !editing {
                    let (key, icon, cmd) = if watching {
                        ("host.watchStop", "⏹", HostCommand::WatchStop)
                    } else {
                        ("host.watch", "🎬", HostCommand::WatchStart)
                    };
                    buttons.push((Kind::Host, lang.tr(key).to_owned(), icon, cmd));
                }
                // A Free scene has tracks to take, not roles to cast.
                if !editing && !self.scene.free() {
                    buttons.push((Kind::HostCast, lang.tr("randomCast").to_owned(), "🎲", HostCommand::RandomCast));
                }
                buttons.push((Kind::HostPause, lang.tr("host.pause").to_owned(), "⏸", HostCommand::PauseEveryone));
                if !editing {
                    let key = if self.scene.free() { "free.releaseAll" } else { "host.reset" };
                    buttons.push((Kind::HostReset, lang.tr(key).to_owned(), "♻", HostCommand::ResetRoles));
                }
                if self.scene.blind_mode || !self.scene.blind_players.is_empty() {
                    buttons.push((Kind::HostReveal, lang.tr("blind.reveal").to_owned(), "👁", HostCommand::Reveal));
                }
                // Collapse to icons with tooltips when the header is narrow.
                let needed: f32 = buttons
                    .iter()
                    .map(|(kind, label, ..)| CssButton::new(*kind, label.clone()).natural_width(ui) + 6.0)
                    .sum();
                let compact = needed > ui.available_width() - 24.0;
                for (kind, label, icon, cmd) in buttons {
                    let button = if compact {
                        CssButton::new(kind, icon).hint(label)
                    } else {
                        CssButton::new(kind, label)
                    };
                    if ui.add(button).clicked() {
                        command = Some(cmd);
                    }
                }
            });
        if let Some(command) = command {
            self.host_command(command);
        }
    }

    fn host_name(&self) -> String {
        self.participants.first().cloned().unwrap_or_default()
    }
}

/// Moderation actions of the original host panel.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum HostCommand {
    WatchStart,
    WatchStop,
    RandomCast,
    PauseEveryone,
    ResetRoles,
    Reveal,
}

pub(super) fn pill_label(
    ui: &mut Ui,
    text: &str,
    fill: Color32,
    color: Color32,
    padding: Vec2,
    font: FontId,
) -> egui::Response {
    egui::Frame::new()
        .fill(fill)
        .corner_radius(CornerRadius::same(99))
        .inner_margin(egui::Margin::symmetric(padding.x as i8, padding.y as i8))
        .show(ui, |ui| ui.label(RichText::new(text).font(font).color(color)))
        .response
}

pub(super) fn truncate_chars(text: &str, limit: usize) -> String {
    if text.chars().count() <= limit {
        text.to_owned()
    } else {
        let mut short: String = text.chars().take(limit.saturating_sub(1)).collect();
        short.push('…');
        short
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn long_titles_are_cut_between_characters_and_end_with_an_ellipsis() {
        assert_eq!(truncate_chars("Серия", 5), "Серия", "A title that just fits stays whole");
        assert_eq!(truncate_chars("Серия 1", 5), "Сери…");
        assert_eq!(truncate_chars("🎬🎤🎧🎵", 3), "🎬🎤…");
        assert_eq!(truncate_chars("", 0), "");
        for limit in 1..12 {
            let short = truncate_chars("Ночь 🎬 in Tokyo 東京", limit);
            assert_eq!(short.chars().count(), limit);
            assert!(short.ends_with('…'));
        }
    }
}
