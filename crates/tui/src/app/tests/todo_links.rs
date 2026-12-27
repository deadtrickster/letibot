//! A board row's links as chips under the row: drawn on this session's rows and on a seat's, opened
//! by the terminal (OSC 8), whole in the row's own view, and out of the way of every stop.

use super::*;
use letibot_sessionlog::event::{SeatBoard, TodoEntry};

const REPORT: &str = "https://chat.example.com/artifacts/a/tui-audit";

/// A row off the wire, so this file says the key a daemon sends and not a field name.
fn row(content: &str, by: &str, links: serde_json::Value) -> TodoEntry {
    serde_json::from_value(serde_json::json!({
        "content": content, "status": "pending", "by": by, "links": links,
    }))
    .expect("a row off the wire")
}

fn links() -> serde_json::Value {
    serde_json::json!([
        {"kind": "artifact", "id": "tui-audit", "url": REPORT, "title": "TUI audit, round one"},
        {"kind": "commit", "id": "82de940dc0c462c560e1f728cc0576173598d129"},
        {"kind": "doc", "id": "docs/seat-todo.md"},
    ])
}

fn board() -> App {
    let mut a = app();
    a.session_id = "s1".into();
    a.wiring.workspace = "/w".into();
    a.set_features(rano::term::Features::ALL);
    a.apply(ServerFrame::Todos {
        session_id: "s1".into(),
        todos: vec![
            row(
                "audit every pane of the head at both widths and write down what is wrong with it",
                "model",
                links(),
            ),
            row("a row of mine", "operator", serde_json::json!([])),
        ],
        seats: vec![SeatBoard {
            seat: "cc@proj".into(),
            todos: vec![row("collect the package", "model", links())],
        }],
    });
    a.key(Key::CtrlT);
    a
}

fn plain(rows: &[String]) -> Vec<String> {
    super::reflow::plain_of(rows)
}

#[test]
fn a_rows_links_are_chips_the_terminal_opens_at_both_widths() {
    for (w, h) in [(80, 24), (200, 60)] {
        let mut a = board();
        let rows = a.screen(w, h);
        let text = plain(&rows);
        let at = text
            .iter()
            .position(|l| l.contains("audit every pane"))
            .unwrap_or_else(|| panic!("no row at {w}: {text:#?}"));
        assert!(
            text[at + 1].contains("TUI audit, round one") && text[at + 1].contains("82de940dc"),
            "the chips are under their row at {w}: {text:#?}"
        );
        assert!(
            rows[at + 1].contains(&format!("\u{1b}]8;;{REPORT}\u{1b}\\")),
            "the report's chip is not a link: {:?}",
            rows[at + 1]
        );
        assert_eq!(
            text.iter().filter(|l| l.contains("TUI audit")).count(),
            2,
            "the session's row and the seat's, once each: {text:#?}"
        );
        assert!(text.iter().all(|l| visible_width(l) <= w), "{text:#?}");
    }
}

/// The chips take a row of their own, so every stop under one moves down with its words.
#[test]
fn the_cursors_row_is_still_the_row_it_names() {
    let mut a = board();
    let text = plain(&a.todos_lines(80));
    let mine = text
        .iter()
        .position(|l| l.contains("a row of mine"))
        .expect("the operator's row");
    assert!(
        a.todos_stop_rows.contains(&mine),
        "{:?} does not name line {mine}: {text:#?}",
        a.todos_stop_rows
    );
}

/// A terminal with no OSC 8 gets the words and no sequence, and the row's own view has the address.
#[test]
fn without_links_the_rows_own_view_still_says_where_the_report_is() {
    let mut a = board();
    a.set_features(rano::term::Features::default());
    let rows = a.todos_lines(80).join("\n");
    assert!(
        rows.contains("TUI audit") && !rows.contains("\u{1b}]8;"),
        "{rows:?}"
    );
    a.todos_open = Some(TodoStop::Theirs(
        "audit every pane of the head at both widths and write down what is wrong with it".into(),
    ));
    let view = a.todos_open_lines(80).join("\n");
    assert!(view.contains(REPORT), "{view}");
}

/// A row can come from anybody: an address that is not http(s) is words and never a link.
#[test]
fn an_address_that_is_not_a_web_page_is_not_a_link() {
    let mut a = board();
    a.apply(ServerFrame::Todos {
        seats: Vec::new(),
        session_id: "s1".into(),
        todos: vec![row(
            "odd",
            "model",
            serde_json::json!([{"kind": "url", "url": "javascript:alert(1)", "title": "odd \u{1b}[31m"}]),
        )],
    });
    let rows = a.todos_lines(80).join("\n");
    assert!(
        rows.contains("odd") && !rows.contains("]8;;javascript"),
        "{rows:?}"
    );
    assert!(!rows.contains("\u{1b}[31m"), "{rows:?}");
}

/// The pane as it is looked at: `LETIBOT_SHOTS_DIR=/path cargo test -p letibot-tui --lib todo_links
/// -- --ignored` writes a page per width.
#[test]
#[ignore]
fn todo_links_shots() {
    let dir = std::path::PathBuf::from(std::env::var("LETIBOT_SHOTS_DIR").expect("a dir"));
    for (w, h) in [(80, 24), (200, 60)] {
        let mut a = board();
        a.cfg.color = true;
        let rows = a.screen(w, h);
        std::fs::write(
            dir.join(format!("todo-links-{w}x{h}.html")),
            super::reflow_shot::page(&rows, w, h),
        )
        .unwrap();
    }
}
