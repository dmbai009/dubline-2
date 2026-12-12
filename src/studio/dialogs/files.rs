use super::*;
use std::{io, mem};

const PACK: Label = ("Packs", "Паки", "Паки");
const VIDEO: Label = (
    "Video and subtitles",
    "Видео и субтитры",
    "Відео й субтитри",
);
const PROJECTS: Label = ("Projects", "Проекты", "Проєкти");
const EXPORT: Label = ("Export", "Экспорт", "Експорт");
const PICK: Label = ("Choose a file", "Выбрать файл", "Вибрати файл");
const NO_FILE: Label = ("No file selected", "Файл не выбран", "Файл не вибрано");

impl Studio {
    pub(super) fn files_tabs(&mut self, ui: &mut Ui) {
        let lang = self.prefs.locale;
        let options = [
            (FilesTab::Packs, lang.choose(PACK)),
            (FilesTab::Video, lang.choose(VIDEO)),
            (FilesTab::Projects, lang.choose(PROJECTS)),
            (FilesTab::Export, lang.choose(EXPORT)),
        ];
        let previous = self.dialogs.files;
        tabs(ui, "files-tabs", &mut self.dialogs.files, &options);
        if previous != self.dialogs.files {
            ui.ctx().request_repaint();
        }
    }

    pub(super) fn files_content(&mut self, ui: &mut Ui) {
        let lang = self.prefs.locale;
        let idle = self.task.is_none() && self.recording.is_none();
        let can_import = idle && !self.guest();
        ui.spacing_mut().item_spacing.y = 12.0;
        match self.dialogs.files {
            FilesTab::Packs => self.packs_tab(ui, can_import),
            FilesTab::Video => self.video_tab(ui, can_import, idle),
            FilesTab::Projects => {
                section(
                    ui,
                    lang.choose((
                        "Open a Dubline project (.dubline)",
                        "Открыть проект Dubline (.dubline)",
                        "Відкрити проєкт Dubline (.dubline)",
                    )),
                    |ui| {
                        muted(ui, lang.choose(("Open a saved project as a new scene with its media and takes.", "Откройте сохранённый проект в новой сцене вместе с медиа и дублями.", "Відкрийте збережений проєкт у новій сцені разом із медіа й дублями.")));
                        if ui
                            .add_enabled(can_import, super::super::widgets::CssButton::new(super::super::widgets::Kind::Outline, lang.choose(PICK)))
                            .clicked()
                            && let Some(path) = pick("Dubline", &["dubline"])
                        {
                            self.open_path(path);
                        }
                    },
                );
                section(
                    ui,
                    lang.choose((
                        "Save a Dubline project (.dubline)",
                        "Сохранить проект Dubline (.dubline)",
                        "Зберегти проєкт Dubline (.dubline)",
                    )),
                    |ui| {
                        muted(ui, lang.choose(("Save the scene with its media, recordings, edits, and project mix.", "Сохраните сцену с медиа, записями, правками и миксом проекта.", "Збережіть сцену з медіа, записами, правками й міксом проєкту.")));
                        if ui
                            .add_enabled(
                                can_import && self.scene.media.video.is_some(),
                                super::super::widgets::CssButton::new(super::super::widgets::Kind::Outline, lang.choose((
                                    "Save project",
                                    "Сохранить проект",
                                    "Зберегти проєкт",
                                ))),
                            )
                            .clicked()
                        {
                            self.save_project();
                        }
                    },
                );
            }
            FilesTab::Export => self.export_tab(ui, idle),
        }
    }

    fn packs_tab(&mut self, ui: &mut Ui, can_import: bool) {
        let lang = self.prefs.locale;
        section(
            ui,
            lang.choose((
                "Import a Voxalike pack (.zip)",
                "Импорт пака Voxalike (.zip)",
                "Імпорт пака Voxalike (.zip)",
            )),
            |ui| {
                muted(
                    ui,
                    lang.choose((
                        "Voxalike and The Choicer Voicer scene archives.",
                        "Поддерживаются архивы сцен Voxalike и The Choicer Voicer.",
                        "Підтримуються архіви сцен Voxalike і The Choicer Voicer.",
                    )),
                );
                if ui
                    .add_enabled(
                        can_import,
                        super::super::widgets::CssButton::new(super::super::widgets::Kind::Outline, lang.choose((
                            "Choose a ZIP archive",
                            "Выбрать ZIP-архив",
                            "Вибрати ZIP-архів",
                        ))),
                    )
                    .clicked()
                    && let Some(path) = pick("Voxalike ZIP", &["zip"])
                {
                    self.import_pack(path);
                }
            },
        );
        section(
            ui,
            lang.choose((
                "Voxalike Workshop link",
                "Ссылка на Voxalike Workshop",
                "Посилання на Voxalike Workshop",
            )),
            |ui| {
                muted(
                    ui,
                    lang.choose((
                        "Paste the pack page address to download and open it in the studio.",
                        "Вставьте адрес страницы пака, чтобы скачать его и открыть сцену.",
                        "Вставте адресу сторінки пака, щоб завантажити його й відкрити сцену.",
                    )),
                );
                ui.horizontal(|ui| {
                    // Field and button share one height and center line.
                    let open = super::super::widgets::CssButton::new(
                        super::super::widgets::Kind::Success,
                        lang.choose(("Open pack", "Открыть пак", "Відкрити пак")),
                    )
                    .min_size(Vec2::new(0.0, 30.0));
                    let edit_width = (ui.available_width() - open.natural_width(ui) - ui.spacing().item_spacing.x).max(80.0);
                    let entry = ui.add_sized(
                        [edit_width, 30.0],
                        egui::TextEdit::singleline(&mut self.dialogs.workshop)
                            .hint_text("https://voxalike.com/workshop/…")
                            .align(egui::Align2::LEFT_CENTER),
                    );
                    let enter =
                        entry.lost_focus() && ui.input(|input| input.key_pressed(egui::Key::Enter));
                    let ready = can_import && !self.dialogs.workshop.trim().is_empty();
                    if ui
                        .add_enabled(ready, open)
                        .clicked()
                        || (ready && enter)
                    {
                        self.import_workshop();
                    }
                });
                ui.hyperlink_to(
                    lang.choose(("Open Workshop", "Открыть Workshop", "Відкрити Workshop")),
                    "https://voxalike.com/workshop",
                );
            },
        );
        section(
            ui,
            lang.choose((
                "Saved packs",
                "Ранее загруженные паки",
                "Раніше завантажені паки",
            )),
            |ui| {
                let packs = self
                    .dialogs
                    .saved_packs
                    .get_or_insert_with(|| saved_packs(&self.store));
                if packs.is_empty() {
                    muted(
                        ui,
                        lang.choose((
                            "Imported packs appear here.",
                            "Здесь появятся импортированные паки.",
                            "Тут з’являться імпортовані паки.",
                        )),
                    );
                }
                let mut open = None;
                let mut copy = None;
                for (path, bytes) in packs {
                    let name = path.file_name().unwrap_or_default().to_string_lossy();
                    ui.horizontal(|ui| {
                        ui.vertical(|ui| {
                            ui.label(RichText::new(name.as_ref()).strong());
                            muted(ui, file_size(*bytes));
                        });
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if ui
                                .add_enabled(
                                    can_import,
                                    primary(lang.choose(("Start", "Запустить", "Запустити"))),
                                )
                                .clicked()
                            {
                                open = Some(path.clone());
                            }
                            if ui
                                .button(lang.choose(("Save a copy", "Скачать", "Завантажити")))
                                .clicked()
                                && let Some(target) = rfd::FileDialog::new()
                                    .set_file_name(name.as_ref())
                                    .add_filter("ZIP", &["zip"])
                                    .save_file()
                            {
                                copy = Some((path.clone(), target));
                            }
                        });
                    });
                }
                if let Some((source, target)) = copy {
                    self.begin("Saving project");
                    self.job(move || {
                        Event::Operation(
                            copy_pack(&source, &target)
                                .map(|()| format!("Saved {}", target.display())),
                        )
                    });
                }
                if let Some(path) = open {
                    self.open_path(path);
                }
            },
        );
    }

    fn import_pack(&mut self, path: PathBuf) {
        self.begin("Importing scene");
        let store = self.store.clone();
        self.job(move || {
            Event::NewScene((|| {
                let scene = voxalike::import(&path, &store)?;
                validate_scene_video(&scene, &store)?;
                let name = path.file_name().context("Invalid pack filename")?;
                let mut destination = store.root().join("packs");
                fs::create_dir_all(&destination)?;
                destination.push(name);
                if destination.is_file() {
                    destination = destination.with_file_name(format!(
                        "{}-{}.zip",
                        path.file_stem().unwrap_or_default().to_string_lossy(),
                        Uuid::new_v4()
                    ));
                }
                copy_pack(&path, &destination)?;
                Ok(scene)
            })())
        });
    }

    fn import_workshop(&mut self) {
        let lang = self.prefs.locale;
        if let Some(problem) = &self.storage_problem {
            let message = lang.tf("storage.error.unavailable", &[("message", problem)]);
            self.failure(anyhow::anyhow!(message));
            return;
        }
        let input = self.dialogs.workshop.clone();
        let store = self.store.clone();
        let unwritable = lang.tr("storage.error.unwritable");
        let cancel = self.begin("Downloading Voxalike pack");
        self.job(move || {
            Event::NewScene((|| {
                let pack = workshop::Pack::parse(&input)?;
                let dir = store.root().join("packs");
                // Name the storage folder when it is the problem, not just the system error.
                crate::workspace::check_writable(&dir)
                    .map_err(|error| anyhow::anyhow!(unwritable.replace("{message}", &format!("{error:#}"))))?;
                let mut file = tempfile::NamedTempFile::new_in(&dir)?;
                workshop::download(&pack, file.as_file_mut(), &cancel)?;
                let scene = voxalike::import(file.path(), &store)?;
                validate_scene_video(&scene, &store)?;
                file.as_file().sync_all()?;
                file.persist(dir.join(pack.filename()))?;
                Ok(scene)
            })())
        });
    }

    fn video_tab(&mut self, ui: &mut Ui, can_import: bool, idle: bool) {
        let lang = self.prefs.locale;
        section(
            ui,
            lang.choose((
                "Create a scene from video",
                "Создать сцену из видео",
                "Створити сцену з відео",
            )),
            |ui| {
                muted(ui, lang.choose(("Choose a video and optionally add subtitles and separate audio tracks.", "Выберите видео и при необходимости добавьте субтитры и отдельные аудиодорожки.", "Виберіть відео й за потреби додайте субтитри та окремі аудіодоріжки.")));
                ui.add_enabled_ui(can_import, |ui| {
                    let form = &mut self.dialogs.form;
                    path_field(
                        ui,
                        lang,
                        (
                            "Video (required)",
                            "Видео (обязательно)",
                            "Відео (обов’язково)",
                        ),
                        &mut form.video,
                        archive::VIDEO_EXTENSIONS,
                    );
                    embedded_subtitles(ui, lang, form);
                    path_field(
                        ui,
                        lang,
                        (
                            "Subtitles (optional)",
                            "Субтитры (необязательно)",
                            "Субтитри (необов’язково)",
                        ),
                        &mut form.subtitles,
                        &["ass", "ssa", "srt", "vtt"],
                    );
                    egui::CollapsingHeader::new(lang.choose((
                        "Additional audio (optional)",
                        "Дополнительный звук (необязательно)",
                        "Додатковий звук (необов’язково)",
                    )))
                    .show(ui, |ui| {
                        path_field(
                            ui,
                            lang,
                            ("Original audio", "Оригинальный звук", "Оригінальний звук"),
                            &mut form.original,
                            archive::AUDIO_EXTENSIONS,
                        );
                        path_field(
                            ui,
                            lang,
                            ("Backing audio", "Фоновый звук", "Фоновий звук"),
                            &mut form.backing,
                            archive::AUDIO_EXTENSIONS,
                        );
                    });
                    ui.label(
                        RichText::new(lang.choose((
                            "Scene title (optional)",
                            "Название сцены (необязательно)",
                            "Назва сцени (необов’язково)",
                        )))
                        .strong(),
                    );
                    ui.add(
                        egui::TextEdit::singleline(&mut form.title)
                            .desired_width(f32::INFINITY)
                            .char_limit(140),
                    );
                    if ui
                        .add_enabled(
                            form.video.is_some(),
                            primary(lang.choose((
                                "Create scene",
                                "Создать сцену",
                                "Створити сцену",
                            )))
                            .min_size(Vec2::new(ui.available_width(), 33.0)),
                        )
                        .clicked()
                    {
                        self.create_scene();
                    }
                    if self.scene.media.video.is_some()
                        && ui.add(super::super::widgets::CssButton::new(super::super::widgets::Kind::Outline, lang.t("Import subtitles…"))).clicked()
                    {
                        self.subtitles();
                    }
                });
            },
        );
        section(
            ui,
            lang.choose((
                "Local video on this device",
                "Локальное видео на этом устройстве",
                "Локальне відео на цьому пристрої",
            )),
            |ui| {
                muted(ui, lang.choose(("Open a local copy of the video or pack for preview. The shared scene keeps its media.", "Выберите свою копию видео или пака для просмотра. Медиа общей сцены не изменятся.", "Виберіть власну копію відео або пака для перегляду. Медіа спільної сцени не зміняться.")));
                ui.horizontal_wrapped(|ui| {
                    let active = self.scene.media.video.is_some();
                    if ui
                        .add_enabled(
                            idle && active,
                            super::super::widgets::CssButton::new(super::super::widgets::Kind::Outline, lang.choose((
                                "Choose ZIP or video",
                                "Выбрать ZIP или видео",
                                "Вибрати ZIP або відео",
                            ))),
                        )
                        .clicked()
                    {
                        let mut filters = archive::VIDEO_EXTENSIONS.to_vec();
                        filters.push("zip");
                        if let Some(path) = pick("Video or ZIP", &filters) {
                            let store = self.store.clone();
                            self.begin("Preparing video");
                            self.job(move || {
                                Event::LocalVideo((|| {
                                    let path =
                                        if archive::extension(&path).as_deref() == Some("zip") {
                                            let pack = voxalike::import(&path, &store)?;
                                            store.path(
                                                pack.media
                                                    .video
                                                    .as_deref()
                                                    .context("Pack has no video")?,
                                            )?
                                        } else {
                                            path
                                        };
                                    media::probe(&path)?;
                                    Ok(path)
                                })())
                            });
                        }
                    }
                    if let Some(path) = &self.local_video {
                        muted(ui, path.file_name().unwrap_or_default().to_string_lossy());
                        if ui
                            .add_enabled(
                                idle,
                                super::super::widgets::CssButton::new(super::super::widgets::Kind::Outline, lang.choose((
                                    "Use scene video",
                                    "Снова брать из сцены",
                                    "Знову брати зі сцени",
                                ))),
                            )
                            .clicked()
                        {
                            self.set_local_video(None);
                        }
                    }
                });
            },
        );
    }

    fn create_scene(&mut self) {
        let form = mem::take(&mut self.dialogs.form);
        let store = self.store.clone();
        let cancel = self.begin("Importing scene");
        let (tx, ctx) = (self.events.clone(), self.ctx.clone());
        let acceleration = self.prefs.acceleration;
        self.job(move || {
            let progress = |value: f32| {
                ensure!(!cancel.load(Ordering::Relaxed), "Import canceled");
                let _ = tx.send(Event::Progress(value));
                ctx.request_repaint();
                Ok(())
            };
            let notice = |problem| {
                let _ = tx.send(Event::CodecNotice(problem));
                ctx.request_repaint();
            };
            Event::NewScene(build_scene(form, &store, acceleration, &progress, &notice))
        });
    }

    pub(in crate::studio) fn set_local_video(&mut self, path: Option<PathBuf>) {
        let effective = path.clone().or_else(|| {
            self.scene
                .media
                .video
                .as_deref()
                .and_then(|key| self.store.path(key).ok())
        });
        self.local_video = path;
        self.preview_failed = false;
        self.texture = None;
        self.preview.load(effective);
        self.preview.request(self.position);
    }

    fn export_tab(&mut self, ui: &mut Ui, idle: bool) {
        let lang = self.prefs.locale;
        let source = self.scene.media.video.is_some();
        let exportable = idle && source && self.duration() > 0.0;
        section(
            ui,
            lang.choose(("Export video", "Экспорт видео", "Експорт відео")),
            |ui| {
                muted(
                    ui,
                    lang.choose((
                        "Render the project mix with the selected video quality.",
                        "Итоговый микс проекта с подходящим качеством видео.",
                        "Підсумковий мікс проєкту з вибраною якістю відео.",
                    )),
                );
                self.export_metadata(ui);
                let range = self.range;
                ui.horizontal(|ui| {
                    ui.label(lang.choose(("Export", "Экспортировать", "Експортувати")));
                    let whole = lang.choose(("Entire video", "Весь ролик", "Усе відео"));
                    let selection =
                        lang.choose(("Selected range", "Выбранный фрагмент", "Вибраний фрагмент"));
                    self.dialogs.export_range &= range.is_some();
                    egui::ComboBox::from_id_salt("export-range")
                        .selected_text(if self.dialogs.export_range {
                            selection
                        } else {
                            whole
                        })
                        .show_ui(ui, |ui| {
                            ui.selectable_value(&mut self.dialogs.export_range, false, whole);
                            ui.add_enabled_ui(range.is_some(), |ui| {
                                ui.selectable_value(&mut self.dialogs.export_range, true, selection)
                            });
                        });
                    if let Some((from, to)) = range.filter(|_| self.dialogs.export_range) {
                        muted(ui, format!("{} – {}", clock(from), clock(to)));
                    }
                });
                let export = &mut self.dialogs.export;
                ui.columns(3, |columns| {
                    for (ui, (quality, title, description)) in columns.iter_mut().zip([
                        (
                            VideoQuality::Working,
                            ("Working copy", "Рабочая версия", "Робоча версія"),
                            (
                                "Copy the working video stream when possible.",
                                "Копирование рабочего видеопотока, когда доступно.",
                                "Копіювання робочого відеопотоку, коли доступно.",
                            ),
                        ),
                        (
                            VideoQuality::Original,
                            ("Original quality", "Исходное качество", "Початкова якість"),
                            (
                                "Use the saved source video when available.",
                                "Используется сохранённый исходник, когда он доступен.",
                                "Використовується збережене джерело, якщо воно доступне.",
                            ),
                        ),
                        (
                            VideoQuality::Custom,
                            ("Custom", "Настраиваемый", "Налаштовуваний"),
                            (
                                "Set frame size, frame rate and bitrate.",
                                "Задайте разрешение, частоту кадров и битрейт.",
                                "Задайте роздільність, частоту кадрів і бітрейт.",
                            ),
                        ),
                    ]) {
                        let palette = Palette::of(ui.ctx());
                        let selected = quality == export.quality;
                        Frame::new()
                            .fill(if selected {
                                palette.control
                            } else {
                                palette.panel
                            })
                            .stroke(Stroke::new(
                                1.0,
                                if selected {
                                    palette.accent
                                } else {
                                    palette.border
                                },
                            ))
                            .inner_margin(9)
                            .corner_radius(7)
                            .show(ui, |ui| {
                                ui.set_min_size(Vec2::new(
                                    (ui.available_width() - 2.0).max(10.0),
                                    72.0,
                                ));
                                ui.radio_value(
                                    &mut export.quality,
                                    quality,
                                    RichText::new(lang.choose(title)).strong(),
                                );
                                muted(ui, lang.choose(description));
                            });
                    }
                });
                if export.quality == VideoQuality::Custom {
                    ui.horizontal_wrapped(|ui| {
                        choose_number(
                            ui,
                            "export-height",
                            lang.choose(("Height", "Разрешение", "Роздільність")),
                            &mut export.height,
                            &[0, 240, 360, 480, 720, 1080, 1440, 2160],
                            "p",
                            lang,
                        );
                        choose_number(
                            ui,
                            "export-fps",
                            "FPS",
                            &mut export.fps,
                            &[0, 15, 24, 25, 30, 50, 60],
                            "",
                            lang,
                        );
                        ui.checkbox(
                            &mut export.manual_bitrate,
                            lang.choose(("Manual bitrate", "Ручной битрейт", "Ручний бітрейт")),
                        );
                        if export.manual_bitrate {
                            ui.add(
                                egui::DragValue::new(&mut export.bitrate_mbps)
                                    .speed(0.1)
                                    .range(0.25..=80.0)
                                    .suffix(" Mbps"),
                            );
                        }
                    });
                }
                ui.horizontal(|ui| {
                    switch(
                        ui,
                        &mut export.signal,
                        lang.choose((
                            "Signal after saving",
                            "Сигнал после сохранения",
                            "Сигнал після збереження",
                        )),
                    );
                });
                let mix = &self.scene.mix;
                muted(
                    ui,
                    format!(
                        "{}: {:.0}%  ·  {}: {:.0}%",
                        lang.choose(("Backing", "Фон", "Фон")),
                        mix.backing.volume * 100.0,
                        lang.choose(("Dub", "Дубляж", "Дубляж")),
                        mix.dub.volume * 100.0
                    ),
                );
                if ui
                    .add_enabled(
                        exportable,
                        primary(lang.choose((
                            "Export video",
                            "Экспортировать видео",
                            "Експортувати відео",
                        ))),
                    )
                    .clicked()
                {
                    let options = *export;
                    self.export_media(Some(options), false, self.dialogs.export_range);
                }
            },
        );
        section(
            ui,
            lang.choose(("Audio (WAV)", "Аудиодорожки (WAV)", "Аудіодоріжки (WAV)")),
            |ui| {
                ui.horizontal_wrapped(|ui| {
                    if ui
                        .add_enabled(
                            idle && self
                                .scene
                                .lines
                                .iter()
                                .any(|line| line.take.asset.is_some()),
                            super::super::widgets::CssButton::new(super::super::widgets::Kind::Outline, lang.choose((
                                "Character stems (.zip)",
                                "Дорожки персонажей (.zip)",
                                "Доріжки персонажів (.zip)",
                            ))),
                        )
                        .clicked()
                    {
                        self.export_media(None, true, false);
                    }
                    if ui
                        .add_enabled(exportable, super::super::widgets::CssButton::new(super::super::widgets::Kind::Outline, lang.t("Export audio mix…")))
                        .clicked()
                    {
                        self.export_media(None, false, self.dialogs.export_range);
                    }
                });
            },
        );
        section(
            ui,
            lang.choose(("Subtitles", "Субтитры", "Субтитри")),
            |ui| {
                ui.horizontal(|ui| {
                    for (format, label) in [
                        (Format::Ass, "ASS"),
                        (Format::Srt, "SRT"),
                        (Format::Vtt, "WebVTT"),
                    ] {
                        if ui
                            .add_enabled(idle && !self.scene.lines.is_empty(), super::super::widgets::CssButton::new(super::super::widgets::Kind::Outline, label))
                            .clicked()
                        {
                            self.export_subtitles(format);
                        }
                    }
                });
            },
        );
        section(ui, "Voxalike ZIP", |ui| {
            if ui
                .add_enabled(exportable, super::super::widgets::CssButton::new(super::super::widgets::Kind::Outline, lang.t("Export Voxalike pack…")))
                .clicked()
            {
                self.export_pack();
            }
        });
    }

    fn export_metadata(&self, ui: &mut Ui) {
        let lang = self.prefs.locale;
        let Some(info) = self.info else { return };
        let asset = self.scene.media.video.as_deref().unwrap_or_default();
        let bytes = self
            .store
            .path(asset)
            .ok()
            .and_then(|path| fs::metadata(path).ok())
            .map(|meta| meta.len());
        let labels = [
            (
                ("Resolution", "Разрешение", "Роздільність"),
                format!("{} × {}", info.width, info.height),
            ),
            (
                ("Duration", "Длительность", "Тривалість"),
                clock(info.duration),
            ),
            (
                ("Frame rate", "Частота кадров", "Частота кадрів"),
                format!("{:.3}", info.fps),
            ),
            (
                (
                    "Video bitrate (est.)",
                    "Средний битрейт файла",
                    "Середній бітрейт файла",
                ),
                bytes
                    .map(|bytes| {
                        format!(
                            "{:.2} Mbps",
                            bytes as f64 * 8.0 / (info.duration * 1_000_000.0)
                        )
                    })
                    .unwrap_or_default(),
            ),
            (
                (
                    "Source container and size",
                    "Контейнер и размер",
                    "Контейнер і розмір",
                ),
                bytes
                    .map(|bytes| {
                        format!(
                            "{} · {}",
                            archive::extension(Path::new(asset))
                                .unwrap_or_default()
                                .to_uppercase(),
                            file_size(bytes)
                        )
                    })
                    .unwrap_or_default(),
            ),
            (
                ("Output", "Формат экспорта", "Формат експорту"),
                "MP4 · H.264 / AAC".into(),
            ),
        ];
        ui.columns(3, |columns| {
            for (index, (label, value)) in labels.into_iter().enumerate() {
                muted(&mut columns[index % 3], lang.choose(label));
                columns[index % 3].label(RichText::new(value).strong());
                columns[index % 3].add_space(5.0);
            }
        });
    }
}

fn choose_number(
    ui: &mut Ui,
    id: &str,
    label: &str,
    value: &mut u32,
    options: &[u32],
    suffix: &str,
    lang: Locale,
) {
    ui.label(label);
    let label = |n| {
        if n == 0 {
            lang.choose(("Source", "Исходное", "Початкове")).into()
        } else {
            format!("{n}{suffix}")
        }
    };
    egui::ComboBox::from_id_salt(id)
        .selected_text(label(*value))
        .show_ui(ui, |ui| {
            for &option in options {
                ui.selectable_value(value, option, label(option));
            }
        });
}

fn clock(seconds: f64) -> String {
    let seconds = seconds.max(0.0) as u64;
    format!("{}:{:02}", seconds / 60, seconds % 60)
}

pub(super) fn file_size(bytes: u64) -> String {
    format!("{:.1} MB", bytes as f64 / 1_048_576.0)
}

fn path_field(
    ui: &mut Ui,
    lang: Locale,
    title: Label,
    path: &mut Option<PathBuf>,
    extensions: &[&str],
) {
    ui.label(RichText::new(lang.choose(title)).strong());
    ui.horizontal_wrapped(|ui| {
        if ui.add(super::super::widgets::CssButton::new(super::super::widgets::Kind::Outline, lang.choose(PICK))).clicked()
            && let Some(selected) = pick(lang.choose(title), extensions)
        {
            *path = Some(selected);
        }
        let display = path
            .as_deref()
            .and_then(Path::file_name)
            .map(|p| p.to_string_lossy());
        muted(
            ui,
            display.as_deref().unwrap_or_else(|| lang.choose(NO_FILE)),
        );
        if path.is_some()
            && ui
                .small_button("×")
                .on_hover_text(lang.choose(("Clear selection", "Снять выбор", "Зняти вибір")))
                .clicked()
        {
            *path = None;
        }
    });
}

fn pick(label: &str, extensions: &[&str]) -> Option<PathBuf> {
    rfd::FileDialog::new()
        .add_filter(label, extensions)
        .pick_file()
}

fn saved_packs(store: &Store) -> Vec<(PathBuf, u64)> {
    let mut packs: Vec<_> = fs::read_dir(store.root().join("packs"))
        .into_iter()
        .flatten()
        .filter_map(|entry| {
            let entry = entry.ok()?;
            let path = entry.path();
            let meta = entry.metadata().ok()?;
            (meta.is_file() && archive::extension(&path).as_deref() == Some("zip"))
                .then_some((path, meta.len()))
        })
        .collect();
    packs.sort_by(|left, right| left.0.cmp(&right.0));
    packs
}

fn copy_pack(source: &Path, destination: &Path) -> Result<()> {
    archive::atomic_write(destination, |file| {
        io::copy(&mut fs::File::open(source)?, file)?;
        Ok(())
    })
}

fn validate_scene_video(scene: &Scene, store: &Store) -> Result<()> {
    if let Some(video) = &scene.media.video {
        let info = media::probe(&store.path(video)?)?;
        ensure!(
            scene
                .lines
                .iter()
                .all(|line| line.end <= info.duration + 0.25),
            "A subtitle extends past the scene video"
        );
    }
    Ok(())
}

fn build_scene(
    form: SceneForm,
    store: &Store,
    acceleration: media::Acceleration,
    progress: &dyn Fn(f32) -> Result<()>,
    notice: &dyn Fn(media::Unsupported),
) -> Result<Scene> {
    let path = form.video.context("Choose a video first")?;
    let lines = form.subtitles.as_deref().map(read_subtitles).transpose()?;
    let form = super::super::import::VideoImport {
        title: Some(form.title),
        lines,
        embedded: form.embedded,
        original: form.original,
        backing: form.backing,
    };
    super::super::import::import_video(store, &path, form, acceleration, progress, notice)
}

/// Lets the user choose among the subtitle tracks of a Matroska video.
fn embedded_subtitles(ui: &mut Ui, lang: Locale, form: &mut SceneForm) {
    use super::super::import::Embedded;
    let Some(video) = form.video.clone() else {
        form.embedded_tracks = None;
        return;
    };
    if form.embedded_tracks.as_ref().is_none_or(|(path, _)| *path != video) {
        let matroska = matches!(archive::extension(&video).as_deref(), Some("mkv" | "webm"));
        let tracks = if matroska { crate::mkv::subtitle_tracks(&video).unwrap_or_default() } else { Vec::new() };
        form.embedded = Embedded::Default;
        form.embedded_tracks = Some((video, tracks));
    }
    let Some((_, tracks)) = &form.embedded_tracks else { return };
    if tracks.len() < 2 || form.subtitles.is_some() {
        return;
    }
    let name = |track: &crate::mkv::SubtitleTrack| {
        let mut parts = vec![lang.tf("import.subtitleTrack", &[("number", &track.number)])];
        let language = lang.language_name(&track.language);
        parts.extend([language, track.name.clone()].into_iter().filter(|part| !part.is_empty()));
        if track.forced {
            parts.push(lang.tr("import.subtitleForced").to_owned());
        }
        parts.join(" · ")
    };
    if form.embedded == Embedded::Default {
        let chosen = tracks.iter().find(|track| track.default).unwrap_or(&tracks[0]);
        form.embedded = Embedded::Track(chosen.number);
    }
    let selected = match form.embedded {
        Embedded::Track(number) => tracks.iter().find(|track| track.number == number).map(name).unwrap_or_default(),
        _ => lang.tr("import.subtitleNone").to_owned(),
    };
    ui.label(RichText::new(lang.tr("import.embeddedSubtitles")).strong());
    egui::ComboBox::from_id_salt("embedded-subtitles")
        .selected_text(selected)
        .width(ui.available_width().min(360.0))
        .show_ui(ui, |ui| {
            for track in tracks {
                ui.selectable_value(&mut form.embedded, Embedded::Track(track.number), name(track));
            }
            ui.selectable_value(&mut form.embedded, Embedded::None, lang.tr("import.subtitleNone"));
        });
}
