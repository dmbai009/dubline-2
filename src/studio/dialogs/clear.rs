//! Deleting everything Dubline keeps on this computer. The projects folder is chosen by the
//! person and may hold their own files, so only files known to be Dubline's are removed, and
//! folders only once they are empty.
use super::*;
use std::io;

/// The files Dubline writes next to its settings; `pending-take.json` is from earlier versions.
const DATA_FILES: [&str; 8] = [
    "settings.json",
    "settings.json.bak",
    "crash.log",
    "crash.old.log",
    "crash.new",
    "edit-queue.json",
    "retake-drafts.json",
    "pending-take.json",
];

/// Gather managed files, never guessing from a .tmp prefix or a UUID. A leftover
/// receipt is harmless even after a crash removed its media before its receipt.
fn project_files(root: &Path) -> (Vec<PathBuf>, Vec<PathBuf>) {
    let mut files: Vec<_> = workspace::project_files(root).into_iter().collect();
    files.extend(archive::ownership_files(root));
    let folders = workspace::FOLDERS.iter().copied().chain([archive::OWNERSHIP])
        .map(|folder| root.join(folder)).filter(|dir| archive::plain_dir(dir))
        .chain([root.to_owned()]).collect();
    (files, folders)
}

fn collect(dir: &Path, found: &mut Vec<PathBuf>, ours: impl Fn(&str) -> bool) {
    if !archive::plain_dir(dir) { return; }
    for file in fs::read_dir(dir).into_iter().flatten().flatten() {
        if file.file_type().is_ok_and(|kind| kind.is_file()) && ours(&file.file_name().to_string_lossy()) {
            found.push(file.path());
        }
    }
}

/// Removes a file; one that a decoder or a scan is just letting go of gets a moment.
fn remove(path: &Path) -> io::Result<()> {
    let mut attempt = 0;
    loop {
        match fs::remove_file(path) {
            Err(error) if error.kind() != io::ErrorKind::NotFound && attempt < 10 => {
                attempt += 1;
                std::thread::sleep(Duration::from_millis(50));
            }
            Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
            _ => return Ok(()),
        }
    }
}

/// Deletes the projects in `store` and everything in the settings folder `data`, leaving
/// files that are not Dubline's. Goes on after a file that cannot be deleted and reports
/// the first one.
pub(super) fn clear(store: &Path, data: &Path) -> Result<()> {
    let (mut files, mut folders) = project_files(store);
    // The default projects folder keeps its projects when another folder is used instead.
    let default = data.join("workspace");
    if default != store {
        let (more, made) = project_files(&default);
        files.extend(more);
        folders.extend(made);
    }
    collect(&data.join("pending-takes"), &mut files, |name| {
        name.strip_suffix(".json").is_some_and(|id| id.len() == 36 && Uuid::parse_str(id).is_ok())
    });
    folders.push(data.join("pending-takes"));
    collect(data, &mut files, |name| {
        DATA_FILES.contains(&name)
            || name.strip_prefix("edit-queue.").and_then(|rest| rest.strip_suffix(".json.bak"))
                .is_some_and(|id| id.len() == 36 && Uuid::parse_str(id).is_ok())
    });
    folders.push(data.to_owned());
    super::super::setup::clean_leftovers(data);
    let mut failed = None;
    for path in files {
        if let Err(error) = remove(&path) {
            failed.get_or_insert_with(|| anyhow::anyhow!("{}: {error}", path.display()));
        }
    }
    // A folder that is not empty stays.
    for folder in folders {
        let _ = fs::remove_dir(folder);
    }
    failed.map_or(Ok(()), Err)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(path: PathBuf) -> Result<PathBuf> {
        fs::create_dir_all(path.parent().context("a folder")?)?;
        fs::write(&path, b"content")?;
        Ok(path)
    }

    fn managed(path: PathBuf) -> Result<PathBuf> {
        let path = write(path)?;
        archive::register_path(&path);
        Ok(path)
    }

    fn pack(path: PathBuf, entry: &str) -> Result<PathBuf> {
        fs::create_dir_all(path.parent().context("a folder")?)?;
        let mut zip = zip::ZipWriter::new(fs::File::create(&path)?);
        zip.start_file(entry, archive::options(true, 0))?;
        io::Write::write_all(&mut zip, b"content")?;
        zip.finish()?;
        Ok(path)
    }

    #[test]
    fn only_what_dubline_made_is_deleted() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let (projects, data) = (dir.path().join("Dubline"), dir.path().join("data"));
        let id = || Uuid::new_v4().to_string();
        let library = Library::open(&Store::new(projects.clone())?)?;
        let mut scene = Scene::new("Mine".into());
        scene.media.video = Some("media/older-name.mp4".into());
        library.save(&id(), &scene, &[])?;
        let legacy = projects.join("scene.json");
        fs::write(&legacy, serde_json::to_vec(&scene)?)?;
        let mut ours = vec![
            managed(projects.join("scenes").join(format!("{}.json", id())))?,
            legacy,
            write(projects.join("media").join("older-name.mp4"))?,
            managed(projects.join("media").join(format!("{}.mp4", id())))?,
            managed(projects.join("media").join(".tmpA1b2C3.mp4"))?,
            managed(projects.join("recordings").join(format!("{}.wav", id())))?,
            managed(projects.join("recordings").join(format!("{}.partial.wav", id())))?,
            managed(projects.join("recordings").join(format!("{}.partial.json", id())))?,
            managed(projects.join("recycle").join(format!("1700000000000-{}.wav", id())))?,
            pack(projects.join("packs").join("voxalike-episode.zip"), "Episode/dub_video.mp4")?,
            write(data.join("pending-takes").join(format!("{}.json", id())))?,
            write(data.join(format!("edit-queue.{}.json.bak", id())))?,
            write(data.join("audio-check").join("check-1.wav"))?,
            // Projects left in the default folder.
            managed(data.join("workspace").join("media").join(format!("{}.mp4", id())))?,
        ];
        for name in DATA_FILES {
            ours.push(write(data.join(name))?);
        }
        let theirs = [
            write(projects.join("final cut.mp4"))?,
            write(projects.join("Holiday").join("beach.jpg"))?,
            write(projects.join("media").join("beach.mp4"))?,
            write(projects.join("media").join("d41d8cd98f00b204e9800998ecf8427e.mp4"))?,
            write(projects.join("recordings").join("song.wav"))?,
            write(projects.join("scenes").join("script.json"))?,
            write(projects.join("scenes").join("d41d8cd98f00b204e9800998ecf8427e.json"))?,
            write(projects.join("scenes").join("Act 1").join("notes.txt"))?,
            write(projects.join("recycle").join("old photo.png"))?,
            pack(projects.join("packs").join("photos.zip"), "beach.jpg")?,
            write(data.join("notes.txt"))?,
            write(data.join("edit-queue.personal.json.bak"))?,
        ];
        clear(&projects, &data)?;
        for path in ours {
            assert!(!path.exists(), "{} is left", path.display());
        }
        for path in theirs {
            assert!(path.exists(), "{} is gone", path.display());
        }
        assert!(!data.join("workspace").exists() && !data.join("pending-takes").exists(), "Empty folders go");
        Ok(())
    }

    #[test]
    fn reset_spares_unrelated_names_even_when_they_resemble_our_own() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let data = dir.path().join("data");
        let projects = dir.path().join("Dubline");
        let id = Uuid::new_v4();
        let files = [
            write(projects.join("scene.json"))?,
            write(projects.join("media/.tmp-personal.txt"))?,
            write(projects.join("media/.tmpA1b2C3.mp4"))?,
            write(projects.join("media").join(format!("{id}.mp4")))?,
            write(projects.join("recordings").join(format!("{id}.notes")))?,
            write(projects.join("recordings").join(format!("{id}.{id}.wav.bak")))?,
            write(projects.join("scenes").join(format!("{id}.json")))?,
            write(projects.join("recycle").join(format!("1700000000000-{id}.wav")))?,
            pack(projects.join("packs/backup.zip"), "dub_video.mp4")?,
            write(projects.join(archive::OWNERSHIP).join("personal.txt"))?,
        ];
        clear(&projects, &data)?;
        for path in files {
            assert!(path.exists(), "{} is gone", path.display());
        }
        Ok(())
    }

    #[test]
    fn a_folder_with_nothing_else_goes_too() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let data = dir.path().join("data");
        let store = Store::new(data.join("workspace"))?;
        Library::open(&store)?.save(&Uuid::new_v4().to_string(), &Scene::new("Mine".into()), &[])?;
        write(data.join("settings.json"))?;
        clear(store.root(), &data)?;
        assert!(!data.exists());
        // Nothing to delete is no failure.
        clear(store.root(), &data)
    }
}
