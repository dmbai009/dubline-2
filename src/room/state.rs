//! The room as the host keeps it, without any networking: the scene and its trash, who is
//! in the room, and every rule for changing them. The host serves it to guests, and a
//! single player edits through the same rules as the room's host, so permissions,
//! validation and undo are identical alone and in rooms.
use super::{
    Edit, Error, Message, Notice, PEER_TTL, PeerHint, PeerInfo, PeerStatus, Presence, Saver, Signals, Snapshot, WATCH_COUNTDOWN_MS,
    WATCH_RATES, Watch,
    history::Change,
};
use crate::{
editor::{self, PresetOp, SceneOp},
    free::{self, FreeOp, FreeRecording},
    model::{Clip, EditorMode, Line, Scene, nickname, timestamp_ms},
    permissions,
    voice::Voice,
};
use anyhow::{Context, Result, bail, ensure};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::Arc;
use std::time::{Duration, Instant};
use uuid::Uuid;

pub(super) struct Peer {
    pub(super) author: String,
    /// The room protocol the guest joined with.
    pub(super) protocol: u16,
    pub(super) seen: Instant,
    pub(super) device: String,
    pub(super) ping: Option<u32>,
    pub(super) activity: Option<u8>,
}

/// Recently applied edits per device. Other participants must not evict
/// a disconnected guest's last operation before it can replay a lost reply.
const OPERATION_MEMORY: usize = 500;

/// Presence older than this is dropped, healing lost updates.
pub(super) const PRESENCE_TTL: Duration = Duration::from_secs(6);
const RECORDING_TTL: Duration = Duration::from_secs(900);

fn free_recording_ttl() -> Duration {
    Duration::from_secs_f64(free::MAX_RECORDING + 60.0)
}

/// Undo steps kept per author.
const HISTORY: usize = 40;

pub(super) const FAILURE_LIMIT: usize = 20;
pub(super) const FAILURE_WINDOW: Duration = Duration::from_secs(600);

pub struct State {
    pub(super) scene: Scene,
    pub(super) revision: u64,
    pub(super) host: String,
    pub(super) clients: BTreeMap<String, Peer>,
    pub(super) chat: VecDeque<Message>,
    /// Each author's undo and redo steps, newest last.
    pub(super) undo: BTreeMap<String, Vec<Change>>,
    pub(super) redo: BTreeMap<String, Vec<Change>>,
    pub(super) moderators: BTreeSet<String>,
    pub(super) signals: Signals,
    pub(super) trash: Vec<Line>,
    /// The highest line number the room has seen. A number is never given out again after
    /// an undo or a purge: a take sent late would land on another line.
    last_line: u64,
    pub(super) banned: BTreeSet<String>,
    pub(super) removed: BTreeSet<String>,
    pub(super) failures: VecDeque<Instant>,
    /// Devices that joined with the right code: wrong codes of others do not lock them out.
    pub(super) admitted: BTreeSet<String>,
    pub(super) recording: BTreeMap<String, (u64, Instant)>,
    /// Where participants record in a Free scene.
    pub(super) free_recording: BTreeMap<String, (FreeRecording, Instant)>,
    pub(super) presence: BTreeMap<String, (Presence, Instant)>,
    pub(super) sessions: Vec<crate::workspace::Entry>,
    pub(super) active_session: Option<String>,
    operations: VecDeque<(String, VecDeque<String>)>,
    /// Successful guest uploads by scene, line (None for Free), and upload id.
    /// Independent of undo, deletion, and take history pruning.
    uploads: VecDeque<(Option<String>, Option<u64>, String)>,
    /// Guests' peer servers: info, the address they connect from, and when reported.
    pub(super) peers_info: BTreeMap<String, (PeerInfo, Option<std::net::IpAddr>, Instant)>,
    /// Keeps the scene on disk before a take is acknowledged.
    pub(super) saver: Option<Saver>,
    /// Called when guests change the room, their presence or their status.
    pub(super) wake: Option<Arc<dyn Fn() + Send + Sync>>,
}

/// Whether two nicknames name the same participant: spaces around them and letter case do
/// not tell people apart.
pub(super) fn same_name(one: &str, other: &str) -> bool {
    one.trim().to_lowercase() == other.trim().to_lowercase()
}

/// The highest line number in a scene and its trash.
fn last_line(scene: &Scene, trash: &[Line]) -> u64 {
    scene.lines.iter().chain(trash).map(|line| line.id).max().unwrap_or(0)
}

/// Whether Edit mode opens this edit to participants who could not make it in Dub mode, or
/// only on what they own.
fn needs_editing(edit: &Edit) -> bool {
    match edit {
        Edit::PatchLines(_) => true,
        Edit::Scene(op) => !matches!(
            op,
            SceneOp::RoleEffects { .. } | SceneOp::RoleVoice { .. } | SceneOp::Preset(_) | SceneOp::AudioTracks { .. }
        ),
        _ => false,
    }
}

/// Fisher-Yates shuffle seeded from the operating system's UUID generator.
fn shuffle<T>(items: &mut [T]) {
    for index in (1..items.len()).rev() {
        let other = (Uuid::new_v4().as_u128() % (index as u128 + 1)) as usize;
        items.swap(index, other);
    }
}

impl State {
    /// A room of one: `host` alone with the scene and its trash.
    pub fn new(host: String, scene: Scene, trash: Vec<Line>) -> Self {
        Self {
            last_line: last_line(&scene, &trash),
            scene,
            revision: 1,
            host,
            clients: BTreeMap::new(),
            chat: VecDeque::new(),
            undo: BTreeMap::new(),
            redo: BTreeMap::new(),
            moderators: BTreeSet::new(),
            signals: Signals::default(),
            trash,
            banned: BTreeSet::new(),
            removed: BTreeSet::new(),
            failures: VecDeque::new(),
            admitted: BTreeSet::new(),
            recording: BTreeMap::new(),
            free_recording: BTreeMap::new(),
            presence: BTreeMap::new(),
            sessions: Vec::new(),
            active_session: None,
            operations: VecDeque::new(),
            uploads: VecDeque::new(),
            peers_info: BTreeMap::new(),
            saver: None,
            wake: None,
        }
    }

    pub fn scene(&self) -> &Scene {
        &self.scene
    }

    pub fn trash(&self) -> &[Line] {
        &self.trash
    }

    /// Changes with every change of the room.
    pub fn revision(&self) -> u64 {
        self.revision
    }

    pub fn can_undo(&self, author: &str) -> bool {
        self.undo.get(author).is_some_and(|steps| !steps.is_empty())
    }

    pub fn can_redo(&self, author: &str) -> bool {
        self.redo.get(author).is_some_and(|steps| !steps.is_empty())
    }

    /// Opens another scene: everyone's undo history belongs to the previous one, and so do
    /// a screening and the lines being recorded.
    pub fn replace(&mut self, scene: Scene, trash: Vec<Line>) -> Result<()> {
        scene.validate()?;
        crate::workspace::validate_trash(&trash)?;
        // Unnamed rooms also need a new identity for requests still in flight.
        // A library-backed host sets its actual id under the same lock.
        self.active_session = Some(Uuid::new_v4().to_string());
        self.last_line = self.last_line.max(last_line(&scene, &trash));
        self.scene = scene;
        self.trash = trash;
        self.undo.clear();
        self.redo.clear();
        self.recording.clear();
        self.free_recording.clear();
        self.presence.clear();
        // Guests that do not know Free scenes leave; joining again tells them to update.
        if self.scene.free() {
            let outdated: Vec<String> = self
                .clients
                .iter()
                .filter(|(_, peer)| peer.protocol < super::FREE_PROTOCOL)
                .map(|(token, _)| token.clone())
                .collect();
            for token in outdated {
                self.leave(&token);
            }
        }
        if self.signals.watch.take().is_some() {
            let host = self.host.clone();
            self.system("system.watchStop", &[("nick", &host)], format!("⏹ {host} stopped watch-together"));
        }
        self.revision += 1;
        Ok(())
    }

    /// Media that undo or redo can bring back into the scene.
    pub fn undo_assets(&self) -> BTreeSet<String> {
        self.undo.values().chain(self.redo.values()).flatten().flat_map(Change::assets).collect()
    }

    /// Moves an author's history to a new name.
    fn rename_history(&mut self, from: &str, to: &str) {
        for history in [&mut self.undo, &mut self.redo] {
            for change in history.values_mut().flatten() {
                change.rename(from, to);
            }
            if let Some(steps) = history.remove(from) {
                history.insert(to.to_owned(), steps);
            }
        }
    }

    /// Hides the recordings revealed so far, of everyone or of one participant (`whose`).
    fn hide_takes(&mut self, whose: Option<&str>) {
        // Previous takes can be listened to and restored as well.
        for line in self.scene.lines.iter_mut().chain(&mut self.trash) {
            super::history::hide_line(line, whose, |_| true);
        }
        for clip in self.scene.clips.iter_mut().filter(|clip| whose.is_none_or(|name| clip.recorded_by == name)) {
            clip.revealed = false;
        }
        // What is no longer in the room comes back hidden too when it is undone or redone.
        let takes: BTreeSet<(u64, String)> = self
            .scene
            .lines
            .iter()
            .chain(&self.trash)
            .flat_map(|line| std::iter::once(&line.take).chain(&line.take_history).filter_map(|take| Some((line.id, take.asset.clone()?))))
            .collect();
        let clips: BTreeSet<String> = self.scene.clips.iter().map(|clip| clip.id.clone()).collect();
        for change in self.undo.values_mut().chain(self.redo.values_mut()).flatten() {
            change.hide_absent(whose, &takes, &clips);
        }
    }

    fn forget_history(&mut self, author: &str) {
        self.undo.remove(author);
        self.redo.remove(author);
    }

    /// Applies `author`'s edit with the rules of the room (`host`: the author is its host).
    /// Edits of the scene become undo steps of their author.
    pub fn edit(&mut self, author: &str, edit: Edit, host: bool) -> Result<()> {
        match edit {
            Edit::UndoCaptionEdit => return self.step(author, false, host),
            Edit::Redo => return self.step(author, true, host),
            Edit::UpdateLine { expected, line } => return self.update_lines(author, vec![(expected, line)], host),
            Edit::UpdateLines(changes) => return self.update_lines(author, changes, host),
            _ => {}
        }
        let undoable = edit.undoable();
        let editing = permissions::editing(&self.scene) && needs_editing(&edit);
        self.change(author, undoable, editing, |state| state.apply(author, edit, host))
    }

    /// Runs `apply`; when `undoable`, what it changed becomes the author's undo step
    /// (`editing`: an edit that needed Edit mode).
    fn change(&mut self, author: &str, undoable: bool, editing: bool, apply: impl FnOnce(&mut Self) -> Result<()>) -> Result<()> {
        let before = undoable.then(|| (self.scene.clone(), self.trash.clone()));
        apply(self)?;
        if let Some((scene, trash)) = before {
            let mut change = Change::between(&scene, &trash, &self.scene, &self.trash)?;
            change.editing = editing;
            self.remember_change(author, change);
        }
        Ok(())
    }

    fn remember_change(&mut self, author: &str, change: Change) {
        if !change.is_empty() {
            let steps = self.undo.entry(author.to_owned()).or_default();
            if steps.len() == HISTORY {
                steps.remove(0);
            }
            steps.push(change);
            self.redo.remove(author);
        }
    }

    /// Undoes (or redoes) the author's latest step, if what it changed is still as it left it.
    fn step(&mut self, author: &str, redo: bool, host: bool) -> Result<()> {
        let from = if redo { &self.redo } else { &self.undo };
        let change = from.get(author).and_then(|steps| steps.last()).ok_or(Error::NothingToUndo)?;
        let (scene, trash, inverse) = change.reverted(&self.scene, &self.trash)?;
        self.check_history_locks(author, &scene)?;
        // Moderator controls remain protected even if access changed after the edit.
        ensure!(
            host || self.moderators.contains(author)
                || (scene.protect_timings == self.scene.protect_timings
                    && scene.editor_mode == self.scene.editor_mode
                    && scene.blind_mode == self.scene.blind_mode),
            "Only the host or a moderator can do this"
        );
        if !host && !self.moderators.contains(author) {
            self.check_history_rights(author, change.editing, &scene)?;
        }
        // Protected timings hold for undo too: no line may appear, leave or move.
        let timings = |scene: &Scene| scene.lines.iter().map(|line| (line.id, line.start.to_bits(), line.end.to_bits())).collect::<BTreeSet<_>>();
        ensure!(
            !(self.scene.protect_timings && scene.protect_timings) || timings(&self.scene) == timings(&scene),
            "Timings are protected"
        );
        (self.scene, self.trash) = (scene, trash);
        let (from, to) = if redo { (&mut self.redo, &mut self.undo) } else { (&mut self.undo, &mut self.redo) };
        from.get_mut(author).map(Vec::pop);
        let steps = to.entry(author.to_owned()).or_default();
        if steps.len() == HISTORY {
            steps.remove(0);
        }
        steps.push(inverse);
        self.revision += 1;
        Ok(())
    }

    /// Guests undo and redo only what the room lets them change now: its mode may have
    /// changed since the edit, and roles, lines and tracks may have new owners. What nobody
    /// holds any more, as after a reset of the claims, stays in the author's reach. A
    /// deletion stays undoable by whoever recorded or held what it brings back (`next`).
    fn check_history_rights(&self, author: &str, editing: bool, next: &Scene) -> Result<()> {
        if editing {
            ensure!(permissions::editing(&self.scene), "Switch to Edit mode first");
            return Ok(());
        }
        let now = &self.scene;
        let open = |holder: Option<&str>| holder.is_none_or(|name| name == author);
        let open_role = |role: &str| open(now.role_claims.get(role).map(String::as_str));
        let added = next.voice_presets.values().filter(|preset| !now.voice_presets.contains_key(&preset.id));
        let mut presets = now.voice_presets.values().filter(|preset| next.voice_presets.get(&preset.id) != Some(preset)).chain(added).peekable();
        if presets.peek().is_some() {
            // Deleting a preset also reaches the lines and roles of others that link it.
            ensure!(presets.all(|preset| preset.role.as_deref().map_or(preset.created_by == author, open_role)), Error::NotYours);
            return Ok(());
        }
        for role in now.role_effects.keys().chain(next.role_effects.keys()) {
            ensure!(now.role_effects.get(role) == next.role_effects.get(role) || open_role(role), Error::NotYours);
        }
        let lines: BTreeMap<u64, &Line> = now.lines.iter().map(|line| (line.id, line)).collect();
        for (old, new) in next.lines.iter().filter_map(|new| Some((*lines.get(&new.id)?, new))) {
            if old == new {
                continue;
            }
            let recast = old.character != new.character;
            let text = (&old.caption, old.start, old.end) != (&new.caption, new.start, new.end);
            let recording = (&old.take, &old.take_history, old.needs_retake, &old.retake_comment) != (&new.take, &new.take_history, new.needs_retake, &new.retake_comment);
            ensure!(
                (!recast || open(now.owner(old)) && open(next.owner(new)))
                    && (!text || permissions::editing(now) || open(now.owner(old)))
                    && (!recording || open(now.owner(old)) || permissions::can_edit_line(now, old, author, false) || permissions::can_edit_line(next, new, author, false)),
                Error::NotYours
            );
        }
        for old in &now.tracks {
            if let Some(new) = free::track(next, &old.id).filter(|new| *new != old) {
                ensure!(open(old.claimed_by.as_deref()) || free::can_edit_track(new, author, false), Error::NotYours);
            }
        }
        // Their own clip on a track of the timeline that nobody else holds.
        let open_clip = |scene: &Scene, clip: &Clip| {
            clip.recorded_by == author && free::track(scene, &clip.track).is_some_and(|track| track.deleted.is_none() && open(track.claimed_by.as_deref()))
        };
        let clips: BTreeMap<&str, &Clip> = now.clips.iter().map(|clip| (clip.id.as_str(), clip)).collect();
        let placed: BTreeMap<&str, &Clip> = next.clips.iter().map(|clip| (clip.id.as_str(), clip)).collect();
        for (id, old) in &clips {
            ensure!(placed.get(id) == Some(old) || open_clip(now, old), Error::NotYours);
        }
        for (id, new) in &placed {
            if clips.get(id) == Some(new) || open_clip(next, new) {
                continue;
            }
            match free::track(next, &new.track).and_then(|track| track.claimed_by.clone()).filter(|owner| owner != author) {
                Some(by) => bail!(Error::TrackClaimed { by }),
                None => bail!(Error::NotYours),
            }
        }
        Ok(())
    }

    /// Undo and redo must respect the same live locks as direct edits. Compare
    /// the result, since a role claim can affect lines outside the undo rows.
    fn check_history_locks(&self, author: &str, next: &Scene) -> Result<()> {
        let line = |id| next.lines.iter().find(|row| row.id == id);
        for (name, (id, at)) in &self.recording {
            if at.elapsed() >= RECORDING_TTL { continue; }
            if let Some(old) = self.scene.lines.iter().find(|row| row.id == *id) {
                ensure!(line(*id).is_some_and(|new| {
                    new.take.id == old.take.id && new.start == old.start && new.end == old.end
                        && new.character == old.character
                        && next.owner(new) == self.scene.owner(old)
                }), Error::Locked { by: name.clone() });
            }
        }
        for (name, (presence, at)) in &self.presence {
            if name == author || at.elapsed() >= PRESENCE_TTL { continue; }
            let busy = || Error::Locked { by: name.clone() };
            if self.scene.editor_mode == EditorMode::Edit {
                for id in &presence.editing {
                    if let Some(old) = self.scene.lines.iter().find(|row| row.id == *id) {
                        ensure!(line(*id).is_some_and(|new| new.caption == old.caption && new.character == old.character
                            && new.start == old.start && new.end == old.end), busy());
                    }
                }
            }
            for id in &presence.clips {
                ensure!(free::clip(&self.scene, id) == free::clip(next, id), busy());
            }
        }
        for (name, track) in self.free_recorders() {
            let old = free::track(&self.scene, &track);
            let new = free::track(next, &track);
            ensure!(new.is_some_and(|row| row.deleted.is_none() && row.claimed_by.as_ref() == old.and_then(|t| t.claimed_by.as_ref()))
                && free::clips_on(&self.scene, &track).eq(free::clips_on(next, &track)), Error::Locked { by: name });
        }
        Ok(())
    }

    /// Who else holds an edit lease on any of `ids` in Edit mode (`editor.locked`).
    pub(super) fn leased(&self, author: &str, ids: &[u64]) -> Result<()> {
        if self.scene.editor_mode != EditorMode::Edit {
            return Ok(());
        }
        for (name, (presence, at)) in &self.presence {
            if name != author && at.elapsed() < PRESENCE_TTL && presence.editing.iter().any(|id| ids.contains(id)) {
                bail!(Error::Locked { by: name.clone() });
            }
        }
        Ok(())
    }

    /// Who else holds an edit lease on any of the Free clips `ids` (in any mode).
    pub(super) fn leased_clips(&self, author: &str, ids: &[&str]) -> Result<()> {
        for (name, (presence, at)) in &self.presence {
            if name != author && at.elapsed() < PRESENCE_TTL && presence.clips.iter().any(|id| ids.contains(&id.as_str())) {
                bail!(Error::Locked { by: name.clone() });
            }
        }
        Ok(())
    }

    /// Participant → the Free track they record on now. A mark older than the longest
    /// recording was left behind (a crash) and counts no more.
    fn free_recorders(&self) -> BTreeMap<String, String> {
        self.free_recording
            .iter()
            .filter(|(_, (_, at))| at.elapsed() < free_recording_ttl())
            .map(|(name, (mark, _))| (name.clone(), mark.track.clone()))
            .collect()
    }

    /// Fresh presence of everyone except `author`.
    pub(super) fn presence_for(&mut self, author: &str) -> Vec<(String, Presence)> {
        self.presence.retain(|_, (_, at)| at.elapsed() < PRESENCE_TTL);
        self.presence
            .iter()
            .filter(|(name, _)| name.as_str() != author)
            .map(|(name, (presence, _))| (name.clone(), presence.clone()))
            .collect()
    }

    pub(super) fn system(&mut self, key: &str, params: &[(&str, &str)], text: String) {
        if self.chat.len() == 100 {
            self.chat.pop_front();
        }
        self.chat.push_back(Message {
            author: String::new(),
            text,
            stamp: timestamp_ms(),
            system: Some(key.into()),
            params: params
                .iter()
                .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
                .collect(),
        });
    }

    pub(super) fn online(&self) -> Vec<String> {
        let mut players = vec![self.host.clone()];
        for peer in self.clients.values() {
            if !players.contains(&peer.author) {
                players.push(peer.author.clone());
            }
        }
        players
    }

    pub(super) fn refresh_presence(&mut self) {
        // The guest can stay online after losing its "recording stopped" edit.
        // Expiry changes the snapshot, so publish it even when the room is idle.
        let marks = self.recording.len() + self.free_recording.len();
        self.recording.retain(|_, (_, at)| at.elapsed() < RECORDING_TTL);
        self.free_recording.retain(|_, (_, at)| at.elapsed() < free_recording_ttl());
        let expired = marks != self.recording.len() + self.free_recording.len();
        // Decide a peer's expiry once. Otherwise a second peer crossing the
        // timeout between two passes could disappear while leaving its locks.
        let mut gone = Vec::new();
        self.clients.retain(|_, peer| {
            if peer.seen.elapsed() < Duration::from_secs(60) {
                return true;
            }
            gone.push(peer.author.clone());
            false
        });
        if !gone.is_empty() {
            self.moderators
                .retain(|name| self.clients.values().any(|peer| &peer.author == name));
            for author in &gone {
                self.forget_marks(author);
                self.forget_history(author);
            }
        }
        if expired || !gone.is_empty() {
            self.revision += 1;
        }
    }

    /// Drops what a participant who left still showed: a line being recorded, an edit
    /// lease and the media it offered.
    pub(super) fn forget_marks(&mut self, author: &str) {
        self.recording.remove(author);
        self.free_recording.remove(author);
        self.presence.remove(author);
        self.peers_info.remove(author);
    }

    pub(super) fn authorize(&mut self, token: &str) -> Result<String> {
        ensure!(!self.removed.contains(token), Error::Removed);
        self.refresh_presence();
        self.admits(token)?;
        let peer = self
            .clients
            .get_mut(token)
            .ok_or(Error::Expired)?;
        peer.seen = Instant::now();
        Ok(peer.author.clone())
    }

    /// Refuses a guest whose protocol cannot show the room's scene (Free scenes need 6).
    pub(super) fn admits(&self, token: &str) -> Result<()> {
        let peer = self.clients.get(token).ok_or(Error::Expired)?;
        ensure!(
            peer.protocol >= super::FREE_PROTOCOL || !self.scene.free(),
            Error::Incompatible { host: env!("CARGO_PKG_VERSION").into() }
        );
        Ok(())
    }

    pub(super) fn snapshot(&mut self) -> Snapshot {
        self.refresh_presence();
        let mut participants = vec![self.host.clone()];
        participants.extend(self.clients.values().map(|peer| peer.author.clone()));
        Snapshot {
            version: env!("CARGO_PKG_VERSION").into(),
            revision: self.revision,
            scene: self.scene.clone(),
            participants,
            moderators: self.moderators.clone(),
            chat: self.chat.iter().cloned().collect(),
            signals: {
                let mut signals = self.signals.clone();
                signals.recording = self
                    .recording
                    .iter()
                    .map(|(name, (line, _))| (name.clone(), *line))
                    .collect();
                signals.free_recording = self
                    .free_recording
                    .iter()
                    .map(|(name, (mark, _))| (name.clone(), mark.clone()))
                    .collect();
                signals.banned = self.banned.len();
                signals.peers = self.peers();
                signals
            },
            trash: self.trash.clone(),
            sessions: self.sessions.clone(),
            active_session: self.active_session.clone(),
        }
    }

    /// Guests' current ping and download progress.
    pub(super) fn peers(&self) -> BTreeMap<String, PeerStatus> {
        self.clients
            .values()
            .map(|peer| (peer.author.clone(), PeerStatus { ping: peer.ping, activity: peer.activity }))
            .collect()
    }

    fn apply(&mut self, author: &str, edit: Edit, host: bool) -> Result<()> {
        let moderator = host || self.moderators.contains(author);
        match edit {
            Edit::Recording(line) => {
                match line {
                    Some(_) if self.scene.free() => bail!("This scene records on tracks"),
                    Some(id) => {
                        let line = self.scene.lines.iter().find(|line| line.id == id).ok_or(Error::LineUnavailable)?;
                        // Only whoever may record the line says so (`recording_status`).
                        if !host {
                            ensure!(self.scene.editor_mode == EditorMode::Dub, "Switch to Dub mode to record");
                            ensure!(permissions::owns(&self.scene, line, author), Error::NotOwner);
                        }
                        self.recording.insert(author.into(), (id, Instant::now()));
                    }
                    None => {
                        self.recording.remove(author);
                    }
                }
            }
            Edit::Rename(next) => {
                let next = next.trim().to_owned();
                ensure!(nickname(&next), "Enter a nickname from 1 to 16 characters");
                let taken = !same_name(&next, author)
                    && (same_name(&self.host, &next) || self.clients.values().any(|peer| same_name(&peer.author, &next)));
                ensure!(!taken, "That name is in use or the room is full");
                if host {
                    self.host = next.clone();
                } else {
                    for peer in self.clients.values_mut().filter(|peer| peer.author == author) {
                        peer.author = next.clone();
                    }
                }
                for owner in self.scene.role_claims.values_mut().filter(|owner| *owner == author) {
                    *owner = next.clone();
                }
                for line in self.scene.lines.iter_mut().chain(&mut self.trash) {
                    super::history::rename_line(line, author, &next);
                }
                for preset in self.scene.voice_presets.values_mut().filter(|preset| preset.created_by == author) {
                    preset.created_by = next.clone();
                }
                for notice in self.signals.notices.iter_mut().filter(|notice| notice.to == author) {
                    notice.to = next.clone();
                }
                if let Some(value) = self.scene.take_latency.remove(author) {
                    self.scene.take_latency.insert(next.clone(), value);
                }
                if let Some(value) = self.scene.noise_reduction.actors.remove(author) {
                    self.scene.noise_reduction.actors.insert(next.clone(), value);
                }
                if self.moderators.remove(author) {
                    self.moderators.insert(next.clone());
                }
                for name in self.scene.blind_players.iter_mut().filter(|name| *name == author) {
                    *name = next.clone();
                }
                if let Some(value) = self.recording.remove(author) {
                    self.recording.insert(next.clone(), value);
                }
                if let Some(value) = self.free_recording.remove(author) {
                    self.free_recording.insert(next.clone(), value);
                }
                // Free tracks stay held and clips stay owned under the new name.
                for track in self.scene.tracks.iter_mut().filter(|track| track.claimed_by.as_deref() == Some(author)) {
                    track.claimed_by = Some(next.clone());
                }
                for clip in self.scene.clips.iter_mut().filter(|clip| clip.recorded_by == author) {
                    clip.recorded_by = next.clone();
                }
                // An edit lease and offered media move with the name.
                if let Some(value) = self.presence.remove(author) {
                    self.presence.insert(next.clone(), value);
                }
                if let Some(value) = self.peers_info.remove(author) {
                    self.peers_info.insert(next.clone(), value);
                }
                self.rename_history(author, &next);
                self.system("system.renamed", &[("from", author), ("to", &next)], format!("{author} is now {next}"));
            }
            Edit::UnbanAll => {
                ensure!(host, "Only the host can let removed participants back");
                self.banned.clear();
            }
            Edit::BlindMode(enabled) => {
                ensure!(moderator, "Only the host or a moderator can do this");
                self.scene.blind_mode = enabled;
                if enabled {
                    self.hide_takes(None);
                }
            }
            Edit::BlindPreference(enabled) => {
                self.scene.blind_players.retain(|name| name != author);
                if enabled {
                    self.scene.blind_players.push(author.to_owned());
                    self.hide_takes(Some(author));
                }
            }
            Edit::RevealTakes => {
                ensure!(moderator, "Only the host or a moderator can do this");
                for line in self.scene.lines.iter_mut().filter(|line| line.take.asset.is_some()) {
                    line.take.blind_revealed = true;
                }
                for clip in &mut self.scene.clips {
                    clip.revealed = true;
                }
                self.system("system.takesRevealed", &[("nick", author)], format!("👁 {author} revealed the takes"));
            }
            Edit::Scene(op) => {
                let editing = self.scene.editor_mode == EditorMode::Edit;
                // Whether the operation is allowed in Edit mode (`true`) or in Dub mode.
                let allowed_in = |editing: bool| match &op {
                    SceneOp::CreateLine(_)
                    | SceneOp::DeleteLines(_)
                    | SceneOp::MoveTrack { .. }
                    | SceneOp::DeleteTrack { .. }
                    | SceneOp::RenameTrack { .. } => editing,
                    SceneOp::AssignRoles(_) => host,
                    SceneOp::AddTrack(_) => permissions::may_add_track(editing, host),
                    SceneOp::RestoreLines(_) => editing && moderator,
                    // `host_trash_purge`: moderators in Edit mode; the host at any time.
                    SceneOp::PurgeLines(_) => host || editing && moderator,
                    SceneOp::SetCharacter { ids, character } => {
                        editing
                            || moderator
                            || self.scene.role_claims.get(character).is_none_or(|owner| owner == author)
                            && ids.iter().all(|id| {
                                self.scene
                                    .lines
                                    .iter()
                                    .find(|line| line.id == *id)
                                    .is_some_and(|line| permissions::owns(&self.scene, line, author))
                            })
                    }
                    SceneOp::ProjectMix(_) => permissions::may_mix(editing, moderator),
                    SceneOp::RoleEffects { role, .. } | SceneOp::RoleVoice { role, .. } => {
                        crate::voice::can_edit_role(&self.scene, role, author, moderator)
                    }
                    SceneOp::Preset(preset) => match preset {
                        PresetOp::Create { .. } => true,
                        PresetOp::Rename { id, .. } | PresetOp::Delete { id } => self
                            .scene
                            .voice_presets
                            .get(id)
                            .is_some_and(|preset| crate::voice::can_edit_preset(&self.scene, preset, author, moderator, false)),
                        PresetOp::Update { id, .. } => self
                            .scene
                            .voice_presets
                            .get(id)
                            .is_some_and(|preset| crate::voice::can_edit_preset(&self.scene, preset, author, moderator, true)),
                    },
                    SceneOp::AudioTracks { .. } => host,
                };
                let allowed = allowed_in(editing);
                // Say to switch modes only when that would let the participant do it.
                let reason = if !editing && allowed_in(true) { "Switch to Edit mode first" } else { "Only the host or a moderator can do this" };
                if !editing && let SceneOp::SetCharacter { ids, .. } = &op {
                    for (name, (id, at)) in &self.recording {
                        if at.elapsed() < RECORDING_TTL && ids.contains(id) {
                            bail!(Error::Locked { by: name.clone() });
                        }
                    }
                }
                // Deleting a track or merging it into another takes all of its lines along.
                let lines_of = |role: &str| self.scene.lines.iter().filter(|line| line.character == role).map(|line| line.id).collect::<Vec<_>>();
                match &op {
                    SceneOp::DeleteLines(ids) | SceneOp::SetCharacter { ids, .. } => self.leased(author, ids)?,
                    SceneOp::AssignRoles(rows) => {
                        ensure!(host, "Only the host can review a role batch");
                        let ids: Vec<_> = rows.iter().map(|(line, _)| line.id).collect();
                        self.leased(author, &ids)?;
                        for (name, (id, at)) in &self.recording {
                            if at.elapsed() < RECORDING_TTL && ids.contains(id) {
                                bail!(Error::Locked { by: name.clone() });
                            }
                        }
                    }
                    SceneOp::DeleteTrack { role, .. } => self.leased(author, &lines_of(role))?,
                    SceneOp::RenameTrack { from, to } if from != to.trim() && editor::track_order(&self.scene).iter().any(|role| role == to.trim()) => {
                        self.leased(author, &lines_of(from))?;
                    }
                    _ => {}
                }
                let mut op = op;
                match &mut op {
                    SceneOp::Preset(PresetOp::Create { created_by, .. }) => *created_by = author.to_owned(),
                    // The room numbers its lines, whatever number a participant asks for.
                    SceneOp::CreateLine(line) => {
                        line.id = editor::line_ids(&self.scene, &self.trash, self.last_line, 1).first().copied().unwrap_or(0);
                    }
                    _ => {}
                }
                ensure!(allowed, reason);
                let created = editor::apply_op(&mut self.scene, &mut self.trash, op)?;
                self.last_line = self.last_line.max(created.unwrap_or(0));
            }
            Edit::RandomCast => {
                ensure!(moderator, "Only a moderator can cast roles");
                ensure!(self.scene.editor_mode == EditorMode::Dub, "Switch to Dub mode first");
                let mut players = self.online();
                let mut roles: Vec<String> = Vec::new();
                for line in &self.scene.lines {
                    if !line.character.is_empty() && !roles.contains(&line.character) {
                        roles.push(line.character.clone());
                    }
                }
                ensure!(!roles.is_empty(), "The scene has no roles to cast");
                shuffle(&mut roles);
                shuffle(&mut players);
                self.scene.role_claims.clear();
                for (index, role) in roles.into_iter().enumerate() {
                    self.scene
                        .role_claims
                        .insert(role, players[index % players.len()].clone());
                }
                for line in &mut self.scene.lines {
                    line.claimed_by = self.scene.role_claims.get(&line.character).cloned();
                }
                self.system(
                    "system.randomCast",
                    &[("nick", author)],
                    format!("🎲 {author} randomized the cast"),
                );
            }
            Edit::ResetClaims => {
                ensure!(moderator, "Only a moderator can reset roles");
                self.scene.role_claims.clear();
                for line in &mut self.scene.lines {
                    line.claimed_by = None;
                }
                // Free tracks are released too, except where someone is recording.
                let recorders = self.free_recorders();
                for track in &mut self.scene.tracks {
                    if !recorders.values().any(|on| *on == track.id) {
                        track.claimed_by = None;
                    }
                }
                self.system(
                    "system.claimsResetBy",
                    &[("by", author)],
                    format!("♻️ {author} released all roles and lines (recorded takes are kept)"),
                );
            }
            Edit::ForcePause => {
                ensure!(moderator, "Only a moderator can pause everyone");
                self.signals.pause += 1;
                self.signals.pause_by = author.into();
                // A screening pauses with everyone instead of playing on by itself.
                if let Some(watch) = self.signals.watch.as_mut().filter(|watch| watch.playing) {
                    let now = timestamp_ms();
                    let played = now.saturating_sub(watch.at) as f64 / 1000.0 * watch.rate;
                    watch.position = (watch.position + played).min(43_200.0);
                    watch.playing = false;
                    watch.at = now;
                }
                self.system(
                    "system.forcePause",
                    &[("nick", author)],
                    format!("⏸ {author} paused the video for everyone"),
                );
            }
            Edit::WatchStart { position, rate } => {
                ensure!(host, "Only the host can start watching together");
                ensure!(
                    position.is_finite()
                        && (0.0..=43_200.0).contains(&position)
                        && WATCH_RATES.contains(&rate),
                    "Invalid watch-together position"
                );
                let serial = self.signals.watch.as_ref().map_or(0, |watch| watch.serial) + 1;
                self.signals.watch = Some(Watch {
                    serial,
                    playing: true,
                    position,
                    rate,
                    at: timestamp_ms() + WATCH_COUNTDOWN_MS,
                    by: author.into(),
                });
                self.system(
                    "system.watchStart",
                    &[("nick", author)],
                    format!("🎬 {author} started watch-together"),
                );
            }
            Edit::WatchSync {
                playing,
                position,
                rate,
            } => {
                ensure!(host, "Only the host controls watching together");
                ensure!(
                    position.is_finite()
                        && (0.0..=43_200.0).contains(&position)
                        && WATCH_RATES.contains(&rate),
                    "Invalid watch-together position"
                );
                let watch = self
                    .signals
                    .watch
                    .as_mut()
                    .context("Watching together has ended")?;
                watch.playing = playing;
                watch.position = position;
                watch.rate = rate;
                watch.at = timestamp_ms();
            }
            Edit::WatchStop => {
                ensure!(host, "Only the host can stop watching together");
                if self.signals.watch.take().is_some() {
                    self.system(
                        "system.watchStop",
                        &[("nick", author)],
                        format!("⏹ {author} stopped watch-together"),
                    );
                }
            }
            Edit::SetEditMode(edit) => {
                ensure!(
                    host || self.moderators.contains(author),
                    "Only a moderator can change the room mode"
                );
                self.scene.editor_mode = if edit { EditorMode::Edit } else { EditorMode::Dub };
            }
            Edit::ProtectTimings(enabled) => {
                ensure!(
                    host || self.moderators.contains(author),
                    "Only a moderator can protect timings"
                );
                self.scene.protect_timings = enabled;
            }
            Edit::ActorAudio { noise, delay } => {
                ensure!(
                    (0.0..=1.0).contains(&noise.strength) && (-1_000.0..=1_000.0).contains(&delay),
                    "Invalid actor audio settings"
                );
                self.scene
                    .noise_reduction
                    .actors
                    .insert(author.into(), noise);
                self.scene.take_latency.insert(author.into(), delay);
            }
            Edit::SetModerator {
                participant,
                enabled,
            } => {
                ensure!(
                    host && self.clients.values().any(|peer| peer.author == participant),
                    "Only the host can change the moderation of an online participant"
                );
                if enabled {
                    self.moderators.insert(participant);
                } else if self.moderators.remove(&participant) {
                    // The moderator's stack can also contain changes to other actors'
                    // tracks, claims and takes which a regular guest cannot make.
                    self.forget_history(&participant);
                }
            }
            Edit::DisconnectParticipant(participant) => {
                ensure!(
                    host && self.clients.values().any(|peer| peer.author == participant),
                    "Only the host can disconnect another participant"
                );
                let removed: Vec<(String, String)> = self
                    .clients
                    .iter()
                    .filter(|(_, peer)| peer.author == participant)
                    .map(|(token, peer)| (token.clone(), peer.device.clone()))
                    .collect();
                for (token, device) in removed {
                    self.removed.insert(token);
                    if !device.is_empty() {
                        self.banned.insert(device);
                    }
                }
                self.forget_marks(&participant);
                self.clients.retain(|_, peer| peer.author != participant);
                self.system("system.kicked", &[("nick", &participant)], format!("⛔ {participant} was removed from the room"));
                self.moderators.remove(&participant);
                self.forget_history(&participant);
            }
            Edit::PatchLines(patches) => {
                self.leased(author, &patches.iter().map(|patch| patch.id).collect::<Vec<_>>())?;
                editor::apply(&mut self.scene, &patches)?;
            }
            Edit::UndoCaptionEdit | Edit::Redo | Edit::UpdateLines(_) | Edit::UpdateLine { .. } => unreachable!("handled by State::edit"),
            Edit::SetTitle(title) => {
                ensure!(host, "This change requires the host");
                let title = title.trim();
                ensure!(!title.is_empty(), "Enter a scene title");
                let previous = std::mem::replace(&mut self.scene.title, title.to_owned());
                if let Err(error) = self.scene.validate() {
                    self.scene.title = previous;
                    return Err(error);
                }
            }
            Edit::SetBacking(backing) => {
                ensure!(host, "This change requires the host");
                let mut scene = self.scene.clone();
                match backing {
                    Some((asset, metadata)) => {
                        scene.media.backing = Some(asset);
                        scene.audio_metadata.insert("backing".into(), metadata);
                    }
                    None => {
                        scene.media.backing = scene.media.base_backing.clone();
                        scene.audio_metadata.remove("backing");
                    }
                }
                scene.validate()?;
                self.scene = scene;
            }
            Edit::ImportLines(lines) => {
                ensure!(host, "This change requires the host");
                ensure!(!lines.is_empty() && lines.len() <= crate::model::MAX_LINES, "Invalid edit batch");
                ensure!(!self.scene.protect_timings, "Timings are protected");
                let mut scene = self.scene.clone();
                let ids = editor::line_ids(&scene, &self.trash, self.last_line, lines.len());
                // The placeholder role of a new scene gives way to the imported ones.
                if scene.lines.is_empty() && scene.roles == ["Character"] {
                    scene.roles.clear();
                }
                for (mut line, id) in lines.into_iter().zip(ids) {
                    if !scene.roles.contains(&line.character) {
                        scene.roles.push(line.character.clone());
                    }
                    line.id = id;
                    scene.lines.push(line);
                }
                scene.validate()?;
                self.last_line = self.last_line.max(last_line(&scene, &[]));
                self.scene = scene;
            }
            Edit::Free(op) => {
                self.apply_free(author, op, host)?;
            }
            Edit::InstallTake { line, previous, take } => {
                // Guests' takes arrive as uploads (`Request::Record`).
                ensure!(host, "This change requires the host");
                ensure!(!self.scene.free(), "This scene records on tracks");
                let mut candidate = self.scene.clone();
                let row = candidate.lines.iter_mut().find(|row| row.id == line).ok_or(Error::LineUnavailable)?;
                ensure!(row.take.id == previous, Error::TakeChanged);
                let mut take = *take;
                crate::model::preserve_take_mix(&row.take, &mut take);
                row.install_take(take)?;
                candidate.validate()?;
                // The take is acknowledged only once the scene that holds it is on disk.
                if let Some(saver) = self.saver.clone() {
                    saver(&candidate, &self.trash)?;
                }
                self.scene = candidate;
            }
            Edit::Chat(text) => {
                ensure!(
                    !text.trim().is_empty() && text.chars().count() <= 1000,
                    "Invalid chat message"
                );
                if self.chat.len() == 100 {
                    self.chat.pop_front();
                }
                self.chat.push_back(Message {
                    author: author.into(),
                    text,
                    stamp: timestamp_ms(),
                    system: None,
                    params: BTreeMap::new(),
                });
                self.revision += 1;
                return Ok(());
            }
            Edit::ClaimRole { role, release } => {
                ensure!(self.scene.roles.contains(&role), "Role is unavailable");
                let current = self.scene.role_claims.get(&role);
                ensure!(
                    host || release && moderator || current.is_none_or(|owner| owner == author),
                    "The role is already claimed"
                );
                if release {
                    if let Some(owner) = self.scene.role_claims.remove(&role) {
                        // Random casting also marked each line. Only remove the
                        // matching marks, keeping other individual assignments.
                        for line in &mut self.scene.lines {
                            if line.character == role && line.claimed_by.as_ref() == Some(&owner) {
                                line.claimed_by = None;
                            }
                        }
                    }
                } else {
                    self.scene.role_claims.insert(role, author.into());
                }
            }
            Edit::ClaimLine { id, release } => {
                let index = self
                    .scene
                    .lines
                    .iter()
                    .position(|line| line.id == id)
                    .ok_or(Error::LineUnavailable)?;
                ensure!(
                    release && moderator || permissions::can_claim_line(&self.scene, &self.scene.lines[index], author, host),
                    "The line is already claimed"
                );
                self.scene.lines[index].claimed_by = (!release).then(|| author.into());
            }
        }
        self.revision += 1;
        Ok(())
    }

    /// Line updates cannot add, move or remove rows. The first displaced value of
    /// each touched row suffices for both rollback and undo, even for repeated ids.
    fn update_lines(&mut self, author: &str, changes: Vec<(Line, Line)>, host: bool) -> Result<()> {
        ensure!(changes.len() <= crate::model::MAX_LINES, "Too many lines");
        let positions = (changes.len() > 1).then(|| {
            self.scene.lines.iter().enumerate().map(|(index, line)| (line.id, index)).collect::<BTreeMap<_, _>>()
        });
        let notices = self.signals.notices.clone();
        let mut before = BTreeMap::new();
        let result = changes.into_iter().try_for_each(|(expected, line)| {
            let index = match &positions {
                Some(positions) => positions.get(&line.id).copied(),
                None => self.scene.lines.iter().position(|stored| stored.id == line.id),
            }.ok_or(Error::LineUnavailable)?;
            let old = self.update_line(author, index, expected, line, host)?;
            before.entry(index).or_insert(old);
            Ok(())
        }).and_then(|()| self.scene.validate());
        if let Err(error) = result {
            for (index, old) in before {
                self.scene.lines[index] = old;
            }
            self.signals.notices = notices;
            return Err(error);
        }
        self.remember_change(author, Change::line_updates(before, &self.scene.lines));
        self.revision += 1;
        Ok(())
    }

    /// Checks one replacement and returns the displaced line to the caller.
    fn update_line(&mut self, author: &str, index: usize, expected: Line, mut line: Line, host: bool) -> Result<Line> {
        if expected.caption != line.caption || expected.start != line.start || expected.end != line.end || expected.character != line.character {
            self.leased(author, &[line.id])?;
        }
        let previous = &self.scene.lines[index];
        ensure!(
            *previous == expected,
            "The line changed. Review the updated line and retry"
        );
        if !host {
            let took = previous.take.recorded_by.as_deref() == Some(author);
            let owns = permissions::owns(&self.scene, previous, author);
            let moderates = self.moderators.contains(author);
            ensure!(
                permissions::can_edit_line(&self.scene, previous, author, moderates),
                "This line belongs to another participant"
            );
            ensure!(
                !self.scene.protect_timings
                    || (line.start == previous.start && line.end == previous.end),
                "Timings are locked"
            );
            // Takes may be kept, removed or swapped with one of the line's own
            // previous takes; recordings themselves arrive only through uploads.
            let known: BTreeSet<Option<&str>> = std::iter::once(&previous.take)
                .chain(previous.take_history.iter())
                .map(|take| take.id.as_deref())
                .collect();
            let take_ok = line.take.asset.is_none()
                || line.take.id == previous.take.id && line.take.asset == previous.take.asset
                || known.contains(&line.take.id.as_deref())
                    && std::iter::once(&previous.take)
                        .chain(previous.take_history.iter())
                        .any(|take| take.id == line.take.id && take.asset == line.take.asset);
            let history_ok = line.take_history.iter().all(|take| {
                std::iter::once(&previous.take)
                    .chain(previous.take_history.iter())
                    .any(|old| old.id == take.id && old.asset == take.asset)
            });
            ensure!(
                line.character == previous.character
                    && line.reference == previous.reference
                    && take_ok
                    && history_ok
                    && (line.claimed_by == previous.claimed_by || moderates && line.claimed_by.is_none()),
                "This change requires the host"
            );
            if !moderates {
                // The owner of a line keeps or removes takes others recorded, as they are.
                for take in std::iter::once(&line.take).chain(&line.take_history).filter(|take| take.asset.is_some()) {
                    let Some(old) = std::iter::once(&previous.take).chain(&previous.take_history).find(|old| old.id == take.id) else { continue };
                    ensure!(
                        take.recorded_by == old.recorded_by
                            && take.blind_revealed == old.blind_revealed
                            && (permissions::can_edit_take_voice(&self.scene, previous, old, author, false) || Voice::of_take(take) == Voice::of_take(old)),
                        Error::NotYours
                    );
                }
                // Retake notes belong to the host and moderators (`set_needs_retake`);
                // a new active take answers the note, as a restore or deletion does.
                if line.take.id != previous.take.id || line.take.asset != previous.take.asset {
                    line.needs_retake = false;
                    line.retake_comment = None;
                } else {
                    ensure!(
                        line.needs_retake == previous.needs_retake && line.retake_comment == previous.retake_comment,
                        "Only the host or a moderator can do this"
                    );
                }
            }
            if !(owns || took) {
                // Moderators review lines: retake notes and releases only.
                let mut kept = previous.clone();
                kept.needs_retake = line.needs_retake;
                kept.retake_comment = line.retake_comment.clone();
                kept.claimed_by = line.claimed_by.clone();
                line = kept;
            } else if !owns {
                line.start = previous.start;
                line.end = previous.end;
                line.caption = previous.caption.clone();
            }
        }
        let changed_note = previous.retake_comment.as_deref().unwrap_or_default() != line.retake_comment.as_deref().unwrap_or_default();
        let notice = (line.needs_retake && (!previous.needs_retake || changed_note)).then(|| {
            // `sceneReview`: whoever recorded the take, otherwise the owner of the line.
            let owner = previous
                .take
                .recorded_by
                .as_deref()
                .or_else(|| self.scene.owner(previous))
                .map(str::to_owned);
            (owner, previous.id, line.retake_comment.clone().unwrap_or_default())
        });
        let old = std::mem::replace(&mut self.scene.lines[index], line);
        if let Some((Some(owner), id, comment)) = notice
            && owner != author
        {
            let serial = self.signals.notices.last().map_or(0, |notice| notice.serial) + 1;
            self.signals.notices.push(Notice { serial, to: owner, line: id, by: author.into(), comment });
            if self.signals.notices.len() > 30 {
                self.signals.notices.remove(0);
            }
        }
        Ok(old)
    }

    /// Applies a change to a Free scene (without the revision, which [`Self::apply`] moves).
    fn apply_free(&mut self, author: &str, op: FreeOp, host: bool) -> Result<()> {
        ensure!(self.scene.free(), "This change needs a Free scene");
        let moderator = host || self.moderators.contains(author);
        let recording = self.free_recorders();
        match op {
            FreeOp::Recording(Some(mark)) => {
                let known = BTreeMap::new;
                let actor = free::Actor { name: author, moderator, recording: &recording, known: &known };
                free::start_recording(&mut self.scene, &actor, &mark)?;
                self.free_recording.insert(author.to_owned(), (mark, Instant::now()));
            }
            FreeOp::Recording(None) => {
                self.free_recording.remove(author);
            }
            op => {
                // Guests' recordings arrive as uploads (`Request::RecordClip`).
                ensure!(host || !matches!(op, FreeOp::InstallClip(_)), "This change requires the host");
                let mut leased: Vec<&str> = op.clips();
                // A ripple also moves the later clips of the tracks it deletes from.
                if let FreeOp::RippleDelete(ids) = &op {
                    let ids: BTreeSet<&str> = ids.iter().map(String::as_str).collect();
                    let tracks: BTreeSet<&str> = self.scene.clips.iter().filter(|clip| ids.contains(clip.id.as_str())).map(|clip| clip.track.as_str()).collect();
                    leased.extend(self.scene.clips.iter().filter(|clip| tracks.contains(clip.track.as_str())).map(|clip| clip.id.as_str()));
                }
                // The clips of a track go to the trash, or for good, with it.
                if let FreeOp::DeleteTrack { track } | FreeOp::PurgeTrack { track } = &op {
                    leased.extend(free::clips_on(&self.scene, track).map(|clip| clip.id.as_str()));
                }
                self.leased_clips(author, &leased)?;
                let install = matches!(op, FreeOp::InstallClip(_));
                let assets = || self.undo.values().chain(self.redo.values()).flatten()
                    .flat_map(Change::clips).map(|clip| (clip.asset.as_str(), clip)).collect();
                let actor = free::Actor { name: author, moderator, recording: &recording, known: &assets };
                let scene = free::edited(&self.scene, &actor, op)?;
                // A recording is acknowledged only once the scene that holds it is on disk.
                if install && let Some(saver) = self.saver.clone() {
                    saver(&scene, &self.trash)?;
                }
                self.scene = scene;
            }
        }
        Ok(())
    }

    /// Refuses a guest's Free recording before it is uploaded when it could not be placed.
    pub(super) fn check_clip(&self, author: &str, clip: &Clip) -> Result<()> {
        let recording = self.free_recorders();
        let known = BTreeMap::new;
        let actor = free::Actor { name: author, moderator: self.moderators.contains(author), recording: &recording, known: &known };
        free::edited(&self.scene, &actor, FreeOp::InstallClip(Box::new(clip.clone()))).map(|_| ())
    }

    /// Places a guest's uploaded Free recording as an undo step of the guest, saving the
    /// scene before the upload is acknowledged.
    pub(super) fn install_upload(&mut self, author: &str, clip: Clip) -> Result<()> {
        self.change(author, true, false, |state| {
            let recording = state.free_recorders();
            let known = BTreeMap::new;
            let actor = free::Actor { name: author, moderator: state.moderators.contains(author), recording: &recording, known: &known };
            let scene = free::edited(&state.scene, &actor, FreeOp::InstallClip(Box::new(clip)))?;
            if let Some(saver) = state.saver.clone() {
                saver(&scene, &state.trash)?;
            }
            state.scene = scene;
            state.revision += 1;
            Ok(())
        })
    }

    pub(super) fn accepted_upload(&self, line: Option<u64>, id: &str) -> bool {
        self.uploads.iter().rev().any(|(scene, row, upload)| {
            *row == line && upload == id && *scene == self.active_session
        })
    }

    /// Only called after both the recording and the scene have been committed.
    pub(super) fn remember_upload(&mut self, line: Option<u64>, id: Option<String>) {
        let Some(id) = id else { return };
        if self.uploads.len() == OPERATION_MEMORY * super::MAX_SESSIONS {
            self.uploads.pop_front();
        }
        self.uploads.push_back((self.active_session.clone(), line, id));
    }

    /// Applies a guest's edit; an `operation` seen before is acknowledged without applying.
    pub(super) fn guest_edit(&mut self, token: &str, target: Option<super::Target>, edit: Edit, operation: Option<String>) -> Result<()> {
        let author = self.authorize(token)?;
        let device = &self.clients[token].device;
        let key = if device.is_empty() { token.to_owned() } else { device.clone() };
        let previous = self.operations.iter().position(|(owner, _)| owner == &key);
        if let (Some(index), Some(id)) = (previous, &operation)
            && self.operations[index].1.contains(id)
        {
            return Ok(());
        }
        super::Target::check(self, target.as_ref())?;
        self.edit(&author, edit, false)?;
        if let Some(id) = operation {
            let mut recent = previous.and_then(|index| self.operations.remove(index)).map(|(_, ids)| ids).unwrap_or_default();
            if recent.len() == OPERATION_MEMORY {
                recent.pop_front();
            }
            recent.push_back(id);
            self.operations.push_back((key, recent));
            // Keep some room for returning devices without growing as people come and go.
            if self.operations.len() > 2 * super::MAX_SESSIONS {
                self.operations.pop_front();
            }
        }
        Ok(())
    }

    /// Removes a guest who leaves.
    pub(super) fn leave(&mut self, token: &str) {
        if let Some(peer) = self.clients.remove(token) {
            self.moderators.remove(&peer.author);
            self.forget_history(&peer.author);
            self.forget_marks(&peer.author);
            self.revision += 1;
        }
    }

    /// Keeps a guest's presence; true when others see something new.
    pub(super) fn report_presence(&mut self, author: &str, presence: Presence) -> bool {
        if !presence.valid(&self.scene) {
            return false;
        }
        let fresh = self.presence.get(author).is_none_or(|(old, at)| *old != presence || at.elapsed() >= PRESENCE_TTL);
        self.presence.insert(author.to_owned(), (presence, Instant::now()));
        fresh
    }

    /// Other participants who offer `asset` and whom a participant connecting from
    /// `remote` can reach (`p2p_find`).
    pub(super) fn peer_hints(&mut self, author: &str, asset: &str, remote: std::net::IpAddr) -> Vec<PeerHint> {
        self.peers_info.retain(|_, (_, _, at)| at.elapsed() < PEER_TTL);
        let online: BTreeSet<&str> = self.clients.values().map(|peer| peer.author.as_str()).collect();
        self.peers_info
            .iter()
            .filter(|(name, (info, _, _))| **name != author && online.contains(name.as_str()) && info.port != 0 && info.have.iter().any(|have| have == asset))
            .filter_map(|(name, (info, ip, _))| {
                let ip = (*ip)?;
                // Loopback addresses only help a participant on the same computer.
                (!ip.is_loopback() || remote.is_loopback()).then(|| PeerHint {
                    name: name.clone(),
                    address: std::net::SocketAddr::new(ip, info.port).to_string(),
                    key: info.key.clone(),
                })
            })
            .collect()
    }

    /// Keeps a guest's ping and download progress; true when the shown values change.
    pub(super) fn report_status(&mut self, token: &str, ping: Option<u32>, activity: Option<u8>) -> bool {
        let Some(peer) = self.clients.get_mut(token) else { return false };
        // Values no real connection reports are not shown to the room.
        let (ping, activity) = (ping.filter(|ping| *ping <= 60_000), activity.filter(|percent| *percent <= 100));
        let changed = peer.ping.map(|old| old / 10) != ping.map(|new| new / 10) || peer.activity != activity;
        peer.ping = ping;
        peer.activity = activity;
        changed
    }

    /// Keeps what a guest offers to other guests, or refreshes what it offered before.
    pub(super) fn report_peer(&mut self, author: &str, peer: Option<PeerInfo>, remote: std::net::IpAddr) {
        if let Some(peer) = peer.filter(|peer| peer.have.len() <= 20_000 && peer.key.len() == 64) {
            self.peers_info.insert(author.to_owned(), (peer, Some(remote), Instant::now()));
        } else if let Some(entry) = self.peers_info.get_mut(author) {
            entry.1 = Some(remote);
            entry.2 = Instant::now();
        }
    }

    pub(super) fn can_record(&self, id: u64, author: &str, previous: Option<&str>) -> Result<()> {
        ensure!(!self.scene.free(), "This scene records on tracks");
        ensure!(
            self.scene.editor_mode == EditorMode::Dub,
            "Switch to Dub mode to record"
        );
        let line = self
            .scene
            .lines
            .iter()
            .find(|line| line.id == id)
            .ok_or(Error::LineUnavailable)?;
        ensure!(
            permissions::owns(&self.scene, line, author),
            Error::NotOwner
        );
        ensure!(
            line.take.id.as_deref() == previous,
            Error::TakeChanged
        );
        ensure!(
            line.take.asset.is_none() || line.take_history.len() < crate::model::MAX_HISTORY
                || line.take_history.iter().any(|take| !take.pinned),
            Error::HistoryFull
        );
        Ok(())
    }
}

#[cfg(test)]
mod leases;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::editor::Patch;
    use crate::model::{SourceMetadata, Take};

    fn scene() -> Scene {
        let mut scene = Scene::new("Scene".into());
        scene.roles = vec!["Hero".into(), "Friend".into()];
        for (id, role) in [(1, "Hero"), (2, "Friend"), (3, "Hero")] {
            scene.lines.push(Line { id, character: role.into(), caption: format!("Line {id}"), start: id as f64, end: id as f64 + 0.5, ..Line::default() });
        }
        scene
    }

    fn take(name: &str) -> Take {
        Take { asset: Some(format!("recordings/{name}.wav")), id: Some(name.into()), duration: Some(0.5), ..Take::default() }
    }

    fn line(state: &State, id: u64) -> Line {
        state.scene.lines.iter().find(|line| line.id == id).cloned().expect("line")
    }

    #[test]
    fn undo_and_redo_cover_the_trash() -> Result<()> {
        let mut state = State::new("Ann".into(), scene(), Vec::new());
        state.edit("Ann", Edit::SetEditMode(true), true)?;
        state.edit("Ann", Edit::Scene(SceneOp::DeleteLines(vec![2])), true)?;
        assert!(state.trash.iter().any(|line| line.id == 2) && !state.scene.lines.iter().any(|line| line.id == 2));
        state.edit("Ann", Edit::UndoCaptionEdit, true)?;
        assert!(state.trash.is_empty(), "The undone line leaves the trash");
        assert_eq!(state.scene.lines.iter().map(|line| line.id).collect::<Vec<_>>(), [1, 2, 3], "and returns to its place");
        state.edit("Ann", Edit::Redo, true)?;
        assert_eq!(state.trash.iter().map(|line| line.id).collect::<Vec<_>>(), [2]);
        state.edit("Ann", Edit::Scene(SceneOp::PurgeLines(vec![2])), true)?;
        assert!(state.trash.is_empty());
        state.edit("Ann", Edit::UndoCaptionEdit, true)?;
        assert_eq!(state.trash.iter().map(|line| line.id).collect::<Vec<_>>(), [2], "A purge is undone into the trash");
        state.edit("Ann", Edit::UndoCaptionEdit, true)?;
        assert!(state.trash.is_empty() && state.scene.lines.len() == 3);
        // A new edit drops what could be redone.
        state.edit("Ann", Edit::SetTitle("Renamed".into()), true)?;
        assert!(!state.can_redo("Ann"));
        assert!(state.edit("Ann", Edit::Redo, true).is_err());
        Ok(())
    }

    #[test]
    fn every_scene_edit_undoes_and_redoes() -> Result<()> {
        let original = scene();
        let mut state = State::new("Ann".into(), original.clone(), Vec::new());
        let first = line(&state, 1);
        let edits = vec![
            Edit::SetTitle("Another title".into()),
            Edit::SetBacking(Some(("media/backing.m4a".into(), SourceMetadata { name: "backing.m4a".into(), duration: 0.0, size: 9 }))),
            Edit::InstallTake { line: 1, previous: None, take: Box::new(take("first")) },
            Edit::UpdateLine { expected: first.clone(), line: Line { needs_retake: true, ..first.clone() } },
            Edit::ClaimRole { role: "Friend".into(), release: false },
            Edit::BlindMode(true),
            Edit::SetEditMode(true),
            Edit::ImportLines(vec![Line { character: "Stranger".into(), start: 5.0, end: 6.0, ..Line::default() }]),
            Edit::Scene(SceneOp::RenameTrack { from: "Friend".into(), to: "Buddy".into() }),
            Edit::Scene(SceneOp::ProjectMix(crate::model::Mix { auto_duck_amount: 0.7, ..original.mix.clone() })),
        ];
        let mut states = vec![(state.scene.clone(), state.trash.clone())];
        for edit in edits {
            let edit = match edit {
                // The take changed the line since the list was made.
                Edit::UpdateLine { line, .. } => {
                    let current = self::line(&state, 1);
                    Edit::UpdateLine { expected: current.clone(), line: Line { take: current.take.clone(), ..line } }
                }
                edit => edit,
            };
            state.edit("Ann", edit, true)?;
            states.push((state.scene.clone(), state.trash.clone()));
        }
        for expected in states.iter().rev().skip(1) {
            state.edit("Ann", Edit::UndoCaptionEdit, true)?;
            assert_eq!((&state.scene, &state.trash), (&expected.0, &expected.1));
        }
        assert_eq!(state.scene, original);
        assert!(state.edit("Ann", Edit::UndoCaptionEdit, true).is_err_and(|error| Error::find(&error) == Some(&Error::NothingToUndo)));
        for expected in states.iter().skip(1) {
            state.edit("Ann", Edit::Redo, true)?;
            assert_eq!((&state.scene, &state.trash), (&expected.0, &expected.1));
        }
        assert!(state.undo_assets().contains("recordings/first.wav") && state.undo_assets().contains("media/backing.m4a"));
        Ok(())
    }

    #[test]
    fn failed_title_and_batch_edits_leave_a_saveable_room_at_the_same_revision() -> Result<()> {
        let mut state = State::new("Host".into(), scene(), vec![]);
        state.scene.editor_mode = EditorMode::Edit;
        let original = state.scene.clone();
        let revision = state.revision();
        assert!(state.edit("Host", Edit::SetTitle("x".repeat(2001)), true).is_err());
        assert_eq!(state.scene, original);
        let update = |id: u64, title: &str| {
            let before = line(&state, id);
            (before.clone(), Line { caption: title.to_owned(), ..before })
        };
        let batch = vec![update(1, "first"), update(2, &"z".repeat(2001))];
        assert!(state.edit("Host", Edit::UpdateLines(batch), true).is_err());
        assert_eq!(state.scene, original);
        assert_eq!(state.revision(), revision);
        assert!(!state.can_undo("Host"));
        state.scene.validate()
    }

    #[test]
    fn a_batch_changes_each_line_once_in_history_and_rolls_back_notices() -> Result<()> {
        let mut state = State::new("Host".into(), scene(), vec![]);
        state.scene.lines[0].claimed_by = Some("Bob".into());
        state.scene.lines[0].take = Take { recorded_by: Some("Bob".into()), ..take("bob") };
        let initial = state.scene.clone();
        let first = line(&state, 1);
        let middle = Line { needs_retake: true, ..first.clone() };
        let last = Line { retake_comment: Some("Again".into()), ..middle.clone() };
        let second = line(&state, 2);
        let batch = vec![
            (first.clone(), middle.clone()),
            (second.clone(), Line { caption: "Edited".into(), ..second }),
            (middle, last),
        ];
        let mut stale = batch.clone();
        stale.push((first.clone(), first));
        assert!(state.edit("Host", Edit::UpdateLines(stale), true).is_err());
        assert_eq!(state.scene, initial);
        assert!(state.signals.notices.is_empty());
        assert!(!state.can_undo("Host"));
        state.edit("Host", Edit::UpdateLines(batch), true)?;
        assert_eq!(state.signals.notices.len(), 2);
        let changed = state.scene.clone();
        state.edit("Host", Edit::UndoCaptionEdit, true)?;
        assert_eq!(state.scene, initial);
        assert!(!state.can_undo("Host"));
        state.edit("Host", Edit::Redo, true)?;
        assert_eq!(state.scene, changed);
        Ok(())
    }

    #[test]
    fn parity_moderator_releases_cast_and_individual_lines() -> Result<()> {
        let mut state = State::new("Host".into(), scene(), vec![]);
        state.edit("Host", Edit::RandomCast, true)?;
        state.moderators.insert("Mod".into());
        state.scene.lines[2].claimed_by = Some("Bob".into());
        state.edit("Mod", Edit::ClaimRole { role: "Hero".into(), release: true }, false)?;
        assert_eq!(state.scene.owner(&line(&state, 1)), None);
        assert_eq!(state.scene.owner(&line(&state, 3)), Some("Bob"));
        assert!(state.edit("Mod", Edit::ClaimLine { id: 3, release: false }, false).is_err());
        state.edit("Mod", Edit::ClaimLine { id: 3, release: true }, false)?;
        assert_eq!(state.scene.owner(&line(&state, 3)), None);
        state.edit("Mod", Edit::UndoCaptionEdit, false)?;
        assert_eq!(state.scene.owner(&line(&state, 3)), Some("Bob"));
        Ok(())
    }

    #[test]
    fn parity_dub_recast_checks_destination_and_live_recording() -> Result<()> {
        let mut state = State::new("Host".into(), scene(), vec![]);
        state.scene.role_claims.insert("Hero".into(), "Bob".into());
        state.scene.role_claims.insert("Friend".into(), "Ann".into());
        let recast = || Edit::Scene(SceneOp::SetCharacter { ids: vec![1, 3], character: "Friend".into() });
        assert!(state.edit("Bob", recast(), false).is_err());
        state.edit("Bob", Edit::Recording(Some(3)), false)?;
        let error = state.edit("Host", recast(), true).unwrap_err();
        assert_eq!(Error::find(&error), Some(&Error::Locked { by: "Bob".into() }));
        assert_eq!(line(&state, 1).character, "Hero");
        state.edit("Bob", Edit::Recording(None), false)?;
        state.edit("Host", recast(), true)?;
        assert_eq!(line(&state, 3).character, "Friend");
        state.scene.role_claims.insert("Hero".into(), "Ann".into());
        state.edit("Ann", Edit::Recording(Some(3)), false)?;
        assert!(state.edit("Host", Edit::UndoCaptionEdit, true).is_err());
        state.edit("Ann", Edit::Recording(None), false)?;
        state.edit("Host", Edit::UndoCaptionEdit, true)?;
        assert_eq!(line(&state, 3).character, "Hero");
        Ok(())
    }

    #[test]
    fn parity_corrected_retake_notes_notify_recorder_once() -> Result<()> {
        let mut state = State::new("Host".into(), scene(), vec![]);
        state.scene.lines[0].take = Take { recorded_by: Some("Bob".into()), ..take("first") };
        for comment in [Some("Louder"), Some("Softer"), Some("Softer"), None] {
            let expected = line(&state, 1);
            let line = Line { needs_retake: comment.is_some(), retake_comment: comment.map(str::to_owned), ..expected.clone() };
            state.edit("Host", Edit::UpdateLine { expected, line }, true)?;
        }
        assert_eq!(state.signals.notices.len(), 2);
        assert_eq!(state.signals.notices[1].to, "Bob");
        assert_eq!(state.signals.notices[1].comment, "Softer");
        Ok(())
    }

    #[test]
    fn independent_claims_survive_undo_redo_and_rename() -> Result<()> {
        let mut state = State::new("Host".into(), scene(), vec![]);
        let claim = |role: &str| Edit::ClaimRole { role: role.into(), release: false };
        state.edit("Ann", claim("Hero"), false)?;
        state.edit("Bob", claim("Friend"), false)?;
        state.edit("Ann", Edit::UndoCaptionEdit, false)?;
        assert_eq!(state.scene.role_claims, BTreeMap::from([("Friend".into(), "Bob".into())]));
        state.edit("Ann", Edit::Rename("Anna".into()), false)?;
        state.edit("Anna", Edit::Redo, false)?;
        assert_eq!(state.scene.owner(&state.scene.lines[0]), Some("Anna"));
        state.edit("Anna", Edit::UndoCaptionEdit, false)?;
        state.edit("Host", claim("Hero"), true)?;
        assert!(state.edit("Anna", Edit::Redo, false).is_err());
        assert_eq!(state.scene.owner(&state.scene.lines[0]), Some("Host"));
        assert!(state.can_redo("Anna"));
        Ok(())
    }

    #[test]
    fn undo_waits_for_the_other_editor_and_the_recorder() -> Result<()> {
        let mut state = State::new("Host".into(), scene(), vec![]);
        state.scene.editor_mode = EditorMode::Edit;
        let before = line(&state, 1);
        let mut patch = Patch::line(&before, &before);
        patch.value.caption = "Revised".into();
        state.edit("Ann", Edit::PatchLines(vec![patch]), false)?;
        state.report_presence("Bob", Presence { editing: vec![1], ..Presence::default() });
        let revision = state.revision();
        assert!(state.edit("Ann", Edit::UndoCaptionEdit, false).is_err());
        assert_eq!(state.revision(), revision);
        state.presence.clear();
        state.edit("Ann", Edit::UndoCaptionEdit, false)?;
        assert_eq!(line(&state, 1), before);
        state.scene.editor_mode = EditorMode::Dub;
        state.edit("Bob", Edit::ClaimRole { role: "Hero".into(), release: false }, false)?;
        state.edit("Bob", Edit::Recording(Some(1)), false)?;
        assert!(state.edit("Bob", Edit::UndoCaptionEdit, false).is_err());
        state.edit("Bob", Edit::Recording(None), false)?;
        state.edit("Bob", Edit::UndoCaptionEdit, false)?;
        Ok(())
    }

    #[test]
    fn undo_keeps_newer_edits_of_others() -> Result<()> {
        let mut state = State::new("Ann".into(), scene(), Vec::new());
        state.edit("Ann", Edit::SetEditMode(true), true)?;
        let first = line(&state, 1);
        let mut patch = Patch::line(&first, &first);
        patch.value.caption = "Ann's".into();
        state.edit("Ann", Edit::PatchLines(vec![patch]), true)?;
        // Someone else retimes the same line: Ann's caption still undoes, field by field.
        let changed = line(&state, 1);
        let mut timing = Patch::line(&changed, &changed);
        timing.value.end += 1.0;
        state.edit("Bob", Edit::PatchLines(vec![timing]), true)?;
        state.edit("Ann", Edit::UndoCaptionEdit, true)?;
        assert_eq!((line(&state, 1).caption.as_str(), line(&state, 1).end), ("Line 1", 2.5));
        // A newer caption of someone else blocks the redo, which stays available.
        let current = line(&state, 1);
        let mut caption = Patch::line(&current, &current);
        caption.value.caption = "Bob's".into();
        state.edit("Bob", Edit::PatchLines(vec![caption]), true)?;
        assert!(state.edit("Ann", Edit::Redo, true).is_err_and(|error| Error::find(&error) == Some(&Error::Conflict)));
        assert!(state.can_redo("Ann") && line(&state, 1).caption == "Bob's");
        Ok(())
    }

    #[test]
    fn a_single_player_follows_the_rules_of_the_room() -> Result<()> {
        let mut state = State::new("Ann".into(), scene(), Vec::new());
        // Structure changes only in Edit mode.
        assert!(state.edit("Ann", Edit::Scene(SceneOp::DeleteLines(vec![1])), true).is_err());
        assert!(state.edit("Ann", Edit::Scene(SceneOp::CreateLine(Line { character: "Hero".into(), end: 1.0, ..Line::default() })), true).is_err());
        // Only roles of the scene can be claimed.
        assert!(state.edit("Ann", Edit::ClaimRole { role: "Nobody".into(), release: false }, true).is_err());
        // Blind Mode hides takes revealed before.
        state.edit("Ann", Edit::InstallTake { line: 1, previous: None, take: Box::new(take("one")) }, true)?;
        state.edit("Ann", Edit::RevealTakes, true)?;
        assert!(line(&state, 1).take.blind_revealed);
        state.edit("Ann", Edit::BlindMode(true), true)?;
        assert!(!line(&state, 1).take.blind_revealed);
        // A take goes only on the take it replaces.
        assert!(state.edit("Ann", Edit::InstallTake { line: 1, previous: None, take: Box::new(take("two")) }, true).is_err());
        // The host's own edits are refused to guests.
        for edit in [Edit::SetTitle("Mine".into()), Edit::SetBacking(None), Edit::ImportLines(vec![Line::default()])] {
            assert!(state.edit("Bob", edit, false).is_err());
        }
        Ok(())
    }

    /// Adds an online guest the way a join does.
    fn guest(state: &mut State, token: &str, author: &str) {
        let peer = Peer { author: author.into(), protocol: 5, seen: Instant::now(), device: format!("device-{token}"), ping: None, activity: None };
        state.clients.insert(token.into(), peer);
    }

    fn offer(state: &mut State, author: &str, port: u16, ip: &str) {
        let info = PeerInfo { port, key: "ab".repeat(32), have: vec!["media/backing.wav".into()] };
        state.report_peer(author, Some(info), ip.parse().expect("address"));
    }

    #[test]
    fn a_rejoining_device_does_not_repeat_an_edit_after_a_busy_interval() -> Result<()> {
        let mut state = State::new("Ann".into(), scene(), vec![]);
        guest(&mut state, "first", "Bob");
        guest(&mut state, "other", "Cat");
        state.guest_edit("first", None, Edit::Chat("once".into()), Some("lost".into()))?;
        state.leave("first");
        for index in 0..OPERATION_MEMORY {
            state.guest_edit("other", None, Edit::Recording(None), Some(index.to_string()))?;
        }
        guest(&mut state, "second", "Bob");
        state.clients.get_mut("second").unwrap().device = "device-first".into();
        let revision = state.revision();
        state.guest_edit("second", None, Edit::Chat("once".into()), Some("lost".into()))?;
        assert_eq!(state.revision(), revision);
        Ok(())
    }

    #[test]
    fn switching_scenes_drops_the_previous_edit_leases() -> Result<()> {
        let mut state = State::new("Ann".into(), scene(), vec![]);
        state.report_presence("Bob", Presence { editing: vec![1], ..Default::default() });
        let mut next = scene();
        next.editor_mode = EditorMode::Edit;
        state.replace(next, vec![])?;
        state.leased("Ann", &[1])?;
        Ok(())
    }

    #[test]
    fn former_moderators_cannot_undo_or_redo_protected_changes() -> Result<()> {
        for redo in [false, true] {
            let mut state = State::new("Ann".into(), scene(), Vec::new());
            guest(&mut state, "token", "Bob");
            let role = |enabled| Edit::SetModerator { participant: "Bob".into(), enabled };
            state.edit("Ann", role(true), true)?;
            state.edit("Bob", Edit::ProtectTimings(true), false)?;
            if redo {
                state.edit("Bob", Edit::UndoCaptionEdit, false)?;
            }
            state.edit("Ann", role(false), true)?;
            let edit = if redo { Edit::Redo } else { Edit::UndoCaptionEdit };
            assert!(state.edit("Bob", edit, false).is_err());
            assert_eq!(state.scene.protect_timings, !redo);
        }
        Ok(())
    }

    #[test]
    fn stale_recording_marks_publish_one_update_even_without_an_edit() -> Result<()> {
        let mut state = State::new("Ann".into(), scene(), vec![]);
        state.edit("Ann", Edit::Recording(Some(1)), true)?;
        let revision = state.revision();
        state.recording.get_mut("Ann").unwrap().1 = Instant::now() - Duration::from_secs(901);
        state.refresh_presence();
        assert_eq!(state.revision(), revision + 1);
        assert!(state.snapshot().signals.recording.is_empty());
        assert_eq!(state.revision(), revision + 1);

        let mark = FreeRecording { track: "a".into(), start: 1.0 };
        let stale = Instant::now() - Duration::from_secs_f64(free::MAX_RECORDING + 61.0);
        state.free_recording.insert("Ann".into(), (mark.clone(), stale));
        state.free_recording.insert("Bob".into(), (mark, Instant::now()));
        assert!(!state.free_recorders().contains_key("Ann"));
        let snapshot = state.snapshot();
        assert_eq!(snapshot.revision, revision + 2);
        assert!(!snapshot.signals.free_recording.contains_key("Ann"));
        assert!(snapshot.signals.free_recording.contains_key("Bob"));
        assert_eq!(state.snapshot().revision, snapshot.revision);
        Ok(())
    }

    #[test]
    fn departed_and_silent_guests_leave_no_marks_behind() -> Result<()> {
        let mut state = State::new("Ann".into(), scene(), Vec::new());
        for (token, name, line) in [("t-bob", "Bob", 1), ("t-cid", "Cid", 2), ("t-dan", "Dan", 3)] {
            guest(&mut state, token, name);
            state.edit(name, Edit::ClaimLine { id: line, release: false }, false)?;
            state.edit(name, Edit::Recording(Some(line)), false)?;
            offer(&mut state, name, 4000, "192.0.2.7");
        }
        state.scene.editor_mode = EditorMode::Edit;
        state.moderators.insert("Cid".into());
        state.report_presence("Bob", Presence { editing: vec![2], ..Presence::default() });
        state.report_presence("Cid", Presence { editing: vec![3], ..Presence::default() });
        state.report_presence("Dan", Presence { editing: vec![1], ..Presence::default() });
        // Bob leaves: his lease no longer locks line 2 and nobody sees him recording.
        state.leave("t-bob");
        state.edit("Ann", Edit::Scene(SceneOp::SetCharacter { ids: vec![2], character: "Hero".into() }), true)?;
        assert!(!state.snapshot().signals.recording.contains_key("Bob"));
        assert!(state.peer_hints("Dan", "media/backing.wav", "192.0.2.9".parse()?).iter().all(|hint| hint.name != "Bob"));
        // Cid goes silent for a minute: the host forgets him with his marks and his role.
        state.clients.get_mut("t-cid").context("Cid")?.seen = Instant::now() - Duration::from_secs(61);
        let revision = state.revision;
        let snapshot = state.snapshot();
        assert!(snapshot.revision > revision && !snapshot.participants.contains(&"Cid".to_owned()));
        assert!(!snapshot.moderators.contains("Cid") && !snapshot.signals.recording.contains_key("Cid"));
        assert!(state.edit("Ann", Edit::Scene(SceneOp::DeleteLines(vec![3])), true).is_ok(), "Cid's lease went with him");
        assert_eq!(Error::find(&state.guest_edit("t-cid", None, Edit::Chat("late".into()), None).unwrap_err()), Some(&Error::Expired));
        // Dan renames himself: his lease moves with him, so it binds others and not him.
        state.edit("Dan", Edit::Rename("Daniel".into()), false)?;
        let line = line(&state, 1);
        let recaption = |line: &Line| Edit::UpdateLine { expected: line.clone(), line: Line { caption: "Mine".into(), ..line.clone() } };
        let refused = state.edit("Ann", recaption(&line), true).unwrap_err();
        assert_eq!(Error::find(&refused), Some(&Error::Locked { by: "Daniel".into() }));
        assert_eq!(state.peer_hints("Ann", "media/backing.wav", "192.0.2.9".parse()?).iter().map(|hint| hint.name.as_str()).collect::<Vec<_>>(), ["Daniel"]);
        state.moderators.insert("Daniel".into());
        state.edit("Daniel", recaption(&line), false)?;
        Ok(())
    }

    #[test]
    fn peer_hints_offer_only_online_holders_reachable_from_the_asker() -> Result<()> {
        let mut state = State::new("Ann".into(), scene(), Vec::new());
        for (token, name) in [("1", "Bob"), ("2", "Cid"), ("3", "Dan"), ("4", "Eve"), ("5", "Fay")] {
            guest(&mut state, token, name);
        }
        offer(&mut state, "Bob", 4001, "192.0.2.1");
        offer(&mut state, "Cid", 4002, "127.0.0.1");
        offer(&mut state, "Dan", 0, "192.0.2.3");
        offer(&mut state, "Eve", 4004, "192.0.2.4");
        offer(&mut state, "Gus", 4005, "192.0.2.5");
        // A forged key or an oversized list is not an offer.
        state.report_peer("Fay", Some(PeerInfo { port: 4006, key: "not hex".into(), have: vec!["media/backing.wav".into()] }), "192.0.2.6".parse()?);
        state.peers_info.get_mut("Eve").context("Eve")?.2 = Instant::now() - PEER_TTL;
        let names = |state: &mut State, asker: &str, from: &str| -> Result<Vec<String>> {
            Ok(state.peer_hints(asker, "media/backing.wav", from.parse()?).into_iter().map(|hint| hint.name).collect())
        };
        // Cid shares from this computer only; Dan serves nothing; Eve stopped reporting; Gus is
        // not in the room; Fay's offer was malformed; nobody is offered to themselves.
        assert_eq!(names(&mut state, "Ann", "198.51.100.1")?, ["Bob"]);
        assert_eq!(names(&mut state, "Ann", "127.0.0.1")?, ["Bob", "Cid"]);
        assert_eq!(names(&mut state, "Bob", "127.0.0.1")?, ["Cid"]);
        let hint = state.peer_hints("Ann", "media/backing.wav", "198.51.100.1".parse()?).remove(0);
        assert_eq!((hint.address.as_str(), hint.key.len()), ("192.0.2.1:4001", 64));
        assert!(names(&mut state, "Ann", "198.51.100.1")?.len() == 1 && state.peer_hints("Ann", "media/other.wav", "127.0.0.1".parse()?).is_empty());
        Ok(())
    }

    /// What an edit does for the host, a moderator, the owner of the Hero role and another
    /// guest, in Dub and in Edit mode.
    #[test]
    fn permissions_by_participant_and_mode() -> Result<()> {
        const ACTORS: [&str; 4] = ["Ann", "Mod", "Own", "Oth"];
        let base = |edit_mode: bool| -> State {
            let mut scene = scene();
            scene.editor_mode = if edit_mode { EditorMode::Edit } else { EditorMode::Dub };
            scene.role_claims.insert("Hero".into(), "Own".into());
            scene.lines[0].take = Take { recorded_by: Some("Own".into()), ..take("own") };
            scene.media.audio_tracks = vec![crate::model::AudioTrack { index: 0, asset: "media/track.m4a".into(), label: "Main".into(), language: String::new(), codec: String::new() }];
            scene.voice_presets.insert(
                "p1".into(),
                crate::model::Preset { id: "p1".into(), name: "Radio".into(), effects: Vec::new(), pitch: None, created_by: "Oth".into(), revision: 1, icon: None, role: None },
            );
            let trash = vec![Line { id: 9, character: "Friend".into(), caption: "Gone".into(), start: 9.0, end: 9.5, ..Line::default() }];
            let mut state = State::new("Ann".into(), scene, trash);
            for (token, name) in [("t-mod", "Mod"), ("t-own", "Own"), ("t-oth", "Oth")] {
                guest(&mut state, token, name);
            }
            state.moderators.insert("Mod".into());
            state
        };
        let first = line(&base(false), 1);
        let second = line(&base(false), 2);
        let changed = |line: &Line, change: &dyn Fn(&mut Line)| {
            let mut next = line.clone();
            change(&mut next);
            (line.clone(), next)
        };
        let update = |line: &Line, change: &dyn Fn(&mut Line)| {
            let (expected, line) = changed(line, change);
            Edit::UpdateLine { expected, line }
        };
        let mut patch = Patch::line(&second, &second);
        patch.value.caption = "Patched".into();
        let preset = |op| Edit::Scene(SceneOp::Preset(op));
        let voice = |role: &str| Edit::Scene(SceneOp::RoleVoice { role: role.into(), effects: Vec::new(), pitch: 1.0, icon: None });
        // Outcomes for Ann, Mod, Own and Oth in Dub mode, then in Edit mode (Y: applied).
        let cases: Vec<(&str, Edit, &str)> = vec![
            ("claim a free role", Edit::ClaimRole { role: "Friend".into(), release: false }, "YYYY YYYY"),
            ("claim a taken role", Edit::ClaimRole { role: "Hero".into(), release: false }, "YNYN YNYN"),
            ("release a taken role", Edit::ClaimRole { role: "Hero".into(), release: true }, "YYYN YYYN"),
            ("claim a missing role", Edit::ClaimRole { role: "Nobody".into(), release: false }, "NNNN NNNN"),
            ("claim a free line", Edit::ClaimLine { id: 2, release: false }, "YYYY YYYY"),
            ("claim a line of a taken role", Edit::ClaimLine { id: 1, release: false }, "YNYN YNYN"),
            ("claim a missing line", Edit::ClaimLine { id: 99, release: false }, "NNNN NNNN"),
            ("switch the mode", Edit::SetEditMode(true), "YYNN YYNN"),
            ("protect timings", Edit::ProtectTimings(true), "YYNN YYNN"),
            ("create a line", Edit::Scene(SceneOp::CreateLine(Line { character: "Friend".into(), start: 20.0, end: 21.0, ..Line::default() })), "NNNN YYYY"),
            ("create an overlong line", Edit::Scene(SceneOp::CreateLine(Line { character: "Friend".into(), caption: "x".repeat(2_001), start: 20.0, end: 21.0, ..Line::default() })), "NNNN NNNN"),
            ("create a line ending first", Edit::Scene(SceneOp::CreateLine(Line { character: "Friend".into(), start: 21.0, end: 20.0, ..Line::default() })), "NNNN NNNN"),
            ("create a line of no role", Edit::Scene(SceneOp::CreateLine(Line { character: String::new(), start: 20.0, end: 21.0, ..Line::default() })), "NNNN NNNN"),
            ("delete a line", Edit::Scene(SceneOp::DeleteLines(vec![2])), "NNNN YYYY"),
            ("move a track", Edit::Scene(SceneOp::MoveTrack { role: "Friend".into(), index: 0 }), "NNNN YYYY"),
            ("rename a track", Edit::Scene(SceneOp::RenameTrack { from: "Friend".into(), to: "Buddy".into() }), "NNNN YYYY"),
            ("delete a track", Edit::Scene(SceneOp::DeleteTrack { role: "Friend".into(), transfer: Some("Hero".into()) }), "NNNN YYYY"),
            ("restore from the trash", Edit::Scene(SceneOp::RestoreLines(vec![9])), "NNNN YYNN"),
            ("purge the trash", Edit::Scene(SceneOp::PurgeLines(vec![9])), "YNNN YYNN"),
            ("recast an owned line", Edit::Scene(SceneOp::SetCharacter { ids: vec![1], character: "Friend".into() }), "YYYN YYYY"),
            ("recast a free line", Edit::Scene(SceneOp::SetCharacter { ids: vec![2], character: "Hero".into() }), "YYNN YYYY"),
            ("add a track", Edit::Scene(SceneOp::AddTrack("Extra".into())), "YNNN YYYY"),
            ("change the mix", Edit::Scene(SceneOp::ProjectMix(crate::model::Mix { auto_duck_amount: 0.5, ..crate::model::Mix::default() })), "YYNN YYYY"),
            ("voice a claimed role", voice("Hero"), "YYYN YYYN"),
            ("voice a free role", voice("Friend"), "YYNN YYNN"),
            ("pick video audio tracks", Edit::Scene(SceneOp::AudioTracks { original: 0, backing: -1 }), "YNNN YNNN"),
            ("create a preset", preset(PresetOp::Create { id: "p2".into(), name: "Phone".into(), icon: None, effects: Vec::new(), pitch: None, created_by: "Ann".into() }), "YYYY YYYY"),
            ("rename someone's preset", preset(PresetOp::Rename { id: "p1".into(), name: "Walkie".into() }), "YYNY YYNY"),
            ("delete someone's preset", preset(PresetOp::Delete { id: "p1".into() }), "YYNY YYNY"),
            ("cast at random", Edit::RandomCast, "YYNN NNNN"),
            ("reset claims", Edit::ResetClaims, "YYNN YYNN"),
            ("pause everyone", Edit::ForcePause, "YYNN YYNN"),
            ("start a screening", Edit::WatchStart { position: 1.0, rate: 1.0 }, "YNNN YNNN"),
            ("start at an invalid rate", Edit::WatchStart { position: 1.0, rate: 0.5 }, "NNNN NNNN"),
            ("start beyond 12 hours", Edit::WatchStart { position: 50_000.0, rate: 1.0 }, "NNNN NNNN"),
            ("sync without a screening", Edit::WatchSync { playing: true, position: 1.0, rate: 1.0 }, "NNNN NNNN"),
            ("stop a screening", Edit::WatchStop, "YNNN YNNN"),
            ("switch Blind Mode", Edit::BlindMode(true), "YYNN YYNN"),
            ("reveal takes", Edit::RevealTakes, "YYNN YYNN"),
            ("hide one's own takes", Edit::BlindPreference(true), "YYYY YYYY"),
            ("make a moderator", Edit::SetModerator { participant: "Oth".into(), enabled: true }, "YNNN YNNN"),
            ("make an absent moderator", Edit::SetModerator { participant: "Gone".into(), enabled: true }, "NNNN NNNN"),
            ("remove a participant", Edit::DisconnectParticipant("Oth".into()), "YNNN YNNN"),
            ("let removed devices back", Edit::UnbanAll, "YNNN YNNN"),
            ("retitle the scene", Edit::SetTitle("Another".into()), "YNNN YNNN"),
            ("reset the background", Edit::SetBacking(None), "YNNN YNNN"),
            ("import lines", Edit::ImportLines(vec![Line { character: "Friend".into(), start: 30.0, end: 31.0, ..Line::default() }]), "YNNN YNNN"),
            ("install a take directly", Edit::InstallTake { line: 2, previous: None, take: Box::new(take("direct")) }, "YNNN YNNN"),
            ("chat", Edit::Chat("Hello".into()), "YYYY YYYY"),
            ("chat blanks", Edit::Chat(" \n ".into()), "NNNN NNNN"),
            ("chat 1000 characters", Edit::Chat("я".repeat(1000)), "YYYY YYYY"),
            ("chat 1001 characters", Edit::Chat("я".repeat(1001)), "NNNN NNNN"),
            ("set one's microphone", Edit::ActorAudio { noise: crate::model::NoiseSetting::default(), delay: 120.0 }, "YYYY YYYY"),
            ("set an absurd delay", Edit::ActorAudio { noise: crate::model::NoiseSetting::default(), delay: 5_000.0 }, "NNNN NNNN"),
            ("mark a line as recording", Edit::Recording(Some(1)), "YNYN YNNN"),
            ("mark a free line as recording", Edit::Recording(Some(2)), "YNNN YNNN"),
            ("stop recording", Edit::Recording(None), "YYYY YYYY"),
            ("mark a missing line", Edit::Recording(Some(99)), "NNNN NNNN"),
            ("patch a caption", Edit::PatchLines(vec![patch]), "NNNN YYYY"),
            ("recaption an owned line", update(&first, &|line| line.caption = "Mine".into()), "YYYN YYYN"),
            ("ask for a retake", update(&first, &|line| line.needs_retake = true), "YYNN YYNN"),
            ("ask for a retake while recaptioning", update(&first, &|line| { line.caption = "Mine".into(); line.needs_retake = true; }), "YYNN YYNN"),
            ("remove the take", update(&first, &|line| line.take = Take::default()), "YYYN YYYN"),
            ("smuggle in a recording", update(&first, &|line| line.take = take("forged")), "YNNN YNNN"),
            ("recast through an update", update(&first, &|line| line.character = "Friend".into()), "YNNN YNNN"),
            ("update a stale copy", Edit::UpdateLine { expected: Line { caption: "Old".into(), ..first.clone() }, line: first.clone() }, "NNNN NNNN"),
            ("update lines in a batch", Edit::UpdateLines(vec![changed(&second, &|line| line.caption = "A".into()), changed(&first, &|line| line.caption = "B".into())]), "YYNN YYNN"),
            ("undo without edits", Edit::UndoCaptionEdit, "NNNN NNNN"),
            ("redo without undo", Edit::Redo, "NNNN NNNN"),
        ];
        let mut mismatches = Vec::new();
        for (name, edit, expected) in cases {
            let expected: Vec<bool> = expected.chars().filter(|mark| !mark.is_whitespace()).map(|mark| mark == 'Y').collect();
            assert_eq!(expected.len(), 8, "{name}");
            for (index, allowed) in expected.into_iter().enumerate() {
                let (edit_mode, actor) = (index >= 4, ACTORS[index % 4]);
                let mut state = base(edit_mode);
                let before = state.snapshot();
                let result = state.edit(actor, edit.clone(), actor == "Ann");
                let after = state.snapshot();
                if result.is_ok() != allowed {
                    mismatches.push(format!("{name}: {actor} in {} mode {} ({:?})", if edit_mode { "Edit" } else { "Dub" }, if allowed { "refused" } else { "allowed" }, result.err()));
                } else if result.is_err() {
                    assert_eq!(before, after, "A refusal changes nothing: {name}, {actor}");
                } else {
                    assert!(after.revision > before.revision, "{name}, {actor}");
                }
            }
        }
        assert!(mismatches.is_empty(), "{}", mismatches.join("\n"));
        // A moderator who owns nothing reviews lines: retake notes only, the caption stays.
        let mut state = base(true);
        state.edit("Mod", update(&first, &|line| { line.caption = "Hijack".into(); line.needs_retake = true; }), false)?;
        assert_eq!((line(&state, 1).caption.as_str(), line(&state, 1).needs_retake), ("Line 1", true));
        Ok(())
    }

    #[test]
    fn edit_leases_bind_others_in_edit_mode_until_they_expire() -> Result<()> {
        let mut state = State::new("Ann".into(), scene(), Vec::new());
        state.scene.editor_mode = EditorMode::Edit;
        state.scene.lines[0].take = take("one");
        guest(&mut state, "t-bob", "Bob");
        guest(&mut state, "t-cid", "Cid");
        state.report_presence("Bob", Presence { editing: vec![1, 2], ..Presence::default() });
        let locked = |result: Result<()>| result.err().and_then(|error| Error::find(&error).cloned());
        let bob = Some(Error::Locked { by: "Bob".into() });
        let recaption = |state: &State, id: u64| {
            let line = line(state, id);
            let mut patch = Patch::line(&line, &line);
            patch.value.caption = "Changed".into();
            Edit::PatchLines(vec![patch])
        };
        // Text, timing, role and deletion of a leased line wait for Bob, the host's too.
        assert_eq!(locked(state.edit("Cid", recaption(&state, 2), false)), bob);
        assert_eq!(locked(state.edit("Ann", recaption(&state, 2), true)), bob);
        assert_eq!(locked(state.edit("Ann", Edit::Scene(SceneOp::DeleteLines(vec![3, 2])), true)), bob);
        assert_eq!(locked(state.edit("Ann", Edit::Scene(SceneOp::SetCharacter { ids: vec![2], character: "Hero".into() }), true)), bob);
        let first = line(&state, 1);
        let moved = Line { start: first.start + 0.1, end: first.end + 0.1, ..first.clone() };
        assert_eq!(locked(state.edit("Ann", Edit::UpdateLine { expected: first.clone(), line: moved }, true)), bob);
        // A retake note is not a text change, other lines are free, and Bob edits his own.
        state.edit("Ann", Edit::UpdateLine { expected: first.clone(), line: Line { needs_retake: true, ..first } }, true)?;
        state.edit("Cid", recaption(&state, 3), false)?;
        state.edit("Bob", recaption(&state, 2), false)?;
        // Dub mode has no leases.
        state.scene.editor_mode = EditorMode::Dub;
        state.edit("Ann", Edit::Scene(SceneOp::SetCharacter { ids: vec![2], character: "Hero".into() }), true)?;
        state.scene.editor_mode = EditorMode::Edit;
        // A lease Bob stops renewing lapses.
        state.presence.get_mut("Bob").context("lease")?.1 = Instant::now() - PRESENCE_TTL;
        state.edit("Cid", recaption(&state, 2), false)?;
        // Invalid presence does not take a lease.
        assert!(!state.report_presence("Cid", Presence { editing: (0..2_001).collect(), ..Presence::default() }));
        state.edit("Bob", recaption(&state, 1), false)?;
        Ok(())
    }
}
