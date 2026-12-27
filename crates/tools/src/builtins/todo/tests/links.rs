//! A row's `links`: what `todo_write` takes, what the board keeps and what the reads show.

use super::*;

const REPORT: &str = "https://chat.example.com/artifacts/a/tui-audit";

fn sent(rt: &ToolRuntime, args: Value) -> (bool, String) {
    let mut sink = RecordingToolSink::new();
    let r = rt.invoke("t1", &call(&args.to_string()), &mut sink);
    let said = format!("{:?}\n{}", r.outcome, r.payload);
    (r.outcome == ToolOutcome::Ok, said)
}

fn report() -> Value {
    json!({"kind": "artifact", "id": "tui-audit", "url": REPORT, "title": "TUI audit"})
}

/// The links of the row that says `content`, off the stored shape of the board.
fn links_of(board: &TodoBoard, content: &str) -> Value {
    let rows = serde_json::to_value(board.snapshot()).unwrap();
    rows.as_array()
        .unwrap()
        .iter()
        .find(|r| r["content"] == content)
        .unwrap_or_else(|| panic!("no row {content}: {rows}"))["links"]
        .clone()
}

#[test]
fn a_row_carries_its_links_and_the_read_shows_them() {
    let (rt, board) = runtime();
    let (ok, said) = sent(
        &rt,
        json!({"todos": [{"content": "audit the tui", "status": "pending", "links": [report()]}]}),
    );
    assert!(ok, "{said}");
    assert_eq!(links_of(&board, "audit the tui"), json!([report()]));
    let mut sink = RecordingToolSink::new();
    let read = rt.invoke("t2", &read_call(), &mut sink).payload;
    assert!(
        read.contains("TUI audit") && read.contains(REPORT),
        "{read}"
    );
}

#[test]
fn a_restated_row_keeps_its_links_and_an_empty_list_takes_them_off() {
    let (rt, board) = runtime();
    sent(
        &rt,
        json!({"todos": [{"content": "audit the tui", "status": "pending", "links": [report()]}]}),
    );
    let (ok, said) = sent(
        &rt,
        json!({"update": [{"content": "audit the tui", "status": "in_progress"}]}),
    );
    assert!(ok, "{said}");
    assert_eq!(links_of(&board, "audit the tui"), json!([report()]));
    let (ok, said) = sent(
        &rt,
        json!({"todos": [{"content": "audit the tui", "status": "in_progress", "links": []}]}),
    );
    assert!(ok, "{said}");
    assert!(links_of(&board, "audit the tui").is_null());
}

/// `update` and `operator` put a link on a row already there, with the list left out.
#[test]
fn a_link_goes_on_a_row_already_on_either_half() {
    let (rt, board) = runtime_with(vec![
        item("audit the tui", TodoStatus::Pending),
        TodoItem {
            by: TodoBy::Operator,
            ..item("link reports to boards", TodoStatus::Pending)
        },
    ]);
    let (ok, said) = sent(
        &rt,
        json!({
            "update": [{"content": "audit the tui", "status": "pending", "links": [report()]}],
            "operator": [{"content": "link reports to boards", "status": "pending",
                          "links": [{"kind": "commit", "id": "82de940dc"}]}],
        }),
    );
    assert!(ok, "{said}");
    assert_eq!(links_of(&board, "audit the tui"), json!([report()]));
    assert_eq!(
        links_of(&board, "link reports to boards"),
        json!([{"kind": "commit", "id": "82de940dc"}])
    );
    assert!(
        said.contains("82de940dc"),
        "the changed row is drawn: {said}"
    );
}

/// Refused whole and by name: nothing of the call lands.
#[test]
fn a_link_that_cannot_be_opened_is_refused_and_nothing_is_written() {
    for (link, names) in [
        (json!({"kind": "report", "id": "x"}), "report"),
        (json!({"kind": "url", "url": "javascript:alert(1)"}), "http"),
        (json!({"kind": "url", "url": "https://x/\u{1b}]8;;"}), "url"),
        (json!({"kind": "url"}), "url"),
        (json!({"kind": "doc"}), "id"),
        (json!({"kind": "artifact", "id": "a/../b"}), "id"),
        (json!({"kind": "commit", "id": "82de", "at": 1}), "at"),
    ] {
        let (rt, board) = runtime();
        let (ok, said) = sent(
            &rt,
            json!({"todos": [{"content": "audit", "status": "pending", "links": [link.clone()]}]}),
        );
        assert!(!ok, "{link} was taken: {said}");
        assert!(said.contains(&format!("`{names}`")), "{link}: {said}");
        assert!(board.snapshot().is_empty(), "{link} left a row");
    }
}

#[test]
fn a_parent_puts_a_link_on_a_childs_row() {
    let (rt, _own, fake) = children_runtime(Arc::new(TodoBoard::new(Vec::new())));
    let (ok, said) = sent(
        &rt,
        json!({"target": "s-1-sub-2",
               "todos": [{"content": "read the audit", "status": "pending", "links": [report()]}]}),
    );
    assert!(ok, "{said}");
    assert_eq!(links_of(&fake.board, "read the audit"), json!([report()]));
}
