//! The start screen: entering as the host (the launcher with every way to work alone,
//! open projects and host rooms) or as a guest (a screen that only joins a room), and the
//! way back to this choice.
use super::layout::bold;
use super::widgets::{CssButton, Kind, rgb, select};
use super::*;
use egui::{Align, CornerRadius, Layout, UiBuilder};

/// How the person uses Dubline this time.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(super) enum Role {
    #[default]
    Host,
    Guest,
}

/// The screen shown before a project or room is open.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum Page {
    /// Host or guest.
    #[default]
    Choose,
    /// The launcher.
    Host,
    /// Joining a room.
    Guest,
}

impl From<Role> for Page {
    fn from(role: Role) -> Self {
        match role {
            Role::Host => Page::Host,
            Role::Guest => Page::Guest,
        }
    }
}

/// The start screen choices kept between visits.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub(super) struct StartPrefs {
    /// The role chosen last time, offered first.
    pub last: Option<Role>,
    /// Start as this role without asking (Settings → Interface → Start screen).
    pub always: Option<Role>,
    /// The invitation of the room joined last, for a quick return. The PIN is never kept:
    /// it is the room's password.
    pub last_invite: String,
}

pub(super) struct EntryState {
    pub page: Page,
    /// The card the keyboard is on; none until an arrow key picks one, so no card stands out
    /// by itself.
    pub focus: Option<Role>,
    /// "Always start this way", while the choice is shown.
    pub remember: bool,
    pub show_code: bool,
    /// The join error's technical details are open.
    pub details: bool,
    direct: bool,
    direct_ip: String,
    direct_port: String,
    direct_access: String,
}

impl EntryState {
    /// The first screen of a start without a project: the choice, or the role chosen to
    /// start with every time.
    pub(super) fn new(prefs: &StartPrefs) -> Self {
        Self {
            page: prefs.always.map_or(Page::Choose, Page::from),
            focus: None,
            remember: prefs.always.is_some(),
            show_code: false,
            details: false,
            direct: false,
            direct_ip: String::new(),
            direct_port: String::new(),
            direct_access: String::new(),
        }
    }
}

/// Whether `text` is a Dubline invitation: an address, `#` and the host's 64-digit key.
pub(super) fn is_invitation(text: &str) -> bool {
    let Some((address, key)) = text.trim().split_once('#') else { return false };
    // All supported addresses include a scheme or a port. A direct access code
    // (PIN#key) must never be treated as a shareable address.
    address.contains(':')
        && !address.contains(char::is_whitespace)
        && key.len() == 64
        && key.chars().all(|c| c.is_ascii_hexdigit())
}

/// The invitation and PIN in pasted text, such as the message the host's "Copy all" makes
/// (`{url}` and `PIN: {pin}` on two lines).
pub(super) fn split_shared(text: &str) -> (Option<String>, Option<String>) {
    if let Some((ip, port, access)) = split_direct_share(text)
        && let Some((invite, pin)) = direct_invite(ip, port, access)
    {
        return (Some(invite), Some(pin));
    }
    let invite = text
        .split(|c: char| c.is_whitespace() || c == '<' || c == '>' || c == '"')
        .map(|word| word.trim_matches(|c: char| matches!(c, ',' | ';' | '(' | ')' | '\'')))
        .find(|word| is_invitation(word))
        .map(str::to_owned);
    // egui replaces newlines with spaces when pasting into a single-line field.
    let mut words = text.split_whitespace();
    let mut pin = None;
    while let Some(word) = words.next() {
        if let Some((label, value)) = word.split_once(':')
            && label.eq_ignore_ascii_case("pin")
        {
            // Codes are letters and digits: what surrounds one belongs to the sentence.
            pin = (if value.is_empty() { words.next() } else { Some(value) })
                .map(|word| word.trim_matches(|c: char| !c.is_alphanumeric()))
                .filter(|word| !word.is_empty())
                .map(str::to_owned);
            break;
        }
    }
    (invite, pin)
}

pub(super) fn direct_ip(ip: &str) -> Option<std::net::Ipv4Addr> {
    let ip = ip.trim().parse::<std::net::Ipv4Addr>().ok()?;
    (!ip.is_unspecified() && !ip.is_multicast() && !ip.is_broadcast()).then_some(ip)
}

fn access_code(access: &str) -> Option<(&str, &str)> {
    let (pin, key) = access.trim().split_once('#')?;
    (!pin.is_empty() && !pin.contains(':') && !pin.contains(char::is_whitespace)
        && key.len() == 64 && key.bytes().all(|c| c.is_ascii_hexdigit())).then_some((pin, key))
}

/// Builds the existing authenticated invitation without changing the room protocol.
fn direct_invite(ip: &str, port: &str, access: &str) -> Option<(String, String)> {
    let ip = direct_ip(ip)?;
    let port = port.trim().parse::<u16>().ok().filter(|port| *port != 0)?;
    let (pin, key) = access_code(access)?;
    Some((format!("{ip}:{port}#{key}"), pin.to_owned()))
}

/// Accept the host’s complete direct invitation in the access-code field, too.
fn split_direct_share(text: &str) -> Option<(&str, &str, &str)> {
    let mut words = text.split_whitespace();
    if words.next()? != "IP:" { return None; }
    let ip = words.next()?;
    if words.next()? != "Port:" { return None; }
    let port = words.next()?;
    if words.next()? != "Code:" { return None; }
    let access = words.next()?;
    (words.next().is_none() && access_code(access).is_some()).then_some((ip, port, access))
}

/// The host part of an invitation, short enough for a button.
fn invitation_host(invite: &str) -> String {
    let address = invite.split_once('#').map_or(invite, |(address, _)| address);
    header::truncate_chars(address, 40)
}

/// A clearer word for why joining failed, when the cause is one the person can act on.
pub(super) fn join_problem(error: &str) -> Option<&'static str> {
    let has = |part: &str| error.contains(part);
    Some(if has("Invalid invitation code or nickname") {
        "entry.error.code"
    } else if has("Too many wrong room codes") {
        "entry.error.throttled"
    } else if has("You were removed from the room") {
        "entry.error.removed"
    } else if has("Enter a nickname") {
        "entry.error.nickname"
    } else if has("Enter the invitation") || has("Invalid host public key") || has("Invalid relay") || has("Invalid character") || has("Odd number of digits") {
        "entry.error.invitation"
    } else if has("Host address not found") || has("Opening an encrypted room socket") || has("timed out") || has("refused") || has("unreachable") {
        "entry.error.unreachable"
    } else {
        return None;
    })
}

const CARD_HEIGHT: f32 = 196.0;

impl Studio {
    /// The screen before a project or room is open.
    pub(super) fn entry_screen(&mut self, ui: &mut Ui) {
        match self.entry.page {
            Page::Choose => self.choose_page(ui),
            Page::Host => self.launcher(ui),
            Page::Guest => self.guest_page(ui),
        }
    }

    /// Goes on as the host or as a guest, remembering the choice.
    pub(super) fn enter_as(&mut self, role: Role) {
        self.entry.page = role.into();
        self.entry.focus = None;
        self.entry.details = false;
        self.launch.error.clear();
        self.prefs.start.last = Some(role);
        let _ = self.save_prefs();
    }

    /// A card of the choice: goes on, and starts this way every time while "Always start
    /// this way" is on (turning it off forgets it).
    pub(super) fn choose_role(&mut self, role: Role) {
        self.prefs.start.always = self.entry.remember.then_some(role);
        self.enter_as(role);
    }

    /// Back to the host or guest choice.
    pub(super) fn back_to_choice(&mut self) {
        self.entry.focus = None;
        self.entry.page = Page::Choose;
        self.entry.remember = self.prefs.start.always.is_some();
        self.launch.error.clear();
    }

    /// After a room closes: the screen the person came from, the guest screen for a guest
    /// who joined there or from the choice, the launcher otherwise.
    pub(super) fn return_after_room(&mut self, guest: bool) {
        self.launching = true;
        self.window = Window::None;
        self.entry.page = if guest && self.entry.page != Page::Host { Page::Guest } else { Page::Host };
        self.entry.details = false;
        self.invite_code.clear();
        self.entry.direct_access.clear();
    }

    /// The window background, the column and the scrolling of the start pages.
    fn entry_column(&mut self, ui: &mut Ui, max: f32, body: impl FnOnce(&mut Self, &mut Ui)) {
        let palette = self.prefs.theme.palette();
        let rect = ui.max_rect();
        ui.painter().rect_filled(rect, 0, palette.bg);
        widgets::body_glow(ui, rect, palette.glow);
        // The scroll bar runs in a gutter beside the column, so it never covers the content
        // and the column stays in the middle of the window.
        const GUTTER: f32 = 18.0;
        let width = (rect.width() - 48.0 - 2.0 * GUTTER).min(max);
        let outer = width + 2.0 * GUTTER;
        let column = Rect::from_min_size(Pos2::new(rect.center().x - outer / 2.0, rect.top()), Vec2::new(outer, rect.height()));
        let mut content = ui.new_child(UiBuilder::new().max_rect(column).layout(Layout::top_down(Align::Min)));
        egui::ScrollArea::vertical().id_salt("entry-scroll").auto_shrink([false; 2]).show(&mut content, |ui| {
            egui::Frame::NONE.inner_margin(egui::Margin::symmetric(GUTTER as i8, 0)).show(ui, |ui| {
                ui.set_width(width);
                ui.spacing_mut().item_spacing.y = 14.0;
                body(self, ui);
            });
        });
    }

    /// Logo, name, a line under it and the language.
    fn entry_brand(&mut self, ui: &mut Ui, subtitle: &str) {
        let palette = self.prefs.theme.palette();
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 14.0;
            if let Some(logo) = &self.logo {
                ui.add(egui::Image::new((logo.id(), Vec2::splat(52.0))).corner_radius(12));
            }
            ui.vertical(|ui| {
                ui.spacing_mut().item_spacing.y = 2.0;
                ui.label(RichText::new("Dubline").font(bold(27.0)).color(palette.text));
                ui.label(RichText::new(subtitle).size(14.0).color(palette.secondary));
            });
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| self.language_select(ui));
        });
    }

    fn language_select(&mut self, ui: &mut Ui) {
        let names = vec!["English".to_owned(), "Русский".to_owned(), "Українська".to_owned()];
        let locales = [Locale::English, Locale::Russian, Locale::Ukrainian];
        let current = locales.iter().position(|locale| *locale == self.prefs.locale).unwrap_or(1);
        if let Some(index) = select(ui, "entry-language", "Language", current, &names, Some(130.0)) {
            self.prefs.locale = locales[index];
            let _ = self.save_prefs();
        }
    }

    fn entry_footer(&self, ui: &mut Ui) {
        let palette = self.prefs.theme.palette();
        ui.add_space(4.0);
        ui.vertical_centered(|ui| {
            ui.label(
                RichText::new(format!("Dubline {} · {} · DubLine Source License 1.0", env!("CARGO_PKG_VERSION"), self.prefs.locale.tr("launcher.author")))
                    .size(11.0)
                    .color(palette.secondary),
            );
        });
        ui.add_space(20.0);
    }

    /// "← Host or guest" above the launcher and the guest screen: the one way to the other role.
    pub(super) fn launcher_back(&mut self, ui: &mut Ui) {
        let lang = self.prefs.locale;
        let palette = self.prefs.theme.palette();
        ui.horizontal(|ui| {
            if ui.add(CssButton::new(Kind::Plain, lang.tr("entry.back")).size(13.0).color(palette.secondary)).clicked() {
                self.back_to_choice();
            }
        });
    }

    fn choose_page(&mut self, ui: &mut Ui) {
        let lang = self.prefs.locale;
        // The arrows move between the cards, Enter goes on.
        if !ui.ctx().egui_wants_keyboard_input() && self.prompt.is_none() && self.setup.wizard.is_none() {
            let (left, right, enter) = ui.input(|input| {
                (
                    input.key_pressed(egui::Key::ArrowLeft) || input.key_pressed(egui::Key::ArrowUp),
                    input.key_pressed(egui::Key::ArrowRight) || input.key_pressed(egui::Key::ArrowDown),
                    input.key_pressed(egui::Key::Enter),
                )
            });
            if left {
                self.entry.focus = Some(Role::Host);
            } else if right {
                self.entry.focus = Some(Role::Guest);
            }
            let focused = ui.ctx().memory(|memory| memory.focused());
            let card_focused = focused.is_some_and(|id| id == egui::Id::unique(("entry-card", Role::Host)) || id == egui::Id::unique(("entry-card", Role::Guest)));
            if enter
                && (focused.is_none() || card_focused)
                && let Some(role) = self.entry.focus
            {
                self.choose_role(role);
                return;
            }
        }
        // The choice sits in the middle of the window, by the height it took last frame.
        let height_id = egui::Id::unique("entry-choose-height");
        let measured = ui.ctx().data(|data| data.get_temp::<f32>(height_id)).unwrap_or(560.0);
        let top = ((ui.max_rect().height() - measured) / 2.0).max(28.0);
        self.entry_column(ui, 820.0, |app, ui| {
            ui.add_space(top);
            let start = ui.cursor().top();
            app.entry_brand(ui, lang.tr("app.subtitle"));
            ui.add_space(26.0);
            let palette = app.prefs.theme.palette();
            ui.label(RichText::new(lang.tr("entry.title")).font(bold(24.0)).color(palette.text));
            ui.label(RichText::new(lang.tr("entry.lead")).size(14.0).color(palette.secondary));
            ui.add_space(6.0);
            let total = ui.available_width();
            let wide = total > 560.0;
            let width = if wide { (total - 16.0) / 2.0 } else { total };
            let mut chosen = None;
            let mut cards = |ui: &mut Ui| {
                for role in [Role::Host, Role::Guest] {
                    if app.role_card(ui, role, width) {
                        chosen = Some(role);
                    }
                }
            };
            if wide {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 16.0;
                    cards(ui);
                });
            } else {
                cards(ui);
            }
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                widgets::toggle(ui, &mut app.entry.remember, lang.tr("entry.remember"), false);
            });
            ui.add(egui::Label::new(RichText::new(lang.tr("entry.rememberHelp")).size(12.0).color(palette.secondary)).wrap());
            if let Some(role) = chosen {
                app.choose_role(role);
            }
            ui.add_space(18.0);
            app.entry_footer(ui);
            let height = ui.cursor().top() - start;
            ui.ctx().data_mut(|data| data.insert_temp(height_id, height));
        });
    }

    /// One large choice; true when chosen.
    fn role_card(&mut self, ui: &mut Ui, role: Role, width: f32) -> bool {
        let lang = self.prefs.locale;
        let palette = self.prefs.theme.palette();
        let (glyph, title, body, points) = match role {
            Role::Host => ("👑", "entry.host", "entry.hostLead", "entry.hostPoints"),
            Role::Guest => ("🎧", "entry.guest", "entry.guestLead", "entry.guestPoints"),
        };
        let id = egui::Id::unique(("entry-card", role));
        let (rect, _) = ui.allocate_exact_size(Vec2::new(width, CARD_HEIGHT), Sense::hover());
        let response = ui.interact(rect, id, Sense::click());
        let description = format!("{} — {}", lang.tr(title), lang.tr(body));
        response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, &description));
        if response.has_focus() {
            self.entry.focus = Some(role);
        }
        // The card under the pointer or the keyboard stands out; none does by itself.
        let active = self.entry.focus == Some(role) || response.hovered();
        let fill = if active { if palette.light { palette.accent_soft } else { rgb(0x211934) } } else { palette.raised };
        let stroke = if active { palette.accent_text } else if response.hovered() { palette.border_strong } else { palette.border };
        ui.painter().rect(rect, CornerRadius::same(14), fill, Stroke::new(if active { 2.0 } else { 1.0 }, stroke), egui::StrokeKind::Inside);
        widgets::focus_ring(ui, &response, rect, 14.0);
        let inner = rect.shrink(22.0);
        let painter = ui.painter().with_clip_rect(rect);
        let badge = Rect::from_min_size(inner.min, Vec2::splat(46.0));
        painter.rect_filled(badge, CornerRadius::same(12), if active { palette.accent.gamma_multiply(0.25) } else { palette.control });
        painter.text(badge.center(), egui::Align2::CENTER_CENTER, glyph, FontId::proportional(24.0), palette.text);
        let mut y = badge.bottom() + 14.0;
        let title = painter.layout(lang.tr(title).to_owned(), bold(20.0), palette.text, inner.width());
        let title_height = title.size().y;
        painter.galley(Pos2::new(inner.left(), y), title, palette.text);
        y += title_height + 6.0;
        let body = painter.layout(lang.tr(body).to_owned(), FontId::proportional(13.5), palette.secondary, inner.width());
        let body_height = body.size().y;
        painter.galley(Pos2::new(inner.left(), y), body, palette.secondary);
        y += body_height + 8.0;
        let points = painter.layout(lang.tr(points).to_owned(), FontId::proportional(12.0), palette.muted, inner.width());
        painter.galley(Pos2::new(inner.left(), y), points, palette.muted);
        response.clicked()
    }

    fn guest_page(&mut self, ui: &mut Ui) {
        let lang = self.prefs.locale;
        self.entry_column(ui, 600.0, |app, ui| {
            ui.add_space(14.0);
            app.launcher_back(ui);
            app.entry_brand(ui, lang.tr("entry.guest"));
            app.guest_form(ui);
            let palette = app.prefs.theme.palette();
            egui::CollapsingHeader::new(RichText::new(lang.tr("entry.howGuestsConnect")).color(palette.text))
                .id_salt("entry-connection-help")
                .show(ui, |ui| {
                    for key in ["entry.connect.link", "entry.connect.lan", "entry.connect.vpn", "entry.connect.trouble"] {
                        ui.add(egui::Label::new(RichText::new(format!("• {}", lang.tr(key))).size(13.0).color(palette.secondary)).wrap());
                    }
                });
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing.x = 10.0;
                if ui.add(CssButton::new(Kind::Outline, format!("🎧  {}", lang.tr("soundSetup.checkSound"))).padding(14.0, 8.0).size(13.0)).clicked() {
                    app.open_audio_setup();
                }
                if ui.add(CssButton::new(Kind::Plain, lang.tr("entry.hostInstead")).size(13.0).color(palette.accent_text)).clicked() {
                    app.enter_as(Role::Host);
                }
            });
            app.entry_footer(ui);
        });
    }

    /// Split a complete host message before the text field paints it or stores
    /// it in its undo history. A whole invitation replaces the one in the field.
    /// Leave ordinary editing and partial pastes alone.
    fn paste_guest_details(&mut self, ui: &mut Ui) {
        let fields: &[&str] = if self.entry.direct {
            &["entry.direct.ip", "entry.direct.port", "entry.direct.access"]
        } else {
            &["entry-invitation", "entry-pin"]
        };
        if !ui.memory(|m| fields.iter().any(|id| m.has_focus(egui::Id::unique(*id)))) {
            return;
        }
        let direct = self.entry.direct;
        ui.input_mut(|input| input.events.retain(|event| {
            let egui::Event::Paste(text) = event else { return true };
            if let Some((ip, port, access)) = split_direct_share(text) {
                self.entry.direct = true;
                self.entry.direct_ip = ip.to_owned();
                self.entry.direct_port = port.to_owned();
                self.entry.direct_access = access.to_owned();
            } else if access_code(text).is_some() {
                self.entry.direct = true;
                self.entry.direct_access = text.trim().to_owned();
            } else if let (Some(invite), pin) = split_shared(text) {
                self.entry.direct = false;
                self.invite_input = invite;
                if let Some(pin) = pin {
                    self.invite_code = pin;
                }
            } else {
                return true;
            }
            self.entry.show_code = false;
            self.launch.error.clear();
            false
        }));
        if self.entry.direct != direct {
            let next = if !self.entry.direct {
                "entry-pin"
            } else if self.entry.direct_ip.is_empty() {
                "entry.direct.ip"
            } else {
                "entry.direct.access"
            };
            ui.memory_mut(|m| m.request_focus(egui::Id::unique(next)));
        }
    }

    fn guest_form(&mut self, ui: &mut Ui) {
        let lang = self.prefs.locale;
        let palette = self.prefs.theme.palette();
        let joining = self.task.as_ref().is_some_and(|task| task.description == TaskLabel::Key("task.joiningRoom".into()));
        if !joining {
            self.paste_guest_details(ui);
        }
        let width = ui.available_width();
        egui::Frame::new()
            .fill(palette.panel)
            .stroke(Stroke::new(1.0, palette.border))
            .corner_radius(14)
            .inner_margin(egui::Margin::symmetric(22, 20))
            .show(ui, |ui| {
                ui.set_width(width - 44.0);
                ui.spacing_mut().item_spacing.y = 8.0;
                ui.label(RichText::new(lang.tr("launcher.connectToFriend")).font(bold(20.0)).color(palette.text));
                if joining {
                    ui.disable();
                }
                ui.horizontal_wrapped(|ui| {
                    ui.selectable_value(&mut self.entry.direct, false, lang.tr("entry.mode.invite"));
                    ui.selectable_value(&mut self.entry.direct, true, lang.tr("entry.mode.direct"));
                });
                let hint = if self.entry.direct { "entry.direct.help" } else { "entry.invite.help" };
                ui.add(egui::Label::new(RichText::new(lang.tr(hint)).size(13.5).color(palette.secondary)).wrap());
                let last = self.prefs.start.last_invite.clone();
                if !self.entry.direct && is_invitation(&last) && self.invite_input.trim().is_empty() {
                    ui.horizontal_wrapped(|ui| {
                        ui.label(RichText::new(lang.tf("entry.lastRoom", &[("host", &invitation_host(&last))])).size(13.0).color(palette.text));
                        if ui.add(CssButton::new(Kind::Outline, lang.tr("entry.useLastRoom")).padding(10.0, 5.0).size(12.0)).clicked() {
                            self.invite_input = last.clone();
                        }
                    });
                }
                ui.add_space(4.0);
                let label = ui.label(RichText::new(lang.tr("launcher.yourNickname")).font(bold(13.0)).color(palette.text));
                ui.add_sized(
                    [ui.available_width(), 38.0],
                    egui::TextEdit::singleline(&mut self.prefs.name).char_limit(16).margin(Vec2::new(12.0, 10.0)),
                )
                .labelled_by(label.id);
                let (ready, enter) = if self.entry.direct {
                    self.direct_fields(ui)
                } else {
                    let invitation_label = ui.label(RichText::new(lang.tr("dialog.roomInvitation")).font(bold(13.0)).color(palette.text));
                    let field = egui::Id::unique("entry-invitation");
                    let invitation = ui
                        .horizontal(|ui| {
                            let paste = CssButton::new(Kind::Outline, lang.tr("entry.paste")).padding(12.0, 9.0).size(13.0).min_size(Vec2::new(0.0, 38.0));
                            let paste_width = paste.natural_width(ui);
                            let response = ui.add_sized(
                                [ui.available_width() - paste_width - 8.0, 38.0],
                                egui::TextEdit::singleline(&mut self.invite_input)
                                    .id(field)
                                    .hint_text("https://…trycloudflare.com/…#…")
                                    .margin(Vec2::new(12.0, 10.0)),
                            )
                            .labelled_by(invitation_label.id);
                            if ui.add(paste).on_hover_text(lang.tr("entry.pasteHelp")).clicked() {
                                ui.memory_mut(|memory| memory.request_focus(field));
                                ui.ctx().send_viewport_cmd(egui::ViewportCommand::RequestPaste);
                            }
                            response
                        })
                        .inner;
                    if invitation.changed() {
                        let (invite, pin) = split_shared(&self.invite_input);
                        if let Some(invite) = invite {
                            self.invite_input = invite;
                        }
                        if let Some(pin) = pin {
                            self.invite_code = pin;
                        }
                    }
                    let typed = self.invite_input.trim();
                    let valid_invitation = is_invitation(typed);
                    if !typed.is_empty() && !valid_invitation {
                        ui.label(RichText::new(lang.tr("entry.invitationShape")).size(12.0).color(palette.warning));
                    }
                    let code_label = ui.label(RichText::new(lang.tr("room.roomCode")).font(bold(13.0)).color(palette.text));
                    let mut enter = invitation.lost_focus() && ui.input(|input| input.key_pressed(egui::Key::Enter));
                    ui.horizontal(|ui| {
                        let toggle = CssButton::new(Kind::Outline, lang.tr(if self.entry.show_code { "desktop.hidePin" } else { "desktop.showPin" })).padding(12.0, 9.0).size(13.0).min_size(Vec2::new(0.0, 38.0));
                        let toggle_width = toggle.natural_width(ui);
                        let response = ui.add_sized(
                            [ui.available_width() - toggle_width - 8.0, 38.0],
                            egui::TextEdit::singleline(&mut self.invite_code).id(egui::Id::unique("entry-pin"))
                                .password(!self.entry.show_code).margin(Vec2::new(12.0, 10.0)),
                        )
                        .labelled_by(code_label.id);
                        enter |= response.lost_focus() && ui.input(|input| input.key_pressed(egui::Key::Enter));
                        if ui.add(toggle).clicked() {
                            self.entry.show_code = !self.entry.show_code;
                        }
                    });
                    (valid_invitation && !self.invite_code.trim().is_empty(), enter)
                };
                ui.add_space(4.0);
                let ready = ready && model::nickname(self.prefs.name.trim());
                let label = if joining { format!("⏳  {}", lang.tr("entry.connecting")) } else { lang.tr("entry.join").to_owned() };
                let button = CssButton::new(Kind::Accent, label).padding(22.0, 12.0).font(bold(15.0)).radius(10.0).full_width();
                if (ui.add_enabled(ready && self.task.is_none(), button).clicked() || enter && ready && self.task.is_none()) && !joining {
                    self.launch.error.clear();
                    self.entry.details = false;
                    self.submit_guest_form();
                }
                if joining {
                    ui.horizontal(|ui| {
                        ui.add(egui::Spinner::new().size(14.0).color(palette.accent_text));
                        ui.label(RichText::new(lang.tr("entry.connectingHelp")).size(12.0).color(palette.secondary));
                    });
                } else if !self.launch.error.is_empty() {
                    self.join_error(ui);
                    self.report_button(ui);
                }
                if self.entry.direct { return; }
                egui::Frame::new()
                    .fill(if palette.light { palette.warning_soft } else { rgb(0x211b12) })
                    .corner_radius(9)
                    .inner_margin(egui::Margin::symmetric(12, 9))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.add(
                            egui::Label::new(
                                RichText::new(lang.tr("launcher.invitationContainsHostsPublic"))
                                    .size(12.0)
                                    .color(if palette.light { palette.warning_text } else { rgb(0xf6d989) }),
                            )
                            .wrap(),
                        );
                    });
            });
    }

    fn submit_guest_form(&mut self) {
        if self.entry.direct {
            let Some((invite, pin)) = direct_invite(&self.entry.direct_ip, &self.entry.direct_port, &self.entry.direct_access) else { return };
            self.invite_input = invite;
            self.invite_code = pin;
        }
        self.join_room();
    }

    fn direct_fields(&mut self, ui: &mut Ui) -> (bool, bool) {
        let lang = self.prefs.locale;
        let palette = self.prefs.theme.palette();
        let mut enter = false;
        for (key, value, hint) in [
            ("entry.direct.ip", &mut self.entry.direct_ip, "192.168.1.20"),
            ("entry.direct.port", &mut self.entry.direct_port, "27850"),
            ("entry.direct.access", &mut self.entry.direct_access, ""),
        ] {
            let label = ui.label(RichText::new(lang.tr(key)).font(bold(13.0)).color(palette.text));
            let response = ui.add_sized(
                [ui.available_width(), 38.0],
                egui::TextEdit::singleline(value).id(egui::Id::unique(key)).hint_text(hint)
                    .password(key == "entry.direct.access" && !self.entry.show_code)
                    .margin(Vec2::new(12.0, 10.0)),
            ).labelled_by(label.id);
            enter |= response.lost_focus() && ui.input(|input| input.key_pressed(egui::Key::Enter));
            if key == "entry.direct.access" {
                if ui.button(lang.tr(if self.entry.show_code { "desktop.hidePin" } else { "desktop.showPin" })).clicked() {
                    self.entry.show_code = !self.entry.show_code;
                }
            }
        }
        if let Some((ip, port, access)) = split_direct_share(&self.entry.direct_access) {
            let (ip, port, access) = (ip.to_owned(), port.to_owned(), access.to_owned());
            self.entry.direct_ip = ip;
            self.entry.direct_port = port;
            self.entry.direct_access = access;
        }
        let valid = direct_invite(&self.entry.direct_ip, &self.entry.direct_port, &self.entry.direct_access).is_some();
        if !valid && !self.entry.direct_access.trim().is_empty() {
            ui.label(RichText::new(lang.tr("entry.direct.invalid")).size(12.0).color(palette.warning));
        }
        (valid, enter)
    }

    fn join_error(&mut self, ui: &mut Ui) {
        let lang = self.prefs.locale;
        let palette = self.prefs.theme.palette();
        let raw = self.launch.error.clone();
        egui::Frame::new()
            .fill(palette.danger.gamma_multiply(0.12))
            .stroke(Stroke::new(1.0, palette.danger.gamma_multiply(0.5)))
            .corner_radius(9)
            .inner_margin(egui::Margin::symmetric(12, 10))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                match join_problem(&raw) {
                    Some(key) => {
                        ui.add(egui::Label::new(RichText::new(format!("⚠ {}", lang.tr(key))).size(13.0).color(palette.text)).wrap());
                        let details = if self.entry.details { "entry.hideDetails" } else { "entry.showDetails" };
                        if ui.add(CssButton::new(Kind::Plain, lang.tr(details)).size(12.0).color(palette.secondary)).clicked() {
                            self.entry.details = !self.entry.details;
                        }
                        if self.entry.details {
                            ui.add(egui::Label::new(RichText::new(&raw).size(11.0).monospace().color(palette.secondary)).wrap().selectable(true));
                        }
                    }
                    None => {
                        ui.add(egui::Label::new(RichText::new(format!("⚠ {raw}")).size(13.0).color(palette.text)).wrap().selectable(true));
                    }
                }
            });
    }
}

impl Studio {
    /// Settings → Interface → Start screen: ask host or guest, or always start as one.
    pub(super) fn start_screen_setting(&mut self, ui: &mut Ui) {
        let lang = self.prefs.locale;
        let palette = Palette::of(ui.ctx());
        ui.add(egui::Label::new(RichText::new(lang.tr("entry.settings.help")).color(palette.secondary)).wrap());
        let choices = [None, Some(Role::Host), Some(Role::Guest)];
        let names: Vec<String> = ["entry.settings.ask", "entry.settings.host", "entry.settings.guest"].iter().map(|key| lang.tr(key).to_owned()).collect();
        let current = choices.iter().position(|choice| *choice == self.prefs.start.always).unwrap_or_default();
        if let Some(index) = select(ui, "start-screen", lang.tr("entry.settings.title"), current, &names, Some(ui.available_width().min(260.0))) {
            self.prefs.start.always = choices[index];
            self.entry.remember = choices[index].is_some();
            if let Err(error) = self.save_prefs() {
                self.failure(error);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::room::Host;

    const KEY: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

    #[test]
    fn invitations_are_recognized_in_pasted_text() {
        let invite = format!("192.168.1.20:27850#{KEY}");
        assert!(is_invitation(&invite));
        assert!(is_invitation(&format!("relay://relay.example:27851/0f6a2e43-7b3e-4a4b-8f20-9f3f0f1f2a3b#{KEY}")));
        assert!(is_invitation(&format!("https://quiet-sun.trycloudflare.com#{KEY}")));
        for wrong in ["", "192.168.1.20:27850", &format!("#{KEY}"), "host:1#abc", &format!("a b#{KEY}"), &format!("host#{}", &KEY[..63])] {
            assert!(!is_invitation(wrong), "{wrong}");
        }
        // The host's "Copy all".
        let shared = Locale::English.tf("desktop.shareText", &[("url", &invite), ("pin", &"K7QZ")]);
        assert_eq!(split_shared(&shared), (Some(invite.clone()), Some("K7QZ".into())));
        let cloud = format!("https://quiet-sun.trycloudflare.com/dubline#{KEY}");
        let clipboard = Locale::Russian.tf("desktop.shareText", &[("url", &cloud), ("pin", &"K7QZ")]);
        assert_eq!(split_shared(&clipboard.replace(['\r', '\n'], " ")), (Some(cloud), Some("K7QZ".into())));
        assert_eq!(split_shared(&Locale::Russian.tf("desktop.shareText", &[("url", &invite), ("pin", &"K7QZ")])).1.as_deref(), Some("K7QZ"));
        // A chat message around it.
        assert_eq!(split_shared(&format!("Join me: {invite}, the PIN is in the call")), (Some(invite.clone()), None));
        assert_eq!(split_shared(&format!("  {invite}\n")).0, Some(invite));
        assert_eq!(split_shared("nothing here"), (None, None));
    }

    #[test]
    fn direct_details_preserve_host_authentication() {
        let access = format!("K7QZ#{KEY}");
        assert_eq!(direct_invite(" 192.168.1.20 ", " 27850 ", &access), Some((format!("192.168.1.20:27850#{KEY}"), "K7QZ".into())));
        for (ip, port, code) in [
            ("0.0.0.0", "27850", access.as_str()),
            ("https://abc.trycloudflare.com", "443", access.as_str()),
            ("127.0.0.1", "0", access.as_str()),
            ("127.0.0.1", "65536", access.as_str()),
            ("127.0.0.1", "27850", "K7QZ"),
            ("127.0.0.1", "27850", "K7QZ#bad"),
        ] {
            assert_eq!(direct_invite(ip, port, code), None);
        }
    }

    #[test]
    fn copied_direct_details_fill_all_three_values() {
        let message = format!("IP: 192.168.1.20 Port: 27850 Code: K7QZ#{KEY}");
        assert_eq!(split_direct_share(&message), Some(("192.168.1.20", "27850", &message[message.find("K7QZ").unwrap()..])));
        assert_eq!(split_shared(&message), (Some(format!("192.168.1.20:27850#{KEY}")), Some("K7QZ".into())));
        assert!(!is_invitation(&format!("K7QZ#{KEY}")));
        assert!(split_direct_share("IP: 192.168.1.20 Port: 27850 Code: K7QZ").is_none());
    }

    #[test]
    fn paste_fills_the_correct_form_without_putting_the_pin_in_the_address() -> Result<()> {
        let dir = tempfile::tempdir()?;
        settings(dir.path(), serde_json::json!({ "check_updates": false, "name": "Bob" }))?;
        let (mut app, ctx) = studio(dir.path(), None)?;
        app.enter_as(Role::Guest);
        frame(&mut app, &ctx, Vec::new());
        ctx.memory_mut(|m| m.request_focus(egui::Id::unique("entry-invitation")));
        app.entry.show_code = true;
        let access = format!("K7QZ#{KEY}");
        frame(&mut app, &ctx, vec![egui::Event::Paste(format!("IP: 192.168.1.20 Port: 34567 Code: {access}"))]);
        assert!(app.entry.direct && !app.entry.show_code);
        assert_eq!(app.entry.direct_ip, "192.168.1.20");
        assert_eq!(app.entry.direct_port, "34567");
        assert_eq!(app.entry.direct_access, access);
        assert!(app.invite_input.is_empty());
        let cloud = format!("https://quiet-sun.trycloudflare.com/dubline#{KEY}");
        ctx.memory_mut(|m| m.request_focus(egui::Id::unique("entry.direct.ip")));
        frame(&mut app, &ctx, vec![egui::Event::Paste(format!("{cloud}\r\nPIN: ABCD"))]);
        assert!(!app.entry.direct);
        assert_eq!(app.invite_input, cloud);
        assert_eq!(app.invite_code, "ABCD");
        ctx.memory_mut(|m| m.request_focus(egui::Id::unique("entry-invitation")));
        frame(&mut app, &ctx, vec![egui::Event::Paste(format!("studio-pc:27850#{KEY} PIN: 1234"))]);
        assert_eq!(app.invite_input, format!("studio-pc:27850#{KEY}"));
        assert_eq!(app.invite_code, "1234");
        assert!(app.task.is_none());
        Ok(())
    }

    /// The first text drawn as `target` in `shapes`.
    fn drawn(output: &egui::FullOutput, target: &str) -> Option<Rect> {
        output.shapes.iter().find_map(|shape| match &shape.shape {
            egui::Shape::Text(label) if label.galley.text() == target => Some(Rect::from_min_size(label.pos, label.galley.size())),
            _ => None,
        })
    }

    #[test]
    fn the_paste_button_replaces_an_old_invitation() -> Result<()> {
        let dir = tempfile::tempdir()?;
        settings(dir.path(), serde_json::json!({ "check_updates": false, "name": "Bob" }))?;
        let (mut app, ctx) = studio(dir.path(), None)?;
        app.enter_as(Role::Guest);
        app.invite_input = format!("https://old-room.trycloudflare.com#{KEY}");
        let pass = |app: &mut Studio, events: Vec<egui::Event>| {
            let input = egui::RawInput { screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(1440.0, 900.0))), events, ..Default::default() };
            let mut output = ctx.run_ui(input, |ui| app.interface(ui));
            output.textures_delta.clear();
            output
        };
        pass(&mut app, Vec::new());
        let output = pass(&mut app, Vec::new());
        let at = drawn(&output, app.prefs.locale.tr("entry.paste")).context("the Paste button")?.center();
        let button = |pressed| egui::Event::PointerButton { pos: at, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE };
        pass(&mut app, vec![egui::Event::PointerMoved(at), button(true)]);
        let output = pass(&mut app, vec![button(false)]);
        assert!(output.viewport_output.values().any(|view| view.commands.contains(&egui::ViewportCommand::RequestPaste)));
        // The window answers with the text on the clipboard.
        let new = format!("https://new-room.trycloudflare.com#{KEY}");
        pass(&mut app, vec![egui::Event::Paste(new.clone())]);
        pass(&mut app, Vec::new());
        assert_eq!(app.invite_input, new);
        Ok(())
    }

    #[test]
    fn punctuation_after_a_shared_pin_is_no_part_of_it() {
        let invite = format!("192.168.1.20:27850#{KEY}");
        for text in [format!("{invite} PIN: K7QZ9A."), format!("PIN: K7QZ9A, {invite}"), format!("({invite} PIN: K7QZ9A)")] {
            assert_eq!(split_shared(&text), (Some(invite.clone()), Some("K7QZ9A".into())), "{text}");
        }
    }

    #[test]
    fn the_last_room_is_named_by_its_address_without_the_key() {
        assert_eq!(invitation_host(&format!("192.168.1.20:27850#{KEY}")), "192.168.1.20:27850");
        assert_eq!(invitation_host(&format!("https://quiet-sun.trycloudflare.com#{KEY}")), "https://quiet-sun.trycloudflare.com");
        // A relay address is longer than a button: 39 characters and an ellipsis.
        let relay = format!("relay://relay.example:27851/0f6a2e43-7b3e-4a4b-8f20-9f3f0f1f2a3b#{KEY}");
        assert_eq!(invitation_host(&relay), "relay://relay.example:27851/0f6a2e43-7b…");
        assert_eq!(invitation_host(""), "");
    }

    #[test]
    fn join_errors_become_advice() {
        assert_eq!(join_problem("Invalid invitation code or nickname"), Some("entry.error.code"));
        assert_eq!(join_problem("Opening an encrypted room socket: connection refused"), Some("entry.error.unreachable"));
        assert_eq!(join_problem("Host address not found"), Some("entry.error.unreachable"));
        assert_eq!(join_problem("Enter the invitation provided by the host"), Some("entry.error.invitation"));
        assert_eq!(join_problem("Odd number of digits"), Some("entry.error.invitation"));
        assert_eq!(join_problem("You were removed from the room"), Some("entry.error.removed"));
        assert_eq!(join_problem("Too many wrong room codes. Try again in a few minutes"), Some("entry.error.throttled"));
        assert_eq!(join_problem("Something new"), None);
        for key in ["entry.error.code", "entry.error.unreachable", "entry.error.invitation", "entry.error.removed", "entry.error.throttled", "entry.error.nickname"] {
            assert_ne!(Locale::Ukrainian.tr(key), key);
        }
    }

    fn settings(dir: &Path, json: serde_json::Value) -> Result<()> {
        fs::create_dir_all(dir)?;
        fs::write(dir.join("settings.json"), json.to_string())?;
        Ok(())
    }

    fn studio(dir: &Path, open: Option<PathBuf>) -> Result<(Studio, Context)> {
        let ctx = Context::default();
        let app = Studio::new_at(ctx.clone(), "test".into(), open, dir.to_path_buf())?;
        Ok((app, ctx))
    }

    fn frame(app: &mut Studio, ctx: &Context, events: Vec<egui::Event>) {
        let input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(1440.0, 900.0))),
            events,
            ..Default::default()
        };
        ctx.run_ui(input, |ui| app.interface(ui)).textures_delta.clear();
    }

    fn key(app: &mut Studio, ctx: &Context, key: egui::Key) {
        frame(app, ctx, vec![egui::Event::Key { key, physical_key: None, pressed: true, repeat: false, modifiers: egui::Modifiers::NONE }]);
    }

    fn saved(dir: &Path) -> Result<serde_json::Value> {
        Ok(serde_json::from_slice::<serde_json::Value>(&fs::read(dir.join("settings.json"))?)?["start"].clone())
    }

    #[test]
    fn a_start_without_a_project_asks_host_or_guest_and_the_keyboard_answers() -> Result<()> {
        let dir = tempfile::tempdir()?;
        settings(dir.path(), serde_json::json!({ "check_updates": false, "locale": "english" }))?;
        let (mut app, ctx) = studio(dir.path(), None)?;
        assert!(app.launching);
        assert_eq!(app.entry.page, Page::Choose);
        frame(&mut app, &ctx, Vec::new());
        // The arrows move between the two cards; Enter goes on.
        // No card stands out until the keyboard picks one; Enter alone does nothing.
        assert_eq!(app.entry.focus, None);
        key(&mut app, &ctx, egui::Key::Enter);
        assert_eq!(app.entry.page, Page::Choose);
        key(&mut app, &ctx, egui::Key::ArrowRight);
        assert_eq!(app.entry.focus, Some(Role::Guest));
        key(&mut app, &ctx, egui::Key::ArrowLeft);
        key(&mut app, &ctx, egui::Key::Enter);
        assert_eq!(app.entry.page, Page::Host);
        assert_eq!(saved(dir.path())?["last"], "host");
        frame(&mut app, &ctx, Vec::new());
        // Back, then the guest card.
        app.back_to_choice();
        assert_eq!((app.entry.page, app.entry.focus), (Page::Choose, None));
        key(&mut app, &ctx, egui::Key::ArrowDown);
        key(&mut app, &ctx, egui::Key::Enter);
        assert_eq!(app.entry.page, Page::Guest);
        frame(&mut app, &ctx, Vec::new());
        assert_eq!(saved(dir.path())?, serde_json::json!({ "last": "guest", "always": null, "last_invite": "" }));
        // The next start asks again without picking a card for the person.
        let (app, _) = studio(dir.path(), None)?;
        assert_eq!((app.entry.page, app.entry.focus), (Page::Choose, None));
        Ok(())
    }

    #[test]
    fn always_starting_as_a_role_skips_the_choice_until_reset() -> Result<()> {
        let dir = tempfile::tempdir()?;
        settings(dir.path(), serde_json::json!({ "check_updates": false }))?;
        let (mut app, _) = studio(dir.path(), None)?;
        app.entry.remember = true;
        app.choose_role(Role::Guest);
        let (mut app, ctx) = studio(dir.path(), None)?;
        assert_eq!(app.entry.page, Page::Guest, "Straight to the guest screen");
        frame(&mut app, &ctx, Vec::new());
        // "I want to host instead" goes there this time only.
        app.enter_as(Role::Host);
        assert_eq!(app.prefs.start.always, Some(Role::Guest));
        // Back still reaches the choice; choosing without "always" forgets it.
        app.back_to_choice();
        assert!(app.entry.remember);
        app.entry.remember = false;
        app.choose_role(Role::Host);
        assert_eq!(app.prefs.start.always, None);
        let (app, _) = studio(dir.path(), None)?;
        assert_eq!(app.entry.page, Page::Choose);
        // An unreadable choice is no choice.
        settings(dir.path(), serde_json::json!({ "check_updates": false, "start": { "always": "director", "last": "guest" } }))?;
        let (app, _) = studio(dir.path(), None)?;
        assert_eq!(app.entry.page, Page::Choose);
        Ok(())
    }

    #[test]
    fn a_project_opened_from_outside_skips_the_start_screen() -> Result<()> {
        let dir = tempfile::tempdir()?;
        settings(dir.path(), serde_json::json!({ "check_updates": false, "start": { "always": "guest" } }))?;
        let project = dir.path().join("missing.dubline");
        let (app, _) = studio(dir.path(), Some(project))?;
        assert!(!app.launching, "The project opens without the start screen");
        Ok(())
    }

    #[test]
    fn the_role_pages_draw_and_lead_back() -> Result<()> {
        let dir = tempfile::tempdir()?;
        settings(dir.path(), serde_json::json!({ "check_updates": false, "locale": "english" }))?;
        let (mut app, ctx) = studio(dir.path(), None)?;
        for page in [Page::Choose, Page::Host, Page::Guest] {
            app.entry.page = page;
            frame(&mut app, &ctx, Vec::new());
        }
        // The guest screen offers the room joined last, without its PIN.
        app.prefs.start.last_invite = format!("10.0.0.2:27850#{KEY}");
        frame(&mut app, &ctx, Vec::new());
        // "I want to host instead" and the launcher's "Join as a guest instead".
        app.enter_as(Role::Host);
        frame(&mut app, &ctx, Vec::new());
        app.enter_as(Role::Guest);
        assert_eq!(app.entry.page, Page::Guest);
        Ok(())
    }

    #[test]
    fn direct_guest_form_joins_with_the_hosts_actual_port() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let host = Host::start(0, "Alice".into(), Scene::new("Studio".into()), Store::new(dir.path().join("host"))?)?;
        let data = dir.path().join("guest");
        settings(&data, serde_json::json!({ "check_updates": false, "name": "Bob" }))?;
        let (mut app, ctx) = studio(&data, None)?;
        app.enter_as(Role::Guest);
        app.entry.direct = true;
        app.entry.direct_ip = "127.0.0.1".into();
        app.entry.direct_port = host.port.to_string();
        app.entry.direct_access = format!("{}#{}", host.code, host.public_key);
        frame(&mut app, &ctx, Vec::new());
        app.submit_guest_form();
        let deadline = Instant::now() + Duration::from_secs(20);
        while app.task.is_some() && Instant::now() < deadline {
            app.process_events();
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(!app.launching && app.guest(), "{}", app.launch.error);
        assert_eq!(app.prefs.start.last_invite, host.invite("127.0.0.1"));
        assert!(!fs::read_to_string(data.join("settings.json"))?.contains(&host.code));
        app.leave_room();
        assert!(app.entry.direct_access.is_empty());
        Ok(())
    }

    /// Joins `host` through the guest screen's own path and waits for the answer.
    fn join(app: &mut Studio, host: &Host, code: &str) -> Result<()> {
        app.invite_input = host.invite("127.0.0.1");
        app.invite_code = code.into();
        app.join_room();
        let deadline = Instant::now() + Duration::from_secs(20);
        while app.task.is_some() && Instant::now() < deadline {
            app.process_events();
            std::thread::sleep(Duration::from_millis(10));
        }
        Ok(())
    }

    #[test]
    fn a_guest_joins_from_the_guest_screen_and_leaving_returns_there() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let mut scene = Scene::new("Studio".into());
        scene.roles = vec!["Hero".into()];
        let host = Host::start(0, "Alice".into(), scene, Store::new(dir.path().join("host"))?)?;
        let data = dir.path().join("guest");
        settings(&data, serde_json::json!({ "check_updates": false, "name": "Bob", "locale": "english" }))?;
        let (mut app, ctx) = studio(&data, None)?;
        app.enter_as(Role::Guest);
        // A wrong PIN is explained on the guest screen.
        join(&mut app, &host, "wrong")?;
        assert!(app.launching);
        assert_eq!(join_problem(&app.launch.error), Some("entry.error.code"), "{}", app.launch.error);
        frame(&mut app, &ctx, Vec::new());
        join(&mut app, &host, &host.code)?;
        assert!(!app.launching && app.guest(), "{}", app.launch.error);
        assert_eq!(app.prefs.start.last_invite, host.invite("127.0.0.1"), "The invitation is kept for next time");
        assert!(!fs::read_to_string(data.join("settings.json"))?.contains(&host.code), "The PIN is not");
        app.leave_room();
        assert!(app.launching);
        assert_eq!(app.entry.page, Page::Guest);
        assert!(app.invite_code.is_empty());
        frame(&mut app, &ctx, Vec::new());
        Ok(())
    }

    #[test]
    fn closing_a_hosted_room_returns_to_the_launcher() -> Result<()> {
        let dir = tempfile::tempdir()?;
        settings(dir.path(), serde_json::json!({ "check_updates": false, "name": "Ann" }))?;
        let (mut app, ctx) = studio(dir.path(), None)?;
        app.enter_as(Role::Host);
        app.port = 0;
        assert!(app.start_host());
        app.launching = false;
        frame(&mut app, &ctx, Vec::new());
        app.leave_room();
        assert!(app.launching);
        assert_eq!(app.entry.page, Page::Host);
        // A guest who came in through the launcher's own Join tab goes back there too.
        app.entry.page = Page::Host;
        app.return_after_room(true);
        assert_eq!(app.entry.page, Page::Host);
        app.entry.page = Page::Choose;
        app.return_after_room(true);
        assert_eq!(app.entry.page, Page::Guest);
        Ok(())
    }
}
