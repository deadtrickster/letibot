//! `[tools] todo_write_partial`, the knob that decides what a `todos` list with a bad entry in it
//! costs. On (the default): the good entries are written and the bad one is named by its index, so
//! one typo does not throw away the rest of the plan. Off: the old rule, one bad entry refuses the
//! whole call and nothing is written.

use super::*;

use crate::exec::{JobId, JobState, JobView, MemoryCap, ScopeId, ScopeKind};

/// A running job, as a daemon's table holds it.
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

fn on_board(board: &Arc<TodoBoard>, content: &str) -> bool {
    board.snapshot().iter().any(|t| t.content == content)
}

/// The whole point of the knob: a list of three where the middle one is wrong still writes the
/// other two, and the middle one is named by the index it held in the list.
#[test]
fn a_partial_write_lands_the_good_entries_and_names_the_bad_one_by_its_index() {
    let board = Arc::new(TodoBoard::new(Vec::new()));
    let tool = TodoWriteTool::new(board.clone());
    let jobs = vec![job("j7")];

    let r = tool.write(
        &json!({"todos": [
            {"content": "run the soak", "status": "pending", "wait_on": {"job": "j7"}},
            {"content": "file the row", "status": "done"},
            {"content": "write the note", "status": "pending"}
        ]}),
        Some(&jobs),
    );
    assert!(ok(&r), "{}", said(&r));
    assert!(
        on_board(&board, "run the soak") && on_board(&board, "write the note"),
        "the two good entries landed: {:?}",
        board.snapshot()
    );
    assert!(
        !on_board(&board, "file the row"),
        "the bad entry wrote nothing: {:?}",
        board.snapshot()
    );
    let out = said(&r);
    assert!(
        out.contains("1 of your `todos` entries were refused"),
        "the answer says how many were refused: {out}"
    );
    assert!(
        out.contains("entry 2 has status `done`"),
        "the answer names it by its index in the list: {out}"
    );
    // The row's own wait rode with its row, which is what makes a partial write worth having: the
    // entry that landed is not merely a row, it is a row that is being waited on.
    assert!(
        board.snapshot().iter().any(|t| t.content == "run the soak"
            && t.needs.iter().any(|n| *n
                == TodoNeed::Job {
                    handle: "j7".into()
                })),
        "the good row carries its wait: {:?}",
        board.snapshot()
    );
}

/// The same list with the knob off is the refusal it always was: no row at all, and the bad entry
/// named by its index.
#[test]
fn the_knob_off_refuses_the_whole_call_and_writes_nothing() {
    let board = Arc::new(TodoBoard::new(Vec::new()));
    let tool = TodoWriteTool::new(board.clone()).with_partial(false);
    let jobs = vec![job("j7")];

    let r = tool.write(
        &json!({"todos": [
            {"content": "run the soak", "status": "pending", "wait_on": {"job": "j7"}},
            {"content": "file the row", "status": "done"}
        ]}),
        Some(&jobs),
    );
    assert!(!ok(&r), "the whole call is refused: {}", said(&r));
    assert!(
        board.snapshot().is_empty(),
        "nothing was written: {:?}",
        board.snapshot()
    );
    let out = said(&r);
    assert!(
        out.contains("entry 2 has status `done`"),
        "the refusal names the entry: {out}"
    );
}

/// A wait that cannot be read takes its own row with it, and the rows around it land: the entry is
/// the unit of the partial write, wait and all.
#[test]
fn a_row_whose_own_wait_is_not_a_wait_is_dropped_and_the_rows_around_it_land() {
    let board = Arc::new(TodoBoard::new(Vec::new()));
    let tool = TodoWriteTool::new(board.clone());
    let jobs = vec![job("j7")];

    let r = tool.write(
        &json!({"todos": [
            {"content": "run the soak", "status": "pending", "wait_on": {"job": "j7"}},
            {"content": "read the answer", "status": "pending", "wait_on": "j7"},
            {"content": "write the note", "status": "pending", "wait_on": {"job": "j7"}}
        ]}),
        Some(&jobs),
    );
    assert!(ok(&r), "{}", said(&r));
    assert!(
        !on_board(&board, "read the answer"),
        "the row whose wait was not a wait went with it: {:?}",
        board.snapshot()
    );
    assert!(
        on_board(&board, "run the soak") && on_board(&board, "write the note"),
        "the rows around it landed: {:?}",
        board.snapshot()
    );
    let out = said(&r);
    assert!(
        out.contains("entry 2") && out.contains("neither an object nor a list"),
        "the answer names the entry and why: {out}"
    );
}
