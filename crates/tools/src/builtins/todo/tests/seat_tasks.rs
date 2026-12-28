//! A background task of a Claude Code SEAT's own tool (`b…`, `k…`) as a `job` wait: the seat's
//! word is the whole record, because nothing here runs the task or sees it end. Open from the call
//! that attaches the wait, closed by `task_done`; a daemon's board refuses the id by name.

use super::*;

use crate::builtins::jobs::{Found, SeatTasks, seat_task_shaped};
use crate::exec::{JobId, JobState, JobView, MemoryCap, ScopeId, ScopeKind};

/// A row, as the operator's case has it.
const CRITERION: &str = "CRITERION, NOT A TASK — stays open until the soak is green";
const OTHER: &str = "tell the operator what the soak said";

/// A job, as a daemon's table holds it - the fields `wait_on` reads and the rest filled with
/// something obvious.
fn job(id: &str, slug: Option<&str>, state: JobState) -> JobView {
    let scope = || ScopeId {
        kind: ScopeKind::Session,
        name: "s".into(),
        path: std::path::PathBuf::from("/sys/fs/cgroup/x"),
    };
    JobView {
        id: JobId(id.into()),
        command: "scripts/correctness_gate.sh".into(),
        slug: slug.map(|s| s.to_string()),
        scope: scope(),
        owner: scope(),
        cwd: "/".into(),
        pid: 1,
        background: Some(letibot_transcript::Backgrounding::Asked),
        state,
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

/// A board's job table that is a SEAT's: no process host behind it, only the tasks the seat names -
/// the bridge's `PackageJobs` with its packages left out.
struct SeatTable(Arc<Mutex<SeatTasks>>);

impl JobTable for SeatTable {
    fn look(&self, asked: &str) -> Result<Found, JobLookup> {
        self.0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .found(asked)
            .ok_or(JobLookup::Unknown)
    }

    fn knows(&self, name: &str) -> bool {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).knows(name)
    }

    fn unknown(&self, asked: &str) -> Invocation {
        Invocation::failed(
            format!("no job called `{asked}`"),
            "a seat's table holds its packages' open jobs (`j…`) and its own background tasks \
             (`b…`, `k…`)"
                .to_string(),
        )
    }

    fn several(&self, asked: &str) -> Invocation {
        self.unknown(asked)
    }

    fn seat_tasks(&self) -> Option<&Mutex<SeatTasks>> {
        Some(self.0.as_ref())
    }
}

fn seat() -> SeatTable {
    SeatTable(Arc::new(Mutex::new(SeatTasks::default())))
}

fn ok(inv: &Invocation) -> bool {
    inv.outcome == ToolOutcome::Ok
}

fn said(inv: &Invocation) -> String {
    format!("{:?} {}", inv.outcome, inv.payload)
}

fn waits_on(board: &Arc<TodoBoard>, content: &str, handle: &str) -> bool {
    board.snapshot().iter().any(|row| {
        row.content == content
            && row
                .needs
                .iter()
                .any(|n| matches!(n, TodoNeed::Job { handle: h } if h == handle))
    })
}

/// What the check says of a board whose open tasks are `open`: the rows it may speak about.
fn the_check(rows: &[TodoItem], open: &[&str]) -> Option<String> {
    let mut jobs = RunningJobs::none();
    for handle in open {
        jobs = jobs.running(*handle);
    }
    let askable = the_plan_as_checked(rows, &ChildSessions::none(), &jobs);
    unfinished_plan(&askable, rows, &ChildSessions::none(), &jobs)
}

/// The shape is the one fact a table has about a task id before the seat names it: `b…` or `k…`
/// and then lowercase letters, digits, `-` or `_`, with a digit among them. Nothing a daemon mints
/// has it, and neither has a word - `build` is a job's name, not an id.
#[test]
fn a_seat_task_id_is_told_by_its_shape() {
    for id in ["b7c1d2e3a", "b1", "k9f3", "b1a2b3c4-d5e6", "k_a-b2"] {
        assert!(seat_task_shaped(id), "{id}");
    }
    for id in [
        "b",
        "k",
        "j123",
        "s-1",
        "B12",
        "build",
        "backend",
        "kitchen sink",
        "b1 ",
        "b7c1d2e3a/x",
        "release-build",
        "bface",
        "",
    ] {
        assert!(!seat_task_shaped(id), "{id}");
    }
}

/// The whole of it, on one board: the id is taken by its shape against a seat's table, the row is
/// quiet while the task is open, and the call that reports it done takes the wait off every row
/// that carried it - after which the id is one nothing may wait on again.
#[test]
fn a_wait_on_a_seat_task_keeps_the_row_quiet_until_the_seat_reports_it_done() {
    let table = seat();
    let board = Arc::new(TodoBoard::new(vec![
        item(CRITERION, TodoStatus::InProgress),
        item(OTHER, TodoStatus::Pending),
    ]));
    let tool = TodoWriteTool::new(board.clone());

    let r = tool.wait_on(
        &json!([{"content": CRITERION, "job": "b7c1d2e3a"}]),
        Some(&table),
    );
    assert!(ok(&r), "{}", said(&r));
    assert!(
        r.payload.contains("`task_done`"),
        "the reply names the door that ends the wait: {}",
        r.payload
    );
    assert_eq!(
        board.snapshot()[0].needs,
        vec![TodoNeed::Job {
            handle: "b7c1d2e3a".into()
        }],
        "the task id is on the row as a job's handle is"
    );

    // Quiet while open: the row is not the check's to speak about, and the free row still is.
    let rows = board.snapshot();
    let check = the_check(&rows, &["b7c1d2e3a"]).expect("the free row is asked about");
    assert!(check.contains(OTHER), "{check}");
    assert!(!check.contains(CRITERION), "{check}");
    // Read against a table that does not list the task, the same edge reads as met - which is
    // what a bridge that lost the record would say, and why the record is the seat's to keep.
    let rows_after_a_restart = board.snapshot();
    assert!(
        the_check(&rows_after_a_restart, &[]).is_some_and(|check| check.contains(CRITERION)),
        "an edge on a task nothing holds open is a job that ended"
    );

    // A second row may wait on the same task: the table holds it now, and it is quiet too.
    let r = tool.wait_on(
        &json!([{"content": OTHER, "job": "b7c1d2e3a"}]),
        Some(&table),
    );
    assert!(ok(&r), "{}", said(&r));
    assert!(table.knows("b7c1d2e3a"));
    let rows = board.snapshot();
    assert_eq!(
        the_check(&rows, &["b7c1d2e3a"]),
        None,
        "both rows quiet on the one task: nothing to say"
    );

    // The task ends, the seat says so, and the wait comes off both rows in the one write.
    let before = board.version();
    let r = tool.write(&json!({"task_done": ["b7c1d2e3a"]}), Some(&table));
    assert!(ok(&r), "{}", said(&r));
    assert!(
        r.payload
            .contains(&format!("no longer a wait of `{CRITERION}`, `{OTHER}`")),
        "the reply names the task and the rows it freed: {}",
        r.payload
    );
    assert!(board.version() > before, "the edges came off: a board move");
    let rows = board.snapshot();
    assert!(
        rows.iter().all(|row| row.needs.is_empty()),
        "no row waits on it any more: {rows:?}"
    );
    let check = the_check(&rows, &[]).expect("two rows that wait on nothing are the check's");
    assert!(
        check.contains(CRITERION) && check.contains(OTHER),
        "{check}"
    );

    // An ended task is nothing to wait on: no edge, and said in the seat's own words.
    let r = tool.wait_on(
        &json!([{"content": CRITERION, "job": "b7c1d2e3a"}]),
        Some(&table),
    );
    assert!(ok(&r));
    assert!(
        said(&r).contains("already ended (you reported it done)"),
        "{}",
        said(&r)
    );
}

/// A `needs` entry in a restated plan takes the task id by the same rule as `wait_on`: kept on a
/// seat's board, and the task is opened by the first row that names it.
#[test]
fn a_needs_entry_names_a_seat_task_by_the_same_rule() {
    let table = seat();
    let board = Arc::new(TodoBoard::new(Vec::new()));
    let tool = TodoWriteTool::new(board.clone());
    let plan = json!({"todos": [{"content": CRITERION, "status": "in_progress", "needs": [
        {"kind": "job", "handle": "k3f9a1c2"}]}]});
    let r = tool.write(&plan, Some(&table));
    assert!(ok(&r), "{}", said(&r));
    assert_eq!(
        board.snapshot()[0].needs,
        vec![TodoNeed::Job {
            handle: "k3f9a1c2".into()
        }]
    );
    assert!(table.knows("k3f9a1c2"), "named once, held from then");
    // Restated whole, the edge the row already carries is kept.
    let r = tool.write(&plan, Some(&table));
    assert!(ok(&r), "{}", said(&r));
    assert!(
        waits_on(&board, CRITERION, "k3f9a1c2"),
        "and still on the row"
    );
}

/// A daemon's board is not a seat's: a task id is no job of the session's, and both doors refuse
/// it by name, saying what `job` takes and whose a task id is.
#[test]
fn a_seat_task_id_is_refused_by_a_daemons_table_and_the_refusal_names_the_shapes() {
    let gate = vec![job("j123", Some("gate"), JobState::Running)];
    let board = Arc::new(TodoBoard::new(vec![item(
        CRITERION,
        TodoStatus::InProgress,
    )]));
    let tool = TodoWriteTool::new(board.clone());

    let r = tool.wait_on(
        &json!([{"content": CRITERION, "job": "b7c1d2e3a"}]),
        Some(&gate),
    );
    assert!(!ok(&r));
    let text = said(&r);
    assert!(text.contains("no job called `b7c1d2e3a`"), "{text}");
    assert!(
        text.contains("`j…`") && text.contains("seat"),
        "the refusal names the shapes `job` takes and whose a task id is: {text}"
    );

    let r = tool.write(
        &json!({"todos": [{"content": CRITERION, "status": "in_progress", "needs": [
            {"kind": "job", "handle": "b7c1d2e3a"}]}]}),
        Some(&gate),
    );
    assert!(!ok(&r));
    let text = said(&r);
    assert!(text.contains("needs a job `b7c1d2e3a`"), "{text}");
    assert!(
        text.contains("`j…`") && text.contains("seat"),
        "the `needs` door says the same: {text}"
    );
    assert!(board.snapshot()[0].needs.is_empty(), "nothing was written");

    // A name the table does hold is found there first, whatever it starts with.
    let bench = vec![job("j7", Some("bench"), JobState::Running)];
    let r = tool.wait_on(
        &json!([{"content": CRITERION, "job": "bench"}]),
        Some(&bench),
    );
    assert!(ok(&r), "{}", said(&r));
    assert_eq!(
        board.snapshot()[0].needs,
        vec![TodoNeed::Job {
            handle: "j7".into()
        }]
    );
}

/// `task_done` is a seat's argument, and a list of task ids: every other shape is refused by name,
/// a daemon's board refuses the argument itself, and it rides one write with `update` but never
/// with `target`.
#[test]
fn task_done_takes_a_list_of_task_ids_and_only_on_a_seat() {
    let table = seat();
    let board = Arc::new(TodoBoard::new(vec![
        item(CRITERION, TodoStatus::InProgress),
        item(OTHER, TodoStatus::Pending),
    ]));
    let tool = TodoWriteTool::new(board.clone());
    tool.wait_on(
        &json!([{"content": CRITERION, "job": "b7c1d2e3a"}]),
        Some(&table),
    );

    for (args, why) in [
        (
            r#"{"task_done": "b7c1d2e3a"}"#,
            "`task_done` is a list of the background task ids that ended",
        ),
        (r#"{"task_done": []}"#, "names no task"),
        (
            r#"{"task_done": ["build"]}"#,
            "`build` is not a task id: `b…` or `k…`, then letters, digits, `-` or `_`",
        ),
        (r#"{"task_done": [42]}"#, "entry 1 is not a string"),
    ] {
        let args: Value = serde_json::from_str(args).expect("the call parses");
        let r = tool.write(&args, Some(&table));
        assert!(!ok(&r), "{args}");
        assert!(said(&r).contains(why), "{args}: {}", said(&r));
    }
    assert!(
        waits_on(&board, CRITERION, "b7c1d2e3a"),
        "no refusal moved the wait"
    );

    // A daemon's table - a process host's - has no seat tasks to report, and says so.
    let gate = vec![job("j123", Some("gate"), JobState::Running)];
    let daemon = TodoWriteTool::new(Arc::new(TodoBoard::new(vec![item(
        CRITERION,
        TodoStatus::InProgress,
    )])));
    let r = daemon.write(&json!({"task_done": ["b7c1d2e3a"]}), Some(&gate));
    assert!(!ok(&r));
    let text = said(&r);
    assert!(
        text.contains("`task_done`") && text.contains("seat"),
        "a daemon's board refuses the argument by name: {text}"
    );
    let r = daemon.write(&json!({"task_done": ["b7c1d2e3a"]}), None);
    assert!(!ok(&r), "and so does a runtime with no table at all");

    // It rides with `update` - one write - and never with `target`.
    let r = tool.write(
        &json!({"update": [{"content": OTHER, "status": "in_progress"}],
                "task_done": ["b7c1d2e3a"]}),
        Some(&table),
    );
    assert!(ok(&r), "{}", said(&r));
    assert!(!waits_on(&board, CRITERION, "b7c1d2e3a"));
    assert_eq!(board.snapshot()[1].status, TodoStatus::InProgress);
    let r = tool.write(
        &json!({"task_done": ["b9e8d7c6f"], "target": "s-1"}),
        Some(&table),
    );
    assert!(!ok(&r));
    assert!(said(&r).contains("do not mix"), "{}", said(&r));

    // A task no row waits on is recorded as ended all the same - the seat said so - and said.
    let r = tool.write(&json!({"task_done": ["k1x2y3z4"]}), Some(&table));
    assert!(ok(&r), "{}", said(&r));
    assert!(
        r.payload
            .contains("`k1x2y3z4` is recorded as ended; no row of this board waits on it"),
        "{}",
        r.payload
    );
    let r = tool.wait_on(
        &json!([{"content": CRITERION, "job": "k1x2y3z4"}]),
        Some(&table),
    );
    assert!(
        said(&r).contains("had already ended"),
        "so a later wait on it is said as over and not written: {}",
        said(&r)
    );
}

/// The top-level door: an unknown field is refused by name and the argument list names
/// `task_done`, so a model that misplaces it is told where it goes.
#[test]
fn the_argument_list_names_task_done() {
    let (rt, _board) = runtime();
    let mut sink = RecordingToolSink::new();
    let r = rt.invoke("t", &call(r#"{"steps": []}"#), &mut sink);
    assert!(
        r.payload.contains("`task_done`"),
        "the list of arguments names it: {}",
        r.payload
    );
}
