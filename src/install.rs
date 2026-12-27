//! Installation of Dubline 2 for the current user: files from the setup
//! payload, shortcuts, the Apps & features entry, the optional `.dubline`
//! association and removal. User data in `%LOCALAPPDATA%\Dubline 2` stays.
use anyhow::{Context, Result, bail, ensure};
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use tempfile::NamedTempFile;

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

/// What `dir` holds, before installing into it. An `uninstall.exe` alone proves nothing: many
/// programs have one.
pub fn target(dir: &Path) -> Target {
    let Ok(mut entries) = fs::read_dir(dir) else { return Target::Empty };
    if entries.next().is_none() {
        return Target::Empty;
    }
    // A lone program or manifest may be all that is left after an interrupted
    // repair. In a shared folder a portable dubline.exe proves no ownership.
    if [APP_EXE, MANIFEST].iter().any(|name| dir.join(name).is_file())
        && (entries.next().is_none() || registered(dir) || Manifest::installation(dir).is_some())
    {
        return Target::Installation;
    }
    Target::Occupied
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
    crate::desktop::registry_text(UNINSTALL_KEY, "InstallLocation").map(|value| value.trim().to_owned()).filter(|value| !value.is_empty()).map(PathBuf::from)
}

fn registered(dir: &Path) -> bool {
    installed_dir().is_some_and(|installed| same(&installed, dir))
}

/// Whether `exe` is the uninstaller of an installation: the setup program without its payload.
pub fn is_uninstaller(exe: &Path) -> bool {
    exe.file_name().is_some_and(|name| name.eq_ignore_ascii_case(UNINSTALLER)) && payload(exe).is_err()
}

/// Whether Dubline 2 starts after an installation without a window. An update closed it, so it
/// comes back also when the update failed and the previous version stayed.
pub fn starts_after(run: bool, update: bool, installed: bool) -> bool {
    run && (installed || update)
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

/// A free name next to `path` for the file there, which an installation replaces: `old` for a
/// file of the previous version, `bak` for one of the person.
fn spare(path: &Path, ending: &str) -> PathBuf {
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    (1..)
        .map(|number| path.with_file_name(if number == 1 { format!("{name}.{ending}") } else { format!("{name}.{number}.{ending}") }))
        .find(|path| !path.exists())
        .unwrap_or_else(|| path.to_path_buf())
}

/// A file of the payload, complete, waiting next to its place.
struct Staged {
    file: NamedTempFile,
    path: PathBuf,
    /// Whether a file at `path` belongs to an installation; others are kept under a new name.
    ours: bool,
}

/// Writes the content for `path` next to it, leaving what is there untouched.
fn stage(path: PathBuf, reader: &mut impl Read, ours: bool) -> Result<Staged> {
    let parent = crate::archive::parent(&path);
    fs::create_dir_all(parent)?;
    let mut file = crate::archive::temp_in(parent)?;
    std::io::copy(reader, &mut file)?;
    // Programs reach the disk before the previous version goes.
    if path.extension().is_some_and(|ext| ext == "exe") {
        file.as_file().sync_all()?;
    }
    Ok(Staged { file, path, ours })
}

/// Puts the staged files in their places. A file in use, such as a running program, can be
/// renamed but not overwritten, so what was there moves aside first, and it comes back when
/// any of the files cannot be replaced. Returns the files of the previous version that are
/// still in use and stay aside.
fn replace(staged: Vec<Staged>) -> Result<Vec<PathBuf>> {
    let mut done: Vec<(PathBuf, Option<PathBuf>)> = Vec::new();
    let mut leftovers = Vec::new();
    let result = staged.into_iter().try_for_each(|Staged { file, path, ours }| -> Result<()> {
        let previous = path.exists().then(|| spare(&path, if ours { "old" } else { "bak" }));
        if let Some(previous) = &previous {
            if ours {
                leftovers.push(previous.clone());
            }
            fs::rename(&path, previous).with_context(|| format!("{} is in use", path.display()))?;
        }
        done.push((path.clone(), previous));
        crate::archive::place(file, &path, &std::sync::atomic::AtomicBool::new(false))
    });
    if let Err(error) = result {
        for (path, previous) in done.into_iter().rev() {
            let _ = match previous {
                Some(previous) => fs::rename(previous, path),
                None => fs::remove_file(path),
            };
        }
        return Err(error);
    }
    // A program that still runs keeps its file until the next start.
    leftovers.retain(|file| fs::remove_file(file).is_err());
    Ok(leftovers)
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
    // A protected or unreachable desktop is no reason to call the installation failed.
    let _ = shortcuts(options);
    if options.associate {
        crate::desktop::register_association(&options.dir.join(APP_EXE))?;
    }
    if let Some(parent) = &options.projects {
        set_projects(&crate::studio::data_dir()?, parent)?;
    }
    progress(1.0);
    Ok(())
}

type Settings = serde_json::Map<String, serde_json::Value>;

fn read_settings(path: &Path) -> Option<Settings> {
    serde_json::from_slice(&fs::read(path).ok()?).ok()
}

/// The settings in `data`, from the copy of the last readable ones when a crash cut them off,
/// as the app reads them.
fn settings(data: &Path) -> Settings {
    ["settings.json", "settings.json.bak"].iter().find_map(|name| read_settings(&data.join(name))).unwrap_or_default()
}

fn folder_setting(settings: &Settings, key: &str) -> Option<PathBuf> {
    settings.get(key).and_then(|value| value.as_str()).filter(|path| !path.is_empty()).map(PathBuf::from)
}

/// Where Dubline 2 keeps projects now, by the settings in `data`: the chosen folder, or the
/// default `workspace` folder next to the settings.
pub fn projects_dir(data: &Path) -> PathBuf {
    folder_setting(&settings(data), "workspace").unwrap_or_else(|| data.join("workspace"))
}

/// Points Dubline 2 at the project folder chosen in setup: `<parent>/Dubline`, like the
/// storage setting in the app. A folder that already holds projects is used as it is;
/// projects that exist elsewhere move there the next time Dubline 2 starts. Other settings
/// are kept. Returns the folder projects will live in.
pub fn set_projects(data: &Path, parent: &Path) -> Result<PathBuf> {
    // The app starts from any folder, so a relative one would mean another place each time.
    let parent = &std::path::absolute(parent)?;
    let destination = crate::workspace::destination_for(parent);
    let current = projects_dir(data);
    // A move still waiting from an earlier choice is replaced by this one: keeping the current
    // folder must also call off that move.
    let mut settings = settings(data);
    if same(&destination, &current) && folder_setting(&settings, "pending_workspace").is_none() {
        return Ok(destination);
    }
    crate::workspace::check_writable(&destination)?;
    fs::create_dir_all(data)?;
    let path = data.join("settings.json");
    if crate::workspace::is_workspace(&destination) || !crate::workspace::is_workspace(&current) {
        settings.insert("workspace".into(), serde_json::json!(destination));
        settings.remove("pending_workspace");
    } else {
        settings.insert("pending_workspace".into(), serde_json::json!(parent));
    }
    if read_settings(&path).is_some() {
        fs::copy(&path, data.join("settings.json.bak"))?;
    }
    let bytes = serde_json::to_vec(&serde_json::Value::Object(settings))?;
    crate::archive::atomic_write(&path, |file| Ok(std::io::Write::write_all(file, &bytes)?))?;
    Ok(destination)
}

/// The files of an installation: the payload of `setup`, the uninstaller and the manifest
/// that lists both, with the folders the installation created. A failure leaves the folder as
/// it was, with the previous version if there was one.
fn extract(setup: &Path, dir: &Path, progress: &dyn Fn(f32)) -> Result<()> {
    let mut made = Vec::new();
    let result = unpack(setup, dir, &mut made, progress);
    if result.is_err() {
        for folder in made.iter().rev() {
            let _ = fs::remove_dir(folder);
        }
    }
    result
}

/// [`extract`], noting the folders it makes in `made`, outer ones first.
fn unpack(setup: &Path, dir: &Path, made: &mut Vec<PathBuf>, progress: &dyn Fn(f32)) -> Result<()> {
    let (start, length) = payload(setup)?;
    let section = Section { file: File::open(setup)?, start, length, position: 0 };
    let mut archive = zip::ZipArchive::new(section)?;
    let mut size = start;
    for index in 0..archive.len() {
        size = size.saturating_add(archive.by_index(index)?.size());
    }
    crate::workspace::ensure_space(dir, size)?;
    // An update keeps what earlier installs recorded, so that removal still finds it.
    let recorded = Manifest::installation(dir);
    let legacy = recorded.is_none() && registered(dir);
    let ours = match &recorded {
        Some(manifest) => manifest.files.clone(),
        None if legacy => Manifest::legacy(dir).files,
        // A stand-alone app can be repaired, but must not claim a neighbour's
        // uninstaller, README, licenses or .old backups as files of its own.
        None if dir.join(APP_EXE).is_file() && target(dir) == Target::Installation => [APP_EXE.to_owned()].into(),
        None => Default::default(),
    };
    let mut manifest = recorded.unwrap_or_else(|| Manifest {
        aside: if legacy { programs_aside() } else { Default::default() },
        ..Default::default()
    });
    if !dir.exists() {
        manifest.dirs.insert(String::new());
        made.push(dir.to_path_buf());
    }
    fs::create_dir_all(dir)?;
    let mut staged = Vec::new();
    let count = archive.len().max(1);
    for index in 0..archive.len() {
        let mut entry = archive.by_index(index)?;
        let Some(relative) = entry.enclosed_name() else { bail!("The setup payload has an unsafe path") };
        let folder = if entry.is_dir() { Some(relative.as_path()) } else { relative.parent() };
        let ancestors: Vec<_> = folder.into_iter().flat_map(Path::ancestors).filter(|path| !path.as_os_str().is_empty()).collect();
        for ancestor in ancestors.into_iter().rev() {
            if !dir.join(ancestor).exists() {
                manifest.dirs.insert(Manifest::key(ancestor));
                made.push(dir.join(ancestor));
            }
        }
        let path = dir.join(&relative);
        if entry.is_dir() {
            fs::create_dir_all(&path)?;
        } else {
            let key = Manifest::key(&relative);
            staged.push(stage(path, &mut entry, ours.contains(&key))?);
            manifest.files.insert(key);
        }
        progress((index + 1) as f32 / count as f32 * 0.9);
    }
    ensure!(staged.iter().any(|file| file.path == dir.join(APP_EXE)), "The setup payload has no {APP_EXE}");
    // The uninstaller is the setup program without its payload.
    let mut stub = File::open(setup)?.take(start);
    staged.push(stage(dir.join(UNINSTALLER), &mut stub, ours.contains(UNINSTALLER))?);
    // A generic install-manifest.json may belong to the other program too.
    let previous = dir.join(MANIFEST);
    if !legacy && !ours.contains(UNINSTALLER) && previous.is_file() {
        staged.push(stage(spare(&previous, "bak"), &mut File::open(&previous)?, false)?);
    }
    manifest.clean(dir);
    let aside = replace(staged)?;
    manifest.aside.extend(aside.iter().filter_map(|path| path.strip_prefix(dir).ok()).map(Manifest::key));
    // What appears under the names of the programs later comes from an update that was cut
    // short; a file that is there already is the person's.
    manifest.aside.extend(programs_aside().into_iter().filter(|name| !dir.join(name).exists()));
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
    /// Where updates set aside files of the previous version that are in use. Any other `.old`
    /// file is the person's own.
    #[serde(default = "programs_aside")]
    aside: std::collections::BTreeSet<String>,
}

/// The programs that updates set aside, also before the manifest listed them.
fn programs_aside() -> std::collections::BTreeSet<String> {
    [APP_EXE, "cloudflared.exe"].map(|name| format!("{name}.old")).into()
}

impl Manifest {
    fn key(relative: &Path) -> String {
        relative.components().map(|part| part.as_os_str().to_string_lossy().into_owned()).collect::<Vec<_>>().join("/")
    }

    fn read(dir: &Path) -> Option<Self> {
        serde_json::from_slice(&fs::read(dir.join(MANIFEST)).ok()?).ok()
    }

    fn installation(dir: &Path) -> Option<Self> {
        Self::read(dir).filter(|manifest| manifest.files.contains(APP_EXE) && manifest.files.contains(UNINSTALLER))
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
        let mut manifest = Self { aside: programs_aside(), ..Self::default() };
        manifest.files.extend(LEGACY_FILES.iter().map(|name| (*name).to_owned()));
        fn walk(dir: &Path, relative: &Path, manifest: &mut Manifest) {
            let folder = dir.join(relative);
            if !crate::archive::plain_dir(&folder) { return; }
            let Ok(entries) = fs::read_dir(folder) else { return };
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

    /// Removes the files that updates set aside and takes them off the list; one still in use
    /// stays for the next time. Returns whether the list changed.
    fn clean(&mut self, dir: &Path) -> bool {
        let before = self.aside.len();
        self.aside.retain(|key| Self::path(dir, key).is_some_and(|path| !path.is_file() || fs::remove_file(path).is_err()));
        self.aside.len() != before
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
        // An occupied folder can contain links back to itself or to a
        // different drive. Don't follow those while registering the app.
        if !crate::archive::plain_dir(dir) { return 0; }
        let Ok(entries) = fs::read_dir(dir) else { return 0 };
        entries.flatten().filter_map(|entry| {
            let meta = entry.metadata().ok()?;
            if meta.is_dir() { Some(walk(&entry.path())) } else { meta.is_file().then_some(meta.len()) }
        }).fold(0, u64::saturating_add)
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
    let mut result = Ok(());
    for (wanted, path) in [(options.desktop, desktop), (options.start_menu, programs)] {
        let Some(path) = path else { continue };
        if wanted {
            result = result.and(create_link(&path, &target));
        } else {
            let _ = fs::remove_file(path);
        }
    }
    result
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
    let registered = registered(dir);
    // The registered folder is Dubline 2's own even when only its uninstaller is left there.
    if !registered {
        ensure_installation(dir)?;
    }
    let (desktop, programs) = shortcut_paths();
    for link in [desktop, programs].into_iter().flatten() {
        let _ = fs::remove_file(link);
    }
    let _ = crate::desktop::unregister_association(&dir.join(APP_EXE));
    let removal = remove_files(dir, &protected());
    // While something is left, the entry in Apps & features is the way to try again.
    if registered && removal.in_use.is_empty() {
        let _ = reg(&["delete", UNINSTALL_KEY, "/f"]);
    }
    Ok(removal)
}

/// The folders of Dubline 2 data: the settings folder and the chosen project storage.
fn protected() -> Vec<PathBuf> {
    let Ok(data) = crate::studio::data_dir() else { return Vec::new() };
    let settings = settings(&data);
    let chosen = ["workspace", "pending_workspace"].map(|key| folder_setting(&settings, key));
    std::iter::once(data).chain(chosen.into_iter().flatten()).filter(|path| path.is_absolute()).collect()
}

/// Whether `path` belongs to the data in `folder` rather than to the program in `dir`. The
/// program may have been installed among the data: then only what Dubline 2 keeps there counts.
fn is_data(path: &Path, folder: &Path, dir: &Path) -> bool {
    if !inside(path, folder) {
        return false;
    }
    let settings = |name: &str| same(crate::archive::parent(path), folder) && path.file_name().is_some_and(|file| file == name);
    !inside(dir, folder)
        || same(path, folder)
        || ["workspace"].iter().chain(&crate::workspace::FOLDERS).any(|name| inside(path, &folder.join(name)))
        || ["settings.json", "settings.json.bak"].into_iter().any(settings)
}

/// Removes what the installation in `dir` recorded, except the data in `protected`. The
/// uninstaller goes last, once nothing else is left: until then it can finish the job.
fn remove_files(dir: &Path, protected: &[PathBuf]) -> Removal {
    let manifest = Manifest::read(dir).unwrap_or_else(|| Manifest::legacy(dir));
    let shielded = |path: &Path| protected.iter().any(|folder| is_data(path, folder, dir));
    let mut removal = Removal::default();
    let (last, files): (Vec<_>, Vec<_>) = manifest.files.union(&manifest.aside).partition(|key| *key == UNINSTALLER);
    for key in files.into_iter().chain(last) {
        let Some(path) = Manifest::path(dir, key).filter(|path| !shielded(path)) else { continue };
        let uninstaller = key == UNINSTALLER;
        if uninstaller && !removal.in_use.is_empty() {
            continue;
        }
        let mut removed = !path.is_file() || fs::remove_file(&path).is_ok();
        // The uninstaller starts its copy and only then ends itself.
        for _ in 0..if uninstaller { 20 } else { 0 } {
            if removed {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
            removed = fs::remove_file(&path).is_ok();
        }
        if !removed {
            removal.in_use.push(path);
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
            .filter(|path| removal.in_use.is_empty() || !path.ends_with(UNINSTALLER))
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
    ensure!(target(dir) == Target::Installation, "{} is not a Dubline 2 installation", dir.display());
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
    let Some(mut manifest) = Manifest::installation(dir) else {
        Manifest::legacy(dir).clean(dir);
        return;
    };
    // A name that is free again may be the person's next time.
    if manifest.clean(dir) {
        let _ = manifest.write(dir);
    }
}

/// Whether `exe` runs from an installation made by the setup (not a portable copy).
pub fn is_installed(exe: &Path) -> bool {
    let Some(dir) = exe.parent() else { return false };
    exe.file_name().is_some_and(|name| name.eq_ignore_ascii_case(APP_EXE))
        && exe.is_file()
        && dir.join(UNINSTALLER).is_file()
        && (Manifest::installation(dir).is_some() || registered(dir))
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
            replace(vec![stage(path, &mut entry, true)?])?;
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

    #[cfg(windows)]
    #[test]
    fn an_update_works_while_a_program_the_last_one_set_aside_still_runs() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let target = dir.path().join("Dubline 2");
        let version = |text: &str| setup(dir.path(), b"MZ", &[(APP_EXE, text.as_bytes()), ("cloudflared.exe", text.as_bytes())]);
        extract(&version("v1")?, &target, &|_| {})?;
        fs::remove_file(target.join("cloudflared.exe"))?;
        let mut helper = running(&target.join("cloudflared.exe"))?;
        let first = version("v2").and_then(|update| extract(&update, &target, &|_| {}));
        clean_old_files(&target.join(APP_EXE));
        let second = version("v3").and_then(|update| extract(&update, &target, &|_| {}));
        let kept = target.join("cloudflared.exe.old").is_file();
        helper.kill()?;
        helper.wait()?;
        first.context("the first update")?;
        second.context("the second update")?;
        assert!(kept, "The running program keeps its file");
        assert_eq!(fs::read(target.join(APP_EXE))?, b"v3");
        assert_eq!(fs::read(target.join("cloudflared.exe"))?, b"v3");
        // Once it ended, nothing of it stays.
        clean_old_files(&target.join(APP_EXE));
        assert!(!target.join("cloudflared.exe.old").exists());
        assert!(!Manifest::read(&target).context("manifest")?.aside.contains("cloudflared.exe.old"));
        Ok(())
    }

    #[cfg(windows)]
    #[test]
    fn every_program_set_aside_is_removed_in_the_end() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let target = dir.path().join("Dubline 2");
        let update = || setup(dir.path(), b"MZ", &[(APP_EXE, b"app"), ("cloudflared.exe", b"tunnel")]);
        extract(&update()?, &target, &|_| {})?;
        let mut helpers = Vec::new();
        let result = (|| -> Result<Removal> {
            for _ in 0..2 {
                fs::remove_file(target.join("cloudflared.exe"))?;
                helpers.push(running(&target.join("cloudflared.exe"))?);
                extract(&update()?, &target, &|_| {})?;
            }
            Ok(remove_files(&target, &[]))
        })();
        for mut helper in helpers {
            helper.kill()?;
            helper.wait()?;
        }
        assert_eq!(result?.in_use, ["cloudflared.exe.2.old", "cloudflared.exe.old"].map(|name| target.join(name)));
        assert_eq!(remove_files(&target, &[]), Removal::default());
        assert!(!target.exists());
        Ok(())
    }

    #[test]
    fn programs_set_aside_by_earlier_versions_are_still_cleaned_up() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let target = dir.path().join("Dubline 2");
        let program = setup(dir.path(), b"MZ", &[(APP_EXE, b"app"), ("README.md", b"Dubline")])?;
        extract(&program, &target, &|_| {})?;
        // Their list of files does not tell what they set aside.
        let earlier = || -> Result<()> {
            let mut manifest: serde_json::Value = serde_json::from_slice(&fs::read(target.join(MANIFEST))?)?;
            manifest.as_object_mut().context("manifest")?.remove("aside").context("the list")?;
            fs::write(target.join(MANIFEST), serde_json::to_vec(&manifest)?)?;
            for name in ["dubline.exe.old", "cloudflared.exe.old", "README.md.old"] {
                fs::write(target.join(name), b"old")?;
            }
            Ok(())
        };
        let gone = || !target.join("dubline.exe.old").exists() && !target.join("cloudflared.exe.old").exists() && target.join("README.md.old").exists();
        earlier()?;
        clean_old_files(&target.join(APP_EXE));
        assert!(gone(), "at the start");
        earlier()?;
        extract(&program, &target, &|_| {})?;
        assert!(gone(), "in an update");
        earlier()?;
        assert_eq!(remove_files(&target, &[]).kept, [target.join("README.md.old")]);
        assert!(gone(), "in a removal");
        Ok(())
    }

    #[test]
    fn a_backup_of_the_person_named_old_survives_installation_and_update() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let target = dir.path().join("SomeApp");
        fs::create_dir_all(&target)?;
        fs::write(target.join("README.md"), b"SomeApp's readme")?;
        let backups = ["README.md.old", "dubline.exe.old"].map(|name| target.join(name));
        for path in &backups {
            fs::write(path, b"SomeApp's older file")?;
        }
        for version in ["the installation", "an update"] {
            extract(&setup(dir.path(), b"MZ", &[(APP_EXE, b"app"), ("README.md", b"Dubline")])?, &target, &|_| {})?;
            // What the first start of Dubline 2 does.
            clean_old_files(&target.join(APP_EXE));
            assert!(backups.iter().all(|path| path.exists()), "the person's file is gone after {version}");
        }
        assert_eq!(remove_files(&target, &[]).kept, [target.join("README.md.bak"), backups[0].clone(), backups[1].clone()]);
        for path in &backups {
            assert_eq!(fs::read(path)?, b"SomeApp's older file");
        }
        Ok(())
    }

    #[test]
    fn an_installation_among_other_files_keeps_those_it_would_replace() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let target = dir.path().join("SomeApp");
        fs::create_dir_all(&target)?;
        for name in [UNINSTALLER, "README.md", "README.md.bak"] {
            fs::write(target.join(name), format!("SomeApp's {name}"))?;
        }
        let version = |text: &str| setup(dir.path(), b"MZ", &[(APP_EXE, text.as_bytes()), ("README.md", text.as_bytes())]);
        // An update replaces only what the installation before it wrote.
        for text in ["v1", "v2"] {
            extract(&version(text)?, &target, &|_| {})?;
            assert_eq!(fs::read_to_string(target.join("README.md"))?, text);
        }
        clean_old_files(&target.join(APP_EXE));
        let removal = remove_files(&target, &[]);
        assert_eq!(removal.kept, ["README.md.2.bak", "README.md.bak", "uninstall.exe.bak"].map(|name| target.join(name)));
        for (kept, name) in [("README.md.2.bak", "README.md"), ("README.md.bak", "README.md.bak"), ("uninstall.exe.bak", UNINSTALLER)] {
            assert_eq!(fs::read_to_string(target.join(kept))?, format!("SomeApp's {name}"));
        }
        Ok(())
    }

    #[test]
    fn files_replaced_before_a_failure_come_back() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = |name: &str| dir.path().join(name);
        fs::write(path(APP_EXE), b"app v1")?;
        fs::write(path("notes.txt"), b"mine")?;
        let mut staged = Vec::new();
        for (name, ours) in [(APP_EXE, true), ("notes.txt", false), ("new.txt", true), ("last.txt", true)] {
            staged.push(stage(path(name), &mut &b"v2"[..], ours)?);
        }
        // The last file is lost before it reaches its place.
        fs::remove_file(staged[3].file.path())?;
        assert!(replace(staged).is_err());
        assert_eq!((fs::read(path(APP_EXE))?, fs::read(path("notes.txt"))?), (b"app v1".to_vec(), b"mine".to_vec()));
        assert_eq!(fs::read_dir(dir.path())?.count(), 2, "Nothing else stays");
        Ok(())
    }

    #[test]
    fn the_uninstaller_is_the_setup_without_a_payload() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let program = setup(dir.path(), b"MZ-a-setup-program-of-some-length", &[(APP_EXE, b"app")])?;
        let target = dir.path().join("Dubline 2");
        extract(&program, &target, &|_| {})?;
        assert!(is_uninstaller(&target.join(UNINSTALLER)) && !is_uninstaller(&program));
        // A download that was cut short is a broken setup, and a renamed setup still installs.
        fs::copy(target.join(UNINSTALLER), dir.path().join("Setup.exe"))?;
        assert!(!is_uninstaller(&dir.path().join("Setup.exe")));
        fs::copy(&program, dir.path().join(UNINSTALLER))?;
        assert!(!is_uninstaller(&dir.path().join(UNINSTALLER)));
        Ok(())
    }

    #[test]
    fn dubline_comes_back_after_an_update_that_failed() {
        for (run, update, installed, starts) in [(true, true, false, true), (true, true, true, true), (true, false, false, false), (true, false, true, true), (false, true, true, false)] {
            assert_eq!(starts_after(run, update, installed), starts, "{run} {update} {installed}");
        }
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
        // The uninstaller and the manifest stay while a file is left, so a second removal
        // finishes the job.
        assert!(!target.join(APP_EXE).exists() && target.join(UNINSTALLER).exists());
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
            aside: ["../outside.txt"].map(str::to_owned).into(),
        };
        hostile.write(&target)?;
        clean_old_files(&target.join(APP_EXE));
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

    #[test]
    fn an_installed_copy_removes_only_the_files_its_updates_set_aside() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let target = dir.path().join("Tools");
        fs::create_dir_all(&target)?;
        fs::write(target.join("report.docx.old"), b"the person's backup")?;
        extract(&setup(dir.path(), b"MZ", &[(APP_EXE, b"app")])?, &target, &|_| {})?;
        fs::write(target.join("dubline.exe.old"), b"previous version")?;
        clean_old_files(&target.join(APP_EXE));
        assert!(!target.join("dubline.exe.old").exists());
        assert_eq!(fs::read(target.join("report.docx.old")).ok().as_deref(), Some(&b"the person's backup"[..]));
        Ok(())
    }

    #[test]
    fn an_update_that_fails_midway_keeps_the_previous_program() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let target = dir.path().join("Dubline 2");
        extract(&setup(dir.path(), b"MZ", &[(APP_EXE, b"app v1")])?, &target, &|_| {})?;
        // The new program cannot be read in full: its bytes do not match their checksum.
        let mut zip = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
        zip.start_file(APP_EXE, zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored))?;
        zip.write_all(b"app v2 from a damaged setup")?;
        let mut archive = zip.finish()?.into_inner();
        let at = archive.windows(6).position(|bytes| bytes == b"app v2").context("program bytes")?;
        archive[at] ^= 0xFF;
        let update = dir.path().join("update.exe");
        fs::write(&update, [b"MZ".as_slice(), &archive, &2u64.to_le_bytes(), MAGIC].concat())?;
        assert!(extract(&update, &target, &|_| {}).is_err());
        assert_eq!(String::from_utf8_lossy(&fs::read(target.join(APP_EXE))?), "app v1");
        Ok(())
    }

    #[test]
    fn uninstalling_from_inside_the_project_folder_removes_the_program_and_keeps_the_projects() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let program = setup(dir.path(), b"MZ", &[(APP_EXE, b"app"), ("cloudflared.exe", b"tunnel")])?;
        let mut stayed = Vec::new();
        // Below the project folder, and straight in the settings folder.
        for (data, target) in [("Dubline", "Dubline/Dubline 2"), ("Settings", "Settings")] {
            let (data, target) = (dir.path().join(data), dir.path().join(target));
            fs::create_dir_all(data.join("scenes"))?;
            fs::write(data.join("scenes").join("x.json"), b"scene")?;
            fs::write(data.join("settings.json"), b"{}")?;
            extract(&program, &target, &|_| {})?;
            let removal = remove_files(&target, &[data.clone()]);
            assert!(removal.in_use.is_empty());
            assert_eq!(fs::read(data.join("scenes").join("x.json"))?, b"scene");
            assert_eq!(fs::read(data.join("settings.json"))?, b"{}");
            stayed.extend([APP_EXE, "cloudflared.exe"].map(|name| target.join(name)).into_iter().filter(|path| path.exists()));
        }
        assert!(stayed.is_empty(), "The program stayed: {stayed:?}");
        Ok(())
    }

    #[test]
    fn a_manifest_that_names_project_files_never_removes_them() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let target = dir.path().join("Dubline 2");
        let storage = target.join("Dubline");
        fs::create_dir_all(storage.join("media"))?;
        fs::write(target.join(APP_EXE), b"app")?;
        fs::write(storage.join("media").join("clip.mp4"), b"video")?;
        fs::create_dir_all(storage.join("recordings"))?;
        let manifest = Manifest {
            files: [APP_EXE, "Dubline/media/clip.mp4"].map(str::to_owned).into(),
            dirs: ["", "Dubline", "Dubline/media", "Dubline/recordings"].map(str::to_owned).into(),
            aside: Default::default(),
        };
        manifest.write(&target)?;
        let removal = remove_files(&target, &[storage.clone()]);
        assert_eq!(removal, Removal { in_use: vec![], kept: vec![storage.clone()] });
        assert!(!target.join(APP_EXE).exists());
        assert_eq!(fs::read(storage.join("media").join("clip.mp4"))?, b"video");
        assert!(storage.join("recordings").is_dir(), "Even an empty project folder stays");
        Ok(())
    }

    #[test]
    fn a_portable_exe_next_to_another_uninstaller_does_not_own_the_folder() -> Result<()> {
        let root = tempfile::tempdir()?;
        let dir = root.path().join("Tools");
        fs::create_dir(&dir)?;
        let app = dir.join(APP_EXE);
        fs::write(&app, b"portable")?;
        let foreign = [UNINSTALLER, "README.md", "LICENSE", "dubline.exe.old", "cloudflared.exe.old"];
        for name in foreign {
            fs::write(dir.join(name), b"mine")?;
        }
        assert!(!is_installed(&app));
        assert_eq!(target(&dir), Target::Occupied);
        clean_old_files(&app);
        // A manifest for a different application doesn't change that.
        let other = br#"{"files":["uninstall.exe","other.exe"],"dirs":[]}"#;
        fs::write(dir.join(MANIFEST), other)?;
        assert!(!is_installed(&app));
        assert_eq!(target(&dir), Target::Occupied);
        clean_old_files(&app);
        for name in foreign {
            assert_eq!(fs::read(dir.join(name))?, b"mine");
        }
        // After a confirmed install even colliding files must be recoverable.
        let payload = setup(root.path(), b"MZ", &[(APP_EXE, b"app"), ("README.md", b"readme"), ("LICENSE", b"license")])?;
        extract(&payload, &dir, &|_| {})?;
        assert!(is_installed(&app));
        assert_eq!(target(&dir), Target::Installation);
        clean_old_files(&app);
        remove_files(&dir, &[]);
        for name in ["uninstall.exe.bak", "README.md.bak", "LICENSE.bak", "dubline.exe.old", "cloudflared.exe.old"] {
            assert_eq!(fs::read(dir.join(name))?, b"mine");
        }
        assert_eq!(fs::read(dir.join("install-manifest.json.bak"))?, other);
        assert_eq!(fs::read(dir.join("dubline.exe.bak"))?, b"portable");
        Ok(())
    }

    #[test]
    fn install_size_does_not_follow_directory_links() -> Result<()> {
        let root = tempfile::tempdir()?;
        let app = root.path().join("App");
        let other = root.path().join("Other");
        fs::create_dir_all(app.join("files"))?;
        fs::create_dir(&other)?;
        fs::write(app.join("files/app.bin"), [0u8; 2048])?;
        fs::write(other.join("video.bin"), [0u8; 4096])?;
        assert_eq!(size_kb(&app), 2);
        #[cfg(windows)]
        if std::os::windows::fs::symlink_dir(&other, app.join("link")).is_err() {
            // Creating a symlink may require developer mode on Windows.
            return Ok(());
        }
        #[cfg(unix)]
        std::os::unix::fs::symlink(&other, app.join("link"))?;
        assert_eq!(size_kb(&app), 2);
        Ok(())
    }

    #[test]
    fn a_folder_with_another_programs_uninstaller_is_occupied() -> Result<()> {
        let dir = tempfile::tempdir()?;
        for name in [UNINSTALLER, "data.txt"] {
            fs::write(dir.path().join(name), b"SomeApp")?;
        }
        assert_eq!(target(dir.path()), Target::Occupied);
        Ok(())
    }

    #[test]
    fn install_targets_are_told_apart_by_the_files_of_dubline() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let folder = |name: &str, file: Option<&str>| -> Result<PathBuf> {
            let path = dir.path().join(name);
            fs::create_dir_all(&path)?;
            if let Some(file) = file {
                fs::write(path.join(file), b"x")?;
            }
            Ok(path)
        };
        assert_eq!(target(&dir.path().join("missing")), Target::Empty);
        assert_eq!(target(&folder("empty", None)?), Target::Empty);
        assert_eq!(target(&folder("app", Some(APP_EXE))?), Target::Installation);
        // What an interrupted removal leaves can still be removed or repaired.
        assert_eq!(target(&folder("rest", Some(MANIFEST))?), Target::Installation);
        assert_eq!(target(&folder("other", Some("setup.exe"))?), Target::Occupied);
        // A folder that only carries the name of the program is not one.
        let named = folder("named", None)?;
        fs::create_dir(named.join(APP_EXE))?;
        assert_eq!(target(&named), Target::Occupied);
        assert!(ensure_installation(&named).is_err() && ensure_installation(&dir.path().join("other")).is_err());
        Ok(())
    }

    #[test]
    fn choosing_projects_with_damaged_settings_keeps_what_the_backup_holds() -> Result<()> {
        let root = tempfile::tempdir()?;
        let data = root.path().join("data");
        let current = root.path().join("Current").join("Dubline");
        fs::create_dir_all(&data)?;
        fs::write(data.join("settings.json"), b"{\"name\":\"Mi")?;
        fs::write(data.join("settings.json.bak"), serde_json::to_vec(&serde_json::json!({ "name": "Mira", "workspace": current }))?)?;
        let found = projects_dir(&data);
        set_projects(&data, &root.path().join("Projects"))?;
        let settings: serde_json::Value = serde_json::from_slice(&fs::read(data.join("settings.json"))?)?;
        assert_eq!((found, settings["name"].as_str()), (current, Some("Mira")));
        Ok(())
    }

    #[test]
    fn damaged_settings_never_stop_the_choice_of_a_project_folder_or_replace_the_backup() -> Result<()> {
        let root = tempfile::tempdir()?;
        let data = root.path().join("data");
        fs::create_dir_all(&data)?;
        for damaged in [&b"{\"name\":\"Mi"[..], b""] {
            fs::write(data.join("settings.json"), damaged)?;
            assert_eq!(projects_dir(&data), data.join("workspace"));
            let chosen = root.path().join(format!("Projects {}", damaged.len()));
            fs::write(data.join("settings.json.bak"), br#"{"name":"Mira"}"#)?;
            set_projects(&data, &chosen)?;
            assert_eq!(projects_dir(&data), chosen.join("Dubline"));
            assert_eq!(fs::read(data.join("settings.json.bak"))?, br#"{"name":"Mira"}"#, "Unreadable bytes became the backup");
        }
        // An empty choice in the settings stands for the default folder.
        fs::write(data.join("settings.json"), br#"{"workspace":""}"#)?;
        assert_eq!(projects_dir(&data), data.join("workspace"));
        Ok(())
    }

    #[test]
    fn a_relative_project_folder_is_saved_as_a_full_path() -> Result<()> {
        const CHILD: &str = "DUBLINE_TEST_RELATIVE_PROJECTS";
        // The current folder belongs to the whole process, so another process has its own.
        if let Some(data) = std::env::var_os(CHILD) {
            let data = PathBuf::from(data);
            let refused = set_projects(&data, Path::new("Projects")).is_err();
            assert!(refused || projects_dir(&data).is_absolute(), "Saved as {}", projects_dir(&data).display());
            return Ok(());
        }
        let dir = tempfile::tempdir()?;
        let output = quiet(&mut std::process::Command::new(std::env::current_exe()?))
            .args(["--exact", "install::tests::a_relative_project_folder_is_saved_as_a_full_path", "--include-ignored", "--nocapture"])
            .env(CHILD, dir.path().join("data"))
            .current_dir(dir.path())
            .output()?;
        assert!(output.status.success(), "{}{}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
        Ok(())
    }

    #[test]
    fn the_appended_payload_reads_as_a_file_of_its_own() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("setup.exe");
        fs::write(&path, b"stub|payload|footer")?;
        let mut section = Section { file: File::open(&path)?, start: 5, length: 7, position: 0 };
        let mut text = String::new();
        section.read_to_string(&mut text)?;
        assert_eq!(text, "payload", "Neither the program before it nor the footer");
        assert_eq!(section.read(&mut [0; 4])?, 0);
        let mut at = |to: SeekFrom| -> Result<(u64, String)> {
            let position = section.seek(to)?;
            let mut rest = String::new();
            section.read_to_string(&mut rest)?;
            Ok((position, rest))
        };
        assert_eq!(at(SeekFrom::Start(3))?, (3, "load".into()));
        assert_eq!(at(SeekFrom::End(-2))?, (5, "ad".into()));
        assert_eq!(at(SeekFrom::Current(-7))?, (0, "payload".into()), "Relative to the end just reached");
        // Past the end nothing is read; before the start is an error that moves nothing.
        assert_eq!(at(SeekFrom::End(5))?, (12, String::new()));
        assert!(at(SeekFrom::Current(-13)).is_err() && at(SeekFrom::End(-8)).is_err());
        assert_eq!(at(SeekFrom::Current(-12))?, (0, "payload".into()));
        Ok(())
    }
}
