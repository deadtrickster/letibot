//! `todo_read`: the board drawn whole. It is the answer to "what is on my board", which until it
//! existed had to be sent as a WRITE - and an empty one was refused as an attempt to clear it.

use super::*;

/// One row of every state, two rows waiting, and the operator's three among them: the board the
/// read has to be able to draw whole.
fn every_state() -> Vec<TodoItem> {
    vec![
        item("read the harness", TodoStatus::Pending),
        item("seat the tool", TodoStatus::InProgress),
        item("render the pane", TodoStatus::Completed),
        TodoItem {
            by: TodoBy::Operator,
            ..item("the operator's own line", TodoStatus::Pending)
        },
        TodoItem {
            by: TodoBy::Operator,
            ..item("set aside for now", TodoStatus::Postponed)
        },
        TodoItem {
            by: TodoBy::Operator,
            ..item("struck off", TodoStatus::Cancelled)
        },
        waiting_on_a_job("wait for the build", "j41"),
        waiting_on_a_child("wait for the child", "s-1-sub-2"),
    ]
}

/// Every row with its mark, its own words and its author, the two waits named by the handle or id
/// the model has to hand back, and one count line over the board.
#[test]
fn a_read_draws_every_row_with_its_state_its_waits_and_its_author() {
    let (rt, _board) = runtime_with(every_state());
    let mut sink = RecordingToolSink::new();
    let r = rt.invoke("t1", &read_call(), &mut sink);
    assert_eq!(
        r.outcome,
        ToolOutcome::Ok,
        "a read is not refused: {}",
        r.payload
    );
    let p = &r.payload;
    assert!(p.contains("(8 rows)"), "the whole board is drawn: {p}");
    for row in [
        "[ ] read the harness",
        "[~] seat the tool",
        "[x] render the pane",
        "[p] set aside for now",
        "[c] struck off",
    ] {
        assert!(p.contains(row), "`{row}` is not drawn: {p}");
    }
    // The operator's rows say so, or a model reads them as its own and tries to move them with
    // `update` instead of `operator`.
    assert!(
        p.contains("the operator's own line  — the operator's"),
        "an operator row is not marked as theirs: {p}"
    );
    // A wait the model cannot see is an edge it cannot maintain: the job by its handle, the child by
    // the id `task_result` takes.
    assert!(p.contains("waiting on the job `j41`"), "{p}");
    assert!(p.contains("waiting on the child `s-1-sub-2`"), "{p}");
    // And what the operator's two marks mean, said because a row carries one.
    assert!(
        p.contains("`[p]` is a row the OPERATOR has set aside"),
        "{p}"
    );
    assert!(
        p.contains("`[c]` is a row the OPERATOR has STRUCK OFF"),
        "{p}"
    );
    // The one count line: three open (one of them started), two waiting, one done, two aside.
    assert!(
        p.contains("3 open, 2 waiting, 1 done, 1 in progress (2 set aside or struck off)"),
        "{p}"
    );
}

/// An empty board answers as one: the read is not a refusal, and "nothing on the board" is a fact
/// a model may act on rather than a silence.
#[test]
fn a_read_of_an_empty_board_says_so() {
    let (rt, _board) = runtime_with(Vec::new());
    let mut sink = RecordingToolSink::new();
    let r = rt.invoke("t1", &read_call(), &mut sink);
    assert_eq!(r.outcome, ToolOutcome::Ok, "{}", r.payload);
    assert!(
        r.payload.contains("the todo list is empty"),
        "{}",
        r.payload
    );
    assert!(
        r.payload.contains("0 open, 0 waiting, 0 done"),
        "{}",
        r.payload
    );
}

/// Nothing is written and nothing is announced: the board's `version` is the one thing the harness
/// flushes and wakes on, so a read that moved it would be a write.
#[test]
fn a_read_moves_no_version_and_changes_no_row() {
    let (rt, board) = runtime_with(every_state());
    let before = board.snapshot();
    let version = board.version();
    let mut sink = RecordingToolSink::new();
    let first = rt.invoke("t1", &read_call(), &mut sink);
    let second = rt.invoke("t2", &read_call(), &mut sink);
    assert_eq!(first.outcome, ToolOutcome::Ok, "{}", first.payload);
    assert_eq!(
        board.version(),
        version,
        "a read bumped the board's version, which is what the harness flushes and announces"
    );
    assert_eq!(board.snapshot(), before, "a read changed a row");
    assert_eq!(
        first.payload, second.payload,
        "two reads of an untouched board differ"
    );
}

/// The refusal a model met when it sent an empty `todo_write` to LOOK at the board: it names the
/// read, and it no longer reads as though the call had tried to clear the board.
#[test]
fn the_empty_write_refusal_names_todo_read() {
    let (rt, _board) = runtime_with(every_state());
    let mut sink = RecordingToolSink::new();
    let r = rt.invoke("t1", &call("{}"), &mut sink);
    assert!(
        matches!(r.outcome, ToolOutcome::Failed { .. }),
        "an empty write is not a write: {:?}",
        r.outcome
    );
    let told = format!("{:?}\n{}", r.outcome, r.payload);
    assert!(told.contains("`todo_read`"), "{told}");
    assert!(
        told.contains("to retire a row, mark it"),
        "the refusal says what to do instead of clearing: {told}"
    );
    assert!(
        !told.contains("no way to clear the board"),
        "a model looking for a read is not told about a door it did not use: {told}"
    );
}
