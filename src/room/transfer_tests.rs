//! Media, take and participant-to-participant transfers, seen from single encrypted
//! connections.
use super::tests::{claimed_room, raw, wav};
use super::*;
use crate::model::{FreeTrack, SceneKind};

const MB: u64 = 1024 * 1024;

/// A room whose scene has one media file of `size` zero bytes.
fn media_room(workspace: &std::path::Path, size: u64) -> Result<(Host, Guest, Store, String)> {
    let store = Store::new(workspace.join("host"))?;
    let (name, file) = store.allocate("mp4", false)?;
    file.as_file().set_len(size)?;
    store.commit(&name, file)?;
    let mut scene = Scene::new("Studio".into());
    scene.media.video = Some(name.clone());
    let host = Host::start(0, "Alice".into(), scene, store.clone())?;
    let guest = Guest::join(&host.invite("127.0.0.1"), &host.code, "Bob")?;
    Ok((host, guest, store, name))
}

fn download(guest: &Guest, asset: &str, offset: u64) -> Request {
    Request::Download { token: guest.token.clone(), asset: asset.into(), offset, wav_deflate: false }
}

/// Two ends of one encrypted connection: the side that opened it and the side that answers.
fn connected() -> Result<(Wire, Wire)> {
    let keys = Builder::new(NOISE.parse()?).generate_keypair()?;
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let port = listener.local_addr()?.port();
    let answering = std::thread::spawn(move || Wire::connect(listener.accept()?.0, &keys.private, true));
    let opening = Wire::connect(TcpStream::connect(("127.0.0.1", port))?, &keys.public, false)?;
    Ok((opening, answering.join().expect("answering side")?))
}

/// Answers every room connection with `serve`, which gets the connection's number.
fn stand_in(serve: impl Fn(usize, &mut Wire) -> Result<()> + Send + 'static) -> Result<(u16, Vec<u8>)> {
    let keys = Builder::new(NOISE.parse()?).generate_keypair()?;
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let port = listener.local_addr()?.port();
    std::thread::spawn(move || {
        for (index, socket) in listener.incoming().flatten().enumerate() {
            if let Ok(mut wire) = Wire::connect(socket, &keys.private, true) {
                let _ = serve(index, &mut wire);
            }
        }
    });
    Ok((port, keys.public))
}

/// Ends like a dropped connection after `limit` bytes.
struct Cut(std::io::Take<Box<dyn Read + Send>>);

impl Read for Cut {
    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        if self.0.limit() == 0 {
            return Err(std::io::ErrorKind::ConnectionReset.into());
        }
        self.0.read(buffer)
    }
}

/// Downloads a file of `chunks` frames while each of the first `cuts` connections breaks
/// after about one of them. Returns the connections used and whether the file arrived whole.
fn download_with_cuts(chunks: usize, cuts: usize) -> Result<(usize, Result<bool>)> {
    let workspace = tempfile::tempdir()?;
    let store = Store::new(workspace.path().join("host"))?;
    let source = workspace.path().join("background.wav");
    let bytes: Vec<u8> = (0..chunks * CHUNK).map(|index| (index % 251) as u8).collect();
    std::fs::write(&source, &bytes)?;
    let name = store.add(&source, false)?;
    let mut scene = Scene::new("Studio".into());
    scene.media.backing = Some(name.clone());
    let host = Host::start(0, "Alice".into(), scene, store)?;
    let guest = Guest::join(&host.invite("127.0.0.1"), &host.code, "Bob")?;
    let mut file = tempfile::tempfile()?;
    let mut connections = 0;
    let result = download_media(
        || {
            let mut wire = guest.connect()?;
            connections += 1;
            if connections <= cuts {
                // One whole data frame after the answer, then part of the next.
                wire.reader.socket = Box::new(Cut(wire.reader.socket.take(CHUNK as u64 + 4096)));
            }
            Ok(wire)
        },
        &guest.token,
        &name,
        &mut file,
        &AtomicBool::new(false),
        &|_| {},
    );
    let arrived = result.and_then(|_| {
        file.rewind()?;
        let mut received = Vec::new();
        file.read_to_end(&mut received)?;
        Ok(received == bytes)
    });
    Ok((connections, arrived))
}

#[test]
fn direct_sync_needs_only_one_request_per_missing_asset() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let source = Store::new(directory.path().join("source"))?;
    let destination = Store::new(directory.path().join("guest"))?;
    let (name, mut file) = source.allocate("mp4", false)?;
    file.write_all(b"scene")?;
    source.commit(&name, file)?;
    let info = source.describe(&name)?;
    let requests = Arc::new(AtomicUsize::new(0));
    let received = requests.clone();
    let (port, key) = stand_in(move |_, wire| {
        match wire.receive::<Request>(MANIFEST_LIMIT)? {
            Request::Join { .. } => wire.send(&Response::Joined("token".into())),
            Request::Download { .. } => {
                received.fetch_add(1, Ordering::Relaxed);
                wire.send(&Response::Asset(info.clone()))?;
                wire.send_file(&b"scene"[..], info.size)
            }
            _ => {
                received.fetch_add(1, Ordering::Relaxed);
                wire.send(&Response::Error("Unexpected request".into()))
            }
        }
    })?;
    let guest = Guest::join(&format!("127.0.0.1:{port}#{}", hex::encode(key)), "1234", "Bob")?;
    guest.sync_files(&destination, &[&name], None, &AtomicBool::new(false), &|_| {})?;
    assert_eq!(std::fs::read(destination.path(&name)?)?, b"scene");
    assert_eq!(requests.load(Ordering::Relaxed), 1);
    Ok(())
}

#[test]
fn rejoining_resumes_a_verified_prefix_without_counting_it_as_network_traffic() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let size = CHUNK as u64 * 32;
    let (host, guest, source, name) = media_room(directory.path(), size)?;
    let local = Store::new(directory.path().join("guest"))?;
    let cancel = AtomicBool::new(false);
    let result = guest.sync_files_progress(&local, &[&name], None, &cancel, None, &|p| {
        if p.transferred > 0 { cancel.store(true, Ordering::Release); }
    });
    assert!(result.is_err());
    assert!(!local.path(&name)?.exists());

    let again = Guest::join(&host.invite("127.0.0.1"), &host.code, "Cid")?;
    let progress = std::cell::RefCell::new(Vec::new());
    again.sync_files_progress(&local, &[&name], None, &AtomicBool::new(false), None, &|p| progress.borrow_mut().push(p))?;
    let shown = progress.into_inner();
    assert!(shown[0].done > 0 && shown[0].transferred == 0);
    let p = shown.last().unwrap();
    assert_eq!((p.done, p.total, p.files_done, p.files_total), (size, size, 1, 1));
    assert_eq!(p.transferred + shown[0].done, size);
    assert_eq!(local.describe(&name)?.sha256, source.describe(&name)?.sha256);
    Ok(())
}

#[test]
fn wav_downloads_are_byte_exact_with_compression_resume_and_old_guests() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let (host, guest, local) = claimed_room(directory.path())?;
    let source = lock(&host.store).clone();
    let (name, mut file) = source.allocate("wav", true)?;
    let spec = hound::WavSpec { channels: 2, sample_rate: 48_000, bits_per_sample: 32, sample_format: hound::SampleFormat::Float };
    let mut writer = hound::WavWriter::new(file.as_file_mut(), spec)?;
    for i in 0..48_000 {
        let sample = (i as f32 * 0.027).sin() * 0.63;
        writer.write_sample(sample)?;
        writer.write_sample(-sample)?;
    }
    writer.finalize()?;
    source.commit(&name, file)?;
    let original = std::fs::read(source.path(&name)?)?;
    let mut scene = host.snapshot().scene;
    scene.lines[0].take = Take {
        id: Some("one".into()), recorded_by: Some("Alice".into()), asset: Some(name.clone()), ..Take::default()
    };
    host.replace(scene, vec![])?;

    let mut wire = raw(&host)?;
    wire.send(&serde_json::json!({"Download": {"token": guest.token, "asset": name, "offset": 0}}))?;
    let Response::Asset(info) = wire.response()? else { bail!("legacy guest expected original framing") };
    let mut received = Vec::new();
    wire.receive_file(&mut received, &info)?;
    assert_eq!(received, original);

    let progress = std::cell::Cell::new(SyncProgress::default());
    guest.sync_files_progress(&local, &[&name], None, &AtomicBool::new(false), None, &|p| progress.set(p))?;
    let p = progress.get();
    assert_eq!((p.installed, p.done, p.transferred), (Some(0), info.size, info.size));
    assert!(p.wire_bytes < p.transferred);
    assert_eq!(std::fs::read(local.path(&name)?)?, original);

    let offset = 19;
    let mut wire = raw(&host)?;
    wire.send(&Request::Download { token: guest.token.clone(), asset: name, offset, wav_deflate: true })?;
    let Response::WavDeflate { asset, offset: from } = wire.response()? else { bail!("compressed continuation expected") };
    assert_eq!(from, offset);
    let mut partial = PartialFile { done: offset, ..Default::default() };
    partial.hash.update(&original[..offset as usize]);
    let mut remaining = Vec::new();
    wire.reader.receive_framed(&mut remaining, &asset, &mut partial, true, &|_, _| Ok(()))?;
    assert_eq!(remaining, original[offset as usize..]);
    Ok(())
}

#[test]
fn progress_counts_bytes_and_only_reports_committed_files_once() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let source = Store::new(directory.path().join("host"))?;
    let local = Store::new(directory.path().join("guest"))?;
    let (video, file) = source.allocate("mp4", false)?;
    file.as_file().set_len(4 * CHUNK as u64)?;
    source.commit(&video, file)?;
    let (audio, mut file) = source.allocate("wav", false)?;
    file.write_all(b"small")?;
    source.commit(&audio, file)?;
    let mut scene = Scene::new("Studio".into());
    scene.media.video = Some(video.clone());
    scene.media.backing = Some(audio.clone());
    let host = Host::start(0, "Alice".into(), scene, source)?;
    let guest = Guest::join(&host.invite("127.0.0.1"), &host.code, "Bob")?;
    let expected = CHUNK as u64 * 4 + 5;
    let shown = std::cell::RefCell::new(Vec::new());
    guest.sync_files_progress(&local, &[&audio, &video, &audio], None, &AtomicBool::new(false), None, &|p| {
        assert_eq!((p.files_total, p.total), (2, expected));
        assert_eq!(p.done, p.transferred);
        let installed = [&video, &audio].iter().filter(|name| local.path(name).unwrap().is_file()).count();
        assert_eq!(p.files_done, installed);
        shown.borrow_mut().push(p.fraction());
    })?;
    let shown = shown.into_inner();
    assert!(shown.windows(2).all(|pair| pair[0] <= pair[1]));
    assert!(shown.iter().any(|fraction| (0.74..0.76).contains(fraction)));
    assert_eq!(shown.last(), Some(&1.0));
    Ok(())
}

#[test]
fn two_downloads_can_start_before_either_finishes() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let local = Store::new(directory.path().join("guest"))?;
    let keys = Builder::new(NOISE.parse()?).generate_keypair()?;
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let invite = format!("{}#{}", listener.local_addr()?, hex::encode(&keys.public));
    let host = std::thread::spawn(move || -> Result<()> {
        let connect = || Wire::connect(listener.accept()?.0, &keys.private, true);
        let mut join = connect()?;
        assert!(matches!(join.receive(MANIFEST_LIMIT)?, Request::Join { .. }));
        join.send(&Response::Joined("token".into()))?;
        let mut first = connect()?;
        let Request::Download { asset: a, .. } = first.receive(MANIFEST_LIMIT)? else { bail!("first download") };
        // A sequential guest would stall, keep the test bounded.
        listener.set_nonblocking(true)?;
        let until = Instant::now() + Duration::from_secs(4);
        let mut second = loop {
            match listener.accept() {
                Ok((stream, _)) => {
                    stream.set_nonblocking(false)?;
                    break Wire::connect(stream, &keys.private, true)?;
                }
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock && Instant::now() < until =>
                    std::thread::sleep(Duration::from_millis(10)),
                Err(error) => return Err(error.into()),
            }
        };
        let Request::Download { asset: b, .. } = second.receive(MANIFEST_LIMIT)? else { bail!("second download") };
        assert_ne!(a, b);
        for (mut wire, path) in [(first, a), (second, b)] {
            let info = Asset { path, size: 1, sha256: hex::encode(Sha256::digest(b"x")) };
            wire.send(&Response::Asset(info))?;
            wire.send_file(&b"x"[..], 1)?;
        }
        Ok(())
    });
    let guest = Guest::join(&invite, "1234", "Bob")?;
    let result = guest.sync_files(&local, &["media/a.mp4", "media/b.mp4"], None, &AtomicBool::new(false), &|_| {});
    host.join().unwrap()?;
    result
}

#[test]
fn a_download_survives_three_interruptions_and_arrives_whole() -> Result<()> {
    let (connections, arrived) = download_with_cuts(5, 3)?;
    assert!(arrived?, "Every byte is in its place");
    assert_eq!(connections, 4);
    Ok(())
}

#[test]
fn a_download_that_keeps_advancing_is_not_given_up() -> Result<()> {
    let (_, arrived) = download_with_cuts(7, 5)?;
    assert!(arrived.context("The download was given up while it advanced")?);
    Ok(())
}

#[test]
fn a_real_connect_refusal_during_resume_does_not_lose_the_download() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let (_host, guest, store, name) = media_room(dir.path(), 3 * CHUNK as u64)?;
    let mut unavailable = guest.clone();
    let reserved = TcpListener::bind("127.0.0.1:0")?;
    unavailable.addresses = vec![reserved.local_addr()?];
    drop(reserved);
    let mut file = tempfile::tempfile()?;
    let mut attempts = 0;
    download_media(
        || {
            attempts += 1;
            match attempts {
                1 => {
                    let mut wire = guest.connect_once()?;
                    wire.reader.socket = Box::new(Cut(wire.reader.socket.take(CHUNK as u64 + 4096)));
                    Ok(wire)
                }
                // The host's port is briefly closed during reconnection.
                2 => unavailable.connect_once(),
                _ => guest.connect_once(),
            }
        },
        &guest.token, &name, &mut file, &AtomicBool::new(false), &|_| {},
    )?;
    assert_eq!(attempts, 3);
    file.rewind()?;
    let (_, digest) = archive::copy_hash(&mut file, &mut std::io::sink())?;
    assert_eq!(digest, store.describe(&name)?.sha256);
    Ok(())
}

#[test]
fn a_reset_during_handshake_can_retry_but_a_sent_request_is_never_replayed() -> Result<()> {
    let keys = Builder::new(NOISE.parse()?).generate_keypair()?;
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let invite = format!("{}#{}", listener.local_addr()?, hex::encode(&keys.public));
    let host = std::thread::spawn(move || -> Result<()> {
        // The host drops the first connection before receiving the Join.
        let (mut first, _) = listener.accept()?;
        recv_frame(&mut first, &mut Vec::new())?;
        drop(first);
        let mut second = Wire::connect(listener.accept()?.0, &keys.private, true)?;
        ensure!(matches!(second.receive::<Request>(MANIFEST_LIMIT)?, Request::Join { .. }), "Expected Join");
        second.send(&Response::Joined("Bob".into()))?;
        let mut third = Wire::connect(listener.accept()?.0, &keys.private, true)?;
        // The reply to an edit is lost after it has already been handled.
        ensure!(matches!(third.receive::<Request>(MANIFEST_LIMIT)?, Request::Edit { .. }), "Expected edit");
        drop(third);
        let mut fourth = Wire::connect(listener.accept()?.0, &keys.private, true)?;
        ensure!(matches!(fourth.receive::<Request>(MANIFEST_LIMIT)?, Request::Poll { .. }), "Unexpected duplicate edit");
        fourth.send(&Response::Snapshot(None))
    });
    let guest = Guest::join(&invite, "code", "Bob")?;
    assert!(guest.edit(Edit::Chat("once".into())).is_err());
    assert!(guest.poll(0)?.is_none());
    host.join().expect("stand-in room")
}

#[test]
fn a_host_that_stays_unreachable_is_given_up_after_three_retries() -> Result<()> {
    let mut attempts = 0;
    let result = download_media(
        || {
            attempts += 1;
            Err(std::io::Error::from(std::io::ErrorKind::ConnectionRefused).into())
        },
        "",
        "media/a.mp4",
        &mut tempfile::tempfile()?,
        &AtomicBool::new(false),
        &|_| {},
    );
    assert!(transient_download(&result.unwrap_err()));
    assert_eq!(attempts, 4, "The first attempt and three retries");
    Ok(())
}

/// Downloads from a stand-in host that breaks off after the first frame of `content` and
/// answers the second connection with `answer`, followed by the rest of the frames it names.
fn resumed_from(content: &[u8], answer: impl Fn(&Asset) -> (Response, usize) + Send + 'static) -> Result<(Vec<u64>, Result<Vec<u8>>)> {
    let info = Asset { path: "media/a.mp4".into(), size: content.len() as u64, sha256: hex::encode(Sha256::digest(content)) };
    let offsets: Arc<Mutex<Vec<u64>>> = Arc::default();
    let (asked, content) = (offsets.clone(), content.to_vec());
    let (port, key) = stand_in(move |index, wire| {
        let Request::Download { offset, .. } = wire.receive(MANIFEST_LIMIT)? else { bail!("Expected a download") };
        lock(&asked).push(offset);
        if index == 0 {
            wire.send(&Response::Asset(info.clone()))?;
            return wire.writer.write(&content[..CHUNK]);
        }
        let (response, from) = answer(&info);
        wire.send(&response)?;
        for chunk in content[from..].chunks(CHUNK) {
            wire.writer.write(chunk)?;
        }
        Ok(())
    })?;
    let mut file = tempfile::tempfile()?;
    let result = download_media(
        || Wire::connect(TcpStream::connect(("127.0.0.1", port))?, &key, false),
        "token",
        "media/a.mp4",
        &mut file,
        &AtomicBool::new(false),
        &|_| {},
    )
    .and_then(|_| {
        file.rewind()?;
        let mut received = Vec::new();
        file.read_to_end(&mut received)?;
        Ok(received)
    });
    let offsets = lock(&offsets).clone();
    Ok((offsets, result))
}

#[test]
fn a_continuation_that_does_not_fit_the_first_part_is_refused() -> Result<()> {
    let content: Vec<u8> = (0..3 * CHUNK).map(|index| (index % 241) as u8).collect();
    let chunk = CHUNK as u64;
    // The host goes on somewhere else, or the file changed on the host meanwhile.
    type Answer = fn(&Asset) -> (Response, usize);
    let answers: [Answer; 3] = [
        |info| (Response::Resumed { asset: info.clone(), offset: 2 * CHUNK as u64 }, 2 * CHUNK),
        |info| (Response::Resumed { asset: Asset { sha256: "a".repeat(64), ..info.clone() }, offset: CHUNK as u64 }, CHUNK),
        |info| (Response::Resumed { asset: Asset { size: info.size + 1, ..info.clone() }, offset: CHUNK as u64 }, CHUNK),
    ];
    for answer in answers {
        let (offsets, result) = resumed_from(&content, answer)?;
        assert_eq!(offsets, [0, chunk], "The guest asked for the rest once");
        assert!(result.unwrap_err().to_string().contains("Unexpected media continuation"));
    }
    // A fitting continuation completes the file.
    let (offsets, result) = resumed_from(&content, |info| (Response::Resumed { asset: info.clone(), offset: CHUNK as u64 }, CHUNK))?;
    assert_eq!(offsets, [0, chunk]);
    assert_eq!(result?, content);
    // A host that knows no offsets sends everything again: the first part is not kept twice.
    let (_, result) = resumed_from(&content, |info| (Response::Asset(info.clone()), 0))?;
    assert_eq!(result?, content);
    Ok(())
}

#[test]
fn the_host_sends_the_rest_from_an_offset_and_refuses_offsets_past_the_end() -> Result<()> {
    let workspace = tempfile::tempdir()?;
    let store = Store::new(workspace.path().join("host"))?;
    let source = workspace.path().join("background.wav");
    let content: Vec<u8> = (0..100_000).map(|index| (index % 251) as u8).collect();
    std::fs::write(&source, &content)?;
    let name = store.add(&source, false)?;
    let info = store.describe(&name)?;
    let mut scene = Scene::new("Studio".into());
    scene.media.backing = Some(name.clone());
    let host = Host::start(0, "Alice".into(), scene, store)?;
    let guest = Guest::join(&host.invite("127.0.0.1"), &host.code, "Bob")?;
    for start in [1usize, 70_000, 99_999] {
        let mut wire = raw(&host)?;
        wire.send(&download(&guest, &name, start as u64))?;
        let Response::Resumed { asset, offset } = wire.response()? else { bail!("Expected a continuation") };
        assert_eq!((asset.path, asset.size, asset.sha256, offset), (info.path.clone(), info.size, info.sha256.clone(), start as u64));
        let mut received = Vec::new();
        while received.len() < content.len() - start {
            received.extend_from_slice(wire.reader.read()?);
        }
        assert_eq!(received, content[start..], "from {start}");
    }
    for start in [100_000, 100_001, u64::MAX] {
        let mut wire = raw(&host)?;
        wire.send(&download(&guest, &name, start))?;
        assert!(wire.response().unwrap_err().to_string().contains("Invalid media offset"), "{start}");
    }
    Ok(())
}

#[test]
fn guests_cannot_fetch_the_original_of_a_working_copy() -> Result<()> {
    let workspace = tempfile::tempdir()?;
    let store = Store::new(workspace.path().join("host"))?;
    let add = |name: &str, bytes: &[u8]| -> Result<String> {
        let path = workspace.path().join(name);
        std::fs::write(&path, bytes)?;
        store.add(&path, false)
    };
    let (copy, original) = (add("copy.mp4", b"working copy")?, add("original.mkv", b"original")?);
    let mut scene = Scene::new("Studio".into());
    scene.media.video = Some(copy.clone());
    scene.media.original_video = Some(original.clone());
    scene.media.original_video_name = Some("Private folder name.mkv".into());
    let host = Host::start(0, "Alice".into(), scene, store.clone())?;
    let guest = Guest::join(&host.invite("127.0.0.1"), &host.code, "Bob")?;
    for offset in [0, 3] {
        let mut wire = raw(&host)?;
        wire.send(&download(&guest, &original, offset))?;
        assert!(wire.response().unwrap_err().to_string().contains("unavailable to guests"));
    }
    assert!(guest.locate(&original).unwrap_err().to_string().contains("unavailable to guests"));
    let mut wire = raw(&host)?;
    wire.send(&Request::Sizes { token: guest.token.clone(), names: vec![original.clone()] })?;
    assert!(wire.response().unwrap_err().to_string().contains("unavailable to guests"));
    // The room's copy is served, and the scene does not even name the original.
    let snapshot = guest.poll(0)?.context("snapshot")?;
    assert_eq!((snapshot.scene.media.original_video.as_ref(), snapshot.scene.media.original_video_name.as_ref()), (None, None));
    let local = Store::new(workspace.path().join("guest"))?;
    guest.sync(&local, &snapshot.scene)?;
    assert_eq!(std::fs::read(local.path(&copy)?)?, b"working copy");
    Ok(())
}

/// How long `wire` waits for its first message.
fn first_answer(wire: &mut Wire) -> Result<Duration> {
    let asked = Instant::now();
    wire.reader.receive_bytes(MESSAGE_LIMIT)?;
    Ok(asked.elapsed())
}

#[test]
fn a_download_starts_without_reading_a_known_file_again() -> Result<()> {
    let workspace = tempfile::tempdir()?;
    let (host, guest, store, name) = media_room(workspace.path(), 64 * MB)?;
    // The host learns size and hash here, as before every download.
    guest.locate(&name)?;
    let started = Instant::now();
    store.describe(&name)?;
    let whole = started.elapsed();
    let mut wire = raw(&host)?;
    wire.send(&download(&guest, &name, 0))?;
    let answer = first_answer(&mut wire)?;
    assert!(answer < whole / 3, "The answer took {answer:?}, reading the whole file takes {whole:?}");
    Ok(())
}

#[test]
fn a_participant_answers_without_reading_the_whole_file_first() -> Result<()> {
    let workspace = tempfile::tempdir()?;
    let store = Store::new(workspace.path().into())?;
    let (name, file) = store.allocate("mp4", false)?;
    file.as_file().set_len(64 * MB)?;
    store.commit(&name, file)?;
    let server = PeerServer::start(store.clone())?;
    server.offer().share(&store, vec![name.clone()]);
    let started = Instant::now();
    store.describe(&name)?;
    let whole = started.elapsed();
    let mut wire = Wire::connect(TcpStream::connect(("127.0.0.1", server.port))?, &hex::decode(&server.public_key)?, false)?;
    wire.send(&PeerRequest::Fetch { asset: name })?;
    let answer = first_answer(&mut wire)?;
    assert!(answer < whole / 3, "The answer took {answer:?}, reading the whole file takes {whole:?}");
    Ok(())
}

#[test]
fn a_file_that_changed_is_read_again() -> Result<()> {
    let workspace = tempfile::tempdir()?;
    let store = Store::new(workspace.path().into())?;
    let (name, file) = store.allocate("mp4", false)?;
    store.commit(&name, file)?;
    let path = store.path(&name)?;
    // The same size every time, written right after the file was described.
    for round in 0..20u8 {
        std::fs::write(&path, [round; 4096])?;
        for _ in 0..2 {
            assert_eq!(describe_once(&store, &name)?.sha256, hex::encode(Sha256::digest([round; 4096])), "round {round}");
        }
    }
    std::fs::remove_file(&path)?;
    assert!(describe_once(&store, &name).is_err());
    Ok(())
}

#[test]
fn requests_at_the_same_time_share_one_reading() -> Result<()> {
    let workspace = tempfile::tempdir()?;
    let store = Store::new(workspace.path().into())?;
    let (name, file) = store.allocate("mp4", false)?;
    file.as_file().set_len(32 * MB)?;
    store.commit(&name, file)?;
    let started = Instant::now();
    let expected = store.describe(&name)?;
    let whole = started.elapsed();
    let started = Instant::now();
    std::thread::scope(|scope| {
        let asking: Vec<_> = (0..16).map(|_| scope.spawn(|| describe_once(&store, &name))).collect();
        for asked in asking {
            assert_eq!(asked.join().expect("request")?.sha256, expected.sha256);
        }
        anyhow::Ok(())
    })?;
    assert!(started.elapsed() < whole * 5, "{:?} for all, {whole:?} for one", started.elapsed());
    Ok(())
}

/// Reads a started download until it ends; `partial` counts the bytes received.
fn read_on(wire: &mut Wire, info: &Asset, partial: &mut PartialFile) -> Result<()> {
    wire.reader.receive_remaining(&mut std::io::sink(), info, partial, &|_| Ok(()))
}

/// Whether waiting for the other side ran out of time: it neither sent more nor hung up.
fn stalled(error: &anyhow::Error) -> bool {
    use std::io::ErrorKind::{TimedOut, WouldBlock};
    error.downcast_ref::<std::io::Error>().is_some_and(|error| matches!(error.kind(), TimedOut | WouldBlock))
}

/// Starts downloading 24 MB, runs `then` after the first part, and expects the host to end
/// the transfer before the rest has come.
fn transfer_ends_when(then: impl FnOnce(Host, &Guest) -> Result<Option<Host>>) -> Result<()> {
    let workspace = tempfile::tempdir()?;
    let (host, guest, _, name) = media_room(workspace.path(), 24 * MB)?;
    let mut wire = raw(&host)?;
    wire.send(&download(&guest, &name, 0))?;
    let Response::Asset(info) = wire.response()? else { bail!("Expected the file") };
    let mut partial = PartialFile::default();
    let first = wire.reader.receive_remaining(&mut std::io::sink(), &info, &mut partial, &|done| {
        ensure!(done < MB, "enough for now");
        Ok(())
    });
    assert_eq!(first.unwrap_err().to_string(), "enough for now");
    let _host = then(host, &guest)?;
    let rest = read_on(&mut wire, &info, &mut partial);
    assert!(partial.done < info.size, "All {} bytes were still sent", partial.done);
    let error = rest.unwrap_err();
    assert!(!stalled(&error), "The transfer stalled instead of ending: {error:#}");
    Ok(())
}

#[test]
fn closing_the_room_ends_media_transfers() -> Result<()> {
    transfer_ends_when(|host, _| {
        drop(host);
        Ok(None)
    })
}

#[test]
fn removing_a_guest_ends_their_media_transfer() -> Result<()> {
    transfer_ends_when(|host, _| {
        host.apply(Edit::DisconnectParticipant("Bob".into()))?;
        Ok(Some(host))
    })
}

#[test]
fn a_participant_shares_only_what_was_offered_and_stops_halfway_when_sharing_ends() -> Result<()> {
    let workspace = tempfile::tempdir()?;
    let store = Store::new(workspace.path().into())?;
    let mut names = Vec::new();
    for _ in 0..2 {
        let (name, file) = store.allocate("mp4", false)?;
        file.as_file().set_len(24 * MB)?;
        store.commit(&name, file)?;
        names.push(name);
    }
    let [offered, private] = names.as_slice() else { bail!("two files") };
    let server = PeerServer::start(store.clone())?;
    // Files of the scene that are not on this disk yet are left out of the offer.
    let info = server.offer().share(&store, vec![offered.clone(), "media/not-here.mp4".into(), "../outside.mp4".into()]);
    assert_eq!((info.port, &info.key, info.have.as_slice()), (server.port, &server.public_key, std::slice::from_ref(offered)));
    assert_eq!(server.info(), info);
    let ask = |asset: &str| -> Result<Wire> {
        let mut wire = Wire::connect(TcpStream::connect(("127.0.0.1", server.port))?, &hex::decode(&server.public_key)?, false)?;
        wire.send(&PeerRequest::Fetch { asset: asset.into() })?;
        Ok(wire)
    };
    for asset in [private.as_str(), "media/not-here.mp4", "../outside.mp4"] {
        let error = ask(asset)?.response().unwrap_err();
        assert!(!stalled(&error), "{asset} is refused at once: {error:#}");
    }
    let mut wire = ask(offered)?;
    let Response::Asset(described) = wire.response()? else { bail!("Expected the file") };
    let mut partial = PartialFile::default();
    let mut frame = vec![0; CHUNK];
    let count = wire.reader.read()?.len();
    frame.truncate(count);
    partial.done += count as u64;
    partial.hash.update(&frame);
    // A later offer without the file refuses new requests.
    server.set_shared(BTreeSet::new());
    let error = ask(offered)?.response().unwrap_err();
    assert!(!stalled(&error), "{error:#}");
    drop(server);
    let rest = read_on(&mut wire, &described, &mut partial);
    assert!(partial.done < described.size, "The transfer under way ended");
    let error = rest.unwrap_err();
    assert!(!stalled(&error), "The transfer stalled instead of ending: {error:#}");
    Ok(())
}

/// A room with one file that a slow participant offers: it sends 1 KB every 50 ms.
fn slow_peer(workspace: &std::path::Path, chunks: usize) -> Result<(Host, Guest, Scene, Arc<AtomicUsize>)> {
    let (host, guest, store, name) = media_room(workspace, chunks as u64 * 1024)?;
    let info = store.describe(&name)?;
    let sent = Arc::new(AtomicUsize::new(0));
    let counter = sent.clone();
    let (port, key) = stand_in(move |_, wire| {
        wire.receive::<PeerRequest>(64 * 1024)?;
        wire.send(&Response::Asset(info.clone()))?;
        for _ in 0..chunks {
            wire.writer.write(&[0; 1024])?;
            counter.fetch_add(1, Ordering::Relaxed);
            std::thread::sleep(Duration::from_millis(50));
        }
        Ok(())
    })?;
    let cid = Guest::join(&host.invite("127.0.0.1"), &host.code, "Cid")?;
    cid.set_peer_sharing(true);
    cid.poll_peer(0, None, None, None, Some(PeerInfo { port, key: hex::encode(key), have: vec![name] }))?;
    guest.set_peer_sharing(true);
    let scene = guest.poll(0)?.context("snapshot")?.scene;
    Ok((host, guest, scene, sent))
}

#[test]
fn cancelling_ends_a_download_from_another_participant() -> Result<()> {
    let workspace = tempfile::tempdir()?;
    let (_host, guest, scene, sent) = slow_peer(workspace.path(), 60)?;
    let local = Store::new(workspace.path().join("guest"))?;
    let cancel = Arc::new(AtomicBool::new(false));
    let worker = {
        let (local, cancel) = (local.clone(), cancel.clone());
        std::thread::spawn(move || guest.sync_media(&local, &scene, None, &cancel, &|_| {}))
    };
    let deadline = Instant::now() + Duration::from_secs(5);
    while sent.load(Ordering::Relaxed) < 5 {
        ensure!(Instant::now() < deadline, "The participant was never asked");
        std::thread::sleep(Duration::from_millis(5));
    }
    cancel.store(true, Ordering::Relaxed);
    let cancelled = Instant::now();
    let result = worker.join().expect("download");
    let took = cancelled.elapsed();
    assert!(took < Duration::from_secs(1), "The transfer went on for {took:?} after it was cancelled");
    assert!(result.is_err());
    Ok(())
}

#[test]
fn a_download_from_another_participant_reports_its_progress() -> Result<()> {
    let workspace = tempfile::tempdir()?;
    let (_host, guest, scene, _) = slow_peer(workspace.path(), 20)?;
    let shown = std::cell::RefCell::new(Vec::new());
    guest.sync_media(&Store::new(workspace.path().join("guest"))?, &scene, None, &AtomicBool::new(false), &|fraction| shown.borrow_mut().push(fraction))?;
    assert_eq!(guest.peer_downloads(), 1, "The file came from the participant");
    let shown = shown.into_inner();
    assert_eq!(shown.last(), Some(&1.0));
    assert!(shown.iter().any(|fraction| (0.1..0.9).contains(fraction)), "Shown: {shown:?}");
    Ok(())
}

#[test]
fn a_host_of_an_earlier_version_gets_a_large_recording_at_its_rate() -> Result<()> {
    let workspace = tempfile::tempdir()?;
    let local = Store::new(workspace.path().into())?;
    let (name, mut temp) = local.allocate("wav", true)?;
    {
        let spec = hound::WavSpec { channels: 1, sample_rate: 96_000, bits_per_sample: 16, sample_format: hound::SampleFormat::Int };
        let mut writer = hound::WavWriter::new(temp.as_file_mut(), spec)?;
        for index in 0..48_000 {
            writer.write_sample(((f64::from(index) * 440.0 * std::f64::consts::TAU / 96_000.0).sin() * 16_000.0) as i16)?;
        }
        writer.finalize()?;
    }
    local.commit(&name, temp)?;
    let original = local.describe(&name)?;
    let limit = original.size - 1;
    let received: Arc<Mutex<Vec<Vec<u8>>>> = Arc::default();
    let stored = received.clone();
    let (port, key) = stand_in(move |_, wire| {
        match wire.receive(MANIFEST_LIMIT)? {
            Request::Join { .. } => wire.send(&Response::Joined("token".into())),
            Request::Record { asset, .. } if asset.size > limit => wire.send(&Response::Failed { message: Error::InvalidTake.to_string(), error: Error::InvalidTake }),
            Request::Record { asset, .. } => {
                wire.send(&Response::Ready)?;
                let mut bytes = Vec::new();
                wire.receive_file(&mut bytes, &asset)?;
                lock(&stored).push(bytes);
                wire.send(&Response::Ok)
            }
            _ => bail!("Unexpected request"),
        }
    })?;
    let guest = Guest::join(&format!("127.0.0.1:{port}#{}", hex::encode(key)), "code", "Bob")?;
    let send = |earlier: u64| {
        guest.send_recording(&local, &name, earlier, |asset| Request::Record {
            token: "token".into(),
            target: None,
            line: 1,
            previous: None,
            take: Box::default(),
            asset,
        })
    };
    // A refusal for another reason than its size is final.
    assert_eq!(Error::find(&send(original.size).unwrap_err()), Some(&Error::InvalidTake));
    assert!(lock(&received).is_empty());
    send(limit)?;
    let bytes = lock(&received).pop().context("The recording")?;
    let mut wav = hound::WavReader::new(bytes.as_slice())?;
    assert_eq!((wav.spec().sample_rate, wav.duration()), (48_000, 24_000), "Half a second, as recorded");
    for (index, sample) in wav.samples::<i16>().enumerate().skip(1_000).take(22_000) {
        let expected = (index as f64 * 440.0 * std::f64::consts::TAU / 48_000.0).sin() * 16_000.0;
        assert!((f64::from(sample?) - expected).abs() < 40.0, "sample {index}");
    }
    let left = std::fs::read_dir(local.root().join("recordings"))?.count();
    assert_eq!(left, 1, "The converted copy is gone");
    Ok(())
}

#[test]
fn guests_cannot_make_the_room_keep_long_texts() -> Result<()> {
    let workspace = tempfile::tempdir()?;
    let (host, guest, local) = claimed_room(workspace.path())?;
    let long = "x".repeat(100_000);
    let join = Request::Join { version: PROTOCOL, code: host.code.clone(), author: "Eve".into(), device: long.clone(), include_scene: true };
    let mut wire = raw(&host)?;
    wire.send(&join)?;
    assert!(wire.response().is_err());
    assert!(guest.edit_once(Edit::Chat("Hello".into()), long.clone()).is_err());
    assert!(host.snapshot().chat.iter().all(|message| message.text != "Hello"));
    guest.upload(&local, 1, None, Take { asset: Some(wav(&local)?), ..Take::default() })?;
    let before = host.snapshot().scene.lines[0].clone();
    let mut changed = before.clone();
    changed.take.excluded_role_effect_ids = vec![long];
    assert!(guest.edit(Edit::UpdateLine { expected: before.clone(), line: changed.clone() }).is_err());
    assert!(guest.edit(Edit::UpdateLines(vec![(before.clone(), changed.clone())])).is_err());
    assert_eq!(host.snapshot().scene.lines[0], before);
    // As the studio writes them.
    changed.take.excluded_role_effect_ids = vec![Uuid::new_v4().to_string(); 16];
    guest.edit(Edit::UpdateLine { expected: before, line: changed })?;
    Ok(())
}

/// Counts what is written to it, and fails once nobody else looks at the count.
#[derive(Clone, Default)]
struct Counter(Arc<AtomicU64>);

impl Write for Counter {
    fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
        if Arc::strong_count(&self.0) == 1 {
            return Err(std::io::ErrorKind::BrokenPipe.into());
        }
        self.0.fetch_add(data.len() as u64, Ordering::Relaxed);
        Ok(data.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// The upload limit is one for the whole process and would slow the transfers of other
/// tests: runs the test `name` again, alone in a process of its own. True in that process.
fn alone(name: &str) -> Result<bool> {
    const CHILD: &str = "DUBLINE_TEST_UPLOAD_LIMIT";
    if std::env::var_os(CHILD).is_some() {
        return Ok(true);
    }
    let mut command = std::process::Command::new(std::env::current_exe()?);
    command
        .args(["--exact", &format!("room::transfer_tests::{name}"), "--include-ignored", "--nocapture"])
        .env(CHILD, "1")
        .stdin(std::process::Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000);
    }
    let output = command.output()?;
    let text = String::from_utf8_lossy(&output.stdout);
    ensure!(output.status.success() && text.contains("1 passed"), "{text}{}", String::from_utf8_lossy(&output.stderr));
    Ok(false)
}

#[test]
fn the_upload_limit_holds_the_average_speed() -> Result<()> {
    if !alone("the_upload_limit_holds_the_average_speed")? {
        return Ok(());
    }
    let send = |size: u64| -> Result<Duration> {
        let (mut wire, _other) = connected()?;
        let counter = Counter::default();
        wire.writer.socket = Box::new(counter.clone());
        let started = Instant::now();
        wire.send_file(std::io::repeat(7), size)?;
        assert!(counter.0.load(Ordering::Relaxed) >= size);
        Ok(started.elapsed())
    };
    // 1 MB at 2 MB a second takes half a second, and not much longer.
    set_upload_limit(2);
    let limited = send(MB)?;
    assert!(limited >= Duration::from_millis(490), "{limited:?}");
    assert!(limited < Duration::from_millis(1500), "{limited:?}");
    Ok(())
}

#[test]
fn a_lower_upload_limit_does_not_freeze_a_running_transfer() -> Result<()> {
    if !alone("a_lower_upload_limit_does_not_freeze_a_running_transfer")? {
        return Ok(());
    }
    let (mut wire, _other) = connected()?;
    let counter = Counter::default();
    wire.writer.socket = Box::new(counter.clone());
    std::thread::spawn(move || wire.send_file(std::io::repeat(7), 1 << 40));
    let deadline = Instant::now() + Duration::from_secs(20);
    while counter.0.load(Ordering::Relaxed) < 24 * MB {
        ensure!(Instant::now() < deadline, "The transfer never started");
        std::thread::sleep(Duration::from_millis(5));
    }
    set_upload_limit(1);
    // The block under way when the limit changed still goes out.
    std::thread::sleep(Duration::from_millis(200));
    let before = counter.0.load(Ordering::Relaxed);
    std::thread::sleep(Duration::from_millis(1500));
    let moved = counter.0.load(Ordering::Relaxed) - before;
    assert!(moved > 0, "Nothing was sent for a second and a half after the limit changed");
    Ok(())
}

/// A room with a Free scene of one track, and the guest who holds it.
fn free_room(workspace: &std::path::Path) -> Result<(Host, Guest, Store)> {
    let (host, guest, local) = claimed_room(workspace)?;
    let mut scene = Scene::with_kind("Free".into(), SceneKind::Free);
    let mut track = FreeTrack::new("a".into(), "A".into());
    track.claimed_by = Some("Bob".into());
    scene.tracks.push(track);
    host.replace(scene, vec![])?;
    guest.poll(0)?;
    Ok((host, guest, local))
}

fn clip(asset: &str, duration: f64) -> Clip {
    crate::free::recorded_clip("a", asset.into(), duration, 0.0, "Bob", Some(Uuid::new_v4().to_string()), None)
}

fn stored_recordings(host: &Host) -> Result<usize> {
    let folder = lock(&host.store).root().join("recordings");
    Ok(std::fs::read_dir(folder)?.count())
}

#[test]
fn malformed_free_recordings_are_refused_and_leave_nothing_behind() -> Result<()> {
    let workspace = tempfile::tempdir()?;
    let (host, guest, local) = free_room(workspace.path())?;
    let name = wav(&local)?;
    let asset = local.describe(&name)?;
    let target = Some(lock(&guest.target).clone());
    let record = |asset: Asset| Request::RecordClip { token: guest.token.clone(), target: target.clone(), clip: Box::new(clip(&name, 0.1)), asset };
    for bad in [
        Asset { path: "media/take.wav".into(), ..asset.clone() },
        Asset { path: "recordings/take.mp3".into(), ..asset.clone() },
        Asset { path: "recordings/../take.wav".into(), ..asset.clone() },
        Asset { size: crate::free::MAX_RECORDING_BYTES + 1, ..asset.clone() },
        Asset { size: 0, ..asset.clone() },
        Asset { sha256: "A".repeat(64), ..asset.clone() },
    ] {
        let mut wire = raw(&host)?;
        wire.send(&record(bad.clone()))?;
        assert_eq!(Error::find(&wire.response().unwrap_err()), Some(&Error::InvalidTake), "{bad:?}");
    }
    // Other bytes than the declared hash.
    let mut wire = raw(&host)?;
    wire.send(&record(Asset { sha256: "a".repeat(64), ..asset.clone() }))?;
    assert!(matches!(wire.response()?, Response::Ready));
    wire.send_file(File::open(local.path(&name)?)?, asset.size)?;
    assert!(wire.response().unwrap_err().to_string().contains("hash"));
    // A second longer than a Free recording may be, at a rate that keeps the file small.
    let (long, mut temp) = local.allocate("wav", true)?;
    {
        let spec = hound::WavSpec { channels: 1, sample_rate: 8_000, bits_per_sample: 16, sample_format: hound::SampleFormat::Int };
        hound::WavWriter::new(temp.as_file_mut(), spec)?.finalize()?;
        let samples = (crate::free::MAX_RECORDING as u32 + 2) * 8_000;
        set_wav_length(temp.as_file_mut(), samples * 2)?;
        temp.as_file().set_len(44 + u64::from(samples) * 2)?;
    }
    local.commit(&long, temp)?;
    assert_eq!(Error::find(&guest.upload_clip(&local, clip(&long, 0.1)).unwrap_err()), Some(&Error::InvalidTake));
    assert!(host.snapshot().scene.clips.is_empty());
    assert_eq!(stored_recordings(&host)?, 0);
    // A clip that claims more than its file holds is cut to the file.
    guest.upload_clip(&local, clip(&name, 30.0))?;
    let placed = host.snapshot().scene.clips.remove(0);
    assert_eq!((placed.duration, placed.source_in, placed.source_out), (0.1, 0.0, 0.1));
    // One that starts behind the end of the file has nothing to play.
    let behind = Clip { source_in: 5.0, start: 50.0, ..clip(&name, 30.0) };
    assert!(guest.upload_clip(&local, behind).is_err());
    assert_eq!((host.snapshot().scene.clips.len(), stored_recordings(&host)?), (1, 1));
    Ok(())
}

/// Writes `data` as the length of the sound into the header of a mono 16-bit WAV file.
fn set_wav_length(file: &mut File, data: u32) -> Result<()> {
    file.seek(std::io::SeekFrom::Start(4))?;
    file.write_all(&(data + 36).to_le_bytes())?;
    file.seek(std::io::SeekFrom::Start(40))?;
    file.write_all(&data.to_le_bytes())?;
    Ok(())
}

#[test]
fn a_free_recording_the_host_cannot_save_leaves_no_file_and_arrives_later() -> Result<()> {
    let workspace = tempfile::tempdir()?;
    let (host, guest, local) = free_room(workspace.path())?;
    let first = clip(&wav(&local)?, 0.1);
    guest.upload_clip(&local, first)?;
    let before = host.snapshot();
    host.set_saver(Some(Arc::new(|_, _| bail!("Disk full"))));
    let second = Clip { start: 5.0, ..clip(&wav(&local)?, 0.1) };
    assert!(guest.upload_clip(&local, second.clone()).unwrap_err().to_string().contains("Disk full"));
    assert_eq!(host.snapshot().scene, before.scene);
    assert_eq!(stored_recordings(&host)?, 1, "Only the first recording is stored");
    host.set_saver(None);
    guest.upload_clip(&local, second)?;
    assert_eq!((host.snapshot().scene.clips.len(), stored_recordings(&host)?), (2, 2));
    Ok(())
}

#[test]
fn a_failed_upload_deletes_its_own_file_but_never_one_the_scene_uses() -> Result<()> {
    let workspace = tempfile::tempdir()?;
    let store = Store::new(workspace.path().into())?;
    let mut scene = Scene::new("Studio".into());
    scene.roles.push("Narrator".into());
    scene.lines.push(Line { id: 1, character: "Narrator".into(), start: 1.0, end: 2.0, ..Line::default() });
    let mut room = State::new("Alice".into(), scene, Vec::new());
    let (unused, temp) = store.allocate("wav", true)?;
    assert!(commit_upload(&store, &unused, temp, &mut room, |_| bail!("Refused")).is_err());
    assert!(!store.path(&unused)?.exists());
    // The room already refers to the file when the job fails.
    let (used, temp) = store.allocate("wav", true)?;
    let result = commit_upload(&store, &used, temp, &mut room, |room| {
        room.scene.lines[0].take = Take { asset: Some(used.clone()), id: Some("t".into()), ..Take::default() };
        bail!("Failed after the change")
    });
    assert!(result.is_err() && store.path(&used)?.is_file());
    // An existing file is neither overwritten nor deleted.
    std::fs::write(store.path(&used)?, b"recording")?;
    let (_, temp) = store.allocate("wav", true)?;
    assert!(commit_upload(&store, &used, temp, &mut room, |_| Ok(())).is_err());
    assert_eq!(std::fs::read(store.path(&used)?)?, b"recording");
    Ok(())
}

#[test]
fn a_changed_or_repeated_frame_ends_the_conversation() -> Result<()> {
    let (mut sender, mut receiver) = connected()?;
    sender.writer.write(b"one")?;
    assert_eq!(receiver.reader.read()?, b"one");
    // The same frame again, as someone who recorded the connection would send it.
    let recorded = sender.writer.encrypted[..3 + 16].to_vec();
    send_frame(&mut *sender.writer.socket, &recorded)?;
    assert!(receiver.reader.read().unwrap_err().is::<snow::Error>(), "It does not decrypt again");

    let (mut sender, mut receiver) = connected()?;
    let mut frame = vec![0; 64];
    let count = sender.writer.noise.write_message(0, b"one", &mut frame)?;
    frame[0] ^= 1;
    send_frame(&mut *sender.writer.socket, &frame[..count])?;
    assert!(receiver.reader.read().unwrap_err().is::<snow::Error>(), "It does not decrypt");

    // A room refuses such a guest and ends the connection.
    let workspace = tempfile::tempdir()?;
    let (host, _, _) = claimed_room(workspace.path())?;
    let mut wire = raw(&host)?;
    let count = wire.writer.noise.write_message(0, &4u32.to_be_bytes(), &mut frame)?;
    frame[count - 1] ^= 1;
    send_frame(&mut *wire.writer.socket, &frame[..count])?;
    let refused = wire.response().unwrap_err();
    assert!(matches!(Error::find(&refused), Some(Error::Other(_))), "The host says why: {refused:#}");
    let end = wire.reader.read().unwrap_err();
    assert!(!stalled(&end), "The connection is still open: {end:#}");
    Ok(())
}

#[test]
fn a_guest_with_another_hosts_key_does_not_get_in() -> Result<()> {
    let workspace = tempfile::tempdir()?;
    let (host, _, _) = claimed_room(workspace.path())?;
    let other = Builder::new(NOISE.parse()?).generate_keypair()?;
    let invite = format!("127.0.0.1:{}#{}", host.port, hex::encode(&other.public));
    let started = Instant::now();
    assert!(Guest::join(&invite, &host.code, "Eve").is_err());
    assert!(started.elapsed() < ROOM_TIMEOUT - Duration::from_secs(2), "The refusal does not wait for a timeout");
    assert_eq!(host.snapshot().participants, ["Alice", "Bob"]);
    Ok(())
}

#[test]
fn a_participant_may_pause_while_sending_a_file() -> Result<()> {
    let content = vec![3u8; 2 * CHUNK];
    let info = Asset { path: "media/a.mp4".into(), size: content.len() as u64, sha256: hex::encode(Sha256::digest(&content)) };
    let described = info.clone();
    let (port, key) = stand_in(move |_, wire| {
        wire.receive::<PeerRequest>(64 * 1024)?;
        wire.send(&Response::Asset(described.clone()))?;
        wire.writer.write(&content[..CHUNK])?;
        std::thread::sleep(PEER_ANSWER + Duration::from_secs(1));
        wire.writer.write(&content[CHUNK..])
    })?;
    let hint = PeerHint { name: "Cid".into(), address: format!("127.0.0.1:{port}"), key: hex::encode(key) };
    let mut file = tempfile::tempfile()?;
    fetch_from_peer(&hint, &info, &mut file, &|_| Ok(()))?;
    assert_eq!(file.metadata()?.len(), info.size);
    Ok(())
}

#[test]
fn presence_outside_its_limits_is_refused() {
    let mut scene = Scene::new("Studio".into());
    scene.roles = vec!["Hero".into()];
    let mut free = Scene::with_kind("Free".into(), SceneKind::Free);
    free.tracks.push(FreeTrack::new("a".into(), "A".into()));
    let ids = |count: u64| (0..count).collect::<Vec<_>>();
    let accepted = [
        Presence::default(),
        Presence { selection: ids(2_000), editing: ids(2_000), clips: vec!["c".repeat(64); 2_000], ..Presence::default() },
    ];
    for presence in accepted {
        assert!(presence.valid(&scene));
    }
    for reason in ["recording", "pending", "draft", "gesture", "upload"] {
        assert!(Presence { busy: Some(reason.into()), ..Presence::default() }.valid(&scene), "{reason}");
    }
    let refused = [
        Presence { selection: ids(2_001), ..Presence::default() },
        Presence { editing: ids(2_001), ..Presence::default() },
        Presence { clips: vec!["c".into(); 2_001], ..Presence::default() },
        Presence { clips: vec!["c".repeat(65)], ..Presence::default() },
        Presence { busy: Some("asleep".into()), ..Presence::default() },
        Presence { busy: Some(String::new()), ..Presence::default() },
    ];
    for presence in refused {
        assert!(!presence.valid(&scene), "{presence:?}");
    }
    let at = |time: f64, y: f32, row_type: &str, row_key: &str| Presence {
        cursor: Some(Cursor { time, row_type: row_type.into(), row_key: row_key.into(), y }),
        ..Presence::default()
    };
    for (time, y) in [(0.0, 0.0), (43_200.0, 1.0)] {
        assert!(at(time, y, "ruler", "ruler").valid(&scene), "{time} {y}");
    }
    for (time, y) in [(-0.1, 0.5), (43_200.1, 0.5), (f64::NAN, 0.5), (f64::INFINITY, 0.5), (1.0, -0.1), (1.0, 1.1), (1.0, f32::NAN)] {
        assert!(!at(time, y, "ruler", "ruler").valid(&scene), "{time} {y}");
    }
    // Rows that exist, and the same names as another kind of row.
    for (row_type, row_key) in [("role", "Hero"), ("audio", "original"), ("audio", "backing"), ("audio", "dub")] {
        assert!(at(1.0, 0.5, row_type, row_key).valid(&scene), "{row_type} {row_key}");
    }
    for (row_type, row_key) in [("role", "Nobody"), ("role", "original"), ("audio", "Hero"), ("ruler", "Hero"), ("track", "a"), ("line", "1"), ("", "")] {
        assert!(!at(1.0, 0.5, row_type, row_key).valid(&scene), "{row_type} {row_key}");
    }
    assert!(at(1.0, 0.5, "track", "a").valid(&free) && !at(1.0, 0.5, "track", "b").valid(&free));
}
