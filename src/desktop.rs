//! Desktop integration: a single running instance, the `.dubline` file association
//! and release checks.
use anyhow::{Context, Result, ensure};
use crossbeam_channel::{Receiver, Sender, unbounded};
use std::io::{BufRead, BufReader, Write};
use std::net::{Ipv4Addr, TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::OnceLock;
use std::time::Duration;

const MAGIC: &str = "DUBLINE2-OPEN";
const PORT: u16 = 27_849;

static INCOMING: OnceLock<Receiver<Option<PathBuf>>> = OnceLock::new();

/// Whether Dubline 2 is running for this user.
pub fn running() -> bool {
    TcpStream::connect_timeout(&(Ipv4Addr::LOCALHOST, PORT).into(), Duration::from_millis(300)).is_ok()
}

/// Hands `open` to an already running Dubline 2. Returns `true` when another
/// instance accepted it, so this process should exit.
pub fn forward_to_running(open: Option<&std::path::Path>) -> bool {
    let Ok(mut stream) = TcpStream::connect_timeout(&(Ipv4Addr::LOCALHOST, PORT).into(), Duration::from_millis(300)) else {
        return false;
    };
    let _ = stream.set_write_timeout(Some(Duration::from_secs(2)));
    let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
    let path = open.map(|path| path.to_string_lossy().into_owned()).unwrap_or_default();
    if writeln!(stream, "{MAGIC}\n{path}").is_err() {
        return false;
    }
    let mut answer = String::new();
    BufReader::new(stream).read_line(&mut answer).is_ok() && answer.trim() == "OK"
}

/// Listens for later launches. `wake` repaints the window when a request arrives.
pub fn listen(wake: impl Fn() + Send + 'static) {
    let Ok(listener) = TcpListener::bind((Ipv4Addr::LOCALHOST, PORT)) else {
        return;
    };
    let (tx, rx): (Sender<Option<PathBuf>>, _) = unbounded();
    if INCOMING.set(rx).is_err() {
        return;
    }
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
            let mut reader = BufReader::new(&stream);
            let mut magic = String::new();
            let mut path = String::new();
            if reader.read_line(&mut magic).is_err() || magic.trim() != MAGIC || reader.read_line(&mut path).is_err() {
                continue;
            }
            let path = path.trim();
            let _ = tx.send((!path.is_empty()).then(|| PathBuf::from(path)));
            let _ = (&stream).write_all(b"OK\n");
            wake();
        }
    });
}

/// A launch request from another instance: `Some(None)` only focuses the window.
pub fn incoming() -> Option<Option<PathBuf>> {
    INCOMING.get()?.try_recv().ok()
}

/// Whether `.dubline` projects open with this executable.
#[cfg(windows)]
pub fn association_registered() -> bool {
    let Ok(exe) = std::env::current_exe() else { return false };
    let output = reg(&["query", r"HKCU\Software\Classes\Dubline2.Project\shell\open\command", "/ve"]);
    output.is_ok_and(|output| String::from_utf8_lossy(&output.stdout).contains(&*exe.to_string_lossy()))
}

/// Registers or removes the per-user `.dubline` association for this executable.
#[cfg(windows)]
pub fn set_association(enabled: bool) -> Result<()> {
    let exe = std::env::current_exe()?;
    if enabled { register_association(&exe) } else { unregister_association(&exe) }
}

#[cfg(windows)]
fn reg(args: &[&str]) -> Result<std::process::Output> {
    use std::os::windows::process::CommandExt;
    Ok(std::process::Command::new("reg").args(args).creation_flags(0x0800_0000).output()?)
}

/// Opens `.dubline` projects with `exe`: the program is listed under Open with, and
/// becomes the default only when no other program is (as the original setup does).
#[cfg(windows)]
pub fn register_association(exe: &std::path::Path) -> Result<()> {
    let run = |args: &[&str]| -> Result<()> {
        ensure!(reg(args)?.status.success(), "Could not update the file association");
        Ok(())
    };
    let exe = exe.to_string_lossy().into_owned();
    run(&["add", r"HKCU\Software\Classes\Dubline2.Project", "/ve", "/d", "Dubline project", "/f"])?;
    run(&["add", r"HKCU\Software\Classes\Dubline2.Project", "/v", "DublineOwner", "/d", &exe, "/f"])?;
    run(&["add", r"HKCU\Software\Classes\Dubline2.Project\DefaultIcon", "/ve", "/d", &format!("\"{exe}\",0"), "/f"])?;
    run(&["add", r"HKCU\Software\Classes\Dubline2.Project\shell\open\command", "/ve", "/d", &format!("\"{exe}\" \"%1\""), "/f"])?;
    run(&["add", r"HKCU\Software\Classes\.dubline\OpenWithProgids", "/v", "Dubline2.Project", "/d", "", "/f"])?;
    let current = reg(&["query", r"HKCU\Software\Classes\.dubline", "/ve"])?;
    let current = String::from_utf8_lossy(&current.stdout).into_owned();
    let owned = current.lines().any(|line| line.contains("REG_SZ") && line.split("REG_SZ").nth(1).is_some_and(|value| {
        let value = value.trim();
        !value.is_empty() && value != "Dubline2.Project"
    }));
    if !owned {
        run(&["add", r"HKCU\Software\Classes\.dubline", "/ve", "/d", "Dubline2.Project", "/f"])?;
    }
    notify_associations();
    Ok(())
}

/// Removes the association when it belongs to `exe`.
#[cfg(windows)]
pub fn unregister_association(exe: &std::path::Path) -> Result<()> {
    let owner = reg(&["query", r"HKCU\Software\Classes\Dubline2.Project", "/v", "DublineOwner"])?;
    let owner = String::from_utf8_lossy(&owner.stdout).into_owned();
    let exe = exe.to_string_lossy().into_owned();
    let legacy = !owner.contains("DublineOwner");
    if !legacy && !owner.to_lowercase().contains(&exe.to_lowercase()) {
        return Ok(());
    }
    let _ = reg(&["delete", r"HKCU\Software\Classes\Dubline2.Project", "/f"]);
    let _ = reg(&["delete", r"HKCU\Software\Classes\.dubline\OpenWithProgids", "/v", "Dubline2.Project", "/f"]);
    let current = reg(&["query", r"HKCU\Software\Classes\.dubline", "/ve"])?;
    if String::from_utf8_lossy(&current.stdout).contains("Dubline2.Project") {
        let _ = reg(&["delete", r"HKCU\Software\Classes\.dubline", "/ve", "/f"]);
    }
    notify_associations();
    Ok(())
}

#[cfg(windows)]
fn notify_associations() {
    use windows::Win32::UI::Shell::{SHCNE_ASSOCCHANGED, SHCNF_IDLIST, SHChangeNotify};
    unsafe { SHChangeNotify(SHCNE_ASSOCCHANGED, SHCNF_IDLIST, None, None) };
}

#[cfg(not(windows))]
pub fn register_association(_: &std::path::Path) -> Result<()> {
    Ok(())
}

#[cfg(not(windows))]
pub fn unregister_association(_: &std::path::Path) -> Result<()> {
    Ok(())
}

#[cfg(not(windows))]
pub fn association_registered() -> bool {
    false
}

#[cfg(not(windows))]
pub fn set_association(_: bool) -> Result<()> {
    anyhow::bail!("File associations require Windows")
}

/// The newest published release of Dubline 2, when it is newer than this build.
pub fn newer_release() -> Result<Option<Release>> {
    let current = env!("CARGO_PKG_VERSION");
    // Dev builds follow dev prereleases; `releases/latest` lists stable ones only.
    if current.contains('-') {
        let body = https_get("api.github.com", "/repos/dmbai009/dubline-2/releases?per_page=20")?;
        return newest_release(&serde_json::from_slice(&body)?, current);
    }
    let body = https_get("api.github.com", "/repos/dmbai009/dubline-2/releases/latest")?;
    parse_release(&serde_json::from_slice(&body)?, current)
}

/// The newest published release in a release list that is newer than `current`.
fn newest_release(list: &serde_json::Value, current: &str) -> Result<Option<Release>> {
    let mut best: Option<Release> = None;
    for release in list.as_array().into_iter().flatten().filter(|release| release["draft"].as_bool() != Some(true)) {
        if let Some(candidate) = parse_release(release, current)?
            && best.as_ref().is_none_or(|best| newer(&candidate.version, &best.version))
        {
            best = Some(candidate);
        }
    }
    Ok(best)
}

/// A GitHub release, when it is newer than `current`.
fn parse_release(release: &serde_json::Value, current: &str) -> Result<Option<Release>> {
    let tag = release["tag_name"].as_str().context("Release has no tag")?;
    // Stable builds stay on stable releases, even when a beta is published as the latest one.
    let prerelease = release["prerelease"].as_bool() == Some(true) || tag.contains('-');
    if release["draft"].as_bool() == Some(true) || (prerelease && !current.contains('-')) || !newer(tag, current) {
        return Ok(None);
    }
    // The setup of the release, with the SHA-256 digest GitHub publishes for assets. Its name
    // becomes a file name in the temporary folder, so it may not hold a path.
    let setup = release["assets"].as_array().into_iter().flatten().find_map(|asset| {
        let name = asset["name"].as_str()?;
        let plain = !name.contains("..") && name.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'));
        (plain && name.starts_with("Dubline-2-") && name.ends_with("-Setup.exe")).then(|| ReleaseAsset {
            name: name.to_owned(),
            url: asset["browser_download_url"].as_str().unwrap_or_default().to_owned(),
            size: asset["size"].as_u64().unwrap_or(0),
            sha256: asset["digest"].as_str().and_then(|digest| digest.strip_prefix("sha256:")).map(str::to_owned),
        })
    });
    Ok(Some(Release { version: tag.trim_start_matches('v').to_owned(), setup: setup.filter(|asset| asset.url.starts_with("https://")) }))
}

/// A newer Dubline 2 release.
#[derive(Clone, Debug, PartialEq)]
pub struct Release {
    pub version: String,
    pub setup: Option<ReleaseAsset>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ReleaseAsset {
    pub name: String,
    pub url: String,
    pub size: u64,
    pub sha256: Option<String>,
}

/// Downloads and checks a release setup, returning where it was saved.
pub fn download_setup(asset: &ReleaseAsset, progress: &dyn Fn(f32)) -> Result<PathBuf> {
    use sha2::Digest;
    let bytes = download(&asset.url, 512 << 20, &|done, total| {
        let total = if total > 0 { total } else { asset.size.max(1) };
        progress(done as f32 / total as f32);
    })?;
    ensure!(asset.size == 0 || bytes.len() as u64 == asset.size, "The update download is incomplete");
    if let Some(expected) = &asset.sha256 {
        ensure!(hex::encode(sha2::Sha256::digest(&bytes)) == expected.to_lowercase(), "The update does not match its published checksum");
    }
    let dir = std::env::temp_dir().join("Dubline 2 update");
    std::fs::create_dir_all(&dir)?;
    let path = dir.join(&asset.name);
    std::fs::write(&path, bytes)?;
    Ok(path)
}

/// Compares `major.minor.patch[-pre.n]` versions.
pub fn newer(candidate: &str, current: &str) -> bool {
    fn parts(version: &str) -> (Vec<u64>, Option<Vec<u64>>) {
        // Build metadata (`+build.2`) does not order versions.
        let version = version.trim().trim_start_matches('v').split('+').next().unwrap_or_default();
        let (core, pre) = version.split_once('-').map_or((version, None), |(core, pre)| (core, Some(pre)));
        let numbers = |text: &str| text.split('.').filter_map(|part| part.trim_matches(|c: char| !c.is_ascii_digit()).parse().ok()).collect::<Vec<u64>>();
        (numbers(core), pre.map(numbers))
    }
    let (a, a_pre) = parts(candidate);
    let (b, b_pre) = parts(current);
    match a.cmp(&b) {
        std::cmp::Ordering::Greater => true,
        std::cmp::Ordering::Less => false,
        std::cmp::Ordering::Equal => match (a_pre, b_pre) {
            (None, Some(_)) => true,
            (Some(a), Some(b)) => a > b,
            _ => false,
        },
    }
}

fn https_get(host: &str, path: &str) -> Result<Vec<u8>> {
    https(host, path, "application/vnd.github+json", 4 * 1024 * 1024, &|_, _| {})
}

/// Downloads an `https://` URL (redirects included) up to `limit` bytes,
/// reporting received and expected bytes.
pub fn download(url: &str, limit: usize, progress: &dyn Fn(u64, u64)) -> Result<Vec<u8>> {
    let rest = url.strip_prefix("https://").context("Only HTTPS downloads are supported")?;
    let (host, path) = rest.split_once('/').map_or((rest, "/".to_owned()), |(host, path)| (host, format!("/{path}")));
    https(host, &path, "application/octet-stream", limit, progress)
}

#[cfg(windows)]
fn https(host: &str, path: &str, accept: &str, limit: usize, progress: &dyn Fn(u64, u64)) -> Result<Vec<u8>> {
    use std::{ffi::c_void, ptr};
    use windows::{
        Win32::Networking::WinHttp::*,
        core::{PCWSTR, w},
    };
    struct Http(*mut c_void);
    impl Drop for Http {
        fn drop(&mut self) {
            unsafe {
                let _ = WinHttpCloseHandle(self.0);
            }
        }
    }
    let open = |handle: *mut c_void| -> Result<Http> {
        ensure!(!handle.is_null(), windows::core::Error::from_thread());
        Ok(Http(handle))
    };
    let host: Vec<u16> = host.encode_utf16().chain([0]).collect();
    let resource: Vec<u16> = path.encode_utf16().chain([0]).collect();
    let null = PCWSTR::null();
    unsafe {
        let session = open(WinHttpOpen(w!("Dubline/2"), WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, null, null, 0))?;
        WinHttpSetTimeouts(session.0, 8_000, 8_000, 8_000, 15_000)?;
        let connection = open(WinHttpConnect(session.0, PCWSTR(host.as_ptr()), 443, 0))?;
        let request = open(WinHttpOpenRequest(connection.0, w!("GET"), PCWSTR(resource.as_ptr()), null, null, ptr::null(), WINHTTP_FLAG_SECURE))?;
        let headers: Vec<u16> = format!("Accept: {accept}\r\n").encode_utf16().collect();
        WinHttpSendRequest(request.0, Some(&headers), None, 0, 0, 0)?;
        WinHttpReceiveResponse(request.0, ptr::null_mut())?;
        let mut status = 0u32;
        let mut length = 4;
        WinHttpQueryHeaders(request.0, WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER, null, Some(ptr::from_mut(&mut status).cast()), &mut length, ptr::null_mut())?;
        ensure!(status == 200, "HTTP {status}");
        let mut expected = 0u32;
        let mut size = 4;
        let _ = WinHttpQueryHeaders(request.0, WINHTTP_QUERY_CONTENT_LENGTH | WINHTTP_QUERY_FLAG_NUMBER, null, Some(ptr::from_mut(&mut expected).cast()), &mut size, ptr::null_mut());
        let mut body = Vec::new();
        let mut buffer = vec![0u8; 64 * 1024];
        loop {
            let mut count = 0;
            WinHttpReadData(request.0, buffer.as_mut_ptr().cast(), buffer.len() as u32, &mut count)?;
            if count == 0 {
                break;
            }
            body.extend_from_slice(&buffer[..count as usize]);
            ensure!(body.len() < limit, "Response is too large");
            progress(body.len() as u64, u64::from(expected));
        }
        Ok(body)
    }
}

#[cfg(not(windows))]
fn https(_: &str, _: &str, _: &str, _: usize, _: &dyn Fn(u64, u64)) -> Result<Vec<u8>> {
    anyhow::bail!("Downloads require Windows")
}

/// Whether a connection helper is installed and running (`detectNetworkTools`).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Tool {
    pub installed: bool,
    pub running: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct NetworkTools {
    pub porthole: Tool,
    pub radmin: Tool,
    pub hamachi: Tool,
}

/// The Steam app id of Porthole.
const PORTHOLE_APP: &str = "4963920";

#[cfg(windows)]
fn quiet(command: &mut std::process::Command) -> &mut std::process::Command {
    use std::os::windows::process::CommandExt;
    command.creation_flags(0x0800_0000)
}

#[cfg(windows)]
fn program_files(parts: &[&[&str]]) -> Option<std::path::PathBuf> {
    ["ProgramFiles", "ProgramFiles(x86)"]
        .into_iter()
        .filter_map(std::env::var_os)
        .flat_map(|root| parts.iter().map(move |part| part.iter().fold(std::path::PathBuf::from(&root), |path, item| path.join(item))))
        .find(|path| path.is_file())
}

#[cfg(windows)]
fn steam_roots() -> Vec<std::path::PathBuf> {
    let mut roots: Vec<std::path::PathBuf> = Vec::new();
    for key in [r"HKCU\Software\Valve\Steam", r"HKLM\SOFTWARE\WOW6432Node\Valve\Steam"] {
        let Ok(output) = quiet(&mut std::process::Command::new("reg")).args(["query", key]).output() else { continue };
        for line in String::from_utf8_lossy(&output.stdout).lines() {
            let mut fields = line.split_whitespace();
            if let (Some(name), Some(_)) = (fields.next(), fields.next())
                && (name.eq_ignore_ascii_case("SteamPath") || name.eq_ignore_ascii_case("InstallPath"))
            {
                let value = line.split("REG_SZ").nth(1).unwrap_or_default().trim().replace('/', "\\");
                roots.push(value.into());
            }
        }
    }
    for root in roots.clone() {
        let Ok(text) = std::fs::read_to_string(root.join("steamapps").join("libraryfolders.vdf")) else { continue };
        for line in text.lines() {
            let line = line.trim();
            if let Some(rest) = line.strip_prefix("\"path\"") {
                let path = rest.trim().trim_matches('"').replace("\\\\", "\\");
                roots.push(path.into());
            }
        }
    }
    roots
}

/// Finds Porthole, Radmin VPN and Hamachi: installed programs, running processes and VPN addresses.
pub fn network_tools(radmin_ip: bool, hamachi_ip: bool) -> NetworkTools {
    #[cfg(windows)]
    {
        let processes = quiet(&mut std::process::Command::new("tasklist"))
            .args(["/fo", "csv", "/nh"])
            .output()
            .map(|output| String::from_utf8_lossy(&output.stdout).to_lowercase())
            .unwrap_or_default();
        let porthole_installed = steam_roots()
            .iter()
            .any(|root| root.join("steamapps").join(format!("appmanifest_{PORTHOLE_APP}.acf")).is_file());
        let radmin_running = radmin_ip || processes.contains("rvrvpn");
        let hamachi_running = hamachi_ip || processes.contains("hamachi-2");
        NetworkTools {
            porthole: Tool { installed: porthole_installed || processes.contains("porthole"), running: processes.contains("porthole") },
            radmin: Tool {
                installed: radmin_running || program_files(&[&["Radmin VPN", "RvRvpnGui.exe"], &["Famatech", "Radmin VPN", "RvRvpnGui.exe"]]).is_some(),
                running: radmin_running,
            },
            hamachi: Tool {
                installed: hamachi_running
                    || program_files(&[&["LogMeIn Hamachi", "hamachi-2-ui.exe"], &["LogMeIn Hamachi", "x64", "hamachi-2.exe"]]).is_some(),
                running: hamachi_running,
            },
        }
    }
    #[cfg(not(windows))]
    {
        let _ = (radmin_ip, hamachi_ip);
        NetworkTools::default()
    }
}

/// Opens a connection helper, or its download page when it is not installed.
pub fn open_tool(tool: &str) {
    #[cfg(windows)]
    {
        let executable = match tool {
            "radmin" => program_files(&[&["Radmin VPN", "RvRvpnGui.exe"], &["Famatech", "Radmin VPN", "RvRvpnGui.exe"]]),
            "hamachi" => program_files(&[&["LogMeIn Hamachi", "hamachi-2-ui.exe"]]),
            _ => None,
        };
        if let Some(path) = executable
            && std::process::Command::new(path).spawn().is_ok()
        {
            return;
        }
        let target = match tool {
            "porthole" => format!("steam://run/{PORTHOLE_APP}"),
            "cloudflared" => "https://github.com/cloudflare/cloudflared/releases/latest".into(),
            "radmin" => "https://www.radmin-vpn.com/".into(),
            _ => "https://vpn.net/".into(),
        };
        let _ = quiet(&mut std::process::Command::new("rundll32")).args(["url.dll,FileProtocolHandler", &target]).spawn();
    }
    #[cfg(not(windows))]
    {
        let _ = tool;
    }
}

/// Shows a file selected in Windows Explorer (`background.reveal`).
pub fn reveal(path: &std::path::Path) {
    #[cfg(windows)]
    {
        let _ = std::process::Command::new("explorer").arg(format!("/select,{}", path.display())).spawn();
    }
    #[cfg(not(windows))]
    {
        let _ = path;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions_compare_like_releases() {
        assert!(newer("v2.0.0", "2.0.0-dev.2"));
        assert!(newer("2.0.0-dev.3", "2.0.0-dev.2"));
        assert!(newer("2.1.0", "2.0.9"));
        assert!(!newer("2.0.0-dev.2", "2.0.0-dev.2"));
        assert!(!newer("1.9.0", "2.0.0-dev.2"));
    }

    #[test]
    fn releases_offer_their_setup_and_checksum() -> Result<()> {
        let json = serde_json::json!({
            "tag_name": "v2.1.0",
            "assets": [
                { "name": "Dubline-2-2.1.0-Windows-x64.zip", "browser_download_url": "https://github.com/x/a.zip", "size": 10 },
                { "name": "Dubline-2-2.1.0-Setup.exe", "browser_download_url": "https://github.com/x/s.exe", "size": 42, "digest": "sha256:abc" }
            ]
        });
        let release = parse_release(&json, "2.0.0-dev.2")?.context("newer")?;
        assert_eq!(release.version, "2.1.0");
        let setup = release.setup.context("setup")?;
        assert_eq!((setup.size, setup.sha256.as_deref()), (42, Some("abc")));
        assert!(parse_release(&json, "2.1.0")?.is_none());
        let list = serde_json::json!([
            { "tag_name": "v2.0.0-dev.3", "prerelease": true, "assets": [] },
            { "tag_name": "v2.0.0-dev.5", "draft": true, "assets": [] },
            { "tag_name": "v2.0.0-dev.4", "prerelease": true, "assets": [] }
        ]);
        assert_eq!(newest_release(&list, "2.0.0-dev.2")?.map(|release| release.version).as_deref(), Some("2.0.0-dev.4"));
        Ok(())
    }
}
