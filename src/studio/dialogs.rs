use super::*;
use egui::{Align, Button, CornerRadius, Frame, Layout, Shadow};

mod clear;
mod files;
mod notifications;
mod scene_kind;
mod settings;
mod workshop;
pub(super) use scene_kind::NewSceneFrom;
use scene_kind::kind_cards;


/// A key of the interface string catalogs.
type Key = &'static str;
const CLOSE: Key = "close";
const GENERIC_ERROR: Key = "dialog.couldNotCompleteOperation";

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
    Notifications,
    Assistant,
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

/// The regular invitation accepts machine names and DNS names, too. Only the
/// separate IP, port and code message needs an IPv4 address.
fn accepts_host(address: &str) -> bool {
    !address.is_empty()
        && !address.contains(char::is_whitespace)
        && !address.contains('#')
        && (address.parse::<std::net::Ipv4Addr>().is_err() || entry::direct_ip(address).is_some())
}

/// The host and port an invitation names, from an address as people paste it: with `tcp://`
/// in front, as tunnels show it, or with a port of its own. Without one the port is `port`;
/// a tunnel (`None`) always needs its own.
fn endpoint(address: &str, port: Option<u16>) -> Option<(&str, u16)> {
    let address = address.trim();
    let address = address.strip_prefix("tcp://").unwrap_or(address).trim_end_matches('/');
    let ipv6 = |host: &str| host.trim_start_matches('[').trim_end_matches(']').parse::<std::net::Ipv6Addr>().is_ok();
    let (host, port) = match (address.rsplit_once(':'), port) {
        (None, port) => (address, port?),
        (Some(_), Some(port)) if ipv6(address) => (address, port),
        (Some((host, typed)), _) => (host, typed.parse().ok().filter(|port| *port > 0)?),
    };
    let name = host.strip_prefix("https://").or_else(|| host.strip_prefix("http://")).unwrap_or(host);
    (accepts_host(name) && (!name.contains(':') || ipv6(name))).then_some((host, port))
}

/// The two pages of Help: the workflow guide and the keyboard shortcut sheet.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum HelpTab {
    #[default]
    Guide,
    Keys,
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
        acceleration: Acceleration,
    ) -> VideoOptions {
        let custom = self.quality == VideoQuality::Custom;
        let (max_width, max_height) = media::picture_limits(info.height > info.width);
        let max_height = if custom && self.height != 0 { self.height.min(max_height) } else { max_height };
        let factor = (f64::from(max_width) / f64::from(info.width))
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
            // The export copies the picture when its file type and range allow.
            copy_video: !custom
                && (self.quality == VideoQuality::Original
                    || width == info.width && height == info.height),
        }
    }
}

#[derive(Clone, Default)]
pub(super) struct SceneForm {
    video: Option<PathBuf>,
    /// The text subtitle tracks inside the chosen Matroska video.
    embedded_tracks: Option<(PathBuf, Vec<crate::mkv::SubtitleTrack>)>,
    embedded: super::import::Embedded,
    pub(super) subtitles: Option<PathBuf>,
    backing: Option<PathBuf>,
    original: Option<PathBuf>,
    title: String,
    /// Dub or Free, chosen when the scene is made.
    pub(super) kind: crate::model::SceneKind,
}

#[derive(Default)]
pub(super) struct DialogState {
    /// Whether `.dubline` files open with this copy, read once per visit to Settings.
    pub(super) association: Option<bool>,
    files: FilesTab,
    scope: SettingsScope,
    settings: SettingsTab,
    room_settings: SettingsTab,
    connection: ConnectionTab,
    pub help: HelpTab,
    pub nickname: String,
    show_code: bool,
    vpn_address: String,
    tunnel_endpoint: String,
    workshop: String,
    pub saved_packs: Option<Vec<(PathBuf, u64)>>,
    /// The projects folder `saved_packs` was read from.
    packs_root: PathBuf,
    pub(super) form: SceneForm,
    /// Host only the file chosen in the launcher, and only if the dialog is confirmed.
    host_video: Option<PathBuf>,
    pub(super) importing_form: bool,
    export: VideoExport,
    export_range: bool,
    /// What the picture of the export's source allows, checked in the background.
    picture: files::PictureCheck,
    preview_line: Option<u64>,
    /// Voice settings changed but not applied, with the scene and the name they are for.
    actor_audio: Option<((String, String), model::NoiseSetting, f64)>,
    /// All data was deleted: nothing may be saved until the window is closed.
    pub(super) cleared: bool,
    /// The last file check of Check scene: lines whose take file is missing and missing sources.
    pub review_files: Option<(BTreeSet<u64>, Vec<&'static str>)>,
    /// The question what kind of scene to make, while open: where it was asked and the kind
    /// chosen so far.
    pub new_scene: Option<(NewSceneFrom, crate::model::SceneKind)>,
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

    /// Fills the video import form with a video whose subtitle track needs choosing.
    pub(super) fn open_video_form(&mut self, video: PathBuf, host: bool) {
        self.files = FilesTab::Video;
        self.host_video = host.then(|| video.clone());
        self.form = SceneForm { video: Some(video), ..SceneForm::default() };
    }

    fn take_video_host_request(&mut self) -> bool {
        self.host_video.take().is_some_and(|path| self.form.video.as_ref() == Some(&path))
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
            Window::Files => (lang.tr("files.title"), 810.0),
            Window::Settings => (
                lang.tr("dialog.studioSettings"),
                890.0,
            ),
            Window::Connection => (
                lang.tr("desktop.hosting.title"),
                570.0,
            ),
            // Wide enough for three connection cards in a row.
            Window::Room => (lang.tr("dialog.multiplayerRoom"), 780.0),
            Window::Review => (lang.tr("review.title"), 620.0),
            Window::Effects => return,
            Window::Trash => (lang.tr("dialog.trash"), 650.0),
            Window::Scenes => (lang.tr("dialog.sceneLibrary"), 640.0),
            Window::Help => (lang.tr("help.title"), 680.0),
        };
        let palette = self.prefs.theme.palette();
        let screen = ctx.content_rect();
        let width = max_width.min(screen.width() - 84.0).max(220.0);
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
                let top = ui.cursor().top();
                ui.horizontal(|ui| {
                    ui.label(RichText::new(title).size(18.0).strong().color(palette.text));
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if ui
                            .add(
                                Button::new(RichText::new("×").size(23.0).color(palette.secondary))
                                    .frame(false),
                            )
                            .on_hover_text(lang.tr(CLOSE))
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
                    Window::Help => {
                        let choices = [(HelpTab::Guide, lang.tr("keys.guide")), (HelpTab::Keys, lang.tr("keys.title"))];
                        tabs(ui, "help-tabs", &mut self.dialogs.help, &choices);
                    }
                    _ => {}
                }
                // Wrapped tabs, errors and a running task all take space outside the
                // scrolling page. Leave Close and Cancel on screen at high UI zoom.
                let shows_errors = matches!(
                    view,
                    Window::Files | Window::Settings | Window::Room | Window::Connection
                );
                let header = ui.cursor().top() - top;
                let footer = 54.0 + if self.task.is_some() { 40.0 } else { 0.0 }
                    + if shows_errors && self.error { 68.0 } else { 0.0 };
                let height = (screen.height() - 64.0 - header - footer)
                    .min(screen.height() * 0.86 - 112.0)
                    .max(36.0);
                // Each tab remembers its own offset. Otherwise a long scrolled page
                // can hide the first controls on the next tab.
                let page = match view {
                    Window::Files => format!("files-{:?}", self.dialogs.files),
                    Window::Settings => match self.dialogs.scope {
                        SettingsScope::Personal => format!("personal-{:?}", self.dialogs.settings),
                        SettingsScope::Room => format!("room-{:?}", self.dialogs.room_settings),
                    },
                    Window::Help => format!("help-{:?}", self.dialogs.help),
                    _ => format!("{view:?}"),
                };
                egui::ScrollArea::vertical()
                    .id_salt(("dialog-scroll", page))
                    .min_scrolled_height(36.0)
                    .max_height(height)
                    .auto_shrink([false, true])
                    .show(ui, |ui| {
                        // A gutter keeps the scroll bar off the right column's border.
                        let gutter = egui::Margin { right: 12, ..egui::Margin::ZERO };
                        Frame::new().inner_margin(gutter).show(ui, |ui| match view {
                        Window::Files => self.files_content(ui),
                        Window::Settings => self.settings_content(ui),
                        Window::Connection => self.connection_dialog(ui),
                        Window::Room => self.room_dialog(ui),
                        Window::Review => self.review_dialog(ui),
                        Window::Effects => {}
                        Window::Trash => self.trash_dialog(ui),
                        Window::Scenes => self.scene_library(ui),
                        Window::Help => self.help_dialog(ui),
                        Window::None => {}
                        });
                    });
                if shows_errors && self.error {
                    egui::ScrollArea::vertical()
                        .id_salt("dialog-error")
                        .min_scrolled_height(32.0)
                        .max_height(60.0)
                        .show(ui, |ui| {
                            ui.colored_label(
                                ui.visuals().error_fg_color,
                                if self.status.is_empty() { lang.tr(GENERIC_ERROR) } else { &self.status },
                            );
                        });
                }
                if let Some(task) = &self.task {
                    ui.horizontal(|ui| {
                        if ui
                            .button(lang.tr("dialog.cancel"))
                            .clicked()
                        {
                            task.cancel.store(true, Ordering::Relaxed);
                        }
                        ui.add(
                            egui::ProgressBar::new(task.progress).text(task.description.text(lang)),
                        );
                    });
                }
                ui.add_space(6.0);
                // One row as tall as the button: a right-to-left layout on its own would centre
                // the button in all the height left and stretch the dialog to the screen.
                ui.allocate_ui_with_layout(Vec2::new(ui.available_width(), 32.0), Layout::right_to_left(Align::Center), |ui| {
                    if ui.add(super::widgets::CssButton::new(super::widgets::Kind::Outline, lang.tr(CLOSE))).clicked() {
                        ui.close();
                    }
                });
            });
        if self.window == view && result.should_close() {
            if view == Window::Files {
                self.dialogs.host_video = None;
            }
            self.window = Window::None;
        }
    }

    /// `help.*`: the workflow guide and the keyboard shortcut sheet (F1).
    fn help_dialog(&mut self, ui: &mut Ui) {
        if self.dialogs.help == HelpTab::Keys {
            self.shortcut_sheet(ui);
            return;
        }
        let lang = self.prefs.locale;
        let palette = self.prefs.theme.palette();
        muted(ui, lang.tr("help.intro"));
        Frame::new()
            .fill(palette.warning_soft)
            .stroke(Stroke::new(1.0, palette.warning.gamma_multiply(0.4)))
            .corner_radius(8)
            .inner_margin(10)
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.with_layout(Layout::top_down(Align::Min), |ui| {
                    let equipment = lang.tr("help.equipment");
                    ui.add(egui::Label::new(RichText::new(format!("🎧 {equipment}")).size(12.0).color(palette.warning_text)).wrap());
                });
            });
        ui.add_space(4.0);
        for step in 1..=6 {
            section(ui, lang.tr(&format!("help.step{step}.title")), |ui| {
                muted(ui, lang.tr(&format!("help.step{step}")));
            });
        }
        if ui.add(super::widgets::CssButton::new(super::widgets::Kind::Outline, format!("⌨  {}", lang.tr("keys.open")))).clicked() {
            self.dialogs.help = HelpTab::Keys;
        }
    }

    /// Every keyboard shortcut of the studio, grouped like the workflow.
    fn shortcut_sheet(&self, ui: &mut Ui) {
        let lang = self.prefs.locale;
        let palette = self.prefs.theme.palette();
        let space = lang.tr("keys.space");
        let groups: [(&str, Option<&str>, Vec<(Vec<&str>, &str)>); 5] = [
            (
                "keys.group.playback",
                None,
                vec![
                    (vec![space], "keys.playPause"),
                    (vec!["K"], "keys.stop"),
                    (vec!["J / L", "← / →"], "keys.seek"),
                    (vec!["Enter"], "keys.playTake"),
                    (vec!["O"], "keys.playOriginal"),
                    (vec!["F"], "keys.fullscreen"),
                    (vec!["Esc"], "keys.escape"),
                ],
            ),
            (
                "keys.group.recording",
                None,
                vec![
                    (vec!["R"], "keys.record"),
                    (vec!["N", "Shift+N"], "keys.nextLine"),
                    (vec!["F8"], "keys.nextIssue"),
                ],
            ),
            (
                "keys.group.editing",
                Some("keys.editOnly"),
                vec![
                    (vec!["← / →"], "keys.nudge"),
                    (vec!["Shift+← / →"], "keys.nudgeBig"),
                    (vec!["Alt+↑ / ↓"], "keys.moveRole"),
                    (vec!["Delete"], "keys.delete"),
                    (vec![lang.tr("keys.click")], "keys.select"),
                    (vec!["Ctrl+Z"], "keys.undo"),
                    (vec!["Ctrl+Shift+Z", "Ctrl+Y"], "keys.redo"),
                ],
            ),
            (
                "keys.group.interface",
                None,
                vec![
                    (vec!["F1"], "keys.sheet"),
                    (vec!["Ctrl+F"], "keys.find"),
                    (vec!["Ctrl+=", "Ctrl+-"], "keys.zoom"),
                    (vec!["Ctrl+0"], "keys.zoomReset"),
                    (vec![lang.tr("keys.wheel")], "keys.timelineZoom"),
                    (vec!["Tab", "Shift+Tab"], "keys.focus"),
                    (vec![space, "Enter"], "keys.activate"),
                ],
            ),
            (
                "free.keys.group",
                Some("free.keys.only"),
                vec![
                    (vec!["R"], "free.keys.record"),
                    (vec!["S"], "free.keys.split"),
                    (vec!["Ctrl+C / X / V"], "free.keys.copyPaste"),
                    (vec!["Ctrl+D"], "free.keys.duplicate"),
                    (vec!["Delete"], "free.keys.delete"),
                    (vec!["Shift+Delete"], "free.keys.ripple"),
                    (vec!["← / →", "Shift+← / →"], "free.keys.nudge"),
                    (vec!["Alt+↑ / ↓"], "free.keys.moveTrack"),
                    (vec!["Enter"], "free.keys.audition"),
                    (vec!["N", "Shift+N"], "free.keys.step"),
                    (vec!["Ctrl+A"], "free.keys.selectAll"),
                    (vec!["Alt"], "free.keys.noSnap"),
                    (vec!["Ctrl"], "free.keys.dragCopy"),
                    (vec![lang.tr("free.keys.wheel")], "free.keys.gain"),
                    (vec!["Esc"], "free.keys.escape"),
                ],
            ),
        ];
        let columns = if ui.available_width() >= 600.0 { 2 } else { 1 };
        // A Free scene has no lines to play, find or walk through.
        let mut groups = groups;
        if self.scene.free() {
            for (_, _, rows) in &mut groups[..4] {
                rows.retain(|(_, action)| !matches!(*action, "keys.playTake" | "keys.playOriginal" | "keys.find"));
            }
        }
        let show = |ui: &mut Ui, (title, note, rows): &(&str, Option<&str>, Vec<(Vec<&str>, &str)>)| {
            section(ui, lang.tr(title), |ui| {
                if let Some(note) = note {
                    ui.add_space(-4.0);
                    ui.label(RichText::new(lang.tr(note)).size(11.0).color(palette.muted));
                }
                egui::Grid::new(("shortcut-sheet", *title)).num_columns(2).spacing([12.0, 7.0]).min_col_width(0.0).show(ui, |ui| {
                    for (keys, action) in rows {
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 4.0;
                            for (index, key) in keys.iter().enumerate() {
                                if index > 0 {
                                    ui.label(RichText::new(lang.tr("keys.or")).size(10.0).color(palette.muted));
                                }
                                super::widgets::keycap(ui, key);
                            }
                        });
                        ui.add(egui::Label::new(RichText::new(lang.tr(action)).size(12.0).color(palette.text)).wrap());
                        ui.end_row();
                    }
                });
            });
        };
        // A Free scene edits clips instead of lines: its keys come first and line editing goes.
        let free = self.scene.free();
        let order: &[usize] = if free { &[0, 4, 3] } else { &[0, 1, 2, 3, 4] };
        if columns == 1 {
            for index in order {
                show(ui, &groups[*index]);
            }
        } else {
            ui.columns(2, |cols| {
                if free {
                    show(&mut cols[0], &groups[0]);
                    show(&mut cols[0], &groups[3]);
                    show(&mut cols[1], &groups[4]);
                } else {
                    show(&mut cols[0], &groups[0]);
                    show(&mut cols[0], &groups[1]);
                    show(&mut cols[0], &groups[4]);
                    show(&mut cols[1], &groups[2]);
                    show(&mut cols[1], &groups[3]);
                }
            });
        }
    }

    /// What "Check scene" finds: (text, line, whether it blocks an export), errors first.
    pub(super) fn review_issues(&self, missing_lines: &BTreeSet<u64>, missing_sources: &[&str]) -> Vec<(String, Option<u64>, bool)> {
        let lang = self.prefs.locale;
        let recorded = self.scene.lines.iter().filter(|line| line.take.asset.is_some()).count();
        let mut issues: Vec<(String, Option<u64>, bool)> = Vec::new();
        if self.scene.media.video.is_none() || self.info.is_none() {
            issues.push((lang.tr("review.noVideo").into(), None, true));
        }
        let pending = usize::from(self.recording.is_some()) + self.pending.items().iter()
            .filter(|item| item.held.is_none() && self.pending_here(item)).count();
        if pending > 0 {
            issues.push((lang.tf("review.pending", &[("n", &pending)]), None, true));
        }
        let unrecorded_text = lang.tf("review.unrecorded", &[("n", &(self.scene.lines.len() - recorded))]);
        if recorded < self.scene.lines.len() {
            issues.push((unrecorded_text.clone(), None, false));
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
        // Errors first, then warnings.
        issues.sort_by_key(|(_, _, error)| !*error);
        issues
    }

    /// "Check scene" (`scene-review-model.js`): recordings, retakes and file problems.
    fn review_dialog(&mut self, ui: &mut Ui) {
        let lang = self.prefs.locale;
        let palette = self.prefs.theme.palette();
        let numbers = self.line_numbers();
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
        let unrecorded_text = lang.tf("review.unrecorded", &[("n", &(self.scene.lines.len() - recorded))]);
        let issues = self.review_issues(&missing_lines, &missing_sources);
        let mut go = None;
        let mut show_unrecorded = false;
        if issues.is_empty() {
            ui.label(RichText::new(format!("✓ {}", lang.tr("review.ready"))).color(palette.success));
        }
        for (text, line, error) in issues {
            let unrecorded = line.is_none() && text == unrecorded_text;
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
            // The lines without a take, each one a step away.
            if unrecorded {
                ui.horizontal(|ui| {
                    ui.add_space(22.0);
                    if ui
                        .add(super::widgets::CssButton::new(super::widgets::Kind::Outline, lang.tr("review.showUnrecorded")).padding(8.0, 3.0).size(11.0))
                        .clicked()
                    {
                        show_unrecorded = true;
                    }
                });
                let mut missing: Vec<&Line> = self.scene.lines.iter().filter(|line| line.take.asset.is_none()).collect();
                missing.sort_by(|a, b| a.start.total_cmp(&b.start).then(a.id.cmp(&b.id)));
                ui.indent("review-unrecorded", |ui| {
                    egui::CollapsingHeader::new(RichText::new(lang.tr("review.unrecordedList")).size(12.0).color(palette.text))
                        .id_salt("review-unrecorded-list")
                        .default_open(missing.len() <= 8)
                        .show(ui, |ui| {
                            for line in missing {
                                let caption: String = line.caption.lines().next().unwrap_or_default().chars().take(70).collect();
                                let text = format!("#{} · {} · {}", numbers.get(&line.id).copied().unwrap_or(0), line.character, caption);
                                let response = ui.add(egui::Label::new(RichText::new(text).size(12.0).color(palette.accent_text)).truncate().sense(egui::Sense::click()));
                                if response.hovered() {
                                    ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                                }
                                if response.on_hover_text(lang.tr("review.go")).clicked() {
                                    go = Some(line.id);
                                }
                            }
                        });
                });
            }
        }
        muted(ui, lang.tr("review.nextIssue"));
        if show_unrecorded {
            self.window = Window::None;
            self.tl.status = super::timeline::Status::Unrecorded;
            self.tl.reveal = None;
        }
        if let Some(id) = go {
            self.window = Window::None;
            self.reveal_line(id);
            if let Some(start) = self.scene.lines.iter().find(|line| line.id == id).map(|line| line.start) {
                self.seek((start - self.prefs.preroll).max(0.0));
            }
        }
    }

    pub(super) fn invitation_popup(&mut self, ui: &mut Ui) {
        let lang = self.prefs.locale;
        let palette = Palette::of(ui.ctx());
        ui.set_width(420.0);
        ui.label(
            RichText::new(lang.tr("dialog.inviteParticipants"))
                .strong()
                .size(15.0),
        );
        muted(
            ui,
            lang.tr("dialog.chooseHowGuestsReach"),
        );
        ui.add_space(8.0);
        self.connection_tabs(ui);
        Frame::new()
            .fill(palette.raised)
            .stroke(Stroke::new(1.0, palette.border))
            .corner_radius(10)
            .inner_margin(12)
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                self.connection_details(ui);
            });
        ui.add_space(8.0);
        if ui
            .add(super::widgets::CssButton::new(
                super::widgets::Kind::Outline,
                format!("⚙  {}", lang.tr("desktop.connectionSettings")),
            ))
            .clicked()
        {
            self.window = Window::Connection;
            ui.close();
        }
    }

    /// The ways guests can reach the room, as a list that never truncates its names.
    pub(super) fn connection_tabs(&mut self, ui: &mut Ui) {
        let lang = self.prefs.locale;
        let palette = Palette::of(ui.ctx());
        let cloudflare_help = lang.tr("desktop.mode.cloudflare.help");
        let vpn_help = lang.tr("desktop.mode.vpn.help");
        let methods: [(ConnectionTab, &str, &str); 5] = [
            (ConnectionTab::Cloudflare, "Cloudflare", &cloudflare_help),
            (
                ConnectionTab::Direct,
                lang.tr("dialog.direct"),
                lang.tr("dialog.localNetworkOrOpen"),
            ),
            (
                ConnectionTab::Relay,
                lang.tr("dialog.relay"),
                lang.tr("dialog.throughYourRelayServer"),
            ),
            (ConnectionTab::Vpn, "VPN", &vpn_help),
            (
                ConnectionTab::Tunnel,
                lang.tr("desktop.mode.custom"),
                lang.tr("dialog.portholeOrYourOwn"),
            ),
        ];
        let recommended = lang.tr("dialog.recommended");
        ui.push_id("connection-methods", |ui| {
            // Room for the selected row's outline at the top of a scrolled dialog.
            ui.add_space(2.0);
            ui.spacing_mut().item_spacing.y = 2.0;
            for (method, name, help) in methods {
                let selected = self.dialogs.connection == method;
                let width = ui.available_width();
                let (rect, response) = ui.allocate_exact_size(Vec2::new(width, 40.0), Sense::click());
                let fill = if selected {
                    palette.accent_soft
                } else if response.hovered() {
                    palette.raised
                } else {
                    Color32::TRANSPARENT
                };
                let painter = ui.painter();
                painter.rect(
                    rect,
                    8.0,
                    fill,
                    if selected { Stroke::new(1.0, palette.accent) } else { Stroke::NONE },
                    egui::StrokeKind::Inside,
                );
                let dot = egui::pos2(rect.left() + 16.0, rect.center().y);
                painter.circle_stroke(dot, 6.0, Stroke::new(1.5, if selected { palette.accent } else { palette.muted }));
                if selected {
                    painter.circle_filled(dot, 3.0, palette.accent);
                }
                let text_left = rect.left() + 32.0;
                let name_galley = painter.layout_no_wrap(
                    name.to_owned(),
                    egui::FontId::proportional(13.5),
                    palette.text,
                );
                let name_pos = egui::pos2(text_left, rect.top() + 4.0);
                if method == ConnectionTab::Cloudflare {
                    let tag = painter.layout_no_wrap(
                        recommended.to_owned(),
                        egui::FontId::proportional(10.5),
                        palette.success,
                    );
                    let tag_rect = egui::Rect::from_min_size(
                        egui::pos2(name_pos.x + name_galley.size().x + 8.0, name_pos.y + 1.0),
                        tag.size() + Vec2::new(10.0, 2.0),
                    );
                    painter.rect_filled(tag_rect, 6.0, palette.success_soft);
                    painter.galley(tag_rect.min + Vec2::new(5.0, 1.0), tag, palette.success);
                }
                painter.galley(name_pos, name_galley, palette.text);
                let help_galley = painter.layout(
                    help.to_owned(),
                    egui::FontId::proportional(11.5),
                    palette.secondary,
                    rect.right() - text_left - 8.0,
                );
                painter.galley(egui::pos2(text_left, rect.top() + 22.0), help_galley, palette.secondary);
                super::widgets::focus_ring(ui, &response, rect, 8.0);
                let response = response.on_hover_cursor(egui::CursorIcon::PointingHand);
                response.widget_info(|| egui::WidgetInfo::selected(egui::Role::RadioButton, true, selected, name));
                if response.clicked() {
                    self.dialogs.connection = method;
                }
            }
        });
        ui.add_space(8.0);
    }

    fn connection_dialog(&mut self, ui: &mut Ui) {
        self.connection_card(ui);
        let lang = self.prefs.locale;
        if ui.add(super::widgets::CssButton::new(super::widgets::Kind::Outline, lang.tr("dialog.multiplayerRoom"))).clicked() {
            self.window = Window::Room;
        }
    }

    /// The connection methods and the invitation of the chosen one, in a card.
    pub(super) fn connection_card(&mut self, ui: &mut Ui) {
        self.connection_tabs(ui);
        let lang = self.prefs.locale;
        section(
            ui,
            lang.tr("dialog.roomInvitation"),
            |ui| {
                self.connection_details(ui);
            },
        );
    }

    pub(super) fn connection_details(&mut self, ui: &mut Ui) {
        let lang = self.prefs.locale;
        let Some(host) = self.session.host() else {
            muted(
                ui,
                lang.tr("dialog.startRoomToShare"),
            );
            return;
        };
        let port = host.port;
        match self.dialogs.connection {
            ConnectionTab::Relay => self.relay_controls(ui),
            ConnectionTab::Cloudflare => self.tunnel_controls(ui),
            method => {
                if method == ConnectionTab::Tunnel {
                    muted(ui, lang.tr("dialog.forwardLocalPortThrough"));
                    if ui
                        .add(super::widgets::CssButton::new(
                            super::widgets::Kind::Outline,
                            format!("127.0.0.1:{port}  ·  {}", lang.tr("desktop.copyPort")),
                        ))
                        .clicked()
                    {
                        ui.ctx().copy_text(port.to_string());
                        self.overlays.toast(lang.tr("desktop.portCopied"));
                    }
                } else if method == ConnectionTab::Vpn {
                    muted(ui, lang.tr("dialog.enterHostAddressOn"));
                } else {
                    muted(ui, lang.tr("dialog.useHostAddressOn"));
                }
                let address = match method {
                    ConnectionTab::Vpn => &mut self.dialogs.vpn_address,
                    ConnectionTab::Tunnel => &mut self.dialogs.tunnel_endpoint,
                    _ => &mut self.invite_address,
                };
                let hint = if method == ConnectionTab::Tunnel {
                    "host:port"
                } else {
                    lang.tr("dialog.hostAddress")
                };
                ui.add(
                    egui::TextEdit::singleline(address)
                        .hint_text(hint)
                        .desired_width(f32::INFINITY),
                );
                let address = address.trim();
                let place = endpoint(address, (method != ConnectionTab::Tunnel).then_some(port));
                if matches!(method, ConnectionTab::Direct | ConnectionTab::Vpn) {
                    let (address, port) = place.unwrap_or((address, port));
                    let ipv4 = entry::direct_ip(address).is_some();
                    ui.horizontal_wrapped(|ui| {
                        ui.label(format!("{}: {port}", lang.tr("entry.direct.port")));
                        if ui.add_enabled(ipv4, super::widgets::CssButton::new(
                            super::widgets::Kind::Outline, lang.tr("entry.direct.copy"),
                        )).clicked() {
                            ui.ctx().copy_text(format!("IP: {address} Port: {port} Code: {}#{}", host.code, host.public_key));
                            self.overlays.toast(lang.tr("desktop.copiedAll"));
                        }
                    });
                    muted(ui, lang.tr("entry.direct.hostHelp"));
                }
                let invitation = place.map(|(address, port)| format!("{address}:{port}#{}", host.public_key));
                self.share_buttons(ui, invitation);
            }
        }
        let code = self.session.host().expect("room is hosting").code.clone();
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            ui.label(RichText::new(lang.tr("desktop.pin")).strong());
            ui.label(
                RichText::new(if self.dialogs.show_code { code.as_str() } else { "••••••" })
                    .monospace()
                    .size(14.0),
            );
            let label = if self.dialogs.show_code { "desktop.hidePin" } else { "desktop.showPin" };
            if ui.add(super::widgets::CssButton::new(super::widgets::Kind::Outline, lang.tr(label))).clicked() {
                self.dialogs.show_code = !self.dialogs.show_code;
            }
            if ui.add(super::widgets::CssButton::new(super::widgets::Kind::Outline, lang.tr("desktop.copyPin"))).clicked() {
                ui.ctx().copy_text(code);
                self.overlays.toast(lang.tr("desktop.pinCopied"));
            }
        });
    }

    /// "Copy link and PIN" (what guests need to join) and "Copy link" for an invitation that is ready.
    pub(super) fn share_buttons(&mut self, ui: &mut Ui, invitation: Option<String>) {
        let lang = self.prefs.locale;
        let ready = invitation.is_some();
        ui.horizontal_wrapped(|ui| {
            if ui
                .add_enabled(ready, super::widgets::CssButton::new(super::widgets::Kind::Play, lang.tr("desktop.copyAll")))
                .clicked()
                && let (Some(invitation), Some(host)) = (&invitation, self.session.host())
            {
                ui.ctx().copy_text(lang.tf("desktop.shareText", &[("url", invitation), ("pin", &host.code)]));
                self.overlays.toast(lang.tr("desktop.copiedAll"));
            }
            if ui
                .add_enabled(ready, super::widgets::CssButton::new(super::widgets::Kind::Outline, lang.tr("desktop.copy")))
                .clicked()
                && let Some(invitation) = &invitation
            {
                ui.ctx().copy_text(invitation.clone());
                self.overlays.toast(lang.tr("invite.copied"));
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
                ui.label(RichText::new(title).strong().color(palette.text));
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
    super::widgets::focus_ring(ui, &response, rect, 11.0);
    response
}

#[cfg(test)]
mod scenario_tests;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hosting_after_subtitle_choice_is_for_the_original_file_once() {
        let mut dialogs = DialogState::default();
        dialogs.open_video_form("episode.mkv".into(), true);
        assert!(dialogs.take_video_host_request());
        assert!(!dialogs.take_video_host_request());
        dialogs.open_video_form("episode.mkv".into(), true);
        dialogs.form.video = Some("other.mkv".into());
        assert!(!dialogs.take_video_host_request());
        dialogs.open_video_form("episode.mkv".into(), false);
        assert!(!dialogs.take_video_host_request());
    }

    #[test]
    fn normal_invitations_also_accept_computer_names() {
        for name in ["studio-pc", "studio-pc.example.org"] {
            assert!(accepts_host(name));
            assert!(entry::direct_ip(name).is_none());
        }
        assert!(accepts_host("192.168.0.20"));
        for name in ["", "room name", "0.0.0.0", "255.255.255.255"] {
            assert!(!accepts_host(name));
        }
    }

    #[test]
    fn an_address_is_taken_as_people_paste_it() {
        for (address, port, expected) in [
            ("studio-pc", Some(27850), Some(("studio-pc", 27850))),
            (" 192.168.0.20 ", Some(27850), Some(("192.168.0.20", 27850))),
            // A port of its own, as when the router forwards another one.
            ("192.168.0.20:5000", Some(27850), Some(("192.168.0.20", 5000))),
            ("2001:db8::7", Some(27850), Some(("2001:db8::7", 27850))),
            ("[2001:db8::7]", Some(27850), Some(("[2001:db8::7]", 27850))),
            ("[2001:db8::7]:5000", Some(27850), Some(("[2001:db8::7]", 5000))),
            ("192.168.0.20:27850:27850", Some(27850), None),
            ("0.0.0.0:27850", Some(27850), None),
            ("studio-pc:", Some(27850), None),
            ("tcp://0.tcp.example:12345", None, Some(("0.tcp.example", 12345))),
            ("tcp://0.tcp.example:12345/", None, Some(("0.tcp.example", 12345))),
            ("https://tunnel.example:443", None, Some(("https://tunnel.example", 443))),
            ("udp://tunnel.example:443", None, None),
            ("tunnel.example", None, None),
            ("tunnel .example:443", None, None),
            ("tunnel.example:0", None, None),
        ] {
            assert_eq!(endpoint(address, port), expected, "{address:?}");
        }
    }

    fn info(width: u32, height: u32, fps: f32) -> VideoInfo {
        VideoInfo { duration: 10.0, width, height, fps, has_audio: true }
    }

    fn custom(height: u32, fps: u32, bitrate: Option<f32>) -> VideoExport {
        VideoExport {
            quality: VideoQuality::Custom,
            height,
            fps,
            bitrate_mbps: bitrate.unwrap_or(4.0),
            manual_bitrate: bitrate.is_some(),
            ..VideoExport::default()
        }
    }

    /// A 4K phone video filmed upright, exported with the settings the dialog starts with.
    #[cfg(windows)]
    #[test]
    fn a_portrait_4k_video_keeps_its_picture_at_the_default_quality() -> Result<()> {
        use crate::media::{Acceleration, demux::{self, TrackKind}};
        let dir = tempfile::tempdir()?;
        let clip = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/media/h264_main.mp4");
        let (source, out) = (dir.path().join("phone.mp4"), dir.path().join("out.mp4"));
        let silence = || crate::audio::Mixer::samples(vec![[0.0; 2]; crate::audio::RATE as usize]);
        let make = media::VideoOptions { from: 0.0, to: 0.25, width: 3840, height: 2160, fps: 24, bitrate: 20_000_000, acceleration: Acceleration::Off, copy_video: false };
        media::export(&source, &clip, &mut silence()?, make, |_| Ok(()))?;
        // The track says to show the picture turned clockwise, as phones write it.
        let mut bytes = fs::read(&source)?;
        let identity: Vec<u8> = [0x10000i32, 0, 0, 0, 0x10000, 0, 0, 0, 0x4000_0000].iter().flat_map(|value| value.to_be_bytes()).collect();
        let turned: Vec<u8> = [0i32, 0x10000, 0, -0x10000, 0, 0, 2160 << 16, 0, 0x4000_0000].iter().flat_map(|value| value.to_be_bytes()).collect();
        let track = bytes.windows(4).position(|window| window == b"tkhd").unwrap();
        let at = track + bytes[track..].windows(36).position(|window| window == identity).unwrap();
        bytes[at..at + 36].copy_from_slice(&turned);
        fs::write(&source, &bytes)?;
        let info = media::probe(&source)?;
        let options = VideoExport::default().options(info, 0.0, info.duration, Acceleration::Off);
        media::export(&out, &source, &mut silence()?, options, |_| Ok(()))?;
        let stored = |path: &Path| -> Result<(u32, u32)> {
            let demuxer = demux::open(path)?;
            let track = demuxer.tracks().iter().find(|track| track.kind == TrackKind::Video).unwrap();
            Ok((track.width, track.height))
        };
        assert_eq!(stored(&source)?, (3840, 2160));
        assert_eq!(stored(&out)?, (3840, 2160), "\"Copies the working video stream\" made a smaller picture anew: {options:?}");
        Ok(())
    }

    #[test]
    fn video_export_settings_stay_within_the_source_and_the_encoder() {
        let working = VideoExport::default();
        let original = VideoExport { quality: VideoQuality::Original, ..working };
        let hd = info(1920, 1080, 23.976);
        // The source size copies the video, for a range too (from a keyframe).
        let whole = working.options(hd, 0.0, 10.0, Acceleration::Auto);
        assert_eq!((whole.width, whole.height, whole.fps, whole.copy_video), (1920, 1080, 24, true));
        assert_eq!((whole.from, whole.to, whole.bitrate), (0.0, 10.0, 1920 * 1080 * 3));
        let range = working.options(hd, 2.5, 14.0, Acceleration::Off);
        assert_eq!((range.from, range.to, range.copy_video, range.acceleration), (2.5, 10.0, true, Acceleration::Off));
        // Custom settings never enlarge the picture or raise the frame rate.
        let smaller = custom(720, 60, None).options(hd, 0.0, 10.0, Acceleration::Auto);
        assert_eq!((smaller.width, smaller.height, smaller.fps, smaller.copy_video), (1280, 720, 24, false));
        let larger = custom(2160, 12, None).options(hd, 0.0, 10.0, Acceleration::Auto);
        assert_eq!((larger.width, larger.height, larger.fps), (1920, 1080, 12));
        // A manual bitrate is bounded; the automatic one follows the picture size.
        assert_eq!(custom(720, 0, Some(500.0)).options(hd, 0.0, 10.0, Acceleration::Auto).bitrate, 80_000_000);
        assert_eq!(custom(720, 0, Some(0.01)).options(hd, 0.0, 10.0, Acceleration::Auto).bitrate, 250_000);
        assert_eq!(custom(144, 0, None).options(hd, 0.0, 10.0, Acceleration::Auto).bitrate, 1_000_000);
        // Odd sizes become even, which only the original quality copies as is.
        let odd = info(1001, 421, 25.0);
        let even = working.options(odd, 0.0, 10.0, Acceleration::Auto);
        assert_eq!((even.width, even.height, even.copy_video), (1000, 420, false));
        assert!(original.options(odd, 0.0, 10.0, Acceleration::Auto).copy_video);
        // Portrait keeps its aspect ratio when made smaller.
        let portrait = custom(360, 0, None).options(info(1080, 1920, 30.0), 0.0, 10.0, Acceleration::Auto);
        assert_eq!(portrait.height, 360);
        assert!((f64::from(portrait.width) / 360.0 - 1080.0 / 1920.0).abs() < 2.0 / 360.0, "{portrait:?}");
        // Every source, however large or strange, yields settings the encoder accepts.
        for source in [info(7680, 4320, 120.0), info(3840, 16, 24.0), info(16, 4000, 24.0), info(1, 1, 0.0), info(2160, 3840, 59.94)] {
            for export in [working, original, custom(480, 30, Some(4.0))] {
                let settings = export.options(source, 0.0, 10.0, Acceleration::Auto);
                let (widest, highest) = media::picture_limits(source.height > source.width);
                assert!(
                    (2..=widest).contains(&settings.width)
                        && (2..=highest).contains(&settings.height)
                        && settings.width % 2 == 0
                        && settings.height % 2 == 0
                        && (1..=60).contains(&settings.fps)
                        && (100_000..=100_000_000).contains(&settings.bitrate),
                    "{source:?} → {settings:?}"
                );
                assert!(settings.width <= source.width.max(2) && settings.height <= source.height.max(2), "{source:?} → {settings:?}");
            }
        }
    }
}
