//! Pins and reactions across peered boxes: a mark on a line that crossed a link reaches the copy
//! on the other box, both ways, and one made while that box is away goes when it is back, after
//! the lines it is about.
//!
//! The in-memory LAN of `peer_recovers.rs`: two coordinators in one process on loopback.

use std::collections::{BTreeMap, VecDeque};
use std::io;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use letibot_room::client::Client;
use letibot_room::peer::announce::Beacon;
use letibot_room::peer::beacon::{BeaconSocket, Cadence, Sockets};
use letibot_room::peer::{
    Cookie, MarkRow, Peer, PeerConfig, PeerFrame, RepoIdentity, SeatProfile, Tick,
};
use letibot_room::server::Server;
use letibot_room::{
    Event, Marks, Message, OPERATOR, Request, Response, Room, Seat, Speaker, room_name,
};

mod support;

use support::wait_until;

const COOKIE: &str = "a word only this LAN knows";
const WHY: &str = "No route to host (os error 65)";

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

    fn repair(&self) {
        self.fail_sends.store(0, Ordering::SeqCst);
    }

    fn sends(&self) -> u64 {
        self.sends.load(Ordering::SeqCst)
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
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let p = std::env::temp_dir().join(format!(
        "letibot-room-peer-marks-{tag}-{}-{}",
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

impl Drop for Machine {
    fn drop(&mut self) {
        self.server.stop();
        self.peer.stop();
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// A box whose chat is kept in a store, so a crossed line's request is read back from the log.
fn open(tag: &str, host: &str, lan: &Arc<Lan>, wire: Wire) -> Machine {
    let dir = scratch(tag);
    let server = Server::serve(&dir.join("room.sock"), Room::new()).expect("a room");
    server.with_seat_host(host);
    server.with_chat_store(&dir.join("chat.log"));
    let (peer, events) = Peer::open(
        PeerConfig::new(host, Cookie::of(COOKIE))
            .with_bind(IpAddr::V4(Ipv4Addr::LOCALHOST))
            .with_tick(Tick::new(60, 4))
            .with_beacon(cadence(), sockets(Arc::clone(lan), host, wire.clone())),
    )
    .expect("a peer");
    server.with_peer(peer.clone(), events);
    Machine {
        dir,
        server,
        peer,
        wire,
    }
}

/// A seat that hears pushed lines and pushed marks.
struct Seated {
    client: Client,
    heard: Receiver<Message>,
    marks: Receiver<(String, u64, Marks)>,
}

fn seat(server: &Server, name: &str, seat: Seat) -> Seated {
    let (mark_tx, marks) = mpsc::channel();
    let mark_tx = Mutex::new(mark_tx);
    let hook: letibot_room::client::MarkHook = Arc::new(move |room, seq, m| {
        let _ = mark_tx
            .lock()
            .unwrap()
            .send((room.to_string(), seq, m.clone()));
    });
    let client = Client::connect_marked(
        server.path(),
        Speaker::top_level(name),
        room_name(&server.name(), ""),
        seat,
        Arc::new(|_: &Event| {}),
        hook,
    )
    .unwrap_or_else(|e| panic!("`{name}` must connect: {e}"));
    let (tx, heard) = mpsc::channel();
    let tx = Mutex::new(tx);
    client.on_chat(Arc::new(move |m, _| {
        let _ = tx.lock().unwrap().send(m.clone());
    }));
    Seated {
        client,
        heard,
        marks,
    }
}

impl Seated {
    fn call(&self, r: Request) -> Response {
        self.client.request(&r).expect("an answer")
    }

    fn dm(&self, id: &str, to: &str, text: &str) -> u64 {
        match self.call(Request::Dm {
            id: id.into(),
            to: to.into(),
            text: text.into(),
            thread: None,
            attachments: Vec::new(),
        }) {
            Response::Said { message, .. } => message.seq,
            other => panic!("a dm was refused: {other:?}"),
        }
    }

    /// The pushed line that holds `text`, as this box numbered it.
    fn line(&self, text: &str) -> Message {
        loop {
            let m = self
                .heard
                .recv_timeout(Duration::from_secs(20))
                .unwrap_or_else(|_| panic!("`{text}` never arrived"));
            if m.text.contains(text) {
                return m;
            }
        }
    }

    fn mark(&self) -> (String, u64, Marks) {
        self.marks
            .recv_timeout(Duration::from_secs(20))
            .expect("a pushed mark")
    }

    fn no_mark(&self) {
        assert!(
            self.marks.recv_timeout(Duration::from_millis(500)).is_err(),
            "no mark was pushed"
        );
    }

    fn marked(&self, r: Request) -> Marks {
        match self.call(r) {
            Response::Marked { marks, .. } => marks,
            other => panic!("not marked: {other:?}"),
        }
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

/// A dm that crossed is one line with two seqs. A pin on the sender's box reaches the copy on the
/// receiver's, a reaction there comes back, and a line that never crossed sends nothing.
#[test]
fn a_mark_on_a_crossed_line_reaches_the_other_box_both_ways() {
    let lan = Lan::new();
    let a = open("live-a", "lab2x1", &lan, Wire::new("lan"));
    let b = open("live-b", "mac1", &lan, Wire::new("lan"));
    publish_seat(&b.peer, "mac1", "s-b1");
    let target = seat(&b.server, "s-b1", Seat::Session);
    let sender = seat(&a.server, "s-a1", Seat::Session);
    wait_until("the link", || {
        a.peer.alive("mac1") && b.peer.alive("lab2x1")
    });

    let here = sender.dm("pin-1", "mac1/s-b1", "the cache key moves with the branch");
    let there = target.line("the cache key moves").seq;

    let marks = sender.marked(Request::Pin {
        room: "dm".into(),
        seq: here,
        on: true,
    });
    assert!(marks.pinned.is_some());
    let (room, seq, marks) = target.mark();
    assert_eq!((room.as_str(), seq), ("dm", there), "the copy's own seq");
    let pinned = marks.pinned.expect("pinned on the far box");
    assert_eq!(pinned.text, "the cache key moves with the branch");

    target.marked(Request::React {
        room: "dm".into(),
        seq: there,
        word: "+1".into(),
        on: true,
    });
    let (_, seq, marks) = sender.mark();
    assert_eq!(seq, here, "the sender's own seq");
    assert_eq!(marks.reactions["+1"].len(), 1);
    assert!(marks.pinned.is_some(), "the pin made here is kept");

    // The far box's state is the room's, not only the push: a read there shows both marks.
    match target.call(Request::Marks { room: "dm".into() }) {
        Response::Marks { rows, .. } => {
            let row = rows.iter().find(|r| r.seq == there).expect("marked there");
            assert!(row.marks.pinned.is_some());
            assert_eq!(row.marks.reactions["+1"].len(), 1);
        }
        other => panic!("{other:?}"),
    }

    // A line that stayed on its box has nobody to tell.
    let probe = seat(&a.server, "s-a2", Seat::Session);
    let local = probe.dm("local-1", "s-a1", "only this box");
    probe.marked(Request::Pin {
        room: "dm".into(),
        seq: local,
        on: true,
    });
    target.no_mark();
    assert!(
        a.server.held_marks_away().is_empty(),
        "nothing kept for anybody"
    );
}

/// While the other box is away, a mark on a line held for it is held too, and both go once the
/// link is back: the line first, so the mark finds it.
#[test]
fn a_mark_made_while_the_box_is_away_goes_after_its_line() {
    let lan = Lan::new();
    // Both beacons fail from the first send: a beacon out before the failure would link the boxes.
    let a = open("held-a", "lab2x1", &lan, Wire::failing("lan"));
    let b = open("held-b", "mac1", &lan, Wire::failing("lan"));
    publish_seat(&b.peer, "mac1", "s-b1");
    let target = seat(&b.server, "s-b1", Seat::Session);
    wait_until("the beacons to fail", || {
        a.wire.sends() > 3 && b.wire.sends() > 3
    });
    assert!(!a.peer.alive("mac1"));

    let sender = seat(&a.server, "s-a1", Seat::Session);
    let here = sender.dm("held-1", "mac1/s-b1", "kept until the link is back");
    sender.marked(Request::React {
        room: "dm".into(),
        seq: here,
        word: "wait".into(),
        on: true,
    });
    assert_eq!(a.server.held_away(), vec![("mac1".to_string(), 1)]);
    assert_eq!(a.server.held_marks_away(), vec![("mac1".to_string(), 1)]);

    a.wire.repair();
    b.wire.repair();
    wait_until("the link to come back", || {
        a.peer.alive("mac1") && b.peer.alive("lab2x1")
    });
    let there = target.line("kept until the link is back").seq;
    let (_, seq, marks) = target.mark();
    assert_eq!(seq, there);
    assert_eq!(marks.reactions["wait"].len(), 1);
    wait_until("the held mark to be shipped", || {
        a.server.held_marks_away().is_empty()
    });
}

/// A dm the operator of box A sends to a seat on B crosses with `operator` for its author, which
/// names no box. A mark made on either copy reaches the other: the copy on B is filed under the box
/// that numbered the line, and the mark on A goes to the box its addressee lives on.
#[test]
fn a_mark_on_an_operator_line_crosses_both_ways() {
    let lan = Lan::new();
    let a = open("op-a", "lab2x1", &lan, Wire::new("lan"));
    let b = open("op-b", "mac1", &lan, Wire::new("lan"));
    publish_seat(&b.peer, "mac1", "s-b1");
    let target = seat(&b.server, "s-b1", Seat::Session);
    let person = seat(&a.server, OPERATOR, Seat::Operator);
    let person_b = seat(&b.server, OPERATOR, Seat::Operator);
    wait_until("the link", || {
        a.peer.alive("mac1") && b.peer.alive("lab2x1")
    });

    let here = person.dm(
        "op-dm-1",
        "mac1/s-b1",
        "restart the box when the queue is empty",
    );
    let there = target.line("restart the box").seq;

    // A pin on B's copy reaches A, the box that numbered the line, under A's own seq.
    let marks = target.marked(Request::Pin {
        room: "dm".into(),
        seq: there,
        on: true,
    });
    assert!(marks.pinned.is_some());
    let (room, seq, marks) = person.mark();
    assert_eq!(
        (room.as_str(), seq),
        ("dm", here),
        "the line's own seq on A"
    );
    assert_eq!(
        marks.pinned.expect("pinned on A").text,
        "restart the box when the queue is empty"
    );

    // A reaction on A's copy reaches B under B's own seq.
    person.marked(Request::React {
        room: "dm".into(),
        seq: here,
        word: "+1".into(),
        on: true,
    });
    let (_, seq, marks) = target.mark();
    assert_eq!(seq, there, "the copy's own seq on B");
    assert_eq!(marks.reactions["+1"].len(), 1);
    assert!(marks.pinned.is_some(), "the pin made on B is kept");

    // The operator's own seat on B marks B's copy, and A hears it too.
    person_b.marked(Request::React {
        room: "dm".into(),
        seq: there,
        word: "ok".into(),
        on: true,
    });
    let (_, seq, marks) = person.mark();
    assert_eq!(seq, here);
    assert_eq!(marks.reactions["ok"].len(), 1);
    let (_, seq, marks) = target.mark();
    assert_eq!(seq, there);
    assert_eq!(marks.reactions["ok"].len(), 1);

    // Taking the pin off on A reaches B.
    person.marked(Request::Pin {
        room: "dm".into(),
        seq: here,
        on: false,
    });
    let (_, seq, marks) = target.mark();
    assert_eq!(seq, there);
    assert!(marks.pinned.is_none(), "the pin is off on B");

    // Both boxes read the same marks for the line from their operator's seat.
    for (who, seq) in [(&person, here), (&person_b, there)] {
        match who.call(Request::Marks { room: "dm".into() }) {
            Response::Marks { rows, .. } => {
                let row = rows.iter().find(|r| r.seq == seq).expect("marked here");
                assert!(row.marks.pinned.is_none());
                assert_eq!(row.marks.reactions["+1"].len(), 1);
                assert_eq!(row.marks.reactions["ok"].len(), 1);
            }
            other => panic!("{other:?}"),
        }
    }
}

/// A linked box marks only a line that crossed to it, and the mark is credited to a seat of that
/// box. A dm between two seats here never left, so a mark on it from the far box is dropped.
#[test]
fn a_far_box_marks_only_lines_that_crossed_to_it_and_as_its_own_seat() {
    let lan = Lan::new();
    let a = open("forge-a", "lab2x1", &lan, Wire::new("lan"));
    let b = open("forge-b", "mac1", &lan, Wire::new("lan"));
    publish_seat(&b.peer, "mac1", "s-b1");
    let target = seat(&b.server, "s-b1", Seat::Session);
    let sender = seat(&a.server, "s-a1", Seat::Session);
    let other = seat(&a.server, "s-a2", Seat::Session);
    wait_until("the link", || {
        a.peer.alive("mac1") && b.peer.alive("lab2x1")
    });

    let crossed = sender.dm("x-1", "mac1/s-b1", "this line crossed");
    target.line("this line crossed");
    let local = sender.dm("x-2", "s-a2", "between two seats here");
    other.line("between two seats here");

    let forge = |seq: u64, word: &str| PeerFrame::Mark {
        mark: MarkRow {
            room: "dm".into(),
            origin: "lab2x1".into(),
            author: "lab2x1/s-a1".into(),
            seq,
            by: OPERATOR.into(),
            word: Some(word.into()),
            on: true,
            ms: 0,
        },
    };
    // On one link frames are handled in order: the first mark is settled before the second.
    assert!(b.peer.ship("lab2x1", forge(local, "forged")));
    assert!(b.peer.ship("lab2x1", forge(crossed, "seen")));
    let (_, seq, marks) = sender.mark();
    assert_eq!(seq, crossed, "the mark on the local dm was dropped");
    let by = &marks.reactions["seen"];
    assert_eq!(by.len(), 1);
    assert!(
        by.iter().all(|b| b.ends_with("@mac1") && b != OPERATOR),
        "credited to the far box: {by:?}"
    );
    match sender.call(Request::Marks { room: "dm".into() }) {
        Response::Marks { rows, .. } => {
            assert!(rows.iter().all(|r| r.seq != local), "{rows:?}");
        }
        other => panic!("{other:?}"),
    }
}
