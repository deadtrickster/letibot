//! The frames of the 12-24 user-story fixes (US-47, 54, 56, 116, 119), for a person to look at:
//! `TUI_US1224_SHOTS=<dir>` writes each as `.html` sized to the terminal it was drawn for, which
//! `scripts/tui-reflow-png.sh` turns into a PNG - the capture-pane pipeline a pane screenshot uses,
//! with no daemon behind it. Nothing is asserted here beyond the frames being the ones meant.

use super::queue_rows::head as queue_head;
use super::rooms::{PROJECT, history, host_roster, msg, opened, reply, rooms_reply, signals_reply};
use super::*;
use letibot_sessionlog::event::{SeatBoard, SubagentAsk, TodoBy, TodoEntry, TodoNeed, TodoStatus};
use serde_json::json;

fn shot(dir: &std::path::Path, name: &str, a: &mut App, w: usize, h: usize) {
    let rows = a.screen(w, h);
    std::fs::write(
        dir.join(format!("{name}-{w}x{h}.html")),
        super::reflow_shot::page(&rows, w, h),
    )
    .unwrap();
    std::fs::write(
        dir.join(format!("{name}-{w}x{h}.txt")),
        super::reflow::plain_of(&rows).join("\n"),
    )
    .unwrap();
}

fn row(content: &str, status: TodoStatus, needs: Vec<TodoNeed>) -> TodoEntry {
    TodoEntry {
        content: content.into(),
        status,
        by: TodoBy::Model,
        when: None,
        needs,
        priority: None,
        raised_by: None,
    }
}

/// The cc@etcd-a36 board of the story: four rows open, nineteen done.
fn fuzzing_board() -> SeatBoard {
    let mut todos = Vec::new();
    for i in 1..=19 {
        todos.push(row(
            &format!("Rerun leg {i} after db-fuzz attributes the leak"),
            TodoStatus::Completed,
            Vec::new(),
        ));
    }
    for (what, question) in [
        (
            "Fleet gate PASS after stale-build cleanup",
            "rerun in background?",
        ),
        (
            "Hand every leg timeout artefact to db-fuzz",
            "which corpus?",
        ),
        ("Watch each leg to quiet stop", "2h or 4h?"),
        ("Prove the pack step end to end", "staging or lab1x3?"),
    ] {
        todos.push(row(
            what,
            TodoStatus::InProgress,
            vec![TodoNeed::Operator {
                question: question.into(),
                options: vec!["yes".into(), "no".into()],
            }],
        ));
    }
    SeatBoard {
        seat: "cc@etcd-a36".into(),
        todos,
        jobs: Vec::new(),
    }
}

/// US-56: the todos pane with a seat's board of nineteen finished rows.
fn todos_with_a_seat_board(dir: &std::path::Path) {
    let mut a = app();
    a.session_id = "s1".into();
    a.apply(ServerFrame::Todos {
        seats: vec![fuzzing_board()],
        session_id: "s1".into(),
        todos: Vec::new(),
    });
    a.key(Key::CtrlT);
    shot(dir, "us56-todos-seat-board-folded", &mut a, 160, 45);
    a.key(Key::Char('d'));
    shot(dir, "us56-todos-seat-board-shown", &mut a, 160, 45);
}

/// US-119: a question card over the composer - the card's `reply` box and the composer's `prompt`.
fn question_card(dir: &std::path::Path) {
    let mut a = app();
    a.apply(hello(
        "s",
        vec![brief("s", "one", false)],
        Hub::new("s").snapshot(),
    ));
    a.apply(ServerFrame::Event(env(
        1,
        testing::asked(
            "q1",
            "Should test_calc.py use pytest or stay on unittest?",
            &["Stay on unittest (no dependency, runs with python3 -m unittest as-is)",
              "Switch to pytest (plain assert tests; needs pytest installed / added to the project)"],
            "pytest isn't installed in this environment (Python 3.14.4), so unittest runs with zero setup",
        ),
    )));
    shot(dir, "us119-question-card", &mut a, 160, 45);
}

/// US-54: the rooms view on the host room with a line typed - the composer's edge says where\n/// Enter goes. And with the line still empty, in the quieter register.
fn rooms_posting(dir: &std::path::Path) {
    let mut a = opened(1_000);
    reply(
        &mut a,
        rooms_reply(&[("host", 34, 12, 0), (PROJECT, 2, 0, 0)]),
    );
    reply(
        &mut a,
        history(
            "host",
            vec![
                msg(
                    1,
                    "host",
                    "cc@letibot-d5d",
                    "external",
                    "cc@dead of 7a22aa3b1a21 asks to send you direct messages. Answer allow once, allow for the session, or anything else to refuse.",
                ),
                msg(
                    2,
                    "host",
                    "cc@letibot-d5d",
                    "external",
                    "#5188 pelmeni to letibot@lab2x1: is the consent; the message it was sent with was not delivered.",
                ),
                msg(
                    3,
                    "host",
                    "lab2x1",
                    "operator",
                    "· room: cc@etcd-d5d is now db-fuzz-fable",
                ),
            ],
        ),
    );
    reply(
        &mut a,
        json!({"type": "roster", "room": "host", "rows": [
            {"name": "s-7169-project-a156c9c34c", "kind": "session", "connected": true, "project": "", "label": "s 7169-project-a156c9c34c…"},
            {"name": "cc@letibot-d5d", "kind": "external", "connected": true, "project": "", "label": "cc letibot"},
            {"name": "cc@arangodb1", "kind": "external", "connected": true, "project": "", "label": "cc arangodb1"},
            {"name": "dead", "kind": "operator", "connected": true, "project": "", "label": "dead"}]}),
    );
    shot(dir, "us54-rooms-empty-line", &mut a, 160, 45);
    a.set_composer("read calc.py and tell me what the div guard does");
    shot(dir, "us54-rooms-line-typed", &mut a, 160, 45);
}

/// US-116: the header's and the column's `here`, the scorecard's legend, a queue row in words.
fn rooms_counts_and_letters(dir: &std::path::Path) {
    let mut a = queue_head(&[]);
    host_roster(&mut a);
    // The list says five in the room; the roster has three connected and one offline: the header
    // and the column now say the same number (before: `5 here` over `3 here`).
    reply(
        &mut a,
        rooms_reply(&[("host", 5, 1, 0), (PROJECT, 2, 0, 0)]),
    );
    reply(&mut a, signals_reply());
    a.key(Key::Down);
    a.key(Key::Up);
    shot(dir, "us116-rooms-counts-legend-queue", &mut a, 160, 45);
    shot(dir, "us116-rooms-counts-legend-queue", &mut a, 80, 24);
}

/// US-47: a sibling session's board question, on its line and opened as the card.
fn sibling_question(dir: &std::path::Path) {
    let mut a = app();
    a.apply(hello(
        "s",
        vec![
            brief("s", "read-calc-py-and-tell-me", false),
            brief("s-asker", "asker", false),
        ],
        Hub::new("s").snapshot(),
    ));
    let mut e = testing::asked(
        "seat-ask:s-asker:0000000000000001",
        "Round div results to 2 decimals, or leave them exact?",
        &["Round to 2 decimals", "Leave them exact"],
        "its board row: story-tui test: choose the default rounding for div",
    );
    if let SessionEvent::DecisionRequested { subagent, .. } = &mut e {
        *subagent = Some(SubagentAsk {
            handle: "s-asker".into(),
            task: "story-tui test: choose the default rounding for div".into(),
            root: "s".into(),
            role: String::new(),
        });
    }
    a.apply(ServerFrame::Event(env(500, e)));
    shot(dir, "us47-sibling-question-line", &mut a, 160, 45);
    a.key(Key::AltH);
    shot(dir, "us47-sibling-question-card", &mut a, 160, 45);
}

#[test]
fn write_the_us1224_frames() {
    let Some(dir) = std::env::var_os("TUI_US1224_SHOTS").map(std::path::PathBuf::from) else {
        return;
    };
    std::fs::create_dir_all(&dir).unwrap();
    todos_with_a_seat_board(&dir);
    question_card(&dir);
    rooms_posting(&dir);
    rooms_counts_and_letters(&dir);
    sibling_question(&dir);
}
