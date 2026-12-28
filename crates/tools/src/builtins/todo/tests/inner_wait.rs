//! A `wait_on` written INSIDE the `todos` entry it is for. The wait is normalized to the shape the
//! top-level list takes, so it rides the same checks and the same one write; what these tests pin is
//! the half normalization owns - which row the wait lands on, and what a wait that cannot agree
//! with its row costs.

use super::*;

use crate::exec::{JobId, JobState, JobView, MemoryCap, ScopeId, ScopeKind};

/// A job, as a daemon's table holds it - the fields a `job` wait reads and the rest obvious.
fn job(id: &str) -> JobView {
    let scope = || ScopeId {
        kind: ScopeKind::Session,
        name: "s".into(),
        path: std::path::PathBuf::from("/sys/fs/cgroup/x"),
    };
    JobView {
        id: JobId(id.into()),
        command: "scripts/soak.sh".into(),
        slug: None,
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

fn ok(inv: &Invocation) -> bool {
    inv.outcome == ToolOutcome::Ok
}

fn said(inv: &Invocation) -> String {
    format!("{:?} {}", inv.outcome, inv.payload)
}

/// Whether `content`'s row carries this wait.
fn waits(board: &Arc<TodoBoard>, content: &str, want: &TodoNeed) -> bool {
    board
        .snapshot()
        .iter()
        .any(|row| row.content == content && row.needs.iter().any(|n| n == want))
}

/// The operator's case: a row that waits for a job, written as one entry. No `content` in the
/// `wait_on` - the entry IS the row - and the wait lands on that row in the same write.
#[test]
fn a_wait_on_written_inside_its_own_entry_lands_the_row_and_the_wait() {
    let board = Arc::new(TodoBoard::new(Vec::new()));
    let tool = TodoWriteTool::new(board.clone());
    let jobs = vec![job("j7")];

    let r = tool.write(
        &json!({"todos": [{"content": "run the soak", "status": "pending",
                           "wait_on": {"job": "j7"}}]}),
        Some(&jobs),
    );
    assert!(ok(&r), "{}", said(&r));
    assert!(
        waits(
            &board,
            "run the soak",
            &TodoNeed::Job {
                handle: "j7".into()
            }
        ),
        "the row carries the job wait: {:?}",
        board.snapshot()
    );
    assert!(
        r.payload.contains("j7"),
        "the reply says which wait the row took: {}",
        r.payload
    );
}

/// The same wait with the row named inside its own `wait_on`: allowed, and it has to AGREE. A
/// `content` that names another row is refused by the row's own name, and nothing is written - the
/// two spellings of one fact cannot disagree silently.
#[test]
fn an_inner_wait_that_names_another_row_is_refused_and_nothing_is_written() {
    let board = Arc::new(TodoBoard::new(Vec::new()));
    let tool = TodoWriteTool::new(board.clone());
    let jobs = vec![job("j7")];

    let r = tool.write(
        &json!({"todos": [{"content": "run the soak", "status": "pending",
                           "wait_on": {"content": "some other row", "job": "j7"}}]}),
        Some(&jobs),
    );
    assert!(
        matches!(r.outcome, ToolOutcome::Failed { .. }),
        "a `wait_on` for another row is refused, not silently moved: {:?}",
        r.outcome
    );
    let said = said(&r);
    assert!(
        said.contains("run the soak") && said.contains("not its own row"),
        "the refusal names the row it is about: {said}"
    );
    assert!(board.snapshot().is_empty(), "nothing was written");
}

/// The other half of the rule: naming its OWN row is fine, quoted exactly or not.
#[test]
fn an_inner_wait_may_name_the_row_it_sits_on() {
    let board = Arc::new(TodoBoard::new(Vec::new()));
    let tool = TodoWriteTool::new(board.clone());
    let jobs = vec![job("j7")];

    let r = tool.write(
        &json!({"todos": [{"content": "run the soak", "status": "pending",
                           "wait_on": {"content": "run the soak", "job": "j7"}}]}),
        Some(&jobs),
    );
    assert!(ok(&r), "{}", said(&r));
    assert!(
        waits(
            &board,
            "run the soak",
            &TodoNeed::Job {
                handle: "j7".into()
            }
        ),
        "{:?}",
        board.snapshot()
    );
}

/// An inner wait on ANOTHER row of this board - the `row` form, which a top-level entry could
/// always take. The row it names is already on the board, which is what that form requires.
#[test]
fn an_inner_wait_may_name_another_row_of_the_board() {
    let board = Arc::new(TodoBoard::new(vec![item(
        "finish the store split",
        TodoStatus::Pending,
    )]));
    let tool = TodoWriteTool::new(board.clone());

    let r = tool.write(
        &json!({"todos": [{"content": "re-run the suite", "status": "pending",
                           "wait_on": {"row": "finish the store split"}}]}),
        None,
    );
    assert!(ok(&r), "{}", said(&r));
    assert!(
        waits(
            &board,
            "re-run the suite",
            &TodoNeed::Row {
                content: "finish the store split".into()
            }
        ),
        "{:?}",
        board.snapshot()
    );
}

/// Both spellings in ONE call: the top-level list still works beside entries that carry their own,
/// and each wait lands on the row it was written for.
#[test]
fn a_top_level_wait_and_an_inner_one_ride_the_same_write() {
    let board = Arc::new(TodoBoard::new(vec![item("first", TodoStatus::Pending)]));
    let tool = TodoWriteTool::new(board.clone());
    let jobs = vec![job("j7"), job("j8")];

    let r = tool.write(
        &json!({"todos": [{"content": "first", "status": "in_progress"},
                          {"content": "second", "status": "pending",
                           "wait_on": {"job": "j8"}}],
                "wait_on": [{"content": "first", "job": "j7"}]}),
        Some(&jobs),
    );
    assert!(ok(&r), "{}", said(&r));
    assert!(
        waits(
            &board,
            "first",
            &TodoNeed::Job {
                handle: "j7".into()
            }
        ),
        "the top-level wait landed: {:?}",
        board.snapshot()
    );
    assert!(
        waits(
            &board,
            "second",
            &TodoNeed::Job {
                handle: "j8".into()
            }
        ),
        "the inner one landed on its own row: {:?}",
        board.snapshot()
    );
    assert_eq!(
        board.snapshot()[0].status,
        TodoStatus::InProgress,
        "and the row's own state moved in the same write"
    );
}

/// `target` writes a CHILD's board and an inner wait is an edge on a row of this one: one call,
/// one board, the rule the top-level `wait_on` already follows.
#[test]
fn a_target_write_with_an_inner_wait_is_refused() {
    let own = Arc::new(TodoBoard::new(vec![]));
    let child = Arc::new(TodoBoard::new(vec![]));
    let fake = Arc::new(FakeChildren {
        board: child.clone(),
    });
    let tool = TodoWriteTool::with_children(own.clone(), fake);

    let r = tool.write(
        &json!({"target": "s-1-sub-2",
                "todos": [{"content": "run the soak", "status": "pending",
                           "wait_on": {"job": "j7"}}]}),
        Some(&vec![job("j7")]),
    );
    assert!(
        matches!(r.outcome, ToolOutcome::Failed { .. }),
        "the two do not mix: {:?}",
        r.outcome
    );
    assert!(
        said(&r).contains("one call, one board"),
        "and the refusal says why: {}",
        said(&r)
    );
    assert!(
        child.snapshot().is_empty(),
        "the child's board was untouched"
    );
}
