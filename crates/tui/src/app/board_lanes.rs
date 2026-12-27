//! A board row's lane: the state of the package or merge-queue row it is tied to, computed from
//! the facts this head already holds. See `docs/board-lanes.md`.

use letibot_sessionlog::event::{TodoEntry, TodoNeed};
use letibot_sessionlog::lane::{
    LaneFacts, LaneJob, LaneSession, RowLane, blockers_said, lane_of, row_blockers,
};
use letibot_sessionlog::protocol::JobEntry;

use super::*;

/// A refused close, with the typed door that takes it anyway. `at` is the row's own number.
pub(crate) fn close_refused_said(at: usize, open: &str) -> String {
    format!("row {at} is not done: {open}. `/todo done {at} force <reason>` closes it anyway")
}

/// `N` or `N force <reason>`, the two shapes `/todo done` takes: the number, and the reason when the
/// word `force` is there (empty when nothing follows it).
pub(crate) fn done_words(arg: &str) -> (&str, Option<&str>) {
    let Some((n, rest)) = arg.split_once(char::is_whitespace) else {
        return (arg, None);
    };
    let rest = rest.trim();
    match rest.split_once(char::is_whitespace) {
        Some(("force", reason)) => (n, Some(reason.trim())),
        None if rest == "force" => (n, Some("")),
        _ => (arg, None),
    }
}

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

    /// What is still open behind a row about to be marked done, as one line; `None` lets it close.
    pub(crate) fn close_refusal(&self, t: &TodoEntry) -> Option<String> {
        let open = row_blockers(t, &self.todos, &self.lane_facts());
        if open.is_empty() {
            return None;
        }
        // The pane's own name for a child: a whole session id pushes the reason off a narrow notice.
        let mut said = blockers_said(&open);
        for n in &t.needs {
            if let TodoNeed::Child { id } = n {
                said = said.replace(id.as_str(), &self.wait_label(&WaitOn::Child(id.clone())));
            }
        }
        Some(said)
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
