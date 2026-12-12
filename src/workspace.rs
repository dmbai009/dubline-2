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
        for file in fs::read_dir(&self.root)? {
            let file = file?;
            if !file.file_type()?.is_file() {
                continue;
            }
            let path = file.path();
            let Some(id) = path.file_stem().and_then(|name| name.to_str()) else {
                continue;
            };
            if path.extension().is_none_or(|ext| ext != "json") || Uuid::parse_str(id).is_err() {
                continue;
            }
            let file = BufReader::new(
                File::open(&path).with_context(|| format!("Opening {}", path.display()))?,
            );
            if let Ok(record) = serde_json::from_reader::<_, Summary>(file) {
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
                });
            }
        }
        entries.sort_by(|a, b| b.modified.cmp(&a.modified).then(a.id.cmp(&b.id)));
        Ok(entries)
    }

    pub fn read(&self, id: &str) -> Result<Document> {
        let record: Document =
            serde_json::from_reader(BufReader::new(File::open(self.path(id)?)?))?;
        validate(&record.scene, &record.trash)?;
        Ok(record)
    }

    /// Removes a scene document; its media is reclaimed by [`collect_garbage`].
    pub fn delete(&self, id: &str) -> Result<()> {
        fs::remove_file(self.path(id)?)?;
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
        archive::atomic_write(&self.path(id)?, |file| Ok(file.write_all(&bytes)?))
    }
}

/// Assets referenced by a scene and its trash.
pub fn references(scene: &Scene, trash: &[Line]) -> std::collections::BTreeSet<String> {
    let mut refs: std::collections::BTreeSet<String> =
        scene.asset_refs().into_iter().map(str::to_owned).collect();
    for line in trash.iter().chain(&scene.lines) {
        refs.extend(line.reference.iter().cloned());
        for take in std::iter::once(&line.take).chain(&line.take_history) {
            refs.extend(take.asset.iter().cloned());
        }
    }
    refs
}

/// Deletes media and recordings that no scene of the library, nor `keep`, references.
/// Files younger than ten minutes are kept so imports and uploads in progress survive.
/// Files no saved scene (nor `keep`) refers to: the media cache of rooms and leftovers,
/// as (path, bytes, last change), newest first. Files younger than ten minutes are skipped.
fn unreferenced(store: &Store, library: &Library, keep: &std::collections::BTreeSet<String>) -> Result<Vec<(PathBuf, u64, std::time::SystemTime)>> {
    let mut referenced = keep.clone();
    for entry in library.list()? {
        let document = library.read(&entry.id)?;
        referenced.extend(references(&document.scene, &document.trash));
    }
    let mut found = Vec::new();
    for folder in ["media", "recordings"] {
        let Ok(files) = fs::read_dir(store.root().join(folder)) else {
            continue;
        };
        for file in files.flatten() {
            let name = format!("{folder}/{}", file.file_name().to_string_lossy());
            let Ok(meta) = file.metadata() else { continue };
            let modified = meta.modified().unwrap_or(std::time::UNIX_EPOCH);
            let young = modified.elapsed().map_or(true, |age| age.as_secs() < 600);
            if !meta.is_file() || young || referenced.contains(&name) || !archive::safe_asset(&name) {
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
    unreferenced(store, library, keep).map(|files| files.iter().map(|(_, size, _)| size).sum()).unwrap_or(0)
}

/// Trims the media cache to `limit` bytes, removing the oldest files first; returns how many went.
pub fn collect_garbage(
    store: &Store,
    library: &Library,
    keep: &std::collections::BTreeSet<String>,
    limit: u64,
) -> Result<usize> {
    let mut kept = 0u64;
    let mut removed = 0;
    for (path, size, _) in unreferenced(store, library, keep)? {
        if kept + size <= limit {
            kept += size;
            continue;
        }
        if fs::remove_file(path).is_ok() {
            removed += 1;
        }
    }
    Ok(removed)
}

/// The checks [`Library::save`] makes of a scene's trash, for callers that save later.
pub fn validate_trash(trash: &[Line]) -> Result<()> {
    ensure!(
        trash.len() <= crate::model::MAX_LINES,
        "Scene trash is too large"
    );
    ensure!(
        trash
            .iter()
            .flat_map(|line| {
                line.reference.iter().chain(
                    std::iter::once(&line.take)
                        .chain(&line.take_history)
                        .filter_map(|take| take.asset.as_ref()),
                )
            })
            .all(|name| archive::safe_asset(name)),
        "Invalid stored media path"
    );
    Ok(())
}

fn validate(scene: &Scene, trash: &[Line]) -> Result<()> {
    scene.validate()?;
    ensure!(
        trash.len() <= crate::model::MAX_LINES,
        "Scene trash is too large"
    );
    let restored = trash
        .iter()
        .flat_map(|line| {
            line.reference.iter().chain(
                std::iter::once(&line.take)
                    .chain(&line.take_history)
                    .filter_map(|take| take.asset.as_ref()),
            )
        })
        .map(String::as_str);
    ensure!(
        scene
            .asset_refs()
            .into_iter()
            .chain(restored)
            .all(archive::safe_asset),
        "Invalid stored media path"
    );
    Ok(())
}

pub fn read_legacy(store: &Store) -> Result<Scene> {
    let scene: Scene =
        serde_json::from_reader(BufReader::new(File::open(store.root().join("scene.json"))?))?;
    validate(&scene, &[])?;
    Ok(scene)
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

/// The project files of a workspace: media, recordings and the scene library.
fn workspace_files(root: &Path) -> Result<Vec<(PathBuf, String, u64)>> {
    let mut files = Vec::new();
    // Saved Voxalike packs travel with the projects too.
    for subdir in ["media", "recordings", LIBRARY, "packs"] {
        let from = root.join(subdir);
        if !from.is_dir() {
            continue;
        }
        for entry in fs::read_dir(from)? {
            let entry = entry?;
            if entry.file_type()?.is_file() {
                files.push((entry.path(), subdir.to_owned(), entry.metadata()?.len()));
            }
        }
    }
    Ok(files)
}

/// Copies a workspace into `<parent>/Dubline` (`storage.*`): the destination must be
/// empty, outside the current folder and large enough. Reports copied and total bytes.
pub fn copy_workspace(source: &Store, parent: &Path, progress: &dyn Fn(u64, u64) -> Result<()>) -> Result<PathBuf> {
    let source_root = fs::canonicalize(source.root()).map_err(|_| anyhow::anyhow!("storage.error.missing"))?;
    fs::create_dir_all(parent)?;
    let parent = fs::canonicalize(parent)?;
    let destination = destination_for(&parent);
    ensure!(
        !destination.starts_with(&source_root) && !source_root.starts_with(&destination),
        "storage.error.overlap"
    );
    if destination.exists() {
        ensure!(fs::read_dir(&destination)?.next().is_none(), "storage.error.occupied");
    }
    let files = workspace_files(&source_root)?;
    let total: u64 = files.iter().map(|(_, _, size)| size).sum();
    if let Some(free) = free_space(&parent) {
        ensure!(free > total + 64 * 1024 * 1024, "storage.error.space");
    }
    fs::create_dir_all(&destination)?;
    let mut done = 0u64;
    progress(0, total)?;
    for (path, subdir, size) in files {
        let to = destination.join(&subdir);
        fs::create_dir_all(&to)?;
        let mut file = tempfile::NamedTempFile::new_in(&to)?;
        std::io::copy(&mut File::open(&path)?, file.as_file_mut())?;
        file.as_file().sync_all()?;
        file.persist_noclobber(to.join(path.file_name().context("Unnamed file")?))?;
        done += size;
        progress(done, total)?;
    }
    for subdir in ["media", "recordings", LIBRARY] {
        fs::create_dir_all(destination.join(subdir))?;
    }
    Ok(destination)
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

/// Completes a move after the copy: files that appeared in `old` meanwhile (a take that arrived
/// during the copy) are copied too, then each old file is removed once its copy is in place.
/// Returns the files that stay in the old folder.
pub fn finish_move(old: &Path, new: &Path) -> Vec<PathBuf> {
    let mut leftovers = Vec::new();
    for (path, subdir, size) in workspace_files(old).unwrap_or_default() {
        let Some(name) = path.file_name() else { continue };
        let target = new.join(&subdir).join(name);
        let copied = match fs::metadata(&target) {
            Ok(meta) => meta.len() == size,
            Err(_) => (|| -> Result<()> {
                fs::create_dir_all(new.join(&subdir))?;
                let mut file = tempfile::NamedTempFile::new_in(new.join(&subdir))?;
                std::io::copy(&mut File::open(&path)?, file.as_file_mut())?;
                file.as_file().sync_all()?;
                file.persist_noclobber(&target)?;
                Ok(())
            })()
            .is_ok(),
        };
        if !copied || fs::remove_file(&path).is_err() {
            leftovers.push(path);
        }
    }
    leftovers
}

/// Removes the project files of a workspace that moved; returns what could not be removed.
pub fn remove_workspace_files(root: &Path) -> Vec<PathBuf> {
    let mut leftovers = Vec::new();
    for (path, _, _) in workspace_files(root).unwrap_or_default() {
        if fs::remove_file(&path).is_err() {
            leftovers.push(path);
        }
    }
    for subdir in ["media", "recordings", LIBRARY] {
        let _ = fs::remove_dir(root.join(subdir));
    }
    let _ = fs::remove_dir(root);
    leftovers
}

#[cfg(test)]
mod gc_tests {
    use super::*;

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
        assert!(finish_move(old.path(), new.path()).is_empty());
        assert_eq!(fs::read(new.path().join("recordings").join("late.wav")).unwrap(), b"late");
        assert_eq!(fs::read(new.path().join("packs").join("pack.zip")).unwrap(), b"zip");
        assert!(!old.path().join("recordings").join("late.wav").exists());
        check_writable(new.path()).unwrap();
        // A file that is not a directory cannot become the storage folder.
        assert!(check_writable(&new.path().join("packs").join("pack.zip")).is_err());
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
        assert_eq!(moved, fs::canonicalize(&target)?.join("Dubline"));
        assert_eq!(library.list()?.len(), 2);
        let migrated = Library::open(&Store::new(moved.clone())?)?;
        assert_eq!(migrated.list()?.len(), 2);
        assert_eq!(migrated.read(&id)?.scene, scene);
        let again = copy_workspace(&source, &target, &|_, _| Ok(())).err().map(|error| error.to_string());
        assert_eq!(again.as_deref(), Some("storage.error.occupied"));
        assert!(remove_workspace_files(source.root()).is_empty());
        assert!(!source.root().join(LIBRARY).exists());
        Ok(())
    }
}
