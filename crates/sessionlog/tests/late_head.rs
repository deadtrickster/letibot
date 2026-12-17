//! A late head attaching mid-turn over a real socket, against a live producer.
//! The sharp assertion is that the snapshot's text plus every `Delta` after it equals
//! what the producer emitted: a gap at the boundary loses a byte, an overlap repeats one.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Barrier};
use std::time::{Duration, Instant};

use letibot_sessionlog::client::{HeadClient, Inbound, pump};
use letibot_sessionlog::event::{DeltaTarget, SessionEvent};
use letibot_sessionlog::hub::Hub;
use letibot_sessionlog::protocol::{Caps, ClientFrame, PROTOCOL_VERSION, PeekShape, ServerFrame};
use letibot_sessionlog::registry::{
    Registry, RowSource, SessionSource, SessionWiring, StoredBrief,
};
use letibot_sessionlog::server::{ServerHandle, serve, serve_conn};
use letibot_sessionlog::testing::*;
use letibot_sessionlog::wire::{FrameReader, FrameWriter};
use std::os::unix::net::UnixStream;

const DELTAS: usize = 2_000;
const END: &str = "END-OF-PRODUCTION";
/// How quiet a channel must be before this file calls it finished. A detector, and short enough
/// that a test which ends by going quiet does not pay for it.
const QUIET: Duration = Duration::from_secs(2);

fn socket_path(tag: &str) -> std::path::PathBuf {
    let n = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    letibot_sessionlog::testing::scratch_root().join(format!(
        "letibot-head-{tag}-{}-{n}.sock",
        std::process::id()
    ))
}

fn start(tag: &str) -> (Arc<Hub>, ServerHandle) {
    let hub = Hub::new("s");
    let h = serve(hub.clone(), socket_path(tag)).expect("bind");
    (hub, h)
}

/// The text the producer will have emitted in full.
fn full_text() -> String {
    (0..DELTAS).map(piece).collect()
}

fn piece(i: usize) -> String {
    format!("{i} ")
}

/// Emit `DELTAS` deltas as fast as possible, then a sentinel.
fn produce(hub: Arc<Hub>, go: Arc<Barrier>) -> std::thread::JoinHandle<()> {
    std::thread::spawn(move || {
        hub.publish(turn_started("t1"));
        go.wait();
        for i in 0..DELTAS {
            hub.publish(SessionEvent::Delta {
                turn_id: "t1".into(),
                target: DeltaTarget::Text,
                text: piece(i),
            });
        }
        hub.publish(warn(END));
    })
}

/// Attach over the socket and read to the sentinel, reconstructing the text.
/// Returns `(text, dropped, resyncs)`.
fn read_to_end(path: &std::path::Path, since: u64) -> (String, u64, usize) {
    let (mut client, hello, reader) = HeadClient::attach(
        path,
        "s",
        since,
        "tui",
        "test",
        Caps {
            queue: 1 << 16,
            ..Caps::default()
        },
    )
    .expect("attach");

    let (tx, rx) = std::sync::mpsc::channel();
    let t = std::thread::spawn(move || pump(reader, tx));

    let mut text = String::new();
    let mut dropped = 0;
    let mut resyncs = 0;
    if let ServerFrame::Hello {
        snapshot,
        dropped: d,
        ..
    } = hello
    {
        dropped = d;
        if let Some(s) = snapshot
            && let Some(turn) = s.turn
        {
            text.push_str(&turn.text);
        }
    }

    let deadline = Instant::now() + PATIENCE;
    let mut last_seq;
    let mut rendered = 0u64;
    let mut filtered = 0u64;
    while Instant::now() < deadline {
        let Ok(frame) = rx.recv_timeout(QUIET).map(Inbound::frame) else {
            break;
        };
        match frame {
            ServerFrame::Event(env) => {
                last_seq = env.seq;
                match &env.event {
                    SessionEvent::Delta { text: t, .. } => {
                        text.push_str(t);
                        rendered += 1;
                    }
                    SessionEvent::Warning { detail, .. } if detail == END => {
                        rendered += 1;
                        // Ack after the batch is accounted for, never on receipt.
                        let _ = client.ack(letibot_sessionlog::protocol::Ack {
                            seq: last_seq,
                            rendered,
                            filtered,
                        });
                        break;
                    }
                    _ => filtered += 1,
                }
            }
            ServerFrame::Resync { snapshot, .. } => {
                resyncs += 1;
                text.clear();
                if let Some(turn) = snapshot.turn {
                    text.push_str(&turn.text);
                }
            }
            ServerFrame::Bye { .. } => break,
            _ => {}
        }
    }
    let _ = client.detach();
    drop(client);
    let _ = t.join();
    (text, dropped, resyncs)
}

#[test]
fn a_late_head_attaching_mid_turn_loses_no_byte_and_repeats_none() {
    // Twenty attaches at twenty different moments in the stream. A window between
    // "cut the snapshot" and "register the subscriber" would show up here as a
    // short reconstruction; a window the other way as a doubled fragment.
    for round in 0..20 {
        let (hub, server) = start(&format!("mid-{round}"));
        let path = server.path().to_path_buf();
        let go = Arc::new(Barrier::new(2));
        let producer = produce(hub.clone(), go.clone());
        go.wait();
        // Attach at a varying point in the stream.
        std::thread::sleep(Duration::from_micros(round as u64 * 120));

        let (text, dropped, resyncs) = read_to_end(&path, 0);
        producer.join().unwrap();

        assert_eq!(
            dropped, 0,
            "round {round}: nothing should have been dropped"
        );
        assert_eq!(resyncs, 0, "round {round}: the queue was large enough");
        assert_eq!(
            text,
            full_text(),
            "round {round}: the snapshot and the stream did not meet cleanly"
        );
        server.shutdown();
    }
}

#[test]
fn the_producer_is_never_slowed_by_a_head_that_stops_reading() {
    let (hub, server) = start("slow");
    let path = server.path().to_path_buf();

    // A head that attaches with a tiny queue and then never reads a frame.
    let stop = Arc::new(AtomicBool::new(false));
    let s2 = stop.clone();
    let p2 = path.clone();
    let stuck = std::thread::spawn(move || {
        let stream = std::os::unix::net::UnixStream::connect(&p2).unwrap();
        let mut w = FrameWriter::new(stream.try_clone().unwrap());
        w.write(&ClientFrame::Attach {
            protocol_version: PROTOCOL_VERSION,
            session_id: "s".into(),
            since_seq: 0,
            kind: "tui".into(),
            identity: "stuck".into(),
            caps: Caps {
                queue: 4,
                ..Caps::default()
            },
        })
        .unwrap();
        // Read exactly the Hello, then stop reading entirely.
        let mut r = FrameReader::new(stream);
        let _: ServerFrame = r.read().unwrap();
        wait_until("the stalled head's test to finish", || {
            s2.load(Ordering::Relaxed)
        });
        drop(r);
    });

    // A head that has attached, not a pause that stands in for one.
    wait_until("the stalled head to attach", || hub.attached_heads() == 1);

    let started = Instant::now();
    hub.publish(turn_started("t1"));
    for i in 0..DELTAS {
        hub.publish(SessionEvent::Delta {
            turn_id: "t1".into(),
            target: DeltaTarget::Text,
            text: piece(i),
        });
    }
    let elapsed = started.elapsed();

    // HeadAttached, TurnStarted, then every delta.
    assert_eq!(hub.head_seq() as usize, DELTAS + 2);
    assert!(
        elapsed < PATIENCE,
        "publishing took {elapsed:?} with a stalled head attached; the fan-out blocked"
    );

    stop.store(true, Ordering::Relaxed);
    let _ = stuck.join();
    server.shutdown();
}

#[test]
fn every_head_detaching_mid_turn_changes_nothing() {
    let (hub, server) = start("detach");
    let path = server.path().to_path_buf();
    let (mut client, _hello, reader) =
        HeadClient::attach(&path, "s", 0, "tui", "test", Caps::default()).unwrap();
    let (tx, _rx) = std::sync::mpsc::channel();
    let t = std::thread::spawn(move || pump(reader, tx));

    hub.publish(turn_started("t1"));
    client.detach().unwrap();
    drop(client);
    let _ = t.join();

    wait_until("the head to detach", || hub.attached_heads() == 0);

    // Twenty minutes of build, or twenty deltas. Either way it carries on.
    for i in 0..20 {
        hub.publish(SessionEvent::Delta {
            turn_id: "t1".into(),
            target: DeltaTarget::Text,
            text: piece(i),
        });
    }
    let snap = hub.snapshot();
    assert_eq!(
        snap.turn.unwrap().text,
        (0..20).map(piece).collect::<String>(),
        "reaping on detach is how a twenty-minute build dies to a closed tab"
    );
    server.shutdown();
}

#[test]
fn a_reattaching_head_is_never_re_asked_a_settled_question() {
    let (hub, server) = start("scrub");
    let path = server.path().to_path_buf();

    let (mut client, hello, reader) =
        HeadClient::attach(&path, "s", 0, "tui", "alice", Caps::default()).unwrap();
    let ServerFrame::Hello { snapshot, .. } = hello else {
        panic!()
    };
    let since = snapshot.unwrap().seq;
    let (tx, _rx) = std::sync::mpsc::channel();
    let t = std::thread::spawn(move || pump(reader, tx));

    // While it is away: a question is asked and answered.
    client.detach().unwrap();
    drop(client);
    let _ = t.join();
    hub.publish(turn_started("t1"));
    hub.publish(requested("d1", "rm -rf /"));
    hub.publish(progress("t1"));
    hub.publish(answered("d1", "deny"));

    let (mut client, hello, reader) =
        HeadClient::attach(&path, "s", since, "tui", "alice", Caps::default()).unwrap();
    let ServerFrame::Hello {
        resumed_from,
        scrubbed,
        ..
    } = hello
    else {
        panic!()
    };
    assert_eq!(resumed_from, Some(since), "served from the scrollback");
    assert_eq!(
        scrubbed.settled_decisions, 1,
        "and it says what it stripped"
    );
    assert_eq!(scrubbed.prompt_progress, 1);

    let (tx, rx) = std::sync::mpsc::channel();
    let t = std::thread::spawn(move || pump(reader, tx));
    let mut saw_prompt = false;
    let mut saw_outcome = false;
    let deadline = Instant::now() + PATIENCE;
    while Instant::now() < deadline && !saw_outcome {
        let Ok(ServerFrame::Event(env)) = rx.recv_timeout(QUIET).map(Inbound::frame) else {
            break;
        };
        match env.event {
            SessionEvent::DecisionRequested { .. } => saw_prompt = true,
            SessionEvent::DecisionAnswered { .. } => saw_outcome = true,
            _ => {}
        }
    }
    assert!(
        !saw_prompt,
        "a settled decision was replayed as an open prompt"
    );
    assert!(
        saw_outcome,
        "the outcome is what a reattaching head should see"
    );

    client.detach().unwrap();
    drop(client);
    let _ = t.join();
    server.shutdown();
}

/// A differing protocol version is served, not refused, in both directions: the `Hello`
/// states this daemon's version so the head can decide for itself, and a read both sides
/// speak is answered on the skewed connection. Refusing would strand a warm conversation.
#[test]
fn a_version_mismatch_is_served_not_refused() {
    let (_hub, server) = start("version");
    for (label, version) in [
        ("newer", PROTOCOL_VERSION + 99),
        ("older", letibot_sessionlog::OLDEST_HEAD),
    ] {
        let stream = std::os::unix::net::UnixStream::connect(server.path()).unwrap();
        let mut w = FrameWriter::new(stream.try_clone().unwrap());
        w.write(&ClientFrame::Attach {
            protocol_version: version,
            session_id: "s".into(),
            since_seq: 0,
            kind: "tui".into(),
            identity: "late".into(),
            caps: Caps::default(),
        })
        .unwrap();
        let mut r = FrameReader::new(stream);
        let f: ServerFrame = r.read().unwrap();
        let ServerFrame::Hello {
            protocol_version: said,
            ..
        } = &f
        else {
            panic!("{label}: expected to be seated, got {f:?}");
        };
        assert_eq!(
            *said, PROTOCOL_VERSION,
            "{label}: the Hello states this daemon's own version, whatever the head claimed"
        );
        w.write(&ClientFrame::ListSessions).unwrap();
        let mut saw_list = false;
        for _ in 0..4 {
            if let ServerFrame::Sessions { .. } = r.read().unwrap() {
                saw_list = true;
                break;
            }
        }
        assert!(saw_list, "{label}: the skewed attach must answer a read");
        w.write(&ClientFrame::Detach).unwrap();
        drop(w);
        drop(r);
    }
    server.shutdown();
}

#[test]
fn a_head_that_falls_behind_is_demoted_and_told_where_it_now_is() {
    let hub = Hub::new("s");
    let a = hub.attach(
        "tui",
        "slow",
        Caps {
            queue: 8,
            ..Caps::default()
        },
        0,
    );
    hub.publish(turn_started("t1"));
    for i in 0..200 {
        hub.publish(SessionEvent::Delta {
            turn_id: "t1".into(),
            target: DeltaTarget::Text,
            text: piece(i),
        });
    }
    match hub.next_batch(&a.head_id, 64) {
        letibot_sessionlog::hub::Delivery::Resync { snapshot, .. } => {
            // Not a hole: the accumulated text, complete, as of the resync seq.
            assert_eq!(
                snapshot.turn.unwrap().text,
                (0..200).map(piece).collect::<String>()
            );
            assert_eq!(snapshot.seq, hub.head_seq());
        }
        other => panic!("expected a resync, got {other:?}"),
    }
}

/// A peek reads another session's scrollback and leaves the connection where it was: the
/// child's events arrive as the answer and the parent's next event arrives after them on the
/// same stream, so there is no window in which this head is attached to the wrong session.
#[test]
fn a_peek_reads_another_session_without_moving_the_head() {
    let registry = Registry::new();
    let wiring = SessionWiring::default();
    let parent = registry
        .create("s-parent", "parent", wiring.clone())
        .expect("create");
    let child = registry.create("s-child", "child", wiring).expect("create");
    parent.publish(turn_started("t1"));
    child.publish(turn_started("t2"));
    child.publish(delta("t2", "hello from the child"));

    let (a, b) = UnixStream::pair().expect("pair");
    let reg = registry.clone();
    let _server = std::thread::spawn(move || {
        let _ = serve_conn(reg, a);
    });
    let mut w = FrameWriter::new(b.try_clone().expect("clone"));
    let mut r = FrameReader::new(b);

    w.write(&ClientFrame::Attach {
        protocol_version: PROTOCOL_VERSION,
        session_id: "s-parent".into(),
        since_seq: 0,
        kind: "tui".into(),
        identity: "test".into(),
        caps: Caps::default(),
    })
    .expect("attach");
    assert!(matches!(
        r.read::<ServerFrame>().expect("hello"),
        ServerFrame::Hello { .. }
    ));

    w.write(&ClientFrame::Peek {
        session_id: "s-child".into(),
        // The default, spelled: a head that asks for nothing gets events, which is what
        // makes the rows field additive.
        shape: PeekShape::Events,
    })
    .expect("peek");
    match r.read::<ServerFrame>().expect("peeked") {
        ServerFrame::Peeked {
            session_id,
            dropped,
            events,
            snapshot,
        } => {
            assert_eq!(session_id, "s-child");
            assert_eq!(dropped, 0);
            assert!(
                snapshot.is_none(),
                "a snapshot arrived unasked: the default shape is events, and a head that does \
                 not ask for rows must not be sent one"
            );
            assert!(
                events.iter().any(|e| matches!(
                    &e.event,
                    SessionEvent::Delta { text, .. } if text == "hello from the child"
                )),
                "the child's scrollback is the answer: {events:?}"
            );
        }
        other => panic!("expected Peeked, got {other:?}"),
    }

    // The connection never moved: the parent's next event still arrives here.
    parent.publish(warn("still here"));
    assert!(matches!(
        r.read::<ServerFrame>().expect("parent event"),
        ServerFrame::Event(_)
    ));
}

/// A peek can answer with the session's own rows instead of its event ring. The rows must be
/// the CHILD's - the caller's own would be a frame with undetectable wrong contents - and must
/// carry their bodies, or the answer is the announcement the ring already had. Never both.
#[test]
fn a_peek_can_ask_for_rows_and_gets_the_session_it_names() {
    let registry = Registry::new();
    let wiring = SessionWiring::default();
    let parent = registry
        .create("s-parent", "parent", wiring.clone())
        .expect("create");
    let child = registry.create("s-child", "child", wiring).expect("create");
    child.publish(turn_started("t2"));
    // A row, announced and then given its body - the same two steps the daemon performs.
    child.publish(appended("s-child.0", "user"));
    child.publish(content("s-child.0", "a child's own words"));

    let (a, b) = UnixStream::pair().expect("pair");
    let reg = registry.clone();
    let _server = std::thread::spawn(move || {
        let _ = serve_conn(reg, a);
    });
    let mut w = FrameWriter::new(b.try_clone().expect("clone"));
    let mut r = FrameReader::new(b);

    w.write(&ClientFrame::Attach {
        protocol_version: PROTOCOL_VERSION,
        session_id: "s-parent".into(),
        since_seq: 0,
        kind: "tui".into(),
        identity: "test".into(),
        caps: Caps::default(),
    })
    .expect("attach");
    assert!(matches!(
        r.read::<ServerFrame>().expect("hello"),
        ServerFrame::Hello { .. }
    ));

    w.write(&ClientFrame::Peek {
        session_id: "s-child".into(),
        shape: PeekShape::Rows,
    })
    .expect("peek");
    match r.read::<ServerFrame>().expect("peeked") {
        ServerFrame::Peeked {
            session_id,
            events,
            snapshot,
            ..
        } => {
            assert_eq!(
                session_id, "s-child",
                "the answer names the session that was asked for, not the one that asked"
            );
            assert!(
                events.is_empty(),
                "the shapes are alternatives rather than a pair: one session must not travel \
                 twice in one frame, or a head is free to draw it twice: {events:?}"
            );
            let snap = snapshot.expect("rows were asked for and no snapshot came");
            assert_eq!(snap.session_id, "s-child");
            let row = snap
                .items
                .iter()
                .find(|it| it.item_id == "s-child.0")
                .expect("the child's own row is in the child's snapshot");
            // The body, which is the one thing this shape exists to deliver.
            let text = match row.item.as_ref() {
                Some(letibot_transcript::TranscriptItem::User { parts, .. }) => parts
                    .iter()
                    .find_map(|p| match p {
                        letibot_transcript::UserPart::Text { text } => Some(text.clone()),
                        _ => None,
                    })
                    .unwrap_or_default(),
                other => panic!("expected the child's user row, got {other:?}"),
            };
            assert_eq!(
                text, "a child's own words",
                "the row arrived without its body — which is the announcement the ring already \
                 carried, wearing the fix's frame name"
            );
        }
        other => panic!("expected Peeked, got {other:?}"),
    }

    // And this is still a READ: the parent's own stream carries on untouched.
    parent.publish(warn("still here"));
    assert!(matches!(
        r.read::<ServerFrame>().expect("parent event"),
        ServerFrame::Event(_)
    ));
}

/// A peek at a session this daemon does not hold is a Rejected naming it, never an empty
/// `Peeked` - which would read as "this subagent said nothing", a lie in the voice nobody can
/// tell from the truth.
#[test]
fn a_peek_at_an_unknown_session_is_rejected_by_name() {
    let registry = Registry::new();
    let _parent = registry
        .create("s-parent", "parent", SessionWiring::default())
        .expect("create");

    let (a, b) = UnixStream::pair().expect("pair");
    let reg = registry.clone();
    let _server = std::thread::spawn(move || {
        let _ = serve_conn(reg, a);
    });
    let mut w = FrameWriter::new(b.try_clone().expect("clone"));
    let mut r = FrameReader::new(b);

    w.write(&ClientFrame::Attach {
        protocol_version: PROTOCOL_VERSION,
        session_id: "s-parent".into(),
        since_seq: 0,
        kind: "tui".into(),
        identity: "test".into(),
        caps: Caps::default(),
    })
    .expect("attach");
    assert!(matches!(
        r.read::<ServerFrame>().expect("hello"),
        ServerFrame::Hello { .. }
    ));

    w.write(&ClientFrame::Peek {
        session_id: "s-absent".into(),
        shape: PeekShape::Events,
    })
    .expect("peek");
    match r.read::<ServerFrame>().expect("rejected") {
        ServerFrame::Rejected { reason, .. } => {
            assert!(reason.contains("s-absent"), "{reason}");
        }
        other => panic!("expected Rejected, got {other:?}"),
    }
}

/// A head asks for the settings its session runs under and gets what the harness last
/// published, or nothing if it has not published. A later publish is pushed too. The
/// connection does not move either way.
#[test]
fn settings_are_answered_from_what_the_harness_published() {
    let registry = Registry::new();
    let wiring = SessionWiring::default();
    let hub = registry.create("s-1", "one", wiring).expect("create");
    hub.publish(turn_started("t1"));

    let (a, b) = UnixStream::pair().expect("pair");
    let reg = registry.clone();
    let _server = std::thread::spawn(move || {
        let _ = serve_conn(reg, a);
    });
    let mut w = FrameWriter::new(b.try_clone().expect("clone"));
    let mut r = FrameReader::new(b);
    w.write(&ClientFrame::Attach {
        protocol_version: PROTOCOL_VERSION,
        session_id: "s-1".into(),
        since_seq: 0,
        kind: "tui".into(),
        identity: "test".into(),
        caps: Caps::default(),
    })
    .expect("attach");
    assert!(matches!(
        r.read::<ServerFrame>().expect("hello"),
        ServerFrame::Hello { .. }
    ));

    // Nothing published yet: an empty list, not a refusal.
    w.write(&ClientFrame::Settings).expect("settings");
    match r.read::<ServerFrame>().expect("settings") {
        ServerFrame::Settings { rows } => assert!(rows.is_empty()),
        other => panic!("expected Settings, got {other:?}"),
    }

    // The harness publishes, and the change is pushed to this head without it asking - then the
    // ask of its own is answered with the same rows.
    registry.set_settings(
        "s-1",
        vec![letibot_sessionlog::protocol::SettingRow {
            tools: Vec::new(),
            key: "mode".into(),
            value: "automode".into(),
            source: "project store (modes.tsv)".into(),
            editable: "/mode NAME".into(),
            choices: vec!["automode".into(), "automode-edits".into()],
        }],
    );
    let rows_of = |frame: ServerFrame| match frame {
        ServerFrame::Settings { rows } => rows,
        other => panic!("expected Settings, got {other:?}"),
    };
    let pushed = rows_of(r.read::<ServerFrame>().expect("the push"));
    assert_eq!(pushed.len(), 1);
    assert_eq!(pushed[0].key, "mode");
    assert_eq!(pushed[0].value, "automode");
    w.write(&ClientFrame::Settings).expect("settings");
    let answered = rows_of(r.read::<ServerFrame>().expect("settings"));
    assert_eq!(answered.len(), 1);
    assert_eq!(answered[0].key, "mode");
    assert_eq!(answered[0].value, "automode");

    // Still seated on s-1: a live event arrives on the same stream.
    hub.publish(delta("t1", "still here"));
    assert!(matches!(
        r.read::<ServerFrame>().expect("event"),
        ServerFrame::Event(_)
    ));
}

/// A peer that never sends a newline must not grow the daemon's buffer: the first frame is read
/// before any other check, so this is the cheapest way to take the daemon's memory.
#[test]
fn an_overlong_first_frame_is_refused_not_buffered() {
    use std::io::Write;
    let (_hub, server) = start("overlong");
    let stream = UnixStream::connect(server.path()).unwrap();
    let mut flood = stream.try_clone().unwrap();
    let (stop_tx, stop_rx) = std::sync::mpsc::channel::<()>();
    let writer = std::thread::spawn(move || {
        let chunk = vec![b'x'; 1 << 20];
        for _ in 0..64 {
            if flood.write_all(&chunk).is_err() {
                break;
            }
        }
        // Holds the socket open, so only the daemon can end the exchange.
        let _ = stop_rx.recv_timeout(PATIENCE);
    });
    stream
        .set_read_timeout(Some(Duration::from_secs(30)))
        .unwrap();
    let mut r = FrameReader::new(stream);
    let got = r.read::<ServerFrame>();
    let _ = stop_tx.send(());
    let _ = writer.join();
    match got {
        Ok(ServerFrame::Bye { reason }) => {
            assert!(
                reason.contains("bytes"),
                "the Bye names the limit: {reason}"
            )
        }
        Err(letibot_sessionlog::wire::WireError::Eof) => {}
        Err(letibot_sessionlog::wire::WireError::Io(e))
            if matches!(
                e.kind(),
                std::io::ErrorKind::ConnectionReset | std::io::ErrorKind::BrokenPipe
            ) => {}
        other => panic!("the daemon kept reading a line with no end: {other:?}"),
    }
    server.shutdown();
}

/// The `Hello` a pre-75 head is sent decodes against that head's own enums: a peer's row and a
/// parked turn are the two values it has no arm for, and either one failed the whole attach.
#[test]
fn old_head_hello_snapshot_decodes_with_peer_speaker() {
    use letibot_sessionlog::event::TurnPark;
    use letibot_transcript::{Speaker, TranscriptItem, UserPart};

    // The pre-75 spellings, frozen: no `peer`, no `parked`, no catch-all.
    #[derive(serde::Deserialize, Debug)]
    #[serde(rename_all = "snake_case")]
    #[allow(dead_code)]
    enum OldSpeaker {
        Operator,
        Agent,
    }
    #[derive(serde::Deserialize, Debug)]
    #[serde(tag = "state", rename_all = "snake_case")]
    #[allow(dead_code)]
    enum OldTurnState {
        Running,
        Finished {},
        Interrupted { reason: String, partial_kept: bool },
        Failed { error: String, partial_kept: bool },
    }

    let (hub, server) = start("old-hello");
    hub.publish(SessionEvent::TranscriptAppended {
        item_id: "p1".into(),
        kind: "user".into(),
        ledger_head: "beef".into(),
        item: Some(Box::new(TranscriptItem::User {
            parts: vec![UserPart::Text {
                text: "from a peer".into(),
            }],
            speaker: Speaker::Peer {
                from: "cc@rano".into(),
            },
        })),
        body_bytes: 0,
    });
    hub.publish(turn_started("t1"));
    hub.publish(SessionEvent::TurnInterrupted {
        turn_id: "t1".into(),
        reason: "usage limit".into(),
        partial_kept: true,
        park: Some(TurnPark {
            model: "glm".into(),
            until_ms: 1,
            retry_at_ms: None,
        }),
    });

    let hello = |version: u32| -> serde_json::Value {
        let stream = UnixStream::connect(server.path()).unwrap();
        let mut w = FrameWriter::new(stream.try_clone().unwrap());
        w.write(&ClientFrame::Attach {
            protocol_version: version,
            session_id: "s".into(),
            since_seq: 0,
            kind: "tui".into(),
            identity: "old".into(),
            caps: Caps::default(),
        })
        .unwrap();
        let mut r = FrameReader::new(stream);
        let v: serde_json::Value = r.read().unwrap();
        let _ = w.write(&ClientFrame::Detach);
        v
    };

    let current = hello(PROTOCOL_VERSION);
    let snap = &current["snapshot"];
    assert_eq!(
        snap["items"][0]["item"]["speaker"]["peer"]["from"],
        "cc@rano"
    );
    assert_eq!(snap["turn"]["state"]["state"], "parked", "{snap}");

    let old = hello(70);
    let snap = &old["snapshot"];
    let speaker: OldSpeaker = serde_json::from_value(snap["items"][0]["item"]["speaker"].clone())
        .expect("a pre-75 head decodes the row's speaker");
    assert!(
        matches!(speaker, OldSpeaker::Agent),
        "a peer is never the operator"
    );
    let state: OldTurnState = serde_json::from_value(snap["turn"]["state"].clone())
        .expect("a pre-75 head decodes the turn's state");
    assert!(
        matches!(
            state,
            OldTurnState::Interrupted {
                partial_kept: true,
                ..
            }
        ),
        "{state:?}"
    );
    server.shutdown();
}

/// A peek at a session the daemon does not hold answers with its STORED rows when rows were
/// asked for, and opens no hub on the way: the read-only half of the contract R584 needs.
#[test]
fn a_peek_reads_a_stored_sessions_rows_without_opening_it() {
    struct Disk;
    impl SessionSource for Disk {
        fn list(&self) -> Vec<StoredBrief> {
            vec![StoredBrief {
                session_id: "s-shadow".into(),
                title: "shadow · turn_end on".into(),
                items: 1,
                last_activity_ms: 1_788_990_321_957,
                wiring: SessionWiring::default(),
                parent_session_id: Some("s-parent".into()),
                context_tokens: None,
                context_cached: None,
                stored_end: None,
                nags_paused: None,
                waits_on_operator: 0,
                pending: Vec::new(),
                slug: String::new(),
                role: letibot_sessionlog::SHADOW_SEAT.into(),
                origin: letibot_sessionlog::SessionOrigin::Shadow,
                forked_from: None,
            }]
        }
    }
    struct Rows;
    impl RowSource for Rows {
        fn row_body(&self, _session_id: &str, _row: usize) -> Option<String> {
            None
        }
        fn row_items(
            &self,
            session_id: &str,
            from: usize,
            count: usize,
        ) -> Vec<(usize, letibot_sessionlog::view::SnapshotItem)> {
            if session_id != "s-shadow" || from > 0 || count == 0 {
                return Vec::new();
            }
            vec![(
                0,
                letibot_sessionlog::view::SnapshotItem {
                    citations: Vec::new(),
                    item_id: "s-shadow.0".into(),
                    kind: "offer".into(),
                    ledger_head: "beef".into(),
                    ts: 0,
                    item: Some(letibot_transcript::TranscriptItem::Offer {
                        kind: letibot_transcript::OfferKind::Shadow,
                        title: "turn_end · none".into(),
                        body: "nothing owed".into(),
                    }),
                },
            )]
        }
    }

    let registry = Registry::new();
    let parent = registry
        .create("s-parent", "parent", SessionWiring::default())
        .expect("create");
    registry.set_source(Arc::new(Disk));
    registry.set_row_source(Arc::new(Rows));

    let (a, b) = UnixStream::pair().expect("pair");
    let reg = registry.clone();
    let _server = std::thread::spawn(move || {
        let _ = serve_conn(reg, a);
    });
    let mut w = FrameWriter::new(b.try_clone().expect("clone"));
    let mut r = FrameReader::new(b);
    w.write(&ClientFrame::Attach {
        protocol_version: PROTOCOL_VERSION,
        session_id: "s-parent".into(),
        since_seq: 0,
        kind: "tui".into(),
        identity: "test".into(),
        caps: Caps::default(),
    })
    .expect("attach");
    assert!(matches!(
        r.read::<ServerFrame>().expect("hello"),
        ServerFrame::Hello { .. }
    ));

    w.write(&ClientFrame::Peek {
        session_id: "s-shadow".into(),
        shape: PeekShape::Rows,
    })
    .expect("peek");
    match r.read::<ServerFrame>().expect("peeked") {
        ServerFrame::Peeked {
            session_id,
            events,
            snapshot,
            ..
        } => {
            assert_eq!(session_id, "s-shadow");
            assert!(events.is_empty(), "{events:?}");
            let snap = snapshot.expect("the stored rows came back");
            assert_eq!(snap.items.len(), 1, "{:?}", snap.items);
            assert_eq!(snap.items[0].item_id, "s-shadow.0");
        }
        other => panic!("expected Peeked, got {other:?}"),
    }
    assert!(
        registry.get("s-shadow").is_none(),
        "a read-only peek opened the stored session's hub"
    );
    parent.publish(warn("still here"));
    assert!(matches!(
        r.read::<ServerFrame>().expect("parent event"),
        ServerFrame::Event(_)
    ));
}

/// Below the oldest head `compat` translates for, the attach is refused by name, not served a
/// snapshot that fails the head's decoder.
#[test]
fn a_head_below_the_translated_floor_is_refused_by_name() {
    let (_hub, server) = start("floor");
    let stream = UnixStream::connect(server.path()).unwrap();
    let mut w = FrameWriter::new(stream.try_clone().unwrap());
    w.write(&ClientFrame::Attach {
        protocol_version: letibot_sessionlog::OLDEST_HEAD - 1,
        session_id: "s".into(),
        since_seq: 0,
        kind: "tui".into(),
        identity: "ancient".into(),
        caps: Caps::default(),
    })
    .unwrap();
    let f: ServerFrame = FrameReader::new(stream).read().unwrap();
    let ServerFrame::Bye { reason } = f else {
        panic!("expected a refusal, got {f:?}");
    };
    assert!(
        reason.contains(&PROTOCOL_VERSION.to_string())
            && reason.contains(&(letibot_sessionlog::OLDEST_HEAD - 1).to_string()),
        "the refusal names both builds: {reason}"
    );
    server.shutdown();
}
