//! A row waiting on the operator's verdict on a page: the destination is the one field the row
//! keeps whole, at 80 columns and with a title a model really writes.

use super::*;
use letibot_sessionlog::event::{TodoBy, TodoEntry, TodoNeed, TodoStatus};

const LONG: &str = "land the branch once the operator decided this change";

fn row(content: &str, needs: Vec<TodoNeed>) -> TodoEntry {
    TodoEntry {
        content: content.into(),
        status: TodoStatus::Pending,
        by: TodoBy::Model,
        when: None,
        needs,
        priority: None,
        raised_by: None,
    }
}

fn decision() -> TodoNeed {
    TodoNeed::Decision {
        artifact: "ui-vetting".into(),
        doc: "decisions".into(),
        key: "1-decision-wait-row".into(),
        keys: Vec::new(),
        group: String::new(),
        progress: Some("0 of 1 decided".into()),
    }
}

fn board() -> App {
    let mut a = app();
    a.session_id = "s1".into();
    a.apply(ServerFrame::Todos {
        seats: Vec::new(),
        session_id: "s1".into(),
        todos: vec![
            row(LONG, vec![decision()]),
            row("which tint the added lines take", Vec::new()),
        ],
    });
    a.push_surface(Surface::Todos);
    a
}

fn line_with<'a>(frame: &'a [String], needle: &str) -> &'a str {
    frame
        .iter()
        .find(|l| l.contains(needle))
        .map(String::as_str)
        .unwrap_or_else(|| panic!("no line holds `{needle}`:\n{}", frame.join("\n")))
}

/// At 80 and at 120 the row leads with where the answer is written and keeps it whole; the title
/// is what gives way, and the author is still on the row.
#[test]
fn a_decision_row_keeps_its_destination_and_cuts_its_title() {
    for w in [80, 120] {
        let mut a = board();
        let frame = a.screen(w, 24);
        let line = line_with(&frame, "answer on page ui-vetting/1-decision-wait-row");
        assert!(
            line.find("answer on page") < line.find("land the branch"),
            "the destination leads the title at {w}: {line}"
        );
        assert!(
            line.contains("— model"),
            "the author survives at {w}: {line}"
        );
        if w == 80 {
            assert!(
                !line.contains(LONG) && line.contains('…'),
                "the title is the part cut at 80: {line}"
            );
        }
        assert!(
            !line.contains("waits on"),
            "the destination is not said twice: {line}"
        );
    }
}

/// The selected decision row carries the whole address on its own line, says the answer is not
/// given here, and the row below is still where the cursor lands next.
#[test]
fn the_selected_decision_row_says_its_whole_address() {
    let mut a = board();
    let frame = a.screen(80, 24);
    assert!(
        !frame.iter().any(|l| l.contains("answered on the page")),
        "the address is drawn only under the cursor:\n{}",
        frame.join("\n")
    );
    a.todos_sel = 1;
    let frame = a.screen(80, 24);
    let text = frame.join("\n");
    assert!(
        text.contains("answered on the page, not here: artifact ui-vetting"),
        "{text}"
    );
    assert!(text.contains("key 1-decision-wait-row"), "{text}");
    assert!(text.contains("document decisions"), "{text}");
    assert!(text.contains("0 of 1 decided"), "{text}");
    let at = frame
        .iter()
        .position(|l| l.contains("answer on page"))
        .unwrap();
    assert!(
        frame[at + 1].contains("answered on the page"),
        "the address is right under its row:\n{text}"
    );

    // The next stop is the next row, not the address line under the cursor's.
    let drawn = a.todos_lines(80);
    let row = a.todos_stop_rows[2];
    assert!(
        drawn[row].contains("which tint the added lines take"),
        "stop 2 is the second row: {:?}\n{}",
        drawn.get(row),
        drawn.join("\n")
    );
}
