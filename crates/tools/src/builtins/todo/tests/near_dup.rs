//! The near-duplicate gate on rows being ADDED (R483): a new row whose content nearly matches
//! an OPEN row on the board is refused and names that row, the todo board's counterpart of the
//! notes gate (`builtins::notes`, R422). The operator's case: a respawned child re-added its
//! old open row verbatim plus a suffix, the old row stayed open forever, and both waited on a
//! killed child. A whole list that rewords a row it leaves out is an edit, renamed in place.

use super::*;

/// A whole list that rewords one of the model's open rows and leaves the old words out is an
/// edit: the row is renamed in place, so the board keeps one row and not a copy beside it.
#[test]
fn a_whole_list_that_rewords_an_open_row_it_leaves_out_renames_it() {
    let old = "run the whole tools test suite before pushing the branch";
    let reworded = format!("{old}, then file the row in TODO.md");
    let (rt, board) = runtime_with(vec![item(old, TodoStatus::Pending)]);
    let mut sink = RecordingToolSink::new();
    let r = rt.invoke(
        "t1",
        &call(&json!({"todos": [{"content": reworded, "status": "in_progress"}]}).to_string()),
        &mut sink,
    );
    assert!(
        matches!(r.outcome, ToolOutcome::Ok),
        "the edit is written: {:?}",
        r.outcome
    );
    let rows = board.snapshot();
    assert_eq!(
        rows.len(),
        1,
        "**one row, renamed, not a copy beside the old one**: {rows:?}"
    );
    assert_eq!(rows[0].content, reworded);
    assert_eq!(
        rows[0].status,
        TodoStatus::InProgress,
        "the list's status lands on it"
    );
}

/// A near-identical rewording is the same edit: renamed, and the waits the row had stay on it
/// when the new entry names none.
#[test]
fn a_rewording_keeps_the_waits_the_row_had() {
    let old = "refuse a new row whose content nearly matches an open row on this board";
    let reworded = "refuse a new row whose content nearly matches an open row on the board";
    let (rt, board) = runtime_with(vec![
        item("write the golden", TodoStatus::Pending),
        needs(old, TodoStatus::Pending, &["write the golden"]),
    ]);
    let mut sink = RecordingToolSink::new();
    let r = rt.invoke(
        "t1",
        &call(
            &json!({"todos": [
                {"content": "write the golden", "status": "pending"},
                {"content": reworded, "status": "pending"}
            ]})
            .to_string(),
        ),
        &mut sink,
    );
    assert!(
        matches!(r.outcome, ToolOutcome::Ok),
        "the edit is written: {:?}",
        r.outcome
    );
    let rows = board.snapshot();
    assert_eq!(rows.len(), 2, "no third row: {rows:?}");
    let row = rows
        .iter()
        .find(|t| t.content == reworded)
        .expect("the renamed row");
    assert!(
        !row.needs.is_empty(),
        "**the wait it had stays on it**: {row:?}"
    );
    assert!(
        rows.iter().all(|t| t.content != old),
        "the old words are gone"
    );
}

/// The gate still refuses a copy of a row the SAME list names: two rows would wait on one task.
#[test]
fn a_copy_of_a_row_the_list_still_names_is_refused() {
    let old = "run the whole tools test suite before pushing the branch";
    let (rt, board) = runtime_with(vec![item(old, TodoStatus::Pending)]);
    let before = board.snapshot();
    let mut sink = RecordingToolSink::new();
    let r = rt.invoke(
        "t1",
        &call(
            &json!({"todos": [
                {"content": old, "status": "pending"},
                {"content": format!("{old}, then file the row in TODO.md"), "status": "pending"}
            ]})
            .to_string(),
        ),
        &mut sink,
    );
    assert!(
        matches!(r.outcome, ToolOutcome::Failed { .. }),
        "refused: {:?}",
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
    assert_eq!(board.snapshot(), before, "and nothing was written");
}

/// A copy of the OPERATOR's row is never a rename: the model does not reword the operator's words.
#[test]
fn a_copy_of_an_operator_row_is_refused() {
    let old = "refuse a new row whose content nearly matches an open row on this board";
    let mut theirs = item(old, TodoStatus::Pending);
    theirs.by = TodoBy::Operator;
    let (rt, board) = runtime_with(vec![theirs]);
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
        "refused: {:?}",
        r.outcome
    );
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
