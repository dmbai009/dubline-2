//! Video box, prompter, record cue and transport after the original
//! `.video-box`, `.video-prompter`, `.record-cue` and `.studio-transport`.
use super::layout::{bold, semibold};
use super::widgets::{CssButton, Kind, range, rgb, rgba, select};
use super::*;
use egui::{Align, CornerRadius, Layout, UiBuilder};

pub(super) const RATES: [f64; 6] = [1.0, 1.25, 1.5, 2.0, 3.0, 4.0];
const PROMPTER_MAX_LINES: usize = 4;
const TRANSPORT_HEIGHT: f32 = 78.0;

/// `0:00` clock of the transport.
pub(super) fn short_clock(seconds: f64) -> String {
    let total = seconds.max(0.0).floor() as u64;
    if total >= 3600 {
        format!("{}:{:02}:{:02}", total / 3600, total % 3600 / 60, total % 60)
    } else {
        format!("{}:{:02}", total / 60, total % 60)
    }
}

impl Studio {
    pub(super) fn viewer(&mut self, ui: &mut Ui) {
        let rect = ui.max_rect();
        let mut bar = rect;
        bar.min.y = (rect.bottom() - TRANSPORT_HEIGHT).max(rect.top());
        // Keep the controls alive when scrubbing outside the bar or picking a
        // playback speed from the popup above it. Never resize the fullscreen image.
        let controls = !self.fullscreen || egui::Popup::is_any_open(ui.ctx()) || ui.input(|input| {
            let pointer = &input.pointer;
            pointer.hover_pos().is_some_and(|p| bar.expand(12.0).contains(p))
                || pointer.any_down() && pointer.press_origin().is_some_and(|p| bar.contains(p))
        });
        let mut surface = rect;
        if controls {
            surface.max.y = bar.top();
        }
        let video = if self.fullscreen { rect } else { surface };
        let mut video_ui = ui.new_child(UiBuilder::new().max_rect(video));
        video_ui.set_clip_rect(video.intersect(ui.clip_rect()));
        self.video(&mut video_ui, video, surface);
        if controls {
            let palette = self.prefs.theme.palette();
            ui.painter().rect_filled(
                bar,
                CornerRadius {
                    nw: 0,
                    ne: 0,
                    sw: 9,
                    se: 9,
                },
                palette.panel,
            );
            ui.painter()
                .hline(bar.x_range(), bar.top() + 0.5, Stroke::new(1.0, palette.border));
            let mut transport = ui.new_child(
                UiBuilder::new()
                    .max_rect(bar.shrink2(Vec2::new(12.0, 8.0)))
                    .layout(Layout::top_down(Align::Min)),
            );
            self.transport(&mut transport);
        }
    }

    pub(super) fn can_transport(&self) -> bool {
        // A Free scene plays without a video too.
        (self.info.is_some() || self.scene.free()) && self.recording.is_none() && (!self.watching() || self.session.host().is_some())
    }

    fn transport(&mut self, ui: &mut Ui) {
        let lang = self.prefs.locale;
        let palette = self.prefs.theme.palette();
        let duration = self.duration();
        let can = self.can_transport();
        ui.spacing_mut().item_spacing = Vec2::new(8.0, 4.0);
        let mut position = self.transport.position;
        let seek = ui.add_enabled_ui(can, |ui| {
            range(ui, &mut position, 0.0..=duration.max(0.001), ui.available_width(), lang.tr("playback.seek"))
        });
        if seek.inner.changed() {
            self.seek(position);
        }
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            let active = self.transport.playing();
            let small = |text: &str| CssButton::new(Kind::Icon, text).min_size(Vec2::new(0.0, 26.0));
            ui.add_enabled_ui(can, |ui| {
                if ui.add(small("−3").hint(lang.tr("studio.back"))).clicked() {
                    self.seek(self.transport.position - 3.0);
                }
                if ui
                    .add(
                        CssButton::new(Kind::Play, if active { "⏸" } else { "▶" })
                            .padding(12.0, 6.0)
                            .hint(lang.tr("studio.play")),
                    )
                    .clicked()
                {
                    self.toggle_play();
                    self.watch_sync();
                }
                if ui.add(small("+3").hint(lang.tr("studio.forward"))).clicked() {
                    self.seek(self.transport.position + 3.0);
                }
            });
            ui.label(
                RichText::new(format!("{} / {}", short_clock(self.transport.position), short_clock(duration)))
                    .size(11.0)
                    .color(palette.text),
            );
            if self.watching() {
                ui.label(RichText::new("▶").size(11.0).color(palette.accent));
                ui.label(
                    RichText::new(format!(
                        "{} · {}",
                        lang.tr("watch.banner"),
                        lang.tr("watch.hostControls")
                    ))
                    .size(11.0)
                    .color(palette.accent),
                );
                if self.session.host().is_none()
                    && ui
                        .add(CssButton::new(Kind::Outline, lang.tr("watch.leave")).padding(6.0, 3.0).size(11.0))
                        .clicked()
                {
                    self.watch_left = true;
                    self.stop();
                }
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                if ui
                    .add(small("⛶").hint(lang.tr("studio.fullscreen")))
                    .clicked()
                {
                    self.toggle_fullscreen();
                }
                let popped = self.native.popped;
                let (glyph, hint) = if popped {
                    (widgets::Glyph::Dock, lang.tr("video.dock"))
                } else {
                    (widgets::Glyph::PopOut, lang.tr("video.popOut"))
                };
                if ui.add(small("").glyph(glyph).hint(hint)).clicked() {
                    self.pop_video(!popped);
                }
                if !popped && !self.fullscreen
                    && ui
                        .add(small(if self.expanded { "⤡" } else { "⤢" }).hint(lang.tr(if self.expanded {
                            "video.collapse"
                        } else {
                            "video.expand"
                        })))
                        .clicked()
                {
                    self.expanded = !self.expanded;
                }
                let rates: Vec<String> = RATES.iter().map(|rate| format!("{rate}×")).collect();
                let current = RATES.iter().position(|rate| *rate == self.transport.rate).unwrap_or(0);
                let locked = self.recording.is_some() || self.watching() && self.session.host().is_none();
                ui.add_enabled_ui(!locked, |ui| {
                    if let Some(index) = select(ui, "preview-rate", lang.tr("playback.speed"), current, &rates, Some(56.0)) {
                        self.set_rate(RATES[index]);
                        self.watch_sync();
                    }
                });
                let cc = self.prefs.captions;
                let mut button = small("CC").hint(lang.tr(if cc { "playback.ccOn" } else { "playback.ccOff" }));
                if !cc {
                    button = button
                        .fill(widgets::Fill::Solid(rgba(0xf97316, 0.15)))
                        .stroke(rgb(0xf97316))
                        .color(if palette.light { rgb(0x9a3412) } else { rgb(0xfb923c) });
                }
                if ui.add(button.selected(cc)).clicked() {
                    self.prefs.captions = !cc;
                    let _ = self.save_prefs();
                }
                ui.label(
                    RichText::new(format!("{}%", (self.prefs.monitor_volume * 100.0).round()))
                        .size(11.0)
                        .color(palette.text),
                );
                let mut volume = f64::from(self.prefs.monitor_volume);
                let response = range(ui, &mut volume, 0.0..=1.0, 70.0, lang.tr("playback.master"));
                if response.double_clicked() {
                    volume = 1.0;
                }
                if response.changed() {
                    self.prefs.monitor_volume = volume as f32;
                    self.apply_listening_volume();
                }
                if response.drag_stopped() || response.double_clicked() {
                    let _ = self.save_prefs();
                }
                let muted = self.muted;
                let (rect, mute) = ui.allocate_exact_size(Vec2::splat(30.0), Sense::click());
                speaker_button(ui, rect, &mute, muted, &palette);
                let title = lang.tr(if muted { "playback.unmute" } else { "playback.mute" });
                let mute = mute.on_hover_text(title);
                mute.widget_info(|| egui::WidgetInfo::selected(egui::Role::Button, true, muted, title));
                if mute.clicked() {
                    self.muted = !muted;
                    self.apply_listening_volume();
                }
            });
        });
    }

    pub(super) fn apply_listening_volume(&self) {
        let volume = if self.muted { 0.0 } else { self.prefs.monitor_volume };
        if let Some(playback) = &self.transport.playback {
            playback.output.set_volume(volume);
        }
        if let Some(output) = self.recording.as_ref().and_then(|r| r.monitor.as_ref()) {
            output.set_volume(volume);
        }
    }

    fn set_rate(&mut self, rate: f64) {
        if self.transport.rate == rate {
            return;
        }
        let resume = self.transport.playing();
        self.stop();
        self.transport.rate = rate;
        if resume {
            self.play();
        }
    }

    /// Sends the host's playback state to everyone while watching together.
    pub(super) fn watch_sync(&mut self) {
        if self.session.host().is_none() || !self.watching() {
            return;
        }
        let playing = self.transport.playing();
        if let Some(host) = self.session.host() {
            let _ = host.apply(Edit::WatchSync {
                playing,
                position: self.transport.position,
                rate: self.transport.rate,
            });
        }
    }

    fn video(&mut self, ui: &mut Ui, rect: Rect, surface: Rect) {
        let palette = self.prefs.theme.palette();
        let response = ui.interact(surface, ui.scope_id().with("video-surface"), Sense::click());
        let p = ui.painter_at(rect);
        p.rect_filled(rect, CornerRadius { nw: 9, ne: 9, sw: 0, se: 0 }, Color32::BLACK);
        let fit = |size: Vec2| Rect::from_center_size(rect.center(), size * (rect.width() / size.x).min(rect.height() / size.y));
        if let Some((display, size)) = self.display.as_ref().and_then(|display| Some((display, display.size()?))) {
            display.paint(&p, fit(size));
        } else if let Some(texture) = &self.texture {
            p.image(
                texture.id(),
                fit(texture.resolution_vec2()),
                Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
                Color32::WHITE,
            );
        } else if self.scene.free() && self.scene.media.video.is_none() {
            // A Free scene needs no video: the clock and what to do instead.
            let lang = self.prefs.locale;
            p.text(rect.center() - Vec2::new(0.0, 18.0), egui::Align2::CENTER_CENTER, short_clock(self.transport.position), FontId::monospace(34.0), palette.text.gamma_multiply(0.8));
            p.text(rect.center() + Vec2::new(0.0, 22.0), egui::Align2::CENTER_CENTER, lang.tr("free.noVideo"), FontId::proportional(14.0), palette.secondary);
        } else {
            p.text(
                rect.center(),
                egui::Align2::CENTER_CENTER,
                self.prefs.locale.tr(if self.scene.media.video.is_some() {
                    "task.preparingVideo"
                } else {
                    "viewer.openVideoProjectOrPack"
                }),
                FontId::proportional(15.0),
                palette.secondary,
            );
        }
        self.prompter(&p, surface);
        self.record_cue(&p, surface);
        self.watch_countdown(&p, rect);
        if response.clicked() && self.scene.media.video.is_none() && !self.guest() && !self.scene.free() {
            self.open_scene_dialog();
        } else if response.double_clicked() {
            self.toggle_fullscreen();
        }
    }

    fn prompter(&self, p: &egui::Painter, rect: Rect) {
        if !self.prefs.captions || self.scene.lines.is_empty() {
            return;
        }
        let now = self.transport.position;
        let recording = self
            .recording
            .as_ref()
            .and_then(|recording| self.scene.lines.iter().find(|line| line.id == recording.line));
        let mut active: Vec<&Line> = self
            .scene
            .lines
            .iter()
            .filter(|line| now >= line.start && now < line.end)
            .filter(|line| recording.is_none_or(|r| r.id != line.id))
            .collect();
        active.sort_by(|a, b| a.start.total_cmp(&b.start).then(a.id.cmp(&b.id)));
        let mut shown: Vec<&Line> = recording.into_iter().chain(active.iter().copied()).collect();
        let total = shown.len();
        shown.truncate(PROMPTER_MAX_LINES);
        let hidden = total - shown.len();
        if shown.is_empty() {
            return;
        }
        let size = self.prefs.caption_size.min(rect.width() * 0.045).max(8.0);
        let max_width = rect.width() * 0.85 - 36.0;
        let mut rows = Vec::new();
        for line in &shown {
            let dim = recording.is_some_and(|r| r.id != line.id);
            let font = size * if dim { 0.8 } else { 1.0 };
            let alpha = if dim { 0.45 } else { 1.0 };
            let name = if recording.is_some_and(|r| r.id == line.id) {
                rgb(0xfca5a5)
            } else {
                palette_accent_text(&self.prefs.theme.palette())
            };
            let mut job = egui::text::LayoutJob::default();
            job.halign = egui::Align::Center;
            job.wrap.max_width = max_width;
            job.append(
                &format!("{}:", line.character),
                0.0,
                egui::TextFormat {
                    font_id: bold(font),
                    color: name.gamma_multiply(alpha),
                    ..Default::default()
                },
            );
            job.append(
                if line.caption.is_empty() { "…" } else { &line.caption },
                font * 0.4,
                egui::TextFormat {
                    font_id: semibold(font),
                    color: Color32::WHITE.gamma_multiply(alpha),
                    ..Default::default()
                },
            );
            let progress = ((now - line.start) / (line.end - line.start).max(0.05)).clamp(0.0, 1.0) as f32;
            rows.push((p.layout_job(job), progress));
        }
        let more = (hidden > 0).then(|| {
            p.layout_no_wrap(
                self.prefs.locale.tf("prompter.more", &[("n", &hidden)]),
                FontId::proportional(size * 0.65),
                self.prefs.theme.palette().secondary,
            )
        });
        let width = rows
            .iter()
            .map(|(galley, _)| galley.size().x)
            .chain(more.iter().map(|galley| galley.size().x))
            .fold(0.0, f32::max);
        let mut height = 0.0;
        for (index, (galley, _)) in rows.iter().enumerate() {
            height += galley.size().y + 9.0 + if index > 0 { 14.0 } else { 0.0 };
        }
        if let Some(more) = &more {
            height += more.size().y + 4.0;
        }
        let card = Rect::from_center_size(
            Pos2::new(rect.center().x, rect.bottom() - 20.0 - (height + 16.0) / 2.0),
            Vec2::new(width + 36.0, height + 16.0),
        );
        p.add(egui::Shape::Rect(
            egui::epaint::RectShape::filled(card.translate(Vec2::new(0.0, 10.0)), 10, Color32::from_black_alpha(115))
                .with_blur_width(30.0),
        ));
        p.rect(
            card,
            CornerRadius::same(10),
            Color32::from_rgba_unmultiplied(10, 10, 14, 209),
            Stroke::new(1.0, Color32::from_white_alpha(31)),
            egui::StrokeKind::Inside,
        );
        let accent = self.prefs.theme.palette().accent;
        let mut y = card.top() + 8.0;
        for (index, (galley, progress)) in rows.into_iter().enumerate() {
            if index > 0 {
                y += 8.0;
                p.hline(card.x_range().shrink(18.0), y, Stroke::new(1.0, Color32::from_white_alpha(26)));
                y += 6.0;
            }
            let size = galley.size();
            let bounds = galley.rect;
            p.galley(
                Pos2::new(card.center().x - bounds.center().x, y - bounds.top()),
                galley,
                Color32::WHITE,
            );
            y += size.y + 6.0;
            let bar = Rect::from_min_size(
                Pos2::new(card.left() + 18.0, y),
                Vec2::new((card.width() - 36.0) * progress, 3.0),
            );
            p.rect_filled(bar, CornerRadius::same(2), accent);
            y += 3.0;
        }
        if let Some(more) = more {
            let size = more.size();
            p.galley(Pos2::new(card.center().x - size.x / 2.0, y + 4.0), more, Color32::WHITE);
        }
    }

    fn record_cue(&self, p: &egui::Painter, rect: Rect) {
        let Some(recording) = &self.recording else {
            return;
        };
        // A Free recording: where it goes, how long it runs and when it stops by itself.
        if let Some(track) = recording.free.as_deref() {
            let lang = self.prefs.locale;
            let name = crate::free::track(&self.scene, track).map(|track| track.name.clone()).unwrap_or_default();
            let elapsed = (self.transport.position - recording.start).max(0.0);
            let left = recording.stop - self.transport.position;
            let mut text = format!("● REC  {}  ·  {name}", short_clock(elapsed));
            if left < 10.0 {
                text += &format!("  ·  {}", lang.tf("free.stopsIn", &[("seconds", &(left.ceil().max(0.0) as i64))]));
            }
            let galley = p.layout_no_wrap(text, bold(14.0), Color32::WHITE);
            let pill = Rect::from_min_size(rect.left_top() + Vec2::new(14.0, 14.0), galley.size() + Vec2::new(20.0, 10.0));
            p.rect_filled(pill, 99, rgba(0xdc2626, 0.85));
            p.galley(pill.min + Vec2::new(10.0, 5.0), galley, Color32::WHITE);
            return;
        }
        if !self.prefs.visual_countdown {
            return;
        }
        let Some(line) = self.scene.lines.iter().find(|line| line.id == recording.line) else {
            return;
        };
        let lang = self.prefs.locale;
        let now = self.transport.position;
        let preroll = (line.start - recording.start).max(0.0);
        let until = (line.start - now).max(0.0);
        let mode = if until > 0.02 {
            0
        } else if now <= line.end {
            1
        } else {
            2
        };
        if mode == 0 && preroll > 0.0 {
            let progress = (1.0 - until / preroll).clamp(0.0, 1.0) as f32;
            let x = rect.left() + rect.width() * progress;
            let streamer = Rect::from_min_max(Pos2::new(x - 1.5, rect.top()), Pos2::new(x + 1.5, rect.bottom()));
            p.add(egui::Shape::Rect(
                egui::epaint::RectShape::filled(streamer, 0, rgba(0xfacc15, 0.7)).with_blur_width(14.0),
            ));
            let yellow = rgba(0xfacc15, 0.95);
            let mut mesh = egui::epaint::Mesh::default();
            let stops = [(0.0, Color32::TRANSPARENT), (0.2, yellow), (0.8, yellow), (1.0, Color32::TRANSPARENT)];
            for (t, color) in stops {
                let y = egui::lerp(streamer.y_range(), t);
                mesh.colored_vertex(Pos2::new(streamer.left(), y), color);
                mesh.colored_vertex(Pos2::new(streamer.right(), y), color);
            }
            for i in 0..3u32 {
                let base = i * 2;
                mesh.add_triangle(base, base + 1, base + 2);
                mesh.add_triangle(base + 1, base + 3, base + 2);
            }
            p.add(egui::Shape::mesh(mesh));
        }
        let label = lang.tr(match mode {
            0 => "cue.ready",
            1 => "cue.speak",
            _ => "cue.finish",
        });
        let galley = p.layout_no_wrap(label.to_owned(), bold(13.0), Color32::WHITE);
        let width = 3.0 * 10.0 + 3.0 * 8.0 + galley.size().x + 28.0;
        let pill = Rect::from_min_size(
            Pos2::new(rect.center().x - width / 2.0, rect.top() + 12.0),
            Vec2::new(width, galley.size().y + 12.0),
        );
        let fill = match mode {
            0 => Color32::from_rgba_unmultiplied(10, 10, 14, 199),
            1 => Color32::from_rgba_unmultiplied(220, 38, 38, 235),
            _ => Color32::from_rgba_unmultiplied(217, 119, 6, 235),
        };
        p.rect_filled(pill, CornerRadius::same(99), fill);
        let mut x = pill.left() + 14.0 + 5.0;
        for index in 0..3 {
            let lit = mode == 0 && until <= (3 - index) as f64 / 4.0 * preroll;
            let color = if mode != 0 {
                Color32::WHITE
            } else if lit {
                rgb(0xfacc15)
            } else {
                rgb(0x3a3a48)
            };
            if lit {
                p.add(egui::Shape::Rect(
                    egui::epaint::RectShape::filled(
                        Rect::from_center_size(Pos2::new(x, pill.center().y), Vec2::splat(10.0)),
                        5,
                        rgba(0xfacc15, 0.8),
                    )
                    .with_blur_width(8.0),
                ));
            }
            p.circle_filled(Pos2::new(x, pill.center().y), 5.0, color);
            x += 18.0;
        }
        p.galley(
            Pos2::new(x - 5.0 + 3.0, pill.center().y - galley.size().y / 2.0),
            galley,
            Color32::WHITE,
        );
    }

    fn watch_countdown(&self, p: &egui::Painter, rect: Rect) {
        let Some(watch) = &self.watch else {
            return;
        };
        if self.watch_left {
            return;
        }
        let now = self.host_now();
        if watch.at <= now {
            return;
        }
        let left = (watch.at - now).div_ceil(1000).min(3);
        if left == 0 {
            return;
        }
        let center = rect.center();
        p.text(
            center + Vec2::new(0.0, 4.0),
            egui::Align2::CENTER_CENTER,
            left.to_string(),
            bold(120.0),
            Color32::from_black_alpha(204),
        );
        p.text(center, egui::Align2::CENTER_CENTER, left.to_string(), bold(120.0), Color32::WHITE);
    }
}

fn palette_accent_text(palette: &Palette) -> Color32 {
    palette.accent_text
}

/// The speaker icon of `#masterMute`.
fn speaker_button(ui: &Ui, rect: Rect, response: &egui::Response, muted: bool, palette: &Palette) {
    let painter = ui.painter();
    let (fill, stroke, color) = if muted {
        (rgba(0xef4444, 0.12), palette.danger, palette.danger)
    } else {
        (
            palette.control,
            if response.hovered() { palette.border_strong } else { palette.border },
            palette.text,
        )
    };
    painter.rect(rect, CornerRadius::same(6), fill, Stroke::new(1.0, stroke), egui::StrokeKind::Inside);
    let scale = 19.0 / 24.0;
    let origin = rect.center() - Vec2::splat(12.0 * scale);
    let point = |x: f32, y: f32| origin + Vec2::new(x, y) * scale;
    let line = Stroke::new(1.6, color);
    let body = vec![
        point(4.0, 9.0),
        point(8.0, 9.0),
        point(13.0, 5.0),
        point(13.0, 19.0),
        point(8.0, 15.0),
        point(4.0, 15.0),
    ];
    painter.add(egui::Shape::closed_line(body, line));
    if muted {
        painter.line_segment([point(17.0, 9.0), point(22.0, 15.0)], line);
        painter.line_segment([point(22.0, 9.0), point(17.0, 15.0)], line);
    } else {
        for (radius, sweep) in [(4.0, 0.9), (7.5, 0.9)] {
            let center = point(13.0, 12.0);
            let points: Vec<Pos2> = (0..=12)
                .map(|i| {
                    let angle = -sweep + 2.0 * sweep * i as f32 / 12.0;
                    center + Vec2::new(angle.cos(), angle.sin()) * radius * scale * 1.0
                })
                .collect();
            painter.add(egui::Shape::line(points, line));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::room::Watch;

    const PICTURE: Rect = Rect { min: Pos2::ZERO, max: Pos2 { x: 960.0, y: 540.0 } };

    fn studio(dir: &Path) -> Result<(Studio, Context)> {
        fs::write(dir.join("settings.json"), r#"{"check_updates":false,"name":"Ann","locale":"english"}"#)?;
        let ctx = Context::default();
        let mut app = Studio::new_at(ctx.clone(), "test".into(), None, dir.to_path_buf())?;
        app.launching = false;
        Ok((app, ctx))
    }

    /// Every text `draw` paints, with where its letters are.
    fn painted(ctx: &Context, draw: impl Fn(&egui::Painter)) -> Vec<(String, Rect)> {
        fn collect(shape: &egui::Shape, texts: &mut Vec<(String, Rect)>) {
            match shape {
                egui::Shape::Vec(shapes) => shapes.iter().for_each(|shape| collect(shape, texts)),
                egui::Shape::Text(text) => texts.push((text.galley.text().to_owned(), text.visual_bounding_rect())),
                _ => {}
            }
        }
        let input = egui::RawInput { screen_rect: Some(PICTURE), ..Default::default() };
        let mut output = ctx.run_ui(input, |ui| draw(ui.painter()));
        output.textures_delta.clear();
        let mut texts = Vec::new();
        output.shapes.iter().for_each(|clipped| collect(&clipped.shape, &mut texts));
        texts
    }

    fn texts(ctx: &Context, draw: impl Fn(&egui::Painter)) -> Vec<String> {
        painted(ctx, draw).into_iter().map(|(text, _)| text).collect()
    }

    fn line(id: u64, start: f64, end: f64, caption: &str) -> Line {
        Line { id, character: format!("Role {id}"), caption: caption.into(), start, end, ..Line::default() }
    }

    #[test]
    fn the_clock_counts_whole_seconds_and_shows_hours_when_there_are_any() {
        for (seconds, text) in [(0.0, "0:00"), (59.0, "0:59"), (59.999, "0:59"), (60.0, "1:00"), (3599.9, "59:59"), (3600.0, "1:00:00"), (36_061.0, "10:01:01"), (-3.0, "0:00")] {
            assert_eq!(short_clock(seconds), text, "{seconds}");
        }
    }

    #[test]
    fn the_prompter_shows_the_lines_spoken_now_and_counts_the_rest() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let (mut app, ctx) = studio(dir.path())?;
        app.scene.lines = vec![line(1, 3.0, 5.0, "Third"), line(2, 1.0, 5.0, "First"), line(3, 1.0, 4.0, ""), line(4, 5.0, 6.0, "Next"), line(5, 3.5, 9.0, "Fourth"), line(6, 3.6, 9.0, "Fifth"), line(7, 3.7, 9.0, "Sixth")];
        let shown = |app: &Studio| texts(&ctx, |p| app.prompter(p, PICTURE));
        app.transport.position = 0.99;
        assert!(shown(&app).is_empty(), "Before the first line");
        // From its first moment until just before its last, in order of appearance.
        app.transport.position = 1.0;
        assert_eq!(shown(&app), ["Role 2:First", "Role 3:…"]);
        app.transport.position = 3.8;
        assert_eq!(shown(&app), ["Role 2:First", "Role 3:…", "Role 1:Third", "Role 5:Fourth", "+2 more at the same time"]);
        app.transport.position = 5.0;
        assert_eq!(shown(&app), ["Role 5:Fourth", "Role 6:Fifth", "Role 7:Sixth", "Role 4:Next"]);
        app.prefs.captions = false;
        assert!(shown(&app).is_empty(), "Switched off");
        Ok(())
    }

    #[test]
    fn a_long_caption_wraps_inside_the_picture() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let (mut app, ctx) = studio(dir.path())?;
        let long = "Whoever said that the shortest way home is the longest one never had to walk it in the rain with a suitcase in each hand. ".repeat(2);
        app.scene.lines = vec![line(1, 0.0, 5.0, &long)];
        app.transport.position = 1.0;
        for picture in [PICTURE, Rect::from_min_size(Pos2::new(100.0, 50.0), Vec2::new(480.0, 270.0))] {
            let drawn = painted(&ctx, |p| app.prompter(p, picture));
            let [(text, place)] = &drawn[..] else { panic!("one line: {drawn:?}") };
            assert!(text.ends_with(&long), "The whole caption is laid out");
            assert!(picture.contains_rect(*place) && place.width() <= picture.width() * 0.85, "{place:?} in {picture:?}");
            assert!((place.center().x - picture.center().x).abs() < 12.0, "Centred: {place:?} in {picture:?}");
        }
        Ok(())
    }

    #[test]
    fn a_screening_counts_down_from_three_by_the_clock_of_the_host() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let (mut app, ctx) = studio(dir.path())?;
        let shown = |app: &Studio| texts(&ctx, |p| app.watch_countdown(p, PICTURE));
        assert!(shown(&app).is_empty(), "No screening");
        let starts_in = |app: &mut Studio, millis: i64| {
            let at = (crate::model::timestamp_ms() as i64 + millis) as u64;
            app.watch = Some(Watch { serial: 1, playing: true, position: 0.0, rate: 1.0, at, by: "Ann".into() });
        };
        // The number and its shadow.
        for (millis, number) in [(2_900, "3"), (1_900, "2"), (900, "1"), (9_000, "3")] {
            starts_in(&mut app, millis);
            assert_eq!(shown(&app), [number, number], "{millis} ms before the start");
        }
        starts_in(&mut app, -1);
        assert!(shown(&app).is_empty(), "It runs");
        starts_in(&mut app, 1_700);
        app.watch_left = true;
        assert!(shown(&app).is_empty(), "Left");
        app.watch_left = false;
        // A guest whose clock is a second behind the host's.
        let host = Host::start(0, "Host".into(), Scene::new("Studio".into()), Store::new(dir.path().join("host"))?)?;
        app.session = Session::Joined(Box::new(GuestSession::new(Guest::join(&host.invite("127.0.0.1"), &host.code, "Ann")?)));
        app.clock_offset = 1_000;
        starts_in(&mut app, 2_900);
        assert_eq!(shown(&app), ["2", "2"]);
        Ok(())
    }

    #[test]
    fn a_new_rate_keeps_the_playhead_and_starts_nothing() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let (mut app, _ctx) = studio(dir.path())?;
        app.transport.position = 4.5;
        app.set_rate(1.5);
        assert_eq!((app.transport.rate, app.transport.position, app.transport.playing()), (1.5, 4.5, false));
        // The same rate again leaves a start being prepared alone.
        app.transport.pending = true;
        let serial = app.transport.serial;
        app.set_rate(1.5);
        assert_eq!((app.transport.pending, app.transport.serial), (true, serial));
        Ok(())
    }

    #[test]
    fn a_new_rate_while_playback_is_prepared_does_not_cancel_it() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let (mut app, _ctx) = studio(dir.path())?;
        app.play();
        assert!(app.transport.playing() && app.transport.playback.is_none(), "The mix is being prepared");
        app.set_rate(2.0);
        assert_eq!(app.transport.rate, 2.0);
        assert!(app.transport.playing(), "Play was pressed and nobody stopped it");
        Ok(())
    }
}
