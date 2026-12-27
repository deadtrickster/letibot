//! A row that waits on ANOTHER board's row - an external seat's, or another session's of this
//! project: quiet while that row is open, and freed with one note the moment it is finished there.

use super::*;
use letibot_tokencore::store::{Store, TodoNeed, TodoStatus};

/// A directory of its own per test, removed when it ends.
struct Scratch(std::path::PathBuf);

impl Scratch {
    fn new(tag: &str) -> Self {
        let p = letibot_sessionlog::testing::scratch_root().join(format!(
            "{tag}-{}-{}",
            std::process::id(),
            letibot_sessionlog::registry::now_ms()
        ));
        std::fs::create_dir_all(&p).unwrap();
        Scratch(p)
    }

    /// The handle a bridge in this folder would carry: `cc@<folder>`, which is one of the words the
    /// project is known by - the other half of the same-project rule.
    fn seat(&self) -> String {
        format!(
            "cc@{}",
            self.0
                .file_name()
                .map(|n| n.to_string_lossy().to_lowercase())
                .unwrap_or_default()
        )
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// A session on the byte vocabulary, with a store of its own in `dir`.
fn a_harness(dir: &Scratch, id: &str) -> Harness {
    let mut cfg = Config::for_this_box(&dir.0);
    cfg.dialect = crate::Dialect::Qwen;
    cfg.store = Some(dir.0.join("sessions.db"));
    cfg.session_id = id.into();
    cfg.vocab_gguf = None;
    at_always_ask(&mut cfg);
    let parts = Parts::load(&cfg).expect("the byte vocabulary loads");
    Harness::open(&parts, cfg, Hub::new(id)).expect("the session opens")
}

/// The seat's board, written the way a bridge writes it: into the same store, under its handle.
fn seat_board(dir: &Scratch, seat: &str, rows: &[(&str, TodoStatus)]) {
    let store = Store::open(&dir.0.join("sessions.db")).expect("the store");
    let rows: Vec<letibot_tokencore::store::TodoItem> = rows
        .iter()
        .map(|(content, status)| letibot_tokencore::store::TodoItem {
            content: (*content).into(),
            status: *status,
            by: letibot_tokencore::store::TodoBy::Model,
            when: None,
            needs: Vec::new(),
            links: Vec::new(),
        })
        .collect();
    store.put_seat_todos(seat, &rows).expect("the seat's board");
}

/// A row on the session's own board waiting on `content` of `seat`.
fn wait_on(h: &mut Harness, row: &str, seat: &str, content: &str) {
    h.todos.upsert_model(&[(
        row.to_string(),
        TodoStatus::InProgress,
        vec![TodoNeed::Todo {
            seat: seat.to_string(),
            content: content.to_string(),
        }],
    )]);
}

const ROW: &str = "collect the package";
const TARGET: &str = "review the parity row";

/// The plan check says nothing while the other board's row is open - and the sweep, which runs at
/// open and at every nag tick, frees the edge with one note naming the seat and the row when that
/// board finishes it, and wakes the session because the row can start now.
#[test]
fn a_row_waiting_on_a_seats_row_is_held_and_then_freed_by_its_finishing() {
    let dir = Scratch::new("seat-wait-freed");
    let seat = dir.seat();
    seat_board(&dir, &seat, &[(TARGET, TodoStatus::InProgress)]);
    let mut h = a_harness(&dir, "s-r65-held");
    wait_on(&mut h, ROW, &seat, TARGET);

    assert!(
        h.nag_notice().is_none(),
        "the check has nothing to say while another board's row is open"
    );
    let freed = h.resolve_ended_waits();
    assert_eq!(freed.waits, 0, "nothing has ended there");
    assert_eq!(
        h.todos.snapshot()[0].needs,
        vec![TodoNeed::Todo {
            seat: seat.clone(),
            content: TARGET.into(),
        }],
        "the edge stands while that row is open"
    );

    // The seat marks its row done - what its own `todo_write` writes to the store.
    seat_board(&dir, &seat, &[(TARGET, TodoStatus::Completed)]);
    let freed = h.resolve_ended_waits();
    assert_eq!(freed.waits, 1, "one wait was freed");
    assert!(
        freed.wake,
        "the row can start now, so the note rides a turn rather than a silent line"
    );
    let said = h.board_notices.join("\n");
    assert!(
        said.contains(&format!("{seat} finished \"{TARGET}\"")) && said.contains(ROW),
        "the note names the seat, its row and yours: {said}"
    );
    assert!(
        h.todos.snapshot()[0].needs.is_empty(),
        "the edge is off the row"
    );
    // And the row is work the check may speak about again.
    let board = h.todos.snapshot();
    let children = h.child_sessions();
    let jobs = h.running_jobs(&board);
    assert!(
        letibot_tools::builtins::todo::is_ready(&board, &board[0], &children, &jobs),
        "nothing is in its way now"
    );
}

/// A row the seat DROPS, or one the operator struck off there, frees the wait too and says which:
/// a board is replaced whole, so a row that is gone is a row somebody dropped.
#[test]
fn a_row_that_is_dropped_or_struck_off_frees_the_wait_and_says_so() {
    let dir = Scratch::new("seat-wait-gone");
    let seat = dir.seat();
    seat_board(
        &dir,
        &seat,
        &[
            (TARGET, TodoStatus::InProgress),
            ("a row it keeps", TodoStatus::InProgress),
        ],
    );
    let mut h = a_harness(&dir, "s-r65-gone");
    wait_on(&mut h, ROW, &seat, TARGET);
    assert_eq!(h.resolve_ended_waits().waits, 0);

    // Dropped: the board is written without it.
    seat_board(&dir, &seat, &[("a row it keeps", TodoStatus::InProgress)]);
    let freed = h.resolve_ended_waits();
    assert_eq!(freed.waits, 1);
    let said = h.board_notices.join("\n");
    assert!(
        said.contains(&format!("`{TARGET}` is no longer on {seat}'s board")),
        "{said}"
    );

    // And struck off: the row is still there, marked cancelled.
    let dir = Scratch::new("seat-wait-struck");
    let seat = dir.seat();
    seat_board(&dir, &seat, &[(TARGET, TodoStatus::InProgress)]);
    let mut h = a_harness(&dir, "s-r65-struck");
    wait_on(&mut h, ROW, &seat, TARGET);
    assert_eq!(h.resolve_ended_waits().waits, 0);
    seat_board(&dir, &seat, &[(TARGET, TodoStatus::Cancelled)]);
    assert_eq!(h.resolve_ended_waits().waits, 1);
    let said = h.board_notices.join("\n");
    assert!(
        said.contains(&format!("{seat} struck \"{TARGET}\" off")),
        "{said}"
    );
}

/// The daemon's own `todo_write`, seated at open: a wait on a seat's row is accepted when that
/// board is there, and refused by name when it is not - the store is read in the call that writes
/// it, so nothing is written on a refusal.
#[test]
fn the_seated_tool_writes_the_wait_or_refuses_the_seat_by_name() {
    let dir = Scratch::new("seat-wait-tool");
    let seat = dir.seat();
    seat_board(&dir, &seat, &[(TARGET, TodoStatus::InProgress)]);
    let h = a_harness(&dir, "s-r65-tool");
    let mut sink = letibot_tools::events::NullToolSink;
    let call = |args: &str| ToolCall {
        id: "c1".into(),
        name: "todo_write".into(),
        arguments: args.into(),
    };

    let unknown = h.runtime.invoke(
        "t1",
        &call(
            r#"{"todos": [{"content": "wait for it", "status": "in_progress",
                "needs": [{"kind": "todo", "seat": "cc@no-such-seat", "content": "x"}]}]}"#,
        ),
        &mut sink,
    );
    assert!(!unknown.is_grounded(), "{}", unknown.payload);
    assert!(
        format!("{:?}", unknown.outcome).contains("cc@no-such-seat"),
        "the refusal is by name: {:?}",
        unknown.outcome
    );
    assert!(h.todos.snapshot().is_empty(), "nothing was written");

    let wrote = h.runtime.invoke(
        "t2",
        &call(&format!(
            r#"{{"todos": [{{"content": "{ROW}", "status": "in_progress",
                "needs": [{{"kind": "todo", "seat": "{seat}", "content": "{TARGET}"}}]}}]}}"#
        )),
        &mut sink,
    );
    assert!(wrote.is_grounded(), "{}", wrote.payload);
    assert_eq!(
        h.todos.snapshot()[0].needs,
        vec![TodoNeed::Todo {
            seat: seat.clone(),
            content: TARGET.into(),
        }],
        "the edge the daemon wrote is the one its sweep will free"
    );
    assert!(
        h.nag_notice().is_none(),
        "and the row is quiet while that board's row is open"
    );
}

/// A board of this project that is not there is SAID to be gone; a board of another project is
/// never read at all - the wait stands rather than being freed by something this project cannot
/// see, which is the same rule the write refuses on.
#[test]
fn a_gone_board_is_said_to_be_gone_and_another_projects_is_not_read() {
    let dir = Scratch::new("seat-wait-unread");
    let seat = dir.seat();
    seat_board(&dir, &seat, &[(TARGET, TodoStatus::InProgress)]);
    let mut h = a_harness(&dir, "s-r65-unread");
    // A seat of THIS project whose board is no longer there: the row is named, and the board has
    // gone - which is an ending the model is owed.
    wait_on(&mut h, ROW, &format!("{seat}:twin"), TARGET);
    assert_eq!(h.resolve_ended_waits().waits, 1);
    assert!(
        h.board_notices
            .join("\n")
            .contains(&format!("{seat}:twin's board is gone")),
        "{:?}",
        h.board_notices
    );

    // And a seat of ANOTHER project: nothing here reads it, so nothing here frees the wait.
    let mut h = a_harness(&dir, "s-r65-elsewhere");
    wait_on(&mut h, ROW, "cc@another-project", TARGET);
    assert_eq!(h.resolve_ended_waits().waits, 0);
    assert_eq!(h.todos.snapshot()[0].needs.len(), 1, "the edge stands");
}

// ===== A wait on the merge queue =====

/// A review row and the landing that answers it, written the way `queue enqueue` and the queue
/// write them: `review` is the id the tool answers with, the merge row names it.
fn a_queue_row(dir: &Scratch, review: &str, merge: &str) {
    let store = Store::open(&dir.0.join("sessions.db")).expect("the store");
    store
        .enqueue_review(
            &letibot_tokencore::store::NewReview {
                id: review.into(),
                repository: dir.0.display().to_string(),
                target: "main".into(),
                kind: letibot_tokencore::store::ReviewKind::Branch,
                session_id: "s-r384".into(),
                branch: "agent/one".into(),
                worktree: None,
                base_sha: String::new(),
                head_sha: "aaaa".into(),
                brief: "the work".into(),
                priority: letibot_tokencore::store::MergePriority::Subagent,
                fixes: None,
                evidence: "enqueued".into(),
            },
            "test",
            1,
        )
        .expect("the review row");
    assert!(
        store
            .approve_review(
                review,
                &letibot_tokencore::store::Approval {
                    expect: letibot_tokencore::store::ReviewState::Waiting,
                    expect_owner: None,
                    reviewed_sha: "aaaa".into(),
                    reviewed_base: String::new(),
                    by: "reviewer:r1".into(),
                    reasons: vec!["fine".into()],
                    files: vec![],
                    commands: vec![],
                    why: "accepted".into(),
                    merge_id: merge.into(),
                },
                2,
            )
            .expect("the approval")
    );
}

/// Move that landing to `to`, with `why` on it, as the queue's own sweep would.
fn the_landing(dir: &Scratch, merge: &str, to: letibot_tokencore::store::MergeState, why: &str) {
    let store = Store::open(&dir.0.join("sessions.db")).expect("the store");
    let row = store
        .merge_row(merge)
        .expect("a readable queue")
        .expect("the row");
    let mut mv = letibot_tokencore::store::Move::new("test", why);
    if matches!(
        to,
        letibot_tokencore::store::MergeState::Landed
            | letibot_tokencore::store::MergeState::LandedLocal
    ) {
        mv = mv.set("landed_sha", "0123456789abcdef0123456789abcdef01234567");
    }
    assert!(
        store
            .move_merge(merge, row.state, to, &mv, 3)
            .expect("the move")
    );
}

/// A row that waits on the merge queue is quiet while its landing is in the queue, CLOSED with one
/// sentence when that branch lands, and left open with the reason when the landing ends without it.
#[test]
fn a_row_waiting_on_the_merge_queue_is_closed_by_the_landing_and_says_why_when_it_is_not() {
    use letibot_tokencore::store::{MergeState, TodoNeed, TodoStatus};
    let dir = Scratch::new("queue-wait-landed");
    a_queue_row(&dir, "rv-1", "m-rv-1");
    let mut h = a_harness(&dir, "s-r384-landed");
    // The need names the REVIEW id, which is what `queue enqueue` answered; the landing that
    // answers it is the merge row that names that review.
    h.todos.upsert_model(&[(
        ROW.to_string(),
        TodoStatus::InProgress,
        vec![TodoNeed::Queue { id: "rv-1".into() }],
    )]);
    assert_eq!(h.resolve_ended_waits().waits, 0, "still in the queue");
    assert_eq!(h.todos.snapshot()[0].needs.len(), 1, "the edge stands");

    the_landing(&dir, "m-rv-1", MergeState::Landed, "landed on `main`");
    let freed = h.resolve_ended_waits();
    assert_eq!(freed.waits, 1, "the landing freed the wait");
    // The row is closed, so there is nothing left to start: the sentence is the session's own line
    // rather than a turn's notice, and it is written once.
    let said: String = h
        .session
        .items
        .iter()
        .map(|i| format!("{i:?}"))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        said.contains("todo &apos;collect the package&apos; closed")
            || said.contains("todo 'collect the package' closed"),
        "the sentence the operator asked for: {said}"
    );
    assert!(
        said.contains("landed on main at 0123456789"),
        "naming the branch, the target and the sha: {said}"
    );
    assert_eq!(
        h.todos.snapshot()[0].status,
        TodoStatus::Completed,
        "the board closed the row"
    );
}

/// A landing that ends without landing frees the wait and leaves the todo OPEN, saying why: the
/// work is still the model's.
#[test]
fn a_queue_row_that_never_landed_leaves_the_todo_open_with_the_reason() {
    use letibot_tokencore::store::{MergeState, TodoNeed, TodoStatus};
    let dir = Scratch::new("queue-wait-failed");
    a_queue_row(&dir, "rv-2", "m-rv-2");
    let mut h = a_harness(&dir, "s-r384-failed");
    h.todos.upsert_model(&[(
        ROW.to_string(),
        TodoStatus::InProgress,
        vec![TodoNeed::Queue {
            id: "m-rv-2".into(),
        }],
    )]);
    the_landing(
        &dir,
        "m-rv-2",
        MergeState::Failed,
        "the gate failed on the rebased branch: a test is red",
    );
    let freed = h.resolve_ended_waits();
    assert_eq!(freed.waits, 1, "the wait is over");
    let said = h.board_notices.join("\n");
    assert!(
        said.contains("ended `failed` without landing") && said.contains("a test is red"),
        "{said}"
    );
    let row = &h.todos.snapshot()[0];
    assert_eq!(row.status, TodoStatus::InProgress, "the todo stays open");
    assert!(row.needs.is_empty(), "the edge is gone");
}

/// A report published for a row of an idle session: the poller rings, and the wake puts the link on
/// the row, stores it and runs no turn.
#[test]
fn a_wake_puts_a_published_report_on_its_row_and_runs_no_turn() {
    let dir = Scratch::new("report-link");
    let mut h = a_harness(&dir, "s-report-link");
    let words = "a row only this test has a report for";
    h.todos
        .upsert_model(&[(words.to_string(), TodoStatus::Completed, Vec::new())]);
    let link: letibot_tokencore::store::RowLink = serde_json::from_value(serde_json::json!({
        "kind": "artifact", "id": "the-report", "url": "https://c.example/a/the-report",
    }))
    .unwrap();
    letibot_tools::artifacts::feed().found(vec![(
        letibot_tokencore::store::row_id(words),
        link.clone(),
    )]);
    assert!(h.wake().expect("the wake").is_none(), "no turn for a link");
    assert_eq!(h.todos.snapshot()[0].links, vec![link.clone()]);
    let stored = Store::open(&dir.0.join("sessions.db"))
        .expect("the store")
        .todos("s-report-link")
        .expect("the board");
    assert_eq!(stored[0].links, vec![link]);
}
