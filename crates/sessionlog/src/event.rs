//! The session event enum every head and every log row reads, plus the envelope that
//! addresses one event to one session.
//!
//! ```text
//! TurnStarted{turn_id, model, ledger_head}
//! PromptProgress{turn_id, total, cache, processed, time_ms}
//! Delta{turn_id, target: Text|Reasoning, text}
//! ToolCallProposed{turn_id, call_id, name, args_digest}
//! DecisionRequested{req_id, kind, call_id, summary, options, deadline, on_timeout}
//! DecisionAnswered{req_id, outcome, by, basis, late: bool}
//! ToolStarted / ToolProgress / ToolFinished{call_id, outcome, ...}
//! TurnFinished{turn_id, finish_reason, usage, timings, ends_turn,
//!              prefix_check, dialect_template_sha}   - one ROUND's end
//! TurnEnded{turn_id}                                - the prompt's end, once
//! TurnInterrupted{turn_id, reason, partial_kept: bool, park?}
//! TurnFailed{turn_id, error, partial_kept: bool}   - not §4.5's; see the variant
//! ProviderTrouble{kind, model, detail, reset_ms, count, switched_to}
//! TranscriptAppended{item_id, kind, ledger_head, item?, body_bytes}
//! TranscriptContent{item_id, item}          - for a row too large to ride its announcement
//! HeadAttached / HeadDetached{head_id, kind, identity}
//! Warning{code, detail}
//! ModelRetry{host, attempts, said, log, ended, gone}   - one row's whole value; see the variant
//! FirstByte{model, host, tokens, cold, attempt, of, deadline_ms}   - one per SEND
//! Explain{turn_id, plan}
//! ```
//!
//! A new VARIANT, or a new word in a closed enum, moves `PROTOCOL_VERSION`: serde has no
//! catch-all, so an older peer cannot decode the frame and the two sides refuse the mismatch by
//! name at attach. An added, defaulted FIELD does not move it.

use serde::{Deserialize, Serialize};

/// Which channel a delta belongs to. `ToolCall` carries the model's raw `<function=` markup from
/// inside a tool call, so a head draws it as code rather than as prose.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeltaTarget {
    Text,
    Reasoning,
    ToolCall,
}

/// Prefill progress for one prompt, as it reaches a head: cached, processed, and how long it took.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct PromptProgress {
    pub total: u64,
    pub cache: u64,
    pub processed: u64,
    pub time_ms: u64,
    /// The daemon's own arithmetic, not the server's counters: a self-hosted door that answers
    /// neither `return_progress` nor a progress endpoint leaves a round with nothing on screen, so
    /// the daemon draws the bar it can - the prompt it is sending against the prefill speed this
    /// door has already shown - and says so. `processed` advances at that speed, which is how a
    /// head recovers the rate without another number on the wire. Absent is a measured frame; an
    /// older head reads an estimated one as a measured bar it cannot tell apart. Additive, no
    /// `PROTOCOL_VERSION` bump.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub estimated: bool,
}

/// A fold's prompt in the MODEL's own tokens, and how the daemon came by the number: the wire twin
/// of `letibot_turn::PromptSize`, a copy for `FinishReason`'s reason. `Reported` is what the
/// provider counted for the half's round; `Estimated` is the ledger's count through the pair the
/// session's last round measured. A head's `~` rests on the daemon's own statement, because a
/// `CompactionProgress`'s `prompt_tokens` is the BOX's count — several times the size on a door
/// that renders through another tokenizer — and a bare `tok` on it is the other unit's name.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PromptSize {
    Reported(u64),
    Estimated(u64),
}

/// Both sides of a file-editing call, bounded to what differs, as a `ToolFinished` carries it:
/// the edit a person wants to read is the diff, not two whole files.
pub use letibot_transcript::ToolEditExcerpt as ToolEdit;

/// A todo's state, on the wire. The same five words the store spells.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TodoStatus {
    Pending,
    InProgress,
    Completed,
    /// The operator set the row aside: it persists and the model still sees it, but the idle
    /// check stops asking. A copy rather than a re-export for [`TodoBy`]'s reason, and the word
    /// moves `PROTOCOL_VERSION` because a head built before it cannot decode it.
    Postponed,
    /// The operator struck the row off, and the row stays: `/todo rm N` writes this rather than
    /// deleting, because everything that was ever created stays in history.
    Cancelled,
}

/// Who wrote a todo, on the wire: the whole of the difference between the operator's items and
/// the model's, which share one list.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum TodoBy {
    #[default]
    Model,
    Operator,
    /// A parent session wrote it on a child's board. The string is the author verbatim -
    /// `Parent <full parent session id>` - so a child can tell what it decided from what it was
    /// told, and by whom.
    Parent(String),
    /// The merge queue wrote it on the gatekeeper's board - the one author that is not a session.
    /// The daemon refills this half from the store every pass and replaces it, so a row leaves when
    /// its entry's verdict arrives; an entry's STATE lives on the store's row, never here.
    Queue,
    /// An agent head driving the session wrote it, by its bare handle; `Peer <handle>` on the wire.
    Peer(String),
}

impl TodoBy {
    /// The author string for a parent's row: `Parent <session-id>`, verbatim and in full.
    pub fn parent_of(session_id: &str) -> TodoBy {
        TodoBy::Parent(format!("Parent {session_id}"))
    }
}

impl Serialize for TodoBy {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        match self {
            TodoBy::Model => s.serialize_str("model"),
            TodoBy::Operator => s.serialize_str("operator"),
            // The variant carries the author string, so the wire form is the string itself.
            TodoBy::Parent(author) => s.serialize_str(author),
            TodoBy::Queue => s.serialize_str("queue"),
            TodoBy::Peer(handle) => s.serialize_str(&format!("Peer {handle}")),
        }
    }
}

impl<'de> Deserialize<'de> for TodoBy {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<TodoBy, D::Error> {
        let word = String::deserialize(d)?;
        match word.as_str() {
            "model" => Ok(TodoBy::Model),
            "operator" => Ok(TodoBy::Operator),
            "queue" => Ok(TodoBy::Queue),
            // `Parent ...` is the one open spelling; any other word is refused by name rather
            // than read as the model's, which is what a catch-all would do.
            other if other.starts_with("Parent ") => Ok(TodoBy::Parent(other.to_string())),
            other if other.starts_with("Peer ") => Ok(TodoBy::Peer(other["Peer ".len()..].into())),
            other => Err(serde::de::Error::custom(format!(
                "`{other}` is not a todo author: model, operator, queue, `Parent <session-id>` \
                 or `Peer <handle>`"
            ))),
        }
    }
}

/// A path a gated action opens for writing.
///
/// ```text
/// write_targets: [{"path": "src/syntax.rs", "unresolved": false},
///                 {"path": "Path.home() / name", "unresolved": true}]
/// ```
///
/// `unresolved` is a path the parser could not place, so a grant made over it covers a shape and
/// not a file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WriteTarget {
    /// The path, or the text that names a path the classifier could not place.
    pub path: String,
    /// Could the classifier place it? `true` draws in the attention register, because a sentence
    /// that looks like a path is a sentence that gets skimmed past.
    #[serde(default)]
    pub unresolved: bool,
}

/// One line of a session's todo list, on the wire.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TodoEntry {
    pub content: String,
    pub status: TodoStatus,
    /// Who wrote the row - the whole of the difference between the operator's items and the
    /// model's, which share this list, this format and this tool.
    #[serde(default)]
    pub by: TodoBy,
    /// What the row waits on, when it waits rather than simply being undone - see
    /// `TodoItem::when` for the shape and for why a condition nobody can evaluate must never read
    /// as *met*. `serde(default)`, so a row written before the field reads back as unconditional.
    #[serde(default)]
    pub when: Option<TodoCondition>,
    /// The rows and children this one waits for: see `TodoItem::needs` for what an edge means,
    /// and why an unresolvable one must never read as met.
    #[serde(default)]
    pub needs: Vec<TodoNeed>,
    /// How much the row matters: [`TODO_PRIORITY_URGENT`] is the top, [`TODO_PRIORITY_LOW`] the
    /// bottom, and `None` is the ordinary row - what every board held before the word existed, so
    /// a head that reads one and a head that reads the other draw the same row. A head ORDERS by
    /// it; nothing here acts on it, which is why no value in the range is a stop. Unset is left out
    /// of the bytes rather than written `null`, so a plain board is the same JSON every head, every
    /// fixture and every staging mock already reads.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub priority: Option<u8>,
    /// The SEAT that raised this row on a board which is not its own - a handle like `cc@rano`.
    /// `by` says operator or model, and on a shared seat board that does not say which seat; this
    /// is that word. `None` is a row the board's own author wrote, and is left out of the bytes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raised_by: Option<String>,
}

/// The top of the priority scale: a row that is to be worked before the others on its board.
/// The wire's copy of the store's bound, kept here for the same reason [`TODO_ROW_MAX_BYTES`]
/// is: a head and the daemon must read one row the same way.
pub const TODO_PRIORITY_URGENT: u8 = 0;

/// The bottom of the scale. A value above it is not refused here - the tool that accepts the word
/// is what refuses it by name - so a head sorts on whatever a newer writer sent.
pub const TODO_PRIORITY_LOW: u8 = 3;

/// A Claude Code seat's own board (`docs/seat-todo.md`), as a head reads it: the handle it is kept
/// under - `cc@<project>` - and its rows. A seat is not a session, so the head only ever draws one:
/// the seat writes it, and there is no row here the pane can act on. Its jobs ride beside it
/// (`docs/seat-job-output.md`), so a row's `waits on j23` names the job and opens it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SeatBoard {
    pub seat: String,
    #[serde(default)]
    pub todos: Vec<TodoEntry>,
    /// The seat's own background jobs. Left out of the bytes when empty, so a board with no job is
    /// the frame it was before the field.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub jobs: Vec<SeatJobEntry>,
}

/// One job a Claude Code seat recorded, as a head draws it on that seat's board: its handle, the
/// name the seat gave it, its command line with the environment's values masked, and its state.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SeatJobEntry {
    /// `j…`, the handle `seat_job_start` answered. A handle is unique only within its seat: two
    /// seats on this box may each have a `j1`.
    pub handle: String,
    /// The short name the seat gave it, or nothing.
    #[serde(default)]
    pub name: String,
    /// The command line, `NAME=value` tokens masked to `NAME=***` by the daemon.
    #[serde(default)]
    pub command: String,
    /// The stored word - `running`, `exited 0`, `killed by …`, `lost`.
    #[serde(default)]
    pub state: String,
    /// Whether its process is alive now, which a stored `running` word alone does not say.
    #[serde(default)]
    pub running: bool,
    #[serde(default)]
    pub started_ms: i64,
    #[serde(default)]
    pub elapsed_ms: u64,
    #[serde(default)]
    pub produced: u64,
}

/// What one row's words may cost: the wire's copy of the store's bound, because a head's doors
/// and the daemon's tool must refuse at the same place. See [`TODO_ROWS_MAX`] for why this
/// crate has its own copy of the store's constants.
pub const TODO_ROW_MAX_BYTES: usize = 4 * 1024;

/// How many OPEN rows - pending and in_progress - a board may hold: the wire's copy of the
/// store's bound, kept beside [`TODO_ROW_MAX_BYTES`] for the same reason.
pub const TODO_ROWS_MAX: usize = 256;

/// The separator between a row's title and its detail - an em dash between the two, which is what
/// the head's card and template seed already write.
pub const TODO_DETAIL_SEP: &str = " — ";

/// A row's TITLE: the words before [`TODO_DETAIL_SEP`], or the whole row when it has none - the
/// part the pane draws first. The store's `todo_title`, copied so a head and the daemon split a
/// row in the same place.
pub fn todo_title(content: &str) -> &str {
    content
        .split_once(TODO_DETAIL_SEP)
        .map(|(title, _)| title)
        .unwrap_or(content)
        .trim()
}

/// One row's state, named by its words: what an operator's `/todo postpone|resume` carries when
/// the row it names is not on their board.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TodoState {
    /// The row's own words, exactly as the board shows them.
    pub content: String,
    pub status: TodoStatus,
}

/// What a row waits on, as the WIRE spells it: a copy of the store's `TodoNeed`, not a re-export,
/// for `TodoCondition`'s reason.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum TodoNeed {
    /// Another row on this board, by its exact `content`.
    Row { content: String },
    /// A child session, by its session id - the handle `task` handed back.
    Child { id: String },
    /// A background job, by its handle - the one `bash background: true` and `job_list` print.
    /// [`TodoNeed::Child`]'s sibling one layer down: an EDGE, where a `when` of the same handle is
    /// the operator's clock.
    Job { handle: String },
    /// A process on this host, by pid and the start time `/proc/<pid>/stat` gave it - the half that
    /// survives reuse. A head draws it as `waits on pid <n>`.
    Pid {
        #[serde(default)]
        pid: u32,
        #[serde(default)]
        start: u64,
    },
    /// A monitor, by the name it was armed under.
    Monitor { name: String },
    /// A room item the holder has on its board. The number is the room's item id - the one `room`'s
    /// `done`/`beat`/`abandon` take - and `working` is whether the room is carrying what the holder
    /// said it waits for.
    Room { item: u64, working: bool },
    /// The operator, asked a question with these choices: the row waits until a person answers. A
    /// head draws it as `waits on you` and opens the question card from it.
    Operator {
        question: String,
        options: Vec<String>,
    },
    /// Something outside this machine's bookkeeping, in the row's own words: a review on a forge, a
    /// deploy, a person's other tool. A head draws it as `waits on <what>`, and only the row moving
    /// ends it.
    External {
        #[serde(default)]
        what: String,
        /// When the wait was attached, wall-clock ms: the check's quiet window runs from it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        since_ms: Option<u64>,
    },
    /// Another board's row, by that board's name and the row's exact words: an external seat's
    /// (`cc@<folder>`) or another session's of this project. A head draws it as
    /// `waits on cc@<folder>'s "<row>"`, and the daemon's own wait sweep frees it.
    Todo { seat: String, content: String },
    /// A merge-queue row, by the id `queue enqueue` answered: the row waits until that branch has
    /// landed. Where `landed_local` counts as landed too - the queue settles it once the commit is
    /// found on origin. A head draws it as `waits on queue <id>`.
    Queue { id: String },
    /// An operator edge the operator has answered - met, and kept as the reply so the row still
    /// records what it waited for. `ask` is the room's id when the reply came from a peer session.
    Answered {
        question: String,
        reply: String,
        #[serde(default)]
        ask: Option<u64>,
    },
    /// A question this session asked another one, carried by the room as ask `ask`: the row waits
    /// on a peer, and only the room's settle ends it. `of` is the peer's handle, `room` the room.
    Ask {
        ask: u64,
        of: String,
        room: String,
        question: String,
    },
    /// The ask `ask` somebody made of THIS session: met, always, and the pass's key for the row
    /// that nags the person it was asked of.
    Owed { ask: u64 },
    /// A kind this build does not know. Kept rather than refused, because a plan is what would be
    /// lost.
    #[serde(other)]
    Unknown,
}

/// What a condition is, as the WIRE spells it: a copy of the store's `TodoCondition`, not a
/// re-export, for `TodoBy`'s reason.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum TodoCondition {
    /// Due when this job is no longer running - the handle `bash background: true` and `task` hand
    /// back, and the one `job_list` prints.
    Job { handle: String },
}

/// The review queue and the merge queue as a head reads them: one snapshot of both, with who
/// serves each repository and how fresh that owner's beat is.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct QueueSnapshot {
    /// When the daemon read it, Unix ms - the clock every age in the pane is measured against.
    pub at_ms: u64,
    #[serde(default)]
    pub reviews: Vec<QueueReview>,
    #[serde(default)]
    pub merges: Vec<QueueMerge>,
    /// Who holds each repository's lease, and the heartbeat's time.
    #[serde(default)]
    pub leases: Vec<QueueLeaseView>,
    /// The target branches' health - a `red` one is the emergency the pane leads with.
    #[serde(default)]
    pub targets: Vec<TargetHealthView>,
    /// The repositories that are no queue target at all: their target declares no merge gate, so
    /// the queue was never theirs and nothing about them is counted or alarmed on. The pane draws
    /// them in one muted line and nothing more.
    #[serde(default)]
    pub not_queued: Vec<String>,
    /// The last moves across both queues, oldest first.
    #[serde(default)]
    pub recent: Vec<QueueMove>,
    /// How many rows of the queue that predates the review/merge split are archived.
    #[serde(default)]
    pub archived: usize,
    /// Why the snapshot is incomplete, when it is: the store could not be read. `None` is a whole
    /// read.
    #[serde(default)]
    pub unreadable: Option<String>,
    /// Which repository the ASKING session is a session of, filled per connection by the server,
    /// so a head scopes its pane to the repository it is actually in.
    #[serde(default)]
    pub here: Option<QueueHere>,
}

/// The asking session's place in the queues - see [`QueueSnapshot::here`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct QueueHere {
    /// The session's workspace, as the store has it.
    pub workspace: String,
    /// The queues' key for the repository that workspace is a session of - `None` when it is a
    /// session of no repository.
    #[serde(default)]
    pub repository: Option<String>,
    /// Every repository the workspace is a session of - one, or each project of a folder that is
    /// several. Defaulted, so an older daemon's snapshot reads as empty and the head falls back to
    /// `repository`, which is still set when there is exactly one so an older head reads this one.
    #[serde(default)]
    pub repositories: Vec<String>,
}

/// One review row on the wire - see `letibot_tokencore::store::ReviewRow`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct QueueReview {
    pub id: String,
    pub repository: String,
    pub target: String,
    /// `branch`, or `target` - the target's own red tip.
    pub kind: String,
    pub session_id: String,
    pub branch: String,
    /// `waiting`, `reviewing`, `approved`, `rejected`, `cannot_decide`, `blocked`, `withdrawn`,
    /// `archived`.
    pub state: String,
    /// The lease holder working it, `""` when nobody is.
    #[serde(default)]
    pub owner: String,
    #[serde(default)]
    pub reviewer: Option<String>,
    #[serde(default)]
    pub head_sha: String,
    #[serde(default)]
    pub reviewed_sha: Option<String>,
    #[serde(default)]
    pub verdict: Option<String>,
    #[serde(default)]
    pub verdict_by: Option<String>,
    #[serde(default)]
    pub attempts: u32,
    #[serde(default)]
    pub failure: String,
    #[serde(default)]
    pub reasons: Vec<String>,
    pub evidence: String,
    #[serde(default)]
    pub deadline_ms: Option<u64>,
    #[serde(default)]
    pub fixes: Option<String>,
    pub created_ms: u64,
    /// When the row entered its current state.
    pub state_ms: u64,
    #[serde(default)]
    pub brief: String,
}

/// One merge row on the wire - see `letibot_tokencore::store::MergeRow`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct QueueMerge {
    pub id: String,
    pub review_id: String,
    pub repository: String,
    pub target: String,
    pub branch: String,
    /// `queued`, `gating`, `landed`, `failed`, `timed_out`, `conflict`, `moved`, `blocked`,
    /// `withdrawn`.
    pub state: String,
    #[serde(default)]
    pub owner: String,
    pub approved_sha: String,
    #[serde(default)]
    pub approved_by: String,
    #[serde(default)]
    pub rebased_sha: Option<String>,
    #[serde(default)]
    pub landed_sha: Option<String>,
    #[serde(default)]
    pub pushed: String,
    pub evidence: String,
    #[serde(default)]
    pub gate_steps: Vec<MergeGateStep>,
    #[serde(default)]
    pub fixes: Option<String>,
    /// The step its gate is running RIGHT NOW - `Some` only while the row is `gating`, and the one
    /// thing that answers *is it stuck?*: which step of how many, since when, and the end of what it
    /// has written so far.
    #[serde(default)]
    pub running_gate: Option<QueueRunningGate>,
    pub created_ms: u64,
    pub state_ms: u64,
}

/// Who serves a repository's queues - and the heartbeat a person reads liveness from.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct QueueLeaseView {
    pub repository: String,
    pub owner: String,
    pub pid: u32,
    pub host: String,
    pub build: String,
    pub heartbeat_ms: u64,
    pub acquired_ms: u64,
}

/// A target branch's health - `gating`, `green`, `red`, `timed_out` or `blocked`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TargetHealthView {
    pub repository: String,
    pub target: String,
    pub sha: String,
    pub state: String,
    pub checked_ms: u64,
    pub evidence: String,
    #[serde(default)]
    pub gate_steps: Vec<MergeGateStep>,
    /// The step the target's own gate is running, while it is `gating` - see
    /// [`QueueMerge::running_gate`].
    #[serde(default)]
    pub running_gate: Option<QueueRunningGate>,
}

/// The step a gate is running now: what a `gating` row's detail reads to answer *is it stuck?*
/// without opening the gate.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct QueueRunningGate {
    /// The step's command, as the project declared it.
    pub command: String,
    /// Which step, 1-based - the `2` of `2 of 4`.
    #[serde(default)]
    pub step: usize,
    /// How many steps the gate has.
    #[serde(default)]
    pub of: usize,
    /// When the step started, Unix ms - the clock the pane's `running 6m` is measured from.
    #[serde(default)]
    pub started_ms: u64,
    /// The end of the step's output so far: at most 40 lines of the last 4 KiB it has written.
    #[serde(default)]
    pub tail: String,
    /// Every byte the step has written - a number that only grows while it works, so a reader can
    /// tell *the tail has not moved* from *the step is quiet between two lines*.
    #[serde(default)]
    pub log_bytes: u64,
    /// The machine the gate runs on: `local`, or a declared host's name (with ` (firecode)` when
    /// the steps run in a VM there). Empty for a daemon that did not publish where it runs.
    #[serde(default)]
    pub host: String,
    /// When the RUN started, Unix ms - `started_ms` is only the step's own clock. The age of a gate
    /// is what tells a slow suite from a forgotten one.
    #[serde(default)]
    pub run_ms: u64,
    /// The published row's daemon is gone: this is not a gate running, it is where it died.
    #[serde(default)]
    pub died: bool,
}

/// One move of one row - the transition history.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct QueueMove {
    /// `review`, `merge`, `target` or `lease`.
    pub queue: String,
    pub entry_id: String,
    pub repository: String,
    #[serde(default)]
    pub from: Option<String>,
    pub to: String,
    pub at_ms: u64,
    pub by: String,
    pub why: String,
}

/// One step of a gate, on the wire - a copy of `letibot_tokencore::store::MergeGateStep`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MergeGateStep {
    pub command: String,
    pub outcome: MergeGateOutcome,
    #[serde(default)]
    pub output: String,
    #[serde(default)]
    pub started_ms: u64,
    #[serde(default)]
    pub elapsed_ms: u64,
}

/// What became of one gate step - a copy of the store's `MergeGateOutcome`. `timed_out` is a step
/// past the gate's deadline and `killed` is one cut off because the daemon stopped or lost its
/// lease.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MergeGateOutcome {
    Passed,
    Failed,
    NotRun,
    NoGate,
    TimedOut,
    Killed,
}

/// Why generation stopped. Shaped to match `letibot_turn::FinishReason` exactly, `Other` and its
/// string included, so a head never has to guess at a reason this build does not know.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FinishReason {
    Eos,
    Word,
    Length,
    Aborted,
    Other(String),
}

impl FinishReason {
    pub fn as_str(&self) -> &str {
        match self {
            FinishReason::Eos => "eos",
            FinishReason::Word => "word",
            FinishReason::Length => "length",
            FinishReason::Aborted => "aborted",
            FinishReason::Other(s) => s,
        }
    }
}

/// The verdict on one turn: the wire twin of `letibot_turn::PrefixCheck`. `Held` with a
/// shortfall is the server's cache; `Violated` is a prompt of ours that did not extend the last,
/// which is the only verdict here that is a defect in us.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PrefixCheck {
    /// Nothing to compare against yet. Not a pass and not a failure.
    FirstTurn,
    /// The invariant held; `shortfall` is how far the server's reuse fell below what it permits.
    Held {
        expected_cached_min: u64,
        cached: u64,
        shortfall: u64,
    },
    Violated {
        detail: String,
    },
    /// The check did not run, with the backend's own sentence saying so.
    Skipped {
        reason: String,
    },
}

/// What one turn cost in tokens, and which slot served it. `cached_tokens` is prompt tokens
/// reused, not slot occupancy, which is a different number the KV cache would report.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Usage {
    pub prompt_tokens: u64,
    pub cached_tokens: u64,
    pub predicted_tokens: u64,
    /// What this turn cost, in micro-USD. `None` on the local server, which is free, and on a
    /// metered model nothing prices, because unpriced is not free.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost_micros_usd: Option<u64>,
    /// The engine's lifetime total for the session, in micro-USD, when it reports one (Claude
    /// Code's `total_cost_usd`); the header's meter still sums `cost_micros_usd` (this turn).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lifetime_cost_micros_usd: Option<u64>,
    /// The slot the turn ran on and the load it ran under. Defaulted and skipped when absent, so a
    /// frame written before the field still decodes, and absence says nothing was measured rather
    /// than slot 0.
    #[serde(default, skip_serializing_if = "Served::is_absent")]
    pub served: Served,
}

/// Which slot served a turn and how many were busy. A turn on a slot that does not hold its history
/// reports zero reuse, and a head that cannot see the slot reads that as a prompt that diverged:
/// two defects, two fixes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Served {
    /// The slot, from `timings.id_slot`. `None` when the server did not say, which the engine
    /// records as -1 and which is not a slot number a head should draw.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id_slot: Option<i64>,
    /// How many slots were busy when the turn ran. `None` when the harness did not look, which is
    /// not 1: a rate without its concurrency is not a rate.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub n_busy_slots: Option<u32>,
}

impl Served {
    /// Nothing measured. A serde predicate as well as a constructor, so the wire skips the field
    /// in exactly the case the default stands for.
    pub fn is_absent(&self) -> bool {
        self.id_slot.is_none() && self.n_busy_slots.is_none()
    }
}

impl Usage {
    /// The fraction of THIS prompt that did not have to be prefilled. Deliberately not called
    /// `f_keep`: the prefix cache's hit rate and the slot's occupancy are different facts.
    pub fn f_sim(&self) -> Option<f64> {
        if self.prompt_tokens == 0 {
            None
        } else {
            Some(self.cached_tokens as f64 / self.prompt_tokens as f64)
        }
    }
}

/// One turn's timings: prefill, generation, and wall clock.
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
pub struct Timings {
    pub prompt_ms: f64,
    pub predicted_ms: f64,
    pub wall_ms: u64,
}

/// The model's verdict on a permission, carried to the person answering it: the wire twin of
/// the tools crate's adjudication vocabulary.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelAdvice {
    /// Whether an oracle was actually consulted. `false` covers every verdict layer A produced
    /// without asking a model, which must not be counted as a model's answer.
    #[serde(default)]
    pub consulted: bool,
    /// `admit`, `refuse`, `ask` or `unavailable` - what the model's answer would have done on its
    /// own.
    pub would: String,
    /// Which oracle, in its own words.
    pub by: String,
    /// Why, in one or two sentences. Shown to the person; never parsed.
    pub basis: String,
    /// Which of the operator's own utterances it relied on. Empty is loud: an authorisation that
    /// cites nothing is one the oracle could not ground, and a head should render the emptiness
    /// rather than the absence of a list.
    #[serde(default)]
    pub cites: Vec<String>,
    /// Whether the answer was a NON-answer, and which kind.
    ///
    /// ```text
    ///     the model answered UNSURE                     UnsureKind::CouldNotDecide
    ///     two scores landed between the thresholds      UnsureKind::BetweenThresholds
    ///     the bytes are not a verdict at all            UnsureKind::Unreadable
    ///     the generation stopped at its ceiling         UnsureKind::OutOfRoom
    ///     the model found nothing that authorises it    OracleAnswer::NotAuthorised
    /// ```
    ///
    /// Their remedies differ, and a token rather than prose because parsing `basis` back into a
    /// label is how a corpus rots. Defaulted, so no version bump.
    #[serde(default)]
    pub unsure: Option<String>,
    /// How long it took, in milliseconds. A verdict that spent its whole budget is a different fact
    /// from a fast one.
    pub latency_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DecisionOption {
    pub option_id: String,
    pub label: String,
    pub kind: OptionKind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OptionKind {
    AllowOnce,
    /// This class, for the rest of this session: the widest an answer goes, because anything
    /// standing beyond one session is a mode and not a grant.
    AllowSession,
    AllowAlways,
    RejectOnce,
    RejectAlways,
}

/// What happens when nobody answers. Ours, not ACP's - ACP has no timeout at the protocol layer at
/// all.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OnTimeout {
    Deny,
    Allow,
    Ask,
}

/// How a decision settled.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum DecisionOutcome {
    Selected { option_id: String },
    Cancelled,
    TimedOut,
}

/// Who settled it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Decider {
    /// `human`, `policy`, `boundary`, `model`, `timeout` - the three adjudicators plus the two that
    /// are not adjudicators.
    pub kind: String,
    /// The identity, where there is one. A head id, a policy rule name, "".
    pub identity: String,
}

/// How many bytes of a tool call's arguments may travel to a head: a wire-safety limit, not a
/// display decision, so a huge argument cannot stall a head's socket.
pub const TARGET_MAX_BYTES: usize = 2048;

/// The most bytes of a row's body that ride its own `TranscriptAppended`. The bound is the head's
/// queue as much as the wire's - a queue holds 1024 events, so this is the most announcements can
/// grow to - and it is generous enough that prose and reasoning fit while a tool's payload does not.
pub const ANNOUNCE_BYTES: usize = 8 * 1024;

/// Whether a row's body fits its own announcement. One rule, read by the lift that decides what
/// rides and by every door that publishes a row by hand, so a row cannot ride one and not the other.
pub fn rides_announcement(item: &letibot_transcript::TranscriptItem) -> bool {
    item.bytes() <= ANNOUNCE_BYTES
}

/// The keys that name a call's subject, in preference order. Key names and not tools, so the
/// rule stays derived from the arguments rather than a table of tools.
const SUBJECT_KEYS: [&str; 3] = ["path", "file_path", "file"];

/// The keys that carry a file's new body, which never belong in a label beside a named file: a
/// body under the cap is still a body.
const BODY_KEYS: [&str; 3] = ["content", "old_string", "new_string"];

/// Keys a best-effort salvage looks for in arguments cut before they parse as JSON.
const SALVAGE_KEYS: [&str; 9] = [
    "command",
    "cmd",
    "path",
    "file_path",
    "file",
    "pattern",
    "query",
    "url",
    "description",
];

/// The display target for a tool call: the one argument a person reads. Derived and not
/// tool-supplied, because a tool that named its own label could hide what it acted on.
pub fn display_target(arguments: &str) -> String {
    let Ok(v) = serde_json::from_str::<serde_json::Value>(arguments) else {
        let raw = arguments.trim();
        if looks_like_json(raw) {
            // Truncated or malformed JSON still carries escaped text; salvage what reads out
            // of it the way the plugin pane does.
            if let Some(value) = salvaged(raw) {
                return truncate_target(&quote_string(&value));
            }
            return truncate_target(&unescape_json(raw, false));
        }
        // Not JSON at all. The model wrote it, so it is still the most
        // informative thing available; it is trimmed and shown as it is.
        return truncate_target(raw);
    };
    let serde_json::Value::Object(map) = v else {
        return truncate_target(&scalar(&v).unwrap_or_default());
    };
    // The `hosts` call's shape, read from the keys only that tool has: `probe: true` is a bare
    // bool the generic rule would print as `true`, and `names` is an array it would elide as
    // `[…]`. The row should say what the call does and to which host: `probe lubuntu3`.
    if let Some(label) = hosts_label(&map) {
        return truncate_target(&label);
    }
    let mut parts: Vec<String> = Vec::new();
    // The placeholders of the nested values the walk passed, kept apart so they can be dropped if
    // any scalar turns up. In written order, so the fallback reads like the model's arguments.
    let mut elided: Vec<&'static str> = Vec::new();
    let mut subject_seen = false;
    let names_a_file = SUBJECT_KEYS.iter().any(|k| map.contains_key(*k));
    for (_k, val) in &map {
        if names_a_file && BODY_KEYS.contains(&_k.as_str()) {
            continue;
        }
        if SUBJECT_KEYS.contains(&_k.as_str()) {
            subject_seen = true;
        }
        match scalar(val) {
            Some(s) => parts.push(s),
            None if val.is_array() => elided.push("[…]"),
            None => elided.push("{…}"),
        }
        if parts.iter().map(|p| p.len() + 1).sum::<usize>() > TARGET_MAX_BYTES {
            break;
        }
    }
    if parts.is_empty() {
        parts = elided.into_iter().map(str::to_string).collect();
    }
    if !subject_seen && let Some(val) = SUBJECT_KEYS.iter().find_map(|k| map.get(*k)) {
        parts.insert(
            0,
            match scalar(val) {
                Some(s) => s,
                None if val.is_array() => "[…]".into(),
                None => "{…}".into(),
            },
        );
    }
    truncate_target(parts.join(" ").trim())
}

/// The `hosts` tool's row label, from its own keys (`probe`, `names`, `timeout_s`): the action and
/// the host or hosts it names. `None` for every argument object that is not that call's shape.
fn hosts_label(map: &serde_json::Map<String, serde_json::Value>) -> Option<String> {
    if map.is_empty()
        || !map
            .keys()
            .all(|k| matches!(k.as_str(), "probe" | "names" | "timeout_s"))
    {
        return None;
    }
    let probe = map
        .get("probe")
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false);
    let names: Vec<&str> = map
        .get("names")
        .and_then(serde_json::Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(serde_json::Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .collect()
        })
        .unwrap_or_default();
    let action = if probe { "probe" } else { "list" };
    let target = match names.as_slice() {
        [] if probe => "all hosts".to_string(),
        [] => "hosts".to_string(),
        [one] => (*one).to_string(),
        many => format!("{} hosts", many.len()),
    };
    Some(format!("{action} {target}"))
}

/// One scalar argument as a label. A string containing whitespace is quoted, so
/// `grep "two words" src` cannot be misread as three arguments.
fn scalar(v: &serde_json::Value) -> Option<String> {
    match v {
        serde_json::Value::String(s) => Some(quote_string(s)),
        serde_json::Value::Number(n) => Some(n.to_string()),
        serde_json::Value::Bool(b) => Some(b.to_string()),
        serde_json::Value::Null => Some("null".into()),
        _ => None,
    }
}

/// A string argument as a label: quoted when it has whitespace, its own characters kept so a
/// command reads as the shell saw it, never debug- or JSON-escaped.
fn quote_string(s: &str) -> String {
    if s.chars().any(char::is_whitespace) {
        format!("\"{s}\"")
    } else {
        s.to_string()
    }
}

fn looks_like_json(text: &str) -> bool {
    matches!(text.trim_start().chars().next(), Some('{') | Some('['))
}

/// The first known string value in arguments that no longer parse as JSON, unescaped to its
/// closing quote.
fn salvaged(raw: &str) -> Option<String> {
    for key in SALVAGE_KEYS {
        let needle = format!("\"{key}\"");
        let Some(at) = raw.find(&needle) else {
            continue;
        };
        let rest = raw[at + needle.len()..].trim_start();
        let Some(rest) = rest.strip_prefix(':') else {
            continue;
        };
        let Some(rest) = rest.trim_start().strip_prefix('"') else {
            continue;
        };
        return Some(unescape_json(rest, true));
    }
    None
}

/// Best-effort JSON string unescape: stops at an unescaped quote for a salvaged value, and
/// reads the whole text when nothing was salvaged.
fn unescape_json(text: &str, stop_at_quote: bool) -> String {
    let mut out = String::new();
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        if c == '"' && stop_at_quote {
            break;
        }
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('n') | Some('t') | Some('r') | Some('b') | Some('f') => out.push(' '),
            Some('"') => out.push('"'),
            Some('\\') => out.push('\\'),
            Some('/') => out.push('/'),
            Some('u') => {
                let hex: String = chars.by_ref().take(4).collect();
                if let Ok(code) = u32::from_str_radix(&hex, 16)
                    && let Some(ch) = char::from_u32(code)
                {
                    out.push(ch);
                }
            }
            Some(other) => out.push(other),
            None => break,
        }
    }
    out
}

/// Cut to the cap on a character boundary, and say that it was cut: a head shows the marker, so
/// a person knows the label is short of the argument.
fn truncate_target(s: &str) -> String {
    let s = letibot_transcript::sanitize::without_control(s);
    if s.len() <= TARGET_MAX_BYTES {
        return s;
    }
    // The ellipsis counts. `...` is three bytes here, and a cap that forgets that is a cap the
    // output is allowed to exceed - the class of off-by-a-few that puts a status line one column
    // past the terminal and scrolls the frame.
    const ELLIPSIS: &str = "…";
    format!(
        "{}{ELLIPSIS}",
        letibot_transcript::text::bytes_head(&s, TARGET_MAX_BYTES - ELLIPSIS.len())
    )
}

/// One section of a compaction's record, as the daemon read it back. `name` is one of the
/// template's headings, spelled as the model wrote it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompactionSection {
    pub name: String,
    /// The text between this heading and the next, trimmed. Empty when the model wrote the heading
    /// and nothing under it.
    pub body: String,
}

/// One exchange carried through a compaction verbatim rather than summarised. `role` is the
/// vocabulary of the template, not of a provider.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompactionTurn {
    pub role: String,
    pub text: String,
}

/// What was kept verbatim, and why not more: present on every compaction, including a local one,
/// where it holds zero.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompactionTail {
    pub turns: Vec<CompactionTurn>,
    /// How many items were carried. Items, not turns: the tail is made of transcript items, and a
    /// turn is however many of them happened between two operator messages. `turns.len()` is the
    /// count of turns and is a different number on purpose.
    pub carried: u64,
    /// Why this much and no more. One of the daemon's `TAIL_BECAUSE`: a tail that carries
    /// something is `budget`; one that carries nothing names the cause, and a local model's
    /// window - too small for a tail, or none reported - is two of them.
    pub because: String,
    /// Items of the newest exchange left out of the front of the tail, when the tail could not
    /// start at an exchange boundary.
    #[serde(default)]
    pub dropped: u64,
}

impl CompactionTail {
    /// Why this compaction's tail is what it is, in one sentence, or `None` when there is nothing
    /// to explain: a tail that lost nothing needs no account.
    pub fn why_line(&self) -> Option<String> {
        match self.because.as_str() {
            // Daemons before a local model carried a tail said this; a head may still meet one.
            "local_model" => Some(
                "No verbatim tail: a verbatim tail is given to a remote model only, so this \
                 conversation, whose turns go to the LOCAL model, gets none."
                    .into(),
            ),
            "window_too_small" => Some(
                "No verbatim tail: the window cannot hold the prompt, a record, a tail and the room \
                 a turn needs, so this compaction carries the record alone."
                    .into(),
            ),
            "no_window" => Some(
                "No verbatim tail: this session reports no window to size a tail to, so this \
                 compaction carries the record alone."
                    .into(),
            ),
            "nothing_fits" => Some(format!(
                "No verbatim tail: the newest exchange by itself is larger than the whole tail \
                 budget, and this engine never cuts an item in half. {carried} {were} in the \
                 history it was chosen from.",
                carried = self.carried,
                were = if self.carried == 1 {
                    "item was"
                } else {
                    "items were"
                }
            )),
            "no_turns" => {
                Some("No verbatim tail: there was nothing to carry — the history was empty.".into())
            }
            // A reason this build does not know, shown rather than swallowed.
            other if !other.is_empty() => Some(format!(
                "No verbatim tail, and the daemon gave a reason this build does not know: \
                 `{other}`."
            )),
            _ => None,
        }
    }
}

/// A conversation's size right after a fork, in the provider's unit where one was measured.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ContextAfter {
    pub tokens: u64,
    /// Scaled from an older measurement, not counted by the provider on this base.
    #[serde(default)]
    pub estimated: bool,
}

/// A compaction's account of itself, beside its sentence rather than inside it: the `Warning`
/// that announces a compaction stays one line, and this carries the numbers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompactionReport {
    /// Which kind of compaction this was, in the vocabulary the warning code already uses:
    /// `compacted`, `reseated`, `overrun`. Carried here as well as in `Warning::code` so a head
    /// holding only the report can still name it.
    pub kind: String,
    /// The conversation's size before, in LEDGER tokens - the daemon's own count, the same number
    /// the detail sentence was rendered from.
    pub tokens_before: u64,
    /// And after: the new base, which is the prefix plus the record plus any tail.
    pub tokens_after: u64,
    /// The transcript the fork opened, e.g. `s-123#t2`.
    pub transcript: String,
    /// `tokens_before` plus the prompt, as the daemon measured it when it decided - the number that
    /// was compared against `window`.
    pub resident: u64,
    /// The window it was compared against.
    pub window: u64,
    /// The reserve that comparison subtracted, so a head can reproduce the decision rather than only
    /// read its outcome.
    pub headroom: u64,
    /// The record ran out of room before it finished. A bool on the structure and not a phrase parsed
    /// out of a body, because a templated record is exactly where *truncated* stops being readable
    /// out of any one section: the cut falls wherever the model ran out.
    pub cut_off: bool,
    /// What the summary turn cost, in micro-USD. Its endings never reach a head, so this is the
    /// spend the meter adds. `None` where nothing priced it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost_micros_usd: Option<u64>,
    /// Which wording of the instruction produced this record, the way a corpus row carries a brief
    /// hash. Bump it when `letibot_turn::SUMMARY_INSTRUCTION` changes what it asks for: records under
    /// different templates are two datasets.
    pub template: String,
    /// The headings the daemon found, in `letibot_turn::SUMMARY_SECTIONS`'s order and spelling. A
    /// heading it did not find is absent - see [`CompactionSection`].
    pub sections: Vec<CompactionSection>,
    pub tail: CompactionTail,
    /// What the record kept, level by level, when the daemon measured it: absent on an
    /// overrun compaction and on any record written before the gate existed. `#[serde(default)]`
    /// so a row stored by an older daemon still reads.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fidelity: Option<CompactionFidelity>,
    /// The room the record was given, and which bound chose it. Absent for the same reason.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub budget: Option<CompactionBudget>,
}

/// One class of fact a record was measured against, and how much of it the record names: the level
/// a head draws beside the record, so "what did it keep" is a number rather than a claim.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompactionLevel {
    /// `files`, `commands` or `decisions`: the three classes a conversation's structure yields.
    pub name: String,
    /// How many the conversation held.
    pub total: u64,
    /// How many the record names.
    pub kept: u64,
    /// The ones it does not, bounded by the daemon's `SHOWN` before they reach the wire.
    #[serde(default)]
    pub dropped: Vec<String>,
}

/// A record's levels, in the order the daemon reports them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompactionFidelity {
    pub levels: Vec<CompactionLevel>,
}

impl CompactionFidelity {
    /// `files 44 of 47, commands 19 of 21, decisions 5 of 6` - the same line the daemon's sentence
    /// carries, built from the same numbers.
    pub fn line(&self) -> String {
        self.levels
            .iter()
            .map(|l| format!("{} {} of {}", l.name, l.kept, l.total))
            .collect::<Vec<_>>()
            .join(", ")
    }
}

/// The room a record was given, in the ledger's own tokens, and which bound chose it: `room` when
/// the stated fraction bound it, `turn` when the summary turn's own free room did.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompactionBudget {
    /// `window - prefix - headroom`: what the conversation leaves to share.
    pub room: u64,
    /// The stated fraction of it, before any other bound.
    pub share: u64,
    /// `window - resident`: what the summary turn could actually write.
    pub writable: u64,
    /// What the record was allowed: the smaller of the two, floored.
    pub tokens: u64,
    /// `room` or `turn`.
    pub by: String,
}

/// The template tag a compaction report carries: a date, bumped by hand when the summary
/// instruction changes, so a report can be read against the template that produced it.
pub const COMPACTION_TEMPLATE: &str = "compaction/2026-11-15";

/// The sections a compaction's record has, from the daemon that asks for them: a settings row
/// on the existing key, so a head can draw what it did not witness.
pub const COMPACTION_SECTIONS_KEY: &str = "compaction.sections";

/// The fill a session created from the store announces, and the one its restore completes:
/// `Filling` is ephemeral, so a head that arrives late is told the state separately.
pub const RESTORING_ROWS: &str = "restoring the stored conversation";

/// A subagent's call, named, on a card its own session cannot draw: a child has no head
/// attached, so the card is raised where a person can see it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubagentAsk {
    /// The child's handle, which is its session id.
    pub handle: String,
    /// The first line of the child's task, so two children are told apart.
    pub task: String,
    /// The session this card is posted to: the tree's root, the only session in a
    /// subagent tree that has a head.
    pub root: String,
    /// Who asks, by role and work, on a card relayed from a review queue:
    /// `reviewer of agent-p2-followups (rano review queue)`. Empty on every other card.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub role: String,
}

/// Which of the two facts a prompt card is raised on: the reading, or the absence of one.
/// `Blocked` is a program waiting; the absence is a program that may be waiting.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PromptReading {
    /// The signal was read: a process of the run is blocked reading the input this daemon holds. The
    /// card may say the command is asking, and the request's `question` is the program's own last
    /// line, to show.
    #[default]
    Blocked,
    /// The signal could not be read - a process of the run belongs to another uid, or a `/proc` this
    /// daemon may not open. The card may NOT say the command is asking: its text is the honest
    /// sentence, and `question` is `None` because there is no reading to quote from.
    Unreadable,
}

/// What a line-addressed fence is FOR, which is its label's first word: a bare range shows the
/// lines, `note` says something about them and `suggest` hands the editor a replacement.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CitationKind {
    /// ` ```path:10-14``` ` - the model pointed at the lines and wants them shown.
    #[default]
    Cite,
    /// `note path:10-14` - the body is a note about those lines, its severity first.
    Note,
    /// `suggest path:10-14` - the body replaces those lines, if the operator says so.
    Suggest,
}

/// One cited range - what [`SessionEvent::Citations`] carries for each line-addressed fence in a
/// reply, in the order they appear.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Citation {
    /// The fence's label as the model wrote it, without a `note`/`suggest` prefix: the range
    /// alone, so a head finds the fence by one spelling whatever the kind.
    pub label: String,
    /// The path as cited, relative to the session's workspace or absolute.
    pub path: String,
    /// The first and last line, 1-based and inclusive, as cited.
    pub start: u32,
    pub end: u32,
    /// The lines themselves, `start..=end` (fewer when the file is shorter; see `error`).
    pub lines: Vec<String>,
    /// Why the lines are not there, or not all there: the file could not be read, the range starts
    /// past its end. `None` when every cited line was read.
    #[serde(default)]
    pub error: Option<String>,
    /// A bare range is `Cite`; a head built before this field existed draws the lines, which is
    /// what a note and a suggestion need too, so the default is the kind that was there.
    #[serde(default)]
    pub kind: CitationKind,
    /// A `note`'s sentence or a `suggest`'s replacement text: what the fence held. Empty for a
    /// citation, which is an empty fence.
    #[serde(default)]
    pub body: String,
}

/// A turn parked on a usage limit: owed again at `until_ms`, or asked again earlier at
/// `retry_at_ms` when the reset is past the park's bound.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TurnPark {
    /// The refusing model, in `/models` spelling.
    pub model: String,
    /// The provider's reset, Unix millis.
    pub until_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retry_at_ms: Option<u64>,
}

/// What a foreground call does if it runs long, and when: `then` is `background` (the call moves
/// to the background and the turn goes on) or `stop` (it is killed).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CallHolds {
    pub after_ms: u64,
    pub then: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
#[allow(clippy::large_enum_variant)] // events are built once and matched by every head and sink; boxing payloads would touch them all
pub enum SessionEvent {
    TurnStarted {
        turn_id: String,
        model: String,
        ledger_head: String,
        /// The WHOLE turn's start, Unix ms, or `None` when nobody measured it. A `TurnStarted`
        /// is emitted once per round, so the first of a turn is the turn's own start.
        began_ms: Option<u64>,
    },
    /// Prefill progress. Nothing downstream reads the numbers, but it counts as liveness - and it is
    /// the archetype of an *interactive* frame, which a late head is never replayed: see
    /// [`crate::scrub`].
    PromptProgress {
        turn_id: String,
        #[serde(flatten)]
        progress: PromptProgress,
    },
    /// The server's own generation counter, one per frame that advanced it: the generation half
    /// of liveness, paired with the sequence a head has already read.
    TokensGenerated { turn_id: String, tokens: u64 },
    Delta {
        turn_id: String,
        target: DeltaTarget,
        text: String,
    },
    ToolCallProposed {
        turn_id: String,
        call_id: String,
        name: String,
        args_digest: String,
        /// The one argument a person reads: a path, a pattern, a command line. Without it a head
        /// watching a call could only show the tool's name.
        #[serde(default)]
        target: String,
    },
    DecisionRequested {
        req_id: String,
        /// Another session's call, when this card is not this session's own. `Some` for exactly
        /// one case: a subagent's call, shown on its parent's card.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        subagent: Option<SubagentAsk>,
        /// `permission` or `question`: a permission and a question are one mechanism, differing in
        /// `kind`, and the two payload fields below are that difference made concrete rather than
        /// left to a head to infer.
        kind: String,
        call_id: Option<String>,
        /// The tool's declared access, from its schema: read, write, exec or network. Empty from a
        /// daemon older than the field.
        #[serde(default)]
        access: String,
        summary: String,
        /// The one thing being decided about, on its own: the command a `bash` call would run, the
        /// path a write would take.
        #[serde(default)]
        target: String,
        /// What this action would WRITE, by path. The classifier finds these from the call itself,
        /// so a grant can name a file rather than a shape.
        #[serde(default)]
        write_targets: Vec<WriteTarget>,
        /// The diff an `edit` or `write` would apply, bounded as a tool row's excerpt is, so the
        /// card shows what it asks about. Empty for every other call.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        edits: Vec<letibot_transcript::ToolEditExcerpt>,
        /// Layer A's deterministic reading: verdict, intents, regions, tier. Evidence, not the
        /// question: it belongs under the card rather than on it.
        #[serde(default)]
        detail: String,
        /// The adjudication ladder, for a permission: allow once, allow for the session, allow for
        /// the project, deny. Empty for a question, which has no ladder - it has choices.
        options: Vec<DecisionOption>,
        /// Why a rung a person would look for is not on the ladder, in one line, or empty when the
        /// ladder is complete: an option that is missing without a reason reads as a bug.
        #[serde(default)]
        options_note: String,
        /// The model's own options, for a question: plain text in the person's vocabulary, not a
        /// policy vocabulary.
        #[serde(default)]
        choices: Vec<String>,
        /// Why the model is stuck, in one line, for a question: shown to the person and never used
        /// to derive an answer.
        #[serde(default)]
        because: String,
        /// What the model already said about this, under supervision (`/supervise`): a head renders
        /// it above the options so the person sees it before choosing.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        advice: Option<ModelAdvice>,
        /// The shadow's verdict on a relayed card, one line. Observe-only: it settles nothing.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        shadow: Option<String>,
        /// Unix millis. `None` means *wait forever*, which is a policy a human head may choose and an
        /// automated one may not.
        deadline: Option<u64>,
        on_timeout: OnTimeout,
    },
    DecisionAnswered {
        req_id: String,
        outcome: DecisionOutcome,
        by: Decider,
        basis: String,
        /// The answer arrived after the deadline had already settled it. Recorded rather than
        /// dropped: "an answer that arrived too late" and "no answer" are different facts.
        late: bool,
    },
    /// A tool call starting. `turn_id` because every other turn-scoped event carries one and a head
    /// cannot attribute a call without it once subagents run concurrently; `access` because the
    /// schema declares it and it explains why a call did or did not stop for a decision.
    ToolStarted {
        turn_id: String,
        call_id: String,
        name: String,
        /// `read | write | exec | network`, from the tool's schema.
        access: String,
        /// How long the call may hold the turn, and what happens then. Absent for a tool with no
        /// such rule, and on the wire, so an older head reads the event as before.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        holds: Option<CallHolds>,
    },
    /// Partial tool output, which a late head must never be replayed: see [`crate::scrub`].
    /// `note` is free text the tool wrote.
    ToolProgress {
        turn_id: String,
        call_id: String,
        note: String,
    },
    /// A tool call ending. `bytes` alone cannot answer the question a spilling runtime raises - how
    /// much the model got versus how much there was - and the locator has to reach a head or "there
    /// is more" is a dead end.
    ToolFinished {
        turn_id: String,
        call_id: String,
        outcome: letibot_transcript::ToolOutcome,
        /// A digest, for the same reason `ToolCallProposed` carries one: the payload is in the
        /// transcript, and an event fans out to every head.
        payload_digest: String,
        /// What the model received.
        inline_bytes: u64,
        /// What the tool produced. Larger than `inline_bytes` exactly when the output spilled.
        full_bytes: u64,
        /// The spill locator, when there is one: a head can offer the rest.
        spill: Option<String>,
        /// How many repairs the call needed. A head that cannot see this cannot see a model steadily
        /// emitting malformed calls.
        repairs: u32,
        /// Both sides of every file a file-editing call changed, bounded to the region that
        /// differs: the one payload an event can carry a diff in. A list because one `bash` call
        /// can change several files, and each is drawn.
        #[serde(
            default,
            alias = "edit",
            deserialize_with = "letibot_transcript::one_or_many_edits"
        )]
        edits: Vec<ToolEdit>,
    },
    /// One ROUND's ending: the generation stopped, and the calls it proposed are the caller's to
    /// run. The prompt's end is [`SessionEvent::TurnEnded`], published once after the last round.
    TurnFinished {
        turn_id: String,
        finish_reason: FinishReason,
        usage: Usage,
        timings: Timings,
        /// Whether this round was the prompt's last. Kept for heads before `TurnEnded` (75 and
        /// older); a newer head ends the turn on `TurnEnded`, which an older daemon never sends.
        #[serde(default = "an_ending")]
        ends_turn: bool,
        /// The verdict, without which a head cannot tell a slot that did not hold the
        /// history from a prompt of ours that diverged: zero reuse is one number for both. `None`
        /// from a daemon older than the field, which measured nothing a head can read.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        prefix_check: Option<PrefixCheck>,
        /// The dialect's `template_sha` as it was for this turn, so a model update reads as a
        /// different dialect rather than as an unexplained cache miss. Empty from a daemon older
        /// than the field.
        #[serde(default, skip_serializing_if = "String::is_empty")]
        dialect_template_sha: String,
    },
    /// The prompt's end, once, after its last round's `TurnFinished`. Interrupts and failures
    /// keep their own terminal events and are not followed by this one.
    TurnEnded { turn_id: String },
    TurnInterrupted {
        turn_id: String,
        reason: String,
        partial_kept: bool,
        /// Set when the turn did not stop but parked on a usage limit. A head without the field
        /// still ends the turn on `reason`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        park: Option<TurnPark>,
    },
    /// The turn ended in a failure. Without it a failed turn published a warning and no terminal
    /// event, so a head drew a turn that never ended.
    TurnFailed {
        turn_id: String,
        /// What went wrong, in the words the daemon has. Never abbreviated: this is the only place
        /// the reason exists once the process moves on.
        error: String,
        /// Whether anything the model wrote before the failure was committed. False for every engine
        /// failure - it commits nothing - and the field is present so a future failure that does keep
        /// a partial cannot arrive looking like one that does not.
        partial_kept: bool,
    },
    /// The model's provider is in trouble, in the one word an automation branches on. A warning
    /// is prose; this is the same fact as a type, for callers that must sleep until a limit lifts
    /// or move a session. Published where the daemon learns it, before the turn ends.
    ProviderTrouble {
        /// `rate_limit`, `quota`, `timeout` or `stall`: *wait*, *the account cannot pay*, *the
        /// request never answered*, *nothing came back for a while*.
        kind: String,
        /// What answers the session's turns, spelled as `/models` takes it (`deepseek/deepseek-chat`).
        model: String,
        /// The provider's own words, one line, for a person.
        detail: String,
        /// Unix millis at which the provider said its limit lifts. `None` when it did not say, which
        /// is not the same as *now*: a caller told nothing must keep its own clock.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reset_ms: Option<u64>,
        /// How many of this kind in a row, this one counted. 1 is the first.
        #[serde(default)]
        count: u32,
        /// Where the daemon's own fallback policy moved the session, when it did. `None` when the
        /// session stays where it is, so *still stuck* and *moved* are different answers.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        switched_to: Option<String>,
    },
    TranscriptAppended {
        item_id: String,
        kind: String,
        ledger_head: String,
        /// The row itself, when it fits [`ANNOUNCE_BYTES`], so a log reads back as a conversation.
        /// `None` is a row too large to ride one, and every row of an event written before the field.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        item: Option<Box<letibot_transcript::TranscriptItem>>,
        /// How many bytes the body is, whether or not it is here: a head told nothing can then
        /// say the row was too large rather than lost, and the log says why the row is empty.
        #[serde(default)]
        body_bytes: u64,
    },
    /// A row's body, for a row too large to ride its own announcement. A head reads the body from
    /// whichever event carries it, and this is that event when the row does not fit.
    TranscriptContent {
        item_id: String,
        item: Box<letibot_transcript::TranscriptItem>,
    },
    /// The lines a reply cited, as the file had them when the reply landed. A model citing code
    /// writes an empty fence labelled `path:start-end`, and this is the text that goes in it.
    Citations {
        item_id: String,
        citations: Vec<Citation>,
    },
    /// The transcript this session speaks is not the one the rows a reader holds belong to. A fork
    /// replaces the conversation, so a head must drop what it drew and start from the new base.
    TranscriptForked {
        /// The transcript that replaced it - the one every row that follows is numbered in.
        transcript_id: String,
        /// The transcript it replaced: the one the rows a reader is holding belong to. Carried for
        /// the log, which is the durable record of where a session's conversation went, rather than
        /// for a reader that acts on it.
        parent_id: String,
        /// The new base's size in the unit the header shows. A head takes it as its context, since
        /// the last round's prompt measured the conversation this fork replaced.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        context_after: Option<ContextAfter>,
    },
    HeadAttached {
        head_id: String,
        kind: String,
        identity: String,
    },
    HeadDetached {
        head_id: String,
        kind: String,
        identity: String,
    },
    /// A post-flight assertion or guard that failed, in words a person reads. `compaction` is the
    /// structure behind it when the warning was a compaction's.
    Warning {
        code: String,
        detail: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        compaction: Option<Box<CompactionReport>>,
    },
    /// A tool asked what the operator is looking at. Every attached head that can render answers
    /// with the pane it is showing.
    ScreenRequested { req_id: String },
    /// A program inside a session's command wants a secret: `sudo`'s password, an `ssh`
    /// passphrase, a `git` password, or anything a command asked for by name
    /// (`letibot-secret`). The head shows what will use it and what it came from, takes the value
    /// masked, and answers down the same connection.
    SecretRequested {
        req_id: String,
        prompt: String,
        command: String,
        /// Unix millis; after it the helper gives up and the program fails.
        deadline: u64,
        /// What will use it: `letibot-secret --for`, in the asker's words. Empty for a plain
        /// `sudo`, whose `prompt` already says what it is for.
        #[serde(default)]
        for_what: String,
        /// The name this value would be filed under. `None` is a one-off and cannot be kept.
        #[serde(default)]
        key: Option<String>,
        /// How long the person may choose to keep it, in ms. `None` when the ask has no key, so
        /// "this command only" is the only answer.
        #[serde(default)]
        keep_ms: Option<u64>,
        /// The machine(s) the value is going to, as the asker spelled them.
        #[serde(default)]
        host: String,
        /// How many asks this ONE card settles: `1`, and more when a second helper asked for the
        /// same key while the card was up.
        #[serde(default)]
        waiting: u32,
    },
    /// A run of the operator's own is waiting for an answer. The `!` line is the one run whose
    /// input the daemon cannot supply, so a person is asked and the answer goes to the program.
    PromptRequested {
        /// The handle [`crate::protocol::ClientFrame::PromptAnswer`] comes back under.
        req_id: String,
        /// The job's handle, as `job_list` spells it. For the record and for a head that wants to name
        /// it; the answer does not travel by it, so a stale card cannot address a later command.
        job: String,
        /// The operator's own command, verbatim, as they typed it after the `!`. The command and
        /// not a program name, because that is what the card must show.
        command: String,
        /// The last line the program wrote, for the card to SHOW. `None` when it has written
        /// nothing at all, which is a reason to ask rather than a reason to wait.
        question: Option<String>,
        /// Which of the two facts the card is raised on: the reading, or the absence of one. See
        /// [`PromptReading`].
        #[serde(default)]
        reading: PromptReading,
    },
    /// Whether a line was sent to the waiting run, and by whom: the record, without the line.
    /// The line itself is never recorded, because a password is a line.
    PromptSettled {
        req_id: String,
        sent: bool,
        by: String,
    },
    /// Whether a password was given for `req_id`, and by which head - the record, without the secret.
    SecretSettled {
        req_id: String,
        given: bool,
        by: String,
    },
    /// The turn's plan. `plan` is untyped until `ExplainPlan` has a field list; typing it here would
    /// invent that contract.
    Explain {
        turn_id: String,
        plan: serde_json::Value,
    },

    /// A head's command on the session, announced so both heads see it and who issued it.
    /// Nothing else in this enum is a person's act on the session itself.
    CommandIssued {
        head_id: String,
        identity: String,
        /// `prompt`, `interrupt`, `answer`.
        command: String,
        client_request_id: String,
        /// What the daemon did with it, in the words the issuing head was given.
        note: String,
    },

    /// The session's title changed. A title reaches a head in `SessionBrief`, which travels only
    /// in the snapshot, so this is how a live head learns of a rename.
    SessionRenamed {
        /// Empty means the name was cleared, and a head goes back to showing the id.
        /// Not `Option`: "renamed to nothing" and "no rename" must not be one shape.
        title: String,
    },

    /// The session's todo list, as the model last wrote it: the whole list every time and not a
    /// delta, because a delta the model got wrong would leave a board nobody can repair.
    TodosUpdated {
        /// The list, in the order the model wrote it. Empty clears the pane's first section; that is a
        /// real state, not a missing one.
        todos: Vec<TodoEntry>,
    },

    /// A refusal, delivered the moment it is decided. The classifier denies, the operator is
    /// never asked, and the model is told before it tries a variant.
    DenialRaised {
        /// The adjudication request id. What an operator grants by name.
        request_id: String,
        turn_id: String,
        call_id: String,
        tool: String,
        /// The one argument a person reads: a path, a pattern, a command line.
        summary: String,
        /// Layer A's deterministic one-line reading of the call.
        baseline: String,
        /// Who decided: `boundary:host`, `model:...`, `breaker`, or `none`.
        by: String,
        basis: String,
        /// `blocked`, `always_ask`, `adjudicable`, `auto`.
        tier: String,
        /// `denied` (somebody decided) or `not_run` (nobody did). Never collapsed: `not_run` is not a
        /// denial, and it is not permission either.
        outcome: String,
        /// How many consecutive refusals this task direction has had, this one counted. A head seeing
        /// more than one has what it needs to collapse them into one row.
        repeat_count: u32,
        /// The consecutive-denial circuit breaker is open for this direction: no adjudicator will be
        /// consulted again in this session, and only the operator can lift it.
        breaker_open: bool,
        /// What the operator can do about it right now. A refusal whose grant path arrives after the
        /// task has died is a refusal that can only be routed around, with an extra step.
        grant: String,
    },
    /// A subagent this session spawned changed state. Carried on the PARENT's hub, so a head
    /// attached to the parent sees its children without attaching to them.
    Subagent {
        /// The subagent's own session id. Named `subagent_id` rather than `session_id` because
        /// [`Envelope`] already carries the parent's `session_id`, and a flattened duplicate field
        /// would fail to parse.
        subagent_id: String,
        /// `opening`, `running`, `held`, `done` or `failed`. `held` is a child that has answered and
        /// is kept up for the jobs it started - still this session's work, and not one of the finished.
        state: String,
        /// The subtask's first line on the opening states, and the child's answer's first line on
        /// the finish: one field, because a card draws one line. On `held` it is what the child is
        /// held for, naming each job - the state word is one word and cannot carry them.
        prompt: String,
        role: String,
        /// The subtask this child was asked to do, in full, and the same string on every state.
        /// Carried whole and never truncated, because it is what the child was told.
        #[serde(default)]
        task: String,
        /// The model this child runs on, as `PROVIDER/MODEL` or `local`. Empty when the child
        /// inherited its parent's.
        #[serde(default)]
        model: String,
        /// The child's answer's first line, on the finishing state and nowhere else: `None` while
        /// the child is still opening or working.
        #[serde(default)]
        answer: Option<String>,
        /// The child's name - its slug - the same on every state: the one `task_start` cut its
        /// worktree's branch `agent/<slug>` from, or the one `task` derived from its prompt. A head
        /// draws the child by it where it drew the session id. Empty from an older daemon.
        #[serde(default)]
        slug: String,
    },

    /// The daemon has admitted an operator's own call, and the head may run it now: the answer to
    /// the door's admission, carrying the call id the result must quote.
    OperatorCallAllowed {
        /// The head's own handle for the call - the key its
        /// [`crate::protocol::ClientFrame::OperatorResult`] comes back under.
        call_id: String,
        /// One of [`crate::protocol::HEAD_RUN_TOOLS`]. Carried so every head can draw the call without
        /// asking the one that made it.
        name: String,
        /// Who is running it.
        who: String,
        /// The arguments, verbatim, so a second head draws the same call.
        arguments: String,
    },
    /// The daemon has started the operator's own `!` command: it runs on a thread of its own, and
    /// its rows land only when it ends. Until then this is what a head has - the line it echoed as
    /// queued is a command in flight, with a handle a promote moves.
    OperatorShellStarted {
        /// The job's handle, as `job_list` spells it: what `ctrl-o` moves and `job_output` reads.
        job: String,
        /// The command as the operator typed it after the `!`, which is what matches it to the
        /// echo a head is holding.
        command: String,
    },
    /// A background job this session started has stopped running. The start needs no event: a
    /// backgrounded `bash` call is the job starting, and its finishing is the news.
    JobSettled {
        /// The job's handle, as the backgrounded result already printed it.
        job: String,
        /// What happened to the process, as a listing words it.
        state: String,
        /// Bytes the job produced, all streams together.
        produced: u64,
        /// Wall time from spawn to settlement.
        elapsed_ms: u64,
        /// Both sides of every file that changed in the job's tree while it ran, bounded to what
        /// differs - the snapshot is taken at the spawn and read here, so a job's writes are drawn
        /// on its card. Empty for a job outside a git tree, and from an older daemon.
        #[serde(default)]
        edits: Vec<ToolEdit>,
    },
    /// A row of the review queue or the merge queue moved: the queue, the row, the state it moved to
    /// and why. The pane re-reads the snapshot on it; the log keeps the sentence. Broadcast to every
    /// session's log, because the queues are daemon-level and a pane may be open on any session.
    QueueMoved {
        /// `review`, `merge` or `target`.
        queue: String,
        id: String,
        to: String,
        why: String,
    },
    /// A window of one background job's output, for a pane that draws it. An event rather than a
    /// reply, because the pane asks again and again as the job runs.
    JobOutput {
        /// The job's handle, as the pane lists it.
        job: String,
        /// The offset this window actually starts at - the request is clamped, not refused.
        from: u64,
        /// One past the window's last byte.
        to: u64,
        /// Everything the job has written, all streams together.
        produced: u64,
        /// Bytes that fell off the ring before this window: a head must be able to say "there was more
        /// and it is gone" rather than showing a window whose start looks like the job's start.
        dropped: u64,
        /// The job's own word - `exited 0`, `running`, `killed by ...`.
        state: String,
        /// Whether anything was ever executed for this job. `false` on every ending of a process
        /// that ran, including one killed before it wrote anything.
        #[serde(default)]
        never_ran: bool,
        /// The window, split into lines by the daemon so two heads cannot disagree about where a line
        /// ends.
        lines: Vec<String>,
        /// Where to ask next when there is more that is still readable, and `None` when the end is
        /// here. The daemon decides rather than the head computing `to`, because only the daemon knows
        /// how much of the ring survives.
        next: Option<u64>,
    },
    /// A window of one Claude Code seat's job output, for a pane that draws it
    /// (`docs/seat-job-output.md`). Not a [`SessionEvent::JobOutput`], because a seat's job is not
    /// this session's and its handle (`j1`) names a different job in every seat.
    SeatJobOutput {
        /// The seat key the job is filed under, as the board named it.
        seat: String,
        /// The job's handle within that seat.
        job: String,
        /// The short name the seat gave the job, or nothing.
        name: String,
        /// The command line, `NAME=value` tokens masked to `NAME=***` by the daemon.
        command: String,
        /// The offset this window actually starts at - the request is clamped, not refused.
        from: u64,
        /// One past the window's last byte.
        to: u64,
        /// Everything the job's log file holds.
        produced: u64,
        /// Bytes cut off the head of the window by the daemon's own line budget.
        dropped: u64,
        /// The job's own word - `running`, `exited 0`, `lost`.
        state: String,
        /// Whether the job is alive now: a pane follows this and stops on `false`.
        running: bool,
        /// The window, split into lines by the daemon so two heads cannot disagree about where a
        /// line ends.
        lines: Vec<String>,
        /// Where to ask next when there is more that is still readable, and `None` at the end.
        next: Option<u64>,
    },
    /// A named operation the daemon is filling rows for, with its own counter. Four things look
    /// identical from a head, and this is what tells them apart.
    Filling {
        /// The operation, in the daemon's own words - `importing an opencode conversation`,
        /// `carrying the conversation onto the new prompt`.
        what: String,
        /// What `done` and `total` count: `parts`, `rows`.
        unit: String,
        /// How much of it is done.
        done: u64,
        /// How much there is, known before the first row where it can be.
        total: u64,
    },
    /// A fold's long wait, named as the compaction's own: the overrun compaction summarises a
    /// scratch transcript, so a head that drew it as the session's would draw the wrong one.
    CompactionProgress {
        /// Which half is running, 1-based, in the order they RUN - the recent tail first on the local
        /// plan, since its cold prompt is the cheap one to warm the server's cache with.
        half: u64,
        /// How many halves: 1 for the cloud fold, 2 for the local two-half plan.
        halves: u64,
        /// The half's own prompt, in the box's ledger tokens.
        prompt_tokens: u64,
        /// How much of it the server has read: the last `progress` frame's `processed`, in the
        /// server's tokens. `0` on a messages transport, which reports no prefill.
        processed: u64,
        /// What the half has produced so far.
        written: u64,
        /// What `written` counts: `tokens` where the transport reports the server's own count, `chars`
        /// where it reports only text. Named, because one name for both would be a lie about one.
        unit: String,
        /// The END of what the half has written, bounded by the daemon to
        /// `letibot_turn::compaction::SUMMARY_TAIL_CHARS` (2,000 characters): the answer to *written
        /// where*, which was a number with nowhere to look. Defaulted, so a head older than the
        /// field still parses the frame and drops it - a view of nothing, and the counter as before.
        #[serde(default)]
        tail: String,
        /// The server's last prefill frame for the half, in the SERVER's tokens: `processed` is a
        /// fraction of its `total`, never of `prompt_tokens`, which is another tokenizer's count.
        /// `None` where the transport reports no prefill or a daemon predates the field.
        #[serde(default)]
        progress: Option<PromptProgress>,
        /// The half's prompt in the MODEL's tokens — the fold's real size: what the provider
        /// reported for the round once it did, else the ledger's `prompt_tokens` through the pair
        /// the session measured. `None` where neither is known, and a head then shows
        /// `prompt_tokens` with its unit NAMED rather than as a bare `tok`, which is the other
        /// unit's name. Additive and `serde(default)`, so an older head parses the event.
        #[serde(default)]
        model_prompt: Option<PromptSize>,
    },
    /// What this session is holding back from its model right now: the results nothing in the
    /// plan waits on, held so a turn that does not need them is not spent.
    HeldResults {
        /// Background jobs (`bash` background, a promoted call) held.
        jobs: u64,
        /// Subagents (`task`) whose ending is held.
        subagents: u64,
        /// How many of those, of either kind, FAILED - a non-zero exit, a signal, a child that answered
        /// `failed`.
        failed: u64,
        /// Room lines the session's pen holds: passing notes nothing rang for, which the idle
        /// digest says once their quiet window passes. A version-71 head reads none of them and
        /// counts only the results; the field is defaulted so such a head still parses the event.
        #[serde(default)]
        room: u64,
    },
    /// A plugin pane's view: the document a `pane_<name>` hook answered, published so every head
    /// draws the same dashboard.
    PluginPane {
        /// Which pane, as `<layer name>/<hook name>`: `plan-dashboard/dashboard`. The layer's name is
        /// the manifest's, so two layers cannot collide, and the hook's keeps one layer's two panes
        /// apart.
        pane: String,
        /// The pane `View`, as the plugin wrote it.
        view: serde_json::Value,
    },
    /// That pane is gone: its layer was disabled, removed or hot-reloaded into a failure, or the
    /// session it was scoped to has closed.
    PluginPaneGone {
        /// See [`SessionEvent::PluginPane::pane`].
        pane: String,
    },
    /// What this session is waiting on, as the daemon computed it: the daemon's own answer to
    /// whether this session will act again without being asked.
    ActivityChanged {
        /// Quiet, or the list of what it waits on - [`crate::activity::Activity`] carries the definition
        /// of which entries mean *this session moves on its own* and which one means *a person must*.
        activity: crate::activity::Activity,
    },
    /// The model not answering, as ONE live line. The value is the line's whole content, so a head
    /// rewrites it rather than adding one, and `gone` is how it ends. Ephemeral, and re-said to every
    /// head after its snapshot (`Inner::retry_now`) so a head attaching mid-series is not sent a line
    /// it will never see end.
    ModelRetry {
        /// The endpoint the call went to, as the daemon spells a host - what is being retried.
        host: String,
        /// How many attempts have failed so far.
        attempts: u32,
        /// The row's one line while the series runs: `retrying: 3 attempts, 429 rate limited, 41s`.
        /// The daemon's words, and its clock: the span is as of the attempt that closed the count,
        /// since only a publish can move a row.
        said: String,
        /// Every failed attempt, oldest first, as the popup lists them: `<clock> · <reason>`.
        log: Vec<String>,
        /// The line a series settles to, `None` while it is going. A daemon that leaves a recovered
        /// retry on the screen sends one; this build sends `gone` instead and leaves no row.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        ended: Option<String>,
        /// The line is over and nothing replaces it: the endpoint came back, or the one row that says
        /// the news (`model_endpoint_retry`, `model_fallback`) is filed beside it. A head DROPS the
        /// line - a recovered retry is not a finding, so it leaves no row at all.
        #[serde(default)]
        gone: bool,
        /// When the next attempt is sent, Unix ms: set on the publish made as the wait starts,
        /// so a head can say `retry at 01:12` from the first failure. Absent from older daemons.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        next_ms: Option<u64>,
    },
    /// The prompt is OUT on a door and nothing has come back yet, as the facts a reader watching a
    /// silent screen needs. One per SEND: a round that retries publishes a second with `attempt`
    /// moved and the deadline it is given next, so a head rewrites its line rather than adding one.
    /// It is over the moment anything proves the door answered - a delta, a prefill frame, or the
    /// round's end - and the head takes it down on that, so this event has no ending of its own and
    /// needs no turn id: the daemon publishes one only from inside a round it is sending, and the
    /// head draws it on the turn it is watching. Without it a long cold prefill reads as minutes of
    /// `Responding` with nothing to tell it from a hang.
    FirstByte {
        /// The model this attempt goes to, in `/models`' spelling.
        model: String,
        /// The endpoint, as the daemon spells a host.
        host: String,
        /// The prompt's size in the tokens the door that last measured it reported, or the ledger's
        /// count where nothing has measured it. `0` is a prompt this build has not counted.
        tokens: u64,
        /// This door has never been sent this session's prompt, so every token of it is cold there
        /// and the round spends a whole prefill before its first byte. Read off what this daemon has
        /// sent this session, never guessed from a vendor's cache.
        cold: bool,
        /// This send's place in the round's first-byte ladder: `2` and `3` is the second of three.
        attempt: u32,
        /// How many sends the ladder allows. `1` is a session that retries nothing.
        of: u32,
        /// The silence this attempt is given, or `None` for a door with no first-byte bound of its
        /// own - the local one, whose silence is its own prefill and not a hang.
        deadline_ms: Option<u64>,
    },
    /// The door said where this request stands in its own queue: how many requests it is holding
    /// for a slot. Said while a round waits for one, and only while the door says it - a door with
    /// no queue of its own publishes none of these.
    ///
    /// It is [`FirstByte`]'s enrichment, not a second wait row: the clock on the row is that
    /// event's, and this says WHY the wait is one. A self-hosted door with too few slots answers a
    /// second request by holding it, and nothing on the wire said so - a screen reading
    /// `waiting for sushi/qwen · 45s` could not tell a queue from a hang. The daemon's prefill
    /// watch publishes it from
    /// the endpoint it reads the prefill bar from, and a `queued` of `0` takes the clause down.
    ///
    /// Ephemeral, like the wait it enriches: a queue count from a minute ago is a lie about now.
    DoorQueue {
        /// The door that answered, as the daemon spells a host - the spelling [`FirstByte`]'s
        /// `host` carries.
        host: String,
        /// How many requests the door says it is holding. `0` is the door saying its queue is
        /// empty, which is what clears the row's clause.
        queued: u64,
        /// The door's own word for this request's place, when it reports one per request
        /// (`x-llama-queue-position`). Additive: an older head reads `queued` alone.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        place: Option<DoorPlace>,
    },
}

/// Where one request stands at a door that reports it: in line, or loading its cache back.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "at", rename_all = "snake_case")]
pub enum DoorPlace {
    Queued {
        position: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        depth: Option<u64>,
        /// The door's own estimate of how long this wait runs to the first token, in ms: what it
        /// said on the queued comment, or what its `GET /sched/eta` answered for this request.
        /// Additive: an older head draws the place without it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        eta_ms: Option<u64>,
    },
    Restoring {
        tier: String,
        done: u64,
        total: u64,
    },
}

/// The default for a `TurnFinished` that does not say: absent means an ending, because a daemon
/// older than the field published nothing else.
pub(crate) fn an_ending() -> bool {
    true
}

impl SessionEvent {
    /// The one construction of a warning: `(code, detail)` and nothing else, so a door that takes
    /// an event and not a hub (a fan-out announce, a head's answer) says what `Hub::warn` says.
    pub fn warning(code: impl Into<String>, detail: impl Into<String>) -> SessionEvent {
        SessionEvent::warning_with(code, detail, None)
    }

    /// [`SessionEvent::warning`] for the few that carry what a compaction did.
    pub fn warning_with(
        code: impl Into<String>,
        detail: impl Into<String>,
        compaction: Option<Box<CompactionReport>>,
    ) -> SessionEvent {
        SessionEvent::Warning {
            code: code.into(),
            detail: detail.into(),
            compaction,
        }
    }

    /// Could publishing this have moved what the session is waiting on? The set `Hub::publish`
    /// re-derives on, so an event that cannot move it costs nothing.
    pub fn touches_activity(&self) -> bool {
        matches!(
            self,
            SessionEvent::TurnStarted { .. }
                | SessionEvent::TurnFinished { .. }
                | SessionEvent::TurnEnded { .. }
                | SessionEvent::TurnInterrupted { .. }
                | SessionEvent::TurnFailed { .. }
                | SessionEvent::ToolCallProposed { .. }
                | SessionEvent::ToolFinished { .. }
                | SessionEvent::DecisionRequested { .. }
                | SessionEvent::DecisionAnswered { .. }
                | SessionEvent::JobSettled { .. }
                | SessionEvent::Subagent { .. }
                | SessionEvent::HeldResults { .. }
                // The board, because it is what says a job is awaited. A job counts once a row `needs`
                // it, and the model usually backgrounds the job FIRST and writes the row after: without
                // this the session read quiet from the job's start until something else moved.
                | SessionEvent::TodosUpdated { .. }
                // A warning, because it is a verb's answer: a command the worker took off the queue is
                // `Delivery` until something says otherwise, and every command that runs no turn ends by
                // saying why on the log.
                | SessionEvent::Warning { .. }
        )
    }

    /// The variant name, for counters and for a head's status line.
    pub fn kind(&self) -> &'static str {
        match self {
            SessionEvent::TurnStarted { .. } => "TurnStarted",
            SessionEvent::PromptProgress { .. } => "PromptProgress",
            SessionEvent::PromptRequested { .. } => "PromptRequested",
            SessionEvent::PromptSettled { .. } => "PromptSettled",
            SessionEvent::TokensGenerated { .. } => "TokensGenerated",
            SessionEvent::Delta { .. } => "Delta",
            SessionEvent::ToolCallProposed { .. } => "ToolCallProposed",
            SessionEvent::DecisionRequested { .. } => "DecisionRequested",
            SessionEvent::DecisionAnswered { .. } => "DecisionAnswered",
            SessionEvent::ToolStarted { .. } => "ToolStarted",
            SessionEvent::ToolProgress { .. } => "ToolProgress",
            SessionEvent::ToolFinished { .. } => "ToolFinished",
            SessionEvent::TurnFinished { .. } => "TurnFinished",
            SessionEvent::TurnEnded { .. } => "TurnEnded",
            SessionEvent::TurnInterrupted { .. } => "TurnInterrupted",
            SessionEvent::TurnFailed { .. } => "TurnFailed",
            SessionEvent::ProviderTrouble { .. } => "ProviderTrouble",
            SessionEvent::TranscriptAppended { .. } => "TranscriptAppended",
            SessionEvent::TranscriptContent { .. } => "TranscriptContent",
            SessionEvent::Citations { .. } => "Citations",
            SessionEvent::TranscriptForked { .. } => "TranscriptForked",
            SessionEvent::HeadAttached { .. } => "HeadAttached",
            SessionEvent::HeadDetached { .. } => "HeadDetached",
            SessionEvent::SessionRenamed { .. } => "SessionRenamed",
            SessionEvent::TodosUpdated { .. } => "TodosUpdated",
            SessionEvent::Warning { .. } => "Warning",
            SessionEvent::ScreenRequested { .. } => "ScreenRequested",
            SessionEvent::SecretRequested { .. } => "SecretRequested",
            SessionEvent::SecretSettled { .. } => "SecretSettled",
            SessionEvent::Explain { .. } => "Explain",
            SessionEvent::CommandIssued { .. } => "CommandIssued",
            SessionEvent::DenialRaised { .. } => "DenialRaised",
            SessionEvent::Subagent { .. } => "Subagent",
            SessionEvent::JobSettled { .. } => "JobSettled",
            SessionEvent::QueueMoved { .. } => "QueueMoved",
            SessionEvent::OperatorCallAllowed { .. } => "OperatorCallAllowed",
            SessionEvent::OperatorShellStarted { .. } => "OperatorShellStarted",
            SessionEvent::JobOutput { .. } => "JobOutput",
            SessionEvent::SeatJobOutput { .. } => "SeatJobOutput",
            SessionEvent::Filling { .. } => "Filling",
            SessionEvent::CompactionProgress { .. } => "CompactionProgress",
            SessionEvent::HeldResults { .. } => "HeldResults",
            SessionEvent::PluginPane { .. } => "PluginPane",
            SessionEvent::PluginPaneGone { .. } => "PluginPaneGone",
            SessionEvent::ActivityChanged { .. } => "ActivityChanged",
            SessionEvent::ModelRetry { .. } => "ModelRetry",
            SessionEvent::FirstByte { .. } => "FirstByte",
            SessionEvent::DoorQueue { .. } => "DoorQueue",
        }
    }
}

/// An event with its `(session_id, seq, ts)`. `seq` is monotonic and gap-free per session, and
/// it is the only thing a reattaching head can resume from.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Envelope {
    pub session_id: String,
    pub seq: u64,
    /// Unix millis.
    pub ts: u64,
    #[serde(flatten)]
    pub event: SessionEvent,
}

/// Unix millis now, from the tree's one clock: re-exported because this path is what the head and the
/// daemon already call. Fails backwards to 0 rather than panicking: a clock before the epoch is a
/// broken clock, not a reason to lose a session.
pub use letibot_metrics::now_ms;

#[cfg(test)]
mod tests {
    /// A board change recomputes the activity: a job counts once a row needs it, and the row is
    /// usually written after the job starts.
    #[test]
    fn a_todo_board_change_touches_the_activity() {
        assert!(SessionEvent::TodosUpdated { todos: Vec::new() }.touches_activity());
    }

    use super::*;

    /// A daemon older than the field published only endings, so a head must read its frame as one:
    /// the default is what keeps an old daemon's turn visible instead of a turn that never ended.
    #[test]
    fn a_turn_finished_without_the_field_is_an_ending() {
        let old = r#"{"event":"turn_finished","turn_id":"t1","finish_reason":"eos",
                      "usage":{"prompt_tokens":10,"cached_tokens":0,"predicted_tokens":2},
                      "timings":{"prompt_ms":1.0,"predicted_ms":2.0,"wall_ms":3}}"#;
        let event: SessionEvent =
            serde_json::from_str(old).expect("an older daemon's frame parses");
        assert!(matches!(
            event,
            SessionEvent::TurnFinished {
                ends_turn: true,
                ..
            }
        ));
        // And a round that says it is not the end stays readable as one, in both directions.
        let round = serde_json::json!({"event":"turn_finished","turn_id":"t1","finish_reason":"eos",
                                       "usage":{"prompt_tokens":0,"cached_tokens":0,
                                                "predicted_tokens":0},
                                       "timings":{"prompt_ms":0.0,"predicted_ms":0.0,"wall_ms":0},
                                       "ends_turn":false});
        let event: SessionEvent = serde_json::from_value(round).expect("the field is on the wire");
        assert!(matches!(
            event,
            SessionEvent::TurnFinished {
                ends_turn: false,
                ..
            }
        ));
    }

    /// A fold's progress carries the server's prefill frame beside the ledger's count, and the
    /// model's count of the same prompt beside both — and WHICH it is survives the wire, because a
    /// head's `~` rests on it. A frame from a daemon older than either field still parses: the head
    /// then has no total to divide by and no size to name, which is the reading the defaults exist
    /// for.
    #[test]
    fn a_fold_progress_carries_the_servers_frame_and_reads_without_it() {
        let frame = PromptProgress {
            total: 66_000,
            cache: 1_000,
            processed: 41_200,
            time_ms: 20_600,
            estimated: false,
        };
        for size in [
            Some(PromptSize::Reported(19_800)),
            Some(PromptSize::Estimated(21_500)),
            None,
        ] {
            let event = SessionEvent::CompactionProgress {
                half: 1,
                halves: 2,
                prompt_tokens: 19_412,
                processed: 41_200,
                written: 0,
                unit: "tokens".into(),
                tail: String::new(),
                progress: Some(frame),
                model_prompt: size,
            };
            let json = serde_json::to_string(&event).expect("an event is serialisable");
            assert_eq!(
                serde_json::from_str::<SessionEvent>(&json).expect("and readable"),
                event,
                "{json}"
            );
        }
        // Reported and Estimated are different words on the wire, so a measured count and a scaled
        // one cannot arrive at a head looking alike.
        let json = serde_json::to_string(&SessionEvent::CompactionProgress {
            half: 1,
            halves: 2,
            prompt_tokens: 19_412,
            processed: 0,
            written: 0,
            unit: "tokens".into(),
            tail: String::new(),
            progress: None,
            model_prompt: Some(PromptSize::Estimated(21_500)),
        })
        .expect("serialisable");
        assert!(
            json.contains("\"model_prompt\":{\"estimated\":21500}"),
            "the estimate says it is one: {json}"
        );
        let old = r#"{"event":"compaction_progress","half":1,"halves":2,"prompt_tokens":66000,
                      "processed":41200,"written":0,"unit":"tokens","tail":""}"#;
        let SessionEvent::CompactionProgress {
            progress,
            processed,
            model_prompt,
            ..
        } = serde_json::from_str(old).expect("a daemon older than the field parses")
        else {
            panic!("the frame is a fold's progress");
        };
        assert_eq!((progress, processed), (None, 41_200));
        assert_eq!(
            model_prompt, None,
            "and no size, rather than the ledger's count in the model's unit"
        );
    }

    /// The one flag on a prefill frame the DAEMON guessed, and the reason it is written only when set:
    /// a head older than the flag must receive the bytes it received before, while a head that knows
    /// it must not read a guess as the door's own counters.
    #[test]
    fn an_estimated_prefill_frame_says_so_and_a_measured_one_is_the_bytes_it_always_was() {
        let measured = PromptProgress {
            total: 140_000,
            cache: 102_000,
            processed: 112_000,
            time_ms: 6_000,
            estimated: false,
        };
        let json = serde_json::to_string(&measured).expect("serialisable");
        assert!(
            !json.contains("estimated"),
            "a measured frame is byte-for-byte what it was before the flag existed: {json}"
        );
        let guess = PromptProgress {
            estimated: true,
            ..measured
        };
        let json = serde_json::to_string(&guess).expect("serialisable");
        assert!(json.contains("\"estimated\":true"), "{json}");
        assert_eq!(
            serde_json::from_str::<PromptProgress>(&json).expect("and readable"),
            guess
        );
        // The frame an older daemon sends has no such key, and reads as the door's own measurement.
        let old = r#"{"total":140000,"cache":102000,"processed":112000,"time_ms":6000}"#;
        let read: PromptProgress =
            serde_json::from_str(old).expect("a frame written before the flag parses");
        assert!(!read.estimated, "{read:?}");
    }

    /// A scheduling fact or a prefix divergence is answered by the check, not by the reuse number
    /// beside it, so the verdict travels on the ending with its dialect. A frame from a daemon
    /// older than the two fields must read as nothing said, not `Violated`.
    #[test]
    fn an_endings_prefix_check_and_dialect_sha_survive_the_wire() {
        for check in [
            PrefixCheck::FirstTurn,
            PrefixCheck::Held {
                expected_cached_min: 900,
                cached: 880,
                shortfall: 20,
            },
            PrefixCheck::Violated {
                detail: "request N+1 does not extend request N".into(),
            },
            PrefixCheck::Skipped {
                reason: "a messages backend sends no ledger tokens".into(),
            },
        ] {
            let event = SessionEvent::TurnFinished {
                turn_id: "t1".into(),
                finish_reason: FinishReason::Eos,
                usage: Usage::default(),
                timings: Timings::default(),
                ends_turn: true,
                prefix_check: Some(check.clone()),
                dialect_template_sha: "3f2a".into(),
            };
            let json = serde_json::to_string(&event).expect("an event is serialisable");
            assert_eq!(
                serde_json::from_str::<SessionEvent>(&json).expect("and readable"),
                event,
                "{check:?} did not survive the wire: {json}"
            );
        }

        // An older daemon's ending, which has neither field.
        let old = r#"{"event":"turn_finished","turn_id":"t1","finish_reason":"eos",
                      "usage":{"prompt_tokens":10,"cached_tokens":0,"predicted_tokens":2},
                      "timings":{"prompt_ms":1.0,"predicted_ms":2.0,"wall_ms":3}}"#;
        match serde_json::from_str::<SessionEvent>(old).expect("an older daemon's frame parses") {
            SessionEvent::TurnFinished {
                prefix_check,
                dialect_template_sha,
                ..
            } => {
                assert_eq!(prefix_check, None, "an older daemon measured nothing");
                assert!(dialect_template_sha.is_empty(), "and named no dialect");
            }
            other => panic!("an ending, not {other:?}"),
        }
    }

    /// The wire's row rule is the STORE's row rule: the test that makes a copy safe. The enum
    /// copies get their bound from the store's own.
    #[test]
    fn the_wires_row_rule_is_the_stores() {
        use letibot_tokencore::store;
        assert_eq!(
            TODO_ROW_MAX_BYTES,
            store::TODO_ROW_MAX_BYTES,
            "one cap, not two"
        );
        assert_eq!(TODO_ROWS_MAX, store::TODO_ROWS_MAX, "one bound, not two");
        assert_eq!(
            TODO_DETAIL_SEP,
            store::TODO_DETAIL_SEP,
            "one separator, or the two doors would split a row in two places"
        );
        for row in [
            "plain row",
            "fix the test — it fails when the store is busy",
            "  padded  ",
            "a — b — c",
            "",
            " — leading separator",
        ] {
            assert_eq!(
                todo_title(row),
                store::todo_title(row),
                "the same row's title, whichever copy is asked: {row:?}"
            );
        }
    }

    #[test]
    fn a_delta_has_nowhere_to_put_accumulated_text() {
        // Same assertion `letibot-turn` carries, at the other end of the seam:
        // adding a `full` field has to delete a test that says why not.
        let json = serde_json::to_string(&SessionEvent::Delta {
            turn_id: "t1".into(),
            target: DeltaTarget::Text,
            text: "abc".into(),
        })
        .unwrap();
        assert_eq!(
            json,
            r#"{"event":"delta","turn_id":"t1","target":"text","text":"abc"}"#
        );
    }

    #[test]
    fn every_variant_round_trips_through_the_wire() {
        for e in crate::testing::one_of_each() {
            let s = serde_json::to_string(&e).unwrap();
            let back: SessionEvent = serde_json::from_str(&s).unwrap();
            assert_eq!(e, back, "{s}");
        }
    }

    /// The `reading` a prompt card is raised on is safe in both directions, which is the test for
    /// whether a protocol bump is needed at all.
    #[test]
    fn a_prompt_request_without_a_reading_reads_as_blocked_and_one_with_it_round_trips() {
        // An older daemon's frame: no `reading` at all.
        let old = r#"{"event":"prompt_requested","req_id":"r1","job":"j1",
                     "command":"sudo apt install mc","question":"Continue? [Y/n]"}"#;
        let e: SessionEvent = serde_json::from_str(old).expect("an absent reading decodes");
        assert_eq!(
            e,
            SessionEvent::PromptRequested {
                req_id: "r1".into(),
                job: "j1".into(),
                command: "sudo apt install mc".into(),
                question: Some("Continue? [Y/n]".into()),
                reading: PromptReading::Blocked,
            },
            "the default is the only kind of card an older daemon ever raised"
        );
        // This daemon's frame: `unreadable`, spelled once on the wire and read back.
        let unreadable = SessionEvent::PromptRequested {
            req_id: "r2".into(),
            job: "j2".into(),
            command: "sudo apt install mc".into(),
            question: None,
            reading: PromptReading::Unreadable,
        };
        let s = serde_json::to_string(&unreadable).unwrap();
        assert_eq!(
            serde_json::from_str::<SessionEvent>(&s).unwrap(),
            unreadable,
            "{s}"
        );
        assert!(s.contains("\"unreadable\""), "the word travels: {s}");
    }

    #[test]
    fn an_edit_excerpt_round_trips_and_an_old_log_reads_as_none() {
        let e = SessionEvent::ToolFinished {
            turn_id: "t1".into(),
            call_id: "c1".into(),
            outcome: letibot_transcript::ToolOutcome::Ok,
            payload_digest: "fnv1a:1".into(),
            inline_bytes: 12,
            full_bytes: 12,
            spill: None,
            repairs: 0,
            edits: vec![ToolEdit {
                path: "crates/ui/src/diff.rs".into(),
                created: false,
                before_start: 22,
                after_start: 22,
                before_lines: 790,
                after_lines: 793,
                truncated: false,
                before: "pub fn render(old: &[&str]) -> Vec<String> {\n".into(),
                after: "pub fn render(old: &[&str]) -> Vec<String> {\n    let d = diff_lines(old, new);\n".into(),
                note: String::new(),
            }],
        };
        let s = serde_json::to_string(&e).unwrap();
        assert!(s.contains("\"before_start\":22"), "{s}");
        assert!(s.contains("\"edits\":["), "{s}");
        let back: SessionEvent = serde_json::from_str(&s).unwrap();
        assert_eq!(e, back);

        // A log recorded before the field existed has no `edit` key. It must parse, and read as
        // none - the head then renders exactly what it always rendered.
        let old = r#"{"event":"tool_finished","turn_id":"t1","call_id":"c1",
            "outcome":{"outcome":"ok"},"payload_digest":"fnv1a:1",
            "inline_bytes":12,"full_bytes":12,"repairs":0}"#;
        let back: SessionEvent = serde_json::from_str(old).unwrap();
        assert!(matches!(
            back,
            SessionEvent::ToolFinished { ref edits, .. } if edits.is_empty()
        ));
    }

    /// A log recorded while an event could carry ONE excerpt: the object must read back as a
    /// one-item list, because a log is not rewritten and a head must draw what it drew before.
    #[test]
    fn a_log_with_one_stored_excerpt_reads_as_a_one_item_list() {
        let old = r#"{"event":"tool_finished","turn_id":"t1","call_id":"c1",
            "outcome":{"outcome":"ok"},"payload_digest":"fnv1a:1",
            "inline_bytes":12,"full_bytes":12,"repairs":0,
            "edit":{"path":"a.txt","created":false,"before_start":1,"after_start":1,
             "before_lines":2,"after_lines":2,"truncated":false,
             "before":"one","after":"two"}}"#;
        let back: SessionEvent = serde_json::from_str(old).unwrap();
        match back {
            SessionEvent::ToolFinished { edits, .. } => {
                assert_eq!(edits.len(), 1, "one object, one item");
                assert_eq!(edits[0].path, "a.txt");
            }
            other => panic!("not a tool finish: {other:?}"),
        }
    }

    /// The flatten that puts an event inside an [`Envelope`] is where a field-name collision shows
    /// up, and not in the event itself.
    #[test]
    fn every_variant_round_trips_inside_an_envelope() {
        for (i, e) in crate::testing::one_of_each().into_iter().enumerate() {
            let env = Envelope {
                session_id: "s-parent".into(),
                seq: i as u64,
                ts: 1000,
                event: e.clone(),
            };
            let s = serde_json::to_string(&env).unwrap();
            let back: Envelope = serde_json::from_str(&s)
                .unwrap_or_else(|err| panic!("envelope round-trip failed: {err}; json: {s}"));
            assert_eq!(env, back, "{s}");
        }
    }

    #[test]
    fn a_display_target_is_the_argument_a_person_scans_for() {
        assert_eq!(
            display_target(r#"{"path":"crates/tui/src/app.rs"}"#),
            "crates/tui/src/app.rs"
        );
        // Key order is the model's, and `preserve_order` keeps it.
        assert_eq!(
            display_target(r#"{"pattern":"home.*button","path":"src"}"#),
            "home.*button src"
        );
        // A command line keeps its spaces and is quoted, so it cannot be read as
        // three arguments.
        assert_eq!(
            display_target(r#"{"cmd":"cargo test --workspace"}"#),
            "\"cargo test --workspace\""
        );
    }

    /// The row shows the command the shell runs, not the JSON string escaping around it.
    #[test]
    fn a_command_with_quotes_and_backslashes_is_shown_unescaped() {
        let cmd = r#"grep -rn "command\b" crates/harnessd/src/skills_offer.rs"#;
        let args = serde_json::json!({ "command": cmd }).to_string();
        assert_eq!(display_target(&args), format!("\"{cmd}\""));
    }

    /// Arguments cut mid-string or otherwise unreadable as JSON still lose their escapes.
    #[test]
    fn truncated_json_arguments_fall_back_to_a_best_effort_unescape() {
        let cmd = r#"grep -rn "command\b" crates/harnessd/src/skills_offer.rs"#;
        let args = serde_json::json!({ "command": cmd }).to_string();
        let cut = &args[..args.len() - 2];
        let t = display_target(cut);
        assert!(t.contains(cmd), "the command survived unescaped: {t}");
        assert!(!t.contains(r#"\""#), "a JSON quote survived: {t}");
        assert!(!t.contains(r#"\\"#), "a JSON backslash survived: {t}");
        assert_eq!(
            display_target("  path=src/main.rs  "),
            "path=src/main.rs",
            "plain non-JSON arguments are shown as written"
        );
    }

    /// An edit's row is the file, and the `edits` array says nothing: the placeholder sat in the most
    /// valuable position a head has.
    #[test]
    fn a_nested_argument_is_elided_only_when_nothing_else_can_be_shown() {
        // The batch edit, in the order the model writes it (`edits` first). The row is the
        // file: no placeholder before it, and none after it either.
        assert_eq!(
            display_target(r#"{"edits":[{"old":"x"}],"path":"letibot/src/answers.rs"}"#),
            "letibot/src/answers.rs"
        );
        // The other order: the placeholder must not appear before the file either.
        assert_eq!(
            display_target(r#"{"path":"a.rs","edits":[{"old":"x"}]}"#),
            "a.rs"
        );
        // An object nested beside a scalar: the scalar is the label.
        assert_eq!(
            display_target(r#"{"cmd":"cargo test","env":{"RUST_LOG":"x"}}"#),
            "\"cargo test\""
        );

        // And the rule keeps its other half. A map with nothing scalar in it still says there is more
        // rather than rendering an empty label; in this tree that is reachable only by a tool added
        // later, because every seated one carries a scalar `path`, `pattern` or `cmd`.
        assert_eq!(display_target(r#"{"rows":[1,2,3]}"#), "[…]");
        assert_eq!(display_target(r#"{"nested":{"a":1}}"#), "{…}");
        assert_eq!(display_target(r#"{"rows":[1],"opts":{"a":1}}"#), "[…] {…}");
        // An argument object with nothing in it at all is the empty label, which is what
        // makes the head fall back to the call id instead of drawing a blank row.
        assert_eq!(display_target("{}"), "");
    }

    /// The `hosts` call's row names the action and its target, instead of the bare `true`
    /// its `probe` flag printed and the `[…]` its `names` array left.
    #[test]
    fn a_hosts_call_reads_as_its_action_and_its_target() {
        assert_eq!(
            display_target(r#"{"probe":true,"names":["lubuntu3"]}"#),
            "probe lubuntu3"
        );
        assert_eq!(
            display_target(r#"{"names":["lubuntu3"],"probe":true}"#),
            "probe lubuntu3"
        );
        assert_eq!(
            display_target(r#"{"probe":true,"names":["a","b","c"]}"#),
            "probe 3 hosts"
        );
        assert_eq!(display_target(r#"{"probe":true}"#), "probe all hosts");
        assert_eq!(display_target(r#"{"names":["lubuntu3"]}"#), "list lubuntu3");
        assert_eq!(display_target(r#"{"names":["a","b"]}"#), "list 2 hosts");
    }

    #[test]
    fn the_subject_the_written_order_left_past_the_budget_comes_back_in_front() {
        // A model composing an edit writes the content before the file it is going into, and the
        // budget breaks before `path` does: the label has to survive that order.
        let args = format!(
            r#"{{"old_string":"{}","new_string":"{}","path":"crates/tui/src/app.rs"}}"#,
            "x".repeat(TARGET_MAX_BYTES + 100),
            "y".repeat(TARGET_MAX_BYTES + 100),
        );
        let t = display_target(&args);
        assert!(t.starts_with("crates/tui/src/app.rs"), "{t}");
        // And the body is not in the label at all - under the cap or over it.
        assert_eq!(t, "crates/tui/src/app.rs");
        assert_eq!(
            display_target(
                r#"{"content":"Mechanism confirmed — thank you, this one was worth checking","path":"/tmp/reply-thread-1.txt"}"#
            ),
            "/tmp/reply-thread-1.txt",
            "a write's row is its file, whatever order the model wrote the arguments in"
        );
        assert_eq!(
            display_target(r#"{"path":"a.rs","old_string":"x y","new_string":"z w"}"#),
            "a.rs"
        );
        // With no file named, a body is still the only thing to show, and is shown.
        assert_eq!(display_target(r#"{"content":"hello"}"#), "hello");
        // An order that already shows every argument - grep's pattern, then its path - does not move.
        assert_eq!(
            display_target(r#"{"pattern":"home.*button","path":"src"}"#),
            "home.*button src"
        );
    }

    #[test]
    fn a_target_never_exceeds_the_cap_and_says_when_it_was_cut() {
        // Sized off the constant, not off a literal: a test whose premise is a number the code no
        // longer has is a green test about nothing.
        let long = "x".repeat(TARGET_MAX_BYTES + 100);
        let t = display_target(&format!(r#"{{"path":"{long}"}}"#));
        assert!(t.len() <= TARGET_MAX_BYTES, "{} bytes", t.len());
        assert!(t.ends_with('…'), "{t}");
    }

    /// A realistic long command reaches a head whole, and it is the head that cuts it: the wire
    /// limit is not a view limit.
    #[test]
    fn a_command_of_a_few_hundred_characters_survives_the_wire_whole() {
        let cmd = format!(
            "cd /opt/secure_auth && gcc -o test_auth {} -Wl,-rpath,/opt/secure_auth/lib && ./test_auth --selftest",
            "-Iinclude ".repeat(10)
        );
        assert!(
            cmd.len() > 120,
            "the premise is a command the OLD cap would have cut"
        );
        assert!(cmd.len() < TARGET_MAX_BYTES, "and one the new cap may not");
        let t = display_target(&format!(
            r#"{{"command":{}}}"#,
            serde_json::to_string(&cmd).unwrap()
        ));
        // A string with whitespace is quoted, so `grep "two words" src` cannot be misread as three
        // arguments - that is `scalar`'s rule and the quoted form is the right one.
        assert_eq!(
            t,
            format!("{cmd:?}"),
            "the wire cut a command it had no reason to touch"
        );
        assert!(!t.ends_with('…'), "and it did not claim to: {t}");
        // The whole tail survives: the end of a long command is what a short cut takes.
        assert!(t.contains("--selftest"), "{t}");
    }

    #[test]
    fn a_target_never_carries_a_control_character_into_a_one_line_header() {
        // A newline here would put a row on the screen the head did not count, which scrolls the
        // frame it has just painted.
        let t = display_target("{\"cmd\":\"a\\nb\"}");
        assert!(!t.contains('\n'), "{t:?}");
    }

    #[test]
    fn arguments_that_are_not_json_still_produce_something_readable() {
        // The model wrote them; refusing to show them would hide the evidence of exactly the
        // malformed call this case is.
        assert_eq!(display_target("  path=src/main.rs  "), "path=src/main.rs");
    }

    /// A tail's excuse is read by whoever the compaction interrupted, so it carries the one fact
    /// that explains the zero - no review number, no mechanism - and a count in English.
    #[test]
    fn a_tails_excuse_names_no_review_number_and_counts_its_items() {
        let tail = |because: &str, carried: u64| CompactionTail {
            turns: Vec::new(),
            carried,
            because: because.into(),
            dropped: 0,
        };

        let local = tail("local_model", 0)
            .why_line()
            .expect("the local case speaks");
        assert!(
            local.starts_with("No verbatim tail: "),
            "the shape a reader scans for: {local}"
        );
        assert!(
            !local.contains("R27"),
            "a review number is not the reader's to act on: {local}"
        );
        assert!(
            !local.contains("KV") && !local.to_lowercase().contains("cache"),
            "the mechanism is ours, not the reader's: {local}"
        );
        assert!(
            local.contains("LOCAL model") && local.contains("remote model only"),
            "the one fact that explains the zero: {local}"
        );

        // The two reasons a local model's window gives: each says the cause and the consequence.
        for (because, cause) in [
            (
                "window_too_small",
                "cannot hold the prompt, a record, a tail",
            ),
            ("no_window", "reports no window to size a tail to"),
        ] {
            let said = tail(because, 0)
                .why_line()
                .unwrap_or_else(|| panic!("{because} speaks"));
            assert!(said.starts_with("No verbatim tail: "), "{said}");
            assert!(said.contains(cause), "{because}: {said}");
            assert!(
                said.contains("carries the record alone"),
                "the consequence, so a reader knows what the base holds: {said}"
            );
            assert!(
                !said.to_lowercase().contains("vram") && !said.to_lowercase().contains("cache"),
                "the mechanism is ours, not the reader's: {said}"
            );
        }

        let one = tail("nothing_fits", 1)
            .why_line()
            .expect("the nothing-fits case speaks");
        assert!(
            one.contains("1 item was"),
            "one item is not a plural: {one}"
        );
        assert!(!one.contains("item(s)"), "no bracketed plural: {one}");
        let three = tail("nothing_fits", 3)
            .why_line()
            .expect("the nothing-fits case speaks");
        assert!(three.contains("3 items were"), "{three}");
        assert!(!three.contains("item(s)"), "no bracketed plural: {three}");
    }

    #[test]
    fn f_sim_is_absent_rather_than_invented_for_an_empty_prompt() {
        assert_eq!(Usage::default().f_sim(), None);
        let u = Usage {
            prompt_tokens: 100,
            cached_tokens: 90,
            predicted_tokens: 5,
            ..Default::default()
        };
        assert_eq!(u.f_sim(), Some(0.9));
    }

    /// A frame written before `served` existed decodes with the field absent, which says nothing was
    /// measured rather than slot 0, and a frame that measured nothing does not spend bytes on it.
    #[test]
    fn a_usage_without_a_slot_decodes_and_is_not_written_back() {
        let old = r#"{"prompt_tokens":100,"cached_tokens":90,"predicted_tokens":5}"#;
        let u: Usage = serde_json::from_str(old).expect("an older peer's frame must still decode");
        assert_eq!(u.served, Served::default());
        assert!(u.served.is_absent());
        let back = serde_json::to_string(&u).unwrap();
        assert!(!back.contains("served"), "{back}");
    }

    /// A lifetime total is defaulted and skipped when absent, so an older frame decodes and a
    /// local turn writes no bytes for it.
    #[test]
    fn a_usage_without_a_lifetime_total_decodes_and_is_not_written_back() {
        let old = r#"{"prompt_tokens":100,"cached_tokens":90,"predicted_tokens":5}"#;
        let u: Usage = serde_json::from_str(old).expect("an older peer's frame must still decode");
        assert_eq!(u.lifetime_cost_micros_usd, None);
        let back = serde_json::to_string(&u).unwrap();
        assert!(!back.contains("lifetime_cost_micros_usd"), "{back}");
        let some = Usage {
            lifetime_cost_micros_usd: Some(12_340_000),
            ..Default::default()
        };
        let s = serde_json::to_string(&some).unwrap();
        assert!(s.contains("\"lifetime_cost_micros_usd\":12340000"), "{s}");
    }

    /// What a head is told when the server did say: the slot, the load beside it, both across a
    /// round trip.
    #[test]
    fn a_measured_slot_travels_and_survives_a_round_trip() {
        let u = Usage {
            prompt_tokens: 100,
            served: Served {
                id_slot: Some(2),
                n_busy_slots: Some(4),
            },
            ..Default::default()
        };
        let s = serde_json::to_string(&u).unwrap();
        assert!(
            s.contains("\"id_slot\":2") && s.contains("\"n_busy_slots\":4"),
            "{s}"
        );
        assert_eq!(serde_json::from_str::<Usage>(&s).unwrap(), u);
    }
}
