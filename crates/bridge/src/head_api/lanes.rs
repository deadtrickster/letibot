//! The facts a board row's lane is computed from, read from the store and the daemons' briefs.
//! See `docs/board-lanes.md`.

use std::collections::{BTreeMap, HashSet};
use std::path::Path;

use letibot_sessionlog::event::{QueueSnapshot, TodoEntry, TodoNeed as WireNeed};
use letibot_sessionlog::lane::{
    CloseFacts, LaneFacts, LaneJob, LaneSession, RowLane, lane_of, lane_of_edges, row_blockers,
};
use letibot_tokencore::store::{TodoItem, TodoNeed, TodoStatus};
use letibot_tools::exec::procs;
use serde_json::{Value, json};

use super::Server;
use super::seats::JobFacts;

/// The lane facts of one board read, held whole so the row loop borrows one set.
pub(super) struct Facts {
    snap: QueueSnapshot,
    sessions: Vec<LaneSession>,
    jobs: Vec<LaneJob>,
    now_ms: u64,
}

impl Facts {
    /// Read the facts for the rows whose `child` edges name `children`: the queue snapshot from the
    /// store, the sessions from the daemons' briefs (falling back to the store's last activity), and
    /// the children's jobs from the store.
    pub(super) fn read(server: &Server, children: &HashSet<String>) -> Facts {
        let snap = crate::store::open_read(&server.store, "merge_queue", None)
            .ok()
            .map(|store| letibot_harnessd::mergequeue::snapshot(&store))
            .unwrap_or_default();
        let now_ms = super::now_ms();
        let sessions = session_facts(server, children);
        let jobs = job_facts(server, children, now_ms);
        Facts {
            snap,
            sessions,
            jobs,
            now_ms,
        }
    }

    pub(super) fn facts(&self) -> LaneFacts<'_> {
        LaneFacts {
            sessions: self.sessions.clone(),
            jobs: self.jobs.clone(),
            reviews: &self.snap.reviews,
            merges: &self.snap.merges,
            prs: &[],
            now_ms: self.now_ms,
        }
    }
}

/// The close guard's facts for one board: the lane facts of its children and the queue, and the
/// jobs the board's own seat or session started.
struct BoardFacts<'a> {
    lanes: LaneFacts<'a>,
    jobs: JobFacts,
}

impl CloseFacts for BoardFacts<'_> {
    fn child_running(&self, id: &str) -> Option<bool> {
        self.lanes.child_running(id)
    }

    fn job_running(&self, handle: &str) -> Option<bool> {
        match self.jobs.job(handle, procs::alive_edge).state {
            "running" => Some(true),
            "ended" => Some(false),
            _ => self.lanes.job_running(handle),
        }
    }

    fn queue_open(&self, id: &str) -> Option<bool> {
        self.lanes.queue_open(id)
    }

    fn open_pr(&self, queue: Option<&str>, child: Option<&str>) -> Option<String> {
        self.lanes.open_pr(queue, child)
    }
}

/// What is still open behind a session's row about to be marked done.
pub(super) fn open_work_of_wire(
    server: &Server,
    session: &str,
    row: &TodoEntry,
    board: &[TodoEntry],
) -> Vec<String> {
    let read = Facts::read(server, &children_of_wire(std::slice::from_ref(row)));
    let facts = BoardFacts {
        lanes: read.facts(),
        jobs: JobFacts::read(server, "session", session),
    };
    row_blockers(row, board, &facts)
        .iter()
        .map(|b| b.sentence())
        .collect()
}

/// [`open_work_of_wire`] for a Claude Code seat's stored board.
pub(super) fn open_work_of_items(
    server: &Server,
    seat: &str,
    row: &TodoItem,
    board: &[TodoItem],
) -> Vec<String> {
    let read = Facts::read(server, &children_of_items(std::slice::from_ref(row)));
    let facts = BoardFacts {
        lanes: read.facts(),
        jobs: JobFacts::read(server, "cc-seat", seat),
    };
    letibot_harnessd::todo_close::stored_blockers(row, board, &facts)
}

/// The `child` edges of wire rows.
pub(super) fn children_of_wire(rows: &[TodoEntry]) -> HashSet<String> {
    let mut out = HashSet::new();
    for row in rows {
        for n in &row.needs {
            if let WireNeed::Child { id } = n {
                out.insert(id.clone());
            }
        }
    }
    out
}

/// The `child` edges of stored rows.
pub(super) fn children_of_items(rows: &[TodoItem]) -> HashSet<String> {
    let mut out = HashSet::new();
    for row in rows {
        for n in &row.needs {
            if let TodoNeed::Child { id } = n {
                out.insert(id.clone());
            }
        }
    }
    out
}

/// Add the lane's additive keys to each wire row's JSON: `lane`, and `lane_detail` / `lane_since_ms`
/// when the lane has them.
pub(super) fn add_wire_lanes(rows_json: &mut Value, rows: &[TodoEntry], facts: &LaneFacts<'_>) {
    let Some(arr) = rows_json.as_array_mut() else {
        return;
    };
    for (v, row) in arr.iter_mut().zip(rows) {
        put_lane(v, lane_of(row, facts));
    }
}

/// [`add_wire_lanes`] for stored rows: the same lane rules, read off a `TodoItem`'s edges.
pub(super) fn add_item_lanes(rows_json: &mut Value, rows: &[TodoItem], facts: &LaneFacts<'_>) {
    let Some(arr) = rows_json.as_array_mut() else {
        return;
    };
    for (v, row) in arr.iter_mut().zip(rows) {
        put_lane(v, item_lane(row, facts));
    }
}

fn item_lane(row: &TodoItem, facts: &LaneFacts<'_>) -> Option<RowLane> {
    let mut queue = None;
    let mut child = None;
    for n in &row.needs {
        match n {
            TodoNeed::Queue { id } if queue.is_none() => queue = Some(id.as_str()),
            TodoNeed::Child { id } if child.is_none() => child = Some(id.as_str()),
            _ => {}
        }
    }
    let open = !matches!(
        row.status,
        TodoStatus::Completed | TodoStatus::Cancelled | TodoStatus::Postponed
    );
    lane_of_edges(open, queue, child, facts)
}

fn put_lane(v: &mut Value, lane: Option<RowLane>) {
    let Some(lane) = lane else {
        return;
    };
    let Some(obj) = v.as_object_mut() else {
        return;
    };
    obj.insert("lane".into(), json!(lane.state.as_str()));
    if !lane.detail.is_empty() {
        obj.insert("lane_detail".into(), json!(lane.detail));
    }
    if lane.since_ms > 0 {
        obj.insert("lane_since_ms".into(), json!(lane.since_ms));
    }
}

/// Each child's session fact: the daemon's brief says whether it is generating and when it moved; a
/// session no daemon holds, or no brief names, keeps the store's last activity and is not running.
fn session_facts(server: &Server, children: &HashSet<String>) -> Vec<LaneSession> {
    let mut out = Vec::new();
    if children.is_empty() {
        return out;
    }
    let Ok(store) = crate::store::open_read(&server.store, "session", None) else {
        return out;
    };
    let mut by_ws: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for id in children {
        let Ok(Some(row)) = store.session(id) else {
            continue;
        };
        out.push(LaneSession {
            id: id.clone(),
            running: false,
            last_activity_ms: row.last_activity_ms.max(0) as u64,
        });
        by_ws
            .entry(row.workspace_root.clone())
            .or_default()
            .push(id.clone());
    }
    for (ws, ids) in by_ws {
        let socket = crate::daemon::socket_in(&server.rundir, &crate::daemon::key(Path::new(&ws)));
        if !crate::daemon::is_up(&socket) {
            continue;
        }
        let briefs =
            crate::fleet::briefs(&socket, "", crate::fleet::ATTACH_TIMEOUT).unwrap_or_default();
        for b in briefs {
            if !ids.iter().any(|id| id == &b.session_id) {
                continue;
            }
            if let Some(s) = out.iter_mut().find(|s| s.id == b.session_id) {
                s.running = b.status.running;
                s.last_activity_ms = s.last_activity_ms.max(b.moved_ms).max(b.status.last_ms);
            }
        }
    }
    out
}

/// Each child's stored jobs, as the lane reads them: a running job whose command names `rcheck`.
fn job_facts(server: &Server, children: &HashSet<String>, now: u64) -> Vec<LaneJob> {
    let mut out = Vec::new();
    if children.is_empty() {
        return out;
    }
    let Ok(store) = crate::store::open_read(&server.store, "job", None) else {
        return out;
    };
    for id in children {
        for j in store.jobs(id).unwrap_or_default() {
            out.push(LaneJob {
                session_id: id.clone(),
                handle: j.handle.clone(),
                slug: String::new(),
                command: j.command,
                running: j.state == "running",
                since_ms: now.saturating_sub(j.elapsed_ms),
            });
        }
    }
    out
}
