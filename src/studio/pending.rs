//! What a guest's edits make of the scene before the host's answer arrives. The next edit
//! builds on them, so that quick edits add up instead of conflicting with each other.
use super::*;
use crate::room::State;
use editor::{Fields, Patch};
use serde::{Serialize, de::DeserializeOwned};
use serde_json::Value;
use std::borrow::Cow;

/// The guest's scene with the edits under way applied, kept until either changes.
pub(super) struct Ahead {
    generation: u64,
    applied: Vec<String>,
    state: State,
}

impl GuestSession {
    /// Keeps an edit the host accepted until a snapshot brings it: every edit raises the
    /// room's revision by one at least.
    pub(super) fn confirm(&mut self, id: String, edit: Edit) {
        let last = self.confirmed.last().map_or(0, |(revision, ..)| *revision).max(self.revision);
        self.confirmed.push((last + 1, id, edit));
    }

    /// The window now shows this revision, with the edits accepted up to it.
    pub(super) fn shows(&mut self, revision: u64) {
        self.revision = revision;
        self.confirmed.retain(|(expected, ..)| *expected > revision);
    }

    /// Edits the scene on screen does not show yet, oldest first.
    fn under_way(&self) -> impl Iterator<Item = (&String, &Edit)> {
        self.confirmed.iter().map(|(_, id, edit)| (id, edit)).chain(self.edit_queue.iter().map(|(id, edit)| (id, edit)))
    }
}

impl Studio {
    /// Reads the scene as it is once the host has taken this guest's edits. The edits of
    /// everyone else apply at once.
    pub(super) fn with_newest<R>(&self, read: impl FnOnce(&Scene) -> R) -> R {
        let Some(session) = self.session.joined().filter(|session| session.under_way().next().is_some()) else {
            return read(&self.scene);
        };
        let mut slot = session.ahead.borrow_mut();
        let ids: Vec<&String> = session.under_way().map(|(id, _)| id).collect();
        let fits = |ahead: &Ahead| ahead.generation == self.scene_generation && ahead.applied.len() <= ids.len() && ahead.applied.iter().eq(ids[..ahead.applied.len()].iter().copied());
        if !slot.as_ref().is_some_and(fits) {
            let state = State::new(self.prefs.name.clone(), self.scene.clone(), self.trash.clone());
            *slot = Some(Ahead { generation: self.scene_generation, applied: Vec::new(), state });
        }
        let Some(ahead) = slot.as_mut() else { return read(&self.scene) };
        for (id, edit) in session.under_way().skip(ahead.applied.len()) {
            // An edit that no longer fits, such as one the scene already contains, is left out.
            let _ = ahead.state.edit(&self.prefs.name, edit.clone(), true);
            ahead.applied.push(id.clone());
        }
        read(ahead.state.scene())
    }

    /// The scene a new edit builds on.
    pub(super) fn newest_scene(&self) -> Cow<'_, Scene> {
        if self.session.joined().is_none_or(|session| session.under_way().next().is_none()) {
            return Cow::Borrowed(&self.scene);
        }
        Cow::Owned(self.with_newest(Scene::clone))
    }

    pub(super) fn newest_line(&self, id: u64) -> Option<Line> {
        self.with_newest(|scene| scene.lines.iter().find(|line| line.id == id).cloned())
    }

    pub(super) fn newest_track(&self, id: &str) -> Option<model::FreeTrack> {
        self.with_newest(|scene| crate::free::track(scene, id).cloned())
    }

    pub(super) fn newest_clips(&self, ids: &BTreeSet<String>) -> Vec<crate::model::Clip> {
        if ids.is_empty() {
            return Vec::new();
        }
        self.with_newest(|scene| {
            if std::ptr::eq(scene, &self.scene) {
                let index = self.free_index();
                let mut selected: Vec<usize> = ids.iter().filter_map(|id| index.by_id.get(id).copied()).collect();
                selected.sort_unstable();
                selected.into_iter().map(|i| scene.clips[i].clone()).collect()
            } else {
                // Outstanding guest edits have their own clip positions and track state.
                crate::free::live_clips(scene).filter(|clip| ids.contains(&clip.id)).cloned().collect()
            }
        })
    }

    /// Moves an edit made against the lines on screen onto the newest ones, keeping what the
    /// earlier edits changed elsewhere in the line. An edit of an outdated copy, or of takes
    /// that an earlier edit moved or removed, stays as it is, for the host to refuse.
    pub(super) fn rebased(&self, edit: Edit) -> Edit {
        self.with_newest(|scene| {
            let line = |id: u64| {
                let shown = self.scene.lines.iter().find(|line| line.id == id)?;
                let newest = scene.lines.iter().find(|line| line.id == id)?;
                (shown != newest).then_some((shown, newest))
            };
            let rebase = |(expected, next): (Line, Line)| match line(expected.id) {
                Some((shown, newest)) if *shown == expected => match merge_line(&expected, &next, newest) {
                    Some(merged) => (newest.clone(), merged),
                    None => (expected, next),
                },
                _ => (expected, next),
            };
            match edit {
                Edit::UpdateLine { expected, line } => {
                    let (expected, line) = rebase((expected, line));
                    Edit::UpdateLine { expected, line }
                }
                Edit::UpdateLines(changes) => Edit::UpdateLines(changes.into_iter().map(rebase).collect()),
                Edit::PatchLines(patches) => Edit::PatchLines(
                    patches
                        .into_iter()
                        .map(|patch| match line(patch.id) {
                            Some((shown, newest)) if Fields::from(shown) == patch.expected => rebase_patch(patch, newest.into()),
                            _ => patch,
                        })
                        .collect(),
                ),
                edit => edit,
            }
        })
    }
}

/// The caption, the role and the pair of times are edited independently.
fn rebase_patch(patch: Patch, newest: Fields) -> Patch {
    let Patch { id, expected, value } = patch;
    let timing = (value.start, value.end) != (expected.start, expected.end);
    let (start, end) = if timing { (value.start, value.end) } else { (newest.start, newest.end) };
    let caption = if value.caption != expected.caption { value.caption } else { newest.caption.clone() };
    let character = if value.character != expected.character { value.character } else { newest.character.clone() };
    Patch { id, expected: newest, value: Fields { caption, character, start, end } }
}

/// `newest` with what differs between `old` and `new`; `None` when a take they differ in is
/// not where it was.
fn merge_line(old: &Line, new: &Line, newest: &Line) -> Option<Line> {
    let (take, take_history) = merge_takes(old, new, newest)?;
    let bare = |line: &Line| Line { take: Take::default(), take_history: Vec::new(), ..line.clone() };
    Some(Line { take, take_history, ..merged(&bare(old), &bare(new), &bare(newest))? })
}

/// The active and the previous takes of `newest` with what differs between `old` and `new`.
/// Takes are matched one by one, wherever they are in the line: pinning one previous take
/// and deleting another add up, and a restored take keeps the volume it was just given.
fn merge_takes(old: &Line, new: &Line, newest: &Line) -> Option<(Take, Vec<Take>)> {
    fn find<'a>(takes: impl IntoIterator<Item = &'a Take>, wanted: &Take) -> Option<&'a Take> {
        takes.into_iter().find(|take| same_take(take, wanted))
    }
    fn all(line: &Line) -> impl Iterator<Item = &Take> {
        std::iter::once(&line.take).chain(&line.take_history)
    }
    // A take of `new` with what the earlier edits changed in it.
    let latest = |take: &Take| match find(all(old), take) {
        Some(before) => merged(before, take, find(all(newest), take)?),
        None => Some(take.clone()),
    };
    let active = if old.take == new.take {
        newest.take.clone()
    } else if same_take(&old.take, &newest.take) {
        latest(&new.take)?
    } else {
        return None;
    };
    let mut history = newest.take_history.clone();
    for take in &old.take_history {
        let after = find(&new.take_history, take);
        if after == Some(take) {
            continue;
        }
        let index = history.iter().position(|row| same_take(row, take))?;
        match after {
            Some(after) => history[index] = merged(take, after, &history[index])?,
            None => drop(history.remove(index)),
        }
    }
    // The active take joins the previous ones when another one replaces it.
    for (index, take) in new.take_history.iter().enumerate() {
        if find(&old.take_history, take).is_none() {
            history.insert(index.min(history.len()), latest(take)?);
        }
    }
    Some((active, history))
}

fn same_take(one: &Take, other: &Take) -> bool {
    (&one.id, &one.asset) == (&other.id, &other.asset)
}

/// `newest` with the fields that differ between `old` and `new`.
fn merged<T: Serialize + DeserializeOwned>(old: &T, new: &T, newest: &T) -> Option<T> {
    let json = |value: &T| serde_json::to_value(value).ok();
    let mut target = json(newest)?;
    merge(&json(old)?, &json(new)?, &mut target);
    serde_json::from_value(target).ok()
}

fn merge(old: &Value, new: &Value, target: &mut Value) {
    match (old, new, target) {
        (Value::Object(old), Value::Object(new), Value::Object(target)) => {
            for key in old.keys().chain(new.keys()).collect::<BTreeSet<_>>() {
                match (old.get(key), new.get(key)) {
                    (before, after) if before == after => {}
                    (Some(before), Some(after)) if target.contains_key(key) => merge(before, after, &mut target[key]),
                    (_, Some(after)) => {
                        target.insert(key.clone(), after.clone());
                    }
                    (_, None) => {
                        target.remove(key);
                    }
                }
            }
        }
        (_, new, target) => *target = new.clone(),
    }
}
