//! A row that waits on ANOTHER SESSION's answer: the `ask` edge made through the room, the `owed`
//! edge the pass puts on the peer's board, and the four ways one ends.

use super::*;

const ROW: &str = "wire the port";
const QUESTION: &str = "which port?";

/// The edge a row carries once the room has taken the question: the id is the room's, and the room
/// is the one it resolved rather than the one the call left out.
fn asked(ask: u64) -> TodoNeed {
    TodoNeed::Ask {
        ask,
        of: "lab2x1/s-seren".into(),
        room: "host".into(),
        question: QUESTION.into(),
    }
}

fn waiting(content: &str) -> TodoItem {
    TodoItem {
        needs: vec![asked(4211)],
        ..item(content, TodoStatus::Pending)
    }
}

fn invoke(tool: &TodoWriteTool, args: &Value) -> Invocation {
    tool.write(args, None)
}

/// A `wait_on` call - the one field that leaves this session, over a job table that is empty.
fn waits(tool: &TodoWriteTool, v: Value) -> Invocation {
    tool.wait_on(&v, None)
}

/// A restated plan, as the model sends it: the whole list, and nothing else.
fn restated(tool: &TodoWriteTool, content: &str) -> Invocation {
    invoke(
        tool,
        &json!({"todos": [{"content": content, "status": "pending"}]}),
    )
}

/// The one door that asks: `wait_on` with `ask`. The room's id is what the edge carries, the room
/// it resolved is what the row records, and the reply shows the question back with the peer named.
#[test]
fn an_ask_made_through_the_room_becomes_an_edge_on_the_row() {
    let board = Arc::new(TodoBoard::new(vec![item(ROW, TodoStatus::Pending)]));
    let (tool, room) = ask_tool(board.clone());
    let r = waits(
        &tool,
        json!([{"content": ROW, "ask": {"session": "lab2x1/s-seren", "room": "host", "question": QUESTION}}]),
    );
    assert_eq!(r.outcome, ToolOutcome::Ok, "{}", r.payload);
    assert_eq!(board.snapshot()[0].needs, vec![asked(4211)]);
    assert_eq!(
        room.asked.lock().unwrap().as_slice(),
        [(
            "lab2x1/s-seren".to_string(),
            Some("host".to_string()),
            QUESTION.to_string()
        )],
        "the tool asked the room once, for the row's own words"
    );
    assert!(
        r.payload
            .contains("the session `lab2x1/s-seren` - asked \"which port?\" (ask #4211 in host)"),
        "{}",
        r.payload
    );
    assert!(
        r.payload.contains("Restating the row keeps the ask"),
        "the model is told what a restatement does to it: {}",
        r.payload
    );
}

/// A call with no `room` leaves the choice to the room, as `say` does: the edge records the room
/// the link resolved, not the field the call omitted.
#[test]
fn an_ask_with_no_room_takes_the_one_the_room_resolves() {
    let board = Arc::new(TodoBoard::new(vec![item(ROW, TodoStatus::Pending)]));
    let (tool, room) = ask_tool(board.clone());
    let r = waits(
        &tool,
        json!([{"content": ROW, "ask": {"session": "lab2x1/s-seren", "question": QUESTION}}]),
    );
    assert_eq!(r.outcome, ToolOutcome::Ok, "{}", r.payload);
    assert_eq!(
        room.asked.lock().unwrap().as_slice(),
        [("lab2x1/s-seren".to_string(), None, QUESTION.to_string())],
        "the call passed no room through, so the link chooses"
    );
    assert_eq!(
        board.snapshot()[0].needs,
        vec![TodoNeed::Ask {
            ask: 4211,
            of: "lab2x1/s-seren".into(),
            room: "proj".into(),
            question: QUESTION.into(),
        }]
    );
}

/// What the room says about a target that is not connected now reaches the model in this call: it
/// starts a grace on the room's clock, and a model that did not know would think the ask was lost.
#[test]
fn the_rooms_own_note_about_the_target_is_said_in_the_same_call() {
    let board = Arc::new(TodoBoard::new(vec![item(ROW, TodoStatus::Pending)]));
    let (tool, _room) = ask_tool(board.clone());
    let r = waits(
        &tool,
        json!([{"content": ROW, "ask": {"session": "lab2x1/s-arango", "question": "which port?"}}]),
    );
    assert_eq!(r.outcome, ToolOutcome::Ok, "{}", r.payload);
    assert!(
        r.payload
            .contains("`arango` is not connected now — the question waits for it"),
        "{}",
        r.payload
    );
}

/// Every refusal the room makes is the model's, in the same call, and nothing is written: the edge
/// is only ever put on after the question was taken.
#[test]
fn a_refused_ask_writes_nothing_and_says_why() {
    let board = Arc::new(TodoBoard::new(vec![item(ROW, TodoStatus::Pending)]));
    let (tool, _room) = ask_tool(board.clone());
    for (entry, why) in [
        (
            json!([{"content": ROW, "ask": {"session": "this session", "question": QUESTION}}]),
            "you cannot wait on your own answer",
        ),
        (
            json!([{"content": ROW, "ask": {"session": "nobody", "question": QUESTION}}]),
            "`nobody` is not a top-level session on this host",
        ),
    ] {
        let r = waits(&tool, entry.clone());
        assert_ne!(r.outcome, ToolOutcome::Ok, "{entry} was accepted");
        // The room's own sentence is the failed row's reason; the shape is the payload.
        let said = format!("{:?} {}", r.outcome, r.payload);
        assert!(said.contains(why), "{entry}: {said}");
        assert!(said.contains("`ask`"), "the shape is shown too: {said}");
        // And the half that did NOT happen is said, since a `wait_on` alone moves no row at all:
        // the sentence must not let the model believe a row of its own was waiting.
        assert!(
            said.contains("Nothing was written and the ask was not made"),
            "{entry}: {said}"
        );
        assert!(
            board.snapshot()[0].needs.is_empty(),
            "{entry} wrote an edge"
        );
    }
    // And a call that names no session, or asks nothing, is refused before the room is reached.
    for entry in [
        json!([{"content": ROW, "ask": {"question": QUESTION}}]),
        json!([{"content": ROW, "ask": {"session": "serenedb", "question": "  "}}]),
        json!([{"content": ROW, "ask": {"session": "serenedb", "question": QUESTION, "why": "x"}}]),
    ] {
        let r = waits(&tool, entry.clone());
        assert_ne!(r.outcome, ToolOutcome::Ok, "{entry} was accepted");
        assert!(
            board.snapshot()[0].needs.is_empty(),
            "{entry} wrote an edge"
        );
    }
}

/// THE ROW IS WRITTEN FIRST, AND THE ROOM IS ASKED SECOND - the order this tool chose, measured
/// rather than claimed: the fake room snapshots the board as it answers, so what it sees is what a
/// reader of the board had at that instant. It is the call the operator reported - a row marked in
/// progress and the wait it is in progress for, in one `todo_write` - with one half of the wait in
/// a room.
///
/// The cost is stated too: such a call bumps the version TWICE, once for the rows and once for the
/// ask's edge, and both bumps are inside the one call, so the version-gated whole-board flush
/// still writes and announces one board.
#[test]
fn the_row_is_written_before_the_room_is_asked() {
    let board = Arc::new(TodoBoard::new(Vec::new()));
    let (tool, room) = ask_tool(board.clone());
    let before = board.version();
    let r = invoke(
        &tool,
        &json!({
            "todos": [{"content": ROW, "status": "in_progress"}],
            "wait_on": [{"content": ROW, "ask": {"session": "lab2x1/s-seren", "room": "host", "question": QUESTION}}]
        }),
    );
    assert_eq!(r.outcome, ToolOutcome::Ok, "{}", r.payload);
    let seen = room.seen.lock().unwrap();
    assert_eq!(seen.len(), 1, "one ask, one reading: {seen:?}");
    let then = &seen[0];
    assert_eq!(
        then.len(),
        1,
        "the row existed when the room was asked: {then:?}"
    );
    assert_eq!(
        then[0].status,
        TodoStatus::InProgress,
        "the row's status was on the board BEFORE the question was posted: {then:?}"
    );
    assert!(
        then[0].needs.is_empty(),
        "and the ask's edge is not on it yet - the id is the room's: {then:?}"
    );
    // Afterwards the edge is on, and the two writes are one call's.
    assert_eq!(board.snapshot()[0].needs, vec![asked(4211)]);
    assert_eq!(
        board.version(),
        before + 2,
        "two writes inside one call: the rows, then the ask's edge - and one flush, so one board"
    );
}

/// The failure a call pays for that order: a room that refuses leaves the row WRITTEN and the ask
/// not made, and the sentence says which half is which. The alternative - ask first - left a
/// question standing in the room for a row the board then refused, which is a peer nagged about
/// something no row of this session will ever settle.
#[test]
fn a_refused_ask_leaves_the_row_written_and_the_ask_not_and_says_so() {
    let board = Arc::new(TodoBoard::new(vec![item(ROW, TodoStatus::Pending)]));
    let (tool, _room) = ask_tool(board.clone());
    let before = board.version();
    let r = invoke(
        &tool,
        &json!({
            "todos": [{"content": ROW, "status": "in_progress"}],
            "wait_on": [{"content": ROW, "ask": {"session": "this session", "question": QUESTION}}]
        }),
    );
    assert_ne!(r.outcome, ToolOutcome::Ok, "a refused ask was accepted");
    let said = format!("{:?} {}", r.outcome, r.payload);
    // The row: written. The board is not rolled back, and it is not left silently wrong either.
    let row = &board.snapshot()[0];
    assert_eq!(
        row.status,
        TodoStatus::InProgress,
        "the row was written first, so it stands: {said}"
    );
    assert!(row.needs.is_empty(), "and no edge was made: {said}");
    assert_eq!(
        board.version(),
        before + 1,
        "one write happened (the rows) and no second one"
    );
    assert!(said.contains("Your rows WERE written"), "{said}");
    assert!(said.contains("the ask was not"), "{said}");
    assert!(
        said.contains("you cannot wait on your own answer"),
        "the room's own sentence is there: {said}"
    );
    assert!(
        said.contains("waits on nothing"),
        "and what the row now is, said rather than left to be guessed: {said}"
    );
}

/// A call that carries TWO asks, where the room takes the first and refuses the second: the one it
/// took is on its row and standing in the room, so the failure names it - a question a peer may be
/// nagged about must never be something the model has to discover from a row.
#[test]
fn a_call_that_loses_its_second_ask_says_the_first_one_stands() {
    const OTHER: &str = "wire the socket";
    let board = Arc::new(TodoBoard::new(vec![
        item(ROW, TodoStatus::Pending),
        item(OTHER, TodoStatus::Pending),
    ]));
    let (tool, room) = ask_tool(board.clone());
    let r = waits(
        &tool,
        json!([
            {"content": ROW, "ask": {"session": "lab2x1/s-seren", "question": QUESTION}},
            {"content": OTHER, "ask": {"session": "nobody", "question": QUESTION}}
        ]),
    );
    assert_ne!(r.outcome, ToolOutcome::Ok, "a refused ask was accepted");
    let said = format!("{:?} {}", r.outcome, r.payload);
    assert!(
        said.contains("`nobody` is not a top-level session on this host"),
        "{said}"
    );
    assert!(
        said.contains(&format!(
            "The wait(s) this call DID take are on their rows and stand: `{ROW}`"
        )),
        "the ask it DID take is named: {said}"
    );
    // And the same reply must not contradict that: the taken edge IS on its row (written before
    // the refusal), so "nothing was written" would be the false half of the news.
    assert!(
        !said.contains("Nothing was written"),
        "a call whose first ask landed on its row did write something: {said}"
    );
    assert!(
        said.contains("the ask of `nobody` was not made"),
        "and the refusal names the ask that was not made, not the whole call: {said}"
    );
    assert_eq!(
        room.asked.lock().unwrap().len(),
        2,
        "both questions were put to the room, and the room refused the second"
    );
    // The question the room DID take is on its row, so the sentence above is true of a real edge
    // rather than a claim about one: the edges already made are written before the refusal, and the
    // row the room refused carries none.
    let after = board.snapshot();
    let taken = after.iter().find(|t| t.content == ROW).expect("the row");
    assert!(
        matches!(
            taken.needs.as_slice(),
            [TodoNeed::Ask { of, .. }] if of == "lab2x1/s-seren"
        ),
        "the ask the room took is the edge the row carries: {:?}",
        taken.needs
    );
    let refused = after.iter().find(|t| t.content == OTHER).expect("the row");
    assert!(
        refused.needs.is_empty(),
        "and the one it refused put nothing on its row: {:?}",
        refused.needs
    );
}

/// A call that names no `todos` and only asks: the row is still LISTED in the reply, as `wait_on`
/// alone always has - its edge was attached in the call's second write, and a row that is only
/// counted away as "waiting on something" is a row the model cannot check.
#[test]
fn an_ask_only_write_lists_the_row_it_put_the_question_on() {
    let board = Arc::new(TodoBoard::new(vec![item(ROW, TodoStatus::InProgress)]));
    let (tool, _room) = ask_tool(board.clone());
    let r = invoke(
        &tool,
        &json!({"wait_on": [{"content": ROW, "ask": {"session": "lab2x1/s-seren", "room": "host", "question": QUESTION}}]}),
    );
    assert_eq!(r.outcome, ToolOutcome::Ok, "{}", r.payload);
    assert!(
        r.payload.contains(ROW),
        "the row the question was put on is listed: {}",
        r.payload
    );
    assert!(
        !r.payload.contains("not listed"),
        "and it is not folded into the not-listed count: {}",
        r.payload
    );
    assert_eq!(board.snapshot()[0].needs, vec![asked(4211)]);
}

/// A runtime with no room refuses an ask by name rather than not asking: a wait nothing will end
/// is worse than a refusal.
#[test]
fn an_ask_with_no_room_behind_it_is_refused() {
    let board = Arc::new(TodoBoard::new(vec![item(ROW, TodoStatus::Pending)]));
    let tool = TodoWriteTool::new(board.clone());
    let r = waits(
        &tool,
        json!([{"content": ROW, "ask": {"session": "serenedb", "question": QUESTION}}]),
    );
    assert_ne!(r.outcome, ToolOutcome::Ok);
    let said = format!("{:?} {}", r.outcome, r.payload);
    assert!(said.contains("has no room"), "{said}");
    assert!(board.snapshot()[0].needs.is_empty());
}

/// `needs` cannot spell `ask`: asking is a side effect in a room, and a plan is restated. The
/// refusal names the door that does ask, so the model is not left guessing.
#[test]
fn ask_is_refused_in_needs_by_name() {
    let (rt, board) = runtime();
    let r = invoke(
        &TodoWriteTool::new(board.clone()),
        &json!({"todos": [{"content": ROW, "status": "pending",
                    "needs": [{"kind": "ask", "ask": 4211, "of": "serenedb", "room": "host",
                               "question": QUESTION}]}]}),
    );
    assert_ne!(r.outcome, ToolOutcome::Ok, "{}", r.payload);
    let said = format!("{:?} {}", r.outcome, r.payload);
    assert!(said.contains("kind `ask`"), "{said}");
    assert!(said.contains("`wait_on`"), "{said}");
    assert!(board.snapshot().is_empty(), "nothing was written");
    // …and the same through the tool a runtime seats, so the refusal is not the free function's.
    let mut sink = RecordingToolSink::new();
    let r = rt.invoke(
        "t1",
        &call(
            r#"{"todos": [{"content": "deploy", "status": "pending",
                     "needs": [{"kind": "ask", "ask": 1, "of": "serenedb", "room": "host",
                                "question": "which port?"}]}]}"#,
        ),
        &mut sink,
    );
    assert_ne!(r.outcome, ToolOutcome::Ok);
    assert!(board.snapshot().is_empty());
}

/// A restated row keeps its ask, as it keeps an answer: the peer is still being nagged, so a
/// restatement that leaves the edge out must not release the asker's row.
#[test]
fn a_restated_row_keeps_its_ask() {
    let board = Arc::new(TodoBoard::new(vec![item(ROW, TodoStatus::Pending)]));
    let (tool, _room) = ask_tool(board.clone());
    let r = waits(
        &tool,
        json!([{"content": ROW, "ask": {"session": "lab2x1/s-seren", "room": "host", "question": QUESTION}}]),
    );
    assert_eq!(r.outcome, ToolOutcome::Ok, "{}", r.payload);
    let r = restated(&tool, ROW);
    assert_eq!(r.outcome, ToolOutcome::Ok, "{}", r.payload);
    assert_eq!(
        board.snapshot()[0].needs,
        vec![asked(4211)],
        "the restatement did not take the question back"
    );
}

/// `detach` takes it off - the door the blocked line names - and the edge is the only thing that
/// moves.
#[test]
fn detach_takes_the_ask_off() {
    let board = Arc::new(TodoBoard::new(vec![waiting(ROW)]));
    let (tool, _room) = ask_tool(board.clone());
    let r = waits(&tool, json!([{"content": ROW, "detach": true}]));
    assert_eq!(r.outcome, ToolOutcome::Ok, "{}", r.payload);
    assert!(board.snapshot()[0].needs.is_empty());
    assert_eq!(board.snapshot()[0].content, ROW, "the words are untouched");
}

/// The four endings, in the words the design spells: each replaces the ask edge in place with an
/// answer that keeps the room's id, and a second application moves nothing - the daemon's pass may
/// run again after a restart.
#[test]
fn each_settle_replaces_the_edge_with_the_one_sentence() {
    for (settle, said) in [
        (
            AskSettle::Answered("5433".into()),
            "`lab2x1/s-seren` answered: 5433",
        ),
        (
            AskSettle::Declined("not my area, ask arango".into()),
            "`lab2x1/s-seren` declined: not my area, ask arango",
        ),
        (
            AskSettle::Down,
            "`lab2x1/s-seren` was shut down for good (its session was deleted) - no answer will \
             arrive",
        ),
        (
            AskSettle::Withdrawn("the operator".into()),
            "the ask was withdrawn by the operator",
        ),
    ] {
        let board = TodoBoard::new(vec![
            waiting(ROW),
            item("write the notes", TodoStatus::Pending),
        ]);
        let v = board.version();
        assert_eq!(board.settle_ask(4211, &settle), 1, "{said}");
        assert!(board.version() > v, "{said}: the board is news");
        let rows = board.snapshot();
        assert_eq!(
            rows[0].needs,
            vec![TodoNeed::Answered {
                question: QUESTION.into(),
                reply: said.to_string(),
                ask: Some(4211),
            }],
            "{said}"
        );
        assert_eq!(
            rows[0].status,
            TodoStatus::Pending,
            "{said}: the row is released, not moved"
        );
        assert_eq!(board.settle_ask(4211, &settle), 0, "{said}: idempotent");
        // The row is work again, and the settled sentence is on it for the model to read.
        let text = board_text(&board.snapshot());
        assert!(
            text.contains(&format!("(answered: you asked \"which port?\" — {said})")),
            "{text}"
        );
        assert!(
            nag_for(&board.snapshot())
                .expect("the row is asked about again")
                .contains(&format!("  - {ROW}")),
            "{said}: the row is released"
        );
    }
}

/// A settle lands on every row that carries the id: one ask can be waited on by more than one row,
/// and all of them are released together.
#[test]
fn one_settle_releases_every_row_that_carries_the_ask() {
    let board = TodoBoard::new(vec![waiting(ROW), waiting("and announce it")]);
    assert_eq!(board.settle_ask(4211, &AskSettle::Down), 2);
    for row in board.snapshot() {
        assert!(matches!(
            row.needs.as_slice(),
            [TodoNeed::Answered {
                ask: Some(4211),
                ..
            }]
        ));
    }
    // And an id nothing carries is not a move.
    assert_eq!(board.settle_ask(9999, &AskSettle::Down), 0);
}

/// The row waits on a peer, so the check asks about the rest of the plan and COUNTS the
/// wait: the answer reaches the seat by itself, and the peer's question is not re-quoted
/// every check.
#[test]
fn a_row_waiting_on_a_session_is_blocked_and_the_rest_of_the_plan_continues() {
    let plan = vec![waiting(ROW), item("write the notes", TodoStatus::Pending)];
    let said = nag_for(&plan).expect("the other row is asked about");
    assert!(said.contains("  - write the notes"), "{said}");
    assert!(
        !said.contains(&format!("  - {ROW}")),
        "the waiting row is not asked about: {said}"
    );
    assert!(
        said.contains("1 row waits: 1 waiting on another session."),
        "the wait is counted, in the words its sentence led with: {said}"
    );
    assert!(
        !said.contains("which port?") && !said.contains("#4211"),
        "the peer's question and ask id are not re-quoted: {said}"
    );
}

/// A plan whose only open work waits on a peer is silent: nothing there is the model's to unblock,
/// and the settlement arrives by itself.
#[test]
fn a_plan_waiting_only_on_a_session_is_not_nagged() {
    assert_eq!(nag_for(&[waiting(ROW)]), None);
    let after = needs("announce it", TodoStatus::Pending, &[ROW]);
    assert_eq!(nag_for(&[waiting(ROW), after]), None);
    // A broken edge beside it is still said: that one IS the model's to fix.
    let broken = needs("tidy up", TodoStatus::Pending, &["no such row"]);
    assert!(nag_for(&[waiting(ROW), broken]).is_some());
}

/// The other side of an ask is the PEER's board: a row carrying `owed` is ready, is asked about,
/// and says which ask it answers.
#[test]
fn an_owed_row_is_ready_and_is_asked_about() {
    let owed = TodoItem {
        needs: vec![TodoNeed::Owed { ask: 4211 }],
        ..item(
            "`arango` asked you #4211 — wire the port: which port?",
            TodoStatus::InProgress,
        )
    };
    let said = nag_for(std::slice::from_ref(&owed)).expect("the row is the model's work");
    assert!(said.contains("arango` asked you #4211"), "{said}");
    let text = board_text(&[owed]);
    assert!(text.contains("[~] `arango` asked you #4211"), "{text}");
    assert!(
        !text.contains("waiting on"),
        "an owed edge is met, so nothing is listed as waited on: {text}"
    );
}

/// An ask on a row that is already answered is not a second wait, and the id is what tells the
/// operator's answers and the room's apart.
#[test]
fn an_answered_ask_is_met_and_carries_its_id() {
    let settled = TodoItem {
        needs: vec![TodoNeed::Answered {
            question: QUESTION.into(),
            reply: "`serenedb` answered: 5433".into(),
            ask: Some(4211),
        }],
        ..item(ROW, TodoStatus::Pending)
    };
    assert!(nag_for(&[settled]).is_some(), "the row is work again");
    // And the operator's answer, which carries no id, reads the same way.
    let theirs = TodoItem {
        needs: vec![TodoNeed::Answered {
            question: "which db?".into(),
            reply: "postgres".into(),
            ask: None,
        }],
        ..item(ROW, TodoStatus::Pending)
    };
    assert!(nag_for(&[theirs]).is_some());
}
