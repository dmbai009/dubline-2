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
const UNINSTALL_KEY: &str = r"HKCU\Software\Microsoft\Windows\CurrentVersion\Uninstall\Dubline2";
const NAME: &str = "Dubline 2";

#[derive(Clone, Debug, PartialEq)]
pub struct Options {
    pub dir: PathBuf,
    pub desktop: bool,
    pub start_menu: bool,
    pub associate: bool,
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

/// Replaces a file that may be in use: a running executable can be renamed, not overwritten.
fn put(path: &Path, reader: &mut impl Read) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    if path.exists() && fs::remove_file(path).is_err() {
        let aside = path.with_extension(format!("{}.old", path.extension().and_then(|ext| ext.to_str()).unwrap_or("bin")));
        let _ = fs::remove_file(&aside);
        fs::rename(path, &aside).with_context(|| format!("{} is in use", path.display()))?;
    }
    let mut file = File::create(path)?;
    std::io::copy(reader, &mut file)?;
    Ok(())
}

/// Installs the payload of `setup` into `options.dir`; `progress` receives 0…1.
pub fn install(setup: &Path, options: &Options, progress: &dyn Fn(f32)) -> Result<()> {
    extract(setup, &options.dir, progress)?;
    register(options)?;
    shortcuts(options)?;
    if options.associate {
        crate::desktop::register_association(&options.dir.join(APP_EXE))?;
    }
    progress(1.0);
    Ok(())
}

/// The files of an installation: the payload of `setup` and the uninstaller.
fn extract(setup: &Path, dir: &Path, progress: &dyn Fn(f32)) -> Result<()> {
    let (start, length) = payload(setup)?;
    let section = Section { file: File::open(setup)?, start, length, position: 0 };
    let mut archive = zip::ZipArchive::new(section)?;
    fs::create_dir_all(dir)?;
    let count = archive.len().max(1);
    for index in 0..archive.len() {
        let mut entry = archive.by_index(index)?;
        let Some(relative) = entry.enclosed_name() else { bail!("The setup payload has an unsafe path") };
        let target = dir.join(relative);
        if entry.is_dir() {
            fs::create_dir_all(&target)?;
        } else {
            put(&target, &mut entry)?;
        }
        progress((index + 1) as f32 / count as f32 * 0.9);
    }
    ensure!(dir.join(APP_EXE).is_file(), "The setup payload has no {APP_EXE}");
    // The uninstaller is the setup program without its payload.
    let mut stub = File::open(setup)?.take(start);
    put(&dir.join(UNINSTALLER), &mut stub)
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

/// Removes the installation in `dir`; files still in use are reported.
pub fn uninstall(dir: &Path) -> Result<Vec<PathBuf>> {
    ensure_installation(dir)?;
    let (desktop, programs) = shortcut_paths();
    for link in [desktop, programs].into_iter().flatten() {
        let _ = fs::remove_file(link);
    }
    let _ = crate::desktop::unregister_association(&dir.join(APP_EXE));
    if installed_dir().is_some_and(|installed| same(&installed, dir)) {
        let _ = reg(&["delete", UNINSTALL_KEY, "/f"]);
    }
    let mut left = Vec::new();
    remove_tree(dir, &mut left);
    Ok(left)
}

/// Refuses to remove a folder that holds no Dubline 2 installation.
fn ensure_installation(dir: &Path) -> Result<()> {
    ensure!(dir.join(APP_EXE).is_file() || dir.join(UNINSTALLER).is_file(), "{} is not a Dubline 2 installation", dir.display());
    Ok(())
}

fn same(a: &Path, b: &Path) -> bool {
    match (fs::canonicalize(a), fs::canonicalize(b)) {
        (Ok(a), Ok(b)) => a == b,
        _ => a == b,
    }
}

fn remove_tree(dir: &Path, left: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else { return };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            remove_tree(&path, left);
        } else if fs::remove_file(&path).is_err() {
            left.push(path);
        }
    }
    let _ = fs::remove_dir(dir);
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
        let options = Options { dir: target.clone(), desktop: false, start_menu: false, associate: false };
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
        let mut left = Vec::new();
        remove_tree(&target, &mut left);
        helper.kill()?;
        helper.wait()?;
        assert_eq!(left, [target.join("cloudflared.exe")]);
        assert!(!target.join(APP_EXE).exists() && !target.join(UNINSTALLER).exists());
        assert_eq!(fs::read(projects.join("scene.dubline"))?, b"project");
        Ok(())
    }
}
