use crate::model::{Chain, EditorMode, Effect, Line, MAX_LINE_ID, Mix, Preset, Scene};
use crate::voice;
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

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
}

pub fn apply(scene: &mut Scene, patches: &[Patch]) -> Result<()> {
    ensure!(
        scene.editor_mode == EditorMode::Edit,
        "Switch to Edit mode before editing a line"
    );
    ensure!(
        !patches.is_empty() && patches.len() <= crate::model::MAX_LINES,
        "Invalid edit batch"
    );
    let mut staged = scene.clone();
    let positions = (patches.len() > 1).then(|| {
        staged.lines.iter().enumerate().map(|(i, line)| (line.id, i)).collect::<BTreeMap<_, _>>()
    });
    let mut seen = BTreeSet::new();
    for patch in patches {
        ensure!(
            seen.insert(patch.id),
            "A line can appear only once in the edit"
        );
        let index = match &positions {
            Some(positions) => positions.get(&patch.id).copied(),
            None => staged.lines.iter().position(|line| line.id == patch.id),
        }.context("The line is unavailable")?;
        let line = &mut staged.lines[index];
        // A caption and the pair of time boundaries can be edited independently.
        // Reassigning a character also changes claims, so require the full base.
        let text = patch.value.caption != patch.expected.caption;
        let timing = (patch.value.start, patch.value.end) != (patch.expected.start, patch.expected.end);
        let reassign = patch.value.character != patch.expected.character;
        ensure!(
            if reassign || !(text || timing) {
                Fields::from(&*line) == patch.expected
            } else {
                (!text || line.caption == patch.expected.caption)
                    && (!timing || (line.start, line.end) == (patch.expected.start, patch.expected.end))
            },
            "The line changed in the room. Reload it before editing."
        );
        if reassign {
            line.character.clone_from(&patch.value.character);
            line.claimed_by = None;
        }
        if text {
            line.caption.clone_from(&patch.value.caption);
        }
        if !timing {
            continue;
        }
        ensure!(
            !staged.protect_timings,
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

/// Structural scene changes shared by single player, the host and room guests.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum SceneOp {
    CreateLine(Line),
    DeleteLines(Vec<u64>),
    RestoreLines(Vec<u64>),
    PurgeLines(Vec<u64>),
    AddTrack(String),
    MoveTrack { role: String, index: usize },
    /// Deletes a track; its lines move to `transfer` or to the trash.
    DeleteTrack { role: String, transfer: Option<String> },
    /// Renames a track, merging it into an existing one of that name.
    RenameTrack { from: String, to: String },
    SetCharacter { ids: Vec<u64>, character: String },
    /// One host-reviewed casting pass. Include the original rows to reject
    /// concurrent edits, even when the role itself did not change.
    AssignRoles(Vec<(Line, String)>),
    ProjectMix(Mix),
    RoleEffects { role: String, chain: Chain },
    /// Saves a role's shared chain into its role preset and links the role to it.
    RoleVoice { role: String, effects: Vec<Effect>, pitch: f32, icon: Option<String> },
    /// Changes the scene preset library.
    Preset(PresetOp),
    /// Chooses the video audio tracks heard as the original and the background (-1: none).
    AudioTracks { original: i32, backing: i32 },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum PresetOp {
    Create { id: String, name: String, icon: Option<String>, effects: Vec<Effect>, pitch: Option<f32>, created_by: String },
    Rename { id: String, name: String },
    /// `icon: None` keeps the current icon; `"voice"` clears it.
    Update { id: String, icon: Option<String>, effects: Vec<Effect>, pitch: Option<f32> },
    /// Deletes a preset; every link to it becomes a private copy of its sound.
    Delete { id: String },
}

fn preset_name(scene: &Scene, id: &str, name: &str) -> Result<String> {
    let name = name.trim();
    ensure!(voice::valid_name(name), "preset.invalid");
    ensure!(!track_order(scene).iter().any(|role| role == name), "preset.roleName");
    ensure!(!scene.voice_presets.values().any(|preset| preset.id != id && preset.name == name), "preset.invalid");
    Ok(name.to_owned())
}

fn preset_settings(effects: &[Effect], pitch: Option<f32>) -> Result<()> {
    ensure!(effects.len() <= voice::MAX_STORED && voice::safe(pitch.unwrap_or(0.0), effects), "preset.limit");
    Ok(())
}

fn detach_everywhere(scene: &mut Scene, trash: &mut [Line], id: &str) {
    let reference = scene.clone();
    for chain in scene.role_effects.values_mut().chain(scene.tracks.iter_mut().map(|track| &mut track.voice)) {
        if chain.voice_preset_id.as_deref() == Some(id) {
            voice::detach_role(&reference, chain);
        }
    }
    for line in scene.lines.iter_mut().chain(trash.iter_mut()) {
        for take in std::iter::once(&mut line.take).chain(line.take_history.iter_mut()) {
            if take.voice_preset_id.as_deref() == Some(id) {
                voice::detach(&reference, take);
            }
        }
    }
}

fn apply_preset(staged: &mut Scene, bin: &mut [Line], op: PresetOp) -> Result<()> {
    match op {
        PresetOp::Create { id, name, icon, effects, pitch, created_by } => {
            ensure!(!id.is_empty() && id.len() <= 64 && !staged.voice_presets.contains_key(&id), "preset.conflict");
            ensure!(staged.voice_presets.len() < voice::MAX_PRESETS, "preset.capacity");
            let name = preset_name(staged, &id, &name)?;
            preset_settings(&effects, pitch)?;
            let icon = icon.filter(|icon| icon != "voice");
            ensure!(icon.as_deref().is_none_or(voice::valid_icon), "preset.invalid");
            staged.voice_presets.insert(id.clone(), Preset { id, name, effects, pitch, created_by, revision: 1, icon, role: None });
        }
        PresetOp::Rename { id, name } => {
            let name = preset_name(staged, &id, &name)?;
            let preset = staged.voice_presets.get_mut(&id).context("preset.missing")?;
            ensure!(preset.role.is_none(), "preset.roleOnly");
            preset.name = name;
            preset.revision = preset.revision.checked_add(1).context("preset.limit")?;
        }
        PresetOp::Update { id, icon, effects, pitch } => {
            preset_settings(&effects, pitch)?;
            ensure!(icon.as_deref().is_none_or(voice::valid_icon), "preset.invalid");
            let preset = staged.voice_presets.get_mut(&id).context("preset.missing")?;
            ensure!(preset.role.is_none(), "preset.roleOnly");
            preset.effects = effects;
            preset.pitch = pitch;
            if let Some(icon) = icon {
                preset.icon = (icon != "voice").then_some(icon);
            }
            preset.revision = preset.revision.checked_add(1).context("preset.limit")?;
        }
        PresetOp::Delete { id } => {
            let preset = staged.voice_presets.get(&id).context("preset.missing")?;
            ensure!(preset.role.is_none(), "preset.roleOnly");
            detach_everywhere(staged, bin, &id);
            staged.voice_presets.remove(&id);
        }
    }
    Ok(())
}

fn apply_role_voice(staged: &mut Scene, role: String, effects: Vec<Effect>, pitch: f32, icon: Option<String>) -> Result<()> {
    ensure!(track_order(staged).contains(&role), "fx.missing");
    ensure!(effects.len() <= voice::MAX_STORED && voice::safe(pitch, &effects), "fx.limit");
    ensure!(icon.as_deref().is_none_or(voice::valid_icon), "fx.invalid");
    let existing = voice::role_preset(staged, &role).cloned();
    let id = existing.as_ref().map_or_else(voice::new_id, |preset| preset.id.clone());
    // Imported roles can have longer names than a preset.
    let mut units = 0;
    let name: String = role
        .chars()
        .take_while(|letter| {
            units += letter.len_utf16();
            units <= voice::MAX_NAME
        })
        .collect();
    if existing.is_none() {
        ensure!(staged.voice_presets.len() < voice::MAX_PRESETS, "preset.capacity");
    }
    let mut preset = existing.unwrap_or(Preset {
        id: id.clone(),
        name: name.clone(),
        effects: Vec::new(),
        pitch: None,
        created_by: staged.role_claims.get(&role).cloned().unwrap_or_else(|| "Dubline".into()),
        revision: 0,
        icon: None,
        role: Some(role.clone()),
    });
    preset.name = name;
    preset.role = Some(role.clone());
    preset.effects = effects;
    preset.pitch = Some(pitch);
    if let Some(icon) = icon {
        preset.icon = (icon != "voice").then_some(icon);
    }
    preset.revision = preset.revision.checked_add(1).context("preset.limit")?;
    staged.voice_presets.insert(id.clone(), preset);
    staged.role_effects.insert(
        role,
        Chain { pitch: 0.0, effects: Vec::new(), voice_preset_id: Some(id), use_preset_pitch: true, preset_modified: Some(false) },
    );
    Ok(())
}

/// A role's own preset leaves with the role: only that role could link to it.
fn drop_role_preset(scene: &mut Scene, role: &str) {
    scene.voice_presets.retain(|_, preset| preset.role.as_deref() != Some(role));
}

/// Track order: declared roles first, then characters that only appear on lines.
pub fn track_order(scene: &Scene) -> Vec<String> {
    let mut names: Vec<String> = Vec::new();
    let mut seen = BTreeSet::new();
    for name in scene.roles.iter().chain(scene.lines.iter().map(|line| &line.character)) {
        if !name.is_empty() && seen.insert(name) {
            names.push(name.clone());
        }
    }
    names
}

fn valid_name(name: &str) -> Result<()> {
    ensure!(
        !name.trim().is_empty() && crate::model::text_len(name) <= 40 && !name.chars().any(char::is_control),
        "Invalid role name"
    );
    Ok(())
}

/// A role lines may go to: one the scene has, whatever its name (imported ones can be
/// long), or a new one with a valid name.
fn valid_role(scene: &Scene, name: &str) -> Result<()> {
    if scene.roles.iter().any(|role| role == name) { Ok(()) } else { valid_name(name) }
}

/// Numbers for `count` new lines: above `last` and every line of the scene and its trash,
/// or the lowest free ones once the numbers above run out.
pub(crate) fn line_ids(scene: &Scene, trash: &[Line], last: u64, count: usize) -> Vec<u64> {
    let used: BTreeSet<u64> = scene.lines.iter().chain(trash).map(|line| line.id).collect();
    let last = used.last().copied().unwrap_or(0).max(last);
    if last <= MAX_LINE_ID - count as u64 {
        (last + 1..=last + count as u64).collect()
    } else {
        (1..=MAX_LINE_ID).filter(|id| !used.contains(id)).take(count).collect()
    }
}

/// Applies `op` to the scene and the scene trash, all or nothing. Returns the ids it created.
pub fn apply_op(scene: &mut Scene, trash: &mut Vec<Line>, op: SceneOp) -> Result<Option<u64>> {
    let mut staged = scene.clone();
    let mut bin = trash.clone();
    let mut created = None;
    match op {
        SceneOp::CreateLine(mut line) => {
            ensure!(!staged.protect_timings, "Timings are protected");
            valid_role(&staged, &line.character)?;
            let mut others = staged.lines.iter().chain(bin.iter());
            if line.id == 0 || others.any(|other| other.id == line.id) {
                line.id = line_ids(&staged, &bin, 0, 1).first().copied().context("Too many lines or roles")?;
            }
            // Only a voice file another line already uses, as a copied line does: any other
            // path could not be saved, or would name a file nobody has.
            let mut others = staged.lines.iter().chain(bin.iter());
            if !others.any(|other| other.reference == line.reference) {
                line.reference = None;
            }
            line.claimed_by = None;
            line.take = Default::default();
            line.take_history.clear();
            if !staged.roles.contains(&line.character) {
                staged.roles.push(line.character.clone());
            }
            created = Some(line.id);
            staged.lines.push(line);
        }
        SceneOp::DeleteLines(ids) => {
            ensure!(!staged.protect_timings, "Timings are protected");
            // Two participants can delete overlapping selections. A line already
            // in the trash must stay there with all its takes.
            let ids: BTreeSet<_> = ids.into_iter().collect();
            let before = bin.len();
            bin.extend(staged.lines.extract_if(.., |line| ids.contains(&line.id)));
            ensure!(bin.len() > before, "The lines are unavailable");
        }
        SceneOp::RestoreLines(ids) => {
            ensure!(!staged.protect_timings, "Timings are protected");
            let ids: BTreeSet<_> = ids.into_iter().collect();
            let mut active: BTreeSet<_> = staged.lines.iter().map(|line| line.id).collect();
            let mut roles: BTreeSet<_> = staged.roles.iter().cloned().collect();
            let before = staged.lines.len();
            for line in bin.extract_if(.., |line| ids.contains(&line.id)) {
                ensure!(active.insert(line.id), "A line with this id already exists");
                if roles.insert(line.character.clone()) {
                    staged.roles.push(line.character.clone());
                }
                staged.lines.push(line);
            }
            ensure!(staged.lines.len() > before, "The lines are no longer in the trash");
        }
        SceneOp::PurgeLines(ids) => {
            let ids: BTreeSet<_> = ids.into_iter().collect();
            bin.retain(|line| !ids.contains(&line.id));
        }
        SceneOp::AddTrack(name) => {
            let name = name.trim().to_owned();
            valid_name(&name)?;
            let mut order = track_order(&staged);
            ensure!(!order.contains(&name), "A role already has that name");
            order.push(name);
            staged.roles = order;
        }
        SceneOp::MoveTrack { role, index } => {
            let mut order = track_order(&staged);
            ensure!(order.contains(&role), "Role not found");
            order.retain(|name| *name != role);
            order.insert(index.min(order.len()), role);
            staged.roles = order;
        }
        SceneOp::DeleteTrack { role, transfer } => {
            ensure!(track_order(&staged).contains(&role), "Role not found");
            match transfer {
                Some(target) => {
                    valid_role(&staged, &target)?;
                    ensure!(target != role, "Choose another role");
                    for line in staged.lines.iter_mut().filter(|line| line.character == role) {
                        line.character = target.clone();
                        line.claimed_by = None;
                    }
                    if !staged.roles.contains(&target) {
                        staged.roles.push(target);
                    }
                }
                None if staged.lines.iter().any(|line| line.character == role) => {
                    ensure!(!staged.protect_timings, "Timings are protected");
                    bin.extend(staged.lines.extract_if(.., |line| line.character == role));
                }
                None => {}
            }
            staged.roles.retain(|name| *name != role);
            staged.role_claims.remove(&role);
            staged.role_effects.remove(&role);
            drop_role_preset(&mut staged, &role);
        }
        SceneOp::RenameTrack { from, to } => {
            let to = to.trim().to_owned();
            valid_role(&staged, &to)?;
            // The track may have been renamed or deleted since the author saw it.
            ensure!(track_order(&staged).contains(&from), "Role not found");
            if from != to {
                if track_order(&staged).contains(&to) {
                    // Merge into the existing track, keeping its settings.
                    for line in staged.lines.iter_mut().filter(|line| line.character == from) {
                        line.character = to.clone();
                        line.claimed_by = None;
                    }
                    staged.roles.retain(|name| *name != from);
                    staged.role_claims.remove(&from);
                    staged.role_effects.remove(&from);
                    drop_role_preset(&mut staged, &from);
                } else {
                    if !staged.roles.contains(&from) {
                        staged.roles.push(from.clone());
                    }
                    rename_role(&mut staged, &from, &to)?;
                }
                for line in bin.iter_mut().filter(|line| line.character == from) {
                    line.character = to.clone();
                }
            }
        }
        SceneOp::AssignRoles(assignments) => {
            ensure!(!assignments.is_empty() && assignments.len() <= staged.lines.len(), "Invalid role batch");
            let index: BTreeMap<_, _> = staged.lines.iter().enumerate().map(|(i, line)| (line.id, i)).collect();
            let mut roles: BTreeSet<_> = staged.roles.iter().cloned().collect();
            let mut seen = BTreeSet::new();
            for (expected, role) in assignments {
                ensure!(seen.insert(expected.id), "Duplicate line");
                let line = &mut staged.lines[*index.get(&expected.id).context("Line no longer exists")?];
                ensure!(*line == expected && line.character != role, "Line changed, refresh assignments");
                if roles.insert(role.clone()) {
                    valid_name(&role)?;
                    staged.roles.push(role.clone());
                }
                line.character = role;
                line.claimed_by = None;
            }
        }
        SceneOp::SetCharacter { ids, character } => {
            valid_role(&staged, &character)?;
            let ids: BTreeSet<_> = ids.into_iter().collect();
            let mut moved = 0;
            for line in staged.lines.iter_mut().filter(|line| ids.contains(&line.id)) {
                if line.character != character {
                    line.character = character.clone();
                    line.claimed_by = None;
                    moved += 1;
                }
            }
            ensure!(moved > 0, "Nothing to move");
            if !staged.roles.contains(&character) {
                staged.roles.push(character);
            }
        }
        SceneOp::ProjectMix(mix) => staged.mix = mix,
        SceneOp::RoleEffects { role, chain } => {
            ensure!(track_order(&staged).contains(&role), "Role not found");
            staged.role_effects.insert(role, chain);
        }
        SceneOp::RoleVoice { role, effects, pitch, icon } => apply_role_voice(&mut staged, role, effects, pitch, icon)?,
        SceneOp::Preset(op) => apply_preset(&mut staged, &mut bin, op)?,
        SceneOp::AudioTracks { original, backing } => {
            let count = staged.media.audio_tracks.len() as i32;
            ensure!(count > 0 && (-1..count).contains(&original) && (-1..count).contains(&backing), "Invalid audio track");
            staged.media.original_track = original;
            staged.media.backing_track = backing;
        }
    }
    staged.validate()?;
    if bin.len() > crate::model::MAX_LINES {
        let excess = bin.len() - crate::model::MAX_LINES;
        bin.drain(..excess);
    }
    *scene = staged;
    *trash = bin;
    Ok(created)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Take;

    fn sample() -> Scene {
        let mut scene = Scene::new("Scene".into());
        scene.roles = vec!["A".into(), "B".into()];
        for (id, role) in [(1, "A"), (2, "A"), (3, "B")] {
            scene.lines.push(Line { id, character: role.into(), start: id as f64, end: id as f64 + 0.5, ..Line::default() });
        }
        scene
    }

    #[test]
    fn scene_ops_cover_lines_tracks_and_trash() -> Result<()> {
        let mut scene = sample();
        let mut trash = Vec::new();
        let id = apply_op(&mut scene, &mut trash, SceneOp::CreateLine(Line { id: 2, character: "C".into(), start: 9.0, end: 10.0, ..Line::default() }))?;
        assert_eq!(id, Some(4));
        assert_eq!(track_order(&scene), ["A", "B", "C"]);
        apply_op(&mut scene, &mut trash, SceneOp::DeleteLines(vec![1, 4]))?;
        assert_eq!((scene.lines.len(), trash.len()), (2, 2));
        apply_op(&mut scene, &mut trash, SceneOp::RestoreLines(vec![1]))?;
        assert!(scene.lines.iter().any(|line| line.id == 1));
        apply_op(&mut scene, &mut trash, SceneOp::MoveTrack { role: "B".into(), index: 0 })?;
        assert_eq!(track_order(&scene)[0], "B");
        apply_op(&mut scene, &mut trash, SceneOp::RenameTrack { from: "A".into(), to: "B".into() })?;
        assert!(scene.lines.iter().all(|line| line.character == "B"));
        apply_op(&mut scene, &mut trash, SceneOp::DeleteTrack { role: "B".into(), transfer: Some("Narrator".into()) })?;
        assert!(scene.lines.iter().all(|line| line.character == "Narrator"));
        apply_op(&mut scene, &mut trash, SceneOp::DeleteTrack { role: "Narrator".into(), transfer: None })?;
        assert!(scene.lines.is_empty());
        let before = scene.clone();
        assert!(apply_op(&mut scene, &mut trash, SceneOp::AddTrack("\u{7}".into())).is_err());
        assert_eq!(scene, before);
        Ok(())
    }

    #[test]
    fn a_stale_patch_rolls_back_the_entire_batch() {
        let mut scene = Scene::new("Scene".into());
        scene.editor_mode = EditorMode::Edit;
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

    #[test]
    fn preset_library_and_role_voices() -> Result<()> {
        let mut scene = sample();
        scene.lines[0].take = Take { asset: Some("a".into()), id: Some("t1".into()), ..Take::default() };
        let mut trash = Vec::new();
        let robot = Effect::new(crate::model::EffectKind::Robot);
        let create = SceneOp::Preset(PresetOp::Create {
            id: "p1".into(),
            name: "Bot".into(),
            icon: Some("robot".into()),
            effects: vec![robot],
            pitch: Some(2.0),
            created_by: "Ann".into(),
        });
        apply_op(&mut scene, &mut trash, create)?;
        assert!(apply_op(&mut scene, &mut trash, SceneOp::Preset(PresetOp::Rename { id: "p1".into(), name: "A".into() })).is_err());
        voice::link(&mut scene.lines[0].take, "p1", true);
        scene.validate()?;
        let line = scene.lines[0].clone();
        let sound = voice::resolve(&scene, &line, &line.take);
        let before = scene.clone();
        apply_op(&mut scene, &mut trash, SceneOp::Preset(PresetOp::Delete { id: "p1".into() }))?;
        assert!(scene.voice_presets.is_empty());
        let detached = voice::resolve(&scene, &scene.lines[0], &scene.lines[0].take);
        assert_eq!(detached.0, sound.0);
        assert_eq!(detached.1.len(), sound.1.len());
        assert_ne!(scene.lines[0].take, before.lines[0].take);

        let echo = Effect::new(crate::model::EffectKind::Echo);
        apply_op(&mut scene, &mut trash, SceneOp::RoleVoice { role: "A".into(), effects: vec![echo.clone()], pitch: -3.0, icon: None })?;
        let preset = voice::role_preset(&scene, "A").context("role preset")?.clone();
        assert_eq!(preset.role.as_deref(), Some("A"));
        assert_eq!(voice::role_voice(&scene, "A"), (-3.0, vec![echo]));
        apply_op(&mut scene, &mut trash, SceneOp::RoleVoice { role: "A".into(), effects: Vec::new(), pitch: 0.0, icon: Some("music".into()) })?;
        assert_eq!(voice::role_preset(&scene, "A").map(|preset| preset.id.clone()), Some(preset.id));
        assert_eq!(scene.voice_presets.len(), 1);
        Ok(())
    }
}
