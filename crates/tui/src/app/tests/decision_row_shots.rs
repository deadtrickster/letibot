//! The decision-wait frames the UI review asked for: a short and a long title at 80x24, 94x48 and
//! 120x36, with the cursor off the row and on it, beside a row waiting on an answer card.
//! `TUI_DECISION_ROW_SHOTS=<dir>` writes each as `.html` and `.txt`; nothing is asserted.

use super::*;
use letibot_sessionlog::event::{TodoBy, TodoEntry, TodoNeed, TodoStatus};

const SIZES: [(usize, usize); 3] = [(80, 24), (94, 48), (120, 36)];

fn shot(dir: &std::path::Path, name: &str, a: &mut App) {
    for (w, h) in SIZES {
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

fn board(title: &str) -> App {
    let mut a = app();
    // The terminal's colours, so the frame shows the ink a reader sees.
    a.cfg.color = true;
    a.session_id = "s1".into();
    a.apply(ServerFrame::Todos {
        seats: Vec::new(),
        session_id: "s1".into(),
        todos: vec![
            row(
                "rcheck GREEN on lab1x1 at the tip, push",
                TodoStatus::Completed,
                Vec::new(),
            ),
            row(
                "ui-vetting triptych for the row wording",
                TodoStatus::InProgress,
                Vec::new(),
            ),
            row(
                title,
                TodoStatus::Pending,
                vec![TodoNeed::Decision {
                    artifact: "ui-vetting".into(),
                    doc: "decisions".into(),
                    key: "1-decision-wait-row".into(),
                    keys: Vec::new(),
                    group: String::new(),
                    progress: Some("0 of 1 decided".into()),
                }],
            ),
            row(
                "which tint the added lines take",
                TodoStatus::Pending,
                vec![TodoNeed::Operator {
                    question: "green tint or faint on an added line?".into(),
                    options: vec!["green".into(), "faint".into()],
                }],
            ),
        ],
    });
    a.key(Key::CtrlT);
    a
}

#[test]
fn write_the_decision_row_frames() {
    let Some(dir) = std::env::var_os("TUI_DECISION_ROW_SHOTS").map(std::path::PathBuf::from) else {
        return;
    };
    std::fs::create_dir_all(&dir).unwrap();
    for (name, title) in [
        ("short", "land after the vetting"),
        (
            "long",
            "land the branch once the operator decided this change",
        ),
    ] {
        let mut a = board(title);
        shot(&dir, name, &mut a);
        // The cursor on the decision row: the add control, then the two open rows above it.
        a.todos_sel = 2;
        shot(&dir, &format!("{name}-selected"), &mut a);
    }
}
