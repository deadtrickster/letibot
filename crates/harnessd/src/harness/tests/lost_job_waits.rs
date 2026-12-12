//! A job the daemon lost at a restart: the store says so in its row, and the board that waited on
//! it stops waiting. The row stays open - it was the work that ended, not the wait's owner - and a
//! handle the store has never heard of keeps its edge, because an absence is not an ending.

use super::*;
use letibot_tokencore::store::{JobRecord, Store, TodoNeed, TodoStatus};

const ROW: &str = "score the arms in one batch";

/// A session on a temp store with the byte vocabulary and an endpoint that refuses at once: every
/// subject here is the board and the store, never a round.
fn a_session(dir: &std::path::Path, id: &str) -> (Harness, std::path::PathBuf) {
    let path = dir.join("sessions.db");
    let mut cfg = Config::for_this_box(dir);
    cfg.dialect = crate::Dialect::Qwen;
    cfg.store = Some(path.clone());
    cfg.session_id = id.into();
    cfg.vocab_gguf = None;
    cfg.endpoint = letibot_turn::Endpoint::new("127.0.0.1", 1);
    cfg.http_retries = 0;
    cfg.endpoint_waits = Vec::new();
    at_always_ask(&mut cfg);
    let parts = Parts::load(&cfg).expect("the byte vocabulary loads");
    *parts.mode_store.write().unwrap() = crate::modes::ModeStore::default();
    let h = Harness::open(&parts, cfg, Hub::new(id)).expect("the session opens");
    (h, path)
}

/// The job's row, written by another connection - what a daemon that stopped under the job leaves,
/// and what a restart reads.
fn recorded(path: &std::path::Path, sid: &str, handle: &str, state: &str) {
    let store = Store::open_private(path).expect("a connection of its own");
    store
        .put_job(
            sid,
            &JobRecord {
                handle: handle.into(),
                command: "scripts/build-and-score.sh".into(),
                how: "asked".into(),
                state: state.into(),
                produced: 590,
                elapsed_ms: 783_022,
                redirect: None,
            },
        )
        .expect("the job's row");
}

/// The row as the model writes it: in progress, waiting on the job by its handle. No job table is
/// handed over, so the call cannot judge the wait - which is what a model writing a plan it is
/// about to spend does.
fn waiting_on(h: &mut Harness, handle: &str) {
    let tool = letibot_tools::builtins::todo::TodoWriteTool::new(h.todos.clone());
    let wrote = tool.write(
        &serde_json::json!({"todos": [{"content": ROW, "status": "in_progress",
                       "needs": [{"kind": "job", "handle": handle}]}]}),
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
        needs_of(h),
        vec![TodoNeed::Job {
            handle: handle.into()
        }],
        "the premise: the row waits on the job"
    );
}

fn needs_of(h: &Harness) -> Vec<TodoNeed> {
    h.todo_list()
        .into_iter()
        .find(|t| t.content == ROW)
        .expect("the row is on the board")
        .needs
}

/// Everything the session was told, in either carrier: the note riding the next turn, and the row
/// written without one. The wake's turn cannot open here, so which of the two holds it is the
/// harness's choice - that it is held somewhere is the claim.
fn said(h: &Harness) -> String {
    let mut out: Vec<String> = h.board_notices.clone();
    out.extend(h.items().iter().map(letibot_sessionlog::view::body_of));
    out.join("\n")
}

/// The operator's bug, measured on this box: a `letibot --restart` cut job `j19836` off and the store
/// holds its row as `lost at restart`. The row is the work and stays open; the WAIT is over, and the
/// sentence says which ending it was - a job that will not report did not end with a word.
#[test]
fn a_job_the_restart_lost_frees_its_wait_and_the_row_stays_open() {
    let dir = letibot_sessionlog::testing::scratch_root().join(format!(
        "lost-job-{}-{}",
        std::process::id(),
        letibot_sessionlog::registry::now_ms()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let (mut h, path) = a_session(&dir, "lost-job-frees");
    recorded(&path, "lost-job-frees", "j19836", "lost at restart");
    waiting_on(&mut h, "j19836");

    let freed = h.resolve_ended_waits();
    assert_eq!(freed.waits, 1, "the lost job is an ending");
    let words = said(&h);
    assert!(
        words.contains("j19836") && words.contains("lost at the restart"),
        "the sentence says what happened: {words}"
    );
    assert!(
        words.contains("will not report"),
        "and that no result is coming: {words}"
    );
    assert!(
        needs_of(&h).is_empty(),
        "the edge is off the row: {:?}",
        needs_of(&h)
    );
    let row = h
        .todo_list()
        .into_iter()
        .find(|t| t.content == ROW)
        .expect("the row is still on the board");
    assert_eq!(
        row.status,
        TodoStatus::InProgress,
        "it was the work that ended, not the row"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// A stored `running` row is the only reading a fixture can take of a job that runs: nothing but the
/// process table can say a job runs NOW, and a table that answers nothing for a row still saying
/// `running` is a daemon that was killed rather than stopped. Either way it is not an ending.
#[test]
fn a_job_whose_row_still_says_running_keeps_its_wait() {
    let dir = letibot_sessionlog::testing::scratch_root().join(format!(
        "lost-job-run-{}-{}",
        std::process::id(),
        letibot_sessionlog::registry::now_ms()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let (mut h, path) = a_session(&dir, "lost-job-running");
    recorded(&path, "lost-job-running", "j7", "running");
    waiting_on(&mut h, "j7");

    assert_eq!(h.resolve_ended_waits().waits, 0, "nothing ended here");
    assert_eq!(needs_of(&h).len(), 1, "the edge stands: {:?}", needs_of(&h));
    let _ = std::fs::remove_dir_all(&dir);
}

/// The other half of the fate, kept on purpose: a handle this store has no row for is an ABSENCE,
/// and an absence must not free a wait - a store that has not been written yet, or a row read from
/// the wrong file, would then end every wait in the session.
#[test]
fn a_handle_the_store_never_heard_of_keeps_its_wait() {
    let dir = letibot_sessionlog::testing::scratch_root().join(format!(
        "lost-job-none-{}-{}",
        std::process::id(),
        letibot_sessionlog::registry::now_ms()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let (mut h, _path) = a_session(&dir, "lost-job-unknown");
    waiting_on(&mut h, "j404");

    assert_eq!(
        h.resolve_ended_waits().waits,
        0,
        "no row is no ending: a wait is not freed by a handle nobody has heard of"
    );
    assert_eq!(needs_of(&h).len(), 1, "the edge stands");
    assert!(
        !said(&h).contains("j404"),
        "and nothing was said about it: {}",
        said(&h)
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// A job that ended with a word of its own is what the sweep was built for, and the one thing that
/// can still hold its edge is the grace after an ending: the model is owed the news and has not read
/// it yet. Once the result has been read the sweep frees the wait, in the words it always used.
#[test]
fn a_job_that_ended_normally_frees_its_wait_after_its_grace() {
    let dir = letibot_sessionlog::testing::scratch_root().join(format!(
        "lost-job-ended-{}-{}",
        std::process::id(),
        letibot_sessionlog::registry::now_ms()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let (mut h, path) = a_session(&dir, "lost-job-ended");
    recorded(&path, "lost-job-ended", "j7", "exited 0");
    waiting_on(&mut h, "j7");
    let watch = h
        .job_watch
        .clone()
        .expect("every session opens a watcher set");

    // The settlement has landed and the model has not read it: the grace holds the edge.
    watch.hold(vec![crate::jobwatch::JobCompletion {
        memory: None,
        kind: crate::jobwatch::BackgroundKind::Job,
        owner: "lost-job-ended".into(),
        job: "j7".into(),
        command: "scripts/build-and-score.sh".into(),
        slug: None,
        state: "exited 0".into(),
        produced: 590,
        elapsed_ms: 783_022,
        detail: String::new(),
        answer: String::new(),
        arrived: std::time::SystemTime::now(),
        later: false,
    }]);
    assert_eq!(
        h.resolve_ended_waits().waits,
        0,
        "an ending the model has not digested is the grace's, not the sweep's"
    );
    assert_eq!(needs_of(&h).len(), 1, "the edge stands through the grace");

    // The model read the job's output: the ending is digested, and the sweep frees the wait with the
    // sentence it always used for a job that reported.
    watch.forget_read("j7");
    let freed = h.resolve_ended_waits();
    assert_eq!(freed.waits, 1, "one wait was freed");
    let words = said(&h);
    assert!(
        words.contains("j7 ended (exit 0)"),
        "the job's own word, as before: {words}"
    );
    assert!(needs_of(&h).is_empty(), "the edge is off the row");
    let _ = std::fs::remove_dir_all(&dir);
}
