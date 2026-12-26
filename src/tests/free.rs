//! Scenario tests: Free Mode. Recording, editing, undo and mixing on tracks, alone and in
//! rooms whose hosts and guests run in this process over loopback.
use crate::archive::Store;
use crate::audio::{MixCache, Mixer, RATE};
use crate::free::{self, ClipMove, FreeOp, FreeRecording};
use crate::model::{Clip, Effect, EffectKind, FreeTrack, Scene, SceneKind};
use crate::recovery::{PendingTake, PendingTakes};
use crate::room::{Edit, Error, Guest, Host, Link, LinkEvent, Presence, Snapshot, State, Timing, delta};
use anyhow::{Context, Result, ensure};
use std::collections::BTreeMap;
use std::net::{Shutdown, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const FAST: Timing = Timing { heartbeat: Duration::from_millis(200), silence: Duration::from_secs(2) };

/// A Free scene with three free tracks: A, B and C.
fn scene() -> Scene {
    let mut scene = Scene::with_kind("Free".into(), SceneKind::Free);
    scene.tracks = ["a", "b", "c"].map(|id| FreeTrack::new(id.into(), id.to_uppercase())).to_vec();
    scene
}

/// A mono 16-bit recording at 48 kHz in `store`, `seconds` long, made by `sample(frame)`.
fn recording(store: &Store, seconds: f64, sample: impl Fn(usize) -> f32) -> Result<String> {
    let (name, mut temp) = store.allocate("wav", true)?;
    {
        let spec = hound::WavSpec { channels: 1, sample_rate: RATE, bits_per_sample: 16, sample_format: hound::SampleFormat::Int };
        let mut writer = hound::WavWriter::new(temp.as_file_mut(), spec)?;
        for frame in 0..(seconds * f64::from(RATE)).round() as usize {
            writer.write_sample((sample(frame).clamp(-1.0, 1.0) * 32768.0).round().clamp(-32768.0, 32767.0) as i16)?;
        }
        writer.finalize()?;
    }
    store.commit(&name, temp)?;
    Ok(name)
}

/// A steady recording at half scale.
fn steady(store: &Store, seconds: f64) -> Result<String> {
    recording(store, seconds, |_| 0.5)
}

/// A clip of `by` playing all of `asset` (`seconds` long) on `track` from `start`.
fn clip(asset: &str, track: &str, by: &str, start: f64, seconds: f64) -> Clip {
    free::recorded_clip(track, asset.into(), seconds, start, by, Some(uuid::Uuid::new_v4().to_string()), None)
}

fn edit(op: FreeOp) -> Edit {
    Edit::Free(op)
}

fn reason<T>(result: Result<T>) -> Option<Error> {
    Error::find(&result.err().expect("refused")).cloned()
}

fn render(mixer: &mut Mixer, seconds: f64) -> Result<Vec<[f32; 2]>> {
    let mut out = vec![[0.0; 2]; (seconds * f64::from(RATE)) as usize];
    mixer.render(0, &mut out)?;
    Ok(out)
}

#[test]
fn every_free_edit_undoes_and_redoes() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let store = Store::new(directory.path().join("store"))?;
    let (first, second) = (steady(&store, 3.0)?, steady(&store, 2.0)?);
    let original = scene();
    let mut state = State::new("Ann".into(), original.clone(), Vec::new());
    let edits = vec![
        FreeOp::AddTrack { id: "d".into(), name: "Drums".into(), claim: true },
        FreeOp::RenameTrack { track: "d".into(), name: "Voices".into() },
        FreeOp::MoveTrack { track: "d".into(), index: 0 },
        FreeOp::ClaimTrack { track: "a".into(), release: false },
        FreeOp::TrackVoice { track: "a".into(), voice: crate::model::Chain { pitch: 3.0, ..Default::default() } },
        FreeOp::TrackMix { track: "b".into(), volume: 0.5, pan: -0.5, muted: false, solo: true },
        FreeOp::InstallClip(Box::new(Clip { id: "x".into(), ..clip(&first, "a", "Ann", 1.0, 3.0) })),
        FreeOp::InstallClip(Box::new(Clip { id: "y".into(), ..clip(&second, "b", "Ann", 0.0, 2.0) })),
        FreeOp::SplitClip { clip: "x".into(), at: 2.0, id: "x2".into() },
        FreeOp::TrimClip { clip: "x2".into(), start: 2.5, end: 4.0 },
        FreeOp::MoveClips(vec![ClipMove { clip: "y".into(), track: "a".into(), start: 6.0 }]),
        FreeOp::PasteClips(vec![Clip { id: "copy".into(), track: "d".into(), start: 0.0, upload_id: None, ..clip(&first, "a", "Ann", 0.0, 3.0) }]),
        FreeOp::ClipGain { clips: vec!["copy".into(), "y".into()], gain: 2.0 },
        FreeOp::ClipFades { clip: "copy".into(), fade_in: 0.5, fade_out: 1.0 },
        FreeOp::RippleDelete(vec!["x2".into()]),
        FreeOp::DeleteClips(vec!["copy".into()]),
        FreeOp::DeleteTrack { track: "c".into() },
        FreeOp::RestoreTrack { track: "c".into() },
        FreeOp::DeleteTrack { track: "c".into() },
        FreeOp::PurgeTrack { track: "c".into() },
    ];
    let mut states = vec![state.scene().clone()];
    for op in edits {
        let name = format!("{op:?}");
        state.edit("Ann", edit(op), true).with_context(|| name.clone())?;
        ensure!(state.scene() != states.last().context("state")?, "{name} changed nothing");
        states.push(state.scene().clone());
    }
    // The ripple pulled the later clip on the track left by the deleted piece (1.5 s).
    assert_eq!(free::clip(state.scene(), "y").map(|clip| clip.start), Some(4.5));
    assert!(state.undo_assets().contains(&first) && state.undo_assets().contains(&second));
    for expected in states.iter().rev().skip(1) {
        state.edit("Ann", Edit::UndoCaptionEdit, true)?;
        assert_eq!(state.scene(), expected);
    }
    assert_eq!(state.scene(), &original);
    for expected in states.iter().skip(1) {
        state.edit("Ann", Edit::Redo, true)?;
        assert_eq!(state.scene(), expected);
    }
    Ok(())
}

#[test]
fn undo_and_redo_wait_for_free_recordings() -> Result<()> {
    let mut start = scene();
    start.tracks[0].claimed_by = Some("Bob".into());
    let take = clip("recordings/host.wav", "b", "Host", 1.0, 3.0);
    let id = take.id.clone();
    start.clips.push(take);
    let mut state = State::new("Host".into(), start, vec![]);
    let recording = || edit(FreeOp::Recording(Some(FreeRecording { track: "a".into(), start: 1.0 })));
    let movement = ClipMove { clip: id.clone(), track: "a".into(), start: 1.0 };
    state.edit("Host", edit(FreeOp::MoveClips(vec![movement])), true)?;
    state.edit("Host", Edit::UndoCaptionEdit, true)?;
    state.edit("Bob", recording(), false)?;
    assert_eq!(reason(state.edit("Host", Edit::Redo, true)), Some(Error::Locked { by: "Bob".into() }));
    assert!(state.can_redo("Host") && state.scene().clips[0].track == "b");
    state.edit("Bob", edit(FreeOp::Recording(None)), false)?;
    state.edit("Host", Edit::Redo, true)?;
    state.edit("Host", edit(FreeOp::DeleteClips(vec![id])), true)?;
    state.edit("Bob", recording(), false)?;
    assert_eq!(reason(state.edit("Host", Edit::UndoCaptionEdit, true)), Some(Error::Locked { by: "Bob".into() }));
    Ok(())
}

#[test]
fn undo_leaves_other_peoples_newer_clip_edits_alone() -> Result<()> {
    let mut start = scene();
    start.tracks[0].claimed_by = Some("Ann".into());
    start.tracks[1].claimed_by = Some("Bob".into());
    start.clips = vec![
        Clip { id: "ann".into(), ..clip("recordings/ann.wav", "a", "Ann", 0.0, 4.0) },
        Clip { id: "bob".into(), ..clip("recordings/bob.wav", "b", "Bob", 0.0, 4.0) },
    ];
    let mut state = State::new("Hal".into(), start, Vec::new());
    state.edit("Ann", edit(FreeOp::SplitClip { clip: "ann".into(), at: 2.0, id: "ann2".into() }), false)?;
    state.edit("Bob", edit(FreeOp::MoveClips(vec![ClipMove { clip: "bob".into(), track: "b".into(), start: 1.0 }])), false)?;
    // Nobody changes someone else's clip without moderating.
    assert_eq!(reason(state.edit("Bob", edit(FreeOp::DeleteClips(vec!["ann".into()])), false)), Some(Error::NotYours));
    // Ann's undo joins her clip again and keeps Bob's move.
    state.edit("Ann", Edit::UndoCaptionEdit, false)?;
    assert!(free::clip(state.scene(), "ann2").is_none());
    assert_eq!(free::clip(state.scene(), "ann").map(|clip| clip.length()), Some(4.0));
    assert_eq!(free::clip(state.scene(), "bob").map(|clip| clip.start), Some(1.0));
    state.edit("Ann", Edit::Redo, false)?;
    // The host trims the second piece: Ann's split can no longer be undone, and stays.
    state.edit("Hal", edit(FreeOp::TrimClip { clip: "ann2".into(), start: 2.0, end: 3.0 }), true)?;
    assert_eq!(reason(state.edit("Ann", Edit::UndoCaptionEdit, false)), Some(Error::Conflict));
    assert!(state.can_undo("Ann") && free::clip(state.scene(), "ann2").is_some());
    // Bob still undoes his own move.
    state.edit("Bob", Edit::UndoCaptionEdit, false)?;
    assert_eq!(free::clip(state.scene(), "bob").map(|clip| clip.start), Some(0.0));
    Ok(())
}

#[test]
fn tracks_are_held_by_one_participant_who_records_on_one_track_at_a_time() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let host = Host::start(0, "Hal".into(), scene(), Store::new(directory.path().join("host"))?)?;
    let invite = host.invite("127.0.0.1");
    let ann = Guest::join(&invite, &host.code, "Ann")?;
    let bob = Guest::join(&invite, &host.code, "Bob")?;
    ann.edit(edit(FreeOp::ClaimTrack { track: "a".into(), release: false }))?;
    assert_eq!(reason(bob.edit(edit(FreeOp::ClaimTrack { track: "a".into(), release: false }))), Some(Error::TrackClaimed { by: "Ann".into() }));
    // The host does not take a held track either: it is released first.
    assert_eq!(reason(host.apply(edit(FreeOp::ClaimTrack { track: "a".into(), release: false }))), Some(Error::TrackClaimed { by: "Ann".into() }));
    // Ann records on A. Starting on B as well is refused; Bob's start on a free track claims it.
    ann.edit(edit(FreeOp::Recording(Some(FreeRecording { track: "a".into(), start: 1.0 }))))?;
    assert_eq!(reason(ann.edit(edit(FreeOp::Recording(Some(FreeRecording { track: "b".into(), start: 1.0 }))))), Some(Error::AlreadyRecording));
    assert_eq!(reason(bob.edit(edit(FreeOp::Recording(Some(FreeRecording { track: "a".into(), start: 9.0 }))))), Some(Error::Locked { by: "Ann".into() }));
    bob.edit(edit(FreeOp::Recording(Some(FreeRecording { track: "b".into(), start: 0.0 }))))?;
    let room = host.snapshot();
    assert_eq!(free::track(&room.scene, "b").and_then(|track| track.claimed_by.clone()).as_deref(), Some("Bob"));
    assert_eq!(room.signals.free_recording.get("Ann").map(|mark| mark.track.as_str()), Some("a"));
    // Nobody releases, trashes or puts clips on a track while someone records on it.
    assert!(matches!(reason(host.apply(edit(FreeOp::ClaimTrack { track: "a".into(), release: true }))), Some(Error::Locked { .. })));
    assert!(matches!(reason(host.apply(edit(FreeOp::DeleteTrack { track: "a".into() }))), Some(Error::Locked { .. })));
    // Line recording marks are refused in Free scenes; Dub edits of takes as well.
    assert!(ann.edit(Edit::Recording(Some(1))).is_err());
    ann.edit(edit(FreeOp::Recording(None)))?;
    host.apply(edit(FreeOp::ClaimTrack { track: "a".into(), release: true }))?;
    assert!(host.snapshot().signals.free_recording.get("Ann").is_none());
    // A participant who leaves stops recording; their claims stay until released.
    bob.leave()?;
    let room = host.snapshot();
    assert!(room.signals.free_recording.is_empty());
    assert_eq!(free::track(&room.scene, "b").and_then(|track| track.claimed_by.clone()).as_deref(), Some("Bob"));
    Ok(())
}

#[test]
fn clip_edit_leases_keep_two_people_off_one_clip() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let mut start = scene();
    start.tracks[0].claimed_by = Some("Ann".into());
    start.clips = vec![Clip { id: "ann".into(), ..clip("recordings/ann.wav", "a", "Ann", 0.0, 4.0) }];
    let host = Host::start(0, "Hal".into(), start, Store::new(directory.path().join("host"))?)?;
    let ann = Guest::join(&host.invite("127.0.0.1"), &host.code, "Ann")?;
    let revision = host.snapshot().revision;
    // Ann drags her clip: the host's change of it waits until she lets go.
    let dragging = Presence { clips: vec!["ann".into()], ..Presence::default() };
    ann.poll_presence(revision, None, None, Some(dragging))?;
    let gain = || edit(FreeOp::ClipGain { clips: vec!["ann".into()], gain: 0.5 });
    assert_eq!(reason(host.apply(gain())), Some(Error::Locked { by: "Ann".into() }));
    ann.edit(edit(FreeOp::ClipFades { clip: "ann".into(), fade_in: 0.1, fade_out: 0.1 }))?;
    ann.poll_presence(revision, None, None, Some(Presence::default()))?;
    host.apply(gain())?;
    Ok(())
}

/// Follows a guest's live session and keeps its latest room.
struct Follower {
    _link: Link,
    latest: Arc<Mutex<Option<Snapshot>>>,
}

fn follow(guest: &Guest) -> Follower {
    let latest: Arc<Mutex<Option<Snapshot>>> = Arc::default();
    let shown = latest.clone();
    let link = Link::start(guest, FAST, move |event| {
        if let LinkEvent::Snapshot(snapshot) = event {
            *shown.lock().unwrap() = Some(snapshot);
        }
    });
    Follower { _link: link, latest }
}

fn settled(mut snapshot: Snapshot) -> Snapshot {
    snapshot.signals.peers.clear();
    snapshot.scene.media.original_video = None;
    snapshot
}

impl Follower {
    fn caught_up(&self, host: &Host) -> bool {
        self.latest.lock().unwrap().clone().is_some_and(|snapshot| settled(snapshot) == settled(host.snapshot()))
    }
}

fn eventually(what: &str, mut done: impl FnMut() -> bool) -> Result<()> {
    let deadline = Instant::now() + Duration::from_secs(15);
    while !done() {
        ensure!(Instant::now() < deadline, "Timed out waiting: {what}");
        std::thread::sleep(Duration::from_millis(10));
    }
    Ok(())
}

#[test]
fn guests_recording_on_their_own_tracks_at_once_converge_everywhere() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let host = Host::start(0, "Hal".into(), scene(), Store::new(directory.path().join("host"))?)?;
    let saves = Arc::new(AtomicUsize::new(0));
    let counter = saves.clone();
    host.set_saver(Some(Arc::new(move |scene: &Scene, _: &[crate::model::Line]| {
        scene.validate()?;
        counter.fetch_add(1, Ordering::Relaxed);
        Ok(())
    })));
    let invite = host.invite("127.0.0.1");
    let seats = [("Ann", "a"), ("Bob", "b"), ("Cid", "c")];
    let guests = seats.iter().map(|(name, _)| Guest::join(&invite, &host.code, name)).collect::<Result<Vec<_>>>()?;
    let followers: Vec<Follower> = guests.iter().map(follow).collect();
    let stores = (0..3).map(|seat| Store::new(directory.path().join(format!("guest{seat}")))).collect::<Result<Vec<_>>>()?;
    std::thread::scope(|scope| {
        let workers: Vec<_> = guests
            .iter()
            .zip(&stores)
            .zip(seats)
            .map(|((guest, store), (name, track))| {
                scope.spawn(move || -> Result<()> {
                    for take in 0..4 {
                        let start = take as f64 * 2.0;
                        guest.edit(edit(FreeOp::Recording(Some(FreeRecording { track: track.into(), start }))))?;
                        let asset = recording(store, 1.5, |frame| ((frame % 96) as f32 / 96.0 - 0.5) * 0.4)?;
                        guest.edit(edit(FreeOp::Recording(None)))?;
                        let clip = clip(&asset, track, name, start, 1.5);
                        guest.upload_clip(store, clip.clone())?;
                        // An answer lost on the way: the retry installs nothing twice.
                        guest.upload_clip(store, clip)?;
                    }
                    Ok(())
                })
            })
            .collect();
        workers.into_iter().try_for_each(|worker| worker.join().expect("guest thread"))
    })?;
    let room = host.snapshot();
    room.scene.validate()?;
    assert_eq!(room.scene.clips.len(), 12);
    for (name, track) in seats {
        let starts: Vec<f64> = free::clips_on(&room.scene, track).map(|clip| clip.start).collect();
        assert_eq!(starts, [0.0, 2.0, 4.0, 6.0], "{name}");
        assert!(free::clips_on(&room.scene, track).all(|clip| clip.recorded_by == name && (clip.duration - 1.5).abs() < 1e-9));
        assert_eq!(free::track(&room.scene, track).and_then(|track| track.claimed_by.clone()).as_deref(), Some(name));
    }
    assert!(saves.load(Ordering::Relaxed) >= 12, "Every recording was saved before it was acknowledged");
    host.apply(Edit::Chat("done".into()))?;
    for follower in &followers {
        eventually("every guest shows the host's room", || follower.caught_up(&host))?;
    }
    // Each guest undoes its own last recording only.
    guests[1].edit(Edit::UndoCaptionEdit)?;
    let room = host.snapshot();
    assert_eq!((free::clips_on(&room.scene, "b").count(), room.scene.clips.len()), (3, 11));
    Ok(())
}

#[test]
fn a_failing_save_refuses_the_recording_and_installs_nothing() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let host = Host::start(0, "Hal".into(), scene(), Store::new(directory.path().join("host"))?)?;
    host.set_saver(Some(Arc::new(|_: &Scene, _: &[crate::model::Line]| anyhow::bail!("Disk full"))));
    let ann = Guest::join(&host.invite("127.0.0.1"), &host.code, "Ann")?;
    let store = Store::new(directory.path().join("ann"))?;
    let asset = steady(&store, 1.0)?;
    let error = ann.upload_clip(&store, clip(&asset, "a", "Ann", 0.0, 1.0)).expect_err("refused");
    assert!(format!("{error:#}").contains("Disk full"));
    assert!(host.snapshot().scene.clips.is_empty());
    // The host's own recordings wait for the disk as well.
    let own = Store::new(directory.path().join("host"))?;
    let asset = steady(&own, 1.0)?;
    assert!(host.install_clip(clip(&asset, "b", "Hal", 0.0, 1.0)).is_err());
    assert!(host.snapshot().scene.clips.is_empty());
    Ok(())
}

/// Forwards connections to a room; `down` cuts them all and refuses new ones.
struct Network {
    port: u16,
    down: Arc<AtomicBool>,
    open: Arc<Mutex<Vec<TcpStream>>>,
}

impl Network {
    fn start(target: u16) -> Result<Self> {
        let listener = TcpListener::bind("127.0.0.1:0")?;
        let port = listener.local_addr()?.port();
        let (down, open) = (Arc::new(AtomicBool::new(false)), Arc::<Mutex<Vec<TcpStream>>>::default());
        let (blocked, tracked) = (down.clone(), open.clone());
        std::thread::spawn(move || {
            for client in listener.incoming().flatten() {
                if blocked.load(Ordering::Relaxed) {
                    let _ = client.shutdown(Shutdown::Both);
                    continue;
                }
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
        Ok(Self { port, down, open })
    }

    fn set_down(&self, down: bool) {
        self.down.store(down, Ordering::Relaxed);
        if down {
            for socket in self.open.lock().unwrap().drain(..) {
                let _ = socket.shutdown(Shutdown::Both);
            }
        }
    }
}

/// A queued Free recording, as the studio keeps it until the room has it.
fn pending(clip: Clip) -> PendingTake {
    let upload_id = clip.upload_id.clone().unwrap_or_default();
    PendingTake {
        upload_id: upload_id.clone(),
        scene: Some("room-scene".into()),
        invite: String::new(),
        line: 0,
        previous: None,
        take: crate::model::Take { asset: Some(clip.asset.clone()), upload_id: Some(upload_id), ..Default::default() },
        recorded_at: crate::model::timestamp_ms(),
        caption: String::new(),
        character: String::new(),
        held: None,
        clip: Some(clip),
    }
}

#[test]
fn a_recording_made_while_the_connection_is_down_installs_after_it_returns() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let host = Host::start(0, "Hal".into(), scene(), Store::new(directory.path().join("host"))?)?;
    let network = Network::start(host.port)?;
    let bob = Guest::join(&format!("127.0.0.1:{}#{}", network.port, host.public_key), &host.code, "Bob")?;
    let follower = follow(&bob);
    bob.edit(edit(FreeOp::Recording(Some(FreeRecording { track: "b".into(), start: 3.0 }))))?;
    eventually("the guest sees its claim", || follower.caught_up(&host))?;
    // The connection drops in the middle of the recording; it goes on locally.
    network.set_down(true);
    let store = Store::new(directory.path().join("bob"))?;
    let asset = steady(&store, 2.0)?;
    let recorded = clip(&asset, "b", "Bob", 3.0, 2.0);
    let data = directory.path().join("bob-data");
    let mut queue = PendingTakes::open(&data);
    queue.push(pending(recorded.clone()), None)?;
    let error = bob.upload_clip(&store, recorded.clone()).expect_err("offline");
    assert!(Error::find(&error).is_none_or(|reason| !reason.keeps_take()), "A lost connection is retried, not held: {error:#}");
    // Even a restart of the guest keeps the recording and where it goes.
    drop(queue);
    let queue = PendingTakes::open(&data);
    let waiting = queue.next(Some("room-scene"), "").and_then(|item| item.clip.clone()).context("still queued")?;
    assert_eq!((waiting.track.as_str(), waiting.start), ("b", 3.0));
    network.set_down(false);
    eventually("the upload goes through", || bob.upload_clip(&store, waiting.clone()).is_ok())?;
    let room = host.snapshot();
    let placed: Vec<&Clip> = free::clips_on(&room.scene, "b").collect();
    assert_eq!(placed.len(), 1);
    assert_eq!((placed[0].start, placed[0].recorded_by.as_str()), (3.0, "Bob"));
    eventually("the guest catches up", || follower.caught_up(&host))?;
    Ok(())
}

#[test]
fn a_recording_whose_place_was_taken_is_held_and_placed_by_hand() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let host_store = Store::new(directory.path().join("host"))?;
    let host = Host::start(0, "Hal".into(), scene(), host_store.clone())?;
    let bob = Guest::join(&host.invite("127.0.0.1"), &host.code, "Bob")?;
    let store = Store::new(directory.path().join("bob"))?;
    bob.edit(edit(FreeOp::Recording(Some(FreeRecording { track: "a".into(), start: 2.0 }))))?;
    // While Bob records, nobody else puts anything on his track.
    let own = steady(&host_store, 1.0)?;
    host.install_clip(clip(&own, "c", "Hal", 2.5, 1.0))?;
    let placed = host.snapshot().scene.clips[0].id.clone();
    let onto_a = || edit(FreeOp::MoveClips(vec![ClipMove { clip: placed.clone(), track: "a".into(), start: 2.5 }]));
    assert!(matches!(reason(host.apply(onto_a())), Some(Error::Locked { .. })));
    // He stops, but his recording has not arrived yet; then the host moves a clip there.
    bob.edit(edit(FreeOp::Recording(None)))?;
    host.apply(onto_a())?;
    let asset = steady(&store, 2.0)?;
    let recorded = clip(&asset, "a", "Bob", 2.0, 2.0);
    let refused = reason(bob.upload_clip(&store, recorded.clone()));
    assert_eq!(refused, Some(Error::Overlap));
    assert!(refused.is_some_and(|reason| reason.keeps_take()), "Kept for the person to place");
    assert!(free::clips_on(&host.snapshot().scene, "a").all(|clip| clip.recorded_by == "Hal"));
    // Placed by hand after the host's clip, it arrives whole.
    bob.upload_clip(&store, Clip { start: 3.5, ..recorded })?;
    let room = host.snapshot();
    let mine: Vec<&Clip> = room.scene.clips.iter().filter(|clip| clip.recorded_by == "Bob").collect();
    assert_eq!((mine.len(), mine[0].start, mine[0].length()), (1, 3.5, 2.0));
    Ok(())
}

#[test]
fn guests_before_free_mode_are_kept_out_of_free_rooms_only() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let host = Host::start(0, "Hal".into(), Scene::new("Dub".into()), Store::new(directory.path().join("host"))?)?;
    let invite = host.invite("127.0.0.1");
    // A Dub room takes every protocol from 3 on.
    let old = Guest::join_at(&invite, &host.code, "Old", "device-old", 5)?;
    assert_eq!(old.protocol(), 5);
    let new = Guest::join(&invite, &host.code, "New")?;
    assert_eq!(new.protocol(), 6);
    let revision = host.snapshot().revision;
    // The host opens a Free scene: the old guest must leave, and cannot come back.
    host.replace(scene(), Vec::new())?;
    assert!(matches!(reason(old.poll(revision)), Some(Error::Expired)));
    let refused = reason(Guest::join_at(&invite, &host.code, "Old", "device-old", 5));
    assert!(matches!(refused, Some(Error::Incompatible { .. })), "{refused:?}");
    assert!(new.poll(revision)?.is_some_and(|room| room.scene.free()));
    assert_eq!(host.snapshot().participants, ["Hal", "New"]);
    // Guests of protocol 6 and newer get the typed reasons of Free Mode.
    let late = Guest::join_at(&invite, &host.code, "Late", "device-late", 6)?;
    late.edit(edit(FreeOp::ClaimTrack { track: "a".into(), release: false }))?;
    assert_eq!(reason(new.edit(edit(FreeOp::ClaimTrack { track: "a".into(), release: false }))), Some(Error::TrackClaimed { by: "Late".into() }));
    Ok(())
}

#[test]
fn room_updates_carry_free_tracks_and_clips_and_leave_dub_rooms_as_they_were() -> Result<()> {
    let base = Snapshot {
        revision: 1,
        scene: scene(),
        participants: vec!["Hal".into()],
        moderators: Default::default(),
        chat: Vec::new(),
        signals: Default::default(),
        trash: Vec::new(),
        version: "2".into(),
        sessions: Vec::new(),
        active_session: None,
    };
    let mut seed = 0x2545_F491_4F6C_DD1Du64;
    let mut roll = |bound: u64| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed % bound.max(1)
    };
    let mut steps = vec![base.clone()];
    let mut next_id = 0;
    for _ in 0..120 {
        let mut next = steps.last().context("step")?.clone();
        let scene = &mut next.scene;
        match roll(8) {
            0 | 1 => {
                next_id += 1;
                let track = scene.tracks[roll(scene.tracks.len() as u64) as usize].id.clone();
                let start = 100.0 * next_id as f64;
                scene.clips.push(Clip { id: format!("c{next_id}"), ..clip(&format!("recordings/{next_id}.wav"), &track, "Hal", start, 1.0) });
            }
            2 if !scene.clips.is_empty() => {
                let index = roll(scene.clips.len() as u64) as usize;
                scene.clips.remove(index);
            }
            3 if !scene.clips.is_empty() => {
                let index = roll(scene.clips.len() as u64) as usize;
                scene.clips[index].gain = roll(4) as f32 * 0.5;
                scene.clips[index].fade_in = 0.25;
            }
            4 => {
                let index = roll(scene.tracks.len() as u64) as usize;
                let track = scene.tracks.remove(index);
                let to = roll(scene.tracks.len() as u64 + 1) as usize;
                scene.tracks.insert(to, track);
            }
            5 => {
                let index = roll(scene.tracks.len() as u64) as usize;
                let held = scene.tracks[index].claimed_by.take();
                if held.is_none() {
                    scene.tracks[index].claimed_by = Some("Hal".into());
                }
            }
            6 => next.signals.free_recording = BTreeMap::from([("Hal".to_owned(), FreeRecording { track: "a".into(), start: roll(9) as f64 })]),
            _ => scene.clips.reverse(),
        }
        next.revision += 1;
        steps.push(next);
    }
    for pair in steps.windows(2) {
        let change = delta::diff(&pair[0], &pair[1])?;
        assert!(change.lines.is_none() && change.scene.is_empty(), "Tracks and clips travel as rows of their own");
        let wire: delta::Delta = serde_json::from_slice(&serde_json::to_vec(&change)?)?;
        let mut copy = pair[0].clone();
        delta::apply(&mut copy, &wire)?;
        assert_eq!(copy, pair[1]);
        assert_eq!(delta::digest(&copy)?, wire.digest);
    }
    // One changed clip among many sends that clip only.
    let mut many = base.clone();
    for index in 0..400 {
        many.scene.clips.push(Clip { id: format!("m{index}"), ..clip("recordings/m.wav", "a", "Hal", index as f64 * 2.0, 1.0) });
    }
    let mut changed = many.clone();
    changed.revision += 1;
    changed.scene.clips[17].gain = 2.0;
    let change = delta::diff(&many, &changed)?;
    assert!(matches!(&change.clips, Some(delta::Rows::Patch { upsert, remove, order: None }) if upsert.len() == 1 && remove.is_empty()));
    assert!(serde_json::to_vec(&change)?.len() * 50 < serde_json::to_vec(&changed)?.len());
    // A Dub room writes nothing new: earlier guests compute the same digests.
    let dub = Snapshot { scene: Scene::new("Dub".into()), ..base };
    let text = serde_json::to_string(&dub)?;
    for field in ["sceneKind", "tracks", "clips", "free_recording", "\"clips\""] {
        assert!(!text.contains(field), "{field} in {text}");
    }
    Ok(())
}

#[test]
fn clips_play_sample_accurately_with_their_trim_fades_and_gain() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let store = Store::new(directory.path().join("store"))?;
    let asset = steady(&store, 2.0)?;
    let mut scene = scene();
    // Plays 0.5 s to 1.5 s of the recording from 1 s, at half gain, fading in over 0.1 s
    // and out over 0.2 s.
    scene.clips.push(Clip { source_in: 0.5, source_out: 1.5, gain: 0.5, fade_in: 0.1, fade_out: 0.2, ..clip(&asset, "a", "Ann", 1.0, 2.0) });
    // The same recording whole on track B from 3 s, without fades of its own.
    scene.clips.push(clip(&asset, "b", "Ann", 3.0, 2.0));
    scene.validate()?;
    let out = render(&mut Mixer::prepare(&scene, &store, None, None)?, 5.5)?;
    let rate = f64::from(RATE);
    let at = |seconds: f64| out[(seconds * rate).round() as usize][0];
    // Silence until the clip starts, then exactly the faded, scaled recording.
    let start = RATE as usize;
    assert!(out[..start].iter().all(|frame| *frame == [0.0, 0.0]));
    for offset in [0, 1, 2400, 4799, 4800, 24_000, 38_400, 43_200, 47_999] {
        let expected = 0.5 * 0.5 * free::envelope(offset as f64 / rate, 1.0, 0.1, 0.2) as f32;
        let [left, right] = out[start + offset];
        assert!((left - expected).abs() < 1e-4 && left == right, "frame {offset}: {left} instead of {expected}");
    }
    assert!(out[start + 48_000..3 * RATE as usize].iter().all(|frame| *frame == [0.0, 0.0]), "Nothing after the clip");
    // A whole recording starts and ends at full level; trimmed edges fade over 2 ms.
    assert!((at(3.0) - 0.5).abs() < 1e-4 && (at(4.999) - 0.5).abs() < 1e-4);
    let mut trimmed = scene.clone();
    trimmed.clips[1].source_in = 1.0;
    trimmed.clips[1].start = 4.0;
    let out = render(&mut Mixer::prepare(&trimmed, &store, None, None)?, 5.5)?;
    let first = 4 * RATE as usize;
    assert_eq!(out[first][0], 0.0, "A cut into a sound starts from silence");
    assert!((out[first + (free::EDGE_FADE * rate) as usize][0] - 0.5).abs() < 1e-4);
    // Track volume and pan apply as they do to takes.
    let mut panned = scene.clone();
    panned.tracks[1].volume = 0.5;
    panned.tracks[1].pan = 1.0;
    let out = render(&mut Mixer::prepare(&panned, &store, None, None)?, 5.5)?;
    assert!(out[(3.5 * rate) as usize][0].abs() < 1e-6 && (out[(3.5 * rate) as usize][1] - 0.25).abs() < 1e-4);
    Ok(())
}

#[test]
fn split_pieces_play_back_to_back_as_the_clip_did() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let store = Store::new(directory.path().join("store"))?;
    let asset = recording(&store, 2.0, |frame| (frame as f32 * 0.031).sin() * 0.6)?;
    let mut whole = scene();
    whole.tracks[0].claimed_by = Some("Ann".into());
    whole.clips.push(Clip { id: "x".into(), source_in: 0.25, ..clip(&asset, "a", "Ann", 1.0, 2.0) });
    let mut state = State::new("Ann".into(), whole.clone(), Vec::new());
    state.edit("Ann", edit(FreeOp::SplitClip { clip: "x".into(), at: 1.7, id: "y".into() }), true)?;
    state.edit("Ann", edit(FreeOp::SplitClip { clip: "y".into(), at: 2.0001, id: "z".into() }), true)?;
    let cache = MixCache::default();
    let before = render(&mut Mixer::prepare_cached(&whole, &store, None, None, &cache)?, 3.5)?;
    let after = render(&mut Mixer::prepare_cached(state.scene(), &store, None, None, &cache)?, 3.5)?;
    // Sample for sample the same sound: no gap, no doubled frame, no click at the cuts.
    let worst = before.iter().zip(&after).map(|(a, b)| (a[0] - b[0]).abs()).fold(0.0, f32::max);
    assert!(worst < 1e-6, "The pieces differ from the whole by {worst}");
    Ok(())
}

#[test]
fn copies_share_their_recording_and_effects_ring_on_past_the_clip() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let store = Store::new(directory.path().join("store"))?;
    let asset = recording(&store, 1.0, |frame| (frame as f32 * 0.05).sin() * 0.5)?;
    let mut scene = scene();
    let original = clip(&asset, "a", "Ann", 0.0, 1.0);
    scene.clips = vec![original.clone(), Clip { id: free::new_id(), start: 2.0, upload_id: None, gain: 0.5, ..original.clone() }];
    let cache = MixCache::default();
    let out = render(&mut Mixer::prepare_cached(&scene, &store, None, None, &cache)?, 3.5)?;
    // The copy is the original at half gain: processed once, placed twice.
    for frame in 1_000..40_000 {
        assert!((out[2 * RATE as usize + frame][0] - 0.5 * out[frame][0]).abs() < 1e-6);
    }
    let processed = cache.bytes();
    let mut louder = scene.clone();
    louder.clips[1].gain = 1.5;
    louder.tracks[0].volume = 0.8;
    Mixer::prepare_cached(&louder, &store, None, None, &cache)?;
    assert_eq!(cache.bytes(), processed, "Gain and volume changes reuse the processed audio");
    // An echo on the track rings on after each clip, within the timeline.
    let mut echo = Effect::new(EffectKind::Echo);
    echo.parameters.delay = Some(0.3);
    echo.parameters.feedback = Some(0.5);
    let mut echoing = scene.clone();
    echoing.tracks[0].voice.effects.push(echo);
    echoing.validate()?;
    assert!(free::export_length(&echoing, None) > 3.0 + 1.0);
    let out = render(&mut Mixer::prepare_cached(&echoing, &store, None, None, &cache)?, 4.5)?;
    assert!(cache.bytes() > processed, "A new voice is processed anew");
    let tail = &out[(3.05 * f64::from(RATE)) as usize..(3.6 * f64::from(RATE)) as usize];
    assert!(tail.iter().any(|frame| frame[0].abs() > 0.01), "The echo of the copy is heard after it ends");
    Ok(())
}

#[test]
fn processing_follows_every_setting_that_changes_the_sound() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let store = Store::new(directory.path().join("store"))?;
    let asset = recording(&store, 1.0, |frame| (frame as f32 * 0.07).sin() * 0.4)?;
    let mut scene = scene();
    scene.clips.push(Clip { source_in: 0.1, ..clip(&asset, "a", "Ann", 0.0, 1.0) });
    let cache = MixCache::default();
    let sound = |scene: &Scene| -> Result<Vec<[f32; 2]>> { render(&mut Mixer::prepare_cached(scene, &store, None, None, &cache)?, 1.2) };
    let base = sound(&scene)?;
    let changes: [(&str, fn(&mut Scene)); 5] = [
        ("a fade", |scene| scene.clips[0].fade_in = 0.3),
        ("a trim", |scene| scene.clips[0].source_out = 0.8),
        ("the track's voice", |scene| scene.tracks[0].voice.pitch = 4.0),
        ("the recorder's noise reduction", |scene| {
            scene.noise_reduction.actors.insert("Ann".into(), crate::model::NoiseSetting { enabled: true, strength: 1.0 });
        }),
        ("voice leveling", |scene| scene.mix.normalize_voices = true),
    ];
    for (what, change) in changes {
        let mut changed = scene.clone();
        change(&mut changed);
        assert_ne!(sound(&changed)?, base, "{what} changes the sound");
    }
    assert_eq!(sound(&scene)?, base, "And nothing else does");
    Ok(())
}

#[test]
fn stems_hold_one_track_each_and_mute_and_solo_shape_the_mix() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let store = Store::new(directory.path().join("store"))?;
    let asset = steady(&store, 1.0)?;
    let mut scene = scene();
    scene.clips = vec![clip(&asset, "a", "Ann", 0.0, 1.0), clip(&asset, "b", "Bob", 0.0, 1.0)];
    let level = |scene: &Scene, stem: Option<&str>| -> Result<f32> { Ok(render(&mut Mixer::prepare(scene, &store, None, stem)?, 1.0)?[24_000][0]) };
    assert!((level(&scene, None)? - 1.0).abs() < 1e-4);
    assert!((level(&scene, Some("a"))? - 0.5).abs() < 1e-4 && (level(&scene, Some("c"))?).abs() < 1e-9);
    let mut solo = scene.clone();
    solo.tracks[1].solo = true;
    assert!((level(&solo, None)? - 0.5).abs() < 1e-4, "Only B plays");
    assert!((level(&solo, Some("a"))? - 0.5).abs() < 1e-4, "Stems ignore solo and mute");
    let mut muted = scene.clone();
    muted.tracks[0].muted = true;
    assert!((level(&muted, None)? - 0.5).abs() < 1e-4);
    muted.mix.dub.muted = true;
    assert!(level(&muted, None)?.abs() < 1e-9, "The voices channel mutes every track");
    // A trashed track is silent.
    let mut trashed = scene.clone();
    trashed.tracks[0].deleted = Some(1);
    assert!((level(&trashed, None)? - 0.5).abs() < 1e-4);
    Ok(())
}

#[test]
fn garbage_collection_keeps_every_recording_a_free_scene_uses() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let store = Store::new(directory.path().join("workspace"))?;
    let library = crate::workspace::Library::open(&store)?;
    let (used, copied, orphan) = (steady(&store, 1.0)?, steady(&store, 1.0)?, steady(&store, 1.0)?);
    let mut scene = scene();
    scene.clips = vec![clip(&used, "a", "Ann", 0.0, 1.0), clip(&copied, "b", "Ann", 0.0, 1.0)];
    // The second recording lives on in a trashed track only.
    scene.tracks[1].deleted = Some(1);
    let id = uuid::Uuid::new_v4().to_string();
    library.save(&id, &scene, &[])?;
    assert_eq!(library.read(&id)?.scene, scene, "The library keeps tracks and clips");
    let old = std::time::SystemTime::now() - Duration::from_secs(3600);
    for name in [&used, &copied, &orphan] {
        std::fs::File::options().write(true).open(store.path(name)?)?.set_modified(old)?;
        store.register(name);
    }
    assert_eq!(crate::workspace::collect_garbage(&store, &library, &Default::default(), 0)?, 1);
    assert!(store.path(&used)?.exists() && store.path(&copied)?.exists() && !store.path(&orphan)?.exists());
    let entry = library.list()?.into_iter().next().context("entry")?;
    assert!(entry.free && entry.clips == 2);
    Ok(())
}
