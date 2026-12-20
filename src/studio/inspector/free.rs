//! The inspector of a Free scene: the selected clip (or clips), else the track in focus.
use super::*;
use crate::free::{self, FreeOp, MAX_GAIN, MIN_CLIP};
use crate::model::FreeTrack;
use super::super::timeline::free::{decibels, pan_text, trim_limits};

/// What the Free inspector asks for, carried out after drawing.
enum Ask {
    Edit(FreeOp),
    Audition(String),
    Seek(f64),
    Split(String),
    Delete(bool),
    Effects(String),
    Record(String),
    Rename(String),
    Trash(String),
    /// The track in focus.
    Focus(String),
    /// Select these clips.
    Select(Vec<String>),
}

/// Gain in decibels for the gain slider (silence at its bottom end).
fn gain_db(gain: f32) -> f64 {
    if gain <= 0.0001 { -40.0 } else { f64::from(20.0 * gain.log10()).clamp(-40.0, 12.0) }
}

fn db_gain(db: f64) -> f32 {
    if db <= -39.95 { 0.0 } else { (10f64.powf(db / 20.0) as f32).min(MAX_GAIN) }
}

impl Studio {
    pub(super) fn free_inspector(&mut self, ui: &mut Ui) {
        let mut asks = Vec::new();
        let clips = self.selected_clips();
        let outer = ui.available_width();
        egui::ScrollArea::vertical().id_salt("free-inspector").auto_shrink([false; 2]).show(ui, |ui| {
            ui.set_max_width(outer - 6.0);
            ui.spacing_mut().item_spacing = Vec2::new(8.0, 8.0);
            match clips.as_slice() {
                [] => match self.free_view.track.clone().and_then(|id| free::track(&self.scene, &id).cloned()) {
                    Some(track) => self.track_inspector(ui, &track, &mut asks),
                    None => self.free_empty(ui),
                },
                [clip] => self.clip_inspector(ui, clip, &mut asks),
                _ => self.clips_inspector(ui, &clips, &mut asks),
            }
        });
        for ask in asks {
            match ask {
                Ask::Edit(op) => {
                    self.free_edit(op);
                }
                Ask::Audition(id) => self.audition_clip(&id),
                Ask::Seek(time) => self.seek(time),
                Ask::Split(id) => self.free_split(self.transport.position, Some(vec![id])),
                Ask::Delete(ripple) => self.free_delete(ripple),
                Ask::Effects(track) => self.open_effects(FxScope::Track(track)),
                Ask::Record(track) => {
                    self.free_view.track = Some(track.clone());
                    self.start_free_recording(Some(track));
                }
                Ask::Rename(track) => {
                    let Some(row) = free::track(&self.scene, &track) else { continue };
                    let mut prompt = prompt::Prompt::confirm(self.prefs.locale.tf("char.renameTrack", &[("name", &row.name)]), prompt::PromptAction::RenameFreeTrack(track));
                    prompt.text = Some(row.name.clone());
                    self.ask(prompt);
                }
                Ask::Trash(track) => {
                    let Some(row) = free::track(&self.scene, &track) else { continue };
                    let clips = free::clips_on(&self.scene, &track).count();
                    let mut prompt = prompt::Prompt::confirm(self.prefs.locale.tf("free.trashConfirm", &[("name", &row.name), ("n", &clips)]), prompt::PromptAction::TrashFreeTrack(track));
                    prompt.danger = true;
                    prompt.confirm_key = "free.deleteTrack";
                    self.ask(prompt);
                }
                Ask::Focus(track) => self.free_view.track = Some(track),
                Ask::Select(ids) => self.free_view.clips = ids.into_iter().collect(),
            }
        }
    }

    /// The head of the Free inspector: a title, a detail and a chip on the right.
    fn free_head(&self, ui: &mut Ui, title: &str, detail: &str, chip: Option<(String, Color32, Color32)>) {
        let palette = self.prefs.theme.palette();
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 6.0;
            let chip_width = chip.as_ref().map_or(0.0, |(text, ..)| text.chars().count() as f32 * 7.0 + 26.0);
            ui.allocate_ui_with_layout(Vec2::new((ui.available_width() - chip_width).max(40.0), 22.0), Layout::left_to_right(Align::Center), |ui| {
                ui.add(egui::Label::new(RichText::new(title).font(bold(14.0)).color(palette.text)).truncate());
                ui.add(egui::Label::new(RichText::new(detail).font(semibold(12.0)).color(palette.muted)).truncate());
            });
            if let Some((text, fill, color)) = chip {
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    egui::Frame::new()
                        .fill(fill)
                        .corner_radius(99)
                        .inner_margin(egui::Margin::symmetric(9, 3))
                        .show(ui, |ui| ui.label(RichText::new(text).font(bold(11.0)).color(color)));
                });
            }
        });
        let rect = ui.cursor();
        ui.painter().hline(rect.x_range(), rect.top() - 1.0, Stroke::new(1.0, palette.border));
        ui.add_space(1.0);
    }

    /// Nothing selected and no track in focus: what Free Mode is and its main keys.
    fn free_empty(&mut self, ui: &mut Ui) {
        let lang = self.prefs.locale;
        let palette = self.prefs.theme.palette();
        let space = lang.tr("keys.space");
        let keys: [(&[&str], &str); 6] = [
            (&[space], "keys.playPause"),
            (&["R"], "free.keys.record"),
            (&["S"], "free.keys.split"),
            (&["Ctrl+C / V"], "free.keys.copyPaste"),
            (&["Delete"], "free.keys.delete"),
            (&[lang.tr("free.keys.wheel")], "free.keys.gain"),
        ];
        ui.add_space(((ui.available_height() - 250.0) / 2.0).max(0.0));
        ui.vertical_centered(|ui| {
            ui.spacing_mut().item_spacing.y = 8.0;
            ui.label(RichText::new(format!("🎙 {}", lang.tr("free.mode"))).font(bold(14.0)).color(palette.text));
            ui.add(egui::Label::new(RichText::new(lang.tr("free.inspectorEmpty")).size(13.0).color(palette.secondary)).wrap());
            ui.add_space(4.0);
        });
        let width = ui.available_width().min(340.0);
        let left = (ui.available_width() - width) / 2.0;
        ui.horizontal(|ui| {
            ui.add_space(left);
            ui.set_max_width(width);
            egui::Grid::new("free-empty-keys").num_columns(2).spacing([10.0, 6.0]).show(ui, |ui| {
                for (combo, action) in keys {
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 4.0;
                        for key in combo {
                            keycap(ui, key);
                        }
                    });
                    ui.add(egui::Label::new(RichText::new(lang.tr(action)).size(12.0).color(palette.secondary)).truncate());
                    ui.end_row();
                }
            });
        });
        ui.add_space(6.0);
        ui.vertical_centered(|ui| {
            if ui.add(CssButton::new(Kind::Outline, format!("⌨  {}", lang.tr("keys.open"))).padding(10.0, 5.0).size(11.0)).clicked() {
                self.dialogs.help = super::dialogs::HelpTab::Keys;
                self.window = Window::Help;
            }
        });
    }

    /// Who a clip belongs to, as the head chip shows it.
    fn owner_chip(&self, owner: &str) -> (String, Color32, Color32) {
        let lang = self.prefs.locale;
        let palette = self.prefs.theme.palette();
        if self.local() || owner == self.prefs.name {
            (lang.tr("chip.you").to_owned(), palette.success_soft, rgb_hex(0x6ee7b7))
        } else {
            (lang.tf("chip.other", &[("owner", &owner)]), palette.warning_soft, palette.warning_text)
        }
    }

    /// Why the controls below are off, in a warning box.
    fn refusal_note(&self, ui: &mut Ui, why: &str) {
        let palette = self.prefs.theme.palette();
        egui::Frame::new()
            .fill(rgba(0xeab308, 0.12))
            .stroke(Stroke::new(1.0, rgba(0xeab308, 0.4)))
            .corner_radius(6)
            .inner_margin(egui::Margin::symmetric(10, 7))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.add(egui::Label::new(RichText::new(format!("🔒 {}", self.prefs.locale.tr(why))).size(11.0).color(palette.warning_text)).wrap());
            });
    }

}

/// One labelled row: name, a control filling the middle, and a value on the right.
fn free_row(palette: &Palette, ui: &mut Ui, label: &str, value: &str, control: impl FnOnce(&mut Ui, f32)) {
    {
        ui.horizontal(|ui| {
            label_in(ui, [MIX_LABEL, 18.0], egui::Label::new(RichText::new(label).size(12.0).color(palette.text)).truncate());
            let width = (ui.available_width() - MIX_VALUE - 8.0).max(40.0);
            control(ui, width);
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.label(RichText::new(value).size(11.0).color(palette.text));
            });
        });
    }
}

impl Studio {
    fn clip_inspector(&mut self, ui: &mut Ui, clip: &Clip, asks: &mut Vec<Ask>) {
        let lang = self.prefs.locale;
        let palette = self.prefs.theme.palette();
        let track = free::track(&self.scene, &clip.track).cloned();
        let track_name = track.as_ref().map(|track| track.name.clone()).unwrap_or_default();
        self.free_head(ui, lang.tr("free.clip"), &track_name, Some(self.owner_chip(&clip.recorded_by)));
        let mut meta = format!("{} – {} · {:.2} s", super::super::timeline::clock_text(clip.start), super::super::timeline::clock_text(clip.end()), clip.length());
        if !self.local() {
            meta += &format!(" · {}", lang.tf("recordedBy", &[("owner", &clip.recorded_by)]));
        }
        if clip.created > 0 {
            meta += &format!(" · {}", super::super::local_date(clip.created));
        }
        ui.add_space(-4.0);
        ui.label(RichText::new(meta).size(10.0).color(palette.muted));
        let refusal = self.clip_refusal(clip);
        let editable = refusal.is_none();
        let audible = free::can_hear(&self.scene, clip, &self.prefs.name, self.local());
        // Listening and the quick actions.
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing.x = 6.0;
            if ui.add_enabled(audible && self.recording.is_none(), CssButton::new(Kind::Play, format!("▶ {}", lang.tr("free.audition"))).hint("Enter")).clicked() {
                asks.push(Ask::Audition(clip.id.clone()));
            }
            if ui.add_enabled(self.can_transport(), CssButton::new(Kind::Outline, lang.tr("free.toStart"))).clicked() {
                asks.push(Ask::Seek(clip.start));
            }
            let at = self.transport.position;
            let inside = at > clip.start + MIN_CLIP && at < clip.end() - MIN_CLIP;
            if ui.add_enabled(editable && inside, CssButton::new(Kind::Outline, lang.tr("free.splitPlayhead")).hint("S")).clicked() {
                asks.push(Ask::Split(clip.id.clone()));
            }
        });
        if !audible {
            ui.label(RichText::new(format!("🙈 {}", lang.tr("blind.hidden"))).size(11.0).color(palette.muted));
        }
        if let Some(why) = refusal {
            self.refusal_note(ui, why);
        }
        let others: Vec<(f64, f64)> = free::clips_on(&self.scene, &clip.track).filter(|other| other.id != clip.id).map(|other| (other.start, other.end())).collect();
        // Place and the part of the recording that plays.
        let (open, _) = self.section_header(ui, "free-place", lang.tr("free.place"), None);
        if open {
            ui.add_enabled_ui(editable, |ui| {
                let mut start = clip.start;
                let mut length = clip.length();
                let (low_start, _) = trim_limits(clip, &others, false);
                let (_, high_end) = trim_limits(clip, &others, true);
                let mut changed = None;
                egui::Grid::new(("free-place-grid", &clip.id)).num_columns(2).spacing([10.0, 6.0]).show(ui, |ui| {
                    ui.label(RichText::new(lang.tr("free.start")).size(12.0).color(palette.text));
                    let response = ui.add(egui::DragValue::new(&mut start).speed(0.01).range(0.0..=crate::model::MAX_DURATION).max_decimals(3).suffix(" s"));
                    if (response.drag_stopped() || response.lost_focus()) && (start - clip.start).abs() > 1e-6 {
                        changed = Some(FreeOp::MoveClips(vec![free::ClipMove { clip: clip.id.clone(), track: clip.track.clone(), start }]));
                    }
                    ui.end_row();
                    ui.label(RichText::new(lang.tr("free.length")).size(12.0).color(palette.text));
                    let response = ui.add(egui::DragValue::new(&mut length).speed(0.01).range(MIN_CLIP..=(high_end - clip.start).max(MIN_CLIP)).max_decimals(3).suffix(" s"));
                    if (response.drag_stopped() || response.lost_focus()) && (length - clip.length()).abs() > 1e-6 {
                        changed = Some(FreeOp::TrimClip { clip: clip.id.clone(), start: clip.start, end: clip.start + length });
                    }
                    ui.end_row();
                    // Trimming the start keeps the end where it is.
                    let mut source_in = clip.source_in;
                    ui.label(RichText::new(lang.tr("free.trimIn")).size(12.0).color(palette.text));
                    let lowest = (clip.source_in - (clip.start - low_start)).max(0.0);
                    let response = ui.add(egui::DragValue::new(&mut source_in).speed(0.01).range(lowest..=(clip.source_out - MIN_CLIP).max(lowest)).max_decimals(3).suffix(" s"));
                    if (response.drag_stopped() || response.lost_focus()) && (source_in - clip.source_in).abs() > 1e-6 {
                        changed = Some(FreeOp::TrimClip { clip: clip.id.clone(), start: clip.start + (source_in - clip.source_in), end: clip.end() });
                    }
                    ui.end_row();
                    let mut source_out = clip.source_out;
                    ui.label(RichText::new(lang.tr("free.trimOut")).size(12.0).color(palette.text));
                    let highest = clip.source_out + (high_end - clip.end());
                    let response = ui.add(egui::DragValue::new(&mut source_out).speed(0.01).range((clip.source_in + MIN_CLIP)..=highest.max(clip.source_in + MIN_CLIP)).max_decimals(3).suffix(" s"));
                    if (response.drag_stopped() || response.lost_focus()) && (source_out - clip.source_out).abs() > 1e-6 {
                        changed = Some(FreeOp::TrimClip { clip: clip.id.clone(), start: clip.start, end: clip.end() + (source_out - clip.source_out) });
                    }
                    ui.end_row();
                });
                ui.label(RichText::new(lang.tf("free.recordingLength", &[("seconds", &format!("{:.2}", clip.duration))])).size(10.0).color(palette.muted));
                if let Some(op) = changed {
                    asks.push(Ask::Edit(op));
                }
            });
        }
        // Gain and fades.
        let (open, _) = self.section_header(ui, "free-level", lang.tr("free.level"), None);
        if open {
            ui.add_enabled_ui(editable, |ui| {
                let shown = self.free_view.gain_draft.as_ref().filter(|(ids, _)| *ids == [clip.id.clone()]).map_or(clip.gain, |(_, gain)| *gain);
                let mut db = gain_db(shown);
                free_row(&palette, ui, lang.tr("free.gain"), "", |ui, width| {
                    ui.spacing_mut().slider_width = (width - 70.0).max(40.0);
                    let response = widgets::slider(ui, &mut db, -40.0..=12.0, 1, " dB");
                    if response.changed() {
                        self.free_view.gain_draft = Some((vec![clip.id.clone()], db_gain(db)));
                    }
                    let done = response.drag_stopped() || response.changed() && !response.dragged() && !response.has_focus() || response.lost_focus();
                    if done && let Some((ids, gain)) = self.free_view.gain_draft.take() {
                        asks.push(Ask::Edit(FreeOp::ClipGain { clips: ids, gain }));
                    }
                });
                let mut fade_in = clip.fade_in;
                let mut fade_out = clip.fade_out;
                let mut fades = None;
                egui::Grid::new(("free-fades", &clip.id)).num_columns(2).spacing([10.0, 6.0]).show(ui, |ui| {
                    for (out, label) in [(false, "free.fadeIn"), (true, "free.fadeOut")] {
                        ui.label(RichText::new(lang.tr(label)).size(12.0).color(palette.text));
                        let (value, other) = if out { (&mut fade_out, clip.fade_in) } else { (&mut fade_in, clip.fade_out) };
                        let response = ui.add(egui::DragValue::new(value).speed(0.01).range(0.0..=(clip.length() - other).max(0.0)).max_decimals(3).suffix(" s"));
                        if response.drag_stopped() || response.lost_focus() {
                            fades = Some(());
                        }
                        ui.end_row();
                    }
                });
                if fades.is_some() && ((fade_in - clip.fade_in).abs() > 1e-6 || (fade_out - clip.fade_out).abs() > 1e-6) {
                    asks.push(Ask::Edit(FreeOp::ClipFades { clip: clip.id.clone(), fade_in, fade_out }));
                }
                self.envelope_preview(ui, clip, shown);
            });
        }
        // Where the sound comes from.
        let (open, _) = self.section_header(ui, "free-source", lang.tr("free.source"), None);
        if open {
            let file = clip.asset.rsplit('/').next().unwrap_or(&clip.asset);
            ui.label(RichText::new(format!("{} · {:.2} s", file, clip.duration)).size(11.0).color(palette.secondary));
            if let Some(quality) = &clip.quality
                && !quality.warnings.is_empty()
            {
                let text: Vec<&str> = quality.warnings.iter().map(|warning| lang.tr_or(warning)).collect();
                ui.label(RichText::new(format!("⚠ {}", text.join(", "))).size(11.0).color(palette.warning_text));
            }
            let noise = self.scene.noise_reduction.actors.get(&clip.recorded_by).cloned().unwrap_or_default();
            let text = if noise.enabled && noise.strength > 0.0 {
                lang.tf("free.noiseOn", &[("name", &clip.recorded_by), ("pct", &((noise.strength * 100.0).round() as i32))])
            } else {
                lang.tf("free.noiseOff", &[("name", &clip.recorded_by)])
            };
            ui.label(RichText::new(text).size(11.0).color(palette.muted));
            if let Some(track) = &track {
                let (_, effects) = free::track_voice(&self.scene, track);
                ui.horizontal(|ui| {
                    ui.label(RichText::new(chain_label(lang, &effects)).size(11.0).color(palette.secondary));
                    if ui.add(CssButton::new(Kind::Outline, lang.tr("free.trackEffects")).padding(7.0, 3.0).size(10.0)).clicked() {
                        asks.push(Ask::Effects(track.id.clone()));
                    }
                });
            }
        }
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 6.0;
            if ui.add_enabled(editable, CssButton::new(Kind::Delete, lang.tr("free.delete")).hint("Delete")).clicked() {
                asks.push(Ask::Delete(false));
            }
            if ui.add_enabled(editable, CssButton::new(Kind::Outline, lang.tr("free.ripple")).hint(format!("Shift+Delete\n{}", lang.tr("free.rippleHint")))).clicked() {
                asks.push(Ask::Delete(true));
            }
        });
    }

    /// The level of a clip over its length: fades and gain as one curve.
    fn envelope_preview(&self, ui: &mut Ui, clip: &Clip, gain: f32) {
        let palette = self.prefs.theme.palette();
        let (rect, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 46.0), Sense::hover());
        ui.painter().rect(rect, 6, palette.control, Stroke::new(1.0, palette.border), egui::StrokeKind::Inside);
        let inner = rect.shrink2(Vec2::new(6.0, 5.0));
        let length = clip.length().max(MIN_CLIP);
        let height = |level: f64| inner.bottom() - (level as f32 * (gain / MAX_GAIN).sqrt()).min(1.0) * inner.height();
        let points: Vec<Pos2> = (0..=80)
            .map(|step| {
                let t = length * f64::from(step) / 80.0;
                Pos2::new(inner.left() + inner.width() * step as f32 / 80.0, height(free::envelope(t, length, clip.fade_in, clip.fade_out)))
            })
            .collect();
        let mut fill = points.clone();
        fill.push(inner.right_bottom());
        fill.push(inner.left_bottom());
        let mut mesh = egui::epaint::Mesh::default();
        for pair in points.windows(2) {
            let base = mesh.vertices.len() as u32;
            for point in [pair[0], pair[1], Pos2::new(pair[1].x, inner.bottom()), Pos2::new(pair[0].x, inner.bottom())] {
                mesh.colored_vertex(point, palette.success.gamma_multiply(0.18));
            }
            mesh.add_triangle(base, base + 1, base + 2);
            mesh.add_triangle(base, base + 2, base + 3);
        }
        ui.painter().add(egui::Shape::mesh(mesh));
        ui.painter().add(egui::Shape::line(points, Stroke::new(1.5, palette.success)));
        let unity = height(1.0);
        ui.painter().add(egui::Shape::dashed_line(&[Pos2::new(inner.left(), unity), Pos2::new(inner.right(), unity)], Stroke::new(1.0, palette.border_strong), 3.0, 3.0));
    }

    fn clips_inspector(&mut self, ui: &mut Ui, clips: &[Clip], asks: &mut Vec<Ask>) {
        let lang = self.prefs.locale;
        let palette = self.prefs.theme.palette();
        ui.label(RichText::new(lang.tf("free.clipsTitle", &[("n", &clips.len())])).font(bold(14.0)).color(palette.text));
        let rect = ui.cursor();
        ui.painter().hline(rect.x_range(), rect.top() - 1.0, Stroke::new(1.0, palette.border));
        egui::Frame::new()
            .fill(palette.raised)
            .stroke(Stroke::new(1.0, palette.border))
            .corner_radius(6)
            .inner_margin(egui::Margin::symmetric(10, 7))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.spacing_mut().item_spacing.y = 4.0;
                for clip in clips.iter().take(6) {
                    let track = free::track(&self.scene, &clip.track).map(|track| track.name.as_str()).unwrap_or_default();
                    let text = format!("{track} · {} · {:.1} s · {}", super::super::timeline::clock_text(clip.start), clip.length(), clip.recorded_by);
                    ui.add(egui::Label::new(RichText::new(text).size(11.0).color(palette.secondary)).truncate());
                }
                if clips.len() > 6 {
                    ui.label(RichText::new(lang.tf("multi.more", &[("n", &(clips.len() - 6))])).size(11.0).color(palette.muted));
                }
            });
        let refusal = clips.iter().find_map(|clip| self.clip_refusal(clip));
        if let Some(why) = refusal {
            self.refusal_note(ui, why);
        }
        let editable = refusal.is_none();
        ui.add_enabled_ui(editable, |ui| {
            let ids: Vec<String> = clips.iter().map(|clip| clip.id.clone()).collect();
            let common = clips.iter().all(|clip| (clip.gain - clips[0].gain).abs() < 1e-4).then_some(clips[0].gain);
            let shown = self.free_view.gain_draft.as_ref().filter(|(draft, _)| *draft == ids).map(|(_, gain)| *gain).or(common).unwrap_or(1.0);
            let mut db = gain_db(shown);
            let value = if common.is_some() || self.free_view.gain_draft.is_some() { decibels(shown) } else { lang.tr("free.mixed").to_owned() };
            free_row(&palette, ui, lang.tr("free.gain"), if common.is_some() || self.free_view.gain_draft.is_some() { "" } else { &value }, |ui, width| {
                ui.spacing_mut().slider_width = (width - 70.0).max(40.0);
                let response = widgets::slider(ui, &mut db, -40.0..=12.0, 1, " dB");
                if response.changed() {
                    self.free_view.gain_draft = Some((ids.clone(), db_gain(db)));
                }
                let done = response.drag_stopped() || response.changed() && !response.dragged() && !response.has_focus() || response.lost_focus();
                if done && let Some((ids, gain)) = self.free_view.gain_draft.take() {
                    asks.push(Ask::Edit(FreeOp::ClipGain { clips: ids, gain }));
                }
            });
            // Move to another track, keeping times.
            let order: Vec<FreeTrack> = free::live_tracks(&self.scene).filter(|track| free::can_place_on(track, &self.prefs.name, self.can_moderate())).cloned().collect();
            if !order.is_empty() {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 6.0;
                    let names: Vec<String> = order.iter().map(|track| track.name.clone()).collect();
                    let key = egui::Id::unique("free-move-target");
                    let mut chosen = ui.data(|data| data.get_temp::<usize>(key)).unwrap_or(0).min(names.len() - 1);
                    ui.label(RichText::new(lang.tr("free.moveTo")).size(12.0).color(palette.text));
                    if let Some(index) = select(ui, "free-move-track", lang.tr("free.moveTo"), chosen, &names, Some((ui.available_width() - 90.0).max(80.0))) {
                        chosen = index;
                        ui.data_mut(|data| data.insert_temp(key, index));
                    }
                    if ui.add(CssButton::new(Kind::Outline, lang.tr("char.apply"))).clicked() {
                        let track = order[chosen].id.clone();
                        let moves = clips.iter().map(|clip| free::ClipMove { clip: clip.id.clone(), track: track.clone(), start: clip.start }).collect();
                        asks.push(Ask::Edit(FreeOp::MoveClips(moves)));
                    }
                });
            }
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                if ui.add(CssButton::new(Kind::Delete, lang.tr("free.delete")).hint("Delete")).clicked() {
                    asks.push(Ask::Delete(false));
                }
                if ui.add(CssButton::new(Kind::Outline, lang.tr("free.ripple")).hint(format!("Shift+Delete\n{}", lang.tr("free.rippleHint")))).clicked() {
                    asks.push(Ask::Delete(true));
                }
            });
        });
        if ui.add(CssButton::new(Kind::Outline, lang.tr("multi.clear"))).clicked() {
            asks.push(Ask::Select(Vec::new()));
        }
    }

    fn track_inspector(&mut self, ui: &mut Ui, track: &FreeTrack, asks: &mut Vec<Ask>) {
        let lang = self.prefs.locale;
        let palette = self.prefs.theme.palette();
        let me = self.prefs.name.clone();
        let recorder = self.track_recorder(&track.id);
        let chip = match (&recorder, track.claimed_by.as_deref()) {
            (Some(name), _) => Some((format!("🔴 {}", if *name == me { lang.tr("you") } else { name.as_str() }), rgba(0xef4444, 0.2), rgb_hex(0xfca5a5))),
            _ if self.local() => None,
            (None, None) => Some((lang.tr("chip.free").to_owned(), palette.control, palette.secondary)),
            (None, Some(holder)) if holder == me => Some((lang.tr("chip.you").to_owned(), palette.success_soft, rgb_hex(0x6ee7b7))),
            (None, Some(holder)) => Some((lang.tf("chip.other", &[("owner", &holder)]), palette.warning_soft, palette.warning_text)),
        };
        let count = free::clips_on(&self.scene, &track.id).count();
        self.free_head(ui, &track.name, &lang.tf("free.trackClips", &[("n", &count)]), chip);
        let can = free::can_edit_track(track, &me, self.can_moderate()) && self.recording.is_none();
        if !can && self.recording.is_none() {
            self.refusal_note(ui, if track.claimed_by.is_some() { "free.trackHeld" } else { "free.takeTrackFirst" });
        }
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing.x = 6.0;
            let mine = self.recording.as_ref().and_then(|recording| recording.free.as_deref()) == Some(track.id.as_str());
            let holder_ok = track.claimed_by.as_deref().is_none_or(|holder| holder == me);
            if self.transport.arming.is_some() {
                if ui.add(CssButton::new(Kind::Outline, lang.tr("dialog.cancel"))).clicked() {
                    self.stop_recording();
                }
            } else if mine {
                if ui.add(CssButton::new(Kind::Delete, format!("■ {}", lang.tr("inspector.stopRecording")))).clicked() {
                    self.stop_recording();
                }
            } else if ui
                .add_enabled(self.recording.is_none() && holder_ok && recorder.is_none(), CssButton::new(Kind::Record, format!("● {}", lang.tr("free.recordHere"))).hint("R"))
                .clicked()
            {
                asks.push(Ask::Record(track.id.clone()));
            }
            if !self.local() {
                match track.claimed_by.as_deref() {
                    None => {
                        if ui.add(CssButton::new(Kind::Claim, lang.tr("free.takeHint"))).clicked() {
                            asks.push(Ask::Edit(FreeOp::ClaimTrack { track: track.id.clone(), release: false }));
                        }
                    }
                    Some(holder) if holder == me || self.can_moderate() => {
                        if ui.add_enabled(recorder.is_none(), CssButton::new(Kind::Outline, lang.tf("free.releaseNamed", &[("name", &holder)]))).clicked() {
                            asks.push(Ask::Edit(FreeOp::ClaimTrack { track: track.id.clone(), release: true }));
                        }
                    }
                    Some(_) => {}
                }
            }
            if ui.add_enabled(can, CssButton::new(Kind::Outline, lang.tr("free.rename"))).clicked() {
                asks.push(Ask::Rename(track.id.clone()));
            }
        });
        // Mix.
        let (open, _) = self.section_header(ui, "free-track-mix", lang.tr("free.mix"), None);
        if open {
            ui.add_enabled_ui(can, |ui| {
                let draft = self.free_view.mix_draft.clone().filter(|(id, ..)| *id == track.id);
                let (volume, pan) = draft.as_ref().map_or((track.volume, track.pan), |(_, volume, pan)| (*volume, *pan));
                let mut commit = false;
                for field in 0..2 {
                    let (label, value, span, reset) = if field == 0 {
                        (lang.tr("free.volume"), f64::from(volume), 0.0..=f64::from(free::MAX_TRACK_VOLUME), 1.0)
                    } else {
                        (lang.tr("free.pan"), f64::from(pan), -1.0..=1.0, 0.0)
                    };
                    let text = if field == 0 { format!("{}% · {}", (value * 100.0).round(), decibels(value as f32)) } else { pan_text(value as f32) };
                    free_row(&palette, ui, label, &text, |ui, width| {
                        let mut next = value;
                        let response = range(ui, &mut next, span, width, label);
                        if response.double_clicked() {
                            next = reset;
                        }
                        if response.changed() || response.double_clicked() {
                            let rounded = ((next * 100.0).round() / 100.0) as f32;
                            self.free_view.mix_draft = Some(if field == 0 { (track.id.clone(), rounded, pan) } else { (track.id.clone(), volume, rounded) });
                        }
                        commit |= response.drag_stopped() || response.clicked() || response.double_clicked();
                    });
                }
                if commit && let Some((_, volume, pan)) = self.free_view.mix_draft.take() {
                    asks.push(Ask::Edit(FreeOp::TrackMix { track: track.id.clone(), volume, pan, muted: track.muted, solo: track.solo }));
                }
                ui.horizontal(|ui| {
                    let mut muted = track.muted;
                    if widgets::toggle(ui, &mut muted, lang.tr("free.mute"), true).changed() {
                        asks.push(Ask::Edit(FreeOp::TrackMix { track: track.id.clone(), volume: track.volume, pan: track.pan, muted, solo: track.solo }));
                    }
                    let mut solo = track.solo;
                    if widgets::toggle(ui, &mut solo, lang.tr("free.solo"), true).changed() {
                        asks.push(Ask::Edit(FreeOp::TrackMix { track: track.id.clone(), volume: track.volume, pan: track.pan, muted: track.muted, solo }));
                    }
                });
            });
        }
        // Voice.
        let (open, _) = self.section_header(ui, "free-track-voice", lang.tr("voice"), None);
        if open {
            let (pitch, effects) = free::track_voice(&self.scene, track);
            let linked = self.scene.voice_presets.get(track.voice.voice_preset_id.as_deref().unwrap_or_default()).map(|preset| preset.name.clone());
            if let Some(name) = linked {
                ui.label(RichText::new(format!("🔗 {name}")).size(11.0).color(palette.accent_text));
            }
            let mut text = chain_label(lang, &effects);
            if pitch != 0.0 {
                text = format!("{} {} · {text}", lang.tr("pitch").trim_end_matches(':'), signed(f64::from(pitch), 0));
            }
            ui.add(egui::Label::new(RichText::new(text).size(12.0).color(palette.secondary)).wrap());
            if ui.add_enabled(can, CssButton::new(Kind::Outline, lang.tr("free.trackEffects"))).clicked() {
                asks.push(Ask::Effects(track.id.clone()));
            }
        }
        // Noise reduction of the people heard on this track.
        let recorders: BTreeSet<String> = free::clips_on(&self.scene, &track.id).map(|clip| clip.recorded_by.clone()).collect();
        if !recorders.is_empty() {
            let (open, _) = self.section_header(ui, "free-track-noise", lang.tr("free.noise"), None);
            if open {
                for name in recorders {
                    let noise = self.scene.noise_reduction.actors.get(&name).cloned().unwrap_or_default();
                    let text = if noise.enabled && noise.strength > 0.0 {
                        lang.tf("free.noiseOn", &[("name", &name), ("pct", &((noise.strength * 100.0).round() as i32))])
                    } else {
                        lang.tf("free.noiseOff", &[("name", &name)])
                    };
                    ui.label(RichText::new(text).size(11.0).color(palette.secondary));
                }
                ui.label(RichText::new(lang.tr("free.noiseHint")).size(10.0).color(palette.muted));
            }
        }
        ui.add_space(4.0);
        let all_own = free::clips_on(&self.scene, &track.id).all(|clip| clip.recorded_by == me);
        let deletable = self.recording.is_none() && (self.can_moderate() || track.claimed_by.as_deref() == Some(me.as_str()) && all_own);
        ui.horizontal(|ui| {
            if ui.add_enabled(count > 0, CssButton::new(Kind::Outline, lang.tr("free.selectTrack"))).clicked() {
                asks.push(Ask::Select(free::clips_on(&self.scene, &track.id).map(|clip| clip.id.clone()).collect()));
                asks.push(Ask::Focus(track.id.clone()));
            }
            if ui.add_enabled(deletable, CssButton::new(Kind::Delete, lang.tr("free.deleteTrack"))).clicked() {
                asks.push(Ask::Trash(track.id.clone()));
            }
        });
    }
}
