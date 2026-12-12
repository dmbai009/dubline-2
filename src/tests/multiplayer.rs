//! Scenario tests: multiplayer. Hosts and guests run in this process over loopback.
use crate::archive::Store;
use crate::model::{Line, Scene, Take};
use crate::room::{Edit, Error, Guest, Host};
use anyhow::{Context, Result};

/// A scene with two roles and three lines.
fn scene() -> Scene {
    let mut scene = Scene::new("Studio".into());
    scene.roles = vec!["Hero".into(), "Friend".into()];
    for (id, role) in [(1, "Hero"), (2, "Friend"), (3, "Hero")] {
        scene.lines.push(Line { id, character: role.into(), caption: format!("Line {id}"), start: id as f64, end: id as f64 + 0.5, ..Line::default() });
    }
    scene
}

/// The text of a refusal; panics when the request succeeded.
fn refusal<T>(result: Result<T>) -> String {
    match result {
        Ok(_) => panic!("expected a refusal"),
        Err(error) => format!("{error:#}"),
    }
}

#[test]
fn names_are_told_apart_without_spaces_and_letter_case() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let host = Host::start(0, "  Älice ".into(), scene(), Store::new(directory.path().join("host"))?)?;
    let invite = host.invite("127.0.0.1");
    assert_eq!(host.snapshot().participants, ["Älice"], "The host's own name is trimmed");
    // Lookalikes of the host and of another guest are refused, whatever their case or spaces.
    for name in ["älice", " ÄLICE", "Älice  "] {
        assert!(refusal(Guest::join(&invite, &host.code, name)).contains("in use"), "{name:?}");
    }
    let bob = Guest::join(&invite, &host.code, "  Bob ")?;
    for name in ["bob", "BOB ", "\tBob"] {
        assert!(refusal(Guest::join(&invite, &host.code, name)).contains("in use"), "{name:?}");
    }
    // Nickname rules: 1 to 16 characters of any script, no control characters.
    for name in ["", "   ", "Seventeen chars!!", "Bad\u{7}name", "Line\nbreak"] {
        assert!(Guest::join(&invite, &host.code, name).is_err(), "{name:?}");
    }
    Guest::join(&invite, &host.code, "Шістнадцять_букв")?;
    let mut participants = host.snapshot().participants;
    participants.sort();
    assert_eq!(participants, ["Bob", "Älice", "Шістнадцять_букв"]);
    // Claims carry the trimmed name, so the guest's window recognizes them as its own.
    bob.edit(Edit::ClaimRole { role: "Hero".into(), release: false })?;
    assert_eq!(host.snapshot().scene.role_claims["Hero"], "Bob");
    // Renames follow the same rules, but a guest may change the case of its own name.
    assert!(refusal(bob.edit(Edit::Rename(" älice".into()))).contains("in use"));
    assert!(refusal(bob.edit(Edit::Rename("шістнадцять_БУКВ".into()))).contains("in use"));
    bob.edit(Edit::Rename(" BOB ".into()))?;
    assert_eq!(host.snapshot().scene.role_claims["Hero"], "BOB");
    let error = bob.edit(Edit::Rename(String::new())).err().context("An empty name is refused")?;
    assert!(Error::find(&error).is_none_or(|reason| matches!(reason, Error::Other(_))));
    Ok(())
}

#[test]
fn guessing_the_code_locks_out_new_devices_but_not_admitted_ones() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let host = Host::start(0, "Alice".into(), scene(), Store::new(directory.path().join("host"))?)?;
    let invite = host.invite("127.0.0.1");
    let bob = Guest::join_as(&invite, &host.code, "Bob", "device-bob")?;
    bob.leave()?;
    // Wrong codes from many devices lock the room for everyone new.
    let mut guesses = 0;
    while !refusal(Guest::join_as(&invite, "000000000000", "Mallory", &format!("guess-{guesses}"))).contains("Too many") {
        guesses += 1;
        assert!(guesses < 100, "Guessing never locks the room");
    }
    assert!(guesses >= 5, "A few typos do not lock the room ({guesses})");
    assert!(refusal(Guest::join_as(&invite, &host.code, "Carol", "device-carol")).contains("Too many"));
    // A device admitted before still gets in with the right code, and only with it.
    assert!(refusal(Guest::join_as(&invite, "000000000000", "Bob", "device-bob")).contains("Too many"));
    let back = Guest::join_as(&invite, &host.code, "Bob", "device-bob")?;
    assert!(back.poll(0)?.is_some_and(|snapshot| snapshot.participants.contains(&"Bob".to_owned())));
    // Older guests without a device identifier are new every time.
    assert!(refusal(Guest::join_as(&invite, &host.code, "Dave", "")).contains("Too many"));
    Ok(())
}

#[test]
fn a_device_that_returns_takes_its_name_back_and_nobody_else_can() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let host = Host::start(0, "Alice".into(), scene(), Store::new(directory.path().join("host"))?)?;
    let invite = host.invite("127.0.0.1");
    let before = Guest::join_as(&invite, &host.code, "Bob", "device-bob")?;
    before.edit(Edit::ClaimRole { role: "Hero".into(), release: false })?;
    host.apply(Edit::SetModerator { participant: "Bob".into(), enabled: true })?;
    // Another device cannot take the name while Bob is in the room.
    assert!(refusal(Guest::join_as(&invite, &host.code, "bob", "device-mallory")).contains("in use"));
    // Bob's app restarts and joins again before the host forgot the first visit.
    let after = Guest::join_as(&invite, &host.code, "Bob", "device-bob")?;
    let snapshot = host.snapshot();
    assert_eq!(snapshot.participants.iter().filter(|name| *name == "Bob").count(), 1, "One Bob in the room");
    assert!(snapshot.moderators.contains("Bob"), "Bob keeps the role the host gave him");
    assert_eq!(snapshot.scene.role_claims["Hero"], "Bob");
    after.edit(Edit::Chat("back".into()))?;
    assert_eq!(Error::find(&before.poll(0).err().context("The first visit ended")?), Some(&Error::Expired));
    // A device that was removed stays out under any name.
    host.apply(Edit::DisconnectParticipant("Bob".into()))?;
    assert_eq!(Error::find(&Guest::join_as(&invite, &host.code, "Bob", "device-bob").err().context("Removed")?), Some(&Error::Removed));
    Ok(())
}

#[test]
fn opening_another_scene_ends_the_screening_and_recording_marks() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let host = Host::start(0, "Alice".into(), scene(), Store::new(directory.path().join("host"))?)?;
    let guest = Guest::join(&host.invite("127.0.0.1"), &host.code, "Bob")?;
    guest.edit(Edit::ClaimRole { role: "Hero".into(), release: false })?;
    guest.edit(Edit::Recording(Some(1)))?;
    host.apply(Edit::WatchStart { position: 12.0, rate: 1.0 })?;
    let watching = guest.poll(0)?.context("snapshot")?;
    assert!(watching.signals.watch.is_some() && watching.signals.recording.contains_key("Bob"));
    let mut next = Scene::new("Next episode".into());
    next.roles = vec!["Narrator".into()];
    next.lines.push(Line { id: 1, character: "Narrator".into(), start: 0.5, end: 1.5, ..Line::default() });
    host.replace(next, Vec::new())?;
    let switched = guest.poll(watching.revision)?.context("The switch reaches the guest")?;
    assert_eq!(switched.scene.title, "Next episode");
    assert!(switched.signals.watch.is_none(), "Nobody keeps watching the previous scene");
    assert!(switched.signals.recording.is_empty(), "Line 1 of the new scene is not being recorded");
    assert_eq!(switched.chat.last().and_then(|message| message.system.as_deref()), Some("system.watchStop"));
    // The host can start a new screening of the new scene.
    host.apply(Edit::WatchStart { position: 0.0, rate: 1.0 })?;
    assert_eq!(host.snapshot().signals.watch.context("watch")?.position, 0.0);
    Ok(())
}

#[test]
fn a_refused_retake_request_notifies_nobody() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let mut scene = scene();
    scene.lines[0].take = Take { asset: Some("recordings/bob.wav".into()), id: Some("bob-take".into()), recorded_by: Some("Bob".into()), ..Take::default() };
    let host = Host::start(0, "Alice".into(), scene, Store::new(directory.path().join("host"))?)?;
    let invite = host.invite("127.0.0.1");
    let _bob = Guest::join(&invite, &host.code, "Bob")?;
    let carol = Guest::join(&invite, &host.code, "Carol")?;
    host.apply(Edit::SetModerator { participant: "Carol".into(), enabled: true })?;
    let line = host.snapshot().scene.lines[0].clone();
    let flag = |comment: String| Edit::UpdateLine { expected: line.clone(), line: Line { needs_retake: true, retake_comment: Some(comment), ..line.clone() } };
    // A comment over the limit is refused for the host and a moderator alike, and leaves no
    // notice behind that every snapshot would carry.
    let huge = "x".repeat(100_000);
    assert!(host.apply(flag(huge.clone())).is_err());
    assert!(carol.edit(flag(huge)).is_err());
    let after = host.snapshot();
    assert!(after.signals.notices.is_empty(), "{} notices", after.signals.notices.len());
    assert!(!after.scene.lines[0].needs_retake);
    // A valid request reaches whoever recorded the take, once.
    carol.edit(flag("Louder".into()))?;
    let notices = host.snapshot().signals.notices;
    assert_eq!(notices.iter().map(|notice| (notice.to.as_str(), notice.by.as_str(), notice.comment.as_str())).collect::<Vec<_>>(), [("Bob", "Carol", "Louder")]);
    Ok(())
}
