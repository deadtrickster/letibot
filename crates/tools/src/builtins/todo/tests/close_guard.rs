//! Marking a row done is refused while its work is still open; `force` and a `reason` take it and
//! record the reason.

use super::*;

use std::sync::atomic::{AtomicUsize, Ordering};

/// A guard that says one row is blocked, by the words a refusal reads, and counts its calls.
struct Blocked {
    content: &'static str,
    words: &'static str,
    calls: AtomicUsize,
}

impl Blocked {
    fn new(content: &'static str, words: &'static str) -> Arc<Self> {
        Arc::new(Blocked {
            content,
            words,
            calls: AtomicUsize::new(0),
        })
    }
}

impl CloseGuard for Blocked {
    fn blockers(
        &self,
        row: &TodoItem,
        _board: &[TodoItem],
        _jobs: Option<&dyn JobTable>,
        _children: Option<&dyn ChildTodos>,
    ) -> Vec<String> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        if row.content.trim() == self.content {
            vec![self.words.to_string()]
        } else {
            Vec::new()
        }
    }
}

fn tool_with(
    guard: Arc<dyn CloseGuard>,
    initial: Vec<TodoItem>,
) -> (TodoWriteTool, Arc<TodoBoard>) {
    let board = Arc::new(TodoBoard::new(initial));
    let tool = TodoWriteTool::new(board.clone()).with_close_guard(guard);
    (tool, board)
}

fn row(content: &str, status: TodoStatus, by: TodoBy) -> TodoItem {
    TodoItem {
        content: content.into(),
        status,
        by,
        when: None,
        needs: Vec::new(),
    }
}

#[test]
fn a_row_marked_done_while_its_work_is_open_is_refused() {
    let guard = Blocked::new("the work", "child s-1 is still running");
    let (tool, board) = tool_with(guard, Vec::new());
    let _ = tool.write(
        &json!({"todos": [{"content": "the work", "status": "in_progress"}]}),
        None,
    );
    let r = tool.write(
        &json!({"update": [{"content": "the work", "status": "completed"}]}),
        None,
    );
    assert_ne!(r.outcome, ToolOutcome::Ok, "{}", r.payload);
    assert!(
        r.payload.contains("child s-1 is still running"),
        "{}",
        r.payload
    );
    assert_eq!(
        board
            .snapshot()
            .iter()
            .find(|t| t.content == "the work")
            .map(|t| t.status),
        Some(TodoStatus::InProgress),
        "the row must stay open"
    );
}

#[test]
fn a_done_row_whose_work_is_open_is_taken_with_force_and_a_reason() {
    let guard = Blocked::new("the work", "child s-1 is still running");
    let (tool, board) = tool_with(guard, Vec::new());
    let _ = tool.write(
        &json!({"todos": [{"content": "the work", "status": "in_progress"}]}),
        None,
    );
    let r = tool.write(
        &json!({
            "update": [{"content": "the work", "status": "completed"}],
            "force": true,
            "reason": "the child was killed and its branch dropped"
        }),
        None,
    );
    assert_eq!(r.outcome, ToolOutcome::Ok, "{}", r.payload);
    assert!(r.payload.contains("the child was killed"), "{}", r.payload);
    assert_eq!(
        board
            .snapshot()
            .iter()
            .find(|t| t.content == "the work")
            .map(|t| t.status),
        Some(TodoStatus::Completed)
    );
    let forced = board.take_forced();
    assert_eq!(forced.len(), 1, "{forced:?}");
    assert_eq!(forced[0].content, "the work");
    assert_eq!(
        forced[0].reason,
        "the child was killed and its branch dropped"
    );
}

#[test]
fn force_without_a_reason_is_refused() {
    let guard = Blocked::new("the work", "child s-1 is still running");
    let (tool, board) = tool_with(guard, Vec::new());
    let _ = tool.write(
        &json!({"todos": [{"content": "the work", "status": "in_progress"}]}),
        None,
    );
    let r = tool.write(
        &json!({"update": [{"content": "the work", "status": "completed"}], "force": true}),
        None,
    );
    assert_ne!(r.outcome, ToolOutcome::Ok, "{}", r.payload);
    assert!(r.payload.contains("reason"), "{}", r.payload);
    assert_eq!(
        board
            .snapshot()
            .iter()
            .find(|t| t.content == "the work")
            .map(|t| t.status),
        Some(TodoStatus::InProgress)
    );
}

#[test]
fn a_row_that_was_already_done_is_not_checked() {
    let guard = Blocked::new("the work", "child s-1 is still running");
    let (tool, _board) = tool_with(
        guard.clone(),
        vec![row("the work", TodoStatus::Completed, TodoBy::Model)],
    );
    let r = tool.write(
        &json!({"todos": [{"content": "the work", "status": "completed"}]}),
        None,
    );
    assert_eq!(r.outcome, ToolOutcome::Ok, "{}", r.payload);
    assert_eq!(guard.calls.load(Ordering::SeqCst), 0);
}

#[test]
fn a_new_row_added_completed_is_checked() {
    let guard = Blocked::new("the work", "job j1 is still running");
    let (tool, _board) = tool_with(guard, Vec::new());
    let r = tool.write(
        &json!({"todos": [{"content": "the work", "status": "completed"}]}),
        None,
    );
    assert_ne!(r.outcome, ToolOutcome::Ok, "{}", r.payload);
    assert!(
        r.payload.contains("job j1 is still running"),
        "{}",
        r.payload
    );
}

#[test]
fn a_row_completed_in_the_operator_list_is_checked() {
    let guard = Blocked::new("their work", "waits on the operator's answer");
    let (tool, _board) = tool_with(
        guard,
        vec![row("their work", TodoStatus::InProgress, TodoBy::Operator)],
    );
    let r = tool.write(
        &json!({"operator": [{"content": "their work", "status": "completed"}]}),
        None,
    );
    assert_ne!(r.outcome, ToolOutcome::Ok, "{}", r.payload);
    assert!(r.payload.contains("the operator's answer"), "{}", r.payload);
}

/// The whole-list spelling: the row is restated `completed` with its waits left out. The guard must
/// still be handed the edges the row had, or the commonest close walks past it.
#[test]
fn a_row_restated_done_without_its_waits_is_checked_with_the_waits_it_had() {
    struct ByEdge;
    impl CloseGuard for ByEdge {
        fn blockers(
            &self,
            row: &TodoItem,
            _board: &[TodoItem],
            _jobs: Option<&dyn JobTable>,
            _children: Option<&dyn ChildTodos>,
        ) -> Vec<String> {
            row.needs
                .iter()
                .filter_map(|n| match n {
                    TodoNeed::Queue { id } => Some(format!("waits on queue {id}")),
                    _ => None,
                })
                .collect()
        }
    }
    let (tool, board) = tool_with(
        Arc::new(ByEdge),
        vec![TodoItem {
            needs: vec![TodoNeed::Queue { id: "m-1".into() }],
            ..row("land the port", TodoStatus::InProgress, TodoBy::Model)
        }],
    );
    let r = tool.write(
        &json!({"todos": [{"content": "land the port", "status": "completed"}]}),
        None,
    );
    assert_ne!(r.outcome, ToolOutcome::Ok, "{}", r.payload);
    assert!(r.payload.contains("waits on queue m-1"), "{}", r.payload);
    assert_eq!(board.snapshot()[0].status, TodoStatus::InProgress);
    assert!(
        board.take_forced().is_empty(),
        "a refused close records nothing"
    );
}

/// A forced call refused further down wrote nothing, so no forced close is recorded for it.
#[test]
fn a_forced_call_that_is_refused_records_no_forced_close() {
    let guard = Blocked::new("the work", "child s-1 is still running");
    let (tool, board) = tool_with(
        guard,
        vec![row("the work", TodoStatus::InProgress, TodoBy::Model)],
    );
    let r = tool.write(
        &json!({
            "update": [
                {"content": "the work", "status": "completed"},
                {"content": "no such row", "status": "completed"}
            ],
            "force": true,
            "reason": "dropped"
        }),
        None,
    );
    assert_ne!(r.outcome, ToolOutcome::Ok, "{}", r.payload);
    assert!(board.take_forced().is_empty());
}

#[test]
fn the_schema_states_force_and_reason() {
    let tool = TodoWriteTool::new(Arc::new(TodoBoard::new(Vec::new())));
    let s = serde_json::to_string(&tool.schema().parameters).unwrap_or_default();
    assert!(s.contains("\"force\""), "{s}");
    assert!(s.contains("\"reason\""), "{s}");
}
