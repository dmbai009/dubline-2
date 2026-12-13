//! Settings → Notifications: the notification area, Do not disturb and what is worth a
//! notification.
use super::super::notify::{CloseAction, Kind, Quiet};
use super::*;

impl DialogState {
    /// Shows the notification settings when Settings opens next.
    pub(in crate::studio) fn open_notifications(&mut self) {
        self.scope = SettingsScope::Personal;
        self.settings = SettingsTab::Notifications;
    }
}

impl Studio {
    pub(super) fn notification_settings(&mut self, ui: &mut Ui) {
        let lang = self.prefs.locale;
        let before = (self.prefs.tray.clone(), self.prefs.notifications.clone());
        let available = self.background.port.is_some();
        let mut test = false;
        let mut hide = false;
        ui.columns(2, |columns| {
            let left = &mut columns[0];
            section(left, lang.tr("tray.title"), |ui| {
                muted(ui, lang.tr(if available { "tray.help" } else { "tray.unavailable" }));
                ui.add_enabled_ui(available, |ui| {
                    ui.label(RichText::new(lang.tr("tray.closeButton")).strong());
                    let choices = [
                        (CloseAction::Quit, lang.tr("tray.close.quit")),
                        (CloseAction::InRoom, lang.tr("tray.close.room")),
                        (CloseAction::Always, lang.tr("tray.close.always")),
                    ];
                    let current = choices.iter().find(|(value, _)| *value == self.prefs.tray.close).map(|(_, label)| *label).unwrap_or_default();
                    egui::ComboBox::from_id_salt("tray-close").selected_text(current).width(ui.available_width()).show_ui(ui, |ui| {
                        for (value, label) in choices {
                            ui.selectable_value(&mut self.prefs.tray.close, value, label);
                        }
                    });
                    ui.horizontal(|ui| switch(ui, &mut self.prefs.tray.minimize, lang.tr("tray.minimize")));
                    ui.horizontal(|ui| switch(ui, &mut self.prefs.tray.watch_audio, lang.tr("tray.watchAudio")));
                    muted(ui, lang.tr("tray.watchAudioHelp"));
                    hide = ui.add(super::super::widgets::CssButton::new(super::super::widgets::Kind::Outline, lang.tr("tray.hideNow"))).clicked();
                });
            });
            section(left, lang.tr("notify.dnd"), |ui| {
                muted(ui, lang.tr("notify.dndHelp"));
                let quiet = self.quiet_choice();
                let mut chosen = quiet;
                egui::ComboBox::from_id_salt("notify-dnd").selected_text(lang.tr(quiet.label())).width(ui.available_width()).show_ui(ui, |ui| {
                    for choice in Quiet::ALL {
                        ui.selectable_value(&mut chosen, choice, lang.tr(choice.label()));
                    }
                });
                if chosen != quiet {
                    self.set_quiet(chosen);
                }
                if quiet != Quiet::Off {
                    let text = match self.quiet_end() {
                        Some(time) => lang.tf("notify.dndUntil", &[("time", &time)]),
                        None => lang.tr("notify.dndOn").to_owned(),
                    };
                    ui.label(RichText::new(text).color(Palette::of(ui.ctx()).warning_text));
                }
            });
            let right = &mut columns[1];
            section(right, lang.tr("notify.title"), |ui| {
                ui.horizontal(|ui| switch(ui, &mut self.prefs.notifications.enabled, lang.tr("notify.enabled")));
                ui.add_enabled_ui(self.prefs.notifications.enabled, |ui| {
                    ui.horizontal(|ui| switch(ui, &mut self.prefs.notifications.background_only, lang.tr("notify.backgroundOnly")));
                    muted(ui, lang.tr("notify.backgroundOnlyHelp"));
                    ui.horizontal(|ui| switch(ui, &mut self.prefs.notifications.sound, lang.tr("notify.sound")));
                    test = ui
                        .add_enabled(available, super::super::widgets::CssButton::new(super::super::widgets::Kind::Outline, lang.tr("notify.test")))
                        .clicked();
                });
            });
            section(right, lang.tr("notify.about"), |ui| {
                muted(ui, lang.tr("notify.aboutHelp"));
                ui.add_enabled_ui(self.prefs.notifications.enabled, |ui| {
                    for kind in Kind::ALL {
                        let mut on = self.prefs.notifications.kind_on(kind);
                        if ui.horizontal(|ui| switch(ui, &mut on, lang.tr(kind.label()))).inner.changed() {
                            self.prefs.notifications.set(kind, on);
                        }
                    }
                });
            });
        });
        if before != (self.prefs.tray.clone(), self.prefs.notifications.clone())
            && let Err(error) = self.save_prefs()
        {
            self.failure(error);
        }
        if test {
            self.test_notification();
        }
        if hide {
            self.hide_to_tray();
        }
    }
}
