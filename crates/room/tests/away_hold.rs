//! A line addressed to a seat on a box this one CANNOT reach. The addressee is an id on another
//! box and there is no link to it: the line is an address this box can hold for, not an unknown
//! name - a coordinator that is restarting, or one whose first announcement has not arrived yet,
//! looks exactly like a box with nothing behind it. A seat a box that IS answering did not
//! announce is still refused, and a box that never comes back is answered in words rather than
//! waited on for ever.
//!
//! The far box is a loopback socket that speaks the peer protocol and then does whatever the test
//! wants, including nothing at all - how a link is made to go silent without stopping a process.

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use letibot_room::client::Client;
use letibot_room::peer::{
    Cookie, Peer, PeerConfig, RepoIdentity, SeatProfile, Tick,
    handshake::{Dialer, nonce},
};
use letibot_room::server::{Server, now_ms};
use letibot_room::{Message, Refused, Request, Response, Room, Seat, Speaker};

mod support;

use support::wait_until;

const COOKIE: &str = "a word only this LAN knows";
const A: &str = "aaaaaaaaaaaa";

fn scratch(tag: &str) -> PathBuf {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(0);
    // Short, because macOS binds no socket path past 104 bytes and the counter grows.
    let p = std::env::temp_dir().join(format!(
        "lb-away-{tag}-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::SeqCst)
    ));
    std::fs::create_dir_all(&p).expect("a scratch directory");
    p
}

/// One box: a coordinator on `lab1` that peers with nobody until the test dials something in. No
/// link, no announcement, no store row - the state a box that has never been heard of is in.
struct Box_ {
    dir: PathBuf,
    server: Server,
    peer: Peer,
}

impl Box_ {
    fn open(tag: &str) -> Box_ {
        let dir = scratch(tag);
        let server = Server::serve(&dir.join("room.sock"), Room::new()).expect("a room");
        server.with_seat_host("lab1");
        let (peer, events) = Peer::open(
            PeerConfig::new("lab1", Cookie::of(COOKIE))
                .with_bind(IpAddr::V4(Ipv4Addr::LOCALHOST))
                .with_tick(Tick::new(60, 4))
                .without_announce(),
        )
        .expect("a peer");
        server.with_peer(peer.clone(), events);
        Box_ { dir, server, peer }
    }

    fn seat(&self, name: &str) -> Seated {
        let (tx, heard) = mpsc::channel();
        let wake = Arc::new(|_: &letibot_room::Event| {});
        let client = Client::connect_as(
            self.server.path(),
            Speaker::top_level(name),
            letibot_room::room_name(&self.server.name(), A),
            Seat::Session,
            wake,
        )
        .unwrap_or_else(|e| panic!("`{name}` must connect: {e}"));
        let tx = Mutex::new(tx);
        client.on_chat(Arc::new(move |m, names| {
            let _ = tx.lock().unwrap().send((m.clone(), names));
        }));
        Seated { client, heard }
    }
}

impl Drop for Box_ {
    fn drop(&mut self) {
        self.server.stop();
        self.peer.stop();
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

struct Seated {
    client: Client,
    heard: Receiver<(Message, bool)>,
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

    /// Everything the seat was pushed within `ms`, in order.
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
}

/// A far box that is nobody's coordinator.
struct FakeBox {
    reader: std::io::BufReader<std::net::TcpStream>,
    writer: std::net::TcpStream,
    /// Bytes read but not yet a whole line: a read's own deadline can land mid-frame.
    buffered: String,
}

impl FakeBox {
    /// Dial `at` as `host` and complete the handshake - the hello, and NO announcement of seats.
    fn up(at: SocketAddr, host: &str, cookie: &Cookie) -> FakeBox {
        use std::io::{BufRead, BufReader, Write};
        let stream = std::net::TcpStream::connect_timeout(&at, Duration::from_secs(3))
            .expect("the far box's listener");
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .expect("a read timeout");
        let mut reader = BufReader::new(stream.try_clone().expect("a reader"));
        let mut writer = stream;
        let mut state = Dialer::new(host, 0, nonce().expect("a nonce"));
        let mut say = |frame: &letibot_room::peer::PeerFrame| {
            let mut line = frame.line();
            line.push('\n');
            writer.write_all(line.as_bytes()).expect("a frame");
            writer.flush().expect("a flush");
        };
        say(&state.hello());
        loop {
            let mut line = String::new();
            reader.read_line(&mut line).expect("an answer");
            let frame = letibot_room::peer::PeerFrame::of(line.trim_end())
                .unwrap_or_else(|| panic!("a frame this build reads: {line:?}"));
            let step = state.on(&frame, cookie);
            if let Some(answer) = &step.say {
                let mut line = answer.line();
                line.push('\n');
                writer.write_all(line.as_bytes()).expect("a frame");
                writer.flush().expect("a flush");
            }
            if step.is_up() {
                return FakeBox {
                    reader,
                    writer,
                    buffered: String::new(),
                };
            }
            assert!(step.why().is_none(), "the handshake was refused: {step:?}");
        }
    }

    fn say(&mut self, frame: &letibot_room::peer::PeerFrame) {
        use std::io::Write;
        let mut line = frame.line();
        line.push('\n');
        let _ = self.writer.write_all(line.as_bytes());
        let _ = self.writer.flush();
    }

    /// Say what its seats are - the announcement a real box makes when its coordinator starts.
    fn announce(&mut self, id: &str, identity: &RepoIdentity) {
        self.say(&letibot_room::peer::PeerFrame::Profiles {
            seats: vec![SeatProfile::new(id, identity, "main", "provider fixes")],
        });
    }

    /// The next `message` frame this box is sent within `ms`, other frames skipped.
    fn next_message(&mut self, ms: u64) -> Option<Message> {
        use letibot_room::peer::PeerFrame;
        use std::io::BufRead;
        let deadline = Instant::now() + Duration::from_millis(ms);
        loop {
            if let Some(at) = self.buffered.find('\n') {
                let line: String = self.buffered.drain(..=at).collect();
                if let Some(PeerFrame::Message { message }) = PeerFrame::of(line.trim_end()) {
                    // A box of this build acks what it reads, so the sender stops holding it.
                    self.say(&PeerFrame::Ack {
                        author: message.author.clone(),
                        seq: message.seq,
                    });
                    return Some(message);
                }
                continue;
            }
            let left = deadline.checked_duration_since(Instant::now())?;
            self.reader.get_ref().set_read_timeout(Some(left)).ok();
            let mut line = String::new();
            match self.reader.read_line(&mut line) {
                Ok(0) => return None,
                Ok(_) | Err(_) => self.buffered.push_str(&line),
            }
        }
    }
}

fn an_identity(root: &str) -> RepoIdentity {
    RepoIdentity::named(RepoIdentity::of(root, "git@github.com:deadtrickster/letibot.git").as_str())
}

/// The case the operator found: a dm to `lab2/s-b9` while that box is down and its seat has never
/// been announced here. The id is well-formed and this box cannot ask the other end whether it
/// exists, so the line is taken and kept - and goes over the link the moment that box is up.
#[test]
fn a_line_to_a_seat_of_a_box_that_is_not_answering_is_held_and_shipped_when_it_returns() {
    let a = Box_::open("appear");
    let sender = a.seat("s-a1");

    match sender.dm("hold-1", "lab2/s-b9", "the stack is green, land it") {
        Response::Said { message, .. } => {
            assert_eq!(message.to.as_deref(), Some("lab2/s-b9"));
        }
        other => panic!("a dm to an unreachable box's seat was refused: {other:?}"),
    }
    assert_eq!(
        a.server.held_away(),
        vec![("lab2".to_string(), 1)],
        "the line is kept for the box that is not answering"
    );

    // The box appears: what was kept for it crosses, in the form its own box reads.
    let mut far = FakeBox::up(a.peer.addr(), "lab2", &Cookie::of(COOKIE));
    wait_until("the far box to link", || a.peer.alive("lab2"));
    let line = far
        .next_message(10_000)
        .expect("the line kept for a box crosses when the box comes up");
    assert_eq!(line.text, "the stack is green, land it");
    assert_eq!(line.to.as_deref(), Some("lab2/s-b9"));
    assert_eq!(
        line.author, "lab1/s-a1",
        "the author is the id it was sent from"
    );
    wait_until("the acked line to leave the queue", || {
        a.server.held_away().is_empty()
    });
}

/// A box that IS answering gives the other answer: what it did not announce is nobody, refused by
/// name rather than waited on - and the seat it did announce is still taken.
#[test]
fn a_seat_a_box_that_is_answering_never_announced_is_still_refused() {
    let a = Box_::open("answered");
    let identity = an_identity("aaaa1111bbbb");
    let mut far = FakeBox::up(a.peer.addr(), "lab2", &Cookie::of(COOKIE));
    wait_until("the far box to link", || a.peer.alive("lab2"));
    far.announce("lab2/s-b1", &identity);
    wait_until("the announced seat to arrive", || a.peer.holds("lab2/s-b1"));

    let sender = a.seat("s-a1");
    match sender.dm("hold-2", "lab2/s-b9", "for somebody who is not there") {
        Response::Refused {
            why: Refused::UnknownAddressee { name, .. },
            ..
        } => assert_eq!(name, "lab2/s-b9"),
        other => panic!("a box that is answering was asked about a stranger: {other:?}"),
    }
    assert!(
        a.server.held_away().is_empty(),
        "a refusal was queued anyway: {:?}",
        a.server.held_away()
    );
    match sender.dm("hold-3", "lab2/s-b1", "you, though") {
        Response::Said { .. } => {}
        other => panic!("the seat the box announced was refused: {other:?}"),
    }

    drop(far);
}

/// A box that never comes back is not waited on for ever: past the bound the sender is told the
/// box is unreachable, and the line goes rather than sitting in the queue.
#[test]
fn a_line_held_past_its_bound_answers_the_sender_and_goes() {
    let a = Box_::open("bound");
    // A test's bound: the room's own is an hour, and no test waits an hour.
    a.server.with_held_for(1_000);
    let sender = a.seat("s-a1");
    match sender.dm("hold-4", "lab2/s-b9", "are you there?") {
        Response::Said { .. } => {}
        other => panic!("the dm was refused: {other:?}"),
    }
    assert_eq!(a.server.held_away(), vec![("lab2".to_string(), 1)]);

    // Inside the bound the clock changes nothing.
    a.server.tick(now_ms());
    assert_eq!(
        a.server.held_away(),
        vec![("lab2".to_string(), 1)],
        "a line was dropped before its bound"
    );

    // Past it, the box is unreachable and the sender is told in words.
    a.server.tick(now_ms() + 1_500);
    assert!(
        a.server.held_away().is_empty(),
        "a line held past its bound is still queued: {:?}",
        a.server.held_away()
    );
    let said = sender.pushed(2_000);
    let texts: Vec<&str> = said.iter().map(|m| m.text.as_str()).collect();
    assert!(
        said.iter()
            .any(|m| m.text.contains("lab2's room is unreachable")
                && m.text.contains("not delivered")),
        "the sender was never told the box is unreachable: {texts:?}"
    );

    // And the answer is said once: there is nothing left to sweep.
    a.server.tick(now_ms() + 3_000);
    assert!(
        sender.pushed(300).is_empty(),
        "an expired line was answered twice"
    );
}

/// A mark can overtake its line across two links: it waits here for the line, and applies when the
/// line is filed.
#[test]
fn a_mark_that_arrives_before_its_line_waits_for_it() {
    use letibot_room::peer::{MarkRow, PeerFrame};
    let a = Box_::open("park");
    let target = a.seat("s-a1");
    let mut far = FakeBox::up(a.peer.addr(), "lab2", &Cookie::of(COOKIE));
    wait_until("the far box to link", || a.peer.alive("lab2"));
    far.announce("lab2/s-b1", &an_identity("aaaa1111bbbb"));
    wait_until("the far seat to arrive", || a.peer.holds("lab2/s-b1"));

    far.say(&PeerFrame::Mark {
        mark: MarkRow {
            room: "dm".into(),
            origin: "lab2".into(),
            author: "lab2/s-b1".into(),
            seq: 5,
            by: "lab2/s-b1".into(),
            word: Some("+1".into()),
            on: true,
            ms: now_ms(),
        },
    });
    far.say(&PeerFrame::Message {
        message: Message {
            seq: 5,
            ts: now_ms(),
            room: "dm".into(),
            author: "lab2/s-b1".into(),
            kind: Seat::Session,
            to: Some("lab1/s-a1".into()),
            thread: None,
            fleet_id: None,
            thread_fleet: None,
            refs: Vec::new(),
            attachments: Vec::new(),
            text: "the line the mark is on".into(),
            via: Vec::new(),
        },
    });
    let got = target.pushed(3_000);
    assert!(
        got.iter().any(|m| m.text == "the line the mark is on"),
        "the line arrived: {got:?}"
    );
    wait_until("the parked mark to apply to its line", || {
        match target.call(Request::Marks { room: "dm".into() }) {
            Response::Marks { rows, .. } => rows
                .iter()
                .any(|r| r.marks.reactions.get("+1").is_some_and(|v| !v.is_empty())),
            other => panic!("{other:?}"),
        }
    });
}
