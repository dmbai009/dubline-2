use crate::{
    archive::{self, Asset, MANIFEST_LIMIT, Store},
    audio::RATE,
    editor::{self, Patch, SceneOp},
    free::{FreeOp, FreeRecording},
    media::decode::Resample,
    model::{Clip, Line, NoiseSetting, Quality, Scene, SourceMetadata, Take, nickname, timestamp_ms},
    relay,
};
use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use sha2::{Digest, Sha256};
use snow::{Builder, StatelessTransportState};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::io::{Read, Seek, Write};
use std::net::{SocketAddr, TcpListener, TcpStream, ToSocketAddrs};
use std::path::PathBuf;
use std::sync::{
    Arc, Mutex, TryLockError,
    atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
};
use std::time::{Duration, Instant, SystemTime};
use uuid::Uuid;

pub mod delta;
mod downloads;
mod error;
mod history;
mod recordings;
mod session;
mod state;
mod wav_frames;

pub use session::{Link, LinkEvent, Timing};
pub use error::Error;
pub use state::State;
pub(crate) use downloads::SyncProgress;
pub(crate) use recordings::UnverifiedRecording;
use state::{FAILURE_LIMIT, FAILURE_WINDOW, Peer, same_name};

const NOISE: &str = "Noise_NK_25519_ChaChaPoly_BLAKE2s";
/// Version 4 adds live sessions ([`Request::Open`]); version 3 guests keep polling.
/// Version 5 adds [`Edit::Redo`] and typed refusals ([`Response::Failed`]).
/// Version 6 adds Free scenes ([`Edit::Free`], [`Request::RecordClip`]); a room with a Free
/// scene admits guests of version 6 and newer only.
const PROTOCOL: u16 = 6;
const OLDEST_PROTOCOL: u16 = 3;
/// The first protocol that knows Free scenes.
pub(crate) const FREE_PROTOCOL: u16 = 6;
const CHUNK: usize = 60 * 1024;
/// Guests in a room, each with at most one live session.
const MAX_SESSIONS: usize = 24;
/// One-shot connections at a time: polls, edits, media and take transfers.
const MAX_BULK: usize = 24;
/// The largest uploaded take: a recorder's longest (215 s) of 16-bit mono at 192 kHz.
const MAX_TAKE_BYTES: u64 = 80 * 1024 * 1024;
/// Hosts up to 2.0.0-dev.14 take a quarter of [`MAX_TAKE_BYTES`] and
/// [`crate::free::MAX_RECORDING_BYTES`]: the same lengths at 48 kHz.
const EARLIER_LIMIT: u64 = 4;
/// Why a session ends when the scene does not fit a room message.
pub(crate) const TOO_LARGE: &str = "Room message too large";

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Snapshot {
    pub revision: u64,
    pub scene: Scene,
    pub participants: Vec<String>,
    #[serde(default)]
    pub moderators: BTreeSet<String>,
    pub chat: Vec<Message>,
    #[serde(default)]
    pub signals: Signals,
    /// Deleted lines of the room, restorable by moderators.
    #[serde(default)]
    pub trash: Vec<Line>,
    /// The host's Dubline version (`guestVersion`).
    #[serde(default)]
    pub version: String,
    /// The room's sessions (the host's scene library) and the open one.
    #[serde(default)]
    pub sessions: Vec<crate::workspace::Entry>,
    #[serde(default)]
    pub active_session: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Message {
    pub author: String,
    pub text: String,
    pub stamp: u64,
    /// Localization key of a room event; `text` keeps the English form.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub system: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub params: BTreeMap<String, String>,
}

/// Room-wide playback signals: host pauses and watch-together screenings.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Signals {
    pub pause: u64,
    pub pause_by: String,
    pub watch: Option<Watch>,
    /// Participant → line they are recording right now.
    #[serde(default)]
    pub recording: BTreeMap<String, u64>,
    /// Participant → where they record in a Free scene right now (protocol 6).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub free_recording: BTreeMap<String, FreeRecording>,
    /// Retake requests addressed to line owners.
    #[serde(default)]
    pub notices: Vec<Notice>,
    /// Devices removed from the room by the host.
    #[serde(default)]
    pub banned: usize,
    /// Guests' ping and download progress as of this revision; current values travel
    /// with every poll answer ([`PollAnswer::peers`], [`Host::peers`]).
    #[serde(default)]
    pub peers: BTreeMap<String, PeerStatus>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Notice {
    pub serial: u64,
    pub to: String,
    pub line: u64,
    pub by: String,
    pub comment: String,
}

/// A watch-together screening. Clients start `position` at `at` (epoch milliseconds).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Watch {
    pub serial: u64,
    pub playing: bool,
    pub position: f64,
    pub rate: f64,
    pub at: u64,
    pub by: String,
}

/// Countdown before a watch-together screening starts, as in the original.
pub const WATCH_COUNTDOWN_MS: u64 = 3_000;
const WATCH_RATES: [f64; 6] = [1.0, 1.25, 1.5, 2.0, 3.0, 4.0];

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum Edit {
    ClaimRole { role: String, release: bool },
    ClaimLine { id: u64, release: bool },
    UpdateLine { expected: Line, line: Line },
    PatchLines(Vec<Patch>),
    UndoCaptionEdit,
    SetEditMode(bool),
    ProtectTimings(bool),
    ActorAudio { noise: NoiseSetting, delay: f64 },
    SetModerator { participant: String, enabled: bool },
    DisconnectParticipant(String),
    Chat(String),
    RandomCast,
    ResetClaims,
    ForcePause,
    WatchStart { position: f64, rate: f64 },
    WatchSync { playing: bool, position: f64, rate: f64 },
    WatchStop,
    Scene(SceneOp),
    /// Tells the room which line the author is recording (`None` when stopped).
    Recording(Option<u64>),
    /// Changes the author's nickname, keeping claims and settings.
    Rename(String),
    UnbanAll,
    /// Room Blind Mode: participants hear only their own takes until a reveal.
    BlindMode(bool),
    /// Keeps the author's own new takes hidden even without room Blind Mode.
    BlindPreference(bool),
    /// Reveals every take to everyone.
    RevealTakes,
    /// Several `UpdateLine` changes at once (effects applied to a selection), all or nothing.
    UpdateLines(Vec<(Line, Line)>),
    /// Redoes the author's latest undone step (protocol 5).
    Redo,
    // The host's own edits: guests never send these.
    SetTitle(String),
    /// Sets the background audio and its source details; `None` goes back to the scene's own.
    SetBacking(Option<(String, SourceMetadata)>),
    /// Adds subtitle lines with new identifiers.
    ImportLines(Vec<Line>),
    /// Installs a take recorded by the host, unless the line's active take changed since `previous`.
    InstallTake { line: u64, previous: Option<String>, take: Box<Take> },
    /// A change to a Free scene (protocol 6); see [`crate::free`].
    Free(FreeOp),
}

impl Edit {
    /// Whether the edit changes the scene and becomes an undo step of its author. A
    /// participant's own settings (name, hidden takes, microphone delay) are not undone.
    fn undoable(&self) -> bool {
        if let Edit::Free(op) = self {
            return op.undoable();
        }
        !matches!(
            self,
            Edit::Recording(_)
                | Edit::Rename(_)
                | Edit::BlindPreference(_)
                | Edit::ActorAudio { .. }
                | Edit::Chat(_)
                | Edit::ForcePause
                | Edit::WatchStart { .. }
                | Edit::WatchSync { .. }
                | Edit::WatchStop
                | Edit::SetModerator { .. }
                | Edit::DisconnectParticipant(_)
                | Edit::UnbanAll
                | Edit::UndoCaptionEdit
                | Edit::Redo
        )
    }

    /// Whether the takes and clips a guest sends along describe themselves within bounds.
    fn modest(&self) -> bool {
        let line = |line: &Line| std::iter::once(&line.take).chain(&line.take_history).all(modest_take);
        match self {
            Edit::UpdateLine { line: next, .. } => line(next),
            Edit::UpdateLines(changes) => changes.iter().all(|(_, next)| line(next)),
            Edit::Free(FreeOp::InstallClip(clip)) => modest_quality(clip.quality.as_ref()),
            Edit::Free(FreeOp::PasteClips(clips)) => clips.iter().all(|clip| modest_quality(clip.quality.as_ref())),
            _ => true,
        }
    }
}

/// The scene travels whole to everyone who joins: what a participant writes about a
/// recording must not make it too large for a room message.
fn modest_quality(quality: Option<&Quality>) -> bool {
    quality.is_none_or(|quality| quality.warnings.len() <= 32 && quality.warnings.iter().all(|warning| warning.len() <= 64))
}

fn modest_take(take: &Take) -> bool {
    take.upload_id.as_ref().is_none_or(|id| id.len() <= 64)
        && take.excluded_role_effect_ids.len() <= 256
        && take.excluded_role_effect_ids.iter().all(|id| id.len() <= 80)
        && modest_quality(take.quality.as_ref())
}

/// Longest name a guest gives its device or an operation; the host remembers both.
const MAX_NAME: usize = 128;

/// Refuses an edit of a guest that would make the host keep more than an edit needs.
fn check_edit(edit: &Edit, operation: Option<&str>) -> Result<()> {
    ensure!(operation.is_none_or(|id| id.len() <= MAX_NAME) && edit.modest(), "Invalid edit");
    Ok(())
}

/// A missing target denotes a legacy client. An explicit target with no id
/// addresses the initial, unnamed scene only.
#[derive(Clone, Debug, Serialize, Deserialize)]
struct Target {
    id: Option<String>,
}

impl Target {
    fn check(state: &State, target: Option<&Self>) -> Result<()> {
        ensure!(target.is_none_or(|target| target.id == state.active_session), Error::SceneChanged);
        Ok(())
    }
}

#[derive(Debug, Serialize, Deserialize)]
enum Request {
    Join {
        version: u16,
        code: String,
        author: String,
        #[serde(default)]
        device: String,
        #[serde(default)]
        include_scene: bool,
    },
    Poll {
        token: String,
        revision: u64,
        /// Round trip of the previous poll in milliseconds.
        #[serde(default)]
        ping: Option<u32>,
        /// Media download progress in percent while the guest fetches assets.
        #[serde(default)]
        activity: Option<u8>,
        #[serde(default)]
        presence: Option<Presence>,
        /// This guest's peer server and media, sent when they change.
        #[serde(default)]
        peer: Option<PeerInfo>,
    },
    /// Asks which participants can serve a room file, with its size and hash.
    Locate {
        token: String,
        asset: String,
        /// Whether the guest fetches from other participants; guests before this field did.
        #[serde(default = "fetches_from_peers")]
        peers: bool,
    },
    /// Hashes of already cached recordings. Only sent to hosts advertising this feature.
    RecordingInfo { token: String, names: Vec<String> },
    /// Cheap lengths for progress reporting. No file contents are read here.
    Sizes { token: String, names: Vec<String> },
    Leave {
        token: String,
    },
    Edit {
        token: String,
        #[serde(default)]
        target: Option<Target>,
        edit: Box<Edit>,
        /// Identifies the operation so that a replay after a lost answer applies once.
        #[serde(default)]
        operation: Option<String>,
    },
    Download {
        token: String,
        asset: String,
        #[serde(default)]
        offset: u64,
        /// An older host ignores this and sends the original framing.
        #[serde(default)]
        wav_deflate: bool,
    },
    Record {
        token: String,
        #[serde(default)]
        target: Option<Target>,
        line: u64,
        previous: Option<String>,
        take: Box<Take>,
        asset: Asset,
    },
    /// Uploads a Free recording and places it as `clip` (protocol 6). `clip.asset` names
    /// the guest's file; the host stores it under a name of its own.
    RecordClip {
        token: String,
        #[serde(default)]
        target: Option<Target>,
        clip: Box<Clip>,
        asset: Asset,
    },
    /// Turns this connection into a live session ([`session`]). `epoch` and `revision` say
    /// what the guest already holds, so that a reconnect resumes with the missed updates.
    Open {
        token: String,
        epoch: u64,
        revision: u64,
    },
}

/// Guests that do not say whether they fetch from other participants always did.
fn fetches_from_peers() -> bool {
    true
}

#[derive(Debug, Serialize, Deserialize)]
enum Response {
    /// A refusal, as text only: for guests before protocol 5.
    Error(String),
    /// A refusal with its reason (protocol 5).
    Failed {
        message: String,
        error: Error,
    },
    Joined(String),
    JoinedScene { token: String, scene: Option<String>, #[serde(default)] recording_info: bool, #[serde(default)] sizes: bool },
    Recordings(Vec<Option<Asset>>),
    Sizes(Vec<u64>),
    Snapshot(Option<Box<Snapshot>>),
    /// A poll answer with the host clock, used to synchronize watch-together.
    Polled {
        snapshot: Option<Box<Snapshot>>,
        time: u64,
        /// Other participants' presence; it never changes the revision.
        #[serde(default)]
        presence: Vec<(String, Presence)>,
        /// Guests' ping and download progress, also outside the revision.
        #[serde(default)]
        peers: BTreeMap<String, PeerStatus>,
    },
    Asset(Asset),
    Resumed { asset: Asset, offset: u64 },
    /// Independent frames. Offsets and hashes always refer to original WAV bytes.
    WavDeflate { asset: Asset, offset: u64 },
    Located {
        asset: Asset,
        peers: Vec<PeerHint>,
    },
    Ready,
    Ok,
    /// The connection is a live session from now on.
    Opened {
        epoch: u64,
    },
}

/// Reaches a connection from outside the threads that read and write it.
#[derive(Clone)]
enum Control {
    Tcp(Arc<TcpStream>),
    /// A tunnel connection: it ends when both halves are dropped.
    Detached,
}

impl Control {
    /// Ends the connection, waking a thread blocked reading it.
    fn abort(&self) {
        if let Self::Tcp(socket) = self {
            let _ = socket.shutdown(std::net::Shutdown::Both);
        }
    }

    /// Ends the sending direction once everything written has gone out.
    fn finish(&self) {
        if let Self::Tcp(socket) = self {
            let _ = socket.shutdown(std::net::Shutdown::Write);
        }
    }

    fn set_read_timeout(&self, timeout: Duration) {
        if let Self::Tcp(socket) = self {
            let _ = socket.set_read_timeout(Some(timeout));
        }
    }
}

/// How long a new connection has to finish its handshake and send its first request.
const FIRST_REQUEST_DEADLINE: Duration = Duration::from_secs(3);
/// Connections at a time from one other computer. Relays and tunnels bring every guest
/// from this computer, so loopback connections are limited only in total.
const MAX_PER_ADDRESS: usize = 8;

/// Admits incoming connections so that idle ones cannot keep others out: each has
/// [`FIRST_REQUEST_DEADLINE`] to send its first request, one remote computer holds at most
/// `per_address` of them, and when all `limit` places are taken the oldest connection still
/// waiting for its first request gives up its place.
pub(crate) struct Gate {
    limit: usize,
    per_address: usize,
    state: Mutex<GateState>,
}

#[derive(Default)]
struct GateState {
    serial: u64,
    total: usize,
    by_address: std::collections::HashMap<std::net::IpAddr, usize>,
    /// Connections without a first request yet, oldest first, to end when they idle.
    waiting: std::collections::VecDeque<(u64, Instant, Option<std::net::IpAddr>, TcpStream)>,
    /// Connections already ended for idling, whose places were given back.
    ended: BTreeSet<u64>,
}

impl GateState {
    fn give_back(&mut self, address: Option<std::net::IpAddr>) {
        self.total = self.total.saturating_sub(1);
        if let Some(address) = address
            && let Some(count) = self.by_address.get_mut(&address)
        {
            *count -= 1;
            if *count == 0 {
                self.by_address.remove(&address);
            }
        }
    }

    /// Ends the oldest connection still waiting for its first request.
    fn end_oldest(&mut self) -> bool {
        let Some((serial, _, address, socket)) = self.waiting.pop_front() else { return false };
        let _ = socket.shutdown(std::net::Shutdown::Both);
        self.ended.insert(serial);
        self.give_back(address);
        true
    }
}

/// A connection's place at a [`Gate`], given back when it is dropped.
pub(crate) struct Ticket {
    gate: Arc<Gate>,
    serial: u64,
    address: Option<std::net::IpAddr>,
}

impl Gate {
    pub(crate) fn new(limit: usize, per_address: usize) -> Arc<Self> {
        Arc::new(Self { limit, per_address, state: Mutex::new(GateState::default()) })
    }

    /// Ends connections that did not send their first request in time.
    pub(crate) fn expire(&self) {
        let mut state = lock(&self.state);
        while state.waiting.front().is_some_and(|(_, since, _, _)| since.elapsed() >= FIRST_REQUEST_DEADLINE) {
            state.end_oldest();
        }
    }

    /// Lets `socket` from `remote` in, or refuses it (`None`).
    pub(crate) fn admit(self: &Arc<Self>, socket: &TcpStream, remote: std::net::IpAddr) -> Option<Ticket> {
        self.expire();
        let watch = socket.try_clone().ok()?;
        let mut state = lock(&self.state);
        let address = (!remote.is_loopback()).then_some(remote);
        if address.is_some_and(|address| state.by_address.get(&address).is_some_and(|count| *count >= self.per_address)) {
            return None;
        }
        if state.total >= self.limit && !state.end_oldest() {
            return None;
        }
        state.serial += 1;
        let serial = state.serial;
        state.total += 1;
        if let Some(address) = address {
            *state.by_address.entry(address).or_default() += 1;
        }
        state.waiting.push_back((serial, Instant::now(), address, watch));
        Some(Ticket { gate: self.clone(), serial, address })
    }

    #[cfg(test)]
    fn admitted(&self) -> usize {
        lock(&self.state).total
    }
}

impl Ticket {
    /// The first request arrived: the connection no longer idles.
    pub(crate) fn started(&self) {
        lock(&self.gate.state).waiting.retain(|(serial, ..)| *serial != self.serial);
    }
}

impl Drop for Ticket {
    fn drop(&mut self) {
        let mut state = lock(&self.gate.state);
        state.waiting.retain(|(serial, ..)| *serial != self.serial);
        if !state.ended.remove(&self.serial) {
            state.give_back(self.address);
        }
    }
}

/// A socket its reader, its writer and its [`Control`] use together. On Windows a clone has
/// timeouts of its own, so a later change would not reach the reader of a cloned socket.
struct Shared(Arc<TcpStream>);

impl Read for Shared {
    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        (&*self.0).read(buffer)
    }
}

impl Write for Shared {
    fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
        (&*self.0).write(data)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        (&*self.0).flush()
    }
}

/// The receiving half of an encrypted room connection. Each direction counts its own
/// nonces, so one thread can receive while another sends.
struct WireReader {
    socket: Box<dyn Read + Send>,
    noise: Arc<StatelessTransportState>,
    nonce: u64,
    encrypted: Vec<u8>,
    plain: Vec<u8>,
}

/// The sending half of an encrypted room connection.
struct WireWriter {
    socket: Box<dyn Write + Send>,
    noise: Arc<StatelessTransportState>,
    nonce: u64,
    encrypted: Vec<u8>,
}

/// An encrypted room connection: a Noise session over TCP or a tunnel.
struct Wire {
    reader: WireReader,
    writer: WireWriter,
    control: Control,
}

fn recv_frame(socket: &mut dyn Read, buf: &mut Vec<u8>) -> Result<()> {
    let mut length = [0u8; 2];
    socket.read_exact(&mut length)?;
    let length = usize::from(u16::from_be_bytes(length));
    ensure!(length > 0, "Empty room packet");
    buf.resize(length, 0);
    socket.read_exact(buf)?;
    Ok(())
}

fn send_frame(socket: &mut dyn Write, bytes: &[u8]) -> Result<()> {
    let mut frame = Vec::with_capacity(bytes.len() + 2);
    frame.extend_from_slice(&u16::try_from(bytes.len())?.to_be_bytes());
    frame.extend_from_slice(bytes);
    socket.write_all(&frame)?;
    Ok(())
}

/// How long a room connection waits for the other side before it gives up.
const ROOM_TIMEOUT: Duration = Duration::from_secs(8);
/// How long a guest waits for another participant to start sending a file.
const PEER_ANSWER: Duration = Duration::from_secs(2);
/// The least another participant has to send in this time; the host is asked instead of a
/// slower one.
const PEER_PACE: (Duration, u64) = (Duration::from_secs(20), 512 * 1024);

/// The largest room message, a snapshot with its manifest.
const MESSAGE_LIMIT: u64 = MANIFEST_LIMIT + 1024 * 1024;

impl Wire {
    fn connect(socket: TcpStream, key: &[u8], host: bool) -> Result<Self> {
        Self::connect_within(socket, key, host, ROOM_TIMEOUT)
    }

    /// Connects, waiting at most `patience` for each read until the caller changes it.
    fn connect_within(socket: TcpStream, key: &[u8], host: bool, patience: Duration) -> Result<Self> {
        // On Windows an accepted socket inherits the listener's non-blocking mode.
        socket.set_nonblocking(false)?;
        socket
            .set_read_timeout(Some(patience))
            .context("Setting the room read timeout")?;
        socket
            .set_write_timeout(Some(ROOM_TIMEOUT))
            .context("Setting the room write timeout")?;
        socket
            .set_nodelay(true)
            .context("Configuring the room socket")?;
        let socket = Arc::new(socket);
        Self::over(Box::new(Shared(socket.clone())), Box::new(Shared(socket.clone())), Control::Tcp(socket), key, host)
    }

    /// Runs the Noise handshake over any pair of byte stream halves.
    fn over(
        mut reader: Box<dyn Read + Send>,
        mut writer: Box<dyn Write + Send>,
        control: Control,
        key: &[u8],
        host: bool,
    ) -> Result<Self> {
        let builder = Builder::new(NOISE.parse()?).prologue(b"Dubline native room v2")?;
        let mut handshake = if host {
            builder.local_private_key(key)?.build_responder()?
        } else {
            builder.remote_public_key(key)?.build_initiator()?
        };
        let mut incoming = Vec::new();
        let mut out = vec![0; u16::MAX as usize];
        let mut scratch = vec![0; u16::MAX as usize];
        if !host {
            let count = handshake.write_message(&[], &mut out)?;
            send_frame(&mut *writer, &out[..count]).context("Sending the host handshake request")?;
        }
        recv_frame(&mut *reader, &mut incoming).context("Receiving the room handshake")?;
        handshake.read_message(&incoming, &mut scratch)?;
        if host {
            let count = handshake.write_message(&[], &mut out)?;
            send_frame(&mut *writer, &out[..count])?;
        }
        let noise = Arc::new(handshake.into_stateless_transport_mode()?);
        Ok(Self {
            reader: WireReader { socket: reader, noise: noise.clone(), nonce: 0, encrypted: incoming, plain: scratch },
            writer: WireWriter { socket: writer, noise, nonce: 0, encrypted: out },
            control,
        })
    }

    /// The two halves, to receive on one thread while sending on another.
    fn split(self) -> (WireReader, WireWriter, Control) {
        (self.reader, self.writer, self.control)
    }

    fn send<T: Serialize>(&mut self, data: &T) -> Result<()> {
        self.writer.send(data)
    }

    fn receive<T: DeserializeOwned>(&mut self, limit: u64) -> Result<T> {
        self.reader.receive(limit)
    }

    fn response(&mut self) -> Result<Response> {
        self.reader.response()
    }

    fn send_file(&mut self, file: impl Read, size: u64) -> Result<()> {
        self.writer.send_file(file, size)
    }

    fn receive_file(&mut self, target: &mut impl Write, asset: &Asset) -> Result<()> {
        self.reader.receive_file(target, asset)
    }
}

impl WireWriter {
    fn write(&mut self, raw: &[u8]) -> Result<()> {
        self.encrypted.resize(u16::MAX as usize, 0);
        let count = self.noise.write_message(self.nonce, raw, &mut self.encrypted)?;
        self.nonce += 1;
        send_frame(&mut *self.socket, &self.encrypted[..count])
    }

    /// Sends one message that is already encoded.
    fn send_bytes(&mut self, data: &[u8]) -> Result<()> {
        ensure!(data.len() as u64 <= MESSAGE_LIMIT, TOO_LARGE);
        self.write(&(data.len() as u32).to_be_bytes())?;
        for chunk in data.chunks(CHUNK) {
            self.write(chunk)?;
        }
        Ok(())
    }

    fn send<T: Serialize>(&mut self, data: &T) -> Result<()> {
        self.send_bytes(&serde_json::to_vec(data)?)
    }

    fn send_file(&mut self, file: impl Read, size: u64) -> Result<()> {
        self.send_framed(file, size, false)
    }

    fn send_framed(&mut self, mut file: impl Read, size: u64, compressed: bool) -> Result<()> {
        let mut block = vec![0; CHUNK];
        let mut remaining = size;
        let mut encoder = compressed.then(wav_frames::Encoder::new);
        while remaining > 0 {
            let started = Instant::now();
            let count = remaining.min(CHUNK as u64) as usize;
            file.read_exact(&mut block[..count])?;
            let raw = &block[..count];
            let payload = match &mut encoder {
                Some(codec) => codec.encode(raw),
                None => raw,
            };
            self.write(payload)?;
            remaining -= count as u64;
            throttle_upload(started, payload.len());
        }
        Ok(())
    }
}

#[derive(Default)]
struct PartialFile {
    done: u64,
    hash: Sha256,
    source: Option<Asset>,
}

impl WireReader {
    fn read(&mut self) -> Result<&[u8]> {
        recv_frame(&mut *self.socket, &mut self.encrypted)?;
        self.plain.resize(u16::MAX as usize, 0);
        let count = self.noise.read_message(self.nonce, &self.encrypted, &mut self.plain)?;
        self.nonce += 1;
        Ok(&self.plain[..count])
    }

    fn receive_bytes(&mut self, limit: u64) -> Result<Vec<u8>> {
        let length = u32::from_be_bytes(self.read()?.try_into()?) as u64;
        ensure!(
            (1..=limit).contains(&length),
            "Room message exceeds its limit"
        );
        let mut data = Vec::with_capacity(length as usize);
        while data.len() < length as usize {
            let chunk = self.read()?;
            ensure!(
                !chunk.is_empty() && data.len() + chunk.len() <= length as usize,
                "Invalid room message length"
            );
            data.extend_from_slice(chunk);
        }
        Ok(data)
    }

    fn receive<T: DeserializeOwned>(&mut self, limit: u64) -> Result<T> {
        Ok(serde_json::from_slice(&self.receive_bytes(limit)?)?)
    }

    fn response(&mut self) -> Result<Response> {
        match self.receive(MESSAGE_LIMIT)? {
            Response::Error(message) => Err(Error::from_text(&message).into()),
            Response::Failed { error, .. } => Err(error.received().into()),
            response => Ok(response),
        }
    }

    fn receive_file(&mut self, target: &mut impl Write, asset: &Asset) -> Result<()> {
        self.receive_remaining(target, asset, &mut PartialFile::default(), &|_| Ok(()))
    }

    fn receive_remaining(&mut self, target: &mut impl Write, asset: &Asset, partial: &mut PartialFile, progress: &dyn Fn(u64) -> Result<()>) -> Result<()> {
        self.receive_framed(target, asset, partial, false, &|done, _| progress(done))
    }

    fn receive_framed(&mut self, target: &mut impl Write, asset: &Asset, partial: &mut PartialFile,
        compressed: bool, progress: &dyn Fn(u64, u64) -> Result<()>) -> Result<()> {
        ensure!(
            archive::valid_asset(asset) && partial.done <= asset.size,
            "Invalid room asset description"
        );
        let mut decoder = compressed.then(wav_frames::Decoder::new);
        while partial.done < asset.size {
            let payload = self.read()?;
            let chunk = match &mut decoder {
                Some(codec) => codec.decode(payload, (asset.size - partial.done).min(CHUNK as u64) as usize)?,
                None => payload,
            };
            ensure!(
                !chunk.is_empty() && chunk.len() as u64 <= asset.size - partial.done,
                "Invalid room asset length"
            );
            target.write_all(chunk).map_err(std::io::Error::other)?;
            partial.hash.update(chunk);
            partial.done += chunk.len() as u64;
            progress(partial.done, payload.len() as u64)?;
        }
        ensure!(
            hex::encode(partial.hash.clone().finalize()) == asset.sha256,
            "Media hash mismatch"
        );
        Ok(())
    }
}

/// Connection quality a guest reports to the host.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct PeerStatus {
    pub ping: Option<u32>,
    pub activity: Option<u8>,
}

/// Where a participant is working: selected lines and the timeline pointer (Edit mode).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Presence {
    #[serde(default)]
    pub selection: Vec<u64>,
    #[serde(default)]
    pub cursor: Option<Cursor>,
    /// Lines whose text, timing or role this participant is changing (an edit lease).
    #[serde(default)]
    pub editing: Vec<u64>,
    /// Free clips this participant is changing (an edit lease, protocol 6).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub clips: Vec<String>,
    /// Why this participant's changes may be missing from a saved snapshot
    /// (`snapshot.reason.*`: recording, pending, draft, gesture or upload).
    #[serde(default)]
    pub busy: Option<String>,
}

/// A timeline pointer: time, row (`role`, `track` (a Free track id), `audio` or `ruler`)
/// and the height within it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Cursor {
    pub time: f64,
    pub row_type: String,
    pub row_key: String,
    pub y: f32,
}

impl Presence {
    fn valid(&self, scene: &Scene) -> bool {
        self.selection.len() <= 2_000
            && self.editing.len() <= 2_000
            && self.clips.len() <= 2_000
            && self.clips.iter().all(|id| id.len() <= 64)
            && self.busy.as_deref().is_none_or(|reason| ["recording", "pending", "draft", "gesture", "upload"].contains(&reason))
            && self.cursor.as_ref().is_none_or(|cursor| {
                (0.0..=43_200.0).contains(&cursor.time)
                    && (0.0..=1.0).contains(&cursor.y)
                    && match cursor.row_type.as_str() {
                        "role" => editor::track_order(scene).contains(&cursor.row_key),
                        "track" => crate::free::track(scene, &cursor.row_key).is_some(),
                        "audio" => ["original", "backing", "dub"].contains(&cursor.row_key.as_str()),
                        "ruler" => cursor.row_key == "ruler",
                        _ => false,
                    }
            })
    }
}

/// Upload speed limit for media and takes sent from this app, in bytes per second (0: none).
static UPLOAD_LIMIT: AtomicU64 = AtomicU64::new(0);
static NEXT_UPLOAD: Mutex<Option<Instant>> = Mutex::new(None);

/// Reserve each frame against the app-wide rate. Parallel connections share the
/// budget. Never sleep under the lock or charge bytes sent before a limit change.
fn throttle_upload(started: Instant, count: usize) {
    let limit = UPLOAD_LIMIT.load(Ordering::Relaxed);
    if limit == 0 { return; }
    let due = {
        let mut next = lock(&NEXT_UPLOAD);
        if UPLOAD_LIMIT.load(Ordering::Relaxed) != limit { return; }
        let due = next.unwrap_or(started).max(started) + Duration::from_secs_f64(count as f64 / limit as f64);
        *next = Some(due);
        due
    };
    while UPLOAD_LIMIT.load(Ordering::Relaxed) == limit {
        let Some(wait) = due.checked_duration_since(Instant::now()) else { break };
        std::thread::sleep(wait.min(Duration::from_millis(50)));
    }
}

/// Sets the upload speed limit in megabytes per second (0 removes it).
pub fn set_upload_limit(megabytes: u32) {
    let mut next = lock(&NEXT_UPLOAD);
    let limit = u64::from(megabytes) * 1024 * 1024;
    if UPLOAD_LIMIT.swap(limit, Ordering::Relaxed) != limit { *next = None; }
}

/// What a guest offers to other guests: its peer server and the room media it holds.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct PeerInfo {
    pub port: u16,
    pub key: String,
    pub have: Vec<String>,
}

impl PeerInfo {
    /// Takes back an earlier offer: no server, nothing to share. Hosts of every
    /// protocol keep it in place of the offer and name nobody for it.
    pub fn withdrawn() -> Self {
        Self { port: 0, key: "0".repeat(64), have: Vec::new() }
    }
}

/// Where another participant serves a file (`p2p_find`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PeerHint {
    pub name: String,
    pub address: String,
    pub key: String,
}

/// Peers are forgotten when they stop reporting.
const PEER_TTL: Duration = Duration::from_secs(60);

#[derive(Debug, Serialize, Deserialize)]
enum PeerRequest {
    Fetch { asset: String },
}

/// How the host refuses a request of a guest that joined with `protocol`.
fn refusal(error: &anyhow::Error, protocol: u16) -> Response {
    let message = format!("{error:#}");
    if protocol < 5 {
        return Response::Error(message);
    }
    let error = Error::find(error).cloned().unwrap_or_else(|| Error::Other(message.clone())).for_protocol(protocol);
    Response::Failed { message, error }
}

impl Request {
    /// The room protocol of the guest asking (0 when the host does not know it).
    fn protocol(&self, state: &Mutex<State>) -> u16 {
        let token = match self {
            Request::Join { version, .. } => return *version,
            Request::Poll { token, .. }
            | Request::Locate { token, .. }
            | Request::RecordingInfo { token, .. }
            | Request::Sizes { token, .. }
            | Request::Leave { token }
            | Request::Edit { token, .. }
            | Request::Download { token, .. }
            | Request::Record { token, .. }
            | Request::RecordClip { token, .. }
            | Request::Open { token, .. } => token,
        };
        lock(state).clients.get(token).map_or(0, |peer| peer.protocol)
    }
}

/// Locks room state even after a connection thread panicked while holding it: one failed
/// request must not take the whole room (and the host's window) down with it.
fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Size, last change and creation of a file: another file, or other contents, differ in one.
type Stamp = (u64, SystemTime, Option<SystemTime>);

/// How coarse file times are at most: writes closer together can carry the same time.
const FILE_CLOCK: Duration = Duration::from_millis(20);
/// How long a request waits for a file another one is reading. Longer than any guest waits
/// for the answer, so that requests nobody waits for any more do not pile up.
const READING: Duration = Duration::from_secs(20);

/// Size and hash of a stored file. Reading a video of several gigabytes takes longer than a
/// guest waits for an answer, so each file is read once and again only after it changed;
/// whoever asks meanwhile waits for that one reading.
fn describe_once(store: &Store, name: &str) -> Result<Asset> {
    type Known = Arc<Mutex<Option<(Stamp, Asset)>>>;
    static KNOWN: Mutex<BTreeMap<PathBuf, Known>> = Mutex::new(BTreeMap::new());
    let path = store.path(name)?;
    let stamp = || -> Result<Stamp> {
        let file = std::fs::metadata(&path).with_context(|| format!("Missing asset {name}"))?;
        Ok((file.len(), file.modified()?, file.created().ok()))
    };
    let known = lock(&KNOWN).entry(path.clone()).or_default().clone();
    let asked = Instant::now();
    let mut known = loop {
        match known.try_lock() {
            Ok(known) => break known,
            Err(TryLockError::Poisoned(known)) => break known.into_inner(),
            Err(TryLockError::WouldBlock) => {
                ensure!(asked.elapsed() < READING, "{name} is still being read");
                std::thread::sleep(Duration::from_millis(5));
            }
        }
    };
    let mut now = stamp()?;
    if let Some((then, asset)) = &*known
        && *then == now
    {
        return Ok(asset.clone());
    }
    let settled = |stamp: &Stamp| SystemTime::now().duration_since(stamp.1).is_ok_and(|age| age >= FILE_CLOCK);
    if !settled(&now) {
        std::thread::sleep(FILE_CLOCK);
        now = stamp()?;
    }
    let settled = settled(&now);
    let asset = store.describe(name)?;
    *known = (settled && stamp()? == now).then(|| (now, asset.clone()));
    Ok(asset)
}

/// Writes the room's scene and trash to disk; a guest's take is acknowledged only after it.
pub type Saver = Arc<dyn Fn(&Scene, &[Line]) -> Result<()> + Send + Sync>;

/// The secret parts of an invitation, kept so that a restarted room keeps its invitation.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Identity {
    pub private_key: String,
    pub public_key: String,
    pub code: String,
}

pub struct Host {
    state: Arc<Mutex<State>>,
    /// Where room media lives; replaced when the project storage folder moves.
    store: Arc<Mutex<Store>>,
    closed: Arc<AtomicBool>,
    /// Live sessions and the updates published to them.
    hub: Arc<session::Hub>,
    pub port: u16,
    pub public_key: String,
    pub code: String,
    identity: Identity,
}

impl Host {
    pub fn start(port: u16, author: String, scene: Scene, store: Store) -> Result<Self> {
        Self::start_with(port, author, scene, Vec::new(), store)
    }

    /// Opens a room that also carries the scene's trash.
    pub fn start_with(port: u16, author: String, scene: Scene, trash: Vec<Line>, store: Store) -> Result<Self> {
        Self::start_as(port, author, scene, trash, store, None)
    }

    /// Opens a room with a known invitation (`identity`), or a new one.
    pub fn start_as(
        port: u16,
        author: String,
        scene: Scene,
        trash: Vec<Line>,
        store: Store,
        identity: Option<&Identity>,
    ) -> Result<Self> {
        Self::start_document(port, author, scene, trash, store, identity, None)
    }

    /// A returning guest can reconnect as soon as the listener starts. Bind the
    /// document before the first request can read it or upload a take.
    pub(crate) fn start_document(
        port: u16,
        author: String,
        scene: Scene,
        trash: Vec<Line>,
        store: Store,
        identity: Option<&Identity>,
        document: Option<(String, Saver)>,
    ) -> Result<Self> {
        let author = author.trim().to_owned();
        ensure!(
            nickname(&author),
            "Enter a nickname from 1 to 16 characters"
        );
        scene.validate()?;
        // Another program (or a second Dubline) may hold the usual port: any free one works for
        // Cloudflare and relays, and invitations always carry the actual port.
        let server = match TcpListener::bind(("0.0.0.0", port)) {
            Err(error) if port != 0 && error.kind() == std::io::ErrorKind::AddrInUse => TcpListener::bind(("0.0.0.0", 0)),
            result => result,
        }
        .context("Could not listen on the requested port")?;
        server.set_nonblocking(true)?;
        let port = server.local_addr()?.port();
        let known = identity.and_then(|identity| {
            let private = hex::decode(&identity.private_key).ok().filter(|key| key.len() == 32)?;
            let public = hex::decode(&identity.public_key).ok().filter(|key| key.len() == 32)?;
            let code = identity.code.clone();
            (code.len() == 12 && code.bytes().all(|byte| byte.is_ascii_hexdigit())).then_some((private, public, code))
        });
        let (private_key, public_key, code) = match known {
            Some((private, public, code)) => (private, hex::encode(public), code),
            None => {
                let keys = Builder::new(NOISE.parse()?).generate_keypair()?;
                (keys.private, hex::encode(keys.public), Uuid::new_v4().simple().to_string()[..12].to_owned())
            }
        };
        let identity = Identity { private_key: hex::encode(&private_key), public_key: public_key.clone(), code: code.clone() };
        let mut room = State::new(author, scene, trash);
        if let Some((id, saver)) = document {
            room.active_session = Some(id);
            room.saver = Some(saver);
        }
        let state = Arc::new(Mutex::new(room));
        let closed = Arc::new(AtomicBool::new(false));
        let gate = Gate::new(MAX_BULK, MAX_PER_ADDRESS);
        let stores = Arc::new(Mutex::new(store));
        let current_store = stores.clone();
        let shared = state.clone();
        let shutdown = closed.clone();
        let secret = code.clone();
        let hub = session::Hub::start(state.clone());
        let publisher = hub.clone();
        std::thread::spawn(move || {
            while !shutdown.load(Ordering::Acquire) {
                match server.accept() {
                    Ok((socket, remote)) => {
                        let Some(ticket) = gate.admit(&socket, remote.ip()) else { continue };
                        let (shared, hub, store, key, secret, shutdown) = (
                            shared.clone(),
                            publisher.clone(),
                            lock(&current_store).clone(),
                            private_key.clone(),
                            secret.clone(),
                            shutdown.clone(),
                        );
                        std::thread::spawn(move || {
                            match Wire::connect(socket, &key, true) {
                                Ok(mut wire) => match wire.receive::<Request>(MANIFEST_LIMIT) {
                                    Ok(Request::Open { token, epoch, revision }) => {
                                        // A live session lasts: it counts against the session limit instead.
                                        drop(ticket);
                                        session::serve(wire, &shared, &hub, &token, epoch, revision, remote.ip());
                                        return;
                                    }
                                    request => {
                                        ticket.started();
                                        let protocol = request.as_ref().map_or(0, |request| request.protocol(&shared));
                                        if let Err(error) = request.and_then(|request| {
                                            respond(&mut wire, request, &shared, &hub, &store, &secret, &shutdown, remote.ip())
                                        }) {
                                            #[cfg(test)]
                                            eprintln!("Room request failed: {error:#}");
                                            let _ = wire.send(&refusal(&error, protocol));
                                        }
                                    }
                                },
                                Err(_error) => {
                                    #[cfg(test)]
                                    eprintln!("Room handshake failed: {_error:#}");
                                }
                            }
                            drop(ticket);
                        });
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        gate.expire();
                        std::thread::sleep(Duration::from_millis(20))
                    }
                    Err(_) => break,
                }
            }
        });
        let host = Self {
            state,
            store: stores,
            closed,
            hub,
            port,
            identity,
            public_key,
            code,
        };
        host.read_media();
        Ok(host)
    }

    /// Learns sizes and hashes of the scene's media in the background, before guests ask.
    fn read_media(&self) {
        let names: Vec<String> = {
            let state = lock(&self.state);
            let original = state.scene.media.original_video.as_deref();
            let shared = |name: &&str| name.starts_with("media/") && Some(*name) != original;
            state.scene.asset_refs().into_iter().filter(shared).map(str::to_owned).collect()
        };
        if names.is_empty() {
            return;
        }
        let (store, closed) = (lock(&self.store).clone(), self.closed.clone());
        std::thread::spawn(move || {
            for name in names {
                if closed.load(Ordering::Acquire) {
                    return;
                }
                let _ = describe_once(&store, &name);
            }
        });
    }

    /// The invitation secrets, to open the same invitation after a restart.
    pub fn identity(&self) -> &Identity {
        &self.identity
    }

    /// Keeps the room scene on disk before guests' takes are acknowledged.
    pub fn set_saver(&self, saver: Option<Saver>) {
        lock(&self.state).saver = saver;
    }

    /// Serialize autosaves with incoming takes, including the write to disk.
    pub(crate) fn save_document(&self, id: &str, library: &crate::workspace::Library) -> Result<crate::workspace::Entry> {
        let state = lock(&self.state);
        ensure!(state.active_session.as_deref().is_none_or(|active| active == id), "The open scene has changed");
        library.save(id, &state.scene, &state.trash)?;
        Ok(crate::workspace::Entry::of(id, &state.scene, timestamp_ms()))
    }

    /// Stop accepting uploads before handing the last room state back to the studio.
    pub(crate) fn close_snapshot(&self) -> Snapshot {
        let mut state = lock(&self.state);
        self.closed.store(true, Ordering::Release);
        self.hub.close();
        state.snapshot()
    }

    /// Installs a take recorded by the host on `line`, whatever the room revision is now:
    /// guests' presence and pings move it all the time. Fails only when the line is gone or
    /// its active take changed since `previous`.
    pub fn install_take(&self, line: u64, previous: Option<&str>, take: Take) -> Result<()> {
        self.apply(Edit::InstallTake { line, previous: previous.map(str::to_owned), take: Box::new(take) })
    }

    /// Places a Free recording made by the host, whatever the room revision is now. A retried
    /// install of the same `upload_id` changes nothing.
    pub fn install_clip(&self, clip: Clip) -> Result<()> {
        self.apply(Edit::Free(FreeOp::InstallClip(Box::new(clip))))
    }

    /// Recordings and media that undo or redo can bring back.
    pub fn undo_assets(&self) -> BTreeSet<String> {
        lock(&self.state).undo_assets()
    }

    /// Whether the host has an edit to undo or redo.
    pub fn can_undo(&self, redo: bool) -> bool {
        let state = lock(&self.state);
        if redo { state.can_redo(&state.host) } else { state.can_undo(&state.host) }
    }

    /// Serves room media from a new storage folder from the next request on.
    pub fn set_store(&self, store: Store) {
        *lock(&self.store) = store;
        self.read_media();
    }

    pub fn invite(&self, address: &str) -> String {
        format!("{address}:{}#{}", self.port, self.public_key)
    }

    pub fn snapshot(&self) -> Snapshot {
        lock(&self.state).snapshot()
    }

    /// Read the document and active guests together, keeping the host's presence.
    pub(crate) fn save_state(&self) -> (Snapshot, BTreeMap<String, Presence>) {
        let mut state = lock(&self.state);
        let snapshot = state.snapshot();
        let host = state.host.clone();
        let guests = state.presence_for(&host).into_iter().collect();
        (snapshot, guests)
    }

    /// Publishes the host's presence and returns everyone else's.
    pub fn presence(&self, own: Option<Presence>) -> Vec<(String, Presence)> {
        let mut state = lock(&self.state);
        let host = state.host.clone();
        let changed = match own.filter(|presence| presence.valid(&state.scene)) {
            Some(presence) => {
                // The window renews unchanged presence every frame: only changes go out.
                let fresh = state.presence.get(&host).is_none_or(|(old, _)| *old != presence);
                state.presence.insert(host.clone(), (presence, Instant::now()));
                fresh
            }
            None => state.presence.remove(&host).is_some(),
        };
        let others = state.presence_for(&host);
        drop(state);
        if changed {
            self.hub.presence_changed();
        }
        others
    }

    /// Guests' current ping and download progress (not part of the revisioned state).
    pub fn peers(&self) -> BTreeMap<String, PeerStatus> {
        lock(&self.state).peers()
    }

    /// Calls `wake` whenever guests change the room, their presence or their status, so
    /// that the host's window redraws on events instead of on a timer.
    pub fn set_waker(&self, wake: impl Fn() + Send + Sync + 'static) {
        lock(&self.state).wake = Some(Arc::new(wake));
    }

    pub fn since(&self, revision: u64) -> Option<Snapshot> {
        let mut state = lock(&self.state);
        state.refresh_presence();
        (state.revision != revision).then(|| state.snapshot())
    }

    /// Applies the host's own edit.
    pub fn apply(&self, edit: Edit) -> Result<()> {
        let media = matches!(edit, Edit::SetBacking(Some(_)));
        let result = {
            let mut state = lock(&self.state);
            let author = state.host.clone();
            state.edit(&author, edit, true)
        };
        self.hub.changed();
        if media {
            self.read_media();
        }
        result
    }

    /// Publishes the room's session list (read-only for guests). Guests see when a session
    /// changed to the minute, so newer save times within the same minute are not resent.
    pub fn set_sessions(&self, sessions: Vec<crate::workspace::Entry>, active: Option<String>) {
        let visible = |entries: &[crate::workspace::Entry]| -> Vec<crate::workspace::Entry> {
            entries
                .iter()
                .map(|entry| crate::workspace::Entry { modified: entry.modified / 60_000, ..entry.clone() })
                .collect()
        };
        let mut state = lock(&self.state);
        if visible(&state.sessions) != visible(&sessions) || state.active_session != active {
            state.sessions = sessions;
            state.active_session = active;
            state.revision += 1;
            drop(state);
            self.hub.changed();
        }
    }

    /// Opens another scene in the room, with its trash.
    pub fn replace(&self, scene: Scene, trash: Vec<Line>) -> Result<()> {
        lock(&self.state).replace(scene, trash)?;
        self.hub.changed();
        self.read_media();
        Ok(())
    }

    /// Save the outgoing scene and switch its content, id and writer together.
    /// Return the revision of this switch so later guest edits reach the next poll.
    pub(crate) fn replace_document(
        &self,
        scene: Scene,
        trash: Vec<Line>,
        id: String,
        saver: Saver,
    ) -> Result<(u64, Option<crate::workspace::Entry>)> {
        let mut state = lock(&self.state);
        ensure!(state.active_session.as_ref() != Some(&id), "This scene is already open");
        if let Some(save) = &state.saver {
            save(&state.scene, &state.trash)?;
        }
        let previous = state.active_session.as_deref().map(|old| crate::workspace::Entry::of(old, &state.scene, timestamp_ms()));
        saver(&scene, &trash)?;
        state.replace(scene, trash)?;
        state.active_session = Some(id);
        state.saver = Some(saver);
        let revision = state.revision;
        drop(state);
        self.hub.changed();
        self.read_media();
        Ok((revision, previous))
    }
}

impl Drop for Host {
    fn drop(&mut self) {
        self.closed.store(true, Ordering::Release);
        self.hub.close();
    }
}

#[allow(clippy::too_many_arguments)]
fn respond(
    wire: &mut Wire,
    request: Request,
    state: &Mutex<State>,
    hub: &session::Hub,
    store: &Store,
    code: &str,
    shutdown: &AtomicBool,
    remote: std::net::IpAddr,
) -> Result<()> {
    // The client's operation queue retries expired sessions. A generic
    // refusal would discard the edit as if the host had rejected its content.
    ensure!(!shutdown.load(Ordering::Acquire), Error::Expired);
    let before = lock(state).revision;
    let mut notify = false;
    let result = answer(wire, state, store, code, shutdown, remote, request, &mut notify);
    // Wake the host's window and the live sessions for anything they show: room changes,
    // presence and status.
    let (revision, wake) = {
        let state = lock(state);
        (state.revision, state.wake.clone())
    };
    if revision != before {
        hub.changed();
    }
    if notify {
        hub.presence_changed();
    }
    if (notify || revision != before)
        && let Some(wake) = wake
    {
        wake();
    }
    result
}

/// Persist a fresh upload before the document that refers to it. When the
/// document cannot be saved, a retry must not leave another WAV on the host.
fn commit_upload(
    store: &Store,
    name: &str,
    temp: tempfile::NamedTempFile,
    room: &mut State,
    install: impl FnOnce(&mut State) -> Result<()>,
) -> Result<()> {
    let path = store.path(name)?;
    store.commit(name, temp)?;
    let result = install(room);
    if result.is_err() && !room.scene.asset_refs().contains(name) {
        // commit uses persist_noclobber, so this file belongs to this job alone.
        let _ = std::fs::remove_file(path);
    }
    result
}

#[allow(clippy::too_many_arguments)]
fn answer(
    wire: &mut Wire,
    state: &Mutex<State>,
    store: &Store,
    code: &str,
    shutdown: &AtomicBool,
    remote: std::net::IpAddr,
    request: Request,
    notify: &mut bool,
) -> Result<()> {
    match request {
        Request::Join {
            version,
            code: candidate,
            author,
            device,
            include_scene,
        } => {
            ensure!(
                (OLDEST_PROTOCOL..=PROTOCOL).contains(&version),
                Error::Incompatible { host: env!("CARGO_PKG_VERSION").into() }
            );
            // A guest that does not know Free scenes could not show or keep this one.
            ensure!(
                version >= FREE_PROTOCOL || !lock(state).scene.free(),
                Error::Incompatible { host: env!("CARGO_PKG_VERSION").into() }
            );
            ensure!(device.len() <= MAX_NAME, "Invalid device name");
            let token = Uuid::new_v4().simple().to_string();
            let author = author.trim().to_owned();
            let reply = {
                let mut state = lock(state);
                while state.failures.front().is_some_and(|at| at.elapsed() > FAILURE_WINDOW) {
                    state.failures.pop_front();
                }
                // Guessing locks out new devices only: those already admitted keep coming back.
                let returning = candidate == code && !device.is_empty() && state.admitted.contains(&device);
                ensure!(
                    returning || state.failures.len() < FAILURE_LIMIT,
                    "Too many wrong room codes. Try again in a few minutes"
                );
                if candidate != code {
                    state.failures.push_back(Instant::now());
                }
                ensure!(
                    candidate == code && nickname(&author),
                    "Invalid invitation code or nickname"
                );
                ensure!(device.is_empty() || !state.banned.contains(&device), Error::Removed);
                state.refresh_presence();
                // A device that comes back under its name (its app restarted) replaces its
                // earlier place instead of waiting for the host to forget it.
                if !device.is_empty() {
                    let returning: Vec<String> = state
                        .clients
                        .values()
                        .filter(|peer| peer.device == device && same_name(&peer.author, &author))
                        .map(|peer| peer.author.clone())
                        .collect();
                    state.clients.retain(|_, peer| !(peer.device == device && same_name(&peer.author, &author)));
                    // What the earlier run was doing (recording, editing) ended with it.
                    for name in returning {
                        state.forget_marks(&name);
                        // Admission ignores case, while assignments and history
                        // use the exact spelling shown by the returning client.
                        if name != author {
                            state.edit(&name, Edit::Rename(author.clone()), false)?;
                        }
                    }
                }
                ensure!(
                    state.clients.len() < MAX_SESSIONS
                        && !same_name(&state.host, &author)
                        && !state.clients.values().any(|peer| same_name(&peer.author, &author)),
                    "That name is in use or the room is full"
                );
                if !device.is_empty() {
                    state.admitted.insert(device.clone());
                }
                state.clients.insert(
                    token.clone(),
                    Peer {
                        author,
                        protocol: version,
                        seen: Instant::now(),
                        device,
                        ping: None,
                        activity: None,
                    },
                );
                state.revision += 1;
                if include_scene {
                    Response::JoinedScene { token, scene: state.active_session.clone(), recording_info: true, sizes: true }
                } else {
                    Response::Joined(token)
                }
            };
            wire.send(&reply)?;
        }
        Request::Poll { token, revision, ping, activity, presence, peer } => {
            let response = {
                let mut state = lock(state);
                let author = state.authorize(&token)?;
                state.report_peer(&author, peer, remote);
                if let Some(presence) = presence {
                    *notify |= state.report_presence(&author, presence);
                }
                let others = state.presence_for(&author);
                // Ping and download progress travel with every answer and never resend the scene.
                *notify |= state.report_status(&token, ping, activity);
                let snapshot = (state.revision != revision).then(|| {
                    let mut snapshot = state.snapshot();
                    snapshot.scene.media.original_video = None;
                    snapshot.scene.media.original_video_name = None;
                    Box::new(snapshot)
                });
                Response::Polled { snapshot, time: timestamp_ms(), presence: others, peers: state.peers() }
            };
            wire.send(&response)?;
        }
        Request::Leave { token } => {
            lock(state).leave(&token);
            wire.send(&Response::Ok)?;
        }
        Request::Edit { token, target, edit, operation } => {
            check_edit(&edit, operation.as_deref())?;
            let mut room = lock(state);
            ensure!(!shutdown.load(Ordering::Acquire), Error::Expired);
            room.guest_edit(&token, target, *edit, operation)?;
            drop(room);
            wire.send(&Response::Ok)?;
        }
        // Sessions are served before requests reach here.
        Request::Open { .. } => bail!("Unexpected live session request"),
        Request::Sizes { token, names } => {
            ensure!(names.len() <= downloads::SIZE_BATCH, "Too many files");
            {
                let mut room = lock(state);
                room.authorize(&token)?;
                let shared = room.scene.asset_refs();
                ensure!(names.iter().all(|name| room.scene.media.original_video.as_deref() != Some(name.as_str())
                    && shared.contains(name.as_str())), "Asset is unavailable to guests");
            }
            let sizes = names.iter().map(|name| store.path(name).ok()
                .and_then(|path| std::fs::metadata(path).ok()).map_or(0, |meta| meta.len())).collect();
            wire.send(&Response::Sizes(sizes))?;
        }
        Request::RecordingInfo { token, names } => {
            ensure!(names.len() <= recordings::BATCH, "Too many recordings");
            {
                let mut room = lock(state);
                room.authorize(&token)?;
                let shared = room.scene.asset_refs();
                ensure!(names.iter().all(|name| name.starts_with("recordings/")
                    && room.scene.media.original_video.as_deref() != Some(name.as_str())
                    && shared.contains(name.as_str())), "Asset is unavailable to guests");
            }
            let files = names.iter().map(|name| describe_once(store, name).ok()).collect();
            wire.send(&Response::Recordings(files))?;
        }
        Request::Locate { token, asset, peers: fetches } => {
            let peers = {
                let mut state = lock(state);
                let author = state.authorize(&token)?;
                ensure!(
                    state.scene.media.original_video.as_deref() != Some(&asset)
                        && state.scene.asset_refs().contains(asset.as_str()),
                    "Asset is unavailable to guests"
                );
                // Guests that opted out of peer sharing download from the host only.
                if fetches { state.peer_hints(&author, &asset, remote) } else { Vec::new() }
            };
            wire.send(&Response::Located { asset: describe_once(store, &asset)?, peers })?;
        }
        Request::Download { token, asset, offset, wav_deflate } => {
            {
                let mut state = lock(state);
                state.authorize(&token)?;
                ensure!(
                    state.scene.media.original_video.as_deref() != Some(&asset)
                        && state.scene.asset_refs().contains(asset.as_str()),
                    "Asset is unavailable to guests"
                );
            }
            let info = describe_once(store, &asset)?;
            ensure!(offset == 0 || offset < info.size, "Invalid media offset");
            let mut file = File::open(store.path(&info.path)?)?;
            let compressed = wav_deflate && wav_frames::eligible(&asset) && info.size - offset >= 4096;
            if offset > 0 { file.seek(std::io::SeekFrom::Start(offset))?; }
            if compressed {
                wire.send(&Response::WavDeflate { asset: info.clone(), offset })?;
            } else if offset > 0 {
                wire.send(&Response::Resumed { asset: info.clone(), offset })?;
            } else {
                wire.send(&Response::Asset(info.clone()))?;
            }
            // The room can close or remove this guest long before a video has gone out.
            let file = Stoppable { inner: file, stop: || shutdown.load(Ordering::Acquire) || lock(state).removed.contains(&token) };
            if let Err(error) = wire.writer.send_framed(file, info.size - offset, compressed) {
                // The guest would take the text of a refusal for a part of the file.
                wire.control.abort();
                return Err(error);
            }
        }
        Request::Record {
            token,
            target,
            line,
            previous,
            mut take,
            asset,
        } => {
            ensure!(
                archive::valid_asset(&asset)
                    && asset.path.starts_with("recordings/")
                    && asset.path.ends_with(".wav")
                    && asset.size <= MAX_TAKE_BYTES
                    && modest_take(&take),
                Error::InvalidTake
            );
            // A retry can arrive while the first copy is still in transit.
            // Check again under the commit lock before creating a recording.
            let upload = take.upload_id.clone();
            let installed = |state: &State| upload.as_ref().is_some_and(|id| {
                state.accepted_upload(Some(line), id) || state.scene.lines.iter().filter(|row| row.id == line).any(|row| {
                    std::iter::once(&row.take).chain(&row.take_history).any(|existing| existing.upload_id.as_ref() == Some(id))
                })
            });
            let scene = {
                let mut state = lock(state);
                let author = state.authorize(&token)?;
                Target::check(&state, target.as_ref())?;
                if installed(&state) {
                    drop(state);
                    wire.send(&Response::Ok)?;
                    return Ok(());
                }
                state.can_record(line, &author, previous.as_deref())?;
                state.active_session.clone()
            };
            let (name, mut temp) = store.allocate("wav", true)?;
            wire.send(&Response::Ready)?;
            wire.receive_file(&mut temp, &asset)?;
            // The mix refuses takes over ten minutes.
            take.duration = Some(recording_length(temp.reopen()?, asset.size, 600.0)?);
            take.asset = Some(name.clone());
            take.id = Some(Uuid::new_v4().to_string());
            take.pinned = false;
            take.created_at = Some(timestamp_ms());
            take.archived_at = None;
            let mut state = lock(state);
            ensure!(!shutdown.load(Ordering::Acquire), Error::Expired);
            let author = state.authorize(&token)?;
            ensure!(state.active_session == scene, Error::SceneChanged);
            if installed(&state) {
                drop(state);
                return wire.send(&Response::Ok);
            }
            state.can_record(line, &author, previous.as_deref())?;
            take.recorded_by = Some(author);
            let mut candidate = state.scene.clone();
            let row = candidate
                .lines
                .iter_mut()
                .find(|current| current.id == line)
                .ok_or(Error::LineUnavailable)?;
            crate::model::preserve_take_mix(&row.take, &mut take);
            row.install_take(*take)?;
            candidate.validate()?;
            commit_upload(store, &name, temp, &mut state, |state| {
                if let Some(saver) = &state.saver {
                    saver(&candidate, &state.trash).context("Saving the scene")?;
                }
                state.scene = candidate;
                state.revision += 1;
                Ok(())
            })?;
            state.remember_upload(Some(line), upload);
            drop(state);
            wire.send(&Response::Ok)?;
        }
        Request::RecordClip { token, target, mut clip, asset } => {
            ensure!(
                archive::valid_asset(&asset)
                    && asset.path.starts_with("recordings/")
                    && asset.path.ends_with(".wav")
                    && asset.size <= crate::free::MAX_RECORDING_BYTES
                    && modest_quality(clip.quality.as_ref()),
                Error::InvalidTake
            );
            let upload = clip.upload_id.clone();
            let installed = |state: &State| upload.as_ref().is_some_and(|id| {
                state.accepted_upload(None, id) || state.scene.clips.iter().any(|other| other.upload_id.as_ref() == Some(id))
            });
            let scene = {
                let mut state = lock(state);
                let author = state.authorize(&token)?;
                Target::check(&state, target.as_ref())?;
                // A retried upload that already arrived is accepted once, never installed twice.
                if installed(&state) {
                    drop(state);
                    wire.send(&Response::Ok)?;
                    return Ok(());
                }
                // Refused before the file travels when it could not be placed anyway.
                state.check_clip(&author, &clip)?;
                state.active_session.clone()
            };
            let (name, mut temp) = store.allocate("wav", true)?;
            wire.send(&Response::Ready)?;
            wire.receive_file(&mut temp, &asset)?;
            let duration = recording_length(temp.reopen()?, asset.size, crate::free::MAX_RECORDING + 1.0)?;
            clip.duration = duration;
            clip.source_out = clip.source_out.min(duration);
            clip.asset = name.clone();
            clip.created = timestamp_ms();
            let mut state = lock(state);
            ensure!(!shutdown.load(Ordering::Acquire), Error::Expired);
            let author = state.authorize(&token)?;
            ensure!(state.active_session == scene, Error::SceneChanged);
            if installed(&state) {
                drop(state);
                return wire.send(&Response::Ok);
            }
            state.check_clip(&author, &clip)?;
            commit_upload(store, &name, temp, &mut state, |state| state.install_upload(&author, *clip))?;
            state.remember_upload(None, upload);
            drop(state);
            wire.send(&Response::Ok)?;
        }
    }
    Ok(())
}

/// Seconds of sound in an uploaded recording of `size` bytes, at most `longest`.
fn recording_length(file: File, size: u64, longest: f64) -> Result<f64> {
    let wav = hound::WavReader::new(file)?;
    let spec = wav.spec();
    let seconds = f64::from(wav.duration()) / f64::from(spec.sample_rate.max(1));
    ensure!(
        wav.duration() > 0
            && (8_000..=192_000).contains(&spec.sample_rate)
            && spec.channels == 1
            && spec.bits_per_sample == 16
            // The header alone says how long the sound is: the file must hold that much.
            && u64::from(wav.duration()) * 2 <= size
            && seconds <= longest,
        Error::InvalidTake
    );
    Ok(seconds)
}

/// The recording `name` at the 48 kHz of the mix, for hosts that refuse it at a higher rate.
fn at_mix_rate(store: &Store, name: &str) -> Result<Option<(tempfile::NamedTempFile, Asset)>> {
    let mut wav = hound::WavReader::open(store.path(name)?)?;
    let spec = wav.spec();
    if spec.sample_rate <= RATE || spec.channels != 1 || spec.bits_per_sample != 16 {
        return Ok(None);
    }
    let (path, mut temp) = store.allocate("wav", true)?;
    let mut output = hound::WavWriter::new(std::io::BufWriter::new(temp.as_file_mut()), hound::WavSpec { sample_rate: RATE, ..spec })?;
    let mut consume = |[sample, _]: [f32; 2]| Ok(output.write_sample((sample * 32_768.0).round() as i16)?);
    let mut resample = Resample::new();
    for sample in wav.samples::<i16>() {
        let sample = f32::from(sample?) / 32_768.0;
        resample.push(spec.sample_rate, [sample, sample], &mut consume)?;
    }
    resample.finish(&mut consume)?;
    output.finalize()?;
    let (size, sha256) = archive::copy_hash(&mut temp.reopen()?, &mut std::io::sink())?;
    Ok(Some((temp, Asset { path, size, sha256 })))
}

/// Files of the scene the host does not have; everything else was downloaded.
#[derive(Debug)]
pub(crate) struct MissingMedia {
    pub(crate) files: Vec<String>,
    refusals: Vec<String>,
}

impl std::fmt::Display for MissingMedia {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        const SHOWN: usize = 3;
        formatter.write_str(&self.refusals[..self.refusals.len().min(SHOWN)].join("; "))?;
        match self.refusals.len().saturating_sub(SHOWN) {
            0 => Ok(()),
            more => write!(formatter, " (+{more})"),
        }
    }
}

impl std::error::Error for MissingMedia {}

/// An unsuccessful address lookup is not the same thing as an unavailable socket.
/// Keep the last socket error so a download that lost its route can resume.
pub(crate) fn connect_tcp(addresses: &[SocketAddr], timeout: Duration) -> std::io::Result<TcpStream> {
    let mut last = std::io::ErrorKind::InvalidInput.into();
    for address in addresses {
        match TcpStream::connect_timeout(address, timeout) {
            Ok(socket) => return Ok(socket),
            Err(error) => last = error,
        }
    }
    Err(last)
}

fn transient_download(error: &anyhow::Error) -> bool {
    use std::io::ErrorKind::*;
    error.downcast_ref::<std::io::Error>().is_some_and(|e| {
        // WinHTTP WebSockets report native codes even when FormatMessage fails.
        matches!(e.raw_os_error(), Some(12002 | 12029 | 12030 | 12032))
            || matches!(e.kind(), TimedOut | UnexpectedEof | ConnectionReset | ConnectionAborted
                | ConnectionRefused | BrokenPipe | NotConnected | WouldBlock | NetworkUnreachable | HostUnreachable)
    })
}

#[cfg(test)]
fn download_media(
    connect: impl FnMut() -> Result<Wire>,
    token: &str,
    name: &str,
    file: &mut File,
    cancel: &AtomicBool,
    progress: &dyn Fn(f64),
) -> Result<Asset> {
    let check = || -> Result<()> {
        ensure!(!cancel.load(Ordering::Relaxed), "Join cancelled");
        Ok(())
    };
    receive_host(connect, token, name, file, &mut PartialFile::default(), &check,
        &|done, size, _, _| progress(done as f64 / size.max(1) as f64))
}

/// Resume at the last complete frame. Older hosts ignore the offset and
/// answer with a full Asset, in which case both file and digest start over.
fn receive_host(
    mut connect: impl FnMut() -> Result<Wire>,
    token: &str,
    name: &str,
    file: &mut File,
    partial: &mut PartialFile,
    check: &dyn Fn() -> Result<()>,
    progress: &dyn Fn(u64, u64, u64, u64),
) -> Result<Asset> {
    let mut retry = 0;
    let mut furthest = partial.done;
    loop {
        check()?;
        let result = (|| -> Result<Asset> {
            let mut wire = connect()?;
            let wav_deflate = wav_frames::eligible(name);
            wire.send(&Request::Download { token: token.into(), asset: name.into(), offset: partial.done, wav_deflate })?;
            let (info, offset, compressed) = match wire.response()? {
                Response::Asset(info) => (info, 0, false),
                Response::Resumed { asset, offset } if offset > 0 => (asset, offset, false),
                Response::WavDeflate { asset, offset } if wav_deflate && offset == partial.done => (asset, offset, true),
                _ => bail!("Unexpected media response"),
            };
            if offset == 0 {
                file.set_len(0).map_err(std::io::Error::other)?;
                file.rewind().map_err(std::io::Error::other)?;
                *partial = PartialFile::default();
            } else {
                ensure!(offset == partial.done && partial.source.as_ref().is_some_and(|old|
                    old.size == info.size && old.sha256 == info.sha256), "Unexpected media continuation");
            }
            ensure!(info.path == name, "Unexpected asset");
            partial.source = Some(info.clone());
            check()?;
            let last = std::cell::Cell::new(partial.done);
            wire.reader.receive_framed(file, &info, partial, compressed, &|done, received| {
                progress(done, info.size, done - last.replace(done), received);
                check()
            })?;
            Ok(info)
        })();
        check()?;
        // Only interruptions in a row count: a long download may meet many.
        if partial.done > furthest {
            (furthest, retry) = (partial.done, 0);
        }
        match result {
            Err(error) if transient_download(&error) && retry < 3 => {
                for _ in 0..(5 << retry) {
                    std::thread::sleep(Duration::from_millis(50));
                    check()?;
                }
                retry += 1;
            }
            other => return other,
        }
    }
}

/// What a guest's poll brings back.
pub struct PollAnswer {
    /// The room, when it changed since the polled revision.
    pub snapshot: Option<Snapshot>,
    /// The host clock in epoch milliseconds.
    pub time: u64,
    /// Other participants' selections and pointers.
    pub presence: Vec<(String, Presence)>,
    /// Guests' current ping and download progress (empty from older hosts).
    pub peers: BTreeMap<String, PeerStatus>,
}

#[derive(Clone)]
pub struct Guest {
    addresses: Vec<SocketAddr>,
    relay_room: Option<Uuid>,
    /// A Cloudflare quick-tunnel address (`https://…/dubline`).
    tunnel: Option<String>,
    /// Files received from other participants instead of the host.
    peer_downloads: Arc<AtomicUsize>,
    recording_info: bool,
    sizes: bool,
    verified: Arc<recordings::Verified>,
    /// Whether this guest shares media with other participants and fetches from them
    /// (`p2p`): off until the participant agrees.
    peer_sharing: Arc<AtomicBool>,
    /// Sharing stopped and the host may still offer this guest: the next poll says so.
    withdraw: Arc<AtomicBool>,
    /// Last scene received. Queued jobs pin their own copy with `for_scene`.
    target: Arc<Mutex<Target>>,
    key: Vec<u8>,
    token: String,
    /// The room protocol the host accepted.
    protocol: u16,
    /// The live session of this guest, when one runs ([`Link`]).
    live: session::Slot,
}

impl Guest {
    pub fn join(invite: &str, code: &str, author: &str) -> Result<Self> {
        Self::join_as(invite, code, author, &Uuid::new_v4().to_string())
    }

    /// Joins with a stable device identifier, which the host uses for removals.
    pub fn join_as(invite: &str, code: &str, author: &str, device: &str) -> Result<Self> {
        Self::join_at(invite, code, author, device, PROTOCOL)
    }

    /// Joins speaking at most `protocol`, as a guest of that release would.
    pub(crate) fn join_at(invite: &str, code: &str, author: &str, device: &str, protocol: u16) -> Result<Self> {
        let author = author.trim();
        ensure!(nickname(author), "Enter a nickname from 1 to 16 characters");
        let (address, key) = invite
            .trim()
            .split_once('#')
            .context("Enter the invitation provided by the host")?;
        let (address, relay_room) = if let Some(relayed) = address.strip_prefix("relay://") {
            let (server, id) = relayed
                .split_once('/')
                .context("Invalid relay invitation")?;
            (
                server,
                Some(Uuid::parse_str(id).context("Invalid relay room identifier")?),
            )
        } else {
            (address, None)
        };
        let tunnel = (address.starts_with("https://") || address.starts_with("http://")).then(|| address.to_owned());
        let addresses = if tunnel.is_some() { Vec::new() } else { address.to_socket_addrs()?.collect::<Vec<_>>() };
        ensure!(tunnel.is_some() || !addresses.is_empty(), "Host address not found");
        let key = hex::decode(key)?;
        ensure!(key.len() == 32, "Invalid host public key");
        let mut guest = Self {
            addresses,
            relay_room,
            tunnel,
            peer_downloads: Arc::new(AtomicUsize::new(0)),
            recording_info: false,
            sizes: false,
            verified: Arc::default(),
            peer_sharing: Arc::new(AtomicBool::new(false)),
            withdraw: Arc::new(AtomicBool::new(false)),
            target: Arc::new(Mutex::new(Target { id: None })),
            key,
            token: String::new(),
            protocol,
            live: session::Slot::default(),
        };
        // A host of an earlier release accepts an earlier protocol.
        loop {
            match guest.admit(guest.protocol, code, author, device) {
                Err(error) if guest.protocol > OLDEST_PROTOCOL && matches!(Error::find(&error), Some(Error::Incompatible { .. })) => {
                    guest.protocol -= 1;
                }
                result => {
                    guest.token = result?;
                    return Ok(guest);
                }
            }
        }
    }

    fn admit(&mut self, version: u16, code: &str, author: &str, device: &str) -> Result<String> {
        let mut wire = self
            .connect()
            .context("Opening an encrypted room socket")?;
        wire.send(&Request::Join {
            version,
            code: code.into(),
            author: author.into(),
            device: device.into(),
            include_scene: true,
        })
        .context("Sending the room admission request")?;
        match wire
            .response()
            .context("Reading the room admission response")?
        {
            Response::JoinedScene { token, scene, recording_info, sizes } => {
                self.recording_info = recording_info;
                self.sizes = sizes;
                lock(&self.target).id = scene;
                Ok(token)
            }
            Response::Joined(token) => Ok(token),
            _ => bail!("Unexpected room response"),
        }
    }

    /// Binds a job to the scene shown when the edit or recording was made.
    pub fn for_scene(&self, scene: Option<String>) -> Self {
        Self { target: Arc::new(Mutex::new(Target { id: scene })), ..self.clone() }
    }

    /// Whether the host keeps redo steps for guests.
    pub fn can_redo(&self) -> bool {
        self.protocol >= 5
    }

    /// The room protocol the host accepted.
    pub fn protocol(&self) -> u16 {
        self.protocol
    }

    /// Turns sharing media with other participants on or off. Turning it off withdraws
    /// this guest's offer over the live session and with the next poll.
    pub fn set_peer_sharing(&self, on: bool) {
        let was = self.peer_sharing.swap(on, Ordering::AcqRel);
        if on {
            self.withdraw.store(false, Ordering::Release);
        } else if was {
            self.withdraw.store(true, Ordering::Release);
            session::announce(&self.live, PeerInfo::withdrawn());
        }
    }

    /// Whether this guest shares media with other participants and fetches from them.
    pub fn peer_sharing(&self) -> bool {
        self.peer_sharing.load(Ordering::Acquire)
    }

    /// How many files came from other participants.
    pub fn peer_downloads(&self) -> usize {
        self.peer_downloads.load(Ordering::Relaxed)
    }

    fn locate(&self, asset: &str) -> Result<(Asset, Vec<PeerHint>)> {
        let mut wire = self.connect()?;
        let fetches = self.peer_sharing();
        wire.send(&Request::Locate { token: self.token.clone(), asset: asset.into(), peers: fetches })?;
        match wire.response()? {
            // A host before guests could opt out still names peers: they are not asked.
            Response::Located { asset: info, peers } if info.path == asset => Ok((info, if fetches { peers } else { Vec::new() })),
            _ => bail!("Unexpected media response"),
        }
    }

    /// Only retry a dropped channel before the first application request. In
    /// particular, never replay a join, edit or upload after sending it.
    fn connect(&self) -> Result<Wire> {
        use std::io::ErrorKind::*;
        match self.connect_once() {
            Err(error) if error.downcast_ref::<std::io::Error>().is_some_and(|cause| {
                matches!(cause.kind(), UnexpectedEof | ConnectionReset | ConnectionAborted | BrokenPipe)
                    || matches!(cause.raw_os_error(), Some(12030 | 12032))
            }) => {
                std::thread::sleep(Duration::from_millis(100));
                self.connect_once()
            }
            result => result,
        }
    }

    /// Live sessions and downloads already have their own retry loops.
    fn connect_once(&self) -> Result<Wire> {
        if let Some(url) = &self.tunnel {
            let (reader, writer) = crate::tunnel::WsStream::connect(url).context("Could not reach the Dubline host")?.split();
            return Wire::over(Box::new(reader), Box::new(writer), Control::Detached, &self.key, false);
        }
        let socket = if let Some(room) = self.relay_room {
            relay::connect(&self.addresses, room)?
        } else {
            connect_tcp(&self.addresses, Duration::from_secs(3)).context("Could not reach the Dubline host")?
        };
        Wire::connect(socket, &self.key, false)
    }

    pub fn poll(&self, revision: u64) -> Result<Option<Snapshot>> {
        self.poll_with(revision, None, None).map(|(snapshot, _)| snapshot)
    }

    /// Polls the room, reporting this guest's ping and download progress, and
    /// returns the host clock with the snapshot.
    pub fn poll_with(&self, revision: u64, ping: Option<u32>, activity: Option<u8>) -> Result<(Option<Snapshot>, u64)> {
        self.poll_presence(revision, ping, activity, None).map(|(snapshot, time, _)| (snapshot, time))
    }

    /// Polls with everything a guest reports and receives.
    pub fn poll_full(
        &self,
        revision: u64,
        ping: Option<u32>,
        activity: Option<u8>,
        presence: Option<Presence>,
        peer: Option<PeerInfo>,
    ) -> Result<PollAnswer> {
        // Only a guest that shares media offers it; one that stopped takes its offer back.
        let withdraw = self.withdraw.load(Ordering::Acquire);
        let peer = peer
            .filter(|peer| self.peer_sharing() || peer.port == 0)
            .or_else(|| withdraw.then(PeerInfo::withdrawn));
        let mut wire = self.connect()?;
        wire.send(&Request::Poll {
            token: self.token.clone(),
            revision,
            ping,
            activity,
            presence,
            peer,
        })?;
        let (snapshot, time, presence, peers) = match wire.response()? {
            Response::Polled { snapshot, time, presence, peers } => (snapshot, time, presence, peers),
            Response::Snapshot(snapshot) => (snapshot, timestamp_ms(), Vec::new(), BTreeMap::new()),
            _ => bail!("Unexpected room snapshot"),
        };
        if withdraw {
            self.withdraw.store(false, Ordering::Release);
        }
        Ok(PollAnswer { snapshot: self.check_snapshot(snapshot)?, time, presence, peers })
    }

    /// Polls and exchanges presence: what this participant selects and points at.
    pub fn poll_presence(
        &self,
        revision: u64,
        ping: Option<u32>,
        activity: Option<u8>,
        presence: Option<Presence>,
    ) -> Result<(Option<Snapshot>, u64, Vec<(String, Presence)>)> {
        self.poll_peer(revision, ping, activity, presence, None)
    }

    /// Polls and also offers this guest's peer server and media to the room.
    pub fn poll_peer(
        &self,
        revision: u64,
        ping: Option<u32>,
        activity: Option<u8>,
        presence: Option<Presence>,
        peer: Option<PeerInfo>,
    ) -> Result<(Option<Snapshot>, u64, Vec<(String, Presence)>)> {
        self.poll_full(revision, ping, activity, presence, peer)
            .map(|answer| (answer.snapshot, answer.time, answer.presence))
    }

    fn check_snapshot(&self, snapshot: Option<Box<Snapshot>>) -> Result<Option<Snapshot>> {
        if let Some(mut snapshot) = snapshot {
            snapshot.scene.media.original_video = None;
            snapshot.scene.media.original_video_name = None;
            verify(&snapshot)?;
            lock(&self.target).id = snapshot.active_session.clone();
            Ok(Some(*snapshot))
        } else {
            Ok(None)
        }
    }

    pub fn edit(&self, edit: Edit) -> Result<()> {
        self.edit_once(edit, Uuid::new_v4().to_string())
    }

    /// Sends an edit identified by `operation`; sending it again never applies it twice.
    /// It goes over the live session when one is connected, else over its own connection.
    pub fn edit_once(&self, edit: Edit, operation: String) -> Result<()> {
        let target = lock(&self.target).clone();
        let edit = match session::call(&self.live, edit, operation.clone(), target.clone()) {
            session::Called::Done(result) => return result,
            session::Called::Offline(edit) => edit,
        };
        let mut wire = self.connect()?;
        wire.send(&Request::Edit {
            token: self.token.clone(),
            target: Some(target),
            edit: Box::new(edit),
            operation: Some(operation),
        })?;
        ensure!(
            matches!(wire.response()?, Response::Ok),
            "Room edit did not complete"
        );
        Ok(())
    }

    /// Offers this guest's peer server and media to the room over the live session, when
    /// this guest shares media.
    pub fn announce(&self, peer: PeerInfo) {
        if self.peer_sharing() || peer.port == 0 {
            session::announce(&self.live, peer);
        }
    }

    pub fn leave(&self) -> Result<()> {
        let mut wire = self.connect()?;
        wire.send(&Request::Leave {
            token: self.token.clone(),
        })?;
        ensure!(
            matches!(wire.response()?, Response::Ok),
            "Could not leave the room"
        );
        Ok(())
    }

    pub fn sync(&self, store: &Store, scene: &Scene) -> Result<()> {
        self.sync_progress(store, scene, &|_| {})
    }

    /// Until the first download finishes there is no live link to renew this guest's
    /// place. A single file can take much longer than the host's 60 s presence timeout.
    /// Dropping the sender wakes the worker on success, cancellation and errors.
    fn keep_alive(&self, mut revision: u64, interval: Duration) -> std::sync::mpsc::Sender<()> {
        use std::sync::mpsc::{channel, RecvTimeoutError};
        let (stop, wait) = channel();
        let guest = self.clone();
        std::thread::spawn(move || {
            while let Err(RecvTimeoutError::Timeout) = wait.recv_timeout(interval) {
                if let Ok(Some(snapshot)) = guest.poll(revision) {
                    revision = snapshot.revision;
                }
            }
        });
        stop
    }

    #[cfg(test)]
    pub(crate) fn sync_on_join(&self, store: &Store, snapshot: &Snapshot, cancel: &AtomicBool, progress: &dyn Fn(f32)) -> Result<()> {
        self.sync_media(store, &snapshot.scene, Some(snapshot.revision), cancel, progress)
    }

    /// Downloads missing scene media, reporting overall progress from 0 to 1. Files the host
    /// does not have are skipped and named at the end ([`MissingMedia`]).
    pub fn sync_progress(&self, store: &Store, scene: &Scene, progress: &dyn Fn(f32)) -> Result<()> {
        self.sync_media(store, scene, None, &AtomicBool::new(false), progress)
    }

    pub(crate) fn sync_media(&self, store: &Store, scene: &Scene, revision: Option<u64>, cancel: &AtomicBool, progress: &dyn Fn(f32)) -> Result<()> {
        let missing: Vec<&str> = scene
            .asset_refs()
            .into_iter()
            .filter(|name| self.needs_media(store, name) || revision.is_some() && name.starts_with("recordings/"))
            .collect();
        self.sync_files(store, &missing, revision, cancel, progress)
    }

    /// [`sync_media`](Self::sync_media) for the files with these names.
    pub(crate) fn sync_files(&self, store: &Store, missing: &[&str], revision: Option<u64>, cancel: &AtomicBool, progress: &dyn Fn(f32)) -> Result<()> {
        self.sync_files_progress(store, missing, revision, cancel, None, &|p| progress(p.fraction()))
    }

    pub fn upload(
        &self,
        store: &Store,
        line: u64,
        previous: Option<String>,
        take: Take,
    ) -> Result<()> {
        let target = lock(&self.target).clone();
        let name = take.asset.clone().context("Take has no recording")?;
        self.send_recording(store, &name, MAX_TAKE_BYTES / EARLIER_LIMIT, |asset| Request::Record {
            token: self.token.clone(),
            target: Some(target.clone()),
            line,
            previous: previous.clone(),
            take: Box::new(take.clone()),
            asset,
        })
    }
}

impl Guest {
    /// Uploads a Free recording held in `store` (`clip.asset`) and places it as `clip`.
    /// Sending it again after a lost answer installs it once (`clip.upload_id`).
    pub fn upload_clip(&self, store: &Store, clip: Clip) -> Result<()> {
        let target = lock(&self.target).clone();
        ensure!(self.protocol >= FREE_PROTOCOL, Error::Unsupported);
        self.send_recording(store, &clip.asset, crate::free::MAX_RECORDING_BYTES / EARLIER_LIMIT, |asset| Request::RecordClip {
            token: self.token.clone(),
            target: Some(target.clone()),
            clip: Box::new(clip.clone()),
            asset,
        })
    }

    /// Uploads the recording `name`. An earlier host takes at most `earlier` bytes, whatever
    /// the rate: one it refuses as larger goes out again at the rate of the mix.
    fn send_recording(&self, store: &Store, name: &str, earlier: u64, request: impl Fn(Asset) -> Request) -> Result<()> {
        let asset = store.describe(name)?;
        let sent = self.send_file(request(asset.clone()), File::open(store.path(name)?)?, asset.size);
        if asset.size > earlier
            && let Err(error) = &sent
            && Error::find(error) == Some(&Error::InvalidTake)
            && let Some((file, asset)) = at_mix_rate(store, name)?
        {
            let size = asset.size;
            return self.send_file(request(asset), file.reopen()?, size);
        }
        sent
    }

    fn send_file(&self, request: Request, file: File, size: u64) -> Result<()> {
        let mut wire = self.connect()?;
        wire.send(&request)?;
        match wire.response()? {
            Response::Ready => {}
            // The host already has this upload.
            Response::Ok => return Ok(()),
            _ => bail!("Host refused the recording upload"),
        }
        wire.send_file(file, size)?;
        ensure!(matches!(wire.response()?, Response::Ok), "Recording upload did not complete");
        Ok(())
    }
}

/// Checks a room snapshot from the host before it is shown: a valid scene whose media
/// stays inside the room's storage.
fn verify(snapshot: &Snapshot) -> Result<()> {
    snapshot.scene.validate()?;
    ensure!(
        snapshot
            .scene
            .asset_refs()
            .into_iter()
            .all(archive::safe_asset),
        "Invalid room media references"
    );
    Ok(())
}

/// Fetches a room file from another participant, verifying its size and hash.
fn fetch_from_peer(peer: &PeerHint, info: &Asset, target: &mut File, progress: &dyn Fn(u64) -> Result<()>) -> Result<()> {
    let address: SocketAddr = peer.address.parse()?;
    let key = hex::decode(&peer.key)?;
    ensure!(key.len() == 32, "Invalid peer key");
    let socket = TcpStream::connect_timeout(&address, Duration::from_millis(1500))?;
    // A participant that accepts but does not answer is given up quickly.
    let mut wire = Wire::connect_within(socket, &key, false, PEER_ANSWER)?;
    wire.send(&PeerRequest::Fetch { asset: info.path.clone() })?;
    match wire.response()? {
        Response::Asset(offered) => ensure!(offered.path == info.path && offered.size == info.size && offered.sha256 == info.sha256, "The peer has a different file"),
        _ => bail!("Unexpected peer response"),
    }
    wire.control.set_read_timeout(ROOM_TIMEOUT);
    wire.reader.receive_remaining(target, info, &mut PartialFile::default(), progress)?;
    target.flush()?;
    Ok(())
}

/// Serves this participant's copies of room media to other participants (`p2p`).
pub struct PeerServer {
    pub port: u16,
    pub public_key: String,
    allowed: Arc<Mutex<BTreeSet<String>>>,
    closed: Arc<AtomicBool>,
}

impl PeerServer {
    pub fn start(store: Store) -> Result<Self> {
        let server = TcpListener::bind(("0.0.0.0", 0))?;
        server.set_nonblocking(true)?;
        let port = server.local_addr()?.port();
        let keys = Builder::new(NOISE.parse()?).generate_keypair()?;
        let allowed = Arc::new(Mutex::new(BTreeSet::new()));
        let closed = Arc::new(AtomicBool::new(false));
        let (shared, stop) = (allowed.clone(), closed.clone());
        let gate = Gate::new(8, 4);
        std::thread::spawn(move || {
            while !stop.load(Ordering::Acquire) {
                match server.accept() {
                    Ok((socket, remote)) => {
                        let Some(ticket) = gate.admit(&socket, remote.ip()) else { continue };
                        let (store, key, allowed, closed) = (store.clone(), keys.private.clone(), shared.clone(), stop.clone());
                        std::thread::spawn(move || {
                            let serve = || -> Result<()> {
                                let mut wire = Wire::connect(socket, &key, true)?;
                                let PeerRequest::Fetch { asset } = wire.receive(64 * 1024)?;
                                ticket.started();
                                ensure!(!closed.load(Ordering::Acquire) && lock(&allowed).contains(&asset), "Asset is unavailable");
                                let info = describe_once(&store, &asset)?;
                                wire.send(&Response::Asset(info.clone()))?;
                                // Sharing turned off ends the transfers under way.
                                let file = Stoppable { inner: File::open(store.path(&info.path)?)?, stop: || closed.load(Ordering::Acquire) };
                                wire.send_file(file, info.size)
                            };
                            let _ = serve();
                            drop(ticket);
                        });
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        gate.expire();
                        std::thread::sleep(Duration::from_millis(30))
                    }
                    Err(_) => std::thread::sleep(Duration::from_millis(200)),
                }
            }
        });
        Ok(Self { port, public_key: hex::encode(keys.public), allowed, closed })
    }

    /// The room files this participant may share: those it holds of the current scene.
    pub fn set_shared(&self, assets: BTreeSet<String>) {
        *lock(&self.allowed) = assets;
    }

    pub fn info(&self) -> PeerInfo {
        PeerInfo { port: self.port, key: self.public_key.clone(), have: lock(&self.allowed).iter().cloned().collect() }
    }

    /// A handle that updates what this server shares from another thread.
    pub fn offer(&self) -> PeerOffer {
        PeerOffer { port: self.port, key: self.public_key.clone(), allowed: self.allowed.clone() }
    }
}

/// A file that stops reading once `stop` says so.
struct Stoppable<F> {
    inner: File,
    stop: F,
}

impl<F: Fn() -> bool> Read for Stoppable<F> {
    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        if (self.stop)() {
            return Err(std::io::Error::other("Sharing stopped"));
        }
        self.inner.read(buffer)
    }
}

/// Updates what a [`PeerServer`] shares; it checks the disk, so it runs in the background.
#[derive(Clone)]
pub struct PeerOffer {
    port: u16,
    key: String,
    allowed: Arc<Mutex<BTreeSet<String>>>,
}

impl PeerOffer {
    /// Shares the `assets` this participant holds in `store` and describes the offer. Files are
    /// read here for their hashes: who asks for one waits [`PEER_ANSWER`] only.
    pub fn share(&self, store: &Store, assets: Vec<String>) -> PeerInfo {
        let held: BTreeSet<String> = assets
            .into_iter()
            .filter(|name| store.path(name).is_ok_and(|path| path.is_file()))
            .collect();
        let have = held.iter().cloned().collect();
        for name in &held {
            let _ = describe_once(store, name);
        }
        *lock(&self.allowed) = held;
        PeerInfo { port: self.port, key: self.key.clone(), have }
    }
}

impl Drop for PeerServer {
    fn drop(&mut self) {
        self.closed.store(true, Ordering::Release);
    }
}

#[cfg(test)]
mod transfer_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{editor::PresetOp, model::EditorMode};

    #[test]
    fn initial_download_renews_presence_before_the_live_link_starts() -> Result<()> {
        let workspace = tempfile::tempdir()?;
        let (host, guest, _) = claimed_room(workspace.path())?;
        let revision = host.snapshot().revision;
        let seen = || lock(&host.state).clients[&guest.token].seen;
        let before = seen();
        let _keep_alive = guest.keep_alive(revision, Duration::from_millis(20));
        let deadline = Instant::now() + Duration::from_secs(5);
        while seen() == before {
            ensure!(Instant::now() < deadline, "guest presence was never renewed");
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(host.snapshot().revision, revision);
        Ok(())
    }

    #[test]
    fn cancelled_initial_download_does_not_publish_a_partial_file() -> Result<()> {
        let workspace = tempfile::tempdir()?;
        let store = Store::new(workspace.path().join("host"))?;
        let (name, file) = store.allocate("mp4", false)?;
        file.as_file().set_len((CHUNK * 3) as u64)?;
        store.commit(&name, file)?;
        let mut scene = Scene::new("Studio".into());
        scene.media.video = Some(name.clone());
        let host = Host::start(0, "Alice".into(), scene, store)?;
        let guest = Guest::join(&host.invite("127.0.0.1"), &host.code, "Bob")?;
        let local = Store::new(workspace.path().join("guest"))?;
        let snapshot = guest.poll(0)?.context("snapshot")?;
        let cancel = AtomicBool::new(false);
        let result = guest.sync_on_join(&local, &snapshot, &cancel, &|_| cancel.store(true, Ordering::Relaxed));
        assert!(cancel.load(Ordering::Relaxed) && result.is_err());
        assert!(!local.path(&name)?.exists());
        Ok(())
    }

    #[test]
    fn guests_report_ping_and_progress_and_get_the_host_clock() -> Result<()> {
        let workspace = tempfile::tempdir()?;
        let store = Store::new(workspace.path().join("assets"))?;
        let host = Host::start(0, "Alice".into(), Scene::new("Studio".into()), store)?;
        let guest = Guest::join(&host.invite("127.0.0.1"), &host.code, "Bob")?;
        let before = timestamp_ms();
        let (_, time) = guest.poll_with(0, Some(42), Some(55))?;
        assert!(time >= before && time <= timestamp_ms() + 1);
        let peer = host.snapshot().signals.peers.get("Bob").cloned().context("peer")?;
        assert_eq!((peer.ping, peer.activity), (Some(42), Some(55)));
        Ok(())
    }

    #[test]
    fn status_and_session_times_do_not_resend_the_scene_but_edits_do() -> Result<()> {
        let workspace = tempfile::tempdir()?;
        let store = Store::new(workspace.path().join("assets"))?;
        let mut scene = Scene::new("Studio".into());
        scene.roles.push("Hero".into());
        let host = Host::start(0, "Alice".into(), scene, store)?;
        let woken = Arc::new(AtomicUsize::new(0));
        let counter = woken.clone();
        host.set_waker(move || {
            counter.fetch_add(1, Ordering::Relaxed);
        });
        let guest = Guest::join(&host.invite("127.0.0.1"), &host.code, "Bob")?;
        let revision = guest.poll_full(0, None, None, None, None)?.snapshot.context("snapshot")?.revision;
        let woken_before = woken.load(Ordering::Relaxed);
        for (ping, activity) in [(Some(12), None), (Some(87), Some(10)), (Some(250), Some(90)), (None, None)] {
            let answer = guest.poll_full(revision, ping, activity, None, None)?;
            assert!(answer.snapshot.is_none(), "A status change does not resend the scene");
            let bob = answer.peers.get("Bob").context("peer")?;
            assert_eq!((bob.ping, bob.activity), (ping, activity));
            assert_eq!(host.peers().get("Bob").map(|peer| peer.ping), Some(ping));
        }
        assert_eq!(host.snapshot().revision, revision);
        assert!(woken.load(Ordering::Relaxed) > woken_before, "The host window hears about status changes");
        // Session lists resend only for what guests see: a later save in the same minute does not.
        let entry = |modified: u64| crate::workspace::Entry {
            id: "a".into(),
            title: "Scene".into(),
            modified,
            kind: String::new(),
            lines: 1,
            recorded: 0,
            takes: 0,
            free: false,
            clips: 0,
        };
        host.set_sessions(vec![entry(120_000)], Some("a".into()));
        let listed = host.snapshot().revision;
        host.set_sessions(vec![entry(150_000)], Some("a".into()));
        assert_eq!(host.snapshot().revision, listed);
        host.set_sessions(vec![entry(185_000)], Some("a".into()));
        assert_eq!(host.snapshot().revision, listed + 1);
        // Edits still do.
        let revision = host.snapshot().revision;
        guest.poll(0)?;
        guest.edit(Edit::ClaimRole { role: "Hero".into(), release: false })?;
        let answer = guest.poll_full(revision, Some(12), None, None, None)?;
        assert!(answer.snapshot.is_some_and(|snapshot| snapshot.revision > revision));
        Ok(())
    }

    #[test]
    fn structural_edits_are_undone_per_author() -> Result<()> {
        let workspace = tempfile::tempdir()?;
        let store = Store::new(workspace.path().join("assets"))?;
        let mut scene = Scene::new("Studio".into());
        scene.editor_mode = EditorMode::Edit;
        scene.roles = vec!["Hero".into(), "Friend".into()];
        for (id, role) in [(1, "Hero"), (2, "Friend")] {
            scene.lines.push(Line { id, character: role.into(), start: id as f64, end: id as f64 + 0.5, ..Line::default() });
        }
        let host = Host::start(0, "Alice".into(), scene, store)?;
        let guest = Guest::join(&host.invite("127.0.0.1"), &host.code, "Bob")?;
        guest.edit(Edit::Scene(SceneOp::DeleteLines(vec![1])))?;
        host.apply(Edit::Scene(SceneOp::RenameTrack { from: "Friend".into(), to: "Buddy".into() }))?;
        guest.edit(Edit::UndoCaptionEdit)?;
        let snapshot = host.snapshot();
        assert!(snapshot.scene.lines.iter().any(|line| line.id == 1), "Bob's deletion is undone");
        assert!(snapshot.scene.lines.iter().any(|line| line.character == "Buddy"), "Alice's rename stays");
        host.apply(Edit::UndoCaptionEdit)?;
        assert!(host.snapshot().scene.lines.iter().any(|line| line.character == "Friend"));
        assert!(guest.edit(Edit::UndoCaptionEdit).err().is_some_and(|error| Error::find(&error) == Some(&Error::NothingToUndo)));
        guest.edit(Edit::Scene(SceneOp::DeleteTrack { role: "Hero".into(), transfer: Some("Friend".into()) }))?;
        guest.edit(Edit::UndoCaptionEdit)?;
        let restored = host.snapshot();
        assert_eq!(restored.scene.lines.iter().find(|line| line.id == 1).map(|line| line.character.as_str()), Some("Hero"));
        assert_eq!(editor::track_order(&restored.scene)[0], "Hero");
        Ok(())
    }

    #[test]
    fn the_same_edits_give_the_same_scene_alone_and_in_a_room() -> Result<()> {
        let workspace = tempfile::tempdir()?;
        let mut scene = Scene::new("Studio".into());
        scene.roles = vec!["Hero".into(), "Friend".into()];
        for (id, role) in [(1, "Hero"), (2, "Friend"), (3, "Hero")] {
            scene.lines.push(Line { id, character: role.into(), start: id as f64, end: id as f64 + 0.5, ..Line::default() });
        }
        let mut alone = State::new("Alice".into(), scene.clone(), Vec::new());
        let host = Host::start(0, "Alice".into(), scene.clone(), Store::new(workspace.path().join("assets"))?)?;
        let guest = Guest::join(&host.invite("127.0.0.1"), &host.code, "Bob")?;
        let mut caption = Patch::line(&scene.lines[0], &scene.lines[0]);
        caption.value.caption = "Hello".into();
        let take = Take { asset: Some("recordings/take.wav".into()), id: Some("take".into()), duration: Some(0.4), ..Take::default() };
        let edits = [
            Edit::SetEditMode(true),
            Edit::PatchLines(vec![caption]),
            Edit::Scene(SceneOp::CreateLine(Line { character: "Friend".into(), start: 4.0, end: 4.5, ..Line::default() })),
            Edit::Scene(SceneOp::DeleteLines(vec![2])),
            Edit::SetTitle("Renamed".into()),
            Edit::ImportLines(vec![Line { character: "Stranger".into(), start: 6.0, end: 7.0, ..Line::default() }]),
            Edit::Scene(SceneOp::RenameTrack { from: "Friend".into(), to: "Buddy".into() }),
            Edit::UndoCaptionEdit,
            Edit::UndoCaptionEdit,
            Edit::Redo,
            Edit::Scene(SceneOp::DeleteTrack { role: "Hero".into(), transfer: None }),
            Edit::UndoCaptionEdit,
            Edit::SetEditMode(false),
            Edit::InstallTake { line: 3, previous: None, take: Box::new(take) },
            Edit::BlindMode(true),
            Edit::ClaimRole { role: "Hero".into(), release: false },
        ];
        for edit in edits {
            let (one, room) = (alone.edit("Alice", edit.clone(), true), host.apply(edit.clone()));
            assert_eq!(one.is_ok(), room.is_ok(), "{edit:?}");
            one?;
        }
        let room = host.snapshot();
        assert_eq!((alone.scene(), alone.trash()), (&room.scene, room.trash.as_slice()));
        assert!(room.trash.iter().any(|line| line.id == 2) && room.scene.title == "Renamed");
        assert_eq!(guest.poll(0)?.context("snapshot")?.scene, room.scene);
        // A guest undoes and redoes its own edits.
        guest.edit(Edit::ClaimRole { role: "Friend".into(), release: false })?;
        guest.edit(Edit::UndoCaptionEdit)?;
        assert!(host.snapshot().scene.role_claims.get("Friend").is_none());
        assert!(guest.can_redo());
        guest.edit(Edit::Redo)?;
        assert_eq!(host.snapshot().scene.role_claims.get("Friend").map(String::as_str), Some("Bob"));
        Ok(())
    }

    #[test]
    fn voice_presets_follow_owners_and_role_claims() -> Result<()> {
        let workspace = tempfile::tempdir()?;
        let store = Store::new(workspace.path().join("assets"))?;
        let mut scene = Scene::new("Studio".into());
        scene.roles = vec!["Hero".into(), "Friend".into()];
        scene.lines.push(Line { id: 1, character: "Hero".into(), start: 1.0, end: 2.0, ..Line::default() });
        let host = Host::start(0, "Alice".into(), scene, store)?;
        let guest = Guest::join(&host.invite("127.0.0.1"), &host.code, "Bob")?;
        let create = PresetOp::Create {
            id: "p1".into(),
            name: "Radio voice".into(),
            icon: None,
            effects: vec![crate::model::Effect::new(crate::model::EffectKind::Radio)],
            pitch: None,
            created_by: "Alice".into(),
        };
        guest.edit(Edit::Scene(SceneOp::Preset(create)))?;
        assert_eq!(host.snapshot().scene.voice_presets["p1"].created_by, "Bob", "The host records the real author");
        let named = |name: &str| Edit::Scene(SceneOp::Preset(PresetOp::Rename { id: "p1".into(), name: name.into() }));
        guest.edit(named("Walkie"))?;
        assert!(guest.edit(named("Hero")).is_err(), "Role names are reserved");
        let voice = || Edit::Scene(SceneOp::RoleVoice { role: "Hero".into(), effects: Vec::new(), pitch: 2.0, icon: None });
        assert!(guest.edit(voice()).is_err(), "Only the role's owner or a moderator");
        guest.edit(Edit::ClaimRole { role: "Hero".into(), release: false })?;
        guest.edit(voice())?;
        assert_eq!(crate::voice::role_voice(&host.snapshot().scene, "Hero").0, 2.0);
        guest.edit(Edit::UndoCaptionEdit)?;
        assert_eq!(crate::voice::role_voice(&host.snapshot().scene, "Hero").0, 0.0);
        host.apply(Edit::Scene(SceneOp::Preset(PresetOp::Delete { id: "p1".into() })))?;
        assert!(!host.snapshot().scene.voice_presets.contains_key("p1"));
        Ok(())
    }

    #[test]
    fn presence_travels_without_new_revisions() -> Result<()> {
        let workspace = tempfile::tempdir()?;
        let store = Store::new(workspace.path().join("assets"))?;
        let mut scene = Scene::new("Studio".into());
        scene.roles = vec!["Hero".into()];
        scene.lines.push(Line { id: 1, character: "Hero".into(), start: 1.0, end: 2.0, ..Line::default() });
        let host = Host::start(0, "Alice".into(), scene, store)?;
        let guest = Guest::join(&host.invite("127.0.0.1"), &host.code, "Bob")?;
        let revision = host.snapshot().revision;
        let pointer = Presence {
            selection: vec![1],
            cursor: Some(Cursor { time: 1.5, row_type: "role".into(), row_key: "Hero".into(), y: 0.5 }),
            editing: Vec::new(),
            clips: Vec::new(),
            busy: None,
        };
        let (_, _, others) = guest.poll_presence(revision, None, None, Some(pointer.clone()))?;
        assert!(others.is_empty());
        let seen = host.presence(Some(Presence { selection: vec![1], ..Presence::default() }));
        assert_eq!(seen, vec![("Bob".to_owned(), pointer)]);
        let (snapshot, active) = host.save_state();
        assert_eq!(snapshot.revision, revision);
        assert_eq!(active, seen.into_iter().collect());
        assert_eq!(host.snapshot().revision, revision, "Presence does not resend the scene");
        let invalid = Presence { cursor: Some(Cursor { time: 1.0, row_type: "role".into(), row_key: "Nobody".into(), y: 0.5 }), ..Presence::default() };
        let (_, _, others) = guest.poll_presence(revision, None, None, Some(invalid))?;
        assert_eq!(others, vec![("Alice".to_owned(), Presence { selection: vec![1], ..Presence::default() })]);
        assert_eq!(host.presence(None)[0].1.cursor.as_ref().map(|cursor| cursor.row_key.as_str()), Some("Hero"), "Invalid pointers are ignored");
        let entry = crate::workspace::Entry { id: "s1".into(), title: "Episode".into(), modified: 1, kind: "custom".into(), lines: 1, recorded: 0, takes: 0, free: false, clips: 0 };
        host.set_sessions(vec![entry.clone()], Some("s1".into()));
        let snapshot = guest.poll(0)?.context("snapshot")?;
        assert_eq!((snapshot.sessions, snapshot.active_session), (vec![entry], Some("s1".to_owned())));
        Ok(())
    }

    #[test]
    fn replayed_edits_apply_once_and_refusals_are_typed() -> Result<()> {
        let workspace = tempfile::tempdir()?;
        let store = Store::new(workspace.path().join("assets"))?;
        let host = Host::start(0, "Alice".into(), Scene::new("Studio".into()), store)?;
        let guest = Guest::join(&host.invite("127.0.0.1"), &host.code, "Bob")?;
        guest.edit_once(Edit::Chat("Hello".into()), "op-1".into())?;
        guest.edit_once(Edit::Chat("Hello".into()), "op-1".into())?;
        assert_eq!(host.snapshot().chat.iter().filter(|message| message.text == "Hello").count(), 1);
        let refused = guest.edit(Edit::RandomCast).err().context("Guests cannot cast")?;
        assert!(matches!(Error::find(&refused), Some(Error::Other(_))));
        Ok(())
    }

    #[test]
    fn refusals_are_typed_for_new_guests_and_text_for_earlier_ones() -> Result<()> {
        let workspace = tempfile::tempdir()?;
        let mut scene = Scene::new("Studio".into());
        scene.editor_mode = EditorMode::Edit;
        scene.roles = vec!["Hero".into()];
        scene.lines.push(Line { id: 1, character: "Hero".into(), caption: "Hi".into(), start: 1.0, end: 2.0, ..Line::default() });
        let host = Host::start(0, "Alice".into(), scene, Store::new(workspace.path().join("assets"))?)?;
        let invite = host.invite("127.0.0.1");
        let new = Guest::join(&invite, &host.code, "Bob")?;
        let old = Guest::join_at(&invite, &host.code, "Carol", "device-c", 4)?;
        assert!(new.can_redo() && !old.can_redo());
        // The host words each refusal for the guest: typed from protocol 5, text before.
        let locked = anyhow::Error::new(Error::Locked { by: "Bob".into() });
        assert!(matches!(refusal(&locked, 5), Response::Failed { error: Error::Locked { .. }, .. }));
        assert!(matches!(refusal(&locked, 4), Response::Error(text) if text == "editor.locked|Bob"));
        assert!(matches!(refusal(&anyhow::anyhow!("Timings are locked"), 5), Response::Failed { error: Error::Other(_), .. }));
        // Both read the same reasons, the earlier guest from the text alone.
        let revision = host.snapshot().revision;
        new.poll_presence(revision, None, None, Some(Presence { editing: vec![1], ..Presence::default() }))?;
        let line = host.snapshot().scene.lines[0].clone();
        let patch = |caption: &str| {
            let mut patch = Patch::line(&line, &line);
            patch.value.caption = caption.into();
            Edit::PatchLines(vec![patch])
        };
        let refused = old.edit(patch("Carol's")).err().context("The line is leased")?;
        assert_eq!(Error::find(&refused), Some(&Error::Locked { by: "Bob".into() }));
        for guest in [&new, &old] {
            let error = guest.edit(Edit::UndoCaptionEdit).err().context("Nothing was edited")?;
            assert_eq!(Error::find(&error), Some(&Error::NothingToUndo));
        }
        host.apply(Edit::DisconnectParticipant("Carol".into()))?;
        assert_eq!(Error::find(&old.poll(0).err().context("Carol was removed")?), Some(&Error::Removed));
        Ok(())
    }

    #[test]
    fn edit_leases_block_other_participants() -> Result<()> {
        let workspace = tempfile::tempdir()?;
        let store = Store::new(workspace.path().join("assets"))?;
        let mut scene = Scene::new("Studio".into());
        scene.editor_mode = EditorMode::Edit;
        scene.roles = vec!["Hero".into()];
        scene.lines.push(Line { id: 1, character: "Hero".into(), caption: "Hi".into(), start: 1.0, end: 2.0, ..Line::default() });
        let host = Host::start(0, "Alice".into(), scene, store)?;
        let guest = Guest::join(&host.invite("127.0.0.1"), &host.code, "Bob")?;
        let revision = host.snapshot().revision;
        guest.poll_presence(revision, None, None, Some(Presence { editing: vec![1], ..Presence::default() }))?;
        let line = host.snapshot().scene.lines[0].clone();
        let mut changed = line.clone();
        changed.caption = "Hello".into();
        let refused = host.apply(Edit::UpdateLine { expected: line.clone(), line: changed.clone() });
        assert!(refused.err().is_some_and(|error| Error::find(&error) == Some(&Error::Locked { by: "Bob".into() })));
        guest.edit(Edit::PatchLines(vec![Patch { id: 1, expected: (&line).into(), value: (&changed).into() }]))?;
        guest.poll_presence(revision, None, None, Some(Presence::default()))?;
        let mut again = changed.clone();
        again.caption = "Hey".into();
        host.apply(Edit::UpdateLine { expected: changed, line: again })?;
        Ok(())
    }

    #[test]
    fn blind_mode_preferences_and_reveal() -> Result<()> {
        let workspace = tempfile::tempdir()?;
        let store = Store::new(workspace.path().join("assets"))?;
        let mut scene = Scene::new("Studio".into());
        scene.roles = vec!["Hero".into()];
        let host = Host::start(0, "Alice".into(), scene, store)?;
        let guest = Guest::join(&host.invite("127.0.0.1"), &host.code, "Bob")?;
        assert!(guest.edit(Edit::BlindMode(true)).is_err(), "Only moderators switch Blind Mode");
        host.apply(Edit::BlindMode(true))?;
        assert!(host.snapshot().scene.blind_mode);
        guest.edit(Edit::BlindPreference(true))?;
        assert_eq!(host.snapshot().scene.blind_players, ["Bob"]);
        guest.edit(Edit::Rename("Bobby".into()))?;
        assert_eq!(host.snapshot().scene.blind_players, ["Bobby"]);
        guest.edit(Edit::BlindPreference(false))?;
        assert!(host.snapshot().scene.blind_players.is_empty());
        assert!(guest.edit(Edit::RevealTakes).is_err());
        host.apply(Edit::RevealTakes)?;
        assert!(host.snapshot().chat.iter().any(|message| message.system.as_deref() == Some("system.takesRevealed")));
        Ok(())
    }

    #[test]
    fn removal_rename_presence_and_retake_notices() -> Result<()> {
        let workspace = tempfile::tempdir()?;
        let store = Store::new(workspace.path().join("assets"))?;
        let mut scene = Scene::new("Studio".into());
        scene.roles = vec!["Hero".into()];
        scene.lines.push(Line { id: 1, character: "Hero".into(), caption: "Hi".into(), start: 1.0, end: 2.0, ..Line::default() });
        scene.lines[0].take = Take { asset: Some("recordings/a.wav".into()), id: Some("t".into()), recorded_by: Some("Bob".into()), ..Take::default() };
        let host = Host::start(0, "Alice".into(), scene, store)?;
        let invite = host.invite("127.0.0.1");
        let bob = Guest::join_as(&invite, &host.code, "Bob", "device-b")?;
        bob.edit(Edit::ClaimRole { role: "Hero".into(), release: false })?;
        bob.edit(Edit::Recording(Some(1)))?;
        assert_eq!(host.snapshot().signals.recording.get("Bob"), Some(&1));
        bob.edit(Edit::Rename("Robert".into()))?;
        let renamed = host.snapshot();
        assert_eq!(renamed.scene.role_claims.get("Hero").map(String::as_str), Some("Robert"));
        assert_eq!(renamed.signals.recording.get("Robert"), Some(&1));
        assert!(renamed.participants.contains(&"Robert".to_owned()));
        // The host asks for a retake: the take author gets a notice.
        let line = renamed.scene.lines[0].clone();
        let mut flagged = line.clone();
        flagged.needs_retake = true;
        flagged.retake_comment = Some("Louder".into());
        host.apply(Edit::UpdateLine { expected: line, line: flagged })?;
        let notice = host.snapshot().signals.notices.last().cloned().context("notice")?;
        assert_eq!((notice.to.as_str(), notice.by.as_str(), notice.comment.as_str()), ("Robert", "Alice", "Louder"));
        // Removal bans the device until the host lets it back.
        host.apply(Edit::DisconnectParticipant("Robert".into()))?;
        assert_eq!(Error::find(&bob.poll(0).unwrap_err()), Some(&Error::Removed));
        assert!(Guest::join_as(&invite, &host.code, "Bob", "device-b").err().is_some_and(|error| Error::find(&error) == Some(&Error::Removed)));
        assert_eq!(host.snapshot().signals.banned, 1);
        host.apply(Edit::UnbanAll)?;
        Guest::join_as(&invite, &host.code, "Bob", "device-b")?;
        // Wrong codes are throttled for everyone.
        for _ in 0..FAILURE_LIMIT {
            assert!(Guest::join(&invite, "wrong", "Eve").is_err());
        }
        assert!(Guest::join(&invite, &host.code, "Eve").err().is_some_and(|error| format!("{error:#}").contains("Too many")));
        Ok(())
    }

    #[test]
    fn guests_edit_structure_in_edit_mode_and_manage_own_takes() -> Result<()> {
        let workspace = tempfile::tempdir()?;
        let store = Store::new(workspace.path().join("assets"))?;
        let mut scene = Scene::new("Studio".into());
        scene.roles = vec!["Hero".into(), "Friend".into()];
        for (id, role) in [(1, "Hero"), (2, "Friend")] {
            scene.lines.push(Line { id, character: role.into(), caption: "Line".into(), start: id as f64, end: id as f64 + 0.5, ..Line::default() });
        }
        scene.lines[0].take = Take { asset: Some("recordings/a.wav".into()), id: Some("t1".into()), recorded_by: Some("Bob".into()), ..Take::default() };
        let host = Host::start(0, "Alice".into(), scene, store)?;
        let guest = Guest::join(&host.invite("127.0.0.1"), &host.code, "Bob")?;
        let create = Edit::Scene(SceneOp::CreateLine(Line { id: 1, character: "Narrator".into(), start: 5.0, end: 6.0, ..Line::default() }));
        assert!(guest.edit(create.clone()).is_err(), "Dub mode refuses guest structure edits");
        host.apply(Edit::SetEditMode(true))?;
        guest.edit(create)?;
        let snapshot = host.snapshot();
        assert_eq!(snapshot.scene.lines.len(), 3);
        assert!(snapshot.scene.lines.iter().any(|line| line.id == 3 && line.character == "Narrator"));
        guest.edit(Edit::Scene(SceneOp::DeleteLines(vec![2])))?;
        assert_eq!(guest.poll(0)?.context("snapshot")?.trash.len(), 1);
        assert!(guest.edit(Edit::Scene(SceneOp::RestoreLines(vec![2]))).is_err(), "Only moderators restore");
        host.apply(Edit::Scene(SceneOp::RestoreLines(vec![2])))?;
        assert!(host.snapshot().scene.lines.iter().any(|line| line.id == 2));
        guest.edit(Edit::Scene(SceneOp::RenameTrack { from: "Narrator".into(), to: "Hero".into() }))?;
        assert!(host.snapshot().scene.lines.iter().all(|line| line.character != "Narrator"));
        assert!(guest.edit(Edit::Scene(SceneOp::PurgeLines(vec![2]))).is_err(), "Only the host purges");

        // The recording author may remove their take; another line stays protected.
        host.apply(Edit::SetEditMode(false))?;
        let line = host.snapshot().scene.lines.into_iter().find(|line| line.id == 1).context("line")?;
        let mut cleared = line.clone();
        cleared.take = Take::default();
        guest.edit(Edit::UpdateLine { expected: line, line: cleared })?;
        assert!(host.snapshot().scene.lines.iter().find(|line| line.id == 1).is_some_and(|line| line.take.asset.is_none()));
        let other = host.snapshot().scene.lines.into_iter().find(|line| line.id == 2).context("line")?;
        let mut changed = other.clone();
        changed.caption = "Hijack".into();
        assert!(guest.edit(Edit::UpdateLine { expected: other, line: changed }).is_err());
        Ok(())
    }

    #[test]
    fn several_line_updates_apply_all_or_nothing() -> Result<()> {
        let workspace = tempfile::tempdir()?;
        let store = Store::new(workspace.path().join("assets"))?;
        let mut scene = Scene::new("Studio".into());
        scene.roles = vec!["Hero".into(), "Friend".into()];
        for (id, role) in [(1, "Hero"), (2, "Hero"), (3, "Friend")] {
            scene.lines.push(Line { id, character: role.into(), caption: "Line".into(), start: id as f64, end: id as f64 + 0.5, ..Line::default() });
        }
        let host = Host::start(0, "Alice".into(), scene, store)?;
        let guest = Guest::join(&host.invite("127.0.0.1"), &host.code, "Bob")?;
        guest.edit(Edit::ClaimRole { role: "Hero".into(), release: false })?;
        let lines = host.snapshot().scene.lines;
        let recaption = |line: &Line| (line.clone(), Line { caption: "Again".into(), ..line.clone() });
        // The Friend line is not Bob's, so nothing changes.
        assert!(guest.edit(Edit::UpdateLines(lines.iter().map(recaption).collect())).is_err());
        assert_eq!(host.snapshot().scene.lines, lines);
        guest.edit(Edit::UpdateLines(lines[..2].iter().map(recaption).collect()))?;
        let after = host.snapshot().scene.lines;
        assert!(after[..2].iter().all(|line| line.caption == "Again"));
        assert_eq!(after[2], lines[2]);
        Ok(())
    }

    #[test]
    fn host_controls_cast_pause_and_watch_for_the_room() -> Result<()> {
        let workspace = tempfile::tempdir()?;
        let store = Store::new(workspace.path().join("assets"))?;
        let mut scene = Scene::new("Studio".into());
        scene.roles = vec!["Hero".into(), "Friend".into()];
        for (id, role) in [(1, "Hero"), (2, "Friend"), (3, "Hero")] {
            scene.lines.push(Line {
                id,
                character: role.into(),
                caption: "Line".into(),
                start: id as f64,
                end: id as f64 + 0.5,
                ..Line::default()
            });
        }
        let host = Host::start(0, "Alice".into(), scene, store)?;
        let guest = Guest::join(&host.invite("127.0.0.1"), &host.code, "Bob")?;
        assert!(guest.edit(Edit::RandomCast).is_err());
        assert!(guest.edit(Edit::WatchStart { position: 0.0, rate: 1.0 }).is_err());

        host.apply(Edit::RandomCast)?;
        let cast = host.snapshot();
        assert_eq!(cast.scene.role_claims.len(), 2);
        let owners: BTreeSet<_> = cast.scene.role_claims.values().cloned().collect();
        assert_eq!(owners, BTreeSet::from(["Alice".to_owned(), "Bob".to_owned()]));
        assert!(cast.scene.lines.iter().all(|line| line.claimed_by.is_some()));
        assert_eq!(cast.chat.last().unwrap().system.as_deref(), Some("system.randomCast"));

        host.apply(Edit::ResetClaims)?;
        let reset = host.snapshot();
        assert!(reset.scene.role_claims.is_empty());
        assert!(reset.scene.lines.iter().all(|line| line.claimed_by.is_none()));

        host.apply(Edit::SetModerator { participant: "Bob".into(), enabled: true })?;
        guest.edit(Edit::ForcePause)?;
        let paused = guest.poll(0)?.context("snapshot")?;
        assert_eq!((paused.signals.pause, paused.signals.pause_by.as_str()), (1, "Bob"));

        host.apply(Edit::WatchStart { position: 2.0, rate: 1.5 })?;
        let watch = guest.poll(0)?.context("snapshot")?.signals.watch.context("watch")?;
        assert!(watch.playing && watch.position == 2.0 && watch.rate == 1.5);
        assert!(watch.at >= timestamp_ms() + WATCH_COUNTDOWN_MS - 1_000);
        assert!(host.apply(Edit::WatchStart { position: 0.0, rate: 0.5 }).is_err());
        host.apply(Edit::WatchSync { playing: false, position: 4.0, rate: 1.0 })?;
        let synced = host.snapshot().signals.watch.context("watch")?;
        assert!(!synced.playing && synced.position == 4.0 && synced.serial == watch.serial);
        host.apply(Edit::WatchStop)?;
        assert!(guest.poll(0)?.context("snapshot")?.signals.watch.is_none());
        Ok(())
    }

    #[test]
    fn guests_share_room_media_with_each_other() -> Result<()> {
        let workspace = tempfile::tempdir()?;
        let host_store = Store::new(workspace.path().join("host"))?;
        let source = workspace.path().join("background.wav");
        std::fs::write(&source, vec![7u8; 300_000])?;
        let mut scene = Scene::new("Studio".into());
        scene.media.backing = Some(host_store.add(&source, false)?);
        let host = Host::start(0, "Alice".into(), scene, host_store)?;
        let invite = host.invite("127.0.0.1");
        let (first, second) = (Guest::join(&invite, &host.code, "Bob")?, Guest::join(&invite, &host.code, "Cid")?);
        for guest in [&first, &second] {
            guest.set_peer_sharing(true);
        }
        let (store_b, store_c) = (Store::new(workspace.path().join("b"))?, Store::new(workspace.path().join("c"))?);
        let snapshot = first.poll(0)?.context("snapshot")?;
        first.sync(&store_b, &snapshot.scene)?;
        assert_eq!(first.peer_downloads(), 0, "The first guest downloads from the host");
        let server = PeerServer::start(store_b.clone())?;
        server.set_shared(snapshot.scene.asset_refs().into_iter().map(str::to_owned).collect());
        first.poll_peer(snapshot.revision, None, None, None, Some(server.info()))?;
        second.sync(&store_c, &snapshot.scene)?;
        assert_eq!(second.peer_downloads(), 1, "The second guest gets the file from the first");
        let name = snapshot.scene.media.backing.clone().context("backing")?;
        assert_eq!(std::fs::read(store_c.path(&name)?)?, vec![7u8; 300_000]);
        Ok(())
    }

    #[test]
    fn retried_take_uploads_install_once() -> Result<()> {
        let workspace = tempfile::tempdir()?;
        let store = Store::new(workspace.path().join("host"))?;
        let mut scene = Scene::new("Studio".into());
        scene.roles.push("Narrator".into());
        scene.lines.push(Line { id: 1, character: "Narrator".into(), start: 1.0, end: 2.0, ..Line::default() });
        let host = Host::start(0, "Alice".into(), scene, store)?;
        let guest = Guest::join(&host.invite("127.0.0.1"), &host.code, "Bob")?;
        guest.edit(Edit::ClaimRole { role: "Narrator".into(), release: false })?;
        let local = Store::new(workspace.path().join("guest"))?;
        let (name, mut temp) = local.allocate("wav", true)?;
        {
            let spec = hound::WavSpec { channels: 1, sample_rate: 48_000, bits_per_sample: 16, sample_format: hound::SampleFormat::Int };
            let mut writer = hound::WavWriter::new(temp.as_file_mut(), spec)?;
            for index in 0..4_800 {
                writer.write_sample(((index % 100) as i16 - 50) * 100)?;
            }
            writer.finalize()?;
        }
        local.commit(&name, temp)?;
        let take = Take { asset: Some(name), upload_id: Some("upload-1".into()), ..Take::default() };
        guest.upload(&local, 1, None, take.clone())?;
        // The answer was lost: the queue sends the same upload again.
        guest.upload(&local, 1, None, take)?;
        let line = host.snapshot().scene.lines[0].clone();
        assert_eq!(line.take.upload_id.as_deref(), Some("upload-1"));
        assert!(line.take_history.is_empty(), "The retry did not install a second take");
        host.apply(Edit::SetEditMode(true))?;
        let next = Take { asset: line.take.asset.clone(), upload_id: Some("upload-2".into()), ..Take::default() };
        assert!(guest.upload(&local, 1, line.take.id.clone(), next).is_err(), "Edit mode holds new takes");
        Ok(())
    }

    pub(super) fn claimed_room(workspace: &std::path::Path) -> Result<(Host, Guest, Store)> {
        let store = Store::new(workspace.join("host"))?;
        let mut scene = Scene::new("Studio".into());
        scene.roles.push("Narrator".into());
        scene.lines.push(Line { id: 1, character: "Narrator".into(), start: 1.0, end: 2.0, ..Line::default() });
        let host = Host::start(0, "Alice".into(), scene, store)?;
        let guest = Guest::join(&host.invite("127.0.0.1"), &host.code, "Bob")?;
        guest.edit(Edit::ClaimRole { role: "Narrator".into(), release: false })?;
        let local = Store::new(workspace.join("guest"))?;
        Ok((host, guest, local))
    }

    pub(super) fn wav(store: &Store) -> Result<String> {
        let (name, mut temp) = store.allocate("wav", true)?;
        {
            let spec = hound::WavSpec { channels: 1, sample_rate: 48_000, bits_per_sample: 16, sample_format: hound::SampleFormat::Int };
            let mut writer = hound::WavWriter::new(temp.as_file_mut(), spec)?;
            for index in 0..4_800 {
                writer.write_sample(((index % 100) as i16 - 50) * 100)?;
            }
            writer.finalize()?;
        }
        store.commit(&name, temp)?;
        Ok(name)
    }

    #[test]
    fn rejoining_with_stale_audio_repairs_it_with_new_and_older_hosts() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let (host, guest, local) = claimed_room(dir.path())?;
        let store = lock(&host.store).clone();
        let asset = wav(&store)?;
        let mut scene = host.snapshot().scene;
        scene.lines[0].take = Take {
            id: Some("one".into()), recorded_by: Some("Alice".into()),
            asset: Some(asset.clone()), ..Take::default()
        };
        host.replace(scene.clone(), vec![])?;
        assert!(guest.recording_info);
        guest.sync(&local, &scene)?;
        guest.leave()?;
        let path = local.path(&asset)?;
        let original = std::fs::read(&path)?;
        for legacy in [false, true] {
            let mut damaged = original.clone();
            damaged[44..].fill(0);
            std::fs::write(&path, damaged)?;
            let mut again = Guest::join(&host.invite("127.0.0.1"), &host.code, "Bob")?;
            if legacy { again.recording_info = false; }
            again.sync(&local, &scene)?;
            assert_eq!(std::fs::read(&path)?, original);
            assert!(!again.needs_media(&local, &asset));
            again.leave()?;
        }
        Ok(())
    }

    #[test]
    fn an_edit_in_transit_at_shutdown_is_retryable() -> Result<()> {
        let workspace = tempfile::tempdir()?;
        let (host, guest, _) = claimed_room(workspace.path())?;
        // The connection reached the room before the host closed it, but
        // the edit itself arrived after the final document was handed back.
        let mut wire = raw(&host)?;
        let snapshot = host.close_snapshot();
        wire.send(&Request::Edit {
            token: guest.token.clone(), target: Some(Target { id: None }),
            edit: Box::new(Edit::Chat("in flight".into())), operation: Some("sent".into()),
        })?;
        assert_eq!(Error::find(&wire.response().unwrap_err()), Some(&Error::Expired));
        assert_eq!(host.snapshot().revision, snapshot.revision);
        Ok(())
    }

    #[test]
    fn parity_lost_upload_reply_does_not_resurrect_deleted_take() -> Result<()> {
        let workspace = tempfile::tempdir()?;
        let (host, guest, local) = claimed_room(workspace.path())?;
        let take = Take { asset: Some(wav(&local)?), upload_id: Some(Uuid::new_v4().to_string()), ..Default::default() };
        host.set_saver(Some(Arc::new(|_, _| bail!("Disk full"))));
        assert!(guest.upload(&local, 1, None, take.clone()).is_err());
        host.set_saver(None);
        guest.upload(&local, 1, None, take.clone())?;
        let expected = host.snapshot().scene.lines[0].clone();
        assert_eq!(expected.take.upload_id, take.upload_id);
        let line = Line { take: Take::default(), ..expected.clone() };
        host.apply(Edit::UpdateLine { expected, line })?;
        let revision = host.snapshot().revision;
        guest.upload(&local, 1, None, take)?;
        assert_eq!(host.snapshot().revision, revision);
        assert!(host.snapshot().scene.lines[0].take.asset.is_none());
        Ok(())
    }

    #[test]
    fn parity_delayed_retry_after_free_undo_keeps_redo() -> Result<()> {
        let workspace = tempfile::tempdir()?;
        let (host, guest, local) = claimed_room(workspace.path())?;
        let mut scene = Scene::with_kind("Free".into(), crate::model::SceneKind::Free);
        scene.tracks.push(crate::model::FreeTrack::new("a".into(), "A".into()));
        host.replace(scene, vec![])?;
        guest.poll(0)?;
        let mut clip = crate::free::recorded_clip("missing", wav(&local)?, 0.1, 0.0, "Bob", Some(Uuid::new_v4().to_string()), None);
        assert!(guest.upload_clip(&local, clip.clone()).is_err());
        clip.track = "a".into();
        guest.upload_clip(&local, clip.clone())?;
        let placed = host.snapshot().scene.clips;
        assert_eq!(placed.len(), 1);
        guest.edit(Edit::UndoCaptionEdit)?;
        guest.upload_clip(&local, clip)?;
        assert!(host.snapshot().scene.clips.is_empty());
        guest.edit(Edit::Redo)?;
        assert_eq!(host.snapshot().scene.clips, placed);
        Ok(())
    }

    #[test]
    fn concurrent_take_retries_and_renames_follow_the_accepted_upload() -> Result<()> {
        let workspace = tempfile::tempdir()?;
        let (host, guest, local) = claimed_room(workspace.path())?;
        let take = Take { asset: Some(wav(&local)?), upload_id: Some(Uuid::new_v4().to_string()), ..Default::default() };
        let asset = local.describe(take.asset.as_deref().unwrap())?;
        let mut first = raw(&host)?;
        let mut retry = raw(&host)?;
        for wire in [&mut first, &mut retry] {
            wire.send(&Request::Record {
                token: guest.token.clone(), target: Some(Target { id: None }), line: 1,
                previous: None, take: Box::new(take.clone()), asset: asset.clone(),
            })?;
            assert!(matches!(wire.response()?, Response::Ready));
        }
        guest.edit(Edit::Rename("Bobby".into()))?;
        for wire in [&mut first, &mut retry] {
            wire.send_file(File::open(local.path(&asset.path)?)?, asset.size)?;
            assert!(matches!(wire.response()?, Response::Ok));
        }
        let line = &host.snapshot().scene.lines[0];
        assert_eq!(line.take.recorded_by.as_deref(), Some("Bobby"));
        assert!(line.take_history.is_empty());
        Ok(())
    }

    #[test]
    fn concurrent_free_retries_do_not_leave_extra_wavs() -> Result<()> {
        let workspace = tempfile::tempdir()?;
        let (host, guest, local) = claimed_room(workspace.path())?;
        let mut scene = Scene::with_kind("Free".into(), crate::model::SceneKind::Free);
        scene.tracks.push(crate::model::FreeTrack::new("a".into(), "A".into()));
        host.replace(scene, vec![])?;
        let target = Some(Target { id: guest.poll(0)?.context("scene")?.active_session });
        let clip = crate::free::recorded_clip("a", wav(&local)?, 0.1, 0.0, "Bob", Some(Uuid::new_v4().to_string()), None);
        let asset = local.describe(&clip.asset)?;
        let mut first = raw(&host)?;
        let mut retry = raw(&host)?;
        for wire in [&mut first, &mut retry] {
            wire.send(&Request::RecordClip {
                token: guest.token.clone(), target: target.clone(), clip: Box::new(clip.clone()), asset: asset.clone(),
            })?;
            assert!(matches!(wire.response()?, Response::Ready));
        }
        for wire in [&mut first, &mut retry] {
            wire.send_file(File::open(local.path(&asset.path)?)?, asset.size)?;
            assert!(matches!(wire.response()?, Response::Ok));
        }
        assert_eq!(host.snapshot().scene.clips.len(), 1);
        let recordings = workspace.path().join("host/recordings");
        assert_eq!(std::fs::read_dir(recordings)?.flatten().filter(|file| file.path().extension().is_some_and(|e| e == "wav")).count(), 1);
        Ok(())
    }

    #[test]
    fn a_scene_switch_refuses_late_edits_and_uploads_even_when_line_ids_match() -> Result<()> {
        let workspace = tempfile::tempdir()?;
        let (host, guest, local) = claimed_room(workspace.path())?;
        let take = Take { asset: Some(wav(&local)?), ..Take::default() };
        let asset = local.describe(take.asset.as_deref().unwrap())?;
        // The host agreed to receive this file before switching scenes.
        let mut wire = raw(&host)?;
        wire.send(&Request::Record {
            token: guest.token.clone(), target: Some(Target { id: None }), line: 1,
            previous: None, take: Box::new(take.clone()), asset: asset.clone(),
        })?;
        assert!(matches!(wire.response()?, Response::Ready));
        let mut next = host.snapshot().scene;
        next.lines[0].caption = "Different episode".into();
        host.replace(next, vec![])?;
        wire.send_file(File::open(local.path(&asset.path)?)?, asset.size)?;
        assert_eq!(Error::find(&wire.response().unwrap_err()), Some(&Error::SceneChanged));
        let refused = guest.upload(&local, 1, None, take.clone()).unwrap_err();
        assert_eq!(Error::find(&refused), Some(&Error::SceneChanged));
        let release = Edit::ClaimRole { role: "Narrator".into(), release: true };
        assert_eq!(Error::find(&guest.edit(release).unwrap_err()), Some(&Error::SceneChanged));
        assert!(host.snapshot().scene.lines[0].take.asset.is_none());
        guest.poll(0)?;
        guest.upload(&local, 1, None, take)?;
        Ok(())
    }

    #[test]
    fn a_free_recording_stays_with_its_original_scene() -> Result<()> {
        let workspace = tempfile::tempdir()?;
        let (host, guest, local) = claimed_room(workspace.path())?;
        let mut scene = Scene::with_kind("Free".into(), crate::model::SceneKind::Free);
        let mut track = crate::model::FreeTrack::new("a".into(), "A".into());
        track.claimed_by = Some("Bob".into());
        scene.tracks.push(track);
        host.replace(scene.clone(), vec![])?;
        let first = guest.poll(0)?.context("scene")?;
        let job = guest.for_scene(first.active_session);
        let clip = crate::free::recorded_clip("a", wav(&local)?, 0.1, 0.0, "Bob", Some(Uuid::new_v4().to_string()), None);
        host.replace(scene, vec![])?;
        guest.poll(0)?;
        assert_eq!(Error::find(&job.upload_clip(&local, clip.clone()).unwrap_err()), Some(&Error::SceneChanged));
        assert!(host.snapshot().scene.clips.is_empty());
        guest.upload_clip(&local, clip)?;
        Ok(())
    }

    #[test]
    fn guest_retakes_keep_the_mix_and_hold_when_the_history_is_pinned() -> Result<()> {
        let workspace = tempfile::tempdir()?;
        let (host, guest, local) = claimed_room(workspace.path())?;
        let mut scene = host.snapshot().scene;
        let store = lock(&host.store).clone();
        let row = &mut scene.lines[0];
        row.take = Take { asset: Some(wav(&store)?), id: Some("previous".into()), volume: 0.42, pan: 0.3, ..Take::default() };
        host.replace(scene, vec![])?;
        guest.poll(0)?;
        let take = Take { asset: Some(wav(&local)?), ..Take::default() };
        guest.upload(&local, 1, Some("previous".into()), take.clone())?;
        let mut scene = host.snapshot().scene;
        let row = &mut scene.lines[0];
        assert_eq!((row.take.volume, row.take.pan), (0.42, 0.3));
        row.take_history[0].pinned = true;
        for index in 1..crate::model::MAX_HISTORY {
            row.take_history.push(Take { asset: Some(wav(&store)?), id: Some(format!("old{index}")), pinned: true, ..Take::default() });
        }
        let previous = row.take.id.clone();
        host.replace(scene, vec![])?;
        guest.poll(0)?;
        let error = guest.upload(&local, 1, previous, take).unwrap_err();
        assert_eq!(Error::find(&error), Some(&Error::HistoryFull));
        assert!(Error::HistoryFull.keeps_take());
        Ok(())
    }

    #[test]
    fn the_host_saves_a_guest_take_before_acknowledging_it() -> Result<()> {
        let workspace = tempfile::tempdir()?;
        let (host, guest, local) = claimed_room(workspace.path())?;
        let saved: Arc<Mutex<Vec<Scene>>> = Arc::default();
        let refuse = Arc::new(AtomicBool::new(true));
        let (record, refusing) = (saved.clone(), refuse.clone());
        host.set_saver(Some(Arc::new(move |scene: &Scene, _: &[Line]| {
            ensure!(!refusing.load(Ordering::Relaxed), "Disk is full");
            lock(&record).push(scene.clone());
            Ok(())
        })));
        let take = Take { asset: Some(wav(&local)?), upload_id: Some("upload-1".into()), ..Take::default() };
        // A scene the disk refuses is not acknowledged, and the room does not change.
        assert!(guest.upload(&local, 1, None, take.clone()).is_err());
        assert!(host.snapshot().scene.lines[0].take.asset.is_none());
        assert_eq!(std::fs::read_dir(workspace.path().join("host/recordings"))?.count(), 0);
        refuse.store(false, Ordering::Relaxed);
        guest.upload(&local, 1, None, take)?;
        let on_disk = lock(&saved).last().cloned().context("saved scene")?;
        assert_eq!(on_disk.lines[0].take.upload_id.as_deref(), Some("upload-1"));
        assert_eq!(on_disk, host.snapshot().scene);
        Ok(())
    }

    #[test]
    fn a_poisoned_room_keeps_serving() -> Result<()> {
        let workspace = tempfile::tempdir()?;
        let (host, guest, _) = claimed_room(workspace.path())?;
        let state = host.state.clone();
        let _ = std::thread::spawn(move || {
            let _guard = state.lock();
            panic!("a connection failed while holding the room");
        })
        .join();
        assert!(host.state.is_poisoned());
        host.apply(Edit::Chat("still here".into()))?;
        guest.edit(Edit::Chat("me too".into()))?;
        let snapshot = guest.poll(0)?.context("snapshot")?;
        assert_eq!(snapshot.chat.len(), host.snapshot().chat.len());
        assert!(!host.presence(None).is_empty() || host.since(0).is_some());
        Ok(())
    }

    #[test]
    fn the_host_take_installs_whatever_the_revision() -> Result<()> {
        let workspace = tempfile::tempdir()?;
        let (host, guest, local) = claimed_room(workspace.path())?;
        let seen = host.snapshot().revision;
        guest.edit(Edit::Chat("one moment".into()))?;
        assert!(host.snapshot().revision > seen, "The guest moved the revision");
        host.install_take(1, None, Take { asset: Some(wav(&local)?), id: Some("mine".into()), ..Take::default() })?;
        assert_eq!(host.snapshot().scene.lines[0].take.id.as_deref(), Some("mine"));
        assert!(host.install_take(1, None, Take::default()).is_err(), "The line has a newer take now");
        Ok(())
    }

    #[test]
    fn a_restarted_room_keeps_its_invitation() -> Result<()> {
        let workspace = tempfile::tempdir()?;
        let store = Store::new(workspace.path().join("host"))?;
        let first = Host::start(0, "Alice".into(), Scene::new("Studio".into()), store.clone())?;
        let (identity, port) = (first.identity().clone(), first.port);
        let invite = first.invite("127.0.0.1");
        drop(first);
        let again = Host::start_as(0, "Alice".into(), Scene::new("Studio".into()), Vec::new(), store, Some(&identity))?;
        assert_eq!((again.public_key.as_str(), again.code.as_str()), (identity.public_key.as_str(), identity.code.as_str()));
        let invite = invite.replace(&format!(":{port}#"), &format!(":{}#", again.port));
        Guest::join(&invite, &identity.code, "Bob")?;
        Ok(())
    }

    #[test]
    fn native_guest_joins_and_claims_a_role() -> Result<()> {
        let workspace = tempfile::tempdir()?;
        let store = Store::new(workspace.path().join("assets"))?;
        let mut scene = Scene::new("Studio".into());
        scene.roles.push("Narrator".into());
        let host = Host::start(0, "Alice".into(), scene, store)?;
        let invite = host.invite("127.0.0.1");
        assert!(Guest::join(&invite, "wrong-code", "Bob").is_err());
        let guest = Guest::join(&invite, &host.code, "Bob").context("Joining the room")?;
        let first = guest
            .poll(0)
            .context("Polling the room")?
            .context("Missing snapshot")?;
        assert_eq!(first.participants, ["Alice", "Bob"]);
        assert!(guest.edit(Edit::SetEditMode(true)).is_err());
        host.apply(Edit::SetModerator {
            participant: "Bob".into(),
            enabled: true,
        })?;
        guest.edit(Edit::SetEditMode(true))?;
        assert_eq!(host.snapshot().scene.editor_mode, EditorMode::Edit);
        guest
            .edit(Edit::ClaimRole {
                role: "Narrator".into(),
                release: false,
            })
            .context("Claiming a role")?;
        assert_eq!(host.snapshot().scene.role_claims["Narrator"], "Bob");
        guest.leave()?;
        assert_eq!(host.snapshot().participants, ["Alice"]);
        assert!(host.snapshot().moderators.is_empty());
        Ok(())
    }

    #[test]
    fn guests_edit_shared_captions_and_cannot_undo_a_newer_edit() -> Result<()> {
        let workspace = tempfile::tempdir()?;
        let store = Store::new(workspace.path().join("assets"))?;
        let mut scene = Scene::new("Studio".into());
        scene.editor_mode = EditorMode::Edit;
        scene.protect_timings = true;
        scene.roles.push("Narrator".into());
        let line = Line {
            id: 1,
            character: "Narrator".into(),
            caption: "Original".into(),
            start: 1.,
            end: 2.,
            ..Default::default()
        };
        scene.lines.push(line.clone());
        let host = Host::start(0, "Alice".into(), scene, store)?;
        let invite = host.invite("127.0.0.1");
        let bob = Guest::join(&invite, &host.code, "Bob")?;
        let carla = Guest::join(&invite, &host.code, "Carla")?;
        let mut bob_patch = Patch::line(&line, &line);
        bob_patch.value.caption = "Bob's caption".into();
        bob.edit(Edit::PatchLines(vec![bob_patch]))?;
        let bob_line = carla.poll(0)?.context("No snapshot")?.scene.lines.remove(0);
        let mut carla_patch = Patch::line(&bob_line, &bob_line);
        carla_patch.value.caption = "Carla's caption".into();
        carla.edit(Edit::PatchLines(vec![carla_patch]))?;
        assert!(bob.edit(Edit::UndoCaptionEdit).is_err());
        assert_eq!(host.snapshot().scene.lines[0].caption, "Carla's caption");
        carla.edit(Edit::UndoCaptionEdit)?;
        assert_eq!(host.snapshot().scene.lines[0].caption, "Bob's caption");
        let mut timing = Patch::line(&bob_line, &bob_line);
        timing.value.end += 1.;
        assert!(carla.edit(Edit::PatchLines(vec![timing])).is_err());
        Ok(())
    }

    /// An encrypted connection to `host`, as any program that has the invitation opens it.
    pub(super) fn raw(host: &Host) -> Result<Wire> {
        Wire::connect(TcpStream::connect(("127.0.0.1", host.port))?, &hex::decode(&host.public_key)?, false)
    }

    /// The text of the host's answer to a request that should be refused.
    fn refused(host: &Host, request: &Request) -> Result<String> {
        let mut wire = raw(host)?;
        wire.send(request)?;
        Ok(format!("{:#}", wire.response().err().context("The host accepted the request")?))
    }

    #[test]
    fn malformed_and_hostile_requests_are_refused_and_the_room_keeps_serving() -> Result<()> {
        let workspace = tempfile::tempdir()?;
        let (host, guest, local) = claimed_room(workspace.path())?;
        let store = lock(&host.store).clone();
        let folder = archive::parent(&store.path("recordings/x.wav")?).to_path_buf();
        let recordings = || std::fs::read_dir(&folder).map_or(0, |entries| entries.count());
        let before = recordings();
        // Not the room's protocol at all, and an empty packet.
        let mut socket = TcpStream::connect(("127.0.0.1", host.port))?;
        socket.write_all(b"GET / HTTP/1.1\r\nHost: x\r\n\r\n")?;
        let mut socket = TcpStream::connect(("127.0.0.1", host.port))?;
        socket.write_all(&[0, 0])?;
        // Messages over the limit, invalid UTF-8 and unknown requests.
        let mut wire = raw(&host)?;
        wire.writer.write(&(u32::MAX).to_be_bytes())?;
        assert!(format!("{:#}", wire.response().unwrap_err()).contains("limit"));
        let mut wire = raw(&host)?;
        wire.writer.send_bytes(b"{\"Poll\":{\"token\":\"\xff\xfe\",\"revision\":0}}")?;
        assert!(wire.response().is_err());
        let mut wire = raw(&host)?;
        wire.writer.send_bytes(br#"{"Shell":{"command":"format c:"}}"#)?;
        assert_eq!(Error::find(&wire.response().unwrap_err()), Some(&Error::Unsupported));
        // Requests with a made-up token.
        let forged = Request::Poll { token: "0".repeat(32), revision: 0, ping: None, activity: None, presence: None, peer: None };
        assert!(refused(&host, &forged)?.contains("expired"));
        // Room files outside the scene, outside the storage folder, or the host's own video.
        for asset in ["media/../../secret.wav", "..\\..\\Windows\\win.ini", "media/unlisted.wav", "C:/Windows/win.ini"] {
            let text = refused(&host, &Request::Download { token: guest.token.clone(), asset: asset.into(), offset: 0, wav_deflate: false })?;
            assert!(text.contains("unavailable"), "{asset}: {text}");
            assert!(refused(&host, &Request::Locate { token: guest.token.clone(), asset: asset.into(), peers: true })?.contains("unavailable"));
            assert!(refused(&host, &Request::RecordingInfo { token: guest.token.clone(), names: vec![asset.into()] })?.contains("unavailable"));
        }
        // Take uploads that are not room recordings, too large, or not what they claim.
        let take = wav(&local)?;
        let asset = local.describe(&take)?;
        let stranger = Request::Record { token: "0".repeat(32), target: None, line: 1, previous: None, take: Box::new(Take::default()), asset: asset.clone() };
        assert!(refused(&host, &stranger)?.contains("expired"), "Takes come only from participants");
        let record = |asset: Asset| Request::Record { token: guest.token.clone(), target: None, line: 1, previous: None, take: Box::new(Take::default()), asset };
        for bad in [
            Asset { path: "media/take.wav".into(), ..asset.clone() },
            Asset { path: "recordings/take.exe".into(), ..asset.clone() },
            Asset { path: "recordings/../take.wav".into(), ..asset.clone() },
            Asset { size: MAX_TAKE_BYTES + 1, ..asset.clone() },
            Asset { sha256: "0".repeat(63), ..asset.clone() },
        ] {
            let mut wire = raw(&host)?;
            wire.send(&record(bad.clone()))?;
            assert_eq!(Error::find(&wire.response().unwrap_err()), Some(&Error::InvalidTake), "{bad:?}");
        }
        // The declared hash does not match the bytes that arrive.
        let mut wire = raw(&host)?;
        wire.send(&record(Asset { sha256: "a".repeat(64), ..asset.clone() }))?;
        assert!(matches!(wire.response()?, Response::Ready));
        wire.send_file(File::open(local.path(&take)?)?, asset.size)?;
        assert!(format!("{:#}", wire.response().unwrap_err()).contains("hash"));
        // A file that is not 16-bit mono audio.
        let (name, mut temp) = local.allocate("wav", true)?;
        {
            let spec = hound::WavSpec { channels: 2, sample_rate: 48_000, bits_per_sample: 16, sample_format: hound::SampleFormat::Int };
            let mut writer = hound::WavWriter::new(temp.as_file_mut(), spec)?;
            for _ in 0..960 {
                writer.write_sample(1000i16)?;
            }
            writer.finalize()?;
        }
        local.commit(&name, temp)?;
        let stereo = Take { asset: Some(name), ..Take::default() };
        assert_eq!(Error::find(&guest.upload(&local, 1, None, stereo).unwrap_err()), Some(&Error::InvalidTake));
        // Nothing was installed or kept, and the room still serves its guests.
        let snapshot = host.snapshot();
        assert!(snapshot.scene.lines[0].take.asset.is_none());
        assert_eq!(recordings(), before, "Refused uploads leave no files in the room storage");
        guest.edit(Edit::Chat("still fine".into()))?;
        assert!(guest.poll(0)?.is_some_and(|snapshot| snapshot.chat.iter().any(|message| message.text == "still fine")));
        Ok(())
    }

    #[test]
    fn earlier_guests_can_still_join_and_edit_without_scene_fields() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let host = Host::start(0, "Alice".into(), Scene::new("Studio".into()), Store::new(directory.path().join("host"))?)?;
        host.set_sessions(Vec::new(), Some("episode-a".into()));
        let mut wire = raw(&host)?;
        wire.send(&serde_json::json!({"Join": {"version": 6, "code": host.code, "author": "Bob"}}))?;
        let Response::Joined(token) = wire.response()? else { bail!("Expected the original join reply") };
        let mut wire = raw(&host)?;
        wire.send(&serde_json::json!({"Edit": {"token": token, "edit": {"Chat": "Hello"}}}))?;
        assert!(matches!(wire.response()?, Response::Ok));
        assert_eq!(host.snapshot().chat.last().unwrap().text, "Hello");
        Ok(())
    }

    #[test]
    fn guests_settle_on_a_protocol_both_sides_speak() -> Result<()> {
        let workspace = tempfile::tempdir()?;
        let host = Host::start(0, "Alice".into(), Scene::new("Studio".into()), Store::new(workspace.path().join("host"))?)?;
        let invite = host.invite("127.0.0.1");
        // A guest of a later release steps down until this host accepts it.
        let later = Guest::join_at(&invite, &host.code, "Later", "device-l", PROTOCOL + 3)?;
        assert_eq!(later.protocol, PROTOCOL);
        // One older than any this host speaks learns which version the host runs.
        let error = Guest::join_at(&invite, &host.code, "Ancient", "device-a", OLDEST_PROTOCOL - 1).err().context("Too old")?;
        assert_eq!(Error::find(&error), Some(&Error::Incompatible { host: env!("CARGO_PKG_VERSION").into() }));
        // Every supported version gets in and follows the room.
        for (index, version) in (OLDEST_PROTOCOL..=PROTOCOL).enumerate() {
            let guest = Guest::join_at(&invite, &host.code, &format!("Guest{index}"), &format!("device-{index}"), version)?;
            guest.edit(Edit::Chat(format!("v{version}")))?;
            assert!(guest.poll(0)?.is_some_and(|snapshot| snapshot.chat.iter().any(|message| message.text == format!("v{version}"))));
            let refused = guest.edit(Edit::UndoCaptionEdit).err().context("Nothing to undo")?;
            assert_eq!(Error::find(&refused), Some(&Error::NothingToUndo), "v{version} reads the reason");
        }
        Ok(())
    }

    #[test]
    fn guests_refuse_snapshots_that_reach_outside_the_room_storage() -> Result<()> {
        let workspace = tempfile::tempdir()?;
        let host = Host::start(0, "Alice".into(), Scene::new("Studio".into()), Store::new(workspace.path().join("host"))?)?;
        let snapshot = host.snapshot();
        verify(&snapshot)?;
        for path in ["../evil.wav", "media/../../evil.wav", "C:/Windows/evil.wav", "media/.hidden.wav", "recordings/run.exe", "media\\..\\evil.wav", "media/"] {
            let mut hostile = snapshot.clone();
            hostile.scene.media.backing = Some(path.into());
            assert!(verify(&hostile).is_err(), "{path}");
        }
        let mut hostile = snapshot.clone();
        hostile.scene.roles.push(String::new());
        assert!(verify(&hostile).is_err(), "An invalid scene is refused too");
        Ok(())
    }

    #[test]
    fn interrupted_media_resumes_after_winhttp_reset_and_verifies_the_whole_file() -> Result<()> {
        struct Interrupt(std::io::Take<Box<dyn Read + Send>>);
        impl Read for Interrupt {
            fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
                if self.0.limit() == 0 {
                    return Err(std::io::Error::from_raw_os_error(12030));
                }
                self.0.read(buf)
            }
        }
        let workspace = tempfile::tempdir()?;
        let store = Store::new(workspace.path().join("host"))?;
        let source = workspace.path().join("background.wav");
        let bytes: Vec<_> = (0..3 * CHUNK).map(|i| (i % 251) as u8).collect();
        std::fs::write(&source, &bytes)?;
        let name = store.add(&source, false)?;
        let mut scene = Scene::new("Studio".into());
        scene.media.backing = Some(name.clone());
        let host = Host::start(0, "Alice".into(), scene, store)?;
        let guest = Guest::join(&host.invite("127.0.0.1"), &host.code, "Bob")?;
        let mut file = tempfile::tempfile()?;
        let mut connections = 0;
        let progress = std::cell::RefCell::new(Vec::new());
        download_media(|| {
            let mut wire = guest.connect()?;
            connections += 1;
            if connections == 1 {
                // Break midway through the second data frame, after the header.
                wire.reader.socket = Box::new(Interrupt(wire.reader.socket.take(CHUNK as u64 + 4096)));
            }
            Ok(wire)
        }, &guest.token, &name, &mut file, &AtomicBool::new(false), &|p| progress.borrow_mut().push(p))?;
        assert_eq!(connections, 2);
        assert_eq!(progress.into_inner(), vec![1.0 / 3.0, 2.0 / 3.0, 1.0]);
        file.rewind()?;
        let mut received = Vec::new();
        file.read_to_end(&mut received)?;
        assert_eq!(received, bytes);
        Ok(())
    }

    #[test]
    fn cancelled_or_refused_downloads_do_not_retry() -> Result<()> {
        let mut file = tempfile::tempfile()?;
        for cancelled in [false, true] {
            let mut attempts = 0;
            let cancel = AtomicBool::new(false);
            let result = download_media(|| {
                attempts += 1;
                if cancelled {
                    cancel.store(true, Ordering::Relaxed);
                    return Err(std::io::Error::from_raw_os_error(12030).into());
                }
                bail!("Media hash mismatch")
            }, "", "", &mut file, &cancel, &|_| {});
            assert_eq!(attempts, 1);
            assert_eq!(result.unwrap_err().to_string(), if cancelled { "Join cancelled" } else { "Media hash mismatch" });
        }
        Ok(())
    }

    #[test]
    fn a_peer_that_sends_other_bytes_is_caught_and_the_host_serves_the_file() -> Result<()> {
        let workspace = tempfile::tempdir()?;
        let host_store = Store::new(workspace.path().join("host"))?;
        let source = workspace.path().join("background.wav");
        std::fs::write(&source, vec![7u8; 150_000])?;
        let mut scene = Scene::new("Studio".into());
        scene.media.backing = Some(host_store.add(&source, false)?);
        let name = scene.media.backing.clone().context("backing")?;
        let info = host_store.describe(&name)?;
        let host = Host::start(0, "Alice".into(), scene, host_store)?;
        let invite = host.invite("127.0.0.1");
        // A participant claims the file, then sends something else or stops halfway.
        let keys = Builder::new(NOISE.parse()?).generate_keypair()?;
        let listener = TcpListener::bind("127.0.0.1:0")?;
        let port = listener.local_addr()?.port();
        let served = Arc::new(AtomicUsize::new(0));
        {
            let (info, served) = (info.clone(), served.clone());
            std::thread::spawn(move || {
                for socket in listener.incoming().flatten() {
                    let round = served.fetch_add(1, Ordering::Relaxed);
                    let Ok(mut wire) = Wire::connect(socket, &keys.private, true) else { continue };
                    if wire.receive::<PeerRequest>(64 * 1024).is_err() || wire.send(&Response::Asset(info.clone())).is_err() {
                        continue;
                    }
                    let length = if round == 0 { info.size as usize } else { info.size as usize / 2 };
                    for chunk in vec![9u8; length].chunks(CHUNK) {
                        let _ = wire.writer.write(chunk);
                    }
                }
            });
        }
        let liar = Guest::join(&invite, &host.code, "Liar")?;
        liar.set_peer_sharing(true);
        liar.poll_peer(0, None, None, None, Some(PeerInfo { port, key: hex::encode(&keys.public), have: vec![name.clone()] }))?;
        // Another one offers the file from a port where nothing answers.
        let closed = TcpListener::bind("127.0.0.1:0")?.local_addr()?.port();
        let ghost = Guest::join(&invite, &host.code, "Ghost")?;
        ghost.set_peer_sharing(true);
        ghost.poll_peer(0, None, None, None, Some(PeerInfo { port: closed, key: hex::encode(&keys.public), have: vec![name.clone()] }))?;
        for (index, guest) in ["Bob", "Cid"].into_iter().enumerate() {
            let guest = Guest::join(&invite, &host.code, guest)?;
            guest.set_peer_sharing(true);
            let store = Store::new(workspace.path().join(format!("guest{index}")))?;
            let snapshot = guest.poll(0)?.context("snapshot")?;
            assert_eq!(guest.locate(&name)?.1.len(), 2, "Both are offered");
            let started = Instant::now();
            guest.sync(&store, &snapshot.scene)?;
            assert!(started.elapsed() < Duration::from_secs(5), "Unreachable peers do not hold the download up");
            assert_eq!(guest.peer_downloads(), 0, "Nothing from the liar is kept");
            assert_eq!(std::fs::read(store.path(&name)?)?, vec![7u8; 150_000]);
        }
        assert_eq!(served.load(Ordering::Relaxed), 2, "Both guests tried the liar before the host");
        Ok(())
    }

    #[test]
    fn the_gate_limits_each_computer_and_makes_room_by_ending_idle_connections() -> Result<()> {
        let listener = TcpListener::bind("127.0.0.1:0")?;
        let port = listener.local_addr()?.port();
        let mut sockets = Vec::new();
        let connection = || -> Result<(TcpStream, TcpStream)> {
            let client = TcpStream::connect(("127.0.0.1", port))?;
            let (server, _) = listener.accept()?;
            Ok((client, server))
        };
        let gate = Gate::new(4, 2);
        let (far, other): (std::net::IpAddr, std::net::IpAddr) = ("192.0.2.1".parse()?, "192.0.2.2".parse()?);
        // Two places for one other computer, then it is refused while another gets in.
        let mut tickets = Vec::new();
        for _ in 0..2 {
            let (client, server) = connection()?;
            tickets.push(gate.admit(&server, far).context("admitted")?);
            sockets.push((client, server));
        }
        let (client, server) = connection()?;
        assert!(gate.admit(&server, far).is_none(), "A third connection from one computer is refused");
        tickets.push(gate.admit(&server, other).context("Another computer gets in")?);
        sockets.push((client, server));
        // Loopback connections come through relays and tunnels: only the total limits them.
        let (client, server) = connection()?;
        tickets.push(gate.admit(&server, "127.0.0.1".parse()?).context("loopback")?);
        sockets.push((client, server));
        assert_eq!(gate.admitted(), 4);
        // Busy connections keep their places; the oldest idle one makes room for a newcomer.
        tickets[0].started();
        let (client, server) = connection()?;
        tickets.push(gate.admit(&server, "127.0.0.1".parse()?).context("A newcomer gets the place of an idle one")?);
        sockets.push((client, server));
        assert_eq!(gate.admitted(), 4);
        let mut byte = [0u8; 1];
        sockets[1].0.set_read_timeout(Some(Duration::from_secs(5)))?;
        assert!(matches!(sockets[1].0.read(&mut byte), Ok(0) | Err(_)), "The oldest idle connection was ended");
        // Its place is not given back twice, and a connection that ends frees its place.
        drop(tickets.remove(1));
        assert_eq!(gate.admitted(), 4);
        drop(tickets.remove(0));
        assert_eq!(gate.admitted(), 3);
        let (client, server) = connection()?;
        tickets.push(gate.admit(&server, far).context("The first computer has a place again")?);
        sockets.push((client, server));
        // Connections that stay silent past the deadline are ended; busy ones stay.
        tickets[0].started();
        std::thread::sleep(FIRST_REQUEST_DEADLINE + Duration::from_millis(100));
        gate.expire();
        assert_eq!(gate.admitted(), 1, "Only the busy connection keeps its place");
        drop(tickets);
        assert_eq!(gate.admitted(), 0);
        Ok(())
    }

    #[test]
    fn guests_that_do_not_share_are_neither_offered_nor_told_where_others_are() -> Result<()> {
        let workspace = tempfile::tempdir()?;
        let host_store = Store::new(workspace.path().join("host"))?;
        let source = workspace.path().join("background.wav");
        std::fs::write(&source, vec![7u8; 100_000])?;
        let mut scene = Scene::new("Studio".into());
        scene.media.backing = Some(host_store.add(&source, false)?);
        let name = scene.media.backing.clone().context("backing")?;
        let host = Host::start(0, "Alice".into(), scene, host_store)?;
        let invite = host.invite("127.0.0.1");
        let join = |name: &str, shares: bool| -> Result<(Guest, Store, Snapshot)> {
            let guest = Guest::join(&invite, &host.code, name)?;
            guest.set_peer_sharing(shares);
            let store = Store::new(workspace.path().join(name))?;
            let snapshot = guest.poll(0)?.context("snapshot")?;
            guest.sync(&store, &snapshot.scene)?;
            Ok((guest, store, snapshot))
        };
        // Sharing is off until a guest agrees: Bob agreed and offers the file.
        assert!(!Guest::join(&invite, &host.code, "Nobody")?.peer_sharing(), "Guests start without sharing");
        let (bob, bob_store, snapshot) = join("Bob", true)?;
        let server = PeerServer::start(bob_store.clone())?;
        server.set_shared(snapshot.scene.asset_refs().into_iter().map(str::to_owned).collect());
        bob.poll_peer(snapshot.revision, None, None, None, Some(server.info()))?;
        // Cid declined: the host names nobody to him and he downloads from the host.
        let (cid, _, _) = join("Cid", false)?;
        assert!(cid.locate(&name)?.1.is_empty());
        assert_eq!(cid.peer_downloads(), 0);
        // His own offer, had he made one, is never sent.
        cid.poll_peer(0, None, None, None, Some(PeerInfo { port: 9, key: "ab".repeat(32), have: vec![name.clone()] }))?;
        // Dan agreed: he is told about Bob only and gets the file from him.
        let (dan, _, _) = join("Dan", true)?;
        assert_eq!(dan.locate(&name)?.1.iter().map(|hint| hint.name.as_str()).collect::<Vec<_>>(), ["Bob"]);
        assert_eq!(dan.peer_downloads(), 1);
        // A guest of an earlier release does not say whether it fetches: it is told, as before.
        let older = Guest::join(&invite, &host.code, "Eve")?;
        let mut wire = raw(&host)?;
        wire.send(&serde_json::json!({ "Locate": { "token": older.token, "asset": name } }))?;
        let Response::Located { peers, .. } = wire.response()? else { bail!("Unexpected answer") };
        assert_eq!(peers.len(), 1);
        // Bob turns sharing off: his offer is taken back and his server ends its transfers.
        bob.set_peer_sharing(false);
        bob.poll(snapshot.revision)?;
        assert!(dan.locate(&name)?.1.is_empty() && cid.locate(&name)?.1.is_empty());
        bob.set_peer_sharing(true);
        let hint = PeerHint { name: "Bob".into(), address: format!("127.0.0.1:{}", server.port), key: server.public_key.clone() };
        let info = bob_store.describe(&name)?;
        let mut target = tempfile::tempfile()?;
        fetch_from_peer(&hint, &info, &mut target, &|_| Ok(()))?;
        drop(server);
        assert!(fetch_from_peer(&hint, &info, &mut tempfile::tempfile()?, &|_| Ok(())).is_err(), "A stopped server shares nothing");
        Ok(())
    }
}
