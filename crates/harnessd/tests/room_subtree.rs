//! A session a Claude/MCP seat started lives in that seat's SUBTREE room: it lists the room, says
//! into it, and addresses its siblings by name; a session from another seat is in another room; a
//! subagent of one of them is a member and speaks through its parent; and the room ends with its
//! last member. The fixture is the tree's own in-process `Server` - no coordinator is started.
//!
//! The room's socket is one process-wide setting, so each test takes the one lease over it and names
//! its own: a test that leaves a session behind would otherwise be linking into a neighbour's room.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use letibot_harnessd::config::Config;
use letibot_harnessd::harness::Parts;
use letibot_harnessd::room as daemon_room;
use letibot_harnessd::{Harness, Sessions};
use letibot_room::client::Client;
use letibot_room::{
    Event, OPERATOR, Presence, Request, Response, Room, Seat, Server, Speaker, project_room,
    subtree_key,
};
use letibot_sessionlog::registry::Registry;
use letibot_tools::{NullToolSink, ToolResult};
use letibot_transcript::{ToolCall, ToolOutcome};

mod support;

use support::wait::wait_until;

/// The Claude seat two of the sessions below were started from - the local half of a bridge's seat
/// id, which is what a session's `parent_session_id` carries.
const SEAT: &str = "cc-7a1c4d2e";
/// A second Claude seat, whose sessions are in a room of their own.
const OTHER_SEAT: &str = "cc-0b9e5f31";

/// The one lease over the process-wide room socket. Held for a whole test, so the sessions it leaves
/// behind cannot open a connection in the next test's room.
fn the_room_socket() -> MutexGuard<'static, ()> {
    static LOCK: Mutex<()> = Mutex::new(());
    LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

fn a_socket(tag: &str) -> PathBuf {
    let dir =
        std::env::temp_dir().join(format!("letibot-room-subtree-{}-{tag}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("a directory of this test's own");
    dir.join("room.sock")
}

fn point_the_box_at(socket: &Path) {
    // SAFETY: the caller holds `the_room_socket`, so no other test in this binary is opening a
    // session while this variable names this path.
    unsafe { std::env::set_var(daemon_room::SOCKET_ENV, socket) };
}

/// One session, in a daemon's own registry shape: its entry is created with its parent edge before
/// the harness opens, exactly as the daemon's worker does it.
fn open(
    parts: &Parts,
    registry: &Arc<Registry>,
    dir: &Path,
    id: &str,
    title: &str,
    parent: Option<&str>,
) -> Harness {
    let workspace = dir.join("project");
    std::fs::create_dir_all(&workspace).expect("a workspace");
    let mut cfg = Config::for_this_box(&workspace);
    cfg.session_id = id.to_string();
    cfg.parent_session_id = parent.map(str::to_string);
    cfg.vocab_gguf = None;
    cfg.model = "local".to_string();
    cfg.room_link = true;
    let hub = registry
        .create_under(
            id,
            title,
            Sessions::wiring(&cfg),
            parent.map(str::to_string),
        )
        .expect("the session's entry");
    Harness::open_with_registry(parts, cfg, hub, None, None, registry.clone())
        .expect("the session opens")
}

fn room(h: &Harness, arguments: serde_json::Value) -> ToolResult {
    let call = ToolCall {
        id: format!("call_room_{arguments}"),
        name: "room".into(),
        arguments: arguments.to_string(),
    };
    let mut sink = NullToolSink;
    h.runtime_handle().invoke("t1", &call, &mut sink)
}

/// The operator's seat: the one connection that may read any room's roster.
fn operator(server: &Server) -> Client {
    Client::connect_as(
        server.path(),
        Speaker::top_level(OPERATOR),
        String::new(),
        Seat::Operator,
        Arc::new(|_: &Event| {}),
    )
    .expect("the operator connects")
}

fn rooms_of(op: &Client) -> Vec<String> {
    match op.request(&Request::Rooms).expect("rooms") {
        Response::Rooms { rows } => rows.into_iter().map(|r| r.id).collect(),
        other => panic!("{other:?}"),
    }
}

fn roster_of(op: &Client, room: &str) -> Vec<Presence> {
    match op
        .request(&Request::Roster {
            room: room.to_string(),
        })
        .expect("a roster")
    {
        Response::Roster { rows, .. } => rows,
        other => panic!("{other:?}"),
    }
}

/// The SESSIONS in a room, by id: the operator's own row is in every roster it reads, and a wide
/// seat is not a member of the room it is looking at.
fn sessions_in(op: &Client, room: &str) -> Vec<String> {
    roster_of(op, room)
        .into_iter()
        .filter(|p| p.id.starts_with("s-"))
        .map(|p| p.id)
        .collect()
}

#[test]
fn a_seat_started_session_lists_its_subtree_room_and_says_into_it() {
    let _sole = the_room_socket();
    let socket = a_socket("lists");
    point_the_box_at(&socket);
    let server = Server::serve(&socket, Room::new()).expect("a room on this test's socket");
    let dir = socket.parent().expect("the socket's directory");
    let parts =
        Parts::load(&Config::for_this_box(dir.join("project"))).expect("the byte vocabulary");
    let registry = Registry::new();
    let a = open(&parts, &registry, dir, "s-alpha", "alpha", Some(SEAT));
    let b = open(&parts, &registry, dir, "s-beta", "beta", Some(SEAT));
    let key = subtree_key(SEAT);
    let mine = project_room(&key);

    // The room it is in is the SEAT's subtree, and its `rooms` lists that one beside the host room.
    let listed = room(&a, serde_json::json!({"verb": "rooms"}));
    assert_eq!(listed.outcome, ToolOutcome::Ok, "{listed:?}");
    let text = listed.render();
    assert!(text.contains(&mine), "the subtree room: {text}");
    assert_eq!(
        text.lines()
            .filter(|l| l.contains("project/"))
            .map(|l| l.split_whitespace().next().unwrap_or(""))
            .collect::<Vec<_>>(),
        vec![mine.as_str()],
        "it is in exactly one project room: {text}"
    );

    // Both siblings are members and both are addressable by the name their title gives them.
    let op = operator(&server);
    assert_eq!(sessions_in(&op, &mine), vec!["s-alpha", "s-beta"]);

    let said = room(
        &a,
        serde_json::json!({"verb": "say", "text": "@beta the build is green here"}),
    );
    assert_eq!(said.outcome, ToolOutcome::Ok, "{said:?}");
    let read = match b
        .room_link()
        .expect("B's link")
        .call("read", &serde_json::json!({}))
    {
        Ok(text) => text,
        Err(why) => panic!("B's read of the room: {why}"),
    };
    assert!(read.contains("the build is green here"), "{read}");

    // And the other way round, from the sibling that was addressed by name.
    let said = room(
        &b,
        serde_json::json!({"verb": "say", "text": "@alpha then land it"}),
    );
    assert_eq!(said.outcome, ToolOutcome::Ok, "{said:?}");
    let read = match a
        .room_link()
        .expect("A's link")
        .call("read", &serde_json::json!({}))
    {
        Ok(text) => text,
        Err(why) => panic!("A's read of the room: {why}"),
    };
    assert!(read.contains("then land it"), "{read}");

    // A `to` is a dm, not the room: it crosses to the sibling alone and is filed under `dm`.
    let said = a.room_link().expect("A's link").call(
        "say",
        &serde_json::json!({"text": "just you", "to": "beta"}),
    );
    assert!(said.is_ok(), "a dm to a sibling by name: {said:?}");

    // The room ends with its last member: both links go, and the room goes with them.
    drop(a);
    assert!(
        wait_until(Duration::from_secs(10), || {
            !sessions_in(&op, &mine).iter().any(|id| id == "s-alpha")
        }),
        "the first member is off the roster: {:?}",
        sessions_in(&op, &mine)
    );
    drop(b);
    assert!(
        wait_until(Duration::from_secs(10), || {
            !server.projects().contains(&key)
        }),
        "the room ended with its last member: {:?}",
        server.projects()
    );
    assert!(
        !rooms_of(&op).contains(&mine),
        "the operator's list lost the room: {:?}",
        rooms_of(&op)
    );
    server.stop();
}

#[test]
fn a_session_from_another_seat_is_in_another_room() {
    let _sole = the_room_socket();
    let socket = a_socket("another");
    point_the_box_at(&socket);
    let server = Server::serve(&socket, Room::new()).expect("a room on this test's socket");
    let dir = socket.parent().expect("the socket's directory");
    let parts =
        Parts::load(&Config::for_this_box(dir.join("project"))).expect("the byte vocabulary");
    let registry = Registry::new();
    let mine = open(&parts, &registry, dir, "s-mine", "mine", Some(SEAT));
    let theirs = open(
        &parts,
        &registry,
        dir,
        "s-theirs",
        "theirs",
        Some(OTHER_SEAT),
    );
    let (my_room, their_room) = (
        project_room(&subtree_key(SEAT)),
        project_room(&subtree_key(OTHER_SEAT)),
    );
    assert_ne!(my_room, their_room, "two seats are two rooms");

    let op = operator(&server);
    assert_eq!(
        sessions_in(&op, &my_room),
        vec!["s-mine"],
        "one seat's room holds that seat's sessions"
    );
    assert_eq!(sessions_in(&op, &their_room), vec!["s-theirs"]);

    // A name from the other room is not one this room answers, and the refusal says so.
    let said = room(
        &mine,
        serde_json::json!({"verb": "say", "text": "over the wall", "to": "theirs"}),
    );
    assert_ne!(said.outcome, ToolOutcome::Ok, "{said:?}");

    drop(mine);
    drop(theirs);
    server.stop();
}

#[test]
fn a_subagent_of_a_subtree_session_is_a_member_and_speaks_through_its_parent() {
    let _sole = the_room_socket();
    let socket = a_socket("subagent");
    point_the_box_at(&socket);
    let server = Server::serve(&socket, Room::new()).expect("a room on this test's socket");
    let dir = socket.parent().expect("the socket's directory");
    let parts =
        Parts::load(&Config::for_this_box(dir.join("project"))).expect("the byte vocabulary");
    let registry = Registry::new();
    let parent = open(&parts, &registry, dir, "s-alpha", "alpha", Some(SEAT));
    // A `task` child: its parent is a SESSION, so nothing holds it and it joins no room of its own.
    let child = open(
        &parts,
        &registry,
        dir,
        "s-alpha-sub-1",
        "sub",
        Some("s-alpha"),
    );
    assert!(
        child.room_link().is_none(),
        "a subagent has no room of its own"
    );
    let mine = project_room(&subtree_key(SEAT));

    // It IS in the tree its parent's daemon pushes - the tree is the tree, and a child of a member
    // is a `sub` row in it, exactly as it is in a project's room - and it is not an addressee: the
    // room's roster draws the top-level rows, and a name resolves among those. The tree arrives on
    // the link's own second, so the child is waited for.
    wait_until(Duration::from_secs(5), || {
        server
            .members_of(&subtree_key(SEAT))
            .iter()
            .any(|m| m.session == "s-alpha-sub-1")
    });
    let tree = server.members_of(&subtree_key(SEAT));
    let child_row = tree
        .iter()
        .find(|m| m.session == "s-alpha-sub-1")
        .unwrap_or_else(|| panic!("a child of a member is in the tree: {tree:?}"));
    assert_eq!(child_row.group, letibot_room::Group::Sub, "{child_row:?}");
    let op = operator(&server);
    assert!(
        !sessions_in(&op, &mine)
            .iter()
            .any(|id| id == "s-alpha-sub-1")
    );
    let said = room(
        &parent,
        serde_json::json!({"verb": "say", "text": "ask the child", "to": "sub"}),
    );
    assert_ne!(
        said.outcome,
        ToolOutcome::Ok,
        "a subagent is no addressee: {said:?}"
    );

    // And its own refusal says the true thing: it speaks through the session that started it, and
    // the coordinator - which is up - is not blamed.
    let said = room(&child, serde_json::json!({"verb": "rooms"}));
    assert!(
        matches!(said.outcome, ToolOutcome::Failed { .. }),
        "{said:?}"
    );
    let text = said.render();
    assert!(
        text.contains("subagent of `s-alpha`"),
        "the sentence names its parent: {text}"
    );
    assert!(
        !text.contains("coordinator is a daemon of its own"),
        "and does not blame a coordinator that is running: {text}"
    );

    drop(child);
    drop(parent);
    server.stop();
}

#[test]
fn a_session_with_no_room_names_the_room_it_would_have_had() {
    let _sole = the_room_socket();
    let socket = a_socket("waiting");
    point_the_box_at(&socket);
    // Opened BEFORE the coordinator: the socket is not there, so the room's pass has nothing to
    // reach - and the refusal has to say which room that is rather than that the coordinator is
    // down for an unknown reason.
    let dir = socket.parent().expect("the socket's directory");
    let parts =
        Parts::load(&Config::for_this_box(dir.join("project"))).expect("the byte vocabulary");
    let registry = Registry::new();
    let h = open(&parts, &registry, dir, "s-waiting", "waiting", Some(SEAT));
    let said = room(&h, serde_json::json!({"verb": "rooms"}));
    assert!(
        matches!(said.outcome, ToolOutcome::Failed { .. }),
        "{said:?}"
    );
    let text = said.render();
    assert!(text.contains("this session has no room"), "{text}");
    assert!(
        text.contains(&project_room(&subtree_key(SEAT))),
        "it names the room it belongs in: {text}"
    );
    assert!(
        text.contains("coordinator"),
        "and why it has none yet: {text}"
    );
    drop(h);
    // And once the coordinator is up, the same session links by itself - the sentence was about the
    // coordinator and nothing else.
    let server = Server::serve(&socket, Room::new()).expect("a room on this test's socket");
    let again = open(
        &parts,
        &registry,
        dir,
        "s-waiting-2",
        "waiting-2",
        Some(SEAT),
    );
    let listed = room(&again, serde_json::json!({"verb": "rooms"}));
    assert_eq!(listed.outcome, ToolOutcome::Ok, "{listed:?}");
    drop(again);
    server.stop();
}
