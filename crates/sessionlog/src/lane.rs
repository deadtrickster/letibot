//! A board row's LANE: the state of the package or merge-queue row it is tied to, computed from
//! facts on every read and never stored. See `docs/board-lanes.md`.

use serde::{Deserialize, Serialize};

use crate::event::{
    MergeGateOutcome, QueueMerge, QueueReview, QueueSnapshot, TodoEntry, TodoNeed, TodoStatus,
};

/// How long a tied fact may stand still before its lane reads `stale`: 2 h.
pub const LANE_STALE_MS: u64 = 2 * 60 * 60 * 1000;

/// The closed set of lane words. See `docs/board-lanes.md`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LaneState {
    Building,
    Checking,
    Red,
    InReview,
    Queued,
    Landed,
    Stale,
}

impl LaneState {
    pub const ALL: [LaneState; 7] = [
        LaneState::Building,
        LaneState::Checking,
        LaneState::Red,
        LaneState::InReview,
        LaneState::Queued,
        LaneState::Landed,
        LaneState::Stale,
    ];

    /// The word the wire's `lane` key and the pane carry.
    pub fn as_str(self) -> &'static str {
        match self {
            LaneState::Building => "building",
            LaneState::Checking => "checking",
            LaneState::Red => "red",
            LaneState::InReview => "in_review",
            LaneState::Queued => "queued",
            LaneState::Landed => "landed",
            LaneState::Stale => "stale",
        }
    }

    /// The words a person reads in the pane.
    pub fn words(self) -> &'static str {
        match self {
            LaneState::Building => "building",
            LaneState::Checking => "checking",
            LaneState::Red => "red",
            LaneState::InReview => "in review",
            LaneState::Queued => "queued",
            LaneState::Landed => "landed",
            LaneState::Stale => "stale",
        }
    }

    /// `landed` and `red` are the facts that do not go stale.
    pub fn is_terminal(self) -> bool {
        matches!(self, LaneState::Landed | LaneState::Red)
    }
}

/// One row's lane: the state and the fact's detail, with the fact's own clock.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RowLane {
    pub state: LaneState,
    #[serde(default)]
    pub detail: String,
    #[serde(default)]
    pub since_ms: u64,
}

impl RowLane {
    /// The words a head draws beside the row: `building`, `red · failing test \`x\``.
    pub fn label(&self) -> String {
        if self.detail.is_empty() {
            self.state.words().to_string()
        } else {
            format!("{} · {}", self.state.words(), self.detail)
        }
    }
}

/// One session as a lane reads it: whether a turn is generating, and when it last moved.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct LaneSession {
    pub id: String,
    pub running: bool,
    pub last_activity_ms: u64,
}

/// One job as a lane reads it: the session that owns it, its name and command, and whether it runs.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct LaneJob {
    pub session_id: String,
    pub slug: String,
    pub command: String,
    pub running: bool,
    /// When the job started, Unix ms; `0` when unknown.
    pub since_ms: u64,
}

/// The facts a lane is computed from, assembled by the head that draws the row.
#[derive(Debug, Clone, Default)]
pub struct LaneFacts<'a> {
    pub sessions: Vec<LaneSession>,
    pub jobs: Vec<LaneJob>,
    pub reviews: &'a [QueueReview],
    pub merges: &'a [QueueMerge],
    pub now_ms: u64,
}

impl<'a> LaneFacts<'a> {
    /// The queue half from the snapshot a head already holds.
    pub fn from_snapshot(snap: &'a QueueSnapshot, now_ms: u64) -> Self {
        LaneFacts {
            sessions: Vec::new(),
            jobs: Vec::new(),
            reviews: &snap.reviews,
            merges: &snap.merges,
            now_ms,
        }
    }
}

/// The lane of a wire board row.
pub fn lane_of(row: &TodoEntry, facts: &LaneFacts<'_>) -> Option<RowLane> {
    let (queue, child) = edges_of(row);
    lane_of_edges(is_open(row.status), queue, child, facts)
}

/// The lane of a row, from the edges it carries: the first `queue` edge, else the first `child`
/// edge. `open` is the row's own status - a finished or postponed row has no lane.
pub fn lane_of_edges(
    open: bool,
    queue: Option<&str>,
    child: Option<&str>,
    facts: &LaneFacts<'_>,
) -> Option<RowLane> {
    if !open {
        return None;
    }
    // A `queue` edge names the merge row itself: its state is the lane, then its review row's when
    // the merge row ended without a lane of its own (`moved`, or `withdrawn` with no landing note).
    if let Some(qid) = queue {
        let Some(m) = facts.merges.iter().find(|m| m.id == qid) else {
            return None;
        };
        if let Some(l) = lane_of_merge(m, facts) {
            return Some(l);
        }
        return facts
            .reviews
            .iter()
            .find(|r| r.id == m.review_id)
            .and_then(|r| lane_of_review(r, facts));
    }
    // A `child` edge names a package: the session's own turn, its running `rcheck`, and the newest
    // review row the session enqueued with that row's newest merge row.
    let cid = child?;
    let session = facts.sessions.iter().find(|s| s.id == cid);
    let review = facts
        .reviews
        .iter()
        .filter(|r| r.session_id == cid)
        .max_by_key(|r| r.created_ms);
    let merge = review.and_then(|r| {
        facts
            .merges
            .iter()
            .filter(|m| m.review_id == r.id)
            .max_by_key(|m| m.created_ms)
    });
    let fact_ms = merge
        .map(|m| m.state_ms)
        .or(review.map(|r| r.state_ms))
        .unwrap_or(0);
    let running = session.is_some_and(|s| s.running);
    let last_activity = session.map(|s| s.last_activity_ms).unwrap_or(0);
    // The package has moved on to new work: its running `rcheck` or its running turn is newer than
    // its last review/merge move.
    if let Some(j) = running_rcheck(cid, facts)
        && ((review.is_none() && merge.is_none()) || j.since_ms > fact_ms)
    {
        return Some(stale_or(checking_job(j), facts.now_ms));
    }
    if running && ((review.is_none() && merge.is_none()) || last_activity > fact_ms) {
        return Some(stale_or(
            RowLane {
                state: LaneState::Building,
                detail: String::new(),
                since_ms: last_activity,
            },
            facts.now_ms,
        ));
    }
    if let Some(m) = merge
        && let Some(l) = lane_of_merge(m, facts)
    {
        return Some(l);
    }
    if let Some(r) = review
        && let Some(l) = lane_of_review(r, facts)
    {
        return Some(l);
    }
    if let Some(j) = running_rcheck(cid, facts) {
        return Some(stale_or(checking_job(j), facts.now_ms));
    }
    if running {
        return Some(stale_or(
            RowLane {
                state: LaneState::Building,
                detail: String::new(),
                since_ms: last_activity,
            },
            facts.now_ms,
        ));
    }
    if last_activity > 0 && facts.now_ms.saturating_sub(last_activity) > LANE_STALE_MS {
        return Some(RowLane {
            state: LaneState::Stale,
            detail: format!("no activity {}", age_words(last_activity, facts.now_ms)),
            since_ms: last_activity,
        });
    }
    None
}

/// One merge row's lane, or `None` when the row's state has no lane of its own and the review row
/// must speak (`moved`, or `withdrawn` without the landing note).
fn lane_of_merge(m: &QueueMerge, facts: &LaneFacts<'_>) -> Option<RowLane> {
    let now = facts.now_ms;
    match m.state.as_str() {
        "landed" => Some(landed_lane(m)),
        "withdrawn" if already_on_target(m) => Some(landed_lane(m)),
        "failed" => Some(RowLane {
            state: LaneState::Red,
            detail: gate_failure_detail(m),
            since_ms: m.state_ms,
        }),
        "timed_out" => Some(RowLane {
            state: LaneState::Red,
            detail: "gate timed out".into(),
            since_ms: m.state_ms,
        }),
        "conflict" => Some(RowLane {
            state: LaneState::Red,
            detail: "rebase conflict".into(),
            since_ms: m.state_ms,
        }),
        "blocked" => Some(RowLane {
            state: LaneState::Red,
            detail: blocked_detail(m),
            since_ms: m.state_ms,
        }),
        // On the target locally, and the push to origin failed: not `landed`, which is on origin.
        "landed_local" => Some(RowLane {
            state: LaneState::Red,
            detail: "landed locally; push to origin failed".into(),
            since_ms: m.state_ms,
        }),
        "gating" => {
            let (detail, since) = match &m.running_gate {
                Some(g) => {
                    let cmd = one_line(&g.command, 48);
                    let detail = if cmd.is_empty() {
                        "gate running".to_string()
                    } else if g.of > 0 {
                        format!("{cmd} ({} of {})", g.step, g.of)
                    } else {
                        cmd
                    };
                    let since = if g.started_ms > 0 {
                        g.started_ms
                    } else if g.run_ms > 0 {
                        g.run_ms
                    } else {
                        m.state_ms
                    };
                    (detail, since)
                }
                None => ("gate running".to_string(), m.state_ms),
            };
            Some(stale_or(
                RowLane {
                    state: LaneState::Checking,
                    detail,
                    since_ms: since,
                },
                now,
            ))
        }
        "queued" => Some(stale_or(
            RowLane {
                state: LaneState::Queued,
                detail: "waiting for the gate".into(),
                since_ms: m.state_ms,
            },
            now,
        )),
        _ => None,
    }
}

/// One review row's lane, or `None` for a review that ended without a verdict of its own.
fn lane_of_review(r: &QueueReview, facts: &LaneFacts<'_>) -> Option<RowLane> {
    let now = facts.now_ms;
    match r.state.as_str() {
        "waiting" => Some(stale_or(
            RowLane {
                state: LaneState::InReview,
                detail: "waiting for a reviewer".into(),
                since_ms: r.state_ms,
            },
            now,
        )),
        "reviewing" => {
            let detail = match r
                .reviewer
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                Some(who) => format!("reviewing · {who}"),
                None => "reviewing".into(),
            };
            Some(stale_or(
                RowLane {
                    state: LaneState::InReview,
                    detail,
                    since_ms: r.state_ms,
                },
                now,
            ))
        }
        // Approved and no merge row read: the merge row is born with the approval, so this is the
        // one read where it is not in the snapshot yet.
        "approved" => Some(stale_or(
            RowLane {
                state: LaneState::Queued,
                detail: "waiting for the merge row".into(),
                since_ms: r.state_ms,
            },
            now,
        )),
        "rejected" => Some(RowLane {
            state: LaneState::Red,
            detail: review_red("review rejected", r),
            since_ms: r.state_ms,
        }),
        "cannot_decide" => Some(RowLane {
            state: LaneState::Red,
            detail: review_red("reviewer could not decide", r),
            since_ms: r.state_ms,
        }),
        "blocked" => Some(RowLane {
            state: LaneState::Red,
            detail: review_red("review blocked", r),
            since_ms: r.state_ms,
        }),
        _ => None,
    }
}

fn landed_lane(m: &QueueMerge) -> RowLane {
    let detail = if m.target.is_empty() {
        m.branch.clone()
    } else {
        format!("{} on {}", m.branch, m.target)
    };
    RowLane {
        state: LaneState::Landed,
        detail,
        since_ms: m.state_ms,
    }
}

/// Whether a withdrawn merge row says it is already on its target - the queue's word for a branch
/// that landed outside the queue.
fn already_on_target(m: &QueueMerge) -> bool {
    m.evidence.contains("already on `")
}

/// What a failed gate left: the first failing test's name when the gate's own excerpt names it,
/// else the failing target, else the step's command.
fn gate_failure_detail(m: &QueueMerge) -> String {
    let failed = m
        .gate_steps
        .iter()
        .find(|s| s.outcome == MergeGateOutcome::Failed)
        .or_else(|| {
            m.gate_steps
                .iter()
                .find(|s| s.outcome == MergeGateOutcome::TimedOut)
        });
    if let Some(step) = failed {
        if let Some(name) = failing_test(&step.output) {
            return format!("failing test `{name}`");
        }
        if let Some(target) = failing_target(&step.output) {
            return format!("failing target `{target}`");
        }
        if step.outcome == MergeGateOutcome::TimedOut {
            return "gate timed out".into();
        }
        let cmd = one_line(&step.command, 48);
        if !cmd.is_empty() {
            return format!("gate failed: {cmd}");
        }
    }
    if let Some(name) = failing_test(&m.evidence) {
        return format!("failing test `{name}`");
    }
    "gate failed".into()
}

fn blocked_detail(m: &QueueMerge) -> String {
    let why = one_line(&m.evidence, 60);
    if why.is_empty() {
        "queue blocked".into()
    } else {
        format!("queue blocked: {why}")
    }
}

fn review_red(what: &str, r: &QueueReview) -> String {
    match r
        .reasons
        .first()
        .map(|s| one_line(s, 60))
        .filter(|s| !s.is_empty())
    {
        Some(why) => format!("{what}: {why}"),
        None => what.to_string(),
    }
}

/// The name the gate's own excerpt puts after `first failing test`.
fn failing_test(text: &str) -> Option<String> {
    let at = text.find("first failing test `")? + "first failing test `".len();
    let rest = &text[at..];
    let end = rest.find('`')?;
    let name = rest[..end].trim();
    (!name.is_empty()).then(|| name.to_string())
}

fn failing_target(text: &str) -> Option<String> {
    let at = text.find("failing target `")? + "failing target `".len();
    let rest = &text[at..];
    let end = rest.find('`')?;
    let name = rest[..end].trim();
    (!name.is_empty()).then(|| name.to_string())
}

fn running_rcheck<'a>(session_id: &str, facts: &'a LaneFacts<'_>) -> Option<&'a LaneJob> {
    facts.jobs.iter().find(|j| {
        j.session_id == session_id
            && j.running
            && (j.slug.to_ascii_lowercase().contains("rcheck")
                || j.command.to_ascii_lowercase().contains("rcheck"))
    })
}

fn checking_job(j: &LaneJob) -> RowLane {
    let detail = if !j.slug.is_empty() {
        j.slug.clone()
    } else {
        one_line(&j.command, 48)
    };
    RowLane {
        state: LaneState::Checking,
        detail,
        since_ms: j.since_ms,
    }
}

/// A non-terminal lane whose own fact has not moved for `LANE_STALE_MS` reads `stale`, naming what
/// stood still. `landed` and `red` are terminal and never go stale.
fn stale_or(lane: RowLane, now: u64) -> RowLane {
    if lane.state.is_terminal() || lane.since_ms == 0 {
        return lane;
    }
    if now.saturating_sub(lane.since_ms) <= LANE_STALE_MS {
        return lane;
    }
    RowLane {
        state: LaneState::Stale,
        detail: format!("{} {}", lane.state.words(), age_words(lane.since_ms, now)),
        since_ms: lane.since_ms,
    }
}

fn age_words(since_ms: u64, now: u64) -> String {
    let hours = (now.saturating_sub(since_ms) / 3_600_000).max(1);
    format!("{hours}h")
}

/// One line of a fact's words, bounded: the detail a pane can draw without wrapping.
fn one_line(text: &str, max: usize) -> String {
    let line = text
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or("");
    if line.chars().count() <= max {
        return line.to_string();
    }
    let mut out: String = line.chars().take(max.saturating_sub(1)).collect();
    out.push('…');
    out
}

/// The first `queue` edge and the first `child` edge of a wire row.
pub fn edges_of(row: &TodoEntry) -> (Option<&str>, Option<&str>) {
    let mut queue = None;
    let mut child = None;
    for n in &row.needs {
        match n {
            TodoNeed::Queue { id } if queue.is_none() => queue = Some(id.as_str()),
            TodoNeed::Child { id } if child.is_none() => child = Some(id.as_str()),
            _ => {}
        }
    }
    (queue, child)
}

/// Whether a row's stored status lets its lane be drawn: open rows only.
pub fn is_open(status: TodoStatus) -> bool {
    !matches!(
        status,
        TodoStatus::Completed | TodoStatus::Cancelled | TodoStatus::Postponed
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::event::{
        MergeGateOutcome, MergeGateStep, QueueRunningGate, TodoBy, TodoNeed, TodoStatus,
    };

    const NOW: u64 = 10_000_000_000;
    const HOUR: u64 = 3_600_000;

    fn row(status: TodoStatus, needs: Vec<TodoNeed>) -> TodoEntry {
        TodoEntry {
            content: "the row".into(),
            status,
            by: TodoBy::Model,
            when: None,
            needs,
        }
    }

    fn child(id: &str) -> Vec<TodoNeed> {
        vec![TodoNeed::Child { id: id.into() }]
    }

    fn queue(id: &str) -> Vec<TodoNeed> {
        vec![TodoNeed::Queue { id: id.into() }]
    }

    fn review(id: &str, session: &str, state: &str, state_ms: u64) -> QueueReview {
        QueueReview {
            id: id.into(),
            session_id: session.into(),
            branch: "agent/x".into(),
            state: state.into(),
            state_ms,
            created_ms: state_ms,
            ..Default::default()
        }
    }

    fn merge(id: &str, review_id: &str, state: &str, state_ms: u64) -> QueueMerge {
        QueueMerge {
            id: id.into(),
            review_id: review_id.into(),
            repository: "/repo".into(),
            target: "main".into(),
            branch: "agent/x".into(),
            state: state.into(),
            state_ms,
            created_ms: state_ms,
            ..Default::default()
        }
    }

    fn step(command: &str, outcome: MergeGateOutcome, output: &str) -> MergeGateStep {
        MergeGateStep {
            command: command.into(),
            outcome,
            output: output.into(),
            started_ms: NOW - 10_000,
            elapsed_ms: 5_000,
        }
    }

    fn facts<'a>(
        snap: &'a QueueSnapshot,
        sessions: Vec<LaneSession>,
        jobs: Vec<LaneJob>,
    ) -> LaneFacts<'a> {
        let mut f = LaneFacts::from_snapshot(snap, NOW);
        f.sessions = sessions;
        f.jobs = jobs;
        f
    }

    fn session(id: &str, running: bool, last_activity_ms: u64) -> LaneSession {
        LaneSession {
            id: id.into(),
            running,
            last_activity_ms,
        }
    }

    #[test]
    fn a_package_that_is_running_reads_building() {
        let snap = QueueSnapshot::default();
        let f = facts(&snap, vec![session("s-child", true, NOW - 1_000)], vec![]);
        let l = lane_of(&row(TodoStatus::InProgress, child("s-child")), &f).expect("a lane");
        assert_eq!(l.state, LaneState::Building, "{l:?}");
        assert_eq!(l.label(), "building");
    }

    #[test]
    fn a_package_whose_rcheck_is_running_reads_checking() {
        let snap = QueueSnapshot::default();
        let f = facts(
            &snap,
            vec![session("s-child", false, NOW - 60_000)],
            vec![LaneJob {
                session_id: "s-child".into(),
                slug: "rcheck-iso".into(),
                command: "rcheck-iso.sh wt 192.168.1.144 lab1x2 letibot-tui".into(),
                running: true,
                since_ms: NOW - 30_000,
            }],
        );
        let l = lane_of(&row(TodoStatus::InProgress, child("s-child")), &f).expect("a lane");
        assert_eq!(l.state, LaneState::Checking, "{l:?}");
        assert_eq!(l.detail, "rcheck-iso", "{l:?}");
    }

    #[test]
    fn a_gate_that_is_running_reads_checking() {
        let mut m = merge("m-1", "r-1", "gating", NOW - 60_000);
        m.running_gate = Some(QueueRunningGate {
            command: "sh scripts/quick-tests.sh".into(),
            step: 2,
            of: 4,
            started_ms: NOW - 20_000,
            run_ms: NOW - 60_000,
            ..Default::default()
        });
        let snap = QueueSnapshot {
            merges: vec![m],
            ..Default::default()
        };
        let f = facts(&snap, vec![], vec![]);
        let l = lane_of(&row(TodoStatus::Pending, queue("m-1")), &f).expect("a lane");
        assert_eq!(l.state, LaneState::Checking, "{l:?}");
        assert_eq!(l.detail, "sh scripts/quick-tests.sh (2 of 4)", "{l:?}");
        assert_eq!(l.since_ms, NOW - 20_000, "{l:?}");
    }

    #[test]
    fn a_red_gate_names_its_failing_test() {
        let mut m = merge("m-1", "r-1", "failed", NOW - 5_000);
        m.gate_steps = vec![
            step("sh scripts/check-fmt.sh main", MergeGateOutcome::Passed, ""),
            step(
                "sh scripts/quick-tests.sh",
                MergeGateOutcome::Failed,
                "[gate excerpt: failing target `worker` — first failing test `worker::a_test`]\n\
                 [gate excerpt: what failed is at the TOP of this row: `worker::a_test` in `worker`]",
            ),
        ];
        let snap = QueueSnapshot {
            merges: vec![m],
            ..Default::default()
        };
        let f = facts(&snap, vec![], vec![]);
        let l = lane_of(&row(TodoStatus::InProgress, queue("m-1")), &f).expect("a lane");
        assert_eq!(l.state, LaneState::Red, "{l:?}");
        assert!(
            l.detail.contains("worker::a_test"),
            "the failing test is named: {l:?}"
        );
        assert_eq!(l.label(), "red · failing test `worker::a_test`", "{l:?}");
        assert_eq!(l.since_ms, NOW - 5_000, "{l:?}");
    }

    #[test]
    fn a_waiting_review_reads_in_review() {
        let snap = QueueSnapshot {
            reviews: vec![review("r-1", "s-child", "waiting", NOW - 5_000)],
            ..Default::default()
        };
        let f = facts(&snap, vec![session("s-child", false, NOW - 10_000)], vec![]);
        let l = lane_of(&row(TodoStatus::InProgress, child("s-child")), &f).expect("a lane");
        assert_eq!(l.state, LaneState::InReview, "{l:?}");
        assert_eq!(l.detail, "waiting for a reviewer", "{l:?}");
    }

    #[test]
    fn a_reviewing_row_names_its_reviewer() {
        let mut r = review("r-1", "s-child", "reviewing", NOW - 5_000);
        r.reviewer = Some("reviewer:r-77".into());
        let snap = QueueSnapshot {
            reviews: vec![r],
            ..Default::default()
        };
        let f = facts(&snap, vec![], vec![]);
        let l = lane_of(&row(TodoStatus::InProgress, child("s-child")), &f).expect("a lane");
        assert_eq!(l.state, LaneState::InReview, "{l:?}");
        assert_eq!(l.detail, "reviewing · reviewer:r-77", "{l:?}");
    }

    #[test]
    fn a_rejected_review_reads_red() {
        let mut r = review("r-1", "s-child", "rejected", NOW - 5_000);
        r.reasons = vec!["the tests do not cover the port".into()];
        let snap = QueueSnapshot {
            reviews: vec![r],
            ..Default::default()
        };
        let f = facts(&snap, vec![], vec![]);
        let l = lane_of(&row(TodoStatus::InProgress, child("s-child")), &f).expect("a lane");
        assert_eq!(l.state, LaneState::Red, "{l:?}");
        assert!(l.detail.contains("rejected"), "{l:?}");
    }

    #[test]
    fn a_queued_merge_reads_queued() {
        let snap = QueueSnapshot {
            merges: vec![merge("m-1", "r-1", "queued", NOW - 5_000)],
            ..Default::default()
        };
        let f = facts(&snap, vec![], vec![]);
        let l = lane_of(&row(TodoStatus::Pending, queue("m-1")), &f).expect("a lane");
        assert_eq!(l.state, LaneState::Queued, "{l:?}");
        assert_eq!(l.detail, "waiting for the gate", "{l:?}");
    }

    #[test]
    fn a_landed_merge_reads_landed() {
        let snap = QueueSnapshot {
            merges: vec![merge("m-1", "r-1", "landed", NOW - 5_000)],
            ..Default::default()
        };
        let f = facts(&snap, vec![], vec![]);
        let l = lane_of(&row(TodoStatus::InProgress, queue("m-1")), &f).expect("a lane");
        assert_eq!(l.state, LaneState::Landed, "{l:?}");
        assert_eq!(l.detail, "agent/x on main", "{l:?}");
    }

    #[test]
    fn a_row_landed_locally_reads_red() {
        let snap = QueueSnapshot {
            merges: vec![merge("m-1", "r-1", "landed_local", NOW - 5_000)],
            ..Default::default()
        };
        let f = facts(&snap, vec![], vec![]);
        let l = lane_of(&row(TodoStatus::InProgress, queue("m-1")), &f).expect("a lane");
        assert_eq!(l.state, LaneState::Red, "{l:?}");
        assert!(l.detail.contains("push"), "{l:?}");
    }

    #[test]
    fn a_withdrawn_row_already_on_the_target_reads_landed() {
        let mut m = merge("m-1", "r-1", "withdrawn", NOW - 5_000);
        m.evidence = "`agent/x` is already on `main` (at 2b97a092): it landed some other way, so \
                      the row is settled"
            .into();
        let snap = QueueSnapshot {
            merges: vec![m],
            ..Default::default()
        };
        let f = facts(&snap, vec![], vec![]);
        let l = lane_of(&row(TodoStatus::InProgress, queue("m-1")), &f).expect("a lane");
        assert_eq!(l.state, LaneState::Landed, "{l:?}");
    }

    #[test]
    fn a_finished_or_postponed_row_has_no_lane() {
        let snap = QueueSnapshot {
            merges: vec![merge("m-1", "r-1", "landed", NOW - 5_000)],
            ..Default::default()
        };
        let f = facts(&snap, vec![], vec![]);
        for status in [
            TodoStatus::Completed,
            TodoStatus::Cancelled,
            TodoStatus::Postponed,
        ] {
            assert!(
                lane_of(&row(status, queue("m-1")), &f).is_none(),
                "{status:?} keeps its own word"
            );
        }
    }

    #[test]
    fn a_package_that_moved_on_after_its_branch_landed_reads_building() {
        let snap = QueueSnapshot {
            reviews: vec![review("r-1", "s-child", "approved", NOW - 20_000)],
            merges: vec![merge("m-1", "r-1", "landed", NOW - 10_000)],
            ..Default::default()
        };
        let f = facts(&snap, vec![session("s-child", true, NOW - 1_000)], vec![]);
        let l = lane_of(&row(TodoStatus::InProgress, child("s-child")), &f).expect("a lane");
        assert_eq!(
            l.state,
            LaneState::Building,
            "newer than the landing: {l:?}"
        );
    }

    #[test]
    fn a_review_that_moved_after_the_session_still_reads_in_review() {
        let snap = QueueSnapshot {
            reviews: vec![review("r-1", "s-child", "waiting", NOW - 1_000)],
            ..Default::default()
        };
        let f = facts(&snap, vec![session("s-child", true, NOW - 5_000)], vec![]);
        let l = lane_of(&row(TodoStatus::InProgress, child("s-child")), &f).expect("a lane");
        assert_eq!(l.state, LaneState::InReview, "{l:?}");
    }

    #[test]
    fn a_row_with_both_edges_uses_the_queue() {
        let snap = QueueSnapshot {
            merges: vec![merge("m-1", "r-1", "queued", NOW - 5_000)],
            ..Default::default()
        };
        let f = facts(&snap, vec![session("s-child", true, NOW - 1_000)], vec![]);
        let needs = vec![
            TodoNeed::Child {
                id: "s-child".into(),
            },
            TodoNeed::Queue { id: "m-1".into() },
        ];
        let l = lane_of(&row(TodoStatus::InProgress, needs), &f).expect("a lane");
        assert_eq!(l.state, LaneState::Queued, "{l:?}");
    }

    #[test]
    fn a_fact_that_stood_still_reads_stale() {
        let snap = QueueSnapshot {
            merges: vec![merge("m-1", "r-1", "queued", NOW - 3 * HOUR)],
            ..Default::default()
        };
        let f = facts(&snap, vec![], vec![]);
        let l = lane_of(&row(TodoStatus::InProgress, queue("m-1")), &f).expect("a lane");
        assert_eq!(l.state, LaneState::Stale, "{l:?}");
        assert!(l.detail.contains("queued"), "{l:?}");
        assert!(l.detail.contains("3h"), "{l:?}");
    }

    #[test]
    fn a_landed_row_is_never_stale() {
        let snap = QueueSnapshot {
            merges: vec![merge("m-1", "r-1", "landed", NOW - 10 * HOUR)],
            ..Default::default()
        };
        let f = facts(&snap, vec![], vec![]);
        let l = lane_of(&row(TodoStatus::InProgress, queue("m-1")), &f).expect("a lane");
        assert_eq!(l.state, LaneState::Landed, "{l:?}");
    }

    #[test]
    fn a_package_idle_for_hours_reads_stale() {
        let snap = QueueSnapshot::default();
        let f = facts(
            &snap,
            vec![session("s-child", false, NOW - 3 * HOUR)],
            vec![],
        );
        let l = lane_of(&row(TodoStatus::InProgress, child("s-child")), &f).expect("a lane");
        assert_eq!(l.state, LaneState::Stale, "{l:?}");
        assert!(l.detail.contains("3h"), "{l:?}");
    }

    #[test]
    fn a_row_that_waits_on_nothing_has_no_lane() {
        let snap = QueueSnapshot {
            merges: vec![merge("m-1", "r-1", "landed", NOW - 5_000)],
            ..Default::default()
        };
        let f = facts(&snap, vec![], vec![]);
        assert!(
            lane_of(
                &row(
                    TodoStatus::InProgress,
                    vec![TodoNeed::Job {
                        handle: "j1".into()
                    }]
                ),
                &f
            )
            .is_none()
        );
        assert!(lane_of(&row(TodoStatus::InProgress, vec![]), &f).is_none());
    }

    #[test]
    fn a_snapshot_is_the_queue_half_of_the_facts() {
        let snap = QueueSnapshot {
            reviews: vec![review("r-1", "s-child", "waiting", NOW - 5_000)],
            merges: vec![merge("m-1", "r-1", "queued", NOW - 5_000)],
            ..Default::default()
        };
        let f = LaneFacts::from_snapshot(&snap, NOW);
        assert_eq!(f.reviews.len(), 1);
        assert_eq!(f.merges.len(), 1);
        assert_eq!(f.now_ms, NOW);
    }
}
