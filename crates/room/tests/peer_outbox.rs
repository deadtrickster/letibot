//! The peer outbox is the held store: a line or mark sent live to a box that acks is written there
//! before it goes on the wire and removed when the far box acks it. A coordinator restart - orderly
//! or a kill -9 - therefore still owes it, and the next link ships it. The far side files a line
//! once by its request id.

use std::net::{IpAddr, Ipv4Addr};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use letibot_room::client::Client;
use letibot_room::peer::{Cookie, Peer, PeerConfig, PeerEvent, RepoIdentity, SeatProfile, Tick};
use letibot_room::server::Server;
use letibot_room::{Event, Message, Request, Response, Room, Seat, Speaker, room_name};

mod support;

use support::{PATIENCE, wait_until};

const COOKIE: &str = "a word only this LAN knows";

fn scratch(tag: &str) -> letibot_testenv::TempDir {
    letibot_testenv::TempDir::new(&format!("lb-outbox-{tag}"))
}

/// A tick that a loaded test box cannot miss: 60 ms, four misses plus two seconds of margin.
fn patient_tick() -> Tick {
    Tick::new(60, 36)
}

fn config(host: &str) -> PeerConfig {
    PeerConfig::new(host, Cookie::of(COOKIE))
        .with_bind(IpAddr::V4(Ipv4Addr::LOCALHOST))
        .with_tick(patient_tick())
        .without_announce()
}

/// A coordinator on `host` with its chat store in `dir`.
fn open(dir: &Path, host: &str) -> (Server, Peer) {
    let server = Server::serve(&dir.join(format!("{host}.sock")), Room::new()).expect("a room");
    server.with_seat_host(host);
    server.with_chat_store(&dir.join(format!("{host}.chat")));
    let (peer, events) = Peer::open(config(host)).expect("a peer");
    server.with_peer(peer.clone(), events);
    (server, peer)
}

fn publish_seat(peer: &Peer, host: &str, local: &str) {
    let identity = RepoIdentity::named("1111222233334444555566777788889999aaaabbbb");
    peer.publish(vec![SeatProfile::new(
        format!("{host}/{local}"),
        &identity,
        "main",
        "task",
    )]);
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
    fn dm(&self, id: &str, to: &str, text: &str) -> Response {
        self.client
            .request(&Request::Dm {
                id: id.into(),
                to: to.into(),
                text: text.into(),
                thread: None,
                attachments: Vec::new(),
            })
            .expect("an answer")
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
}

/// Wait for the far peer (no server, so it never acks) to be handed the line: the frame crossed
/// and is owed until the ack that will never come.
fn wait_for_message(events: &Receiver<PeerEvent>, text: &str) -> Message {
    let deadline = Instant::now() + PATIENCE;
    loop {
        let left = deadline
            .checked_duration_since(Instant::now())
            .expect("the live line never crossed");
        match events.recv_timeout(left) {
            Ok(PeerEvent::Message { message, .. }) if message.text == text => return *message,
            Ok(_) => {}
            Err(_) => panic!("the live line never crossed"),
        }
    }
}

/// The far box is only a peer: it acks the handshake and never answers a `Message`, so the line
/// stays unacked here. The coordinator then stops in an orderly way, and a new one on the same
/// store owes the line and ships it when the far box is back with a server that files it.
#[test]
fn an_unacked_live_line_survives_an_orderly_restart() {
    let dir = scratch("orderly");
    let (server, peer) = open(&dir, "lab1");
    let (far, far_events) = Peer::open(config("lab2")).expect("a far peer");
    publish_seat(&far, "lab2", "s-b1");
    peer.connect_at(far.addr());
    wait_until("the link and the far seat", || {
        peer.alive("lab2") && peer.holds("lab2/s-b1")
    });
    let sender = seat(&server, "s-a1");
    match sender.dm("live-1", "lab2/s-b1", "survive the restart") {
        Response::Said { .. } => {}
        other => panic!("the dm was refused: {other:?}"),
    }
    wait_for_message(&far_events, "survive the restart");
    assert_eq!(
        server.held_away(),
        vec![("lab2".to_string(), 1)],
        "the live unacked line is owed in the held store"
    );
    server.stop();
    peer.stop();
    drop(sender);
    far.stop();
    drop(far_events);

    let (server, peer) = open(&dir, "lab1");
    let (far, far_peer) = open(&dir, "lab2");
    let target = seat(&far, "s-b1");
    peer.connect_at(far_peer.addr());
    wait_until("the restarted boxes to link", || {
        peer.alive("lab2") && far_peer.alive("lab1")
    });
    let got = target.pushed(3_000);
    let told = got
        .iter()
        .filter(|m| m.text == "survive the restart")
        .count();
    assert_eq!(told, 1, "the owed line was delivered once: {got:?}");
    wait_until("the acked line to leave the owed queue", || {
        server.held_away().is_empty()
    });
    server.stop();
    peer.stop();
    far.stop();
    far_peer.stop();
}

/// The same line, but the first coordinator is killed with SIGKILL: no stop runs, and the held
/// store written before the wire still owes it to the next coordinator.
#[test]
fn an_unacked_live_line_survives_a_killed_coordinator() {
    let dir = scratch("crash");
    let marker = dir.join("sent");
    let exe = std::env::current_exe().expect("the test binary");
    let mut child = std::process::Command::new(exe)
        .arg("--exact")
        .arg("crash_child_sends_a_live_line")
        .arg("--ignored")
        .arg("--nocapture")
        .env("LETIBOT_ROOM_CRASH_DIR", dir.path())
        .env("LETIBOT_ROOM_CRASH_MARKER", &marker)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("the child coordinator");
    wait_until("the child coordinator to send the unacked line", || {
        marker.exists()
    });
    child.kill().expect("kill -9");
    let status = child.wait().expect("the child to end");
    assert!(!status.success(), "the child ended on its own: {status:?}");

    let (server, peer) = open(&dir, "lab1");
    let (far, far_peer) = open(&dir, "lab2");
    let target = seat(&far, "s-b1");
    peer.connect_at(far_peer.addr());
    wait_until("the restarted boxes to link", || {
        peer.alive("lab2") && far_peer.alive("lab1")
    });
    let got = target.pushed(3_000);
    let told = got.iter().filter(|m| m.text == "survived a kill").count();
    assert_eq!(told, 1, "the owed line was delivered once: {got:?}");
    wait_until("the acked line to leave the owed queue", || {
        server.held_away().is_empty()
    });
    server.stop();
    peer.stop();
    far.stop();
    far_peer.stop();
}

/// A box that would not file a line answered it with the same bare `ack` as a box that filed it:
/// the outbox dropped the line, and the seat that spoke it kept believing it had arrived. A typo'd
/// addressee, a seat that left the far box and a project the link is not in were each indistinguish-
/// able from a delivered line. The refusal now crosses back with the far box's own reason, the line
/// stops being owed, and the seat that spoke it is told.
#[test]
fn a_line_the_far_box_refuses_comes_back_to_the_seat_that_spoke_it() {
    let dir = scratch("nack");
    let (server, peer) = open(&dir, "lab1");
    let (far, far_events) = Peer::open(config("lab2")).expect("a far peer");
    publish_seat(&far, "lab2", "s-b1");
    peer.connect_at(far.addr());
    wait_until("the link and the far seat", || {
        peer.alive("lab2") && peer.holds("lab2/s-b1")
    });
    let sender = seat(&server, "s-a1");
    match sender.dm("nack-1", "lab2/s-b1", "the queue is red over there") {
        Response::Said { .. } => {}
        other => panic!("a dm to a known far seat was refused: {other:?}"),
    }
    // The far box reads the line, and answers it the way a box that will not file it must: with
    // the author and seq it was given, and its own sentence for why.
    let line = wait_for_message(&far_events, "the queue is red over there");
    far.ship(
        "lab1",
        letibot_room::peer::PeerFrame::Nack {
            author: line.author.clone(),
            seq: line.seq,
            why: "no seat on this box answers to it".to_string(),
        },
    );
    let pushed = sender.pushed(3_000);
    let told = pushed
        .iter()
        .find(|m| m.text.contains("not delivered"))
        .unwrap_or_else(|| {
            panic!("the seat that spoke a refused line was told nothing: {pushed:?}")
        });
    assert!(
        told.text.contains("no seat on this box answers to it"),
        "the far box's own reason is what the seat reads: {}",
        told.text
    );
    // And the line stops being owed: a refusal is as final as a filing, so it is not resent on the
    // next tick to be refused again.
    wait_until("the refused line to leave the owed queue", || {
        server.held_away().is_empty()
    });
    server.stop();
    peer.stop();
    far.stop();
}

/// The child half of the crash test: send a live line to a peer that never acks it, say the line
/// crossed, and wait to be killed.
#[test]
#[ignore]
fn crash_child_sends_a_live_line() {
    let dir = PathBuf::from(std::env::var("LETIBOT_ROOM_CRASH_DIR").expect("the child's dir"));
    let marker = PathBuf::from(std::env::var("LETIBOT_ROOM_CRASH_MARKER").expect("the marker"));
    let (server, peer) = open(&dir, "lab1");
    let (far, far_events) = Peer::open(config("lab2")).expect("a far peer");
    publish_seat(&far, "lab2", "s-b1");
    peer.connect_at(far.addr());
    wait_until("the link and the far seat", || {
        peer.alive("lab2") && peer.holds("lab2/s-b1")
    });
    let sender = seat(&server, "s-a1");
    match sender.dm("crash-1", "lab2/s-b1", "survived a kill") {
        Response::Said { .. } => {}
        other => panic!("the dm was refused: {other:?}"),
    }
    wait_for_message(&far_events, "survived a kill");
    std::fs::write(&marker, b"sent").expect("the marker");
    loop {
        std::thread::sleep(Duration::from_secs(60));
    }
}
