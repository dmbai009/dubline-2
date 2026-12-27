//! Keeping work safe across failures: the crash log and the queue of takes that have not
//! reached the room yet.
use crate::{
    archive,
    model::{Clip, Take, timestamp_ms},
};
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use uuid::Uuid;

pub const CRASH_LOG: &str = "crash.log";
const CRASH_MARKER: &str = "crash.new";
const CRASH_LOG_LIMIT: u64 = 1 << 20;
const PENDING_DIR: &str = "pending-takes";
const LEGACY_PENDING: &str = "pending-take.json";

static CRASH_DIR: OnceLock<PathBuf> = OnceLock::new();

/// Writes every panic, with a backtrace, to `crash.log` in `data_dir`, and leaves a marker so
/// that the next start can say so. Release builds have no console, so this is the only trace.
pub fn install_panic_hook(data_dir: &Path) {
    if CRASH_DIR.set(data_dir.to_path_buf()).is_err() {
        return;
    }
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        if let Some(dir) = CRASH_DIR.get() {
            let message = info
                .payload()
                .downcast_ref::<&str>()
                .map(|text| (*text).to_owned())
                .or_else(|| info.payload().downcast_ref::<String>().cloned())
                .unwrap_or_else(|| "unknown panic".into());
            let location = info.location().map(|at| at.to_string()).unwrap_or_default();
            let _ = append_crash(dir, &message, &location);
        }
        previous(info);
    }));
}

/// Appends one crash record to the log of `dir`.
pub fn append_crash(dir: &Path, message: &str, location: &str) -> std::io::Result<()> {
    let path = dir.join(CRASH_LOG);
    if fs::metadata(&path).is_ok_and(|meta| meta.len() > CRASH_LOG_LIMIT) {
        let _ = fs::rename(&path, dir.join("crash.old.log"));
    }
    let backtrace = std::backtrace::Backtrace::force_capture();
    let thread = std::thread::current();
    let stamp = timestamp_ms();
    let mut file = fs::OpenOptions::new().create(true).append(true).open(&path)?;
    writeln!(
        file,
        "=== {} ({stamp}) · Dubline {} · thread {} ===\n{message}\nat {location}\n{backtrace}\n",
        crate::studio::local_date(stamp),
        env!("CARGO_PKG_VERSION"),
        thread.name().unwrap_or("unnamed"),
    )?;
    file.flush()?;
    fs::write(dir.join(CRASH_MARKER), stamp.to_string())
}

/// The crash log, once, when the previous run crashed.
pub fn take_crash_notice(dir: &Path) -> Option<PathBuf> {
    fs::remove_file(dir.join(CRASH_MARKER)).ok()?;
    Some(dir.join(CRASH_LOG))
}

/// The text of a caught panic payload.
pub fn panic_message(payload: &(dyn std::any::Any + Send)) -> String {
    payload
        .downcast_ref::<&str>()
        .map(|text| (*text).to_owned())
        .or_else(|| payload.downcast_ref::<String>().cloned())
        .unwrap_or_else(|| "unknown panic".into())
}

/// A recorded take that the room has not accepted yet (`pendingTakes` of the original).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PendingTake {
    pub upload_id: String,
    /// The room session (the host's scene id) the take belongs to, when the host names it.
    #[serde(default)]
    pub scene: Option<String>,
    /// The invitation of the room it was recorded in.
    #[serde(default)]
    pub invite: String,
    pub line: u64,
    /// The take the line had when recording started.
    pub previous: Option<String>,
    pub take: Take,
    #[serde(default)]
    pub recorded_at: u64,
    /// Shown in the list of unsent takes.
    #[serde(default)]
    pub caption: String,
    #[serde(default)]
    pub character: String,
    /// Kept but not sent automatically: the room refused it, or it was recovered after a
    /// crash. The reason is shown with it.
    #[serde(default)]
    pub held: Option<String>,
    /// A Free recording: where it goes (`line` is 0 then, and `take.asset` names the same
    /// recording as `clip.asset`). Placing it by hand changes the clip's track and start.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub clip: Option<Clip>,
}

impl PendingTake {
    /// Only the upload identifier proves that this exact recording arrived. An
    /// audible take on the same line may be an older recording.
    pub fn installed_in(&self, scene: &crate::model::Scene) -> bool {
        if self.clip.is_some() {
            return scene.clips.iter().any(|clip| clip.upload_id.as_ref() == Some(&self.upload_id));
        }
        scene.lines.iter().filter(|line| line.id == self.line).any(|line| {
            std::iter::once(&line.take).chain(&line.take_history)
                .any(|take| take.asset.is_some() && take.upload_id.as_ref() == Some(&self.upload_id))
        })
    }

    /// Whether this take belongs to the room open now.
    pub fn belongs_to(&self, scene: Option<&str>, invite: &str) -> bool {
        // A scene-only lookup needs no invitation. When joining as a guest
        // the invitation can change, but local takes must never be sent.
        match (self.scene.as_deref(), scene) {
            (Some(own), Some(current)) => own == current && (invite.trim().is_empty() || !self.invite.is_empty()),
            (Some(_), None) => false,
            (None, _) => !self.invite.is_empty() && self.invite == invite.trim(),
        }
    }
}

/// Takes waiting for the room, oldest first, each kept in its own file so that a crash while
/// one is written never loses the others.
pub struct PendingTakes {
    dir: PathBuf,
    items: Vec<PendingTake>,
    /// An unreadable queue file may be the only reference to a recording.
    inventory_complete: bool,
    /// Takes whose recording is in a folder that is away now: the others go first.
    away: std::collections::HashSet<String>,
}

impl PendingTakes {
    /// Loads the queue of `data_dir`, taking over the single take older versions kept.
    pub fn open(data_dir: &Path) -> Self {
        let dir = data_dir.join(PENDING_DIR);
        let mut queue = Self { dir, items: Vec::new(), inventory_complete: true, away: Default::default() };
        match fs::read_dir(&queue.dir) {
            Err(error) => queue.inventory_complete = error.kind() == std::io::ErrorKind::NotFound,
            Ok(files) => for file in files {
                let Ok(file) = file else {
                    queue.inventory_complete = false;
                    continue;
                };
                let path = file.path();
                let Some(id) = path.file_stem().and_then(|stem| stem.to_str()).filter(|id| Uuid::parse_str(id).is_ok()) else {
                    continue;
                };
                if !path.extension().and_then(|ext| ext.to_str()).is_some_and(|ext| {
                    ext == "json" || cfg!(windows) && ext.eq_ignore_ascii_case("json")
                }) {
                    continue;
                }
                if file.file_type().is_ok_and(|kind| kind.is_file())
                    && let Some(entry) = fs::read(&path).ok().and_then(|bytes| serde_json::from_slice::<PendingTake>(&bytes).ok())
                    && (entry.upload_id == id || cfg!(windows) && entry.upload_id.eq_ignore_ascii_case(id))
                {
                    // Keep readable entries visible. The studio can show the
                    // original line and its "missing recording" state.
                    if !entry.take.asset.as_deref().is_some_and(archive::safe_asset) {
                        queue.inventory_complete = false;
                    }
                    queue.items.push(entry);
                } else {
                    queue.inventory_complete = false;
                }
            }
        }
        queue.items.sort_by(|a, b| a.recorded_at.cmp(&b.recorded_at).then_with(|| a.upload_id.cmp(&b.upload_id)));
        let legacy = data_dir.join(LEGACY_PENDING);
        match fs::read(&legacy) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => queue.inventory_complete = false,
            Ok(bytes) => if let Some(entry) = legacy_entry(&bytes) {
                // A crash can leave both files after the queue commit. Early
                // records lack upload IDs, so also recognize the original WAV.
                let imported = queue.items.iter().any(|item| {
                    item.upload_id == entry.upload_id || (item.scene.is_none()
                        && item.invite == entry.invite
                        && item.line == entry.line
                        && item.take.asset == entry.take.asset)
                });
                if imported {
                    let _ = fs::remove_file(&legacy);
                } else if queue.save(&entry).is_ok() {
                    queue.items.push(entry);
                    let _ = fs::remove_file(&legacy);
                } else {
                    queue.inventory_complete = false;
                }
            } else if serde_json::from_slice::<serde_json::Value>(&bytes).ok()
                .is_some_and(|record| record["take"].is_object() && record["take"]["asset"].is_null())
            {
                // Empty legacy placeholder, no recording attached.
                let _ = fs::remove_file(&legacy);
            } else {
                // Leave a damaged record available for recovery, just like the
                // individual files in pending-takes.
                queue.inventory_complete = false;
            }
        }
        queue
    }

    pub(crate) fn inventory_complete(&self) -> bool {
        self.inventory_complete
    }

    pub fn items(&self) -> &[PendingTake] {
        &self.items
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    pub fn get(&self, upload_id: &str) -> Option<&PendingTake> {
        self.items.iter().find(|item| item.upload_id == upload_id)
    }

    /// Recordings the queue still needs.
    pub fn assets(&self) -> impl Iterator<Item = &String> {
        self.items.iter().flat_map(|item| item.take.asset.iter().chain(item.clip.as_ref().map(|clip| &clip.asset)))
    }

    /// Adds a take. A newer take of the same line replaces an older one that has not been sent
    /// (`in_flight` is being sent and stays); the replaced entries are returned. Free
    /// recordings never replace each other: each is its own piece of the timeline.
    pub fn push(&mut self, entry: PendingTake, in_flight: Option<&str>) -> Result<Vec<PendingTake>> {
        // Commit the replacement before retiring the previous queue file. If the
        // disk refuses it, keep the new recording in memory and the old one on disk.
        let saved = self.save(&entry);
        let mut replaced = Vec::new();
        let mut index = 0;
        while index < self.items.len() {
            let item = &self.items[index];
            if item.line == entry.line
                && item.clip.is_none()
                && entry.clip.is_none()
                && item.scene == entry.scene
                && item.invite == entry.invite
                && item.held.is_none()
                && in_flight != Some(item.upload_id.as_str())
                && entry.held.is_none()
            {
                if saved.is_err() && item.upload_id != entry.upload_id {
                    // The old WAV is still the only durable copy of a queued
                    // take. Protect it from cache cleanup without sending it
                    // ahead of the newer take.
                    self.items[index].held = Some("unsent.recovered".into());
                    index += 1;
                    continue;
                }
                let old = self.items.remove(index);
                if saved.is_ok() && old.upload_id != entry.upload_id {
                    let _ = fs::remove_file(self.file(&old.upload_id));
                }
                replaced.push(old);
            } else {
                index += 1;
            }
        }
        self.items.push(entry);
        saved.map(|()| replaced)
    }

    /// Changes an entry and writes it again.
    pub fn update(&mut self, upload_id: &str, change: impl FnOnce(&mut PendingTake)) -> Result<()> {
        let Some(index) = self.items.iter().position(|item| item.upload_id == upload_id) else {
            return Ok(());
        };
        let mut entry = self.items[index].clone();
        change(&mut entry);
        self.save(&entry)?;
        self.items[index] = entry;
        Ok(())
    }

    /// Keep a broken recording out of automatic retries even when the disk is full.
    /// Its original queue entry will be checked again at the next start in that case.
    pub(crate) fn hold(&mut self, upload_id: &str, reason: &str) -> Result<()> {
        let Some(index) = self.items.iter().position(|item| item.upload_id == upload_id) else { return Ok(()) };
        self.items[index].held = Some(reason.to_owned());
        self.save(&self.items[index])
    }

    /// Forgets an entry once the room has it (or the person discards it).
    pub fn remove(&mut self, upload_id: &str) -> Option<PendingTake> {
        let index = self.items.iter().position(|item| item.upload_id == upload_id)?;
        let _ = fs::remove_file(self.file(upload_id));
        Some(self.items.remove(index))
    }

    /// The oldest take to send into the room open now.
    pub fn next(&self, scene: Option<&str>, invite: &str) -> Option<&PendingTake> {
        let mut ready = self.items.iter().filter(|item| item.held.is_none() && item.belongs_to(scene, invite));
        let first = ready.next()?;
        let mut rest = std::iter::once(first).chain(ready);
        Some(rest.find(|item| !self.away.contains(&item.upload_id)).unwrap_or(first))
    }

    /// Lets the other takes go before this one, whose recording is out of reach for now.
    /// Whether it had its turn until now.
    pub fn send_last(&mut self, upload_id: &str) -> bool {
        self.away.insert(upload_id.to_owned())
    }

    fn file(&self, upload_id: &str) -> PathBuf {
        self.dir.join(format!("{upload_id}.json"))
    }

    fn save(&self, entry: &PendingTake) -> Result<()> {
        Uuid::parse_str(&entry.upload_id).context("Invalid upload identifier")?;
        crate::workspace::validate_take_numbers(&entry.take)?;
        if let Some(clip) = &entry.clip {
            anyhow::ensure!(
                [clip.start, clip.duration, clip.source_in, clip.source_out, clip.fade_in, clip.fade_out].into_iter().all(f64::is_finite)
                    && clip.gain.is_finite() && clip.quality.as_ref().is_none_or(|quality| quality.finite()),
                "Invalid clip data"
            );
        }
        fs::create_dir_all(&self.dir)?;
        archive::atomic_write(&self.file(&entry.upload_id), |file| Ok(serde_json::to_writer(file, entry)?))
    }
}

/// Reads the single-take record of earlier versions (`pending-take.json`).
fn legacy_entry(bytes: &[u8]) -> Option<PendingTake> {
    let record: serde_json::Value = serde_json::from_slice(bytes).ok()?;
    let line = record["line"].as_u64()?;
    let take: Take = serde_json::from_value(record["take"].clone()).ok()?;
    take.asset.as_deref().filter(|name| archive::safe_asset(name))?;
    let upload_id = take
        .upload_id
        .clone()
        .filter(|id| Uuid::parse_str(id).is_ok())
        .unwrap_or_else(|| Uuid::new_v4().to_string());
    Some(PendingTake {
        upload_id: upload_id.clone(),
        scene: None,
        invite: record["invite"].as_str().unwrap_or_default().to_owned(),
        line,
        previous: record["previous"].as_str().map(str::to_owned),
        take: Take { upload_id: Some(upload_id), ..take },
        recorded_at: take_time(&record),
        caption: String::new(),
        character: String::new(),
        held: None,
        clip: None,
    })
}

fn take_time(record: &serde_json::Value) -> u64 {
    record["take"]["createdAt"].as_u64().unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(line: u64, scene: &str) -> PendingTake {
        let upload_id = Uuid::new_v4().to_string();
        PendingTake {
            upload_id: upload_id.clone(),
            scene: Some(scene.into()),
            invite: "host:1#key".into(),
            line,
            previous: None,
            take: Take { asset: Some(format!("recordings/{upload_id}.wav")), upload_id: Some(upload_id), ..Take::default() },
            recorded_at: timestamp_ms(),
            caption: String::new(),
            character: String::new(),
            held: None,
            clip: None,
        }
    }

    #[test]
    fn queue_keeps_takes_per_line_and_survives_a_restart() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let mut queue = PendingTakes::open(dir.path());
        let first = entry(1, "scene-a");
        let second = entry(2, "scene-a");
        queue.push(first.clone(), None)?;
        queue.push(second.clone(), None)?;
        // A newer take of line 1 replaces the unsent one, but never the one being sent.
        let newer = entry(1, "scene-a");
        let replaced = queue.push(newer.clone(), None)?;
        assert_eq!(replaced, vec![first.clone()]);
        let newest = entry(1, "scene-a");
        assert!(queue.push(newest.clone(), Some(&newer.upload_id))?.is_empty());
        let reopened = PendingTakes::open(dir.path());
        let ids: Vec<&str> = reopened.items().iter().map(|item| item.upload_id.as_str()).collect();
        assert_eq!(ids, [second.upload_id.as_str(), newer.upload_id.as_str(), newest.upload_id.as_str()]);
        // Takes follow their scene, not the invitation, which changes when the host restarts.
        assert_eq!(reopened.next(Some("scene-a"), "other:2#new").map(|item| item.line), Some(2));
        assert!(reopened.next(Some("scene-b"), "host:1#key").is_none());
        Ok(())
    }

    #[test]
    fn an_unsaved_hold_still_lets_the_next_recording_through() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let mut queue = PendingTakes::open(dir.path());
        let first = entry(1, "scene");
        queue.push(first.clone(), None)?;
        queue.push(entry(2, "scene"), None)?;
        // Make the profile unwritable without changing permissions.
        fs::rename(&queue.dir, dir.path().join("saved"))?;
        fs::write(&queue.dir, b"blocked")?;
        assert!(queue.hold(&first.upload_id, "unsent.damaged").is_err());
        assert_eq!(queue.next(Some("scene"), "").map(|take| take.line), Some(2));
        assert!(queue.get(&first.upload_id).is_some());
        Ok(())
    }

    #[test]
    fn joining_as_guest_never_sends_a_local_take_of_the_same_scene() {
        let guest = entry(1, "scene-a");
        let local = PendingTake { invite: String::new(), ..guest.clone() };
        assert!(local.belongs_to(Some("scene-a"), ""));
        assert!(!local.belongs_to(Some("scene-a"), &guest.invite));
        assert!(guest.belongs_to(Some("scene-a"), ""));
        assert!(guest.belongs_to(Some("scene-a"), "new:1#key"));
    }

    #[test]
    fn failed_replacement_keeps_the_last_durable_take() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let mut queue = PendingTakes::open(dir.path());
        let first = entry(1, "scene-a");
        queue.push(first.clone(), None)?;
        let next = entry(1, "scene-a");
        // A directory at the target path makes the atomic rename fail.
        fs::create_dir(queue.file(&next.upload_id))?;
        assert!(queue.push(next.clone(), None).is_err());
        assert_eq!(queue.get(&next.upload_id), Some(&next));
        assert!(queue.assets().any(|asset| Some(asset) == first.take.asset.as_ref()));
        assert_eq!(queue.next(Some("scene-a"), &first.invite), Some(&next));
        let reopened = PendingTakes::open(dir.path());
        assert_eq!(reopened.get(&first.upload_id), Some(&first));
        assert!(reopened.next(None, &first.invite).is_none());
        Ok(())
    }

    #[test]
    fn free_recordings_queue_side_by_side_and_keep_their_placement() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let mut queue = PendingTakes::open(dir.path());
        let free = |start: f64| {
            let mut item = entry(0, "scene-a");
            let asset = item.take.asset.clone().unwrap_or_default();
            item.clip = Some(crate::free::recorded_clip("track", asset, 2.0, start, "Ann", item.take.upload_id.clone(), None));
            item
        };
        let (first, second) = (free(1.0), free(5.0));
        queue.push(first.clone(), None)?;
        // Two recordings of the same scene are two clips: neither replaces the other.
        assert!(queue.push(second.clone(), None)?.is_empty());
        // Nor does a Free recording replace a line take, or the other way round.
        assert!(queue.push(entry(0, "scene-a"), None)?.is_empty());
        let reopened = PendingTakes::open(dir.path());
        assert_eq!(reopened.items().len(), 3);
        let kept = reopened.get(&second.upload_id).and_then(|item| item.clip.clone()).context("clip")?;
        assert_eq!((kept.track.as_str(), kept.start), ("track", 5.0));
        assert_eq!(reopened.assets().filter(|asset| **asset == kept.asset).count(), 2, "the clip and its take name one recording");
        Ok(())
    }

    #[test]
    fn the_single_pending_take_of_earlier_versions_joins_the_queue() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let record = serde_json::json!({
            "invite": "host:1#key",
            "line": 4,
            "previous": "old",
            "take": Take { asset: Some("recordings/a.wav".into()), ..Take::default() },
        });
        fs::write(dir.path().join(LEGACY_PENDING), serde_json::to_vec(&record)?)?;
        let queue = PendingTakes::open(dir.path());
        assert_eq!(queue.items().len(), 1);
        let item = &queue.items()[0];
        assert_eq!((item.line, item.previous.as_deref(), item.scene.as_deref()), (4, Some("old"), None));
        assert_eq!(item.take.upload_id.as_deref(), Some(item.upload_id.as_str()));
        assert!(!dir.path().join(LEGACY_PENDING).exists());
        assert!(queue.next(None, "host:1#key").is_some() && queue.next(None, "other").is_none());
        assert_eq!(PendingTakes::open(dir.path()).items().len(), 1);
        Ok(())
    }

    #[test]
    fn crash_records_append_and_notice_once() -> Result<()> {
        let dir = tempfile::tempdir()?;
        append_crash(dir.path(), "boom", "src/x.rs:1")?;
        append_crash(dir.path(), "again", "src/y.rs:2")?;
        let log = fs::read_to_string(dir.path().join(CRASH_LOG))?;
        assert!(log.contains("boom") && log.contains("again") && log.contains(env!("CARGO_PKG_VERSION")));
        assert!(take_crash_notice(dir.path()).is_some());
        assert!(take_crash_notice(dir.path()).is_none());
        Ok(())
    }
}
