use super::*;

const AUDIO: Key = "settings.audioAndRecording";
const ROOM: Key = "settings.roomAndProject";
const INTERFACE: Key = "settings.category.interface";
const STORAGE: Key = "settings.networkAndStorage";
const RESET: Key = "reset";

impl Studio {
    pub(super) fn settings_tabs(&mut self, ui: &mut Ui) {
        let lang = self.prefs.locale;
        tabs(
            ui,
            "settings-scopes",
            &mut self.dialogs.scope,
            &[
                (
                    SettingsScope::Personal,
                    lang.tr("settings.personal"),
                ),
                (SettingsScope::Room, lang.tr(ROOM)),
            ],
        );
        let (current, options): (_, &[_]) = match self.dialogs.scope {
            SettingsScope::Personal => (
                &mut self.dialogs.settings,
                &[
                    (SettingsTab::Audio, AUDIO),
                    (SettingsTab::Interface, INTERFACE),
                    (SettingsTab::Storage, STORAGE),
                    (SettingsTab::Notifications, "settings.category.notifications"),
                    (SettingsTab::Assistant, "mcp.title"),
                ],
            ),
            SettingsScope::Room => (
                &mut self.dialogs.room_settings,
                &[(SettingsTab::Room, ROOM), (SettingsTab::Audio, AUDIO)],
            ),
        };
        let palette = self.prefs.theme.palette();
        ui.horizontal_wrapped(|ui| {
            for &(tab, label) in options {
                let selected = tab == *current;
                let fill = if selected {
                    palette.control
                } else {
                    palette.panel
                };
                let line = if selected {
                    palette.accent
                } else {
                    palette.border_strong
                };
                let text = RichText::new(lang.tr(label))
                    .strong()
                    .color(if selected {
                        palette.accent_text
                    } else {
                        palette.text
                    });
                if ui
                    .add(Button::new(text).fill(fill).stroke(Stroke::new(1.0, line)))
                    .clicked()
                {
                    *current = tab;
                }
            }
        });
        ui.add_space(4.0);
    }

    pub(super) fn settings_content(&mut self, ui: &mut Ui) {
        ui.spacing_mut().item_spacing.y = 11.0;
        match (
            self.dialogs.scope,
            self.dialogs.settings,
            self.dialogs.room_settings,
        ) {
            (SettingsScope::Personal, SettingsTab::Audio, _) => self.audio_settings(ui),
            (SettingsScope::Personal, SettingsTab::Interface, _) => self.interface_settings(ui),
            (SettingsScope::Personal, SettingsTab::Storage, _) => self.storage_settings(ui),
            (SettingsScope::Personal, SettingsTab::Notifications, _) => self.notification_settings(ui),
            (SettingsScope::Personal, SettingsTab::Assistant, _) => self.assistant_settings(ui),
            (SettingsScope::Room, _, SettingsTab::Audio) => self.project_audio_settings(ui),
            (SettingsScope::Room, _, SettingsTab::Room) => self.project_room_settings(ui),
            _ => {}
        }
    }

    fn audio_settings(&mut self, ui: &mut Ui) {
        let lang = self.prefs.locale;
        let before = (
            self.prefs.input.clone(),
            self.prefs.output.clone(),
            self.prefs.mic_gain,
            self.prefs.visual_countdown,
            self.prefs.preroll,
            self.prefs.adr_cues,
            self.prefs.adr_volume,
            self.prefs.hide_my_takes,
            self.prefs.check_recordings,
            self.prefs.show_cursors,
        );
        self.audio_setup_card(ui);
        section(
            ui,
            lang.tr("audio.device.title"),
            |ui| {
                ui.columns(2, |cols| {
                    device(
                        &mut cols[0],
                        lang,
                        "settings.microphone",
                        &mut self.prefs.input,
                        &self.input_devices,
                    );
                    device(
                        &mut cols[1],
                        lang,
                        "audio.device.output",
                        &mut self.prefs.output,
                        &self.output_devices,
                    );
                });
                muted(ui, lang.tr("settings.outputDeviceIsUsed"));
                if ui
                    .add(
                        super::super::widgets::CssButton::new(super::super::widgets::Kind::Outline, lang.tr("settings.refreshDevices"))
                            .min_size(Vec2::new(ui.available_width(), 29.0)),
                    )
                    .clicked()
                {
                    self.refresh_devices();
                }
            },
        );
        let actor = self.prefs.name.clone();
        // A guest's own choices still on their way to the host count already.
        let (mut noise, mut delay) = self.with_newest(|scene| {
            (
                scene.noise_reduction.actors.get(&actor).cloned().unwrap_or_default(),
                scene.take_latency.get(&actor).copied().unwrap_or_default(),
            )
        });
        let old_audio = (noise.clone(), delay);
        let whose = (self.voice_key(), actor);
        if let Some((_, noise_draft, delay_draft)) = self.dialogs.actor_audio.take().filter(|draft| draft.0 == whose) {
            (noise, delay) = (noise_draft, delay_draft);
        }
        ui.columns(2, |columns| {
            let left = &mut columns[0];
            section(left, lang.tr("micGain"), |ui| {
                muted(ui, lang.tr("settings.boostQuietMicrophonesAnd"));
                percentage(ui, &mut self.prefs.mic_gain, 0.30..=3.0);
            });
            section(left, "", |ui| {
                ui.horizontal(|ui| { switch(ui, &mut noise.enabled, lang.tr("noise.title")); });
                muted(ui, lang.tr("settings.appliesToYourRecordings"));
                ui.add_enabled_ui(noise.enabled, |ui| percentage(ui, &mut noise.strength, 0.0..=1.0));
                self.preview_buttons(ui, AudioSample::Noise(noise.clone()));
            });
            section(left, "", |ui| {
                ui.horizontal(|ui| { switch(ui, &mut self.prefs.visual_countdown, lang.tr("settings.visualCountdown")); });
                muted(ui, lang.tr("settings.indicatorOverVideoShows"));
                ui.horizontal(|ui| {
                    ui.spacing_mut().slider_width = (ui.available_width() - 200.0).max(64.0);
                    super::super::widgets::slider(ui, &mut self.prefs.preroll, 0.0..=5.0, 1, " s");
                    ui.label(lang.tr("settings.preRoll"));
                });
            });
            section(left, "", |ui| {
                ui.horizontal(|ui| { switch(ui, &mut self.prefs.adr_cues, lang.tr("studio.adr")); });
                muted(ui, lang.tr("settings.threeCuesOneSecond"));
                percentage(ui, &mut self.prefs.adr_volume, 0.0..=1.0);
            });
            let right = &mut columns[1];
            section(right, lang.tr("settings.recordingDelayAdjustment"), |ui| {
                muted(ui, lang.tr("settings.shiftYourTakesTo"));
                ui.horizontal_wrapped(|ui| {
                    if ui.add(super::super::widgets::CssButton::new(super::super::widgets::Kind::Outline, "−10 ms")).clicked() { delay = (delay - 10.0).max(-1000.0); }
                    ui.add(egui::DragValue::new(&mut delay).range(-1000.0..=1000.0).suffix(" ms"));
                    if ui.add(super::super::widgets::CssButton::new(super::super::widgets::Kind::Outline, "+10 ms")).clicked() { delay = (delay + 10.0).min(1000.0); }
                    if ui.add(super::super::widgets::CssButton::new(super::super::widgets::Kind::Outline, lang.tr(RESET))).clicked() { delay = 0.0; }
                });
            });
            section(right, "", |ui| self.monitor_settings(ui));
            section(right, "", |ui| {
                let changed = ui.horizontal(|ui| switch(ui, &mut self.prefs.hide_my_takes, lang.tr("blind.mine"))).inner.changed();
                if changed && !self.local() {
                    self.edit_room(Edit::BlindPreference(self.prefs.hide_my_takes));
                }
                muted(ui, lang.tr("blind.mine.help"));
            });
            section(right, "", |ui| {
                ui.horizontal(|ui| switch(ui, &mut self.prefs.show_cursors, lang.tr("cursor.show")));
            });
            section(right, "", |ui| {
                ui.horizontal(|ui| { switch(ui, &mut self.prefs.check_recordings, lang.tr("quality.title")); });
                muted(ui, lang.tr("settings.showTakeWarningsFor"));
            });
        });
        if (noise.clone(), delay) != old_audio {
            if ui.add(super::super::widgets::CssButton::new(super::super::widgets::Kind::Outline, lang.tr("settings.applySceneVoiceSettings"))).clicked() {
                self.edit_room(Edit::ActorAudio { noise, delay });
            } else {
                self.dialogs.actor_audio = Some((whose, noise, delay));
            }
        }
        let after = (
            self.prefs.input.clone(),
            self.prefs.output.clone(),
            self.prefs.mic_gain,
            self.prefs.visual_countdown,
            self.prefs.preroll,
            self.prefs.adr_cues,
            self.prefs.adr_volume,
            self.prefs.hide_my_takes,
            self.prefs.check_recordings,
            self.prefs.show_cursors,
        );
        if before.1 != after.1 {
            self.invalidate_mix();
        }
        if before != after {
            self.persist_settings();
        }
    }

    fn monitor_settings(&mut self, ui: &mut Ui) {
        let lang = self.prefs.locale;
        let local = lang.tr("settings.localMonitoring");
        let shared = lang.tr("studio.projectMix");
        let before = self.monitor.clone();
        let mut custom = before.is_some();
        ui.horizontal(|ui| {
            ui.label(lang.tr("settings.mixControl"));
            egui::ComboBox::from_id_salt("monitor-mode")
                .selected_text(if custom { local } else { shared })
                .show_ui(ui, |ui| {
                    ui.selectable_value(&mut custom, false, shared);
                    ui.selectable_value(&mut custom, true, local);
                });
        });
        if custom {
            let mix = self.monitor.get_or_insert_with(|| self.scene.mix.clone());
            ui.horizontal(|ui| {
                switch(
                    ui,
                    &mut mix.auto_duck_enabled,
                    lang.tr("settings.myAutoDucking"),
                );
            });
            ui.add_enabled_ui(mix.auto_duck_enabled, |ui| {
                percentage(ui, &mut mix.auto_duck_amount, 0.0..=0.8)
            });
        } else {
            self.monitor = None;
        }
        muted(
            ui,
            lang.tr("settings.exportUsesProjectMix"),
        );
        if self.monitor != before {
            self.prefs.monitor_mix = self.monitor.clone();
            self.invalidate_mix();
            self.persist_settings();
        }
    }

    fn interface_settings(&mut self, ui: &mut Ui) {
        let lang = self.prefs.locale;
        let before = (
            lang,
            self.prefs.theme,
            self.prefs.captions,
            self.prefs.caption_size,
            self.prefs.acceleration,
        );
        ui.columns(2, |columns| {
            let left = &mut columns[0];
            section(left, lang.tr("settings.yourNickname"), |ui| {
                muted(ui, lang.tr("settings.displayedOnYourTakes"));
                ui.add_enabled_ui(true, |ui| {
                    ui.horizontal(|ui| {
                        let width = (ui.available_width() - 100.0).max(80.0);
                        let text = ui.add(egui::TextEdit::singleline(&mut self.dialogs.nickname).desired_width(width).char_limit(16));
                        let valid = model::nickname(self.dialogs.nickname.trim());
                        let enter = text.lost_focus() && ui.input(|input| input.key_pressed(egui::Key::Enter));
                        if ui.add_enabled(valid, primary(lang.tr("save"))).clicked() || (valid && enter) {
                            let next = self.dialogs.nickname.trim().to_owned();
                            self.request_rename(next);
                        }
                    });
                });
            });
            section(left, lang.tr("language"), |ui| {
                let language = |value| match value {
                    Locale::English => "English",
                    Locale::Russian => "Русский",
                    Locale::Ukrainian => "Українська",
                };
                egui::ComboBox::from_id_salt("interface-language").selected_text(language(lang)).show_ui(ui, |ui| {
                    for locale in [Locale::English, Locale::Russian, Locale::Ukrainian] {
                        ui.selectable_value(&mut self.prefs.locale, locale, language(locale));
                    }
                });
            });
            section(left, lang.tr("entry.settings.title"), |ui| self.start_screen_setting(ui));
            section(left, lang.tr("theme"), |ui| {
                egui::ComboBox::from_id_salt("interface-theme").selected_text(self.prefs.theme.label(lang)).show_ui(ui, |ui| {
                    for theme in Theme::ALL {
                        ui.selectable_value(&mut self.prefs.theme, theme, theme.label(lang));
                    }
                });
            });
            section(left, lang.tr("acceleration.title"), |ui| {
                let options = [
                    (Acceleration::Auto, lang.tr("acceleration.auto")),
                    (Acceleration::On, "GPU"),
                    (Acceleration::Off, "CPU"),
                ];
                let selected = options.iter().find(|(value, _)| *value == self.prefs.acceleration).map(|(_, label)| *label).unwrap_or_default();
                egui::ComboBox::from_id_salt("interface-gpu").selected_text(selected).show_ui(ui, |ui| {
                    for (value, label) in options {
                        ui.selectable_value(&mut self.prefs.acceleration, value, label);
                    }
                });
                muted(ui, lang.tr("settings.appliesToNewVideo"));
            });
            let right = &mut columns[1];
            section(right, "", |ui| {
                ui.horizontal(|ui| { switch(ui, &mut self.prefs.captions, lang.tr("prompter")); });
                muted(ui, lang.tr("settings.showsActiveLineAnd"));
                ui.add_enabled_ui(self.prefs.captions, |ui| {
                    ui.horizontal(|ui| {
                        ui.spacing_mut().slider_width = (ui.available_width() - 76.0).max(64.0);
                        super::super::widgets::slider(ui, &mut self.prefs.caption_size, 14.0..=36.0, 0, " px");
                    });
                });
            });
            section(right, lang.tr("interface.zoom"), |ui| {
                muted(ui, lang.tr("interface.zoomHelp"));
                ui.horizontal(|ui| {
                    ui.spacing_mut().slider_width = (ui.available_width() - 150.0).max(64.0);
                    // Applied when the drag ends, so the slider does not run away under the pointer.
                    let dragging = egui::Id::unique("interface-zoom-drag");
                    let mut percent = ui.data(|data| data.get_temp::<f32>(dragging)).unwrap_or((self.prefs.ui_zoom * 100.0).round());
                    let range = (super::super::native::ZOOM.start() * 100.0)..=(super::super::native::ZOOM.end() * 100.0);
                    let response = super::super::widgets::slider(ui, &mut percent, range, 0, "%");
                    if response.dragged() {
                        ui.data_mut(|data| data.insert_temp(dragging, percent));
                    } else if response.changed() || response.drag_stopped() {
                        ui.data_mut(|data| data.remove::<f32>(dragging));
                        self.prefs.ui_zoom = ((percent / 5.0).round() * 5.0) / 100.0;
                        self.persist_settings();
                    }
                    if ui
                        .add_enabled((self.prefs.ui_zoom - 1.0).abs() > 0.001, super::super::widgets::CssButton::new(super::super::widgets::Kind::Outline, lang.tr(RESET)).hint("Ctrl+0"))
                        .clicked()
                    {
                        self.prefs.ui_zoom = 1.0;
                        self.persist_settings();
                    }
                });
            });
            section(right, lang.tr("layout.reset"), |ui| {
                muted(ui, lang.tr("settings.dragDividersToResize"));
                if ui.add(super::super::widgets::CssButton::new(super::super::widgets::Kind::Outline, lang.tr(RESET))).clicked() {
                    self.prefs.layout = StudioLayout::new();
                    self.persist_settings();
                }
            });
        });
        self.about_card(ui);
        let after = (
            self.prefs.locale,
            self.prefs.theme,
            self.prefs.captions,
            self.prefs.caption_size,
            self.prefs.acceleration,
        );
        if before.1 != after.1 {
            layout::set_palette(ui.ctx(), after.1);
        }
        if before != after {
            self.persist_settings();
        }
    }

    fn storage_settings(&mut self, ui: &mut Ui) {
        let lang = self.prefs.locale;
        let root = std::path::absolute(self.store.root()).unwrap_or_else(|_| self.store.root().to_owned());
        ui.columns(2, |columns| {
            section(&mut columns[0], lang.tr("storage.title"), |ui| {
                muted(ui, lang.tr("storage.help"));
                // The whole path, selectable, with a way to open it.
                ui.with_layout(Layout::top_down(Align::Min), |ui| {
                    let color = Palette::of(ui.ctx()).text;
                    ui.add(egui::Label::new(RichText::new(root.display().to_string()).size(12.0).color(color)).wrap().selectable(true));
                });
                if let Some(problem) = &self.storage_problem {
                    let danger = Palette::of(ui.ctx()).danger;
                    ui.add(egui::Label::new(RichText::new(lang.tf("storage.error.unavailable", &[("message", problem)])).color(danger)).wrap());
                }
                if let Some(parent) = &self.prefs.pending_workspace {
                    let destination = crate::workspace::destination_for(parent);
                    ui.label(lang.tf("storage.pending", &[("path", &destination.display())]));
                }
                ui.horizontal_wrapped(|ui| {
                    if ui.add_enabled(self.task.is_none() && self.recording.is_none(), super::super::widgets::CssButton::new(super::super::widgets::Kind::Outline, lang.tr("storage.change"))).clicked() {
                        self.choose_workspace();
                    }
                    if ui.add(super::super::widgets::CssButton::new(super::super::widgets::Kind::Outline, lang.tr("storage.openFolder"))).clicked() {
                        crate::shell::open_folder(&root);
                    }
                });
            });
            section(&mut columns[0], lang.tr("cache.title"), |ui| {
                let before = (self.prefs.cache_gb, self.prefs.upload_limit);
                ui.horizontal(|ui| {
                    ui.label(lang.tr("cache.limit"));
                    ui.add(egui::DragValue::new(&mut self.prefs.cache_gb).range(0.25..=20.0).speed(0.05).fixed_decimals(2).suffix(" GB"));
                });
                if self.cache_size.is_none_or(|(at, _)| at.elapsed() > std::time::Duration::from_secs(5)) {
                    self.run_cache_job(crate::studio::CacheAction::Scan);
                }
                let size = self.cache_size.map_or_else(|| "…".to_owned(), |(_, bytes)| super::files::file_size(bytes));
                muted(ui, lang.tf("cache.usage", &[("size", &size)]));
                let can_clear = self.cache_size.is_some_and(|(_, bytes)| bytes > 0);
                if ui.add_enabled(can_clear, super::super::widgets::CssButton::new(super::super::widgets::Kind::Outline, lang.tr("cache.clear"))).clicked() {
                    self.run_cache_job(crate::studio::CacheAction::Clear);
                    self.cache_size = None;
                }
                ui.horizontal(|ui| {
                    ui.label(lang.tr("cache.uploadLimit"));
                    let options: Vec<String> = [0u32, 2, 5, 10, 20]
                        .iter()
                        .map(|n| if *n == 0 { lang.tr("cache.unlimited").to_owned() } else { format!("{n} MB/s") })
                        .collect();
                    let current = [0u32, 2, 5, 10, 20].iter().position(|n| *n == self.prefs.upload_limit).unwrap_or(0);
                    if let Some(index) = super::super::widgets::select(ui, "upload-limit", lang.tr("cache.uploadLimit"), current, &options, Some(150.0)) {
                        self.prefs.upload_limit = [0u32, 2, 5, 10, 20][index];
                    }
                });
                if before != (self.prefs.cache_gb, self.prefs.upload_limit) {
                    crate::room::set_upload_limit(self.prefs.upload_limit);
                    let _ = self.save_prefs();
                    if before.0 > self.prefs.cache_gb {
                        self.collect_garbage();
                        self.cache_size = None;
                    }
                }
            });
            section(&mut columns[1], lang.tr("settings.connection"), |ui| {
                muted(ui, lang.tr("settings.manageNativeRoomConnection"));
                if ui.add(super::super::widgets::CssButton::new(super::super::widgets::Kind::Outline, lang.tr("dialog.multiplayerRoom"))).clicked() {
                    self.window = Window::Room;
                }
                ui.add_space(6.0);
                self.sharing_setting(ui);
            });
            section(&mut columns[1], lang.tr("settings.dublineProjects"), |ui| {
                muted(ui, lang.tr("settings.openDublineFilesWith"));
                // Read once: the check runs reg.exe, which must not happen every frame.
                let mut registered = *self.dialogs.association.get_or_insert_with(crate::desktop::association_registered);
                if super::super::widgets::toggle(ui, &mut registered, lang.tr("settings.associateDublineFiles"), false).changed() {
                    if let Err(error) = crate::desktop::set_association(registered) {
                        self.failure(error);
                    }
                    self.dialogs.association = None;
                }
            });
            section(&mut columns[0], lang.tr("settings.updates"), |ui| {
                muted(ui, lang.tr("settings.checkGithubForNewer"));
                let mut check = self.prefs.check_updates;
                if super::super::widgets::toggle(ui, &mut check, lang.tr("settings.checkForUpdates"), false).changed() {
                    self.prefs.check_updates = check;
                    let _ = self.save_prefs();
                    if check {
                        self.job(|| Event::Release(crate::desktop::newer_release().ok().flatten()));
                    }
                }
            });
            section(&mut columns[1], lang.tr("desktop.clearData"), |ui| {
                muted(ui, lang.tr("desktop.clearData.help"));
                if ui
                    .add_enabled(self.local() && self.task.is_none() && self.recording.is_none(), super::super::widgets::CssButton::new(super::super::widgets::Kind::Delete, lang.tr("desktop.clearData.button")))
                    .clicked()
                {
                    let mut prompt = super::super::prompt::Prompt::confirm(lang.tf("desktop.clearData.confirm", &[("path", &root.display())]), super::super::prompt::PromptAction::ClearData);
                    prompt.danger = true;
                    self.ask(prompt);
                }
            });
            section(&mut columns[1], "", |ui| {
                muted(ui, lang.tr("settings.diagnosticsPrivacy"));
                self.report_button(ui);
                egui::CollapsingHeader::new(lang.tr("settings.diagnostics")).show(ui, |ui| self.build_info(ui));
            });
        });
        self.about_card(ui);
    }

    /// Deletes every scene, recording, imported file and setting, then restarts. Other files
    /// in the projects folder stay.
    pub(in crate::studio) fn clear_all_data(&mut self) {
        let lang = self.prefs.locale;
        self.stop();
        self.preview.load(None);
        self.session = super::super::Session::default();
        self.retake_dirty = None;
        self.retake_drafts.clear();
        if let Err(error) = clear::clear(self.store.root(), &self.data_dir) {
            // Work goes on here until the person tries again.
            let _ = Store::new(self.store.root().to_owned());
            self.failure(anyhow::anyhow!(lang.tf("desktop.clearData.error", &[("message", &error)])));
            return;
        }
        // Edits waiting for their delayed save must not bring the data back.
        self.dialogs.cleared = true;
        crate::shell::restart();
        self.close_confirmed = true;
        self.ctx.send_viewport_cmd(egui::ViewportCommand::Close);
    }

    fn project_room_settings(&mut self, ui: &mut Ui) {
        let lang = self.prefs.locale;
        if self.session.host().is_some() {
            section(ui, lang.tr("kick.button"), |ui| {
                if ui
                    .add_enabled(self.banned > 0, super::super::widgets::CssButton::new(super::super::widgets::Kind::Outline, lang.tf("pw.unban", &[("n", &self.banned)])))
                    .clicked()
                {
                    self.edit_room(Edit::UnbanAll);
                }
            });
        }
        ui.columns(2, |cols| {
            section(&mut cols[0], "", |ui| {
                let mut blind = self.scene.blind_mode;
                let moderator = self.can_moderate();
                let response = ui
                    .add_enabled_ui(moderator, |ui| ui.horizontal(|ui| switch(ui, &mut blind, lang.tr("blind.room"))).inner)
                    .inner;
                let response = if moderator { response } else { response.on_disabled_hover_text(lang.tr("moderator.only")) };
                if response.changed() {
                    self.edit_room(Edit::BlindMode(blind));
                }
                muted(ui, lang.tr("blind.room.help"));
                muted(ui, lang.tr("blind.warning"));
                let any_hidden = self.scene.blind_mode || !self.scene.blind_players.is_empty();
                if ui
                    .add_enabled(moderator && any_hidden, super::super::widgets::CssButton::new(super::super::widgets::Kind::Outline, lang.tr("blind.reveal")))
                    .clicked()
                {
                    self.edit_room(Edit::RevealTakes);
                }
            });
            section(
                &mut cols[1],
                lang.tr("settings.editingPermissions"),
                |ui| {
                    let mut locked = self.scene.protect_timings;
                    ui.add_enabled_ui(self.can_moderate(), |ui| {
                        if ui
                            .horizontal(|ui| switch(ui, &mut locked, lang.tr("settings.protectTimings")))
                            .inner
                            .changed()
                        {
                            self.edit_room(Edit::ProtectTimings(locked));
                        }
                    });
                },
            );
        });
        self.build_card(ui);
    }

    fn project_audio_settings(&mut self, ui: &mut Ui) {
        let lang = self.prefs.locale;
        let mut mix = self.scene.mix.clone();
        ui.columns(2, |cols| {
            section(&mut cols[0], "", |ui| {
                ui.add_enabled_ui(!self.guest(), |ui| {
                    ui.horizontal(|ui| {
                        switch(
                            ui,
                            &mut mix.normalize_voices,
                            lang.tr("settings.levelDialogue"),
                        );
                    });
                });
                muted(
                    ui,
                    lang.tr("settings.limitedVolumeCorrectionFor"),
                );
                self.preview_buttons(ui, AudioSample::Normalize);
            });
            section(&mut cols[1], "", |ui| {
                ui.add_enabled_ui(!self.guest(), |ui| {
                    ui.horizontal(|ui| {
                        switch(
                            ui,
                            &mut mix.auto_duck_enabled,
                            lang.tr("autoDuck"),
                        );
                    });
                    muted(
                        ui,
                        lang.tr("settings.lowersOriginalAndBacking"),
                    );
                    ui.add_enabled_ui(mix.auto_duck_enabled, |ui| {
                        percentage(ui, &mut mix.auto_duck_amount, 0.0..=0.8)
                    });
                });
            });
        });
        if mix != self.scene.mix && !self.guest() {
            self.edit_room(Edit::Scene(crate::editor::SceneOp::ProjectMix(mix)));
        }
        self.build_card(ui);
    }

    fn preview_buttons(&mut self, ui: &mut Ui, sample: AudioSample) {
        let lang = self.prefs.locale;
        let takes: Vec<_> = self
            .scene
            .lines
            .iter()
            .filter(|line| {
                line.take.asset.is_some()
                    && self.can_hear(line, &line.take)
                    && (matches!(sample, AudioSample::Normalize)
                        || line.take.recorded_by.as_deref() == Some(&self.prefs.name))
            })
            .collect();
        let selected = takes
            .iter()
            .position(|line| Some(line.id) == self.dialogs.preview_line)
            .unwrap_or_default();
        let current = takes.get(selected).map(|line| (*line).clone());
        let next = takes
            .get((selected + 1) % takes.len().max(1))
            .map(|line| line.id);
        ui.add_enabled_ui(current.is_some() && self.recording.is_none(), |ui| {
            ui.horizontal_wrapped(|ui| match sample {
                AudioSample::Noise(settings) => {
                    if ui
                        .button(lang.tr("settings.listen"))
                        .clicked()
                        && let Some(line) = current.clone()
                    {
                        let mut scene = self.scene.clone();
                        scene
                            .noise_reduction
                            .actors
                            .insert(self.prefs.name.clone(), settings);
                        self.listen_sample(scene, line);
                    }
                    if ui
                        .button(lang.tr("settings.anotherLine"))
                        .clicked()
                    {
                        self.dialogs.preview_line = next;
                    }
                }
                AudioSample::Normalize => {
                    for (enabled, label) in [
                        (false, "level.before"),
                        (
                            true,
                            "settings.listenWithLeveling",
                        ),
                    ] {
                        if ui.add(super::super::widgets::CssButton::new(super::super::widgets::Kind::Outline, lang.tr(label))).clicked()
                            && let Some(line) = current.clone()
                        {
                            let mut scene = self.scene.clone();
                            scene.mix.normalize_voices = enabled;
                            self.listen_sample(scene, line);
                        }
                    }
                }
            });
        });
    }

    fn listen_sample(&mut self, scene: Scene, line: Line) {
        let (store, cache) = (self.store.clone(), self.mix_cache.clone());
        self.queue_play(line.start, line.end + 0.5, false, move || {
            Mixer::take_cached(&scene, &store, &line, &line.take, &cache)
        });
    }

    fn about_card(&mut self, ui: &mut Ui) {
        let lang = self.prefs.locale;
        section(ui, "", |ui| {
            ui.horizontal(|ui| {
                if let Some(logo) = &self.logo {
                    ui.image((logo.id(), Vec2::splat(39.0)));
                }
                ui.vertical(|ui| {
                    ui.label(
                        RichText::new(lang.tr("desktop.about.title"))
                        .strong(),
                    );
                    muted(ui, format!("Dubline {}", env!("CARGO_PKG_VERSION")));
                    muted(ui, "dmbai009 · DubLine Source License 1.0");
                });
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.hyperlink_to(
                        lang.tr("desktop.about.github"),
                        "https://github.com/dmbai009/dubline-2",
                    );
                });
            });
        });
    }

    fn build_card(&self, ui: &mut Ui) {
        section(ui, "", |ui| {
            egui::CollapsingHeader::new(self.prefs.locale.tr("settings.buildInformation"))
            .show(ui, |ui| self.build_info(ui));
        });
    }

    /// `Advanced diagnostics`: a read-only snapshot of existing counters, refreshed live.
    fn build_info(&self, ui: &mut Ui) {
        let lang = self.prefs.locale;
        let report = self.diagnostics(ui.ctx());
        ui.add(egui::Label::new(RichText::new(&report).monospace().size(11.0)).wrap().selectable(true));
        if ui.add(super::super::widgets::CssButton::new(super::super::widgets::Kind::Outline, lang.tr("settings.copy"))).clicked() {
            ui.ctx().copy_text(report);
        }
        ui.ctx().request_repaint_after(std::time::Duration::from_secs(1));
    }

    fn diagnostics(&self, ctx: &egui::Context) -> String {
        use super::super::waves::WaveState;
        let media = &self.scene.media;
        let (zoom, scroll) = (self.prefs.zoom.max(0.01), self.tl.scroll.x);
        let begin = f64::from((scroll / zoom).max(0.0));
        let end = begin + f64::from(ctx.content_rect().width() / zoom);
        let visible = self.scene.lines.iter().filter(|line| line.end >= begin && line.start <= end).count();
        let waves = &self.waves.states;
        let ready = waves.values().filter(|state| matches!(state, WaveState::Ready(_))).count();
        let failed = waves.values().filter(|state| matches!(state, WaveState::Failed)).count();
        let video = self.info.map_or_else(
            || "none".to_owned(),
            |info| format!("{}x{} · {:.2} fps · {:.1} s · audio {}", info.width, info.height, info.fps, info.duration, info.has_audio),
        );
        let role = if self.session.host().is_some() { "host" } else if self.guest() { "guest" } else { "single" };
        let locks: usize = self.remote_presence.iter().map(|(_, presence)| presence.editing.len()).sum();
        let cursors = self.remote_presence.iter().filter(|(_, presence)| presence.cursor.is_some()).count();
        [
            format!("build: Dubline {} · {}/{}", env!("CARGO_PKG_VERSION"), std::env::consts::OS, std::env::consts::ARCH),
            format!("gpu: {}", super::super::diagnostics::gpu_family(&self.gpu)),
            format!("frame: {:.1} ms", ctx.input(|input| input.stable_dt) * 1000.0),
            format!("timeline: {} cues · {} visible · zoom {:.0} px/s", self.scene.lines.len(), visible, zoom),
            format!("media: video {video}"),
            format!(
                "media: working copy {} · original {} · audio tracks {} (original {}, background {}) · separate original {} · background {}",
                media.original_video.is_some(),
                media.original_video_name.is_some(),
                media.audio_tracks.len(),
                media.original_track,
                media.backing_track,
                media.original.is_some(),
                self.scene.backing_audio().is_some(),
            ),
            format!("waveforms: {} cached · {} ready · {} failed", waves.len(), ready, failed),
            format!(
                "collaboration: {role} · ping {} · offline polls {} · pending edits {} · peers {} · cursors {} · locks {}",
                self.ping.map_or("-".to_owned(), |ping| format!("{ping} ms")),
                self.offline,
                self.session.queued_edits(),
                self.remote_presence.len(),
                cursors,
                locks,
            ),
            format!(
                "peers: serving {} · files from peers {}",
                self.session.joined().and_then(|session| session.peer_server.as_ref()).map_or("-".to_owned(), |server| format!("{} files", server.info().have.len())),
                self.session.guest().map_or(0, |guest| guest.peer_downloads()),
            ),
            format!("cache: {}", self.cache_size.map_or("-".to_owned(), |(_, size)| super::files::file_size(size))),
        ]
        .join("\n")
    }

    fn persist_settings(&mut self) {
        if let Err(error) = self.save_prefs() {
            self.failure(error);
        }
    }
}

enum AudioSample {
    Noise(model::NoiseSetting),
    Normalize,
}

fn percentage(ui: &mut Ui, value: &mut f32, range: std::ops::RangeInclusive<f32>) {
    let mut percent = *value * 100.0;
    ui.spacing_mut().slider_width = (ui.available_width() - 76.0).max(64.0);
    let limits = (*range.start() * 100.0)..=(*range.end() * 100.0);
    percent = percent.round();
    let changed = ui
        .horizontal(|ui| super::super::widgets::slider(ui, &mut percent, limits, 0, "%"))
        .inner
        .changed();
    if changed {
        *value = percent / 100.0;
    }
}

fn device(ui: &mut Ui, lang: Locale, title: Key, current: &mut String, devices: &[String]) {
    let title = lang.tr(title);
    let fallback = lang.tr("audio.device.default");
    ui.label(title);
    egui::ComboBox::from_id_salt(title)
        .width(ui.available_width().max(100.0))
        .selected_text(if current.is_empty() {
            fallback
        } else {
            current.as_str()
        })
        .show_ui(ui, |ui| {
            ui.selectable_value(current, String::new(), fallback);
            for name in devices {
                ui.selectable_value(current, name.clone(), name);
            }
        });
}

#[test]
fn copied_diagnostics_exclude_source_and_driver_names() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut app = crate::studio::reliability_tests::studio(dir.path())?;
    app.gpu = "Radeon SECRET".into();
    app.scene.media.original_video_name = Some("SECRET.avi".into());
    let text = app.diagnostics(&app.ctx);
    assert!(text.contains("gpu: Radeon") && text.contains("original true"));
    assert!(!text.contains("SECRET"));
    Ok(())
}
