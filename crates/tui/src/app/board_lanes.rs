//! A board row's lane: the state of the package or merge-queue row it is tied to, computed from
//! the facts this head already holds. See `docs/board-lanes.md`.

use letibot_sessionlog::event::TodoEntry;
use letibot_sessionlog::lane::{LaneFacts, LaneJob, LaneSession, RowLane, lane_of};
use letibot_sessionlog::protocol::JobEntry;

use super::*;

impl App {
    /// The facts a lane is computed from: the queue snapshot, the session list and the job table.
    /// Built once per pane draw, so the lane follows the snapshot the pane already refreshes.
    pub(crate) fn lane_facts(&self) -> LaneFacts<'_> {
        let mut f = LaneFacts::from_snapshot(&self.queues_all, self.now_ms);
        for s in &self.sessions {
            f.sessions.push(LaneSession {
                id: s.session_id.clone(),
                running: s.status.running,
                last_activity_ms: s.moved_ms.max(s.status.last_ms),
            });
        }
        // A child the session list does not carry: the subagent rows still say whether it is
        // generating.
        for s in &self.subagents {
            if !f.sessions.iter().any(|x| x.id == s.session_id) {
                f.sessions.push(LaneSession {
                    id: s.session_id.clone(),
                    running: s.generating,
                    last_activity_ms: s.spawned_ms,
                });
            }
        }
        for j in &self.jobs {
            f.jobs.push(LaneJob {
                session_id: self.job_session(j),
                handle: j.id.clone(),
                slug: j.slug.clone(),
                command: j.command.clone(),
                running: j.running,
                since_ms: self.now_ms.saturating_sub(j.elapsed_ms),
            });
        }
        f
    }

    /// One row's lane, from the facts this head holds.
    pub(crate) fn row_lane(&self, t: &TodoEntry, facts: &LaneFacts<'_>) -> Option<RowLane> {
        lane_of(t, facts)
    }

    /// The session a job belongs to: the child its `child` tag names (a slug or a session id), or
    /// this session for a job the session itself holds.
    fn job_session(&self, j: &JobEntry) -> String {
        if j.child.is_empty() {
            return self.session_id.clone();
        }
        let child = &j.child;
        if let Some(s) = self
            .subagents
            .iter()
            .find(|s| s.session_id == *child || (!s.slug.is_empty() && s.slug == *child))
        {
            return s.session_id.clone();
        }
        if let Some(s) = self
            .sessions
            .iter()
            .find(|s| s.session_id == *child || (!s.slug.is_empty() && s.slug == *child))
        {
            return s.session_id.clone();
        }
        child.clone()
    }
}
