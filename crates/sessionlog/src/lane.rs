//! A board row's LANE: the state of the package or merge-queue row it is tied to, computed from
//! facts on every read and never stored. See `docs/board-lanes.md`.

use serde::{Deserialize, Serialize};

use crate::event::{
    MergeGateOutcome, QueueMerge, QueueReview, QueueSnapshot, TodoCondition, TodoEntry, TodoNeed,
    TodoStatus,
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
    /// The handle the job is named by (`j12`, or a seat's own task id); the close guard reads it.
    pub handle: String,
    pub slug: String,
    pub command: String,
    pub running: bool,
    /// When the job started, Unix ms; `0` when unknown.
    pub since_ms: u64,
}

/// One GitHub pull request as a lane reads it, keyed by the repository and branch it is for. The
/// PR watcher (`docs/board-lanes.md`) is what will feed these; no producer writes them yet.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct LanePr {
    pub repository: String,
    pub branch: String,
    /// The head the facts were read at: a stale PR fact is a fact about another commit.
    pub head_sha: String,
    pub number: u64,
    pub state: PrState,
    pub checks: PrChecks,
    pub review: PrReview,
    /// The check that is red, when the watcher names it.
    pub failing_check: String,
    /// When the watcher read these facts, Unix ms; `0` when unknown.
    pub at_ms: u64,
}

/// A pull request's own state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PrState {
    #[default]
    Open,
    Draft,
    Merged,
    Closed,
}

/// What the PR's checks say.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PrChecks {
    #[default]
    None,
    Pending,
    Green,
    Red,
}

/// What the PR's reviewers say.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PrReview {
    #[default]
    Pending,
    Approved,
    ChangesRequested,
}

/// The facts a lane is computed from, assembled by the head that draws the row.
#[derive(Debug, Clone, Default)]
pub struct LaneFacts<'a> {
    pub sessions: Vec<LaneSession>,
    pub jobs: Vec<LaneJob>,
    pub reviews: &'a [QueueReview],
    pub merges: &'a [QueueMerge],
    pub prs: &'a [LanePr],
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
            prs: &[],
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
    // A PR fact for the same branch is one more source: a terminal one (merged, checks red, closed)
    // competes with the queue's, and an active one speaks only where the queue has no lane.
    if let Some(qid) = queue {
        let merge = facts.merges.iter().find(|m| m.id == qid);
        let review = merge
            .and_then(|m| facts.reviews.iter().find(|r| r.id == m.review_id))
            .or_else(|| facts.reviews.iter().find(|r| r.id == qid));
        let merge_lane = merge.and_then(|m| lane_of_merge(m, facts));
        let review_lane = if merge_lane.is_none() {
            review.and_then(|r| lane_of_review(r, facts))
        } else {
            None
        };
        let pr_lane = pr_for(merge, review, facts).map(|p| lane_of_pr(p, facts.now_ms));
        return pick_lane(merge_lane, review_lane, pr_lane);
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
    let merge_lane = merge.and_then(|m| lane_of_merge(m, facts));
    let review_lane = if merge_lane.is_none() {
        review.and_then(|r| lane_of_review(r, facts))
    } else {
        None
    };
    let pr_lane = pr_for(merge, review, facts).map(|p| lane_of_pr(p, facts.now_ms));
    if let Some(l) = pick_lane(merge_lane, review_lane, pr_lane) {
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

/// A terminal lane (landed, red) wins from any source; else the queue's own lane, then the PR's.
fn pick_lane(
    merge: Option<RowLane>,
    review: Option<RowLane>,
    pr: Option<RowLane>,
) -> Option<RowLane> {
    let terminal = [merge.as_ref(), review.as_ref(), pr.as_ref()]
        .into_iter()
        .flatten()
        .filter(|l| l.state.is_terminal())
        .min_by_key(|l| lane_rank(l.state));
    if let Some(t) = terminal {
        return Some(t.clone());
    }
    merge.or(review).or(pr)
}

/// Landed first, then red, then the active lanes in the order a work item moves through them.
fn lane_rank(state: LaneState) -> u8 {
    match state {
        LaneState::Landed => 0,
        LaneState::Red => 1,
        LaneState::Checking => 2,
        LaneState::InReview => 3,
        LaneState::Queued => 4,
        LaneState::Building => 5,
        LaneState::Stale => 6,
    }
}

/// The PR fact for the repository and branch a review or merge row names.
fn pr_for<'a>(
    merge: Option<&QueueMerge>,
    review: Option<&QueueReview>,
    facts: &'a LaneFacts<'_>,
) -> Option<&'a LanePr> {
    let (repo, branch) = merge
        .map(|m| (m.repository.as_str(), m.branch.as_str()))
        .or_else(|| review.map(|r| (r.repository.as_str(), r.branch.as_str())))?;
    if repo.is_empty() || branch.is_empty() {
        return None;
    }
    facts
        .prs
        .iter()
        .find(|p| p.repository == repo && p.branch == branch)
}

/// One PR's lane: the forge's word for the same branch. A red check is the failure it names; a
/// draft is work in progress; an approved open PR waits for its merge; a merged PR is landed.
fn lane_of_pr(pr: &LanePr, now: u64) -> RowLane {
    let n = pr.number;
    match pr.state {
        PrState::Merged => RowLane {
            state: LaneState::Landed,
            detail: format!("PR #{n} merged"),
            since_ms: pr.at_ms,
        },
        PrState::Closed => RowLane {
            state: LaneState::Red,
            detail: format!("PR #{n} closed without merging"),
            since_ms: pr.at_ms,
        },
        _ if pr.checks == PrChecks::Red => RowLane {
            state: LaneState::Red,
            detail: if pr.failing_check.is_empty() {
                format!("PR #{n} checks red")
            } else {
                format!("PR #{n} checks red: {}", pr.failing_check)
            },
            since_ms: pr.at_ms,
        },
        PrState::Draft => stale_or(
            RowLane {
                state: LaneState::Building,
                detail: format!("PR #{n} draft"),
                since_ms: pr.at_ms,
            },
            now,
        ),
        PrState::Open if pr.review == PrReview::Approved => stale_or(
            RowLane {
                state: LaneState::Queued,
                detail: format!("PR #{n} approved"),
                since_ms: pr.at_ms,
            },
            now,
        ),
        PrState::Open => stale_or(
            RowLane {
                state: LaneState::InReview,
                detail: format!("PR #{n} open"),
                since_ms: pr.at_ms,
            },
            now,
        ),
    }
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

/// One edge of a row, as the close guard reads it: what the row waits on, and so what stops it
/// being marked done.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CloseEdge {
    Row(String),
    Child(String),
    Job(String),
    Queue(String),
    Operator,
    Ask,
    Monitor(String),
    RoomWorking,
    Todo { seat: String, content: String },
    External(String),
    Pid,
    Unknown,
}

/// The edges of a wire row that stop it being marked done. A met wait (`Owed`, `Answered`, an
/// idle `Room`) is no edge at all.
pub fn close_edges(needs: &[TodoNeed]) -> Vec<CloseEdge> {
    let mut out = Vec::new();
    for n in needs {
        match n {
            TodoNeed::Row { content } => out.push(CloseEdge::Row(content.clone())),
            TodoNeed::Child { id } => out.push(CloseEdge::Child(id.clone())),
            TodoNeed::Job { handle } => out.push(CloseEdge::Job(handle.clone())),
            TodoNeed::Queue { id } => out.push(CloseEdge::Queue(id.clone())),
            TodoNeed::Operator { .. } => out.push(CloseEdge::Operator),
            TodoNeed::Ask { .. } => out.push(CloseEdge::Ask),
            TodoNeed::Monitor { name } => out.push(CloseEdge::Monitor(name.clone())),
            TodoNeed::Room { working: true, .. } => out.push(CloseEdge::RoomWorking),
            TodoNeed::Room { .. } => {}
            TodoNeed::Todo { seat, content } => out.push(CloseEdge::Todo {
                seat: seat.clone(),
                content: content.clone(),
            }),
            TodoNeed::External { what, .. } => out.push(CloseEdge::External(what.clone())),
            TodoNeed::Pid { .. } => out.push(CloseEdge::Pid),
            TodoNeed::Owed { .. } | TodoNeed::Answered { .. } => {}
            TodoNeed::Unknown => out.push(CloseEdge::Unknown),
        }
    }
    out
}

/// The `when` job a wire row carries, if any: a live worker even without a `Job` edge.
pub fn when_job_of(row: &TodoEntry) -> Option<&str> {
    match row.when.as_ref() {
        Some(TodoCondition::Job { handle }) if !handle.is_empty() => Some(handle.as_str()),
        _ => None,
    }
}

/// One row of the board a row's `Row` edge may name.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CloseRow<'a> {
    pub content: &'a str,
    pub done: bool,
}

/// What a door can see of the work a row waits on. `None` is "this door cannot see it", which is
/// not a blocker: a door without the facts must not refuse what it cannot prove is open.
pub trait CloseFacts {
    /// Whether a child session is running.
    fn child_running(&self, _id: &str) -> Option<bool> {
        None
    }
    /// Whether a background job is running.
    fn job_running(&self, _handle: &str) -> Option<bool> {
        None
    }
    /// Whether a merge-queue row is still open.
    fn queue_open(&self, _id: &str) -> Option<bool> {
        None
    }
    /// The words of an open PR the row's work sits in, when this door can see the forge.
    fn open_pr(&self, _queue: Option<&str>, _child: Option<&str>) -> Option<String> {
        None
    }
}

/// Why a row may not be marked done yet.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BlockerKind {
    LiveWorker,
    OpenPr,
    ActiveWait,
}

/// One blocker, with the words a refusal reads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Blocker {
    pub kind: BlockerKind,
    pub detail: String,
}

impl Blocker {
    /// One sentence: what is still open.
    pub fn sentence(&self) -> String {
        match self.kind {
            BlockerKind::LiveWorker => format!("{} is still running", self.detail),
            BlockerKind::OpenPr => format!("{} is open", self.detail),
            BlockerKind::ActiveWait => format!("waits on {}", self.detail),
        }
    }
}

/// What stops a row being marked done, in the order the refusal lists them: a live worker, an open
/// PR, then an active wait. `open` is the row's own status now - a row already finished has none.
pub fn close_blockers(
    open: bool,
    edges: &[CloseEdge],
    when_job: Option<&str>,
    board: &[CloseRow<'_>],
    facts: &dyn CloseFacts,
) -> Vec<Blocker> {
    if !open {
        return Vec::new();
    }
    let mut out: Vec<Blocker> = Vec::new();
    let mut waits: Vec<String> = Vec::new();
    let mut queue_edge: Option<&str> = None;
    let mut child_edge: Option<&str> = None;
    for e in edges {
        match e {
            CloseEdge::Child(id) => {
                child_edge.get_or_insert(id.as_str());
                if facts.child_running(id) == Some(true) {
                    push_blocker(&mut out, BlockerKind::LiveWorker, format!("child {id}"));
                }
            }
            CloseEdge::Job(handle) => {
                if facts.job_running(handle) == Some(true) {
                    push_blocker(&mut out, BlockerKind::LiveWorker, format!("job {handle}"));
                }
            }
            CloseEdge::Queue(id) => {
                queue_edge.get_or_insert(id.as_str());
                if facts.queue_open(id) == Some(true) {
                    waits.push(format!("queue {id}"));
                }
            }
            CloseEdge::Row(content) => {
                if board.iter().any(|r| r.content == content && !r.done) {
                    waits.push(format!("row `{content}`"));
                }
            }
            CloseEdge::Operator => waits.push("the operator's answer".into()),
            CloseEdge::Ask => waits.push("a peer's answer".into()),
            CloseEdge::Monitor(name) => waits.push(format!("monitor {name}")),
            CloseEdge::RoomWorking => waits.push("a room item".into()),
            CloseEdge::Todo { seat, content } => {
                waits.push(format!("{seat}'s row `{content}`"));
            }
            CloseEdge::External(what) => {
                let what = what.trim();
                waits.push(match what.is_empty() {
                    true => "an external wait".into(),
                    false => format!("external: {what}"),
                });
            }
            CloseEdge::Pid => waits.push("a process".into()),
            CloseEdge::Unknown => waits.push("an unknown wait".into()),
        }
    }
    if let Some(handle) = when_job
        && facts.job_running(handle) == Some(true)
    {
        push_blocker(&mut out, BlockerKind::LiveWorker, format!("job {handle}"));
    }
    if let Some(words) = facts.open_pr(queue_edge, child_edge) {
        push_blocker(&mut out, BlockerKind::OpenPr, words);
    }
    for detail in waits {
        push_blocker(&mut out, BlockerKind::ActiveWait, detail);
    }
    out
}

/// [`close_blockers`] for one wire row about to be marked done on `board`: the one call every door
/// makes, so no door reads a row's edges its own way.
pub fn row_blockers(row: &TodoEntry, board: &[TodoEntry], facts: &dyn CloseFacts) -> Vec<Blocker> {
    let rows: Vec<CloseRow<'_>> = board
        .iter()
        .map(|t| CloseRow {
            content: t.content.as_str(),
            done: !is_open(t.status),
        })
        .collect();
    close_blockers(
        true,
        &close_edges(&row.needs),
        when_job_of(row),
        &rows,
        facts,
    )
}

/// The record of a forced close, one sentence for every door that says it.
pub fn forced_said(content: &str, reason: &str) -> String {
    format!(
        "`{}` was marked done while its work was still open: {}",
        content.trim(),
        reason.trim()
    )
}

fn push_blocker(out: &mut Vec<Blocker>, kind: BlockerKind, detail: String) {
    if !out.iter().any(|b| b.kind == kind && b.detail == detail) {
        out.push(Blocker { kind, detail });
    }
}

/// The blockers as one line, for a refusal or a warning: `child s-1 is still running; PR #12 (open)
/// is open`.
pub fn blockers_said(blockers: &[Blocker]) -> String {
    blockers
        .iter()
        .map(Blocker::sentence)
        .collect::<Vec<_>>()
        .join("; ")
}

impl CloseFacts for LaneFacts<'_> {
    fn child_running(&self, id: &str) -> Option<bool> {
        self.sessions.iter().find(|s| s.id == id).map(|s| s.running)
    }

    fn job_running(&self, handle: &str) -> Option<bool> {
        self.jobs
            .iter()
            .find(|j| j.handle == handle)
            .map(|j| j.running)
    }

    fn queue_open(&self, id: &str) -> Option<bool> {
        self.merges
            .iter()
            .find(|m| m.id == id)
            .map(|m| matches!(m.state.as_str(), "queued" | "gating" | "blocked"))
    }

    fn open_pr(&self, queue: Option<&str>, child: Option<&str>) -> Option<String> {
        let merge = queue.and_then(|qid| self.merges.iter().find(|m| m.id == qid));
        let review = match merge {
            Some(m) => self.reviews.iter().find(|r| r.id == m.review_id),
            None => match queue {
                Some(qid) => self.reviews.iter().find(|r| r.id == qid),
                None => {
                    let cid = child?;
                    self.reviews
                        .iter()
                        .filter(|r| r.session_id == cid)
                        .max_by_key(|r| r.created_ms)
                }
            },
        };
        let pr = pr_for(merge, review, self)?;
        match pr.state {
            PrState::Open | PrState::Draft => Some(format!(
                "PR #{} ({})",
                pr.number,
                if pr.state == PrState::Draft {
                    "draft"
                } else {
                    "open"
                }
            )),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::event::{
        MergeGateOutcome, MergeGateStep, QueueRunningGate, TodoBy, TodoCondition, TodoNeed,
        TodoStatus,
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
                handle: "j1".into(),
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

    fn pr(state: PrState, checks: PrChecks, review: PrReview) -> LanePr {
        LanePr {
            repository: "/repo".into(),
            branch: "agent/x".into(),
            head_sha: "abc123".into(),
            number: 12,
            state,
            checks,
            review,
            failing_check: String::new(),
            at_ms: NOW - 5_000,
        }
    }

    fn facts_with_pr<'a>(snap: &'a QueueSnapshot, prs: &'a [LanePr]) -> LaneFacts<'a> {
        let mut f = LaneFacts::from_snapshot(snap, NOW);
        f.prs = prs;
        f
    }

    #[test]
    fn a_terminal_pr_wins_over_a_gating_merge_row() {
        let snap = QueueSnapshot {
            reviews: vec![review("r-1", "s-1", "approved", NOW - 5_000)],
            merges: vec![merge("m-1", "r-1", "gating", NOW - 5_000)],
            ..Default::default()
        };
        let prs = [pr(PrState::Merged, PrChecks::Green, PrReview::Approved)];
        let f = facts_with_pr(&snap, &prs);
        let l = lane_of(&row(TodoStatus::InProgress, queue("m-1")), &f).expect("a lane");
        assert_eq!(l.state, LaneState::Landed, "{l:?}");
        assert!(l.detail.contains("PR #12"), "{l:?}");
    }

    #[test]
    fn a_red_pr_check_beats_a_queued_merge_row_and_names_the_check() {
        let snap = QueueSnapshot {
            reviews: vec![review("r-1", "s-1", "approved", NOW - 5_000)],
            merges: vec![merge("m-1", "r-1", "queued", NOW - 5_000)],
            ..Default::default()
        };
        let mut p = pr(PrState::Open, PrChecks::Red, PrReview::Pending);
        p.failing_check = "lint".into();
        let prs = [p];
        let f = facts_with_pr(&snap, &prs);
        let l = lane_of(&row(TodoStatus::InProgress, queue("m-1")), &f).expect("a lane");
        assert_eq!(l.state, LaneState::Red, "{l:?}");
        assert!(l.detail.contains("lint"), "{l:?}");
    }

    #[test]
    fn a_closed_pr_without_a_merge_reads_red() {
        let snap = QueueSnapshot {
            reviews: vec![review("r-1", "s-1", "approved", NOW - 5_000)],
            merges: vec![merge("m-1", "r-1", "withdrawn", NOW - 5_000)],
            ..Default::default()
        };
        let prs = [pr(PrState::Closed, PrChecks::None, PrReview::Pending)];
        let f = facts_with_pr(&snap, &prs);
        let l = lane_of(&row(TodoStatus::InProgress, queue("m-1")), &f).expect("a lane");
        assert_eq!(l.state, LaneState::Red, "{l:?}");
        assert!(l.detail.contains("closed"), "{l:?}");
    }

    #[test]
    fn an_open_pr_speaks_where_the_queue_has_no_lane() {
        let snap = QueueSnapshot {
            reviews: vec![review("r-1", "s-1", "cancelled", NOW - 5_000)],
            merges: vec![merge("m-1", "r-1", "moved", NOW - 5_000)],
            ..Default::default()
        };
        let prs = [pr(PrState::Open, PrChecks::Green, PrReview::Pending)];
        let f = facts_with_pr(&snap, &prs);
        let l = lane_of(&row(TodoStatus::InProgress, queue("m-1")), &f).expect("a lane");
        assert_eq!(l.state, LaneState::InReview, "{l:?}");
        assert_eq!(l.detail, "PR #12 open");
    }

    #[test]
    fn a_draft_pr_reads_building_and_an_approved_one_queued() {
        let snap = QueueSnapshot {
            reviews: vec![review("r-1", "s-1", "cancelled", NOW - 5_000)],
            merges: vec![merge("m-1", "r-1", "moved", NOW - 5_000)],
            ..Default::default()
        };
        let draft = [pr(PrState::Draft, PrChecks::Pending, PrReview::Pending)];
        let f = facts_with_pr(&snap, &draft);
        let l = lane_of(&row(TodoStatus::InProgress, queue("m-1")), &f).expect("a lane");
        assert_eq!(l.state, LaneState::Building, "{l:?}");
        let approved = [pr(PrState::Open, PrChecks::Green, PrReview::Approved)];
        let f = facts_with_pr(&snap, &approved);
        let l = lane_of(&row(TodoStatus::InProgress, queue("m-1")), &f).expect("a lane");
        assert_eq!(l.state, LaneState::Queued, "{l:?}");
        assert!(l.detail.contains("approved"), "{l:?}");
    }

    #[test]
    fn a_pr_for_another_branch_is_not_the_rows() {
        let snap = QueueSnapshot {
            reviews: vec![review("r-1", "s-1", "approved", NOW - 5_000)],
            merges: vec![merge("m-1", "r-1", "queued", NOW - 5_000)],
            ..Default::default()
        };
        let mut p = pr(PrState::Merged, PrChecks::Green, PrReview::Approved);
        p.branch = "agent/other".into();
        let prs = [p];
        let f = facts_with_pr(&snap, &prs);
        let l = lane_of(&row(TodoStatus::InProgress, queue("m-1")), &f).expect("a lane");
        assert_eq!(l.state, LaneState::Queued, "{l:?}");
    }

    #[test]
    fn a_packages_pr_reads_when_its_review_has_no_lane() {
        let mut r = review("r-1", "s-1", "cancelled", NOW - 5_000);
        r.repository = "/repo".into();
        let snap = QueueSnapshot {
            reviews: vec![r],
            ..Default::default()
        };
        let prs = [pr(PrState::Open, PrChecks::Green, PrReview::Pending)];
        let f = facts_with_pr(&snap, &prs);
        let l = lane_of(&row(TodoStatus::InProgress, child("s-1")), &f).expect("a lane");
        assert_eq!(l.state, LaneState::InReview, "{l:?}");
        assert_eq!(l.detail, "PR #12 open");
    }

    #[derive(Default)]
    struct Seen {
        child: Option<bool>,
        job: Option<bool>,
        queue: Option<bool>,
        pr: Option<String>,
    }

    impl CloseFacts for Seen {
        fn child_running(&self, _id: &str) -> Option<bool> {
            self.child
        }
        fn job_running(&self, _handle: &str) -> Option<bool> {
            self.job
        }
        fn queue_open(&self, _id: &str) -> Option<bool> {
            self.queue
        }
        fn open_pr(&self, _queue: Option<&str>, _child: Option<&str>) -> Option<String> {
            self.pr.clone()
        }
    }

    #[test]
    fn a_wire_row_is_read_with_its_edges_its_job_and_the_board() {
        let mut waits = row(
            TodoStatus::InProgress,
            vec![
                TodoNeed::Child { id: "s-1".into() },
                TodoNeed::Row {
                    content: "the other".into(),
                },
            ],
        );
        waits.when = Some(TodoCondition::Job {
            handle: "j1".into(),
        });
        let mut other = row(TodoStatus::Pending, Vec::new());
        other.content = "the other".into();
        let seen = Seen {
            child: Some(true),
            job: Some(true),
            ..Default::default()
        };
        let said = blockers_said(&row_blockers(
            &waits,
            &[waits.clone(), other.clone()],
            &seen,
        ));
        assert_eq!(
            said,
            "child s-1 is still running; job j1 is still running; waits on row `the other`"
        );
        other.status = TodoStatus::Completed;
        assert!(row_blockers(&waits, &[other], &Seen::default()).is_empty());
    }

    #[test]
    fn a_running_child_blocks_done() {
        let seen = Seen {
            child: Some(true),
            ..Default::default()
        };
        let b = close_blockers(true, &[CloseEdge::Child("s-1".into())], None, &[], &seen);
        assert_eq!(b.len(), 1, "{b:?}");
        assert_eq!(b[0].kind, BlockerKind::LiveWorker);
        assert!(b[0].sentence().contains("s-1"), "{:?}", b[0]);
        assert!(b[0].sentence().contains("running"), "{:?}", b[0]);
    }

    #[test]
    fn a_finished_child_or_a_child_the_door_cannot_see_does_not_block() {
        let done = Seen {
            child: Some(false),
            ..Default::default()
        };
        assert!(
            close_blockers(true, &[CloseEdge::Child("s-1".into())], None, &[], &done).is_empty()
        );
        let blind = Seen::default();
        assert!(
            close_blockers(true, &[CloseEdge::Child("s-1".into())], None, &[], &blind).is_empty()
        );
    }

    #[test]
    fn a_running_job_blocks_done_whether_it_is_an_edge_or_the_when() {
        let seen = Seen {
            job: Some(true),
            ..Default::default()
        };
        let b = close_blockers(true, &[CloseEdge::Job("j1".into())], None, &[], &seen);
        assert_eq!(b.len(), 1, "{b:?}");
        assert_eq!(b[0].kind, BlockerKind::LiveWorker);
        let b = close_blockers(true, &[], Some("j9"), &[], &seen);
        assert_eq!(b.len(), 1, "{b:?}");
        assert!(b[0].sentence().contains("j9"), "{:?}", b[0]);
        let ended = Seen {
            job: Some(false),
            ..Default::default()
        };
        assert!(
            close_blockers(
                true,
                &[CloseEdge::Job("j1".into())],
                Some("j9"),
                &[],
                &ended
            )
            .is_empty()
        );
    }

    #[test]
    fn an_open_queue_row_blocks_done_and_a_landed_one_does_not() {
        let open = Seen {
            queue: Some(true),
            ..Default::default()
        };
        let b = close_blockers(true, &[CloseEdge::Queue("m-1".into())], None, &[], &open);
        assert_eq!(b.len(), 1, "{b:?}");
        assert_eq!(b[0].kind, BlockerKind::ActiveWait);
        assert!(b[0].sentence().contains("queue m-1"), "{:?}", b[0]);
        let landed = Seen {
            queue: Some(false),
            ..Default::default()
        };
        assert!(
            close_blockers(true, &[CloseEdge::Queue("m-1".into())], None, &[], &landed).is_empty()
        );
        let blind = Seen::default();
        assert!(
            close_blockers(true, &[CloseEdge::Queue("m-1".into())], None, &[], &blind).is_empty()
        );
    }

    #[test]
    fn an_open_pr_blocks_done() {
        let seen = Seen {
            pr: Some("PR #12 (open)".into()),
            ..Default::default()
        };
        let b = close_blockers(true, &[], None, &[], &seen);
        assert_eq!(b.len(), 1, "{b:?}");
        assert_eq!(b[0].kind, BlockerKind::OpenPr);
        assert!(b[0].sentence().contains("PR #12"), "{:?}", b[0]);
    }

    #[test]
    fn a_wait_by_shape_blocks_done() {
        let seen = Seen::default();
        let b = close_blockers(
            true,
            &[
                CloseEdge::Operator,
                CloseEdge::Ask,
                CloseEdge::Monitor("watch".into()),
                CloseEdge::RoomWorking,
                CloseEdge::Todo {
                    seat: "cc@f".into(),
                    content: "their row".into(),
                },
                CloseEdge::External("a deploy".into()),
                CloseEdge::Pid,
                CloseEdge::Unknown,
            ],
            None,
            &[],
            &seen,
        );
        assert_eq!(b.len(), 8, "{b:?}");
        assert!(b.iter().all(|b| b.kind == BlockerKind::ActiveWait), "{b:?}");
        let said = blockers_said(&b);
        assert!(said.contains("the operator"), "{said}");
        assert!(said.contains("a peer"), "{said}");
        assert!(said.contains("monitor watch"), "{said}");
        assert!(said.contains("a deploy"), "{said}");
        assert!(said.contains("cc@f"), "{said}");
    }

    #[test]
    fn a_row_waiting_on_an_open_row_blocks_and_one_waiting_on_a_done_row_does_not() {
        let seen = Seen::default();
        let board = [
            CloseRow {
                content: "other",
                done: false,
            },
            CloseRow {
                content: "finished",
                done: true,
            },
        ];
        let b = close_blockers(true, &[CloseEdge::Row("other".into())], None, &board, &seen);
        assert_eq!(b.len(), 1, "{b:?}");
        assert!(b[0].sentence().contains("other"), "{:?}", b[0]);
        assert!(
            close_blockers(
                true,
                &[CloseEdge::Row("finished".into())],
                None,
                &board,
                &seen
            )
            .is_empty()
        );
        assert!(
            close_blockers(
                true,
                &[CloseEdge::Row("elsewhere".into())],
                None,
                &board,
                &seen
            )
            .is_empty()
        );
    }

    #[test]
    fn a_done_row_has_no_blockers() {
        let seen = Seen {
            child: Some(true),
            pr: Some("PR #12 (open)".into()),
            ..Default::default()
        };
        let b = close_blockers(
            false,
            &[CloseEdge::Child("s-1".into()), CloseEdge::Operator],
            None,
            &[],
            &seen,
        );
        assert!(b.is_empty(), "{b:?}");
    }

    #[test]
    fn blockers_said_lists_them_in_one_line() {
        let seen = Seen {
            child: Some(true),
            pr: Some("PR #12 (open)".into()),
            ..Default::default()
        };
        let b = close_blockers(
            true,
            &[CloseEdge::Child("s-1".into()), CloseEdge::Operator],
            None,
            &[],
            &seen,
        );
        assert_eq!(b.len(), 3, "{b:?}");
        assert_eq!(b[0].kind, BlockerKind::LiveWorker);
        assert_eq!(b[1].kind, BlockerKind::OpenPr);
        assert_eq!(b[2].kind, BlockerKind::ActiveWait);
        let said = blockers_said(&b);
        assert!(said.contains("; "), "{said}");
        assert!(!said.contains('\n'), "{said}");
    }

    #[test]
    fn close_edges_reads_a_wire_rows_needs() {
        let needs = vec![
            TodoNeed::Child { id: "s-1".into() },
            TodoNeed::Job {
                handle: "j1".into(),
            },
            TodoNeed::Queue { id: "m-1".into() },
            TodoNeed::Operator {
                question: "q".into(),
                options: vec!["a".into()],
            },
            TodoNeed::Ask {
                ask: 1,
                of: "x@box".into(),
                room: "project".into(),
                question: "q".into(),
            },
            TodoNeed::Monitor { name: "m".into() },
            TodoNeed::Room {
                item: 4,
                working: true,
            },
            TodoNeed::Room {
                item: 5,
                working: false,
            },
            TodoNeed::Todo {
                seat: "cc@f".into(),
                content: "their row".into(),
            },
            TodoNeed::External {
                what: "a deploy".into(),
                since_ms: None,
            },
            TodoNeed::Pid { pid: 7, start: 9 },
            TodoNeed::Owed { ask: 3 },
            TodoNeed::Answered {
                question: "q".into(),
                reply: "r".into(),
                ask: None,
            },
            TodoNeed::Row {
                content: "other".into(),
            },
            TodoNeed::Unknown,
        ];
        let edges = close_edges(&needs);
        assert_eq!(
            edges,
            vec![
                CloseEdge::Child("s-1".into()),
                CloseEdge::Job("j1".into()),
                CloseEdge::Queue("m-1".into()),
                CloseEdge::Operator,
                CloseEdge::Ask,
                CloseEdge::Monitor("m".into()),
                CloseEdge::RoomWorking,
                CloseEdge::Todo {
                    seat: "cc@f".into(),
                    content: "their row".into(),
                },
                CloseEdge::External("a deploy".into()),
                CloseEdge::Pid,
                CloseEdge::Row("other".into()),
                CloseEdge::Unknown,
            ]
        );
    }

    #[test]
    fn when_job_of_reads_the_wires_condition() {
        let mut r = row(TodoStatus::InProgress, vec![]);
        assert_eq!(when_job_of(&r), None);
        r.when = Some(TodoCondition::Job {
            handle: "j9".into(),
        });
        assert_eq!(when_job_of(&r), Some("j9"));
    }

    #[test]
    fn lane_facts_answer_the_close_guard() {
        let snap = QueueSnapshot {
            reviews: vec![review("r-1", "s-1", "approved", NOW - 5_000)],
            merges: vec![merge("m-1", "r-1", "queued", NOW - 5_000)],
            ..Default::default()
        };
        let prs = [pr(PrState::Open, PrChecks::Green, PrReview::Approved)];
        let mut f = facts_with_pr(&snap, &prs);
        f.sessions = vec![session("s-1", true, NOW - 1_000)];
        f.jobs = vec![LaneJob {
            session_id: "s-1".into(),
            handle: "j1".into(),
            slug: "rcheck".into(),
            command: "cargo test".into(),
            running: true,
            since_ms: NOW - 1_000,
        }];
        assert_eq!(f.child_running("s-1"), Some(true));
        assert_eq!(f.child_running("s-other"), None);
        assert_eq!(f.job_running("j1"), Some(true));
        assert_eq!(f.job_running("j9"), None);
        assert_eq!(f.queue_open("m-1"), Some(true));
        assert_eq!(f.queue_open("m-9"), None);
        let said = f.open_pr(Some("m-1"), None).expect("an open PR");
        assert!(said.contains("PR #12"), "{said}");
        let merged = [pr(PrState::Merged, PrChecks::Green, PrReview::Approved)];
        let f = facts_with_pr(&snap, &merged);
        assert_eq!(f.open_pr(Some("m-1"), None), None);
    }
}
