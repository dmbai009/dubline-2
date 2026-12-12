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
    let output = std::process::Command::new("reg")
        .args(["query", r"HKCU\Software\Classes\Dubline2.Project\shell\open\command", "/ve"])
        .output();
    output.is_ok_and(|output| String::from_utf8_lossy(&output.stdout).contains(&*exe.to_string_lossy()))
}

/// Registers or removes the per-user `.dubline` association.
#[cfg(windows)]
pub fn set_association(enabled: bool) -> Result<()> {
    use std::process::Command;
    let run = |args: &[&str]| -> Result<()> {
        let status = Command::new("reg").args(args).output()?.status;
        ensure!(status.success(), "Could not update the file association");
        Ok(())
    };
    if enabled {
        let exe = std::env::current_exe()?.to_string_lossy().into_owned();
        run(&["add", r"HKCU\Software\Classes\.dubline", "/ve", "/d", "Dubline2.Project", "/f"])?;
        run(&["add", r"HKCU\Software\Classes\Dubline2.Project", "/ve", "/d", "Dubline project", "/f"])?;
        run(&["add", r"HKCU\Software\Classes\Dubline2.Project\DefaultIcon", "/ve", "/d", &format!("\"{exe}\",0"), "/f"])?;
        run(&["add", r"HKCU\Software\Classes\Dubline2.Project\shell\open\command", "/ve", "/d", &format!("\"{exe}\" \"%1\""), "/f"])?;
    } else {
        let _ = run(&["delete", r"HKCU\Software\Classes\Dubline2.Project", "/f"]);
        let _ = run(&["delete", r"HKCU\Software\Classes\.dubline", "/f"]);
    }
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
pub fn newer_release() -> Result<Option<String>> {
    let body = https_get("api.github.com", "/repos/dmbai009/dubline-2/releases/latest")?;
    let release: serde_json::Value = serde_json::from_slice(&body)?;
    let tag = release["tag_name"].as_str().context("Release has no tag")?;
    Ok(newer(tag, env!("CARGO_PKG_VERSION")).then(|| tag.trim_start_matches('v').to_owned()))
}

/// Compares `major.minor.patch[-pre.n]` versions.
pub fn newer(candidate: &str, current: &str) -> bool {
    fn parts(version: &str) -> (Vec<u64>, Option<Vec<u64>>) {
        let version = version.trim().trim_start_matches('v');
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

#[cfg(windows)]
fn https_get(host: &str, path: &str) -> Result<Vec<u8>> {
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
        let headers: Vec<u16> = "Accept: application/vnd.github+json\r\n".encode_utf16().collect();
        WinHttpSendRequest(request.0, Some(&headers), None, 0, 0, 0)?;
        WinHttpReceiveResponse(request.0, ptr::null_mut())?;
        let mut status = 0u32;
        let mut length = 4;
        WinHttpQueryHeaders(request.0, WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER, null, Some(ptr::from_mut(&mut status).cast()), &mut length, ptr::null_mut())?;
        ensure!(status == 200, "HTTP {status}");
        let mut body = Vec::new();
        let mut buffer = [0u8; 16 * 1024];
        loop {
            let mut count = 0;
            WinHttpReadData(request.0, buffer.as_mut_ptr().cast(), buffer.len() as u32, &mut count)?;
            if count == 0 {
                break;
            }
            body.extend_from_slice(&buffer[..count as usize]);
            ensure!(body.len() < 4 * 1024 * 1024, "Response is too large");
        }
        Ok(body)
    }
}

#[cfg(not(windows))]
fn https_get(_: &str, _: &str) -> Result<Vec<u8>> {
    anyhow::bail!("Release checks require Windows")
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
}
