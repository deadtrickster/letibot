//! A `/reseat` reaches the model, in a turn of its own. The operator's report after
//! re-seating a session: the nag reached the model and it started nagging them, so the
//! re-seat's own result has to reach the model too, and start the turn.
//!
//! And the other half of it (R485): a child nothing is running gets NO such turn. Its
//! conversation ends on the `[parent]` brief it was spawned with, so "carry on" is that
//! brief again - the reseat of an abandoned child re-ran the child's task, on this
//! daemon's model, from a card a person only meant to look at.

use letibot_harnessd::config::Config;
use letibot_harnessd::harness::{ForkTail, Harness};
use letibot_harnessd::sessions::{Outcome, Sessions};
use letibot_harnessd::{Dialect, Parts};
use letibot_sessionlog::SessionEvent;
use letibot_sessionlog::hub::{CommandKind, DAEMON_SUBMITTER, Hub, QueuedCommand};
use letibot_sessionlog::registry::{Registry, SessionWiring};
use letibot_transcript::{Speaker, TranscriptItem, UserPart};
use letibot_turn::CompactionOutcome;

mod support;

use support::canned;
use support::qwen::{IM_END, THINK_CLOSE, spoken};

struct TempDir(std::path::PathBuf);

impl TempDir {
    fn new(tag: &str) -> TempDir {
        let p = letibot_sessionlog::testing::scratch(&format!("harnessd-reseat-turn-{tag}"));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).expect("temp dir");
        TempDir(p)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn config(store: &std::path::Path, session_id: &str, workspace: &std::path::Path) -> Config {
    let mut cfg = Config::for_this_box(workspace);
    cfg.dialect = Dialect::Qwen;
    // The operator's own `providers.toml` and `permission.json` are not this test's business.
    cfg.web_search = None;
    cfg.permission = Vec::new();
    cfg.http_retries = 0;
    cfg.store = Some(store.to_path_buf());
    cfg.session_id = session_id.to_string();
    cfg.vocab_gguf = support::vocab::gguf();
    cfg
}

fn a_plain_answer(vocab: &letibot_tokencore::Vocab, answer: &str) -> canned::Reply {
    let thought = vocab.tokenize_text("thinking").expect("tokenizes");
    let answer_ids = vocab.tokenize_text(answer).expect("tokenizes");
    let mut frames = vec![canned::Frame::Progress {
        total: 30,
        processed: 30,
    }];
    frames.extend(spoken(vocab, &thought));
    frames.extend(spoken(vocab, &[THINK_CLOSE]));
    frames.extend(spoken(vocab, &answer_ids));
    frames.extend(spoken(vocab, &[IM_END]));
    frames.push(canned::Frame::Final {
        stop_type: "eos",
        n_decoded: (thought.len() + answer_ids.len() + 2) as u64,
        n_prompt: 30,
        cache_n: 0,
    });
    canned::Reply::Frames(frames)
}

fn wiring(cfg: &Config) -> SessionWiring {
    SessionWiring {
        model: cfg.model.clone(),
        dialect: "qwen".into(),
        endpoint: "http://127.0.0.1:1".into(),
        workspace: cfg.workspace.display().to_string(),
    }
}

/// The model is told it was re-seated, and answers - and the stale notice is gone. Asserted
/// on the conversation itself
#[test]
fn a_reseat_tells_the_model_and_starts_its_turn() {
    let Some(_) = letibot_harnessd::vocab_gguf() else {
        return;
    };
    let dir = TempDir::new("store");
    let ws = TempDir::new("ws");
    let store = dir.0.join("sessions.db");
    let id = "s-reseat-turn";
    let seated = config(&store, id, &ws.0);
    let parts = Parts::load(&seated).expect("the vocabulary must load");
    *parts.mode_store.write().unwrap() = letibot_harnessd::modes::ModeStore::default();

    // Seated under an older prompt, with a row behind it so the next open resumes. Opened
    // straight through `Harness`, so the prompt is exactly this text - the daemon below
    // composes its own from `prompts.toml`, which is the build that moved on.
    {
        let mut older = seated.clone();
        older.system = "the prompt this session was seated with, several builds ago".into();
        let hub = Hub::new(id);
        let registry = Registry::of(hub.clone());
        let mut h = Harness::open_with_registry(&parts, older, hub, None, None, registry)
            .expect("the session opens");
        let outcome = CompactionOutcome {
            turn_id: format!("{}#seed", h.transcript_id()),
            summary: "the work so far".into(),
            tool_calls: 0,
            truncated: false,
            cached_tokens: 0,
            reusable: 0,
            generated_tokens: 0,
            budget: None,
            fidelity: None,
        };
        h.fork_to_summary(&outcome, None, None, ForkTail::NONE)
            .expect("the seed fork lands");
    }

    // The restart: this daemon composes the current prompt for the same seat.
    let serv =
        canned::Canned::serve_replies(vec![a_plain_answer(&parts.vocab, "re-seat noted")], 1);
    let mut now = seated.clone();
    now.endpoint = serv.endpoint.clone();
    let registry = Registry::new();
    registry
        .create(id, "a session", wiring(&now))
        .expect("the session is created");
    let mut sessions =
        Sessions::open_first(&parts, now, registry.clone()).expect("the daemon opens");
    assert!(
        registry.stale_prefix(id).is_some(),
        "the fixture must be a session speaking a stale prompt, or the re-seat proves nothing"
    );

    let out = sessions.dispatch(
        id,
        &QueuedCommand {
            head_id: DAEMON_SUBMITTER.into(),
            identity: "dead".into(),
            client_request_id: "reseat-1".into(),
            at_seq: 0,
            enqueued_ms: 0,
            kind: CommandKind::Reseat { summarise: false },
        },
    );
    assert!(
        matches!(out, Outcome::Compacted(_)),
        "the re-seat itself is reported as it always was"
    );
    assert_eq!(
        registry.stale_prefix(id),
        None,
        "a re-seated session is no longer stale"
    );

    let items = sessions
        .harness_of(id)
        .expect("the session is open")
        .items()
        .to_vec();
    let told = items
        .iter()
        .position(|i| match i {
            TranscriptItem::User {
                speaker: Speaker::Agent,
                parts,
            } => parts
                .iter()
                .any(|p| matches!(p, UserPart::Text { text } if text.starts_with("[reseat] "))),
            _ => false,
        })
        .unwrap_or_else(|| {
            panic!("the model was never told it was re-seated, so it goes on asking: {items:?}")
        });
    let TranscriptItem::User { parts, .. } = &items[told] else {
        unreachable!()
    };
    let text = parts
        .iter()
        .find_map(|p| match p {
            UserPart::Text { text } => Some(text.as_str()),
            _ => None,
        })
        .expect("the row has text");
    // It says the prompt was updated and to carry on - and does not name `/reseat`, which only
    // planted the request it meant to stop.
    assert!(
        text.starts_with("[reseat] Your system prompt and tools were updated")
            && text.ends_with("Carry on.")
            && !text.contains("/reseat"),
        "{text}"
    );
    assert!(
        items[told + 1..]
            .iter()
            .any(|i| matches!(i, TranscriptItem::Assistant { text, .. } if text.contains("re-seat noted"))),
        "the turn has to RUN — a row nobody answers is the silence this replaces: {items:?}"
    );

    // And the head was told too, as before.
    let hub = registry.get(id).expect("the hub");
    assert!(
        hub.retained().iter().any(|e| matches!(&e.event,
            SessionEvent::Warning { code, .. } if code == "reseated")),
        "the head's `reseated` row is still said"
    );
}

/// A `subagent_run` row for `child`, as a spawn writes it and a settlement then moves it: `state`
/// is what became of the child and `instance` the daemon that was running it. `beating` also
/// records that instance's daemon as up, which is the whole of what `restart::is_running` reads.
fn record_a_child(
    store: &std::path::Path,
    child: &str,
    state: &str,
    instance: &str,
    beating: bool,
) {
    let store = letibot_tokencore::store::Store::open(store).expect("the store opens");
    let now = letibot_sessionlog::registry::now_ms();
    if beating {
        store
            .life_started(instance, now)
            .expect("the daemon's life row lands");
    }
    store
        .put_subagent_run(&letibot_tokencore::store::SubagentRun {
            child_id: child.into(),
            parent_id: "s-its-parent".into(),
            state: state.into(),
            prompt: "look at this environment and report what you find".into(),
            spec_json: "{}".into(),
            instance: instance.into(),
            resumes: 0,
            outcome: Some("it was not brought back after a daemon restart".into()),
            later_answer: None,
            delivered: false,
            stopped_by: None,
            started_ms: now.saturating_sub(120_000),
            updated_ms: now.saturating_sub(60_000),
        })
        .expect("the row lands");
}

/// The codes said on this session's log.
fn said(hub: &Hub) -> Vec<String> {
    hub.retained()
        .iter()
        .filter_map(|e| match &e.event {
            SessionEvent::Warning { code, .. } => Some(code.clone()),
            _ => None,
        })
        .collect()
}

/// A session seated under an older prompt, with a row behind it so the next open resumes - the
/// seed every test in this file starts from.
fn seat_under_an_older_prompt(parts: &Parts, seated: &Config, id: &str) {
    let mut older = seated.clone();
    older.system = "the prompt this session was seated with, several builds ago".into();
    let hub = Hub::new(id);
    let registry = Registry::of(hub.clone());
    let mut h = Harness::open_with_registry(parts, older, hub, None, None, registry)
        .expect("the session opens");
    let outcome = CompactionOutcome {
        turn_id: format!("{}#seed", h.transcript_id()),
        summary: "the work so far".into(),
        tool_calls: 0,
        truncated: false,
        cached_tokens: 0,
        reusable: 0,
        generated_tokens: 0,
        budget: None,
        fidelity: None,
    };
    h.fork_to_summary(&outcome, None, None, ForkTail::NONE)
        .expect("the seed fork lands");
}

/// A child nobody is running: its row says `abandoned`, so nothing carries on in its session.
/// Reseating it carries the conversation across and runs NOTHING - no request to the model, no
/// row telling the model to carry on - and says on the log what happened instead.
#[test]
fn a_reseat_of_a_child_nothing_runs_carries_and_starts_no_turn() {
    let Some(_) = letibot_harnessd::vocab_gguf() else {
        return;
    };
    let dir = TempDir::new("idle-child-store");
    let ws = TempDir::new("idle-child-ws");
    let store = dir.0.join("sessions.db");
    let id = "s-idle-child";
    let seated = config(&store, id, &ws.0);
    let parts = Parts::load(&seated).expect("the vocabulary must load");
    *parts.mode_store.write().unwrap() = letibot_harnessd::modes::ModeStore::default();

    seat_under_an_older_prompt(&parts, &seated, id);
    // The child this daemon no longer runs: recorded at its spawn, abandoned since, and its
    // daemon's life row long stopped (none is written here, which is the same fact).
    record_a_child(&store, id, "abandoned", "d-1-1-0", false);

    let serv = canned::Canned::serve_replies(vec![a_plain_answer(&parts.vocab, "back again")], 1);
    let mut now = seated.clone();
    now.endpoint = serv.endpoint.clone();
    let registry = Registry::new();
    registry
        .create_under(
            id,
            "a child nobody is running",
            wiring(&now),
            Some("s-its-parent".into()),
        )
        .expect("the session is created");
    let mut sessions =
        Sessions::open_first(&parts, now, registry.clone()).expect("the daemon opens");

    // R485's first half: the reseat card is not raised for it. `prefix_stale` is the code a head
    // turns into the card, and the sentence is filed under its own instead.
    assert_eq!(
        registry.stale_prefix(id),
        None,
        "a child nothing is running is not asked whether to reseat"
    );
    let hub = registry.get(id).expect("the hub");
    assert!(
        said(&hub).iter().any(|c| c == "prefix_stale_idle"),
        "the finding is still on the record, under its own word: {:?}",
        said(&hub)
    );
    assert!(
        !said(&hub).iter().any(|c| c == "prefix_stale"),
        "and not under the card's word: {:?}",
        said(&hub)
    );

    let out = sessions.dispatch(
        id,
        &QueuedCommand {
            head_id: DAEMON_SUBMITTER.into(),
            identity: "dead".into(),
            client_request_id: "reseat-idle".into(),
            at_seq: 0,
            enqueued_ms: 0,
            kind: CommandKind::Reseat { summarise: false },
        },
    );
    assert!(
        matches!(out, Outcome::Compacted(_)),
        "the reseat itself lands as it always did"
    );
    assert!(
        serv.request_sizes().is_empty(),
        "the model was never asked, so it cannot carry on: {:?}",
        serv.request_sizes()
    );
    let items = sessions
        .harness_of(id)
        .expect("the session is open")
        .items()
        .to_vec();
    assert!(
        !items.iter().any(|i| match i {
            TranscriptItem::User {
                speaker: Speaker::Agent,
                parts,
            } => parts
                .iter()
                .any(|p| matches!(p, UserPart::Text { text } if text.starts_with("[reseat] "))),
            _ => false,
        }),
        "no row telling the model to carry on: {items:?}"
    );
    assert!(
        !items
            .iter()
            .any(|i| matches!(i, TranscriptItem::Assistant { .. })),
        "and no turn was run, so nothing answered: {items:?}"
    );
    assert!(
        said(&hub).iter().any(|c| c == "reseat_idle"),
        "the log says the reseat ran nothing, rather than looking dropped: {:?}",
        said(&hub)
    );
    assert!(
        said(&hub).iter().any(|c| c == "reseated"),
        "the carry is still reported as it always was"
    );
}

/// The other side of the same door: a child a daemon IS running is re-seated as it always was -
/// the card is raised and the reseat's turn runs. This is the fixture the first test in this file
/// had, with the row a live child's spawn leaves behind.
#[test]
fn a_reseat_of_a_child_still_running_behaves_as_before() {
    let Some(_) = letibot_harnessd::vocab_gguf() else {
        return;
    };
    let dir = TempDir::new("live-child-store");
    let ws = TempDir::new("live-child-ws");
    let store = dir.0.join("sessions.db");
    let id = "s-live-child";
    let seated = config(&store, id, &ws.0);
    let parts = Parts::load(&seated).expect("the vocabulary must load");
    *parts.mode_store.write().unwrap() = letibot_harnessd::modes::ModeStore::default();

    seat_under_an_older_prompt(&parts, &seated, id);
    // Recorded by the daemon that is up now, and beating: a thread of this box has it.
    let registry = Registry::new();
    record_a_child(
        &store,
        id,
        "running",
        registry.instance(),
        /* beating = */ true,
    );

    let serv =
        canned::Canned::serve_replies(vec![a_plain_answer(&parts.vocab, "re-seat noted")], 1);
    let mut now = seated.clone();
    now.endpoint = serv.endpoint.clone();
    registry
        .create_under(
            id,
            "a child that is running",
            wiring(&now),
            Some("s-its-parent".into()),
        )
        .expect("the session is created");
    let mut sessions =
        Sessions::open_first(&parts, now, registry.clone()).expect("the daemon opens");
    assert!(
        registry.stale_prefix(id).is_some(),
        "a session speaking a stale prompt is asked about it, running child or not"
    );

    sessions.dispatch(
        id,
        &QueuedCommand {
            head_id: DAEMON_SUBMITTER.into(),
            identity: "dead".into(),
            client_request_id: "reseat-live".into(),
            at_seq: 0,
            enqueued_ms: 0,
            kind: CommandKind::Reseat { summarise: false },
        },
    );
    assert!(
        !serv.request_sizes().is_empty(),
        "the turn telling the model still runs for a child that is running"
    );
    let items = sessions
        .harness_of(id)
        .expect("the session is open")
        .items()
        .to_vec();
    assert!(
        items
            .iter()
            .any(|i| matches!(i, TranscriptItem::Assistant { text, .. } if text.contains("re-seat noted"))),
        "and its answer is in the transcript: {items:?}"
    );
}

/// The operator's choice to re-seat at the next compaction, on a local door: the choice is on
/// the session row and hides the card, a turn before the fold keeps the old prompt, and the
/// fold rebuilds message 0 and spends the choice.
#[test]
fn a_reseat_at_compaction_choice_waits_for_the_next_fold_on_a_local_door() {
    let Some(_) = letibot_harnessd::vocab_gguf() else {
        return;
    };
    let dir = TempDir::new("local-pending-store");
    let ws = TempDir::new("local-pending-ws");
    let store = dir.0.join("sessions.db");
    let id = "s-local-pending";
    let seated = config(&store, id, &ws.0);
    let parts = Parts::load(&seated).expect("the vocabulary must load");
    *parts.mode_store.write().unwrap() = letibot_harnessd::modes::ModeStore::default();
    seat_under_an_older_prompt(&parts, &seated, id);
    let serv = canned::Canned::serve_replies(
        vec![
            a_plain_answer(&parts.vocab, "still running"),
            a_plain_answer(&parts.vocab, "## Objective\n- the work so far"),
        ],
        2,
    );
    let mut now = seated.clone();
    now.endpoint = serv.endpoint.clone();
    let registry = Registry::new();
    registry
        .create(id, "a session", wiring(&now))
        .expect("the session is created");
    let mut sessions =
        Sessions::open_first(&parts, now, registry.clone()).expect("the daemon opens");
    assert!(registry.stale_prefix(id).is_some(), "the fixture is stale");
    let hub = registry.get(id).expect("the hub");
    let _head = hub.attach(
        "tui",
        "test-head",
        letibot_sessionlog::protocol::Caps::default(),
        0,
    );
    let before = sessions
        .harness_of(id)
        .expect("the session is open")
        .config()
        .system
        .clone();
    let out = sessions.dispatch(
        id,
        &QueuedCommand {
            head_id: DAEMON_SUBMITTER.into(),
            identity: "dead".into(),
            client_request_id: "pending-1".into(),
            at_seq: 0,
            enqueued_ms: 0,
            kind: CommandKind::ReseatAtCompaction,
        },
    );
    assert!(matches!(out, Outcome::Ignored), "the choice is recorded");
    assert!(
        letibot_tokencore::store::Store::open(&store)
            .unwrap()
            .reseat_at_compaction(id)
            .unwrap(),
        "the choice is on the session row"
    );
    assert!(registry.reseat_at_compaction(id));
    assert_eq!(registry.stale_prefix(id), None, "the card is hidden");
    assert!(
        said(&hub).iter().any(|c| c == "reseat_at_compaction"),
        "the head is told the pending state: {:?}",
        said(&hub)
    );

    sessions
        .submit_operator(id, "carry on")
        .expect("the turn runs");
    let h = sessions.harness_of(id).expect("the session is open");
    assert_eq!(
        h.config().system,
        before,
        "a pending choice waits for the fold instead of reseating before the turn"
    );

    sessions.compact(id).expect("the fold lands");
    let h = sessions.harness_of(id).expect("the session is open");
    assert_ne!(h.config().system, before, "the fold moved the prompt");
    assert!(!h.config().system.contains("several builds ago"));
    assert!(
        !letibot_tokencore::store::Store::open(&store)
            .unwrap()
            .reseat_at_compaction(id)
            .unwrap(),
        "the fold spent the choice"
    );
    assert!(!registry.reseat_at_compaction(id));
}

/// `/reseat now` runs immediately and clears the pending choice on the session row.
#[test]
fn a_reseat_now_clears_the_pending_choice_on_a_local_door() {
    let Some(_) = letibot_harnessd::vocab_gguf() else {
        return;
    };
    let dir = TempDir::new("local-clear-store");
    let ws = TempDir::new("local-clear-ws");
    let store = dir.0.join("sessions.db");
    let id = "s-local-clear";
    let seated = config(&store, id, &ws.0);
    let parts = Parts::load(&seated).expect("the vocabulary must load");
    *parts.mode_store.write().unwrap() = letibot_harnessd::modes::ModeStore::default();
    seat_under_an_older_prompt(&parts, &seated, id);
    let serv =
        canned::Canned::serve_replies(vec![a_plain_answer(&parts.vocab, "re-seat noted")], 1);
    let mut now = seated.clone();
    now.endpoint = serv.endpoint.clone();
    let registry = Registry::new();
    registry
        .create(id, "a session", wiring(&now))
        .expect("the session is created");
    let mut sessions =
        Sessions::open_first(&parts, now, registry.clone()).expect("the daemon opens");
    sessions.dispatch(
        id,
        &QueuedCommand {
            head_id: DAEMON_SUBMITTER.into(),
            identity: "dead".into(),
            client_request_id: "pending-1".into(),
            at_seq: 0,
            enqueued_ms: 0,
            kind: CommandKind::ReseatAtCompaction,
        },
    );
    assert!(
        letibot_tokencore::store::Store::open(&store)
            .unwrap()
            .reseat_at_compaction(id)
            .unwrap()
    );
    let out = sessions.dispatch(
        id,
        &QueuedCommand {
            head_id: DAEMON_SUBMITTER.into(),
            identity: "dead".into(),
            client_request_id: "reseat-now".into(),
            at_seq: 0,
            enqueued_ms: 0,
            kind: CommandKind::Reseat { summarise: false },
        },
    );
    assert!(matches!(out, Outcome::Compacted(_)), "the re-seat lands");
    assert!(
        !letibot_tokencore::store::Store::open(&store)
            .unwrap()
            .reseat_at_compaction(id)
            .unwrap(),
        "/reseat now cleared the pending choice"
    );
    assert!(!registry.reseat_at_compaction(id));
    assert_eq!(registry.stale_prefix(id), None);
}
