//! Start screen after the original desktop launcher (`electron-launcher.html`):
//! single player, opening a project, hosting a room or joining one.
use super::layout::bold;
use super::widgets::{CssButton, Fill, Kind, rgb, select};
use super::*;
use egui::{Align, CornerRadius, Layout, UiBuilder};

/// How guests reach this computer.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum HostMode {
    #[default]
    Cloudflare,
    Direct,
    Relay,
    Vpn,
    Porthole,
    Custom,
}

#[derive(Default)]
pub(super) struct LauncherState {
    pub join: bool,
    pub mode: HostMode,
    pub project_mode: usize,
    pub error: String,
    pub vpn: Option<(String, String)>,
    pub checked: bool,
    /// Porthole, Radmin VPN and Hamachi as found on this computer.
    pub tools: Option<crate::desktop::NetworkTools>,
}

/// A key of the interface string catalogs.
type Key = &'static str;

fn text(lang: Locale, copy: Key) -> &'static str {
    lang.tr(copy)
}

const TAGLINE: Key = "app.subtitle";
const SINGLE: Key = "launcher.newSinglePlayerProject";
const CONTINUE: Key = "launcher.continueScene";
const OPEN: Key = "launcher.openDublineProject";
const OPEN_SINGLE: Key = "launcher.openInSinglePlayer";
const OPEN_MULTI: Key = "launcher.openAsMultiplayerHost";
const CREATE: Key = "launcher.createRoom";
const JOIN: Key = "launcher.joinAsGuest";
const HOST_LEAD: Key = "launcher.chooseHowFriendsWill";
const START: Key = "launcher.startRoom";
const NICK: Key = "launcher.yourNickname";
const GUEST_TITLE: Key = "launcher.connectToFriend";
const GUEST_LEAD: Key = "launcher.pasteInvitationAndRoom";
const ADDRESS: Key = "dialog.roomInvitation";
const CODE: Key = "room.roomCode";
const GUEST_SECURITY: Key = "launcher.invitationContainsHostsPublic";
const JOIN_BUTTON: Key = "launcher.openRoom";
const AUTHOR: Key = "launcher.author";
const BUILT_IN: Key = "launcher.builtIn";
const ADVANCED: Key = "desktop.advanced";
const RUNNING: Key = "launcher.runningAt";
const AUTOMATIC: Key = "launcher.builtIn";
const TOOL_RUNNING: Key = "launcher.toolRunning";
const TOOL_STOPPED: Key = "launcher.notRunning";
const TOOL_MISSING: Key = "launcher.notFound";
const TOOL_CHECKING: Key = "launcher.checking";
const TOOL_OPEN: Key = "desktop.openTool";
const OPEN_RADMIN: Key = "desktop.openRadmin";
const OPEN_HAMACHI: Key = "desktop.openHamachi";

struct ModeCopy {
    title: Key,
    short: Key,
    heading: Key,
    body: Key,
    steps: Key,
}

fn mode_copy(mode: HostMode) -> ModeCopy {
    match mode {
        HostMode::Cloudflare => ModeCopy {
            title: "launcher.mode.cloudflare",
            short: "launcher.automaticPublicHttpsLink",
            heading: "launcher.automaticCloudflareTunnel",
            body: "launcher.dublineCreatesSecurePublic",
            steps: "launcher.noOtherAppIs",
        },
        HostMode::Direct => ModeCopy {
            title: "launcher.localNetwork",
            short: "launcher.lanWiFiOr",
            heading: "launcher.directConnection",
            body: "launcher.guestsConnectStraightTo",
            steps: "launcher.startRoomCopyInvitation",
        },
        HostMode::Relay => ModeCopy {
            title: "launcher.internetRelay",
            short: "launcher.throughDublineRelayServer",
            heading: "launcher.connectionThroughRelay",
            body: "launcher.hostAndGuestsMake",
            steps: "launcher.runDublineRelayOn",
        },
        HostMode::Vpn => ModeCopy {
            title: "launcher.mode.vpn",
            short: "launcher.radminVpnOrHamachi",
            heading: "launcher.vpnThroughRadminOr",
            body: "launcher.chooseEitherVpnClient",
            steps: "launcher.openRadminVpnOr",
        },
        HostMode::Porthole => ModeCopy {
            title: "launcher.mode.porthole",
            short: "launcher.simpleSteamPortSharing",
            heading: "launcher.portholeThroughSteam",
            body: "launcher.convenientFallbackHostAnd",
            steps: "launcher.openPortholeAndCreate",
        },
        HostMode::Custom => ModeCopy {
            title: "desktop.mode.custom",
            short: "launcher.tcpTunnelYouRun",
            heading: "launcher.useYourOwnTcp",
            body: "launcher.forAdvancedUsersWho",
            steps: "launcher.installAndStartYour",
        },
    }
}

/// Finds an active Radmin VPN (26.0.0.0/8) or Hamachi (25.0.0.0/8) address.
pub(super) fn detect_vpn() -> Option<(String, String)> {
    for (name, probe) in [("Radmin VPN", "26.0.0.1:9"), ("Hamachi", "25.0.0.1:9")] {
        let socket = std::net::UdpSocket::bind("0.0.0.0:0").ok()?;
        if socket.connect(probe).is_ok()
            && let Ok(local) = socket.local_addr()
            && local.ip().to_string().starts_with(&probe[..3])
        {
            return Some((name.to_owned(), local.ip().to_string()));
        }
    }
    None
}

impl Studio {
    pub(super) fn launcher(&mut self, ui: &mut Ui) {
        let lang = self.prefs.locale;
        let palette = self.prefs.theme.palette();
        let rect = ui.max_rect();
        ui.painter().rect_filled(rect, 0, palette.bg);
        widgets::body_glow(ui, rect, palette.glow);
        if !self.launch.checked {
            self.launch.checked = true;
            self.launch.vpn = detect_vpn();
            self.detect_tools();
        }
        let width = (rect.width() - 48.0).min(1000.0);
        let column = Rect::from_min_size(Pos2::new(rect.center().x - width / 2.0, rect.top()), Vec2::new(width, rect.height()));
        let mut content = ui.new_child(UiBuilder::new().max_rect(column).layout(Layout::top_down(Align::Min)));
        egui::ScrollArea::vertical().auto_shrink([false; 2]).show(&mut content, |ui| {
            ui.set_max_width(width);
            ui.add_space(28.0);
            ui.spacing_mut().item_spacing.y = 14.0;
            // Brand and language.
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 14.0;
                if let Some(logo) = &self.logo {
                    ui.add(egui::Image::new((logo.id(), Vec2::splat(52.0))).corner_radius(12));
                }
                ui.vertical(|ui| {
                    ui.spacing_mut().item_spacing.y = 2.0;
                    ui.label(RichText::new("Dubline").font(bold(27.0)).color(palette.text));
                    ui.label(RichText::new(text(lang, TAGLINE)).size(14.0).color(palette.secondary));
                });
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let names = vec!["English".to_owned(), "Русский".to_owned(), "Українська".to_owned()];
                    let current = match lang {
                        Locale::English => 0,
                        Locale::Russian => 1,
                        Locale::Ukrainian => 2,
                    };
                    if let Some(index) = select(ui, "launcher-language", "Language", current, &names, Some(130.0)) {
                        self.prefs.locale = [Locale::English, Locale::Russian, Locale::Ukrainian][index];
                        let _ = self.save_prefs();
                    }
                });
            });
            // Project entry.
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = Vec2::new(12.0, 8.0);
                let has_scene = self.info.is_some() || !self.scene.lines.is_empty();
                if has_scene
                    && ui
                        .add(primary(lang.tr(CONTINUE).replace("{title}", &header::truncate_chars(&self.scene.title, 28))))
                        .clicked()
                {
                    self.launch_single(false);
                }
                let single = CssButton::new(if has_scene { Kind::Outline } else { Kind::Accent }, text(lang, SINGLE)).padding(18.0, 10.0).size(14.0);
                if ui.add(single).clicked() {
                    self.launch_single(true);
                }
                if ui.add(CssButton::new(Kind::Outline, text(lang, OPEN)).padding(15.0, 10.0).size(14.0)).clicked() {
                    self.launch_project();
                }
                let modes = vec![text(lang, OPEN_SINGLE).to_owned(), text(lang, OPEN_MULTI).to_owned()];
                if let Some(index) = select(ui, "launcher-project-mode", "Project mode", self.launch.project_mode, &modes, None) {
                    self.launch.project_mode = index;
                }
            });
            if !self.launch.error.is_empty() {
                ui.label(RichText::new(&self.launch.error).size(13.0).color(rgb(0xfb7185)));
            }
            // Storage folder.
            card(ui, &palette, |ui| {
                ui.label(RichText::new(lang.tr("storage.title")).font(bold(18.0)).color(palette.text));
                ui.add(egui::Label::new(RichText::new(lang.tr("storage.help")).size(13.0).color(palette.secondary)).wrap());
                ui.add(egui::Label::new(RichText::new(self.store.root().display().to_string()).size(13.0).color(palette.text)).wrap());
                if let Some(problem) = &self.storage_problem {
                    ui.add(egui::Label::new(RichText::new(lang.tf("storage.error.unavailable", &[("message", problem)])).size(13.0).color(palette.danger)).wrap());
                }
                if ui
                    .add_enabled(!self.workspace_moving, CssButton::new(Kind::Outline, lang.tr("storage.change")).padding(15.0, 9.0).size(13.0))
                    .clicked()
                {
                    self.choose_workspace();
                }
            });
            // Create / join switcher.
            let switch_rect = ui.available_rect_before_wrap();
            egui::Frame::new()
                .fill(rgb(0x101016).gamma_multiply(if palette.light { 0.0 } else { 1.0 }))
                .stroke(Stroke::new(1.0, palette.border))
                .corner_radius(12)
                .inner_margin(5)
                .show(ui, |ui| {
                    ui.set_width(switch_rect.width() - 12.0);
                    ui.columns(2, |columns| {
                        for (index, (copy, join)) in [(CREATE, false), (JOIN, true)].into_iter().enumerate() {
                            let active = self.launch.join == join;
                            let mut button = CssButton::new(Kind::Outline, text(lang, copy)).padding(15.0, 10.0).size(14.0).radius(9.0).full_width();
                            if active {
                                button = button.fill(Fill::Solid(palette.accent)).stroke(palette.accent).color(Color32::WHITE);
                            }
                            if columns[index].add(button).clicked() {
                                self.launch.join = join;
                            }
                        }
                    });
                });
            ui.horizontal(|ui| {
                ui.label(RichText::new(text(lang, NICK)).size(13.0).color(palette.secondary));
                ui.add_sized([200.0, 32.0], egui::TextEdit::singleline(&mut self.prefs.name).char_limit(16).margin(Vec2::new(10.0, 7.0)));
            });
            if self.launch.join {
                self.launcher_join(ui);
            } else {
                self.launcher_host(ui);
            }
            ui.add_space(8.0);
            ui.vertical_centered(|ui| {
                ui.label(
                    RichText::new(format!(
                        "Dubline {} · {} · DubLine Source License 1.0",
                        env!("CARGO_PKG_VERSION"),
                        text(lang, AUTHOR)
                    ))
                    .size(11.0)
                    .color(palette.secondary),
                );
            });
            ui.add_space(20.0);
        });
    }

    fn launcher_host(&mut self, ui: &mut Ui) {
        let lang = self.prefs.locale;
        let palette = self.prefs.theme.palette();
        ui.label(RichText::new(text(lang, HOST_LEAD)).size(14.0).color(palette.secondary));
        let modes = [HostMode::Cloudflare, HostMode::Direct, HostMode::Relay, HostMode::Vpn, HostMode::Porthole, HostMode::Custom];
        ui.spacing_mut().item_spacing.y = 10.0;
        let total = ui.available_width();
        let columns = if total > 850.0 { 6 } else if total > 480.0 { 3 } else { 1 };
        let width = (total - 10.0 * (columns as f32 - 1.0)) / columns as f32;
        for row in modes.chunks(columns) {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 10.0;
                let inner_width = width - 28.0;
                let mut cards = Vec::new();
                for &mode in row {
                    let copy = mode_copy(mode);
                    let (badge, color) = match mode {
                        HostMode::Direct | HostMode::Relay => (text(lang, BUILT_IN).to_owned(), rgb(0x34d399)),
                        HostMode::Cloudflare => {
                            if crate::tunnel::cloudflared().is_some() {
                                (text(lang, AUTOMATIC).to_owned(), rgb(0x34d399))
                            } else {
                                (text(lang, TOOL_MISSING).to_owned(), rgb(0xfb7185))
                            }
                        }
                        HostMode::Vpn => match &self.launch.vpn {
                            Some((name, ip)) => (format!("{name} · {}", text(lang, RUNNING).replace("{ip}", ip)), rgb(0x34d399)),
                            None => tool_badge(
                                lang,
                                self.launch.tools.map(|tools| crate::desktop::Tool {
                                    installed: tools.radmin.installed || tools.hamachi.installed,
                                    running: false,
                                }),
                            ),
                        },
                        HostMode::Porthole => tool_badge(lang, self.launch.tools.map(|tools| tools.porthole)),
                        HostMode::Custom => (text(lang, ADVANCED).to_owned(), palette.secondary),
                    };
                    let painter = ui.painter();
                    let title = painter.layout(text(lang, copy.title).to_owned(), bold(15.0), palette.text, inner_width);
                    let short = painter.layout(text(lang, copy.short).to_owned(), FontId::proportional(12.0), palette.secondary, inner_width);
                    let badge = painter.layout(badge, bold(11.0), color, inner_width);
                    cards.push((mode, copy, title, short, badge, color));
                }
                // Every card of a row is as tall as its longest text, so the badge never covers it.
                let height = cards
                    .iter()
                    .map(|(_, _, title, short, badge, _)| title.size().y + 5.0 + short.size().y + 8.0 + badge.size().y + 28.0)
                    .fold(122.0, f32::max);
                for (mode, copy, title, short, badge, color) in cards {
                    let active = self.launch.mode == mode;
                    let (rect, response) = ui.allocate_exact_size(Vec2::new(width, height), Sense::click());
                    response.widget_info(|| egui::WidgetInfo::selected(egui::Role::RadioButton, true, active, text(lang, copy.title)));
                    let fill = if active { if palette.light { palette.accent_soft } else { rgb(0x211934) } } else { palette.raised };
                    let stroke = if active { palette.accent_text } else if response.hovered() { palette.border_strong } else { palette.border };
                    ui.painter().rect(rect, CornerRadius::same(9), fill, Stroke::new(if active { 2.0 } else { 1.0 }, stroke), egui::StrokeKind::Inside);
                    let inner = rect.shrink(14.0);
                    let painter = ui.painter().with_clip_rect(inner);
                    let title_h = title.size().y;
                    painter.galley(inner.min, title, palette.text);
                    painter.galley(inner.min + Vec2::new(0.0, title_h + 5.0), short, palette.secondary);
                    painter.galley(Pos2::new(inner.left(), inner.bottom() - badge.size().y), badge, color);
                    super::widgets::focus_ring(ui, &response, rect, 9.0);
                    if response.clicked() {
                        self.launch.mode = mode;
                    }
                }
            });
        }
        let copy = mode_copy(self.launch.mode);
        card(ui, &palette, |ui| {
            ui.label(RichText::new(text(lang, copy.heading)).font(bold(18.0)).color(palette.text));
            ui.add(egui::Label::new(RichText::new(text(lang, copy.body)).size(13.0).color(palette.secondary)).wrap());
            for (index, step) in text(lang, copy.steps).split('|').enumerate() {
                ui.add(egui::Label::new(RichText::new(format!("{}. {step}", index + 1)).size(13.0).color(palette.text)).wrap());
            }
            let tools: &[(&str, Key)] = match self.launch.mode {
                HostMode::Cloudflare if crate::tunnel::cloudflared().is_none() => &[("cloudflared", TOOL_OPEN)],
                HostMode::Vpn => &[("radmin", OPEN_RADMIN), ("hamachi", OPEN_HAMACHI)],
                HostMode::Porthole => &[("porthole", TOOL_OPEN)],
                _ => &[],
            };
            if !tools.is_empty() {
                ui.horizontal_wrapped(|ui| {
                    for (tool, label) in tools {
                        if ui.add(CssButton::new(Kind::Outline, text(lang, *label))).clicked() {
                            crate::desktop::open_tool(tool);
                        }
                    }
                    if ui.add(CssButton::new(Kind::Outline, lang.tr("launcher.checkAgain"))).clicked() {
                        self.launch.vpn = detect_vpn();
                        self.detect_tools();
                    }
                });
            }
        });
        ui.horizontal(|ui| {
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui
                    .add_enabled(
                        self.task.is_none() && model::nickname(&self.prefs.name),
                        primary(text(lang, START).to_owned()),
                    )
                    .clicked()
                {
                    self.launch_host();
                }
            });
        });
    }

    fn launcher_join(&mut self, ui: &mut Ui) {
        let lang = self.prefs.locale;
        let palette = self.prefs.theme.palette();
        card(ui, &palette, |ui| {
            ui.set_max_width(700.0);
            ui.label(RichText::new(text(lang, GUEST_TITLE)).font(bold(18.0)).color(palette.text));
            ui.label(RichText::new(text(lang, GUEST_LEAD)).size(14.0).color(palette.secondary));
            ui.label(RichText::new(text(lang, ADDRESS)).font(bold(14.0)).color(palette.text));
            ui.add_sized(
                [ui.available_width(), 40.0],
                egui::TextEdit::singleline(&mut self.invite_input)
                    .hint_text("192.168.1.20:27850#…")
                    .margin(Vec2::new(12.0, 11.0)),
            );
            ui.label(RichText::new(text(lang, CODE)).font(bold(14.0)).color(palette.text));
            ui.add_sized(
                [ui.available_width(), 40.0],
                egui::TextEdit::singleline(&mut self.invite_code).password(true).margin(Vec2::new(12.0, 11.0)),
            );
            egui::Frame::new()
                .fill(if palette.light { palette.warning_soft } else { rgb(0x211b12) })
                .corner_radius(9)
                .inner_margin(egui::Margin::symmetric(13, 11))
                .show(ui, |ui| {
                    ui.add(egui::Label::new(RichText::new(text(lang, GUEST_SECURITY)).size(13.0).color(if palette.light { palette.warning_text } else { rgb(0xf6d989) })).wrap());
                });
            let ready = !self.invite_input.trim().is_empty() && !self.invite_code.trim().is_empty() && model::nickname(&self.prefs.name);
            if ui.add_enabled(ready && self.task.is_none(), primary(text(lang, JOIN_BUTTON).to_owned())).clicked() {
                self.launch.error.clear();
                self.join_room();
            }
        });
    }

    fn launch_single(&mut self, fresh: bool) {
        if fresh {
            let scene = Scene::new(self.prefs.locale.tr("studio.untitledScene").into());
            if let Err(error) = self.switch_document(Uuid::new_v4().to_string(), scene, Vec::new()) {
                self.launch.error = format!("{error:#}");
                return;
            }
            self.selected.clear();
            self.draft = None;
        }
        self.launching = false;
    }

    fn launch_project(&mut self) {
        let Some(path) = rfd::FileDialog::new()
            .add_filter("Dubline", &[&["dubline", "zip"], archive::VIDEO_EXTENSIONS].concat())
            .pick_file()
        else {
            return;
        };
        self.launch_after_open = self.launch.project_mode == 1;
        self.open_path(path);
        self.launching = false;
    }

    fn launch_host(&mut self) {
        self.launch.error.clear();
        if self.start_host() {
            self.dialogs.connection_for(self.launch.mode, self.launch.vpn.as_ref().map(|(_, ip)| ip.clone()));
            if self.launch.mode == HostMode::Cloudflare {
                self.start_tunnel();
            }
            self.launching = false;
        } else {
            self.launch.error = self.status.clone();
        }
    }
}

fn primary(label: String) -> CssButton {
    CssButton::new(Kind::Accent, label).padding(22.0, 11.0).font(bold(14.0)).radius(9.0)
}

fn card(ui: &mut Ui, palette: &Palette, body: impl FnOnce(&mut Ui)) {
    let width = ui.available_width();
    egui::Frame::new()
        .fill(palette.panel)
        .stroke(Stroke::new(1.0, palette.border))
        .corner_radius(12)
        .inner_margin(egui::Margin::symmetric(18, 16))
        .show(ui, |ui| {
            ui.set_width(width - 36.0);
            ui.spacing_mut().item_spacing.y = 8.0;
            body(ui);
        });
}

/// `toolBadge`: running, installed but stopped, or missing.
fn tool_badge(lang: Locale, tool: Option<crate::desktop::Tool>) -> (String, Color32) {
    match tool {
        None => (text(lang, TOOL_CHECKING).to_owned(), rgb(0x9ca3af)),
        Some(tool) if tool.running => (text(lang, TOOL_RUNNING).to_owned(), rgb(0x34d399)),
        Some(tool) if tool.installed => (text(lang, TOOL_STOPPED).to_owned(), rgb(0xfbbf24)),
        Some(_) => (text(lang, TOOL_MISSING).to_owned(), rgb(0xfb7185)),
    }
}

impl Studio {
    /// Looks for Porthole, Radmin VPN and Hamachi in the background.
    pub(super) fn detect_tools(&mut self) {
        let vpn = self.launch.vpn.clone();
        self.job(move || {
            let name = vpn.as_ref().map(|(name, _)| name.as_str()).unwrap_or_default();
            Event::Tools(crate::desktop::network_tools(name == "Radmin VPN", name == "Hamachi"))
        });
    }
}
