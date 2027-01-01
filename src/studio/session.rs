//! Who the scene is shared with. What only a room needs lives in the variant of its
//! mode, so it cannot outlive the room or exist while working alone.
use super::{live, pending::Ahead};
use crate::{
    relay::Published,
    room::{Edit, Guest, Host, PeerServer, Presence, State},
    tunnel::Tunnel,
};
use std::cell::RefCell;
use std::collections::{BTreeSet, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

pub(super) enum Session {
    /// Alone: the scene's rules and undo history, with the scene generation they match.
    Local { document: Option<(u64, State)> },
    Hosting(Box<HostSession>),
    Joined(Box<GuestSession>),
}

impl Default for Session {
    fn default() -> Self {
        Session::Local { document: None }
    }
}

/// A room this participant hosts.
pub(super) struct HostSession {
    pub host: Host,
    /// The room offered through a relay server.
    pub published: Option<Published>,
    /// The Cloudflare quick tunnel of the room.
    pub tunnel: Option<Tunnel>,
    /// The room revision the window shows.
    pub revision: u64,
    /// When the session list was last published.
    pub sessions_published: Instant,
}

impl HostSession {
    pub fn new(host: Host) -> Self {
        Self { host, published: None, tunnel: None, revision: 0, sessions_published: Instant::now() - Duration::from_secs(60) }
    }
}

/// A room this participant joined.
pub(super) struct GuestSession {
    pub guest: Guest,
    /// A poll or a rejoin is under way.
    pub polling: bool,
    /// While reconnecting, do not replay anything before seeing which scene is open.
    pub awaiting_snapshot: bool,
    /// The room revision the window shows.
    pub revision: u64,
    pub last_poll: Instant,
    /// The live room session; polling takes over when the host has none.
    pub link: Option<live::Live>,
    /// Shared by the initial download, live updates and legacy polling.
    pub downloads: live::Downloads,
    /// The host refused live sessions (an older release): poll it instead.
    pub live_refused: bool,
    /// This guest's presence as the background poll sends it.
    pub poll_presence: Arc<Mutex<Presence>>,
    /// The server sharing room media with other participants.
    pub peer_server: Option<PeerServer>,
    pub peer_announced: Instant,
    /// Edits not yet confirmed by the host, oldest first (`editor.pending`).
    pub edit_queue: VecDeque<(String, Edit)>,
    pub edit_in_flight: bool,
    pub edit_retry: Option<Instant>,
    /// Edits the host accepted that no snapshot has brought yet, each with the revision the
    /// room has at least once it holds the edit.
    pub confirmed: Vec<(u64, String, Edit)>,
    /// The scene with the edits of both lists applied.
    pub ahead: RefCell<Option<Ahead>>,
    /// Takes delivered recently: upload id, line and the take each replaced.
    pub delivered: Vec<(String, u64, Option<String>)>,
    /// Failed media downloads the person was told of, until they work again.
    pub media_told: BTreeSet<String>,
}

impl GuestSession {
    pub fn new(guest: Guest) -> Self {
        Self {
            guest,
            polling: false,
            awaiting_snapshot: false,
            revision: 0,
            last_poll: Instant::now() - Duration::from_secs(60),
            link: None,
            downloads: live::Downloads::default(),
            live_refused: false,
            poll_presence: Arc::default(),
            peer_server: None,
            peer_announced: Instant::now() - Duration::from_secs(60),
            edit_queue: VecDeque::new(),
            edit_in_flight: false,
            edit_retry: None,
            confirmed: Vec::new(),
            ahead: RefCell::default(),
            delivered: Vec::new(),
            media_told: BTreeSet::new(),
        }
    }
}

impl Session {
    pub fn host(&self) -> Option<&Host> {
        self.hosting().map(|session| &session.host)
    }

    pub fn guest(&self) -> Option<&Guest> {
        self.joined().map(|session| &session.guest)
    }

    pub fn hosting(&self) -> Option<&HostSession> {
        match self {
            Session::Hosting(session) => Some(session),
            _ => None,
        }
    }

    pub fn hosting_mut(&mut self) -> Option<&mut HostSession> {
        match self {
            Session::Hosting(session) => Some(session),
            _ => None,
        }
    }

    pub fn joined(&self) -> Option<&GuestSession> {
        match self {
            Session::Joined(session) => Some(session),
            _ => None,
        }
    }

    pub fn joined_mut(&mut self) -> Option<&mut GuestSession> {
        match self {
            Session::Joined(session) => Some(session),
            _ => None,
        }
    }

    /// Guest edits waiting for the host.
    pub fn queued_edits(&self) -> usize {
        self.joined().map_or(0, |session| session.edit_queue.len())
    }
}
