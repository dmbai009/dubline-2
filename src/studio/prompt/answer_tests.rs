use super::super::effects::FxScope;
use super::super::widgets::bench::{Bench, dub, record, tracks};
use super::*;
use egui::Role;

/// Asks the question, types `text` into it and answers yes.
fn accept(bench: &mut Bench, action: PromptAction, text: Option<&str>) {
    let mut prompt = Prompt::confirm("Sure?".into(), action);
    prompt.text = text.map(str::to_owned);
    bench.app.answer(prompt, true, false);
    bench.rest();
}

/// The scene of [`dub`] while its captions are edited.
fn editing() -> Scene {
    Scene { editor_mode: EditorMode::Edit, ..dub() }
}

fn roles_of(scene: &Scene) -> Vec<(u64, &str)> {
    scene.lines.iter().map(|line| (line.id, line.character.as_str())).collect()
}

#[test]
fn a_deleted_role_gives_its_lines_to_the_chosen_role() -> Result<()> {
    // The last choice asks for the name of a new role.
    for (chosen, name, receiver) in [(0, "ignored", "B"), (1, "ignored", "C"), (2, "  Narrator ", "Narrator")] {
        let mut bench = Bench::new(editing(), 20.0)?;
        let mut prompt = Prompt::confirm("Move where?".into(), PromptAction::DeleteTrack("A".into()));
        prompt.text = Some(name.into());
        prompt.choices = Some((vec!["B".into(), "C".into(), "New".into()], chosen));
        bench.app.answer(prompt, true, false);
        let expected: Vec<(u64, &str)> = roles_of(&dub()).into_iter().map(|(id, role)| (id, match role { "A" => receiver, "B" => "B", _ => "C" })).collect();
        assert_eq!(roles_of(&bench.app.scene), expected);
        assert!(!bench.app.scene.roles.contains(&"A".to_owned()));
        assert!(bench.app.trash.is_empty());
        assert_eq!(bench.line(2).take, dub().lines[1].take, "The recording moves along");
    }
    Ok(())
}

#[test]
fn a_renamed_role_stays_selected_and_an_empty_name_changes_nothing() -> Result<()> {
    let mut bench = Bench::new(editing(), 20.0)?;
    bench.app.selected_role = Some("A".into());
    accept(&mut bench, PromptAction::RenameRole("B".into()), Some("Bob"));
    assert_eq!(bench.app.selected_role.as_deref(), Some("A"));
    accept(&mut bench, PromptAction::RenameRole("A".into()), Some("  Anna "));
    assert_eq!(bench.app.selected_role.as_deref(), Some("Anna"));
    assert_eq!(roles_of(&bench.app.scene), [(1, "Anna"), (2, "Anna"), (3, "Bob"), (4, "Bob"), (5, "Bob"), (6, "C")]);
    let before = bench.app.scene.clone();
    accept(&mut bench, PromptAction::RenameRole("Anna".into()), Some("   "));
    accept(&mut bench, PromptAction::AddRole, Some(" "));
    assert_eq!(bench.app.scene, before);
    accept(&mut bench, PromptAction::AddRole, Some("Dog"));
    assert_eq!(bench.app.scene.roles, ["Anna", "Bob", "C", "Dog"]);
    // An existing name joins the two roles.
    accept(&mut bench, PromptAction::RenameRole("Anna".into()), Some("C"));
    assert_eq!(roles_of(&bench.app.scene), [(1, "C"), (2, "C"), (3, "Bob"), (4, "Bob"), (5, "Bob"), (6, "C")]);
    assert_eq!(bench.app.selected_role.as_deref(), Some("C"));
    Ok(())
}

#[test]
fn free_tracks_are_renamed_trashed_and_removed_for_good() -> Result<()> {
    let mut bench = Bench::new(tracks(), 20.0)?;
    let before = bench.app.scene.clone();
    accept(&mut bench, PromptAction::RenameFreeTrack("b".into()), Some(" "));
    assert_eq!(bench.app.scene, before);
    accept(&mut bench, PromptAction::RenameFreeTrack("b".into()), Some(" Guests "));
    assert_eq!(bench.app.scene.tracks[1].name, "Guests");
    accept(&mut bench, PromptAction::TrashFreeTrack("b".into()), None);
    assert!(bench.app.scene.tracks[1].deleted.is_some());
    assert_eq!(bench.app.scene.clips.len(), 3, "The clips wait in the trash");
    accept(&mut bench, PromptAction::PurgeFreeTrack("b".into()), None);
    assert_eq!(bench.app.scene.tracks.iter().map(|track| track.id.as_str()).collect::<Vec<_>>(), ["a", "c"]);
    assert!(bench.app.scene.clips.iter().all(|clip| clip.track == "a"));
    Ok(())
}

#[test]
fn prompt_tab_to_cancel_keeps_focus_and_enter_cancels() -> Result<()> {
    let mut bench = Bench::new(editing(), 20.0)?;
    let mut prompt = Prompt::confirm("Name?".into(), PromptAction::AddRole);
    prompt.text = Some("Dog".into());
    bench.app.ask(prompt);
    bench.rest();
    assert!(bench.ctx.text_edit_focused());
    bench.press(egui::Key::Tab);
    bench.rest();
    assert!(!bench.ctx.text_edit_focused());
    bench.press(egui::Key::Enter);
    assert!(bench.app.prompt.is_none());
    assert_eq!(bench.app.scene.roles, ["A", "B", "C"]);
    Ok(())
}

#[test]
fn prompt_empty_enter_keeps_typing_available_until_valid() -> Result<()> {
    let mut bench = Bench::new(editing(), 20.0)?;
    let mut prompt = Prompt::confirm("Name?".into(), PromptAction::AddRole);
    prompt.text = Some(String::new());
    bench.app.ask(prompt);
    bench.rest();
    bench.press(egui::Key::Enter);
    assert!(bench.app.prompt.is_some() && bench.ctx.text_edit_focused());
    bench.type_text("Dog");
    bench.press(egui::Key::Enter);
    assert!(bench.app.prompt.is_none());
    assert_eq!(bench.app.scene.roles, ["A", "B", "C", "Dog"]);
    Ok(())
}

#[test]
fn a_question_declined_or_escaped_changes_nothing() -> Result<()> {
    let actions = [
        PromptAction::TrashTrack("A".into()),
        PromptAction::DeleteRole("A".into()),
        PromptAction::RemoveBacking,
        PromptAction::ResetRoles,
        PromptAction::Reassign(1, "B".into()),
    ];
    let mut scene = editing();
    scene.role_claims.insert("A".into(), "Ann".into());
    let mut bench = Bench::new(scene, 20.0)?;
    let before = bench.app.scene.clone();
    for action in actions {
        bench.app.ask(Prompt::confirm("Sure?".into(), action.clone()));
        bench.rest();
        assert!(bench.shown(Role::Label, "Sure?"));
        bench.press(egui::Key::Escape);
        assert!(bench.app.prompt.is_none());
        bench.app.answer(Prompt::confirm("Sure?".into(), action), false, false);
        assert_eq!(bench.app.scene, before);
    }
    Ok(())
}

#[test]
fn a_filled_role_is_trashed_with_its_lines() -> Result<()> {
    let mut bench = Bench::new(editing(), 20.0)?;
    accept(&mut bench, PromptAction::TrashTrack("A".into()), None);
    assert_eq!(bench.app.trash.iter().map(|line| line.id).collect::<Vec<_>>(), [1, 2]);
    assert_eq!(bench.app.scene.roles, ["B", "C"]);
    Ok(())
}

#[test]
fn lines_added_while_asking_survive_the_deletion_of_an_empty_track() -> Result<()> {
    let mut scene = editing();
    scene.lines.pop();
    let mut bench = Bench::new(scene, 20.0)?;
    let question = Prompt::confirm("Delete the empty track?".into(), PromptAction::DeleteRole("C".into()));
    // Someone else moves a recorded line there.
    bench.app.edit_room(Edit::Scene(editor::SceneOp::SetCharacter { ids: vec![5], character: "C".into() }));
    bench.app.answer(question, true, false);
    assert!(bench.app.trash.is_empty(), "{:?} went to the trash", bench.app.trash.iter().map(|line| line.id).collect::<Vec<_>>());
    assert_eq!(bench.line(5).character, "C");
    Ok(())
}

/// Ann moderates Olga's room and holds role A there and in the scene opened next, whose
/// lines have the same numbers.
fn between_scenes(editor_mode: EditorMode, mut act: impl FnMut(&mut Bench)) -> Result<Bench> {
    let mut scene = Scene { editor_mode, ..dub() };
    scene.role_claims.insert("A".into(), "Ann".into());
    record(&mut scene, 1);
    let mut bench = Bench::new(scene, 20.0)?;
    let host = bench.join()?;
    let mut snapshot = host.snapshot();
    snapshot.moderators.insert("Ann".into());
    bench.app.take_snapshot(snapshot.clone());
    act(&mut bench);
    assert_eq!(bench.app.session.queued_edits(), 0);
    snapshot.active_session = Some("next".into());
    snapshot.scene.title = "Next".into();
    for line in &mut snapshot.scene.lines {
        line.caption = format!("Next {}", line.id);
    }
    bench.app.take_snapshot(snapshot);
    assert_eq!(bench.app.scene.title, "Next");
    Ok(bench)
}

#[test]
fn another_scene_of_the_room_starts_without_the_selection_of_the_last() -> Result<()> {
    let bench = between_scenes(EditorMode::Edit, |bench| {
        bench.app.selected = BTreeSet::from([1, 2]);
        bench.app.selected_role = Some("A".into());
        bench.app.draft = Some(bench.line(1).clone());
        bench.app.transport.position = 5.0;
    })?;
    let app = &bench.app;
    assert!(app.selected.is_empty() && app.selected_role.is_none() && app.draft.is_none());
    assert_eq!(app.transport.position, 0.0);
    Ok(())
}

#[test]
fn a_question_about_the_last_scene_does_not_act_on_the_next() -> Result<()> {
    for action in [PromptAction::Reassign(1, "B".into()), PromptAction::TrashTrack("A".into()), PromptAction::RenameRole("A".into())] {
        let mut bench = between_scenes(EditorMode::Edit, |bench| {
            let mut prompt = Prompt::confirm("Sure?".into(), action.clone());
            prompt.text = Some("Anna".into());
            bench.app.ask(prompt);
        })?;
        if let Some(prompt) = bench.app.prompt.take() {
            bench.app.answer(prompt, true, false);
        }
        assert_eq!(bench.app.session.queued_edits(), 0, "{action:?}");
    }
    Ok(())
}

#[test]
fn effects_of_the_last_scene_are_not_saved_to_the_next() -> Result<()> {
    let mut bench = between_scenes(EditorMode::Dub, |bench| {
        bench.app.open_effects(FxScope::Takes(vec![1]));
        bench.rest();
        let echo = bench.app.prefs.locale.tr("fx.name.echo");
        bench.click_button(echo);
        assert!(bench.app.effect_draft.is_some());
    })?;
    bench.rest();
    let save = bench.tr("chain.applyTake");
    if bench.shown(Role::Button, save) && bench.enabled(Role::Button, save) {
        bench.click_button(save);
    }
    assert_eq!(bench.app.session.queued_edits(), 0);
    Ok(())
}
