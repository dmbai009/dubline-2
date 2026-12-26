#[test]
fn dev15_audit_recheck_mix() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let [mut a, mut b] = room(dir.path(), SceneKind::Dub, true, false)?;
    let file = b
        .store
        .path(b.scene.lines[0].take.asset.as_deref().unwrap())?;
    let mut bytes = fs::read(&file)?;
    assert_eq!(&bytes[36..40], b"data");
    bytes[44..].fill(0);
    fs::write(&file, bytes)?;
    let guest = &b.session.joined().unwrap().guest;
    let snapshot = guest.poll(0)?.context("guest snapshot")?;
    guest.sync_on_join(
        &b.store,
        &snapshot,
        &std::sync::atomic::AtomicBool::new(false),
        &|_| {},
    )?;
    let mut got = Vec::new();
    for app in [&mut a, &mut b] {
        let path = dir.path().join(format!("{}.wav", app.prefs.name));
        app.export_media_to(path.clone(), None, false, false, false);
        finish(app)?;
        got.push(voices(&samples(&path)?));
    }
    eprintln!("exported voices host / guest = {got:?}");
    assert_eq!(got, vec![(true, true), (true, true)]);
    Ok(())
}

#[test]
fn dev15_audit_cleanup_after_export() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let [mut a, _b] = room(dir.path(), SceneKind::Dub, true, false)?;
    let path = a.store.root().join("media/my-final-mix.wav");
    a.export_media_to(path.clone(), None, false, false, false);
    finish(&mut a)?;
    assert_eq!(voices(&samples(&path)?), (true, true));
    fs::File::options()
        .write(true)
        .open(&path)?
        .set_modified(std::time::SystemTime::now() - Duration::from_secs(1200))?;
    let removed = crate::workspace::collect_garbage(&a.store, &a.library, &a.active_media(), 0)?;
    assert!(path.is_file(), "export gone, removed {removed}");
    Ok(())
}

#[test]
fn dev15_audit_auto_cleanup() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let [mut a, _b] = room(dir.path(), SceneKind::Dub, true, false)?;
    a.prefs.cache_gb = 0.25;
    let path = a.store.root().join("media/my-final-mix.wav");
    a.export_media_to(path.clone(), None, false, false, false);
    finish(&mut a)?;
    assert_eq!(voices(&samples(&path)?), (true, true));
    let now = std::time::SystemTime::now();
    fs::File::options()
        .write(true)
        .open(&path)?
        .set_modified(now - Duration::from_secs(1200))?;
    let other = a
        .store
        .root()
        .join("media")
        .join(format!("{}.mp4", uuid::Uuid::new_v4()));
    let placeholder = fs::File::create(&other)?;
    placeholder.set_len(1 << 28)?;
    placeholder.set_modified(now - Duration::from_secs(900))?;
    drop(placeholder);
    a.collect_garbage();
    let deadline = Instant::now() + Duration::from_secs(15);
    while !matches!(a.queue.recv_deadline(deadline)?, Event::Garbage) {}
    assert!(other.exists());
    assert!(path.is_file(), "export gone after automatic trimming");
    Ok(())
}
