//! Choosing what a new scene is: dubbed line by line or recorded freely on tracks. The kind
//! is chosen once, when the scene is made, and never changes afterwards.
use super::*;
use crate::model::SceneKind;

/// Where the choice of a new scene's kind was asked for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::studio) enum NewSceneFrom {
    /// "New single project" in the launcher.
    Launcher,
    /// "New scene" in the scene library.
    Library,
}

/// Two cards to choose a scene's kind, each with what it is for. Returns whether the choice
/// changed.
pub(in crate::studio) fn kind_cards(ui: &mut Ui, lang: Locale, kind: &mut SceneKind) -> bool {
    let palette = Palette::of(ui.ctx());
    let mut changed = false;
    ui.columns(2, |columns| {
        for (ui, (choice, icon, title, help)) in columns.iter_mut().zip([
            (SceneKind::Dub, "🎬", "kind.dub", "kind.dubHelp"),
            (SceneKind::Free, "🎙", "kind.free", "kind.freeHelp"),
        ]) {
            let selected = *kind == choice;
            let response = Frame::new()
                .fill(if selected { palette.accent_soft } else { palette.raised })
                .stroke(Stroke::new(if selected { 2.0 } else { 1.0 }, if selected { palette.accent } else { palette.border }))
                .corner_radius(10)
                .inner_margin(12)
                .show(ui, |ui| {
                    ui.set_min_size(Vec2::new((ui.available_width() - 2.0).max(10.0), 96.0));
                    // Not justified like the column around it.
                    ui.with_layout(Layout::top_down(Align::Min), |ui| {
                    ui.spacing_mut().item_spacing.y = 6.0;
                    ui.horizontal(|ui| {
                        ui.label(RichText::new(icon).size(18.0));
                        ui.label(RichText::new(lang.tr(title)).font(layout::bold(14.0)).color(palette.text));
                        if selected {
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                ui.label(RichText::new("✓").size(14.0).color(palette.accent_text));
                            });
                        }
                    });
                    ui.add(egui::Label::new(RichText::new(lang.tr(help)).size(12.0).color(palette.secondary)).wrap());
                    });
                })
                .response;
            let response = ui.interact(response.rect, ui.scope_id().with(("scene-kind", title)), Sense::click());
            response.widget_info(|| egui::WidgetInfo::selected(egui::Role::RadioButton, true, selected, lang.tr(title)));
            if response.hovered() {
                ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
            }
            if response.clicked() && !selected {
                *kind = choice;
                changed = true;
            }
        }
    });
    changed
}

impl Studio {
    /// Asks what kind of scene to make (`from` says what happens next).
    pub(in crate::studio) fn ask_new_scene(&mut self, from: NewSceneFrom) {
        self.dialogs.new_scene = Some((from, self.dialogs.form.kind));
    }

    /// The question of a new scene's kind, with an empty scene or a video to start from.
    pub(in crate::studio) fn new_scene_dialog(&mut self, ctx: &Context) {
        let Some((from, mut kind)) = self.dialogs.new_scene else { return };
        let lang = self.prefs.locale;
        let palette = self.prefs.theme.palette();
        let width = 560.0_f32.min(ctx.content_rect().width() * 0.92);
        let mut result: Option<Option<bool>> = None;
        let modal = egui::Modal::new(egui::Id::unique("new-scene-kind"))
            .backdrop_color(Color32::from_black_alpha(160))
            .frame(Frame::new().fill(palette.panel).stroke(Stroke::new(1.0, palette.border)).corner_radius(14).inner_margin(22))
            .show(ctx, |ui| {
                ui.set_width(width - 44.0);
                ui.spacing_mut().item_spacing.y = 12.0;
                ui.label(RichText::new(lang.tr("kind.title")).font(layout::bold(17.0)).color(palette.text));
                kind_cards(ui, lang, &mut kind);
                // Dubbing is done over a video: a Dub scene always starts from one.
                let dub = kind == SceneKind::Dub;
                ui.label(RichText::new(lang.tr(if dub { "kind.dubNeedsVideo" } else { "kind.fixed" })).size(11.0).color(palette.muted));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.spacing_mut().item_spacing.x = 8.0;
                    if !dub && ui.add(super::super::widgets::CssButton::new(super::super::widgets::Kind::Play, lang.tr("kind.empty"))).clicked() {
                        result = Some(Some(false));
                    }
                    let video = if dub { super::super::widgets::Kind::Play } else { super::super::widgets::Kind::Outline };
                    if ui.add(super::super::widgets::CssButton::new(video, lang.tr("kind.fromVideo"))).clicked() {
                        result = Some(Some(true));
                    }
                    if ui.add(super::super::widgets::CssButton::new(super::super::widgets::Kind::Outline, lang.tr("dialog.cancel"))).clicked() {
                        result = Some(None);
                    }
                });
            });
        if modal.should_close() && result.is_none() {
            result = Some(None);
        }
        self.dialogs.form.kind = kind;
        match result {
            None => self.dialogs.new_scene = Some((from, kind)),
            Some(None) => self.dialogs.new_scene = None,
            Some(Some(video)) => {
                self.dialogs.new_scene = None;
                self.start_new_scene(from, kind, video);
            }
        }
    }

    /// Makes an empty Free scene, or opens Files to make one from a video (a Dub scene always
    /// starts from a video).
    pub(in crate::studio) fn start_new_scene(&mut self, from: NewSceneFrom, kind: SceneKind, video: bool) {
        self.dialogs.form.kind = kind;
        if video || kind == SceneKind::Dub {
            self.launching = false;
            self.dialogs.files = FilesTab::Video;
            self.window = Window::Files;
            return;
        }
        match self.new_scene(kind) {
            Ok(()) => {
                self.launching = false;
                if from == NewSceneFrom::Library {
                    self.window = Window::None;
                }
                self.status("status.sceneLoaded");
            }
            Err(error) => {
                if from == NewSceneFrom::Launcher {
                    self.launch.error = format!("{error:#}");
                } else {
                    self.failure(error);
                }
            }
        }
    }
}
