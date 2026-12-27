//! A bridge inside a letibot session's `claude -p` (`$LETIBOT_ROOM_SESSION`): the rows on the
//! session's own board, planned before the switch or seeded since, are this seat's to close.

use letibot_bridge::tools::{self, Bridge};
use letibot_tokencore::store::{SessionRecord, Store, TodoBy, TodoItem, TodoNeed, TodoStatus};
use serde_json::{Value, json};

const SESSION: &str = "s-1798374474043260666";

fn row(content: &str, status: TodoStatus, by: TodoBy) -> TodoItem {
    TodoItem {
        content: content.into(),
        status,
        by,
        when: None,
        needs: Vec::new(),
    }
}

/// One test: the session a bridge speaks for is process-wide.
#[test]
fn a_bridge_speaking_for_a_session_closes_the_rows_on_that_sessions_board() {
    letibot_testenv::isolate_data();
    // SAFETY: the only test in this process, before anything reads the environment.
    unsafe {
        std::env::set_var(letibot_bridge::rooms::SPEAKS_FOR_ENV, SESSION);
        std::env::remove_var("LETIBOT_STORE");
        std::env::remove_var("LETIBOT_SOCKET");
    }
    let root = letibot_sessionlog::testing::scratch_root()
        .join(format!("letibot-claude-seat-board-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let folder = root.join("worktree");
    std::fs::create_dir_all(&folder).expect("the worktree");
    let path = root.join("sessions.db");
    let store = Store::open(&path).expect("the daemon's store");
    store
        .put_session(&SessionRecord {
            id: SESSION.into(),
            title: Some("the package".into()),
            model_id: "m".into(),
            dialect_sha: "d".into(),
            workspace_root: folder.display().to_string(),
            owner: "op".into(),
            approvers: vec![],
            role: None,
            parent_session_id: None,
        })
        .expect("the session");
    let mut planned = row("the planned row", TodoStatus::InProgress, TodoBy::Model);
    planned.needs = vec![TodoNeed::Operator {
        question: "which box?".into(),
        options: vec!["one".into(), "two".into()],
    }];
    let mut board = vec![
        planned,
        row("finished before", TodoStatus::Completed, TodoBy::Model),
    ];
    store.put_todos(SESSION, &board).expect("the plan");

    let bridge = Bridge::new().with_names(path.clone(), folder.clone());
    let call = |name: &str, args: Value| tools::call(&bridge, name, &args);
    let read = call("todos", json!({"all": true})).expect("the board reads");
    let rows: Vec<TodoItem> = serde_json::from_value(read["rows"].clone()).expect("rows");
    assert_eq!(
        rows,
        vec![row(
            "the planned row",
            TodoStatus::InProgress,
            TodoBy::Model
        )],
        "open rows only, and no second card for a question the daemon already asks"
    );

    // Seeded while the bridge runs.
    board.push(row(
        "push the branch",
        TodoStatus::Pending,
        TodoBy::Peer("cc@rano".into()),
    ));
    store.put_todos(SESSION, &board).expect("the driver's row");
    call(
        "todo_write",
        json!({"update": [{"content": "the planned row", "status": "completed"},
            {"content": "push the branch", "status": "completed"}]}),
    )
    .expect("both rows are on this session's own board");
    let read = call("todos", json!({})).expect("the board reads");
    assert_eq!(read["rows"], json!([]), "a closed row does not come back");
    assert_eq!(
        store.todos(SESSION).expect("the daemon's board"),
        board,
        "the daemon's board is the daemon's to write"
    );
    let _ = std::fs::remove_dir_all(&root);
}
