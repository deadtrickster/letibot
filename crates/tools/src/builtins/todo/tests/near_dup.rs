//! The near-duplicate gate on rows being ADDED (R483): a new row whose content nearly matches
//! an OPEN row on the board is refused and names that row, the todo board's counterpart of the
//! notes gate (`builtins::notes`, R422). The operator's case: a respawned child re-added its
//! old open row verbatim plus a suffix, the old row stayed open forever, and both waited on a
//! killed child.

use super::*;

/// The add the gate exists for: the old open row's words with a suffix bolted on. Refused,
/// naming the row that already holds those words, and nothing is written.
#[test]
fn an_old_open_row_plus_a_suffix_is_refused_and_names_the_old_row() {
    let old = "run the whole tools test suite before pushing the branch";
    let (rt, board) = runtime_with(vec![item(old, TodoStatus::Pending)]);
    let before = board.snapshot();
    let mut sink = RecordingToolSink::new();
    let r = rt.invoke(
        "t1",
        &call(&json!(
            {"todos": [{"content": format!("{old}, then file the row in TODO.md"), "status": "pending"}]}
        ).to_string()),
        &mut sink,
    );
    assert!(
        matches!(r.outcome, ToolOutcome::Failed { .. }),
        "the old row plus a suffix is refused: {:?}",
        r.outcome
    );
    let told = format!("{:?}\n{}", r.outcome, r.payload);
    assert!(
        told.contains(old),
        "**the row that already holds those words is named**: {told}"
    );
    assert!(
        told.contains("update") && told.contains("wait_on"),
        "the refusal says to restate the row with `update` / `wait_on` instead: {told}"
    );
    assert_eq!(
        board.snapshot(),
        before,
        "**and nothing was written**: a second row would wait on the same work"
    );
}

/// A near-identical rewording - the same task in the same words with one swapped - is above the
/// floor the cosine sets, so it is refused too, and names the row.
#[test]
fn a_near_identical_rewording_above_the_floor_is_refused() {
    let old = "refuse a new row whose content nearly matches an open row on this board";
    let (rt, board) = runtime_with(vec![item(old, TodoStatus::Pending)]);
    let before = board.snapshot();
    let mut sink = RecordingToolSink::new();
    let r = rt.invoke(
        "t1",
        &call(&json!(
            {"todos": [{"content": "refuse a new row whose content nearly matches an open row on the board", "status": "pending"}]}
        ).to_string()),
        &mut sink,
    );
    assert!(
        matches!(r.outcome, ToolOutcome::Failed { .. }),
        "the rewording scores at or above the floor and is refused: {:?}",
        r.outcome
    );
    let told = format!("{:?}\n{}", r.outcome, r.payload);
    assert!(told.contains(old), "the row it copies is named: {told}");
    assert_eq!(board.snapshot(), before, "and nothing was written");
}

/// A genuinely different row - different task, few words in common - is accepted: the floor is
/// set so that distinct tasks in the same domain are not refused.
#[test]
fn a_genuinely_different_row_is_accepted() {
    let old = "fix the flaky test in the todo board";
    let (rt, board) = runtime_with(vec![item(old, TodoStatus::Pending)]);
    let mut sink = RecordingToolSink::new();
    let r = rt.invoke(
        "t1",
        &call(&json!(
            {"todos": [{"content": "measure the router's first byte deadline under load", "status": "pending"}]}
        ).to_string()),
        &mut sink,
    );
    assert!(
        matches!(r.outcome, ToolOutcome::Ok),
        "a different task is written: {:?}",
        r.outcome
    );
    assert_eq!(
        board.snapshot().len(),
        2,
        "the new row is on the board beside the old one"
    );
}

/// A row that matches only a COMPLETED row is accepted: completed rows wait on nothing, so a
/// second row saying the same thing is not a duplicate of open work.
#[test]
fn a_row_matching_only_a_completed_row_is_accepted() {
    let old = "run the whole tools test suite before pushing the branch";
    let (rt, board) = runtime_with(vec![item(old, TodoStatus::Completed)]);
    let mut sink = RecordingToolSink::new();
    let r = rt.invoke(
        "t1",
        &call(&json!(
            {"todos": [{"content": format!("{old}, then file the row in TODO.md"), "status": "pending"}]}
        ).to_string()),
        &mut sink,
    );
    assert!(
        matches!(r.outcome, ToolOutcome::Ok),
        "a completed row never blocks a new one: {:?}",
        r.outcome
    );
    assert_eq!(
        board.snapshot().len(),
        2,
        "the new row is on the board beside the completed one"
    );
}
