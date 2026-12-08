//! R443: a `todo_write` reply is a few lines — the rows THIS call changed, one count line, and a
//! warning only when it carries information. The board itself is `todos`' to list.

use super::*;

/// An 80-row board of the shape a long session's has: 30 done, 35 open, 15 waiting on a job.
fn eighty_row_board() -> Arc<TodoBoard> {
    let mut rows = Vec::new();
    for i in 0..30 {
        rows.push(item(&format!("done row {i}"), TodoStatus::Completed));
    }
    for i in 0..35 {
        rows.push(item(&format!("open row {i}"), TodoStatus::Pending));
    }
    for i in 0..15 {
        rows.push(waiting_on_a_job(
            &format!("waiting row {i}"),
            &format!("j{i}"),
        ));
    }
    assert_eq!(rows.len(), 80);
    Arc::new(TodoBoard::new(rows))
}

/// The reply's size on a typical update, measured on both doors: the native payload, and what the
/// bridge adds beside it (the whole board as a `rows` array). Run with `--ignored --nocapture`.
#[test]
#[ignore]
fn measure_the_reply_bytes_on_an_eighty_row_board() {
    let board = eighty_row_board();
    let tool = TodoWriteTool::new(board.clone());
    let r = tool.write(
        &json!({"update": [{"content": "open row 1", "status": "completed"}]}),
        None,
    );
    let native = r.payload.len();
    println!("R443 native payload: {native} bytes");
    // R443: before the fix the bridge's write answer carried a `rows` array of the WHOLE board —
    // 6983 bytes on this board, ~8454 bytes end to end. The answer is now `{"said": …}` alone:
    // the changed rows in the reply, the board behind `todos`.
    println!("--- the native reply ---\n{}", r.payload);
}

/// An update on an 80-row board answers in under ~600 bytes and names the changed row.
#[test]
fn an_update_on_an_eighty_row_board_answers_in_a_few_hundred_bytes() {
    let board = eighty_row_board();
    let tool = TodoWriteTool::new(board);
    let r = tool.write(
        &json!({"update": [{"content": "open row 1", "status": "completed"}]}),
        None,
    );
    let p = &r.payload;
    assert!(p.len() < 600, "the reply is {} bytes: {p}", p.len());
    // "open row 1" is a prefix of "open row 10"…: match the mark with it.
    assert!(
        p.contains("[x] open row 1 "),
        "the changed row is named: {p}"
    );
    // One count line: open, waiting and done over the WHOLE board, not a list of it. One open row
    // became done: 34 open, 15 waiting, 31 done.
    assert!(p.contains("34 open, 15 waiting, 31 done"), "{p}");
}

/// The left-out warning is for a `todos` call that omitted open rows, and it is said ONCE — never
/// on an `update` or a `wait_on`, and not on every call that omits.
#[test]
fn the_left_out_warning_is_said_once_and_never_on_update_or_wait_on() {
    let board = eighty_row_board();
    let tool = TodoWriteTool::new(board);
    // An `update` naming one row never meant to replace anything: no warning.
    let r = tool.write(
        &json!({"update": [{"content": "open row 1", "status": "completed"}]}),
        None,
    );
    assert!(
        !r.payload.contains("left out"),
        "an update is not a list: {}",
        r.payload
    );
    // A `wait_on` says nothing about rows it did not touch.
    let r = tool.write(
        &json!({"wait_on": [{"content": "open row 2", "external": "a deploy"}]}),
        None,
    );
    assert!(
        !r.payload.contains("left out"),
        "a wait_on is not a list: {}",
        r.payload
    );
    // A `todos` call that omits open rows says so — once. The second such call is quiet.
    let r1 = tool.write(
        &json!({"todos": [{"content": "brand new row", "status": "pending"}]}),
        None,
    );
    assert!(
        r1.payload.contains("left out"),
        "the first call that omits open rows says so: {}",
        r1.payload
    );
    let r2 = tool.write(
        &json!({"todos": [{"content": "brand new row 2", "status": "pending"}]}),
        None,
    );
    assert!(
        !r2.payload.contains("left out"),
        "and it is not said on every call: {}",
        r2.payload
    );
}

/// The wait-semantics paragraph is said once per session, not on every call that attaches a wait.
#[test]
fn the_wait_semantics_prose_is_not_repeated_on_the_second_call() {
    let board = eighty_row_board();
    let tool = TodoWriteTool::new(board);
    let r1 = tool.write(
        &json!({"wait_on": [{"content": "open row 1", "external": "a deploy"}]}),
        None,
    );
    assert!(
        r1.payload.contains("is not asked about"),
        "the first call says what a wait means: {}",
        r1.payload
    );
    let r2 = tool.write(
        &json!({"wait_on": [{"content": "open row 2", "external": "another deploy"}]}),
        None,
    );
    assert!(
        !r2.payload.contains("is not asked about"),
        "the second call does not repeat the paragraph: {}",
        r2.payload
    );
}
