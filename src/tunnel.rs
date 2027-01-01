//! The built-in internet mode of the original: a Cloudflare quick tunnel.
//! The host exposes a local WebSocket bridge to its room port through
//! `cloudflared`; guests reach it over HTTPS. Room traffic stays encrypted
//! end to end by the room protocol; the tunnel only carries opaque bytes.
use anyhow::{Context, Result, bail, ensure};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};
use std::time::{Duration, Instant};

/// The WebSocket path of the room bridge.
pub const PATH: &str = "/dubline";
const GUID: &str = "258EAFA5-E914-47DA-95CA-C5AB0DC85B11";
const MAX_FRAME: u64 = 1 << 20;

fn sha1(data: &[u8]) -> [u8; 20] {
    let mut h: [u32; 5] = [0x6745_2301, 0xEFCD_AB89, 0x98BA_DCFE, 0x1032_5476, 0xC3D2_E1F0];
    let mut message = data.to_vec();
    let bits = (data.len() as u64).wrapping_mul(8);
    message.push(0x80);
    while message.len() % 64 != 56 {
        message.push(0);
    }
    message.extend_from_slice(&bits.to_be_bytes());
    for block in message.chunks(64) {
        let mut w = [0u32; 80];
        for (index, word) in block.chunks(4).enumerate() {
            w[index] = u32::from_be_bytes([word[0], word[1], word[2], word[3]]);
        }
        for index in 16..80 {
            w[index] = (w[index - 3] ^ w[index - 8] ^ w[index - 14] ^ w[index - 16]).rotate_left(1);
        }
        let [mut a, mut b, mut c, mut d, mut e] = h;
        for (index, word) in w.iter().enumerate() {
            let (f, k) = match index {
                0..=19 => ((b & c) | (!b & d), 0x5A82_7999),
                20..=39 => (b ^ c ^ d, 0x6ED9_EBA1),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8F1B_BCDC),
                _ => (b ^ c ^ d, 0xCA62_C1D6),
            };
            let next = a.rotate_left(5).wrapping_add(f).wrapping_add(e).wrapping_add(k).wrapping_add(*word);
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = next;
        }
        for (value, add) in h.iter_mut().zip([a, b, c, d, e]) {
            *value = value.wrapping_add(add);
        }
    }
    let mut out = [0u8; 20];
    for (chunk, value) in out.chunks_mut(4).zip(h) {
        chunk.copy_from_slice(&value.to_be_bytes());
    }
    out
}

pub(crate) fn base64(data: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for chunk in data.chunks(3) {
        let bytes = [chunk[0], *chunk.get(1).unwrap_or(&0), *chunk.get(2).unwrap_or(&0)];
        let value = u32::from(bytes[0]) << 16 | u32::from(bytes[1]) << 8 | u32::from(bytes[2]);
        for index in 0..4 {
            if index <= chunk.len() {
                out.push(char::from(TABLE[(value >> (18 - 6 * index) & 63) as usize]));
            } else {
                out.push('=');
            }
        }
    }
    out
}

/// `Sec-WebSocket-Accept` for a client key.
fn accept_key(key: &str) -> String {
    base64(&sha1(format!("{}{GUID}", key.trim()).as_bytes()))
}

fn write_frame(socket: &mut impl Write, opcode: u8, payload: &[u8]) -> std::io::Result<()> {
    let mut header = vec![0x80 | opcode];
    match payload.len() {
        length @ 0..=125 => header.push(length as u8),
        length @ 126..=65535 => {
            header.push(126);
            header.extend_from_slice(&(length as u16).to_be_bytes());
        }
        length => {
            header.push(127);
            header.extend_from_slice(&(length as u64).to_be_bytes());
        }
    }
    header.extend_from_slice(payload);
    socket.write_all(&header)
}

/// One frame from a WebSocket client: opcode and unmasked payload.
fn read_frame(socket: &mut impl Read) -> Result<(u8, Vec<u8>)> {
    let mut head = [0u8; 2];
    socket.read_exact(&mut head)?;
    let opcode = head[0] & 0x0F;
    let masked = head[1] & 0x80 != 0;
    let mut length = u64::from(head[1] & 0x7F);
    if length == 126 {
        let mut extended = [0u8; 2];
        socket.read_exact(&mut extended)?;
        length = u64::from(u16::from_be_bytes(extended));
    } else if length == 127 {
        let mut extended = [0u8; 8];
        socket.read_exact(&mut extended)?;
        length = u64::from_be_bytes(extended);
    }
    ensure!(length <= MAX_FRAME, "WebSocket frame is too large");
    let mut mask = [0u8; 4];
    if masked {
        socket.read_exact(&mut mask)?;
    }
    let mut payload = vec![0u8; length as usize];
    socket.read_exact(&mut payload)?;
    if masked {
        for (index, byte) in payload.iter_mut().enumerate() {
            *byte ^= mask[index % 4];
        }
    }
    Ok((opcode, payload))
}

/// Serves one WebSocket upgrade and forwards its bytes to the room port.
fn bridge_client(mut socket: TcpStream, port: u16) -> Result<()> {
    socket.set_nonblocking(false)?;
    socket.set_read_timeout(Some(Duration::from_secs(10)))?;
    let mut request = Vec::new();
    let mut byte = [0u8; 1];
    while !request.ends_with(b"\r\n\r\n") {
        socket.read_exact(&mut byte)?;
        request.push(byte[0]);
        ensure!(request.len() < 16 * 1024, "Request headers are too large");
    }
    let text = String::from_utf8_lossy(&request);
    let mut lines = text.lines();
    let path = lines.next().and_then(|line| line.split_whitespace().nth(1)).unwrap_or_default();
    let header = |name: &str| {
        text.lines().find_map(|line| {
            let (key, value) = line.split_once(':')?;
            key.trim().eq_ignore_ascii_case(name).then(|| value.trim().to_owned())
        })
    };
    let upgrade = header("Upgrade").is_some_and(|value| value.eq_ignore_ascii_case("websocket"));
    let Some(key) = header("Sec-WebSocket-Key").filter(|_| upgrade && path.starts_with(PATH)) else {
        socket.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")?;
        return Ok(());
    };
    let room = TcpStream::connect(("127.0.0.1", port))?;
    room.set_nodelay(true)?;
    socket.set_nodelay(true)?;
    write!(
        socket,
        "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {}\r\n\r\n",
        accept_key(&key)
    )?;
    // During a download the guest says nothing until the end, however long that takes. The room
    // gives up silent guests itself, which ends the bridge; one that takes nothing ends here.
    socket.set_read_timeout(None)?;
    socket.set_write_timeout(Some(Duration::from_secs(30)))?;
    let writer = Arc::new(Mutex::new(socket.try_clone()?));
    // Room → guest.
    let (mut from_room, to_guest) = (room.try_clone()?, writer.clone());
    let downstream = std::thread::spawn(move || {
        let mut buffer = vec![0u8; 32 * 1024];
        loop {
            match from_room.read(&mut buffer) {
                Ok(0) | Err(_) => break,
                Ok(count) => {
                    if write_frame(&mut *to_guest.lock().unwrap(), 2, &buffer[..count]).is_err() {
                        break;
                    }
                }
            }
        }
        let _ = write_frame(&mut *to_guest.lock().unwrap(), 8, &1000u16.to_be_bytes());
        if let Ok(socket) = to_guest.lock() {
            let _ = socket.shutdown(Shutdown::Both);
        }
    });
    // Guest → room.
    let mut to_room = room;
    loop {
        let Ok((opcode, payload)) = read_frame(&mut socket) else { break };
        match opcode {
            0 | 1 | 2 => {
                if to_room.write_all(&payload).is_err() {
                    break;
                }
            }
            9 => {
                let _ = write_frame(&mut *writer.lock().unwrap(), 10, &payload);
            }
            8 => break,
            _ => {}
        }
    }
    let _ = to_room.shutdown(Shutdown::Both);
    let _ = downstream.join();
    Ok(())
}

/// Accepts WebSocket connections on `listener` and bridges them to the room `port`.
pub fn serve_bridge(listener: TcpListener, port: u16, closed: Arc<AtomicBool>) {
    let _ = listener.set_nonblocking(true);
    while !closed.load(Ordering::Acquire) {
        match listener.accept() {
            Ok((socket, _)) => {
                std::thread::spawn(move || {
                    let _ = bridge_client(socket, port);
                });
            }
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => std::thread::sleep(Duration::from_millis(25)),
            Err(_) => std::thread::sleep(Duration::from_millis(100)),
        }
    }
}

/// Where a `cloudflared` executable is: next to Dubline, in Program Files or on PATH.
pub fn cloudflared() -> Option<PathBuf> {
    // The UI asks every frame; look on disk at most every few seconds.
    static CACHE: std::sync::Mutex<Option<(std::time::Instant, Option<PathBuf>)>> = std::sync::Mutex::new(None);
    let mut cache = CACHE.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some((checked, path)) = cache.as_ref()
        && checked.elapsed() < std::time::Duration::from_secs(3)
    {
        return path.clone();
    }
    let path = find_cloudflared();
    *cache = Some((std::time::Instant::now(), path.clone()));
    path
}

fn find_cloudflared() -> Option<PathBuf> {
    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Ok(exe) = std::env::current_exe()
        && let Some(dir) = exe.parent()
    {
        candidates.push(dir.join("cloudflared.exe"));
        candidates.push(dir.join("bin").join("cloudflared.exe"));
    }
    for root in ["ProgramFiles", "ProgramFiles(x86)"].into_iter().filter_map(std::env::var_os) {
        candidates.push(PathBuf::from(&root).join("cloudflared").join("cloudflared.exe"));
    }
    if let Some(path) = std::env::var_os("PATH") {
        candidates.extend(std::env::split_paths(&path).map(|dir| dir.join("cloudflared.exe")));
    }
    candidates.into_iter().find(|path| path.is_file())
}

/// The state of the quick tunnel.
#[derive(Clone, Debug, PartialEq)]
pub enum Status {
    Connecting,
    /// The address exists; public DNS doesn't answer for it yet.
    Verifying,
    Ready(String),
    Failed(String),
}

/// A running Cloudflare quick tunnel to the room.
pub struct Tunnel {
    child: Child,
    /// Ends the child when Dubline ends without dropping this: after a crash or from outside.
    #[cfg(windows)]
    _job: Option<job::Job>,
    started: Instant,
    status: Arc<Mutex<Status>>,
    closed: Arc<AtomicBool>,
}

impl Tunnel {
    pub fn start(room_port: u16) -> Result<Self> {
        let program = cloudflared().context("cloudflared.exe is missing")?;
        let listener = TcpListener::bind("127.0.0.1:0")?;
        let bridge = listener.local_addr()?.port();
        let closed = Arc::new(AtomicBool::new(false));
        let mut command = Command::new(program);
        command
            .args(["tunnel", "--url", &format!("http://127.0.0.1:{bridge}"), "--no-autoupdate"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            command.creation_flags(0x0800_0000);
        }
        let mut child = command.spawn()?;
        #[cfg(windows)]
        let job = job::Job::of(&child).ok();
        let stop = closed.clone();
        std::thread::spawn(move || serve_bridge(listener, room_port, stop));
        let started = Instant::now();
        let status = Arc::new(Mutex::new(Status::Connecting));
        let stderr = child.stderr.take().context("cloudflared output is unavailable")?;
        let shared = status.clone();
        std::thread::spawn(move || {
            let mut progress = Progress::default();
            for line in BufReader::new(stderr).lines().map_while(Result::ok) {
                if let Some(url) = progress.read(&line) {
                    // Announce the address only once public DNS has it (see `await_public_name`).
                    let mut current = shared.lock().unwrap();
                    if *current != Status::Connecting {
                        continue;
                    }
                    *current = Status::Verifying;
                    drop(current);
                    let shared = shared.clone();
                    std::thread::spawn(move || {
                        let host = url.trim_start_matches("https://").to_owned();
                        await_public_name(&host, crate::desktop::public_name_resolves, |pause| std::thread::sleep(pause));
                        let mut current = shared.lock().unwrap();
                        if *current == Status::Verifying {
                            *current = Status::Ready(url);
                        }
                    });
                }
            }
            let mut current = shared.lock().unwrap();
            if !matches!(*current, Status::Failed(_)) {
                *current = Status::Failed("The Cloudflare tunnel stopped.".into());
            }
        });
        Ok(Self {
            child,
            #[cfg(windows)]
            _job: job,
            started,
            status,
            closed,
        })
    }

    pub fn status(&self) -> Status {
        // The reader can block forever on a silent child. The window polls even then.
        let mut status = self.status.lock().unwrap();
        status.check_timeout(self.started.elapsed());
        status.clone()
    }

    /// The invitation for guests once the tunnel is ready.
    pub fn invitation(&self, public_key: &str) -> Option<String> {
        match self.status() {
            Status::Ready(url) => Some(format!("{url}{PATH}#{public_key}")),
            _ => None,
        }
    }
}

impl Status {
    fn check_timeout(&mut self, elapsed: Duration) {
        if *self == Status::Connecting && elapsed >= Duration::from_secs(30) {
            *self = Status::Failed("Cloudflare did not create a public address within 30 seconds.".into());
        }
    }
}

impl Drop for Tunnel {
    fn drop(&mut self) {
        self.closed.store(true, Ordering::Release);
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// A Windows job whose processes end with its last handle, and Windows closes that when this
/// program ends in any way.
#[cfg(windows)]
mod job {
    use std::ffi::c_void;
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
    use std::process::Child;

    pub struct Job(#[allow(dead_code)] OwnedHandle);

    /// `JOBOBJECT_EXTENDED_LIMIT_INFORMATION`.
    #[repr(C)]
    #[derive(Default)]
    struct Limits {
        process_time: i64,
        job_time: i64,
        flags: u32,
        working_set: [usize; 2],
        processes: u32,
        affinity: usize,
        priority: u32,
        scheduling: u32,
        io: [u64; 6],
        memory: [usize; 4],
    }

    const EXTENDED_LIMITS: i32 = 9;
    const KILL_ON_CLOSE: u32 = 0x2000;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn CreateJobObjectW(attributes: *const c_void, name: *const u16) -> *mut c_void;
        fn SetInformationJobObject(job: *mut c_void, class: i32, limits: *const c_void, size: u32) -> i32;
        fn AssignProcessToJobObject(job: *mut c_void, process: *mut c_void) -> i32;
    }

    impl Job {
        /// Puts a process that just started into a job of its own.
        pub fn of(child: &Child) -> std::io::Result<Self> {
            let done = |result: i32| if result == 0 { Err(std::io::Error::last_os_error()) } else { Ok(()) };
            let limits = Limits { flags: KILL_ON_CLOSE, ..Limits::default() };
            unsafe {
                let handle = CreateJobObjectW(std::ptr::null(), std::ptr::null());
                if handle.is_null() {
                    return Err(std::io::Error::last_os_error());
                }
                let job = Self(OwnedHandle::from_raw_handle(handle));
                done(SetInformationJobObject(handle, EXTENDED_LIMITS, (&raw const limits).cast(), size_of::<Limits>() as u32))?;
                done(AssignProcessToJobObject(handle, child.as_raw_handle()))?;
                Ok(job)
            }
        }
    }
}

/// Waits until public DNS knows a new tunnel's name, so that guests who open the invitation at
/// once can resolve it (an early "no such host" is cached by resolvers for minutes). Gives up
/// after about 40 seconds, or after a few tries when the check itself is unavailable: the
/// address may work anyway.
fn await_public_name(host: &str, resolve: impl Fn(&str) -> Option<bool>, sleep: impl Fn(Duration)) {
    let mut unknown = 0;
    for _ in 0..40 {
        match resolve(host) {
            Some(true) => {
                // Give Cloudflare's edge a moment beyond its own resolver.
                sleep(Duration::from_millis(500));
                return;
            }
            Some(false) => sleep(Duration::from_secs(1)),
            None => {
                unknown += 1;
                if unknown >= 3 {
                    return;
                }
                sleep(Duration::from_secs(1));
            }
        }
    }
}

/// Follows cloudflared's output. The public address is printed before Cloudflare can route
/// it: a guest who opens it at once finds no such host (and Windows then remembers that for a
/// while). It is ready once a tunnel connection is registered.
#[derive(Default)]
struct Progress {
    url: Option<String>,
    registered: bool,
    announced: bool,
}

impl Progress {
    /// The address, once, when both it and a registered connection have been seen.
    fn read(&mut self, line: &str) -> Option<String> {
        if let Some(url) = trycloudflare_url(line) {
            self.url = Some(url);
        }
        if line.contains("Registered tunnel connection") {
            self.registered = true;
        }
        if self.registered && !self.announced {
            let url = self.url.clone()?;
            self.announced = true;
            return Some(url);
        }
        None
    }
}

fn trycloudflare_url(line: &str) -> Option<String> {
    let start = line.find("https://")?;
    let rest = &line[start..];
    let end = rest.find(|ch: char| ch.is_whitespace() || ch == '|').unwrap_or(rest.len());
    let url = &rest[..end];
    url.ends_with(".trycloudflare.com").then(|| url.to_owned())
}

/// A WebSocket client connection carrying room bytes (`http://` or `https://` URL).
pub struct WsStream {
    #[cfg(windows)]
    socket: Arc<windows_socket::Socket>,
}

impl WsStream {
    pub fn connect(url: &str) -> Result<Self> {
        let (secure, rest) = if let Some(rest) = url.strip_prefix("https://") {
            (true, rest)
        } else if let Some(rest) = url.strip_prefix("http://") {
            (false, rest)
        } else {
            bail!("Unsupported tunnel address");
        };
        let (authority, path) = rest.split_once('/').map_or((rest, "/".to_owned()), |(host, path)| (host, format!("/{path}")));
        let (host, port) = match authority.rsplit_once(':') {
            Some((host, port)) if port.chars().all(|ch| ch.is_ascii_digit()) => (host, port.parse()?),
            _ => (authority, if secure { 443 } else { 80 }),
        };
        #[cfg(windows)]
        {
            Ok(Self { socket: Arc::new(windows_socket::Socket::open(host, port, &path, secure)?) })
        }
        #[cfg(not(windows))]
        {
            let _ = (host, port, path);
            bail!("Tunnel connections require Windows")
        }
    }

    /// Receiving and sending halves: WinHTTP allows one receive and one send at a time,
    /// so a thread can wait for messages while another sends.
    pub fn split(self) -> (WsReader, WsWriter) {
        (
            WsReader {
                #[cfg(windows)]
                socket: self.socket.clone(),
                buffer: Vec::new(),
                position: 0,
            },
            WsWriter {
                #[cfg(windows)]
                socket: self.socket,
            },
        )
    }
}

/// The receiving half of a [`WsStream`].
pub struct WsReader {
    #[cfg(windows)]
    socket: Arc<windows_socket::Socket>,
    buffer: Vec<u8>,
    position: usize,
}

/// The sending half of a [`WsStream`].
pub struct WsWriter {
    #[cfg(windows)]
    socket: Arc<windows_socket::Socket>,
}

impl Read for WsReader {
    fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
        if self.position >= self.buffer.len() {
            #[cfg(windows)]
            {
                self.buffer = self.socket.receive()?;
            }
            self.position = 0;
            if self.buffer.is_empty() {
                return Ok(0);
            }
        }
        let count = out.len().min(self.buffer.len() - self.position);
        out[..count].copy_from_slice(&self.buffer[self.position..self.position + count]);
        self.position += count;
        Ok(count)
    }
}

impl Write for WsWriter {
    fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
        #[cfg(windows)]
        self.socket.send(data)?;
        Ok(data.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[cfg(windows)]
mod windows_socket {
    use anyhow::{Result, ensure};
    use std::ffi::c_void;
    use std::ptr;
    use windows::{
        Win32::Networking::WinHttp::*,
        core::{PCWSTR, w},
    };

    struct Handle(*mut c_void);
    impl Drop for Handle {
        fn drop(&mut self) {
            unsafe {
                let _ = WinHttpCloseHandle(self.0);
            }
        }
    }
    // WinHTTP handles may be used from any thread; a WebSocket handle takes one receive
    // and one send at the same time.
    unsafe impl Send for Handle {}
    unsafe impl Sync for Handle {}

    pub struct Socket {
        socket: Handle,
        _connection: Handle,
        _session: Handle,
    }

    fn open(handle: *mut c_void) -> Result<Handle> {
        ensure!(!handle.is_null(), windows::core::Error::from_thread());
        Ok(Handle(handle))
    }

    fn io(code: u32) -> std::io::Result<()> {
        if code == 0 { Ok(()) } else { Err(std::io::Error::from_raw_os_error(code as i32)) }
    }

    impl Socket {
        pub fn open(host: &str, port: u16, path: &str, secure: bool) -> Result<Self> {
            let host: Vec<u16> = host.encode_utf16().chain([0]).collect();
            let path: Vec<u16> = path.encode_utf16().chain([0]).collect();
            let null = PCWSTR::null();
            unsafe {
                let session = open(WinHttpOpen(w!("Dubline/2"), WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, null, null, 0))?;
                WinHttpSetTimeouts(session.0, 8_000, 8_000, 8_000, 15_000)?;
                let connection = open(WinHttpConnect(session.0, PCWSTR(host.as_ptr()), port, 0))?;
                let flags = if secure { WINHTTP_FLAG_SECURE } else { WINHTTP_OPEN_REQUEST_FLAGS(0) };
                let request = open(WinHttpOpenRequest(connection.0, w!("GET"), PCWSTR(path.as_ptr()), null, null, ptr::null(), flags))?;
                WinHttpSetOption(Some(request.0), WINHTTP_OPTION_UPGRADE_TO_WEB_SOCKET, None)?;
                WinHttpSendRequest(request.0, None, None, 0, 0, 0)?;
                WinHttpReceiveResponse(request.0, ptr::null_mut())?;
                let mut status = 0u32;
                let mut length = 4;
                WinHttpQueryHeaders(
                    request.0,
                    WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
                    null,
                    Some(ptr::from_mut(&mut status).cast()),
                    &mut length,
                    ptr::null_mut(),
                )?;
                ensure!(status == 101, "The tunnel refused the room connection (HTTP {status})");
                let socket = open(WinHttpWebSocketCompleteUpgrade(request.0, None))?;
                drop(request);
                Ok(Self { socket, _connection: connection, _session: session })
            }
        }

        pub fn send(&self, data: &[u8]) -> std::io::Result<()> {
            unsafe { io(WinHttpWebSocketSend(self.socket.0, WINHTTP_WEB_SOCKET_BINARY_MESSAGE_BUFFER_TYPE, Some(data))) }
        }

        /// The next message bytes; empty when the bridge closed.
        pub fn receive(&self) -> std::io::Result<Vec<u8>> {
            let mut buffer = vec![0u8; 64 * 1024];
            let mut count = 0u32;
            let mut kind = WINHTTP_WEB_SOCKET_BUFFER_TYPE(0);
            unsafe {
                io(WinHttpWebSocketReceive(self.socket.0, buffer.as_mut_ptr().cast(), buffer.len() as u32, &mut count, &mut kind))?;
            }
            if kind == WINHTTP_WEB_SOCKET_CLOSE_BUFFER_TYPE {
                return Ok(Vec::new());
            }
            buffer.truncate(count as usize);
            Ok(buffer)
        }
    }

    impl Drop for Socket {
        fn drop(&mut self) {
            unsafe {
                let _ = WinHttpWebSocketClose(self.socket.0, WINHTTP_WEB_SOCKET_SUCCESS_CLOSE_STATUS.0 as u16, None, 0);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_silent_tunnel_times_out_without_another_log_line() {
        let mut status = Status::Connecting;
        status.check_timeout(Duration::from_secs(29));
        assert_eq!(status, Status::Connecting);
        status.check_timeout(Duration::from_secs(30));
        assert!(matches!(status, Status::Failed(_)));
        let mut status = Status::Verifying;
        status.check_timeout(Duration::from_secs(35));
        assert_eq!(status, Status::Verifying);
    }

    #[test]
    fn websocket_handshake_matches_rfc_6455() {
        assert_eq!(accept_key("dGhlIHNhbXBsZSBub25jZQ=="), "s3pPLMBiTxaQ9kYGzzhZRbK+xOo=");
        assert_eq!(base64(b"ab"), "YWI=");
        assert_eq!(trycloudflare_url("INF |  https://quiet-river-1234.trycloudflare.com  |").as_deref(), Some("https://quiet-river-1234.trycloudflare.com"));
        // The address is announced once public DNS answers for it; a broken check gives up soon.
        let asked = std::cell::Cell::new(0);
        let slept = std::cell::Cell::new(Duration::ZERO);
        await_public_name("a.trycloudflare.com", |_| { asked.set(asked.get() + 1); Some(asked.get() > 3) }, |pause| slept.set(slept.get() + pause));
        assert_eq!(asked.get(), 4);
        assert_eq!(slept.get(), Duration::from_millis(3500));
        asked.set(0);
        await_public_name("a.trycloudflare.com", |_| { asked.set(asked.get() + 1); None }, |_| {});
        assert_eq!(asked.get(), 3, "An unavailable check doesn't hold the room back");
        asked.set(0);
        await_public_name("a.trycloudflare.com", |_| { asked.set(asked.get() + 1); Some(false) }, |_| {});
        assert_eq!(asked.get(), 40, "Bounded wait");
        // Ready only once Cloudflare can route the address, in either order of the lines.
        let mut progress = Progress::default();
        assert_eq!(progress.read("INF |  https://quiet-river-1234.trycloudflare.com  |"), None);
        assert_eq!(progress.read("INF Starting metrics server"), None);
        assert_eq!(
            progress.read("INF Registered tunnel connection connIndex=0 location=ams01 protocol=quic").as_deref(),
            Some("https://quiet-river-1234.trycloudflare.com")
        );
        assert_eq!(progress.read("INF Registered tunnel connection connIndex=1"), None, "Announced once");
        let mut progress = Progress::default();
        assert_eq!(progress.read("INF Registered tunnel connection connIndex=0"), None);
        assert_eq!(progress.read("|  https://a-b.trycloudflare.com |").as_deref(), Some("https://a-b.trycloudflare.com"));
    }

    #[cfg(windows)]
    #[test]
    fn joins_a_room_through_the_websocket_bridge() -> Result<()> {
        use crate::{archive::Store, model::Scene, room::{Guest, Host}};
        let directory = tempfile::tempdir()?;
        let host = Host::start(0, "Alice".into(), Scene::new("Tunnelled scene".into()), Store::new(directory.path().into())?)?;
        let listener = TcpListener::bind("127.0.0.1:0")?;
        let bridge = listener.local_addr()?.port();
        let closed = Arc::new(AtomicBool::new(false));
        let stop = closed.clone();
        let port = host.port;
        std::thread::spawn(move || serve_bridge(listener, port, stop));
        let invite = format!("http://127.0.0.1:{bridge}{PATH}#{}", host.public_key);
        let result = (|| {
            let guest = Guest::join(&invite, &host.code, "Bob")?;
            let snapshot = guest.poll(0)?.context("Missing tunnelled scene")?;
            assert_eq!(snapshot.scene.title, "Tunnelled scene");
            guest.edit(crate::room::Edit::Chat("over the tunnel".into()))?;
            assert!(host.snapshot().chat.iter().any(|message| message.text == "over the tunnel"));
            // A live session receives over the WebSocket while it sends heartbeats.
            let (sender, events) = std::sync::mpsc::channel();
            let sender = Mutex::new(sender);
            let timing = crate::room::Timing { heartbeat: Duration::from_millis(100), silence: Duration::from_secs(3) };
            let link = crate::room::Link::start(&guest, timing, move |event| {
                let _ = sender.lock().unwrap().send(event);
            });
            let wanted = |events: &std::sync::mpsc::Receiver<crate::room::LinkEvent>, text: &str| -> Result<()> {
                loop {
                    if let crate::room::LinkEvent::Snapshot(snapshot) = events.recv_timeout(Duration::from_secs(10))?
                        && snapshot.chat.iter().any(|message| message.text == text)
                    {
                        return Ok(());
                    }
                }
            };
            wanted(&events, "over the tunnel")?;
            std::thread::sleep(Duration::from_millis(600));
            host.apply(crate::room::Edit::Chat("pushed".into()))?;
            wanted(&events, "pushed")?;
            guest.edit(crate::room::Edit::Chat("called".into()))?;
            wanted(&events, "called")?;
            drop(link);
            Ok(())
        })();
        closed.store(true, Ordering::Release);
        result
    }

    /// A room stand-in that echoes what it receives and reports when a connection ends.
    fn echo_room() -> Result<(u16, std::sync::mpsc::Receiver<Vec<u8>>)> {
        let listener = TcpListener::bind("127.0.0.1:0")?;
        let port = listener.local_addr()?.port();
        let (ended, endings) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            for mut socket in listener.incoming().flatten() {
                let ended = ended.clone();
                std::thread::spawn(move || {
                    let (mut received, mut buffer) = (Vec::new(), [0u8; 8192]);
                    while let Ok(count) = socket.read(&mut buffer) {
                        if count == 0 || socket.write_all(&buffer[..count]).is_err() {
                            break;
                        }
                        received.extend_from_slice(&buffer[..count]);
                    }
                    let _ = ended.send(received);
                });
            }
        });
        Ok((port, endings))
    }

    fn bridge(room: u16) -> Result<(u16, Arc<AtomicBool>)> {
        let listener = TcpListener::bind("127.0.0.1:0")?;
        let port = listener.local_addr()?.port();
        let closed = Arc::new(AtomicBool::new(false));
        let stop = closed.clone();
        std::thread::spawn(move || serve_bridge(listener, room, stop));
        Ok((port, closed))
    }

    /// Opens a WebSocket to the bridge and returns the socket after the upgrade.
    fn upgrade(port: u16, path: &str) -> Result<(TcpStream, String)> {
        let mut socket = TcpStream::connect(("127.0.0.1", port))?;
        socket.set_read_timeout(Some(Duration::from_secs(5)))?;
        write!(socket, "GET {path} HTTP/1.1\r\nHost: bridge\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nSec-WebSocket-Version: 13\r\n\r\n")?;
        let mut head = Vec::new();
        let mut byte = [0u8; 1];
        while !head.ends_with(b"\r\n\r\n") {
            if socket.read(&mut byte)? == 0 {
                break;
            }
            head.push(byte[0]);
        }
        Ok((socket, String::from_utf8_lossy(&head).into_owned()))
    }

    /// A client frame, masked as browsers and WinHTTP send them.
    fn send(socket: &mut TcpStream, opcode: u8, fin: bool, payload: &[u8]) -> Result<()> {
        let mask = [0x37, 0xFA, 0x21, 0x3D];
        let mut frame = vec![if fin { 0x80 } else { 0 } | opcode];
        match payload.len() {
            length @ 0..=125 => frame.push(0x80 | length as u8),
            length @ 126..=65535 => {
                frame.push(0x80 | 126);
                frame.extend_from_slice(&(length as u16).to_be_bytes());
            }
            length => {
                frame.push(0x80 | 127);
                frame.extend_from_slice(&(length as u64).to_be_bytes());
            }
        }
        frame.extend_from_slice(&mask);
        frame.extend(payload.iter().enumerate().map(|(index, byte)| byte ^ mask[index % 4]));
        socket.write_all(&frame)?;
        Ok(())
    }

    /// Frames by opcode and payload.
    type Frames = Vec<(u8, Vec<u8>)>;

    /// Reads data frames until `length` bytes arrived; pongs and other control frames are kept apart.
    fn receive(socket: &mut TcpStream, length: usize) -> Result<(Vec<u8>, Frames)> {
        let (mut data, mut control) = (Vec::new(), Vec::new());
        while data.len() < length {
            let (opcode, payload) = read_frame(socket)?;
            match opcode {
                2 => data.extend(payload),
                _ => control.push((opcode, payload)),
            }
        }
        Ok((data, control))
    }

    #[test]
    fn the_bridge_carries_fragments_and_long_frames_and_answers_pings() -> Result<()> {
        let (room, _) = echo_room()?;
        let (port, closed) = bridge(room)?;
        let result = (|| -> Result<()> {
            let (mut socket, head) = upgrade(port, PATH)?;
            assert!(head.starts_with("HTTP/1.1 101") && head.contains("Sec-WebSocket-Accept: s3pPLMBiTxaQ9kYGzzhZRbK+xOo="), "{head}");
            // A message in fragments reaches the room as one stream of bytes.
            send(&mut socket, 2, false, b"Hel")?;
            send(&mut socket, 0, false, b"lo, ")?;
            send(&mut socket, 0, true, b"room")?;
            assert_eq!(receive(&mut socket, 10)?.0, b"Hello, room");
            // Both extended length forms, with every byte intact.
            for length in [126, 300, 65_535, 65_536, 200_000] {
                let payload: Vec<u8> = (0..length).map(|index| (index * 7 % 251) as u8).collect();
                send(&mut socket, 2, true, &payload)?;
                assert_eq!(receive(&mut socket, length)?.0, payload, "{length} bytes");
            }
            // A ping is answered with its own payload and never reaches the room.
            send(&mut socket, 9, true, b"beat")?;
            send(&mut socket, 2, true, b"after")?;
            let (data, control) = receive(&mut socket, 5)?;
            assert_eq!((data.as_slice(), control.as_slice()), (b"after".as_slice(), [(10, b"beat".to_vec())].as_slice()));
            Ok(())
        })();
        closed.store(true, Ordering::Release);
        result
    }

    #[test]
    fn the_bridge_closes_cleanly_and_refuses_what_is_not_a_room_socket() -> Result<()> {
        let (room, endings) = echo_room()?;
        let (port, closed) = bridge(room)?;
        let result = (|| -> Result<()> {
            // A close frame ends the room connection, and the guest hears a normal close.
            let (mut socket, _) = upgrade(port, PATH)?;
            send(&mut socket, 2, true, b"bye")?;
            receive(&mut socket, 3)?;
            send(&mut socket, 8, true, &1000u16.to_be_bytes())?;
            assert_eq!(endings.recv_timeout(Duration::from_secs(5))?, b"bye");
            assert_eq!(read_frame(&mut socket)?, (8, 1000u16.to_be_bytes().to_vec()));
            // A frame over the limit is not buffered: the connection ends before its body.
            let (mut socket, _) = upgrade(port, PATH)?;
            let mut header = vec![0x82, 0xFF];
            header.extend_from_slice(&(64u64 << 20).to_be_bytes());
            socket.write_all(&header)?;
            assert_eq!(endings.recv_timeout(Duration::from_secs(5))?, b"");
            // Other paths and plain requests get a 404 and never reach the room.
            for request in [
                "GET /other HTTP/1.1\r\nUpgrade: websocket\r\nSec-WebSocket-Key: a2V5\r\n\r\n",
                "GET /dubline HTTP/1.1\r\nHost: bridge\r\n\r\n",
            ] {
                let mut socket = TcpStream::connect(("127.0.0.1", port))?;
                socket.write_all(request.as_bytes())?;
                let mut answer = String::new();
                socket.read_to_string(&mut answer)?;
                assert!(answer.starts_with("HTTP/1.1 404"), "{answer}");
            }
            // Endless headers are cut off.
            let mut socket = TcpStream::connect(("127.0.0.1", port))?;
            let _ = socket.write_all(&vec![b'a'; 20 * 1024]);
            let mut answer = Vec::new();
            let _ = socket.read_to_end(&mut answer);
            assert!(answer.is_empty());
            assert!(endings.try_recv().is_err(), "No other connection reached the room");
            Ok(())
        })();
        closed.store(true, Ordering::Release);
        result
    }

    /// A room that sends `frames` pieces of 1 KB, one every 50 ms, and only then ends.
    fn sending_room(frames: usize) -> Result<u16> {
        let listener = TcpListener::bind("127.0.0.1:0")?;
        let port = listener.local_addr()?.port();
        std::thread::spawn(move || {
            if let Ok((mut socket, _)) = listener.accept() {
                for _ in 0..frames {
                    if socket.write_all(&[5; 1024]).is_err() {
                        return;
                    }
                    std::thread::sleep(Duration::from_millis(50));
                }
            }
        });
        Ok(port)
    }

    #[cfg(windows)]
    #[test]
    fn a_long_download_outlasts_the_silence_of_the_guest() -> Result<()> {
        use std::os::windows::io::{AsRawSocket, FromRawSocket};
        const FRAMES: usize = 60;
        let room = sending_room(FRAMES)?;
        let listener = TcpListener::bind("127.0.0.1:0")?;
        let port = listener.local_addr()?.port();
        let opened = std::thread::spawn(move || upgrade(port, PATH));
        let (accepted, _) = listener.accept()?;
        // The very socket the bridge reads: a clone would keep a time limit of its own. The
        // bridge owns it and holds it open until the download below ends.
        let same = std::mem::ManuallyDrop::new(unsafe { TcpStream::from_raw_socket(accepted.as_raw_socket()) });
        std::thread::spawn(move || bridge_client(accepted, room));
        let (mut socket, head) = opened.join().expect("guest")?;
        assert!(head.starts_with("HTTP/1.1 101"), "{head}");
        // The bridge answers just before it replaces the ten seconds allowed for the headers.
        let deadline = Instant::now() + Duration::from_secs(5);
        let limit = loop {
            let limit = same.read_timeout()?;
            if limit != Some(Duration::from_secs(10)) {
                break limit;
            }
            ensure!(Instant::now() < deadline, "The bridge kept the time limit of the headers");
            std::thread::sleep(Duration::from_millis(5));
        };
        // The bridge's own limit for a silent guest, a hundred times shorter: the download
        // takes more than twice as long.
        if let Some(limit) = limit.filter(|limit| *limit > Duration::from_secs(20)) {
            same.set_read_timeout(Some(limit / 100))?;
        }
        // The new limit holds from the next frame of the guest on.
        send(&mut socket, 9, true, b"ping")?;
        let mut received = 0;
        while received < FRAMES * 1024 {
            match read_frame(&mut socket)? {
                (2, data) => received += data.len(),
                (8, _) => bail!("The bridge ended the download after {received} of {} bytes", FRAMES * 1024),
                // WinHTTP answers the pings of a bridge by itself.
                (9, data) => send(&mut socket, 10, true, &data)?,
                _ => {}
            }
        }
        Ok(())
    }

    /// A tunnel around a process that is not cloudflared.
    #[cfg(windows)]
    fn stand_in(started: Instant, status: Status) -> Result<(Tunnel, std::process::ChildStdout)> {
        use std::os::windows::process::CommandExt;
        // Runs for half a minute unless it is ended.
        let mut child = Command::new("ping")
            .args(["-n", "30", "127.0.0.1"])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .creation_flags(0x0800_0000)
            .spawn()?;
        let output = child.stdout.take().context("output")?;
        let job = Some(job::Job::of(&child)?);
        Ok((Tunnel { child, _job: job, started, status: Arc::new(Mutex::new(status)), closed: Arc::default() }, output))
    }

    #[cfg(windows)]
    #[test]
    fn dropping_a_tunnel_ends_its_process_and_its_bridge() -> Result<()> {
        let (tunnel, mut output) = stand_in(Instant::now(), Status::Connecting)?;
        let closed = tunnel.closed.clone();
        let dropped = Instant::now();
        drop(tunnel);
        // The pipe ends only when the process does.
        std::io::copy(&mut output, &mut std::io::sink())?;
        assert!(dropped.elapsed() < Duration::from_secs(10), "The process ran on for {:?}", dropped.elapsed());
        assert!(closed.load(Ordering::Acquire));
        Ok(())
    }

    /// Runs this test again in a process that starts a tunnel and ends without cleaning up. The
    /// tunnel's process holds the pipe of its output, which closes only when it ends too.
    #[cfg(windows)]
    #[test]
    fn the_tunnel_process_does_not_outlive_a_crash() -> Result<()> {
        use std::os::windows::process::CommandExt;
        const CHILD: &str = "DUBLINE_TEST_TUNNEL_CRASH";
        if std::env::var_os(CHILD).is_some() {
            let mut child = Command::new("ping")
                .args(["-n", "30", "127.0.0.1"])
                .stdin(Stdio::null())
                .stderr(Stdio::null())
                .creation_flags(0x0800_0000)
                .spawn()?;
            let _job = job::Job::of(&child)?;
            ensure!(child.try_wait()?.is_none(), "The stand-in ended by itself");
            std::process::exit(86);
        }
        let started = Instant::now();
        let output = Command::new(std::env::current_exe()?)
            .args(["--exact", "tunnel::tests::the_tunnel_process_does_not_outlive_a_crash", "--nocapture"])
            .env(CHILD, "1")
            .stdin(Stdio::null())
            .creation_flags(0x0800_0000)
            .output()?;
        assert_eq!(output.status.code(), Some(86), "{}", String::from_utf8_lossy(&output.stderr));
        assert!(started.elapsed() < Duration::from_secs(15), "The process ran on for {:?}", started.elapsed());
        Ok(())
    }

    #[cfg(windows)]
    #[test]
    fn only_a_ready_tunnel_has_an_invitation() -> Result<()> {
        let url = "https://quiet-river-1234.trycloudflare.com";
        let (tunnel, _output) = stand_in(Instant::now(), Status::Connecting)?;
        assert_eq!((tunnel.status(), tunnel.invitation("ab")), (Status::Connecting, None));
        *tunnel.status.lock().unwrap() = Status::Verifying;
        assert_eq!(tunnel.invitation("ab"), None);
        *tunnel.status.lock().unwrap() = Status::Ready(url.into());
        assert_eq!(tunnel.invitation("ab").as_deref(), Some("https://quiet-river-1234.trycloudflare.com/dubline#ab"));
        let long_ago = Instant::now().checked_sub(Duration::from_secs(31)).context("The computer just started")?;
        let (tunnel, _output) = stand_in(long_ago, Status::Connecting)?;
        assert_eq!(tunnel.invitation("ab"), None);
        assert!(matches!(tunnel.status(), Status::Failed(reason) if reason.contains("30 seconds")));
        Ok(())
    }

    /// Dubline looks for cloudflared next to its own executable. This test runs a copy of
    /// itself from a folder where that name belongs to a program that ends at once.
    #[cfg(windows)]
    #[test]
    fn a_tunnel_program_that_ends_at_once_is_reported() -> Result<()> {
        use std::os::windows::process::CommandExt;
        const CHILD: &str = "DUBLINE_TEST_TUNNEL_CHILD";
        let own = std::env::current_exe()?;
        if std::env::var_os(CHILD).is_some() {
            let folder = own.parent().context("folder")?;
            ensure!(cloudflared() == Some(folder.join("cloudflared.exe")), "Found another program");
            let tunnel = Tunnel::start(9)?;
            let started = Instant::now();
            while tunnel.status() == Status::Connecting {
                ensure!(started.elapsed() < Duration::from_secs(15), "Still connecting");
                std::thread::sleep(Duration::from_millis(10));
            }
            assert_eq!(tunnel.status(), Status::Failed("The Cloudflare tunnel stopped.".into()));
            assert_eq!(tunnel.invitation("ab"), None);
            return Ok(());
        }
        let folder = tempfile::tempdir_in(own.parent().context("folder")?)?;
        // The test executable knows none of cloudflared's options and exits with an error.
        for name in ["tests.exe", "cloudflared.exe"] {
            std::fs::hard_link(&own, folder.path().join(name))?;
        }
        let output = Command::new(folder.path().join("tests.exe"))
            .args(["--exact", "tunnel::tests::a_tunnel_program_that_ends_at_once_is_reported", "--nocapture"])
            .env(CHILD, "1")
            .stdin(Stdio::null())
            .creation_flags(0x0800_0000)
            .output()?;
        let text = String::from_utf8_lossy(&output.stdout);
        assert!(output.status.success() && text.contains("1 passed"), "{text}{}", String::from_utf8_lossy(&output.stderr));
        Ok(())
    }

    /// Answers one HTTP request with `answer` and returns the request.
    #[cfg(windows)]
    fn http(answer: &'static str) -> Result<(u16, std::thread::JoinHandle<String>)> {
        let listener = TcpListener::bind("127.0.0.1:0")?;
        let port = listener.local_addr()?.port();
        let serving = std::thread::spawn(move || {
            let mut request = Vec::new();
            if let Ok((mut socket, _)) = listener.accept() {
                let mut byte = [0];
                while !request.ends_with(b"\r\n\r\n") && socket.read(&mut byte).is_ok_and(|count| count == 1) {
                    request.push(byte[0]);
                }
                let _ = socket.write_all(answer.as_bytes());
            }
            String::from_utf8_lossy(&request).into_owned()
        });
        Ok((port, serving))
    }

    #[cfg(windows)]
    #[test]
    fn tunnel_addresses_are_read_and_refusals_are_named() -> Result<()> {
        // The port and path of the address are used; an address without a path asks for "/".
        for (path, asked) in [("/dubline", "GET /dubline HTTP/1.1"), ("", "GET / HTTP/1.1"), ("/a/b?c=d", "GET /a/b?c=d HTTP/1.1")] {
            let (port, serving) = http("HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")?;
            let error = WsStream::connect(&format!("http://127.0.0.1:{port}{path}")).err().context("Refused")?;
            assert!(format!("{error:#}").contains("HTTP 403"), "{error:#}");
            let request = serving.join().expect("server");
            assert_eq!(request.lines().next(), Some(asked));
            assert!(request.to_lowercase().contains(&format!("host: 127.0.0.1:{port}")), "{request}");
            assert!(request.to_lowercase().contains("upgrade: websocket"), "{request}");
        }
        for address in ["ftp://127.0.0.1/dubline", "127.0.0.1:80/dubline", "", "http://127.0.0.1:99999/dubline"] {
            assert!(WsStream::connect(address).is_err(), "{address}");
        }
        // Nothing listens there any more.
        let port = TcpListener::bind("127.0.0.1:0")?.local_addr()?.port();
        let started = Instant::now();
        assert!(WsStream::connect(&format!("http://127.0.0.1:{port}/dubline")).is_err());
        assert!(started.elapsed() < Duration::from_secs(12), "{:?}", started.elapsed());
        Ok(())
    }
}
