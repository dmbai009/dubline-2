use crate::model::{Noise, PitchMode, Scene};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use tempfile::NamedTempFile;
use uuid::Uuid;
use zip::{CompressionMethod, ZipArchive, ZipWriter, write::SimpleFileOptions};

pub const MANIFEST_LIMIT: u64 = 8 * 1024 * 1024;
/// The project format Dub scenes are written in; every reader since version 15 opens it.
const DUB_FORMAT: u8 = 15;
/// The project format of Free scenes (tracks and clips, video optional). Readers before it
/// refuse such projects as an unsupported format instead of opening them without their clips.
const FREE_FORMAT: u8 = 16;
const ENTRY_LIMIT: usize = 10_000;
pub const AUDIO_EXTENSIONS: &[&str] = &["m4a", "aac", "mp3", "wav", "ogg", "oga", "opus", "flac"];
/// Videos a scene can be made from.
pub const VIDEO_EXTENSIONS: &[&str] = &["mp4", "m4v", "mov", "mkv", "webm", "avi", "ts", "m2ts", "mts", "mpg", "mpeg"];
/// Videos as a project stores them: QuickTime and M4V files are kept as
/// `.mp4`, which Media Foundation opens with the same MPEG-4 source and
/// every Dubline version accepts. AVI and MPEG streams (camcorder `.m2ts`
/// and `.mts` as `.ts`, `.mpeg` as `.mpg`) are kept only as the original of
/// a working copy (see [`shared_as_is`]).
const STORED_VIDEO_EXTENSIONS: &[&str] = &["mp4", "mkv", "webm", "avi", "ts", "mpg"];

/// Whether a video of this file type may be shared with a room as it is: other
/// Dubline versions read MP4, Matroska and WebM; others always get a working copy.
pub fn shared_as_is(path: &Path) -> bool {
    matches!(extension(path).as_deref(), Some("mp4" | "m4v" | "mov" | "mkv" | "webm"))
}

/// The extension a file of this extension is stored under.
fn stored_extension(ext: &str) -> &str {
    match ext {
        "mov" | "m4v" => "mp4",
        "m2ts" | "mts" => "ts",
        "mpeg" => "mpg",
        other => other,
    }
}

/// Whether a video is a Matroska or WebM file (which may carry subtitles).
pub fn is_matroska(path: &Path) -> bool {
    matches!(extension(path).as_deref(), Some("mkv" | "webm"))
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Asset {
    pub path: String,
    pub size: u64,
    pub sha256: String,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Manifest {
    format: String,
    format_version: u8,
    project: Scene,
    assets: Vec<Asset>,
}

#[derive(Clone, Debug)]
pub struct Store {
    root: PathBuf,
}

impl Store {
    pub fn new(root: PathBuf) -> Result<Self> {
        let root = simplified(&root);
        for dir in ["media", "recordings"] {
            fs::create_dir_all(root.join(dir))?;
        }
        Ok(Self { root })
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn path(&self, asset: &str) -> Result<PathBuf> {
        ensure!(safe_asset(asset), "Invalid asset path");
        Ok(self.root.join(asset))
    }

    pub fn allocate(&self, ext: &str, recording: bool) -> Result<(String, NamedTempFile)> {
        let key = format!(
            "{}/{}.{ext}",
            if recording { "recordings" } else { "media" },
            Uuid::new_v4()
        );
        let target = self.path(&key)?;
        // Media Foundation uses the extension when probing a staged video.
        let mut builder = tempfile::Builder::new();
        let suffix = format!(".{ext}");
        if STORED_VIDEO_EXTENSIONS.contains(&ext) {
            builder.suffix(&suffix);
        }
        Ok((key, builder.tempfile_in(long(parent(&target)))?))
    }

    pub fn add(&self, source: &Path, recording: bool) -> Result<String> {
        let ext = extension(source).context("File has no supported extension")?;
        let (key, mut temp) = self.allocate(stored_extension(&ext), recording)?;
        let bytes = io::copy(&mut File::open(source)?, &mut temp)?;
        ensure!(bytes > 0, "Empty media");
        self.commit(&key, temp)?;
        Ok(key)
    }

    pub fn commit(&self, name: &str, temp: NamedTempFile) -> Result<()> {
        temp.as_file().sync_all()?;
        temp.persist_noclobber(long(&self.path(name)?)).map_err(|failed| failed.error)?;
        self.register(name);
        Ok(())
    }

    pub(crate) fn register(&self, name: &str) {
        if let Ok(path) = self.path(name) {
            register_path(&path);
        }
    }

    pub(crate) fn owns(&self, name: &str) -> bool {
        self.path(name).is_ok_and(|path| owns_path(&path))
    }

    pub fn describe(&self, name: &str) -> Result<Asset> {
        self.describe_cancellable(name, &AtomicBool::new(false))
    }

    pub(crate) fn describe_cancellable(&self, name: &str, cancel: &AtomicBool) -> Result<Asset> {
        let stream =
            File::open(self.path(name)?).with_context(|| format!("Missing asset {name}"))?;
        let (size, sha256) = copy_hash(&mut Cancellable(stream, cancel), &mut io::sink())?;
        let asset = Asset {
            path: name.to_owned(),
            size,
            sha256,
        };
        ensure!(valid_asset(&asset), "Invalid asset {name}");
        Ok(asset)
    }
}

/// Persistent receipts for files written by this application. The user chooses the
/// workspace, so neither a supported extension nor a UUID proves a file belongs to us.
/// One small receipt per file lets concurrent imports proceed independently.
pub(crate) const OWNERSHIP: &str = ".dubline-assets";

#[derive(Serialize, Deserialize, PartialEq)]
struct Receipt {
    dubline_asset: String,
    bytes: u64,
    created: Option<std::time::SystemTime>,
    modified: std::time::SystemTime,
}

/// A linked folder can lead outside the chosen workspace, including a Windows junction.
pub(crate) fn plain_dir(dir: &Path) -> bool {
    let Ok(meta) = fs::symlink_metadata(dir) else { return false };
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if meta.file_attributes() & 0x400 != 0 { return false; } // FILE_ATTRIBUTE_REPARSE_POINT
    }
    meta.is_dir()
}

fn receipt_path(path: &Path) -> Option<(PathBuf, String)> {
    let dir = path.parent()?;
    let folder = dir.file_name()?.to_str()?;
    if !crate::workspace::FOLDERS.contains(&folder) || !plain_dir(dir) {
        return None;
    }
    let name = format!("{folder}/{}", path.file_name()?.to_str()?);
    #[cfg(windows)]
    let name = name.to_ascii_lowercase();
    let key = hex::encode(Sha256::digest(name.as_bytes()));
    Some((dir.parent()?.join(OWNERSHIP).join(key), name))
}

fn receipt(path: &Path, name: String) -> Option<Receipt> {
    let meta = fs::symlink_metadata(path).ok()?;
    if !meta.is_file() { return None; }
    Some(Receipt {
        dubline_asset: name,
        bytes: meta.len(),
        created: meta.created().ok(),
        modified: meta.modified().ok()?,
    })
}

fn read_receipt(marker: &Path) -> Option<Receipt> {
    let meta = fs::symlink_metadata(marker).ok()?;
    if !meta.is_file() || meta.len() > 4096 { return None; }
    let record: Receipt = serde_json::from_slice(&fs::read(marker).ok()?).ok()?;
    let key = hex::encode(Sha256::digest(record.dubline_asset.as_bytes()));
    (marker.file_name()? == key.as_str()).then_some(record)
}

/// Failure to record ownership must never lose a successful recording or import.
/// An unregistered file will simply be left alone by automatic cleanup.
pub(crate) fn register_path(path: &Path) {
    let Some((marker, name)) = receipt_path(path) else { return };
    let Some(record) = receipt(path, name) else { return };
    let dir = parent(&marker);
    if fs::create_dir_all(dir).is_err() || !plain_dir(dir) { return; }
    if marker.try_exists().unwrap_or(true) && read_receipt(&marker).is_none() { return; }
    let _ = atomic_write(&marker, |file| Ok(serde_json::to_writer(file, &record)?));
}

pub(crate) fn owns_path(path: &Path) -> bool {
    let Some((marker, name)) = receipt_path(path) else { return false };
    if !plain_dir(parent(&marker)) { return false; }
    let Some(record) = read_receipt(&marker) else { return false };
    receipt(path, name).is_some_and(|current| current == record)
}

pub(crate) fn registered_path(path: &Path) -> bool {
    receipt_path(path).is_some_and(|(marker, _)| plain_dir(parent(&marker)) && read_receipt(&marker).is_some())
}

pub(crate) fn forget_path(path: &Path) {
    if let Some((marker, _)) = receipt_path(path)
        && plain_dir(parent(&marker)) && read_receipt(&marker).is_some()
    {
        let _ = fs::remove_file(marker);
    }
}

pub(crate) fn ownership_files(root: &Path) -> Vec<PathBuf> {
    let dir = root.join(OWNERSHIP);
    if !plain_dir(&dir) { return Vec::new(); }
    fs::read_dir(dir).into_iter().flatten().flatten()
        .map(|entry| entry.path()).filter(|path| read_receipt(path).is_some()).collect()
}

pub fn extension(path: &Path) -> Option<String> {
    path.extension()?.to_str().map(str::to_ascii_lowercase)
}

pub fn safe_asset(name: &str) -> bool {
    let Some((kind, file)) = name.split_once('/') else {
        return false;
    };
    matches!(kind, "media" | "recordings")
        && !file.starts_with('.')
        && file.len() <= 160
        && file
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'.'))
        && extension(Path::new(file)).is_some_and(|ext| {
            AUDIO_EXTENSIONS.contains(&ext.as_str())
                || (kind == "media" && STORED_VIDEO_EXTENSIONS.contains(&ext.as_str()))
        })
}

pub fn valid_asset(asset: &Asset) -> bool {
    safe_asset(&asset.path)
        && (1..=9_007_199_254_740_991).contains(&asset.size)
        && asset.sha256.len() == 64
        && asset
            .sha256
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}

pub fn parent(path: &Path) -> &Path {
    path.parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."))
}

/// The everyday form of a Windows path: `\\?\D:\x` becomes `D:\x` and `\\?\UNC\host\x`
/// becomes `\\host\x`. `fs::canonicalize` returns the long form, which Media Foundation reads
/// as a network address ("The network path was not found").
pub fn simplified(path: &Path) -> PathBuf {
    let text = path.as_os_str().to_string_lossy();
    if let Some(rest) = text.strip_prefix(r"\\?\UNC\") {
        return PathBuf::from(format!(r"\\{rest}"));
    }
    if let Some(rest) = text.strip_prefix(r"\\?\")
        && rest.as_bytes().get(1) == Some(&b':')
    {
        return PathBuf::from(rest);
    }
    path.to_path_buf()
}

/// `path` in the long form (`\\?\D:\x`) when it is close to the 260 characters that the
/// Windows call behind [`NamedTempFile::persist`] takes otherwise; shorter paths stay as they are.
pub(crate) fn long(path: &Path) -> PathBuf {
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        if path.as_os_str().encode_wide().count() >= 240
            && let Ok(full) = std::path::absolute(path)
        {
            let text = full.as_os_str().to_string_lossy();
            let prefix = match text.strip_prefix(r"\\") {
                Some(rest) if rest.starts_with(['?', '.']) => return path.to_path_buf(),
                Some(rest) => return PathBuf::from(format!(r"\\?\UNC\{rest}")),
                None => r"\\?\",
            };
            let mut long = std::ffi::OsString::from(prefix);
            long.push(&full);
            return long.into();
        }
    }
    path.to_path_buf()
}

/// A temporary file in `dir` that can be persisted there however deep the folder is: the
/// Windows call behind [`NamedTempFile::persist`] limits the path it moves from as well.
pub(crate) fn temp_in(dir: &Path) -> io::Result<NamedTempFile> {
    NamedTempFile::new_in(long(dir))
}

pub(crate) struct Cancellable<'a, R>(pub R, pub &'a AtomicBool);

impl<R: Read> Read for Cancellable<'_, R> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        if self.1.load(Ordering::Relaxed) {
            return Err(io::Error::other("Export canceled"));
        }
        self.0.read(buffer)
    }
}

pub fn atomic_write(path: &Path, write: impl FnOnce(&mut File) -> Result<()>) -> Result<()> {
    atomic_write_cancellable(path, &AtomicBool::new(false), write)
}

pub(crate) fn atomic_write_cancellable(path: &Path, cancel: &AtomicBool, write: impl FnOnce(&mut File) -> Result<()>) -> Result<()> {
    ensure!(!cancel.load(Ordering::Relaxed), "Export canceled");
    let mut temp = temp_in(parent(path))?;
    write(temp.as_file_mut())?;
    temp.as_file().sync_all()?;
    place(temp, path, cancel)
}

/// Puts a finished temporary file in the place of `path`.
pub(crate) fn place(mut temp: NamedTempFile, path: &Path, cancel: &AtomicBool) -> Result<()> {
    let target = long(path);
    // Windows refuses to replace a file another handle has open (a library listing, media
    // cleanup, an antivirus scan). Such readers let go quickly, so try again for a while.
    let mut delay = std::time::Duration::from_millis(5);
    for attempt in 0.. {
        ensure!(!cancel.load(Ordering::Relaxed), "Export canceled");
        match temp.persist(&target) {
            Ok(_) => return Ok(()),
            Err(failed) if failed.error.kind() == std::io::ErrorKind::PermissionDenied && attempt < 12 => {
                temp = failed.file;
                std::thread::sleep(delay);
                delay = (delay * 2).min(std::time::Duration::from_millis(250));
            }
            // The error alone: the temporary file it carries would stay on disk until reported.
            Err(failed) => return Err(failed.error.into()),
        }
    }
    unreachable!()
}

pub fn copy_hash(reader: &mut impl Read, writer: &mut impl Write) -> Result<(u64, String)> {
    let mut hash = Sha256::new();
    let mut count = 0u64;
    let mut buffer = vec![0; 256 * 1024];
    loop {
        let bytes = reader.read(&mut buffer)?;
        if bytes == 0 {
            break;
        }
        hash.update(&buffer[..bytes]);
        writer.write_all(&buffer[..bytes])?;
        count += bytes as u64;
    }
    Ok((count, hex::encode(hash.finalize())))
}

fn valid_video(scene: &Scene) -> bool {
    let supported = |video: &str| extension(Path::new(video)).is_some_and(|ext| STORED_VIDEO_EXTENSIONS.contains(&ext.as_str()));
    match &scene.media.video {
        Some(video) => supported(video) && scene.media.original_video.as_deref().is_none_or(|source| source != video && supported(source)),
        None => scene.free() && scene.media.original_video.is_none(),
    }
}

pub fn save(path: &Path, scene: &Scene, store: &Store) -> Result<()> {
    save_cancellable(path, scene, store, &AtomicBool::new(false))
}

pub(crate) fn save_cancellable(path: &Path, scene: &Scene, store: &Store, cancel: &AtomicBool) -> Result<()> {
    scene.validate()?;
    // Free scenes may be audio only.
    ensure!(
        scene.media.video.is_some() || scene.free(),
        "Add scene video before saving a portable project"
    );
    // Never replace a good project with one our own reader cannot open.
    ensure!(valid_video(scene), "Missing or invalid scene video");
    let refs = scene.asset_refs();
    ensure!(refs.len() < ENTRY_LIMIT, "Too many project files");
    let assets = refs
        .into_iter()
        .map(|asset| store.describe_cancellable(asset, cancel))
        .collect::<Result<Vec<_>>>()?;
    let mut project = scene.clone();
    for line in &mut project.lines {
        for take in std::iter::once(&mut line.take).chain(&mut line.take_history) {
            if take.effects.is_none() {
                take.effects = Some(take.legacy_effects());
            }
        }
    }
    let manifest = Manifest {
        format: "dubline-project".into(),
        format_version: if scene.free() { FREE_FORMAT } else { DUB_FORMAT },
        project,
        assets,
    };
    let data = serde_json::to_vec(&manifest)?;
    ensure!(
        data.len() as u64 <= MANIFEST_LIMIT,
        "Project metadata is too large"
    );
    atomic_write_cancellable(path, cancel, |file| {
        let mut zip = ZipWriter::new(file);
        zip.start_file("project.json", options(true, data.len() as u64))?;
        zip.write_all(&data)?;
        for asset in &manifest.assets {
            zip.start_file(
                &asset.path,
                options(asset.path.ends_with(".wav"), asset.size),
            )?;
            let source = File::open(store.path(&asset.path)?)?;
            let (size, hash) = copy_hash(&mut Cancellable(source, cancel), &mut zip)?;
            ensure!(
                size == asset.size && hash == asset.sha256,
                "Asset changed while saving"
            );
        }
        zip.finish()?;
        Ok(())
    })
}

pub fn options(compress: bool, unpacked_size: u64) -> SimpleFileOptions {
    SimpleFileOptions::default()
        .large_file(unpacked_size >= u64::from(u32::MAX))
        .compression_method(if compress {
            CompressionMethod::Deflated
        } else {
            CompressionMethod::Stored
        })
}

/// How many records the central directory at `start` holds. The ZIP reader keeps one entry
/// per name, so a name listed twice (a second `project.json`) shows only in this count.
pub(crate) fn central_records(file: &File, start: u64) -> Result<usize> {
    let mut reader = io::BufReader::new(file);
    io::Seek::seek(&mut reader, io::SeekFrom::Start(start))?;
    let mut header = [0u8; 46];
    let mut count = 0;
    while reader.read_exact(&mut header).is_ok() && header[..4] == [0x50, 0x4b, 0x01, 0x02] {
        let field = |at: usize| i64::from(u16::from_le_bytes([header[at], header[at + 1]]));
        // The name, extra field and comment follow the fixed part.
        reader.seek_relative(field(28) + field(30) + field(32))?;
        count += 1;
    }
    Ok(count)
}

pub fn open(path: &Path, store: &Store) -> Result<Scene> {
    read_project(path, store, None, &AtomicBool::new(false))
}

/// Check video timing before publishing any of the imported files to the library.
pub fn open_checked(path: &Path, store: &Store) -> Result<Scene> {
    open_checked_cancellable(path, store, &AtomicBool::new(false))
}

pub(crate) fn open_checked_cancellable(path: &Path, store: &Store, cancel: &AtomicBool) -> Result<Scene> {
    read_project(path, store, Some(crate::media::probe), cancel)
}

type Probe = fn(&Path) -> Result<crate::media::VideoInfo>;

fn read_project(path: &Path, store: &Store, probe: Option<Probe>, cancel: &AtomicBool) -> Result<Scene> {
    let file = File::open(path)?;
    let mut zip = ZipArchive::new(file.try_clone()?).context("Invalid Dubline ZIP archive")?;
    ensure!(
        !zip.is_empty() && zip.len() <= ENTRY_LIMIT,
        "Invalid project entry count"
    );
    ensure!(
        central_records(&file, zip.central_directory_start())? == zip.len(),
        "Unsafe or duplicate project entry"
    );
    let mut entries = BTreeSet::new();
    for index in 0..zip.len() {
        let item = zip.by_index(index)?;
        ensure!(
            item.is_file()
                && !item.is_symlink()
                && (item.name() == "project.json" || safe_asset(item.name()))
                && entries.insert(item.name().to_owned()),
            "Unsafe or duplicate project entry"
        );
    }
    let raw: serde_json::Value = {
        let entry = zip
            .by_name("project.json")
            .context("Missing project.json")?;
        ensure!(
            entry.size() <= MANIFEST_LIMIT,
            "Project manifest is too large"
        );
        let expected = entry.size() as usize;
        let mut data = Vec::with_capacity(expected);
        entry.take(MANIFEST_LIMIT + 1).read_to_end(&mut data)?;
        ensure!(data.len() == expected, "Invalid project manifest size");
        serde_json::from_slice(&data)?
    };
    let mut manifest: Manifest = serde_json::from_value(raw)?;
    ensure!(
        manifest.format == "dubline-project"
            && (1..=FREE_FORMAT).contains(&manifest.format_version)
            && (!manifest.project.free() || manifest.format_version >= FREE_FORMAT),
        "Unsupported project format"
    );
    ensure!(valid_video(&manifest.project), "Missing or invalid scene video");
    migrate(&mut manifest.project, manifest.format_version);
    manifest.project.validate()?;
    let declared: BTreeSet<_> = manifest
        .assets
        .iter()
        .map(|asset| asset.path.as_str())
        .collect();
    ensure!(
        manifest.assets.iter().all(valid_asset)
            && declared.len() == manifest.assets.len()
            && declared == manifest.project.asset_refs()
            && entries.len() == declared.len() + 1,
        "Invalid asset declarations"
    );

    // A small file can declare, and unpack to, more than the drive holds.
    let total = manifest.assets.iter().fold(0u64, |total, asset| total.saturating_add(asset.size));
    crate::workspace::ensure_space(store.root(), total)?;
    let mut staged = Vec::new();
    let mut replacements = BTreeMap::new();
    for asset in &manifest.assets {
        let entry = zip
            .by_name(&asset.path)
            .with_context(|| format!("Missing {}", asset.path))?;
        ensure!(
            entry.size() == asset.size,
            "Invalid size for {}",
            asset.path
        );
        let ext = extension(Path::new(&asset.path)).context("Missing extension")?;
        let (new, mut temp) = store.allocate(&ext, asset.path.starts_with("recordings/"))?;
        let (size, hash) = copy_hash(&mut Cancellable(entry.take(asset.size + 1), cancel), &mut temp)?;
        ensure!(
            size == asset.size && hash == asset.sha256,
            "Damaged project asset {}",
            asset.path
        );
        replacements.insert(asset.path.clone(), new.clone());
        staged.push((new, temp));
    }
    let scene = &mut manifest.project;
    if let (Some(probe), Some(video)) = (probe, &scene.media.video) {
        let info = |asset: &str| {
            ensure!(!cancel.load(Ordering::Relaxed), "Import canceled");
            let key = &replacements[asset];
            let (_, temp) = staged.iter().find(|(name, _)| name == key).context("Missing staged video")?;
            probe(temp.path())
        };
        let working = info(video)?;
        ensure!(
            scene.lines.iter().all(|line| line.end <= working.duration + 0.25),
            "A subtitle extends past the scene video"
        );
        if let Some(source) = &scene.media.original_video {
            let original = info(source).context("Cannot inspect original video")?;
            ensure!(
                (working.duration - original.duration).abs() <= 0.25,
                "Working copy and original have different timing"
            );
        }
        scene.media.video_has_audio.get_or_insert(working.has_audio);
    }
    publish_assets(store, staged, cancel, || Ok(()))?;
    let remap = |asset: &mut Option<String>| {
        if let Some(path) = asset {
            *path = replacements[path].clone();
        }
    };
    let media = &mut scene.media;
    for field in [
        &mut media.video,
        &mut media.original_video,
        &mut media.original,
        &mut media.backing,
        &mut media.base_backing,
    ] {
        remap(field);
    }
    for track in &mut media.audio_tracks {
        track.asset = replacements[&track.asset].clone();
    }
    for line in &mut scene.lines {
        remap(&mut line.reference);
        for take in std::iter::once(&mut line.take).chain(&mut line.take_history) {
            remap(&mut take.asset);
        }
    }
    for clip in &mut scene.clips {
        clip.asset = replacements[&clip.asset].clone();
    }
    Ok(manifest.project)
}

/// A video probe or a slow disk can give the person time to cancel after
/// extraction. Roll back only this import's unchanged files and receipts.
pub(crate) fn publish_assets<T>(
    store: &Store,
    staged: Vec<(String, NamedTempFile)>,
    cancel: &AtomicBool,
    finish: impl FnOnce() -> Result<T>,
) -> Result<T> {
    let mut committed = Vec::new();
    let result = (|| -> Result<T> {
        for (name, temp) in staged {
            ensure!(!cancel.load(Ordering::Relaxed), "Import canceled");
            let path = store.path(&name)?;
            store.commit(&name, temp)?;
            committed.push(path);
        }
        ensure!(!cancel.load(Ordering::Relaxed), "Import canceled");
        finish()
    })();
    if result.is_err() {
        for asset in committed {
            if owns_path(&asset) && fs::remove_file(&asset).is_ok() {
                forget_path(&asset);
            }
        }
    }
    result
}

fn migrate(scene: &mut Scene, version: u8) {
    if version < 9 {
        let mut noise = Noise::default();
        for author in scene.noise_reduction.actors.keys() {
            noise.actors.insert(author.clone(), Default::default());
        }
        scene.noise_reduction = noise;
    }
    for line in &mut scene.lines {
        if version < 6 && line.take.asset.is_some() {
            line.take.id = Some(Uuid::new_v4().to_string());
        }
        if version < 8 {
            for take in std::iter::once(&mut line.take).chain(&mut line.take_history) {
                take.pitch_mode = PitchMode::Override;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Line, Take};

    #[test]
    fn parity_archive_checks_original_and_working_copy_with_a_quarter_second_tolerance() -> Result<()> {
        fn probe(path: &Path) -> Result<crate::media::VideoInfo> {
            let duration = fs::read_to_string(path)?.parse()?;
            Ok(crate::media::VideoInfo { duration, ..Default::default() })
        }
        let sandbox = tempfile::tempdir()?;
        let store = Store::new(sandbox.path().join("source"))?;
        let target = Store::new(sandbox.path().join("target"))?;
        let video = sandbox.path().join("clip.mp4");
        let file = sandbox.path().join("scene.dubline");
        let mut scene = Scene::new("Scene".into());
        fs::write(&video, "10.0")?;
        scene.media.video = Some(store.add(&video, false)?);
        for duration in ["9.74", "10.26", "10.25"] {
            fs::write(&video, duration)?;
            scene.media.original_video = Some(store.add(&video, false)?);
            save(&file, &scene, &store)?;
            let result = read_project(&file, &target, Some(probe), &AtomicBool::new(false));
            if duration == "10.25" {
                result?;
            } else {
                assert!(result.unwrap_err().to_string().contains("different timing"));
                assert_eq!(fs::read_dir(target.root().join("media"))?.count(), 0);
            }
        }
        Ok(())
    }

    #[test]
    fn stores_quicktime_and_m4v_videos_as_mp4() -> Result<()> {
        let sandbox = tempfile::tempdir()?;
        let store = Store::new(sandbox.path().join("store"))?;
        for name in ["clip.MOV", "clip.m4v", "clip.mkv"] {
            let path = sandbox.path().join(name);
            fs::write(&path, b"video fixture")?;
            assert!(VIDEO_EXTENSIONS.contains(&extension(&path).unwrap().as_str()));
            let key = store.add(&path, false)?;
            let stored = if name.ends_with("mkv") { ".mkv" } else { ".mp4" };
            assert!(key.starts_with("media/") && key.ends_with(stored), "{key}");
            assert!(safe_asset(&key));
        }
        assert!(!safe_asset("media/clip.mov") && !safe_asset("media/clip.m4v"));
        assert!(is_matroska(Path::new("a.WEBM")) && !is_matroska(Path::new("a.mov")));
        Ok(())
    }

    #[test]
    fn roundtrips_unicode_and_assets() -> Result<()> {
        let sandbox = tempfile::tempdir()?;
        let source = Store::new(sandbox.path().join("source"))?;
        let target = Store::new(sandbox.path().join("target"))?;
        let source_video = sandbox.path().join("відео.mp4");
        let source_audio = sandbox.path().join("дубль.wav");
        fs::write(&source_video, b"video fixture")?;
        fs::write(&source_audio, b"audio fixture")?;
        let mut scene = Scene::new("Сцена".into());
        scene.roles = vec!["Оповідач".into()];
        scene.media.video = Some(source.add(&source_video, false)?);
        scene.lines.push(Line {
            id: 1,
            character: "Оповідач".into(),
            caption: "Перша\nрепліка".into(),
            start: 1.2,
            end: 2.4,
            take: Take {
                asset: Some(source.add(&source_audio, true)?),
                id: Some("take_one".into()),
                pinned: true,
                recorded_by: Some("Автор".into()),
                ..Take::default()
            },
            ..Line::default()
        });
        let file = sandbox.path().join("test.dubline");
        save(&file, &scene, &source)?;
        let imported = open(&file, &target)?;
        assert_eq!(imported.lines[0].caption, scene.lines[0].caption);
        assert!(imported.lines[0].take.pinned);
        assert_ne!(imported.media.video, scene.media.video);
        assert_eq!(
            fs::read(target.path(imported.media.video.as_deref().unwrap())?)?,
            b"video fixture"
        );
        assert_eq!(
            fs::read(target.path(imported.lines[0].take.asset.as_deref().unwrap())?)?,
            b"audio fixture"
        );
        Ok(())
    }

    /// The format version a project file declares.
    fn format_of(file: &Path) -> Result<u64> {
        let mut zip = ZipArchive::new(File::open(file)?)?;
        let manifest: serde_json::Value = serde_json::from_reader(zip.by_name("project.json")?)?;
        manifest["formatVersion"].as_u64().context("format")
    }

    /// Rewrites the manifest of a project file with `change`.
    fn rewrite(file: &Path, change: impl Fn(&mut serde_json::Value)) -> Result<()> {
        let mut source = ZipArchive::new(File::open(file)?)?;
        let target = file.with_extension("edited");
        let mut zip = ZipWriter::new(File::create(&target)?);
        for index in 0..source.len() {
            let mut entry = source.by_index(index)?;
            let name = entry.name().to_owned();
            let mut data = Vec::new();
            entry.read_to_end(&mut data)?;
            if name == "project.json" {
                let mut manifest: serde_json::Value = serde_json::from_slice(&data)?;
                change(&mut manifest);
                data = serde_json::to_vec(&manifest)?;
            }
            zip.start_file(name, options(true, data.len() as u64))?;
            zip.write_all(&data)?;
        }
        zip.finish()?;
        fs::rename(&target, file)?;
        Ok(())
    }

    #[test]
    fn free_scenes_round_trip_as_version_16_and_dub_scenes_stay_version_15() -> Result<()> {
        use crate::model::{Clip, FreeTrack, SceneKind};
        let sandbox = tempfile::tempdir()?;
        let source = Store::new(sandbox.path().join("source"))?;
        let target = Store::new(sandbox.path().join("target"))?;
        let recording = sandbox.path().join("voice.wav");
        fs::write(&recording, b"voice fixture")?;
        let asset = source.add(&recording, true)?;
        // An audio-only Free scene: two clips share one recording (a split), on two tracks.
        let mut scene = Scene::with_kind("Free".into(), SceneKind::Free);
        scene.tracks = vec![FreeTrack::new("a".into(), "Narrator".into()), FreeTrack::new("b".into(), "Echo".into())];
        scene.tracks[0].claimed_by = Some("Ann".into());
        scene.tracks[1].volume = 0.5;
        let clip = crate::free::recorded_clip("a", asset.clone(), 4.0, 1.0, "Ann", Some(Uuid::new_v4().to_string()), None);
        scene.clips = vec![
            Clip { source_out: 2.0, fade_in: 0.5, ..clip.clone() },
            Clip { id: "second".into(), track: "b".into(), source_in: 2.0, start: 3.0, gain: 2.0, upload_id: None, ..clip },
        ];
        scene.validate()?;
        let file = sandbox.path().join("free.dubline");
        save(&file, &scene, &source)?;
        assert_eq!(format_of(&file)?, 16);
        let opened = open(&file, &target)?;
        assert_ne!(opened.clips[0].asset, asset, "The recording got a name of the new store");
        assert_eq!(opened.clips[0].asset, opened.clips[1].asset, "Both clips still share one recording");
        assert_eq!(fs::read(target.path(&opened.clips[0].asset)?)?, b"voice fixture");
        let mut expected = scene.clone();
        for clip in &mut expected.clips {
            clip.asset = opened.clips[0].asset.clone();
        }
        assert_eq!(opened, expected);
        // A Free project that claims an older format is refused, as an older reader refuses
        // version 16 itself: it could not keep the clips.
        rewrite(&file, |manifest| manifest["formatVersion"] = 15.into())?;
        assert!(format!("{:#}", open(&file, &target).expect_err("refused")).contains("Unsupported project format"));
        rewrite(&file, |manifest| manifest["formatVersion"] = 17.into())?;
        assert!(open(&file, &target).is_err());
        // Dub scenes keep the format every earlier reader opens, and still need their video.
        let mut dub = Scene::new("Dub".into());
        let dub_file = sandbox.path().join("dub.dubline");
        assert!(save(&dub_file, &dub, &source).is_err());
        let video = sandbox.path().join("video.mp4");
        fs::write(&video, b"video fixture")?;
        dub.media.video = Some(source.add(&video, false)?);
        save(&dub_file, &dub, &source)?;
        assert_eq!(format_of(&dub_file)?, 15);
        let manifest = {
            let mut zip = ZipArchive::new(File::open(&dub_file)?)?;
            let mut text = String::new();
            zip.by_name("project.json")?.read_to_string(&mut text)?;
            text
        };
        assert!(!manifest.contains("sceneKind") && !manifest.contains("tracks") && !manifest.contains("clips"));
        Ok(())
    }

    #[test]
    fn refuses_unsafe_zip_paths() -> Result<()> {
        let sandbox = tempfile::tempdir()?;
        let store = Store::new(sandbox.path().join("workspace"))?;
        let file = sandbox.path().join("test.dubline");
        let mut zip = ZipWriter::new(File::create(&file)?);
        zip.start_file("media/../../unwanted.wav", options(false, 0))?;
        zip.write_all(b"fixture")?;
        zip.finish()?;
        assert!(open(&file, &store).is_err());
        assert!(!sandbox.path().join("unwanted.wav").exists());
        Ok(())
    }

    #[test]
    fn opening_a_project_can_be_canceled() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let source = Store::new(dir.path().join("source"))?;
        let target = Store::new(dir.path().join("target"))?;
        let video = dir.path().join("clip.mp4");
        fs::write(&video, b"video fixture")?;
        let mut scene = Scene::new("Scene".into());
        scene.media.video = Some(source.add(&video, false)?);
        let file = dir.path().join("scene.dubline");
        save(&file, &scene, &source)?;
        assert!(read_project(&file, &target, None, &AtomicBool::new(true)).is_err());
        assert_eq!(fs::read_dir(target.root().join("media"))?.count(), 0);
        static STOP: AtomicBool = AtomicBool::new(false);
        fn cancel_during_probe(_: &Path) -> Result<crate::media::VideoInfo> {
            STOP.store(true, Ordering::Relaxed);
            Ok(crate::media::VideoInfo { duration: 2.0, ..Default::default() })
        }
        assert!(read_project(&file, &target, Some(cancel_during_probe), &STOP).is_err());
        assert!(STOP.load(Ordering::Relaxed));
        assert_eq!(fs::read_dir(target.root().join("media"))?.count(), 0);
        assert!(ownership_files(target.root()).is_empty());
        read_project(&file, &target, None, &AtomicBool::new(false))?;
        Ok(())
    }

    #[test]
    fn a_failed_import_removes_its_own_media_and_ownership_records() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let store = Store::new(dir.path().join("target"))?;
        let (first, mut wav) = store.allocate("wav", true)?;
        wav.write_all(b"first")?;
        let (last, mut video) = store.allocate("mp4", false)?;
        video.write_all(b"last")?;
        let collision = store.path(&last)?;
        fs::write(&collision, b"keep this")?;
        assert!(publish_assets(&store, vec![(first.clone(), wav), (last, video)], &AtomicBool::new(false), || Ok(())).is_err());
        assert!(!store.path(&first)?.exists());
        assert!(ownership_files(store.root()).is_empty());
        assert_eq!(fs::read(collision)?, b"keep this");
        Ok(())
    }

    #[cfg(windows)]
    #[test]
    fn only_long_paths_take_the_long_form() {
        let name = "a".repeat(250);
        for (path, expected) in [
            (r"D:\Projects/media/x.wav".to_owned(), r"D:\Projects/media/x.wav".to_owned()),
            (format!(r"D:\Projects/{name}"), format!(r"\\?\D:\Projects\{name}")),
            (format!(r"\\nas\share\{name}"), format!(r"\\?\UNC\nas\share\{name}")),
            (format!(r"\\?\D:\{name}"), format!(r"\\?\D:\{name}")),
        ] {
            assert_eq!(long(Path::new(&path)), PathBuf::from(expected));
        }
    }

    #[test]
    fn a_failed_replace_leaves_no_temporary_file_while_it_is_reported() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let listing = |dir: &Path| -> Result<Vec<String>> {
            let mut names: Vec<String> = fs::read_dir(dir)?.map(|entry| Ok(entry?.file_name().to_string_lossy().into_owned())).collect::<Result<_>>()?;
            names.sort();
            Ok(names)
        };
        // A folder where the file should go cannot be replaced by it.
        let target = dir.path().join("taken");
        fs::create_dir(&target)?;
        fs::write(target.join("inside.txt"), b"kept")?;
        let error = atomic_write(&target, |file| Ok(file.write_all(b"new")?)).expect_err("A folder was replaced");
        assert_eq!(listing(dir.path())?, ["taken"], "{error:#}");
        assert_eq!(fs::read(target.join("inside.txt"))?, b"kept");
        drop(error);
        // A stored name that is taken is never overwritten, and nothing stays behind.
        let store = Store::new(dir.path().join("store"))?;
        let (name, mut temp) = store.allocate("wav", true)?;
        temp.write_all(b"first")?;
        store.commit(&name, temp)?;
        let mut again = NamedTempFile::new_in(parent(&store.path(&name)?))?;
        again.write_all(b"second")?;
        let error = store.commit(&name, again).expect_err("A stored file was overwritten");
        let folder = store.path(&name)?.parent().map(Path::to_path_buf).context("folder")?;
        assert_eq!(listing(&folder)?.len(), 1, "{error:#}");
        assert_eq!(fs::read(store.path(&name)?)?, b"first");
        Ok(())
    }

    #[test]
    fn a_save_waits_for_a_reader_of_the_old_file() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("scene.json");
        fs::write(&path, b"old")?;
        // A reader holding the file a moment no longer makes the save fail.
        let reader = File::open(&path)?;
        let release = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(60));
            drop(reader);
        });
        atomic_write(&path, |file| Ok(file.write_all(b"new")?))?;
        release.join().unwrap();
        assert_eq!(fs::read(&path)?, b"new");
        // A reader that never lets go: the old file stays whole and no temporary file is left.
        let reader = File::open(&path)?;
        assert!(atomic_write(&path, |file| Ok(file.write_all(b"newer")?)).is_err());
        drop(reader);
        assert_eq!(fs::read(&path)?, b"new");
        assert_eq!(fs::read_dir(dir.path())?.count(), 1);
        Ok(())
    }
}
