//! Peering that recovers by itself: a beacon whose sends fail or whose LAN changed under it, a box
//! that restarted on another port, held lines that go as soon as the link is back, and the status
//! read an operator looks at.
//!
//! Two coordinators in one process, on loopback, sharing an in-memory LAN: each beacon socket
//! delivers into the other's queue, and the test can make a socket answer `EHOSTUNREACH`, send into
//! nothing, or refuse to open - the failures a real Wi-Fi blip, a sleep and a restart leave behind.

use std::collections::{BTreeMap, VecDeque};
use std::io;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use letibot_room::client::Client;
use letibot_room::peer::announce::Beacon;
use letibot_room::peer::beacon::{BeaconSocket, Cadence, Sockets};
use letibot_room::peer::{Cookie, Peer, PeerConfig, PeerEvent, RepoIdentity, SeatProfile, Tick};
use letibot_room::server::Server;
use letibot_room::{Event, Message, Request, Response, Room, Seat, Speaker, room_name};

mod support;

use support::{wait_until, wait_until_by};

const COOKIE: &str = "a word only this LAN knows";
const WHY: &str = "No route to host (os error 65)";

/// The in-process LAN two boxes share. A socket's `announce` queues the beacon where every other
/// box's `hear` finds it; a box can be silenced (an old process whose link is still up) by taking
/// its generation out of `current`.
struct Lan {
    queues: Mutex<BTreeMap<String, VecDeque<(Beacon, SocketAddr)>>>,
    current: Mutex<BTreeMap<String, u64>>,
    next: AtomicU64,
}

impl Lan {
    fn new() -> Arc<Lan> {
        Arc::new(Lan {
            queues: Mutex::new(BTreeMap::new()),
            current: Mutex::new(BTreeMap::new()),
            next: AtomicU64::new(0),
        })
    }

    fn boot(&self, host: &str) -> u64 {
        let generation = self.next.fetch_add(1, Ordering::SeqCst) + 1;
        self.current
            .lock()
            .expect("the current lock")
            .insert(host.to_string(), generation);
        self.queues
            .lock()
            .expect("the queues lock")
            .entry(host.to_string())
            .or_default();
        generation
    }

    fn live(&self, host: &str, generation: u64) -> bool {
        self.current.lock().expect("the current lock").get(host) == Some(&generation)
    }

    /// The box's beacons stop being delivered, as an old process's would once the new one owns the
    /// name. Its TCP link is left open on purpose.
    fn silence(&self, host: &str) {
        self.current.lock().expect("the current lock").remove(host);
    }

    fn push(&self, beacon: Beacon) {
        let from = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);
        let mut queues = self.queues.lock().expect("the queues lock");
        for (host, queue) in queues.iter_mut() {
            if host != &beacon.host {
                queue.push_back((beacon.clone(), from));
            }
        }
    }

    fn pop(&self, host: &str) -> Option<(Beacon, SocketAddr)> {
        let mut queues = self.queues.lock().expect("the queues lock");
        queues.get_mut(host)?.pop_front()
    }
}

/// What a test can do to one box's beacon socket.
#[derive(Clone)]
struct Wire {
    /// Sends left to fail with `EHOSTUNREACH`; negative means every send fails until set to 0.
    fail_sends: Arc<AtomicI64>,
    /// Opens left to fail before the socket is made.
    fail_opens: Arc<AtomicI64>,
    /// The socket is bound to a LAN that went away: sends answer ok and deliver nothing.
    stale: Arc<AtomicBool>,
    signature: Arc<Mutex<String>>,
    sends: Arc<AtomicU64>,
    reopens: Arc<AtomicU64>,
}

impl Wire {
    fn new(signature: &str) -> Wire {
        Wire {
            fail_sends: Arc::new(AtomicI64::new(0)),
            fail_opens: Arc::new(AtomicI64::new(0)),
            stale: Arc::new(AtomicBool::new(false)),
            signature: Arc::new(Mutex::new(signature.to_string())),
            sends: Arc::new(AtomicU64::new(0)),
            reopens: Arc::new(AtomicU64::new(0)),
        }
    }

    /// A wire whose every send fails until `repair`.
    fn failing(signature: &str) -> Wire {
        let w = Wire::new(signature);
        w.fail_sends(-1);
        w
    }

    fn fail_sends(&self, n: i64) {
        self.fail_sends.store(n, Ordering::SeqCst);
    }

    fn fail_opens(&self, n: i64) {
        self.fail_opens.store(n, Ordering::SeqCst);
    }

    fn stale(&self) {
        self.stale.store(true, Ordering::SeqCst);
    }

    fn repair(&self) {
        self.fail_sends.store(0, Ordering::SeqCst);
    }

    fn change(&self, signature: &str) {
        *self.signature.lock().expect("the signature lock") = signature.to_string();
    }

    fn sends(&self) -> u64 {
        self.sends.load(Ordering::SeqCst)
    }

    fn reopens(&self) -> u64 {
        self.reopens.load(Ordering::SeqCst)
    }
}

struct LanSocket {
    lan: Arc<Lan>,
    host: String,
    generation: u64,
    wire: Wire,
}

impl BeaconSocket for LanSocket {
    fn announce(&self, beacon: &Beacon) -> io::Result<usize> {
        self.wire.sends.fetch_add(1, Ordering::SeqCst);
        let left = self.wire.fail_sends.load(Ordering::SeqCst);
        if left != 0 {
            if left > 0 {
                self.wire.fail_sends.fetch_sub(1, Ordering::SeqCst);
            }
            return Err(io::Error::new(io::ErrorKind::HostUnreachable, WHY));
        }
        if self.wire.stale.load(Ordering::SeqCst) || !self.lan.live(&self.host, self.generation) {
            // Sent into a LAN that is gone: the kernel says ok and nobody hears it.
            return Ok(1);
        }
        self.lan.push(beacon.clone());
        Ok(1)
    }

    fn hear(&self) -> io::Result<Option<(Beacon, SocketAddr)>> {
        if self.wire.stale.load(Ordering::SeqCst) || !self.lan.live(&self.host, self.generation) {
            std::thread::sleep(Duration::from_millis(1));
            return Ok(None);
        }
        if let Some((beacon, from)) = self.lan.pop(&self.host) {
            return Ok(Some((beacon, from)));
        }
        std::thread::sleep(Duration::from_millis(1));
        Ok(None)
    }

    fn reopen(&mut self) -> io::Result<()> {
        self.wire.reopens.fetch_add(1, Ordering::SeqCst);
        self.wire.stale.store(false, Ordering::SeqCst);
        Ok(())
    }

    fn signature(&self) -> Option<String> {
        Some(
            self.wire
                .signature
                .lock()
                .expect("the signature lock")
                .clone(),
        )
    }
}

fn sockets(lan: Arc<Lan>, host: &str, wire: Wire) -> Sockets {
    let host = host.to_string();
    let generation = lan.boot(&host);
    Sockets::new(move |_group: Ipv4Addr, _port: u16| {
        let left = wire.fail_opens.load(Ordering::SeqCst);
        if left != 0 {
            if left > 0 {
                wire.fail_opens.fetch_sub(1, Ordering::SeqCst);
            }
            return Err(io::Error::new(
                io::ErrorKind::AddrNotAvailable,
                "cannot bind a beacon socket on this LAN",
            ));
        }
        Ok(Box::new(LanSocket {
            lan: Arc::clone(&lan),
            host: host.clone(),
            generation,
            wire: wire.clone(),
        }) as Box<dyn BeaconSocket>)
    })
}

/// A cadence a test watches an outage in: 20 ms a beacon, a rebuild after three failures, and a
/// probe every five beacons.
fn cadence() -> Cadence {
    Cadence {
        every_ms: 20,
        reopen_after: 3,
        backoff_ms: 20,
        backoff_max_ms: 60,
        cut_after_ms: 5_000,
        summary_ms: 5_000,
    }
}

fn scratch(tag: &str) -> PathBuf {
    use std::sync::atomic::AtomicU64 as Next;
    static NEXT: Next = Next::new(0);
    let p = std::env::temp_dir().join(format!(
        "letibot-room-recover-{tag}-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::SeqCst)
    ));
    std::fs::create_dir_all(&p).expect("a scratch directory");
    p
}

struct Machine {
    dir: PathBuf,
    server: Server,
    peer: Peer,
    wire: Wire,
}

impl Machine {
    /// Forget the scratch directory, keeping the box that stands in it: a test that leaves an old
    /// process behind owns its files. The box goes on running - its peer keeps its links - and a
    /// room whose directory is gone writes nothing to it.
    fn release_scratch(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

impl Drop for Machine {
    fn drop(&mut self) {
        self.server.stop();
        self.peer.stop();
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// The tick a test watches a link in: 60 ms, called away after four misses.
const TICK_MS: u64 = 60;
const MISSES: u32 = 4;

/// How long a loaded box may stall before its link is called away: the window `TICK_MS` x `MISSES`
/// is 240 ms, which a busy test box can miss without the link being down.
const LOAD_MARGIN_MS: u64 = 2_000;

/// The test's tick with [`LOAD_MARGIN_MS`] added to its window, in whole ticks.
fn patient_tick() -> Tick {
    let window = TICK_MS * u64::from(MISSES) + LOAD_MARGIN_MS;
    Tick::new(
        TICK_MS,
        u32::try_from(window.div_ceil(TICK_MS)).unwrap_or(u32::MAX),
    )
}

fn config(host: &str, lan: &Arc<Lan>, wire: &Wire) -> PeerConfig {
    PeerConfig::new(host, Cookie::of(COOKIE))
        .with_bind(IpAddr::V4(Ipv4Addr::LOCALHOST))
        .with_tick(Tick::new(TICK_MS, MISSES))
        .with_beacon(cadence(), sockets(Arc::clone(lan), host, wire.clone()))
}

fn open(tag: &str, host: &str, lan: &Arc<Lan>, wire: Wire) -> Machine {
    open_with(tag, config(host, lan, &wire), wire)
}

fn open_with(tag: &str, cfg: PeerConfig, wire: Wire) -> Machine {
    let dir = scratch(tag);
    let server = Server::serve(&dir.join("room.sock"), Room::new()).expect("a room");
    server.with_seat_host(&cfg.host);
    let (peer, events) = Peer::open(cfg).expect("a peer");
    server.with_peer(peer.clone(), events);
    Machine {
        dir,
        server,
        peer,
        wire,
    }
}

struct Seated {
    client: Client,
    heard: Receiver<(Message, bool)>,
}

fn seat(server: &Server, name: &str) -> Seated {
    let wake = Arc::new(|_: &Event| {});
    let client = Client::connect_as(
        server.path(),
        Speaker::top_level(name),
        room_name(&server.name(), ""),
        Seat::Session,
        wake,
    )
    .unwrap_or_else(|e| panic!("`{name}` must connect: {e}"));
    let (tx, heard) = mpsc::channel();
    let tx = Mutex::new(tx);
    client.on_chat(Arc::new(move |m, names| {
        let _ = tx.lock().unwrap().send((m.clone(), names));
    }));
    Seated { client, heard }
}

impl Seated {
    fn call(&self, r: Request) -> Response {
        self.client.request(&r).expect("an answer")
    }

    fn dm(&self, id: &str, to: &str, text: &str) -> Response {
        self.call(Request::Dm {
            id: id.into(),
            to: to.into(),
            text: text.into(),
            thread: None,
            attachments: Vec::new(),
        })
    }

    fn pushed(&self, ms: u64) -> Vec<Message> {
        let deadline = Instant::now() + Duration::from_millis(ms);
        let mut out = Vec::new();
        while let Some(left) = deadline.checked_duration_since(Instant::now()) {
            match self.heard.recv_timeout(left) {
                Ok((m, _)) => out.push(m),
                Err(_) => break,
            }
        }
        out
    }

    fn mesh(&self) -> Response {
        self.call(Request::Mesh)
    }
}

fn publish_seat(peer: &Peer, host: &str, local: &str) {
    let identity = RepoIdentity::named("111122223333444455556666777788889999aaaabbbb");
    peer.publish(vec![SeatProfile::new(
        format!("{host}/{local}"),
        &identity,
        "main",
        "task",
    )]);
}

fn box_links(machine: &Machine) -> Vec<letibot_room::peer::Link> {
    machine.peer.links()
}

/// A beacon socket whose sends answer `EHOSTUNREACH` a few times and then work: the box links once
/// the LAN carries its beacon again, and the failed sends were said and survived rather than
/// ending the loop.
#[test]
fn a_beacon_socket_that_fails_its_sends_recovers_and_links() {
    let lan = Lan::new();
    let a = open("sends-a", "lab2x1", &lan, Wire::new("lan"));
    let b = open("sends-b", "mac1", &lan, Wire::new("lan"));
    b.wire.fail_sends(8);

    wait_until("the beacon to keep trying through its failures", || {
        b.wire.sends() > 8
    });
    wait_until("a link once the beacon sends get out", || {
        a.peer.alive("mac1") && b.peer.alive("lab2x1")
    });
    wait_until("the failing socket to be rebuilt", || b.wire.reopens() >= 1);
    wait_until("the beacon to say it is sending", || {
        let state = b.peer.beacon_state();
        state.ok && state.last_error.is_empty()
    });
}

/// A beacon socket that could not be opened at boot (the network is up later) is opened again,
/// so the box is found without a restart.
#[test]
fn a_beacon_socket_that_cannot_be_opened_at_boot_is_opened_again_and_links() {
    let lan = Lan::new();
    let a = open("open-a", "lab2x1", &lan, Wire::new("lan"));
    let b = open("open-b", "mac1", &lan, Wire::new("lan"));
    b.wire.fail_opens(3);

    wait_until("a link once the beacon socket opens", || {
        a.peer.alive("mac1") && b.peer.alive("lab2x1")
    });
    wait_until("the beacon to say it is sending", || {
        b.peer.beacon_state().ok
    });
}

/// The Mac's incident: the socket kept answering ok while the LAN it was bound to went away, so
/// nothing failed and nothing was rebuilt. A changed interface signature binds it again.
#[test]
fn a_lan_that_changed_under_a_silent_socket_is_bound_again() {
    let lan = Lan::new();
    let a_wire = Wire::new("lan:a1");
    let b_wire = Wire::new("lan:b1");
    a_wire.stale();
    b_wire.stale();
    let a = open("stale-a", "lab2x1", &lan, a_wire);
    let b = open("stale-b", "mac1", &lan, b_wire);
    wait_until("both beacons to have sent into nothing", || {
        a.wire.sends() > 5 && b.wire.sends() > 5
    });
    assert!(!a.peer.alive("mac1") && !b.peer.alive("lab2x1"));

    // The interface changed (Wi-Fi came back with another address): the socket must be re-bound.
    a.wire.change("lan:a2");
    b.wire.change("lan:b2");
    let deadline = Instant::now() + Duration::from_secs(5);
    wait_until_by(
        "a link after the LAN interfaces changed and the beacon sockets were bound again",
        deadline,
        || a.peer.alive("mac1") && b.peer.alive("lab2x1"),
    );
    assert!(a.wire.reopens() >= 1, "a re-bound its socket");
    assert!(b.wire.reopens() >= 1, "b re-bound its socket");
}

/// The incident's other half: the box that is NOT the dialer heard the other's beacon for a box it
/// could not reach, did nothing, and stayed away for as long as its own beacon was broken. A link
/// that is away is dialled again on every beacon from that box.
#[test]
fn a_box_redials_an_away_box_on_the_beacons_it_hears() {
    let lan = Lan::new();
    let a = open("redial-a", "lab2x1", &lan, Wire::new("lan"));
    let b = open("redial-b", "mac1", &lan, Wire::new("lan"));
    // mac1's beacon never gets out, so lab2x1 (the smaller name, the dialer) never hears it.
    b.wire.fail_sends(-1);

    let deadline = Instant::now() + Duration::from_secs(10);
    wait_until_by("a link from the beacons mac1 hears", deadline, || {
        a.peer.alive("mac1") && b.peer.alive("lab2x1")
    });
    wait_until("mac1 to keep trying its own beacon", || b.wire.sends() > 5);
}

/// A box that restarted on another port is re-linked while the old process's link still looks
/// alive: the beacon carries the new port, the old link is dropped at once, and a line said after
/// the restart reaches the new box rather than the old socket.
#[test]
fn a_box_restarted_on_a_new_port_replaces_the_old_link_without_the_other_restarting() {
    let lan = Lan::new();
    let a = open("port-a", "lab2x1", &lan, Wire::new("lan"));
    let mut b1 = open("port-b1", "mac1", &lan, Wire::new("lan"));
    publish_seat(&a.peer, "lab2x1", "s-a1");
    publish_seat(&b1.peer, "mac1", "s-b1");
    let _b1_seat = seat(&b1.server, "s-b1");
    wait_until("the first link", || {
        a.peer.alive("mac1") && b1.peer.alive("lab2x1")
    });
    wait_until("mac1's seat to arrive on lab2x1", || {
        a.peer.holds("mac1/s-b1")
    });

    // The old process is still alive and its link still answers pings: what a box whose old
    // coordinator was replaced without a goodbye leaves behind. Its beacons stop being delivered;
    // the new box on the same host announces from a fresh port.
    lan.silence("mac1");
    let old_port = b1.peer.port();
    // The box is forgotten whole - that is the old process - and its scratch directory is not:
    // what a test leaves running is not a reason to leave its files behind.
    b1.release_scratch();
    std::mem::forget(b1);
    let b2 = open("port-b2", "mac1", &lan, Wire::new("lan"));
    assert_ne!(b2.peer.port(), old_port, "a restart binds another port");
    publish_seat(&b2.peer, "mac1", "s-b1");
    let b2_seat = seat(&b2.server, "s-b1");

    let deadline = Instant::now() + Duration::from_secs(2);
    wait_until_by(
        "lab2x1 to link to the restarted box's new port, not the old link",
        deadline,
        || {
            box_links(&a)
                .iter()
                .any(|l| l.host == "mac1" && l.live() && l.addr.port() == b2.peer.port())
                && b2.peer.alive("lab2x1")
        },
    );
    wait_until("the restarted box's seat to arrive", || {
        a.peer.holds("mac1/s-b1")
    });

    let sender = seat(&a.server, "s-a1");
    match sender.dm("port-1", "mac1/s-b1", "the new box gets this") {
        Response::Said { .. } => {}
        other => panic!("a dm after the restart was refused: {other:?}"),
    }
    let got = b2_seat.pushed(3_000);
    assert!(
        got.iter().any(|m| m.text.contains("the new box gets this")),
        "the line did not reach the restarted box: {got:?}"
    );
    assert!(
        box_links(&a)
            .iter()
            .all(|l| l.host != "mac1" || l.addr.port() == b2.peer.port()),
        "the old port is still among the links: {:?}",
        box_links(&a)
    );
}

/// A dm to a seat on an away box is held, and goes as soon as the link is back - after the beacon
/// recovers, not after a restart.
#[test]
fn held_lines_go_as_soon_as_the_link_is_back() {
    let lan = Lan::new();
    // Both beacons fail from the first send: a beacon out before the failure would link the boxes.
    let a = open("held-a", "lab2x1", &lan, Wire::failing("lan"));
    let b = open("held-b", "mac1", &lan, Wire::failing("lan"));
    publish_seat(&b.peer, "mac1", "s-b1");
    let target = seat(&b.server, "s-b1");
    wait_until("the beacons to fail", || {
        a.wire.sends() > 3 && b.wire.sends() > 3
    });
    assert!(
        !a.peer.alive("mac1"),
        "no link while the beacons cannot send"
    );

    let sender = seat(&a.server, "s-a1");
    match sender.dm("held-1", "mac1/s-b1", "kept until the link is back") {
        Response::Said { .. } => {}
        other => panic!("a dm to an away box was refused: {other:?}"),
    }
    assert_eq!(
        a.server.held_away(),
        vec![("mac1".to_string(), 1)],
        "the line is held for the box that is away"
    );

    // The beacons work again; the boxes find each other, and the held line goes over the new link.
    a.wire.repair();
    b.wire.repair();
    wait_until("the link to come back", || {
        a.peer.alive("mac1") && b.peer.alive("lab2x1")
    });
    wait_until("the held line to be shipped", || {
        a.server.held_away().is_empty()
    });
    let got = target.pushed(3_000);
    assert!(
        got.iter()
            .any(|m| m.text.contains("kept until the link is back")),
        "the held line did not arrive: {got:?}"
    );
}

/// A held line written to a box that never files it is still owed: the far side may close the
/// socket unread. It goes again on the next link, and only the far side's ack ends the hold.
#[test]
fn a_held_line_is_kept_until_acked_and_goes_again_on_the_next_link() {
    let lan = Lan::new();
    let a = open("ack-a", "lab2x1", &lan, Wire::failing("lan"));
    // mac1's first coordinator links and files nothing: its events are never handled.
    let deaf_wire = Wire::failing("lan");
    let (deaf, unread) = Peer::open(config("mac1", &lan, &deaf_wire)).expect("a peer");
    publish_seat(&deaf, "mac1", "s-b1");
    wait_until("the beacons to fail", || a.wire.sends() > 3);
    let sender = seat(&a.server, "s-a1");
    match sender.dm("ack-1", "mac1/s-b1", "owed until it is filed") {
        Response::Said { .. } => {}
        other => panic!("a dm to an away box was refused: {other:?}"),
    }
    assert_eq!(a.server.held_away(), vec![("mac1".to_string(), 1)]);

    a.wire.repair();
    deaf_wire.repair();
    let deadline = Instant::now() + support::PATIENCE;
    loop {
        let left = deadline
            .checked_duration_since(Instant::now())
            .expect("the held line never crossed to the deaf box");
        if let Ok(PeerEvent::Message { .. }) = unread.recv_timeout(left) {
            break;
        }
    }
    assert_eq!(
        a.server.held_away(),
        vec![("mac1".to_string(), 1)],
        "a line written and not acked is still held"
    );

    deaf.stop();
    drop(unread);
    // The seat is there before the link, so the line is pushed to it rather than waiting for it.
    let b = open("ack-b", "mac1", &lan, Wire::failing("lan"));
    let target = seat(&b.server, "s-b1");
    b.wire.repair();
    wait_until("the acked line to leave the hold", || {
        a.server.held_away().is_empty()
    });
    let got = target.pushed(3_000);
    // A client may be told a line twice across a reconnect; the room must file it once.
    let mut seqs: Vec<u64> = got
        .iter()
        .filter(|m| m.text.contains("owed until it is filed"))
        .map(|m| m.seq)
        .collect();
    seqs.dedup();
    assert_eq!(seqs.len(), 1, "the line was filed once: {got:?}");
}

/// A line that crossed live is owed too: the far box may close the link before reading it. When
/// the link drops unacked, the line is held and goes again on the next link, and is filed once.
#[test]
fn a_live_line_on_a_link_that_closes_unread_goes_again_on_the_next_link() {
    let lan = Lan::new();
    let a = open("live-a", "lab2x1", &lan, Wire::new("lan"));
    let deaf_wire = Wire::new("lan");
    let (deaf, unread) = Peer::open(config("mac1", &lan, &deaf_wire)).expect("a peer");
    publish_seat(&deaf, "mac1", "s-b1");
    wait_until("the link and the far seat", || {
        a.peer.alive("mac1") && a.peer.holds("mac1/s-b1")
    });
    let sender = seat(&a.server, "s-a1");
    match sender.dm(
        "live-1",
        "mac1/s-b1",
        "written to a box that never reads it",
    ) {
        Response::Said { .. } => {}
        other => panic!("a dm to a linked box was refused: {other:?}"),
    }
    let deadline = Instant::now() + support::PATIENCE;
    loop {
        let left = deadline
            .checked_duration_since(Instant::now())
            .expect("the live line never crossed");
        if let Ok(PeerEvent::Message { .. }) = unread.recv_timeout(left) {
            break;
        }
    }
    deaf.stop();
    drop(unread);
    wait_until("the unacked line to be held when the link goes", || {
        a.server.held_away() == vec![("mac1".to_string(), 1)]
    });
    let b = open("live-b", "mac1", &lan, Wire::failing("lan"));
    let target = seat(&b.server, "s-b1");
    b.wire.repair();
    wait_until("the line to be acked by the next box", || {
        a.server.held_away().is_empty()
    });
    let got = target.pushed(3_000);
    let mut seqs: Vec<u64> = got
        .iter()
        .filter(|m| m.text.contains("written to a box that never reads it"))
        .map(|m| m.seq)
        .collect();
    seqs.dedup();
    assert_eq!(seqs.len(), 1, "the line was filed once: {got:?}");
}

/// A box that does not ack, as an older build: a held line is done once written, as before, and
/// nothing is shipped again.
#[test]
fn a_held_line_to_a_box_that_does_not_ack_goes_once() {
    let lan = Lan::new();
    let a = open("noack-a", "lab2x1", &lan, Wire::failing("lan"));
    let b_wire = Wire::failing("lan");
    let b = open_with(
        "noack-b",
        config("mac1", &lan, &b_wire).without_acks(),
        b_wire,
    );
    publish_seat(&b.peer, "mac1", "s-b1");
    let target = seat(&b.server, "s-b1");
    wait_until("the beacons to fail", || {
        a.wire.sends() > 3 && b.wire.sends() > 3
    });
    let sender = seat(&a.server, "s-a1");
    match sender.dm("noack-1", "mac1/s-b1", "written once") {
        Response::Said { .. } => {}
        other => panic!("a dm to an away box was refused: {other:?}"),
    }
    a.wire.repair();
    b.wire.repair();
    wait_until("the link", || {
        a.peer.alive("mac1") && b.peer.alive("lab2x1")
    });
    assert!(!a.peer.acks("mac1"), "an older box acks nothing");
    wait_until("the written line to leave the hold", || {
        a.server.held_away().is_empty()
    });
    // Written is all an older box promises: a link closed unread loses the line, as it always did.
    // What must not happen is a second copy.
    let got = target.pushed(3_000);
    assert!(
        got.iter()
            .filter(|m| m.text.contains("written once"))
            .count()
            <= 1,
        "{got:?}"
    );
}

/// `Request::Mesh` is what `letibot rooms status` prints: the box's own beacon, and one row per
/// box with its state, when it was last heard, and the error that took the link down.
#[test]
fn status_shows_the_beacon_error_and_then_ok() {
    let lan = Lan::new();
    let a = open("status-beacon", "lab2x1", &lan, Wire::new("lan"));
    a.wire.fail_sends(-1);
    let probe = seat(&a.server, "s-probe");
    let failed = |probe: &Seated| match probe.mesh() {
        Response::Mesh {
            peering,
            beacon_ok,
            beacon_error,
            ..
        } => peering && !beacon_ok && beacon_error.contains(WHY),
        other => panic!("a mesh read: {other:?}"),
    };
    wait_until("status to show the beacon error", || failed(&probe));

    a.wire.repair();
    let ok = |probe: &Seated| match probe.mesh() {
        Response::Mesh {
            peering,
            beacon_ok,
            beacon_error,
            ..
        } => peering && beacon_ok && beacon_error.is_empty(),
        other => panic!("a mesh read: {other:?}"),
    };
    wait_until("status to show the beacon ok", || ok(&probe));
}

/// And a box row: away with the error that took it down, then linked again after it restarts - what
/// the operator reads in `letibot rooms status` instead of the log.
#[test]
fn status_shows_a_box_away_with_its_error_and_then_linked() {
    let lan = Lan::new();
    // The error asserted is the close's: under load a short window could call the box away first.
    let patient = |tag: &str, host: &str| {
        let wire = Wire::new("lan");
        open_with(
            tag,
            config(host, &lan, &wire).with_tick(patient_tick()),
            wire,
        )
    };
    let a = patient("status-box-a", "lab2x1");
    let b = patient("status-box-b", "mac1");
    wait_until("the first link", || {
        a.peer.alive("mac1") && b.peer.alive("lab2x1")
    });
    let probe = seat(&a.server, "s-probe");
    let row = |probe: &Seated| match probe.mesh() {
        Response::Mesh { boxes, .. } => boxes
            .into_iter()
            .find(|b| b.host == "mac1")
            .expect("mac1 is a box the mesh knows"),
        other => panic!("a mesh read: {other:?}"),
    };
    // Both boxes may dial at once, and for a moment one can be on the socket the other dropped.
    wait_until("the row to be up", || row(&probe).up);
    let linked = row(&probe);
    assert!(linked.last_heard_ms > 0, "{linked:?}");
    assert!(linked.last_error.is_empty(), "{linked:?}");

    b.peer.stop();
    wait_until("mac1 to be away with its error in the status", || {
        let peer = row(&probe);
        !peer.up && !peer.last_error.is_empty() && peer.last_heard_ms > 0
    });
    let away = row(&probe);
    assert!(
        ["stopping", "closed", "writing to mac1 failed"]
            .iter()
            .any(|w| away.last_error.contains(w)),
        "{away:?}"
    );

    // It comes back on a new port: the row is linked again, with no error and the new address.
    drop(b);
    let b2 = patient("status-box-b2", "mac1");
    wait_until("the row to be linked again", || {
        let peer = row(&probe);
        peer.up
            && peer.last_error.is_empty()
            && peer.addr.ends_with(&format!(":{}", b2.peer.port()))
    });
}
