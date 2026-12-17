//! The fold and its drop rules, driven without a daemon: what the board holds, and - the part that
//! was wrong in R400 - what the bridge ASKS FOR. Every test here reads the ask log as well as the
//! board, because a board that looks right while still asking about a dead session is the bug.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, mpsc};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use super::*;

const STATUS: u64 = u64::MAX;

/// A bridge that answers from a list the test sets and writes down every ask it got. A closed row
/// answers `None`, as a daemon whose connection ended does: an ask that reaches it is therefore
/// visible in the log even though nothing bad shows in the board.
struct Fake {
    cwd: PathBuf,
    held: Mutex<Vec<Value>>,
    /// `(session, since, limit)` per call, in order; a `status` fold records [`STATUS`] for both.
    asks: Mutex<Vec<(String, u64, u64)>>,
    rows_total: u64,
}

impl Fake {
    fn at(cwd: &str) -> Fake {
        Fake {
            cwd: PathBuf::from(cwd),
            held: Mutex::new(Vec::new()),
            asks: Mutex::new(Vec::new()),
            rows_total: 500,
        }
    }

    fn holds(&self, rows: Vec<Value>) {
        *self.held.lock().unwrap() = rows;
    }

    /// Whether this fake would answer for `session` at all: held, and not closed.
    fn open(&self, session: &str) -> bool {
        self.held
            .lock()
            .unwrap()
            .iter()
            .any(|r| r["session"].as_str() == Some(session) && !is_closed(r))
    }

    fn asked(&self) -> Vec<(String, u64, u64)> {
        self.asks.lock().unwrap().clone()
    }

    /// The transcript reads made for one session, as `(since, limit)`.
    fn transcript_reads(&self, session: &str) -> Vec<(u64, u64)> {
        self.asked()
            .into_iter()
            .filter(|a| a.0 == session && a.1 != STATUS)
            .map(|a| (a.1, a.2))
            .collect()
    }

    /// Every fold made for one session, transcript reads and status folds together.
    fn asks_about(&self, session: &str) -> usize {
        self.asked().iter().filter(|a| a.0 == session).count()
    }
}

impl Read for Fake {
    fn cwd(&self) -> PathBuf {
        self.cwd.clone()
    }

    fn held(&self) -> Vec<Value> {
        self.held.lock().unwrap().clone()
    }

    fn status(&self, session: &str) -> Option<Value> {
        self.asks
            .lock()
            .unwrap()
            .push((session.to_string(), STATUS, STATUS));
        self.open(session)
            .then(|| json!({"state": "running", "todos": [], "spent": {"cost_usd": 0.25}}))
    }

    fn transcript(&self, session: &str, since: u64, limit: u64) -> Option<Value> {
        self.asks
            .lock()
            .unwrap()
            .push((session.to_string(), since, limit));
        if !self.open(session) {
            return None;
        }
        let mut rows = Vec::new();
        let mut at = since;
        while rows.len() < limit as usize && at < self.rows_total {
            rows.push(json!({"i": at, "kind": "assistant", "text": format!("row {at}")}));
            at += 1;
        }
        Some(json!({
            "rows": rows,
            "next": at,
            "rows_total": self.rows_total,
            "cap": 500,
            "reasoning": false,
        }))
    }

    fn todos(&self) -> Value {
        json!({"seat": "lab2x1/cc-abc", "rows": [{"content": "one", "status": "pending"}], "version": 3})
    }
}

/// A row `leticode_list` answers for a session with its connection still up.
fn live(session: &str) -> Value {
    json!({"session": session, "worktree": format!("/wt/{session}"), "closed": Value::Null})
}

/// A row for a session the daemon said goodbye to - the reason is the string `list` puts there.
fn closed(session: &str) -> Value {
    json!({"session": session, "worktree": format!("/wt/{session}"), "closed": "the daemon closed it"})
}

/// Write a pane's follow request, as the plugin does: its own folder and the session it wants.
fn follow(dir: &Path, cwd: &str, session: &str) {
    let file = follow_file(dir, Path::new(cwd));
    std::fs::create_dir_all(dir).unwrap();
    std::fs::write(&file, json!({"cwd": cwd, "session": session}).to_string()).unwrap();
}

fn follow_exists(dir: &Path, cwd: &str) -> bool {
    follow_file(dir, Path::new(cwd)).exists()
}

/// A directory of its own per test, removed when it ends. The tag is the differentiator, since a
/// fixture keyed only by pid meets another test's leftover inside a pid namespace.
struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> TempDir {
        let p = std::env::temp_dir().join(format!("letibot-panes-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).unwrap();
        TempDir(p)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn the_board_lists_what_the_bridge_holds_with_each_status() {
    let tmp = TempDir::new("list");
    let fake = Fake::at("/work/one");
    fake.holds(vec![live("s-live")]);
    let board = Polls::new().publish(&fake, &tmp.0, 1_700_000_000_000);

    assert_eq!(board["cwd"], "/work/one");
    assert_eq!(board["at"], json!(1_700_000_000_000u64));
    assert_eq!(board["sessions"][0]["session"], "s-live");
    assert_eq!(board["sessions"][0]["status"]["state"], "running");
    assert_eq!(board["sessions"][0]["status"]["spent"]["cost_usd"], 0.25);
    assert_eq!(board["todos"]["rows"][0]["content"], "one");
    // The file a pane reads is where `board_file` says, and holds the same fold.
    let written: Value =
        serde_json::from_str(&std::fs::read_to_string(board_file(&tmp.0, &fake.cwd)).unwrap())
            .expect("the board on disk is JSON");
    assert_eq!(written, board);
    assert!(
        board.get("unfollowed").is_none(),
        "a board with no follow request says nothing about one: {board}"
    );
}

#[test]
fn a_closed_session_is_listed_and_asked_for_nothing() {
    let tmp = TempDir::new("closed");
    let fake = Fake::at("/work/one");
    fake.holds(vec![live("s-live"), closed("s-done")]);
    let board = Polls::new().publish(&fake, &tmp.0, 1);

    // Listed - the pane shows what finished - but folded from nothing.
    assert_eq!(board["sessions"].as_array().unwrap().len(), 2);
    assert_eq!(board["sessions"][1]["session"], "s-done");
    assert!(
        board["sessions"][1].get("status").is_none(),
        "a closed session was asked for a status: {board}"
    );
    assert_eq!(fake.asks_about("s-live"), 1, "{:?}", fake.asked());
    assert_eq!(
        fake.asks_about("s-done"),
        0,
        "a closed session was asked for something: {:?}",
        fake.asked()
    );
}

#[test]
fn a_follow_starts_near_the_end_and_then_reads_from_where_it_stopped() {
    let tmp = TempDir::new("start");
    let fake = Fake::at("/work/one");
    fake.holds(vec![live("s-live")]);
    follow(&tmp.0, "/work/one", "s-live");
    let polls = Polls::new();

    let first = polls.publish(&fake, &tmp.0, 1);
    // A person clicking a package's name wants the last exchange, not row 0 of a long session:
    // the read starts `START_ROWS` back, and the batch is the pane's own size.
    assert_eq!(
        fake.transcript_reads("s-live"),
        vec![(0, 1), (500 - START_ROWS, BATCH_ROWS)],
        "the first pass probes the total, then reads the window it starts from"
    );
    assert_eq!(first["transcript"]["next"], 500 - START_ROWS + BATCH_ROWS);
    assert_eq!(first["transcript"]["rows"][0]["i"], 500 - START_ROWS);

    let second = polls.publish(&fake, &tmp.0, 2);
    assert_eq!(
        fake.transcript_reads("s-live").last().copied(),
        Some((500 - START_ROWS + BATCH_ROWS, BATCH_ROWS)),
        "the second pass reads on from the cursor, not from the start again"
    );
    assert_eq!(
        second["transcript"]["rows"][0]["i"],
        500 - START_ROWS + BATCH_ROWS,
        "the second pass is the window AFTER the first, not the same rows again"
    );
    assert_eq!(
        second["transcript"]["next"],
        500 - START_ROWS + 2 * BATCH_ROWS
    );
    assert!(
        follow_exists(&tmp.0, "/work/one"),
        "a held session keeps its follow"
    );

    // Reading on reaches the newest row the ring holds - the property a pane follows on.
    let mut board = second;
    for _ in 0..10 {
        board = polls.publish(&fake, &tmp.0, 3);
        if board["transcript"]["next"].as_u64() == Some(500) {
            break;
        }
    }
    assert_eq!(
        board["transcript"]["next"],
        500,
        "the follow never read on to the newest row: {:?}",
        fake.transcript_reads("s-live")
    );
    // Caught up: a pass with nothing new says so with an empty batch and moves nothing.
    let caught_up = polls.publish(&fake, &tmp.0, 4);
    assert!(
        caught_up["transcript"]["rows"]
            .as_array()
            .unwrap()
            .is_empty(),
        "a caught-up follow still had rows to show: {caught_up}"
    );
    assert_eq!(caught_up["transcript"]["next"], 500);
    assert!(
        follow_exists(&tmp.0, "/work/one"),
        "a held session keeps its follow"
    );
}

#[test]
fn a_follow_of_a_session_nobody_holds_is_said_once_and_its_request_deleted() {
    let tmp = TempDir::new("gone");
    let fake = Fake::at("/work/one");
    fake.holds(vec![live("s-live")]);
    // The R400 shape: an id the bridge no longer holds at all, kept by a pane from earlier.
    follow(&tmp.0, "/work/one", "s-dead-hours-ago");
    let polls = Polls::new();

    let first = polls.publish(&fake, &tmp.0, 1);
    assert_eq!(first["unfollowed"], "s-dead-hours-ago");
    assert!(first.get("transcript").is_none());
    assert_eq!(
        fake.asks_about("s-dead-hours-ago"),
        0,
        "a session nobody holds was asked for something: {:?}",
        fake.asked()
    );
    assert!(
        !follow_exists(&tmp.0, "/work/one"),
        "the request outlived the session, which is the flood coming back"
    );

    let second = polls.publish(&fake, &tmp.0, 2);
    assert!(
        second.get("unfollowed").is_none(),
        "the same ending was said twice: {second}"
    );
    assert_eq!(fake.asks_about("s-dead-hours-ago"), 0);
}

#[test]
fn a_follow_of_a_closed_session_is_said_once_and_its_request_deleted() {
    let tmp = TempDir::new("closed-follow");
    let fake = Fake::at("/work/one");
    // Still on the list - the pane shows what finished - with its connection gone.
    fake.holds(vec![live("s-live"), closed("s-done")]);
    follow(&tmp.0, "/work/one", "s-done");
    let polls = Polls::new();

    let first = polls.publish(&fake, &tmp.0, 1);
    assert_eq!(first["unfollowed"], "s-done");
    assert!(first.get("transcript").is_none());
    assert_eq!(
        fake.asks_about("s-done"),
        0,
        "a closed session was asked for its transcript: {:?}",
        fake.asked()
    );
    assert!(!follow_exists(&tmp.0, "/work/one"));

    let second = polls.publish(&fake, &tmp.0, 2);
    assert!(second.get("unfollowed").is_none(), "said twice: {second}");
    assert_eq!(fake.asks_about("s-done"), 0);
}

#[test]
fn a_follow_written_again_after_its_session_was_gone_is_honoured_again() {
    let tmp = TempDir::new("again");
    let fake = Fake::at("/work/one");
    fake.holds(vec![live("s-live")]);
    follow(&tmp.0, "/work/one", "s-live");
    let polls = Polls::new();
    polls.publish(&fake, &tmp.0, 1);

    // The session ends and the bridge stops holding it: the request goes with the word.
    fake.holds(vec![]);
    let gone = polls.publish(&fake, &tmp.0, 2);
    assert_eq!(gone["unfollowed"], "s-live");

    // A person follows it again after it is held again - a real request, and answered as one.
    fake.holds(vec![live("s-live")]);
    follow(&tmp.0, "/work/one", "s-live");
    let again = polls.publish(&fake, &tmp.0, 3);
    assert!(
        again["transcript"].is_object(),
        "a follow made again was refused: {again}"
    );
    assert!(again.get("unfollowed").is_none());
}

#[test]
fn a_follow_that_names_another_folder_is_left_for_that_folder() {
    let tmp = TempDir::new("other");
    let fake = Fake::at("/work/one");
    fake.holds(vec![live("s-live")]);
    // Another bridge's pane, in the same directory: not this board's business, and not deleted.
    follow(&tmp.0, "/work/two", "s-live");

    let board = Polls::new().publish(&fake, &tmp.0, 1);
    assert!(
        board.get("transcript").is_none(),
        "another folder's follow was read: {board}"
    );
    assert!(board.get("unfollowed").is_none());
    assert!(
        follow_exists(&tmp.0, "/work/two"),
        "another folder's request was deleted"
    );
    assert_eq!(fake.asks_about("s-live"), 1, "{:?}", fake.asked());
}

#[test]
fn the_publisher_writes_and_stops_when_the_client_goes() {
    let tmp = TempDir::new("serve");
    let fake = Fake::at("/work/one");
    fake.holds(vec![live("s-live")]);
    let polls = Polls::new();
    let done = AtomicBool::new(false);
    let at = tmp.0.clone();
    let (tx, rx) = mpsc::channel();

    std::thread::scope(|scope| {
        // Not a `move` closure: a `move` closure that derefs a `PathBuf` to a `Path` takes the
        // `PathBuf` itself, and this side still reads the file and sets `done`.
        scope.spawn(|| {
            serve(&polls, &fake, &at, &done);
            let _ = tx.send(());
        });
        // The first fold is immediate, so a pane that reads the file a moment after the bridge
        // started has an answer without waiting out a whole tick.
        let file = board_file(&at, Path::new("/work/one"));
        let until = Instant::now() + Duration::from_secs(5);
        let board = loop {
            if let Ok(text) = std::fs::read_to_string(&file)
                && let Ok(board) = serde_json::from_str::<Value>(&text)
            {
                break board;
            }
            assert!(
                Instant::now() < until,
                "the publisher wrote no board in 5 s"
            );
            std::thread::sleep(Duration::from_millis(20));
        };
        assert_eq!(board["sessions"][0]["session"], "s-live");

        done.store(true, Ordering::SeqCst);
        rx.recv_timeout(Duration::from_secs(2))
            .expect("the publisher ends within a step of `done`, not a tick later");
    });
}

#[test]
fn a_folder_names_its_board_by_a_rule_a_reader_needs_not_reproduce() {
    assert_eq!(
        slug(Path::new("/home/dead/Projects/letibot")),
        "-home-dead-Projects-letibot"
    );
    // A trailing separator does not make a different name for the same folder.
    assert_eq!(
        slug(Path::new("/home/dead/Projects/letibot/")),
        slug(Path::new("/home/dead/Projects/letibot"))
    );
    let dir = Path::new("/run/panes");
    assert_eq!(
        board_file(dir, Path::new("/work/one")),
        PathBuf::from("/run/panes/-work-one.board.json")
    );
    assert_eq!(
        follow_file(dir, Path::new("/work/one")),
        PathBuf::from("/run/panes/-work-one.follow.json")
    );
    // A pane finds its follow's name by swapping the suffix of the board file it already found.
    assert_eq!(
        follow_file_name(Path::new("/work/one")),
        board_file_name(Path::new("/work/one")).replace(BOARD_SUFFIX, FOLLOW_SUFFIX)
    );
}

/// A bridge whose transcript rows are a fixed list, served from a cursor the way the daemon does.
struct Scripted {
    cwd: PathBuf,
    held: Vec<Value>,
    rows: Vec<Value>,
}

impl Scripted {
    fn at(cwd: &str, rows: Vec<Value>) -> Scripted {
        Scripted {
            cwd: PathBuf::from(cwd),
            held: vec![live("s-live")],
            rows,
        }
    }
}

impl Read for Scripted {
    fn cwd(&self) -> PathBuf {
        self.cwd.clone()
    }

    fn held(&self) -> Vec<Value> {
        self.held.clone()
    }

    fn status(&self, session: &str) -> Option<Value> {
        self.held
            .iter()
            .any(|r| r["session"].as_str() == Some(session) && !is_closed(r))
            .then(|| json!({"state": "running", "todos": [], "spent": {"cost_usd": 0.0}}))
    }

    fn transcript(&self, session: &str, since: u64, limit: u64) -> Option<Value> {
        let open = self
            .held
            .iter()
            .any(|r| r["session"].as_str() == Some(session) && !is_closed(r));
        if !open {
            return None;
        }
        let mut rows = Vec::new();
        let mut at = since;
        while rows.len() < limit as usize && (at as usize) < self.rows.len() {
            let mut row = self.rows[at as usize].clone();
            row["i"] = json!(at);
            rows.push(row);
            at += 1;
        }
        Some(json!({
            "rows": rows,
            "next": at,
            "rows_total": self.rows.len() as u64,
            "cap": 8000,
            "reasoning": true,
        }))
    }

    fn todos(&self) -> Value {
        json!({"rows": []})
    }
}

fn user_row(text: &str) -> Value {
    json!({"kind": "user", "text": text})
}

fn assistant_row(text: &str, calls: Vec<Value>) -> Value {
    json!({"kind": "assistant", "text": text, "calls": calls})
}

fn call_row(id: &str, name: &str, arguments: &str) -> Value {
    json!({"id": id, "name": name, "arguments": arguments})
}

fn result_row(call: &str, name: &str, outcome: &str) -> Value {
    json!({"kind": "tool_result", "call": call, "name": name, "outcome": outcome, "payload": ""})
}

fn reasoning_row(text: &str) -> Value {
    json!({"kind": "reasoning", "text": text})
}

#[test]
fn the_conversation_does_not_duplicate_across_two_refreshes() {
    let tmp = TempDir::new("conv-dup");
    let rows = vec![
        user_row("please check"),
        assistant_row("", vec![call_row("c1", "read", r#"{"path":"a.rs"}"#)]),
        result_row("c1", "read", "ok"),
    ];
    let src = Scripted::at("/work/one", rows);
    follow(&tmp.0, "/work/one", "s-live");
    let polls = Polls::new();

    let first = polls.publish(&src, &tmp.0, 1);
    let second = polls.publish(&src, &tmp.0, 2);
    let a = first["conversation"].clone();
    let b = second["conversation"].clone();
    assert_eq!(
        a, b,
        "a refresh that read no new rows re-emitted the conversation"
    );
    let entries = a.as_array().unwrap();
    assert_eq!(entries.len(), 2, "{a}");
    assert_eq!(entries[0]["kind"], "user");
    assert_eq!(entries[1]["kind"], "tools");
    assert_eq!(
        entries.iter().filter(|e| e["kind"] == "user").count(),
        1,
        "a prompt was duplicated: {a}"
    );
}

#[test]
fn a_tool_run_folds_into_one_summary_with_commands_not_json() {
    let tmp = TempDir::new("conv-fold");
    // Longer than the transcript's 8000-character cut, so the row arrives as half a JSON object.
    let long_command = format!(
        r#"{{"command":"python3 - <<'PY'\np='propose.py'\n{}"#,
        "x".repeat(9000)
    );
    let rows = vec![
        user_row("check the files"),
        assistant_row(
            "",
            vec![
                call_row(
                    "c1",
                    "bash",
                    r#"{"command":"sed -n '1,120p' crates/tools/src/builtins/mod.rs | tail -5"}"#,
                ),
                call_row("c2", "bash", &long_command),
                call_row("c3", "bash", r#"{"command":"ls -la"}"#),
                call_row("c4", "bash", r#"{"command":"git status"}"#),
                call_row(
                    "c5",
                    "read",
                    r#"{"path":"/home/dead/notes/room-tool-schema.md"}"#,
                ),
                call_row(
                    "c6",
                    "read",
                    r#"{"path":"crates/tools/src/builtins/mod.rs"}"#,
                ),
            ],
        ),
        reasoning_row(&"thought line\n".repeat(12)),
        result_row("c1", "bash", "ok"),
        result_row("c2", "bash", "ok"),
        result_row("c3", "bash", "ok"),
        result_row("c4", "bash", "ok"),
        result_row("c5", "read", "ok"),
        result_row("c6", "read", "ok"),
    ];
    let src = Scripted::at("/work/one", rows);
    follow(&tmp.0, "/work/one", "s-live");
    let board = Polls::new().publish(&src, &tmp.0, 1);
    let conv = board["conversation"].as_array().unwrap();
    assert_eq!(conv.len(), 2, "{board}");
    let run = &conv[1];
    assert_eq!(run["kind"], "tools");
    assert_eq!(run["calls"], 6);
    assert_eq!(run["thinking"], 12);
    let by = run["by"].as_array().unwrap();
    assert_eq!(
        by.iter().find(|x| x["name"] == "bash").unwrap()["n"],
        4,
        "{by:?}"
    );
    assert_eq!(
        by.iter().find(|x| x["name"] == "read").unwrap()["n"],
        2,
        "{by:?}"
    );
    let items = run["items"].as_array().unwrap();
    assert_eq!(items.len(), 6);
    for item in items {
        let arg = item["arg"].as_str().unwrap();
        assert!(!arg.contains("{\"command\""), "raw JSON leaked: {arg}");
        assert!(!arg.starts_with('{'), "raw JSON leaked: {arg}");
    }
    let bash: Vec<&str> = items
        .iter()
        .filter(|i| i["name"] == "bash")
        .map(|i| i["arg"].as_str().unwrap())
        .collect();
    assert!(bash[0].starts_with("sed -n '1,120p'"), "{bash:?}");
    assert!(bash[1].starts_with("python3 - <<'PY'"), "{bash:?}");
    assert!(bash[2].contains("ls -la"), "{bash:?}");
}

#[test]
fn user_and_assistant_rows_keep_their_order() {
    let tmp = TempDir::new("conv-order");
    let rows = vec![
        user_row("  first  "),
        assistant_row(
            "  answer one  ",
            vec![call_row("c1", "read", r#"{"path":"a.rs"}"#)],
        ),
        result_row("c1", "read", "ok"),
        reasoning_row("thinking"),
        assistant_row("answer two", vec![]),
        user_row("second"),
        assistant_row("done", vec![]),
    ];
    let src = Scripted::at("/work/one", rows);
    follow(&tmp.0, "/work/one", "s-live");
    let board = Polls::new().publish(&src, &tmp.0, 1);
    let conv = board["conversation"].as_array().unwrap();
    let shape: Vec<(&str, &str)> = conv
        .iter()
        .map(|e| {
            (
                e["kind"].as_str().unwrap(),
                e["text"].as_str().unwrap_or_default(),
            )
        })
        .collect();
    assert_eq!(
        shape,
        vec![
            ("user", "first"),
            ("assistant", "answer one"),
            ("tools", ""),
            ("assistant", "answer two"),
            ("user", "second"),
            ("assistant", "done"),
        ]
    );
}

#[test]
fn only_the_newest_tool_run_is_live() {
    let tmp = TempDir::new("conv-live");
    let mut rows = vec![user_row("go")];
    for i in 0..11 {
        rows.push(assistant_row(
            "",
            vec![call_row(
                &format!("c{i}"),
                "bash",
                r#"{"command":"echo hi"}"#,
            )],
        ));
    }
    rows.push(assistant_row("done", vec![]));
    let src = Scripted::at("/work/one", rows);
    follow(&tmp.0, "/work/one", "s-live");
    let polls = Polls::new();

    let first = polls.publish(&src, &tmp.0, 1);
    let conv = first["conversation"].as_array().unwrap();
    assert_eq!(conv.last().unwrap()["kind"], "tools");
    assert_eq!(conv.last().unwrap()["live"], json!(true));

    let second = polls.publish(&src, &tmp.0, 2);
    let conv = second["conversation"].as_array().unwrap();
    assert_eq!(conv.last().unwrap()["kind"], "assistant");
    assert!(
        conv.iter().all(|e| e.get("live").is_none()),
        "an older tool run stayed live: {conv:?}"
    );
    assert_eq!(
        conv.iter().find(|e| e["kind"] == "tools").unwrap()["calls"],
        11
    );
}

#[test]
fn bash_arguments_show_the_command_never_the_json_wrapper() {
    assert_eq!(
        conversation::short_arg(r#"{"command":"sed -n '1,120p' src/main.rs"}"#),
        "sed -n '1,120p' src/main.rs"
    );
    assert_eq!(
        conversation::short_arg(r#"{"path":"/home/dead/notes/a.md"}"#),
        "/home/dead/notes/a.md"
    );
    let cut = format!(
        r#"{{"command":"python3 - <<'PY'\np='x'\n{}"#,
        "z".repeat(9000)
    );
    let arg = conversation::short_arg(&cut);
    assert!(arg.starts_with("python3 - <<'PY'"), "{arg}");
    assert!(!arg.contains("{\"command\""), "{arg}");
    assert_eq!(conversation::thinking_lines(&"line\n".repeat(12)), 12);
    assert_eq!(conversation::thinking_lines(&"x".repeat(81)), 2);
}
