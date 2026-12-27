//! Undo and redo steps. An undoable edit is remembered as what it changed: the scene
//! fields and the lines (in the scene or in the trash) before and after it. Undoing puts
//! the earlier values back only while everything the edit touched still holds the values
//! it left, so a newer edit of another participant is never overwritten, and it yields the
//! step that redoes it. The tracks and clips of Free scenes are compared the same way,
//! row by row, so that undoing one clip never touches another participant's.
use super::{
    Error,
    delta::{object, scene_head},
};
use crate::model::{Clip, FreeTrack, Keyed, Line, MAX_LINES, Scene};
use anyhow::{Result, ensure};
use serde::{Serialize, de::DeserializeOwned};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

/// Where a line is: its position in the scene or in the trash.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Place {
    Scene(usize),
    Trash(usize),
}

impl Place {
    fn trash(self) -> bool {
        matches!(self, Place::Trash(_))
    }
}

/// One line before and after an edit (`None`: in neither the scene nor the trash).
#[derive(Clone, Debug, PartialEq)]
struct Row {
    id: u64,
    before: Option<(Place, Line)>,
    after: Option<(Place, Line)>,
}

/// One row of a keyed list (a Free track or clip) before and after an edit, with its
/// position (`None`: not in the list).
#[derive(Clone, Debug, PartialEq)]
struct Item<T: Keyed> {
    key: T::Key,
    before: Option<(usize, T)>,
    after: Option<(usize, T)>,
}

impl<T: Keyed> Item<T> {
    fn reversed(&self) -> Self {
        Self { key: self.key.clone(), before: self.after.clone(), after: self.before.clone() }
    }
}

/// The rows of `after` that differ from `before`, matched by key. A row that only moved
/// is not among them: orders are kept apart.
fn items<T: Keyed>(before: &[T], after: &[T]) -> Vec<Item<T>> {
    if before == after {
        return Vec::new();
    }
    let old: BTreeMap<T::Key, (usize, &T)> = before.iter().enumerate().map(|(index, row)| (row.key(), (index, row))).collect();
    let new: BTreeMap<T::Key, (usize, &T)> = after.iter().enumerate().map(|(index, row)| (row.key(), (index, row))).collect();
    let keys: BTreeSet<&T::Key> = old.keys().chain(new.keys()).collect();
    keys.into_iter()
        .filter_map(|key| {
            let (from, to) = (old.get(key), new.get(key));
            let same = matches!((from, to), (Some((_, x)), Some((_, y))) if x == y);
            (!same).then(|| Item {
                key: key.clone(),
                before: from.map(|(index, row)| (*index, (*row).clone())),
                after: to.map(|(index, row)| (*index, (*row).clone())),
            })
        })
        .collect()
}

/// Puts back the rows the items replaced, field by field; fails when any of them changed
/// since.
fn revert_items<T: Keyed>(list: &mut Vec<T>, items: &[Item<T>]) -> Result<()> {
    if items.is_empty() {
        return Ok(());
    }
    // Positions stay valid until all replacements have passed the conflict checks.
    let positions = (items.len() > 1).then(|| {
        list.iter().enumerate().map(|(index, row)| (row.key(), index)).collect::<BTreeMap<_, _>>()
    });
    let mut leaving: BTreeSet<T::Key> = BTreeSet::new();
    let mut arrivals: Vec<(usize, T)> = Vec::new();
    for item in items {
        let now = match &positions {
            Some(positions) => positions.get(&item.key).copied(),
            None => list.iter().position(|row| row.key() == item.key),
        };
        match (&item.before, &item.after) {
            (before, None) => {
                ensure!(now.is_none(), Error::Conflict);
                arrivals.extend(before.clone());
            }
            (None, Some((_, after))) => {
                let index = now.ok_or(Error::Conflict)?;
                ensure!(list[index] == *after, Error::Conflict);
                leaving.insert(item.key.clone());
            }
            (Some((_, before)), Some((_, after))) => {
                let index = now.ok_or(Error::Conflict)?;
                list[index] = merge(&list[index], before, after)?;
            }
        }
    }
    if !leaving.is_empty() {
        list.retain(|row| !leaving.contains(&row.key()));
    }
    arrivals.sort_by_key(|(index, _)| *index);
    for (index, row) in arrivals {
        list.insert(index.min(list.len()), row);
    }
    Ok(())
}

/// The relative order of the tracks found both before and after, when an edit changed it.
fn track_order(before: &[FreeTrack], after: &[FreeTrack]) -> Option<(Vec<String>, Vec<String>)> {
    let common = |list: &[FreeTrack], other: &[FreeTrack]| -> Vec<String> {
        list.iter().filter(|row| other.iter().any(|item| item.id == row.id)).map(|row| row.id.clone()).collect()
    };
    let (from, to) = (common(before, after), common(after, before));
    (from != to).then_some((from, to))
}

/// What one edit changed.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Change {
    /// Scene fields other than its lines by serialized name: before and after
    /// (`Null` when the field is not serialized).
    fields: Vec<(String, Value, Value)>,
    rows: Vec<Row>,
    tracks: Vec<Item<FreeTrack>>,
    clips: Vec<Item<Clip>>,
    /// The order of tracks before and after, when the edit moved any.
    order: Option<(Vec<String>, Vec<String>)>,
    /// Open to its author only because the room was in Edit mode.
    pub(super) editing: bool,
}

fn places<'a>(scene: &'a Scene, trash: &'a [Line]) -> BTreeMap<u64, (Place, &'a Line)> {
    let mut found = BTreeMap::new();
    for (index, line) in trash.iter().enumerate() {
        found.insert(line.id, (Place::Trash(index), line));
    }
    for (index, line) in scene.lines.iter().enumerate() {
        found.insert(line.id, (Place::Scene(index), line));
    }
    found
}

impl Change {
    /// Names change outside undo. Keep both sides of a step in the same
    /// namespace as the live document, including steps of other participants.
    pub(super) fn rename(&mut self, from: &str, to: &str) {
        for row in &mut self.rows {
            for (_, line) in row.before.iter_mut().chain(&mut row.after) {
                rename_line(line, from, to);
            }
        }
        for item in &mut self.tracks {
            for (_, track) in item.before.iter_mut().chain(&mut item.after) {
                if track.claimed_by.as_deref() == Some(from) {
                    track.claimed_by = Some(to.to_owned());
                }
            }
        }
        for item in &mut self.clips {
            for (_, clip) in item.before.iter_mut().chain(&mut item.after) {
                if clip.recorded_by == from {
                    clip.recorded_by = to.to_owned();
                }
            }
        }
        for (name, old, new) in &mut self.fields {
            for value in [old, new] {
                if let Some(entries) = value.as_object_mut() {
                    for entry in entries.values_mut() {
                        let owner = match name.as_str() {
                            "roleClaims" => Some(entry),
                            "voicePresets" => entry.get_mut("createdBy"),
                            _ => None,
                        };
                        if let Some(owner) = owner && owner.as_str() == Some(from) {
                            *owner = Value::String(to.to_owned());
                        }
                    }
                }
            }
        }
    }

    /// Hides the recordings of everyone or of one participant (`whose`) that this step can
    /// bring back into the room. The step keeps its marks of the `takes` (line and media) and
    /// `clips` that are in the room now: it compares them with the room's own.
    pub(super) fn hide_absent(&mut self, whose: Option<&str>, takes: &BTreeSet<(u64, String)>, clips: &BTreeSet<String>) {
        for row in &mut self.rows {
            let id = row.id;
            for (_, line) in row.before.iter_mut().chain(&mut row.after) {
                hide_line(line, whose, |asset| !takes.contains(&(id, asset.to_owned())));
            }
        }
        for item in self.clips.iter_mut().filter(|item| !clips.contains(&item.key)) {
            for (_, clip) in item.before.iter_mut().chain(&mut item.after) {
                if whose.is_none_or(|name| clip.recorded_by == name) {
                    clip.revealed = false;
                }
            }
        }
    }

    /// A batch of in-place replacements, without a comparison of the whole scene.
    pub(super) fn line_updates(before: BTreeMap<usize, Line>, after: &[Line]) -> Self {
        let rows = before.into_iter().filter_map(|(index, old)| {
            let new = &after[index];
            (old != *new).then(|| Row {
                id: old.id,
                before: Some((Place::Scene(index), old)),
                after: Some((Place::Scene(index), new.clone())),
            })
        }).collect();
        Self { rows, ..Self::default() }
    }

    /// The change from one state of the scene and trash to another.
    pub fn between(before: &Scene, before_trash: &[Line], after: &Scene, after_trash: &[Line]) -> Result<Self> {
        let old = object(&scene_head(before))?;
        let new = object(&scene_head(after))?;
        let names: BTreeSet<&String> = old.keys().chain(new.keys()).collect();
        let fields = names
            .into_iter()
            .filter_map(|name| {
                let (from, to) = (old.get(name).unwrap_or(&Value::Null), new.get(name).unwrap_or(&Value::Null));
                (from != to).then(|| (name.clone(), from.clone(), to.clone()))
            })
            .collect();
        let (old, new) = (places(before, before_trash), places(after, after_trash));
        let ids: BTreeSet<u64> = old.keys().chain(new.keys()).copied().collect();
        let rows = ids
            .into_iter()
            .filter_map(|id| {
                let (from, to) = (old.get(&id), new.get(&id));
                let same = match (from, to) {
                    (Some((a, x)), Some((b, y))) => a.trash() == b.trash() && x == y,
                    _ => false,
                };
                (!same).then(|| Row {
                    id,
                    before: from.map(|(place, line)| (*place, (*line).clone())),
                    after: to.map(|(place, line)| (*place, (*line).clone())),
                })
            })
            .collect();
        Ok(Self {
            fields,
            rows,
            tracks: items(&before.tracks, &after.tracks),
            clips: items(&before.clips, &after.clips),
            order: track_order(&before.tracks, &after.tracks),
            editing: false,
        })
    }

    pub fn is_empty(&self) -> bool {
        self.fields.is_empty() && self.rows.is_empty() && self.tracks.is_empty() && self.clips.is_empty() && self.order.is_none()
    }

    /// The step that undoes this one.
    fn reversed(&self) -> Self {
        Self {
            fields: self.fields.iter().map(|(name, before, after)| (name.clone(), after.clone(), before.clone())).collect(),
            rows: self.rows.iter().map(|row| Row { id: row.id, before: row.after.clone(), after: row.before.clone() }).collect(),
            tracks: self.tracks.iter().map(Item::reversed).collect(),
            clips: self.clips.iter().map(Item::reversed).collect(),
            order: self.order.as_ref().map(|(before, after)| (after.clone(), before.clone())),
            editing: self.editing,
        }
    }

    /// Puts back what the change replaced, all or nothing, and returns the step that
    /// redoes it. Fails when anything the change touched has changed since.
    pub fn reverted(&self, scene: &Scene, trash: &[Line]) -> Result<(Scene, Vec<Line>, Self)> {
        let mut staged = scene.clone();
        let mut bin = trash.to_vec();
        revert_items(&mut staged.tracks, &self.tracks)?;
        revert_items(&mut staged.clips, &self.clips)?;
        if let Some((before, after)) = &self.order {
            // The moved tracks go back to their earlier order in the places they hold now.
            let slots: Vec<usize> = staged.tracks.iter().enumerate().filter(|(_, row)| after.contains(&row.id)).map(|(index, _)| index).collect();
            let now: Vec<&String> = slots.iter().map(|index| &staged.tracks[*index].id).collect();
            ensure!(now.iter().copied().eq(after.iter()), Error::Conflict);
            let mut rows: BTreeMap<String, FreeTrack> = slots.iter().map(|index| (staged.tracks[*index].id.clone(), staged.tracks[*index].clone())).collect();
            for (slot, id) in slots.into_iter().zip(before) {
                staged.tracks[slot] = rows.remove(id).ok_or(Error::Conflict)?;
            }
        }
        if !self.clips.is_empty() {
            crate::free::normalize(&mut staged);
        }
        if !self.fields.is_empty() {
            let lines = std::mem::take(&mut staged.lines);
            let tracks = std::mem::take(&mut staged.tracks);
            let clips = std::mem::take(&mut staged.clips);
            let mut map = object(&staged)?;
            for (name, before, after) in &self.fields {
                // A claim or a voice change on one role must not prevent another
                // participant from undoing their own edit on a different role.
                if matches!(name.as_str(), "roleClaims" | "roleEffects" | "voicePresets" | "audioMetadata") {
                    let current = map.get(name).ok_or(Error::Conflict)?;
                    map.insert(name.clone(), merge::<Value>(current, before, after)?);
                    continue;
                }
                ensure!(map.get(name).unwrap_or(&Value::Null) == after, Error::Conflict);
                if before.is_null() {
                    map.remove(name);
                } else {
                    map.insert(name.clone(), before.clone());
                }
            }
            staged = serde_json::from_value(Value::Object(map))?;
            (staged.lines, staged.tracks, staged.clips) = (lines, tracks, clips);
        }
        // Lines that stay where they are change in place; the others leave their list and
        // arrive in the other one at their earlier position.
        let positions: BTreeMap<u64, Place> = places(&staged, &bin).into_iter().map(|(id, (place, _))| (id, place)).collect();
        let mut leaving: BTreeSet<(bool, u64)> = BTreeSet::new();
        let mut arrivals: Vec<(Place, Line)> = Vec::new();
        for row in &self.rows {
            let now = positions.get(&row.id).copied();
            let Some((place, after)) = &row.after else {
                ensure!(now.is_none(), Error::Conflict);
                arrivals.extend(row.before.clone());
                continue;
            };
            let now = now.filter(|now| now.trash() == place.trash()).ok_or(Error::Conflict)?;
            let line = match now {
                Place::Scene(index) => &mut staged.lines[index],
                Place::Trash(index) => &mut bin[index],
            };
            match &row.before {
                None => {
                    ensure!(*line == *after, Error::Conflict);
                    leaving.insert((now.trash(), row.id));
                }
                Some((place, before)) => {
                    let restored = merge(line, before, after)?;
                    if place.trash() == now.trash() {
                        *line = restored;
                    } else {
                        leaving.insert((now.trash(), row.id));
                        arrivals.push((*place, restored));
                    }
                }
            }
        }
        staged.lines.retain(|line| !leaving.contains(&(false, line.id)));
        bin.retain(|line| !leaving.contains(&(true, line.id)));
        arrivals.sort_by_key(|(place, _)| match place {
            Place::Scene(index) | Place::Trash(index) => *index,
        });
        for (place, line) in arrivals {
            match place {
                Place::Scene(index) => staged.lines.insert(index.min(staged.lines.len()), line),
                Place::Trash(index) => bin.insert(index.min(bin.len()), line),
            }
        }
        staged.validate()?;
        // A line in the trash that links a preset which is gone now keeps its sound as its
        // own, as when a preset is deleted. It could never be restored otherwise.
        for line in &mut bin {
            for take in std::iter::once(&mut line.take).chain(&mut line.take_history) {
                if !staged.valid_preset_ref(take.voice_preset_id.as_deref(), None) {
                    crate::voice::detach(scene, take);
                }
            }
        }
        if bin.len() > MAX_LINES {
            let excess = bin.len() - MAX_LINES;
            bin.drain(..excess);
        }
        Ok((staged, bin, self.reversed()))
    }

    pub(super) fn clips(&self) -> impl Iterator<Item = &Clip> {
        self.clips.iter().flat_map(|item| item.before.iter().chain(&item.after)).map(|(_, clip)| clip)
    }

    /// Media the change refers to, which undo or redo can bring back.
    pub fn assets(&self) -> Vec<String> {
        let mut found = Vec::new();
        for (_, before, after) in &self.fields {
            strings(before, &mut found);
            strings(after, &mut found);
        }
        for (_, line) in self.rows.iter().flat_map(|row| row.before.iter().chain(&row.after)) {
            found.extend(line.reference.iter().cloned());
            found.extend(std::iter::once(&line.take).chain(&line.take_history).filter_map(|take| take.asset.clone()));
        }
        found.extend(self.clips().map(|clip| clip.asset.clone()));
        found
    }
}

/// Takes back the reveal of a line's takes, previous ones included: of everyone's or of one
/// participant's (`whose`), where `which` holds for their media.
pub(super) fn hide_line(line: &mut Line, whose: Option<&str>, which: impl Fn(&str) -> bool) {
    for take in std::iter::once(&mut line.take).chain(&mut line.take_history) {
        if whose.is_none_or(|name| take.recorded_by.as_deref() == Some(name)) && take.asset.as_deref().is_none_or(&which) {
            take.blind_revealed = false;
        }
    }
}

pub(super) fn rename_line(line: &mut Line, from: &str, to: &str) {
    if line.claimed_by.as_deref() == Some(from) {
        line.claimed_by = Some(to.to_owned());
    }
    for take in std::iter::once(&mut line.take).chain(&mut line.take_history) {
        if take.recorded_by.as_deref() == Some(from) {
            take.recorded_by = Some(to.to_owned());
        }
    }
}

/// `row` with the fields that differ between `before` and `after` set back to `before`,
/// provided they still hold their `after` values.
fn merge<T: Serialize + DeserializeOwned>(row: &T, before: &T, after: &T) -> Result<T> {
    let (mut current, before, after) = (object(row)?, object(before)?, object(after)?);
    let names: BTreeSet<&String> = before.keys().chain(after.keys()).collect();
    for name in names {
        let (from, to) = (before.get(name), after.get(name));
        if from != to {
            ensure!(current.get(name) == to, Error::Conflict);
            match from {
                Some(value) => current.insert(name.clone(), value.clone()),
                None => current.remove(name),
            };
        }
    }
    Ok(serde_json::from_value(Value::Object(current))?)
}

/// Every stored-media path among the strings of `value`.
fn strings(value: &Value, found: &mut Vec<String>) {
    match value {
        Value::String(text) if crate::archive::safe_asset(text) => found.push(text.clone()),
        Value::Array(items) => items.iter().for_each(|item| strings(item, found)),
        Value::Object(map) => map.values().for_each(|item| strings(item, found)),
        _ => {}
    }
}
