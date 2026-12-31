//! A session held rather than run - the bridge's half of the head protocol.
//!
//! The head's obligations (`crates/sessionlog/src/client.rs`), discharged while collecting the few
//! facts the bridge needs rather than drawing:
//!
//! ```text
//!   socket ──pump──> frame ──fold──> State {turn, last message, asks, todos, usage}
//!                        │                        │
//!                        └──ack(seq)              └──Condvar──> a caller waiting
//! ```
//!
//! One `Head` per session and one socket per `Head`: the daemon posts a permission card only to
//! attached heads, so an unattached session refuses gated calls as any headless session does.
//!
//! A watcher ([`Head::attach_watching`]) declares `can_decide: false`, or `Answers::ask` would
//! count it as someone who will answer and wait out the deadline on a question nobody saw. A
//! condvar, not a poll, so `wait` returns the moment the fold changes something.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use letibot_sessionlog::activity::{Activity, Waiting};
use letibot_sessionlog::client::{ClientError, HeadClient, Inbound, pump};
use letibot_sessionlog::event::{
    DeltaTarget, Envelope, PrefixCheck, SessionEvent, TodoEntry, TodoStatus,
};
use letibot_sessionlog::protocol::{
    Ack, Caps, PeekShape, PromptDelivery, REJECT_EXPIRED_DECISION, ServerFrame, bye,
};
use letibot_sessionlog::view::{
    CallState, OpenDecision, Snapshot, SnapshotItem, TurnState as ViewTurnState,
};
use letibot_tools::builtins::task::{ModelWhen, Placement};
use letibot_transcript::{ToolOutcome, TranscriptItem};
use serde_json::{Value, json};

use crate::daemon::{Daemon, HEAD_KIND, IDENTITY};

/// How long `wait` gives a just-sent prompt to start before it answers with what it
/// sees. Not a poll interval: whether the turn started is read from the daemon's own
/// [`Activity`], not guessed from a clock. See [`Head::wait`].
pub const START_GRACE: Duration = Duration::from_secs(3);

/// How long a head gives a `Switch` to land before it reports that it is on the wrong
/// session. A re-seat is a second `Hello` on the same socket - one round trip - so the
/// wait is for a daemon that is not answering, not for one that is thinking.
const SEAT_PATIENCE: Duration = Duration::from_secs(5);

/// How long a head waits for the daemon that took its session over to accept it again. A deploy
/// that re-execs leaves a gap of a couple of seconds (measured on three of them: `down 0s`,
/// `down 2s`); a link that is not back by this is not coming, and the holder is told so rather
/// than left parked on a socket that will never answer.
const RELINK_PATIENCE: Duration = Duration::from_secs(30);

/// How often a relinking head asks for its daemon. A poll of a socket, not of a session.
const RELINK_RETRY: Duration = Duration::from_millis(250);

/// How many progress entries a head keeps, and the number a `since` older than the
/// ring is measured against. Past five hundred an orchestrator is reading history, and
/// the transcript is where history lives.
pub const RING: usize = 500;

/// The longest one-liner an entry carries - the number `crates/ui/DESIGN.md` arrived
/// at for a tool's display target, kept here for the same reason: an entry is a line a
/// reader scans, not a payload.
const LINE: usize = 120;

/// The assistant message's entry gets more room than a tool's line, because the first
/// line of a report is usually the sentence that says what the turn was for.
const MESSAGE_LINE: usize = 160;

/// How many mode answers a head keeps. A caller collects its own the moment it lands; the
/// rest are the tail of a conversation about `allow-all` that nobody is reading.
pub const SETTLED_KEEP: usize = 8;

/// How many of the daemon's words on individual frames a head keeps, by `client_request_id`.
/// Every prompt, todo write and answer is acked, so the ring turns; a caller reads its own within
/// one round trip.
const WORDS_KEEP: usize = 64;

/// How many asks that settled a head still knows by id. An answer that comes after the deadline
/// is late by seconds, and the daemon refuses it in its own words - which the seat can only be
/// given if the id is still known here.
const SETTLED_ASKS_KEEP: usize = 32;

/// How long an answer waits for the daemon's word on it. One round trip: the daemon replies on
/// the thread that read the frame, so the patience is for a daemon that has stopped talking.
pub const ANSWER_PATIENCE: Duration = Duration::from_secs(10);

/// How long a reader waits for the daemon to answer a `Peek`. One round trip: the
/// patience is for a daemon that has stopped talking, not for one that is thinking.
pub const PEEK_PATIENCE: Duration = Duration::from_secs(10);

/// How long a head waits for the daemon's answer to a `/` line it sent. The reply is
/// published on the session's own hub off the worker's queue, and the patience is for a daemon
/// that has stopped talking, not for one that is thinking.
pub const SLASH_PATIENCE: Duration = Duration::from_secs(20);

/// How long `set_model` waits for the daemon's reply to `/models`: the reply comes off the session's
/// worker, which on a host placement opens its remote tree first and on a busy box queues behind
/// other starts. One deadline, not a retry, because `/models` is applied once.
pub const MODEL_PATIENCE: Duration = Duration::from_secs(120);

/// How long a seat's verb waits for the daemon's answer before saying the line is queued. A line
/// the session takes at once is answered well inside it; one behind an opening worker or a busy
/// court applies in arrival order, and the seat is not held for that.
pub const ACK_PATIENCE: Duration = Duration::from_secs(5);

/// How long `stop` waits for the daemon to ack the close. The ack follows the session's removal,
/// which is quick; a daemon busy past this is reported as not confirmed.
pub const CLOSE_PATIENCE: Duration = Duration::from_secs(30);

/// `closed` for a connection that ended with no `Bye`: the daemon crashed or was killed.
pub const WENT_AWAY: &str = "the daemon went away without saying goodbye";

/// How long `stop` waits, after the ack, for the goodbye of the session it closed.
const BYE_PATIENCE: Duration = Duration::from_secs(5);

/// The answer to one request for a mode confirmation. `answer` is `yes`, `no` or
/// `nobody`; `applied` is a different question, and a `yes` the session cannot carry is
/// `applied: false` with the prerequisite check's words in `said`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModeSettled {
    pub name: String,
    pub applied: bool,
    pub answer: String,
    pub said: String,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AskOption {
    pub option_id: String,
    pub label: String,
    pub kind: String,
}

/// A permission ask that is still owed an answer, as the head sees it. `tool` is
/// joined from the `ToolCallProposed` event by `call_id`, not parsed out of
/// [`Self::summary`]: the card's prose has changed wording before.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ask {
    pub req_id: String,
    /// `permission` or `question` - the daemon's own two words, and the reason two
    /// different answer frames exist (`Answer` and `AnswerQuestion`).
    pub kind: String,
    pub call_id: Option<String>,
    pub tool: String,
    pub summary: String,
    pub target: String,
    pub access: String,
    pub options: Vec<AskOption>,
    /// Why a rung is not on the ladder, in one line from the gate, or empty when the
    /// ladder is complete. An option list that is silently shorter is one it cannot
    /// explain to whoever it is reporting to.
    pub options_note: String,
    pub choices: Vec<String>,
    pub deadline: Option<u64>,
    /// The session whose ask this is, when it is not this one's own: a subagent, or a queue
    /// session whose board question is relayed here.
    pub from: Option<String>,
}

impl Ask {
    /// This ask typed, on session `own` unless another session asked it.
    pub fn pending(&self, own: &str) -> letibot_transcript::pending::Pending {
        use letibot_transcript::pending::{Pending, PendingKind};
        let by = self.from.as_deref().unwrap_or(own);
        Pending::new(PendingKind::of_card(&self.kind), by, self.req_id.clone())
    }

    fn from_open(d: &OpenDecision) -> Ask {
        Ask {
            req_id: d.req_id.clone(),
            kind: d.kind.clone(),
            call_id: d.call_id.clone(),
            tool: String::new(),
            summary: d.summary.clone(),
            target: d.target.clone(),
            access: d.access.clone(),
            options: d
                .options
                .iter()
                .map(|o| AskOption {
                    option_id: o.option_id.clone(),
                    label: o.label.clone(),
                    kind: option_kind(o.kind),
                })
                .collect(),
            options_note: d.options_note.clone(),
            choices: d.choices.clone(),
            deadline: d.deadline,
            from: d.subagent.as_ref().map(|s| s.handle.clone()),
        }
    }

    /// The ask as a tool answer: the id the answer frame needs, the call, and the ladder.
    pub fn to_json(&self) -> serde_json::Value {
        serde_json::json!({
            "ask": self.req_id,
            "kind": self.kind,
            "tool": self.tool,
            "target": self.target,
            "summary": self.summary,
            "access": self.access,
            "call_id": self.call_id,
            "options": self.options.iter().map(|o| serde_json::json!({
                "option": o.option_id,
                "label": o.label,
                "kind": o.kind,
            })).collect::<Vec<_>>(),
            "options_note": self.options_note,
            "choices": self.choices,
            "deadline": self.deadline,
            "from": self.from,
        })
    }
}

/// An ask this head saw settle: enough to send a late answer to the daemon, which refuses it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SettledAsk {
    pub req_id: String,
    /// `permission` or `question`, as the card had it.
    pub kind: String,
}

/// The daemon's word on a frame this head sent: its note on taking it, or its reason for refusing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Word {
    Accepted(String),
    Refused(String),
}

/// How the daemon took an answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Answered {
    /// The waiter has it: the daemon's own note on the answer.
    Took { said: String },
    /// The ask's deadline passed before it arrived, so it settled nothing and nothing ran. The
    /// daemon's sentence says when the ask expired and what the model was told.
    Expired { said: String },
}

fn option_kind(k: letibot_sessionlog::event::OptionKind) -> String {
    use letibot_sessionlog::event::OptionKind as K;
    match k {
        K::AllowOnce => "allow_once",
        K::AllowSession => "allow_session",
        K::AllowAlways => "allow_always",
        K::RejectOnce => "reject_once",
        K::RejectAlways => "reject_always",
    }
    .to_string()
}

/// One line of what a turn is doing, folded from the events so an orchestrator can
/// follow a session without reading its transcript. The kinds are this file's own closed
/// vocabulary: publishing the protocol's event names would change it every version.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    /// The position in the session's progress, monotonic for the life of the head and
    /// never reused. A caller passes the last one it saw as `since`.
    pub cursor: u64,
    /// `tool`, `result`, `job`, `turn`, `ask`, `subagent`, `warning`, `failure`, `message`.
    pub kind: &'static str,
    /// The phase or outcome, in the kind's own words: `proposed`, `ok`, `started`,
    /// `ended`, `opened`, `answered`. Empty when the kind has no phase (`message`).
    pub state: &'static str,
    /// What the entry is *about* - a tool's name, a job's handle, an ask's id, a child's
    /// slug. Empty when it is about the turn itself.
    pub name: String,
    /// The event's own code, for a `warning` or a `failure`. Empty otherwise.
    pub code: String,
    /// One line, already clamped: the command, the reason, the first line said.
    pub text: String,
    /// How long a job ran, when the ending carried a duration.
    pub ms: Option<u64>,
    /// When a provider said its limit lifts, Unix millis - the one field of a `provider` entry a
    /// caller can act on without parsing the sentence beside it.
    pub reset_ms: Option<u64>,
}

impl Entry {
    fn of(kind: &'static str, state: &'static str) -> Entry {
        Entry {
            cursor: 0,
            kind,
            state,
            name: String::new(),
            code: String::new(),
            text: String::new(),
            ms: None,
            reset_ms: None,
        }
    }

    fn named(mut self, name: impl Into<String>) -> Entry {
        self.name = name.into();
        self
    }

    fn coded(mut self, code: impl Into<String>) -> Entry {
        self.code = code.into();
        self
    }

    fn saying(mut self, text: String) -> Entry {
        self.text = text;
        self
    }

    fn lasting(mut self, ms: u64) -> Entry {
        self.ms = Some(ms);
        self
    }

    fn lifting_at(mut self, at: u64) -> Entry {
        self.reset_ms = Some(at);
        self
    }

    /// The entry as a tool answer: the fields that are set, and none that are not, because
    /// a ring of five hundred entries with four empty keys each is a payload nobody reads.
    pub fn to_json(&self) -> Value {
        let mut out = json!({ "cursor": self.cursor, "kind": self.kind });
        if !self.state.is_empty() {
            out["state"] = json!(self.state);
        }
        if !self.name.is_empty() {
            out["name"] = json!(self.name);
        }
        if !self.code.is_empty() {
            out["code"] = json!(self.code);
        }
        if !self.text.is_empty() {
            out["text"] = json!(self.text);
        }
        if let Some(ms) = self.ms {
            out["ms"] = json!(ms);
        }
        if let Some(at) = self.reset_ms {
            out["reset_ms"] = json!(at);
        }
        out
    }
}

/// What a `since` cursor and a limit ask of the ring.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Page {
    pub entries: Vec<Entry>,
    /// The cursor to ask from next: the last entry handed over, or the caller's own cursor
    /// when there was nothing new. Never the newest entry when the limit cut the answer
    /// short - a caller that took 50 of 200 has 150 to fetch, not 0.
    pub next: u64,
    /// Entries that fell off the ring before the caller's cursor could reach them. A
    /// caller that sees a non-zero number here knows its view has a hole in it; zero says
    /// the hole is not this ring's.
    pub dropped: u64,
}

/// The bounded ring of progress entries, and the cursors that make it a stream.
#[derive(Debug, Default, Clone)]
pub struct Ring {
    entries: std::collections::VecDeque<Entry>,
    /// The cursor the next entry will be given. One-based, so `since = 0` means *everything
    /// you still hold* and a cursor of 0 is never a position anything was at.
    next: u64,
}

impl Ring {
    fn push(&mut self, mut entry: Entry) {
        self.next += 1;
        entry.cursor = self.next;
        self.entries.push_back(entry);
        while self.entries.len() > RING {
            self.entries.pop_front();
        }
    }

    /// The entries after `since`, at most `limit` of them, plus what a caller has to be
    /// told to read the answer correctly.
    pub fn page(&self, since: u64, limit: usize) -> Page {
        // What fell off the front before this cursor: every entry numbered up to the oldest
        // one still held that the caller never saw.
        let dropped = match self.entries.front() {
            Some(front) => front.cursor.saturating_sub(1).saturating_sub(since),
            None => 0,
        };
        let entries: Vec<Entry> = self
            .entries
            .iter()
            .filter(|e| e.cursor > since)
            .take(limit.max(1))
            .cloned()
            .collect();
        let next = entries.last().map(|e| e.cursor).unwrap_or(since);
        Page {
            entries,
            next,
            dropped,
        }
    }

    /// The cursor at the tail: a caller that reads this now sees as news everything pushed
    /// after it. `push`'s own counter, so it never goes backwards and a ring that has wrapped
    /// still counts.
    pub fn tail(&self) -> u64 {
        self.next
    }

    /// Whether a turn ENDED after `since` - what an armed `wait` waits for. A turn that merely
    /// started has not said its answer yet. An interrupted turn counts as an ending. A bounded scan
    /// of the ring ([`RING`]), asked on a wait's release path, not per frame.
    pub fn turn_ended_since(&self, since: u64) -> bool {
        self.entries.iter().any(|e| {
            e.cursor > since && e.kind == "turn" && matches!(e.state, "ended" | "interrupted")
        })
    }
}

/// The model a `/models` line asks for, and nothing for a line that is not one. A pending-switch
/// sentence names this word, which is how such a sentence is tied to the call that caused it.
fn switch_target(line: &str) -> Option<String> {
    line.strip_prefix("models ")?
        .split_whitespace()
        .next()
        .filter(|w| !w.is_empty())
        .map(str::to_string)
}

/// Whether a warning code is the daemon's answer to a model switch and which way it answers, the
/// way `slash_verdict` says it for a verb's reply. A switch whose moment the round in flight reads
/// is answered by these two codes and by NO slash reply (`harness/hub_io::switch_asked`).
fn switch_verdict(code: &str) -> Option<bool> {
    match code {
        "model_switch_pending" => Some(true),
        "model_switch_not_applied" => Some(false),
        _ => None,
    }
}

/// The `/models` line, spelled once, so the waiting and non-waiting sends are the same command. The
/// moment is always spelled, `turn-end` included: a bare line is the question a stalled round reads
/// as `now`.
fn model_line(want: &str, when: ModelWhen) -> String {
    format!("models {} {}", want.trim(), when.word())
}

/// The first line of a message, cut to `max` characters. Characters rather than
/// bytes, and the ellipsis counts inside the budget: an entry that overran its own cap to
/// say it was cut would be the cap lying.
fn one_line(text: &str, max: usize) -> String {
    let line = text
        .lines()
        .find(|l| !l.trim().is_empty())
        .unwrap_or_default()
        .trim();
    if line.chars().count() <= max {
        return line.to_string();
    }
    let mut out: String = line.chars().take(max.saturating_sub(1)).collect();
    out.push('…');
    out
}

/// The branch a child was given, when the child's task names one. A review's task
/// carries `- branch: agent/P1` and nothing else on the wire does, so an absent marker
/// yields nothing rather than guessing a branch out of a sentence.
fn branch_of(text: &str) -> Option<&str> {
    text.lines().find_map(|line| {
        let rest = line
            .trim()
            .strip_prefix("- branch:")
            .or_else(|| line.trim().strip_prefix("branch:"))?;
        let branch = rest.trim();
        (!branch.is_empty()).then_some(branch)
    })
}

/// The word a tool's ending is filed under. The three the design names (`ok`, `failed`,
/// `not_run`) plus the four endings that are neither, each with its own word: a `denied`
/// call that reported `failed` would be a gate's decision recorded as the tool's fault.
fn outcome_word(outcome: &ToolOutcome) -> &'static str {
    match outcome {
        ToolOutcome::Ok => "ok",
        ToolOutcome::Abstained { .. } => "abstained",
        ToolOutcome::Failed { .. } => "failed",
        ToolOutcome::Denied { .. } => "denied",
        ToolOutcome::Timeout => "timeout",
        ToolOutcome::NotRun { .. } => "not_run",
        ToolOutcome::Backgrounded { .. } => "backgrounded",
    }
}

/// Which state a turn is in, from this head's point of view - the three words
/// `leticode_status` and `wait` are written against.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum Turn {
    /// No turn since this head attached, or the last one ended.
    #[default]
    Idle,
    Running,
    /// A turn ended in a failure. Terminal, like [`ViewTurnState::Failed`]: a head that
    /// kept drawing "running" after one is the defect that event exists for.
    Failed(String),
}

/// The tokens and the money of the last turn that reported them.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Meter {
    pub prompt_tokens: u64,
    pub cached_tokens: u64,
    pub predicted_tokens: u64,
    /// Micro-USD: `None` on a local server (free) and on a metered model nothing prices  -
    /// *unpriced* and *free* are different and only one of them is a number.
    pub cost_micros_usd: Option<u64>,
}

/// What the daemon said to one `/` line this head sent: the verb's own answer, kept
/// whole. The progress ring keeps one clamped line, and for a `/` reply that line is the
/// echo of the request rather than what it did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SlashSaid {
    /// The line as it was sent, without the `/` (`models deepseek`).
    pub line: String,
    /// The verb's answer, one line per line.
    pub said: String,
    /// Whether the verb acted or refused.
    pub ok: bool,
}

impl SlashSaid {
    /// Split the daemon's `detail` (`/<line>\n<the answer>`) into its two halves, with the verdict
    /// taken from the event's own code.
    pub fn of(detail: &str, ok: bool) -> SlashSaid {
        let (echo, said) = detail.split_once('\n').unwrap_or((detail, ""));
        SlashSaid {
            line: echo.trim().trim_start_matches('/').to_string(),
            said: said.trim().to_string(),
            ok,
        }
    }
}

/// Everything this head keeps about the session it is attached to. Deliberately not the
/// transcript: the bridge's question is *what do I tell the orchestrator* - the last
/// answer, what is being asked, what is planned.
#[derive(Debug, Default)]
pub struct State {
    pub session: String,
    /// The highest `seq` handled, which is what an `Ack` carries and what a resume would
    /// ask from.
    pub seq: u64,
    pub turn: Turn,
    pub turn_id: String,
    /// The last assistant message: the committed row when one landed, the live stream
    /// while a turn is talking.
    last_row: String,
    streaming: String,
    pub asks: Vec<Ask>,
    pub todos: Vec<TodoEntry>,
    pub meter: Meter,
    /// The rounds this head watched, summed: what the package cost so far. `meter` is
    /// one round, so reading it alone reports only the last round's price. Since attach, which for a package is the whole run.
    pub spent: Meter,
    /// How many rounds `spent` sums.
    pub rounds: u64,
    /// The last thing a provider limit did to this session, and how many such facts have landed -
    /// the shape `leticode_status` answers with, and the source of the channel push.
    pub limit: Option<LimitNews>,
    pub limits: u64,
    /// The verdict on the last ending: whether this prompt extended the one before it,
    /// which is what tells a slot that did not hold the history from a prompt of ours that
    /// diverged. `None` is a daemon older than the field.
    pub prefix_check: Option<PrefixCheck>,
    /// The dialect's `template_sha` on the last ending, so a template change reads as a different
    /// dialect rather than as an unexplained cache miss. Empty when the daemon did not say.
    pub dialect_template_sha: String,
    /// The newest assistant message that is a report. A model that reports and is then
    /// woken by its own background jobs says *nothing new in them* and stops, so a report
    /// read only from the last message was lost under it.
    pub last_report: Option<String>,
    /// The calls proposed and not yet finished, joined to their tool's name. Bounded, because a
    /// session's calls are many. Not turn bookkeeping - *is the turn still going* is the
    /// daemon's [`Activity`] now - this is only how an ask names the tool it is about.
    calls: std::collections::HashMap<String, String>,
    /// The children whose start this head has announced, by child session id: what an
    /// entry-per-fact fold needs to stay one line, since `opening`, `running` and a
    /// resync's snapshot are three sayings of one child.
    children: std::collections::HashSet<String>,
    /// Background jobs started and not yet settled, from the `Backgrounded` handle and the
    /// `JobSettled` that names it - `leticode_status`' own list, and nothing else: whether a job
    /// holds the work open is the daemon's [`Activity`] (`waiting_on`), not this set.
    pub jobs_open: std::collections::BTreeSet<String>,
    /// What each open job's cgroup holds, from the daemon's frame: `75 processes, 17.0 GiB now of a
    /// 32.0 GiB cap, 591 OOM kills`. Read by the daemon because a sandboxed seat cannot see host
    /// pids. Empty for an older daemon or a host with no cgroup.
    pub jobs_cgroup: std::collections::BTreeMap<String, String>,
    /// Seq of the newest job event folded: a job list stamped older than it is discarded.
    jobs_event_seq: u64,
    /// One `ListJobs` in flight at most, one more owed when an event lands meanwhile.
    jobs_in_flight: bool,
    jobs_again: bool,
    jobs_wanted: bool,
    /// Whether a `Jobs` frame has landed on THIS connection. A head that has just attached holds an
    /// empty list because it has not asked yet, not because the session has no job - and a row waiting
    /// on a handle read against that empty list reads as ready. Reset with the connection, set
    /// by the frame that answers `ListJobs`. Read by the seat's plan check, which must not read an
    /// absence in a list that was never fetched as an ending.
    pub(crate) jobs_seen: bool,
    /// What the DAEMON says this session is waiting on - `PROTOCOL_VERSION` 52. It
    /// replaced four guesses this head made from outside, each a model of the daemon's
    /// state built from events that do not carry it. Folded from `ActivityChanged`.
    pub activity: Activity,
    /// Whether a turn has ever run here, from the snapshot's own turn or from one this
    /// head watched. `wait` needs it to tell *a session between turns* from *a session that
    /// has never run one* - and only the first of those is a turn that ended.
    pub turned: bool,
    /// The compact progress `leticode_events` answers from.
    pub events: Ring,
    /// The rows the last `Peek { shape: Rows }` answered with, and the session they are
    /// rows OF. Kept apart because this head holds no transcript: the window is asked for
    /// when it is needed, and `items_dropped` says where it sits.
    pub peek: Option<(String, Snapshot)>,
    /// How many answers have landed, so a reader can tell a fresh one from the one it was
    /// already holding when it sent its own request.
    pub peeks: u64,
    /// A refused `Peek`, by the session it named - so the wait ends with the daemon's own
    /// sentence instead of timing out about an answer that arrived.
    pub peek_error: Option<(String, String)>,
    /// How the mode confirmations this head asked for ended, by the `client_request_id`
    /// they were asked with. Bounded by [`SETTLED_KEEP`].
    pub mode_settled: Vec<(String, ModeSettled)>,
    /// The mode confirmations this head asked for and has not heard back about: `stop` takes
    /// them back before closing, so a pending card never holds a stop up.
    pub mode_asks: Vec<String>,
    /// Request ids of `CloseSession` frames the daemon has acked as done.
    pub close_acks: Vec<String>,
    /// The daemon's word on the last few frames that carried a `client_request_id`, newest last
    /// and bounded by [`WORDS_KEEP`]. An answer's word is what `leticode_answer` reports.
    pub words: Vec<(String, Word)>,
    /// The asks that settled recently and are no longer open, newest last and bounded by
    /// [`SETTLED_ASKS_KEEP`]: a late answer to one is the daemon's to refuse, in its own words.
    pub settled_asks: Vec<SettledAsk>,
    /// `Some(reason)` when the daemon closed the connection; every later send says so
    /// rather than failing on a dead socket two frames later.
    pub closed: Option<String>,
    /// The goodbye the pump took that said this session is being HANDED OVER rather than ended: the
    /// build the daemon named. The collector takes it to sit the head back in the daemon that holds
    /// the session now; while one is outstanding the connection is down and the session is not over.
    pub handover: Option<String>,
    /// The link is down while the daemon that replaced the one this head sat in comes up. A send in
    /// this window is refused with that sentence rather than breaking on a socket that is gone, and
    /// a `wait` draws no conclusion from a last frame read off the old one.
    pub relinking: bool,
    /// How many handovers this head has survived: a head that relinked twice has seen two builds
    /// take the same session up.
    pub updates: u64,
    /// The handover survived and not yet reported to a waiter: the build the goodbye named. Taken by
    /// the first waiter that reports it, so one update is one line however many passes the watcher
    /// makes.
    pub pending_update: Option<String>,
    /// This connection ended because the SESSION ended - closed or archived - and not because the
    /// daemon failed to keep it. The holder of a session that finished is told it finished; a
    /// `failed:` line for one of these is a failure that did not happen.
    pub ends_session: bool,
    /// The daemon's boot failed, and this session will never run anything. A
    /// `Class::Failure` warning published before the hubs close and replayed to every head
    /// that attaches after. Quiet is not an answer when the reason for it is terminal.
    pub boot_failed: Option<String>,
    /// The daemon's answer to the last mutating frame, when it refused one. A refusal is a
    /// real answer (`already stopped`, a stale option) and is worth saying back.
    pub rejection: Option<String>,
    /// The last refusal that named the frame it refused, as `(client_request_id, reason)`. A
    /// `Rejected` carries the id of the request it answers, so a verb waiting on a card keys on
    /// that and not on the sentence: the daemon's refusal of a second identical ask is the same
    /// bytes as the first, and a comparison of words cannot tell one refusal from the one before.
    pub refused: Option<(String, String)>,
    /// The daemon's answer to the last `/` line this head sent, whole. See [`SlashSaid`].
    pub slash: Option<SlashSaid>,
    /// How many such answers have landed, so a caller can tell the one it is waiting for from
    /// the one it was already holding when it asked.
    pub slashes: u64,
    /// The daemon's sentence about a model switch asked for while a turn ran, with whether it was
    /// taken. `model_switch_pending` and `model_switch_not_applied` are the ONLY answer such a
    /// `/models <name> <when>` line gets: the round in flight applies it and sends no `slash` reply
    /// (`harness/hub_io::switch_asked`). The sentence names the target verbatim, which ties it to
    /// the line.
    pub switch_said: Option<(bool, String)>,
    /// How many such sentences have landed - the same baseline trick as [`State::slashes`].
    pub switch_says: u64,
    /// What answers this session's turns, as `/models` spells it: the model the last round was
    /// sent to. Empty until a turn has run under this head, which is *not known*, not *local*.
    pub model: String,
    /// The last time the provider itself was in trouble, as the daemon's typed event said it.
    pub last_trouble: Option<Trouble>,
    /// How many such events have landed since this head attached - `wait`'s baseline, so a wait is
    /// answered by the trouble it saw rather than by one that was already true.
    pub troubles: u64,
    /// The sentence for a daemon on another protocol number than this build, naming the older
    /// side and the restart command. `None` when they match. What [`State::skew_said`] answers
    /// for a NEWER daemon; an older one is said plainly, as the note it is.
    pub skew: Option<String>,
    /// The daemon's protocol number, from its `Hello`. Below `TURN_ENDED_SINCE` a round's
    /// `ends_turn` is the prompt's end, since that daemon sends no `TurnEnded`.
    pub daemon_protocol: Option<u32>,
    /// Lines from the daemon this build could not read. Skipped, never silent.
    pub unreadable: u64,
    /// This bridge itself asked the daemon to close this session (`leticode_stop`). The goodbye
    /// the daemon sends behind the ack is that close arriving, not a failure to report.
    pub stopped: bool,
    /// What holds the daemon's idle exit, from its settings row: `None` until a settings answer
    /// carried one. A daemon that never idles out sends no row.
    pub idle_exit: Option<String>,
    /// Settings answers folded, so a caller that asked can wait for the next one.
    settings_seen: u64,
}

impl State {
    /// A reading of one session with nothing in it, for a caller outside this module that must
    /// state a head's snapshot as a value - a seat's plan check, whose tests run without a daemon.
    pub fn of(session: impl Into<String>) -> State {
        State {
            session: session.into(),
            // A hand-stated reading is a WHOLE one: it says what it knows, and an absence in it is a
            // fact rather than a list not yet fetched. A caller that means "this head has not read the
            // job list yet" says so with [`Self::blind_to_jobs`].
            jobs_seen: true,
            ..State::default()
        }
    }

    /// This head has not read the session's job list yet - the state of a connection that has just
    /// attached, before the answer to `ListJobs` lands. An absence in `jobs_open` is then not an
    /// ending, and the plan check reads a row waiting on a job as still waiting.
    pub fn blind_to_jobs(mut self) -> State {
        self.jobs_seen = false;
        self
    }

    /// Whether a quiet reading of this head ends a `wait`. `armed` says the wait saw a turn, call,
    /// job or child when it parked; `since` is the ring's tail at that moment.
    ///
    /// The daemon's activity already names the session's jobs and children, so [`Self::jobs_open`]
    /// (the board's mirror) is not consulted: a head that never got a `Jobs` frame must still end.
    /// An armed wait ends only once a turn has ENDED since it parked: a settlement clears the
    /// activity before the turn it wakes lands, and answering then would hand back the turn that
    /// started the job (see [`Ring::turn_ended_since`]).
    pub(crate) fn quiet_ends_a_wait(&self, armed: bool, since: u64) -> bool {
        if !self.activity.is_quiet() {
            return false;
        }
        if armed && !self.events.turn_ended_since(since) {
            return false;
        }
        true
    }

    /// Whether this reading is whole enough to call an absence an ending. Frames this build
    /// skipped, or a daemon from a NEWER build that may send some, mean the facts held here may be
    /// missing - and a turn, child or job that is missing is not one that ended. A daemon from an
    /// OLDER build is whole: everything it sends, this build reads ([`Self::older_daemon`]).
    pub fn is_readable(&self) -> bool {
        self.unreadable_word().is_none()
    }

    /// Why it is not, as the clause the plan check prints - `None` when it is.
    pub fn unreadable_word(&self) -> Option<&'static str> {
        if self.unreadable > 0 {
            // Frames this build truly could not read, whatever build the daemon is on.
            Some("this bridge skipped frames it could not read from it")
        } else if self.older_daemon().is_some() {
            // The skew a deploy leaves behind: expected, and no gap in the reading.
            None
        } else if self.skew.is_some() {
            // A newer daemon: a frame this build does not know can arrive at any moment and be
            // the one that says a turn ended, so the reading is not trusted to be whole.
            Some(
                "its daemon is on another protocol number, so this bridge skipped frames it could not read",
            )
        } else {
            None
        }
    }

    /// The daemon's protocol number and this build's, when the daemon is from an OLDER build - the
    /// skew a deploy leaves behind until the session restarts. Everything an older daemon sends
    /// this build reads, so it is a note on a whole reading and never a gap in one. `None` for a
    /// daemon of this build or newer, and for a reading whose `Hello` named no number.
    pub fn older_daemon(&self) -> Option<(u32, u32)> {
        let daemon = self.daemon_protocol?;
        (daemon < letibot_sessionlog::protocol::PROTOCOL_VERSION)
            .then_some((daemon, letibot_sessionlog::protocol::PROTOCOL_VERSION))
    }

    /// What `leticode_status` answers under `protocol_skew`: `None` when the two builds match. A
    /// daemon from an older build is said plainly, because after a deploy that skew is expected
    /// and the reading is whole - the restart is the news, in the words the board's row uses too.
    /// A newer daemon keeps [`Self::skew`], whose skipped-frames half is what the caller needs.
    pub fn skew_said(&self) -> Option<String> {
        match self.older_daemon() {
            Some((daemon, here)) => Some(letibot_tools::builtins::todo::older_daemon_said(
                daemon, here,
            )),
            None => self.skew.clone(),
        }
    }
}

/// The word a provider trouble is filed under - this file's closed vocabulary, so a head that asks
/// *is the provider stuck* matches four words instead of the daemon's prose. A kind this build does
/// not know reads as `trouble`, and the raw kind stays in the entry's `code`.
fn trouble_word(kind: &str) -> &'static str {
    match kind {
        "rate_limit" => "rate_limit",
        "quota" => "quota",
        "timeout" => "timeout",
        "stall" => "stall",
        _ => "trouble",
    }
}

/// What a provider LIMIT did to this session: the fact the channel push reports and the status
/// row repeats - `limited until X`, `switched to Y`, `resumed`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LimitNews {
    /// `limited`, `switched`, `resumed`, or `ended` when the operator stopped a parked turn.
    pub kind: &'static str,
    /// What was limited, as `/models` spells it.
    pub model: String,
    /// When the limit lifts, Unix millis, when the provider named it.
    pub until_ms: Option<u64>,
    /// Where the daemon moved the session, when it moved it.
    pub switched_to: Option<String>,
    /// The daemon's own sentence, one line.
    pub said: String,
}

impl LimitNews {
    /// The channel line: `limited until 21:02:27 UTC`, `switched to deepseek/deepseek-flash`, or
    /// the daemon's own words for a resume.
    pub fn line(&self) -> String {
        match (self.kind, self.switched_to.as_deref()) {
            ("limited" | "switched", Some(to)) => {
                format!("{}{}, switched to {to}", self.words(), self.until())
            }
            ("limited", None) => format!("{}{}", self.words(), self.until()),
            (_, _) => self.said.clone(),
        }
    }

    fn words(&self) -> String {
        format!("{} limited", self.model)
    }

    /// ` until 21:02:27 UTC`, or nothing when the provider named no instant.
    fn until(&self) -> String {
        match self.until_ms {
            Some(at) => format!(" until {}", utc_clock(at)),
            None => String::new(),
        }
    }
}

/// `21:02:27 UTC` for Unix millis - the same words the daemon's own status row uses, so a person
/// reading the channel and the head is reading one fact.
pub fn utc_clock(ms: u64) -> String {
    let secs = ms / 1000;
    let (h, m, s) = ((secs / 3600) % 24, (secs / 60) % 60, secs % 60);
    format!("{h:02}:{m:02}:{s:02} UTC")
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Trouble {
    /// `rate_limit`, `quota`, `timeout`, `stall`, or a word this build does not know.
    pub kind: String,
    /// What answers the session, as `/models` spells it.
    pub model: String,
    /// The provider's own words, one line.
    pub detail: String,
    /// Unix millis the provider said its limit lifts, when it said.
    pub reset_ms: Option<u64>,
    /// How many of this kind in a row, this one counted.
    pub count: u32,
    /// Where the daemon's own fallback policy moved the session, when it did.
    pub switched_to: Option<String>,
}

/// The last limit fact this head folded, and how many have landed - the channel push's own
/// source, apart from `wait`, because a resumed session is quiet and a wait would answer with the
/// turn rather than with the limit that ended.
pub fn limit_news(head: &Head) -> (u64, Option<LimitNews>) {
    let g = head.shared.state.lock().unwrap_or_else(|e| e.into_inner());
    (g.limits, g.limit.clone())
}

impl Trouble {
    /// The shape `leticode_status` answers with: every field, and `null` where the daemon said nothing,
    /// so a caller can tell `absent` from a field it forgot to read.
    pub fn to_json(&self) -> Value {
        json!({
            "kind": self.kind,
            "model": self.model,
            "detail": self.detail,
            "reset_ms": self.reset_ms,
            "count": self.count,
            "switched_to": self.switched_to,
        })
    }
}

/// One child of this session, as one place or the other reports it - the `Subagent`
/// event, or the same child in a snapshot's `subagents`. Borrowed rather than cloned: the
/// fold is a projection of an event it is handed.
struct Child<'a> {
    id: &'a str,
    slug: &'a str,
    /// `opening`, `running`, `done` or `failed` - the daemon's own four words.
    state: &'a str,
    /// The subtask, whole, on every state.
    task: &'a str,
    /// The subtask's first line on the opening states, the answer's first line on a finish.
    prompt: &'a str,
    /// The child's answer's first line, on a normal finish and nowhere else.
    answer: Option<&'a str>,
}

impl State {
    /// The last assistant message, as a person would read it: without tool-call markup a
    /// server echoed as text, whole or an opener still arriving.
    pub fn last_message(&self) -> &str {
        let text = if self.turn == Turn::Running && !self.streaming.is_empty() {
            &self.streaming
        } else {
            &self.last_row
        };
        letibot_transcript::call_markup::strip(text)
    }

    /// Whether the work is waiting on a job or a child of its own - the daemon's own
    /// answer ([`Activity`]), which replaced a guess built here from an unfinished todo row
    /// and a `wake_due` flag. Kept so a reader of `leticode_status` asks what it always did.
    pub fn waiting_on_jobs(&self) -> bool {
        self.activity
            .waiting_on()
            .iter()
            .any(|w| matches!(w, Waiting::Job(_) | Waiting::Child(_)))
    }

    /// The words a person reads for what this session waits on - `["job j8032", "monitor
    /// ci"]`, empty for a quiet session.
    pub fn waiting_on(&self) -> Vec<String> {
        self.activity.waiting_labels()
    }

    /// What the last ending measured, as the keys `leticode_status` answers with. Defined here
    /// rather than spelled in the status answer, so a caller and a test read one pair of names.
    /// `null` and an empty string are a daemon older than the fields, which measured nothing.
    pub fn measured_keys(&self) -> Vec<(&'static str, Value)> {
        vec![
            (
                "prefix_check",
                serde_json::to_value(&self.prefix_check).unwrap_or(Value::Null),
            ),
            (
                "dialect_template_sha",
                json!(self.dialect_template_sha.as_str()),
            ),
        ]
    }

    /// The word `leticode_status` answers with. `asking` wins over `running` because a turn
    /// blocked on a card is a turn whose next step is a person's. `running` is read from the
    /// daemon's activity and, for a daemon older than 52, from the round-level turn.
    pub fn word(&self) -> &'static str {
        if !self.asks.is_empty() {
            "asking"
        } else if self.boot_failed.is_some() || matches!(self.turn, Turn::Failed(_)) {
            // A daemon whose boot failed is `failed`, not `idle`: the session has no
            // turn and will never start one, so `idle` is a word for a session that is between
            // turns and this one is not.
            "failed"
        } else if self.turn == Turn::Running
            || self
                .activity
                .waiting_on()
                .iter()
                .any(|w| matches!(w, Waiting::Turn | Waiting::Calls))
        {
            "running"
        } else {
            "idle"
        }
    }

    /// Whether a `ListJobs` should go out now. Folding only marks it wanted.
    fn take_jobs_ask(&mut self) -> bool {
        if !std::mem::take(&mut self.jobs_wanted) {
            return false;
        }
        if self.jobs_in_flight {
            self.jobs_again = true;
            return false;
        }
        self.jobs_in_flight = true;
        true
    }

    fn end_turn(&mut self) {
        self.turn = Turn::Idle;
        self.events.push(Entry::of("turn", "ended"));
    }

    /// Keep the daemon's word on one frame, by the id the frame was sent under, newest last.
    fn heard(&mut self, on: String, word: Word) {
        // Bounded: every ack lands here, and a caller reads its own within one round trip.
        if self.words.len() >= WORDS_KEEP {
            self.words.remove(0);
        }
        self.words.push((on, word));
    }

    /// Fold one server frame in. Returns the `seq` to acknowledge, when the frame was an
    /// event with one.
    fn fold(&mut self, frame: ServerFrame) {
        match frame {
            ServerFrame::Hello {
                session_id,
                snapshot,
                protocol_version,
                ..
            } => {
                self.skew = letibot_sessionlog::protocol_skew(
                    protocol_version,
                    letibot_sessionlog::protocol::PROTOCOL_VERSION,
                )
                .map(|s| {
                    format!("{s} Run `letibot --stop` in the daemon's folder, then start again.")
                });
                self.daemon_protocol = Some(protocol_version);
                self.session = session_id;
                if let Some(snap) = snapshot {
                    self.seed(&snap);
                }
            }
            ServerFrame::Event(env) => {
                self.seq = self.seq.max(env.seq);
                // The daemon owns the job table: a job event only says it changed, so the list
                // is asked for again and never patched here.
                if matches!(
                    env.event,
                    SessionEvent::ToolFinished {
                        outcome: ToolOutcome::Backgrounded { .. },
                        ..
                    } | SessionEvent::JobSettled { .. }
                ) {
                    self.jobs_event_seq = self.jobs_event_seq.max(env.seq);
                    self.jobs_wanted = true;
                }
                self.event(env);
            }
            ServerFrame::Resync { snapshot, .. } => {
                // The daemon demoted this head - it fell too far behind, and its own doc is
                // explicit that this is a normal answer. The frame carries a fresh snapshot,
                // so nothing is stale after it.
                self.seed(&snapshot);
            }
            ServerFrame::Todos { todos, .. } => self.todos = todos,
            ServerFrame::Jobs { jobs, seq, .. } => {
                self.jobs_in_flight = false;
                // Built before a job event this head already saw (0 is a daemon that does not
                // stamp): drop it and ask again rather than show a list the event outdates.
                if seq != 0 && seq < self.jobs_event_seq {
                    self.jobs_again = false;
                    self.jobs_wanted = true;
                    return;
                }
                if std::mem::take(&mut self.jobs_again) {
                    self.jobs_wanted = true;
                }
                // One pass: a running job is open, and a running job whose cgroup has something to
                // say carries it. `jobs` moves once, so both are built here rather than twice.
                let (open, cgroups) = jobs.into_iter().filter(|j| j.running).fold(
                    (
                        std::collections::BTreeSet::new(),
                        std::collections::BTreeMap::new(),
                    ),
                    |(mut open, mut cg), j| {
                        if !j.cgroup.is_empty() {
                            cg.insert(j.id.clone(), j.cgroup);
                        }
                        open.insert(j.id);
                        (open, cg)
                    },
                );
                self.jobs_open = open;
                self.jobs_cgroup = cgroups;
                // The list is in hand: from here an absence in it is a job that ended, and until here
                // it is only a question not yet answered.
                self.jobs_seen = true;
            }
            ServerFrame::Rejected {
                client_request_id,
                reason,
                ..
            } => {
                // A refused `Peek` has to wake the reader waiting for rows: the answer is a
                // `Rejected` keyed `peek:<session>`, the only correlation that frame has. Without
                // this the peek would sit out the patience and report a timeout.
                if let Some(on) = client_request_id.strip_prefix("peek:") {
                    self.peek_error = Some((on.to_string(), reason.clone()));
                }
                self.mode_asks.retain(|a| a != &client_request_id);
                self.rejection = Some(reason.clone());
                self.refused = Some((client_request_id.clone(), reason.clone()));
                self.heard(client_request_id, Word::Refused(reason));
            }
            // The rows `leticode_transcript` asked for. Kept together with the session it
            // names, because a reader waiting on it must be sure it is not somebody else's
            // read.
            ServerFrame::Peeked {
                session_id,
                snapshot: Some(snap),
                ..
            } => {
                self.peek = Some((session_id, *snap));
                self.peeks += 1;
            }
            // How a mode confirmation ended (`PROTOCOL_VERSION` 54) - the answer to
            // `leticode_mode`'s ask, from a person's head or from nobody at all.
            ServerFrame::ModeSettled {
                client_request_id,
                name,
                applied,
                answer,
                said,
                ..
            } => {
                self.mode_asks.retain(|a| a != &client_request_id);
                if !client_request_id.is_empty() {
                    // Bounded: a session that has been asked a dozen times is a dozen answers a
                    // caller has already collected, and a head lives for the package.
                    if self.mode_settled.len() >= SETTLED_KEEP {
                        self.mode_settled.remove(0);
                    }
                    self.mode_settled.push((
                        client_request_id,
                        ModeSettled {
                            name,
                            applied,
                            answer,
                            said,
                        },
                    ));
                }
            }
            ServerFrame::Accepted {
                client_request_id,
                note,
                ..
            } => {
                if note == letibot_sessionlog::protocol::NOTE_SESSION_CLOSED {
                    self.close_acks.push(client_request_id.clone());
                }
                self.heard(client_request_id, Word::Accepted(note));
            }
            ServerFrame::Settings { rows } => {
                // The `model` row moves when a switch applies, before the next turn starts.
                if let Some(m) = rows
                    .iter()
                    .find(|r| r.key == letibot_sessionlog::protocol::MODEL_KEY)
                    .filter(|r| !r.value.is_empty())
                {
                    self.model = m.value.clone();
                }
                self.idle_exit = rows
                    .into_iter()
                    .find(|r| r.key == letibot_sessionlog::registry::IDLE_EXIT_KEY)
                    .map(|r| r.value);
                self.settings_seen += 1;
            }
            ServerFrame::Bye { reason } => {
                // WHICH goodbye this is decides everything the head does next. A handover is the
                // session surviving its daemon: the connection ends, the session does not, and the
                // collector sits back in. A session that closed or was archived ended by design,
                // which is not the daemon failing it. Only the rest is the death `closed` has
                // always meant - and a socket that died with no goodbye at all stays that, because
                // a head may not invent a handover that was not said.
                match bye::handover(&reason) {
                    Some(h) => self.handover = Some(h),
                    None => {
                        self.ends_session = bye::ends_the_session(&reason);
                        self.closed = Some(reason);
                    }
                }
            }
            _ => {}
        }
    }

    /// A snapshot is what a head that attaches late is handed: rows, the turn in flight,
    /// and the cards still open. Everything it carries replaces what this head held, which
    /// is what makes a `Switch` or a resync land correctly.
    fn seed(&mut self, snap: &Snapshot) {
        self.seq = self.seq.max(snap.seq);
        // A snapshot does not carry the job list, so a freshly attached or resynced head must ask,
        // or a board row waiting on an older job would read it as ended. The reading stays blind
        // until the answer lands, so a resynced head never asserts the list it just threw away.
        self.jobs_wanted = true;
        self.jobs_seen = false;
        // What the session is waiting on, as the daemon last said it. Seeded before the turn
        // because it is the finer fact: the snapshot's turn state is round-level, and a head that
        // attached between two rounds would read `idle` from it while a call is still running.
        self.activity = snap.activity.clone();
        self.turn = match &snap.turn {
            None => Turn::Idle,
            Some(t) => match &t.state {
                ViewTurnState::Running => Turn::Running,
                ViewTurnState::Interrupted { .. } | ViewTurnState::Parked { .. } => Turn::Idle,
                // The round ended and its calls are running: the turn is not over. The activity's
                // own `Calls` says the same thing; this keeps `leticode_status.state` right against
                // a daemon too old to send one.
                ViewTurnState::Finished { .. }
                    if !t
                        .calls
                        .iter()
                        .all(|c| matches!(c.state, CallState::Finished { .. })) =>
                {
                    Turn::Running
                }
                // A round the prompt goes on after.
                ViewTurnState::Finished {
                    ends_turn: false, ..
                } => Turn::Running,
                ViewTurnState::Finished { .. } => Turn::Idle,
                ViewTurnState::Failed { error, .. } => Turn::Failed(error.clone()),
            },
        };
        self.turn_id = snap
            .turn
            .as_ref()
            .map(|t| t.turn_id.clone())
            .unwrap_or_default();
        // What answers this session, as the daemon last sent a round there. A head that attaches
        // between turns has no `TurnStarted` to read it from, and `leticode_status.model` would be
        // empty on exactly the session an orchestrator picks up cold.
        if let Some(t) = &snap.turn
            && !t.model.is_empty()
        {
            self.model = t.model.clone();
        }
        // The live turn's text is the newest assistant words there are; a session with no
        // turn in flight falls back to its last committed answer row.
        self.streaming = snap
            .turn
            .as_ref()
            .map(|t| t.text.clone())
            .unwrap_or_default();
        self.last_row = last_assistant(&snap.items).unwrap_or_default();
        self.last_report = snap.items.iter().rev().find_map(|i| match i.item.as_ref() {
            Some(TranscriptItem::Assistant { text, .. })
                if crate::report::parse(text).is_some() =>
            {
                Some(text.clone())
            }
            _ => None,
        });
        // A snapshot with a turn in it, or with words a turn produced, is a session that
        // has run one. This is what `wait` must not mistake for *no turn yet*.
        if snap.turn.is_some() || !self.last_row.is_empty() {
            self.turned = true;
        }
        let session = self.session.clone();
        self.asks = snap
            .open_decisions
            .iter()
            .filter(|d| !a_siblings_card(&session, &d.req_id, d.subagent.is_some()))
            .map(Ask::from_open)
            .collect();
        self.asks.retain(|a| !a.req_id.is_empty());
        // And the ones that already settled, so a late answer to one is the daemon's to refuse
        // rather than *no such ask*: the newest the head keeps, oldest first like the snapshot.
        self.settled_asks = snap
            .settled_decisions
            .iter()
            .rev()
            .take(SETTLED_ASKS_KEEP)
            .rev()
            .map(|d| SettledAsk {
                req_id: d.req_id.clone(),
                kind: d.kind.clone(),
            })
            .collect();
        // The children, as the parent's own view last reported them: a head that attaches
        // mid-review has seen no `Subagent` event, and a child already finished before this head
        // existed is history, not progress.
        for child in &snap.subagents {
            self.child(
                Child {
                    id: &child.session_id,
                    slug: &child.slug,
                    state: &child.state,
                    task: &child.task,
                    prompt: &child.prompt,
                    answer: child.answer.as_deref(),
                },
                true,
            );
        }
    }

    /// One line about a child of this session - its branch and how it ended - from the `Subagent`
    /// event or a snapshot. `from_snapshot` keeps a head from announcing a child that finished
    /// before it attached as news.
    fn child(&mut self, child: Child<'_>, from_snapshot: bool) {
        let name = if child.slug.is_empty() {
            child.id
        } else {
            child.slug
        };
        let branch = branch_of(child.task).or_else(|| {
            // An older daemon's `task` is empty and its `prompt` still carries the words; on a
            // finish that field is the answer's first line, where no placement line exists.
            branch_of(child.prompt)
        });
        match child.state {
            "opening" | "running" => {
                if !self.children.insert(child.id.to_string()) {
                    return;
                }
                let said = match branch {
                    Some(branch) => branch.to_string(),
                    None => one_line(child.task, LINE),
                };
                self.events.push(
                    Entry::of("subagent", "started")
                        .named(name)
                        .saying(one_line(&said, LINE)),
                );
            }
            "done" | "failed" => {
                let known = self.children.remove(child.id);
                if from_snapshot && !known {
                    return;
                }
                // The verdict is the child's own last words: its answer's first line on a
                // normal finish, and - a child that FAILED carries no answer - what it was
                // asked, because the ending has to say which child died.
                let said = child.answer.unwrap_or_default().trim();
                let said = if said.is_empty() { child.prompt } else { said };
                let line = match branch {
                    Some(branch) if !said.trim().is_empty() => format!("{branch} — {said}"),
                    Some(branch) => branch.to_string(),
                    None => said.to_string(),
                };
                let word = if child.state == "done" {
                    "ended"
                } else {
                    "failed"
                };
                self.events.push(
                    Entry::of("subagent", word)
                        .named(name)
                        .saying(one_line(&line, LINE)),
                );
            }
            // A state this build has no word for is not an ending and not a start; the
            // snapshot's own list is what a caller reads for the full picture.
            _ => {}
        }
    }

    fn event(&mut self, env: Envelope) {
        match env.event {
            SessionEvent::TurnStarted { turn_id, model, .. } => {
                self.turn = Turn::Running;
                self.turned = true;
                self.turn_id = turn_id;
                // The model this round was actually sent to, which is the only evidence a head has
                // about where the session's turns go: `leticode_status` answers it.
                if !model.is_empty() {
                    self.model = model;
                }
                self.streaming.clear();
                self.events.push(Entry::of("turn", "started"));
            }
            SessionEvent::Delta { target, text, .. } => {
                if target == DeltaTarget::Text {
                    self.streaming.push_str(&text);
                }
            }
            SessionEvent::TurnFinished {
                usage,
                ends_turn,
                prefix_check,
                dialect_template_sha,
                ..
            } => {
                // The metrics are per ROUND. The prompt's end is `TurnEnded`; only a daemon too
                // old to send it ends the prompt on `ends_turn`.
                if ends_turn
                    && self
                        .daemon_protocol
                        .is_none_or(|p| p < letibot_sessionlog::TURN_ENDED_SINCE)
                {
                    self.end_turn();
                }
                self.turned = true;
                // The ending's own record of what the engine measured. `leticode_status` answers
                // both, and neither is derived here: a check this head recomputed could disagree
                // with the one the turn was actually judged by.
                self.prefix_check = prefix_check;
                self.dialect_template_sha = dialect_template_sha;
                if !self.streaming.is_empty() {
                    self.last_row = std::mem::take(&mut self.streaming);
                }
                self.meter = Meter {
                    prompt_tokens: usage.prompt_tokens,
                    cached_tokens: usage.cached_tokens,
                    predicted_tokens: usage.predicted_tokens,
                    cost_micros_usd: usage.cost_micros_usd,
                };
                self.rounds += 1;
                self.spent.prompt_tokens += usage.prompt_tokens;
                self.spent.cached_tokens += usage.cached_tokens;
                self.spent.predicted_tokens += usage.predicted_tokens;
                // Unpriced stays unpriced until a priced round arrives; a priced round
                // never turns a sum back into `None`.
                if let Some(c) = usage.cost_micros_usd {
                    *self.spent.cost_micros_usd.get_or_insert(0) += c;
                }
            }
            SessionEvent::TurnEnded { .. } => self.end_turn(),
            SessionEvent::TurnInterrupted { reason, .. } => {
                // An interrupted turn is over, whatever its calls were left as.
                self.turn = Turn::Idle;
                self.turned = true;
                if !self.streaming.is_empty() {
                    self.last_row = std::mem::take(&mut self.streaming);
                }
                self.events
                    .push(Entry::of("turn", "interrupted").saying(one_line(&reason, LINE)));
            }
            SessionEvent::TurnFailed { error, .. } => {
                self.turn = Turn::Failed(error.clone());
                self.turned = true;
                self.streaming.clear();
                self.events.push(
                    Entry::of("failure", "failed")
                        .coded("turn_failed")
                        .saying(one_line(&error, LINE)),
                );
            }
            // The body rides its announcement when it fits and arrives as `TranscriptContent`
            // when it does not, so a committed row is read from whichever event carries it.
            SessionEvent::TranscriptContent { item, .. }
            | SessionEvent::TranscriptAppended {
                item: Some(item), ..
            } => {
                if let TranscriptItem::Assistant { text, .. } = item.as_ref()
                    && !text.trim().is_empty()
                {
                    self.last_row = text.clone();
                    if crate::report::parse(text).is_some() {
                        self.last_report = Some(text.clone());
                    }
                    // The committed row, and not the stream. A turn's deltas build the
                    // same words the row then carries; an entry per `TurnFinished` would say
                    // them a second time, and one per delta would be a transcript.
                    self.events
                        .push(Entry::of("message", "").saying(one_line(text, MESSAGE_LINE)));
                }
            }
            SessionEvent::ToolCallProposed {
                call_id,
                name,
                target,
                ..
            } => {
                // One entry per call, from the proposal. `ToolStarted` names the same
                // call again with no argument, so folding both would draw every call twice
                // and the second line would be the less useful of the two.
                self.events.push(
                    Entry::of("tool", "proposed")
                        .named(name.clone())
                        .saying(one_line(&target, LINE)),
                );
                self.calls.insert(call_id, name);
                // A session that runs a thousand calls must not grow a map for ever; the
                // asks that are open are the only ones anything looks a name up for.
                if self.calls.len() > 256 {
                    self.calls.clear();
                }
            }
            SessionEvent::ToolFinished {
                call_id, outcome, ..
            } => {
                let tool = self.calls.get(&call_id).cloned().unwrap_or_default();
                // A backgrounded call is the job STARTING: there is no `JobStarted` on
                // the wire, and the handle only exists here and on `JobSettled`.
                if let ToolOutcome::Backgrounded {
                    handle, ran_for_ms, ..
                } = &outcome
                {
                    self.events.push(
                        Entry::of("job", "started")
                            .named(handle.clone())
                            .lasting(*ran_for_ms),
                    );
                } else {
                    let text = match &outcome {
                        ToolOutcome::Abstained { reason }
                        | ToolOutcome::Failed { reason }
                        | ToolOutcome::NotRun { why: reason } => one_line(reason, LINE),
                        ToolOutcome::Denied { req_id } => {
                            one_line(&format!("denied: {req_id}"), LINE)
                        }
                        _ => String::new(),
                    };
                    self.events.push(
                        Entry::of("result", outcome_word(&outcome))
                            .named(tool)
                            .saying(text),
                    );
                }
            }
            SessionEvent::JobSettled {
                job,
                state,
                elapsed_ms,
                ..
            } => {
                // Whether this settlement holds the work open is the daemon's - it publishes
                // `Delivery` the moment the result is queued, and `Job(j)` only while the job is
                // one the plan waits on. This head keeps the list a reader sees and nothing else.
                self.events.push(
                    Entry::of("job", "ended")
                        .named(job)
                        .saying(one_line(&state, LINE))
                        .lasting(elapsed_ms),
                );
            }
            // What the session is waiting on (`PROTOCOL_VERSION` 52) - the whole of the
            // replacement for the four guesses `State`'s `activity` doc names. It is read, never
            // derived: nothing here compares a job against a todo row or times a quiet turn.
            SessionEvent::ActivityChanged { activity } => {
                if activity != self.activity {
                    self.activity = activity.clone();
                    self.events
                        .push(Entry::of("activity", "").saying(one_line(&activity.line(), LINE)));
                }
            }
            SessionEvent::Warning { code, detail, .. } => {
                // A boot that failed is terminal for the whole session, not one turn: no
                // turn can start on a daemon whose session never opened. Recorded so `wait`
                // can answer with it instead of timing out.
                if code == "daemon_start_failed" {
                    self.boot_failed = Some(detail.clone());
                }
                // A `/` verb's reply, kept whole. The ring below keeps one clamped line of it,
                // and for a reply that line is the echo, so a caller that asked a question
                // (`set_model`) would have the request and not the answer.
                if let Some(ok) = letibot_sessionlog::slash_verdict(&code) {
                    self.slash = Some(SlashSaid::of(&detail, ok));
                    self.slashes += 1;
                }
                // A switch the round in flight read for a later moment is answered HERE, in the
                // pending line's own words, and by no `slash` reply at all. See [`State::switch_said`].
                if let Some(ok) = switch_verdict(&code) {
                    self.switch_said = Some((ok, detail.clone()));
                    self.switch_says += 1;
                }
                // The daemon's own answer to a limit is news of its own: the channel push reports
                // `resumed`. A park is not counted here: its `ProviderTrouble` carries the instant
                // and is the one report of it.
                if matches!(
                    code.as_str(),
                    "limit_resumed"
                        | "limit_returned"
                        | "limit_park_interrupted"
                        | "limit_unparked"
                        | "limit_cleared_early"
                ) {
                    self.limit = Some(LimitNews {
                        kind: match code.as_str() {
                            "limit_park_interrupted" => "ended",
                            _ => "resumed",
                        },
                        model: self.model.clone(),
                        until_ms: None,
                        switched_to: None,
                        said: one_line(&detail, LINE),
                    });
                    self.limits += 1;
                }
                self.events.push(
                    Entry::of("warning", "")
                        .coded(code)
                        .saying(one_line(&detail, LINE)),
                );
            }
            // The provider itself, typed. A warning is a sentence and stays one; this is the
            // same fact in the shape an automation branches on, and the last one is what
            // `leticode_status` answers with.
            SessionEvent::ProviderTrouble {
                kind,
                model,
                detail,
                reset_ms,
                count,
                switched_to,
            } => {
                if !model.is_empty() {
                    self.model = model.clone();
                }
                let mut entry = Entry::of("provider", trouble_word(&kind))
                    .named(model.clone())
                    .saying(one_line(&detail, LINE))
                    .coded(kind.clone());
                if let Some(at) = reset_ms {
                    entry = entry.lifting_at(at);
                    // A limit with an instant on it is the channel's own event, and it is not a
                    // failure: the session acts again at that time, or has already moved.
                    self.limit = Some(LimitNews {
                        kind: if switched_to.is_some() {
                            "switched"
                        } else {
                            "limited"
                        },
                        model: model.clone(),
                        until_ms: Some(at),
                        switched_to: switched_to.clone(),
                        said: one_line(&detail, LINE),
                    });
                    self.limits += 1;
                }
                self.events.push(entry);
                // Where the daemon's own policy moved the session, said as one more line: a caller
                // that reacts to a quota by switching would otherwise be blind to it having happened.
                if let Some(to) = &switched_to {
                    self.events.push(
                        Entry::of("model", "switched")
                            .named(to.clone())
                            .coded(kind.clone()),
                    );
                }
                self.last_trouble = Some(Trouble {
                    kind,
                    model,
                    detail,
                    reset_ms,
                    count,
                    switched_to,
                });
                self.troubles += 1;
            }
            // A sibling session's card, relayed to a person's head on this session: not this
            // session's ask, so nothing here lists it, pushes it or answers it.
            SessionEvent::DecisionRequested {
                ref req_id,
                ref subagent,
                ..
            } if a_siblings_card(&self.session, req_id, subagent.is_some()) => {}
            SessionEvent::DecisionRequested {
                req_id,
                kind,
                call_id,
                access,
                summary,
                target,
                options,
                options_note,
                choices,
                deadline,
                subagent,
                ..
            } => {
                let tool = call_id
                    .as_ref()
                    .and_then(|id| self.calls.get(id))
                    .cloned()
                    .unwrap_or_default();
                // The command, path or URL is the one thing being decided about, so it is
                // what the entry says; a card whose target is empty (a `web_search`, a
                // question) falls back to the sentence the gate wrote.
                let said = if target.trim().is_empty() {
                    &summary
                } else {
                    &target
                };
                self.events.push(
                    Entry::of("ask", "opened")
                        .named(req_id.clone())
                        .coded(kind.clone())
                        .saying(one_line(said, LINE)),
                );
                self.asks.retain(|a| a.req_id != req_id);
                self.asks.push(Ask {
                    req_id,
                    kind,
                    call_id,
                    tool,
                    summary,
                    target,
                    access,
                    options: options
                        .iter()
                        .map(|o| AskOption {
                            option_id: o.option_id.clone(),
                            label: o.label.clone(),
                            kind: option_kind(o.kind),
                        })
                        .collect(),
                    options_note: options_note.clone(),
                    choices,
                    deadline,
                    from: subagent.map(|s| s.handle),
                });
            }
            SessionEvent::DecisionAnswered {
                req_id,
                outcome,
                by,
                ..
            } => {
                let said = match &outcome {
                    letibot_sessionlog::event::DecisionOutcome::Selected { option_id } => {
                        option_id.clone()
                    }
                    letibot_sessionlog::event::DecisionOutcome::Cancelled => "cancelled".into(),
                    letibot_sessionlog::event::DecisionOutcome::TimedOut => "timed out".into(),
                };
                self.events.push(
                    Entry::of("ask", "answered")
                        .named(req_id.clone())
                        .coded(by.kind.clone())
                        .saying(one_line(&said, LINE)),
                );
                // Still known by id once it is off the open list: a late answer to it is the
                // daemon's to refuse, and the daemon needs the id to say in what words.
                if let Some(a) = self.asks.iter().find(|a| a.req_id == req_id) {
                    if self.settled_asks.len() >= SETTLED_ASKS_KEEP {
                        self.settled_asks.remove(0);
                    }
                    self.settled_asks.push(SettledAsk {
                        req_id: req_id.clone(),
                        kind: a.kind.clone(),
                    });
                }
                self.asks.retain(|a| a.req_id != req_id);
            }
            SessionEvent::TodosUpdated { todos } => self.todos = todos,
            // A reviewer's start and end, on the parent's own hub - the one thing a head
            // attached to a session that spawns children is told about them, and the reason
            // `leticode_events` on the review queue can say *who is reviewing what* at all.
            SessionEvent::Subagent {
                subagent_id,
                state,
                prompt,
                role: _,
                task,
                model: _,
                answer,
                slug,
            } => self.child(
                Child {
                    id: &subagent_id,
                    slug: &slug,
                    state: &state,
                    task: &task,
                    prompt: &prompt,
                    answer: answer.as_deref(),
                },
                false,
            ),
            _ => {}
        }
    }
}

/// The last assistant row's text in a snapshot - newest first, and an empty row (a call
/// with no prose) is skipped rather than counted as the last thing said.
fn last_assistant(items: &[SnapshotItem]) -> Option<String> {
    items.iter().rev().find_map(|i| match i.item.as_ref() {
        Some(TranscriptItem::Assistant { text, .. }) if !text.trim().is_empty() => {
            Some(text.clone())
        }
        _ => None,
    })
}

/// A question's answer from the bridge's words: a choice by its exact text or its
/// 1-based number, `free:<words>` for a typed reply, `abstain` for the deliberate no-answer.
/// A note qualifies a choice and is refused on its own, as the daemon refuses it.
fn question_answer(
    option: &str,
    note: Option<&str>,
    choices: &[String],
) -> Result<letibot_sessionlog::question::QuestionAnswer, String> {
    use letibot_sessionlog::question::QuestionAnswer;
    let note = note
        .map(str::trim)
        .filter(|n| !n.is_empty())
        .map(str::to_string);
    if option == "abstain" {
        return Ok(QuestionAnswer {
            abstain: true,
            ..QuestionAnswer::default()
        });
    }
    if let Some(words) = option.strip_prefix("free:") {
        return Ok(QuestionAnswer {
            free: Some(words.trim().to_string()),
            ..QuestionAnswer::default()
        });
    }
    let index = choices
        .iter()
        .position(|c| c == option)
        .or_else(|| {
            option
                .parse::<usize>()
                .ok()
                .filter(|n| *n >= 1 && *n <= choices.len())
                .map(|n| n - 1)
        })
        .ok_or_else(|| {
            let listed: Vec<String> = choices
                .iter()
                .enumerate()
                .map(|(i, c)| format!("{}. {c}", i + 1))
                .collect();
            format!(
                "`{option}` is not one of the question's choices; it offers {} — or answer \
                 `free:<words>`, or `abstain`",
                listed.join("; ")
            )
        })?;
    Ok(QuestionAnswer {
        option: Some(index),
        note,
        ..QuestionAnswer::default()
    })
}

/// Whether a card on this session's hub is a sibling session's, relayed by the daemon to a person's
/// head here. Its id names the asker (`adj-<session>-`, `q-<session>-`); a subagent's or a queue
/// session's card carries `subagent` and is this session's to answer.
fn a_siblings_card(session: &str, req_id: &str, subagent: bool) -> bool {
    if subagent || session.is_empty() {
        return false;
    }
    let rest = req_id
        .strip_prefix("adj-")
        .or_else(|| req_id.strip_prefix("q-"));
    match rest.and_then(|r| r.rsplit_once('-')) {
        Some((asker, n)) => {
            !asker.is_empty()
                && !n.is_empty()
                && n.bytes().all(|b| b.is_ascii_digit())
                && asker != session
        }
        None => false,
    }
}

/// What a wait on ONE open card ([`Head::wait_card`]) learned.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CardSettled {
    /// The card is no longer open: somebody answered it, it expired, or the session withdrew it.
    Settled,
    /// The caller's deadline passed with the card still open.
    Open,
    /// The connection ended: nothing more will ever be said about this card on it. The words are
    /// the daemon's.
    Gone(String),
}

/// What a caller waiting on a session learns.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Attention {
    /// The turn is over. The words are the last assistant message, as it stands.
    TurnEnded { message: String },
    /// The session is stopped on a card and every further step waits for an answer. Boxed
    /// because a card is a whole `DecisionRequested`, and every wake-up that is not a card
    /// would otherwise pay for the size of the one that is.
    Ask(Box<Ask>),
    /// The turn ended in a failure.
    Failed { why: String },
    /// The provider itself is stuck: a rate limit, quota, timeout or stall, as the daemon typed
    /// it. Boxed for [`Attention::Ask`]'s reason. A caller that must wait out a limit reads `reset_ms`.
    Trouble(Box<Trouble>),
    /// The daemon was replaced under this session and this head is sitting in the one that took it
    /// over - the build, when the goodbye named one. Not an ending and not a failure: the session
    /// kept its id, its rows and its place, and the holder is told one line about the build.
    Updated { build: Option<String> },
    /// The session itself ended - closed, or archived out of sight - and the daemon said so with its
    /// own goodbye. Nothing failed, which is the difference between this and [`Attention::Failed`]:
    /// one line a holder can ignore, and one it cannot.
    Closed { reason: String },
    /// The caller's deadline passed with nothing to report.
    Timeout,
}

struct Shared {
    state: Mutex<State>,
    bell: Condvar,
    /// A copy of every event, for a caller that reads the stream itself (the browser bridge).
    tap: Mutex<Option<std::sync::mpsc::Sender<Envelope>>>,
    /// Run once when the connection ends. Taken under this lock after `closed` is set, so a hook
    /// set concurrently either is taken here or sees `closed` and runs itself.
    on_closed: Mutex<Option<Box<dyn FnOnce() + Send>>>,
    /// How many times a `wait` has looked at the state: the instrument a spin shows up on.
    wakes: AtomicU64,
}

/// One attached head, and the session it holds.
pub struct Head {
    pub session: String,
    pub worktree: PathBuf,
    pub socket: PathBuf,
    /// This head is watching and will not touch the session: it never sends a
    /// prompt, never answers a card and never interrupts. Declared as `can_decide: false`,
    /// because the one thing a head must not do to another session is act on it.
    pub watch_only: bool,
    /// Where this session's tools run, from the daemon's own record at attach
    /// ([`crate::daemon::Daemon::placement`]): `host`, `host:NAME`, or `None` when nothing
    /// readable was recorded. Held, not looked up per answer.
    pub placement: Option<Placement>,
    shared: Arc<Shared>,
    /// Shared with the collecting thread because an `Ack` is a client frame: a head that
    /// acked from a second borrow of the socket would be two writers on one stream.
    client: Arc<Mutex<HeadClient>>,
    /// The handle this head's prompts are sent under, so the daemon stores them as that agent's
    /// lines. `None` for the browser bridge, whose prompts are the operator's.
    speaks_as: Option<String>,
}

impl Head {
    /// Attach as a head and start collecting. `since_seq = 0` asks for the whole
    /// snapshot, which is what a head that has just started needs: the asks already open,
    /// the turn already running and the last answer it missed are all in it.
    pub fn attach(d: &Daemon, session: &str) -> Result<Head, String> {
        Head::attach_with(d, session, false)
    }

    /// Attach to a session somebody else is driving, and only watch it. It gets
    /// everything [`Head::attach`] gives and none of the three verbs that act on it; a card
    /// still reaches `wait`, and `can_decide: false` keeps it from counting as an answerer.
    pub fn attach_watching(d: &Daemon, session: &str) -> Result<Head, String> {
        Head::attach_with(d, session, true)
    }

    /// [`Head::attach`] under a named identity: the same head - it may prompt, decide and set -
    /// and its prompts are stored as the person's own lines rather than as an agent's, which is
    /// what a chat's words are. The bridge's own identity files them as the bridge's.
    pub fn attach_named(d: &Daemon, session: &str, identity: &str) -> Result<Head, String> {
        Head::attach_as(d, session, false, true, identity, None)
    }

    fn attach_with(d: &Daemon, session: &str, watch_only: bool) -> Result<Head, String> {
        Head::attach_as(d, session, watch_only, !watch_only, IDENTITY, None)
    }

    /// A head that may prompt but answers no card, under its own identity, with every event
    /// copied to `tap`. The browser bridge: it asks, and the operator's own head decides.
    pub fn attach_prompting(
        d: &Daemon,
        session: &str,
        identity: &str,
        tap: std::sync::mpsc::Sender<Envelope>,
    ) -> Result<Head, String> {
        Head::attach_as(d, session, false, false, identity, Some(tap))
    }

    fn attach_as(
        d: &Daemon,
        session: &str,
        watch_only: bool,
        can_decide: bool,
        identity: &str,
        tap: Option<std::sync::mpsc::Sender<Envelope>>,
    ) -> Result<Head, String> {
        let caps = head_caps(can_decide);
        let (client, hello, reader) =
            HeadClient::attach(&d.socket, session, 0, HEAD_KIND, identity, caps)
                .map_err(|e| said(&d.socket, e))?;
        let shared = Arc::new(Shared {
            state: Mutex::new(State {
                session: session.to_string(),
                ..State::default()
            }),
            bell: Condvar::new(),
            tap: Mutex::new(tap),
            on_closed: Mutex::new(None),
            wakes: AtomicU64::new(0),
        });
        let client = Arc::new(Mutex::new(client));
        {
            let mut g = shared.state.lock().unwrap_or_else(|e| e.into_inner());
            g.fold(hello);
            g.jobs_in_flight = true;
        }
        let seating = Seating {
            worktree: d.workspace.clone(),
            session: session.to_string(),
            can_decide,
            identity: identity.to_string(),
            placement: d.placement.clone(),
        };
        collect(reader, shared.clone(), client.clone(), seating);
        // The todo board is not in the snapshot (`ClientFrame::ListTodos` says why: a head
        // attaching fresh has no `TodosUpdated` to replay), so it is asked for once.
        {
            let mut c = client.lock().unwrap_or_else(|e| e.into_inner());
            let _ = c.list_todos();
            // Nor are the running jobs, and `wait` attaches fresh every time: without the
            // list, a turn that ended to wait on a job would read as the work being done.
            let _ = c.list_jobs();
        }
        let head = Head {
            session: session.to_string(),
            worktree: d.workspace.clone(),
            socket: d.socket.clone(),
            watch_only,
            // The daemon's own answer, read when it was resolved. A head that attached to a
            // daemon whose record it could not read says `None` - *not known* - rather than
            // inventing this box.
            placement: d.placement.clone(),
            shared,
            client,
            speaks_as: (identity == IDENTITY).then(crate::rooms::handle),
        };
        head.seated_on(session)?;
        Ok(head)
    }

    /// The head is on the session it was asked for, or this says so. The first real
    /// `leticode_start` sent a brief into one session while `leticode_status` watched
    /// another, so a difference is corrected with `Switch` rather than assumed away.
    fn seated_on(&self, want: &str) -> Result<(), String> {
        if want.is_empty() {
            // A bare attach asks for the daemon's own choice, so there is nothing to check
            // and nothing to correct.
            return Ok(());
        }
        let mut on = {
            let g = self.shared.state.lock().unwrap_or_else(|e| e.into_inner());
            g.session.clone()
        };
        if on == want {
            return Ok(());
        }
        let mut c = self.client.lock().unwrap_or_else(|e| e.into_inner());
        // `since_seq = 0` on a switch asks for the whole snapshot, which is what a head that
        // has just attached needs from the session it has just moved to.
        c.switch(want, 0).map_err(|e| e.to_string())?;
        drop(c);
        let deadline = Instant::now() + SEAT_PATIENCE;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            let g = self.shared.state.lock().unwrap_or_else(|e| e.into_inner());
            on = g.session.clone();
            let closed = g.closed.clone();
            if on == want {
                return Ok(());
            }
            // A connection the daemon has closed is not one a later frame will arrive on,
            // so the wait ends with the daemon's own reason rather than the patience running
            // out five seconds later.
            if let Some(why) = closed {
                return Err(format!(
                    "the daemon was asked for session `{want}` and closed the connection \
                     instead: {why}"
                ));
            }
            if left.is_zero() {
                break;
            }
            let (next, _) = self
                .shared
                .bell
                .wait_timeout(g, left)
                .unwrap_or_else(|e| e.into_inner());
            // The guard is one turn of this loop's business; waiting again under it would
            // keep the fold's thread out of the state it is trying to write.
            drop(next);
        }
        Err(format!(
            "the daemon seated this head on session `{on}` when `{want}` was asked for, and \
             did not move it to `{want}` within {SEAT_PATIENCE:?}"
        ))
    }

    /// A copy of everything this head holds - the shape `leticode_status` answers with.
    pub fn snapshot(&self) -> State {
        let g = self.shared.state.lock().unwrap_or_else(|e| e.into_inner());
        State {
            session: g.session.clone(),
            seq: g.seq,
            turn: g.turn.clone(),
            turn_id: g.turn_id.clone(),
            last_row: g.last_row.clone(),
            streaming: g.streaming.clone(),
            asks: g.asks.clone(),
            todos: g.todos.clone(),
            meter: g.meter,
            limit: g.limit.clone(),
            limits: g.limits,
            spent: g.spent,
            rounds: g.rounds,
            // Carried: `leticode_status` answers both, and neither is a payload.
            prefix_check: g.prefix_check.clone(),
            dialect_template_sha: g.dialect_template_sha.clone(),
            last_report: g.last_report.clone(),
            calls: g.calls.clone(),
            children: g.children.clone(),
            jobs_open: g.jobs_open.clone(),
            jobs_cgroup: g.jobs_cgroup.clone(),
            jobs_event_seq: g.jobs_event_seq,
            jobs_in_flight: g.jobs_in_flight,
            jobs_again: g.jobs_again,
            jobs_wanted: g.jobs_wanted,
            jobs_seen: g.jobs_seen,
            activity: g.activity.clone(),
            turned: g.turned,
            events: g.events.clone(),
            // Not carried across: the peeked rows and the mode answers are read by the two
            // verbs that ask for them ([`Head::rows`], [`Head::ask_mode`]), and a transcript
            // cloned on every status poll would be work nobody asked for.
            peek: None,
            peeks: g.peeks,
            peek_error: None,
            mode_settled: Vec::new(),
            mode_asks: Vec::new(),
            close_acks: Vec::new(),
            // Nor these: the one verb that reads a frame's word reads it off the live state.
            words: Vec::new(),
            settled_asks: Vec::new(),
            closed: g.closed.clone(),
            handover: g.handover.clone(),
            relinking: g.relinking,
            updates: g.updates,
            pending_update: g.pending_update.clone(),
            ends_session: g.ends_session,
            boot_failed: g.boot_failed.clone(),
            rejection: g.rejection.clone(),
            // Not carried whole: a refused request is over by the time anybody reads a snapshot,
            // and `rejection` above already says the sentence without the id it was sent under.
            refused: None,
            // The last `/` reply is read by the one verb that asked (`set_model`), which holds the
            // whole `said`; a status copy carries none of it, on the same argument as `peek`.
            slash: None,
            slashes: g.slashes,
            // The same argument as `slash` above: only the verb that asked for a switch reads its
            // sentence, and it reads the live state. A status copy carries the count, not the prose.
            switch_said: None,
            switch_says: g.switch_says,
            // Carried, unlike the peek: `leticode_status` answers both, and neither is a payload.
            model: g.model.clone(),
            last_trouble: g.last_trouble.clone(),
            troubles: g.troubles,
            skew: g.skew.clone(),
            daemon_protocol: g.daemon_protocol,
            unreadable: g.unreadable,
            idle_exit: g.idle_exit.clone(),
            settings_seen: g.settings_seen,
            stopped: g.stopped,
        }
    }

    /// The progress since a cursor: the entries, the cursor to ask from next, and how
    /// many fell off the ring before the caller could reach them. Taken under the state's
    /// own lock, because a ring cloned on every status poll is work nobody asked for.
    pub fn events(&self, since: u64, limit: usize) -> Page {
        self.shared
            .state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .events
            .page(since, limit)
    }

    /// The asks still owed an answer, oldest first.
    pub fn asks(&self) -> Vec<Ask> {
        self.shared
            .state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .asks
            .clone()
    }

    /// [`Head::wait`] for ONE card rather than for the session: block until `req_id` is no longer
    /// one of this session's open asks - answered, expired or withdrawn - or `deadline` passes.
    /// A caller that routes the card to somebody else needs to know when that card is decided,
    /// which is not the same moment the session next needs a person.
    pub fn wait_card(&self, req_id: &str, deadline: Instant) -> CardSettled {
        let mut g = self.shared.state.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            if !g.asks.iter().any(|a| a.req_id == req_id) {
                return CardSettled::Settled;
            }
            // A connection the daemon closed will never hear about this card again, and a wait
            // that ignored it would sit out its whole deadline on a dead socket.
            if let Some(why) = &g.closed {
                return CardSettled::Gone(why.clone());
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return CardSettled::Open;
            }
            g = self
                .shared
                .bell
                .wait_timeout(g, left)
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
    }

    /// The word `leticode_status` answers with, from the live state: `asking`, `failed`,
    /// `running` or `idle`. Read under the state's own lock for the channel push, which asks once
    /// a second rather than answering a caller.
    pub fn word(&self) -> &'static str {
        self.shared
            .state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .word()
    }

    /// What this session leaves open between turns: the jobs the daemon still lists running, and
    /// how many todo rows are pending or in progress. The channel push's own question - a session
    /// that is `idle` with either of these has work nobody is watching.
    pub fn open_work(&self) -> (Vec<String>, usize) {
        let g = self.shared.state.lock().unwrap_or_else(|e| e.into_inner());
        let rows = g
            .todos
            .iter()
            .filter(|t| matches!(t.status, TodoStatus::Pending | TodoStatus::InProgress))
            .count();
        (g.jobs_open.iter().cloned().collect(), rows)
    }

    /// The background jobs the DAEMON says this session is parked on, by handle - the typed half of
    /// `waiting_on`, read by the one caller asking whether a job's end is worth a push. Not
    /// `jobs_open`: a job this session started and did not wait for is not one it is sitting on.
    pub fn parked_on_jobs(&self) -> Vec<String> {
        self.shared
            .state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .activity
            .waiting_on()
            .iter()
            .filter_map(|w| match w {
                Waiting::Job(handle) => Some(handle.clone()),
                _ => None,
            })
            .collect()
    }

    /// How many times a [`Head::wait`] on this head has looked at the state since it attached.
    pub fn wakes(&self) -> u64 {
        self.shared.wakes.load(Ordering::Relaxed)
    }

    /// Whether nothing more can arrive on this head: the daemon said `Bye`, or its boot failed.
    /// [`Head::wait`] answers such a head at once, so a caller that loops on it has to stop.
    pub fn is_over(&self) -> bool {
        let g = self.shared.state.lock().unwrap_or_else(|e| e.into_inner());
        g.closed.is_some() || g.boot_failed.is_some()
    }

    /// Whether the daemon closed this connection (`Bye` or EOF). A failed boot alone leaves it up.
    pub fn is_closed(&self) -> bool {
        self.has_closed()
    }

    /// Let go of the daemon the way a completion does, with `Detach`, and wait as long as
    /// `patience` for the connection to end: a socket merely shut down is a broken pipe to the
    /// daemon, and it says so on its stderr.
    pub fn let_go_within(&self, patience: Duration) {
        if let Ok(mut c) = self.client.lock() {
            let _ = c.detach();
        }
        let deadline = Instant::now() + patience;
        loop {
            let closed = {
                let g = self.shared.state.lock().unwrap_or_else(|e| e.into_inner());
                g.closed.is_some()
            };
            if closed || Instant::now() >= deadline {
                return;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// Run `f` once the connection has ended (`Bye` or EOF), on a thread of its own when it
    /// already has. A failed boot is followed by the daemon closing its hubs, so by a `Bye`.
    pub fn when_closed(&self, f: impl FnOnce() + Send + 'static) {
        let mut hook = self
            .shared
            .on_closed
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if self.has_closed() {
            drop(hook);
            let _ = std::thread::Builder::new()
                .name(format!("mcp-closed-{}", std::process::id()))
                .spawn(f);
            return;
        }
        *hook = Some(Box::new(f));
    }

    /// Whether this bridge asked the daemon to close this session (`leticode_stop`). The `Bye` that
    /// follows the close is that act arriving, not a failure of the session's to report.
    pub fn stopped_by_bridge(&self) -> bool {
        self.shared
            .state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .stopped
    }

    /// The turn in view, as the daemon minted it - empty before a turn has run under this head. A
    /// turn's own id is what makes its end one event whatever words it ended with.
    pub fn turn_id(&self) -> String {
        self.shared
            .state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .turn_id
            .clone()
    }

    /// A line to the running session: queued behind a running turn, as a head's own
    /// prompt is (the protocol's `Prompt` is a follow-up item, never a rejection).
    pub fn prompt(&self, text: &str) -> Result<String, String> {
        self.prompt_attached(text, Vec::new())
    }

    /// [`Head::prompt`] with files beside it; the daemon reads them, so paths are absolute.
    pub fn prompt_attached(
        &self,
        text: &str,
        attachments: Vec<letibot_sessionlog::protocol::Attachment>,
    ) -> Result<String, String> {
        self.prompt_with_context(text, attachments, None, PromptDelivery::Steer)
    }

    /// A prompt on the lane asked for: `Steer` joins a running turn at its next step boundary,
    /// `Queue` waits for that turn to end and opens one of its own.
    pub fn prompt_on(&self, text: &str, delivery: PromptDelivery) -> Result<String, String> {
        self.prompt_with_context(text, Vec::new(), None, delivery)
    }

    /// A prompt with what the operator pointed at beside it. The DAEMON renders the context into one
    /// more part, so the browser's selection reads exactly as an editor's does.
    pub fn prompt_with_context(
        &self,
        text: &str,
        attachments: Vec<letibot_sessionlog::protocol::Attachment>,
        context: Option<letibot_sessionlog::protocol::EditorContext>,
        delivery: PromptDelivery,
    ) -> Result<String, String> {
        self.may_write()?;
        // `Prompt.from` arrived under 74 with no bump, so a daemon below it parses the frame and
        // keeps the field nowhere: this seat's words would be recorded as the operator's.
        let theirs = self
            .shared
            .state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .daemon_protocol;
        if self.speaks_as.is_some()
            && theirs.is_some_and(|p| p < letibot_sessionlog::PROMPT_FROM_SINCE)
        {
            return Err(format!(
                "this session's daemon speaks protocol {} and a prompt that names its author \
                 arrived at {}: it would store this line as the operator's own. Nothing was sent. \
                 Restart the daemon from the installed build (`letibot --stop`, then `letibot`).",
                theirs.unwrap_or(0),
                letibot_sessionlog::PROMPT_FROM_SINCE
            ));
        }
        // A daemon below the field's version parses `delivery` and reads it nowhere, so the line
        // would steer: the opposite of what was asked, and worth a refusal rather than a surprise.
        if delivery == PromptDelivery::Queue
            && theirs.is_none_or(|p| p < letibot_sessionlog::QUEUE_PROMPT_SINCE)
        {
            return Err(format!(
                "this session's daemon speaks protocol {} and the queue lane arrived at {}: the \
                 line would steer the running turn instead. Nothing was sent. Restart the daemon \
                 from the installed build (`letibot --stop`, then `letibot`).",
                theirs.unwrap_or(0),
                letibot_sessionlog::QUEUE_PROMPT_SINCE
            ));
        }
        let mut c = self.said_client()?;
        // `expected_seq = 0` is what the protocol reads as *I am not claiming a position*,
        // and `Hub::submit` accepts a prompt on a stale seq anyway. A bridge is a second
        // head on a session a person may be typing into, so it must never drop what it was told.
        c.prompt_delivered(
            0,
            text,
            attachments,
            context,
            self.speaks_as.clone(),
            delivery,
        )
        .map_err(|e| e.to_string())
    }

    /// Answer a card, by an option the card itself offered. The check is the bridge's as
    /// well as the daemon's, because the two failures differ: an option the ask never had is
    /// refused here with the list, and one the daemon no longer wants is its own `Rejected`,
    /// waited for and handed back. `Expired` is the card whose deadline passed first: it settled
    /// nothing, and the daemon's sentence says when and what the model was told.
    pub fn answer(&self, ask: &str, option: &str, note: Option<&str>) -> Result<Answered, String> {
        // Before the ask is looked for. A caller that tried to answer a watched session's
        // card must be told the bridge is not holding it, not that the card is gone - the
        // card is very likely still open, and somebody else is going to settle it.
        self.may_write()?;
        let mut settled = false;
        let (kind, offered, choices): (String, Vec<String>, Vec<String>) = {
            let g = self.shared.state.lock().unwrap_or_else(|e| e.into_inner());
            match g.asks.iter().find(|a| a.req_id == ask) {
                Some(a) => (
                    a.kind.clone(),
                    a.options.iter().map(|o| o.option_id.clone()).collect(),
                    a.choices.clone(),
                ),
                // Off the open list. An ask that settled a moment ago is still the daemon's to
                // refuse in its own words, so it is sent with no ladder to check against.
                None if g.settled_asks.iter().any(|a| a.req_id == ask) => {
                    settled = true;
                    (String::new(), Vec::new(), Vec::new())
                }
                None => {
                    let open: Vec<String> = g.asks.iter().map(|a| a.req_id.clone()).collect();
                    return Err(format!(
                        "no ask `{ask}` is open on this session; it holds {}",
                        if open.is_empty() {
                            "none".to_string()
                        } else {
                            open.join(", ")
                        }
                    ));
                }
            }
        };
        if !settled {
            // A question carries the model's own choices, and is answered with
            // `AnswerQuestion`: `option` names a choice by its exact words or its 1-based number,
            // `free:<words>` is a typed reply, `abstain` the deliberate no-answer.
            if kind == "question" {
                let answer = question_answer(option, note, &choices)
                    .map_err(|e| format!("ask `{ask}`: {e}"))?;
                let id = {
                    let mut c = self.said_client()?;
                    c.answer_question(ask, answer).map_err(|e| e.to_string())?
                };
                return self.word_on(&id);
            }
            // A question is not a permission, and the two have different frames. Sending an
            // `Answer` for a question would be refused by the daemon for a reason that names
            // neither - so it is refused here, saying what could answer it.
            if kind != "permission" {
                return Err(format!(
                    "ask `{ask}` is a {kind}: only permissions and questions can be answered from \
                     the bridge"
                ));
            }
            if !offered.iter().any(|o| o == option) {
                return Err(format!(
                    "`{option}` is not an option of ask `{ask}`; it offers {}",
                    offered.join(", ")
                ));
            }
        }
        let id = {
            let mut c = self.said_client()?;
            c.answer_with(ask, option, None, note)
                .map_err(|e| e.to_string())?
        };
        self.word_on(&id)
    }

    /// The daemon's word on a frame this head sent as `id`: taken, or refused - as `Expired`
    /// when the refusal says the ask's deadline passed before the answer arrived.
    fn word_on(&self, id: &str) -> Result<Answered, String> {
        let deadline = Instant::now() + ANSWER_PATIENCE;
        let mut g = self.shared.state.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            if let Some((_, word)) = g.words.iter().rev().find(|(on, _)| on == id) {
                return match word {
                    Word::Accepted(said) => Ok(Answered::Took { said: said.clone() }),
                    Word::Refused(why) if why.starts_with(REJECT_EXPIRED_DECISION) => {
                        Ok(Answered::Expired { said: why.clone() })
                    }
                    Word::Refused(why) => Err(why.clone()),
                };
            }
            if let Some(why) = &g.closed {
                return Err(format!("the daemon closed this connection: {why}"));
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                // A timeout says *may have been taken*, never that it was not.
                return Err(format!(
                    "the answer was sent, but the daemon said neither taken nor refused within \
                     {ANSWER_PATIENCE:?}, so it MAY have been taken: `leticode_asks` says whether \
                     the card is still open"
                ));
            }
            g = self
                .shared
                .bell
                .wait_timeout(g, left)
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
    }

    /// Interrupt whatever is running, then close the session here and leave. The rows stay on disk
    /// for any head, and the close is what settles a placement: a detach alone leaves the daemon
    /// holding the harness.
    pub fn stop(&self) -> Result<(), String> {
        self.stop_within(CLOSE_PATIENCE)
    }

    /// [`Head::stop`] with the wait named. Returns once the daemon acked the close, and an `Err`
    /// naming the wait when it did not, so a caller never reports a close that was not seen.
    pub fn stop_within(&self, patience: Duration) -> Result<(), String> {
        self.may_write()?;
        // Said before the close is sent: the daemon's goodbye follows the ack, and a head that
        // learned of the stop from it would report the bridge's own act as a failure.
        self.shared
            .state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .stopped = true;
        let id = {
            let mut c = self.said_client()?;
            // A pending mode confirmation is cancelled first: a stop must never wait behind a
            // card nobody has answered, and the ask the card belongs to is taken back.
            let pending: Vec<String> = {
                let g = self.shared.state.lock().unwrap_or_else(|e| e.into_inner());
                g.mode_asks.clone()
            };
            for ask in &pending {
                let _ = c.mode_withdraw(0, ask);
            }
            if !pending.is_empty() {
                self.shared
                    .state
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .mode_asks
                    .clear();
            }
            let who = c.identity().to_string();
            c.interrupt(0, "the bridge was asked to stop this session")
                .map_err(|e| e.to_string())?;
            c.close_session(
                0,
                &who,
                "the bridge was asked to stop it, so its placement could come home",
            )
            .map_err(|e| e.to_string())?
        };
        let deadline = Instant::now() + patience;
        loop {
            let g = self.shared.state.lock().unwrap_or_else(|e| e.into_inner());
            if g.close_acks.contains(&id) {
                // The goodbye of the closed session follows the ack. A detach sent first races it
                // and the daemon may never say it, so it is given a moment to arrive.
                let bye_by = Instant::now() + BYE_PATIENCE;
                let mut g = g;
                while g.closed.is_none() {
                    let left = bye_by.saturating_duration_since(Instant::now());
                    if left.is_zero() {
                        break;
                    }
                    g = self
                        .shared
                        .bell
                        .wait_timeout(g, left)
                        .unwrap_or_else(|e| e.into_inner())
                        .0;
                }
                if g.closed.is_some() {
                    return Ok(());
                }
                drop(g);
                // A daemon that shuts down with its last session ends this connection with a
                // goodbye right behind the ack: the close was seen, and there is nothing to detach.
                let Ok(mut c) = self.said_client() else {
                    return Ok(());
                };
                return match c.detach() {
                    Ok(()) => Ok(()),
                    Err(_) if self.has_closed() => Ok(()),
                    Err(e) => Err(e.to_string()),
                };
            }
            if let Some((on, why)) = &g.refused
                && on == &id
            {
                return Err(format!("the daemon refused the close: {why}"));
            }
            // The hub closes with the session and the daemon ends this connection with a `Bye`,
            // which can overtake the ack: either way the session is closed.
            if g.closed.is_some() {
                return Ok(());
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(format!(
                    "the close was sent but the daemon did not ack it within {patience:?}, so the \
                     session may not be closed yet"
                ));
            }
            let (next, _) = self
                .shared
                .bell
                .wait_timeout(g, left)
                .unwrap_or_else(|e| e.into_inner());
            drop(next);
        }
    }

    /// Ask the daemon to move this session to an approval point. Queued like a prompt
    /// and effective from the next call, so a `start` sends it before the brief. `consented:
    /// false` always: a bridge is not a person, and `allow-all` needs one.
    pub fn set_mode(&self, mode: &str) -> Result<(), String> {
        self.may_write()?;
        let mut c = self.said_client()?;
        c.set_mode(0, mode, false)
            .map(|_| ())
            .map_err(|e| e.to_string())
    }

    /// Put this session on the model the caller named via the daemon's per-session `/models` verb,
    /// which writes the session's row so a restart restores it. A refusal is returned: a brief must
    /// not run on a model nobody asked for.
    ///
    /// `when` takes the same words as a head's `/models <name> <when>`; between turns the switch is
    /// the next request whatever was sent, and the daemon's sentence says which happened.
    pub fn set_model(&self, want: &str, when: ModelWhen) -> Result<String, String> {
        self.set_model_within(want, when, MODEL_PATIENCE)
    }

    /// Send the same `/models` line and do not wait for its answer: a session whose worker is still
    /// opening queues it and applies it, in the order the commands arrived, when it does. A refusal
    /// is not lost - the daemon says it as a warning on the session, which `leticode_status` shows.
    pub fn queue_model(&self, want: &str, when: ModelWhen) -> Result<(), String> {
        self.may_write()?;
        let mut c = self.said_client()?;
        c.slash(0, &model_line(want, when))
            .map(|_| ())
            .map_err(|e| e.to_string())
    }

    /// Tell the daemon to put this session out of sight - `archive` on the frame, which closes it
    /// here and writes the row there. Nothing is deleted; the frame's answer is a `Sessions` list
    /// the head applies like any other, so this returns as soon as the frame is written.
    pub fn archive(&self, reason: &str) -> Result<(), String> {
        self.may_write()?;
        let mut c = self.said_client()?;
        c.archive_session(self.session.as_str(), reason)
            .map(|_| ())
            .map_err(|e| e.to_string())
    }

    /// [`Head::set_model`] with the wait named, so the silence it reports is testable.
    pub fn set_model_within(
        &self,
        want: &str,
        when: ModelWhen,
        patience: Duration,
    ) -> Result<String, String> {
        self.may_write()?;
        self.slash_said(&model_line(want, when), patience)
    }

    /// Send a slash line the caller wrote and wait for its answer. This is the daemon's own verb
    /// door - the same frame a head's typed line rides, and the same refusal for a verb that is a
    /// person's. WHICH lines a seat may run is the tool's decision, not this one's.
    pub fn run_slash(&self, line: &str) -> Result<String, String> {
        self.run_slash_within(line, MODEL_PATIENCE)
    }

    /// [`Head::run_slash`] with the wait named, so a test reports the silence it caused.
    pub fn run_slash_within(&self, line: &str, patience: Duration) -> Result<String, String> {
        self.may_write()?;
        self.slash_said(line.trim(), patience)
    }

    /// [`Head::run_slash`] without waiting for the answer: a session whose worker is still opening
    /// queues the line and runs it in the order the commands arrived.
    pub fn queue_slash(&self, line: &str) -> Result<(), String> {
        self.may_write()?;
        let mut c = self.said_client()?;
        c.slash(0, line.trim())
            .map(|_| ())
            .map_err(|e| e.to_string())
    }

    /// [`Head::set_model`] for a seat: the answer when it comes within `patience`, `None` when the
    /// line was delivered and the session has not answered yet.
    pub fn set_model_or_queued(
        &self,
        want: &str,
        when: ModelWhen,
        patience: Duration,
    ) -> Result<Option<String>, String> {
        self.may_write()?;
        self.slash_said_or_queued(&model_line(want, when), patience)
    }

    /// [`Head::run_slash`] for a seat, answered as [`Head::set_model_or_queued`] is.
    pub fn run_slash_or_queued(
        &self,
        line: &str,
        patience: Duration,
    ) -> Result<Option<String>, String> {
        self.may_write()?;
        self.slash_said_or_queued(line.trim(), patience)
    }

    /// [`Head::reopen_breaker`] for a seat, answered as [`Head::set_model_or_queued`] is.
    pub fn reopen_breaker_or_queued(
        &self,
        seat: &str,
        patience: Duration,
    ) -> Result<Option<String>, String> {
        self.may_write()?;
        self.slash_said_or_queued(&format!("gate reopen {seat}"), patience)
    }

    /// Send a slash verb and wait for the answer to THIS line, not to one typed earlier.
    ///
    /// A `/models <name> <when>` line asked of a running turn is answered by the round in flight
    /// ([`State::switch_said`]), which `slash_verdict` does not count, so that answer is waited on
    /// too; its sentence names the model asked for.
    fn slash_said(&self, line: &str, patience: Duration) -> Result<String, String> {
        self.slash_said_or_queued(line, patience)?.ok_or_else(|| {
            format!(
                "the daemon is up and kept this connection, but its session did not answer \
                 `/{line}` within {patience:?}: the session's worker was still opening (a \
                 host placement's first open, or a busy box). The request was sent once and \
                 may still apply; ask `leticode_status` before repeating it"
            )
        })
    }

    /// [`Head::slash_said`] with the silence as `Ok(None)`: the line was written to the daemon,
    /// which queues it on the session, and nothing has answered it within `patience`.
    fn slash_said_or_queued(
        &self,
        line: &str,
        patience: Duration,
    ) -> Result<Option<String>, String> {
        let target = switch_target(line);
        let (before, said_before) = {
            let g = self.shared.state.lock().unwrap_or_else(|e| e.into_inner());
            (g.slashes, g.switch_says)
        };
        {
            let mut c = self.said_client()?;
            c.slash(0, line).map_err(|e| e.to_string())?;
        }
        let deadline = Instant::now() + patience;
        loop {
            let g = self.shared.state.lock().unwrap_or_else(|e| e.into_inner());
            if g.slashes > before
                && let Some(said) = g.slash.clone()
                && said.line == line
            {
                return if said.ok {
                    Ok(Some(said.said))
                } else {
                    Err(said.said)
                };
            }
            if g.switch_says > said_before
                && let Some((ok, said)) = g.switch_said.clone()
                && target.as_ref().is_some_and(|t| said.contains(t.as_str()))
            {
                return if ok { Ok(Some(said)) } else { Err(said) };
            }
            if let Some(why) = &g.closed {
                return Err(format!("the daemon closed this connection: {why}"));
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Ok(None);
            }
            let (next, _) = self
                .shared
                .bell
                .wait_timeout(g, left)
                .unwrap_or_else(|e| e.into_inner());
            drop(next);
        }
    }

    /// `/gate reopen SEAT`: lift this session's refusal circuit breaker so its calls are asked
    /// again. The seat travels IN THE LINE because every bridge head shares one identity,
    /// so the daemon can only check the name the line carries - which is why the caller refuses
    /// before sending a line that names nobody: that spelling is a person at a head's, not a
    /// seat's to use.
    pub fn reopen_breaker(&self, seat: &str) -> Result<String, String> {
        self.reopen_breaker_within(seat, MODEL_PATIENCE)
    }

    /// [`Head::reopen_breaker`] with the wait named, so a test reports the silence it caused.
    pub fn reopen_breaker_within(&self, seat: &str, patience: Duration) -> Result<String, String> {
        self.may_write()?;
        self.slash_said(&format!("gate reopen {seat}"), patience)
    }

    /// The session's own rows, as the daemon serves them to a head - `leticode_transcript`.
    /// `Peek { shape: Rows }` is *what an attach to this session would be handed*, and it is
    /// asked every time: this head holds no transcript, so a caller's cursor is the daemon's own.
    pub fn rows(&self, session: &str, patience: Duration) -> Result<Snapshot, String> {
        let (before, was, closed) = {
            let g = self.shared.state.lock().unwrap_or_else(|e| e.into_inner());
            (g.peeks, g.peek_error.clone(), g.closed.clone())
        };
        if let Some(why) = closed {
            return Err(format!("the daemon closed this connection: {why}"));
        }
        {
            let mut c = self.said_client()?;
            c.peek(session, PeekShape::Rows)
                .map_err(|e| format!("asking the daemon for `{session}`'s rows: {e}"))?;
        }
        let deadline = Instant::now() + patience;
        loop {
            let g = self.shared.state.lock().unwrap_or_else(|e| e.into_inner());
            // A refusal, said rather than waited out. The daemon mints `peek:<session>` as
            // the id of a refused peek, and the fold keeps it - so a session this daemon does
            // not hold answers with its own sentence instead of a timeout ten seconds later.
            if let Some((on, why)) = g.peek_error.clone()
                && on == session
                && g.peek_error != was
            {
                return Err(format!("the read of `{session}`'s rows was refused: {why}"));
            }
            if g.peeks > before
                && let Some((on, snap)) = &g.peek
                && on == session
            {
                return Ok(snap.clone());
            }
            if let Some(why) = &g.closed {
                return Err(format!("the daemon closed this connection: {why}"));
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                break;
            }
            let (next, _) = self
                .shared
                .bell
                .wait_timeout(g, left)
                .unwrap_or_else(|e| e.into_inner());
            drop(next);
        }
        Err(format!(
            "the daemon did not answer the read of `{session}`'s rows within {patience:?} — the \
             socket is up, so this is a daemon that is not serving that session"
        ))
    }

    /// Write this head's rows on the session's board, under its handle, and wait until the board
    /// shows them. `rows` is the order they take; a watching head is refused.
    pub fn driver_todos(
        &self,
        rows: Vec<letibot_sessionlog::event::TodoState>,
        patience: Duration,
    ) -> Result<Vec<TodoEntry>, String> {
        self.may_write()?;
        // `DriverTodos` arrived at 77. A daemon below it answers the frame with `Bye`, which ends
        // the connection this package's head is holding: refused here, by name, instead.
        let theirs = self
            .shared
            .state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .daemon_protocol;
        if theirs.is_some_and(|p| p < letibot_sessionlog::DRIVER_TODOS_SINCE) {
            return Err(format!(
                "this session's daemon speaks protocol {} and a board write arrived at {}: it \
                 would fail the frame and close the connection, so nothing was sent and the head \
                 is still attached. Restart the daemon from the installed build.",
                theirs.unwrap_or(0),
                letibot_sessionlog::DRIVER_TODOS_SINCE
            ));
        }
        let from = self.speaks_as.clone().unwrap_or_else(crate::rooms::handle);
        let by = letibot_sessionlog::event::TodoBy::Peer(from.clone());
        let refused_before = {
            let g = self.shared.state.lock().unwrap_or_else(|e| e.into_inner());
            g.rejection.clone()
        };
        self.said_client()?
            .driver_todos(0, &from, rows.clone())
            .map_err(|e| e.to_string())?;
        let landed = |todos: &[TodoEntry]| {
            let mine: Vec<&TodoEntry> = todos.iter().filter(|t| t.by == by).collect();
            rows.iter().enumerate().all(|(i, r)| {
                mine.get(i)
                    .is_some_and(|t| t.content.trim() == r.content.trim() && t.status == r.status)
            })
        };
        let deadline = Instant::now() + patience;
        let mut g = self.shared.state.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            if landed(&g.todos) {
                return Ok(g.todos.clone());
            }
            if let Some(why) = g.rejection.clone()
                && g.rejection != refused_before
            {
                return Err(why);
            }
            if let Some(why) = &g.closed {
                return Err(format!("the daemon closed this connection: {why}"));
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(format!(
                    "the board did not show {from}'s rows within {patience:?}; the daemon's \
                     warning, if it refused them, is in `leticode_events`"
                ));
            }
            g = self
                .shared
                .bell
                .wait_timeout(g, left)
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
    }

    /// Ask the daemon to put a confirmation in front of a person - `leticode_mode`. The one route
    /// to `allow-all` this bridge has: the daemon lets any head EXCEPT this one answer, so the
    /// answer is a person's.
    ///
    /// `seat` lets the daemon restore an `allow-all` the operator already confirmed on a session
    /// this seat started. It is not a credential: the daemon checks it against the session's row.
    pub fn ask_mode(
        &self,
        name: &str,
        patience: Duration,
        seat: &str,
    ) -> Result<ModeSettled, String> {
        self.may_write()?;
        // What this head had already been refused is not read as the answer to this ask: the
        // question is matched by the id it was sent under, which the daemon echoes in `Rejected`.
        let id = {
            let mut c = self.said_client()?;
            // `expected_seq = 0` for `prompt`'s reason: a request is not a position, and a
            // bridge must never be the head that loses a race to a person's typing.
            c.mode_confirm(0, name, seat).map_err(|e| e.to_string())?
        };
        self.shared
            .state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .mode_asks
            .push(id.clone());
        let deadline = Instant::now() + patience;
        loop {
            let mut g = self.shared.state.lock().unwrap_or_else(|e| e.into_inner());
            let settled = g
                .mode_settled
                .iter()
                .find(|(on, _)| on == &id)
                .map(|(_, s)| s.clone());
            if let Some(settled) = settled {
                g.mode_asks.retain(|a| a != &id);
                return Ok(settled);
            }
            // A refusal of THIS ask is the answer. The daemon writes a `Rejected` on this
            // connection when nobody is attached to ask, and the sentence names the command that
            // opens a head - the caller's next move - so it is returned as itself.
            let refused = g
                .refused
                .as_ref()
                .filter(|(on, _)| on == &id)
                .map(|(_, why)| why.clone());
            if let Some(why) = refused {
                g.mode_asks.retain(|a| a != &id);
                return Err(why);
            }
            if let Some(why) = &g.closed {
                return Err(format!("the daemon closed this connection: {why}"));
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                break;
            }
            let (next, _) = self
                .shared
                .bell
                .wait_timeout(g, left)
                .unwrap_or_else(|e| e.into_inner());
            drop(next);
        }
        // Nobody answered in time, so the question is taken back: the daemon closes the
        // ask as `withdrawn`, the card comes down, and an answer arriving on it later settles
        // nothing. Left open, the ask was settled by the next call this tool made - with
        // `answer: nobody`, which is what a retry read back as applied. Best effort: a connection
        // the daemon already closed has nothing to take back.
        self.shared
            .state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .mode_asks
            .retain(|a| a != &id);
        let _ = self.said_client()?.mode_withdraw(0, &id);
        Err(format!(
            "the `{name}` confirmation was put in front of the session's heads and nobody \
             answered within {patience:?}. Nothing was changed, and the question is taken back: \
             asking again is a new question, and an answer on this one settles nothing"
        ))
    }

    /// Send a mode confirmation for a session whose worker is still opening, without waiting:
    /// the daemon takes it in arrival order behind the model and ahead of the brief. `stop`
    /// takes it back if it is still pending when the session is closed.
    pub fn queue_mode_ask(&self, name: &str, seat: &str) -> Result<(), String> {
        self.may_write()?;
        let id = {
            let mut c = self.said_client()?;
            c.mode_confirm(0, name, seat).map_err(|e| e.to_string())?
        };
        self.shared
            .state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .mode_asks
            .push(id);
        Ok(())
    }

    /// The sentence a watching head answers every verb with, and `Ok` for a head that holds
    /// its session. It names both facts - this head attached read-only, and the head that does
    /// hold the session is somebody else's - because `refused` alone explains nothing.
    fn may_write(&self) -> Result<(), String> {
        if !self.watch_only {
            return Ok(());
        }
        Err(format!(
            "`{}` is watched, not held: this bridge attached to it with `watch_only` (the \
             default), so it sends no prompt, answers no card, changes no approval point and \
             interrupts nothing — the head that holds the session is somebody else's, and a \
             second one acting on it would be the bridge deciding for the operator. Attach \
             with `watch_only: false` if you mean to drive it",
            self.session
        ))
    }

    /// The client, or the reason a frame cannot be sent: a connection the daemon closed
    /// answers every send with the closing sentence rather than with a dead-socket error
    /// that names nothing.
    fn has_closed(&self) -> bool {
        let g = self.shared.state.lock().unwrap_or_else(|e| e.into_inner());
        g.closed.is_some()
    }

    /// Ask the daemon for its settings and wait up to `patience` for the answer: what holds its idle
    /// exit, or the last answer seen when none came in time.
    pub fn idle_exit_within(&self, patience: Duration) -> Option<String> {
        let before = {
            let g = self.shared.state.lock().unwrap_or_else(|e| e.into_inner());
            g.settings_seen
        };
        if self
            .said_client()
            .and_then(|mut c| c.settings().map_err(|e| e.to_string()))
            .is_err()
        {
            return self.snapshot().idle_exit;
        }
        let deadline = Instant::now() + patience;
        let mut g = self.shared.state.lock().unwrap_or_else(|e| e.into_inner());
        while g.settings_seen == before && g.closed.is_none() {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                break;
            }
            g = self
                .shared
                .bell
                .wait_timeout(g, left)
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
        g.idle_exit.clone()
    }

    fn said_client(&self) -> Result<std::sync::MutexGuard<'_, HeadClient>, String> {
        let g = self.shared.state.lock().unwrap_or_else(|e| e.into_inner());
        // The socket in this window is the old one and the daemon behind it is gone: saying so is
        // truer than writing into a pipe, and the caller's retry is what the relink needs.
        if g.relinking {
            return Err(
                "the daemon is being replaced and this session's link to it is reopening; try \
                 again in a moment - the session is still open"
                    .to_string(),
            );
        }
        match g.closed.clone() {
            // A session that closed or was archived is not a daemon that went down, and the
            // sentence a caller of one gets should not say one did.
            Some(why) if g.ends_session => Err(format!("the session is closed: {why}")),
            Some(why) => Err(format!("the daemon closed this connection: {why}")),
            None => {
                drop(g);
                Ok(self.client.lock().unwrap_or_else(|e| e.into_inner()))
            }
        }
    }

    /// Block until the session needs somebody, or the deadline passes. An open ask wins
    /// over everything, then a failure, then the daemon's own [`Activity`] saying the session
    /// is quiet. A session that has never run a turn is never answered as ended.
    pub fn wait(&self, deadline: Instant) -> Attention {
        self.wait_with(deadline, false)
    }

    /// [`Head::wait`], choosing whether a `stall` ends it. A stall is a round that is slow with its
    /// request still open, so by default it is ridden out: a stall that lasts becomes a `timeout`
    /// trouble when the transport gives up, and that one always ends the wait.
    pub fn wait_with(&self, deadline: Instant, exit_on_stall: bool) -> Attention {
        let mut g = self.shared.state.lock().unwrap_or_else(|e| e.into_inner());
        let baseline = match &g.turn {
            Turn::Failed(why) => Some(why.clone()),
            _ => None,
        };
        // Only a trouble this wait saw. A provider that was rate limited ten minutes ago is not
        // news to a wait that started a minute ago, and answering with it would wake an orchestrator
        // for a session that has since answered.
        let mut troubles = g.troubles;
        // Whether this wait saw the session working. Turn and calls only: `delivery` says
        // a turn is OWED, which is not one having run. A job or a child counts too, because
        // its settlement wakes the model and this wait will see the turn it starts.
        let mut armed = g.activity.waiting_on().iter().any(|w| {
            matches!(
                w,
                Waiting::Turn | Waiting::Calls | Waiting::Job(_) | Waiting::Child(_)
            )
        });
        // Where this wait's own record of the head's progress begins: the ring's tail the moment it
        // parked. An armed wait asks it whether a turn has ENDED since - see
        // [`State::quiet_ends_a_wait`].
        let began_events = g.events.tail();
        let grace = Instant::now() + START_GRACE;
        loop {
            self.shared.wakes.fetch_add(1, Ordering::Relaxed);
            if let Some(a) = g.asks.first() {
                return Attention::Ask(Box::new(a.clone()));
            }
            // A daemon whose boot failed is not waited on. It is not a failure of
            // THIS wait's turn, so the baseline rule below does not cover it, and the session
            // can never produce what this loop waits for.
            if let Some(why) = &g.boot_failed {
                return Attention::Failed { why: why.clone() };
            }
            // And a connection the daemon closed is the end of the wait: nothing else will
            // ever arrive on it. A wait that ignored `closed` sat on a dead socket until its
            // deadline, which is the hour two packages' orchestrator spent.
            if let Some(why) = &g.closed {
                return if g.ends_session {
                    // The session ended by design - closed, or archived. The holder is told it
                    // ended, which is not the same message as a daemon failing to keep it.
                    Attention::Closed {
                        reason: why.clone(),
                    }
                } else {
                    Attention::Failed {
                        why: format!("the daemon closed this connection: {why}"),
                    }
                };
            }
            if let Turn::Failed(why) = &g.turn
                && baseline.as_deref() != Some(why.as_str())
            {
                return Attention::Failed { why: why.clone() };
            }
            // The provider is stuck, and this wait has not said so yet. Asked after the failure
            // because a turn that died of the trouble says why in one sentence a caller can act on;
            // asked before quiet, because a session told the provider is rate limited is not *done*.
            if g.troubles > troubles
                && let Some(t) = &g.last_trouble
            {
                if exit_on_stall || t.kind != "stall" {
                    return Attention::Trouble(Box::new(t.clone()));
                }
                troubles = g.troubles;
            }
            // The daemon was replaced under this session and the link is down while the one that
            // took it over comes up. Nothing read off the old socket says what the session is doing
            // now, and the quiet that follows a goodbye says it least of all: the wait parks, and
            // the handover is said when the link is back. This is the difference between an update
            // and a death - a wait that ended here would report every package the deploy touched.
            if g.relinking {
                let left = deadline.saturating_duration_since(Instant::now());
                if left.is_zero() {
                    return Attention::Timeout;
                }
                g = self
                    .shared
                    .bell
                    .wait_timeout(g, left)
                    .unwrap_or_else(|e| e.into_inner())
                    .0;
                continue;
            }
            // And a handover that landed is said once, to whoever is waiting for it.
            if let Some(build) = g.pending_update.take() {
                return Attention::Updated { build: Some(build) };
            }
            let now = Instant::now();
            // Quiet alone is not enough for an ARMED wait - [`State::quiet_ends_a_wait`]
            // states what else the reading must hold (a turn boundary that landed after it parked),
            // because a fold that states the quiet before the woken turn's frames is a head catching
            // up rather than a session finishing. The job list is not asked: the daemon's activity
            // already names every job and child of the session the quiet is about.
            if g.activity.is_quiet() && g.quiet_ends_a_wait(armed, began_events) {
                if armed {
                    // Quiet is the answer: nothing is running, nothing is owed, nobody was
                    // asked. That is what the orchestrator needs, and it is a fact the daemon
                    // stated rather than a window this head sat out.
                    return Attention::TurnEnded {
                        message: g.last_message().to_string(),
                    };
                }
                if g.turned && now >= grace {
                    // Nothing ran during this wait, and something has run before: this session
                    // was already between turns when the caller got here, so the honest answer
                    // is the last thing it said.
                    return Attention::TurnEnded {
                        message: g.last_message().to_string(),
                    };
                }
            } else if g.activity.waiting_on().iter().any(|w| {
                matches!(
                    w,
                    Waiting::Turn | Waiting::Calls | Waiting::Job(_) | Waiting::Child(_)
                )
            }) {
                armed = true;
            }
            if now >= deadline {
                return Attention::Timeout;
            }
            // A session that has never turned waits the whole deadline: there is no grace
            // question to ask about a session with no turn to have ended. Past the grace it is
            // the deadline too, or a busy session that is not armed polls with a zero timeout.
            let until = if armed || !g.turned || now >= grace {
                deadline
            } else {
                deadline.min(grace)
            };
            let wait = until.saturating_duration_since(now);
            let (next, _) = self
                .shared
                .bell
                .wait_timeout(g, wait)
                .unwrap_or_else(|e| e.into_inner());
            g = next;
        }
    }
}

/// A head that nobody holds lets go of the daemon. The collecting threads keep the socket
/// alive, so dropping the last handle without shutting it down would leave the daemon with a
/// head it believes is watching and a socket that never reaches EOF - and `shutdown` joins.
impl Drop for Head {
    fn drop(&mut self) {
        if let Ok(mut c) = self.client.lock() {
            let _ = c.shut_down();
        }
    }
}

/// Read frames off the socket until the daemon ends the connection, folding them and acking what
/// was handled - and when the goodbye says the session is being handed over rather than ended, sit
/// back in the daemon that took it over and keep collecting there. The reader is `pump`, which hands
/// over a line this build cannot read instead of ending the connection: a bridge that exited on the
/// first unknown frame would look like a daemon that stopped answering.
fn collect(reader: Frames, shared: Arc<Shared>, client: Arc<Mutex<HeadClient>>, seating: Seating) {
    std::thread::Builder::new()
        .name(format!("mcp-fold-{}", std::process::id()))
        .spawn(move || {
            let mut reader = Some(reader);
            loop {
                let (tx, rx) = std::sync::mpsc::channel();
                let socket = reader.take().expect("a socket to pump");
                std::thread::Builder::new()
                    .name(format!("mcp-read-{}", std::process::id()))
                    .spawn(move || pump(socket, tx))
                    .ok();
                // A failed ack stops the acking, not the folding: a `Bye` may still be queued.
                // One per socket: a relinked head is writing to a fresh one.
                let mut acking = true;
                while let Ok(inbound) = rx.recv() {
                    let ack = match inbound {
                        Inbound::Frame(frame) => {
                            let seq = if let ServerFrame::Event(ref env) = frame {
                                let tap = shared.tap.lock().unwrap_or_else(|e| e.into_inner());
                                if let Some(tx) = tap.as_ref() {
                                    let _ = tx.send(env.clone());
                                }
                                Some(env.seq)
                            } else {
                                None
                            };
                            let ask = {
                                let mut g = shared.state.lock().unwrap_or_else(|e| e.into_inner());
                                g.fold(frame);
                                g.take_jobs_ask()
                            };
                            if ask {
                                let mut c = client.lock().unwrap_or_else(|e| e.into_inner());
                                let _ = c.list_jobs();
                            }
                            shared.bell.notify_all();
                            seq
                        }
                        // The connection stays up and the next frame is very likely readable, so
                        // the line is skipped and counted for `leticode_status`.
                        Inbound::Unreadable(_) => {
                            let mut g = shared.state.lock().unwrap_or_else(|e| e.into_inner());
                            g.unreadable += 1;
                            None
                        }
                    };
                    if let Some(seq) = ack.filter(|_| acking) {
                        let mut c = client.lock().unwrap_or_else(|e| e.into_inner());
                        // Acked after the fold, which is the head's obligation: a crash then
                        // costs a duplicate frame and never a silence.
                        acking = c
                            .ack(Ack {
                                seq,
                                rendered: 1,
                                filtered: 0,
                            })
                            .is_ok();
                    }
                }
                // The pump ended. A handover is the session surviving its daemon, and the head's
                // job is to survive it with it; anything else is the end of the connection.
                let handover = shared
                    .state
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .handover
                    .take();
                let next = match handover {
                    Some(h) => sit_back_in(&shared, &client, &seating, &h),
                    None => Err(String::new()),
                };
                match next {
                    Ok(socket) => {
                        reader = Some(socket);
                        continue;
                    }
                    // `why` is empty for the ordinary ending, which the block below says with
                    // `WENT_AWAY` when the daemon said nothing. A handover the daemon promised and
                    // did not deliver is its own sentence: the holder hears that the daemon broke
                    // the promise, not that a goodbye arrived.
                    Err(why) => {
                        if !why.is_empty() {
                            shared
                                .state
                                .lock()
                                .unwrap_or_else(|e| e.into_inner())
                                .closed = Some(why);
                        }
                        break;
                    }
                }
            }
            // The connection is over: after a `Bye`, or at EOF, which nothing else reports.
            {
                let mut g = shared.state.lock().unwrap_or_else(|e| e.into_inner());
                if g.closed.is_none() {
                    g.closed = Some(WENT_AWAY.to_string());
                }
            }
            shared.bell.notify_all();
            run_closed_hook(&shared);
        })
        .ok();
}

/// The socket a head collects from, decoded. Named because the relink's two helpers spell it.
type Frames = letibot_sessionlog::wire::FrameReader<std::os::unix::net::UnixStream>;

/// What it takes to seat this head in a daemon again, in the capacity it first sat in: the same
/// identity, the same caps, the same placement. A head that came back as a watcher after an update
/// would be unable to answer the cards it was hired to answer; one that came back able to decide
/// would be deciding when it was told not to. The client-side half of that (`watch_only`, which is
/// what refuses a `say` on a watched session) lives on the `Head`, which a relink does not rebuild.
struct Seating {
    worktree: PathBuf,
    session: String,
    can_decide: bool,
    identity: String,
    placement: Option<Placement>,
}

/// The caps a bridge head asks for. One function because a relinked head must declare exactly what
/// it declared the first time: `can_decide` decides whether the daemon counts this socket as
/// somebody who will answer a card, and the queue lane says how its prompts are delivered.
fn head_caps(can_decide: bool) -> Caps {
    Caps {
        can_decide,
        row_bodies: true,
        // This head sends prompts on the queue lane, so it says so: a daemon echoes the name
        // back only when it reads the field.
        features: vec![letibot_sessionlog::FEATURE_QUEUE_PROMPT.to_string()],
        ..Caps::default()
    }
}

/// The daemon said this session is being handed over to another build. Sit the head back in the
/// daemon that holds it now, which is the one the re-exec started: the deploy's own gap is a couple
/// of seconds, and the daemon that binds the socket is the launcher's, not this one's, so this asks
/// for the link rather than placing a daemon. [`RELINK_PATIENCE`] is the wait; when it runs out the
/// daemon broke the promise it made, and the holder is told that in those words.
fn sit_back_in(
    shared: &Arc<Shared>,
    client: &Arc<Mutex<HeadClient>>,
    seating: &Seating,
    build: &str,
) -> Result<Frames, String> {
    {
        let mut g = shared.state.lock().unwrap_or_else(|e| e.into_inner());
        g.relinking = true;
    }
    shared.bell.notify_all();
    let deadline = Instant::now() + RELINK_PATIENCE;
    loop {
        match reopen(seating, shared, client) {
            Ok(socket) => {
                {
                    let mut g = shared.state.lock().unwrap_or_else(|e| e.into_inner());
                    g.relinking = false;
                    g.updates += 1;
                    g.pending_update = Some(build.to_string());
                }
                shared.bell.notify_all();
                return Ok(socket);
            }
            Err(why) => {
                if Instant::now() >= deadline {
                    let mut g = shared.state.lock().unwrap_or_else(|e| e.into_inner());
                    g.relinking = false;
                    return Err(format!(
                        "the daemon said this session was being handed over and did not come back \
                         within {RELINK_PATIENCE:?}: {why}"
                    ));
                }
                std::thread::sleep(RELINK_RETRY);
            }
        }
    }
}

/// Attach this head to the daemon holding its session and take over the socket behind `client`. The
/// seq the head stopped at is asked for, not a fresh snapshot: the store is the same one, so the
/// numbering is too, and a daemon that cannot serve from there answers with a snapshot anyway
/// (`Hub::attach`'s RESYNC). The two lists the daemon's frames do not carry - the board and the
/// running jobs - are asked for again, exactly as a fresh attach asks for them.
fn reopen(
    seating: &Seating,
    shared: &Shared,
    client: &Arc<Mutex<HeadClient>>,
) -> Result<Frames, String> {
    let (d, named) = crate::tools::daemon_for_session(
        &seating.worktree.to_string_lossy(),
        &seating.session,
        seating.placement.as_ref(),
    )?;
    let since = shared.state.lock().unwrap_or_else(|e| e.into_inner()).seq;
    let (next, hello, socket) = HeadClient::attach(
        &d.socket,
        &named,
        since,
        HEAD_KIND,
        &seating.identity,
        head_caps(seating.can_decide),
    )
    .map_err(|e| said(&d.socket, e))?;
    let wrong_seat = {
        let mut g = shared.state.lock().unwrap_or_else(|e| e.into_inner());
        g.fold(hello);
        // The daemon behind this socket has been asked nothing about this session's jobs.
        g.jobs_in_flight = true;
        g.session != named
    };
    *client.lock().unwrap_or_else(|e| e.into_inner()) = next;
    let mut c = client.lock().unwrap_or_else(|e| e.into_inner());
    if wrong_seat {
        // The daemon seated this head somewhere else than the session named, which is what
        // `Head::seated_on` corrects on a fresh attach; the same move, without the wait, since the
        // fold thread cannot hold the state while it waits.
        let _ = c.switch(&seating.session, 0);
    }
    let _ = c.list_todos();
    let _ = c.list_jobs();
    drop(c);
    Ok(socket)
}

fn run_closed_hook(shared: &Shared) {
    let hook = shared
        .on_closed
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .take();
    if let Some(f) = hook {
        f();
    }
}

/// The sentence a refused attach gets: the daemon's own reason when it gave one, and the
/// socket it came from either way, because the usual cause is looking in the wrong folder.
fn said(socket: &Path, e: ClientError) -> String {
    match e {
        ClientError::Refused(reason) => format!(
            "the daemon on {} refused the attach: {reason}",
            socket.display()
        ),
        other => format!("attaching to {}: {other}", socket.display()),
    }
}

/// The session a bare attach lands on - the daemon's own choice, which for a daemon that has
/// just started is the one session it opened eagerly. A bridge that started the daemon uses
/// this rather than minting a second one: one brief is one conversation.
pub fn open_default(d: &Daemon) -> Result<String, String> {
    let (mut client, hello, _reader) = HeadClient::attach(
        &d.socket,
        "",
        0,
        HEAD_KIND,
        IDENTITY,
        Caps {
            can_decide: false,
            ..Caps::default()
        },
    )
    .map_err(|e| said(&d.socket, e))?;
    let id = match hello {
        ServerFrame::Hello { session_id, .. } if !session_id.is_empty() => session_id,
        // A daemon holding nothing live serves the bare attach as a control connection, which is
        // named no session: there is nothing to have landed on, and saying so beats returning an
        // empty id a caller would take for one.
        ServerFrame::Hello { .. } => {
            let _ = client.detach();
            return Err(format!(
                "the daemon on {} holds no live session: there is nothing to attach to until one \
                 is made",
                d.socket.display()
            ));
        }
        other => return Err(format!("expected Hello, got {other:?}")),
    };
    let _ = client.detach();
    Ok(id)
}

/// Make a session in this daemon and hand back its id. `NewSession` does not switch, so
/// this is a control connection that creates and leaves, and the head that will hold the
/// session attaches afterwards: the socket a head holds must be that session's from frame one.
pub fn create_session(d: &Daemon, title: &str) -> Result<String, String> {
    create_session_in(d, title, &d.workspace.display().to_string())
}

/// The same, with the tree the session is about named: a review's session stands in the pull
/// request's own worktree, which is not the daemon's workspace.
pub fn create_session_in(d: &Daemon, title: &str, workspace: &str) -> Result<String, String> {
    create_session_as(d, title, workspace, None, "")
}

/// The same, with an id the caller already wrote down (a package's owner row and branch
/// `pk/<sid8>/<name>` exist before the session does), and the name a failed state says, since *it
/// was opened* reads differently for a package and a review's tree.
pub fn create_session_as(
    d: &Daemon,
    title: &str,
    workspace: &str,
    id: Option<&str>,
    what: &str,
) -> Result<String, String> {
    create_session_under(d, title, workspace, id, what, None)
}

/// [`create_session_as`] with the session that ASKED for this one: a bridge serving a Claude Code
/// conversation makes a worker for it, and a session that says nothing about who asked is drawn as
/// that person's own. `None` is the operator opening one.
pub fn create_session_under(
    d: &Daemon,
    title: &str,
    workspace: &str,
    id: Option<&str>,
    what: &str,
    parent: Option<&str>,
) -> Result<String, String> {
    create_session_named(d, IDENTITY, title, workspace, id, what, parent)
}

/// [`create_session_under`] under a named identity, which is what the daemon files as the new
/// session's ORIGIN: the bridge's own makes a package, and any other - head-api's `librechat:` -
/// makes it the operator's own (`SessionOrigin::of_opener`).
#[allow(clippy::too_many_arguments)]
pub fn create_session_named(
    d: &Daemon,
    identity: &str,
    title: &str,
    workspace: &str,
    id: Option<&str>,
    what: &str,
    parent: Option<&str>,
) -> Result<String, String> {
    let (mut client, rx) = control_client(d, "create", identity)?;
    client
        .new_session_under(title, workspace, id, parent)
        .map_err(|e| e.to_string())?;
    await_created(&mut client, &rx, what)
}

/// A stored session brought back into a daemon that is up and holds none of it: the same
/// control connection [`create_session_under`] makes, then `ResumeSession`. A rejection is the
/// daemon's own sentence, prefixed with `what` when the caller named one.
pub fn resume_session_under(d: &Daemon, session: &str, what: &str) -> Result<String, String> {
    let (mut client, rx) = control_client(d, "resume", IDENTITY)?;
    client.resume_session(session).map_err(|e| e.to_string())?;
    await_created(&mut client, &rx, what)
}

/// The control connection: no seat, and only the frames that give it one. A daemon whose last
/// session closed stays up holding none and serves this bare attach; this socket claims no
/// session, so it cannot break the rule that a head's socket is its session's from frame one.
fn control_client(
    d: &Daemon,
    tag: &str,
    identity: &str,
) -> Result<(HeadClient, std::sync::mpsc::Receiver<Inbound>), String> {
    let (mut client, hello, reader) = HeadClient::attach(
        &d.socket,
        "",
        0,
        HEAD_KIND,
        identity,
        Caps {
            can_decide: false,
            ..Caps::default()
        },
    )
    .map_err(|e| said(&d.socket, e))?;
    client.seated_by(&hello);
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::Builder::new()
        .name(format!("mcp-{tag}-{}", std::process::id()))
        .spawn(move || pump(reader, tx))
        .ok();
    Ok((client, rx))
}

/// What a daemon up on this socket says it holds, read over the same bare attach
/// [`control_client`] makes: `Some(false)` when it answered and holds no live session,
/// `Some(true)` when it holds one, `None` when it would not say.
///
/// This is the one read that answers *may this daemon be stopped without ending somebody's
/// session*. `None` is not `false`: a daemon that refuses the attach, or answers with anything but
/// a `Hello`, has said nothing about what is in it.
pub fn daemon_holds_a_session(d: &Daemon) -> Option<bool> {
    let (mut client, hello, _reader) = HeadClient::attach(
        &d.socket,
        "",
        0,
        HEAD_KIND,
        IDENTITY,
        Caps {
            can_decide: false,
            ..Caps::default()
        },
    )
    .ok()?;
    let held = match &hello {
        ServerFrame::Hello { sessions, .. } => sessions.iter().any(|s| s.live),
        _ => return None,
    };
    let _ = client.detach();
    Some(held)
}

/// Ask the daemon on this socket to stop, and wait for the socket to go: the half of a rebuild
/// that ends the process running the older build. `true` is "it left".
///
/// A daemon still accepting when the patience runs out is LEFT ALONE and this says `false`: the
/// caller then joins it, which is the service it always gave, on a build one behind. Stopping a
/// daemon that will not stop would be a restart loop, and a start that fails is worse than a
/// start on an older build.
pub fn stop_daemon(d: &Daemon, who: &str, patience: Duration) -> bool {
    let Ok((mut client, _hello, _reader)) = HeadClient::attach(
        &d.socket,
        "",
        0,
        HEAD_KIND,
        who,
        Caps {
            can_decide: false,
            ..Caps::default()
        },
    ) else {
        return false;
    };
    if client.stop(0, who).is_err() {
        return false;
    }
    let deadline = Instant::now() + patience;
    while Instant::now() < deadline {
        if !crate::daemon::is_up(&d.socket) {
            return true;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    false
}

/// What the daemon answered a session-creating request with: the id it gave, or why not.
fn await_created(
    client: &mut HeadClient,
    rx: &std::sync::mpsc::Receiver<Inbound>,
    what: &str,
) -> Result<String, String> {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err("the daemon did not answer the new-session request within 30s".into());
        }
        match rx.recv_timeout(left) {
            Ok(Inbound::Frame(ServerFrame::Sessions { created, .. })) => {
                let _ = client.detach();
                return created
                    .ok_or_else(|| "the daemon answered a new-session with no id".to_string());
            }
            Ok(Inbound::Frame(ServerFrame::Rejected { reason, .. })) => {
                let _ = client.detach();
                return Err(if what.is_empty() {
                    reason
                } else {
                    format!("{what}: {reason}")
                });
            }
            Ok(Inbound::Frame(ServerFrame::Bye { reason })) => {
                return Err(format!("the daemon closed the connection: {reason}"));
            }
            Ok(_) => continue,
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                return Err("the daemon did not answer the new-session request within 30s".into());
            }
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                return Err("the daemon closed the connection".into());
            }
        }
    }
}

#[cfg(test)]
mod tests;
