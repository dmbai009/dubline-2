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
    TcpStream::connect_timeout(&(Ipv4Addr::LOCALHOST, instance_port()).into(), Duration::from_millis(300)).is_ok()
}

/// The port of the running instance. A copy started with its own data folder
/// (`DUBLINE_DATA_DIR`) is an instance of its own: launches with the same folder reach
/// it, and it never takes launches meant for the everyday copy.
fn instance_port() -> u16 {
    port_for(std::env::var_os("DUBLINE_DATA_DIR").as_deref())
}

fn port_for(data: Option<&std::ffi::OsStr>) -> u16 {
    let Some(data) = data.filter(|data| !data.is_empty()) else { return PORT };
    // FNV-1a of the folder as Windows compares it, spread over 41000–48999 (clear of the
    // room ports right above `PORT`).
    let text = data.to_string_lossy().replace('/', "\\").trim_end_matches('\\').to_lowercase();
    let hash = text.bytes().fold(0xcbf2_9ce4_8422_2325u64, |hash, byte| (hash ^ u64::from(byte)).wrapping_mul(0x100_0000_01b3));
    41_000 + (hash % 8_000) as u16
}

/// The project a launch opens (`projectPathsFromArgs`): the first argument naming an
/// existing, regular, non-empty `.dubline` file, relative ones resolved against `cwd`.
/// Flags, other files, folders, links and missing paths are passed over.
pub fn project_from_args(args: impl IntoIterator<Item = std::ffi::OsString>, cwd: &std::path::Path) -> Option<PathBuf> {
    args.into_iter().take(128).find_map(|raw| {
        let text = raw.to_string_lossy();
        if text.is_empty() || text.starts_with('-') || text.len() > 32_760 {
            return None;
        }
        let unquoted = text.strip_prefix('"').and_then(|rest| rest.strip_suffix('"'));
        let path = match unquoted {
            Some(inner) => PathBuf::from(inner),
            None => PathBuf::from(raw),
        };
        let path = cwd.join(path);
        project_file(&path).then_some(path)
    })
}

/// Whether `path` is an existing, regular, non-empty `.dubline` file.
fn project_file(path: &std::path::Path) -> bool {
    let dubline = path.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("dubline"));
    dubline && std::fs::symlink_metadata(path).is_ok_and(|meta| meta.is_file() && meta.len() > 0)
}

/// Hands `open` to an already running Dubline 2. Returns `true` when another
/// instance accepted it, so this process should exit.
pub fn forward_to_running(open: Option<&std::path::Path>) -> bool {
    forward(instance_port(), open)
}

fn forward(port: u16, open: Option<&std::path::Path>) -> bool {
    let Ok(mut stream) = TcpStream::connect_timeout(&(Ipv4Addr::LOCALHOST, port).into(), Duration::from_millis(300)) else {
        return false;
    };
    let _ = stream.set_write_timeout(Some(Duration::from_secs(2)));
    let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
    let path = open.map(|path| path.to_string_lossy().into_owned()).unwrap_or_default();
    // This launch came from the person, so the running window may come forward, also out
    // of the notification area.
    allow_foreground();
    if writeln!(stream, "{MAGIC}\n{path}").is_err() {
        return false;
    }
    let mut answer = String::new();
    BufReader::new(stream).read_line(&mut answer).is_ok() && answer.trim() == "OK"
}

/// Lets the running Dubline bring its window forward when this process hands it a launch.
fn allow_foreground() {
    #[cfg(windows)]
    unsafe {
        use windows::Win32::UI::WindowsAndMessaging::{ASFW_ANY, AllowSetForegroundWindow};
        let _ = AllowSetForegroundWindow(ASFW_ANY);
    }
}

/// Listens for later launches. `wake` repaints the window when a request arrives.
pub fn listen(wake: impl Fn() + Send + 'static) {
    let Ok(listener) = TcpListener::bind((Ipv4Addr::LOCALHOST, instance_port())) else {
        return;
    };
    let (tx, rx) = unbounded();
    if INCOMING.set(rx).is_err() {
        return;
    }
    serve(listener, tx, wake);
}

/// Answers launch requests on `listener` from a thread of its own.
fn serve(listener: TcpListener, tx: Sender<Option<PathBuf>>, wake: impl Fn() + Send + 'static) {
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
            let mut reader = BufReader::new(&stream);
            let mut magic = String::new();
            let mut path = String::new();
            if reader.read_line(&mut magic).is_err() || magic.trim() != MAGIC || reader.read_line(&mut path).is_err() {
                continue;
            }
            // Only a project file opens; anything else just brings the window forward.
            let path = PathBuf::from(path.trim());
            let _ = tx.send(project_file(&path).then_some(path));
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
    // GitHub's API answers 60 requests an hour for each address, shared by everyone behind
    // it (a dormitory, a mobile network, a VPN). When it refuses, the public feed of releases
    // and the checksum file published beside each setup stand in for it.
    api_release(current).or_else(|api| feed_release(current).map_err(|_| api))
}

fn api_release(current: &str) -> Result<Option<Release>> {
    // Dev builds follow dev prereleases; `releases/latest` lists stable ones only.
    if current.contains('-') {
        let body = https_get("api.github.com", "/repos/dmbai009/dubline-2/releases?per_page=20")?;
        return newest_release(&serde_json::from_slice(&body)?, current);
    }
    let body = https_get("api.github.com", "/repos/dmbai009/dubline-2/releases/latest")?;
    parse_release(&serde_json::from_slice(&body)?, current)
}

/// The newest release from the project's Atom feed of releases, with its setup when the
/// checksum file published beside it can be read (nothing is downloaded unchecked).
fn feed_release(current: &str) -> Result<Option<Release>> {
    let body = https("github.com", "/dmbai009/dubline-2/releases.atom", "application/atom+xml", 4 << 20, &|_, _| {}, &["github.com"])?;
    let Some(tag) = newest_feed_tag(&String::from_utf8_lossy(&body), current) else { return Ok(None) };
    let version = tag.trim_start_matches('v').to_owned();
    let name = format!("Dubline-2-{version}-Setup.exe");
    let url = format!("https://github.com{RELEASE_DOWNLOADS}{tag}/{name}");
    let sha256 = download(&format!("{url}.sha256"), 4096, &|_, _| {}).ok().and_then(|bytes| checksum_of(&bytes));
    let setup = sha256.map(|sha256| ReleaseAsset { name, url, size: 0, sha256: Some(sha256) });
    Ok(Some(Release { version, setup }))
}

/// The newest tag in a GitHub releases feed that is newer than `current`; stable builds
/// skip prereleases. Each entry names its tag at the end of its `<id>`.
fn newest_feed_tag(feed: &str, current: &str) -> Option<String> {
    let mut best: Option<&str> = None;
    for entry in feed.split("<entry>").skip(1) {
        let Some(id) = entry.split("<id>").nth(1).and_then(|rest| rest.split("</id>").next()) else { continue };
        let Some(tag) = id.rsplit('/').next() else { continue };
        let plain = !tag.is_empty() && tag.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-' | b'_'));
        if !plain || (tag.contains('-') && !current.contains('-')) || !newer(tag, current) {
            continue;
        }
        if best.is_none_or(|best| newer(tag, best)) {
            best = Some(tag);
        }
    }
    best.map(str::to_owned)
}

/// The SHA-256 digest a checksum file gives first (`<hex>  <name>`, as `sha256sum` writes).
fn checksum_of(bytes: &[u8]) -> Option<String> {
    let digest = std::str::from_utf8(bytes).ok()?.split_whitespace().next()?;
    (digest.len() == 64 && digest.bytes().all(|byte| byte.is_ascii_hexdigit())).then(|| digest.to_ascii_lowercase())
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
    // Only a file published with this project's own releases on GitHub is downloaded.
    let ours = |url: &str| {
        download_target(url, &DOWNLOAD_HOSTS)
            .is_ok_and(|(host, path)| host == "github.com" && path.starts_with(RELEASE_DOWNLOADS))
    };
    Ok(Some(Release { version: tag.trim_start_matches('v').to_owned(), setup: setup.filter(|asset| ours(&asset.url)) }))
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
    let bytes = download(&asset.url, 512 << 20, &|done, total| {
        let total = if total > 0 { total } else { asset.size.max(1) };
        progress(done as f32 / total as f32);
    })?;
    verify_setup(asset, &bytes)?;
    let dir = std::env::temp_dir().join("Dubline 2 update");
    std::fs::create_dir_all(&dir)?;
    let path = dir.join(&asset.name);
    std::fs::write(&path, bytes)?;
    Ok(path)
}

/// Checks a downloaded setup against the size and SHA-256 digest its release publishes.
fn verify_setup(asset: &ReleaseAsset, bytes: &[u8]) -> Result<()> {
    use sha2::Digest;
    ensure!(asset.size == 0 || bytes.len() as u64 == asset.size, "The update download is incomplete");
    if let Some(expected) = &asset.sha256 {
        ensure!(hex::encode(sha2::Sha256::digest(bytes)) == expected.to_lowercase(), "The update does not match its published checksum");
    }
    Ok(())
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
    https(host, path, "application/vnd.github+json", 4 * 1024 * 1024, &|_, _| {}, &["api.github.com"])
}

/// Whether Cloudflare's public DNS already knows `host`: `Some(false)` while the name does
/// not exist yet, `None` when the answer can't be had. It asks over HTTPS, so the computer's
/// own DNS cache never remembers the name as missing.
pub fn public_name_resolves(host: &str) -> Option<bool> {
    if !host.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '.') || host.is_empty() {
        return Some(false);
    }
    let path = format!("/dns-query?name={host}&type=A");
    let bytes = https("cloudflare-dns.com", &path, "application/dns-json", 64 * 1024, &|_, _| {}, &["cloudflare-dns.com"]).ok()?;
    dns_answer(&bytes)
}

/// Reads a DNS-over-HTTPS JSON answer: found, missing, or unreadable.
fn dns_answer(bytes: &[u8]) -> Option<bool> {
    let value: serde_json::Value = serde_json::from_slice(bytes).ok()?;
    match value["Status"].as_u64()? {
        0 => Some(value["Answer"].as_array().is_some_and(|answers| !answers.is_empty())),
        3 => Some(false),
        _ => None,
    }
}

/// Where releases of Dubline 2 publish their files.
const RELEASE_DOWNLOADS: &str = "/dmbai009/dubline-2/releases/download/";

/// Hosts downloads may come from: GitHub release downloads and the storage GitHub
/// redirects them to (`release-assets` today, `objects` before it).
const DOWNLOAD_HOSTS: [&str; 3] = ["github.com", "release-assets.githubusercontent.com", "objects.githubusercontent.com"];

/// The host and resource of an `https://` URL on one of `hosts`.
fn download_target(url: &str, hosts: &[&'static str]) -> Result<(&'static str, String)> {
    let rest = url.strip_prefix("https://").context("Only HTTPS downloads are supported")?;
    ensure!(
        !rest.bytes().any(|byte| byte.is_ascii_control() || byte.is_ascii_whitespace() || byte == b'\\'),
        "Invalid download address"
    );
    let rest = rest.split('#').next().unwrap_or_default();
    let split = rest.find(['/', '?']).unwrap_or(rest.len());
    let (authority, resource) = rest.split_at(split);
    // A user name or a port could make the address mean another server.
    let host = hosts
        .iter()
        .copied()
        .find(|host| host.eq_ignore_ascii_case(authority))
        .with_context(|| format!("Downloads from {authority} are not allowed"))?;
    let resource = if resource.starts_with('/') { resource.to_owned() } else { format!("/{resource}") };
    Ok((host, resource))
}

/// Where a redirect from `host` leads, when it stays on `hosts`.
fn redirect_target(host: &'static str, location: &str, hosts: &[&'static str]) -> Result<(&'static str, String)> {
    let location = location.trim_end_matches('\0').trim();
    if location.starts_with('/') && !location.starts_with("//") {
        return download_target(&format!("https://{host}{location}"), hosts);
    }
    download_target(location, hosts)
}

/// Downloads an `https://` URL from GitHub (redirects included, as long as they stay on
/// GitHub's download hosts) up to `limit` bytes, reporting received and expected bytes.
pub fn download(url: &str, limit: usize, progress: &dyn Fn(u64, u64)) -> Result<Vec<u8>> {
    let (host, path) = download_target(url, &DOWNLOAD_HOSTS)?;
    https(host, &path, "application/octet-stream", limit, progress, &DOWNLOAD_HOSTS)
}

/// A GET request over HTTPS that follows redirects only to `hosts`.
#[cfg(windows)]
fn https(host: &str, path: &str, accept: &str, limit: usize, progress: &dyn Fn(u64, u64), hosts: &[&'static str]) -> Result<Vec<u8>> {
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
    let null = PCWSTR::null();
    unsafe {
        let session = open(WinHttpOpen(w!("Dubline/2"), WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, null, null, 0))?;
        WinHttpSetTimeouts(session.0, 8_000, 8_000, 8_000, 15_000)?;
        let (mut host, mut path) = download_target(&format!("https://{host}{path}"), hosts)?;
        for redirect in 0..=5 {
            let wide_host: Vec<u16> = host.encode_utf16().chain([0]).collect();
            let resource: Vec<u16> = path.encode_utf16().chain([0]).collect();
            let connection = open(WinHttpConnect(session.0, PCWSTR(wide_host.as_ptr()), 443, 0))?;
            let request = open(WinHttpOpenRequest(connection.0, w!("GET"), PCWSTR(resource.as_ptr()), null, null, ptr::null(), WINHTTP_FLAG_SECURE))?;
            // Redirects are checked here before anything is fetched from where they lead.
            WinHttpSetOption(Some(request.0), WINHTTP_OPTION_REDIRECT_POLICY, Some(&WINHTTP_OPTION_REDIRECT_POLICY_NEVER.to_ne_bytes()))?;
            let headers: Vec<u16> = format!("Accept: {accept}\r\n").encode_utf16().collect();
            WinHttpSendRequest(request.0, Some(&headers), None, 0, 0, 0)?;
            WinHttpReceiveResponse(request.0, ptr::null_mut())?;
            let mut status = 0u32;
            let mut length = 4;
            WinHttpQueryHeaders(request.0, WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER, null, Some(ptr::from_mut(&mut status).cast()), &mut length, ptr::null_mut())?;
            if matches!(status, 301 | 302 | 303 | 307 | 308) {
                ensure!(redirect < 5, "Too many redirects");
                let mut location = vec![0u16; 8192];
                let mut length = (location.len() * 2) as u32;
                WinHttpQueryHeaders(request.0, WINHTTP_QUERY_LOCATION, null, Some(location.as_mut_ptr().cast()), &mut length, ptr::null_mut())?;
                let location = String::from_utf16(&location[..(length as usize / 2).min(location.len())])?;
                (host, path) = redirect_target(host, &location, hosts)?;
                continue;
            }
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
            return Ok(body);
        }
        anyhow::bail!("Too many redirects")
    }
}

#[cfg(not(windows))]
fn https(_: &str, _: &str, _: &str, _: usize, _: &dyn Fn(u64, u64), _: &[&'static str]) -> Result<Vec<u8>> {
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
    fn a_separate_data_folder_is_a_separate_instance() {
        use std::ffi::OsStr;
        assert_eq!(port_for(None), PORT);
        assert_eq!(port_for(Some(OsStr::new(""))), PORT);
        let test = port_for(Some(OsStr::new(r"D:\Temp\Dubline Test")));
        assert_ne!(test, PORT);
        assert!((41_000..49_000).contains(&test));
        // The same folder written another way is the same instance.
        assert_eq!(port_for(Some(OsStr::new("d:/temp/dubline test/"))), test);
        assert_ne!(port_for(Some(OsStr::new(r"D:\Temp\Other"))), test);
    }

    #[test]
    fn versions_compare_like_releases() {
        assert!(newer("v2.0.0", "2.0.0-dev.2"));
        assert!(newer("2.0.0-dev.3", "2.0.0-dev.2"));
        assert!(newer("v2.0.0-dev.10", "2.0.0-dev.9"));
        assert!(!newer("v2.0.0-dev.9", "2.0.0-dev.10"));
        assert!(newer("2.1.0", "2.0.9"));
        assert!(!newer("2.0.0-dev.2", "2.0.0-dev.2"));
        assert!(!newer("1.9.0", "2.0.0-dev.2"));
    }

    #[test]
    fn releases_offer_their_setup_and_checksum() -> Result<()> {
        let json = serde_json::json!({
            "tag_name": "v2.1.0",
            "assets": [
                { "name": "Dubline-2-2.1.0-Windows-x64.zip", "browser_download_url": "https://github.com/dmbai009/dubline-2/releases/download/v2.1.0/a.zip", "size": 10 },
                { "name": "Dubline-2-2.1.0-Setup.exe", "browser_download_url": "https://github.com/dmbai009/dubline-2/releases/download/v2.1.0/s.exe", "size": 42, "digest": "sha256:abc" }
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

    #[test]
    fn versions_follow_the_published_order() {
        let sequence = ["1.3.9", "1.4.0-beta.1", "1.4.0-beta.2", "1.4.0-beta.10", "1.4.0", "1.4.1-beta.1", "1.4.1"];
        for (a, candidate) in sequence.iter().enumerate() {
            for (b, current) in sequence.iter().enumerate() {
                assert_eq!(newer(candidate, current), a > b, "{candidate} after {current}");
            }
        }
        assert!(newer("v1.10.0", "1.9.9"));
        // Build metadata does not order versions.
        assert!(!newer("1.4.0+build.2", "1.4.0+build.1") && !newer("1.4.0+2", "1.4.0"));
        for tag in ["nightly", "release/latest", ""] {
            assert!(!newer(tag, "1.0.0"), "{tag}");
        }
    }

    #[test]
    fn stable_builds_never_take_a_prerelease_or_a_draft() -> Result<()> {
        let release = |tag: &str, prerelease: bool, draft: bool| serde_json::json!({ "tag_name": tag, "prerelease": prerelease, "draft": draft, "assets": [] });
        let version = |json: serde_json::Value, current: &str| parse_release(&json, current).map(|release| release.map(|release| release.version));
        assert_eq!(version(release("v2.1.0", false, false), "2.0.0")?.as_deref(), Some("2.1.0"));
        // Even a beta published as the latest release stays with the beta channel.
        assert_eq!(version(release("v2.1.0-beta.1", false, false), "2.0.0")?, None);
        assert_eq!(version(release("v2.1.0", true, false), "2.0.0")?, None);
        assert_eq!(version(release("v2.1.0", false, true), "2.0.0")?, None);
        // Prerelease builds follow prereleases in any publish order and graduate to stable.
        let list = serde_json::json!([
            release("v2.0.0-dev.3", true, false),
            release("v2.0.0", false, false),
            release("v2.0.1-dev.1", true, true),
            release("v1.9.0", false, false),
        ]);
        assert_eq!(newest_release(&list, "2.0.0-dev.2")?.map(|release| release.version).as_deref(), Some("2.0.0"));
        assert!(newest_release(&list, "2.0.0")?.is_none());
        assert!(newest_release(&serde_json::json!({ "message": "API rate limit exceeded" }), "2.0.0-dev.2")?.is_none());
        Ok(())
    }

    #[test]
    fn the_releases_feed_stands_in_for_the_api() {
        let entry = |tag: &str| {
            format!(
                "<entry><id>tag:github.com,2008:Repository/1493992023/{tag}</id><link rel=\"alternate\" href=\"https://github.com/dmbai009/dubline-2/releases/tag/{tag}\"/>\
                 <content type=\"html\">&lt;a href=&quot;https://github.com/dmbai009/dubline-2/releases/tag/v9.9.9&quot;&gt;</content></entry>"
            )
        };
        let feed = format!("<feed><id>tag:github.com,2008:https://github.com/dmbai009/dubline-2/releases</id>{}{}{}{}</feed>", entry("v2.0.0-dev.6"), entry("v2.0.0-dev.5"), entry("v1.9.0"), entry("v2.0.1-dev.1/x"));
        // Dev builds take the newest release; a link in the notes is not a release.
        assert_eq!(newest_feed_tag(&feed, "2.0.0-dev.5").as_deref(), Some("v2.0.0-dev.6"));
        assert_eq!(newest_feed_tag(&feed, "2.0.0-dev.6"), None);
        // Stable builds skip prereleases.
        assert_eq!(newest_feed_tag(&feed, "1.8.0").as_deref(), Some("v1.9.0"));
        assert_eq!(newest_feed_tag("<html>rate limited</html>", "2.0.0-dev.5"), None);
        let digest = "EB7A4F1753E86472E1D2840E4B518045D5227820F23C3BEB290976D6F5CC1EB3";
        assert_eq!(checksum_of(format!("{digest}  Dubline-2-2.0.0-dev.6-Setup.exe\n").as_bytes()), Some(digest.to_ascii_lowercase()));
        assert_eq!(checksum_of(b"<html>Not Found</html>"), None);
    }

    #[test]
    fn a_release_setup_must_be_an_https_file_named_like_ours() -> Result<()> {
        let setup = |name: &str, url: &str, digest: serde_json::Value| -> Result<Option<ReleaseAsset>> {
            let json = serde_json::json!({ "tag_name": "v2.1.0", "assets": [{ "name": name, "browser_download_url": url, "size": 42, "digest": digest }] });
            Ok(parse_release(&json, "2.0.0")?.context("newer")?.setup)
        };
        let url = "https://github.com/dmbai009/dubline-2/releases/download/v2.1.0/Dubline-2-2.1.0-Setup.exe";
        let found = setup("Dubline-2-2.1.0-Setup.exe", url, "sha256:AB12".into())?.context("setup")?;
        assert_eq!((found.size, found.sha256.as_deref()), (42, Some("AB12")));
        // Without a SHA-256 digest only the size can be checked.
        assert_eq!(setup("Dubline-2-2.1.0-Setup.exe", url, serde_json::Value::Null)?.context("setup")?.sha256, None);
        assert_eq!(setup("Dubline-2-2.1.0-Setup.exe", url, "sha512:AB12".into())?.context("setup")?.sha256, None);
        // The name becomes a file name in the temporary folder: no paths.
        for name in ["Dubline-2-../../evil-Setup.exe", "Dubline-2-..\\..\\evil-Setup.exe", "Dubline-2-C:\\evil-Setup.exe", "Dubline-2-a/b-Setup.exe", "Dubline-2-x:stream-Setup.exe"] {
            assert_eq!(setup(name, url, serde_json::Value::Null)?, None, "{name}");
        }
        for url in [
            "http://github.com/x/Dubline-2-2.1.0-Setup.exe",
            "file:///C:/Dubline-2-2.1.0-Setup.exe",
            "//github.com/x.exe",
            "",
            // Only this project's own releases on GitHub.
            "https://example.com/dmbai009/dubline-2/releases/download/v2.1.0/Dubline-2-2.1.0-Setup.exe",
            "https://github.com.example.com/dmbai009/dubline-2/releases/download/v2.1.0/Dubline-2-2.1.0-Setup.exe",
            "https://github.com@example.com/dmbai009/dubline-2/releases/download/v2.1.0/Dubline-2-2.1.0-Setup.exe",
            "https://github.com:8443/dmbai009/dubline-2/releases/download/v2.1.0/Dubline-2-2.1.0-Setup.exe",
            "https://github.com/someone/dubline-2/releases/download/v2.1.0/Dubline-2-2.1.0-Setup.exe",
            "https://release-assets.githubusercontent.com/dmbai009/dubline-2/releases/download/v2.1.0/Dubline-2-2.1.0-Setup.exe",
        ] {
            assert_eq!(setup("Dubline-2-2.1.0-Setup.exe", url, serde_json::Value::Null)?, None, "{url}");
        }
        Ok(())
    }

    #[test]
    fn downloads_follow_redirects_only_to_github_storage() -> Result<()> {
        let hosts = &DOWNLOAD_HOSTS;
        let (host, path) = download_target("https://GitHub.com/dmbai009/dubline-2/releases/download/v2.1.0/x.exe", hosts)?;
        assert_eq!((host, path.as_str()), ("github.com", "/dmbai009/dubline-2/releases/download/v2.1.0/x.exe"));
        // What GitHub answers today, and what it answered before.
        let signed = "https://release-assets.githubusercontent.com/github-production-release-asset/1/2?sp=r&sv=2018-11-09&sig=a%2Fb";
        assert_eq!(redirect_target(host, signed, hosts)?, ("release-assets.githubusercontent.com", "/github-production-release-asset/1/2?sp=r&sv=2018-11-09&sig=a%2Fb".to_owned()));
        assert_eq!(redirect_target(host, "https://objects.githubusercontent.com/a?b=c\0", hosts)?.0, "objects.githubusercontent.com");
        assert_eq!(redirect_target(host, "/dmbai009/dubline-2/x", hosts)?, ("github.com", "/dmbai009/dubline-2/x".to_owned()));
        assert_eq!(download_target("https://github.com", hosts)?, ("github.com", "/".to_owned()));
        for location in [
            "https://example.com/x.exe",
            "http://release-assets.githubusercontent.com/x",
            "//example.com/x.exe",
            "https://githubusercontent.com/x",
            "https://evil.release-assets.githubusercontent.com/x",
            "https://release-assets.githubusercontent.com.evil.com/x",
            "https://user@github.com/x",
            "https://github.com:443/x",
            "https://github.com/x y",
            "https://github.com\\@example.com/x",
            "relative/path",
            "",
        ] {
            assert!(redirect_target(host, location, hosts).is_err(), "{location}");
        }
        // The release list comes from the API host alone.
        assert!(redirect_target("api.github.com", "https://github.com/x", &["api.github.com"]).is_err());
        Ok(())
    }

    #[test]
    fn a_downloaded_setup_must_match_its_published_size_and_checksum() {
        use sha2::Digest;
        let bytes = b"setup bytes";
        let digest = hex::encode(sha2::Sha256::digest(bytes));
        let asset = |size: u64, sha256: Option<String>| ReleaseAsset { name: "Dubline-2-2.1.0-Setup.exe".into(), url: String::new(), size, sha256 };
        assert!(verify_setup(&asset(11, Some(digest.to_uppercase())), bytes).is_ok());
        assert!(verify_setup(&asset(12, Some(digest.clone())), bytes).is_err(), "A cut-off download");
        assert!(verify_setup(&asset(11, Some("0".repeat(64))), bytes).is_err(), "Other bytes");
        assert!(verify_setup(&asset(11, None), &bytes[..10]).is_err());
        assert!(verify_setup(&asset(0, Some(digest)), &bytes[..10]).is_err());
    }

    #[test]
    fn a_second_launch_hands_its_project_to_the_running_window() -> Result<()> {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
        let port = listener.local_addr()?.port();
        let (tx, rx) = unbounded();
        let woken = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counter = woken.clone();
        serve(listener, tx, move || {
            counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        });
        let dir = tempfile::tempdir()?;
        let project = &dir.path().join("Сцена з пробілами.DUBLINE");
        std::fs::write(project, b"project")?;
        assert!(forward(port, Some(project)));
        assert_eq!(rx.recv_timeout(Duration::from_secs(5))?, Some(project.to_path_buf()));
        // A launch without a file only brings the window forward.
        assert!(forward(port, None));
        assert_eq!(rx.recv_timeout(Duration::from_secs(5))?, None);
        // Anything else that connects is ignored and gets no answer.
        let mut stranger = TcpStream::connect((Ipv4Addr::LOCALHOST, port))?;
        stranger.set_read_timeout(Some(Duration::from_secs(5)))?;
        writeln!(stranger, "GET / HTTP/1.1\nC:\\Windows\\win.ini")?;
        let mut answer = String::new();
        let _ = BufReader::new(&stranger).read_line(&mut answer);
        assert!(answer.is_empty() && rx.try_recv().is_err());
        assert!(forward(port, Some(project)), "The listener survives strangers");
        assert_eq!(rx.recv_timeout(Duration::from_secs(5))?, Some(project.to_path_buf()));
        // A path that is not a project only brings the window forward.
        assert!(forward(port, Some(std::path::Path::new(r"C:\Windows\win.ini"))));
        assert_eq!(rx.recv_timeout(Duration::from_secs(5))?, None);
        // The window is woken for each request (just after the answer).
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while woken.load(std::sync::atomic::Ordering::SeqCst) < 4 && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(woken.load(std::sync::atomic::Ordering::SeqCst), 4);
        // Nobody listening: this launch opens a window of its own.
        let free = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?.local_addr()?.port();
        assert!(!forward(free, Some(project)));
        Ok(())
    }

    #[test]
    fn launch_arguments_open_only_existing_project_files() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let cwd = dir.path();
        let project = cwd.join("Проєкт з пробілами.DUBLINE");
        std::fs::write(&project, b"project")?;
        std::fs::create_dir(cwd.join("directory.dubline"))?;
        std::fs::write(cwd.join("empty.dubline"), b"")?;
        std::fs::write(cwd.join("clip.mp4"), b"video")?;
        let args = |list: &[&str]| list.iter().map(std::ffi::OsString::from).collect::<Vec<_>>();
        // Flags never count as files, even when a file of that name exists.
        std::fs::write(cwd.join("--bad=missing.dubline"), b"x")?;
        let picked = |list: &[&str]| project_from_args(args(list), cwd);
        assert_eq!(picked(&["--bad=missing.dubline", "-silent", "Проєкт з пробілами.DUBLINE"]), Some(project.clone()));
        assert_eq!(picked(&["directory.dubline", "missing.dubline", "empty.dubline", "clip.mp4", &project.to_string_lossy()]), Some(project.clone()));
        assert_eq!(picked(&[&format!("\"{}\"", project.display())]), Some(project.clone()));
        for list in [&[][..], &["--squirrel-firstrun"], &["--allow-file-access", "clip.mp4"], &["directory.dubline", "empty.dubline", ""]] {
            assert_eq!(picked(list), None, "{list:?}");
        }
        Ok(())
    }

    #[test]
    fn dns_over_https_answers_are_read() {
        assert_eq!(dns_answer(br#"{"Status":0,"Answer":[{"name":"a.trycloudflare.com","type":1,"data":"104.16.1.1"}]}"#), Some(true));
        assert_eq!(dns_answer(br#"{"Status":0,"Answer":[]}"#), Some(false));
        assert_eq!(dns_answer(br#"{"Status":3}"#), Some(false), "No such name yet");
        assert_eq!(dns_answer(br#"{"Status":2}"#), None, "Server failure: unknown");
        assert_eq!(dns_answer(b"<html>"), None);
        assert_eq!(public_name_resolves("bad host/../"), Some(false));
    }
}
