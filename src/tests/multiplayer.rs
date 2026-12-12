//! Scenario tests: multiplayer. Hosts and guests run in this process over loopback.
use crate::archive::Store;
use crate::model::{Line, Scene};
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
