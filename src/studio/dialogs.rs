use super::*;
use egui::{Align, Button, CornerRadius, Frame, Layout, Shadow};

mod files;
mod settings;
mod workshop;


type Label = (&'static str, &'static str, &'static str);
const CLOSE: Label = ("Close", "Закрыть", "Закрити");
const GENERIC_ERROR: Label = (
    "Could not complete the operation",
    "Не удалось выполнить операцию",
    "Не вдалося виконати операцію",
);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum FilesTab {
    #[default]
    Packs,
    Video,
    Projects,
    Export,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum SettingsScope {
    #[default]
    Personal,
    Room,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum SettingsTab {
    #[default]
    Audio,
    Interface,
    Storage,
    Room,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum ConnectionTab {
    #[default]
    Cloudflare,
    Direct,
    Relay,
    Vpn,
    Tunnel,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum VideoQuality {
    #[default]
    Working,
    Original,
    Custom,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct VideoExport {
    pub quality: VideoQuality,
    height: u32,
    fps: u32,
    bitrate_mbps: f32,
    manual_bitrate: bool,
    pub signal: bool,
}

impl Default for VideoExport {
    fn default() -> Self {
        Self {
            quality: VideoQuality::Working,
            height: 720,
            fps: 30,
            bitrate_mbps: 4.0,
            manual_bitrate: false,
            signal: true,
        }
    }
}

impl VideoExport {
    pub(super) fn options(
        self,
        info: VideoInfo,
        from: f64,
        to: f64,
        selected: bool,
        acceleration: Acceleration,
    ) -> VideoOptions {
        let custom = self.quality == VideoQuality::Custom;
        let max_height = if custom && self.height != 0 {
            self.height
        } else {
            2160
        };
        let factor = (3840.0 / f64::from(info.width))
            .min(f64::from(max_height) / f64::from(info.height))
            .min(1.0);
        let width = ((f64::from(info.width) * factor) as u32).max(2) & !1;
        let height = ((f64::from(info.height) * factor) as u32).max(2) & !1;
        let source_fps = (info.fps.round() as u32).clamp(1, 60);
        let fps = if custom && self.fps != 0 {
            self.fps.min(source_fps)
        } else {
            source_fps
        };
        let bitrate = if custom && self.manual_bitrate {
            (self.bitrate_mbps.clamp(0.25, 80.0) * 1_000_000.0) as u32
        } else {
            (width * height * 3).clamp(1_000_000, 24_000_000)
        };
        VideoOptions {
            from,
            to: to.min(info.duration),
            width,
            height,
            fps,
            bitrate,
            acceleration,
            copy_video: !selected
                && !custom
                && (self.quality == VideoQuality::Original
                    || width == info.width && height == info.height),
        }
    }
}

#[derive(Default)]
struct SceneForm {
    video: Option<PathBuf>,
    subtitles: Option<PathBuf>,
    backing: Option<PathBuf>,
    original: Option<PathBuf>,
    title: String,
}

#[derive(Default)]
pub(super) struct DialogState {
    files: FilesTab,
    scope: SettingsScope,
    settings: SettingsTab,
    room_settings: SettingsTab,
    connection: ConnectionTab,
    pub nickname: String,
    show_code: bool,
    vpn_address: String,
    tunnel_endpoint: String,
    workshop: String,
    pub saved_packs: Option<Vec<(PathBuf, u64)>>,
    form: SceneForm,
    export: VideoExport,
    export_range: bool,
    preview_line: Option<u64>,
    actor_audio: Option<(model::NoiseSetting, f64)>,
    /// The last file check of Check scene: lines whose take file is missing and missing sources.
    pub review_files: Option<(BTreeSet<u64>, Vec<&'static str>)>,
}

impl DialogState {
    /// Preselects the invitation method chosen in the launcher.
    pub(super) fn connection_for(&mut self, mode: super::launcher::HostMode, vpn: Option<String>) {
        use super::launcher::HostMode;
        self.connection = match mode {
            HostMode::Cloudflare => ConnectionTab::Cloudflare,
            HostMode::Direct => ConnectionTab::Direct,
            HostMode::Relay => ConnectionTab::Relay,
            HostMode::Vpn => ConnectionTab::Vpn,
            HostMode::Porthole | HostMode::Custom => ConnectionTab::Tunnel,
        };
        if let Some(ip) = vpn {
            self.vpn_address = ip;
        }
    }

    /// Opens the Files dialog on Export with the timeline range preselected.
    pub(super) fn open_export_range(&mut self) {
        self.files = FilesTab::Export;
        self.export_range = true;
    }
}

impl Studio {
    pub(super) fn dialogs(&mut self, ctx: &Context) {
        let view = self.window;
        let lang = self.prefs.locale;
        if view == Window::Effects {
            self.effects_dialog(ctx);
            return;
        }
        let (title, max_width): (&str, f32) = match view {
            Window::None => return,
            Window::Files => (lang.t("Files"), 810.0),
            Window::Settings => (
                lang.choose(("Studio settings", "Настройки студии", "Налаштування студії")),
                890.0,
            ),
            Window::Connection => (
                lang.choose((
                    "Connection method",
                    "Способ подключения",
                    "Спосіб підключення",
                )),
                570.0,
            ),
            Window::Room => (lang.t("Multiplayer room"), 600.0),
            Window::Audio => (lang.t("Audio mixer"), 690.0),
            Window::Review => (lang.tr("review.title"), 620.0),
            Window::Effects => return,
            Window::Characters => (lang.t("Characters"), 510.0),
            Window::Trash => (lang.t("Trash"), 650.0),
            Window::Scenes => (lang.t("Scene library"), 640.0),
            Window::Help => (lang.choose(("Help", "Справка", "Довідка")), 640.0),
        };
        let palette = self.prefs.theme.palette();
        let screen = ctx.content_rect();
        let width = max_width.min(screen.width() - 84.0).max(220.0);
        let height = (screen.height() * 0.86 - 112.0).max(150.0);
        let result = egui::Modal::new(egui::Id::unique(("studio-dialog", format!("{view:?}"))))
            .backdrop_color(Color32::from_black_alpha(177))
            .frame(
                Frame::new()
                    .fill(palette.panel)
                    .stroke(Stroke::new(1.0, palette.border))
                    .corner_radius(14)
                    .inner_margin(23)
                    .shadow(Shadow {
                        offset: [0, 12],
                        blur: 30,
                        spread: 0,
                        color: Color32::from_black_alpha(92),
                    }),
            )
            .show(ctx, |ui| {
                ui.set_width(width);
                ui.spacing_mut().item_spacing = Vec2::new(8.0, 8.0);
                ui.spacing_mut().interact_size.y = 29.0;
                ui.horizontal(|ui| {
                    ui.label(RichText::new(title).size(18.0).strong());
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if ui
                            .add(
                                Button::new(RichText::new("×").size(23.0).color(palette.secondary))
                                    .frame(false),
                            )
                            .on_hover_text(lang.choose(CLOSE))
                            .clicked()
                        {
                            ui.close();
                        }
                    });
                });
                ui.add_space(5.0);
                match view {
                    Window::Files => self.files_tabs(ui),
                    Window::Settings => self.settings_tabs(ui),
                    _ => {}
                }
                egui::ScrollArea::vertical()
                    .id_salt(("dialog-scroll", format!("{view:?}")))
                    .max_height(height)
                    .auto_shrink([false, true])
                    .show(ui, |ui| match view {
                        Window::Files => self.files_content(ui),
                        Window::Settings => self.settings_content(ui),
                        Window::Connection => self.connection_dialog(ui),
                        Window::Room => self.room_dialog(ui),
                        Window::Audio => self.audio_dialog(ui),
                        Window::Review => self.review_dialog(ui),
                        Window::Effects => {}
                        Window::Characters => self.roles(ui),
                        Window::Trash => self.trash_dialog(ui),
                        Window::Scenes => self.scene_library(ui),
                        Window::Help => self.help_dialog(ui),
                        Window::None => {}
                    });
                if self.error
                    && matches!(
                        view,
                        Window::Files | Window::Settings | Window::Room | Window::Connection
                    )
                {
                    ui.colored_label(
                        ui.visuals().error_fg_color,
                        if self.status.is_empty() {
                            lang.choose(GENERIC_ERROR)
                        } else {
                            &self.status
                        },
                    );
                }
                if let Some(task) = &self.task {
                    ui.horizontal(|ui| {
                        if ui
                            .button(lang.choose(("Cancel", "Отмена", "Скасувати")))
                            .clicked()
                        {
                            task.cancel.store(true, Ordering::Relaxed);
                        }
                        ui.add(
                            egui::ProgressBar::new(task.progress).text(lang.t(&task.description)),
                        );
                    });
                }
                ui.add_space(6.0);
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if ui.add(super::widgets::CssButton::new(super::widgets::Kind::Outline, lang.choose(CLOSE))).clicked() {
                        ui.close();
                    }
                });
            });
        if self.window == view && result.should_close() {
            self.window = Window::None;
        }
    }

    fn help_dialog(&mut self, ui: &mut Ui) {
        let lang = self.prefs.locale;
        for (title, rows) in [
            (
                (
                    "Playback and recording",
                    "Просмотр и запись",
                    "Перегляд і запис",
                ),
                &[
                    (
                        "Space",
                        (
                            "Play or pause",
                            "Воспроизведение или пауза",
                            "Відтворення або пауза",
                        ),
                    ),
                    (
                        "R",
                        (
                            "Start or stop recording",
                            "Начать или остановить запись",
                            "Почати або зупинити запис",
                        ),
                    ),
                ][..],
            ),
            (
                ("Timeline", "Таймлайн", "Таймлайн"),
                &[
                    ("Ctrl+F", ("Find a line", "Найти реплику", "Знайти репліку")),
                    (
                        "← / →",
                        (
                            "Move the selected line in Edit mode",
                            "Сдвинуть реплику в редакторе",
                            "Посунути репліку в редакторі",
                        ),
                    ),
                    (
                        "Alt+↑ / ↓",
                        (
                            "Move to another character track",
                            "Перенести на дорожку другого персонажа",
                            "Перенести на доріжку іншого персонажа",
                        ),
                    ),
                    (
                        "Ctrl+Z / Ctrl+Shift+Z",
                        (
                            "Undo or redo an edit",
                            "Отменить или вернуть правку",
                            "Скасувати або повторити зміну",
                        ),
                    ),
                ][..],
            ),
        ] {
            section(ui, lang.choose(title), |ui| {
                egui::Grid::new(lang.choose(title))
                    .num_columns(2)
                    .spacing([18.0, 8.0])
                    .show(ui, |ui| {
                        for (shortcut, description) in rows {
                            ui.monospace(*shortcut);
                            ui.label(lang.choose(*description));
                            ui.end_row();
                        }
                    });
            });
        }
    }

    /// "Check scene" (`scene-review-model.js`): recordings, retakes and file problems.
    fn review_dialog(&mut self, ui: &mut Ui) {
        let lang = self.prefs.locale;
        let palette = self.prefs.theme.palette();
        let numbers = super::timeline::numbers(&self.scene.lines);
        let recorded = self.scene.lines.iter().filter(|line| line.take.asset.is_some()).count();
        let retakes = self
            .scene
            .lines
            .iter()
            .filter(|line| line.take.asset.is_some() && line.needs_retake)
            .count();
        ui.label(
            RichText::new(format!(
                "{} · {}",
                lang.tf("review.summary", &[("n", &recorded), ("total", &self.scene.lines.len())]),
                lang.tf("review.retakes", &[("n", &retakes)])
            ))
            .color(palette.secondary),
        );
        muted(ui, lang.tr("review.help"));
        // File availability is checked on request; the first look checks once.
        let clicked = ui.add(super::widgets::CssButton::new(super::widgets::Kind::Outline, lang.tr("review.checkFiles"))).clicked();
        let check = clicked || self.dialogs.review_files.is_none();
        if check {
            let exists = |asset: &str| self.store.path(asset).is_ok_and(|path| path.is_file());
            let missing_lines: BTreeSet<u64> = self
                .scene
                .lines
                .iter()
                .filter(|line| line.take.asset.as_deref().is_some_and(|asset| !exists(asset)))
                .map(|line| line.id)
                .collect();
            let mut missing_sources = Vec::new();
            for (resource, asset) in [
                ("video", self.scene.media.video.clone()),
                ("original", self.scene.original_audio().map(str::to_owned)),
                ("backing", self.scene.backing_audio().map(str::to_owned)),
            ] {
                if asset.as_deref().is_some_and(|asset| !exists(asset)) {
                    missing_sources.push(resource);
                }
            }
            self.dialogs.review_files = Some((missing_lines, missing_sources));
            if clicked {
                self.overlays.toast(lang.tr("review.checked"));
            }
        }
        let (missing_lines, missing_sources) = self.dialogs.review_files.clone().unwrap_or_default();
        // (text, line, error)
        let mut issues: Vec<(String, Option<u64>, bool)> = Vec::new();
        if self.scene.media.video.is_none() || self.info.is_none() {
            issues.push((lang.tr("review.noVideo").into(), None, true));
        }
        let pending = usize::from(self.recording.is_some()) + usize::from(self.pending_take.is_some());
        if pending > 0 {
            issues.push((lang.tf("review.pending", &[("n", &pending)]), None, true));
        }
        if recorded < self.scene.lines.len() {
            issues.push((lang.tf("review.unrecorded", &[("n", &(self.scene.lines.len() - recorded))]), None, false));
        }
        let mut lines: Vec<&Line> = self.scene.lines.iter().collect();
        lines.sort_by(|a, b| a.start.total_cmp(&b.start));
        for line in lines {
            if line.take.asset.is_none() || !self.can_hear(line, &line.take) {
                continue;
            }
            if line.needs_retake {
                issues.push((lang.tr("review.retake").into(), Some(line.id), false));
            }
            let take_voice = crate::voice::Voice::of_take(&line.take);
            let role_voice = crate::voice::Voice::of_role(&crate::voice::role(&self.scene, &line.character));
            let missing_preset = |voice: &crate::voice::Voice| voice.preset.is_some() && crate::voice::preset(&self.scene, voice).is_none();
            if missing_preset(&take_voice) || missing_preset(&role_voice) {
                issues.push((lang.tr("review.presetMissing").into(), Some(line.id), true));
            } else {
                let (pitch, chain) = crate::voice::resolve(&self.scene, line, &line.take);
                if !crate::voice::safe(pitch, &chain) {
                    issues.push((lang.tr("review.chain").into(), Some(line.id), true));
                }
            }
            if missing_lines.contains(&line.id) {
                issues.push((lang.tr("review.missingTake").into(), Some(line.id), true));
            }
            for warning in line.take.quality.iter().flat_map(|quality| quality.warnings.iter()) {
                issues.push((lang.tr(&format!("quality.{warning}")).into(), Some(line.id), false));
            }
        }
        for resource in missing_sources {
            let name = lang.tr(&format!("review.source.{resource}"));
            issues.push((lang.tf("review.sourceFile", &[("resource", &name)]), None, true));
        }
        let mut go = None;
        if issues.is_empty() {
            ui.label(RichText::new(format!("✓ {}", lang.tr("review.ready"))).color(palette.success));
        }
        // Errors first, then warnings.
        issues.sort_by_key(|(_, _, error)| !*error);
        for (text, line, error) in issues {
            ui.horizontal_wrapped(|ui| {
                let (mark, color) = if error { ("⛔", palette.danger) } else { ("⚠", palette.warning_text) };
                ui.label(RichText::new(mark).color(color));
                ui.label(RichText::new(text).color(palette.text));
                if let Some(id) = line
                    && ui
                        .add(super::widgets::CssButton::new(
                            super::widgets::Kind::Outline,
                            format!("#{} · {}", numbers.get(&id).copied().unwrap_or(0), lang.tr("review.go")),
                        ))
                        .clicked()
                {
                    go = Some(id);
                }
            });
        }
        if let Some(id) = go {
            self.window = Window::None;
            self.reveal_line(id);
        }
    }

    pub(super) fn invitation_popup(&mut self, ui: &mut Ui) {
        ui.set_width(340.0);
        self.connection_tabs(ui);
        self.connection_details(ui);
        ui.separator();
        if ui
            .button(self.prefs.locale.choose((
                "Connection settings",
                "Способ подключения",
                "Спосіб підключення",
            )))
            .clicked()
        {
            self.window = Window::Connection;
            ui.close();
        }
    }

    pub(super) fn connection_tabs(&mut self, ui: &mut Ui) {
        let lang = self.prefs.locale;
        tabs(
            ui,
            "connection-tabs",
            &mut self.dialogs.connection,
            &[
                (ConnectionTab::Cloudflare, "Cloudflare"),
                (
                    ConnectionTab::Direct,
                    lang.choose(("Direct", "Напрямую", "Напряму")),
                ),
                (
                    ConnectionTab::Relay,
                    lang.choose(("Relay", "Ретранслятор", "Ретранслятор")),
                ),
                (ConnectionTab::Vpn, "VPN"),
                (
                    ConnectionTab::Tunnel,
                    lang.choose(("Custom tunnel", "Свой туннель", "Власний тунель")),
                ),
            ],
        );
    }

    fn connection_dialog(&mut self, ui: &mut Ui) {
        self.connection_tabs(ui);
        let lang = self.prefs.locale;
        section(
            ui,
            lang.choose((
                "Room invitation",
                "Приглашение в комнату",
                "Запрошення до кімнати",
            )),
            |ui| {
                self.connection_details(ui);
            },
        );
        if ui.add(super::widgets::CssButton::new(super::widgets::Kind::Outline, lang.t("Multiplayer room"))).clicked() {
            self.window = Window::Room;
        }
    }

    pub(super) fn connection_details(&mut self, ui: &mut Ui) {
        let lang = self.prefs.locale;
        let Some(host) = &self.host else {
            muted(
                ui,
                lang.choose((
                    "Start a room to share an invitation.",
                    "Создайте комнату, чтобы отправить приглашение.",
                    "Створіть кімнату, щоб надіслати запрошення.",
                )),
            );
            return;
        };
        let port = host.port;
        let _ = port;
        match self.dialogs.connection {
            ConnectionTab::Relay => self.relay_controls(ui),
            ConnectionTab::Cloudflare => self.tunnel_controls(ui),
            method => {
                if method == ConnectionTab::Tunnel {
                    muted(ui, lang.choose(("Forward the local port through your TCP tunnel. Enter its public endpoint below.", "Пробросьте локальный порт через свой TCP-туннель. Ниже укажите его внешний адрес.", "Прокиньте локальний порт через власний TCP-тунель. Нижче вкажіть його зовнішню адресу.")));
                    if ui
                        .button(format!(
                            "127.0.0.1:{port}  ·  {}",
                            lang.choose(("Copy port", "Копировать порт", "Копіювати порт"))
                        ))
                        .clicked()
                    {
                        ui.ctx().copy_text(port.to_string());
                    }
                } else if method == ConnectionTab::Vpn {
                    muted(ui, lang.choose(("Enter the host address on the shared VPN (Radmin, Hamachi, or another VPN).", "Укажите адрес хоста в общей VPN-сети (Radmin, Hamachi или другой VPN).", "Вкажіть адресу хоста в спільній VPN-мережі (Radmin, Hamachi або інша VPN).")));
                } else {
                    muted(ui, lang.choose(("Use the host address on your local network. Participants open the invitation in Dubline 2.", "Используйте адрес хоста в локальной сети. Участники открывают приглашение в Dubline 2.", "Використайте адресу хоста в локальній мережі. Учасники відкривають запрошення в Dubline 2.")));
                }
                let address = match method {
                    ConnectionTab::Vpn => &mut self.dialogs.vpn_address,
                    ConnectionTab::Tunnel => &mut self.dialogs.tunnel_endpoint,
                    _ => &mut self.invite_address,
                };
                let hint = if method == ConnectionTab::Tunnel {
                    "host:port"
                } else {
                    lang.t("Host address")
                };
                ui.add(
                    egui::TextEdit::singleline(address)
                        .hint_text(hint)
                        .desired_width(f32::INFINITY),
                );
                let address = address.trim();
                let valid = if method == ConnectionTab::Tunnel {
                    address.rsplit_once(':').is_some_and(|(host, port)| {
                        !host.is_empty() && port.parse::<u16>().is_ok_and(|port| port > 0)
                    })
                } else {
                    !address.is_empty()
                };
                if ui
                    .add_enabled(valid, super::widgets::CssButton::new(super::widgets::Kind::Outline, lang.t("Copy invitation")))
                    .clicked()
                {
                    let invitation = if method == ConnectionTab::Tunnel {
                        format!("{address}#{}", host.public_key)
                    } else {
                        host.invite(address)
                    };
                    ui.ctx().copy_text(invitation);
                }
            }
        }
        let code = self.host.as_ref().expect("room is hosting").code.clone();
        ui.horizontal_wrapped(|ui| {
            ui.label("PIN");
            ui.monospace(if self.dialogs.show_code {
                &code
            } else {
                "••••••"
            });
            let label = if self.dialogs.show_code {
                ("Hide", "Скрыть", "Сховати")
            } else {
                ("Show", "Показать", "Показати")
            };
            if ui.small_button(lang.choose(label)).clicked() {
                self.dialogs.show_code = !self.dialogs.show_code;
            }
            if ui.small_button(lang.t("Copy code")).clicked() {
                ui.ctx().copy_text(code);
            }
        });
    }
}

fn section<R>(ui: &mut Ui, title: &str, body: impl FnOnce(&mut Ui) -> R) -> R {
    let palette = Palette::of(ui.ctx());
    let width = ui.available_width().max(1.0);
    Frame::new()
        .fill(palette.raised)
        .stroke(Stroke::new(1.0, palette.border))
        .corner_radius(10)
        .inner_margin(14)
        .show(ui, |ui| {
            ui.set_width((width - 30.0).max(1.0));
            if !title.is_empty() {
                ui.label(RichText::new(title).strong());
            }
            body(ui)
        })
        .inner
}

fn muted(ui: &mut Ui, text: impl Into<String>) {
    // Ragged-right help text, also inside justified columns.
    let color = Palette::of(ui.ctx()).secondary;
    let text = text.into();
    ui.with_layout(Layout::top_down(Align::Min), |ui| {
        ui.add(egui::Label::new(RichText::new(text).color(color)).wrap());
    });
}

fn primary(text: &str) -> Button<'_> {
    Button::new(RichText::new(text).strong().color(Color32::WHITE))
        .fill(Color32::from_rgb(6, 146, 108))
        .stroke(Stroke::NONE)
}

fn tabs<T: Copy + PartialEq>(ui: &mut Ui, id: &str, active: &mut T, choices: &[(T, &str)]) {
    let palette = Palette::of(ui.ctx());
    Frame::new()
        .fill(palette.raised)
        .corner_radius(24)
        .inner_margin(4)
        .show(ui, |ui| {
            ui.push_id(id, |ui| {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 3.0;
                    let gaps = (choices.len() - 1) as f32 * ui.spacing().item_spacing.x;
                    let width = ((ui.available_width() - gaps) / choices.len() as f32).max(20.0);
                    for &(value, label) in choices {
                        let selected = *active == value;
                        let text = RichText::new(label).strong().color(if selected {
                            Color32::WHITE
                        } else {
                            palette.secondary
                        });
                        if ui
                            .add_sized(
                                [width, 29.0],
                                Button::new(text)
                                    .corner_radius(20)
                                    .fill(if selected {
                                        palette.accent.gamma_multiply(0.89)
                                    } else {
                                        palette.raised
                                    })
                                    .stroke(Stroke::NONE)
                                    .truncate(),
                            )
                            .clicked()
                        {
                            *active = value;
                        }
                    }
                });
            });
        });
    ui.add_space(6.0);
}

pub(super) fn switch(ui: &mut Ui, value: &mut bool, label: &str) -> egui::Response {
    let palette = Palette::of(ui.ctx());
    let text = ui.add(egui::Label::new(RichText::new(label).strong()).sense(Sense::click()));
    let (rect, knob) = ui.allocate_exact_size(Vec2::new(40.0, 22.0), Sense::click());
    let mut response = text.union(knob);
    if response.clicked() {
        *value = !*value;
        response.mark_changed();
    }
    response.widget_info(|| {
        egui::WidgetInfo::selected(egui::Role::CheckBox, ui.is_enabled(), *value, label)
    });
    let fill = if *value {
        palette.accent
    } else {
        palette.control
    };
    ui.painter().rect(
        rect,
        CornerRadius::same(11),
        fill,
        Stroke::new(1.0, palette.border_strong),
        egui::StrokeKind::Inside,
    );
    let x = if *value {
        rect.right() - 11.0
    } else {
        rect.left() + 11.0
    };
    ui.painter()
        .circle_filled(Pos2::new(x, rect.center().y), 8.0, Color32::WHITE);
    response
}
