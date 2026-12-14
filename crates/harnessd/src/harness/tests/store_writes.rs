//! Writes to the session store that a failure must not lose.

use super::*;
use letibot_tokencore::store::{TodoBy, TodoNeed, TodoStatus};

/// A scratch directory that removes itself.
struct Scratch(std::path::PathBuf);

impl Scratch {
    fn new(tag: &str) -> Self {
        let p = letibot_sessionlog::testing::scratch_root().join(format!(
            "{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&p).unwrap();
        Scratch(p)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// A harness over a fresh store, or `None` when this box has no vocabulary GGUF.
///
/// Nothing is seated as a model here, so every round this file's doors run fails on the endpoint
/// `Config::for_this_box` names. That failure is the premise several of these tests lean on - and
/// the production ladder does not answer with it, it WAITS it out: `http_retries` doubling from a
/// second, then one `endpoint_waits` rung per spent ladder (1, 2, 5, 10, 30, 30, 30 minutes), so a
/// dead endpoint is an 80-minute turn rather than an error. A fixture whose premise is "the round
/// fails" says so; the waits are the product's, not the test's to inherit.
fn harness_on_a_store(dir: &Scratch, id: &str) -> Option<(Harness, std::path::PathBuf)> {
    let gguf = crate::vocab_gguf()?;
    let path = dir.0.join("sessions.db");
    let mut cfg = Config::for_this_box(&dir.0);
    cfg.dialect = crate::Dialect::Qwen;
    cfg.store = Some(path.clone());
    cfg.session_id = id.into();
    cfg.vocab_gguf = Some(gguf);
    cfg.http_retries = 0;
    cfg.endpoint_waits = Vec::new();
    cfg.limit_retry_rounds = 0;
    let parts = Parts::load(&cfg).expect("the vocabulary loads");
    let h = Harness::open(&parts, cfg, Hub::new(id)).expect("the session opens");
    Some((h, path))
}

/// One `todo_write` call is ONE store write, so a restart cannot find a row whose status moved and
/// whose wait did not: the call that marks a row in progress and attaches the wait it is in progress
/// FOR lands as one board write and one flush. A crash-shaped test - the store is reopened and read
/// as a restart would - and the wakes are counted, because one bump is one `TodosUpdated`.
///
/// WHICH claim this proves, exactly: there is no intermediate state for a LATER reader - the store,
/// read by a connection of its own after the flush, holds the call's whole effect and no third
/// state. It does not prove that no concurrent reader can ever SEE an intermediate state, and it
/// cannot: the board's version bump is in memory (`TodoBoard::write`) and `put_todos` comes later,
/// at the round boundary (`Harness::flush_todos`), so the two are adjacent inside one call and not
/// one transaction. What makes the store safe is that the flush writes the whole board in one
/// statement, so what a store reader can see is a whole board - this call's or the one before it.
///
/// The refusal is the other half: a call whose wait cannot resolve writes neither, so the store holds
/// the row as it was and no third state exists.
#[test]
fn a_rows_status_and_its_wait_reach_the_store_in_one_write() {
    let dir = Scratch::new("one-write-todos");
    let Some((mut h, path)) = harness_on_a_store(&dir, "one-write-todos") else {
        return;
    };
    let tool = letibot_tools::builtins::todo::TodoWriteTool::new(h.todos.clone());
    let wakes = |h: &Harness| -> usize {
        h.hub
            .retained()
            .iter()
            .filter(|e| matches!(&e.event, SessionEvent::TodosUpdated { .. }))
            .count()
    };
    // A wait on a process that is really there: no job table and no cgroup, and the pid is the one
    // fact about it the sweep reads, so the edge resolves against the table rather than a guess.
    let me = std::process::id() as u64;
    let before = wakes(&h);
    let written = tool.write(
        &serde_json::json!({
            "todos": [{"content": "collect the answer", "status": "in_progress"}],
            "wait_on": [{"content": "collect the answer", "pid": me}]
        }),
        None,
    );
    assert_eq!(
        written.outcome,
        letibot_transcript::ToolOutcome::Ok,
        "{:?} {}",
        written.outcome,
        written.payload
    );
    h.flush_todos().expect("the store takes the board");
    assert_eq!(
        wakes(&h),
        before + 1,
        "one call, one board write, so one announcement - three writes would be three"
    );

    // What a RESTART would read: a connection of its own, not the one the harness writes through.
    let after = Store::open_private(&path).expect("a connection of its own");
    let rows = after.todos("one-write-todos").expect("the session's rows");
    assert_eq!(rows.len(), 1, "{rows:#?}");
    assert_eq!(
        rows[0].status,
        TodoStatus::InProgress,
        "the status is in the store: {rows:#?}"
    );
    assert!(
        matches!(rows[0].needs.as_slice(), [TodoNeed::Pid { pid, .. }] if u64::from(*pid) == me),
        "and so is the wait, in the same row: {rows:#?}"
    );

    // The other half of the same rule: a call whose wait cannot resolve writes NEITHER, so there is
    // no third state for the restart to find.
    let before = wakes(&h);
    let refused = tool.write(
        &serde_json::json!({
            "update": [{"content": "collect the answer", "status": "completed"}],
            "wait_on": [{"content": "a row nobody wrote", "pid": me}]
        }),
        None,
    );
    assert!(
        matches!(
            refused.outcome,
            letibot_transcript::ToolOutcome::Failed { .. }
        ),
        "{:?} {}",
        refused.outcome,
        refused.payload
    );
    // The REASON names it; the payload is the general why, and a refusal that only said the general
    // one would send the model hunting for a row it quoted right.
    let reason = match &refused.outcome {
        letibot_transcript::ToolOutcome::Failed { reason } => reason.clone(),
        other => panic!("{other:?}"),
    };
    assert!(
        reason.contains("a row nobody wrote"),
        "the refusal names what did not resolve: {reason}"
    );
    assert!(
        refused.payload.contains("nothing was written"),
        "and says nothing was written: {}",
        refused.payload
    );
    h.flush_todos()
        .expect("nothing moved, so this writes nothing");
    assert_eq!(wakes(&h), before, "and nothing is announced");
    let rows = after.todos("one-write-todos").expect("the session's rows");
    assert_eq!(
        rows[0].status,
        TodoStatus::InProgress,
        "the status did not move either: {rows:#?}"
    );
    assert_eq!(
        rows[0].needs.len(),
        1,
        "and the wait is still the one it had: {rows:#?}"
    );
}

/// ONE ENDING, ONE WAKE - counted, because a state that comes out equal cannot tell one wake from
/// two casts of an idempotent apply.
///
/// A `job` need on a plan row is freed by the sweep with a note, and a note that finds the row ready
/// is pushed for the next turn: that push is the wake, so `board_notices` is the count. What would
/// make one ending two wakes is the edge being arm-able AGAIN after it was freed - a plan is
/// restated whole, so the model re-sends the `needs` it wrote, and a `todos` write that accepted an
/// ended handle would re-arm the same ending for a second note and a second turn.
///
/// So the measurement is across a restatement: the ending resolves once, the restatement that
/// re-sends the edge is answered by name with the edge LEFT OFF it, and the sweep after it has
/// nothing left to say.
#[test]
fn an_ended_jobs_edge_wakes_once_because_a_restatement_cannot_re_arm_it() {
    use letibot_tokencore::store::{JobRecord, Store};
    let dir = Scratch::new("ended-job-one-wake");
    let Some((mut h, path)) = harness_on_a_store(&dir, "ended-job-one-wake") else {
        return;
    };
    let me = "ended-job-one-wake";
    // The job's row, written the way a settle writes it: it RAN, and then it ended. The second
    // connection is the store's own door, so what the harness reads is what a restart would.
    let store = Store::open_private(&path).expect("a connection of its own");
    let recorded = |state: &str| JobRecord {
        handle: "j7".into(),
        command: "scripts/correctness_gate.sh".into(),
        how: "asked".into(),
        state: state.into(),
        produced: 0,
        elapsed_ms: 1,
        redirect: None,
    };
    store
        .put_job(me, &recorded("running"))
        .expect("the job's row");
    // The tool as the harness seats it, over a table that says the job is still running.
    let tool = letibot_tools::builtins::todo::TodoWriteTool::new(h.todos.clone());
    let running = vec![job_view("j7", letibot_tools::exec::JobState::Running)];
    let wrote = tool.write(
        &serde_json::json!({"todos": [{"content": "deploy", "status": "in_progress",
                       "needs": [{"kind": "job", "handle": "j7"}]}]}),
        Some(&running),
    );
    assert_eq!(
        wrote.outcome,
        letibot_transcript::ToolOutcome::Ok,
        "{:?} {}",
        wrote.outcome,
        wrote.payload
    );
    assert!(
        matches!(
            h.todos.snapshot()[0].needs.as_slice(),
            [TodoNeed::Job { handle }] if handle == "j7"
        ),
        "the row waits on the job: {:?}",
        h.todos.snapshot()[0]
    );

    // It ended. The sweep frees the edge and pushes ONE note for the next turn.
    store
        .put_job(me, &recorded("exited 0"))
        .expect("the ending's row");
    let notices = h.board_notices.len();
    let freed = h.resolve_ended_waits();
    assert_eq!(freed.waits, 1, "one wait was freed");
    assert!(freed.wake, "the row can start now, so it is work again");
    assert_eq!(
        h.board_notices.len(),
        notices + 1,
        "one ending, one notice - and a notice is what rings a turn"
    );
    assert!(
        h.board_notices.join("\n").contains("j7"),
        "the note names the job: {:?}",
        h.board_notices
    );

    // The model restates its plan, and re-sends the need it wrote - which is what a plan IS.
    let ended = vec![job_view(
        "j7",
        letibot_tools::exec::JobState::Exited { code: 0 },
    )];
    let restated = tool.write(
        &serde_json::json!({"todos": [{"content": "deploy", "status": "in_progress",
                       "needs": [{"kind": "job", "handle": "j7"}]}]}),
        Some(&ended),
    );
    // The rule since `22ba19072` ("a wait on a job that has already ended is SAID, not a refusal
    // of the call"): the restatement lands, the ended edge is dropped from it, and the reply says
    // so in `wait_on`'s words. Refusing the call was the older arm and it made a model's plan
    // unwritable; the arm that keeps one ending to one wake is that the edge never goes back on
    // the row, which is what the two assertions below measure.
    assert_eq!(
        restated.outcome,
        letibot_transcript::ToolOutcome::Ok,
        "a restatement of the plan was refused: {}",
        restated.payload
    );
    assert!(
        restated.payload.contains("already ended"),
        "the reply names the ending: {}",
        restated.payload
    );
    assert!(
        h.todos.snapshot()[0].needs.is_empty(),
        "and nothing was armed: {:?}",
        h.todos.snapshot()[0]
    );

    // So the sweep after it has nothing to say: the count stands at ONE, which is the whole claim.
    let again = h.resolve_ended_waits();
    assert_eq!(again.waits, 0, "nothing left to resolve");
    assert!(!again.wake, "and no turn rung for an ending already told");
    assert_eq!(
        h.board_notices.len(),
        notices + 1,
        "one ending, one wake, two sweeps later"
    );
}

/// A job as this session's table holds it: the handle and the state are the two facts `todo_write`
/// reads, the rest is what a `JobView` needs to exist.
fn job_view(handle: &str, state: letibot_tools::exec::JobState) -> letibot_tools::exec::JobView {
    use letibot_tools::exec::{JobId, JobView, MemoryCap, ScopeId, ScopeKind};
    let scope = || ScopeId {
        kind: ScopeKind::Session,
        name: "s".into(),
        path: std::path::PathBuf::from("/sys/fs/cgroup/x"),
    };
    JobView {
        id: JobId(handle.into()),
        command: "scripts/correctness_gate.sh".into(),
        slug: None,
        scope: scope(),
        owner: scope(),
        cwd: "/".into(),
        pid: 1,
        background: Some(letibot_transcript::Backgrounding::Asked),
        state,
        elapsed: std::time::Duration::from_secs(1),
        ran_for: None,
        produced: 0,
        since_last_output: None,
        memory_cap: MemoryCap::NotAsked,
        memory: None,
        output_file: None,
        env_report: None,
        holding: None,
        io: None,
        io_marks: Default::default(),
    }
}

/// A todo write the store refused is made by the next flush: `flush_todos` recorded the version BEFORE the write, so a
/// failure left the next flush seeing nothing to do and a restart reverted the operator's answers and consumed
/// conditions. The store is made to refuse by moving its `todo` table away, then put back.
#[test]
fn a_todo_write_the_store_refused_is_made_by_the_next_flush() {
    let dir = Scratch::new("r91-7-todos");
    let Some((mut h, path)) = harness_on_a_store(&dir, "r91-7-todos") else {
        return;
    };
    h.todos.set_operator(vec![TodoItem {
        content: "write the notes".into(),
        status: TodoStatus::Pending,
        by: TodoBy::Operator,
        when: None,
        needs: Vec::new(),
    }]);

    // `open_private`: the refusal has to come from OUTSIDE the harness's connection, and
    // `Store::open` would hand back the very connection `h` writes through.
    let other = Store::open_private(&path).expect("a connection of its own");
    other
        .connection()
        .execute_batch("ALTER TABLE todo RENAME TO todo_away")
        .expect("the table moves away");
    assert!(h.flush_todos().is_err(), "the store refused the board");
    other
        .connection()
        .execute_batch("ALTER TABLE todo_away RENAME TO todo")
        .expect("the table comes back");

    // The board has not moved since; the store still has to be given it.
    h.flush_todos().expect("the store takes it now");
    let rows = other.todos("r91-7-todos").expect("the session's rows");
    assert!(
        rows.iter().any(|r| r.content == "write the notes"),
        "the refused write was never made again, so a restart reverts the board: {rows:#?}"
    );
}

/// A store write past the store's own minute of retries is waited for, not failed on: a write that comes back busy is
/// taken again after the pause and the wait is said on the session's log, while a failure that is not busy is returned
/// at once.
#[test]
fn a_busy_store_write_is_waited_out_and_said() {
    let dir = Scratch::new("r91-6-patience");
    let Some((h, _path)) = harness_on_a_store(&dir, "r91-6-patience") else {
        return;
    };
    fn busy() -> letibot_tokencore::store::StoreError {
        letibot_tokencore::store::StoreError::Sql(
            letibot_tokencore::rusqlite::Error::SqliteFailure(
                letibot_tokencore::rusqlite::ffi::Error::new(
                    letibot_tokencore::rusqlite::ffi::SQLITE_BUSY,
                ),
                Some("database is locked".into()),
            ),
        )
    }
    let mut n = 0;
    let got = h
        .store_patiently("todos", |_| {
            n += 1;
            if n < 2 { Err(busy()) } else { Ok(n) }
        })
        .expect("a busy store is waited out");
    assert_eq!(got, 2);
    let said = h.hub.retained().iter().any(
        |e| matches!(&e.event, SessionEvent::Warning { code, .. } if code == "store_busy_wait"),
    );
    assert!(said, "the wait was not said on the session's log");

    let mut n = 0;
    let r: Result<(), _> = h.store_patiently("todos", |_| {
        n += 1;
        Err(letibot_tokencore::store::StoreError::NotFound("x".into()))
    });
    assert!(r.is_err());
    assert_eq!(n, 1, "a failure that is not busy is not waited for");
}

/// A person's stop ends the wait on a busy store: the operator pressed esc-esc on a
/// turn that was waiting for another daemon's write lock, and the wait ran to its patience before
/// the stop was read. The session is closing, so the write is not abandoned; a STOP is not.
#[test]
fn a_stop_ends_the_wait_on_a_busy_store() {
    let dir = Scratch::new("r91-10-stop");
    let Some((h, _path)) = harness_on_a_store(&dir, "r91-10-stop") else {
        return;
    };
    // The interrupt an esc-esc puts on the session's own queue, through the hub the head submits to.
    let head = h.hub.attach("tui", "dead", Default::default(), 0);
    h.hub.submit(
        &head.head_id,
        "stop-1",
        0,
        letibot_sessionlog::hub::CommandKind::Interrupt {
            reason: "esc".into(),
            by: letibot_sessionlog::stop::StopCause::Person,
        },
    );
    let began = std::time::Instant::now();
    let mut n = 0;
    let r: Result<usize, _> = h.store_patiently("todos", |_| {
        n += 1;
        if n > 1 {
            return Ok(n);
        }
        Err(letibot_tokencore::store::StoreError::Sql(
            letibot_tokencore::rusqlite::Error::SqliteFailure(
                letibot_tokencore::rusqlite::ffi::Error::new(
                    letibot_tokencore::rusqlite::ffi::SQLITE_BUSY,
                ),
                Some("database is locked".into()),
            ),
        ))
    });
    let took = began.elapsed();
    let why = r.expect_err("a stopped write is not made").to_string();
    assert!(
        why.contains("stopped"),
        "the refusal says the stop, not that the session closed: {why}"
    );
    assert!(
        took < std::time::Duration::from_secs(4),
        "the wait ran {took:?}: the stop was not read until the patience ran out"
    );
    assert_eq!(
        n, 1,
        "one attempt: the stop ends the wait, it does not retry it"
    );
}

/// The whole daemon is stalled by one session's wait, so every other session's head is told why
///: the worker runs one turn at a time, and a session left to read `queued` with no
/// reason is the operator's report.
#[test]
fn a_wait_on_the_store_is_said_on_every_other_session_too() {
    let dir = Scratch::new("r91-10-others");
    let Some(gguf) = crate::vocab_gguf() else {
        return;
    };
    let path = dir.0.join("sessions.db");
    let mut cfg = Config::for_this_box(&dir.0);
    cfg.dialect = crate::Dialect::Qwen;
    cfg.store = Some(path.clone());
    cfg.session_id = "s-waiting".into();
    cfg.vocab_gguf = Some(gguf);
    let parts = Parts::load(&cfg).expect("the vocabulary loads");
    let registry = letibot_sessionlog::registry::Registry::new();
    let me = registry.new_hub("s-waiting".to_string());
    let other = registry.new_hub("s-elsewhere".to_string());
    for (hub, id) in [(&me, "s-waiting"), (&other, "s-elsewhere")] {
        registry
            .adopt(
                hub.clone(),
                id.to_string(),
                letibot_sessionlog::registry::SessionWiring::default(),
                None,
            )
            .expect("the session registers");
    }
    let h = Harness::open_with_registry(&parts, cfg, me, None, None, Arc::clone(&registry))
        .expect("the session opens");
    let busy = || {
        letibot_tokencore::store::StoreError::Sql(
            letibot_tokencore::rusqlite::Error::SqliteFailure(
                letibot_tokencore::rusqlite::ffi::Error::new(
                    letibot_tokencore::rusqlite::ffi::SQLITE_BUSY,
                ),
                Some("database is locked".into()),
            ),
        )
    };
    let mut n = 0;
    h.store_patiently("todos", |_| {
        n += 1;
        if n < 2 { Err(busy()) } else { Ok(n) }
    })
    .expect("a busy store is waited out");
    let codes = |hub: &Arc<Hub>| -> Vec<String> {
        hub.retained()
            .iter()
            .filter_map(|e| match &e.event {
                SessionEvent::Warning { code, detail, .. } => Some((code.clone(), detail.clone())),
                _ => None,
            })
            .collect::<Vec<_>>()
            .into_iter()
            .filter(|(c, _)| c.starts_with("store_busy"))
            .map(|(c, d)| format!("{c}: {d}"))
            .collect()
    };
    let mine = codes(&h.hub);
    assert!(
        mine.iter().any(|c| c.starts_with("store_busy_wait")),
        "the waiting session says so: {mine:?}"
    );
    let theirs = codes(&other);
    assert_eq!(
        theirs.len(),
        1,
        "the other session was told once, and it is not left reading `queued`: {theirs:?}"
    );
    assert!(
        theirs[0].starts_with("store_busy_queue")
            && theirs[0].contains("s-waiting")
            && theirs[0].contains("one turn at a time"),
        "the other session's sentence names the one that is waiting: {}",
        theirs[0]
    );
    registry.close();
}

/// A `/mode` taken by a running turn is written down: the running turn's door applied the point and wrote nothing,
/// trusting the worker's door, which never saw the command. Read back the way a restart reads it, from a fresh store.
#[test]
fn a_mode_set_mid_turn_survives_a_restart() {
    let dir = Scratch::new("mode-midturn");
    let Some((mut h, path)) = harness_on_a_store(&dir, "s-midturn") else {
        return;
    };
    let head = h.hub.attach("tui", "dead", Default::default(), 0);
    h.hub.submit(
        &head.head_id,
        "m1",
        0,
        letibot_sessionlog::hub::CommandKind::Mode {
            name: "writes-allowed".into(),
            consented: false,
        },
    );
    h.apply_queued_mode();
    assert_eq!(h.config().mode.name, "writes allowed", "the session moved");
    let fresh = crate::modes::ModeStore::load(&path);
    assert_eq!(
        fresh.session("s-midturn").map(|(m, _)| m.name),
        Some("writes allowed"),
        "the session's own row is there for the next open"
    );
    assert_eq!(
        fresh.for_project(h.workspace()).name,
        "writes allowed",
        "and the project's"
    );
}

/// A settlement a door took for a turn whose row the store refused is still owed: the
/// door must not mark it delivered before it knows its row went in, or a refusal loses it.
#[test]
fn a_settlement_a_refused_door_never_said_is_still_owed() {
    use crate::jobwatch::{BackgroundKind, JobCompletion};
    let dir = Scratch::new("r91-11-door");
    let Some((mut h, path)) = harness_on_a_store(&dir, "r91-11-door") else {
        return;
    };
    let watch = h.job_watch.clone().expect("a session's watcher set");
    watch.queue_for_test(JobCompletion {
        memory: None,
        kind: BackgroundKind::Job,
        owner: "r91-11-door".into(),
        job: "j1".into(),
        command: "cargo test".into(),
        slug: None,
        state: "exited 0".into(),
        produced: 12,
        elapsed_ms: 1500,
        detail: String::new(),
        answer: String::new(),
        arrived: std::time::SystemTime::now(),
        later: false,
    });

    // The row the door writes has nowhere to go, and not for a busy store's reason, so the door
    // answers at once rather than waiting the store out.
    let other = Store::open_private(&path).expect("a connection of its own");
    other
        .connection()
        .execute_batch("ALTER TABLE transcript_item RENAME TO transcript_item_away")
        .expect("the table moves away");
    assert!(
        h.run_after_reseat("the prompt moved").is_err(),
        "the store refused the door's own row"
    );
    assert_eq!(
        watch.held_count(),
        1,
        "the settlement was taken and marked delivered for a turn that never opened"
    );

    // And the store takes rows again: the next door carries it, which is how the session gets it.
    other
        .connection()
        .execute_batch("ALTER TABLE transcript_item_away RENAME TO transcript_item")
        .expect("the table comes back");
    assert_eq!(watch.held_count(), 1, "still owed until a turn carries it");
}

/// A settlement a turn DID say is delivered however that turn ended: the door is judged by whether
/// its row went in, and a turn that opened and then failed has already put the words in front of the
/// model. Judged by the turn's success instead, the same batch is held again and said twice.
#[test]
fn a_batch_a_turn_said_and_then_failed_is_not_owed_again() {
    use crate::jobwatch::{BackgroundKind, JobCompletion};
    let dir = Scratch::new("r91-11-said");
    let Some((mut h, _path)) = harness_on_a_store(&dir, "r91-11-said") else {
        return;
    };
    let watch = h.job_watch.clone().expect("a session's watcher set");
    // Held, as a settlement that landed while the last turn was working: the batch this turn rides.
    watch.hold(vec![JobCompletion {
        memory: None,
        kind: BackgroundKind::Job,
        owner: "r91-11-said".into(),
        job: "j2".into(),
        command: "cargo build".into(),
        slug: None,
        state: "exited 0".into(),
        produced: 12,
        elapsed_ms: 1500,
        detail: String::new(),
        answer: String::new(),
        arrived: std::time::SystemTime::now(),
        later: false,
    }]);
    // The row goes in and the rounds then fail: this box has no model, so the round after the
    // appends answers with an error rather than with words.
    assert!(
        h.submit_operator("carry on").is_err(),
        "the premise: the turn opened and its rounds failed"
    );
    assert_eq!(
        watch.held_count(),
        0,
        "the model was handed the batch by a row that went in; a failed round does not un-say it"
    );
    let said = h
        .session
        .items
        .iter()
        .filter(|i| format!("{i:?}").contains("a job you backgrounded has ended"))
        .count();
    assert_eq!(
        said, 1,
        "and it is said once, in the one row that carried it"
    );
}

/// A job settlement as a held batch, for the doors that carry one into a turn of the harness's own.
fn held_job(owner: &str) -> crate::jobwatch::JobCompletion {
    crate::jobwatch::JobCompletion {
        memory: None,
        kind: crate::jobwatch::BackgroundKind::Job,
        owner: owner.into(),
        job: "j2".into(),
        command: "cargo build".into(),
        slug: None,
        state: "exited 0".into(),
        produced: 12,
        elapsed_ms: 1500,
        detail: String::new(),
        answer: String::new(),
        arrived: std::time::SystemTime::now(),
        later: false,
    }
}

/// The wall continuation and the re-seat turn are doors too: the row carrying the batch went in,
/// so a round that fails afterwards does not make the batch owed again.
#[test]
fn a_batch_a_wall_door_said_and_then_failed_is_not_owed_again() {
    let dir = Scratch::new("hdfix-wall-said");
    let Some((mut h, _path)) = harness_on_a_store(&dir, "hdfix-wall-said") else {
        return;
    };
    let watch = h.job_watch.clone().expect("a session's watcher set");
    watch.hold(vec![held_job("hdfix-wall-said")]);
    assert!(
        h.continue_after_wall().is_err(),
        "the premise: the rows went in and the rounds failed"
    );
    assert_eq!(
        watch.held_count(),
        0,
        "continue_after_wall put a said batch back"
    );

    watch.hold(vec![held_job("hdfix-wall-said")]);
    assert!(h.run_after_reseat("re-seated").is_err());
    assert_eq!(
        watch.held_count(),
        0,
        "run_after_reseat put a said batch back"
    );
}

/// Opening a session by id is the way back from an archive: the row is cleared at the one door every
/// opening takes, and the note names the reason it had been away. No harness and no GGUF - the seam
/// is the store write the open makes.
#[test]
fn opening_an_archived_session_takes_it_back_into_the_list() {
    let dir = Scratch::new("unarchive-on-open");
    let store = Store::open(&dir.0.join("one.db")).expect("a store");
    store
        .put_session(&SessionRecord {
            id: "s-away".into(),
            title: Some("the one put away".into()),
            model_id: "qwen".into(),
            dialect_sha: "d".into(),
            workspace_root: "/w".into(),
            owner: "dead".into(),
            approvers: Vec::new(),
            role: None,
            parent_session_id: None,
        })
        .expect("a session row");
    store
        .set_archived("s-away", true, Some("the question was answered"))
        .expect("the archive");
    assert!(store.list_sessions().expect("the list").is_empty());

    let stored = store.session("s-away").expect("a read").expect("the row");
    let mut notes = Vec::new();
    crate::harness::open::unarchive_on_open(Some(&store), &stored, &mut notes);

    assert_eq!(
        store.list_sessions().expect("the list").len(),
        1,
        "opening it by id put it back"
    );
    assert_eq!(notes.len(), 1, "and the head is told why it was away");
    assert!(
        notes[0].contains("the question was answered"),
        "the note carries the archiver's reason: {notes:?}"
    );
}

/// A reviewer the auto-archive put away is opened again by id, at the same door, and the
/// note carries the rule's reason.
#[test]
fn an_auto_archived_reviewer_is_opened_again_by_id() {
    use letibot_tools::lifecycle::autoarchive;
    let dir = Scratch::new("auto-archive-resume");
    let store = Store::open(&dir.0.join("one.db")).expect("a store");
    let id = "s-gatekeeper-k-sub-1";
    store
        .put_session(&SessionRecord {
            id: id.into(),
            title: None,
            model_id: "qwen".into(),
            dialect_sha: "d".into(),
            workspace_root: "/tmp/letibot-review-clones/review-row-1-7-0".into(),
            owner: "dead".into(),
            approvers: Vec::new(),
            role: Some("gatekeeper".into()),
            parent_session_id: Some("s-gatekeeper-k".into()),
        })
        .expect("a session row");
    store
        .enqueue_review(
            &letibot_tokencore::store::NewReview {
                id: "row-1".into(),
                repository: "/repo".into(),
                target: "main".into(),
                kind: letibot_tokencore::store::ReviewKind::Branch,
                session_id: "s-author".into(),
                branch: "agent/row-1".into(),
                worktree: None,
                base_sha: "b".into(),
                head_sha: "h".into(),
                brief: "the ask".into(),
                priority: letibot_tokencore::store::MergePriority::Subagent,
                fixes: None,
                evidence: String::new(),
            },
            "test",
            1,
        )
        .expect("the row");
    store
        .record_transition(
            "review",
            "row-1",
            "/repo",
            Some("reviewing"),
            "rejected",
            &format!("reviewer:{id}"),
            "no",
            letibot_metrics::now_ms(),
        )
        .expect("the verdict");
    let write = autoarchive::write_to(&store);
    let out = autoarchive::sweep(
        &store,
        &autoarchive::Here::this_process(),
        &autoarchive::no_daemon,
        0,
        letibot_metrics::now_ms() as i64,
        Some(&write),
    );
    assert!(out.iter().any(|d| d.id == id && d.archived), "{out:?}");
    assert!(store.list_sessions().expect("the list").is_empty());

    let stored = store.session(id).expect("a read").expect("the row stays");
    let mut notes = Vec::new();
    crate::harness::open::unarchive_on_open(Some(&store), &stored, &mut notes);
    assert_eq!(store.list_sessions().expect("the list").len(), 1);
    assert!(notes[0].contains("verdict delivered"), "{notes:?}");
}

/// A turn given to a session this daemon already holds never opens it, so the row is cleared there
/// too: a session another process archived works in sight rather than out of it. No harness and no
/// GGUF - the seam is the store write the turn makes.
#[test]
fn a_turn_given_to_an_archived_session_takes_it_back_into_the_list() {
    let dir = Scratch::new("unarchive-on-turn");
    let store = Store::open(&dir.0.join("one.db")).expect("a store");
    store
        .put_session(&SessionRecord {
            id: "s-away".into(),
            title: Some("the one put away".into()),
            model_id: "qwen".into(),
            dialect_sha: "d".into(),
            workspace_root: "/w".into(),
            owner: "dead".into(),
            approvers: Vec::new(),
            role: None,
            parent_session_id: None,
        })
        .expect("a session row");
    // A session in the list is not written to by a turn: nothing is said and nothing moves.
    assert_eq!(
        crate::harness::open::unarchive_on_turn(Some(&store), "s-away"),
        None
    );
    assert_eq!(store.list_sessions().expect("the list").len(), 1);

    store
        .set_archived("s-away", true, Some("verdict delivered"))
        .expect("the archive");
    assert!(store.list_sessions().expect("the list").is_empty());
    let said = crate::harness::open::unarchive_on_turn(Some(&store), "s-away")
        .expect("a turn in an archived session is said");
    assert!(
        said.contains("verdict delivered"),
        "the note carries the archiver's reason: {said}"
    );
    assert!(
        said.contains("a turn is being run in it"),
        "and says what brought it back: {said}"
    );
    assert_eq!(
        store.list_sessions().expect("the list").len(),
        1,
        "the turn put it back in the list"
    );

    // A session the store has never seen is no archive to clear, and a daemon with no store has
    // nothing to ask: neither invents a sentence.
    assert_eq!(
        crate::harness::open::unarchive_on_turn(Some(&store), "s-unknown"),
        None
    );
    assert_eq!(
        crate::harness::open::unarchive_on_turn(None, "s-away"),
        None
    );
}

/// A head's two halves of the list are one store read each: what a daemon is not holding is in
/// `list`, and what it has put out of sight is in `list_archived` - the group a head draws - and a
/// row is in exactly one of them.
#[test]
fn the_archived_half_of_the_list_is_read_from_the_store() {
    use letibot_sessionlog::registry::SessionSource;

    let dir = Scratch::new("archived-half");
    let path = dir.0.join("sessions.db");
    let mut cfg = Config::for_this_box(&dir.0);
    cfg.store = Some(path.clone());
    let open = Store::open(&path).expect("a store");
    for (id, title) in [
        ("s-here", "the one in the list"),
        ("s-away", "the one away"),
    ] {
        open.put_session(&SessionRecord {
            id: id.into(),
            title: Some(title.into()),
            model_id: "qwen".into(),
            dialect_sha: "d".into(),
            workspace_root: "/w".into(),
            owner: "dead".into(),
            approvers: Vec::new(),
            role: None,
            parent_session_id: None,
        })
        .expect("a session row");
    }
    open.set_archived("s-away", true, Some("the question was answered"))
        .expect("the archive");
    drop(open);

    // A daemon opening onto that store: the two halves it would answer a head with.
    let sessions = crate::sessions::StoreSessions::open(&cfg).expect("the daemon's store");
    let listed: Vec<String> = SessionSource::list(&*sessions)
        .into_iter()
        .map(|s| s.session_id)
        .collect();
    assert_eq!(
        listed,
        vec!["s-here"],
        "the list leaves the archived one out"
    );
    let archived = SessionSource::list_archived(&*sessions);
    assert_eq!(
        archived
            .iter()
            .map(|s| s.session_id.as_str())
            .collect::<Vec<_>>(),
        vec!["s-away"],
        "and the archived half holds it"
    );
    assert_eq!(archived[0].title, "the one away", "with the row's own name");
}

/// Another connection holding the store's write lock until told to let go: another daemon.
fn hold_the_write_lock(
    path: &std::path::Path,
) -> (std::sync::mpsc::Sender<()>, std::thread::JoinHandle<()>) {
    let (go, wait) = std::sync::mpsc::channel::<()>();
    let (held, is_held) = std::sync::mpsc::channel::<()>();
    let path = path.to_path_buf();
    let h = std::thread::spawn(move || {
        let c = letibot_tokencore::rusqlite::Connection::open(&path).unwrap();
        c.execute_batch("BEGIN IMMEDIATE").unwrap();
        held.send(()).unwrap();
        let _ = wait.recv();
        c.execute_batch("COMMIT").unwrap();
    });
    is_held.recv().unwrap();
    (go, h)
}

/// Plan 1.30: with the write lock held by another connection, an `Interrupt` ends a real
/// write's wait within a second, inside the store's own ladder and not after its 90 s.
#[test]
fn an_interrupt_ends_a_real_store_wait_within_a_second() {
    let dir = Scratch::new("j17-store-stop");
    let Some((h, path)) = harness_on_a_store(&dir, "j17-store-stop") else {
        return;
    };
    let (release, holder) = hold_the_write_lock(&path);
    let head = h.hub.attach("tui", "dead", Default::default(), 0);
    let stopper = {
        let hub = h.hub.clone();
        std::thread::spawn(move || {
            // A stop only means anything while the write is waiting, and the waiter's own state is
            // not readable from here: this is the wait it is racing, not a fact to wait on.
            std::thread::sleep(std::time::Duration::from_millis(300));
            hub.submit(
                &head.head_id,
                "stop-1",
                0,
                letibot_sessionlog::hub::CommandKind::Interrupt {
                    reason: "esc".into(),
                    by: letibot_sessionlog::stop::StopCause::Person,
                },
            );
            std::time::Instant::now()
        })
    };
    let r: Result<usize, _> = h.store_patiently("title", |s| {
        s.write_tx(|tx| {
            Ok(tx.execute(
                "UPDATE session SET title = 'held' WHERE id = 'j17-store-stop'",
                [],
            )?)
        })
    });
    let returned = std::time::Instant::now();
    let asked = stopper.join().unwrap();
    release.send(()).unwrap();
    holder.join().unwrap();
    let why = r
        .expect_err("the lock never freed before the stop")
        .to_string();
    assert!(why.contains("stopped"), "{why}");
    let after = returned.saturating_duration_since(asked);
    assert!(
        after < std::time::Duration::from_secs(1),
        "the interrupt took {after:?} to end the wait"
    );
}

/// A wait past a second is said while the store's ladder is still waiting, not after it.
#[test]
fn a_store_wait_is_said_while_it_waits() {
    let dir = Scratch::new("j17-store-said");
    let Some((h, path)) = harness_on_a_store(&dir, "j17-store-said") else {
        return;
    };
    let (release, holder) = hold_the_write_lock(&path);
    let releaser = {
        let hub = h.hub.clone();
        std::thread::spawn(move || {
            // The wait is said once it has run past `STORE_WAIT_SAID_AFTER`, and that line is the
            // fact this test needs the lock held for - not a number standing in for it.
            assert!(crate::testing::wait_until(crate::testing::PATIENCE, || {
                hub.retained().iter().any(|e| {
                    matches!(&e.event,
                        SessionEvent::Warning { code, .. } if code == "store_busy_wait")
                })
            }));
            release.send(()).unwrap();
        })
    };
    let n = h
        .store_patiently("title", |s| {
            s.write_tx(|tx| {
                Ok(tx.execute(
                    "UPDATE session SET title = 'waited' WHERE id = 'j17-store-said'",
                    [],
                )?)
            })
        })
        .expect("the lock freed and the write was made");
    releaser.join().unwrap();
    holder.join().unwrap();
    assert_eq!(n, 1);
    let said: Vec<String> = h
        .hub
        .retained()
        .iter()
        .filter_map(|e| match &e.event {
            SessionEvent::Warning { code, detail, .. } if code == "store_busy_wait" => {
                Some(detail.clone())
            }
            _ => None,
        })
        .collect();
    assert_eq!(said.len(), 1, "one line for one wait: {said:?}");
    assert!(said[0].contains("so far"), "{}", said[0]);
}

/// Esc during a busy-store wait leaves the turn's rows unwritten, so the batch the turn opened with
/// is not delivered: marking it would ack job results a restart then never tells again.
#[test]
fn esc_during_busy_store_wait_does_not_mark_batch_stored() {
    let dir = Scratch::new("b7-esc-busy");
    let Some((mut h, path)) = harness_on_a_store(&dir, "b7-esc-busy") else {
        return;
    };
    let watch = h.job_watch.clone().expect("a session's watcher set");
    watch.hold(vec![held_job("b7-esc-busy")]);
    let (release, holder) = hold_the_write_lock(&path);
    let head = h.hub.attach("tui", "dead", Default::default(), 0);
    let stopper = {
        let hub = h.hub.clone();
        std::thread::spawn(move || {
            // A stop only means anything while the write is waiting, and the waiter's own state is
            // not readable from here: this is the wait it is racing, not a fact to wait on.
            std::thread::sleep(std::time::Duration::from_millis(300));
            hub.submit(
                &head.head_id,
                "stop-1",
                0,
                letibot_sessionlog::hub::CommandKind::Interrupt {
                    reason: "esc".into(),
                    by: letibot_sessionlog::stop::StopCause::Person,
                },
            );
        })
    };
    let out = h.submit_operator("carry on");
    stopper.join().unwrap();
    release.send(()).unwrap();
    holder.join().unwrap();
    assert!(
        out.is_err(),
        "a turn whose rows were never written did not open"
    );
    assert_eq!(
        watch.held_count(),
        1,
        "the batch was marked delivered by rows that are only in memory"
    );
}

/// The rows a stopped turn left in memory are stored by the idle PASS, not by the next turn: a
/// restart before that turn finds nothing else that would write them, and the deliveries they were
/// never marked by stay owed.
#[test]
fn an_idle_pass_stores_the_rows_a_stopped_turn_left() {
    let dir = Scratch::new("b7-owed-idle");
    let Some((mut h, path)) = harness_on_a_store(&dir, "b7-owed-idle") else {
        return;
    };
    let (release, holder) = hold_the_write_lock(&path);
    let head = h.hub.attach("tui", "dead", Default::default(), 0);
    let stopper = {
        let hub = h.hub.clone();
        std::thread::spawn(move || {
            // A stop only means anything while the write is waiting, and the waiter's own state is
            // not readable from here: this is the wait it is racing, not a fact to wait on.
            std::thread::sleep(std::time::Duration::from_millis(300));
            hub.submit(
                &head.head_id,
                "stop-1",
                0,
                letibot_sessionlog::hub::CommandKind::Interrupt {
                    reason: "esc".into(),
                    by: letibot_sessionlog::stop::StopCause::Person,
                },
            );
        })
    };
    let out = h.submit_operator("carry on");
    stopper.join().unwrap();
    release.send(()).unwrap();
    holder.join().unwrap();
    assert!(
        out.is_err(),
        "the turn was refused while the store was locked"
    );

    let tid = h.transcript_id.clone();
    let reader = letibot_tokencore::store::Store::open_reader(&path).expect("a reader");
    let stored = reader.item_count(&tid).unwrap() as usize;
    let owed = h.session.ledger.rows().len();
    assert!(
        owed > stored,
        "the stopped turn's rows are in memory only, which is the state this pass is for"
    );
    assert!(
        h.persist_owed(),
        "an idle pass with rows owed stores nothing"
    );
    let after = letibot_tokencore::store::Store::open_reader(&path)
        .expect("a reader")
        .item_count(&tid)
        .unwrap() as usize;
    assert_eq!(after, owed, "every row the stopped turn left is on disk");
    assert!(
        !h.persist_owed(),
        "with nothing owed the pass does nothing, rather than write again"
    );
}

/// A steer a refused round handed back is still journaled: the session can park on a limit for
/// hours, and a restart must find the steer in the queue rather than in a buffer that died.
#[test]
fn a_steer_taken_by_a_refused_round_survives_a_restart() {
    use letibot_turn::SteeringSource;
    let dir = Scratch::new("b7-steer-back");
    let Some((mut h, path)) = harness_on_a_store(&dir, "b7-steer-back") else {
        return;
    };
    crate::restart::StoreJournal::attach(&h.hub, &path);
    let head = h.hub.attach("tui", "dead", Default::default(), 0);
    h.hub.submit(
        &head.head_id,
        "steer-1",
        0,
        letibot_sessionlog::hub::CommandKind::Prompt {
            text: "use the other port".into(),
            attachments: Vec::new(),
            context: None,
            from: None,
            delivery: Default::default(),
        },
    );
    let mut steering = h.steering();
    let taken = steering.try_next().expect("the round takes the steer");
    // The round is refused, and its own rows (a limit notice) are stored after it.
    steering.give_back(vec![taken]);
    h.persist().expect("the refused round's rows are stored");
    assert!(h.hub.journal_settled(std::time::Duration::from_secs(30)));
    drop(steering);
    drop(h);
    let back = Hub::new("b7-steer-back");
    assert_eq!(
        crate::restart::StoreJournal::attach(&back, &path),
        1,
        "the steer is gone from the queue, the journal and the transcript"
    );
}
