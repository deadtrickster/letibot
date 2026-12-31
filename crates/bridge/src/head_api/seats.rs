//! The seats a chat may read and write - who the coordinator knows across boxes, each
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
use letibot_sessionlog::client::Inbound;
use letibot_sessionlog::event::{TodoEntry, TodoNeed as WireNeed};
use letibot_sessionlog::protocol::ServerFrame;
use letibot_sessionlog::question::QuestionAnswer;
use letibot_tokencore::store::{
    Archived, RowChanged, StoredSession, TodoBy, TodoItem, TodoNeed, TodoStatus,
};
use letibot_tools::builtins::todo::TodoBoard;
use letibot_tools::exec::procs;
use serde_json::{Value, json};

use super::{Server, api_error, json_body, query_flag, query_number, reply, room_error, rooms};

/// A refusal a write route answers with: the status, the code and the sentence.
type Refusal = (u16, String, String);

/// How often a seats stream reads the store for a board that moved. A board has no hub of its
/// own: the daemon publishes a session's changes to its room, but a bridge's board is only ever
/// in the store, so one poll covers both.
pub const BOARD_POLL: Duration = Duration::from_secs(1);

/// A seat that is not connected and whose board has not been written for this long is stale: the
/// listings mark it and the attention list leaves it out.
pub const STALE_AFTER: Duration = Duration::from_secs(3 * 24 * 3600);

/// How long since a seat was last heard from before the default listing leaves it out. Nothing is
/// forgotten: `?all=1` still shows the row and a DM still reaches it. A seat that has said nothing
/// for a day is not one anybody is working with, whatever it last claimed to be doing - a seat
/// rate-limited five days ago kept its `provider error` line and was read as a stuck worker. The
/// room's `who` and a head's roster column fold on the same number (`letibot_room::seat`), so one
/// listing cannot show a seat another has folded away.
pub const GONE_AFTER: Duration = Duration::from_millis(letibot_room::seat::GONE_AFTER_MS);

/// One seat's board as the store holds it.
pub(super) struct Boards {
    /// Claude Code seats' boards, keyed by the id the bridge wrote under.
    pub(super) seats: BTreeMap<String, Vec<TodoItem>>,
    /// Sessions' boards, by session id.
    pub(super) sessions: HashMap<String, Vec<TodoItem>>,
    /// Every session row this store holds, for subagents and last activity.
    pub(super) rows: HashMap<String, StoredSession>,
    /// How many sessions each session started, by parent id: what a listing folds packages under.
    pub(super) children: HashMap<String, usize>,
    /// When each seat's board was last written, by handle.
    seat_updated: HashMap<String, u64>,
    /// When each row last changed, by seat handle and by session id.
    seat_changed: HashMap<String, RowChanged>,
    session_changed: HashMap<String, RowChanged>,
}

pub(super) fn boards(server: &Server) -> Boards {
    let mut out = Boards {
        seats: BTreeMap::new(),
        sessions: HashMap::new(),
        rows: HashMap::new(),
        children: HashMap::new(),
        seat_updated: HashMap::new(),
        seat_changed: HashMap::new(),
        session_changed: HashMap::new(),
    };
    if !crate::store::exists(&server.store) {
        return out;
    }
    if let Ok(store) = crate::store::open_read(&server.store, "seat_todo", None)
        && let Ok(rows) = store.seat_boards()
    {
        out.seats = rows.into_iter().collect();
    }
    if let Ok(store) = crate::store::open_read(&server.store, "seat_todo", None)
        && let Ok(rows) = store.seat_boards_updated()
    {
        out.seat_updated = rows.into_iter().collect();
    }
    if let Ok(store) = crate::store::open_read(&server.store, "seat_todo", None)
        && let Ok(rows) = store.seat_boards_changed()
    {
        out.seat_changed = rows.into_iter().collect();
    }
    if let Ok(store) = crate::store::open_read(&server.store, "session", None)
        && let Ok(rows) = store.list_sessions_archived(Archived::No)
    {
        for s in rows {
            if let Ok(todos) = store.todos(&s.id) {
                out.sessions.insert(s.id.clone(), todos);
            }
            if let Ok(changed) = store.todos_changed(&s.id) {
                out.session_changed.insert(s.id.clone(), changed);
            }
            if let Some(parent) = s.parent_session_id.as_deref() {
                *out.children.entry(parent.to_string()).or_insert(0) += 1;
            }
            out.rows.insert(s.id.clone(), s);
        }
    }
    out
}

/// This box's own seat host: what a seat id minted here carries, and the same name the coordinator
/// and the bridge use.
pub(crate) fn seat_host() -> String {
    letibot_room::id::seat_host(&crate::channel::data_dir())
}

/// Whether a seat is on this box: its own box name is this one, or this store holds the seat.
pub(super) fn is_local(box_: &str, server: &Server, host: &str, held: bool) -> bool {
    box_ == host || box_ == server.host || held
}

/// The kind a seat row is: `cc-seat` for a Claude Code bridge, `session` for a letibot session or
/// a queue seat, and `None` for the operator and anything that is no seat at all.
pub(super) fn seat_kind(row: &Value) -> Option<&'static str> {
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
pub(super) fn canonical_id(row: &Value) -> String {
    let seat_id = row["seat_id"].as_str().unwrap_or("").trim();
    if seat_id.is_empty() {
        row["id"].as_str().unwrap_or("").trim().to_string()
    } else {
        seat_id.to_string()
    }
}

/// The box a seat is on.
pub(super) fn seat_box(row: &Value, host: &str) -> String {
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
    let session = SeatId::parse(&canonical_id(row))
        .map(|s| s.local().to_string())
        .unwrap_or_default();
    let name = if name.is_empty() {
        // A seat that never said its own name is called by the tree it works in, which is the
        // package's name. The tail of a session id is the last resort, not the first: packages
        // that were each dialed in as `cc` printed as a hex tail nobody could read or address.
        row["daemon"]["worktree_root"]
            .as_str()
            .and_then(tree_name)
            .unwrap_or_else(|| letibot_room::chat::short_id(&session))
    } else {
        name.to_string()
    };
    handle_of(&name, box_)
}

/// The session id behind a session seat: the local half of its id.
pub(super) fn session_of(row: &Value) -> String {
    let id = canonical_id(row);
    SeatId::parse(&id)
        .map(|s| s.local().to_string())
        .unwrap_or_else(|| row["id"].as_str().unwrap_or("").to_string())
}

/// The board rows this store holds for a seat, or `None` when the seat is on another box.
pub(super) fn board_rows<'a>(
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

/// The per-row change times of the board [`board_rows`] reads, when the store has them.
fn board_changed<'a>(kind: &str, row: &Value, boards: &'a Boards) -> Option<&'a RowChanged> {
    if kind == "cc-seat" {
        let raw = row["id"].as_str().unwrap_or("");
        boards
            .seat_changed
            .get(&canonical_id(row))
            .or_else(|| boards.seat_changed.get(raw))
    } else {
        boards.session_changed.get(&session_of(row))
    }
}

/// The key a Claude Code seat's board is stored under: its id, else the principal it wrote by.
pub(super) fn seat_board_key(row: &Value, boards: &Boards) -> String {
    let id = canonical_id(row);
    let raw = row["id"].as_str().unwrap_or("");
    if !boards.seats.contains_key(&id) && boards.seats.contains_key(raw) {
        raw.to_string()
    } else {
        id
    }
}

/// Whether this store holds the seat `row`: a Claude Code seat's board, or a session's row. A seat
/// on another box is not here, and no local read answers for it.
pub(super) fn seat_here(
    server: &Server,
    row: &Value,
    kind: &str,
    boards: &Boards,
    host: &str,
) -> bool {
    let raw = row["id"].as_str().unwrap_or("");
    let held = if kind == "cc-seat" {
        boards.seats.contains_key(&canonical_id(row)) || boards.seats.contains_key(raw)
    } else {
        boards.rows.contains_key(&session_of(row))
    };
    is_local(&seat_box(row, host), server, host, held)
}

/// Every job one Claude Code seat recorded: under its own key - its board's - and under the
/// handle its bridge spoke by for a row written before the two were one name, deduplicated so a
/// handle both hold is the seat's own key's.
pub(super) fn seat_job_rows(
    store: &letibot_tokencore::store::Store,
    key: &str,
    handle: &str,
) -> Vec<letibot_tokencore::store::SeatJob> {
    let mut seen: HashSet<String> = HashSet::new();
    let mut out = Vec::new();
    let keys = if handle.is_empty() || handle == key {
        vec![key]
    } else {
        vec![key, handle]
    };
    for k in keys {
        for j in store.seat_jobs(k).unwrap_or_default() {
            if seen.insert(j.handle.clone()) {
                out.push(j);
            }
        }
    }
    out
}

/// Whether a seat is stale: not connected, and its board last written more than [`STALE_AFTER`]
/// ago. A seat with no board write is not: an unknown is not an age.
pub(super) fn is_stale(connected: bool, board_updated: Option<u64>, now: u64) -> bool {
    !connected
        && board_updated.is_some_and(|at| now.saturating_sub(at) > STALE_AFTER.as_millis() as u64)
}

/// The last segment of a workspace path: what the tree is named for. Under both conventions that
/// is the package's own name (`worktrees/<slug>`, `.claude/worktrees/<slug>`, the coordinator's
/// `wt/<slug>`), and for a top-level session it is its project. The directory that only holds the
/// trees, a hidden path, and a session id are not names.
fn tree_name(root: &str) -> Option<String> {
    let tail = root
        .trim_end_matches('/')
        .rsplit('/')
        .next()
        .filter(|t| t.len() >= 3)?;
    if tail.starts_with('.') || tail.starts_with("s-") || matches!(tail, "worktrees" | "target") {
        return None;
    }
    Some(tail.to_string())
}

/// What a listing calls a session: the tree it works in (the package's own name) before its
/// title, because a title is the first five words of the brief and a dozen packages given the
/// same brief share one. The id's tail is what is left when neither is known.
fn session_label(id: &str, title: Option<&str>, root: Option<&str>) -> String {
    root.and_then(tree_name)
        .or_else(|| {
            title
                .map(str::trim)
                .filter(|t| !t.is_empty())
                .map(str::to_string)
        })
        .unwrap_or_else(|| letibot_room::chat::short_id(id))
}

/// Whether a seat has not been heard from for a day. An unknown age is not an age: a seat with no
/// measurement stays listed, because `gone` is a claim about time and not the absence of one.
fn seat_is_gone(seen_ms: u64, in_turn: bool, now: u64) -> bool {
    !in_turn && seen_ms > 0 && now.saturating_sub(seen_ms) > GONE_AFTER.as_millis() as u64
}

/// Whether the default listing shows a row: the room's own infrastructure and a seat nobody has
/// heard from for a day are the two it does not.
fn listed_by_default(seat: &Value) -> bool {
    seat["infra"] != json!(true) && seat["gone"] != json!(true)
}

/// Every key a connected seat answers to - its id and its principal - or `None` when the roster
/// cannot be read, which is no evidence that anyone is gone.
pub(super) fn connected_seats(server: &Server) -> Option<HashSet<String>> {
    let who = server.rooms.who_rows(true).ok()?;
    let mut out = HashSet::new();
    for row in who["rows"].as_array().into_iter().flatten() {
        if row["connected"].as_bool().unwrap_or(false) {
            out.insert(canonical_id(row));
            if let Some(raw) = row["id"].as_str() {
                out.insert(raw.to_string());
            }
        }
    }
    Some(out)
}

/// When a Claude Code seat's board was last written; `None` for a session or a board elsewhere.
fn board_updated(kind: &str, row: &Value, boards: &Boards, local: bool) -> Option<u64> {
    if !local || kind != "cc-seat" {
        return None;
    }
    let raw = row["id"].as_str().unwrap_or("");
    boards
        .seat_updated
        .get(&canonical_id(row))
        .or_else(|| boards.seat_updated.get(raw))
        .copied()
}

/// Whether a row is still work: finished and struck-off rows are the board's history.
pub(super) fn is_open(row: &TodoItem) -> bool {
    !matches!(row.status, TodoStatus::Completed | TodoStatus::Cancelled)
}

/// One row as the routes spell it: the stored row, plus `changed_ms` when its time is known.
fn row_json(row: &TodoItem, changed: Option<&RowChanged>) -> Value {
    let mut v = serde_json::to_value(row).unwrap_or(Value::Null);
    if let Some(at) = changed.and_then(|c| c.get(&row.content))
        && let Some(obj) = v.as_object_mut()
    {
        obj.insert("changed_ms".into(), json!(at));
    }
    v
}

pub(super) fn rows_json(rows: &[TodoItem], changed: Option<&RowChanged>) -> Value {
    Value::Array(rows.iter().map(|r| row_json(r, changed)).collect())
}

fn open_rows_json(rows: &[TodoItem], changed: Option<&RowChanged>) -> Value {
    Value::Array(
        rows.iter()
            .filter(|r| is_open(r))
            .map(|r| row_json(r, changed))
            .collect(),
    )
}

/// What a `job` or `pid` wait's process is doing now, as the store and the process table say.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct WaitState {
    /// `running`, `ended`, or `unknown` for a handle this board's store has no record of.
    pub state: &'static str,
    /// The exit code, when the process exited and it was recorded.
    pub exit_code: Option<i32>,
    /// The store's own word for how it ended (`exited 1`, `killed by a signal`).
    pub detail: Option<String>,
}

/// One job's state from its stored word, `alive` saying whether its process is still up when the
/// store says `running` (`None` when there is no process to look at).
fn job_wait_state(word: &str, alive: Option<bool>) -> WaitState {
    if word == "running" {
        return match alive {
            Some(false) => WaitState {
                state: "ended",
                exit_code: None,
                detail: Some("gone (no exit was recorded)".into()),
            },
            _ => WaitState {
                state: "running",
                exit_code: None,
                detail: None,
            },
        };
    }
    WaitState {
        state: "ended",
        exit_code: word
            .strip_prefix("exited ")
            .and_then(|c| c.trim().parse().ok()),
        detail: Some(word.to_string()),
    }
}

/// One recorded job: its handle, its stored word, and its pid and start when known.
type JobRow = (String, String, Option<(u32, u64)>);

/// The job and process records a board's waits are read against: a seat's own jobs, with pid and
/// start, or a session's, by handle.
#[derive(Default)]
pub(super) struct JobFacts {
    jobs: Vec<JobRow>,
}

impl JobFacts {
    /// `key` is what the board is filed under and `handle` the principal the seat speaks as. A
    /// Claude Code seat's jobs are filed under its seat key - its board's - and a row a bridge
    /// wrote before the two were one name is under its handle (`cc@<project>`), so both are read
    /// and the seat key wins on a handle both hold.
    fn read(server: &Server, kind: &str, key: &str, handle: &str) -> Self {
        let mut out = JobFacts::default();
        let table = if kind == "cc-seat" { "seat_job" } else { "job" };
        let Ok(store) = crate::store::open_read(&server.store, table, None) else {
            return out;
        };
        if kind == "cc-seat" {
            for j in seat_job_rows(&store, key, handle) {
                out.jobs.push((j.handle, j.state, Some((j.pid, j.start))));
            }
        } else {
            for j in store.jobs(key).unwrap_or_default() {
                out.jobs.push((j.handle, j.state, None));
            }
        }
        out
    }

    fn job(&self, handle: &str, alive: impl Fn(u32, u64) -> bool) -> WaitState {
        match self.jobs.iter().find(|(h, _, _)| h == handle) {
            Some((_, word, proc_)) => {
                job_wait_state(word, proc_.map(|(pid, start)| alive(pid, start)))
            }
            None => WaitState {
                state: "unknown",
                exit_code: None,
                detail: None,
            },
        }
    }

    fn pid(&self, pid: u32, start: u64, alive: impl Fn(u32, u64) -> bool) -> WaitState {
        if alive(pid, start) {
            return WaitState {
                state: "running",
                exit_code: None,
                detail: None,
            };
        }
        let recorded = self
            .jobs
            .iter()
            .find(|(_, _, p)| p.is_some_and(|(p, s)| p == pid && (start == 0 || s == start)));
        match recorded {
            Some((_, word, _)) if word != "running" => job_wait_state(word, Some(false)),
            _ => WaitState {
                state: "ended",
                exit_code: None,
                detail: None,
            },
        }
    }
}

/// Add each `job` and `pid` wait's live state to rows already spelled by [`rows_json`].
pub(super) fn add_wait_states(
    rows: &mut Value,
    stored: &[TodoItem],
    facts: &JobFacts,
    alive: impl Fn(u32, u64) -> bool + Copy,
) {
    let Some(rows) = rows.as_array_mut() else {
        return;
    };
    for (v, row) in rows.iter_mut().zip(stored) {
        let Some(needs) = v.get_mut("needs").and_then(Value::as_array_mut) else {
            continue;
        };
        for (nv, need) in needs.iter_mut().zip(&row.needs) {
            let state = match need {
                TodoNeed::Job { handle } => facts.job(handle, alive),
                TodoNeed::Pid { pid, start } => facts.pid(*pid, *start, alive),
                _ => continue,
            };
            nv["state"] = json!(state.state);
            if let Some(code) = state.exit_code {
                nv["exit_code"] = json!(code);
            }
            if let Some(detail) = state.detail {
                nv["detail"] = json!(detail);
            }
        }
    }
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
    let session = session_of(row);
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
    let changed = board_changed(kind, row, boards);
    let live = row["connected"].as_bool().unwrap_or(false);
    let updated = board_updated(kind, row, boards, local);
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
        "live": live,
        "who": who_line,
        "open_rows": open.map(|r| open_rows_json(r, changed)).unwrap_or(Value::Null),
        "last_activity_ms": last,
        "stale": is_stale(live, updated, super::now_ms()),
    });
    if let Some(at) = updated {
        out["updated_ms"] = json!(at);
    }
    super::capability::add_to(&mut out, &row["seat"]);
    if kind == "session" && local {
        super::capability::add_wall(&mut out, boards.rows.get(&session_of(row)));
    }
    // The room's own infrastructure - the coordinator's session and the agents it dials in for a
    // tag - is not a seat a person started, so the default listing leaves it out. `?all=1` shows it.
    out["infra"] = json!(letibot_room::lease::is_coordinator_session(&session));
    // What a listing folds packages by: how many seats this one started, and - when it is itself
    // somebody's package - whose. `parent` is spelled the way an `id` is, so the two rows join.
    out["children_count"] = json!(boards.children.get(&session).copied().unwrap_or(0));
    if let Some(parent) = boards
        .rows
        .get(&session)
        .and_then(|s| s.parent_session_id.as_deref())
    {
        out["parent"] = json!(SeatId::of_session(&box_, parent).to_string());
    }
    // A seat nobody has heard from for a day is not one anybody is working with, whatever state it
    // last reported. Its own facts are the age; this box's store only speaks for a seat here. The
    // coordinator's own verdict is folded in because one age exists nowhere else: another box's
    // seat whose last call failed keeps that instant in its forwarded state, which this store
    // never reads, and it stayed on the list a week after it stopped.
    let seen = row["seat"]["last_activity_ms"]
        .as_u64()
        .filter(|at| *at > 0)
        .or(last)
        .unwrap_or(0);
    out["gone"] = json!(
        seat_is_gone(
            seen,
            out["state"].as_str() == Some("in_turn"),
            super::now_ms(),
        ) || row["gone"].as_bool().unwrap_or(false)
    );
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
    // The tree it works in is the package's own name; its title is the first five words of the
    // brief it was given, which a dozen packages given the same brief all share.
    let label = session_label(
        &session.id,
        session.title.as_deref(),
        Some(session.workspace_root.as_str()),
    );
    let name = handle_of(&label, host);
    let parent_id = session.parent_session_id.as_deref().unwrap_or("");
    let parent = if parent_id.is_empty() {
        String::new()
    } else {
        handle_of(&letibot_room::chat::short_id(parent_id), host)
    };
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
        "open_rows": open_rows_json(open, boards.session_changed.get(&session.id)),
        "last_activity_ms": (session.last_activity_ms > 0).then_some(session.last_activity_ms as u64),
        "subagent": true,
        // The fold key: the parent's seat id, the same string the parent's own row carries as `id`.
        "parent": (!parent_id.is_empty())
            .then(|| SeatId::of_session(host, parent_id).to_string()),
        "children_count": boards.children.get(&session.id).copied().unwrap_or(0),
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
        // The seats board is a listing: one daemon read per moment, not one per page load.
        for brief in crate::fleet::briefs_cached(&socket, "", crate::fleet::ATTACH_TIMEOUT)
            .map(|(b, _)| b)
            .unwrap_or_default()
        {
            if brief.live {
                out.insert(brief.session_id);
            }
        }
    }
    out
}

/// Each seat the coordinator knows: its `who` row and its `GET /v1/seats` row, with `project` added.
pub(super) fn seat_rows(
    server: &Server,
    boards: &Boards,
) -> Result<Vec<(Value, Value)>, rooms::RoomError> {
    let who = server.rooms.who_rows(true)?;
    let host = seat_host();
    let projector = super::projects::Projector::of_server(server);
    let mut out = Vec::new();
    for row in who["rows"].as_array().into_iter().flatten() {
        if let Some(mut seat) = seat_row(row, server, boards, &host) {
            seat["project"] = json!(projector.of_who_row(row, &boards.rows).map(|p| p.name));
            out.push((row.clone(), seat));
        }
    }
    Ok(out)
}

/// `GET /v1/seats?all=1` (owner-only): every seat the coordinator knows, with what it is doing,
/// its open board rows and when it was last active. Packages and the room's own infrastructure are
/// added only with `?all=1`; the default list is the seats a person is working with, and each row
/// carries `parent`, `children_count`, `infra` and `gone` so a listing can fold without guessing.
pub fn list_route(stream: &mut TcpStream, server: &Server, path_and_query: &str) {
    let all = query_flag(path_and_query, "all");
    let boards = boards(server);
    let mut out: Vec<Value> = match seat_rows(server, &boards) {
        Ok(rows) => rows.into_iter().map(|(_, seat)| seat).collect(),
        Err(why) => return room_error(stream, &why),
    };
    // The default list is the seats a person is working with: not the room's own infrastructure,
    // and not a seat nobody has heard from in a day. `?all=1` shows both - nothing here is
    // deleted, and a seat that comes back is listed again on the report that proves it.
    if !all {
        out.retain(listed_by_default);
    }
    let host = seat_host();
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
pub(super) fn find_seat(server: &Server, id: &str) -> Result<Option<Value>, rooms::RoomError> {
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

pub(super) fn no_seat_said(id: &str) -> String {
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
    let mut rows_out = rows_json(&rows, board_changed(kind, &row, &boards));
    let key = if kind == "cc-seat" {
        seat_board_key(&row, &boards)
    } else {
        session_of(&row)
    };
    // The principal the seat speaks as: what a Claude Code seat's jobs were filed under before
    // its seat key, and still the answer for a bridge that has not restarted since.
    let handle = row["id"].as_str().unwrap_or("");
    let facts = JobFacts::read(server, kind, &key, handle);
    add_wait_states(&mut rows_out, &rows, &facts, procs::alive_edge);
    let updated = board_updated(kind, &row, &boards, true);
    let live = row["connected"].as_bool().unwrap_or(false);
    reply::json(
        stream,
        200,
        None,
        &json!({
            "seat": canonical_id(&row),
            "rows": rows_out,
            "updated_ms": updated,
            "stale": is_stale(live, updated, super::now_ms()),
        }),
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

// ----------------------------------------------------------------------------------------------
// the two write routes: an answer to a row's question, and a state moved on the operator's row
// ----------------------------------------------------------------------------------------------

/// The answer a row's question takes, from the body of `POST /v1/seats/{id}/todos/answer`, in the
/// words `POST /v1/cards/answer` already speaks: `content` is the row's exact words, `question` the
/// edge being answered, and one of `choice` (1-based, with an optional `note`), `text` or `abstain`.
/// Two of them together are refused before any board is read: which half a person meant is not
/// the route's to decide.
fn answer_of(v: &Value) -> Result<(String, String, QuestionAnswer), Refusal> {
    let bad = |why: &str| (400u16, "invalid_request".to_string(), why.to_string());
    let content = v["content"]
        .as_str()
        .map(str::trim)
        .filter(|c| !c.is_empty())
        .ok_or_else(|| bad("`content` is required: the row's exact words"))?
        .to_string();
    let question = v["question"]
        .as_str()
        .map(str::trim)
        .filter(|q| !q.is_empty())
        .ok_or_else(|| {
            bad("`question` is required: the question the row waits on, as its `needs` spell it")
        })?
        .to_string();
    let choice = match v.get("choice") {
        None | Some(Value::Null) => None,
        Some(Value::Number(n)) => match n.as_u64() {
            Some(n) if n >= 1 => Some(usize::try_from(n - 1).unwrap_or(usize::MAX)),
            _ => {
                return Err(bad(
                    "`choice` is a number from 1: the option's place in the question's list",
                ));
            }
        },
        Some(_) => {
            return Err(bad(
                "`choice` is a number from 1: the option's place in the question's list",
            ));
        }
    };
    let text = v["text"].as_str().map(str::trim).filter(|t| !t.is_empty());
    let note = v["note"].as_str().map(str::trim).filter(|t| !t.is_empty());
    let abstain = v["abstain"].as_bool().unwrap_or(false);
    let answer = if abstain {
        if choice.is_some() || text.is_some() || note.is_some() {
            return Err(bad(
                "`abstain` stands alone: it carries no `choice`, `note` or `text`",
            ));
        }
        QuestionAnswer::abstaining()
    } else if let Some(i) = choice {
        if text.is_some() {
            return Err(bad("send `choice` or `text`, not both"));
        }
        let mut answer = QuestionAnswer::choosing(i);
        answer.note = note.map(str::to_string);
        answer
    } else if let Some(text) = text {
        if note.is_some() {
            return Err(bad(
                "`note` qualifies a `choice`: send a choice with a note, or text on its own",
            ));
        }
        QuestionAnswer::free(text)
    } else {
        return Err(bad(
            "`choice`, `text` or `abstain` is required: the answer itself",
        ));
    };
    Ok((content, question, answer))
}

/// A seat a write route addresses, and the board it acts on: the stable id the answer names, the
/// kind, and for a session seat its row in this store (the socket its daemon answers on).
struct SeatBoard {
    seat: String,
    session: Option<String>,
    /// The key the board is stored under: a cc seat's own, a session seat's session id.
    key: String,
    stored: Option<StoredSession>,
    /// The board as this store holds it - the whole of a cc seat's, the stored copy of a
    /// session's, whose live board is its daemon's.
    rows: Vec<TodoItem>,
}

/// The seat `id` names and the board a write acts on, or `None` once the refusal is on the wire:
/// the same three answers every seat route gives (`no_seat`, `no_board`, a dark coordinator).
fn board_to_write(stream: &mut TcpStream, server: &Server, id: &str) -> Option<SeatBoard> {
    let row = match find_seat(server, id) {
        Ok(Some(row)) => row,
        Ok(None) => {
            api_error(stream, 404, "no_seat", &no_seat_said(id));
            return None;
        }
        Err(why) => {
            room_error(stream, &why);
            return None;
        }
    };
    let Some(kind) = seat_kind(&row) else {
        api_error(stream, 404, "no_seat", &no_seat_said(id));
        return None;
    };
    let host = seat_host();
    let box_ = seat_box(&row, &host);
    let boards = boards(server);
    let raw = row["id"].as_str().unwrap_or("");
    let seat_id = canonical_id(&row);
    let session = (kind == "session").then(|| session_of(&row));
    let held = match &session {
        Some(session) => boards.rows.contains_key(session),
        None => boards.seats.contains_key(&seat_id) || boards.seats.contains_key(raw),
    };
    if !is_local(&box_, server, &host, held) {
        api_error(stream, 404, "no_board", &no_board_said(id, &box_));
        return None;
    }
    let (key, stored, rows) = match &session {
        Some(session) => (
            session.clone(),
            boards.rows.get(session).cloned(),
            boards.sessions.get(session).cloned().unwrap_or_default(),
        ),
        None => {
            let key = if boards.seats.contains_key(&seat_id) || !boards.seats.contains_key(raw) {
                seat_id.clone()
            } else {
                raw.to_string()
            };
            (
                key.clone(),
                None,
                boards.seats.get(&key).cloned().unwrap_or_default(),
            )
        }
    };
    Some(SeatBoard {
        seat: seat_id,
        session,
        key,
        stored,
        rows,
    })
}

fn no_row_said(content: &str) -> String {
    format!(
        "the board holds no row with those exact words: `GET …/todos` lists the ones it does \
         (`{content}`)"
    )
}

fn no_question_said(content: &str, question: &str) -> String {
    format!(
        "`{content}` is not waiting on that question any more - the model may have worked it out \
         and taken the wait off, or asked a different one (`{question}`)"
    )
}

fn not_yours_said(by: &TodoBy) -> String {
    let word = serde_json::to_value(by)
        .ok()
        .and_then(|v| v.as_str().map(str::to_string))
        .unwrap_or_else(|| "someone else".to_string());
    format!("that row was written by `{word}`: only a row `by: \"operator\"` is moved from here")
}

/// The reply a stored row keeps for a question it has already been asked and answered.
fn stored_reply(row: &TodoItem, question: &str) -> Option<String> {
    row.needs.iter().find_map(|n| match n {
        TodoNeed::Answered {
            question: q, reply, ..
        } if q.trim() == question => Some(reply.clone()),
        _ => None,
    })
}

/// The options a stored row's open question offers, or `None` when it waits on no such question.
fn stored_options<'a>(row: &'a TodoItem, question: &str) -> Option<&'a [String]> {
    row.needs.iter().find_map(|n| match n {
        TodoNeed::Operator {
            question: q,
            options,
        } if q.trim() == question => Some(options.as_slice()),
        _ => None,
    })
}

fn wire_reply(row: &TodoEntry, question: &str) -> Option<String> {
    row.needs.iter().find_map(|n| match n {
        WireNeed::Answered {
            question: q, reply, ..
        } if q.trim() == question => Some(reply.clone()),
        _ => None,
    })
}

fn wire_options<'a>(row: &'a TodoEntry, question: &str) -> Option<&'a [String]> {
    row.needs.iter().find_map(|n| match n {
        WireNeed::Operator {
            question: q,
            options,
        } if q.trim() == question => Some(options.as_slice()),
        _ => None,
    })
}

/// `POST /v1/seats/{id}/todos/answer` (owner-only): the operator's answer to the question a board
/// row waits on - the act the TUI's question card performs (`ClientFrame::AnswerTodo`), and never a
/// chat message, which answers nothing. A session seat's answer goes through its daemon while the
/// session is open there, and onto the stored board when it is not, as a relayed card's answer
/// does; a Claude Code seat's board is the store's, which its bridge adopts. A question already
/// answered answers `200` with `already: true` and the reply that stands, so a repeat writes
/// nothing; a row that is not waiting on that question is `409 no_question`, a missing row
/// `404 no_row`, and an answer the question's options refuse `400 invalid_answer`.
pub fn todos_answer_route(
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
                "the body must be a JSON object, e.g. {\"content\":\"deploy\",\"question\":\"which \
                 database?\",\"choice\":1}",
            );
        }
        Err(why) => return api_error(stream, 400, "invalid_request", &why),
    };
    let (content, question, answer) = match answer_of(&v) {
        Ok(a) => a,
        Err((status, code, why)) => return api_error(stream, status, &code, &why),
    };
    let Some(board) = board_to_write(stream, server, id) else {
        return;
    };
    let settled = match &board.session {
        Some(session) => {
            answer_a_session(server, &board, session, label, &content, &question, &answer)
        }
        None => answer_a_seat(
            server,
            &board.key,
            board.rows.clone(),
            &content,
            &question,
            &answer,
        ),
    };
    match settled {
        Ok((reply, already)) => reply::json(
            stream,
            200,
            None,
            &json!({
                "seat": board.seat,
                "content": content,
                "question": question,
                "answered": true,
                "already": already,
                "reply": reply,
            }),
        ),
        Err((status, code, why)) => api_error(stream, status, &code, &why),
    }
}

/// Settle an answer on a board as the store holds it and hand the board back: `operator_ask::settle`,
/// the one rule the TUI's card and a relayed card's answer both go through. A question already
/// answered hands back the same rows with `already`, and nothing is written.
fn settle_rows(
    rows: Vec<TodoItem>,
    content: &str,
    question: &str,
    answer: &QuestionAnswer,
) -> Result<(Vec<TodoItem>, String, bool), Refusal> {
    let row = rows
        .iter()
        .find(|r| r.content.trim() == content)
        .ok_or_else(|| (404, "no_row".to_string(), no_row_said(content)))?;
    if let Some(reply) = stored_reply(row, question) {
        return Ok((rows, reply, true));
    }
    let options = stored_options(row, question).ok_or_else(|| {
        (
            409,
            "no_question".to_string(),
            no_question_said(content, question),
        )
    })?;
    answer
        .validate(options.len())
        .map_err(|defect| (400, "invalid_answer".to_string(), defect.to_string()))?;
    let board = TodoBoard::new(rows);
    let ask = board
        .operator_ask(content, question)
        .map_err(|why| (409, "no_question".to_string(), why))?;
    let reply = letibot_harnessd::operator_ask::reply_words(&ask, answer);
    letibot_harnessd::operator_ask::settle(&board, &ask.content, &ask.question, answer)
        .map_err(|why| (409, "no_question".to_string(), why))?;
    let rows = board.snapshot();
    let reply = rows
        .iter()
        .find(|r| r.content.trim() == content)
        .and_then(|r| stored_reply(r, question))
        .unwrap_or(reply);
    Ok((rows, reply, false))
}

/// A Claude Code seat's board: written in the store the bridge keeps, and the bridge adopts the
/// answer on its next sweep (`Seat::adopt_answers`), which is what wakes the seat.
fn answer_a_seat(
    server: &Server,
    key: &str,
    rows: Vec<TodoItem>,
    content: &str,
    question: &str,
    answer: &QuestionAnswer,
) -> Result<(String, bool), Refusal> {
    let (rows, reply, already) = settle_rows(rows, content, question, answer)?;
    if !already {
        let store = crate::store::open(&server.store, "seat_todo", None)
            .map_err(|why| (500, "store_unwritable".to_string(), why))?;
        store
            .put_seat_todos(key, &rows)
            .map_err(|why| (500, "store_unwritable".to_string(), why.to_string()))?;
    }
    Ok((reply, already))
}

/// A session seat: while its daemon holds the session the answer is the TUI head's own frame
/// (`AnswerTodo`, applied by the daemon and told to the model); when it does not, the stored board
/// is settled the way a relayed card's answer is, and the session reads it when it next opens -
/// unless another live process holds the session, and then the board is that process's.
fn answer_a_session(
    server: &Server,
    board: &SeatBoard,
    session: &str,
    label: &str,
    content: &str,
    question: &str,
    answer: &QuestionAnswer,
) -> Result<(String, bool), Refusal> {
    let stored = board.stored.as_ref().ok_or_else(|| {
        (
            404,
            "no_board".to_string(),
            no_board_said(&board.seat, &server.host),
        )
    })?;
    let socket = session_socket(server, stored);
    let identity = super::head_identity(label);
    match super::attach_live(&socket, session, &identity) {
        Ok(mut live) => {
            let settled = answer_live(&mut live, content, question, answer.clone());
            live.detach();
            settled
        }
        Err(_) => {
            let store = crate::store::open(&server.store, "session", None)
                .map_err(|why| (500, "store_unwritable".to_string(), why))?;
            if let Some(holder) = letibot_harnessd::writer::holder(&store, session)
                .map_err(|why| (500, "store_unreadable".to_string(), why))?
            {
                return Err((
                    409,
                    "held_elsewhere".to_string(),
                    held_said(server, session, &holder),
                ));
            }
            let rows = store
                .todos(session)
                .map_err(|why| (500, "store_unreadable".to_string(), why.to_string()))?;
            let (rows, reply, already) = settle_rows(rows, content, question, answer)?;
            if !already {
                store
                    .put_todos(session, &rows)
                    .map_err(|why| (500, "store_unwritable".to_string(), why.to_string()))?;
            }
            Ok((reply, already))
        }
    }
}

/// The socket of the daemon serving `stored`'s folder, where its session is attached.
fn session_socket(server: &Server, stored: &StoredSession) -> std::path::PathBuf {
    crate::daemon::socket_in(
        &server.rundir,
        &crate::daemon::key(Path::new(&stored.workspace_root)),
    )
}

/// Why a held session's board was not written, in the words the resume door's refusal uses.
fn held_said(
    server: &Server,
    session: &str,
    holder: &letibot_tokencore::store::writers::SessionWriter,
) -> String {
    let head = letibot_tools::lifecycle::daemon_records_in(&server.rundir)
        .into_iter()
        .find(|(_, _, pid, _)| *pid == Some(holder.pid))
        .map(|(_, ws, _, _)| ws);
    match head {
        Some(ws) => format!(
            "session {session} is held by the daemon of {ws} (pid {}, on {}), and its board is \
             that process's: answer it there",
            holder.pid, holder.host
        ),
        None => format!(
            "session {session} is held by pid {} on {}, and its board is that process's: nothing \
             was written",
            holder.pid, holder.host
        ),
    }
}

/// The answer on a session its daemon holds: validated against the row's own options, sent as the
/// TUI's `AnswerTodo`, and read back off the board before it is said to have landed - the daemon
/// applies it in its worker or at the running turn's next boundary, and a refusal is said, not
/// guessed at.
fn answer_live(
    live: &mut super::Live,
    content: &str,
    question: &str,
    answer: QuestionAnswer,
) -> Result<(String, bool), Refusal> {
    let rows = super::read_board(live).map_err(|why| (502, "no_daemon".to_string(), why))?;
    let row = rows
        .iter()
        .find(|e| e.content.trim() == content)
        .ok_or_else(|| (404, "no_row".to_string(), no_row_said(content)))?;
    if let Some(reply) = wire_reply(row, question) {
        return Ok((reply, true));
    }
    let options = wire_options(row, question).ok_or_else(|| {
        (
            409,
            "no_question".to_string(),
            no_question_said(content, question),
        )
    })?;
    answer
        .validate(options.len())
        .map_err(|defect| (400, "invalid_answer".to_string(), defect.to_string()))?;
    let req = live
        .client
        .answer_todo(&row.content, question, answer)
        .map_err(|e| {
            (
                502,
                "no_daemon".to_string(),
                format!("sending the answer: {e}"),
            )
        })?;
    wait_answered(live, &req, content, question)
}

/// Read the board until the row carries the answer, within the board routes' patience. A `Rejected`
/// for the answer itself is the daemon's refusal; the board is asked again until it moves.
fn wait_answered(
    live: &mut super::Live,
    req: &str,
    content: &str,
    question: &str,
) -> Result<(String, bool), Refusal> {
    let until = Instant::now() + super::BOARD_PATIENCE;
    loop {
        let left = until.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err((
                504,
                "no_answer".to_string(),
                format!(
                    "the session did not take the answer within {:?}; the frame was sent once and \
                     may still apply",
                    super::BOARD_PATIENCE
                ),
            ));
        }
        live.client.list_todos().map_err(|e| {
            (
                502,
                "no_daemon".to_string(),
                format!("asking for the board: {e}"),
            )
        })?;
        // One read: the board's answer, or the daemon's refusal of the answer itself, within a
        // slice of the patience - then the board is asked again until it moves.
        let read_until = (Instant::now() + Duration::from_millis(200)).min(until);
        let read = loop {
            let left = read_until.saturating_duration_since(Instant::now());
            if left.is_zero() {
                break None;
            }
            match live.rx.recv_timeout(left) {
                Ok(Inbound::Frame(ServerFrame::Todos {
                    session_id, todos, ..
                })) if session_id == live.session => break Some(todos),
                Ok(Inbound::Frame(ServerFrame::Rejected {
                    client_request_id,
                    reason,
                    ..
                })) if client_request_id == req => {
                    return Err((
                        502,
                        "refused".to_string(),
                        format!("the daemon refused the answer: {reason}"),
                    ));
                }
                Ok(_) => {}
                Err(RecvTimeoutError::Timeout) => break None,
                Err(RecvTimeoutError::Disconnected) => {
                    return Err((
                        502,
                        "no_daemon".to_string(),
                        "the daemon went away before the board showed the answer".to_string(),
                    ));
                }
            }
        };
        if let Some(reply) = read
            .as_deref()
            .unwrap_or_default()
            .iter()
            .find(|e| e.content.trim() == content)
            .and_then(|e| wire_reply(e, question))
        {
            return Ok((reply, false));
        }
        // The worker applies the answer between turns, or the running turn at its next boundary:
        // ask again shortly, not in a tight loop.
        std::thread::sleep(Duration::from_millis(20).min(left));
    }
}

/// `PATCH /v1/seats/{id}/todos {"content","status"}` (owner-only): the state of one of the
/// operator's own rows - `completed` to mark it done, `pending` to open it again - the act the
/// TUI's `x` toggle and `/todo done N` perform. On a Claude Code seat a model's row takes only
/// `postponed` and back to `pending` (`/todo postpone`); any other move of it is `403 not_yours`.
/// A row the board lacks is `404 no_row`; a row already in that state is accepted again with
/// `changed: false` and nothing is written. A session seat's half is replaced through
/// its daemon (`502 no_daemon` when none stands); a Claude Code seat's row is dropped in its
/// bridge's filed folder and joins the board on its next sweep. `202`, because the write is
/// accepted and `GET …/todos` is where it is read back.
pub fn todos_move_route(
    stream: &mut TcpStream,
    server: &Server,
    id: &str,
    label: &str,
    body: &[u8],
) {
    let v = match json_body(body) {
        Ok(v) => v,
        Err(why) => return api_error(stream, 400, "invalid_request", &why),
    };
    let content = match super::row_words(&v) {
        Ok(content) => content,
        Err(why) => return api_error(stream, 400, "no_content", &why),
    };
    let status = match super::row_status(&v) {
        Ok(status) => status,
        Err(why) => return api_error(stream, 400, "bad_status", &why),
    };
    let Some(board) = board_to_write(stream, server, id) else {
        return;
    };
    let moved = match &board.session {
        Some(session) => move_a_session(server, &board, session, label, &content, status),
        None => move_a_seat(server, &board.key, &board.rows, &content, status),
    };
    match moved {
        Ok(changed) => reply::json(
            stream,
            202,
            None,
            &json!({
                "accepted": true,
                "changed": changed,
                "seat": board.seat,
                "content": content,
                "status": status,
                "by": "operator",
            }),
        ),
        Err((status, code, why)) => api_error(stream, status, &code, &why),
    }
}

/// A session seat's row through its daemon: the session board's own move (`move_operator_row`,
/// the frame the TUI's pane sends), with the row's state read first so a repeat sends nothing.
fn move_a_session(
    server: &Server,
    board: &SeatBoard,
    session: &str,
    label: &str,
    content: &str,
    status: letibot_sessionlog::event::TodoStatus,
) -> Result<bool, Refusal> {
    let stored = board.stored.as_ref().ok_or_else(|| {
        (
            404,
            "no_board".to_string(),
            no_board_said(&board.seat, &server.host),
        )
    })?;
    let socket = session_socket(server, stored);
    if !crate::daemon::is_up(&socket) {
        return Err((
            502,
            "no_daemon".to_string(),
            format!("`{session}` has no daemon standing, so its board cannot be moved"),
        ));
    }
    let identity = super::head_identity(label);
    let mut live = super::attach_live(&socket, session, &identity)
        .map_err(|why| (502, "no_daemon".to_string(), why))?;
    let same = super::read_board(&mut live)
        .map_err(|why| (502, "no_daemon".to_string(), why))
        .map(|rows| {
            rows.iter().any(|e| {
                e.content.trim() == content
                    && e.by == letibot_sessionlog::event::TodoBy::Operator
                    && e.status == status
            })
        });
    let moved = match same {
        Ok(true) => Ok(false),
        Ok(false) => super::move_operator_row(&mut live, content, status).map(|()| true),
        Err(why) => Err(why),
    };
    live.detach();
    moved
}

/// A Claude Code seat's row: the author checked against the stored board, then the move dropped in
/// the bridge's filed folder, which its sweep adopts onto the board it owns.
fn move_a_seat(
    server: &Server,
    key: &str,
    rows: &[TodoItem],
    content: &str,
    status: letibot_sessionlog::event::TodoStatus,
) -> Result<bool, Refusal> {
    let row = rows
        .iter()
        .find(|r| r.content.trim() == content)
        .ok_or_else(|| (404, "no_row".to_string(), no_row_said(content)))?;
    let status: TodoStatus = serde_json::from_value(json!(status)).unwrap_or(TodoStatus::Pending);
    if row.by != TodoBy::Operator && !aside_move(row, status) {
        return Err((403, "not_yours".to_string(), not_yours_said(&row.by)));
    }
    if row.status == status || move_already_filed(server, key, content, status) {
        return Ok(false);
    }
    crate::seat::file_move(&server.store, key, content, status)
        .map_err(|why| (502, "no_board".to_string(), why))?;
    Ok(true)
}

/// The operator's one door on a model's row: set it aside, or put a row set aside back. The TUI's
/// `/todo postpone <words>`; the words and every other state stay the model's.
fn aside_move(row: &TodoItem, status: TodoStatus) -> bool {
    match status {
        TodoStatus::Postponed => {
            !matches!(row.status, TodoStatus::Completed | TodoStatus::Cancelled)
        }
        TodoStatus::Pending => row.status == TodoStatus::Postponed,
        _ => false,
    }
}

/// A move already filed for this row and state and not yet taken by the bridge's sweep: a second
/// `PATCH` inside that second is the same act, not a second file.
fn move_already_filed(server: &Server, key: &str, content: &str, status: TodoStatus) -> bool {
    let Ok(entries) = std::fs::read_dir(crate::seat::filed_dir(&server.store, key)) else {
        return false;
    };
    let word = json!(status).as_str().map(str::to_string);
    entries
        .flatten()
        .filter(|e| e.path().extension().is_some_and(|x| x == "json"))
        .filter_map(|e| std::fs::read(e.path()).ok())
        .filter_map(|b| serde_json::from_slice::<Value>(&b).ok())
        .any(|act| {
            act["content"].as_str().is_some_and(|c| c.trim() == content)
                && act["status"].as_str().map(str::to_string) == word
        })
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

/// `GET /v1/seats/{id}/messages?since=&last=&before=` (owner-only): the operator's DM thread with
/// one seat. A read in the room's own rule: it moves no cursor and marks nothing seen.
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
    let before = match query_number(path_and_query, "before") {
        Ok(before) => before,
        Err(why) => return api_error(stream, 400, "invalid_query", &why),
    };
    let row = match find_seat(server, id) {
        Ok(Some(row)) => row,
        Ok(None) => return api_error(stream, 404, "no_seat", &no_seat_said(id)),
        Err(why) => return room_error(stream, &why),
    };
    let host = seat_host();
    let names = seat_names(&row, &host);
    let history = match server.rooms.read("dm", since, last, None, before) {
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

/// Each board's rows and their change times, by the seat id a client addresses.
type BoardSnapshot = BTreeMap<String, (Vec<TodoItem>, Option<RowChanged>)>;

/// Every board in this store, keyed by the seat id a client addresses: a bridge's board by the id
/// it wrote under, a session's by the seat id minted for it.
fn board_snapshot(server: &Server, host: &str) -> BoardSnapshot {
    let mut boards = boards(server);
    let mut out = BTreeMap::new();
    for (seat, rows) in std::mem::take(&mut boards.seats) {
        let changed = boards.seat_changed.remove(&seat);
        out.insert(seat, (rows, changed));
    }
    for (session, rows) in std::mem::take(&mut boards.sessions) {
        let changed = boards.session_changed.remove(&session);
        out.insert(
            SeatId::of_session(host, &session).to_string(),
            (rows, changed),
        );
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
                    for (seat, board) in &now {
                        if known.get(seat) == Some(board) {
                            continue;
                        }
                        let (rows, changed) = board;
                        let event =
                            json!({ "seat": seat, "rows": open_rows_json(rows, changed.as_ref()) });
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

#[cfg(test)]
mod tests {
    use super::*;

    const DAY: u64 = 24 * 3600 * 1000;

    #[test]
    fn a_seat_is_stale_only_offline_and_unwritten_for_three_days() {
        let now = 100 * DAY;
        assert!(is_stale(false, Some(now - 4 * DAY), now));
        assert!(!is_stale(true, Some(now - 40 * DAY), now), "connected");
        assert!(!is_stale(false, Some(now - 2 * DAY), now), "fresh");
        assert!(!is_stale(false, None, now), "an unknown is not an age");
    }

    /// A package's tree is its own name. Packages given one brief share the title the daemon
    /// derived from that brief, and the tail of a session id names nobody a person could address.
    #[test]
    fn a_package_is_named_for_its_tree_before_the_brief_it_was_given() {
        assert_eq!(
            session_label(
                "s-1798570000000000001",
                Some("cc letibot d5d one fix"),
                Some("/home/dead/.cache/letibot/wt/decode-tolerant-rows"),
            ),
            "decode-tolerant-rows"
        );
        assert_eq!(
            session_label(
                "s-1798570000000000001",
                Some("the brief's five words"),
                None
            ),
            "the brief's five words",
            "a title is what is left when the tree says nothing"
        );
        assert_eq!(
            session_label("s-1798570000000000001", Some("   "), Some("/build/wt")),
            letibot_room::chat::short_id("s-1798570000000000001"),
            "the directory that holds the trees and a blank title are not names"
        );
    }

    #[test]
    fn a_tree_path_that_is_not_a_name_says_nothing() {
        assert_eq!(tree_name("/a/b/worktrees"), None);
        assert_eq!(tree_name("/a/b/s-1798570000000000001"), None);
        assert_eq!(tree_name("/a/b/.hidden"), None);
        assert_eq!(tree_name(""), None);
        assert_eq!(tree_name("/x/wt/pkg/"), Some("pkg".into()));
    }

    /// A seat that never said its own name is called by the tree it works in; only a seat with no
    /// tree to read falls to the tail of its id.
    #[test]
    fn a_seat_that_never_said_its_name_is_called_by_its_tree() {
        let row = json!({
            "seat_id": "lab2x1/s-1798570000000000001",
            "daemon": {"worktree_root": "/home/dead/.cache/letibot/wt/xmg1-timing-tests"},
        });
        assert_eq!(printed(&row, "lab2x1"), "xmg1-timing-tests@lab2x1");
        let plain = json!({"seat_id": "lab2x1/s-1798570000000000001"});
        assert_eq!(
            printed(&plain, "lab2x1"),
            format!(
                "{}@lab2x1",
                letibot_room::chat::short_id("s-1798570000000000001")
            ),
        );
    }

    /// A day of silence is gone; an unknown age is not an age, and a turn in flight is a seat at
    /// work however old its last measurement is.
    #[test]
    fn a_seat_silent_for_a_day_is_gone() {
        let now = 100 * DAY;
        assert!(seat_is_gone(now - DAY - 1, false, now));
        assert!(!seat_is_gone(now - DAY + 60_000, false, now), "under a day");
        assert!(
            !seat_is_gone(now - 10 * DAY, true, now),
            "a turn in flight is at work"
        );
        assert!(!seat_is_gone(0, false, now), "an unknown age is not an age");
    }

    /// The default list is the seats a person is working with: the room's own agent and a seat
    /// nobody has heard from for a day are left out, everything else stays.
    #[test]
    fn the_default_listing_leaves_out_the_rooms_own_infrastructure_and_the_gone() {
        assert!(listed_by_default(&json!({})));
        assert!(listed_by_default(&json!({"infra": false, "gone": false})));
        assert!(
            !listed_by_default(&json!({"infra": true})),
            "s-room-lab2x1-cc"
        );
        assert!(
            !listed_by_default(&json!({"gone": true})),
            "silent for a day"
        );
    }

    #[test]
    fn a_jobs_stored_word_reads_as_running_or_ended_with_its_code() {
        assert_eq!(job_wait_state("running", None).state, "running");
        assert_eq!(job_wait_state("running", Some(true)).state, "running");
        let gone = job_wait_state("running", Some(false));
        assert_eq!((gone.state, gone.exit_code), ("ended", None));
        let failed = job_wait_state("exited 2", None);
        assert_eq!((failed.state, failed.exit_code), ("ended", Some(2)));
        let killed = job_wait_state("killed by a signal", None);
        assert_eq!((killed.state, killed.exit_code), ("ended", None));
        assert_eq!(killed.detail.as_deref(), Some("killed by a signal"));
    }

    /// A pid that is gone reads the exit its seat job recorded; a running job whose process is
    /// gone is ended; only `job` and `pid` waits are touched.
    #[test]
    fn job_and_pid_waits_carry_their_state() {
        let facts = JobFacts {
            jobs: vec![
                ("j1".into(), "running".into(), Some((10, 1))),
                ("j2".into(), "exited 0".into(), Some((20, 2))),
                ("j3".into(), "running".into(), None),
            ],
        };
        let alive = |pid: u32, _start: u64| pid == 10;
        let row = TodoItem {
            content: "r".into(),
            status: TodoStatus::Pending,
            by: TodoBy::Model,
            when: None,
            needs: vec![
                TodoNeed::Job {
                    handle: "j1".into(),
                },
                TodoNeed::Pid { pid: 20, start: 2 },
                TodoNeed::Job {
                    handle: "j3".into(),
                },
                TodoNeed::Child { id: "s-x".into() },
            ],
            priority: None,
            raised_by: None,
        };
        let rows = [row];
        let mut v = rows_json(&rows, None);
        add_wait_states(&mut v, &rows, &facts, alive);
        let needs = &v[0]["needs"];
        assert_eq!(needs[0]["state"], "running");
        assert_eq!(needs[1]["state"], "ended");
        assert_eq!(needs[1]["exit_code"], 0);
        assert_eq!(
            needs[2]["state"], "running",
            "a session job the store says runs"
        );
        assert!(
            needs[3].get("state").is_none(),
            "a child wait is left alone"
        );
        assert!(v[0].get("changed_ms").is_none(), "no time, no key");
        let changed: RowChanged = [("r".to_string(), 5)].into();
        assert_eq!(rows_json(&rows, Some(&changed))[0]["changed_ms"], 5);
    }
}
