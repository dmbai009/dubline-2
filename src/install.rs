//! Installation of Dubline 2 for the current user: files from the setup
//! payload, shortcuts, the Apps & features entry, the optional `.dubline`
//! association and removal. User data in `%LOCALAPPDATA%\Dubline 2` stays.
use anyhow::{Context, Result, bail, ensure};
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

/// Marks a ZIP payload appended to the setup executable.
pub const MAGIC: &[u8; 8] = b"DLSETUP1";
pub const APP_EXE: &str = "dubline.exe";
pub const UNINSTALLER: &str = "uninstall.exe";
/// The files and folders an installation made, so that removal takes only those.
pub const MANIFEST: &str = "install-manifest.json";
/// What installations made before the manifest shipped: removal takes these names only.
const LEGACY_FILES: [&str; 5] = [APP_EXE, UNINSTALLER, "cloudflared.exe", "LICENSE", "README.md"];
const LEGACY_LICENSES: &str = "Third-party licenses";
const UNINSTALL_KEY: &str = r"HKCU\Software\Microsoft\Windows\CurrentVersion\Uninstall\Dubline2";
const NAME: &str = "Dubline 2";

#[derive(Clone, Debug, PartialEq)]
pub struct Options {
    pub dir: PathBuf,
    pub desktop: bool,
    pub start_menu: bool,
    pub associate: bool,
    /// Installs into a folder that holds other files (the person confirmed it).
    pub allow_occupied: bool,
    /// Where projects should live (a `Dubline` folder is made inside), when setup changes it.
    pub projects: Option<PathBuf>,
}

/// What an install folder holds now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Target {
    /// Missing or empty.
    Empty,
    /// A Dubline 2 installation: an update or a repair.
    Installation,
    /// Other files: installing mixes Dubline 2 into them.
    Occupied,
}

/// What `dir` holds, before installing into it.
pub fn target(dir: &Path) -> Target {
    if [APP_EXE, UNINSTALLER, MANIFEST].iter().any(|name| dir.join(name).is_file()) {
        return Target::Installation;
    }
    if fs::read_dir(dir).is_ok_and(|mut entries| entries.next().is_some()) { Target::Occupied } else { Target::Empty }
}

/// `%LOCALAPPDATA%\Programs\Dubline 2`, the per-user default.
pub fn default_dir() -> PathBuf {
    std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir)
        .join("Programs")
        .join(NAME)
}

/// Where Dubline 2 is installed, from its Apps & features entry.
pub fn installed_dir() -> Option<PathBuf> {
    let output = quiet(std::process::Command::new("reg").args(["query", UNINSTALL_KEY, "/v", "InstallLocation"])).output().ok()?;
    let text = String::from_utf8_lossy(&output.stdout).into_owned();
    let value = text.lines().find(|line| line.contains("InstallLocation"))?.split("REG_SZ").nth(1)?.trim().to_owned();
    (!value.is_empty()).then(|| PathBuf::from(value))
}

/// The payload appended to `exe`: its start and length.
pub fn payload(exe: &Path) -> Result<(u64, u64)> {
    let mut file = File::open(exe)?;
    let length = file.metadata()?.len();
    ensure!(length > 16, "The setup has no payload");
    file.seek(SeekFrom::End(-16))?;
    let mut footer = [0u8; 16];
    file.read_exact(&mut footer)?;
    ensure!(&footer[8..] == MAGIC, "The setup has no payload");
    let start = u64::from_le_bytes(footer[..8].try_into()?);
    ensure!(start < length - 16, "The setup payload is damaged");
    Ok((start, length - 16 - start))
}

/// A section of a file read as its own stream (the appended ZIP).
struct Section {
    file: File,
    start: u64,
    length: u64,
    position: u64,
}

impl Read for Section {
    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        let left = self.length.saturating_sub(self.position);
        let count = buffer.len().min(left as usize);
        if count == 0 {
            return Ok(0);
        }
        self.file.seek(SeekFrom::Start(self.start + self.position))?;
        let read = self.file.read(&mut buffer[..count])?;
        self.position += read as u64;
        Ok(read)
    }
}

impl Seek for Section {
    fn seek(&mut self, to: SeekFrom) -> std::io::Result<u64> {
        let next = match to {
            SeekFrom::Start(offset) => offset as i64,
            SeekFrom::End(offset) => self.length as i64 + offset,
            SeekFrom::Current(offset) => self.position as i64 + offset,
        };
        if next < 0 {
            return Err(std::io::Error::new(std::io::ErrorKind::InvalidInput, "Seek before the payload"));
        }
        self.position = next as u64;
        Ok(self.position)
    }
}

fn quiet(command: &mut std::process::Command) -> &mut std::process::Command {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000);
    }
    command
}

/// Where a file in use is set aside during an update.
fn aside(path: &Path) -> PathBuf {
    path.with_extension(format!("{}.old", path.extension().and_then(|ext| ext.to_str()).unwrap_or("bin")))
}

/// Replaces a file that may be in use: a running executable can be renamed, not overwritten.
fn put(path: &Path, reader: &mut impl Read) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    if path.exists() && fs::remove_file(path).is_err() {
        let aside = aside(path);
        let _ = fs::remove_file(&aside);
        fs::rename(path, &aside).with_context(|| format!("{} is in use", path.display()))?;
    }
    let mut file = File::create(path)?;
    std::io::copy(reader, &mut file)?;
    Ok(())
}

/// Installs the payload of `setup` into `options.dir`; `progress` receives 0…1.
pub fn install(setup: &Path, options: &Options, progress: &dyn Fn(f32)) -> Result<()> {
    ensure!(
        options.allow_occupied || target(&options.dir) != Target::Occupied,
        "{} already holds other files. Choose an empty folder or a Dubline 2 installation.",
        options.dir.display()
    );
    extract(setup, &options.dir, progress)?;
    register(options)?;
    shortcuts(options)?;
    if options.associate {
        crate::desktop::register_association(&options.dir.join(APP_EXE))?;
    }
    if let Some(parent) = &options.projects {
        set_projects(&crate::studio::data_dir()?, parent)?;
    }
    progress(1.0);
    Ok(())
}

/// Where Dubline 2 keeps projects now, by the settings in `data`: the chosen folder, or the
/// default `workspace` folder next to the settings.
pub fn projects_dir(data: &Path) -> PathBuf {
    let settings = fs::read(data.join("settings.json")).ok().and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok());
    let chosen = |key: &str| settings.as_ref().and_then(|value| value[key].as_str()).filter(|path| !path.is_empty()).map(PathBuf::from);
    chosen("workspace").unwrap_or_else(|| data.join("workspace"))
}

/// Points Dubline 2 at the project folder chosen in setup: `<parent>/Dubline`, like the
/// storage setting in the app. A folder that already holds projects is used as it is;
/// projects that exist elsewhere move there the next time Dubline 2 starts. Other settings
/// are kept. Returns the folder projects will live in.
pub fn set_projects(data: &Path, parent: &Path) -> Result<PathBuf> {
    let destination = crate::workspace::destination_for(parent);
    let current = projects_dir(data);
    // A move still waiting from an earlier choice is replaced by this one: keeping the current
    // folder must also call off that move.
    let pending = fs::read(data.join("settings.json"))
        .ok()
        .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok())
        .is_some_and(|settings| settings["pending_workspace"].as_str().is_some_and(|path| !path.is_empty()));
    if same(&destination, &current) && !pending {
        return Ok(destination);
    }
    crate::workspace::check_writable(&destination)?;
    fs::create_dir_all(data)?;
    let path = data.join("settings.json");
    let existing = fs::read(&path).ok();
    let mut settings = existing
        .as_deref()
        .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(bytes).ok())
        .and_then(|value| value.as_object().cloned())
        .unwrap_or_default();
    if crate::workspace::is_workspace(&destination) || !crate::workspace::is_workspace(&current) {
        settings.insert("workspace".into(), serde_json::json!(destination));
        settings.remove("pending_workspace");
    } else {
        settings.insert("pending_workspace".into(), serde_json::json!(parent));
    }
    if let Some(bytes) = &existing
        && serde_json::from_slice::<serde_json::Value>(bytes).is_ok()
    {
        fs::write(data.join("settings.json.bak"), bytes)?;
    }
    let bytes = serde_json::to_vec(&serde_json::Value::Object(settings))?;
    crate::archive::atomic_write(&path, |file| Ok(std::io::Write::write_all(file, &bytes)?))?;
    Ok(destination)
}

/// The files of an installation: the payload of `setup`, the uninstaller and the manifest
/// that lists both, with the folders the installation created.
fn extract(setup: &Path, dir: &Path, progress: &dyn Fn(f32)) -> Result<()> {
    let (start, length) = payload(setup)?;
    let section = Section { file: File::open(setup)?, start, length, position: 0 };
    let mut archive = zip::ZipArchive::new(section)?;
    // An update keeps what earlier installs recorded, so that removal still finds it.
    let mut manifest = Manifest::read(dir).unwrap_or_default();
    if !dir.exists() {
        manifest.dirs.insert(String::new());
    }
    fs::create_dir_all(dir)?;
    let count = archive.len().max(1);
    for index in 0..archive.len() {
        let mut entry = archive.by_index(index)?;
        let Some(relative) = entry.enclosed_name() else { bail!("The setup payload has an unsafe path") };
        let folder = if entry.is_dir() { Some(relative.as_path()) } else { relative.parent() };
        for ancestor in folder.into_iter().flat_map(Path::ancestors).filter(|path| !path.as_os_str().is_empty()) {
            if !dir.join(ancestor).exists() {
                manifest.dirs.insert(Manifest::key(ancestor));
            }
        }
        let target = dir.join(&relative);
        if entry.is_dir() {
            fs::create_dir_all(&target)?;
        } else {
            put(&target, &mut entry)?;
            manifest.files.insert(Manifest::key(&relative));
        }
        progress((index + 1) as f32 / count as f32 * 0.9);
    }
    ensure!(dir.join(APP_EXE).is_file(), "The setup payload has no {APP_EXE}");
    // The uninstaller is the setup program without its payload.
    let mut stub = File::open(setup)?.take(start);
    put(&dir.join(UNINSTALLER), &mut stub)?;
    manifest.files.insert(UNINSTALLER.to_owned());
    // Files of earlier versions that are gone need no removal.
    manifest.files.retain(|file| dir.join(file).is_file());
    manifest.write(dir)
}

/// The files (relative, `/`-separated) and the folders an installation created; `""`
/// stands for the install folder itself.
#[derive(Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
struct Manifest {
    files: std::collections::BTreeSet<String>,
    dirs: std::collections::BTreeSet<String>,
}

impl Manifest {
    fn key(relative: &Path) -> String {
        relative.components().map(|part| part.as_os_str().to_string_lossy().into_owned()).collect::<Vec<_>>().join("/")
    }

    fn read(dir: &Path) -> Option<Self> {
        serde_json::from_slice(&fs::read(dir.join(MANIFEST)).ok()?).ok()
    }

    fn write(&self, dir: &Path) -> Result<()> {
        crate::archive::atomic_write(&dir.join(MANIFEST), |file| {
            serde_json::to_writer_pretty(&mut *file, self)?;
            Ok(())
        })
    }

    /// What an installation without a manifest holds: only the names the setup ever
    /// installed, never the rest of the folder.
    fn legacy(dir: &Path) -> Self {
        let mut manifest = Self::default();
        manifest.files.extend(LEGACY_FILES.iter().map(|name| (*name).to_owned()));
        fn walk(dir: &Path, relative: &Path, manifest: &mut Manifest) {
            let Ok(entries) = fs::read_dir(dir.join(relative)) else { return };
            manifest.dirs.insert(Manifest::key(relative));
            for entry in entries.flatten() {
                let inner = relative.join(entry.file_name());
                match entry.file_type() {
                    Ok(kind) if kind.is_dir() => walk(dir, &inner, manifest),
                    Ok(kind) if kind.is_file() => {
                        manifest.files.insert(Manifest::key(&inner));
                    }
                    _ => {}
                }
            }
        }
        walk(dir, Path::new(LEGACY_LICENSES), &mut manifest);
        // The folder goes only when it is the one the setup names, and empty.
        if dir.file_name().is_some_and(|name| name == NAME) {
            manifest.dirs.insert(String::new());
        }
        manifest
    }

    /// A recorded path inside `dir`, unless it could reach outside of it.
    fn path(dir: &Path, key: &str) -> Option<PathBuf> {
        let relative = Path::new(key);
        let safe = relative.components().all(|part| matches!(part, std::path::Component::Normal(_)));
        safe.then(|| dir.join(relative))
    }
}

fn size_kb(dir: &Path) -> u64 {
    fn walk(dir: &Path) -> u64 {
        fs::read_dir(dir)
            .map(|entries| {
                entries
                    .flatten()
                    .map(|entry| if entry.path().is_dir() { walk(&entry.path()) } else { entry.metadata().map_or(0, |meta| meta.len()) })
                    .sum()
            })
            .unwrap_or(0)
    }
    walk(dir) / 1024
}

fn reg(args: &[&str]) -> Result<()> {
    let status = quiet(std::process::Command::new("reg").args(args)).output()?.status;
    ensure!(status.success(), "Could not update the registry");
    Ok(())
}

/// The Apps & features entry.
fn register(options: &Options) -> Result<()> {
    let dir = options.dir.display().to_string();
    let exe = options.dir.join(APP_EXE).display().to_string();
    let uninstaller = options.dir.join(UNINSTALLER).display().to_string();
    let size = size_kb(&options.dir).to_string();
    let values = [
        ("DisplayName", "REG_SZ", NAME.to_owned()),
        ("DisplayVersion", "REG_SZ", env!("CARGO_PKG_VERSION").to_owned()),
        ("Publisher", "REG_SZ", "dmbai009".to_owned()),
        ("DisplayIcon", "REG_SZ", format!("{exe},0")),
        ("InstallLocation", "REG_SZ", dir),
        ("UninstallString", "REG_SZ", format!("\"{uninstaller}\" --uninstall")),
        ("QuietUninstallString", "REG_SZ", format!("\"{uninstaller}\" --uninstall --silent")),
        ("URLInfoAbout", "REG_SZ", "https://github.com/dmbai009/dubline-2".to_owned()),
        ("EstimatedSize", "REG_DWORD", size),
        ("NoModify", "REG_DWORD", "1".to_owned()),
        ("NoRepair", "REG_DWORD", "1".to_owned()),
    ];
    for (name, kind, data) in values {
        reg(&["add", UNINSTALL_KEY, "/v", name, "/t", kind, "/d", &data, "/f"])?;
    }
    Ok(())
}

#[cfg(windows)]
fn known_folder(id: &windows::core::GUID) -> Option<PathBuf> {
    use windows::Win32::UI::Shell::{KF_FLAG_DEFAULT, SHGetKnownFolderPath};
    unsafe {
        let path = SHGetKnownFolderPath(id, KF_FLAG_DEFAULT, None).ok()?;
        let text = path.to_string().ok();
        windows::Win32::System::Com::CoTaskMemFree(Some(path.0 as *const _));
        text.map(PathBuf::from)
    }
}

fn shortcut_paths() -> (Option<PathBuf>, Option<PathBuf>) {
    #[cfg(windows)]
    {
        use windows::Win32::UI::Shell::{FOLDERID_Desktop, FOLDERID_Programs};
        let link = |folder: Option<PathBuf>| folder.map(|folder| folder.join(format!("{NAME}.lnk")));
        (link(known_folder(&FOLDERID_Desktop)), link(known_folder(&FOLDERID_Programs)))
    }
    #[cfg(not(windows))]
    {
        (None, None)
    }
}

#[cfg(windows)]
fn create_link(link: &Path, target: &Path) -> Result<()> {
    use windows::Win32::System::Com::{
        CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx, IPersistFile,
    };
    use windows::Win32::UI::Shell::{IShellLinkW, ShellLink};
    use windows::core::{HSTRING, Interface};
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let shell: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)?;
        shell.SetPath(&HSTRING::from(target.as_os_str()))?;
        if let Some(dir) = target.parent() {
            shell.SetWorkingDirectory(&HSTRING::from(dir.as_os_str()))?;
        }
        shell.SetIconLocation(&HSTRING::from(target.as_os_str()), 0)?;
        shell.SetDescription(&HSTRING::from("Collaborative dubbing studio"))?;
        let file: IPersistFile = shell.cast()?;
        file.Save(&HSTRING::from(link.as_os_str()), true)?;
    }
    Ok(())
}

#[cfg(not(windows))]
fn create_link(_: &Path, _: &Path) -> Result<()> {
    Ok(())
}

fn shortcuts(options: &Options) -> Result<()> {
    let target = options.dir.join(APP_EXE);
    let (desktop, programs) = shortcut_paths();
    for (wanted, path) in [(options.desktop, desktop), (options.start_menu, programs)] {
        let Some(path) = path else { continue };
        if wanted {
            create_link(&path, &target)?;
        } else {
            let _ = fs::remove_file(path);
        }
    }
    Ok(())
}

/// What a removal left in the install folder.
#[derive(Debug, Default, PartialEq)]
pub struct Removal {
    /// Files of Dubline 2 that are still in use.
    pub in_use: Vec<PathBuf>,
    /// Files and folders Dubline 2 did not install, which stay.
    pub kept: Vec<PathBuf>,
}

/// Removes the installation in `dir`: the files and folders its manifest lists, never
/// anything else in the folder, nor the projects and settings of Dubline 2.
pub fn uninstall(dir: &Path) -> Result<Removal> {
    ensure_installation(dir)?;
    let (desktop, programs) = shortcut_paths();
    for link in [desktop, programs].into_iter().flatten() {
        let _ = fs::remove_file(link);
    }
    let _ = crate::desktop::unregister_association(&dir.join(APP_EXE));
    if installed_dir().is_some_and(|installed| same(&installed, dir)) {
        let _ = reg(&["delete", UNINSTALL_KEY, "/f"]);
    }
    Ok(remove_files(dir, &protected()))
}

/// The folders of Dubline 2 data: the settings folder and the chosen project storage.
fn protected() -> Vec<PathBuf> {
    let Ok(data) = crate::studio::data_dir() else { return Vec::new() };
    let settings: serde_json::Value = fs::read(data.join("settings.json"))
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default();
    let chosen = ["workspace", "pending_workspace"].map(|key| settings[key].as_str().map(PathBuf::from));
    std::iter::once(data).chain(chosen.into_iter().flatten()).filter(|path| path.is_absolute()).collect()
}

/// Removes what the installation in `dir` recorded, except anything inside `protected`.
fn remove_files(dir: &Path, protected: &[PathBuf]) -> Removal {
    let manifest = Manifest::read(dir).unwrap_or_else(|| Manifest::legacy(dir));
    let shielded = |path: &Path| protected.iter().any(|folder| inside(path, folder));
    let mut removal = Removal::default();
    for key in &manifest.files {
        let Some(path) = Manifest::path(dir, key).filter(|path| !shielded(path)) else { continue };
        for file in [path.clone(), aside(&path)] {
            if file.is_file() && fs::remove_file(&file).is_err() {
                removal.in_use.push(file);
            }
        }
    }
    if removal.in_use.is_empty() {
        let _ = fs::remove_file(dir.join(MANIFEST));
    }
    // Deepest folders first; a folder that still holds anything stays.
    let mut dirs: Vec<PathBuf> = manifest.dirs.iter().filter_map(|key| Manifest::path(dir, key)).collect();
    dirs.sort_by_key(|path| std::cmp::Reverse(path.components().count()));
    for folder in dirs.iter().filter(|folder| !shielded(folder)) {
        let _ = fs::remove_dir(folder);
    }
    if let Ok(entries) = fs::read_dir(dir) {
        let mut kept: Vec<PathBuf> = entries
            .flatten()
            .map(|entry| entry.path())
            .filter(|path| !removal.in_use.contains(path) && !path.ends_with(MANIFEST))
            .collect();
        kept.sort();
        removal.kept = kept;
    }
    removal
}

/// Whether `path` is `folder` or lies inside it.
fn inside(path: &Path, folder: &Path) -> bool {
    let canonical = |path: &Path| fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    path.starts_with(folder) || canonical(path).starts_with(canonical(folder))
}

/// Refuses to remove a folder that holds no Dubline 2 installation.
fn ensure_installation(dir: &Path) -> Result<()> {
    ensure!(
        [APP_EXE, UNINSTALLER, MANIFEST].iter().any(|name| dir.join(name).is_file()),
        "{} is not a Dubline 2 installation",
        dir.display()
    );
    Ok(())
}

fn same(a: &Path, b: &Path) -> bool {
    match (fs::canonicalize(a), fs::canonicalize(b)) {
        (Ok(a), Ok(b)) => a == b,
        _ => a == b,
    }
}

/// Removes files a previous update set aside next to `exe`. Only updates of an installation
/// set files aside: next to a portable copy, `.old` files are the person's own.
pub fn clean_old_files(exe: &Path) {
    let Some(dir) = exe.parent().filter(|_| is_installed(exe)) else { return };
    if let Ok(entries) = fs::read_dir(dir) {
        for entry in entries.flatten() {
            if entry.file_name().to_string_lossy().ends_with(".old") {
                let _ = fs::remove_file(entry.path());
            }
        }
    }
}

/// Whether `exe` runs from an installation made by the setup (not a portable copy).
pub fn is_installed(exe: &Path) -> bool {
    exe.parent().is_some_and(|dir| dir.join(UNINSTALLER).is_file())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn payloads_extract_and_replace_files_in_use() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let setup = dir.path().join("setup.exe");
        let stub = b"MZ-stub".to_vec();
        let mut zip = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
        zip.start_file(APP_EXE, zip::write::SimpleFileOptions::default())?;
        zip.write_all(b"app v2")?;
        zip.start_file("Third-party licenses/x/LICENSE", zip::write::SimpleFileOptions::default())?;
        zip.write_all(b"MIT")?;
        let archive = zip.finish()?.into_inner();
        let mut bytes = stub.clone();
        bytes.extend_from_slice(&archive);
        bytes.extend_from_slice(&(stub.len() as u64).to_le_bytes());
        bytes.extend_from_slice(MAGIC);
        fs::write(&setup, bytes)?;
        assert_eq!(payload(&setup)?, (stub.len() as u64, archive.len() as u64));
        let target = dir.path().join("installed");
        fs::create_dir_all(&target)?;
        fs::write(target.join(APP_EXE), b"app v1")?;
        let options = Options { dir: target.clone(), desktop: false, start_menu: false, associate: false, allow_occupied: false, projects: None };
        let (start, length) = payload(&setup)?;
        let mut archive = zip::ZipArchive::new(Section { file: File::open(&setup)?, start, length, position: 0 })?;
        for index in 0..archive.len() {
            let mut entry = archive.by_index(index)?;
            let path = options.dir.join(entry.enclosed_name().context("path")?);
            put(&path, &mut entry)?;
        }
        assert_eq!(fs::read(target.join(APP_EXE))?, b"app v2");
        assert_eq!(fs::read(target.join("Third-party licenses/x/LICENSE"))?, b"MIT");
        Ok(())
    }

    /// A setup program: `stub`, the payload of `entries` and the footer.
    fn setup(dir: &Path, stub: &[u8], entries: &[(&str, &[u8])]) -> Result<PathBuf> {
        let mut zip = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
        for (name, bytes) in entries {
            zip.start_file(*name, zip::write::SimpleFileOptions::default())?;
            zip.write_all(bytes)?;
        }
        let mut bytes = stub.to_vec();
        bytes.extend_from_slice(&zip.finish()?.into_inner());
        bytes.extend_from_slice(&(stub.len() as u64).to_le_bytes());
        bytes.extend_from_slice(MAGIC);
        let path = dir.join(format!("setup-{}.exe", uuid::Uuid::new_v4()));
        fs::write(&path, bytes)?;
        Ok(path)
    }

    /// Runs a copy of a system program as `path`, so that the file is in use as a running
    /// Dubline 2 would be.
    #[cfg(windows)]
    fn running(path: &Path) -> Result<std::process::Child> {
        let system = std::env::var_os("SystemRoot").map_or_else(|| PathBuf::from(r"C:\Windows"), PathBuf::from);
        fs::copy(system.join("System32").join("PING.EXE"), path)?;
        Ok(quiet(&mut std::process::Command::new(path))
            .args(["-n", "60", "127.0.0.1"])
            .stdout(std::process::Stdio::null())
            .spawn()?)
    }

    #[test]
    fn a_damaged_or_hostile_payload_installs_nothing_outside_the_folder() -> Result<()> {
        let dir = tempfile::tempdir()?;
        for (case, bytes) in [
            ("a tiny file", b"MZ".to_vec()),
            ("no payload", [b"MZ-stub-without-payload".as_slice(), &[0; 16]].concat()),
            ("a start past the end", [b"MZ".as_slice(), &u64::MAX.to_le_bytes(), MAGIC].concat()),
        ] {
            let path = dir.path().join("broken.exe");
            fs::write(&path, bytes)?;
            assert!(payload(&path).is_err(), "{case}");
        }
        let target = dir.path().join("Programs").join("Dubline 2");
        let hostile = setup(dir.path(), b"MZ", &[(APP_EXE, b"app"), ("../../outside.txt", b"escape")])?;
        assert!(extract(&hostile, &target, &|_| {}).is_err());
        assert!(!dir.path().join("outside.txt").exists() && !dir.path().join("Programs").join("outside.txt").exists());
        let without_app = setup(dir.path(), b"MZ", &[("README.md", b"readme")])?;
        assert!(extract(&without_app, &dir.path().join("Other"), &|_| {}).is_err());
        assert!(!dir.path().join("Other").join(UNINSTALLER).exists(), "No uninstaller for a folder without the app");
        Ok(())
    }

    #[test]
    fn an_installation_gets_the_payload_and_an_uninstaller_without_it() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let target = dir.path().join("Програми").join("Dubline 2");
        let program = setup(dir.path(), b"MZ-setup-stub", &[(APP_EXE, b"app v2"), ("Third-party licenses/zip-4/LICENSE", b"MIT")])?;
        let reports = std::cell::RefCell::new(Vec::new());
        extract(&program, &target, &|value| reports.borrow_mut().push(value))?;
        assert_eq!(fs::read(target.join(APP_EXE))?, b"app v2");
        assert_eq!(fs::read(target.join("Third-party licenses/zip-4/LICENSE"))?, b"MIT");
        assert_eq!(fs::read(target.join(UNINSTALLER))?, b"MZ-setup-stub");
        assert!(is_installed(&target.join(APP_EXE)) && !is_installed(&dir.path().join(APP_EXE)));
        let reports = reports.into_inner();
        assert!(reports.windows(2).all(|pair| pair[0] <= pair[1]) && reports.last().is_some_and(|last| *last <= 0.9));
        Ok(())
    }

    #[cfg(windows)]
    #[test]
    fn an_update_sets_a_running_program_aside_and_cleans_up_on_the_next_start() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let target = dir.path().join("Dubline 2");
        fs::create_dir_all(&target)?;
        let mut app = running(&target.join(APP_EXE))?;
        let result = (|| -> Result<()> {
            let update = setup(dir.path(), b"MZ-new-stub", &[(APP_EXE, b"app v3")])?;
            extract(&update, &target, &|_| {})?;
            assert_eq!(fs::read(target.join(APP_EXE))?, b"app v3");
            assert!(target.join("dubline.exe.old").is_file(), "The running program was set aside");
            Ok(())
        })();
        app.kill()?;
        app.wait()?;
        result?;
        // The next start of the installed program removes what the update set aside.
        clean_old_files(&target.join(APP_EXE));
        assert!(!target.join("dubline.exe.old").exists());
        assert_eq!(fs::read(target.join(APP_EXE))?, b"app v3");
        Ok(())
    }

    #[test]
    fn a_portable_copy_never_deletes_files_next_to_it() -> Result<()> {
        let dir = tempfile::tempdir()?;
        fs::write(dir.path().join(APP_EXE), b"portable")?;
        fs::write(dir.path().join("report.docx.old"), b"the person's backup")?;
        clean_old_files(&dir.path().join(APP_EXE));
        assert_eq!(fs::read(dir.path().join("report.docx.old"))?, b"the person's backup");
        Ok(())
    }

    #[cfg(windows)]
    #[test]
    fn uninstalling_removes_only_an_installation_and_reports_files_in_use() -> Result<()> {
        let dir = tempfile::tempdir()?;
        // A folder without the program is never emptied.
        let projects = dir.path().join("Projects");
        fs::create_dir_all(&projects)?;
        fs::write(projects.join("scene.dubline"), b"project")?;
        assert!(ensure_installation(&projects).is_err());
        let target = dir.path().join("Dubline 2");
        extract(&setup(dir.path(), b"MZ", &[(APP_EXE, b"app"), ("cloudflared.exe", b"tunnel")])?, &target, &|_| {})?;
        ensure_installation(&target)?;
        let mut helper = running(&target.join("cloudflared.exe"))?;
        let removal = remove_files(&target, &[]);
        helper.kill()?;
        helper.wait()?;
        assert_eq!(removal.in_use, [target.join("cloudflared.exe")]);
        assert!(removal.kept.is_empty(), "{:?}", removal.kept);
        assert!(!target.join(APP_EXE).exists() && !target.join(UNINSTALLER).exists());
        // The manifest stays while a file is left, so a second removal finishes the job.
        let again = remove_files(&target, &[]);
        assert_eq!(again, Removal::default());
        assert!(!target.exists());
        assert_eq!(fs::read(projects.join("scene.dubline"))?, b"project");
        Ok(())
    }

    #[test]
    fn uninstalling_from_a_shared_folder_keeps_everything_it_did_not_install() -> Result<()> {
        let dir = tempfile::tempdir()?;
        // Someone installed into their desktop, which also holds their projects and the
        // Dubline 2 storage folder.
        let desktop = dir.path().join("Desktop");
        fs::create_dir_all(desktop.join("Work"))?;
        fs::write(desktop.join("notes.txt"), b"mine")?;
        fs::write(desktop.join("Work").join("scene.dubline"), b"project")?;
        let storage = desktop.join("Dubline");
        fs::create_dir_all(storage.join("media"))?;
        fs::write(storage.join("media").join("clip.mp4"), b"video")?;
        assert_eq!(target(&desktop), Target::Occupied);
        let program = setup(dir.path(), b"MZ", &[(APP_EXE, b"app"), ("cloudflared.exe", b"tunnel"), ("Third-party licenses/zip/LICENSE", b"MIT")])?;
        let options = Options { dir: desktop.clone(), desktop: false, start_menu: false, associate: false, allow_occupied: false, projects: None };
        let refused = install(&program, &options, &|_| {}).expect_err("An occupied folder needs a confirmation");
        assert!(format!("{refused:#}").contains("already holds other files"));
        assert!(!desktop.join(APP_EXE).exists(), "Nothing was installed");
        extract(&program, &desktop, &|_| {})?;
        assert_eq!(target(&desktop), Target::Installation);
        let manifest = Manifest::read(&desktop).context("manifest")?;
        assert_eq!(
            manifest.files.iter().map(String::as_str).collect::<Vec<_>>(),
            ["Third-party licenses/zip/LICENSE", "cloudflared.exe", APP_EXE, UNINSTALLER]
        );
        assert_eq!(manifest.dirs.iter().map(String::as_str).collect::<Vec<_>>(), ["Third-party licenses", "Third-party licenses/zip"]);
        let removal = remove_files(&desktop, &[storage.clone()]);
        assert!(removal.in_use.is_empty());
        assert_eq!(removal.kept, [storage.clone(), desktop.join("Work"), desktop.join("notes.txt")]);
        for name in [APP_EXE, UNINSTALLER, "cloudflared.exe", "Third-party licenses", MANIFEST] {
            assert!(!desktop.join(name).exists(), "{name} was removed");
        }
        assert_eq!(fs::read(desktop.join("notes.txt"))?, b"mine");
        assert_eq!(fs::read(desktop.join("Work").join("scene.dubline"))?, b"project");
        assert_eq!(fs::read(storage.join("media").join("clip.mp4"))?, b"video");
        Ok(())
    }

    #[test]
    fn an_update_keeps_the_record_of_the_first_install() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let target = dir.path().join("Dubline 2");
        extract(&setup(dir.path(), b"MZ", &[(APP_EXE, b"v1"), ("old-helper.dll", b"x"), ("Third-party licenses/a/LICENSE", b"MIT")])?, &target, &|_| {})?;
        // The folder existed for the update: it is still the installation's own.
        extract(&setup(dir.path(), b"MZ", &[(APP_EXE, b"v2"), ("Third-party licenses/b/LICENSE", b"MIT")])?, &target, &|_| {})?;
        let manifest = Manifest::read(&target).context("manifest")?;
        assert!(manifest.dirs.contains("") && manifest.dirs.contains("Third-party licenses/a") && manifest.dirs.contains("Third-party licenses/b"));
        assert!(manifest.files.contains("old-helper.dll"), "A file the update did not replace is still removed later");
        assert_eq!(remove_files(&target, &[]), Removal::default());
        assert!(!target.exists());
        Ok(())
    }

    #[test]
    fn an_installation_without_a_manifest_loses_only_known_files() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let target = dir.path().join("Tools");
        fs::create_dir_all(target.join(LEGACY_LICENSES).join("zip"))?;
        for name in LEGACY_FILES {
            fs::write(target.join(name), b"ours")?;
        }
        fs::write(target.join("dubline.exe.old"), b"set aside")?;
        fs::write(target.join(LEGACY_LICENSES).join("zip").join("LICENSE"), b"MIT")?;
        fs::write(target.join("budget.xlsx"), b"theirs")?;
        fs::create_dir_all(target.join("Recordings"))?;
        fs::write(target.join("Recordings").join("take.wav"), b"theirs")?;
        let removal = remove_files(&target, &[]);
        assert!(removal.in_use.is_empty());
        assert_eq!(removal.kept, [target.join("Recordings"), target.join("budget.xlsx")]);
        for name in LEGACY_FILES.iter().chain(&["dubline.exe.old", LEGACY_LICENSES]) {
            assert!(!target.join(name).exists(), "{name}");
        }
        // A folder not named like the setup's own stays even when empty.
        let empty = dir.path().join("Apps");
        fs::create_dir_all(&empty)?;
        fs::write(empty.join(APP_EXE), b"ours")?;
        remove_files(&empty, &[]);
        assert!(empty.is_dir() && !empty.join(APP_EXE).exists());
        let named = dir.path().join(NAME);
        fs::create_dir_all(&named)?;
        fs::write(named.join(UNINSTALLER), b"ours")?;
        remove_files(&named, &[]);
        assert!(!named.exists());
        Ok(())
    }

    #[test]
    fn a_damaged_manifest_never_reaches_outside_the_folder() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let target = dir.path().join("Dubline 2");
        fs::create_dir_all(&target)?;
        fs::write(target.join(APP_EXE), b"ours")?;
        fs::write(dir.path().join("outside.txt"), b"theirs")?;
        let hostile = Manifest {
            files: ["../outside.txt", APP_EXE, "C:/Windows/win.ini"].map(str::to_owned).into(),
            dirs: ["..", ""].map(str::to_owned).into(),
        };
        hostile.write(&target)?;
        remove_files(&target, &[]);
        assert_eq!(fs::read(dir.path().join("outside.txt"))?, b"theirs");
        assert!(dir.path().is_dir() && !target.exists());
        Ok(())
    }

    #[test]
    fn setup_points_the_app_at_the_chosen_project_folder() -> Result<()> {
        let root = tempfile::tempdir()?;
        let read = |data: &Path| -> Result<serde_json::Value> { Ok(serde_json::from_slice(&fs::read(data.join("settings.json"))?)?) };
        // A first install: no settings yet; the folder is used straight away.
        let data = root.path().join("fresh");
        let chosen = root.path().join("Projects");
        let target = set_projects(&data, &chosen)?;
        assert_eq!(target, chosen.join("Dubline"));
        assert!(target.is_dir());
        assert_eq!(read(&data)?["workspace"], serde_json::json!(target));
        assert_eq!(projects_dir(&data), target);
        // Choosing the same place again writes nothing.
        let before = fs::metadata(data.join("settings.json"))?.modified()?;
        set_projects(&data, &chosen)?;
        assert_eq!(fs::metadata(data.join("settings.json"))?.modified()?, before);

        // Projects exist in the default folder: they move at the next start; other settings stay.
        let data = root.path().join("used");
        fs::create_dir_all(data.join("workspace").join("scenes"))?;
        fs::write(data.join("workspace").join("scenes").join(format!("{}.json", uuid::Uuid::new_v4())), b"{}")?;
        fs::write(data.join("settings.json"), br#"{"name":"Mira","theme":"Light"}"#)?;
        let elsewhere = root.path().join("Elsewhere");
        set_projects(&data, &elsewhere)?;
        let settings = read(&data)?;
        assert_eq!(settings["pending_workspace"], serde_json::json!(elsewhere));
        assert!(settings.get("workspace").is_none(), "Projects stay where they are until the app moves them");
        assert_eq!(settings["name"], "Mira");
        assert_eq!(fs::read(data.join("settings.json.bak"))?, br#"{"name":"Mira","theme":"Light"}"#);

        // A folder that already holds projects is used as it is, without a move.
        let existing = root.path().join("Shared");
        fs::create_dir_all(existing.join("Dubline").join("scenes"))?;
        fs::write(existing.join("Dubline").join("scenes").join(format!("{}.json", uuid::Uuid::new_v4())), b"{}")?;
        set_projects(&data, &existing)?;
        let settings = read(&data)?;
        assert_eq!(settings["workspace"], serde_json::json!(existing.join("Dubline")));
        assert!(settings.get("pending_workspace").is_none());

        // Keeping the current folder calls off a move chosen earlier and not made yet.
        let data = root.path().join("waiting");
        let kept = root.path().join("Kept");
        fs::create_dir_all(kept.join("Dubline").join("scenes"))?;
        fs::write(kept.join("Dubline").join("scenes").join(format!("{}.json", uuid::Uuid::new_v4())), b"{}")?;
        fs::create_dir_all(&data)?;
        let stale = root.path().join("Gone");
        fs::write(data.join("settings.json"), serde_json::to_vec(&serde_json::json!({ "workspace": kept.join("Dubline"), "pending_workspace": stale }))?)?;
        assert_eq!(set_projects(&data, &kept)?, kept.join("Dubline"));
        let settings = read(&data)?;
        assert_eq!(settings["workspace"], serde_json::json!(kept.join("Dubline")));
        assert!(settings.get("pending_workspace").is_none(), "The earlier move is called off");
        assert!(!stale.exists());

        // A folder that cannot hold files is refused and the settings stay as they were.
        let blocker = root.path().join("file.txt");
        fs::write(&blocker, b"not a folder")?;
        let saved = fs::read(data.join("settings.json"))?;
        assert!(set_projects(&data, &blocker).is_err());
        assert_eq!(fs::read(data.join("settings.json"))?, saved);
        Ok(())
    }
}
