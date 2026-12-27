//! An `announce` and an `fyi` to all ask nothing of their reader, so they start no turn in an idle
//! session: the line waits in the pen and is said under `[meanwhile]` at that session's next real
//! turn. Proved on a live session the way `room_bell_turn.rs` proves the bell: a real `Harness`
//! opened as a daemon opens one, with a canned model behind it, and the registry the worker reads.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use letibot_harnessd::config::Config;
use letibot_harnessd::harness::Parts;
use letibot_harnessd::{Dialect, Harness};
use letibot_room::client::Client;
use letibot_room::server::Server;
use letibot_room::{Request, Response, Room, Speaker};
use letibot_sessionlog::SessionEvent;
use letibot_sessionlog::hub::Hub;
use letibot_sessionlog::registry::{Registry, SessionWiring, Work, WorkOrIdle};
use letibot_transcript::{Speaker as Row, TranscriptItem};

mod support;

use support::canned;
use support::qwen::a_plain_answer_turn;

use support::wait::PATIENCE;

fn scratch(what: &str) -> PathBuf {
    let dir =
        letibot_testenv::temp_dir().join(format!("letibot-announce-{what}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("a directory of this test's own");
    dir
}

fn config(store: &std::path::Path, session: &str) -> Config {
    let mut cfg = Config::for_this_box("/tmp");
    cfg.dialect = Dialect::Qwen;
    cfg.http_retries = 0;
    cfg.store = Some(store.to_path_buf());
    cfg.session_id = session.to_string();
    cfg.room_link = true;
    cfg.vocab_gguf = support::vocab::gguf();
    cfg
}

/// Everything the session's log holds as a user row - the rows a prompt is built from, and the
/// only place a notice the model was handed can be asserted without a live model.
fn user_rows(hub: &Hub) -> Vec<(Row, String)> {
    hub.retained()
        .iter()
        .filter_map(|e| match &e.event {
            SessionEvent::TranscriptContent { item, .. }
            | SessionEvent::TranscriptAppended {
                item: Some(item), ..
            } => match &**item {
                TranscriptItem::User { speaker, parts } => Some((
                    speaker.clone(),
                    parts
                        .iter()
                        .filter_map(|p| match p {
                            letibot_transcript::UserPart::Text { text } => Some(text.as_str()),
                            _ => None,
                        })
                        .collect::<Vec<_>>()
                        .join("\n"),
                )),
                _ => None,
            },
            _ => None,
        })
        .collect()
}

/// The assistant's own answers - how a turn that RAN is told from one that was merely queued.
fn answers(hub: &Hub) -> Vec<String> {
    hub.retained()
        .iter()
        .filter_map(|e| match &e.event {
            SessionEvent::TranscriptContent { item, .. }
            | SessionEvent::TranscriptAppended {
                item: Some(item), ..
            } => match &**item {
                TranscriptItem::Assistant { text, .. } => Some(text.clone()),
                _ => None,
            },
            _ => None,
        })
        .collect()
}

/// Wait until a line naming `needle` is in the session's pen, and answer how many lines it holds.
/// Reading the pen is a hold and a put-back, so nothing is taken by the wait.
fn wait_for_line(session: &str, needle: &str) -> usize {
    let deadline = Instant::now() + PATIENCE;
    loop {
        let held = letibot_harnessd::room::wake::hold(session);
        let found = held.text().iter().any(|l| l.contains(needle));
        let n = held.lines.len();
        letibot_harnessd::room::wake::put_back(session, held.lines);
        if found {
            return n;
        }
        assert!(
            Instant::now() < deadline,
            "`{needle}` never reached `{session}`'s pen after {PATIENCE:?}"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// Take every wake already queued, so the next ring the test reads is the one it is about.
fn drain_the_bell(registry: &Registry) {
    for _ in 0..64 {
        match registry.next_work_until(Some(Instant::now())) {
            WorkOrIdle::Work(_) => continue,
            WorkOrIdle::Idle => return,
            WorkOrIdle::Closed => panic!("the registry closed under the test"),
        }
    }
}

/// Wait for this session to be rung - `Work::Woken`, the only thing that tells a worker something
/// inside the daemon woke this session and no head asked for it.
fn wait_for_a_wake(registry: &Registry, session: &str) {
    let deadline = Instant::now() + PATIENCE;
    loop {
        match registry.next_work_until(Some(deadline)) {
            WorkOrIdle::Work(Work::Woken(id)) if id == session => return,
            WorkOrIdle::Work(_) => continue,
            WorkOrIdle::Idle => panic!("nothing rang `{session}`'s bell"),
            WorkOrIdle::Closed => panic!("the registry closed under the test"),
        }
    }
}

/// A host-room `announce` reaches an idle session of another project as a note and rings nothing:
/// no bell, no turn, nothing in `woke`. The line waits in the pen, and the next real turn - a dm
/// here - says it under one `[meanwhile]` heading with the line that rang.
#[test]
fn an_announcement_rings_no_idle_session_and_rides_the_next_turn_as_meanwhile() {
    let Some(_) = letibot_harnessd::vocab_gguf() else {
        return;
    };
    let dir = scratch("turn");
    let store = dir.join("sessions.db");
    let socket = dir.join("room.sock");
    let session = "s-announce-turn";

    let server = Server::serve(&socket, Room::new()).expect("a room to talk to");
    // SAFETY: this binary holds one test, which sets the variable for the length of its own run;
    // `room::socket_path` is read once, when the harness opens below.
    unsafe { std::env::set_var(letibot_harnessd::room::SOCKET_ENV, &socket) };

    let mut cfg = config(&store, session);
    let parts = Parts::load(&cfg).expect("the vocabulary must load");
    // Held for the whole test: `Canned` owns the server thread and one dropped here would answer
    // nothing and read as a model that never replied.
    let canned = canned::Canned::serve_each(
        vec![a_plain_answer_turn(
            &parts.vocab,
            "nothing pending",
            "Standing by.",
            40,
        )],
        4,
    );
    cfg.endpoint = canned.endpoint.clone();
    let registry = Registry::new();
    let hub = registry.new_hub(session.to_string());
    registry
        .adopt(
            hub.clone(),
            session.to_string(),
            SessionWiring {
                model: cfg.model.clone(),
                dialect: "qwen".into(),
                endpoint: "http://127.0.0.1:1".into(),
                workspace: cfg.workspace.display().to_string(),
            },
            None,
        )
        .expect("the session is in the registry");
    let mut harness = Harness::open_with_registry(
        &parts,
        cfg.clone(),
        hub.clone(),
        None,
        None,
        registry.clone(),
    )
    .expect("the session opens");
    assert!(
        harness.runtime_handle().registry.get("room").is_some(),
        "a top-level session with a coordinator on the box is seated the `room` tool: {:?}",
        harness.runtime_handle().registry.names()
    );
    // Whatever opening the session rang is spent: what is asserted below is the bell the
    // announcement did not ring.
    drain_the_bell(&registry);
    let _ = letibot_harnessd::room::wake::hold(session);
    drain_the_bell(&registry);

    // Another session's line in the host room, which this session is NOT in: its own room is its
    // project's, so the announcement is owed to it as a note.
    let project = letibot_room::project_key(&cfg.workspace.display().to_string());
    let elsewhere = Client::connect_named(
        &socket,
        Speaker::top_level("s-elsewhere"),
        letibot_room::room_name(&server.name(), &project),
        Arc::new(|_: &letibot_room::Event| {}),
    )
    .expect("the other session joins the room");
    let said = elsewhere
        .request(&Request::Say {
            id: "an1".into(),
            room: letibot_room::HOST_ROOM.into(),
            text: "the box restarts at six".into(),
            to: None,
            thread: None,
            refs: Vec::new(),
            attachments: Vec::new(),
            kind: letibot_room::SayKind::Announce,
        })
        .expect("an announcement");
    match &said {
        Response::Said { woke, .. } => assert!(
            woke.is_empty(),
            "an announcement reported the seats it woke: {woke:?}"
        ),
        other => panic!("expected the line to be said: {other:?}"),
    }

    // ---- no turn ----------------------------------------------------------
    let held_now = wait_for_line(session, "the box restarts at six");
    assert_eq!(
        held_now, 1,
        "the announcement is the one line the pen holds"
    );
    assert!(
        matches!(
            registry.next_work_until(Some(Instant::now())),
            WorkOrIdle::Idle
        ),
        "a host-room announcement rang an idle session's bell, which is a turn it did not need"
    );
    let held = letibot_harnessd::room::wake::hold(session);
    assert!(
        held.cheap,
        "an announcement made the take a full turn: {held:?}"
    );
    let line = held
        .text()
        .into_iter()
        .find(|l| l.contains("the box restarts at six"))
        .unwrap_or_else(|| panic!("the announcement was not held for the session: {held:?}"));
    assert!(line.contains(", announce, passing by"), "{line}");
    letibot_harnessd::room::wake::put_back(session, held.lines);

    // ---- the next real turn ----------------------------------------------
    // A dm to the session is what wakes it: a line addressed to it, which it does have to answer.
    let dm = elsewhere
        .request(&Request::Say {
            id: "dm1".into(),
            room: String::new(),
            text: "who has the disk?".into(),
            to: Some(session.into()),
            thread: None,
            refs: Vec::new(),
            attachments: Vec::new(),
            kind: letibot_room::SayKind::Post,
        })
        .expect("a dm");
    assert!(matches!(dm, Response::Said { .. }), "{dm:?}");
    wait_for_a_wake(&registry, session);

    let ran = harness.wake().expect("a wake with a dm in it runs a turn");
    assert!(
        ran.is_some(),
        "`Harness::wake` answers `None` only when nothing had settled"
    );
    let rows = user_rows(&hub);
    let heard = rows
        .iter()
        .find(|(_, said)| said.contains("the box restarts at six"))
        .unwrap_or_else(|| {
            panic!("the announcement reached the model at its next turn: {rows:#?}")
        });
    assert_eq!(
        heard.0,
        Row::Agent,
        "in the harness's own voice, so a head does not draw it as the operator's words"
    );
    assert!(
        heard
            .1
            .starts_with("[meanwhile] 1 room message while you were idle:"),
        "the announcement was not said as a held note of the next turn: {}",
        heard.1
    );
    let announce_at = heard.1.find("the box restarts at six").expect("the note");
    let dm_at = heard.1.find("who has the disk?").expect("the dm");
    assert!(
        announce_at < dm_at,
        "the line that rang arrived before the note it carried: {}",
        heard.1
    );
    assert!(
        !answers(&hub).is_empty(),
        "the turn RAN: a wake that opened a turn and got no answer is the failure this rule names"
    );
    assert_eq!(
        letibot_harnessd::room::wake::waiting(session),
        0,
        "the bell was answered once"
    );

    drop(elsewhere);
    drop(harness);
    drop(server);
    let _ = std::fs::remove_dir_all(&dir);
}
