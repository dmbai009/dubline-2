#[cfg(test)]
mod dev15_audit {
    use super::reliability_tests::{queue_take, scene, studio, wait};
    use super::*;
    use crate::room::Host;

    fn two_uploads(first_bytes: Option<&[u8]>) -> Result<()> {
        let dir = tempfile::tempdir()?;
        let host = Host::start(
            0,
            "Alice".into(),
            scene(),
            Store::new(dir.path().join("host"))?,
        )?;
        let invite = host.invite("127.0.0.1");
        let guest = Guest::join(&invite, &host.code, "Bob")?;
        guest.edit(Edit::ClaimRole {
            role: "Narrator".into(),
            release: false,
        })?;
        let mut app = studio(&dir.path().join("guest"))?;
        app.session = Session::Joined(Box::new(GuestSession::new(guest)));
        app.invite_input = invite;
        let first = queue_take(&mut app, 1)?;
        let second = queue_take(&mut app, 2)?;
        let path = app.store.path(
            app.pending
                .get(&first)
                .unwrap()
                .take
                .asset
                .as_deref()
                .unwrap(),
        )?;
        match first_bytes {
            Some(bytes) => fs::write(path, bytes)?,
            None => fs::rename(&path, path.with_extension("backup"))?,
        }
        for _ in 0..6 {
            app.send_pending(true);
            wait(&mut app, |app| app.upload_in_flight.is_none());
        }
        eprintln!(
            "bytes={:?} failures={} held={:?} second_pending={}",
            first_bytes.map(|b| b.len()),
            app.upload_failures,
            app.pending.get(&first).map(|item| &item.held),
            app.pending.get(&second).is_some()
        );
        assert_eq!(
            host.snapshot().scene.lines[1].take.upload_id.as_deref(),
            Some(second.as_str())
        );
        Ok(())
    }
    #[test]
    fn missing_head() -> Result<()> {
        two_uploads(None)
    }
    #[test]
    fn empty_head() -> Result<()> {
        two_uploads(Some(b""))
    }
    #[test]
    fn damaged_head() -> Result<()> {
        two_uploads(Some(b"RIFF bad recording"))
    }
}

#[cfg(test)]
mod dev15_audit_free {
    use super::reliability_tests::{recording, studio, wait};
    use super::*;
    use crate::room::Host;

    #[test]
    fn empty_free_clip_first() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let mut room = Scene::with_kind("Free".into(), SceneKind::Free);
        room.tracks = vec![model::FreeTrack::new("a".into(), "A".into())];
        let host = Host::start(
            0,
            "Alice".into(),
            room,
            Store::new(dir.path().join("host"))?,
        )?;
        let invite = host.invite("127.0.0.1");
        let guest = Guest::join(&invite, &host.code, "Bob")?;
        let mut app = studio(&dir.path().join("guest"))?;
        app.session = Session::Joined(Box::new(GuestSession::new(guest)));
        app.invite_input = invite;
        let mut ids = vec![];
        for at in [1.0, 3.0] {
            let asset = recording(&app.store)?;
            if at == 1.0 {
                fs::write(app.store.path(&asset)?, b"")?;
            }
            let id = Uuid::new_v4().to_string();
            let clip = free::recorded_clip("a", asset, 0.1, at, "Bob", Some(id.clone()), None);
            let entry = app.pending_clip_entry(clip, Take::default(), None);
            app.pending.push(entry, None)?;
            ids.push(id);
        }
        for _ in 0..6 {
            app.send_pending(true);
            wait(&mut app, |app| app.upload_in_flight.is_none());
        }
        let reached = || {
            host.snapshot()
                .scene
                .clips
                .iter()
                .any(|c| c.upload_id.as_ref() == Some(&ids[1]))
        };
        let auto = reached();
        app.retry_unsent(&ids[1]);
        wait(&mut app, |app| app.upload_in_flight.is_none());
        eprintln!(
            "Free second clip delivered automatically = {auto}, after manual retry = {}",
            reached()
        );
        assert!(reached(), "manual retry failed too");
        assert!(auto, "Free queue stalled");
        Ok(())
    }
}
