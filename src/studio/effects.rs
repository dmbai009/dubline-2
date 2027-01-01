//! The voice effects workspace: role, line and shared-preset chains with their
//! preset library, inheritance, live preview and an unsaved-changes guard.
use super::layout::{bold, semibold};
use super::prompt::{Prompt, PromptAction};
use super::widgets::{CssButton, Kind, range, select, toggle};
use super::*;
use crate::editor::{PresetOp, SceneOp};
use crate::model::PitchMode;
use crate::voice::{self, Voice};
use egui::{Align, CornerRadius, Frame, Layout, Shape, StrokeKind, epaint::CubicBezierShape};

#[derive(Clone, Debug, PartialEq)]
pub(super) enum FxScope {
    Role(String),
    /// The voice of a Free track (by id).
    Track(String),
    Takes(Vec<u64>),
    Preset(String),
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum BulkAction {
    Replace,
    Inherit,
    Detach,
}

/// Follow-up questions of the effects workspace.
#[derive(Clone, Debug, PartialEq)]
pub(super) enum FxPrompt {
    /// Save / do not save / keep editing; then open another scope.
    Close(Option<FxScope>),
    Apply,
    SaveAs,
    UsePreset(String),
    Rename(String),
    Delete(String),
    UpdateSource(String),
}

#[derive(Clone, Debug)]
enum FxDrag {
    Move(String),
    Add(EffectKind),
}

#[derive(Default)]
struct FxPreview {
    serial: u64,
    key: String,
    changed: Option<Instant>,
    mixer: Option<Mixer>,
    length: f64,
    output: Option<Output>,
    from: f64,
    pending: bool,
}

pub(super) struct FxDraft {
    pub scope: FxScope,
    character: String,
    settings: Voice,
    pitch: f32,
    preset_has_pitch: bool,
    icon: String,
    action: BulkAction,
    replace_effects: Vec<Effect>,
    edit_pitch: bool,
    edit_inheritance: bool,
    edit_exceptions: bool,
    edit_preset: bool,
    inherit_mixed: bool,
    pitch_mixed: bool,
    samples: Vec<u64>,
    sample: Option<u64>,
    /// The clips a track's voice is heard on (`samples` index them).
    clips: Vec<String>,
    wet: bool,
    looped: bool,
    baseline: String,
    library: Option<String>,
    status: &'static str,
    /// A preset this draft links to as soon as the library holds it at a newer revision.
    pending_link: Option<(String, u64)>,
    preview: FxPreview,
}

impl FxDraft {
    fn targets(&self) -> &[u64] {
        match &self.scope {
            FxScope::Takes(ids) => ids,
            _ => &[],
        }
    }
    fn takes(&self) -> bool {
        matches!(self.scope, FxScope::Takes(_))
    }
    fn bulk(&self) -> bool {
        self.targets().len() > 1
    }
    fn fingerprint(&self) -> String {
        format!(
            "{:?}|{}|{}|{}|{:?}|{:?}",
            self.settings,
            self.pitch,
            self.preset_has_pitch,
            if self.takes() { "" } else { &self.icon },
            self.action,
            if self.bulk() { (self.edit_pitch, self.edit_inheritance, self.edit_exceptions) } else { (false, false, false) },
        )
    }
    fn dirty(&self) -> bool {
        self.fingerprint() != self.baseline
    }
    /// The settings with the editor's scalar pitch.
    fn entry(&self) -> Voice {
        let mut entry = self.settings.clone();
        entry.pitch = self.pitch;
        entry
    }
}

impl FxDraft {
    /// Links the draft to a library preset (`DublineVoiceEditor.usePreset`). Fails with the
    /// key of the reason when a target would exceed the effect limits.
    fn use_preset(&mut self, scene: &Scene, id: &str) -> Result<(), &'static str> {
        let Some(preset) = scene.voice_presets.get(id).cloned().filter(|preset| preset.role.is_none()) else {
            return Ok(());
        };
        if !self.takes() {
            return Ok(());
        }
        for line in scene.lines.iter().filter(|line| self.targets().contains(&line.id)) {
            let mut take = line.take.clone();
            if !self.bulk() || self.edit_inheritance {
                take.inherit_role_effects = self.settings.inherit;
            }
            if !self.bulk() || self.edit_exceptions {
                take.excluded_role_effect_ids = self.settings.excluded.clone();
            }
            voice::link(&mut take, id, true);
            let (pitch, effects) = voice::resolve(scene, line, &take);
            if !voice::safe(pitch, &effects) {
                self.status = "fx.limit";
                return Err("fx.limit");
            }
        }
        self.settings.effects.clear();
        self.settings.preset = Some(id.into());
        self.settings.use_preset_pitch = true;
        self.settings.modified = Some(false);
        self.pitch = 0.0;
        self.settings.pitch_mode = PitchMode::Override;
        self.edit_pitch = true;
        self.icon = preset.icon.unwrap_or_else(|| "voice".into());
        self.edit_preset = true;
        self.action = BulkAction::Replace;
        self.library = Some(id.into());
        self.status = "preset.draftApplied";
        Ok(())
    }

    /// Makes the voice its own copy instead of a link to a preset.
    fn detach(&mut self, scene: &Scene) {
        if self.bulk() {
            self.action = BulkAction::Detach;
        } else if self.takes() {
            let mut take = Take::default();
            self.entry().write_take(&mut take);
            voice::detach(scene, &mut take);
            self.settings = Voice::of_take(&take);
            self.pitch = take.pitch;
        } else {
            let (pitch, effects) = match &self.scope {
                FxScope::Track(id) => crate::free::track(scene, id).map(|track| crate::free::track_voice(scene, track)).unwrap_or_default(),
                _ => voice::role_voice(scene, &self.character),
            };
            self.settings.effects = effects;
            self.pitch = pitch;
            self.settings.preset = None;
            self.settings.use_preset_pitch = false;
            self.settings.modified = Some(true);
        }
        self.edit_preset = true;
    }

    /// The test line and scene the preview renders for a sample.
    fn preview_scene(&self, scene: &Scene, sample: &Line) -> (Line, Scene) {
        let mut scene = scene.clone();
        let mut test = sample.clone();
        match &self.scope {
            FxScope::Preset(id) => {
                if let Some(preset) = scene.voice_presets.get_mut(id) {
                    preset.effects = self.settings.effects.clone();
                    preset.pitch = self.preset_has_pitch.then_some(self.pitch);
                }
                if !voice::usage(&scene, id).lines.contains(&test.id) {
                    voice::link(&mut test.take, id, true);
                }
            }
            FxScope::Role(_) | FxScope::Track(_) => {
                let entry = self.entry();
                // A track's voice shows as a role of its name in the signal flow.
                let role = match &self.scope {
                    FxScope::Role(role) => role,
                    _ => &self.character,
                };
                scene.role_effects.insert(
                    role.clone(),
                    Chain {
                        pitch: self.pitch,
                        effects: entry.effects,
                        voice_preset_id: entry.preset,
                        use_preset_pitch: entry.use_preset_pitch,
                        preset_modified: entry.modified,
                    },
                );
            }
            FxScope::Takes(_) => {
                test.take = self.planned_take(&scene, sample, false);
            }
        }
        if !self.wet {
            test.take.effects = Some(Vec::new());
            test.take.voice_preset_id = None;
            test.take.preset_modified = Some(true);
            test.take.inherit_role_effects = false;
            test.take.pitch = 0.0;
            test.take.pitch_mode = PitchMode::Override;
        }
        (test, scene)
    }

    /// The take a line receives when the draft is saved (`voiceChains.plan`).
    fn planned_take(&self, scene: &Scene, line: &Line, fresh_ids: bool) -> Take {
        let mut take = line.take.clone();
        let previous = Voice::of_take(&take);
        let mut settings = previous.clone();
        let mut incoming = self.settings.clone();
        if fresh_ids && self.bulk() {
            for item in &mut incoming.effects {
                item.id = voice::new_id();
            }
        }
        match self.action {
            BulkAction::Replace => {
                settings = incoming;
                if self.bulk() {
                    if !self.edit_pitch {
                        settings.pitch_mode = previous.pitch_mode;
                    }
                    if !self.edit_inheritance {
                        settings.inherit = previous.inherit;
                    }
                    if !self.edit_exceptions {
                        settings.excluded = previous.excluded.clone();
                    }
                    if !self.edit_preset {
                        settings.preset = previous.preset.clone();
                        settings.use_preset_pitch = previous.use_preset_pitch;
                        settings.modified = previous.modified;
                    }
                }
                settings.pitch = if !self.bulk() || self.edit_pitch { self.pitch } else { previous.pitch };
            }
            BulkAction::Inherit => settings.inherit = self.settings.inherit,
            BulkAction::Detach => {
                voice::detach(scene, &mut take);
                return take;
            }
        }
        settings.write_take(&mut take);
        take
    }
}

fn signed(value: f32) -> String {
    if value > 0.0 { format!("+{value}") } else { format!("{value}") }
}

fn kind_key(kind: EffectKind) -> &'static str {
    match kind {
        EffectKind::Pitch => "pitch",
        EffectKind::Robot => "robot",
        EffectKind::Radio => "radio",
        EffectKind::Telephone => "telephone",
        EffectKind::Monster => "monster",
        EffectKind::Thoughts => "thoughts",
        EffectKind::Cave => "cave",
        EffectKind::BehindDoor => "behindDoor",
        EffectKind::Megaphone => "megaphone",
        EffectKind::Echo => "echo",
        EffectKind::Equalizer => "equalizer",
    }
}

pub(super) fn effect_name(lang: Locale, kind: EffectKind) -> &'static str {
    lang.tr(&format!("fx.name.{}", kind_key(kind)))
}

fn chain_text(lang: Locale, effects: &[Effect]) -> String {
    if effects.is_empty() {
        return lang.tr("effect.none").into();
    }
    effects
        .iter()
        .map(|item| {
            let value = if item.kind == EffectKind::Pitch {
                signed(item.parameters.semitones.unwrap_or(0.0))
            } else {
                format!("{}%", (item.amount * 100.0).round())
            };
            let off = if item.enabled { String::new() } else { format!(" ({})", lang.tr("fx.disabled")) };
            format!("{} {value}{off}", effect_name(lang, item.kind))
        })
        .collect::<Vec<_>>()
        .join(" → ")
}

/// The stroke icons of the original effect palette (24×24 view box).
fn icon_path(kind: EffectKind) -> &'static str {
    match kind {
        EffectKind::Equalizer => "M4 5v14m4-14v14m4-14v14m4-14v14m4-14v14M2 9h4m0 6h4m0-8h4m0 5h4m0-3h4",
        EffectKind::Pitch => "M5 17V7m7 14V3m7 14V7M2 10h6m1 5h6m1-5h6",
        EffectKind::Robot => "R5 7 14 13 3M12 3v4M8 12h1m6 0h1M9 16h6",
        EffectKind::Radio => "R3 7 18 14 3M5 7 18 3M7 12h10M7 16h3m4 0h3",
        EffectKind::Telephone => "M7 3 3 6c0 8 7 15 15 15l3-4-5-3-2 3c-3-1-6-4-7-7l3-2z",
        EffectKind::Monster => "M5 8 3 3l6 3h6l6-3-2 5v10l-7 4-7-4zM8 12h1m6 0h1M8 17l2-2 2 2 2-2 2 2",
        EffectKind::Thoughts => "M6 17c-7-7 3-16 8-10 7-3 11 9 3 10H6zO6 21 1",
        EffectKind::Cave => "M2 21 7 5l5-3 5 4 5 15H2zM8 21v-7l4-5 4 5v7",
        EffectKind::BehindDoor => "M5 21V4l13-2v19M3 21h18M14 12h1",
        EffectKind::Megaphone => "M4 9 19 4v16L4 15V9zM7 16l2 5h3l-2-4M2 10v4",
        EffectKind::Echo => "M4 9v6m4-9v12m4-15v18m4-15v12m4-9v6",
    }
}

/// Paints a small path language: SVG M/L/H/V/C/Z (absolute and relative),
/// plus `R x y w h r` rounded rectangles and `O cx cy r` circles.
pub(super) fn paint_icon(painter: &egui::Painter, rect: Rect, kind: EffectKind, color: Color32) {
    let scale = rect.width().min(rect.height()) / 24.0;
    let origin = rect.center() - Vec2::splat(12.0 * scale);
    let at = |x: f32, y: f32| origin + Vec2::new(x, y) * scale;
    let stroke = Stroke::new((1.6 * scale).max(1.0), color);
    let source = icon_path(kind);
    let mut tokens: Vec<String> = Vec::new();
    let mut number = String::new();
    for ch in source.chars() {
        if ch.is_ascii_alphabetic() {
            if !number.is_empty() {
                tokens.push(std::mem::take(&mut number));
            }
            tokens.push(ch.to_string());
        } else if ch == '-' {
            if !number.is_empty() {
                tokens.push(std::mem::take(&mut number));
            }
            number.push(ch);
        } else if ch == ' ' || ch == ',' {
            if !number.is_empty() {
                tokens.push(std::mem::take(&mut number));
            }
        } else if ch == '.' && number.contains('.') {
            tokens.push(std::mem::take(&mut number));
            number.push(ch);
        } else {
            number.push(ch);
        }
    }
    if !number.is_empty() {
        tokens.push(number);
    }
    let mut index = 0;
    let mut command = 'M';
    let (mut x, mut y) = (0.0f32, 0.0f32);
    let (mut start_x, mut start_y) = (0.0f32, 0.0f32);
    let mut path: Vec<Pos2> = Vec::new();
    let flush = |path: &mut Vec<Pos2>, closed: bool| {
        if path.len() > 1 {
            let points = std::mem::take(path);
            if closed {
                painter.add(Shape::closed_line(points, stroke));
            } else {
                painter.add(Shape::line(points, stroke));
            }
        } else {
            path.clear();
        }
    };
    let next = |index: &mut usize| -> f32 {
        let value = tokens.get(*index).and_then(|token| token.parse().ok()).unwrap_or(0.0);
        *index += 1;
        value
    };
    while index < tokens.len() {
        if let Some(letter) = tokens[index].chars().next().filter(char::is_ascii_alphabetic) {
            command = letter;
            index += 1;
            if command == 'z' || command == 'Z' {
                flush(&mut path, true);
                x = start_x;
                y = start_y;
                continue;
            }
        }
        match command {
            'M' | 'm' => {
                flush(&mut path, false);
                let (dx, dy) = (next(&mut index), next(&mut index));
                if command == 'm' { x += dx; y += dy; } else { x = dx; y = dy; }
                start_x = x;
                start_y = y;
                path.push(at(x, y));
                command = if command == 'm' { 'l' } else { 'L' };
            }
            'L' | 'l' => {
                let (dx, dy) = (next(&mut index), next(&mut index));
                if command == 'l' { x += dx; y += dy; } else { x = dx; y = dy; }
                path.push(at(x, y));
            }
            'H' | 'h' => {
                let value = next(&mut index);
                x = if command == 'h' { x + value } else { value };
                path.push(at(x, y));
            }
            'V' | 'v' => {
                let value = next(&mut index);
                y = if command == 'v' { y + value } else { value };
                path.push(at(x, y));
            }
            'C' | 'c' => {
                let values: Vec<f32> = (0..6).map(|_| next(&mut index)).collect();
                let (bx, by) = if command == 'c' { (x, y) } else { (0.0, 0.0) };
                let points = [
                    at(x, y),
                    at(bx + values[0], by + values[1]),
                    at(bx + values[2], by + values[3]),
                    at(bx + values[4], by + values[5]),
                ];
                x = bx + values[4];
                y = by + values[5];
                let curve = CubicBezierShape::from_points_stroke(points, false, Color32::TRANSPARENT, stroke);
                path.extend(curve.flatten(Some(0.2)).into_iter().skip(1));
            }
            'R' => {
                flush(&mut path, false);
                let values: Vec<f32> = (0..5).map(|_| next(&mut index)).collect();
                let rect = Rect::from_min_size(at(values[0], values[1]), Vec2::new(values[2], values[3]) * scale);
                painter.rect_stroke(rect, CornerRadius::same((values[4] * scale) as u8), stroke, StrokeKind::Middle);
            }
            'O' => {
                flush(&mut path, false);
                let values: Vec<f32> = (0..3).map(|_| next(&mut index)).collect();
                painter.circle_stroke(at(values[0], values[1]), values[2] * scale, stroke);
            }
            _ => index += 1,
        }
    }
    flush(&mut path, false);
}

/// The chain the editor shows, with a scalar pitch as its first stage when it applies.
fn display(scene: &Scene, draft: &FxDraft) -> Vec<Effect> {
    let mut entry = draft.entry();
    if matches!(draft.scope, FxScope::Preset(_)) && !draft.preset_has_pitch {
        entry.pitch = 0.0;
    }
    if draft.bulk() && !draft.edit_pitch && draft.pitch_mixed {
        return voice::own_effects(scene, &entry);
    }
    let include = !draft.takes()
        || entry.pitch_mode == PitchMode::Override
        || entry.use_preset_pitch && voice::preset(scene, &entry).and_then(|preset| preset.pitch).is_some();
    voice::editor_effects(scene, &entry, include)
}

/// Turns the draft into its own editable chain before a change; `materialize`
/// also moves a scalar pitch into the chain as a pitch stage.
fn ensure_own(scene: &Scene, draft: &mut FxDraft, materialize: bool) {
    draft.status = "";
    let preset_scope = matches!(draft.scope, FxScope::Preset(_));
    let own = if preset_scope { draft.settings.effects.clone() } else { voice::own_effects(scene, &draft.entry()) };
    let effects = if materialize { display(scene, draft) } else { own.clone() };
    let legacy = materialize && effects.len() > own.len();
    if preset_scope {
        draft.settings.effects = effects;
        if legacy {
            draft.pitch = 0.0;
            draft.preset_has_pitch = false;
        }
        return;
    }
    let entry = voice::modify(scene, &draft.entry());
    draft.pitch = entry.pitch;
    draft.settings = entry;
    draft.settings.effects = effects;
    if legacy {
        draft.pitch = 0.0;
        draft.edit_pitch = true;
        if draft.takes() {
            draft.settings.pitch_mode = PitchMode::Override;
        }
    }
    draft.edit_preset = true;
}

/// What the library sees as this draft: its own chain and resolved pitch.
fn draft_chain(scene: &Scene, draft: &FxDraft) -> (Vec<Effect>, Option<f32>) {
    let entry = draft.entry();
    let effects = if matches!(draft.scope, FxScope::Preset(_)) { draft.settings.effects.clone() } else { voice::own_effects(scene, &entry) };
    let linked = voice::preset(scene, &entry).and_then(|preset| preset.pitch);
    let pitch = if entry.modified != Some(true) && entry.use_preset_pitch && linked.is_some() {
        linked
    } else if matches!(draft.scope, FxScope::Preset(_)) && !draft.preset_has_pitch {
        None
    } else if !draft.takes() || entry.pitch_mode == PitchMode::Override {
        Some(draft.pitch)
    } else {
        Some(voice::role_voice(scene, &draft.character).0)
    };
    (effects, pitch)
}

enum CardAction {
    Enabled(String, bool),
    Amount(String, f32),
    Semitones(String, f32),
    Gain(String, usize, f32),
    Delay(String, f32),
    Feedback(String, f32),
    Move(usize, usize),
    Delete(usize),
    Insert(EffectKind, usize),
}

impl Studio {
    /// Who may change the voice of a line (`DublineTakeMix.canEdit`).
    pub(super) fn can_edit_voice(&self, line: &Line) -> bool {
        crate::permissions::can_edit_voice(&self.scene, line, &self.prefs.name, self.can_moderate())
    }

    fn fx_actor(&self) -> String {
        if self.local() { "Dubline".into() } else { self.prefs.name.clone() }
    }

    fn fx_moderator(&self) -> bool {
        // Working alone or hosting counts as moderating.
        self.can_moderate()
    }

    pub(super) fn open_effects(&mut self, scope: FxScope) {
        let lang = self.prefs.locale;
        if self.recording.is_some() || self.prompt.is_some() {
            self.overlays.toast(lang.tr("fx.busy"));
            return;
        }
        let (actor, moderator) = (self.fx_actor(), self.fx_moderator());
        let scope = match scope {
            FxScope::Preset(id) => match self.scene.voice_presets.get(&id) {
                Some(preset) if preset.role.is_some() => FxScope::Role(preset.role.clone().unwrap_or_default()),
                Some(preset) if voice::can_edit_preset(&self.scene, preset, &actor, moderator, true) => FxScope::Preset(id),
                _ => {
                    self.overlays.toast(lang.tr("preset.owner"));
                    return;
                }
            },
            FxScope::Role(role) => {
                if !self.local() && !voice::can_edit_role(&self.scene, &role, &actor, moderator) {
                    self.overlays.toast(lang.tr("fx.owner"));
                    return;
                }
                FxScope::Role(role)
            }
            FxScope::Track(id) => {
                let allowed = crate::free::track(&self.scene, &id)
                    .is_some_and(|track| track.deleted.is_none() && crate::free::can_edit_track(track, &self.prefs.name, moderator));
                if !allowed {
                    self.overlays.toast(lang.tr("fx.owner"));
                    return;
                }
                FxScope::Track(id)
            }
            FxScope::Takes(ids) => {
                let ids: Vec<u64> = ids
                    .into_iter()
                    .filter(|id| self.scene.lines.iter().any(|line| line.id == *id && self.can_edit_voice(line)))
                    .collect();
                if ids.is_empty() {
                    self.overlays.toast(lang.tr("fx.owner"));
                    return;
                }
                FxScope::Takes(ids)
            }
        };
        let scene = &self.scene;
        let audible = |line: &&Line| line.take.asset.is_some() && self.can_hear(line, &line.take);
        let mut clips = Vec::new();
        let (character, settings, pitch, preset_has_pitch, icon, samples) = match &scope {
            FxScope::Track(id) => {
                let Some(track) = crate::free::track(scene, id) else { return };
                let entry = voice::editable(scene, &Voice::of_role(&track.voice));
                let me = &self.prefs.name;
                clips = crate::free::clips_on(scene, id).filter(|clip| crate::free::can_hear(scene, clip, me, self.local())).map(|clip| clip.id.clone()).collect();
                let samples = (0..clips.len() as u64).collect();
                let icon = voice::preset(scene, &entry).and_then(|preset| preset.icon.clone());
                (track.name.clone(), entry.clone(), entry.pitch, false, icon, samples)
            }
            FxScope::Preset(id) => {
                let preset = &scene.voice_presets[id];
                let used = voice::usage(scene, id).lines;
                let mut samples: Vec<u64> = scene.lines.iter().filter(audible).filter(|line| used.contains(&line.id)).map(|line| line.id).collect();
                if samples.is_empty() {
                    samples = scene.lines.iter().filter(audible).map(|line| line.id).collect();
                }
                let settings = Voice {
                    effects: preset.effects.clone(),
                    pitch: preset.pitch.unwrap_or(0.0),
                    pitch_mode: PitchMode::Override,
                    inherit: false,
                    excluded: Vec::new(),
                    preset: None,
                    use_preset_pitch: false,
                    modified: Some(true),
                };
                let character = samples
                    .first()
                    .and_then(|id| scene.lines.iter().find(|line| line.id == *id))
                    .map(|line| line.character.clone())
                    .unwrap_or_default();
                (character, settings, preset.pitch.unwrap_or(0.0), preset.pitch.is_some(), preset.icon.clone(), samples)
            }
            FxScope::Role(role) => {
                let entry = voice::editable(scene, &Voice::of_role(&voice::role(scene, role)));
                let samples = scene.lines.iter().filter(|line| line.character == *role).filter(audible).map(|line| line.id).collect();
                let icon = voice::preset(scene, &entry).and_then(|preset| preset.icon.clone());
                (role.clone(), entry.clone(), entry.pitch, false, icon, samples)
            }
            FxScope::Takes(ids) => {
                let Some(first) = ids.first().and_then(|id| scene.lines.iter().find(|line| line.id == *id)) else { return };
                let mut own = voice::editable(scene, &Voice::of_take(&first.take));
                let (_, inherited) = voice::role_voice(scene, &first.character);
                own.excluded.retain(|id| inherited.iter().any(|item| &item.id == id));
                let samples = scene.lines.iter().filter(|line| ids.contains(&line.id)).filter(audible).map(|line| line.id).collect();
                let icon = voice::preset(scene, &own).and_then(|preset| preset.icon.clone());
                (first.character.clone(), own.clone(), own.pitch, false, icon, samples)
            }
        };
        let lines: Vec<&Line> = scope_lines(scene, &scope);
        let inherit_mixed = lines.iter().any(|line| line.take.inherit_role_effects != settings.inherit);
        let pitch_mixed = lines.windows(2).any(|pair| pair[0].take.pitch != pair[1].take.pitch || pair[0].take.pitch_mode != pair[1].take.pitch_mode);
        let sample = match &scope {
            FxScope::Takes(ids) => samples.iter().copied().find(|id| *id == ids[0]).or(samples.first().copied()),
            _ => samples.first().copied(),
        };
        let library = settings.preset.clone().filter(|id| scene.voice_presets.get(id).is_some_and(|preset| preset.role.is_none()));
        let mut draft = FxDraft {
            scope,
            character,
            replace_effects: settings.effects.clone(),
            settings,
            pitch,
            preset_has_pitch,
            icon: icon.unwrap_or_else(|| "voice".into()),
            action: BulkAction::Replace,
            edit_pitch: false,
            edit_inheritance: false,
            edit_exceptions: false,
            edit_preset: false,
            inherit_mixed,
            pitch_mixed,
            samples,
            sample,
            clips,
            wet: true,
            looped: false,
            baseline: String::new(),
            library,
            status: "",
            pending_link: None,
            preview: FxPreview::default(),
        };
        draft.baseline = draft.fingerprint();
        self.stop();
        self.effect_draft = Some(draft);
        self.window = Window::Effects;
    }

    /// Opens the effects of the selected recorded lines (`fx.configureBulk`).
    pub(super) fn open_bulk_effects(&mut self) {
        let ids: Vec<u64> = self
            .scene
            .lines
            .iter()
            .filter(|line| self.selected.contains(&line.id) && line.take.asset.is_some() && self.can_edit_voice(line))
            .map(|line| line.id)
            .collect();
        if !ids.is_empty() {
            self.open_effects(FxScope::Takes(ids));
        }
    }

    /// Closes the workspace, asking first about unsaved changes.
    fn fx_request_close(&mut self, then: Option<FxScope>) {
        let dirty = self.effect_draft.as_ref().is_some_and(FxDraft::dirty);
        if dirty {
            let lang = self.prefs.locale;
            let mut prompt = Prompt::confirm(lang.tr("fx.unsaved").into(), PromptAction::Fx(FxPrompt::Close(then)));
            prompt.confirm_key = "fx.saveDraft";
            prompt.third = Some("fx.discardDraft");
            prompt.cancel_key = "fx.continueDraft";
            self.ask(prompt);
        } else {
            self.fx_close(then);
        }
    }

    pub(super) fn fx_close(&mut self, then: Option<FxScope>) {
        self.effect_draft = None;
        if self.window == Window::Effects {
            self.window = Window::None;
        }
        if let Some(scope) = then {
            self.open_effects(scope);
        }
    }

    /// Prompt answers: `choice` 1 confirms, 2 is the third button.
    pub(super) fn fx_prompt(&mut self, action: FxPrompt, choice: u8, text: String) {
        let lang = self.prefs.locale;
        match action {
            FxPrompt::Close(then) => match choice {
                1 => {
                    if self.fx_apply(true) {
                        self.fx_close(then);
                    }
                }
                2 => self.fx_close(then),
                _ => {}
            },
            FxPrompt::Apply if choice == 1 => {
                if self.fx_apply(true) {
                    self.fx_close(None);
                }
            }
            FxPrompt::SaveAs if choice == 1 => {
                let name = text.trim().to_owned();
                if editor::track_order(&self.scene).contains(&name) {
                    self.overlays.toast(lang.tr("preset.roleName"));
                    return;
                }
                let Some(draft) = self.effect_draft.as_ref() else { return };
                let (effects, pitch) = draft_chain(&self.scene, draft);
                let id = voice::new_id();
                let link = !matches!(draft.scope, FxScope::Preset(_));
                let icon = Some(draft.icon.clone());
                let created_by = self.fx_actor();
                self.fx_library(PresetOp::Create { id: id.clone(), name, icon, effects, pitch, created_by });
                if let Some(draft) = self.effect_draft.as_mut() {
                    draft.library = Some(id.clone());
                    if link {
                        draft.pending_link = Some((id, 0));
                    }
                }
            }
            FxPrompt::UsePreset(id) if choice == 1 => self.fx_use_preset(&id),
            FxPrompt::Rename(id) if choice == 1 => {
                let name = text.trim().to_owned();
                if editor::track_order(&self.scene).contains(&name) {
                    self.overlays.toast(lang.tr("preset.roleName"));
                    return;
                }
                self.fx_library(PresetOp::Rename { id, name });
            }
            FxPrompt::Delete(id) if choice == 1 => {
                // The linked draft keeps its sound as a private copy, like the lines.
                if self.effect_draft.as_ref().is_some_and(|draft| draft.settings.preset.as_deref() == Some(id.as_str())) {
                    let clean = self.effect_draft.as_ref().is_some_and(|draft| !draft.dirty());
                    self.fx_detach();
                    if clean && let Some(draft) = self.effect_draft.as_mut() {
                        draft.baseline = draft.fingerprint();
                    }
                }
                let editing = self.effect_draft.as_ref().is_some_and(|draft| draft.scope == FxScope::Preset(id.clone()));
                self.fx_library(PresetOp::Delete { id: id.clone() });
                if let Some(draft) = self.effect_draft.as_mut()
                    && draft.library.as_deref() == Some(id.as_str())
                {
                    draft.library = None;
                }
                if editing {
                    self.fx_close(None);
                }
            }
            FxPrompt::UpdateSource(id) if choice == 1 => {
                let Some(draft) = self.effect_draft.as_ref() else { return };
                let (effects, pitch) = draft_chain(&self.scene, draft);
                let revision = self.scene.voice_presets.get(&id).map_or(0, |preset| preset.revision);
                let icon = Some(draft.icon.clone());
                self.fx_library(PresetOp::Update { id: id.clone(), icon, effects, pitch });
                if let Some(draft) = self.effect_draft.as_mut() {
                    draft.pending_link = Some((id, revision));
                }
            }
            _ => {}
        }
    }

    fn fx_library(&mut self, op: PresetOp) {
        let deleting = matches!(op, PresetOp::Delete { .. });
        if !self.fx_commit(SceneOp::Preset(op)) {
            return;
        }
        if self.local() && !deleting {
            self.overlays.toast(self.prefs.locale.tr("preset.saved"));
        }
    }

    /// Links the draft to a library preset (`DublineVoiceEditor.usePreset`).
    fn fx_use_preset(&mut self, id: &str) {
        let Some(draft) = self.effect_draft.as_mut() else { return };
        if let Err(key) = draft.use_preset(&self.scene, id) {
            self.overlays.toast(self.prefs.locale.tr(key));
        }
    }

    fn fx_detach(&mut self) {
        if let Some(draft) = self.effect_draft.as_mut() {
            draft.detach(&self.scene);
        }
    }

    /// Saves the draft. Returns whether it was saved; `confirmed` skips the confirmation.
    fn fx_apply(&mut self, confirmed: bool) -> bool {
        let lang = self.prefs.locale;
        let Some(draft) = self.effect_draft.as_ref() else { return false };
        match &draft.scope {
            FxScope::Track(id) => {
                let entry = draft.entry();
                let chain = Chain {
                    pitch: draft.pitch,
                    effects: entry.effects.clone(),
                    voice_preset_id: entry.preset.clone(),
                    use_preset_pitch: entry.use_preset_pitch,
                    preset_modified: entry.modified,
                };
                let mut scene = self.scene.clone();
                let Some(track) = scene.tracks.iter_mut().find(|track| track.id == *id) else {
                    self.fx_status("fx.invalid");
                    return false;
                };
                track.voice = chain.clone();
                let track = track.clone();
                let (pitch, effects) = crate::free::track_voice(&scene, &track);
                if !voice::safe(pitch, &effects) {
                    self.fx_status("fx.limit");
                    return false;
                }
                self.free_edit(crate::free::FreeOp::TrackVoice { track: id.clone(), voice: chain })
            }
            FxScope::Role(role) => {
                let entry = draft.entry();
                let effects = voice::own_effects(&self.scene, &entry);
                let pitch = voice::own_pitch(&self.scene, &entry);
                if !voice::safe(pitch, &effects) {
                    self.fx_status("fx.limit");
                    return false;
                }
                let op = SceneOp::RoleVoice { role: role.clone(), effects, pitch, icon: None };
                self.fx_commit(op)
            }
            FxScope::Preset(id) => {
                let Some(preset) = self.scene.voice_presets.get(id) else {
                    self.fx_status("preset.missing");
                    return false;
                };
                if !confirmed {
                    let used = voice::usage(&self.scene, id).lines.len();
                    let title = lang.tf("live.updateUsed", &[("name", &preset.name), ("n", &used)]);
                    self.ask(Prompt::confirm(title, PromptAction::Fx(FxPrompt::Apply)));
                    return false;
                }
                let op = PresetOp::Update {
                    id: id.clone(),
                    icon: Some(draft.icon.clone()),
                    effects: draft.settings.effects.clone(),
                    pitch: draft.preset_has_pitch.then_some(draft.pitch),
                };
                self.fx_commit(SceneOp::Preset(op))
            }
            FxScope::Takes(ids) => {
                if draft.bulk() && !confirmed {
                    let title = lang.tf("fx.confirm", &[("n", &ids.len())]);
                    self.ask(Prompt::confirm(title, PromptAction::Fx(FxPrompt::Apply)));
                    return false;
                }
                if !self.scene.lines.iter().any(|line| ids.contains(&line.id)) {
                    self.fx_status("editor.failure.missing");
                    return false;
                }
                let mut scene = self.scene.clone();
                let mut changes = Vec::new();
                for line in self.scene.lines.iter().filter(|line| ids.contains(&line.id)) {
                    if !self.can_edit_voice(line) {
                        self.fx_status("fx.owner");
                        return false;
                    }
                    let mut next = line.clone();
                    next.take = draft.planned_take(&self.scene, line, true);
                    if next != *line {
                        if let Some(row) = scene.lines.iter_mut().find(|row| row.id == line.id) {
                            *row = next.clone();
                        }
                        changes.push((line.clone(), next));
                    }
                }
                // Too many effects or too much pitch is what usually refuses a voice.
                let over = changes.iter().any(|(_, line)| {
                    let (pitch, chain) = voice::resolve(&scene, line, &line.take);
                    !voice::safe(pitch, &chain) || line.take.effects.as_ref().is_some_and(|effects| effects.len() > model::MAX_STORED_EFFECTS)
                });
                if over || scene.validate().is_err() {
                    self.fx_status(if over { "fx.limit" } else { "fx.invalid" });
                    return false;
                }
                for (_, line) in &changes {
                    if self.draft.as_ref().is_some_and(|draft| draft.id == line.id) {
                        self.draft = Some(line.clone());
                        self.draft_base = Some(line.clone());
                    }
                }
                if !changes.is_empty() {
                    // One edit (and one undo step) for the whole selection, all or nothing.
                    let edit = match <[_; 1]>::try_from(changes) {
                        Ok([(expected, line)]) => Edit::UpdateLine { expected, line },
                        Err(changes) => Edit::UpdateLines(changes),
                    };
                    if let Err(error) = self.apply_edit(edit) {
                        self.failure(error);
                        return false;
                    }
                }
                true
            }
        }
    }

    /// Applies a voice change; false when it was refused.
    fn fx_commit(&mut self, op: SceneOp) -> bool {
        match self.apply_edit(Edit::Scene(op)) {
            Ok(()) => {
                self.refresh_draft();
                true
            }
            Err(error) => {
                self.failure(error);
                false
            }
        }
    }

    fn fx_status(&mut self, key: &'static str) {
        if let Some(draft) = self.effect_draft.as_mut() {
            draft.status = key;
        }
        self.overlays.toast(self.prefs.locale.tr(key));
    }

    /// Receives a rendered preview.
    pub(super) fn fx_preview_ready(&mut self, serial: u64, result: Result<Mixer>) {
        let (output, volume) = (self.prefs.output.clone(), if self.muted { 0.0 } else { self.prefs.monitor_volume });
        let Some(draft) = self.effect_draft.as_mut().filter(|draft| draft.preview.serial == serial) else {
            return;
        };
        let preview = &mut draft.preview;
        preview.pending = false;
        match result {
            Ok(mixer) => {
                let playing = preview.output.as_ref().map(|output| preview.from + output.elapsed().as_secs_f64());
                preview.length = mixer.length();
                preview.mixer = Some(mixer);
                draft.status = "fx.ready";
                if let Some(at) = playing {
                    let from = if at < preview.length { at } else { 0.0 };
                    preview.output = None;
                    if let Some(mixer) = preview.mixer.clone()
                        && let Ok(started) = Output::start(mixer, from, preview.length, &output)
                    {
                        started.set_volume(volume);
                        preview.from = from;
                        preview.output = Some(started);
                    }
                }
            }
            Err(_) => {
                preview.mixer = None;
                preview.output = None;
                draft.status = "fx.processingError";
            }
        }
    }

    /// Schedules a preview render 100 ms after the sound last changed.
    fn fx_preview_tick(&mut self, ctx: &Context) {
        let Some(draft) = self.effect_draft.as_ref() else { return };
        let cache = self.mix_cache.clone();
        let store = self.store.clone();
        type Render = Box<dyn FnOnce() -> Result<Mixer> + Send>;
        let (key, safe, asset, render): (String, bool, Option<String>, Render) = if let FxScope::Track(id) = &draft.scope {
            // A track's voice plays on one of its clips, with the draft as the track's voice.
            let Some(clip) = draft.sample.and_then(|index| draft.clips.get(index as usize)).and_then(|clip| crate::free::clip(&self.scene, clip)).cloned() else {
                return;
            };
            let mut scene = self.scene.clone();
            let entry = draft.entry();
            let chain = if draft.wet {
                Chain { pitch: draft.pitch, effects: entry.effects, voice_preset_id: entry.preset, use_preset_pitch: entry.use_preset_pitch, preset_modified: entry.modified }
            } else {
                Chain::default()
            };
            let Some(track) = scene.tracks.iter_mut().find(|track| track.id == *id) else { return };
            track.voice = chain;
            let track = track.clone();
            let resolved = crate::free::track_voice(&scene, &track);
            let key = format!("{}|{}|{:?}|{:?}", clip.id, clip.asset, resolved, draft.wet);
            let safe = !draft.wet || voice::safe(resolved.0, &resolved.1);
            (key, safe, Some(clip.asset.clone()), Box::new(move || Mixer::clip_cached(&scene, &store, &clip, &cache)))
        } else {
            let Some(sample) = draft.sample.and_then(|id| self.scene.lines.iter().find(|line| line.id == id)).cloned() else {
                return;
            };
            let (test, scene) = draft.preview_scene(&self.scene, &sample);
            let resolved = voice::resolve(&scene, &test, &test.take);
            let key = format!("{}|{:?}|{:?}|{:?}", test.id, test.take.asset, resolved, draft.wet);
            let safe = !draft.wet || voice::safe(resolved.0, &resolved.1);
            (key, safe, test.take.asset.clone(), Box::new(move || Mixer::take_cached(&scene, &store, &test, &test.take, &cache)))
        };
        let (output, volume) = (self.prefs.output.clone(), if self.muted { 0.0 } else { self.prefs.monitor_volume });
        let Some(draft) = self.effect_draft.as_mut() else { return };
        let preview = &mut draft.preview;
        if let Some(playing) = &preview.output
            && playing.done()
        {
            preview.output = None;
            if draft.looped
                && let Some(mixer) = preview.mixer.clone()
                && let Ok(started) = Output::start(mixer, 0.0, preview.length, &output)
            {
                started.set_volume(volume);
                preview.from = 0.0;
                preview.output = Some(started);
            }
        }
        if preview.output.is_some() || preview.pending {
            ctx.request_repaint_after(Duration::from_millis(60));
        }
        if key == preview.key {
            return;
        }
        if let (Some(guest), Some(asset)) = (self.session.guest(), asset)
            && guest.needs_media(&self.store, &asset)
        {
            if draft.status != "media.transfer.pendingFile" {
                *preview = FxPreview { serial: preview.serial + 1, ..FxPreview::default() };
                draft.status = "media.transfer.pendingFile";
            }
            return;
        }
        if !safe {
            preview.key = key;
            preview.mixer = None;
            preview.output = None;
            draft.status = "fx.limit";
            return;
        }
        let changed = *preview.changed.get_or_insert_with(Instant::now);
        if changed.elapsed() < Duration::from_millis(100) {
            ctx.request_repaint_after(Duration::from_millis(100));
            return;
        }
        preview.changed = None;
        preview.key = key;
        preview.serial += 1;
        preview.pending = true;
        draft.status = "fx.processing";
        let serial = preview.serial;
        self.job_or(move || Event::FxPreview(serial, render()), move |error| Event::FxPreview(serial, Err(error)));
    }

    fn fx_toggle_play(&mut self) {
        let (output, volume) = (self.prefs.output.clone(), if self.muted { 0.0 } else { self.prefs.monitor_volume });
        self.stop();
        let Some(draft) = self.effect_draft.as_mut() else { return };
        let preview = &mut draft.preview;
        if preview.output.take().is_some() {
            return;
        }
        if let Some(mixer) = preview.mixer.clone() {
            match Output::start(mixer, 0.0, preview.length, &output) {
                Ok(started) => {
                    started.set_volume(volume);
                    preview.from = 0.0;
                    preview.output = Some(started);
                }
                Err(_) => draft.status = "fx.processingError",
            }
        }
    }

    pub(super) fn effects_dialog(&mut self, ctx: &Context) {
        let Some(mut draft) = self.effect_draft.take() else {
            self.window = Window::None;
            return;
        };
        // Links the draft once a preset it waits for is in the library.
        if let Some((id, revision)) = draft.pending_link.clone()
            && self.scene.voice_presets.get(&id).is_some_and(|preset| preset.revision > revision)
        {
            draft.pending_link = None;
            if let Err(key) = draft.use_preset(&self.scene, &id) {
                self.overlays.toast(self.prefs.locale.tr(key));
            }
        }
        let lang = self.prefs.locale;
        let palette = self.prefs.theme.palette();
        let screen = ctx.content_rect();
        let width = 1160.0f32.min(screen.width() - 32.0).max(320.0);
        let height = 780.0f32.min(screen.height() - 32.0).max(320.0);
        let mut close = false;
        let mut apply = false;
        let mut actions: Vec<CardAction> = Vec::new();
        let mut library_action: Option<FxPrompt> = None;
        let mut open_preset: Option<String> = None;
        let mut detach = false;
        let mut play = false;
        let modal = egui::Modal::new(egui::Id::unique("fx-dialog"))
            .backdrop_color(Color32::from_black_alpha(177))
            .frame(
                Frame::new()
                    .fill(palette.panel)
                    .stroke(Stroke::new(1.0, palette.border))
                    .corner_radius(16)
                    .shadow(egui::Shadow { offset: [0, 24], blur: 100, spread: 0, color: Color32::from_black_alpha(112) }),
            )
            .show(ctx, |ui| {
                ui.set_width(width);
                ui.set_max_height(height);
                ui.spacing_mut().item_spacing = Vec2::new(8.0, 8.0);
                let scene = &self.scene;
                // Header.
                Frame::new().inner_margin(egui::Margin { left: 22, right: 16, top: 14, bottom: 12 }).show(ui, |ui| {
                    ui.horizontal(|ui| {
                        let title = match &draft.scope {
                            FxScope::Role(role) => format!("{}: {role}", lang.tr("fx.role")),
                            FxScope::Track(_) => format!("{}: {}", lang.tr("free.trackVoice"), draft.character),
                            FxScope::Takes(ids) => format!("{} · {}", lang.tr("fx.take"), ids.len()),
                            FxScope::Preset(id) => format!(
                                "{}: {}",
                                lang.tr("live.edit"),
                                scene.voice_presets.get(id).map_or(lang.tr("preset.missing"), |preset| preset.name.as_str())
                            ),
                        };
                        ui.add(egui::Label::new(RichText::new(title).font(bold(18.0)).color(palette.text)).truncate());
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if ui.add(CssButton::new(Kind::Icon, "×").size(16.0)).on_hover_text(lang.tr("close")).clicked() {
                                close = true;
                            }
                            if draft.dirty() {
                                ui.label(RichText::new(lang.tr("live.unsaved")).size(11.0).color(palette.warning_text));
                            }
                        });
                    });
                    let scope_text = match &draft.scope {
                        FxScope::Role(role) => lang.tf("fx.roleScope", &[("n", &scene.lines.iter().filter(|line| line.character == *role).count())]),
                        FxScope::Track(id) => lang.tf("free.trackScope", &[("n", &crate::free::clips_on(scene, id).count())]),
                        FxScope::Takes(ids) => lang.tf("fx.takeScope", &[("n", &ids.len())]),
                        FxScope::Preset(id) => lang.tf("live.impact", &[("n", &voice::usage(scene, id).lines.len())]),
                    };
                    ui.add(egui::Label::new(RichText::new(scope_text).size(12.0).color(palette.muted)).wrap());
                });
                let separator = |ui: &mut Ui| {
                    let rect = ui.available_rect_before_wrap();
                    ui.painter().hline(rect.x_range(), rect.top(), Stroke::new(1.0, palette.border));
                };
                separator(ui);
                let footer_height = 132.0;
                let body_height = (ui.available_height() - footer_height).max(160.0);
                let sidebar = !matches!(draft.scope, FxScope::Role(_) | FxScope::Track(_));
                let sidebar_width = if sidebar { (width - 830.0).clamp(228.0, 328.0) } else { 0.0 };
                ui.horizontal_top(|ui| {
                    ui.spacing_mut().item_spacing.x = 0.0;
                    let main_width = width - sidebar_width;
                    ui.allocate_ui_with_layout(Vec2::new(main_width, body_height), Layout::top_down(Align::Min), |ui| {
                        egui::ScrollArea::vertical().id_salt("fx-main").max_height(body_height).auto_shrink([false, false]).show(ui, |ui| {
                            Frame::new().inner_margin(egui::Margin { left: 14, right: 14, top: 10, bottom: 8 }).show(ui, |ui| {
                                ui.set_width(main_width - 28.0);
                                ui.spacing_mut().item_spacing = Vec2::new(8.0, 8.0);
                                self.fx_main(ui, &mut draft, &mut actions);
                            });
                        });
                    });
                    if sidebar {
                        let (rect, _) = ui.allocate_exact_size(Vec2::new(sidebar_width, body_height), Sense::hover());
                        ui.painter().rect_filled(rect, 0, palette.bg);
                        ui.painter().vline(rect.left(), rect.y_range(), Stroke::new(1.0, palette.border));
                        let mut child = ui.new_child(egui::UiBuilder::new().max_rect(rect.shrink2(Vec2::new(14.0, 10.0))).layout(Layout::top_down(Align::Min)));
                        child.spacing_mut().item_spacing = Vec2::new(8.0, 8.0);
                        egui::ScrollArea::vertical().id_salt("fx-side").auto_shrink([false, false]).show(&mut child, |ui| {
                            self.fx_sidebar(ui, &mut draft, &mut library_action, &mut open_preset, &mut detach);
                        });
                    }
                });
                separator(ui);
                Frame::new().inner_margin(egui::Margin { left: 18, right: 18, top: 12, bottom: 14 }).show(ui, |ui| {
                    self.fx_footer(ui, &mut draft, &mut play, &mut apply, &mut close);
                });
            });
        if modal.should_close() && self.prompt.is_none() {
            close = true;
        }
        // Card edits.
        for action in actions {
            let materialize = match &action {
                CardAction::Semitones(..) | CardAction::Move(..) | CardAction::Delete(_) | CardAction::Insert(..) => true,
                CardAction::Enabled(id, _) | CardAction::Amount(id, _) | CardAction::Gain(id, ..) | CardAction::Delay(id, _) | CardAction::Feedback(id, _) => {
                    display(&self.scene, &draft).iter().any(|item| &item.id == id && item.kind == EffectKind::Pitch)
                }
            };
            ensure_own(&self.scene, &mut draft, materialize);
            let effects = &mut draft.settings.effects;
            let find = |effects: &mut Vec<Effect>, id: &str| effects.iter_mut().position(|item| item.id == id);
            match action {
                CardAction::Enabled(id, value) => {
                    if let Some(index) = find(effects, &id) {
                        effects[index].enabled = value;
                    }
                }
                CardAction::Amount(id, value) => {
                    if let Some(index) = find(effects, &id) {
                        effects[index].amount = value;
                    }
                }
                CardAction::Semitones(id, value) => {
                    if let Some(index) = find(effects, &id) {
                        effects[index].parameters.semitones = Some(value);
                    }
                }
                CardAction::Gain(id, band, value) => {
                    if let Some(index) = find(effects, &id) {
                        effects[index].parameters.gains.get_or_insert([0.0; 5])[band] = value;
                    }
                }
                CardAction::Delay(id, value) => {
                    if let Some(index) = find(effects, &id) {
                        effects[index].parameters.delay = Some(value);
                    }
                }
                CardAction::Feedback(id, value) => {
                    if let Some(index) = find(effects, &id) {
                        effects[index].parameters.feedback = Some(value);
                    }
                }
                CardAction::Move(from, to) => {
                    if from < effects.len() {
                        let item = effects.remove(from);
                        let to = to.min(effects.len());
                        effects.insert(to, item);
                        draft.status = "";
                        self.overlays.toast(lang.tf("fx.layout.moved", &[("n", &(to + 1))]));
                    }
                }
                CardAction::Delete(index) => {
                    if index < effects.len() {
                        effects.remove(index);
                    }
                }
                CardAction::Insert(kind, index) => {
                    if effects.len() >= voice::MAX_EFFECTS {
                        self.overlays.toast(lang.tr("fx.limit"));
                    } else {
                        let index = index.min(effects.len());
                        effects.insert(index, Effect::new(kind));
                    }
                }
            }
        }
        if detach {
            draft.detach(&self.scene);
        }
        self.effect_draft = Some(draft);
        if play {
            self.fx_toggle_play();
        }
        self.fx_preview_tick(ctx);
        if let Some(action) = library_action {
            self.fx_library_prompt(action);
        }
        if let Some(id) = open_preset {
            self.fx_request_close(Some(FxScope::Preset(id)));
        } else if apply {
            if self.fx_apply(false) {
                self.fx_close(None);
            }
        } else if close {
            self.fx_request_close(None);
        }
    }

    fn fx_library_prompt(&mut self, action: FxPrompt) {
        let lang = self.prefs.locale;
        let scene = &self.scene;
        let dirty = self.effect_draft.as_ref().is_some_and(FxDraft::dirty);
        let prompt = match &action {
            FxPrompt::SaveAs => {
                let mut prompt = Prompt::confirm(lang.tr("preset.name").into(), PromptAction::Fx(action.clone()));
                prompt.text = Some(String::new());
                prompt.max = voice::MAX_NAME;
                prompt
            }
            FxPrompt::Rename(id) => {
                let mut prompt = Prompt::confirm(lang.tr("preset.name").into(), PromptAction::Fx(action.clone()));
                prompt.text = Some(scene.voice_presets.get(id).map(|preset| preset.name.clone()).unwrap_or_default());
                prompt.max = voice::MAX_NAME;
                prompt
            }
            FxPrompt::UsePreset(id) => {
                let has_content = self.effect_draft.as_ref().is_some_and(|draft| {
                    !draft_chain(scene, draft).0.is_empty()
                        || scope_lines(scene, &draft.scope).iter().any(|line| !voice::own_effects(scene, &Voice::of_take(&line.take)).is_empty())
                });
                if !dirty && !has_content {
                    self.fx_use_preset(id);
                    return;
                }
                Prompt::confirm(lang.tr("chain.replaceConfirm").into(), PromptAction::Fx(action.clone()))
            }
            FxPrompt::Delete(id) => {
                let Some(preset) = scene.voice_presets.get(id) else { return };
                let usage = voice::usage(scene, id);
                let used = !usage.lines.is_empty()
                    || !usage.roles.is_empty()
                    || scene.lines.iter().chain(&self.trash).any(|line| {
                        std::iter::once(&line.take).chain(&line.take_history).any(|take| take.voice_preset_id.as_deref() == Some(id.as_str()))
                    });
                let title = if used {
                    lang.tf("live.deleteUsed", &[("name", &preset.name), ("n", &usage.lines.len()), ("r", &usage.roles.len())])
                } else {
                    lang.tf("preset.deleteConfirm", &[("name", &preset.name)])
                };
                let mut prompt = Prompt::confirm(title, PromptAction::Fx(action.clone()));
                prompt.danger = true;
                prompt
            }
            FxPrompt::UpdateSource(id) => {
                let Some(preset) = scene.voice_presets.get(id) else { return };
                let usage = voice::usage(scene, id);
                Prompt::confirm(
                    lang.tf("chain.updateConfirm", &[("name", &preset.name), ("n", &usage.lines.len()), ("r", &usage.roles.len())]),
                    PromptAction::Fx(action.clone()),
                )
            }
            _ => return,
        };
        self.ask(prompt);
    }

    fn fx_main(&self, ui: &mut Ui, draft: &mut FxDraft, actions: &mut Vec<CardAction>) {
        let lang = self.prefs.locale;
        let palette = self.prefs.theme.palette();
        let scene = &self.scene;
        ui.horizontal(|ui| {
            ui.label(RichText::new(lang.tr("fx.layout.sound")).font(bold(13.0)).color(palette.text));
            if draft.takes() {
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let mut value = draft.settings.inherit;
                    let enabled = matches!(draft.action, BulkAction::Replace | BulkAction::Inherit);
                    let label = if draft.inherit_mixed { format!("{} ({})", lang.tr("fx.inherit"), lang.tr("clip.mixed")) } else { lang.tr("fx.inherit").to_owned() };
                    if ui.add_enabled_ui(enabled, |ui| toggle(ui, &mut value, &label, true)).inner.changed() {
                        draft.edit_inheritance = true;
                        draft.inherit_mixed = false;
                        draft.settings.inherit = value;
                        draft.status = "";
                    }
                });
            }
        });
        // Role effects inherited by these lines, each of which can be left out.
        let characters: BTreeSet<&str> = scope_lines(scene, &draft.scope).iter().map(|line| line.character.as_str()).collect();
        if draft.takes() && characters.len() == 1 {
            let (_, inherited) = voice::role_voice(scene, &draft.character);
            if !inherited.is_empty() {
                ui.horizontal_wrapped(|ui| {
                    ui.label(RichText::new(lang.tr("chain.roleOn")).size(11.0).color(palette.muted));
                    let enabled = draft.settings.inherit && draft.action == BulkAction::Replace;
                    for item in inherited {
                        let mut on = !draft.settings.excluded.contains(&item.id);
                        if ui.add_enabled(enabled, egui::Checkbox::new(&mut on, RichText::new(effect_name(lang, item.kind)).size(11.0))).changed() {
                            draft.edit_exceptions = true;
                            draft.settings.excluded.retain(|id| *id != item.id);
                            if !on {
                                draft.settings.excluded.push(item.id.clone());
                            }
                        }
                    }
                });
            }
        }
        if draft.bulk() {
            ui.horizontal(|ui| {
                ui.label(RichText::new(lang.tr("fx.bulkAction")).size(12.0).color(palette.text));
                let mut options = vec![lang.tr("fx.replace").to_owned(), lang.tr("fx.clear").to_owned(), lang.tr("fx.inheritOnly").to_owned()];
                if draft.action == BulkAction::Detach {
                    options.push(lang.tr("live.detach").to_owned());
                }
                let current = match draft.action {
                    BulkAction::Replace => 0,
                    BulkAction::Inherit => 2,
                    BulkAction::Detach => 3,
                };
                if let Some(index) = select(ui, "fx-action", lang.tr("fx.bulkAction"), current, &options, Some(240.0)) {
                    if draft.action == BulkAction::Replace {
                        draft.replace_effects = draft.settings.effects.clone();
                    }
                    match index {
                        0 => {
                            draft.action = BulkAction::Replace;
                            draft.settings.effects = draft.replace_effects.clone();
                        }
                        1 => {
                            // Clearing resets the draft to a clean replacement chain.
                            draft.settings.effects.clear();
                            draft.pitch = 0.0;
                            draft.edit_pitch = true;
                            draft.settings.pitch_mode = PitchMode::Override;
                            draft.settings.preset = None;
                            draft.settings.use_preset_pitch = false;
                            draft.settings.modified = Some(true);
                            draft.edit_preset = true;
                            draft.action = BulkAction::Replace;
                        }
                        2 => {
                            draft.action = BulkAction::Inherit;
                            draft.settings.effects.clear();
                        }
                        _ => {}
                    }
                }
            });
        }
        let inactive = matches!(draft.action, BulkAction::Inherit | BulkAction::Detach);
        let items = display(scene, draft);
        ui.add_space(2.0);
        let rect = ui.available_rect_before_wrap();
        ui.painter().hline(rect.x_range(), rect.top(), Stroke::new(1.0, palette.border));
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            ui.label(RichText::new(lang.tr("fx.layout.chain")).font(bold(13.0)).color(palette.text));
            ui.label(RichText::new(format!("{} / {}", items.len(), voice::MAX_EFFECTS)).size(11.0).color(palette.muted));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui.add_enabled(!inactive && !items.is_empty(), CssButton::new(Kind::Outline, lang.tr("fx.clear")).size(11.0).padding(9.0, 5.0)).clicked() {
                    ensure_own(scene, draft, false);
                    draft.pitch = 0.0;
                    draft.preset_has_pitch = false;
                    draft.edit_pitch = true;
                    if draft.takes() {
                        draft.settings.pitch_mode = PitchMode::Override;
                    }
                    draft.settings.effects.clear();
                    draft.settings.preset = None;
                    draft.settings.use_preset_pitch = false;
                }
            });
        });
        ui.label(RichText::new(lang.tr("fx.layout.order")).size(11.0).color(palette.muted));
        self.fx_flow(ui, draft);
        if !inactive {
            let items = display(scene, draft);
            if items.is_empty() {
                let (rect, response) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 58.0), Sense::hover());
                let hovering = response.dnd_hover_payload::<FxDrag>().is_some();
                dashed_outline(ui, rect, if hovering { palette.accent } else { palette.border_strong });
                ui.painter().text(rect.center(), egui::Align2::CENTER_CENTER, lang.tr("fx.layout.empty"), FontId::proportional(12.0), palette.muted);
                if let Some(payload) = response.dnd_release_payload::<FxDrag>()
                    && let FxDrag::Add(kind) = *payload
                {
                    actions.push(CardAction::Insert(kind, 0));
                }
            } else {
                self.fx_cards(ui, &items, actions);
            }
            ui.label(RichText::new(lang.tr("fx.layout.reorder")).size(11.0).color(palette.muted));
        }
        ui.add_space(2.0);
        let rect = ui.available_rect_before_wrap();
        ui.painter().hline(rect.x_range(), rect.top(), Stroke::new(1.0, palette.border));
        ui.add_space(6.0);
        ui.label(RichText::new(lang.tr("fx.layout.add")).font(bold(13.0)).color(palette.text));
        let full = items.len() >= voice::MAX_EFFECTS || inactive;
        let columns = ((ui.available_width() / 150.0).floor() as usize).clamp(2, 5);
        let gap = 6.0;
        let cell = (ui.available_width() - gap * (columns as f32 - 1.0)) / columns as f32;
        for row in EffectKind::ALL.chunks(columns) {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = gap;
                for kind in row {
                    let (rect, response) = ui.allocate_exact_size(Vec2::new(cell, 32.0), if full { Sense::hover() } else { Sense::click_and_drag() });
                    let name = effect_name(lang, *kind);
                    response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, !full, name));
                    let hovered = response.hovered() && !full;
                    let alpha = if full { 0.45 } else { 1.0 };
                    ui.painter().rect(rect, 7, if hovered { palette.raised } else { palette.panel }, Stroke::new(1.0, if hovered { palette.accent } else { palette.border }), StrokeKind::Inside);
                    paint_icon(ui.painter(), Rect::from_center_size(Pos2::new(rect.left() + 17.0, rect.center().y), Vec2::splat(17.0)), *kind, palette.accent.gamma_multiply(alpha));
                    ui.painter().with_clip_rect(rect.shrink(2.0)).text(
                        Pos2::new(rect.left() + 32.0, rect.center().y),
                        egui::Align2::LEFT_CENTER,
                        name,
                        semibold(11.0),
                        palette.text.gamma_multiply(alpha),
                    );
                    if response.clicked() {
                        actions.push(CardAction::Insert(*kind, usize::MAX));
                    }
                    if response.drag_started() {
                        egui::DragAndDrop::set_payload(ui.ctx(), FxDrag::Add(*kind));
                    }
                    if response.dragged()
                        && let Some(pointer) = ui.ctx().pointer_interact_pos()
                    {
                        let ghost = Rect::from_min_size(pointer - Vec2::new(40.0, 16.0), Vec2::new(160.0, 32.0));
                        let painter = ui.ctx().layer_painter(egui::LayerId::new(egui::Order::Tooltip, egui::Id::unique("fx-ghost")));
                        painter.rect(ghost, 7, palette.raised, Stroke::new(1.0, palette.accent), StrokeKind::Inside);
                        paint_icon(&painter, Rect::from_center_size(Pos2::new(ghost.left() + 17.0, ghost.center().y), Vec2::splat(17.0)), *kind, palette.accent);
                        painter.text(Pos2::new(ghost.left() + 32.0, ghost.center().y), egui::Align2::LEFT_CENTER, name, semibold(11.0), palette.text);
                    }
                }
            });
        }
    }

    fn fx_flow(&self, ui: &mut Ui, draft: &FxDraft) {
        let lang = self.prefs.locale;
        let palette = self.prefs.theme.palette();
        let scene = &self.scene;
        let voiced = || Line { character: draft.character.clone(), ..Line::default() };
        let sample = if matches!(draft.scope, FxScope::Track(_)) {
            // The samples of a track are its clips, by place in the list.
            let clip = draft.sample.and_then(|index| draft.clips.get(index as usize)).and_then(|id| crate::free::clip(scene, id));
            let recorded_by = clip.map(|clip| clip.recorded_by.clone());
            Line { take: model::Take { recorded_by, ..Default::default() }, ..voiced() }
        } else {
            draft.sample.and_then(|id| scene.lines.iter().find(|line| line.id == id)).cloned().unwrap_or_else(voiced)
        };
        let probe = FxDraft { wet: true, ..clone_for_flow(draft) };
        let (test, preview_scene) = probe.preview_scene(&self.scene, &sample);
        let own = Voice::of_take(&test.take);
        let role_entry = voice::role(&preview_scene, &test.character);
        let (role_pitch, inherited) = voice::role_voice(&preview_scene, &test.character);
        let collapse = !inherited.is_empty()
            && !matches!(draft.scope, FxScope::Role(_) | FxScope::Track(_))
            && !matches!(&draft.scope, FxScope::Preset(id) if role_entry.voice_preset_id.as_deref() == Some(id.as_str()));
        let mut steps: Vec<(String, Option<bool>)> = vec![(lang.tr("fx.layout.input").into(), None)];
        if test.take.recorded_by.as_ref().and_then(|name| preview_scene.noise_reduction.actors.get(name)).is_some_and(|noise| noise.enabled && noise.strength > 0.0) {
            steps.push(("RNNoise".into(), None));
        }
        let (pitch, effects) = if matches!(draft.scope, FxScope::Role(_) | FxScope::Track(_)) {
            (role_pitch, inherited.clone())
        } else {
            voice::resolve(&preview_scene, &test, &test.take)
        };
        if pitch != 0.0 {
            steps.push((format!("{} {}", lang.tr("pitch").trim_end_matches(':'), signed(pitch)), None));
        }
        let chain = if collapse {
            let linked = voice::preset(&preview_scene, &Voice::of_role(&role_entry));
            let active = own.inherit && !voice::active(&inherited.iter().filter(|item| !own.excluded.contains(&item.id)).cloned().collect::<Vec<_>>()).is_empty();
            let name = format!(
                "{}{}",
                linked.map_or(test.character.as_str(), |preset| preset.name.as_str()),
                if role_entry.preset_modified == Some(true) && linked.is_some() { format!(" {}", lang.tr("chain.modified")) } else { String::new() }
            );
            let mut label = lang.tf("chain.roleBadge", &[("name", &name)]);
            if !active {
                label = format!("{label} · {}", lang.tr("fx.disabled"));
            }
            steps.push((label, Some(active)));
            voice::own_effects(&preview_scene, &own)
        } else {
            effects
        };
        for item in voice::active(&chain) {
            let mut label = effect_name(lang, item.kind).to_owned();
            if item.kind == EffectKind::Pitch {
                label = format!("{label} {}", signed(item.parameters.semitones.unwrap_or(0.0)));
            }
            steps.push((label, None));
        }
        steps.push((lang.tr("fx.layout.output").into(), None));
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = Vec2::new(5.0, 5.0);
            let last = steps.len() - 1;
            for (index, (label, role)) in steps.iter().enumerate() {
                let edge = index == 0 || index == last;
                let (fill, color) = if edge { (palette.accent_soft, palette.accent) } else { (Color32::TRANSPARENT, palette.text) };
                let galley = ui.painter().layout_no_wrap(label.clone(), FontId::proportional(10.5), color);
                let (rect, response) = ui.allocate_exact_size(galley.size() + Vec2::new(14.0, 6.0), Sense::hover());
                let stroke = match role {
                    Some(true) => palette.accent,
                    _ => palette.border,
                };
                ui.painter().rect(rect, 5, fill, Stroke::new(1.0, stroke), StrokeKind::Inside);
                ui.painter().galley(rect.min + Vec2::new(7.0, 3.0), galley, if *role == Some(false) { palette.muted } else { color });
                if let Some(active) = role {
                    response.on_hover_text(lang.tr(if *active { "chain.roleBadgeHelp" } else { "chain.roleBadgeOff" }));
                }
                if index < last {
                    ui.label(RichText::new("→").size(11.0).color(palette.muted));
                }
            }
        });
    }

    fn fx_cards(&self, ui: &mut Ui, items: &[Effect], actions: &mut Vec<CardAction>) {
        let lang = self.prefs.locale;
        let palette = self.prefs.theme.palette();
        let gap = 12.0;
        let width = ui.available_width();
        let columns = ((width + gap) / 200.0).floor().clamp(1.0, 4.0) as usize;
        let card = (width - gap * (columns as f32 - 1.0)) / columns as f32;
        let dragging = egui::DragAndDrop::has_any_payload(ui.ctx());
        let mut rects: Vec<Rect> = Vec::new();
        for (row, chunk) in items.chunks(columns).enumerate() {
            ui.horizontal_top(|ui| {
                ui.spacing_mut().item_spacing.x = gap;
                for (column, item) in chunk.iter().enumerate() {
                    let index = row * columns + column;
                    let response = ui.allocate_ui_with_layout(Vec2::new(card, 0.0), Layout::top_down(Align::Min), |ui| {
                        ui.set_width(card);
                        Frame::new()
                            .fill(palette.panel)
                            .stroke(Stroke::new(1.0, if item.enabled { palette.border } else { palette.border_strong }))
                            .corner_radius(9)
                            .inner_margin(8)
                            .show(ui, |ui| {
                                ui.set_width(card - 16.0);
                                ui.spacing_mut().item_spacing = Vec2::new(4.0, 5.0);
                                self.fx_card(ui, item, index, items.len(), actions);
                            })
                            .response
                    });
                    rects.push(response.inner.rect);
                    if !item.enabled {
                        dashed_outline(ui, response.inner.rect, palette.muted);
                    }
                }
            });
            ui.add_space(4.0);
        }
        // Arrows between cards in processing order.
        for pair in rects.windows(2) {
            let (a, b) = (pair[0], pair[1]);
            if (a.top() - b.top()).abs() < 1.0 {
                ui.painter().text(Pos2::new((a.right() + b.left()) / 2.0, a.center().y), egui::Align2::CENTER_CENTER, "→", FontId::proportional(13.0), palette.muted);
            } else {
                ui.painter().text(Pos2::new(a.center().x, a.bottom() + 6.0), egui::Align2::CENTER_CENTER, "↵", FontId::proportional(12.0), palette.muted);
            }
        }
        // Drops from cards and from the palette.
        if dragging && let Some(pointer) = ui.ctx().pointer_hover_pos() {
            let bounds = rects.iter().fold(Rect::NOTHING, |all, rect| all.union(*rect)).expand(8.0);
            if bounds.contains(pointer) {
                let slot = drop_slot(&rects, pointer, columns);
                let marker = if slot < rects.len() {
                    let rect = rects[slot];
                    Rect::from_min_max(Pos2::new(rect.left() - gap / 2.0 - 1.5, rect.top()), Pos2::new(rect.left() - gap / 2.0 + 1.5, rect.bottom()))
                } else {
                    let rect = rects[rects.len() - 1];
                    Rect::from_min_max(Pos2::new(rect.right() + gap / 2.0 - 1.5, rect.top()), Pos2::new(rect.right() + gap / 2.0 + 1.5, rect.bottom()))
                };
                ui.painter().rect_filled(marker, 2, palette.accent);
                if ui.input(|input| input.pointer.any_released())
                    && let Some(payload) = egui::DragAndDrop::take_payload::<FxDrag>(ui.ctx())
                {
                    match &*payload {
                        FxDrag::Move(id) => {
                            if let Some(from) = items.iter().position(|item| &item.id == id) {
                                let to = if slot > from { slot - 1 } else { slot };
                                if to != from {
                                    actions.push(CardAction::Move(from, to));
                                }
                            }
                        }
                        FxDrag::Add(kind) => actions.push(CardAction::Insert(*kind, slot)),
                    }
                }
            }
        }
        let _ = lang;
    }

    fn fx_card(&self, ui: &mut Ui, item: &Effect, index: usize, count: usize, actions: &mut Vec<CardAction>) {
        let lang = self.prefs.locale;
        let palette = self.prefs.theme.palette();
        let name = effect_name(lang, item.kind);
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 4.0;
            let grip = ui.add(egui::Label::new(RichText::new("⠿").size(16.0).color(palette.muted)).sense(Sense::drag()));
            let grip = grip.on_hover_text(lang.tr("fx.drag")).on_hover_cursor(egui::CursorIcon::Grab);
            grip.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, format!("{} · {name}", lang.tr("fx.drag"))));
            if grip.drag_started() {
                egui::DragAndDrop::set_payload(ui.ctx(), FxDrag::Move(item.id.clone()));
            }
            if grip.dragged()
                && let Some(pointer) = ui.ctx().pointer_interact_pos()
            {
                let ghost = Rect::from_min_size(pointer - Vec2::new(12.0, 14.0), Vec2::new(170.0, 30.0));
                let painter = ui.ctx().layer_painter(egui::LayerId::new(egui::Order::Tooltip, egui::Id::unique("fx-ghost")));
                painter.rect(ghost, 8, palette.raised, Stroke::new(1.0, palette.accent), StrokeKind::Inside);
                paint_icon(&painter, Rect::from_center_size(Pos2::new(ghost.left() + 16.0, ghost.center().y), Vec2::splat(16.0)), item.kind, palette.accent);
                painter.text(Pos2::new(ghost.left() + 30.0, ghost.center().y), egui::Align2::LEFT_CENTER, name, semibold(11.0), palette.text);
            }
            ui.label(RichText::new((index + 1).to_string()).size(11.0).color(palette.muted)).on_hover_text(lang.tf("fx.layout.step", &[("n", &(index + 1))]));
            let (rect, _) = ui.allocate_exact_size(Vec2::splat(16.0), Sense::hover());
            paint_icon(ui.painter(), rect, item.kind, if item.enabled { palette.accent } else { palette.muted });
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let mut enabled = item.enabled;
                let response = toggle(ui, &mut enabled, "", true);
                response.widget_info(|| egui::WidgetInfo::selected(egui::Role::CheckBox, true, enabled, format!("{} · {name}", lang.tr("fx.enabled"))));
                if response.changed() {
                    actions.push(CardAction::Enabled(item.id.clone(), enabled));
                }
                ui.add(egui::Label::new(RichText::new(name).font(semibold(11.0)).color(if item.enabled { palette.text } else { palette.muted })).truncate());
            });
        });
        let row = |ui: &mut Ui, label: &str, value: String| {
            ui.horizontal(|ui| {
                ui.label(RichText::new(label).size(10.0).color(palette.muted));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.label(RichText::new(value).size(11.0).color(palette.text));
                });
            });
        };
        let width = ui.available_width();
        match item.kind {
            EffectKind::Pitch => {
                let semitones = item.parameters.semitones.unwrap_or(0.0);
                row(ui, lang.tr("pitch").trim_end_matches(':'), signed(semitones));
                let mut value = f64::from(semitones);
                let response = range(ui, &mut value, -12.0..=12.0, width, effect_name(lang, item.kind));
                if response.double_clicked() {
                    actions.push(CardAction::Semitones(item.id.clone(), 0.0));
                } else if response.changed() && (value.round() as f32 - semitones).abs() > 0.0 {
                    actions.push(CardAction::Semitones(item.id.clone(), value.round() as f32));
                }
            }
            EffectKind::Equalizer => {
                let gains = item.parameters.gains.unwrap_or_default();
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 2.0;
                    let column = (width - 8.0) / 5.0;
                    for (band, hz) in voice::EQ_BANDS.iter().enumerate() {
                        ui.allocate_ui_with_layout(Vec2::new(column, 96.0), Layout::top_down(Align::Center), |ui| {
                            ui.spacing_mut().item_spacing.y = 2.0;
                            ui.label(RichText::new(signed(gains[band])).size(10.0).color(palette.text));
                            let mut value = gains[band];
                            let label = format!("{hz} Hz · dB");
                            let response = vertical_range(ui, &mut value, 60.0, &label);
                            if response.double_clicked() {
                                actions.push(CardAction::Gain(item.id.clone(), band, 0.0));
                            } else if response.changed() {
                                actions.push(CardAction::Gain(item.id.clone(), band, (value * 2.0).round() / 2.0));
                            }
                            let text = if *hz >= 1000 { format!("{}k", hz / 1000) } else { hz.to_string() };
                            ui.label(RichText::new(text).size(9.0).color(palette.muted));
                        });
                    }
                });
            }
            _ => {
                row(ui, lang.tr("fx.amount"), format!("{}%", (item.amount * 100.0).round()));
                let mut value = f64::from(item.amount * 100.0);
                let response = range(ui, &mut value, 0.0..=100.0, width, &format!("{} · {name}", lang.tr("fx.amount")));
                if response.double_clicked() {
                    actions.push(CardAction::Amount(item.id.clone(), 1.0));
                } else if response.changed() {
                    actions.push(CardAction::Amount(item.id.clone(), (value.round() / 100.0) as f32));
                }
            }
        }
        if item.kind == EffectKind::Echo {
            ui.horizontal(|ui| {
                let half = (width - 8.0) / 2.0;
                for (label, value, span, step, delay) in [
                    (lang.tr("fx.layout.delay"), item.parameters.delay.unwrap_or(0.22), 0.03..=0.8, 0.01, true),
                    (lang.tr("fx.layout.feedback"), item.parameters.feedback.unwrap_or(0.35), 0.0..=0.7, 0.05, false),
                ] {
                    ui.allocate_ui_with_layout(Vec2::new(half, 40.0), Layout::top_down(Align::Min), |ui| {
                        ui.spacing_mut().item_spacing.y = 2.0;
                        ui.label(RichText::new(label).size(9.0).color(palette.muted));
                        let mut next = value;
                        if ui.add_sized([half, 22.0], egui::DragValue::new(&mut next).range(span).speed(step).fixed_decimals(2)).changed() {
                            actions.push(if delay { CardAction::Delay(item.id.clone(), next) } else { CardAction::Feedback(item.id.clone(), next) });
                        }
                    });
                }
            });
        }
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 3.0;
            let small = |text: &str| CssButton::new(Kind::Icon, text).size(13.0).padding(6.0, 1.0);
            if ui.add_enabled(index > 0, small("←")).on_hover_text(lang.tr("fx.up")).clicked() {
                actions.push(CardAction::Move(index, index - 1));
            }
            if ui.add_enabled(index + 1 < count, small("→")).on_hover_text(lang.tr("fx.down")).clicked() {
                actions.push(CardAction::Move(index, index + 1));
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let remove = ui.add(small("×").color(palette.muted)).on_hover_text(lang.tr("fx.remove"));
                remove.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, format!("{} · {name}", lang.tr("fx.remove"))));
                if remove.clicked() {
                    actions.push(CardAction::Delete(index));
                }
            });
        });
    }

    fn fx_sidebar(&self, ui: &mut Ui, draft: &mut FxDraft, action: &mut Option<FxPrompt>, open_preset: &mut Option<String>, detach: &mut bool) {
        let lang = self.prefs.locale;
        let palette = self.prefs.theme.palette();
        let scene = &self.scene;
        let (actor, moderator) = (self.fx_actor(), self.fx_moderator());
        let width = ui.available_width();
        let shared = matches!(draft.scope, FxScope::Preset(_));
        // The live link of these lines.
        let linked = draft.takes()
            && draft.action != BulkAction::Detach
            && (draft.settings.preset.is_some()
                || !draft.edit_preset && scope_lines(scene, &draft.scope).iter().any(|line| line.take.voice_preset_id.is_some()));
        if linked {
            let ids: BTreeSet<Option<String>> = if draft.edit_preset {
                BTreeSet::from([draft.settings.preset.clone()])
            } else {
                scope_lines(scene, &draft.scope).iter().map(|line| line.take.voice_preset_id.clone()).collect()
            };
            let ids: Vec<String> = ids.into_iter().flatten().collect();
            let preset = (ids.len() == 1).then(|| scene.voice_presets.get(&ids[0])).flatten();
            Frame::new().fill(palette.accent_soft).stroke(Stroke::new(1.0, palette.accent)).corner_radius(10).inner_margin(12).show(ui, |ui| {
                ui.set_width(width - 24.0);
                let modified = draft.settings.modified == Some(true);
                let text = match preset {
                    Some(preset) => format!(
                        "{} {}{} · {}",
                        voice::icon(preset),
                        preset.name,
                        if modified { format!(" {}", lang.tr("chain.modified")) } else { String::new() },
                        lang.tr(if modified { "chain.localHelp" } else { "chain.linkHelp" })
                    ),
                    None => lang.tr("live.mixed").to_owned(),
                };
                ui.add(egui::Label::new(RichText::new(text).size(12.0).color(palette.text)).wrap());
                ui.horizontal_wrapped(|ui| {
                    let editable = preset.is_some_and(|preset| voice::can_edit_preset(scene, preset, &actor, moderator, true));
                    if ui.add_enabled(editable, CssButton::new(Kind::Outline, lang.tr("chain.updateSource")).size(11.0)).clicked()
                        && let Some(preset) = preset
                    {
                        *action = Some(FxPrompt::UpdateSource(preset.id.clone()));
                    }
                    if ui.add(CssButton::new(Kind::Outline, lang.tr("live.detach")).size(11.0)).clicked() {
                        *detach = true;
                    }
                });
            });
            ui.add_space(8.0);
        }
        ui.label(RichText::new(lang.tr(if shared { "live.actions" } else { "preset.title" })).font(bold(13.0)).color(palette.text));
        ui.label(RichText::new(lang.tr(if shared { "preset.icon" } else { "preset.icon.new" })).size(11.0).color(palette.secondary));
        let icon_label = |key: &str| {
            let name = if EffectKind::ALL.iter().any(|kind| kind_key(*kind) == key) { format!("fx.name.{key}") } else { format!("preset.icon.{key}") };
            lang.tr(&name)
        };
        let icons: Vec<String> = voice::ICONS.iter().map(|(key, glyph)| format!("{glyph}  {}", icon_label(key))).collect();
        let current = voice::ICONS.iter().position(|(key, _)| *key == draft.icon).unwrap_or(0);
        if let Some(index) = select(ui, "fx-icon", lang.tr("preset.icon"), current, &icons, Some(width)) {
            draft.icon = voice::ICONS[index].0.into();
        }
        let library: Vec<&Preset> = {
            let mut list: Vec<&Preset> = scene.voice_presets.values().filter(|preset| preset.role.is_none()).collect();
            list.sort_by_key(|preset| preset.name.to_lowercase());
            list
        };
        let selected_id = if shared {
            match &draft.scope {
                FxScope::Preset(id) => Some(id.clone()),
                _ => None,
            }
        } else {
            draft.library.clone().filter(|id| library.iter().any(|preset| &preset.id == id))
        };
        let selected = selected_id.as_ref().and_then(|id| scene.voice_presets.get(id));
        if !shared {
            let mut options = vec![lang.tr("preset.choose").to_owned()];
            options.extend(library.iter().map(|preset| format!("{} {}", voice::icon(preset), preset.name)));
            let current = selected.and_then(|preset| library.iter().position(|item| item.id == preset.id)).map_or(0, |index| index + 1);
            if let Some(index) = select(ui, "fx-library", lang.tr("preset.title"), current, &options, Some(width)) {
                draft.library = (index > 0).then(|| library[index - 1].id.clone());
            }
            if ui.add_enabled(selected.is_some(), CssButton::new(Kind::Outline, lang.tr("preset.apply")).size(11.0).min_size(Vec2::new(width, 32.0))).clicked()
                && let Some(preset) = selected
            {
                *action = Some(FxPrompt::UsePreset(preset.id.clone()));
            }
            ui.add(egui::Label::new(RichText::new(lang.tr("chain.libraryHelp")).size(11.0).color(palette.muted)).wrap());
        }
        let description = match selected {
            Some(preset) => format!(
                "{} · {}{}",
                preset.created_by,
                chain_text(lang, &preset.effects),
                preset.pitch.filter(|pitch| *pitch != 0.0).map_or(String::new(), |pitch| format!(" · {} {}", lang.tr("pitch").trim_end_matches(':'), signed(pitch)))
            ),
            None => lang.tr("preset.empty").to_owned(),
        };
        ui.add(egui::Label::new(RichText::new(description).size(11.0).color(palette.muted)).wrap());
        let full = scene.voice_presets.len() >= voice::MAX_PRESETS;
        if ui
            .add_enabled(!full, CssButton::new(Kind::Outline, lang.tr(if shared { "live.saveAsNew" } else { "preset.saveAs" })).size(11.0))
            .on_disabled_hover_text(lang.tr("preset.capacity"))
            .clicked()
        {
            *action = Some(FxPrompt::SaveAs);
        }
        ui.add_space(4.0);
        let rect = ui.available_rect_before_wrap();
        ui.painter().hline(rect.x_range(), rect.top(), Stroke::new(1.0, palette.border));
        ui.add_space(8.0);
        ui.label(RichText::new(lang.tr("fx.layout.library")).size(11.0).color(palette.muted));
        let can = |update: bool| selected.is_some_and(|preset| voice::can_edit_preset(scene, preset, &actor, moderator, update));
        let linked_to_selected = selected.is_some() && draft.settings.preset.as_deref() == selected.map(|preset| preset.id.as_str());
        if !shared && !linked_to_selected && ui.add_enabled(can(true), CssButton::new(Kind::Outline, lang.tr("chain.editLibrary")).size(11.0).min_size(Vec2::new(width, 30.0))).clicked() {
            *open_preset = selected.map(|preset| preset.id.clone());
        }
        ui.horizontal(|ui| {
            let half = (width - 8.0) / 2.0;
            if ui.add_enabled(can(false), CssButton::new(Kind::Outline, lang.tr("preset.rename")).size(11.0).min_size(Vec2::new(half, 30.0))).clicked()
                && let Some(preset) = selected
            {
                *action = Some(FxPrompt::Rename(preset.id.clone()));
            }
            if ui
                .add_enabled(can(false), CssButton::new(Kind::Outline, lang.tr("preset.delete")).size(11.0).color(palette.danger).stroke(palette.danger).min_size(Vec2::new(half, 30.0)))
                .clicked()
                && let Some(preset) = selected
            {
                *action = Some(FxPrompt::Delete(preset.id.clone()));
            }
        });
        if !draft.status.is_empty() && draft.status.starts_with("preset.") {
            ui.label(RichText::new(lang.tr(draft.status)).size(11.0).color(palette.secondary));
        }
    }

    fn fx_footer(&self, ui: &mut Ui, draft: &mut FxDraft, play: &mut bool, apply: &mut bool, close: &mut bool) {
        let lang = self.prefs.locale;
        let palette = self.prefs.theme.palette();
        let scene = &self.scene;
        let numbers = timeline::numbers(&scene.lines);
        ui.label(RichText::new(lang.tr("fx.sample")).size(12.0).color(palette.text));
        ui.horizontal(|ui| {
            let mut options = vec![lang.tr("fx.noSample").to_owned()];
            if matches!(draft.scope, FxScope::Track(_)) {
                // A track's voice is heard on its clips.
                options.extend(draft.clips.iter().filter_map(|id| crate::free::clip(scene, id)).map(|clip| {
                    format!("{} – {} · {}", timeline::clock_text(clip.start), timeline::clock_text(clip.end()), clip.recorded_by)
                }));
            } else {
                options.extend(draft.samples.iter().filter_map(|id| scene.lines.iter().find(|line| line.id == *id)).map(|line| {
                    format!("#{} · {}", numbers.get(&line.id).copied().unwrap_or(0), line.caption.replace('\n', " "))
                }));
            }
            let current = draft.sample.and_then(|id| draft.samples.iter().position(|sample| *sample == id)).map_or(0, |index| index + 1);
            let right = 330.0;
            if let Some(index) = select(ui, "fx-sample", lang.tr("fx.sample"), current, &options, Some((ui.available_width() - right).max(160.0)))
                && index != current
            {
                draft.sample = (index > 0).then(|| draft.samples[index - 1]);
                draft.preview.output = None;
                draft.preview.mixer = None;
            }
            let playing = draft.preview.output.is_some();
            let ready = draft.preview.mixer.is_some();
            let listen = CssButton::new(Kind::Play, lang.tr(if playing { "fx.pause" } else { "fx.play" })).min_size(Vec2::new(0.0, 32.0));
            let response = ui.add_enabled(ready && draft.sample.is_some(), listen);
            if draft.sample.is_none() {
                response.clone().on_disabled_hover_text(lang.tr("fx.noSampleHelp"));
            }
            if response.clicked() {
                *play = true;
            }
            let modes = [lang.tr("fx.dry").to_owned(), lang.tr("fx.wet").to_owned()];
            if let Some(index) = select(ui, "fx-ab", lang.tr("fx.wet"), usize::from(draft.wet), &modes, Some(130.0)) {
                draft.wet = index == 1;
            }
            toggle(ui, &mut draft.looped, lang.tr("fx.loop"), true);
        });
        let status = if draft.sample.is_none() { "fx.noSample" } else { draft.status };
        ui.horizontal(|ui| {
            if !status.is_empty() {
                let color = if matches!(status, "fx.limit" | "fx.processingError" | "fx.invalid" | "fx.owner") { palette.danger } else { palette.muted };
                ui.label(RichText::new(lang.tr(status)).size(11.0).color(color));
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let label = match &draft.scope {
                    FxScope::Role(_) => lang.tr("chain.applyRole"),
                    FxScope::Track(_) => lang.tr("free.applyTrack"),
                    FxScope::Preset(_) => lang.tr("live.save"),
                    FxScope::Takes(ids) if ids.len() > 1 => lang.tr("chain.applyLines"),
                    FxScope::Takes(_) => lang.tr("chain.applyTake"),
                };
                let button = ui.add(CssButton::new(Kind::Play, label).min_size(Vec2::new(0.0, 34.0)));
                let button = if matches!(draft.scope, FxScope::Role(_)) { button.on_hover_text(lang.tr("fx.rolePresetHelp")) } else { button };
                if button.clicked() {
                    *apply = true;
                }
                if ui.add(CssButton::new(Kind::Outline, lang.tr("dialog.cancel")).min_size(Vec2::new(0.0, 34.0))).clicked() {
                    *close = true;
                }
            });
        });
    }
}

fn clone_for_flow(draft: &FxDraft) -> FxDraft {
    FxDraft {
        scope: draft.scope.clone(),
        character: draft.character.clone(),
        settings: draft.settings.clone(),
        pitch: draft.pitch,
        preset_has_pitch: draft.preset_has_pitch,
        icon: draft.icon.clone(),
        action: draft.action,
        replace_effects: Vec::new(),
        edit_pitch: draft.edit_pitch,
        edit_inheritance: draft.edit_inheritance,
        edit_exceptions: draft.edit_exceptions,
        edit_preset: draft.edit_preset,
        inherit_mixed: draft.inherit_mixed,
        pitch_mixed: draft.pitch_mixed,
        samples: Vec::new(),
        sample: draft.sample,
        clips: Vec::new(),
        wet: draft.wet,
        looped: false,
        baseline: String::new(),
        library: None,
        status: "",
        pending_link: None,
        preview: FxPreview::default(),
    }
}

fn scope_lines<'a>(scene: &'a Scene, scope: &FxScope) -> Vec<&'a Line> {
    match scope {
        FxScope::Takes(ids) => scene.lines.iter().filter(|line| ids.contains(&line.id)).collect(),
        _ => Vec::new(),
    }
}

/// The index a dropped card takes among `rects`, laid out in `columns`.
fn drop_slot(rects: &[Rect], pointer: Pos2, columns: usize) -> usize {
    let mut best = (f32::MAX, rects.len());
    for (index, rect) in rects.iter().enumerate() {
        let distance = rect.distance_to_pos(pointer);
        if distance < best.0 {
            let after = if columns == 1 { pointer.y >= rect.center().y } else { pointer.x >= rect.center().x };
            best = (distance, index + usize::from(after));
        }
    }
    best.1
}

fn dashed_outline(ui: &Ui, rect: Rect, color: Color32) {
    let stroke = Stroke::new(1.0, color);
    let corners = [rect.left_top(), rect.right_top(), rect.right_bottom(), rect.left_bottom(), rect.left_top()];
    ui.painter().extend(Shape::dashed_line(&corners, stroke, 5.0, 4.0));
}

/// A vertical `input[type=range]` for equalizer bands (−12…+12 dB).
fn vertical_range(ui: &mut Ui, value: &mut f32, height: f32, label: &str) -> egui::Response {
    let palette = Palette::of(ui.ctx());
    let (rect, mut response) = ui.allocate_exact_size(Vec2::new(18.0, height), Sense::click_and_drag());
    let track = Rect::from_center_size(rect.center(), Vec2::new(5.0, height - 12.0));
    if (response.dragged() || response.clicked())
        && ui.is_enabled()
        && let Some(pointer) = response.interact_pointer_pos()
    {
        let t = ((track.bottom() - pointer.y) / track.height()).clamp(0.0, 1.0);
        let next = -12.0 + 24.0 * t;
        if (next - *value).abs() > f32::EPSILON {
            *value = next;
            response.mark_changed();
        }
    }
    response.widget_info(|| egui::WidgetInfo::slider(ui.is_enabled(), f64::from(*value), label));
    let t = (*value + 12.0) / 24.0;
    let y = track.bottom() - track.height() * t;
    let painter = ui.painter();
    painter.rect_filled(track, 3, palette.control);
    let zero = track.center().y;
    painter.rect_filled(Rect::from_min_max(Pos2::new(track.left(), y.min(zero)), Pos2::new(track.right(), y.max(zero))), 3, palette.accent);
    painter.circle_filled(Pos2::new(track.center().x, y), 7.0, if response.hovered() || response.dragged() { palette.accent.gamma_multiply(1.2) } else { palette.accent });
    response
}

#[cfg(test)]
mod draft_tests;
