//! Who may do what in a scene. The room host enforces these rules and the interface
//! enables its controls by the same ones, so that both always agree.
use crate::model::{EditorMode, Line, Scene, Take};

/// Whether the scene is being edited rather than dubbed.
pub fn editing(scene: &Scene) -> bool {
    scene.editor_mode == EditorMode::Edit
}

/// Whether `actor` owns `line` (see [`Scene::owner`]).
pub fn owns(scene: &Scene, line: &Line, actor: &str) -> bool {
    scene.owner(line) == Some(actor)
}

/// Claiming or releasing a line: the host always may, anyone else only while the line
/// is free or already theirs.
pub fn can_claim_line(scene: &Scene, line: &Line, actor: &str, host: bool) -> bool {
    host || scene.owner(line).is_none_or(|owner| owner == actor)
}

/// Changing a line's take or timing: a moderator, the owner of the line or whoever
/// recorded its take. Retake notes are for the host and moderators only.
pub fn can_edit_line(scene: &Scene, line: &Line, actor: &str, moderator: bool) -> bool {
    moderator || owns(scene, line, actor) || line.take.recorded_by.as_deref() == Some(actor)
}

/// Changing the voice of a take (`DublineTakeMix.canEdit`): a moderator, whoever recorded
/// it, or the owner of a line nobody has recorded yet.
pub fn can_edit_voice(scene: &Scene, line: &Line, actor: &str, moderator: bool) -> bool {
    can_edit_take_voice(scene, line, &line.take, actor, moderator)
}

/// [`can_edit_voice`] for any take of the line, its previous takes included.
pub fn can_edit_take_voice(scene: &Scene, line: &Line, take: &Take, actor: &str, moderator: bool) -> bool {
    moderator
        || match take.recorded_by.as_deref() {
            Some(author) => author == actor,
            None => owns(scene, line, actor),
        }
}

/// Changing the project mix: anyone in Edit mode, otherwise the host or a moderator.
pub fn can_mix(scene: &Scene, moderator: bool) -> bool {
    may_mix(editing(scene), moderator)
}

/// [`can_mix`] in Edit mode (`editing`) or in Dub mode.
pub fn may_mix(editing: bool, moderator: bool) -> bool {
    moderator || editing
}

/// Adding an audio track: anyone in Edit mode, otherwise the host.
pub fn can_add_track(scene: &Scene, host: bool) -> bool {
    may_add_track(editing(scene), host)
}

/// [`can_add_track`] in Edit mode (`editing`) or in Dub mode.
pub fn may_add_track(editing: bool, host: bool) -> bool {
    host || editing
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scene(role_owner: Option<&str>, line_owner: Option<&str>, recorded_by: Option<&str>) -> (Scene, Line) {
        let mut scene = Scene::new("Test".into());
        scene.roles = vec!["Hero".into()];
        if let Some(owner) = role_owner {
            scene.role_claims.insert("Hero".into(), owner.into());
        }
        let mut line = Line { id: 1, character: "Hero".into(), end: 1.0, claimed_by: line_owner.map(Into::into), ..Line::default() };
        line.take.recorded_by = recorded_by.map(Into::into);
        scene.lines.push(line.clone());
        (scene, line)
    }

    #[test]
    fn the_role_claim_wins_over_the_line_claim() {
        // (role claim, line claim, expected owner)
        let cases = [
            (None, None, None),
            (None, Some("A"), Some("A")),
            (Some("B"), None, Some("B")),
            (Some("B"), Some("A"), Some("B")),
            (Some("A"), Some("A"), Some("A")),
        ];
        for (role, claim, expected) in cases {
            let (scene, line) = scene(role, claim, None);
            assert_eq!(scene.owner(&line), expected, "role {role:?}, line {claim:?}");
            for actor in ["A", "B"] {
                assert_eq!(owns(&scene, &line, actor), expected == Some(actor));
            }
        }
    }

    #[test]
    fn claims_follow_the_owner() {
        // (role claim, line claim, actor, host, may claim)
        let cases = [
            (None, None, "A", false, true),
            (None, Some("A"), "A", false, true),
            (None, Some("A"), "B", false, false),
            (Some("B"), Some("A"), "A", false, false),
            (Some("B"), Some("A"), "B", false, true),
            (Some("A"), Some("C"), "A", false, true),
            (Some("B"), Some("A"), "C", true, true),
        ];
        for (role, claim, actor, host, expected) in cases {
            let (scene, line) = scene(role, claim, None);
            assert_eq!(can_claim_line(&scene, &line, actor, host), expected, "{role:?} {claim:?} {actor} {host}");
        }
    }

    #[test]
    fn line_and_voice_edits() {
        // (role claim, line claim, recorded by, actor, moderator, may edit the line, may edit the voice)
        let cases = [
            (None, None, None, "A", true, true, true),
            (None, Some("A"), None, "A", false, true, true),
            (Some("B"), Some("A"), None, "A", false, false, false),
            (Some("B"), Some("A"), None, "B", false, true, true),
            (Some("B"), None, Some("A"), "A", false, true, true),
            (Some("B"), None, Some("A"), "B", false, true, false),
            (None, None, Some("A"), "C", false, false, false),
        ];
        for (role, claim, recorded, actor, moderator, line_ok, voice_ok) in cases {
            let (scene, line) = scene(role, claim, recorded);
            let case = format!("{role:?} {claim:?} {recorded:?} {actor} {moderator}");
            assert_eq!(can_edit_line(&scene, &line, actor, moderator), line_ok, "{case}");
            assert_eq!(can_edit_voice(&scene, &line, actor, moderator), voice_ok, "{case}");
        }
    }

    #[test]
    fn mode_gates_mixing_and_tracks() {
        let (mut scene, _) = scene(None, None, None);
        assert!(!can_mix(&scene, false) && can_mix(&scene, true));
        assert!(!can_add_track(&scene, false) && can_add_track(&scene, true));
        scene.editor_mode = EditorMode::Edit;
        assert!(editing(&scene) && can_mix(&scene, false) && can_add_track(&scene, false));
    }
}
