//! One `todo_write` call is ONE write: a row's status and its edges land together, or neither does.

use super::*;

use crate::exec::{JobId, JobState, JobView, MemoryCap, ScopeId, ScopeKind};

/// A running job, as this session's table holds it - what `wait_on`'s `job` resolves against.
fn running(handle: &str, slug: &str) -> JobView {
    let scope = || ScopeId {
        kind: ScopeKind::Session,
        name: "s".into(),
        path: std::path::PathBuf::from("/sys/fs/cgroup/x"),
    };
    JobView {
        id: JobId(handle.into()),
        command: "scripts/correctness_gate.sh".into(),
        slug: Some(slug.into()),
        scope: scope(),
        owner: scope(),
        cwd: "/".into(),
        pid: 1,
        background: Some(letibot_transcript::Backgrounding::Asked),
        state: JobState::Running,
        elapsed: Duration::from_secs(1),
        ran_for: None,
        produced: 0,
        since_last_output: None,
        memory_cap: MemoryCap::NotAsked,
        memory: None,
        output_file: None,
        env_report: None,
        marks: Vec::new(),
        holding: None,
        io: None,
        io_marks: Default::default(),
    }
}

fn said(inv: &Invocation) -> String {
    format!("{:?} {}", inv.outcome, inv.payload)
}

fn ok(inv: &Invocation) -> bool {
    inv.outcome == ToolOutcome::Ok
}

/// The call the operator reported: a row marked in progress AND the wait it is in progress for, in
/// one call. A reader must never see the status without the edge - which is what the ONE version
/// bump proves, since the version is the only thing the harness writes and announces on. Three
/// writes would be three.
#[test]
fn a_row_marked_in_progress_and_its_wait_are_one_write() {
    let board = Arc::new(TodoBoard::new(Vec::new()));
    let tool = TodoWriteTool::new(board.clone());
    let jobs = vec![running("j123", "gate")];
    let before = board.version();
    let r = tool.write(
        &json!({
            "todos": [{"content": "collect the answer", "status": "in_progress"}],
            "wait_on": [{"content": "collect the answer", "job": "gate"}]
        }),
        Some(&jobs),
    );
    assert!(ok(&r), "{}", said(&r));
    let row = &board.snapshot()[0];
    assert_eq!(row.status, TodoStatus::InProgress, "{row:?}");
    assert_eq!(
        row.needs,
        vec![TodoNeed::Job {
            handle: "j123".into()
        }],
        "the status and the edge are on the row: {row:?}"
    );
    assert_eq!(
        board.version(),
        before + 1,
        "one call, one write: a second bump would be a second state a reader could see"
    );
    // And the reply is both halves of the call, not one.
    assert!(r.payload.contains("collect the answer"), "{}", r.payload);
    assert!(r.payload.contains("waits changed on 1"), "{}", r.payload);
}

/// The same call when the wait cannot resolve: the status does not move either. Today's shape was
/// two calls, so the `update` had landed by the time the wait was refused - a row in progress with
/// nothing in its way.
#[test]
fn a_call_whose_wait_cannot_resolve_writes_neither_half() {
    let board = Arc::new(TodoBoard::new(vec![item(
        "collect the answer",
        TodoStatus::Pending,
    )]));
    let tool = TodoWriteTool::new(board.clone());
    let jobs = vec![running("j123", "gate")];
    let before = board.version();
    let r = tool.write(
        &json!({
            "update": [{"content": "collect the answer", "status": "in_progress"}],
            "wait_on": [{"content": "no row of mine", "job": "gate"}]
        }),
        Some(&jobs),
    );
    assert!(!ok(&r), "{}", said(&r));
    let refusal = said(&r);
    assert!(
        refusal.contains("no row of mine"),
        "the refusal names what did not resolve: {refusal}"
    );
    let row = &board.snapshot()[0];
    assert_eq!(
        row.status,
        TodoStatus::Pending,
        "the status did not move: {row:?}"
    );
    assert!(row.needs.is_empty(), "and no edge was stored: {row:?}");
    assert_eq!(board.version(), before, "so nothing is announced at all");
}

/// And when the WAIT itself is refused before the board is reached - an ended job - the same holds:
/// the parse happens before the write, so nothing of the call lands.
#[test]
fn a_wait_refused_before_the_write_lands_nothing_of_the_call() {
    let board = Arc::new(TodoBoard::new(vec![item(
        "collect the answer",
        TodoStatus::Pending,
    )]));
    let tool = TodoWriteTool::new(board.clone());
    let jobs = Vec::new();
    let before = board.version();
    let r = tool.write(
        &json!({
            "todos": [{"content": "collect the answer", "status": "in_progress"}],
            "wait_on": [{"content": "collect the answer", "job": "no-such-job"}]
        }),
        Some(&jobs),
    );
    assert!(!ok(&r), "{}", said(&r));
    assert!(said(&r).contains("no-such-job"), "{}", said(&r));
    assert_eq!(board.snapshot()[0].status, TodoStatus::Pending);
    assert_eq!(board.version(), before);
}

/// An edge attached twice is one wait and one announcement: the second call finds it there and
/// moves nothing. That is the compare-and-set the wake hangs on - the version only moves when the
/// edge it names was not on the row.
#[test]
fn an_edge_attached_twice_is_one_wake() {
    let board = Arc::new(TodoBoard::new(vec![item(
        "run the gate",
        TodoStatus::InProgress,
    )]));
    let tool = TodoWriteTool::new(board.clone());
    let jobs = vec![running("j123", "gate")];
    let args = json!({"wait_on": [{"content": "run the gate", "job": "j123"}]});
    let first = tool.write(&args, Some(&jobs));
    assert!(ok(&first), "{}", said(&first));
    let after = board.version();
    let second = tool.write(&args, Some(&jobs));
    assert!(
        ok(&second),
        "a wait already there is not a refusal: {}",
        said(&second)
    );
    assert_eq!(
        board.version(),
        after,
        "the second attach moved nothing, so nothing is written or announced again"
    );
    assert_eq!(
        board.snapshot()[0].needs.len(),
        1,
        "and the row carries the edge once"
    );
    assert!(
        second.payload.contains("waits changed on 0"),
        "the reply says so: {}",
        second.payload
    );
}

/// The other door onto an edge - `queue enqueue`'s `todo` - is the same compare-and-set: the second
/// enqueue of a branch this row already waits on is a no-op, so it is not a second wait either.
#[test]
fn an_attach_of_an_edge_the_row_has_is_a_no_op() {
    let board = Arc::new(TodoBoard::new(vec![item(
        "push once the review lands",
        TodoStatus::InProgress,
    )]));
    let need = TodoNeed::Queue { id: "m-7".into() };
    assert!(
        board
            .attach("push once the review lands", need.clone())
            .expect("the row is there"),
        "the first attach puts the edge on"
    );
    let after = board.version();
    assert!(
        !board
            .attach("push once the review lands", need.clone())
            .expect("the row is still there"),
        "and the second finds it there"
    );
    assert_eq!(board.version(), after, "so it is not a second wake");
    assert_eq!(board.snapshot()[0].needs, vec![need]);
}

/// An edge resolved twice is ONE note: the removal is the compare-and-set, so a second pass over the
/// same ending has nothing left to flip and the version - the announcement - does not move again.
#[test]
fn an_edge_resolved_twice_is_one_wake() {
    let board = TodoBoard::new(vec![waiting_on_a_job("deploy", "j9")]);
    let resolved = board.resolve_waits(|_| Some("j9 ended (exit 0)".to_string()), |_| None);
    assert_eq!(
        resolved,
        vec![ResolvedWait {
            handle: "j9".into(),
            said: "j9 ended (exit 0)".into(),
            rows: vec!["deploy".into()],
        }]
    );
    let after = board.version();
    let again = board.resolve_waits(|_| Some("j9 ended (exit 0)".to_string()), |_| None);
    assert!(
        again.is_empty(),
        "the second pass answers nothing: {again:?}"
    );
    assert_eq!(board.version(), after, "and announces nothing again");
    assert!(board.snapshot()[0].needs.is_empty());
}

/// A row the resolved edge CLOSES is closed in the same write the edge comes off: one bump for both,
/// so a crash cannot leave a row free of its wait and still open - the state nobody was told about.
#[test]
fn a_resolved_edge_closes_its_row_in_the_same_write() {
    let board = TodoBoard::new(vec![TodoItem {
        needs: vec![TodoNeed::Queue { id: "m-9".into() }],
        ..item("push once it lands", TodoStatus::InProgress)
    }]);
    let before = board.version();
    let mut closed: Vec<String> = Vec::new();
    let resolved = board.resolve_waits(
        |_| Some("the queue row landed".to_string()),
        |r| {
            for content in &r.rows {
                closed.push(format!("{} closed `{content}`", r.handle));
            }
            Some(TodoStatus::Completed)
        },
    );
    assert_eq!(resolved.len(), 1);
    assert_eq!(
        board.version(),
        before + 1,
        "the close and the freed edge are ONE write, so one announcement"
    );
    let row = &board.snapshot()[0];
    assert!(row.needs.is_empty(), "{row:?}");
    assert_eq!(row.status, TodoStatus::Completed, "{row:?}");
    assert_eq!(closed, vec!["queue m-9 closed `push once it lands`"]);
}

/// A large board is not printed back on every call: the reply names the row the call moved
/// and counts the board, and a quote that matches nothing names the nearest rows rather than all
/// of them. A board of 188 rows cost 30 000 characters per call when every row was repeated.
#[test]
fn a_large_board_is_counted_not_repeated() {
    let rows: Vec<TodoItem> = (0..60)
        .map(|i| {
            item(
                &format!("row {i}: a long description of work that was done long ago, kept"),
                TodoStatus::Completed,
            )
        })
        .chain(std::iter::once(item(
            "benchmark the rig",
            TodoStatus::Pending,
        )))
        .collect();
    let board = Arc::new(TodoBoard::new(rows));
    let tool = TodoWriteTool::new(board.clone());

    let r = tool.write(
        &json!({"todos": [{"content": "benchmark the rig", "status": "in_progress"}]}),
        None,
    );
    assert!(ok(&r), "{}", said(&r));
    let p = said(&r);
    assert!(p.contains("[~] benchmark the rig"), "{p}");
    // The 60 finished rows are the history, not work left out: counted, never listed. The row
    // just moved is in progress on no wait, so it counts as open.
    assert!(p.contains("1 open, 0 waiting, 60 done"), "{p}");
    assert!(!p.contains("long ago"), "a finished row was listed: {p}");
    assert!(p.len() < 600, "the board was repeated: {} chars", p.len());

    let r = tool.write(
        &json!({"update": [{"content": "benchmark the rigs", "status": "completed"}]}),
        None,
    );
    assert!(!ok(&r));
    let p = said(&r);
    assert!(
        p.contains("`benchmark the rig`"),
        "the nearest row is named: {p}"
    );
    assert!(p.contains("more on the board"), "{p}");
    assert!(p.len() < 4_000, "every row was listed: {} chars", p.len());
}
