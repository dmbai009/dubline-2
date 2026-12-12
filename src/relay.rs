//! Optional TCP rendezvous for rooms on different networks. Room traffic stays
//! encrypted between desktop clients and the host independently of the relay.
use anyhow::{Context, Result, ensure};
use std::collections::{BTreeMap, VecDeque};
use std::io::{self, Read, Write};
use std::net::{Shutdown, SocketAddr, TcpListener, TcpStream, ToSocketAddrs};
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
/// Connections a room keeps registered and waiting for guests.
const WORKERS: usize = 6;
const MAX_CONNECTIONS: usize = 128;
const SLOT_LIFETIME: Duration = Duration::from_secs(24);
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
}

/// Accepts outbound connections from both sides of a Dubline room. The listener
/// controls which interface and port are exposed. Run it on a reachable server.
pub fn serve(listener: TcpListener, closed: Arc<AtomicBool>) -> Result<()> {
    listener.set_nonblocking(true)?;
    let rooms = Arc::new(Mutex::new(BTreeMap::<[u8; 16], Waiting>::new()));
    let connections = Arc::new(AtomicUsize::new(0));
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
            Ok((socket, _)) if connections.load(Ordering::Relaxed) < MAX_CONNECTIONS => {
                connections.fetch_add(1, Ordering::Relaxed);
                let (rooms, connections) = (rooms.clone(), connections.clone());
                std::thread::spawn(move || {
                    let _ = request(socket, &rooms);
                    connections.fetch_sub(1, Ordering::Relaxed);
                });
            }
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                std::thread::sleep(Duration::from_millis(20))
            }
            Err(error) => return Err(error.into()),
        }
    }
    Ok(())
}

fn request(mut socket: TcpStream, rooms: &Mutex<BTreeMap<[u8; 16], Waiting>>) -> Result<()> {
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
            let mut rooms = rooms.lock().unwrap();
            if !rooms.contains_key(&id) && rooms.len() >= MAX_ROOMS {
                socket.write_all(&[UNAVAILABLE])?;
                return Ok(());
            }
            let room = rooms.entry(id).or_insert_with(|| Waiting {
                secret,
                slots: VecDeque::new(),
                since: Instant::now(),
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
    ensure!(
        status == [OK],
        "No room connection is available at the relay"
    );
    Ok(())
}

fn bridge(mut left: TcpStream, mut right: TcpStream) -> Result<()> {
    for stream in [&left, &right] {
        stream.set_read_timeout(Some(BRIDGE_TIMEOUT))?;
        stream.set_write_timeout(Some(BRIDGE_TIMEOUT))?;
    }
    let mut from_right = right.try_clone()?;
    let mut to_left = left.try_clone()?;
    let back = std::thread::spawn(move || {
        let _ = io::copy(&mut from_right, &mut to_left);
        let _ = to_left.shutdown(Shutdown::Write);
    });
    let _ = io::copy(&mut left, &mut right);
    let _ = right.shutdown(Shutdown::Write);
    let _ = back.join();
    Ok(())
}

pub(crate) fn connect(addrs: &[SocketAddr], room: Uuid) -> Result<TcpStream> {
    let mut stream = socket(addrs)?;
    handshake(&mut stream, ATTACH, room, None)?;
    Ok(stream)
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
                Ok(()) => {
                    let rejoined = self.waiting.fetch_update(Ordering::AcqRel, Ordering::Acquire, |waiting| (waiting < WORKERS).then_some(waiting + 1));
                    if rejoined.is_err() {
                        break;
                    }
                }
                Err(_) => std::thread::sleep(Duration::from_millis(750)),
            }
        }
        self.total.fetch_sub(1, Ordering::AcqRel);
    }

    /// Waits for one guest and carries its connection. An error means the slot is still
    /// waiting (it expired or the relay is unreachable); `Ok` means it carried a guest.
    fn serve(self: &Arc<Self>) -> Result<()> {
        let addrs = self.address.to_socket_addrs()?.collect::<Vec<_>>();
        let mut stream = socket(&addrs)?;
        handshake(&mut stream, REGISTER, self.id, Some(self.secret))?;
        stream.set_read_timeout(Some(SLOT_LIFETIME + Duration::from_secs(1)))?;
        self.ready.fetch_add(1, Ordering::AcqRel);
        let paired = accepted(&mut stream);
        self.ready.fetch_sub(1, Ordering::AcqRel);
        paired?;
        self.waiting.fetch_sub(1, Ordering::AcqRel);
        if self.closed.load(Ordering::Acquire) {
            return Ok(());
        }
        // A new slot takes this one's place while it carries the guest.
        if self.total.load(Ordering::Acquire) < MAX_RELAYED {
            self.spawn();
        }
        if let Ok(local) = TcpStream::connect(("127.0.0.1", self.port)) {
            let _ = bridge(stream, local);
        }
        Ok(())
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
