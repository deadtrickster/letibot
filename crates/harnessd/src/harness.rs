//! The loop: submit, stream, parse a tool call, execute it, append the result, resubmit.
//!
//! ```text
//!   user item ──append──> ledger ──submit──> stream ──parse──> items
//!        ▲                                                       │
//!        │                                              tool calls?
//!        │                                                 │        └── no ──> reply
//!   ToolResult item <──transcript_item── ToolRuntime::invoke ── yes
//! ```
//!
//! Item ids are minted by two rules, so [`CapturingSink`] reads the id off the event - and the row
//! with it, from the same event, so a head's copy of a row never depends on a second list being in
//! the same order. A failed turn commits nothing, so the salvage notice is a plain user item. Tool
//! results are appended in call order: GLM's template sorts them so, and any other order rewrites
//! bytes in the KV cache.

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::file_stamp::{Followed, follow as follow_the_file};
use letibot_dialect::StablePrefix;
use letibot_sessionlog::event::{TodoEntry, TodoStatus as WireTodoStatus};
use letibot_sessionlog::hub::{CommandKind, Hub};
use letibot_sessionlog::{LogSink, SessionEvent, ToolLogSink};
use letibot_tokencore::store::TodoItem;
use letibot_tokencore::store::{
    JobRecord, SessionRecord, StablePrefixRecord, Store, StoredSession, TodoStatus,
};
use letibot_tokencore::{Vocab, ledger::hex as hex32};
// The same hash `letibot_tokencore::store` content-addresses a stable prefix with, taken
// directly rather than through a helper there: the fingerprint is over the FROZEN text,
// and only this crate knows what the live half of the prompt is.
use letibot_tools::authorise::{
    AuthorisationTrail, BreakerState, DenialNotice, DenialSink, Reach, Speaker, Utterance,
};
use letibot_tools::builtins::intent::{self as intent_tools, IntentLedger, IntentSink};
use letibot_tools::builtins::todo::{TodoBoard, unfinished_plan, unfinished_plan_naming};
use letibot_tools::exec::monitor::Monitors;
use letibot_tools::{
    AdjudicatedGate, Adjudicator, Gate, GateCall, HostBackend, NoBoundary, Registry, Role, Tool,
    ToolRuntime, roles,
};
use letibot_transcript::{SystemOrigin, ToolCall, TranscriptItem, UserPart};
use letibot_turn::{
    CompactionOutcome, Endpoint, EventSink, Harvest, OverrunPlan, PrefixWitness, Session,
    SteeringMessage, SteeringSource, TailPlan, TailSplit, TurnEngine, TurnEvent, TurnFailure,
    TurnMetrics, TurnOk, fold_rolling, local_no_tail_because, plan_cut, plan_fold, plan_fold_split,
    plan_tail, summarise_first_half, tail_because, tail_budget, tail_split_of,
};
use sha2::{Digest, Sha256};

use crate::config::{AdjudicatorChoice, Config, GateWiring, ReportedUsage, Seat};
use crate::dialect::Wiring;
use crate::jobwatch::{BackgroundKind, JobCompletion, JobWatchSink, JobWatchers};
// `is_writable` is a trait method; the backend's own answer is only reachable
// with the trait in scope.
use letibot_tools::ExecBackend as _;
// Same reason: `ProcessHost::monitors` is the trait's, and a backend's monitors
// are only reachable with it in scope.
use letibot_tools::ProcessHost as _;

/// How many of the operator's own utterances the trail carries. The bound is small because the
/// sentence that authorised an action is nearly always the last one or two, and the denominator
/// travels separately, so a short trail cannot read as a complete one.
const TRAIL_UTTERANCES: usize = 12;

/// How many relatives' boards a brief is scored against, and how many rows in all: the corpus is
/// read once a round, and a tree of twenty children is not a corpus worth the wait.
const KIN_MAX: usize = 8;
const ROWS_MAX: usize = 48;

/// How far back the walk goes, and how many utterances the trail holds: the only reader takes the
/// last `TRAIL_SCAN`, so anything older was held for the life of the session and never read.
pub(crate) const TRAIL_SCAN: usize = 60;

/// The longest an utterance travels verbatim, matching `Utterance::operator`'s own rule: a
/// truncated authorisation that reads as complete is worse than a missing one, so a clipped one
/// says it was clipped. It is also how much is stored.
pub(crate) const UTTERANCE_CHARS: usize = 600;

/// How many ledger rows a resume announces between progress ticks: a tick per row overflowed a
/// head's queue and demoted it, so the restore's own progress bar was killed by the events carrying it.
const FILLING_STRIDE: usize = 64;

/// How many transcript rows one store transaction writes, and it is the store's own chunk: one
/// chunk here is exactly one `BEGIN IMMEDIATE`, so a committed chunk, a tick of the carry's
/// `Filling` line and the `persisted` count all mean the same rows.
const PERSIST_CHUNK: usize = letibot_tokencore::store::Store::APPEND_CHUNK;

/// Which question a compaction door is answering. Two questions share `Config::at_the_wall`'s
/// arithmetic and differ in exactly one gate, which is why they are one body with a parameter rather
/// than two functions with copied thresholds: `Tidy` reads `auto_compact`, `Refused` never does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum WallWhy {
    Tidy,
    Refused,
}

/// What one user turn produced.
#[derive(Debug, Clone)]
pub struct Reply {
    /// The visible text of the last generation. Empty is a legitimate answer for a
    /// turn that only called tools and then stopped, and it is reported as empty
    /// rather than as the tool output.
    pub text: String,
    /// One entry per submission - so a turn that called three tools has four.
    pub metrics: Vec<TurnMetrics>,
    pub rounds: usize,
    pub tool_calls: usize,
    /// The output was cut short but is usable. Never folded into success.
    pub truncated: bool,
}

impl Reply {
    /// The `f_keep` (`cached / what the previous turn left in the cache`) for every submission this
    /// reply cost, shorter than `metrics` when a submission had no cached entry: those are dropped
    /// rather than reported as 0.0 or 1.0.
    pub fn f_keep(&self) -> Vec<f64> {
        self.metrics.iter().filter_map(|m| m.f_keep()).collect()
    }

    /// `f_sim` - cached over *this* prompt, per submission. Falls as the
    /// conversation grows; see `TurnMetrics::f_sim`. Never compare it to a
    /// `f_keep` threshold.
    pub fn f_sim(&self) -> Vec<f64> {
        self.metrics.iter().filter_map(|m| m.f_sim()).collect()
    }
}

/// The warning code for a session whose workspace no longer exists.
const WORKSPACE_GONE: &str = "workspace_gone";

/// The warning code for a `[skills] pin` naming nothing this box holds: said at open, once, so a
/// typo does not read as a pin that took effect.
pub(crate) const SKILLS_PIN: &str = "skills_pin";

/// The warning code for a `[queue] mute` name matching no repository of the workspace.
pub(crate) const QUEUE_MUTE: &str = "queue_mute";

/// The warning code for a session that runs unconfined as designed: a `leticode` seat asks for no
/// boundary, and this session seats no shell for a wide one to wrap. Said once by the top-level
/// session. Routine: a disclosure.
const UNCONFINED_SESSION: &str = "unconfined_session";

/// The warning code for a boundary that was asked for and could not be built. The session is
/// refused on every platform, and says so before anything runs.
const BOUNDARY_ABSENT: &str = "boundary_absent";

/// The warning code for a session whose shell was withheld because this box has no cgroup to give
/// a command a lifetime. Said once, by the top-level session, with the cause and the fix.
const SHELL_WITHHELD: &str = "shell_withheld";

/// What a boundary needs on this platform, for a refusal that names it.
#[cfg(target_os = "macos")]
const BOUNDARY_NEEDS: &str = "a sandbox-exec profile the startup probe measures refusing a \
    read of a canary, a write outside the checkout and the network.";
#[cfg(not(target_os = "macos"))]
const BOUNDARY_NEEDS: &str = "a delegated cgroup v2 subtree and a usable unprivileged namespace \
    boundary (bwrap: `apt install bubblewrap`, or point `LETIBOT_BWRAP` at it).";

/// The warning code for a session whose tools run on another machine - where its tree is,
/// the branch that comes back, and what stayed here.
const REMOTE_PLACEMENT: &str = "remote_placement";
/// A VM boot that queued for a slot, or was given a load-scaled deadline.
const VM_BOOT: &str = "vm_boot";

/// "workspace gone", in one sentence - said when a session opens or wakes on a workspace that
/// no longer exists.
fn workspace_gone(workspace: &std::path::Path) -> String {
    format!(
        "workspace gone: `{}` no longer exists (a retired worktree, or a checkout moved or \
         removed), so nothing this session runs can work there",
        workspace.display()
    )
}

/// What a person's confirmed `allow-all` stands on, in the words they are told when it lands: the
/// SUBSTRATE's fact, never the point's name. `bounded` is what the session's commands run inside -
/// a guest, or the boundary the substrate was built with.
///
/// One phrase for the three doors that disclose a confirmed `allow-all` (`Harness::move_point`,
/// the `--mode allow-all` flag arm, the stored-row disclosures at open), so none can claim
/// nothing confines a session that runs in a sandbox. The point moves what is asked; only the
/// substrate confines what a command reaches.
pub(crate) fn consent_stands(bounded: bool) -> &'static str {
    if bounded {
        "with the boundary it runs inside still standing"
    } else {
        "on this box, with nothing confining it"
    }
}

/// Whether a program's head sent a frame, as the daemon knows the connection. A head that has gone
/// is not one: the line it left behind is read as typed.
pub(crate) fn a_programs_head(hub: &Hub, head: &str) -> bool {
    hub.kind_of(head)
        .is_some_and(|kind| !crate::waiting::a_persons_head(&kind))
}

/// Settle an ask for the `allow-all` a session already stands at on a person's word: there is
/// nothing left to consent to. False when the ask is for anything else. The one answer for the
/// session's own reader and for the hub's door while a turn holds that reader.
pub(crate) fn settle_if_in_force(
    hub: &Hub,
    asked: letibot_tools::mode::Mode,
    at: letibot_tools::mode::Mode,
    from_head: &str,
    client_request_id: &str,
) -> bool {
    use letibot_tools::mode::Mode;
    if asked.name != Mode::ALLOW_ALL.name || at.name != Mode::ALLOW_ALL_HERE.name {
        return false;
    }
    hub.push_frame(letibot_sessionlog::protocol::ServerFrame::ModeSettled {
        session_id: hub.session_id(),
        req_id: format!("{from_head}:{client_request_id}"),
        client_request_id: client_request_id.to_string(),
        name: at.name.to_string(),
        applied: true,
        answer: "nobody".into(),
        said: format!("this session is already at `{}`", at.name),
    });
    true
}

/// The last failed turn's request, kept so `/retry` can re-ask it exactly as it stood
/// without adding a user row, notice row or steering text to the transcript.
///
/// The OUTPUT CAP is deliberately not in it. A cap is the budget of the round about to run, not
/// part of the request's shape: a cheap wake's round runs at `CHEAP_WAKE_TOKENS` and a `/retry` of
/// it is a full turn, which owes the answer the cheap round was never sized to give. What a
/// re-issued round must keep is the SHAPE the transcript's rows were made under - the system, the
/// tool schemas, the thinking switch - which is why `thinking` stays.
#[derive(Clone)]
pub(crate) struct RetryRequest {
    pub system: String,
    pub tools_json: Vec<String>,
    pub thinking: Option<bool>,
    pub turn_id: Option<String>,
}

/// One session: the engine, the transcript, the tools, the log and the store.
pub struct Harness {
    cfg: Config,
    /// The right to append to this session's transcript, claimed at open and given back on drop. A field
    /// because the claim is a LIFETIME and not a permission check: it is what a second process's open is
    /// refused by. `None` with no store, and for a session whose live copy is elsewhere.
    _writer: Option<crate::writer::Claim>,
    /// The close this session was opened out of, when a stop closed it before this open: the
    /// owner row's word for why. Read at the open, because [`crate::restart::closed_by_a_stop`]
    /// is only true until the open writes the row back to `live` - and it is what tells a restart
    /// that this session's records were settled by a stop rather than interrupted by a dying
    /// daemon, so nothing of the gone one's is brought back for it.
    closed_by_a_stop: Option<String>,
    /// The daemon's mode rows, written by [`Harness::move_mode`] (a root's, which is the
    /// project's too) and [`Harness::move_session_point`] (a seat's, which is the session's
    /// alone) and nothing else.
    mode_store: std::sync::Arc<std::sync::RwLock<crate::modes::ModeStore>>,
    /// The worktree and branch this session's work must end up on, for a `task_start` child, and `None`
    /// for every other session. Read as a turn ends, so a dirty tree is told once and the turn goes on.
    /// Set by the spawn, because the placement is the runner's fact.
    deliverable: Option<deliverable::Deliverable>,
    /// When the prompt this turn is serving arrived, carried across its rounds: `run_turn_steered` runs
    /// INSIDE the round loop, so the `TurnStarted` a head times from fires once per round and the clock
    /// restarted. A turn is one prompt, so its start belongs to the prompt and not to a round.
    turn_began_ms: Option<u64>,
    /// Whether a PROMPT is in flight: the span the two clock functions bracket. The activity's `Turn` is
    /// deliberately the same span, because the engine's events fire per round and a turn derived from
    /// them would drop to quiet at every boundary. Set and cleared in those two functions alone.
    prompt_in_flight: Arc<AtomicBool>,
    /// Whether the shared tail is running a turn on this harness: the gate on `begin_turn_clock`, and
    /// why that is not a clock in its own right. `system_update` reaches `run_rounds` outside any turn,
    /// and a clock started there would never be cleared.
    turn_open: bool,
    /// The threads a round's calls run on, reused for this harness's life: a command's parent is a
    /// THREAD, and one that exited after its call took a backgrounded job with it.
    call_pool: turns::CallPool,
    /// When a call that does not keep its own foreground clock (`bash` does) is moved to the
    /// background, counted from the model's proposal: `[exec] foreground_seconds` while
    /// `auto_background` is on, `None` when it is off.
    background_after: Option<Duration>,
    /// The server thread answers the head's `Settings` from the registry, so
    /// what is running is what the pane shows.
    session_registry: Arc<letibot_sessionlog::registry::Registry>,
    /// Who a subagent's permission card says is asking, and the root it is posted to: its
    /// adjudicator's own words. `None` is a session that asks as itself.
    asks_as: Option<letibot_sessionlog::event::SubagentAsk>,
    /// The daemon's subagent journal, which is how a plan knows a child is still running: whether a
    /// child is running is not a fact any board holds. Shared, because it is the DAEMON's record, so a
    /// child this session started and one a peer started are one fact.
    tasks: Arc<crate::tasks::TaskJournal>,
    /// Where the mode came from, for the settings row: the project store or
    /// the daemon's flag/default. Decided at open and not kept by `Config`.
    mode_source: String,
    /// Whether this session's point is its OWN choice or one it inherited from its parent. A
    /// session that chose keeps it when its parent widens (`follow_its_parent`); one that never
    /// chose follows its parent both ways. A root's is always its own: nothing holds it.
    point_is_own: bool,
    engine: TurnEngine,
    /// The counter this session's standing notes are measured with: a field rather than a read of
    /// `self.engine`, because the notes pane reads on the server's thread. It tracks the engine wherever
    /// the engine moves, so a session that changed weights measures notes it now speaks.
    note_vocab: Arc<Vocab>,
    /// The skills this daemon loaded, which the prompt's index is composed from and the page's
    /// rows are read off - the same `Arc` the `skill` tool and the dashboard hold, so a pane and a
    /// prompt cannot list two different corpora.
    skills: Arc<letibot_tools::builtins::skill::SkillRegistry>,
    /// The policy skills this session holds, shared with the runtime's call hook so the rules are
    /// delivered once whichever door delivers them.
    policy_held: crate::policy_skills::Delivered,
    session: Session,
    /// Shared, because the operator's run does not run on this harness's thread: a `!` line is handed to
    /// a thread of its own and invokes through THIS runtime, since one exec host per session is a fact.
    /// The gate sits behind its own mutex for exactly this reason.
    runtime: std::sync::Arc<ToolRuntime>,
    hub: Arc<Hub>,
    store: Option<Store>,
    /// The corpus sink, kept beside the gate's own copy: an operator's own call is not a decision the
    /// gate took, so nothing in the gate would write it, and it must still land in the same corpus.
    corpus: Option<std::sync::Arc<dyn letibot_tools::CorpusSink>>,
    transcript_id: String,
    /// The stable prefix this transcript was built with: on a resume the session's own, not the one
    /// this daemon would render now. Compaction forks with it for the same reason a resume keeps it,
    /// since rewriting message 0 forces a full cold re-prefill.
    prefix: StablePrefix,
    /// The prompt this BUILD composes for the session - the instructions, the seat's overlay and the
    /// session's own paragraph, with the standing notes as they were at the last open or rebuild.
    /// Never sent: [`Harness::prefix`] is what the model reads. This is the half a stale check and a
    /// base rebuild compare against, so `cfg.system` can stay the honest answer to "what is this
    /// session speaking" (the pinned bytes) without losing the question "what would this build
    /// compose now".
    base_system: String,
    /// Tier 3 of the prompt in force: session-volatile lines placed after the shared prefix and
    /// the tool schemas. Kept beside `prefix` rather than in it so the stable-prefix id is shared.
    late_system: String,
    /// What the model has been told of the files and lines behind `late_system`.
    late_told: late_pin::Told,
    /// The late tier's lines that come from no file, as this process composes them.
    late_lines: Vec<String>,
    /// The store's content address for [`Harness::prefix`]. Empty when there is no
    /// store, and never read in that case - compaction is refused before the id
    /// would be used.
    prefix_id: String,
    /// How many ledger rows have reached the store.
    persisted: usize,
    /// When each announced row happened, by item id: the `ts` the log's `TranscriptAppended`
    /// carried, kept until the row is stored. The store writes it as the row's `created_at`, so a
    /// fence the live stream drew and the same fence history replays read one clock and not two.
    row_times: std::collections::HashMap<String, u64>,
    system_updates: u64,
    /// The turn this harness last started. A failure has to name one.
    last_turn_id: String,
    /// Read at open time from the backend, the gate and the seated schemas, so the
    /// adjudication disclosure is a reading rather than a claim. See [`GateWiring`].
    wiring: GateWiring,
    /// True only while [`Harness::compact`] is running its summary turn. See the
    /// context-wall check in `run_rounds` for why that turn must be exempt.
    compacting: bool,
    /// Whether the conversation was just folded into a record, so the next turn begins on one. Read
    /// at the turn's end as the `steer_` input's `after` and taken there, so it describes one
    /// turn rather than the rest of the session.
    folded: bool,
    /// Where the abandoned-call sweep stopped last time, so it reads the turn that was added rather
    /// than the whole conversation after every turn.
    swept_calls: crate::harness::turns::SweptCalls,
    /// Where the provider last counted this conversation: the anchor the wall's resident count is
    /// rolled forward from, with `cfg.ledger_scale` as the pair `measure_resident` computed. `None`
    /// with a scale set is one this session did not measure, and it keeps the old ratio reading.
    wall_anchor: Option<WallAnchor>,
    /// The newest round that prefilled anything, as tokens per second of prompt: what a fold's new
    /// base costs to read again, said once per fold. `None` until a round reports a prefill, because
    /// a rate nobody measured is worse on that line than the token count alone.
    prefill_rate: Option<f64>,
    /// What this conversation's door was last seen to hold of it: `(authority, cached_tokens)`, and
    /// `None` for a door that has never served it - which is the state a model switch leaves, and the
    /// one the estimated prefill bar is for. See the `prefill_estimate` module.
    door_cache: Option<(String, u64)>,
    /// The last round's own report of this conversation - see [`ReportedUsage`]. What
    /// `measure_resident` estimates from while no round has measured the ledger's ratio. The
    /// transcript is checked where it is read, so a fork retires it rather than rolling it onto a
    /// base it never counted.
    reported: Option<ReportedUsage>,
    /// How this daemon RENDERS a prompt: the dialect's template and the tool-schema serialiser. One
    /// renderer, so the prefix a re-seat writes and the prefix a fresh session writes cannot drift.
    render: std::sync::Arc<Wiring>,
    /// The prerequisites this session's wiring supplies and the classes it seats, read once at open.
    /// What `/mode` checks a new point against, so a move the open would have refused is refused the
    /// same way rather than taken and then failing on its first call.
    supplies: Option<(Vec<letibot_tools::mode::Prereq>, letibot_tools::mode::Seats)>,
    /// `Some` when this harness was rebuilt from the store rather than opened fresh.
    /// The daemon prints it; a head is told through the log, by the rows themselves.
    resumed: Option<ResumeReport>,
    /// What moved under this conversation at open, kept for `lifecycle_open`/`lifecycle_reseat`:
    /// the event is asked when this session's LAYERS first exist, which is after the harness is
    /// built, so the fact has to outlive the open. See `Harness::announce_lifecycle`.
    lifecycle_facts: letibot_plugin::lifecycle::Stale,
    /// What `open` decided that the operator would otherwise learn a turn later, for a session that
    /// was NOT resumed. A one-shot started `--mode allow-all` ran at `writes allowed` because the
    /// project store said so, and the note saying so went into a report nobody printed.
    open_notes: Vec<String>,
    /// A title this harness derived and the daemon has not yet published. See
    /// [`Harness::take_new_title`].
    new_title: Option<String>,
    /// The `!` sequence: how many of the operator's own shell lines this session
    /// has run. The `call_id` of each is `bang-<n>`, minted here because - unlike the
    /// door - no head chooses one: the head sends the line and the daemon owns the run.
    bang_seq: u64,

    /// The worker's serialization state for this session's operator runs: whether one is in flight on
    /// its own thread, and the lines parked behind it. The same `Arc` the dispatch arm reads, so the
    /// round boundary's pickup and the worker's settle arm answer one question from one place.
    bang: Option<std::sync::Arc<crate::bangrun::State>>,

    /// Who said what, so the gate's adjudicator can see what authorised an action.
    /// Fed at every append, because the provenance is only knowable there.
    trail: Arc<TrailMirror>,
    /// What this session's harness HOLDS, restated at every append. Atomics, because the reader is the
    /// memory watchdog's thread and the writer is this one: a lock here would be a lock a turn holds,
    /// taken from the census.
    footprint_gauges: Arc<crate::footprint::Gauges>,
    /// The last question this session asked a person, and the answer it got: filled by the session's
    /// own `HeadQuestioner` and read back by the round loop, which is the one place a tool result is
    /// appended. The person's half is written there and not by the tool.
    asked: crate::answers::AskLog,
    /// The calls this session's gate admitted without asking anybody, waiting to be said. The gate runs
    /// inside the runtime, off this struct, so it hands the sentence over: `flush_gate_admissions`
    /// writes one row per notice at a round boundary, where no row lands between a call and its result.
    gate_admissions: std::sync::Arc<std::sync::Mutex<Vec<String>>>,
    /// What the usage poll has told this session and the notices it has not yet written. Kept
    /// here, not on the watcher, because every publish re-watches and a new watcher must not
    /// say a threshold again.
    usage_said: std::sync::Arc<std::sync::Mutex<usage::UsageSaid>>,
    /// The price window each door this session has shown was last in, by door, so a turn of the
    /// window is said once. The STATE and the instant it ends - never the words, which are a
    /// rendering of it that moves on the clock's own thresholds (a weekday named while the end is
    /// over a day away, only the hour nearer). Seeded by the first look, which says nothing: a
    /// session that opened mid-window was not told it started.
    price_said: std::sync::Mutex<
        std::collections::BTreeMap<String, Option<letibot_provider::pricing::Price>>,
    >,
    /// The session's todo list, shared with the tool that writes it. The harness is the persister:
    /// `flush_todos` compares the board's version with the last one it handled and writes.
    todos: Arc<TodoBoard>,
    /// The board version this harness last persisted and announced.
    todos_version: u64,
    /// The questions the heads were last told this board waits on the operator for: each is announced
    /// once when asked and once when settled. Seeded from the board at open, so a restart does not
    /// re-announce and the settings row carries the state to a head that attaches.
    asks_said: Vec<(String, String)>,
    /// The row the last plan-check named, so the check keeps asking about THAT row rather than
    /// whatever happens to head the queue now. See `unfinished_plan_for`: the choice is sticky, and
    /// this is the one field that remembers it.
    nag_choice: Option<String>,
    /// The plan-check's clock as the daemon holding it last read it: the numbers a `nag_` layer is
    /// handed. Written by `Sessions` before the turn a check runs in, because the clock is its own.
    nag_clock: letibot_plugin::nag::Clock,
    /// When the operator last ADDED a row, so a layer may tell the check their row earned from the
    /// repeat it does not want. Cleared by the delivery that answers it.
    operator_added_at: Option<Instant>,
    /// The interval a `nag_` layer asked for. `Sessions` clamps it to the config's bounds and arms
    /// the clock with it - the bounds are the clock's, and the clock lives there.
    nag_next: Option<Duration>,
    /// The last plan-check was SAID FOR THE RECORD - it named no act, so `nag_turn` published
    /// the line and ran no turn. Whoever holds the clock takes this to record the delivery it would
    /// have recorded, since the shared tail never ran. Taken, so one check is not said twice.
    nag_for_the_record: bool,
    /// The stale-prompt sentence the model has already been told, so it is told ONCE. The decision is
    /// the person's and it stares at them from their own head. Compared by text, so a different
    /// sentence is told again, and cleared by the fork that re-seats.
    stale_told: Option<String>,
    /// The monitor findings this session has been told, by [`Finding::key`] - the actions it has
    /// already met. Read beside the store's own record, which is what survives a restart.
    monitor_told: std::collections::BTreeSet<String>,
    /// The prompt an automatic reseat last failed onto, by fingerprint: the same target is not
    /// tried again before every turn, only a prompt that moved since.
    auto_reseat_refused: Option<String>,
    /// The door this session puts the warmth question to when a re-seat is about to spend a
    /// cold prefill. `None` is the door the session's own route implies
    /// (`crate::prefix_cache::for_session`); `Some` is the seam — a test's door, or a caller with
    /// a probe of its own wired in.
    prefix_cache: Option<Arc<dyn crate::prefix_cache::PrefixCache>>,
    /// The reading taken when this daemon announced a restart, for the turn that notice opens.
    /// The card must go on the same answer the re-seat is decided on, and the notice's own rows are
    /// not in the probe's body, so one reading serves both.
    restart_read: Option<crate::prefix_cache::Reading>,
    /// What the operator said about a stale prompt whose cache the door still held warm, by
    /// target fingerprint. It is why the question is asked ONCE per target, and why their yes is
    /// not lost: it makes the turn that follows re-seat without asking again.
    prefix_warm_answer: Option<(String, wall::WarmAnswer)>,
    /// The stale target a session that asks last had its cache probed for, so the probe runs
    /// once per target and a warm answer leaves the card alone.
    pub(crate) cold_probed: Option<String>,
    /// The operator chose to wait for the next compaction to re-seat a stale prompt.
    reseat_at_compaction: bool,
    /// The head as the last turn sent it, for the one line that says where this turn's parts from
    /// it. `None` until the first turn of this process has been watched; on a resume the first
    /// watch compares against the bytes the previous daemon left, since the head and the late tier
    /// both come out of the store.
    prompt_sent: Option<prefix_watch::Sent>,
    /// A rules-text move this session was NOT carried onto: the target it is about, the line that
    /// tells the model what the new wording says, and whether it has been told. A new target
    /// replaces it, so a second build before the fold is said as well.
    rules_move: Option<wall::RulesMove>,
    /// Resumed a conversation that has rows and no recorded late tier: this build's tier is what
    /// it sends, and there is nothing to compare the bytes with. Said once, on the first turn.
    late_unpinned: bool,
    /// A fork whose rows are not all stored yet - sealed by [`Harness::seal_fork`]
    /// once they are.
    unsealed_fork: Option<UnsealedFork>,
    /// This turn's metrics, as it runs - begun and closed by the turn tail, fed
    /// by the round loop. See `crate::instruments`.
    pub(crate) meter: crate::instruments::TurnMeter,
    /// The context wall this session is waiting out, from the hit to the first token that answers it
    /// (or until the turn ends): the row `window_full.ttft` is written from it. See `window_full`.
    pub(crate) wall_hit: Option<window_full::WallHit>,
    /// The encoder and error signal. Always constructed and always attached  -
    /// measuring costs nothing and `Verification::NoEncoder` is a state whose
    /// reason is ours rather than the model's.
    intent: Arc<IntentLedger>,
    /// What the next step boundary will inject: intent findings, monitor firings.
    /// Shared with the session's [`HubSteering`].
    injected: Arc<Mutex<VecDeque<String>>>,
    /// A subagent's per-directory `AGENTS.md`, handed over the first time a tool touches that
    /// directory (`crate::harness::guidance`). This session's own reading and never shared: it is
    /// one tree read by one child, and a root session reads none of it this way.
    guidance: crate::harness::guidance::Guidance,
    /// What a round handed back to its steering, shared with every `HubSteering` this harness builds,
    /// so a message handed back by a failed or interrupted round outlives the round.
    handed_back: Arc<Mutex<VecDeque<SteeringMessage>>>,
    /// Which of this session's rows deliver a pending intent, and the mark each carries into the
    /// store in the commit that stores it. See [`intents::Marks`].
    intents: intents::Marks,
    /// Whether the turn in flight was stopped by an interrupt, shared with every `HubSteering` for
    /// `handed_back`'s reason and read once, when the turn ends: a stopped turn rings no wake.
    stopped: Arc<AtomicBool>,
    /// Whether the round in flight is STALLED: its model server has said nothing past the
    /// slow-notice threshold, set by the round's silence watch and cleared per attempt. Shared
    /// with every `HubSteering`, which takes a plain `/models` line up mid-round only while it
    /// is set, cutting the stalled round as `now` would.
    stalled: Arc<AtomicBool>,
    /// The unsaved buffers the prompt in flight carried, shared with every `HubSteering`. A mark
    /// this turn's reply makes is anchored to this text, not the file on disk, and it is cleared
    /// when the turn ends.
    unsaved: Arc<Mutex<Vec<crate::citations::Buffer>>>,
    /// This session's monitors, when the backend can start processes.
    monitors: Option<Arc<Monitors>>,
    /// This session's connection to the box's room, when there is a coordinator and this session may
    /// speak in it. Two of its three duties are the harness's own moments (the beat starts and stops
    /// with the turn clock); this field is what keeps the connection alive for the session's life.
    room: Option<Arc<crate::room::link::SessionRoom>>,
    /// The `room` tool's side of [`Harness::room`]: filled when the connection is made, at the open or
    /// by a later pass.
    room_late: Arc<crate::room::link::LateRoom>,
    /// How to connect, kept while there is no link so the room pass can retry once the coordinator is
    /// up. `None` for a session that may not speak in the room.
    room_connector: Option<crate::room::link::Connector>,
    /// The asks a row of this session's board has carried, so the pass takes back only those.
    asks_carried: std::collections::BTreeSet<u64>,
    /// This session's presence facts, written at the harness's own moments and sent by the link.
    seat: Arc<crate::room::seat::SeatCell>,
    /// Shared with [`HubSteering`] so a firing reaches the model exactly once,
    /// whether it is picked up mid-turn or between turns by [`Harness::wake`].
    monitor_cursor: Arc<AtomicUsize>,
    /// The tool event sink, wrapped in the intent encoder. One for the session
    /// rather than one per round: constructing the decorator is what declares the
    /// encoder, and the call_id→name map inside it spans a turn.
    tool_sink: JobWatchSink<IntentSink<ToolLogSink>>,
    /// The session's background-job watcher, when the backend can start
    /// processes. Fed by the sink as backgrounded results pass; stopped when the
    /// backend closes.
    job_watch: Option<Arc<JobWatchers>>,
    /// The session's children, as the thing that owns their lifecycle: the same `Arc` the tool registry
    /// and `job_watch` hold, because a second runner would hand out handles its sibling cannot collect.
    /// Stopping is the session's business, so an interrupt has to reach the runner on this thread.
    subagents: Arc<dyn letibot_tools::builtins::task::TaskRunner>,
    /// The merge-queue reviews this session is hosting: who is reviewing what, and what they handed in.
    /// The child's verdict arrives HERE and not in its prose, since a child that answers without calling
    /// `review_verdict` has judged nothing and leaves the row for the queue to ask again.
    reviews: Arc<letibot_tools::builtins::verdict::ReviewDesk>,
    /// The daemon's Claude Code reviewers (`claude -p`) - what the review pool polls instead
    /// of a session runner when a project's `[queue.claude]` says its reviewers are those runs.
    claude: Arc<crate::mergequeue::review::claude::Runs>,
    /// Every gatekeeper child this session has started: a settlement naming one is the review's, not
    /// news for this session's model, and is dropped from the notices. `wake` serves the reviews first,
    /// so by the time the notices are built the verdict is already written onto the row.
    gatekeepers: std::collections::HashSet<String>,
    /// What this session's model is owed about the children a restart brought back: one `[restart]`
    /// line per child that was resumed or could not be. Filled by `restore_after_restart` at open and
    /// said by the next turn the session takes.
    restart_notices: Vec<String>,
    /// This session's MCP servers, reconciled by `/mcp` and at turn start.
    mcp: crate::mcp::Live,
    /// What a driving head did to this session's board, said by the next turn the session takes.
    board_notices: Vec<String>,
    /// Handles of ended jobs a restart notice says. Marked delivered once that notice's row is
    /// stored, so a daemon that dies first leaves them for the next one.
    restart_owed: Vec<String>,
    /// The jobs a restart kept and this open took back or found lost, for the restart notice.
    kept_jobs: Vec<crate::kept_jobs::Taken>,
    /// Whether this harness has said its workspace is gone - once, at the first wake
    /// that found it so.
    workspace_gone_said: bool,
    /// Whether this harness has said the launcher's late scope answer (`late_scope`).
    late_scope_said: bool,
    /// The turn running now was woken only by passing-by room talk: thinking off, a small cap,
    /// and silence is its expected end, never nudged.
    pub(crate) cheap_turn: bool,
    /// The monitor names live at the last [`Harness::sync_monitor_records`], sorted.
    monitors_seen_live: Vec<String>,
    /// The queue entries this session's model has been told about, so each is said once per daemon. One
    /// set for both kinds, because an entry has one `evidence` string and a second telling would be
    /// about the same row.
    gate_told: std::collections::HashSet<String>,
    /// The outage the retry ladder is in, if any - one per endpoint, told ONCE when it ends.
    /// See [`Outage`] for why the row is written at the end and not per attempt.
    outage: Option<Outage>,
    /// The doors this session has SENT a prompt to, as `MessagesBackend::authority()` spells one.
    /// The whole of what this daemon knows about a door's cache, and the only thing a line about
    /// "uncached" may rest on: a prefix cache belongs to a door, so a door that has never been sent
    /// this session's prompt holds none of it. Filled where a round goes out, read by the switch
    /// that would spend the prefill. Not persisted - after a restart this build says nothing about
    /// a door rather than guessing.
    doors_sent: std::collections::BTreeSet<String>,
    /// The background warm-up a switch started for the door it landed on. One at a time:
    /// a prompt or a newer switch cancels it, and dropping the harness leaves its flag set.
    warm: Option<warm::WarmUp>,
    /// Rolling compaction's chunk summaries: the piece in flight and the session's pauses.
    rolling: rolling::Rolling,
    /// The cloud provider the turns go to, when the session has one. `None` is
    /// the local server through the engine's own `/completion` path - unless
    /// [`Harness::key_wanted`] is set, which is a provider with no key yet.
    provider: Option<Box<dyn letibot_backend::MessagesBackend>>,
    /// Which of the box's server queues this session's requests join: `interactive` while somebody
    /// is waiting on the answer. Read at every request - see [`crate::waiting`].
    waiting: crate::waiting::PersonWaiting,
    /// The ending this round's failure has decided on, for a door that never sent a first
    /// byte and has spent its own bound. `judge_the_round` says it in place of the ladder's, which
    /// counted none of those sends. Round state: `take_the_round` clears it on the way in, so a
    /// sentence decided for one round cannot be attached to a later one.
    first_byte_ending: Option<String>,
    /// The ending for a round whose door was not there at all - refused, no route, or a name
    /// that does not resolve. Kept apart from `first_byte_ending` because the two say opposite
    /// things about the same silence (a bound that ran out, and an address with nothing behind it),
    /// and the fallback's notice reads the difference. Round state, cleared the same way.
    connect_ending: Option<String>,
    /// The last failed turn's request, kept for `/retry`. Cleared when the next turn
    /// succeeds or a new prompt starts.
    retry_request: Option<RetryRequest>,
    /// The last turn ended on Claude Code's `--max-turns`, which `/retry` continues.
    claude_cap_hit: bool,
    /// Claude Code's background tasks, listed beside the process host's jobs.
    claude_tasks: Arc<crate::claude_engine::tasks::Tasks>,
    /// The self-hosted door that is out, while the turn waits it out.
    provider_down: Option<comeback::Down>,
    /// Claude turns the API dropped in a row: the index of the next wait.
    claude_drops: usize,
    /// The daemon's provider-trouble notices that still stand, by door: shared, so a request or a
    /// probe that answers in one session lifts the notice in every session on that door.
    provider_troubles: std::sync::Arc<comeback::ProviderTroubles>,
    /// The failed request the round about to run asks again: taken by `rounds` for its first round.
    retry_round: Option<RetryRequest>,
    /// `/retry` re-asks the failed request as it stood, so no steering text may join it.
    retry_quiet: bool,
    /// What this session's provider has learned about pictures: the bytes it refused, and the
    /// models that take text only. The session's own, so a refusal here never re-renders another
    /// session's history, and on its row so a restart keeps it.
    pub(crate) picture_marks: std::sync::Arc<std::sync::Mutex<letibot_provider::marks::Marks>>,
    /// A provider chosen and not yet usable, because no key for it resolves. It is not a refusal at
    /// open, which would kill the daemon before a head could attach; the first turn asks for the key on
    /// the masked secret card, saves it to providers.toml (0600) and builds the provider.
    key_wanted: Option<crate::config::ProviderConfig>,
    /// The context window Claude Code reported for the model it is running, which is the engine's
    /// number and not `cfg.context_window`; `None` until its stream names one.
    claude_window: Option<u64>,
    /// The same for Codex: `modelContextWindow` from its `thread/tokenUsage/updated`.
    codex_window: Option<u64>,
    /// The local server's own context window, kept from before the first switch to a provider so
    /// `/models local` can put it back. `Option<Option<u64>>`: never switched against switched away from
    /// a server with no window, and only one of those should restore anything.
    local_window: Option<Option<u64>>,
    /// What `/models local` returns to: the daemon's own server, vocabulary and dialect, captured at
    /// open before any switch moved them. A return needs a record rather than a re-derivation.
    own_server: OwnServer,
    /// The same fact, shared with the subagent runner, so a child spawned `model: "local"` plans its
    /// compaction against the daemon's server window rather than the cloud model's number the parent
    /// carries. Written wherever `local_window` is written.
    local_window_cell: Arc<std::sync::Mutex<Option<Option<u64>>>>,
    /// This session's point, as it stands now, shared with the subagent runner. A cell because the
    /// runner holds a clone of this config taken at open, and `/mode` moves the point without touching
    /// that clone, so a child spawned after a move would come up at the old point.
    point_cell: Arc<std::sync::Mutex<letibot_tools::mode::Mode>>,
    /// The ceiling a child's point is held under: its parent's live point, resolved at every open of
    /// a child. `None` for a root session.
    parent_point: Option<trees::Ceiling>,
    /// The model this session switched away from, kept until a round proves the new one works, so a
    /// switch that fails says how to go back. Without it the operator had to remember what the session
    /// had been on and type it back by hand.
    switch_back: Option<SwitchBack>,
    /// A model switch that arrived while a prompt was in flight, waiting for that prompt to end. A
    /// field and not a hub queue, because the request is answered the moment it is taken and what is
    /// left is one act at one moment. A queue would let two switches stack.
    pending_switch: Option<PendingSwitch>,
    /// A fold for a move onto a smaller window failed on every door that could write it: a
    /// `[fallback]` candidate that needs one is skipped rather than folded again every turn.
    move_fold_failed: bool,
    /// The model a `[fallback]` move is leaving because it refused: it does not write the fold
    /// that move needs.
    refused_door: Option<String>,
    /// What `providers.toml` was the last time this session's rows were computed from it: the gate
    /// of [`Harness::follow_providers`], seeded at open beside the first publish. Per session, since
    /// each harness publishes its own rows from its own read of the file.
    providers_seen: Mutex<Option<crate::file_stamp::Stamp>>,
    /// What `providers.toml` was the last time this session's DOOR was read from it: the gate of
    /// [`Harness::follow_door`], seeded at open beside `providers_seen`. Its own cell, not the
    /// rows' one: each follow consumes a move for its own act, and a shared gate would let the
    /// picker's open quietly eat the move the wall was waiting for.
    door_seen: Mutex<Option<crate::file_stamp::Stamp>>,
    /// What the running client was last seen to be built from, as the file describes the door: the
    /// record behind [`Harness::follow_the_client`], since a client says nothing about its key or
    /// its protocol. Seeded at open beside `door_seen`, and re-seeded by every follow that reads
    /// the file; a `/models` switch moves the door NAME with it, which is how a record left behind
    /// by one is re-seeded rather than acted on.
    door_built: Mutex<Option<DoorFacts>>,
    /// The `leticode.toml` files this session's deadlines and picture caps were last read from: the
    /// gate of [`Harness::follow_leticode`]. Seeded from the daemon's own read, so a session opened
    /// after an edit still follows it.
    leticode_seen: crate::config::LeticodeRead,
    /// The one "when to switch?" a turn in flight may have open, and the cell its answer and the
    /// pending line's shortcuts reach the running turn through - see `harness::switch_ask`.
    switch_ask: Arc<SwitchAsk>,
    /// Read-only verb answers refreshed whenever a fact they read moves, so the hub's immediate
    /// handler can answer a head while this turn is blocked in a call or a card.
    head_answers: Arc<std::sync::RwLock<head_slash::HeadAnswers>>,
    /// Points `/mode` moved from the hub's immediate handler, to fold into this harness at its
    /// next safe point: the gate and project row already moved at the door.
    immediate_modes: Arc<Mutex<Vec<letibot_tools::mode::Mode>>>,
    /// A command file's `allowed-tools`, held to while the turn that file started runs.
    turn_tools: Option<crate::commands::ToolRules>,
    /// The turn the daemon owes after it moved this session off a model that was out: the notice that
    /// opens it, built where the refusal is and taken where a turn ends. Ending the turn on the refusal
    /// was half an answer, so the work goes on in a new turn. At most one, or a chain would ping-pong.
    fallback_continuation: Option<String>,
    /// This turn IS the automatic continuation a fallback earned - set while it runs, so
    /// [`Harness::fall_back_from`] moves the session to the next name without arming a second
    /// continuation. See `fallback_continuation` for why the bound exists.
    continuation_of_fallback: bool,
    /// The model a `[fallback]` move took this session off, while the move still stands. A move
    /// made for money is not a life sentence: the way home opens when a call on that account
    /// SUCCEEDS, never on a probe - a marked account is never sent a call it cannot pay -
    /// so it opens on a sibling door, another session, or the operator's own `/models` line. Asked
    /// again by `reconsider_the_fallback_home` at a turn boundary; a pick clears it.
    fallback_home: Option<String>,
    /// The run of provider troubles this session is in: the kind of the last one, and how many of
    /// that kind in a row. Carried so the event says *the fourth timeout* rather than *a timeout*, and
    /// so a fallback policy can count what the wire is told.
    trouble_kind: String,
    trouble_count: u32,
    /// The session's plugin host, once the daemon has one: the same live `Arc` the `plugin` tool asks
    /// through, handed over because the tool is seated at open and the host when the daemon opens the
    /// session. `None` in a session the daemon did not open, where scaffold and build still work.
    plugin_slot: Arc<std::sync::Mutex<Option<Arc<crate::plugins::PluginHost>>>>,
    /// The model this session is running on, as its children read it: the one slot the runner
    /// holds (`HarnessTaskRunner::live_model`), written by `set_provider_now` on every switch so a
    /// child with no model named follows a fallback's move instead of inheriting the model the
    /// session opened on - which, when that was a dead account, is the model it just left.
    live_model: Arc<std::sync::Mutex<Option<crate::config::ProviderConfig>>>,
    /// The model this session's turns ACTUALLY go to now, in the spelling `provider_line` gives:
    /// written by every door that moves the model, read by the `harness` view's
    /// `[session model]` disclosure. The disclosure slot itself is filled once at open with the
    /// CONFIGURED precedence, which no switch moves - without this cell the line a seat acts on
    /// would name the config, not the door.
    model_door: crate::facts::ModelDoorSlot,
    /// The model this session's SUBAGENTS run on, when the operator chose one
    /// (`/models NAME --subagents`): the slot the runner holds (`HarnessTaskRunner::subagent_choice`),
    /// seeded from the session row at open so a restart brings the choice back. `None` = no choice,
    /// and then a spawn reads the tree's `[subagents] model`.
    subagent_choice: Arc<std::sync::Mutex<Option<String>>>,
    /// This session's children as its own tree holds them: the handles it started and whether each
    /// thread has ended. The one place a per-child fact (a model to move, a queue to tell) can be
    /// enumerated from, since a finished child's hub may outlive its thread.
    tree_slots: children::TaskSlots,
    /// The daemon's running-children allowance, as the runner admits through it: the SAME `Arc`, so
    /// the number `/subagents` moves is the number the next spawn is measured against. This is the
    /// one fact about children that is the session's rather than the config's, and it is held here
    /// because both of its doors - the verb and the settings row - are this struct's.
    admission: std::sync::Arc<admission::Admission>,
    /// The mode confirmation a head asked for and nobody has answered
    /// (`PROTOCOL_VERSION` 54, B8). One per session: a second ask supersedes it.
    mode_confirm: Option<PendingModeConfirm>,
    /// The map the last compaction left: the ids the new base names and `recall` opens. One handle,
    /// shared with the runtime's tool, so the ids a model is shown are the ids it can read.
    recall: Arc<letibot_tools::Recall>,
    /// What the next fork's note carries below the record: one line per unit a compaction evicted,
    /// taken by [`Harness::fork_onto`] and written into the base it makes.
    recall_map: Vec<letibot_turn::evict::Unit>,
    /// The park a usage limit put this session in: the turn it stopped is owed again at
    /// `until_ms`, by the daemon's own clock. See `harness::limit`.
    limit_park: Option<limit::LimitPark>,
    /// Turns the provider refused in a row, and when the last one was. The plan-check backs off
    /// on it, since every check is a turn the provider will refuse too. A landed round clears it.
    refused_run: (u32, Option<std::time::Instant>),
    /// The models this session has been told are limited, and when each lifts - the fact a fallback
    /// list is filtered by, so a switch never lands on a model that is limited too.
    limited: limit::Limited,
    /// The way back a limit-driven switch earns: the model it left, and when that one may answer again.
    limit_return: Option<limit::LimitReturn>,
    /// Early re-tries of a parked request: how many were refused in this run of parks, and the
    /// park the one in flight was taken from. See [`limit::Probing`].
    limit_probing: limit::Probing,
    /// The row a park episode owes the transcript once a round is taken, built by
    /// [`Harness::a_round_answered`] and written at the resumed turn's end by
    /// [`Harness::resume_after_limit`]. Not persisted: a row never written is not worth recovering,
    /// and one that were could be written twice.
    limit_record: Option<String>,
    /// The limit state as last written to the session row, so an unchanged state is not rewritten.
    limit_saved: Option<String>,
    /// The status row's limit words, shared with the activity source: `paused until 21:02:27 UTC`,
    /// or `glm limited until 21:02:27 UTC, on deepseek`.
    limit_row: Arc<std::sync::Mutex<Option<String>>>,
    /// The `limit_decide` layer's open episodes. See `harness::limit_hook`.
    limit_episodes: limit_hook::Episodes,
    /// The head `ask_user_question` reaches, shared so the limit hook asks the same person.
    question_slot: limit_hook::QuestionSlot,
    /// The shadow watching this session: off unless providers.toml `[shadow]` turns a job on.
    shadow: crate::shadow::Slot,
    /// The regex nudge a turn end held back for the shadow's turn_end verdict.
    shadow_held: Option<String>,
    /// The turns whose monitor has not answered: what each check was told, so its verdict's findings
    /// and a proposed note can be read against the answer they are about.
    turn_monitors: crate::shadow::overreach::Pending,
    /// How far the shadow's position count has read: the index reached and the rows counted.
    shadow_counted: (usize, u64),
    /// How far a persistent shadow has been fed the rows: the next index to feed.
    shadow_fed: usize,
    /// The shadow as the gate's corpus sink reaches it, filled once the shadow opens.
    shadow_cell: crate::shadow::permission::Cell,
    /// Whether the shadow answers relayed reads for this (main) session, and its breaker.
    shadow_answering: Arc<crate::shadow::permission::Answering>,
    /// What the during job's trigger has seen.
    shadow_during: crate::shadow::during::Clock,
    /// The shadow this session's cards are offered to: its own when it is an oracle, else the one
    /// its tree's ROOT handed down through [`Parts`] - a child has no shadow of its own. `None` is
    /// every box with `[shadow]` off.
    pub(crate) tree_shadow: Option<crate::shadow::TreeShadow>,
}

/// A confirmation of `allow-all` waiting for a person: the daemon's half of the card another head's ask
/// raised. The `asked` list is the rule and not bookkeeping - the card went to those heads and only
/// they can answer it, which makes *the bridge never consents for itself* structural.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingModeConfirm {
    /// The id the asker's own `client_request_id` was turned into; the card and the settle
    /// frame are correlated by it.
    pub req_id: String,
    /// The asker's own request name, echoed back on the settle so that head can stop waiting
    /// without having had to learn `req_id` first.
    pub client_request_id: String,
    /// The point being confirmed, as the asking head spelled it.
    pub name: String,
    /// The head ids the card was pushed to.
    pub asked: Vec<String>,
}

/// What a resume actually rebuilt, reported as numbers: the row count, the token count and the chain
/// head are the evidence that `resumed` is only the claim. The head is what makes two resumes of one
/// session comparable - if it differs, one of them is not the conversation the other was.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResumeReport {
    pub transcript_id: String,
    pub rows: usize,
    pub tokens: usize,
    pub head: String,
    /// Where the tools are confined - this session's own root, which is not
    /// necessarily the directory the daemon was started in.
    pub workspace: String,
    /// Anything about this resume the operator would otherwise find out later: a
    /// workspace that moved, a stable prefix that no longer matches the daemon's.
    pub notes: Vec<String>,
}

/// Why a shadow's session takes no turn: it is the record of another session's verdicts.
pub const SHADOW_READ_ONLY: &str = "this is a shadow's record, and it is read-only: its rows are \
     the verdicts of a second model on the session it watches. Talk to that session instead.";

/// The operator's message when they hand a skill over: `/skills NAME`, and the pane's Enter. The label
/// is the whole of it, because the body is somebody else's prose and a model that read it as the
/// operator's instruction would follow a text they merely pointed at.
pub fn skill_message(skill: &letibot_tools::builtins::skill::Skill, then: &str) -> String {
    // The base directory is the harness's line, not the skill's: a body naming `scripts/x.sh`
    // means a path under the skill's own folder.
    let dir = skill
        .base_dir_line()
        .map(|l| format!("{l}\n"))
        .unwrap_or_default();
    let mut text = format!(
        "[skill `{}`, from {} — the words below are the skill's, handed to you by the \
         operator]\n{dir}{}\n[end of the skill `{}`]",
        skill.name,
        skill.source.label(),
        skill.body.trim_end(),
        skill.name
    );
    let then = then.trim();
    if !then.is_empty() {
        text.push_str("\n\n");
        text.push_str(then);
    }
    text
}

/// The door a session is on, as `providers.toml` describes it: what a rebuild of the client would
/// be built from, and therefore what [`Harness::follow_the_client`] compares against the client
/// that is running. It carries no key - [`DoorFacts::key`] is a digest, so a rotated key is a move
/// without the key itself kept anywhere it could be printed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct DoorFacts {
    /// The door's name as the preset names it, so an alias is the entry it points at. The name is
    /// also what says whether a record describes the door now running (see `follow_the_client`).
    name: String,
    /// Whether the FILE is what says where this door is: an entry over a built-in, an entry naming
    /// no built-in, or a `[<name>] url` line that overrides the address (`keys::resolve` takes that
    /// url from the file alone, and it leaves the preset's origin at `BuiltIn`). `lookup` answers a
    /// name the file stopped naming with the BUILT-IN of that name, so this is what tells a deleted
    /// entry from a door the session was always on - and what keeps a conversation off a vendor's
    /// endpoint (see [`Harness::follow_the_client`]).
    from_file: bool,
    /// `HOST:PORT` a request would be posted to: the file's url override when it carries one, else
    /// the preset's url. Compared against [`letibot_backend::MessagesBackend::authority`], which
    /// every client derives from the very string it posts to.
    authority: String,
    /// Which client a build would pick for this door.
    protocol: letibot_provider::Protocol,
    /// The model id a build would send: this session's own when it carries one, else the door's
    /// default from the file. A session's model is a per-session choice, so a moved default does
    /// not move a live conversation - see [`Harness::follow_door`].
    model: String,
    /// A digest of the resolved key, `None` for a door that takes none.
    key: Option<[u8; 32]>,
    /// The window the file names for this door, when it names one.
    window: Option<u64>,
    /// The door's own `max_images`, when its entry says one: the most pictures one request to it
    /// carries. It is folded into the client `build_provider` builds and no client says it
    /// afterwards, so a session keeps the one it opened with until the client is built again.
    max_images: Option<usize>,
}

/// What a follow's read of `providers.toml` found. A file that cannot be read as doors at all is
/// the `Err` of [`read_door`], not one of these: it keeps everything, where these three are good
/// files with different things to say about one door.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum DoorReading {
    /// The name answers a door: what a rebuild of the client would be built from, with
    /// [`DoorFacts::from_file`] saying whether it is the FILE that names it.
    Here(DoorFacts),
    /// The file parses and NOTHING answers this name anymore: the entry was deleted, or renamed,
    /// and the name is not a built-in's either.
    Gone,
    /// The door is named and no key resolves for it. The session is sitting on a key card, which
    /// says that in its own place; this is not a fault of the file, and the window still follows
    /// because the file still says it.
    NoKey { window: Option<u64> },
}

impl DoorReading {
    /// The number to move `Config::context_window` to, when the file names one. A door the file no
    /// longer names leaves the number in force rather than inventing one.
    fn window(&self) -> Option<u64> {
        match self {
            DoorReading::Here(facts) => facts.window,
            DoorReading::NoKey { window } => *window,
            DoorReading::Gone => None,
        }
    }
}

/// `providers.toml` as a rebuild of `pc` would be built from it NOW. `Err` is a file the daemon
/// must not take a door from at all - it will not parse, or one of its entries is refused - which
/// is a different answer from a good file that stopped naming this door, and is why it is not a
/// `DoorReading`.
///
/// A door the file stopped naming is `Gone` only when NOTHING answers the name: `lookup` answers a
/// built-in's own name with the built-in, and [`DoorFacts::from_file`] is what says the file has
/// stopped describing it. Silently answering on a vendor's endpoint is the same failure this follow
/// exists to end, so [`Harness::follow_the_client`] keeps the door when the entry goes.
pub(crate) fn read_door(
    pc: &crate::config::ProviderConfig,
    file: Option<&std::path::Path>,
) -> Result<DoorReading, String> {
    // Asked first, and asked of the file rather than of the doors it gives: `Registry::read` folds
    // a file that will not parse into the built-ins UNSAID, so without this a broken file reads as
    // either "nothing changed" or "the door is gone" while the session quietly moves to a
    // compiled-in url. Same question and same sentence `follow_providers` asks for the rows.
    if let Some(why) = letibot_provider::registry::refused(file) {
        return Err(why);
    }
    let Ok(preset) = letibot_provider::registry::lookup(&pc.name, file) else {
        return Ok(DoorReading::Gone);
    };
    let cat = letibot_provider::catalogue::Catalogue::load();
    let window = preset.window(pc.model.as_deref(), &cat);
    let Ok(creds) = letibot_provider::keys::resolve(preset, pc.api_key.as_deref(), file) else {
        return Ok(DoorReading::NoKey { window });
    };
    // Either of the two ways the file puts an address on a door: the entry that defines it, or the
    // `[<name>] url` line that only overrides the built-in's address and leaves its origin alone.
    let from_file = creds.url.is_some()
        || matches!(
            preset.origin,
            letibot_provider::presets::Origin::Changed | letibot_provider::presets::Origin::Config
        );
    Ok(DoorReading::Here(DoorFacts {
        name: preset.name.to_string(),
        from_file,
        authority: door_authority(creds.url.as_deref().unwrap_or(preset.url)),
        protocol: preset.protocol,
        model: pc
            .model
            .clone()
            .unwrap_or_else(|| preset.default_model(&cat)),
        key: creds
            .has_key()
            .then(|| Sha256::digest(creds.key.as_bytes()).into()),
        window,
        max_images: preset.budget.images,
    }))
}

/// `HOST:PORT` of a door url, derived the way every client derives it from the string it posts to:
/// the scheme off, the path off, a port the url does not write left unwritten. So this answers
/// exactly as [`letibot_backend::MessagesBackend::authority`] does and the two can be compared.
pub(crate) fn door_authority(url: &str) -> String {
    url.split_once("://")
        .map(|(_, rest)| rest)
        .unwrap_or(url)
        .split('/')
        .next()
        .unwrap_or(url)
        .to_string()
}

/// A door's `max_images` as a row says it: the number, or `none` where the file dropped the line -
/// which, for a door the operator hosts, is the server's own count again.
fn cap_said(cap: Option<usize>) -> String {
    cap.map_or_else(|| "none".to_string(), |n| n.to_string())
}

impl Harness {
    /// `/mcp`, `/mcp reload`, `/mcp restart NAME` on this session's servers.
    pub fn mcp_verb(&mut self, verb: &crate::mcp::Verb) -> crate::slash::SlashReply {
        self.mcp.verb(&mut self.cfg, verb)
    }

    /// This session's store, or `None` for one opened with no durable half. The door `Sessions`
    /// needs to move the owner's lease on every turn: the lease is what
    /// an idle TTL is measured from, and a turn is the activity it is measured by.
    pub(crate) fn store(&self) -> Option<&Store> {
        self.store.as_ref()
    }

    /// The turn this harness last started, or empty before the first one. Empty is a real answer - a
    /// turn that failed while being set up never got an id - and a head treats it as the pane it is
    /// looking at, the only one that can be spinning then.
    pub fn last_turn_id(&self) -> &str {
        &self.last_turn_id
    }

    pub fn hub(&self) -> &Arc<Hub> {
        &self.hub
    }

    /// Which of the tools a message might name this session actually holds: read off the
    /// registry that was seated, so a sentence composed about a job names only the verbs the seat
    /// can call. Public because a test drives the same question through `Harness` alone.
    pub fn seat(&self) -> letibot_tools::runtime::Seat {
        letibot_tools::runtime::Seat::of_registry(&self.runtime.registry)
    }

    /// The cell the daemon fills with this session's plugin host. `Sessions::open_plugins` is the only
    /// caller, so the `plugin` tool asks the very stack the head's panes are drawn from: two hosts would
    /// be two answers to what is in force.
    pub fn plugin_slot(&self) -> Arc<std::sync::Mutex<Option<Arc<crate::plugins::PluginHost>>>> {
        self.plugin_slot.clone()
    }

    /// This session's plugin host, when the daemon has opened it.
    pub fn plugin_host(&self) -> Option<Arc<crate::plugins::PluginHost>> {
        self.plugin_slot
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// The project root this session's tools are confined to - the session's own,
    /// resolved from the store at open, not necessarily the directory the daemon
    /// started in. The `/mode` command keys the per-project store on it.
    pub fn workspace(&self) -> &std::path::Path {
        &self.cfg.workspace
    }

    /// The session's read door for the looks that run outside a tool call - a pane's, a
    /// condition's. It is the backend the model's file tools read through, so a look reads the tree
    /// the session stands in and not the daemon's own disk.
    pub fn look_view(&self) -> Arc<dyn crate::plugins::tool::Decides + Send + Sync> {
        Arc::new(crate::plugins::look::SessionView::new(
            self.runtime.backend.clone(),
        ))
    }

    /// Turn the guard model on or off on the running session, and read whether it gets a turn now.
    /// The gate is reached rather than a setting persisted, which is the difference from `/mode`:
    /// supervision decides only whether the model gets a turn, so nothing seated depends on it.
    pub fn supervising(&self) -> bool {
        self.gate().supervising()
    }

    /// The gate, locked: the runtime is shared with the operator's run thread and the gate is the one
    /// field that mutates in place. Reads and moves are momentary; a caller making a decision holds it.
    fn gate(&self) -> std::sync::MutexGuard<'_, Box<dyn letibot_tools::Gate>> {
        self.runtime.gate.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Reopen this session's refusal circuit breaker: every direction the gate had open, cleared,
    /// and the keys that were open come back so the answer can say what was lifted. WHO may ask is
    /// the caller's rule - it is a fact about the asker, not about the gate.
    pub fn reopen_breaker(&self) -> Result<Vec<String>, String> {
        self.gate()
            .reopen_breaker()
            .ok_or_else(|| "this session's gate keeps no circuit breaker".to_string())
    }

    // Point this session's guard at `endpoint`, build it and attach it: the `/supervise HOST:PORT`
    // override, not the normal path, which is `[gatekeeper] endpoint` read at daemon start. Nothing is
    // written here, because config is the operator's file and a rewrite would make an override permanent.

    /// Whether a sweep of this session could find anything at all: a row no earlier sweep has read,
    /// or a call still waiting for an answer. O(1), so a daemon holding hundreds of sessions can
    /// ask it of every one of them on a pass instead of walking their transcripts to find out.
    pub fn sweep_has_work(&self) -> bool {
        self.swept_calls.has_work(self.session.items.len())
    }

    /// When this session's transcript was last read by the sweep, or `None` for one no sweep has
    /// looked at yet - the fact the pass's slow cadence is measured from.
    pub fn swept_at(&self) -> Option<std::time::Instant> {
        self.swept_calls.last_swept()
    }

    /// Close out tool calls no round owns any more, and read the log to say why. The round loop is
    /// synchronous, so if this is running no round owns a call: the fact that we are here is the fact
    /// that the executor is gone, which needs no timeout. `NotRun`, because nothing ran and nothing failed.
    pub fn sweep_abandoned_calls(&mut self) -> usize {
        // THE DECISION IS A FREE FUNCTION, so it can be tested without a daemon, a model or a
        // socket. What is left here is the plumbing: read the log, build the rows, append them.
        let abandoned = self.swept_calls.sweep(self.session.items.as_slice());
        if abandoned.is_empty() {
            return 0;
        }

        let tail = self.stored_tail(12);
        let mut settled = 0;
        let mut results: Vec<TranscriptItem> = Vec::new();
        for (call_id, name) in abandoned {
            let payload = format!(
                "**no result — the executor is gone.**\n\n`{name}` (call `{call_id}`)                 \n\nThe call was dispatched and nothing ever answered it. The daemon's tool thread \
                 and the call's process were both gone by the time this was noticed, and the round \
                 had already ended, so there was nothing left to interrupt.\n\n{tail}",
            );
            results.push(TranscriptItem::ToolResult {
                call_id: call_id.clone(),
                name: name.clone(),
                outcome: letibot_transcript::ToolOutcome::NotRun {
                    why: format!(
                        "the executor for `{name}` disappeared before it answered; nothing ran"
                    ),
                },
                payload,
                edits: Vec::new(),
                origin: None,
                media: None,
                ran_ms: None,
                decision: None,
                blobs: Vec::new(),
            });
            settled += 1;
        }
        // And the head is told, including when the record could not be written: a close-out the store refused
        // must still be announced, or the spinner the sweep exists to end stays up.
        let named: Vec<String> = results
            .iter()
            .filter_map(|r| match r {
                TranscriptItem::ToolResult { call_id, name, .. } => {
                    Some(format!("`{name}` ({call_id})"))
                }
                _ => None,
            })
            .collect();
        match self.append_results(results) {
            Ok(()) => self.import_note(
                "calls_abandoned",
                format!(
                    "{settled} tool call(s) had no result and nothing left to answer them — the \
                     executor was gone and the round had ended: {}. Each is closed out as not run, \
                     with the stored transcript's tail on its row.",
                    named.join(", ")
                ),
            ),
            Err(e) => self.import_note(
                "transcript_store",
                format!(
                    "{settled} tool call(s) nothing will answer ({}) could not be closed out: {e}. \
                     They may still show as running.",
                    named.join(", ")
                ),
            ),
        }
        settled
    }

    /// Append rows the way the round loop does, so a swept call lands like any other.
    fn append_results(&mut self, results: Vec<TranscriptItem>) -> Result<(), HarnessError> {
        let bounded = self.bounded_items(&results);
        let results = bounded.as_deref().unwrap_or(&results);
        let mut sink = CapturingSink::new(self.hub.clone());
        self.session
            .append_items(&self.engine, results, &mut sink)?;
        self.reconcile(&mut sink, results);
        Ok(())
    }

    /// The rows with every tool result bounded at write, or `None` when all are already inside
    /// their cap. The one seam every append path goes through, so no writer can put a multi-megabyte
    /// body in the ledger and none has to remember the cap.
    pub(crate) fn bounded_items(&self, items: &[TranscriptItem]) -> Option<Vec<TranscriptItem>> {
        let mut out: Option<Vec<TranscriptItem>> = None;
        for (at, item) in items.iter().enumerate() {
            if let Some(bounded) = stored::bound_item(&self.runtime.spiller, item) {
                out.get_or_insert_with(|| items.to_vec())[at] = bounded;
            }
        }
        out
    }

    /// Move THIS session to another point, now, rather than from the next session: the gate needs a
    /// field write. The work is the prerequisite check the open would have run, re-run against what this
    /// session has, the standing grants dropped, and a model-decided point's supervision turned on.
    pub fn set_mode(&mut self, mode: letibot_tools::mode::Mode) -> Result<String, String> {
        self.set_mode_consented(mode, false)
    }

    /// `/mode`, with the operator's answer to the unconfined-`allow-all` question. A `yes` selects
    /// `Mode::ALLOW_ALL_HERE` only when the point asked for is `allow-all`, this session really has no
    /// confinement, and the substituted point passes `check` alone. It is not persisted.
    pub fn set_mode_consented(
        &mut self,
        mode: letibot_tools::mode::Mode,
        consented: bool,
    ) -> Result<String, String> {
        let said = self.move_point(mode, consented)?;
        // A person's word or a program's, and not the parent's: from here a parent that widens
        // does not take this back (see `point_is_own` and `follow_its_parent`).
        self.mode_source = "/mode, this session".into();
        self.point_is_own = true;
        Ok(said)
    }

    /// The move itself, and nothing about whose point it is: `set_mode_consented` for this
    /// session's own choice, [`Harness::widen_to_parent`] for one it inherits.
    fn move_point(
        &mut self,
        mode: letibot_tools::mode::Mode,
        consented: bool,
    ) -> Result<String, String> {
        let mut mode = mode;
        let mut vouched = false;
        if let Some((have, seats)) = &self.supplies {
            // A `consented` `allow-all` IS `ALLOW_ALL_HERE` - the point whose boundary is the
            // operator's word - on every box that is not a guest. The test is `on_this_box`, not
            // `have`'s `Confinement`: otherwise a box that can build a sandbox keeps the VM point
            // live while its row says `allow-all`, and every child is clamped out of the point.
            if consented
                && mode.name == letibot_tools::mode::Mode::ALLOW_ALL.name
                && self.on_this_box()
            {
                mode = letibot_tools::mode::Mode::ALLOW_ALL_HERE;
                vouched = true;
            }
            mode.check(have, *seats)?;
        } else if consented && mode.name == letibot_tools::mode::Mode::ALLOW_ALL.name {
            // No `supplies` means the open never ran the check - a session built by
            // a test harness. Consent cannot be honoured against a list nobody
            // computed, so it is refused rather than granted on a guess.
            return Err("this session did not record what it can supply, so an \
                        unconfined `allow-all` cannot be confirmed against it"
                .into());
        }
        self.within_parent(mode)?;
        // The boundary's network was decided when the seat was rendered, and the argv built then.
        // Probing again BEFORE the move lands is what keeps the two together: a point that keeps
        // the host's network after a narrowing is a boundary that outlived its decision.
        let reseated = self.reseat_network(mode)?;
        let dropped = self.gate().set_mode(mode)?;
        let mut said = format!("this session is at `{}` from the next call", mode.name);
        if vouched {
            // Said here and not only on the card: the banner, the log warning and this sentence are
            // what a person reads later, and what they say about confinement is the SUBSTRATE's
            // fact - a session that opened at a narrower point keeps the sandbox it opened with.
            said.push_str(&format!(
                " — {}, and this point stands on your confirmation",
                consent_stands(self.commands_are_bounded())
            ));
        }
        if dropped > 0 {
            said.push_str(&format!(
                " — {dropped} standing grant(s) taken under `{}` no longer apply",
                self.cfg.mode.name
            ));
        }
        if let Some(what) = reseated {
            said.push_str(&format!(
                "; the command boundary was measured again, because what a point seats is what a \
                 command gets: {what}"
            ));
        }
        // A move cannot rebuild the substrate: the backend, its view and its fence are built at
        // open. Said aloud, because "allow-all" would otherwise read as a promise about the
        // commands this session runs, and it is a promise about what it ASKS. Asked of the built
        // boundary, because a session that opened at a point admitting everything has none to keep.
        if self.runtime.backend.boundary().is_some()
            && mode.admits_everything()
            && !self.cfg.mode.admits_everything()
        {
            said.push_str(
                "; its commands keep the substrate this session opened with - only a restart gives \
                 it the unbounded one",
            );
        }
        if mode.decider == letibot_tools::mode::Decider::Model && !self.gate().supervising() {
            // The check above holds an oracle to be present at this point, so an
            // error here is a real one and not the ordinary "no `--oracle`".
            self.set_supervision(true)?;
            said.push_str("; the guard model now answers");
        }
        self.cfg.mode = mode;
        // And the spawn path's copy of it, which is a different object: the runner
        // holds `base`, cloned at open, and a child built from it would inherit the point
        // this session no longer holds. See `HarnessTaskRunner::point`.
        *self.point_cell.lock().unwrap_or_else(|e| e.into_inner()) = mode;
        // Bound first: the guard is held while `describe` runs, and the assignment
        // writes a field of the same struct the guard borrows through.
        let adjudicator = self.gate().describe();
        self.wiring.adjudicator = adjudicator;
        self.publish_settings();
        self.refresh_head_answers();
        Ok(said)
    }

    /// Every door that moves a point: check, move, then write. The session row is written after a
    /// move; the project row only for a root, so a point this session could not carry never
    /// becomes the project's. A write that fails leaves the move in force and says so.
    ///
    /// This is the door a PERSON's `/mode` goes through, and the project row is why that line is
    /// the operator's to type: what it writes is the point every later session in this checkout
    /// opens on. A seat's tool is [`Harness::move_session_point`].
    pub fn move_mode(
        &mut self,
        mode: letibot_tools::mode::Mode,
        consented: bool,
    ) -> Result<String, String> {
        let root = self.parent_point.is_none();
        self.move_and_record(mode, consented, root)
    }

    /// A `Mode` frame, by whose head sent it: a person's `/mode` records the project too, a
    /// program's (a bridge's start, head-api's route) moves this session alone. A head that has
    /// gone since it typed the line reads as a person's.
    pub(crate) fn move_mode_for(
        &mut self,
        head: &str,
        mode: letibot_tools::mode::Mode,
        consented: bool,
    ) -> Result<String, String> {
        if a_programs_head(&self.hub, head) {
            self.move_session_point(mode, consented)
        } else {
            self.move_mode(mode, consented)
        }
    }

    /// THIS session's point, moved and recorded against this session alone - no project row.
    ///
    /// [`Harness::move_mode`] writes the project's row because a root's point is the project's. A
    /// seat's `leticode_mode` steers one of many sessions in a tree and has not spoken for the
    /// checkout; writing the project row would hand its choice to every later session. The
    /// returned sentence says which of the two happened.
    pub(crate) fn move_session_point(
        &mut self,
        mode: letibot_tools::mode::Mode,
        consented: bool,
    ) -> Result<String, String> {
        let mut said = self.move_and_record(mode, consented, false)?;
        said.push_str(Self::SESSION_ONLY_NOTE);
        Ok(said)
    }

    /// The half a seat's `leticode_mode` says about scope: one session moved, the checkout's
    /// standing point untouched. One copy because the plain move and the restore share it.
    pub(crate) const SESSION_ONLY_NOTE: &'static str = ". Only this session: the project's standing \
        point is unchanged, and `/mode` in a head is what records it";

    /// `move_session_point` for a point this session had ALREADY been given: the seat that started
    /// it is putting back an `allow-all` the operator confirmed on it earlier. The one thing
    /// that differs is the instant written beside it - the original confirm's, not now - because a
    /// record that said "confirmed at the moment of the retry" would be a record of something that
    /// never happened, and `harness/open.rs` re-derives the confirmed point from that row.
    pub(crate) fn move_session_point_restored(
        &mut self,
        mode: letibot_tools::mode::Mode,
        when: &str,
    ) -> Result<String, String> {
        let mut said = self.move_and_record_at(mode, true, Some(when), false)?;
        said.push_str(Self::SESSION_ONLY_NOTE);
        Ok(said)
    }

    /// The move and the write, with the answer's own instant when there is one.
    fn move_and_record(
        &mut self,
        mode: letibot_tools::mode::Mode,
        consented: bool,
        record_project: bool,
    ) -> Result<String, String> {
        let when = (consented && mode.name == letibot_tools::mode::Mode::ALLOW_ALL.name)
            .then(letibot_flowy::seat::rfc3339_now);
        self.move_and_record_at(mode, consented, when.as_deref(), record_project)
    }

    /// The check, the move and the write, with the two things the doors above differ in: whether the
    /// PROJECT's row is written as well as this session's, and whether the answer beside the point
    /// carries an instant of its own (`Some`) rather than this moment (`None` with `consented`).
    fn move_and_record_at(
        &mut self,
        mode: letibot_tools::mode::Mode,
        consented: bool,
        when: Option<&str>,
        record_project: bool,
    ) -> Result<String, String> {
        let mut said = self.set_mode_consented(mode, consented)?;
        if let Err(e) = crate::modes::record_at(
            &self.mode_store,
            record_project.then_some(self.cfg.workspace.as_path()),
            &self.cfg.session_id,
            mode,
            when,
        ) {
            self.warn(
                "mode_unpersisted",
                format!(
                    "`{}` applies to this session now, but could not be recorded, so a restart \
                     will not bring it back: {e}",
                    mode.name
                ),
            );
        }
        if record_project {
            said.push_str(&format!(
                ". {} is at `{}` from every later session too",
                self.cfg.workspace.display(),
                mode.name
            ));
        }
        Ok(said)
    }

    /// The parent's point as it stands now, for a child; `None` for a root session.
    pub fn parent_mode(&self) -> Option<letibot_tools::mode::Mode> {
        self.parent_point.as_ref().map(trees::Ceiling::mode)
    }

    /// The point a spawn reads off this session: the cell `task` and the tree table both hold.
    #[cfg(test)]
    pub(crate) fn live_point(&self) -> letibot_tools::mode::Mode {
        *self.point_cell.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// What this point makes a confirmed command's network, and the probe that makes it the one
    /// that runs. `None` when the boundary already holds it, or nothing here is a view.
    fn reseat_network(&self, mode: letibot_tools::mode::Mode) -> Result<Option<String>, String> {
        use letibot_tools::exec::{boundary, seat};
        // A backend with no view of its own has no network of ours to decide, and the config read
        // below is this box's: a checkout on another machine must not be refused a move over it.
        if self.runtime.backend.boundary().is_none() {
            return Ok(None);
        }
        let Some(p) = self.cfg.perimeter.clone() else {
            return Ok(None);
        };
        let home = std::env::var_os("HOME")
            .map(std::path::PathBuf::from)
            .unwrap_or_default();
        let r = crate::perimeter::resolved(&self.cfg.workspace, &home)?;
        let view = p.render(
            &mode,
            "this machine",
            &seat::present_under(&home),
            &home,
            &letibot_tools::exec::seat::SecretEnv::default(),
        )?;
        self.runtime
            .backend
            .reseat_egress(boundary::egress_for(view.egress, &r))
            .map_err(|e| {
                format!(
                    "the command boundary was not measured again ({e}), so the point this session \
                     opens at is the one it keeps"
                )
            })
    }

    /// Refuse a point wider than the parent's: a child's point only narrows, and it is refused by
    /// name rather than clamped, so the asker learns what holds it.
    fn within_parent(&self, mode: letibot_tools::mode::Mode) -> Result<(), String> {
        match self.parent_mode() {
            Some(parent) if !mode.no_wider_than(parent) => Err(format!(
                "`{}` is wider than this session's parent, which is at `{}`: a child's point only \
                 narrows. Nothing was changed; move the parent first, or pick a point no wider \
                 than `{}`",
                mode.name, parent.name, parent.name
            )),
            _ => Ok(()),
        }
    }

    /// The same refusal for the point a `/mode` names, before anything is written for it.
    pub fn mode_past_parent(
        &self,
        mode: letibot_tools::mode::Mode,
        consented: bool,
    ) -> Result<(), String> {
        let effective = if consented
            && self.on_this_box()
            && mode.name == letibot_tools::mode::Mode::ALLOW_ALL.name
        {
            letibot_tools::mode::Mode::ALLOW_ALL_HERE
        } else {
            mode
        };
        self.within_parent(effective)
    }

    /// Whether this session's tools run on the operator's own machine rather than inside a guest.
    ///
    /// One fact on purpose: four doors ask it - the `--mode allow-all` substitution at open,
    /// `/mode`'s own (`move_point`), whether an `allow-all` needs a person (`mode_needs_consent`),
    /// and a child's wider point (`mode_past_parent`). Testing `Confinement` instead would spell a
    /// consented `allow-all` as the VM's point on a box that can build a sandbox, and clamp every
    /// child down to `writes allowed`.
    fn on_this_box(&self) -> bool {
        !self.cfg.in_a_guest()
    }

    /// Whether something bounds this session's commands: a guest (the guest IS the boundary), or the
    /// boundary the substrate was built with - which for a session placed on another host is that
    /// host's own measured confinement. Measured off what was built, because a move changes what is
    /// ASKED and never what confines. This is the fact [`consent_stands`] words its sentence from, so
    /// a pin on that sentence reads it here rather than guessing it from the operating system.
    pub fn commands_are_bounded(&self) -> bool {
        self.cfg.in_a_guest() || self.runtime.backend.boundary().is_some()
    }

    /// Hold this child under its parent's live point from now on, and narrow it at once if the
    /// parent already moved.
    pub(crate) fn follow_parent(&mut self, cell: Arc<std::sync::Mutex<letibot_tools::mode::Mode>>) {
        match &mut self.parent_point {
            Some(ceiling) => ceiling.follow(cell),
            None => {
                let at = *cell.lock().unwrap_or_else(|e| e.into_inner());
                let mut ceiling = trees::Ceiling::new(String::new(), trees::Trees::default(), at);
                ceiling.follow(cell);
                self.parent_point = Some(ceiling);
            }
        }
        self.follow_its_parent();
    }

    /// The child's half of the point: a parent that moved reaches its live children at their next
    /// call, in BOTH directions. Down is every child's, because a point may not be wider than its
    /// parent's, and a child that cannot move there is held at `read-only`. Up is the point the
    /// child never chose: one whose point is its own keeps it ([`Harness::point_is_own`]), and one
    /// that inherited follows its parent back up, clamped by what its seat can carry.
    ///
    /// Read before every tool-call batch (`run_the_rounds_calls`) and at a turn's start, which is
    /// what makes a `/mode` on the parent land at the child's NEXT call rather than at its next
    /// turn. Each session reads its own parent's live point, so a tree follows down its depth.
    pub(crate) fn follow_its_parent(&mut self) {
        let Some(parent) = self.parent_mode() else {
            return;
        };
        if self.cfg.mode.no_wider_than(parent) {
            self.widen_to_parent(parent);
            return;
        }
        let from = self.cfg.mode.name;
        let target = self.point_its_seat_carries(parent);
        match self.move_point(target, false) {
            Ok(said) => {
                self.mode_source = "narrowed with its parent".into();
                self.publish_settings();
                self.warn_mode(
                    "mode_set",
                    format!(
                        "the parent moved to `{}`, so this session moved from `{from}`: {said}",
                        parent.name
                    ),
                );
            }
            Err(why) => self.hold_at_floor(format!(
                "the parent moved to `{}` and this session could not follow from `{from}`: {why}",
                parent.name
            )),
        }
    }

    /// The UP half of [`Harness::follow_its_parent`]: the point a child never chose moves with its
    /// parent's. This move writes no row - the row the OPEN wrote (with `point_from` saying the point
    /// was handed down) is the record of what the child was given, and the parent's row is where the
    /// choice lives, so a restart brings the tree back through the ceiling (`stored_point` walks the
    /// whole chain). Consent is not asked again: a parent already at `ALLOW_ALL_HERE` has a person's
    /// answer behind it, and the child carries that answer the way it did when the spawn handed it
    /// down (`Mode::inherited_by`).
    fn widen_to_parent(&mut self, parent: letibot_tools::mode::Mode) {
        if self.point_is_own || self.cfg.mode.name == parent.name {
            return;
        }
        let target = self.point_its_seat_carries(parent);
        if target.name == self.cfg.mode.name {
            return;
        }
        let from = self.cfg.mode.name;
        match self.move_point(target, false) {
            Ok(said) => {
                self.mode_source = "followed its parent up".into();
                self.publish_settings();
                self.warn_mode(
                    "mode_set",
                    format!(
                        "the parent moved to `{}`, so this session moved from `{from}`: {said}",
                        parent.name
                    ),
                );
            }
            // Not `hold_at_floor`: a widening that cannot be applied leaves the child where it
            // is, which is the narrower half of what its parent holds.
            Err(why) => self.warn_mode(
                "mode_set_refused",
                format!(
                    "the parent moved to `{}` and this session stays at `{from}`: {why}",
                    parent.name
                ),
            ),
        }
    }

    /// The nearest point this session's seat can carry that is no wider than `parent`'s - the one
    /// both halves of [`Harness::follow_its_parent`] move to.
    fn point_its_seat_carries(
        &self,
        parent: letibot_tools::mode::Mode,
    ) -> letibot_tools::mode::Mode {
        match &self.supplies {
            Some((have, seats)) => parent
                .inherited_by(have, *seats, self.cfg.seat.as_str())
                .mode(),
            None => parent,
        }
    }

    /// The fallback for a narrowing that could not be applied: the narrowest point any seat can
    /// carry. It drops every standing grant taken at the wider point, and the gate then refuses a
    /// write or a command as an access this point does not seat.
    fn hold_at_floor(&mut self, why: String) {
        let floor = letibot_tools::mode::Mode::READ_ONLY;
        let _ = self.gate().set_mode(floor);
        self.cfg.mode = floor;
        self.mode_source = "held at read-only: its parent narrowed and it could not follow".into();
        self.publish_settings();
        self.warn_mode(
            "mode_set_refused",
            format!(
                "{why}. It is held at `read-only` until its parent widens, so every write and \
                 every command is refused"
            ),
        );
    }

    /// Does the point asked for need a PERSON's answer here: the two facts `set_mode_consented` reads
    /// from `supplies`, asked on their own. A session that recorded no supplies is answered `true`, the
    /// fail-closed direction, because consent cannot be honoured against a list nobody computed.
    pub fn mode_needs_consent(&self, mode: letibot_tools::mode::Mode) -> bool {
        if mode.name != letibot_tools::mode::Mode::ALLOW_ALL.name {
            return false;
        }
        // The point a person's yes selects IS `ALLOW_ALL_HERE` on every box that is not a guest,
        // so the yes is owed on every one of them, including a box that builds a sandbox.
        self.on_this_box()
    }

    /// The instant the operator confirmed `allow-all` on THIS session, when `from_seat` is the seat
    /// that owns it and the point asked for is `allow-all`. Two facts, both read out of the
    /// store and neither out of the claim: the session's row names this seat as its starter or
    /// hangs off its own conversation by the parent edge, and a confirm is on record for THIS
    /// session - the durable stamp that outlives the point, or the answer still standing beside the
    /// session's own row for a confirm given before that column existed.
    ///
    /// A bridge lying about its seat gains nothing: the claim is only a key into the store's own
    /// rows, and a wrong key answers `None`. So does a session never confirmed, a seat that did not
    /// start it, a point that is not `allow-all`, and a head that is not a seat - which is the head
    /// confirm, unchanged.
    fn restored_allow_all(
        &self,
        mode: letibot_tools::mode::Mode,
        from_seat: &str,
    ) -> Option<String> {
        if mode.name != letibot_tools::mode::Mode::ALLOW_ALL.name || from_seat.is_empty() {
            return None;
        }
        let store = self.store()?;
        if !self.seat_owns(store, from_seat) {
            return None;
        }
        let session = self.cfg.session_id.as_str();
        let stamped = self
            .mode_store
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .session_allow_all_confirmed(session);
        if stamped.is_some() {
            return stamped;
        }
        // The answer beside the point itself, read from the RAW row rather than through
        // `ModeStore::session`: `Mode::parse` drops a row naming the confirmation, and a session
        // that lost its `allow-all` is exactly the row this question is about.
        store
            .session_mode_at(session)
            .ok()
            .flatten()
            .and_then(|(_, when, _)| when)
    }

    /// Whether `seat` owns this session: its recorded starter, or the seat whose local half is on
    /// the parent edge, walked up so a child of an owned session belongs to the same seat.
    fn seat_owns(&self, store: &Store, seat: &str) -> bool {
        let trace = |id: &str| -> crate::slash::SessionTrace {
            (
                store.session_starter(id).ok().flatten(),
                store.session_parent(id).ok().flatten().flatten(),
            )
        };
        crate::slash::seat_owns_session(&self.cfg.session_id, seat, &trace)
    }

    /// Whether `seat` owns this session by the parent edge alone: the trace a bridge's
    /// `leticode_start` writes at creation, before its starter row lands.
    fn seat_parent_owns(&self, store: &Store, seat: &str) -> bool {
        let trace = |id: &str| -> crate::slash::SessionTrace {
            (
                store.session_starter(id).ok().flatten(),
                store.session_parent(id).ok().flatten().flatten(),
            )
        };
        crate::slash::seat_parent_owns(&self.cfg.session_id, seat, &trace)
    }

    /// Whether no prompt has reached this session yet: only the prompt's own system rows and the
    /// wire's markers are there, so the seat that started it is still choosing the point it opens at.
    fn before_first_prompt(&self) -> bool {
        self.items().iter().all(|i| {
            matches!(
                i,
                TranscriptItem::System { .. }
                    | TranscriptItem::SegmentMark { .. }
                    | TranscriptItem::Offer { .. }
            )
        })
    }

    /// Whether no point has been CHOSEN for this session yet: a session still at its start has no
    /// own row, or only the inherited record its open wrote beside its parent edge.
    fn no_recorded_point(&self) -> bool {
        let store = self.mode_store.read().unwrap_or_else(|e| e.into_inner());
        if store.session_row(&self.cfg.session_id).0.is_none() {
            return true;
        }
        store
            .point_from(&self.cfg.session_id)
            .is_some_and(|from| crate::modes::was_inherited(&from))
    }

    /// A head ASKS for the point that needs a person: the confirmation is pushed to the session's other
    /// deciding heads, and the point moves only when one says yes. A point nobody has to approve is
    /// applied here; with no other head the caller gets the refusal naming `leticode --session`.
    ///
    /// `from_seat` is who is asking, in the seat's own spelling, empty for a head that is not a seat.
    /// It is the key into two exceptions: the seat that started an owned session may set its
    /// literal `allow-all` at start (before any prompt or recorded point), and it may put
    /// back an `allow-all` the operator confirmed on it before. Nothing else about this door reads it.
    pub fn ask_mode_confirm(
        &mut self,
        name: &str,
        from_head: &str,
        from_identity: &str,
        client_request_id: &str,
        from_seat: &str,
    ) -> Result<(), String> {
        let mode = letibot_tools::mode::Mode::parse(name)?;
        self.mode_past_parent(mode, true)?;
        let session = self.cfg.session_id.clone();
        // The id is the asker's own request name with the head in front of it: unique across
        // heads, and one the asking connection can correlate by without being told.
        let req_id = format!("{from_head}:{client_request_id}");
        if let Some(open) = self.mode_confirm.take() {
            let named = open.name.clone();
            self.settle_mode_confirm(&open, &named, false, "nobody", superseded(&open.name));
        }
        if !self.mode_needs_consent(mode) {
            // The same `mode_set` line the `/mode` path writes, because a point that moved
            // has to be legible afterwards on the session it moved in - and this one moved
            // without anybody typing it, which is precisely the case a reader would question.
            let applied = match self.move_session_point(mode, false) {
                Ok(said) => {
                    self.warn_mode(
                        "mode_set",
                        format!("{said}. {} asked for it", from_identity),
                    );
                    (true, said)
                }
                Err(why) => {
                    self.warn_mode(
                        "mode_unconfirmed",
                        format!(
                            "`{}` was asked for and could not be applied: {why}",
                            mode.name
                        ),
                    );
                    (false, why)
                }
            };
            self.hub
                .push_frame(letibot_sessionlog::protocol::ServerFrame::ModeSettled {
                    session_id: session,
                    req_id,
                    client_request_id: client_request_id.to_string(),
                    name: if applied.0 {
                        self.cfg.mode.name.to_string()
                    } else {
                        mode.name.to_string()
                    },
                    applied: applied.0,
                    answer: "nobody".into(),
                    said: applied.1,
                });
            return Ok(());
        }
        // The seat that started a session it owns may set its mode at start: the point a
        // package's daemon is given on its command line, applied as this session's own. Only the
        // literal `allow-all`, only before any prompt has run or any point is recorded, and only
        // when the asking seat owns the session by its parent edge (children included).
        if mode.name == letibot_tools::mode::Mode::ALLOW_ALL.name
            && self.before_first_prompt()
            && self.no_recorded_point()
            && self
                .store()
                .is_some_and(|store| self.seat_parent_owns(store, from_seat))
        {
            let applied = match self.move_session_point(mode, true) {
                Ok(said) => {
                    self.warn_mode(
                        "mode_set",
                        format!(
                            "{said}. {} started this session at `{}`",
                            from_identity, mode.name
                        ),
                    );
                    (true, said)
                }
                Err(why) => {
                    self.warn_mode(
                        "mode_unconfirmed",
                        format!(
                            "`{}` was asked for at the session's start and could not be applied: {why}",
                            mode.name
                        ),
                    );
                    (false, why)
                }
            };
            self.hub
                .push_frame(letibot_sessionlog::protocol::ServerFrame::ModeSettled {
                    session_id: session,
                    req_id,
                    client_request_id: client_request_id.to_string(),
                    name: if applied.0 {
                        self.cfg.mode.name.to_string()
                    } else {
                        mode.name.to_string()
                    },
                    applied: applied.0,
                    answer: "nobody".into(),
                    said: applied.1,
                });
            return Ok(());
        }
        // The seat that STARTED this session may put back an `allow-all` the operator
        // confirmed on it before - the record of that answer is the evidence, and a seat that lost
        // the point to a restart or a reopen was asking a person the same question every run.
        if let Some(when) = self.restored_allow_all(mode, from_seat) {
            let applied = match self.move_session_point_restored(mode, &when) {
                Ok(said) => {
                    self.warn_mode(
                        "mode_restored",
                        format!(
                            "`{}` restored on this session by {from_identity}: the operator \
                             confirmed it at {when}, and this is the seat that started the \
                             session, so nobody was asked again",
                            mode.name
                        ),
                    );
                    (
                        true,
                        format!("{said}. restored: confirmed by the operator at {when}"),
                    )
                }
                // A point the session cannot carry is not applied. The settle still says
                // `restored` with `applied: false`, which is how a `yes` that could not be
                // carried already settles: the word names the route, `applied` the outcome.
                Err(why) => {
                    self.warn_mode(
                        "mode_unconfirmed",
                        format!(
                            "`{}` was asked for by {from_identity} and could not be restored on \
                             the strength of the operator's earlier confirm: {why}",
                            mode.name
                        ),
                    );
                    (false, why)
                }
            };
            self.hub
                .push_frame(letibot_sessionlog::protocol::ServerFrame::ModeSettled {
                    session_id: session,
                    req_id,
                    client_request_id: client_request_id.to_string(),
                    name: if applied.0 {
                        self.cfg.mode.name.to_string()
                    } else {
                        mode.name.to_string()
                    },
                    applied: applied.0,
                    answer: "restored".into(),
                    said: applied.1,
                });
            return Ok(());
        }
        // Already standing there on a person's word: there is nothing left to consent to.
        if settle_if_in_force(&self.hub, mode, self.cfg.mode, from_head, client_request_id) {
            return Ok(());
        }
        let asked = self
            .hub
            .deciding_heads_except_where(from_head, crate::waiting::a_persons_head);
        if asked.is_empty() {
            return Err(format!(
                "no head to confirm on: `{}` needs the operator's confirmation in a head, and \
                 none is attached to `{session}` besides the one that asked. Nothing was changed: \
                 attach one - `leticode --session {session}` from the folder it was started in, or \
                 `letibot --attach` - or ask the operator to, and call this again",
                mode.name
            ));
        }
        self.hub.push_frame_where(
            letibot_sessionlog::protocol::ServerFrame::ModeConfirm {
                session_id: session,
                req_id: req_id.clone(),
                name: mode.name.to_string(),
                asked_by: from_identity.to_string(),
            },
            // Never the head that asked. A program that could answer its own request
            // would be consenting for the person the request exists to consult.
            |head| asked.iter().any(|a| a == head),
        );
        self.mode_confirm = Some(PendingModeConfirm {
            req_id,
            client_request_id: client_request_id.to_string(),
            name: mode.name.to_string(),
            asked,
        });
        Ok(())
    }

    /// A head's answer to that ask: `yes` applies the point, `no` applies nothing. Refused by name when
    /// no request is open, when the id is not the open one, and when this head was not asked, which is
    /// the structural half of *the bridge never consents for itself*.
    pub fn answer_mode_confirm(
        &mut self,
        req_id: &str,
        yes: bool,
        head: &str,
        identity: &str,
    ) -> Result<(), String> {
        let Some(open) = self.mode_confirm.as_ref() else {
            return Err(format!(
                "no mode confirmation is open on this session, so `{req_id}` settles nothing"
            ));
        };
        if open.req_id != req_id {
            return Err(format!(
                "the open confirmation is `{}`, not `{req_id}`",
                open.req_id
            ));
        }
        if !open.asked.iter().any(|a| a == head) {
            return Err(format!(
                "`{req_id}` was not put in front of this head: only the heads that were asked \
                 can answer a mode confirmation, and this one asked for it"
            ));
        }
        // And a PERSON answers it. The head's kind is the daemon's own fact
        // about the connection: the socket hands every operator-role head the operator's signature
        // and a role that may decide, so neither `asked` nor `can_decide` says whose hand typed, and
        // a program on a `remote` or `editor` head is on both lists. The card stays OPEN, because
        // the person it was put in front of may still answer it.
        let kind = self.hub.kind_of(head);
        if !kind.as_deref().is_some_and(crate::waiting::a_persons_head) {
            return Err(format!(
                "`{req_id}` was not answered: only a person's own head consents to a point, and \
                 this answer came from a program ({kind}). The card is still open — answering it \
                 from your own terminal is the way.",
                kind = kind
                    .as_deref()
                    .unwrap_or("a connection this session does not hold")
            ));
        }
        let open = self.mode_confirm.take().expect("just checked");
        if !yes {
            let named = open.name.clone();
            self.settle_mode_confirm(
                &open,
                &named,
                false,
                "no",
                format!(
                    "{identity} did not confirm `{}`, so nothing changed — the session stays \
                     where it was",
                    open.name
                ),
            );
            self.warn_mode(
                "mode_declined",
                format!(
                    "`{}` was asked for and the confirmation was declined by {identity}: the \
                     approval point did not move",
                    open.name
                ),
            );
            return Ok(());
        }
        let mode = letibot_tools::mode::Mode::parse(&open.name)?;
        // The same door the ask came in: a person's YES answers the SEAT's question about THIS
        // session, and does not record the project's standing point either.
        match self.move_session_point(mode, true) {
            Ok(said) => {
                let in_force = self.cfg.mode.name;
                self.settle_mode_confirm(
                    &open,
                    in_force,
                    true,
                    "yes",
                    format!("{identity} confirmed: {said}"),
                );
                self.warn_mode(
                    "mode_confirmed",
                    format!("`{}` confirmed by {identity} in a head: {said}", open.name),
                );
                Ok(())
            }
            Err(why) => {
                // A yes the session cannot carry is not applied, and the person is told by
                // the settle frame as well as by their own screen: `applied: false` with the
                // prerequisite check's own words.
                let named = open.name.clone();
                self.settle_mode_confirm(&open, &named, false, "yes", why.clone());
                self.warn_mode(
                    "mode_unconfirmed",
                    format!(
                        "`{}` was confirmed by {identity} and could not be applied: {why}",
                        open.name
                    ),
                );
                Err(why)
            }
        }
    }

    /// The asker takes its own ask back (`ClientFrame::ModeWithdraw`): `ask` is the
    /// `client_request_id` it sent the ask under. This is a refusal: the ask is closed as
    /// `withdrawn`, nothing is applied, and an answer arriving on it settles nothing, so no card
    /// waits on a request nobody is waiting for. Only the head that asked may take it back, and
    /// only by its own id.
    pub fn withdraw_mode_confirm(
        &mut self,
        ask: &str,
        head: &str,
        identity: &str,
    ) -> Result<(), String> {
        let req_id = format!("{head}:{ask}");
        let Some(open) = self.mode_confirm.as_ref() else {
            return Err(format!(
                "no mode confirmation is open on this session, so `{ask}` takes back nothing"
            ));
        };
        if open.req_id != req_id {
            return Err(format!(
                "the open confirmation is `{}`, not `{ask}` of this head: only the head that asked \
                 takes a confirmation back",
                open.req_id
            ));
        }
        let open = self.mode_confirm.take().expect("just checked");
        let named = open.name.clone();
        self.settle_mode_confirm(
            &open,
            &named,
            false,
            "withdrawn",
            format!(
                "{identity} stopped waiting for `{named}` and took the question back, so nothing \
                 changed — an answer on it settles nothing; asking again is a new question"
            ),
        );
        self.warn_mode(
            "mode_withdrawn",
            format!(
                "`{}` was asked for by {identity} and taken back before anybody answered: the approval \
                 point did not move",
                open.name
            ),
        );
        Ok(())
    }

    /// Close an open confirmation because the session is closing: the card comes down and an
    /// answer arriving on it later settles nothing. A stop is never blocked by a pending ask.
    pub(crate) fn cancel_mode_confirm(&mut self, why: &str) {
        let Some(open) = self.mode_confirm.take() else {
            return;
        };
        let named = open.name.clone();
        self.settle_mode_confirm(&open, &named, false, "withdrawn", why.to_string());
        self.warn_mode(
            "mode_withdrawn",
            format!(
                "`{}` was still waiting for a confirmation when the session closed: the question \
                 is taken back and the approval point did not move",
                open.name
            ),
        );
    }

    /// How a confirmation ended, to every head, in one frame. `name` is the point now in force and not
    /// always the one asked for: a consented `allow-all` lands on `ALLOW_ALL_HERE`, so a caller reading
    /// the ask back would be told the wrong point.
    fn settle_mode_confirm(
        &self,
        open: &PendingModeConfirm,
        name: &str,
        applied: bool,
        answer: &str,
        said: String,
    ) {
        self.hub
            .push_frame(letibot_sessionlog::protocol::ServerFrame::ModeSettled {
                session_id: self.cfg.session_id.clone(),
                req_id: open.req_id.clone(),
                client_request_id: open.client_request_id.clone(),
                name: name.to_string(),
                applied,
                answer: answer.to_string(),
                said,
            });
    }

    fn warn_mode(&self, code: &str, detail: String) {
        self.warn(code, detail);
    }

    /// Push the settings this session runs under to the registry, where the server answers a
    /// head's `Settings` from. On open and on every runtime change, so a head draws what is
    /// running rather than the rows it read when it attached.
    fn publish_settings(&self) {
        self.publish_settings_polling(true);
    }

    /// The same rows, without arming a usage read. A change made INSIDE a turn - a switch put on
    /// the pending line - must not send a request to any door: the rows are what the head draws,
    /// and a poll is what a picker opening asks for.
    fn publish_settings_quietly(&self) {
        self.publish_settings_polling(false);
    }

    fn publish_settings_polling(&self, poll: bool) {
        let mut rows = self.cfg.settings(
            &self.mode_source,
            self.gate().supervising(),
            &self.door_tools(),
        );
        // Whether the board waits on the operator - `none`, or how many and the first
        // question. A row here because a head that attaches after the question was asked never
        // saw the `waiting_on_operator` row, and must still draw the loud line.
        rows.push(letibot_sessionlog::protocol::SettingRow {
            key: "asks".into(),
            value: crate::operator_ask::setting_value(&self.todos.snapshot()),
            source: "this session's todo board".into(),
            editable: "answer from the todo pane, or the waiting line's key".into(),
            choices: Vec::new(),
            tools: Vec::new(),
        });
        // The models the store's sessions were last switched to, so the card opens on what this box
        // has been using. Here and not in `Config::settings`: a config knows the box's FILES, and
        // which models were used is a fact of the store.
        rows.push(letibot_sessionlog::protocol::SettingRow {
            key: letibot_sessionlog::protocol::MODEL_RECENT_KEY.into(),
            value: self.recent_models().join(","),
            source: "the store's recorded provider choices".into(),
            editable: String::new(),
            choices: Vec::new(),
            tools: Vec::new(),
        });
        rows.extend(self.usage_row());
        // The wall this session is judged against, and the count it turns at, so the head can draw
        // its context size AGAINST the window and colour it before the compaction - the same
        // arithmetic the round's reserve decides with (`Config::round_reserve`), published rather
        // than re-derived on the other side of the wire.
        {
            use letibot_sessionlog::protocol::{
                CONTEXT_ESTIMATED_KEY, CONTEXT_MARK_KEY, CONTEXT_WINDOW_KEY,
            };
            let engine_holds_the_window = matches!(
                self.cfg.engine,
                crate::claude_engine::Engine::Claude | crate::claude_engine::Engine::Codex
            );
            let (window, reserve) = if engine_holds_the_window {
                // The engine's number or none: letibot's config window says nothing about a
                // conversation the engine itself holds.
                let window = match self.cfg.engine {
                    crate::claude_engine::Engine::Claude => self.claude_window,
                    crate::claude_engine::Engine::Codex => self.codex_window,
                    crate::claude_engine::Engine::Letibot => None,
                }
                .unwrap_or(0);
                (window, crate::config::headroom_of(window))
            } else {
                let (window, _) = self.cfg.shown_wall();
                let reserve = if window > 0 {
                    let reserve = self.cfg.round_reserve(0);
                    if self.cfg.scale().is_none() && self.provider.is_some() {
                        reserve
                    } else {
                        self.cfg
                            .shown_ledger_tokens(reserve, self.engine.vocab().is_bytes())
                    }
                } else {
                    0
                };
                (window, reserve)
            };
            let mut keys = Vec::new();
            if window > 0 {
                let mark = window.saturating_sub(reserve);
                keys.push((CONTEXT_WINDOW_KEY, window.to_string()));
                keys.push((CONTEXT_MARK_KEY, mark.to_string()));
            }
            let estimated = self.counts_are_estimated();
            keys.push((
                CONTEXT_ESTIMATED_KEY,
                if estimated { "yes" } else { "no" }.to_string(),
            ));
            for (key, value) in keys {
                rows.push(letibot_sessionlog::protocol::SettingRow {
                    key: key.into(),
                    value,
                    source: "the wall this session plans against".into(),
                    editable: String::new(),
                    choices: Vec::new(),
                    tools: Vec::new(),
                });
            }
        }
        // What this session's subagents run on, for the head's model card: its scope row reads this
        // rather than the daemon's config, so a choice made for the session and one inherited from
        // the tree's `[subagents] model` are told apart on the screen.
        rows.push(letibot_sessionlog::protocol::SettingRow {
            key: letibot_sessionlog::protocol::SUBAGENT_MODEL_KEY.into(),
            value: self
                .subagents_model()
                .unwrap_or_else(|| crate::slash::INHERIT.to_string()),
            source: match self.subagents_model() {
                Some(_) => "this session's choice".to_string(),
                None => self.tree_subagent_choice(),
            },
            editable:
                "`/models NAME --subagents` sets it; `/models inherit --subagents` clears it \
                       for the children spawned from then on (a running child keeps its model)"
                    .into(),
            choices: Vec::new(),
            tools: Vec::new(),
        });
        // `/remote-control`: exposure to the head API, which the head draws as a mark on its
        // status line. A row because a head attaching after the toggle must still know.
        rows.push(self.remote_control_row());
        // `/priority`: the operator's word about which queue this session's requests join, and what
        // the next one claims. Two rows because under `auto` those are different facts - one is a
        // setting nobody has to have set, the other moves when a window is focused.
        rows.push(self.priority_row());
        rows.push(self.priority_effective_row());
        // How many children this session's tree runs at once, as the number IN FORCE: the head cannot
        // derive it, because a `/subagents` cap lives in the daemon's allowance and the config's
        // number lives in a file the head does not read.
        rows.push(self.cap_row());
        // The switch waiting for its moment, for the head that draws its shortcuts: absent with
        // nothing pending, which is what clears the line on a head that attached mid-turn.
        rows.extend(SwitchWhen::row(self.pending_switch.as_ref()));
        // And the same row, kept by the door that stashes a shortcut line: one key, two doors, and a
        // line coming off has to put a pended switch's row back rather than leave the key empty.
        self.switch_ask
            .note_pended(SwitchWhen::row(self.pending_switch.as_ref()));
        // A `next-round` or `now` line the turn has taken up but not yet read at its boundary is a
        // switch waiting as much as a pended one, and the ask says it the moment it is taken. Only
        // while nothing is pended: one key, and a pended switch is the further-along fact.
        if self.pending_switch.is_none() {
            rows.extend(self.switch_ask.pending_row());
        }
        self.install_limits_source();
        // The usage read is the PICKER's, not every republish's: `install_usage_poll` asks each
        // keyed door, and a publish made inside a turn (the pending switch's row) must send no
        // request at all - the base e2e counts what reaches a door in a turn.
        if poll {
            self.install_usage_poll();
        }
        // The list row's model follows the seat: a resume reseats before any turn.
        self.session_registry
            .set_model(&self.cfg.session_id, &self.cfg.prompt_model_name());
        self.session_registry
            .set_settings(&self.cfg.session_id, rows);
        if poll {
            self.watch_usage();
        }
    }

    /// Bring the rows in step with `providers.toml` if it moved since they were computed from it: one
    /// `stat` unless it did, asked by `Registry::follow_settings` on the thread that owns the harness.
    /// A file that will not parse keeps the rows and says why once per edit.
    pub(crate) fn follow_providers(&self) -> Followed {
        let file = self.cfg.providers_file_path();
        // The republish is infallible, so the `Err` arm of `follow` is the one no caller reaches.
        let followed = follow_the_file(
            &self.providers_seen,
            &file,
            || {
                let (faults, unsaid) = letibot_provider::registry::refused_and_ignored(
                    self.cfg.providers_file.as_deref(),
                );
                faults.map_or(Ok(unsaid), Err)
            },
            |unsaid| {
                self.publish_settings();
                // A key this build has never heard of is NOT a refusal: the rows followed the
                // file and the key is dropped. The read said it on the daemon's log; here it is said
                // on the session's own warning row, once per process per key, so a key the operator
                // just wrote and nothing reads is visible without opening a log.
                if !unsaid.is_empty() {
                    self.hub.warn(
                        "provider_keys_ignored",
                        format!(
                            "{} — the file is read, these keys are not",
                            unsaid.join("; ")
                        ),
                    );
                }
                Ok(())
            },
        )
        .unwrap_or_else(|never| unreachable!("publishing the rows cannot fail: {never}"));
        if let Followed::Refused(why) = &followed {
            self.hub.warn(
                "providers_file_refused",
                format!("{why} — the model list keeps the rows it had"),
            );
        }
        // A head opening the picker is where Codex's own `model/list` is asked for: the rows
        // carry `codex/<model>` from then on, and a box that has answered before asks nothing.
        // Only a changed answer republishes; the file's own republish is above.
        if self.follow_codex_models() {
            self.publish_settings();
        }
        followed
    }

    /// Follow `providers.toml`'s door between rounds.
    ///
    /// The client holds the url, so the client is rebuilt when the file's door (url, protocol,
    /// key, picture cap) or window differs from the one it was built from. Otherwise a moved door
    /// keeps receiving traffic at the old address. `harness::seats` reads `max_concurrent` per check.
    ///
    /// The conversation's model does not move: the file's `model` is a default for a session that
    /// named none, and changing a live session's model is `/models`'s act with its checks.
    ///
    /// A door the file no longer names keeps its endpoint and window and says so once per edit,
    /// naming `/models`. An unparseable file keeps everything and says that once. A local
    /// session's door is its server's `/props`, so it is left alone. One `stat` when nothing moved.
    pub(crate) fn follow_door(&mut self) {
        let Some(pc) = self.cfg.provider.clone() else {
            return;
        };
        let file = self.cfg.providers_file_path();
        let providers = self.cfg.providers_file.as_deref();
        // The reading travels through a cell rather than `make`, so everything that needs `&mut
        // self` happens after the gate's borrow of `door_seen` is gone.
        let got: std::cell::Cell<Option<DoorReading>> = std::cell::Cell::new(None);
        let followed = follow_the_file(
            &self.door_seen,
            &file,
            || read_door(&pc, providers),
            |reading| {
                got.set(Some(reading));
                Ok(())
            },
        );
        match followed {
            Ok(Followed::Unchanged) => return,
            Ok(Followed::Refused(why)) => {
                // The file, or an entry in it, cannot be read as doors. Everything the session
                // runs on stays as the last whole file gave it, and the sentence is the parser's -
                // said once per edit, because a broken file is the operator's to fix.
                self.hub.warn(
                    "providers_file_refused",
                    format!("{why} — this session keeps the door and window it resolved"),
                );
                return;
            }
            Ok(Followed::Written) => {}
            Err(never) => unreachable!("the follow's make cannot fail: {never}"),
        };
        let Some(reading) = got.take() else {
            return;
        };

        // The window first: `Config` holds it, not the client, so it follows whether or not there
        // is a client to rebuild - a session waiting on a key card still plans its wall against
        // the file's number.
        let was = self.cfg.context_window;
        let window_moved = match reading.window() {
            Some(w) if Some(w) != was => {
                self.cfg.context_window = Some(w);
                eprintln!(
                    "  {}: providers.toml moved the door's window: {} -> {w}",
                    self.cfg.session_id,
                    was.map_or_else(|| "none".to_string(), |w| w.to_string()),
                );
                true
            }
            _ => false,
        };
        match reading {
            // The door is named and no key resolves for it: the key card says that in its own
            // place, and the client this session has (or has not) is the right one to keep.
            DoorReading::NoKey { .. } => {}
            DoorReading::Gone => {
                if let Some(running) = self.provider.as_ref() {
                    self.warn_door_gone(&pc.name, &running.authority());
                }
            }
            DoorReading::Here(facts) => self.follow_the_client(&pc, facts),
        }
        // The rows carry the window (`context`) and the door, so they follow the move; the quiet
        // publish sends no door request from inside a turn.
        if window_moved {
            self.publish_settings_quietly();
        }
    }

    /// Move the running client to the door the file describes now, when it is not the door the
    /// running client was built from: the ADDRESS differs from the client's own url
    /// (`authority`), or the PROTOCOL, KEY or PICTURE CAP differs from `door_built`, this session's
    /// record of what is in force, since a client says nothing about any of them.
    ///
    /// The record speaks only for the door it was taken on: a `/models` switch moves the door
    /// NAME too, so a record naming another door is re-seeded rather than acted on.
    ///
    /// A door the file stopped naming is kept: `lookup` would answer the built-in of that name and
    /// move a live conversation onto a vendor ([`DoorFacts::from_file`] tells the two apart). A
    /// client that posts somewhere the record does not name (a fixture's fake, another host's) is
    /// not followed: the file has no word on where it should go.
    fn follow_the_client(&mut self, pc: &crate::config::ProviderConfig, facts: DoorFacts) {
        let Some(running) = self.provider.as_ref() else {
            // No client: a session whose key was missing at open. The key card and `/models` build
            // it from the file, so there is nothing here to follow.
            return;
        };
        let from = running.authority();
        let seen = self
            .door_built
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        // The file stopped naming this door and the client was built FROM the file's entry: what a
        // rebuild would build from now is the built-in of the same name - a vendor's endpoint, or a
        // door this box has no key for. That is the same silent move this follow exists to end, so
        // the door is kept and the sentence is the one a deleted entry gets. The record stands: the
        // door stays undescribed however many other lines of the file get edited.
        if seen
            .as_ref()
            .is_some_and(|s| s.name == facts.name && s.from_file && !facts.from_file)
        {
            self.warn_door_gone(&pc.name, &from);
            return;
        }
        // The record has to describe the client in hand, whose address `from` is. A record naming
        // another door is the `/models` switch's and is re-seeded; a record naming THIS door and a
        // different address means the client was never built from this file, and nothing here can
        // say where it belongs. (#8055: a test wrote `HOME` for the whole process, this file moved
        // under a running session, and the fake it was handed became a real kimi posting for a 401.)
        if seen.as_ref().is_some_and(|s| s.authority != from) {
            if seen.as_ref().is_some_and(|s| s.name != facts.name) {
                *self.door_built.lock().unwrap_or_else(|e| e.into_inner()) = Some(facts);
            }
            return;
        }
        // No record at all: the file never read as this door, so the only address a rebuild can
        // be justified by is one the FILE names - a built-in's address is no edit's doing. Say
        // what the file says and let the next edit be compared against it.
        if seen.is_none() && !facts.from_file {
            *self.door_built.lock().unwrap_or_else(|e| e.into_inner()) = Some(facts);
            return;
        }
        let address_moved = from != facts.authority;
        // Everything the client holds that a file can say: the protocol picks the client, the key
        // is the credential, and the model is the door's own only when this session named none.
        let identity_moved = seen.as_ref().is_some_and(|s| {
            s.name == facts.name
                && (s.protocol != facts.protocol || s.key != facts.key || s.model != facts.model)
        });
        // And the picture cap, which `build_provider` folds into the client and no client says
        // aloud: this record is the only place a moved `max_images` shows.
        let cap_moved = seen
            .as_ref()
            .is_some_and(|s| s.name == facts.name && s.max_images != facts.max_images);
        if !address_moved && !identity_moved && !cap_moved {
            // The file moved somewhere else, or a switch left this door's facts exactly here. Either
            // way the record now describes the client, which is what the next edit is compared to.
            *self.door_built.lock().unwrap_or_else(|e| e.into_inner()) = Some(facts);
            return;
        }
        // What to say: the address and the picture cap are the operator's own facts, named on both
        // sides. A key is never said and its digest is no use to a reader, so a protocol, key or
        // default-model move is named by what moved and not by the values.
        let what = if address_moved {
            format!("its address moved: {from} -> {}", facts.authority)
        } else if identity_moved {
            "its protocol, its key or its default model moved".to_string()
        } else {
            format!(
                "its picture cap moved: {} -> {}",
                cap_said(seen.as_ref().and_then(|s| s.max_images)),
                cap_said(facts.max_images)
            )
        };
        let to = facts.authority.clone();
        // The cost is the move's and not the rebuild's: a new address is a door that holds no copy
        // of this prefix; a new cap on its own is the same door, asked for fewer or more pictures.
        let cost = if !address_moved && !identity_moved {
            "the next request carries the newest pictures to the cap and names every older one in \
             place"
                .to_string()
        } else {
            format!(
                "the next request goes to {to}. A door this session has never been sent to holds no \
                 copy of its prefix, so that one re-prefills"
            )
        };
        if let Err(why) = self.rebuild_client(pc) {
            // The door as the file describes it cannot be built. Say so once and stay on the
            // door that answers: a session is not taken down by an entry mid-edit.
            self.hub.warn(
                "providers_file_refused",
                format!("{why} — this session keeps the door it was on ({from})"),
            );
            // The record no longer describes the client, and the new one is not known either:
            // the next read of a moved file starts from nothing rather than from a lie.
            *self.door_built.lock().unwrap_or_else(|e| e.into_inner()) = None;
            return;
        }
        // After everything that can fail: the client, then the record of what it was built from,
        // then the word to the operator.
        *self.door_built.lock().unwrap_or_else(|e| e.into_inner()) = Some(facts);
        self.hub.warn(
            "provider_door_moved",
            format!("providers.toml moved `{}`: {what} — {cost}", pc.name),
        );
    }

    /// Build the client for `pc` again from the files as they stand, and put it in place. `Err`
    /// leaves the running client alone.
    fn rebuild_client(&mut self, pc: &crate::config::ProviderConfig) -> Result<(), String> {
        let p = build_provider(
            pc,
            self.cfg.providers_file.as_deref(),
            provider_notes(&self.hub),
            self.cfg.deadlines_for(Some(pc)),
            self.cfg.effort.as_deref(),
            Some(crate::harness::open::provider_refusals(&self.cfg)),
            self.cfg.image_budget_for(Some(pc)),
            // The same conversation: a self-hosted door keys its cache on this session's id.
            Some(self.cfg.session_id.as_str()),
            Some("agent"),
            self.waiting(),
            crate::harness::open::delta_turns(&self.cfg),
        )?;
        self.provider = Some(scoped_provider(
            p,
            self.picture_marks.clone(),
            Some(persist_marks(
                self.cfg.store_at(),
                self.cfg.session_id.clone(),
            )),
        ));
        Ok(())
    }

    /// Follow `leticode.toml`'s deadlines and picture caps between rounds, as `follow_door`
    /// follows `providers.toml`. The client holds both, so it is built again when they move.
    /// One `stat` per level when nothing moved. A level that will not parse keeps what the
    /// session had and is said once per edit.
    pub(crate) fn follow_leticode(&mut self) {
        let now = self.cfg.leticode_files();
        if now == self.leticode_seen {
            return;
        }
        self.leticode_seen = now;
        let load = |path: &std::path::Path, level| {
            crate::leticode_config::LeticodeConfig::load_as(path, level)
        };
        let user = load(
            &crate::leticode_config::user_path(),
            crate::leticode_config::Level::User,
        );
        let project = if self.cfg.read_project_config {
            crate::leticode_config::LeticodeConfig::discover(&self.cfg.workspace)
                .filter(|p| *p != crate::leticode_config::user_path())
                .map(|p| load(&p, crate::leticode_config::Level::Project))
                .unwrap_or_else(|| Ok(Default::default()))
        } else {
            Ok(Default::default())
        };
        let merged = match (user, project) {
            (Ok(u), Ok(p)) => u.overridden_by(&p),
            (Err(why), _) | (_, Err(why)) => {
                self.hub.warn(
                    "config_fallback",
                    format!("{why} - this session keeps the deadlines and picture caps it had"),
                );
                return;
            }
        };
        // Read at the next pause (`rolling_due`), so nothing else needs to move.
        self.cfg.leticode.rolling_compaction = merged.rolling_compaction.clone();
        let pc = self.cfg.provider.clone();
        let was = (
            self.cfg.deadlines_for(pc.as_ref()),
            self.cfg.image_budget_for(pc.as_ref()),
        );
        self.cfg.leticode.provider.api = merged.provider.api;
        self.cfg.leticode.provider.overrides = merged.provider.overrides;
        let (d, b) = (
            self.cfg.deadlines_for(pc.as_ref()),
            self.cfg.image_budget_for(pc.as_ref()),
        );
        if (d, b) == was {
            return;
        }
        let Some(pc) = pc else {
            return;
        };
        let span = crate::restart::span;
        let mut moved = Vec::new();
        for (what, a, z) in [
            ("first byte", was.0.first_byte, d.first_byte),
            ("answer", was.0.answer, d.answer),
            ("stream silence", was.0.stream_silence, d.stream_silence),
            ("slow notice", was.0.slow_notice, d.slow_notice),
        ] {
            if a != z {
                moved.push(format!("{what} {} -> {}", span(a), span(z)));
            }
        }
        if b != was.1 {
            moved.push("picture cap".to_string());
        }
        // A session with no client builds it from `cfg` when it gets one.
        if self.provider.is_some()
            && let Err(why) = self.rebuild_client(&pc)
        {
            self.hub.warn(
                "providers_file_refused",
                format!("{why} - this session keeps the client it had"),
            );
            return;
        }
        self.hub.warn(
            "provider_deadlines_moved",
            format!(
                "leticode.toml moved `{}`: {} - the next request is given them",
                pc.name,
                moved.join(", ")
            ),
        );
    }

    /// The sentence for a door the file no longer describes: the conversation keeps the endpoint it
    /// resolved and `/models` is the verb that moves it off. Said once per edit of the file.
    fn warn_door_gone(&self, name: &str, authority: &str) {
        self.hub.warn(
            "provider_gone_from_file",
            format!(
                "`{name}` is no longer in {} — this session keeps answering from {authority} as it \
                 resolved it. `/models` names a door that is in the file",
                self.cfg.providers_file_path().display(),
            ),
        );
    }

    /// What a head needs to offer the door without holding a schema, derived from this session's
    /// registry and the daemon's allowlist, so a schema change moves a head's behaviour with no head
    /// rebuilt. Idempotent and cheap: one pass over three schemas, on open and every republish.
    fn door_tools(&self) -> Vec<letibot_sessionlog::protocol::HeadRunTool> {
        let allow = letibot_sessionlog::HEAD_RUN_TOOLS;
        let schemas = self.runtime.registry.schemas();
        let mut out = Vec::with_capacity(allow.len());
        for (name, form) in letibot_tools::head_run::bare_forms(&allow, schemas.iter()) {
            let (field, kind, defaults, why) = match form {
                letibot_tools::head_run::BareForm::One {
                    field,
                    kind,
                    defaults,
                } => (
                    field,
                    kind.as_str().to_string(),
                    defaults.into_iter().collect(),
                    String::new(),
                ),
                letibot_tools::head_run::BareForm::None(why) => {
                    (String::new(), String::new(), Default::default(), why)
                }
            };
            out.push(letibot_sessionlog::protocol::HeadRunTool {
                name,
                field,
                kind,
                defaults,
                why_json: why,
            });
        }
        out
    }

    pub fn set_supervision(&mut self, on: bool) -> Result<String, String> {
        // The guard answering is a model-decided point by another door, so it is held to the
        // parent's decider as `/mode` is.
        if on
            && let Some(parent) = self.parent_mode()
            && parent.decider == letibot_tools::mode::Decider::Human
        {
            return Err(format!(
                "this session's parent is at `{}`, where a person answers: a child cannot hand \
                 its asks to the guard model. Nothing was changed",
                parent.name
            ));
        }
        // Attach on demand: `/supervise` on a session opened with no `--oracle` is the ordinary case,
        // since nobody types daemon flags. If an address is known from anywhere, use it rather than
        // sending the operator to restart a daemon.
        if on && !self.gate().supervising() {
            let known = self.cfg.oracle.clone().or_else(|| {
                letibot_provider::gatekeeper(None)
                    .endpoint
                    .as_deref()
                    .and_then(|s| Endpoint::parse(s).ok())
            });
            if let Some(ep) = known {
                self.attach_oracle(ep)?;
            }
        }
        let said = self.gate().set_supervision(on)?;
        // The banner is read after this, and a disclosure that still said
        // `--adjudicator head` about a supervised session would be the constant-banner
        // defect `GateWiring` exists to prevent.
        let adjudicator = self.gate().describe();
        self.wiring.adjudicator = adjudicator;
        self.publish_settings();
        self.refresh_head_answers();
        Ok(said)
    }

    /// What this session actually wired. The adjudication disclosure is computed
    /// from it; see [`GateWiring`] for why it is not a constant.
    pub fn wiring(&self) -> &GateWiring {
        &self.wiring
    }

    pub fn config(&self) -> &Config {
        &self.cfg
    }

    /// Where this session's point came from: the settings row's own field, for a caller that says it
    /// somewhere else too (a child whose point was clamped says so on its parent's progress line).
    pub fn mode_source(&self) -> &str {
        &self.mode_source
    }

    /// The session's own config, to change a decision that is the session's
    /// rather than the daemon's - `auto_compact` turning itself off after a
    /// compaction that did not free enough. See `Sessions::compact_if_at_the_wall`.
    ///
    /// `cfg.system` is the prompt this session SPEAKS, not the instructions it would compose from:
    /// a change to message 0 goes through [`Harness::set_composed_system`].
    pub fn config_mut(&mut self) -> &mut Config {
        &mut self.cfg
    }

    /// The instructions this session's prompt is composed from - this build's composition as of the
    /// last open or base rebuild. Not the bytes in force: those are [`Harness::config`]'s `system`
    /// and [`Harness::prefix`], which move only at a rebuild.
    pub fn composed_system(&self) -> &str {
        &self.base_system
    }

    /// Tier 3 in force: the session-volatile lines the model reads after the shared prefix.
    pub fn late_system(&self) -> &str {
        &self.late_system
    }

    /// The system string a messages backend is sent: shared prefix, internal late boundary, and
    /// the volatile block. The backend splits it into two system turns; the prefix stays shareable.
    pub(crate) fn provider_system(&self) -> String {
        if self.late_system.is_empty() {
            self.prefix.system.clone()
        } else {
            format!(
                "{}{}{}",
                self.prefix.system,
                letibot_transcript::LATE_SYSTEM_MARK,
                self.late_system
            )
        }
    }

    /// Install the late block on both the harness and its session. Failure to tokenize leaves the
    /// prompt as it stood - a late block is not worth refusing a session for.
    pub(crate) fn set_late_system(&mut self, text: String) {
        self.late_system = text.clone();
        self.cfg.system_late = text.clone();
        let items = if text.trim().is_empty() {
            Vec::new()
        } else {
            vec![TranscriptItem::System {
                text,
                origin: SystemOrigin::Update,
            }]
        };
        if self.session.set_late(&self.engine, items).is_err() {
            self.late_system.clear();
            self.cfg.system_late.clear();
        }
    }

    /// Pin the seat's tool-policy block that the late tier carries, so a restart speaks the same
    /// bytes until a re-seat pins the build's own. Called where a base rebuild re-seats
    /// the late tier: the block describes the seat, not the process that happened to open it.
    pub(crate) fn pin_late_tool_notes(&self) {
        let notes = self
            .cfg
            .seat_overlay
            .as_ref()
            .and_then(|o| o.tool_notes.clone());
        if let Some(store) = &self.store {
            let _ = store.set_late_tool_notes(&self.cfg.session_id, notes.as_deref());
        }
    }

    /// Move the instructions the next base rebuild composes from - what seating a tool or editing
    /// the prompt does. The bytes this session is sent do not move until that rebuild: message 0 is
    /// frozen, and rewriting it is a full cold re-prefill.
    pub fn set_composed_system(&mut self, system: impl Into<String>) {
        self.base_system = system.into();
    }

    pub fn transcript_id(&self) -> &str {
        &self.transcript_id
    }

    pub fn items(&self) -> &[TranscriptItem] {
        &self.session.items
    }

    /// What this session's harness holds, now: the same answer the hub's census gets. Read by a test
    /// comparing the census against the transcript it describes, and by nothing in a daemon.
    pub fn footprint(&self) -> letibot_sessionlog::hub::Footprint {
        crate::footprint::of(&self.footprint_gauges, &self.trail)
    }

    /// Restate the hub's footprint from what this harness holds, at open and from `reconcile`, which
    /// every append goes through. Each call walks the rows: an increment would under-report for ever
    /// after one missed site, and a transcript is a few hundred rows of a few strings each.
    fn restate_footprint(&self) {
        self.footprint_gauges
            .set_ceiling(crate::footprint::ceiling_for(self.cfg.context_window));
        // The late tier's tokens are part of the prompt though not of the ledger's
        // region, so the token count and the bytes both add them or the gauge and the ledger disagree.
        let late = self.session.late_tokens();
        self.footprint_gauges.restate(
            self.session.items.len(),
            self.session.items.iter().map(|i| i.bytes()).sum(),
            self.session.ledger.region().bytes() + std::mem::size_of_val(late),
            self.session.prompt_len(),
        );
    }

    /// The session's todo list as the model last wrote it - the board's
    /// snapshot, which is what a resume restored and what `flush_todos` keeps
    /// durable.
    pub fn todo_list(&self) -> Vec<TodoItem> {
        self.todos.snapshot()
    }

    /// The board's version, which [`Harness::flush_todos`] compares: a caller outside the harness
    /// can tell a pass that moved the board from one that wrote the same rows back over it. The
    /// review pass is the caller - it runs every thirty seconds and must not arm a clock on nothing.
    pub(crate) fn board_version(&self) -> u64 {
        self.todos.version()
    }

    /// Whether a `todo_write` of this session's board is mid-flight: its rows have landed and the wait
    /// the same call attaches has not (`wait_on` for an `ask` goes in after the room takes the
    /// question). The idle plan-check skips such a session rather than naming the row a moment before
    /// the wait registers.
    pub fn todo_write_in_flight(&self) -> bool {
        self.todos.write_in_flight()
    }

    /// This session's watcher set: what queues a background job's or a subagent's settlement for THIS
    /// session, whichever transcript it is speaking by then. A turn arms it through its own sink; this
    /// is for a caller that invokes a tool outside a turn and still wants it watched.
    pub fn job_watchers(&self) -> Option<Arc<JobWatchers>> {
        self.job_watch.clone()
    }

    /// Say what this session holds, if it changed - the head's counter beside *Responding* and the
    /// `N held` on its row in a picker. The room's pen is the one thing that changes without a
    /// settlement, so the daemon's idle pass asks rather than waits to be told.
    pub fn say_held_now(&self) {
        if let Some(w) = &self.job_watch {
            w.say_held();
        }
    }

    /// The sink for a call this session runs OUTSIDE a turn: the operator's own call and their `!` line.
    /// Null, because the transcript row is the durable record and every head draws it; watched, because
    /// a `Backgrounded` outcome is a promise the row makes in words and nothing else delivers it.
    fn unprompted_sink(&self) -> JobWatchSink<letibot_tools::events::NullToolSink> {
        JobWatchSink::new(letibot_tools::events::NullToolSink, self.job_watch.clone())
    }

    /// The board's version, which says the board moved and from whom: `flush_todos` watches it to decide
    /// whether an announcement is owed, and a parked child's loop watches it for the other writer, a
    /// parent's `todo_write target=`. It needs no new channel and cannot disagree with the flush.
    pub fn todo_board_version(&self) -> u64 {
        self.todos.version()
    }

    pub fn ledger_head(&self) -> String {
        self.session.ledger_head()
    }

    /// The ledger's whole token count - prefix and body together - which is the
    /// number a compaction is measured against.
    pub fn ledger_len(&self) -> usize {
        self.session.prompt_len()
    }

    /// The ledger's size in token units: the four-bytes-a-token estimate on a byte ledger,
    /// a measured conversion when one exists, and the exact count on a real tokenizer. sized
    /// as the next request will SEND it, so an over-cap tool result a provider door carries capped
    /// counts capped and never at its stored row's size.
    pub fn shown_ledger_tokens(&self) -> u64 {
        self.wall_count(self.sent_len())
    }

    /// The stable prefix in the units the start banner prints: the same conversion as
    /// [`Harness::shown_ledger_tokens`], since the prefix has no provider measurement of its own.
    pub fn shown_prefix_tokens(&self) -> u64 {
        self.wall_count(self.tokens().len() as u64)
    }

    /// What the raw ledger ids are called in a line that prints them: bytes on a byte vocabulary,
    /// tokens on a real one. Never the same word for both.
    pub fn ledger_unit(&self) -> &'static str {
        if self.engine.vocab().is_bytes() {
            "ledger bytes"
        } else {
            "ledger tokens"
        }
    }

    /// Whether a count derived from this session's ledger is an estimate: a byte-vocabulary
    /// session counts bytes, and a provider nothing has measured yet is estimated until a round.
    pub fn counts_are_estimated(&self) -> bool {
        // Claude Code and Codex report their own provider token counts; no letibot ledger makes
        // them estimates.
        if matches!(
            self.cfg.engine,
            crate::claude_engine::Engine::Claude | crate::claude_engine::Engine::Codex
        ) {
            return false;
        }
        match &self.provider {
            Some(_) => self.cfg.ledger_scale.is_none(),
            None => self.engine.vocab().is_bytes(),
        }
    }

    /// Whether this session's turns go to a metered provider - the case where the
    /// ledger and the provider's count are two different numbers.
    pub fn is_metered(&self) -> bool {
        self.provider.is_some()
    }

    /// Whether a cache miss is the provider's to bill: a cloud provider. The daemon's own server
    /// and a self-hosted provider pay a miss in prefill time, so compaction keeps their prompt warm.
    pub fn cloud_cache(&self) -> bool {
        self.provider.is_some()
            && !self
                .cfg
                .provider
                .as_ref()
                .is_some_and(|p| p.self_hosted(self.cfg.providers_file.as_deref()))
    }

    /// The unit a printed count is in: a count with no unit beside another in a different one is how
    /// `3191928 of 3404045` came to sit on the line above `937686 of 999999`. Three answers on a metered
    /// session, because only one of the three states is a measurement.
    pub fn token_unit(&self) -> String {
        match (&self.provider, self.cfg.ledger_scale) {
            (Some(p), Some(_)) => format!("{} tokens", p.name()),
            // An estimate names what anchors it - a round taken before a switch, or four bytes a token of
            // this ledger - because `deepseek tokens` alone is read as a measurement of deepseek's.
            (Some(p), None) => match self.cfg.carried_note() {
                Some(model) => format!("{} tokens (estimated from {model}'s last round)", p.name()),
                None => format!("{} tokens (estimated, four bytes a token)", p.name()),
            },
            (None, _) if self.engine.vocab().is_bytes() => {
                "tokens (estimated, four bytes a token)".into()
            }
            (None, _) => "tokens".into(),
        }
    }

    /// The whole submitted token vector, for a caller that wants to check the
    /// prefix relation itself.
    pub fn tokens(&self) -> &[letibot_tokencore::TokenId] {
        self.session.ledger.tokens()
    }

    /// The stable prefix's tokens, which the ledger keeps apart from the item rows. The prefix check
    /// compares against exactly this: a system change that appended left these bytes untouched, one
    /// that rewrote the head did not.
    pub fn prefix_tokens(&self) -> &[letibot_tokencore::TokenId] {
        self.session.ledger.prefix_tokens()
    }

    /// The ledger row ids, in order: what pairs an announcement with its body, since
    /// `TranscriptAppended` carries an id and `Hub::record_item` fills the row it names. A caller
    /// checking that pairing reads the ids rather than recomputing them.
    pub fn row_ids(&self) -> Vec<&str> {
        self.session
            .ledger
            .rows()
            .iter()
            .map(|r| r.item_id.as_str())
            .collect()
    }

    /// How many tokens item `i` owns. Zero would mean an item that renders to
    /// nothing, which for an assistant turn is the `content: null` defect one layer
    /// down.
    pub fn row_len(&self, i: usize) -> u32 {
        self.session
            .ledger
            .rows()
            .get(i)
            .map(|r| r.tok_len)
            .unwrap_or(0)
    }

    pub fn endpoint(&self) -> &Endpoint {
        &self.engine.endpoint
    }

    /// A warning on this session's log - the operator's own sentence about something that
    /// did not go as asked. One writer for the two doors that can refuse an attachment, and it goes
    /// through [`Hub::warn`] so the daemon and the harness cannot word one fact two ways.
    pub(crate) fn warn(&self, code: &str, detail: String) {
        self.hub.warn(code, detail);
    }

    /// Everything a turn about to open carries - the room's lines and the results, in arrival order -
    /// taken and NOT yet called delivered: the door marks it once its row is in the transcript, or
    /// hands it back with [`Harness::the_batch_arrived`].
    pub(crate) fn batch_riding_in(&self) -> Option<HeldNow> {
        self.deliveries().map(|d| d.at_turn_start_unread())
    }

    /// The door's row is in the store: what the batch carried is delivered from here, whether or
    /// not the turn's rounds finish. A daemon killed mid-turn must not say it again.
    pub(crate) fn the_batch_stored(&self, now: Option<&HeldNow>) {
        if let (Some(now), Some(d)) = (now, self.deliveries()) {
            d.stored(now);
        }
    }

    /// That batch reached the model, or it did not: `opened` is whether the door's row went in.
    /// A row that never went in leaves what it carried owed, so the next break says it.
    pub(crate) fn the_batch_arrived(&self, now: Option<HeldNow>, opened: bool) {
        let Some(now) = now else { return };
        if now.told.is_empty() {
            return;
        }
        let Some(d) = self.deliveries() else {
            return;
        };
        if opened {
            d.read(&now);
        } else {
            d.put_back(now);
        }
    }

    /// The delivery for this session - see [`Deliveries`]. `None` for a session with no
    /// watcher set, which has nothing to deliver.
    pub(crate) fn deliveries(&self) -> Option<Deliveries> {
        let watch = self.job_watch.clone()?;
        Some(Deliveries::new(
            watch,
            Some(self.todos.clone()),
            crate::delivery::DeliveryLog::under(&self.cfg.daemon_logs(), &self.cfg.session_id),
            self.cfg.held_results_cap,
            &self.hub.session_id(),
            self.cfg.leticode.subagent_answer_inline_chars(),
        ))
    }

    /// This session's monitors, or `None` on a backend that cannot start processes.
    ///
    /// The daemon needs them to arm the wake; nothing else does.
    pub fn monitors(&self) -> Option<&Arc<Monitors>> {
        self.monitors.as_ref()
    }

    /// The operator ends a monitor - the monitors pane's `x`, as `/monitor retire NAME`. The
    /// record says who (`retired by the operator`), so the model's next notice says so, and the
    /// pane's table is refilled at once.
    pub fn retire_monitor_for_operator(&self, name: &str) -> crate::slash::SlashReply {
        let Some(monitors) = self.monitors.as_ref() else {
            return crate::slash::SlashReply {
                lines: vec!["this session has no monitors to retire".into()],
                ok: false,
            };
        };
        let Some(f) = monitors.retire(name, OPERATOR_RETIRE) else {
            return crate::slash::SlashReply {
                lines: vec![format!(
                    "no monitor named `{name}` is watching — it may have fired or expired already"
                )],
                ok: false,
            };
        };
        self.publish_jobs();
        crate::slash::SlashReply {
            lines: vec![format!("monitor `{}` retired; the model is told", f.name)],
            ok: true,
        }
    }

    /// Install this session's standing-notes source, which a head's `ListNotes` is answered from. A
    /// closure rather than a mailbox, and the read happens on the ask, because the notes are the
    /// operator's own files edited in another window. Cheap: a readdir and one read per note.
    fn install_notes_source(&self) {
        let workspace = self.cfg.workspace.clone();
        let global = self.cfg.global_notes();
        let project = self.cfg.project_notes();
        // The box's instruction directories, from the config and not from `$HOME`: the pane
        // re-reads the corpus on every open and the answer is the config's, so a fixture's pane
        // names the files a fixture wrote.
        let box_dirs = self.cfg.box_dirs.clone();
        // The vocabulary the section itself is measured with: a field of its own rather than the
        // engine's, because the pane's read happens on the server's thread and must not measure with the
        // vocabulary the session OPENED on.
        let vocab = self.note_vocab.clone();
        // The session's own backend, shared: the instruction files are read where the session's
        // tools see them, and this closure outlives the call that opened the session.
        let backend = self.runtime.backend.clone();
        if !project.as_os_str().is_empty() {
            self.session_registry
                .set_notes_dir(&self.cfg.session_id, project.display().to_string());
        }
        self.session_registry.set_notes_source(
            &self.cfg.session_id,
            std::sync::Arc::new(move || {
                let files = crate::standing_notes::Reader::new(&*backend, &workspace)
                    .with_notes(project.clone());
                crate::standing_notes::rows(&files, &global, &box_dirs, &vocab)
            }),
        );
    }

    /// Install this session's skills source, which is what a head's `ListSkills` is answered
    /// from - the same rows the prompt's index is composed from, read on the ask.
    fn install_skills_source(&self) {
        let skills = self.skills.clone();
        let seat = open::skill_seat(&self.runtime.registry.names());
        let never: Vec<String> = self.cfg.skills_never_offer().to_vec();
        self.session_registry.set_skills_source(
            &self.cfg.session_id,
            std::sync::Arc::new(move || {
                let (rows, _) = skills.live_rows();
                // A skill this seat cannot use is not listed as usable.
                let live = skills.live_skills();
                rows.into_iter()
                    .filter(|r| {
                        !never.contains(&r.name)
                            && live
                                .iter()
                                .find(|s| s.name == r.name)
                                .is_none_or(|s| skills.unmet(s, &seat).is_none())
                    })
                    .map(|r| letibot_sessionlog::protocol::SkillRow {
                        name: r.name,
                        source: r.source.label(),
                        description: r.description,
                        path: r.path.map(|p| p.display().to_string()),
                    })
                    .collect()
            }),
        );
    }

    /// Somebody hands this session one skill's body: `/skills NAME` and the pane's Enter. The body is
    /// the harness's context row, since a skill file is not anybody's consent. The typed line, or the
    /// rest of it, is `voice`'s own row in the same turn.
    pub fn load_skill(
        &mut self,
        name: &str,
        then: &str,
        voice: &Voice,
    ) -> Result<Reply, HarnessError> {
        let skill = self.skills.load_any(name).map_err(HarnessError::Setup)?;
        if let Some(why) = skill.bind_base_dir(self.runtime.backend.as_ref()) {
            self.hub.warn("skill_dir_unbound", why);
        }
        let words = match then.trim() {
            "" => format!("/skills {name}"),
            then => then.to_string(),
        };
        self.submit_voiced(voice, &words, Vec::new(), vec![skill_message(&skill, "")])
    }

    /// Say what this session is waiting on, if it has changed. Almost every move is caught by the hub
    /// itself, so this is for the changes with no event at all: a monitor firing on the waiter's own
    /// thread, a settlement queued by a watcher, a prompt sitting in the command queue. Not a timer.
    pub(crate) fn publish_activity(&self) -> bool {
        self.hub.refresh_activity()
    }

    /// The cursor into settled monitors, shared with this session's steering source
    /// so a firing is delivered exactly once however it is noticed.
    pub fn monitor_cursor(&self) -> &Arc<AtomicUsize> {
        &self.monitor_cursor
    }

    /// Say that this session's monitor wake is armed, so the disclosure stops calling it a poll. A
    /// setter because arming is the daemon's act, and a harness claiming a wake it was not given would
    /// be the banner defect this file has already paid for.
    pub fn declare_monitor_wake(&mut self) {
        self.wiring.monitor_wake = crate::config::MonitorWake::Armed;
    }

    /// The waiter was asked for and could not be started. The caller still publishes the `Warning` with the error; this is the banner's half.
    /// A bool would read like a session nobody armed, and *POLL ONLY* would send a reader after a useless knob.
    pub fn declare_monitor_wake_failed(&mut self) {
        self.wiring.monitor_wake = crate::config::MonitorWake::Failed;
    }

    // The metrics instruments' harness half: each call site in this file is one line, and what the
    // line needs from the harness is here in one block, so a merge that moves a site moves one line.

    fn meter_round(&mut self, m: &letibot_turn::metrics::TurnMetrics, ledger: u64) {
        let provider = self.provider.as_ref().map(|p| p.name());
        let (session, transcript) = (&self.cfg.session_id, &self.session.transcript_id);
        self.meter.round(session, transcript, m, ledger, provider);
    }

    /// The first token of a live round after a wall hit closes the wait: the row `window_full.ttft`.
    /// A round that generated nothing leaves the hit pending for the next round or the turn's end.
    fn meter_window_full(&mut self, m: &letibot_turn::metrics::TurnMetrics, round: usize) {
        self.rolling_note_round(m);
        if self.wall_hit.is_none() {
            return;
        }
        if m.predicted_tokens == 0 && m.first_byte_ms.is_none() {
            return;
        }
        let (ttft, upper_bound) = match m.first_byte_ms {
            Some(ms) => (ms, false),
            // No first byte was timed but the round generated: its own wall time is the upper bound.
            None => (m.wall_ms, true),
        };
        self.answer_the_wall_hit(round as u32, &m.turn_id, ttft, upper_bound);
    }

    fn meter_nag(&mut self, named: Option<&str>) {
        let status = named.and_then(|r| self.row_status(r));
        let operators = named.is_some_and(|r| self.row_is_operators(r));
        let session = self.cfg.session_id.clone();
        self.meter.nag(&session, named, status, operators);
    }

    /// The plan check that opened no turn: the same instrument, the other outcome, so a
    /// quiet check is counted and is never read as a round that was sent.
    fn meter_nag_quiet(&mut self) {
        let session = self.cfg.session_id.clone();
        self.meter.nag_quiet(&session);
    }

    /// `causes` in the order `wake` gathers them: queue, monitor, result, due row.
    fn meter_wake(&mut self, causes: [usize; 5], ran: bool) {
        let named = ["queue", "monitor", "result", "due", "held"];
        let causes: Vec<(&str, usize)> = named.into_iter().zip(causes).collect();
        crate::instruments::wake(&mut self.meter, &self.cfg.session_id, &causes, ran);
    }

    /// An automatic compaction: `(before, ledger before, sent before)`; the after is read here.
    /// `door` is which door asked, since a fold the operator did not ask for is read differently by
    /// whoever is watching the bill: `pre-wall`, `refused-door` or `cold-wake`. Both ledger counts are
    /// the SENT prompt (`Harness::sent_len`), as `before.0` is: the raw ledger leaves out the late
    /// block. `why` labels a fold that did not land by what stopped it, so failures count by cause.
    fn meter_compaction(
        &mut self,
        door: &str,
        ok: bool,
        started: Instant,
        before: (u64, u64, u64),
        why: Option<&'static str>,
    ) {
        let after = self.sent_len();
        let outcome = if ok { "ok" } else { "failed" };
        let shown = (before.0, self.wall_count(after));
        let unit = self.token_unit();
        let parts = self.sent_parts();
        let session = self.cfg.session_id.clone();
        self.note_fold(ok, started.elapsed().as_millis() as u64);
        crate::instruments::compaction(
            &session,
            door,
            outcome,
            started,
            shown,
            (before.1, after),
            (before.2, parts),
            &unit,
            why,
        );
    }

    /// What this session's model is told about the queues: a repository whose target declares no gate,
    /// said once per daemon with `merge_gate` as the way forward. `watch_opened_pr` arms the watches on
    /// a pull request this session just opened - the daemon's own act, so it carries no actor.
    pub(crate) fn watch_opened_pr(&self, url: &str, n: u64) -> String {
        let mut armed = Vec::new();
        let mut refused = Vec::new();
        for (name, call) in crate::pr_watch::watch_calls(url, n) {
            if self
                .monitors
                .as_ref()
                .is_some_and(|m| m.get(&name).is_some())
            {
                continue;
            }
            let r =
                self.runtime
                    .invoke_operator("pr-watch", &call, &mut letibot_tools::NullToolSink);
            if r.outcome == letibot_transcript::ToolOutcome::Ok {
                armed.push(name);
            } else {
                let why = r.payload.lines().next().unwrap_or("").to_string();
                refused.push((name, why));
            }
        }
        if !armed.is_empty() {
            eprintln!(
                "  {} · watching {url}: {}",
                self.cfg.session_id,
                armed.join(", ")
            );
        }
        crate::pr_watch::told(url, &armed, &refused)
    }

    /// A plugin layer's look at a tool result: the text the model is about to read, and anything the
    /// layer asked to watch. It changes the payload in place, because that is the one string every later
    /// reader uses, so a rewrite after any of them would be a result nobody recorded.
    fn plugin_result(
        &self,
        call: &letibot_transcript::ToolCall,
        outcome: &str,
        payload: &mut String,
    ) {
        let Some(host) = self.plugin_host() else {
            return;
        };
        let asked = letibot_plugin::Call::new(
            call.name.clone(),
            serde_json::from_str(&call.arguments).unwrap_or(serde_json::Value::Null),
        );
        let Some(answered) = host.on_tool_result(&self.hub, &asked, outcome, payload) else {
            return;
        };
        let out = answered.out;
        let text = match out.said() {
            letibot_plugin::tool_result::Said::Unchanged => None,
            letibot_plugin::tool_result::Said::Text(text) => Some(text.into_owned()),
            letibot_plugin::tool_result::Said::Appended(suffix) => {
                Some(format!("{payload}{suffix}"))
            }
        };
        if let Some(text) = text {
            // A layer's words are held to the budget the spill spent on this call: the payload it
            // saw was already bounded, so an answer that grows it is a plugin spending context.
            let cap = self.runtime.inline_cap(&call.name, &asked.arguments);
            *payload = crate::plugins::bounded_result(text, cap);
        }
        for arm in &out.arm {
            let said = self.arm_plugin_monitor(arm);
            payload.push_str(&said);
        }
    }

    /// Arms a monitor a layer asked for, through the ungated door, because nobody asked this
    /// session's model for the watch and so no gate is owed it. The daemon's own act, so it carries no
    /// actor, and the monitor tool's own rules apply unchanged.
    fn arm_plugin_monitor(&self, arm: &letibot_plugin::tool_result::Arm) -> String {
        let name = arm.plugin.clone();
        if self
            .monitors
            .as_ref()
            .is_some_and(|m| m.get(&name).is_some())
        {
            return format!(
                "\n[harness] `{name}` is already watching, so the layer's request to arm it again \
                 was left alone"
            );
        }
        let call = crate::plugins::arm_call(arm);
        let r = self
            .runtime
            .invoke_operator("plugin-arm", &call, &mut letibot_tools::NullToolSink);
        if r.outcome == letibot_transcript::ToolOutcome::Ok {
            format!(
                "\n[harness] `{name}` is watching now (monitor `{name}`); `monitor` with action \
                 \"retire\" ends it"
            )
        } else {
            format!(
                "\n[harness] `{name}` was not armed: {}",
                r.payload.lines().next().unwrap_or("")
            )
        }
    }

    /// Whose subagent this session is, as the open settled it: resolved once by `Registry::parent_for`,
    /// so a child stays a child for the life of the process and the room's door, the settings row and
    /// the store row cannot disagree.
    pub fn parent_session(&self) -> Option<&str> {
        self.cfg.parent_session_id.as_deref()
    }

    /// Install the runner from outside this crate, which an integration test needs to stand a
    /// child in: a real one is a session and a thread, and the claim is about who is told to stop.
    #[doc(hidden)]
    pub fn set_subagents_for_test(
        &mut self,
        runner: Arc<dyn letibot_tools::builtins::task::TaskRunner>,
    ) {
        self.subagents = runner;
    }

    /// Monitors this daemon recorded that are no longer live are closed in the store, so a
    /// restart re-arms only what was really watching. Called where a firing, a retirement or an
    /// expiry has just been seen (a wake, a turn's end).
    fn sync_monitor_records(&mut self) {
        let (Some(monitors), Some(at)) = (&self.monitors, self.cfg.store_at()) else {
            return;
        };
        let mut live = monitors.live_names();
        live.sort();
        // Only when the live set moved - a wake is frequent and a store open is not free, and
        // the only change this records is a monitor leaving the live set.
        if live == self.monitors_seen_live {
            return;
        }
        self.monitors_seen_live = live.clone();
        let me = self.session_registry.instance();
        let Ok(store) = at.open_existing() else {
            return;
        };
        for m in store.monitors_of(&self.cfg.session_id).unwrap_or_default() {
            if m.live && m.instance == me && !live.contains(&m.name) {
                let _ = store.end_monitor(&self.cfg.session_id, &m.name);
            }
        }
    }

    /// What a resume rebuilt, or `None` for a session opened fresh.
    pub fn resumed(&self) -> Option<&ResumeReport> {
        self.resumed.as_ref()
    }

    /// The notes `open` made about a session it did not resume - see the field.
    /// Empty for a resumed session, whose notes are in [`Harness::resumed`].
    pub fn open_notes(&self) -> &[String] {
        &self.open_notes
    }

    /// The authorisation trail this session would show an adjudicator right now. Public because it is the
    /// input to a decision taken on the operator's behalf, and the trail has to be readable without going
    /// through a denial.
    pub fn trail(&self) -> AuthorisationTrail {
        self.trail.trail()
    }

    /// The intent ledger, for a head that wants to draw the board.
    pub fn intent(&self) -> &Arc<IntentLedger> {
        &self.intent
    }

    /// The operator's answer to a row's question, between turns: applied to the board, persisted and
    /// announced, with the line the model must be told handed back for the caller's turn. The mid-turn
    /// half is `HubSteering`'s arm and both go through `crate::operator_ask::settle`.
    pub fn answer_operator_ask(
        &mut self,
        content: &str,
        question: &str,
        answer: &letibot_sessionlog::question::QuestionAnswer,
    ) -> Result<String, String> {
        let line = crate::operator_ask::settle(&self.todos, content, question, answer)?;
        self.flush_todos_or_say("the operator's answer");
        Ok(line)
    }
}

/// How many bytes of a job's output one read returns: enough that a build log's tail is a single read,
/// with the next offset named when it is not. One constant, or the slash reply and the pane's window
/// page each other in circles.
pub const JOB_OUTPUT_WINDOW: usize = 16 * 1024;

// The end-to-end test of the merge queue's enqueue, declared here because it tests THIS module's private
// runner, which a crate can only reach from inside itself.
mod clear;
pub use clear::{ClearReport, clear_reply};

// A transcript whose rows do not rebuild under the prefix it names - the repair to the fork
// that a store already in that state needs, so a conversation is not refused for ever. See the
// module's header for the shape it is, and why only that shape is repaired.
mod children;
// The shadow's hooks into a session: its position, the turn_end trigger and what a verdict does.
mod shadow_seat;
pub(crate) mod switch_ask;
pub(crate) use switch_ask::{ReadAs, SwitchAsk};
// Where each open session's own watcher set and slots are, by id - see the module's header.
pub(crate) mod admission;
// `/remote-control`: the session's exposure to the head API - its store row and the settings row
// a head draws the status mark from.
mod remote_control;
// `/priority`: which of the box's server queues this session's model requests claim - the
// operator's word over the reading of who is looking at it.
mod priority;
// `/login chat` and `/logout chat`: link a LibreChat account to the head API by its pairing code,
// and revoke a linked label.
mod login_chat;
// The session's own cap on its running subagents: `/subagents`, the store row behind it, and the
// settings row that shows the number in force. See the module's header.
mod subagent_cap;
pub(crate) mod trees;
// A session's estate - what it was still holding when it ended, what ended with it, and what
// it handed to the session that outlives it. See the module's header for why the substrate's own
// reaping is not the whole answer for a subagent.
mod estate;
mod fork;
pub use estate::{Estate, estate_said, settle_estate};
pub use fork::{ForkOutcome, fork_reply};
mod deliveries;
mod error;
// A subagent's per-directory `AGENTS.md`, handed over the first time a tool touches it.
mod door_limits;
pub use door_limits::forget_daemon_wide_limits;
pub(crate) mod guidance;
mod head_slash;
mod hub_io;
// The harness's half of `pending_intent`: which rows deliver an intent, and the mark each carries.
mod intents;
pub use intents::{Delivery, MessagePayload, one_row, separator};
pub(crate) mod comeback;
mod job_window;
mod jobs;
mod late_pin;
pub(crate) mod limit;
mod limit_hook;
pub use limit_hook::QuestionSlot;
mod models;
mod move_fold;
pub(crate) mod nags;
mod note_accept;
pub(crate) mod open;
mod opshell;
mod parts;
// The two placement-log rows only the harness can write - the round as it was decided, and
// the turn as it closed. The log itself is `crate::placement`.
mod placement;
/// The bar a self-hosted door gets when it says nothing about its own prefill: the prompt size
/// against the speed this door has already shown. Read by `prefill_watch` and learned from by the
/// round loop.
mod prefill_estimate;
mod prefill_watch;
mod prefix_repair;
/// The head a turn sends, against the head the turn before sent: where they part, the whole
/// conversation behind the cut re-prefills, and this is the one line that says so.
mod prefix_watch;
// A door's published price window: the `models.price` row a head draws and one warning per turn of
// it. Data from `letibot_provider::pricing`, never a rule of this tree.
mod pricing;
mod queue;
// A refusal's prose and a probe's body head have the same rule: neither may put a key in a log.
pub(crate) mod refusal;
mod room;
// The seats a model server has, counted at the SERVER (`GET /slots`) so a fleet's other
// hosts count too. Refuses a move onto a full door, skips one as a `[fallback]` candidate, and
// waits out a round already on it, said.
pub(crate) mod seats;
// Every tool result is bounded at write in BYTES by the cap its tool renders under.
mod claude_turn;
pub(crate) use claude_turn::release as release_claude;
mod codex_turn;
pub(crate) use codex_turn::release as release_codex;
mod stored;
mod trail;
mod turns;
pub use turns::Voice;
pub(crate) mod usage;
pub(crate) mod warm;
// `/prune`: the fork that carries every row with the oldest bodies stubbed - the one fork with
// no model behind it. See the module's header for the rules it keeps.
mod prune;
pub(crate) mod rolling;
pub use prune::{PruneReport, prune_reply};
mod wall;
// The wait a session spends at its context wall - the hit, the folds under it, and the token that
// answers it. See the module's header.
pub(crate) mod window_full;
#[cfg(test)]
pub(crate) use children::steer_for_turn;
#[cfg(test)]
pub(crate) use children::{
    AnswerOnce, ChildCommand, ChildHold, PlacedChild, SUBAGENT_TITLE_MAX, TaskSlot,
    a_child_that_ends_stops_its_own, child_command, child_leave_said, children_stopped_notice,
    finish_child_thread, hold_is_over, inherited_spawn_model_in, mint_sub_id_at, name_repos,
    owed_answers, release_delivered, repos_under, stoppable_children, subagent_ask_target,
    subagent_depth_refusal, subagent_title, unsettled_children,
};
pub use children::{
    ChildExit, ChildTurns, JOBS_TURN_BACKS, SubagentModel, derive_title, held_said,
    jobs_open_notice, later_turn, message_from_a_session, newest_answer, open_job_clause,
    open_jobs_answer_line, open_jobs_clause, serve_child_under, subagent_model, subagent_model_in,
    turn_back_for_jobs, turn_end_news, turned_back_for_its_jobs, waiting_on_jobs, waiting_said,
    waiting_where,
};
pub(crate) use children::{
    HarnessTaskRunner, TaskSlots, a_child_turn_ended, a_later_turn_runs,
    a_parked_childs_turn_ended, child_mode_source, git_in, say_a_childs_turn, steer_for_turn_over,
    stop_children_first, visible_text,
};
pub(crate) use deliveries::{
    Deliveries, HeldNow, OPERATOR_RETIRE, Said, graced_endings, human_secs, monitor_entries_of,
    monitor_facts, monitor_notice, notice_row,
};
pub use deliveries::{JOB_CLOSING, MONITORS_ENDED_SHOWN};
#[cfg(test)]
pub(crate) use deliveries::{
    completion_notice, completion_notices, meanwhile_notice, subagent_notice,
};
pub use error::HarnessError;
pub use error::Worktree;
pub(crate) use error::said_failure;
pub use hub_io::{HubAdmissions, HubDenials, HubSteering};
pub use job_window::{JobFate, JobWindow};
pub(crate) use job_window::{
    VM_LOST, claude_task_window, due_notice, live_job_output, progress_lines, vm_child_finish,
    vm_jobs_lost_line,
};
#[cfg(test)]
pub(crate) use job_window::{
    due_rows, fate_line, fate_of, job_window_for, next_job_offset, recorded_job_lines, tail_file,
};
#[cfg(test)]
pub(crate) use models::switch_back_said;
pub use models::{LocalSwitch, TurnModelBack, local_switch_decision, local_url_authority};
pub(crate) use models::{
    NO_MODEL_CHOSEN, OwnServer, PendingSwitch, SwitchBack, SwitchWhen, key_is_missing,
    key_is_replaceable, leftover_hint, model_name_of, over_the_window, parse_local_url,
    seat_local_model, superseded, told_once, vocab_differs,
};
pub(crate) use open::{
    STORE_BUSY_PATIENCE, first_sentence, latest_box_stop, load_gguf, persist_marks, provider_notes,
    render_sampling, scoped_provider, tool_names, tool_schemas, vocab_basename, wire_turns,
};
pub use open::{
    VerbatimFit, build_provider, engine_for, instructions_of, mode_in_vm, notes_fingerprint,
    pins_fingerprint, prefix_fingerprint, scratch_dir, stale_prefix_sentence,
    stale_prompt_for_the_model, surroundings_for, verbatim_fit, vm_copy_for, worktree_build_env,
};
#[cfg(test)]
pub(crate) use open::{
    base_role_for_seat, confined_grants, downgraded_ruleset, role_for, role_for_seat,
};
pub use parts::Parts;
pub use trail::TrailMirror;
pub(crate) use trail::{ASK_USER_QUESTION, asked_rows, operator_answer_text, question_row_text};
pub use turns::abandoned_calls;
#[cfg(test)]
pub(crate) use turns::reconcile_rows;
pub(crate) use turns::{CapturingSink, MAX_HTTP_RETRIES, Outage, one_line, provider_refusal};
// The sweep's own two, for the pass in `sessions` that decides which sessions it spends: the
// cursor's `has_work` is the fact the pass is cheap by, and the row probe is how a test counts
// what a pass walked.
#[cfg(test)]
pub(crate) use turns::{SWEPT_ROWS, SweptCalls};
pub use wall::{
    CompactReport, Cut, ForkReport, ForkTail, Judged, ReseatReport, reseated_for_the_model,
};
#[cfg(test)]
pub(crate) use wall::{
    Resident, fold_leaves_room, fold_split_with_room, grown_with_how, reread_said, roll_resident,
    schema_change, smaller_tail, wall_stops_round,
};
pub(crate) use wall::{
    UnsealedFork, WallAnchor, compacted_line, reasoning_text, recovered_scale, round_backstop,
    sent_scale, wall_stops_this_round,
};

// The branch is the deliverable - the brief's rule checked when a worktree child's turn ends,
// and the line its parent reads when it ends dirty anyway. See the module's header.
pub mod deliverable;

#[cfg(test)]
mod queue_e2e;

#[cfg(test)]
mod tests;

/// The model half of layer B, built from the config, or a refusal naming the missing piece. One function
/// because two points need it: `--adjudicator model` puts it before the gate alone and `/supervise`
/// puts it before a person. `asked_by` names whichever asked, so the refusal names the right flag.
pub(crate) fn model_adjudicator(
    cfg: &Config,
    asked_by: &str,
    hub: Option<Arc<Hub>>,
) -> Result<Box<dyn Adjudicator>, HarnessError> {
    // Built the one way, so the daemon's start asks the guard the gate asks.
    let Some(oracle) = crate::oracle::the_configured_guard(cfg) else {
        return Err(HarnessError::Setup(format!(
            "{asked_by} needs `--oracle HOST:PORT`: ModelAdjudicator takes an \
             AuthorisationOracle and there is nothing to put behind it. This refuses \
             rather than falling back to a person, because a session that asked for \
             layer B and silently got always-ask is the lie `automode`'s Oracle \
             prerequisite exists to prevent."
        )));
    };
    // Layer A, re-derived per request from the command as the program will receive
    // it. Not copied from the request's own `baseline` string: that is prose for a
    // human, and the adjudicator needs the classification.
    let surroundings = letibot_tools::intent::Surroundings::default();
    Ok(Box::new(
        letibot_tools::ModelAdjudicator::new(
            Box::new(oracle),
            move |req: &letibot_tools::AdjudicationRequest| {
                let cmd = req
                    .arguments
                    .get("command")
                    .and_then(|v| v.as_str())
                    .unwrap_or("");
                letibot_tools::intent::Baseline::of_command_with(cmd, &surroundings, &req.scripts)
            },
        )
        // The wait, announced before it starts: consulting the guard costs seconds on this box, and a turn
        // that pauses with nothing on screen reads as a hang. `ToolProgress` is what a head already renders
        // as the latest note on the running call.
        .with_notice(
            move |req: &letibot_tools::AdjudicationRequest, note: &str| {
                if let Some(h) = &hub {
                    h.publish(SessionEvent::ToolProgress {
                        turn_id: req.turn_id.clone(),
                        call_id: req.call_id.clone(),
                        note: note.to_string(),
                    });
                }
            },
        ),
    ))
}

#[cfg(test)]
mod gatekeeper_reviews {
    //! The seats a review child and a notes keeper run in, and the mark a head hides them by.
    //! What a reviewer's state and its verdict do to the queue's rows is asserted with the
    //! queues themselves (`mergequeue::serve::tests`).
    use super::*;
    use letibot_tools::gatekeeper::ReviewRequest;

    fn req() -> ReviewRequest {
        ReviewRequest {
            brief: "make the reader keep the last record".into(),
            branch: "agent/reader".into(),
            base_sha: "abc123".into(),
            cut_from: String::new(),
            head_sha: "def456".into(),
            cwd: String::new(),
            test_changes: letibot_tools::gatekeeper::TestChanges::default(),
        }
    }

    /// A session above its repositories is told which ones it can name - `task_start`'s
    /// refusal when its root is in no repository.
    #[test]
    fn the_repositories_under_a_root_are_named() {
        let root = std::env::temp_dir().join(format!("letibot-repos-under-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        for d in [
            "app/.git",
            "libs/core/.git",
            "libs/core/nested/.git",
            "notes",
            "target/x/.git",
        ] {
            std::fs::create_dir_all(root.join(d)).unwrap();
        }
        let found = repos_under(&root, 3);
        let said = name_repos(&root.display().to_string(), &found);
        assert!(said.contains("`/app`") || said.contains("`app`"), "{said}");
        assert!(said.contains("libs/core"), "{said}");
        assert!(
            !said.contains("nested"),
            "a repository is not descended into: {said}"
        );
        assert!(!said.contains("target"), "{said}");
        assert_eq!(name_repos("/x", &[]), "");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn the_gatekeeper_is_a_seat_and_the_head_can_tell_its_child_apart() {
        assert_eq!(Seat::parse("gatekeeper").unwrap(), Seat::Gatekeeper);
        assert_eq!(Seat::Gatekeeper.as_str(), "gatekeeper");
        assert!(
            !Seat::Gatekeeper.needs_writable_backend(),
            "a reviewer writes nothing"
        );
        // The child's title is cut from the brief's first line, and the head hides a child whose
        // title begins with the mark - so the brief must begin with it, word for word.
        assert!(
            letibot_tools::gatekeeper::review_prompt(&req())
                .starts_with(letibot_sessionlog::GATEKEEPER_TITLE_PREFIX),
            "the review brief no longer begins with the head's mark"
        );
    }

    /// The notes keeper is a seat, and the seat is what confines it: `notes` needs a writable backend, and
    /// what keeps it out of the code is having no `write`, no `edit`, no `bash` and no child. A reviewer
    /// reads the references (web search and fetch) and never the room.
    #[test]
    fn the_reviewer_seat_reads_the_web_when_the_session_has_it() {
        let mut cfg = Config::for_this_box("/tmp");
        cfg.web_fetch = true;
        cfg.web_search = Some("brave".into());
        let role = role_for_seat(Seat::Gatekeeper, &cfg);
        for wanted in ["web_fetch", "web_search"] {
            assert!(
                role.tools.iter().any(|t| t == wanted),
                "a reviewer must be seated with `{wanted}`: {:?}",
                role.tools
            );
        }
        assert!(
            !role.tools.iter().any(|t| t == "room"),
            "and not with the room: {:?}",
            role.tools
        );
        // Both switched off by hand: `for_this_box` reads the box's own providers file, and a
        // web-search key there would seat the tool on a config this test means to be bare.
        let mut bare_cfg = Config::for_this_box("/tmp");
        bare_cfg.web_fetch = false;
        bare_cfg.web_search = None;
        let bare = role_for_seat(Seat::Gatekeeper, &bare_cfg);
        assert!(
            !bare
                .tools
                .iter()
                .any(|t| t == "web_fetch" || t == "web_search"),
            "without them on the session, nothing is seated: {:?}",
            bare.tools
        );
    }

    /// The MCP doors seat only with an enabled `[mcp]` server, so a session without one keeps its
    /// prompt; a reviewer never gets them.
    #[test]
    fn the_mcp_doors_seat_only_when_a_server_is_configured() {
        let doors = ["mcp_search", "mcp_call"];
        let mut cfg = Config::for_this_box("/tmp");
        cfg.leticode_user = Default::default();
        let bare = role_for_seat(Seat::Coder, &cfg);
        assert!(
            !bare.tools.iter().any(|t| doors.contains(&t.as_str())),
            "{:?}",
            bare.tools
        );
        cfg.leticode_user.mcp.insert(
            "fs".into(),
            crate::leticode_config::McpServerKeys {
                command: Some("srv".into()),
                enabled: true,
                ..Default::default()
            },
        );
        let seated = role_for_seat(Seat::Coder, &cfg);
        for d in doors {
            assert!(
                seated.tools.iter().any(|t| t == d),
                "{d}: {:?}",
                seated.tools
            );
        }
        let reviewer = role_for_seat(Seat::Gatekeeper, &cfg);
        assert!(!reviewer.tools.iter().any(|t| doors.contains(&t.as_str())));
        cfg.leticode_user.mcp.get_mut("fs").unwrap().enabled = false;
        assert_eq!(role_for_seat(Seat::Coder, &cfg).tools, bare.tools);
    }

    #[test]
    fn the_notes_keeper_is_a_seat_that_repairs_memory_and_cannot_touch_code() {
        assert_eq!(Seat::parse("notes_keeper").unwrap(), Seat::NotesKeeper);
        assert_eq!(Seat::parse("keeper").unwrap(), Seat::NotesKeeper);
        assert_eq!(Seat::NotesKeeper.as_str(), "notes_keeper");
        assert!(
            Seat::NotesKeeper.needs_writable_backend(),
            "the `notes` tool writes, and a read-only backend refuses it"
        );
        assert!(
            !Seat::NotesKeeper.needs_exec_backend(),
            "a keeper runs nothing: the commits a note cites were resolved for it"
        );
        let seat = base_role_for_seat(Seat::NotesKeeper, &Config::for_this_box("/tmp"));
        for forbidden in ["write", "edit", "bash", "task", "task_start"] {
            assert!(
                !seat.tools.iter().any(|t| t == forbidden),
                "the notes keeper must not be seated with `{forbidden}`: {:?}",
                seat.tools
            );
        }
        assert!(
            seat.tools.iter().any(|t| t == "notes"),
            "and it must be seated with the one writer that keeps a note a note: {:?}",
            seat.tools
        );
    }

    /// The keeper's brief begins with the mark, on the gatekeeper's rule - so the piece that
    /// spawns one has nothing to change here when it lands.
    #[test]
    fn the_keepers_brief_begins_with_the_mark() {
        use letibot_tools::notes_keeper::{KeeperRequest, NoSupersession, TITLE_PREFIX};
        let root = std::env::temp_dir().join(format!("letibot-keeper-seat-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join(".letibot/notes")).expect("mkdir");
        let note = root.join(".letibot/notes/x.md");
        std::fs::write(&note, "a note about `crates/tools/src/notes_keeper.rs`\n").expect("write");
        let req = KeeperRequest::gather(&root, &note, &NoSupersession).expect("gather");
        let prompt = letibot_tools::notes_keeper::keeper_prompt(&req);
        assert!(
            prompt.starts_with(TITLE_PREFIX),
            "the keeper's brief no longer begins with the mark"
        );
        assert!(
            prompt.contains("notes_keeper.rs"),
            "the evidence rides along"
        );
        let _ = std::fs::remove_dir_all(&root);
    }
}

/// What an admission says on the transcript: the one line an operator reads while the work happens.
/// The row the gate writes is the record; this is the channel beside it, and the only thing that can go
/// wrong is a sentence that does not say which command ran or which rule said so.
#[cfg(test)]
mod gate_admissions {
    use super::*;

    fn notice() -> letibot_tools::adjudicate::AdmissionNotice {
        letibot_tools::adjudicate::AdmissionNotice {
            request_id: "adj-s-test-0001".into(),
            turn_id: "t1".into(),
            tool: "bash".into(),
            summary: "`bash` wants exec access to `cargo test --offline`".into(),
            basis: "admitted: inside the measured boundary (D16). …".into(),
            mode: "writes allowed".into(),
            boundary: "bubblewrap 0.11.1".into(),
        }
    }

    /// One line, naming the command and the rule - and no second `bash` in it.
    #[test]
    fn the_line_names_the_command_and_the_rule() {
        use letibot_tools::adjudicate::AdmissionSink;
        let lines: std::sync::Arc<std::sync::Mutex<Vec<String>>> = Default::default();
        HubAdmissions::new(lines.clone()).admitted(&notice());
        HubAdmissions::new(lines.clone()).admitted(&notice());
        let said = lines.lock().unwrap_or_else(|e| e.into_inner()).clone();
        assert_eq!(said.len(), 2, "one line per admission, in order");
        assert_eq!(
            said[0],
            "admitted without asking — `bash` wants exec access to `cargo test --offline` · \
             inside the measured boundary (bubblewrap 0.11.1, writes allowed), the row \
             and `/gate` carry the full reason"
        );
        assert_eq!(said[0].lines().count(), 1, "a notice is one line");
        // A review number is not a name the model can look up, and this line is read by it.
        assert!(!said[0].contains("D16"), "{}", said[0]);
    }
}
