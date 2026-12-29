//! A package - a session a Claude Code seat started over MCP (`--parent-seat`), and the tree it is
//! the top of - is in its PROJECT's room and nowhere else: its seat hears it there, its siblings and
//! the operator do too, the host room is refused by name, and a package that is in no project has no
//! room at all and says why. The fixture is the tree's own in-process `Server` - no coordinator.
//!
//! The room's socket is one process-wide setting, so each test takes the one lease over it and names
//! its own: a test that leaves a session behind would otherwise be linking into a neighbour's room.

use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use letibot_harnessd::config::Config;
use letibot_harnessd::harness::Parts;
use letibot_harnessd::room as daemon_room;
use letibot_harnessd::{Harness, Sessions};
use letibot_room::client::Client;
use letibot_room::{
    DM_ROOM, Event, HOST_ROOM, Message, OPERATOR, Presence, Request, Response, Room, Seat, Server,
    Speaker, project_key, project_room,
};
use letibot_sessionlog::registry::Registry;
use letibot_tools::{NullToolSink, ToolResult};
use letibot_transcript::{ToolCall, ToolOutcome};

mod support;

use support::wait::wait_until;

/// The Claude seat a package hangs from: a bridge's seat id, which is what `--parent-seat` carries.
const SEAT: &str = "lab2x1/cc-7a1c4d2e";
/// The handle that seat speaks as, and the name a member of the room addresses it by.
const SEAT_HANDLE: &str = "cc@alpha";

/// The one lease over the process-wide room socket. Held for a whole test, so the sessions it leaves
/// behind cannot open a connection in the next test's room.
fn the_room_socket() -> MutexGuard<'static, ()> {
    static LOCK: Mutex<()> = Mutex::new(());
    LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

fn a_socket(tag: &str) -> PathBuf {
    let dir =
        std::env::temp_dir().join(format!("letibot-room-package-{}-{tag}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("a directory of this test's own");
    dir.join("room.sock")
}

fn point_the_box_at(socket: &Path) {
    // SAFETY: the caller holds `the_room_socket`, so no other test in this binary is opening a
    // session while this variable names this path.
    unsafe { std::env::set_var(daemon_room::SOCKET_ENV, socket) };
}

/// The project room a fixture's workspace keys - the one room every session below is in. This is the
/// SHORT name a `rooms` answer prints; a connection's `Hello` carries `<host key>/<project key>`,
/// which is what [`wire_room`] makes.
fn room_of(workspace: &Path) -> String {
    project_room(&workspace_key(workspace))
}

fn workspace_key(workspace: &Path) -> String {
    project_key(&workspace.display().to_string())
}

/// The name a client dials a project's room with: the box's key and the project's.
fn wire_room(server: &Server, key: &str) -> String {
    letibot_room::room_name(&server.name(), key)
}

/// The call a refusal hands over to copy: what sits between the first "Send `" and its
/// closing backtick. Key order is not asserted - harnessd parses a frame without serde's
/// `preserve_order`, so the params come back in whatever order the map holds them.
fn corrected_call(told: &str) -> String {
    told.split("Send `")
        .nth(1)
        .and_then(|rest| rest.split('`').next())
        .unwrap_or_default()
        .to_string()
}

/// One session, in a daemon's own registry shape: its entry is created with its parent edge before
/// the harness opens, exactly as the daemon's worker does it. `parent` is the edge a subagent has;
/// `parent_seat` is the `--parent-seat` a bridge-started daemon passes, which is what makes a
/// session a PACKAGE.
fn open(
    parts: &Parts,
    registry: &Arc<Registry>,
    dir: &Path,
    id: &str,
    title: &str,
    parent: Option<&str>,
    parent_seat: Option<&str>,
) -> Harness {
    let workspace = dir.join("project");
    std::fs::create_dir_all(&workspace).expect("a workspace");
    let mut cfg = Config::for_this_box(&workspace);
    cfg.session_id = id.to_string();
    cfg.parent_session_id = parent.map(str::to_string);
    cfg.parent_seat = parent_seat.map(str::to_string);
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

/// The Claude Code seat that started the packages: an external seat, connected to its project's
/// room under its own id, hearing what the room pushes it.
struct BridgeSeat {
    client: Client,
    heard: Receiver<Message>,
}

fn the_seat(server: &Server, room: &str) -> BridgeSeat {
    let (tx, heard) = mpsc::channel();
    let client = Client::connect_seated(
        server.path(),
        Speaker::top_level(SEAT_HANDLE),
        room,
        Seat::External,
        SEAT,
        String::new(),
        Arc::new(|_: &Event| {}),
    )
    .expect("the seat connects");
    let tx = Mutex::new(tx);
    client.on_chat(Arc::new(move |m: &Message, _names: bool| {
        let _ = tx.lock().unwrap_or_else(|e| e.into_inner()).send(m.clone());
    }));
    BridgeSeat { client, heard }
}

impl BridgeSeat {
    fn said(&self) -> Vec<String> {
        self.heard.try_iter().map(|m| m.text).collect()
    }

    fn say(&self, text: &str) {
        let answer = self
            .client
            .request(&Request::Say {
                id: format!("say-{text}"),
                room: String::new(),
                text: text.to_string(),
                to: None,
                thread: None,
                refs: Vec::new(),
                attachments: Vec::new(),
                kind: letibot_room::SayKind::Post,
            })
            .expect("the seat says its line");
        assert!(
            matches!(answer, Response::Said { .. }),
            "the seat's line was refused: {answer:?}"
        );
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

/// The project rooms a session's own `rooms` answer lists.
fn project_rooms(text: &str) -> Vec<String> {
    text.lines()
        .filter(|l| l.contains("project/"))
        .map(|l| l.split_whitespace().next().unwrap_or("").to_string())
        .collect()
}

#[test]
fn a_package_is_in_its_projects_room_and_its_parent_seat_hears_it() {
    let _sole = the_room_socket();
    let socket = a_socket("package");
    point_the_box_at(&socket);
    let server = Server::serve(&socket, Room::new()).expect("a room on this test's socket");
    let dir = socket.parent().expect("the socket's directory");
    let parts =
        Parts::load(&Config::for_this_box(dir.join("project"))).expect("the byte vocabulary");
    let registry = Registry::new();
    let workspace = dir.join("project");
    let mine = room_of(&workspace);
    // The seat that starts packages, in its project's room: the one member a package has to reach.
    let seat = the_seat(&server, &wire_room(&server, &workspace_key(&workspace)));
    // The package: a session a bridge-started daemon opened with `--parent-seat`.
    let pkg = open(
        &parts,
        &registry,
        dir,
        "s-alpha",
        "planner-loop",
        None,
        Some(SEAT),
    );

    // Its room is the project's, and the box's host room is not on the list it is given: a list
    // that offered a room the session is refused in would be a trap.
    let listed = room(&pkg, serde_json::json!({"verb": "rooms"}));
    assert_eq!(listed.outcome, ToolOutcome::Ok, "{listed:?}");
    let text = listed.render();
    assert_eq!(
        project_rooms(&text),
        vec![mine.as_str()],
        "it is in exactly one project room, the one its workspace keys: {text}"
    );
    assert!(
        !text.contains("host "),
        "the host room is not offered to a package: {text}"
    );

    // A top-level session in the same project is offered both, so the filter above is this
    // session's and not the room's.
    let top = open(
        &parts,
        &registry,
        dir,
        "s-top",
        "the project's own",
        None,
        None,
    );
    let listed = room(&top, serde_json::json!({"verb": "rooms"}));
    assert_eq!(listed.outcome, ToolOutcome::Ok, "{listed:?}");
    let text = listed.render();
    assert!(
        text.contains(HOST_ROOM),
        "a top-level session has host: {text}"
    );
    assert_eq!(project_rooms(&text), vec![mine.as_str()], "{text}");

    // The room holds both of the project's sessions, and it is the operator that reads the roster.
    let op = operator(&server);
    assert_eq!(
        sessions_in(&op, &mine),
        vec!["s-alpha", "s-top"],
        "the project's tree is one room"
    );

    // The package says into it, and its SEAT receives the line: that is the whole point of the
    // room, and the parent is what it can reach.
    let said = room(
        &pkg,
        serde_json::json!({"verb": "say", "text": "the planner loop is up"}),
    );
    assert_eq!(said.outcome, ToolOutcome::Ok, "{said:?}");
    assert!(
        wait_until(Duration::from_secs(10), || seat
            .said()
            .iter()
            .any(|t| t.contains("the planner loop is up"))),
        "the seat that started it heard nothing: {:?}",
        seat.said()
    );

    // And the other way round: the seat's line reaches the package, by the handle it was asked in.
    seat.say(&format!("@{SEAT_HANDLE} then land it"));
    let read = pkg
        .room_link()
        .expect("the package's link")
        .call("read", &serde_json::json!({}));
    let read = read.unwrap_or_else(|why| panic!("the package's read of the room: {why}"));
    assert!(read.contains("then land it"), "{read}");

    // A `to` is a dm, not the room: it crosses to the seat alone and is filed under `dm`.
    let sent = pkg.room_link().expect("the package's link").call(
        "say",
        &serde_json::json!({"text": "just you", "to": SEAT_HANDLE}),
    );
    assert!(sent.is_ok(), "a dm to its own seat: {sent:?}");

    drop(pkg);
    drop(top);
    drop(seat);
    server.stop();
}

/// The decision this row is built on: a package gets a seat in its project's room and no host seat.
/// The room's own rules would take a host post from any seat, so the refusal is the daemon's - and it
/// has to be the ONLY answer, not advice.
#[test]
fn a_host_room_post_from_a_package_is_refused() {
    let _sole = the_room_socket();
    let socket = a_socket("host");
    point_the_box_at(&socket);
    let server = Server::serve(&socket, Room::new()).expect("a room on this test's socket");
    let dir = socket.parent().expect("the socket's directory");
    let parts =
        Parts::load(&Config::for_this_box(dir.join("project"))).expect("the byte vocabulary");
    let registry = Registry::new();
    let mine = room_of(&dir.join("project"));
    let op = operator(&server);
    let pkg = open(
        &parts,
        &registry,
        dir,
        "s-alpha",
        "planner-loop",
        None,
        Some(SEAT),
    );

    // An announcement is the one host line every seat on the box may make, so this asks for the
    // room itself and not the host room's etiquette.
    let said = room(
        &pkg,
        serde_json::json!({"verb": "say", "room": "host", "kind": "announce",
                           "text": "the planner loop is up"}),
    );
    assert!(
        matches!(said.outcome, ToolOutcome::Failed { .. }),
        "a package has no host-room seat: {said:?}"
    );
    let told = said.render();
    assert!(told.contains("none in the box's host room"), "{told}");
    assert!(
        told.contains(SEAT),
        "it names the seat that started it: {told}"
    );
    assert!(told.contains(&mine), "and the room it does have: {told}");
    // One call to copy, the same one with the room it cannot name taken out. No list of doors.
    let call = corrected_call(&told);
    assert!(call.contains(r#""verb":"say""#), "{call}");
    assert!(call.contains(r#""kind":"announce""#), "{call}");
    assert!(
        call.contains(r#""text":"the planner loop is up""#),
        "{call}"
    );
    assert!(!call.contains("room"), "the room stays out: {call}");
    assert_eq!(
        told.matches("Send `").count(),
        1,
        "a refusal names one call: {told}"
    );
    // Nothing was said anywhere: the refusal is before the frame, not after it.
    let host = op
        .request(&Request::Read {
            room: HOST_ROOM.to_string(),
            since: 0,
            last: Some(20),
            thread: None,
            before: None,
        })
        .map(|r| format!("{r:?}"))
        .unwrap_or_default();
    assert!(
        !host.contains("the planner loop is up"),
        "a refused host line reached the room: {host}"
    );
    // Its own room still takes its lines, so the refusal is about the room and not the session.
    let said = room(
        &pkg,
        serde_json::json!({"verb": "say", "text": "here instead"}),
    );
    assert_eq!(said.outcome, ToolOutcome::Ok, "{said:?}");

    // And a host line does not reach it either: a package holds nothing said where it cannot
    // answer. One line in the project's room, one in the box's, and only the first is held.
    let key = workspace_key(&dir.join("project"));
    let seat = the_seat(&server, &wire_room(&server, &key));
    seat.say("the project's own line");
    let said = op.request(&Request::Say {
        id: "op-host-1".to_string(),
        room: HOST_ROOM.to_string(),
        text: "@s-alpha across the box".to_string(),
        to: None,
        thread: None,
        refs: Vec::new(),
        attachments: Vec::new(),
        kind: letibot_room::SayKind::Announce,
    });
    assert!(matches!(said, Ok(Response::Said { .. })), "{said:?}");
    assert!(
        wait_until(Duration::from_secs(10), || daemon_room::wake::waiting(
            "s-alpha"
        ) > 0),
        "the seat's line in the project's room was not held for the package"
    );
    let held = daemon_room::wake::take("s-alpha");
    assert!(
        !held.iter().any(|line| line.contains("across the box")),
        "a host-room line was read by a package: {held:?}"
    );

    drop(seat);
    drop(pkg);
    server.stop();
}

/// The loop the usage report counted 30 times across 20 packages: a package asks its lead, the room
/// refused because the lead cannot read the project room and sent it to `host`, and `host` is the
/// one room this session has no seat in. Nothing is refused now: the question goes by dm, the answer
/// says it did, and only an announcement with no addressee is refused - with the call that works.
#[test]
fn a_package_asking_its_lead_reaches_it_by_dm() {
    let _sole = the_room_socket();
    let socket = a_socket("ask-loop");
    point_the_box_at(&socket);
    let server = Server::serve(&socket, Room::new()).expect("a room on this test's socket");
    let dir = socket.parent().expect("the socket's directory");
    let parts =
        Parts::load(&Config::for_this_box(dir.join("project"))).expect("the byte vocabulary");
    let registry = Registry::new();
    // The lead in another project's room, which is where a seat that starts packages usually is:
    // the two seats share no room, and that is the whole shape of the loop.
    let seat = the_seat(&server, &wire_room(&server, "bbbbbbbbbbbb"));
    let pkg = open(
        &parts,
        &registry,
        dir,
        "s-asker",
        "the asking package",
        None,
        Some(SEAT),
    );

    // One. The ask of the session's own room, which the lead cannot see: the room takes it to the
    // dm and says so, because that is the one room the lead reads whatever project it is in.
    let first = room(
        &pkg,
        serde_json::json!({"verb": "ask", "to": SEAT_HANDLE, "text": "which port?"}),
    );
    assert_eq!(first.outcome, ToolOutcome::Ok, "{first:?}");
    let told = first.render();
    assert!(told.contains("delivered by dm"), "{told}");
    assert!(
        told.contains(&format!("`{SEAT_HANDLE}` cannot see")),
        "and the room it could not see: {told}"
    );

    // Two. The room the old refusal sent it to. A frame with an addressee is a private line, so the
    // daemon sends it by dm rather than refusing it for a room this session has no seat in.
    let second = room(
        &pkg,
        serde_json::json!({"verb": "ask", "room": "host", "to": SEAT_HANDLE, "text": "and the branch?"}),
    );
    assert_eq!(second.outcome, ToolOutcome::Ok, "{second:?}");
    let told = second.render();
    assert!(told.contains("delivered by dm"), "{told}");
    assert!(
        told.contains(&format!("`{SEAT}` has no seat in `host`")),
        "why it did not go to host: {told}"
    );

    // Three. A line for the host room with nobody in it is an announcement this session cannot
    // make. One sentence, and the one call that works.
    let third = room(
        &pkg,
        serde_json::json!({"verb": "say", "room": "host", "text": "the build is red on arm"}),
    );
    assert!(
        matches!(third.outcome, ToolOutcome::Failed { .. }),
        "a package has no host seat: {third:?}"
    );
    let told = third.render();
    assert!(told.contains(&format!("started by `{SEAT}`")), "{told}");
    let call = corrected_call(&told);
    assert!(call.contains(r#""verb":"say""#), "{call}");
    assert!(
        call.contains(r#""text":"the build is red on arm""#),
        "{call}"
    );
    assert!(!call.contains("room"), "the room stays out: {call}");
    assert_eq!(
        told.matches("Send `").count(),
        1,
        "a refusal names one call: {told}"
    );

    // Both questions are in the dm, where the lead reads them - the room's own record, so this does
    // not wait on a push still in flight.
    let held = seat
        .client
        .request(&Request::Read {
            room: DM_ROOM.to_string(),
            since: 0,
            last: Some(20),
            thread: None,
            before: None,
        })
        .expect("the seat reads its dm");
    let held = format!("{held:?}");
    assert!(held.contains("which port?"), "not in the dm: {held}");
    assert!(held.contains("and the branch?"), "not in the dm: {held}");

    drop(seat);
    drop(pkg);
    server.stop();
}

/// A package's children are in the room as rows of its tree - at any depth - and a subagent still
/// speaks through the session that started it: it opens no connection of its own.
#[test]
fn a_packages_children_are_rows_of_its_tree_and_speak_through_it() {
    let _sole = the_room_socket();
    let socket = a_socket("children");
    point_the_box_at(&socket);
    let server = Server::serve(&socket, Room::new()).expect("a room on this test's socket");
    let dir = socket.parent().expect("the socket's directory");
    let parts =
        Parts::load(&Config::for_this_box(dir.join("project"))).expect("the byte vocabulary");
    let registry = Registry::new();
    let mine = room_of(&dir.join("project"));
    let key = project_key(&dir.join("project").display().to_string());
    let pkg = open(
        &parts,
        &registry,
        dir,
        "s-alpha",
        "planner-loop",
        None,
        Some(SEAT),
    );
    let child = open(
        &parts,
        &registry,
        dir,
        "s-alpha-sub-1",
        "sub",
        Some("s-alpha"),
        Some(SEAT),
    );
    let grandchild = open(
        &parts,
        &registry,
        dir,
        "s-alpha-sub-1-1",
        "sub-sub",
        Some("s-alpha-sub-1"),
        Some(SEAT),
    );
    assert!(
        child.room_link().is_none() && grandchild.room_link().is_none(),
        "a subagent speaks through the session that started it"
    );

    // The tree arrives on the link's own second, so the rows are waited for: both are members, at
    // their depths, and neither is a top row of the roster.
    let tree = || server.members_of(&key);
    assert!(
        wait_until(Duration::from_secs(10), || tree()
            .iter()
            .any(|m| m.session == "s-alpha-sub-1")
            && tree().iter().any(|m| m.session == "s-alpha-sub-1-1")),
        "the package's tree is not in the room: {:?}",
        tree()
    );
    let rows = tree();
    for (id, group) in [
        ("s-alpha", letibot_room::Group::Top),
        ("s-alpha-sub-1", letibot_room::Group::Sub),
        ("s-alpha-sub-1-1", letibot_room::Group::Sub),
    ] {
        let row = rows
            .iter()
            .find(|m| m.session == id)
            .unwrap_or_else(|| panic!("`{id}` is not in the tree: {rows:?}"));
        assert_eq!(row.group, group, "`{id}`: {row:?}");
    }
    let op = operator(&server);
    assert_eq!(
        sessions_in(&op, &mine),
        vec!["s-alpha"],
        "the roster draws the top-level rows, and a subagent is not an addressee"
    );

    // And the child's own refusal says the true thing, which is where its parent is.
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
        text.contains("`task_message`"),
        "and the door that reaches it: {text}"
    );
    assert!(
        !text.contains("coordinator is a daemon of its own"),
        "and does not blame a coordinator that is running: {text}"
    );

    drop(grandchild);
    drop(child);
    drop(pkg);
    server.stop();
}

/// A package opened before the coordinator is up names the room it will be in, once there is one -
/// and then links by itself, because the sentence was about the coordinator and nothing else.
#[test]
fn a_package_with_no_coordinator_yet_names_its_project_room() {
    let _sole = the_room_socket();
    let socket = a_socket("waiting");
    point_the_box_at(&socket);
    let dir = socket.parent().expect("the socket's directory");
    let parts =
        Parts::load(&Config::for_this_box(dir.join("project"))).expect("the byte vocabulary");
    let registry = Registry::new();
    let mine = room_of(&dir.join("project"));
    let h = open(
        &parts,
        &registry,
        dir,
        "s-waiting",
        "waiting",
        None,
        Some(SEAT),
    );
    let said = room(&h, serde_json::json!({"verb": "rooms"}));
    assert!(
        matches!(said.outcome, ToolOutcome::Failed { .. }),
        "{said:?}"
    );
    let text = said.render();
    assert!(text.contains("this session has no room"), "{text}");
    assert!(
        text.contains(&mine),
        "it names the room it belongs in: {text}"
    );
    assert!(
        text.contains("coordinator"),
        "and why it has none yet: {text}"
    );
    drop(h);

    let server = Server::serve(&socket, Room::new()).expect("a room on this test's socket");
    let again = open(
        &parts,
        &registry,
        dir,
        "s-waiting-2",
        "waiting-2",
        None,
        Some(SEAT),
    );
    let listed = room(&again, serde_json::json!({"verb": "rooms"}));
    assert_eq!(listed.outcome, ToolOutcome::Ok, "{listed:?}");
    drop(again);
    server.stop();
}
