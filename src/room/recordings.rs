//! A room recording has an immutable name. A file left by a previous session
//! with that name is not evidence that the guest still has the right sound.
use super::*;
use std::fs;
use std::path::Path;

pub(super) const BATCH: usize = 64;

#[derive(Default)]
pub(super) struct Verified(Mutex<BTreeMap<PathBuf, (Stamp, Asset)>>);

#[derive(Debug)]
pub(crate) struct UnverifiedRecording(pub String);

impl std::fmt::Display for UnverifiedRecording {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Rejoin the room to verify recording {}", self.0)
    }
}

impl std::error::Error for UnverifiedRecording {}

fn stamp(path: &Path) -> Result<Stamp> {
    let meta = fs::symlink_metadata(path)?;
    ensure!(meta.is_file(), "Expected a regular recording: {}", path.display());
    Ok((meta.len(), meta.modified()?, meta.created().ok()))
}

fn matches(local: &Asset, expected: &Asset) -> bool {
    local.size == expected.size && local.sha256 == expected.sha256
}

impl Guest {
    /// Metadata alone is enough only after comparing the bytes in this session.
    pub(crate) fn needs_media(&self, store: &Store, name: &str) -> bool {
        let Ok(path) = store.path(name) else { return true };
        if !name.starts_with("recordings/") {
            return !path.is_file();
        }
        let Ok(now) = stamp(&path) else { return true };
        !lock(&self.verified.0).get(&path).is_some_and(|(then, _)| *then == now)
    }

    /// One round trip per batch on new hosts. Older hosts already send the
    /// same checksums when asked for a recording's download locations.
    fn recording_metadata(&self, names: &[&str], cancel: &AtomicBool) -> Result<Vec<Option<Asset>>> {
        if !self.recording_info {
            return names.iter().map(|name| {
                ensure!(!cancel.load(Ordering::Relaxed), "Join cancelled");
                match self.locate(name) {
                    Ok((asset, _)) => Ok(Some(asset)),
                    Err(e) if matches!(Error::find(&e), Some(Error::Other(_))) => Ok(None),
                    Err(e) => Err(e),
                }
            }).collect();
        }
        let mut wire = self.connect()?;
        wire.send(&Request::RecordingInfo {
            token: self.token.clone(),
            names: names.iter().map(|name| (*name).to_owned()).collect(),
        })?;
        match wire.response()? {
            Response::Recordings(info) if info.len() == names.len() => Ok(info),
            _ => bail!("Unexpected recording list"),
        }
    }

    /// Check existing files before fetching anything. Remember the exact
    /// version of a bad file so a concurrent edit cannot be silently replaced.
    pub(super) fn check_cached(&self, store: &Store, names: &[&str], cancel: &AtomicBool) -> Result<BTreeMap<String, Stamp>> {
        let mut stale = BTreeMap::new();
        let mut cached = Vec::new();
        for &name in names {
            if name.starts_with("recordings/") && store.path(name)?.is_file() {
                cached.push(name);
            }
        }
        for batch in cached.chunks(BATCH) {
            ensure!(!cancel.load(Ordering::Relaxed), "Join cancelled");
            let metadata = self.recording_metadata(batch, cancel)?;
            for (&name, expected) in batch.iter().zip(metadata) {
                ensure!(!cancel.load(Ordering::Relaxed), "Join cancelled");
                let path = store.path(name)?;
                let before = stamp(&path)?;
                lock(&self.verified.0).remove(&path);
                if let Some(asset) = expected {
                    ensure!(asset.path == name && archive::valid_asset(&asset), "Invalid recording metadata");
                    if before.0 == asset.size && matches(&store.describe_cancellable(name, cancel)?, &asset)
                        && stamp(&path)? == before
                    {
                        lock(&self.verified.0).insert(path, (before, asset));
                        continue;
                    }
                }
                stale.insert(name.to_owned(), before);
            }
        }
        Ok(stale)
    }

    /// Only publish a fully downloaded, checksum-verified replacement. Keep
    /// the displaced recording alongside it, outside the managed file types.
    pub(super) fn install_media(&self, store: &Store, info: &Asset, file: tempfile::NamedTempFile, old: Option<&Stamp>) -> Result<()> {
        let name = &info.path;
        let path = store.path(name)?;
        if let Some(old) = old {
            let native = name.strip_prefix("recordings/").and_then(|s| s.strip_suffix(".wav"))
                .is_some_and(|s| s.len() == 36 && Uuid::parse_str(s).is_ok());
            ensure!(native || store.owns(name), "Unrecognized recording already exists: {name}");
            ensure!(stamp(&path)? == *old, "Recording changed during download: {name}");
            file.as_file().sync_all()?;
            let mut backup = archive::temp_in(archive::parent(&path))?;
            std::io::copy(&mut File::open(&path)?, backup.as_file_mut())?;
            backup.as_file().sync_all()?;
            let saved = path.with_extension(format!("{}.wav.bak", Uuid::new_v4()));
            backup.persist_noclobber(archive::long(&saved)).map_err(|e| e.error)?;
            ensure!(stamp(&path)? == *old, "Recording changed during backup: {name}");
            file.persist(archive::long(&path)).map_err(|e| e.error)?;
            store.register(name);
        } else if let Err(error) = store.commit(name, file)
            && !store.describe(name).is_ok_and(|local| matches(&local, info))
        {
            return Err(error);
        }
        if name.starts_with("recordings/") {
            let current = stamp(&path)?;
            lock(&self.verified.0).insert(path, (current, info.clone()));
        }
        Ok(())
    }

    /// Export must also work offline. Verify against the host checksums from
    /// synchronization, including changes that preserve size and timestamp.
    pub(crate) fn check_export(&self, store: &Store, scene: &Scene, history: bool, cancel: &AtomicBool) -> Result<()> {
        let names = if history {
            scene.asset_refs()
        } else {
            scene.lines.iter().filter_map(|line| line.take.asset.as_deref())
                .chain(scene.clips.iter().map(|clip| clip.asset.as_str())).collect()
        };
        for name in names {
            self.check_export_recording(store, name, cancel)?;
        }
        Ok(())
    }

    pub(crate) fn check_export_recording(&self, store: &Store, name: &str, cancel: &AtomicBool) -> Result<()> {
        ensure!(!cancel.load(Ordering::Relaxed), "Export canceled");
        if !name.starts_with("recordings/") { return Ok(()); }
        let path = store.path(name)?;
        let expected = lock(&self.verified.0).get(&path).map(|(_, asset)| asset.clone())
            .ok_or_else(|| UnverifiedRecording(name.into()))?;
        let local = store.describe_cancellable(name, cancel)?;
        if !matches(&local, &expected) {
            return Err(UnverifiedRecording(name.into()).into());
        }
        Ok(())
    }
}
