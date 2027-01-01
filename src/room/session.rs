//! Live room sessions. A guest keeps one encrypted connection open: the host pushes room
//! updates as deltas the moment they happen, presence and status as latest values, and
//! answers the guest's edits and heartbeats on the same connection. Media and takes keep
//! their own one-shot connections.
use super::{
    Control, Edit, Guest, MANIFEST_LIMIT, MAX_SESSIONS, MESSAGE_LIMIT, Error, PeerInfo, PeerStatus, Presence,
    Request, Response, Snapshot, State, TOO_LARGE, Target, Wire, WireReader, WireWriter, check_edit, refusal,
    delta::{self, Delta},
    lock, verify,
};
use crate::model::timestamp_ms;
use anyhow::{Result, anyhow, bail};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, VecDeque};
use std::io::Read;
use std::net::IpAddr;
use std::sync::{
    Arc, Condvar, Mutex, OnceLock, PoisonError, Weak,
    atomic::{AtomicBool, Ordering},
    mpsc,
};
use std::time::{Duration, Instant};
use uuid::Uuid;

/// The host closes a session that sent nothing for this long; guests send a heartbeat
/// every few seconds.
const HOST_SILENCE: Duration = Duration::from_secs(20);
/// Presence and status reach guests at most 20 times a second.
const PRESENCE_DOWN: Duration = Duration::from_millis(50);
/// A guest sends its own presence at most 10 times a second.
const PRESENCE_UP: Duration = Duration::from_millis(100);
/// The publisher looks at the room this often even when nothing woke it (expiries).
const TICK: Duration = Duration::from_secs(1);
/// Recent deltas kept for guests that reconnect.
const RING_LENGTH: usize = 256;
const RING_BYTES: usize = 4 << 20;
/// Deltas waiting for one guest; a guest that falls further behind gets a snapshot.
const QUEUE: usize = 64;
/// How long an edit waits for the host's answer on the session.
const CALL_TIMEOUT: Duration = Duration::from_secs(15);
/// How long a guest has to read why its session ends.
const FAREWELL: Duration = Duration::from_secs(1);
const BACKOFF_FIRST: Duration = Duration::from_millis(250);
const BACKOFF_LAST: Duration = Duration::from_secs(5);

/// What a guest sends on its session.
#[derive(Debug, Serialize, Deserialize)]
enum Up {
    Call { id: u64, call: Call },
    Presence(Presence),
    Status { ping: Option<u32>, activity: Option<u8> },
    Peer(PeerInfo),
    /// A heartbeat; `t` comes back in the [`Down::Pong`].
    Ping { t: u64 },
    /// The guest lost track of the room and needs a whole snapshot.
    Resync,
}

#[derive(Debug, Serialize, Deserialize)]
enum Call {
    Edit { edit: Box<Edit>, operation: Option<String>, #[serde(default)] target: Option<Target> },
}

/// What the host sends on a session.
#[derive(Debug, Serialize, Deserialize)]
enum Down {
    Snapshot { epoch: u64, snapshot: Box<Snapshot> },
    Delta(Box<Delta>),
    Presence(Vec<(String, Presence)>),
    Peers(BTreeMap<String, PeerStatus>),
    /// The heartbeat answer with the host clock (epoch milliseconds).
    Pong { t: u64, host_ms: u64 },
    Reply {
        id: u64,
        error: Option<String>,
        /// Why the edit was refused (protocol 5); `error` keeps its text for earlier guests.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<Error>,
    },
    /// The session ends: the guest was removed, its token expired or the room closed.
    Error(String),
    /// The same with its reason, for guests of protocol 5.
    Ended(Error),
}

fn encode(message: &Down) -> Arc<[u8]> {
    serde_json::to_vec(message).unwrap_or_default().into()
}

fn stripped(mut snapshot: Snapshot) -> Snapshot {
    snapshot.scene.media.original_video = None;
    snapshot.scene.media.original_video_name = None;
    snapshot
}

/// The room as last published, and its encoding for guests that need it whole.
struct Latest {
    snapshot: Snapshot,
    encoded: OnceLock<Arc<[u8]>>,
}

impl Latest {
    fn encoded(&self, epoch: u64) -> Arc<[u8]> {
        self.encoded
            .get_or_init(|| encode(&Down::Snapshot { epoch, snapshot: Box::new(self.snapshot.clone()) }))
            .clone()
    }
}

/// One published delta, encoded once for every guest.
struct Encoded {
    from: u64,
    to: u64,
    bytes: Arc<[u8]>,
}

#[derive(Default)]
struct Dirty {
    room: bool,
    presence: bool,
}

struct Inner {
    latest: Arc<Latest>,
    ring: VecDeque<Arc<Encoded>>,
    ring_bytes: usize,
    sessions: Vec<Arc<Session>>,
}

/// The host's side of live sessions: publishes room changes to every connected guest.
pub(super) struct Hub {
    /// Changes on every host start: revisions start over, so guests of an earlier start
    /// need a whole snapshot.
    epoch: u64,
    inner: Mutex<Inner>,
    dirty: Mutex<Dirty>,
    wake: Condvar,
    closed: AtomicBool,
    /// Makes the room answer like a host of the previous release, without sessions.
    #[cfg(test)]
    pub(super) legacy: AtomicBool,
}

impl Hub {
    pub(super) fn start(state: Arc<Mutex<State>>) -> Arc<Self> {
        let first = stripped(lock(&state).snapshot());
        let hub = Arc::new(Self {
            epoch: (Uuid::new_v4().as_u64_pair().0) | 1,
            inner: Mutex::new(Inner {
                latest: Arc::new(Latest { snapshot: first, encoded: OnceLock::new() }),
                ring: VecDeque::new(),
                ring_bytes: 0,
                sessions: Vec::new(),
            }),
            dirty: Mutex::new(Dirty::default()),
            wake: Condvar::new(),
            closed: AtomicBool::new(false),
            #[cfg(test)]
            legacy: AtomicBool::new(false),
        });
        let publisher = hub.clone();
        std::thread::spawn(move || publish(&publisher, &state));
        hub
    }

    /// The room or its participants changed.
    pub(super) fn changed(&self) {
        lock(&self.dirty).room = true;
        self.wake.notify_all();
    }

    /// Presence or a guest's status changed.
    pub(super) fn presence_changed(&self) {
        lock(&self.dirty).presence = true;
        self.wake.notify_all();
    }

    pub(super) fn close(&self) {
        self.closed.store(true, Ordering::Release);
        self.wake.notify_all();
        for session in lock(&self.inner).sessions.drain(..) {
            session.close();
        }
    }

    /// Waits for a change or `timeout`; `None` once the room closed.
    fn wait(&self, timeout: Duration) -> Option<Dirty> {
        let mut dirty = lock(&self.dirty);
        if !dirty.room && !dirty.presence && !self.closed.load(Ordering::Acquire) {
            dirty = self.wake.wait_timeout(dirty, timeout).unwrap_or_else(PoisonError::into_inner).0;
        }
        (!self.closed.load(Ordering::Acquire)).then(|| std::mem::take(&mut *dirty))
    }

    /// Publishes a new revision to every session as one encoded delta.
    fn publish(&self, next: Snapshot) {
        let previous = lock(&self.inner).latest.clone();
        let encoded = delta::diff(&previous.snapshot, &next).map(|delta| encode(&Down::Delta(Box::new(delta))));
        let mut inner = lock(&self.inner);
        match encoded {
            // An update too large for a message may still fit as a whole snapshot.
            Ok(bytes) if !bytes.is_empty() && bytes.len() as u64 <= MESSAGE_LIMIT => {
                let event = Arc::new(Encoded { from: previous.snapshot.revision, to: next.revision, bytes });
                inner.ring_bytes += event.bytes.len();
                inner.ring.push_back(event.clone());
                while inner.ring.len() > RING_LENGTH || inner.ring_bytes > RING_BYTES {
                    if let Some(old) = inner.ring.pop_front() {
                        inner.ring_bytes -= old.bytes.len();
                    }
                }
                for session in &inner.sessions {
                    session.push(event.clone());
                }
            }
            _ => {
                inner.ring.clear();
                inner.ring_bytes = 0;
                for session in &inner.sessions {
                    session.resync();
                }
            }
        }
        inner.latest = Arc::new(Latest { snapshot: next, encoded: OnceLock::new() });
    }

    /// Adds a session that holds `revision` of `epoch`: it gets the deltas it missed when
    /// the ring still has them, else the whole room.
    fn attach(&self, session: &Arc<Session>, epoch: u64, revision: u64) {
        let mut inner = lock(&self.inner);
        if self.closed.load(Ordering::Acquire) {
            session.close();
            return;
        }
        for old in inner.sessions.iter().filter(|old| old.token == session.token) {
            old.close();
        }
        inner.sessions.retain(|old| old.token != session.token);
        {
            let mut outbox = lock(&session.outbox);
            let latest = inner.latest.snapshot.revision;
            let start = inner.ring.iter().position(|event| event.from == revision);
            if epoch == self.epoch && revision == latest {
                outbox.sent = revision;
            } else if epoch == self.epoch
                && let Some(start) = start.filter(|start| inner.ring.len() - start <= QUEUE)
            {
                outbox.sent = revision;
                outbox.events.extend(inner.ring.iter().skip(start).cloned());
            } else {
                outbox.resync = true;
            }
        }
        inner.sessions.push(session.clone());
    }

    fn detach(&self, session: &Arc<Session>) {
        lock(&self.inner).sessions.retain(|other| !Arc::ptr_eq(other, session));
    }

    fn sessions(&self) -> Vec<Arc<Session>> {
        lock(&self.inner).sessions.clone()
    }
}

/// What one guest should see besides the room.
enum View {
    Gone(Error),
    Live { presence: Vec<(String, Presence)>, peers: BTreeMap<String, PeerStatus> },
}

fn view(state: &mut State, token: &str) -> View {
    if state.removed.contains(token) {
        return View::Gone(Error::Removed);
    }
    let Some(author) = state.clients.get(token).map(|peer| peer.author.clone()) else {
        return View::Gone(Error::Expired);
    };
    if let Err(error) = state.admits(token) {
        return View::Gone(Error::find(&error).cloned().unwrap_or(Error::Expired));
    }
    View::Live { presence: state.presence_for(&author), peers: state.peers() }
}

/// The publisher: takes one snapshot when the revision moves, sends its delta to every
/// session, and keeps presence and status current at most 20 times a second.
fn publish(hub: &Hub, state: &Mutex<State>) {
    let mut shown = Instant::now() - TICK;
    let mut presence = false;
    loop {
        let timeout = if presence { PRESENCE_DOWN.saturating_sub(shown.elapsed()) } else { TICK };
        let Some(dirty) = hub.wait(timeout) else { return };
        presence |= dirty.presence;
        let latest = lock(&hub.inner).latest.snapshot.revision;
        let sessions = hub.sessions();
        let due = (presence && shown.elapsed() >= PRESENCE_DOWN) || shown.elapsed() >= TICK;
        let (next, views) = {
            let mut state = lock(state);
            state.refresh_presence();
            let next = (state.revision != latest).then(|| stripped(state.snapshot()));
            let views: Vec<_> = if due || next.is_some() {
                sessions.iter().map(|session| (session.clone(), view(&mut state, &session.token))).collect()
            } else {
                Vec::new()
            };
            (next, views)
        };
        if let Some(next) = next {
            hub.publish(next);
        }
        if due || !views.is_empty() {
            for (session, view) in views {
                session.show(view);
            }
            shown = Instant::now();
            presence = false;
        }
    }
}

#[derive(Default)]
struct Outbox {
    /// Answers, heartbeats and errors, sent first.
    urgent: VecDeque<Arc<[u8]>>,
    events: VecDeque<Arc<Encoded>>,
    /// The guest needs the whole room before more deltas.
    resync: bool,
    /// Latest presence and status, replaced while waiting.
    presence: Option<Arc<[u8]>>,
    peers: Option<Arc<[u8]>>,
    shown_presence: Option<Vec<(String, Presence)>>,
    shown_peers: Option<BTreeMap<String, PeerStatus>>,
    /// Ends the session once the urgent messages went out.
    closing: bool,
    closed: bool,
    /// The revision the guest holds.
    sent: u64,
}

/// One guest's live session on the host.
struct Session {
    token: String,
    /// The room protocol of the guest.
    protocol: u16,
    control: Control,
    outbox: Mutex<Outbox>,
    ready: Condvar,
}

impl Session {
    fn push(&self, event: Arc<Encoded>) {
        let mut outbox = lock(&self.outbox);
        if outbox.resync || outbox.closing || outbox.closed {
            // The next snapshot includes all changes published up to its retrieval.
            return;
        }
        // Pending references can pin deltas long after they left the shared ring.
        // Always allow one delta on its own, even if it exceeds the ring budget.
        let queued = outbox.events.iter().map(|change| change.bytes.len()).sum::<usize>();
        if outbox.events.len() >= QUEUE || (queued > 0 && queued + event.bytes.len() > RING_BYTES) {
            outbox.events.clear();
            outbox.resync = true;
        } else {
            outbox.events.push_back(event);
        }
        self.ready.notify_all();
    }

    fn resync(&self) {
        let mut outbox = lock(&self.outbox);
        outbox.events.clear();
        outbox.resync = true;
        self.ready.notify_all();
    }

    fn send_now(&self, message: &Down) {
        lock(&self.outbox).urgent.push_back(encode(message));
        self.ready.notify_all();
    }

    /// Tells the guest why the session ends, then ends it.
    fn fail(&self, reason: Error) {
        let message = if self.protocol >= 5 { Down::Ended(reason.for_protocol(self.protocol)) } else { Down::Error(reason.to_string()) };
        let mut outbox = lock(&self.outbox);
        if !outbox.closing {
            outbox.urgent.push_back(encode(&message));
            outbox.closing = true;
        }
        self.ready.notify_all();
    }

    fn close(&self) {
        lock(&self.outbox).closed = true;
        self.ready.notify_all();
        self.control.abort();
    }

    fn show(&self, view: View) {
        match view {
            View::Gone(reason) => self.fail(reason),
            View::Live { presence, peers } => {
                let mut outbox = lock(&self.outbox);
                if outbox.shown_presence.as_ref() != Some(&presence) {
                    outbox.presence = Some(encode(&Down::Presence(presence.clone())));
                    outbox.shown_presence = Some(presence);
                    self.ready.notify_all();
                }
                if outbox.shown_peers.as_ref() != Some(&peers) {
                    outbox.peers = Some(encode(&Down::Peers(peers.clone())));
                    outbox.shown_peers = Some(peers);
                    self.ready.notify_all();
                }
            }
        }
    }

    /// The next message for the guest; `None` when the session ends.
    fn next(&self, hub: &Hub) -> Option<Arc<[u8]>> {
        let mut outbox = lock(&self.outbox);
        loop {
            if outbox.closed {
                return None;
            }
            if let Some(bytes) = outbox.urgent.pop_front() {
                return Some(bytes);
            }
            if outbox.closing {
                return None;
            }
            if outbox.resync {
                outbox.resync = false;
                drop(outbox);
                let latest = lock(&hub.inner).latest.clone();
                let bytes = latest.encoded(hub.epoch);
                lock(&self.outbox).sent = latest.snapshot.revision;
                return Some(bytes);
            }
            while let Some(event) = outbox.events.pop_front() {
                if event.to <= outbox.sent {
                    continue;
                }
                if event.from == outbox.sent {
                    outbox.sent = event.to;
                    return Some(event.bytes.clone());
                }
                outbox.resync = true;
                break;
            }
            if outbox.resync {
                continue;
            }
            if let Some(bytes) = outbox.presence.take() {
                return Some(bytes);
            }
            if let Some(bytes) = outbox.peers.take() {
                return Some(bytes);
            }
            outbox = self.ready.wait(outbox).unwrap_or_else(PoisonError::into_inner);
        }
    }
}

/// Serves a connection that asked for a live session ([`Request::Open`]) until it ends.
pub(super) fn serve(mut wire: Wire, state: &Mutex<State>, hub: &Arc<Hub>, token: &str, epoch: u64, revision: u64, remote: IpAddr) {
    // A host before live sessions refuses them with the text of its request decoder.
    #[cfg(test)]
    if hub.legacy.load(Ordering::Relaxed) {
        let _ = wire.send(&Response::Error("unknown variant `Open`, expected one of `Join`, `Poll`".into()));
        return;
    }
    let protocol = lock(state).clients.get(token).map_or(0, |peer| peer.protocol);
    let admitted = (|| -> Result<()> {
        anyhow::ensure!(!hub.closed.load(Ordering::Acquire), Error::Expired);
        lock(state).authorize(token)?;
        let others = lock(&hub.inner).sessions.iter().filter(|session| session.token != token).count();
        anyhow::ensure!(others < MAX_SESSIONS, "That name is in use or the room is full");
        Ok(())
    })();
    if let Err(error) = admitted {
        let _ = wire.send(&refusal(&error, protocol));
        return;
    }
    if wire.send(&Response::Opened { epoch: hub.epoch }).is_err() {
        return;
    }
    wire.control.set_read_timeout(HOST_SILENCE);
    let (mut reader, writer, control) = wire.split();
    let session = Arc::new(Session {
        token: token.to_owned(),
        protocol,
        control,
        outbox: Mutex::new(Outbox::default()),
        ready: Condvar::new(),
    });
    hub.attach(&session, epoch, revision);
    hub.presence_changed();
    let writing = {
        let (session, hub) = (session.clone(), hub.clone());
        std::thread::spawn(move || write(&session, &hub, writer))
    };
    while let Ok(message) = reader.receive::<Up>(MANIFEST_LIMIT) {
        if !receive(message, state, hub, &session, remote) {
            break;
        }
    }
    session.close();
    hub.detach(&session);
    let _ = writing.join();
}

fn write(session: &Session, hub: &Hub, mut writer: WireWriter) {
    while let Some(bytes) = session.next(hub) {
        if bytes.len() as u64 > MESSAGE_LIMIT {
            session.fail(Error::Other(TOO_LARGE.into()));
            continue;
        }
        if writer.send_bytes(&bytes).is_err() {
            break;
        }
    }
    let outbox = lock(&session.outbox);
    if outbox.closing {
        // The guest may be sending just now. Ending both directions at once would reset the
        // connection and take the reason back before it was read: the guest hangs up first.
        session.control.finish();
        drop(session.ready.wait_timeout_while(outbox, FAREWELL, |outbox| !outbox.closed).unwrap_or_else(PoisonError::into_inner));
    } else {
        drop(outbox);
    }
    session.close();
}

/// Handles one message of a guest; false ends the session.
fn receive(message: Up, state: &Mutex<State>, hub: &Hub, session: &Session, remote: IpAddr) -> bool {
    let mut room = lock(state);
    if hub.closed.load(Ordering::Acquire) {
        return false;
    }
    let before = room.revision;
    let author = match room.authorize(&session.token) {
        Ok(author) => author,
        Err(error) => {
            drop(room);
            session.fail(Error::find(&error).cloned().unwrap_or_else(|| Error::Other(format!("{error:#}"))));
            return true;
        }
    };
    let mut notify = false;
    match message {
        Up::Call { id, call: Call::Edit { edit, operation, target } } => {
            let result = check_edit(&edit, operation.as_deref()).and_then(|()| room.guest_edit(&session.token, target, *edit, operation));
            let error = result.err();
            session.send_now(&Down::Reply {
                id,
                error: error.as_ref().map(|error| format!("{error:#}")),
                reason: error.map(|error| {
                    Error::find(&error).cloned().unwrap_or_else(|| Error::Other(format!("{error:#}"))).for_protocol(session.protocol)
                }),
            });
        }
        Up::Presence(presence) => notify |= room.report_presence(&author, presence),
        Up::Status { ping, activity } => notify |= room.report_status(&session.token, ping, activity),
        Up::Peer(peer) => room.report_peer(&author, Some(peer), remote),
        Up::Ping { t } => {
            room.report_peer(&author, None, remote);
            session.send_now(&Down::Pong { t, host_ms: timestamp_ms() });
        }
        Up::Resync => session.resync(),
    }
    let (revision, wake) = (room.revision, room.wake.clone());
    drop(room);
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
    true
}

/// What a guest's live session reports.
#[derive(Debug)]
pub enum LinkEvent {
    /// The room after an update, checked like a polled snapshot.
    Snapshot(Snapshot),
    /// Other participants' presence.
    Presence(Vec<(String, Presence)>),
    /// Guests' ping and download progress.
    Peers(BTreeMap<String, PeerStatus>),
    /// A heartbeat came back: round trip and host clock minus local clock, in milliseconds.
    Clock { ping: u32, offset: i64 },
    /// The connection dropped; the link reconnects by itself.
    Lost(String),
    /// The host ended this guest's place in the room (removed, or expired: join again).
    Ended(Error),
    /// The host predates live sessions: keep polling it.
    Unsupported,
}

/// Heartbeat interval and how long a guest waits before it calls the host unreachable.
#[derive(Clone, Copy, Debug)]
pub struct Timing {
    pub heartbeat: Duration,
    pub silence: Duration,
}

impl Default for Timing {
    fn default() -> Self {
        Self { heartbeat: Duration::from_secs(3), silence: Duration::from_secs(10) }
    }
}

/// Where a [`Guest`] finds its live session.
pub(super) type Slot = Arc<Mutex<Weak<Shared>>>;

/// Why a connection ended.
enum End {
    Lost(String),
    Ended(Error),
}

fn ending(reason: Error) -> End {
    if reason.ends_visit() { End::Ended(reason) } else { End::Lost(reason.to_string()) }
}

#[derive(Default)]
struct LinkState {
    stop: bool,
    connection: u64,
    control: Option<Control>,
    online: bool,
    failed: Option<End>,
    heard: Option<Instant>,
    presence: Option<Presence>,
    presence_sent: Option<(Presence, Instant)>,
    activity: Option<u8>,
    ping: Option<u32>,
    status_sent: Option<(Option<u32>, Option<u8>)>,
    peer: Option<PeerInfo>,
    peer_due: bool,
    calls: VecDeque<(u64, Call)>,
    waiting: BTreeMap<u64, mpsc::Sender<Result<()>>>,
    next_call: u64,
    resync: bool,
    snapshot: Option<Snapshot>,
    epoch: u64,
    /// Whole snapshots received, to tell resumes from restarts in tests.
    #[cfg(test)]
    fulls: usize,
}

impl LinkState {
    fn expire_call(&mut self, id: u64) {
        self.waiting.remove(&id);
        self.calls.retain(|(queued, _)| *queued != id);
    }

    /// A previous write in this batch may have blocked past the caller's deadline.
    fn can_send_call(&self, id: u64) -> bool {
        !self.stop && self.waiting.contains_key(&id)
    }
}

/// Notes when anything arrives from the host: a large room update can take longer than the
/// host may stay silent.
struct Heard {
    socket: Box<dyn Read + Send>,
    shared: Arc<Shared>,
    connection: u64,
}

impl Read for Heard {
    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        let count = self.socket.read(buffer)?;
        let mut state = lock(&self.shared.state);
        if count > 0 && state.connection == self.connection {
            state.heard = Some(Instant::now());
        }
        Ok(count)
    }
}

pub(super) struct Shared {
    guest: Guest,
    timing: Timing,
    started: Instant,
    sink: Box<dyn Fn(LinkEvent) + Send + Sync>,
    /// A reconnect can start a new reader before the previous one finishes
    /// processing a snapshot. Deliver their updates in order without holding state.
    delivery: Mutex<()>,
    state: Mutex<LinkState>,
    wake: Condvar,
}

/// A guest's live session: keeps one connection to the host, reconnects with backoff and
/// resumes where it left off. Dropping it ends the session.
pub struct Link {
    shared: Arc<Shared>,
}

impl Link {
    /// Starts the session; `sink` hears every [`LinkEvent`] on the session's threads.
    pub fn start(guest: &Guest, timing: Timing, sink: impl Fn(LinkEvent) + Send + Sync + 'static) -> Self {
        let shared = Arc::new(Shared {
            guest: guest.clone(),
            timing,
            started: Instant::now(),
            sink: Box::new(sink),
            delivery: Mutex::new(()),
            state: Mutex::new(LinkState::default()),
            wake: Condvar::new(),
        });
        *lock(&guest.live) = Arc::downgrade(&shared);
        let running = shared.clone();
        std::thread::spawn(move || run(&running));
        Self { shared }
    }

    /// This participant's presence; it goes out when it changes and with each heartbeat.
    pub fn set_presence(&self, presence: Presence) {
        let mut state = lock(&self.shared.state);
        if state.presence.as_ref() != Some(&presence) {
            state.presence = Some(presence);
            self.shared.wake.notify_all();
        }
    }

    /// Media download progress in percent, while the guest fetches room files.
    pub fn set_activity(&self, activity: Option<u8>) {
        let mut state = lock(&self.shared.state);
        if state.activity != activity {
            state.activity = activity;
            self.shared.wake.notify_all();
        }
    }

    /// Whether the session is connected now.
    pub fn online(&self) -> bool {
        lock(&self.shared.state).online
    }
}

impl Drop for Link {
    fn drop(&mut self) {
        let mut state = lock(&self.shared.state);
        state.stop = true;
        if let Some(control) = &state.control {
            control.abort();
        }
        self.shared.wake.notify_all();
    }
}

/// Result of an edit offered to the live session.
pub(super) enum Called {
    Done(Result<()>),
    /// No session is connected: the edit goes over its own connection.
    Offline(Edit),
}

pub(super) fn call(slot: &Slot, edit: Edit, operation: String, target: Target) -> Called {
    // Allow a new connection or peer withdrawal while the edit awaits its reply.
    let shared = lock(slot).upgrade();
    match shared {
        Some(shared) => shared.call(edit, operation, target),
        None => Called::Offline(edit),
    }
}

pub(super) fn announce(slot: &Slot, peer: PeerInfo) {
    if let Some(shared) = lock(slot).upgrade() {
        let mut state = lock(&shared.state);
        state.peer = Some(peer);
        state.peer_due = true;
        shared.wake.notify_all();
    }
}

impl Shared {
    fn call(&self, edit: Edit, operation: String, target: Target) -> Called {
        let (sender, answer) = mpsc::channel();
        let id = {
            let mut state = lock(&self.state);
            if !state.online || state.stop {
                return Called::Offline(edit);
            }
            state.next_call += 1;
            let id = state.next_call;
            state.calls.push_back((id, Call::Edit { edit: Box::new(edit), operation: Some(operation), target: Some(target) }));
            state.waiting.insert(id, sender);
            id
        };
        self.wake.notify_all();
        Called::Done(answer.recv_timeout(CALL_TIMEOUT).unwrap_or_else(|_| {
            lock(&self.state).expire_call(id);
            Err(anyhow!("The room did not answer the edit"))
        }))
    }

    fn milliseconds(&self) -> u64 {
        self.started.elapsed().as_millis() as u64
    }

    fn open(&self) -> Result<Wire> {
        let (epoch, revision) = {
            let state = lock(&self.state);
            (state.epoch, state.snapshot.as_ref().map_or(0, |snapshot| snapshot.revision))
        };
        let mut wire = self.guest.connect_once()?;
        wire.send(&Request::Open { token: self.guest.token.clone(), epoch, revision })?;
        match wire.response()? {
            Response::Opened { .. } => Ok(wire),
            _ => bail!("Unexpected room response"),
        }
    }

    /// Runs one connection until it ends.
    fn session(self: &Arc<Self>, wire: Wire) -> End {
        wire.control.set_read_timeout(self.timing.silence);
        let (mut reader, mut writer, control) = wire.split();
        let connection = {
            let mut state = lock(&self.state);
            state.connection += 1;
            state.control = Some(control.clone());
            state.online = true;
            state.failed = None;
            state.heard = Some(Instant::now());
            state.presence_sent = None;
            state.status_sent = None;
            state.peer_due = state.peer.is_some();
            state.resync = false;
            state.connection
        };
        {
            let shared = self.clone();
            reader.socket = Box::new(Heard { socket: reader.socket, shared: self.clone(), connection });
            std::thread::spawn(move || shared.read(reader, connection));
        }
        let mut beat: Option<Instant> = None;
        let end = 'session: loop {
            let mut out = Vec::new();
            {
                let mut state = lock(&self.state);
                loop {
                    if state.stop {
                        break 'session End::Lost("The room session stopped".into());
                    }
                    if let Some(end) = state.failed.take() {
                        break 'session end;
                    }
                    let heard = state.heard.map_or(Duration::ZERO, |at| at.elapsed());
                    if heard > self.timing.silence {
                        break 'session End::Lost("The host stopped answering".into());
                    }
                    let heartbeat = beat.is_none_or(|at| at.elapsed() >= self.timing.heartbeat);
                    let throttle = gather(&mut state, &mut out, heartbeat);
                    if heartbeat {
                        out.push(Up::Ping { t: self.milliseconds() });
                        beat = Some(Instant::now());
                    }
                    if !out.is_empty() {
                        break;
                    }
                    let until_beat = beat.map_or(Duration::ZERO, |at| self.timing.heartbeat.saturating_sub(at.elapsed()));
                    let wait = until_beat.min(self.timing.silence.saturating_sub(heard)).min(throttle.unwrap_or(Duration::MAX));
                    state = self.wake.wait_timeout(state, wait.max(Duration::from_millis(1))).unwrap_or_else(PoisonError::into_inner).0;
                }
            }
            for message in out {
                if let Up::Call { id, .. } = &message && !lock(&self.state).can_send_call(*id) {
                    continue;
                }
                if let Err(error) = writer.send(&message) {
                    break 'session End::Lost(format!("{error:#}"));
                }
            }
        };
        {
            let mut state = lock(&self.state);
            state.online = false;
            state.control = None;
            state.connection += 1;
            state.calls.clear();
            for (_, waiting) in std::mem::take(&mut state.waiting) {
                let _ = waiting.send(Err(anyhow!("The room connection was lost")));
            }
        }
        control.abort();
        end
    }

    /// Receives the host's messages of one connection.
    fn read(&self, mut reader: WireReader, connection: u64) {
        let end = loop {
            let message = match reader.receive::<Down>(MESSAGE_LIMIT) {
                Ok(message) => message,
                Err(error) => break End::Lost(format!("{error:#}")),
            };
            {
                let mut state = lock(&self.state);
                if state.connection != connection || state.stop {
                    return;
                }
                // Reading a large message takes a while as well.
                state.heard = Some(Instant::now());
            }
            if let Err(end) = self.handle_on(connection, message) {
                break end;
            }
        };
        let mut state = lock(&self.state);
        if state.connection == connection && state.failed.is_none() {
            state.failed = Some(end);
        }
        self.wake.notify_all();
    }

    #[cfg(test)]
    fn handle(&self, message: Down) -> Result<(), End> {
        let connection = lock(&self.state).connection;
        self.handle_on(connection, message)
    }

    fn handle_on(&self, connection: u64, message: Down) -> Result<(), End> {
        let _delivery = lock(&self.delivery);
        {
            let state = lock(&self.state);
            if state.connection != connection || state.stop {
                return Ok(());
            }
        }
        match message {
            Down::Snapshot { epoch, snapshot } => {
                let snapshot = stripped(*snapshot);
                verify(&snapshot).map_err(|error| End::Lost(format!("{error:#}")))?;
                {
                    let mut state = lock(&self.state);
                    // Validation can outlast the connection. Change the target
                    // together with the accepted snapshot, never before it.
                    if state.connection != connection || state.stop { return Ok(()); }
                    lock(&self.guest.target).id = snapshot.active_session.clone();
                    state.epoch = epoch;
                    state.snapshot = Some(snapshot.clone());
                    #[cfg(test)]
                    {
                        state.fulls += 1;
                    }
                }
                (self.sink)(LinkEvent::Snapshot(snapshot));
            }
            Down::Delta(delta) => {
                let mut state = lock(&self.state);
                match state.snapshot.as_ref() {
                    Some(held) if held.revision == delta.from => {
                        // The held room stays in place while the update applies to a copy: a
                        // reconnect meanwhile resumes from it instead of asking for the whole room.
                        let mut snapshot = held.clone();
                        drop(state);
                        let applied = delta::apply(&mut snapshot, &delta)
                            .and_then(|()| {
                                anyhow::ensure!(delta::digest(&snapshot)? == delta.digest, "The room update did not match");
                                Ok(())
                            })
                            .and_then(|()| verify(&snapshot));
                        let mut state = lock(&self.state);
                        if state.connection != connection || state.stop || state.snapshot.as_ref().is_none_or(|held| held.revision != delta.from) {
                            // Another connection brought a newer room meanwhile: this update is old.
                        } else if applied.is_ok() {
                            lock(&self.guest.target).id = snapshot.active_session.clone();
                            state.snapshot = Some(snapshot.clone());
                            drop(state);
                            (self.sink)(LinkEvent::Snapshot(snapshot));
                        } else {
                            // Start over from a whole snapshot.
                            state.resync = true;
                            self.wake.notify_all();
                        }
                    }
                    // An update this guest already has.
                    Some(held) if delta.to <= held.revision => {}
                    _ => {
                        state.resync = true;
                        self.wake.notify_all();
                    }
                }
            }
            Down::Presence(presence) => (self.sink)(LinkEvent::Presence(presence)),
            Down::Peers(peers) => (self.sink)(LinkEvent::Peers(peers)),
            Down::Pong { t, host_ms } => {
                let ping = self.milliseconds().saturating_sub(t).min(60_000) as u32;
                // Host clock offset, assuming a symmetric round trip.
                let offset = host_ms as i64 + i64::from(ping / 2) - timestamp_ms() as i64;
                lock(&self.state).ping = Some(ping);
                self.wake.notify_all();
                (self.sink)(LinkEvent::Clock { ping, offset });
            }
            Down::Reply { id, error, reason } => {
                if let Some(waiting) = lock(&self.state).waiting.remove(&id) {
                    let _ = waiting.send(match (reason, error) {
                        (Some(reason), _) => Err(reason.received().into()),
                        (None, Some(message)) => Err(Error::from_text(&message).into()),
                        (None, None) => Ok(()),
                    });
                }
            }
            Down::Error(message) => return Err(ending(Error::from_text(&message))),
            Down::Ended(reason) => return Err(ending(reason)),
        }
        Ok(())
    }
}

/// Collects what is due to the host; returns how long a throttled presence change waits.
fn gather(state: &mut LinkState, out: &mut Vec<Up>, heartbeat: bool) -> Option<Duration> {
    while let Some((id, call)) = state.calls.pop_front() {
        out.push(Up::Call { id, call });
    }
    if std::mem::take(&mut state.resync) {
        out.push(Up::Resync);
    }
    let mut throttle = None;
    if let Some(presence) = &state.presence {
        let changed = state.presence_sent.as_ref().is_none_or(|(sent, _)| sent != presence);
        let wait = state.presence_sent.as_ref().map_or(Duration::ZERO, |(_, at)| PRESENCE_UP.saturating_sub(at.elapsed()));
        // Unchanged presence rides along with heartbeats, before the host forgets it.
        if (changed && wait.is_zero()) || heartbeat {
            out.push(Up::Presence(presence.clone()));
            state.presence_sent = Some((presence.clone(), Instant::now()));
        } else if changed {
            throttle = Some(wait);
        }
    }
    let shown = |(ping, activity): (Option<u32>, Option<u8>)| (ping.map(|ping| ping / 10), activity);
    let status = (state.ping, state.activity);
    if state.status_sent.map(shown) != Some(shown(status)) {
        out.push(Up::Status { ping: status.0, activity: status.1 });
        state.status_sent = Some(status);
    }
    if std::mem::take(&mut state.peer_due)
        && let Some(peer) = &state.peer
    {
        out.push(Up::Peer(peer.clone()));
    }
    throttle
}

/// Connects, serves and reconnects until the link stops or the host ends it.
fn run(shared: &Arc<Shared>) {
    let mut backoff = BACKOFF_FIRST;
    loop {
        if lock(&shared.state).stop {
            return;
        }
        match shared.open() {
            Ok(wire) => {
                let opened = Instant::now();
                let end = shared.session(wire);
                // A session that ends at once, time after time, is no reason to hurry.
                if opened.elapsed() > BACKOFF_LAST {
                    backoff = BACKOFF_FIRST;
                }
                if lock(&shared.state).stop {
                    return;
                }
                match end {
                    End::Lost(message) => (shared.sink)(LinkEvent::Lost(message)),
                    End::Ended(message) => {
                        (shared.sink)(LinkEvent::Ended(message));
                        return;
                    }
                }
            }
            Err(error) => {
                if lock(&shared.state).stop {
                    return;
                }
                match Error::find(&error) {
                    Some(Error::Unsupported) => {
                        (shared.sink)(LinkEvent::Unsupported);
                        return;
                    }
                    Some(reason) if reason.ends_visit() => {
                        (shared.sink)(LinkEvent::Ended(reason.clone()));
                        return;
                    }
                    _ => (shared.sink)(LinkEvent::Lost(format!("{error:#}"))),
                }
            }
        }
        // Jittered backoff, so that guests of a restarted host do not return all at once.
        let jitter = 0.5 + (Uuid::new_v4().as_u128() % 1000) as f64 / 2000.0;
        let state = lock(&shared.state);
        drop(
            shared
                .wake
                .wait_timeout_while(state, backoff.mul_f64(jitter), |state| !state.stop)
                .unwrap_or_else(PoisonError::into_inner),
        );
        backoff = (backoff * 2).min(BACKOFF_LAST);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use anyhow::Context;
    use crate::archive::Store;
    use crate::model::{Line, Scene};
    use crate::room::{Cursor, Host};

    const FAST: Timing = Timing { heartbeat: Duration::from_millis(200), silence: Duration::from_secs(2) };

    fn room(directory: &std::path::Path) -> Result<Host> {
        let mut scene = Scene::new("Studio".into());
        scene.editor_mode = crate::model::EditorMode::Edit;
        scene.roles = vec!["Hero".into()];
        for id in 1..=3 {
            scene.lines.push(Line { id, character: "Hero".into(), caption: "Hi".into(), start: id as f64, end: id as f64 + 0.5, ..Line::default() });
        }
        Host::start(0, "Alice".into(), scene, Store::new(directory.join("host"))?)
    }

    fn listen(guest: &Guest) -> (Link, mpsc::Receiver<LinkEvent>) {
        let (sender, events) = mpsc::channel();
        let sender = Mutex::new(sender);
        let link = Link::start(guest, FAST, move |event| {
            let _ = lock(&sender).send(event);
        });
        (link, events)
    }

    /// Waits for the first event `pick` accepts.
    fn until<T>(events: &mpsc::Receiver<LinkEvent>, mut pick: impl FnMut(LinkEvent) -> Option<T>) -> Result<T> {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let left = deadline.checked_duration_since(Instant::now()).ok_or_else(|| anyhow!("timed out"))?;
            if let Some(found) = pick(events.recv_timeout(left)?) {
                return Ok(found);
            }
        }
    }

    fn snapshot_at(events: &mpsc::Receiver<LinkEvent>, revision: u64) -> Result<Snapshot> {
        until(events, |event| match event {
            LinkEvent::Snapshot(snapshot) if snapshot.revision >= revision => Some(snapshot),
            _ => None,
        })
    }

    /// The room without guests' ping, which moves between revisions.
    fn settled(mut snapshot: Snapshot) -> Snapshot {
        snapshot.signals.peers.clear();
        snapshot
    }

    fn fulls(link: &Link) -> usize {
        lock(&link.shared.state).fulls
    }

    #[test]
    fn an_edit_reaches_a_subscribed_guest_within_200_ms() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let host = room(directory.path())?;
        let guest = Guest::join(&host.invite("127.0.0.1"), &host.code, "Bob")?;
        let (link, events) = listen(&guest);
        let first = snapshot_at(&events, 0)?;
        assert_eq!(settled(first), settled(stripped(host.snapshot())));
        for round in 0..5 {
            let line = host.snapshot().scene.lines[0].clone();
            let mut changed = line.clone();
            changed.caption = format!("Take {round}");
            let started = Instant::now();
            host.apply(Edit::UpdateLine { expected: line, line: changed })?;
            let revision = host.snapshot().revision;
            let seen = snapshot_at(&events, revision)?;
            assert!(started.elapsed() < Duration::from_millis(200), "took {:?}", started.elapsed());
            assert_eq!(seen.scene.lines[0].caption, format!("Take {round}"));
            assert_eq!(settled(seen), settled(stripped(host.snapshot())), "No drift between the guest and the host");
        }
        // Edits travel over the session and their updates come back the same way.
        guest.edit(Edit::Chat("over the session".into()))?;
        let seen = snapshot_at(&events, host.snapshot().revision)?;
        assert_eq!(seen.chat.last().map(|message| message.text.as_str()), Some("over the session"));
        assert_eq!(fulls(&link), 1, "Only the first update was a whole snapshot");
        Ok(())
    }

    #[test]
    fn live_edits_keep_the_scene_of_the_job_that_queued_them() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let host = room(directory.path())?;
        let guest = Guest::join(&host.invite("127.0.0.1"), &host.code, "Bob")?;
        let (link, events) = listen(&guest);
        let old = guest.for_scene(snapshot_at(&events, 0)?.active_session);
        host.replace(host.snapshot().scene, vec![])?;
        snapshot_at(&events, host.snapshot().revision)?;
        assert!(link.online());
        let refused = old.edit(Edit::Chat("old scene".into())).unwrap_err();
        assert_eq!(Error::find(&refused), Some(&Error::SceneChanged));
        guest.edit(Edit::Chat("new scene".into()))?;
        assert!(host.snapshot().chat.iter().all(|message| message.text != "old scene"));
        Ok(())
    }

    #[test]
    fn no_live_edit_can_be_accepted_after_the_final_snapshot() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let host = room(directory.path())?;
        let guest = Guest::join(&host.invite("127.0.0.1"), &host.code, "Bob")?;
        let (_link, events) = listen(&guest);
        snapshot_at(&events, 0)?;
        let saved = host.close_snapshot();
        assert!(guest.edit(Edit::Chat("too late".into())).is_err());
        assert_eq!(host.snapshot().revision, saved.revision);
        Ok(())
    }

    /// cargo test --locked --lib ten_person_room -- --ignored
    /// Set DUBLINE_STRESS_ROUNDS to run more eight-second rounds (default 8).
    #[test]
    #[ignore = "runs longer than the host's 60 second presence timeout"]
    fn ten_person_room_survives_concurrent_recording_and_lost_replies() -> Result<()> {
        let rounds = std::env::var("DUBLINE_STRESS_ROUNDS").ok()
            .map(|text| text.parse::<u64>()).transpose()?.unwrap_or(8);
        anyhow::ensure!(rounds >= 8 && rounds <= u64::MAX / 8, "Expected at least 8 eight-second rounds");
        let directory = tempfile::tempdir()?;
        let mut scene = Scene::new("Episode".into());
        for id in 1..=8 {
            let role = format!("Role{id}");
            scene.roles.push(role.clone());
            scene.role_claims.insert(role.clone(), format!("Actor{id}"));
            scene.lines.push(Line { id, character: role, start: id as f64, end: id as f64 + 0.5, ..Default::default() });
        }
        let host = Host::start(0, "Host".into(), scene, Store::new(directory.path().join("host"))?)?;
        let mut guests = Vec::new();
        let mut links = Vec::new();
        for id in 0..=8 {
            let name = format!("Actor{id}");
            let guest = Guest::join_as(&host.invite("127.0.0.1"), &host.code, &name, &name)?;
            let link = Link::start(&guest, Timing::default(), |_| {});
            guests.push(guest);
            links.push(link);
        }
        let caught_up = || -> Result<()> {
            let expected = settled(stripped(host.snapshot()));
            let deadline = Instant::now() + Duration::from_secs(10);
            while links.iter().any(|link| {
                let state = lock(&link.shared.state);
                !state.online || state.snapshot.clone().map(settled).as_ref() != Some(&expected)
            }) {
                anyhow::ensure!(Instant::now() < deadline, "Guests did not converge on revision {}", expected.revision);
                std::thread::sleep(Duration::from_millis(50));
            }
            Ok(())
        };
        caught_up()?;
        let operation = Uuid::new_v4().to_string();
        guests[0].edit_once(Edit::Chat("once".into()), operation.clone())?;
        let start = Instant::now();
        std::thread::scope(|scope| -> Result<()> {
            let mut jobs = Vec::new();
            for (index, guest) in guests.iter().enumerate().skip(1) {
                let store = Store::new(directory.path().join(format!("actor-{index}")))?;
                let host = &host;
                jobs.push(scope.spawn(move || -> Result<()> {
                    let id = index as u64;
                    for round in 0..rounds * 8 {
                        guest.edit(Edit::Recording(Some(id)))?;
                        if round % 8 == 0 {
                            let take = crate::model::Take {
                                asset: Some(crate::room::tests::wav(&store)?),
                                upload_id: Some(Uuid::new_v4().to_string()), ..Default::default()
                            };
                            let previous = host.snapshot().scene.lines[index - 1].take.id.clone();
                            guest.upload(&store, id, previous, take)?;
                        }
                        guest.edit(Edit::Recording(None))?;
                        std::thread::sleep(Duration::from_secs(round + 1).saturating_sub(start.elapsed()));
                    }
                    Ok(())
                }));
            }
            for round in 0..rounds {
                let control = lock(&links[0].shared.state).control.clone().context("reviewer disconnected")?;
                control.abort();
                host.apply(Edit::SetTitle(format!("Episode {round}")))?;
                std::thread::sleep(Duration::from_secs(8));
            }
            for job in jobs {
                job.join().unwrap()?;
            }
            Ok(())
        })?;
        guests[0].edit_once(Edit::Chat("once".into()), operation)?;
        caught_up()?;
        let snapshot = host.snapshot();
        assert_eq!(snapshot.participants.len(), 10);
        assert!(snapshot.signals.recording.is_empty());
        assert!(snapshot.scene.lines.iter().all(|line| line.take.asset.is_some() && line.take_history.len() == crate::model::MAX_HISTORY));
        assert_eq!(snapshot.chat.iter().filter(|entry| entry.text == "once").count(), 1);
        Ok(())
    }

    #[test]
    fn a_resumed_session_gets_missed_deltas_and_a_replayed_operation_applies_once() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let host = room(directory.path())?;
        let guest = Guest::join(&host.invite("127.0.0.1"), &host.code, "Bob")?;
        let (link, events) = listen(&guest);
        snapshot_at(&events, 0)?;
        guest.edit_once(Edit::Chat("once".into()), "op-1".into())?;
        // The connection dies while the room keeps changing.
        let control = lock(&link.shared.state).control.clone().context("connected")?;
        control.abort();
        for round in 0..3 {
            host.apply(Edit::Chat(format!("missed {round}")))?;
        }
        // The answer to op-1 was lost, so the edit goes again after the reconnect.
        until(&events, |event| matches!(event, LinkEvent::Lost(_)).then_some(()))?;
        let revision = host.snapshot().revision;
        let seen = snapshot_at(&events, revision)?;
        assert_eq!(settled(seen), settled(stripped(host.snapshot())));
        assert_eq!(fulls(&link), 1, "The reconnect resumed with deltas");
        guest.edit_once(Edit::Chat("once".into()), "op-1".into())?;
        assert_eq!(host.snapshot().chat.iter().filter(|message| message.text == "once").count(), 1);
        Ok(())
    }

    #[test]
    fn presence_status_and_leases_travel_without_new_revisions() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let host = room(directory.path())?;
        let guest = Guest::join(&host.invite("127.0.0.1"), &host.code, "Bob")?;
        let (link, events) = listen(&guest);
        let revision = snapshot_at(&events, 0)?.revision;
        let pointer = Presence {
            selection: vec![1],
            cursor: Some(Cursor { time: 1.5, row_type: "role".into(), row_key: "Hero".into(), y: 0.5 }),
            editing: vec![2],
            clips: Vec::new(),
            busy: None,
        };
        link.set_presence(pointer.clone());
        link.set_activity(Some(40));
        let deadline = Instant::now() + Duration::from_secs(5);
        while host.presence(Some(Presence { selection: vec![3], ..Presence::default() })).is_empty() {
            assert!(Instant::now() < deadline, "presence did not arrive");
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(host.presence(Some(Presence { selection: vec![3], ..Presence::default() })), vec![("Bob".to_owned(), pointer)]);
        let alice = until(&events, |event| match event {
            LinkEvent::Presence(presence) if !presence.is_empty() => Some(presence),
            _ => None,
        })?;
        assert_eq!(alice, vec![("Alice".to_owned(), Presence { selection: vec![3], ..Presence::default() })]);
        let bob = until(&events, |event| match event {
            LinkEvent::Peers(peers) => peers.get("Bob").filter(|status| status.activity == Some(40) && status.ping.is_some()).cloned(),
            _ => None,
        })?;
        assert_eq!(bob.activity, Some(40));
        until(&events, |event| matches!(event, LinkEvent::Clock { .. }).then_some(()))?;
        assert_eq!(host.snapshot().revision, revision, "Presence and status do not move the revision");
        // Bob's lease on line 2 holds while his heartbeats renew it, longer than its lifetime.
        std::thread::sleep(super::super::state::PRESENCE_TTL + Duration::from_millis(500));
        let line = host.snapshot().scene.lines[1].clone();
        let mut changed = line.clone();
        changed.caption = "Hello".into();
        let refused = host.apply(Edit::UpdateLine { expected: line, line: changed });
        assert!(refused.err().is_some_and(|error| Error::find(&error) == Some(&Error::Locked { by: "Bob".into() })));
        Ok(())
    }

    #[test]
    fn guests_share_media_announced_over_the_session() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let host_store = Store::new(directory.path().join("host"))?;
        let source = directory.path().join("background.wav");
        std::fs::write(&source, vec![7u8; 200_000])?;
        let mut scene = Scene::new("Studio".into());
        scene.media.backing = Some(host_store.add(&source, false)?);
        let host = Host::start(0, "Alice".into(), scene, host_store)?;
        let invite = host.invite("127.0.0.1");
        let (first, second) = (Guest::join(&invite, &host.code, "Bob")?, Guest::join(&invite, &host.code, "Cid")?);
        for guest in [&first, &second] {
            guest.set_peer_sharing(true);
        }
        let (store_b, store_c) = (Store::new(directory.path().join("b"))?, Store::new(directory.path().join("c"))?);
        let (_link, events) = listen(&first);
        let snapshot = snapshot_at(&events, 0)?;
        first.sync(&store_b, &snapshot.scene)?;
        let server = crate::room::PeerServer::start(store_b.clone())?;
        server.set_shared(snapshot.scene.asset_refs().into_iter().map(str::to_owned).collect());
        first.announce(server.info());
        let name = snapshot.scene.media.backing.clone().context("backing")?;
        let deadline = Instant::now() + Duration::from_secs(5);
        while second.locate(&name)?.1.is_empty() {
            assert!(Instant::now() < deadline, "the offer did not arrive");
            std::thread::sleep(Duration::from_millis(20));
        }
        second.sync(&store_c, &snapshot.scene)?;
        assert_eq!(second.peer_downloads(), 1);
        Ok(())
    }

    #[test]
    fn hosts_without_sessions_and_guests_without_sessions_still_meet() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let host = room(directory.path())?;
        // A guest of the previous release joins with protocol 3 and polls.
        let mut old = Guest::join(&host.invite("127.0.0.1"), &host.code, "Old")?;
        let token = old.admit(3, &host.code, "Older", "")?;
        let older = Guest { token, ..old.clone() };
        assert!(older.poll(0)?.is_some_and(|snapshot| snapshot.participants.contains(&"Older".to_owned())));
        older.edit(Edit::Chat("still polling".into()))?;
        // A new guest of a host of the previous release falls back to polling.
        host.hub.legacy.store(true, Ordering::Relaxed);
        let guest = Guest::join(&host.invite("127.0.0.1"), &host.code, "Bob")?;
        let (_link, events) = listen(&guest);
        until(&events, |event| matches!(event, LinkEvent::Unsupported).then_some(()))?;
        guest.edit(Edit::Chat("one-shot".into()))?;
        assert!(guest.poll(0)?.is_some_and(|snapshot| snapshot.chat.iter().any(|message| message.text == "one-shot")));
        Ok(())
    }

    #[test]
    fn removed_and_forgotten_guests_end_their_session() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let host = room(directory.path())?;
        let guest = Guest::join(&host.invite("127.0.0.1"), &host.code, "Bob")?;
        let (_link, events) = listen(&guest);
        snapshot_at(&events, 0)?;
        host.apply(Edit::DisconnectParticipant("Bob".into()))?;
        let reason = until(&events, |event| match event {
            LinkEvent::Ended(reason) => Some(reason),
            _ => None,
        })?;
        assert_eq!(reason, Error::Removed);
        // A guest of protocol 4 hears the same from the text alone.
        let earlier = Guest::join_at(&host.invite("127.0.0.1"), &host.code, "Carol", "device-c", 4)?;
        let (_link, events) = listen(&earlier);
        until(&events, |event| matches!(event, LinkEvent::Snapshot(_)).then_some(()))?;
        host.apply(Edit::DisconnectParticipant("Carol".into()))?;
        let reason = until(&events, |event| match event {
            LinkEvent::Ended(reason) => Some(reason),
            _ => None,
        })?;
        assert_eq!(reason, Error::Removed);
        Ok(())
    }

    /// A session object without a connection, to drive the outbox directly.
    fn detached(token: &str) -> Arc<Session> {
        Arc::new(Session { token: token.into(), protocol: super::super::PROTOCOL, control: Control::Detached, outbox: Mutex::new(Outbox::default()), ready: Condvar::new() })
    }

    fn decode(bytes: &[u8]) -> Result<Down> {
        Ok(serde_json::from_slice(bytes)?)
    }

    /// Publishes `count` revisions that each add a chat message.
    fn churn(hub: &Hub, count: usize) {
        for _ in 0..count {
            let mut next = lock(&hub.inner).latest.snapshot.clone();
            next.revision += 1;
            next.chat.push(crate::room::Message {
                author: "Alice".into(),
                text: next.revision.to_string(),
                stamp: 1,
                system: None,
                params: BTreeMap::new(),
            });
            hub.publish(next);
        }
    }

    #[test]
    fn resumes_replay_the_ring_and_everything_else_gets_a_snapshot() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let host = room(directory.path())?;
        // This test publishes synthetic revisions directly. Keep the background
        // publisher from replacing them with the unchanged room on its next tick.
        let _state = lock(&host.state);
        let hub = &host.hub;
        let start = lock(&hub.inner).latest.snapshot.revision;
        churn(hub, 10);
        // Within the ring: the missed deltas, in order.
        let near = detached("near");
        hub.attach(&near, hub.epoch, start + 4);
        for expected in start + 5..=start + 10 {
            let Down::Delta(delta) = decode(&near.next(hub).context("delta")?)? else { bail!("expected a delta") };
            assert_eq!(delta.to, expected);
        }
        // Another start of the host (epoch), or a gap beyond the ring: the whole room.
        let other = detached("other");
        hub.attach(&other, hub.epoch + 1, start + 10);
        assert!(matches!(decode(&other.next(hub).context("snapshot")?)?, Down::Snapshot { .. }));
        churn(hub, RING_LENGTH + 5);
        let far = detached("far");
        hub.attach(&far, hub.epoch, start + 10);
        let Down::Snapshot { epoch, snapshot } = decode(&far.next(hub).context("snapshot")?)? else { bail!("expected a snapshot") };
        assert_eq!((epoch, snapshot.revision), (hub.epoch, start + 15 + RING_LENGTH as u64));
        Ok(())
    }

    #[test]
    fn a_slow_guest_releases_large_deltas_before_the_count_limit() {
        let slow = detached("slow");
        let bytes: Arc<[u8]> = vec![0; RING_BYTES / 2 + 1].into();
        let change = |from| Arc::new(Encoded { from, to: from + 1, bytes: bytes.clone() });
        slow.push(change(1));
        assert_eq!(lock(&slow.outbox).events.len(), 1);
        slow.push(change(2));
        slow.push(change(3));
        let outbox = lock(&slow.outbox);
        assert!(outbox.resync);
        assert!(outbox.events.is_empty());
        assert_eq!(Arc::strong_count(&bytes), 1);
    }

    #[test]
    fn a_lagging_guest_gets_one_snapshot_instead_of_its_backlog() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let host = room(directory.path())?;
        let _state = lock(&host.state); // Only churn() publishes during this test.
        let hub = &host.hub;
        let slow = detached("slow");
        let latest = lock(&hub.inner).latest.snapshot.revision;
        hub.attach(&slow, hub.epoch, latest);
        churn(hub, QUEUE + 3);
        let last = lock(&hub.inner).latest.snapshot.revision;
        let Down::Snapshot { snapshot, .. } = decode(&slow.next(hub).context("snapshot")?)? else { bail!("expected a snapshot") };
        assert_eq!(snapshot.revision, last);
        assert!(snapshot.chat.iter().any(|message| message.text == last.to_string()));
        // Afterwards it follows deltas again.
        churn(hub, 1);
        assert!(matches!(decode(&slow.next(hub).context("delta")?)?, Down::Delta(_)));
        Ok(())
    }

    /// Counts the bytes between guests and the host.
    fn proxy(port: u16) -> Result<(u16, Arc<std::sync::atomic::AtomicU64>)> {
        let listener = std::net::TcpListener::bind("127.0.0.1:0")?;
        let local = listener.local_addr()?.port();
        let bytes = Arc::new(std::sync::atomic::AtomicU64::new(0));
        let counted = bytes.clone();
        std::thread::spawn(move || {
            for client in listener.incoming().flatten() {
                let Ok(server) = std::net::TcpStream::connect(("127.0.0.1", port)) else { continue };
                for (mut from, mut to) in [(client.try_clone().unwrap(), server.try_clone().unwrap()), (server, client)] {
                    let counted = counted.clone();
                    std::thread::spawn(move || {
                        let mut buffer = [0u8; 16 * 1024];
                        while let Ok(count) = std::io::Read::read(&mut from, &mut buffer) {
                            if count == 0 || std::io::Write::write_all(&mut to, &buffer[..count]).is_err() {
                                break;
                            }
                            counted.fetch_add(count as u64, Ordering::Relaxed);
                        }
                        let _ = to.shutdown(std::net::Shutdown::Both);
                    });
                }
            }
        });
        Ok((local, bytes))
    }

    /// Traffic and latency of polling against live sessions; run with `--ignored --nocapture`.
    #[test]
    #[ignore]
    fn measure_traffic_and_latency() -> Result<()> {
        const SPAN: Duration = Duration::from_secs(15);
        let directory = tempfile::tempdir()?;
        let mut scene = Scene::new("Studio".into());
        scene.roles = vec!["Hero".into()];
        for id in 1..=300 {
            scene.lines.push(Line { id, character: "Hero".into(), caption: format!("Caption number {id} of the scene, a usual length"), start: id as f64 * 2.0, end: id as f64 * 2.0 + 1.5, ..Line::default() });
        }
        let host = Host::start(0, "Alice".into(), scene, Store::new(directory.path().join("host"))?)?;
        let presence = Presence { selection: vec![1], ..Presence::default() };
        for live in [false, true] {
            for editing in [false, true] {
                let (port, bytes) = proxy(host.port)?;
                let invite = format!("127.0.0.1:{port}#{}", host.public_key);
                let guest = Guest::join(&invite, &host.code, if live { "Live" } else { "Poll" })?;
                let seen = Arc::new(Mutex::new(Vec::<(u64, Instant)>::new()));
                let stop = Arc::new(AtomicBool::new(false));
                let follower = {
                    let (guest, seen, stop, presence) = (guest.clone(), seen.clone(), stop.clone(), presence.clone());
                    std::thread::spawn(move || -> Result<()> {
                        if live {
                            let (link, events) = listen_with(&guest, Timing::default());
                            link.set_presence(presence);
                            while !stop.load(Ordering::Relaxed) {
                                if let Ok(LinkEvent::Snapshot(snapshot)) = events.recv_timeout(Duration::from_millis(50)) {
                                    lock(&seen).push((snapshot.revision, Instant::now()));
                                }
                            }
                        } else {
                            let mut revision = 0;
                            let mut ping = None;
                            while !stop.load(Ordering::Relaxed) {
                                let started = Instant::now();
                                let answer = guest.poll_full(revision, ping, None, Some(presence.clone()), None)?;
                                ping = Some(started.elapsed().as_millis() as u32);
                                if let Some(snapshot) = answer.snapshot {
                                    revision = snapshot.revision;
                                    lock(&seen).push((revision, Instant::now()));
                                }
                                std::thread::sleep(Duration::from_millis(450).saturating_sub(started.elapsed()));
                            }
                        }
                        Ok(())
                    })
                };
                std::thread::sleep(Duration::from_secs(2));
                let start = bytes.load(Ordering::Relaxed);
                let began = Instant::now();
                let mut edits = Vec::new();
                while began.elapsed() < SPAN {
                    if editing {
                        let line = host.snapshot().scene.lines[7].clone();
                        let mut changed = line.clone();
                        changed.caption = format!("Edited {}", edits.len());
                        host.apply(Edit::UpdateLine { expected: line, line: changed })?;
                        edits.push((host.snapshot().revision, Instant::now()));
                    }
                    std::thread::sleep(Duration::from_millis(500));
                }
                let used = bytes.load(Ordering::Relaxed) - start;
                std::thread::sleep(Duration::from_millis(600));
                stop.store(true, Ordering::Relaxed);
                follower.join().expect("follower")?;
                let seen = lock(&seen).clone();
                let mut delays: Vec<u128> = edits
                    .iter()
                    .filter_map(|(revision, at)| seen.iter().find(|(got, _)| got >= revision).map(|(_, when)| when.duration_since(*at).as_millis()))
                    .collect();
                delays.sort_unstable();
                let per_minute = used as f64 * 60.0 / began.elapsed().as_secs_f64() / 1024.0;
                let median = delays.get(delays.len() / 2).copied().unwrap_or_default();
                let worst = delays.last().copied().unwrap_or_default();
                println!(
                    "{} {}: {per_minute:.1} KiB/min, edit to guest median {median} ms, worst {worst} ms ({} edits)",
                    if live { "live" } else { "poll" },
                    if editing { "editing" } else { "idle" },
                    delays.len()
                );
                guest.leave()?;
            }
        }
        Ok(())
    }

    fn listen_with(guest: &Guest, timing: Timing) -> (Link, mpsc::Receiver<LinkEvent>) {
        let (sender, events) = mpsc::channel();
        let sender = Mutex::new(sender);
        let link = Link::start(guest, timing, move |event| {
            let _ = lock(&sender).send(event);
        });
        (link, events)
    }

    #[test]
    fn a_replaced_reader_cannot_switch_the_scene_or_apply_a_late_delta() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let host = room(directory.path())?;
        let guest = Guest::join(&host.invite("127.0.0.1"), &host.code, "Bob")?;
        let (link, events) = listen(&guest);
        let _ = snapshot_at(&events, 0)?;
        let (old_connection, current) = {
            let state = lock(&link.shared.state);
            (state.connection - 1, state.snapshot.clone().context("current room")?)
        };
        let mut late = current.clone();
        late.active_session = Some(Uuid::new_v4().to_string());
        late.scene.title = "Old room".into();
        late.revision += 1;
        let delta = delta::diff(&current, &late)?;
        assert!(link.shared.handle_on(old_connection, Down::Delta(Box::new(delta))).is_ok());
        assert!(link.shared.handle_on(old_connection, Down::Snapshot { epoch: 42, snapshot: Box::new(late) }).is_ok());
        assert_eq!(lock(&link.shared.state).snapshot.as_ref(), Some(&current));
        assert_eq!(lock(&guest.target).id, current.active_session);
        assert!(!events.try_iter().any(|event| matches!(event, LinkEvent::Snapshot(snapshot) if snapshot.scene.title == "Old room")));
        Ok(())
    }

    #[test]
    fn a_delta_that_does_not_add_up_makes_the_guest_fetch_the_whole_room() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let host = room(directory.path())?;
        let guest = Guest::join(&host.invite("127.0.0.1"), &host.code, "Bob")?;
        let (link, events) = listen(&guest);
        let first = snapshot_at(&events, 0)?;
        let wait_fulls = |count: usize| -> Result<()> {
            let deadline = Instant::now() + Duration::from_secs(10);
            while fulls(&link) < count {
                anyhow::ensure!(Instant::now() < deadline, "no whole snapshot came");
                std::thread::sleep(Duration::from_millis(10));
            }
            Ok(())
        };
        let mut forged = first.clone();
        forged.revision += 1;
        forged.scene.title = "Forged".into();
        // A delta whose result does not match its digest: the guest drifted.
        let mut drift = delta::diff(&first, &forged)?;
        drift.digest ^= 1;
        assert!(link.shared.handle(Down::Delta(Box::new(drift))).is_ok());
        wait_fulls(2)?;
        // A delta that skips revisions the guest never had.
        let mut gap = delta::diff(&first, &forged)?;
        (gap.from, gap.to) = (first.revision + 50, first.revision + 51);
        assert!(link.shared.handle(Down::Delta(Box::new(gap))).is_ok());
        wait_fulls(3)?;
        // A delta the guest already holds changes nothing and asks for nothing.
        let held = lock(&link.shared.state).snapshot.clone().context("snapshot")?;
        let mut old = delta::diff(&first, &forged)?;
        (old.from, old.to) = (0, held.revision);
        assert!(link.shared.handle(Down::Delta(Box::new(old))).is_ok());
        assert!(!lock(&link.shared.state).resync && lock(&link.shared.state).snapshot.as_ref() == Some(&held));
        // The guest never showed the forged room, and ends up with the host's.
        let shown: Vec<Snapshot> = events.try_iter().filter_map(|event| if let LinkEvent::Snapshot(snapshot) = event { Some(snapshot) } else { None }).collect();
        assert!(shown.iter().all(|snapshot| snapshot.scene.title == "Studio"));
        assert_eq!(settled(held), settled(stripped(host.snapshot())));
        Ok(())
    }

    #[test]
    fn the_ring_of_recent_deltas_keeps_to_its_byte_budget() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let host = room(directory.path())?;
        let _state = lock(&host.state); // Only the synthetic updates below may enter the ring.
        let hub = &host.hub;
        let start = lock(&hub.inner).latest.snapshot.revision;
        // Large updates: the byte budget binds long before the count of deltas does.
        for round in 0..40 {
            let mut next = lock(&hub.inner).latest.snapshot.clone();
            next.revision += 1;
            next.chat.push(crate::room::Message { author: "Alice".into(), text: format!("{round}{}", "x".repeat(200_000)), stamp: 1, system: None, params: BTreeMap::new() });
            hub.publish(next);
        }
        let (kept, oldest) = {
            let inner = lock(&hub.inner);
            assert!(inner.ring_bytes <= RING_BYTES, "{} bytes kept", inner.ring_bytes);
            assert_eq!(inner.ring_bytes, inner.ring.iter().map(|event| event.bytes.len()).sum::<usize>());
            (inner.ring.len(), inner.ring.front().context("ring")?.from)
        };
        assert!(kept < 40 && kept > 5, "{kept} deltas kept");
        // A guest that holds an evicted revision gets the room whole; one inside gets deltas.
        let evicted = detached("evicted");
        hub.attach(&evicted, hub.epoch, start + 1);
        assert!(matches!(decode(&evicted.next(hub).context("snapshot")?)?, Down::Snapshot { .. }));
        let recent = detached("recent");
        hub.attach(&recent, hub.epoch, oldest);
        let Down::Delta(delta) = decode(&recent.next(hub).context("delta")?)? else { bail!("expected a delta") };
        assert_eq!(delta.from, oldest);
        Ok(())
    }

    /// A host that admits one guest, keeps its session alive and leaves the first edit
    /// unanswered. Returns the port, its key and the operations the edits carried.
    fn unanswering_host() -> Result<(u16, Vec<u8>, Arc<Mutex<Vec<Option<String>>>>)> {
        let keys = snow::Builder::new(crate::room::NOISE.parse()?).generate_keypair()?;
        let listener = std::net::TcpListener::bind("127.0.0.1:0")?;
        let port = listener.local_addr()?.port();
        let heard: Arc<Mutex<Vec<Option<String>>>> = Arc::default();
        let operations = heard.clone();
        std::thread::spawn(move || {
            for socket in listener.incoming().flatten() {
                let (key, operations) = (keys.private.clone(), operations.clone());
                std::thread::spawn(move || -> Result<()> {
                    let mut wire = Wire::connect(socket, &key, true)?;
                    match wire.receive::<Request>(MANIFEST_LIMIT)? {
                        Request::Join { .. } => wire.send(&Response::JoinedScene { token: "token".into(), scene: None, recording_info: false, sizes: false })?,
                        Request::Open { .. } => {
                            wire.send(&Response::Opened { epoch: 1 })?;
                            loop {
                                match wire.receive::<Up>(MANIFEST_LIMIT)? {
                                    Up::Ping { t } => wire.send(&Down::Pong { t, host_ms: timestamp_ms() })?,
                                    Up::Call { id, call: Call::Edit { operation, .. } } => {
                                        let mut heard = lock(&operations);
                                        heard.push(operation);
                                        if heard.len() > 1 {
                                            wire.send(&Down::Reply { id, error: None, reason: None })?;
                                        }
                                    }
                                    _ => {}
                                }
                            }
                        }
                        _ => {}
                    }
                    Ok(())
                });
            }
        });
        Ok((port, keys.public, heard))
    }

    #[test]
    fn a_timeout_drops_unsent_edits_even_if_the_writer_already_took_the_batch() {
        let mut state = LinkState::default();
        for id in 1..=3 {
            state.waiting.insert(id, mpsc::channel().0);
            state.calls.push_back((id, Call::Edit {
                edit: Box::new(Edit::Chat(format!("edit {id}"))), operation: None, target: None,
            }));
        }
        state.expire_call(1);
        let mut batch = vec![];
        gather(&mut state, &mut batch, false);
        assert!(!batch.iter().any(|message| matches!(message, Up::Call { id: 1, .. })));
        state.expire_call(2);
        let deliverable: Vec<_> = batch.iter().filter_map(|message| match message {
            Up::Call { id, .. } if state.can_send_call(*id) => Some(*id),
            _ => None,
        }).collect();
        assert_eq!(deliverable, [3]);
    }

    #[test]
    #[ignore = "waits out the 15 seconds an edit has to be answered"]
    fn an_unanswered_edit_is_given_up_and_can_be_sent_again_on_the_same_session() -> Result<()> {
        let (port, key, heard) = unanswering_host()?;
        let guest = Guest::join(&format!("127.0.0.1:{port}#{}", hex::encode(key)), "code", "Bob")?;
        let (link, events) = listen(&guest);
        until(&events, |event| matches!(event, LinkEvent::Clock { .. }).then_some(()))?;
        let started = Instant::now();
        let error = guest.edit_once(Edit::Chat("hello".into()), "op-1".into()).unwrap_err();
        assert!(error.to_string().contains("did not answer"), "{error:#}");
        assert!(started.elapsed() >= CALL_TIMEOUT && started.elapsed() < CALL_TIMEOUT + Duration::from_secs(5));
        assert!(link.online() && lock(&link.shared.state).waiting.is_empty(), "The session goes on without the edit");
        // The host recognizes the repetition by its operation.
        guest.edit_once(Edit::Chat("hello".into()), "op-1".into())?;
        assert_eq!(*lock(&heard), [Some("op-1".to_owned()), Some("op-1".to_owned())]);
        assert!(!events.try_iter().any(|event| matches!(event, LinkEvent::Lost(_))));
        Ok(())
    }

    /// Opens a session as `guest` without the link that keeps it alive.
    fn open(guest: &Guest) -> Result<Wire> {
        let mut wire = guest.connect()?;
        wire.send(&Request::Open { token: guest.token.clone(), epoch: 0, revision: 0 })?;
        assert!(matches!(wire.response()?, Response::Opened { .. }));
        Ok(wire)
    }

    /// Reads host messages until the connection ends.
    fn drained(wire: &mut Wire) -> Duration {
        let started = Instant::now();
        while wire.receive::<Down>(MESSAGE_LIMIT).is_ok() {}
        started.elapsed()
    }

    #[test]
    fn a_second_session_of_the_same_guest_replaces_the_first() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let host = room(directory.path())?;
        let guest = Guest::join(&host.invite("127.0.0.1"), &host.code, "Bob")?;
        let other = Guest::join(&host.invite("127.0.0.1"), &host.code, "Cid")?;
        let (_link, events) = listen(&other);
        snapshot_at(&events, 0)?;
        let mut first = open(&guest)?;
        assert!(matches!(first.receive::<Down>(MESSAGE_LIMIT)?, Down::Snapshot { .. }));
        let mut second = open(&guest)?;
        assert!(drained(&mut first) < Duration::from_secs(5), "The first connection ends when the second opens");
        assert!(matches!(second.receive::<Down>(MESSAGE_LIMIT)?, Down::Snapshot { .. }));
        assert_eq!(host.hub.sessions().len(), 2, "One session each");
        // The guest keeps its place and hears the room on the second connection only.
        let mut participants = host.snapshot().participants;
        participants.sort();
        assert_eq!(participants, ["Alice", "Bob", "Cid"]);
        host.apply(Edit::Chat("still here".into()))?;
        loop {
            match second.receive::<Down>(MESSAGE_LIMIT)? {
                Down::Delta(delta) if delta.to == host.snapshot().revision => break,
                _ => {}
            }
        }
        // Another guest's session is left alone.
        assert!(!events.try_iter().any(|event| matches!(event, LinkEvent::Lost(_))));
        Ok(())
    }

    #[test]
    fn the_host_waits_out_a_short_silence_of_a_guest() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let host = room(directory.path())?;
        let guest = Guest::join(&host.invite("127.0.0.1"), &host.code, "Bob")?;
        let _wire = open(&guest)?;
        let session = host.hub.sessions().pop().context("session")?;
        let opened = Instant::now();
        while opened.elapsed() < HOST_SILENCE / 2 {
            anyhow::ensure!(!lock(&session.outbox).closed, "The host ended the session after {:?}", opened.elapsed());
            std::thread::sleep(Duration::from_millis(50));
        }
        Ok(())
    }

    #[test]
    fn a_session_that_falls_silent_is_ended_and_the_guest_can_open_another() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let host = room(directory.path())?;
        let guest = Guest::join(&host.invite("127.0.0.1"), &host.code, "Bob")?;
        let keys = snow::Builder::new(crate::room::NOISE.parse()?).generate_keypair()?;
        let listener = std::net::TcpListener::bind("127.0.0.1:0")?;
        let port = listener.local_addr()?.port();
        let (state, hub, token) = (host.state.clone(), host.hub.clone(), guest.token.clone());
        let serving = std::thread::spawn(move || -> Result<()> {
            let (socket, remote) = listener.accept()?;
            // Detached: the session keeps the short waiting time of this connection.
            let wire = Wire::connect_within(socket, &keys.private, true, Duration::from_secs(2))?;
            serve(Wire { control: Control::Detached, ..wire }, &state, &hub, &token, 0, 0, remote.ip());
            Ok(())
        });
        let mut wire = Wire::connect(std::net::TcpStream::connect(("127.0.0.1", port))?, &keys.public, false)?;
        assert!(matches!(wire.response()?, Response::Opened { .. }));
        // Heartbeats keep it open past the waiting time.
        let started = Instant::now();
        let mut last = started;
        while started.elapsed() < Duration::from_secs(3) {
            last = Instant::now();
            wire.send(&Up::Ping { t: 7 })?;
            while !matches!(wire.receive::<Down>(MESSAGE_LIMIT)?, Down::Pong { t: 7, .. }) {}
            std::thread::sleep(Duration::from_millis(100));
        }
        assert_eq!(host.hub.sessions().len(), 1);
        drained(&mut wire);
        let quiet = last.elapsed();
        assert!(quiet >= Duration::from_millis(1900) && quiet < Duration::from_secs(7), "{quiet:?}");
        serving.join().expect("serve")?;
        assert!(host.hub.sessions().is_empty());
        let (_link, events) = listen(&guest);
        assert!(snapshot_at(&events, 0)?.participants.contains(&"Bob".to_owned()), "The guest kept its place");
        Ok(())
    }

    #[test]
    fn reasons_newer_than_the_wire_format_arrive_typed_over_a_session() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let host = room(directory.path())?;
        let guest = Guest::join(&host.invite("127.0.0.1"), &host.code, "Bob")?;
        let (link, _events) = listen(&guest);
        for reason in [Error::HistoryFull, Error::SceneChanged, Error::NotOwner, Error::Other("Timings are locked".into())] {
            let message = Down::Reply { id: 77, error: Some(reason.to_string()), reason: Some(reason.clone().for_protocol(crate::room::PROTOCOL)) };
            let (sender, answer) = mpsc::channel();
            lock(&link.shared.state).waiting.insert(77, sender);
            assert!(link.shared.handle(decode(&encode(&message))?).is_ok());
            let error = answer.recv_timeout(Duration::from_secs(1))?.unwrap_err();
            assert_eq!(Error::find(&error), Some(&reason));
            assert_eq!(Error::find(&error).map(Error::keeps_take), Some(!matches!(reason, Error::Other(_))));
        }
        Ok(())
    }
}
