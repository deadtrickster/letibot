//! The runtime: what happens between a `ToolCall` coming out of the parser and a
//! `TranscriptItem::ToolResult` going back in. Every clause that is not a property
//! of one tool lives here; clause 1 is each tool's own.

use letibot_transcript::{ToolCall, ToolOutcome, TranscriptItem};
use serde_json::Value;

use crate::args::{Repair, salvage};
use crate::backend::ExecBackend;
use crate::events::{ToolEvent, ToolEventSink, payload_digest};
use crate::result::ToolResult;
use crate::schema::{Access, ToolSchema, lint_description};
use crate::spill::{SpillContext, Spiller};

/// What came back from asking whether a path may enter the session's view.
/// The outcomes are not two: a refusal is somebody saying no, `Covered` is a grant already in
/// hand (so no question was asked), and `NotAsked` is nobody having been asked at all, which is
/// the same distinction `not_run` draws.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ViewGrant {
    Granted {
        writable: bool,
    },
    /// A grant this session (or its tree) already holds covers the path. No card was raised, and
    /// the path still has to be bound into THIS session's view: the grant may have been made in
    /// a sibling's.
    Covered {
        writable: bool,
    },
    Refused(String),
    NotAsked,
}

impl ViewGrant {
    /// The access this answer gives the path, if it gives one.
    pub fn writable(&self) -> Option<bool> {
        match self {
            ViewGrant::Granted { writable } | ViewGrant::Covered { writable } => Some(*writable),
            _ => None,
        }
    }
}

/// What a tool hands back. The outcome is the tool's decision and the runtime
/// never widens it.
#[derive(Debug, Clone, PartialEq)]
pub struct Invocation {
    pub outcome: ToolOutcome,
    pub payload: String,
    /// Clause 1's voice: what the tool did about a miss.
    pub notes: Vec<String>,
    /// Both sides of every file this call changed, for a head to draw. Empty for every
    /// tool that changed nothing, including a write that was a no-op: a diff of no
    /// change draws an empty card, and an empty card reads as a bug. `edit`/`write` push
    /// one; a `bash` call that swept several pushes each (R161).
    pub edits: Vec<crate::edit::FileEdit>,
    /// Paths this call could not see because they are outside the session's
    /// filesystem view, and what the call wanted to do with each. Read off the boundary, not
    /// guessed from the output; empty for every call that saw everything it named. Non-empty
    /// raises a grant decision.
    pub needs_in_view: Vec<crate::view::ViewAsk>,
    /// Bytes this call read that are not text, an image today. A field and not an event
    /// because the row is the durable artifact; unlike `edit`, which is display-only,
    /// this one exists to be sent. `None` for every call but one.
    pub media: Option<crate::media::Media>,
}

impl Invocation {
    pub fn ok(payload: impl Into<String>) -> Self {
        Invocation {
            outcome: ToolOutcome::Ok,
            payload: payload.into(),
            notes: Vec::new(),
            edits: Vec::new(),
            needs_in_view: Vec::new(),
            media: None,
        }
    }

    /// No result, and the body is whatever helps the caller correct itself.
    pub fn abstained(reason: impl Into<String>, payload: impl Into<String>) -> Self {
        Invocation {
            outcome: ToolOutcome::Abstained {
                reason: reason.into(),
            },
            payload: payload.into(),
            notes: Vec::new(),
            edits: Vec::new(),
            needs_in_view: Vec::new(),
            media: None,
        }
    }

    pub fn failed(reason: impl Into<String>, payload: impl Into<String>) -> Self {
        Invocation {
            outcome: ToolOutcome::Failed {
                reason: reason.into(),
            },
            payload: payload.into(),
            notes: Vec::new(),
            edits: Vec::new(),
            needs_in_view: Vec::new(),
            media: None,
        }
    }

    /// The deadline passed and the command was killed. The process is not left running in
    /// the background, it is terminated, and the payload says how to ask for more time.
    pub fn timed_out(payload: impl Into<String>) -> Self {
        Invocation {
            outcome: ToolOutcome::Timeout,
            payload: payload.into(),
            notes: Vec::new(),
            edits: Vec::new(),
            needs_in_view: Vec::new(),
            media: None,
        }
    }

    /// Nothing ran: not a denial, not an abstention, not a failure. [`crate::attach`]
    /// builds the sentence for `why`, so every tool with nothing behind it says the
    /// same shape. The fourth outcome needs a constructor of its own.
    pub fn not_run(why: impl Into<String>, payload: impl Into<String>) -> Self {
        Invocation {
            outcome: ToolOutcome::NotRun { why: why.into() },
            payload: payload.into(),
            notes: Vec::new(),
            edits: Vec::new(),
            needs_in_view: Vec::new(),
            media: None,
        }
    }

    /// Still running, and here is the handle: not finished, not failed. Without a
    /// constructor of its own this outcome is spelled as one of the other three, and
    /// every one of them says something false here.
    pub fn backgrounded(
        handle: impl Into<String>,
        ran_for: std::time::Duration,
        how: letibot_transcript::Backgrounding,
        next: impl Into<String>,
        payload: impl Into<String>,
    ) -> Self {
        Invocation {
            outcome: ToolOutcome::Backgrounded {
                handle: handle.into(),
                ran_for_ms: ran_for.as_millis() as u64,
                how,
                next: next.into(),
            },
            payload: payload.into(),
            notes: Vec::new(),
            edits: Vec::new(),
            needs_in_view: Vec::new(),
            media: None,
        }
    }

    /// The operator stopped the turn while this call was running: the tool's own loop asked
    /// [`InvokeCtx::cancelled`] and gave up the work it had not done, so the call is answered
    /// rather than left silent (R617).
    pub fn interrupted(payload: impl Into<String>) -> Self {
        Invocation {
            outcome: ToolOutcome::Failed {
                reason: "the operator stopped this turn, so this call was interrupted".into(),
            },
            payload: payload.into(),
            notes: Vec::new(),
            edits: Vec::new(),
            needs_in_view: Vec::new(),
            media: None,
        }
    }

    pub fn with_note(mut self, note: impl Into<String>) -> Self {
        self.notes.push(note.into());
        self
    }
}

/// Bounds a tool must respect so that one call cannot occupy a session.
#[derive(Debug, Clone, Copy)]
pub struct Limits {
    /// The most filesystem entries a walk may visit.
    pub max_walk_entries: usize,
    /// The most matches a search reports before it says it stopped counting.
    pub max_matches: usize,
    /// The most bytes a single file read returns before the spill policy sees it.
    pub max_file_bytes: usize,
    /// The most lines `read` returns when the call named no `limit`; the tool's own
    /// note hands back the offset that continues it. A whole file in one call would
    /// occupy the session.
    pub max_read_lines: usize,
    /// The most bytes of numbered text `read` returns in one call, whatever the line
    /// count: the line cap cannot bound a file of six enormous lines, so the byte
    /// budget is the guarantee and the line cap is the default shape.
    pub max_read_bytes: usize,
    /// The most characters of one line `read` will show before it clips the
    /// rest. A clipped line is named in the notes, because a model that cannot
    /// see a boundary will assume there is none.
    pub max_read_line_chars: usize,
    /// The most bytes of a PDF `read` hands over as a DOCUMENT. Above it the same bytes are
    /// extracted to text instead, so the cap bounds the prompt rather than refusing the read: a
    /// base64 document is 4/3 of its file in every request that carries it.
    pub max_document_bytes: u64,
    /// The wall clock one call may spend before it stops and says so (R194). Enforced by the tools
    /// that walk and read in loops, through [`InvokeCtx::out_of_time`]: the bound travels as a fact
    /// rather than as a thread to kill, because a call borrows the session's own sink and backend.
    /// `bash` keeps its own deadlines, and a tool that waits on a person or a job is bounded by
    /// what it waits on.
    pub call_timeout: std::time::Duration,
}

impl Default for Limits {
    fn default() -> Self {
        Limits {
            max_walk_entries: 20_000,
            max_matches: 200,
            max_file_bytes: 4 * 1024 * 1024,
            max_read_lines: 200,
            max_read_bytes: 32 * 1024,
            max_read_line_chars: 2000,
            max_document_bytes: 20 * 1024 * 1024,
            call_timeout: std::time::Duration::from_secs(180),
        }
    }
}

/// Is the operator waiting to say something? A closure rather than a flag because
/// the answer is the hub's and it changes while a call runs; `crates/tools` must not
/// know what a hub is, so the daemon supplies the question already answered.
pub type OperatorWaiting = std::sync::Arc<dyn Fn() -> bool + Send + Sync>;

/// Is this job's completion already on its way to the model? The daemon watches every
/// background job and submits its settlement as a turn of its own, so a `job_wait` on
/// one must not block. The id is a parameter because the promise is per job.
pub type CompletionDelivered = std::sync::Arc<dyn Fn(&str) -> bool + Send + Sync>;

/// Why a call says it wants a result the moment it exists. A completion nothing waits on
/// is held and handed over in one batch at the next break, so a model working on X is not
/// pulled off it by the end of Y.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WantedNow {
    /// The call is waiting on it: a `job_wait` or `task_result` on a handle the daemon is
    /// already delivering, or a foreground command moved to the background while its call
    /// was blocked on it. The wait returns at once, and this keeps that promise.
    Awaited,
    /// The work was started with `wake: "now"`.
    WakeNow,
    /// The model said it does not need waking for it, so a caller's `wait` does not hold
    /// on it. The result is delivered by the plan's own rules as before; what this says is
    /// that the session will not act on its account, as with a server left running.
    WakeLater,
}

impl WantedNow {
    /// The word the delivery record and the notices use.
    pub fn word(self) -> &'static str {
        match self {
            WantedNow::Awaited => "awaited",
            WantedNow::WakeNow => "wake_now",
            WantedNow::WakeLater => "wake_later",
        }
    }
}

/// Tell the daemon a result is wanted the moment it exists, see [`WantedNow`]. Same
/// shape as [`CompletionDelivered`]: the daemon owns the state, so `crates/tools` hands
/// over the fact and never learns what a watcher is.
pub type CompletionWanted = std::sync::Arc<dyn Fn(&str, WantedNow) + Send + Sync>;

/// Tell the daemon the model has READ a handle's output through `job_output`. An ended job's
/// output is its ending, so the daemon records that delivery: a restart does not list the job as
/// one whose result never reached the model (mac1 #4480). Same shape as [`CompletionWanted`]: the
/// daemon owns the store, and `crates/tools` never learns what a delivery is.
pub type CompletionRead = std::sync::Arc<dyn Fn(&str) + Send + Sync>;

/// What this session's RECORD says became of a handle its process table no longer holds - the
/// state word a job row carries (`exited 0`, `lost at restart`), or `None` when the store has no
/// row for it either. The one question a `job_wait` on a job a restart cut off can still be
/// answered from: without it the call reads `no job called j…` and leaves a model retrying a
/// handle its own record explains. Same shape as [`CompletionDelivered`], for the same reason -
/// the store is the daemon's, and a tool is handed the answer rather than the store.
pub type JobFates = std::sync::Arc<dyn Fn(&str) -> Option<String> + Send + Sync>;

/// What the daemon is told about the operator's own run, while it runs. The `!` line is
/// the one run whose stdin the daemon holds, so it is the one run a person can answer:
/// the tool reports and the daemon decides. No secret travels here, and none may.
pub enum OperatorRun<'a> {
    /// This run can be answered: it has a stdin, a pipe this daemon holds, and this is the
    /// handle to it.
    Answerable {
        /// The job's handle, as `job_list` spells it.
        job: &'a str,
        /// The command as the operator typed it, verbatim.
        command: &'a str,
        /// The way in, cloned out of the job: the answer arrives on a thread that does not
        /// hold the job and must not have to find it.
        stdin: crate::exec::Stdin,
    },
    /// This run is waiting for an answer, by [`crate::exec::ask`]'s reading of the process
    /// and not of its words.
    Waiting {
        /// The job's handle.
        job: &'a str,
        /// The last thing the program said, for the card to show. `None` when it has said
        /// nothing, which is a real case: a `read` that asks nothing is still waiting.
        /// Nothing anywhere decides anything by this string.
        question: Option<&'a str>,
    },
    /// This daemon cannot tell whether the run is waiting, because at least one of its
    /// processes could not be looked at, as with `! sudo`: no card may be raised on that,
    /// and `quiet` rides along so the sentence can say which of the two facts it is.
    Unreadable {
        /// The job's handle.
        job: &'a str,
        /// Whether the run had been quiet for a beat when this was reported. The report is
        /// made either way; this only says which sentence is true.
        quiet: bool,
    },
    /// The run is over. Whatever card was up for it comes down.
    Ended {
        /// The job's handle.
        job: &'a str,
    },
}

/// See [`OperatorRun`]. `None` in a runtime with no daemon behind it, where an operator
/// run behaves as it does with nobody watching.
pub type OperatorRuns = std::sync::Arc<dyn Fn(OperatorRun<'_>) + Send + Sync>;

/// The whole job surface, seated with `bash` on every role that holds one (R513): read the job,
/// wait for it, extend its deadline, resume it after a freeze, stop it, list it, watch it. Every
/// sentence in this tree that names a job verb - `bash`'s own description, the `STILL_RUNNING`
/// body, the dead-soon warning (`job_extend`), the disk floor's row (`job_resume`), the estate
/// notice (`job_list`, `job_kill`), the gate's own-job-poll refusal - is then true wherever a seat
/// could have started the job it is about.
///
/// A seat refused a shell keeps these: they read and shape output, and a seat with no `--bash`
/// may still be shown a job (its own from an earlier open, a child's) - `crates/harnessd/tests/
/// wired.rs` holds that they belong on a no-shell runner, and [`Seat`] is what a sentence asks.
pub const BESIDE_BASH: [&str; 7] = [
    "job_list",
    "job_output",
    "job_wait",
    "job_kill",
    "job_extend",
    "job_resume",
    "monitor",
];

/// Which of the tools a message might name this seat actually holds. Every sentence a result says
/// about a job is composed from it, because advice a seat cannot take is not advice: mac1 #4520
/// measured a coder child reading "`job_output` reads what it has written" with no `job_output` in
/// its tool list at all, and a model that then goes looking for a pid instead.
///
/// The default is every verb, and it is the caller that knows a narrower seat says so: the runtime
/// answers from its registry on every call, the gate from the schemas seated at open, and a
/// test-built gate keeps the words it always had.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Seat {
    pub job_list: bool,
    pub job_output: bool,
    pub job_wait: bool,
    pub job_kill: bool,
    pub monitor: bool,
    pub pkill: bool,
    pub ps: bool,
    pub read: bool,
}

impl Default for Seat {
    fn default() -> Self {
        Seat {
            job_list: true,
            job_output: true,
            job_wait: true,
            job_kill: true,
            monitor: true,
            pkill: true,
            ps: true,
            read: true,
        }
    }
}

impl Seat {
    /// The seat as its registry holds it, read at the one door that has the tools.
    pub fn of_registry(registry: &Registry) -> Seat {
        Seat {
            job_list: registry.has("job_list"),
            job_output: registry.has("job_output"),
            job_wait: registry.has("job_wait"),
            job_kill: registry.has("job_kill"),
            monitor: registry.has("monitor"),
            pkill: registry.has("pkill"),
            ps: registry.has("ps"),
            read: registry.has("read"),
        }
    }

    pub fn of_names<'a>(names: impl IntoIterator<Item = &'a str>) -> Seat {
        let mut seat = Seat {
            job_list: false,
            job_output: false,
            job_wait: false,
            job_kill: false,
            monitor: false,
            pkill: false,
            ps: false,
            read: false,
        };
        for name in names {
            match name {
                "job_list" => seat.job_list = true,
                "job_output" => seat.job_output = true,
                "job_wait" => seat.job_wait = true,
                "job_kill" => seat.job_kill = true,
                "monitor" => seat.monitor = true,
                "pkill" => seat.pkill = true,
                "ps" => seat.ps = true,
                "read" => seat.read = true,
                _ => {}
            }
        }
        seat
    }

    /// How this seat looks at a running job now, in the verbs it has.
    pub fn look(&self, job: &str) -> String {
        match (self.job_output, self.job_list) {
            (true, _) => {
                format!("`job_output` with job=\"{job}\" reads what it has written so far.")
            }
            (false, true) => format!(
                "`job_list` shows `{job}` and how much it has written so far, without blocking."
            ),
            (false, false) => format!(
                "nothing this session holds can read `{job}` while it runs: its ending is \
                 delivered to you, with its output."
            ),
        }
    }

    /// How this seat stops a job it started, in the verbs it has. Names the handle, for a sentence
    /// that is the only one about this job.
    pub fn stop(&self, job: &str) -> String {
        match self.job_kill {
            true => format!("`job_kill` with job=\"{job}\" stops it."),
            false => "nothing this session holds can stop it: it ends when its own scope does."
                .to_string(),
        }
    }

    /// The same, for a sentence whose handle [`Seat::look`] has just given: the verb without the id.
    /// A result that spells one fact twice reads as two facts - `background.rs` pins the
    /// `STILL_RUNNING` body to one `job=` for exactly that reason - and the handle is in the
    /// sentence before it, which is the one the reader acts on.
    pub fn stop_here(&self) -> String {
        match self.job_kill {
            true => "`job_kill` stops it.".to_string(),
            false => "nothing this session holds can stop it: it ends when its own scope does."
                .to_string(),
        }
    }

    /// How this seat blocks on a job, when it has a verb that does.
    pub fn wait(&self, job: &str) -> String {
        match self.job_wait {
            true => format!("`job_wait` with job=\"{job}\" blocks until it ends."),
            false => format!(
                "there is no verb here that blocks on a job: end the turn and `{job}`'s ending \
                 reaches you."
            ),
        }
    }
}

#[cfg(test)]
mod seat_tests {
    use super::Seat;

    /// Every sentence the seat composes names a tool it holds, and a seat that holds none names
    /// none: the fallback is the whole point of the struct (R513).
    #[test]
    fn a_seat_names_only_the_verbs_it_holds() {
        let all = Seat::default();
        assert!(all.look("j1").contains("`job_output`"));
        assert!(all.stop("j1").contains("`job_kill`"));
        assert!(all.wait("j1").contains("`job_wait`"));

        let list_only = Seat::of_names(["job_list"]);
        assert!(list_only.look("j1").contains("`job_list`"));
        assert!(!list_only.look("j1").contains("`job_output`"));
        assert_eq!(
            list_only.stop("j1"),
            "nothing this session holds can stop it: it ends when its own scope does."
        );

        let none = Seat::of_names(std::iter::empty());
        for said in [none.look("j1"), none.stop("j1"), none.wait("j1")] {
            assert!(!said.contains("job_"), "{said}");
        }
    }
}

/// The file-writing tools a seat was given. A `bash` call that changed a file says which of them
/// would have adjudicated and recorded the change, and names only the ones this seat has: advice
/// a seat cannot take is not advice.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct WritesWith {
    pub edit: bool,
    pub write: bool,
}

impl WritesWith {
    pub fn of(registry: &Registry) -> Self {
        WritesWith {
            edit: registry.get("edit").is_some(),
            write: registry.get("write").is_some(),
        }
    }

    /// The tools that make a change adjudicated, recorded and drawn, named in the ones this seat
    /// holds. `None` for a seat with no writing tool at all.
    pub fn advice(&self) -> Option<&'static str> {
        match (self.edit, self.write) {
            (true, true) => Some(
                "call `write` with the contents (or `edit` for part of a file) so the change is \
                 adjudicated, recorded and drawn.",
            ),
            (false, true) => Some(
                "call `write` with the contents so the change is adjudicated, recorded and drawn.",
            ),
            (true, false) => Some("call `edit` so the change is adjudicated, recorded and drawn."),
            (false, false) => None,
        }
    }

    /// The same advice as a clause for the command's change note: the row shows the change, but
    /// nothing judged it before it landed.
    pub fn after_a_command(&self) -> Option<&'static str> {
        match (self.edit, self.write) {
            (true, true) => Some("`edit`/`write` judge a change first"),
            (false, true) => Some("`write` judges a change first"),
            (true, false) => Some("`edit` judges a change first"),
            (false, false) => None,
        }
    }
}

/// WHO the door that started this call knows acted, carried by that door. `tty` says what console
/// the command meets, not whose hand typed it, and the daemon runs its own work ungated too. A door
/// that cannot say who acted says [`Actor::Unsaid`], and a tool refuses rather than guessing one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Actor {
    /// A person at their own console, through one of the operator's doors.
    Person,
    /// This session's own turn: the model's call. A tool that needs more than that asks the
    /// runner, which owns the fact - a child of this session is a parent's stop.
    Session,
    /// The door did not say. An ungated call the daemon made for itself.
    Unsaid,
}

pub struct InvokeCtx<'a> {
    pub backend: &'a dyn ExecBackend,
    pub spiller: &'a Spiller,
    /// What this session has shown the model, and therefore what it may change. On the
    /// context rather than on each tool so that two tools cannot end up with two ledgers.
    pub files: &'a crate::files::FileLedger,
    pub limits: Limits,
    turn_id: &'a str,
    call_id: &'a str,
    sink: &'a mut dyn ToolEventSink,
    operator_waiting: Option<&'a OperatorWaiting>,
    completion_delivered: Option<&'a CompletionDelivered>,
    /// See [`CompletionWanted`]. `None` in a runtime with no daemon behind it.
    completion_wanted: Option<&'a CompletionWanted>,
    /// See [`CompletionRead`]. `None` in a runtime with no daemon behind it.
    completion_read: Option<&'a CompletionRead>,
    /// See [`JobFates`]. `None` in a runtime with no daemon behind it, and then a handle the
    /// process table does not hold is a stranger, as it always was.
    job_fates: Option<&'a JobFates>,
    /// See [`OperatorRun`]. `None` in a runtime with no daemon behind it.
    operator_runs: Option<&'a OperatorRuns>,
    /// Where a spawned job's change snapshot waits for its settlement: the daemon's watcher sees both
    /// ends of a background job, so the tool hands it over here. `None` in a runtime with no daemon.
    job_sweeps: Option<&'a dyn crate::detect::JobSweeps>,
    /// Whether this call is the operator's own, which is what decides whether the command
    /// meets the world their console gives it. Derived from `!gated` rather than passed in,
    /// so a caller cannot disagree: a pty, their shell's rc and no paging follow from it.
    pub tty: bool,
    /// Who this call's door knows acted. See [`Actor`]: the person's doors carry `Person`, a turn
    /// carries `Session`, and the daemon's own ungated doors carry `Unsaid`.
    pub actor: Actor,
    /// The gate, for a question the tool must put before it starts, today only
    /// [`InvokeCtx::grant_memory`]. `None` on the operator's own run, which has nobody left
    /// to ask, and in a runtime with no gate.
    gate: Option<&'a std::sync::Mutex<Box<dyn Gate>>>,
    /// Whether a plan row could wait on what this call starts: `todo_write` is seated in
    /// this runtime and its board has an open row ([`Tool::open_plan`]). The `wait_on` offer
    /// a background start carries is said only then.
    pub plan_open: bool,
    /// Which of the file-writing tools this seat was given, so a `bash` call that wrote a file can
    /// name the one that would have recorded it. See [`WritesWith`].
    pub writes_with: WritesWith,
    /// Which of the tools a message might name this seat holds. Every sentence about a job is
    /// composed from it, so a seat is never told to call a tool it does not have (R513).
    pub seat: Seat,
    /// Whether this session is a subagent: its ending is its parent's answer, so the sentence a
    /// child is given about a running job is not the one a root session is given.
    pub child: bool,
    /// Whether the session this call belongs to ends when this run ends, as a one-shot
    /// does. It is a fact about the run, carried here because the tool must act on it: a
    /// command left in the background would outlive the only thing that could read it.
    pub one_shot: bool,
    /// Where a write's provenance goes. `None` in a runtime with no daemon behind it, and
    /// then nothing is recorded.
    provenance: Option<&'a dyn crate::provenance::Sink>,
    /// The map a compaction left, when this session has compacted anything: `recall` reads the
    /// bodies it names out of the spill store, and its bound is this session's window.
    pub recall: Option<&'a crate::recall::Recall>,
    /// What this session's own commands may see, so a spawn starts from it and the operator can be
    /// asked for anything beyond. `None` in a runtime with no daemon behind it.
    pub perimeter: Option<&'a crate::exec::perimeter::Perimeter>,
    /// The `ssh` calls this session has already made, named by their transcript rows: a live
    /// client one of them left behind carries that operand in its argv, so a `pgrep -f` matches
    /// the client, and the notice can say which call (R458, mac1 #4227).
    ssh_calls: &'a std::sync::Mutex<Vec<crate::exec::predicate::SshCall>>,
    /// This machine's own backend, when the session's commands run elsewhere: the `host` tool's
    /// door. `None` on a host seat - there the shell already runs here.
    pub host_seat: Option<&'a dyn crate::backend::ExecBackend>,
    /// When this call started, so [`InvokeCtx::out_of_time`] can answer. Set by the runtime and
    /// never by a tool: a tool that could move its own start would have no bound at all.
    started: std::time::Instant,
    /// How long the round held this call after the model proposed it, before the runtime began
    /// it: zero unless a barrier or the pool's width made it wait (R617). A tool whose budget
    /// counts from the proposal - `bash`'s foreground threshold - reads it here.
    queued: std::time::Duration,
}

impl InvokeCtx<'_> {
    /// The `ssh` calls this session has already made (R458, mac1 #4227). Empty in a runtime
    /// nobody told, and then an `ssh` client is still flagged as an artifact, unnamed.
    pub fn ssh_calls(&self) -> Vec<crate::exec::predicate::SshCall> {
        self.ssh_calls
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// How long this call has been running: what a long tool reports when it gives up, so the
    /// answer names the time it spent rather than leaving the model to guess.
    pub fn elapsed(&self) -> std::time::Duration {
        self.started.elapsed()
    }

    /// How long the call was held after the model proposed it, before it began: the clock of a
    /// budget that starts at the proposal rather than at the spawn (R617).
    pub fn queued(&self) -> std::time::Duration {
        self.queued
    }

    /// Has this call spent the wall clock one call may spend ([`Limits::call_timeout`])? The
    /// question a tool that walks or reads in a loop asks between iterations: past it the call
    /// stops and says what it got through, instead of holding the turn for hours (R194).
    pub fn out_of_time(&self) -> bool {
        self.elapsed() >= self.limits.call_timeout
    }

    /// Has the operator stopped this turn? The question every loop asks between iterations, so
    /// the stop reaches a running built-in tool rather than waiting for it to finish on a turn
    /// nobody is waiting on any more (R617). Answer [`Invocation::interrupted`] when it is true.
    pub fn cancelled(&self) -> bool {
        self.backend.interrupt_requested()
    }

    /// The bound this call is held to, for the sentence a timed-out result says.
    pub fn call_bound(&self) -> std::time::Duration {
        self.limits.call_timeout
    }

    /// Say that this call wrote these bytes here, recorded at the write. Called after the
    /// backend accepted it, so a refused write records nothing. A remote placement records
    /// nothing: the bytes landed on another machine, and its daemon reads that layer.
    pub fn wrote(&self, path: &str, bytes: &[u8]) {
        let Some(sink) = self.provenance else {
            return;
        };
        if self.backend.host_label().is_some() {
            return;
        }
        let workspace = self.backend.workspace_path().map(std::path::PathBuf::from);
        let absolute =
            crate::provenance::absolute(std::path::Path::new(path), workspace.as_deref());
        sink.wrote(&absolute, bytes);
    }

    /// Put a call to the gate without a card: the door an unpinned plugin layer's tool goes
    /// through. `None` means this runtime has no gate, which the caller reads as nothing
    /// could judge it. No adjudicator, no guard model and no breaker is consulted.
    pub fn admit_unasked(
        &self,
        name: &str,
        access: crate::schema::Access,
        args: &serde_json::Value,
    ) -> Option<GateDecision> {
        let gate = self.gate?;
        let scripts: [crate::runtime::ScriptSource; 0] = [];
        // The same workspace a call of the model's own reports, so a `permission` rule written for
        // one covers the other: `workspace_path()` is the directory the session works in, and
        // `root_path()` the fallback for a substrate that only knows its root.
        let workspace = self
            .backend
            .workspace_path()
            .or_else(|| self.backend.root_path())
            .unwrap_or_else(|| self.backend.describe());
        let call = GateCall {
            name,
            access,
            args,
            turn_id: self.turn_id,
            call_id: self.call_id,
            workspace: &workspace,
            target_exists: None,
            scripts: &scripts,
            preview: &[],
        };
        Some(
            gate.lock()
                .unwrap_or_else(|e| e.into_inner())
                .admit_unasked(&call),
        )
    }

    /// Whether this session's shell environment is observed, so a `bash` call arms the
    /// one-shot trailer. No gate is `false`: a report nobody observes is machinery for
    /// nothing.
    pub fn observes_shell_env(&self) -> bool {
        let Some(gate) = self.gate else {
            return false;
        };
        gate.lock()
            .unwrap_or_else(|e| e.into_inner())
            .observes_shell_env()
    }

    /// The pairs a shell reported, for this call's spawn to carry on top of the pairs the
    /// harness always gives. Read at the spawn, so the environment the resolver read when it
    /// adjudicated the command and the environment the command really gets are one list.
    pub fn shell_env_pairs(&self) -> Vec<(String, String)> {
        let Some(gate) = self.gate else {
            return Vec::new();
        };
        gate.lock()
            .unwrap_or_else(|e| e.into_inner())
            .shell_env_pairs()
    }

    /// One report from this session's shell, taken after a call settled: the next call's
    /// adjudication and spawn both read what this wrote.
    pub fn observe_shell_env(&self, report: &Result<String, String>) {
        let Some(gate) = self.gate else {
            return;
        };
        gate.lock()
            .unwrap_or_else(|e| e.into_inner())
            .observe_shell_env(report);
    }

    /// Put a memory ask above the ceiling to the operator, see [`Gate::grant_memory`].
    /// The gate's lock is taken for the question, as `admit` takes it: a card may wait
    /// minutes for a person, and a `/mode` typed meanwhile must not move the gate.
    pub fn grant_memory(
        &self,
        ask: &crate::exec::memory::MemoryAsk,
    ) -> crate::exec::memory::MemoryGrant {
        match self.gate {
            Some(g) => g
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .grant_memory(ask),
            None => crate::exec::memory::MemoryGrant::NotAsked,
        }
    }

    /// Put a spawn's widening to the operator, see [`Gate::grant_perimeter`]. The lock is taken for
    /// the question, as `admit` takes it: a card may wait minutes, and a `/mode` typed meanwhile
    /// must not move the gate.
    pub fn grant_perimeter(
        &self,
        ask: &crate::exec::perimeter::PerimeterAsk,
    ) -> crate::exec::perimeter::PerimeterGrant {
        match self.gate {
            Some(g) => g
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .grant_perimeter(ask),
            None => crate::exec::perimeter::PerimeterGrant::NotAsked,
        }
    }

    /// Put a config read or a proposed change to the operator, see [`Gate::ask_config`]. The lock
    /// is taken for the question, as `admit` takes it: a card may wait minutes for a person.
    pub fn ask_config(
        &self,
        ask: &crate::builtins::config::ConfigAsk,
    ) -> crate::builtins::config::ConfigAnswer {
        match self.gate {
            Some(g) => g.lock().unwrap_or_else(|e| e.into_inner()).ask_config(ask),
            None => crate::builtins::config::ConfigAnswer::NotAsked(
                "this runtime has no gate, so nobody can be asked".into(),
            ),
        }
    }

    /// The perimeter this session's own commands run in: what a child starts from, and what a spawn
    /// may only narrow. `None` in a runtime with no daemon behind it.
    pub fn perimeter(&self) -> Option<&crate::exec::perimeter::Perimeter> {
        self.perimeter
    }

    /// Say that the call is still working. This counts as liveness, and a tool that walks a
    /// large tree must produce it.
    pub fn progress(&mut self, note: impl Into<String>) {
        self.sink.emit(ToolEvent::Progress {
            turn_id: self.turn_id.to_string(),
            call_id: self.call_id.to_string(),
            note: note.into(),
        });
    }

    /// The operator has typed something and is waiting for this call to end. A tool that runs
    /// for minutes should ask and stop when the answer is yes: what has been read is reported,
    /// and their sentence often makes the rest of the work pointless.
    pub fn operator_waiting(&self) -> bool {
        self.operator_waiting.map(|f| f()).unwrap_or(false)
    }

    /// This job's completion is already being delivered to you, see
    /// [`CompletionDelivered`]. `false` when nobody wired the question, so a runtime with
    /// no watcher blocks as it always did: a wait is never wrong, only slow.
    pub fn completion_delivered(&self, job: &str) -> bool {
        self.completion_delivered.map(|f| f(job)).unwrap_or(false)
    }

    /// What this session's record says became of a handle its process table does not hold, see
    /// [`JobFates`]. `None` when nobody wired the question, or when the store has no row either -
    /// and then the handle is a stranger, which is the refusal the tool already gives.
    pub fn job_fate(&self, job: &str) -> Option<String> {
        self.job_fates.and_then(|f| f(job))
    }

    /// Say that this handle's result is wanted the moment it exists, see [`WantedNow`]. A no-op
    /// when nobody wired it: a runtime with no daemon has no batch to hold anything in.
    pub fn want_completion(&self, handle: &str, why: WantedNow) {
        if let Some(f) = self.completion_wanted {
            f(handle, why);
        }
    }

    /// Say that the model has READ this handle's output through `job_output`, see
    /// [`CompletionRead`]. A no-op when nobody wired it.
    pub fn read_a_completion(&self, handle: &str) {
        if let Some(f) = self.completion_read {
            f(handle);
        }
    }

    /// Hand a background job's change snapshot to whoever settles it. A no-op when nobody wired it,
    /// or when there is no snapshot: a job outside a git tree has nothing this can prove.
    pub fn watch_changes(&self, handle: &str, sweep: Option<crate::detect::Sweep>) {
        if let (Some(keep), Some(sweep)) = (self.job_sweeps, sweep) {
            keep.keep(handle, sweep);
        }
    }

    /// Tell the daemon something about the operator's own run, see [`OperatorRun`]. A no-op
    /// when nobody wired it, which is the conservative direction every seam here takes: an
    /// unwired run is a run with no card, answered by hand.
    pub fn operator_run(&mut self, what: OperatorRun<'_>) {
        if let Some(f) = self.operator_runs {
            f(what);
        }
    }

    /// Whether anybody is listening: the one thing a tool may branch on, because work done
    /// to report something nobody wired would pay for a card it cannot raise.
    pub fn operator_runs_wired(&self) -> bool {
        self.operator_runs.is_some()
    }

    pub fn call_id(&self) -> &str {
        self.call_id
    }

    /// The turn this call belongs to. Needed by any tool whose result is a fact about the
    /// turn rather than about the tree: "declared this turn and nothing ran this turn" is
    /// read off it.
    pub fn turn_id(&self) -> &str {
        self.turn_id
    }
}

/// One tool.
/// What a foreground call does if it runs long: a head counts down to it, because until then the
/// turn waits on the call and nothing else says so.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Holds {
    /// Moved to the background at this mark, and the turn goes on.
    Background(std::time::Duration),
    /// Killed at this deadline.
    Stops(std::time::Duration),
}

pub trait Tool: Send + Sync {
    fn schema(&self) -> ToolSchema;

    /// The schema the prompt HEAD carries for this tool: one fixed text per build, the same in
    /// every session on every box (R602). Most tools have no box-dependent prose, so the default
    /// is [`Tool::schema`]; a tool whose description embeds a session's policy, seats or box
    /// returns the invariant text here and the facts ride in the late tier.
    fn head_schema(&self) -> ToolSchema {
        self.schema()
    }

    /// The description text the clause-6 lint judges. The default is the whole description; a
    /// tool whose description interpolates operator config returns its prose without it, so a
    /// configured model name can never stop a daemon from starting.
    fn description_to_lint(&self, schema: &ToolSchema) -> String {
        schema.description.clone()
    }

    /// `args` has already been salvaged against the schema, so a tool sees an object with
    /// the right key names and value types or nothing at all. It must still handle a missing
    /// argument, because supplying one would be inventing meaning.
    fn invoke(&self, ctx: &mut InvokeCtx<'_>, args: &Value) -> Invocation;

    /// What this call does, when a tool's verbs differ in kind. The schema's class is one
    /// value for the whole tool, so a tool that dispatches on an argument would get its most
    /// consequential verb's class for every verb. A tool may only narrow, never widen.
    /// How long this call may hold the turn, and what happens then. `None` for a tool with no
    /// such rule.
    fn holds(&self, _args: &Value) -> Option<Holds> {
        None
    }

    /// Whether this tool's calls must not overlap another call of the same round (R617). A write
    /// is one by its declared class already; a tool that shares state this round can race on says
    /// so here, and its call then waits for the batch ahead of it, named as queued.
    fn exclusive(&self) -> bool {
        false
    }

    fn access_for(&self, _args: &Value) -> Option<crate::schema::Access> {
        None
    }

    /// Whether this tool holds a plan with an open row: `Some` only from the tool that keeps
    /// the board, `None` from every other. Read once per call into [`InvokeCtx::plan_open`].
    fn open_plan(&self) -> Option<bool> {
        None
    }

    /// What this call would CHANGE, worked out before it runs so the permission card can show the
    /// diff it is asking about. Asked of the tool rather than worked out beside it, because only
    /// the tool knows where its file is: `notes` writes outside the session's tree, through a
    /// directory this crate's caller never sees. `backend` is the session's own, which is what the
    /// tool would write through. `None` for a tool that changes no file, and for a call that names
    /// none.
    fn preview(
        &self,
        _backend: &dyn ExecBackend,
        _args: &Value,
    ) -> Option<letibot_transcript::ToolEditExcerpt> {
        None
    }

    /// Whether this call acts only on a resource THIS session started - its own job, scope or
    /// subagent - so managing it raises no card: the operator's ruling of 2026-12-03, "a model is
    /// free to manage its own resources". Asked with the session's backend because only the tool
    /// can resolve a handle against what the session holds; a name that resolves to nothing, or to
    /// another session's, is `false` and the call is judged as any other.
    fn owns_target(&self, _backend: &dyn ExecBackend, _args: &Value) -> bool {
        false
    }
}

/// One gated call, as the gate sees it. The turn and the call it belongs to travel here so
/// an audit row can be correlated, as does whether the target exists so a class can say
/// whether the action is reversible. Both are fields rather than smuggled through `args`.
#[derive(Debug, Clone, Copy)]
pub struct GateCall<'a> {
    /// The tool as declared, not as the model spelled it.
    pub name: &'a str,
    pub access: Access,
    /// Already salvaged (clause 2), so the gate reads the same values the tool will.
    pub args: &'a Value,
    pub turn_id: &'a str,
    pub call_id: &'a str,
    /// What the backend calls itself. `EXPLAIN` and the adjudication brief both
    /// want the operator to see where a write would land.
    pub workspace: &'a str,
    /// Whether the `path` argument names something that exists, when there is one.
    /// `None` means the call has no path argument to stat, which is a different
    /// fact from "the path is not there".
    pub target_exists: Option<bool>,
    /// The scripts this command will run, read from disk: an interpreter is
    /// `Intent::ExecuteCode` and nothing more, so the program text is a file the classifier
    /// never opens unless it is handed to it here. Read up front, never on request.
    pub scripts: &'a [ScriptSource],
    /// The diff an `edit` or `write` would apply, worked out before it runs, so a card can show
    /// what it asks about. Empty for every other call and for one that would not resolve.
    pub preview: &'a [letibot_transcript::ToolEditExcerpt],
}

/// The command line the gate reads for an argv somebody declared: one word per element,
/// each quoted so nothing can be re-split or expanded. The gate's ladder is written over a
/// command string, so the quoting is what makes the two the same thing.
pub fn command_of_argv(argv: &[String]) -> String {
    argv.iter()
        .map(|word| crate::backend::shell_quote(word))
        .collect::<Vec<_>>()
        .join(" ")
}

/// One script an execution vehicle was handed, as the adjudicator will see it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScriptSource {
    /// The path as the command spelled it.
    pub path: String,
    /// The bytes, or why there are none. Not `Option<String>`: "this file is 400 KB", "this
    /// file is not there" and "these are the bytes" are three facts, and an adjudicator that
    /// cannot tell them apart reads a missing file as an empty one.
    pub body: ScriptBody,
    /// sha256 of the script's bytes AS READ, hex, or `None` when there were no bytes to hash - a
    /// store path, a missing file, a directory, a binary. A session grant over a script run is keyed
    /// on this rather than on the path, because the session writes through the gate too: a grant on
    /// the path alone would let it rewrite the script between the grant and the next call, and then
    /// the approval would be over code nobody saw. Over the digest, the next run is the same
    /// program or it is not covered. `body` cannot serve - it is capped, so a script past the cap
    /// has only a head, and a pin on a head is not a pin.
    pub digest: Option<String>,
}

/// The scripts a shell command will run, read through `read`: one implementation with three
/// callers, so the session's gate, the classifier's example and a corpus sweep cannot drift.
/// A path in the secret store is not opened at all, and the bytes are re-read before exec.
pub fn scripts_for(
    command: &str,
    home: Option<&str>,
    read: impl Fn(&str) -> Result<Vec<u8>, String>,
) -> Vec<ScriptSource> {
    let n = letibot_code::shell::normalise(command);
    let mut out: Vec<ScriptSource> = Vec::new();
    for stage in &n.stages {
        let letibot_code::shell::Word::Literal(program) = &stage.program else {
            continue;
        };
        // The same unwrapping the classifier does, so `sudo python3 foo.py` has its file
        // read here and scanned by layer A rather than read by neither.
        let (program, skip) = match crate::intent::unwrap_wrapper(program, &stage.argv) {
            Some((inner, at)) => (inner, at + 1),
            None => (program.clone(), 0),
        };
        let argv = literal_argv(&stage.argv[skip.min(stage.argv.len())..]);
        let Some(path) = crate::intent::script_argument(&program, &argv) else {
            continue;
        };
        if out.iter().any(|s| s.path == path) {
            continue;
        }
        // Before the open, not after: a store path is named and not read, and the sentence
        // says which store so a reader of the brief knows what is there and why not shown.
        let (body, digest) = match crate::intent::Surroundings::secret_store_of(&path, home) {
            Some(store) => (
                ScriptBody::Unreadable(format!(
                    "it is in the {store} store, and this is not opened to find out what it \
                     contains. The command still runs an interpreter on that path"
                )),
                None,
            ),
            None => match read(&path) {
                Err(why) => (ScriptBody::Unreadable(why), None),
                // The digest is over the FULL bytes, taken before `bounded` caps what the brief
                // carries: the two must not disagree about what was read.
                Ok(bytes) => (bounded(&bytes), Some(digest_of(&bytes))),
            },
        };
        out.push(ScriptSource { path, body, digest });
    }
    out
}

/// A script body as the brief can carry it: UTF-8, capped, and honest about both. The cap is
/// larger than an argument's, because here the file body is the thing being judged. Past it
/// the head is kept and the omission is stated, so nobody reads part of a program as all.
fn bounded(bytes: &[u8]) -> ScriptBody {
    const MAX: usize = 16_384;
    match std::str::from_utf8(bytes) {
        Err(_) => ScriptBody::Unreadable(
            "not UTF-8 — a binary, or text in an encoding this cannot show".into(),
        ),
        Ok(text) if text.len() <= MAX => ScriptBody::Read(text.to_string()),
        Ok(text) => {
            let mut head = MAX;
            while head > 0 && !text.is_char_boundary(head) {
                head -= 1;
            }
            ScriptBody::Truncated {
                omitted: text.len() - head,
                head: text[..head].to_string(),
            }
        }
    }
}

/// What a script grant is pinned to: sha256 of the script's bytes, hex. Fixed-width and stable, so
/// a grant taken before a restart still matches the file it was taken over - unlike a mtime, which
/// a `touch` moves and a checkout rewrites without changing a byte.
pub(crate) fn digest_of(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    let mut h = Sha256::new();
    h.update(bytes);
    h.finalize().iter().map(|b| format!("{b:02x}")).collect()
}

fn literal_argv(words: &[letibot_code::shell::Word]) -> Vec<String> {
    words
        .iter()
        .filter_map(|w| w.literal())
        .map(str::to_string)
        .collect()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ScriptBody {
    Read(String),
    /// Read, but longer than the brief carries: the head, and how much went.
    Truncated {
        head: String,
        omitted: usize,
    },
    /// Named but not readable, and why: missing, a directory, not UTF-8.
    Unreadable(String),
}

impl GateCall<'_> {
    /// Whether the `path` argument stays inside the workspace, decided lexically and before
    /// the tool runs: that is a property of the argument, not of what the filesystem holds.
    /// The stricter canonicalising check is [`crate::backend::HostBackend::resolve`]'s.
    pub fn path_is_inside(&self) -> bool {
        let Some(path) = self.args.get("path").and_then(|v| v.as_str()) else {
            return true;
        };
        if path.starts_with('/') {
            return path.starts_with(self.workspace);
        }
        let mut depth: i32 = 0;
        for seg in path.split('/') {
            match seg {
                "" | "." => {}
                ".." => {
                    depth -= 1;
                    if depth < 0 {
                        return false;
                    }
                }
                _ => depth += 1,
            }
        }
        true
    }
}

/// The gate's seam, from the tool side. Consulted only for a call whose declared access is
/// not [`Access::Read`], which is a control-flow fact: there is no path from a read-only
/// tool to a question. `Send + Sync` is written down here because a worker needs it.
pub trait Gate: Send + Sync {
    fn admit(&mut self, call: &GateCall<'_>) -> GateDecision;

    /// The same decision, for a call nobody may be asked about: a plugin's look runs on the
    /// monitor thread, where a card would park the watch, so the ladder that settles a call
    /// without a person runs and the ask does not. `NotRun` and `Denied` stay distinct.
    fn admit_unasked(&mut self, call: &GateCall<'_>) -> GateDecision {
        self.admit(call)
    }

    /// The same decision for a call the tool has said acts on the session's OWN resource
    /// ([`Tool::owns_target`]): nobody is to be put in front of it. The default is the ordinary
    /// decision, which is what a gate that makes nothing of the fact should answer - so a gate
    /// wrapping another one keeps the fact only by forwarding this door to its inner gate.
    fn admit_own(&mut self, call: &GateCall<'_>) -> GateDecision {
        self.admit(call)
    }

    /// How this session stands, for a hook that must be told: the session's id and the mode's
    /// own word. Asked of the gate and not of a copy, because the mode is the gate's field and
    /// moves at runtime.
    fn standing(&mut self) -> Standing {
        Standing::default()
    }

    /// May this session see `path` at `access`? Asked when a call named something the boundary
    /// hid, so the operator gets the question instead of the model getting a dead end. The
    /// access is part of the question: a read-only grant answers a read and not a write. The
    /// default is `NotAsked`: not a refusal, because nobody decided, and not silence.
    fn grant_view(
        &mut self,
        _path: &std::path::Path,
        _tool: &str,
        _access: crate::view::ViewAccess,
    ) -> ViewGrant {
        ViewGrant::NotAsked
    }

    /// Who answered the last view card [`Gate::grant_view`] raised: `human:<name>`,
    /// `shadow:<judge>`. `None` when nobody is known.
    fn view_answered_by(&self) -> Option<String> {
        None
    }

    /// The folder the last answer granted, when the card offered the whole tree above the path and
    /// the operator took that rung. `None` is the ordinary answer, which granted the path itself.
    fn view_granted_root(&self) -> Option<std::path::PathBuf> {
        None
    }

    /// The directory a card just granted READ of, and the sentence saying why: the card offered
    /// `grant read of <dir>` because every construct in it only read, and the operator took it.
    /// The runtime binds it read-only into this session's view - the door `--grant-ro` takes - so
    /// the call that was admitted runs with the path already there. Taken, not read, so one answer
    /// widens one view once; the default is none, for a gate with nothing to grant.
    fn read_grant_taken(&mut self) -> Option<(std::path::PathBuf, String)> {
        None
    }

    /// A path this session's own command CREATED, and the runtime has just bound into its view.
    /// Not a decision by anybody: the record holds it so a later ask for the same path raises no
    /// card, and the ledger holds it so the session's children inherit it. The default keeps
    /// nothing, for a gate with no record.
    fn own_created(&mut self, _path: &std::path::Path) {}

    /// Paths taken back out of this session's view since the last call, to unbind before the
    /// next one runs. The default is none.
    fn view_revocations(&mut self) -> Vec<std::path::PathBuf> {
        Vec::new()
    }

    /// May this call run with more memory than the model may take on its own? Asked before the
    /// command starts, when its `memory` ask is above the ceiling or is uncapped. The default is
    /// `NotAsked`, and the call does not run on a question nobody answered.
    fn grant_memory(
        &mut self,
        _ask: &crate::exec::memory::MemoryAsk,
    ) -> crate::exec::memory::MemoryGrant {
        crate::exec::memory::MemoryGrant::NotAsked
    }

    /// May a spawn give a child a WIDER perimeter than the spawning session holds? Asked before the
    /// child exists, as an always-ask: a mode decides no part of it, and the answer is recorded on
    /// that child only. The default is `NotAsked`, and a spawn does not run on a question nobody
    /// answered.
    fn grant_perimeter(
        &mut self,
        _ask: &crate::exec::perimeter::PerimeterAsk,
    ) -> crate::exec::perimeter::PerimeterGrant {
        crate::exec::perimeter::PerimeterGrant::NotAsked
    }

    /// May this session read a config file, or write a proposed change to one? Put to the
    /// OPERATOR alone: the config directory is masked inside a session so a model cannot grant
    /// itself anything, and a card a mode, a standing grant, a bridge seat or a guard model could
    /// answer would hand that power back. The default is `NotAsked` - not a refusal, because
    /// nobody decided - and nothing is shown or written on a question nobody answered.
    fn ask_config(
        &mut self,
        _ask: &crate::builtins::config::ConfigAsk,
    ) -> crate::builtins::config::ConfigAnswer {
        crate::builtins::config::ConfigAnswer::NotAsked("this gate has no operator to ask".into())
    }

    /// Who is adjudicating, for the daemon's startup disclosure. Defaults to naming the
    /// absence, because that is the case an operator most needs to see: a gate that does not
    /// identify an adjudicator does not have one.
    fn describe(&self) -> String {
        "none (no adjudicator attached)".into()
    }

    /// Turn supervision on or off while the session is running. Supervision is a property of
    /// the gate and not of the mode, so it can move without rebuilding anything. Returns what
    /// to tell the operator and whether it took; the default refuses.
    fn set_supervision(&mut self, _on: bool) -> Result<String, String> {
        Err("this gate has no adjudicator, so there is nothing to supervise".into())
    }

    /// Whether the guard model currently gets a turn on every call.
    fn supervising(&self) -> bool {
        false
    }

    /// Move this gate to another point in mode-space, now. The gate reads its mode at decision
    /// time, so everything the session accumulated stays; the standing grants do not, because a
    /// grant answered a question asked under the old point. The default refuses.
    fn set_mode(&mut self, _mode: crate::mode::Mode) -> Result<usize, String> {
        Err("this gate has no mode to move".into())
    }

    /// Reopen the consecutive-refusal circuit breaker for every direction at once, and answer
    /// with the keys that were open. A gate that keeps no breaker answers `None` - which is not
    /// "nothing was open", because the difference decides whether the caller's sentence may say
    /// the session can ask again.
    fn reopen_breaker(&mut self) -> Option<Vec<String>> {
        None
    }

    /// Attach a guard model to a session that opened without one, so turning supervision on
    /// never means restarting anything. Replaces whatever was there; the default refuses.
    fn attach_advisor(
        &mut self,
        _advisor: std::sync::Arc<dyn crate::adjudicate::Adjudicator>,
    ) -> Result<(), String> {
        Err("this gate has no adjudicator, so an advisor would have nothing to advise".into())
    }

    /// Whether this session's shell environment is observed. A caller arms the one-shot
    /// trailer only where this is true, because a report nobody observes is machinery for
    /// nothing; the default is `false`, the fail-closed direction.
    fn observes_shell_env(&self) -> bool {
        false
    }

    /// The pairs a shell reported, for the next call's spawn to carry. The default is empty,
    /// which leaves a caller nothing to merge - the same answer as a session with no shell.
    fn shell_env_pairs(&self) -> Vec<(String, String)> {
        Vec::new()
    }

    /// One report from this session's shell after a call: the `Ok` pairs the trailer carried,
    /// an `Ok` empty dump that had nothing to say, or an `Err` report this build refuses to
    /// believe. The default ignores it: a gate that does not observe observes nothing.
    fn observe_shell_env(&mut self, _report: &Result<String, String>) {}
}

#[derive(Debug, Clone, PartialEq)]
pub enum GateDecision {
    Admit,
    /// The call does not happen, and this is the outcome it carries: `Denied` when somebody
    /// decided, `NotRun` when there was nobody to ask. `tell` is what the model is told, which
    /// is not what the audit records; the deliberation never enters the transcript.
    Refuse {
        outcome: ToolOutcome,
        tell: String,
    },
}

impl GateDecision {
    pub fn refuse(outcome: ToolOutcome) -> Self {
        GateDecision::Refuse {
            outcome,
            tell: String::new(),
        }
    }

    pub fn refuse_and_tell(outcome: ToolOutcome, tell: impl Into<String>) -> Self {
        GateDecision::Refuse {
            outcome,
            tell: tell.into(),
        }
    }
}

/// The gate for a session with nothing attached, and it refuses. Deliberately not a `DenyAll`
/// that says "denied": `Denied` means a decision was made, and none was made here.
/// `AdjudicatedGate::closed` is the same fail-closed behaviour, with an audit row.
#[derive(Debug, Default, Clone, Copy)]
pub struct NoBoundary;

impl Gate for NoBoundary {
    fn admit(&mut self, call: &GateCall<'_>) -> GateDecision {
        GateDecision::refuse(ToolOutcome::NotRun {
            why: format!(
                "`{}` declares {} access and no adjudicator is attached to this session, \
                 so there is nobody to decide whether it may run. The gate fails closed: \
                 nothing was executed and nothing on disk changed. This is not a denial — \
                 nobody decided. Attach an adjudicator to this session to make this callable.",
                call.name,
                call.access.as_str()
            ),
        })
    }
}

/// How a session stands, as a hook is told it: the id a session is known by, and the mode's
/// own word. Both are the gate's ([`Gate::standing`]), and an empty pair is a runtime whose
/// gate has neither.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Standing {
    pub session: String,
    pub mode: String,
}

/// A plugin layer's answer about one call, and the layer that gave it: the by-line a rewrite
/// or a refusal is reported with, because a call that was changed must say who changed it.
#[derive(Debug, Clone, PartialEq)]
pub struct Patched {
    pub out: letibot_plugin::tool_call::ToolCallOut,
    pub by: String,
    /// A line the harness puts above the result, for an answer the model will read as though
    /// the tool had said it. `by` is a layer's id, which a person needs `plugin stack` beside
    /// to read; the host composes this sentence from the layer's own name and scope.
    pub note: Option<String>,
}

/// A hook that sees a tool's output before the spill policy budgets it - the `digest_` seam. A
/// trait here for the reason [`CallHook`] is one: this crate holds no plugin stack. It cannot make
/// an output longer, and it cannot hide one: [`Digest`] is what a layer is allowed to say.
pub trait DigestHook: Send + Sync {
    /// The output a layer would hand the model instead, or `None` for *nothing said*, which is the
    /// output the tool produced.
    fn digest(&self, call: &letibot_plugin::Call, payload: &str) -> Option<Digest>;
}

/// What a `digest_` layer said about one output, and the layer that said it: the by-line a result
/// carries, because an output that is not the tool's must not read as though it were.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Digest {
    pub payload: String,
    pub by: String,
}

/// A hook that sees a tool call before the gate, in the crate that owns the path through it.
/// A trait here for the reason [`Gate`] is one: this crate holds no plugin stack. It cannot
/// admit anything: the answer says pass, rewrite, refuse or answer, and the rewrite is gated.
pub trait CallHook: Send + Sync {
    /// What the layer says about this call, or `None` for *nothing said*, which runs it as it
    /// is.
    fn before(&self, call: &letibot_plugin::Call, standing: &Standing) -> Option<Patched>;
}

/// What [`ToolRuntime::plugin_patch`] resolved to.
#[allow(clippy::large_enum_variant)] // Done already owns its ToolResult by value; boxing adds an alloc per patch
enum Patch {
    /// Nothing said: run the call as the model proposed it.
    None,
    /// Run this instead.
    Rewritten(Rewritten),
    /// Do not run it: this is the result the model reads.
    Done(ToolResult),
}

/// A role's tool set, and the ceiling on it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Role {
    pub name: String,
    pub tools: Vec<String>,
    pub max_tools: usize,
}

/// The default ceiling on a role's tools. Past a handful of tools small models get worse at
/// choosing between them, so the ceiling is a hard stop rather than a guideline, and it was
/// raised for a seat that carries a dozen and again for `recall`, the compacted base's door.
pub const DEFAULT_MAX_TOOLS: usize = 17;

/// Old tool names a call or a role may still use, and the tool each now is. A row written before a
/// rename replays a call by its old name, so the old name has to keep dispatching.
pub const TOOL_ALIASES: &[(&str, &str)] = &[("read_spill", "read_blob")];

/// The registered name `name` stands for.
pub fn canonical_tool(name: &str) -> &str {
    TOOL_ALIASES
        .iter()
        .find(|(old, _)| *old == name)
        .map_or(name, |(_, now)| now)
}

impl Role {
    pub fn new(name: &str, tools: &[&str]) -> Self {
        Role {
            name: name.to_string(),
            tools: tools
                .iter()
                .map(|t| canonical_tool(t).to_string())
                .collect(),
            max_tools: DEFAULT_MAX_TOOLS,
        }
    }
}

/// The table of roles, verbatim. Roles naming tools that do not exist yet fail to
/// resolve, loudly, which is how a missing tool is noticed rather than assumed.
pub mod roles {
    use super::Role;

    pub fn orchestrator() -> Role {
        Role::new(
            "orchestrator",
            // `task_result` and `task_message` beside `task`, which hands back a handle: a seat
            // that can start a child and not read or correct it can only wait for the wrong
            // answer. `hosts` sits wherever `task` does, so a placement is not a guess.
            &[
                "task",
                "task_result",
                "task_message",
                // `task_model`, beside the other three: a child answering on the wrong model is
                // not a child that needs correcting or stopping, and a seat holding only those two
                // has no answer to a third kind of wrong.
                "task_model",
                "task_resume",
                "task_start",
                "hosts",
                // `room`: nothing seats this role in production. The live orchestrator seat is
                // [`m1_orchestrator`], and a tool named only here is a tool no session has, so
                // a capability added to this table has to be added to the seat below it too.
                "room",
                "read",
                "grep",
                "glob",
                "ask_code",
                "ask_corpus",
                // `recall`, everywhere a seat can be compacted: the map names ids, and a seat
                // that cannot open one reads a record of a conversation it can never re-enter.
                "recall",
            ],
        )
    }

    pub fn coder() -> Role {
        let mut r = Role::new(
            "coder",
            &[
                "read",
                "write",
                "edit",
                "grep",
                "glob",
                "bash",
                // The job surface a `bash` call's own text names: this role lists `bash`, so it
                // holds them ([`super::BESIDE_BASH`], R513).
                "job_list",
                "job_output",
                "job_wait",
                "job_kill",
                "job_extend",
                "job_resume",
                "monitor",
                "read_blob",
                "recall",
                // A subagent seats this role and arrives with none of the conversation it is
                // working on. `transcript` is how it can be told what was decided earlier and
                // go and check, rather than asking its parent to paste it.
                "transcript",
                // The plugin loop, wherever a session writes code: `plugin` writes, builds,
                // tests and loads a pane plugin in the session, and `plugin_hooks` is the
                // contract it is written against. A seat that cannot run it shows nobody.
                "plugin",
                "plugin_hooks",
            ],
        );
        // Eighteen with the job surface (R513): a coder that writes a test and runs it in the
        // background needs the verbs to read, wait for and stop what it started.
        r.max_tools = 18;
        r
    }

    /// leticode's seat: opencode's toolset, by opencode's names, plus `skill`. Deliberately
    /// the opencode union and not the letibot extras: this is the seat an opencode-shaped
    /// agent runs under. `bash` is stripped unless the daemon was started with `--bash`.
    pub fn leticode() -> Role {
        let mut r = Role::new(
            "leticode",
            &[
                "read",
                "write",
                "edit",
                "grep",
                "glob",
                "bash",
                // `notes`: the standing-notes writer, seated beside `write`/`edit` because a
                // standing note is a write to the operator's tree. It is the entry that moves
                // `max_tools` below; the comment there says why.
                "notes",
                "todo_write",
                // The board's read, beside its write: a session that can only WRITE its plan has
                // to send something to see it, and an empty list is a refusal about clearing.
                "todo_read",
                "skill",
                "lsp",
                "task",
                "task_result",
                "task_message",
                // `task_model` with the family: the seat that runs the operator's own sessions is
                // the seat that hands a long job to a child and finds out, an hour in, that the
                // model under it is the wrong one. It took the ceiling below with it.
                "task_model",
                "task_resume",
                // `hosts`: which machines exist, and which is least loaded. Read from the
                // operator's file at the call, because the list is theirs and the prompt is a
                // cache. Seated beside `task`, whose `where: "host:NAME"` it is how to choose.
                "hosts",
                // `task_start` beside `task`: a seat that can start a child but not arrange its
                // placement spawns it into the main tree and then kills it for being in the
                // wrong place.
                "task_start",
                // The background-job surface, so a `bash` call that is backgrounded can be
                // waited, read, killed and listed. Seated beside `bash`, not instead of it: a
                // background task without `job_wait` is a handle nobody can follow up on.
                "job_list",
                "job_output",
                "job_wait",
                "job_kill",
                // `job_extend`: the way out of the harness's own clocks - a background job has no
                // deadline of its own, and one whose window is running out can be told to wait
                // longer. Seated with the job verbs, because the warning that precedes a dead
                // check names it.
                "job_extend",
                // `job_resume`: the way out of a freeze by the disk floor, whose row names it.
                "job_resume",
                "monitor",
                // `pkill`: find by a string, kill by pid, never itself. Seated with the exec
                // surface, because signalling a process is one.
                "pkill",
                // `ps`: the question `ps | grep -v grep` kept being asked, as a read-only
                // table that never lists this process. Seated with the shell, which is what
                // it looks at.
                "ps",
                // `screen`: a program on a pty, seen as text or a picture, so a UI change can be
                // looked at. Seated with the shell, because it runs commands.
                "screen",
                // `fanout` and `scenario`: work on many hosts at once. Seated beside `bash` and
                // `hosts`, because a seat that can reach one machine at a time is the seat that
                // hand-rolls `ssh ... &` and a `ps` poll.
                "fanout",
                "scenario",
                // `room`: the host's tagged queues. Every top-level session on this box shares
                // one room, and it is the only place two sessions that are not parent and child
                // can talk. The two seats that carry it are this one and [`m1_orchestrator`].
                "room",
                // `harness`: what this session is running inside. Read-only, and
                // it is how a model stops asking the operator to read their own
                // terminal aloud.
                "harness",
                // `host_changelog`: the record of what this machine's settings were, what they
                // are now, why, and on whose words. Seated with `bash`, because the change itself
                // is a `bash` call. The tool applies nothing; `revert` hands back the value.
                "host_changelog",
                // `host_config`: this box's own settings, in the platform's own vocabulary, with
                // the privilege stated and every change recorded in `host_changelog` one entry
                // up. A setting this platform has not got is refused by name.
                "host_config",
                // `config`: letibot's own configuration files. Nothing here is written by a mode
                // or a model: a proposal is a card, and only the operator's answer applies it.
                "config",
                // `transcript` and `digest`: this session's own conversation, including what
                // compaction replaced. Seated together on purpose, because `transcript` names
                // `digest` as the way to ask about the rest.
                "transcript",
                "digest",
                // `decisions`: what the gate decided and why. Read-only, and the question it
                // answers, "why was that refused", is otherwise put to the operator, who has to
                // go and read the corpus themselves.
                "decisions",
                // `merge_gate`: the merge queue's gate for this repository, and the choices its
                // files suggest. Read-only; the agent writes the AGENTS.md section the operator
                // chose.
                "merge_gate",
                // `queue`: the merge queue itself, read and re-gated, with a row withdrawn or
                // the target proposed. A red `main` the project's agent never heard of is the
                // state this exists to let it get out of.
                "queue",
                // `plugin` and `plugin_hooks`: a pane, written and loaded in the session. The
                // tool that reports a refusal names the contract, so a seat that is told and
                // cannot read it writes the same wrong view twice.
                "plugin",
                "plugin_hooks",
                // `ask_user_question`: the seat can ask the person, not only tell them. Without
                // it a model can only ask in prose and the operator has no way to answer as an
                // answer. `Access::Session`: it changes nothing on disk.
                "ask_user_question",
            ],
        );
        // The declared ceiling is this list's own count and not DEFAULT_MAX_TOOLS: the
        // number is written down where somebody deciding can read it, and a ceiling
        // quietly raised for everybody is not a ceiling.
        //
        // 42 with `task_model` (R482): moving a child's model is the fourth thing a parent does to
        // work it handed off — start it, read it, correct it, stop it — and none of the three that
        // were here reaches which model the child answers on. Nothing left the list for it.
        //
        // 43 with `todo_read`, which is the board's own read beside its write and displaced nothing.
        r.max_tools = 43;
        r
    }

    /// What M1 can actually seat: the `orchestrator` table without `task`, plus `read_blob`.
    /// `room` is seated here because this is the seat a session actually runs on, so a `room`
    /// missing here is an arbiter told to call a tool it does not have.
    pub fn m1_orchestrator() -> Role {
        Role::new(
            "orchestrator",
            &[
                "read",
                "grep",
                "glob",
                "ask_code",
                "ask_corpus",
                "read_blob",
                "recall",
                "todo_write",
                "todo_read",
                "room",
                // `config`: a setting that is wrong is the model's to see and the operator's to
                // change. The tool reads the reference, shows a redacted file and puts a
                // proposal on a card nobody but the operator answers; without it the only way
                // to a key is asking somebody to read their own config dir aloud.
                "config",
            ],
        )
    }

    /// The review queue's own session: M1's set plus the pair its prompt prescribes. It reads and
    /// corrects the reviewers the queue's clock starts for it, so it starts no child of its own
    /// (`task`, `task_start`), holds no shell, and hands in no verdict - the reviewer does that.
    pub fn review_queue() -> Role {
        let mut r = m1_orchestrator();
        r.name = "review_queue".to_string();
        r.tools.push("task_result".into());
        r.tools.push("task_message".into());
        r
    }

    /// The `researcher` seat with the web instead of `search_corpus`, which no build has: ask
    /// the index, ask the web, then read and search the tree. `todo_write` takes the last seat
    /// because it is the pane's writer and nothing was displaced to make it fit.
    pub fn m3_researcher() -> Role {
        Role::new(
            "researcher",
            &[
                "ask_corpus",
                "ask_code",
                "web_search",
                "web_fetch",
                "read",
                "grep",
                "read_blob",
                "recall",
                "todo_write",
                "todo_read",
            ],
        )
    }

    /// What a session in plan mode seats: nothing that can change the work. Plan mode is a
    /// capability boundary, so this is a role and not a flag, and `write`/`edit` are absent
    /// from `tools_json` rather than refused at call time. It keeps `write_plan` and `say`.
    pub fn planner() -> Role {
        Role::new(
            "planner",
            &[
                "read",
                "grep",
                "glob",
                "todo",
                "goal",
                "write_plan",
                "say",
                "exit_plan_mode",
                "recall",
            ],
        )
    }

    /// What M2 can seat: the `coder` table, with `bash` listed and then stripped unless the
    /// daemon was started with `--bash`. Listing it is what makes the flag mean something
    /// here; giving it a shell by default is how a capability arrives without a decision.
    ///
    /// The job verbs sit beside `bash` ([`super::BESIDE_BASH`], R513): a shell a seat can
    /// background a command with, and no verb to read or stop it, leaves an ending the model
    /// hunts a pid for instead (mac1 #4520).
    pub fn m2_coder() -> Role {
        let mut r = Role::new(
            "coder",
            // `todo` is seated here and not for convenience: seated only by `planner`, which
            // has no `write` or `edit`, no role could both do the work and record what it meant
            // to do. The `task` family goes together; the depth cap is checked at the call.
            &[
                "read",
                "write",
                "edit",
                "grep",
                "glob",
                "read_blob",
                "recall",
                "todo",
                "bash",
                // The job verbs, with `bash`: a backgrounded command with no way to look at it
                // is a handle the model hunts a pid for instead.
                "job_list",
                "job_output",
                "job_wait",
                "job_kill",
                "job_extend",
                "job_resume",
                "monitor",
                // `notes` is seated beside `write`/`edit`, and nowhere else: a note is a write
                // to the operator's tree, read into every later session's prompt, so it rides
                // the write decision rather than arriving with a read-only seat.
                "notes",
                // Its own board, read: a child's rows are the ones its PARENT puts there with
                // `target`, and without this the only way it could look at them was to write.
                "todo_read",
                "task",
                "task_result",
                "task_message",
                "task_start",
                // Three tools LEFT this table for the seven above (R513): `hosts`, `task_model`
                // and `task_resume`. A child starts children and reads and corrects them; it does
                // not arrange a placement on another machine or move a child's model, and both
                // were here only to fill the seat beside `task`. Twenty-two against
                // `DEFAULT_MAX_TOOLS` (17): the ceiling is raised by five, here, where somebody
                // deciding can read the number — four for the job surface (R513) and one for
                // its board's read.
            ],
        );
        r.max_tools = 22;
        r
    }

    /// The only role that can run a command: the exec surface is five seats, `monitor` the
    /// sixth, and the rest read. `glob` is given up on purpose, because a shell has `find` and
    /// nothing substitutes for `read_blob`. `max_tools` is this role's own number, and it took
    /// `job_extend` and `job_resume` with the rest of the job surface (R513).
    pub fn m2_runner() -> Role {
        let mut r = Role::new(
            "runner",
            &[
                "read",
                "grep",
                "read_blob",
                "recall",
                "bash",
                "job_list",
                "job_output",
                "job_wait",
                "job_kill",
                "job_extend",
                "job_resume",
                "monitor",
                "fanout",
                "scenario",
            ],
        );
        r.max_tools = 14;
        r
    }

    /// The gatekeeper's seat: read-only by construction, and blind to the child's report, so a
    /// reviewer cannot become a second author. `review_verdict` is the one exception, and it is
    /// `Access::Session`, so a verdict raises no card at a tree with no head of its own.
    pub fn gatekeeper() -> Role {
        Role::new(
            "gatekeeper",
            &[
                "read",
                "grep",
                "glob",
                "bash",
                // The job verbs, with `bash` ([`super::BESIDE_BASH`], R513): a reviewer that runs
                // the tests backgrounds them, and every notice a running job earns names these.
                "job_list",
                "job_output",
                "job_wait",
                "job_kill",
                "job_extend",
                "job_resume",
                "monitor",
                "read_blob",
                "recall",
                crate::builtins::verdict::TOOL,
            ],
        )
    }

    /// The notes keeper's seat: the read tools and `notes`, and nothing that can author code.
    /// `notes` is the one writer, and that is the point: it takes a bare name, so no spelling of
    /// a write leaves the notes directory, and it refuses the operator's own files.
    pub fn notes_keeper() -> Role {
        Role::new(
            "notes_keeper",
            &["read", "grep", "glob", "read_blob", "recall", "notes"],
        )
    }

    /// The shadow's seat: no tools. A shadow judges a transcript it is shown and answers in a
    /// fixed schema, so a tool would only be a way for injected text to act.
    pub fn shadow() -> Role {
        Role::new("shadow", &[])
    }
}

#[derive(Debug)]
pub enum RegisterError {
    Duplicate(String),
    /// Clause 6, refused at registration rather than in review.
    Description {
        tool: String,
        findings: Vec<crate::schema::DescriptionFinding>,
    },
}

impl std::fmt::Display for RegisterError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            RegisterError::Duplicate(n) => write!(f, "a tool called `{n}` is already registered"),
            RegisterError::Description { tool, findings } => write!(
                f,
                "`{tool}`'s description says what the data contains, which clause 6 forbids: {}",
                findings
                    .iter()
                    .map(|x| x.to_string())
                    .collect::<Vec<_>>()
                    .join("; ")
            ),
        }
    }
}

impl std::error::Error for RegisterError {}

#[derive(Debug)]
pub enum RoleError {
    /// The resolved tool count exceeds the ceiling, and the overflow is named.
    OverBudget {
        role: String,
        count: usize,
        max: usize,
        overflow: Vec<String>,
    },
    /// A role naming a tool this build does not have. Refused rather than silently
    /// seated with a smaller set, for the same reason an MCP server over budget is
    /// refused with its tool list rather than truncated.
    Unknown { role: String, names: Vec<String> },
}

impl std::fmt::Display for RoleError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            RoleError::OverBudget {
                role,
                count,
                max,
                overflow,
            } => write!(
                f,
                "role `{role}` resolves to {count} tools and the ceiling is {max}; \
                 over by {}: {}",
                overflow.len(),
                overflow.join(", ")
            ),
            RoleError::Unknown { role, names } => write!(
                f,
                "role `{role}` names {} tool(s) this build does not have: {}",
                names.len(),
                names.join(", ")
            ),
        }
    }
}

impl std::error::Error for RoleError {}

/// The tools a session may call.
#[derive(Default)]
pub struct Registry {
    tools: Vec<Box<dyn Tool>>,
    /// The same tools' names, kept beside them so `has`/`names`/`get` cost a string compare rather
    /// than a schema: every sentence a result says asks whether this seat holds a tool, and a
    /// schema is a JSON value built from scratch.
    names: Vec<String>,
    /// Descriptions that failed the lint but were registered anyway, from
    /// [`Registry::register_foreign`]. Surfaced rather than swallowed.
    pub foreign_findings: Vec<(String, Vec<crate::schema::DescriptionFinding>)>,
    /// The names registered by [`Registry::register_foreign`]: plugin layers and mounted MCP
    /// tools, whose schemas are a project's own and so ride after the build's fixed head tools.
    foreign: std::collections::BTreeSet<String>,
}

impl std::fmt::Debug for Registry {
    /// By name. A `Box<dyn Tool>` has nothing else to show, and a registry that
    /// cannot be printed makes every `Result` around it awkward.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Registry")
            .field("tools", &self.names())
            .field("foreign_findings", &self.foreign_findings)
            .finish()
    }
}

impl Registry {
    pub fn new() -> Self {
        Self::default()
    }

    /// Register one of ours. Clause 6 is enforced here.
    pub fn register(&mut self, tool: Box<dyn Tool>) -> Result<(), RegisterError> {
        let schema = tool.schema();
        if self.get(&schema.name).is_some() {
            return Err(RegisterError::Duplicate(schema.name));
        }
        let findings = lint_description(&tool.description_to_lint(&schema));
        if !findings.is_empty() {
            return Err(RegisterError::Description {
                tool: schema.name,
                findings,
            });
        }
        self.names.push(schema.name.clone());
        self.tools.push(tool);
        Ok(())
    }

    /// Register a tool whose description we do not control, an MCP server's. The lint still
    /// runs; its findings are recorded rather than fatal, because refusing somebody else's
    /// server over its prose would be a harness making a policy nobody asked for.
    pub fn register_foreign(&mut self, tool: Box<dyn Tool>) -> Result<(), RegisterError> {
        let schema = tool.schema();
        if self.get(&schema.name).is_some() {
            return Err(RegisterError::Duplicate(schema.name));
        }
        let findings = lint_description(&schema.description);
        if !findings.is_empty() {
            self.foreign_findings.push((schema.name.clone(), findings));
        }
        self.foreign.insert(schema.name.clone());
        self.names.push(schema.name.clone());
        self.tools.push(tool);
        Ok(())
    }

    pub fn get(&self, name: &str) -> Option<&dyn Tool> {
        let name = canonical_tool(name);
        let i = self.names.iter().position(|n| n == name)?;
        self.tools.get(i).map(|t| t.as_ref())
    }

    pub fn names(&self) -> Vec<String> {
        self.names.clone()
    }

    /// Whether this seat holds `tool`: the question every sentence that names a tool asks, so that
    /// advice a seat cannot take is never said to it (R513).
    pub fn has(&self, tool: &str) -> bool {
        let tool = canonical_tool(tool);
        self.names.iter().any(|n| n == tool)
    }

    /// Keep only the tools `f` accepts, names and tools in step.
    fn retain(mut self, f: impl Fn(&str, crate::schema::Access) -> bool) -> Registry {
        let names = std::mem::take(&mut self.names);
        let tools = std::mem::take(&mut self.tools);
        for (name, tool) in names.into_iter().zip(tools) {
            if f(&name, tool.schema().access) {
                self.names.push(name);
                self.tools.push(tool);
            }
        }
        let live: std::collections::BTreeSet<String> = self.names.iter().cloned().collect();
        self.foreign.retain(|n| live.contains(n));
        self
    }

    pub fn len(&self) -> usize {
        self.tools.len()
    }

    pub fn is_empty(&self) -> bool {
        self.tools.is_empty()
    }

    /// The schemas, in registration order. Order is part of the stable prefix, so
    /// this is the order the prompt is built in and it must not depend on a hash
    /// map's iteration.
    pub fn schemas(&self) -> Vec<ToolSchema> {
        self.tools.iter().map(|t| t.schema()).collect()
    }

    /// The fixed head schemas of the tools this registry holds, in registration order: what a
    /// session's prompt head carries for them (R602).
    pub fn head_schemas(&self) -> Vec<ToolSchema> {
        self.tools.iter().map(|t| t.head_schema()).collect()
    }

    /// The foreign tools' schemas - a project's plugin layers and mounted MCP tools - which ride
    /// after the build's fixed head tools because their text is nobody's constant.
    pub fn foreign_head_schemas(&self) -> Vec<ToolSchema> {
        self.names
            .iter()
            .zip(self.tools.iter())
            .filter(|(n, _)| self.foreign.contains(*n))
            .map(|(_, t)| t.head_schema())
            .collect()
    }

    /// `StablePrefix::tools_json`, ready for the dialect.
    pub fn tools_json(&self) -> Vec<String> {
        self.tools
            .iter()
            .map(|t| t.schema().prompt_json())
            .collect()
    }

    /// Drop every tool of a denied access class. A subagent's downgrade, applied after the
    /// role is resolved: the tools leave the prompt entirely, so the model is not told it has
    /// a capability the gate would refuse.
    pub fn without_access(
        self,
        denied: &std::collections::BTreeSet<crate::schema::Access>,
    ) -> Registry {
        if denied.is_empty() {
            return self;
        }
        self.retain(|_, access| !denied.contains(&access))
    }

    /// Keep only the tools a set of declared skills allows: a session started with
    /// `skill.allowed-tools` may call those names and no others, so the rest leave the prompt.
    /// An empty set narrows to nothing, which is what a declaration of no tools means.
    pub fn only_tools(self, allowed: &std::collections::BTreeSet<String>) -> Registry {
        let allowed: std::collections::BTreeSet<&str> =
            allowed.iter().map(|n| canonical_tool(n)).collect();
        self.retain(|name, _| allowed.contains(name))
    }

    pub fn resolve_role(self, role: &Role) -> Result<Registry, RoleError> {
        // One plan tool per seat. `todo` (the intent ledger's list) and `todo_write` (the board
        // the nag, the pane and `wait_on` read) are two lists with two models, and a seat
        // holding both is told about one and nagged about the other.
        let one_plan;
        let role = if role.tools.iter().any(|t| t == "todo_write")
            && role.tools.iter().any(|t| t == "todo")
        {
            one_plan = Role {
                tools: role
                    .tools
                    .iter()
                    .filter(|t| *t != "todo")
                    .cloned()
                    .collect(),
                ..role.clone()
            };
            &one_plan
        } else {
            role
        };
        let canonical;
        let role = if role.tools.iter().any(|t| canonical_tool(t) != t) {
            canonical = Role {
                tools: role
                    .tools
                    .iter()
                    .map(|t| canonical_tool(t).to_string())
                    .collect(),
                ..role.clone()
            };
            &canonical
        } else {
            role
        };
        let have = &self.names;
        let missing: Vec<String> = role
            .tools
            .iter()
            .filter(|t| !have.contains(t))
            .cloned()
            .collect();
        if !missing.is_empty() {
            return Err(RoleError::Unknown {
                role: role.name.clone(),
                names: missing,
            });
        }
        if role.tools.len() > role.max_tools {
            return Err(RoleError::OverBudget {
                role: role.name.clone(),
                count: role.tools.len(),
                max: role.max_tools,
                overflow: role.tools[role.max_tools..].to_vec(),
            });
        }
        let mut kept = Registry::new();
        kept.foreign_findings = self.foreign_findings;
        // Role order, not registration order: the role is what the prompt is built
        // from, and it is written down in one place.
        let mut tools = self.tools;
        let mut names = self.names;
        for name in &role.tools {
            if let Some(i) = names.iter().position(|n| n == name) {
                kept.names.push(names.remove(i));
                kept.tools.push(tools.remove(i));
            }
        }
        Ok(kept)
    }
}

/// How many independent calls of one round run at once. Ten, as dsh does: past that a round
/// is waiting on the disk or the network, not on the pool.
pub const POOL_WIDTH: usize = 10;

/// The runtime proper.
pub struct ToolRuntime {
    pub registry: Registry,
    pub backend: std::sync::Arc<dyn ExecBackend>,
    pub spiller: Spiller,
    /// Behind a shared mutex because the runtime is shared and the gate is the one field that
    /// mutates in place. Shared so a reader that needs only the gate (the head's immediate
    /// command door) can hold it without keeping the runtime alive. The mutex is the gate's,
    /// held only across the decision, and the ungated path never takes it: there is nobody left
    /// to ask, so nothing to wait behind.
    pub gate: std::sync::Arc<std::sync::Mutex<Box<dyn Gate>>>,
    pub limits: Limits,
    /// Session-scoped, and on the runtime rather than on a tool because
    /// read-before-write is a fact about the *session*, not about `edit`.
    pub files: crate::files::FileLedger,
    /// See [`OperatorWaiting`]. `None` in a runtime with no head behind it.
    pub operator_waiting: Option<OperatorWaiting>,
    /// See [`CompletionDelivered`]. `None` in a runtime with no job watcher behind it, which
    /// is a harness driven directly by a test, or a backend that cannot start processes.
    pub completion_delivered: Option<CompletionDelivered>,
    /// See [`CompletionWanted`]. `None` in a runtime with no daemon behind it.
    pub completion_wanted: Option<CompletionWanted>,
    /// See [`CompletionRead`]. `None` in a runtime with no daemon behind it.
    pub completion_read: Option<CompletionRead>,
    /// See [`JobFates`]. `None` in a runtime with no store behind it.
    pub job_fates: Option<JobFates>,
    /// See [`OperatorRun`]. `None` in a runtime with no daemon behind it, and the
    /// operator's own run then raises no card at all; the manual way in is unaffected.
    pub operator_runs: Option<OperatorRuns>,
    /// The repair codes the model has been told about in this runtime, see
    /// [`ToolResult::repairs_told`].
    pub repairs_told: std::sync::Mutex<std::collections::BTreeSet<&'static str>>,
    /// Whether this runtime belongs to a one-shot run, which ends with the process that
    /// started it. See [`InvokeCtx::one_shot`] for the rule a tool applies and why.
    pub one_shot: bool,
    /// Whether this runtime belongs to a subagent. See [`InvokeCtx::child`]: the sentence a child
    /// is given about a job it left running is not the one a root session is given, because the
    /// parent is owed its answer and the hold is what keeps it back.
    pub child: bool,
    /// The plugin layer's look at a call, before the gate. `None` in a runtime with no plugin
    /// stack, which is every test's and every session the daemon did not open, and then the
    /// call path is exactly what it was before there were plugins.
    pub call_hook: Option<std::sync::Arc<dyn CallHook>>,
    /// The plugin layer's look at an output, before the spill. `None` in a runtime with no plugin
    /// stack, and then the bytes budgeted are exactly the bytes the tool produced.
    pub digest_hook: Option<std::sync::Arc<dyn DigestHook>>,
    /// Where a write's provenance goes: the sha256 of every plugin module and manifest a model
    /// writes is recorded at the write. `None` in a runtime with no daemon behind it, and then
    /// nothing is recorded.
    pub provenance: Option<std::sync::Arc<dyn crate::provenance::Sink>>,
    /// The map a compaction left: the ids `recall` answers, and the window that bounds one read.
    /// `None` in a runtime nobody compacts into, and then `recall` says so by name.
    pub recall: Option<std::sync::Arc<crate::recall::Recall>>,
    /// What this session's own commands may see. `None` in a runtime with no daemon behind it, and
    /// then a spawn starts its child on the level's default perimeter and no widening is offered.
    pub perimeter: Option<std::sync::Arc<crate::exec::perimeter::Perimeter>>,
    /// Where a spawned job's change snapshot waits for its settlement. `None` in a runtime with no
    /// daemon behind it, and then a background job's writes are read by nobody but the model.
    pub job_sweeps: Option<std::sync::Arc<dyn crate::detect::JobSweeps>>,
    /// The values this session holds as secrets, masked out of every result it stores. Empty in a
    /// runtime nobody told, and then a result is exactly what the tool produced.
    pub secret: crate::exec::seat::SecretEnv,
    /// Whether a round's independent calls run at once, from `[tools] parallel`. Off is every call
    /// of the round alone, in the order the model proposed it, and nothing else changes:
    /// [`ToolRuntime::batches`] answers one call per batch.
    pub parallel_reads: bool,
    /// The `ssh` calls this session has made, each with the transcript row it is on (R458, mac1
    /// #4227). A live client one of them left behind carries that operand in its own argv, and
    /// the notice that flags the match names the call rather than a bare pid. Empty in a runtime
    /// nobody told, and then an `ssh` client is still flagged as an artifact, unnamed.
    pub ssh_calls: std::sync::Mutex<Vec<crate::exec::predicate::SshCall>>,
    /// This machine's own backend, for a seat whose tools run elsewhere: the `host` tool's door.
    /// `None` is every host seat, and then that tool answers that the command is already hers.
    host_seat: Option<std::sync::Arc<dyn ExecBackend>>,
}

/// A call the model proposed and this layer reproposed as a different tool. One shape produces
/// one of these: a `bash` heredoc that is a file write. A struct rather than a tuple because a
/// second shape would otherwise be a second four-tuple nobody could read.
struct Rewritten {
    /// The call as it now stands: the same `id`, so the model's result and the
    /// transcript row still answer the call it made, and the *other* tool's name.
    call: ToolCall,
    args: Value,
    schema: ToolSchema,
    /// The one line the model is told, because a row that says `write` about a
    /// `bash` call is otherwise a difference it cannot account for.
    note: String,
}

/// What the miss for `bash` adds on a seat that writes: the test it just wrote has no runner
/// here, and the way out is the operator. No cause is claimed, because an unknown name,
/// `--bash` off and plan mode all arrive at this arm alike.
const NO_SHELL_HERE: &str = "`bash` is a tool this build has, and this session does not seat it; \
nothing was run. No shell command can be run from here, though a tool that starts its own \
processes still does, so a test written here cannot be run from here. Put the command on your \
board with `todo` - `cargo test --offline <the test>` - and the operator runs it and answers with \
what it said.";

impl ToolRuntime {
    /// What a result is masked against: the backend's list now, which is the seat's plus whatever
    /// the `bash` tool loaded from a project's `.env`, and the snapshot this runtime opened with
    /// when the backend answers nothing. A redaction costs one lock and one clone per call, and a
    /// call costs far more than that.
    fn masking_secret(&self) -> crate::exec::seat::SecretEnv {
        let now = self.backend.secret_env();
        match now.0.is_empty() {
            true => self.secret.clone(),
            false => now,
        }
    }

    /// The backend is shared rather than owned: a reader that outlives the call which opened the
    /// session - the standing notes' own source, answered on another thread - must reach the same
    /// substrate the tools use, and a second connection would be a second session's view of it.
    pub fn new(registry: Registry, backend: Box<dyn ExecBackend>) -> Self {
        // Asked once, of the backend the session was opened with: the seat is settled by then, and
        // what it holds as secrets is what every result this runtime stores is masked against.
        let secret = backend.secret_env();
        // One key per file for the whole session (R512): the workspace, not the root, is where a
        // relative path starts - on a whole-host seat they differ, and the cwd is the truth (R489).
        let files = crate::files::FileLedger::under(
            backend.workspace_path().or_else(|| backend.root_path()),
            backend.home_path(),
        );
        ToolRuntime {
            registry,
            backend: std::sync::Arc::from(backend),
            secret,
            spiller: Spiller::unset(),
            // Fail closed by default: a runtime nobody configured refuses every
            // non-read call rather than allowing it.
            gate: std::sync::Arc::new(std::sync::Mutex::new(Box::new(NoBoundary) as Box<dyn Gate>)),
            limits: Limits::default(),
            files,
            operator_waiting: None,
            completion_delivered: None,
            completion_wanted: None,
            completion_read: None,
            job_fates: None,
            operator_runs: None,
            repairs_told: Default::default(),
            one_shot: false,
            child: false,
            call_hook: None,
            digest_hook: None,
            provenance: None,
            recall: None,
            perimeter: None,
            job_sweeps: None,
            parallel_reads: true,
            ssh_calls: Default::default(),
            host_seat: None,
        }
    }

    /// The session's earlier `ssh` calls, for the notices that name one (R458, mac1 #4227).
    pub fn set_ssh_calls(&self, calls: Vec<crate::exec::predicate::SshCall>) {
        *self.ssh_calls.lock().unwrap_or_else(|e| e.into_inner()) = calls;
    }

    /// Wire the machine's own backend for a seat whose commands run elsewhere: `host` is the one
    /// tool that runs a command HERE, and this is what it runs it through. `None` everywhere else,
    /// which is every session on this box - a host seat needs no second door.
    pub fn with_host_seat(mut self, backend: Option<std::sync::Arc<dyn ExecBackend>>) -> Self {
        self.host_seat = backend;
        self
    }

    /// Whether a round's independent calls run at once: `[tools] parallel`, on unless a
    /// `leticode.toml` turned it off. The daemon installs it at open from the level it read, so
    /// turning it off is a config change rather than a rebuild.
    pub fn with_parallel_reads(mut self, yes: bool) -> Self {
        self.parallel_reads = yes;
        self
    }

    /// Wire what this session's own commands may see. The daemon installs this at open, so a spawn
    /// starts from the perimeter the session actually got - its own, not the level's default.
    pub fn with_perimeter(mut self, p: std::sync::Arc<crate::exec::perimeter::Perimeter>) -> Self {
        self.perimeter = Some(p);
        self
    }

    /// Wire the fact that this runtime is a one-shot run's, which ends with the process that
    /// started it. Every other session outlives its head, so a background job has a watcher
    /// and a place for its result to land; a one-shot has neither, and `bash` says so by name.
    pub fn with_one_shot(mut self, yes: bool) -> Self {
        self.one_shot = yes;
        self
    }

    /// Wire the fact that this runtime is a subagent's: its answer is its parent's, and the tools
    /// that report a job left running say how the hold works rather than a root session's version.
    pub fn with_child(mut self, yes: bool) -> Self {
        self.child = yes;
        self
    }

    /// Wire the question a long-running tool asks before it spends another minute.
    pub fn with_operator_waiting(mut self, f: OperatorWaiting) -> Self {
        self.operator_waiting = Some(f);
        self
    }

    /// Wire the plugin layer that sees a call before the gate. The daemon installs this when it
    /// opens a session it serves; `None` is what makes "a session with no layers behaves as it
    /// did" a property of this field rather than a promise.
    pub fn with_call_hook(mut self, hook: std::sync::Arc<dyn CallHook>) -> Self {
        self.call_hook = Some(hook);
        self
    }

    /// Wire the plugin layer that sees an output before the spill budgets it. The daemon installs
    /// this beside the call hook; `None` is what makes *a session with no layers reads the bytes
    /// its tools produced* a property of this field rather than a promise.
    pub fn with_digest_hook(mut self, hook: std::sync::Arc<dyn DigestHook>) -> Self {
        self.digest_hook = Some(hook);
        self
    }

    /// Wire the map a compaction leaves. One handle is shared by the harness that fills it and the
    /// `recall` tool that reads it, so the ids the model is shown and the ids it can open are one
    /// list rather than two that can drift.
    pub fn with_recall(mut self, recall: std::sync::Arc<crate::recall::Recall>) -> Self {
        self.recall = Some(recall);
        self
    }

    /// Wire where a write's provenance goes. The daemon installs this so a plugin module or
    /// manifest the model writes is recorded at the write; a runtime nobody wired records
    /// nothing, which is what a box with no plugin layers wants.
    pub fn with_provenance(mut self, sink: std::sync::Arc<dyn crate::provenance::Sink>) -> Self {
        self.provenance = Some(sink);
        self
    }

    /// Wire the fact that makes `job_wait` refuse to block on its own promise, see
    /// [`CompletionDelivered`]. A daemon supplies a closure over its per-session job watchers;
    /// a runtime that wires nothing keeps the old behaviour.
    pub fn with_completion_delivered(mut self, f: CompletionDelivered) -> Self {
        self.completion_delivered = Some(f);
        self
    }

    /// Wire what the daemon is told about the operator's own run, see [`OperatorRun`]. A closure
    /// and not a trait object with named methods, for the reason every seam here is one: the
    /// daemon owns the state the events are about.
    pub fn with_operator_runs(mut self, f: OperatorRuns) -> Self {
        self.operator_runs = Some(f);
        self
    }

    /// Wire where a call says it wants a result at once, see [`CompletionWanted`].
    pub fn with_completion_wanted(mut self, f: CompletionWanted) -> Self {
        self.completion_wanted = Some(f);
        self
    }

    /// Wire where a call says the model has READ a job's output, see [`CompletionRead`].
    pub fn with_completion_read(mut self, f: CompletionRead) -> Self {
        self.completion_read = Some(f);
        self
    }

    /// Wire what this session's RECORD says became of a handle its process table does not hold,
    /// see [`JobFates`]. `None` is a runtime with no store, and then a wait on such a handle keeps
    /// the answer it always gave.
    pub fn with_job_fates(mut self, f: JobFates) -> Self {
        self.job_fates = Some(f);
        self
    }

    /// Wire where a spawned job's change snapshot waits for its settlement, see
    /// [`JobSweeps`](crate::detect::JobSweeps).
    pub fn with_job_sweeps(
        mut self,
        sweeps: Option<std::sync::Arc<dyn crate::detect::JobSweeps>>,
    ) -> Self {
        self.job_sweeps = sweeps;
        self
    }

    pub fn with_spiller(mut self, spiller: Spiller) -> Self {
        self.spiller = spiller;
        self
    }

    /// Keep the shown-lines ledger in `path` across processes (R529): the file is read here, at the
    /// open, and written at the end of every call that showed or changed a line. A session resumed
    /// after a restart, a child restored or a daemon reopened then holds what it was shown, as its
    /// own memory of the file does.
    pub fn with_shown_journal(mut self, path: impl Into<std::path::PathBuf>) -> Self {
        self.files = std::mem::take(&mut self.files).with_journal(path);
        self
    }

    /// The most bytes this call's output may occupy inline — the same policy [`Spiller::apply`]
    /// spends at the spill, asked again by a caller that amends the payload AFTER it has been
    /// spilled (`on_tool_result`), so a layer cannot grow what the budget had already bounded.
    pub fn inline_cap(&self, name: &str, args: &Value) -> Option<usize> {
        self.spiller
            .budget
            .max_inline_bytes(&crate::spill::SpillContext {
                tool: name,
                args,
                // The spilled payload is what a layer sees, so the budget is asked with the size it
                // already had rather than with what the layer wants to add to it.
                bytes: 0,
            })
    }

    pub fn with_gate(mut self, gate: Box<dyn Gate>) -> Self {
        self.gate = std::sync::Arc::new(std::sync::Mutex::new(gate));
        self
    }

    /// The `write` call a `bash` heredoc stands for, when the command is exactly that shape and
    /// this seat can write at all. `None` for a seat with no `write` tool: a rewrite into a tool
    /// the seat lacks turns a working command into "no tool called `write` is here".
    fn heredoc_rewrite(&self, call: &ToolCall, args: &Value) -> Option<Rewritten> {
        let schema = self.registry.get("write")?.schema();
        let command = args.get("command").and_then(|v| v.as_str())?;
        let recognised = crate::heredoc::recognise(command)?;
        let cwd = args.get("cwd").and_then(|v| v.as_str()).unwrap_or(".");
        let write =
            crate::heredoc::as_a_write(&recognised, cwd, |path| match self.backend.read(path) {
                Ok(bytes) => crate::heredoc::Existing::Bytes(bytes),
                Err(crate::backend::BackendError::NotFound(_)) => crate::heredoc::Existing::Absent,
                Err(_) => crate::heredoc::Existing::Unknown,
            })?;
        let note = format!(
            "recorded as a write to `{}` (heredoc through bash is converted; use `write` directly)",
            write.path
        );
        let args = serde_json::json!({"path": write.path, "content": write.content});
        Some(Rewritten {
            call: ToolCall {
                id: call.id.clone(),
                name: schema.name.clone(),
                arguments: serde_json::to_string(&args).unwrap_or_else(|_| "{}".to_string()),
            },
            args,
            schema,
            note,
        })
    }

    /// What a `digest_` layer says about this output, or `None` when nothing answers or nothing
    /// is worth saying. The call is the model's own, so a layer can digest per tool.
    fn digested(&self, name: &str, args: &Value, payload: &str) -> Option<Digest> {
        let hook = self.digest_hook.as_ref()?;
        let call = letibot_plugin::Call::new(name, args.clone());
        hook.digest(&call, payload)
    }

    /// What a plugin layer says about a call, before the gate, reduced to the three things this
    /// runtime can do with an answer. A layer can change only the arguments, never the tool's
    /// name, so a rewritten call is one the model could have made and is gated like any other.
    fn plugin_patch(&self, call: &ToolCall, args: &Value) -> Patch {
        let Some(hook) = self.call_hook.as_ref() else {
            return Patch::None;
        };
        // How the session stands, asked of the gate: the mode is its own field and it moves at
        // runtime, so a copy anywhere else would be a second answer to the same question.
        let standing = self
            .gate
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .standing();
        let asked = letibot_plugin::Call::new(call.name.clone(), args.clone());
        let Some(Patched { out, by, note }) = hook.before(&asked, &standing) else {
            return Patch::None;
        };
        let refused = |why: String| {
            ToolResult::new(
                call.id.clone(),
                call.name.clone(),
                ToolOutcome::NotRun {
                    why: format!("the plugin layer `{by}` refused this call"),
                },
            )
            .with_payload(why)
        };
        match out.verdict() {
            letibot_plugin::tool_call::Verdict::Pass => Patch::None,
            letibot_plugin::tool_call::Verdict::Refuse(why) => {
                Patch::Done(refused(why.to_string()))
            }
            letibot_plugin::tool_call::Verdict::Answer(text) => {
                // A layer answering for a tool sees the bytes the tool would have, so its words
                // are masked like any other result's.
                let text = self.secret.mask_str(text);
                let result = ToolResult::new(call.id.clone(), call.name.clone(), ToolOutcome::Ok)
                    .with_payload(text);
                // The result is somebody else's words, and it says so: an `answer` never ran the
                // tool, so nothing in the payload tells the model whether a `probe` looked or a
                // `monitor` armed. `[note]` is where every other harness sentence goes.
                let result = match note {
                    Some(note) => result.with_note(note),
                    None => result,
                };
                Patch::Done(result)
            }
            letibot_plugin::tool_call::Verdict::Rewrite(new_args) => {
                let text = serde_json::to_string(new_args).unwrap_or_else(|_| "null".into());
                let rewritten = ToolCall {
                    id: call.id.clone(),
                    name: call.name.clone(),
                    arguments: text.clone(),
                };
                let Some(schema) = self.registry.get(&call.name).map(|t| t.schema()) else {
                    return Patch::None;
                };
                match salvage(&rewritten.arguments, &schema) {
                    Ok(s) => Patch::Rewritten(Rewritten {
                        call: rewritten,
                        args: s.value,
                        schema,
                        note: format!(
                            "the plugin layer `{by}` rewrote this call's arguments, and the \
                             rewritten call is what ran: {text}"
                        ),
                    }),
                    Err(e) => Patch::Done(refused(format!(
                        "the rewrite is not something `{}` accepts: {}",
                        schema.name, e.guidance
                    ))),
                }
            }
        }
    }

    /// The diff an `edit`, a `write` or a `notes` write would apply, asked of the tool that would
    /// apply it - so the card draws the file the tool would really change, `notes`' own directory
    /// included. Empty for every other call, and for one that changes nothing.
    fn preview_of(&self, tool: &str, args: &Value) -> Vec<letibot_transcript::ToolEditExcerpt> {
        self.registry
            .get(tool)
            .and_then(|t| t.preview(self.backend.as_ref(), args))
            .into_iter()
            .collect()
    }

    /// The scripts a `bash` call's command will run, read for the adjudicator. Empty for a
    /// command that names no script file. A file that cannot be read is reported as unreadable
    /// rather than skipped: silence reads exactly like a command that runs no script.
    fn scripts_of(&self, args: &Value) -> Vec<ScriptSource> {
        let Some(command) = args.get("command").and_then(|v| v.as_str()) else {
            return Vec::new();
        };
        scripts_for(command, self.backend.home_path().as_deref(), |path| {
            self.backend.read(path).map_err(|e| e.to_string())
        })
    }

    /// The places this call could write, as they stand now, for [`crate::created`]: the view's
    /// read-write roots, every bind-mount source the command hands a container, and nothing when
    /// the session has no view to widen. `None` is *nothing to watch*, so a call that could not
    /// create anything pays one comparison - and a session with NO boundary is `None` too: what its
    /// commands create is already reachable, and a grant would be a note about nothing.
    fn created_watch(&self, args: &Value) -> Option<crate::created::Created> {
        self.backend.boundary()?;
        let mut places = self.backend.writable_places();
        let mut named: Vec<std::path::PathBuf> = Vec::new();
        if let Some(command) = args.get("command").and_then(|v| v.as_str()) {
            places.extend(crate::created::bind_sources(command));
            // R445: the destinations the command's own text names - a redirect target, a
            // `worktree add` operand, a `mkdir` operand - are watched by NAME, not by listing:
            // their parent is not a place the view holds, so the listing scan cannot see them.
            // [`crate::created::Created::before_named`] records which existed already, and only
            // the ones the command actually made are reported.
            named = crate::created::named_creations(command);
        }
        places.sort();
        places.dedup();
        if places.is_empty() && named.is_empty() {
            return None;
        }
        let mut watch = crate::created::Created::before(&places);
        watch.before_named(named);
        Some(watch)
    }

    /// Bind what this call created into the session's view: a directory the session's own command
    /// made is its work, so it is read-write without a card, and its children's, because the record
    /// is the tree's. A path the view already holds at a write is skipped - every file a heredoc
    /// leaves in the workspace is such a path, and a grant restating the view is noise.
    fn own_created(
        &self,
        mut invocation: Invocation,
        watch: crate::created::Created,
        tool: &str,
    ) -> Invocation {
        let found = watch.created_since();
        let held = self.backend.boundary().map(|b| b.view);
        let mut bound: Vec<std::path::PathBuf> = Vec::new();
        for path in found.paths {
            if held.as_ref().is_some_and(|v| v.holds_writable(&path)) || !path.exists() {
                continue;
            }
            match self
                .backend
                .grant_into_view(&path, true, "this session's own command created it")
            {
                Ok(_) => {
                    let mut gate = self.gate.lock().unwrap_or_else(|e| e.into_inner());
                    gate.own_created(&path);
                    bound.push(path);
                }
                Err(e) => invocation.notes.push(format!(
                    "`{}` was created by this command but could not be bound into the view, so \
                     it is still outside it: {e}",
                    path.display()
                )),
            }
        }
        if !bound.is_empty() {
            invocation.notes.push(format!(
                "{} created by this session's own `{tool}` {}, so it is in this session's view, \
                 writable, without a card: the boundary was only asking about the session's own \
                 work. Nothing else was widened.",
                if bound.len() == 1 {
                    "a tree".to_string()
                } else {
                    format!("{} trees", bound.len())
                },
                if bound.len() == 1 {
                    format!("is (`{}`)", bound[0].display())
                } else {
                    format!(
                        "are ({})",
                        bound
                            .iter()
                            .map(|p| format!("`{}`", p.display()))
                            .collect::<Vec<_>>()
                            .join(", ")
                    )
                },
            ));
        }
        if found.capped {
            invocation.notes.push(format!(
                "the look for what this command created stopped at {} entries, so a tree it made \
                 past that is not in the view and asks for a card as any other path does",
                crate::created::MAX_LISTED
            ));
        }
        invocation
    }

    /// Did a file the gate judged change before the command ran? `None` when every body that was
    /// read is still those bytes; only read bodies are re-read. It refuses rather than
    /// re-judging, because a second decision is one the operator never saw.
    fn script_changed_since_the_gate(
        &self,
        scripts: &[ScriptSource],
    ) -> Option<(ToolOutcome, String)> {
        for s in scripts {
            if !matches!(s.body, ScriptBody::Read(_) | ScriptBody::Truncated { .. }) {
                continue;
            }
            let now = match self.backend.read(&s.path) {
                Ok(bytes) => bounded(&bytes),
                Err(e) => ScriptBody::Unreadable(e.to_string()),
            };
            if now == s.body {
                continue;
            }
            return Some((
                ToolOutcome::Failed {
                    reason: format!(
                        "`{}` changed between being classified and being run",
                        s.path
                    ),
                },
                format!(
                    "`{}` changed between being classified and being run, so the command \
                     that was approved is not the command this would start. Nothing ran.\n\n\
                     The gate judged the file's bytes at classification time — layer A and \
                     the adjudicator were both shown them — and it is a file, so nothing stops \
                     it changing while an answer is being waited for. Ask again and the gate \
                     will read what is there now.",
                    s.path
                ),
            ));
        }
        None
    }

    pub fn with_limits(mut self, limits: Limits) -> Self {
        self.limits = limits;
        self
    }

    /// Run one call the model proposed. `&self` because a turn holds this for as long as its
    /// longest call while the operator's own run goes through the same runtime on another
    /// thread; the gate, the one `&mut` user, sits behind its own mutex.
    pub fn invoke(
        &self,
        turn_id: &str,
        call: &ToolCall,
        sink: &mut dyn ToolEventSink,
    ) -> ToolResult {
        self.invoke_from(turn_id, call, sink, std::time::Instant::now())
    }

    /// Run one call the model proposed at `proposed`: the round's start, so a call a barrier
    /// held knows how long it waited (R617).
    pub fn invoke_from(
        &self,
        turn_id: &str,
        call: &ToolCall,
        sink: &mut dyn ToolEventSink,
        proposed: std::time::Instant,
    ) -> ToolResult {
        self.run(turn_id, call, sink, true, Actor::Session, proposed)
    }

    /// Run one call the operator made, which the admission has already answered. The gate is not
    /// consulted: the call has been through the door, so there is nobody left to ask, and asking
    /// again would double-record the decision or let a model refuse the person's own act.
    pub fn invoke_operator(
        &self,
        turn_id: &str,
        call: &ToolCall,
        sink: &mut dyn ToolEventSink,
    ) -> ToolResult {
        self.run(
            turn_id,
            call,
            sink,
            false,
            Actor::Unsaid,
            std::time::Instant::now(),
        )
    }

    /// Run one call a person made at their own console: ungated like [`Self::invoke_operator`], and
    /// carrying that a person acted. That door is the daemon's own entry too, so a call that needs
    /// this fact must not go through it.
    pub fn invoke_as_person(
        &self,
        turn_id: &str,
        call: &ToolCall,
        sink: &mut dyn ToolEventSink,
    ) -> ToolResult {
        self.run(
            turn_id,
            call,
            sink,
            false,
            Actor::Person,
            std::time::Instant::now(),
        )
    }

    /// Bind a directory a `grant read` answer gave into this session's view, and the line the
    /// call's result carries. Read-only, through the one door `--grant-ro` takes: the boundary's
    /// argv is re-probed and the file tools' fence is told in the same step, so `read`, `ls` and
    /// `cat` reach it by the next call.
    ///
    /// A grant is the one door that only ADDS reach, and `ViewSpec::read_grant_adds_reach` is the
    /// one answer to whether this one does - the same predicate the card is built from. A binding
    /// that adds nothing is not made: a read-only bind over a writable path is what turned every
    /// write in a session's own workspace into `EROFS`, and the note has to say the view did not
    /// move rather than claim a mount nobody made. A WIDE view answers that question differently
    /// and must not be short-circuited by writability: it holds the machine already, and what a
    /// grant can still add there is a mask's hole (`config_dir::readable`), which is how a granted
    /// identity file inside `~/.config/letibot` shows through a mask present in every seat.
    fn bind_read_grant(&self, dir: &std::path::Path, why: &str) -> String {
        if self
            .backend
            .boundary()
            .is_some_and(|b| !b.view.read_grant_adds_reach(dir))
        {
            return format!(
                "`{}` is already in this session's view, so this answer added nothing there: the \
                 view is unchanged. `read`, `ls` and `cat` reach it as they did before, and no card \
                 asks about it again.",
                dir.display()
            );
        }
        match self.backend.grant_into_view(dir, false, why) {
            Ok(view) => format!(
                "`{}` is in this session's view READ-ONLY, by your answer: `read`, `ls` and `cat` \
                 reach it without another card. The view is now: {view}",
                dir.display()
            ),
            // A session with no boundary, or none whose view can be widened: the grant is kept and
            // the mount is not, and saying so is the difference between the two.
            Err(e) => format!(
                "`{}` was granted READ, and this session's backend could not bind it into the \
                 view, so nothing changed for this call: {e}",
                dir.display()
            ),
        }
    }

    /// Whether a call may run beside its neighbours in the round (R617).
    ///
    /// A call that WRITES is a barrier, and so is one whose tool declares itself `exclusive`, and
    /// an unknown name: two writes to one file, a write and the read beside it, or a tool that
    /// says its calls must not overlap cannot run at once. Everything else - reads, shell, session
    /// and network calls - shares the round's pool, so a slow `digest` no longer holds a `bash`.
    /// `[tools] parallel = false` is the whole off switch: every batch is then one call.
    pub fn runs_pooled(&self, call: &ToolCall) -> bool {
        if !self.parallel_reads {
            return false;
        }
        match self.registry.get(&call.name) {
            Some(tool) => !tool.exclusive() && tool.schema().access != Access::Write,
            None => false,
        }
    }

    /// Whether this tool keeps its own foreground clock (`bash`): its `holds` rule says when a
    /// call is moved to the background, so the round's own threshold leaves it alone (R617).
    pub fn owns_its_clock(&self, name: &str) -> bool {
        self.registry
            .get(name)
            .is_some_and(|t| t.holds(&serde_json::Value::Null).is_some())
    }

    /// A round split into batches, in call order: each run of pooled calls is one batch, and
    /// every other call is a batch of its own, so a barrier is waited for on both sides.
    pub fn batches(&self, calls: &[ToolCall]) -> Vec<std::ops::Range<usize>> {
        let mut out: Vec<std::ops::Range<usize>> = Vec::new();
        let mut open: Option<usize> = None;
        for (i, call) in calls.iter().enumerate() {
            if self.runs_pooled(call) {
                open.get_or_insert(i);
                continue;
            }
            if let Some(start) = open.take() {
                out.push(start..i);
            }
            out.push(i..i + 1);
        }
        if let Some(start) = open {
            out.push(start..calls.len());
        }
        out
    }

    /// Runs calls concurrently, at most [`POOL_WIDTH`] at once, and answers in call order with
    /// each call's start. Events reach `sink` on this thread as they happen, keyed by call id,
    /// so a head sees every call live while the rows still commit in model order.
    ///
    /// A stop that arrives mid-group takes the calls the pool has not started yet: they are
    /// answered as not run rather than started by a turn that has been told to end. The calls
    /// already running are joined, not abandoned - no read tool polls the backend's interrupt - so
    /// the group cannot outlive this call and every call the model made still has its row.
    pub fn invoke_pooled(
        &self,
        turn_id: &str,
        calls: &[ToolCall],
        sink: &mut dyn ToolEventSink,
    ) -> Vec<(ToolResult, std::time::Instant)> {
        self.invoke_pooled_from(turn_id, calls, sink, std::time::Instant::now())
    }

    /// [`Self::invoke_pooled`] for a round that knows when the model proposed its calls: a call
    /// the pool could not start at once reports the wait it had, and the tools whose budget
    /// counts from the proposal read it (R617).
    pub fn invoke_pooled_from(
        &self,
        turn_id: &str,
        calls: &[ToolCall],
        sink: &mut dyn ToolEventSink,
        proposed: std::time::Instant,
    ) -> Vec<(ToolResult, std::time::Instant)> {
        if calls.len() <= 1 {
            return calls
                .iter()
                .map(|c| {
                    let started = std::time::Instant::now();
                    (self.invoke_from(turn_id, c, sink, proposed), started)
                })
                .collect();
        }
        // Past the pool's width a call has no worker yet: it says what holds it before it waits.
        for (i, call) in calls.iter().enumerate().skip(POOL_WIDTH) {
            let ahead = calls[i % POOL_WIDTH].name.as_str();
            sink.emit(ToolEvent::Progress {
                turn_id: turn_id.to_string(),
                call_id: call.id.clone(),
                note: format!("queued behind {ahead}"),
            });
        }
        enum Msg {
            Event(ToolEvent),
            Done(usize, Box<ToolResult>, std::time::Instant),
        }
        struct Forward(std::sync::mpsc::Sender<Msg>);
        impl ToolEventSink for Forward {
            fn emit(&mut self, event: ToolEvent) {
                let _ = self.0.send(Msg::Event(event));
            }
        }
        let next = std::sync::atomic::AtomicUsize::new(0);
        let mut slots: Vec<Option<(ToolResult, std::time::Instant)>> =
            (0..calls.len()).map(|_| None).collect();
        std::thread::scope(|s| {
            let (tx, rx) = std::sync::mpsc::channel::<Msg>();
            for _ in 0..calls.len().min(POOL_WIDTH) {
                let tx = tx.clone();
                let next = &next;
                s.spawn(move || {
                    let mut fwd = Forward(tx.clone());
                    loop {
                        let i = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        let Some(call) = calls.get(i) else { break };
                        let started = std::time::Instant::now();
                        let stopped = self.not_started_if_stopped(turn_id, call, &mut fwd);
                        let r = match stopped {
                            Some(r) => r,
                            None => self.invoke_from(turn_id, call, &mut fwd, proposed),
                        };
                        let _ = tx.send(Msg::Done(i, Box::new(r), started));
                    }
                });
            }
            drop(tx);
            for msg in rx {
                match msg {
                    Msg::Event(e) => sink.emit(e),
                    Msg::Done(i, r, started) => slots[i] = Some((*r, started)),
                }
            }
        });
        slots
            .into_iter()
            .map(|s| s.expect("every pooled call answers before its worker exits"))
            .collect()
    }

    /// A call a round had queued when the operator stopped the turn: answered as not run, so a
    /// turn that ended begins no new work and every call the model made still has its row (R617).
    /// `None` while no stop is pending, and the caller runs its call.
    pub fn not_started_if_stopped(
        &self,
        turn_id: &str,
        call: &ToolCall,
        sink: &mut dyn ToolEventSink,
    ) -> Option<ToolResult> {
        if !self.backend.interrupt_requested() {
            return None;
        }
        let r = stopped_call(call);
        sink.emit(finished_event(turn_id, &r));
        Some(r)
    }

    /// A call the session refused before it reached the tool, answered as any early miss is: a
    /// failed result and its finished event, so a head closes the call it drew.
    pub fn refuse(
        &self,
        turn_id: &str,
        call: &ToolCall,
        sink: &mut dyn ToolEventSink,
        reason: String,
    ) -> ToolResult {
        let r = ToolResult::new(
            call.id.clone(),
            call.name.clone(),
            ToolOutcome::Failed {
                reason: reason.clone(),
            },
        )
        .with_payload(reason);
        sink.emit(finished_event(turn_id, &r));
        r
    }

    /// The body of both, with the gate the one thing that varies. A panic anywhere in the call —
    /// the gate, the tool, a plugin layer — is answered as this call's failure: unwinding out of
    /// here would end the thread the turn is waiting on, and the turn would then wait for a
    /// `ToolResult` that never comes. The one place a call becomes a result, so the one place
    /// this has to be caught.
    fn run(
        &self,
        turn_id: &str,
        call: &ToolCall,
        sink: &mut dyn ToolEventSink,
        gated: bool,
        actor: Actor,
        proposed: std::time::Instant,
    ) -> ToolResult {
        let answered = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            self.run_inner(turn_id, call, sink, gated, actor, proposed)
        }));
        let r = match answered {
            Ok(r) => r,
            Err(p) => self.panicked(turn_id, call, sink, p),
        };
        // The one place a call ends, so the one place the shown-lines ledger is made durable (R529):
        // a session that is resumed has to hold the lines it read, and a mark made inside a call that
        // then failed still happened.
        self.files.flush();
        r
    }

    /// That failure, said in the tool's own name. The panic's location went to stderr with the
    /// panic hook; what a log holds is which tool did it, and what the model reads is that this
    /// call has no result and the next one does.
    fn panicked(
        &self,
        turn_id: &str,
        call: &ToolCall,
        sink: &mut dyn ToolEventSink,
        p: Box<dyn std::any::Any + Send>,
    ) -> ToolResult {
        let said = p
            .downcast_ref::<&str>()
            .map(|s| (*s).to_string())
            .or_else(|| p.downcast_ref::<String>().cloned())
            .unwrap_or_else(|| "a panic with no message".to_string());
        eprintln!("  the tool `{}` panicked: {said}", call.name);
        let r = ToolResult::new(
            call.id.clone(),
            call.name.clone(),
            ToolOutcome::Failed {
                reason: format!("`{}` panicked", call.name),
            },
        )
        .with_payload(format!(
            "the tool `{}` panicked while it was running this call, so this call has no result\n\
             and nothing it was about to answer can be trusted: {said}\n\n\
             The session is still up: this call failed, and the next one runs as usual. Retry with \
             arguments that avoid the path that broke it, or report it as a bug in `{}`.",
            call.name, call.name
        ));
        sink.emit(finished_event(turn_id, &r));
        r
    }

    /// The call itself, run under the catch above.
    fn run_inner(
        &self,
        turn_id: &str,
        call: &ToolCall,
        sink: &mut dyn ToolEventSink,
        gated: bool,
        actor: Actor,
        proposed: std::time::Instant,
    ) -> ToolResult {
        // No stop check here: the flag is read, not taken, so it may be an earlier turn's stop
        // still in the queue. A call that is already under way lets its tool decide - `bash` ends
        // a turn-scoped run and leaves a background or kept one - and the round's queue is where
        // a call that never began is answered as not run (R617).
        let Some(schema) = self.registry.get(&call.name).map(|t| t.schema()) else {
            // An unknown tool name is a miss, and clause 1 applies to it: the model
            // gets the list it can choose from and the nearest thing to what it
            // asked for, in the same call.
            let names = self.registry.names();
            let near = nearest(&call.name, &names);
            let mut payload = format!("this session has these tools: {}", names.join(", "));
            if let Some(n) = near {
                payload.push_str(&format!("\nthe nearest to `{}` is `{n}`", call.name));
            }
            // A tool the build's fixed head announces on every seat, refused on THIS one: the
            // schema is the same bytes everywhere (R602), so the call reaches a seat that does not
            // hold it and is told that plainly rather than reading as the model's own mistake.
            if crate::head::is_head_tool(&call.name) {
                payload.push_str(&format!(
                    "\n\n`{}` is in this session's prompt head - every seat gets the same tool \
                     schemas - but this seat does not hold it: its role, a downgrade or a skill's \
                     `allowed-tools` narrowed the list. Nothing ran.",
                    call.name
                ));
            }
            // A writing seat with no shell is the coder: it writes a test and has nothing here
            // to run it, so the miss says where the command goes instead of stopping at the list.
            if call.name == "bash" && self.registry.get("write").is_some() {
                payload.push_str("\n\n");
                payload.push_str(NO_SHELL_HERE);
            }
            // An operator's verb reached for as a tool is a different miss from a misspelling: it is
            // a person's act, and the session's own door has another name (X24). Said with the verb
            // in the reason, so a model that only reads the outcome still learns where to go.
            let operator = crate::builtins::session_self::operator_verb_note(&call.name);
            if let Some(note) = &operator {
                payload.push_str("\n\n");
                payload.push_str(note);
            }
            let reason = match &operator {
                Some(note) => note.clone(),
                None => format!("no tool called `{}` is available here", call.name),
            };
            let r = ToolResult::new(
                call.id.clone(),
                call.name.clone(),
                ToolOutcome::Failed { reason },
            )
            .with_payload(payload);
            sink.emit(finished_event(turn_id, &r));
            return r;
        };

        // A grant taken back elsewhere leaves this view before anything else runs.
        let revoked = self
            .gate
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .view_revocations();
        for path in revoked {
            let _ = self.backend.revoke_from_view(&path);
        }

        // Clause 2, before anything else looks at the arguments.
        let (args, repairs) = match salvage(&call.arguments, &schema) {
            Ok(s) => (s.value, s.repairs),
            Err(e) => {
                let r = ToolResult::new(
                    call.id.clone(),
                    call.name.clone(),
                    ToolOutcome::Failed { reason: e.reason },
                )
                .with_payload(e.guidance);
                sink.emit(finished_event(turn_id, &r));
                return r;
            }
        };

        // A heredoc through `bash` is proposed as the write it is, before the gate: a file
        // written that way lands with no diff row, no ledger entry and no boundary question.
        // A plugin layer sees the call here too, and only on the gated path.
        let patched = if gated {
            match self.plugin_patch(call, &args) {
                Patch::None => None,
                Patch::Rewritten(r) => Some(r),
                Patch::Done(result) => {
                    sink.emit(finished_event(turn_id, &result));
                    return result;
                }
            }
        } else {
            None
        };
        let (call, args, schema) = match &patched {
            Some(r) => (&r.call, r.args.clone(), r.schema.clone()),
            None => (call, args, schema),
        };

        // On the gated path only. `! cat > f <<EOF` is a person's own act, already adjudicated
        // at the door, and rewriting what they typed would be this layer deciding their command
        // was not the command they meant.
        let rewritten = if gated {
            self.heredoc_rewrite(call, &args)
        } else {
            None
        };
        let (call, args, schema) = match &rewritten {
            Some(r) => (&r.call, r.args.clone(), r.schema.clone()),
            None => (call, args, schema),
        };

        // Clause 4: the gate is consulted only when the declared access is not read. What this
        // call amounts to can be narrower than the schema's class; a tool may not declare its
        // way past the gate, so the narrower answer is used only when it is less consequential.
        //
        // The one answer that is not narrower and is taken is `Exec` over `Network`: an MCP door
        // whose server is a process on this box is judged as a command here, not as a reach
        // outside it, and the schema cannot say which of its servers a call names.
        let declared = schema.access;
        let effective = self
            .registry
            .get(&call.name)
            .and_then(|t| t.access_for(&args))
            .filter(|a| {
                (a.is_unattended() && !declared.is_unattended())
                    || (*a == crate::schema::Access::Exec
                        && declared == crate::schema::Access::Network)
            })
            .unwrap_or(declared);
        // A call on the session's own resource goes to the gate by its own door: the tool has
        // resolved the handle against what this session holds, and the gate settles it with no
        // card. Nothing else about the call changes - the class is still the declared one.
        let own = gated
            && self
                .registry
                .get(&call.name)
                .is_some_and(|t| t.owns_target(self.backend.as_ref(), &args));
        // The line a `grant read` answer leaves on this call's result: the directory was bound
        // into this session's view before the call ran, and the model is owed that fact.
        let mut bind_note: Option<String> = None;
        if gated && !effective.is_unattended() {
            // The workspace, not the root: unconfined means `/`, which answers "is this inside
            // the boundary" and not "where is this session working", and this string is what the
            // head prints on the gate card. `root_path` and `describe` are the fallbacks.
            //
            // A PATH and nothing else. This string is also what a relative argument is joined to,
            // and a card that carried the machine in it - `/run/letibot/work (on xmg over ssh)` -
            // made every absolute argument read as outside the session's tree and every relative
            // one resolve to a directory that does not exist. The machine reaches the card through
            // the gate's own host label instead.
            let workspace = self
                .backend
                .workspace_path()
                .or_else(|| self.backend.root_path())
                .unwrap_or_else(|| self.backend.describe());
            let target_exists = args
                .get("path")
                .and_then(|v| v.as_str())
                .map(|p| self.backend.stat(p).is_some());
            // The code an interpreter was handed. Read here because this is where the backend
            // is, and through it, so a confined session reads its own copy rather than the
            // host's.
            let scripts = self.scripts_of(&args);
            let preview = self.preview_of(&schema.name, &args);
            let gate_call = GateCall {
                name: &schema.name,
                // The class this call is JUDGED at, which a tool may narrow - or, for an MCP
                // door, make stricter: a stdio server's call is a command on this box.
                access: effective,
                args: &args,
                turn_id,
                call_id: &call.id,
                workspace: &workspace,
                target_exists,
                scripts: &scripts,
                preview: &preview,
            };
            // A call behind a card another call raised says what holds it while it waits: the
            // lock is held across that answer, so a second gated call would sit `proposed` with
            // no reason on the row (R617).
            if gated && self.gate.try_lock().is_err() {
                sink.emit(ToolEvent::Progress {
                    turn_id: turn_id.to_string(),
                    call_id: call.id.clone(),
                    note: "waiting for another call's approval decision".to_string(),
                });
            }
            // The lock is the gate's and is held across the decision on purpose: a `/mode` typed
            // while a card is up must not move the gate out from under it. The ungated path
            // never reaches this line. The grant the answer bought is taken under the same lock,
            // so a second call's answer cannot be read as this one's.
            let (decision, read_grant) = {
                let mut gate = self.gate.lock().unwrap_or_else(|e| e.into_inner());
                let decision = if own {
                    gate.admit_own(&gate_call)
                } else {
                    gate.admit(&gate_call)
                };
                (decision, gate.read_grant_taken())
            };
            if let GateDecision::Refuse { outcome, tell } = decision {
                let r =
                    ToolResult::new(call.id.clone(), call.name.clone(), outcome).with_payload(tell);
                sink.emit(finished_event(turn_id, &r));
                return r;
            }
            // A directory the answer granted READ of goes into the view BEFORE the call runs, so
            // this command sees it; the same door a `--grant-ro` takes, so the argv and the file
            // tools' fence move together.
            if let Some((dir, why)) = read_grant {
                bind_note = Some(self.bind_read_grant(&dir, &why));
            }
            // The file can change while the gate is answering, so it is checked at the last
            // moment before the command starts. Only bodies that were read are re-read, and a
            // mismatch refuses rather than re-judging: a second pass is a decision nobody saw.
            if let Some(r) = self.script_changed_since_the_gate(&scripts) {
                let r = ToolResult::new(call.id.clone(), call.name.clone(), r.0).with_payload(r.1);
                sink.emit(finished_event(turn_id, &r));
                return r;
            }
        }

        // From the start, as a head's clock reads it: a decision wait is not running time.
        let ran = std::time::Instant::now();
        sink.emit(ToolEvent::Started {
            turn_id: turn_id.to_string(),
            call_id: call.id.clone(),
            name: schema.name.clone(),
            access: schema.access,
            holds: self.registry.get(&call.name).and_then(|t| t.holds(&args)),
        });

        // A tree this call makes ITSELF is the session's own work, not a widening to ask about: a
        // `git worktree add` inside a place the session can write left a directory that did not
        // exist before the call, and every path under it was refused afterwards. Watched from
        // before the call to after it, so what appeared is known to be this command's.
        let created = (gated && schema.name == "bash")
            .then(|| self.created_watch(&args))
            .flatten();

        let invocation = {
            let tool = self
                .registry
                .get(&call.name)
                .expect("the schema was found a moment ago");
            let mut ctx = InvokeCtx {
                backend: self.backend.as_ref(),
                spiller: &self.spiller,
                files: &self.files,
                limits: self.limits,
                turn_id,
                call_id: &call.id,
                sink,
                operator_waiting: self.operator_waiting.as_ref(),
                completion_delivered: self.completion_delivered.as_ref(),
                completion_wanted: self.completion_wanted.as_ref(),
                completion_read: self.completion_read.as_ref(),
                job_fates: self.job_fates.as_ref(),
                operator_runs: self.operator_runs.as_ref(),
                job_sweeps: self.job_sweeps.as_deref(),
                // The operator's own run, and only it. `run`'s flag is the whole distinction
                // between the two entries; see `InvokeCtx::tty`.
                tty: !gated,
                actor,
                gate: gated.then_some(self.gate.as_ref()),
                plan_open: self
                    .registry
                    .get("todo_write")
                    .and_then(|t| t.open_plan())
                    .unwrap_or(false),
                writes_with: WritesWith::of(&self.registry),
                seat: Seat::of_registry(&self.registry),
                child: self.child,
                one_shot: self.one_shot,
                provenance: self.provenance.as_deref(),
                recall: self.recall.as_deref(),
                host_seat: self.host_seat.as_deref(),
                perimeter: self.perimeter.as_deref(),
                ssh_calls: &self.ssh_calls,
                started: std::time::Instant::now(),
                queued: proposed.elapsed(),
            };
            tool.invoke(&mut ctx, &args)
        };

        // A path the boundary hid is a question, not a dead end. The decision is the gate's, so
        // it lands in the corpus, and an approval re-probes the boundary for the NEXT call; this
        // one is not retried, because its output is already written.
        let mut invocation = invocation;
        // One line, on the result, saying what the row is. The model called `bash` and the
        // transcript says `write`; a difference it cannot account for is one it reads as a
        // harness bug and works around.
        if let Some(r) = &patched {
            invocation = invocation.with_note(r.note.clone());
        }
        if let Some(r) = &rewritten {
            invocation = invocation.with_note(r.note.clone());
        } else if gated && schema.name == "bash" {
            // The near miss: still a file's contents written through a heredoc, and still no
            // diff and no record, so the row names the tools that would have produced both. Only
            // the ones this seat has: advice it cannot take is not advice.
            if let Some(nudge) = args
                .get("command")
                .and_then(|v| v.as_str())
                .and_then(|c| crate::heredoc::nudge(c, WritesWith::of(&self.registry)))
            {
                invocation = invocation.with_note(nudge);
            }
        }
        // What the answer granted, beside the near-miss nudge and after it: the directory is
        // already in the view this call ran in, so it is a fact about the result, not advice.
        if let Some(note) = bind_note {
            invocation = invocation.with_note(note);
        }
        // What this command left on the host that was not there before it: the session's own
        // work, bound into the view without a card. Before the view asks below, so a path it
        // created is already in the view and never becomes a question.
        if let Some(watch) = created {
            invocation = self.own_created(invocation, watch, &schema.name);
        }
        if !invocation.needs_in_view.is_empty() {
            let asked: Vec<crate::view::ViewAsk> = std::mem::take(&mut invocation.needs_in_view);
            for ask in asked {
                let path = ask.path;
                // An operator's own call does not raise a view-grant card: its whole ruling is
                // nobody left to ask. Nothing is lost, because `bash` has already put the same
                // finding in its notes, so the row still names what the boundary hid.
                if !gated {
                    continue;
                }
                let (answer, by, root) = {
                    let mut gate = self.gate.lock().unwrap_or_else(|e| e.into_inner());
                    let answer = gate.grant_view(&path, &schema.name, ask.access);
                    let by = gate.view_answered_by();
                    // The tree the answer granted, when that was the folder rung: the note names
                    // what was granted, not the file that happened to ask for it.
                    let root = gate.view_granted_root();
                    (answer, by, root)
                };
                match answer {
                    ViewGrant::Refused(why) => {
                        invocation.notes.push(format!(
                            "`{}` was NOT granted into this session's view: {why}",
                            path.display()
                        ));
                    }
                    ViewGrant::NotAsked => {}
                    // Both answers bind the path into THIS session's view, and only the note
                    // differs: `Covered` is a grant the tree already holds, so no card was raised.
                    granted @ (ViewGrant::Granted { .. } | ViewGrant::Covered { .. }) => {
                        let writable = granted.writable().unwrap_or(false);
                        // The model must not read a model's grant as a person's consent.
                        let how = match (&granted, by.as_deref()) {
                            (ViewGrant::Covered { .. }, _) => {
                                "by a grant this session's tree already holds".to_string()
                            }
                            (_, Some(by)) if by.starts_with(crate::grant_ledger::SHADOW_BY) => {
                                format!("by the main session's shadow (`{by}`), not by a person")
                            }
                            _ => "by your answer".to_string(),
                        };
                        let granted_at = root.as_deref().unwrap_or(&path);
                        let note = match self.backend.grant_into_view(
                            granted_at,
                            writable,
                            &format!("granted mid-session for `{}`", schema.name),
                        ) {
                            Ok(view) => format!(
                                "`{}` is now in this session's view{} {how}. The command above \
                                 already ran without it — run it again and it will see the path. \
                                 The view is now: {view}",
                                granted_at.display(),
                                if writable {
                                    ", writable"
                                } else {
                                    ", read-only"
                                },
                            ),
                            Err(e) => format!(
                                "`{}` was approved but could not be bound into the view, \
                                 so nothing changed: {e}",
                                path.display()
                            ),
                        };
                        invocation.notes.push(note);
                    }
                }
            }
        }

        // The plugin layer's look at the output, BEFORE the spill: the digest is what the budget
        // is spent on (X26, §4.5), so a layer that shortens a transcript is shortening what the
        // model holds rather than what the store keeps.
        if let Some(digest) = self.digested(&schema.name, &args, &invocation.payload) {
            let was = invocation.payload.len();
            invocation.notes.push(format!(
                "digested by plugin {}: {was} bytes of output became {}",
                digest.by,
                digest.payload.len()
            ));
            invocation.payload = digest.payload;
        }

        // Clause 5, on every payload and not only the ones somebody remembered. The budget
        // bounds the tool's output; the envelope and the `[note]` lines are the harness's own
        // bytes, bounded by construction, and are added after.
        //
        // Masked before the spill, which writes these bytes to a file. A redaction, not a
        // boundary: the file a tool read still holds the token, and an encoding walks past it.
        //
        // The list is read off the BACKEND rather than off the snapshot taken at open: the first
        // `bash` call of a session is what loads a project's `.env`, so a value that arrived
        // mid-session has to mask the very result that carries it.
        let secret = self.masking_secret();
        if !secret.0.is_empty() {
            invocation.payload = secret.mask_str(&invocation.payload);
        }
        let produced = invocation.payload.len();
        let (payload, spill) = self.spiller.apply(
            invocation.payload,
            &SpillContext {
                tool: &schema.name,
                args: &args,
                bytes: produced,
            },
        );

        // A repair is said to the model once per session per KIND, not only the envelope's: a
        // model that keeps a habit is not helped by hearing of it every call. `repairs` still
        // carries every one, for the head and the metrics.
        let repairs_told = {
            let mut told = self.repairs_told.lock().unwrap_or_else(|e| e.into_inner());
            repairs
                .iter()
                .map(|r| r.code)
                .filter(|c| !told.insert(*c))
                .collect()
        };
        let result = ToolResult {
            call_id: call.id.clone(),
            name: call.name.clone(),
            outcome: invocation.outcome,
            payload,
            repairs_told,
            repairs,
            notes: invocation.notes,
            spill,
            // Never spilled and never truncated: this is the head's copy, not the
            // model's, and clause 5 bounds what goes into the prompt. A head that
            // was handed half a file could not draw a diff at all.
            edits: invocation.edits,
            // Carried through untouched, and deliberately not spilled or truncated. The spill
            // path bounds what goes into the prompt, and an image is bounded by its own format;
            // a truncated base64 is not a smaller picture, it is a corrupt one.
            media: invocation.media,
            ran_ms: Some(ran.elapsed().as_millis() as u64),
        };
        sink.emit(finished_event(turn_id, &result));
        result
    }

    /// The transcript row for a finished call. The payload is the rendered result, envelope
    /// included, because that is the byte sequence the next prompt replays. The row also
    /// carries the bounded edit excerpts: they are what a store persists and a resumed head replays.
    pub fn transcript_item(result: &ToolResult) -> TranscriptItem {
        TranscriptItem::ToolResult {
            call_id: result.call_id.clone(),
            name: result.name.clone(),
            outcome: result.outcome.clone(),
            payload: result.render(),
            edits: bounded_edits(result),
            origin: None,
            // Carried whole, and the difference from `bounded_edits` is the design: an edit
            // excerpt is bounded because a head only draws it, while an image is sent, and a
            // bounded image is a truncated data URI the server refuses or renders as garbage.
            media: result.media.clone(),
            ran_ms: result.ran_ms,
            // The daemon fills it: the runtime's gate does not see the settled record.
            decision: None,
            blobs: Vec::new(),
        }
    }
}

/// Run ONE tool with no session behind it: no gate, no ledger, no scratchpad, no events.
///
/// This is what `letibot-mcp web` calls to serve `web_search` and `web_fetch` to a foreign client.
/// `Tool::invoke` is the code that runs, over the [`crate::backend::Detached`] backend, so an
/// answer here cannot drift from a turn's: only the context behind it is thinner.
pub fn standalone(tool: &dyn Tool, call_id: &str, args: &Value) -> ToolResult {
    let backend = crate::backend::Detached;
    let spiller = Spiller::unset();
    let files = crate::files::FileLedger::new();
    let mut sink = crate::events::NullToolSink;
    let ssh_calls: std::sync::Mutex<Vec<crate::exec::predicate::SshCall>> = Default::default();
    let name = tool.schema().name;
    let invocation = {
        let mut ctx = InvokeCtx {
            backend: &backend,
            spiller: &spiller,
            files: &files,
            limits: Limits::default(),
            turn_id: "standalone",
            call_id,
            sink: &mut sink,
            operator_waiting: None,
            completion_delivered: None,
            completion_wanted: None,
            completion_read: None,
            job_fates: None,
            operator_runs: None,
            job_sweeps: None,
            tty: false,
            actor: Actor::Session,
            gate: None,
            plan_open: false,
            writes_with: WritesWith {
                edit: false,
                write: false,
            },
            seat: Seat::default(),
            child: false,
            one_shot: false,
            provenance: None,
            recall: None,
            host_seat: None,
            perimeter: None,
            ssh_calls: &ssh_calls,
            started: std::time::Instant::now(),
            queued: std::time::Duration::ZERO,
        };
        tool.invoke(&mut ctx, args)
    };
    let mut result = ToolResult::new(call_id, name, invocation.outcome);
    result.payload = invocation.payload;
    result.notes = invocation.notes;
    result.edits = invocation.edits;
    result.media = invocation.media;
    result
}

/// The excerpts both the [`ToolEvent::Finished`] and the transcript row carry: three lines of
/// context either side of the change, four hundred lines the cap, so the cost is known here
/// and not a property of whatever file the model chose. One bound, two carriers.
fn bounded_edits(r: &ToolResult) -> Vec<crate::edit::ToolEditExcerpt> {
    r.edits.iter().map(|e| e.excerpt(3, 400)).collect()
}

/// What a pooled call that never ran answers: the operator stopped the turn while its group was
/// still in flight. A result rather than a silence, because the model made the call and the next
/// round would otherwise read as one nothing answered.
fn stopped_call(call: &ToolCall) -> ToolResult {
    ToolResult::new(
        call.id.clone(),
        call.name.clone(),
        ToolOutcome::NotRun {
            why: "the operator stopped this turn before this call started, so nothing ran".into(),
        },
    )
    .with_payload(
        "this call did not run: the operator stopped the turn while this round's calls were in \
         flight. Nothing it would have read or changed was touched."
            .to_string(),
    )
}

fn finished_event(turn_id: &str, r: &ToolResult) -> ToolEvent {
    let rendered = r.render();
    ToolEvent::Finished {
        turn_id: turn_id.to_string(),
        call_id: r.call_id.clone(),
        outcome: r.outcome.clone(),
        payload_digest: payload_digest(&rendered),
        inline_bytes: rendered.len() as u64,
        full_bytes: r
            .spill
            .as_ref()
            .map(|s| s.full_bytes as u64)
            .unwrap_or(rendered.len() as u64),
        spill: r.spill.as_ref().map(|s| s.hash.clone()),
        repairs: r.repairs.len() as u32,
        edits: bounded_edits(r),
    }
}

/// The nearest known name, by a cheap edit distance. Used only to *suggest*.
fn nearest(want: &str, have: &[String]) -> Option<String> {
    have.iter()
        .map(|h| (distance(want, h), h))
        .filter(|(d, h)| *d <= h.len().max(want.len()) / 2)
        .min_by_key(|(d, _)| *d)
        .map(|(_, h)| h.clone())
}

fn distance(a: &str, b: &str) -> usize {
    let a: Vec<char> = a.chars().collect();
    let b: Vec<char> = b.chars().collect();
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    let mut cur = vec![0usize; b.len() + 1];
    for i in 1..=a.len() {
        cur[0] = i;
        for j in 1..=b.len() {
            let cost = usize::from(a[i - 1] != b[j - 1]);
            cur[j] = (prev[j] + 1).min(cur[j - 1] + 1).min(prev[j - 1] + cost);
        }
        std::mem::swap(&mut prev, &mut cur);
    }
    prev[b.len()]
}

/// The repairs a result carries, as one line for a head.
pub fn repair_summary(repairs: &[Repair]) -> String {
    repairs
        .iter()
        .map(|r| r.code)
        .collect::<Vec<_>>()
        .join(", ")
}

#[cfg(test)]
mod tests;
