//! A board row's lane, drawn in the todo pane from facts: the package or merge-queue row the row
//! is tied to says where the work is. See `docs/board-lanes.md`.

use super::*;

use letibot_sessionlog::event::{
    MergeGateOutcome, MergeGateStep, QueueMerge, QueueSnapshot, SeatBoard, TodoBy, TodoEntry,
    TodoNeed, TodoStatus,
};

const NOW: u64 = 10_000_000_000;
const PACKAGE: &str = "s-1789462738453908838";

fn row(content: &str, status: TodoStatus, needs: Vec<TodoNeed>) -> TodoEntry {
    TodoEntry {
        content: content.into(),
        status,
        by: TodoBy::Model,
        when: None,
        needs,
    }
}

fn seat(handle: &str, todos: Vec<TodoEntry>) -> SeatBoard {
    SeatBoard {
        seat: handle.into(),
        todos,
    }
}

fn board(a: &mut App, todos: Vec<TodoEntry>, seats: Vec<SeatBoard>) {
    a.apply(ServerFrame::Todos {
        seats,
        session_id: a.session_id.clone(),
        todos,
    });
}

fn merge(id: &str, state: &str, state_ms: u64) -> QueueMerge {
    QueueMerge {
        id: id.into(),
        review_id: "r-1".into(),
        repository: "/repo".into(),
        target: "main".into(),
        branch: "agent/x".into(),
        state: state.into(),
        state_ms,
        created_ms: state_ms,
        ..Default::default()
    }
}

fn queue_snapshot(merges: Vec<QueueMerge>) -> QueueSnapshot {
    QueueSnapshot {
        merges,
        ..Default::default()
    }
}

/// The session's own row tied to a merge-queue row draws the queue row's fact beside its words:
/// `landed` here, and the stored `in_progress` status still marks the row.
#[test]
fn the_board_pane_draws_the_lane_beside_a_row_tied_to_a_queue_row() {
    let mut a = app();
    a.session_id = "s1".into();
    a.now_ms = NOW;
    a.queues_all = queue_snapshot(vec![merge("m-1", "landed", NOW - 1_000)]);
    board(
        &mut a,
        vec![row(
            "land the port",
            TodoStatus::InProgress,
            vec![TodoNeed::Queue { id: "m-1".into() }],
        )],
        Vec::new(),
    );
    let lines = a.todos_lines(140);
    let drawn = lines
        .iter()
        .find(|l| l.contains("land the port"))
        .unwrap_or_else(|| panic!("the row is not drawn: {lines:#?}"));
    assert!(
        drawn.contains("land the port · landed"),
        "the lane is drawn beside the row's words: {drawn:?}"
    );
    assert!(
        drawn.contains("— model"),
        "and the author is still drawn after it: {drawn:?}"
    );
}

/// A seat's row tied to a package draws the package's fact: the session is running, so `building`.
#[test]
fn a_seat_row_tied_to_a_package_reads_building() {
    let mut a = app();
    a.session_id = "s1".into();
    a.now_ms = NOW;
    let mut package = brief(PACKAGE, "fix-login", true);
    package.slug = "fix-login".into();
    package.moved_ms = NOW - 1_000;
    a.sessions = vec![package];
    board(
        &mut a,
        Vec::new(),
        vec![seat(
            "cc@proj",
            vec![row(
                "collect the package",
                TodoStatus::InProgress,
                vec![TodoNeed::Child { id: PACKAGE.into() }],
            )],
        )],
    );
    let lines = a.todos_lines(140);
    let drawn = lines
        .iter()
        .find(|l| l.contains("collect the package"))
        .unwrap_or_else(|| panic!("the seat's row is not drawn: {lines:#?}"));
    assert!(
        drawn.contains("collect the package · building"),
        "the package's lane is drawn beside the row: {drawn:?}"
    );
}

/// A red gate's lane names the failing test the gate's own excerpt names.
#[test]
fn a_red_gate_names_its_failing_test_in_the_pane() {
    let mut a = app();
    a.session_id = "s1".into();
    a.now_ms = NOW;
    let mut m = merge("m-1", "failed", NOW - 5_000);
    m.gate_steps = vec![MergeGateStep {
        command: "sh scripts/quick-tests.sh".into(),
        outcome: MergeGateOutcome::Failed,
        output: "[gate excerpt: failing target `worker` — first failing test `worker::a_test`]"
            .into(),
        started_ms: NOW - 10_000,
        elapsed_ms: 5_000,
    }];
    a.queues_all = queue_snapshot(vec![m]);
    board(
        &mut a,
        vec![row(
            "land the port",
            TodoStatus::InProgress,
            vec![TodoNeed::Queue { id: "m-1".into() }],
        )],
        Vec::new(),
    );
    let lines = a.todos_lines(160);
    let drawn = lines
        .iter()
        .find(|l| l.contains("land the port"))
        .unwrap_or_else(|| panic!("the row is not drawn: {lines:#?}"));
    assert!(
        drawn.contains("red · failing test") && drawn.contains("worker::a_test"),
        "the failing test is named (the pane's clean_line drops the backticks): {drawn:?}"
    );
}

/// The hand-written status is the override: a completed row draws no lane, whatever its branch did.
#[test]
fn a_completed_row_draws_no_lane() {
    let mut a = app();
    a.session_id = "s1".into();
    a.now_ms = NOW;
    a.todos_fold_done = false;
    a.queues_all = queue_snapshot(vec![merge("m-1", "landed", NOW - 1_000)]);
    board(
        &mut a,
        vec![row(
            "land the port",
            TodoStatus::Completed,
            vec![TodoNeed::Queue { id: "m-1".into() }],
        )],
        Vec::new(),
    );
    let lines = a.todos_lines(140);
    let drawn = lines
        .iter()
        .find(|l| l.contains("land the port"))
        .unwrap_or_else(|| panic!("the done row is not drawn: {lines:#?}"));
    assert!(
        !drawn.contains("landed"),
        "a completed row keeps its own word: {drawn:?}"
    );
}

/// The row's overlay names the lane in its header line.
#[test]
fn the_row_overlay_names_the_lane() {
    let mut a = app();
    a.session_id = "s1".into();
    a.now_ms = NOW;
    a.queues_all = queue_snapshot(vec![merge("m-1", "landed", NOW - 1_000)]);
    board(
        &mut a,
        vec![row(
            "land the port",
            TodoStatus::InProgress,
            vec![TodoNeed::Queue { id: "m-1".into() }],
        )],
        Vec::new(),
    );
    a.todos_open = Some(TodoStop::Theirs("land the port".into()));
    let overlay = a.todos_open_lines(120).join("\n");
    assert!(
        overlay.contains("lane landed"),
        "the overlay says the lane: {overlay}"
    );
}
