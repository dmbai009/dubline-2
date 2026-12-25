//! Optional TCP rendezvous for rooms on different networks. Room traffic stays
//! encrypted between desktop clients and the host independently of the relay.
use crate::room::{Gate, Ticket};
use anyhow::{Context, Result, ensure};
use std::collections::{BTreeMap, VecDeque};
use std::io::{self, Read, Write};
use std::net::{IpAddr, Shutdown, SocketAddr, TcpListener, TcpStream, ToSocketAddrs};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, AtomicUsize, Ordering},
};
use std::time::{Duration, Instant};
use uuid::Uuid;

const MAGIC: &[u8; 8] = b"DLINE2R1";
const REGISTER: u8 = 1;
const ATTACH: u8 = 2;
const OK: u8 = 0;
const UNAVAILABLE: u8 = 1;
const MAX_ROOMS: usize = 200;
/// Of these, rooms registered from one address.
const MAX_ROOMS_PER_ADDRESS: usize = 40;
/// Connections a room keeps registered and waiting for guests.
const WORKERS: usize = 6;
const MAX_CONNECTIONS: usize = 128;
/// Of these, connections from one address, which a whole group behind one router shares.
const MAX_PER_ADDRESS: usize = 64;
const SLOT_LIFETIME: Duration = Duration::from_secs(24);
/// Expired connections of a room come back at least this far apart.
const RENEWAL_STEP: Duration = Duration::from_secs(2);
/// Connections the host keeps through the relay at most: waiting ones and live sessions.
const MAX_RELAYED: usize = 48;
/// A bridged connection that carries nothing for this long ends; live sessions send
/// heartbeats well within it.
#[cfg(not(test))]
const BRIDGE_TIMEOUT: Duration = Duration::from_secs(60);
#[cfg(test)]
const BRIDGE_TIMEOUT: Duration = Duration::from_secs(2);

struct Slot {
    socket: TcpStream,
    since: Instant,
}

struct Waiting {
    secret: [u8; 16],
    slots: VecDeque<Slot>,
    since: Instant,
    /// Who registered it, unless that is this computer.
    from: Option<IpAddr>,
}

/// Accepts outbound connections from both sides of a Dubline room. The listener
/// controls which interface and port are exposed. Run it on a reachable server.
pub fn serve(listener: TcpListener, closed: Arc<AtomicBool>) -> Result<()> {
    listener.set_nonblocking(true)?;
    let rooms = Arc::new(Mutex::new(BTreeMap::<[u8; 16], Waiting>::new()));
    let gate = Gate::new(MAX_CONNECTIONS, MAX_PER_ADDRESS);
    let mut prune_at = Instant::now();
    while !closed.load(Ordering::Acquire) {
        if prune_at.elapsed() >= Duration::from_secs(5) {
            let mut rooms = rooms.lock().unwrap();
            rooms.retain(|_, room| {
                room.slots
                    .retain(|slot| slot.since.elapsed() < SLOT_LIFETIME);
                !room.slots.is_empty() || room.since.elapsed() < Duration::from_secs(90)
            });
            prune_at = Instant::now();
        }
        match listener.accept() {
            Ok((socket, remote)) => {
                let Some(ticket) = gate.admit(&socket, remote.ip()) else { continue };
                let rooms = rooms.clone();
                std::thread::spawn(move || {
                    let _ = request(socket, &rooms, Some(&ticket));
                    drop(ticket);
                });
            }
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                gate.expire();
                std::thread::sleep(Duration::from_millis(20))
            }
            Err(error) => return Err(error.into()),
        }
    }
    Ok(())
}

fn request(mut socket: TcpStream, rooms: &Mutex<BTreeMap<[u8; 16], Waiting>>, ticket: Option<&Ticket>) -> Result<()> {
    let arrived = || {
        if let Some(ticket) = ticket {
            ticket.started();
        }
    };
    socket.set_nonblocking(false)?;
    socket.set_read_timeout(Some(Duration::from_secs(5)))?;
    socket.set_write_timeout(Some(Duration::from_secs(5)))?;
    socket.set_nodelay(true)?;
    let mut header = [0; 25];
    socket.read_exact(&mut header)?;
    ensure!(&header[..8] == MAGIC, "Unknown relay protocol");
    let id: [u8; 16] = header[9..].try_into()?;
    match header[8] {
        REGISTER => {
            let mut secret = [0; 16];
            socket.read_exact(&mut secret)?;
            arrived();
            let from = socket.peer_addr().map(|address| address.ip()).ok().filter(|address| !address.is_loopback());
            let mut rooms = rooms.lock().unwrap();
            let crowded = || from.is_some() && rooms.values().filter(|room| room.from == from).count() >= MAX_ROOMS_PER_ADDRESS;
            if !rooms.contains_key(&id) && (rooms.len() >= MAX_ROOMS || crowded()) {
                socket.write_all(&[UNAVAILABLE])?;
                return Ok(());
            }
            let room = rooms.entry(id).or_insert_with(|| Waiting {
                secret,
                slots: VecDeque::new(),
                since: Instant::now(),
                from,
            });
            room.slots
                .retain(|slot| slot.since.elapsed() < SLOT_LIFETIME);
            if room.secret != secret || room.slots.len() >= WORKERS {
                socket.write_all(&[UNAVAILABLE])?;
                return Ok(());
            }
            socket.write_all(&[OK])?;
            room.since = Instant::now();
            room.slots.push_back(Slot {
                socket,
                since: room.since,
            });
        }
        ATTACH => loop {
            arrived();
            let slot = rooms
                .lock()
                .unwrap()
                .get_mut(&id)
                .and_then(|room| room.slots.pop_front());
            let Some(mut slot) = slot else {
                socket.write_all(&[UNAVAILABLE])?;
                return Ok(());
            };
            if slot.since.elapsed() >= SLOT_LIFETIME || slot.socket.write_all(&[OK]).is_err() {
                continue;
            }
            socket.write_all(&[OK])?;
            bridge(socket, slot.socket)?;
            break;
        },
        _ => anyhow::bail!("Unknown relay request"),
    }
    Ok(())
}

fn socket(addrs: &[SocketAddr]) -> Result<TcpStream> {
    let socket = addrs
        .iter()
        .find_map(|addr| TcpStream::connect_timeout(addr, Duration::from_secs(2)).ok())
        .context("Could not reach the relay")?;
    socket.set_read_timeout(Some(Duration::from_secs(5)))?;
    socket.set_write_timeout(Some(Duration::from_secs(5)))?;
    socket.set_nodelay(true)?;
    Ok(socket)
}

fn handshake(socket: &mut TcpStream, command: u8, id: Uuid, secret: Option<Uuid>) -> Result<()> {
    let mut header = Vec::with_capacity(41);
    header.extend_from_slice(MAGIC);
    header.push(command);
    header.extend_from_slice(id.as_bytes());
    if let Some(secret) = secret {
        header.extend_from_slice(secret.as_bytes());
    }
    socket.write_all(&header)?;
    accepted(socket)
}

fn accepted(socket: &mut TcpStream) -> Result<()> {
    let mut status = [UNAVAILABLE];
    socket.read_exact(&mut status)?;
    if status != [OK] {
        return Err(unavailable().into());
    }
    Ok(())
}

/// As an interrupted connection, so that downloads try again.
fn unavailable() -> io::Error {
    io::Error::new(io::ErrorKind::NotConnected, "No room connection is available at the relay")
}

/// Carries bytes both ways until both sides finished or nothing moved for [`BRIDGE_TIMEOUT`].
/// One direction may stay quiet for much longer: an upload is answered only at its end.
fn bridge(left: TcpStream, right: TcpStream) -> Result<()> {
    for stream in [&left, &right] {
        stream.set_read_timeout(Some(BRIDGE_TIMEOUT))?;
        stream.set_write_timeout(Some(BRIDGE_TIMEOUT))?;
    }
    let moved = Arc::new(Mutex::new(Instant::now()));
    let (from_right, to_left, other) = (right.try_clone()?, left.try_clone()?, moved.clone());
    let back = std::thread::spawn(move || carry(from_right, to_left, &other));
    carry(left, right, &moved);
    let _ = back.join();
    Ok(())
}

/// Carries one direction of a bridge to its end, noting when bytes moved.
fn carry(mut from: TcpStream, mut to: TcpStream, moved: &Mutex<Instant>) {
    let mut buffer = vec![0; 64 * 1024];
    loop {
        // Only looks at the data: a wait that runs out of time can never lose any.
        match from.peek(&mut [0]) {
            Ok(_) => {}
            Err(error) if matches!(error.kind(), io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock) && moved.lock().unwrap().elapsed() < BRIDGE_TIMEOUT => continue,
            Err(_) => break,
        }
        match from.read(&mut buffer) {
            Ok(count) if count > 0 && to.write_all(&buffer[..count]).is_ok() => *moved.lock().unwrap() = Instant::now(),
            _ => break,
        }
    }
    let _ = to.shutdown(Shutdown::Write);
}

/// Connects a guest to a waiting connection of the room. None may wait for a moment, while
/// the host replaces used or expired ones, so a refusal is final only after a few attempts.
pub(crate) fn connect(addrs: &[SocketAddr], room: Uuid) -> Result<TcpStream> {
    let mut attempts = 1;
    loop {
        let mut stream = socket(addrs)?;
        match handshake(&mut stream, ATTACH, room, None) {
            Err(error) if attempts < 4 && error.downcast_ref::<io::Error>().is_some_and(|error| error.kind() == io::ErrorKind::NotConnected) => {
                attempts += 1;
                std::thread::sleep(Duration::from_millis(400));
            }
            result => return result.map(|()| stream),
        }
    }
}

pub struct Published {
    address: String,
    id: Uuid,
    slots: Arc<Slots>,
}

/// The host's connections to the relay. Guests' live sessions hold a connection for as long
/// as they last, so each one that pairs is replaced by a new waiting one.
struct Slots {
    address: String,
    port: u16,
    id: Uuid,
    secret: Uuid,
    closed: AtomicBool,
    /// Registered at the relay and waiting for a guest.
    ready: AtomicUsize,
    /// Registering or registered: not yet carrying a guest.
    waiting: AtomicUsize,
    total: AtomicUsize,
    /// When the next expired connection may register again.
    renewal: Mutex<Instant>,
}

/// How a waiting connection ended.
enum Waited {
    Carried,
    Expired,
}

impl Slots {
    fn spawn(self: &Arc<Self>) {
        self.total.fetch_add(1, Ordering::AcqRel);
        self.waiting.fetch_add(1, Ordering::AcqRel);
        let slots = self.clone();
        std::thread::spawn(move || slots.work());
    }

    fn work(self: &Arc<Self>) {
        while !self.closed.load(Ordering::Acquire) {
            match self.serve() {
                // After a guest left, keep waiting only while too few others do.
                Ok(Waited::Carried) => {
                    let rejoined = self.waiting.fetch_update(Ordering::AcqRel, Ordering::Acquire, |waiting| (waiting < WORKERS).then_some(waiting + 1));
                    if rejoined.is_err() {
                        break;
                    }
                }
                Ok(Waited::Expired) => std::thread::sleep(self.turn()),
                Err(_) => std::thread::sleep(Duration::from_millis(750)),
            }
        }
        self.total.fetch_sub(1, Ordering::AcqRel);
    }

    /// How long an expired connection waits before it registers again. Connections registered
    /// together expire together: their replacements take turns, so that from then on they
    /// expire one by one and the others stay reachable.
    fn turn(&self) -> Duration {
        let now = Instant::now();
        let mut renewal = self.renewal.lock().unwrap();
        let at = (*renewal).max(now);
        *renewal = at + RENEWAL_STEP;
        at - now
    }

    /// Waits for one guest and carries its connection. After an error (the relay is
    /// unreachable or full) the slot still waits.
    fn serve(self: &Arc<Self>) -> Result<Waited> {
        let addrs = self.address.to_socket_addrs()?.collect::<Vec<_>>();
        let mut stream = socket(&addrs)?;
        handshake(&mut stream, REGISTER, self.id, Some(self.secret))?;
        let registered = Instant::now();
        // Slightly longer than the relay counts, which hands it out until the last moment.
        stream.set_read_timeout(Some(SLOT_LIFETIME + Duration::from_millis(100)))?;
        self.ready.fetch_add(1, Ordering::AcqRel);
        let paired = accepted(&mut stream);
        self.ready.fetch_sub(1, Ordering::AcqRel);
        if paired.is_err() && registered.elapsed() + Duration::from_secs(1) >= SLOT_LIFETIME {
            return Ok(Waited::Expired);
        }
        paired?;
        self.waiting.fetch_sub(1, Ordering::AcqRel);
        if self.closed.load(Ordering::Acquire) {
            return Ok(Waited::Carried);
        }
        // A new slot takes this one's place while it carries the guest.
        if self.total.load(Ordering::Acquire) < MAX_RELAYED {
            self.spawn();
        }
        if let Ok(local) = TcpStream::connect(("127.0.0.1", self.port)) {
            let _ = bridge(stream, local);
        }
        Ok(Waited::Carried)
    }
}

impl Published {
    pub fn start(address: String, port: u16) -> Result<Self> {
        ensure!(
            !address.is_empty() && !address.contains(['/', '#', '\\']) && address.len() <= 253,
            "Use a relay host and port"
        );
        let id = Uuid::new_v4();
        let slots = Arc::new(Slots {
            address: address.clone(),
            port,
            id,
            secret: Uuid::new_v4(),
            closed: AtomicBool::new(false),
            ready: AtomicUsize::new(0),
            waiting: AtomicUsize::new(0),
            total: AtomicUsize::new(0),
            renewal: Mutex::new(Instant::now()),
        });
        for _ in 0..WORKERS {
            slots.spawn();
        }
        Ok(Self { address, id, slots })
    }

    pub fn ready(&self) -> bool {
        self.slots.ready.load(Ordering::Acquire) > 0
    }

    pub fn invitation(&self, public_key: &str) -> String {
        format!("relay://{}/{}#{public_key}", self.address, self.id)
    }
}

impl Drop for Published {
    fn drop(&mut self) {
        self.slots.closed.store(true, Ordering::Release);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        archive::Store,
        model::Scene,
        room::{Guest, Host},
    };

    #[test]
    fn joins_a_native_room_through_the_relay() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let host = Host::start(
            0,
            "Alice".into(),
            Scene::new("Remote scene".into()),
            Store::new(directory.path().into())?,
        )?;
        let listener = TcpListener::bind("127.0.0.1:0")?;
        let address = listener.local_addr()?.to_string();
        let closed = Arc::new(AtomicBool::new(false));
        let shutdown = closed.clone();
        let server = std::thread::spawn(move || serve(listener, shutdown));
        let published = Published::start(address, host.port)?;
        let deadline = Instant::now() + Duration::from_secs(3);
        while !published.ready() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        let result = (|| {
            ensure!(published.ready(), "Host did not register");
            let guest = Guest::join(&published.invitation(&host.public_key), &host.code, "Bob")?;
            let snapshot = guest.poll(0)?.context("Missing remote scene")?;
            assert_eq!(snapshot.scene.title, "Remote scene");
            assert_eq!(snapshot.participants, ["Alice", "Bob"]);
            Ok(())
        })();
        drop(published);
        closed.store(true, Ordering::Release);
        server.join().expect("Relay server panicked")?;
        result
    }
}

#[cfg(test)]
mod protocol_tests {
    use super::*;

    /// Runs a relay until the returned flag is set.
    fn relay() -> Result<(SocketAddr, Arc<AtomicBool>, std::thread::JoinHandle<Result<()>>)> {
        let listener = TcpListener::bind("127.0.0.1:0")?;
        let address = listener.local_addr()?;
        let closed = Arc::new(AtomicBool::new(false));
        let shutdown = closed.clone();
        Ok((address, closed, std::thread::spawn(move || serve(listener, shutdown))))
    }

    #[test]
    fn rooms_cannot_be_taken_over_and_strangers_get_nothing() -> Result<()> {
        let (address, closed, server) = relay()?;
        let result = (|| -> Result<()> {
            let (room, secret) = (Uuid::new_v4(), Uuid::new_v4());
            let register = |secret: Uuid| -> Result<TcpStream> {
                let mut stream = socket(&[address])?;
                handshake(&mut stream, REGISTER, room, Some(secret))?;
                Ok(stream)
            };
            let mut waiting = register(secret)?;
            // Someone else registering the same room with another secret is refused.
            assert!(register(Uuid::new_v4()).is_err());
            // Garbage and unknown commands are dropped without harming the relay.
            for header in [b"GET / HTTP/1.1\r\nHost: relay\r\n\r\n".to_vec(), [MAGIC.as_slice(), &[9u8], Uuid::new_v4().as_bytes()].concat()] {
                let mut stream = socket(&[address])?;
                stream.write_all(&header)?;
                let mut answer = Vec::new();
                let _ = stream.read_to_end(&mut answer);
                assert!(answer.is_empty(), "{answer:?}");
            }
            // Guests of a room nobody registered get nothing.
            assert!(connect(&[address], Uuid::new_v4()).is_err());
            // A guest of the room reaches the waiting host connection, both ways.
            let mut guest = connect(&[address], room)?;
            let mut paired = [UNAVAILABLE];
            waiting.read_exact(&mut paired)?;
            assert_eq!(paired, [OK]);
            guest.write_all(b"hello host")?;
            let mut heard = [0u8; 10];
            waiting.read_exact(&mut heard)?;
            assert_eq!(&heard, b"hello host");
            waiting.write_all(b"hi")?;
            guest.read_exact(&mut heard[..2])?;
            assert_eq!(&heard[..2], b"hi");
            // The slot was used: the next guest waits for the host to register again.
            assert!(connect(&[address], room).is_err());
            // A room keeps at most its usual number of waiting connections.
            let mut slots = Vec::new();
            for _ in 0..WORKERS {
                slots.push(register(secret)?);
            }
            assert!(register(secret).is_err());
            Ok(())
        })();
        closed.store(true, Ordering::Release);
        server.join().expect("Relay server panicked")?;
        result
    }

    /// Two ends of a loopback connection.
    fn pair() -> Result<(TcpStream, TcpStream)> {
        let listener = TcpListener::bind("127.0.0.1:0")?;
        let near = TcpStream::connect(listener.local_addr()?)?;
        near.set_read_timeout(Some(Duration::from_secs(5)))?;
        Ok((near, listener.accept()?.0))
    }

    #[test]
    fn each_side_of_a_bridge_can_finish_sending_first() -> Result<()> {
        for guest_first in [true, false] {
            let ((guest, left), (host, right)) = (pair()?, pair()?);
            let carried = std::thread::spawn(move || bridge(left, right));
            let (mut first, mut second) = if guest_first { (guest, host) } else { (host, guest) };
            first.write_all(b"question")?;
            first.shutdown(Shutdown::Write)?;
            let mut heard = String::new();
            second.set_read_timeout(Some(Duration::from_secs(5)))?;
            second.read_to_string(&mut heard)?;
            assert_eq!(heard, "question");
            // The other direction is still open for the answer.
            second.write_all(b"answer")?;
            drop(second);
            let mut heard = String::new();
            first.read_to_string(&mut heard)?;
            assert_eq!(heard, "answer");
            carried.join().expect("bridge")?;
        }
        Ok(())
    }

    #[test]
    fn a_reply_after_a_long_one_way_transfer_still_arrives() -> Result<()> {
        let ((mut guest, left), (mut host, right)) = (pair()?, pair()?);
        std::thread::spawn(move || bridge(left, right));
        let started = Instant::now();
        let mut chunk = [0u8; 1024];
        while started.elapsed() < BRIDGE_TIMEOUT + Duration::from_secs(1) {
            guest.write_all(&chunk)?;
            host.read_exact(&mut chunk)?;
            std::thread::sleep(Duration::from_millis(50));
        }
        host.write_all(b"stored")?;
        let mut answer = Vec::new();
        let _ = guest.take(6).read_to_end(&mut answer);
        assert_eq!(answer, b"stored", "The connection was busy the whole time");
        Ok(())
    }

    fn waiting_room(id: Uuid, slots: impl IntoIterator<Item = Slot>) -> Mutex<BTreeMap<[u8; 16], Waiting>> {
        let room = Waiting { secret: [7; 16], slots: slots.into_iter().collect(), since: Instant::now(), from: None };
        Mutex::new(BTreeMap::from([(*id.as_bytes(), room)]))
    }

    #[test]
    fn guests_never_get_an_expired_host_connection() -> Result<()> {
        let id = Uuid::new_v4();
        let expired = Instant::now().checked_sub(SLOT_LIFETIME).context("The computer just started")?;
        let attach = |rooms: &Mutex<BTreeMap<[u8; 16], Waiting>>| -> Result<(TcpStream, u8)> {
            let (mut guest, accepted) = pair()?;
            guest.write_all(&[MAGIC.as_slice(), &[ATTACH], id.as_bytes()].concat())?;
            std::thread::scope(|scope| {
                let serving = scope.spawn(|| request(accepted, rooms, None));
                let mut status = [9];
                guest.read_exact(&mut status)?;
                // The bridge of a paired guest ends with it.
                guest.shutdown(Shutdown::Both)?;
                serving.join().expect("request")?;
                Ok((guest, status[0]))
            })
        };
        let (_old, old) = pair()?;
        let rooms = waiting_room(id, [Slot { socket: old, since: expired }]);
        assert_eq!(attach(&rooms)?.1, UNAVAILABLE);
        // An expired connection in front of a fresh one is passed over.
        let ((mut stale, old), (mut host, fresh)) = (pair()?, pair()?);
        let rooms = waiting_room(id, [Slot { socket: old, since: expired }, Slot { socket: fresh, since: Instant::now() }]);
        assert_eq!(attach(&rooms)?.1, OK);
        let mut status = [9];
        host.read_exact(&mut status)?;
        assert_eq!(status, [OK]);
        assert_eq!(stale.read(&mut status)?, 0, "The expired one was closed without a guest");
        Ok(())
    }

    #[test]
    fn expired_connections_make_room_for_new_ones_and_half_requests_leave_nothing() -> Result<()> {
        let id = Uuid::new_v4();
        let expired = Instant::now().checked_sub(SLOT_LIFETIME).context("The computer just started")?;
        let mut others = Vec::new();
        let mut slots = Vec::new();
        for _ in 0..WORKERS {
            let (other, socket) = pair()?;
            others.push(other);
            slots.push(Slot { socket, since: expired });
        }
        let rooms = waiting_room(id, slots);
        let (mut host, accepted) = pair()?;
        host.write_all(&[MAGIC.as_slice(), &[REGISTER], id.as_bytes(), &[7; 16]].concat())?;
        request(accepted, &rooms, None)?;
        let mut status = [9];
        host.read_exact(&mut status)?;
        assert_eq!(status, [OK], "Six expired connections do not fill the room");
        assert_eq!(rooms.lock().unwrap()[id.as_bytes()].slots.len(), 1);
        // A registration cut off in its header or before its secret registers nothing.
        let whole = [MAGIC.as_slice(), &[REGISTER], Uuid::new_v4().as_bytes(), &[1; 16]].concat();
        for length in [0, 8, 24, 25, 40] {
            let (mut client, accepted) = pair()?;
            client.write_all(&whole[..length])?;
            client.shutdown(Shutdown::Write)?;
            assert!(request(accepted, &rooms, None).is_err(), "{length} bytes");
        }
        assert_eq!(rooms.lock().unwrap().len(), 1);
        Ok(())
    }

    #[test]
    fn a_full_relay_refuses_new_rooms_and_keeps_serving_known_ones() -> Result<()> {
        let (address, closed, server) = relay()?;
        let result = (|| -> Result<()> {
            let rooms: Vec<(Uuid, Uuid)> = (0..MAX_ROOMS).map(|_| (Uuid::new_v4(), Uuid::new_v4())).collect();
            let mut waiting = Vec::new();
            // Side by side, but within the limit of connections at a time.
            for group in rooms.chunks(40) {
                let mut sockets = Vec::new();
                for (id, secret) in group {
                    let mut stream = socket(&[address])?;
                    stream.write_all(&[MAGIC.as_slice(), &[REGISTER], id.as_bytes(), secret.as_bytes()].concat())?;
                    sockets.push(stream);
                }
                for mut stream in sockets {
                    accepted(&mut stream)?;
                    waiting.push(stream);
                }
            }
            let mut late = socket(&[address])?;
            assert!(handshake(&mut late, REGISTER, Uuid::new_v4(), Some(Uuid::new_v4())).is_err(), "One room too many");
            // Rooms that are in keep registering connections, and their guests get through.
            let (id, secret) = rooms[MAX_ROOMS - 1];
            let mut second = socket(&[address])?;
            handshake(&mut second, REGISTER, id, Some(secret))?;
            let mut guest = connect(&[address], id)?;
            let host = waiting.last_mut().context("registered")?;
            accepted(host)?;
            guest.write_all(b"hi")?;
            let mut heard = [0; 2];
            host.read_exact(&mut heard)?;
            assert_eq!(&heard, b"hi");
            Ok(())
        })();
        closed.store(true, Ordering::Release);
        server.join().expect("Relay server panicked")?;
        result
    }

    #[test]
    fn strangers_who_never_finish_a_request_do_not_keep_rooms_off_the_relay() -> Result<()> {
        let (address, closed, server) = relay()?;
        let result = (|| -> Result<()> {
            let mut idle = (0..MAX_CONNECTIONS).map(|_| socket(&[address])).collect::<Result<Vec<_>>>()?;
            for stream in &mut idle {
                stream.write_all(MAGIC)?;
            }
            std::thread::sleep(Duration::from_millis(300));
            let started = Instant::now();
            let mut dripped = started;
            let mut attempts = 0;
            loop {
                let id = Uuid::new_v4();
                attempts += 1;
                let joined = (|| -> Result<()> {
                    let mut host = socket(&[address])?;
                    handshake(&mut host, REGISTER, id, Some(Uuid::new_v4()))?;
                    connect(&[address], id)?;
                    Ok(())
                })();
                if joined.is_ok() {
                    return Ok(());
                }
                ensure!(started.elapsed() < Duration::from_secs(7), "No room could register in {attempts} attempts");
                // One byte now and then keeps an unfinished request alive.
                if dripped.elapsed() >= Duration::from_secs(1) {
                    dripped = Instant::now();
                    for stream in &mut idle {
                        let _ = stream.write_all(&[REGISTER]);
                    }
                }
                std::thread::sleep(Duration::from_millis(100));
            }
        })();
        closed.store(true, Ordering::Release);
        server.join().expect("Relay server panicked")?;
        result
    }

    #[test]
    fn a_quiet_room_stays_reachable_while_its_relay_connections_are_renewed() -> Result<()> {
        let (address, closed, server) = relay()?;
        let room = TcpListener::bind("127.0.0.1:0")?;
        let published = Published::start(address.to_string(), room.local_addr()?.port())?;
        let result = (|| -> Result<()> {
            let deadline = Instant::now() + Duration::from_secs(5);
            while published.slots.ready.load(Ordering::Acquire) < WORKERS {
                ensure!(Instant::now() < deadline, "The room did not register");
                std::thread::sleep(Duration::from_millis(5));
            }
            std::thread::sleep(SLOT_LIFETIME + Duration::from_millis(300));
            let during = connect(&[address], published.id).map(drop);
            // It comes back by itself, so the gap is all that was wrong.
            let deadline = Instant::now() + Duration::from_secs(10);
            while connect(&[address], published.id).is_err() {
                ensure!(Instant::now() < deadline, "The room never came back");
                std::thread::sleep(Duration::from_millis(50));
            }
            during.context("A guest found no connection of the room")
        })();
        drop(published);
        closed.store(true, Ordering::Release);
        server.join().expect("Relay server panicked")?;
        result
    }

    #[test]
    fn expired_connections_come_back_one_by_one() -> Result<()> {
        let published = Published::start("127.0.0.1:9".into(), 1)?;
        let turns: Vec<Duration> = (0..WORKERS).map(|_| published.slots.turn()).collect();
        assert!(turns[0] < Duration::from_millis(100), "The first one at once");
        for pair in turns.windows(2) {
            let apart = pair[1] - pair[0];
            assert!(apart > RENEWAL_STEP - Duration::from_millis(100) && apart <= RENEWAL_STEP, "{turns:?}");
        }
        assert!(turns[WORKERS - 1] < SLOT_LIFETIME, "All are back before the first expires again");
        Ok(())
    }

    #[test]
    fn a_published_room_returns_by_itself_after_the_relay_restarts() -> Result<()> {
        // An address of its own: other tests do not get the port while the relay is down.
        let listener = TcpListener::bind("127.0.0.77:0")?;
        let address = listener.local_addr()?;
        let closed = Arc::new(AtomicBool::new(false));
        let shutdown = closed.clone();
        let server = std::thread::spawn(move || serve(listener, shutdown));
        let room = TcpListener::bind("127.0.0.1:0")?;
        let published = Published::start(address.to_string(), room.local_addr()?.port())?;
        let reachable = || -> Result<()> {
            let deadline = Instant::now() + Duration::from_secs(10);
            while connect(&[address], published.id).is_err() {
                ensure!(Instant::now() < deadline, "The room is not reachable");
                std::thread::sleep(Duration::from_millis(50));
            }
            Ok(())
        };
        reachable()?;
        closed.store(true, Ordering::Release);
        server.join().expect("Relay server panicked")?;
        let deadline = Instant::now() + Duration::from_secs(5);
        while published.ready() {
            ensure!(Instant::now() < deadline, "The host did not notice that the relay is gone");
            std::thread::sleep(Duration::from_millis(10));
        }
        let listener = loop {
            match TcpListener::bind(address) {
                Ok(listener) => break listener,
                Err(error) => ensure!(Instant::now() < deadline, "The port is still taken: {error}"),
            }
            std::thread::sleep(Duration::from_millis(50));
        };
        let closed = Arc::new(AtomicBool::new(false));
        let shutdown = closed.clone();
        let server = std::thread::spawn(move || serve(listener, shutdown));
        // The invitation stays the same, so guests who have it find the room again.
        let result = reachable();
        closed.store(true, Ordering::Release);
        server.join().expect("Relay server panicked")?;
        result
    }

    #[test]
    fn a_relay_address_is_a_host_and_port() {
        for address in ["", "relay.example/room", "relay#1", "C:\\relay", &"r".repeat(254)] {
            assert!(Published::start(address.into(), 1).is_err(), "{address:?}");
        }
        let published = Published::start("127.0.0.1:9".into(), 1).expect("A host and port");
        let invitation = published.invitation(&"ab".repeat(32));
        assert!(invitation.starts_with("relay://127.0.0.1:9/") && invitation.ends_with(&format!("#{}", "ab".repeat(32))));
    }
}

#[cfg(test)]
mod session_tests {
    use super::*;
    use crate::{
        archive::Store,
        model::Scene,
        room::{Edit, Guest, Host, Link, LinkEvent, Timing},
    };
    use std::sync::mpsc;

    /// Ten guests keep live sessions through one relay, more than the six waiting slots,
    /// and stay connected through a quiet spell longer than the relay's idle timeout.
    #[test]
    fn ten_live_sessions_share_one_relay_and_outlast_its_idle_timeout() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let host = Host::start(0, "Alice".into(), Scene::new("Remote scene".into()), Store::new(directory.path().into())?)?;
        let listener = TcpListener::bind("127.0.0.1:0")?;
        let address = listener.local_addr()?.to_string();
        let closed = Arc::new(AtomicBool::new(false));
        let shutdown = closed.clone();
        let server = std::thread::spawn(move || serve(listener, shutdown));
        let published = Published::start(address, host.port)?;
        let result = (|| -> Result<()> {
            let deadline = Instant::now() + Duration::from_secs(5);
            while !published.ready() && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(20));
            }
            let timing = Timing { heartbeat: Duration::from_millis(400), silence: Duration::from_secs(3) };
            let mut links = Vec::new();
            for index in 0..10 {
                let invite = published.invitation(&host.public_key);
                // A slot may be on its way back from a guest that just paired: retry briefly.
                let guest = (0..20)
                    .find_map(|_| Guest::join(&invite, &host.code, &format!("Guest{index}")).ok().or_else(|| {
                        std::thread::sleep(Duration::from_millis(100));
                        None
                    }))
                    .context("Joining through the relay")?;
                let (sender, events) = mpsc::channel();
                let sender = Mutex::new(sender);
                let link = Link::start(&guest, timing, move |event| {
                    let _ = sender.lock().unwrap().send(event);
                });
                wait_for(&events, |event| matches!(event, LinkEvent::Snapshot(_)))?;
                links.push((guest, link, events));
            }
            // Quiet for longer than the relay lets a silent connection live.
            std::thread::sleep(BRIDGE_TIMEOUT + Duration::from_secs(2));
            host.apply(Edit::Chat("still there?".into()))?;
            for (_, _, events) in &links {
                wait_for(events, |event| {
                    matches!(event, LinkEvent::Snapshot(snapshot) if snapshot.chat.iter().any(|message| message.text == "still there?"))
                })?;
            }
            for (_, _, events) in &links {
                assert!(!events.try_iter().any(|event| matches!(event, LinkEvent::Lost(_))), "No session dropped");
            }
            Ok(())
        })();
        drop(published);
        closed.store(true, Ordering::Release);
        server.join().expect("Relay server panicked")?;
        result
    }

    fn wait_for(events: &mpsc::Receiver<LinkEvent>, wanted: impl Fn(&LinkEvent) -> bool) -> Result<()> {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let left = deadline.checked_duration_since(Instant::now()).context("timed out")?;
            if wanted(&events.recv_timeout(left)?) {
                return Ok(());
            }
        }
    }
}
