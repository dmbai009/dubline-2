use super::*;
use egui::{Align, Button, CornerRadius, Layout};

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
            "Add line" => ("+ Реплика", "+ Репліка"),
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
        let mut load = |file: &str| {
            let data = fs::read(directory.join(file)).ok()?;
            fonts
                .font_data
                .insert(file.into(), Arc::new(egui::FontData::from_owned(data)));
            Some(file.to_owned())
        };
        let regular = load("segoeui.ttf");
        let semibold = load("seguisb.ttf");
        let bold = load("segoeuib.ttf");
        let mut fallbacks: Vec<String> = Vec::new();
        let emoji = load("seguiemj.ttf");
        // CJK captions and full-width symbols, as Chromium falls back on Windows.
        let cjk: Vec<String> = ["YuGothR.ttc", "malgun.ttf"]
            .into_iter()
            .filter_map(&mut load)
            .collect();
        if let Some(symbols) = fs::read(directory.join("seguisym.ttf"))
            .ok()
            .and_then(|data| super::fonts::without_emoji(&data))
        {
            fonts.font_data.insert(
                "seguisym.ttf".into(),
                Arc::new(egui::FontData::from_owned(symbols)),
            );
            fallbacks.push("seguisym.ttf".into());
        }
        fallbacks.extend(emoji);
        fallbacks.extend(cjk);
        let defaults = fonts
            .families
            .get(&egui::FontFamily::Proportional)
            .cloned()
            .unwrap_or_default();
        for (family, face) in [
            (egui::FontFamily::Proportional, regular.clone()),
            (egui::FontFamily::Name(SEMIBOLD.into()), semibold.or(regular.clone())),
            (egui::FontFamily::Name(BOLD.into()), bold.or(regular)),
        ] {
            let mut chain: Vec<String> = face.into_iter().collect();
            chain.extend(fallbacks.iter().cloned());
            chain.extend(defaults.iter().cloned());
            fonts.families.insert(family, chain);
        }
        let monospace = fonts.families.entry(egui::FontFamily::Monospace).or_default();
        monospace.extend(fallbacks.iter().cloned());
        ctx.set_fonts(fonts);
    }
}

/// Family names for the Segoe UI weights that match the original CSS font weights.
pub(super) const SEMIBOLD: &str = "semibold";
pub(super) const BOLD: &str = "bold";

pub(super) fn semibold(size: f32) -> FontId {
    FontId::new(size, egui::FontFamily::Name(SEMIBOLD.into()))
}

pub(super) fn bold(size: f32) -> FontId {
    FontId::new(size, egui::FontFamily::Name(BOLD.into()))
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
}
