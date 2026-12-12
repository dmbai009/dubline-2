use crate::{
    archive::{self, Asset, MANIFEST_LIMIT, Store},
    editor::{self, Patch, PresetOp, SceneOp},
    model::{EditorMode, Line, NoiseSetting, Scene, Take, nickname, timestamp_ms},
    permissions, relay,
};
use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use sha2::{Digest, Sha256};
use snow::{Builder, StatelessTransportState};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fs::File;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream, ToSocketAddrs};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
};
use std::time::{Duration, Instant};
use uuid::Uuid;

pub mod delta;
mod session;

pub use session::{Link, LinkEvent, Timing};

const NOISE: &str = "Noise_NK_25519_ChaChaPoly_BLAKE2s";
/// Version 4 adds live sessions ([`Request::Open`]); version 3 guests keep polling.
const PROTOCOL: u16 = 4;
const OLDEST_PROTOCOL: u16 = 3;
const CHUNK: usize = 60 * 1024;
/// Guests in a room, each with at most one live session.
const MAX_SESSIONS: usize = 24;
/// One-shot connections at a time: polls, edits, media and take transfers.
const MAX_BULK: usize = 24;
const MAX_TAKE_BYTES: u64 = 20 * 1024 * 1024;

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
}

#[derive(Debug, Serialize, Deserialize)]
enum Request {
    Join {
        version: u16,
        code: String,
        author: String,
        #[serde(default)]
        device: String,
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
    },
    Leave {
        token: String,
    },
    Edit {
        token: String,
        edit: Box<Edit>,
        /// Identifies the operation so that a replay after a lost answer applies once.
        #[serde(default)]
        operation: Option<String>,
    },
    Download {
        token: String,
        asset: String,
    },
    Record {
        token: String,
        line: u64,
        previous: Option<String>,
        take: Box<Take>,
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

#[derive(Debug, Serialize, Deserialize)]
enum Response {
    Error(String),
    Joined(String),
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

    fn set_read_timeout(&self, timeout: Duration) {
        if let Self::Tcp(socket) = self {
            let _ = socket.set_read_timeout(Some(timeout));
        }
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

/// The largest room message, a snapshot with its manifest.
const MESSAGE_LIMIT: u64 = MANIFEST_LIMIT + 1024 * 1024;

impl Wire {
    fn connect(socket: TcpStream, key: &[u8], host: bool) -> Result<Self> {
        // On Windows an accepted socket inherits the listener's non-blocking mode.
        socket.set_nonblocking(false)?;
        socket
            .set_read_timeout(Some(Duration::from_secs(8)))
            .context("Setting the room read timeout")?;
        socket
            .set_write_timeout(Some(Duration::from_secs(8)))
            .context("Setting the room write timeout")?;
        socket
            .set_nodelay(true)
            .context("Configuring the room socket")?;
        let reader = socket.try_clone()?;
        let control = Control::Tcp(Arc::new(socket.try_clone()?));
        Self::over(Box::new(reader), Box::new(socket), control, key, host)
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

    fn send_file(&mut self, file: File, size: u64) -> Result<()> {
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
        ensure!(data.len() as u64 <= MESSAGE_LIMIT, "Room message too large");
        self.write(&(data.len() as u32).to_be_bytes())?;
        for chunk in data.chunks(CHUNK) {
            self.write(chunk)?;
        }
        Ok(())
    }

    fn send<T: Serialize>(&mut self, data: &T) -> Result<()> {
        self.send_bytes(&serde_json::to_vec(data)?)
    }

    fn send_file(&mut self, mut file: File, size: u64) -> Result<()> {
        let mut block = vec![0; CHUNK];
        let mut remaining = size;
        let started = Instant::now();
        let mut sent = 0u64;
        while remaining > 0 {
            let count = remaining.min(CHUNK as u64) as usize;
            file.read_exact(&mut block[..count])?;
            self.write(&block[..count])?;
            remaining -= count as u64;
            sent += count as u64;
            // `cache.uploadLimit`: keep the average rate under the chosen limit.
            let limit = UPLOAD_LIMIT.load(Ordering::Relaxed);
            if limit > 0 {
                let due = Duration::from_secs_f64(sent as f64 / limit as f64);
                if let Some(wait) = due.checked_sub(started.elapsed()) {
                    std::thread::sleep(wait);
                }
            }
        }
        Ok(())
    }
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
            Response::Error(message) => Err(Refused(message).into()),
            response => Ok(response),
        }
    }

    fn receive_file(&mut self, target: &mut impl Write, asset: &Asset) -> Result<()> {
        ensure!(
            archive::valid_asset(asset),
            "Invalid room asset description"
        );
        let mut hash = Sha256::new();
        let mut remaining = asset.size;
        while remaining > 0 {
            let chunk = self.read()?;
            ensure!(
                !chunk.is_empty() && chunk.len() as u64 <= remaining,
                "Invalid room asset length"
            );
            target.write_all(chunk)?;
            hash.update(chunk);
            remaining -= chunk.len() as u64;
        }
        ensure!(
            hex::encode(hash.finalize()) == asset.sha256,
            "Media hash mismatch"
        );
        Ok(())
    }
}

struct Peer {
    author: String,
    seen: Instant,
    device: String,
    ping: Option<u32>,
    activity: Option<u8>,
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
    /// Why this participant's changes may be missing from a saved snapshot
    /// (`snapshot.reason.*`: recording, pending, draft, gesture or upload).
    #[serde(default)]
    pub busy: Option<String>,
}

/// A timeline pointer: time, row (`role`, `audio` or `ruler`) and the height within it.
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
            && self.busy.as_deref().is_none_or(|reason| ["recording", "pending", "draft", "gesture", "upload"].contains(&reason))
            && self.cursor.as_ref().is_none_or(|cursor| {
                (0.0..=43_200.0).contains(&cursor.time)
                    && (0.0..=1.0).contains(&cursor.y)
                    && match cursor.row_type.as_str() {
                        "role" => editor::track_order(scene).contains(&cursor.row_key),
                        "audio" => ["original", "backing", "dub"].contains(&cursor.row_key.as_str()),
                        "ruler" => cursor.row_key == "ruler",
                        _ => false,
                    }
            })
    }
}

/// Upload speed limit for media and takes sent from this app, in bytes per second (0: none).
static UPLOAD_LIMIT: AtomicU64 = AtomicU64::new(0);

/// Sets the upload speed limit in megabytes per second (0 removes it).
pub fn set_upload_limit(megabytes: u32) {
    UPLOAD_LIMIT.store(u64::from(megabytes) * 1024 * 1024, Ordering::Relaxed);
}

/// What a guest offers to other guests: its peer server and the room media it holds.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct PeerInfo {
    pub port: u16,
    pub key: String,
    pub have: Vec<String>,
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

/// The host answered and refused a request; retrying the same request will not help.
#[derive(Debug)]
pub struct Refused(pub String);

impl std::fmt::Display for Refused {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl std::error::Error for Refused {}

/// Recently applied edit operations, so that a replayed edit applies once.
const OPERATION_MEMORY: usize = 500;

/// Presence older than this is dropped, healing lost updates.
const PRESENCE_TTL: Duration = Duration::from_secs(6);

/// One undoable step of an author: line patches or structural operations.
#[derive(Clone, Debug)]
enum Undo {
    Patches(Vec<Patch>),
    Ops(Vec<SceneOp>),
}

/// Error text a removed guest receives; the studio shows the removal screen for it.
pub const REMOVED: &str = "You were removed from the room";
/// Error text when the author has nothing left to undo.
pub const NOTHING_TO_UNDO: &str = "No recent edits to undo";
const FAILURE_LIMIT: usize = 20;
const FAILURE_WINDOW: Duration = Duration::from_secs(600);

struct State {
    scene: Scene,
    revision: u64,
    host: String,
    clients: BTreeMap<String, Peer>,
    chat: VecDeque<Message>,
    caption_history: BTreeMap<String, Vec<Undo>>,
    moderators: BTreeSet<String>,
    signals: Signals,
    trash: Vec<Line>,
    banned: BTreeSet<String>,
    removed: BTreeSet<String>,
    failures: VecDeque<Instant>,
    recording: BTreeMap<String, (u64, Instant)>,
    presence: BTreeMap<String, (Presence, Instant)>,
    sessions: Vec<crate::workspace::Entry>,
    active_session: Option<String>,
    operations: VecDeque<String>,
    /// Guests' peer servers: info, the address they connect from, and when reported.
    peers_info: BTreeMap<String, (PeerInfo, Option<std::net::IpAddr>, Instant)>,
    /// Sizes and hashes of room files, computed once.
    asset_info: BTreeMap<String, Asset>,
    /// Keeps the scene on disk before a guest's take is acknowledged.
    saver: Option<Saver>,
    /// Called when guests change the room, their presence or their status.
    wake: Option<Arc<dyn Fn() + Send + Sync>>,
}

/// Locks room state even after a connection thread panicked while holding it: one failed
/// request must not take the whole room (and the host's window) down with it.
fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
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

/// Fisher-Yates shuffle seeded from the operating system's UUID generator.
fn shuffle<T>(items: &mut [T]) {
    for index in (1..items.len()).rev() {
        let other = (Uuid::new_v4().as_u128() % (index as u128 + 1)) as usize;
        items.swap(index, other);
    }
}

impl State {
    /// Who else holds an edit lease on any of `ids` in Edit mode (`editor.locked`).
    fn leased(&self, author: &str, ids: &[u64]) -> Result<()> {
        if self.scene.editor_mode != EditorMode::Edit {
            return Ok(());
        }
        for (name, (presence, at)) in &self.presence {
            if name != author && at.elapsed() < PRESENCE_TTL && presence.editing.iter().any(|id| ids.contains(id)) {
                bail!("editor.locked|{name}");
            }
        }
        Ok(())
    }

    /// Fresh presence of everyone except `author`.
    fn presence_for(&mut self, author: &str) -> Vec<(String, Presence)> {
        self.presence.retain(|_, (_, at)| at.elapsed() < PRESENCE_TTL);
        self.presence
            .iter()
            .filter(|(name, _)| name.as_str() != author)
            .map(|(name, (presence, _))| (name.clone(), presence.clone()))
            .collect()
    }

    fn system(&mut self, key: &str, params: &[(&str, &str)], text: String) {
        if self.chat.len() == 100 {
            self.chat.pop_front();
        }
        self.chat.push_back(Message {
            author: String::new(),
            text,
            stamp: timestamp_ms(),
            system: Some(key.into()),
            params: params
                .iter()
                .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
                .collect(),
        });
    }

    fn online(&self) -> Vec<String> {
        let mut players = vec![self.host.clone()];
        for peer in self.clients.values() {
            if !players.contains(&peer.author) {
                players.push(peer.author.clone());
            }
        }
        players
    }

    fn refresh_presence(&mut self) {
        let count = self.clients.len();
        self.clients
            .retain(|_, peer| peer.seen.elapsed() < Duration::from_secs(60));
        if self.clients.len() != count {
            self.moderators
                .retain(|name| self.clients.values().any(|peer| &peer.author == name));
            self.revision += 1;
        }
    }

    fn authorize(&mut self, token: &str) -> Result<String> {
        ensure!(!self.removed.contains(token), REMOVED);
        self.refresh_presence();
        let peer = self
            .clients
            .get_mut(token)
            .context("Room session expired. Join again")?;
        peer.seen = Instant::now();
        Ok(peer.author.clone())
    }

    fn snapshot(&mut self) -> Snapshot {
        self.refresh_presence();
        let mut participants = vec![self.host.clone()];
        participants.extend(self.clients.values().map(|peer| peer.author.clone()));
        Snapshot {
            version: env!("CARGO_PKG_VERSION").into(),
            revision: self.revision,
            scene: self.scene.clone(),
            participants,
            moderators: self.moderators.clone(),
            chat: self.chat.iter().cloned().collect(),
            signals: {
                let mut signals = self.signals.clone();
                signals.recording = self
                    .recording
                    .iter()
                    .filter(|(_, (_, at))| at.elapsed() < Duration::from_secs(900))
                    .map(|(name, (line, _))| (name.clone(), *line))
                    .collect();
                signals.banned = self.banned.len();
                signals.peers = self.peers();
                signals
            },
            trash: self.trash.clone(),
            sessions: self.sessions.clone(),
            active_session: self.active_session.clone(),
        }
    }

    /// Guests' current ping and download progress.
    fn peers(&self) -> BTreeMap<String, PeerStatus> {
        self.clients
            .values()
            .map(|peer| (peer.author.clone(), PeerStatus { ping: peer.ping, activity: peer.activity }))
            .collect()
    }

    fn edit(&mut self, author: &str, edit: Edit, host: bool) -> Result<()> {
        let moderator = host || self.moderators.contains(author);
        match edit {
            Edit::Recording(line) => {
                match line {
                    Some(id) => {
                        ensure!(self.scene.lines.iter().any(|line| line.id == id), "Line is unavailable");
                        self.recording.insert(author.into(), (id, Instant::now()));
                    }
                    None => {
                        self.recording.remove(author);
                    }
                }
            }
            Edit::Rename(next) => {
                let next = next.trim().to_owned();
                ensure!(nickname(&next), "Enter a nickname from 1 to 16 characters");
                let taken = !next.eq_ignore_ascii_case(author)
                    && (self.host.eq_ignore_ascii_case(&next)
                        || self.clients.values().any(|peer| peer.author.eq_ignore_ascii_case(&next)));
                ensure!(!taken, "That name is in use or the room is full");
                if host {
                    self.host = next.clone();
                } else {
                    for peer in self.clients.values_mut().filter(|peer| peer.author == author) {
                        peer.author = next.clone();
                    }
                }
                for owner in self.scene.role_claims.values_mut().filter(|owner| *owner == author) {
                    *owner = next.clone();
                }
                for line in &mut self.scene.lines {
                    if line.claimed_by.as_deref() == Some(author) {
                        line.claimed_by = Some(next.clone());
                    }
                }
                if let Some(value) = self.scene.take_latency.remove(author) {
                    self.scene.take_latency.insert(next.clone(), value);
                }
                if let Some(value) = self.scene.noise_reduction.actors.remove(author) {
                    self.scene.noise_reduction.actors.insert(next.clone(), value);
                }
                if self.moderators.remove(author) {
                    self.moderators.insert(next.clone());
                }
                for name in self.scene.blind_players.iter_mut().filter(|name| *name == author) {
                    *name = next.clone();
                }
                if let Some(value) = self.recording.remove(author) {
                    self.recording.insert(next.clone(), value);
                }
                if let Some(history) = self.caption_history.remove(author) {
                    self.caption_history.insert(next.clone(), history);
                }
                self.system("system.renamed", &[("from", author), ("to", &next)], format!("{author} is now {next}"));
            }
            Edit::UnbanAll => {
                ensure!(host, "Only the host can let removed participants back");
                self.banned.clear();
            }
            Edit::BlindMode(enabled) => {
                ensure!(moderator, "Only the host or a moderator can do this");
                self.scene.blind_mode = enabled;
                if enabled {
                    for line in self.scene.lines.iter_mut().filter(|line| line.take.asset.is_some()) {
                        line.take.blind_revealed = false;
                    }
                }
            }
            Edit::BlindPreference(enabled) => {
                self.scene.blind_players.retain(|name| name != author);
                if enabled {
                    self.scene.blind_players.push(author.to_owned());
                    for line in &mut self.scene.lines {
                        if line.take.asset.is_some() && line.take.recorded_by.as_deref() == Some(author) {
                            line.take.blind_revealed = false;
                        }
                    }
                }
            }
            Edit::RevealTakes => {
                ensure!(moderator, "Only the host or a moderator can do this");
                for line in self.scene.lines.iter_mut().filter(|line| line.take.asset.is_some()) {
                    line.take.blind_revealed = true;
                }
                self.system("system.takesRevealed", &[("nick", author)], format!("👁 {author} revealed the takes"));
            }
            Edit::Scene(op) => {
                let editing = self.scene.editor_mode == EditorMode::Edit;
                let allowed = match &op {
                    SceneOp::CreateLine(_)
                    | SceneOp::DeleteLines(_)
                    | SceneOp::MoveTrack { .. }
                    | SceneOp::DeleteTrack { .. }
                    | SceneOp::RenameTrack { .. } => editing,
                    SceneOp::AddTrack(_) => permissions::can_add_track(&self.scene, host),
                    SceneOp::RestoreLines(_) => editing && moderator,
                    SceneOp::PurgeLines(_) => host,
                    SceneOp::SetCharacter { ids, .. } => {
                        editing
                            || moderator
                            || ids.iter().all(|id| {
                                self.scene
                                    .lines
                                    .iter()
                                    .find(|line| line.id == *id)
                                    .is_some_and(|line| permissions::owns(&self.scene, line, author))
                            })
                    }
                    SceneOp::ProjectMix(_) => permissions::can_mix(&self.scene, moderator),
                    SceneOp::RoleEffects { role, .. } | SceneOp::RoleVoice { role, .. } => {
                        crate::voice::can_edit_role(&self.scene, role, author, moderator)
                    }
                    SceneOp::Preset(preset) => match preset {
                        PresetOp::Create { .. } => true,
                        PresetOp::Rename { id, .. } | PresetOp::Delete { id } => self
                            .scene
                            .voice_presets
                            .get(id)
                            .is_some_and(|preset| crate::voice::can_edit_preset(&self.scene, preset, author, moderator, false)),
                        PresetOp::Update { id, .. } => self
                            .scene
                            .voice_presets
                            .get(id)
                            .is_some_and(|preset| crate::voice::can_edit_preset(&self.scene, preset, author, moderator, true)),
                    },
                    SceneOp::Voice(_) => false,
                    SceneOp::AudioTracks { .. } => host,
                };
                match &op {
                    SceneOp::DeleteLines(ids) | SceneOp::SetCharacter { ids, .. } => self.leased(author, ids)?,
                    _ => {}
                }
                let mut op = op;
                if let SceneOp::Preset(PresetOp::Create { created_by, .. }) = &mut op {
                    *created_by = author.to_owned();
                }
                ensure!(
                    allowed,
                    if editing { "Only the host or a moderator can do this" } else { "Switch to Edit mode first" }
                );
                let before = self.scene.clone();
                let before_trash = self.trash.clone();
                let created = editor::apply_op(&mut self.scene, &mut self.trash, op.clone())?;
                let steps = editor::undo_steps(&before, &before_trash, &self.scene, &self.trash, &op, created);
                if !steps.is_empty() {
                    let history = self.caption_history.entry(author.to_owned()).or_default();
                    if history.len() == 40 {
                        history.remove(0);
                    }
                    history.push(Undo::Ops(steps));
                }
            }
            Edit::RandomCast => {
                ensure!(moderator, "Only a moderator can cast roles");
                ensure!(self.scene.editor_mode == EditorMode::Dub, "Switch to Dub mode first");
                let mut players = self.online();
                let mut roles: Vec<String> = Vec::new();
                for line in &self.scene.lines {
                    if !line.character.is_empty() && !roles.contains(&line.character) {
                        roles.push(line.character.clone());
                    }
                }
                ensure!(!roles.is_empty(), "The scene has no roles to cast");
                shuffle(&mut roles);
                shuffle(&mut players);
                self.scene.role_claims.clear();
                for (index, role) in roles.into_iter().enumerate() {
                    self.scene
                        .role_claims
                        .insert(role, players[index % players.len()].clone());
                }
                for line in &mut self.scene.lines {
                    line.claimed_by = self.scene.role_claims.get(&line.character).cloned();
                }
                self.system(
                    "system.randomCast",
                    &[("nick", author)],
                    format!("🎲 {author} randomized the cast"),
                );
            }
            Edit::ResetClaims => {
                ensure!(moderator, "Only a moderator can reset roles");
                self.scene.role_claims.clear();
                for line in &mut self.scene.lines {
                    line.claimed_by = None;
                }
                self.system(
                    "system.claimsResetBy",
                    &[("by", author)],
                    format!("♻️ {author} released all roles and lines (recorded takes are kept)"),
                );
            }
            Edit::ForcePause => {
                ensure!(moderator, "Only a moderator can pause everyone");
                self.signals.pause += 1;
                self.signals.pause_by = author.into();
                self.system(
                    "system.forcePause",
                    &[("nick", author)],
                    format!("⏸ {author} paused the video for everyone"),
                );
            }
            Edit::WatchStart { position, rate } => {
                ensure!(host, "Only the host can start watching together");
                ensure!(
                    position.is_finite()
                        && (0.0..=43_200.0).contains(&position)
                        && WATCH_RATES.contains(&rate),
                    "Invalid watch-together position"
                );
                let serial = self.signals.watch.as_ref().map_or(0, |watch| watch.serial) + 1;
                self.signals.watch = Some(Watch {
                    serial,
                    playing: true,
                    position,
                    rate,
                    at: timestamp_ms() + WATCH_COUNTDOWN_MS,
                    by: author.into(),
                });
                self.system(
                    "system.watchStart",
                    &[("nick", author)],
                    format!("🎬 {author} started watch-together"),
                );
            }
            Edit::WatchSync {
                playing,
                position,
                rate,
            } => {
                ensure!(host, "Only the host controls watching together");
                ensure!(
                    position.is_finite()
                        && (0.0..=43_200.0).contains(&position)
                        && WATCH_RATES.contains(&rate),
                    "Invalid watch-together position"
                );
                let watch = self
                    .signals
                    .watch
                    .as_mut()
                    .context("Watching together has ended")?;
                watch.playing = playing;
                watch.position = position;
                watch.rate = rate;
                watch.at = timestamp_ms();
            }
            Edit::WatchStop => {
                ensure!(host, "Only the host can stop watching together");
                if self.signals.watch.take().is_some() {
                    self.system(
                        "system.watchStop",
                        &[("nick", author)],
                        format!("⏹ {author} stopped watch-together"),
                    );
                }
            }
            Edit::SetEditMode(edit) => {
                ensure!(
                    host || self.moderators.contains(author),
                    "Only a moderator can change the room mode"
                );
                self.scene.editor_mode = if edit { EditorMode::Edit } else { EditorMode::Dub };
            }
            Edit::ProtectTimings(enabled) => {
                ensure!(
                    host || self.moderators.contains(author),
                    "Only a moderator can protect timings"
                );
                self.scene.protect_timings = enabled;
            }
            Edit::ActorAudio { noise, delay } => {
                ensure!(
                    (0.0..=1.0).contains(&noise.strength) && (-1_000.0..=1_000.0).contains(&delay),
                    "Invalid actor audio settings"
                );
                self.scene
                    .noise_reduction
                    .actors
                    .insert(author.into(), noise);
                self.scene.take_latency.insert(author.into(), delay);
            }
            Edit::SetModerator {
                participant,
                enabled,
            } => {
                ensure!(
                    host && self.clients.values().any(|peer| peer.author == participant),
                    "Only the host can change the moderation of an online participant"
                );
                if enabled {
                    self.moderators.insert(participant);
                } else {
                    self.moderators.remove(&participant);
                }
            }
            Edit::DisconnectParticipant(participant) => {
                ensure!(
                    host && self.clients.values().any(|peer| peer.author == participant),
                    "Only the host can disconnect another participant"
                );
                let removed: Vec<(String, String)> = self
                    .clients
                    .iter()
                    .filter(|(_, peer)| peer.author == participant)
                    .map(|(token, peer)| (token.clone(), peer.device.clone()))
                    .collect();
                for (token, device) in removed {
                    self.removed.insert(token);
                    if !device.is_empty() {
                        self.banned.insert(device);
                    }
                }
                self.recording.remove(&participant);
                self.clients.retain(|_, peer| peer.author != participant);
                self.system("system.kicked", &[("nick", &participant)], format!("⛔ {participant} was removed from the room"));
                self.moderators.remove(&participant);
                self.caption_history.remove(&participant);
            }
            Edit::PatchLines(patches) => {
                self.leased(author, &patches.iter().map(|patch| patch.id).collect::<Vec<_>>())?;
                editor::apply(&mut self.scene, &patches)?;
                let history = self.caption_history.entry(author.to_owned()).or_default();
                if history.len() == 40 {
                    history.remove(0);
                }
                history.push(Undo::Patches(patches.iter().map(Patch::inverse).collect()));
            }
            Edit::UndoCaptionEdit => {
                let step = self
                    .caption_history
                    .get_mut(author)
                    .and_then(|history| history.last().cloned())
                    .context(NOTHING_TO_UNDO)?;
                match step {
                    Undo::Patches(inverse) => editor::apply(&mut self.scene, &inverse)?,
                    Undo::Ops(ops) => {
                        // Apply what still applies; steps that conflict with later edits are skipped.
                        let mut applied = 0;
                        for op in ops {
                            if editor::apply_op(&mut self.scene, &mut self.trash, op).is_ok() {
                                applied += 1;
                            }
                        }
                        ensure!(applied > 0, "The scene changed after your edit; nothing was undone");
                    }
                }
                if let Some(history) = self.caption_history.get_mut(author) {
                    history.pop();
                }
            }
            Edit::Chat(text) => {
                ensure!(
                    !text.trim().is_empty() && text.chars().count() <= 1000,
                    "Invalid chat message"
                );
                if self.chat.len() == 100 {
                    self.chat.pop_front();
                }
                self.chat.push_back(Message {
                    author: author.into(),
                    text,
                    stamp: timestamp_ms(),
                    system: None,
                    params: BTreeMap::new(),
                });
                self.revision += 1;
                return Ok(());
            }
            Edit::ClaimRole { role, release } => {
                ensure!(self.scene.roles.contains(&role), "Role is unavailable");
                let current = self.scene.role_claims.get(&role);
                ensure!(
                    host || current.is_none_or(|owner| owner == author),
                    "The role is already claimed"
                );
                if release {
                    self.scene.role_claims.remove(&role);
                } else {
                    self.scene.role_claims.insert(role, author.into());
                }
            }
            Edit::ClaimLine { id, release } => {
                let index = self
                    .scene
                    .lines
                    .iter()
                    .position(|line| line.id == id)
                    .context("Line is unavailable")?;
                ensure!(
                    permissions::can_claim_line(&self.scene, &self.scene.lines[index], author, host),
                    "The line is already claimed"
                );
                self.scene.lines[index].claimed_by = (!release).then(|| author.into());
            }
            Edit::UpdateLines(changes) => {
                ensure!(changes.len() <= crate::model::MAX_LINES, "Too many lines");
                let (scene, notices) = (self.scene.clone(), self.signals.notices.clone());
                for (expected, line) in changes {
                    if let Err(error) = self.edit(author, Edit::UpdateLine { expected, line }, host) {
                        self.scene = scene;
                        self.signals.notices = notices;
                        return Err(error);
                    }
                }
            }
            Edit::UpdateLine { expected, mut line } => {
                if expected.caption != line.caption || expected.start != line.start || expected.end != line.end || expected.character != line.character {
                    self.leased(author, &[line.id])?;
                }
                let index = self
                    .scene
                    .lines
                    .iter()
                    .position(|stored| stored.id == line.id)
                    .context("Line is unavailable")?;
                let previous = &self.scene.lines[index];
                ensure!(
                    *previous == expected,
                    "The line changed. Review the updated line and retry"
                );
                if !host {
                    let took = previous.take.recorded_by.as_deref() == Some(author);
                    let owns = permissions::owns(&self.scene, previous, author);
                    let moderates = self.moderators.contains(author);
                    ensure!(
                        permissions::can_edit_line(&self.scene, previous, author, moderates),
                        "This line belongs to another participant"
                    );
                    ensure!(
                        !self.scene.protect_timings
                            || (line.start == previous.start && line.end == previous.end),
                        "Timings are locked"
                    );
                    // Takes may be kept, removed or swapped with one of the line's own
                    // previous takes; recordings themselves arrive only through uploads.
                    let known: BTreeSet<Option<&str>> = std::iter::once(&previous.take)
                        .chain(previous.take_history.iter())
                        .map(|take| take.id.as_deref())
                        .collect();
                    let take_ok = line.take.asset.is_none()
                        || line.take.id == previous.take.id && line.take.asset == previous.take.asset
                        || known.contains(&line.take.id.as_deref())
                            && std::iter::once(&previous.take)
                                .chain(previous.take_history.iter())
                                .any(|take| take.id == line.take.id && take.asset == line.take.asset);
                    let history_ok = line.take_history.iter().all(|take| {
                        std::iter::once(&previous.take)
                            .chain(previous.take_history.iter())
                            .any(|old| old.id == take.id && old.asset == take.asset)
                    });
                    ensure!(
                        line.character == previous.character
                            && line.reference == previous.reference
                            && take_ok
                            && history_ok
                            && (line.claimed_by == previous.claimed_by || moderates && line.claimed_by.is_none()),
                        "This change requires the host"
                    );
                    if !(owns || took) {
                        // Moderators review lines: retake notes and releases only.
                        let mut kept = previous.clone();
                        kept.needs_retake = line.needs_retake;
                        kept.retake_comment = line.retake_comment.clone();
                        kept.claimed_by = line.claimed_by.clone();
                        line = kept;
                    } else if !owns {
                        line.start = previous.start;
                        line.end = previous.end;
                        line.caption = previous.caption.clone();
                    }
                }
                let notice = (!previous.needs_retake && line.needs_retake).then(|| {
                    // `sceneReview`: whoever recorded the take, otherwise the owner of the line.
                    let owner = previous
                        .take
                        .recorded_by
                        .as_deref()
                        .or_else(|| self.scene.owner(previous))
                        .map(str::to_owned);
                    (owner, previous.id, line.retake_comment.clone().unwrap_or_default())
                });
                let original = std::mem::replace(&mut self.scene.lines[index], line);
                if let Some((Some(owner), id, comment)) = notice
                    && owner != author
                {
                    let serial = self.signals.notices.last().map_or(0, |notice| notice.serial) + 1;
                    self.signals.notices.push(Notice { serial, to: owner, line: id, by: author.into(), comment });
                    if self.signals.notices.len() > 30 {
                        self.signals.notices.remove(0);
                    }
                }
                if let Err(error) = self.scene.validate() {
                    if let Some(previous) = self
                        .scene
                        .lines
                        .iter_mut()
                        .find(|line| line.id == original.id)
                    {
                        *previous = original;
                    }
                    return Err(error);
                }
            }
        }
        self.revision += 1;
        Ok(())
    }

    /// Applies a guest's edit; an `operation` seen before is acknowledged without applying.
    fn guest_edit(&mut self, token: &str, edit: Edit, operation: Option<String>) -> Result<()> {
        let author = self.authorize(token)?;
        let seen = operation.as_ref().is_some_and(|id| self.operations.contains(id));
        if !seen {
            self.edit(&author, edit, false)?;
            if let Some(id) = operation {
                if self.operations.len() == OPERATION_MEMORY {
                    self.operations.pop_front();
                }
                self.operations.push_back(id);
            }
        }
        Ok(())
    }

    /// Removes a guest who leaves.
    fn leave(&mut self, token: &str) {
        if let Some(peer) = self.clients.remove(token) {
            self.moderators.remove(&peer.author);
            self.caption_history.remove(&peer.author);
            self.revision += 1;
        }
    }

    /// Keeps a guest's presence; true when others see something new.
    fn report_presence(&mut self, author: &str, presence: Presence) -> bool {
        if !presence.valid(&self.scene) {
            return false;
        }
        let fresh = self.presence.get(author).is_none_or(|(old, at)| *old != presence || at.elapsed() >= PRESENCE_TTL);
        self.presence.insert(author.to_owned(), (presence, Instant::now()));
        fresh
    }

    /// Keeps a guest's ping and download progress; true when the shown values change.
    fn report_status(&mut self, token: &str, ping: Option<u32>, activity: Option<u8>) -> bool {
        let Some(peer) = self.clients.get_mut(token) else { return false };
        let changed = peer.ping.map(|old| old / 10) != ping.map(|new| new / 10) || peer.activity != activity;
        peer.ping = ping;
        peer.activity = activity;
        changed
    }

    /// Keeps what a guest offers to other guests, or refreshes what it offered before.
    fn report_peer(&mut self, author: &str, peer: Option<PeerInfo>, remote: std::net::IpAddr) {
        if let Some(peer) = peer.filter(|peer| peer.have.len() <= 20_000 && peer.key.len() == 64) {
            self.peers_info.insert(author.to_owned(), (peer, Some(remote), Instant::now()));
        } else if let Some(entry) = self.peers_info.get_mut(author) {
            entry.1 = Some(remote);
            entry.2 = Instant::now();
        }
    }

    fn can_record(&self, id: u64, author: &str, previous: Option<&str>) -> Result<()> {
        ensure!(
            self.scene.editor_mode == EditorMode::Dub,
            "Switch to Dub mode to record"
        );
        let line = self
            .scene
            .lines
            .iter()
            .find(|line| line.id == id)
            .context("Line is unavailable")?;
        ensure!(
            permissions::owns(&self.scene, line, author),
            "Claim this role or line before recording"
        );
        ensure!(
            line.take.id.as_deref() == previous,
            "The active take changed while you were recording"
        );
        Ok(())
    }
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
        let state = Arc::new(Mutex::new(State {
            scene,
            revision: 1,
            host: author,
            clients: BTreeMap::new(),
            chat: VecDeque::new(),
            caption_history: BTreeMap::new(),
            moderators: BTreeSet::new(),
            signals: Signals::default(),
            trash,
            banned: BTreeSet::new(),
            removed: BTreeSet::new(),
            failures: VecDeque::new(),
            recording: BTreeMap::new(),
            presence: BTreeMap::new(),
            sessions: Vec::new(),
            active_session: None,
            operations: VecDeque::new(),
            peers_info: BTreeMap::new(),
            asset_info: BTreeMap::new(),
            saver: None,
            wake: None,
        }));
        let closed = Arc::new(AtomicBool::new(false));
        let active = Arc::new(AtomicUsize::new(0));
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
                    Ok((socket, remote)) if active.load(Ordering::Relaxed) < MAX_BULK => {
                        active.fetch_add(1, Ordering::Relaxed);
                        let (shared, hub, store, key, secret, active, shutdown) = (
                            shared.clone(),
                            publisher.clone(),
                            lock(&current_store).clone(),
                            private_key.clone(),
                            secret.clone(),
                            active.clone(),
                            shutdown.clone(),
                        );
                        std::thread::spawn(move || {
                            match Wire::connect(socket, &key, true) {
                                Ok(mut wire) => match wire.receive::<Request>(MANIFEST_LIMIT) {
                                    Ok(Request::Open { token, epoch, revision }) => {
                                        // A live session lasts: it counts against the session limit instead.
                                        active.fetch_sub(1, Ordering::Relaxed);
                                        session::serve(wire, &shared, &hub, &token, epoch, revision, remote.ip());
                                        return;
                                    }
                                    request => {
                                        if let Err(error) = request.and_then(|request| {
                                            respond(&mut wire, request, &shared, &hub, &store, &secret, &shutdown, remote.ip())
                                        }) {
                                            #[cfg(test)]
                                            eprintln!("Room request failed: {error:#}");
                                            let _ = wire.send(&Response::Error(format!("{error:#}")));
                                        }
                                    }
                                },
                                Err(_error) => {
                                    #[cfg(test)]
                                    eprintln!("Room handshake failed: {_error:#}");
                                }
                            }
                            active.fetch_sub(1, Ordering::Relaxed);
                        });
                    }
                    Ok(_) => {}
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(20))
                    }
                    Err(_) => break,
                }
            }
        });
        Ok(Self {
            state,
            store: stores,
            closed,
            hub,
            port,
            identity,
            public_key,
            code,
        })
    }

    /// The invitation secrets, to open the same invitation after a restart.
    pub fn identity(&self) -> &Identity {
        &self.identity
    }

    /// Keeps the room scene on disk before guests' takes are acknowledged.
    pub fn set_saver(&self, saver: Option<Saver>) {
        lock(&self.state).saver = saver;
    }

    /// Installs a take recorded by the host on `line`, whatever the room revision is now:
    /// guests' presence and pings move it all the time. Fails only when the line is gone or
    /// its active take changed since `previous`.
    pub fn install_take(&self, line: u64, previous: Option<&str>, take: Take) -> Result<()> {
        let mut state = lock(&self.state);
        let mut candidate = state.scene.clone();
        let row = candidate
            .lines
            .iter_mut()
            .find(|row| row.id == line)
            .context("Line is unavailable")?;
        ensure!(row.take.id.as_deref() == previous, "The active take changed while you were recording");
        let mut take = take;
        crate::model::preserve_take_mix(&row.take, &mut take);
        row.install_take(take)?;
        candidate.validate()?;
        if let Some(saver) = state.saver.clone() {
            saver(&candidate, &state.trash)?;
        }
        state.scene = candidate;
        state.revision += 1;
        drop(state);
        self.hub.changed();
        Ok(())
    }

    /// Recordings that room undo can bring back (lines a structural undo recreates).
    pub fn undo_assets(&self) -> BTreeSet<String> {
        let state = lock(&self.state);
        let mut assets = BTreeSet::new();
        for step in state.caption_history.values().flatten() {
            if let Undo::Ops(ops) = step {
                for op in ops {
                    if let SceneOp::CreateLine(line) = op {
                        assets.extend(line.reference.iter().cloned());
                        for take in std::iter::once(&line.take).chain(&line.take_history) {
                            assets.extend(take.asset.iter().cloned());
                        }
                    }
                }
            }
        }
        assets
    }

    /// Serves room media from a new storage folder from the next request on.
    pub fn set_store(&self, store: Store) {
        *lock(&self.store) = store;
    }

    pub fn invite(&self, address: &str) -> String {
        format!("{address}:{}#{}", self.port, self.public_key)
    }

    pub fn snapshot(&self) -> Snapshot {
        lock(&self.state).snapshot()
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

    pub fn apply(&self, edit: Edit) -> Result<()> {
        let result = {
            let mut state = lock(&self.state);
            let author = state.host.clone();
            state.edit(&author, edit, true)
        };
        self.hub.changed();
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

    /// Replaces the room trash, used when the host switches scenes.
    pub fn set_trash(&self, trash: Vec<Line>) {
        let mut state = lock(&self.state);
        state.trash = trash;
        state.revision += 1;
        drop(state);
        self.hub.changed();
    }

    pub fn replace(&self, expected: u64, scene: Scene) -> Result<u64> {
        scene.validate()?;
        let mut state = lock(&self.state);
        ensure!(
            expected == state.revision,
            "A participant changed the scene. Retry after reviewing the update"
        );
        if state.scene.media.video != scene.media.video {
            state.caption_history.clear();
        }
        state.scene = scene;
        state.revision += 1;
        let revision = state.revision;
        drop(state);
        self.hub.changed();
        Ok(revision)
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
    ensure!(!shutdown.load(Ordering::Acquire), "The room has closed");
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
        } => {
            ensure!(
                (OLDEST_PROTOCOL..=PROTOCOL).contains(&version),
                "Incompatible Dubline room protocol (host {})",
                env!("CARGO_PKG_VERSION")
            );
            let token = Uuid::new_v4().simple().to_string();
            {
                let mut state = lock(state);
                while state.failures.front().is_some_and(|at| at.elapsed() > FAILURE_WINDOW) {
                    state.failures.pop_front();
                }
                ensure!(
                    state.failures.len() < FAILURE_LIMIT,
                    "Too many wrong room codes. Try again in a few minutes"
                );
                if candidate != code {
                    state.failures.push_back(Instant::now());
                }
                ensure!(
                    candidate == code && nickname(&author),
                    "Invalid invitation code or nickname"
                );
                ensure!(device.is_empty() || !state.banned.contains(&device), REMOVED);
                state.refresh_presence();
                ensure!(
                    state.clients.len() < MAX_SESSIONS
                        && !state.host.eq_ignore_ascii_case(&author)
                        && !state
                            .clients
                            .values()
                            .any(|peer| peer.author.to_lowercase() == author.to_lowercase()),
                    "That name is in use or the room is full"
                );
                state.clients.insert(
                    token.clone(),
                    Peer {
                        author,
                        seen: Instant::now(),
                        device,
                        ping: None,
                        activity: None,
                    },
                );
                state.revision += 1;
            }
            wire.send(&Response::Joined(token))?;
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
        Request::Edit { token, edit, operation } => {
            lock(state).guest_edit(&token, *edit, operation)?;
            wire.send(&Response::Ok)?;
        }
        // Sessions are served before requests reach here.
        Request::Open { .. } => bail!("Unexpected live session request"),
        Request::Locate { token, asset } => {
            let (peers, known) = {
                let mut state = lock(state);
                let author = state.authorize(&token)?;
                ensure!(
                    state.scene.media.original_video.as_deref() != Some(&asset)
                        && state.scene.asset_refs().contains(asset.as_str()),
                    "Asset is unavailable to guests"
                );
                state.peers_info.retain(|_, (_, _, at)| at.elapsed() < PEER_TTL);
                let online: BTreeSet<String> = state.clients.values().map(|peer| peer.author.clone()).collect();
                let peers = state
                    .peers_info
                    .iter()
                    .filter(|(name, (info, ip, _))| {
                        **name != author && online.contains(*name) && info.port != 0 && info.have.contains(&asset) && ip.is_some()
                    })
                    .filter_map(|(name, (info, ip, _))| {
                        let ip = (*ip)?;
                        // Loopback addresses only help a participant on the same computer.
                        (!ip.is_loopback() || remote.is_loopback()).then(|| PeerHint {
                            name: name.clone(),
                            address: SocketAddr::new(ip, info.port).to_string(),
                            key: info.key.clone(),
                        })
                    })
                    .collect::<Vec<_>>();
                (peers, state.asset_info.get(&asset).cloned())
            };
            let info = match known {
                Some(info) => info,
                None => {
                    let info = store.describe(&asset)?;
                    lock(state).asset_info.insert(asset.clone(), info.clone());
                    info
                }
            };
            wire.send(&Response::Located { asset: info, peers })?;
        }
        Request::Download { token, asset } => {
            {
                let mut state = lock(state);
                state.authorize(&token)?;
                ensure!(
                    state.scene.media.original_video.as_deref() != Some(&asset)
                        && state.scene.asset_refs().contains(asset.as_str()),
                    "Asset is unavailable to guests"
                );
            }
            let info = store.describe(&asset)?;
            wire.send(&Response::Asset(info.clone()))?;
            wire.send_file(File::open(store.path(&info.path)?)?, info.size)?;
        }
        Request::Record {
            token,
            line,
            previous,
            mut take,
            asset,
        } => {
            ensure!(
                archive::valid_asset(&asset)
                    && asset.path.starts_with("recordings/")
                    && asset.path.ends_with(".wav")
                    && asset.size <= MAX_TAKE_BYTES,
                "Invalid take upload"
            );
            let author = {
                let mut state = lock(state);
                let author = state.authorize(&token)?;
                // A retried upload that already arrived is accepted once, never installed twice.
                let duplicate = take.upload_id.as_ref().is_some_and(|id| {
                    state.scene.lines.iter().filter(|row| row.id == line).any(|row| {
                        std::iter::once(&row.take).chain(&row.take_history).any(|existing| existing.upload_id.as_ref() == Some(id))
                    })
                });
                if duplicate {
                    drop(state);
                    wire.send(&Response::Ok)?;
                    return Ok(());
                }
                state.can_record(line, &author, previous.as_deref())?;
                author
            };
            let (name, mut temp) = store.allocate("wav", true)?;
            wire.send(&Response::Ready)?;
            wire.receive_file(&mut temp, &asset)?;
            let wav = hound::WavReader::new(temp.reopen()?)?;
            let spec = wav.spec();
            ensure!(
                wav.duration() > 0
                    && (8_000..=192_000).contains(&spec.sample_rate)
                    && spec.channels == 1
                    && spec.bits_per_sample == 16,
                "Invalid recording PCM"
            );
            take.duration = Some(f64::from(wav.duration()) / f64::from(spec.sample_rate));
            take.asset = Some(name.clone());
            take.id = Some(Uuid::new_v4().to_string());
            take.recorded_by = Some(author.clone());
            take.pinned = false;
            take.created_at = Some(timestamp_ms());
            take.archived_at = None;
            let mut state = lock(state);
            ensure!(!shutdown.load(Ordering::Acquire), "The room has closed");
            state.authorize(&token)?;
            state.can_record(line, &author, previous.as_deref())?;
            let mut candidate = state.scene.clone();
            candidate
                .lines
                .iter_mut()
                .find(|current| current.id == line)
                .context("Line is unavailable")?
                .install_take(*take)?;
            candidate.validate()?;
            store.commit(&name, temp)?;
            // The take is acknowledged only once the scene that holds it is on disk.
            if let Some(saver) = state.saver.clone() {
                saver(&candidate, &state.trash).context("Saving the scene")?;
            }
            state.scene = candidate;
            state.revision += 1;
            drop(state);
            wire.send(&Response::Ok)?;
        }
    }
    Ok(())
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
    key: Vec<u8>,
    token: String,
    /// The live session of this guest, when one runs ([`Link`]).
    live: session::Slot,
}

impl Guest {
    pub fn join(invite: &str, code: &str, author: &str) -> Result<Self> {
        Self::join_as(invite, code, author, &Uuid::new_v4().to_string())
    }

    /// Joins with a stable device identifier, which the host uses for removals.
    pub fn join_as(invite: &str, code: &str, author: &str, device: &str) -> Result<Self> {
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
            key,
            token: String::new(),
            live: session::Slot::default(),
        };
        guest.token = match guest.admit(PROTOCOL, code, author, device) {
            // A host of the previous release knows only polling guests.
            Err(error) if format!("{error:#}").contains("Incompatible Dubline room protocol") => {
                guest.admit(OLDEST_PROTOCOL, code, author, device)?
            }
            result => result?,
        };
        Ok(guest)
    }

    fn admit(&self, version: u16, code: &str, author: &str, device: &str) -> Result<String> {
        let mut wire = self
            .connect()
            .context("Opening an encrypted room socket")?;
        wire.send(&Request::Join {
            version,
            code: code.into(),
            author: author.into(),
            device: device.into(),
        })
        .context("Sending the room admission request")?;
        let Response::Joined(token) = wire
            .response()
            .context("Reading the room admission response")?
        else {
            bail!("Unexpected room response");
        };
        Ok(token)
    }

    /// How many files came from other participants.
    pub fn peer_downloads(&self) -> usize {
        self.peer_downloads.load(Ordering::Relaxed)
    }

    fn locate(&self, asset: &str) -> Result<(Asset, Vec<PeerHint>)> {
        let mut wire = self.connect()?;
        wire.send(&Request::Locate { token: self.token.clone(), asset: asset.into() })?;
        match wire.response()? {
            Response::Located { asset: info, peers } if info.path == asset => Ok((info, peers)),
            _ => bail!("Unexpected media response"),
        }
    }

    fn connect(&self) -> Result<Wire> {
        if let Some(url) = &self.tunnel {
            let (reader, writer) = crate::tunnel::WsStream::connect(url).context("Could not reach the Dubline host")?.split();
            return Wire::over(Box::new(reader), Box::new(writer), Control::Detached, &self.key, false);
        }
        let socket = if let Some(room) = self.relay_room {
            relay::connect(&self.addresses, room)?
        } else {
            self.addresses
                .iter()
                .find_map(|address| {
                    TcpStream::connect_timeout(address, Duration::from_secs(3)).ok()
                })
                .context("Could not reach the Dubline host")?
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
        let edit = match session::call(&self.live, edit, operation.clone()) {
            session::Called::Done(result) => return result,
            session::Called::Offline(edit) => edit,
        };
        let mut wire = self.connect()?;
        wire.send(&Request::Edit {
            token: self.token.clone(),
            edit: Box::new(edit),
            operation: Some(operation),
        })?;
        ensure!(
            matches!(wire.response()?, Response::Ok),
            "Room edit did not complete"
        );
        Ok(())
    }

    /// Offers this guest's peer server and media to the room over the live session.
    pub fn announce(&self, peer: PeerInfo) {
        session::announce(&self.live, peer);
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

    /// Downloads missing scene media, reporting overall progress from 0 to 1.
    pub fn sync_progress(&self, store: &Store, scene: &Scene, progress: &dyn Fn(f32)) -> Result<()> {
        let missing: Vec<&str> = scene
            .asset_refs()
            .into_iter()
            .filter(|name| store.path(name).is_ok_and(|path| !path.is_file()))
            .collect();
        let count = missing.len().max(1) as f32;
        for (index, name) in missing.into_iter().enumerate() {
            if store.path(name)?.is_file() {
                continue;
            }
            let target = store.path(name)?;
            let mut file = tempfile::NamedTempFile::new_in(archive::parent(&target))?;
            // Another participant who already has the file saves the host's upload.
            let located = self.locate(name).ok();
            if let Some((info, peers)) = &located
                && peers.iter().any(|peer| {
                    let fetched = fetch_from_peer(peer, info, file.as_file_mut()).is_ok();
                    if !fetched {
                        let _ = file.as_file_mut().set_len(0);
                        let _ = std::io::Seek::seek(file.as_file_mut(), std::io::SeekFrom::Start(0));
                    }
                    fetched
                })
            {
                progress((index as f32 + 1.0) / count);
                self.peer_downloads.fetch_add(1, Ordering::Relaxed);
                match store.commit(name, file) {
                    Ok(()) => {}
                    Err(_) if store.describe(name).is_ok_and(|local| local.sha256 == info.sha256 && local.size == info.size) => {}
                    Err(error) => return Err(error),
                }
                continue;
            }
            let mut wire = self.connect()?;
            wire.send(&Request::Download {
                token: self.token.clone(),
                asset: name.into(),
            })?;
            let Response::Asset(info) = wire.response()? else {
                bail!("Unexpected media response");
            };
            ensure!(info.path == name, "Unexpected asset");
            {
                struct Counting<'a> {
                    inner: &'a mut tempfile::NamedTempFile,
                    done: u64,
                    size: u64,
                    report: &'a dyn Fn(f64),
                }
                impl Write for Counting<'_> {
                    fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
                        let written = self.inner.write(data)?;
                        self.done += written as u64;
                        (self.report)(self.done as f64 / self.size.max(1) as f64);
                        Ok(written)
                    }
                    fn flush(&mut self) -> std::io::Result<()> {
                        self.inner.flush()
                    }
                }
                let report = |fraction: f64| progress(((index as f64 + fraction) / f64::from(count)) as f32);
                let mut counting = Counting { inner: &mut file, done: 0, size: info.size, report: &report };
                wire.receive_file(&mut counting, &info)?;
            }
            match store.commit(name, file) {
                Ok(()) => {}
                Err(_)
                    if store.describe(name).is_ok_and(|local| {
                        local.sha256 == info.sha256 && local.size == info.size
                    }) => {}
                Err(error) => return Err(error),
            }
        }
        Ok(())
    }

    pub fn upload(
        &self,
        store: &Store,
        line: u64,
        previous: Option<String>,
        take: Take,
    ) -> Result<()> {
        let asset = store.describe(take.asset.as_deref().context("Take has no recording")?)?;
        let mut wire = self.connect()?;
        wire.send(&Request::Record {
            token: self.token.clone(),
            line,
            previous,
            take: Box::new(take),
            asset: asset.clone(),
        })?;
        match wire.response()? {
            Response::Ready => {}
            // The host already has this upload.
            Response::Ok => return Ok(()),
            _ => bail!("Host refused take upload"),
        }
        wire.send_file(File::open(store.path(&asset.path)?)?, asset.size)?;
        ensure!(
            matches!(wire.response()?, Response::Ok),
            "Take upload did not complete"
        );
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
fn fetch_from_peer(peer: &PeerHint, info: &Asset, target: &mut File) -> Result<()> {
    let address: SocketAddr = peer.address.parse()?;
    let key = hex::decode(&peer.key)?;
    ensure!(key.len() == 32, "Invalid peer key");
    let socket = TcpStream::connect_timeout(&address, Duration::from_millis(1500))?;
    let mut wire = Wire::connect(socket, &key, false)?;
    wire.send(&PeerRequest::Fetch { asset: info.path.clone() })?;
    match wire.response()? {
        Response::Asset(offered) => ensure!(offered.path == info.path && offered.size == info.size && offered.sha256 == info.sha256, "The peer has a different file"),
        _ => bail!("Unexpected peer response"),
    }
    wire.receive_file(target, info)?;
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
        let active = Arc::new(AtomicUsize::new(0));
        std::thread::spawn(move || {
            while !stop.load(Ordering::Acquire) {
                match server.accept() {
                    Ok((socket, _)) if active.load(Ordering::Relaxed) < 8 => {
                        active.fetch_add(1, Ordering::Relaxed);
                        let (store, key, allowed, active) = (store.clone(), keys.private.clone(), shared.clone(), active.clone());
                        std::thread::spawn(move || {
                            let serve = || -> Result<()> {
                                let mut wire = Wire::connect(socket, &key, true)?;
                                let PeerRequest::Fetch { asset } = wire.receive(64 * 1024)?;
                                ensure!(lock(&allowed).contains(&asset), "Asset is unavailable");
                                let info = store.describe(&asset)?;
                                wire.send(&Response::Asset(info.clone()))?;
                                wire.send_file(File::open(store.path(&info.path)?)?, info.size)
                            };
                            let _ = serve();
                            active.fetch_sub(1, Ordering::Relaxed);
                        });
                    }
                    Ok(_) => {}
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => std::thread::sleep(Duration::from_millis(30)),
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

/// Updates what a [`PeerServer`] shares; it checks the disk, so it runs in the background.
#[derive(Clone)]
pub struct PeerOffer {
    port: u16,
    key: String,
    allowed: Arc<Mutex<BTreeSet<String>>>,
}

impl PeerOffer {
    /// Shares the `assets` this participant holds in `store` and describes the offer.
    pub fn share(&self, store: &Store, assets: Vec<String>) -> PeerInfo {
        let held: BTreeSet<String> = assets
            .into_iter()
            .filter(|name| store.path(name).is_ok_and(|path| path.is_file()))
            .collect();
        let have = held.iter().cloned().collect();
        *self.allowed.lock().unwrap() = held;
        PeerInfo { port: self.port, key: self.key.clone(), have }
    }
}

impl Drop for PeerServer {
    fn drop(&mut self) {
        self.closed.store(true, Ordering::Release);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
        };
        host.set_sessions(vec![entry(120_000)], Some("a".into()));
        let listed = host.snapshot().revision;
        host.set_sessions(vec![entry(150_000)], Some("a".into()));
        assert_eq!(host.snapshot().revision, listed);
        host.set_sessions(vec![entry(185_000)], Some("a".into()));
        assert_eq!(host.snapshot().revision, listed + 1);
        // Edits still do.
        let revision = host.snapshot().revision;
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
        assert!(guest.edit(Edit::UndoCaptionEdit).err().is_some_and(|error| format!("{error:#}").contains(NOTHING_TO_UNDO)));
        guest.edit(Edit::Scene(SceneOp::DeleteTrack { role: "Hero".into(), transfer: Some("Friend".into()) }))?;
        guest.edit(Edit::UndoCaptionEdit)?;
        let restored = host.snapshot();
        assert_eq!(restored.scene.lines.iter().find(|line| line.id == 1).map(|line| line.character.as_str()), Some("Hero"));
        assert_eq!(editor::track_order(&restored.scene)[0], "Hero");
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
        assert!(guest.edit(Edit::Scene(SceneOp::Voice(editor::VoiceRestore::default()))).is_err());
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
            busy: None,
        };
        let (_, _, others) = guest.poll_presence(revision, None, None, Some(pointer.clone()))?;
        assert!(others.is_empty());
        let seen = host.presence(Some(Presence { selection: vec![1], ..Presence::default() }));
        assert_eq!(seen, vec![("Bob".to_owned(), pointer)]);
        assert_eq!(host.snapshot().revision, revision, "Presence does not resend the scene");
        let invalid = Presence { cursor: Some(Cursor { time: 1.0, row_type: "role".into(), row_key: "Nobody".into(), y: 0.5 }), ..Presence::default() };
        let (_, _, others) = guest.poll_presence(revision, None, None, Some(invalid))?;
        assert_eq!(others, vec![("Alice".to_owned(), Presence { selection: vec![1], ..Presence::default() })]);
        assert_eq!(host.presence(None)[0].1.cursor.as_ref().map(|cursor| cursor.row_key.as_str()), Some("Hero"), "Invalid pointers are ignored");
        let entry = crate::workspace::Entry { id: "s1".into(), title: "Episode".into(), modified: 1, kind: "custom".into(), lines: 1, recorded: 0, takes: 0 };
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
        assert!(refused.downcast_ref::<Refused>().is_some());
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
        assert!(refused.err().is_some_and(|error| error.to_string().contains("editor.locked|Bob")));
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
        assert_eq!((notice.to.as_str(), notice.by.as_str(), notice.comment.as_str()), ("Bob", "Alice", "Louder"));
        // Removal bans the device until the host lets it back.
        host.apply(Edit::DisconnectParticipant("Robert".into()))?;
        assert!(format!("{:#}", bob.poll(0).unwrap_err()).contains(REMOVED));
        assert!(Guest::join_as(&invite, &host.code, "Bob", "device-b").err().is_some_and(|error| format!("{error:#}").contains(REMOVED)));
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

    fn claimed_room(workspace: &std::path::Path) -> Result<(Host, Guest, Store)> {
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

    fn wav(store: &Store) -> Result<String> {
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
        assert!(host.replace(seen, host.snapshot().scene).is_err(), "A whole-scene replace would fail");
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
}
