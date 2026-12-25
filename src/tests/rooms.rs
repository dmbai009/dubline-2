//! Scenario tests: rooms on slow networks, with unusual recordings and with invitations that
//! were not copied whole. Hosts and guests run in this process over loopback.
use crate::archive::{MANIFEST_LIMIT, Store};
use crate::model::{Clip, FreeTrack, Line, Scene, SceneKind, Take};
use crate::room::{Edit, Error, Guest, Host, Link, LinkEvent, Saver, Timing};
use anyhow::{Context, Result, bail, ensure};
use std::io::{Read, Seek, SeekFrom, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::path::Path;
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

/// A scene with one role of two lines, claimed by Bob.
fn scene() -> Scene {
    let mut scene = Scene::new("Studio".into());
    scene.roles.push("Hero".into());
    scene.role_claims.insert("Hero".into(), "Bob".into());
    for id in 1..=2 {
        scene.lines.push(Line { id, character: "Hero".into(), caption: format!("Line {id}"), start: id as f64, end: id as f64 + 0.5, ..Line::default() });
    }
    scene
}

/// A Free scene with one track, held by Bob.
fn free_scene() -> Scene {
    let mut scene = Scene::with_kind("Free".into(), SceneKind::Free);
    let mut track = FreeTrack::new("a".into(), "A".into());
    track.claimed_by = Some("Bob".into());
    scene.tracks.push(track);
    scene
}

fn room(folder: &Path, scene: Scene) -> Result<(Host, Guest, Store)> {
    let host = Host::start(0, "Alice".into(), scene, Store::new(folder.join("host"))?)?;
    let guest = Guest::join(&host.invite("127.0.0.1"), &host.code, "Bob")?;
    guest.poll(0)?;
    Ok((host, guest, Store::new(folder.join("guest"))?))
}

/// A silent mono 16-bit recording in `store`.
fn silence(store: &Store, rate: u32, seconds: f64) -> Result<String> {
    let samples = (f64::from(rate) * seconds) as u32;
    let (name, mut temp) = store.allocate("wav", true)?;
    let spec = hound::WavSpec { channels: 1, sample_rate: rate, bits_per_sample: 16, sample_format: hound::SampleFormat::Int };
    hound::WavWriter::new(temp.as_file_mut(), spec)?.finalize()?;
    declare(temp.as_file_mut(), samples * 2)?;
    temp.as_file().set_len(44 + u64::from(samples) * 2)?;
    store.commit(&name, temp)?;
    Ok(name)
}

/// Writes `bytes` as the length of the sound into the header of such a file.
fn declare(file: &mut std::fs::File, bytes: u32) -> Result<()> {
    file.seek(SeekFrom::Start(4))?;
    file.write_all(&(bytes + 36).to_le_bytes())?;
    file.seek(SeekFrom::Start(40))?;
    file.write_all(&bytes.to_le_bytes())?;
    Ok(())
}

fn take(asset: String) -> Take {
    Take { asset: Some(asset), upload_id: Some(uuid::Uuid::new_v4().to_string()), ..Take::default() }
}

fn clip(asset: String, seconds: f64) -> Clip {
    crate::free::recorded_clip("a", asset, seconds, 0.0, "Bob", Some(uuid::Uuid::new_v4().to_string()), None)
}

/// Forwards connections to `target`; what comes back passes at `rate` bytes per second.
fn slow_link(target: u16, rate: usize) -> Result<u16> {
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let port = listener.local_addr()?.port();
    std::thread::spawn(move || {
        for client in listener.incoming().flatten() {
            let Ok(server) = TcpStream::connect(("127.0.0.1", target)) else { continue };
            let (Ok(mut up_from), Ok(mut up_to)) = (client.try_clone(), server.try_clone()) else { continue };
            std::thread::spawn(move || {
                let _ = std::io::copy(&mut up_from, &mut up_to);
                let _ = up_to.shutdown(Shutdown::Both);
            });
            let (mut from, mut to) = (server, client);
            std::thread::spawn(move || {
                let mut buffer = vec![0u8; 8 * 1024];
                while let Ok(count) = from.read(&mut buffer) {
                    if count == 0 || to.write_all(&buffer[..count]).is_err() {
                        break;
                    }
                    std::thread::sleep(Duration::from_secs_f64(count as f64 / rate as f64));
                }
                let _ = to.shutdown(Shutdown::Both);
            });
        }
    });
    Ok(port)
}

fn follow(guest: &Guest, timing: Timing) -> (Link, mpsc::Receiver<LinkEvent>) {
    let (sender, events) = mpsc::channel();
    let sender = Mutex::new(sender);
    let link = Link::start(guest, timing, move |event| {
        let _ = sender.lock().unwrap().send(event);
    });
    (link, events)
}

#[test]
fn a_large_scene_reaches_a_guest_on_a_slow_connection() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let mut large = scene();
    for id in 3..=600 {
        large.lines.push(Line { id, character: "Hero".into(), caption: "x".repeat(1_000), start: id as f64, end: id as f64 + 0.5, ..Line::default() });
    }
    let host = Host::start(0, "Alice".into(), large, Store::new(directory.path().join("host"))?)?;
    // About 900 KB at 300 KB a second: something arrives several times a second, while the
    // whole takes three times as long as the guest waits for a silent host.
    let port = slow_link(host.port, 300_000)?;
    let guest = Guest::join(&format!("127.0.0.1:{port}#{}", host.public_key), &host.code, "Bob")?;
    let (_link, events) = follow(&guest, Timing { heartbeat: Duration::from_millis(200), silence: Duration::from_secs(1) });
    let deadline = Instant::now() + Duration::from_secs(12);
    loop {
        match events.recv_timeout(deadline.saturating_duration_since(Instant::now())).context("Nothing arrived")? {
            LinkEvent::Snapshot(snapshot) => {
                assert_eq!(snapshot.scene.lines.len(), 600);
                return Ok(());
            }
            LinkEvent::Lost(reason) => bail!("The connection was given up while the scene was arriving: {reason}"),
            _ => {}
        }
    }
}

#[test]
fn oversized_take_details_do_not_keep_others_out_of_the_room() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let (host, bob, local) = room(directory.path(), scene())?;
    let asset = silence(&local, 48_000, 0.1)?;
    for line in 1..=2 {
        let padded = Take { upload_id: Some("x".repeat(5 * 1024 * 1024)), ..take(asset.clone()) };
        // Refusing it is as good as cutting it.
        let _ = bob.upload(&local, line, None, padded);
    }
    let carol = Guest::join(&host.invite("127.0.0.1"), &host.code, "Carol")?;
    let snapshot = carol.poll(0).context("Carol cannot see the room")?.context("snapshot")?;
    assert!(serde_json::to_vec(&snapshot.scene)?.len() as u64 <= MANIFEST_LIMIT);
    Ok(())
}

/// A recording of a tenth of a second whose header promises hours.
fn overstated(store: &Store) -> Result<String> {
    let name = silence(store, 48_000, 0.1)?;
    declare(&mut std::fs::File::options().write(true).open(store.path(&name)?)?, 4_000_000_000)?;
    Ok(name)
}

#[test]
fn a_take_never_claims_more_sound_than_its_file_holds() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let (host, bob, local) = room(directory.path(), scene())?;
    let result = bob.upload(&local, 1, None, take(overstated(&local)?));
    let stored = host.snapshot().scene.lines[0].take.clone();
    match result {
        // Refused as malformed, or kept with the length it really has.
        Err(error) => {
            assert_eq!(Error::find(&error), Some(&Error::InvalidTake), "{error:#}");
            assert!(stored.asset.is_none());
        }
        Ok(()) => assert_eq!(stored.duration, Some(0.1), "The file holds a tenth of a second"),
    }
    Ok(())
}

#[test]
fn recordings_of_every_usual_rate_keep_their_length() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let (host, bob, local) = room(directory.path(), scene())?;
    let mut previous = None;
    for rate in [8_000, 44_100, 48_000, 96_000, 192_000] {
        bob.upload(&local, 1, previous, take(silence(&local, rate, 0.5)?)).with_context(|| format!("{rate} Hz"))?;
        let stored = host.snapshot().scene.lines[0].take.clone();
        assert_eq!(stored.duration, Some(0.5), "{rate} Hz");
        previous = stored.id;
    }
    // Without a single sample, or at rates no microphone has.
    for (rate, seconds) in [(48_000, 0.0), (7_999, 0.5), (192_001, 0.5)] {
        let error = bob.upload(&local, 2, None, take(silence(&local, rate, seconds)?)).unwrap_err();
        assert_eq!(Error::find(&error), Some(&Error::InvalidTake), "{rate} Hz, {seconds} s");
    }
    assert!(host.snapshot().scene.lines[1].take.asset.is_none());
    Ok(())
}

#[test]
fn a_take_of_the_longest_length_fits_at_96_khz() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let (host, bob, local) = room(directory.path(), scene())?;
    // Takes stop by themselves after 215 seconds, whatever the microphone's rate.
    bob.upload(&local, 1, None, take(silence(&local, 96_000, 215.0)?))?;
    assert_eq!(host.snapshot().scene.lines[0].take.duration, Some(215.0));
    Ok(())
}

#[test]
fn a_free_recording_of_the_longest_length_fits_at_96_khz() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let (host, bob, local) = room(directory.path(), free_scene())?;
    let seconds = crate::free::MAX_RECORDING;
    bob.upload_clip(&local, clip(silence(&local, 96_000, seconds)?, seconds))?;
    assert_eq!(host.snapshot().scene.clips[0].duration, seconds);
    Ok(())
}

/// A scene that follows every rule and yet does not fit a room message.
fn enormous() -> Scene {
    let mut scene = Scene::new("Enormous".into());
    let role = "ї".repeat(500);
    scene.roles.push(role.clone());
    for id in 1..=2_000 {
        scene.lines.push(Line { id, character: role.clone(), caption: "ї".repeat(2_000), start: id as f64, end: id as f64 + 0.5, ..Line::default() });
    }
    scene
}

#[test]
fn a_newcomer_to_a_room_that_is_too_large_is_told_why() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let host = Host::start(0, "Alice".into(), enormous(), Store::new(directory.path().join("host"))?)?;
    let guest = Guest::join(&host.invite("127.0.0.1"), &host.code, "Bob")?;
    let error = guest.poll(0).err().context("The scene fits")?;
    assert!(error.to_string().contains("too large"), "{error:#}");
    // The room goes on, and works again once it fits.
    host.replace(scene(), vec![])?;
    assert_eq!(guest.poll(0)?.context("snapshot")?.scene.lines.len(), 2);
    Ok(())
}

#[test]
fn a_connected_guest_is_told_when_the_next_scene_is_too_large() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let (host, guest, _) = room(directory.path(), scene())?;
    let (_link, events) = follow(&guest, Timing { heartbeat: Duration::from_millis(200), silence: Duration::from_secs(3) });
    let next = |deadline: Instant| events.recv_timeout(deadline.saturating_duration_since(Instant::now())).context("Nothing arrived");
    let deadline = Instant::now() + Duration::from_secs(5);
    while !matches!(next(deadline)?, LinkEvent::Snapshot(_)) {}
    if let Err(error) = host.replace(enormous(), vec![]) {
        // Refusing to open it tells the host and leaves the guests where they are.
        assert!(format!("{error:#}").contains("large"), "{error:#}");
        assert_eq!(host.snapshot().scene.lines.len(), 2);
        return Ok(());
    }
    let deadline = Instant::now() + Duration::from_secs(6);
    let mut heard = Vec::new();
    while let Ok(event) = next(deadline) {
        match event {
            LinkEvent::Snapshot(snapshot) if snapshot.scene.lines.len() == 2_000 => return Ok(()),
            LinkEvent::Lost(reason) if reason.contains("large") => return Ok(()),
            LinkEvent::Ended(reason) if reason.to_string().contains("large") => return Ok(()),
            LinkEvent::Lost(reason) => heard.push(reason),
            _ => {}
        }
    }
    bail!("The guest got neither the scene nor the reason, only: {heard:?}")
}

#[test]
fn a_room_serves_and_stores_files_in_its_new_folder_after_a_move() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let (host, bob, local) = room(directory.path(), scene())?;
    let old = Store::new(directory.path().join("host"))?;
    bob.upload(&local, 1, None, take(silence(&local, 48_000, 0.1)?))?;
    // The folder moves with everything in it.
    let moved = directory.path().join("moved");
    // The host answers just before it closes the recording it stored.
    let deadline = Instant::now() + Duration::from_secs(5);
    while let Err(error) = std::fs::rename(old.root(), &moved) {
        ensure!(Instant::now() < deadline, "The folder stays in use: {error}");
        std::thread::sleep(Duration::from_millis(10));
    }
    let new = Store::new(moved)?;
    host.set_store(new.clone());
    let snapshot = bob.poll(0)?.context("snapshot")?;
    let first = snapshot.scene.lines[0].take.asset.clone().context("take")?;
    let elsewhere = Store::new(directory.path().join("elsewhere"))?;
    bob.sync(&elsewhere, &snapshot.scene)?;
    assert_eq!(std::fs::read(elsewhere.path(&first)?)?, std::fs::read(new.path(&first)?)?);
    bob.upload(&local, 2, None, take(silence(&local, 48_000, 0.1)?))?;
    let second = host.snapshot().scene.lines[1].take.asset.clone().context("take")?;
    assert!(new.path(&second)?.is_file());
    assert!(!old.path(&second)?.exists() && !old.path(&first)?.exists());
    Ok(())
}

/// A saver that notes the title of each scene it is given and can refuse.
fn saver(log: &Arc<Mutex<Vec<String>>>, name: &'static str, works: bool) -> Saver {
    let log = log.clone();
    Arc::new(move |scene: &Scene, _: &[Line]| {
        ensure!(works, "{name}: the disk is full");
        log.lock().unwrap().push(format!("{name}: {}", scene.title));
        Ok(())
    })
}

#[test]
fn a_scene_that_cannot_be_saved_does_not_change_the_open_one() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let store = Store::new(directory.path().join("host"))?;
    let titled = |title: &str| Scene { title: title.into(), ..scene() };
    let log: Arc<Mutex<Vec<String>>> = Arc::default();
    let start = |saver: Saver| Host::start_document(0, "Alice".into(), titled("First"), vec![], store.clone(), None, Some(("first".into(), saver)));
    // Neither the open scene nor the next one may be lost to a full disk.
    for (outgoing, incoming) in [(false, true), (true, false)] {
        log.lock().unwrap().clear();
        let host = start(saver(&log, "first", outgoing))?;
        let before = host.snapshot();
        let error = host.replace_document(titled("Second"), vec![], "second".into(), saver(&log, "second", incoming)).unwrap_err();
        assert!(error.to_string().contains("disk is full"), "{error:#}");
        assert_eq!(host.snapshot(), before);
        assert_eq!(*log.lock().unwrap(), if outgoing { vec!["first: First"] } else { vec![] });
        // Takes still go to the scene that is open.
        let bob = Guest::join(&host.invite("127.0.0.1"), &host.code, "Bob")?;
        bob.poll(0)?;
        let local = Store::new(directory.path().join("guest"))?;
        let sent = bob.upload(&local, 1, None, take(silence(&local, 48_000, 0.1)?));
        assert_eq!(sent.is_ok(), outgoing, "Saved by the first scene's own saver");
        assert_eq!(host.snapshot().active_session.as_deref(), Some("first"));
    }
    log.lock().unwrap().clear();
    let host = start(saver(&log, "first", true))?;
    let before = host.snapshot();
    assert!(host.replace_document(titled("Copy"), vec![], "first".into(), saver(&log, "copy", true)).is_err(), "Already open");
    assert_eq!(host.snapshot(), before);
    assert!(log.lock().unwrap().is_empty(), "Nothing was written over the open scene");
    // A switch that works saves both and tells what was closed.
    let (revision, closed) = host.replace_document(titled("Second"), vec![], "second".into(), saver(&log, "second", true))?;
    assert_eq!(*log.lock().unwrap(), ["first: First", "second: Second"]);
    let after = host.snapshot();
    assert_eq!((after.revision, after.scene.title.as_str(), after.active_session.as_deref()), (revision, "Second", Some("second")));
    assert_eq!(closed.map(|entry| (entry.id, entry.title)), Some(("first".into(), "First".into())));
    Ok(())
}

#[test]
fn incomplete_invitations_are_refused_and_spaces_around_them_are_not() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let host = Host::start(0, "Alice".into(), scene(), Store::new(directory.path().join("host"))?)?;
    let (port, key) = (host.port, host.public_key.clone());
    let refused = |invite: &str| match Guest::join(invite, &host.code, "Bob") {
        Ok(_) => panic!("{invite:?} was accepted"),
        Err(error) => format!("{error:#}"),
    };
    // The window explains exactly these reasons to the person.
    for invite in ["", "   ", &format!("127.0.0.1:{port}")] {
        assert!(refused(invite).contains("Enter the invitation"), "{invite:?}");
    }
    for key in ["", &key[..62], &format!("{key}00")] {
        assert!(refused(&format!("127.0.0.1:{port}#{key}")).contains("Invalid host public key"), "{key:?}");
    }
    assert!(refused(&format!("127.0.0.1:{port}#{}", &key[1..])).contains("Odd number of digits"));
    assert!(refused(&format!("127.0.0.1:{port}#{}zz", &key[2..])).contains("Invalid character"));
    assert!(refused(&format!("relay://127.0.0.1:{port}#{key}")).contains("Invalid relay invitation"));
    for id in ["", "room", "0f6a2e43-7b3e-4a4b-8f20"] {
        assert!(refused(&format!("relay://127.0.0.1:{port}/{id}#{key}")).contains("Invalid relay room"), "{id:?}");
    }
    // Neither a port nor an address.
    for address in ["127.0.0.1", "127.0.0.1:70000", ":", ""] {
        refused(&format!("{address}#{key}"));
    }
    assert_eq!(host.snapshot().participants, ["Alice"]);
    let guest = Guest::join(&format!(" \t{}\r\n", host.invite("127.0.0.1")), &host.code, "Bob")?;
    guest.edit(Edit::Chat("made it".into()))?;
    assert_eq!(host.snapshot().participants, ["Alice", "Bob"]);
    Ok(())
}
