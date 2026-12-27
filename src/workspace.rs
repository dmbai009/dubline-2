use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::fs::{self, File};
use std::io::{BufReader, Write};
use std::path::{Path, PathBuf};
use uuid::Uuid;

use crate::{
    archive::{self, Store},
    model::{Line, Scene, timestamp_ms},
};

const LIBRARY: &str = "scenes";
/// The folders of a workspace: sources and working videos, recordings, the scene library, saved
/// Voxalike packs and deleted recordings.
pub(crate) const FOLDERS: [&str; 5] = ["media", "recordings", LIBRARY, "packs", RECYCLE];

/// Resolve aliases, including an existing ancestor of a new path, before comparing it
/// against the managed folders. A sibling called "media exports" is fine.
pub(crate) fn managed_destination(root: &Path, path: &Path) -> bool {
    let parent = archive::parent(path);
    let resolved = parent.ancestors().find_map(|dir| {
        let real = dir.canonicalize().ok()?;
        Some(real.join(parent.strip_prefix(dir).ok()?))
    });
    let root = root.canonicalize().unwrap_or_else(|_| root.to_owned());
    let parent = resolved.as_deref().unwrap_or(parent);
    let first = parent.strip_prefix(&root).ok()
        .and_then(|relative| relative.iter().next()).and_then(|dir| dir.to_str());
    FOLDERS.iter().copied().chain([archive::OWNERSHIP]).any(|dir| {
        first.is_some_and(|folder| folder.eq_ignore_ascii_case(dir))
            || root.join(dir).canonicalize().is_ok_and(|managed| parent.starts_with(managed))
    })
}

#[derive(Clone, Debug)]
pub struct Library {
    root: PathBuf,
}

#[derive(Deserialize, Serialize)]
pub struct Document {
    pub scene: Scene,
    #[serde(default)]
    pub trash: Vec<Line>,
    modified: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Entry {
    pub id: String,
    pub title: String,
    pub modified: u64,
    pub kind: String,
    pub lines: usize,
    pub recorded: usize,
    pub takes: usize,
    /// A Free scene ([`crate::model::SceneKind::Free`]), with this many clips.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub free: bool,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub clips: usize,
}

fn is_zero(value: &usize) -> bool {
    *value == 0
}

impl Entry {
    /// The library entry of `scene` saved as `id` at `modified`.
    pub fn of(id: &str, scene: &Scene, modified: u64) -> Self {
        let takes = |line: &Line| usize::from(line.take.asset.is_some()) + line.take_history.iter().filter(|take| take.asset.is_some()).count();
        Self {
            id: id.to_owned(),
            title: scene.title.clone(),
            modified,
            kind: scene.kind.clone(),
            lines: scene.lines.len(),
            recorded: scene.lines.iter().filter(|line| line.take.asset.is_some()).count(),
            takes: scene.lines.iter().map(takes).sum(),
            free: scene.free(),
            clips: scene.clips.len(),
        }
    }
}

#[derive(Deserialize)]
struct Summary {
    scene: Title,
    modified: u64,
}

#[derive(Deserialize)]
struct Title {
    title: String,
    #[serde(default)]
    kind: String,
    #[serde(default)]
    lines: Vec<LineSummary>,
    #[serde(default, rename = "sceneKind")]
    scene_kind: crate::model::SceneKind,
    #[serde(default)]
    clips: Vec<serde::de::IgnoredAny>,
}

#[derive(Deserialize)]
struct LineSummary {
    #[serde(default)]
    take: TakeSummary,
    #[serde(default, rename = "takeHistory")]
    take_history: Vec<TakeSummary>,
}

#[derive(Default, Deserialize)]
struct TakeSummary {
    #[serde(default)]
    asset: Option<String>,
}

impl Library {
    pub fn open(store: &Store) -> Result<Self> {
        let root = store.root().join(LIBRARY);
        fs::create_dir_all(&root)?;
        Ok(Self { root })
    }

    fn path(&self, id: &str) -> Result<PathBuf> {
        let id = Uuid::parse_str(id).context("Invalid scene identifier")?;
        Ok(self.root.join(format!("{id}.json")))
    }

    pub fn list(&self) -> Result<Vec<Entry>> {
        let mut entries = Vec::new();
        let mut files = Vec::new();
        for file in fs::read_dir(&self.root)? {
            let file = file?;
            if file.file_type()?.is_file() {
                files.push(file.path());
            }
        }
        let mut waited = false;
        for path in files {
            let Some(id) = scene_id(&path) else {
                continue;
            };
            let mut file = File::open(&path);
            // A backup or a virus scan holds a scene for a moment. One that stays held is left
            // out until the next listing, rather than hiding every other scene.
            if file.is_err() && !std::mem::replace(&mut waited, true) {
                std::thread::sleep(std::time::Duration::from_millis(100));
                file = File::open(&path);
            }
            let Ok(file) = file else { continue };
            if let Ok(record) = serde_json::from_reader::<_, Summary>(BufReader::new(file)) {
                let recorded = record.scene.lines.iter().filter(|line| line.take.asset.is_some()).count();
                let takes = record
                    .scene
                    .lines
                    .iter()
                    .map(|line| usize::from(line.take.asset.is_some()) + line.take_history.iter().filter(|take| take.asset.is_some()).count())
                    .sum();
                entries.push(Entry {
                    id: id.into(),
                    title: record.scene.title,
                    modified: record.modified,
                    kind: record.scene.kind,
                    lines: record.scene.lines.len(),
                    recorded,
                    takes,
                    free: !record.scene.scene_kind.is_dub(),
                    clips: record.scene.clips.len(),
                });
            }
        }
        entries.sort_by(|a, b| b.modified.cmp(&a.modified).then(a.id.cmp(&b.id)));
        Ok(entries)
    }

    /// References of every saved scene. Fails when any scene file cannot be read, so that
    /// nothing is collected on the strength of a partial picture.
    pub fn all_references(&self) -> Result<std::collections::BTreeSet<String>> {
        let mut referenced = std::collections::BTreeSet::new();
        if let Some(root) = self.root.parent()
            && let Some(scene) = legacy_for_inventory(root)?
        {
            referenced.extend(references(&scene, &[]));
        }
        for file in fs::read_dir(&self.root)? {
            let file = file?;
            let path = file.path();
            let Some(id) = scene_id(&path) else {
                continue;
            };
            if file.file_type()?.is_dir() { continue; }
            let document = self.read(id).with_context(|| format!("Reading {}", path.display()))?;
            referenced.extend(references(&document.scene, &document.trash));
        }
        Ok(referenced)
    }

    pub fn read(&self, id: &str) -> Result<Document> {
        let record: Document =
            serde_json::from_reader(BufReader::new(File::open(self.path(id)?)?))?;
        validate(&record.scene, &record.trash)?;
        Ok(record)
    }

    /// Removes a scene document; its media is reclaimed by [`collect_garbage`].
    pub fn delete(&self, id: &str) -> Result<()> {
        let path = self.path(id)?;
        fs::remove_file(&path)?;
        archive::forget_path(&path);
        Ok(())
    }

    pub fn save(&self, id: &str, scene: &Scene, trash: &[Line]) -> Result<()> {
        validate(scene, trash)?;
        #[derive(Serialize)]
        struct Snapshot<'a> {
            scene: &'a Scene,
            trash: &'a [Line],
            modified: u64,
        }
        // One write of the whole document rather than one per JSON token.
        let bytes = serde_json::to_vec(&Snapshot {
            scene,
            trash,
            modified: timestamp_ms(),
        })?;
        let path = self.path(id)?;
        // The scenes folder made again when it went missing (removed by hand, or a storage
        // move), rather than every later save failing.
        if let Some(folder) = path.parent()
            && !folder.is_dir()
        {
            fs::create_dir_all(folder)?;
        }
        archive::atomic_write(&path, |file| Ok(file.write_all(&bytes)?))?;
        archive::register_path(&path);
        Ok(())
    }
}

/// The id a scene file is named after, in the spelling [`Library::save`] writes. Other
/// spellings of a UUID are passed over: [`Library::read`] could not find them by that id.
fn scene_id(path: &Path) -> Option<&str> {
    let stem = path.file_stem()?.to_str()?;
    let canonical = Uuid::parse_str(stem).is_ok_and(|id| id.hyphenated().to_string().eq_ignore_ascii_case(stem));
    let ext = path.extension()?.to_str()?;
    let json = ext == "json" || cfg!(windows) && ext.eq_ignore_ascii_case("json");
    (canonical && json).then_some(stem)
}

/// Assets referenced by a scene and its trash.
pub fn references(scene: &Scene, trash: &[Line]) -> std::collections::BTreeSet<String> {
    let mut refs: std::collections::BTreeSet<String> =
        scene.asset_refs().into_iter().map(str::to_owned).collect();
    for line in trash {
        refs.extend(line.reference.iter().cloned());
        for take in std::iter::once(&line.take).chain(&line.take_history) {
            refs.extend(take.asset.iter().cloned());
        }
    }
    refs
}

/// Registered media, plus files identifiable from older Dubline documents. Unknown
/// files survive even when their names happen to resemble UUIDs or temporary files.
pub(crate) fn project_files(root: &Path) -> std::collections::BTreeSet<PathBuf> {
    let mut owned = std::collections::BTreeSet::new();
    let mut used = std::collections::BTreeSet::new();
    if let Ok(scene) = legacy_scene(root) {
        used.extend(references(&scene, &[]));
        owned.insert(root.join("scene.json"));
    }
    for folder in [LIBRARY, "media", "recordings", "packs", RECYCLE] {
        let dir = root.join(folder);
        if !archive::plain_dir(&dir) { continue; }
        for file in fs::read_dir(&dir).into_iter().flatten().flatten() {
            if !file.file_type().is_ok_and(|kind| kind.is_file()) { continue; }
            let path = file.path();
            let name = file.file_name().to_string_lossy().into_owned();
            if folder == LIBRARY && scene_id(&path).is_some()
                && let Ok(file) = File::open(&path)
                && let Ok(doc) = serde_json::from_reader::<_, Document>(BufReader::new(file))
                && validate(&doc.scene, &doc.trash).is_ok()
            {
                used.extend(references(&doc.scene, &doc.trash));
                owned.insert(path);
                continue;
            }
            if archive::owns_path(&path) {
                owned.insert(path);
                continue;
            }
            // A changed file at the path of a registered one may now be someone else's.
            if archive::registered_path(&path) { continue; }
            let key = format!("{folder}/{name}");
            let saved = archive::safe_asset(&key) && used.contains(&key);
            let workshop = folder == "packs" && name.starts_with("voxalike-") && name.ends_with(".zip")
                && File::open(&path).ok().and_then(|file| zip::ZipArchive::new(file).ok()).is_some_and(|zip| {
                    zip.file_names().any(|entry| {
                        let name = entry.rsplit(['/', '\\']).next().unwrap_or_default();
                        name.eq_ignore_ascii_case("dub_video.mp4") || name.eq_ignore_ascii_case("dub_video.webm")
                    })
                });
            if saved || workshop {
                owned.insert(path);
            }
        }
    }
    owned
}

fn protected_assets(library: &Library, keep: &std::collections::BTreeSet<String>) -> Result<std::collections::BTreeSet<String>> {
    let mut referenced = keep.clone();
    referenced.extend(library.all_references()?);
    // NTFS can return another spelling of the same file (e.g. TAKE.WAV).
    #[cfg(windows)]
    let referenced: std::collections::BTreeSet<_> = referenced.into_iter().map(|name| name.to_ascii_lowercase()).collect();
    Ok(referenced)
}

/// Files no saved scene or active session refers to: the media cache of rooms and leftovers,
/// as (path, bytes, last change), newest first. Files younger than ten minutes are skipped,
/// so imports and uploads in progress survive, and so are recordings still being captured.
fn unreferenced(store: &Store, referenced: &std::collections::BTreeSet<String>, include_recordings: bool) -> Result<Vec<(PathBuf, u64, std::time::SystemTime)>> {
    let mut found = Vec::new();
    for folder in ["media", "recordings"] {
        if folder == "recordings" && !include_recordings { continue; }
        if !archive::plain_dir(&store.root().join(folder)) { continue; }
        let Ok(files) = fs::read_dir(store.root().join(folder)) else {
            continue;
        };
        for file in files.flatten() {
            let name = format!("{folder}/{}", file.file_name().to_string_lossy());
            #[cfg(windows)]
            let name = name.to_ascii_lowercase();
            let Ok(meta) = file.metadata() else { continue };
            let modified = meta.modified().unwrap_or(std::time::UNIX_EPOCH);
            let young = modified.elapsed().map_or(true, |age| age.as_secs() < 600);
            let partial = name.ends_with(crate::audio::PARTIAL);
            if !meta.is_file() || young || partial || referenced.contains(&name) || !store.owns(&name) {
                continue;
            }
            // The recorder has renamed the WAV, but a crash may have prevented
            // its line or queue entry from reaching disk. Recovery owns it.
            if folder == "recordings" && let Ok(note) = crate::audio::partial_note(store, &name)
                && note.try_exists()?
            {
                continue;
            }
            found.push((file.path(), meta.len(), modified));
        }
    }
    found.sort_by(|a, b| b.2.cmp(&a.2));
    Ok(found)
}

/// Bytes held by the media cache (`cache.usage`).
pub fn cache_usage(store: &Store, library: &Library, keep: &std::collections::BTreeSet<String>) -> u64 {
    cache_usage_checked(store, library, keep, true)
}

pub(crate) fn cache_usage_checked(store: &Store, library: &Library, keep: &std::collections::BTreeSet<String>, queue_complete: bool) -> u64 {
    protected_assets(library, keep)
        .and_then(|referenced| unreferenced(store, &referenced, queue_complete))
        .map(|files| files.iter().map(|(_, size, _)| size).sum()).unwrap_or(0)
}

/// Deleted recordings wait here before they are gone for good.
pub const RECYCLE: &str = "recycle";
/// How long deleted recordings stay recoverable.
const RECYCLE_DAYS: u64 = 14;

/// Trims the media cache to `limit` bytes, removing the oldest files first; returns how many
/// went. Recordings are moved to the recycle folder rather than deleted, and recycled ones
/// older than two weeks are purged.
pub fn collect_garbage(
    store: &Store,
    library: &Library,
    keep: &std::collections::BTreeSet<String>,
    limit: u64,
) -> Result<usize> {
    collect_garbage_checked(store, library, keep, limit, true)
}

/// When the list of pending takes is incomplete, media can still be trimmed,
/// but a WAV (or a previously recycled one) may be somebody's only copy.
pub(crate) fn collect_garbage_checked(
    store: &Store,
    library: &Library,
    keep: &std::collections::BTreeSet<String>,
    limit: u64,
    queue_complete: bool,
) -> Result<usize> {
    let mut kept = 0u64;
    let mut removed = 0;
    let recycle = store.root().join(RECYCLE);
    let referenced = protected_assets(library, keep)?;
    for (path, size, _) in unreferenced(store, &referenced, queue_complete)? {
        if kept + size <= limit {
            kept += size;
            continue;
        }
        // A replacement between the scan and cleanup is no longer ours.
        if !archive::owns_path(&path) { continue; }
        let recording = path.parent().and_then(|dir| dir.file_name()).is_some_and(|dir| dir == "recordings");
        let gone = if recording {
            let name = format!("{}-{}", timestamp_ms(), path.file_name().unwrap_or_default().to_string_lossy());
            let target = recycle.join(name);
            if fs::create_dir_all(&recycle).is_ok() && archive::plain_dir(&recycle)
                && target.try_exists().is_ok_and(|exists| !exists) && fs::rename(&path, &target).is_ok()
            {
                archive::register_path(&target);
                true
            } else {
                false
            }
        } else {
            fs::remove_file(&path).is_ok()
        };
        if gone {
            archive::forget_path(&path);
            removed += 1;
        }
    }
    if queue_complete {
        purge_recycled(store, RECYCLE_DAYS * 86_400_000, &referenced);
    }
    Ok(removed)
}

/// A restored queue or scene can once again need a recording already in the recycle folder.
fn purge_recycled(store: &Store, age: u64, referenced: &std::collections::BTreeSet<String>) {
    if !archive::plain_dir(&store.root().join(RECYCLE)) { return; }
    let Ok(files) = fs::read_dir(store.root().join(RECYCLE)) else { return };
    let now = timestamp_ms();
    for file in files.flatten() {
        let name = file.file_name().to_string_lossy().into_owned();
        let Some((stamp, original)) = name.split_once('-') else { continue };
        let Ok(recycled) = stamp.parse::<u64>() else { continue };
        let asset = format!("recordings/{original}");
        #[cfg(windows)]
        let asset = asset.to_ascii_lowercase();
        if now.saturating_sub(recycled) > age && archive::safe_asset(&asset) && !referenced.contains(&asset)
            && archive::owns_path(&file.path()) && fs::remove_file(file.path()).is_ok()
        {
            archive::forget_path(&file.path());
        }
    }
}

/// JSON turns non-finite floats into null. A take with null gain or pan
/// cannot be loaded, even if it only occurs in the trash or upload queue.
pub(crate) fn validate_take_numbers(take: &crate::model::Take) -> Result<()> {
    ensure!(
        [take.volume, take.pan, take.pitch, take.effect_amount].into_iter().all(f32::is_finite)
            && [take.duration, take.audio_start, take.recorded_start, take.trim_start, take.trim_end]
                .into_iter().flatten().all(f64::is_finite)
            && take.quality.as_ref().is_none_or(|quality| quality.finite()),
        "Invalid take data"
    );
    if let Some(effects) = &take.effects {
        crate::model::validate_effects(effects)?;
    }
    Ok(())
}

/// The checks [`Library::save`] makes of a scene's trash, for callers that save later.
pub fn validate_trash(trash: &[Line]) -> Result<()> {
    ensure!(
        trash.len() <= crate::model::MAX_LINES,
        "Scene trash is too large"
    );
    for line in trash {
        ensure!(line.start.is_finite() && line.end.is_finite(), "Invalid line timing");
        ensure!(line.reference.as_deref().is_none_or(archive::safe_asset), "Invalid stored media path");
        for take in std::iter::once(&line.take).chain(&line.take_history) {
            validate_take_numbers(take)?;
            ensure!(take.asset.as_deref().is_none_or(archive::safe_asset), "Invalid stored media path");
        }
    }
    Ok(())
}

fn validate(scene: &Scene, trash: &[Line]) -> Result<()> {
    scene.validate()?;
    validate_trash(trash)?;
    ensure!(
        scene
            .asset_refs()
            .into_iter()
            .all(archive::safe_asset),
        "Invalid stored media path"
    );
    Ok(())
}

pub fn read_legacy(store: &Store) -> Result<Scene> {
    legacy_scene(store.root())
}

fn legacy_scene(root: &Path) -> Result<Scene> {
    let path = root.join("scene.json");
    ensure!(path.symlink_metadata()?.is_file(), "Expected a regular scene file");
    let scene: Scene = serde_json::from_reader(BufReader::new(File::open(path)?))?;
    validate(&scene, &[])?;
    Ok(scene)
}

/// An unreadable early project may still be the only record of its media.
/// A different application's JSON with the same filename is not a project.
fn legacy_for_inventory(root: &Path) -> Result<Option<Scene>> {
    let path = root.join("scene.json");
    match path.symlink_metadata() {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        meta => ensure!(meta?.is_file(), "Expected a regular scene file: {}", path.display()),
    }
    let bytes = fs::read(&path).with_context(|| format!("Reading {}", path.display()))?;
    let scene = match serde_json::from_slice::<Scene>(&bytes) {
        Ok(scene) => scene,
        Err(error) => {
            if let Ok(other) = serde_json::from_slice::<serde_json::Value>(&bytes)
                && ["lines", "roles", "media"].iter().all(|key| other.get(key).is_none())
            {
                return Ok(None);
            }
            return Err(error).with_context(|| format!("Reading {}", path.display()));
        }
    };
    validate(&scene, &[]).with_context(|| format!("Reading {}", path.display()))?;
    Ok(Some(scene))
}

/// Bytes free for this user on the drive holding `path`.
pub fn free_space(path: &Path) -> Option<u64> {
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        let wide: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
        let mut available = 0u64;
        unsafe {
            windows::Win32::Storage::FileSystem::GetDiskFreeSpaceExW(
                windows::core::PCWSTR(wide.as_ptr()),
                Some(&mut available),
                None,
                None,
            )
            .ok()?;
        }
        Some(available)
    }
    #[cfg(not(windows))]
    {
        let _ = path;
        None
    }
}

/// A drive lacks room for what an export or an import would write.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NoSpace {
    /// Bytes the operation may write, with the safety margin.
    pub needed: u64,
    /// Bytes free on the drive.
    pub free: u64,
}

impl std::fmt::Display for NoSpace {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "Not enough free space: about {} needed, {} available", size_text(self.needed), size_text(self.free))
    }
}

impl std::error::Error for NoSpace {}

/// Room left free beyond an estimate, for the file system and everything else running.
pub const SPACE_MARGIN: u64 = 64 * 1024 * 1024;

/// Whether `needed` bytes fit into `free` bytes (unknown: assumed to fit) with the margin.
pub fn check_space(needed: u64, free: Option<u64>) -> std::result::Result<(), NoSpace> {
    let needed = needed.saturating_add(SPACE_MARGIN);
    match free {
        Some(free) if free < needed => Err(NoSpace { needed, free }),
        _ => Ok(()),
    }
}

/// Refuses to start writing about `needed` bytes into the folder `dir` when its drive lacks
/// the room. A folder that does not exist yet is measured at its nearest existing parent.
pub fn ensure_space(dir: &Path, needed: u64) -> Result<()> {
    let existing = dir.ancestors().find(|path| path.is_dir()).unwrap_or(dir);
    Ok(check_space(needed, free_space(existing))?)
}

/// A byte count for people: megabytes below a gigabyte, gigabytes above.
pub fn size_text(bytes: u64) -> String {
    const MB: f64 = 1024.0 * 1024.0;
    let value = bytes as f64;
    if value >= 1024.0 * MB { format!("{:.1} GB", value / (1024.0 * MB)) } else { format!("{:.0} MB", (value / MB).ceil()) }
}

/// The project files of a workspace: media, recordings and the scene library.
fn workspace_files(
    root: &Path,
    active: &std::collections::BTreeSet<String>,
    mut unknown: impl FnMut(&Path, &str),
) -> Result<Vec<(PathBuf, String, u64)>> {
    let owned = project_files(root);
    #[cfg(windows)]
    let active: std::collections::BTreeSet<_> = active.iter().map(|name| name.to_ascii_lowercase()).collect();
    let mut files = Vec::new();
    // Early versions kept their one scene at the root. Taking its media
    // along without this document leaves both folders unusable.
    let legacy = root.join("scene.json");
    if owned.contains(&legacy) {
        let size = legacy.metadata()?.len();
        files.push((legacy, String::new(), size));
    }
    for subdir in FOLDERS {
        let from = root.join(subdir);
        if !from.is_dir() {
            continue;
        }
        ensure!(archive::plain_dir(&from), "Linked project folder: {}", from.display());
        for entry in fs::read_dir(from)? {
            let entry = entry?;
            if entry.file_type()?.is_file() {
                let path = entry.path();
                let name = format!("{subdir}/{}", entry.file_name().to_string_lossy());
                #[cfg(windows)]
                let name = name.to_ascii_lowercase();
                if owned.contains(&path) || (archive::safe_asset(&name) && active.contains(&name)) {
                    files.push((path, subdir.to_owned(), entry.metadata()?.len()));
                } else {
                    unknown(&path, subdir);
                }
            }
        }
    }
    Ok(files)
}

/// Why project data cannot move to a folder.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StorageError {
    /// The current folder is gone.
    Missing,
    /// One folder lies inside the other.
    Overlap,
    /// The destination already holds files.
    Occupied,
    /// The destination lacks free space.
    Space,
}

impl StorageError {
    /// The locale key of the explanation.
    pub fn key(self) -> &'static str {
        match self {
            StorageError::Missing => "storage.error.missing",
            StorageError::Overlap => "storage.error.overlap",
            StorageError::Occupied => "storage.error.occupied",
            StorageError::Space => "storage.error.space",
        }
    }
}

impl std::fmt::Display for StorageError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.key())
    }
}

impl std::error::Error for StorageError {}

/// Copies a workspace into `<parent>/Dubline` (`storage.*`): the destination must be
/// empty, outside the current folder and large enough. Reports copied and total bytes.
/// A copy that fails or is canceled removes what it wrote, so the folder can be chosen again.
pub fn copy_workspace(source: &Store, parent: &Path, progress: &dyn Fn(u64, u64) -> Result<()>) -> Result<PathBuf> {
    copy_workspace_with_active(source, parent, &Default::default(), progress)
}

pub(crate) fn copy_workspace_with_active(
    source: &Store,
    parent: &Path,
    active: &std::collections::BTreeSet<String>,
    progress: &dyn Fn(u64, u64) -> Result<()>,
) -> Result<PathBuf> {
    let source_root = fs::canonicalize(source.root()).map_err(|_| StorageError::Missing)?;
    fs::create_dir_all(parent)?;
    let parent = fs::canonicalize(parent)?;
    let destination = destination_for(&parent);
    ensure!(
        !destination.starts_with(&source_root) && !source_root.starts_with(&destination),
        StorageError::Overlap
    );
    let existed = destination.exists();
    if existed {
        ensure!(fs::read_dir(&destination)?.next().is_none(), StorageError::Occupied);
    }
    // A changed file can still be essential to a scene. Copy it without granting
    // permission to remove the original. Pending takes and undo may be the only
    // references to older files which have no ownership receipt.
    let mut needed = active.clone();
    let library = Library { root: source_root.join(LIBRARY) };
    if archive::plain_dir(&library.root) {
        needed.extend(library.all_references()?);
    } else if let Some(scene) = legacy_for_inventory(&source_root)? {
        needed.extend(references(&scene, &[]));
    }
    let files = workspace_files(&source_root, &needed, |_, _| {})?;
    let total: u64 = files.iter().map(|(_, _, size)| size).sum();
    if let Some(free) = free_space(&parent) {
        ensure!(free > total + 64 * 1024 * 1024, StorageError::Space);
    }
    let mut written = Vec::new();
    let result = (|| -> Result<()> {
        fs::create_dir_all(&destination)?;
        let mut done = 0u64;
        progress(0, total)?;
        for (path, subdir, size) in files {
            let to = destination.join(&subdir);
            fs::create_dir_all(&to)?;
            ensure!(archive::plain_dir(&to), "Linked destination: {}", to.display());
            let mut file = tempfile::NamedTempFile::new_in(&to)?;
            std::io::copy(&mut File::open(&path)?, file.as_file_mut())?;
            file.as_file().sync_all()?;
            let target = to.join(path.file_name().context("Unnamed file")?);
            file.persist_noclobber(&target).map_err(|failed| failed.error)?;
            archive::register_path(&target);
            written.push(target);
            done += size;
            progress(done, total)?;
        }
        for subdir in ["media", "recordings", LIBRARY] {
            fs::create_dir_all(destination.join(subdir))?;
        }
        Ok(())
    })();
    if let Err(error) = result {
        for path in written {
            // An unrelated replacement created while the copy ran must survive cancellation.
            if path == destination.join("scene.json") {
                // Root-level legacy scenes do not have ownership receipts.
                let _ = remove_verified_copy(&path, &source_root.join("scene.json"));
            } else if archive::owns_path(&path) && fs::remove_file(&path).is_ok() {
                archive::forget_path(&path);
            }
        }
        let _ = fs::remove_dir(destination.join(archive::OWNERSHIP));
        for subdir in FOLDERS {
            let _ = fs::remove_dir(destination.join(subdir));
        }
        if !existed {
            let _ = fs::remove_dir(&destination);
        }
        return Err(error);
    }
    Ok(crate::archive::simplified(&destination))
}

/// Whether `dir` already holds a scene library or an early single scene, so that it can be
/// used as it is instead of receiving a copy.
pub fn is_workspace(dir: &Path) -> bool {
    fs::read_dir(dir.join(LIBRARY)).is_ok_and(|mut files| {
        files.any(|file| file.is_ok_and(|file| scene_id(&file.path()).is_some()))
    }) || legacy_scene(dir).is_ok()
}

/// Checks that a folder can hold project data: it exists or can be created, and accepts a
/// file written to disk. The error names the folder and the system's reason.
pub fn check_writable(dir: &Path) -> Result<()> {
    use std::io::Write as _;
    (|| -> Result<()> {
        fs::create_dir_all(dir)?;
        let mut probe = tempfile::NamedTempFile::new_in(dir)?;
        probe.write_all(b"dubline")?;
        probe.as_file().sync_all()?;
        Ok(())
    })()
    .with_context(|| dir.display().to_string())
}

/// The `Dubline` folder that a move into `parent` creates.
pub fn destination_for(parent: &Path) -> PathBuf {
    if parent.file_name().is_some_and(|name| name == "Dubline") { parent.to_path_buf() } else { parent.join("Dubline") }
}

/// Compare the actual copies with bounded memory. On Windows block writes throughout
/// verification, and keep the destination open against replacement until removal.
fn remove_verified_copy(source: &Path, target: &Path) -> Result<()> {
    use std::io::Read;
    ensure!(fs::symlink_metadata(source)?.is_file() && fs::symlink_metadata(target)?.is_file(), "Expected regular files");
    let mut from = File::options();
    let mut to = File::options();
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        use windows::Win32::Storage::FileSystem::{DELETE, FILE_GENERIC_READ, FILE_SHARE_READ};
        from.share_mode(FILE_SHARE_READ.0).access_mode(FILE_GENERIC_READ.0 | DELETE.0);
        to.share_mode(FILE_SHARE_READ.0);
    }
    let mut a = from.read(true).open(source)?;
    let mut b = to.read(true).open(target)?;
    let mut remaining = a.metadata()?.len();
    ensure!(remaining == b.metadata()?.len(), "Length changed");
    let mut left = vec![0; 128 * 1024];
    let mut right = vec![0; left.len()];
    while remaining > 0 {
        let n = remaining.min(left.len() as u64) as usize;
        a.read_exact(&mut left[..n])?;
        b.read_exact(&mut right[..n])?;
        ensure!(left[..n] == right[..n], "Content changed");
        remaining -= n as u64;
    }
    #[cfg(windows)]
    {
        use std::os::windows::io::AsRawHandle;
        use windows::Win32::Foundation::HANDLE;
        use windows::Win32::Storage::FileSystem::{FILE_DISPOSITION_INFO, FileDispositionInfo, SetFileInformationByHandle};
        let disposition = FILE_DISPOSITION_INFO { DeleteFile: true };
        // SAFETY: the handle belongs to the still-open source file and disposition
        // outlives the call. Delete precisely the file we compared, even if a parent
        // directory was renamed while we read a long video.
        unsafe {
            SetFileInformationByHandle(
                HANDLE(a.as_raw_handle()), FileDispositionInfo,
                std::ptr::from_ref(&disposition).cast(), size_of::<FILE_DISPOSITION_INFO>() as u32,
            )?;
        }
    }
    #[cfg(not(windows))]
    fs::remove_file(source)?;
    drop(a);
    archive::forget_path(source);
    Ok(())
}

/// Copy late arrivals and remove only sources with a verified copy. Conflicts stay in
/// both folders so a concurrent edit in either folder cannot silently disappear.
pub fn finish_move(old: &Path, new: &Path) -> Vec<PathBuf> {
    finish_move_with_progress(old, new, &Default::default(), |_, _| {})
}

pub(crate) fn finish_move_with_progress(
    old: &Path,
    new: &Path,
    active: &std::collections::BTreeSet<String>,
    mut progress: impl FnMut(u64, u64),
) -> Vec<PathBuf> {
    let mut leftovers = Vec::new();
    if legacy_for_inventory(old).is_err() {
        return vec![old.to_owned()];
    }
    // A reference allows a copy, but cannot authorize deletion of a file
    // that was replaced outside Dubline, even in the currently open scene.
    let legacy = active.iter().filter(|name| archive::safe_asset(name)
        && !archive::registered_path(&old.join(name))).cloned().collect();
    let Ok(files) = workspace_files(old, &legacy, |path, subdir| {
        // An updated file may no longer match its ownership receipt. Report the conflict
        // if we made a copy of it, leaving all other unrelated files alone.
        if let Some(name) = path.file_name() && archive::owns_path(&new.join(subdir).join(name)) {
            leftovers.push(path.to_owned());
        }
    }) else { return vec![old.to_owned()] };
    // Never delete files when the destination disappeared or resolves back
    // to the source (e.g. a changed drive mapping since the initial copy).
    if !matches!((fs::canonicalize(old), fs::canonicalize(new)), (Ok(a), Ok(b)) if a != b) {
        return files.into_iter().map(|(path, _, _)| path).collect();
    }
    let total = files.iter().map(|(_, _, size)| size).sum();
    let mut done = 0;
    progress(done, total);
    for (path, subdir, size) in files {
        let Some(name) = path.file_name() else { continue };
        let dir = new.join(&subdir);
        let target = dir.join(name);
        let result = (|| -> Result<()> {
            ensure!(!archive::registered_path(&path) || archive::owns_path(&path), "Original changed");
            fs::create_dir_all(&dir)?;
            ensure!(archive::plain_dir(&dir), "Linked destination");
            if !target.try_exists()? {
                let mut file = archive::temp_in(&dir)?;
                std::io::copy(&mut File::open(&path)?, file.as_file_mut())?;
                file.as_file().sync_all()?;
                file.persist_noclobber(archive::long(&target)).map_err(|failed| failed.error)?;
                archive::register_path(&target);
            }
            remove_verified_copy(&path, &target)
        })();
        if result.is_err() {
            leftovers.push(path);
        }
        done += size;
        progress(done, total);
    }
    let _ = fs::remove_dir(old.join(archive::OWNERSHIP));
    leftovers
}

/// Removes the project files of a workspace that moved; returns what could not be removed.
pub fn remove_workspace_files(root: &Path) -> Vec<PathBuf> {
    let mut leftovers = Vec::new();
    for (path, _, _) in workspace_files(root, &Default::default(), |_, _| {}).unwrap_or_default() {
        if fs::remove_file(&path).is_err() {
            leftovers.push(path);
        } else {
            archive::forget_path(&path);
        }
    }
    let _ = fs::remove_dir(root.join(archive::OWNERSHIP));
    for subdir in FOLDERS {
        let _ = fs::remove_dir(root.join(subdir));
    }
    let _ = fs::remove_dir(root);
    leftovers
}

#[cfg(test)]
mod gc_tests {
    use super::*;

    #[test]
    fn manual_and_automatic_cleanup_only_touch_registered_cache_files() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let store = Store::new(dir.path().join("workspace"))?;
        let library = Library::open(&store)?;
        let old = std::time::SystemTime::now() - std::time::Duration::from_secs(3600);
        let unknown = format!("media/{}.mp4", Uuid::new_v4());
        let files = ["media/my-final-mix.wav", "recordings/my-song.wav", &unknown, "media/replaced.wav"];
        for name in files {
            let path = store.path(name)?;
            fs::write(&path, b"user file")?;
            if name == "media/replaced.wav" {
                store.register(name);
                fs::write(&path, b"replaced with user file")?;
            }
            File::options().write(true).open(path)?.set_modified(old)?;
        }
        let recent = store.path("media/cached.wav")?;
        fs::write(&recent, b"cache")?;
        File::options().write(true).open(&recent)?.set_modified(old + std::time::Duration::from_secs(600))?;
        archive::register_path(&recent);
        let reopened = Store::new(store.root().to_owned())?;
        assert_eq!(cache_usage(&reopened, &library, &Default::default()), 5);
        assert_eq!(collect_garbage(&reopened, &library, &Default::default(), 5)?, 0);
        assert_eq!(collect_garbage(&reopened, &library, &Default::default(), 0)?, 1);
        assert!(!recent.exists());
        for name in files {
            assert!(store.path(name)?.is_file(), "removed {name}");
        }
        Ok(())
    }

    #[test]
    fn garbage_collection_keeps_referenced_and_recent_files() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let store = Store::new(dir.path().join("workspace"))?;
        let library = Library::open(&store)?;
        let source = dir.path().join("clip.wav");
        fs::write(&source, b"RIFF")?;
        let used = store.add(&source, true)?;
        let orphan = store.add(&source, true)?;
        let mut scene = Scene::new("Scene".into());
        scene.roles.push("A".into());
        scene.lines.push(Line { id: 1, character: "A".into(), start: 0.0, end: 1.0, ..Line::default() });
        scene.lines[0].take.asset = Some(used.clone());
        scene.lines[0].take.id = Some("take".into());
        library.save(&Uuid::new_v4().to_string(), &scene, &[])?;
        // Recent files survive.
        assert_eq!(collect_garbage(&store, &library, &Default::default(), 0)?, 0);
        let old = std::time::SystemTime::now() - std::time::Duration::from_secs(3600);
        for name in [&used, &orphan] {
            File::options().write(true).open(store.path(name)?)?.set_modified(old)?;
            store.register(name);
        }
        assert!(cache_usage(&store, &library, &Default::default()) > 0);
        assert_eq!(collect_garbage(&store, &library, &Default::default(), u64::MAX)?, 0, "Within the limit the cache stays");
        assert_eq!(collect_garbage(&store, &library, &Default::default(), 0)?, 1);
        assert!(store.path(&used)?.exists() && !store.path(&orphan)?.exists());
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_finished_move_takes_late_files_along() {
        let old = tempfile::tempdir().unwrap();
        let new = tempfile::tempdir().unwrap();
        for dir in ["recordings", "packs"] {
            fs::create_dir_all(old.path().join(dir)).unwrap();
            fs::create_dir_all(new.path().join(dir)).unwrap();
        }
        // Copied before the switch, and a take that arrived during the copy.
        fs::write(old.path().join("recordings").join("a.wav"), b"aaaa").unwrap();
        fs::write(new.path().join("recordings").join("a.wav"), b"aaaa").unwrap();
        fs::write(old.path().join("recordings").join("late.wav"), b"late").unwrap();
        fs::write(old.path().join("packs").join("pack.zip"), b"zip").unwrap();
        for name in ["recordings/a.wav", "recordings/late.wav", "packs/pack.zip"] {
            archive::register_path(&old.path().join(name));
        }
        assert!(finish_move(old.path(), new.path()).is_empty());
        assert_eq!(fs::read(new.path().join("recordings").join("late.wav")).unwrap(), b"late");
        assert_eq!(fs::read(new.path().join("packs").join("pack.zip")).unwrap(), b"zip");
        assert!(!old.path().join("recordings").join("late.wav").exists());
        check_writable(new.path()).unwrap();
        // A file that is not a directory cannot become the storage folder.
        assert!(check_writable(&new.path().join("packs").join("pack.zip")).is_err());
    }

    #[test]
    fn a_canceled_move_leaves_the_destination_usable() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let source = Store::new(temp.path().join("source"))?;
        let library = Library::open(&source)?;
        library.save(&Uuid::new_v4().to_string(), &Scene::new("First".into()), &[])?;
        fs::write(source.root().join("recordings").join("a.wav"), b"RIFF")?;
        archive::register_path(&source.root().join("recordings/a.wav"));
        let target = temp.path().join("destination");
        let calls = std::cell::Cell::new(0);
        let cancel = |_: u64, _: u64| {
            calls.set(calls.get() + 1);
            ensure!(calls.get() < 2, "Import canceled");
            Ok(())
        };
        assert!(copy_workspace(&source, &target, &cancel).is_err());
        assert!(!target.join("Dubline").exists(), "The partial copy is gone");
        let moved = copy_workspace(&source, &target, &|_, _| Ok(()))?;
        assert!(moved.join("recordings").join("a.wav").is_file());
        assert!(is_workspace(&moved) && !is_workspace(source.root().join("media").as_path()));
        Ok(())
    }

    #[test]
    fn stores_multiple_scenes_and_moves_a_copy() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let source = Store::new(temp.path().join("source"))?;
        let library = Library::open(&source)?;
        let scene = Scene::new("First".into());
        let id = Uuid::new_v4().to_string();
        library.save(&id, &scene, &[])?;
        library.save(
            &Uuid::new_v4().to_string(),
            &Scene::new("Другий".into()),
            &[],
        )?;
        let target = temp.path().join("destination");
        let moved = copy_workspace(&source, &target, &|_, _| Ok(()))?;
        assert_eq!(moved, crate::archive::simplified(&fs::canonicalize(&target)?.join("Dubline")));
        assert_eq!(library.list()?.len(), 2);
        let migrated = Library::open(&Store::new(moved.clone())?)?;
        assert_eq!(migrated.list()?.len(), 2);
        assert_eq!(migrated.read(&id)?.scene, scene);
        let again = copy_workspace(&source, &target, &|_, _| Ok(())).err();
        assert_eq!(again.and_then(|error| error.downcast_ref::<StorageError>().copied()), Some(StorageError::Occupied));
        assert!(remove_workspace_files(source.root()).is_empty());
        assert!(!source.root().join(LIBRARY).exists());
        Ok(())
    }
}
