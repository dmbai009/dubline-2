//! Scenario tests: multiplayer. Hosts and guests run in this process over loopback.
use crate::archive::Store;
use crate::editor::{Patch, SceneOp};
use crate::model::{EditorMode, Line, Scene, Take, timestamp_ms};
use crate::room::{Edit, Error, Guest, Host, Link, LinkEvent, Presence, Snapshot, Timing};
use anyhow::{Context, Result, ensure};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

/// Heartbeats fast enough for tests to notice lost connections quickly.
const FAST: Timing = Timing { heartbeat: Duration::from_millis(200), silence: Duration::from_secs(2) };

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
fn parity_reconnect_with_new_capitalization_moves_roles_and_undo() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let host = Host::start(0, "Alice".into(), scene(), Store::new(directory.path().join("host"))?)?;
    let invite = host.invite("127.0.0.1");
    let before = Guest::join_as(&invite, &host.code, "Bob", "device-bob")?;
    before.edit(Edit::ClaimRole { role: "Hero".into(), release: false })?;
    host.apply(Edit::SetModerator { participant: "Bob".into(), enabled: true })?;
    let after = Guest::join_as(&invite, &host.code, "bob", "device-bob")?;
    let snapshot = host.snapshot();
    assert!(snapshot.moderators.contains("bob") && !snapshot.moderators.contains("Bob"));
    assert_eq!(snapshot.scene.role_claims["Hero"], "bob");
    after.edit(Edit::UndoCaptionEdit)?;
    assert!(!host.snapshot().scene.role_claims.contains_key("Hero"));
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

/// A guest's live session with everything it reported and the room it shows now.
struct Follower {
    _link: Link,
    events: mpsc::Receiver<LinkEvent>,
    latest: Arc<Mutex<Option<Snapshot>>>,
}

fn follow(guest: &Guest) -> Follower {
    let (sender, events) = mpsc::channel();
    let sender = Mutex::new(sender);
    let latest: Arc<Mutex<Option<Snapshot>>> = Arc::default();
    let shown = latest.clone();
    let link = Link::start(guest, FAST, move |event| {
        if let LinkEvent::Snapshot(snapshot) = &event {
            *shown.lock().unwrap() = Some(snapshot.clone());
        }
        let _ = sender.lock().unwrap().send(event);
    });
    Follower { _link: link, events, latest }
}

impl Follower {
    fn latest(&self) -> Option<Snapshot> {
        self.latest.lock().unwrap().clone()
    }

    /// Whether the guest shows the host's room, apart from ping that moves all the time.
    fn caught_up(&self, host: &Host) -> bool {
        self.latest().is_some_and(|snapshot| settled(snapshot) == settled(host.snapshot()))
    }

    /// Everything reported so far.
    fn drain(&self) -> Vec<LinkEvent> {
        self.events.try_iter().collect()
    }
}

fn settled(mut snapshot: Snapshot) -> Snapshot {
    snapshot.signals.peers.clear();
    snapshot.scene.media.original_video = None;
    snapshot.scene.media.original_video_name = None;
    snapshot
}

/// Waits up to 15 seconds for `done`.
fn eventually(what: &str, mut done: impl FnMut() -> bool) -> Result<()> {
    let deadline = Instant::now() + Duration::from_secs(15);
    while !done() {
        ensure!(Instant::now() < deadline, "Timed out waiting: {what}");
        std::thread::sleep(Duration::from_millis(10));
    }
    Ok(())
}

/// A tiny deterministic generator, so that random scenarios repeat.
struct Dice(u64);

impl Dice {
    fn roll(&mut self, bound: u64) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0 % bound.max(1)
    }
}

/// Forwards connections to a room and cuts them all on demand, like a network outage.
struct Outage {
    port: u16,
    open: Arc<Mutex<Vec<TcpStream>>>,
}

impl Outage {
    fn start(target: u16) -> Result<Self> {
        let listener = TcpListener::bind("127.0.0.1:0")?;
        let port = listener.local_addr()?.port();
        let open: Arc<Mutex<Vec<TcpStream>>> = Arc::default();
        let tracked = open.clone();
        std::thread::spawn(move || {
            for client in listener.incoming().flatten() {
                let Ok(server) = TcpStream::connect(("127.0.0.1", target)) else { continue };
                let (Ok(client_copy), Ok(server_copy)) = (client.try_clone(), server.try_clone()) else { continue };
                if let (Ok(first), Ok(second)) = (client.try_clone(), server.try_clone()) {
                    tracked.lock().unwrap().extend([first, second]);
                }
                for (mut from, mut to) in [(client, server_copy), (server, client_copy)] {
                    std::thread::spawn(move || {
                        let _ = std::io::copy(&mut from, &mut to);
                        let _ = to.shutdown(Shutdown::Both);
                    });
                }
            }
        });
        Ok(Self { port, open })
    }

    /// Cuts every connection open now; new ones go through again.
    fn cut(&self) {
        for socket in self.open.lock().unwrap().drain(..) {
            let _ = socket.shutdown(Shutdown::Both);
        }
    }
}

#[test]
fn a_full_room_holds_24_guests_with_live_sessions_and_frees_places() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let host = Host::start(0, "Alice".into(), scene(), Store::new(directory.path().join("host"))?)?;
    let invite = host.invite("127.0.0.1");
    let guests = (0..24).map(|index| Guest::join(&invite, &host.code, &format!("Guest{index}"))).collect::<Result<Vec<_>>>()?;
    assert!(refusal(Guest::join(&invite, &host.code, "Late")).contains("full"));
    let followers: Vec<Follower> = guests.iter().map(follow).collect();
    host.apply(Edit::Chat("everyone".into()))?;
    for follower in &followers {
        eventually("every guest hears the host", || follower.caught_up(&host))?;
    }
    assert_eq!(host.snapshot().participants.len(), 25);
    guests[7].leave()?;
    let late = Guest::join(&invite, &host.code, "Late")?;
    let _late = follow(&late);
    late.edit(Edit::Chat("made it".into()))?;
    for (index, follower) in followers.iter().enumerate().filter(|(index, _)| *index != 7) {
        eventually("the newcomer is seen", || follower.caught_up(&host))?;
        assert!(follower.drain().iter().all(|event| !matches!(event, LinkEvent::Ended(_))), "Guest{index} stays");
    }
    Ok(())
}

#[test]
fn every_session_resumes_after_an_outage_and_replayed_edits_apply_once() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let host = Host::start(0, "Alice".into(), scene(), Store::new(directory.path().join("host"))?)?;
    let network = Outage::start(host.port)?;
    let invite = format!("127.0.0.1:{}#{}", network.port, host.public_key);
    let guests = (0..12).map(|index| Guest::join(&invite, &host.code, &format!("Guest{index}"))).collect::<Result<Vec<_>>>()?;
    let followers: Vec<Follower> = guests.iter().map(follow).collect();
    for follower in &followers {
        eventually("the first snapshot", || follower.caught_up(&host))?;
    }
    for (index, guest) in guests.iter().enumerate() {
        guest.edit_once(Edit::Chat(format!("before {index}")), format!("op-{index}"))?;
    }
    // Every connection drops at once while the room keeps changing.
    network.cut();
    for round in 0..3 {
        host.apply(Edit::Chat(format!("during {round}")))?;
    }
    for follower in &followers {
        eventually("the outage is noticed", || follower.drain().iter().any(|event| matches!(event, LinkEvent::Lost(_))))?;
    }
    // Answers were lost, so every guest sends its edit again after reconnecting.
    for (index, guest) in guests.iter().enumerate() {
        guest.edit_once(Edit::Chat(format!("before {index}")), format!("op-{index}"))?;
    }
    host.apply(Edit::Chat("after".into()))?;
    for follower in &followers {
        eventually("every guest is back in step", || follower.caught_up(&host))?;
        assert!(follower.drain().iter().all(|event| !matches!(event, LinkEvent::Ended(_))), "Nobody had to join again");
    }
    let chat = host.snapshot().chat;
    for index in 0..12 {
        assert_eq!(chat.iter().filter(|message| message.text == format!("before {index}")).count(), 1, "op-{index}");
    }
    Ok(())
}

#[test]
fn concurrent_edits_of_several_guests_converge_everywhere() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let mut scene = scene();
    scene.editor_mode = EditorMode::Edit;
    let host = Host::start(0, "Alice".into(), scene, Store::new(directory.path().join("host"))?)?;
    let invite = host.invite("127.0.0.1");
    let names = ["Bob", "Cid", "Dee", "Eve"];
    let guests = names.iter().map(|name| Guest::join(&invite, &host.code, name)).collect::<Result<Vec<_>>>()?;
    let followers: Vec<Follower> = guests.iter().map(follow).collect();
    for follower in &followers {
        eventually("the first snapshot", || follower.caught_up(&host))?;
    }
    let outcomes = std::thread::scope(|scope| {
        let workers: Vec<_> = guests
            .iter()
            .zip(followers.iter().map(|follower| follower.latest.clone()))
            .enumerate()
            .map(|(seat, (guest, shown))| {
                scope.spawn(move || -> Result<(Vec<String>, usize)> {
                    let mut dice = Dice(0x9E37_79B9_7F4A_7C15 ^ ((seat as u64 + 1) * 0x2545_F491));
                    let (mut said, mut accepted) = (Vec::new(), 0);
                    for step in 0..30 {
                        let view = shown.lock().unwrap().clone().context("snapshot")?;
                        let lines = &view.scene.lines;
                        let pick = lines.get(dice.roll(lines.len() as u64) as usize).cloned();
                        let edit = match (dice.roll(6), pick) {
                            (0, _) => Edit::Chat(format!("{seat}-{step}")),
                            (1, Some(line)) => Edit::ClaimLine { id: line.id, release: dice.roll(2) == 0 },
                            (2, Some(line)) => {
                                let mut patch = Patch::line(&line, &line);
                                patch.value.caption = format!("{} by {seat}", line.caption.chars().take(20).collect::<String>());
                                Edit::PatchLines(vec![patch])
                            }
                            (3, _) => Edit::Scene(SceneOp::CreateLine(Line {
                                character: if dice.roll(2) == 0 { "Hero" } else { "Friend" }.into(),
                                start: 10.0 + dice.roll(500) as f64,
                                end: 11.0 + dice.roll(500) as f64 + 500.0,
                                ..Line::default()
                            })),
                            (4, Some(line)) if lines.len() > 2 => Edit::Scene(SceneOp::DeleteLines(vec![line.id])),
                            (_, Some(line)) => Edit::Scene(SceneOp::SetCharacter { ids: vec![line.id], character: if line.character == "Hero" { "Friend" } else { "Hero" }.into() }),
                            (_, None) => Edit::Chat(format!("{seat}-{step}")),
                        };
                        let chat = matches!(&edit, Edit::Chat(_)).then(|| format!("{seat}-{step}"));
                        // Edits based on a view another guest just changed are refused; that is fine.
                        if guest.edit(edit).is_ok() {
                            accepted += 1;
                            said.extend(chat);
                        }
                    }
                    Ok((said, accepted))
                })
            })
            .collect();
        workers.into_iter().map(|worker| worker.join().expect("guest thread")).collect::<Result<Vec<_>>>()
    })?;
    let accepted: usize = outcomes.iter().map(|(_, accepted)| accepted).sum();
    assert!(accepted >= 40, "Only {accepted} of 120 edits went through");
    host.apply(Edit::Chat("done".into()))?;
    for follower in &followers {
        eventually("every guest shows the host's room", || follower.caught_up(&host))?;
    }
    let final_room = host.snapshot();
    final_room.scene.validate()?;
    let chat: Vec<&str> = final_room.chat.iter().map(|message| message.text.as_str()).collect();
    for (seat, (said, _)) in outcomes.iter().enumerate() {
        assert!(said.iter().all(|text| chat.contains(&text.as_str())), "Guest {seat}'s messages arrived");
        let authors = final_room.chat.iter().filter(|message| message.text.starts_with(&format!("{seat}-"))).map(|message| message.author.as_str());
        assert!(authors.into_iter().all(|author| author == names[seat]), "Messages carry their real author");
    }
    // Every line holds the trimmed caption edits of whoever changed it last; nothing grew without bound.
    assert!(final_room.scene.lines.iter().all(|line| line.caption.chars().count() <= 30));
    Ok(())
}

/// A short mono recording in `store`, as a guest's take.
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
fn idle_connections_cannot_keep_guests_out_of_the_room() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let host = Host::start(0, "Alice".into(), scene(), Store::new(directory.path().join("host"))?)?;
    let invite = host.invite("127.0.0.1");
    let live = Guest::join(&invite, &host.code, "Live")?;
    let polling = Guest::join(&invite, &host.code, "Poll")?;
    polling.edit(Edit::ClaimRole { role: "Hero".into(), release: false })?;
    let follower = follow(&live);
    eventually("the session opens", || follower.caught_up(&host))?;
    // Far more connections than the room has places, all silent. They come over loopback,
    // as relays and tunnels bring guests, so no limit per address applies to them.
    let idle = (0..60).map(|_| TcpStream::connect(("127.0.0.1", host.port))).collect::<std::io::Result<Vec<_>>>()?;
    std::thread::sleep(Duration::from_millis(200));
    // Joins, polls, edits and uploads still go through.
    let fresh = Guest::join(&invite, &host.code, "Fresh")?;
    fresh.poll(0)?.context("The newcomer sees the room")?;
    polling.poll(0)?.context("The poll is answered")?;
    polling.edit(Edit::Chat("still here".into()))?;
    let local = Store::new(directory.path().join("guest"))?;
    let take = Take { asset: Some(recording(&local)?), upload_id: Some("upload".into()), ..Take::default() };
    polling.upload(&local, 1, None, take)?;
    assert_eq!(host.snapshot().scene.lines[0].take.recorded_by.as_deref(), Some("Poll"));
    // The live session carries edits both ways.
    live.edit(Edit::Chat("through the session".into()))?;
    host.apply(Edit::Chat("pushed".into()))?;
    eventually("the push arrives", || follower.caught_up(&host))?;
    // Connections that never send a request are closed within seconds.
    let started = Instant::now();
    for mut socket in idle {
        socket.set_read_timeout(Some(Duration::from_secs(10)))?;
        let mut byte = [0u8; 1];
        let closed = matches!(std::io::Read::read(&mut socket, &mut byte), Ok(0) | Err(_));
        assert!(closed, "An idle connection got an answer");
    }
    assert!(started.elapsed() < Duration::from_secs(6), "Idle connections lingered for {:?}", started.elapsed());
    // A connection that trickles its handshake byte by byte is closed all the same.
    let mut trickle = TcpStream::connect(("127.0.0.1", host.port))?;
    trickle.set_read_timeout(Some(Duration::from_millis(500)))?;
    let started = Instant::now();
    let mut answered = false;
    while started.elapsed() < Duration::from_secs(8) {
        if std::io::Write::write_all(&mut trickle, &[1]).is_err() {
            break;
        }
        let mut byte = [0u8; 1];
        match std::io::Read::read(&mut trickle, &mut byte) {
            Ok(0) => break,
            Ok(_) => answered = true,
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock || error.kind() == std::io::ErrorKind::TimedOut => {}
            Err(_) => break,
        }
    }
    assert!(!answered && started.elapsed() < Duration::from_secs(5), "A trickling connection stayed {:?}", started.elapsed());
    polling.edit(Edit::Chat("back".into()))?;
    Ok(())
}

#[test]
fn an_edit_refused_for_a_lease_goes_through_when_retried_and_applies_once() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let mut scene = scene();
    scene.editor_mode = EditorMode::Edit;
    let host = Host::start(0, "Alice".into(), scene, Store::new(directory.path().join("host"))?)?;
    let invite = host.invite("127.0.0.1");
    let (bob, cid) = (Guest::join(&invite, &host.code, "Bob")?, Guest::join(&invite, &host.code, "Cid")?);
    let revision = host.snapshot().revision;
    bob.poll_presence(revision, None, None, Some(Presence { editing: vec![2], ..Presence::default() }))?;
    let line = host.snapshot().scene.lines[1].clone();
    let mut patch = Patch::line(&line, &line);
    patch.value.caption = "Cid's".into();
    let edit = Edit::PatchLines(vec![patch]);
    let refused = cid.edit_once(edit.clone(), "cid-1".into()).err().context("Bob holds the line")?;
    assert_eq!(Error::find(&refused), Some(&Error::Locked { by: "Bob".into() }));
    // A refused operation is not remembered: the same one applies once Bob lets go.
    bob.poll_presence(revision, None, None, Some(Presence::default()))?;
    cid.edit_once(edit.clone(), "cid-1".into())?;
    assert_eq!(host.snapshot().scene.lines[1].caption, "Cid's");
    // Replays of it, over a one-shot connection or the live session, change nothing more.
    let after = host.snapshot().revision;
    cid.edit_once(edit.clone(), "cid-1".into())?;
    let follower = follow(&cid);
    eventually("the session opens", || follower.caught_up(&host))?;
    cid.edit_once(edit, "cid-1".into())?;
    assert_eq!(host.snapshot().revision, after);
    cid.edit(Edit::UndoCaptionEdit)?;
    assert_eq!(host.snapshot().scene.lines[1].caption, "Line 2", "One undo step, not three");
    Ok(())
}

#[test]
fn guests_agree_with_the_host_clock_for_watch_together() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let host = Host::start(0, "Alice".into(), scene(), Store::new(directory.path().join("host"))?)?;
    let guest = Guest::join(&host.invite("127.0.0.1"), &host.code, "Bob")?;
    let follower = follow(&guest);
    let mut clocks = Vec::new();
    eventually("three heartbeats", || {
        clocks.extend(follower.drain().into_iter().filter_map(|event| if let LinkEvent::Clock { ping, offset } = event { Some((ping, offset)) } else { None }));
        clocks.len() >= 3
    })?;
    // Host and guest share this computer's clock: the measured offset stays within the round trip.
    for (ping, offset) in clocks {
        assert!(ping < 1_000 && offset.unsigned_abs() <= u64::from(ping) / 2 + 50, "ping {ping} ms, offset {offset} ms");
    }
    // A screening starts after its countdown on the host clock, at the same moment for everyone.
    let before = timestamp_ms();
    host.apply(Edit::WatchStart { position: 5.0, rate: 1.5 })?;
    eventually("the screening reaches the guest", || follower.latest().is_some_and(|snapshot| snapshot.signals.watch.is_some()))?;
    let watch = follower.latest().and_then(|snapshot| snapshot.signals.watch).context("watch")?;
    assert!((before + crate::room::WATCH_COUNTDOWN_MS..=timestamp_ms() + crate::room::WATCH_COUNTDOWN_MS).contains(&watch.at));
    // A one-shot poll reads the host clock too.
    let (_, time) = guest.poll_with(0, None, None)?;
    assert!(time.abs_diff(timestamp_ms()) < 1_000);
    Ok(())
}

#[test]
fn guests_of_a_restarted_host_join_again_with_the_same_invitation() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let store = Store::new(directory.path().join("host"))?;
    let first = Host::start(0, "Alice".into(), scene(), store.clone())?;
    let (identity, port, invite) = (first.identity().clone(), first.port, first.invite("127.0.0.1"));
    let guests = (0..6).map(|index| Guest::join_as(&invite, &first.code, &format!("Guest{index}"), &format!("device-{index}"))).collect::<Result<Vec<_>>>()?;
    let followers: Vec<Follower> = guests.iter().map(follow).collect();
    for follower in &followers {
        eventually("the first snapshot", || follower.caught_up(&first))?;
    }
    let room = first.snapshot().scene;
    drop(first);
    // The host comes back on the same port with the same invitation.
    let deadline = Instant::now() + Duration::from_secs(10);
    let host = loop {
        let host = Host::start_as(port, "Alice".into(), room.clone(), Vec::new(), store.clone(), Some(&identity))?;
        if host.port == port {
            break host;
        }
        drop(host);
        ensure!(Instant::now() < deadline, "The port did not come free");
        std::thread::sleep(Duration::from_millis(50));
    };
    assert_eq!(host.invite("127.0.0.1"), invite);
    // The host no longer knows the guests' sessions: each is told to join again, and does.
    let mut returned = Vec::new();
    for (index, follower) in followers.iter().enumerate() {
        eventually("the guest learns it must join again", || follower.drain().iter().any(|event| matches!(event, LinkEvent::Ended(Error::Expired))))?;
        assert_eq!(Error::find(&guests[index].edit(Edit::Chat("old".into())).unwrap_err()), Some(&Error::Expired));
        let guest = Guest::join_as(&invite, &identity.code, &format!("Guest{index}"), &format!("device-{index}"))?;
        returned.push((follow(&guest), guest));
    }
    host.apply(Edit::Chat("welcome back".into()))?;
    for (follower, guest) in &returned {
        eventually("the returned guest follows the room", || follower.caught_up(&host))?;
        guest.edit(Edit::ClaimLine { id: 2, release: true })?;
    }
    assert_eq!(host.snapshot().participants.len(), 7);
    Ok(())
}

#[test]
fn chat_keeps_the_newest_hundred_messages_on_every_guest() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let host = Host::start(0, "Alice".into(), scene(), Store::new(directory.path().join("host"))?)?;
    let guest = Guest::join(&host.invite("127.0.0.1"), &host.code, "Bob")?;
    let follower = follow(&guest);
    eventually("the first snapshot", || follower.caught_up(&host))?;
    for index in 0..130 {
        if index % 10 == 0 {
            host.apply(Edit::ForcePause)?;
        }
        guest.edit(Edit::Chat(format!("message {index}")))?;
    }
    eventually("the guest shows the same chat", || follower.caught_up(&host))?;
    let chat = follower.latest().context("snapshot")?.chat;
    assert_eq!(chat.len(), 100);
    assert_eq!(chat.last().map(|message| message.text.as_str()), Some("message 129"));
    // Room events are system messages with their key; guests cannot write one.
    let events: Vec<_> = chat.iter().filter(|message| message.system.is_some()).collect();
    assert!(!events.is_empty() && events.iter().all(|message| message.author.is_empty() && message.system.as_deref() == Some("system.forcePause")));
    assert!(chat.iter().filter(|message| message.system.is_none()).all(|message| message.author == "Bob"));
    Ok(())
}

#[test]
fn guests_report_only_plausible_ping_and_progress() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let host = Host::start(0, "Alice".into(), scene(), Store::new(directory.path().join("host"))?)?;
    let guest = Guest::join(&host.invite("127.0.0.1"), &host.code, "Bob")?;
    let revision = host.snapshot().revision;
    for (ping, activity, shown) in [
        (Some(35), Some(100), (Some(35), Some(100))),
        (Some(u32::MAX), Some(250), (None, None)),
        (Some(60_000), Some(0), (Some(60_000), Some(0))),
        (None, Some(101), (None, None)),
    ] {
        let answer = guest.poll_full(revision, ping, activity, None, None)?;
        let bob = answer.peers.get("Bob").context("Bob's status")?;
        assert_eq!((bob.ping, bob.activity), shown, "reported {ping:?} {activity:?}");
        assert!(answer.snapshot.is_none(), "Status never moves the room revision");
    }
    Ok(())
}

#[test]
fn a_room_opens_on_another_port_when_its_usual_one_is_taken() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let busy = TcpListener::bind("0.0.0.0:0")?;
    let port = busy.local_addr()?.port();
    let host = Host::start(port, "Alice".into(), scene(), Store::new(directory.path().join("host"))?)?;
    assert_ne!(host.port, port);
    // The invitation carries the port the room really listens on.
    let guest = Guest::join(&host.invite("127.0.0.1"), &host.code, "Bob")?;
    assert!(guest.poll(0)?.is_some());
    Ok(())
}

#[test]
fn a_silent_peer_costs_one_timeout_per_download_batch() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let host_store = Store::new(directory.path().join("host"))?;
    let mut scene = scene();
    let mut names = Vec::new();
    for line in &mut scene.lines {
        let name = recording(&host_store)?;
        line.take = Take { asset: Some(name.clone()), id: Some(format!("take-{}", line.id)), ..Take::default() };
        names.push(name);
    }
    let host = Host::start(0, "Alice".into(), scene, host_store)?;
    let invite = host.invite("127.0.0.1");
    // A participant offers every file from a server that accepts connections and then says nothing.
    let silent = TcpListener::bind("127.0.0.1:0")?;
    let port = silent.local_addr()?.port();
    let accepted: Arc<Mutex<Vec<TcpStream>>> = Arc::default();
    {
        let accepted = accepted.clone();
        std::thread::spawn(move || {
            for socket in silent.incoming().flatten() {
                accepted.lock().unwrap().push(socket);
            }
        });
    }
    let ghost = Guest::join(&invite, &host.code, "Ghost")?;
    ghost.set_peer_sharing(true);
    ghost.poll_peer(0, None, None, None, Some(crate::room::PeerInfo { port, key: "ab".repeat(32), have: names.clone() }))?;
    let bob = Guest::join(&invite, &host.code, "Bob")?;
    bob.set_peer_sharing(true);
    let local = Store::new(directory.path().join("bob"))?;
    let snapshot = bob.poll(0)?.context("snapshot")?;
    let started = Instant::now();
    bob.sync(&local, &snapshot.scene)?;
    let elapsed = started.elapsed();
    assert_eq!(accepted.lock().unwrap().len(), 1, "The silent participant was asked once for three files");
    assert!(elapsed < Duration::from_secs(8), "The batch took {elapsed:?}");
    assert_eq!(bob.peer_downloads(), 0);
    for name in &names {
        assert!(local.path(name)?.is_file(), "{name} came from the host");
    }
    Ok(())
}

#[test]
fn only_the_owner_of_a_line_can_say_they_are_recording_it() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let host = Host::start(0, "Alice".into(), scene(), Store::new(directory.path().join("host"))?)?;
    let invite = host.invite("127.0.0.1");
    let bob = Guest::join(&invite, &host.code, "Bob")?;
    let mallory = Guest::join(&invite, &host.code, "Mallory")?;
    bob.edit(Edit::ClaimRole { role: "Hero".into(), release: false })?;
    // Another guest cannot mark Bob's line, nor a line nobody claimed, by request or over a
    // live session.
    for line in [1, 2] {
        let refused = mallory.edit(Edit::Recording(Some(line))).err().context("Refused")?;
        assert_eq!(Error::find(&refused), Some(&Error::NotOwner), "line {line}");
    }
    let follower = follow(&mallory);
    eventually("the session opens", || follower.caught_up(&host))?;
    assert_eq!(Error::find(&mallory.edit(Edit::Recording(Some(1))).err().context("Refused")?), Some(&Error::NotOwner));
    assert!(host.snapshot().signals.recording.is_empty(), "Nobody shows as recording");
    // The owner can, and so can the host, who records any line.
    bob.edit(Edit::Recording(Some(3)))?;
    host.apply(Edit::Recording(Some(2)))?;
    let marks = host.snapshot().signals.recording;
    assert_eq!((marks.get("Bob"), marks.get("Alice"), marks.get("Mallory")), (Some(&3), Some(&2), None));
    // Nobody records in Edit mode; stopping is always possible.
    host.apply(Edit::SetEditMode(true))?;
    assert!(bob.edit(Edit::Recording(Some(1))).is_err());
    bob.edit(Edit::Recording(None))?;
    assert!(!host.snapshot().signals.recording.contains_key("Bob"));
    Ok(())
}

#[test]
fn only_the_host_and_moderators_set_or_clear_retake_notes() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let mut scene = scene();
    let take = |id: &str| Take { asset: Some(format!("recordings/{id}.wav")), id: Some(id.into()), recorded_by: Some("Bob".into()), ..Take::default() };
    scene.lines[0].take = take("second");
    scene.lines[0].take_history = vec![take("first")];
    let host = Host::start(0, "Alice".into(), scene, Store::new(directory.path().join("host"))?)?;
    let invite = host.invite("127.0.0.1");
    let bob = Guest::join(&invite, &host.code, "Bob")?;
    let carol = Guest::join(&invite, &host.code, "Carol")?;
    bob.edit(Edit::ClaimRole { role: "Hero".into(), release: false })?;
    let current = || host.snapshot().scene.lines[0].clone();
    let note = |line: &Line, needs: bool, comment: Option<&str>| Edit::UpdateLine {
        expected: line.clone(),
        line: Line { needs_retake: needs, retake_comment: comment.map(str::to_owned), ..line.clone() },
    };
    // The owner who recorded the take cannot ask for a retake of it, even with another change.
    assert!(refusal(bob.edit(note(&current(), true, Some("Mine")))).contains("host or a moderator"));
    let line = current();
    let mixed = Edit::UpdateLine { expected: line.clone(), line: Line { caption: "Louder now".into(), needs_retake: true, ..line } };
    assert!(bob.edit(mixed).is_err());
    assert!(!current().needs_retake && current().caption == "Line 1");
    // A moderator asks; neither the owner nor another guest can change or clear the note.
    host.apply(Edit::SetModerator { participant: "Carol".into(), enabled: true })?;
    carol.edit(note(&current(), true, Some("Louder")))?;
    assert_eq!(current().retake_comment.as_deref(), Some("Louder"));
    assert!(bob.edit(note(&current(), false, None)).is_err());
    assert!(bob.edit(note(&current(), true, Some("It was fine"))).is_err());
    assert_eq!((current().needs_retake, current().retake_comment.as_deref()), (true, Some("Louder")));
    // The owner still edits the line's text, and the note stays.
    let line = current();
    bob.edit(Edit::UpdateLine { expected: line.clone(), line: Line { caption: "Hello there".into(), ..line } })?;
    assert_eq!((current().caption.as_str(), current().needs_retake), ("Hello there", true));
    // Bringing back an earlier take answers the note, as in the original's take history.
    let line = current();
    let mut restored = line.clone();
    restored.take_history[0].id = line.take.id.clone();
    restored.take_history[0].asset = line.take.asset.clone();
    restored.take = line.take_history[0].clone();
    restored.needs_retake = true;
    bob.edit(Edit::UpdateLine { expected: line, line: restored })?;
    assert_eq!((current().take.id.as_deref(), current().needs_retake, current().retake_comment.clone()), (Some("first"), false, None));
    // The host clears a note as well as setting it.
    host.apply(note(&current(), true, None))?;
    host.apply(note(&current(), false, None))?;
    assert!(!current().needs_retake);
    Ok(())
}

#[test]
fn moderators_purge_the_trash_in_edit_mode_and_are_told_why_not_in_dub_mode() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let host = Host::start(0, "Alice".into(), scene(), Store::new(directory.path().join("host"))?)?;
    let invite = host.invite("127.0.0.1");
    let carol = Guest::join(&invite, &host.code, "Carol")?;
    let bob = Guest::join(&invite, &host.code, "Bob")?;
    host.apply(Edit::SetModerator { participant: "Carol".into(), enabled: true })?;
    host.apply(Edit::SetEditMode(true))?;
    host.apply(Edit::Scene(SceneOp::DeleteLines(vec![1, 2, 3])))?;
    host.apply(Edit::SetEditMode(false))?;
    let purge = |id: u64| Edit::Scene(SceneOp::PurgeLines(vec![id]));
    // In Dub mode the moderator is told to switch modes; a guest who could not purge in
    // either mode is told that it is for the host and moderators.
    assert!(refusal(carol.edit(purge(1))).contains("Switch to Edit mode first"));
    assert!(refusal(bob.edit(purge(1))).contains("Only the host or a moderator"));
    host.apply(Edit::SetEditMode(true))?;
    assert!(refusal(bob.edit(purge(1))).contains("Only the host or a moderator"));
    carol.edit(purge(1))?;
    // The host purges in either mode.
    host.apply(Edit::SetEditMode(false))?;
    host.apply(purge(2))?;
    let trash: Vec<u64> = host.snapshot().trash.iter().map(|line| line.id).collect();
    assert_eq!(trash, [3]);
    // Other structural changes still point to Edit mode in Dub mode.
    assert!(refusal(bob.edit(Edit::Scene(SceneOp::DeleteLines(vec![9])))).contains("Switch to Edit mode first"));
    Ok(())
}
