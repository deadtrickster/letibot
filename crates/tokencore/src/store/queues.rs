//! The review queue and the merge queue: two queues, one store, per repository. A row can be
//! judged without being landed. Every state move is a `queue_transition` row, so history is
//! append-only, and only the queue's workers write, behind one lease per repository.

use rusqlite::types::Value;
use rusqlite::{OptionalExtension, params};

use super::{MergeGateStep, MergePriority, Result, SCHEMA_VERSION, Store, StoreError};

/// The two queues' tables, the transition history, the lease and the target's health: the DDL
/// both a fresh store and the v24 migration run.
pub const QUEUES_SQL: &str = r#"
-- **The review queue (R61, schema 24).** One row per branch put up for review, per repository.
-- `kind` is `branch` (a branch somebody wants landed) or `target` (the target branch's own RED
-- tip, reviewed first — the operator's *"when main becomes red - main itself goes to review"*).
-- `head_sha` is the head put in front of the reviewer; `reviewed_sha` the head the verdict
-- judged. `base_sha` is the CUT POINT the row was opened at (enqueue's own `merge-base` of the branch
-- and the target then) and is never rewritten; it stops being a merge base as soon as the target
-- moves, which is why `ReviewRequest.base_sha` is asked fresh when the reviewer starts. A verdict
-- stamps `reviewed_base` with the merge base it was asked to diff from, which is the branch's real
-- base at the moment its reviewer started, and is not the same thing once the target has moved
-- under the branch. `owner` is the lease holder that claimed the row while it is `reviewing`, and
-- `''` otherwise. `fixes` is the red target sha a fix branch was opened for, so the merge queue may
-- land that one branch while the target is red.
CREATE TABLE IF NOT EXISTS review_queue (
    id            TEXT PRIMARY KEY,
    repository    TEXT NOT NULL,
    target        TEXT NOT NULL,
    kind          TEXT NOT NULL,
    session_id    TEXT NOT NULL,
    branch        TEXT NOT NULL,
    worktree      TEXT,
    base_sha      TEXT NOT NULL,
    head_sha      TEXT NOT NULL,
    brief         TEXT NOT NULL,
    priority      TEXT NOT NULL,
    fixes         TEXT,
    state         TEXT NOT NULL,
    owner         TEXT NOT NULL DEFAULT '',
    reviewer      TEXT,
    deadline_ms   INTEGER,
    attempts      INTEGER NOT NULL DEFAULT 0,
    failure       TEXT NOT NULL DEFAULT '',
    verdict       TEXT,
    verdict_by    TEXT,
    reviewed_sha  TEXT,
    reviewed_base TEXT,
    reasons_json  TEXT NOT NULL DEFAULT '[]',
    files_json    TEXT NOT NULL DEFAULT '[]',
    commands_json TEXT NOT NULL DEFAULT '[]',
    evidence      TEXT NOT NULL,
    created_ms    INTEGER NOT NULL,
    state_ms      INTEGER NOT NULL,
    updated_ms    INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS review_queue_repo_state ON review_queue (repository, state);

-- **The merge queue (R61, schema 24).** Approved branches only, each row born in the same
-- transaction as the verdict that approved it (`review_id`), carrying the head that verdict
-- judged (`approved_sha`). `onto_sha` is the target tip the row was last rebased onto,
-- `rebased_sha` the commit the gate judged, `landed_sha` the target's tip after the landing.
-- `pushed` is the push's own sentence (empty until one was tried).
CREATE TABLE IF NOT EXISTS merge_queue (
    id              TEXT PRIMARY KEY,
    review_id       TEXT NOT NULL,
    repository      TEXT NOT NULL,
    target          TEXT NOT NULL,
    branch          TEXT NOT NULL,
    worktree        TEXT,
    approved_sha    TEXT NOT NULL,
    approved_by     TEXT NOT NULL,
    priority        TEXT NOT NULL,
    fixes           TEXT,
    state           TEXT NOT NULL,
    owner           TEXT NOT NULL DEFAULT '',
    onto_sha        TEXT,
    rebased_sha     TEXT,
    landed_sha      TEXT,
    pushed          TEXT NOT NULL DEFAULT '',
    gate_steps_json TEXT NOT NULL DEFAULT '[]',
    evidence        TEXT NOT NULL,
    created_ms      INTEGER NOT NULL,
    state_ms        INTEGER NOT NULL,
    updated_ms      INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS merge_queue_repo_state ON merge_queue (repository, state);

-- **Every move of every row, append-only** (requirement 2). `queue` is `review`, `merge` or
-- `target`; `from_state` is NULL on the row's birth. Nothing updates or deletes a transition.
CREATE TABLE IF NOT EXISTS queue_transition (
    seq         INTEGER PRIMARY KEY AUTOINCREMENT,
    queue       TEXT NOT NULL,
    entry_id    TEXT NOT NULL,
    repository  TEXT NOT NULL,
    from_state  TEXT,
    to_state    TEXT NOT NULL,
    at_ms       INTEGER NOT NULL,
    by          TEXT NOT NULL,
    why         TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS queue_transition_entry ON queue_transition (queue, entry_id, seq);
CREATE TRIGGER IF NOT EXISTS queue_transition_no_update
BEFORE UPDATE ON queue_transition BEGIN
    SELECT RAISE(ABORT, 'queue_transition is append-only: no UPDATE');
END;
CREATE TRIGGER IF NOT EXISTS queue_transition_no_delete
BEFORE DELETE ON queue_transition BEGIN
    SELECT RAISE(ABORT, 'queue_transition is append-only: no DELETE');
END;

-- **Who serves a repository's queues** (requirement 1, decision 1). One row per repository.
CREATE TABLE IF NOT EXISTS queue_lease (
    repository   TEXT PRIMARY KEY,
    owner        TEXT NOT NULL,
    pid          INTEGER NOT NULL,
    host         TEXT NOT NULL,
    build        TEXT NOT NULL,
    schema       INTEGER NOT NULL,
    heartbeat_ms INTEGER NOT NULL,
    acquired_ms  INTEGER NOT NULL
);

-- **A Claude Code reviewer's row** (R116, schema 44): the conversation `session_id` a re-review
-- resumes, and the run in flight while one is (`handle`). A `review_queue` row whose `reviewer` is
-- this `handle` is a PROCESS and not a session of this daemon.
CREATE TABLE IF NOT EXISTS claude_review (
    entry_id   TEXT PRIMARY KEY,
    repository TEXT NOT NULL,
    branch     TEXT NOT NULL,
    session_id TEXT,
    handle     TEXT,
    at_ms      INTEGER NOT NULL
);

-- **The target branch's own health** (decisions 10, 11): the last tip gated, and what came of it.
CREATE TABLE IF NOT EXISTS target_health (
    repository      TEXT NOT NULL,
    target          TEXT NOT NULL,
    sha             TEXT NOT NULL,
    state           TEXT NOT NULL,
    checked_ms      INTEGER NOT NULL,
    evidence        TEXT NOT NULL,
    gate_steps_json TEXT NOT NULL DEFAULT '[]',
    PRIMARY KEY (repository, target)
);

-- **The gate running right now** (schema 61): one row per repository, written by the worker that
-- runs it and deleted when its verdict is applied. `run_id` names ONE run, so a stop asked for a
-- gate that has since ended is not applied to the next one. `entry` is the row the gate is for (or
-- a train's rows, comma-joined), empty for a target's own tip - which is what decides who may stop it.
CREATE TABLE IF NOT EXISTS gate_live (
    repository  TEXT PRIMARY KEY,
    run_id      TEXT NOT NULL,
    kind        TEXT NOT NULL,
    target      TEXT NOT NULL,
    entry       TEXT NOT NULL DEFAULT '',
    sha         TEXT NOT NULL,
    host        TEXT NOT NULL,
    dir         TEXT NOT NULL DEFAULT '',
    step        INTEGER NOT NULL DEFAULT 0,
    of_step     INTEGER NOT NULL DEFAULT 0,
    command     TEXT NOT NULL DEFAULT '',
    step_ms     INTEGER NOT NULL DEFAULT 0,
    started_ms  INTEGER NOT NULL,
    stop_by     TEXT NOT NULL DEFAULT '',
    stop_why    TEXT NOT NULL DEFAULT '',
    owner       TEXT NOT NULL DEFAULT '',
    owner_pid   INTEGER NOT NULL DEFAULT 0,
    owner_host  TEXT NOT NULL DEFAULT '',
    pid         INTEGER NOT NULL DEFAULT 0
);
"#;

/// What a review row is about - a branch somebody wants landed, or the target's own tip.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReviewKind {
    /// A branch put up to land on the target.
    Branch,
    /// The target branch's RED tip - *"when main becomes red - main itself goes to review"*.
    /// Taken first, as soon as a reviewer is free.
    Target,
}

impl ReviewKind {
    pub const ALL: [ReviewKind; 2] = [ReviewKind::Branch, ReviewKind::Target];
    pub fn as_str(self) -> &'static str {
        match self {
            ReviewKind::Branch => "branch",
            ReviewKind::Target => "target",
        }
    }
    pub fn parse(word: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|k| k.as_str() == word)
    }
}

/// Where a review is - the review queue's closed set. Its outcome is a verdict; it never
/// touches git.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReviewState {
    /// Waiting for a reviewer.
    Waiting,
    /// A reviewer is on it - claimed by the lease holder (`owner`), with a deadline.
    Reviewing,
    /// Accepted, bound to `reviewed_sha`, and handed to the merge queue in the same
    /// transaction. Terminal for this queue.
    Approved,
    /// The reviewer said no. Terminal; the complaints go back to the branch's session.
    Rejected,
    /// The reviewer could not decide (`needs_human`). Terminal until a person rules.
    CannotDecide,
    /// The review could not be RUN - a reviewer that could not start, or attempts spent on
    /// deadlines. Raised at high severity (decision 4); not terminal: a person's `restart` or
    /// `approve` moves it, and a project that opted in merges it via its main session.
    Blocked,
    /// Taken out of the queue - by a person, or because the branch is already on the target.
    Withdrawn,
    /// Carried over from a store that predates the split, as a record and nothing else.
    Archived,
}

impl ReviewState {
    pub const ALL: [ReviewState; 8] = [
        ReviewState::Waiting,
        ReviewState::Reviewing,
        ReviewState::Approved,
        ReviewState::Rejected,
        ReviewState::CannotDecide,
        ReviewState::Blocked,
        ReviewState::Withdrawn,
        ReviewState::Archived,
    ];
    pub fn as_str(self) -> &'static str {
        match self {
            ReviewState::Waiting => "waiting",
            ReviewState::Reviewing => "reviewing",
            ReviewState::Approved => "approved",
            ReviewState::Rejected => "rejected",
            ReviewState::CannotDecide => "cannot_decide",
            ReviewState::Blocked => "blocked",
            ReviewState::Withdrawn => "withdrawn",
            ReviewState::Archived => "archived",
        }
    }
    pub fn parse(word: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|s| s.as_str() == word)
    }
    /// Still the review queue's business: waiting, under review, or blocked and raised.
    pub fn is_open(self) -> bool {
        matches!(
            self,
            ReviewState::Waiting | ReviewState::Reviewing | ReviewState::Blocked
        )
    }
    /// The rows a wake still has business with: [`Self::is_open`] plus `Approved`, whose branch
    /// is waiting for its landing. One list, because three wake paths read it and a fourth copy of
    /// it would drift from `is_open`'s meaning.
    pub const QUEUED: [ReviewState; 4] = [
        ReviewState::Waiting,
        ReviewState::Reviewing,
        ReviewState::Blocked,
        ReviewState::Approved,
    ];
}

/// Where a landing is - the merge queue's closed set. No model touches it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MergeState {
    /// Approved and waiting its turn.
    Queued,
    /// The lease holder (`owner`) is rebasing it and running the gate.
    Gating,
    /// On the target, pushed when there was somewhere to push.
    Landed,
    /// On the target locally, and the push to `origin` failed. A person has to push it.
    LandedLocal,
    /// The gate was red - the branch is bad. Terminal.
    Failed,
    /// The gate ran past its deadline and was killed (decision 9) - not `failed`.
    TimedOut,
    /// The rebase onto the target's tip conflicted. Terminal; reported, never resolved.
    Conflict,
    /// The branch moved after its approval (decision 6): the review row went back to
    /// `waiting`, and this row ends here.
    Moved,
    /// Infrastructure: the queue could not run the landing (no gate declared, a worktree
    /// that could not be made, a branch git cannot name). Raised; nothing about the branch is
    /// judged.
    Blocked,
    /// Taken out by a person.
    Withdrawn,
}

impl MergeState {
    pub const ALL: [MergeState; 10] = [
        MergeState::Queued,
        MergeState::Gating,
        MergeState::Landed,
        MergeState::LandedLocal,
        MergeState::Failed,
        MergeState::TimedOut,
        MergeState::Conflict,
        MergeState::Moved,
        MergeState::Blocked,
        MergeState::Withdrawn,
    ];
    pub fn as_str(self) -> &'static str {
        match self {
            MergeState::Queued => "queued",
            MergeState::Gating => "gating",
            MergeState::Landed => "landed",
            MergeState::LandedLocal => "landed_local",
            MergeState::Failed => "failed",
            MergeState::TimedOut => "timed_out",
            MergeState::Conflict => "conflict",
            MergeState::Moved => "moved",
            MergeState::Blocked => "blocked",
            MergeState::Withdrawn => "withdrawn",
        }
    }
    pub fn parse(word: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|s| s.as_str() == word)
    }
    /// Still the merge queue's business.
    pub fn is_open(self) -> bool {
        matches!(
            self,
            MergeState::Queued | MergeState::Gating | MergeState::Blocked
        )
    }
}

/// The target branch's health - what the last gate of its tip said (decision 10).
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HealthState {
    /// The tip is being gated now.
    Gating,
    /// The gate passed at `sha`.
    Green,
    /// The gate failed at `sha` - an emergency: the merge queue lands nothing but the fix.
    Red,
    /// The gate ran past its deadline at `sha`. Nothing lands on a tip nobody could judge.
    TimedOut,
    /// The gate could not run at `sha` (none declared, a worktree that could not be made).
    Blocked,
}

impl HealthState {
    pub const ALL: [HealthState; 5] = [
        HealthState::Gating,
        HealthState::Green,
        HealthState::Red,
        HealthState::TimedOut,
        HealthState::Blocked,
    ];
    pub fn as_str(self) -> &'static str {
        match self {
            HealthState::Gating => "gating",
            HealthState::Green => "green",
            HealthState::Red => "red",
            HealthState::TimedOut => "timed_out",
            HealthState::Blocked => "blocked",
        }
    }
    pub fn parse(word: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|s| s.as_str() == word)
    }
}

/// One review row - see the `review_queue` table in [`QUEUES_SQL`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReviewRow {
    pub id: String,
    /// The repository, canonical (the main checkout's path). `''` on a row carried over from a
    /// v23 store before a daemon resolved it.
    pub repository: String,
    /// The target branch the work is for (decision 12). `''` until resolved, as above.
    pub target: String,
    pub kind: ReviewKind,
    /// The session that enqueued it (the child that finished the branch).
    pub session_id: String,
    pub branch: String,
    pub worktree: Option<String>,
    pub base_sha: String,
    /// The head put in front of the reviewer, `''` when nobody has read it yet.
    pub head_sha: String,
    pub brief: String,
    pub priority: MergePriority,
    /// The red target sha this branch was opened to fix, when it was.
    pub fixes: Option<String>,
    pub state: ReviewState,
    /// The lease holder that claimed it while `reviewing`; `''` otherwise.
    pub owner: String,
    /// The reviewer child's handle, once one was started.
    pub reviewer: Option<String>,
    /// When the reviewer's time is up, Unix ms.
    pub deadline_ms: Option<u64>,
    /// Attempts that ended without a verdict since the last restart.
    pub attempts: u32,
    /// The last attempt's failure, verbatim.
    pub failure: String,
    /// `accept`, `reject` or `needs_human` - the gatekeeper's words - once judged.
    pub verdict: Option<String>,
    /// `reviewer:<handle>` or `operator:<session>`.
    pub verdict_by: Option<String>,
    /// The head the verdict judged (decision 6).
    pub reviewed_sha: Option<String>,
    /// The merge base the verdict was asked to diff from: `merge-base <branch> <target>` at the
    /// moment its reviewer started, not the row's `base_sha`, which is the base the branch was cut
    /// from and is never refreshed. `None` on a verdict written before this was kept, which reads
    /// as "judged the diff the row named then", and on a row nobody has judged.
    pub reviewed_base: Option<String>,
    pub reasons: Vec<String>,
    pub files: Vec<String>,
    pub commands: Vec<String>,
    /// The reason for the state, in the queue's words.
    pub evidence: String,
    pub created_ms: u64,
    /// When the row entered its current state - what the pane's age is measured from.
    pub state_ms: u64,
    pub updated_ms: u64,
}

/// A Claude Code reviewer's row - see the `claude_review` table in [`QUEUES_SQL`]. One review has
/// one conversation, so a re-review of a new head continues it rather than starting a reviewer that
/// must read the branch from nothing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClaudeReview {
    /// The `review_queue` row this is the reviewer of.
    pub entry_id: String,
    pub repository: String,
    pub branch: String,
    /// What `claude --resume` takes to continue the conversation.
    pub session_id: Option<String>,
    /// The run in flight, while one is: `review_queue.reviewer` equal to this is a process, which
    /// is the one thing this table says that the row cannot.
    pub handle: Option<String>,
    pub at_ms: u64,
}

/// One merge row - see the `merge_queue` table in [`QUEUES_SQL`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MergeRow {
    pub id: String,
    pub review_id: String,
    pub repository: String,
    pub target: String,
    pub branch: String,
    pub worktree: Option<String>,
    /// The head the approving verdict judged - the only head this row may land.
    pub approved_sha: String,
    pub approved_by: String,
    pub priority: MergePriority,
    pub fixes: Option<String>,
    pub state: MergeState,
    pub owner: String,
    pub onto_sha: Option<String>,
    pub rebased_sha: Option<String>,
    pub landed_sha: Option<String>,
    pub pushed: String,
    pub gate_steps: Vec<MergeGateStep>,
    pub evidence: String,
    pub created_ms: u64,
    pub state_ms: u64,
    pub updated_ms: u64,
}

/// One move of one row, as the transition table keeps it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueueTransition {
    pub seq: i64,
    /// `review`, `merge` or `target`.
    pub queue: String,
    pub entry_id: String,
    pub repository: String,
    /// `None` on the row's birth.
    pub from_state: Option<String>,
    pub to_state: String,
    pub at_ms: u64,
    pub by: String,
    pub why: String,
}

/// The lease on a repository's queues - who serves them, and how recently it said so.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueueLease {
    pub repository: String,
    /// The owner's identity: host, pid and start time, so a reused pid is not the same owner.
    pub owner: String,
    pub pid: u32,
    pub host: String,
    /// What the owner's binary is, for the pane: a person reading *who serves this* needs to
    /// know which build it is.
    pub build: String,
    /// The schema the owner's binary knows.
    pub schema: i64,
    pub heartbeat_ms: u64,
    pub acquired_ms: u64,
}

/// Who is asking for a lease - the claimant's half of [`QueueLease`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LeaseClaim {
    pub owner: String,
    pub pid: u32,
    pub host: String,
    pub build: String,
}

/// What a claim came to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LeaseOutcome {
    /// This claimant holds it now. `previous` is the lease it replaced - an EXPIRED one, never
    /// a live one - or `None` when nobody held it or the claimant already did. Recovery reads
    /// it: rows the previous owner held mid-work are the ones it may move.
    Held { previous: Option<QueueLease> },
    /// Somebody else holds it, and its heartbeat is live.
    HeldBy(QueueLease),
    /// This build does not match the store - the file's schema is not the one this binary
    /// knows. Such a daemon serves no queue (requirement 1).
    WrongSchema { store: i64, mine: i64 },
}

/// The target branch's health row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TargetHealth {
    pub repository: String,
    pub target: String,
    pub sha: String,
    pub state: HealthState,
    pub checked_ms: u64,
    pub evidence: String,
    pub gate_steps: Vec<MergeGateStep>,
}

/// What is under the gate a repository is running right now - see the `gate_live` table. It is a
/// PUBLISHED fact, not the worker's own state: another daemon's session is what asks, and a stop asked
/// here is answered by the worker on its next pass.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LiveGate {
    pub repository: String,
    /// One run: a stop that names a run which has ended is not applied to the next.
    pub run_id: String,
    /// `target` for a target's own tip, `land` for one row, `train` for several.
    pub kind: String,
    pub target: String,
    /// The merge row (or the train's rows, comma-joined); `''` for a target's tip.
    pub entry: String,
    pub sha: String,
    /// Where it runs: `local`, a declared host's name, or either one with ` (firecode)`.
    pub host: String,
    /// The build directory on that machine, which is where `status` reads the room left.
    pub dir: String,
    pub step: usize,
    pub of_step: usize,
    pub command: String,
    /// When the step now running started; `started_ms` is when the gate did.
    pub step_ms: u64,
    pub started_ms: u64,
    /// Who asked for this gate to be stopped, and why - empty until somebody does.
    pub stop_by: String,
    pub stop_why: String,
    /// The daemon that published this row: its lease owner identity, pid and host.
    pub owner: String,
    pub owner_pid: u32,
    pub owner_host: String,
    /// The process group of the step running now, where the gate runs on this box.
    pub pid: u32,
}

impl LiveGate {
    /// The rows this gate is for - one, or a train's several; empty for a target's tip.
    pub fn entries(&self) -> Vec<&str> {
        self.entry
            .split(',')
            .filter(|e| !e.is_empty())
            .collect::<Vec<_>>()
    }

    /// A stop was asked for this run and the worker has not honoured it yet.
    pub fn stopping(&self) -> bool {
        !self.stop_by.is_empty()
    }
}

/// A conditional move's guard and what it writes. `expect_owner` is the second half of
/// `WHERE state = ? AND owner = ?`; `sets` are further columns the move writes, by name.
#[derive(Debug, Clone, Default)]
pub struct Move {
    pub by: String,
    pub why: String,
    pub expect_owner: Option<String>,
    pub sets: Vec<(&'static str, Value)>,
}

impl Move {
    pub fn new(by: impl Into<String>, why: impl Into<String>) -> Self {
        Move {
            by: by.into(),
            why: why.into(),
            ..Default::default()
        }
    }
    /// Only if the row's `owner` is this one.
    pub fn owned_by(mut self, owner: impl Into<String>) -> Self {
        self.expect_owner = Some(owner.into());
        self
    }
    /// Write `column` too. The column names are this module's own constants at every call site;
    /// nothing a person types reaches here.
    pub fn set(mut self, column: &'static str, value: impl IntoColumn) -> Self {
        self.sets.push((column, value.into_column()));
        self
    }
    /// Write `column` NULL.
    pub fn clear(mut self, column: &'static str) -> Self {
        self.sets.push((column, Value::Null));
        self
    }
}

/// What a [`Move`] may write into a column - text and integers, which is every column a move
/// writes.
pub trait IntoColumn {
    fn into_column(self) -> Value;
}
impl IntoColumn for &str {
    fn into_column(self) -> Value {
        Value::Text(self.to_string())
    }
}
impl IntoColumn for String {
    fn into_column(self) -> Value {
        Value::Text(self)
    }
}
impl IntoColumn for &String {
    fn into_column(self) -> Value {
        Value::Text(self.clone())
    }
}
impl IntoColumn for u64 {
    fn into_column(self) -> Value {
        Value::Integer(self as i64)
    }
}
impl IntoColumn for u32 {
    fn into_column(self) -> Value {
        Value::Integer(self as i64)
    }
}
impl IntoColumn for i64 {
    fn into_column(self) -> Value {
        Value::Integer(self)
    }
}

/// A new review row's fields - the enqueuer's half.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewReview {
    pub id: String,
    pub repository: String,
    pub target: String,
    pub kind: ReviewKind,
    pub session_id: String,
    pub branch: String,
    pub worktree: Option<String>,
    pub base_sha: String,
    pub head_sha: String,
    pub brief: String,
    pub priority: MergePriority,
    pub fixes: Option<String>,
    pub evidence: String,
}

/// The verdict that approves a review, as [`Store::approve_review`] writes it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Approval {
    /// The state the row is expected to be in (`reviewing` for a reviewer's verdict; whatever a
    /// person saw for an approve-over).
    pub expect: ReviewState,
    pub expect_owner: Option<String>,
    /// The head the verdict judged - becomes `approved_sha` on the merge row.
    pub reviewed_sha: String,
    /// The merge base that verdict was asked to diff from, when the queue knew one: the branch's
    /// real base at the moment its reviewer started. `""` writes NULL - a verdict nobody handed a
    /// base (a person's approve-over), which reads as "judged the diff the row named then".
    pub reviewed_base: String,
    /// `reviewer:<handle>` or `operator:<session>`.
    pub by: String,
    pub reasons: Vec<String>,
    pub files: Vec<String>,
    pub commands: Vec<String>,
    pub why: String,
    /// The merge row's id.
    pub merge_id: String,
}

const REVIEW_COLUMNS: &str = "id, repository, target, kind, session_id, branch, worktree, \
     base_sha, head_sha, brief, priority, fixes, state, owner, reviewer, deadline_ms, attempts, \
     failure, verdict, verdict_by, reviewed_sha, reasons_json, files_json, commands_json, \
     evidence, created_ms, state_ms, updated_ms, reviewed_base";

const MERGE_COLUMNS: &str = "id, review_id, repository, target, branch, worktree, approved_sha, \
     approved_by, priority, fixes, state, owner, onto_sha, rebased_sha, landed_sha, pushed, \
     gate_steps_json, evidence, created_ms, state_ms, updated_ms";

/// The columns a [`Move`] may write on `review_queue` - the guard that keeps a typo from
/// becoming SQL.
const REVIEW_SETTABLE: &[&str] = &[
    "repository",
    "target",
    "head_sha",
    "owner",
    "reviewer",
    "deadline_ms",
    "attempts",
    "failure",
    "verdict",
    "verdict_by",
    "reviewed_sha",
    "reviewed_base",
    "reasons_json",
    "files_json",
    "commands_json",
    "fixes",
    "priority",
];

const MERGE_SETTABLE: &[&str] = &[
    "owner",
    "onto_sha",
    "rebased_sha",
    "landed_sha",
    "pushed",
    "gate_steps_json",
    "approved_sha",
];

fn ms(v: i64) -> u64 {
    v.max(0) as u64
}

fn corrupt(table: &str, column: &str, word: &str) -> StoreError {
    StoreError::Corrupt(format!(
        "{table}.{column} {word:?} is not in this build's closed set — a row written by a build \
         this one does not know"
    ))
}

fn review_from_row(r: &rusqlite::Row) -> rusqlite::Result<Result<ReviewRow>> {
    let kind: String = r.get(3)?;
    let priority: String = r.get(10)?;
    let state: String = r.get(12)?;
    let reasons: String = r.get(21)?;
    let files: String = r.get(22)?;
    let commands: String = r.get(23)?;
    let deadline: Option<i64> = r.get(15)?;
    let attempts: i64 = r.get(16)?;
    let row = (|| -> Result<ReviewRow> {
        Ok(ReviewRow {
            id: r.get(0)?,
            repository: r.get(1)?,
            target: r.get(2)?,
            kind: ReviewKind::parse(&kind).ok_or_else(|| corrupt("review_queue", "kind", &kind))?,
            session_id: r.get(4)?,
            branch: r.get(5)?,
            worktree: r.get(6)?,
            base_sha: r.get(7)?,
            head_sha: r.get(8)?,
            brief: r.get(9)?,
            priority: MergePriority::parse(&priority)
                .ok_or_else(|| corrupt("review_queue", "priority", &priority))?,
            fixes: r.get(11)?,
            state: ReviewState::parse(&state)
                .ok_or_else(|| corrupt("review_queue", "state", &state))?,
            owner: r.get(13)?,
            reviewer: r.get(14)?,
            deadline_ms: deadline.map(ms),
            attempts: attempts.max(0) as u32,
            failure: r.get(17)?,
            verdict: r.get(18)?,
            verdict_by: r.get(19)?,
            reviewed_sha: r.get(20)?,
            reasons: serde_json::from_str(&reasons)?,
            files: serde_json::from_str(&files)?,
            commands: serde_json::from_str(&commands)?,
            evidence: r.get(24)?,
            created_ms: ms(r.get(25)?),
            state_ms: ms(r.get(26)?),
            updated_ms: ms(r.get(27)?),
            // Appended last in `REVIEW_COLUMNS`, so a store migrated from an older schema reads it
            // NULL and every index above it keeps its meaning.
            reviewed_base: r.get(28)?,
        })
    })();
    Ok(row)
}

fn merge_from_row(r: &rusqlite::Row) -> rusqlite::Result<Result<MergeRow>> {
    let priority: String = r.get(8)?;
    let state: String = r.get(10)?;
    let steps: String = r.get(16)?;
    let row = (|| -> Result<MergeRow> {
        Ok(MergeRow {
            id: r.get(0)?,
            review_id: r.get(1)?,
            repository: r.get(2)?,
            target: r.get(3)?,
            branch: r.get(4)?,
            worktree: r.get(5)?,
            approved_sha: r.get(6)?,
            approved_by: r.get(7)?,
            priority: MergePriority::parse(&priority)
                .ok_or_else(|| corrupt("merge_queue", "priority", &priority))?,
            fixes: r.get(9)?,
            state: MergeState::parse(&state)
                .ok_or_else(|| corrupt("merge_queue", "state", &state))?,
            owner: r.get(11)?,
            onto_sha: r.get(12)?,
            rebased_sha: r.get(13)?,
            landed_sha: r.get(14)?,
            pushed: r.get(15)?,
            gate_steps: serde_json::from_str(&steps)?,
            evidence: r.get(17)?,
            created_ms: ms(r.get(18)?),
            state_ms: ms(r.get(19)?),
            updated_ms: ms(r.get(20)?),
        })
    })();
    Ok(row)
}

const LIVE_GATE_COLUMNS: &str = "repository, run_id, kind, target, entry, sha, host, dir, step, of_step, command, step_ms, started_ms, stop_by, stop_why, owner, owner_pid, owner_host, pid";

fn live_gate_from_row(r: &rusqlite::Row) -> rusqlite::Result<LiveGate> {
    Ok(LiveGate {
        repository: r.get(0)?,
        run_id: r.get(1)?,
        kind: r.get(2)?,
        target: r.get(3)?,
        entry: r.get(4)?,
        sha: r.get(5)?,
        host: r.get(6)?,
        dir: r.get(7)?,
        step: ms(r.get(8)?) as usize,
        of_step: ms(r.get(9)?) as usize,
        command: r.get(10)?,
        step_ms: ms(r.get(11)?),
        started_ms: ms(r.get(12)?),
        stop_by: r.get(13)?,
        stop_why: r.get(14)?,
        owner: r.get(15)?,
        owner_pid: r.get::<_, i64>(16)?.max(0) as u32,
        owner_host: r.get(17)?,
        pid: r.get::<_, i64>(18)?.max(0) as u32,
    })
}

fn lease_from_row(r: &rusqlite::Row) -> rusqlite::Result<QueueLease> {
    Ok(QueueLease {
        repository: r.get(0)?,
        owner: r.get(1)?,
        pid: r.get::<_, i64>(2)?.max(0) as u32,
        host: r.get(3)?,
        build: r.get(4)?,
        schema: r.get(5)?,
        heartbeat_ms: ms(r.get(6)?),
        acquired_ms: ms(r.get(7)?),
    })
}

const LEASE_COLUMNS: &str =
    "repository, owner, pid, host, build, schema, heartbeat_ms, acquired_ms";

/// Append one transition. Called inside the transaction of the move it records.
#[allow(clippy::too_many_arguments)]
fn record(
    conn: &rusqlite::Connection,
    queue: &str,
    entry_id: &str,
    repository: &str,
    from: Option<&str>,
    to: &str,
    at_ms: u64,
    by: &str,
    why: &str,
) -> Result<()> {
    conn.execute(
        "INSERT INTO queue_transition (queue, entry_id, repository, from_state, to_state, at_ms, by, why)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
        params![queue, entry_id, repository, from, to, at_ms as i64, by, why],
    )?;
    Ok(())
}

impl Store {
    /// The schema the FILE says it is, read now - not the one this connection opened at.
    /// The lease claim reads it in its own transaction (requirement 1).
    pub fn stored_schema_version(&self) -> Result<i64> {
        Ok(self
            .conn()
            .query_row("SELECT version FROM schema_version", [], |r| r.get(0))?)
    }

    // ===== The review queue =====

    /// Put a branch up for review. `false` when a row with this id is already there (the
    /// same child enqueued twice is one row), and nothing is written then.
    pub fn enqueue_review(&self, new: &NewReview, by: &str, now_ms: u64) -> Result<bool> {
        self.write_tx(|tx| self.enqueue_review_on(tx, new, by, now_ms))
    }

    /// [`Store::enqueue_review`] on a connection whose transaction the CALLER holds: a migration's
    /// arm runs inside one, and SQLite refuses a `BEGIN` there, so this write has to join it.
    pub(super) fn enqueue_review_on(
        &self,
        conn: &rusqlite::Connection,
        new: &NewReview,
        by: &str,
        now_ms: u64,
    ) -> Result<bool> {
        let n = conn.execute(
            "INSERT OR IGNORE INTO review_queue
               (id, repository, target, kind, session_id, branch, worktree, base_sha, head_sha,
                brief, priority, fixes, state, owner, evidence, created_ms, state_ms, updated_ms)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, 'waiting', '', ?13, ?14, ?14, ?14)",
            params![
                new.id,
                new.repository,
                new.target,
                new.kind.as_str(),
                new.session_id,
                new.branch,
                new.worktree,
                new.base_sha,
                new.head_sha,
                new.brief,
                new.priority.as_str(),
                new.fixes,
                new.evidence,
                now_ms as i64,
            ],
        )?;
        if n == 1 {
            record(
                conn,
                "review",
                &new.id,
                &new.repository,
                None,
                ReviewState::Waiting.as_str(),
                now_ms,
                by,
                &new.evidence,
            )?;
        }
        Ok(n == 1)
    }

    /// Every review row, every state - or one repository's. A row this build cannot read is an
    /// error naming the word, never a shorter list.
    pub fn review_rows(&self, repository: Option<&str>) -> Result<Vec<ReviewRow>> {
        let sql = match repository {
            Some(_) => format!(
                "SELECT {REVIEW_COLUMNS} FROM review_queue WHERE repository = ?1 ORDER BY created_ms, id"
            ),
            None => format!("SELECT {REVIEW_COLUMNS} FROM review_queue ORDER BY created_ms, id"),
        };
        let conn = self.conn();
        let mut st = conn.prepare(&sql)?;
        let rows: Vec<Result<ReviewRow>> = match repository {
            Some(r) => st
                .query_map(params![r], review_from_row)?
                .collect::<rusqlite::Result<_>>()?,
            None => st
                .query_map([], review_from_row)?
                .collect::<rusqlite::Result<_>>()?,
        };
        rows.into_iter().collect()
    }

    /// The rows of `states` only - `review_rows` reads every row ever, which is the whole of the
    /// box's history for a reading taken on every wake. `states` empty is NO row, not every row: a
    /// caller with no filter has [`Self::review_rows`].
    pub fn review_rows_in(
        &self,
        repository: Option<&str>,
        states: &[ReviewState],
    ) -> Result<Vec<ReviewRow>> {
        if states.is_empty() {
            return Ok(Vec::new());
        }
        // The names are this build's own words, so the only parameter in this statement that came
        // from outside is the repository.
        let names = vec!["?"; states.len()].join(", ");
        let sql = match repository {
            Some(_) => format!(
                "SELECT {REVIEW_COLUMNS} FROM review_queue WHERE state IN ({names}) \
                 AND repository = ? ORDER BY created_ms, id"
            ),
            None => format!(
                "SELECT {REVIEW_COLUMNS} FROM review_queue WHERE state IN ({names}) \
                 ORDER BY created_ms, id"
            ),
        };
        let mut values: Vec<Value> = states
            .iter()
            .map(|s| Value::Text(s.as_str().to_string()))
            .collect();
        if let Some(r) = repository {
            values.push(Value::Text(r.to_string()));
        }
        let conn = self.conn();
        let mut st = conn.prepare(&sql)?;
        let rows: Vec<Result<ReviewRow>> = st
            .query_map(rusqlite::params_from_iter(values), review_from_row)?
            .collect::<rusqlite::Result<_>>()?;
        rows.into_iter().collect()
    }

    /// The review rows whose `updated_ms` is at or after `since_ms` - [`Self::review_rows`] bounded
    /// by AGE, for the reader that wants only the recent life of a row. Every move touches
    /// `updated_ms`, so it is the age a lifecycle reader means; a row nothing has touched since the
    /// bound is a row whose whole history is older than the day being read.
    pub fn review_rows_since(&self, since_ms: u64) -> Result<Vec<ReviewRow>> {
        let sql = format!(
            "SELECT {REVIEW_COLUMNS} FROM review_queue WHERE updated_ms >= ?1 ORDER BY created_ms, id"
        );
        let conn = self.conn();
        let mut st = conn.prepare(&sql)?;
        let rows: Vec<Result<ReviewRow>> = st
            .query_map(params![since_ms as i64], review_from_row)?
            .collect::<rusqlite::Result<_>>()?;
        rows.into_iter().collect()
    }

    pub fn review_row(&self, id: &str) -> Result<Option<ReviewRow>> {
        let sql = format!("SELECT {REVIEW_COLUMNS} FROM review_queue WHERE id = ?1");
        let row = self
            .conn()
            .query_row(&sql, params![id], review_from_row)
            .optional()?;
        row.transpose()
    }

    /// The Claude reviewer's row for one review, if it ever had one.
    pub fn claude_review(&self, entry_id: &str) -> Result<Option<ClaudeReview>> {
        let row = self
            .conn()
            .query_row(
                "SELECT entry_id, repository, branch, session_id, handle, at_ms \
                   FROM claude_review WHERE entry_id = ?1",
                params![entry_id],
                |r| {
                    Ok(ClaudeReview {
                        entry_id: r.get(0)?,
                        repository: r.get(1)?,
                        branch: r.get(2)?,
                        session_id: r.get(3)?,
                        handle: r.get(4)?,
                        at_ms: r.get::<_, i64>(5)? as u64,
                    })
                },
            )
            .optional()?;
        Ok(row)
    }

    /// Write what a run left behind. A NULL `session_id` keeps the conversation already stored (the
    /// next head resumes it) and a NULL `handle` ends the run, so one call serves both ends of a
    /// review and neither can erase the other's fact.
    pub fn put_claude_review(
        &self,
        entry_id: &str,
        repository: &str,
        branch: &str,
        session_id: Option<&str>,
        handle: Option<&str>,
        now_ms: u64,
    ) -> Result<()> {
        self.exec(
            "INSERT INTO claude_review (entry_id, repository, branch, session_id, handle, at_ms)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)
             ON CONFLICT(entry_id) DO UPDATE SET
                 session_id = COALESCE(excluded.session_id, claude_review.session_id),
                 handle     = excluded.handle,
                 at_ms      = excluded.at_ms",
            params![
                entry_id,
                repository,
                branch,
                session_id,
                handle,
                now_ms as i64
            ],
        )?;
        Ok(())
    }

    /// Drop the conversation a Claude review would resume: it was never written, so the next run
    /// starts a new one.
    pub fn forget_claude_conversation(&self, entry_id: &str) -> Result<()> {
        self.exec(
            "UPDATE claude_review SET session_id = NULL WHERE entry_id = ?1",
            params![entry_id],
        )?;
        Ok(())
    }

    /// Move a review row from `from` to `to`, only if it is still in `from` (and owned by
    /// `mv.expect_owner` when one is named), appending the transition in the same transaction.
    /// `Ok(false)` is *somebody else moved it first* - a fact, not an error.
    pub fn move_review(
        &self,
        id: &str,
        from: ReviewState,
        to: ReviewState,
        mv: &Move,
        now_ms: u64,
    ) -> Result<bool> {
        self.cas(
            "review_queue",
            "review",
            REVIEW_SETTABLE,
            id,
            from.as_str(),
            to.as_str(),
            mv,
            now_ms,
        )
    }

    /// The verdict that approves and the hand-off, in ONE transaction: the review row moves to
    /// `approved` with its sha, and the merge row is born from it.
    pub fn approve_review(&self, id: &str, a: &Approval, now_ms: u64) -> Result<bool> {
        self.write_tx(|tx| {
            let Some(row) = tx
                .query_row(
                    &format!("SELECT {REVIEW_COLUMNS} FROM review_queue WHERE id = ?1"),
                    params![id],
                    review_from_row,
                )
                .optional()?
                .transpose()?
            else {
                return Ok(false);
            };
            if row.state != a.expect || a.expect_owner.as_deref().is_some_and(|o| o != row.owner) {
                return Ok(false);
            }
            let n = tx.execute(
                "UPDATE review_queue SET state = 'approved', verdict = 'accept', verdict_by = ?3,
                 reviewed_sha = ?4, reasons_json = ?5, files_json = ?6, commands_json = ?7,
                 owner = '', deadline_ms = NULL, failure = '', evidence = ?8,
                 reviewed_base = NULLIF(?10, ''),
                 state_ms = ?9, updated_ms = ?9
              WHERE id = ?1 AND state = ?2",
                params![
                    id,
                    a.expect.as_str(),
                    a.by,
                    a.reviewed_sha,
                    serde_json::to_string(&a.reasons)?,
                    serde_json::to_string(&a.files)?,
                    serde_json::to_string(&a.commands)?,
                    a.why,
                    now_ms as i64,
                    a.reviewed_base,
                ],
            )?;
            if n != 1 {
                return Ok(false);
            }
            record(
                tx,
                "review",
                id,
                &row.repository,
                Some(a.expect.as_str()),
                ReviewState::Approved.as_str(),
                now_ms,
                &a.by,
                &a.why,
            )?;
            let born = format!("approved at {} by {}", a.reviewed_sha, a.by);
            tx.execute(
                "INSERT INTO merge_queue
               (id, review_id, repository, target, branch, worktree, approved_sha, approved_by,
                priority, fixes, state, owner, evidence, created_ms, state_ms, updated_ms)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, 'queued', '', ?11, ?12, ?12, ?12)",
                params![
                    a.merge_id,
                    id,
                    row.repository,
                    row.target,
                    row.branch,
                    row.worktree,
                    a.reviewed_sha,
                    a.by,
                    row.priority.as_str(),
                    row.fixes,
                    born,
                    now_ms as i64,
                ],
            )?;
            record(
                tx,
                "merge",
                &a.merge_id,
                &row.repository,
                None,
                MergeState::Queued.as_str(),
                now_ms,
                &a.by,
                &born,
            )?;
            Ok(true)
        })
    }

    // ===== The merge queue =====

    pub fn merge_rows(&self, repository: Option<&str>) -> Result<Vec<MergeRow>> {
        let sql = match repository {
            Some(_) => format!(
                "SELECT {MERGE_COLUMNS} FROM merge_queue WHERE repository = ?1 ORDER BY created_ms, id"
            ),
            None => format!("SELECT {MERGE_COLUMNS} FROM merge_queue ORDER BY created_ms, id"),
        };
        let conn = self.conn();
        let mut st = conn.prepare(&sql)?;
        let rows: Vec<Result<MergeRow>> = match repository {
            Some(r) => st
                .query_map(params![r], merge_from_row)?
                .collect::<rusqlite::Result<_>>()?,
            None => st
                .query_map([], merge_from_row)?
                .collect::<rusqlite::Result<_>>()?,
        };
        rows.into_iter().collect()
    }

    /// [`Self::merge_rows`] bounded by AGE, on the same fact as [`Self::review_rows_since`]:
    /// `updated_ms` is the row's newest move.
    pub fn merge_rows_since(&self, since_ms: u64) -> Result<Vec<MergeRow>> {
        let sql = format!(
            "SELECT {MERGE_COLUMNS} FROM merge_queue WHERE updated_ms >= ?1 ORDER BY created_ms, id"
        );
        let conn = self.conn();
        let mut st = conn.prepare(&sql)?;
        let rows: Vec<Result<MergeRow>> = st
            .query_map(params![since_ms as i64], merge_from_row)?
            .collect::<rusqlite::Result<_>>()?;
        rows.into_iter().collect()
    }

    pub fn merge_row(&self, id: &str) -> Result<Option<MergeRow>> {
        let sql = format!("SELECT {MERGE_COLUMNS} FROM merge_queue WHERE id = ?1");
        let row = self
            .conn()
            .query_row(&sql, params![id], merge_from_row)
            .optional()?;
        row.transpose()
    }

    /// [`Store::move_review`]'s twin for the merge queue.
    pub fn move_merge(
        &self,
        id: &str,
        from: MergeState,
        to: MergeState,
        mv: &Move,
        now_ms: u64,
    ) -> Result<bool> {
        self.cas(
            "merge_queue",
            "merge",
            MERGE_SETTABLE,
            id,
            from.as_str(),
            to.as_str(),
            mv,
            now_ms,
        )
    }

    /// A branch that moved after its approval goes back to review (decision 6): the merge
    /// row ends `moved` and its review row goes `approved → waiting` with the new head, in one
    /// transaction, so the branch is never in neither queue.
    pub fn send_back_to_review(
        &self,
        merge_id: &str,
        owner: &str,
        new_head: &str,
        by: &str,
        why: &str,
        now_ms: u64,
    ) -> Result<bool> {
        self.write_tx(|tx| {
            let Some(m) = tx
                .query_row(
                    &format!("SELECT {MERGE_COLUMNS} FROM merge_queue WHERE id = ?1"),
                    params![merge_id],
                    merge_from_row,
                )
                .optional()?
                .transpose()?
            else {
                return Ok(false);
            };
            let n = tx.execute(
                "UPDATE merge_queue SET state = 'moved', owner = '', evidence = ?3, state_ms = ?4,
                 updated_ms = ?4
              WHERE id = ?1 AND state = 'gating' AND owner = ?2",
                params![merge_id, owner, why, now_ms as i64],
            )?;
            if n != 1 {
                return Ok(false);
            }
            record(
                tx,
                "merge",
                merge_id,
                &m.repository,
                Some("gating"),
                "moved",
                now_ms,
                by,
                why,
            )?;
            let r = tx.execute(
                "UPDATE review_queue SET state = 'waiting', head_sha = ?2, verdict = NULL,
                 verdict_by = NULL, reviewed_sha = NULL, reviewed_base = NULL, reviewer = NULL,
                 attempts = 0,
                 failure = '', evidence = ?3, state_ms = ?4, updated_ms = ?4
              WHERE id = ?1 AND state = 'approved'",
                params![m.review_id, new_head, why, now_ms as i64],
            )?;
            if r == 1 {
                record(
                    tx,
                    "review",
                    &m.review_id,
                    &m.repository,
                    Some("approved"),
                    "waiting",
                    now_ms,
                    by,
                    why,
                )?;
            }
            Ok(true)
        })
    }

    /// The approval carried to a new head of the SAME change: a rebase is not a move (decision 6),
    /// so the verdict still judges the branch and what it needs is a landing for the head the branch
    /// is at now. One transaction, and the review row's shas move with the merge row that carries
    /// them, so no reader sees a landing whose approval names another head.
    ///
    /// `false` when the row is not `approved`, when the head it judged is no longer `expect_sha`,
    /// or when a landing at `new_head` is already in line: somebody else moved it, and this is not
    /// the question that was asked.
    pub fn carry_approval(
        &self,
        review_id: &str,
        expect_sha: &str,
        new_head: &str,
        by: &str,
        why: &str,
        now_ms: u64,
    ) -> Result<bool> {
        self.write_tx(|tx| {
            let Some(row) = tx
                .query_row(
                    &format!("SELECT {REVIEW_COLUMNS} FROM review_queue WHERE id = ?1"),
                    params![review_id],
                    review_from_row,
                )
                .optional()?
                .transpose()?
            else {
                return Ok(false);
            };
            let judged = row
                .reviewed_sha
                .as_deref()
                .filter(|s| !s.is_empty())
                .unwrap_or(&row.head_sha)
                .to_string();
            if row.state != ReviewState::Approved || judged != expect_sha {
                return Ok(false);
            }
            // A landing at this head already in line is this same carry asked twice (two doors
            // racing one branch): the first answer stands, rather than two landings carrying one
            // approval.
            let already: i64 = tx.query_row(
                "SELECT COUNT(*) FROM merge_queue
                  WHERE review_id = ?1 AND approved_sha = ?2
                    AND state IN ('queued', 'gating', 'blocked')",
                params![review_id, new_head],
                |r| r.get(0),
            )?;
            if already > 0 {
                return Ok(false);
            }
            // The landing's id is this store's to make, and it cannot collide: a retry inside one
            // millisecond would otherwise fail the INSERT rather than answer `false`, and a row id
            // is a thing a person reads back off the pane.
            let born_before: i64 = tx.query_row(
                "SELECT COUNT(*) FROM merge_queue WHERE review_id = ?1",
                params![review_id],
                |r| r.get(0),
            )?;
            let merge_id = format!("m-{review_id}-{now_ms}-{born_before}");
            let n = tx.execute(
                // `reviewed_base` stays what the verdict was GIVEN, not the merge base after the
                // rebase: this row's judgement is the one the reviewer handed, and the honest thing
                // to report beside it is the diff they were shown.
                "UPDATE review_queue SET head_sha = ?2, reviewed_sha = ?2, evidence = ?3,
                 state_ms = ?4, updated_ms = ?4
              WHERE id = ?1 AND state = 'approved'",
                params![review_id, new_head, why, now_ms as i64],
            )?;
            if n != 1 {
                return Ok(false);
            }
            record(
                tx,
                "review",
                review_id,
                &row.repository,
                Some(ReviewState::Approved.as_str()),
                ReviewState::Approved.as_str(),
                now_ms,
                by,
                why,
            )?;
            let born = format!("approved at {new_head} by {by}");
            tx.execute(
                "INSERT INTO merge_queue
               (id, review_id, repository, target, branch, worktree, approved_sha, approved_by,
                priority, fixes, state, owner, evidence, created_ms, state_ms, updated_ms)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, 'queued', '', ?11, ?12, ?12, ?12)",
                params![
                    merge_id,
                    review_id,
                    row.repository,
                    row.target,
                    row.branch,
                    row.worktree,
                    new_head,
                    by,
                    row.priority.as_str(),
                    row.fixes,
                    born,
                    now_ms as i64,
                ],
            )?;
            record(
                tx,
                "merge",
                &merge_id,
                &row.repository,
                None,
                MergeState::Queued.as_str(),
                now_ms,
                by,
                &born,
            )?;
            Ok(true)
        })
    }

    /// The branch moved after its approval and is NOT the change the verdict judged: the review row
    /// goes back to `waiting` at the new head and every landing it still had in line ends `moved`.
    /// [`Store::send_back_to_review`]'s rule, said by the door that noticed rather than by a pass of
    /// the gate; the branch is in one queue at every instant, as there.
    pub fn review_again(
        &self,
        review_id: &str,
        new_head: &str,
        by: &str,
        why: &str,
        now_ms: u64,
    ) -> Result<bool> {
        self.write_tx(|tx| {
            let Some(row) = tx
                .query_row(
                    &format!("SELECT {REVIEW_COLUMNS} FROM review_queue WHERE id = ?1"),
                    params![review_id],
                    review_from_row,
                )
                .optional()?
                .transpose()?
            else {
                return Ok(false);
            };
            if row.state != ReviewState::Approved {
                return Ok(false);
            }
            let n = tx.execute(
                "UPDATE review_queue SET state = 'waiting', head_sha = ?2, verdict = NULL,
                 verdict_by = NULL, reviewed_sha = NULL, reviewed_base = NULL, reviewer = NULL,
                 owner = '',
                 deadline_ms = NULL, attempts = 0, failure = '', evidence = ?3,
                 state_ms = ?4, updated_ms = ?4
              WHERE id = ?1 AND state = 'approved'",
                params![review_id, new_head, why, now_ms as i64],
            )?;
            if n != 1 {
                return Ok(false);
            }
            record(
                tx,
                "review",
                review_id,
                &row.repository,
                Some(ReviewState::Approved.as_str()),
                ReviewState::Waiting.as_str(),
                now_ms,
                by,
                why,
            )?;
            // The rows first, then the moves: a statement cannot be stepped while another one
            // reads the table it writes.
            let in_line: Vec<(String, String)> = {
                let mut st = tx.prepare(
                    "SELECT id, state FROM merge_queue
                      WHERE review_id = ?1 AND state IN ('queued', 'gating', 'blocked')",
                )?;
                let rows = st.query_map(params![review_id], |r| Ok((r.get(0)?, r.get(1)?)))?;
                rows.collect::<std::result::Result<Vec<_>, _>>()?
            };
            for (id, from) in in_line {
                tx.execute(
                    "UPDATE merge_queue SET state = 'moved', owner = '', evidence = ?3,
                     state_ms = ?4, updated_ms = ?4
                  WHERE id = ?1 AND state = ?2",
                    params![id, from, why, now_ms as i64],
                )?;
                record(
                    tx,
                    "merge",
                    &id,
                    &row.repository,
                    Some(&from),
                    MergeState::Moved.as_str(),
                    now_ms,
                    by,
                    why,
                )?;
            }
            Ok(true)
        })
    }

    // ===== History =====

    /// One row's moves, oldest first.
    pub fn transitions(&self, queue: &str, entry_id: &str) -> Result<Vec<QueueTransition>> {
        let conn = self.conn();
        let mut st = conn.prepare(
            "SELECT seq, queue, entry_id, repository, from_state, to_state, at_ms, by, why
               FROM queue_transition WHERE queue = ?1 AND entry_id = ?2 ORDER BY seq",
        )?;
        let rows = st
            .query_map(params![queue, entry_id], transition_from_row)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    /// The moves after `after_seq`, oldest first, at most `limit` - a follower's cursor read.
    /// Every repository's moves come back: the caller filters, so a cursor can pass a move it
    /// does not want without that move being read again.
    pub fn transitions_after(&self, after_seq: i64, limit: usize) -> Result<Vec<QueueTransition>> {
        let conn = self.conn();
        let mut st = conn.prepare(
            "SELECT seq, queue, entry_id, repository, from_state, to_state, at_ms, by, why
               FROM queue_transition WHERE seq > ?1 ORDER BY seq LIMIT ?2",
        )?;
        let rows = st
            .query_map(params![after_seq, limit as i64], transition_from_row)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    /// The highest move recorded so far, `0` on a store that has never moved a row.
    pub fn last_transition_seq(&self) -> Result<i64> {
        Ok(self.conn().query_row(
            "SELECT COALESCE(MAX(seq), 0) FROM queue_transition",
            [],
            |r| r.get(0),
        )?)
    }

    /// The last `limit` moves across every queue, newest LAST.
    pub fn recent_transitions(&self, limit: usize) -> Result<Vec<QueueTransition>> {
        let conn = self.conn();
        let mut st = conn.prepare(
            "SELECT seq, queue, entry_id, repository, from_state, to_state, at_ms, by, why
               FROM queue_transition ORDER BY seq DESC LIMIT ?1",
        )?;
        let mut rows = st
            .query_map(params![limit as i64], transition_from_row)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        rows.reverse();
        Ok(rows)
    }

    /// Record a move that is not a row's - the target's health, a lease changing hands.
    #[allow(clippy::too_many_arguments)]
    pub fn record_transition(
        &self,
        queue: &str,
        entry_id: &str,
        repository: &str,
        from: Option<&str>,
        to: &str,
        by: &str,
        why: &str,
        now_ms: u64,
    ) -> Result<()> {
        record(
            &self.conn(),
            queue,
            entry_id,
            repository,
            from,
            to,
            now_ms,
            by,
            why,
        )
    }

    // ===== The lease =====

    /// Claim, or renew, the lease on `repository`'s queues, by compare-and-swap, in one immediate
    /// transaction: the file's schema is read and compared to this build's before the claim.
    pub fn acquire_queue_lease(
        &self,
        repository: &str,
        me: &LeaseClaim,
        now_ms: u64,
        ttl_ms: u64,
    ) -> Result<LeaseOutcome> {
        self.write_tx(|tx| {
            let stored: i64 = tx.query_row("SELECT version FROM schema_version", [], |r| r.get(0))?;
            // What a mismatch means is the FLOOR's to say and not the version's: the version is
            // re-read live, in this transaction, so a daemon already running when a newer build
            // migrated the file learns it here rather than by failing a write.
            if !super::floor::readable_here(tx, stored)? {
                return Ok(LeaseOutcome::WrongSchema {
                    store: stored,
                    mine: SCHEMA_VERSION,
                });
            }
            let held: Option<QueueLease> = tx
                .query_row(
                    &format!("SELECT {LEASE_COLUMNS} FROM queue_lease WHERE repository = ?1"),
                    params![repository],
                    lease_from_row,
                )
                .optional()?;
            let previous = match held {
                Some(l) if l.owner == me.owner => None,
                Some(l) if now_ms.saturating_sub(l.heartbeat_ms) <= ttl_ms => {
                    return Ok(LeaseOutcome::HeldBy(l));
                }
                other => other,
            };
            let renewing = previous.is_none()
                && tx
                    .query_row(
                        "SELECT 1 FROM queue_lease WHERE repository = ?1 AND owner = ?2",
                        params![repository, me.owner],
                        |_| Ok(()),
                    )
                    .optional()?
                    .is_some();
            if renewing {
                tx.execute(
                    "UPDATE queue_lease SET heartbeat_ms = ?3 WHERE repository = ?1 AND owner = ?2",
                    params![repository, me.owner, now_ms as i64],
                )?;
            } else {
                tx.execute(
                    "INSERT INTO queue_lease (repository, owner, pid, host, build, schema, heartbeat_ms, acquired_ms)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?7)
                     ON CONFLICT(repository) DO UPDATE SET owner = excluded.owner, pid = excluded.pid,
                         host = excluded.host, build = excluded.build, schema = excluded.schema,
                         heartbeat_ms = excluded.heartbeat_ms, acquired_ms = excluded.acquired_ms",
                    params![
                        repository,
                        me.owner,
                        me.pid as i64,
                        me.host,
                        me.build,
                        SCHEMA_VERSION,
                        now_ms as i64
                    ],
                )?;
                let why = match &previous {
                    Some(p) => format!(
                        "took the lease over from {} (pid {}, {}), whose heartbeat was {} s old",
                        p.owner,
                        p.pid,
                        p.build,
                        now_ms.saturating_sub(p.heartbeat_ms) / 1000
                    ),
                    None => "took the free lease".to_string(),
                };
                record(
                    tx,
                    "lease",
                    repository,
                    repository,
                    previous.as_ref().map(|p| p.owner.as_str()),
                    &me.owner,
                    now_ms,
                    &me.owner,
                    &why,
                )?;
                // One lease, one gate: a gate_live row another daemon left is a gate whose daemon
                // is gone, and the new holder reaps it before anything can read it as running.
                let stale: Option<LiveGate> = tx
                    .query_row(
                        &format!(
                            "SELECT {LIVE_GATE_COLUMNS} FROM gate_live WHERE repository = ?1"
                        ),
                        params![repository],
                        live_gate_from_row,
                    )
                    .optional()?;
                if let Some(g) = stale.filter(|g| g.owner != me.owner) {
                    tx.execute(
                        "DELETE FROM gate_live WHERE repository = ?1 AND run_id = ?2",
                        params![repository, g.run_id],
                    )?;
                    let short: String = g.sha.chars().take(12).collect();
                    record(
                        tx,
                        "gate",
                        &g.run_id,
                        repository,
                        Some("running"),
                        "died",
                        now_ms,
                        &me.owner,
                        &format!(
                            "the gate at {short} died at step {} (its daemon is gone)",
                            g.step
                        ),
                    )?;
                }
            }
            Ok(LeaseOutcome::Held { previous })
        })
    }

    /// Say this owner is alive. `Ok(false)` is *the lease is not yours any more* and the caller
    /// stops serving at once; the schema is re-read too, for the same reason the claim does.
    pub fn heartbeat_queue_lease(
        &self,
        repository: &str,
        owner: &str,
        now_ms: u64,
    ) -> Result<bool> {
        let stored = self.stored_schema_version()?;
        if !super::floor::readable_here(&self.conn(), stored)? {
            return Ok(false);
        }
        let n = self.exec(
            "UPDATE queue_lease SET heartbeat_ms = ?3 WHERE repository = ?1 AND owner = ?2",
            params![repository, owner, now_ms as i64],
        )?;
        Ok(n == 1)
    }

    /// Give the lease up - on shutdown, so a successor need not wait out the heartbeat.
    pub fn release_queue_lease(&self, repository: &str, owner: &str, now_ms: u64) -> Result<bool> {
        self.write_tx(|tx| {
            let n = tx.execute(
                "DELETE FROM queue_lease WHERE repository = ?1 AND owner = ?2",
                params![repository, owner],
            )?;
            if n == 1 {
                record(
                    tx,
                    "lease",
                    repository,
                    repository,
                    Some(owner),
                    "released",
                    now_ms,
                    owner,
                    "the daemon serving it stopped and gave the lease up",
                )?;
            }
            Ok(n == 1)
        })
    }

    /// Give up a lease whose holder is gone: the supervisor's sweep, not the holder's own release.
    /// The row goes and the history keeps what it did.
    pub fn release_stale_lease(
        &self,
        repository: &str,
        owner: &str,
        by: &str,
        why: &str,
        expired_before_ms: u64,
        now_ms: u64,
    ) -> Result<bool> {
        self.write_tx(|tx| {
            let n = tx.execute(
                "DELETE FROM queue_lease WHERE repository = ?1 AND owner = ?2 AND heartbeat_ms < ?3",
                params![repository, owner, expired_before_ms as i64],
            )?;
            if n == 1 {
                record(
                    tx,
                    "lease",
                    repository,
                    repository,
                    Some(owner),
                    "released",
                    now_ms,
                    by,
                    why,
                )?;
            }
            Ok(n == 1)
        })
    }

    pub fn queue_leases(&self) -> Result<Vec<QueueLease>> {
        let conn = self.conn();
        let mut st = conn.prepare(&format!(
            "SELECT {LEASE_COLUMNS} FROM queue_lease ORDER BY repository"
        ))?;
        let rows = st
            .query_map([], lease_from_row)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    pub fn queue_lease(&self, repository: &str) -> Result<Option<QueueLease>> {
        Ok(self
            .conn()
            .query_row(
                &format!("SELECT {LEASE_COLUMNS} FROM queue_lease WHERE repository = ?1"),
                params![repository],
                lease_from_row,
            )
            .optional()?)
    }

    /// Recovery, and only the recovery a lease entitles: rows of `repository` that an owner other
    /// than me held mid-work. A review whose reviewer is a stored session stays claimed, by me, so
    /// the next pass reopens that session; anything else is put back in line.
    pub fn recover_queue(
        &self,
        repository: &str,
        me: &str,
        now_ms: u64,
        review_limit_ms: u64,
    ) -> Result<usize> {
        let mut moved = 0;
        for m in self.merge_rows(Some(repository))? {
            if m.state == MergeState::Gating && m.owner != me {
                let why = format!(
                    "the daemon that was gating it ({}) is gone — its lease expired or was \
                     released — so it goes back in line and is rebased and gated again",
                    m.owner
                );
                if self.move_merge(
                    &m.id,
                    MergeState::Gating,
                    MergeState::Queued,
                    &Move::new(me, why)
                        .owned_by(m.owner.clone())
                        .set("owner", ""),
                    now_ms,
                )? {
                    moved += 1;
                }
            }
        }
        for r in self.review_rows(Some(repository))? {
            if r.state == ReviewState::Reviewing && r.owner != me {
                // A Claude run is a process of the gone daemon, not a session: it goes back in line
                // and its claim resumes the conversation (`claude_review.session_id`).
                let process = match r.reviewer.as_deref() {
                    Some(child) => self
                        .claude_review(&r.id)?
                        .is_some_and(|c| c.handle.as_deref() == Some(child)),
                    None => false,
                };
                if let (Some(child), false) = (r.reviewer.as_deref(), process) {
                    let why = format!(
                        "the daemon whose reviewer was on it ({}) is gone; {me} takes the claim and \
                         reopens reviewer {child} on its stored session",
                        r.owner
                    );
                    if self.move_review(
                        &r.id,
                        ReviewState::Reviewing,
                        ReviewState::Reviewing,
                        &Move::new(me, why)
                            .owned_by(r.owner.clone())
                            .set("owner", me)
                            .set("deadline_ms", now_ms + review_limit_ms),
                        now_ms,
                    )? {
                        moved += 1;
                    }
                    continue;
                }
                let why = format!(
                    "the daemon whose reviewer was on it ({}) is gone, so it waits for a reviewer \
                     again",
                    r.owner
                );
                if self.move_review(
                    &r.id,
                    ReviewState::Reviewing,
                    ReviewState::Waiting,
                    &Move::new(me, why)
                        .owned_by(r.owner.clone())
                        .set("owner", "")
                        .clear("reviewer")
                        .clear("deadline_ms"),
                    now_ms,
                )? {
                    moved += 1;
                }
            }
        }
        Ok(moved)
    }

    // ===== The target's health =====

    pub fn target_health(&self, repository: &str, target: &str) -> Result<Option<TargetHealth>> {
        let row = self
            .conn()
            .query_row(
                "SELECT repository, target, sha, state, checked_ms, evidence, gate_steps_json
                   FROM target_health WHERE repository = ?1 AND target = ?2",
                params![repository, target],
                health_from_row,
            )
            .optional()?;
        row.transpose()
    }

    pub fn target_healths(&self) -> Result<Vec<TargetHealth>> {
        let conn = self.conn();
        let mut st = conn.prepare(
            "SELECT repository, target, sha, state, checked_ms, evidence, gate_steps_json
               FROM target_health ORDER BY repository, target",
        )?;
        let rows: Vec<Result<TargetHealth>> = st
            .query_map([], health_from_row)?
            .collect::<rusqlite::Result<_>>()?;
        rows.into_iter().collect()
    }

    /// Write the target's health, and the move in the history when the state changed.
    pub fn set_target_health(&self, h: &TargetHealth, by: &str) -> Result<()> {
        self.write_tx(|tx| {
            let before: Option<String> = tx
                .query_row(
                    "SELECT state FROM target_health WHERE repository = ?1 AND target = ?2",
                    params![h.repository, h.target],
                    |r| r.get(0),
                )
                .optional()?;
            tx.execute(
                "INSERT INTO target_health (repository, target, sha, state, checked_ms, evidence, gate_steps_json)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
             ON CONFLICT(repository, target) DO UPDATE SET sha = excluded.sha, state = excluded.state,
                 checked_ms = excluded.checked_ms, evidence = excluded.evidence,
                 gate_steps_json = excluded.gate_steps_json",
                params![
                    h.repository,
                    h.target,
                    h.sha,
                    h.state.as_str(),
                    h.checked_ms as i64,
                    h.evidence,
                    serde_json::to_string(&h.gate_steps)?,
                ],
            )?;
            if before.as_deref() != Some(h.state.as_str()) {
                record(
                    tx,
                    "target",
                    &h.target,
                    &h.repository,
                    before.as_deref(),
                    h.state.as_str(),
                    h.checked_ms,
                    by,
                    &format!("{} at {}", h.evidence, h.sha),
                )?;
            }
            Ok(())
        })
    }

    /// Publish the gate this repository is running - one row, replacing whatever a dead worker left.
    pub fn gate_began(&self, g: &LiveGate) -> Result<()> {
        self.exec(
            "INSERT INTO gate_live (repository, run_id, kind, target, entry, sha, host, dir, step,
                 of_step, command, step_ms, started_ms, stop_by, stop_why, owner, owner_pid,
                 owner_host, pid)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, '', '', ?14, ?15,
                 ?16, ?17)
             ON CONFLICT(repository) DO UPDATE SET run_id = excluded.run_id, kind = excluded.kind,
                 target = excluded.target, entry = excluded.entry, sha = excluded.sha,
                 host = excluded.host, dir = excluded.dir, step = excluded.step,
                 of_step = excluded.of_step, command = excluded.command,
                 step_ms = excluded.step_ms, started_ms = excluded.started_ms,
                 stop_by = '', stop_why = '', owner = excluded.owner,
                 owner_pid = excluded.owner_pid, owner_host = excluded.owner_host,
                 pid = excluded.pid",
            params![
                g.repository,
                g.run_id,
                g.kind,
                g.target,
                g.entry,
                g.sha,
                g.host,
                g.dir,
                g.step as i64,
                g.of_step as i64,
                g.command,
                g.step_ms as i64,
                g.started_ms as i64,
                g.owner,
                g.owner_pid as i64,
                g.owner_host,
                g.pid as i64,
            ],
        )?;
        Ok(())
    }

    /// The process group of the step a run is on: recorded while it runs, and cleared when the step ends.
    pub fn gate_pid_at(&self, repository: &str, run_id: &str, pid: u32) -> Result<()> {
        self.exec(
            "UPDATE gate_live SET pid = ?3 WHERE repository = ?1 AND run_id = ?2",
            params![repository, run_id, pid as i64],
        )?;
        Ok(())
    }

    /// The step a run is on, as the worker's own runner saw it - keyed by `run_id`, so a pass that
    /// races a gate's end cannot write its step onto the next run's row.
    pub fn gate_step_at(
        &self,
        repository: &str,
        run_id: &str,
        step: usize,
        of_step: usize,
        command: &str,
        step_ms: u64,
    ) -> Result<()> {
        self.exec(
            "UPDATE gate_live SET step = ?3, of_step = ?4, command = ?5, step_ms = ?6
              WHERE repository = ?1 AND run_id = ?2",
            params![
                repository,
                run_id,
                step as i64,
                of_step as i64,
                command,
                step_ms as i64
            ],
        )?;
        Ok(())
    }

    /// The run ended and its verdict is being applied: nothing is running here any more.
    pub fn gate_ended(&self, repository: &str, run_id: &str) -> Result<()> {
        self.exec(
            "DELETE FROM gate_live WHERE repository = ?1 AND run_id = ?2",
            params![repository, run_id],
        )?;
        Ok(())
    }

    /// Every repository's running gate, oldest first - what a pane lists beside the rows, so a gate
    /// on another machine is a thing a person can see rather than a sentence in a log.
    pub fn live_gates(&self) -> Result<Vec<LiveGate>> {
        let conn = self.conn();
        let mut st = conn.prepare(&format!(
            "SELECT {LIVE_GATE_COLUMNS} FROM gate_live ORDER BY started_ms, repository"
        ))?;
        let rows = st
            .query_map([], live_gate_from_row)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    /// The gate this repository is running, as its worker published it.
    pub fn live_gate(&self, repository: &str) -> Result<Option<LiveGate>> {
        Ok(self
            .conn()
            .query_row(
                &format!("SELECT {LIVE_GATE_COLUMNS} FROM gate_live WHERE repository = ?1"),
                params![repository],
                live_gate_from_row,
            )
            .optional()?)
    }

    /// Reap a gate row whose daemon is gone, and record the death in the history. `false` when the
    /// row was already gone or is another run's.
    pub fn gate_died(
        &self,
        repository: &str,
        run_id: &str,
        by: &str,
        why: &str,
        now_ms: u64,
    ) -> Result<bool> {
        self.reap_gate_row(repository, run_id, by, "died", why, now_ms)
    }

    /// Reap a gate row an operator stopped, and record that in the history.
    pub fn gate_stopped(
        &self,
        repository: &str,
        run_id: &str,
        by: &str,
        why: &str,
        now_ms: u64,
    ) -> Result<bool> {
        self.reap_gate_row(repository, run_id, by, "stopped", why, now_ms)
    }

    fn reap_gate_row(
        &self,
        repository: &str,
        run_id: &str,
        by: &str,
        to_state: &str,
        why: &str,
        now_ms: u64,
    ) -> Result<bool> {
        self.write_tx(|tx| {
            let n = tx.execute(
                "DELETE FROM gate_live WHERE repository = ?1 AND run_id = ?2",
                params![repository, run_id],
            )?;
            if n == 1 {
                record(
                    tx,
                    "gate",
                    run_id,
                    repository,
                    Some("running"),
                    to_state,
                    now_ms,
                    by,
                    why,
                )?;
            }
            Ok(n == 1)
        })
    }

    /// Ask the gate `run_id` to stop - `false` when that run is over and no such gate is running, which
    /// is the caller's answer to give (`status` shows what is there now).
    pub fn ask_gate_stop(
        &self,
        repository: &str,
        run_id: &str,
        by: &str,
        why: &str,
    ) -> Result<bool> {
        let n = self.exec(
            "UPDATE gate_live SET stop_by = ?3, stop_why = ?4
              WHERE repository = ?1 AND run_id = ?2",
            params![repository, run_id, by, why],
        )?;
        Ok(n == 1)
    }

    /// The v23 queue as it was archived - `(id, branch, state, evidence)` per row, for the
    /// pane and for a person deciding about rows the operator has not ruled on yet.
    pub fn archived_v23_queue(&self) -> Result<Vec<(String, String, String, String)>> {
        let there: bool = self
            .conn()
            .prepare(
                "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'merge_queue_v23'",
            )?
            .exists([])?;
        if !there {
            return Ok(Vec::new());
        }
        let conn = self.conn();
        let mut st = conn.prepare(
            "SELECT id, branch, state, evidence FROM merge_queue_v23 ORDER BY created_ms, id",
        )?;
        let rows = st
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    /// The conditional move both queues share. The guard is the WHERE; the history row is
    /// written only when the guard matched, in the same transaction.
    #[allow(clippy::too_many_arguments)]
    fn cas(
        &self,
        table: &str,
        queue: &str,
        settable: &[&str],
        id: &str,
        from: &str,
        to: &str,
        mv: &Move,
        now_ms: u64,
    ) -> Result<bool> {
        for (col, _) in &mv.sets {
            if !settable.contains(col) {
                return Err(StoreError::Refused(format!(
                    "`{col}` is not a column a move may write on {table}"
                )));
            }
        }
        self.write_tx(|tx| {
            let repository: Option<String> = tx
                .query_row(
                    &format!("SELECT repository FROM {table} WHERE id = ?1"),
                    params![id],
                    |r| r.get(0),
                )
                .optional()?;
            let Some(repository) = repository else {
                return Ok(false);
            };
            let mut sql = format!(
                "UPDATE {table} SET state = ?1, evidence = ?2, state_ms = ?3, updated_ms = ?3"
            );
            let mut values: Vec<Value> = vec![
                Value::Text(to.to_string()),
                Value::Text(mv.why.clone()),
                Value::Integer(now_ms as i64),
            ];
            for (col, v) in &mv.sets {
                values.push(v.clone());
                sql.push_str(&format!(", {col} = ?{}", values.len()));
            }
            values.push(Value::Text(id.to_string()));
            sql.push_str(&format!(" WHERE id = ?{}", values.len()));
            values.push(Value::Text(from.to_string()));
            sql.push_str(&format!(" AND state = ?{}", values.len()));
            if let Some(owner) = &mv.expect_owner {
                values.push(Value::Text(owner.clone()));
                sql.push_str(&format!(" AND owner = ?{}", values.len()));
            }
            let n = tx.execute(&sql, rusqlite::params_from_iter(values.iter()))?;
            if n != 1 {
                return Ok(false);
            }
            // `repository` may itself be one of the sets (a carried-over row being resolved); the
            // history names the repository the row belongs to after the move.
            let repository = mv
                .sets
                .iter()
                .find(|(c, _)| *c == "repository")
                .and_then(|(_, v)| match v {
                    Value::Text(t) => Some(t.clone()),
                    _ => None,
                })
                .unwrap_or(repository);
            record(
                tx,
                queue,
                id,
                &repository,
                Some(from),
                to,
                now_ms,
                &mv.by,
                &mv.why,
            )?;
            Ok(true)
        })
    }

    /// The v24 migration's queue half: archive the v23 tables by renaming them, create the new
    /// ones, and carry forward the rows the operator's decision says go on.
    pub(super) fn migrate_queues_to_v24(&self) -> Result<()> {
        let exists = |name: &str| -> Result<bool> {
            Ok(self
                .conn()
                .prepare("SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?1")?
                .exists(params![name])?)
        };
        // An old `merge_queue` is recognised by its own column, not by its name: a store already
        // at 24 has a `merge_queue` too.
        let old_merge = exists("merge_queue")?
            && self
                .conn()
                .prepare(
                    "SELECT 1 FROM pragma_table_info('merge_queue') WHERE name = 'needs_json'",
                )?
                .exists([])?;
        if old_merge && !exists("merge_queue_v23")? {
            self.conn()
                .execute_batch("ALTER TABLE merge_queue RENAME TO merge_queue_v23")?;
        }
        if exists("merge_review")? && !exists("merge_review_v23")? {
            self.conn()
                .execute_batch("ALTER TABLE merge_review RENAME TO merge_review_v23")?;
        }
        self.conn().execute_batch(QUEUES_SQL)?;
        if !exists("merge_queue_v23")? {
            return Ok(());
        }
        let has_reviews = exists("merge_review_v23")?;
        let now = super::now_ms() as u64;
        let carried: Vec<CarriedRow> = {
            let sql = if has_reviews {
                "SELECT q.id, q.session_id, q.branch, q.base_sha, q.priority, q.worktree, q.brief,
                        q.state, q.evidence, COALESCE(r.decision, '')
                   FROM merge_queue_v23 q LEFT JOIN merge_review_v23 r ON r.entry_id = q.id
                  WHERE q.state IN ('waiting', 'taken', 'stale')"
            } else {
                "SELECT id, session_id, branch, base_sha, priority, worktree, brief, state, evidence, ''
                   FROM merge_queue_v23 WHERE state IN ('waiting', 'taken', 'stale')"
            };
            let conn = self.conn();
            let mut st = conn.prepare(sql)?;
            st.query_map([], |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                    r.get(6)?,
                    r.get(7)?,
                    r.get(8)?,
                    r.get(9)?,
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?
        };
        for (id, session, branch, base, priority, worktree, brief, state, evidence, decision) in
            carried
        {
            if decision == "reject" {
                continue;
            }
            let priority = MergePriority::parse(&priority).unwrap_or(MergePriority::Subagent);
            let why = format!(
                "carried forward from the v23 queue (schema 24), where it was `{state}`: {}",
                if evidence.is_empty() {
                    "no reason on the row"
                } else {
                    evidence.as_str()
                }
            );
            self.enqueue_review_on(
                &self.conn(),
                &NewReview {
                    id,
                    repository: String::new(),
                    target: String::new(),
                    kind: ReviewKind::Branch,
                    session_id: session,
                    branch,
                    worktree,
                    base_sha: base,
                    head_sha: String::new(),
                    brief,
                    priority,
                    fixes: None,
                    evidence: why,
                },
                "migration v24",
                now,
            )?;
        }
        Ok(())
    }
}

/// A v23 row the v24 migration carries forward: id, session, branch, base, priority, worktree,
/// brief, state, evidence, and its review's decision (`''` when it had none).
type CarriedRow = (
    String,
    String,
    String,
    String,
    String,
    Option<String>,
    String,
    String,
    String,
    String,
);

fn transition_from_row(r: &rusqlite::Row) -> rusqlite::Result<QueueTransition> {
    Ok(QueueTransition {
        seq: r.get(0)?,
        queue: r.get(1)?,
        entry_id: r.get(2)?,
        repository: r.get(3)?,
        from_state: r.get(4)?,
        to_state: r.get(5)?,
        at_ms: ms(r.get(6)?),
        by: r.get(7)?,
        why: r.get(8)?,
    })
}

fn health_from_row(r: &rusqlite::Row) -> rusqlite::Result<Result<TargetHealth>> {
    let state: String = r.get(3)?;
    let steps: String = r.get(6)?;
    let row = (|| -> Result<TargetHealth> {
        Ok(TargetHealth {
            repository: r.get(0)?,
            target: r.get(1)?,
            sha: r.get(2)?,
            state: HealthState::parse(&state)
                .ok_or_else(|| corrupt("target_health", "state", &state))?,
            checked_ms: ms(r.get(4)?),
            evidence: r.get(5)?,
            gate_steps: serde_json::from_str(&steps)?,
        })
    })();
    Ok(row)
}

#[cfg(test)]
mod tests;
