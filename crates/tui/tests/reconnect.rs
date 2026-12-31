//! The daemon goes away and the head does not: it keeps drawing, says the link is down, and a
//! daemon coming back is RESUMED from the seq the head had read. A real daemon cannot produce the
//! silent case in process (it always says something first), so the peers below speak frames: one
//! closes without a word, and one says the goodbye `letibot --restart` sends.

use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::time::{Duration, Instant};

use letibot_sessionlog::ScrubReport;
use letibot_sessionlog::client::{HeadClient, Inbound, pump};
use letibot_sessionlog::event::{Envelope, SessionEvent};
use letibot_sessionlog::protocol::{Caps, ClientFrame, PROTOCOL_VERSION, ServerFrame};
use letibot_sessionlog::registry::{Registry, SessionWiring};
use letibot_sessionlog::server::serve_registry;
use letibot_sessionlog::testing::{PATIENCE, wait_within};
use letibot_sessionlog::wire::{FrameReader, FrameWriter};
use letibot_transcript::{TranscriptItem, UserPart};

use letibot_tui::app::{App, Key, RECONNECT_BACKOFF_MS, key_of};
use letibot_tui::driver::Link;
use letibot_tui::ui::render::RenderConfig;

const SESSION: &str = "s-reconnect";

fn socket_path(tag: &str) -> PathBuf {
    let mut p = letibot_sessionlog::testing::scratch_root();
    p.push(format!(
        "letibot-reconnect-{tag}-{}.sock",
        std::process::id()
    ));
    let _ = std::fs::remove_file(&p);
    p
}

fn app() -> App {
    App::new(RenderConfig {
        width: 100,
        color: false,
        ..RenderConfig::default()
    })
}

/// Everything the last frame drew, as one string.
fn frame(a: &mut App) -> String {
    a.screen(100, 30).join("\n")
}

/// One pass, drawing into a throwaway sink. A test has no terminal.
fn step(link: &mut Link, a: &mut App) {
    let mut sink = |_lines: &[String], _cursor| {};
    link.tick(a, (100, 30), &[], &[], &mut sink);
}

/// One pass plus the caller's half of the recovery, exactly as the binary does it: ask the head
/// whether the backoff has passed, and if it has, open the socket here. The split IS the design -
/// timing belongs to the head, which has the clock; the socket to this layer, which has the path.
fn pump_once(link: &mut Link, a: &mut App, path: &std::path::Path) {
    step(link, a);
    if a.should_reconnect() {
        match link.reconnect(path, a.seq) {
            Ok(()) => a.reconnect_sent(),
            Err(e) => a.reconnect_failed(&e.to_string()),
        }
    }
}

/// Read until nothing new arrives, so a frame already on the socket has landed before
/// anything is asserted about it. The quiet window is measured, not counted in polls: four ticks of
/// a 2 ms wait are not the same 100 ms as four ticks of a 25 ms sleep.
fn settle(link: &mut Link, a: &mut App) {
    let mut seq = a.seq;
    let mut quiet_since = Instant::now();
    let done = wait_within(PATIENCE, || {
        step(link, a);
        if a.seq != seq {
            seq = a.seq;
            quiet_since = Instant::now();
        }
        quiet_since.elapsed() >= Duration::from_millis(100)
    });
    assert!(done, "frames never stopped arriving");
}

fn env(seq: u64, event: SessionEvent) -> Envelope {
    Envelope {
        session_id: SESSION.into(),
        seq,
        ts: 0,
        event,
    }
}

/// A `Hello` for a connection served out of the scrollback: no snapshot, and
/// `resumed_from` saying where the gap starts.
fn hello_resumed(from: u64, head_id: &str) -> ServerFrame {
    ServerFrame::Hello {
        protocol_version: PROTOCOL_VERSION,
        session_id: SESSION.into(),
        head_id: head_id.into(),
        dropped: 0,
        snapshot: None,
        resumed_from: Some(from),
        scrubbed: ScrubReport::default(),
        wiring: SessionWiring::default(),
        sessions: Vec::new(),
    }
}

/// The `ATTACH` a connection opened with, as the peer saw it. This is what the test
/// judges: everything else can be inferred from a screen, and this cannot.
#[derive(Debug, Clone, Copy)]
struct Attach {
    since_seq: u64,
    protocol_version: u32,
}

/// Read one `ATTACH` and hand it back.
fn read_attach(r: &mut FrameReader<UnixStream>) -> Attach {
    let first: ClientFrame = r.read().expect("the first frame is an ATTACH");
    let ClientFrame::Attach {
        protocol_version,
        since_seq,
        ..
    } = first
    else {
        panic!("the first frame must be an ATTACH, got {first:?}");
    };
    Attach {
        since_seq,
        protocol_version,
    }
}

/// A daemon, drawn on the wire: two connections, scripted, each `ATTACH` handed back for the test
/// to judge. Connection one answers a fresh attach, puts two rows on the screen and then closes
/// without a word; connection two answers the retry as a RESUME and stays open.
fn scripted_daemon(path: PathBuf) -> std::sync::mpsc::Receiver<Attach> {
    let (tx, rx) = std::sync::mpsc::channel();
    let listener = UnixListener::bind(&path).expect("the socket binds");
    std::thread::spawn(move || {
        // ---- connection one: a fresh attach, two rows, then silence.
        let (stream, _) = listener.accept().expect("the first attach");
        // The reading fd is scoped, and that is the whole of "the daemon goes away": `try_clone` is
        // a second descriptor for one socket, so the connection is gone only when every one of them
        // is closed, and a peer holding its reading half open looks like a daemon merely quiet.
        let at = {
            let mut r = FrameReader::new(stream.try_clone().unwrap());
            read_attach(&mut r)
        };
        let _ = tx.send(at);
        {
            let mut w = FrameWriter::new(stream);
            w.write(&hello_resumed(0, "h1")).unwrap();
            w.write(&ServerFrame::Event(env(
                1,
                SessionEvent::TranscriptAppended {
                    item_id: "s.0".into(),
                    kind: "user".into(),
                    ledger_head: "x".into(),
                    item: None,
                    body_bytes: 0,
                },
            )))
            .unwrap();
            w.write(&ServerFrame::Event(env(
                2,
                SessionEvent::TranscriptContent {
                    item_id: "s.0".into(),
                    item: Box::new(TranscriptItem::User {
                        // The person's own row, said so: a row with no speaker reads as the
                        // session's, and two harness notices in a row fold into one line.
                        speaker: letibot_transcript::Speaker::Operator,
                        parts: vec![UserPart::Text {
                            text: "remember this row".into(),
                        }],
                    }),
                },
            )))
            .unwrap();
            // And the daemon goes away: the socket closes with no frame of any kind.
        }

        // ---- connection two: the head's retry, answered as a resume.
        let (stream, _) = listener.accept().expect("the retry");
        let mut r = FrameReader::new(stream.try_clone().unwrap());
        let at = read_attach(&mut r);
        let _ = tx.send(at);
        let mut w = FrameWriter::new(stream);
        w.write(&hello_resumed(at.since_seq, "h2")).unwrap();
        // One row the head has not seen, at the seqs just past its mark: the gap, arriving as
        // events, which is what a resume is. A conversation row, because a warning is not one.
        w.write(&ServerFrame::Event(env(
            at.since_seq + 1,
            SessionEvent::TranscriptAppended {
                item_id: "s.1".into(),
                kind: "user".into(),
                ledger_head: "y".into(),
                item: None,
                body_bytes: 0,
            },
        )))
        .unwrap();
        w.write(&ServerFrame::Event(env(
            at.since_seq + 2,
            SessionEvent::TranscriptContent {
                item_id: "s.1".into(),
                item: Box::new(TranscriptItem::User {
                    speaker: letibot_transcript::Speaker::Operator,
                    parts: vec![UserPart::Text {
                        text: "this is what you missed".into(),
                    }],
                }),
            },
        )))
        .unwrap();
        // Stay attached: read and discard whatever the head sends - a `Settings` and an
        // `Ack`, both ordinary - until it goes away. Holding the stream open is the
        // point; dropping it would look like the daemon leaving again.
        while r.read::<ClientFrame>().is_ok() {}
    });
    rx
}

/// A daemon that goes the way `letibot --restart` goes: a `Bye` with the launcher's default
/// reason, then the socket. `Registry::close` sets no `Hub::closing_reason`, so the reason every
/// seated head reads is the fallback - the same words a session close produces, which is why the
/// head cannot tell them apart from the frame and must read the state it is in instead.
/// Connection two is the NEW daemon, answering the retry at the mark the head holds.
fn restarting_daemon(path: PathBuf) -> std::sync::mpsc::Receiver<Attach> {
    let (tx, rx) = std::sync::mpsc::channel();
    let listener = UnixListener::bind(&path).expect("the socket binds");
    std::thread::spawn(move || {
        // ---- connection one: the daemon being replaced.
        let (stream, _) = listener.accept().expect("the first attach");
        let at = {
            let mut r = FrameReader::new(stream.try_clone().unwrap());
            read_attach(&mut r)
        };
        let _ = tx.send(at);
        {
            let mut w = FrameWriter::new(stream);
            w.write(&hello_resumed(0, "h1")).unwrap();
            w.write(&ServerFrame::Event(env(
                1,
                SessionEvent::TranscriptAppended {
                    item_id: "s.0".into(),
                    kind: "user".into(),
                    ledger_head: "x".into(),
                    item: None,
                    body_bytes: 0,
                },
            )))
            .unwrap();
            w.write(&ServerFrame::Event(env(
                2,
                SessionEvent::TranscriptContent {
                    item_id: "s.0".into(),
                    item: Box::new(TranscriptItem::User {
                        speaker: letibot_transcript::Speaker::Operator,
                        parts: vec![UserPart::Text {
                            text: "the row a deploy must not take".into(),
                        }],
                    }),
                },
            )))
            .unwrap();
            // The launcher's restart closes every hub; this is the last frame of the old daemon.
            w.write(&ServerFrame::Bye {
                reason: "daemon shutting down".into(),
            })
            .unwrap();
        }

        // ---- connection two: the new daemon, answering the retry as a resume.
        let (stream, _) = listener.accept().expect("the retry");
        let mut r = FrameReader::new(stream.try_clone().unwrap());
        let at = read_attach(&mut r);
        let _ = tx.send(at);
        let mut w = FrameWriter::new(stream);
        w.write(&hello_resumed(at.since_seq, "h2")).unwrap();
        while r.read::<ClientFrame>().is_ok() {}
    });
    rx
}

/// The operator's bug of 2026-12-30: every `letibot --restart` - every deploy, every install -
/// ended every head, and the tmux window was left a dead shell saying "daemon shutting down"
/// while the session sat intact in the new daemon. The goodbye is the link going down: the head
/// keeps its rows, its composer and its read mark, and asks the new daemon for the same session.
#[test]
fn a_goodbye_from_a_restarting_daemon_leaves_the_head_and_asks_for_the_new_one() {
    let path = socket_path("restart-bye");
    let attaches = restarting_daemon(path.clone());

    let mut a = app();
    let mut link = Link::open(&path, SESSION, 0, "tui", "restart-test").expect("attach");
    settle(&mut link, &mut a);
    let first = attaches
        .recv_timeout(Duration::from_secs(5))
        .expect("an ATTACH");
    assert_eq!(first.since_seq, 0, "the premise: a fresh attach");

    // The daemon says goodbye and the socket goes with it.
    let deadline = Instant::now() + PATIENCE;
    while Instant::now() < deadline && !a.detached() {
        step(&mut link, &mut a);
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(
        a.detached(),
        "the daemon's goodbye did not take the link down: {}",
        frame(&mut a)
    );
    assert!(
        !a.should_quit(),
        "a daemon leaving is not this head's end - the window died anyway, which is the bug"
    );
    assert_eq!(a.farewell(), None, "nothing has ended this head");

    // Mid-sentence when the deploy lands: the words are the person's, and they stay.
    for c in "half-typed".chars() {
        a.key(Key::Char(c));
    }
    let screen = frame(&mut a);
    assert!(screen.contains("daemon connection is down"), "{screen}");
    assert!(
        screen.contains("the row a deploy must not take"),
        "the conversation went with the daemon: {screen}"
    );
    assert_eq!(a.input(), "half-typed", "the composer went too: {screen}");

    // The retry, as a number on the wire: the same session at the mark this head had read.
    let deadline = Instant::now() + PATIENCE;
    while Instant::now() < deadline && a.detached() {
        pump_once(&mut link, &mut a, &path);
        std::thread::sleep(Duration::from_millis(50));
    }
    let second = attaches
        .recv_timeout(Duration::from_secs(5))
        .expect("the retry");
    assert_eq!(
        second.since_seq, 2,
        "the head asked for what it had not read, not for a fresh snapshot"
    );
    settle(&mut link, &mut a);

    assert!(!a.detached(), "the new daemon did not answer");
    assert!(!a.should_quit(), "and the head is still a head");
    assert_eq!(a.input(), "half-typed");
    let back = frame(&mut a);
    assert!(
        back.contains("the row a deploy must not take"),
        "the rows were replaced instead of resumed: {back}"
    );
    assert!(back.contains("daemon is back"), "{back}");

    let _ = std::fs::remove_file(&path);
}

#[test]
fn a_head_survives_its_daemon_and_resumes_from_the_seq_it_had() {
    let path = socket_path("survive");
    let attaches = scripted_daemon(path.clone());

    let mut a = app();
    let mut link = Link::open(&path, SESSION, 0, "tui", "reconnect-test").expect("attach");
    settle(&mut link, &mut a);

    // A fresh head asks for a snapshot, which is what a head with no state has.
    let first = attaches
        .recv_timeout(Duration::from_secs(5))
        .expect("an ATTACH");
    assert_eq!(first.since_seq, 0, "a fresh head asks for a snapshot");
    assert_eq!(
        first.protocol_version, PROTOCOL_VERSION,
        "and names its build"
    );

    // What the first connection put on the screen. Both rows are here already and the daemon is
    // already gone - the peer closes the socket the moment it has written them - so there is no
    // `!a.detached()` to assert: the whole design is that the head keeps this screen afterwards.
    let before = frame(&mut a);
    assert!(before.contains("remember this row"), "{before}");

    // The daemon goes away. Nothing is sent, the socket is simply closed, and the
    // head has to notice from its reader thread ending - which is the case that would
    // otherwise be undetectable at rest, because an idle head writes nothing at all.
    let deadline = Instant::now() + PATIENCE;
    while Instant::now() < deadline && !a.detached() {
        step(&mut link, &mut a);
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(
        a.detached(),
        "a head whose daemon left must know it — before this the process was simply gone"
    );
    assert!(!a.should_quit(), "a closed socket is not a reason to leave");

    // The screen it had is still the screen it has. The conversation is not cleared,
    // and the one thing added is a line saying why nothing is moving.
    let after = frame(&mut a);
    assert!(
        after.contains("remember this row"),
        "the conversation was taken away: {after}"
    );
    assert!(after.contains("daemon connection is down"), "{after}");
    assert!(after.contains("reconnecting"), "{after}");

    // A line typed here does not leave - and does not look sent. The trap is the echo: `submit`
    // pushes it into the pending list and the conversation draws it `queued`, while there is no
    // queue behind it, so when the daemon comes back the sentence is gone.
    for c in "is anybody there?".chars() {
        a.key(Key::Char(c));
    }
    assert_eq!(a.key(Key::Enter), None, "nothing leaves a dead link");
    // The pending list is private, so the assertion is the one the operator would make:
    // the word `queued` is not on the screen, and the words are still in the field they
    // were typed into. A head that echoed them as held would show both.
    let held = frame(&mut a);
    assert!(
        !held.contains("queued"),
        "drawn as held with no queue behind it: {held}"
    );
    assert_eq!(
        a.input(),
        "is anybody there?",
        "the words are still the operator's, in the field they typed them into"
    );

    // The head's own backoff is seconds long, so several rounds of this cannot produce a retry:
    // what they prove is that being down is not a reason to leave. A negative check, with a beat.
    for _ in 0..6 {
        assert!(!a.should_quit(), "the head left while its daemon was down");
        pump_once(&mut link, &mut a, &path);
        std::thread::sleep(Duration::from_millis(120));
    }
    assert!(a.detached(), "nobody has come back yet");

    // The daemon comes back on the same path, and the head gets it back.
    let deadline = Instant::now() + PATIENCE;
    while Instant::now() < deadline && a.detached() {
        pump_once(&mut link, &mut a, &path);
        std::thread::sleep(Duration::from_millis(50));
    }
    settle(&mut link, &mut a);

    // The requirement, as a number on the wire. The retry is an `ATTACH` carrying the
    // seq this head had read - not 0, which would take a fresh snapshot and start the
    // transcript over.
    let second = attaches
        .recv_timeout(Duration::from_secs(5))
        .expect("the retry");
    assert_eq!(
        second.since_seq, 2,
        "the head re-attached at the seq it had, not at zero"
    );
    assert_eq!(second.protocol_version, PROTOCOL_VERSION);

    assert!(!a.detached(), "the head did not get its daemon back");
    assert!(!a.should_quit(), "…and did not leave");
    let recovered = frame(&mut a);
    assert!(
        recovered.contains("this is what you missed"),
        "the gap was not filled from the seq the head had: {recovered}"
    );
    // Carried over, not started again. The second connection's `Hello` carries no
    // snapshot and its stream has no such row: a resync replaces `items` wholesale, and
    // this is the row it would have thrown away.
    assert!(
        recovered.contains("remember this row"),
        "the transcript was replaced instead of resumed: {recovered}"
    );
    assert_eq!(a.resyncs, 0, "no `Resync` was sent, so none may be counted");
    assert!(recovered.contains("daemon is back"), "{recovered}");
    // A resume fills a gap; it does not drill one: every row here came with its body, and a resume
    // replays every event past the read mark. The substring is the CURRENT wording - a test that
    // looks for text the code no longer has passes against any string, including a wrong one.
    assert!(
        !recovered.contains("never filled"),
        "a resume left a row with no body: {recovered}"
    );
    assert!(
        !recovered.contains("daemon connection is down"),
        "the line is still there after the link came up: {recovered}"
    );

    let _ = std::fs::remove_file(&path);
}

/// Getting back is not the same as staying, and the head says which it is: a retry
/// that cannot connect keeps the line up, counts the attempt, and does not come back
/// pretending to be attached.
#[test]
fn a_retry_that_cannot_connect_says_so_and_keeps_trying() {
    let path = socket_path("still-absent");
    let mut a = app();
    a.clock(1_000);
    // No peer at all, and the drop it is in is the state under test: a head whose
    // daemon is not coming back.
    a.link_down("the daemon closed the connection");
    assert!(a.detached());

    for round in 1..=2u32 {
        a.clock(1_000 + u64::from(round) * RECONNECT_BACKOFF_MS);
        assert!(a.should_reconnect(), "the backoff has passed");
        let Err(e) = Link::open(&path, SESSION, 0, "tui", "reconnect-test") else {
            panic!("there is no daemon on that path");
        };
        a.reconnect_failed(&e.to_string());
        assert!(a.detached(), "a failed retry is still detached");
        assert!(!a.should_quit(), "and is not a reason to leave");
    }

    // And it says how long it has been trying, how many times, and what to do - a head
    // retrying silently for a minute is the failure it is retrying to avoid.
    a.clock(1_000 + 63_000);
    let waiting = frame(&mut a);
    assert!(waiting.contains("trying for 1m"), "{waiting}");
    assert!(waiting.contains("2 attempts"), "{waiting}");
    assert!(
        waiting.contains("letibot --status"),
        "and what the operator can do about it: {waiting}"
    );
    assert!(
        waiting.contains("keeps trying"),
        "it must not read as having given up: {waiting}"
    );
}

/// A socket with nobody on it is not a reconnect case at all - there is nothing on the screen to
/// keep, so the attach fails and the caller reports it. The requirement is about a head whose
/// daemon goes away; a head that could not attach has no session to hold.
#[test]
fn an_absent_daemon_fails_the_attach_rather_than_running_detached() {
    let path = socket_path("absent");
    let Err(e) = Link::open(&path, "s", 0, "tui", "reconnect-test") else {
        panic!("a socket with nobody on it must fail the attach");
    };
    let said = format!("{e}");
    assert!(
        said.contains("No such file") || said.contains("connect") || said.contains("refused"),
        "{said}"
    );
}

/// A head that reconnects names the session it is IN, and lands there. An empty session id on
/// `ATTACH` means whatever the daemon calls current, and `Switch` moves that default, so a
/// reconnect must send the session the last `Hello` named - `Link` keeps it for this reason.
#[test]
fn a_reconnecting_head_lands_on_the_session_it_is_in_not_the_daemons_current_one() {
    const HABR: &str = "s-habr";
    const RUST: &str = "s-rust";

    let registry = Registry::new();
    registry
        .create(HABR, "the habr article", SessionWiring::default())
        .expect("a conversation");
    registry
        .create(RUST, "the rust rewrite", SessionWiring::default())
        .expect("another one");
    let path = socket_path("names-its-session");
    let server = serve_registry(registry.clone(), &path).expect("the socket binds");

    // The head the operator is looking at, started in a folder whose daemon was already
    // up: `leticode` sends no session id, so it is seated on the daemon's current session.
    let mut a = app();
    let mut link = Link::open(&path, "", 0, "tui", "reconnect-test").expect("attach");
    settle(&mut link, &mut a);
    assert_eq!(
        a.session_id(),
        HABR,
        "a bare attach lands on the current session"
    );

    // And the other terminal: `leticode --session s-rust`, which is a bare attach, a
    // resume, and a switch to what the daemon named.
    let (mut other, hello, reader) =
        HeadClient::attach(&path, "", 0, "tui", "dead", Caps::default()).expect("the second head");
    let ServerFrame::Hello { session_id, .. } = hello else {
        panic!("the first frame must be Hello")
    };
    assert_eq!(session_id, HABR);
    let (tx, rx) = std::sync::mpsc::channel();
    let pumping = std::thread::spawn(move || pump(reader, tx));
    other.resume_session(RUST).expect("the resume");
    until(
        &rx,
        |f| matches!(f, ServerFrame::Sessions { .. }),
        "the resume's answer",
    );
    other.switch(RUST, 0).expect("the switch");
    until(
        &rx,
        |f| matches!(f, ServerFrame::Hello { .. }),
        "the switch's Hello",
    );
    assert_eq!(
        registry.default_id(),
        RUST,
        "a switch moves the session a bare attach lands on — which is what the defect rode"
    );

    // The first head's socket comes back. `reconnect` is what the binary calls when the
    // link has dropped; the old connection is hung up here, which is the same thing from the
    // daemon's side.
    link.reconnect(&path, a.seq).expect("the retry");
    a.reconnect_sent();
    settle(&mut link, &mut a);

    assert_eq!(
        a.session_id(),
        HABR,
        "a reconnect is a resume of the conversation the head was in — not an attach to \
         whatever session the daemon calls current, which another head's switch had moved"
    );
    assert_eq!(
        registry.get(RUST).unwrap().attached_heads(),
        1,
        "the only head in the rust session is the one that asked for it"
    );
    assert_eq!(registry.get(HABR).unwrap().attached_heads(), 1);

    let _ = other.detach();
    let _ = pumping.join();
    link.detach();
    server.shutdown();
    let _ = std::fs::remove_file(&path);
}

/// A daemon that leaves and comes back, and READS the retry: the fact under test is what reached
/// it, so every frame of the second connection is handed to the test. The first connection goes
/// the moment the person walks away, which is what makes the focus-out below a word said on a LIVE
/// link — a head whose link is down sends nothing at all, and correctly so.
fn daemon_that_leaves_when_the_person_does(
    path: PathBuf,
) -> std::sync::mpsc::Receiver<ClientFrame> {
    let (tx, rx) = std::sync::mpsc::channel();
    let listener = UnixListener::bind(&path).expect("the socket binds");
    std::thread::spawn(move || {
        // ---- connection one: seated, and gone with the first word that says nobody is looking.
        let (stream, _) = listener.accept().expect("the first attach");
        {
            let mut r = FrameReader::new(stream.try_clone().unwrap());
            let _ = read_attach(&mut r);
            let mut w = FrameWriter::new(stream);
            w.write(&hello_resumed(0, "h1")).unwrap();
            while let Ok(f) = r.read::<ClientFrame>() {
                let walked_away = matches!(f, ClientFrame::HeadVisibility { visible: false });
                let _ = tx.send(f);
                if walked_away {
                    break;
                }
            }
        }

        // ---- connection two: the retry, answered as a resume, and then read for good.
        let (stream, _) = listener.accept().expect("the retry");
        let mut r = FrameReader::new(stream.try_clone().unwrap());
        let at = read_attach(&mut r);
        let mut w = FrameWriter::new(stream);
        w.write(&hello_resumed(at.since_seq, "h2")).unwrap();
        while let Ok(f) = r.read::<ClientFrame>() {
            if matches!(f, ClientFrame::GetSelection) {
                // A daemon that keeps the session's selection answers the read, so the head's
                // next move is a write and not a question it stopped believing in.
                w.write(&ServerFrame::Selection {
                    session_id: SESSION.into(),
                    rev: 0,
                    selection: None,
                    by: String::new(),
                    client_request_id: None,
                    stale: false,
                })
                .unwrap();
            }
            let _ = tx.send(f);
        }
    });
    rx
}

/// One pass carrying the bytes one read of the outer terminal produced AND the keys rano decodes
/// from them — the head's own reading of the same read, which is what `head.rs` hands `Link::tick`.
fn step_with_read(link: &mut Link, a: &mut App, raw: &[u8]) {
    let keys: Vec<Key> = rano::term::decode(raw)
        .into_iter()
        .filter_map(key_of)
        .collect();
    let mut sink = |_lines: &[String], _cursor| {};
    link.tick(a, (100, 30), &keys, raw, &mut sink);
}

/// Tick and collect until the daemon has read what the test is looking for. The head's write is
/// synchronous inside a tick and both threads are in this process, so ten seconds is a hang and
/// not a wait; what the daemon did read comes back, so a failure names the frames instead of the
/// absence. The pump is the loop's own: a wait that does not tick waits for ever.
fn frames_read(
    link: &mut Link,
    a: &mut App,
    frames: &std::sync::mpsc::Receiver<ClientFrame>,
    what: &str,
    mut ready: impl FnMut(&[ClientFrame]) -> bool,
) -> Vec<ClientFrame> {
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut got: Vec<ClientFrame> = Vec::new();
    loop {
        step(link, a);
        while let Ok(f) = frames.try_recv() {
            got.push(f);
        }
        if ready(&got) {
            return got;
        }
        assert!(
            Instant::now() < deadline,
            "waited for {what}; the daemon read {got:?}"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// The head's word about a person looking at it, if this frame is one.
fn said_visible(f: &ClientFrame) -> Option<bool> {
    match f {
        ClientFrame::HeadVisibility { visible } => Some(*visible),
        _ => None,
    }
}

/// A reconnect is a NEW connection, possibly to a different daemon, and the head learns its
/// protocol from the new `Hello`. Every frame a version is asked for is gated on that number,
/// `HeadVisibility` — which of the daemon's queues this session's next request joins — and the
/// session's shared selection among them. `start_attach` leaves the number at 0 and the drain used
/// to take the head id alone, so a head that had reconnected once said nothing of either for the
/// rest of its life, whatever its terminal did.
#[test]
fn a_reconnected_head_says_its_word_and_asks_for_the_selection_again() {
    let path = socket_path("seated-again");
    let frames = daemon_that_leaves_when_the_person_does(path.clone());

    let mut a = app();
    let mut link = Link::open(&path, SESSION, 0, "tui", "reconnect-visibility").expect("attach");

    // The first seating owes both: nobody has walked away, so the head is looked at, and a daemon
    // that speaks the selection is asked for it.
    let first = frames_read(
        &mut link,
        &mut a,
        &frames,
        "the attach's own word and its selection read",
        |fs| {
            fs.iter().any(|f| said_visible(f) == Some(true))
                && fs.iter().any(|f| matches!(f, ClientFrame::GetSelection))
        },
    );
    assert_eq!(
        first.iter().find_map(said_visible),
        Some(true),
        "a head nobody has walked away from reads as looked at: {first:?}"
    );

    // The person's window loses the keyboard, on a link that is still up. From here it is the
    // head's own memory, and the daemon leaves as it reads the word.
    step_with_read(&mut link, &mut a, b"\x1b[O");
    frames_read(
        &mut link,
        &mut a,
        &frames,
        "the focus-out, said to a live daemon",
        |fs| fs.iter().any(|f| said_visible(f) == Some(false)),
    );

    // The daemon is gone and the head has to NOTICE it, from its reader thread ending - a head
    // at rest writes nothing, so a closed socket is the case nothing else detects. Waiting for
    // the retry first is the trap: `!a.detached()` is true before the head has seen anything, so
    // the assert below passes without a reconnect and the new connection is never opened.
    let deadline = Instant::now() + PATIENCE;
    while Instant::now() < deadline && !a.detached() {
        step(&mut link, &mut a);
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(a.detached(), "the head never noticed its daemon leave");

    // And another one arrives.
    let deadline = Instant::now() + PATIENCE;
    while Instant::now() < deadline && a.detached() {
        pump_once(&mut link, &mut a, &path);
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(!a.detached(), "the head never got its daemon back");

    // And the new seating says BOTH again. The word is the CURRENT state — `false`, what the
    // terminal last reported — and not a fresh `true` from a head that forgot what it knew: the
    // daemon decides a person's queue with it.
    let again = frames_read(
        &mut link,
        &mut a,
        &frames,
        "the re-seated head's word and its selection read",
        |fs| {
            fs.iter().any(|f| said_visible(f) == Some(false))
                && fs.iter().any(|f| matches!(f, ClientFrame::GetSelection))
        },
    );
    assert!(
        again.iter().any(|f| said_visible(f) == Some(false)),
        "a reconnect that seats the head re-says whether a person can see it: {again:?}"
    );
    assert!(
        again.iter().any(|f| matches!(f, ClientFrame::GetSelection)),
        "and asks this daemon for the session's selection again: {again:?}"
    );

    let _ = std::fs::remove_file(&path);
}

/// Read frames until `f` says stop - the second head's own socket, which nothing in this
/// file's scripted peer needs.
fn until(
    rx: &std::sync::mpsc::Receiver<Inbound>,
    mut f: impl FnMut(&ServerFrame) -> bool,
    what: &str,
) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline {
        match rx.recv_timeout(Duration::from_millis(200)) {
            Ok(frame) => {
                if f(&frame.frame()) {
                    return;
                }
            }
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => continue,
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }
    panic!("{what} never arrived");
}
