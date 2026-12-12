//! A watch and the row that waited on it: the wait ends when the watch ends, whatever ended it.
//! The sweep that takes the edge off runs at open and at the idle pass, and a session that is kept
//! busy by prompts reaches neither arm - which is the row found hanging on a monitor that had
//! expired an hour before. The wake is the door every ending rings, so it is the door that frees.

use super::*;
use letibot_tools::exec::monitor::{Fired, Monitors, Watch};
use letibot_tools::exec::scope::{ScopeId, ScopeKind};
use std::time::Duration;

/// A session on a temp store, byte vocabulary, and an endpoint that refuses at once: the wake's
/// turn cannot run, and the board write and the note it carries are the test's subject anyway.
fn a_session(dir: &std::path::Path, id: &str) -> Harness {
    let mut cfg = Config::for_this_box(dir);
    cfg.dialect = crate::Dialect::Qwen;
    cfg.store = Some(dir.join("sessions.db"));
    cfg.session_id = id.into();
    cfg.vocab_gguf = None;
    cfg.endpoint = letibot_turn::Endpoint::new("127.0.0.1", 1);
    cfg.http_retries = 0;
    cfg.endpoint_waits = Vec::new();
    at_always_ask(&mut cfg);
    let parts = Parts::load(&cfg).expect("the byte vocabulary loads");
    *parts.mode_store.write().unwrap() = crate::modes::ModeStore::default();
    Harness::open(&parts, cfg, Hub::new(id)).expect("the session opens")
}

/// The session's watch registry: one watch on a log that nobody writes to, under `ttl`.
fn watching(dir: &std::path::Path, id: &str, name: &str, ttl: Duration) -> Arc<Monitors> {
    let ms = Arc::new(Monitors::new());
    ms.declare(
        name,
        ScopeId {
            kind: ScopeKind::Session,
            name: id.into(),
            path: dir.to_path_buf(),
        },
        Watch::Path(dir.join("build.log")),
        None,
        "t-1",
        ttl,
        false,
    )
    .expect("the watch is declared");
    ms
}

/// The row, written as the model writes it: in progress, waiting on the watch by its name.
fn waiting_on(h: &mut Harness, content: &str, name: &str) {
    let tool = letibot_tools::builtins::todo::TodoWriteTool::new(h.todos.clone());
    let wrote = tool.write(
        &serde_json::json!({"todos": [{"content": content, "status": "in_progress",
                       "needs": [{"kind": "monitor", "name": name}]}]}),
        None,
    );
    assert_eq!(
        wrote.outcome,
        letibot_transcript::ToolOutcome::Ok,
        "{:?} {}",
        wrote.outcome,
        wrote.payload
    );
    assert_eq!(
        needs_of(h, content),
        vec![letibot_tokencore::store::TodoNeed::Monitor { name: name.into() }],
        "the premise: the row waits on the watch"
    );
}

fn needs_of(h: &Harness, content: &str) -> Vec<letibot_tokencore::store::TodoNeed> {
    h.todo_list()
        .into_iter()
        .find(|t| t.content == content)
        .expect("the row is on the board")
        .needs
}

/// Everything the session has been told, in either carrier: the note riding a turn, and the row
/// written without one. The wake's turn cannot open here, so which of the two holds it is the
/// harness's choice - that it is held somewhere is the claim.
fn said(h: &Harness) -> String {
    let mut out: Vec<String> = h.board_notices.clone();
    out.extend(h.items().iter().map(letibot_sessionlog::view::body_of));
    out.join("\n")
}

/// An expiry is an ending, and an ending ends the wait: the watch's ttl ran out with nothing seen,
/// and the row that waited on it must not go on waiting for a watch that is gone.
#[test]
fn a_watch_that_expires_frees_the_row_that_waited_on_it() {
    let id = "s-expired-watch";
    let dir = letibot_sessionlog::testing::scratch_root().join(format!(
        "expired-watch-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let mut h = a_session(&dir, id);
    let ms = watching(&dir, id, "ci-watch", Duration::ZERO);
    h.monitors = Some(ms.clone());
    waiting_on(&mut h, "ship it", "ci-watch");

    // Nothing matched, so the ttl takes the watch: it is no longer watching, and its ending is
    // the expiry rather than a firing. The record is read back rather than off `tick`'s return,
    // because `declare` starts a poller that may settle it first - whose ending is the same one.
    ms.tick();
    assert!(
        ms.firings()
            .iter()
            .any(|f| f.name == "ci-watch" && matches!(f.fired, Fired::Expired { .. })),
        "the ending is the expiry: {:?}",
        ms.firings()
    );
    assert!(ms.get("ci-watch").is_none(), "it is no longer watching");

    // The wake that hears the ending is where the wait ends.
    let _ = h.wake();

    assert!(
        needs_of(&h, "ship it").is_empty(),
        "the row still waits on a watch that expired: {:?}",
        needs_of(&h, "ship it")
    );
    let words = said(&h);
    assert!(
        words.contains("monitor ci-watch is no longer watching"),
        "the ending is said, not only taken off: {words}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// The same door for a watch that fired and settled: a one-shot watch that fired is no longer
/// watching either, and the row that waited on it is due. The defect is the ending, not the expiry.
#[test]
fn a_watch_that_fires_once_frees_the_row_that_waited_on_it() {
    let id = "s-fired-watch";
    let dir = letibot_sessionlog::testing::scratch_root().join(format!(
        "fired-watch-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let mut h = a_session(&dir, id);
    let ms = watching(&dir, id, "ci-watch", Duration::from_secs(600));
    h.monitors = Some(ms.clone());
    waiting_on(&mut h, "ship it", "ci-watch");

    // The log changes, so the watch fires once and settles: it is out of the live set. Read the
    // record, not `tick`'s return - the poller `declare` started may be the one that saw it.
    std::fs::write(dir.join("build.log"), b"built\n").unwrap();
    ms.tick();
    assert!(
        ms.firings()
            .iter()
            .any(|f| f.name == "ci-watch" && matches!(f.fired, Fired::Fired { .. })),
        "the ending is a firing: {:?}",
        ms.firings()
    );
    assert!(ms.get("ci-watch").is_none(), "a fired one-shot is gone");

    let _ = h.wake();

    assert!(
        needs_of(&h, "ship it").is_empty(),
        "the row still waits on a watch that fired: {:?}",
        needs_of(&h, "ship it")
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// And while the watch is still watching, nothing is freed: the door is the ending's, and a wake
/// that finds the watch live must leave the row waiting for it.
#[test]
fn a_row_waits_while_its_watch_is_still_watching() {
    let id = "s-live-watch";
    let dir = letibot_sessionlog::testing::scratch_root().join(format!(
        "live-watch-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let mut h = a_session(&dir, id);
    let ms = watching(&dir, id, "ci-watch", Duration::from_secs(600));
    h.monitors = Some(ms.clone());
    waiting_on(&mut h, "ship it", "ci-watch");

    let _ = h.wake();

    assert_eq!(
        needs_of(&h, "ship it"),
        vec![letibot_tokencore::store::TodoNeed::Monitor {
            name: "ci-watch".into()
        }],
        "a live watch still holds its row"
    );
    let _ = std::fs::remove_dir_all(&dir);
}
