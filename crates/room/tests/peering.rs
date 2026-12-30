//! Two coordinators in one process, on loopback, with two fake host names: the whole of lead 71's
//! first slice, from the cookie to the introduction.
//!
//! The boxes dial each other by address rather than by beacon - a test may not depend on a LAN, and
//! what discovery adds to a link is an address, which [`letibot_room::peer::announce`]'s own test
//! covers on the box's real multicast stack.

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use letibot_room::client::Client;
use letibot_room::peer::{
    Cookie, CookieError, Peer, PeerConfig, PeerFacts, RepoIdentity, SeatProfile, Tick, cookie,
    handshake::{Dialer, nonce},
};
use letibot_room::server::Server;
use letibot_room::{
    AskState, AskView, Event, Group, HOST_ROOM, Member, Message, Refused, Request, Response, Room,
    SayKind, Seat, Speaker,
};

mod support;

use support::{PATIENCE, TICK, wait_until};

const COOKIE: &str = "a word only this LAN knows";
const A: &str = "aaaaaaaaaaaa";
const B: &str = "bbbbbbbbbbbb";
/// The one line a peer seat is introduced with.
const INTRO_A: &str = "lab1/s-a1 (letibot, main) - landing stacks";
const INTRO_B: &str = "lab2/s-b1 (letibot, main) - provider fixes";

fn scratch(tag: &str) -> PathBuf {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(0);
    // Short, because macOS binds no socket path past 104 bytes and the counter grows.
    let p = std::env::temp_dir().join(format!(
        "lb-peering-{tag}-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::SeqCst)
    ));
    std::fs::create_dir_all(&p).expect("a scratch directory");
    p
}

/// One box of the mesh: its coordinator, its peer, and the project it has.
struct Box {
    dir: PathBuf,
    server: Server,
    peer: Peer,
    project: String,
}

impl Drop for Box {
    fn drop(&mut self) {
        self.server.stop();
        self.peer.stop();
        // The peer's threads notice a stop flag; unlinking the directory under them is safe, and a
        // test that wants the socket gone waits for it rather than sleeping here.
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// The tick these boxes watch a link in: 60 ms, called away after four misses.
const TICK_MS: u64 = 60;
const MISSES: u32 = 4;
/// How long a loaded test box may stall without its link being called away.
const LOAD_MARGIN_MS: u64 = 2_000;

/// The tick with [`LOAD_MARGIN_MS`] added to its window, in whole ticks.
fn patient_tick() -> Tick {
    let window = TICK_MS * u64::from(MISSES) + LOAD_MARGIN_MS;
    Tick::new(
        TICK_MS,
        u32::try_from(window.div_ceil(TICK_MS)).unwrap_or(u32::MAX),
    )
}

impl Box {
    /// A coordinator on `host`, with a peer on loopback and nothing announced: the test dials, and
    /// the beacon is [`letibot_room::peer::announce`]'s own business.
    fn open(tag: &str, host: &str, project: &str) -> Box {
        Box::open_naming(tag, host, project, Vec::new())
    }

    /// The same, with the boxes this one was TOLD about - `[peering] peers`, read by the
    /// coordinator and handed to `PeerConfig` - so nothing has to find them on the LAN.
    fn open_naming(tag: &str, host: &str, project: &str, named: Vec<SocketAddr>) -> Box {
        Box::open_ticking(tag, host, project, named, Tick::new(TICK_MS, MISSES))
    }

    fn open_ticking(
        tag: &str,
        host: &str,
        project: &str,
        named: Vec<SocketAddr>,
        tick: Tick,
    ) -> Box {
        let dir = scratch(tag);
        let server = Server::serve(&dir.join("room.sock"), Room::new()).expect("a room");
        server.with_seat_host(host);
        let (peer, events) = Peer::open(
            PeerConfig::new(host, Cookie::of(COOKIE))
                .with_bind(IpAddr::V4(Ipv4Addr::LOCALHOST))
                .with_tick(tick)
                .with_named(named)
                // A test may not wait ten seconds for the second round.
                .named_every(50)
                .without_announce(),
        )
        .expect("a peer");
        server.with_peer(peer.clone(), events);
        Box {
            dir,
            server,
            peer,
            project: project.to_string(),
        }
    }

    /// What a project here knows about the repository it is: the identity a peer's seat is matched
    /// against, and whether this project wants to be introduced at all.
    fn project_identity(&self, identity: &str, introduce: bool) {
        self.peer
            .publish_projects(vec![letibot_room::peer::ProjectProfile {
                key: self.project.clone(),
                identity: RepoIdentity::named(identity),
                introduce,
            }]);
    }

    fn publishes(&self, seat: SeatProfile) {
        self.peer.publish(vec![seat]);
    }

    /// Announce this box's seats the way its daemon does on every change: its own `seat_rows`, each
    /// with the repository identity of the project it is in. A name a person writes is not in these
    /// rows by accident - `handle` is what the seat answers to here, which is what the far box is
    /// being told.
    fn announces(&self, identity: &str) {
        let identity = RepoIdentity::named(identity);
        let seats: Vec<SeatProfile> = self
            .server
            .seat_rows()
            .into_iter()
            .map(|row| {
                SeatProfile::new(row.id, &identity, &row.branch, &row.task)
                    .with_nick(&row.nick)
                    .with_handle(&row.handle)
                    .with_project(&row.project)
                    .with_facts(PeerFacts {
                        doing: row.doing,
                        task: row.task.clone(),
                        branch: row.branch.clone(),
                        state: Some(row.state),
                    })
            })
            .collect();
        self.peer.publish(seats);
    }

    fn seat(&self, name: &str) -> Seated {
        seat(&self.server, name, &self.project)
    }

    fn wait_link(&self, host: &str) {
        let deadline = Instant::now() + PATIENCE;
        while !self.peer.alive(host) {
            assert!(
                Instant::now() < deadline,
                "{} never linked to {host}: refusals {:?}, away {:?}",
                self.peer.host(),
                self.peer.refusals(),
                self.peer.away()
            );
            std::thread::sleep(TICK);
        }
    }
}

struct Seated {
    client: Client,
    heard: Receiver<(Message, bool)>,
}

fn seat(server: &Server, name: &str, project: &str) -> Seated {
    let wake = Arc::new(|_: &Event| {});
    let client = Client::connect_as(
        server.path(),
        Speaker::top_level(name),
        letibot_room::room_name(&server.name(), project),
        Seat::Session,
        wake,
    )
    .unwrap_or_else(|e| panic!("`{name}` must connect: {e}"));
    seated(client)
}

/// A seat that is a BRIDGE: an external connection under the id its box minted, speaking as
/// `name` (`cc@dead`). The id is what a message goes by; the name is what a person writes.
fn bridge(server: &Server, name: &str, id: &str, project: &str) -> Seated {
    let wake = Arc::new(|_: &Event| {});
    let client = Client::connect_seated(
        server.path(),
        Speaker::top_level(name),
        letibot_room::room_name(&server.name(), project),
        Seat::External,
        id,
        "",
        wake,
    )
    .unwrap_or_else(|e| panic!("`{name}` must connect: {e}"));
    seated(client)
}

/// A connected seat, with everything pushed to it collected for the test to read.
fn seated(client: Client) -> Seated {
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

fn an_identity(root: &str) -> String {
    RepoIdentity::of(root, "git@github.com:deadtrickster/letibot.git")
        .as_str()
        .to_string()
}

/// A far box that is nobody's coordinator: a loopback socket that speaks the peer protocol and
/// then does whatever the test wants, including nothing at all. That is how a link is made to go
/// silent without stopping a process - the case a real box's killed coordinator leaves behind.
struct FakeBox {
    reader: std::io::BufReader<std::net::TcpStream>,
    writer: std::net::TcpStream,
    /// Bytes read but not yet a whole line: a read's own deadline can land mid-frame.
    buffered: String,
}

impl FakeBox {
    /// Dial `at` as `host` and complete the handshake.
    fn up(at: std::net::SocketAddr, host: &str, cookie: &Cookie) -> FakeBox {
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

    /// Read frames until one the far side sent is seen, ignoring pings: the far box pings whether
    /// or not anybody listens.
    fn wait_for(&mut self, want: &str) {
        use std::io::BufRead;
        for _ in 0..50 {
            let mut line = String::new();
            if self.reader.read_line(&mut line).unwrap_or(0) == 0 {
                return;
            }
            if let Some(frame) = letibot_room::peer::PeerFrame::of(line.trim_end())
                && frame.word() == want
            {
                return;
            }
        }
    }

    /// The next `message` frame this box is sent within `ms`, other frames skipped: `None` when the
    /// far side said no line in that time, which is how *nothing more arrived* is checked without a
    /// sleep. A line cut off by the read's own deadline stays in the buffer for the next call.
    fn next_message(&mut self, ms: u64) -> Option<letibot_room::Message> {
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
                Ok(_) => self.buffered.push_str(&line),
                Err(_) => self.buffered.push_str(&line),
            }
        }
    }
}

/// Two boxes, linked, each with one seat on `identity`. A's seat is `s-a1`, B's is `s-b1`.
fn two_boxes(tag: &str, identity_a: &str, identity_b: &str, introduce: (bool, bool)) -> (Box, Box) {
    two_boxes_ticking(
        tag,
        identity_a,
        identity_b,
        introduce,
        Tick::new(TICK_MS, MISSES),
    )
}

fn two_boxes_ticking(
    tag: &str,
    identity_a: &str,
    identity_b: &str,
    introduce: (bool, bool),
    tick: Tick,
) -> (Box, Box) {
    let a = Box::open_ticking(&format!("{tag}-a"), "lab1", A, Vec::new(), tick);
    let b = Box::open_ticking(&format!("{tag}-b"), "lab2", B, Vec::new(), tick);
    a.project_identity(identity_a, introduce.0);
    b.project_identity(identity_b, introduce.1);
    a.publishes(SeatProfile::new(
        "lab1/s-a1",
        &RepoIdentity::named(identity_a),
        "main",
        "landing stacks",
    ));
    b.publishes(SeatProfile::new(
        "lab2/s-b1",
        &RepoIdentity::named(identity_b),
        "main",
        "provider fixes",
    ));
    // The smaller name dials, which is the rule two boxes use to make one link.
    a.peer.connect_at(b.peer.addr());
    a.wait_link("lab2");
    b.wait_link("lab1");
    (a, b)
}

#[test]
fn a_box_that_does_not_know_the_cookie_is_refused_by_its_name() {
    // Two coordinators, two cookies: nothing links, and neither box is up on the other's mesh.
    let small = scratch("wrong-cookie");
    let (peer_a, _a) = Peer::open(
        PeerConfig::new("lab1", Cookie::of("a word only this LAN knows"))
            .with_bind(IpAddr::V4(Ipv4Addr::LOCALHOST))
            .with_tick(Tick::new(60, 4))
            .without_announce(),
    )
    .expect("a peer");
    let (peer_b, _b) = Peer::open(
        PeerConfig::new("lab2", Cookie::of("ANOTHER lan's word entirely"))
            .with_bind(IpAddr::V4(Ipv4Addr::LOCALHOST))
            .with_tick(Tick::new(60, 4))
            .without_announce(),
    )
    .expect("a peer");
    peer_a.connect_at(peer_b.addr());
    // A handshake that would succeed at once is answered by the refusal: waiting for the refusal
    // is the later fact, and the two links are what must NOT exist.
    wait_until("the wrong cookie's refusal to be recorded", || {
        !peer_a.refusals().is_empty()
    });
    assert!(!peer_a.alive("lab2"), "a wrong cookie linked anyway");
    assert!(!peer_b.alive("lab1"), "the answerer went up anyway");
    // The refusal names the box that claimed to be a peer, and says nothing of the cookie.
    let said = peer_a.refusals();
    assert!(
        said.iter()
            .any(|s| s.contains("lab2") && s.contains("cookie")),
        "{said:?}"
    );
    assert!(
        !said.iter().any(|s| s.contains("ANOTHER")),
        "a refusal never quotes the secret: {said:?}"
    );
    peer_a.stop();
    peer_b.stop();
    let _ = std::fs::remove_dir_all(small);
}

/// An old coordinator answers a newer box's handshake with a frame this build cannot read. That is
/// a protocol the two do not share, so it is refused ONCE - with what to upgrade in the sentence -
/// and the same word is not said again. Without this the link was made, refused, and made again
/// every two seconds, and nobody was told.
#[test]
fn a_box_speaking_another_protocol_is_refused_once_and_says_so_once() {
    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpListener;

    let dir = scratch("old-protocol");
    // An old build: it reads a line and answers with a word this one never wrote.
    let listener = TcpListener::bind("127.0.0.1:0").expect("the old box listens");
    let old = listener.local_addr().expect("an address");
    let answers = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let counted = Arc::clone(&answers);
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(stream) = stream else { break };
            counted.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let mut writer = stream.try_clone().expect("a writer");
            let mut reader = BufReader::new(stream);
            let mut line = String::new();
            let _ = reader.read_line(&mut line);
            // The old side's own kind of answer: a frame the newer box does not know.
            let _ = writeln!(
                writer,
                "{{\"type\":\"nope\",\"why\":\"a frame this build does not read\"}}"
            );
        }
    });

    let (peer, _events) = Peer::open(
        PeerConfig::new("lab1", Cookie::of(COOKIE))
            .with_bind(IpAddr::V4(Ipv4Addr::LOCALHOST))
            .with_tick(Tick::new(60, 4))
            .without_announce(),
    )
    .expect("a peer");
    peer.connect_at(old);
    wait_until("the old box's refusal to be recorded", || {
        !peer.refusals().is_empty()
    });
    // The sentence says which protocol this box speaks and what a person can do about it.
    let said = peer.refusals();
    let one = &said[0];
    assert!(one.contains("peering protocol"), "{said:?}");
    assert!(one.contains("upgrade"), "{said:?}");
    assert!(!peer.alive("lab1"), "the old box linked anyway");

    // A second dial is a second connection and NOT a second sentence: the refusal is one fact.
    let first = answers.load(std::sync::atomic::Ordering::SeqCst);
    peer.connect_at(old);
    wait_until("the second dial to be answered", || {
        answers.load(std::sync::atomic::Ordering::SeqCst) > first
    });
    assert_eq!(
        peer.refusals().len(),
        1,
        "the same box at the same protocol was said twice: {:?}",
        peer.refusals()
    );
    peer.stop();
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_cookie_at_another_mode_is_refused_by_name_and_no_peer_is_made() {
    let dir = scratch("cookie-mode");
    let path = cookie::path_in(&dir);
    std::fs::write(&path, COOKIE).unwrap();
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
    // This is the door the coordinator opens with: no cookie, no peer object, no peering.
    let refused = Cookie::load(&path).expect_err("0644 is refused");
    assert!(matches!(refused, CookieError::Mode { mode: 0o644, .. }));
    assert!(refused.sentence().contains("mode 0600"));
    // The mode is the operator's to fix, and then the same file is read.
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    assert_eq!(
        Cookie::load(&path).expect("a private cookie").len(),
        COOKIE.len()
    );
    // And a directory with no cookie file is not an error: it is a box that does not peer.
    let empty = scratch("no-cookie");
    assert_eq!(
        Cookie::load(&cookie::path_in(&empty)),
        Err(CookieError::Absent)
    );
    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_dir_all(&empty);
}

#[test]
fn a_link_that_misses_its_ticks_marks_that_box_away_and_hearing_it_again_brings_it_back() {
    // One box dials, so no simultaneous-dial race is in play; the flake was the 240 ms window
    // a loaded box missed, and the seats read before their frame arrived.
    let (a, b) = two_boxes_ticking(
        "ticks",
        &an_identity("1111aaaa2222"),
        &an_identity("1111aaaa2222"),
        (true, true),
        patient_tick(),
    );
    assert!(a.peer.alive("lab2"));
    assert_eq!(a.peer.away(), Vec::<String>::new());
    wait_until("its seats to be in the mesh", || a.peer.holds("lab2/s-b1"));

    // The far box goes: its links close, and the ticks it owed nobody answers.
    b.peer.stop();
    drop(b);
    wait_until("a silent box's link to end", || !a.peer.alive("lab2"));
    assert!(!a.peer.alive("lab2"), "a silent box stayed linked");
    assert_eq!(a.peer.away(), vec!["lab2".to_string()]);
    assert!(
        !a.peer.holds("lab2/s-b1"),
        "an away box holds nothing that can be delivered"
    );
    assert_eq!(a.server.mesh(), vec![("lab2".to_string(), false)]);
}

#[test]
fn a_box_that_names_its_peer_links_with_no_beacon_and_nobody_dialling_by_hand() {
    // The far box first, so its port is known: `[peering] peers` names addresses, and an address
    // is the one thing a beacon would have supplied.
    let b = Box::open("named-b", "lab2", B);
    let a = Box::open_naming("named-a", "lab1", A, vec![b.peer.addr()]);
    // Nothing announces (both boxes are opened `without_announce`), and nothing calls
    // `connect_at`: the only thing that can have dialled is the configuration.
    a.wait_link("lab2");
    b.wait_link("lab1");
    // A link, not a socket somebody opened: the far box files it under the name its handshake
    // gave, which nobody configured here.
    assert!(a.peer.alive("lab2"), "away: {:?}", a.peer.away());
    assert!(b.peer.alive("lab1"));
    assert!(
        !a.peer.refusals().iter().any(|r| r.contains("cookie")),
        "{:?}",
        a.peer.refusals()
    );
}

#[test]
fn a_dm_to_seat_on_another_box_goes_over_the_link_and_reaches_that_seat() {
    let (a, b) = two_boxes(
        "dm",
        &an_identity("2222bbbb3333"),
        &an_identity("999988887777"),
        (true, true),
    );
    let sender = a.seat("s-a1");
    let target = b.seat("s-b1");
    // The room this box keeps a copy of the line in, from the sender's side.
    let said = sender.dm(
        "peer-dm-1",
        "lab2/s-b1",
        "the cache key moves with the branch",
    );
    match &said {
        Response::Said { message, .. } => {
            assert_eq!(message.to.as_deref(), Some("s-b1@lab2"));
            assert_eq!(message.author, "s-a1@lab1");
        }
        other => panic!("a dm to another box's seat was refused: {other:?}"),
    }
    // And the seat that holds the id is pushed it, addressed to the name it speaks as here.
    let pushed = target.pushed(3_000);
    let got = pushed
        .iter()
        .find(|m| m.text.contains("the cache key moves with the branch"))
        .unwrap_or_else(|| panic!("the far seat was pushed nothing: {pushed:?}"));
    assert_eq!(
        got.to.as_deref(),
        Some("s-b1@lab2"),
        "the addressee is printed by this box's handle"
    );
    assert_eq!(
        got.author, "s-a1@lab1",
        "the author is printed by its one handle"
    );
}

/// An announcement names the ROOM and not a seat, so it crosses a link as itself: the far box files
/// it in the room it was said in and pushes it to the seats here. Before this it never crossed at
/// all - a link carried only what was addressed to a seat on the far side, and an announcement
/// addresses nobody by construction.
#[test]
fn an_announcement_crosses_the_link_and_reaches_the_other_boxes_seat() {
    let (a, b) = two_boxes(
        "announce",
        &an_identity("111122223333"),
        &an_identity("444455556666"),
        (true, true),
    );
    let speaker = a.seat("s-a1");
    let listener = b.seat("s-b1");
    let said = speaker.call(Request::Say {
        id: "ann-1".into(),
        room: HOST_ROOM.into(),
        text: "zz-announce: the box restarts at six".into(),
        to: None,
        thread: None,
        refs: Vec::new(),
        attachments: Vec::new(),
        kind: SayKind::Announce,
    });
    match &said {
        Response::Said { .. } => {}
        other => panic!("the announcement was refused on the box that said it: {other:?}"),
    }
    let pushed = listener.pushed(3_000);
    let got = pushed
        .iter()
        .find(|m| m.text.contains("zz-announce"))
        .unwrap_or_else(|| panic!("the other box's seat was pushed no announcement: {pushed:?}"));
    assert_eq!(
        got.say_kind(),
        SayKind::Announce,
        "the kind survived the crossing: {}",
        got.line()
    );
    assert_eq!(
        got.author, "s-a1@lab1",
        "the author is printed as its one handle"
    );
    assert_eq!(
        got.room, HOST_ROOM,
        "it is filed in the room it was said in"
    );
    assert_eq!(
        got.to, None,
        "an announcement addresses the room, not one seat here"
    );
}

/// A Claude Code engine session is a letibot session whose session id is `claude-<uuid>` and not
/// `s-<hex>`, and the seat the roster announces for it is `<host>/s-claude-<uuid>`. The author a
/// line carried was the bare session id, which no box reads as a seat at all, so every line one of
/// these seats said to another box was dropped there - no dm filed, no ask, no word back.
#[test]
fn a_claude_engine_session_reaches_a_seat_on_another_box() {
    const ENGINE: &str = "lab1/s-claude-9f2c1a4e-7b3d-4c8a-9e1f-2d6b8a0c4e77";
    let identity = an_identity("aaaa1111bbbb");
    let (a, b) = two_boxes("claude-engine", &identity, &identity, (true, true));
    let engine = a.seat("claude-9f2c1a4e-7b3d-4c8a-9e1f-2d6b8a0c4e77");
    let target = b.seat("s-b1");
    // What this box's roster announces for the engine seat, as a live seat's row does: a handle is
    // drawn for an author only when the author IS the announced id, so a line that reaches the
    // far seat by its handle is a line that crossed signed with the id.
    a.publishes(
        SeatProfile::new(
            ENGINE,
            &RepoIdentity::named(&identity),
            "main",
            "the engine seat",
        )
        .with_nick("eng"),
    );
    wait_until("the engine seat to be announced to the far box", || {
        b.peer.seat(ENGINE).is_some()
    });

    engine.dm("claude-dm", "lab2/s-b1", "the board is yours");
    let pushed = target.pushed(3_000);
    let got = pushed
        .iter()
        .find(|m| m.text.contains("the board is yours"))
        .unwrap_or_else(|| panic!("the far seat was pushed nothing: {pushed:?}"));
    assert_eq!(
        got.author, "eng@lab1",
        "the dm arrived, drawn by the seat its id names"
    );

    // The ask is the line the far box has to file to be able to answer it at all.
    engine.ask("claude-ask", "lab2/s-b1", "which branch do I land on?");
    let pushed = target.pushed(3_000);
    let asked = pushed
        .iter()
        .find(|m| m.text.contains("which branch do I land on"))
        .unwrap_or_else(|| panic!("the far seat was pushed no ask: {pushed:?}"));
    assert_eq!(
        asked.author, "eng@lab1",
        "the ask arrives from the seat that asked it"
    );
}

/// A dm long enough to be filed as a record on the box that sent it still arrives WHOLE on the
/// other box: a record's text stays where it was filed, so a reference to one would be a reference
/// the far box cannot read - it printed `[record #N, N bytes: room read #N]` and the rest was gone.
#[test]
fn a_long_dm_carries_its_text_across_the_link_instead_of_a_record_reference() {
    let (a, b) = two_boxes(
        "long-dm",
        &an_identity("6666dddd7777"),
        &an_identity("111122223333"),
        (true, true),
    );
    let sender = a.seat("s-a1");
    let target = b.seat("s-b1");
    // Longer than a record's twenty lines, and well under the line's own cap.
    let text: String = (0..30)
        .map(|i| format!("line {i}: the gate is green and the stack is landed"))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        letibot_room::chat::is_record_post(&text),
        "the fixture is a record"
    );
    sender.dm("peer-dm-long", "lab2/s-b1", &text);
    let pushed = target.pushed(3_000);
    let got = pushed
        .iter()
        .find(|m| m.author == "s-a1@lab1")
        .unwrap_or_else(|| panic!("the far seat was pushed nothing: {pushed:?}"));
    assert_eq!(
        got.text, text,
        "the whole line crossed, not a record's head"
    );
    assert!(
        !got.text.contains("[record #"),
        "the far box got a reference it cannot read: {}",
        got.text
    );
}

/// A peer's seat is drawn in the roster as `nick@host`: a nick is unique on the box that minted it
/// and no further, and the seat's id is the address a send takes.
#[test]
fn a_nicked_peer_seat_is_drawn_in_the_roster_by_its_nick_and_its_host() {
    let identity = an_identity("8888eeee9999");
    let (a, b) = two_boxes("nicked", &identity, &identity, (true, true));
    // The far box names its seat, and the name crosses with the profile.
    b.publishes(
        SeatProfile::new(
            "lab2/s-b1",
            &RepoIdentity::named(&identity),
            "main",
            "the gate",
        )
        .with_nick("f36"),
    );
    wait_until("the peer's label to reach this box", || {
        a.peer.seat("lab2/s-b1").map(|s| s.nick).as_deref() == Some("f36")
    });
    let roster = a.server.roster_rows(&letibot_room::chat::project_room(A));
    let row = roster
        .iter()
        .find(|r| r.seat_id == "lab2/s-b1")
        .unwrap_or_else(|| panic!("no peer row in {roster:?}"));
    assert_eq!(row.name, "f36@lab2", "the drawn name carries the host");
    assert_eq!(row.id, "lab2/s-b1", "and the id is still the address");
}

#[test]
fn seats_on_one_repository_are_introduced_once_and_shown_in_the_roster() {
    let identity = an_identity("3333cccc4444");
    let (a, b) = two_boxes("intro", &identity, &identity, (true, true));
    let mine = a.seat("s-a1");
    let lines = mine.pushed(3_000);
    let told = lines
        .iter()
        .map(|m| m.text.matches(INTRO_B).count())
        .sum::<usize>();
    assert_eq!(told, 1, "one line per new peer seat: {lines:?}");
    // The peer's seat is in this project's roster, marked here while its box's link is up - the
    // other box holds it, and this one draws the id it would send to.
    let roster = a.server.roster_rows(&letibot_room::chat::project_room(A));
    let row = roster
        .iter()
        .find(|r| r.seat_id == "lab2/s-b1")
        .unwrap_or_else(|| panic!("no peer row in {roster:?}"));
    assert!(
        row.connected,
        "a linked box's seat is not drawn away: {row:?}"
    );

    // The same seat again is not news: a new task line changes its profile, and nothing is said.
    b.publishes(SeatProfile::new(
        "lab2/s-b1",
        &RepoIdentity::named(&identity),
        "main",
        "the queue's regate",
    ));
    // The later fact is the profile itself arriving; an introduction said about it would be pushed
    // before that, so what the seat was told after it is the whole of the check.
    wait_until("the new task line to reach this box's mesh", || {
        a.peer.seat("lab2/s-b1").map(|s| s.task).as_deref() == Some("the queue's regate")
    });
    let again = mine.pushed(400);
    assert!(
        !again.iter().any(|m| m.text.contains(INTRO_B)),
        "an introduction was said twice: {again:?}"
    );
}

/// A coordinator that keeps its chat log, on `host`, with a peer on loopback: [`Box`] with the one
/// thing this file's boxes lack - a store, so a stopped coordinator comes back over the same log.
struct Kept {
    server: Server,
    peer: Peer,
}

fn kept(dir: &std::path::Path, host: &str) -> Kept {
    let server = Server::serve(&dir.join("room.sock"), Room::new()).expect("a room");
    server.with_seat_host(host);
    server.with_chat_store(&dir.join("room.chat"));
    let (peer, events) = Peer::open(
        PeerConfig::new(host, Cookie::of(COOKIE))
            .with_bind(IpAddr::V4(Ipv4Addr::LOCALHOST))
            .with_tick(Tick::new(TICK_MS, MISSES))
            .without_announce(),
    )
    .expect("a peer");
    server.with_peer(peer.clone(), events);
    Kept { server, peer }
}

/// MEASURED 2026-12-25 on lab2x1: one peer seat's introduction was in a project room's log 38 times
/// in a month, a copy per coordinator restart - the restart has no memory of what it introduced, and
/// every box re-links and announces the same seats in its first second. A restart whose replay window
/// still held the id pushed the OLD line again, and the session that read it ran a turn per copy. The
/// log is the memory: a seat whose introduction it already holds is not news. And the line is an
/// `fyi`, because it asks nothing of anybody - a note in every reader's next turn, never a turn.
#[test]
fn a_coordinator_that_restarted_introduces_no_seat_its_log_already_holds() {
    use letibot_room::peer::PeerFrame;
    let identity = an_identity("9999cccc0000");
    let dir = scratch("intro-restart");
    let project = |peer: &Peer| {
        peer.publish_projects(vec![letibot_room::peer::ProjectProfile {
            key: A.into(),
            identity: RepoIdentity::named(&identity),
            introduce: true,
        }]);
    };
    let theirs = SeatProfile::new(
        "lab2/s-b1",
        &RepoIdentity::named(&identity),
        "main",
        "provider fixes",
    );

    let first = kept(&dir, "lab1");
    project(&first.peer);
    let mine = seat(&first.server, "s-a1", A);
    let mut far = FakeBox::up(first.peer.addr(), "lab2", &Cookie::of(COOKIE));
    far.wait_for("profiles");
    far.say(&PeerFrame::Profiles {
        seats: vec![theirs.clone()],
    });
    wait_until("the fake box to link", || first.peer.alive("lab2"));
    wait_until("the seat list to arrive", || first.peer.holds("lab2/s-b1"));
    let lines = mine.pushed(1_500);
    let intros: Vec<&Message> = lines.iter().filter(|m| m.text.contains(INTRO_B)).collect();
    assert_eq!(intros.len(), 1, "one introduction: {lines:?}");
    assert_eq!(
        intros[0].say_kind(),
        SayKind::Fyi,
        "the line asks nothing of its reader, so it is an fyi"
    );
    // The reader's model took it, and said so: the seen mark stands past it, so the reconnect
    // below is told nothing of what went before.
    match mine.call(Request::Ack { seq: intros[0].seq }) {
        Response::Acked { .. } => {}
        other => panic!("{other:?}"),
    }
    drop(mine);
    first.server.stop();
    first.peer.stop();
    drop(far);
    wait_until("the stopped coordinator's socket to go", || {
        !dir.join("room.sock").exists()
    });

    // Over the same log: every peer re-links and announces again, as a restarted box's do.
    let second = kept(&dir, "lab1");
    project(&second.peer);
    let mine = seat(&second.server, "s-a1", A);
    let mut far = FakeBox::up(second.peer.addr(), "lab2", &Cookie::of(COOKIE));
    far.wait_for("profiles");
    far.say(&PeerFrame::Profiles {
        seats: vec![theirs],
    });
    wait_until("the fake box to link again", || second.peer.alive("lab2"));
    wait_until("the seat list to arrive again", || {
        second.peer.holds("lab2/s-b1")
    });
    let again = mine.pushed(1_500);
    assert!(
        !again.iter().any(|m| m.text.contains(INTRO_B)),
        "a coordinator that restarted introduced the seat again: {again:?}"
    );
    // And the log holds it once, under the one request id.
    let log = std::fs::read_to_string(dir.join("room.chat")).expect("the chat log");
    let copies = log
        .lines()
        .filter(|line| line.contains("peer-intro:lab2/s-b1:"))
        .count();
    assert_eq!(
        copies, 1,
        "the introduction was appended again: {copies} records"
    );
    second.server.stop();
    second.peer.stop();
    drop(far);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn seats_on_different_repositories_are_not_introduced() {
    let (a, _b) = two_boxes(
        "unrelated",
        &an_identity("4444dddd5555"),
        &an_identity("5555eeee6666"),
        (true, true),
    );
    let mine = a.seat("s-a1");
    let lines = mine.pushed(1_000);
    assert!(
        !lines.iter().any(|m| m.text.contains(INTRO_B)),
        "two repositories were introduced: {lines:?}"
    );
    // The seat is in the mesh - a message to it is routable - and it is not in this room.
    assert!(a.peer.holds("lab2/s-b1"));
    let roster = a.server.roster_rows(&letibot_room::chat::project_room(A));
    assert!(!roster.iter().any(|r| r.seat_id == "lab2/s-b1"));
}

#[test]
fn a_project_that_opts_out_is_not_introduced() {
    let identity = an_identity("6666ffff7777");
    // A's project said `[peering] introduce = false`; B's did not, so B is told about A's seat.
    let (a, b) = two_boxes("opt-out", &identity, &identity, (false, true));
    let mine = a.seat("s-a1");
    let lines = mine.pushed(1_000);
    assert!(
        !lines.iter().any(|m| m.text.contains(INTRO_B)),
        "a project that opted out was introduced: {lines:?}"
    );
    let theirs = b.seat("s-b1");
    let told = theirs.pushed(1_000);
    assert!(
        told.iter().any(|m| m.text.contains(INTRO_A)),
        "the box that did not opt out was not told: {told:?}"
    );
}

#[test]
fn a_box_with_no_cookie_has_no_mesh_and_a_seat_on_another_box_is_nobody() {
    // The shipped case: no cookie, no peer, and the server behaves as it did before peering.
    let dir = scratch("no-peer");
    let server = Server::serve(&dir.join("room.sock"), Room::new()).expect("a room");
    server.with_seat_host("lab1");
    assert!(server.peer().is_none());
    let local = seat(&server, "s-1", A);
    let refusal = local.dm("no-peer-1", "lab2/s-1", "for another box's s-1");
    match refusal {
        Response::Refused { why, .. } => {
            assert!(
                matches!(why, Refused::UnknownAddressee { ref name, .. } if name == "lab2/s-1"),
                "{why:?}"
            );
        }
        other => panic!("a cross-box id was not refused: {other:?}"),
    }
    // Nothing was misdelivered to this box's own `s-1`, which is what the refusal is for.
    assert!(
        !local
            .pushed(200)
            .iter()
            .any(|m| m.to.as_deref() == Some("s-1")),
        "a dm to another box reached this box's seat"
    );
    server.stop();
    let _ = std::fs::remove_dir_all(&dir);
}

/// The report's first bug: a link came back with the very same seat list, so nothing was said, and
/// the far box's seats stayed marked away in the roster for ever.
#[test]
fn a_box_that_comes_back_with_an_unchanged_seat_list_has_its_seats_marked_here_again() {
    use letibot_room::peer::PeerFrame;
    let identity = an_identity("7777aaaa8888");
    let a = Box::open("back-a", "lab1", A);
    a.project_identity(&identity, true);
    a.publishes(SeatProfile::new(
        "lab1/s-a1",
        &RepoIdentity::named(&identity),
        "main",
        "landing stacks",
    ));
    let mine = a.seat("s-a1");
    let theirs = SeatProfile::new(
        "lab2/s-b1",
        &RepoIdentity::named(&identity),
        "main",
        "provider fixes",
    );

    // A far box links, says what it holds, and then goes silent the way a killed coordinator does:
    // no `Bye`, so only the tick can notice. Nothing is sent while it is away.
    let mut first = FakeBox::up(a.peer.addr(), "lab2", &Cookie::of(COOKIE));
    first.wait_for("profiles");
    first.say(&PeerFrame::Profiles {
        seats: vec![theirs.clone()],
    });
    wait_until("the fake box to link", || a.peer.alive("lab2"));
    assert!(a.peer.alive("lab2"), "the fake box never linked");
    wait_until("the seat list to arrive", || a.peer.holds("lab2/s-b1"));
    // Silent from here: four tick intervals of nothing and the link is away, which is the only
    // thing that can notice a box that never said goodbye.
    wait_until("a silent link to end", || !a.peer.alive("lab2"));
    assert!(!a.peer.alive("lab2"), "a silent link stayed up");
    assert!(
        a.peer.why("lab2").contains("missed"),
        "the tick is what ends a link that never said goodbye: {}",
        a.peer.why("lab2")
    );
    // It keeps its seats, away - a roster that dropped them would forget who it shares with.
    let away = a.server.roster_rows(&letibot_room::chat::project_room(A));
    let row = away
        .iter()
        .find(|r| r.seat_id == "lab2/s-b1")
        .unwrap_or_else(|| panic!("the away box's seat left the roster: {away:?}"));
    assert!(!row.connected, "an away box's seat is drawn away");

    // The same box comes back on a new connection with the SAME list. The seats are marked here
    // again - that is what a roster needs, and it is said once, not once per reconnect.
    let _second = FakeBox::up(a.peer.addr(), "lab2", &Cookie::of(COOKIE));
    wait_until("the box that came back to link", || a.peer.alive("lab2"));
    assert!(a.peer.alive("lab2"), "the box that came back is not linked");
    // The list it sent the first time is what a reconnect re-announces: no second Profiles frame
    // is needed for this, and none was sent.
    let back = a.server.roster_rows(&letibot_room::chat::project_room(A));
    let row = back
        .iter()
        .find(|r| r.seat_id == "lab2/s-b1")
        .unwrap_or_else(|| panic!("the box that came back has no seat row: {back:?}"));
    assert!(row.connected, "a box that came back is drawn away: {row:?}");
    assert!(a.peer.holds("lab2/s-b1"));
    // And the introduction was said once in all of this: a reconnect is not news.
    let lines = mine.pushed(600);
    let told = lines.iter().filter(|m| m.text.contains(INTRO_B)).count();
    assert_eq!(told, 1, "an introduction was said per reconnect: {lines:?}");
}

/// The report's second bug: the far box's goodbye was rendered as this box's own.
#[test]
fn a_goodbye_is_worded_as_the_far_boxs_reason() {
    use letibot_room::peer::{PeerFrame, STOPPING};
    let a = Box::open("bye", "lab1", A);
    let mut far = FakeBox::up(a.peer.addr(), "lab2", &Cookie::of(COOKIE));
    wait_until("the fake box to link", || a.peer.alive("lab2"));
    assert!(a.peer.alive("lab2"));
    // Exactly the words this build's own `stop` sends: the sender's box, not the reader's.
    far.say(&PeerFrame::Bye {
        why: STOPPING.to_string(),
    });
    wait_until("the goodbye to end the link", || !a.peer.alive("lab2"));
    assert_eq!(
        a.peer.why("lab2"),
        "lab2 said goodbye: its coordinator is stopping",
        "the reason is the far box's, and the sentence has to read as that box's"
    );
}

/// A seat as a project room knows it: a top-level member, which is what gives it a project.
fn top(session: &str, handle: &str) -> Member {
    Member {
        session: session.into(),
        label: handle.into(),
        handle: handle.into(),
        group: Group::Top,
        parent: None,
        starter: None,
        depth: 0,
        live: true,
    }
}

fn tell(s: &Seated, rows: Vec<Member>) {
    let said = s.call(Request::Members {
        rows,
        root: String::new(),
        subtree: false,
    });
    assert!(
        !matches!(said, Response::Refused { .. }),
        "a member list is taken: {said:?}"
    );
}

/// A consent is room STATE and it travels: a pair allowed on one box is allowed on the other, so
/// the same two seats are not asked twice. The pair is the two NAMES, which is why the rule holds
/// for a dm that would be judged by either box.
#[test]
fn a_consent_given_on_one_box_is_honoured_by_the_other() {
    let (a, b) = two_boxes("consent", "id-a", "id-b", (false, false));

    // Two projects on each box, and the same pair of names in both: what a consent is about. A
    // project key is twelve hex characters, which is what a room name may carry.
    let ax = seat(&a.server, "s-x", "111111111111");
    let ay = seat(&a.server, "s-y", "222222222222");
    tell(&ax, vec![top("s-x", "x")]);
    tell(&ay, vec![top("s-y", "y")]);
    let bx = seat(&b.server, "s-x", "333333333333");
    let by = seat(&b.server, "s-y", "444444444444");
    tell(&bx, vec![top("s-x", "x")]);
    tell(&by, vec![top("s-y", "y")]);

    // Before anything is allowed, THIS box asks too: the pair is nobody's to assume.
    let first = bx.dm("before", "s-y", "across");
    assert!(
        matches!(
            first,
            Response::Refused {
                why: Refused::DmNeedsConsent { .. },
                ..
            }
        ),
        "lab2 has its own reason to ask: {first:?}"
    );

    // The consent is given on the OTHER box, where its addressee's word is enough for this one.
    let asked = ax.dm("a-1", "s-y", "may I write to you?");
    let Response::Refused {
        why: Refused::DmNeedsConsent { ask, .. },
        ..
    } = asked
    else {
        panic!("a dm across projects asks first: {asked:?}");
    };
    let answered = ay.call(Request::Reply {
        id: "consent".into(),
        ask,
        text: "allow for the session".into(),
    });
    assert!(
        matches!(answered, Response::Asked { .. }),
        "the consent settles: {answered:?}"
    );

    // And lab2 stops asking: the row travelled over the link and is read there as its own.
    let mut tries = 0;
    wait_until("the consent to reach lab2", || {
        tries += 1;
        match bx.dm(&format!("b-{tries}"), "s-y", "across") {
            Response::Said { .. } => true,
            Response::Refused {
                why: Refused::DmNeedsConsent { .. },
                ..
            } => false,
            other => panic!("lab2 answered a dm with something else: {other:?}"),
        }
    });
}

/// A's box with a far box `lab2` that linked, announced one seat, and then went away: the seat is
/// still in this box's mesh and its box is not answering. This is what a killed coordinator on the
/// other side of the LAN leaves behind, and the case a dm to that seat used to be refused for.
fn a_box_with_an_away_peer(tag: &str) -> Box {
    let identity = an_identity("aaaa1111bbbb");
    let a = Box::open(&format!("{tag}-a"), "lab1", A);
    a.project_identity(&identity, true);
    a.publishes(SeatProfile::new(
        "lab1/s-a1",
        &RepoIdentity::named(&identity),
        "main",
        "landing stacks",
    ));
    let mut far = FakeBox::up(a.peer.addr(), "lab2", &Cookie::of(COOKIE));
    wait_until("the far box to link", || a.peer.alive("lab2"));
    far.say(&letibot_room::peer::PeerFrame::Profiles {
        seats: vec![SeatProfile::new(
            "lab2/s-b1",
            &RepoIdentity::named(&identity),
            "main",
            "provider fixes",
        )],
    });
    wait_until("the far box's seat to arrive", || a.peer.holds("lab2/s-b1"));
    // The box goes: its link closes, and its seat stays in the mesh while its box is away.
    drop(far);
    wait_until("the far box to go away", || !a.peer.alive("lab2"));
    assert_eq!(a.server.mesh(), vec![("lab2".to_string(), false)]);
    a
}

/// The bug: a dm to a seat on an AWAY box was refused at the sender and lost. An away box keeps its
/// seats, so the line is taken and kept for it.
#[test]
fn a_dm_to_a_seat_on_an_away_box_is_taken_and_kept_for_it() {
    let a = a_box_with_an_away_peer("away-take");
    let sender = a.seat("s-a1");
    let said = sender.dm("away-1", "lab2/s-b1", "the stack is green, land it");
    match &said {
        Response::Said { message, .. } => {
            assert_eq!(message.to.as_deref(), Some("s-b1@lab2"));
        }
        other => panic!("a dm to an away box's seat was refused: {other:?}"),
    }
    assert_eq!(
        a.server.held_away(),
        vec![("lab2".to_string(), 1)],
        "the line is kept for the box that is away"
    );
}

/// A box that is not answering is not nobody, and this covers both ways of not answering: a seat an
/// away box never announced, and a box this one has never heard of at all. Neither can be asked
/// whether the seat is real, so the line is kept for the host rather than refused; the refusal
/// belongs to a box that IS answering - see
/// [`a_seat_dropped_from_a_boxs_next_announcement_is_refused`].
#[test]
fn a_seat_no_box_announced_is_held_while_its_box_is_away() {
    let a = a_box_with_an_away_peer("away-stranger");
    let sender = a.seat("s-a1");
    for id in ["lab2/s-b9", "lab3/s-b1"] {
        match sender.dm(&format!("no-{id}"), id, "for somebody who is not there") {
            Response::Said { message, .. } => assert_eq!(message.to.as_deref(), Some(id)),
            other => panic!("{id} was refused while its box could not answer: {other:?}"),
        }
    }
    // One queue per box, in the order the hosts sort: nothing is merged, and nothing is refused.
    assert_eq!(
        a.server.held_away(),
        vec![("lab2".to_string(), 1), ("lab3".to_string(), 1)],
        "each unreachable box got its own queue"
    );
}

/// And when the box comes back, what was kept for it goes in the order it was said - once, and
/// then nothing more.
#[test]
fn a_box_that_comes_back_is_sent_the_lines_kept_for_it_in_order() {
    let a = a_box_with_an_away_peer("away-ship");
    let sender = a.seat("s-a1");
    let said = [
        "first: the queue is clear",
        "second: the gate is running",
        "third: it is green",
    ];
    for (n, text) in said.iter().enumerate() {
        match sender.dm(&format!("ship-{n}"), "lab2/s-b1", text) {
            Response::Said { .. } => {}
            other => panic!("line {n} was refused: {other:?}"),
        }
    }
    assert_eq!(a.server.held_away(), vec![("lab2".to_string(), 3)]);

    // The box dials in again: the link comes up and what was kept goes over it.
    let mut back = FakeBox::up(a.peer.addr(), "lab2", &Cookie::of(COOKIE));
    wait_until("the box that came back to link", || a.peer.alive("lab2"));
    let mut got: Vec<letibot_room::Message> = Vec::new();
    while got.len() < said.len() {
        let line = back
            .next_message(10_000)
            .unwrap_or_else(|| panic!("the queue stopped after {}: {got:?}", got.len()));
        got.push(line);
    }
    let texts: Vec<&str> = got.iter().map(|m| m.text.as_str()).collect();
    assert_eq!(texts, said, "the queue crosses in the order it was said");
    for line in &got {
        assert_eq!(line.to.as_deref(), Some("lab2/s-b1"));
        assert_eq!(
            line.author, "lab1/s-a1",
            "the author is the id it was sent from"
        );
    }
    assert!(
        back.next_message(300).is_none(),
        "a line kept for the box was sent twice"
    );
    wait_until("the acked lines to leave the owed queue", || {
        a.server.held_away().is_empty()
    });
}

/// A line whose file this box no longer holds still crosses, and says in its own words what did
/// not travel: a reader is never shown a message that silently lost its picture.
#[test]
fn a_blob_this_box_lost_is_named_in_the_line_rather_than_dropped_silently() {
    let a = a_box_with_an_away_peer("away-lost-blob");
    let sender = a.seat("s-a1");
    let png = b"\x89PNG\r\n\x1a\nlost bytes";
    let blob = match sender.call(Request::PutBlob {
        upload: "lost".into(),
        name: "shot.png".into(),
        mime: "image/png".into(),
        part: 0,
        last: true,
        data: letibot_room::blob::encode_base64(png),
    }) {
        Response::Blob {
            attachment: Some(blob),
        } => blob,
        other => panic!("the upload did not finish: {other:?}"),
    };
    match sender.call(Request::Dm {
        id: "lost-1".into(),
        to: "lab2/s-b1".into(),
        text: format!("look ![shot.png](blob:{})", blob.id),
        thread: None,
        attachments: vec![blob.id.clone()],
    }) {
        Response::Said { .. } => {}
        other => panic!("the dm was refused: {other:?}"),
    }
    assert_eq!(a.server.held_away(), vec![("lab2".to_string(), 1)]);
    // The store loses the bytes before the link comes back.
    let stored = a
        .dir
        .join("room.sock")
        .with_extension("blobs")
        .join(&blob.id);
    std::fs::remove_file(&stored).expect("the blob file to remove");

    let mut back = FakeBox::up(a.peer.addr(), "lab2", &Cookie::of(COOKIE));
    wait_until("the box that came back to link", || a.peer.alive("lab2"));
    let line = back.next_message(10_000).expect("the held line");
    assert!(line.attachments.is_empty(), "no bytes, no attachment");
    assert!(
        line.text.contains("shot.png") && line.text.contains("did not cross"),
        "the line says the picture did not travel: {:?}",
        line.text
    );
}

/// The queue is bounded: past the bound the OLDEST goes, stated on the log, so a box that is away
/// for a week does not grow this one's heap without end.
#[test]
fn an_away_boxs_queue_drops_the_oldest_past_its_bound() {
    let a = a_box_with_an_away_peer("away-bound");
    a.server.with_held(2);
    let sender = a.seat("s-a1");
    for n in 0..4 {
        match sender.dm(&format!("bound-{n}"), "lab2/s-b1", &format!("line {n}")) {
            Response::Said { .. } => {}
            other => panic!("line {n} was refused: {other:?}"),
        }
    }
    assert_eq!(
        a.server.held_away(),
        vec![("lab2".to_string(), 2)],
        "the queue is the bound and no wider"
    );
    // What is left is the newest two, which is what a box that comes back is sent.
    let mut back = FakeBox::up(a.peer.addr(), "lab2", &Cookie::of(COOKIE));
    wait_until("the box that came back to link", || a.peer.alive("lab2"));
    let first = back.next_message(10_000).expect("the first held line");
    let second = back.next_message(10_000).expect("the second held line");
    assert_eq!(
        (first.text.as_str(), second.text.as_str()),
        ("line 2", "line 3")
    );
    // A relink may send an unacked line again; never one the bound dropped.
    while let Some(again) = back.next_message(300) {
        assert!(
            again.text == "line 2" || again.text == "line 3",
            "an overflowed line was sent too: {again:?}"
        );
    }
}

/// One box's coordinator in `dir`, with a chat store beside its socket and a peer on loopback: what
/// a RESTART of that box reads, and what a peer's announced seats must outlive.
fn a_box_in(dir: &std::path::Path, host: &str) -> (Server, Peer) {
    let server = Server::serve(&dir.join("room.sock"), Room::new()).expect("a room");
    server.with_seat_host(host);
    server.with_chat_store(&dir.join("room.chat"));
    let (peer, events) = Peer::open(
        PeerConfig::new(host, Cookie::of(COOKIE))
            .with_bind(IpAddr::V4(Ipv4Addr::LOCALHOST))
            .with_tick(Tick::new(60, 4))
            .without_announce(),
    )
    .expect("a peer");
    server.with_peer(peer.clone(), events);
    (server, peer)
}

/// The store is written before the mesh answers that this box holds a peer's seats. A far box's
/// list is kept by the coordinator's sink, which runs on the link's own thread as the frame
/// arrives, so a coordinator stopped in that window comes back knowing the seat rather than having
/// admitted one it forgot. The sink is parked inside the write here, which is what makes the
/// question answerable: the mesh is read while that thread is still in the sink.
#[test]
fn a_peers_seat_list_is_written_down_before_the_mesh_holds_it() {
    let (peer, _events) = Peer::open(
        PeerConfig::new("lab1", Cookie::of(COOKIE))
            .with_bind(IpAddr::V4(Ipv4Addr::LOCALHOST))
            .with_tick(Tick::new(60, 4))
            .without_announce(),
    )
    .expect("a peer");
    let (in_sink, sink_ran) = mpsc::channel();
    let (open, parked) = mpsc::channel::<()>();
    let parked = Mutex::new(parked);
    peer.on_seats(Arc::new(move |host: &str, seats: &[SeatProfile]| {
        let _ = in_sink.send((host.to_string(), seats.len()));
        // Held here until the test has read the mesh: the write this stands for is not over.
        let _ = parked.lock().unwrap_or_else(|e| e.into_inner()).recv();
    }));
    let mut far = FakeBox::up(peer.addr(), "lab2", &Cookie::of(COOKIE));
    wait_until("the far box to link", || peer.alive("lab2"));
    far.say(&letibot_room::peer::PeerFrame::Profiles {
        seats: vec![SeatProfile::new(
            "lab2/s-b1",
            &RepoIdentity::named(&an_identity("aaaa1111bbbb")),
            "main",
            "provider fixes",
        )],
    });
    let (host, seats) = sink_ran
        .recv_timeout(PATIENCE)
        .expect("the far box's list reached the sink");
    assert_eq!((host.as_str(), seats), ("lab2", 1));
    assert!(
        !peer.holds("lab2/s-b1"),
        "the mesh answered `held` before the list was written down"
    );
    open.send(()).expect("the sink may finish");
    wait_until("the mesh to hold the seat", || peer.holds("lab2/s-b1"));
    peer.stop();
}

/// A far box that announced one seat and then stopped answering, and a coordinator that restarted
/// after it did. The mesh that held the seat was in memory, so only the chat store can say who the
/// box's seats are - which is the case seen on lab2x1: mac1 linked for a few seconds and stopped.
#[test]
fn a_seat_announced_before_a_restart_is_still_held_with_its_box_away() {
    let dir = scratch("away-restart");
    let (first, first_peer) = a_box_in(&dir, "lab1");
    let mut far = FakeBox::up(first_peer.addr(), "lab2", &Cookie::of(COOKIE));
    wait_until("the far box to link", || first_peer.alive("lab2"));
    far.say(&letibot_room::peer::PeerFrame::Profiles {
        seats: vec![SeatProfile::new(
            "lab2/s-b1",
            &RepoIdentity::named(&an_identity("aaaa1111bbbb")),
            "main",
            "provider fixes",
        )],
    });
    wait_until("the far box's seat to arrive", || {
        first_peer.holds("lab2/s-b1")
    });
    // The mesh holds it first; the store, which is what the restart reads, a moment later.
    wait_until("the store to keep the far box's seat", || {
        first.remembers_seats_of("lab2")
    });
    drop(far);
    wait_until("the far box to go away", || !first_peer.alive("lab2"));
    first.stop();
    drop(first_peer);
    wait_until("the first coordinator to end", || first.connections() == 0);

    let (second, second_peer) = a_box_in(&dir, "lab1");
    assert!(
        second.mesh().is_empty(),
        "the restart kept a mesh in memory: {:?}",
        second.mesh()
    );
    let sender = seat(&second, "s-a1", A);
    match sender.dm("restart-1", "lab2/s-b1", "the queue is clear, land it") {
        Response::Said { message, .. } => assert_eq!(message.to.as_deref(), Some("s-b1@lab2")),
        other => panic!("a seat announced before the restart was refused: {other:?}"),
    }
    assert_eq!(
        second.held_away(),
        vec![("lab2".to_string(), 1)],
        "the line is kept for the box the restart has no link to"
    );
    // A box this one never heard of is an address it cannot ask about either, restart or not: the
    // line is kept for `lab3` too and crosses if that box ever appears. A restart and a box that is
    // simply down are one reading from here, which is what the lab2x1 sighting was.
    match sender.dm("restart-2", "lab3/s-c1", "for somebody who was never here") {
        Response::Said { message, .. } => assert_eq!(message.to.as_deref(), Some("lab3/s-c1")),
        other => panic!("a box this one cannot ask was refused: {other:?}"),
    }
    assert_eq!(
        second.held_away(),
        vec![("lab2".to_string(), 1), ("lab3".to_string(), 1)],
        "each box that is not answering has its own queue"
    );

    // The box comes back: what was kept for it goes over the link.
    let mut back = FakeBox::up(second_peer.addr(), "lab2", &Cookie::of(COOKIE));
    wait_until("the box that came back to link", || {
        second_peer.alive("lab2")
    });
    let line = back.next_message(10_000).expect("the held line");
    assert_eq!(line.text, "the queue is clear, land it");
    assert_eq!(
        line.author, "lab1/s-a1",
        "the author is the id it was sent from"
    );
    assert!(
        back.next_message(300).is_none(),
        "a held line was sent twice"
    );
    // Only the box that is still unreachable keeps a queue: `lab2`'s went, `lab3`'s waits for a box
    // that has never appeared, and it is dropped when it ages out rather than resent by mistake.
    wait_until("the acked line to leave the owed queue", || {
        second.held_away() == vec![("lab3".to_string(), 1)]
    });
    assert_eq!(
        second.held_away(),
        vec![("lab3".to_string(), 1)],
        "what went over the link is still queued, or a queue was emptied for nothing: {:?}",
        second.held_away()
    );
    second.stop();
    drop(second_peer);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A box's announcement is the whole truth about its seats: one it stops naming stops being an
/// addressee, so an id a closed session left behind is not a place to send lines for ever.
#[test]
fn a_seat_dropped_from_a_boxs_next_announcement_is_refused() {
    let a = Box::open("away-drop", "lab1", A);
    let identity = RepoIdentity::named(&an_identity("aaaa1111bbbb"));
    let seat_of = |id: &str| SeatProfile::new(id, &identity, "main", "provider fixes");
    let mut far = FakeBox::up(a.peer.addr(), "lab2", &Cookie::of(COOKIE));
    wait_until("the far box to link", || a.peer.alive("lab2"));
    far.say(&letibot_room::peer::PeerFrame::Profiles {
        seats: vec![seat_of("lab2/s-b1"), seat_of("lab2/s-b2")],
    });
    wait_until("both of the far box's seats to arrive", || {
        a.peer.holds("lab2/s-b1") && a.peer.holds("lab2/s-b2")
    });
    far.say(&letibot_room::peer::PeerFrame::Profiles {
        seats: vec![seat_of("lab2/s-b1")],
    });
    wait_until("the dropped seat to go", || !a.peer.holds("lab2/s-b2"));

    let sender = a.seat("s-a1");
    match sender.dm("drop-1", "lab2/s-b1", "still there?") {
        Response::Said { .. } => {}
        other => panic!("the seat the box still names was refused: {other:?}"),
    }
    // The line crossed live and the far box acked it, so nothing is owed for it.
    let line = far
        .next_message(10_000)
        .expect("the live line reached the box");
    assert_eq!(line.text, "still there?");
    match sender.dm("drop-2", "lab2/s-b2", "and you?") {
        Response::Refused {
            why: Refused::UnknownAddressee { name, .. },
            ..
        } => assert_eq!(name, "lab2/s-b2"),
        other => panic!("a seat the box stopped announcing was answered with {other:?}"),
    }
    wait_until("the acked live line to leave the owed queue", || {
        a.server.held_away().is_empty()
    });
}

impl Seated {
    fn ask(&self, id: &str, to: &str, question: &str) -> Response {
        self.call(Request::Ask {
            id: id.into(),
            room: String::new(),
            to: to.into(),
            path: String::new(),
            topic: String::new(),
            question: question.into(),
        })
    }

    fn asks(&self) -> (Vec<AskView>, Vec<AskView>) {
        match self.call(Request::Asks) {
            Response::Asks { by_me, of_me } => (by_me, of_me),
            other => panic!("expected the asks: {other:?}"),
        }
    }
}

/// Both boxes, both seats, and the ask of `lab2/s-b1` by `lab1/s-a1` as each box holds it.
struct AskedAcross {
    _a: Box,
    _b: Box,
    asker: Seated,
    target: Seated,
    mine: AskView,
    theirs: AskView,
}

fn ask_across(tag: &str) -> AskedAcross {
    let (a, b) = two_boxes(tag, "id-a", "id-b", (false, false));
    let asker = a.seat("s-a1");
    let target = b.seat("s-b1");
    let mine = match asker.ask("q1", "lab2/s-b1", "which port?") {
        Response::Asked { ask, .. } => ask,
        other => panic!("an ask of another box's seat was refused: {other:?}"),
    };
    assert_eq!(mine.target, "lab2/s-b1");
    assert!(mine.open(), "{mine:?}");
    // The link is up, so the far seat is not gone: no stale copy here may escalate it.
    assert_eq!(mine.gone_since_ms, None, "{mine:?}");
    assert!(!mine.escalated && mine.cannot.is_empty(), "{mine:?}");
    let mut theirs = None;
    wait_until("the ask to be held on the target's box", || {
        theirs = target.asks().1.into_iter().find(|a| a.open());
        theirs.is_some()
    });
    let theirs = theirs.expect("the target's copy");
    assert_eq!(theirs.asker, "lab1/s-a1");
    assert_eq!(theirs.target, "s-b1");
    assert_eq!(theirs.question, "which port?");
    assert_eq!(theirs.room, letibot_room::HOST_ROOM);
    assert_eq!(theirs.origin, Some(mine.seq));
    let pushed = target.pushed(1_000);
    assert!(
        pushed
            .iter()
            .any(|m| m.seq == theirs.seq && m.text == "which port?"),
        "the target was not pushed the question: {pushed:?}"
    );
    AskedAcross {
        _a: a,
        _b: b,
        asker,
        target,
        mine,
        theirs,
    }
}

/// The asker's view of its one ask, once it is no longer open.
fn settled_mine(asker: &Seated) -> AskView {
    let mut got = None;
    wait_until("the settle to reach the asker's box", || {
        got = asker.asks().0.into_iter().find(|a| !a.open());
        got.is_some()
    });
    got.expect("a settled ask")
}

#[test]
fn an_ask_of_another_boxs_seat_is_held_there_and_its_answer_settles_it_here() {
    let x = ask_across("ask-answer");
    match x.target.call(Request::Reply {
        id: "r1".into(),
        ask: x.theirs.seq,
        text: "5433".into(),
    }) {
        Response::Asked { ask, .. } => assert!(!ask.open(), "{ask:?}"),
        other => panic!("the target could not answer: {other:?}"),
    }
    let settled = settled_mine(&x.asker);
    assert_eq!(settled.seq, x.mine.seq);
    assert!(
        matches!(&settled.state, AskState::Answered { text, .. } if text == "5433"),
        "{settled:?}"
    );
    let pushed = x.asker.pushed(1_000);
    assert!(
        pushed.iter().any(|m| m.thread == Some(x.mine.seq)
            && m.author == "s-b1@lab2"
            && m.text.contains("5433")),
        "the asker was not told the answer: {pushed:?}"
    );
}

#[test]
fn a_decline_on_the_targets_box_settles_the_ask_on_the_askers() {
    let x = ask_across("ask-decline");
    match x.target.call(Request::Decline {
        id: "d1".into(),
        ask: x.theirs.seq,
        text: "not mine".into(),
    }) {
        Response::Asked { .. } => {}
        other => panic!("the target could not decline: {other:?}"),
    }
    let settled = settled_mine(&x.asker);
    assert!(
        matches!(&settled.state, AskState::Declined { text, .. } if text == "not mine"),
        "{settled:?}"
    );
}

#[test]
fn a_withdraw_by_the_asker_ends_the_targets_copy() {
    let x = ask_across("ask-withdraw");
    match x.asker.call(Request::Withdraw {
        id: "w1".into(),
        ask: x.mine.seq,
    }) {
        Response::Asked { ask, .. } => assert!(!ask.open(), "{ask:?}"),
        other => panic!("the asker could not withdraw: {other:?}"),
    }
    let mut got = None;
    wait_until("the withdraw to reach the target's box", || {
        got = x
            .target
            .asks()
            .1
            .into_iter()
            .find(|a| a.seq == x.theirs.seq && !a.open());
        got.is_some()
    });
    let got = got.expect("the target's settled copy");
    assert!(
        matches!(&got.state, AskState::Withdrawn { by, .. } if by == "lab1/s-a1"),
        "{got:?}"
    );
    // A settled copy takes no late answer.
    assert!(matches!(
        x.target.call(Request::Reply {
            id: "late".into(),
            ask: x.theirs.seq,
            text: "5433".into(),
        }),
        Response::Refused {
            why: Refused::AskSettled { .. },
            ..
        }
    ));
}

#[test]
fn a_target_deleted_on_its_box_ends_the_ask_down_on_the_askers() {
    let x = ask_across("ask-down");
    match x.target.call(Request::Retire {
        id: "bye".into(),
        session: "s-b1".into(),
    }) {
        Response::Asks { .. } => {}
        other => panic!("the target could not retire: {other:?}"),
    }
    let settled = settled_mine(&x.asker);
    assert!(
        matches!(settled.state, AskState::Down { .. }),
        "{settled:?}"
    );
}

/// An ask of a seat on an away box is kept for that box, and its liveness is the LINK's: escalated
/// past the grace because the box is unreachable, never because no connection here is that seat.
#[test]
fn an_ask_of_a_seat_on_an_away_box_is_kept_and_escalates_on_the_link() {
    let a = a_box_with_an_away_peer("ask-away");
    a.server.with_ask_grace(0);
    let asker = a.seat("s-a1");
    let mine = match asker.ask("q1", "lab2/s-b1", "which port?") {
        Response::Asked { ask, .. } => ask,
        other => panic!("an ask of an away box's seat was refused: {other:?}"),
    };
    assert!(mine.gone_since_ms.is_some(), "{mine:?}");
    assert!(mine.escalated, "{mine:?}");
    assert!(
        mine.cannot.is_empty(),
        "nothing here knows the far seat's state: {mine:?}"
    );
    assert_eq!(
        a.server.held_away(),
        vec![("lab2".to_string(), 1)],
        "the ask is kept for the box that is away"
    );
}

/// Two linked boxes, each announcing what its own `seat_rows` say: `lab1` has the session `s-a1` in
/// project A, `lab2` the bridge `cc@dead` at `lab2/cc-a2` in project B. The name is what a person
/// writes and the id is what a message goes by, which is the whole of what a `to` has to bridge.
fn a_bridge_across_the_lan(tag: &str) -> (Box, Box, Seated, Seated) {
    let identity = an_identity("555566667777");
    let a = Box::open(&format!("{tag}-a"), "lab1", A);
    let b = Box::open(&format!("{tag}-b"), "lab2", B);
    a.project_identity(&identity, true);
    b.project_identity(&identity, true);
    let sender = a.seat("s-a1");
    let target = bridge(&b.server, "cc@dead", "lab2/cc-a2", B);
    a.announces(&identity);
    b.announces(&identity);
    a.peer.connect_at(b.peer.addr());
    a.wait_link("lab2");
    b.wait_link("lab1");
    wait_until("lab2's bridge to be in this box's roster", || {
        a.peer.holds("lab2/cc-a2")
    });
    (a, b, sender, target)
}

/// The sighting (mac1 #4468): from the Mac, a dm to `cc@dead` - a bridge of the box next to it - was
/// refused as an unknown addressee, though the box had announced that seat. A bare name resolves
/// through the link's own roster, to the id that box minted.
#[test]
fn a_dm_to_a_linked_boxes_bridge_by_its_handle_reaches_it() {
    let (_a, _b, sender, target) = a_bridge_across_the_lan("name-bare");
    match sender.dm("name-1", "cc@dead", "the queue is clear, land it") {
        Response::Said { message, .. } => assert_eq!(
            message.to.as_deref(),
            Some("dead@lab2"),
            "the name resolves to the far box's seat and prints its handle"
        ),
        other => panic!("a dm to a linked box's bridge was refused: {other:?}"),
    }
    let pushed = target.pushed(3_000);
    let got = pushed
        .iter()
        .find(|m| m.text.contains("the queue is clear"))
        .unwrap_or_else(|| panic!("the far bridge was pushed nothing: {pushed:?}"));
    assert_eq!(
        got.to.as_deref(),
        Some("dead@lab2"),
        "it is addressed here by the one printed handle"
    );
    assert!(matches!(
        sender.dm("name-also", "lab2/cc@dead", "and once more, boxed"),
        Response::Said { .. }
    ));
}

/// The same seat named with the box it is on: `<box>/<handle>` always names that box's seat, and is
/// the spelling a person uses when the bare name fits more than one.
#[test]
fn a_dm_to_a_linked_boxes_bridge_by_box_and_handle_reaches_it() {
    let (_a, _b, sender, target) = a_bridge_across_the_lan("name-boxed");
    match sender.dm("name-2", "lab2/cc@dead", "written with the box on it") {
        Response::Said { message, .. } => assert_eq!(message.to.as_deref(), Some("dead@lab2")),
        other => panic!("`lab2/cc@dead` named nobody: {other:?}"),
    }
    let pushed = target.pushed(3_000);
    assert!(
        pushed
            .iter()
            .any(|m| m.text.contains("written with the box on it")),
        "the far seat was pushed nothing: {pushed:?}"
    );
}

/// A bare name is looked for here AND on every linked box, so a name two seats answer to is two
/// addresses: neither is guessed, and the refusal names both - exactly what two of this box's own
/// seats make of one handle.
#[test]
fn a_handle_two_boxes_answer_to_is_refused_with_both_ids() {
    let (a, _b, sender, _target) = a_bridge_across_the_lan("name-both");
    // The same handle at a seat of this box: one name, two seats, and one of them is not nearer.
    let _mine = bridge(&a.server, "cc@dead", "lab1/cc-a1", A);
    match sender.dm("name-3", "cc@dead", "which of you?") {
        Response::Refused {
            why: Refused::Ambiguous {
                name, candidates, ..
            },
            ..
        } => {
            assert_eq!(name, "cc@dead");
            assert_eq!(
                candidates,
                vec!["lab1/cc-a1".to_string(), "lab2/cc-a2".to_string()],
                "both ids, and nothing guessed between them"
            );
        }
        other => panic!("a handle two boxes answer to named one of them: {other:?}"),
    }
    // Each is still reached by the address that is unambiguous.
    assert!(matches!(
        sender.dm("name-here", "lab1/cc-a1", "you then"),
        Response::Said { .. }
    ));
    assert!(matches!(
        sender.dm("name-there", "lab2/cc-a2", "and you"),
        Response::Said { .. }
    ));
}

/// A box that is linked and answering has said what its seats are, so a name it did not announce is
/// nobody: the roster is what a name is resolved against, and a stranger is not held for a box that
/// could have answered.
#[test]
fn a_name_a_linked_box_did_not_announce_is_refused() {
    let (a, _b, sender, _target) = a_bridge_across_the_lan("name-stranger");
    for (n, to) in ["cc@stranger", "lab2/cc@stranger", "lab2/cc@dead:other"]
        .into_iter()
        .enumerate()
    {
        match sender.dm(&format!("name-stranger-{n}"), to, "anybody there?") {
            Response::Refused {
                why: Refused::UnknownAddressee { name, .. },
                ..
            } => assert_eq!(name, to, "the refusal quotes what was written"),
            other => panic!("`{to}` was answered with {other:?}"),
        }
    }
    assert!(
        a.server.held_away().is_empty(),
        "a name nobody answers to was held: {:?}",
        a.server.held_away()
    );
}

/// Two boxes linked with one far seat under a nick: every roster form of that seat reaches it
/// and wakes it, and the seat id works as `to` in a room as a dm does.
#[test]
fn every_roster_form_of_a_far_seat_reaches_and_wakes_it() {
    let identity = an_identity("8888eeee9999");
    let (a, b) = two_boxes("roster-forms", &identity, &identity, (true, true));
    let sender = a.seat("s-a1");
    let target = b.seat("s-b1");
    b.publishes(
        SeatProfile::new(
            "lab2/s-b1",
            &RepoIdentity::named(&identity),
            "main",
            "the gate",
        )
        .with_nick("arangodb-claude")
        .with_handle("arangodb-claude"),
    );
    wait_until("the far seat's nick to be announced", || {
        a.peer.seat("lab2/s-b1").map(|s| s.nick).as_deref() == Some("arangodb-claude")
    });
    let roster = a.server.roster_rows(HOST_ROOM);
    let row = roster
        .iter()
        .find(|r| r.seat_id == "lab2/s-b1")
        .unwrap_or_else(|| panic!("no far roster row: {roster:?}"));
    assert_eq!(row.name, "arangodb-claude@lab2");
    let wait_named = |needle: &str| -> bool {
        let deadline = Instant::now() + Duration::from_secs(10);
        while let Some(left) = deadline.checked_duration_since(Instant::now()) {
            match target.heard.recv_timeout(left) {
                Ok((m, names)) if m.text.contains(needle) => return names,
                Ok(_) => continue,
                Err(_) => break,
            }
        }
        panic!("`{needle}` never reached the far seat");
    };
    for (i, to) in ["arangodb-claude@lab2", "lab2/arangodb-claude", "lab2/s-b1"]
        .iter()
        .enumerate()
    {
        let text = format!("to-form-{i}");
        match sender.call(Request::Say {
            id: format!("t{i}"),
            room: HOST_ROOM.into(),
            text: text.clone(),
            to: Some((*to).into()),
            thread: None,
            refs: Vec::new(),
            attachments: Vec::new(),
            kind: Default::default(),
        }) {
            Response::Said { message, .. } => {
                assert_eq!(
                    message.to.as_deref(),
                    Some("arangodb-claude@lab2"),
                    "`{to}`"
                )
            }
            other => panic!("`{to}` was refused: {other:?}"),
        }
        assert!(wait_named(&text), "`{to}` did not wake the far seat");
    }
    for (i, form) in ["arangodb-claude@lab2", "lab2/s-b1", "lab2/arangodb-claude"]
        .iter()
        .enumerate()
    {
        let mark = format!("mention-form-{i}");
        match sender.call(Request::Say {
            id: format!("m{i}"),
            room: HOST_ROOM.into(),
            text: format!("@{form} {mark}"),
            to: None,
            thread: None,
            refs: Vec::new(),
            attachments: Vec::new(),
            kind: Default::default(),
        }) {
            Response::Said { woke, .. } => assert!(
                woke.iter().any(|w| w == "arangodb-claude@lab2"),
                "`@{form}` woke nobody: {woke:?}"
            ),
            other => panic!("mention `@{form}` was refused: {other:?}"),
        }
        assert!(wait_named(&mark), "`@{form}` woke nobody");
    }
}

/// `who` lists a live seat on a linked box by default, a Claude Code bridge among them.
#[test]
fn who_lists_a_remote_session_and_its_bridge() {
    let identity = an_identity("1234abcd5678");
    let (a, b) = two_boxes("who-remote", &identity, &identity, (true, true));
    let sender = a.seat("s-a1");
    let _target = b.seat("s-b1");
    let _bridge = bridge(&b.server, "cc@other", "lab2/cc-a2", B);
    b.peer.publish(vec![
        SeatProfile::new(
            "lab2/s-b1",
            &RepoIdentity::named(&identity),
            "main",
            "provider fixes",
        ),
        SeatProfile::new(
            "lab2/cc-a2",
            &RepoIdentity::named(&identity),
            "main",
            "the bridge",
        )
        .with_handle("cc@dead"),
    ]);
    wait_until("the far seats to be announced", || {
        a.peer.holds("lab2/cc-a2") && a.peer.holds("lab2/s-b1")
    });
    let live = match sender.call(Request::Who { all: false }) {
        Response::Who { rows, .. } => rows,
        other => panic!("who: {other:?}"),
    };
    let names: Vec<&str> = live.iter().map(|r| r.name.as_str()).collect();
    assert!(names.contains(&"s-b1@lab2"), "{names:?}");
    assert!(names.contains(&"dead@lab2"), "{names:?}");
    let all = match sender.call(Request::Who { all: true }) {
        Response::Who { rows, .. } => rows,
        other => panic!("who all: {other:?}"),
    };
    let all_names: Vec<&str> = all.iter().map(|r| r.name.as_str()).collect();
    assert!(all_names.contains(&"dead@lab2"), "{all_names:?}");
}

/// A linked box's roster row carries the project key its own box sent, not the key of the room
/// here that the repository match puts it in: the two differ whenever the boxes check the
/// repository out at different paths.
#[test]
fn a_linked_seats_roster_row_carries_the_project_its_own_box_sent() {
    let identity = an_identity("7c7c6b6b5a5a");
    let (a, b) = two_boxes("who-project", &identity, &identity, (true, true));
    let sender = a.seat("s-a1");
    let _target = b.seat("s-b1");
    b.publishes(
        SeatProfile::new(
            "lab2/s-b1",
            &RepoIdentity::named(&identity),
            "main",
            "provider fixes",
        )
        .with_project(B),
    );
    wait_until("the far seat's project key to be announced", || {
        a.peer.seat("lab2/s-b1").is_some_and(|s| s.project == B)
    });
    let who = match sender.call(Request::Who { all: true }) {
        Response::Who { rows, .. } => rows,
        other => panic!("who: {other:?}"),
    };
    let row = who
        .iter()
        .find(|r| r.id == "lab2/s-b1")
        .unwrap_or_else(|| panic!("the far seat is in who: {who:?}"));
    assert_eq!(
        row.project, B,
        "its own box's key, not the room here's: {row:?}"
    );
    // The repository match still holds it in this box's project room for that repository.
    let roster = a.server.roster_rows(&letibot_room::chat::project_room(A));
    assert!(roster.iter().any(|r| r.id == "lab2/s-b1"), "{roster:?}");
}

/// A box older than the project field sends none: the repository match is what places its seat,
/// as it did before the field existed.
#[test]
fn a_linked_seat_whose_box_sent_no_project_falls_back_to_the_repository_match() {
    let identity = an_identity("6d6d5c5c4b4b");
    let (a, b) = two_boxes("who-project-old", &identity, &identity, (true, true));
    let sender = a.seat("s-a1");
    let _target = b.seat("s-b1");
    wait_until("the far seat to be announced", || a.peer.holds("lab2/s-b1"));
    let who = match sender.call(Request::Who { all: true }) {
        Response::Who { rows, .. } => rows,
        other => panic!("who: {other:?}"),
    };
    let row = who
        .iter()
        .find(|r| r.id == "lab2/s-b1")
        .unwrap_or_else(|| panic!("the far seat is in who: {who:?}"));
    assert_eq!(row.project, A, "the repository match stands in: {row:?}");
}

/// A seat's facts cross the peer link with its profile: the far box's roster draws the doing line
/// and the state the seat's own box derived, not an unknown sentence.
#[test]
fn a_seats_facts_cross_the_link_and_show_on_the_far_roster() {
    let identity = an_identity("9a9a8b8b7c7c");
    let (a, b) = two_boxes("seat-facts", &identity, &identity, (true, true));
    let sender = a.seat("s-a1");
    let far = b.seat("s-b1");
    let now = letibot_metrics::now_ms();
    far.call(Request::Seat {
        facts: letibot_room::seat::SeatFacts {
            turn_since_ms: Some(now - 5_000),
            working: letibot_room::seat::WorkingOn {
                row: "provider fixes".into(),
                repo: "letibot".into(),
                branch: "main".into(),
                ..Default::default()
            },
            ..Default::default()
        },
        root: String::new(),
    });
    b.announces(&identity);
    wait_until("the far seat's facts to arrive", || {
        a.peer
            .seat("lab2/s-b1")
            .is_some_and(|s| s.facts.as_ref().is_some_and(|f| !f.doing.is_empty()))
    });
    let who = match sender.call(Request::Who { all: true }) {
        Response::Who { rows, .. } => rows,
        other => panic!("who: {other:?}"),
    };
    let row = who
        .iter()
        .find(|r| r.id == "lab2/s-b1")
        .unwrap_or_else(|| panic!("the far seat is in who: {who:?}"));
    assert_eq!(row.doing, "on \"provider fixes\" · letibot@main");
    let view = row.seat.as_ref().expect("a remote seat has a view");
    assert!(
        matches!(view.state, letibot_room::SeatState::InTurn { .. }),
        "{view:?}"
    );
    assert!(view.says.starts_with("in turn "), "{}", view.says);
    assert_eq!(view.doing, row.doing);
}

/// A peer of the older build forwards no facts: its seat's announced task and branch are what the
/// roster shows, never an "unknown: its daemon reports no facts" line.
#[test]
fn an_older_peers_seat_shows_its_announced_task_and_branch() {
    let identity = an_identity("1b1b2c2c3d3d");
    let a = Box::open("old-facts", "lab1", A);
    a.project_identity(&identity, true);
    let sender = a.seat("s-a1");
    let mut far = FakeBox::up(a.peer.addr(), "lab2", &Cookie::of(COOKIE));
    wait_until("the far box to link", || a.peer.alive("lab2"));
    far.say(&letibot_room::peer::PeerFrame::Profiles {
        seats: vec![SeatProfile::new(
            "lab2/s-b1",
            &RepoIdentity::named(&identity),
            "main",
            "provider fixes",
        )],
    });
    wait_until("the far seat to arrive", || a.peer.holds("lab2/s-b1"));
    let view = a
        .server
        .seat_view("lab2/s-b1", true, letibot_metrics::now_ms());
    assert!(
        view.doing.is_empty(),
        "no forwarded facts leaves doing empty: {:?}",
        view.doing
    );
    let who = match sender.call(Request::Who { all: true }) {
        Response::Who { rows, .. } => rows,
        other => panic!("who: {other:?}"),
    };
    let row = who
        .iter()
        .find(|r| r.id == "lab2/s-b1")
        .unwrap_or_else(|| panic!("the far seat is in who: {who:?}"));
    assert_eq!(row.doing, "provider fixes · letibot@main");
    assert!(!row.doing.contains("unknown"), "{}", row.doing);
}

/// An unknown `@mention` still posts, and the result names it with the closest roster name. A
/// wrong box still offers the same nick on the right one.
#[test]
fn an_unknown_mention_is_named_in_the_result_with_the_nearest_roster_name() {
    let identity = an_identity("7777dddd6666");
    let (a, b) = two_boxes("unknown-mention", &identity, &identity, (true, true));
    let sender = a.seat("s-a1");
    let _target = b.seat("s-b1");
    b.publishes(
        SeatProfile::new(
            "lab2/s-b1",
            &RepoIdentity::named(&identity),
            "main",
            "the gate",
        )
        .with_nick("arangodb-claude")
        .with_handle("arangodb-claude"),
    );
    wait_until("the far seat's nick to be announced", || {
        a.peer.seat("lab2/s-b1").map(|s| s.nick).as_deref() == Some("arangodb-claude")
    });
    match sender.call(Request::Say {
        id: "u1".into(),
        room: HOST_ROOM.into(),
        text: "@arangodb-claud@lab2 anyone?".into(),
        to: None,
        thread: None,
        refs: Vec::new(),
        attachments: Vec::new(),
        kind: Default::default(),
    }) {
        Response::Said { missed, .. } => {
            assert_eq!(missed.len(), 1, "{missed:?}");
            assert_eq!(missed[0].name, "arangodb-claud@lab2");
            assert!(
                missed[0]
                    .nearest
                    .iter()
                    .any(|k| k == "arangodb-claude@lab2"),
                "the same nick on another box is suggested: {:?}",
                missed[0].nearest
            );
            let sentence = letibot_room::missed_sentence(&missed);
            assert!(sentence.contains("@arangodb-claud@lab2 reached nobody"));
            assert!(!sentence.contains("typo"), "{sentence}");
        }
        other => panic!("an unknown mention did not post: {other:?}"),
    }
    match sender.call(Request::Say {
        id: "u2".into(),
        room: HOST_ROOM.into(),
        text: "@arangodb-claude@lab9 anyone?".into(),
        to: None,
        thread: None,
        refs: Vec::new(),
        attachments: Vec::new(),
        kind: Default::default(),
    }) {
        Response::Said { missed, .. } => assert!(
            missed[0]
                .nearest
                .iter()
                .any(|k| k == "arangodb-claude@lab2"),
            "the same nick on another box is suggested: {missed:?}"
        ),
        other => panic!("a wrong box did not post: {other:?}"),
    }
}

/// A picture sent to a seat on the other box crosses the link as bytes: the far box stores
/// them under the same content hash and files the message WITH its attachment, so a reader
/// there opens the very bytes the sender had.
#[test]
fn a_picture_crosses_a_link_and_lands_in_the_far_blob_store() {
    let identity = an_identity("6666cccc5555");
    let (a, b) = two_boxes("picture-crosses", &identity, &identity, (true, true));
    let sender = a.seat("s-a1");
    let target = b.seat("s-b1");
    b.publishes(
        SeatProfile::new(
            "lab2/s-b1",
            &RepoIdentity::named(&identity),
            "main",
            "the gate",
        )
        .with_nick("arangodb-claude")
        .with_handle("arangodb-claude"),
    );
    wait_until("the far seat to be announced", || {
        a.peer.seat("lab2/s-b1").is_some()
    });

    // A real PNG header plus enough bytes to be a picture and to need several link chunks.
    let mut png: Vec<u8> =
        b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDR\x00\x00\x00\x02\x00\x00\x00\x02\x08\x06\x00\x00\x00"
            .to_vec();
    png.extend((0..150_000u32).map(|n| (n % 251) as u8));
    let blob = match sender.call(Request::PutBlob {
        upload: "r605".into(),
        name: "shot.png".into(),
        mime: "image/png".into(),
        part: 0,
        last: true,
        data: letibot_room::blob::encode_base64(&png),
    }) {
        Response::Blob {
            attachment: Some(blob),
        } => blob,
        other => panic!("the upload did not finish: {other:?}"),
    };
    assert_eq!(blob.bytes, png.len() as u64);

    match sender.call(Request::Say {
        id: "pic1".into(),
        room: HOST_ROOM.into(),
        text: format!("look ![shot.png](blob:{})", blob.id),
        to: Some("lab2/s-b1".into()),
        thread: None,
        refs: Vec::new(),
        attachments: vec![blob.id.clone()],
        kind: Default::default(),
    }) {
        Response::Said { message, .. } => assert_eq!(message.attachments, vec![blob.clone()]),
        other => panic!("the say with a picture was refused: {other:?}"),
    }

    let pushed = target.pushed(5_000);
    let arrived = pushed
        .iter()
        .find(|m| m.text.contains("look"))
        .unwrap_or_else(|| panic!("the far seat was pushed nothing: {pushed:?}"));
    assert_eq!(
        arrived.attachments,
        vec![blob.clone()],
        "the far message keeps its attachment"
    );
    let stored = b
        .dir
        .join("room.sock")
        .with_extension("blobs")
        .join(&blob.id);
    assert_eq!(
        std::fs::read(&stored).unwrap_or_else(|e| panic!("{}: {e}", stored.display())),
        png,
        "the far box stored the very bytes under the same hash"
    );
    let read = target.call(Request::Read {
        room: letibot_room::DM_ROOM.into(),
        since: 0,
        last: Some(10),
        thread: None,
        before: None,
    });
    let Response::History(history) = read else {
        panic!("a read answered something else: {read:?}");
    };
    let row = history
        .rows
        .iter()
        .find(|m| m.text.contains("look"))
        .expect("the line is in the far box's history");
    assert_eq!(
        row.attachments,
        vec![blob],
        "a read on the far box names it"
    );
}

/// `room_say room=host to=<far id>` reaches the far seat like a dm does, and never calls the id a
/// typo.
#[test]
fn a_host_room_say_to_a_far_seat_id_reaches_it() {
    let identity = an_identity("6666cccc5555");
    let (a, b) = two_boxes("host-to-far", &identity, &identity, (true, true));
    let sender = a.seat("s-a1");
    let target = b.seat("s-b1");
    b.publishes(
        SeatProfile::new(
            "lab2/s-b1",
            &RepoIdentity::named(&identity),
            "main",
            "the gate",
        )
        .with_nick("arangodb-claude")
        .with_handle("arangodb-claude"),
    );
    wait_until("the far seat's nick to be announced", || {
        a.peer.seat("lab2/s-b1").map(|s| s.nick).as_deref() == Some("arangodb-claude")
    });
    match sender.call(Request::Say {
        id: "h1".into(),
        room: HOST_ROOM.into(),
        text: "host-say-to-remote".into(),
        to: Some("lab2/s-b1".into()),
        thread: None,
        refs: Vec::new(),
        attachments: Vec::new(),
        kind: Default::default(),
    }) {
        Response::Said { message, .. } => {
            assert_eq!(message.to.as_deref(), Some("arangodb-claude@lab2"));
        }
        other => panic!("say room=host to a far seat id was refused: {other:?}"),
    }
    let pushed = target.pushed(5_000);
    assert!(
        pushed.iter().any(|m| m.text.contains("host-say-to-remote")),
        "the far seat was pushed nothing: {pushed:?}"
    );

    // The same with a bridge's full seat id, as the roster prints it.
    let cc_id = "lab2/cc-9cde12d7-41ec-4898-9e21-d116bdb14d95";
    let bridge_target = bridge(&b.server, "arangodb-claude", cc_id, B);
    b.publishes(
        SeatProfile::new(cc_id, &RepoIdentity::named(&identity), "main", "the gate")
            .with_nick("arangodb-claude")
            .with_handle("arangodb-claude"),
    );
    wait_until("the far bridge seat to be announced", || {
        a.peer.seat(cc_id).map(|s| s.nick).as_deref() == Some("arangodb-claude")
    });
    match sender.call(Request::Say {
        id: "h2".into(),
        room: HOST_ROOM.into(),
        text: "host-say-to-cc".into(),
        to: Some(cc_id.into()),
        thread: None,
        refs: Vec::new(),
        attachments: Vec::new(),
        kind: Default::default(),
    }) {
        Response::Said { message, .. } => {
            assert_eq!(message.to.as_deref(), Some("arangodb-claude@lab2"))
        }
        other => panic!("say room=host to a far bridge id was refused: {other:?}"),
    }
    let pushed = bridge_target.pushed(5_000);
    assert!(
        pushed.iter().any(|m| m.text.contains("host-say-to-cc")),
        "the far bridge was pushed nothing: {pushed:?}"
    );
}

/// A room that answers a verb must keep answering every other one: take the server's locks from
/// several directions at once - a peer's message naming a local seat, a local say with an
/// `@mention`, the rooms list, the roster, and `identity_at` - and fail on a deadline rather than
/// hang if one path holds a lock across a call that takes another, or takes one twice.
#[test]
fn concurrent_mention_rooms_roster_and_identity_paths_do_not_deadlock() {
    let identity = an_identity("dededededddd");
    let a = Box::open("no-deadlock", "lab1", A);
    a.project_identity(&identity, true);
    let a1 = a.seat("s-a1");
    let rooms = a.seat("s-rooms");
    let roster = a.seat("s-roster");
    let say = a.seat("s-say");
    let mut far = FakeBox::up(a.peer.addr(), "lab2", &Cookie::of(COOKIE));
    wait_until("the far box to link", || a.peer.alive("lab2"));
    far.say(&letibot_room::peer::PeerFrame::Profiles {
        seats: vec![
            SeatProfile::new(
                "lab2/s-b1",
                &RepoIdentity::named(&identity),
                "main",
                "provider fixes",
            )
            .with_nick("far-seat"),
        ],
    });
    wait_until("the far seat to arrive", || a.peer.holds("lab2/s-b1"));

    type Done = (String, Result<(), String>);
    let (tx, rx) = mpsc::channel::<Done>();
    let head_before = a.server.chat_head();

    // The peer's own thread: messages whose text names a seat of this box.
    {
        let tx = tx.clone();
        let server = a.server.clone();
        std::thread::spawn(move || {
            for n in 0..4u64 {
                let message = Message {
                    seq: 7_000 + n,
                    ts: 1_700_000_000_000 + n,
                    room: HOST_ROOM.to_string(),
                    author: "lab2/s-b1".to_string(),
                    kind: Seat::Session,
                    to: None,
                    thread: None,
                    fleet_id: None,
                    thread_fleet: None,
                    refs: Vec::new(),
                    attachments: Vec::new(),
                    text: format!("@lab1/s-a1 peer line {n}"),
                    via: Vec::new(),
                };
                far.say(&letibot_room::peer::PeerFrame::Message { message });
            }
            let deadline = Instant::now() + Duration::from_secs(15);
            let mut out = Ok(());
            while server.chat_head() < head_before + 4 {
                if Instant::now() >= deadline {
                    out = Err("the peer's lines never landed".to_string());
                    break;
                }
                std::thread::sleep(TICK);
            }
            let _ = tx.send(("peer-messages".to_string(), out));
        });
    }

    // The rooms list: this is the request that held the chat lock while reading the roster.
    {
        let tx = tx.clone();
        let client = rooms.client.clone();
        std::thread::spawn(move || {
            let mut out = Ok(());
            for _ in 0..20 {
                match client.request(&Request::Rooms) {
                    Ok(Response::Rooms { .. }) => {}
                    Ok(other) => {
                        out = Err(format!("rooms answered {other:?}"));
                        break;
                    }
                    Err(e) => {
                        out = Err(format!("rooms: {e}"));
                        break;
                    }
                }
            }
            let _ = tx.send(("rooms".to_string(), out));
        });
    }

    // The roster, which reads the announced seats and the chat store.
    {
        let tx = tx.clone();
        let client = roster.client.clone();
        std::thread::spawn(move || {
            let mut out = Ok(());
            for _ in 0..20 {
                match client.request(&Request::Roster {
                    room: HOST_ROOM.to_string(),
                }) {
                    Ok(Response::Roster { .. }) => {}
                    Ok(other) => {
                        out = Err(format!("roster answered {other:?}"));
                        break;
                    }
                    Err(e) => {
                        out = Err(format!("roster: {e}"));
                        break;
                    }
                }
            }
            let _ = tx.send(("roster".to_string(), out));
        });
    }

    // A local say mentioning the far seat.
    {
        let tx = tx.clone();
        let client = say.client.clone();
        std::thread::spawn(move || {
            let mut out = Ok(());
            for n in 0..4 {
                match client.request(&Request::Say {
                    id: format!("conc-{n}"),
                    room: HOST_ROOM.to_string(),
                    text: format!("@lab2/s-b1 check {n}"),
                    to: None,
                    thread: None,
                    refs: Vec::new(),
                    attachments: Vec::new(),
                    kind: Default::default(),
                }) {
                    Ok(Response::Said { .. }) => {}
                    Ok(other) => {
                        out = Err(format!("say {n} answered {other:?}"));
                        break;
                    }
                    Err(e) => {
                        out = Err(format!("say {n}: {e}"));
                        break;
                    }
                }
            }
            let _ = tx.send(("say".to_string(), out));
        });
    }

    // `identity_at` from two threads: it reads items, chat, rooms and the name.
    for n in 0..2 {
        let tx = tx.clone();
        let server = a.server.clone();
        std::thread::spawn(move || {
            let mut out = Ok(());
            for i in 0..300u64 {
                let text = server.identity_at(letibot_room::DEFAULT_PROJECT, 1_000_000 + i);
                if text.is_empty() {
                    out = Err("identity came back empty".to_string());
                    break;
                }
            }
            let _ = tx.send((format!("identity-{n}"), out));
        });
    }

    let names = [
        "peer-messages",
        "rooms",
        "roster",
        "say",
        "identity-0",
        "identity-1",
    ];
    let deadline = Instant::now() + Duration::from_secs(20);
    let mut done: Vec<String> = Vec::new();
    for _ in 0..names.len() {
        let left = deadline
            .checked_duration_since(Instant::now())
            .unwrap_or_else(|| panic!("the room stopped answering; done: {done:?}"));
        let (what, outcome) = rx
            .recv_timeout(left)
            .unwrap_or_else(|_| panic!("the room stopped answering; done: {done:?}"));
        if let Err(why) = outcome {
            panic!("`{what}` failed: {why}");
        }
        done.push(what);
    }
    let missing: Vec<&str> = names
        .iter()
        .filter(|n| !done.iter().any(|d| d == **n))
        .copied()
        .collect();
    assert!(missing.is_empty(), "paths that never finished: {missing:?}");
    drop(a1);
}

/// A public say that `@mentions` a seat on a box whose link is down is filed here and kept for
/// that box; the say returns at once and never waits on the link that is gone.
#[test]
fn a_say_mentioning_a_seat_on_a_down_link_does_not_block() {
    let a = a_box_with_an_away_peer("mention-away");
    let sender = a.seat("s-a1");
    let (tx, rx) = mpsc::channel::<Result<Message, String>>();
    std::thread::spawn(move || {
        let out = match sender.call(Request::Say {
            id: "mention-away-1".into(),
            room: HOST_ROOM.into(),
            text: "doorbell @lab2/s-b1 are you there".into(),
            to: None,
            thread: None,
            refs: Vec::new(),
            attachments: Vec::new(),
            kind: Default::default(),
        }) {
            Response::Said { message, .. } => Ok(message),
            other => Err(format!("the say was not said: {other:?}")),
        };
        let _ = tx.send(out);
    });
    let message = rx
        .recv_timeout(Duration::from_secs(15))
        .unwrap_or_else(|_| panic!("the say blocked on a box whose link is down"))
        .unwrap_or_else(|why| panic!("{why}"));
    assert!(
        message.text.contains("@s-b1@lab2"),
        "the mention names the seat by its printed handle (R606): {}",
        message.text
    );
    assert_eq!(
        a.server.held_away(),
        vec![("lab2".to_string(), 1)],
        "the line is kept for the box that is away"
    );
}
