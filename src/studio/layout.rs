use super::*;
use egui::{Align, Button, CornerRadius, CursorIcon, Frame, Layout, Margin, StrokeKind, UiBuilder};

#[derive(Clone, Copy, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(super) enum Locale {
    English,
    #[default]
    Russian,
    Ukrainian,
}

impl Locale {
    pub(super) fn choose<'a>(self, (en, ru, uk): (&'a str, &'a str, &'a str)) -> &'a str {
        match self {
            Self::English => en,
            Self::Russian => ru,
            Self::Ukrainian => uk,
        }
    }

    pub(super) fn t(self, english: &str) -> &str {
        if self == Self::English {
            return english;
        }
        let (russian, ukrainian) = match english {
            "Room" => ("Комната", "Кімната"),
            "Invitation" => ("Приглашение", "Запрошення"),
            "Single player" => ("Одиночная работа", "Одиночна робота"),
            "Guest" => ("Участник", "Учасник"),
            "Host" => ("Вы хост", "Ви хост"),
            "Chat" => ("Чат", "Чат"),
            "Room chat" => ("Чат комнаты", "Чат кімнати"),
            "Participants" => ("Участники", "Учасники"),
            "Online" => ("В сети", "У мережі"),
            "Offline" => ("Не в сети", "Поза мережею"),
            "You" => ("Вы", "Ви"),
            "recorded" => ("записано", "записано"),
            "claimed" => ("занято", "зайнято"),
            "Room chat is available in multiplayer." => (
                "Чат доступен в многопользовательской комнате.",
                "Чат доступний у багатокористувацькій кімнаті.",
            ),
            "Message… (Enter)" => ("Сообщение… (Enter)", "Повідомлення… (Enter)"),
            "Send" => ("Отправить", "Надіслати"),
            "Settings" => ("Настройки", "Налаштування"),
            "Files" => ("Файлы", "Файли"),
            "Audio" => ("Аудио", "Аудіо"),
            "Characters" => ("Роли и персонажи", "Ролі й персонажі"),
            "Next unrecorded" => ("Следующая реплика", "Наступна репліка"),
            "Search (Ctrl+F)" => ("Поиск (Ctrl+F)", "Пошук (Ctrl+F)"),
            "Find a caption or role" => (
                "Найти субтитр, номер или роль",
                "Знайти субтитр, номер або роль",
            ),
            "All takes" => ("Все дубли", "Усі дублі"),
            "Needs recording" => ("Требуется запись", "Потрібен запис"),
            "Dub" => ("Озвучка", "Озвучення"),
            "Edit" => ("Редактор", "Редактор"),
            "Add line" => ("＋ Реплика", "＋ Репліка"),
            "Timings protected" => ("Тайминги защищены", "Таймінги захищено"),
            "Protect timings" => ("Защитить тайминги", "Захистити таймінги"),
            "Undo" => ("Отменить", "Скасувати"),
            "Redo" => ("Повторить", "Повторити"),
            "Ready" => ("Готово", "Готово"),
            "Recorded" => ("Озвучено", "Озвучено"),
            "Editing mode · shared captions and timings" => (
                "Режим редактирования — совместная правка реплик и таймингов",
                "Режим редагування — спільне редагування реплік і таймінгів",
            ),
            "Project mix" => ("Микс проекта", "Мікс проєкту"),
            "Personal monitoring" => ("Личный мониторинг", "Особистий моніторинг"),
            "Monitoring volume" => ("Громкость мониторинга", "Гучність моніторингу"),
            "Fullscreen" => ("Полный экран", "Повний екран"),
            "Subtitles" => ("Субтитры", "Субтитри"),
            "Play" => ("Воспроизвести", "Відтворити"),
            "Pause" => ("Пауза", "Пауза"),
            "Open a video, .dubline project or Voxalike pack" => (
                "Открыть видео, проект .dubline или пакет Voxalike",
                "Відкрити відео, проєкт .dubline або пакет Voxalike",
            ),
            "Preparing video" => ("Подготовка видео", "Підготовка відео"),
            "Editing line" => ("Редактирование реплики", "Редагування репліки"),
            "Line inspector" => ("Инспектор реплики", "Інспектор репліки"),
            "Select a line on the timeline" => (
                "Выберите реплику на таймлайне",
                "Виберіть репліку на таймлайні",
            ),
            "Caption" => ("Текст субтитра", "Текст субтитру"),
            "Character track" => ("Дорожка персонажа", "Доріжка персонажа"),
            "In" => ("Начало, с", "Початок, с"),
            "Out" => ("Конец, с", "Кінець, с"),
            "Go to" => ("К реплике", "До репліки"),
            "Delete" => ("Удалить", "Видалити"),
            "Voice" => ("Голос", "Голос"),
            "Effects…" => ("Редактор эффектов", "Редактор ефектів"),
            "Take mix" => ("Микс дубля", "Мікс дубля"),
            "Voice preset" => ("Пресет реплики", "Пресет репліки"),
            "No effects" => ("Без эффекта", "Без ефекту"),
            "Apply changes" => ("Сохранить", "Зберегти"),
            "Discard" => ("Сбросить", "Скинути"),
            "Stop recording" => ("Стоп записи", "Зупинити запис"),
            "Record · R" => ("Записать · R", "Записати · R"),
            "Original" => ("Оригинал", "Оригінал"),
            "Play take" => ("Слушать дубль", "Слухати дубль"),
            "Release line" => ("Освободить реплику", "Звільнити репліку"),
            "Claim line" => ("Занять реплику", "Зайняти репліку"),
            "Volume" => ("Громкость", "Гучність"),
            "Pan" => ("Панорама", "Панорама"),
            "Trim silence" => ("Обрезать тишину", "Обрізати тишу"),
            "Take starts" => ("Начало дубля", "Початок дубля"),
            "Reset" => ("Сбросить", "Скинути"),
            "Pin current take" => ("Закрепить дубль", "Закріпити дубль"),
            "Needs retake" => ("Нужна перезапись", "Потрібен перезапис"),
            "Retake comment" => ("Комментарий к перезаписи", "Коментар до перезапису"),
            "Previous takes" => ("История дублей", "Історія дублів"),
            "Previous take" => ("Предыдущий дубль", "Попередній дубль"),
            "Pin" => ("Закрепить", "Закріпити"),
            "Restore" => ("Восстановить", "Відновити"),
            "Remove current take" => ("Удалить текущий дубль", "Видалити поточний дубль"),
            "Zoom" => ("Масштаб", "Масштаб"),
            "Cancel" => ("Отмена", "Скасувати"),
            "Clear" => ("Снять", "Зняти"),
            "Trash" => ("Корзина", "Кошик"),
            "Language" => ("Язык", "Мова"),
            "New role" => ("Новая роль", "Нова роль"),
            "Add" => ("Добавить", "Додати"),
            "Role effects…" => ("Эффекты роли", "Ефекти ролі"),
            "Move up" => ("Переместить выше", "Перемістити вище"),
            "Move down" => ("Переместить ниже", "Перемістити нижче"),
            "Unassigned" => ("Свободна", "Вільна"),
            "Claim" => ("Занять", "Зайняти"),
            "Release" => ("Освободить", "Звільнити"),
            "Open video, project or Voxalike pack…" => (
                "Открыть видео, проект или Voxalike…",
                "Відкрити відео, проєкт або Voxalike…",
            ),
            "Import subtitles…" => ("Импорт субтитров…", "Імпорт субтитрів…"),
            "Save project…" => ("Сохранить проект…", "Зберегти проєкт…"),
            "Export MP4…" => ("Экспорт MP4…", "Експорт MP4…"),
            "Export selected range…" => ("Экспорт фрагмента…", "Експорт фрагмента…"),
            "Export from original video…" => ("Экспорт из исходника…", "Експорт з оригіналу…"),
            "Export audio mix…" => ("Экспорт аудиомикса…", "Експорт аудіоміксу…"),
            "Export character stems…" => {
                ("Экспорт дорожек персонажей…", "Експорт доріжок персонажів…")
            }
            "Export subtitles" => ("Экспорт субтитров", "Експорт субтитрів"),
            "Export Voxalike pack…" => ("Экспорт Voxalike…", "Експорт Voxalike…"),
            "Scene library" => ("Сцены", "Сцени"),
            "Rename" => ("Переименовать", "Перейменувати"),
            "Untitled scene" => ("Сцена без названия", "Сцена без назви"),
            "New scene" => ("Новая сцена", "Нова сцена"),
            "Workspace moved" => ("Рабочая папка перенесена", "Робочу папку перенесено"),
            "Move workspace…" => ("Перенести рабочую папку…", "Перенести робочу папку…"),
            "Copying workspace" => ("Копирование рабочей папки", "Копіювання робочої папки"),
            "Internet relay" => ("Подключение через интернет", "Підключення через інтернет"),
            "Relay host:port" => ("Адрес ретранслятора:порт", "Адреса ретранслятора:порт"),
            "Enable relay" => ("Подключить ретранслятор", "Підключити ретранслятор"),
            "Stop relay" => ("Отключить ретранслятор", "Відключити ретранслятор"),
            "Waiting for relay" => ("Ожидание ретранслятора", "Очікування ретранслятора"),
            "Copy relay invitation" => (
                "Скопировать интернет-приглашение",
                "Скопіювати інтернет-запрошення",
            ),
            "No deleted lines" => ("Корзина пуста", "Кошик порожній"),
            "Switch to Dub mode to record" => (
                "Переключитесь в режим озвучки для записи",
                "Перемкніться в режим озвучення для запису",
            ),
            "Multiplayer room" => (
                "Многопользовательская комната",
                "Багатокористувацька кімната",
            ),
            "Audio mixer" => ("Аудиомикшер", "Аудіомікшер"),
            "Voice effects" => ("Эффекты голоса", "Ефекти голосу"),
            "Send the invitation and room code to participants who have Dubline 2." => (
                "Отправьте приглашение и код участникам, у которых установлен Dubline 2.",
                "Надішліть запрошення й код учасникам, у яких установлено Dubline 2.",
            ),
            "Host address" => ("Адрес хоста", "Адреса хоста"),
            "Copy invitation" => ("Копировать приглашение", "Копіювати запрошення"),
            "Copy code" => ("Копировать код", "Копіювати код"),
            "Nickname" => ("Имя", "Ім’я"),
            "Listen port" => ("Порт комнаты", "Порт кімнати"),
            "Host room" => ("Создать комнату", "Створити кімнату"),
            "Host invitation" => ("Приглашение хоста", "Запрошення хоста"),
            "Room code" => ("Код комнаты", "Код кімнати"),
            "Join room" => ("Войти в комнату", "Увійти до кімнати"),
            "Leave room" => ("Выйти из комнаты", "Вийти з кімнати"),
            "Close room" => ("Закрыть комнату", "Закрити кімнату"),
            "Room open" => ("Комната открыта", "Кімнату відкрито"),
            "Room closed" => ("Комната закрыта", "Кімнату закрито"),
            "Connected to room" => ("Подключено к комнате", "Підключено до кімнати"),
            "Room updated" => ("Синхронизировано", "Синхронізовано"),
            "Joining room" => ("Подключение к комнате", "Підключення до кімнати"),
            "Retry take upload" => ("Повторить отправку дубля", "Повторити надсилання дубля"),
            "Take uploaded" => ("Дубль отправлен", "Дубль надіслано"),
            "Take saved" => ("Дубль сохранён", "Дубль збережено"),
            "Recording" => ("Идёт запись", "Триває запис"),
            "Scene loaded" => ("Сцена открыта", "Сцену відкрито"),
            "Importing scene" => ("Импорт сцены", "Імпорт сцени"),
            "Saving project" => ("Сохранение проекта", "Збереження проєкту"),
            "The line changed in the room" => (
                "Другой участник изменил реплику",
                "Інший учасник змінив репліку",
            ),
            "Mute" => ("Без звука", "Без звуку"),
            "Solo" => ("Соло", "Соло"),
            "Background / M&E" => ("Фон / музыка и эффекты", "Фон / музика й ефекти"),
            "Auto-duck source audio" => (
                "Приглушать оригинал во время дубля",
                "Приглушувати оригінал під час дублю",
            ),
            "Depth" => ("Глубина", "Глибина"),
            "Level voices" => ("Выровнять громкость голосов", "Вирівняти гучність голосів"),
            "Apply mix" => ("Сохранить микс", "Зберегти мікс"),
            "Remove" => ("Убрать", "Прибрати"),
            "Microphone" => ("Микрофон", "Мікрофон"),
            "Playback device" => ("Устройство вывода", "Пристрій виведення"),
            "Default device" => ("Устройство по умолчанию", "Типовий пристрій"),
            "Refresh devices" => ("Обновить устройства", "Оновити пристрої"),
            "Microphone gain" => ("Усиление микрофона", "Підсилення мікрофона"),
            "ADR pre-roll" => ("Подготовка к записи", "Підготовка до запису"),
            "ADR cue volume" => ("Громкость сигнала записи", "Гучність сигналу запису"),
            "RNNoise for my takes" => ("RNNoise для моих дублей", "RNNoise для моїх дублів"),
            "Strength" => ("Интенсивность", "Інтенсивність"),
            "Apply scene voice settings" => (
                "Применить настройки голоса",
                "Застосувати налаштування голосу",
            ),
            "Save preferences" => ("Сохранить настройки", "Зберегти налаштування"),
            "Preferences saved" => ("Настройки сохранены", "Налаштування збережено"),
            "Choose a preset" => ("Выбрать пресет", "Вибрати пресет"),
            "Semitones" => ("Полутона", "Півтони"),
            "Dry / wet" => ("Сила эффекта", "Сила ефекту"),
            "Delay" => ("Задержка", "Затримка"),
            "Feedback" => ("Обратная связь", "Зворотний зв’язок"),
            "Add effect" => ("Добавить эффект", "Додати ефект"),
            "Apply chain" => ("Применить цепочку", "Застосувати ланцюжок"),
            "Link preset" => ("Привязать пресет", "Прив’язати пресет"),
            "Preview chain" => ("Прослушать цепочку", "Прослухати ланцюжок"),
            "Preset name" => ("Название пресета", "Назва пресета"),
            "Save preset" => ("Сохранить пресет", "Зберегти пресет"),
            "Update linked preset" => ("Обновить связанный пресет", "Оновити пов’язаний пресет"),
            "Moderator" => ("Модератор", "Модератор"),
            "Make moderator" => ("Назначить модератором", "Призначити модератором"),
            "Remove moderator" => ("Снять права модератора", "Зняти права модератора"),
            "Disconnect" => ("Отключить", "Від’єднати"),
            _ => return english,
        };
        match self {
            Self::Russian => russian,
            Self::Ukrainian => ukrainian,
            Self::English => english,
        }
    }
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(default)]
pub(super) struct StudioLayout {
    pub chat: bool,
    participants: f32,
    chat_width: f32,
    viewer: f32,
    upper: f32,
    role_column: f32,
}

impl Default for StudioLayout {
    fn default() -> Self {
        Self {
            chat: true,
            participants: 0.117,
            chat_width: 0.225,
            viewer: 0.50,
            upper: 0.46,
            role_column: 156.,
        }
    }
}

impl StudioLayout {
    pub(super) fn role_column(&self, width: f32) -> f32 {
        self.role_column.clamp(102., (width * 0.31).max(102.))
    }
    pub(super) fn resize_role_column(&mut self, width: f32, dx: f32) {
        self.role_column = (self.role_column(width) + dx).clamp(102., (width * 0.31).max(102.));
    }
}

pub(super) fn apply_style(ctx: &Context, theme: Theme) {
    use egui::FontFamily::Proportional;
    use egui::TextStyle::{Body, Button, Heading, Monospace, Small};
    set_palette(ctx, theme);
    ctx.all_styles_mut(|style| {
        style.spacing.item_spacing = Vec2::new(6., 5.);
        style.spacing.button_padding = Vec2::new(8., 4.);
        style.spacing.interact_size.y = 25.;
        style
            .text_styles
            .insert(Body, FontId::new(12.5, Proportional));
        style
            .text_styles
            .insert(Button, FontId::new(12.5, Proportional));
        style
            .text_styles
            .insert(Heading, FontId::new(17.0, Proportional));
        style
            .text_styles
            .insert(Small, FontId::new(10.5, Proportional));
        style.text_styles.insert(Monospace, FontId::monospace(11.5));
    });

    if let Some(directory) =
        std::env::var_os("WINDIR").map(|root| PathBuf::from(root).join("Fonts"))
    {
        let mut fonts = egui::FontDefinitions::default();
        let proportional = fonts
            .families
            .entry(egui::FontFamily::Proportional)
            .or_default();
        for (index, file) in ["segoeui.ttf", "seguisym.ttf"].into_iter().enumerate() {
            if let Ok(data) = fs::read(directory.join(file)) {
                fonts
                    .font_data
                    .insert(file.into(), Arc::new(egui::FontData::from_owned(data)));
                proportional.insert(index.min(proportional.len()), file.into());
            }
        }
        ctx.set_fonts(fonts);
    }
}

pub(super) fn set_palette(ctx: &Context, theme: Theme) {
    Palette::install(ctx, theme);
    let palette = theme.palette();
    let mut visuals = if theme == Theme::Light {
        egui::Visuals::light()
    } else {
        egui::Visuals::dark()
    };
    visuals.panel_fill = palette.bg;
    visuals.window_fill = palette.panel;
    visuals.window_stroke = Stroke::new(1., palette.border);
    visuals.extreme_bg_color = palette.bg;
    visuals.faint_bg_color = palette.raised;
    visuals.text_edit_bg_color = Some(palette.control);
    visuals.selection = egui::style::Selection {
        bg_fill: palette.accent.gamma_multiply(0.36),
        stroke: Stroke::new(1., palette.accent_text),
    };
    visuals.override_text_color = Some(palette.text);
    visuals.hyperlink_color = palette.accent_text;
    for (widget, fill, line) in [
        (
            &mut visuals.widgets.noninteractive,
            palette.panel,
            palette.border,
        ),
        (
            &mut visuals.widgets.inactive,
            palette.control,
            palette.border,
        ),
        (
            &mut visuals.widgets.hovered,
            palette.raised,
            palette.border_strong,
        ),
        (&mut visuals.widgets.active, palette.raised, palette.accent),
        (&mut visuals.widgets.open, palette.raised, palette.border),
    ] {
        widget.bg_fill = fill;
        widget.weak_bg_fill = fill;
        widget.bg_stroke = Stroke::new(1.0, line);
        widget.corner_radius = CornerRadius::same(6);
        widget.expansion = 0.0;
    }
    ctx.set_theme(if theme == Theme::Light {
        egui::Theme::Light
    } else {
        egui::Theme::Dark
    });
    ctx.set_visuals(visuals);
}

pub(super) fn progress_strip(ui: &mut Ui, width: f32, fraction: f32) {
    let palette = Palette::of(ui.ctx());
    let (rect, _) = ui.allocate_exact_size(Vec2::new(width, 5.), Sense::hover());
    ui.painter().rect_filled(rect, 3, palette.control);
    let fill = width * fraction.clamp(0., 1.);
    if fill > 0. {
        ui.painter().rect_filled(
            Rect::from_min_size(rect.min, Vec2::new(fill, rect.height())),
            3,
            palette.accent,
        );
    }
}

impl Studio {
    pub(super) fn edit_inspector(&mut self, ui: &mut Ui) {
        let palette = self.prefs.theme.palette();
        let lang = self.prefs.locale;
        let selected = self.draft.clone();
        ui.horizontal(|ui| {
            ui.label(RichText::new(lang.t("Editing line")).size(15.).strong());
            if let Some(line) = &selected {
                ui.label(RichText::new(format!("#{}", line.id)).color(palette.muted));
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.label(RichText::new(lang.t("Edit")).small().strong().color(MINT));
            });
        });
        ui.separator();
        let Some(mut draft) = selected else {
            ui.label(
                RichText::new(lang.t("Select a line on the timeline")).color(palette.secondary),
            );
            return;
        };
        let Some(current) = self
            .scene
            .lines
            .iter()
            .find(|line| line.id == draft.id)
            .cloned()
        else {
            self.draft = None;
            self.draft_base = None;
            return;
        };
        let base = self
            .draft_base
            .clone()
            .filter(|line| line.id == current.id)
            .unwrap_or_else(|| current.clone());
        let wide = ui.available_width() >= 360.;
        let mut command = None;
        let mut show_form = |form: &mut Ui| {
            form.label(RichText::new(lang.t("Caption")).color(palette.secondary));
            form.add(
                egui::TextEdit::multiline(&mut draft.caption)
                    .desired_rows(3)
                    .char_limit(2000)
                    .desired_width(f32::INFINITY),
            );
            form.label(RichText::new(lang.t("Character track")).color(palette.secondary));
            egui::ComboBox::from_id_salt("editor-character")
                .width(form.available_width())
                .selected_text(&draft.character)
                .show_ui(form, |ui| {
                    for role in &self.scene.roles {
                        ui.selectable_value(&mut draft.character, role.clone(), role);
                    }
                });
            form.columns(2, |columns| {
                for (column, label, time) in [("In", &mut draft.start), ("Out", &mut draft.end)]
                    .into_iter()
                    .enumerate()
                    .map(|(index, (label, time))| (index, label, time))
                {
                    let field = &mut columns[column];
                    field.label(RichText::new(lang.t(label)).color(palette.secondary));
                    field.add_enabled(
                        !self.scene.protect_timings,
                        egui::DragValue::new(time)
                            .speed(0.01)
                            .range(0.0..=self.duration())
                            .fixed_decimals(2),
                    );
                }
            });
            if base != current && draft != current {
                form.colored_label(palette.accent_text, lang.t("The line changed in the room"));
            }
            form.horizontal_wrapped(|ui| {
                let save =
                    Button::new(lang.t("Apply changes")).fill(Color32::from_rgb(12, 142, 103));
                if ui.add_enabled(draft != current, save).clicked() {
                    command = Some("save");
                }
                if ui.button(lang.t("Go to")).clicked() {
                    command = Some("seek");
                }
                if ui
                    .add_enabled(
                        !self.scene.protect_timings && !self.guest(),
                        Button::new(lang.t("Delete")).fill(Color32::from_rgb(85, 38, 38)),
                    )
                    .clicked()
                {
                    command = Some("delete");
                }
                if draft != current && ui.small_button(lang.t("Discard")).clicked() {
                    command = Some("discard");
                }
            });
        };
        let prefs = self.prefs.locale;
        let count = self
            .scene
            .effects_for(&current, &current.take)
            .iter()
            .filter(|effect| effect.enabled)
            .count();
        let preset = current
            .take
            .voice_preset_id
            .as_ref()
            .and_then(|id| self.scene.voice_presets.get(id))
            .map(|preset| preset.name.clone());
        let mut effect_editor = false;
        egui::ScrollArea::vertical()
            .auto_shrink([false; 2])
            .id_salt("editor-inspector")
            .show(ui, |ui| {
                let mut voice = |ui: &mut Ui| {
                    ui.horizontal_wrapped(|ui| {
                        ui.label(RichText::new(prefs.t("Voice")).strong());
                        if ui.small_button(prefs.t("Effects…")).clicked() {
                            effect_editor = true;
                        }
                    });
                    ui.label(RichText::new(prefs.t("Voice preset")).color(palette.secondary));
                    if let Some(preset) = &preset {
                        ui.label(preset);
                    }
                    ui.label(
                        RichText::new(if count == 0 {
                            prefs.t("No effects").to_owned()
                        } else {
                            format!("{count}")
                        })
                        .small()
                        .color(palette.secondary),
                    );
                };
                if wide {
                    ui.columns(2, |columns| {
                        show_form(&mut columns[0]);
                        voice(&mut columns[1]);
                    });
                } else {
                    show_form(ui);
                    ui.separator();
                    voice(ui);
                }
            });
        drop(show_form);
        if effect_editor {
            self.open_effects(FxTarget::Line(current.id));
        }
        match command {
            Some("save") => {
                if let Err(error) = self.submit_editor_lines(&[(&base, draft.clone())]) {
                    self.failure(error);
                }
            }
            Some("seek") => {
                self.seek(draft.start);
                self.timeline_seek = true;
            }
            Some("delete") => {
                self.delete_lines(BTreeSet::from([draft.id]));
                return;
            }
            Some("discard") => {
                draft = current;
                self.draft_base = Some(draft.clone());
            }
            _ => {}
        }
        self.draft = Some(draft);
    }

    pub(super) fn workspace(&mut self, ui: &mut Ui) {
        let palette = self.prefs.theme.palette();
        let rect = ui.max_rect();
        let p = ui.painter();
        p.rect_filled(rect, 0, palette.bg);
        let head = Rect::from_min_max(rect.min, Pos2::new(rect.right(), rect.top() + 43.0));
        let status = Rect::from_min_max(Pos2::new(rect.left(), rect.bottom() - 25.0), rect.max);
        p.rect_filled(head, 0, Color32::from_rgb(22, 22, 27));
        p.hline(
            head.x_range(),
            head.bottom(),
            Stroke::new(1., palette.border),
        );
        p.rect_filled(status, 0, palette.panel);
        let bounds = Rect::from_min_max(
            Pos2::new(rect.left() + 6., head.bottom() + 6.),
            Pos2::new(rect.right() - 6., status.top() - 5.),
        );
        let part_w = (bounds.width() * self.prefs.layout.participants).clamp(153., 295.);
        let participants = Rect::from_min_size(bounds.min, Vec2::new(part_w, bounds.height()));
        let area = Rect::from_min_max(
            Pos2::new(participants.right() + 6., bounds.top()),
            bounds.max,
        );
        let top = Rect::from_min_size(
            area.min,
            Vec2::new(
                area.width(),
                area.height() * self.prefs.layout.upper.clamp(0.33, 0.68),
            ),
        );
        let bottom = Rect::from_min_max(Pos2::new(area.left(), top.bottom() + 6.), area.max);
        let chat_w = if self.prefs.layout.chat {
            (top.width() * self.prefs.layout.chat_width).clamp(174., (top.width() - 515.).max(174.))
        } else {
            0.
        };
        let chat = Rect::from_min_size(
            Pos2::new(top.right() - chat_w, top.top()),
            Vec2::new(chat_w, top.height()),
        );
        let work_w = top.width() - if chat_w > 0. { chat_w + 6. } else { 0. };
        let video_w = (work_w * self.prefs.layout.viewer).clamp(231., (work_w - 237.).max(231.));
        let viewer = Rect::from_min_size(top.min, Vec2::new(video_w, top.height()));
        let inspector = Rect::from_min_max(
            Pos2::new(viewer.right() + 6., top.top()),
            Pos2::new(top.left() + work_w, top.bottom()),
        );
        self.header(&mut child(ui, "header", head, Vec2::new(10., 7.)));
        self.status_bar(&mut child(ui, "status", status, Vec2::new(10., 2.)));
        self.participants_panel(&mut card(ui, "participants", participants, Vec2::splat(9.)));
        self.viewer(&mut card(ui, "viewer", viewer, Vec2::new(5., 4.)));
        self.inspector(&mut card(ui, "inspector", inspector, Vec2::splat(10.)));
        if chat_w > 0. {
            self.chat_panel(&mut card(ui, "chat", chat, Vec2::splat(8.)));
        }
        self.timeline(&mut card(ui, "timeline", bottom, Vec2::new(7., 6.)));

        let widths = ["participants-split", "viewer-split", "chat-split"];
        let mut moved = false;
        for (name, section, width, increase) in [
            (widths[0], participants, bounds.width(), 1.0),
            (widths[1], viewer, work_w, 1.0),
            (widths[2], inspector, top.width(), -1.0),
        ]
        .into_iter()
        .take(if chat_w > 0. { 3 } else { 2 })
        {
            let handle = Rect::from_min_size(section.right_top(), Vec2::new(6., section.height()));
            let response = splitter(ui, name, handle, false);
            if response.dragged() {
                let delta = ui.input(|input| input.pointer.delta().x) / width * increase;
                match name {
                    "participants-split" => {
                        self.prefs.layout.participants = (part_w / width + delta).clamp(0.08, 0.24)
                    }
                    "viewer-split" => {
                        self.prefs.layout.viewer = (video_w / width + delta).clamp(0.30, 0.70)
                    }
                    _ => self.prefs.layout.chat_width = (chat_w / width + delta).clamp(0.14, 0.37),
                };
                ui.ctx().request_repaint();
            }
            moved |= response.drag_stopped();
        }
        let handle = Rect::from_min_size(top.left_bottom(), Vec2::new(top.width(), 6.));
        let response = splitter(ui, "timeline-split", handle, true);
        if response.dragged() {
            let delta = ui.input(|input| input.pointer.delta().y) / area.height();
            self.prefs.layout.upper = (self.prefs.layout.upper + delta).clamp(0.33, 0.68);
            ui.ctx().request_repaint();
        }
        if moved || response.drag_stopped() {
            let _ = self.save_prefs();
        }
    }

    fn participants_panel(&mut self, ui: &mut Ui) {
        let palette = self.prefs.theme.palette();
        let lang = self.prefs.locale;
        let mut moderation = None;
        ui.horizontal(|ui| {
            section_title(ui, lang.t("Participants"));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui.small_button("☰").on_hover_text(lang.t("Room")).clicked() {
                    self.window = Window::Room;
                }
            });
        });
        ui.separator();
        let names = if self.local() {
            vec![self.prefs.name.clone()]
        } else {
            self.participants.clone()
        };
        let offline: BTreeSet<_> = self
            .scene
            .role_claims
            .values()
            .chain(
                self.scene
                    .lines
                    .iter()
                    .filter_map(|line| line.take.recorded_by.as_ref()),
            )
            .filter(|name| !names.contains(name))
            .cloned()
            .collect();
        egui::ScrollArea::vertical()
            .auto_shrink([false; 2])
            .show(ui, |ui| {
                for (group, active) in [(names, true), (offline.into_iter().collect(), false)] {
                    if group.is_empty() {
                        continue;
                    }
                    ui.add_space(4.);
                    section_title(
                        ui,
                        &format!(
                            "{} · {}",
                            lang.t(if active { "Online" } else { "Offline" }),
                            group.len()
                        ),
                    );
                    for (index, name) in group.iter().enumerate() {
                        let me = name == &self.prefs.name;
                        let moderator = self.moderators.contains(name);
                        let color = participant_color(name);
                        let recorded = self
                            .scene
                            .lines
                            .iter()
                            .filter(|line| line.take.recorded_by.as_ref() == Some(name))
                            .count();
                        let claimed = self
                            .scene
                            .role_claims
                            .values()
                            .filter(|owner| *owner == name)
                            .count();
                        let card = Frame::new()
                            .inner_margin(Margin::same(7))
                            .corner_radius(6)
                            .fill(if me {
                                Color32::from_rgb(37, 31, 30)
                            } else {
                                palette.raised
                            })
                            .stroke(Stroke::new(
                                1.,
                                if me {
                                    Color32::from_rgb(107, 71, 46)
                                } else {
                                    palette.border
                                },
                            ))
                            .show(ui, |ui| {
                                ui.set_min_width(ui.available_width());
                                ui.horizontal(|ui| {
                                    let (badge, _) =
                                        ui.allocate_exact_size(Vec2::splat(27.), Sense::hover());
                                    ui.painter().circle_filled(
                                        badge.center(),
                                        13.,
                                        if active {
                                            color
                                        } else {
                                            color.gamma_multiply(0.6)
                                        },
                                    );
                                    let initials: String = name
                                        .chars()
                                        .take(2)
                                        .flat_map(char::to_uppercase)
                                        .take(2)
                                        .collect();
                                    ui.painter().text(
                                        badge.center(),
                                        egui::Align2::CENTER_CENTER,
                                        initials,
                                        FontId::proportional(11.),
                                        Color32::WHITE,
                                    );
                                    if active {
                                        ui.painter().circle_filled(
                                            badge.right_bottom() - Vec2::splat(4.),
                                            3.,
                                            MINT,
                                        );
                                    }
                                    ui.add(
                                        egui::Label::new(RichText::new(name).strong()).truncate(),
                                    );
                                    if active && (me || moderator || index == 0 && !self.local()) {
                                        ui.label(
                                            RichText::new(if me {
                                                lang.t("You")
                                            } else if moderator {
                                                lang.t("Moderator")
                                            } else {
                                                lang.t("Host")
                                            })
                                            .small()
                                            .color(palette.accent_text),
                                        );
                                    }
                                });
                                ui.label(
                                    RichText::new(format!(
                                        "{} {recorded}    {} {claimed}",
                                        lang.t("recorded"),
                                        lang.t("claimed")
                                    ))
                                    .small()
                                    .color(palette.secondary),
                                );
                            });
                        if active && !me && self.host.is_some() {
                            card.response.context_menu(|ui| {
                                if ui
                                    .button(lang.t(if moderator {
                                        "Remove moderator"
                                    } else {
                                        "Make moderator"
                                    }))
                                    .clicked()
                                {
                                    moderation = Some(Edit::SetModerator {
                                        participant: name.clone(),
                                        enabled: !moderator,
                                    });
                                    ui.close();
                                }
                                if ui.button(lang.t("Disconnect")).clicked() {
                                    moderation = Some(Edit::DisconnectParticipant(name.clone()));
                                    ui.close();
                                }
                            });
                        }
                    }
                }
            });
        if let Some(command) = moderation {
            self.edit_room(command);
        }
    }

    fn chat_panel(&mut self, ui: &mut Ui) {
        let palette = self.prefs.theme.palette();
        let lang = self.prefs.locale;
        section_title(ui, lang.t("Room chat"));
        ui.separator();
        let height = (ui.available_height() - 32.).max(30.);
        egui::ScrollArea::vertical()
            .id_salt("studio-chat")
            .max_height(height)
            .stick_to_bottom(true)
            .auto_shrink([false; 2])
            .show(ui, |ui| {
                ui.set_min_height(height);
                if self.local() {
                    ui.label(
                        RichText::new(lang.t("Room chat is available in multiplayer."))
                            .color(palette.secondary),
                    );
                    if ui.button(lang.t("Room")).clicked() {
                        self.window = Window::Room;
                    }
                }
                for message in &self.messages {
                    ui.horizontal_wrapped(|ui| {
                        ui.label(
                            RichText::new(&message.author)
                                .strong()
                                .color(participant_color(&message.author)),
                        );
                        ui.label(&message.text);
                    });
                }
            });
        let enabled = !self.local();
        ui.add_enabled_ui(enabled, |ui| {
            ui.horizontal(|ui| {
                let width = (ui.available_width() - 32.).max(50.);
                let input = ui.add(
                    egui::TextEdit::singleline(&mut self.message)
                        .hint_text(lang.t("Message… (Enter)"))
                        .char_limit(1000)
                        .desired_width(width),
                );
                let enter =
                    input.lost_focus() && ui.input(|input| input.key_pressed(egui::Key::Enter));
                if (ui
                    .add(Button::new("➤").fill(Color32::from_rgb(109, 53, 187)))
                    .on_hover_text(lang.t("Send"))
                    .clicked()
                    || enter)
                    && !self.message.trim().is_empty()
                {
                    let message = std::mem::take(&mut self.message);
                    self.edit_room(Edit::Chat(message));
                    input.request_focus();
                }
            });
        });
    }
}

pub(super) fn section_title(ui: &mut Ui, title: &str) {
    let palette = Palette::of(ui.ctx());
    ui.label(
        RichText::new(title.to_uppercase())
            .size(10.7)
            .strong()
            .color(palette.secondary),
    );
}

fn participant_color(name: &str) -> Color32 {
    let index = name.bytes().fold(0usize, |acc, byte| {
        acc.wrapping_mul(31).wrapping_add(usize::from(byte))
    });
    [
        Color32::from_rgb(191, 52, 132),
        Color32::from_rgb(102, 77, 170),
        Color32::from_rgb(37, 135, 154),
        Color32::from_rgb(52, 137, 79),
        Color32::from_rgb(174, 94, 37),
    ][index % 5]
}

fn child(ui: &mut Ui, id: &str, rect: Rect, inset: Vec2) -> Ui {
    let mut child = ui.new_child(
        UiBuilder::new()
            .id_salt(id)
            .max_rect(rect.shrink2(inset))
            .layout(Layout::top_down(Align::Min)),
    );
    child.set_clip_rect(rect.intersect(ui.clip_rect()));
    child
}

fn card(ui: &mut Ui, id: &str, rect: Rect, inset: Vec2) -> Ui {
    let palette = Palette::of(ui.ctx());
    ui.painter().rect(
        rect,
        CornerRadius::same(8),
        palette.panel,
        Stroke::new(1., palette.border),
        StrokeKind::Inside,
    );
    child(ui, id, rect, inset)
}

fn splitter(ui: &mut Ui, name: &str, handle: Rect, horizontal: bool) -> egui::Response {
    let palette = Palette::of(ui.ctx());
    let direction = if horizontal {
        CursorIcon::ResizeVertical
    } else {
        CursorIcon::ResizeHorizontal
    };
    let response = ui
        .interact(handle, ui.scope_id().with(name), Sense::drag())
        .on_hover_and_drag_cursor(direction);
    if response.hovered() || response.dragged() {
        let fill = if horizontal {
            Vec2::new(handle.width() - 10., 2.)
        } else {
            Vec2::new(2., handle.height() - 10.)
        };
        ui.painter().rect_filled(
            Rect::from_center_size(handle.center(), fill),
            2,
            palette.accent,
        );
    }
    response
}
