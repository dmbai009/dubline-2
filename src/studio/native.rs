//! What the native window adds to the original studio: the remembered interface
//! zoom, the F1 shortcut sheet, hotkeys that leave a focused control alone, the
//! taskbar, and the video popped out into its own window.
use super::dialogs::HelpTab;
use super::*;

/// The smallest and largest interface zoom kept in the preferences.
pub(super) const ZOOM: std::ops::RangeInclusive<f32> = 0.5..=2.0;

#[derive(Default)]
pub(super) struct Native {
    /// The video and transport live in their own OS window.
    pub popped: bool,
    /// Where the video window opened: kept constant so egui never moves it afterwards.
    opened_at: Option<(Option<Pos2>, Vec2)>,
    /// The video window's last position and size, and when they last changed.
    placed: Option<(Pos2, Vec2, Instant)>,
    zoom_seen: Option<f32>,
    task_running: bool,
    icon: Option<Arc<egui::IconData>>,
}

pub(super) fn video_viewport() -> egui::ViewportId {
    egui::ViewportId::from_hash_of("dubline-video-window")
}

impl Studio {
    /// Native work of every frame, before the interface is drawn.
    pub(super) fn native_logic(&mut self, ctx: &Context, frame: &eframe::Frame) {
        self.prefs.locale.remember(ctx);
        crate::shell::attach(frame);
        self.follow_zoom(ctx);
        crate::shell::progress(self.task.as_ref().map(|task| task.progress));
        let running = self.task.is_some();
        if self.native.task_running && !running {
            // An import, export, render or storage move finished while the user looked elsewhere.
            crate::shell::flash();
        }
        self.native.task_running = running;
        if self.native.popped && let Some((position, size, changed)) = self.native.placed
            && changed.elapsed() > Duration::from_secs(1)
            && self.prefs.video_window != Some([position.x, position.y, size.x, size.y])
        {
            self.prefs.video_window = Some([position.x, position.y, size.x, size.y]);
            let _ = self.save_prefs();
        }
    }

    /// Ctrl+= / Ctrl+- / Ctrl+0 are egui's own zoom keys; the chosen size is kept in the
    /// preferences, and the Settings control changes it the other way round.
    fn follow_zoom(&mut self, ctx: &Context) {
        let current = ctx.zoom_factor();
        let wanted = self.prefs.ui_zoom.clamp(*ZOOM.start(), *ZOOM.end());
        match self.native.zoom_seen {
            None => {
                if (current - wanted).abs() > 0.001 {
                    ctx.set_zoom_factor(wanted);
                }
                self.native.zoom_seen = Some(wanted);
            }
            Some(seen) if (current - seen).abs() > 0.001 => {
                // Changed with the keyboard.
                let clamped = current.clamp(*ZOOM.start(), *ZOOM.end());
                if clamped != current {
                    ctx.set_zoom_factor(clamped);
                }
                self.prefs.ui_zoom = clamped;
                self.native.zoom_seen = Some(clamped);
                let _ = self.save_prefs();
            }
            Some(seen) if (wanted - seen).abs() > 0.001 => {
                // Changed in Settings.
                ctx.set_zoom_factor(wanted);
                self.native.zoom_seen = Some(wanted);
            }
            Some(_) => {}
        }
    }

    /// F1 opens the keyboard shortcut sheet, or closes it again.
    pub(super) fn shortcut_key(&mut self, ctx: &Context) {
        if self.launching || !ctx.input(|input| input.key_pressed(egui::Key::F1)) {
            return;
        }
        match self.window {
            Window::Help if self.dialogs.help == HelpTab::Keys => self.window = Window::None,
            Window::None | Window::Help => {
                self.dialogs.help = HelpTab::Keys;
                self.window = Window::Help;
            }
            _ => {}
        }
    }

    /// The studio hotkeys, except that Space, Enter and the arrows stay with a control
    /// reached with Tab (a focused button presses on Space and Enter).
    pub(super) fn guarded_hotkeys(&mut self, ctx: &Context) {
        let popup = egui::Popup::is_any_open(ctx);
        if ctx.memory(|memory| memory.focused()).is_none() && !popup {
            self.hotkeys(ctx);
            return;
        }
        let saved = ctx.input_mut(|input| {
            let saved = input.events.clone();
            input.events.retain(|event| {
                !matches!(
                    event,
                    egui::Event::Key {
                        key: egui::Key::Space
                            | egui::Key::Enter
                            | egui::Key::ArrowLeft
                            | egui::Key::ArrowRight
                            | egui::Key::ArrowUp
                            | egui::Key::ArrowDown
                            | egui::Key::Home
                            | egui::Key::End,
                        ..
                    }
                ) && !(popup && matches!(event, egui::Event::Key { key: egui::Key::Escape, .. }))
            });
            saved
        });
        self.hotkeys(ctx);
        ctx.input_mut(|input| input.events = saved);
    }

    /// Something worth the user's attention arrived with a room update while the window
    /// may be in the background: a chat message or someone else's take.
    pub(super) fn notice_arrivals(&self, snapshot: &Snapshot) {
        // The first snapshot of a room brings everything at once.
        if self.participants.is_empty() {
            return;
        }
        let me = self.prefs.name.as_str();
        let newest = self.messages.iter().map(|message| message.stamp).max().unwrap_or(0);
        let message = snapshot
                .chat
                .iter()
                .any(|message| message.stamp > newest && message.system.is_none() && message.author != me);
        let take = snapshot.scene.lines.iter().any(|line| {
            line.take.asset.is_some()
                && line.take.recorded_by.as_deref().is_some_and(|author| author != me)
                && self
                    .scene
                    .lines
                    .iter()
                    .find(|old| old.id == line.id)
                    .is_some_and(|old| old.take.asset != line.take.asset)
        });
        if message || take {
            crate::shell::flash();
        }
    }

    /// Pops the video out into its own window, or docks it back into the studio.
    pub(super) fn pop_video(&mut self, out: bool) {
        if self.native.popped == out {
            return;
        }
        if self.fullscreen {
            self.toggle_fullscreen();
        }
        self.native.popped = out;
        if out {
            self.expanded = false;
            self.native.opened_at = Some(match self.prefs.video_window {
                Some([x, y, width, height]) => (Some(Pos2::new(x, y)), Vec2::new(width, height)),
                None => (None, Vec2::new(960.0, 600.0)),
            });
            self.native.placed = None;
        } else {
            if let Some((position, size, _)) = self.native.placed {
                self.prefs.video_window = Some([position.x, position.y, size.x, size.y]);
            }
            let _ = self.save_prefs();
        }
    }

    /// The popped-out video: video, prompter, cues and transport in an OS window of its own.
    pub(super) fn video_window(&mut self, ctx: &Context) {
        if !self.native.popped || self.launching {
            return;
        }
        let lang = self.prefs.locale;
        let (position, size) = self.native.opened_at.unwrap_or((None, Vec2::new(960.0, 600.0)));
        let title = lang.tr("video.window");
        let mut builder = egui::ViewportBuilder::default()
            .with_title(title)
            .with_inner_size(size)
            .with_min_inner_size(Vec2::new(360.0, 260.0));
        if let Some(position) = position {
            builder = builder.with_position(position);
        }
        if self.native.icon.is_none() {
            self.native.icon = eframe::icon_data::from_png_bytes(include_bytes!("../../assets/icon-256.png")).ok().map(Arc::new);
        }
        if let Some(icon) = self.native.icon.clone() {
            builder = builder.with_icon(icon);
        }
        ctx.show_viewport_immediate(video_viewport(), builder, |ui, class| {
            let ctx = ui.ctx().clone();
            let embedded = class == egui::ViewportClass::EmbeddedWindow;
            if !embedded {
                let info = ctx.input(|input| input.viewport().clone());
                if info.close_requested() {
                    self.pop_video(false);
                    return;
                }
                if let (Some(outer), Some(inner)) = (info.outer_rect, info.inner_rect) {
                    let now = (outer.min, inner.size());
                    if self.native.placed.is_none_or(|(position, size, _)| (position, size) != now) {
                        self.native.placed = Some((now.0, now.1, Instant::now()));
                    }
                }
                if !self.workspace_moving && !ctx.egui_wants_keyboard_input() && self.window == Window::None {
                    self.shortcut_key(&ctx);
                    self.guarded_hotkeys(&ctx);
                }
            }
            let palette = self.prefs.theme.palette();
            let rect = if embedded {
                ui.allocate_space(Vec2::new(640.0, 420.0)).1
            } else {
                ui.max_rect()
            };
            ui.painter().rect_filled(rect, 0, palette.bg);
            let area = if self.fullscreen { rect } else { rect.shrink(6.0) };
            if self.fullscreen {
                let mut video = ui.new_child(egui::UiBuilder::new().max_rect(area));
                self.video(&mut video, area);
            } else {
                self.viewer(&mut panels::panel(ui, "video-window", area, Color32::BLACK));
            }
        });
    }
}
