//! Run as src/probes.rs in an isolated copy with the filters described in README.md.
//! Checks intended behavior. All file operations use isolated temporary folders.
use anyhow::{Context, Result};
use dubline::{
    archive::{self, Store},
    audio::{Mixer, PartialWriter, RATE},
    model::{Line, Scene, Take},
    room::{Guest, Host},
    workspace::{self, Library},
};
use std::{
    collections::BTreeSet,
    fs,
    path::{Path, PathBuf},
    time::{Duration, SystemTime},
};
use uuid::Uuid;

// Exercise the actual clear dialog module. No audio device check ran in this empty profile.
mod setup {
    pub fn clean_leftovers(data: &std::path::Path) {
        assert!(!data.join("audio-check").exists());
    }
}
#[path = "../src/studio/dialogs"]
mod dialogs {
    use super::*;
    mod clear;
    pub fn reset(store: &Path, data: &Path) -> Result<()> {
        clear::clear(store, data)
    }
}

fn wav(path: &Path, level: f32) -> Result<()> {
    let mut w = PartialWriter::create(path, RATE)?;
    w.write(&vec![level; RATE as usize / 4])?;
    w.finalize()
}

#[test]
fn audit_reset_preserves_unrelated_files() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let store = Store::new(dir.path().join("Dubline"))?;
    let files = [
        "scene.json",
        "media/.tmp-personal.txt",
        "recordings/38400000-8cf0-4111-8888-000000000001.notes",
        "media/vacation.mp4",
    ];
    for file in files {
        fs::write(store.root().join(file), b"personal")?;
    }
    dialogs::reset(store.root(), &dir.path().join("data"))?;
    let lost: Vec<_> = files
        .into_iter()
        .filter(|file| !store.root().join(file).exists())
        .collect();
    assert!(lost.is_empty(), "user files removed: {lost:?}");
    Ok(())
}

#[test]
fn audit_cache_preserves_user_export() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let store = Store::new(dir.path().join("Dubline"))?;
    let library = Library::open(&store)?;
    let path = store.root().join("media").join("my-final-mix.wav");
    let mut mixer = Mixer::samples(vec![[0.15; 2]; RATE as usize])?;
    archive::atomic_write(&path, |f| mixer.output_wav(f, 0.0, 1.0, |_| Ok(())))?;
    fs::File::options()
        .write(true)
        .open(&path)?
        .set_modified(SystemTime::now() - Duration::from_secs(1200))?;
    let removed = workspace::collect_garbage(&store, &library, &BTreeSet::new(), 0)?;
    assert!(
        path.is_file(),
        "user WAV removed by cache cleanup, removed count {removed}"
    );
    Ok(())
}

#[test]
fn audit_move_preserves_a_newer_file_of_the_same_length() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let store = Store::new(dir.path().join("old"))?;
    fs::create_dir_all(store.root().join("packs"))?;
    let relative = "packs/notes.txt";
    fs::write(store.root().join(relative), b"first")?;
    let new = workspace::copy_workspace(&store, &dir.path().join("new"), &|_, _| Ok(()))?;
    fs::write(store.root().join(relative), b"later")?;
    let left = workspace::finish_move(store.root(), &new);
    assert!(
        fs::read(store.root().join(relative)).is_ok_and(|s| s == b"later")
            || fs::read(new.join(relative))? == b"later",
        "latest content lost, leftovers {left:?}"
    );
    Ok(())
}

#[test]
fn audit_join_revalidates_previous_guest_audio() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let store = Store::new(dir.path().join("host"))?;
    let local = Store::new(dir.path().join("guest"))?;
    let mut scene = Scene::new("Test".into());
    let asset = format!("recordings/{}.wav", Uuid::new_v4());
    wav(&store.path(&asset)?, 0.15)?;
    scene.roles.push("Hero".into());
    scene.lines.push(Line {
        id: 1,
        start: 0.0,
        end: 1.0,
        character: "Hero".into(),
        caption: "Test".into(),
        take: Take {
            id: Some("a".into()),
            asset: Some(asset.clone()),
            recorded_by: Some("Alice".into()),
            duration: Some(0.25),
            ..Default::default()
        },
        ..Default::default()
    });
    let host = Host::start(0, "Alice".into(), scene, store.clone())?;
    let join = |name| Guest::join(&host.invite("127.0.0.1"), &host.code, name);
    let guest = join("Bob")?;
    let scene = guest.poll(0)?.context("initial snapshot")?.scene;
    guest.sync(&local, &scene)?;
    assert_eq!(local.describe(&asset)?.sha256, store.describe(&asset)?.sha256);
    // Simulate a stale, valid same-length WAV left locally before a new connection.
    let other = dir.path().join("silent.wav");
    wav(&other, 0.0)?;
    fs::copy(other, local.path(&asset)?)?;
    guest.leave()?;
    let again = join("Bob")?;
    let snapshot = again.poll(0)?.context("next snapshot")?;
    if again.sync(&local, &snapshot.scene).is_err() {
        return Ok(());
    }
    let peak = |store: &Store| -> Result<f32> {
        let mut mixer = Mixer::prepare(&snapshot.scene, store, None, None)?;
        let mut data = vec![[0.0; 2]; RATE as usize];
        mixer.render(0, &mut data)?;
        Ok(data.iter().map(|frame| frame[0].abs()).fold(0.0, f32::max))
    };
    let (a, b) = (peak(&store)?, peak(&local)?);
    assert!(
        a > 0.05 && (a - b).abs() < 0.001,
        "sync succeeded, peak host={a}, guest={b}"
    );
    Ok(())
}

#[test]
fn audit_bridge_125_seconds() -> Result<()> {
    use std::{
        io::{Read, Write},
        net::{TcpListener, TcpStream},
        sync::{
            Arc,
            atomic::{AtomicBool, Ordering},
        },
        thread,
        time::Instant,
    };
    let room = TcpListener::bind("127.0.0.1:0")?;
    let port = room.local_addr()?.port();
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let endpoint = listener.local_addr()?;
    let closed = Arc::new(AtomicBool::new(false));
    let exit = closed.clone();
    thread::spawn(move || dubline::tunnel::serve_bridge(listener, port, exit));
    let sender = thread::spawn(move || -> Result<()> {
        let (mut stream, _) = room.accept()?;
        let start = Instant::now();
        for i in 0..=250u8 {
            thread::sleep(Duration::from_millis(500 * u64::from(i)).saturating_sub(start.elapsed()));
            stream.write_all(&[i; 16384])?;
        }
        Ok(())
    });
    let mut s = TcpStream::connect(endpoint)?;
    s.set_read_timeout(Some(Duration::from_secs(12)))?;
    write!(
        s,
        "GET /dubline HTTP/1.1\r\nHost: localhost\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nSec-WebSocket-Version: 13\r\n\r\n"
    )?;
    let mut head = Vec::new();
    let mut ch = [0; 1];
    while !head.ends_with(b"\r\n\r\n") {
        s.read_exact(&mut ch)?;
        head.push(ch[0]);
    }
    assert!(head.starts_with(b"HTTP/1.1 101"));
    let start = Instant::now();
    let mut count = 0;
    loop {
        let mut hdr = [0; 2];
        s.read_exact(&mut hdr)?;
        if hdr[0] & 15 == 8 {
            break;
        }
        assert_eq!(hdr[0] & 15, 2);
        let n = match hdr[1] {
            126 => {
                s.read_exact(&mut hdr)?;
                u16::from_be_bytes(hdr) as usize
            }
            n if n < 126 => n as usize,
            _ => panic!("unexpected frame"),
        };
        let mut data = vec![0; n];
        s.read_exact(&mut data)?;
        for byte in data {
            assert_eq!(byte, (count / 16384) as u8);
            count += 1;
        }
    }
    closed.store(true, Ordering::Release);
    sender.join().unwrap()?;
    println!("bridge {} bytes in {:?}", count, start.elapsed());
    assert_eq!(count, 251 * 16384);
    assert!(start.elapsed().as_secs() >= 120);
    Ok(())
}

#[test]
fn audit_real_large_uploads() -> Result<()> {
    use dubline::{
        model::{FreeTrack, SceneKind},
        room::Edit,
    };
    let dir = tempfile::tempdir()?;
    let store = Store::new(dir.path().join("host"))?;
    let local = Store::new(dir.path().join("guest"))?;
    let mut scene = Scene::new("Test".into());
    scene.roles.push("Hero".into());
    scene.lines.push(Line {
        id: 1,
        start: 0.0,
        end: 120.0,
        character: "Hero".into(),
        ..Line::default()
    });
    let host = Host::start(0, "Alice".into(), scene, store.clone())?;
    let guest = Guest::join(&host.invite("127.0.0.1"), &host.code, "Bob")?;
    guest.edit(Edit::ClaimRole {
        role: "Hero".into(),
        release: false,
    })?;
    for (rate, seconds) in [(96_000u32, 115u32), (192_000, 170)] {
        let name = format!("recordings/{}.wav", Uuid::new_v4());
        let mut writer = PartialWriter::create(&local.path(&name)?, rate)?;
        for i in 0..seconds {
            writer.write(&vec![0.001 * i as f32; rate as usize])?;
        }
        writer.finalize()?;
        let key = if rate == 96_000 {
            guest.upload(
                &local,
                1,
                None,
                Take {
                    asset: Some(name.clone()),
                    upload_id: Some(Uuid::new_v4().to_string()),
                    duration: Some(seconds as f64),
                    ..Take::default()
                },
            )?;
            host.snapshot().scene.lines[0].take.asset.clone().unwrap()
        } else {
            let mut scene = Scene::with_kind("Free".into(), SceneKind::Free);
            let mut track = FreeTrack::new("a".into(), "A".into());
            track.claimed_by = Some("Bob".into());
            scene.tracks.push(track);
            host.replace(scene, vec![])?;
            guest.poll(0)?;
            let clip = dubline::free::recorded_clip(
                "a",
                name.clone(),
                seconds as f64,
                0.0,
                "Bob",
                Some(Uuid::new_v4().to_string()),
                None,
            );
            guest.upload_clip(&local, clip)?;
            host.snapshot().scene.clips[0].asset.clone()
        };
        let asset = store.describe(&key)?;
        assert_eq!(asset.sha256, local.describe(&name)?.sha256);
        println!("{} Hz {} seconds {} bytes intact", rate, seconds, asset.size);
    }
    Ok(())
}
