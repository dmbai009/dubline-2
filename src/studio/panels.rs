//! Workspace grid, participant list and room chat after the original
//! `.workspace`, `.lobby-panel` and `.chat-panel` rules.
use super::layout::bold;
use super::widgets::{CssButton, Fill, Kind, paint_fill, progress, rgba, tag};
use super::*;
use egui::{Align, CornerRadius, CursorIcon, Layout, StrokeKind, UiBuilder};

const GAP: f32 = 6.0;
pub(super) const HEADER: f32 = 52.0;

/// Panel sizes in points, as the original `dubline_layout` stores them.
#[derive(Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub(super) struct StudioLayout {
    pub chat: bool,
    pub lobby_compact: bool,
    lobby: Option<f32>,
    inspector: Option<f32>,
    chat_width: Option<f32>,
    top: Option<f32>,
    role_column: Option<f32>,
}

struct Defaults {
    lobby: f32,
    inspector: f32,
    chat: f32,
    top: f32,
}

fn defaults(screen: Vec2) -> Defaults {
    let compact = screen.x < 1500.0;
    Defaults {
        lobby: if compact { 210.0 } else { 250.0 },
        inspector: if compact { 320.0 } else { 360.0 },
        chat: if compact { 250.0 } else { 300.0 },
        top: (screen.y * 0.5).round(),
    }
}

impl StudioLayout {
    pub(super) fn new() -> Self {
        Self {
            chat: true,
            ..Self::default()
        }
    }

    pub(super) fn role_column(&self, width: f32) -> f32 {
        self.role_column
            .unwrap_or(180.0)
            .clamp(102., (width * 0.31).max(102.))
    }

    pub(super) fn resize_role_column(&mut self, width: f32, dx: f32) {
        self.role_column = Some((self.role_column(width) + dx).clamp(102., (width * 0.31).max(102.)));
    }

    pub(super) fn reset_role_column(&mut self) {
        self.role_column = None;
    }
}

#[derive(Clone, Copy)]
enum Split {
    Lobby,
    Inspector,
    Chat,
    Top,
}

impl Studio {
    fn download_strip(&self, ui: &mut Ui, rect: Rect, download: &live::Progress) {
        let palette = self.prefs.theme.palette();
        let lang = self.prefs.locale;
        let t = download.transfer;
        let label = lang.tr("media.transfer.state.loading");
        let percent = download.percent();
        let mut text = format!("{label}   {percent}%   ·   {} / {}", t.files_done, t.files_total);
        let unit = lang.tr("media.transfer.megabytes");
        if t.total > 0 {
            text.push_str(&format!("   ·   {:.1} / {:.1} {unit}", t.done as f64 / 1e6, t.total as f64 / 1e6));
        } else if t.done > 0 {
            text.push_str(&format!("   ·   {:.1} {unit}", t.done as f64 / 1e6));
        }
        let (speed, eta) = download.speed_and_eta();
        if speed > 0.0 {
            text.push_str(&format!("   ·   {:.2} {}", speed / 1e6, lang.tr("media.transfer.speedUnit")));
            if let Some(seconds) = eta {
                text.push_str(&format!("   ·   ≈ {}:{:02}", seconds / 60, seconds % 60));
            }
        }
        ui.painter().rect_filled(rect, 0, palette.header);
        let inner = rect.shrink2(Vec2::new(14.0, 0.0));
        let mut row = child(ui, "media_download", inner);
        row.set_clip_rect(inner);
        row.with_layout(Layout::left_to_right(Align::Center), |ui| {
            progress(ui, (inner.width() * 0.20).min(300.), t.fraction(), None);
            ui.add_space(6.);
            ui.add(egui::Label::new(RichText::new(text).size(12.0)).truncate());
        });
    }

    pub(super) fn workspace(&mut self, ui: &mut Ui) {
        let palette = self.prefs.theme.palette();
        let rect = ui.max_rect();
        let screen = rect.size();
        let painter = ui.painter().clone();
        painter.rect_filled(rect, 0, palette.bg);
        widgets::body_glow(ui, rect, palette.glow);

        let head = Rect::from_min_max(rect.min, Pos2::new(rect.right(), rect.top() + HEADER));
        painter.rect_filled(head, 0, palette.header);
        painter.hline(head.x_range(), head.bottom() - 0.5, Stroke::new(1., palette.border));
        let defaults = defaults(screen);
        let single = self.local();
        let expanded = self.expanded;
        // The video lives in its own window: the inspector takes its place.
        let popped = self.native.popped;
        // Avoid resizing the timeline for every tiny update on a fast LAN.
        let mut body_top = head.bottom();
        if let Some(download) = self.download.as_ref().filter(|d| d.started.elapsed() >= Duration::from_millis(500)) {
            let strip = Rect::from_min_size(head.left_bottom(), Vec2::new(head.width(), 26.));
            self.download_strip(ui, strip, download);
            body_top = strip.bottom();
        }
        let body = Rect::from_min_max(
            Pos2::new(rect.left(), body_top),
            rect.max,
        )
        .shrink(if expanded { 0.0 } else { GAP });

        let layout = &mut self.prefs.layout;
        let lobby_w = if single || expanded {
            0.0
        } else if layout.lobby_compact {
            68.0
        } else {
            layout.lobby.unwrap_or(defaults.lobby).clamp(190.0, 460.0)
        };
        let lobby = Rect::from_min_size(body.min, Vec2::new(lobby_w, body.height()));
        let studio = Rect::from_min_max(
            Pos2::new(if lobby_w > 0.0 { lobby.right() + GAP } else { body.left() }, body.top()),
            body.max,
        );
        let top_max = (studio.height() - GAP - 250.0).max(100.0);
        let top_h = if expanded {
            studio.height()
        } else {
            layout.top.unwrap_or(defaults.top).clamp(200.0_f32.min(top_max), top_max)
        };
        let top = Rect::from_min_size(studio.min, Vec2::new(studio.width(), top_h));
        let timeline = Rect::from_min_max(Pos2::new(studio.left(), top.bottom() + GAP), studio.max);
        let show_chat = !single && layout.chat && !expanded;
        let chat_w = if show_chat {
            layout.chat_width.unwrap_or(defaults.chat).clamp(220.0, 540.0)
        } else {
            0.0
        };
        let inspector_w = if expanded {
            0.0
        } else if popped {
            (top.width() - if show_chat { chat_w + GAP } else { 0.0 }).max(200.0)
        } else {
            layout
                .inspector
                .unwrap_or(defaults.inspector)
                .clamp(280.0, 960.0)
                .min((top.width() - chat_w - 2.0 * GAP - 240.0).max(200.0))
        };
        let chat = Rect::from_min_size(
            Pos2::new(top.right() - chat_w, top.top()),
            Vec2::new(chat_w, top.height()),
        );
        let inspector_right = if show_chat { chat.left() - GAP } else { top.right() };
        let inspector = Rect::from_min_max(
            Pos2::new(inspector_right - inspector_w, top.top()),
            Pos2::new(inspector_right, top.bottom()),
        );
        let video = Rect::from_min_max(
            top.min,
            Pos2::new(
                if expanded { top.right() } else { inspector.left() - GAP },
                top.bottom(),
            ),
        );

        self.header(&mut child(ui, "header", head.shrink2(Vec2::new(14., 8.))));
        if lobby_w > 0.0 {
            self.participants_panel(&mut panel(ui, "participants", lobby, palette.panel));
        }
        if !popped {
            self.viewer(&mut panel(ui, "viewer", video, Color32::BLACK));
        }
        if !expanded {
            let inspector_fill = palette.panel;
            let mut inspector_ui = panel(ui, "inspector", inspector, inspector_fill);
            paint_fill(
                &inspector_ui,
                inspector.shrink(1.0),
                CornerRadius::same(9),
                Fill::Diagonal(palette.raised, palette.panel),
            );
            let mut content = inspector_ui.new_child(
                UiBuilder::new()
                    .max_rect(inspector.shrink(14.0))
                    .layout(Layout::top_down(Align::Min)),
            );
            content.set_clip_rect(inspector.shrink(1.0));
            self.inspector(&mut content);
            if show_chat {
                self.chat_panel(&mut panel(ui, "chat", chat, palette.panel));
            }
            self.timeline(&mut panel(ui, "timeline", timeline, palette.panel));
        }

        if expanded {
            return;
        }
        let mut changed = false;
        let mut handles = Vec::new();
        if lobby_w > 0.0 && !self.prefs.layout.lobby_compact {
            handles.push((Split::Lobby, Rect::from_min_size(lobby.right_top(), Vec2::new(GAP, lobby.height())), lobby_w));
        }
        if !popped {
            handles.push((
                Split::Inspector,
                Rect::from_min_size(Pos2::new(inspector.left() - GAP, top.top()), Vec2::new(GAP, top.height())),
                inspector_w,
            ));
        }
        if show_chat {
            handles.push((
                Split::Chat,
                Rect::from_min_size(Pos2::new(chat.left() - GAP, top.top()), Vec2::new(GAP, top.height())),
                chat_w,
            ));
        }
        handles.push((
            Split::Top,
            Rect::from_min_size(top.left_bottom(), Vec2::new(top.width(), GAP)),
            top_h,
        ));
        for (split, handle, current) in handles {
            let vertical = matches!(split, Split::Top);
            let response = splitter(ui, split as u8, handle, vertical);
            let layout = &mut self.prefs.layout;
            if response.double_clicked() {
                match split {
                    Split::Lobby => layout.lobby = None,
                    Split::Inspector => layout.inspector = None,
                    Split::Chat => layout.chat_width = None,
                    Split::Top => layout.top = None,
                }
                changed = true;
            } else if response.dragged() {
                let delta = ui.input(|input| input.pointer.delta());
                match split {
                    Split::Lobby => layout.lobby = Some((current + delta.x).clamp(190.0, 460.0)),
                    Split::Inspector => {
                        layout.inspector = Some((current - delta.x).clamp(280.0, 960.0))
                    }
                    Split::Chat => layout.chat_width = Some((current - delta.x).clamp(220.0, 540.0)),
                    Split::Top => layout.top = Some((current + delta.y).clamp(100.0, top_max)),
                }
                ui.ctx().request_repaint();
            }
            changed |= response.drag_stopped();
        }
        if changed {
            let _ = self.save_prefs();
        }
    }

    fn participants_panel(&mut self, ui: &mut Ui) {
        let palette = self.prefs.theme.palette();
        let lang = self.prefs.locale;
        let compact = self.prefs.layout.lobby_compact;
        let rect = ui.max_rect();
        let title = Rect::from_min_size(rect.min, Vec2::new(rect.width(), 41.0));
        ui.painter().hline(
            title.x_range(),
            title.bottom() - 0.5,
            Stroke::new(1.0, palette.border),
        );
        let mut head = ui.new_child(
            UiBuilder::new()
                .max_rect(title.shrink2(Vec2::new(if compact { 6.0 } else { 12.0 }, 6.0)))
                .layout(if compact {
                    Layout::centered_and_justified(egui::Direction::LeftToRight)
                } else {
                    Layout::left_to_right(Align::Center)
                }),
        );
        if !compact {
            head.label(panel_title(lang.tr("lobby.title"), &palette));
        }
        let mut toggle = false;
        head.with_layout(Layout::right_to_left(Align::Center), |ui| {
            toggle = ui
                .add(CssButton::new(Kind::Icon, "☰").hint(lang.tr("studio.collapseLobby")))
                .clicked();
        });
        if toggle {
            self.prefs.layout.lobby_compact = !compact;
            let _ = self.save_prefs();
        }

        let list = Rect::from_min_max(Pos2::new(rect.left(), title.bottom()), rect.max)
            .shrink(if compact { 4.0 } else { 8.0 });
        let mut body = ui.new_child(
            UiBuilder::new()
                .max_rect(list)
                .layout(Layout::top_down(Align::Min)),
        );
        let online: Vec<String> = {
            let mut names = if self.local() {
                vec![self.prefs.name.clone()]
            } else {
                self.participants.clone()
            };
            names.dedup();
            let me = self.prefs.name.clone();
            let host = names.first().cloned();
            names.sort_by(|a, b| {
                let order = |name: &String| {
                    if *name == me {
                        0
                    } else if Some(name) == host.as_ref() {
                        1
                    } else {
                        2
                    }
                };
                order(a).cmp(&order(b)).then_with(|| a.to_lowercase().cmp(&b.to_lowercase()))
            });
            names
        };
        let host_name = if self.session.host().is_some() {
            Some(self.prefs.name.clone())
        } else {
            self.participants.first().cloned()
        };
        let stats = self.player_stats();
        let mut offline: Vec<String> = stats
            .keys()
            .filter(|name| !online.contains(name))
            .cloned()
            .collect();
        offline.sort_by_key(|name| name.to_lowercase());
        let mut moderation = None;
        egui::ScrollArea::vertical()
            .auto_shrink([false; 2])
            .show(&mut body, |ui| {
                ui.spacing_mut().item_spacing.y = 6.0;
                for (names, active) in [(&online, true), (&offline, false)] {
                    if names.is_empty() {
                        continue;
                    }
                    if !compact {
                        let key = if active { "lobby.online" } else { "lobby.offline" };
                        ui.add_space(2.0);
                        ui.horizontal(|ui| {
                            ui.add_space(4.0);
                            ui.label(
                                RichText::new(lang.tf(key, &[("n", &names.len())]).to_uppercase())
                                    .font(bold(10.0))
                                    .extra_letter_spacing(0.8)
                                    .color(palette.muted),
                            );
                        });
                    }
                    for name in names.iter() {
                        let stat = stats.get(name).copied().unwrap_or_default();
                        let action = self.player_card(
                            ui,
                            name,
                            stat,
                            active,
                            host_name.as_deref() == Some(name.as_str()),
                            compact,
                        );
                        if action.is_some() {
                            moderation = action;
                        }
                    }
                }
            });
        if let Some(command) = moderation {
            self.edit_room(command);
        }
    }

    /// Recorded and claimed line counts per participant, as `sceneProgress()` reports them.
    fn player_stats(&self) -> BTreeMap<String, PlayerStats> {
        let mut stats: BTreeMap<String, PlayerStats> = BTreeMap::new();
        // A Free scene counts clips by who recorded them.
        for clip in crate::free::live_clips(&self.scene) {
            stats.entry(clip.recorded_by.clone()).or_default().recorded += 1;
        }
        for line in &self.scene.lines {
            let owner = self.scene.owner(line).map(str::to_owned);
            if let Some(owner) = &owner {
                stats.entry(owner.clone()).or_default().claimed += 1;
            }
            if line.take.asset.is_some()
                && let Some(author) = line.take.recorded_by.clone().or(owner)
            {
                stats.entry(author).or_default().recorded += 1;
            }
        }
        stats
    }

    fn player_card(
        &mut self,
        ui: &mut Ui,
        name: &str,
        stats: PlayerStats,
        online: bool,
        is_host: bool,
        compact: bool,
    ) -> Option<Edit> {
        let palette = self.prefs.theme.palette();
        let lang = self.prefs.locale;
        let me = online && name == self.prefs.name;
        let moderator = online && self.moderators.contains(name);
        let (ping, activity) = if me && self.guest() {
            (self.ping, self.download.as_ref().map(live::Progress::percent))
        } else {
            self.peers.get(name).map_or((None, None), |peer| (peer.ping, peer.activity))
        };
        let show_ping = online && !self.local() && (ping.is_some() || !is_host);
        let live_line = if me { self.recording.as_ref().map(|recording| recording.line) } else { online.then(|| self.live.get(name).copied()).flatten() };
        // In a Free scene: the track this participant records on, and the one they hold.
        let free_scene = self.scene.free();
        let live_track = if me {
            self.recording.as_ref().and_then(|recording| recording.free.clone())
        } else {
            online.then(|| self.free_view.recordings.get(name).map(|(mark, _)| mark.track.clone())).flatten()
        };
        let live_line = live_line.filter(|_| !free_scene);
        let held = crate::free::held_track(&self.scene, name).map(|track| track.name.clone());
        let recording = live_line.is_some() || live_track.is_some();
        let opacity = if online { 1.0 } else { 0.55 };
        let pct = if stats.claimed > 0 {
            stats.recorded as f32 / stats.claimed as f32
        } else if stats.recorded > 0 {
            1.0
        } else {
            0.0
        };
        let border = if recording {
            rgba(0xef4444, 0.6)
        } else if me {
            rgba(0x8b5cf6, 0.45)
        } else {
            palette.border
        };
        let mut action = None;
        let width = ui.available_width();
        let frame = egui::Frame::new()
            .fill(palette.raised)
            .stroke(Stroke::new(1.0, border.gamma_multiply(opacity)))
            .corner_radius(6)
            .inner_margin(if compact { egui::Margin::same(5) } else { egui::Margin::symmetric(8, 7) });
        let response = frame
            .show(ui, |ui| {
                ui.set_width(width - if compact { 10.0 } else { 16.0 });
                if me {
                    let rect = ui.max_rect().expand2(Vec2::new(8.0, 7.0));
                    paint_fill(
                        ui,
                        rect,
                        CornerRadius::same(6),
                        Fill::Vertical(rgba(0x8b5cf6, 0.08), Color32::TRANSPARENT),
                    );
                }
                ui.spacing_mut().item_spacing = Vec2::new(8.0, 4.0);
                ui.horizontal(|ui| {
                    if compact {
                        ui.add_space(((ui.available_width() - 30.0) / 2.0).max(0.0));
                    }
                    avatar(ui, name, online, recording, &palette, opacity);
                    if compact {
                        return;
                    }
                    if stats.claimed > 0 && stats.recorded >= stats.claimed {
                        ui.label(RichText::new("✓").size(13.0).color(palette.success))
                            .on_hover_text(lang.tr("studio.done"));
                    }
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        ui.spacing_mut().item_spacing.x = 4.0;
                        let menu = online && !me && self.session.host().is_some();
                        if menu {
                            let response = ui.add(CssButton::new(Kind::Plain, "⋯").padding(8.0, 2.0));
                            egui::Popup::menu(&response).show(|ui| {
                                ui.spacing_mut().item_spacing.y = 6.0;
                                if ui
                                    .add(CssButton::new(
                                        Kind::Outline,
                                        lang.tr(if moderator { "moderator.revoke" } else { "moderator.grant" }),
                                    ))
                                    .clicked()
                                {
                                    action = Some(Edit::SetModerator {
                                        participant: name.to_owned(),
                                        enabled: !moderator,
                                    });
                                    ui.close();
                                }
                                if ui.add(CssButton::new(Kind::Delete, lang.tr("kick.button"))).clicked() {
                                    action = Some(Edit::DisconnectParticipant(name.to_owned()));
                                    ui.close();
                                }
                            });
                        }
                        if me {
                            tag(ui, lang.tr("lobby.you"), palette.accent_soft, palette.accent_text);
                        }
                        if moderator {
                            tag(ui, "🛡", rgb(0x0c4a6e), rgb(0x7dd3fc))
                                .on_hover_text(lang.tr("moderator.title"));
                        }
                        if is_host {
                            tag(
                                ui,
                                &format!("👑 {}", lang.tr("lobby.host")),
                                palette.warning_soft,
                                palette.warning_text,
                            );
                        }
                        // Lay out the badges and moderation menu first, then fit
                        // the name and latency into the space actually left.
                        ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                            let latency = show_ping.then(|| {
                                let color = match ping {
                                    Some(ms) if ms < 80 => if palette.light { rgb(0x166534) } else { rgb(0x6ee7b7) },
                                    Some(ms) if ms < 150 => palette.warning_text,
                                    Some(ms) if ms < 300 => if palette.light { rgb(0x9a3412) } else { rgb(0xfdba74) },
                                    Some(_) => if palette.light { rgb(0x991b1b) } else { rgb(0xfca5a5) },
                                    None => palette.secondary,
                                };
                                let ms = ping.map_or_else(|| "—".to_owned(), |ms| ms.to_string());
                                let full = format!("{ms} ms");
                                let font = FontId::proportional(10.0);
                                let available = ui.available_width() - 32.0;
                                let label = [format!("● {full}"), format!("{ms}ms"), ms, "●".into()].into_iter()
                                    .map(|s| ui.painter().layout_no_wrap(s, font.clone(), color))
                                    .find(|galley| galley.size().x <= available);
                                (label, full, color)
                            });
                            let reserve = latency.as_ref().and_then(|(g, _, _)| g.as_ref()).map_or(0.0, |g| g.size().x + 12.0);
                            let width = (ui.available_width() - reserve).max(1.0);
                            widgets::label_in(ui, [width, 18.0], egui::Label::new(
                                RichText::new(name).font(bold(13.0)).color(palette.text.gamma_multiply(opacity)),
                            ).truncate()).on_hover_text(name);
                            if let Some((Some(galley), full, color)) = latency {
                                let (rect, response) = ui.allocate_exact_size(galley.size() + Vec2::new(8.0, 4.0), Sense::hover());
                                ui.painter().rect_filled(rect, 5, color.gamma_multiply(0.12));
                                ui.painter().galley(rect.center() - galley.size() / 2.0, galley, color);
                                response.on_hover_text(full);
                            }
                        });
                    });
                });
                if compact {
                    return;
                }
                if let Some(pct) = activity {
                    tag(ui, &lang.tf("lobby.downloading", &[("pct", &pct)]), rgba(0x22d3ee, 0.14), rgb(0x67e8f9));
                    progress(ui, ui.available_width(), f32::from(pct) / 100.0, Some(Fill::Solid(palette.accent)));
                }
                let small = |text: String| {
                    RichText::new(text)
                        .size(10.0)
                        .color(palette.secondary.gamma_multiply(opacity))
                };
                if free_scene {
                    // Clips recorded and the track held, instead of line progress.
                    ui.horizontal(|ui| {
                        ui.label(small(lang.tf("free.clipCount", &[("n", &stats.recorded)])));
                        if let Some(track) = &held {
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                ui.add(egui::Label::new(small(format!("🎙 {track}"))).truncate());
                            });
                        }
                    });
                    if let Some(track) = live_track.as_ref().and_then(|id| crate::free::track(&self.scene, id)) {
                        tag(ui, &lang.tf("free.lobbyRecording", &[("track", &track.name)]), rgba(0xef4444, 0.2), rgb(0xfca5a5));
                    }
                    return;
                }
                ui.horizontal(|ui| {
                    ui.label(small(lang.tf("lobby.recorded", &[("n", &stats.recorded)])));
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        ui.label(small(lang.tf("lobby.claimed", &[("n", &stats.claimed)])));
                    });
                });
                progress(ui, ui.available_width(), pct, None);
                if let Some(line) = live_line {
                    let number = self.line_numbers().get(&line).copied().unwrap_or(0);
                    tag(ui, &lang.tf("lobby.recording", &[("id", &number)]), rgba(0xef4444, 0.2), rgb(0xfca5a5));
                } else if me && self.info.is_some() && !self.local() {
                    tag(ui, lang.tr("media.ready"), rgba(0x22d3ee, 0.14), rgb(0x67e8f9));
                }
            })
            .response;
        response.on_hover_text(format!(
            "{name} · {}",
            lang.tr(if online { "online" } else { "studio.offline" })
                .trim_start_matches("👥 ")
                .trim_end_matches(':')
        ));
        action
    }

    fn chat_panel(&mut self, ui: &mut Ui) {
        let palette = self.prefs.theme.palette();
        let lang = self.prefs.locale;
        let rect = ui.max_rect();
        let title = Rect::from_min_size(rect.min, Vec2::new(rect.width(), 36.0));
        ui.painter().hline(
            title.x_range(),
            title.bottom() - 0.5,
            Stroke::new(1.0, palette.border),
        );
        ui.painter().text(
            Pos2::new(title.left() + 12.0, title.center().y),
            egui::Align2::LEFT_CENTER,
            lang.tr("chat.title").to_uppercase(),
            bold(11.0),
            palette.secondary,
        );
        let form = Rect::from_min_max(Pos2::new(rect.left(), rect.bottom() - 48.0), rect.max);
        ui.painter().hline(form.x_range(), form.top() + 0.5, Stroke::new(1.0, palette.border));
        let messages = Rect::from_min_max(Pos2::new(rect.left(), title.bottom()), Pos2::new(rect.right(), form.top()))
            .shrink2(Vec2::new(12.0, 10.0));
        let mut list = ui.new_child(
            UiBuilder::new()
                .max_rect(messages)
                .layout(Layout::top_down(Align::Min)),
        );
        egui::ScrollArea::vertical()
            .id_salt("studio-chat")
            .stick_to_bottom(true)
            .auto_shrink([false; 2])
            .show(&mut list, |ui| {
                ui.spacing_mut().item_spacing.y = 7.0;
                if self.messages.is_empty() {
                    ui.add_space(12.0);
                    ui.vertical_centered(|ui| {
                        ui.label(RichText::new(lang.tr("chat.empty")).size(11.0).color(palette.muted));
                    });
                }
                let me = self.prefs.name.trim().to_owned();
                let others: Vec<String> = self.participants.iter().filter(|name| name.trim() != me).cloned().collect();
                let others: Vec<&str> = others.iter().map(String::as_str).collect();
                let host = self.participants.first().cloned();
                let moderators = self.moderators.clone();
                let broadcast = |author: &String| host.as_ref() == Some(author) || moderators.contains(author);
                let messages = std::mem::take(&mut self.messages);
                for message in &messages {
                    let time = chat_time(message.stamp);
                    if let Some(key) = &message.system {
                        let params: Vec<(&str, &dyn std::fmt::Display)> = message
                            .params
                            .iter()
                            .map(|(name, value)| (name.as_str(), value as &dyn std::fmt::Display))
                            .collect();
                        let text = if lang.tr(key) == key {
                            message.text.clone()
                        } else {
                            lang.tf(key, &params)
                        };
                        ui.add(
                            egui::Label::new(
                                RichText::new(format!("{time} {text}"))
                                    .italics()
                                    .size(11.0)
                                    .color(palette.muted),
                            )
                            .wrap(),
                        );
                        continue;
                    }
                    let mine = message.author == self.prefs.name;
                    let mut job = egui::text::LayoutJob::default();
                    job.wrap.max_width = ui.available_width();
                    let format = |font: FontId, color: Color32| egui::TextFormat {
                        font_id: font,
                        color,
                        ..Default::default()
                    };
                    job.append(&format!("{time} "), 0.0, format(FontId::proportional(10.0), palette.muted));
                    job.append(
                        &format!("{}:", message.author),
                        0.0,
                        format(
                            bold(12.0),
                            if mine { palette.accent_text } else { palette.warning_text },
                        ),
                    );
                    job.append(" ", 0.0, format(FontId::proportional(12.0), palette.text));
                    job.append(&message.text, 0.0, format(FontId::proportional(12.0), palette.text));
                    // Messages for this participant stand out; the one a notification
                    // opened is brought into view.
                    let focused = self.background.chat_focus.is_some_and(|(stamp, _)| stamp == message.stamp);
                    let mention = !mine && super::notify::mentions(&message.text, &self.prefs.name, &others, broadcast(&message.author));
                    if focused || mention {
                        let response = egui::Frame::new()
                            .fill(if focused { palette.accent_soft } else { palette.accent_soft.gamma_multiply(0.5) })
                            .stroke(Stroke::new(1.0, if focused { palette.accent } else { Color32::TRANSPARENT }))
                            .corner_radius(4)
                            .inner_margin(egui::Margin::symmetric(4, 2))
                            .show(ui, |ui| ui.add(egui::Label::new(job).wrap()))
                            .response;
                        if focused && !self.background.chat_scrolled {
                            response.scroll_to_me(Some(Align::Center));
                            self.background.chat_scrolled = true;
                        }
                    } else {
                        ui.add(egui::Label::new(job).wrap());
                    }
                }
                self.messages = messages;
            });
        let mut row = ui.new_child(
            UiBuilder::new()
                .max_rect(form.shrink(8.0))
                .layout(Layout::left_to_right(Align::Center)),
        );
        row.spacing_mut().item_spacing.x = 6.0;
        let enabled = !self.local();
        row.add_enabled_ui(enabled, |ui| {
            let width = (ui.available_width() - 44.0).max(50.0);
            let input = self.chat_input(ui, width, messages);
            let enter = input.lost_focus() && ui.input(|input| input.key_pressed(egui::Key::Enter));
            let send = ui
                .add(CssButton::new(Kind::Record, "➤").min_size(Vec2::new(38.0, 32.0)))
                .clicked();
            if (send || enter) && !self.message.trim().is_empty() {
                self.mentions = None;
                let message = std::mem::take(&mut self.message);
                self.edit_room(Edit::Chat(message));
                input.request_focus();
            }
        });
    }
}

#[derive(Clone, Copy, Default)]
struct PlayerStats {
    recorded: usize,
    claimed: usize,
}

fn rgb(hex: u32) -> Color32 {
    widgets::rgb(hex)
}

/// `hsl(hash % 360, 62%, 52%)` from the original `playerColor`.
pub(super) fn player_color(nick: &str) -> Color32 {
    let mut hash: u32 = 0;
    for ch in nick.chars() {
        hash = hash.wrapping_mul(31).wrapping_add(ch as u32);
    }
    hsl((hash % 360) as f32, 0.62, 0.52)
}

pub(super) fn hsl(hue: f32, saturation: f32, lightness: f32) -> Color32 {
    let c = (1.0 - (2.0 * lightness - 1.0).abs()) * saturation;
    let h = hue / 60.0;
    let x = c * (1.0 - (h % 2.0 - 1.0).abs());
    let (r, g, b) = match h as u32 {
        0 => (c, x, 0.0),
        1 => (x, c, 0.0),
        2 => (0.0, c, x),
        3 => (0.0, x, c),
        4 => (x, 0.0, c),
        _ => (c, 0.0, x),
    };
    let m = lightness - c / 2.0;
    let channel = |v: f32| ((v + m) * 255.0).round().clamp(0.0, 255.0) as u8;
    Color32::from_rgb(channel(r), channel(g), channel(b))
}

/// Two-letter initials, as the original `initials()` derives them.
pub(super) fn initials(nick: &str) -> String {
    let words: Vec<&str> = nick
        .trim()
        .split(|c: char| c.is_whitespace() || "_.-".contains(c))
        .filter(|word| !word.is_empty())
        .collect();
    let letters: String = if words.len() > 1 {
        words[0].chars().take(1).chain(words[1].chars().take(1)).collect()
    } else {
        nick.chars().take(2).collect()
    };
    letters.to_uppercase()
}

fn avatar(ui: &mut Ui, name: &str, online: bool, recording: bool, palette: &Palette, opacity: f32) {
    let (rect, _) = ui.allocate_exact_size(Vec2::splat(30.0), Sense::hover());
    let painter = ui.painter();
    painter.circle_filled(rect.center(), 15.0, player_color(name).gamma_multiply(opacity));
    painter.text(
        rect.center(),
        egui::Align2::CENTER_CENTER,
        initials(name),
        bold(12.0),
        Color32::WHITE.gamma_multiply(opacity),
    );
    let dot = rect.right_bottom() - Vec2::splat(4.0);
    painter.circle_filled(dot, 6.0, palette.raised);
    painter.circle_filled(
        dot,
        4.0,
        if recording {
            palette.danger
        } else if online {
            palette.success
        } else {
            palette.muted
        },
    );
}

pub(super) fn local_offset() -> i64 {
    local_offset_seconds()
}

/// The offset that applied at a moment, in seconds since 1970: it differs between summer and
/// winter.
#[cfg(windows)]
pub(super) fn local_offset_at(seconds: i64) -> i64 {
    use windows::Win32::Foundation::{FILETIME, SYSTEMTIME};
    use windows::Win32::System::Time::{FileTimeToSystemTime, SystemTimeToFileTime, SystemTimeToTzSpecificLocalTime};
    /// File times count 100 ns steps.
    const SECOND: i64 = 10_000_000;
    const EPOCH: i64 = 11_644_473_600;
    let offset = || -> windows::core::Result<i64> {
        let ticks = (seconds + EPOCH) * SECOND;
        let utc = FILETIME { dwLowDateTime: ticks as u32, dwHighDateTime: (ticks >> 32) as u32 };
        let (mut there, mut here, mut local) = (SYSTEMTIME::default(), SYSTEMTIME::default(), FILETIME::default());
        unsafe {
            FileTimeToSystemTime(&utc, &mut there)?;
            SystemTimeToTzSpecificLocalTime(None, &there, &mut here)?;
            SystemTimeToFileTime(&here, &mut local)?;
        }
        let local = i64::from(local.dwHighDateTime) << 32 | i64::from(local.dwLowDateTime);
        Ok((local - ticks) / SECOND)
    };
    offset().unwrap_or_else(|_| local_offset_seconds())
}

#[cfg(not(windows))]
pub(super) fn local_offset_at(_: i64) -> i64 {
    0
}

fn chat_time(stamp: u64) -> String {
    let seconds = (stamp / 1000) as i64;
    let local = (seconds + local_offset_at(seconds)).rem_euclid(86_400);
    format!("{:02}:{:02}", local / 3600, local % 3600 / 60)
}

#[cfg(windows)]
fn local_offset_seconds() -> i64 {
    use windows::Win32::System::Time::{GetTimeZoneInformation, TIME_ZONE_INFORMATION};
    let mut info = TIME_ZONE_INFORMATION::default();
    let mode = unsafe { GetTimeZoneInformation(&mut info) };
    let daylight = if mode == 2 { info.DaylightBias } else { 0 };
    -i64::from(info.Bias + daylight) * 60
}

#[cfg(not(windows))]
fn local_offset_seconds() -> i64 {
    0
}

fn panel_title(text: &str, palette: &Palette) -> RichText {
    RichText::new(text.to_uppercase())
        .font(bold(11.0))
        .extra_letter_spacing(0.8)
        .color(palette.secondary)
}

fn child(ui: &mut Ui, id: &str, rect: Rect) -> Ui {
    let mut child = ui.new_child(
        UiBuilder::new()
            .id_salt(id)
            .max_rect(rect)
            .layout(Layout::left_to_right(Align::Center)),
    );
    child.set_clip_rect(rect.expand(4.0).intersect(ui.clip_rect()));
    child
}

/// `.panel`: rounded card with a 1 px border.
pub(super) fn panel(ui: &mut Ui, id: &str, rect: Rect, fill: Color32) -> Ui {
    let palette = Palette::of(ui.ctx());
    ui.painter().rect(
        rect,
        CornerRadius::same(10),
        fill,
        Stroke::new(1., palette.border),
        StrokeKind::Inside,
    );
    let mut child = ui.new_child(
        UiBuilder::new()
            .id_salt(id)
            .max_rect(rect.shrink(1.0))
            .layout(Layout::top_down(Align::Min)),
    );
    child.set_clip_rect(rect.shrink(1.0).intersect(ui.clip_rect()));
    child
}

fn splitter(ui: &mut Ui, id: u8, handle: Rect, vertical: bool) -> egui::Response {
    let palette = Palette::of(ui.ctx());
    let response = ui
        .interact(handle, ui.scope_id().with(("splitter", id)), Sense::click_and_drag())
        .on_hover_and_drag_cursor(if vertical {
            CursorIcon::ResizeRow
        } else {
            CursorIcon::ResizeColumn
        })
        .on_hover_text(Locale::of(ui.ctx()).tr("splitter.hint"));
    if response.hovered() || response.dragged() {
        let line = if vertical {
            Rect::from_min_max(
                Pos2::new(handle.left() + handle.width() * 0.35, handle.top() + 2.0),
                Pos2::new(handle.right() - handle.width() * 0.35, handle.top() + 4.0),
            )
        } else {
            Rect::from_min_max(
                Pos2::new(handle.left() + 2.0, handle.top() + handle.height() * 0.3),
                Pos2::new(handle.left() + 4.0, handle.bottom() - handle.height() * 0.3),
            )
        };
        ui.painter().rect_filled(line, 3, palette.accent);
    }
    response
}

#[cfg(test)]
mod panel_tests;
