//! The seatless session read: one `SessionBriefs` frame answered by a daemon that seats nobody.
//!
//! A listing of the box's sessions used to be an attach, so every page load recorded an
//! `operator.action attach`, built a snapshot and made a head present in somebody's session -
//! which is what decides interactive priority and the idle clock. The frame answers the same
//! question from the registry and ends the connection.

use std::os::unix::net::UnixStream;
use std::sync::Arc;
use std::time::Duration;

use letibot_sessionlog::event::SessionEvent;
use letibot_sessionlog::protocol::{ClientFrame, PROTOCOL_VERSION, ServerFrame};
use letibot_sessionlog::registry::{Registry, SessionWiring};
use letibot_sessionlog::server::{ServerHandle, serve_registry};
use letibot_sessionlog::wire::{FrameReader, FrameWriter};

/// A directory that removes itself, named for the test and this run so a leftover from a killed
/// run is never this run's socket.
struct TempDir(std::path::PathBuf);

impl TempDir {
    fn new(tag: &str) -> TempDir {
        let n = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let path = letibot_sessionlog::testing::scratch_root().join(format!(
            "letibot-seatless-briefs-{tag}-{}-{n}",
            std::process::id()
        ));
        std::fs::create_dir_all(&path).expect("temp dir");
        TempDir(path)
    }

    fn socket(&self) -> std::path::PathBuf {
        self.0.join("d.sock")
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// A daemon holding one live session, on a socket of its own. The handle is what holds the
/// socket, so the caller keeps it for as long as the test needs the daemon.
fn serve_one(tag: &str) -> (TempDir, Arc<Registry>, std::path::PathBuf, ServerHandle) {
    let dir = TempDir::new(tag);
    let registry = Registry::new();
    registry
        .create("s-one", "listed one", SessionWiring::default())
        .expect("a fresh registry takes the session");
    let socket = dir.socket();
    let handle = serve_registry(registry.clone(), &socket).expect("the socket binds");
    (dir, registry, socket, handle)
}

/// One connection: the frame, the answer, and the reader the caller can ask whether it is over.
fn ask_once(socket: &std::path::Path) -> (ServerFrame, FrameReader<UnixStream>) {
    let stream = UnixStream::connect(socket).expect("connects");
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .expect("a read timeout");
    let mut reader = FrameReader::new(stream.try_clone().expect("a clone"));
    FrameWriter::new(stream)
        .write(&ClientFrame::SessionBriefs)
        .expect("the frame goes");
    let answer = reader
        .read::<ServerFrame>()
        .expect("the daemon answers the frame");
    (answer, reader)
}

/// The frame answers with the registry's own list and its protocol, and leaves no head behind:
/// no seat in the hub, and no `HeadAttached` on the session's log for the tap to turn into an
/// `operator.action attach`.
#[test]
fn the_seatless_frame_answers_with_the_list_and_seats_nobody() {
    let (_dir, registry, socket, _handle) = serve_one("answer");
    let (answer, _reader) = ask_once(&socket);
    let ServerFrame::SessionBriefs {
        sessions,
        protocol_version,
    } = answer
    else {
        panic!("the frame is answered with SessionBriefs, got {answer:?}");
    };
    assert_eq!(protocol_version, PROTOCOL_VERSION);
    let ids: Vec<&str> = sessions.iter().map(|b| b.session_id.as_str()).collect();
    assert_eq!(
        ids,
        ["s-one"],
        "the same list a Hello carries: {sessions:?}"
    );
    assert!(sessions[0].live, "the daemon holds it");

    let hub = registry.get("s-one").expect("the session's hub");
    assert_eq!(hub.attached_heads(), 0, "the read seated no head");
    let events = hub.retained();
    let attached: Vec<&SessionEvent> = events
        .iter()
        .map(|e| &e.event)
        .filter(|e| matches!(e, SessionEvent::HeadAttached { .. }))
        .collect();
    assert!(
        attached.is_empty(),
        "the read published no attach for the metrics tap to record: {attached:?}"
    );
}

/// The read is one question, not a seat: the daemon ends the connection with the answer, so what
/// follows it is the socket gone and not a second door.
#[test]
fn the_connection_ends_with_the_answer() {
    let (_dir, _registry, socket, _handle) = serve_one("ends");
    let (answer, mut reader) = ask_once(&socket);
    assert!(matches!(answer, ServerFrame::SessionBriefs { .. }));
    let second = reader.read::<ServerFrame>();
    assert!(
        second.is_err(),
        "the daemon closed with the answer, and a frame after it reaches nobody: {second:?}"
    );
}

/// An attach still answers with the list, and still seats its head: the fallback a reader uses
/// against a daemon that has no such frame is the attach exactly as it was.
#[test]
fn an_attach_still_answers_with_the_same_list_and_seats_its_head() {
    let (_dir, registry, socket, _handle) = serve_one("attach");
    let stream = UnixStream::connect(&socket).expect("connects");
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .expect("a read timeout");
    let mut reader = FrameReader::new(stream.try_clone().expect("a clone"));
    FrameWriter::new(stream)
        .write(&ClientFrame::Attach {
            protocol_version: PROTOCOL_VERSION,
            session_id: "s-one".into(),
            since_seq: 0,
            kind: "remote".into(),
            identity: "letibot-fleet".into(),
            caps: Default::default(),
        })
        .expect("the attach goes");
    let hello = reader.read::<ServerFrame>().expect("a Hello");
    let ServerFrame::Hello { sessions, .. } = hello else {
        panic!("the attach is answered with a Hello, got {hello:?}");
    };
    let ids: Vec<&str> = sessions.iter().map(|b| b.session_id.as_str()).collect();
    assert_eq!(
        ids,
        ["s-one"],
        "the seatless list is the Hello's: {sessions:?}"
    );
    let hub = registry.get("s-one").expect("the session's hub");
    assert_eq!(hub.attached_heads(), 1, "an attach seats its head");
}
