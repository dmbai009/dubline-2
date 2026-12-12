use super::*;
use egui::CornerRadius;

#[derive(Clone, Copy, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(super) enum Locale {
    English,
    #[default]
    Russian,
    Ukrainian,
}

impl Locale {
    /// The interface language, for widgets drawn without the studio at hand.
    pub(super) fn of(ctx: &Context) -> Self {
        ctx.data(|data| data.get_temp::<Locale>(egui::Id::unique("dubline-locale")).unwrap_or_default())
    }

    pub(super) fn remember(self, ctx: &Context) {
        ctx.data_mut(|data| data.insert_temp(egui::Id::unique("dubline-locale"), self));
    }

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
