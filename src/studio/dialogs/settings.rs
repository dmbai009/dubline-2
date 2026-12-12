use super::*;

const AUDIO: Label = ("Audio and recording", "Аудио и запись", "Аудіо й запис");
const ROOM: Label = ("Room and project", "Комната и проект", "Кімната й проєкт");
const INTERFACE: Label = ("Interface", "Интерфейс", "Інтерфейс");
const STORAGE: Label = ("Network and storage", "Сеть и хранение", "Мережа й сховище");
const RESET: Label = ("Reset", "Сброс", "Скинути");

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
                    lang.choose(("Personal", "Личные", "Особисті")),
                ),
                (SettingsScope::Room, lang.choose(ROOM)),
            ],
        );
        let (current, options): (_, &[_]) = match self.dialogs.scope {
            SettingsScope::Personal => (
                &mut self.dialogs.settings,
                &[
                    (SettingsTab::Audio, AUDIO),
                    (SettingsTab::Interface, INTERFACE),
                    (SettingsTab::Storage, STORAGE),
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
                let text = RichText::new(lang.choose(label))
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
        section(
            ui,
            lang.choose(("Audio devices", "Аудиоустройства", "Аудіопристрої")),
            |ui| {
                ui.columns(2, |cols| {
                    device(
                        &mut cols[0],
                        lang,
                        (
                            "Microphone",
                            "Устройство записи — микрофон",
                            "Пристрій запису — мікрофон",
                        ),
                        &mut self.prefs.input,
                        &self.input_devices,
                    );
                    device(
                        &mut cols[1],
                        lang,
                        (
                            "Playback device",
                            "Устройство воспроизведения",
                            "Пристрій відтворення",
                        ),
                        &mut self.prefs.output,
                        &self.output_devices,
                    );
                });
                muted(ui, lang.choose(("The output device is used for video, takes, previews and ADR cues.", "Аудиовыход используется для видео, дублей, предпрослушивания и ADR-сигналов.", "Аудіовихід використовується для відео, дублів, попереднього прослуховування й сигналів ADR.")));
                if ui
                    .add(
                        super::super::widgets::CssButton::new(super::super::widgets::Kind::Outline, lang.t("Refresh devices"))
                            .min_size(Vec2::new(ui.available_width(), 29.0)),
                    )
                    .clicked()
                {
                    self.refresh_devices();
                }
            },
        );
        let actor = self.prefs.name.clone();
        let mut noise = self
            .scene
            .noise_reduction
            .actors
            .get(&actor)
            .cloned()
            .unwrap_or_default();
        let mut delay = self
            .scene
            .take_latency
            .get(&actor)
            .copied()
            .unwrap_or_default();
        let old_audio = (noise.clone(), delay);
        if let Some(draft) = self.dialogs.actor_audio.take() {
            (noise, delay) = draft;
        }
        ui.columns(2, |columns| {
            let left = &mut columns[0];
            section(left, lang.choose(("Microphone gain", "Чувствительность микрофона (Gain)", "Підсилення мікрофона (Gain)")), |ui| {
                muted(ui, lang.choose(("Boost quiet microphones and headsets.", "Усиление звука для тихих гарнитур и микрофонов.", "Підсилення звуку для тихих гарнітур і мікрофонів.")));
                percentage(ui, &mut self.prefs.mic_gain, 0.30..=3.0);
            });
            section(left, "", |ui| {
                ui.horizontal(|ui| { switch(ui, &mut noise.enabled, lang.choose(("RNNoise noise reduction", "Шумоподавление RNNoise", "Шумозаглушення RNNoise"))); });
                muted(ui, lang.choose(("Applies to your recordings in this scene.", "Для всех ваших записей в этой сцене.", "Для всіх ваших записів у цій сцені.")));
                ui.add_enabled_ui(noise.enabled, |ui| percentage(ui, &mut noise.strength, 0.0..=1.0));
                self.preview_buttons(ui, AudioSample::Noise(noise.clone()));
            });
            section(left, "", |ui| {
                ui.horizontal(|ui| { switch(ui, &mut self.prefs.visual_countdown, lang.choose(("Visual countdown", "Визуальный отсчёт перед записью", "Візуальний відлік перед записом"))); });
                muted(ui, lang.choose(("The indicator over the video shows when to start speaking.", "Полоска над видео показывает, когда начинать говорить.", "Смужка над відео показує, коли починати говорити.")));
                ui.horizontal(|ui| {
                    ui.spacing_mut().slider_width = (ui.available_width() - 200.0).max(64.0);
                    super::super::widgets::slider(ui, &mut self.prefs.preroll, 0.0..=5.0, 1, " s");
                    ui.label(lang.choose(("Pre-roll", "Время подготовки", "Час підготовки")));
                });
            });
            section(left, "", |ui| {
                ui.horizontal(|ui| { switch(ui, &mut self.prefs.adr_cues, lang.choose(("ADR cues", "ADR-сигналы", "Сигнали ADR"))); });
                muted(ui, lang.choose(("Three cues one second apart, then start speaking on the silent beat.", "Три сигнала с интервалом 1 с. Начало реплики — на четвёртый, беззвучный удар.", "Три сигнали з інтервалом 1 с. Початок репліки — на четвертий, беззвучний удар.")));
                percentage(ui, &mut self.prefs.adr_volume, 0.0..=1.0);
            });
            let right = &mut columns[1];
            section(right, lang.choose(("Recording delay adjustment", "Коррекция задержки записи", "Корекція затримки запису")), |ui| {
                muted(ui, lang.choose(("Shift your takes to compensate for device latency.", "Сдвиг ваших дублей для компенсации задержки устройства.", "Зсув ваших дублів для компенсації затримки пристрою.")));
                ui.horizontal_wrapped(|ui| {
                    if ui.add(super::super::widgets::CssButton::new(super::super::widgets::Kind::Outline, "−10 ms")).clicked() { delay = (delay - 10.0).max(-1000.0); }
                    ui.add(egui::DragValue::new(&mut delay).range(-1000.0..=1000.0).suffix(" ms"));
                    if ui.add(super::super::widgets::CssButton::new(super::super::widgets::Kind::Outline, "+10 ms")).clicked() { delay = (delay + 10.0).min(1000.0); }
                    if ui.add(super::super::widgets::CssButton::new(super::super::widgets::Kind::Outline, lang.choose(RESET))).clicked() { delay = 0.0; }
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
                ui.horizontal(|ui| { switch(ui, &mut self.prefs.check_recordings, lang.choose(("Check new recordings", "Проверять новые записи", "Перевіряти нові записи"))); });
                muted(ui, lang.choose(("Show take warnings for clipping, silence, or a short recording.", "Показывать предупреждения о перегрузе, тишине и слишком короткой записи.", "Показувати попередження про перевантаження, тишу й надто короткий запис.")));
            });
        });
        if (noise.clone(), delay) != old_audio {
            if ui.add(super::super::widgets::CssButton::new(super::super::widgets::Kind::Outline, lang.t("Apply scene voice settings"))).clicked() {
                self.edit_room(Edit::ActorAudio { noise, delay });
            } else {
                self.dialogs.actor_audio = Some((noise, delay));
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
        let local = lang.choose(("Local monitoring", "Личный микс", "Особистий мікс"));
        let shared = lang.choose(("Project mix", "Микс проекта", "Мікс проєкту"));
        let before = self.monitor.clone();
        let mut custom = before.is_some();
        ui.horizontal(|ui| {
            ui.label(lang.choose(("Mix control", "Управление миксом", "Керування міксом")));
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
                    lang.choose(("My auto-ducking", "Мой автодакинг", "Моє автоприглушення")),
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
            lang.choose((
                "Export uses the project mix.",
                "Экспорт использует микс проекта.",
                "Експорт використовує мікс проєкту.",
            )),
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
            section(left, lang.choose(("Your nickname", "Ваш никнейм в комнате", "Ваш нікнейм у кімнаті")), |ui| {
                muted(ui, lang.choose(("Displayed on your takes and in chat. In a room your claims, delay and noise settings move to the new name.", "Отображается на дублях и в чате. В комнате ваши роли, задержка и шумоподавление переходят на новое имя.", "Відображається в дублях і чаті. У кімнаті ваші ролі, затримка й шумозаглушення переходять на нове ім’я.")));
                ui.add_enabled_ui(true, |ui| {
                    ui.horizontal(|ui| {
                        let width = (ui.available_width() - 100.0).max(80.0);
                        let text = ui.add(egui::TextEdit::singleline(&mut self.dialogs.nickname).desired_width(width).char_limit(16));
                        let valid = model::nickname(self.dialogs.nickname.trim());
                        let enter = text.lost_focus() && ui.input(|input| input.key_pressed(egui::Key::Enter));
                        if ui.add_enabled(valid, primary(lang.t("Save"))).clicked() || (valid && enter) {
                            let next = self.dialogs.nickname.trim().to_owned();
                            if !self.local() && next != self.prefs.name {
                                self.edit_room(Edit::Rename(next.clone()));
                            }
                            self.prefs.name = next;
                            self.dialogs.nickname.clone_from(&self.prefs.name);
                            self.persist_settings();
                        }
                    });
                });
            });
            section(left, lang.t("Language"), |ui| {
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
            section(left, lang.choose(("Visual theme", "Визуальная тема", "Візуальна тема")), |ui| {
                egui::ComboBox::from_id_salt("interface-theme").selected_text(self.prefs.theme.label(lang)).show_ui(ui, |ui| {
                    for theme in Theme::ALL {
                        ui.selectable_value(&mut self.prefs.theme, theme, theme.label(lang));
                    }
                });
            });
            section(left, lang.choose(("Hardware acceleration", "Аппаратное ускорение", "Апаратне прискорення")), |ui| {
                let options = [
                    (Acceleration::Auto, lang.choose(("Automatic", "Автоматически", "Автоматично"))),
                    (Acceleration::On, "GPU"),
                    (Acceleration::Off, "CPU"),
                ];
                let selected = options.iter().find(|(value, _)| *value == self.prefs.acceleration).map(|(_, label)| *label).unwrap_or_default();
                egui::ComboBox::from_id_salt("interface-gpu").selected_text(selected).show_ui(ui, |ui| {
                    for (value, label) in options {
                        ui.selectable_value(&mut self.prefs.acceleration, value, label);
                    }
                });
                muted(ui, lang.choose(("Applies to new video encodes on this device.", "Применяется к новым операциям кодирования видео на этом устройстве.", "Застосовується до нових операцій кодування відео на цьому пристрої.")));
            });
            let right = &mut columns[1];
            section(right, "", |ui| {
                ui.horizontal(|ui| { switch(ui, &mut self.prefs.captions, lang.choose(("Video prompter", "Суфлёр на видео", "Суфлер на відео"))); });
                muted(ui, lang.choose(("Shows the active line and its character over the video.", "Показывает текущую реплику и персонажа поверх видео.", "Показує поточну репліку й персонажа поверх відео.")));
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
                        .add_enabled((self.prefs.ui_zoom - 1.0).abs() > 0.001, super::super::widgets::CssButton::new(super::super::widgets::Kind::Outline, lang.choose(RESET)).hint("Ctrl+0"))
                        .clicked()
                    {
                        self.prefs.ui_zoom = 1.0;
                        self.persist_settings();
                    }
                });
            });
            section(right, lang.choose(("Panel layout", "Раскладка панелей", "Розкладка панелей")), |ui| {
                muted(ui, lang.choose(("Drag dividers to resize panels. Double-click a divider to reset it.", "Перетаскивайте разделители. Двойной щелчок сбрасывает размер панели.", "Перетягуйте роздільники. Подвійне натискання скидає розмір панелі.")));
                if ui.add(super::super::widgets::CssButton::new(super::super::widgets::Kind::Outline, lang.choose(RESET))).clicked() {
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
        ui.columns(2, |columns| {
            section(&mut columns[0], lang.choose(("Project storage folder", "Папка хранения проектов", "Папка зберігання проєктів")), |ui| {
                muted(ui, lang.tr("storage.help"));
                // The whole path, selectable, with a way to open it.
                let root = std::path::absolute(self.store.root()).unwrap_or_else(|_| self.store.root().to_owned());
                ui.with_layout(Layout::top_down(Align::Min), |ui| {
                    let color = Palette::of(ui.ctx()).text;
                    ui.add(egui::Label::new(RichText::new(root.display().to_string()).size(12.0).color(color)).wrap().selectable(true));
                });
                if let Some(problem) = &self.storage_problem {
                    let danger = Palette::of(ui.ctx()).danger;
                    ui.add(egui::Label::new(RichText::new(lang.tf("storage.error.unavailable", &[("message", problem)])).color(danger)).wrap());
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
                    let size = crate::workspace::cache_usage(&self.store, &self.library, &self.active_media());
                    self.cache_size = Some((std::time::Instant::now(), size));
                }
                let size = self.cache_size.map_or(0, |(_, size)| size);
                muted(ui, lang.tf("cache.usage", &[("size", &super::files::file_size(size))]));
                if ui.add_enabled(size > 0, super::super::widgets::CssButton::new(super::super::widgets::Kind::Outline, lang.tr("cache.clear"))).clicked() {
                    self.collect_garbage_to(true);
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
            section(&mut columns[1], lang.choose(("Connection", "Подключение", "Підключення")), |ui| {
                muted(ui, lang.choose(("Manage the native room connection and invitations.", "Настройте адрес комнаты и приглашения участников.", "Налаштуйте адресу кімнати й запрошення учасників.")));
                if ui.add(super::super::widgets::CssButton::new(super::super::widgets::Kind::Outline, lang.t("Multiplayer room"))).clicked() {
                    self.window = Window::Room;
                }
            });
            section(&mut columns[1], lang.choose(("Dubline projects", "Проекты Dubline", "Проєкти Dubline")), |ui| {
                muted(ui, lang.choose(("Open .dubline files with Dubline 2 when you double-click them.", "Открывать файлы .dubline в Dubline 2 двойным щелчком.", "Відкривати файли .dubline у Dubline 2 подвійним клацанням.")));
                // Read once: the check runs reg.exe, which must not happen every frame.
                let mut registered = *self.dialogs.association.get_or_insert_with(crate::desktop::association_registered);
                if super::super::widgets::toggle(ui, &mut registered, lang.choose(("Associate .dubline files", "Связать файлы .dubline", "Пов’язати файли .dubline")), false).changed() {
                    if let Err(error) = crate::desktop::set_association(registered) {
                        self.failure(error);
                    }
                    self.dialogs.association = None;
                }
            });
            section(&mut columns[0], lang.choose(("Updates", "Обновления", "Оновлення")), |ui| {
                muted(ui, lang.choose(("Check GitHub for a newer Dubline 2 release when the app starts.", "Проверять на GitHub новую версию Dubline 2 при запуске.", "Перевіряти на GitHub нову версію Dubline 2 під час запуску.")));
                let mut check = self.prefs.check_updates;
                if super::super::widgets::toggle(ui, &mut check, lang.choose(("Check for updates", "Проверять обновления", "Перевіряти оновлення")), false).changed() {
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
                    let mut prompt = super::super::prompt::Prompt::confirm(lang.tr("desktop.clearData.confirm").into(), super::super::prompt::PromptAction::ClearData);
                    prompt.danger = true;
                    self.ask(prompt);
                }
            });
            section(&mut columns[1], "", |ui| {
                egui::CollapsingHeader::new(lang.choose(("Diagnostics", "Расширенная диагностика", "Розширена діагностика"))).show(ui, |ui| self.build_info(ui));
            });
        });
        self.about_card(ui);
    }

    /// Deletes every scene, recording, imported file and setting, then restarts.
    pub(in crate::studio) fn clear_all_data(&mut self) {
        let lang = self.prefs.locale;
        self.stop();
        self.preview.load(None);
        self.host = None;
        let roots = [self.store.root().to_path_buf(), self.data_dir.clone()];
        let mut failed = None;
        for root in roots {
            if root.exists()
                && let Err(error) = std::fs::remove_dir_all(&root)
            {
                failed = Some(error);
            }
        }
        if let Some(error) = failed {
            self.failure(anyhow::anyhow!(lang.tf("desktop.clearData.error", &[("message", &error)])));
            return;
        }
        if let Ok(exe) = std::env::current_exe() {
            let _ = std::process::Command::new(exe).spawn();
        }
        self.close_confirmed = true;
        self.ctx.send_viewport_cmd(egui::ViewportCommand::Close);
    }

    fn project_room_settings(&mut self, ui: &mut Ui) {
        let lang = self.prefs.locale;
        if self.host.is_some() {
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
                lang.choose((
                    "Editing permissions",
                    "Права редактирования",
                    "Права редагування",
                )),
                |ui| {
                    let mut locked = self.scene.protect_timings;
                    ui.add_enabled_ui(self.can_moderate(), |ui| {
                        if ui
                            .horizontal(|ui| switch(ui, &mut locked, lang.t("Protect timings")))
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
                            lang.choose((
                                "Level dialogue",
                                "Выравнивать громкость реплик",
                                "Вирівнювати гучність реплік",
                            )),
                        );
                    });
                });
                muted(
                    ui,
                    lang.choose((
                        "Limited volume correction for recorded takes.",
                        "Небольшая коррекция громкости записанных дублей.",
                        "Невелика корекція гучності записаних дублів.",
                    )),
                );
                self.preview_buttons(ui, AudioSample::Normalize);
            });
            section(&mut cols[1], "", |ui| {
                ui.add_enabled_ui(!self.guest(), |ui| {
                    ui.horizontal(|ui| {
                        switch(
                            ui,
                            &mut mix.auto_duck_enabled,
                            lang.choose(("Auto-ducking", "Автодакинг", "Автоприглушення")),
                        );
                    });
                    muted(
                        ui,
                        lang.choose((
                            "Lowers original and backing audio while recorded takes play.",
                            "Приглушает оригинал и фон во время дублей.",
                            "Приглушує оригінал і фон під час дублів.",
                        )),
                    );
                    ui.add_enabled_ui(mix.auto_duck_enabled, |ui| {
                        percentage(ui, &mut mix.auto_duck_amount, 0.0..=0.8)
                    });
                });
            });
        });
        if mix != self.scene.mix && !self.guest() {
            self.edit_scene(|scene| {
                scene.mix = mix;
                Ok(())
            });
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
                        .button(lang.choose(("Listen", "Прослушать", "Прослухати")))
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
                        .button(lang.choose(("Another line", "Другая реплика", "Інша репліка")))
                        .clicked()
                    {
                        self.dialogs.preview_line = next;
                    }
                }
                AudioSample::Normalize => {
                    for (enabled, label) in [
                        (false, ("Listen before", "Прослушать до", "Прослухати до")),
                        (
                            true,
                            (
                                "Listen with leveling",
                                "Прослушать с выравниванием",
                                "Прослухати з вирівнюванням",
                            ),
                        ),
                    ] {
                        if ui.add(super::super::widgets::CssButton::new(super::super::widgets::Kind::Outline, lang.choose(label))).clicked()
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
                        RichText::new(lang.choose((
                            "About Dubline",
                            "О приложении",
                            "Про застосунок",
                        )))
                        .strong(),
                    );
                    muted(ui, format!("Dubline {}", env!("CARGO_PKG_VERSION")));
                    muted(ui, "dmbai009 · DubLine Source License 1.0");
                });
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.hyperlink_to(
                        lang.choose((
                            "GitHub repository",
                            "Репозиторий GitHub",
                            "Репозиторій GitHub",
                        )),
                        "https://github.com/dmbai009/dubline-2",
                    );
                });
            });
        });
    }

    fn build_card(&self, ui: &mut Ui) {
        section(ui, "", |ui| {
            egui::CollapsingHeader::new(self.prefs.locale.choose((
                "Build information",
                "Информация о сборке",
                "Інформація про збірку",
            )))
            .show(ui, |ui| self.build_info(ui));
        });
    }

    /// `Advanced diagnostics`: a read-only snapshot of existing counters, refreshed live.
    fn build_info(&self, ui: &mut Ui) {
        let lang = self.prefs.locale;
        let report = self.diagnostics(ui.ctx());
        ui.add(egui::Label::new(RichText::new(&report).monospace().size(11.0)).wrap().selectable(true));
        if ui.add(super::super::widgets::CssButton::new(super::super::widgets::Kind::Outline, lang.choose(("Copy", "Скопировать", "Скопіювати")))).clicked() {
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
        let role = if self.host.is_some() { "host" } else if self.guest.is_some() { "guest" } else { "single" };
        let locks: usize = self.remote_presence.iter().map(|(_, presence)| presence.editing.len()).sum();
        let cursors = self.remote_presence.iter().filter(|(_, presence)| presence.cursor.is_some()).count();
        [
            format!("build: Dubline {} · {}/{}", env!("CARGO_PKG_VERSION"), std::env::consts::OS, std::env::consts::ARCH),
            format!("gpu: {}", self.gpu),
            format!("frame: {:.1} ms", ctx.input(|input| input.stable_dt) * 1000.0),
            format!("timeline: {} cues · {} visible · zoom {:.0} px/s", self.scene.lines.len(), visible, zoom),
            format!("media: video {video}"),
            format!(
                "media: working copy {} · original {} · audio tracks {} (original {}, background {}) · separate original {} · background {}",
                media.original_video.is_some(),
                media.original_video_name.as_deref().unwrap_or("-"),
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
                self.edit_queue.len(),
                self.remote_presence.len(),
                cursors,
                locks,
            ),
            format!(
                "peers: serving {} · files from peers {}",
                self.peer_server.as_ref().map_or("-".to_owned(), |server| format!("port {} · {} files", server.port, server.info().have.len())),
                self.guest.as_ref().map_or(0, |guest| guest.peer_downloads()),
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

fn device(ui: &mut Ui, lang: Locale, title: Label, current: &mut String, devices: &[String]) {
    let title = lang.choose(title);
    let fallback = lang.choose((
        "System default",
        "Системное устройство по умолчанию",
        "Системний пристрій за замовчуванням",
    ));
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
