//! Sharing room media directly with other participants (`p2p.js`): off until the
//! participant agrees, asked once on joining a room, and switchable in Settings.
use super::widgets::{CssButton, Kind};
use super::*;
use crate::room::PeerServer;

/// The participant's answer to the sharing question (`dubline_p2p_consent_v1`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(super) enum Consent {
    #[default]
    Undecided,
    Accepted,
    Declined,
}

/// The consent dialog while it is open.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct ConsentPrompt {
    /// Opened from the Settings switch rather than on joining.
    pub requested: bool,
    /// The choice could not be saved: sharing stays off.
    pub error: bool,
    /// Keyboard focus went to the safe answer.
    pub focused: bool,
}

impl Studio {
    /// Whether this participant shares room media with others and fetches from them
    /// (`p2pAllowed`).
    pub(super) fn sharing_allowed(&self) -> bool {
        self.prefs.p2p_consent == Consent::Accepted && self.prefs.p2p
    }

    /// Starts or stops sharing in the joined room to match the settings. A guest that does
    /// not share runs no peer server, withdraws its offer and downloads from the host only.
    pub(super) fn apply_sharing(&mut self) {
        let allowed = self.sharing_allowed();
        let store = self.store.clone();
        let Some(session) = self.session.joined_mut() else { return };
        session.guest.set_peer_sharing(allowed);
        if allowed && session.peer_server.is_none() {
            session.peer_server = PeerServer::start(store).ok();
            // Offer what this guest holds right away.
            session.peer_announced = Instant::now() - Duration::from_secs(60);
        } else if !allowed {
            session.peer_server = None;
        }
    }

    /// After joining a room: asks once when the participant never decided.
    pub(super) fn joined_sharing(&mut self) {
        if self.prefs.p2p_consent == Consent::Undecided && self.session.joined().is_some() {
            self.consent = Some(ConsentPrompt::default());
        }
        self.apply_sharing();
    }

    /// After leaving a room: a question asked on joining goes away undecided.
    pub(super) fn left_sharing(&mut self) {
        self.consent = None;
    }

    /// The answer to the consent dialog (`decideP2pConsent`). A choice that cannot be
    /// saved never turns sharing on.
    pub(super) fn decide_sharing(&mut self, accepted: bool) {
        self.prefs.p2p = accepted;
        self.prefs.p2p_consent = if accepted { Consent::Accepted } else { Consent::Declined };
        if self.save_prefs().is_err() {
            self.prefs.p2p = false;
            if accepted {
                self.prefs.p2p_consent = Consent::Undecided;
                if let Some(prompt) = &mut self.consent {
                    prompt.error = true;
                }
                self.apply_sharing();
                return;
            }
            self.overlays.toast(self.prefs.locale.tr("p2p.consent.saveError"));
        }
        self.consent = None;
        self.apply_sharing();
    }

    /// The Settings switch (`settingsP2P`). Turning sharing on needs consent first; turning
    /// it off keeps the consent, so that turning it on again asks nothing.
    pub(super) fn switch_sharing(&mut self, on: bool) {
        if on && self.prefs.p2p_consent != Consent::Accepted {
            self.consent = Some(ConsentPrompt { requested: true, ..ConsentPrompt::default() });
            return;
        }
        self.prefs.p2p = on;
        if self.save_prefs().is_err() {
            // An unsaved switch must not come back on by itself after a restart.
            self.prefs.p2p = false;
            self.prefs.p2p_consent = Consent::Undecided;
            self.overlays.toast(self.prefs.locale.tr("p2p.consent.saveError"));
        }
        self.apply_sharing();
    }

    /// The settings row: the switch and what it does.
    pub(super) fn sharing_setting(&mut self, ui: &mut Ui) {
        let lang = self.prefs.locale;
        let mut on = self.sharing_allowed();
        if widgets::toggle(ui, &mut on, lang.tr("p2p.setting"), false).changed() {
            self.switch_sharing(on);
        }
        ui.label(RichText::new(lang.tr("p2p.setting.help")).size(11.0).color(self.prefs.theme.palette().secondary));
    }

    /// The consent dialog. It waits for other dialogs to close, except Settings when the
    /// participant opened it from there.
    pub(super) fn consent_dialog(&mut self, ctx: &Context) {
        let Some(prompt) = self.consent else { return };
        if self.prompt.is_some() || self.removed || !(self.window == Window::None || prompt.requested && self.window == Window::Settings) {
            return;
        }
        let lang = self.prefs.locale;
        let palette = self.prefs.theme.palette();
        let width = 440.0_f32.min(ctx.content_rect().width() * 0.9);
        let mut answer = None;
        let modal = egui::Modal::new(egui::Id::unique("p2p-consent"))
            .backdrop_color(Color32::from_black_alpha(153))
            .frame(egui::Frame::new().fill(palette.panel).stroke(Stroke::new(1.0, palette.border)).corner_radius(12).inner_margin(24))
            .show(ctx, |ui| {
                ui.set_width(width - 48.0);
                ui.spacing_mut().item_spacing.y = 12.0;
                ui.horizontal(|ui| {
                    let title = egui::Label::new(RichText::new(lang.tr("p2p.consent.title")).font(layout::bold(16.0)).color(palette.text)).wrap();
                    widgets::label_in(ui, [ui.available_width() - 28.0, 22.0], title);
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.add(egui::Button::new(RichText::new("×").size(18.0).color(palette.secondary)).frame(false)).on_hover_text(lang.tr("close")).clicked() {
                            answer = Some(false);
                        }
                    });
                });
                for key in ["p2p.consent.description", "p2p.consent.privacy", "p2p.consent.settings"] {
                    ui.add(egui::Label::new(RichText::new(lang.tr(key)).size(12.5).color(palette.secondary)).wrap());
                }
                if prompt.error {
                    ui.add(egui::Label::new(RichText::new(lang.tr("p2p.consent.saveError")).size(12.0).color(palette.danger)).wrap());
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.spacing_mut().item_spacing.x = 6.0;
                    if ui.add(CssButton::new(Kind::Play, lang.tr("p2p.consent.accept"))).clicked() {
                        answer = Some(true);
                    }
                    let decline = ui.add(CssButton::new(Kind::Outline, lang.tr("p2p.consent.decline")));
                    if !prompt.focused {
                        decline.request_focus();
                    }
                    if decline.clicked() {
                        answer = Some(false);
                    }
                });
            });
        if let Some(open) = &mut self.consent {
            open.focused = true;
        }
        // Escape and a click beside the dialog keep sharing off, as the close button does.
        if modal.should_close() && answer.is_none() {
            answer = Some(false);
        }
        if let Some(accepted) = answer {
            self.decide_sharing(accepted);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::room::Host;

    fn studio(dir: &Path, settings: serde_json::Value) -> Result<Studio> {
        fs::create_dir_all(dir)?;
        fs::write(dir.join("settings.json"), settings.to_string())?;
        reopen(dir)
    }

    /// The same participant after a restart.
    fn reopen(dir: &Path) -> Result<Studio> {
        Studio::new_at(Context::default(), "test".into(), None, dir.to_path_buf())
    }

    fn room(dir: &Path) -> Result<Host> {
        let mut scene = Scene::new("Studio".into());
        scene.roles = vec!["Hero".into()];
        Host::start(0, "Alice".into(), scene, Store::new(dir.join("host"))?)
    }

    /// Joins as a new guest; a guest that just left may still hold its name for a moment.
    fn join(app: &mut Studio, host: &Host, name: &str) -> Result<()> {
        let name = format!("{name}-{}", &Uuid::new_v4().simple().to_string()[..4]);
        let guest = Guest::join(&host.invite("127.0.0.1"), &host.code, &name)?;
        app.session = Session::Joined(Box::new(GuestSession::new(guest)));
        app.joined_sharing();
        Ok(())
    }

    /// Whether the joined guest runs a peer server and shares, and whether the question is open.
    fn sharing(app: &Studio) -> (bool, bool, bool) {
        let session = app.session.joined().expect("joined");
        (session.peer_server.is_some(), session.guest.peer_sharing(), app.consent.is_some())
    }

    fn saved(dir: &Path) -> Result<(serde_json::Value, serde_json::Value)> {
        let saved: serde_json::Value = serde_json::from_slice(&fs::read(dir.join("settings.json"))?)?;
        Ok((saved["p2p_consent"].clone(), saved["p2p"].clone()))
    }

    #[test]
    fn new_and_unreadable_choices_keep_sharing_off_and_ask_on_joining() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let host = room(dir.path())?;
        let settings = [
            serde_json::json!({ "check_updates": false }),
            serde_json::json!({ "check_updates": false, "p2p": true }),
            serde_json::json!({ "check_updates": false, "p2p": true, "p2p_consent": "broken" }),
            serde_json::json!({ "check_updates": false, "p2p": false, "p2p_consent": 7 }),
        ];
        for (index, settings) in settings.into_iter().enumerate() {
            let data = dir.path().join(format!("guest{index}"));
            let mut app = studio(&data, settings)?;
            assert!(!app.sharing_allowed());
            join(&mut app, &host, &format!("Guest{index}"))?;
            assert_eq!(sharing(&app), (false, false, true), "Nothing is shared while the question is open ({index})");
            // Declining is remembered: the next visit asks nothing.
            app.decide_sharing(false);
            assert_eq!(sharing(&app), (false, false, false));
            assert_eq!(saved(&data)?, (serde_json::json!("declined"), serde_json::json!(false)));
            app.leave_room();
            let mut app = reopen(&data)?;
            join(&mut app, &host, &format!("Guest{index}"))?;
            assert_eq!(sharing(&app), (false, false, false));
        }
        Ok(())
    }

    #[test]
    fn accepting_shares_and_the_switch_turns_sharing_off_and_on_without_asking_again() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let host = room(dir.path())?;
        let data = dir.path().join("guest");
        let mut app = studio(&data, serde_json::json!({ "check_updates": false }))?;
        join(&mut app, &host, "Bob")?;
        app.decide_sharing(true);
        assert_eq!(sharing(&app), (true, true, false));
        assert_eq!(saved(&data)?, (serde_json::json!("accepted"), serde_json::json!(true)));
        app.leave_room();
        let mut app = reopen(&data)?;
        join(&mut app, &host, "Bob")?;
        assert_eq!(sharing(&app), (true, true, false), "A restart keeps sharing on without asking");
        // Off in Settings: the server stops, the offer is taken back, the consent stays.
        app.switch_sharing(false);
        assert_eq!(sharing(&app), (false, false, false));
        assert_eq!(saved(&data)?, (serde_json::json!("accepted"), serde_json::json!(false)));
        app.leave_room();
        let mut app = reopen(&data)?;
        join(&mut app, &host, "Bob")?;
        assert_eq!(sharing(&app), (false, false, false), "A restart keeps sharing off");
        app.switch_sharing(true);
        assert_eq!(sharing(&app), (true, true, false), "Turning it back on needs no second question");
        Ok(())
    }

    #[test]
    fn after_declining_the_switch_asks_again_before_sharing() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let host = room(dir.path())?;
        let data = dir.path().join("guest");
        let mut app = studio(&data, serde_json::json!({ "check_updates": false }))?;
        join(&mut app, &host, "Bob")?;
        app.decide_sharing(false);
        app.window = Window::Settings;
        app.switch_sharing(true);
        assert_eq!(sharing(&app), (false, false, true), "The switch opens the question and stays off");
        assert!(app.consent.is_some_and(|prompt| prompt.requested));
        app.decide_sharing(false);
        assert_eq!(sharing(&app), (false, false, false));
        app.switch_sharing(true);
        app.decide_sharing(true);
        assert_eq!(sharing(&app), (true, true, false));
        assert_eq!(saved(&data)?, (serde_json::json!("accepted"), serde_json::json!(true)));
        Ok(())
    }

    #[test]
    fn a_choice_that_cannot_be_saved_keeps_sharing_off_and_says_why() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let host = room(dir.path())?;
        let data = dir.path().join("guest");
        let mut app = studio(&data, serde_json::json!({ "check_updates": false }))?;
        join(&mut app, &host, "Bob")?;
        // The settings file cannot be written: its folder is a file now.
        let blocked = dir.path().join("blocked");
        fs::write(&blocked, b"not a folder")?;
        app.settings_path = blocked.join("settings.json");
        app.decide_sharing(true);
        assert_eq!(sharing(&app), (false, false, true), "Sharing stays off and the question stays open");
        assert!(app.consent.is_some_and(|prompt| prompt.error));
        assert_ne!(app.prefs.p2p_consent, Consent::Accepted);
        app.decide_sharing(false);
        assert_eq!(sharing(&app), (false, false, false));
        // An accepted participant whose switch cannot be saved ends with sharing off.
        app.settings_path = data.join("settings.json");
        app.switch_sharing(true);
        app.decide_sharing(true);
        assert_eq!(sharing(&app), (true, true, false));
        app.settings_path = blocked.join("settings.json");
        app.switch_sharing(false);
        app.switch_sharing(true);
        assert_eq!(sharing(&app), (false, false, true), "Without a saved consent it asks again");
        Ok(())
    }

    #[test]
    fn leaving_the_room_drops_an_unanswered_question() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let data = dir.path().join("guest");
        let mut app = studio(&data, serde_json::json!({ "check_updates": false }))?;
        let host = room(dir.path())?;
        join(&mut app, &host, "Bob")?;
        assert!(app.consent.is_some());
        app.leave_room();
        assert!(app.consent.is_none(), "The question goes with the room");
        assert_eq!(app.prefs.p2p_consent, Consent::Undecided, "Leaving decides nothing");
        join(&mut app, &host, "Bob")?;
        assert!(app.consent.is_some(), "The next visit asks again");
        Ok(())
    }
}
