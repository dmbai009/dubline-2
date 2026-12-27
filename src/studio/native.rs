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
        if self.launching
            || self.workspace_moving
            || !ctx.input(|input| input.key_pressed(egui::Key::F1))
            || egui::Popup::is_any_open(ctx)
            || self.prompt.is_some()
            || self.setup.wizard.is_some()
            || self.removed
            || self.dialogs.new_scene.is_some()
            || self.consent.is_some()
        {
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
    /// reached with Tab (a focused button presses on Space and Enter). An open list keeps all
    /// keys: letters find its options.
    pub(super) fn guarded_hotkeys(&mut self, ctx: &Context) {
        if egui::Popup::is_any_open(ctx) {
            return;
        }
        if ctx.memory(|memory| memory.focused()).is_none() {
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
                )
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
                if !self.workspace_moving && !ctx.text_edit_focused() && !self.dialog_open() {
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
                self.viewer(&mut video);
            } else {
                self.viewer(&mut panels::panel(ui, "video-window", area, Color32::BLACK));
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn studio(dir: &Path) -> Result<(Studio, Context)> {
        fs::write(dir.join("settings.json"), r#"{"check_updates":false,"name":"Ann"}"#)?;
        let ctx = Context::default();
        let mut app = Studio::new_at(ctx.clone(), "test".into(), None, dir.to_path_buf())?;
        app.launching = false;
        Ok((app, ctx))
    }

    fn saved(dir: &Path, key: &str) -> Result<serde_json::Value> {
        Ok(serde_json::from_slice::<serde_json::Value>(&fs::read(dir.join("settings.json"))?)?[key].clone())
    }

    /// One pass with `keys` pressed that runs `body`.
    fn pass(app: &mut Studio, ctx: &Context, keys: &[egui::Key], mut body: impl FnMut(&mut Studio, &Context)) {
        let events = keys.iter().map(|key| egui::Event::Key { key: *key, physical_key: None, pressed: true, repeat: false, modifiers: egui::Modifiers::NONE }).collect();
        ctx.run_ui(egui::RawInput { events, ..Default::default() }, |ui| body(app, &ui.ctx().clone())).textures_delta.clear();
    }

    #[test]
    fn the_interface_zoom_is_restored_saved_and_kept_in_bounds() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let (mut app, ctx) = studio(dir.path())?;
        let frame = |app: &mut Studio| pass(app, &ctx, &[], |app, ctx| app.follow_zoom(ctx));
        // The saved size applies at the start.
        app.prefs.ui_zoom = 1.25;
        frame(&mut app);
        frame(&mut app);
        assert_eq!((ctx.zoom_factor(), app.prefs.ui_zoom), (1.25, 1.25));
        // A keyboard zoom is remembered for the next start.
        ctx.set_zoom_factor(1.5);
        frame(&mut app);
        frame(&mut app);
        assert_eq!((ctx.zoom_factor(), app.prefs.ui_zoom), (1.5, 1.5));
        assert_eq!(saved(dir.path(), "ui_zoom")?.as_f64(), Some(1.5));
        // It stops at the limits instead of leaving an unusable window.
        for (asked, kept) in [(4.0, 2.0), (0.2, 0.5)] {
            ctx.set_zoom_factor(asked);
            frame(&mut app);
            frame(&mut app);
            assert_eq!((ctx.zoom_factor(), app.prefs.ui_zoom), (kept, kept));
        }
        // The control in Settings changes the window.
        app.prefs.ui_zoom = 1.1;
        frame(&mut app);
        frame(&mut app);
        assert_eq!((ctx.zoom_factor(), app.prefs.ui_zoom), (1.1, 1.1));
        Ok(())
    }

    #[test]
    fn f1_opens_the_shortcuts_and_closes_them_but_never_covers_a_dialog() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let (mut app, ctx) = studio(dir.path())?;
        let f1 = |app: &mut Studio| pass(app, &ctx, &[egui::Key::F1], |app, ctx| app.shortcut_key(ctx));
        f1(&mut app);
        assert!(app.window == Window::Help && app.dialogs.help == HelpTab::Keys);
        f1(&mut app);
        assert!(app.window == Window::None);
        // From the guide it turns to the shortcuts.
        app.window = Window::Help;
        app.dialogs.help = HelpTab::Guide;
        f1(&mut app);
        assert!(app.window == Window::Help && app.dialogs.help == HelpTab::Keys);
        app.window = Window::Settings;
        f1(&mut app);
        assert!(app.window == Window::Settings);
        app.window = Window::None;
        app.launching = true;
        f1(&mut app);
        assert!(app.window == Window::None);
        Ok(())
    }

    #[test]
    fn fullscreen_help_and_prompt_close_one_layer_at_a_time() -> Result<()> {
        use crate::studio::prompt::{Prompt, PromptAction};
        use crate::studio::widgets::bench::{Bench, dub};
        let mut bench = Bench::new(dub(), 20.0)?;
        bench.press(egui::Key::F);
        assert!(bench.app.fullscreen);
        bench.press(egui::Key::F1);
        bench.rest();
        assert!(bench.shown(egui::Role::Label, bench.tr("help.title")));
        bench.app.ask(Prompt::confirm("Close?".into(), PromptAction::CloseAnyway));
        bench.rest();
        assert!(bench.shown(egui::Role::Label, "Close?"));
        bench.press(egui::Key::F1);
        assert!(bench.app.window == Window::Help && bench.app.prompt.is_some());
        bench.press(egui::Key::Escape);
        assert!(bench.app.window == Window::Help && bench.app.prompt.is_none());
        assert!(!bench.app.close_confirmed);
        bench.rest();
        bench.press(egui::Key::Escape);
        assert!(bench.app.window == Window::None && bench.app.fullscreen);
        bench.press(egui::Key::Escape);
        assert!(!bench.app.fullscreen);
        Ok(())
    }

    #[test]
    fn a_focused_control_keeps_its_keys_while_letters_still_reach_the_studio() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let (mut app, ctx) = studio(dir.path())?;
        let press = |app: &mut Studio, key: egui::Key, focused: bool| {
            app.transport.position = 5.0;
            let id = egui::Id::unique("a button");
            let left = std::cell::Cell::new(false);
            pass(app, &ctx, &[key], |app, ctx| {
                ctx.memory_mut(|memory| if focused { memory.request_focus(id) } else { memory.surrender_focus(id) });
                app.guarded_hotkeys(ctx);
                left.set(ctx.input(|input| input.events.iter().any(|event| matches!(event, egui::Event::Key { key: pressed, .. } if *pressed == key))));
            });
            assert!(left.get(), "The control still sees {key:?}");
            app.transport.position
        };
        assert_eq!(press(&mut app, egui::Key::ArrowRight, false), 8.0);
        assert_eq!(press(&mut app, egui::Key::ArrowRight, true), 5.0);
        assert_eq!(press(&mut app, egui::Key::J, true), 2.0);
        Ok(())
    }

    #[test]
    fn the_video_window_opens_where_it_was_left() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let (mut app, _) = studio(dir.path())?;
        app.expanded = true;
        app.pop_video(true);
        assert!(app.native.popped && !app.expanded);
        assert_eq!(app.native.opened_at, Some((None, Vec2::new(960.0, 600.0))));
        // Moved and resized, then docked.
        app.native.placed = Some((Pos2::new(-1200.0, 40.0), Vec2::new(800.0, 450.0), Instant::now()));
        app.pop_video(false);
        assert!(!app.native.popped);
        assert_eq!(saved(dir.path(), "video_window")?, serde_json::json!([-1200.0, 40.0, 800.0, 450.0]));
        app.pop_video(true);
        assert_eq!(app.native.opened_at, Some((Some(Pos2::new(-1200.0, 40.0)), Vec2::new(800.0, 450.0))));
        // Closed without ever being placed, the last known place stays.
        app.pop_video(false);
        assert_eq!(app.prefs.video_window, Some([-1200.0, 40.0, 800.0, 450.0]));
        Ok(())
    }
}
