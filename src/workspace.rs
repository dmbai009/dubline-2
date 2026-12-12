use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::fs::{self, File};
use std::io::BufReader;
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

#[derive(Clone, Debug, PartialEq, Eq)]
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
        archive::atomic_write(&self.path(id)?, |file| {
            serde_json::to_writer(
                file,
                &Snapshot {
                    scene,
                    trash,
                    modified: timestamp_ms(),
                },
            )?;
            Ok(())
        })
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
pub fn collect_garbage(
    store: &Store,
    library: &Library,
    keep: &std::collections::BTreeSet<String>,
) -> Result<usize> {
    let mut referenced = keep.clone();
    for entry in library.list()? {
        let document = library.read(&entry.id)?;
        referenced.extend(references(&document.scene, &document.trash));
    }
    let mut removed = 0;
    for folder in ["media", "recordings"] {
        let Ok(files) = fs::read_dir(store.root().join(folder)) else {
            continue;
        };
        for file in files.flatten() {
            let name = format!("{folder}/{}", file.file_name().to_string_lossy());
            let Ok(meta) = file.metadata() else { continue };
            let young = meta
                .modified()
                .ok()
                .and_then(|time| time.elapsed().ok())
                .is_none_or(|age| age.as_secs() < 600);
            if !meta.is_file() || young || referenced.contains(&name) || !archive::safe_asset(&name) {
                continue;
            }
            if fs::remove_file(file.path()).is_ok() {
                removed += 1;
            }
        }
    }
    Ok(removed)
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

pub fn copy_workspace(source: &Store, destination: &Path) -> Result<()> {
    let source_root = fs::canonicalize(source.root())?;
    fs::create_dir_all(destination)?;
    let destination = fs::canonicalize(destination)?;
    ensure!(
        !destination.starts_with(&source_root) && !source_root.starts_with(&destination),
        "Choose a folder outside the current workspace"
    );
    for subdir in ["media", "recordings", LIBRARY] {
        let from = source_root.join(subdir);
        let to = destination.join(subdir);
        fs::create_dir_all(&to)?;
        if !from.is_dir() {
            continue;
        }
        for entry in fs::read_dir(from)? {
            let entry = entry?;
            if !entry.file_type()?.is_file() {
                continue;
            }
            let output = to.join(entry.file_name());
            let mut input = File::open(entry.path())?;
            if output.exists() {
                let expected = archive::copy_hash(&mut input, &mut std::io::sink())?;
                let actual = archive::copy_hash(&mut File::open(&output)?, &mut std::io::sink())?;
                ensure!(
                    expected == actual,
                    "Different file already exists at {}",
                    output.display()
                );
                continue;
            }
            let mut file = tempfile::NamedTempFile::new_in(&to)?;
            std::io::copy(&mut input, file.as_file_mut())?;
            file.as_file().sync_all()?;
            file.persist_noclobber(output)?;
        }
    }
    Ok(())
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
        assert_eq!(collect_garbage(&store, &library, &Default::default())?, 0);
        let old = std::time::SystemTime::now() - std::time::Duration::from_secs(3600);
        for name in [&used, &orphan] {
            File::options().write(true).open(store.path(name)?)?.set_modified(old)?;
        }
        assert_eq!(collect_garbage(&store, &library, &Default::default())?, 1);
        assert!(store.path(&used)?.exists() && !store.path(&orphan)?.exists());
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
        copy_workspace(&source, &target)?;
        assert_eq!(library.list()?.len(), 2);
        let migrated = Library::open(&Store::new(target)?)?;
        assert_eq!(migrated.list()?.len(), 2);
        assert_eq!(migrated.read(&id)?.scene, scene);
        Ok(())
    }
}
