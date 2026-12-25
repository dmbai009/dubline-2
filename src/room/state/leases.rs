//! Edit leases against changes that reach further than the line or clip they name, and the
//! notices of retake requests.
use super::*;
use crate::model::{FreeTrack, SceneKind, Take};

fn editing() -> State {
    let mut scene = Scene::new("Scene".into());
    scene.editor_mode = EditorMode::Edit;
    scene.roles = vec!["Hero".into(), "Friend".into()];
    for (id, role) in [(1, "Hero"), (2, "Friend")] {
        scene.lines.push(Line { id, character: role.into(), start: id as f64, end: id as f64 + 0.5, ..Line::default() });
    }
    State::new("Hal".into(), scene, Vec::new())
}

/// Two tracks of Ann's with two clips on each: a1 and a2, b1 and b2.
fn free() -> State {
    let mut scene = Scene::with_kind("Free".into(), SceneKind::Free);
    for track in ["a", "b"] {
        scene.tracks.push(FreeTrack { claimed_by: Some("Ann".into()), ..FreeTrack::new(track.into(), track.to_uppercase()) });
        for (index, start) in [(1, 0.0), (2, 5.0)] {
            let id = format!("{track}{index}");
            scene.clips.push(Clip { id: id.clone(), ..free::recorded_clip(track, format!("recordings/{id}.wav"), 2.0, start, "Ann", None, None) });
        }
    }
    free::normalize(&mut scene);
    State::new("Hal".into(), scene, Vec::new())
}

fn locked(result: Result<()>) -> bool {
    result.is_err_and(|error| Error::find(&error) == Some(&Error::Locked { by: "Bob".into() }))
}

#[test]
fn whole_track_edits_wait_for_whoever_edits_a_line_of_the_track() {
    let ops = [
        SceneOp::DeleteTrack { role: "Hero".into(), transfer: None },
        SceneOp::DeleteTrack { role: "Hero".into(), transfer: Some("Friend".into()) },
        SceneOp::RenameTrack { from: "Hero".into(), to: "Friend".into() },
    ];
    let mut passed = Vec::new();
    for op in ops {
        let mut state = editing();
        state.report_presence("Bob", Presence { editing: vec![1], ..Presence::default() });
        assert!(locked(state.edit("Hal", Edit::Scene(SceneOp::DeleteLines(vec![1])), true)), "The line itself is locked");
        if !locked(state.edit("Hal", Edit::Scene(op.clone()), true)) {
            passed.push(op);
        }
    }
    assert!(passed.is_empty(), "Not held back: {passed:?}");
    // A new name leaves every line where it is.
    let mut state = editing();
    state.report_presence("Bob", Presence { editing: vec![1], ..Presence::default() });
    assert!(state.edit("Hal", Edit::Scene(SceneOp::RenameTrack { from: "Hero".into(), to: "Lead".into() }), true).is_ok());
}

#[test]
fn whole_track_edits_do_not_wait_for_lines_of_other_tracks() -> Result<()> {
    let mut state = editing();
    state.report_presence("Bob", Presence { editing: vec![2], ..Presence::default() });
    state.edit("Hal", Edit::Scene(SceneOp::DeleteTrack { role: "Hero".into(), transfer: None }), true)?;
    assert_eq!(state.trash.iter().map(|line| line.id).collect::<Vec<_>>(), [1]);
    // One's own lease holds nothing back.
    state.edit("Bob", Edit::Scene(SceneOp::DeleteTrack { role: "Friend".into(), transfer: None }), false)?;
    assert!(state.scene.lines.is_empty());
    Ok(())
}

#[test]
fn deleting_a_free_track_waits_for_whoever_edits_its_clips() {
    let mut state = free();
    state.report_presence("Bob", Presence { clips: vec!["a2".into()], ..Presence::default() });
    assert!(locked(state.edit("Hal", Edit::Free(FreeOp::DeleteClips(vec!["a2".into()])), true)), "The clip itself is locked");
    assert!(locked(state.edit("Hal", Edit::Free(FreeOp::DeleteTrack { track: "a".into() }), true)));
}

#[test]
fn a_ripple_waits_for_edits_of_the_clips_it_moves_and_of_no_others() -> Result<()> {
    let ripple = || Edit::Free(FreeOp::RippleDelete(vec!["a1".into()]));
    let mut state = free();
    state.report_presence("Bob", Presence { clips: vec!["a2".into()], ..Presence::default() });
    let before = state.scene.clone();
    assert!(locked(state.edit("Hal", ripple(), true)), "The ripple would pull Bob's clip from under him");
    assert_eq!(state.scene, before);
    // A plain deletion moves nothing else.
    state.edit("Hal", Edit::Free(FreeOp::DeleteClips(vec!["a1".into()])), true)?;
    assert_eq!(free::clip(&state.scene, "a2").map(|clip| clip.start), Some(5.0));
    // Clips of another track stay where they are.
    let mut state = free();
    state.report_presence("Bob", Presence { clips: vec!["b2".into()], ..Presence::default() });
    state.edit("Hal", ripple(), true)?;
    assert_eq!(["a2", "b2"].map(|id| free::clip(&state.scene, id).map(|clip| clip.start)), [Some(3.0), Some(5.0)]);
    // A lease that lapsed holds nothing back.
    let mut state = free();
    state.report_presence("Bob", Presence { clips: vec!["a2".into()], ..Presence::default() });
    state.presence.get_mut("Bob").context("lease")?.1 = Instant::now() - PRESENCE_TTL;
    state.edit("Hal", ripple(), true)?;
    Ok(())
}

#[test]
fn retake_notices_keep_the_newest_thirty_and_reach_the_owner_of_an_unsigned_take() -> Result<()> {
    let mut state = editing();
    state.scene.lines[0].take = Take { asset: Some("recordings/one.wav".into()), id: Some("one".into()), ..Take::default() };
    let ask = |state: &mut State, author: &str, comment: &str| {
        let expected = state.scene.lines[0].clone();
        let line = Line { needs_retake: true, retake_comment: Some(comment.into()), ..expected.clone() };
        state.edit(author, Edit::UpdateLine { expected, line }, author == "Hal")
    };
    // Nobody recorded or owns it: there is nobody to tell.
    ask(&mut state, "Hal", "Anyone?")?;
    assert!(state.signals.notices.is_empty());
    state.edit("Bob", Edit::ClaimRole { role: "Hero".into(), release: false }, false)?;
    for number in 1..=35 {
        ask(&mut state, "Hal", &format!("Note {number}"))?;
    }
    let notices = &state.signals.notices;
    assert_eq!(notices.iter().map(|notice| notice.serial).collect::<Vec<_>>(), (6..=35).collect::<Vec<_>>());
    assert!(notices.iter().all(|notice| (notice.to.as_str(), notice.by.as_str(), notice.line) == ("Bob", "Hal", 1)));
    assert_eq!((notices[0].comment.as_str(), notices[29].comment.as_str()), ("Note 6", "Note 35"));
    // A moderator who owns the line does not write to themselves.
    state.moderators.insert("Bob".into());
    ask(&mut state, "Bob", "My own note")?;
    assert_eq!(state.signals.notices.last().map(|notice| notice.serial), Some(35));
    Ok(())
}
