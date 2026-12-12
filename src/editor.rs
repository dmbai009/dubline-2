use crate::model::{Chain, EditorMode, Effect, Line, Mix, PitchMode, Preset, Scene, Take};
use crate::voice;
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
        scene.editor_mode == EditorMode::Edit,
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
    ProjectMix(Mix),
    RoleEffects { role: String, chain: Chain },
    /// Saves a role's shared chain into its role preset and links the role to it.
    RoleVoice { role: String, effects: Vec<Effect>, pitch: f32, icon: Option<String> },
    /// Changes the scene preset library.
    Preset(PresetOp),
    /// Restores earlier voice settings; produced only by undo.
    Voice(VoiceRestore),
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

/// The voice settings of one take, addressed by line and take id.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TakeVoice {
    pub line: u64,
    pub take: Option<String>,
    pub effects: Option<Vec<Effect>>,
    pub effect: String,
    pub pitch: f32,
    pub pitch_mode: PitchMode,
    pub inherit_role_effects: bool,
    pub excluded_role_effect_ids: Vec<String>,
    pub voice_preset_id: Option<String>,
    pub use_preset_pitch: bool,
    pub preset_modified: Option<bool>,
}

impl TakeVoice {
    fn of(line: u64, take: &Take) -> Self {
        Self {
            line,
            take: take.id.clone(),
            effects: take.effects.clone(),
            effect: take.effect.clone(),
            pitch: take.pitch,
            pitch_mode: take.pitch_mode,
            inherit_role_effects: take.inherit_role_effects,
            excluded_role_effect_ids: take.excluded_role_effect_ids.clone(),
            voice_preset_id: take.voice_preset_id.clone(),
            use_preset_pitch: take.use_preset_pitch,
            preset_modified: take.preset_modified,
        }
    }

    fn write(&self, take: &mut Take) {
        take.effects = self.effects.clone();
        take.effect = self.effect.clone();
        take.pitch = self.pitch;
        take.pitch_mode = self.pitch_mode;
        take.inherit_role_effects = self.inherit_role_effects;
        take.excluded_role_effect_ids = self.excluded_role_effect_ids.clone();
        take.voice_preset_id = self.voice_preset_id.clone();
        take.use_preset_pitch = self.use_preset_pitch;
        take.preset_modified = self.preset_modified;
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct VoiceRestore {
    pub roles: Vec<(String, Option<Chain>)>,
    pub presets: Vec<(String, Option<Preset>)>,
    pub takes: Vec<TakeVoice>,
}

fn voice_takes(lines: &[Line]) -> Vec<TakeVoice> {
    lines
        .iter()
        .flat_map(|line| std::iter::once(&line.take).chain(&line.take_history).map(|take| TakeVoice::of(line.id, take)))
        .collect()
}

/// The voice settings that differ between two scenes, as they were in `before`.
pub fn voice_difference(before: &Scene, before_trash: &[Line], after: &Scene, after_trash: &[Line]) -> VoiceRestore {
    let mut restore = VoiceRestore::default();
    let names: BTreeSet<&String> = before.role_effects.keys().chain(after.role_effects.keys()).collect();
    for name in names {
        if before.role_effects.get(name) != after.role_effects.get(name) {
            restore.roles.push((name.clone(), before.role_effects.get(name).cloned()));
        }
    }
    let ids: BTreeSet<&String> = before.voice_presets.keys().chain(after.voice_presets.keys()).collect();
    for id in ids {
        if before.voice_presets.get(id) != after.voice_presets.get(id) {
            restore.presets.push((id.clone(), before.voice_presets.get(id).cloned()));
        }
    }
    let mut old = voice_takes(&before.lines);
    old.extend(voice_takes(before_trash));
    let mut new = voice_takes(&after.lines);
    new.extend(voice_takes(after_trash));
    for take in old {
        let current = new.iter().find(|item| item.line == take.line && item.take == take.take);
        if current.is_some_and(|current| *current != take) {
            restore.takes.push(take);
        }
    }
    restore
}

/// Undo steps for `op`, given the scene before and after it.
pub fn undo_steps(before: &Scene, before_trash: &[Line], after: &Scene, after_trash: &[Line], op: &SceneOp, created: Option<u64>) -> Vec<SceneOp> {
    match op {
        SceneOp::RoleVoice { .. } | SceneOp::Preset(_) | SceneOp::Voice(_) => {
            let restore = voice_difference(before, before_trash, after, after_trash);
            if restore == VoiceRestore::default() { Vec::new() } else { vec![SceneOp::Voice(restore)] }
        }
        _ => inverse(before, op, created),
    }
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
    for chain in scene.role_effects.values_mut() {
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
            preset.revision += 1;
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
            preset.revision += 1;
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
    if existing.is_none() {
        ensure!(staged.voice_presets.len() < voice::MAX_PRESETS, "preset.capacity");
    }
    let mut preset = existing.unwrap_or(Preset {
        id: id.clone(),
        name: role.clone(),
        effects: Vec::new(),
        pitch: None,
        created_by: staged.role_claims.get(&role).cloned().unwrap_or_else(|| "Dubline".into()),
        revision: 0,
        icon: None,
        role: Some(role.clone()),
    });
    preset.name = role.clone();
    preset.role = Some(role.clone());
    preset.effects = effects;
    preset.pitch = Some(pitch);
    if let Some(icon) = icon {
        preset.icon = (icon != "voice").then_some(icon);
    }
    preset.revision += 1;
    staged.voice_presets.insert(id.clone(), preset);
    staged.role_effects.insert(
        role,
        Chain { pitch: 0.0, effects: Vec::new(), voice_preset_id: Some(id), use_preset_pitch: true, preset_modified: Some(false) },
    );
    Ok(())
}

fn apply_restore(staged: &mut Scene, bin: &mut [Line], restore: VoiceRestore) {
    for (name, chain) in restore.roles {
        match chain {
            Some(chain) => {
                staged.role_effects.insert(name, chain);
            }
            None => {
                staged.role_effects.remove(&name);
            }
        }
    }
    for (id, preset) in restore.presets {
        match preset {
            Some(preset) => {
                staged.voice_presets.insert(id, preset);
            }
            None => {
                staged.voice_presets.remove(&id);
            }
        }
    }
    for voice in restore.takes {
        for line in staged.lines.iter_mut().chain(bin.iter_mut()).filter(|line| line.id == voice.line) {
            for take in std::iter::once(&mut line.take).chain(line.take_history.iter_mut()) {
                if take.id == voice.take {
                    voice.write(take);
                }
            }
        }
    }
}

/// Track order: declared roles first, then characters that only appear on lines.
pub fn track_order(scene: &Scene) -> Vec<String> {
    let mut names: Vec<String> = Vec::new();
    for name in scene.roles.iter().chain(scene.lines.iter().map(|line| &line.character)) {
        if !name.is_empty() && !names.contains(name) {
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

/// Operations that undo `op`, computed against the scene before it was applied.
pub fn inverse(before: &Scene, op: &SceneOp, created: Option<u64>) -> Vec<SceneOp> {
    let order = track_order(before);
    let index = |role: &str| order.iter().position(|name| name == role).unwrap_or(order.len());
    let lines_of = |role: &str| -> Vec<u64> {
        before.lines.iter().filter(|line| line.character == role).map(|line| line.id).collect()
    };
    match op {
        SceneOp::CreateLine(_) => created
            .map(|id| vec![SceneOp::DeleteLines(vec![id]), SceneOp::PurgeLines(vec![id])])
            .unwrap_or_default(),
        SceneOp::DeleteLines(ids) => {
            let existing: Vec<u64> = ids.iter().copied().filter(|id| before.lines.iter().any(|line| line.id == *id)).collect();
            vec![SceneOp::RestoreLines(existing)]
        }
        SceneOp::RestoreLines(ids) => vec![SceneOp::DeleteLines(ids.clone())],
        SceneOp::PurgeLines(_) => Vec::new(),
        SceneOp::AddTrack(name) => vec![SceneOp::DeleteTrack { role: name.trim().to_owned(), transfer: None }],
        SceneOp::MoveTrack { role, .. } => vec![SceneOp::MoveTrack { role: role.clone(), index: index(role) }],
        SceneOp::DeleteTrack { role, transfer } => {
            let ids = lines_of(role);
            let mut steps = Vec::new();
            if ids.is_empty() {
                steps.push(SceneOp::AddTrack(role.clone()));
            } else if transfer.is_some() {
                steps.push(SceneOp::SetCharacter { ids, character: role.clone() });
            } else {
                steps.push(SceneOp::RestoreLines(ids));
            }
            steps.push(SceneOp::MoveTrack { role: role.clone(), index: index(role) });
            if let Some(chain) = before.role_effects.get(role) {
                steps.push(SceneOp::RoleEffects { role: role.clone(), chain: chain.clone() });
            }
            steps
        }
        SceneOp::RenameTrack { from, to } => {
            let to = to.trim().to_owned();
            if order.contains(&to) {
                vec![
                    SceneOp::SetCharacter { ids: lines_of(from), character: from.clone() },
                    SceneOp::MoveTrack { role: from.clone(), index: index(from) },
                ]
            } else {
                vec![SceneOp::RenameTrack { from: to, to: from.clone() }]
            }
        }
        SceneOp::SetCharacter { ids, .. } => {
            let mut groups: Vec<(String, Vec<u64>)> = Vec::new();
            for line in before.lines.iter().filter(|line| ids.contains(&line.id)) {
                match groups.iter_mut().find(|(role, _)| *role == line.character) {
                    Some((_, group)) => group.push(line.id),
                    None => groups.push((line.character.clone(), vec![line.id])),
                }
            }
            groups
                .into_iter()
                .map(|(character, ids)| SceneOp::SetCharacter { ids, character })
                .collect()
        }
        SceneOp::ProjectMix(_) => vec![SceneOp::ProjectMix(before.mix.clone())],
        SceneOp::RoleEffects { role, .. } => vec![SceneOp::RoleEffects {
            role: role.clone(),
            chain: before.role_effects.get(role).cloned().unwrap_or_default(),
        }],
        SceneOp::RoleVoice { .. } | SceneOp::Preset(_) | SceneOp::Voice(_) => Vec::new(),
        SceneOp::AudioTracks { .. } => vec![SceneOp::AudioTracks {
            original: before.media.original_track,
            backing: before.media.backing_track,
        }],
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
            valid_name(&line.character)?;
            let taken = |id: u64| staged.lines.iter().chain(bin.iter()).any(|line| line.id == id);
            if line.id == 0 || taken(line.id) {
                line.id = staged
                    .lines
                    .iter()
                    .chain(bin.iter())
                    .map(|line| line.id)
                    .max()
                    .unwrap_or(0)
                    + 1;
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
            let removed: Vec<Line> = staged.lines.iter().filter(|line| ids.contains(&line.id)).cloned().collect();
            ensure!(!removed.is_empty(), "The lines are unavailable");
            staged.lines.retain(|line| !ids.contains(&line.id));
            bin.retain(|line| !ids.contains(&line.id));
            bin.extend(removed);
        }
        SceneOp::RestoreLines(ids) => {
            ensure!(!staged.protect_timings, "Timings are protected");
            let restored: Vec<Line> = bin.iter().filter(|line| ids.contains(&line.id)).cloned().collect();
            ensure!(!restored.is_empty(), "The lines are no longer in the trash");
            bin.retain(|line| !ids.contains(&line.id));
            for line in restored {
                if !staged.roles.contains(&line.character) {
                    staged.roles.push(line.character.clone());
                }
                if !staged.lines.iter().any(|existing| existing.id == line.id) {
                    staged.lines.push(line);
                }
            }
        }
        SceneOp::PurgeLines(ids) => {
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
            let lines: Vec<u64> = staged.lines.iter().filter(|line| line.character == role).map(|line| line.id).collect();
            match transfer {
                Some(target) => {
                    valid_name(&target)?;
                    ensure!(target != role, "Choose another role");
                    for line in staged.lines.iter_mut().filter(|line| line.character == role) {
                        line.character = target.clone();
                        line.claimed_by = None;
                    }
                    if !staged.roles.contains(&target) {
                        staged.roles.push(target);
                    }
                }
                None if !lines.is_empty() => {
                    ensure!(!staged.protect_timings, "Timings are protected");
                    let removed: Vec<Line> = staged.lines.iter().filter(|line| line.character == role).cloned().collect();
                    staged.lines.retain(|line| line.character != role);
                    bin.extend(removed);
                }
                None => {}
            }
            staged.roles.retain(|name| *name != role);
            staged.role_claims.remove(&role);
            staged.role_effects.remove(&role);
        }
        SceneOp::RenameTrack { from, to } => {
            let to = to.trim().to_owned();
            valid_name(&to)?;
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
        SceneOp::SetCharacter { ids, character } => {
            valid_name(&character)?;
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
        SceneOp::Voice(restore) => apply_restore(&mut staged, &mut bin, restore),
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
    fn preset_library_role_voices_and_voice_undo() -> Result<()> {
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
        let undo = undo_steps(&before, &[], &scene, &trash, &SceneOp::Preset(PresetOp::Delete { id: "p1".into() }), None);
        for step in undo {
            apply_op(&mut scene, &mut trash, step)?;
        }
        assert_eq!(scene.voice_presets, before.voice_presets);
        assert_eq!(scene.lines[0].take, before.lines[0].take);

        let echo = Effect::new(crate::model::EffectKind::Echo);
        apply_op(&mut scene, &mut trash, SceneOp::RoleVoice { role: "A".into(), effects: vec![echo.clone()], pitch: -3.0, icon: None })?;
        let preset = voice::role_preset(&scene, "A").context("role preset")?.clone();
        assert_eq!(preset.role.as_deref(), Some("A"));
        assert_eq!(voice::role_voice(&scene, "A"), (-3.0, vec![echo]));
        apply_op(&mut scene, &mut trash, SceneOp::RoleVoice { role: "A".into(), effects: Vec::new(), pitch: 0.0, icon: Some("music".into()) })?;
        assert_eq!(voice::role_preset(&scene, "A").map(|preset| preset.id.clone()), Some(preset.id));
        assert_eq!(scene.voice_presets.len(), 2);
        Ok(())
    }
}
