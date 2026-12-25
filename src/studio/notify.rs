//! Dubline in the notification area: hiding the window while the room, uploads and
//! exports carry on, and notifications for what needs the person meanwhile.
//!
//! While hidden the window is invisible, so eframe runs [`eframe::App::logic`] alone, on the
//! wake-ups background work already sends (room updates, finished jobs, the icon's clicks)
//! and on the room's one-second clock: nothing is drawn, no video is decoded, no waveform
//! or texture is made.
use super::*;
use crate::tray::{self, MenuEntry, Note, TrayEvent};

/// What a notification is about; each kind can be turned off on its own.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) enum Kind {
    /// `@nick` in the room chat.
    Mention,
    /// A retake requested for the person's line.
    Retake,
    /// The host started watching together.
    Watch,
    /// Someone paused the video for everyone.
    Pause,
    /// The cast was randomized and gave the person roles.
    Cast,
    /// A take of the person's was refused, or waits to be sent.
    Upload,
    /// An export, render, import or storage move finished or failed.
    Task,
    /// The connection to the room was lost or came back.
    Connection,
    /// The host removed the person from the room.
    Removed,
    /// A guest joined the room this person hosts.
    Joined,
    /// Any other chat message.
    Chat,
}

impl Kind {
    pub(super) const ALL: [Kind; 11] = [
        Kind::Mention,
        Kind::Retake,
        Kind::Watch,
        Kind::Pause,
        Kind::Cast,
        Kind::Upload,
        Kind::Task,
        Kind::Connection,
        Kind::Removed,
        Kind::Joined,
        Kind::Chat,
    ];

    /// Busy rooms would drown the person in these two, so they start off.
    fn default_on(self) -> bool {
        !matches!(self, Kind::Joined | Kind::Chat)
    }

    pub(super) fn label(self) -> &'static str {
        match self {
            Kind::Mention => "notify.kind.mention",
            Kind::Retake => "notify.kind.retake",
            Kind::Watch => "notify.kind.watch",
            Kind::Pause => "notify.kind.pause",
            Kind::Cast => "notify.kind.cast",
            Kind::Upload => "notify.kind.upload",
            Kind::Task => "notify.kind.task",
            Kind::Connection => "notify.kind.connection",
            Kind::Removed => "notify.kind.removed",
            Kind::Joined => "notify.kind.joined",
            Kind::Chat => "notify.kind.chat",
        }
    }

    /// The title of several notifications of this kind shown as one (`{n}`).
    fn summary(self) -> &'static str {
        match self {
            Kind::Mention => "notify.many.mention",
            Kind::Retake => "notify.many.retake",
            Kind::Joined => "notify.many.joined",
            Kind::Chat => "notify.many.chat",
            Kind::Upload => "notify.many.upload",
            Kind::Task => "notify.many.task",
            _ => "notify.many.other",
        }
    }

    /// The shortest time between two notifications of this kind: what arrives sooner is
    /// shown as one summary when the time is up.
    pub(super) fn cooldown(self) -> Duration {
        Duration::from_secs(match self {
            Kind::Chat => 60,
            Kind::Joined | Kind::Connection => 30,
            Kind::Mention | Kind::Retake => 10,
            _ => 5,
        })
    }
}

/// What the window's close button does.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) enum CloseAction {
    /// Closes Dubline.
    Quit,
    /// Hides Dubline in the notification area while a room is open, closes it otherwise.
    #[default]
    InRoom,
    /// Always hides Dubline in the notification area.
    Always,
}

/// How the window goes to the notification area.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub(super) struct TrayPrefs {
    pub close: CloseAction,
    /// The minimize button hides the window in the notification area.
    pub minimize: bool,
    /// Watch-together keeps playing while the window is hidden.
    pub watch_audio: bool,
    /// The first hiding explained where Dubline went.
    pub explained: bool,
}

impl Default for TrayPrefs {
    fn default() -> Self {
        Self { close: CloseAction::InRoom, minimize: false, watch_audio: false, explained: false }
    }
}

/// Which notifications show, and how.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub(super) struct NotifyPrefs {
    pub enabled: bool,
    /// Only while the window is hidden, minimized or behind another window.
    pub background_only: bool,
    pub sound: bool,
    /// Do not disturb until this time (epoch milliseconds): `u64::MAX` until turned off.
    pub quiet_until: u64,
    /// Kinds switched away from their default.
    pub kinds: BTreeMap<Kind, bool>,
}

impl Default for NotifyPrefs {
    fn default() -> Self {
        Self { enabled: true, background_only: true, sound: true, quiet_until: 0, kinds: BTreeMap::new() }
    }
}

impl NotifyPrefs {
    pub(super) fn wants(&self, kind: Kind) -> bool {
        self.enabled && self.kind_on(kind)
    }

    /// The switch of `kind`, whether notifications show at all or not.
    pub(super) fn kind_on(&self, kind: Kind) -> bool {
        self.kinds.get(&kind).copied().unwrap_or_else(|| kind.default_on())
    }

    pub(super) fn set(&mut self, kind: Kind, on: bool) {
        if on == kind.default_on() {
            self.kinds.remove(&kind);
        } else {
            self.kinds.insert(kind, on);
        }
    }

    /// Do not disturb is on at `now` (epoch milliseconds).
    pub(super) fn quiet(&self, now: u64) -> bool {
        self.quiet_until > now
    }
}

/// A choice of Do not disturb.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Quiet {
    Off,
    Hour,
    /// Until 8:00 local time.
    Morning,
    Manual,
}

impl Quiet {
    pub(super) const ALL: [Quiet; 4] = [Quiet::Off, Quiet::Hour, Quiet::Morning, Quiet::Manual];

    pub(super) fn label(self) -> &'static str {
        match self {
            Quiet::Off => "notify.dnd.off",
            Quiet::Hour => "notify.dnd.hour",
            Quiet::Morning => "notify.dnd.morning",
            Quiet::Manual => "notify.dnd.manual",
        }
    }

    /// When this choice made at `now` ends (epoch milliseconds), for a clock `offset`
    /// seconds ahead of UTC.
    pub(super) fn until(self, now: u64, offset: i64) -> u64 {
        match self {
            Quiet::Off => 0,
            Quiet::Hour => now + 3_600_000,
            Quiet::Manual => u64::MAX,
            Quiet::Morning => {
                const DAY: i64 = 86_400_000;
                let local = now as i64 + offset * 1000;
                let mut morning = local - local.rem_euclid(DAY) + 8 * 3_600_000;
                if morning <= local {
                    morning += DAY;
                }
                (morning - offset * 1000).max(0) as u64
            }
        }
    }

    /// The choice an end time stands for, as far as the menus show it.
    fn of(until: u64, now: u64) -> Quiet {
        if until == u64::MAX {
            Quiet::Manual
        } else if until <= now {
            Quiet::Off
        } else if until - now <= 3_600_000 {
            Quiet::Hour
        } else {
            Quiet::Morning
        }
    }
}

/// How much of Dubline the person sees.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Seen {
    /// The window is in front.
    Focused,
    /// Minimized or behind other windows.
    Background,
    /// Hidden in the notification area.
    Hidden,
}

/// Where a click on a notification leads.
#[derive(Clone, Debug, PartialEq)]
pub(super) enum Target {
    /// The chat, at the message with this time stamp.
    Chat(u64),
    /// The line, selected in the timeline and the inspector.
    Line(u64),
    /// The watch-together screening.
    Watch,
    /// The list of unsent takes.
    Unsent,
    /// The saved file, shown in Explorer.
    Reveal(PathBuf),
    /// The room and its connection.
    Room,
    /// Just the studio.
    Studio,
}

/// Something that may deserve a notification.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Attention {
    pub kind: Kind,
    pub title: String,
    pub body: String,
    pub target: Target,
}

/// A notification to show: `count` attentions of one kind, the latest in `attention`.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Delivery {
    pub attention: Attention,
    pub count: usize,
}

/// Decides which attentions become notifications: settings, Do not disturb, whether the
/// person is looking, and a pace per kind that folds bursts into one summary.
#[derive(Default)]
pub(super) struct Notifier {
    last: BTreeMap<Kind, Instant>,
    /// What arrived too soon after the last notification of its kind: count and latest.
    held: BTreeMap<Kind, (usize, Attention)>,
    /// Attentions since the person last looked, for the icon's badge.
    pub unread: usize,
}

impl Notifier {
    pub(super) fn offer(&mut self, prefs: &NotifyPrefs, seen: Seen, now_ms: u64, now: Instant, attention: Attention) -> Option<Delivery> {
        let kind = attention.kind;
        if !prefs.wants(kind) {
            return None;
        }
        if seen == Seen::Focused {
            // The studio shows it already.
            if prefs.background_only {
                return None;
            }
        } else {
            self.unread += 1;
        }
        if prefs.quiet(now_ms) {
            return None;
        }
        if self.last.get(&kind).is_some_and(|last| now.duration_since(*last) < kind.cooldown()) {
            let held = self.held.entry(kind).or_insert_with(|| (0, attention.clone()));
            held.0 += 1;
            held.1 = attention;
            return None;
        }
        self.last.insert(kind, now);
        Some(Delivery { attention, count: 1 })
    }

    /// Summaries of what was held back, once their kind may show again.
    pub(super) fn due(&mut self, prefs: &NotifyPrefs, seen: Seen, now_ms: u64, now: Instant) -> Vec<Delivery> {
        let ready: Vec<Kind> = self
            .held
            .keys()
            .copied()
            .filter(|kind| self.last.get(kind).is_none_or(|last| now.duration_since(*last) >= kind.cooldown()))
            .collect();
        let mut out = Vec::new();
        for kind in ready {
            let Some((count, attention)) = self.held.remove(&kind) else { continue };
            if !prefs.wants(kind) || prefs.quiet(now_ms) || (seen == Seen::Focused && prefs.background_only) {
                continue;
            }
            self.last.insert(kind, now);
            out.push(Delivery { attention, count });
        }
        out
    }

    /// How long until the next summary may show.
    pub(super) fn next_due(&self, now: Instant) -> Option<Duration> {
        self.held
            .keys()
            .filter_map(|kind| self.last.get(kind).map(|last| kind.cooldown().saturating_sub(now.duration_since(*last))))
            .min()
    }

    /// The person looked at the studio: nothing is unread, and nothing held back is news.
    pub(super) fn seen(&mut self) {
        self.unread = 0;
        self.held.clear();
    }
}

/// Whether chat `text` by someone else mentions `me`: `@nick`, in any letter case and
/// followed by anything but a letter or digit. When `@` starts the name of another
/// participant that begins with `me` ("@Ann Lee" with "Ann" in the room), the longer name
/// wins. `@all` and `@everyone` count when `broadcast` (the author hosts or moderates).
pub(super) fn mentions(text: &str, me: &str, others: &[&str], broadcast: bool) -> bool {
    let me = me.trim();
    if me.is_empty() {
        return false;
    }
    let word = |c: char| c.is_alphanumeric() || c == '_';
    let mut previous: Option<char> = None;
    for (at, c) in text.char_indices() {
        if c == '@' && !previous.is_some_and(word) {
            let rest = &text[at + 1..];
            // The longest name the text spells out after `@`.
            let names = std::iter::once((me, true)).chain(others.iter().map(|name| (name.trim(), false)));
            let best = names
                .filter_map(|(name, mine)| matched(rest, name).filter(|len| !rest[*len..].starts_with(word)).map(|len| (len, mine)))
                .max_by_key(|(len, mine)| (*len, *mine));
            if best.is_some_and(|(_, mine)| mine) {
                return true;
            }
            if broadcast && best.is_none() {
                for everyone in ["all", "everyone", "все", "всі"] {
                    if matched(rest, everyone).is_some_and(|len| !rest[len..].starts_with(word)) {
                        return true;
                    }
                }
            }
        }
        previous = Some(c);
    }
    false
}

/// The bytes of `text` that spell `name` from its start, ignoring letter case.
fn matched(text: &str, name: &str) -> Option<usize> {
    if name.is_empty() {
        return None;
    }
    let mut chars = text.char_indices();
    for expected in name.chars() {
        let (_, actual) = chars.next()?;
        if !actual.to_lowercase().eq(expected.to_lowercase()) {
            return None;
        }
    }
    Some(chars.next().map_or(text.len(), |(at, _)| at))
}

/// Menu entries of the icon.
mod menu {
    pub const TOGGLE: u32 = 1;
    pub const QUIET: u32 = 10;
    pub const LEAVE: u32 = 20;
    pub const SETTINGS: u32 = 21;
    pub const QUIT: u32 = 30;
}

/// The studio's notification area and notifications.
#[derive(Default)]
pub(super) struct Background {
    /// The icon; `None` until the window exists, and where there is no notification area.
    pub port: Option<Box<dyn tray::Port + Send>>,
    started: bool,
    pub hidden: bool,
    /// The video decoder was let go while hidden.
    pub video_suspended: bool,
    /// The person chose Quit: closing must not hide again.
    pub quitting: bool,
    pub notifier: Notifier,
    /// Where the latest notification leads.
    pub target: Option<Target>,
    shown: Option<tray::State>,
    /// The chat message to scroll to and highlight, until when.
    pub chat_focus: Option<(u64, Instant)>,
    /// The chat was scrolled to that message already.
    pub chat_scrolled: bool,
    /// The connection loss was notified, so its return is news too.
    pub(super) lost: bool,
    /// When to give unused memory back after hiding.
    trim_after: Option<Instant>,
    /// The task running last: what it does and the file it writes.
    task: Option<(String, Option<PathBuf>)>,
}

impl Studio {
    /// Notification area work of every logic pass, drawn or not.
    pub(super) fn background_logic(&mut self, ctx: &Context, frame: &eframe::Frame) {
        // Only a real window gets an icon: headless runs and tests have none.
        if !self.background.started && self.background.port.is_none() {
            self.background.started = true;
            use raw_window_handle::HasWindowHandle;
            #[cfg(windows)]
            if frame.window_handle().is_ok() {
                let wake = ctx.clone();
                match tray::Tray::start(move || wake.request_repaint()) {
                    Ok(icon) => self.background.port = Some(Box::new(icon)),
                    Err(error) => eprintln!("Notification area: {error:#}"),
                }
            }
            #[cfg(not(windows))]
            let _ = frame.window_handle();
        }
        let was_hidden = self.background.hidden;
        let events = self.background.port.as_mut().map(|port| port.events()).unwrap_or_default();
        for event in events {
            match event {
                TrayEvent::Activate => self.restore_window(),
                TrayEvent::NoteClicked => {
                    let target = self.background.target.clone().unwrap_or(Target::Studio);
                    self.open_target(target);
                }
                TrayEvent::Menu(id) => self.tray_command(id),
            }
        }
        let seen = self.seen(ctx);
        if seen == Seen::Focused {
            if self.prefs.notifications.background_only {
                self.background.notifier.seen();
            } else {
                // Notifications are wanted in front too, so what a pause holds back still comes.
                self.background.notifier.unread = 0;
            }
        }
        // A window an event above brought back still counts as minimized in this pass.
        if self.prefs.tray.minimize
            && !was_hidden
            && !self.background.hidden
            && self.background.port.is_some()
            && ctx.input(|input| input.viewport().minimized.unwrap_or(false))
        {
            self.hide_to_tray();
        }
        let now = Instant::now();
        for delivery in self.background.notifier.due(&self.prefs.notifications, seen, model::timestamp_ms(), now) {
            self.deliver(delivery);
        }
        if let Some(wait) = self.background.notifier.next_due(now) {
            ctx.request_repaint_after(wait.max(Duration::from_millis(200)));
        }
        if self.background.chat_focus.is_some_and(|(_, until)| until < now) {
            self.background.chat_focus = None;
        }
        // Once the window is gone and its last frame let go.
        if self.background.trim_after.is_some_and(|at| at <= now) {
            self.background.trim_after = None;
            if self.background.hidden {
                crate::shell::trim_memory();
            }
        }
    }

    /// Brings the icon up to date with what the pass changed.
    pub(super) fn sync_tray(&mut self) {
        let state = self.tray_state();
        if self.background.shown.as_ref() != Some(&state)
            && let Some(port) = &mut self.background.port
        {
            port.show(&state);
            self.background.shown = Some(state);
        }
    }

    /// Whether the person sees the studio now.
    pub(super) fn seen(&self, ctx: &Context) -> Seen {
        if self.background.hidden {
            return Seen::Hidden;
        }
        let (focused, minimized) =
            ctx.input(|input| (input.viewport().focused.unwrap_or(input.raw.focused), input.viewport().minimized.unwrap_or(false)));
        if focused && !minimized { Seen::Focused } else { Seen::Background }
    }

    /// Offers `attention` to the person: a notification, or a count on the icon only.
    pub(super) fn attend(&mut self, attention: Attention) {
        let seen = self.seen(&self.ctx.clone());
        // In front, a mention shows in the studio when the chat is closed.
        if let (Kind::Mention, Seen::Focused, Target::Chat(stamp)) = (attention.kind, seen, &attention.target)
            && !self.prefs.layout.chat
        {
            let lang = self.prefs.locale;
            self.overlays.toast_chat(format!("{}: {}", attention.title, attention.body), lang.tr("notify.openChat").into(), *stamp);
        }
        if let Some(delivery) =
            self.background.notifier.offer(&self.prefs.notifications, seen, model::timestamp_ms(), Instant::now(), attention)
        {
            self.deliver(delivery);
        }
        if let Some(wait) = self.background.notifier.next_due(Instant::now()) {
            self.ctx.request_repaint_after(wait.max(Duration::from_millis(200)));
        }
    }

    fn deliver(&mut self, delivery: Delivery) {
        let lang = self.prefs.locale;
        let Delivery { attention, count } = delivery;
        let title = if count > 1 { lang.tf(attention.kind.summary(), &[("n", &count)]) } else { attention.title };
        let note = Note { title, body: attention.body, sound: self.prefs.notifications.sound };
        self.background.target = Some(attention.target);
        match &mut self.background.port {
            Some(port) => port.notify(&note),
            // No notification area: the taskbar button is all there is.
            None => crate::shell::flash(),
        }
    }

    /// Notices what a room update brings for this participant, before the studio takes it.
    pub(super) fn notice_room(&mut self, snapshot: &Snapshot) {
        // The first update of a visit brings everything at once.
        if self.participants.is_empty() {
            return;
        }
        let lang = self.prefs.locale;
        let me = self.prefs.name.trim().to_owned();
        let mut found = Vec::new();
        let newest = self.messages.iter().map(|message| message.stamp).max().unwrap_or(0);
        let host = snapshot.participants.first();
        let others: Vec<&str> = snapshot.participants.iter().map(String::as_str).filter(|name| name.trim() != me).collect();
        for message in snapshot.chat.iter().filter(|message| message.stamp > newest) {
            match &message.system {
                None if message.author.trim() != me => {
                    let broadcast = host == Some(&message.author) || snapshot.moderators.contains(&message.author);
                    let text: String = message.text.chars().take(200).collect();
                    found.push(if mentions(&message.text, &me, &others, broadcast) {
                        Attention {
                            kind: Kind::Mention,
                            title: lang.tf("notify.mention", &[("name", &message.author)]),
                            body: text,
                            target: Target::Chat(message.stamp),
                        }
                    } else {
                        Attention { kind: Kind::Chat, title: message.author.clone(), body: text, target: Target::Chat(message.stamp) }
                    });
                }
                Some(key) if key == "system.randomCast" && message.params.get("nick").is_none_or(|nick| nick.trim() != me) => {
                    let roles: Vec<&str> =
                        snapshot.scene.role_claims.iter().filter(|(_, who)| who.trim() == me).map(|(role, _)| role.as_str()).collect();
                    if !roles.is_empty() {
                        let by = message.params.get("nick").cloned().unwrap_or_default();
                        found.push(Attention {
                            kind: Kind::Cast,
                            title: lang.tf("notify.cast", &[("name", &by)]),
                            body: lang.tf("notify.castRoles", &[("roles", &roles.join(", "))]),
                            target: Target::Studio,
                        });
                    }
                }
                _ => {}
            }
        }
        let signals = &snapshot.signals;
        if self.pause_serial.is_some_and(|serial| serial != signals.pause) && signals.pause_by.trim() != me {
            found.push(Attention {
                kind: Kind::Pause,
                title: lang.tf("notify.pause", &[("name", &signals.pause_by)]),
                body: lang.tr("notify.pauseBody").into(),
                target: Target::Studio,
            });
        }
        if let Some(watch) = &signals.watch
            && self.watch.as_ref().map(|watch| watch.serial) != Some(watch.serial)
            && watch.by.trim() != me
        {
            found.push(Attention {
                kind: Kind::Watch,
                title: lang.tf("notify.watch", &[("name", &watch.by)]),
                body: lang.tr("notify.watchBody").into(),
                target: Target::Watch,
            });
        }
        let seen = self.notice_serial;
        for notice in signals.notices.iter().filter(|notice| seen.is_some_and(|seen| notice.serial > seen) && notice.to.trim() == me) {
            let (role, number) = self
                .scene
                .lines
                .iter()
                .find(|line| line.id == notice.line)
                .map(|line| (line.character.clone(), self.line_numbers().get(&line.id).copied().unwrap_or(0)))
                .unwrap_or_default();
            found.push(Attention {
                kind: Kind::Retake,
                title: lang.tf("notify.retake", &[("name", &notice.by)]),
                body: lang.tf("retake.notice", &[("by", &notice.by), ("id", &number), ("role", &role), ("comment", &notice.comment)]),
                target: Target::Line(notice.line),
            });
        }
        if self.session.host().is_some() {
            for name in snapshot.participants.iter().filter(|name| name.trim() != me && !self.participants.contains(name)) {
                found.push(Attention {
                    kind: Kind::Joined,
                    title: lang.tf("notify.joined", &[("name", name)]),
                    body: lang.tf("notify.online", &[("n", &snapshot.participants.len())]),
                    target: Target::Room,
                });
            }
        }
        for attention in found {
            self.attend(attention);
        }
    }

    /// The connection to the room went away (after a few failed tries).
    pub(super) fn notice_lost(&mut self) {
        self.background.lost = true;
        let lang = self.prefs.locale;
        self.attend(Attention {
            kind: Kind::Connection,
            title: lang.tr("notify.lost").into(),
            body: lang.tr("conn.lost").into(),
            target: Target::Room,
        });
    }

    /// The connection is back.
    pub(super) fn notice_restored(&mut self) {
        if std::mem::take(&mut self.background.lost) {
            let lang = self.prefs.locale;
            self.attend(Attention {
                kind: Kind::Connection,
                title: lang.tr("notify.restored").into(),
                body: lang.tr("conn.restored").into(),
                target: Target::Room,
            });
        }
    }

    /// The host removed this participant: the room is left.
    pub(super) fn removed_from_room(&mut self) {
        self.removed = true;
        self.leave_room();
        let lang = self.prefs.locale;
        self.attend(Attention {
            kind: Kind::Removed,
            title: lang.tr("kicked.title").into(),
            body: lang.tr("kicked.help").into(),
            target: Target::Room,
        });
    }

    /// A take of this participant's needs a decision or waits to be sent.
    pub(super) fn notice_upload(&mut self, refused: Option<&str>) {
        let lang = self.prefs.locale;
        let (title, body) = match refused {
            Some(reason) => (lang.tr("notify.uploadRefused").to_owned(), reason.chars().take(200).collect()),
            None => (lang.tr("notify.uploadWaiting").to_owned(), lang.tr("notify.uploadWaitingBody").to_owned()),
        };
        self.attend(Attention { kind: Kind::Upload, title, body, target: Target::Unsent });
    }

    /// Notices a task that just ended, with its outcome in the status line.
    pub(super) fn notice_task(&mut self) {
        let lang = self.prefs.locale;
        match (&self.task, &self.background.task) {
            (Some(task), _) => {
                let label = task.description.text(lang);
                let output = task.output.clone();
                self.background.task = Some((label, output));
            }
            (None, Some(_)) => {
                let Some((label, output)) = self.background.task.take() else { return };
                let failed = self.error;
                let title = lang.tf(if failed { "notify.taskFailed" } else { "notify.taskDone" }, &[("task", &label.trim_end_matches('…'))]);
                let target = match output {
                    Some(path) if !failed && path.exists() => Target::Reveal(path),
                    _ => Target::Studio,
                };
                let body = self.status.chars().take(200).collect();
                self.attend(Attention { kind: Kind::Task, title, body, target });
            }
            (None, None) => {}
        }
    }

    /// Hides the window in the notification area. A recording in progress ends first and
    /// keeps its take; local playback stops unless a screening may go on (Settings).
    pub(super) fn hide_to_tray(&mut self) {
        if self.background.hidden {
            return;
        }
        let lang = self.prefs.locale;
        if self.background.port.is_none() {
            self.overlays.toast(lang.tr("tray.unavailable"));
            return;
        }
        if self.recording.is_some() {
            self.stop_recording();
        }
        // A clip gesture ends with the window; a gain set with the wheel is kept.
        self.free_view.gesture = None;
        self.commit_wheel_gain(true);
        // The audio setup lets its microphone and output go until the window returns.
        self.setup.release();
        if !(self.watching() && self.prefs.tray.watch_audio) {
            self.stop();
        }
        self.background.hidden = true;
        // The decoder and the frame on the GPU are made again when the window returns.
        self.preview.load(None);
        self.texture = None;
        self.uploaded = None;
        if let Some(display) = &mut self.display {
            display.clear();
        }
        self.background.video_suspended = true;
        self.save_pending(true);
        self.ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
        self.background.trim_after = Some(Instant::now() + Duration::from_secs(2));
        self.ctx.request_repaint_after(Duration::from_secs(2));
        if !self.prefs.tray.explained {
            self.prefs.tray.explained = true;
            let _ = self.save_prefs();
            let note = Note { title: lang.tr("tray.explainedTitle").into(), body: lang.tr("tray.explained").into(), sound: false };
            if let Some(port) = &mut self.background.port {
                port.notify(&note);
            }
            self.background.target = Some(Target::Studio);
        }
    }

    /// Brings the window back from the notification area, the taskbar or behind others.
    pub(super) fn restore_window(&mut self) {
        if std::mem::take(&mut self.background.hidden) {
            self.ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
        }
        if std::mem::take(&mut self.background.video_suspended) {
            let path = self.scene.media.video.as_deref().and_then(|key| self.store.path(key).ok());
            self.preview.load(self.local_video.clone().or(path));
            self.preview.request(self.transport.position);
        }
        self.ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
        self.ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
        self.ctx.request_repaint();
    }

    /// Opens what a notification is about.
    pub(super) fn open_target(&mut self, target: Target) {
        self.restore_window();
        match target {
            Target::Chat(stamp) => {
                if !self.local() && !self.prefs.layout.chat {
                    self.prefs.layout.chat = true;
                    let _ = self.save_prefs();
                }
                self.background.chat_focus = Some((stamp, Instant::now() + Duration::from_secs(4)));
                self.background.chat_scrolled = false;
                self.ctx.request_repaint_after(Duration::from_millis(4_100));
            }
            Target::Line(id) => {
                if self.scene.lines.iter().any(|line| line.id == id) {
                    self.overlays.toast = None;
                    self.reveal_line(id);
                }
            }
            Target::Unsent => self.unsent_open = true,
            Target::Reveal(path) => crate::desktop::reveal(&path),
            Target::Watch | Target::Room | Target::Studio => {}
        }
    }

    /// Whether the close button hides the window instead of closing Dubline.
    pub(super) fn close_hides(&self) -> bool {
        self.background.port.is_some()
            && match self.prefs.tray.close {
                CloseAction::Quit => false,
                CloseAction::InRoom => !self.local(),
                CloseAction::Always => true,
            }
    }

    /// Sets Do not disturb.
    pub(super) fn set_quiet(&mut self, quiet: Quiet) {
        self.prefs.notifications.quiet_until = quiet.until(model::timestamp_ms(), panels::local_offset());
        let _ = self.save_prefs();
    }

    /// The Do not disturb choice in effect now.
    pub(super) fn quiet_choice(&self) -> Quiet {
        Quiet::of(self.prefs.notifications.quiet_until, model::timestamp_ms())
    }

    /// When Do not disturb ends, as `hh:mm` local time (also for a later day).
    pub(super) fn quiet_end(&self) -> Option<String> {
        let until = self.prefs.notifications.quiet_until;
        (until != u64::MAX && until > model::timestamp_ms()).then(|| local_date(until).split(' ').nth(1).unwrap_or_default().to_owned())
    }

    fn tray_command(&mut self, id: u32) {
        match id {
            menu::TOGGLE => {
                if self.background.hidden {
                    self.restore_window();
                } else {
                    self.hide_to_tray();
                }
            }
            id if (menu::QUIET..menu::QUIET + Quiet::ALL.len() as u32).contains(&id) => {
                self.set_quiet(Quiet::ALL[(id - menu::QUIET) as usize]);
            }
            menu::LEAVE => {
                self.restore_window();
                self.window = Window::Room;
            }
            menu::SETTINGS => {
                self.restore_window();
                self.open_notification_settings();
            }
            menu::QUIT => {
                // Unsent work still asks first, in the window.
                self.background.quitting = true;
                self.ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                self.ctx.request_repaint();
            }
            _ => {}
        }
    }

    /// Shows a sample notification, whatever Do not disturb says.
    pub(super) fn test_notification(&mut self) {
        let lang = self.prefs.locale;
        let note = Note { title: lang.tr("notify.testTitle").into(), body: lang.tr("notify.testBody").into(), sound: self.prefs.notifications.sound };
        if let Some(port) = &mut self.background.port {
            port.notify(&note);
            self.background.target = Some(Target::Studio);
        }
    }

    /// Opens Settings at the notifications.
    pub(super) fn open_notification_settings(&mut self) {
        self.refresh_devices();
        self.dialogs.nickname = self.prefs.name.clone();
        self.dialogs.open_notifications();
        self.window = Window::Settings;
    }

    /// One line on the room: where, how many and the connection.
    fn room_status(&self) -> String {
        let lang = self.prefs.locale;
        let online = self.participants.len().max(1);
        if self.session.host().is_some() {
            lang.tf("notify.status.hosting", &[("n", &online)])
        } else if self.guest() {
            let host = self.participants.first().cloned().unwrap_or_default();
            if self.offline > 0 {
                lang.tf("notify.status.reconnecting", &[("name", &host)])
            } else {
                lang.tf("notify.status.guest", &[("name", &host), ("n", &online)])
            }
        } else {
            lang.tr("notify.status.alone").into()
        }
    }

    /// The icon's tooltip, badge and menu as they should be now.
    fn tray_state(&self) -> tray::State {
        let lang = self.prefs.locale;
        let status = self.room_status();
        let mut tooltip = format!("Dubline 2 · {status}");
        if let Some(task) = &self.task {
            tooltip.push_str(&format!("\n{} {}%", task.description.text(lang), (task.progress * 100.0).round()));
        }
        let unread = self.background.notifier.unread;
        if unread > 0 {
            tooltip.push('\n');
            tooltip.push_str(&lang.tf("notify.unread", &[("n", &unread)]));
        }
        let quiet = self.quiet_choice();
        if quiet != Quiet::Off {
            tooltip.push('\n');
            tooltip.push_str(&match self.quiet_end() {
                Some(time) => lang.tf("notify.dndUntil", &[("time", &time)]),
                None => lang.tr("notify.dndOn").to_owned(),
            });
        }
        let mut toggle = MenuEntry::item(menu::TOGGLE, lang.tr(if self.background.hidden { "tray.open" } else { "tray.hide" }));
        toggle.default = true;
        let mut status_entry = MenuEntry::item(0, status);
        status_entry.enabled = false;
        let quiet_menu = MenuEntry {
            label: lang.tr("notify.dnd").into(),
            enabled: true,
            checked: quiet != Quiet::Off,
            children: Quiet::ALL
                .iter()
                .enumerate()
                .map(|(index, choice)| MenuEntry { checked: *choice == quiet, ..MenuEntry::item(menu::QUIET + index as u32, lang.tr(choice.label())) })
                .collect(),
            ..MenuEntry::default()
        };
        let mut entries = vec![toggle, status_entry, MenuEntry::separator(), quiet_menu, MenuEntry::item(menu::SETTINGS, lang.tr("tray.settings"))];
        if !self.local() {
            let leave = if self.guest() { "tray.leaveRoom" } else { "tray.closeRoom" };
            entries.push(MenuEntry::item(menu::LEAVE, lang.tr(leave)));
        }
        entries.push(MenuEntry::separator());
        entries.push(MenuEntry::item(menu::QUIT, lang.tr("tray.quit")));
        tray::State { tooltip, attention: unread > 0, menu: entries }
    }
}

#[cfg(test)]
mod window_tests;

#[cfg(test)]
mod tests {
    use super::*;

    fn attention(kind: Kind, title: &str) -> Attention {
        Attention { kind, title: title.into(), body: String::new(), target: Target::Studio }
    }

    #[test]
    fn mentions_need_the_whole_name_after_an_at_sign_in_any_case() {
        assert!(mentions("@Bob are you there?", "Bob", &[], false));
        assert!(mentions("hey @bob!", "Bob", &[], false));
        assert!(mentions("@BOB", "bob", &[], false));
        assert!(mentions("(@Bob)", "Bob", &[], false));
        assert!(!mentions("Bob, are you there?", "Bob", &[], false), "No @, no mention");
        assert!(!mentions("@Bobby", "Bob", &[], false), "Another word");
        assert!(!mentions("@Bob_2", "Bob", &[], false));
        assert!(!mentions("mail bob@bob.com", "bob", &[], false), "An address");
        assert!(!mentions("@", "Bob", &[], false));
        assert!(!mentions("anything", "  ", &[], false));
    }

    #[test]
    fn mentions_handle_unicode_names_and_spaces() {
        assert!(mentions("Привет, @аня, твоя реплика", "Аня", &[], false));
        assert!(mentions("@ÉLODIE.", "élodie", &[], false));
        assert!(!mentions("@Анька", "Аня", &[], false));
        assert!(mentions("ping @Ann Lee", "Ann Lee", &[], false));
        // The longer participant name wins; the shorter one still matches on its own.
        assert!(!mentions("ping @Ann Lee", "Ann", &["Ann Lee"], false));
        assert!(mentions("ping @Ann and @Ann Lee", "Ann", &["Ann Lee"], false));
        assert!(mentions("🎬@Bob", "Bob", &[], false), "An emoji is no word");
    }

    #[test]
    fn everyone_mentions_count_only_from_the_host_or_moderators() {
        assert!(mentions("@all ready?", "Bob", &[], true));
        assert!(mentions("@Все готовы?", "Bob", &[], true));
        assert!(!mentions("@all ready?", "Bob", &[], false));
        assert!(!mentions("@allison", "Bob", &[], true));
        // A participant called All is mentioned as such.
        assert!(!mentions("@all", "Bob", &["All"], true));
    }

    #[test]
    fn notifications_follow_settings_focus_and_do_not_disturb() {
        let prefs = NotifyPrefs::default();
        let now = Instant::now();
        let mut notifier = Notifier::default();
        // Looking at the studio: the studio shows it, nothing is unread.
        assert_eq!(notifier.offer(&prefs, Seen::Focused, 0, now, attention(Kind::Mention, "a")), None);
        assert_eq!(notifier.unread, 0);
        let shown = notifier.offer(&prefs, Seen::Hidden, 0, now, attention(Kind::Mention, "b"));
        assert_eq!(shown.map(|delivery| delivery.attention.title), Some("b".into()));
        assert_eq!(notifier.unread, 1);
        // Off by default: chat and joins.
        assert_eq!(notifier.offer(&prefs, Seen::Hidden, 0, now, attention(Kind::Chat, "c")), None);
        assert_eq!(notifier.unread, 1, "Kinds that are off do not count");
        let mut chat = prefs.clone();
        chat.set(Kind::Chat, true);
        assert!(notifier.offer(&chat, Seen::Background, 0, now, attention(Kind::Chat, "d")).is_some());
        // Everything off.
        let off = NotifyPrefs { enabled: false, ..chat.clone() };
        assert_eq!(notifier.offer(&off, Seen::Hidden, 0, now, attention(Kind::Retake, "e")), None);
        // Do not disturb: counted for the badge, not shown.
        let quiet = NotifyPrefs { quiet_until: 1_000, ..prefs.clone() };
        let unread = notifier.unread;
        assert_eq!(notifier.offer(&quiet, Seen::Hidden, 999, now, attention(Kind::Retake, "f")), None);
        assert_eq!(notifier.unread, unread + 1);
        assert!(notifier.offer(&quiet, Seen::Hidden, 1_000, now, attention(Kind::Retake, "g")).is_some(), "It ended");
        // Also in front when asked to.
        let always = NotifyPrefs { background_only: false, ..prefs.clone() };
        assert!(notifier.offer(&always, Seen::Focused, 0, now, attention(Kind::Watch, "h")).is_some());
        notifier.seen();
        assert_eq!(notifier.unread, 0);
    }

    #[test]
    fn bursts_become_one_summary_after_the_pause_of_their_kind() {
        let prefs = NotifyPrefs::default();
        let start = Instant::now();
        let mut notifier = Notifier::default();
        assert!(notifier.offer(&prefs, Seen::Hidden, 0, start, attention(Kind::Mention, "1")).is_some());
        for (index, title) in ["2", "3", "4"].iter().enumerate() {
            let at = start + Duration::from_secs(index as u64 + 1);
            assert_eq!(notifier.offer(&prefs, Seen::Hidden, 0, at, attention(Kind::Mention, title)), None);
        }
        // Another kind has its own pace.
        assert!(notifier.offer(&prefs, Seen::Hidden, 0, start, attention(Kind::Retake, "r")).is_some());
        assert!(notifier.due(&prefs, Seen::Hidden, 0, start + Duration::from_secs(5)).is_empty());
        assert_eq!(notifier.next_due(start + Duration::from_secs(4)), Some(Duration::from_secs(6)));
        let due = notifier.due(&prefs, Seen::Hidden, 0, start + Kind::Mention.cooldown());
        assert_eq!(due.len(), 1);
        assert_eq!((due[0].count, due[0].attention.title.as_str()), (3, "4"), "Counted, with the latest");
        assert!(notifier.due(&prefs, Seen::Hidden, 0, start + Duration::from_secs(60)).is_empty(), "Once");
        assert_eq!(notifier.next_due(start), None);
        // Held news the person saw in the studio is dropped.
        let later = start + Duration::from_secs(100);
        assert!(notifier.offer(&prefs, Seen::Hidden, 0, later, attention(Kind::Mention, "5")).is_some());
        assert_eq!(notifier.offer(&prefs, Seen::Hidden, 0, later, attention(Kind::Mention, "6")), None);
        notifier.seen();
        assert!(notifier.due(&prefs, Seen::Hidden, 0, later + Duration::from_secs(60)).is_empty());
    }

    #[test]
    fn held_news_stays_quiet_when_do_not_disturb_starts_meanwhile() {
        let start = Instant::now();
        let mut notifier = Notifier::default();
        let prefs = NotifyPrefs::default();
        notifier.offer(&prefs, Seen::Hidden, 0, start, attention(Kind::Upload, "1"));
        notifier.offer(&prefs, Seen::Hidden, 0, start, attention(Kind::Upload, "2"));
        let quiet = NotifyPrefs { quiet_until: u64::MAX, ..prefs };
        assert!(notifier.due(&quiet, Seen::Hidden, 10, start + Duration::from_secs(10)).is_empty());
    }

    #[test]
    fn do_not_disturb_ends_in_an_hour_tomorrow_morning_or_never() {
        let now = 1_700_000_000_000; // 2023-11-14 22:13:20 UTC
        assert_eq!(Quiet::Hour.until(now, 0), now + 3_600_000);
        assert_eq!(Quiet::Off.until(now, 0), 0);
        assert_eq!(Quiet::Manual.until(now, 0), u64::MAX);
        // 08:00 the next day in UTC, and in UTC+3 (01:13 local: this morning's 08:00).
        assert_eq!(Quiet::Morning.until(now, 0), 1_700_035_200_000);
        assert_eq!(Quiet::Morning.until(now, 3 * 3600), 1_700_024_400_000);
        assert_eq!(Quiet::of(Quiet::Hour.until(now, 0), now), Quiet::Hour);
        assert_eq!(Quiet::of(Quiet::Morning.until(now, 0), now), Quiet::Morning);
        assert_eq!(Quiet::of(u64::MAX, now), Quiet::Manual);
        assert_eq!(Quiet::of(now - 1, now), Quiet::Off);
    }

    #[test]
    fn kinds_keep_only_the_changes_from_their_defaults() -> Result<()> {
        let mut prefs = NotifyPrefs::default();
        assert!(prefs.wants(Kind::Mention) && !prefs.wants(Kind::Chat) && !prefs.wants(Kind::Joined));
        prefs.set(Kind::Chat, true);
        prefs.set(Kind::Mention, true);
        assert_eq!(prefs.kinds.len(), 1);
        let saved = serde_json::to_value(&prefs)?;
        assert_eq!(saved["kinds"], serde_json::json!({ "chat": true }));
        let read: NotifyPrefs = serde_json::from_value(serde_json::json!({ "kinds": { "mention": false }, "sound": false }))?;
        assert!(!read.wants(Kind::Mention) && read.enabled && !read.sound);
        Ok(())
    }
}
