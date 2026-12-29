//! A session on Claude Code is ONE seat in the rooms: a DM to its session id and a DM to the room
//! name its Claude Code had are both delivered by letibot as turns, and the answer the model writes
//! through the plugin's `room_dm` (the bridge inside `claude -p`) is authored by the session itself.
//!
//! `claude` is a fake on PATH that speaks stream-json and calls the real `letibot-mcp` over stdio
//! when a line asks it to; nothing reaches a model.

#[path = "support/world.rs"]
mod world;

use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use letibot_bridge::tools::{self, Bridge};
use letibot_room::client::Client;
use letibot_room::server::Server;
use letibot_room::{Event, Message, Request, Response, Room, Seat, Speaker, room_name};
use serde_json::json;
use world::World;

const FAKE: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../harnessd/src/claude_engine/fixtures/fake-claude"
);

fn until(what: &str, mut ok: impl FnMut() -> Option<String>) {
    let deadline = Instant::now() + Duration::from_secs(90);
    loop {
        let Some(last) = ok() else { return };
        assert!(Instant::now() < deadline, "{what}; last: {last}");
        std::thread::sleep(Duration::from_millis(200));
    }
}

fn read(p: &Path) -> String {
    std::fs::read_to_string(p).unwrap_or_default()
}

fn dm(tester: &Client, to: &str, text: &str) {
    match tester.request(&Request::Dm {
        id: format!("t-{text}"),
        to: to.to_string(),
        text: text.to_string(),
        thread: None,
        attachments: Vec::new(),
    }) {
        Ok(Response::Said { .. }) => {}
        other => panic!("the dm to `{to}` was not taken: {other:?}"),
    }
}

#[test]
fn a_claude_session_is_one_seat_reached_by_id_and_by_name() {
    // The fake claude runs letibot-mcp from the daemon's env: no door of the running session.
    letibot_testenv::isolate();
    let bin = std::env::temp_dir().join(format!("claude-rooms-bin-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&bin);
    std::fs::create_dir_all(&bin).expect("the fake's directory");
    letibot_tools::testing::copy_exec(&bin.join("claude"), std::path::Path::new(FAKE));
    let path = std::env::var_os("PATH").unwrap_or_default();
    let mut dirs = vec![bin.clone()];
    dirs.extend(std::env::split_paths(&path));
    let room_dir = std::env::temp_dir().join(format!("claude-rooms-room-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&room_dir);
    std::fs::create_dir_all(&room_dir).expect("the room's directory");
    let socket = room_dir.join("room.sock");
    let server = Server::serve(&socket, Room::new()).expect("a coordinator");
    server.with_seat_host("lab2x1");
    // SAFETY: one test in this binary, before the world, the daemon or the bridge reads them.
    unsafe {
        std::env::set_var("PATH", std::env::join_paths(dirs).expect("a PATH"));
        std::env::set_var("LETIBOT_ROOM_SOCKET", &socket);
        std::env::set_var("FAKE_CLAUDE_MCP", env!("CARGO_BIN_EXE_letibot-mcp"));
        std::env::set_var("FAKE_CLAUDE_REPLY_TO", "cc@tester");
        std::env::remove_var("LETIBOT_ROOM_NAME");
        std::env::remove_var("CLAUDE_CODE_SESSION_ID");
    }

    let world = World::start_held_with("claude-rooms", |cfg| {
        cfg.room_link = true;
        cfg.claude_room_name = Some("fake-handover@lab2x1".into());
    });
    let heard: Arc<Mutex<Vec<Message>>> = Arc::default();
    let tester = Client::connect_as(
        server.path(),
        Speaker::top_level("cc@tester"),
        // The session's own project room: a dm across projects would wait on consent.
        room_name(
            &server.name(),
            &letibot_bridge::rooms::project_of(Path::new(&world.worktree())),
        ),
        Seat::External,
        Arc::new(|_: &Event| {}),
    )
    .expect("the tester's seat");
    {
        let heard = heard.clone();
        tester.on_chat(Arc::new(move |m: &Message, _| {
            heard.lock().unwrap().push(m.clone());
        }));
    }

    let bridge = Bridge::new();
    let started = tools::call(
        &bridge,
        "leticode_start",
        &json!({
            "worktree": world.worktree(),
            "brief": "BRIEF-MARKER",
            "model": "claude",
            "mode": "allow-all",
            "vm": false,
        }),
    )
    .expect("the session starts on Claude Code");
    let session = started["session"].as_str().expect("an id").to_string();
    let answered = |n: usize| {
        let bin = bin.clone();
        move || {
            let got = read(&bin.join("stdin")).lines().count();
            (got < n).then(|| format!("{got} lines on claude's stdin"))
        }
    };
    until("the brief reaches claude", answered(1));

    // By the session's id: the daemon's delivery opens a turn, and the model's `room_dm` answers.
    dm(
        &tester,
        &format!("lab2x1/{session}"),
        "FAKE-ROOM-REPLY by-id",
    );
    until("the dm by id reaches claude as a turn", || {
        let stdin = read(&bin.join("stdin"));
        (!stdin.contains("by-id")).then_some(stdin)
    });
    // By the name its Claude Code had: the same seat.
    dm(&tester, "fake-handover@lab2x1", "FAKE-ROOM-REPLY by-name");
    until("the dm by name reaches claude as a turn", || {
        let stdin = read(&bin.join("stdin"));
        (!stdin.contains("by-name")).then_some(stdin)
    });
    until("both answers land in the room", || {
        let n = heard
            .lock()
            .unwrap()
            .iter()
            .filter(|m| m.text.contains("FAKE-ANSWERED-IN-ROOM"))
            .count();
        (n < 2).then(|| {
            format!(
                "{n} answers; mcp: {} {}",
                read(&bin.join("mcp.err")),
                std::fs::read_dir(&bin)
                    .map(|d| d
                        .filter_map(|e| e.ok())
                        .filter(|e| e.file_name().to_string_lossy().starts_with("mcp."))
                        .map(|e| read(&e.path()))
                        .collect::<Vec<_>>()
                        .join(" | "))
                    .unwrap_or_default()
            )
        })
    });
    for m in heard
        .lock()
        .unwrap()
        .iter()
        .filter(|m| m.text.contains("FAKE-ANSWERED-IN-ROOM"))
    {
        // Authored by the session's seat, drawn by the label that seat holds.
        assert_eq!(
            m.kind,
            Seat::Session,
            "the answer is the session's own: {m:?}"
        );
        assert_eq!(m.author, "fake-handover@lab2x1", "{m:?}");
    }

    // One seat: the session's row, and no Claude Code seat beside it.
    let rows = match tester.request(&Request::Who { all: true }) {
        Ok(Response::Who { rows, .. }) => rows,
        other => panic!("{other:?}"),
    };
    let mine: Vec<_> = rows
        .iter()
        .filter(|p| p.id == session || p.seat_id.ends_with(&format!("/{session}")))
        .collect();
    assert_eq!(mine.len(), 1, "one row for the session: {rows:?}");
    assert!(
        mine[0].name.starts_with("fake-handover"),
        "drawn by its room name: {rows:?}"
    );
    let bridges: Vec<_> = rows
        .iter()
        .filter(|p| p.seat_id.contains("/cc-") || (p.kind == Seat::External && p.id != "cc@tester"))
        .collect();
    assert!(bridges.is_empty(), "no second seat: {rows:?}");
    assert_eq!(read(&bin.join("argv")).lines().count(), 1, "one process");

    tools::call(&bridge, "leticode_stop", &json!({"session": session})).expect("stopped");
    let _ = std::fs::remove_dir_all(&bin);
    let _ = std::fs::remove_dir_all(&room_dir);
}
