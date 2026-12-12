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
    archive::Asset,
    editor::{self, PresetOp, SceneOp},
    model::{EditorMode, Line, Scene, nickname, timestamp_ms},
    permissions,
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

/// Recently applied edit operations, so that a replayed edit applies once.
const OPERATION_MEMORY: usize = 500;

/// Presence older than this is dropped, healing lost updates.
pub(super) const PRESENCE_TTL: Duration = Duration::from_secs(6);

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
    pub(super) banned: BTreeSet<String>,
    pub(super) removed: BTreeSet<String>,
    pub(super) failures: VecDeque<Instant>,
    /// Devices that joined with the right code: wrong codes of others do not lock them out.
    pub(super) admitted: BTreeSet<String>,
    pub(super) recording: BTreeMap<String, (u64, Instant)>,
    pub(super) presence: BTreeMap<String, (Presence, Instant)>,
    pub(super) sessions: Vec<crate::workspace::Entry>,
    pub(super) active_session: Option<String>,
    pub(super) operations: VecDeque<String>,
    /// Guests' peer servers: info, the address they connect from, and when reported.
    pub(super) peers_info: BTreeMap<String, (PeerInfo, Option<std::net::IpAddr>, Instant)>,
    /// Sizes and hashes of room files, computed once.
    pub(super) asset_info: BTreeMap<String, Asset>,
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
            presence: BTreeMap::new(),
            sessions: Vec::new(),
            active_session: None,
            operations: VecDeque::new(),
            peers_info: BTreeMap::new(),
            asset_info: BTreeMap::new(),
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
        self.scene = scene;
        self.trash = trash;
        self.undo.clear();
        self.redo.clear();
        self.recording.clear();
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
            if let Some(steps) = history.remove(from) {
                history.insert(to.to_owned(), steps);
            }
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
            Edit::UndoCaptionEdit => return self.step(author, false),
            Edit::Redo => return self.step(author, true),
            _ => {}
        }
        let before = edit.undoable().then(|| (self.scene.clone(), self.trash.clone()));
        self.apply(author, edit, host)?;
        if let Some((scene, trash)) = before {
            let change = Change::between(&scene, &trash, &self.scene, &self.trash)?;
            if !change.is_empty() {
                let steps = self.undo.entry(author.to_owned()).or_default();
                if steps.len() == HISTORY {
                    steps.remove(0);
                }
                steps.push(change);
                self.redo.remove(author);
            }
        }
        Ok(())
    }

    /// Undoes (or redoes) the author's latest step, if what it changed is still as it left it.
    fn step(&mut self, author: &str, redo: bool) -> Result<()> {
        let (from, to) = if redo { (&mut self.redo, &mut self.undo) } else { (&mut self.undo, &mut self.redo) };
        let change = from.get(author).and_then(|steps| steps.last()).ok_or(Error::NothingToUndo)?;
        let inverse = change.revert(&mut self.scene, &mut self.trash)?;
        from.get_mut(author).map(Vec::pop);
        let steps = to.entry(author.to_owned()).or_default();
        if steps.len() == HISTORY {
            steps.remove(0);
        }
        steps.push(inverse);
        self.revision += 1;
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
        let gone: Vec<String> = self
            .clients
            .values()
            .filter(|peer| peer.seen.elapsed() >= Duration::from_secs(60))
            .map(|peer| peer.author.clone())
            .collect();
        if !gone.is_empty() {
            self.clients
                .retain(|_, peer| peer.seen.elapsed() < Duration::from_secs(60));
            self.moderators
                .retain(|name| self.clients.values().any(|peer| &peer.author == name));
            for author in &gone {
                self.forget_marks(author);
            }
            self.revision += 1;
        }
    }

    /// Drops what a participant who left still showed: a line being recorded, an edit
    /// lease and the media it offered.
    fn forget_marks(&mut self, author: &str) {
        self.recording.remove(author);
        self.presence.remove(author);
        self.peers_info.remove(author);
    }

    pub(super) fn authorize(&mut self, token: &str) -> Result<String> {
        ensure!(!self.removed.contains(token), Error::Removed);
        self.refresh_presence();
        let peer = self
            .clients
            .get_mut(token)
            .ok_or(Error::Expired)?;
        peer.seen = Instant::now();
        Ok(peer.author.clone())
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
                    .filter(|(_, (_, at))| at.elapsed() < Duration::from_secs(900))
                    .map(|(name, (line, _))| (name.clone(), *line))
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
                    Some(id) => {
                        ensure!(self.scene.lines.iter().any(|line| line.id == id), Error::LineUnavailable);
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
                for line in &mut self.scene.lines {
                    if line.claimed_by.as_deref() == Some(author) {
                        line.claimed_by = Some(next.clone());
                    }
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
                    for line in self.scene.lines.iter_mut().filter(|line| line.take.asset.is_some()) {
                        line.take.blind_revealed = false;
                    }
                }
            }
            Edit::BlindPreference(enabled) => {
                self.scene.blind_players.retain(|name| name != author);
                if enabled {
                    self.scene.blind_players.push(author.to_owned());
                    for line in &mut self.scene.lines {
                        if line.take.asset.is_some() && line.take.recorded_by.as_deref() == Some(author) {
                            line.take.blind_revealed = false;
                        }
                    }
                }
            }
            Edit::RevealTakes => {
                ensure!(moderator, "Only the host or a moderator can do this");
                for line in self.scene.lines.iter_mut().filter(|line| line.take.asset.is_some()) {
                    line.take.blind_revealed = true;
                }
                self.system("system.takesRevealed", &[("nick", author)], format!("👁 {author} revealed the takes"));
            }
            Edit::Scene(op) => {
                let editing = self.scene.editor_mode == EditorMode::Edit;
                let allowed = match &op {
                    SceneOp::CreateLine(_)
                    | SceneOp::DeleteLines(_)
                    | SceneOp::MoveTrack { .. }
                    | SceneOp::DeleteTrack { .. }
                    | SceneOp::RenameTrack { .. } => editing,
                    SceneOp::AddTrack(_) => permissions::can_add_track(&self.scene, host),
                    SceneOp::RestoreLines(_) => editing && moderator,
                    SceneOp::PurgeLines(_) => host,
                    SceneOp::SetCharacter { ids, .. } => {
                        editing
                            || moderator
                            || ids.iter().all(|id| {
                                self.scene
                                    .lines
                                    .iter()
                                    .find(|line| line.id == *id)
                                    .is_some_and(|line| permissions::owns(&self.scene, line, author))
                            })
                    }
                    SceneOp::ProjectMix(_) => permissions::can_mix(&self.scene, moderator),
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
                match &op {
                    SceneOp::DeleteLines(ids) | SceneOp::SetCharacter { ids, .. } => self.leased(author, ids)?,
                    _ => {}
                }
                let mut op = op;
                if let SceneOp::Preset(PresetOp::Create { created_by, .. }) = &mut op {
                    *created_by = author.to_owned();
                }
                ensure!(
                    allowed,
                    if editing { "Only the host or a moderator can do this" } else { "Switch to Edit mode first" }
                );
                editor::apply_op(&mut self.scene, &mut self.trash, op)?;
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
                } else {
                    self.moderators.remove(&participant);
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
            Edit::UndoCaptionEdit | Edit::Redo => bail!("Undo is not an edit of its own"),
            Edit::SetTitle(title) => {
                ensure!(host, "This change requires the host");
                let title = title.trim();
                ensure!(!title.is_empty(), "Enter a scene title");
                self.scene.title = title.to_owned();
                self.scene.validate()?;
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
                let mut scene = self.scene.clone();
                let mut next_id = scene.lines.iter().chain(&self.trash).map(|line| line.id).max().unwrap_or(0) + 1;
                // The placeholder role of a new scene gives way to the imported ones.
                if scene.lines.is_empty() && scene.roles == ["Character"] {
                    scene.roles.clear();
                }
                for mut line in lines {
                    if !scene.roles.contains(&line.character) {
                        scene.roles.push(line.character.clone());
                    }
                    line.id = next_id;
                    next_id += 1;
                    scene.lines.push(line);
                }
                scene.validate()?;
                self.scene = scene;
            }
            Edit::InstallTake { line, previous, take } => {
                // Guests' takes arrive as uploads (`Request::Record`).
                ensure!(host, "This change requires the host");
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
                    host || current.is_none_or(|owner| owner == author),
                    "The role is already claimed"
                );
                if release {
                    self.scene.role_claims.remove(&role);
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
                    permissions::can_claim_line(&self.scene, &self.scene.lines[index], author, host),
                    "The line is already claimed"
                );
                self.scene.lines[index].claimed_by = (!release).then(|| author.into());
            }
            Edit::UpdateLines(changes) => {
                ensure!(changes.len() <= crate::model::MAX_LINES, "Too many lines");
                let (scene, notices) = (self.scene.clone(), self.signals.notices.clone());
                for (expected, line) in changes {
                    if let Err(error) = self.apply(author, Edit::UpdateLine { expected, line }, host) {
                        self.scene = scene;
                        self.signals.notices = notices;
                        return Err(error);
                    }
                }
            }
            Edit::UpdateLine { expected, mut line } => {
                if expected.caption != line.caption || expected.start != line.start || expected.end != line.end || expected.character != line.character {
                    self.leased(author, &[line.id])?;
                }
                let index = self
                    .scene
                    .lines
                    .iter()
                    .position(|stored| stored.id == line.id)
                    .ok_or(Error::LineUnavailable)?;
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
                let notice = (!previous.needs_retake && line.needs_retake).then(|| {
                    // `sceneReview`: whoever recorded the take, otherwise the owner of the line.
                    let owner = previous
                        .take
                        .recorded_by
                        .as_deref()
                        .or_else(|| self.scene.owner(previous))
                        .map(str::to_owned);
                    (owner, previous.id, line.retake_comment.clone().unwrap_or_default())
                });
                let original = std::mem::replace(&mut self.scene.lines[index], line);
                if let Err(error) = self.scene.validate() {
                    if let Some(previous) = self
                        .scene
                        .lines
                        .iter_mut()
                        .find(|line| line.id == original.id)
                    {
                        *previous = original;
                    }
                    return Err(error);
                }
                // Only a change the room keeps notifies the owner.
                if let Some((Some(owner), id, comment)) = notice
                    && owner != author
                {
                    let serial = self.signals.notices.last().map_or(0, |notice| notice.serial) + 1;
                    self.signals.notices.push(Notice { serial, to: owner, line: id, by: author.into(), comment });
                    if self.signals.notices.len() > 30 {
                        self.signals.notices.remove(0);
                    }
                }
            }
        }
        self.revision += 1;
        Ok(())
    }

    /// Applies a guest's edit; an `operation` seen before is acknowledged without applying.
    pub(super) fn guest_edit(&mut self, token: &str, edit: Edit, operation: Option<String>) -> Result<()> {
        let author = self.authorize(token)?;
        let seen = operation.as_ref().is_some_and(|id| self.operations.contains(id));
        if !seen {
            self.edit(&author, edit, false)?;
            if let Some(id) = operation {
                if self.operations.len() == OPERATION_MEMORY {
                    self.operations.pop_front();
                }
                self.operations.push_back(id);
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
        Ok(())
    }
}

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
    fn departed_and_silent_guests_leave_no_marks_behind() -> Result<()> {
        let mut state = State::new("Ann".into(), scene(), Vec::new());
        state.scene.editor_mode = EditorMode::Edit;
        for (token, name) in [("t-bob", "Bob"), ("t-cid", "Cid"), ("t-dan", "Dan")] {
            guest(&mut state, token, name);
            state.edit(name, Edit::Recording(Some(1)), false)?;
            offer(&mut state, name, 4000, "192.0.2.7");
        }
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
        assert_eq!(Error::find(&state.guest_edit("t-cid", Edit::Chat("late".into()), None).unwrap_err()), Some(&Error::Expired));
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
}
