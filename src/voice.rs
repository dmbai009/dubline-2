//! Voice chains and the scene preset library: own chains, live preset links,
//! role inheritance and the processing limits shared by every participant.
use crate::model::{Chain, Effect, EffectKind, EffectParameters, Line, PitchMode, Preset, Scene, Take};
use std::collections::BTreeSet;
use uuid::Uuid;

pub const MAX_EFFECTS: usize = 8;
pub const MAX_STORED: usize = 16;
pub const MAX_HEAVY: usize = 4;
pub const MAX_TAIL: f32 = 12.0;
pub const MAX_PRESETS: usize = 50;
pub const MAX_NAME: usize = 80;
pub const EQ_BANDS: [u32; 5] = [100, 300, 1000, 3000, 10000];

/// Preset icons: key and glyph.
pub const ICONS: [(&str, &str); 12] = [
    ("voice", "◉"),
    ("sparkles", "✦"),
    ("robot", "🤖"),
    ("radio", "📻"),
    ("telephone", "☎"),
    ("monster", "👹"),
    ("thoughts", "💭"),
    ("cave", "◈"),
    ("behindDoor", "🚪"),
    ("megaphone", "📣"),
    ("echo", "≋"),
    ("music", "♫"),
];

pub fn icon(preset: &Preset) -> &'static str {
    preset
        .icon
        .as_deref()
        .and_then(|key| ICONS.iter().find(|(name, _)| *name == key))
        .map_or(ICONS[0].1, |(_, glyph)| glyph)
}

pub fn valid_icon(key: &str) -> bool {
    ICONS.iter().any(|(name, _)| *name == key)
}

/// The editable voice settings of a take or a role, in the original's field set.
#[derive(Clone, Debug, PartialEq)]
pub struct Voice {
    pub effects: Vec<Effect>,
    pub pitch: f32,
    pub pitch_mode: PitchMode,
    pub inherit: bool,
    pub excluded: Vec<String>,
    pub preset: Option<String>,
    pub use_preset_pitch: bool,
    /// `None` marks a legacy overlay (preset effects followed by own effects).
    pub modified: Option<bool>,
}

impl Voice {
    pub fn of_take(take: &Take) -> Self {
        Self {
            effects: take.effects.clone().unwrap_or_else(|| take.legacy_effects()),
            pitch: take.pitch,
            pitch_mode: take.pitch_mode,
            inherit: take.inherit_role_effects,
            excluded: take.excluded_role_effect_ids.clone(),
            preset: take.voice_preset_id.clone(),
            use_preset_pitch: take.use_preset_pitch,
            modified: take.preset_modified,
        }
    }

    pub fn of_role(chain: &Chain) -> Self {
        Self {
            effects: chain.effects.clone(),
            pitch: chain.pitch,
            pitch_mode: PitchMode::Override,
            inherit: false,
            excluded: Vec::new(),
            preset: chain.voice_preset_id.clone(),
            use_preset_pitch: chain.use_preset_pitch,
            modified: chain.preset_modified,
        }
    }

    pub fn write_take(&self, take: &mut Take) {
        take.effects = Some(self.effects.clone());
        take.effect = "none".into();
        take.pitch = self.pitch;
        take.pitch_mode = self.pitch_mode;
        take.inherit_role_effects = self.inherit;
        take.excluded_role_effect_ids = self.excluded.clone();
        take.voice_preset_id = self.preset.clone();
        take.use_preset_pitch = self.use_preset_pitch;
        take.preset_modified = self.modified;
    }
}

pub fn role(scene: &Scene, name: &str) -> Chain {
    scene.role_effects.get(name).cloned().unwrap_or_default()
}

pub fn preset<'a>(scene: &'a Scene, voice: &Voice) -> Option<&'a Preset> {
    voice.preset.as_ref().and_then(|id| scene.voice_presets.get(id))
}

/// The chain a take or role runs after any inherited role processing.
pub fn own_effects(scene: &Scene, voice: &Voice) -> Vec<Effect> {
    let linked = preset(scene, voice);
    match voice.modified {
        Some(true) => voice.effects.clone(),
        Some(false) => linked.map_or_else(|| voice.effects.clone(), |preset| preset.effects.clone()),
        None => {
            let mut effects = linked.map(|preset| preset.effects.clone()).unwrap_or_default();
            effects.extend(voice.effects.iter().cloned());
            effects
        }
    }
}

pub fn own_pitch(scene: &Scene, voice: &Voice) -> f32 {
    match preset(scene, voice).and_then(|preset| preset.pitch) {
        Some(pitch) if voice.modified != Some(true) && voice.use_preset_pitch => pitch,
        _ => voice.pitch,
    }
}

fn pitch_stage(id: String, semitones: f32) -> Effect {
    Effect {
        id,
        kind: EffectKind::Pitch,
        enabled: true,
        amount: 1.0,
        parameters: EffectParameters { semitones: Some(semitones), ..Default::default() },
    }
}

/// The editor shows a scalar pitch as the first, removable pitch stage.
pub fn editor_effects(scene: &Scene, voice: &Voice, include_pitch: bool) -> Vec<Effect> {
    let mut effects = own_effects(scene, voice);
    let pitch = own_pitch(scene, voice);
    if include_pitch && pitch != 0.0 {
        let mut id = String::from("legacy-pitch");
        while effects.iter().any(|item| item.id == id) {
            id.push_str("-p");
        }
        effects.insert(0, pitch_stage(id, pitch));
    }
    effects
}

/// Resolves a legacy overlay into one explicit chain.
pub fn editable(scene: &Scene, voice: &Voice) -> Voice {
    let mut next = voice.clone();
    let linked = preset(scene, voice);
    if voice.modified.is_none() {
        let modified = linked.is_some() && !voice.effects.is_empty();
        next.modified = Some(modified);
        if modified {
            next.effects = own_effects(scene, voice);
            let reserved: BTreeSet<String> = next.effects.iter().map(|item| item.id.clone()).collect();
            let mut seen = BTreeSet::new();
            for (index, item) in next.effects.iter_mut().enumerate() {
                if !seen.insert(item.id.clone()) {
                    let mut suffix = 0;
                    while reserved.contains(&format!("snapshot-{index}-{suffix}")) {
                        suffix += 1;
                    }
                    item.id = format!("snapshot-{index}-{suffix}");
                }
            }
            if voice.use_preset_pitch
                && let Some(pitch) = linked.and_then(|preset| preset.pitch)
            {
                next.pitch = pitch;
                next.pitch_mode = PitchMode::Override;
            }
            next.use_preset_pitch = false;
        } else if linked.is_none() {
            next.modified = Some(true);
        }
    }
    next
}

/// A private variant of a linked chain, ready for edits.
pub fn modify(scene: &Scene, voice: &Voice) -> Voice {
    let mut next = editable(scene, voice);
    if next.modified == Some(false) {
        next.effects = own_effects(scene, &next);
        if next.use_preset_pitch && preset(scene, &next).and_then(|preset| preset.pitch).is_some() {
            next.pitch = own_pitch(scene, &next);
            next.pitch_mode = PitchMode::Override;
        }
        next.use_preset_pitch = false;
        next.modified = Some(true);
    }
    next
}

pub fn role_voice(scene: &Scene, name: &str) -> (f32, Vec<Effect>) {
    let voice = Voice::of_role(&role(scene, name));
    (own_pitch(scene, &voice), own_effects(scene, &voice))
}

/// The complete chain of a take: pitch, inherited role effects, then its own chain.
pub fn resolve(scene: &Scene, line: &Line, take: &Take) -> (f32, Vec<Effect>) {
    let own = Voice::of_take(take);
    let (role_pitch, shared) = role_voice(scene, &line.character);
    let mut effects: Vec<Effect> = if own.inherit {
        shared.into_iter().filter(|item| !own.excluded.contains(&item.id)).collect()
    } else {
        Vec::new()
    };
    effects.extend(own_effects(scene, &own));
    let linked = preset(scene, &own).and_then(|preset| preset.pitch);
    let pitch = match linked {
        Some(pitch) if own.modified != Some(true) && own.use_preset_pitch => pitch,
        _ if own.pitch_mode == PitchMode::Inherit => role_pitch,
        _ => own.pitch,
    };
    (pitch, effects)
}

pub fn is_active(item: &Effect) -> bool {
    item.enabled
        && item.amount > 0.0
        && (item.kind != EffectKind::Pitch || item.parameters.semitones.unwrap_or(0.0) != 0.0)
        && (item.kind != EffectKind::Equalizer
            || item.parameters.gains.unwrap_or_default().iter().any(|gain| *gain != 0.0))
}

pub fn active(items: &[Effect]) -> Vec<&Effect> {
    items.iter().filter(|item| is_active(item)).collect()
}

/// Seconds of sound an effect adds after the recording ends.
pub fn tail(item: &Effect) -> f32 {
    if !item.enabled || item.amount == 0.0 {
        return 0.0;
    }
    match item.kind {
        EffectKind::Echo => {
            let delay = item.parameters.delay.unwrap_or(0.22);
            let feedback = item.parameters.feedback.unwrap_or(0.35);
            delay * if feedback > 0.0 { (0.001f32.ln() / feedback.ln()).ceil() } else { 1.0 }
        }
        EffectKind::Robot => 0.12,
        EffectKind::Radio | EffectKind::Telephone => 0.08,
        EffectKind::Monster => 0.05,
        EffectKind::Thoughts => 0.7,
        EffectKind::Cave => 2.0,
        EffectKind::BehindDoor => 0.06,
        EffectKind::Megaphone => 0.15,
        EffectKind::Pitch | EffectKind::Equalizer => 0.0,
    }
}

/// The processing limits: 8 active effects, 4 heavy ones and 12 s of tails.
pub fn safe(pitch: f32, effects: &[Effect]) -> bool {
    let enabled = active(effects);
    (-12.0..=12.0).contains(&pitch)
        && enabled.len() <= MAX_EFFECTS
        && enabled
            .iter()
            .filter(|item| matches!(item.kind, EffectKind::Monster | EffectKind::Cave | EffectKind::Thoughts))
            .count()
            <= MAX_HEAVY
        && effects.iter().map(tail).sum::<f32>() <= MAX_TAIL
}

pub fn new_id() -> String {
    Uuid::new_v4().to_string()
}

/// Links a take to a library preset; the own chain becomes the preset's live chain.
pub fn link(take: &mut Take, id: &str, use_pitch: bool) {
    take.effects = Some(Vec::new());
    take.effect = "none".into();
    take.voice_preset_id = Some(id.into());
    take.use_preset_pitch = use_pitch;
    take.preset_modified = Some(false);
    if use_pitch {
        take.pitch = 0.0;
        take.pitch_mode = PitchMode::Override;
    }
}

/// Replaces a preset link with an exact private copy of its sound.
pub fn detach(scene: &Scene, take: &mut Take) {
    let own = Voice::of_take(take);
    let linked = preset(scene, &own);
    let effects = own_effects(scene, &own)
        .into_iter()
        .map(|mut item| {
            item.id = new_id();
            item
        })
        .collect();
    if own.modified != Some(true)
        && own.use_preset_pitch
        && let Some(pitch) = linked.and_then(|preset| preset.pitch)
    {
        take.pitch = pitch;
        take.pitch_mode = PitchMode::Override;
    }
    take.effects = Some(effects);
    take.effect = "none".into();
    take.voice_preset_id = None;
    take.use_preset_pitch = false;
    take.preset_modified = Some(true);
}

pub fn detach_role(scene: &Scene, chain: &mut Chain) {
    let voice = Voice::of_role(chain);
    chain.effects = own_effects(scene, &voice);
    chain.pitch = own_pitch(scene, &voice);
    chain.voice_preset_id = None;
    chain.use_preset_pitch = false;
    chain.preset_modified = Some(true);
}

/// The roles and lines a preset reaches.
pub struct Usage {
    pub roles: Vec<String>,
    pub lines: Vec<u64>,
}

pub fn usage(scene: &Scene, id: &str) -> Usage {
    let roles: Vec<String> = scene
        .role_effects
        .iter()
        .filter(|(_, chain)| chain.voice_preset_id.as_deref() == Some(id) && chain.preset_modified != Some(true))
        .map(|(name, _)| name.clone())
        .collect();
    let lines = scene
        .lines
        .iter()
        .filter(|line| {
            std::iter::once(&line.take).chain(&line.take_history).any(|take| {
                take.voice_preset_id.as_deref() == Some(id) && take.preset_modified != Some(true)
                    || roles.contains(&line.character)
                        && (take.inherit_role_effects
                            || take.pitch_mode == PitchMode::Inherit && role(scene, &line.character).use_preset_pitch)
            })
        })
        .map(|line| line.id)
        .collect();
    Usage { roles, lines }
}

/// The preset that holds a role's shared chain.
pub fn role_preset<'a>(scene: &'a Scene, name: &str) -> Option<&'a Preset> {
    let linked = preset(scene, &Voice::of_role(&role(scene, name)));
    match linked {
        Some(preset) if preset.role.as_deref() == Some(name) => Some(preset),
        _ => scene.voice_presets.values().find(|preset| preset.role.as_deref() == Some(name)),
    }
}

pub fn can_edit_role(scene: &Scene, name: &str, actor: &str, moderator: bool) -> bool {
    !actor.is_empty()
        && crate::editor::track_order(scene).iter().any(|role| role == name)
        && (moderator || scene.role_claims.get(name).is_some_and(|owner| owner == actor))
}

pub fn can_edit_preset(scene: &Scene, preset: &Preset, actor: &str, moderator: bool, update: bool) -> bool {
    if actor.is_empty() {
        return false;
    }
    if let Some(role) = &preset.role
        && !can_edit_role(scene, role, actor, moderator)
    {
        return false;
    }
    moderator || preset.created_by == actor || update && preset.role.is_some()
}

pub fn valid_name(name: &str) -> bool {
    !name.trim().is_empty() && name.chars().count() <= MAX_NAME && !name.chars().any(char::is_control)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scene() -> Scene {
        let mut scene = Scene::new("Scene".into());
        scene.roles = vec!["Hero".into()];
        scene.lines.push(Line { id: 1, character: "Hero".into(), start: 0.0, end: 1.0, ..Line::default() });
        let mut robot = Effect::new(EffectKind::Robot);
        robot.id = "robot".into();
        scene.voice_presets.insert(
            "p".into(),
            Preset {
                id: "p".into(),
                name: "Bot".into(),
                effects: vec![robot],
                pitch: Some(3.0),
                created_by: "Ann".into(),
                revision: 1,
                icon: None,
                role: None,
            },
        );
        scene
    }

    #[test]
    fn links_modifications_and_detach_keep_the_sound() {
        let scene = scene();
        let line = scene.lines[0].clone();
        let mut take = Take::default();
        link(&mut take, "p", true);
        let linked = resolve(&scene, &line, &take);
        assert_eq!(linked.0, 3.0);
        assert_eq!(linked.1.len(), 1);
        assert_eq!(usage(&scene, "p").lines.len(), 0);
        let private = modify(&scene, &Voice::of_take(&take));
        assert_eq!(private.modified, Some(true));
        assert_eq!(private.pitch, 3.0);
        assert_eq!(private.preset.as_deref(), Some("p"));
        let mut copy = take.clone();
        detach(&scene, &mut copy);
        let detached = resolve(&scene, &line, &copy);
        assert_eq!(detached.0, 3.0);
        assert_eq!(detached.1[0].kind, EffectKind::Robot);
        assert_ne!(detached.1[0].id, "robot");
        assert!(copy.voice_preset_id.is_none());
    }

    #[test]
    fn role_pitch_is_inherited_without_role_effects() {
        let mut scene = scene();
        scene.role_effects.insert(
            "Hero".into(),
            Chain { pitch: -4.0, effects: vec![Effect::new(EffectKind::Cave)], ..Chain::default() },
        );
        let line = scene.lines[0].clone();
        let mut take = Take::default();
        take.inherit_role_effects = false;
        let (pitch, effects) = resolve(&scene, &line, &take);
        assert_eq!(pitch, -4.0);
        assert!(effects.is_empty());
        take.inherit_role_effects = true;
        assert_eq!(resolve(&scene, &line, &take).1.len(), 1);
    }

    #[test]
    fn limits_count_heavy_effects_and_tails() {
        let heavy: Vec<Effect> = (0..5).map(|_| Effect::new(EffectKind::Monster)).collect();
        assert!(!safe(0.0, &heavy));
        let caves: Vec<Effect> = (0..4).map(|_| Effect::new(EffectKind::Cave)).collect();
        assert!(safe(0.0, &caves));
        let mut echo = Effect::new(EffectKind::Echo);
        echo.parameters.delay = Some(0.8);
        echo.parameters.feedback = Some(0.7);
        assert!(!safe(0.0, &[echo]));
    }

    #[test]
    fn presets_belong_to_their_creator_and_the_moderators() {
        let scene = scene();
        let preset = &scene.voice_presets["p"];
        for (actor, moderator, allowed) in [("Ann", false, true), ("Bob", false, false), ("Bob", true, true), ("", false, false), ("", true, false), ("ann", false, false)] {
            for update in [false, true] {
                assert_eq!(can_edit_preset(&scene, preset, actor, moderator, update), allowed, "{actor:?} {moderator} {update}");
            }
        }
        // A role's preset also needs the role: its creator loses it with the claim.
        let own = Preset { role: Some("Hero".into()), ..preset.clone() };
        assert!(!can_edit_preset(&scene, &own, "Ann", false, true));
        assert!(can_edit_preset(&scene, &own, "Bob", true, false));
        // Nobody edits the preset of a role that is gone.
        let orphan = Preset { role: Some("Gone".into()), ..preset.clone() };
        assert!(!can_edit_preset(&scene, &orphan, "Ann", true, true));
    }

    #[test]
    fn a_link_to_a_missing_preset_plays_what_the_take_and_the_role_hold() {
        let mut scene = scene();
        scene.voice_presets.clear();
        let line = scene.lines[0].clone();
        let mut take = Take::default();
        link(&mut take, "p", false);
        take.pitch = 2.0;
        take.pitch_mode = PitchMode::Override;
        // The linked chain is gone; the take's own pitch stays.
        assert_eq!(resolve(&scene, &line, &take), (2.0, Vec::new()));
        let private = modify(&scene, &Voice::of_take(&take));
        assert_eq!((private.modified, private.pitch, private.effects.len()), (Some(true), 2.0, 0));
        let mut copy = take.clone();
        detach(&scene, &mut copy);
        assert_eq!((copy.voice_preset_id.clone(), copy.preset_modified), (None, Some(true)));
        assert_eq!(resolve(&scene, &line, &copy), (2.0, Vec::new()));
        // A private variant needs no preset.
        let echo = Effect { id: "echo".into(), ..Effect::new(EffectKind::Echo) };
        let mut chain = Chain {
            pitch: -1.0,
            effects: vec![echo.clone()],
            voice_preset_id: Some("p".into()),
            use_preset_pitch: true,
            preset_modified: Some(true),
        };
        scene.role_effects.insert("Hero".into(), chain.clone());
        assert_eq!(role_voice(&scene, "Hero"), (-1.0, vec![echo.clone()]));
        detach_role(&scene, &mut chain);
        assert!(chain.voice_preset_id.is_none() && !chain.use_preset_pitch);
        scene.role_effects.insert("Hero".into(), chain);
        assert_eq!(role_voice(&scene, "Hero"), (-1.0, vec![echo]));
    }

    #[test]
    fn a_role_detached_from_its_preset_keeps_the_sound() {
        let mut scene = scene();
        let mut chain = Chain { pitch: -1.0, voice_preset_id: Some("p".into()), use_preset_pitch: true, preset_modified: Some(false), ..Chain::default() };
        scene.role_effects.insert("Hero".into(), chain.clone());
        let linked = role_voice(&scene, "Hero");
        assert_eq!((linked.0, linked.1[0].kind), (3.0, EffectKind::Robot));
        detach_role(&scene, &mut chain);
        scene.role_effects.insert("Hero".into(), chain);
        scene.voice_presets.clear();
        assert_eq!(role_voice(&scene, "Hero"), linked);
    }
}
