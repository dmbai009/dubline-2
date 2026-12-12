use crate::model::{Line, Scene};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Fields {
    pub caption: String,
    pub character: String,
    pub start: f64,
    pub end: f64,
}

impl From<&Line> for Fields {
    fn from(line: &Line) -> Self {
        Self {
            caption: line.caption.clone(),
            character: line.character.clone(),
            start: line.start,
            end: line.end,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Patch {
    pub id: u64,
    pub expected: Fields,
    pub value: Fields,
}

impl Patch {
    pub fn line(previous: &Line, next: &Line) -> Self {
        Self {
            id: previous.id,
            expected: previous.into(),
            value: next.into(),
        }
    }

    pub fn inverse(&self) -> Self {
        Self {
            id: self.id,
            expected: self.value.clone(),
            value: self.expected.clone(),
        }
    }
}

pub fn apply(scene: &mut Scene, patches: &[Patch]) -> Result<()> {
    ensure!(
        scene.editor_mode == "edit",
        "Switch to Edit mode before editing a line"
    );
    ensure!(
        !patches.is_empty() && patches.len() <= crate::model::MAX_LINES,
        "Invalid edit batch"
    );
    let mut staged = scene.clone();
    let mut seen = BTreeSet::new();
    for patch in patches {
        ensure!(
            seen.insert(patch.id),
            "A line can appear only once in the edit"
        );
        let line = staged
            .lines
            .iter_mut()
            .find(|line| line.id == patch.id)
            .context("The line is unavailable")?;
        ensure!(
            Fields::from(&*line) == patch.expected,
            "The line changed in the room. Reload it before editing."
        );
        ensure!(
            !staged.protect_timings
                || (line.start == patch.value.start && line.end == patch.value.end),
            "Timings are protected"
        );
        let start_delta = patch.value.start - line.start;
        let end_delta = patch.value.end - line.end;
        let old_length = line.end - line.start;
        ensure!(
            (patch.value.end - patch.value.start + 1e-8) >= old_length.min(0.1),
            "A line must be at least 0.1 seconds long"
        );
        if (start_delta - end_delta).abs() <= 1e-8 && start_delta != 0.0 {
            for take in std::iter::once(&mut line.take).chain(&mut line.take_history) {
                if let Some(start) = &mut take.audio_start {
                    *start += start_delta;
                }
                if let Some(start) = &mut take.recorded_start {
                    *start += start_delta;
                }
            }
        }
        if patch.value.character != line.character {
            line.character.clone_from(&patch.value.character);
            line.claimed_by = None;
        }
        line.caption.clone_from(&patch.value.caption);
        line.start = patch.value.start;
        line.end = patch.value.end;
    }
    staged.validate()?;
    *scene = staged;
    Ok(())
}

pub fn rename_role(scene: &mut Scene, before: &str, after: &str) -> Result<()> {
    ensure!(
        !after.is_empty()
            && crate::model::text_len(after) <= 40
            && !after.chars().any(char::is_control),
        "Invalid role name"
    );
    ensure!(
        !scene.roles.iter().any(|role| role == after),
        "A role already has that name"
    );
    let role = scene
        .roles
        .iter_mut()
        .find(|role| *role == before)
        .context("Role not found")?;
    *role = after.into();
    for line in scene
        .lines
        .iter_mut()
        .filter(|line| line.character == before)
    {
        line.character = after.into();
    }
    if let Some(owner) = scene.role_claims.remove(before) {
        scene.role_claims.insert(after.into(), owner);
    }
    if let Some(effects) = scene.role_effects.remove(before) {
        scene.role_effects.insert(after.into(), effects);
    }
    for preset in scene
        .voice_presets
        .values_mut()
        .filter(|preset| preset.role.as_deref() == Some(before))
    {
        preset.role = Some(after.into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_stale_patch_rolls_back_the_entire_batch() {
        let mut scene = Scene::new("Scene".into());
        scene.editor_mode = "edit".into();
        scene.roles.push("Narrator".into());
        for id in 1..=2 {
            scene.lines.push(Line {
                id,
                character: "Narrator".into(),
                start: 1.,
                end: 2.,
                ..Line::default()
            });
        }
        let snapshot = scene.clone();
        let mut first = Patch::line(&scene.lines[0], &scene.lines[0]);
        first.value.caption = "New line".into();
        let mut second = Patch::line(&scene.lines[1], &scene.lines[1]);
        second.expected.caption = "Outdated".into();
        assert!(apply(&mut scene, &[first, second]).is_err());
        assert_eq!(scene, snapshot);
    }
}
