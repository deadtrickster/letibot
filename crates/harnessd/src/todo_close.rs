//! The daemon's close guard for `todo_write`: a row marked done while its work is still open is
//! refused, from the facts this daemon holds. See `docs/board-lanes.md`.

use letibot_sessionlog::lane::{
    CloseEdge, CloseRow, LaneFacts, LaneJob, LaneSession, close_blockers, close_edges, when_job_of,
};
use letibot_tokencore::store::{TodoItem, TodoStatus};
use letibot_tools::builtins::jobs::JobTable;
use letibot_tools::builtins::todo::{ChildTodos, CloseGuard};

use crate::config::StoreAt;

/// The daemon's facts for the close guard: the queue from the store, the children and jobs from
/// the resolvers the tool already holds.
pub struct StoreCloseGuard {
    at: Option<StoreAt>,
}

impl StoreCloseGuard {
    pub fn new(at: Option<StoreAt>) -> Self {
        StoreCloseGuard { at }
    }
}

impl CloseGuard for StoreCloseGuard {
    fn blockers(
        &self,
        row: &TodoItem,
        board: &[TodoItem],
        jobs: Option<&dyn JobTable>,
        children: Option<&dyn ChildTodos>,
    ) -> Vec<String> {
        let wire = crate::harness::Harness::todo_entry(row.clone());
        let edges = close_edges(&wire.needs);
        let when_job = when_job_of(&wire);
        let mut sessions: Vec<LaneSession> = Vec::new();
        let mut lane_jobs: Vec<LaneJob> = Vec::new();
        for edge in &edges {
            match edge {
                CloseEdge::Child(id) => {
                    if let Some(children) = children
                        && let Some(running) = children.child_running(id)
                    {
                        sessions.push(LaneSession {
                            id: id.clone(),
                            running,
                            last_activity_ms: 0,
                        });
                    }
                }
                CloseEdge::Job(handle) => running_job(handle, jobs, &mut lane_jobs),
                _ => {}
            }
        }
        if let Some(handle) = when_job {
            running_job(handle, jobs, &mut lane_jobs);
        }
        let snap = self
            .at
            .as_ref()
            .and_then(|at| at.open_existing().ok())
            .map(|store| crate::mergequeue::snapshot(&store))
            .unwrap_or_default();
        let facts = LaneFacts {
            sessions,
            jobs: lane_jobs,
            reviews: &snap.reviews,
            merges: &snap.merges,
            prs: &[],
            now_ms: now_ms(),
        };
        let rows: Vec<CloseRow<'_>> = board
            .iter()
            .map(|t| CloseRow {
                content: t.content.as_str(),
                done: matches!(
                    t.status,
                    TodoStatus::Completed | TodoStatus::Cancelled | TodoStatus::Postponed
                ),
            })
            .collect();
        close_blockers(true, &edges, when_job, &rows, &facts)
            .iter()
            .map(|b| b.sentence())
            .collect()
    }
}

/// One job edge's fact: the handle the row names is the key `job_running` looks up.
fn running_job(handle: &str, jobs: Option<&dyn JobTable>, out: &mut Vec<LaneJob>) {
    let Some(jobs) = jobs else {
        return;
    };
    let Ok(found) = jobs.look(handle) else {
        return;
    };
    out.push(LaneJob {
        session_id: String::new(),
        handle: handle.to_string(),
        slug: String::new(),
        command: String::new(),
        running: found.running,
        since_ms: 0,
    });
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}
