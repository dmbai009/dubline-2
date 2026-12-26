#[cfg(all(test, windows))]
mod export_tests;
#[cfg(all(test, windows))]
mod pack_tests;

use super::*;
use std::io;

const PACK: Key = "files.packs";
const VIDEO: Key = "files.videoAndSubtitles";
const PROJECTS: Key = "files.projects";
const EXPORT: Key = "files.export";
const PICK: Key = "files.chooseFile";
const NO_FILE: Key = "files.noFileSelected";

impl Studio {
    pub(super) fn files_tabs(&mut self, ui: &mut Ui) {
        let lang = self.prefs.locale;
        let options = [
            (FilesTab::Packs, lang.tr(PACK)),
            (FilesTab::Video, lang.tr(VIDEO)),
            (FilesTab::Projects, lang.tr(PROJECTS)),
            (FilesTab::Export, lang.tr(EXPORT)),
        ];
        let previous = self.dialogs.files;
        tabs(ui, "files-tabs", &mut self.dialogs.files, &options);
        if previous != self.dialogs.files {
            self.dialogs.host_video = None;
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
                    lang.tr("files.openDublineProjectDubline"),
                    |ui| {
                        muted(ui, lang.tr("files.openSavedProjectAs"));
                        if ui
                            .add_enabled(can_import, super::super::widgets::CssButton::new(super::super::widgets::Kind::Outline, lang.tr(PICK)))
                            .clicked()
                            && let Some(path) = pick("Dubline", &["dubline"])
                        {
                            self.open_path(path);
                        }
                    },
                );
                section(
                    ui,
                    lang.tr("files.saveDublineProjectDubline"),
                    |ui| {
                        muted(ui, lang.tr("files.saveSceneWithIts"));
                        if ui
                            .add_enabled(
                                // Free scenes may be audio only.
                                can_import && (self.scene.media.video.is_some() || self.scene.free()),
                                super::super::widgets::CssButton::new(super::super::widgets::Kind::Outline, lang.tr("project.saveButton")),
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
            lang.tr("zipImport"),
            |ui| {
                muted(
                    ui,
                    lang.tr("files.voxalikeAndChoicerVoicer"),
                );
                if ui
                    .add_enabled(
                        can_import,
                        super::super::widgets::CssButton::new(super::super::widgets::Kind::Outline, lang.tr("files.chooseZipArchive")),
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
            lang.tr("workshopImport"),
            |ui| {
                muted(
                    ui,
                    lang.tr("files.pastePackPageAddress"),
                );
                ui.horizontal(|ui| {
                    // Field and button share one height and center line.
                    let open = super::super::widgets::CssButton::new(
                        super::super::widgets::Kind::Success,
                        lang.tr("workshopImport.button"),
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
                    lang.tr("files.openWorkshop"),
                    "https://voxalike.com/workshop",
                );
            },
        );
        section(
            ui,
            lang.tr("files.savedPacks"),
            |ui| {
                // Listed again when the projects folder changed.
                if self.dialogs.packs_root != self.store.root() {
                    self.dialogs.packs_root = self.store.root().to_owned();
                    self.dialogs.saved_packs = None;
                }
                let packs = self
                    .dialogs
                    .saved_packs
                    .get_or_insert_with(|| saved_packs(&self.store));
                if packs.is_empty() {
                    muted(
                        ui,
                        lang.tr("files.importedPacksAppearHere"),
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
                                    primary(lang.tr("files.start")),
                                )
                                .clicked()
                            {
                                open = Some(path.clone());
                            }
                            if ui
                                .add_enabled(self.task.is_none(), Button::new(lang.tr("files.saveCopy")))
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
                if let Some((source, target)) = copy && self.export_destination(&target) {
                    let cancel = self.begin("task.savingProject");
                    self.task_output(&target);
                    self.job(move || {
                        Event::Operation(
                            cancel.clone(),
                            copy_pack(&source, &target, &cancel)
                                .map(|()| lang.tf("status.saved", &[("path", &target.display())])),
                            false,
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
        let cancel = self.begin("task.importingScene");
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
                copy_pack(&path, &destination, &cancel)?;
                archive::register_path(&destination);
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
        let cancel = self.begin("task.downloadingPack");
        self.job(move || {
            Event::NewScene((|| {
                let pack = workshop::Pack::parse(&input)?;
                let dir = store.root().join("packs");
                // Name the storage folder when it is the problem, not just the system error.
                crate::workspace::check_writable(&dir)
                    .map_err(|error| anyhow::anyhow!(unwritable.replace("{message}", &format!("{error:#}"))))?;
                let mut file = crate::archive::temp_in(&dir)?;
                workshop::download(&pack, file.as_file_mut(), &cancel)?;
                let scene = voxalike::import(file.path(), &store)?;
                validate_scene_video(&scene, &store)?;
                file.as_file().sync_all()?;
                let target = dir.join(pack.filename());
                file.persist(crate::archive::long(&target)).map_err(|failed| failed.error)?;
                archive::register_path(&target);
                Ok(scene)
            })())
        });
    }

    fn video_tab(&mut self, ui: &mut Ui, can_import: bool, idle: bool) {
        let lang = self.prefs.locale;
        section(
            ui,
            lang.tr("customImport"),
            |ui| {
                // Dub or Free, chosen once for the new scene.
                ui.add_enabled_ui(can_import, |ui| {
                    super::kind_cards(ui, lang, &mut self.dialogs.form.kind);
                });
                let free = self.dialogs.form.kind == crate::model::SceneKind::Free;
                muted(ui, lang.tr(if free { "kind.freeImport" } else { "files.chooseVideoAndOptionally" }));
                ui.add_enabled_ui(can_import, |ui| {
                    let form = &mut self.dialogs.form;
                    path_field(
                        ui,
                        lang,
                        if free { "kind.videoOptional" } else { "files.videoRequired" },
                        &mut form.video,
                        archive::VIDEO_EXTENSIONS,
                    );
                    if self.dialogs.host_video != form.video {
                        self.dialogs.host_video = None;
                    } else if self.dialogs.host_video.is_some() {
                        muted(ui, lang.tr("launcher.openAsMultiplayerHost"));
                    }
                    embedded_subtitles(ui, lang, form);
                    path_field(
                        ui,
                        lang,
                        "files.subtitlesOptional",
                        &mut form.subtitles,
                        &["ass", "ssa", "srt", "vtt"],
                    );
                    let audio_without_video = free && form.video.is_none() && (form.original.is_some() || form.backing.is_some());
                    if audio_without_video {
                        muted(ui, lang.tr("files.audioNeedsVideo"));
                    }
                    egui::CollapsingHeader::new(lang.tr("files.extraAudio"))
                    .show(ui, |ui| {
                        if free && form.video.is_none() && !audio_without_video {
                            muted(ui, lang.tr("files.audioNeedsVideo"));
                        }
                        path_field(
                            ui,
                            lang,
                            "files.originalAudio",
                            &mut form.original,
                            archive::AUDIO_EXTENSIONS,
                        );
                        path_field(
                            ui,
                            lang,
                            "files.backingAudio",
                            &mut form.backing,
                            archive::AUDIO_EXTENSIONS,
                        );
                    });
                    ui.label(
                        RichText::new(lang.tr("files.sceneTitleOptional"))
                        .strong(),
                    );
                    ui.add(
                        egui::TextEdit::singleline(&mut form.title)
                            .desired_width(f32::INFINITY)
                            .char_limit(140),
                    );
                    // A Free scene needs no video: without one it starts empty or with the
                    // subtitles as captions to read along.
                    if ui
                        .add_enabled(
                            form.video.is_some() || free && !audio_without_video,
                            primary(lang.tr("files.createScene"))
                            .min_size(Vec2::new(ui.available_width(), 33.0)),
                        )
                        .clicked()
                    {
                        if form.video.is_some() {
                            self.create_scene();
                        } else {
                            self.create_free_scene();
                        }
                    }
                    if self.scene.media.video.is_some()
                        && ui.add(super::super::widgets::CssButton::new(super::super::widgets::Kind::Outline, lang.tr("files.importSubtitles"))).clicked()
                    {
                        self.subtitles();
                    }
                });
            },
        );
        section(
            ui,
            lang.tr("localMedia"),
            |ui| {
                muted(ui, lang.tr("files.openLocalCopyOf"));
                ui.horizontal_wrapped(|ui| {
                    let active = self.scene.media.video.is_some();
                    if ui
                        .add_enabled(
                            idle && active,
                            super::super::widgets::CssButton::new(super::super::widgets::Kind::Outline, lang.tr("files.chooseZipOrVideo")),
                        )
                        .clicked()
                    {
                        let mut filters = archive::VIDEO_EXTENSIONS.to_vec();
                        filters.push("zip");
                        if let Some(path) = pick("Video or ZIP", &filters) {
                            let store = self.store.clone();
                            self.begin("task.preparingVideo");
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
                                super::super::widgets::CssButton::new(super::super::widgets::Kind::Outline, lang.tr("files.useSceneVideo")),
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

    /// A Free scene without a video: empty, or with the chosen subtitles as captions.
    pub(in crate::studio) fn create_free_scene(&mut self) {
        let form = self.dialogs.form.clone();
        let lang = self.prefs.locale;
        let title = Some(form.title.trim().to_owned()).filter(|title| !title.is_empty()).unwrap_or_else(|| {
            form.subtitles.as_ref().and_then(|path| path.file_stem()).map_or_else(|| lang.tr("studio.untitledScene").to_owned(), |stem| stem.to_string_lossy().into_owned())
        });
        let result = (|| {
            let mut scene = crate::model::Scene::with_kind(title, crate::model::SceneKind::Free);
            if let Some(path) = &form.subtitles {
                scene.lines = super::super::read_subtitles(path)?;
                for line in &scene.lines {
                    if !scene.roles.contains(&line.character) {
                        scene.roles.push(line.character.clone());
                    }
                }
            }
            self.starter_track(&mut scene);
            scene.validate()?;
            self.switch_document(uuid::Uuid::new_v4().to_string(), scene, Vec::new())
        })();
        match result {
            Ok(()) => {
                self.dialogs.form = SceneForm { kind: crate::model::SceneKind::Free, ..Default::default() };
                self.window = Window::None;
                self.status("status.sceneLoaded");
            }
            Err(error) => self.failure(error),
        }
    }

    fn create_scene(&mut self) {
        let form = self.dialogs.form.clone();
        self.launch_after_open = self.dialogs.take_video_host_request();
        self.dialogs.importing_form = true;
        let store = self.store.clone();
        let cancel = self.begin("task.importingScene");
        let (tx, ctx) = (self.events.clone(), self.ctx.clone());
        let acceleration = self.prefs.acceleration;
        self.job(move || {
            let progress = |stage, value| {
                ensure!(!cancel.load(Ordering::Relaxed), "Import canceled");
                let _ = tx.send(Event::ImportProgress(stage, value));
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
        self.preview.request(self.transport.position);
    }

    fn export_tab(&mut self, ui: &mut Ui, idle: bool) {
        let lang = self.prefs.locale;
        let source = self.scene.media.video.is_some();
        let exportable = idle && source && self.duration() > 0.0;
        let free = self.scene.free();
        // The same range applies to the picture and the WAV mix. Stems are always full length.
        let recordings = if free {
            free::live_tracks(&self.scene).any(|track| free::clips_on(&self.scene, &track.id).next().is_some())
        } else {
            self.scene.lines.iter().any(|line| line.take.asset.is_some())
        };
        self.dialogs.export_range &= self.transport.range.is_some();
        if let Some((from, to)) = self.transport.range {
            ui.horizontal_wrapped(|ui| {
                switch(ui, &mut self.dialogs.export_range, lang.tr("files.selectedRange"));
                muted(ui, format!("{} – {}", clock(from), clock(to)));
            });
            muted(ui, lang.tr("files.mixRange"));
        }
        // A Free scene without a video exports its sound only.
        if free && !source {
            muted(ui, lang.tr("free.exportHelp"));
        } else {
        section(
            ui,
            lang.tr("exportVideo.title"),
            |ui| {
                muted(
                    ui,
                    lang.tr("files.renderProjectMixWith"),
                );
                if self.scene.media.original_video.is_some() {
                    ui.strong(lang.tr("files.workingCopy"));
                }
                self.export_metadata(ui);
                let guest = self.guest();
                let export = &mut self.dialogs.export;
                ui.columns(3, |columns| {
                    for (ui, (quality, title, description)) in columns.iter_mut().zip([
                        (
                            VideoQuality::Working,
                            "files.workingCopy",
                            "files.copyWorkingVideoStream",
                        ),
                        (
                            VideoQuality::Original,
                            if guest { "files.roomVideo" } else { "exportVideo.original" },
                            if guest { "files.roomVideoHelp" } else { "files.useSavedSourceVideo" },
                        ),
                        (
                            VideoQuality::Custom,
                            "exportVideo.custom",
                            "files.setFrameSizeFrame",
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
                                    RichText::new(lang.tr(title)).strong(),
                                );
                                muted(ui, lang.tr(description));
                            });
                    }
                });
                let custom = export.quality == VideoQuality::Custom;
                self.export_picture_note(ui);
                let export = &mut self.dialogs.export;
                if custom {
                    ui.horizontal_wrapped(|ui| {
                        choose_number(
                            ui,
                            "export-height",
                            lang.tr("files.height"),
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
                            lang.tr("files.manualBitrate"),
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
                        lang.tr("files.signalAfterSaving"),
                    );
                });
                let mix = &self.scene.mix;
                muted(
                    ui,
                    format!(
                        "{}: {:.0}%  ·  {}: {:.0}%",
                        lang.tr("files.backing"),
                        mix.backing.volume * 100.0,
                        lang.tr("studio.dub"),
                        mix.dub.volume * 100.0
                    ),
                );
                let range = self.transport.range.filter(|_| self.dialogs.export_range);
                let mut can_export_video = exportable;
                if free && let Some(info) = self.info {
                    let (from, to) = range.unwrap_or_else(|| (0.0, free::content_end(&self.scene)));
                    if to > info.duration {
                        muted(ui, lang.tf("files.videoEnd", &[("time", &clock(info.duration))]));
                    }
                    can_export_video &= from < info.duration;
                }
                if ui
                    .add_enabled(
                        can_export_video,
                        primary(lang.tr("exportVideo.title")),
                    )
                    .clicked()
                {
                    let options = *export;
                    self.export_media(Some(options), false, self.dialogs.export_range);
                }
            },
        );
        }
        section(
            ui,
            lang.tr("files.audioWav"),
            |ui| {
                ui.horizontal_wrapped(|ui| {
                    if ui
                        .add_enabled(
                            idle && recordings,
                            super::super::widgets::CssButton::new(super::super::widgets::Kind::Outline, lang.tr(if free { "free.stemsZip" } else { "files.characterStemsZip" })),
                        )
                        .clicked()
                    {
                        self.export_media(None, true, false);
                    }
                    if ui
                        // An audio-only Free scene exports its mix too.
                        .add_enabled(exportable || idle && free && recordings, super::super::widgets::CssButton::new(super::super::widgets::Kind::Outline, lang.tr("files.exportAudioMix")))
                        .clicked()
                    {
                        self.export_media(None, false, self.dialogs.export_range);
                    }
                });
                if free {
                    muted(ui, lang.tr("free.stemsHelp"));
                }
            },
        );
        if free && self.scene.lines.is_empty() {
            return;
        }
        section(
            ui,
            lang.tr("subtitles.export"),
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
        if free {
            return;
        }
        section(ui, "Voxalike ZIP", |ui| {
            if ui
                .add_enabled(exportable, super::super::widgets::CssButton::new(super::super::widgets::Kind::Outline, lang.tr("files.exportVoxalikePack")))
                .clicked()
            {
                self.export_pack();
            }
        });
    }

    /// The video an export of this quality reads.
    fn export_source(&self, quality: VideoQuality) -> Option<PathBuf> {
        let media = &self.scene.media;
        let asset = match quality {
            VideoQuality::Original => media.original_video.as_deref().or(media.video.as_deref()),
            _ => media.video.as_deref(),
        }?;
        self.store.path(asset).ok()
    }

    /// The file types a video export offers, the one that keeps the picture as it is first.
    pub(in crate::studio) fn video_file_types(&self, quality: VideoQuality) -> [(media::mux::Format, &'static str); 2] {
        use media::mux::Format;
        let lang = self.prefs.locale;
        let keeps = (quality != VideoQuality::Custom)
            .then(|| self.export_source(quality))
            .flatten()
            .and_then(|path| self.dialogs.picture.ready(&path))
            .and_then(Result::ok)
            .map_or(Format::Mp4, |stream| stream.preferred());
        let mp4 = (Format::Mp4, lang.tr("exportVideo.mp4File"));
        let mkv = (Format::Matroska, lang.tr("exportVideo.mkvFile"));
        if keeps == Format::Matroska { [mkv, mp4] } else { [mp4, mkv] }
    }

    /// The file type and codecs a video export writes: the source's picture where it is copied.
    fn export_output(&self) -> String {
        let kept = self.info.and_then(|info| {
            let export = self.dialogs.export;
            let range = self.transport.range.filter(|_| self.dialogs.export_range);
            let (from, to) = range.unwrap_or((0.0, info.duration));
            if !export.options(info, from, to, self.prefs.acceleration).copy_video {
                return None;
            }
            let stream = self.dialogs.picture.ready(&self.export_source(export.quality)?)?.ok()?;
            stream.start(stream.preferred(), from).ok()?;
            Some(format!("{} · {} / AAC", stream.preferred().extension().to_uppercase(), stream.codec))
        });
        kept.unwrap_or_else(|| "MP4 · H.264 / AAC".into())
    }

    /// What the export does with the picture: keeps it as it is, or why it encodes it, with a
    /// way to start the range on a keyframe instead.
    fn export_picture_note(&mut self, ui: &mut Ui) {
        use media::mux::{Format, Refusal};
        let lang = self.prefs.locale;
        let Some(info) = self.info else { return };
        let export = self.dialogs.export;
        let range = self.transport.range.filter(|_| self.dialogs.export_range);
        let (from, to) = range.unwrap_or((0.0, info.duration));
        if !export.options(info, from, to, self.prefs.acceleration).copy_video {
            return;
        }
        let Some(source) = self.export_source(export.quality) else { return };
        let Some(stream) = self.dialogs.picture.check(&source, ui.ctx()) else {
            muted(ui, lang.tr("exportVideo.checking"));
            return;
        };
        // An unreadable source says nothing here: the export encodes it.
        let Ok(stream) = stream else { return };
        let format = stream.preferred();
        match stream.start(format, from) {
            Ok(_) if format == Format::Mp4 => muted(ui, lang.tf("exportVideo.copyKeeps", &[("codec", &stream.codec)])),
            Ok(_) => muted(ui, lang.tf("exportVideo.copyKeepsMkv", &[("codec", &stream.codec)])),
            Err(Refusal::Keyframe { before, after }) => {
                muted(ui, lang.tr("exportVideo.reencodeKeyframe"));
                ui.horizontal_wrapped(|ui| {
                    for keyframe in [Some(before), after].into_iter().flatten().filter(|keyframe| *keyframe < to) {
                        let text = lang.tf("exportVideo.startAtKeyframe", &[("time", &super::super::timeline::clock_text(keyframe))]);
                        if ui.add(super::super::widgets::CssButton::new(super::super::widgets::Kind::Outline, &text)).clicked() {
                            self.transport.range = Some((keyframe, to));
                        }
                    }
                });
            }
            Err(Refusal::Unindexed) => muted(ui, lang.tr("exportVideo.reencodeIndex")),
            Err(Refusal::Codec(codec) | Refusal::Container(codec, _)) => muted(ui, lang.tf("exportVideo.reencodeCodec", &[("codec", &codec)])),
        }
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
                "exportVideo.resolution",
                format!("{} × {}", info.width, info.height),
            ),
            (
                "exportVideo.duration",
                clock(info.duration),
            ),
            (
                "exportVideo.fps",
                format!("{:.3}", info.fps),
            ),
            (
                "files.videoBitrateEst",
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
                "files.sourceContainerAndSize",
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
            ("files.output", self.export_output()),
        ];
        ui.columns(3, |columns| {
            for (index, (label, value)) in labels.into_iter().enumerate() {
                muted(&mut columns[index % 3], lang.tr(label));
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
            lang.tr("files.source").into()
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

/// What the picture of a video allows an export to copy ([`media::mux::inspect`]), read on
/// a thread of its own once per file: transport streams are read whole to find out.
#[derive(Default)]
pub(in crate::studio) struct PictureCheck {
    path: Option<PathBuf>,
    result: std::sync::Arc<std::sync::Mutex<Option<Result<media::mux::Stream, String>>>>,
}

impl PictureCheck {
    /// The answer for `path`, once there is one; asking about another file starts over.
    fn check(&mut self, path: &Path, ctx: &egui::Context) -> Option<Result<media::mux::Stream, String>> {
        if self.path.as_deref() != Some(path) {
            self.path = Some(path.to_owned());
            let slot = std::sync::Arc::new(std::sync::Mutex::new(None));
            self.result = slot.clone();
            let (path, ctx) = (path.to_owned(), ctx.clone());
            std::thread::spawn(move || {
                let stream = media::mux::inspect(&path).map_err(|error| format!("{error:#}"));
                *slot.lock().unwrap_or_else(|error| error.into_inner()) = Some(stream);
                ctx.request_repaint();
            });
        }
        self.ready(path)
    }

    /// The answer for `path` when it is known already.
    fn ready(&self, path: &Path) -> Option<Result<media::mux::Stream, String>> {
        if self.path.as_deref() != Some(path) {
            return None;
        }
        self.result.lock().unwrap_or_else(|error| error.into_inner()).clone()
    }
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
    title: Key,
    path: &mut Option<PathBuf>,
    extensions: &[&str],
) {
    ui.label(RichText::new(lang.tr(title)).strong());
    ui.horizontal_wrapped(|ui| {
        if ui.add(super::super::widgets::CssButton::new(super::super::widgets::Kind::Outline, lang.tr(PICK))).clicked()
            && let Some(selected) = pick(lang.tr(title), extensions)
        {
            *path = Some(selected);
        }
        let display = path
            .as_deref()
            .and_then(Path::file_name)
            .map(|p| p.to_string_lossy());
        muted(
            ui,
            display.as_deref().unwrap_or_else(|| lang.tr(NO_FILE)),
        );
        if path.is_some()
            && ui
                .small_button("×")
                .on_hover_text(lang.tr("multi.clear"))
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

fn copy_pack(source: &Path, destination: &Path, cancel: &AtomicBool) -> Result<()> {
    archive::atomic_write_cancellable(destination, cancel, |file| {
        io::copy(&mut archive::Cancellable(fs::File::open(source)?, cancel), file)?;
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
    progress: &dyn Fn(super::super::import::Stage, f32) -> Result<()>,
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
        kind: form.kind,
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
        let matroska = archive::is_matroska(&video);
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
