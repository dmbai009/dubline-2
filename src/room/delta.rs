//! Room updates as differences between two snapshots, so that a live session sends what
//! changed instead of the whole room. Deltas come from comparing states, never from
//! replaying edits: the room's edits are not deterministic on another computer (random
//! casts, time stamps, new identifiers, takes). The tracks and clips of Free scenes travel
//! row by row like lines.
use super::{Message, Snapshot};
use crate::model::{Clip, FreeTrack, Keyed, Line, Scene};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};

/// What turns the snapshot of revision `from` into the one of revision `to`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Delta {
    pub from: u64,
    pub to: u64,
    /// Changed snapshot fields besides the scene, chat and trash.
    #[serde(default, skip_serializing_if = "Fields::is_empty")]
    pub room: Fields,
    /// Changed scene fields besides its lines.
    #[serde(default, skip_serializing_if = "Fields::is_empty")]
    pub scene: Fields,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lines: Option<Rows>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trash: Option<Rows>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chat: Option<Chat>,
    /// Free tracks and clips (protocol 6; never set for Dub scenes).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tracks: Option<Rows<FreeTrack>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub clips: Option<Rows<Clip>>,
    /// [`digest`] of the resulting snapshot, so that a receiver notices any drift.
    pub digest: u64,
}

/// Fields replaced whole, by their serialized name.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Fields {
    #[serde(default, skip_serializing_if = "Map::is_empty")]
    pub set: Map<String, Value>,
    /// Fields that are no longer serialized (they take their default value).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unset: Vec<String>,
}

impl Fields {
    pub fn is_empty(&self) -> bool {
        self.set.is_empty() && self.unset.is_empty()
    }
}

/// Changes to a list of rows (lines, tracks or clips), matched by their key.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(bound(serialize = "T: Serialize", deserialize = "T: serde::de::DeserializeOwned"))]
pub enum Rows<T: Keyed = Line> {
    /// The whole list, when keys are not unique.
    Replace(Vec<T>),
    Patch {
        /// New and changed rows; new ones go to the end unless `order` says otherwise.
        #[serde(default = "Vec::new", skip_serializing_if = "Vec::is_empty")]
        upsert: Vec<T>,
        #[serde(default = "Vec::new", skip_serializing_if = "Vec::is_empty")]
        remove: Vec<T::Key>,
        /// The keys in their new order, sent only when the order changed.
        #[serde(default = "none", skip_serializing_if = "Option::is_none")]
        order: Option<Vec<T::Key>>,
    },
}

fn none<T>() -> Option<T> {
    None
}

/// Chat changes: the oldest `drop` messages leave and `append` arrive.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Chat {
    pub drop: usize,
    pub append: Vec<Message>,
}

impl Delta {
    pub fn is_empty(&self) -> bool {
        self.room.is_empty()
            && self.scene.is_empty()
            && self.lines.is_none()
            && self.trash.is_none()
            && self.chat.is_none()
            && self.tracks.is_none()
            && self.clips.is_none()
    }
}

/// A short fingerprint of a whole snapshot.
pub fn digest(snapshot: &Snapshot) -> Result<u64> {
    let bytes = serde_json::to_vec(snapshot)?;
    let hash = Sha256::digest(&bytes);
    Ok(u64::from_be_bytes(hash[..8].try_into()?))
}

/// The change from `prev` to `next`.
pub fn diff(prev: &Snapshot, next: &Snapshot) -> Result<Delta> {
    Ok(Delta {
        from: prev.revision,
        to: next.revision,
        room: fields(&object(&room_head(prev))?, &object(&room_head(next))?, &["revision", "scene", "chat", "trash"]),
        scene: fields(&object(&scene_head(&prev.scene))?, &object(&scene_head(&next.scene))?, &["lines", "tracks", "clips"]),
        lines: rows(&prev.scene.lines, &next.scene.lines),
        trash: rows(&prev.trash, &next.trash),
        chat: chat(&prev.chat, &next.chat),
        tracks: rows(&prev.scene.tracks, &next.scene.tracks),
        clips: rows(&prev.scene.clips, &next.scene.clips),
        digest: digest(next)?,
    })
}

/// Applies `delta` to the snapshot of its `from` revision. On an error the snapshot is
/// left in an unknown state and has to be replaced by a full one.
pub fn apply(snapshot: &mut Snapshot, delta: &Delta) -> Result<()> {
    ensure!(snapshot.revision == delta.from, "The room update does not follow the current revision");
    if !delta.room.is_empty() {
        let scene = std::mem::take(&mut snapshot.scene);
        let chat = std::mem::take(&mut snapshot.chat);
        let trash = std::mem::take(&mut snapshot.trash);
        let mut map = object(&*snapshot)?;
        patch(&mut map, &delta.room);
        *snapshot = serde_json::from_value(Value::Object(map))?;
        (snapshot.scene, snapshot.chat, snapshot.trash) = (scene, chat, trash);
    }
    if !delta.scene.is_empty() {
        let lines = std::mem::take(&mut snapshot.scene.lines);
        let tracks = std::mem::take(&mut snapshot.scene.tracks);
        let clips = std::mem::take(&mut snapshot.scene.clips);
        let mut map = object(&snapshot.scene)?;
        patch(&mut map, &delta.scene);
        snapshot.scene = serde_json::from_value(Value::Object(map))?;
        (snapshot.scene.lines, snapshot.scene.tracks, snapshot.scene.clips) = (lines, tracks, clips);
    }
    if let Some(change) = &delta.tracks {
        apply_rows(&mut snapshot.scene.tracks, change)?;
    }
    if let Some(change) = &delta.clips {
        apply_rows(&mut snapshot.scene.clips, change)?;
    }
    if let Some(change) = &delta.lines {
        apply_rows(&mut snapshot.scene.lines, change)?;
    }
    if let Some(change) = &delta.trash {
        apply_rows(&mut snapshot.trash, change)?;
    }
    if let Some(Chat { drop, append }) = &delta.chat {
        ensure!(*drop <= snapshot.chat.len(), "Invalid chat update");
        snapshot.chat.drain(..drop);
        snapshot.chat.extend(append.iter().cloned());
    }
    snapshot.revision = delta.to;
    Ok(())
}

pub(super) fn object<T: Serialize>(value: &T) -> Result<Map<String, Value>> {
    match serde_json::to_value(value)? {
        Value::Object(map) => Ok(map),
        _ => anyhow::bail!("Expected a JSON object"),
    }
}

/// The snapshot without its large parts. Listing every field keeps this in step with
/// [`Snapshot`]: a new field does not compile until it is handled here.
fn room_head(snapshot: &Snapshot) -> Snapshot {
    let Snapshot { revision, scene: _, participants, moderators, chat: _, signals, trash: _, version, sessions, active_session } =
        snapshot;
    Snapshot {
        revision: *revision,
        scene: Scene::default(),
        participants: participants.clone(),
        moderators: moderators.clone(),
        chat: Vec::new(),
        signals: signals.clone(),
        trash: Vec::new(),
        version: version.clone(),
        sessions: sessions.clone(),
        active_session: active_session.clone(),
    }
}

/// The scene without its lines, tracks and clips (see [`room_head`]).
pub(super) fn scene_head(scene: &Scene) -> Scene {
    let Scene {
        title,
        kind,
        editor_mode,
        protect_timings,
        blind_mode,
        blind_players,
        roles,
        lines: _,
        media,
        role_claims,
        role_effects,
        voice_presets,
        audio_metadata,
        take_latency,
        mix,
        noise_reduction,
        scene_kind,
        tracks: _,
        clips: _,
    } = scene;
    Scene {
        title: title.clone(),
        kind: kind.clone(),
        editor_mode: editor_mode.clone(),
        protect_timings: *protect_timings,
        blind_mode: *blind_mode,
        blind_players: blind_players.clone(),
        roles: roles.clone(),
        lines: Vec::new(),
        media: media.clone(),
        role_claims: role_claims.clone(),
        role_effects: role_effects.clone(),
        voice_presets: voice_presets.clone(),
        audio_metadata: audio_metadata.clone(),
        take_latency: take_latency.clone(),
        mix: mix.clone(),
        noise_reduction: noise_reduction.clone(),
        scene_kind: *scene_kind,
        tracks: Vec::new(),
        clips: Vec::new(),
    }
}

fn fields(prev: &Map<String, Value>, next: &Map<String, Value>, skip: &[&str]) -> Fields {
    let mut change = Fields::default();
    for (key, value) in next {
        if !skip.contains(&key.as_str()) && prev.get(key) != Some(value) {
            change.set.insert(key.clone(), value.clone());
        }
    }
    for key in prev.keys() {
        if !skip.contains(&key.as_str()) && !next.contains_key(key) {
            change.unset.push(key.clone());
        }
    }
    change
}

fn patch(map: &mut Map<String, Value>, change: &Fields) {
    for key in &change.unset {
        map.remove(key);
    }
    for (key, value) in &change.set {
        map.insert(key.clone(), value.clone());
    }
}

fn unique<T: Keyed>(rows: &[T]) -> bool {
    let mut seen = BTreeSet::new();
    rows.iter().all(|row| seen.insert(row.key()))
}

fn rows<T: Keyed>(prev: &[T], next: &[T]) -> Option<Rows<T>> {
    if prev == next {
        return None;
    }
    if !unique(prev) || !unique(next) {
        return Some(Rows::Replace(next.to_vec()));
    }
    let before: BTreeMap<T::Key, &T> = prev.iter().map(|row| (row.key(), row)).collect();
    let after: BTreeSet<T::Key> = next.iter().map(Keyed::key).collect();
    let remove: Vec<T::Key> = prev.iter().map(Keyed::key).filter(|key| !after.contains(key)).collect();
    let upsert: Vec<T> = next.iter().filter(|row| before.get(&row.key()) != Some(row)).cloned().collect();
    // Without an order, survivors keep their places and new rows follow them.
    let implied = prev
        .iter()
        .map(Keyed::key)
        .filter(|key| after.contains(key))
        .chain(next.iter().map(Keyed::key).filter(|key| !before.contains_key(key)));
    let actual: Vec<T::Key> = next.iter().map(Keyed::key).collect();
    let order = (!implied.eq(actual.iter().cloned())).then_some(actual);
    Some(Rows::Patch { upsert, remove, order })
}

fn apply_rows<T: Keyed>(rows: &mut Vec<T>, change: &Rows<T>) -> Result<()> {
    match change {
        Rows::Replace(next) => *rows = next.clone(),
        Rows::Patch { upsert, remove, order } => {
            let remove: BTreeSet<&T::Key> = remove.iter().collect();
            rows.retain(|row| !remove.contains(&row.key()));
            let mut index: BTreeMap<T::Key, usize> = rows.iter().enumerate().map(|(at, row)| (row.key(), at)).collect();
            for row in upsert {
                match index.get(&row.key()) {
                    Some(&at) => rows[at] = row.clone(),
                    None => {
                        index.insert(row.key(), rows.len());
                        rows.push(row.clone());
                    }
                }
            }
            if let Some(order) = order {
                ensure!(order.len() == rows.len(), "Invalid row order");
                let mut by_key: BTreeMap<T::Key, T> = std::mem::take(rows).into_iter().map(|row| (row.key(), row)).collect();
                for key in order {
                    rows.push(by_key.remove(key).context("Invalid row order")?);
                }
            }
        }
    }
    Ok(())
}

fn chat(prev: &[Message], next: &[Message]) -> Option<Chat> {
    if prev == next {
        return None;
    }
    // The chat keeps its newest messages: find how many old ones left.
    (0..=prev.len()).find_map(|drop| {
        let kept = &prev[drop..];
        (next.len() >= kept.len() && next[..kept.len()] == *kept).then(|| Chat { drop, append: next[kept.len()..].to_vec() })
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::editor::{self, SceneOp};
    use crate::model::{Take, timestamp_ms};
    use crate::room::{Signals, Watch};

    fn line(id: u64, role: &str, start: f64) -> Line {
        Line { id, character: role.into(), caption: format!("Line {id}"), start, end: start + 0.5, ..Line::default() }
    }

    fn base() -> Snapshot {
        let mut scene = Scene::new("Studio".into());
        scene.editor_mode = crate::model::EditorMode::Edit;
        scene.roles = vec!["Hero".into(), "Friend".into()];
        for id in 1..=6 {
            scene.lines.push(line(id, if id % 2 == 0 { "Friend" } else { "Hero" }, id as f64));
        }
        Snapshot {
            revision: 1,
            scene,
            participants: vec!["Alice".into()],
            moderators: BTreeSet::new(),
            chat: Vec::new(),
            signals: Signals::default(),
            trash: Vec::new(),
            version: "2".into(),
            sessions: Vec::new(),
            active_session: None,
        }
    }

    /// Applies the diff of every step to the previous state and checks that it lands
    /// exactly on the next one, digest included, also after a JSON round trip.
    fn check(steps: &[Snapshot]) -> Result<()> {
        for pair in steps.windows(2) {
            let delta = diff(&pair[0], &pair[1])?;
            let wire: Delta = serde_json::from_slice(&serde_json::to_vec(&delta)?)?;
            let mut copy = pair[0].clone();
            apply(&mut copy, &wire)?;
            assert_eq!(copy, pair[1]);
            assert_eq!(digest(&copy)?, wire.digest);
        }
        Ok(())
    }

    /// A tiny deterministic generator for the property tests.
    struct Dice(u64);
    impl Dice {
        fn next(&mut self, bound: u64) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0 % bound.max(1)
        }
    }

    #[test]
    fn deltas_rebuild_every_step_of_random_scene_edits() -> Result<()> {
        for seed in 1..=20u64 {
            let mut dice = Dice(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15));
            let mut state = base();
            let mut steps = vec![state.clone()];
            for _ in 0..60 {
                let mut next = state.clone();
                let ids: Vec<u64> = next.scene.lines.iter().map(|line| line.id).collect();
                let pick = |dice: &mut Dice| ids.get(dice.next(ids.len() as u64) as usize).copied().unwrap_or(1);
                let roles = editor::track_order(&next.scene);
                let role = roles.get(dice.next(roles.len() as u64) as usize).cloned().unwrap_or_else(|| "Hero".into());
                let op = match dice.next(9) {
                    0 => SceneOp::CreateLine(line(0, &role, dice.next(100) as f64)),
                    1 => SceneOp::DeleteLines(vec![pick(&mut dice)]),
                    2 => SceneOp::RestoreLines(next.trash.iter().map(|line| line.id).take(1).collect()),
                    3 => SceneOp::MoveTrack { role: role.clone(), index: dice.next(3) as usize },
                    4 => SceneOp::RenameTrack { from: role.clone(), to: format!("Role {}", dice.next(4)) },
                    5 => SceneOp::SetCharacter { ids: vec![pick(&mut dice)], character: role.clone() },
                    6 => SceneOp::AddTrack(format!("Track {}", dice.next(5))),
                    7 => SceneOp::PurgeLines(next.trash.iter().map(|line| line.id).take(1).collect()),
                    _ => SceneOp::DeleteTrack { role: role.clone(), transfer: None },
                };
                let _ = editor::apply_op(&mut next.scene, &mut next.trash, op);
                // Line changes that go through patches and take installs.
                if let Some(row) = next.scene.lines.get_mut(dice.next(8) as usize) {
                    match dice.next(4) {
                        0 => row.caption = format!("Edited {}", dice.next(1000)),
                        1 => row.start += 0.25,
                        2 => row.take = Take { asset: Some(format!("recordings/{}.wav", dice.next(1000))), id: Some(dice.next(1000).to_string()), ..Take::default() },
                        _ => row.claimed_by = Some("Alice".into()),
                    }
                }
                // Chat that overflows its 100 messages, renames and room signals.
                for _ in 0..dice.next(5) {
                    if next.chat.len() == 100 {
                        next.chat.remove(0);
                    }
                    next.chat.push(Message { author: "Bob".into(), text: dice.next(50).to_string(), stamp: timestamp_ms(), system: None, params: BTreeMap::new() });
                }
                match dice.next(6) {
                    0 => next.participants.push(format!("Guest{}", dice.next(9))),
                    1 => next.signals.watch = Some(Watch { serial: dice.next(9), playing: true, position: 1.5, rate: 1.0, at: 7, by: "Alice".into() }),
                    2 => next.scene.blind_mode = !next.scene.blind_mode,
                    3 => next.active_session = Some(dice.next(3).to_string()),
                    4 => {
                        let name = next.participants.last().cloned().unwrap_or_default();
                        next.moderators.insert(name);
                    }
                    _ => next.scene.media.backing = Some(format!("media/{}.wav", dice.next(4))),
                }
                next.revision += 1;
                steps.push(next.clone());
                state = next;
            }
            check(&steps)?;
        }
        Ok(())
    }

    #[test]
    fn small_changes_make_small_deltas_and_order_travels_only_when_it_changes() -> Result<()> {
        let mut prev = base();
        for id in 7..=500 {
            prev.scene.lines.push(line(id, "Hero", id as f64));
        }
        let mut next = prev.clone();
        next.revision += 1;
        next.scene.lines[3].caption = "Changed".into();
        let delta = diff(&prev, &next)?;
        let Some(Rows::Patch { upsert, remove, order }) = &delta.lines else { panic!("a patch") };
        assert_eq!((upsert.len(), remove.len(), order.is_none()), (1, 0, true));
        assert!(delta.scene.is_empty() && delta.room.is_empty() && delta.chat.is_none());
        assert!(serde_json::to_vec(&delta)?.len() * 50 < serde_json::to_vec(&next)?.len());
        // Swapping two lines sends the order.
        let mut swapped = next.clone();
        swapped.revision += 1;
        swapped.scene.lines.swap(0, 1);
        let delta = diff(&next, &swapped)?;
        assert!(matches!(&delta.lines, Some(Rows::Patch { order: Some(_), upsert, .. }) if upsert.is_empty()));
        // Ids that repeat fall back to the whole list.
        let mut doubled = swapped.clone();
        doubled.revision += 1;
        doubled.trash = vec![line(9, "Hero", 1.0), line(9, "Hero", 2.0)];
        assert!(matches!(diff(&swapped, &doubled)?.trash, Some(Rows::Replace(_))));
        check(&[prev, next, swapped, doubled])
    }

    #[test]
    fn a_delta_refuses_the_wrong_base() -> Result<()> {
        let prev = base();
        let mut next = prev.clone();
        next.revision = 5;
        next.scene.title = "Renamed".into();
        let delta = diff(&prev, &next)?;
        let mut other = prev.clone();
        other.revision = 2;
        assert!(apply(&mut other, &delta).is_err());
        Ok(())
    }
}
