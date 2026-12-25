use super::super::widgets::bench::{Bench, dub, record, tracks};
use super::*;
use egui::Role;

fn effect(kind: EffectKind, id: &str) -> Effect {
    Effect { id: id.into(), ..Effect::new(kind) }
}

fn preset(id: &str, name: &str, by: &str, effects: Vec<Effect>, pitch: Option<f32>) -> Preset {
    Preset { id: id.into(), name: name.into(), effects, pitch, created_by: by.into(), revision: 1, icon: None, role: None }
}

/// The scene of [`dub`] with "Bot" (echo, 3 semitones up) and "Hall" (cave) in the library.
/// Role A speaks through a robot, 2 semitones up. Of the recorded lines, 2 (role A) is a
/// semitone up and inherits, 5 (role B) is linked to "Bot" and does not.
fn voices() -> Scene {
    let mut scene = dub();
    scene.role_effects.insert("A".into(), Chain { pitch: 2.0, effects: vec![effect(EffectKind::Robot, "robot")], preset_modified: Some(true), ..Chain::default() });
    for preset in [
        preset("bot", "Bot", "Ann", vec![effect(EffectKind::Echo, "echo")], Some(3.0)),
        preset("hall", "Hall", "Olga", vec![effect(EffectKind::Cave, "cave")], None),
    ] {
        scene.voice_presets.insert(preset.id.clone(), preset);
    }
    let take = &mut scene.lines[1].take;
    (take.pitch, take.pitch_mode, take.inherit_role_effects) = (1.0, PitchMode::Override, true);
    (take.effects, take.preset_modified) = (Some(Vec::new()), Some(true));
    let take = &mut scene.lines[4].take;
    take.inherit_role_effects = false;
    voice::link(take, "bot", true);
    scene.validate().expect("a valid scene");
    scene
}

fn open(scene: Scene, scope: FxScope) -> Result<Bench> {
    let mut bench = Bench::new(scene, 20.0)?;
    bench.app.open_effects(scope);
    assert!(bench.app.effect_draft.is_some(), "{}", bench.toast());
    bench.rest();
    Ok(bench)
}

fn draft(bench: &mut Bench) -> &mut FxDraft {
    bench.app.effect_draft.as_mut().expect("an open draft")
}

fn kinds(effects: &[Effect]) -> Vec<EffectKind> {
    effects.iter().map(|item| item.kind).collect()
}

/// The sound of a line: its pitch and the effects it runs through.
fn sound(scene: &Scene, id: u64) -> (f32, Vec<EffectKind>) {
    let line = scene.lines.iter().find(|line| line.id == id).expect("a line");
    let (pitch, effects) = voice::resolve(scene, line, &line.take);
    (pitch, kinds(&effects))
}

/// Gives the open draft an own chain of one effect.
fn own_chain(bench: &mut Bench, kind: EffectKind) {
    let scene = bench.app.scene.clone();
    let draft = draft(bench);
    ensure_own(&scene, draft, false);
    draft.settings.effects = vec![Effect::new(kind)];
}

#[test]
fn a_draft_of_several_lines_replaces_only_what_was_changed() -> Result<()> {
    let scene = voices();
    let mut bench = open(scene.clone(), FxScope::Takes(vec![2, 5]))?;
    let draft = draft(&mut bench);
    draft.settings = Voice {
        effects: vec![effect(EffectKind::Radio, "radio")],
        pitch: 0.0,
        pitch_mode: PitchMode::Inherit,
        inherit: false,
        excluded: vec!["robot".into()],
        preset: None,
        use_preset_pitch: false,
        modified: Some(true),
    };
    draft.pitch = 5.0;
    let line = &scene.lines[1];
    let before = Voice::of_take(&line.take);
    // Which of pitch, inheritance, exceptions and preset were touched.
    for touched in [[false; 4], [true, false, false, false], [false, true, false, false], [false, false, true, false], [false, false, false, true], [true; 4]] {
        [draft.edit_pitch, draft.edit_inheritance, draft.edit_exceptions, draft.edit_preset] = touched;
        let after = Voice::of_take(&draft.planned_take(&scene, line, false));
        assert_eq!(kinds(&after.effects), [EffectKind::Radio]);
        assert_eq!((after.pitch, after.pitch_mode), if touched[0] { (5.0, PitchMode::Inherit) } else { (1.0, PitchMode::Override) }, "{touched:?}");
        assert_eq!(after.inherit, if touched[1] { false } else { before.inherit });
        assert_eq!(after.excluded, if touched[2] { vec!["robot".to_owned()] } else { Vec::new() });
        let linked = Voice::of_take(&draft.planned_take(&scene, &scene.lines[4], false));
        let expected = if touched[3] { (None, false, Some(true)) } else { (Some("bot".to_owned()), true, Some(false)) };
        assert_eq!((linked.preset, linked.use_preset_pitch, linked.modified), expected);
    }
    // Every line gets effects of its own when it is saved.
    let id = |line: usize| draft.planned_take(&scene, &scene.lines[line], true).effects.expect("effects")[0].id.clone();
    let (first, second) = (id(1), id(4));
    assert!(first != second && first != "radio" && second != "radio");
    // The recording itself is not the draft's business.
    let planned = draft.planned_take(&scene, line, true);
    assert_eq!((planned.asset, planned.id, planned.volume, planned.audio_start), (line.take.asset.clone(), line.take.id.clone(), line.take.volume, line.take.audio_start));
    Ok(())
}

#[test]
fn a_draft_of_one_line_replaces_its_whole_voice() -> Result<()> {
    let scene = voices();
    let mut bench = open(scene.clone(), FxScope::Takes(vec![2]))?;
    let draft = draft(&mut bench);
    draft.settings.effects = vec![effect(EffectKind::Radio, "radio")];
    draft.settings.inherit = false;
    draft.settings.excluded = vec!["robot".into()];
    draft.settings.pitch_mode = PitchMode::Inherit;
    draft.pitch = -4.0;
    let after = Voice::of_take(&draft.planned_take(&scene, &scene.lines[1], true));
    assert_eq!(after, draft.entry());
    assert_eq!(after.effects[0].id, "radio");
    Ok(())
}

#[test]
fn the_inherit_and_detach_actions_leave_the_rest_of_each_voice() -> Result<()> {
    let scene = voices();
    let mut bench = open(scene.clone(), FxScope::Takes(vec![2, 5]))?;
    let draft = draft(&mut bench);
    draft.settings.effects = vec![effect(EffectKind::Radio, "radio")];
    draft.pitch = 7.0;
    draft.settings.inherit = true;
    draft.action = BulkAction::Inherit;
    for line in [&scene.lines[1], &scene.lines[4]] {
        let after = draft.planned_take(&scene, line, true);
        assert_eq!(Voice::of_take(&after), Voice { inherit: true, ..Voice::of_take(&line.take) });
    }
    draft.action = BulkAction::Detach;
    let line = &scene.lines[4];
    let after = draft.planned_take(&scene, line, true);
    assert_eq!(after.voice_preset_id, None);
    let (pitch, effects) = voice::resolve(&scene, line, &after);
    assert_eq!((pitch, kinds(&effects)), sound(&scene, 5));
    assert_ne!(effects[0].id, "echo");
    Ok(())
}

#[test]
fn a_pitch_turns_into_a_removable_stage_once() -> Result<()> {
    let scene = voices();
    let mut bench = open(scene.clone(), FxScope::Role("A".into()))?;
    let draft = draft(&mut bench);
    let stages = |draft: &FxDraft| display(&scene, draft).iter().map(|item| (item.kind, item.parameters.semitones)).collect::<Vec<_>>();
    let expected = [(EffectKind::Pitch, Some(2.0)), (EffectKind::Robot, None)];
    assert_eq!(stages(draft), expected);
    // Changing another card leaves the pitch where it is.
    ensure_own(&scene, draft, false);
    assert_eq!((draft.pitch, kinds(&draft.settings.effects)), (2.0, vec![EffectKind::Robot]));
    assert_eq!(stages(draft), expected);
    for _ in 0..2 {
        ensure_own(&scene, draft, true);
        assert_eq!((draft.pitch, kinds(&draft.settings.effects)), (0.0, vec![EffectKind::Pitch, EffectKind::Robot]));
        assert_eq!(stages(draft), expected);
    }
    draft.settings.effects.remove(0);
    assert_eq!(stages(draft), expected[1..]);
    Ok(())
}

#[test]
fn a_linked_preset_becomes_a_private_variant_with_the_same_sound() -> Result<()> {
    let scene = voices();
    let mut bench = open(scene.clone(), FxScope::Takes(vec![5]))?;
    let draft = draft(&mut bench);
    assert_eq!(draft_chain(&scene, draft), (vec![effect(EffectKind::Echo, "echo")], Some(3.0)));
    ensure_own(&scene, draft, false);
    assert_eq!((draft.settings.preset.as_deref(), draft.settings.modified, draft.settings.use_preset_pitch), (Some("bot"), Some(true), false));
    assert_eq!((draft.pitch, kinds(&draft.settings.effects)), (3.0, vec![EffectKind::Echo]));
    let mut after = scene.clone();
    after.lines[4].take = draft.planned_take(&scene, &scene.lines[4], true);
    assert_eq!(sound(&after, 5), sound(&scene, 5));
    // From now on the library no longer changes it.
    after.voice_presets.get_mut("bot").expect("the preset").effects.clear();
    assert_eq!(sound(&after, 5), sound(&scene, 5));
    Ok(())
}

#[test]
fn a_preset_without_a_pitch_keeps_it_unset() -> Result<()> {
    let mut scene = voices();
    scene.voice_presets.get_mut("hall").expect("the preset").created_by = "Ann".into();
    let mut bench = open(scene.clone(), FxScope::Preset("hall".into()))?;
    let hall = draft(&mut bench);
    for _ in 0..2 {
        assert_eq!(kinds(&display(&scene, hall)), [EffectKind::Cave]);
        assert_eq!(draft_chain(&scene, hall).1, None);
        ensure_own(&scene, hall, true);
    }
    // One with a pitch gives it up only for the stage that replaces it.
    let mut bench = open(scene.clone(), FxScope::Preset("bot".into()))?;
    let bot = draft(&mut bench);
    assert_eq!(draft_chain(&scene, bot).1, Some(3.0));
    ensure_own(&scene, bot, true);
    assert_eq!((kinds(&bot.settings.effects), draft_chain(&scene, bot).1), (vec![EffectKind::Pitch, EffectKind::Echo], None));
    Ok(())
}

#[test]
fn the_voice_of_a_line_a_role_and_a_track_is_saved_as_one_edit() -> Result<()> {
    let mut free = tracks();
    free.voice_presets = voices().voice_presets;
    for (scene, scope) in [(voices(), FxScope::Takes(vec![2])), (voices(), FxScope::Role("A".into())), (free, FxScope::Track("a".into()))] {
        let mut bench = open(scene, scope.clone())?;
        // As the scene is written with its defaults filled in.
        let before = bench.app.scene.clone();
        own_chain(&mut bench, EffectKind::Radio);
        draft(&mut bench).pitch = -2.0;
        assert!(bench.app.fx_apply(false), "{scope:?}: {}", bench.toast());
        let scene = &bench.app.scene;
        let saved = match &scope {
            FxScope::Track(id) => {
                let (pitch, effects) = free::track_voice(scene, free::track(scene, id).context("the track")?);
                (pitch, kinds(&effects))
            }
            FxScope::Role(role) => {
                let (pitch, effects) = voice::role_voice(scene, role);
                (pitch, kinds(&effects))
            }
            _ => sound(scene, 2),
        };
        // The line still inherits the robot of its role.
        let expected = if matches!(scope, FxScope::Takes(_)) { vec![EffectKind::Robot, EffectKind::Radio] } else { vec![EffectKind::Radio] };
        assert_eq!(saved, (-2.0, expected), "{scope:?}");
        assert!(scope == FxScope::Track("a".into()) || sound(scene, 5) == sound(&before, 5));
        bench.undo();
        assert_eq!(bench.app.scene, before);
    }
    Ok(())
}

#[test]
fn several_lines_and_presets_are_saved_only_after_a_question() -> Result<()> {
    for scope in [FxScope::Takes(vec![2, 5]), FxScope::Preset("bot".into())] {
        let mut bench = open(voices(), scope.clone())?;
        let before = bench.app.scene.clone();
        own_chain(&mut bench, EffectKind::Radio);
        assert!(!bench.app.fx_apply(false));
        let prompt = bench.app.prompt.take().context("a question")?;
        assert_eq!(prompt.action, PromptAction::Fx(FxPrompt::Apply));
        assert_eq!(bench.app.scene, before, "Nothing is saved before the answer");
        bench.app.fx_prompt(FxPrompt::Apply, 0, String::new());
        assert!(bench.app.effect_draft.is_some() && bench.app.scene == before);
        bench.app.fx_prompt(FxPrompt::Apply, 1, String::new());
        assert!(bench.app.effect_draft.is_none() && bench.app.window == Window::None);
        assert!(sound(&bench.app.scene, 5).1.contains(&EffectKind::Radio), "{scope:?}");
        assert_eq!(sound(&bench.app.scene, 2).1.contains(&EffectKind::Radio), scope != FxScope::Preset("bot".into()));
        bench.undo();
        assert_eq!(bench.app.scene, before);
    }
    Ok(())
}

#[test]
fn a_voice_beyond_the_limits_is_refused() -> Result<()> {
    let mut free = tracks();
    free.voice_presets = voices().voice_presets;
    for (scene, scope) in [
        (voices(), FxScope::Takes(vec![2])),
        (voices(), FxScope::Takes(vec![2, 5])),
        (voices(), FxScope::Role("A".into())),
        (voices(), FxScope::Preset("bot".into())),
        (free, FxScope::Track("a".into())),
    ] {
        let mut bench = open(scene, scope.clone())?;
        let before = bench.app.scene.clone();
        own_chain(&mut bench, EffectKind::Cave);
        draft(&mut bench).settings.effects = (0..5).map(|_| Effect::new(EffectKind::Cave)).collect();
        assert!(!bench.app.fx_apply(true), "{scope:?}");
        assert!(!bench.toast().is_empty());
        assert_eq!(bench.app.scene, before);
        assert_eq!(draft(&mut bench).settings.effects.len(), 5, "The draft stays to be corrected");
    }
    Ok(())
}

#[test]
fn a_voice_whose_target_changed_hands_or_is_gone_is_refused() -> Result<()> {
    // Olga hosts; Ann, who had role A, loses it while its voice is open.
    let mut scene = voices();
    scene.role_claims.insert("A".into(), "Ann".into());
    let mut bench = Bench::new(scene, 20.0)?;
    let _host = bench.join()?;
    bench.app.open_effects(FxScope::Takes(vec![2]));
    own_chain(&mut bench, EffectKind::Radio);
    bench.app.scene.role_claims.insert("A".into(), "Olga".into());
    bench.app.scene.lines[1].take.recorded_by = Some("Olga".into());
    assert!(!bench.app.fx_apply(true));
    assert_eq!(bench.toast(), bench.tr("fx.owner"));
    assert_eq!(bench.app.session.queued_edits(), 0);

    let mut bench = open(voices(), FxScope::Preset("bot".into()))?;
    bench.app.scene.voice_presets.remove("bot");
    assert!(!bench.app.fx_apply(true));
    assert_eq!(bench.toast(), bench.tr("preset.missing"));

    let mut bench = open(tracks(), FxScope::Track("c".into()))?;
    bench.app.scene.tracks.pop();
    assert!(!bench.app.fx_apply(true));
    assert_eq!(bench.toast(), bench.tr("fx.invalid"));
    Ok(())
}

#[test]
fn effects_of_a_deleted_line_are_not_reported_as_saved() -> Result<()> {
    let mut bench = open(voices(), FxScope::Takes(vec![2]))?;
    own_chain(&mut bench, EffectKind::Radio);
    bench.app.scene.lines.remove(1);
    let saved = bench.app.fx_apply(true);
    assert!(!saved || !bench.toast().is_empty());
    Ok(())
}

#[test]
fn a_preset_is_linked_within_the_limits_of_every_line() -> Result<()> {
    let mut scene = voices();
    let caves = |count: usize| (0..count).map(|index| effect(EffectKind::Cave, &format!("cave-{index}"))).collect::<Vec<_>>();
    // Four heavy effects are the most; role A alone brings one more with it.
    scene.voice_presets.insert("caves".into(), preset("caves", "Caves", "Ann", caves(4), None));
    scene.role_effects.get_mut("A").expect("the role").effects = vec![effect(EffectKind::Monster, "monster")];
    let mut bench = open(scene.clone(), FxScope::Takes(vec![5, 2]))?;
    let before = draft(&mut bench).entry();
    assert_eq!(draft(&mut bench).use_preset(&scene, "caves"), Err("fx.limit"));
    assert_eq!(draft(&mut bench).entry(), before);
    let mut bench = open(scene.clone(), FxScope::Takes(vec![5]))?;
    assert_eq!(draft(&mut bench).use_preset(&scene, "caves"), Ok(()));
    let entry = draft(&mut bench).entry();
    assert_eq!((entry.preset.as_deref(), entry.modified, entry.effects.len()), (Some("caves"), Some(false), 0));
    assert!(bench.app.fx_apply(true));
    assert_eq!(sound(&bench.app.scene, 5).1, [EffectKind::Cave; 4]);
    // A preset that is gone or belongs to a role changes nothing.
    let mut bench = open(voices(), FxScope::Takes(vec![5]))?;
    assert_eq!(draft(&mut bench).use_preset(&voices(), "gone"), Ok(()));
    assert!(!draft(&mut bench).dirty());
    Ok(())
}

#[test]
fn detaching_keeps_the_sound_of_a_line_a_role_and_a_track() -> Result<()> {
    let linked = Chain { voice_preset_id: Some("bot".into()), use_preset_pitch: true, preset_modified: Some(false), ..Chain::default() };
    let mut dubbed = voices();
    dubbed.role_effects.insert("A".into(), linked.clone());
    let mut free = tracks();
    free.voice_presets = voices().voice_presets;
    free.tracks[0].voice = linked;
    for (scene, scope) in [(voices(), FxScope::Takes(vec![5])), (dubbed, FxScope::Role("A".into())), (free, FxScope::Track("a".into()))] {
        let mut bench = open(scene.clone(), scope.clone())?;
        let draft = draft(&mut bench);
        draft.detach(&scene);
        assert_eq!((draft.settings.preset.clone(), draft.settings.modified, draft.settings.use_preset_pitch), (None, Some(true), false), "{scope:?}");
        assert_eq!((draft.pitch, kinds(&draft.settings.effects)), (3.0, vec![EffectKind::Echo]), "{scope:?}");
    }
    let mut bench = open(voices(), FxScope::Takes(vec![2, 5]))?;
    draft(&mut bench).detach(&voices());
    assert!(draft(&mut bench).action == BulkAction::Detach);
    Ok(())
}

#[test]
fn closing_with_changes_saves_discards_or_goes_on() -> Result<()> {
    // Without changes nothing is asked.
    let mut bench = open(voices(), FxScope::Takes(vec![2]))?;
    bench.app.fx_request_close(None);
    assert!(bench.app.prompt.is_none() && bench.app.effect_draft.is_none() && bench.app.window == Window::None);
    for (answer, saved, open_scope) in [(0, false, Some(FxScope::Takes(vec![2]))), (1, true, Some(FxScope::Role("A".into()))), (2, false, Some(FxScope::Role("A".into())))] {
        let mut bench = open(voices(), FxScope::Takes(vec![2]))?;
        own_chain(&mut bench, EffectKind::Radio);
        bench.app.fx_request_close(Some(FxScope::Role("A".into())));
        let prompt = bench.app.prompt.take().context("a question")?;
        assert!(bench.app.effect_draft.is_some());
        bench.app.answer(prompt, answer == 1, answer == 2);
        assert_eq!(sound(&bench.app.scene, 2).1.contains(&EffectKind::Radio), saved);
        assert_eq!(bench.app.effect_draft.as_ref().map(|draft| draft.scope.clone()), open_scope);
        assert_eq!(draft(&mut bench).dirty(), answer == 0);
    }
    // A voice that cannot be saved keeps the workspace open.
    let mut bench = open(voices(), FxScope::Takes(vec![2]))?;
    draft(&mut bench).settings.effects = (0..5).map(|_| Effect::new(EffectKind::Cave)).collect();
    bench.app.fx_prompt(FxPrompt::Close(None), 1, String::new());
    assert!(bench.app.effect_draft.is_some());
    Ok(())
}

#[test]
fn a_voice_saved_as_a_preset_is_linked_to_it() -> Result<()> {
    let mut bench = open(voices(), FxScope::Takes(vec![2]))?;
    own_chain(&mut bench, EffectKind::Radio);
    for (choice, name) in [(0, "Walkie"), (1, "B")] {
        bench.app.fx_prompt(FxPrompt::SaveAs, choice, name.into());
        assert_eq!(bench.app.scene.voice_presets.len(), 2);
    }
    assert_eq!(bench.toast(), bench.tr("preset.roleName"), "B is a role");
    bench.app.fx_prompt(FxPrompt::SaveAs, 1, " Walkie ".into());
    bench.rest();
    let created = bench.app.scene.voice_presets.values().find(|preset| preset.name == "Walkie").context("the preset")?.clone();
    assert_eq!((kinds(&created.effects), created.pitch), (vec![EffectKind::Radio], Some(1.0)));
    assert_eq!(draft(&mut bench).settings.preset.as_deref(), Some(created.id.as_str()));
    assert!(bench.app.fx_apply(true));
    assert_eq!(sound(&bench.app.scene, 2), (1.0, vec![EffectKind::Robot, EffectKind::Radio]));
    Ok(())
}

#[test]
fn a_changed_source_preset_reaches_its_lines_and_the_draft_again() -> Result<()> {
    let mut scene = voices();
    record(&mut scene, 1);
    voice::link(&mut scene.lines[0].take, "bot", false);
    let mut bench = open(scene, FxScope::Takes(vec![5]))?;
    own_chain(&mut bench, EffectKind::Radio);
    assert_eq!(draft(&mut bench).settings.modified, Some(true));
    bench.app.fx_prompt(FxPrompt::UpdateSource("bot".into()), 1, String::new());
    bench.rest();
    let bot = &bench.app.scene.voice_presets["bot"];
    assert_eq!((kinds(&bot.effects), bot.pitch, bot.revision), (vec![EffectKind::Radio], Some(3.0), 2));
    assert_eq!(sound(&bench.app.scene, 1).1.last(), Some(&EffectKind::Radio), "Another line of the preset");
    let entry = draft(&mut bench).entry();
    assert_eq!((entry.preset.as_deref(), entry.modified), (Some("bot"), Some(false)));
    Ok(())
}

#[test]
fn a_deleted_preset_leaves_its_sound_to_the_open_voice() -> Result<()> {
    let mut bench = open(voices(), FxScope::Takes(vec![5]))?;
    bench.app.fx_prompt(FxPrompt::Delete("bot".into()), 1, String::new());
    bench.rest();
    assert!(!bench.app.scene.voice_presets.contains_key("bot"));
    let open = draft(&mut bench);
    assert_eq!((open.pitch, kinds(&open.settings.effects), open.settings.preset.clone(), open.library.clone()), (3.0, vec![EffectKind::Echo], None, None));
    assert!(!open.dirty(), "The person changed nothing");
    assert_eq!(sound(&bench.app.scene, 5), (3.0, vec![EffectKind::Echo]));
    // The workspace of the preset itself closes.
    let mut bench = Bench::new(voices(), 20.0)?;
    bench.app.open_effects(FxScope::Preset("bot".into()));
    bench.app.fx_prompt(FxPrompt::Delete("bot".into()), 1, String::new());
    assert!(bench.app.effect_draft.is_none() && bench.app.window == Window::None);
    // Renaming takes no name of a role.
    let mut bench = Bench::new(voices(), 20.0)?;
    bench.app.fx_prompt(FxPrompt::Rename("bot".into()), 1, "A".into());
    assert_eq!(bench.app.scene.voice_presets["bot"].name, "Bot");
    bench.app.fx_prompt(FxPrompt::Rename("bot".into()), 1, " Droid ".into());
    assert_eq!(bench.app.scene.voice_presets["bot"].name, "Droid");
    Ok(())
}

#[test]
fn only_voices_one_may_change_are_opened() -> Result<()> {
    let mut scene = voices();
    scene.role_claims.insert("A".into(), "Ann".into());
    scene.role_claims.insert("B".into(), "Olga".into());
    scene.lines[4].take.recorded_by = Some("Olga".into());
    let own_role = Preset { role: Some("A".into()), ..preset("role-a", "A", "Ann", Vec::new(), None) };
    scene.voice_presets.insert("role-a".into(), own_role);
    let mut bench = Bench::new(scene, 20.0)?;
    let _host = bench.join()?;
    let mut opened = |scope: FxScope| {
        bench.app.effect_draft = None;
        bench.app.window = Window::None;
        bench.app.overlays.toast = None;
        bench.app.open_effects(scope);
        assert_eq!(bench.app.window == Window::Effects, bench.app.effect_draft.is_some());
        let lang = bench.app.prefs.locale;
        let toast = bench.toast();
        let key = ["fx.owner", "preset.owner", "fx.busy"].into_iter().find(|key| toast == lang.tr(key));
        bench.app.effect_draft.as_ref().map(|draft| draft.scope.clone()).ok_or(key.unwrap_or_default())
    };
    assert_eq!(opened(FxScope::Role("A".into())), Ok(FxScope::Role("A".into())));
    assert_eq!(opened(FxScope::Role("B".into())), Err("fx.owner"));
    assert_eq!(opened(FxScope::Role("C".into())), Err("fx.owner"), "Nobody's role");
    assert_eq!(opened(FxScope::Takes(vec![5, 2])), Ok(FxScope::Takes(vec![2])), "Olga's line is left out");
    assert_eq!(opened(FxScope::Takes(vec![5])), Err("fx.owner"));
    assert_eq!(opened(FxScope::Preset("bot".into())), Ok(FxScope::Preset("bot".into())));
    assert_eq!(opened(FxScope::Preset("hall".into())), Err("preset.owner"));
    assert_eq!(opened(FxScope::Preset("role-a".into())), Ok(FxScope::Role("A".into())), "The preset of a role is the role's voice");
    // A question on screen comes first.
    bench.app.effect_draft = None;
    bench.app.ask(Prompt::confirm("Sure?".into(), PromptAction::RandomCast));
    bench.app.open_effects(FxScope::Role("A".into()));
    assert!(bench.app.effect_draft.is_none());
    assert_eq!(bench.toast(), bench.tr("fx.busy"));

    let mut scene = tracks();
    scene.tracks[1].claimed_by = Some("Olga".into());
    scene.tracks[2].deleted = Some(1);
    let mut bench = Bench::new(scene, 20.0)?;
    let _host = bench.join()?;
    for (track, allowed) in [("a", true), ("b", false), ("c", false)] {
        bench.app.effect_draft = None;
        bench.app.open_effects(FxScope::Track(track.into()));
        assert_eq!(bench.app.effect_draft.is_some(), allowed, "{track}");
    }
    Ok(())
}

#[test]
fn a_dropped_card_lands_next_to_the_nearest_one() {
    let card = |x: f32, y: f32| Rect::from_min_size(Pos2::new(x, y), Vec2::new(100.0, 40.0));
    let column = [card(0.0, 0.0), card(0.0, 60.0), card(0.0, 120.0)];
    for (y, slot) in [(-30.0, 0), (10.0, 0), (30.0, 1), (45.0, 1), (55.0, 1), (70.0, 1), (90.0, 2), (150.0, 3), (400.0, 3)] {
        assert_eq!(drop_slot(&column, Pos2::new(50.0, y), 1), slot, "at {y}");
    }
    // Two rows of two and one card below.
    let grid = [card(0.0, 0.0), card(120.0, 0.0), card(0.0, 60.0), card(120.0, 60.0), card(0.0, 120.0)];
    for (x, y, slot) in [(20.0, 20.0, 0), (80.0, 20.0, 1), (115.0, 20.0, 1), (200.0, 20.0, 2), (20.0, 80.0, 2), (80.0, 80.0, 3), (300.0, 80.0, 4), (20.0, 130.0, 4), (90.0, 130.0, 5)] {
        assert_eq!(drop_slot(&grid, Pos2::new(x, y), 2), slot, "at {x}, {y}");
    }
    assert_eq!(drop_slot(&[], Pos2::ZERO, 3), 0);
}

#[test]
fn cards_change_the_chain_in_the_order_shown() -> Result<()> {
    use EffectKind::{Echo, Pitch, Radio, Robot};
    let mut bench = open(voices(), FxScope::Role("A".into()))?;
    let chain = |bench: &mut Bench| {
        let scene = bench.app.scene.clone();
        kinds(&display(&scene, draft(bench)))
    };
    let lang = bench.app.prefs.locale;
    let name = |kind| effect_name(lang, kind);
    bench.click_button(name(Echo));
    bench.pause();
    bench.click_button(name(Radio));
    assert_eq!(chain(&mut bench), [Pitch, Robot, Echo, Radio]);
    // The first card dropped behind the third.
    let grip = |bench: &Bench, kind| bench.find(Role::Button, &format!("{} · {}", lang.tr("fx.drag"), name(kind)));
    let (from, onto) = (grip(&bench, Pitch).center(), grip(&bench, Echo).center());
    bench.pause();
    bench.drag(from, onto + Vec2::new(130.0, 10.0));
    assert_eq!(chain(&mut bench), [Robot, Echo, Pitch, Radio]);
    assert_eq!(bench.toast(), lang.tf("fx.layout.moved", &[("n", &3)]));
    // An effect dragged out of the palette goes where it is dropped.
    let (from, onto) = (bench.find(Role::Button, name(EffectKind::Cave)).center(), grip(&bench, Robot).center());
    bench.pause();
    bench.drag(from, onto);
    assert_eq!(chain(&mut bench), [EffectKind::Cave, Robot, Echo, Pitch, Radio]);
    bench.pause();
    bench.click_button(&format!("{} · {}", lang.tr("fx.remove"), name(Robot)));
    assert_eq!(chain(&mut bench), [EffectKind::Cave, Echo, Pitch, Radio]);
    bench.pause();
    bench.click(bench.find(Role::CheckBox, &format!("{} · {}", lang.tr("fx.enabled"), name(Radio))).center());
    let off: Vec<bool> = draft(&mut bench).settings.effects.iter().map(|item| item.enabled).collect();
    assert_eq!(off, [true, true, true, false]);
    // The pitch that was the role's own is worth the same as a card.
    let (pitch, effects) = {
        let draft = draft(&mut bench);
        (draft.pitch, draft.settings.effects.iter().find(|item| item.kind == Pitch).and_then(|item| item.parameters.semitones))
    };
    assert_eq!((pitch, effects), (0.0, Some(2.0)));
    Ok(())
}

/// Writes the recording of a line as it is stored: a second of a quiet tone.
fn sounding(bench: &Bench, asset: &str) -> Result<()> {
    let path = bench.app.store.path(asset)?;
    fs::create_dir_all(path.parent().context("a folder")?)?;
    let spec = hound::WavSpec { channels: 1, sample_rate: 48_000, bits_per_sample: 16, sample_format: hound::SampleFormat::Int };
    let mut writer = hound::WavWriter::create(path, spec)?;
    for index in 0..48_000_i32 {
        writer.write_sample(((index % 100 - 50) * 100) as i16)?;
    }
    writer.finalize()?;
    Ok(())
}

/// Draws frames until the preview is as wanted or `limit` has passed.
fn wait(bench: &mut Bench, limit: Duration, wanted: impl Fn(&FxPreview) -> bool) -> bool {
    let start = Instant::now();
    while start.elapsed() < limit {
        bench.app.process_events();
        bench.rest();
        if wanted(&draft(bench).preview) {
            return true;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    false
}

#[test]
fn the_preview_is_rendered_once_for_a_change() -> Result<()> {
    let mut bench = Bench::new(voices(), 20.0)?;
    sounding(&bench, "recordings/2.wav")?;
    bench.app.open_effects(FxScope::Takes(vec![2]));
    let limit = Duration::from_secs(10);
    assert!(wait(&mut bench, limit, |preview| preview.mixer.is_some()));
    assert_eq!((draft(&mut bench).preview.serial, draft(&mut bench).status), (1, "fx.ready"));
    assert!((draft(&mut bench).preview.length - 1.0).abs() < 0.2, "{}", draft(&mut bench).preview.length);
    assert!(bench.enabled(Role::Button, bench.tr("fx.play")));
    bench.rest();
    assert_eq!(draft(&mut bench).preview.serial, 1, "Nothing changed");
    // Several changes in a row, as a slider makes them.
    for pitch in [2.0, 3.0, 4.0] {
        draft(&mut bench).pitch = pitch;
        bench.frame(Vec::new());
    }
    assert!(draft(&mut bench).preview.serial <= 2);
    assert!(wait(&mut bench, limit, |preview| preview.serial > 1 && !preview.pending));
    let serial = draft(&mut bench).preview.serial;
    // What an earlier change was worth no longer matters.
    bench.app.fx_preview_ready(serial - 1, Err(anyhow::anyhow!("late")));
    assert!(draft(&mut bench).preview.mixer.is_some());
    assert_eq!(draft(&mut bench).status, "fx.ready");
    // A voice beyond the limits is not rendered.
    draft(&mut bench).pitch = 13.0;
    bench.rest();
    assert_eq!((draft(&mut bench).status, draft(&mut bench).preview.serial), ("fx.limit", serial));
    assert!(!bench.enabled(Role::Button, bench.tr("fx.play")));
    Ok(())
}

#[test]
fn a_missing_recording_is_reported_by_the_preview() -> Result<()> {
    let mut bench = open(voices(), FxScope::Takes(vec![2]))?;
    assert!(wait(&mut bench, Duration::from_secs(10), |preview| preview.serial == 1 && !preview.pending));
    assert_eq!(draft(&mut bench).status, "fx.processingError");
    assert!(!bench.enabled(Role::Button, bench.tr("fx.play")));
    Ok(())
}

#[test]
fn choosing_the_same_sample_again_can_still_be_played() -> Result<()> {
    let mut bench = Bench::new(voices(), 20.0)?;
    sounding(&bench, "recordings/2.wav")?;
    bench.app.open_effects(FxScope::Takes(vec![2]));
    assert!(wait(&mut bench, Duration::from_secs(10), |preview| preview.mixer.is_some()));
    bench.choose(bench.tr("fx.sample"), "#3 · Line 2");
    assert!(wait(&mut bench, Duration::from_secs(10), |preview| preview.mixer.is_some()));
    assert!(bench.enabled(Role::Button, bench.tr("fx.play")));
    Ok(())
}

/// Every text painted in the last frame.
fn painted(bench: &Bench) -> Vec<String> {
    let mut texts: Vec<String> = bench.output.shapes.iter().filter_map(|clipped| match &clipped.shape { egui::Shape::Text(text) => Some(text.galley.text().to_owned()), _ => None }).collect();
    texts.sort();
    texts
}

#[test]
fn the_signal_flow_of_a_track_is_the_same_for_every_clip() -> Result<()> {
    let mut scene = tracks();
    scene.lines = dub().lines.into_iter().map(|line| Line { take: Take::default(), ..line }).collect();
    scene.tracks[0].voice = Chain { effects: vec![effect(EffectKind::Robot, "robot")], preset_modified: Some(true), ..Chain::default() };
    scene.tracks[0].name = "Narrator".into();
    let mut bench = open(scene, FxScope::Track("a".into()))?;
    let robot = effect_name(bench.app.prefs.locale, EffectKind::Robot);
    let shown = |bench: &mut Bench, sample: u64| {
        draft(bench).sample = Some(sample);
        bench.rest();
        painted(bench).iter().filter(|text| *text == robot).count()
    };
    let first = shown(&mut bench, 0);
    assert_eq!(first, 3, "On its card, in the flow and among the effects to add");
    assert_eq!(shown(&mut bench, 1), first);
    Ok(())
}
