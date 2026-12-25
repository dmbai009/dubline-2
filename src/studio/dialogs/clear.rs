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

/// Whether the name before the first dot is an identifier, as Dubline names what it stores
/// (`<id>.mp4`, `<id>.partial.wav`). Only the form with hyphens counts: a checksum, which
/// other programs name files by, would pass for the one without.
fn identified(name: &str) -> bool {
    let id = name.split('.').next().unwrap_or_default();
    id.len() == 36 && Uuid::parse_str(id).is_ok()
}

/// A file being written when Dubline or the computer stopped.
fn unfinished(name: &str) -> bool {
    name.starts_with(".tmp")
}

/// A deleted recording: when it was recycled and its former name.
fn recycled(name: &str) -> bool {
    name.split_once('-').is_some_and(|(stamp, original)| stamp.parse::<u64>().is_ok() && archive::safe_asset(&format!("recordings/{original}")))
}

/// A ZIP with a dub video, which every saved pack has.
fn is_pack(path: &Path) -> bool {
    let Some(zip) = fs::File::open(path).ok().and_then(|file| zip::ZipArchive::new(file).ok()) else { return false };
    zip.file_names().any(|name| {
        let name = name.rsplit(['/', '\\']).next().unwrap_or_default();
        name.eq_ignore_ascii_case("dub_video.mp4") || name.eq_ignore_ascii_case("dub_video.webm")
    })
}

/// The files directly in `dir` that `ours` recognizes by name and path.
fn collect(dir: &Path, found: &mut Vec<PathBuf>, ours: impl Fn(&str, &Path) -> bool) {
    for file in fs::read_dir(dir).into_iter().flatten().flatten() {
        let path = file.path();
        let name = file.file_name().to_string_lossy().into_owned();
        if file.file_type().is_ok_and(|kind| kind.is_file()) && (unfinished(&name) || ours(&name, &path)) {
            found.push(path);
        }
    }
}

/// What a projects folder holds of Dubline's: the files, and the folders it made for them.
fn project_files(root: &Path) -> (Vec<PathBuf>, Vec<PathBuf>) {
    let mut files = Vec::new();
    let scenes = root.join("scenes");
    collect(&scenes, &mut files, |name, _| identified(name));
    // Media a scene uses is Dubline's whatever its name.
    let mut used = BTreeSet::new();
    for scene in &files {
        if let Ok(document) = fs::read(scene).map_err(anyhow::Error::from).and_then(|bytes| Ok(serde_json::from_slice::<workspace::Document>(&bytes)?)) {
            used.extend(workspace::references(&document.scene, &document.trash));
        }
    }
    for folder in ["media", "recordings"] {
        collect(&root.join(folder), &mut files, |name, _| identified(name) || used.contains(&format!("{folder}/{name}")));
    }
    collect(&root.join("packs"), &mut files, |_, path| is_pack(path));
    collect(&root.join(workspace::RECYCLE), &mut files, |name, _| recycled(name));
    // The only scene of early versions.
    files.extend(Some(root.join("scene.json")).filter(|path| path.is_file()));
    let folders = ["media", "recordings", "packs", workspace::RECYCLE].map(|folder| root.join(folder));
    (files, folders.into_iter().chain([scenes, root.to_owned()]).collect())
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
    collect(&data.join("pending-takes"), &mut files, |name, _| identified(name));
    folders.push(data.join("pending-takes"));
    collect(data, &mut files, |name, _| DATA_FILES.contains(&name));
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
        let mut ours = vec![
            write(projects.join("scenes").join(format!("{}.json", id())))?,
            write(projects.join("scene.json"))?,
            write(projects.join("media").join("older-name.mp4"))?,
            write(projects.join("media").join(format!("{}.mp4", id())))?,
            write(projects.join("media").join(".tmpA1b2C3.mp4"))?,
            write(projects.join("recordings").join(format!("{}.wav", id())))?,
            write(projects.join("recordings").join(format!("{}.partial.wav", id())))?,
            write(projects.join("recordings").join(format!("{}.partial.json", id())))?,
            write(projects.join("recycle").join(format!("1700000000000-{}.wav", id())))?,
            pack(projects.join("packs").join("Any name.zip"), "Episode/dub_video.mp4")?,
            write(data.join("pending-takes").join(format!("{}.json", id())))?,
            write(data.join("audio-check").join("check-1.wav"))?,
            // Projects left in the default folder.
            write(data.join("workspace").join("media").join(format!("{}.mp4", id())))?,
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
