//! Undo and redo steps. An undoable edit is remembered as what it changed: the scene
//! fields and the lines (in the scene or in the trash) before and after it. Undoing puts
//! the earlier values back only while everything the edit touched still holds the values
//! it left, so a newer edit of another participant is never overwritten, and it yields the
//! step that redoes it.
use super::delta::{object, scene_head};
use crate::model::{Line, MAX_LINES, Scene};
use anyhow::{Result, ensure};
use serde_json::{Map, Value};
use std::collections::{BTreeMap, BTreeSet};

/// Why an undo or redo did not apply.
pub const CONFLICT: &str = "The scene changed after your edit; nothing was undone";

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

/// What one edit changed.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Change {
    /// Scene fields other than its lines by serialized name: before and after
    /// (`Null` when the field is not serialized).
    fields: Vec<(String, Value, Value)>,
    rows: Vec<Row>,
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

fn fields_of(line: &Line) -> Result<Map<String, Value>> {
    object(line)
}

impl Change {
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
        Ok(Self { fields, rows })
    }

    pub fn is_empty(&self) -> bool {
        self.fields.is_empty() && self.rows.is_empty()
    }

    /// The step that undoes this one.
    fn reversed(&self) -> Self {
        Self {
            fields: self.fields.iter().map(|(name, before, after)| (name.clone(), after.clone(), before.clone())).collect(),
            rows: self.rows.iter().map(|row| Row { id: row.id, before: row.after.clone(), after: row.before.clone() }).collect(),
        }
    }

    /// Puts back what the change replaced, all or nothing, and returns the step that
    /// redoes it. Fails when anything the change touched has changed since.
    pub fn revert(&self, scene: &mut Scene, trash: &mut Vec<Line>) -> Result<Self> {
        let mut staged = scene.clone();
        let mut bin = trash.clone();
        if !self.fields.is_empty() {
            let lines = std::mem::take(&mut staged.lines);
            let mut map = object(&staged)?;
            for (name, before, after) in &self.fields {
                ensure!(map.get(name).unwrap_or(&Value::Null) == after, CONFLICT);
                if before.is_null() {
                    map.remove(name);
                } else {
                    map.insert(name.clone(), before.clone());
                }
            }
            staged = serde_json::from_value(Value::Object(map))?;
            staged.lines = lines;
        }
        // Lines that stay where they are change in place; the others leave their list and
        // arrive in the other one at their earlier position.
        let positions: BTreeMap<u64, Place> = places(&staged, &bin).into_iter().map(|(id, (place, _))| (id, place)).collect();
        let mut leaving: BTreeSet<(bool, u64)> = BTreeSet::new();
        let mut arrivals: Vec<(Place, Line)> = Vec::new();
        for row in &self.rows {
            let now = positions.get(&row.id).copied();
            let Some((place, after)) = &row.after else {
                ensure!(now.is_none(), CONFLICT);
                arrivals.extend(row.before.clone());
                continue;
            };
            let now = now.filter(|now| now.trash() == place.trash()).ok_or_else(|| anyhow::anyhow!(CONFLICT))?;
            let line = match now {
                Place::Scene(index) => &mut staged.lines[index],
                Place::Trash(index) => &mut bin[index],
            };
            match &row.before {
                None => {
                    ensure!(*line == *after, CONFLICT);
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
        if bin.len() > MAX_LINES {
            let excess = bin.len() - MAX_LINES;
            bin.drain(..excess);
        }
        *scene = staged;
        *trash = bin;
        Ok(self.reversed())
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
        found
    }
}

/// `line` with the fields that differ between `before` and `after` set back to `before`,
/// provided they still hold their `after` values.
fn merge(line: &Line, before: &Line, after: &Line) -> Result<Line> {
    let (mut current, before, after) = (fields_of(line)?, fields_of(before)?, fields_of(after)?);
    let names: BTreeSet<&String> = before.keys().chain(after.keys()).collect();
    for name in names {
        let (from, to) = (before.get(name), after.get(name));
        if from != to {
            ensure!(current.get(name) == to, CONFLICT);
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
