//! Scenario tests: rules. What a room allows each participant, what it takes from edits it
//! cannot trust, and what undo does when several people work on one scene.
use crate::archive::Store;
use crate::editor::{Patch, PresetOp, SceneOp};
use crate::free::{self, ClipMove, FreeOp, FreeRecording, MAX_CLIPS, MAX_TRACKS};
use crate::model::{Chain, Clip, EditorMode, Effect, EffectKind, FreeTrack, Line, MAX_LINE_ID, MAX_LINES, Mix, PitchMode, Preset, Quality, Scene, SceneKind, SourceMetadata, Take};
use crate::room::{Edit, Error, Guest, Host, Snapshot, State, delta};
use crate::subtitles::{self, Format};
use crate::voice::{self, Voice};
use crate::workspace::Library;
use anyhow::{Context, Result};
use std::time::{Duration, Instant};

fn scene() -> Scene {
    let mut scene = Scene::new("Scene".into());
    scene.roles = vec!["Hero".into(), "Friend".into()];
    for (id, role) in [(1, "Hero"), (2, "Friend"), (3, "Hero")] {
        let start = id as f64 * 10.0;
        scene.lines.push(Line { id, character: role.into(), caption: format!("Line {id}"), start, end: start + 2.0, ..Line::default() });
    }
    scene
}

/// A room in Edit mode whose host is Hal.
fn editing() -> State {
    State::new("Hal".into(), Scene { editor_mode: EditorMode::Edit, ..scene() }, Vec::new())
}

fn take(name: &str, by: &str) -> Take {
    Take { asset: Some(format!("recordings/{name}.wav")), id: Some(name.into()), recorded_by: Some(by.into()), duration: Some(2.0), ..Take::default() }
}

fn line(state: &State, id: u64) -> Line {
    state.scene().lines.iter().find(|line| line.id == id).cloned().expect("line")
}

fn ids(lines: &[Line]) -> Vec<u64> {
    lines.iter().map(|line| line.id).collect()
}

fn new_line(role: &str) -> Line {
    Line { character: role.into(), caption: "New".into(), start: 50.0, end: 52.0, ..Line::default() }
}

fn update(state: &State, id: u64, change: impl FnOnce(&mut Line)) -> Edit {
    let expected = line(state, id);
    let mut line = expected.clone();
    change(&mut line);
    Edit::UpdateLine { expected, line }
}

fn both(state: &State) -> (Scene, Vec<Line>) {
    (state.scene().clone(), state.trash().to_vec())
}

fn reason<T>(result: Result<T>) -> Option<Error> {
    Error::find(&result.err().expect("refused")).cloned()
}

fn refusal<T>(result: Result<T>) -> String {
    format!("{:#}", result.err().expect("refused"))
}

/// A Free scene: track A is Ann's, B is Bob's and C is free. Ann recorded "ann" on A and Bob
/// recorded "bob" on B.
fn free_scene() -> Scene {
    let mut scene = Scene::with_kind("Free".into(), SceneKind::Free);
    scene.tracks = [("a", Some("Ann")), ("b", Some("Bob")), ("c", None)]
        .map(|(id, holder)| FreeTrack { claimed_by: holder.map(str::to_owned), ..FreeTrack::new(id.into(), id.to_uppercase()) })
        .to_vec();
    scene.clips = vec![clip("ann", "a", "Ann", 0.0, 4.0), clip("bob", "b", "Bob", 1.0, 4.0)];
    scene
}

/// The whole of a recording of `by`, `length` seconds long.
fn clip(id: &str, track: &str, by: &str, start: f64, length: f64) -> Clip {
    Clip { id: id.into(), created: 1, ..free::recorded_clip(track, format!("recordings/{id}.wav"), length, start, by, None, None) }
}

fn shift(clip: &str, track: &str, start: f64) -> Edit {
    Edit::Free(FreeOp::MoveClips(vec![ClipMove { clip: clip.into(), track: track.into(), start }]))
}

/// Xorshift, so that a failing sequence repeats.
struct Dice(u64);

impl Dice {
    fn roll(&mut self, bound: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % bound.max(1) as u64) as usize
    }
}

#[test]
fn a_guests_new_line_cannot_stop_the_host_from_saving() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let library = Library::open(&Store::new(directory.path().join("store"))?)?;
    let id = uuid::Uuid::new_v4().to_string();
    let mut state = editing();
    library.save(&id, state.scene(), state.trash())?;
    // Refused or taken without the path, either will do.
    let _ = state.edit("Bob", Edit::Scene(SceneOp::CreateLine(Line { reference: Some("../evil.wav".into()), ..new_line("Hero") })), false);
    library.save(&id, state.scene(), state.trash()).context("The host saves after the guest's line")?;
    // A proper path to a file that no line of the scene uses is no better: nobody has it.
    state.edit("Bob", Edit::Scene(SceneOp::CreateLine(Line { reference: Some("media/nowhere.wav".into()), ..new_line("Hero") })), false)?;
    assert!(state.scene().lines.iter().all(|line| line.reference.is_none()));
    Ok(())
}

#[test]
fn a_new_line_arrives_without_takes_or_claims_under_a_number_of_its_own() -> Result<()> {
    let trash = vec![Line { id: 7, ..new_line("Friend") }];
    let mut state = State::new("Hal".into(), Scene { editor_mode: EditorMode::Edit, ..scene() }, trash);
    let forged = Line { id: 7, claimed_by: Some("Hal".into()), take: take("forged", "Hal"), take_history: vec![take("older", "Hal")], ..new_line("Hero") };
    state.edit("Bob", Edit::Scene(SceneOp::CreateLine(forged)), false)?;
    // Number 7 belongs to the line in the trash, which stays restorable.
    assert_eq!((ids(&state.scene().lines), ids(state.trash())), (vec![1, 2, 3, 8], vec![7]));
    assert_eq!(line(&state, 8), Line { id: 8, ..new_line("Hero") });
    // A copy of a line keeps the voice file the scene already uses.
    let mut voiced = scene();
    voiced.editor_mode = EditorMode::Edit;
    voiced.lines[0].reference = Some("media/voice.wav".into());
    let mut copies = State::new("Hal".into(), voiced, Vec::new());
    copies.edit("Bob", Edit::Scene(SceneOp::CreateLine(Line { reference: Some("media/voice.wav".into()), ..new_line("Hero") })), false)?;
    assert_eq!(line(&copies, 4).reference.as_deref(), Some("media/voice.wav"));
    // A line without a recording cannot ask for a retake.
    let before = both(&state);
    for flagged in [Line { needs_retake: true, ..new_line("Hero") }, Line { retake_comment: Some("Louder".into()), ..new_line("Hero") }] {
        assert!(state.edit("Bob", Edit::Scene(SceneOp::CreateLine(flagged)), false).is_err());
        assert_eq!(both(&state), before);
    }
    Ok(())
}

#[test]
fn no_line_number_stops_later_lines() -> Result<()> {
    // A project file can hold such a line even though the room numbers new ones itself.
    let mut start = Scene { editor_mode: EditorMode::Edit, ..scene() };
    start.lines[2].id = MAX_LINE_ID;
    let mut full = State::new("Hal".into(), start, Vec::new());
    full.edit("Hal", Edit::Scene(SceneOp::CreateLine(new_line("Hero"))), true)?;
    full.edit("Hal", Edit::ImportLines(vec![new_line("Hero"); 2]), true)?;
    assert_eq!(ids(&full.scene().lines), [1, 2, MAX_LINE_ID, 3, 4, 5]);
    let mut state = editing();
    let _ = state.edit("Bob", Edit::Scene(SceneOp::CreateLine(Line { id: 9_007_199_254_740_990, ..new_line("Hero") })), false);
    state.edit("Hal", Edit::Scene(SceneOp::CreateLine(new_line("Hero"))), true).context("Adding a line")?;
    state.edit("Hal", Edit::ImportLines(vec![new_line("Hero")]), true).context("Importing a line")
}

/// Bob owns the role of line 1, whose take Ann recorded.
fn anns_take_on_bobs_line() -> State {
    let mut scene = scene();
    scene.role_claims.insert("Hero".into(), "Bob".into());
    scene.lines[0].take = take("one", "Ann");
    let preset = Preset { id: "p".into(), name: "Radio".into(), effects: vec![Effect::new(EffectKind::Radio)], pitch: Some(2.0), created_by: "Hal".into(), revision: 1, icon: None, role: None };
    scene.voice_presets.insert("p".into(), preset);
    State::new("Hal".into(), scene, Vec::new())
}

#[test]
fn owners_edit_and_mix_a_line_and_recorders_keep_the_voice_of_their_take() -> Result<()> {
    let mut state = anns_take_on_bobs_line();
    let edit = update(&state, 1, |line| {
        line.caption = "Bob's words".into();
        line.take.volume = 0.5;
        line.take.trim_enabled = false;
    });
    state.edit("Bob", edit, false)?;
    let edited = line(&state, 1);
    assert_eq!((edited.caption.as_str(), edited.take.volume, edited.take.trim_enabled), ("Bob's words", 0.5, false));
    // Ann no longer owns the line: her voice change arrives, her text and timing do not.
    let edit = update(&state, 1, |line| {
        voice::link(&mut line.take, "p", true);
        line.caption = "Ann's words".into();
        line.end += 1.0;
    });
    state.edit("Ann", edit, false)?;
    let voiced = line(&state, 1);
    assert_eq!((voiced.caption.as_str(), voiced.end, voiced.take.voice_preset_id.as_deref()), ("Bob's words", 12.0, Some("p")));
    // Someone who neither owns nor recorded it changes nothing.
    assert!(state.edit("Cid", update(&state, 1, |line| line.take.volume = 0.1), false).is_err());
    assert_eq!(line(&state, 1), voiced);
    Ok(())
}

#[test]
fn owners_cannot_change_the_voice_or_the_author_of_someone_elses_take() {
    let changes: [(&str, fn(&mut Take)); 4] = [
        ("links a preset", |take| voice::link(take, "p", true)),
        ("adds an effect", |take| take.effects = Some(vec![Effect::new(EffectKind::Robot)])),
        ("changes the pitch", |take| (take.pitch, take.pitch_mode) = (5.0, PitchMode::Override)),
        ("signs it", |take| take.recorded_by = Some("Bob".into())),
    ];
    let mut passed = Vec::new();
    // Her previous takes are hers as well; he may still bring one back or drop it as it is.
    let mut state = anns_take_on_bobs_line();
    state.edit("Hal", Edit::InstallTake { line: 1, previous: Some("one".into()), take: Box::new(take("two", "Hal")) }, true).expect("a second take");
    assert_eq!(reason(state.edit("Bob", update(&state, 1, |line| line.take_history[0].pitch = 3.0), false)), Some(Error::NotYours));
    state.edit("Bob", update(&state, 1, |line| line.restore_take(0).expect("restored")), false).expect("Bob brings Ann's take back");
    state.edit("Bob", update(&state, 1, |line| line.take_history.clear()), false).expect("Bob drops Hal's take");
    assert_eq!(line(&state, 1).take.id.as_deref(), Some("one"));
    for (name, change) in changes {
        let mut state = anns_take_on_bobs_line();
        let before = line(&state, 1).take;
        let _ = state.edit("Bob", update(&state, 1, |line| change(&mut line.take)), false);
        let after = line(&state, 1).take;
        if (Voice::of_take(&after), &after.recorded_by) != (Voice::of_take(&before), &before.recorded_by) {
            passed.push(name);
        }
    }
    assert!(passed.is_empty(), "Bob {} on Ann's take", passed.join(", "));
}

#[test]
fn only_the_host_and_moderators_reveal_someone_elses_take() -> Result<()> {
    let mut state = anns_take_on_bobs_line();
    state.edit("Hal", Edit::BlindMode(true), true)?;
    let _ = state.edit("Bob", update(&state, 1, |line| line.take.blind_revealed = true), false);
    assert!(!line(&state, 1).take.blind_revealed);
    Ok(())
}

#[test]
fn a_deleted_line_is_restorable_after_its_preset_is_undone() -> Result<()> {
    let mut start = Scene { editor_mode: EditorMode::Edit, ..scene() };
    start.role_claims.insert("Hero".into(), "Bob".into());
    start.lines[0].take = take("one", "Bob");
    let mut state = State::new("Hal".into(), start, Vec::new());
    let create = PresetOp::Create { id: "p".into(), name: "Radio".into(), icon: None, effects: vec![Effect::new(EffectKind::Radio)], pitch: None, created_by: String::new() };
    state.edit("Ann", Edit::Scene(SceneOp::Preset(create)), false)?;
    state.edit("Bob", update(&state, 1, |line| voice::link(&mut line.take, "p", false)), false)?;
    state.edit("Bob", Edit::Scene(SceneOp::DeleteLines(vec![1])), false)?;
    let _ = state.edit("Ann", Edit::UndoCaptionEdit, false);
    state.edit("Hal", Edit::Scene(SceneOp::RestoreLines(vec![1])), true).context("Restoring the line")?;
    let restored = line(&state, 1);
    let sound: Vec<EffectKind> = state.scene().effects_for(&restored, &restored.take).iter().map(|effect| effect.kind).collect();
    assert_eq!(sound, [EffectKind::Radio], "It sounds as it did when it was deleted");
    Ok(())
}

#[test]
fn undoing_a_deletion_follows_what_became_of_the_role_meanwhile() -> Result<()> {
    let delete = || Edit::Scene(SceneOp::DeleteLines(vec![2]));
    let rename = |to: &str| Edit::Scene(SceneOp::RenameTrack { from: "Friend".into(), to: to.into() });
    // Bob renames the role while Ann's deleted line lies in the trash.
    let mut state = editing();
    state.edit("Ann", delete(), false)?;
    state.edit("Bob", rename("Buddy"), false)?;
    state.edit("Ann", Edit::UndoCaptionEdit, false)?;
    assert_eq!(ids(&state.scene().lines), [1, 2, 3], "The line is back in its place");
    assert_eq!(line(&state, 2).character, "Buddy");
    // Its rename spanned the trash, where the line no longer is.
    let before = both(&state);
    assert_eq!(reason(state.edit("Bob", Edit::UndoCaptionEdit, false)), Some(Error::Conflict));
    assert_eq!(both(&state), before);
    state.edit("Ann", Edit::Redo, false)?;
    state.edit("Bob", Edit::UndoCaptionEdit, false)?;
    assert_eq!((state.scene().roles.as_slice(), state.trash()[0].character.as_str()), (["Hero".to_owned(), "Friend".to_owned()].as_slice(), "Friend"));
    // Merged into Hero, the line comes back as Hero's.
    let mut state = editing();
    state.edit("Ann", delete(), false)?;
    state.edit("Bob", rename("Hero"), false)?;
    state.edit("Ann", Edit::UndoCaptionEdit, false)?;
    assert_eq!((state.scene().roles.as_slice(), line(&state, 2).character.as_str()), (["Hero".to_owned()].as_slice(), "Hero"));
    // The role is gone: nothing is undone by half, and a restore brings the role back.
    let mut state = editing();
    state.edit("Ann", delete(), false)?;
    state.edit("Bob", Edit::Scene(SceneOp::DeleteTrack { role: "Friend".into(), transfer: None }), false)?;
    let before = both(&state);
    assert!(state.edit("Ann", Edit::UndoCaptionEdit, false).is_err());
    assert_eq!(both(&state), before);
    state.edit("Hal", Edit::Scene(SceneOp::RestoreLines(vec![2])), true)?;
    assert_eq!(state.scene().roles, ["Hero", "Friend"]);
    state.scene().validate()
}

/// A scene opened from a subtitle file whose only actor has a name of `length` letters.
fn imported(length: usize) -> Result<(State, String)> {
    let text = format!(
        "[Events]\nFormat: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text\n\
         Dialogue: 0,0:00:01.00,0:00:02.00,Default,{},0,0,0,,Hello\n",
        "n".repeat(length)
    );
    let mut state = editing();
    state.edit("Hal", Edit::ImportLines(subtitles::parse(&text, Format::Ass)?), true)?;
    let role = line(&state, 4).character;
    Ok((state, role))
}

#[test]
fn imported_roles_with_long_names_take_lines_like_any_other() -> Result<()> {
    let (state, role) = imported(55)?;
    let ops = [
        SceneOp::CreateLine(new_line(&role)),
        SceneOp::SetCharacter { ids: vec![1], character: role.clone() },
        SceneOp::DeleteTrack { role: "Friend".into(), transfer: Some(role.clone()) },
    ];
    let mut refused = Vec::new();
    for op in ops {
        let mut state = State::new("Hal".into(), state.scene().clone(), Vec::new());
        if let Err(error) = state.edit("Hal", Edit::Scene(op), true) {
            refused.push(format!("{error:#}"));
        }
    }
    assert!(refused.is_empty(), "{refused:?}");
    // Another role merges into it, while a new role still needs a short name.
    let (mut state, role) = imported(55)?;
    state.edit("Hal", Edit::Scene(SceneOp::RenameTrack { from: "Friend".into(), to: role.clone() }), true)?;
    assert_eq!(line(&state, 2).character, role);
    assert!(state.edit("Hal", Edit::Scene(SceneOp::CreateLine(new_line(&"m".repeat(41)))), true).is_err());
    Ok(())
}

#[test]
fn imported_roles_with_long_names_have_a_voice() -> Result<()> {
    let (mut state, role) = imported(90)?;
    state.edit("Hal", Edit::Scene(SceneOp::RoleVoice { role: role.clone(), effects: Vec::new(), pitch: 2.0, icon: None }), true)?;
    assert_eq!(voice::role_voice(state.scene(), &role).0, 2.0);
    // Letters outside the basic plane count twice in the limit of a name.
    let (mut state, wide) = (state, "\u{1F600}".repeat(50));
    state.edit("Hal", Edit::ImportLines(vec![new_line(&wide)]), true)?;
    state.edit("Hal", Edit::Scene(SceneOp::RoleVoice { role: wide.clone(), effects: Vec::new(), pitch: 3.0, icon: None }), true)?;
    assert_eq!(voice::role_voice(state.scene(), &wide).0, 3.0);
    Ok(())
}

#[test]
fn a_track_that_is_gone_cannot_be_renamed() -> Result<()> {
    let rename = |to: &str| Edit::Scene(SceneOp::RenameTrack { from: "Hero".into(), to: to.into() });
    let mut state = editing();
    state.edit("Ann", rename("Lead"), false)?;
    let late = state.edit("Bob", rename("Main"), false);
    assert_eq!(state.scene().roles, ["Lead", "Friend"]);
    assert!(late.is_err(), "Bob hears that his rename did not happen");
    Ok(())
}

#[test]
fn a_guests_undo_stays_within_the_mode_of_the_room() -> Result<()> {
    let edits = [SceneOp::ProjectMix(Mix { auto_duck_amount: 0.7, ..Mix::default() }), SceneOp::DeleteTrack { role: "Friend".into(), transfer: None }];
    let mut changed = Vec::new();
    for op in edits {
        let name = format!("{op:?}");
        let mut state = editing();
        state.edit("Bob", Edit::Scene(op.clone()), false)?;
        state.edit("Hal", Edit::SetEditMode(false), true)?;
        let before = both(&state);
        assert!(state.edit("Bob", Edit::Scene(op), false).is_err(), "Bob may not do it directly");
        let _ = state.edit("Bob", Edit::UndoCaptionEdit, false);
        if both(&state) != before {
            changed.push(name);
        }
    }
    assert!(changed.is_empty(), "Undone in Dub mode: {changed:?}");
    Ok(())
}

#[test]
fn a_guests_undo_leaves_tracks_others_hold_alone() -> Result<()> {
    let mut start = free_scene();
    start.tracks[2].claimed_by = Some("Bob".into());
    let mut state = State::new("Hal".into(), start, Vec::new());
    state.edit("Bob", shift("bob", "c", 1.0), false)?;
    state.edit("Hal", Edit::Free(FreeOp::ClaimTrack { track: "b".into(), release: true }), true)?;
    state.edit("Cid", Edit::Free(FreeOp::ClaimTrack { track: "b".into(), release: false }), false)?;
    assert_eq!(reason(state.edit("Bob", shift("bob", "b", 1.0), false)), Some(Error::TrackClaimed { by: "Cid".into() }));
    let _ = state.edit("Bob", Edit::UndoCaptionEdit, false);
    assert_eq!(free::clips_on(state.scene(), "b").count(), 0, "Nothing lands on Cid's track");
    Ok(())
}

#[test]
fn a_former_owners_undo_leaves_the_line_to_its_new_owner() -> Result<()> {
    let mut start = scene();
    start.role_claims.insert("Hero".into(), "Bob".into());
    let mut state = State::new("Hal".into(), start, Vec::new());
    state.edit("Bob", update(&state, 1, |line| line.caption = "Agreed text".into()), false)?;
    state.edit("Hal", Edit::ClaimRole { role: "Hero".into(), release: true }, true)?;
    state.edit("Cid", Edit::ClaimRole { role: "Hero".into(), release: false }, false)?;
    assert!(state.edit("Bob", update(&state, 1, |line| line.caption = "Line 1".into()), false).is_err());
    let _ = state.edit("Bob", Edit::UndoCaptionEdit, false);
    assert_eq!(line(&state, 1).caption, "Agreed text");
    Ok(())
}

#[test]
fn a_guests_undo_leaves_the_voice_of_a_role_to_its_new_owner() -> Result<()> {
    let voice = |pitch: f32| Edit::Scene(SceneOp::RoleVoice { role: "Hero".into(), effects: Vec::new(), pitch, icon: None });
    let mut start = scene();
    start.role_claims.insert("Hero".into(), "Bob".into());
    let mut state = State::new("Hal".into(), start, Vec::new());
    state.edit("Bob", voice(2.0), false)?;
    state.edit("Bob", voice(4.0), false)?;
    state.edit("Bob", Edit::UndoCaptionEdit, false)?;
    assert_eq!(voice::role_voice(state.scene(), "Hero").0, 2.0, "While the role is his he undoes as before");
    state.edit("Hal", Edit::ClaimRole { role: "Hero".into(), release: true }, true)?;
    state.edit("Cid", Edit::ClaimRole { role: "Hero".into(), release: false }, false)?;
    for step in [Edit::UndoCaptionEdit, Edit::Redo] {
        assert_eq!(reason(state.edit("Bob", step, false)), Some(Error::NotYours));
        assert_eq!(voice::role_voice(state.scene(), "Hero").0, 2.0);
    }
    Ok(())
}

#[test]
fn guests_still_undo_what_only_the_edit_itself_put_out_of_their_reach() -> Result<()> {
    // Without her take Ann has no more rights on Bob's line than anyone, but it comes back.
    let mut state = anns_take_on_bobs_line();
    let before = both(&state);
    state.edit("Ann", update(&state, 1, |line| line.take = Take::default()), false)?;
    state.edit("Ann", Edit::UndoCaptionEdit, false)?;
    assert_eq!(both(&state), before);
    // Bob gives his line to a role nobody holds, and takes it back.
    state.edit("Bob", Edit::Scene(SceneOp::SetCharacter { ids: vec![3], character: "New".into() }), false)?;
    state.edit("Bob", Edit::UndoCaptionEdit, false)?;
    assert_eq!(both(&state), before);
    state.edit("Bob", Edit::Scene(SceneOp::SetCharacter { ids: vec![3], character: "Friend".into() }), false)?;
    state.edit("Cid", Edit::ClaimRole { role: "Friend".into(), release: false }, false)?;
    assert_eq!(reason(state.edit("Bob", Edit::UndoCaptionEdit, false)), Some(Error::NotYours), "It is Cid's by now");
    // Deleting a preset gives the takes of others a copy of its sound, and undo the link.
    let mut state = anns_take_on_bobs_line();
    let create = PresetOp::Create { id: "q".into(), name: "Cave".into(), icon: None, effects: Vec::new(), pitch: Some(1.0), created_by: String::new() };
    state.edit("Cid", Edit::Scene(SceneOp::Preset(create)), false)?;
    state.edit("Ann", update(&state, 1, |line| voice::link(&mut line.take, "q", true)), false)?;
    let before = both(&state);
    state.edit("Cid", Edit::Scene(SceneOp::Preset(PresetOp::Delete { id: "q".into() })), false)?;
    state.edit("Cid", Edit::UndoCaptionEdit, false)?;
    assert_eq!(both(&state), before);
    // A track added without holding it, and a held one with its clips.
    let mut state = State::new("Hal".into(), free_scene(), Vec::new());
    let before = both(&state);
    state.edit("Cid", Edit::Free(FreeOp::AddTrack { id: "d".into(), name: "D".into(), claim: false }), false)?;
    state.edit("Cid", Edit::UndoCaptionEdit, false)?;
    state.edit("Bob", Edit::Free(FreeOp::DeleteTrack { track: "b".into() }), false)?;
    state.edit("Bob", Edit::UndoCaptionEdit, false)?;
    assert_eq!(both(&state), before);
    Ok(())
}

#[test]
fn undoing_a_claim_never_takes_a_track_or_role_from_its_next_holder() -> Result<()> {
    let hold = |release| Edit::Free(FreeOp::ClaimTrack { track: "c".into(), release });
    let mut state = State::new("Hal".into(), free_scene(), Vec::new());
    state.edit("Bob", hold(false), false)?;
    state.edit("Hal", hold(true), true)?;
    state.edit("Cid", hold(false), false)?;
    let before = state.scene().clone();
    for (author, host) in [("Bob", false), ("Hal", true)] {
        assert_eq!(reason(state.edit(author, Edit::UndoCaptionEdit, host)), Some(Error::Conflict), "{author}");
        assert_eq!(state.scene(), &before);
    }
    let role = |release| Edit::ClaimRole { role: "Hero".into(), release };
    let mut state = State::new("Hal".into(), scene(), Vec::new());
    state.edit("Bob", role(false), false)?;
    state.edit("Hal", role(true), true)?;
    state.edit("Cid", role(false), false)?;
    for (author, host) in [("Bob", false), ("Hal", true)] {
        assert_eq!(reason(state.edit(author, Edit::UndoCaptionEdit, host)), Some(Error::Conflict), "{author}");
        assert_eq!(state.scene().role_claims.get("Hero").map(String::as_str), Some("Cid"));
    }
    Ok(())
}

#[test]
fn blind_mode_hides_the_take_history_as_well() -> Result<()> {
    let mut audible = Vec::new();
    for (name, hide, author, host) in [("Blind Mode", Edit::BlindMode(true), "Hal", true), ("hiding one's own takes", Edit::BlindPreference(true), "Ann", false)] {
        let mut state = State::new("Hal".into(), scene(), Vec::new());
        state.edit("Hal", Edit::InstallTake { line: 1, previous: None, take: Box::new(take("one", "Ann")) }, true)?;
        state.edit("Hal", Edit::RevealTakes, true)?;
        state.edit("Hal", Edit::InstallTake { line: 1, previous: Some("one".into()), take: Box::new(take("two", "Ann")) }, true)?;
        assert_eq!(line(&state, 1).take_history.len(), 1);
        state.edit(author, hide, host)?;
        if line(&state, 1).take_history[0].blind_revealed {
            audible.push(name);
        }
    }
    assert!(audible.is_empty(), "Ann's earlier take is still revealed after {}", audible.join(" and "));
    // Nor does a line come back from the trash with a take everyone hears.
    let revealed = Line { id: 9, take: Take { blind_revealed: true, ..take("old", "Ann") }, ..new_line("Hero") };
    let mut state = State::new("Hal".into(), scene(), vec![revealed]);
    state.edit("Hal", Edit::BlindMode(true), true)?;
    assert!(!state.trash()[0].take.blind_revealed);
    Ok(())
}

#[test]
fn reveals_and_hiding_reach_the_right_takes_and_clips_and_undo() -> Result<()> {
    let mut dub = scene();
    dub.lines[0].take = take("one", "Ann");
    dub.lines[1].take = take("two", "Bob");
    // Whether Ann's and Bob's recordings are revealed.
    let shown = |state: &State| -> [bool; 2] {
        let scene = state.scene();
        if scene.free() { ["ann", "bob"].map(|id| free::clip(scene, id).expect("clip").revealed) } else { [1, 2].map(|id| line(state, id).take.blind_revealed) }
    };
    for start in [dub, free_scene()] {
        let mut state = State::new("Hal".into(), start, Vec::new());
        state.edit("Hal", Edit::RevealTakes, true)?;
        assert_eq!(shown(&state), [true, true]);
        assert!(state.scene().lines.iter().all(|line| line.take.asset.is_some() || !line.take.blind_revealed), "Nothing to reveal without a take");
        state.edit("Hal", Edit::UndoCaptionEdit, true)?;
        assert_eq!(shown(&state), [false, false], "An accidental reveal is undone");
        state.edit("Hal", Edit::Redo, true)?;
        state.edit("Ann", Edit::BlindPreference(true), false)?;
        assert_eq!(shown(&state), [false, true], "Ann hides her own only");
        assert_eq!(state.scene().blind_players, ["Ann"]);
        state.edit("Ann", Edit::BlindPreference(true), false)?;
        assert_eq!(state.scene().blind_players, ["Ann"], "Listed once");
        state.edit("Hal", Edit::BlindMode(true), true)?;
        assert_eq!(shown(&state), [false, false]);
        // Leaving Blind Mode reveals nothing by itself.
        state.edit("Hal", Edit::BlindMode(false), true)?;
        state.edit("Ann", Edit::BlindPreference(false), false)?;
        assert_eq!((shown(&state), state.scene().blind_players.len()), ([false, false], 0));
    }
    Ok(())
}

#[test]
fn a_clip_is_heard_by_its_recorder_and_by_others_unless_hidden() {
    // (Blind Mode, Ann hides her takes, the clip is revealed, who listens, without a room, heard)
    let cases = [
        (false, false, false, "Bob", false, true),
        (true, false, false, "Bob", false, false),
        (false, true, false, "Bob", false, false),
        (true, true, true, "Bob", false, true),
        (true, true, false, "Ann", false, true),
        (true, true, false, "Bob", true, true),
        (true, false, false, "", false, false),
    ];
    for (blind, hides, revealed, viewer, local, heard) in cases {
        let mut scene = free_scene();
        scene.blind_mode = blind;
        scene.blind_players = if hides { vec!["Ann".into()] } else { vec!["Cid".into()] };
        scene.clips[0].revealed = revealed;
        assert_eq!(free::can_hear(&scene, &scene.clips[0], viewer, local), heard, "{blind} {hides} {revealed} {viewer} {local}");
    }
}

#[test]
fn an_import_under_protected_timings_is_refused_or_can_be_undone() -> Result<()> {
    let mut state = editing();
    state.edit("Hal", Edit::ProtectTimings(true), true)?;
    let before = both(&state);
    if state.edit("Hal", Edit::ImportLines(vec![new_line("Hero")]), true).is_ok() {
        state.edit("Hal", Edit::UndoCaptionEdit, true).context("Undoing the import")?;
    }
    assert_eq!(both(&state), before);
    Ok(())
}

#[test]
fn imported_lines_replace_the_placeholder_role_and_continue_the_numbering() -> Result<()> {
    let import = |roles: &[&str]| Edit::ImportLines(roles.iter().map(|role| new_line(role)).collect());
    let mut empty = Scene::new("New".into());
    empty.roles = vec!["Character".into()];
    let mut state = State::new("Hal".into(), empty.clone(), vec![Line { id: 9, ..new_line("Friend") }]);
    state.edit("Hal", import(&["Ann", "Bob", "Ann"]), true)?;
    assert_eq!(state.scene().roles, ["Ann", "Bob"], "The placeholder of a new scene goes");
    assert_eq!(ids(&state.scene().lines), [10, 11, 12], "Line 9 of the trash keeps its number");
    // A role called Character that has lines, or stands beside others, is not a placeholder.
    state = State::new("Hal".into(), Scene { lines: vec![Line { id: 1, ..new_line("Character") }], ..empty.clone() }, Vec::new());
    state.edit("Hal", import(&["Ann"]), true)?;
    assert_eq!(state.scene().roles, ["Character", "Ann"]);
    state = State::new("Hal".into(), Scene { roles: vec!["Character".into(), "Friend".into()], ..empty }, Vec::new());
    state.edit("Hal", import(&["Ann"]), true)?;
    assert_eq!(state.scene().roles, ["Character", "Friend", "Ann"]);
    // A scene holds 2,000 lines: an import that does not fit adds none of them.
    let mut state = State::new("Hal".into(), scene(), Vec::new());
    let before = both(&state);
    let many = |count: usize| Edit::ImportLines(vec![new_line("Hero"); count]);
    for count in [0, MAX_LINES - 2, MAX_LINES + 1] {
        assert!(state.edit("Hal", many(count), true).is_err(), "{count}");
        assert_eq!(both(&state), before);
    }
    state.edit("Hal", many(MAX_LINES - 3), true)?;
    assert_eq!(state.scene().lines.len(), MAX_LINES);
    Ok(())
}

#[test]
fn removing_a_background_returns_to_the_scenes_own() -> Result<()> {
    let mut start = scene();
    start.media.base_backing = Some("media/own.m4a".into());
    start.media.backing = Some("media/own.m4a".into());
    let mut state = State::new("Hal".into(), start, Vec::new());
    let source = |duration: f64, name: &str| SourceMetadata { name: name.into(), duration, size: 9 };
    let set = |metadata| Edit::SetBacking(Some(("media/music.m4a".to_owned(), metadata)));
    state.edit("Hal", set(source(30.0, "music.m4a")), true)?;
    assert_eq!((state.scene().media.backing.as_deref(), state.scene().audio_metadata["backing"].duration), (Some("media/music.m4a"), 30.0));
    let before = state.scene().clone();
    for bad in [source(-1.0, "a"), source(f64::NAN, "a"), source(90_000.0, "a"), source(1.0, &"n".repeat(201))] {
        assert!(state.edit("Hal", set(bad), true).is_err());
        assert_eq!(state.scene(), &before);
    }
    state.edit("Hal", Edit::SetBacking(None), true)?;
    assert_eq!(state.scene().media.backing.as_deref(), Some("media/own.m4a"));
    assert!(state.scene().audio_metadata.is_empty());
    Ok(())
}

/// A short mono recording in `store`.
fn recording(store: &Store) -> Result<String> {
    let (name, mut temp) = store.allocate("wav", true)?;
    {
        let spec = hound::WavSpec { channels: 1, sample_rate: 48_000, bits_per_sample: 16, sample_format: hound::SampleFormat::Int };
        let mut writer = hound::WavWriter::new(temp.as_file_mut(), spec)?;
        for index in 0..4_800 {
            writer.write_sample(((index % 100) as i16 - 50) * 100)?;
        }
        writer.finalize()?;
    }
    store.commit(&name, temp)?;
    Ok(name)
}

#[test]
fn line_numbers_are_never_given_out_twice() -> Result<()> {
    let mut state = editing();
    let add = |state: &mut State| -> Result<u64> {
        state.edit("Hal", Edit::Scene(SceneOp::CreateLine(new_line("Hero"))), true)?;
        state.scene().lines.last().map(|line| line.id).context("line")
    };
    assert_eq!(add(&mut state)?, 4);
    state.edit("Hal", Edit::Scene(SceneOp::DeleteLines(vec![4])), true)?;
    state.edit("Hal", Edit::Scene(SceneOp::PurgeLines(vec![4])), true)?;
    assert_eq!(add(&mut state)?, 5);
    state.edit("Hal", Edit::UndoCaptionEdit, true)?;
    state.edit("Hal", Edit::ImportLines(vec![new_line("Hero"); 2]), true)?;
    assert_eq!(ids(&state.scene().lines), [1, 2, 3, 6, 7]);
    // Switching to another scene and back forgets nothing either.
    let open = both(&state);
    state.edit("Hal", Edit::UndoCaptionEdit, true)?;
    let shorter = both(&state);
    state.replace(open.0, open.1)?;
    state.replace(shorter.0, shorter.1)?;
    assert_eq!(add(&mut state)?, 8);
    Ok(())
}

#[test]
fn a_late_take_never_lands_on_a_line_made_after_its_own_was_removed() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let mut start = scene();
    start.role_claims.insert("Hero".into(), "Bob".into());
    let host = Host::start(0, "Hal".into(), start, Store::new(directory.path().join("host"))?)?;
    let bob = Guest::join(&host.invite("127.0.0.1"), &host.code, "Bob")?;
    let add = |caption: &str| -> Result<u64> {
        host.apply(Edit::SetEditMode(true))?;
        host.apply(Edit::Scene(SceneOp::CreateLine(Line { caption: caption.into(), ..new_line("Hero") })))?;
        host.apply(Edit::SetEditMode(false))?;
        host.snapshot().scene.lines.last().map(|line| line.id).context("line")
    };
    let recorded = add("The line Bob read")?;
    let store = Store::new(directory.path().join("bob"))?;
    let asset = recording(&store)?;
    // Hal undoes the mode switch and the line, then writes another one.
    host.apply(Edit::UndoCaptionEdit)?;
    host.apply(Edit::UndoCaptionEdit)?;
    assert_eq!(host.snapshot().scene.lines.len(), 3);
    add("Another line")?;
    let _ = bob.upload(&store, recorded, None, Take { asset: Some(asset), upload_id: Some("late".into()), ..Take::default() });
    let other = host.snapshot().scene.lines.into_iter().find(|line| line.caption == "Another line").context("line")?;
    assert!(other.take.asset.is_none(), "Bob read other words");
    Ok(())
}

#[test]
fn changing_many_takes_at_once_costs_about_as_much_as_changing_many_captions() -> Result<()> {
    const LINES: u64 = 400;
    let mut start = Scene { editor_mode: EditorMode::Edit, ..scene() };
    start.lines = (1..=LINES).map(|id| Line { id, start: id as f64 * 10.0, end: id as f64 * 10.0 + 2.0, take: take(&format!("t{id}"), "Hal"), ..new_line("Hero") }).collect();
    // The shortest of five runs: other tests share the processor.
    let fastest = |change: &dyn Fn(&State) -> Edit| -> Result<Duration> {
        let mut best = Duration::MAX;
        for _ in 0..5 {
            let mut state = State::new("Hal".into(), start.clone(), Vec::new());
            let edit = change(&state);
            let clock = Instant::now();
            state.edit("Hal", edit, true)?;
            best = best.min(clock.elapsed());
        }
        Ok(best)
    };
    let captions = fastest(&|state: &State| Edit::PatchLines(state.scene().lines.iter().map(|line| Patch::line(line, &Line { caption: "Other".into(), ..line.clone() })).collect()))?;
    let captions = captions.max(Duration::from_millis(1));
    let takes = fastest(&|state: &State| Edit::UpdateLines(state.scene().lines.iter().map(|line| (line.clone(), Line { take: Take { volume: 0.5, ..line.take.clone() }, ..line.clone() })).collect()))?;
    assert!(takes < captions * 15, "{LINES} takes took {takes:?}, {LINES} captions {captions:?}");
    Ok(())
}

#[test]
fn patches_refuse_times_that_are_no_numbers() {
    let mut state = editing();
    let before = both(&state);
    let (nan, inf) = (f64::NAN, f64::INFINITY);
    for (start, end) in [(nan, 12.0), (10.0, nan), (nan, nan), (10.0, inf), (-inf, 12.0), (inf, inf), (-inf, inf)] {
        let current = line(&state, 1);
        let mut patch = Patch::line(&current, &current);
        (patch.value.start, patch.value.end) = (start, end);
        assert!(state.edit("Hal", Edit::PatchLines(vec![patch]), true).is_err(), "{start} to {end}");
        assert_eq!(both(&state), before);
    }
}

#[test]
fn one_patch_can_move_a_recorded_line_in_time_and_to_another_role() -> Result<()> {
    let mut start = Scene { editor_mode: EditorMode::Edit, ..scene() };
    start.role_claims.insert("Friend".into(), "Bob".into());
    start.lines[0].claimed_by = Some("Ann".into());
    start.lines[0].take = Take { audio_start: Some(9.5), ..take("one", "Ann") };
    let mut state = State::new("Hal".into(), start, Vec::new());
    let before = both(&state);
    let current = line(&state, 1);
    let next = Line { character: "Friend".into(), start: current.start + 3.0, end: current.end + 3.0, ..current.clone() };
    state.edit("Ann", Edit::PatchLines(vec![Patch::line(&current, &next)]), false)?;
    let moved = line(&state, 1);
    assert_eq!((moved.start, moved.end, moved.take.audio_start), (13.0, 15.0, Some(12.5)), "The recording moves with its line");
    assert_eq!((moved.claimed_by.as_deref(), state.scene().owner(&moved)), (None, Some("Bob")), "Ann's claim ends, the role's owner takes over");
    assert_eq!(moved.take.recorded_by.as_deref(), Some("Ann"));
    state.edit("Ann", Edit::UndoCaptionEdit, false)?;
    assert_eq!(both(&state), before);
    Ok(())
}

#[test]
fn a_full_trash_drops_its_oldest_lines_and_undo_brings_them_back() -> Result<()> {
    let trash: Vec<Line> = (100..100 + MAX_LINES as u64 - 1).map(|id| Line { id, ..new_line("Hero") }).collect();
    let mut state = State::new("Hal".into(), Scene { editor_mode: EditorMode::Edit, ..scene() }, trash);
    let before = both(&state);
    state.edit("Hal", Edit::Scene(SceneOp::DeleteLines(vec![1, 3])), true)?;
    let after = both(&state);
    assert_eq!(state.trash().len(), MAX_LINES);
    assert_eq!((state.trash()[0].id, ids(&state.trash()[MAX_LINES - 2..])), (101, vec![1, 3]), "Line 100, the oldest, made room");
    state.edit("Hal", Edit::UndoCaptionEdit, true)?;
    assert_eq!(both(&state), before);
    state.edit("Hal", Edit::Redo, true)?;
    assert_eq!(both(&state), after);
    Ok(())
}

#[test]
fn deleting_a_preset_leaves_its_sound_on_free_tracks() -> Result<()> {
    let mut state = State::new("Hal".into(), free_scene(), Vec::new());
    let create = PresetOp::Create { id: "p".into(), name: "Radio".into(), icon: None, effects: vec![Effect::new(EffectKind::Radio)], pitch: Some(2.0), created_by: String::new() };
    state.edit("Hal", Edit::Scene(SceneOp::Preset(create)), true)?;
    let linked = Chain { voice_preset_id: Some("p".into()), use_preset_pitch: true, preset_modified: Some(false), ..Chain::default() };
    state.edit("Ann", Edit::Free(FreeOp::TrackVoice { track: "a".into(), voice: linked }), false)?;
    let sound = |state: &State| {
        let (pitch, effects) = free::track_voice(state.scene(), &state.scene().tracks[0]);
        (pitch, effects.iter().map(|effect| effect.kind).collect::<Vec<_>>())
    };
    assert_eq!(sound(&state), (2.0, vec![EffectKind::Radio]));
    state.edit("Hal", Edit::Scene(SceneOp::Preset(PresetOp::Delete { id: "p".into() })), true)?;
    assert!(state.scene().voice_presets.is_empty());
    assert_eq!(sound(&state), (2.0, vec![EffectKind::Radio]));
    Ok(())
}

#[test]
fn resetting_claims_frees_every_track_except_where_someone_records() -> Result<()> {
    let mut state = State::new("Hal".into(), free_scene(), Vec::new());
    state.edit("Ann", Edit::Free(FreeOp::Recording(Some(FreeRecording { track: "a".into(), start: 9.0 }))), false)?;
    assert!(state.edit("Bob", Edit::ResetClaims, false).is_err(), "Only moderators reset");
    let holders = |state: &State| -> Vec<Option<String>> { state.scene().tracks.iter().map(|track| track.claimed_by.clone()).collect() };
    let clips = state.scene().clips.clone();
    state.edit("Hal", Edit::ResetClaims, true)?;
    assert_eq!(holders(&state), [Some("Ann".into()), None, None]);
    assert_eq!(state.scene().clips, clips, "Recordings stay");
    state.edit("Hal", Edit::UndoCaptionEdit, true)?;
    assert_eq!(holders(&state), [Some("Ann".into()), Some("Bob".into()), None]);
    // Once she stops, her track is released like the others.
    state.edit("Ann", Edit::Free(FreeOp::Recording(None)), false)?;
    state.edit("Hal", Edit::ResetClaims, true)?;
    assert_eq!(holders(&state), [None, None, None]);
    Ok(())
}

#[test]
fn a_new_nickname_keeps_tracks_clips_recording_marks_and_undo() -> Result<()> {
    let mut start = free_scene();
    start.clips.push(clip("gone", "a", "Ann", 10.0, 2.0));
    let mut state = State::new("Hal".into(), start, Vec::new());
    state.edit("Ann", Edit::Free(FreeOp::DeleteClips(vec!["gone".into()])), false)?;
    state.edit("Hal", Edit::Free(FreeOp::ClipGain { clips: vec!["ann".into()], gain: 2.0 }), true)?;
    state.edit("Ann", Edit::Free(FreeOp::Recording(Some(FreeRecording { track: "a".into(), start: 30.0 }))), false)?;
    state.edit("Ann", Edit::Rename("Anna".into()), false)?;
    let owner = |state: &State, id: &str| free::clip(state.scene(), id).map(|clip| clip.recorded_by.clone());
    assert_eq!(free::held_track(state.scene(), "Anna").map(|track| track.id.as_str()), Some("a"));
    assert!(free::held_track(state.scene(), "Ann").is_none());
    assert_eq!(owner(&state, "ann").as_deref(), Some("Anna"));
    // She is still recording, under the new name.
    let release = || Edit::Free(FreeOp::ClaimTrack { track: "a".into(), release: true });
    assert_eq!(reason(state.edit("Hal", release(), true)), Some(Error::Locked { by: "Anna".into() }));
    state.edit("Anna", Edit::Free(FreeOp::Recording(None)), false)?;
    // Her own step and the host's step on her clip come back as Anna's.
    state.edit("Anna", Edit::UndoCaptionEdit, false)?;
    assert_eq!(owner(&state, "gone").as_deref(), Some("Anna"));
    state.edit("Anna", Edit::Free(FreeOp::ClipGain { clips: vec!["gone".into()], gain: 0.5 }), false)?;
    state.edit("Hal", Edit::UndoCaptionEdit, true)?;
    let first = free::clip(state.scene(), "ann").context("clip")?;
    assert_eq!((first.gain, first.recorded_by.as_str()), (1.0, "Anna"));
    state.edit("Hal", release(), true)?;
    state.scene().validate()
}

#[test]
fn a_recording_goes_to_the_held_track_then_to_the_first_free_one() {
    let mut scene = free_scene();
    let goes = |scene: &Scene, author: &str| free::recording_track(scene, author);
    assert_eq!((goes(&scene, "Bob").as_deref(), goes(&scene, "Cid").as_deref()), (Some("b"), Some("c")));
    // Of several held tracks the first on the timeline counts, wherever free ones lie.
    scene.tracks[2].claimed_by = Some("Bob".into());
    scene.tracks.insert(0, FreeTrack::new("d".into(), "D".into()));
    assert_eq!((goes(&scene, "Bob").as_deref(), goes(&scene, "Cid").as_deref()), (Some("b"), Some("d")));
    // Tracks in the trash take no recordings.
    scene.tracks[0].deleted = Some(1);
    assert_eq!(goes(&scene, "Cid"), None);
    assert_eq!(goes(&Scene::with_kind("Empty".into(), SceneKind::Free), "Cid"), None);
}

#[test]
fn a_new_track_gets_the_first_number_not_in_use() {
    let mut scene = free_scene();
    assert_eq!(free::next_track_name(&scene, "Track"), "Track 1");
    scene.tracks[0].name = "Track 1".into();
    scene.tracks[1].name = "Track 3".into();
    assert_eq!(free::next_track_name(&scene, "Track"), "Track 2");
    // A trashed track can come back, so its name stays taken.
    scene.tracks[2].name = "Track 2".into();
    scene.tracks[2].deleted = Some(1);
    assert_eq!(free::next_track_name(&scene, "Track"), "Track 4");
}

#[test]
fn added_tracks_have_a_valid_name_an_id_of_their_own_and_a_limit() -> Result<()> {
    let mut state = State::new("Hal".into(), free_scene(), Vec::new());
    let add = |id: &str, name: &str, claim: bool| Edit::Free(FreeOp::AddTrack { id: id.into(), name: name.into(), claim });
    for name in ["", "  ", "Two\nlines", &"n".repeat(41)] {
        assert!(refusal(state.edit("Cid", add("d", name, false), false)).contains("Invalid track name"), "{name:?}");
    }
    state.edit("Cid", add("mine", " Drums ", true), false)?;
    let added = state.scene().tracks[3].clone();
    assert_eq!((added.id.as_str(), added.name.as_str(), added.claimed_by.as_deref()), ("mine", "Drums", Some("Cid")));
    // The id of a track or a clip, or no id at all, is replaced; the others stay as they are.
    for id in ["mine", "ann", "no spaces", "", &"x".repeat(65)] {
        state.edit("Cid", add(id, "Again", false), false)?;
        let last = state.scene().tracks.last().context("track")?;
        assert!(last.id != id && last.claimed_by.is_none(), "{id:?}");
    }
    assert_eq!(state.scene().tracks[3], added);
    // Tracks in the trash count.
    state.edit("Cid", Edit::Free(FreeOp::DeleteTrack { track: "mine".into() }), false)?;
    while state.scene().tracks.len() < MAX_TRACKS {
        state.edit("Cid", add("", "More", false), false)?;
    }
    assert!(refusal(state.edit("Hal", add("", "One more", false), true)).contains("too many tracks"));
    state.edit("Hal", Edit::Free(FreeOp::PurgeTrack { track: "mine".into() }), true)?;
    state.edit("Hal", add("", "One more", false), true)?;
    assert_eq!(state.scene().tracks.len(), MAX_TRACKS);
    Ok(())
}

#[test]
fn a_paste_uses_the_recording_owner_and_length_even_after_deletion() -> Result<()> {
    let mut state = State::new("Hal".into(), free_scene(), Vec::new());
    let mut copy = clip("bob", "a", "Ann", 10.0, 4.0);
    copy.id = "copy".into();
    copy.duration = 80.0;
    let paste = |copy: &Clip| Edit::Free(FreeOp::PasteClips(vec![copy.clone()]));
    assert_eq!(reason(state.edit("Ann", paste(&copy), false)), Some(Error::NotYours));
    state.edit("Bob", Edit::Free(FreeOp::DeleteClips(vec!["bob".into()])), false)?;
    assert_eq!(reason(state.edit("Ann", paste(&copy), false)), Some(Error::NotYours));
    state.edit("Bob", Edit::Rename("Rob".into()), false)?;
    copy.track = "b".into();
    copy.recorded_by = "Bob".into();
    state.edit("Rob", paste(&copy), false)?;
    let pasted = free::clip(state.scene(), "copy").context("pasted clip")?;
    assert_eq!((pasted.recorded_by.as_str(), pasted.duration), ("Rob", 4.0));
    Ok(())
}

#[test]
fn copies_stop_at_the_clip_limit() -> Result<()> {
    let mut start = free_scene();
    start.clips = (0..MAX_CLIPS - 1).map(|index| Clip { asset: "recordings/ann.wav".into(), ..clip(&format!("c{index}"), "a", "Ann", index as f64, 1.0) }).collect();
    let mut state = State::new("Hal".into(), start, Vec::new());
    let copies = |count: usize| {
        let copy = |index: usize| Clip { id: String::new(), start: 6_000.0 + index as f64, ..clip("ann", "a", "Ann", 0.0, 1.0) };
        Edit::Free(FreeOp::PasteClips((0..count).map(copy).collect()))
    };
    for count in [0, 2, MAX_CLIPS + 1] {
        assert!(state.edit("Ann", copies(count), false).is_err(), "{count}");
        assert_eq!(state.scene().clips.len(), MAX_CLIPS - 1);
    }
    state.edit("Ann", copies(1), false)?;
    assert_eq!(state.scene().clips.len(), MAX_CLIPS);
    assert!(state.edit("Ann", Edit::Free(FreeOp::SplitClip { clip: "c0".into(), at: 0.5, id: String::new() }), false).is_err());
    Ok(())
}

#[test]
fn free_scenes_refuse_values_that_are_no_numbers_or_out_of_range() -> Result<()> {
    let valid = free_scene();
    valid.validate()?;
    let mut accepted = Vec::new();
    let mut check = |name: String, change: &dyn Fn(&mut Scene)| {
        let mut scene = valid.clone();
        change(&mut scene);
        if scene.validate().is_ok() {
            accepted.push(name);
        }
    };
    let times: [(&str, fn(&mut Clip, f64)); 6] = [
        ("duration", |clip, value| clip.duration = value),
        ("source in", |clip, value| clip.source_in = value),
        ("source out", |clip, value| clip.source_out = value),
        ("start", |clip, value| clip.start = value),
        ("fade in", |clip, value| clip.fade_in = value),
        ("fade out", |clip, value| clip.fade_out = value),
    ];
    for value in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY, -0.5] {
        for (name, set) in times {
            check(format!("{name} {value}"), &|scene| set(&mut scene.clips[0], value));
        }
        check(format!("gain {value}"), &|scene| scene.clips[0].gain = value as f32);
        check(format!("volume {value}"), &|scene| scene.tracks[0].volume = value as f32);
        check(format!("pitch {value}"), &|scene| scene.tracks[0].voice.pitch = (value * 100.0) as f32);
        check(format!("pan {value}"), &|scene| scene.tracks[0].pan = (value * 100.0) as f32);
    }
    check("past the longest scene".into(), &|scene| scene.clips[0].start = crate::model::MAX_DURATION - 1.0);
    check("a repeated upload".into(), &|scene| scene.clips.iter_mut().for_each(|clip| clip.upload_id = Some("same".into())));
    check("an upload without a usable id".into(), &|scene| scene.clips[0].upload_id = Some("../up".into()));
    check("quality without a number".into(), &|scene| {
        scene.clips[0].quality = Some(Quality { version: 1, duration: 1.0, peak: f32::NAN, rms: 0.1, silence_ratio: 0.0, clipped_samples: 0, warnings: Vec::new() });
    });
    assert!(accepted.is_empty(), "Accepted: {accepted:?}");
    // Up to the very end is fine.
    let mut last = valid.clone();
    last.clips[0].start = crate::model::MAX_DURATION - 4.0;
    last.validate()?;
    // Edits with such values are refused whole as well.
    let mut state = State::new("Hal".into(), valid.clone(), Vec::new());
    for value in [f64::NAN, f64::INFINITY] {
        let edits = [
            shift("ann", "a", value),
            Edit::Free(FreeOp::TrimClip { clip: "ann".into(), start: 0.0, end: value }),
            Edit::Free(FreeOp::ClipFades { clip: "ann".into(), fade_in: value, fade_out: 0.0 }),
            Edit::Free(FreeOp::TrackMix { track: "a".into(), volume: 1.0, pan: value as f32, muted: false, solo: false }),
            Edit::Free(FreeOp::InstallClip(Box::new(clip("new", "c", "Hal", value, 1.0)))),
            Edit::Free(FreeOp::InstallClip(Box::new(clip("new", "c", "Hal", 1.0, value)))),
            Edit::Free(FreeOp::PasteClips(vec![Clip { start: value, ..clip("ann", "a", "Ann", 0.0, 4.0) }])),
            Edit::Free(FreeOp::Recording(Some(FreeRecording { track: "c".into(), start: value }))),
        ];
        for edit in edits {
            let name = format!("{edit:?}");
            assert!(state.edit("Hal", edit, true).is_err(), "{name}");
            assert_eq!(state.scene(), &valid, "{name}");
        }
    }
    Ok(())
}

/// How many kinds of edit [`free_edit`] makes.
const KINDS: usize = 16;

/// A random edit of a Free scene and its kind. Many of them are refused, as in life.
fn free_edit(dice: &mut Dice, scene: &Scene, serial: usize) -> (usize, FreeOp) {
    let track = scene.tracks.get(dice.roll(scene.tracks.len())).map_or_else(|| "a".to_owned(), |track| track.id.clone());
    // By their place: the scene orders clips that start together by id, and a recording over
    // the middle of a clip makes a random id.
    let mut clips: Vec<&Clip> = scene.clips.iter().collect();
    clips.sort_by(|a, b| a.track.cmp(&b.track).then(a.start.total_cmp(&b.start)));
    let one = clips.get(dice.roll(clips.len())).copied().cloned().unwrap_or_else(|| clip("none", "a", "Hal", 0.0, 1.0));
    let other = clips.get(dice.roll(clips.len())).copied().cloned().unwrap_or_else(|| one.clone());
    let time = dice.roll(160) as f64 * 0.25;
    let kind = dice.roll(KINDS);
    let op = match kind {
        0 => FreeOp::AddTrack { id: format!("t{serial}"), name: format!("Track {serial}"), claim: dice.roll(2) == 0 },
        1 => FreeOp::RenameTrack { track, name: format!("Named {serial}") },
        2 => FreeOp::MoveTrack { track, index: dice.roll(6) },
        3 => FreeOp::DeleteTrack { track },
        4 => FreeOp::RestoreTrack { track },
        5 => FreeOp::PurgeTrack { track },
        6 => FreeOp::ClaimTrack { track, release: dice.roll(2) == 0 },
        7 => FreeOp::TrackMix { track, volume: dice.roll(8) as f32 * 0.25, pan: 0.5, muted: dice.roll(2) == 0, solo: false },
        8 => FreeOp::InstallClip(Box::new(Clip { upload_id: Some(format!("u{serial}")), ..clip(&format!("c{serial}"), &track, "Hal", time, 1.0 + dice.roll(12) as f64 * 0.25) })),
        9 => FreeOp::SplitClip { at: one.start + one.length() / 2.0, clip: one.id, id: format!("s{serial}") },
        10 => FreeOp::TrimClip { start: one.start + one.length() / 4.0, end: one.end(), clip: one.id },
        11 => FreeOp::MoveClips(vec![ClipMove { clip: one.id, track, start: time }]),
        12 => FreeOp::PasteClips(vec![Clip { id: format!("p{serial}"), track, start: time, ..one }]),
        13 => FreeOp::RippleDelete(if one.id == other.id { vec![one.id] } else { vec![one.id, other.id] }),
        14 => FreeOp::DeleteClips(vec![one.id]),
        _ => FreeOp::ClipFades { fade_in: one.length() / 4.0, fade_out: one.length() / 2.0, clip: one.id },
    };
    (kind, op)
}

#[test]
fn free_undo_and_redo_match_full_copies_through_random_branches() -> Result<()> {
    let mut done = [0; KINDS];
    let mut steps = [0; 2];
    let mut dropped = 0;
    for seed in 1..=3u64 {
        let mut dice = Dice(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15));
        let mut state = State::new("Hal".into(), free_scene(), Vec::new());
        // Full copies of the scene stand in for the history the room keeps as differences.
        let (mut past, mut future): (Vec<Scene>, Vec<Scene>) = Default::default();
        for serial in 0..900 {
            let before = state.scene().clone();
            // Long runs of edits fill the history; long runs of undo empty it.
            let undoing = serial / 60 % 3 == 2;
            let choice = dice.roll(10);
            if choice < if undoing { 8 } else { 2 } {
                let redo = choice % 4 == 1;
                let (from, to) = if redo { (&mut future, &mut past) } else { (&mut past, &mut future) };
                let result = state.edit("Hal", if redo { Edit::Redo } else { Edit::UndoCaptionEdit }, true);
                if let Some(expected) = from.pop() {
                    result.with_context(|| format!("Seed {seed}, step {serial}, redo {redo}"))?;
                    assert_eq!(state.scene(), &expected, "seed {seed}, step {serial}, redo {redo}");
                    to.push(before);
                    steps[usize::from(redo)] += 1;
                } else {
                    assert_eq!(reason(result), Some(Error::NothingToUndo));
                }
            } else {
                let (kind, op) = free_edit(&mut dice, state.scene(), serial);
                let result = state.edit("Hal", Edit::Free(op), true);
                if state.scene() == &before {
                    continue;
                }
                result.with_context(|| format!("Seed {seed}, step {serial}: a refused edit changed the scene"))?;
                done[kind] += 1;
                if past.len() == 40 {
                    past.remove(0);
                    dropped += 1;
                }
                past.push(before);
                future.clear();
            }
            assert_eq!((state.can_undo("Hal"), state.can_redo("Hal")), (!past.is_empty(), !future.is_empty()));
            state.scene().validate()?;
        }
    }
    assert!(done.iter().all(|count| *count > 0) && steps.iter().all(|count| *count > 50) && dropped > 0, "{done:?} {steps:?} {dropped}");
    Ok(())
}

#[test]
fn free_room_updates_rebuild_every_step_and_switches_to_dub_scenes() -> Result<()> {
    let snapshot = |state: &State| Snapshot {
        revision: state.revision(),
        scene: state.scene().clone(),
        participants: vec!["Hal".into()],
        moderators: Default::default(),
        chat: Vec::new(),
        signals: Default::default(),
        trash: state.trash().to_vec(),
        version: "2".into(),
        sessions: Vec::new(),
        active_session: None,
    };
    let mut done = [0; KINDS];
    let mut switches = 0;
    for seed in 11..=14u64 {
        let mut dice = Dice(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15));
        let mut state = State::new("Hal".into(), free_scene(), Vec::new());
        let mut shown = snapshot(&state);
        let mut closed = (scene(), vec![Line { id: 9, ..new_line("Hero") }]);
        for serial in 0..400 {
            let before = state.scene().clone();
            match dice.roll(40) {
                // The host opens the other scene, a Dub or a Free one.
                0 => {
                    let open = both(&state);
                    state.replace(closed.0, closed.1)?;
                    closed = open;
                    switches += 1;
                }
                1..=5 => drop(state.edit("Hal", Edit::UndoCaptionEdit, true)),
                6 | 7 => drop(state.edit("Hal", Edit::Redo, true)),
                _ if !state.scene().free() => drop(state.edit("Hal", Edit::SetTitle(format!("Title {serial}")), true)),
                _ => {
                    let (kind, op) = free_edit(&mut dice, state.scene(), serial);
                    if state.edit("Hal", Edit::Free(op), true).is_ok() && state.scene() != &before {
                        done[kind] += 1;
                    }
                }
            }
            let next = snapshot(&state);
            let change = delta::diff(&shown, &next)?;
            let wire: delta::Delta = serde_json::from_slice(&serde_json::to_vec(&change)?)?;
            delta::apply(&mut shown, &wire)?;
            assert_eq!(shown, next, "seed {seed}, step {serial}");
            assert_eq!(delta::digest(&shown)?, wire.digest, "seed {seed}, step {serial}");
        }
    }
    assert!(done.iter().all(|count| *count > 0) && switches > 5, "{done:?} {switches}");
    Ok(())
}

#[test]
fn a_reset_of_the_claims_leaves_guests_their_undo() -> Result<()> {
    let mut start = free_scene();
    start.tracks[1].claimed_by = Some("Bob".into());
    let mut state = State::new("Hal".into(), start.clone(), Vec::new());
    let place = |state: &State| free::clip(state.scene(), "bob").map(|clip| clip.start);
    state.edit("Bob", Edit::Free(FreeOp::RenameTrack { track: "b".into(), name: "Bob's".into() }), false)?;
    state.edit("Bob", shift("bob", "b", 21.0), false)?;
    state.edit("Hal", Edit::ResetClaims, true)?;
    state.edit("Bob", Edit::UndoCaptionEdit, false)?;
    assert_eq!(place(&state), Some(1.0));
    state.edit("Bob", Edit::UndoCaptionEdit, false)?;
    assert_eq!(state.scene().tracks[1].name, "B");
    for _ in 0..2 {
        state.edit("Bob", Edit::Redo, false)?;
    }
    assert_eq!((place(&state), state.scene().tracks[1].name.as_str()), (Some(21.0), "Bob's"));
    // Once Cid holds the track, it is out of his reach until it is free again.
    let hold = |release| Edit::Free(FreeOp::ClaimTrack { track: "b".into(), release });
    state.edit("Cid", hold(false), false)?;
    assert!(state.edit("Bob", Edit::UndoCaptionEdit, false).is_err());
    assert_eq!(place(&state), Some(21.0));
    state.edit("Cid", hold(true), false)?;
    state.edit("Bob", Edit::UndoCaptionEdit, false)?;
    assert_eq!(place(&state), Some(1.0));
    Ok(())
}

#[test]
fn a_reset_of_the_claims_leaves_guests_their_undo_in_dub_scenes() -> Result<()> {
    let mut state = anns_take_on_bobs_line();
    let before = state.scene().clone();
    let voice = Edit::Scene(SceneOp::RoleVoice { role: "Hero".into(), effects: Vec::new(), pitch: 4.0, icon: None });
    let edits = [voice, update(&state, 1, |line| line.caption = "Bob's".into())];
    for edit in edits {
        state.edit("Bob", edit, false)?;
    }
    state.edit("Bob", update(&state, 1, |line| line.take = Take::default()), false)?;
    state.edit("Hal", Edit::ResetClaims, true)?;
    for step in 0..3 {
        state.edit("Bob", Edit::UndoCaptionEdit, false).with_context(|| format!("step {step}"))?;
    }
    assert_eq!((&state.scene().lines, voice::role_voice(state.scene(), "Hero").0), (&before.lines, voice::role_voice(&before, "Hero").0));
    // Someone else's role is not his to change, whichever way.
    state.edit("Cid", Edit::ClaimRole { role: "Hero".into(), release: false }, false)?;
    assert_eq!(reason(state.edit("Bob", Edit::Redo, false)), Some(Error::NotYours));
    Ok(())
}

#[test]
fn what_undo_brings_back_in_blind_mode_is_hidden() -> Result<()> {
    // Bob deletes Ann's revealed take, and only then Blind Mode or her own setting hides it.
    for (hide, author, host) in [(Edit::BlindMode(true), "Hal", true), (Edit::BlindPreference(true), "Ann", false)] {
        let mut state = anns_take_on_bobs_line();
        state.edit("Hal", Edit::RevealTakes, true)?;
        state.edit("Bob", update(&state, 1, |line| line.take = Take::default()), false)?;
        state.edit(author, hide, host)?;
        state.edit("Bob", Edit::UndoCaptionEdit, false)?;
        assert_eq!(line(&state, 1).take.recorded_by.as_deref(), Some("Ann"));
        assert!(!line(&state, 1).take.blind_revealed, "Everyone hears Ann's take");
        state.edit("Bob", Edit::Redo, false)?;
        state.edit("Bob", Edit::UndoCaptionEdit, false)?;
        assert!(!line(&state, 1).take.blind_revealed);
    }
    // A clip of a Free scene.
    let mut state = State::new("Hal".into(), free_scene(), Vec::new());
    state.edit("Hal", Edit::RevealTakes, true)?;
    state.edit("Bob", Edit::Free(FreeOp::DeleteClips(vec!["bob".into()])), false)?;
    state.edit("Hal", Edit::BlindMode(true), true)?;
    state.edit("Bob", Edit::UndoCaptionEdit, false)?;
    assert_eq!(free::clip(state.scene(), "bob").map(|clip| clip.revealed), Some(false));
    // A line deleted for good.
    let mut start = scene();
    start.editor_mode = EditorMode::Edit;
    start.lines[0].take = Take { blind_revealed: true, ..take("one", "Ann") };
    let mut state = State::new("Hal".into(), start, Vec::new());
    state.edit("Hal", Edit::Scene(SceneOp::DeleteLines(vec![1])), true)?;
    state.edit("Hal", Edit::Scene(SceneOp::PurgeLines(vec![1])), true)?;
    state.edit("Mia", Edit::BlindMode(true), true)?;
    state.edit("Hal", Edit::UndoCaptionEdit, true)?;
    state.edit("Hal", Edit::UndoCaptionEdit, true)?;
    assert!(!line(&state, 1).take.blind_revealed);
    Ok(())
}

#[test]
fn undo_keeps_a_reveal_made_in_blind_mode() -> Result<()> {
    let mut state = anns_take_on_bobs_line();
    state.edit("Hal", Edit::BlindMode(true), true)?;
    state.edit("Hal", Edit::RevealTakes, true)?;
    let before = both(&state);
    state.edit("Bob", update(&state, 1, |line| line.take = Take::default()), false)?;
    state.edit("Bob", Edit::UndoCaptionEdit, false)?;
    assert_eq!(both(&state), before);
    state.edit("Hal", Edit::UndoCaptionEdit, true)?;
    assert!(!line(&state, 1).take.blind_revealed);
    state.edit("Hal", Edit::Redo, true)?;
    assert_eq!(both(&state), before);
    Ok(())
}
