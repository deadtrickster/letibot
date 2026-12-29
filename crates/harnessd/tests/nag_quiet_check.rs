//! The idle plan-check that names nothing the model can act on is a RECORD, not a turn.
//!
//! The check is composed locally, without a model. Two of its sentences ask the model for
//! nothing it could answer from a cold context: the plan is parked on a person's answer, and the
//! plan is on a wait that reports its own ending, re-asked after its silence. Both were pushed in
//! as a prompt anyway, and the session spent its whole resident prompt reading them — a 900
//! k-token wake on a cloud door whose prompt cache had long expired, for a sentence with no act
//! in it. A third sentence, `NOTHING can start`, DOES name an act (unblock a row) and still runs.
//! The predicate is `letibot_tools::builtins::todo::check_names_no_act`, shared with the bridge's
//! seat so the two doors cannot disagree about which sentences those are.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use letibot_harnessd::config::Config;
use letibot_harnessd::{Dialect, Parts, Sessions};
use letibot_sessionlog::SessionEvent;
use letibot_sessionlog::hub::Hub;
use letibot_sessionlog::registry::Registry;
use letibot_tokencore::store::{SessionRecord, Store, TodoBy, TodoItem, TodoNeed, TodoStatus};
use letibot_turn::Endpoint;

mod support;

use support::canned::Frame;
use support::qwen::a_plain_answer_turn;
use support::stub::{read_request, write_frames, write_props};

fn config(store: &std::path::Path, session_id: &str) -> Config {
    // The box's own providers.toml would move the session onto a live model.
    letibot_testenv::isolate();
    let mut cfg = Config::for_this_box("/tmp");
    cfg.dialect = Dialect::Qwen;
    cfg.store = Some(store.to_path_buf());
    cfg.session_id = session_id.to_string();
    cfg.web_search = None;
    cfg.permission = Vec::new();
    // Never this box's model server, and no ladder: a turn that ran would be the defect, and it
    // should fail at once rather than hide behind doubling waits.
    cfg.endpoint = Endpoint::new("127.0.0.1", 1);
    cfg.http_retries = 0;
    cfg.endpoint_waits = Vec::new();
    cfg.vocab_gguf = support::vocab::gguf();
    cfg
}

fn row(content: &str, status: TodoStatus, needs: Vec<TodoNeed>) -> TodoItem {
    TodoItem {
        content: content.into(),
        status,
        by: TodoBy::Model,
        when: None,
        needs,
        priority: None,
        raised_by: None,
    }
}

/// A parked row: the act is a person's, not the model's.
fn parked() -> TodoItem {
    row(
        "hand the lab1 hosts to another project",
        TodoStatus::Pending,
        vec![TodoNeed::Operator {
            question: "hand them over now?".into(),
            options: vec!["go ahead".into(), "hold".into()],
        }],
    )
}

/// A row waiting on something outside letibot whose first quiet window is about to close: the
/// re-ask is what the next pass has to say, and the only answer the model has for it is "go and
/// look".
fn waiting() -> TodoItem {
    let now_ms = letibot_sessionlog::registry::now_ms();
    row(
        "ship it once the fork's CI is green",
        TodoStatus::InProgress,
        vec![TodoNeed::External {
            what: "the fork's CI".into(),
            // Five seconds short of the two-hour quiet window, so the session is open before it
            // closes: the clock arms the re-ask at its end plus a second.
            since_ms: Some(now_ms - (2 * 3_600_000 - 5_000)),
        }],
    )
}

fn free() -> TodoItem {
    row("write the notes", TodoStatus::Pending, Vec::new())
}

fn seeded(tag: &str, items: Vec<TodoItem>) -> (std::path::PathBuf, std::path::PathBuf, String) {
    let dir = std::env::temp_dir().join(format!(
        "harnessd-nag-quiet-{tag}-{}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos(),
        {
            static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
            N.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        }
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("sessions.db");
    let session_id = format!("nag-quiet-{tag}");
    let s = Store::open(&path).expect("seeding");
    s.put_session(&SessionRecord {
        id: session_id.clone(),
        title: Some("the quiet check".into()),
        model_id: "m".into(),
        dialect_sha: "sha".into(),
        workspace_root: "/tmp".into(),
        owner: "dead".into(),
        role: None,
        approvers: vec![],
        parent_session_id: None,
    })
    .expect("the session row");
    s.put_todos(&session_id, &items).expect("the todo rows");
    (dir, path, session_id)
}

fn load_parts(path: &std::path::Path, session_id: &str) -> Parts {
    Parts::load(&config(path, session_id)).expect("the vocabulary must load")
}

fn opened<'a>(
    parts: &'a Parts,
    path: &std::path::Path,
    session_id: &str,
) -> (Sessions<'a>, std::sync::Arc<Registry>) {
    opened_on(parts, path, session_id, Endpoint::new("127.0.0.1", 1))
}

fn opened_on<'a>(
    parts: &'a Parts,
    path: &std::path::Path,
    session_id: &str,
    door: Endpoint,
) -> (Sessions<'a>, std::sync::Arc<Registry>) {
    let mut cfg = config(path, session_id);
    cfg.endpoint = door;
    let registry = Registry::new();
    registry
        .create(session_id, "", Sessions::wiring(&cfg))
        .expect("the session is in the registry");
    let sessions =
        Sessions::open_first(parts, cfg.clone(), registry.clone()).expect("the session opens");
    (sessions, registry)
}

/// A door that answers every round with `frames`, and how many rounds it was asked.
fn a_door_that_answers(frames: Vec<Frame>) -> (Endpoint, std::sync::Arc<AtomicUsize>) {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("an ephemeral port");
    let addr = listener.local_addr().expect("the bound address");
    let asked = std::sync::Arc::new(AtomicUsize::new(0));
    let count = asked.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(stream) = stream else { return };
            let (line, _) = read_request(stream.try_clone().expect("clone the socket"));
            if line.starts_with("GET ") {
                let _ = write_props(stream);
                continue;
            }
            count.fetch_add(1, Ordering::SeqCst);
            let _ = write_frames(stream, &frames);
        }
    });
    (Endpoint::new(addr.ip().to_string(), addr.port()), asked)
}

/// Sleep until the armed check is due. The deadline is read off the clock, so neither a fast pass nor
/// a slow open decides the test.
fn wait_until_due(sessions: &Sessions) {
    let at = sessions
        .next_nag_at()
        .expect("the premise: the plan arms the check");
    let left = at.saturating_duration_since(Instant::now());
    assert!(
        left < Duration::from_secs(10),
        "the premise: the check is due within seconds, not in {left:?}"
    );
    std::thread::sleep(left);
}

/// A check turn ran: its sentence is in the log as a row the AGENT appended. This is what the
/// quiet path must not write.
fn woke_the_model(hub: &Hub) -> bool {
    hub.retained().iter().any(|e| {
        matches!(
            &e.event,
            SessionEvent::TranscriptContent { item, .. }
            | SessionEvent::TranscriptAppended { item: Some(item), .. }
                if matches!(
                    &**item,
                    letibot_transcript::TranscriptItem::User {
                        speaker: letibot_transcript::Speaker::Agent,
                        ..
                    }
                )
        )
    })
}

/// The record the quiet check left: the same sentence, in the log, under its own code.
fn recorded(hub: &Hub) -> Vec<String> {
    hub.retained()
        .iter()
        .filter_map(|e| match &e.event {
            SessionEvent::Warning { code, detail, .. } if code == "todo_check_quiet" => {
                Some(detail.clone())
            }
            _ => None,
        })
        .collect()
}

/// The parked plan: the check runs, its line is in the log, and NO turn is started for it.
#[test]
fn a_parked_plan_is_said_and_starts_no_turn() {
    let Some(_) = letibot_harnessd::vocab_gguf() else {
        eprintln!("SKIP: no GGUF vocab available");
        return;
    };
    let (_dir, path, id) = seeded("parked", vec![parked()]);
    let parts = load_parts(&path, &id);
    let (mut sessions, registry) = opened(&parts, &path, &id);
    sessions.set_nag_window(Duration::from_millis(1));
    wait_until_due(&sessions);

    assert_eq!(
        sessions.deliver_due_nags(),
        0,
        "a parked plan starts no model turn"
    );
    let hub = registry.get(&id).expect("the session's hub");
    assert!(
        !woke_the_model(&hub),
        "no `[todo check]` row was pushed in as a prompt"
    );
    let lines = recorded(&hub);
    assert_eq!(lines.len(), 1, "the check is recorded once: {lines:?}");
    assert!(
        lines[0].contains("hand them over now?"),
        "the record names what the plan waits on: {}",
        lines[0]
    );

    // And it is not said again while the plan has not moved: the quiet path tells the clock what
    // it said, exactly as a turn does, so only a re-ask instant or a moved plan comes due again.
    std::thread::sleep(Duration::from_millis(20));
    assert_eq!(sessions.deliver_due_nags(), 0, "no turn, again");
    assert_eq!(recorded(&hub).len(), 1, "still one line");
}

/// A room line nothing rang for does not turn the parked check into a turn, and stays owed to the
/// next one.
#[test]
fn a_held_room_note_does_not_make_a_parked_check_a_turn() {
    let Some(_) = letibot_harnessd::vocab_gguf() else {
        eprintln!("SKIP: no GGUF vocab available");
        return;
    };
    let (_dir, path, id) = seeded("noted", vec![parked()]);
    let parts = load_parts(&path, &id);
    let (mut sessions, registry) = opened(&parts, &path, &id);
    letibot_harnessd::room::wake::push_chat_in(
        &id,
        "host",
        7,
        letibot_room::chat::Reach::Passing,
        "#7 [host] from s-b (session) to all, passing by\n> fyi".into(),
        true,
    );
    sessions.set_nag_window(Duration::from_millis(1));
    wait_until_due(&sessions);

    assert_eq!(sessions.deliver_due_nags(), 0, "a note opens no turn");
    let hub = registry.get(&id).expect("the session's hub");
    assert!(!woke_the_model(&hub), "and no row was pushed in");
    assert_eq!(recorded(&hub).len(), 1, "the check is recorded");
    assert_eq!(
        letibot_harnessd::room::wake::waiting(&id),
        1,
        "the note is still owed"
    );
}

/// The other passive sentence: every row waits on a wait that reports its own ending, and this
/// pass is its re-ask after the silence.
#[test]
fn a_reasked_wait_is_said_and_starts_no_turn() {
    let Some(_) = letibot_harnessd::vocab_gguf() else {
        eprintln!("SKIP: no GGUF vocab available");
        return;
    };
    let (_dir, path, id) = seeded("waiting", Vec::new());
    let parts = load_parts(&path, &id);
    // Stamped after the vocabulary load, so only the open runs against the closing window.
    Store::open(&path)
        .expect("the store")
        .put_todos(&id, &[waiting()])
        .expect("the todo row");
    let (mut sessions, registry) = opened(&parts, &path, &id);
    sessions.set_nag_window(Duration::from_millis(1));
    wait_until_due(&sessions);

    assert_eq!(
        sessions.deliver_due_nags(),
        0,
        "a re-asked outside wait starts no model turn"
    );
    let hub = registry.get(&id).expect("the session's hub");
    assert!(!woke_the_model(&hub), "the re-ask is not a prompt");
    let lines = recorded(&hub);
    assert_eq!(lines.len(), 1, "the check is recorded once: {lines:?}");
    assert!(
        lines[0].contains("the fork's CI"),
        "the record names the wait: {}",
        lines[0]
    );
}

/// The sentence that DOES name an act still wakes the session: a row with no wait on it is the
/// model's own line, and a parked row beside it is not what stops the check.
#[test]
fn a_plan_with_a_free_row_still_wakes_the_session() {
    let Some(_) = letibot_harnessd::vocab_gguf() else {
        eprintln!("SKIP: no GGUF vocab available");
        return;
    };
    let (_dir, path, id) = seeded("free", vec![parked(), free()]);
    let parts = load_parts(&path, &id);
    // A door that answers: only a turn that ran is counted, and a refused one is not.
    let frames = a_plain_answer_turn(&parts.vocab, "reading the plan", "on it", 30);
    let (door, asked) = a_door_that_answers(frames);
    let (mut sessions, registry) = opened_on(&parts, &path, &id, door);
    sessions.set_nag_window(Duration::from_millis(1));
    wait_until_due(&sessions);

    assert_eq!(
        sessions.deliver_due_nags(),
        1,
        "a row the model can act on wakes it, parked rows or not"
    );
    assert_eq!(asked.load(Ordering::SeqCst), 1, "the model was asked once");
    let hub = registry.get(&id).expect("the session's hub");
    assert!(woke_the_model(&hub), "the check is a row of the turn");
    assert!(recorded(&hub).is_empty(), "and not a record beside it");
}
