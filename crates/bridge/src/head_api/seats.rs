//! R734: the seats a chat may read and write - who the coordinator knows across boxes, each
//! seat's board, and the operator's direct-message thread with it.
//!
//! The list and the DM thread come from the coordinator's operator seat (`rooms::Rooms`); the
//! boards come from this box's store, where the daemon and the bridge write them. A seat on
//! another box has no board in this store and its `open_rows` says `null` rather than an empty
//! board it did not read. Live updates ride `GET /v1/seats/events`: DMs from the hub and board
//! changes by reading the store, since a Claude Code seat's board is written by its bridge and
//! never reaches the coordinator.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::net::TcpStream;
use std::path::Path;
use std::sync::mpsc::RecvTimeoutError;
use std::time::{Duration, Instant};

use letibot_room::SeatId;
use letibot_room::chat::handle_of;
use letibot_tokencore::store::{Archived, StoredSession, TodoItem, TodoStatus};
use serde_json::{Value, json};

use super::{Server, api_error, json_body, query_flag, query_number, reply, room_error, rooms};

/// How often a seats stream reads the store for a board that moved. A board has no hub of its
/// own: the daemon publishes a session's changes to its room, but a bridge's board is only ever
/// in the store, so one poll covers both.
pub const BOARD_POLL: Duration = Duration::from_secs(1);

/// One seat's board as the store holds it.
struct Boards {
    /// Claude Code seats' boards, keyed by the id the bridge wrote under.
    seats: BTreeMap<String, Vec<TodoItem>>,
    /// Sessions' boards, by session id.
    sessions: HashMap<String, Vec<TodoItem>>,
    /// Every session row this store holds, for subagents and last activity.
    rows: HashMap<String, StoredSession>,
}

fn boards(server: &Server) -> Boards {
    let mut out = Boards {
        seats: BTreeMap::new(),
        sessions: HashMap::new(),
        rows: HashMap::new(),
    };
    if !crate::store::exists(&server.store) {
        return out;
    }
    if let Ok(store) = crate::store::open_read(&server.store, "seat_todo", None)
        && let Ok(rows) = store.seat_boards()
    {
        out.seats = rows.into_iter().collect();
    }
    if let Ok(store) = crate::store::open_read(&server.store, "session", None)
        && let Ok(rows) = store.list_sessions_archived(Archived::No)
    {
        for s in rows {
            if let Ok(todos) = store.todos(&s.id) {
                out.sessions.insert(s.id.clone(), todos);
            }
            out.rows.insert(s.id.clone(), s);
        }
    }
    out
}

/// This box's own seat host: what a seat id minted here carries, and the same name the coordinator
/// and the bridge use.
fn seat_host() -> String {
    letibot_room::id::seat_host(&crate::channel::data_dir())
}

/// Whether a seat is on this box: its own box name is this one, or this store holds the seat.
fn is_local(box_: &str, server: &Server, host: &str, held: bool) -> bool {
    box_ == host || box_ == server.host || held
}

/// The kind a seat row is: `cc-seat` for a Claude Code bridge, `session` for a letibot session or
/// a queue seat, and `None` for the operator and anything that is no seat at all.
fn seat_kind(row: &Value) -> Option<&'static str> {
    let id = row["id"].as_str().unwrap_or("");
    let seat_id = row["seat_id"].as_str().unwrap_or("");
    let local = SeatId::parse(seat_id)
        .map(|s| s.local().to_string())
        .unwrap_or_else(|| id.to_string());
    if local.starts_with("cc-")
        || id.starts_with("cc@")
        || id.starts_with("cc-")
        || id == "cc"
        || id == "claude-code"
    {
        return Some("cc-seat");
    }
    if local.starts_with("s-") || matches!(row["kind"].as_str(), Some("session" | "external")) {
        return Some("session");
    }
    None
}

/// The seat id a row answers to: its stable id when it has one, else its principal.
fn canonical_id(row: &Value) -> String {
    let seat_id = row["seat_id"].as_str().unwrap_or("").trim();
    if seat_id.is_empty() {
        row["id"].as_str().unwrap_or("").trim().to_string()
    } else {
        seat_id.to_string()
    }
}

/// The box a seat is on.
fn seat_box(row: &Value, host: &str) -> String {
    let id = canonical_id(row);
    SeatId::parse(&id)
        .map(|s| s.host().to_string())
        .unwrap_or_else(|| host.to_string())
}

/// The printed handle `name@box` of a seat, the way `room_who` prints it.
fn printed(row: &Value, box_: &str) -> String {
    let name = row["name"].as_str().unwrap_or("").trim();
    if name.contains('@') {
        return name.to_string();
    }
    let short = letibot_room::chat::short_id(
        &SeatId::parse(&canonical_id(row))
            .map(|s| s.local().to_string())
            .unwrap_or_default(),
    );
    let name = if name.is_empty() {
        short
    } else {
        name.to_string()
    };
    handle_of(&name, box_)
}

/// The session id behind a session seat: the local half of its id.
fn session_of(row: &Value) -> String {
    let id = canonical_id(row);
    SeatId::parse(&id)
        .map(|s| s.local().to_string())
        .unwrap_or_else(|| row["id"].as_str().unwrap_or("").to_string())
}

/// The board rows this store holds for a seat, or `None` when the seat is on another box.
fn board_rows<'a>(
    kind: &str,
    row: &Value,
    boards: &'a Boards,
    local: bool,
) -> Option<&'a [TodoItem]> {
    if !local {
        return None;
    }
    let id = canonical_id(row);
    let raw = row["id"].as_str().unwrap_or("");
    let rows = if kind == "cc-seat" {
        boards.seats.get(&id).or_else(|| boards.seats.get(raw))
    } else {
        boards.sessions.get(&session_of(row))
    };
    Some(rows.map(Vec::as_slice).unwrap_or(&[]))
}

/// Whether a row is still work: finished and struck-off rows are the board's history.
fn is_open(row: &TodoItem) -> bool {
    !matches!(row.status, TodoStatus::Completed | TodoStatus::Cancelled)
}

fn rows_json(rows: &[TodoItem]) -> Value {
    Value::Array(
        rows.iter()
            .map(|r| serde_json::to_value(r).unwrap_or(Value::Null))
            .collect(),
    )
}

fn open_rows_json(rows: &[TodoItem]) -> Value {
    Value::Array(
        rows.iter()
            .filter(|r| is_open(r))
            .map(|r| serde_json::to_value(r).unwrap_or(Value::Null))
            .collect(),
    )
}

/// The last thing the coordinator's facts say happened on a seat, or `None`.
fn seat_activity(row: &Value) -> Option<u64> {
    let seat = &row["seat"];
    [
        seat["last_call"]["at_ms"].as_u64(),
        seat["idle_since_ms"].as_u64(),
        seat["turn_since_ms"].as_u64(),
        seat["since_ms"].as_u64(),
    ]
    .into_iter()
    .flatten()
    .max()
}

/// One seat row, as `GET /v1/seats` spells it, or `None` for a row that is no seat.
fn seat_row(row: &Value, server: &Server, boards: &Boards, host: &str) -> Option<Value> {
    let kind = seat_kind(row)?;
    let id = canonical_id(row);
    let box_ = seat_box(row, host);
    let raw = row["id"].as_str().unwrap_or("");
    let held = if kind == "cc-seat" {
        boards.seats.contains_key(&id) || boards.seats.contains_key(raw)
    } else {
        boards.rows.contains_key(&session_of(row))
    };
    let local = is_local(&box_, server, host, held);
    let name = printed(row, &box_);
    let doing = row["doing"].as_str().unwrap_or("").trim();
    let who_line = if doing.is_empty() {
        name.clone()
    } else {
        format!("{name} · {doing}")
    };
    let open = board_rows(kind, row, boards, local);
    let last = if kind == "session" {
        boards
            .rows
            .get(&session_of(row))
            .map(|s| s.last_activity_ms)
            .filter(|at| *at > 0)
            .map(|at| at as u64)
    } else {
        None
    }
    .or_else(|| seat_activity(row));
    let mut out = json!({
        "id": id,
        "name": name,
        "kind": kind,
        "box": box_,
        "live": row["connected"].as_bool().unwrap_or(false),
        "who": who_line,
        "open_rows": open.map(open_rows_json).unwrap_or(Value::Null),
        "last_activity_ms": last,
    });
    super::capability::add_to(&mut out, &row["seat"]);
    if kind == "session" && local {
        super::capability::add_wall(&mut out, boards.rows.get(&session_of(row)));
    }
    Some(out)
}

/// A subagent session as a seat row: `?all=1` adds the children the coordinator's `who` never
/// lists, read from this store.
fn subagent_row(
    session: &StoredSession,
    boards: &Boards,
    host: &str,
    live: &HashSet<String>,
) -> Value {
    let id = SeatId::of_session(host, &session.id).to_string();
    let label = session
        .title
        .as_deref()
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| letibot_room::chat::short_id(&session.id));
    let name = handle_of(&label, host);
    let parent = session
        .parent_session_id
        .as_deref()
        .map(|p| handle_of(&letibot_room::chat::short_id(p), host))
        .unwrap_or_default();
    let who_line = if parent.is_empty() {
        name.clone()
    } else {
        format!("{name} · child of {parent}")
    };
    let open = boards
        .sessions
        .get(&session.id)
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    json!({
        "id": id,
        "name": name,
        "kind": "session",
        "box": host,
        "live": live.contains(&session.id),
        "who": who_line,
        "open_rows": open_rows_json(open),
        "last_activity_ms": (session.last_activity_ms > 0).then_some(session.last_activity_ms as u64),
        "subagent": true,
    })
}

/// Which of this store's sessions a daemon holds live, read once per workspace socket.
fn live_sessions(server: &Server, boards: &Boards) -> HashSet<String> {
    let mut by_ws: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for s in boards.rows.values() {
        by_ws
            .entry(s.workspace_root.clone())
            .or_default()
            .push(s.id.clone());
    }
    let mut out = HashSet::new();
    for ws in by_ws.into_keys() {
        let socket = crate::daemon::socket_in(&server.rundir, &crate::daemon::key(Path::new(&ws)));
        if !crate::daemon::is_up(&socket) {
            continue;
        }
        for brief in
            crate::fleet::briefs(&socket, "", crate::fleet::ATTACH_TIMEOUT).unwrap_or_default()
        {
            if brief.live {
                out.insert(brief.session_id);
            }
        }
    }
    out
}

/// `GET /v1/seats?all=1` (owner-only): every seat the coordinator knows, with what it is doing,
/// its open board rows and when it was last active. Subagents are added only with `?all=1`.
pub fn list_route(stream: &mut TcpStream, server: &Server, path_and_query: &str) {
    let all = query_flag(path_and_query, "all");
    let who = match server.rooms.who_rows(true) {
        Ok(v) => v,
        Err(why) => return room_error(stream, &why),
    };
    let host = seat_host();
    let boards = boards(server);
    let mut out = Vec::new();
    for row in who["rows"].as_array().into_iter().flatten() {
        if let Some(seat) = seat_row(row, server, &boards, &host) {
            out.push(seat);
        }
    }
    if all {
        let live = live_sessions(server, &boards);
        for session in boards.rows.values() {
            if session.parent_session_id.is_some() {
                out.push(subagent_row(session, &boards, &host, &live));
            }
        }
    }
    out.sort_by(|a, b| {
        (
            a["box"].as_str().unwrap_or(""),
            a["name"].as_str().unwrap_or(""),
        )
            .cmp(&(
                b["box"].as_str().unwrap_or(""),
                b["name"].as_str().unwrap_or(""),
            ))
    });
    reply::json(stream, 200, None, &json!({ "seats": out }));
}

/// The coordinator's row for `id`, by seat id, principal id or printed handle.
fn find_seat(server: &Server, id: &str) -> Result<Option<Value>, rooms::RoomError> {
    let who = server.rooms.who_rows(true)?;
    let host = seat_host();
    for row in who["rows"].as_array().into_iter().flatten() {
        let canonical = canonical_id(row);
        let raw = row["id"].as_str().unwrap_or("");
        if canonical == id || raw == id {
            return Ok(Some(row.clone()));
        }
        let box_ = seat_box(row, &host);
        if printed(row, &box_) == id {
            return Ok(Some(row.clone()));
        }
    }
    Ok(None)
}

fn no_seat_said(id: &str) -> String {
    format!("no seat `{id}`; `GET /v1/seats` lists the seats the coordinator knows")
}

fn no_board_said(id: &str, box_: &str) -> String {
    format!("the board of `{id}` is on `{box_}`; this store holds none for it")
}

/// `GET /v1/seats/{id}/todos?all=1` (owner-only): the seat's board as the MCP `todos` tool shows
/// it - every row with its status, waits and who wrote it; finished rows only with `?all=1`.
pub fn todos_route(stream: &mut TcpStream, server: &Server, id: &str, path_and_query: &str) {
    let all = query_flag(path_and_query, "all");
    let row = match find_seat(server, id) {
        Ok(Some(row)) => row,
        Ok(None) => return api_error(stream, 404, "no_seat", &no_seat_said(id)),
        Err(why) => return room_error(stream, &why),
    };
    let Some(kind) = seat_kind(&row) else {
        return api_error(stream, 404, "no_seat", &no_seat_said(id));
    };
    let host = seat_host();
    let box_ = seat_box(&row, &host);
    let boards = boards(server);
    let raw = row["id"].as_str().unwrap_or("");
    let held = if kind == "cc-seat" {
        boards.seats.contains_key(&canonical_id(&row)) || boards.seats.contains_key(raw)
    } else {
        boards.rows.contains_key(&session_of(&row))
    };
    let local = is_local(&box_, server, &host, held);
    if !local {
        return api_error(stream, 404, "no_board", &no_board_said(id, &box_));
    }
    let rows: Vec<TodoItem> = board_rows(kind, &row, &boards, true)
        .unwrap_or(&[])
        .to_vec();
    let rows: Vec<TodoItem> = if all {
        rows
    } else {
        rows.into_iter().filter(is_open).collect()
    };
    reply::json(
        stream,
        200,
        None,
        &json!({ "seat": canonical_id(&row), "rows": rows_json(&rows) }),
    );
}

/// The most words one filed row may carry: a row is a title, and the room line keeps the rest.
pub const FILED_ROW_MAX: usize = 400;

/// `POST /v1/seats/{id}/todos {"content", "room"?, "seq"?}` (owner-only): one row on the seat's
/// board, written as the operator's. With `room` and `seq` the row names the line it came from
/// and a thread reply there names the row, so each side links to the other. A letibot session's
/// board is written through its daemon; a Claude Code seat's through its bridge's filed folder.
pub fn todos_post_route(
    stream: &mut TcpStream,
    server: &Server,
    id: &str,
    label: &str,
    body: &[u8],
) {
    let v = match json_body(body) {
        Ok(v) if v.is_object() => v,
        Ok(_) => {
            return api_error(
                stream,
                400,
                "invalid_request",
                "the body must be a JSON object, e.g. {\"content\":\"rerun the gate\"}",
            );
        }
        Err(why) => return api_error(stream, 400, "invalid_request", &why),
    };
    let content: String = v["content"]
        .as_str()
        .unwrap_or("")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    if content.is_empty() {
        return api_error(
            stream,
            400,
            "no_content",
            "`content` is required: the row's words",
        );
    }
    let content: String = content.chars().take(FILED_ROW_MAX).collect();
    let from = match (v["room"].as_str().map(str::trim), v["seq"].as_u64()) {
        (Some(room), Some(seq)) if !room.is_empty() => Some((room.to_string(), seq)),
        (None, None) => None,
        _ => {
            return api_error(
                stream,
                400,
                "invalid_request",
                "`room` and `seq` go together: the line the row comes from",
            );
        }
    };
    let row = match find_seat(server, id) {
        Ok(Some(row)) => row,
        Ok(None) => return api_error(stream, 404, "no_seat", &no_seat_said(id)),
        Err(why) => return room_error(stream, &why),
    };
    let Some(kind) = seat_kind(&row) else {
        return api_error(stream, 404, "no_seat", &no_seat_said(id));
    };
    let host = seat_host();
    let box_ = seat_box(&row, &host);
    let boards = boards(server);
    let raw = row["id"].as_str().unwrap_or("");
    let seat_id = canonical_id(&row);
    let held = if kind == "cc-seat" {
        boards.seats.contains_key(&seat_id) || boards.seats.contains_key(raw)
    } else {
        boards.rows.contains_key(&session_of(&row))
    };
    if !is_local(&box_, server, &host, held) {
        return api_error(stream, 404, "no_board", &no_board_said(id, &box_));
    }
    let filed = match &from {
        Some((room, seq)) => format!("{content} (from {room}#{seq})"),
        None => content.clone(),
    };
    let on_board = board_rows(kind, &row, &boards, true).unwrap_or(&[]);
    if on_board.iter().any(|r| r.content.trim() == filed) {
        return api_error(
            stream,
            409,
            "already_there",
            "the board already holds a row with those exact words",
        );
    }
    let written = if kind == "cc-seat" {
        let key = if boards.seats.contains_key(&seat_id) || !boards.seats.contains_key(raw) {
            seat_id.clone()
        } else {
            raw.to_string()
        };
        crate::seat::file_row(&server.store, &key, &filed)
            .map_err(|why| (502, "no_board".to_string(), why))
    } else {
        file_on_session(server, &session_of(&row), &boards, label, &filed)
    };
    if let Err((status, code, why)) = written {
        return api_error(stream, status, &code, &why);
    }
    let line_seq = from.and_then(|(room, seq)| {
        let name = printed(&row, &box_);
        let text = format!("filed on {name}'s board: {content}");
        let refs = vec![letibot_room::Ref {
            kind: "todo".into(),
            id: todo_ref_id(&seat_id, &filed),
        }];
        server
            .rooms
            .say_refs(
                &room,
                &text,
                None,
                Some(seq),
                letibot_room::SayKind::Fyi,
                refs,
            )
            .ok()
    });
    reply::json(
        stream,
        201,
        None,
        &json!({ "seat": seat_id, "content": filed, "line_seq": line_seq }),
    );
}

/// A `todo` ref's id: `<seat id>#<row words>`, cut to the room's bound on a ref id.
fn todo_ref_id(seat: &str, content: &str) -> String {
    format!("{seat}#{content}")
        .chars()
        .take(letibot_room::chat::MAX_REF_ID)
        .collect()
}

/// One operator row on a local session's board, through its daemon: the frame the session todos
/// route sends, so the daemon's own rules for the operator's half apply.
fn file_on_session(
    server: &Server,
    session: &str,
    boards: &Boards,
    label: &str,
    content: &str,
) -> Result<(), (u16, String, String)> {
    let no_daemon = |why: String| (502u16, "no_daemon".to_string(), why);
    let stored = boards
        .rows
        .get(session)
        .ok_or_else(|| no_daemon(format!("`{session}` is not in this box's store")))?;
    let socket = crate::daemon::socket_in(
        &server.rundir,
        &crate::daemon::key(Path::new(&stored.workspace_root)),
    );
    if !crate::daemon::is_up(&socket) {
        return Err(no_daemon(format!(
            "`{session}` has no daemon standing, so its board cannot be written"
        )));
    }
    let mut live =
        super::attach_live(&socket, session, &super::head_identity(label)).map_err(no_daemon)?;
    let answer = super::add_operator_row(
        &mut live,
        content.to_string(),
        letibot_sessionlog::event::TodoStatus::Pending,
    );
    live.detach();
    answer
}

/// Every name a DM row may spell the seat by: its principal, its seat id, its printed handle and
/// its short forms.
fn seat_names(row: &Value, host: &str) -> Vec<String> {
    let box_ = seat_box(row, host);
    let id = canonical_id(row);
    let raw = row["id"].as_str().unwrap_or("");
    let display = row["name"].as_str().unwrap_or("").trim();
    let local = SeatId::parse(&id)
        .map(|s| s.local().to_string())
        .unwrap_or_else(|| raw.to_string());
    let mut out = vec![
        id.clone(),
        raw.to_string(),
        display.to_string(),
        printed(row, &box_),
        local.clone(),
        handle_of(&local, &box_),
        handle_of(&letibot_room::chat::short_id(&local), &box_),
    ];
    out.retain(|n| !n.is_empty());
    out.sort();
    out.dedup();
    out
}

fn is_operator(name: &str) -> bool {
    name == letibot_room::OPERATOR || name.starts_with("operator@")
}

fn in_thread(message: &Value, names: &[String]) -> bool {
    let author = message["author"].as_str().unwrap_or("");
    let to = message["to"].as_str().unwrap_or("");
    let is_seat = |n: &str| names.iter().any(|x| x == n);
    (is_operator(author) && is_seat(to)) || (is_seat(author) && is_operator(to))
}

/// `GET /v1/seats/{id}/messages?since=` (owner-only): the operator's DM thread with one seat.
/// A read in the room's own rule: it moves no cursor and marks nothing seen.
pub fn messages_read_route(
    stream: &mut TcpStream,
    server: &Server,
    id: &str,
    path_and_query: &str,
) {
    let since = match query_number(path_and_query, "since") {
        Ok(since) => since.unwrap_or(0),
        Err(why) => return api_error(stream, 400, "invalid_query", &why),
    };
    let last = match query_number(path_and_query, "last") {
        Ok(last) => last,
        Err(why) => return api_error(stream, 400, "invalid_query", &why),
    };
    let row = match find_seat(server, id) {
        Ok(Some(row)) => row,
        Ok(None) => return api_error(stream, 404, "no_seat", &no_seat_said(id)),
        Err(why) => return room_error(stream, &why),
    };
    let host = seat_host();
    let names = seat_names(&row, &host);
    let history = match server.rooms.read("dm", since, last, None) {
        Ok(history) => history,
        Err(why) => return room_error(stream, &why),
    };
    let messages: Vec<Value> = history["messages"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|m| in_thread(m, &names))
        .cloned()
        .collect();
    reply::json(
        stream,
        200,
        None,
        &json!({ "messages": messages, "last_seq": history["last_seq"] }),
    );
}

/// `POST /v1/seats/{id}/messages {"text"}` (owner-only): one DM said as the operator, in the same
/// voice and over the same connection the rooms route uses.
pub fn messages_post_route(stream: &mut TcpStream, server: &Server, id: &str, body: &[u8]) {
    let row = match find_seat(server, id) {
        Ok(Some(row)) => row,
        Ok(None) => return api_error(stream, 404, "no_seat", &no_seat_said(id)),
        Err(why) => return room_error(stream, &why),
    };
    let v = match json_body(body) {
        Ok(v) => v,
        Err(why) => return api_error(stream, 400, "invalid_request", &why),
    };
    if !v.is_object() {
        return api_error(
            stream,
            400,
            "invalid_request",
            "the body must be a JSON object, e.g. {\"text\":\"the gate is green\"}",
        );
    }
    let text = match v.get("text") {
        Some(Value::String(text)) if !text.trim().is_empty() => text.trim().to_string(),
        _ => {
            return api_error(
                stream,
                400,
                "invalid_request",
                "`text` is required: the line to say to the seat",
            );
        }
    };
    let address = row["id"].as_str().unwrap_or("").trim().to_string();
    if address.is_empty() {
        return api_error(stream, 404, "no_seat", &no_seat_said(id));
    }
    match server.rooms.dm(&address, &text) {
        Ok(seq) => reply::json(stream, 201, None, &json!({ "seq": seq })),
        Err(why) => room_error(stream, &why),
    }
}

/// Every board in this store, keyed by the seat id a client addresses: a bridge's board by the id
/// it wrote under, a session's by the seat id minted for it.
fn board_snapshot(server: &Server, host: &str) -> BTreeMap<String, Vec<TodoItem>> {
    let boards = boards(server);
    let mut out = boards.seats;
    for (session, rows) in boards.sessions {
        out.insert(SeatId::of_session(host, &session).to_string(), rows);
    }
    out
}

/// `GET /v1/seats/events` (owner-only): DMs as `event: message` and board changes as
/// `event: board`, with a keepalive comment every 15 s. The DMs come from the hub; the boards are
/// read from the store, because a bridge's board never reaches the coordinator.
pub fn events_route(stream: &mut TcpStream, server: &Server) {
    let (id, rx) = server.rooms.subscribe_seats();
    let _off = SeatStream { server, id };
    if let Err(why) = server.rooms.ensure() {
        return room_error(stream, &why);
    }
    let host = seat_host();
    let mut open = reply::sse_head(stream).is_ok();
    let mut known = board_snapshot(server, &host);
    let mut next_poll = Instant::now() + BOARD_POLL;
    while open {
        let left = next_poll.saturating_duration_since(Instant::now());
        match rx.recv_timeout(left.min(rooms::KEEPALIVE)) {
            Ok(event) => {
                open = crate::browser::http::event(stream, "message", &event).is_ok();
            }
            Err(RecvTimeoutError::Timeout) => {
                if Instant::now() >= next_poll {
                    let now = board_snapshot(server, &host);
                    for (seat, rows) in &now {
                        if known.get(seat) == Some(rows) {
                            continue;
                        }
                        let event = json!({ "seat": seat, "rows": open_rows_json(rows) });
                        if crate::browser::http::event(stream, "board", &event).is_err() {
                            open = false;
                            break;
                        }
                    }
                    if open {
                        known = now;
                        next_poll = Instant::now() + BOARD_POLL;
                    }
                } else {
                    open = crate::browser::http::heartbeat(stream).is_ok();
                }
            }
            Err(RecvTimeoutError::Disconnected) => open = false,
        }
    }
}

/// Takes one seats stream off the hub's fan-out when its handler returns, however it returns.
struct SeatStream<'a> {
    server: &'a Server,
    id: u64,
}

impl Drop for SeatStream<'_> {
    fn drop(&mut self) {
        self.server.rooms.unsubscribe_seats(self.id);
    }
}
