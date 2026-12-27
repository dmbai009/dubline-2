//! Scenario tests: workflow.
//!
//! The editing rules, undo and redo, takes, voice chains, leveling, subtitles and packs,
//! driven through the public interfaces a single player and a room host share.
use crate::editor::{self, Patch, PresetOp, SceneOp, track_order};
use crate::model::{Chain, EditorMode, Effect, EffectKind, Line, PitchMode, Preset, Scene, Take};
use crate::room::{Edit, Error, State};
use crate::voice;
use anyhow::{Context, Result};

fn scene() -> Scene {
    let mut scene = Scene::new("Scene".into());
    scene.roles = vec!["Hero".into(), "Friend".into()];
    for (id, role, start) in [(1, "Hero", 1.0), (2, "Friend", 3.0), (3, "Hero", 5.0), (4, "Friend", 7.0)] {
        scene.lines.push(Line { id, character: role.into(), caption: format!("Line {id}"), start, end: start + 1.5, ..Line::default() });
    }
    scene
}

fn take(name: &str) -> Take {
    Take { asset: Some(format!("recordings/{name}.wav")), id: Some(name.into()), recorded_by: Some("Ann".into()), duration: Some(1.5), ..Take::default() }
}

/// A room of one in Edit mode, as a single player edits.
fn editing() -> Result<State> {
    let mut state = State::new("Ann".into(), scene(), Vec::new());
    state.edit("Ann", Edit::SetEditMode(true), true)?;
    Ok(state)
}

fn line(state: &State, id: u64) -> Line {
    state.scene().lines.iter().find(|line| line.id == id).cloned().expect("line")
}

fn ids(lines: &[Line]) -> Vec<u64> {
    lines.iter().map(|line| line.id).collect()
}

fn patch(state: &State, id: u64, change: impl FnOnce(&mut editor::Fields)) -> Patch {
    let current = line(state, id);
    let mut patch = Patch::line(&current, &current);
    change(&mut patch.value);
    patch
}

fn refusal(result: Result<()>) -> String {
    format!("{:#}", result.expect_err("the edit is refused"))
}

#[test]
fn parity_editor_merges_text_and_timing_but_rejects_conflicting_bases() -> Result<()> {
    let mut state = editing()?;
    let text = patch(&state, 1, |v| v.caption = "New".into());
    let move_start = patch(&state, 1, |v| v.start += 0.25);
    let move_end = patch(&state, 1, |v| v.end += 0.25);
    let reassign = patch(&state, 1, |v| v.character = "Friend".into());
    state.edit("Bob", Edit::PatchLines(vec![move_start]), true)?;
    state.edit("Ann", Edit::ProtectTimings(true), true)?;
    state.edit("Ann", Edit::PatchLines(vec![text]), true)?;
    assert_eq!((line(&state, 1).caption.as_str(), line(&state, 1).start), ("New", 1.25));
    state.edit("Ann", Edit::ProtectTimings(false), true)?;
    let unaffected = patch(&state, 2, |v| v.caption = "Should roll back".into());
    let before = state.scene().clone();
    for stale in [move_end, reassign] {
        assert!(state.edit("Bob", Edit::PatchLines(vec![unaffected.clone(), stale]), true).is_err());
        assert_eq!(state.scene(), &before);
    }
    let text = patch(&state, 1, |v| v.caption = "Latest".into());
    let move_end = patch(&state, 1, |v| v.end += 0.25);
    state.edit("Ann", Edit::PatchLines(vec![text]), true)?;
    state.edit("Bob", Edit::PatchLines(vec![move_end]), true)?;
    assert_eq!((line(&state, 1).caption.as_str(), line(&state, 1).end), ("Latest", 2.75));
    Ok(())
}

#[test]
fn timing_protection_blocks_moves_creation_and_deletion_but_not_text_or_roles() -> Result<()> {
    let mut state = editing()?;
    state.edit("Ann", Edit::ProtectTimings(true), true)?;
    let before = (state.scene().clone(), state.trash().to_vec());
    let moved = patch(&state, 1, |value| value.start += 0.2);
    let text = patch(&state, 3, |value| value.caption = "Allowed".into());
    // One retimed line refuses the whole batch.
    assert!(refusal(state.edit("Ann", Edit::PatchLines(vec![text.clone(), moved]), true)).contains("Timings are protected"));
    let created = SceneOp::CreateLine(Line { character: "Hero".into(), start: 9.0, end: 10.0, ..Line::default() });
    for op in [created, SceneOp::DeleteLines(vec![1]), SceneOp::DeleteTrack { role: "Hero".into(), transfer: None }] {
        assert!(refusal(state.edit("Ann", Edit::Scene(op), true)).contains("Timings are protected"));
    }
    assert_eq!((state.scene(), state.trash()), (&before.0, &before.1[..]));
    // Text and vertical moves keep every time.
    let recast = patch(&state, 3, |value| {
        value.caption = "Allowed".into();
        value.character = "Friend".into();
    });
    state.edit("Ann", Edit::PatchLines(vec![recast]), true)?;
    state.edit("Ann", Edit::Scene(SceneOp::DeleteTrack { role: "Friend".into(), transfer: Some("Hero".into()) }), true)?;
    assert!(state.scene().lines.iter().all(|line| line.character == "Hero"));
    assert_eq!(
        state.scene().lines.iter().map(|line| (line.id, line.start, line.end)).collect::<Vec<_>>(),
        before.0.lines.iter().map(|line| (line.id, line.start, line.end)).collect::<Vec<_>>()
    );
    // A guest who owns a line is held to the same lock through a full line update.
    state.edit("Bob", Edit::ClaimRole { role: "Hero".into(), release: false }, false)?;
    let current = line(&state, 2);
    let retimed = Line { start: current.start + 1.0, end: current.end + 1.0, ..current.clone() };
    assert!(refusal(state.edit("Bob", Edit::UpdateLine { expected: current, line: retimed }, false)).contains("locked"));
    Ok(())
}

#[test]
fn undo_cannot_bypass_timing_protection_and_keeps_the_refused_step() -> Result<()> {
    let mut state = editing()?;
    let created = SceneOp::CreateLine(Line { character: "Hero".into(), caption: "Keep while protected".into(), start: 9.0, end: 10.0, ..Line::default() });
    state.edit("Ann", Edit::Scene(created), true)?;
    // A moderator locks the timings; Ann's undo would delete her line.
    state.edit("Mod", Edit::ProtectTimings(true), true)?;
    assert!(refusal(state.edit("Ann", Edit::UndoCaptionEdit, true)).contains("Timings are protected"));
    assert!(state.scene().lines.iter().any(|line| line.id == 5) && state.can_undo("Ann"), "The refused undo stays available");
    state.edit("Mod", Edit::ProtectTimings(false), true)?;
    state.edit("Ann", Edit::UndoCaptionEdit, true)?;
    assert!(!state.scene().lines.iter().any(|line| line.id == 5));
    // Redo is held to the same rule, and so are undone moves; captions still undo.
    state.edit("Mod", Edit::ProtectTimings(true), true)?;
    assert!(refusal(state.edit("Ann", Edit::Redo, true)).contains("Timings are protected"));
    state.edit("Mod", Edit::ProtectTimings(false), true)?;
    state.edit("Ann", Edit::PatchLines(vec![patch(&state, 1, |value| value.end += 1.0)]), true)?;
    state.edit("Ann", Edit::PatchLines(vec![patch(&state, 2, |value| value.caption = "New".into())]), true)?;
    state.edit("Mod", Edit::ProtectTimings(true), true)?;
    state.edit("Ann", Edit::UndoCaptionEdit, true)?;
    assert_eq!(line(&state, 2).caption, "Line 2");
    assert!(refusal(state.edit("Ann", Edit::UndoCaptionEdit, true)).contains("Timings are protected"));
    assert_eq!(line(&state, 1).end, 3.5);
    // The author who locked the timings undoes the lock itself.
    state.edit("Mod", Edit::UndoCaptionEdit, true)?;
    assert!(!state.scene().protect_timings);
    Ok(())
}

#[test]
fn line_patches_keep_a_minimum_length_and_move_recordings_with_the_line() -> Result<()> {
    let mut state = editing()?;
    let mut recorded = line(&state, 1);
    recorded.take = Take { audio_start: Some(0.75), recorded_start: Some(0.5), ..take("current") };
    recorded.take_history = vec![Take { audio_start: Some(0.9), ..take("older") }];
    state.edit("Ann", Edit::UpdateLine { expected: line(&state, 1), line: recorded }, true)?;
    // A move shifts every recording of the line; a resize leaves them where they are.
    state.edit("Ann", Edit::PatchLines(vec![patch(&state, 1, |value| {
        value.start += 2.0;
        value.end += 2.0;
    })]), true)?;
    let moved = line(&state, 1);
    assert_eq!((moved.start, moved.take.audio_start, moved.take.recorded_start, moved.take_history[0].audio_start), (3.0, Some(2.75), Some(2.5), Some(2.9)));
    state.edit("Ann", Edit::PatchLines(vec![patch(&state, 1, |value| value.start += 0.5)]), true)?;
    assert_eq!(line(&state, 1).take.audio_start, Some(2.75));
    // Exactly 100 ms is long enough, 99 ms is not; times stay inside the scene.
    state.edit("Ann", Edit::PatchLines(vec![patch(&state, 2, |value| value.end = value.start + 0.1)]), true)?;
    for change in [
        (|value: &mut editor::Fields| value.end = value.start + 0.099) as fn(&mut editor::Fields),
        |value| value.start = value.end + 1.0,
        |value| value.start = -0.001,
        |value| value.end = crate::model::MAX_DURATION + 1.0,
        |value| value.character = String::new(),
    ] {
        let before = state.scene().clone();
        assert!(state.edit("Ann", Edit::PatchLines(vec![patch(&state, 3, change)]), true).is_err());
        assert_eq!(state.scene(), &before);
    }
    // An imported cue shorter than the minimum keeps its length when it moves or changes text.
    state.edit("Ann", Edit::ImportLines(vec![Line { character: "Hero".into(), caption: "Hm".into(), start: 9.0, end: 9.05, ..Line::default() }]), true)?;
    state.edit("Ann", Edit::PatchLines(vec![patch(&state, 5, |value| {
        value.start += 1.0;
        value.end += 1.0;
        value.caption = "Hmm".into();
    })]), true)?;
    assert!((line(&state, 5).end - line(&state, 5).start - 0.05).abs() < 1e-9);
    assert!(state.edit("Ann", Edit::PatchLines(vec![patch(&state, 5, |value| value.end -= 0.01)]), true).is_err());
    // The same line twice, an unknown line and Dub mode are refused.
    let twice = patch(&state, 4, |value| value.caption = "x".into());
    assert!(refusal(state.edit("Ann", Edit::PatchLines(vec![twice.clone(), twice.clone()]), true)).contains("only once"));
    let mut unknown = twice.clone();
    unknown.id = 99;
    assert!(state.edit("Ann", Edit::PatchLines(vec![unknown]), true).is_err());
    state.edit("Ann", Edit::SetEditMode(false), true)?;
    assert!(refusal(state.edit("Ann", Edit::PatchLines(vec![twice]), true)).contains("Edit mode"));
    Ok(())
}

#[test]
fn moving_lines_to_another_role_keeps_their_takes_and_releases_their_claims() -> Result<()> {
    let mut state = State::new("Ann".into(), scene(), Vec::new());
    let mut recorded = line(&state, 1);
    recorded.claimed_by = Some("Ann".into());
    recorded.take = Take { volume: 0.4, pan: -0.7, pitch: 2.0, trim_start: Some(0.1), trim_end: Some(1.2), ..take("kept") };
    state.edit("Ann", Edit::UpdateLine { expected: line(&state, 1), line: recorded.clone() }, true)?;
    // Dub mode: the host reassigns a recorded line to a role that does not exist yet.
    state.edit("Ann", Edit::Scene(SceneOp::SetCharacter { ids: vec![1], character: "Narrator".into() }), true)?;
    let moved = line(&state, 1);
    assert_eq!(moved, Line { character: "Narrator".into(), claimed_by: None, ..recorded });
    assert_eq!(track_order(state.scene()), ["Hero", "Friend", "Narrator"]);
    // A guest may move only lines they own.
    assert!(state.edit("Bob", Edit::Scene(SceneOp::SetCharacter { ids: vec![2], character: "Hero".into() }), false).is_err());
    // Nothing to move is an error, not an empty undo step.
    assert!(refusal(state.edit("Ann", Edit::Scene(SceneOp::SetCharacter { ids: vec![1], character: "Narrator".into() }), true)).contains("Nothing to move"));
    state.edit("Ann", Edit::UndoCaptionEdit, true)?;
    assert_eq!(line(&state, 1).character, "Hero");
    assert_eq!(state.scene().roles, ["Hero", "Friend"]);
    Ok(())
}

#[test]
fn track_transfer_keeps_every_take_field_and_undoes_in_one_step() -> Result<()> {
    let mut state = editing()?;
    for id in [1, 3] {
        let mut recorded = line(&state, id);
        recorded.claimed_by = Some("Ann".into());
        recorded.take = Take { volume: 0.4, pan: -0.7, effect: "radio".into(), effect_amount: 0.3, pitch: 2.0, trim_enabled: false, audio_start: Some(recorded.start - 0.25), ..take(&format!("t{id}")) };
        recorded.take_history = vec![take(&format!("old{id}"))];
        state.edit("Ann", Edit::UpdateLine { expected: line(&state, id), line: recorded }, true)?;
    }
    state.edit("Ann", Edit::ClaimRole { role: "Friend".into(), release: false }, true)?;
    let initial = state.scene().clone();
    state.edit("Ann", Edit::Scene(SceneOp::DeleteTrack { role: "Hero".into(), transfer: Some("Friend".into()) }), true)?;
    assert_eq!(state.scene().roles, ["Friend"]);
    assert_eq!(state.scene().role_claims.get("Friend").map(String::as_str), Some("Ann"), "The destination keeps its owner");
    for old in initial.lines.iter().filter(|line| line.character == "Hero") {
        assert_eq!(line(&state, old.id), Line { character: "Friend".into(), claimed_by: None, ..old.clone() });
    }
    assert!(state.trash().is_empty());
    state.edit("Ann", Edit::UndoCaptionEdit, true)?;
    assert_eq!(state.scene(), &initial);
    // A transfer to a new role creates it; to itself is refused.
    state.edit("Ann", Edit::Scene(SceneOp::DeleteTrack { role: "Hero".into(), transfer: Some("Villain".into()) }), true)?;
    assert_eq!(track_order(state.scene()), ["Friend", "Villain"]);
    assert!(refusal(state.edit("Ann", Edit::Scene(SceneOp::DeleteTrack { role: "Friend".into(), transfer: Some("Friend".into()) }), true)).contains("another role"));
    Ok(())
}

#[test]
fn deleted_tracks_wait_in_the_trash_with_their_takes() -> Result<()> {
    let mut state = editing()?;
    let mut recorded = line(&state, 1);
    recorded.take = take("hero");
    state.edit("Ann", Edit::UpdateLine { expected: line(&state, 1), line: recorded.clone() }, true)?;
    state.edit("Ann", Edit::Scene(SceneOp::AddTrack("Empty".into())), true)?;
    // An empty track leaves and comes back to its place in the order.
    state.edit("Ann", Edit::Scene(SceneOp::MoveTrack { role: "Empty".into(), index: 1 }), true)?;
    let ordered = state.scene().roles.clone();
    state.edit("Ann", Edit::Scene(SceneOp::DeleteTrack { role: "Empty".into(), transfer: None }), true)?;
    assert_eq!(state.scene().roles, ["Hero", "Friend"]);
    state.edit("Ann", Edit::UndoCaptionEdit, true)?;
    assert_eq!(state.scene().roles, ordered);
    // A track with lines goes to the trash, takes included; restoring brings the role back.
    let before = state.scene().clone();
    state.edit("Ann", Edit::Scene(SceneOp::DeleteTrack { role: "Hero".into(), transfer: None }), true)?;
    assert_eq!(ids(state.trash()), [1, 3]);
    assert!(!track_order(state.scene()).contains(&"Hero".to_owned()));
    assert_eq!(state.trash()[0], recorded);
    assert!(state.scene().asset_refs().is_empty() && state.undo_assets().contains("recordings/hero.wav"));
    state.edit("Ann", Edit::Scene(SceneOp::RestoreLines(vec![1, 3])), true)?;
    assert!(state.trash().is_empty() && line(&state, 1) == recorded);
    assert!(track_order(state.scene()).contains(&"Hero".to_owned()));
    // Undoing the restore and then the deletion gives the original order back.
    state.edit("Ann", Edit::UndoCaptionEdit, true)?;
    state.edit("Ann", Edit::UndoCaptionEdit, true)?;
    assert_eq!(state.scene(), &before);
    Ok(())
}

#[test]
fn a_deletion_whose_lines_someone_purged_is_not_half_undone() -> Result<()> {
    let mut state = editing()?;
    state.edit("Ann", Edit::Scene(SceneOp::DeleteTrack { role: "Hero".into(), transfer: None }), true)?;
    // The host empties the trash; Ann's undo would bring back an empty ghost track.
    state.edit("Host", Edit::Scene(SceneOp::PurgeLines(vec![1, 3])), true)?;
    let purged = state.scene().clone();
    assert!(state.edit("Ann", Edit::UndoCaptionEdit, true).is_err_and(|error| Error::find(&error) == Some(&Error::Conflict)));
    assert_eq!(state.scene(), &purged);
    assert!(state.trash().is_empty() && !track_order(state.scene()).contains(&"Hero".to_owned()));
    // Only the host purges.
    state.edit("Ann", Edit::Scene(SceneOp::DeleteLines(vec![2])), true)?;
    assert!(state.edit("Bob", Edit::Scene(SceneOp::PurgeLines(vec![2])), false).is_err());
    assert_eq!(ids(state.trash()), [2]);
    Ok(())
}

#[test]
fn undo_of_a_group_is_all_or_nothing() -> Result<()> {
    let mut state = editing()?;
    let group: Vec<Patch> = [1, 2].into_iter().map(|id| patch(&state, id, |value| value.caption = "Group".into())).collect();
    state.edit("Ann", Edit::PatchLines(group), true)?;
    // Bob changes one caption of the group, back and forth.
    for caption in ["Bob", "Group"] {
        state.edit("Bob", Edit::PatchLines(vec![patch(&state, 1, |value| value.caption = caption.into())]), true)?;
    }
    let before = state.scene().clone();
    // Undo compares values: Bob's edits that end where they began do not block it.
    state.edit("Ann", Edit::UndoCaptionEdit, true)?;
    assert_eq!((line(&state, 1).caption.as_str(), line(&state, 2).caption.as_str()), ("Line 1", "Line 2"));
    state.edit("Ann", Edit::Redo, true)?;
    assert_eq!(state.scene(), &before);
    // A different newer caption on one line blocks the whole group.
    state.edit("Bob", Edit::PatchLines(vec![patch(&state, 2, |value| value.caption = "Bob's".into())]), true)?;
    let changed = state.scene().clone();
    assert!(state.edit("Ann", Edit::UndoCaptionEdit, true).is_err_and(|error| Error::find(&error) == Some(&Error::Conflict)));
    assert_eq!(state.scene(), &changed);
    assert_eq!(line(&state, 1).caption, "Group", "Nothing of the group was undone");
    assert!(state.can_undo("Ann"));
    Ok(())
}

#[test]
fn every_structural_edit_undoes_and_redoes_exactly() -> Result<()> {
    let mut state = editing()?;
    let mut recorded = line(&state, 2);
    recorded.take = take("friend");
    state.edit("Ann", Edit::UpdateLine { expected: line(&state, 2), line: recorded }, true)?;
    let mut echo = Effect::new(EffectKind::Echo);
    echo.id = "echo".into();
    let ops = vec![
        SceneOp::CreateLine(Line { character: "Narrator".into(), caption: "New".into(), start: 9.0, end: 10.0, ..Line::default() }),
        SceneOp::AddTrack("Empty".into()),
        SceneOp::MoveTrack { role: "Empty".into(), index: 0 },
        SceneOp::SetCharacter { ids: vec![1, 2], character: "Narrator".into() },
        SceneOp::RenameTrack { from: "Friend".into(), to: "Buddy".into() },
        SceneOp::RenameTrack { from: "Buddy".into(), to: "Hero".into() },
        SceneOp::DeleteLines(vec![3, 5]),
        SceneOp::RestoreLines(vec![5]),
        SceneOp::DeleteTrack { role: "Narrator".into(), transfer: None },
        SceneOp::DeleteTrack { role: "Empty".into(), transfer: Some("Hero".into()) },
        SceneOp::RoleEffects { role: "Hero".into(), chain: Chain { pitch: -2.0, effects: vec![echo.clone()], ..Chain::default() } },
        SceneOp::Preset(PresetOp::Create { id: "p".into(), name: "Radio".into(), icon: Some("radio".into()), effects: vec![Effect::new(EffectKind::Radio)], pitch: Some(1.0), created_by: String::new() }),
        SceneOp::Preset(PresetOp::Rename { id: "p".into(), name: "Old radio".into() }),
        SceneOp::Preset(PresetOp::Update { id: "p".into(), icon: None, effects: vec![echo], pitch: None }),
        SceneOp::RoleVoice { role: "Hero".into(), effects: vec![Effect::new(EffectKind::Robot)], pitch: 3.0, icon: None },
        SceneOp::Preset(PresetOp::Delete { id: "p".into() }),
        SceneOp::PurgeLines(vec![3]),
    ];
    let mut states = vec![(state.scene().clone(), state.trash().to_vec())];
    for op in ops {
        let label = format!("{op:?}");
        state.edit("Ann", Edit::Scene(op), true).with_context(|| label)?;
        states.push((state.scene().clone(), state.trash().to_vec()));
    }
    for expected in states.iter().rev().skip(1) {
        state.edit("Ann", Edit::UndoCaptionEdit, true)?;
        assert_eq!((state.scene(), state.trash()), (&expected.0, &expected.1[..]));
    }
    for expected in states.iter().skip(1) {
        state.edit("Ann", Edit::Redo, true)?;
        assert_eq!((state.scene(), state.trash()), (&expected.0, &expected.1[..]));
    }
    Ok(())
}

#[test]
fn branching_history_matches_full_document_snapshots() -> Result<()> {
    // An independent reference model keeps complete snapshots. The application
    // stores field deltas, so this also checks the reconstruction of the trash.
    let mut initial = scene();
    initial.editor_mode = EditorMode::Edit;
    let mut state = State::new("Ann".into(), initial, Vec::new());
    let snapshot = |s: &State| (s.scene().clone(), s.trash().to_vec());
    let mut past = Vec::new();
    let mut future = Vec::new();
    let mut seed = 0x1fee_59c1_u32;
    let mut count = [0; 3];
    for index in 0..1600 {
        seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
        let before = snapshot(&state);
        let action = seed >> 28;
        let id = u64::from((seed >> 12) % 4 + 1);
        let row = state.scene().lines.iter().find(|line| line.id == id);
        let edit = match action {
            0..=5 => Edit::UndoCaptionEdit,
            6..=8 => Edit::Redo,
            9 => Edit::SetTitle(format!("Title {index}")),
            10 => Edit::ClaimRole { role: "Hero".into(), release: !state.scene().role_claims.is_empty() },
            11 if row.is_some() => Edit::Scene(SceneOp::DeleteLines(vec![id])),
            _ if row.is_none() => Edit::Scene(SceneOp::RestoreLines(vec![id])),
            12 => Edit::InstallTake {
                line: id, previous: row.unwrap().take.id.clone(), take: Box::new(take(&format!("audio{index}"))),
            },
            13 => Edit::PatchLines(vec![patch(&state, id, |fields| fields.end += 0.125)]),
            _ => Edit::PatchLines(vec![patch(&state, id, |fields| fields.caption = format!("Edited {index}"))]),
        };
        let result = state.edit("Ann", edit, true);
        if action <= 8 {
            let (from, to) = if action < 6 { (&mut past, &mut future) } else { (&mut future, &mut past) };
            if let Some(expected) = from.pop() {
                result.with_context(|| format!("History step {index}"))?;
                assert_eq!(snapshot(&state), expected, "step {index}");
                to.push(before);
                count[usize::from(action >= 6)] += 1;
            } else {
                assert!(result.is_err());
                assert_eq!(snapshot(&state), before);
            }
        } else {
            result.with_context(|| format!("Edit {index}"))?;
            if snapshot(&state) != before {
                if past.len() == 40 { past.remove(0); }
                past.push(before);
                future.clear();
                count[2] += 1;
            }
        }
        assert_eq!(state.can_undo("Ann"), !past.is_empty());
        assert_eq!(state.can_redo("Ann"), !future.is_empty());
        state.scene().validate()?;
    }
    assert!(count.iter().all(|n| *n > 100), "{count:?}");
    Ok(())
}

#[test]
fn undo_history_keeps_the_latest_forty_steps_of_each_author() -> Result<()> {
    let mut state = editing()?;
    for index in 0..45 {
        state.edit("Ann", Edit::SetTitle(format!("Title {index}")), true)?;
    }
    state.edit("Bob", Edit::Scene(SceneOp::AddTrack("Bob's".into())), true)?;
    for _ in 0..40 {
        state.edit("Ann", Edit::UndoCaptionEdit, true)?;
    }
    assert_eq!(state.scene().title, "Title 4");
    assert!(state.edit("Ann", Edit::UndoCaptionEdit, true).is_err_and(|error| Error::find(&error) == Some(&Error::NothingToUndo)));
    assert!(track_order(state.scene()).contains(&"Bob's".to_owned()), "Ann's undo leaves Bob's edit");
    state.edit("Bob", Edit::UndoCaptionEdit, true)?;
    assert!(!track_order(state.scene()).contains(&"Bob's".to_owned()));
    // Settings of one's own are not undone: they never enter the history.
    let mut fresh = editing()?;
    fresh.edit("Ann", Edit::Rename("Anna".into()), true)?;
    fresh.edit("Anna", Edit::ActorAudio { noise: crate::model::NoiseSetting { enabled: true, strength: 0.4 }, delay: 30.0 }, true)?;
    fresh.edit("Anna", Edit::BlindPreference(true), true)?;
    fresh.edit("Anna", Edit::UndoCaptionEdit, true)?;
    assert_eq!(fresh.scene().editor_mode, EditorMode::Dub, "The renamed author keeps the step made before");
    assert_eq!(fresh.scene().take_latency.get("Anna"), Some(&30.0));
    Ok(())
}

#[test]
fn renaming_and_merging_tracks() -> Result<()> {
    let mut state = editing()?;
    state.edit("Ann", Edit::ClaimRole { role: "Friend".into(), release: false }, true)?;
    let mut claimed = line(&state, 2);
    claimed.claimed_by = Some("Bob".into());
    state.edit("Ann", Edit::UpdateLine { expected: line(&state, 2), line: claimed }, true)?;
    state.edit("Ann", Edit::Scene(SceneOp::RoleEffects { role: "Friend".into(), chain: Chain { pitch: 4.0, ..Chain::default() } }), true)?;
    // A rename keeps the claim and voice of the role; a trashed line follows it.
    state.edit("Ann", Edit::Scene(SceneOp::DeleteLines(vec![4])), true)?;
    state.edit("Ann", Edit::Scene(SceneOp::RenameTrack { from: "Friend".into(), to: " Buddy ".into() }), true)?;
    assert_eq!(state.scene().roles, ["Hero", "Buddy"]);
    assert_eq!(state.scene().role_claims.get("Buddy").map(String::as_str), Some("Ann"));
    assert_eq!(state.scene().role_effects.get("Buddy").map(|chain| chain.pitch), Some(4.0));
    assert_eq!(state.trash()[0].character, "Buddy");
    // Merging into an existing track releases the merged lines and drops the old role.
    state.edit("Ann", Edit::Scene(SceneOp::RenameTrack { from: "Buddy".into(), to: "Hero".into() }), true)?;
    assert_eq!(state.scene().roles, ["Hero"]);
    assert!(state.scene().lines.iter().all(|line| line.character == "Hero" && line.claimed_by.is_none()));
    assert!(state.scene().role_claims.is_empty() && state.scene().role_effects.is_empty());
    for name in ["", "   ", "Bad\nname", &"x".repeat(41)] {
        assert!(state.edit("Ann", Edit::Scene(SceneOp::RenameTrack { from: "Hero".into(), to: name.into() }), true).is_err(), "{name:?}");
        assert!(state.edit("Ann", Edit::Scene(SceneOp::AddTrack(name.into())), true).is_err(), "{name:?}");
    }
    assert!(state.edit("Ann", Edit::Scene(SceneOp::AddTrack("Hero".into())), true).is_err());
    // A track can move past the end, which keeps it last.
    state.edit("Ann", Edit::Scene(SceneOp::AddTrack("Last".into())), true)?;
    state.edit("Ann", Edit::Scene(SceneOp::MoveTrack { role: "Hero".into(), index: 99 }), true)?;
    assert_eq!(state.scene().roles, ["Last", "Hero"]);
    Ok(())
}

#[test]
fn tracks_with_a_role_voice_can_be_renamed_merged_and_deleted() -> Result<()> {
    let mut state = editing()?;
    state.edit("Ann", Edit::Scene(SceneOp::RoleVoice { role: "Friend".into(), effects: vec![Effect::new(EffectKind::Robot)], pitch: 2.0, icon: None }), true)?;
    state.edit("Ann", Edit::Scene(SceneOp::RenameTrack { from: "Friend".into(), to: "Buddy".into() }), true)?;
    assert_eq!(voice::role_preset(state.scene(), "Buddy").map(|preset| preset.name.as_str()), Some("Friend"));
    let before = state.scene().clone();
    // The role's own preset leaves with the role, whether merged, moved or trashed.
    for op in [
        SceneOp::RenameTrack { from: "Buddy".into(), to: "Hero".into() },
        SceneOp::DeleteTrack { role: "Buddy".into(), transfer: Some("Hero".into()) },
        SceneOp::DeleteTrack { role: "Buddy".into(), transfer: None },
    ] {
        let label = format!("{op:?}");
        state.edit("Ann", Edit::Scene(op), true).with_context(|| label)?;
        assert!(state.scene().voice_presets.is_empty() && voice::role_preset(state.scene(), "Hero").is_none());
        state.edit("Ann", Edit::UndoCaptionEdit, true)?;
        assert_eq!(state.scene(), &before);
    }
    Ok(())
}

const ASS_EVENTS: &str = "[Events]\nFormat: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text\n";

fn cues(lines: &[Line]) -> Vec<(f64, f64, &str, &str)> {
    lines.iter().map(|line| (line.start, line.end, line.character.as_str(), line.caption.as_str())).collect()
}

#[test]
fn subtitles_keep_milliseconds_and_short_cues_in_every_format() -> Result<()> {
    use crate::subtitles::{Format, parse};
    for (format, text) in [
        (Format::Srt, "1\n00:00:01,234 --> 00:00:02,345\nPrecise line\n".to_owned()),
        (Format::Vtt, "WEBVTT\n\n00:01.234 --> 00:02.345\nPrecise line\n".to_owned()),
        (Format::Ass, format!("{ASS_EVENTS}Dialogue: 0,0:00:01.234,0:00:02.345,Default,Alice,0,0,0,,Precise line\n")),
    ] {
        let lines = parse(&text, format)?;
        assert_eq!(lines.iter().map(|line| (line.start, line.end)).collect::<Vec<_>>(), [(1.234, 2.345)]);
    }
    // Short cues keep their length; reversed and zero-length cues are left out.
    let srt = "1\n00:00:01,234 --> 00:00:01,434\nShort\n\n2\n00:00:02,000 --> 00:00:02,050\nVery short\n\n3\n00:00:03,000 --> 00:00:02,000\nReversed\n\n4\n00:00:04,000 --> 00:00:04,000\nEmpty\n";
    let vtt = "WEBVTT\n\n00:01.234 --> 00:01.434\nShort\n\n00:02.000 --> 00:02.050\nVery short\n\n00:03.000 --> 00:02.000\nReversed\n\n00:04.000 --> 00:04.000\nEmpty\n";
    let ass = format!(
        "{ASS_EVENTS}Dialogue: 0,0:00:01.234,0:00:01.434,Default,Alice,0,0,0,,Short\nDialogue: 0,0:00:02.000,0:00:02.050,Default,Alice,0,0,0,,Very short\nDialogue: 0,0:00:03.000,0:00:02.000,Default,Alice,0,0,0,,Reversed\nDialogue: 0,0:00:04.000,0:00:04.000,Default,Alice,0,0,0,,Empty\n"
    );
    for (format, text) in [(Format::Srt, srt), (Format::Vtt, vtt), (Format::Ass, ass.as_str())] {
        let lines = parse(text, format)?;
        assert_eq!(lines.iter().map(|line| (line.start, line.end)).collect::<Vec<_>>(), [(1.234, 1.434), (2.0, 2.05)]);
        assert_eq!(ids(&lines), [1, 2], "Numbered without gaps");
    }
    Ok(())
}

#[test]
fn subtitles_with_unusable_cues_still_import_the_rest() -> Result<()> {
    use crate::subtitles::{Format, parse};
    // Empty text, unreadable times and impossible clock values are left out.
    let srt = [
        "1", "00:00:01,000 --> 00:00:02,000", "Kept", "",
        "2", "00:00:05,000 --> 00:00:06,000", "<i></i>", "",
        "3", "00:00:xx,000 --> 00:00:08,000", "Unreadable start", "",
        "4", "00:00:09,000 --> soon", "Unreadable end", "",
        "5", "00:61:00,000 --> 00:62:00,000", "Minute 61", "",
        "6", "00:00:10,000 --> 00:00:11,000", "Also kept", "",
    ]
    .join("\n");
    assert_eq!(cues(&parse(&srt, Format::Srt)?), [(1.0, 2.0, "Character", "Kept"), (10.0, 11.0, "Character", "Also kept")]);
    // A file without a single usable cue is refused rather than opened empty.
    let nothing = "1\n00:00:03,000 --> 00:00:02,000\nReversed\n\n2\n00:00:04,000 --> 00:00:05,000\n<b> </b>\n";
    assert!(parse(nothing, Format::Srt).is_err_and(|error| error.to_string().contains("No subtitle cues")));
    assert!(parse("", Format::Vtt).is_err() && parse("WEBVTT\n", Format::Vtt).is_err());
    // A cue longer than a line may hold refuses the file instead of being cut.
    let long = format!("1\n00:00:01,000 --> 00:00:02,000\n{}\n", "ж".repeat(2_001));
    assert!(parse(&long, Format::Srt).is_err());
    let longest = format!("1\n00:00:01,000 --> 00:00:02,000\n{}\n", "ж".repeat(2_000));
    assert_eq!(parse(&longest, Format::Srt)?[0].caption.chars().count(), 2_000);
    Ok(())
}

#[test]
fn parity_editor_reads_ass_fragments_and_falls_back_from_invalid_metadata() -> Result<()> {
    use crate::subtitles::{Format, parse, serialize};
    let fragment = "fORmat: Start, End, Name, Text\ndialogue: 0:00:01.00,0:00:02.00,Mia,Hello, there";
    let lines = parse(fragment, Format::Ass)?;
    assert_eq!(cues(&lines), [(1.0, 2.0, "Mia", "Hello, there")]);
    let saved = serialize(&lines, Format::Ass)?;
    for bad in [saved.replace("\"Mia\"", "\"\""), saved.replace("\"Hello, there\"", "\" \"")] {
        assert_ne!(bad, saved);
        assert_eq!(parse(&bad, Format::Ass)?, lines);
    }
    let srt = "1\n00:00:01,000 --> 00:00:02,000\n[A &AMP; B]: &#X41; &#0;\n";
    assert_eq!(cues(&parse(srt, Format::Srt)?), [(1.0, 2.0, "A & B", "A &#0;")]);
    Ok(())
}

#[test]
fn subtitles_read_bom_line_endings_voices_and_ass_markup() -> Result<()> {
    use crate::subtitles::{Format, parse};
    let srt = "1\n00:00:01,000 --> 00:00:02,500\nАнна: Привет\nвторая строка\n\n2\n00:00:02,000 --> 00:00:03,000\n[Dr. Who]: Overlapping 🎬\n";
    let expected = parse(srt, Format::Srt)?;
    assert_eq!(cues(&expected), [(1.0, 2.5, "Анна", "Привет\nвторая строка"), (2.0, 3.0, "Dr. Who", "Overlapping 🎬")]);
    for variant in [format!("\u{feff}{srt}"), srt.replace('\n', "\r\n"), srt.replace('\n', "\r")] {
        assert_eq!(parse(&variant, Format::Srt)?, expected);
    }
    // WebVTT: header text, notes, styles, cue settings and voices with classes.
    let vtt = "WEBVTT - with a title\n\nNOTE a comment\nspanning --> lines\n\nSTYLE\n::cue { color: red }\n\nintro\n00:00:01.000 --> 00:00:02.000 align:start position:10%\n<v.loud Alice>Hi &amp; <i>bye</i>\n\n00:00:03.000 --> 00:00:04.000\n<v Bob Smith>Second\n";
    assert_eq!(cues(&parse(vtt, Format::Vtt)?), [(1.0, 2.0, "Alice", "Hi & bye"), (3.0, 4.0, "Bob Smith", "Second")]);
    // ASS: override tags go, line breaks stay, drawings and other sections are skipped.
    let ass = format!(
        "[Script Info]\nTitle: x\nDialogue: 0,0:00:00.00,0:00:01.00,Default,Info,0,0,0,,Not an event\n\n{ASS_EVENTS}\
         Comment: 0,0:00:01.00,0:00:02.00,Default,Hidden,0,0,0,,Commented out\n\
         Dialogue: 0,0:00:01.00,0:00:02.00,Default,,0,0,0,,{{\\i1}}Hello{{\\i0}}\\Nworld, friend\n\
         Dialogue: 0,0:00:01.00,0:00:02.00,Sign,,0,0,0,,{{\\an7\\p1}}m 0 0 l 100 0 100 100 0 100{{\\p0}}\n\
         Dialogue: 0,0:00:01.00,0:00:02.00,Sign,,0,0,0,,{{\\pos(5,5)}}m 0 0 l 157 0 b 1 2 3 4 5 6\n\
         Dialogue: 0,0:00:03.00,0:00:04.50,Default,Mia,0,0,0,,m 5 people came\n\
         Dialogue: 0,0:00:05.00,0:00:06.00,Default,Mia,0,0,0,,{{\\pos(5,5)}}\n"
    );
    assert_eq!(cues(&parse(&ass, Format::Ass)?), [(1.0, 2.0, "Character", "Hello\nworld, friend"), (3.0, 4.5, "Mia", "m 5 people came")]);
    Ok(())
}

#[test]
fn overlapping_deletions_preserve_the_first_lines_take_in_the_trash() -> Result<()> {
    use crate::editor::{SceneOp, apply_op};
    let mut scene = Scene::new("Room".into());
    scene.roles.push("Ann".into());
    scene.lines = (1..=2).map(|id| Line {
        id, character: "Ann".into(), start: id as f64, end: id as f64 + 1.0,
        ..Line::default()
    }).collect();
    scene.lines[0].take = crate::model::Take {
        id: Some("only".into()), asset: Some("recordings/only.wav".into()), ..Default::default()
    };
    let original = scene.clone();
    let mut trash = Vec::new();
    apply_op(&mut scene, &mut trash, SceneOp::DeleteLines(vec![1]))?;
    apply_op(&mut scene, &mut trash, SceneOp::DeleteLines(vec![2, 1, 2]))?;
    assert_eq!(trash, original.lines);
    apply_op(&mut scene, &mut trash, SceneOp::RestoreLines(vec![2, 1]))?;
    assert_eq!(scene, original);
    Ok(())
}

#[test]
fn subtitles_written_by_dubline_read_back_unchanged() -> Result<()> {
    use crate::subtitles::{Format, parse, serialize};
    let line = |id, start, end, character: &str, caption: &str| Line { id, start, end, character: character.into(), caption: caption.into(), ..Line::default() };
    // Out of order, overlapping, with markup-like text, arrows, entities and emoji.
    let lines = vec![
        line(1, 5.5, 7.25, "Narrator: B", "Then --> later <i>not italic</i> & &amp;"),
        line(2, 0.001, 0.051, "José", "Second: first\n\n…with a blank line"),
        line(3, 5.0, 6.0, "Robot", "{\\i1} braces \\N and 「日本語」 🎬"),
        line(4, 3600.0 * 23.0 + 0.5, 3600.0 * 23.0 + 1.0, "Night", "Late"),
    ];
    for format in [Format::Srt, Format::Vtt, Format::Ass] {
        let written = serialize(&lines, format)?;
        let read = parse(&written, format)?;
        let expected: Vec<_> = [2, 3, 1, 4].iter().map(|id| lines.iter().find(|line| line.id == *id).expect("line")).collect();
        assert_eq!(cues(&read), expected.iter().map(|line| (line.start, line.end, line.character.as_str(), line.caption.as_str())).collect::<Vec<_>>(), "{}", format.extension());
    }
    // Writing refuses cues a player could not show.
    for bad in [line(9, 2.0, 2.0, "A", "Zero"), line(9, 2.0, 3.0, "A", "  ")] {
        assert!(serialize(&[bad], Format::Srt).is_err());
    }
    Ok(())
}

/// A mono 16-bit WAV of `seconds` at 48 kHz.
fn wav(seconds: f64) -> Result<Vec<u8>> {
    let mut bytes = std::io::Cursor::new(Vec::new());
    let spec = hound::WavSpec { channels: 1, sample_rate: 48_000, bits_per_sample: 16, sample_format: hound::SampleFormat::Int };
    let mut writer = hound::WavWriter::new(&mut bytes, spec)?;
    for index in 0..(seconds * 48_000.0).round() as usize {
        writer.write_sample(((index % 96) as i16 - 48) * 200)?;
    }
    writer.finalize()?;
    Ok(bytes.into_inner())
}

fn pack(path: &std::path::Path, files: &[(&str, Vec<u8>)]) -> Result<()> {
    use std::io::Write as _;
    let mut zip = zip::ZipWriter::new(std::fs::File::create(path)?);
    for (name, bytes) in files {
        zip.start_file(*name, zip::write::SimpleFileOptions::default())?;
        zip.write_all(bytes)?;
    }
    zip.finish()?;
    Ok(())
}

#[test]
fn voxalike_packs_keep_milliseconds_and_take_open_lengths_from_the_voice() -> Result<()> {
    use crate::{archive::Store, voxalike};
    let dir = tempfile::tempdir()?;
    let store = Store::new(dir.path().join("store"))?;
    let path = dir.path().join("pack.zip");
    pack(&path, &[
        ("Pack/dub_video.mp4", b"fixture video".to_vec()),
        ("Pack/_pack_info.ini", br#"title = "Pack \"One\"""#.to_vec()),
        ("Pack/001.ini", b"caption=Precise line\ndub_timestamps=[1.234, 2.345]\ndub_characters=[\"Alice\"]\n".to_vec()),
        ("Pack/voice_1.wav", wav(1.0)?),
        ("Pack/002.ini", b"caption = \"Start-only line\"\ndub_timestamps = [9.876]\ndub_characters = [Bob, Carl]\n".to_vec()),
        ("Pack/002.wav", wav(1.234)?),
        ("Pack/003.INI", "\u{feff}caption=Третья\r\ndub_timestamps=[12.5]\r\n".as_bytes().to_vec()),
        ("Pack/readme.txt", b"Not a line".to_vec()),
        ("Pack/_backing_track.mp3", b"fixture backing".to_vec()),
    ])?;
    let scene = voxalike::import(&path, &store)?;
    assert_eq!((scene.title.as_str(), scene.kind.as_str()), ("Pack \"One\"", "pack"));
    assert_eq!(
        scene.lines.iter().map(|line| (line.id, line.start, line.end, line.character.as_str(), line.caption.as_str())).collect::<Vec<_>>(),
        [(1, 1.234, 2.345, "Alice", "Precise line"), (2, 9.876, 11.11, "Bob", "Start-only line"), (3, 12.5, 15.5, "Character", "Третья")]
    );
    assert!(scene.lines[0].reference.is_some() && scene.lines[1].reference.is_some() && scene.lines[2].reference.is_none());
    assert!(scene.media.backing.is_some() && scene.mix.original.volume == 0.0, "A pack's backing replaces the original voice");
    for asset in scene.asset_refs() {
        assert!(store.path(asset)?.is_file(), "{asset} was stored");
    }
    // A pack written by Dubline reads back with the same lines, references and title.
    let copy = dir.path().join("copy.zip");
    voxalike::export(&copy, &store, &scene)?;
    let again = voxalike::import(&copy, &store)?;
    assert_eq!(cues(&again.lines), cues(&scene.lines));
    assert_eq!((again.title.as_str(), again.lines.iter().filter(|line| line.reference.is_some()).count()), (scene.title.as_str(), 2));
    // Without its video a pack is refused.
    let broken = dir.path().join("broken.zip");
    pack(&broken, &[("001.ini", b"caption=x\ndub_timestamps=[1]\n".to_vec())])?;
    assert!(voxalike::import(&broken, &store).is_err_and(|error| error.to_string().contains("dub_video")));
    Ok(())
}

#[test]
fn a_line_plays_its_own_voice_the_original_or_the_background_only_with_consent() -> Result<()> {
    use crate::{archive::Store, model::Reference, voxalike};
    let dir = tempfile::tempdir()?;
    let store = Store::new(dir.path().join("store"))?;
    let path = dir.path().join("pack.zip");
    pack(&path, &[
        ("dub_video.mp4", b"fixture video".to_vec()),
        ("001.ini", b"caption=Voiced\ndub_timestamps=[1.0, 2.0]\n".to_vec()),
        ("001.wav", wav(1.0)?),
        ("002.ini", b"caption=Silent\ndub_timestamps=[4.0, 5.0]\n".to_vec()),
        ("_backing_track.mp3", b"fixture backing".to_vec()),
    ])?;
    let pack = voxalike::import(&path, &store)?;
    // A Voxalike line plays its own recording; one without it has no Original at all,
    // neither the pack video's sound nor its backing.
    let own = pack.reference(&pack.lines[0], 30.0).context("own voice")?;
    assert!(own.own && !own.backing && Some(&own.asset) == pack.lines[0].reference.as_ref());
    assert_eq!(pack.reference(&pack.lines[1], 30.0), None);
    // A custom scene plays its original audio around the line, never the Background first.
    let mut scene = Scene::new("Custom".into());
    scene.media.video = Some("media/video.mp4".into());
    scene.media.backing = Some("media/music.mp3".into());
    scene.mix.original.offset = 2.0;
    let line = |start: f64, end: f64| Line { id: 1, start, end, ..Line::default() };
    let original = |from: f64, to: f64| Reference { asset: "media/video.mp4".into(), from, to, offset: 2.0, backing: false, own: false };
    assert_eq!(scene.reference(&line(3.0, 4.0), 10.0), Some(original(2.5, 4.5)));
    assert_eq!(scene.reference(&line(2.0, 3.0), 10.0), Some(original(2.0, 3.5)), "Not before the source starts");
    assert_eq!(scene.reference(&line(0.0, 1.0), 10.0), None, "No sound exists before the source");
    assert_eq!(scene.reference(&line(9.0, 10.0), 10.0), Some(original(8.5, 10.0)), "Not past the scene");
    assert_eq!(scene.reference(&line(4.0, 3.0), 10.0), None);
    assert_eq!(scene.reference(&line(f64::NAN, 3.0), 10.0), None);
    // A video without sound leaves the Background, which needs the person's consent.
    scene.media.video_has_audio = Some(false);
    let background = scene.reference(&line(3.0, 4.0), 10.0).context("background")?;
    assert!(background.backing && background.asset == "media/music.mp3" && background.offset == 0.0);
    scene.media.backing = None;
    assert_eq!(scene.reference(&line(3.0, 4.0), 10.0), None);
    Ok(())
}

fn effect(id: &str, kind: EffectKind, amount: f32) -> Effect {
    Effect { id: id.into(), amount, ..Effect::new(kind) }
}

/// A role with its own chain, a library preset and one recorded line.
fn voiced() -> Scene {
    let mut scene = Scene::new("Voices".into());
    scene.roles = vec!["Role".into(), "Other".into()];
    scene.role_effects.insert("Role".into(), Chain { pitch: 3.0, effects: vec![effect("inherited", EffectKind::Robot, 0.8)], ..Chain::default() });
    scene.voice_presets.insert(
        "phone".into(),
        Preset { id: "phone".into(), name: "Phone".into(), effects: vec![effect("telephone", EffectKind::Telephone, 0.8)], pitch: Some(-2.0), created_by: "Ann".into(), revision: 1, icon: Some("telephone".into()), role: None },
    );
    for (id, role) in [(1, "Role"), (2, "Role"), (3, "Other")] {
        let mut take = take(&format!("t{id}"));
        take.effects = Some(vec![effect(&format!("own{id}"), EffectKind::Echo, 0.5)]);
        scene.lines.push(Line { id, character: role.into(), start: id as f64 * 2.0, end: id as f64 * 2.0 + 1.0, take, ..Line::default() });
    }
    scene
}

/// What a take sounds like: its pitch and the kind, amount and settings of each stage.
fn sound(scene: &Scene, line: &Line, take: &Take) -> (f32, Vec<(EffectKind, f32, crate::model::EffectParameters)>) {
    let (pitch, effects) = voice::resolve(scene, line, take);
    (pitch, effects.into_iter().map(|item| (item.kind, item.amount, item.parameters)).collect())
}

fn kinds(scene: &Scene, line: &Line) -> Vec<EffectKind> {
    voice::resolve(scene, line, &line.take).1.iter().map(|item| item.kind).collect()
}

#[test]
fn takes_inherit_the_role_chain_with_exceptions_and_follow_linked_presets() -> Result<()> {
    let mut scene = voiced();
    let line = scene.lines[0].clone();
    assert_eq!(kinds(&scene, &line), [EffectKind::Robot, EffectKind::Echo]);
    assert_eq!(voice::resolve(&scene, &line, &line.take).0, 3.0, "The role's pitch by default");
    // An exception removes one inherited stage; leaving the role removes them all.
    let mut excepted = line.clone();
    excepted.take.excluded_role_effect_ids = vec!["inherited".into()];
    assert_eq!(kinds(&scene, &excepted), [EffectKind::Echo]);
    excepted.take.excluded_role_effect_ids.clear();
    excepted.take.inherit_role_effects = false;
    assert_eq!(kinds(&scene, &excepted), [EffectKind::Echo]);
    // An own pitch overrides the role's.
    excepted.take.pitch_mode = PitchMode::Override;
    excepted.take.pitch = -7.0;
    assert_eq!(voice::resolve(&scene, &excepted, &excepted.take).0, -7.0);
    // A linked preset replaces the own chain and stays live; its pitch only on request.
    let mut linked = line.clone();
    voice::link(&mut linked.take, "phone", false);
    assert_eq!(kinds(&scene, &linked), [EffectKind::Robot, EffectKind::Telephone]);
    assert_eq!(voice::resolve(&scene, &linked, &linked.take).0, 3.0);
    let mut with_pitch = line.clone();
    voice::link(&mut with_pitch.take, "phone", true);
    assert_eq!(voice::resolve(&scene, &with_pitch, &with_pitch.take).0, -2.0);
    let mut trash = Vec::new();
    editor::apply_op(&mut scene, &mut trash, SceneOp::Preset(PresetOp::Update { id: "phone".into(), icon: None, effects: vec![effect("telephone", EffectKind::Telephone, 0.3)], pitch: Some(-5.0) }))?;
    assert_eq!(voice::resolve(&scene, &linked, &linked.take).1[1].amount, 0.3);
    assert_eq!(voice::resolve(&scene, &with_pitch, &with_pitch.take).0, -5.0);
    assert_eq!(scene.voice_presets["phone"].revision, 2);
    // A role pitch taken from its preset stays in use while role effects are bypassed.
    scene.role_effects.insert("Role".into(), Chain { voice_preset_id: Some("phone".into()), use_preset_pitch: true, preset_modified: Some(false), ..Chain::default() });
    let mut bypassed = line.clone();
    bypassed.take.inherit_role_effects = false;
    scene.lines[0] = bypassed.clone();
    assert_eq!(voice::resolve(&scene, &bypassed, &bypassed.take).0, -5.0);
    assert!(voice::usage(&scene, "phone").lines.contains(&1));
    scene.lines[0].take.pitch_mode = PitchMode::Override;
    assert!(!voice::usage(&scene, "phone").lines.contains(&1));
    Ok(())
}

#[test]
fn private_variants_and_detached_copies_keep_their_sound_when_the_preset_changes() -> Result<()> {
    let mut scene = voiced();
    voice::link(&mut scene.lines[0].take, "phone", true);
    scene.lines[0].take_history = vec![scene.lines[0].take.clone()];
    scene.lines[0].take_history[0].id = Some("older".into());
    scene.lines[0].take_history[0].asset = Some("recordings/older.wav".into());
    let linked = scene.lines[0].clone();
    // Line 2 edits a private variant of the preset; line 3 detaches from it.
    let mut variant = linked.take.clone();
    let mut edited = voice::modify(&scene, &voice::Voice::of_take(&variant));
    edited.effects.push(effect("extra", EffectKind::Radio, 1.0));
    edited.write_take(&mut variant);
    scene.lines[1].take = Take { asset: scene.lines[1].take.asset.clone(), id: scene.lines[1].take.id.clone(), ..variant };
    let mut copy = scene.lines[2].take.clone();
    voice::link(&mut copy, "phone", true);
    voice::detach(&scene, &mut copy);
    scene.lines[2].take = copy;
    scene.validate()?;
    let before: Vec<_> = scene.lines.iter().map(|line| sound(&scene, line, &line.take)).collect();
    assert_eq!(voice::usage(&scene, "phone").lines, [1]);
    let mut trash = Vec::new();
    editor::apply_op(&mut scene, &mut trash, SceneOp::Preset(PresetOp::Update { id: "phone".into(), icon: None, effects: vec![effect("new", EffectKind::Megaphone, 1.0)], pitch: Some(4.0) }))?;
    let line = &scene.lines[0];
    assert_eq!(sound(&scene, line, &line.take).0, 4.0);
    assert_eq!(sound(&scene, line, &line.take_history[0]), sound(&scene, line, &line.take), "History follows the link");
    assert_eq!(kinds(&scene, line), [EffectKind::Robot, EffectKind::Megaphone]);
    for index in [1, 2] {
        let line = &scene.lines[index];
        assert_eq!(sound(&scene, line, &line.take), before[index], "line {}", line.id);
    }
    assert_eq!(kinds(&scene, &scene.lines[1]), [EffectKind::Robot, EffectKind::Telephone, EffectKind::Radio]);
    Ok(())
}

#[test]
fn deleting_a_used_preset_freezes_every_link_with_the_same_sound() -> Result<()> {
    let mut scene = voiced();
    for line in &mut scene.lines {
        voice::link(&mut line.take, "phone", line.id != 2);
    }
    scene.lines[0].take_history = vec![Take { id: Some("older".into()), asset: Some("recordings/older.wav".into()), ..scene.lines[0].take.clone() }];
    scene.role_effects.insert("Other".into(), Chain { pitch: 1.0, voice_preset_id: Some("phone".into()), use_preset_pitch: true, preset_modified: Some(false), ..Chain::default() });
    let mut state = State::new("Ann".into(), scene, Vec::new());
    state.edit("Ann", Edit::SetEditMode(true), true)?;
    state.edit("Ann", Edit::Scene(SceneOp::DeleteLines(vec![3])), true)?;
    let linked = (state.scene().clone(), state.trash().to_vec());
    let sounds = |scene: &Scene, trash: &[Line]| -> Vec<_> {
        scene.lines.iter().chain(trash).flat_map(|line| std::iter::once(&line.take).chain(&line.take_history).map(move |take| sound(scene, line, take))).collect()
    };
    let heard = sounds(&linked.0, &linked.1);
    let role = voice::role_voice(&linked.0, "Other");
    // Only its author (or a moderator) may delete it.
    assert!(state.edit("Bob", Edit::Scene(SceneOp::Preset(PresetOp::Delete { id: "phone".into() })), false).is_err());
    state.edit("Ann", Edit::Scene(SceneOp::Preset(PresetOp::Delete { id: "phone".into() })), true)?;
    let (scene, trash) = (state.scene(), state.trash());
    assert!(scene.voice_presets.is_empty());
    assert!(scene.lines.iter().chain(trash).flat_map(|line| std::iter::once(&line.take).chain(&line.take_history)).all(|take| take.voice_preset_id.is_none()));
    assert_eq!(sounds(scene, trash), heard, "Current, earlier and trashed takes sound the same");
    assert_eq!(voice::role_voice(scene, "Other").0, role.0);
    assert!(scene.role_effects["Other"].voice_preset_id.is_none());
    state.edit("Ann", Edit::UndoCaptionEdit, true)?;
    assert_eq!((state.scene(), state.trash()), (&linked.0, &linked.1[..]), "Undo brings every link back");
    Ok(())
}

#[test]
fn the_preset_library_checks_names_icons_limits_and_authors() -> Result<()> {
    let mut state = editing()?;
    let create = |id: &str, name: &str| SceneOp::Preset(PresetOp::Create { id: id.into(), name: name.into(), icon: None, effects: vec![effect("r", EffectKind::Radio, 1.0)], pitch: None, created_by: "Someone".into() });
    let refused = |state: &mut State, author: &str, op: SceneOp, reason: &str| {
        let before = state.scene().clone();
        let error = refusal(state.edit(author, Edit::Scene(op), author == "Ann"));
        assert!(error.contains(reason), "{error} instead of {reason}");
        assert_eq!(state.scene(), &before);
    };
    for name in ["", "   ", "bad\nname", &"x".repeat(81)] {
        refused(&mut state, "Ann", create("p", name), "preset.invalid");
    }
    refused(&mut state, "Ann", create("p", "Hero"), "preset.roleName");
    state.edit("Bob", Edit::Scene(create("p", &"y".repeat(80))), false)?;
    assert_eq!(state.scene().voice_presets["p"].created_by, "Bob", "The author is whoever created it");
    refused(&mut state, "Ann", create("p", "Another"), "preset.conflict");
    refused(&mut state, "Ann", create("q", &"y".repeat(80)), "preset.invalid");
    let heavy: Vec<Effect> = (0..5).map(|index| effect(&format!("m{index}"), EffectKind::Monster, 1.0)).collect();
    refused(&mut state, "Ann", SceneOp::Preset(PresetOp::Create { id: "q".into(), name: "Heavy".into(), icon: None, effects: heavy, pitch: None, created_by: String::new() }), "preset.limit");
    refused(&mut state, "Ann", SceneOp::Preset(PresetOp::Create { id: "q".into(), name: "Icon".into(), icon: Some("<svg>".into()), effects: Vec::new(), pitch: None, created_by: String::new() }), "preset.invalid");
    // Icons are kept by sound edits and renames, changed on request and cleared by "voice".
    state.edit("Bob", Edit::Scene(SceneOp::Preset(PresetOp::Update { id: "p".into(), icon: Some("music".into()), effects: Vec::new(), pitch: Some(2.0) })), false)?;
    state.edit("Bob", Edit::Scene(SceneOp::Preset(PresetOp::Update { id: "p".into(), icon: None, effects: Vec::new(), pitch: None })), false)?;
    state.edit("Bob", Edit::Scene(SceneOp::Preset(PresetOp::Rename { id: "p".into(), name: "Renamed".into() })), false)?;
    let preset = &state.scene().voice_presets["p"];
    assert_eq!((preset.icon.as_deref(), preset.name.as_str(), preset.revision), (Some("music"), "Renamed", 4));
    assert_eq!(voice::icon(preset), "♫");
    state.edit("Bob", Edit::Scene(SceneOp::Preset(PresetOp::Update { id: "p".into(), icon: Some("voice".into()), effects: Vec::new(), pitch: None })), false)?;
    assert_eq!(state.scene().voice_presets["p"].icon, None);
    // Another participant may neither rename, change nor delete it.
    for op in [
        PresetOp::Rename { id: "p".into(), name: "Mine".into() },
        PresetOp::Update { id: "p".into(), icon: None, effects: Vec::new(), pitch: None },
        PresetOp::Delete { id: "p".into() },
    ] {
        assert!(state.edit("Cid", Edit::Scene(SceneOp::Preset(op)), false).is_err());
    }
    // A role's own preset changes only through the role.
    state.edit("Ann", Edit::Scene(SceneOp::RoleVoice { role: "Hero".into(), effects: Vec::new(), pitch: 1.0, icon: None }), true)?;
    let role_preset = voice::role_preset(state.scene(), "Hero").context("role preset")?.id.clone();
    for op in [PresetOp::Rename { id: role_preset.clone(), name: "Free".into() }, PresetOp::Delete { id: role_preset.clone() }] {
        refused(&mut state, "Ann", SceneOp::Preset(op), "preset.roleOnly");
    }
    // Fifty presets fill the library.
    for index in state.scene().voice_presets.len()..50 {
        state.edit("Ann", Edit::Scene(create(&format!("n{index}"), &format!("Preset {index}"))), true)?;
    }
    refused(&mut state, "Ann", create("full", "One more"), "preset.capacity");
    refused(&mut state, "Ann", SceneOp::RoleVoice { role: "Friend".into(), effects: Vec::new(), pitch: 0.0, icon: None }, "preset.capacity");
    Ok(())
}

#[test]
fn role_voices_belong_to_role_owners_and_never_to_takes() -> Result<()> {
    let mut state = State::new("Ann".into(), voiced(), Vec::new());
    let role_voice = |pitch: f32| Edit::Scene(SceneOp::RoleVoice { role: "Role".into(), effects: vec![effect("e", EffectKind::Echo, 1.0)], pitch, icon: Some("echo".into()) });
    assert!(state.edit("Bob", role_voice(1.0), false).is_err(), "Bob owns no role");
    state.edit("Bob", Edit::ClaimRole { role: "Role".into(), release: false }, false)?;
    state.edit("Bob", role_voice(1.0), false)?;
    let preset = voice::role_preset(state.scene(), "Role").context("role preset")?.clone();
    assert_eq!((preset.name.as_str(), preset.created_by.as_str(), preset.role.as_deref(), preset.revision), ("Role", "Bob", Some("Role"), 1));
    assert_eq!(voice::role_voice(state.scene(), "Role").0, 1.0);
    // Saving again updates the same preset; another role stays out of reach.
    state.edit("Bob", role_voice(-2.0), false)?;
    assert_eq!(state.scene().voice_presets.len(), 2);
    assert_eq!(voice::role_preset(state.scene(), "Role").map(|preset| (preset.id.clone(), preset.revision)), Some((preset.id.clone(), 2)));
    assert!(!voice::can_edit_role(state.scene(), "Other", "Bob", false) && voice::can_edit_role(state.scene(), "Other", "Ann", true));
    assert!(state.edit("Bob", Edit::Scene(SceneOp::RoleEffects { role: "Other".into(), chain: Chain::default() }), false).is_err());
    // A take cannot link to a role's preset, and the library cannot take a role's name.
    let mut scene = state.scene().clone();
    voice::link(&mut scene.lines[2].take, &preset.id, false);
    assert!(scene.validate().is_err());
    // A new owner of the role may update its preset without becoming its author.
    state.edit("Ann", Edit::ClaimRole { role: "Role".into(), release: true }, true)?;
    state.edit("Cid", Edit::ClaimRole { role: "Role".into(), release: false }, false)?;
    let current = voice::role_preset(state.scene(), "Role").context("role preset")?.clone();
    assert!(voice::can_edit_preset(state.scene(), &current, "Cid", false, true) && !voice::can_edit_preset(state.scene(), &current, "Cid", false, false));
    assert!(!voice::can_edit_preset(state.scene(), &current, "Bob", false, true), "Bob no longer owns the role");
    Ok(())
}

#[test]
fn scenes_refuse_unsafe_or_malformed_effect_chains() -> Result<()> {
    let with = |effects: Vec<Effect>| {
        let mut scene = voiced();
        scene.lines[2].take.effects = Some(effects);
        scene.validate()
    };
    let many = |kind: EffectKind, count: usize| -> Vec<Effect> { (0..count).map(|index| effect(&format!("e{index}"), kind, 1.0)).collect() };
    // Eight active effects, four heavy ones and twelve seconds of tails at most.
    with(many(EffectKind::Radio, 8))?;
    assert!(with(many(EffectKind::Radio, 9)).is_err());
    let mut stored = many(EffectKind::Radio, 16);
    for item in &mut stored[8..] {
        item.enabled = false;
    }
    with(stored.clone())?;
    stored.push(effect("one-more", EffectKind::Radio, 0.0));
    assert!(with(stored).is_err(), "Sixteen stored effects at most, enabled or not");
    with(many(EffectKind::Cave, 4))?;
    assert!(with(many(EffectKind::Thoughts, 5)).is_err());
    let mut long = effect("echo", EffectKind::Echo, 1.0);
    long.parameters.delay = Some(0.8);
    long.parameters.feedback = Some(0.7);
    assert!(voice::tail(&long) > voice::MAX_TAIL && with(vec![long.clone()]).is_err());
    long.enabled = false;
    assert_eq!(voice::tail(&long), 0.0);
    with(vec![long])?;
    // Pitch and equalizer stages: bounded, at full amount, bypassed when flat.
    let mut pitch = Effect::new(EffectKind::Pitch);
    assert!(!voice::is_active(&pitch));
    pitch.parameters.semitones = Some(-12.0);
    with(vec![pitch.clone()])?;
    let mut eq = Effect::new(EffectKind::Equalizer);
    assert!(!voice::is_active(&eq) && voice::tail(&eq) == 0.0);
    eq.parameters.gains = Some([-12.0, 2.5, 0.0, -1.0, 12.0]);
    assert!(voice::is_active(&eq));
    with(vec![eq.clone(), pitch.clone()])?;
    let broken: Vec<Box<dyn Fn(&mut Effect)>> = vec![
        Box::new(|item| item.parameters.semitones = Some(13.0)),
        Box::new(|item| item.parameters.semitones = Some(f32::NAN)),
        Box::new(|item| item.amount = 0.5),
        Box::new(|item| item.parameters.gains = Some([0.0; 5])),
        Box::new(|item| item.parameters.delay = Some(0.2)),
    ];
    for change in &broken {
        let mut stage = pitch.clone();
        change(&mut stage);
        assert!(with(vec![stage]).is_err());
    }
    for gains in [[0.0, 0.0, 0.0, 0.0, 13.0], [0.0, 0.0, f32::NAN, 0.0, 0.0], [0.0, 0.0, f32::INFINITY, 0.0, 0.0]] {
        let mut stage = eq.clone();
        stage.parameters.gains = Some(gains);
        assert!(with(vec![stage]).is_err());
    }
    let mut radio = effect("radio", EffectKind::Radio, 1.0);
    radio.parameters.feedback = Some(0.2);
    assert!(with(vec![radio]).is_err(), "Parameters belong to their effect");
    for amount in [-0.1, 1.5, f32::NAN] {
        assert!(with(vec![effect("a", EffectKind::Radio, amount)]).is_err());
    }
    assert!(with(vec![effect("same", EffectKind::Radio, 1.0), effect("same", EffectKind::Echo, 1.0)]).is_err());
    let mut feedback = effect("echo", EffectKind::Echo, 1.0);
    feedback.parameters.feedback = Some(1.0);
    assert!(with(vec![feedback]).is_err());
    // Unknown kinds and parameters never load.
    assert!(serde_json::from_str::<Effect>(r#"{"id":"x","type":"flanger"}"#).is_err());
    assert!(serde_json::from_str::<Effect>(r#"{"id":"x","type":"radio","parameters":{"path":"/private"}}"#).is_err());
    let loaded: Effect = serde_json::from_str(r#"{"id":"x","type":"behindDoor"}"#)?;
    assert!(loaded.enabled && loaded.amount == 1.0);
    // A role chain is held to the same limits, as is a pitch out of range.
    let mut scene = voiced();
    scene.role_effects.get_mut("Role").context("role")?.effects = many(EffectKind::Monster, 5);
    assert!(scene.validate().is_err());
    let mut scene = voiced();
    scene.lines[0].take.pitch = 12.5;
    assert!(scene.validate().is_err());
    Ok(())
}

fn history(line: &Line) -> Vec<(&str, bool)> {
    line.take_history.iter().map(|take| (take.id.as_deref().unwrap_or_default(), take.pinned)).collect()
}

#[test]
fn new_takes_archive_three_earlier_ones_and_never_drop_a_pinned_one() -> Result<()> {
    let mut line = Line { id: 1, character: "Hero".into(), start: 1.0, end: 2.0, needs_retake: true, retake_comment: Some("Louder".into()), ..Line::default() };
    line.install_take(take("a"))?;
    assert!(line.take_history.is_empty() && !line.needs_retake && line.retake_comment.is_none(), "A new take answers the retake note");
    for name in ["b", "c", "d"] {
        line.install_take(take(name))?;
    }
    assert_eq!(history(&line), [("c", false), ("b", false), ("a", false)]);
    assert!(line.take_history.iter().all(|take| take.archived_at.is_some()));
    // The oldest unpinned take leaves first, whatever pins are newer or older.
    line.take_history[2].pinned = true;
    line.install_take(take("e"))?;
    assert_eq!(history(&line), [("d", false), ("c", false), ("a", true)]);
    line.take_history[0].pinned = true;
    line.install_take(take("f"))?;
    assert_eq!(history(&line), [("e", false), ("d", true), ("a", true)]);
    // A pinned active take moves into the history pinned.
    line.take.pinned = true;
    line.install_take(take("g"))?;
    assert_eq!(history(&line), [("f", true), ("d", true), ("a", true)]);
    // Three pinned earlier takes: a new one is refused and nothing changes.
    let full = line.clone();
    assert!(line.install_take(take("h")).is_err());
    assert_eq!(line, full);
    // Restoring swaps the takes with their own settings and pins, and closes the retake.
    line.take.volume = 0.5;
    line.take_history[1].volume = 0.25;
    line.take.pinned = false;
    line.take_history[2].pinned = false;
    line.needs_retake = true;
    line.restore_take(1)?;
    assert_eq!((line.take.id.as_deref(), line.take.volume, line.take.pinned, line.take.archived_at), (Some("d"), 0.25, true, None));
    assert_eq!(history(&line), [("g", false), ("f", true), ("a", false)]);
    assert_eq!(line.take_history[0].volume, 0.5);
    assert!(!line.needs_retake);
    assert!(line.restore_take(3).is_err());
    // Without an active take, a restore only takes the earlier one out of the history.
    let mut empty = Line { take: Take::default(), take_history: vec![take("saved")], ..line.clone() };
    empty.restore_take(0)?;
    assert_eq!((empty.take.id.as_deref(), empty.take_history.len()), (Some("saved"), 0));
    Ok(())
}

#[test]
fn a_new_recording_keeps_the_mix_of_the_take_it_replaces() -> Result<()> {
    let mut state = State::new("Ann".into(), scene(), Vec::new());
    state.edit("Ann", Edit::InstallTake { line: 1, previous: None, take: Box::new(take("first")) }, true)?;
    let mut tuned = line(&state, 1);
    tuned.take = Take { volume: 0.37, pan: -0.64, effect_amount: 0.25, effect: "monster".into(), pitch: 3.0, pitch_mode: PitchMode::Override, inherit_role_effects: false, ..tuned.take };
    tuned.needs_retake = true;
    tuned.retake_comment = Some("More emotion".into());
    state.edit("Ann", Edit::UpdateLine { expected: line(&state, 1), line: tuned.clone() }, true)?;
    // A take recorded over an older take is refused; one over the current take installs.
    assert!(state.edit("Ann", Edit::InstallTake { line: 1, previous: None, take: Box::new(take("late")) }, true).is_err_and(|error| Error::find(&error) == Some(&Error::TakeChanged)));
    state.edit("Ann", Edit::InstallTake { line: 1, previous: Some("first".into()), take: Box::new(Take { volume: 1.0, trim_start: Some(0.2), trim_end: Some(1.0), ..take("second") }) }, true)?;
    let current = line(&state, 1);
    let replaced = &current.take;
    assert_eq!((replaced.id.as_deref(), replaced.trim_start), (Some("second"), Some(0.2)), "The recording and its trim are new");
    assert_eq!((replaced.volume, replaced.pan, replaced.effect_amount, replaced.effect.as_str(), replaced.pitch), (0.37, -0.64, 0.25, "monster", 3.0));
    assert_eq!((replaced.pitch_mode, replaced.inherit_role_effects), (PitchMode::Override, false));
    assert_eq!((current.needs_retake, current.retake_comment.as_deref()), (false, None));
    assert_eq!(current.take_history[0], Take { archived_at: current.take_history[0].archived_at, ..tuned.take });
    assert!(state.edit("Ann", Edit::InstallTake { line: 99, previous: None, take: Box::new(take("lost")) }, true).is_err_and(|error| Error::find(&error) == Some(&Error::LineUnavailable)));
    Ok(())
}

#[test]
fn retake_notes_need_a_take_and_fit_in_a_thousand_characters() -> Result<()> {
    let mut state = State::new("Ann".into(), scene(), Vec::new());
    let note = |state: &mut State, id: u64, needs: bool, comment: Option<String>| {
        let current = line(state, id);
        let marked = Line { needs_retake: needs, retake_comment: comment, ..current.clone() };
        state.edit("Ann", Edit::UpdateLine { expected: current, line: marked }, true)
    };
    assert!(refusal(note(&mut state, 1, true, None)).contains("Retake requires audio"));
    state.edit("Ann", Edit::InstallTake { line: 1, previous: None, take: Box::new(take("first")) }, true)?;
    note(&mut state, 1, true, Some("ж".repeat(1_000)))?;
    // Characters count as UTF-16 units, as in the original: an emoji takes two.
    note(&mut state, 1, true, Some("🎬".repeat(500)))?;
    let before = state.scene().clone();
    for comment in ["x".repeat(1_001), "🎬".repeat(501)] {
        assert!(note(&mut state, 1, true, Some(comment)).is_err());
    }
    assert!(note(&mut state, 1, false, Some("A note on a finished line".into())).is_err());
    assert_eq!(state.scene(), &before);
    // Clearing the note leaves the recording as it was.
    note(&mut state, 1, false, None)?;
    assert_eq!(line(&state, 1).take, before.lines[0].take);
    Ok(())
}

#[test]
fn scenes_refuse_mix_and_take_values_out_of_range() -> Result<()> {
    let changes: Vec<(&str, Box<dyn Fn(&mut Scene)>)> = vec![
        ("volume above 300 %", Box::new(|scene| scene.lines[0].take.volume = 3.01)),
        ("negative volume", Box::new(|scene| scene.lines[0].take.volume = -0.01)),
        ("pan past the right", Box::new(|scene| scene.lines[0].take.pan = 1.01)),
        ("pan not a number", Box::new(|scene| scene.lines[0].take.pan = f32::NAN)),
        ("effect amount", Box::new(|scene| scene.lines[0].take.effect_amount = f32::INFINITY)),
        ("unknown legacy effect", Box::new(|scene| scene.lines[0].take.effect = "unknown".into())),
        ("trim ending before it starts", Box::new(|scene| {
            scene.lines[0].take.trim_start = Some(1.0);
            scene.lines[0].take.trim_end = Some(0.5);
        })),
        ("trim with one end", Box::new(|scene| scene.lines[0].take.trim_end = None)),
        ("negative trim", Box::new(|scene| {
            scene.lines[0].take.trim_start = Some(-0.1);
            scene.lines[0].take.trim_end = Some(0.5);
        })),
        ("alignment past a day", Box::new(|scene| scene.lines[0].take.audio_start = Some(-crate::model::MAX_DURATION - 1.0))),
        ("project volume above 150 %", Box::new(|scene| scene.mix.dub.volume = 1.51)),
        ("project offset", Box::new(|scene| scene.mix.original.offset = f64::NAN)),
        ("ducking", Box::new(|scene| scene.mix.auto_duck_amount = 0.81)),
        ("noise strength", Box::new(|scene| { scene.noise_reduction.actors.insert("Ann".into(), crate::model::NoiseSetting { enabled: true, strength: 1.1 }); })),
        ("microphone delay", Box::new(|scene| { scene.take_latency.insert("Ann".into(), 5_001.0); })),
        ("four earlier takes", Box::new(|scene| scene.lines[0].take_history = (0..4).map(|index| take(&format!("h{index}"))).collect())),
        ("an earlier take without audio", Box::new(|scene| scene.lines[0].take_history = vec![Take::default()])),
        ("a take ID twice", Box::new(|scene| scene.lines[1].take = take("main"))),
        ("an empty take with an identity", Box::new(|scene| scene.lines[1].take = Take { id: Some("ghost".into()), ..Take::default() })),
        ("an unsafe take ID", Box::new(|scene| scene.lines[0].take.id = Some("../main".into()))),
        ("a claim by an invalid name", Box::new(|scene| scene.lines[0].claimed_by = Some(String::new()))),
        ("the same line ID twice", Box::new(|scene| scene.lines[1].id = 1)),
    ];
    let mut valid = scene();
    valid.lines[0].take = Take { trim_start: Some(0.0), trim_end: Some(1.5), volume: 3.0, pan: -1.0, ..take("main") };
    valid.mix.dub.volume = 1.5;
    valid.validate()?;
    for (label, change) in changes {
        let mut scene = valid.clone();
        change(&mut scene);
        assert!(scene.validate().is_err(), "{label}");
    }
    Ok(())
}

fn sine(amplitude: f32, seconds: f32, rate: u32, hz: f32, phase: f32) -> Vec<f32> {
    (0..(rate as f32 * seconds) as usize).map(|i| amplitude * (std::f32::consts::TAU * hz * i as f32 / rate as f32 + phase).sin()).collect()
}

fn both(samples: &[f32]) -> Vec<[f32; 2]> {
    samples.iter().map(|&value| [value, value]).collect()
}

fn left(samples: &[f32]) -> Vec<[f32; 2]> {
    samples.iter().map(|&value| [value, 0.0]).collect()
}

fn lufs(frames: &[[f32; 2]], rate: u32) -> f64 {
    crate::loudness::level(frames, rate).and_then(|level| level.lufs).expect("measurable")
}

#[test]
fn voice_loudness_follows_the_bs1770_calibration_and_gating() {
    // A full-scale 997 Hz sine in one channel reads −3.01 LUFS, at either rate.
    assert!((lufs(&left(&sine(1.0, 1.0, 48_000, 997.0, 0.0)), 48_000) + 3.01).abs() < 0.04);
    assert!((lufs(&left(&sine(0.1, 1.0, 44_100, 997.0, 0.0)), 44_100) + 23.01).abs() < 0.05);
    // Channels add up: the same signal in both is 3 dB louder.
    let voice = sine(0.1, 1.0, 48_000, 997.0, 0.0);
    let mono = lufs(&left(&voice), 48_000);
    assert!((lufs(&both(&voice), 48_000) - mono - 3.0103).abs() < 0.02);
    // Long silence around the voice is gated out.
    let mut padded = vec![0.0; 48_000 * 5];
    padded[96_000..144_000].copy_from_slice(&voice);
    assert!((lufs(&left(&padded), 48_000) - mono).abs() < 1.2);
    // A clip shorter than a gating block still gets a finite reading.
    assert!(lufs(&left(&sine(0.1, 0.15, 48_000, 997.0, 0.0)), 48_000).is_finite());
    assert!(lufs(&[[0.2, -0.1], [0.3, 0.0], [-0.25, 0.1]], 48_000).is_finite());
}

#[test]
fn voice_leveling_never_boosts_noise_or_overshoots_the_peak_ceiling() {
    use crate::loudness::{gain, level};
    let measure = |frames: Vec<[f32; 2]>| level(&frames, 48_000);
    // Nothing to measure, silence, near silence and broken samples stay at unity.
    assert_eq!(gain(measure(Vec::new())), 1.0);
    assert_eq!(gain(measure(vec![[0.0; 2]; 48_000])), 1.0);
    assert_eq!(gain(measure(both(&sine(0.001, 1.0, 48_000, 220.0, 0.0)))), 1.0);
    for broken in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        let mut frames = both(&sine(0.2, 1.0, 48_000, 220.0, 0.0));
        frames[100][1] = broken;
        assert!(measure(frames.clone()).is_none());
        assert_eq!(gain(measure(frames)), 1.0);
    }
    // A quiet voice rises at most 6 dB; a loud one falls at most 6 dB and stays under the ceiling.
    let quiet = gain(measure(both(&sine(0.025, 1.0, 48_000, 220.0, 0.0))));
    assert!(quiet > 1.0 && quiet <= 10f32.powf(6.0 / 20.0) + 1e-6);
    let loud = measure(both(&sine(0.8, 1.0, 48_000, 220.0, 0.0))).expect("level");
    assert!(gain(Some(loud)) >= 10f32.powf(-6.0 / 20.0) - 0.001);
    assert!(f64::from(gain(Some(loud))) * loud.true_peak <= 0.8 + 1e-6);
    // Too short to judge: never boosted.
    assert_eq!(gain(measure(both(&sine(0.02, 0.1, 48_000, 220.0, 0.0)))), 1.0);
    // Broadband noise and mains hum are not speech and are not raised.
    let mut seed = 917u32;
    let noise: Vec<f32> = (0..48_000)
        .map(|_| {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            0.03 * (seed as f32 / u32::MAX as f32 * 2.0 - 1.0)
        })
        .collect();
    let noise = measure(both(&noise)).expect("level");
    assert!(!noise.voiced && gain(Some(noise)) <= 1.0);
    let hum = measure(both(&sine(0.05, 1.0, 48_000, 50.0, 0.0))).expect("level");
    assert!(!hum.voiced);
    assert_eq!(gain(Some(hum)), 1.0);
}

#[test]
fn true_peaks_between_samples_cap_the_leveling_gain() {
    use crate::loudness::{gain, level};
    // 12 kHz at 45°: every sample misses the crest by 3 dB.
    let mut tone = sine(0.9, 1.0, 48_000, 12_000.0, std::f32::consts::FRAC_PI_4);
    let length = tone.len();
    for index in 0..960 {
        let fade = 0.5 - 0.5 * (std::f32::consts::PI * index as f32 / 960.0).cos();
        tone[index] *= fade;
        tone[length - 1 - index] *= fade;
    }
    let measured = level(&both(&tone), 48_000).expect("level");
    assert!(measured.true_peak > measured.peak * 1.3 && measured.true_peak < 0.95);
    assert!(f64::from(gain(Some(measured))) * measured.true_peak <= 0.8 + 1e-6);
    // A short loud burst in a long silence keeps the same headroom.
    let mut burst = vec![0.0; 96_000];
    burst[48_000..49_920].copy_from_slice(&sine(0.9, 0.04, 48_000, 12_000.0, std::f32::consts::FRAC_PI_4));
    let measured = level(&both(&burst), 48_000).expect("level");
    assert!(f64::from(gain(Some(measured))) * measured.true_peak <= 0.8 + 1e-6);
}

/// Energy of one frequency in a signal (Goertzel).
fn band(signal: &[f32], hz: f32) -> f32 {
    let coefficient = 2.0 * (std::f32::consts::TAU * hz / 48_000.0).cos();
    let (mut previous, mut before) = (0.0f32, 0.0f32);
    for sample in signal {
        let current = sample + coefficient * previous - before;
        before = previous;
        previous = current;
    }
    previous * previous + before * before - coefficient * previous * before
}

fn crossings(signal: &[f32]) -> usize {
    signal.windows(2).filter(|pair| pair[0] < 0.0 && pair[1] >= 0.0).count()
}

#[test]
fn effect_chains_follow_their_order_amounts_and_bypasses() {
    use crate::fx::render_chain;
    let rate = 48_000.0;
    let two_tones: Vec<f32> = sine(0.2, 1.0, 48_000, 100.0, 0.0).iter().zip(sine(0.2, 1.0, 48_000, 10_000.0, 0.0)).map(|(a, b)| a + b).collect();
    // Nothing active, a flat equalizer and a zero pitch leave the samples exactly as they were.
    assert_eq!(render_chain(&two_tones, 0.0, &[], rate), two_tones);
    let flat = Effect::new(EffectKind::Equalizer);
    assert_eq!(render_chain(&two_tones, 0.0, &[&flat], rate), two_tones);
    let unison = Effect::new(EffectKind::Pitch);
    assert_eq!(render_chain(&two_tones, 0.0, &[&unison], rate), two_tones);
    // The equalizer moves the balance between low and high bands, either way.
    let balance = |signal: &[f32]| band(&signal[4_800..], 10_000.0) / band(&signal[4_800..], 100.0);
    let mut bright = Effect::new(EffectKind::Equalizer);
    bright.parameters.gains = Some([-12.0, 0.0, 0.0, 0.0, 12.0]);
    let mut dark = Effect::new(EffectKind::Equalizer);
    dark.parameters.gains = Some([12.0, 0.0, 0.0, 0.0, -12.0]);
    let dry = balance(&two_tones);
    assert!(balance(&render_chain(&two_tones, 0.0, &[&bright], rate)) > dry * 8.0);
    assert!(balance(&render_chain(&two_tones, 0.0, &[&dark], rate)) < dry / 8.0);
    // A pitch stage an octave up doubles the frequency and keeps the length.
    let tone = sine(0.3, 1.0, 48_000, 220.0, 0.0);
    let mut octave = Effect::new(EffectKind::Pitch);
    octave.parameters.semitones = Some(12.0);
    let raised = render_chain(&tone, 0.0, &[&octave], rate);
    assert_eq!(raised.len(), tone.len());
    let ratio = crossings(&raised[4_800..43_200]) as f32 / crossings(&tone[4_800..43_200]) as f32;
    assert!((ratio - 2.0).abs() < 0.05, "ratio {ratio}");
    // Stages run in order: swapping two of them changes the sound.
    let voice: Vec<f32> = (1..=20).map(|n| sine(0.1 / n as f32, 1.0, 48_000, 150.0 * n as f32, 0.0)).fold(vec![0.0; 48_000], |sum, harmonic| sum.iter().zip(harmonic).map(|(a, b)| a + b).collect());
    let (radio, echo) = (effect("r", EffectKind::Radio, 1.0), effect("e", EffectKind::Echo, 1.0));
    let forward = render_chain(&voice, 0.0, &[&radio, &echo], rate);
    let backward = render_chain(&voice, 0.0, &[&echo, &radio], rate);
    assert_eq!(forward.len(), backward.len());
    assert!(forward.iter().zip(&backward).map(|(a, b)| (a - b).abs()).fold(0.0, f32::max) > 0.01);
    // A partial amount blends the full effect with the dry take (below the peak limit).
    let telephone = |amount: f32| render_chain(&voice, 0.0, &[&effect("t", EffectKind::Telephone, amount)], rate);
    let (wet, half) = (telephone(1.0), telephone(0.5));
    assert_eq!(wet.len(), half.len());
    for (index, (wet, half)) in wet.iter().zip(&half).enumerate() {
        let expected = 0.5 * wet + 0.5 * voice.get(index).copied().unwrap_or(0.0);
        assert!((half - expected).abs() < 1e-4, "sample {index}");
    }
    assert!(render_chain(&voice, 0.0, &[&effect("t", EffectKind::Telephone, 0.0)], rate) == voice);
}

#[test]
fn echoes_repeat_at_their_delay_with_falling_levels_and_add_their_tail() {
    use crate::fx::render_chain;
    let mut click = vec![0.0f32; 4_800];
    click[100] = 0.5;
    let mut echo = effect("e", EffectKind::Echo, 1.0);
    echo.parameters.delay = Some(0.2);
    echo.parameters.feedback = Some(0.5);
    let out = render_chain(&click, 0.0, &[&echo], 48_000.0);
    // Ten repeats bring the level under −60 dB; the tail holds all of them.
    let tail = voice::tail(&echo);
    assert!((tail - 2.0).abs() < 1e-6 && out.len() >= click.len() + 96_000);
    // A repeat may land a fraction of a sample late, as delay times are not whole samples.
    let peaks: Vec<f32> = (0..=4).map(|repeat| out[99 + repeat * 9_600..102 + repeat * 9_600].iter().map(|sample| sample.abs()).sum()).collect();
    assert!((peaks[1] / peaks[0] - 1.0).abs() < 1e-4, "The first repeat is as loud as the voice");
    for pair in peaks[1..].windows(2) {
        assert!((pair[1] / pair[0] - 0.5).abs() < 1e-3, "{peaks:?}");
    }
    let between: f32 = out[200..9_600].iter().map(|sample| sample.abs()).fold(0.0, f32::max);
    assert!(between < 1e-6, "Nothing between the repeats");
    // Two echoes add their tails.
    let twice = render_chain(&click, 0.0, &[&echo, &Effect { id: "e2".into(), ..echo.clone() }], 48_000.0);
    assert!(twice.len() >= click.len() + 2 * 96_000);
}

#[test]
fn legacy_single_effects_and_pitch_read_as_chains() {
    let scene = voiced();
    let mut line = scene.lines[0].clone();
    line.take.effects = None;
    line.take.effect = "monster".into();
    line.take.effect_amount = 0.5;
    line.take.pitch = -2.0;
    line.take.pitch_mode = PitchMode::Override;
    let before = line.clone();
    // The single effect becomes one stage with its amount, after the role's chain.
    let own = voice::Voice::of_take(&line.take);
    assert_eq!(own.effects.iter().map(|item| (item.id.as_str(), item.kind, item.amount)).collect::<Vec<_>>(), [("legacy", EffectKind::Monster, 0.5)]);
    assert_eq!(kinds(&scene, &line), [EffectKind::Robot, EffectKind::Monster]);
    assert_eq!(voice::resolve(&scene, &line, &line.take).0, -2.0);
    line.take.pitch_mode = PitchMode::Inherit;
    assert_eq!(voice::resolve(&scene, &line, &line.take).0, 3.0, "New takes inherit the role's pitch instead of adding to it");
    line.take.inherit_role_effects = false;
    assert_eq!(kinds(&scene, &line), [EffectKind::Monster]);
    // The editor shows the pitch as a first card without changing the take.
    let cards = voice::editor_effects(&scene, &own, true);
    assert_eq!(cards.iter().map(|item| item.kind).collect::<Vec<_>>(), [EffectKind::Pitch, EffectKind::Monster]);
    assert_eq!(cards[0].parameters.semitones, Some(-2.0));
    assert!(voice::editor_effects(&scene, &own, false).iter().all(|item| item.kind != EffectKind::Pitch));
    let mut taken = own.clone();
    taken.effects[0].id = "legacy-pitch".into();
    assert_eq!(voice::editor_effects(&scene, &taken, true)[0].id, "legacy-pitch-p", "Card ids stay unique");
    assert_eq!(before.take.effects, None);
    // Processing hears the pitch as the first stage.
    let processed = scene.effects_for(&before, &before.take);
    assert_eq!((processed[0].kind, processed[0].parameters.semitones), (EffectKind::Pitch, Some(-2.0)));
    assert!(voice::editor_effects(&scene, &voice::Voice { pitch: 0.0, ..own }, true).iter().all(|item| item.kind != EffectKind::Pitch));
}
