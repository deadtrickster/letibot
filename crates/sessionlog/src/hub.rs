//! Fan-out, attach, resync, and the serialized command queue. The daemon alone reads the model
//! stream; heads read the log. The pane's byte stream never enters the log. One queue per
//! session, so its turn thread is the only writer to its transcript.

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Condvar, Mutex};

use letibot_transcript::TranscriptItem;

use crate::cursor::{Batch, ReadMark};
use crate::event::{Envelope, SessionEvent, rides_announcement};
use crate::log::{LogBounds, SessionLog};
use crate::protocol::{
    Ack, Caps, REJECT_READ_ONLY, REJECT_STALE_SEQ, REJECT_UNKNOWN_DECISION, ServerFrame,
};
use crate::scrub::{ScrubReport, StoredProjection, scrub_replay};
use crate::view::{SessionView, SettledDecision, Snapshot, ViewBounds};

/// What a head gets from one wait.
#[derive(Debug, Clone, PartialEq)]
pub enum Delivery {
    /// Events, in seq order, contiguous with the last delivery.
    Events(Batch),
    /// Frames that are not the record: the pane's byte stream, and anything else that belongs to
    /// this connection now rather than to the conversation.
    Frames(Vec<ServerFrame>),
    /// This head fell behind, or asked. Not an error: reset to the snapshot and continue
    /// from `snapshot.seq + 1`.
    Resync {
        reason: String,
        dropped: u64,
        snapshot: Box<Snapshot>,
        scrubbed: ScrubReport,
    },
    /// The daemon is shutting down, and everything queued for this head has already been
    /// delivered. That second half is why a head can stop on this rather than on a timer.
    Closed,
}

/// The answer to ATTACH.
#[derive(Debug, Clone, PartialEq)]
pub struct Attached {
    pub head_id: String,
    pub dropped: u64,
    /// `Some` for a snapshot attach or a demoted resume.
    pub snapshot: Option<Snapshot>,
    /// `Some` for a resume served from the scrollback.
    pub resumed_from: Option<u64>,
    /// What the replay scrub stripped. The daemon's half of "report what was
    /// filtered".
    pub scrubbed: ScrubReport,
    /// The gap, already scrubbed, for a resume. Empty for a snapshot attach.
    pub backlog: Vec<Envelope>,
}

/// The daemon's own name in a submit: no head can have it, because a head's id comes from
/// the `Hello` this hub mints and is never NUL-prefixed. [`Hub::submit`] admits it for an
/// [`CommandKind::Interrupt`] and a relayed [`CommandKind::Message`], and for nothing else.
pub const DAEMON_SUBMITTER: &str = "\0daemon";

/// How many unread side frames one head may hold before a pane's oldest bytes are dropped. The
/// bytes come from a process painting a screen, so a head that has stopped reading must not grow
/// without a bound.
const MAX_SIDE: usize = 256;

/// Queue `frame` on a head's side channel. A `Settings` frame is a latest value: it replaces the
/// one still queued. A full queue drops its oldest `TermOutput`, never a fact or a card.
fn side_push(side: &mut VecDeque<ServerFrame>, frame: ServerFrame) {
    if matches!(frame, ServerFrame::Settings { .. }) {
        side.retain(|f| !matches!(f, ServerFrame::Settings { .. }));
    }
    if side.len() >= MAX_SIDE {
        let at = side
            .iter()
            .position(|f| matches!(f, ServerFrame::TermOutput { .. }))
            .unwrap_or(0);
        side.remove(at);
    }
    side.push_back(frame);
}

/// How many handed-on commands a hub remembers to refuse a second hand-on of the same one.
const HANDED_ON_KEPT: usize = 64;

/// How long a prompt's ack waits for the journal to save it. Past it the ack says not saved: the
/// daemon can exit before a retried save lands.
const SUBMIT_SAVE_WAIT: std::time::Duration = std::time::Duration::from_secs(1);

/// How long a close waits for the journal's last save, inside the daemon's exit grace. The WHOLE
/// close shares it, not each hub: a daemon holding N sessions exits on one grace.
pub(crate) const CLOSE_SAVE_WAIT: std::time::Duration = std::time::Duration::from_secs(2);

/// A mutating command, after validation, waiting for the session's single command worker:
/// commands are serialized on a per-session queue.
#[derive(Debug, Clone, PartialEq)]
pub struct QueuedCommand {
    pub head_id: String,
    pub identity: String,
    pub client_request_id: String,
    /// The log's head seq when the command was accepted.
    pub at_seq: u64,
    /// When the command was accepted, wall-clock ms, so the worker can say how long it sat in
    /// the queue - a stall behind a store read is unreadable without this number.
    pub enqueued_ms: u64,
    pub kind: CommandKind,
}

impl QueuedCommand {
    /// Who sent this command when it was not the operator: a prompt's named sender, or the
    /// connection's identity when that is a program's (see [`crate::is_agent_identity`]). Read for
    /// every kind, so a slash, a skill or a todo answer from a bridge is never the operator's.
    pub fn peer(&self) -> Option<String> {
        let from = match &self.kind {
            CommandKind::Prompt { from, .. } => from.clone(),
            _ => None,
        };
        from.filter(|f| !f.trim().is_empty()).or_else(|| {
            crate::is_agent_identity(&self.identity).then(|| self.identity.trim().to_string())
        })
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum CommandKind {
    Prompt {
        text: String,
        /// The chips the operator put in the composer, carried as the frame sent them. Converted
        /// at the turn's own seam, so a provider never sees a head's shape.
        attachments: Vec<crate::protocol::Attachment>,
        /// What the operator pointed at in an editor, rendered by the daemon into one user part
        /// after their words. It rides the command and the journal, so a prompt queued across a
        /// daemon restart still carries what the operator was looking at.
        context: Option<crate::protocol::EditorContext>,
        /// The agent or program that sent it, `cc@rano`. `None` is the operator. See
        /// [`QueuedCommand::peer`] for the reading every consumer uses.
        from: Option<String>,
        /// `Queue` is not taken by a running turn's steering: it waits for the worker, which opens
        /// a turn for it after the current one ends.
        delivery: crate::protocol::PromptDelivery,
    },
    /// Compact the session: one summary turn, then the history is replaced by that summary
    /// through a transcript fork. Queued like a prompt because it is a turn, and accepted on
    /// a stale `expected_seq` because a head that asked while the screen moved still meant it.
    Compact,
    /// Rebuild this conversation's prompt from the tools seated now, forking it onto the new
    /// prefix as a compaction forks onto a new base.
    Reseat {
        /// Summarise as well as re-seating. The default is to carry every item
        /// across. See `ClientFrame::ReseatSession`.
        summarise: bool,
    },
    /// Record the operator's choice to re-seat this session at its next compaction, instead of
    /// running now. The stale prompt waits for the fold that rebuilds it anyway.
    ReseatAtCompaction,
    Interrupt {
        reason: String,
        /// WHO asked for it, as the door that took the frame knew - see [`crate::stop::StopCause`].
        /// Carried rather than inferred: the head's own client-request id is `h<n>-<m>` and names
        /// no door, and a slot's memory of a stop is missing for a child nobody holds.
        by: crate::stop::StopCause,
    },
    /// A parent speaking to one of its own subagents while that child is in flight: a live
    /// correction delivered into the turn already running.
    Message {
        from: String,
        text: String,
        /// The `pending_intent` row this message is the delivery of, when the sender wrote one
        /// (`task_message` does): the row the recipient's harness marks in the commit that stores
        /// these words. `None` for a message nothing durable stands behind.
        intent: Option<i64>,
    },
    /// A head asked to move the running command to the background. The exec backend's wait
    /// loop acts on it, already blocked where the worker cannot reach; the frame rides the
    /// queue only so the between-turns case is announced rather than dropped.
    Promote,
    /// Move this session's project to a named point (`allow-all`, `writes-allowed`, an
    /// opencode name...), persisted in the mode store. Queued like everything else, but
    /// unlike a prompt it starts no turn.
    Mode {
        name: String,
        /// Carried from the frame: the operator confirmed an unconfined `allow-all`. Not
        /// defaulted, so every construction site has to say which one it means.
        consented: bool,
    },
    /// A head asks for the point that needs a person. Not [`CommandKind::Mode`] with
    /// `consented: false`: that command means *set it*, and this one only asks.
    ModeConfirm {
        name: String,
        /// Who is asking, in the seat's own spelling, empty for a head that is not a seat. The seat
        /// that started the session may restore a confirmed `allow-all`; not trusted on its word -
        /// `Harness::restored_allow_all` checks it against the session's row.
        seat: String,
    },
    /// A person's answer to that ask, from the head the card was sent to: accepted only while
    /// the request is open and only from that head.
    ModeConsent { req_id: String, yes: bool },
    /// The asker takes its own [`CommandKind::ModeConfirm`] back, by the `client_request_id` it
    /// sent that ask under, because it stopped waiting. A refusal: the ask is closed and nothing
    /// is applied. An ask still in this queue never reaches a card ([`Hub::submit`]).
    ModeWithdraw { ask: String },
    /// An operator's own call, admitted before it runs. It carries what the daemon needs to write
    /// the admission as a person's act.
    OperatorCall {
        call_id: String,
        name: String,
        arguments: String,
        /// The head that asked. Becomes the `who` in `human:<who>` and in the row's
        /// `CallOrigin`, so the two records name the actor the same way.
        who: String,
        /// Who runs it: `true` is the daemon, through the tool this session already seats;
        /// `false` is the head, which then sends `OperatorResult`. Carried unchanged so the
        /// admission and the execution cannot disagree about which it was.
        execute: bool,
    },
    /// What that call produced: appends the `ToolResult` row with its `origin` set.
    OperatorResult {
        call_id: String,
        outcome: letibot_transcript::ToolOutcome,
        payload: String,
    },
    /// The operator's own shell line: a `!` command, run by the daemon. Not the door: that frame
    /// names a tool the head has, and this one is the daemon's own.
    OperatorShell {
        /// The line as submitted, `!` first, already re-checked at the frame.
        line: String,
        /// The head that asked. Becomes the `who` in `CallOrigin::Operator`, so the row and the
        /// door's rows name the actor the same way.
        who: String,
    },
    /// The operator handed this session one skill's body: `/skills NAME`, and the pane's Enter. It
    /// carries the name and what the body is.
    LoadSkill {
        /// The skill, as `ServerFrame::Skills` listed it.
        name: String,
        /// What followed the name on the operator's line: their own prompt, in the same turn.
        then: String,
    },
    /// What the operator's own shell line produced, back from the run's own thread, so the rows
    /// are written where the turn that ran it can see them.
    OperatorShellResult {
        /// The line as submitted, verbatim - the `User` row's text.
        line: String,
        /// Who asked, as [`CommandKind::OperatorShell`] carried it. Becomes the `who` in
        /// `CallOrigin::Operator` and the identity the daemon's own log names.
        who: String,
        /// The call id the worker minted (`bang-<n>`), so the row is the one the run was
        /// started for and no other.
        call_id: String,
        outcome: letibot_transcript::ToolOutcome,
        /// What the model will read, already rendered and capped by the runtime's own spill
        /// policy.
        payload: String,
        /// The spill half, when there was one: the two numbers the worker's size note names,
        /// carried rather than recomputed - a second implementation of the cap is a second
        /// answer.
        spill: Option<ShellSpill>,
    },
    /// A slash command for the daemon: `flowy ...`, `models ...`.
    Slash { line: String },
    /// Read a window of one background job's output, for a head's jobs pane. A command rather
    /// than a request-answered frame, because it reaches the worker that owns the exec host.
    ReadJobOutput { job: String, offset: u64 },
    /// A head took its queued prompts back - the operator pulled the line into the composer to
    /// edit it. The running turn's steering poll drops the held text with it; between turns it
    /// is a no-op, because a prompt that got this far is about to run as its own turn.
    WithdrawPrompts,
    /// Take ONE named row back off the queue before its turn starts: the head-api queue route's
    /// door. Handled at submit and never queued itself - a row still waiting is simply removed,
    /// a row already taken answers `Rejected`.
    WithdrawPrompt { target: String },
    /// The operator's half of the todo board, replaced wholesale, plus the state moves they asked
    /// for on rows that are not theirs.
    SetOperatorTodos {
        items: Vec<crate::event::TodoEntry>,
        moved: Vec<crate::event::TodoState>,
    },
    /// A driving head's rows, upserted under its handle in the order given.
    DriverTodos {
        from: String,
        rows: Vec<crate::event::TodoState>,
    },
    /// A head settled an open request; which kind is [`Reply`]. One variant rather than two
    /// because every consumer that only cares that an answer arrived destructures with `..`,
    /// so a second variant would silently skip those arms.
    Answer { req_id: String, reply: Reply },
    /// The operator answered the question a todo row waits on. Not an answer to a card: nothing
    /// is blocked on this one, the row simply becomes due.
    AnswerTodo {
        content: String,
        question: String,
        answer: crate::question::QuestionAnswer,
    },
}

/// The spill half of a finished operator run, as the size note needs it: how much the command
/// produced in full, and the hash that names the spill.
#[derive(Debug, Clone, PartialEq)]
pub struct ShellSpill {
    /// What the command produced in full, before the inline cap.
    pub full_bytes: usize,
    /// The locator, as `read_spill hash=...` spells it.
    pub hash: String,
}

/// What a head sent back, and the two things it can be. A permission and a question are one
/// mechanism differing in `kind`, so this is that difference made a type: one `req_id`, two
/// payloads, and no way to pass one where the other is read.
#[derive(Debug, Clone, PartialEq)]
pub enum Reply {
    /// An adjudication grant or denial, by option id - `AllowOnce`, `RejectOnce`
    /// and the rest live behind that id.
    Permission {
        option_id: String,
        /// The operator's own glob for an *always allow*, when they typed one. `None` means
        /// use the pattern derived from the call, never *match nothing*.
        pattern: Option<String>,
        /// What the operator wants the model told, for `deny_and_tell`. `None` on every other option,
        /// and required on that one.
        note: Option<String>,
        /// A chat head relayed this for a person without an owner's token: `pattern` may narrow
        /// the rule derived from the call and never widen it. Only a chat head's answer keeps it.
        bounded: bool,
    },
    /// A person's answer to a question: a choice, a note on it, or typed text. Deliberately
    /// not expressed with [`crate::event::OptionKind`] - see `question.rs`.
    Question(crate::question::QuestionAnswer),
}

impl Reply {
    /// For the `CommandIssued` announcement and the counters.
    pub fn as_str(&self) -> &'static str {
        match self {
            Reply::Permission { .. } => "permission",
            Reply::Question(_) => "question",
        }
    }
}

/// A head command the daemon can answer while a turn holds the session's own reader: the
/// handler is offered a just-queued command and removes it from the queue when it answers.
pub trait HeadCommandSink: Send + Sync {
    /// Offer a queued command while a turn is running. True when this sink took and answered it.
    fn offer(&self, cmd: &QueuedCommand) -> bool;
}

/// Where an answer goes when somebody is blocked waiting for it. The command queue is the wrong
/// door: the thread that would drain it is the one blocked.
pub trait AnswerSink: Send + Sync {
    /// Deliver an answer to whoever is waiting for `req_id`, and say whether anybody was. `false`
    /// means the answer reached nobody: the hub refuses it to the head, with [`Self::expired`]'s
    /// sentence when a deadline closed the ask first, and never announces it as made.
    fn answer(&self, req_id: &str, identity: &str, reply: &Reply) -> bool;

    /// Why an answer to `req_id` is late, when this sink waited on it and its deadline passed
    /// first: when it expired and what the asker was told, beginning with
    /// [`crate::protocol::REJECT_EXPIRED_DECISION`]. `None` for any other id - never asked here,
    /// still open, or answered in time.
    fn expired(&self, _req_id: &str) -> Option<String> {
        None
    }

    /// An interrupt arrived: stop waiting for anything still open. A waiter woken this way has not
    /// been answered, and reports that rather than a made-up reply.
    fn cancel(&self, why: &str);

    /// For the startup disclosure and `EXPLAIN`: who can actually answer here.
    fn describe(&self) -> String;
}

/// An answer on its way to whoever waits on it, carried out of the hub's lock: the sink takes its
/// own mutex and a relay reaches another hub, and what it says decides the head's reply.
struct ToWaiter {
    sink: Arc<dyn AnswerSink>,
    req_id: String,
    reply: Reply,
    by: String,
    head_id: String,
    client_request_id: String,
    expected_seq: u64,
    at_seq: u64,
    note: String,
    verb: &'static str,
}

impl CommandKind {
    /// The command's one-word name, as the daemon's log and a refusal's sentence spell it.
    pub fn verb(&self) -> &'static str {
        match self {
            CommandKind::Prompt { .. } => "prompt",
            CommandKind::Compact => "compact",
            CommandKind::Reseat { .. } => "reseat",
            CommandKind::ReseatAtCompaction => "reseat-at-compaction",
            CommandKind::Interrupt { .. } => "interrupt",
            CommandKind::Message { .. } => "message",
            CommandKind::Answer { .. } => "answer",
            CommandKind::AnswerTodo { .. } => "answer-todo",
            CommandKind::Mode { .. } => "mode",
            CommandKind::ModeConfirm { .. } => "mode-confirm",
            CommandKind::ModeConsent { .. } => "mode-consent",
            CommandKind::ModeWithdraw { .. } => "mode-withdraw",
            CommandKind::Slash { .. } => "slash",
            CommandKind::ReadJobOutput { .. } => "read-job-output",
            CommandKind::OperatorCall { .. } => "operator-call",
            CommandKind::OperatorResult { .. } => "operator-result",
            CommandKind::OperatorShell { .. } => "operator-shell",
            CommandKind::LoadSkill { .. } => "load-skill",
            CommandKind::OperatorShellResult { .. } => "operator-shell-result",
            CommandKind::WithdrawPrompts => "take-back",
            CommandKind::WithdrawPrompt { .. } => "take-back-one",
            CommandKind::SetOperatorTodos { .. } => "operator todos",
            CommandKind::DriverTodos { .. } => "driver todos",
            CommandKind::Promote => "promote",
        }
    }
}

/// What one session's hub holds, for the daemon's memory census: every number is something a
/// bound here claims to keep.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HubCensus {
    pub session_id: String,
    pub log_events: usize,
    pub log_bytes: usize,
    pub log_bound_bytes: usize,
    pub view: crate::view::ViewCensus,
    pub heads: usize,
    /// The longest queue any head has, and the bound it is held to.
    pub head_queue_max: usize,
    pub head_queue_bound: usize,
    pub head_side_max: usize,
    pub commands: usize,
    pub operator_calls: usize,
    pub secrets: usize,
    pub screens: usize,
    /// What this session's HARNESS holds - the half of a session's cost that is not on the
    /// hub at all. See [`Footprint`]; all zeroes for a hub nobody registered one on.
    pub footprint: Footprint,
}

/// What one session's harness holds in memory: the biggest per-session structures are on the
/// far side of the wire, so the census asks the harness for its own numbers.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Footprint {
    /// Rows the in-memory transcript holds.
    pub items: usize,
    /// Bytes of TEXT those rows carry - [`letibot_transcript::TranscriptItem::bytes`].
    pub items_text_bytes: usize,
    /// Bytes the prompt's tokens hold: the ledger region's mapped capacity and the late block's.
    pub ledger_region_bytes: usize,
    /// Tokens the prompt holds: the stable prefix, the late block and the item rows.
    pub ledger_tokens: usize,
    /// Bytes of text the authorisation trail holds.
    pub trail_bytes: usize,
    /// Utterances the authorisation trail holds.
    pub trail_utterances: usize,
    /// The ceiling this session's harness states for [`total`](Self::total): the window's
    /// arithmetic, or a flat tripwire for a session with no window.
    pub ceiling_bytes: usize,
}

impl Footprint {
    /// The three byte terms, summed. See the type's table for what each one counts.
    pub fn total(&self) -> usize {
        self.items_text_bytes + self.ledger_region_bytes + self.trail_bytes
    }

    /// Has this session grown past the ceiling its harness states for itself? A bound checked
    /// rather than a tripwire chosen here.
    pub fn over_ceiling(&self) -> bool {
        self.ceiling_bytes > 0 && self.total() > self.ceiling_bytes
    }
}

/// The command queue. Operator prompts in it are copied to the store (when a journal is set) after
/// every change, so a daemon killed with prompts queued still has them.
#[derive(Default)]
struct CommandQueue {
    q: VecDeque<QueuedCommand>,
    /// Prompts taken off the queue whose rows are not stored yet. Journaled ahead of the queue,
    /// so a daemon killed between the take and the persist puts them back.
    taken: Vec<QueuedCommand>,
    journal: Option<Journal>,
}

/// The queue's side of the journal. The store write runs on the journal's own thread: a store
/// another process holds locked must not hold the hub's lock, which every head and the session's
/// turn need.
struct Journal {
    tx: std::sync::mpsc::Sender<(u64, Vec<JournaledPrompt>)>,
    last: Vec<JournaledPrompt>,
    sent: u64,
    saved: Arc<(Mutex<u64>, Condvar)>,
}

/// Save the newest snapshot, retrying a failed one until a newer snapshot replaces it. Ends when
/// the hub is gone, after the last snapshot is written.
fn run_journal(
    mut sink: Box<dyn PromptJournal>,
    rx: std::sync::mpsc::Receiver<(u64, Vec<JournaledPrompt>)>,
    saved: Arc<(Mutex<u64>, Condvar)>,
    session_id: String,
) {
    use std::sync::mpsc::RecvTimeoutError;
    let Ok(mut want) = rx.recv() else { return };
    loop {
        while let Ok(newer) = rx.try_recv() {
            want = newer;
        }
        match sink.save(&want.1) {
            Ok(()) => {
                let (n, cv) = &*saved;
                *n.lock().unwrap_or_else(|e| e.into_inner()) = want.0;
                cv.notify_all();
                match rx.recv() {
                    Ok(next) => want = next,
                    Err(_) => return,
                }
            }
            Err(e) => {
                eprintln!("  {session_id} · queued prompts not saved: {e}");
                match rx.recv_timeout(std::time::Duration::from_secs(1)) {
                    Ok(next) => want = next,
                    Err(RecvTimeoutError::Timeout) => {}
                    Err(RecvTimeoutError::Disconnected) => {
                        let _ = sink.save(&want.1);
                        return;
                    }
                }
            }
        }
    }
}

/// An accepted operator prompt that has not started.
#[derive(Debug, Clone, PartialEq)]
pub struct JournaledPrompt {
    pub enqueued_ms: u64,
    pub head_id: String,
    pub identity: String,
    pub client_request_id: String,
    pub text: String,
    pub attachments: Vec<crate::protocol::Attachment>,
    /// The editor context the prompt carried, kept beside its attachments for the same reason:
    /// a daemon killed mid-queue puts the prompt back with what the operator was looking at.
    pub context: Option<crate::protocol::EditorContext>,
    /// The peer that sent it, so a restored peer prompt is never the operator's.
    pub from: Option<String>,
    /// Its lane, so a Tab-queued prompt is not restored as a steer.
    pub delivery: crate::protocol::PromptDelivery,
    /// A queued `/skills NAME`: the skill, with `text` the words after it. `None` is a prompt.
    pub skill: Option<String>,
}

/// Where a session's durable warnings are kept across a daemon restart (`warning::is_durable`).
/// The daemon implements it over its store, so this crate links no database.
pub trait DisclosureJournal: Send {
    /// Append one warning to the session's record.
    fn append(&mut self, w: &crate::view::Warned) -> Result<(), String>;
}

/// The hub's side of the disclosure journal: appends go to the journal's own thread, for the
/// reason the prompt journal's do.
struct Disclosures {
    tx: std::sync::mpsc::Sender<crate::view::Warned>,
    sent: u64,
    saved: Arc<(Mutex<u64>, Condvar)>,
}

/// Append each disclosure in order, retrying a failed one a few times before saying it was lost.
/// Ends when the hub is gone, after the last one handed to it.
fn run_disclosures(
    mut sink: Box<dyn DisclosureJournal>,
    rx: std::sync::mpsc::Receiver<crate::view::Warned>,
    saved: Arc<(Mutex<u64>, Condvar)>,
    session_id: String,
) {
    let mut done = 0u64;
    while let Ok(w) = rx.recv() {
        for attempt in 1..=3 {
            match sink.append(&w) {
                Ok(()) => break,
                Err(e) if attempt == 3 => {
                    eprintln!("  {session_id} · warning `{}` not kept: {e}", w.code);
                }
                Err(_) => std::thread::sleep(std::time::Duration::from_secs(1)),
            }
        }
        done += 1;
        let (n, cv) = &*saved;
        *n.lock().unwrap_or_else(|e| e.into_inner()) = done;
        cv.notify_all();
    }
}

/// Where queued prompts are kept across a daemon kill. The daemon implements it over its store, so
/// this crate links no database.
pub trait PromptJournal: Send {
    /// Make the saved queue exactly `prompts`, oldest first.
    fn save(&mut self, prompts: &[JournaledPrompt]) -> Result<(), String>;
}

impl CommandQueue {
    fn push_back(&mut self, c: QueuedCommand) {
        self.q.push_back(c);
        self.sync();
    }
    /// The next command for the session's reader between turns. A verb queued behind a prompt is taken
    /// first - `/models X`, `/mode`, a stop, a take-back: in a plain FIFO the prompt ran on the dead model
    /// and was spent before the verb that would have saved it. Only a prompt yields; the rest keep their order.
    fn pop_next(&mut self) -> Option<QueuedCommand> {
        let yields = |c: &QueuedCommand| matches!(c.kind, CommandKind::Prompt { .. });
        let jumps = |c: &QueuedCommand| {
            matches!(
                c.kind,
                CommandKind::Slash { .. }
                    | CommandKind::Mode { .. }
                    | CommandKind::ModeWithdraw { .. }
                    | CommandKind::Interrupt { .. }
                    | CommandKind::WithdrawPrompts
            )
        };
        let at = match (
            self.q.iter().position(yields),
            self.q.iter().position(jumps),
        ) {
            (Some(prompt), Some(verb)) if verb > prompt => verb,
            _ => 0,
        };
        match self.q.get(at).map(|c| &c.kind) {
            Some(CommandKind::WithdrawPrompts) => Some(self.withdraw_at(at)),
            _ => self.remove(at),
        }
    }
    /// The take-back at `at` off the queue, with the issuing head's prompts and shell lines queued
    /// before it: the whole of the head's queue as it stood, the prefix `0..at`. Those two facts are
    /// what make the positional rule the whole-queue rule rather than an approximation.
    fn withdraw_at(&mut self, at: usize) -> QueuedCommand {
        let cmd = self
            .q
            .remove(at)
            .expect("the index was just found in this deque");
        let mut kept = VecDeque::with_capacity(self.q.len());
        for (i, c) in std::mem::take(&mut self.q).into_iter().enumerate() {
            let named = i < at
                && c.head_id == cmd.head_id
                && matches!(
                    c.kind,
                    CommandKind::Prompt { .. } | CommandKind::OperatorShell { .. }
                );
            if !named {
                kept.push_back(c);
            }
        }
        self.replace(kept);
        cmd
    }
    fn remove(&mut self, i: usize) -> Option<QueuedCommand> {
        let c = self.q.remove(i);
        self.keep_taken(c.as_ref());
        self.sync();
        c
    }
    fn keep_taken(&mut self, c: Option<&QueuedCommand>) {
        if let Some(c) = c.filter(|c| {
            matches!(
                c.kind,
                CommandKind::Prompt { .. } | CommandKind::LoadSkill { .. }
            )
        }) {
            self.taken.push(c.clone());
        }
    }
    /// The taken prompts' rows are stored, so the journal lets them go, but for `held`: request
    /// ids still held outside the transcript.
    fn stored(&mut self, held: &[String]) {
        self.taken.retain(|c| held.contains(&c.client_request_id));
        self.sync();
    }
    fn len(&self) -> usize {
        self.q.len()
    }
    fn is_empty(&self) -> bool {
        self.q.is_empty()
    }
    fn iter(&self) -> impl Iterator<Item = &QueuedCommand> {
        self.q.iter()
    }
    fn replace(&mut self, q: VecDeque<QueuedCommand>) {
        self.q = q;
        self.sync();
    }
    fn prompts(&self) -> Vec<JournaledPrompt> {
        self.taken
            .iter()
            .chain(self.q.iter())
            .filter_map(|c| match &c.kind {
                CommandKind::Prompt {
                    text,
                    attachments,
                    context,
                    from,
                    delivery,
                } => Some(JournaledPrompt {
                    enqueued_ms: c.enqueued_ms,
                    head_id: c.head_id.clone(),
                    identity: c.identity.clone(),
                    client_request_id: c.client_request_id.clone(),
                    text: text.clone(),
                    attachments: attachments.clone(),
                    context: context.clone(),
                    from: from.clone(),
                    delivery: *delivery,
                    skill: None,
                }),
                // A skill load waits for the turn to end, so it is as exposed to a restart as a
                // prompt is.
                CommandKind::LoadSkill { name, then } => Some(JournaledPrompt {
                    enqueued_ms: c.enqueued_ms,
                    head_id: c.head_id.clone(),
                    identity: c.identity.clone(),
                    client_request_id: c.client_request_id.clone(),
                    text: then.clone(),
                    attachments: Vec::new(),
                    context: None,
                    from: None,
                    delivery: crate::protocol::PromptDelivery::Queue,
                    skill: Some(name.clone()),
                }),
                _ => None,
            })
            .collect()
    }
    /// Hand the prompts to the journal's thread if they changed. Never waits on the store.
    fn sync(&mut self) {
        let now = self.prompts();
        let Some(j) = &mut self.journal else { return };
        if now == j.last {
            return;
        }
        j.sent += 1;
        let _ = j.tx.send((j.sent, now.clone()));
        j.last = now;
    }
}

impl std::ops::Index<usize> for CommandQueue {
    type Output = QueuedCommand;
    fn index(&self, i: usize) -> &QueuedCommand {
        &self.q[i]
    }
}

/// One head's own word about whether a person is looking at it, for the queue reading
/// (`harnessd::waiting`) and nothing else: it decides which of the operator's server queues a
/// request joins, and never what the conversation says.
///
/// `visible` is `None` for a head that never says - a build older than protocol 95's
/// `ClientFrame::HeadVisibility`, or a terminal that does not report focus - and such a head is
/// read as looked at while it is attached.
/// `seen_ms` is the last moment anything said a person WAS looking at it: a report that says so, or
/// a prompt typed there. A report that says they are not looking does not move it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HeadWord {
    pub visible: Option<bool>,
    pub seen_ms: u64,
}

struct Head {
    id: String,
    kind: String,
    identity: String,
    caps: Caps,
    /// What this head last said about whether a person can SEE it, and the last moment anything
    /// said a person was looking at it. `None` is a head that never says: a build older than the
    /// frame, or a terminal that does not report focus. See [`HeadWord`].
    visible: Option<bool>,
    seen_ms: u64,
    queue: VecDeque<Envelope>,
    /// Frames addressed to this head alone and never to the log: the pane's byte stream. Drained
    /// before the record, because a terminal that falls behind is a terminal that is wrong.
    side: VecDeque<ServerFrame>,
    /// `Some(reason)` once this head has been demoted. Its queue is cleared and
    /// stays cleared until it takes the resync.
    needs_resync: Option<String>,
    mark: ReadMark,
}

struct Inner {
    log: SessionLog,
    view: SessionView,
    /// The durable copy of the warnings that say how to recover, once the daemon set one.
    disclosures: Option<Disclosures>,
    heads: Vec<Head>,
    /// The last word each IDENTITY has said about being looked at: `(identity, visible, seen_ms)`,
    /// newest last. Keyed by identity rather than by head because a chat page says it on a
    /// connection of its own and the completion that follows is a DIFFERENT head with the same
    /// identity, and because a hidden page says it once, on its way to the background.
    visibility: Vec<(String, bool, u64)>,
    /// Admitted operator calls their head has not reported yet, keyed by the head's own
    /// `call_id` -> `(owning head, name, who)`. See [`Hub::detach`].
    operator_calls: std::collections::HashMap<String, (String, String, String)>,
    next_head: u64,
    commands: CommandQueue,
    /// A wake aimed at the thread that owns this session's turn rather than at the daemon's
    /// worker - see [`Hub::wake_its_own_reader`] for why the bell cannot be used for it.
    /// Taken once, by [`Hub::take_own_work`].
    own_wake: bool,
    /// The daemon has work for that thread on ITS queue and nothing for the model: a bookkeeping
    /// job (a settings refresh, a clock moved), not a delivery. [`Hub::nudge_its_own_reader`]'s
    /// flag, kept apart from `own_wake` so a job cannot open a turn. Taken once, like the wake.
    own_job: bool,
    /// Commands already handed to the own reader once. A second hand-on of the same command is
    /// a loop between a reader and itself, so it is refused.
    handed_on: std::collections::VecDeque<QueuedCommand>,
    /// The last `HeldResults` this hub published, republished to a head that attaches or takes a
    /// resync: the event is a state, not a moment.
    held_now: Option<SessionEvent>,
    /// The last `ActivityChanged` this hub published, republished to a head that attaches or takes
    /// a resync, for the same reason.
    activity_now: Option<SessionEvent>,
    /// The last `Filling` this hub published, republished when a head attaches: the fill is the
    /// longest wait of the three, and a head that arrives late must still show it.
    filling_now: Option<SessionEvent>,
    /// The retry series a model call is in, republished to a head that attaches or resyncs.
    /// Without it a head arriving mid-series draws nothing and reads a failing endpoint as fine.
    /// `None` once the series has its ending.
    retry_now: Option<SessionEvent>,
    closed: bool,
    /// Why this hub closed, when the daemon that closed it has something to say beyond "shutting
    /// down": a session it was started for and could not open is the case, and the reason is the
    /// last thing a head on its way to that socket hears ([`Hub::close_saying`]).
    closing_reason: Option<String>,
    /// Rung when this hub takes a command, so a reader can wait on its own session without a
    /// timer. See [`crate::registry`].
    bell: Option<Arc<crate::registry::Bell>>,
    /// Where a settled decision goes instead of the command queue. See
    /// [`AnswerSink`] for why the queue cannot carry it.
    answers: Option<Arc<dyn AnswerSink>>,
    /// Cards posted here for ANOTHER session's ask, by `req_id`, and where each answer goes.
    /// See [`Hub::post_relayed`].
    relays: HashMap<String, Arc<dyn AnswerSink>>,
    /// Where a card goes when no head here can decide it: the daemon's pending set. `None` keeps
    /// the card here alone. See [`crate::pending_asks`].
    escalation: Option<Arc<crate::pending_asks::PendingAsks>>,
    /// Open secret requests: `req_id` -> what the ask is for and the channel the `askpass`
    /// connection waits on. The value goes through the channel and nowhere else - not the log,
    /// not the view, not a `CommandIssued`. The ask is kept beside it so a card that turns out to
    /// answer MORE than one ask can say so without raising a second question.
    secrets: HashMap<String, OpenSecret>,
    next_secret: u64,
    /// The session whose tree this one belongs to: `""` until the daemon says, and then the
    /// root's id. What a kept secret is scoped by - see [`Hub::tree_root`].
    tree_root: String,
    /// Open screen requests: `req_id` -> the tool call waiting for a head to draw itself.
    /// First answer wins; later ones find nothing and are dropped.
    screens: HashMap<String, std::sync::mpsc::SyncSender<(usize, usize, Vec<String>)>>,
    next_screen: u64,
    /// The metrics tap: the session's "now" for a mark, and the rows the hub already carries.
    /// See [`crate::metrics_tap`].
    tap: crate::metrics_tap::Tap,
    /// Command ids already told they are waiting behind a turn, so one line is said once.
    queued_said: std::collections::BTreeSet<String>,
}

/// How the daemon above a hub computes what the session is waiting on. A closure rather than a
/// method, because the answer needs the harness and this crate has no harness.
pub type ActivitySource = Arc<dyn Fn(&Hub) -> crate::activity::Activity + Send + Sync>;

/// How the daemon above a hub says what this session's harness holds. A closure like
/// [`ActivitySource`], and for its reason.
pub type FootprintSource = Arc<dyn Fn() -> Footprint + Send + Sync>;

/// One open secret request, as the daemon is holding it: what the person is being asked for, and
/// where the answer goes. The value itself is on the channel and nowhere else.
#[derive(Debug)]
pub struct OpenSecret {
    pub want: crate::vault::SecretWant,
    /// The deadline the helper gave, in unix millis: what a card that gains a waiter re-says.
    pub deadline: u64,
    /// When the ask was raised, in unix millis. The card a head shows needs a creation time, and
    /// the ask's own event is stripped from every replay, so this is the only copy of it.
    pub asked_ms: u64,
    /// How many waits this one card settles: 1 until a second helper asks for the same key.
    pub waiting: u32,
    pub tx: std::sync::mpsc::SyncSender<Option<(String, Option<std::time::Duration>)>>,
}

/// unix millis, for the two stamps an ask carries.
fn unix_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or_default()
}

/// The open asks as a head may show them, oldest first. Field by field this is the ask, never
/// the value: the value is on [`OpenSecret::tx`] and is written down nowhere.
fn secret_asks(secrets: &HashMap<String, OpenSecret>) -> Vec<crate::view::OpenSecretAsk> {
    let mut out: Vec<crate::view::OpenSecretAsk> = secrets
        .iter()
        .map(|(req_id, s)| crate::view::OpenSecretAsk {
            req_id: req_id.clone(),
            prompt: s.want.prompt.clone(),
            command: s.want.command.clone(),
            for_what: s.want.for_what.clone(),
            key: s.want.key.clone(),
            keep_ms: s
                .want
                .offered_keep()
                .map(|k| k.as_millis().min(u128::from(u64::MAX)) as u64),
            host: s.want.host.clone(),
            deadline_ms: s.deadline,
            asked_ms: s.asked_ms,
            waiting: s.waiting,
        })
        .collect();
    out.sort_by(|a, b| a.asked_ms.cmp(&b.asked_ms).then(a.req_id.cmp(&b.req_id)));
    out
}

/// The event that raises a secret card, from the ask plus how many waits this one card settles.
///
/// Two fields are the CARD's rather than the asker's: `keep_ms` is what the person may choose (the
/// asker's requested window clamped to the daemon's ceiling, and `None` for an ask with no key),
/// and `waiting` is `1` until a second ask joins the same key.
fn told(
    req_id: &str,
    want: &crate::vault::SecretWant,
    deadline: u64,
    waiting: u32,
) -> SessionEvent {
    SessionEvent::SecretRequested {
        req_id: req_id.to_string(),
        prompt: want.prompt.clone(),
        command: want.command.clone(),
        deadline,
        for_what: want.for_what.clone(),
        key: want.key.clone(),
        keep_ms: want
            .offered_keep()
            .map(|k| k.as_millis().min(u128::from(u64::MAX)) as u64),
        host: want.host.clone(),
        waiting,
    }
}

/// What a session looks like from outside it: enough for a picker, and cheap enough to compute
/// for every session on every list.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct SessionStatus {
    pub session_id: String,
    /// The head seq: how much has happened here.
    pub seq: u64,
    /// Transcript rows the view is holding.
    pub items: usize,
    /// Heads attached right now. Zero is normal and is not a reason to stop anything: idle is
    /// quiet, not unwatched.
    pub heads: usize,
    /// A turn is generating in this session at this instant.
    pub running: bool,
    /// The model the last turn named, or empty before the first turn.
    pub model: String,
    /// `Envelope::ts` of the last event, a plugin pane's redraws not counted
    /// ([`crate::log::SessionLog::last_ts`]). Zero before anything has happened.
    pub last_ms: u64,
    /// Room lines this session's pen holds: what it has been told and its model has not been put
    /// in front of yet. Read off the last `HeldResults` the hub published, so it is zero for a
    /// session whose daemon has never held anything.
    #[serde(default)]
    pub held_rooms: u64,
}

/// What the thread that owns a session's queue found to do. A `Wake` is not a command and
/// carries no text: it means look again, something inside the daemon changed.
#[derive(Debug)]
#[allow(clippy::large_enum_variant)] // one queued command rides the queue by value; the unit variants cost nothing
pub enum OwnWork {
    /// A command somebody submitted: a head's prompt, a parent's kill, a relayed message.
    Command(QueuedCommand),
    /// Something this session owns has settled and nobody else will tell it.
    Wake,
    /// The daemon posted work for this thread on its job queue: run the queue, and nothing else.
    /// Not a wake - there is nothing here for the model, and standing at the wake door with
    /// nothing owed is what makes an empty turn look like a delivery.
    Job,
    /// The hub is closed and the queue is empty: this reader is done.
    Closed,
    /// The deadline the reader itself handed the wait arrived before any work did: a clock the
    /// reader asked for, and not a failure.
    TimedOut,
}

/// Who runs this session's turns: the one reader its command queue has. Two readers would be
/// two writers on one transcript, which the append-only trigger refuses after the fact.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Owner {
    /// The daemon's worker: every session a head created or resumed, and the default.
    #[default]
    Worker,
    /// A thread of its own: a subagent, whose harness lives on the thread its parent spawned it
    /// on. Set ([`Hub::owned_by_its_own_thread`]) before the hub is adopted into a registry, so
    /// the worker can never see the session and think it is its own.
    OwnThread,
}

/// The daemon's hubs, as one session's [`Hub`] reaches them: shared, and weak so a session that
/// closed does not keep another alive.
pub type Peers = Arc<Mutex<Vec<std::sync::Weak<Hub>>>>;

/// One session's log, view, heads and command queue.
pub struct Hub {
    inner: Mutex<Inner>,
    /// Who drains [`Inner::commands`]. See [`Owner`]. Outside the lock because it is written
    /// once, before the hub is reachable, and read on every pop.
    owner: std::sync::atomic::AtomicU8,
    /// One condition for everything. A publish wakes every waiting head and the command
    /// worker, and each re-checks its own predicate: simpler than a condvar per head, and the
    /// wake storm is bounded by the head count, which is small by construction.
    cv: Condvar,
    /// A head asked to move the running command to the background, and this is the identity of
    /// whoever asked. `None` when no request is pending. Shared with the exec backend so the
    /// `bash` tool's wait loop honours it while the worker is blocked inside that wait.
    promote: Arc<Mutex<Option<String>>>,
    /// A head asked for the operator's own `!` run to stop, and this is the job it named. Shared
    /// with the exec backend like `promote`: the run's own `bash` wait loop takes it, and owes the
    /// grace and the SIGKILL after the interrupt character has gone down the run's terminal.
    run_interrupt: Arc<Mutex<Option<String>>>,
    /// What this session is waiting on, as it was last published - see [`Hub::set_activity`].
    /// Outside [`Inner`] on purpose: the compare-and-publish must not run under the lock every
    /// head's fan-out takes.
    activity: Mutex<crate::activity::Activity>,
    /// How the daemon above this hub computes the value - see [`Hub::refresh_activity`].
    /// Registered once, and given the hub it is about so the two cannot disagree about which
    /// session they mean.
    activity_source: Mutex<Option<ActivitySource>>,
    /// One refresh of the value at a time, held across the READ as well as the publish - see
    /// [`Hub::refresh_activity`].
    activity_refresh: Mutex<()>,
    /// How the daemon above this hub says what the HARNESS holds - see [`FootprintSource`].
    /// Registered once, by the session's own harness at open.
    footprint_source: Mutex<Option<FootprintSource>>,
    /// A package started this session's tree, so a bridge seat may answer its permission cards.
    /// Set by the registry from the session's origin; false until somebody says so.
    started_by_a_package: std::sync::atomic::AtomicBool,
    /// Every session's hub this daemon has open, `None` until the daemon shares them. A card
    /// raised while the operator's head is looking at ANOTHER session is posted to that session
    /// too - the project's heads, not one session's - and the answer comes back through the
    /// asker's own sink.
    peers: Mutex<Option<Peers>>,
    /// The daemon's handler for commands a running turn can answer without the session reader.
    head_sink: Mutex<Option<Arc<dyn HeadCommandSink>>>,
}

impl Hub {
    pub fn new(session_id: impl Into<String>) -> Arc<Hub> {
        Hub::with_bounds(session_id, LogBounds::default(), ViewBounds::default())
    }

    pub fn with_bounds(
        session_id: impl Into<String>,
        log: LogBounds,
        view: ViewBounds,
    ) -> Arc<Hub> {
        let id = session_id.into();
        Arc::new(Hub {
            inner: Mutex::new(Inner {
                log: SessionLog::new(id.clone(), log),
                view: SessionView::new(id, view),
                disclosures: None,
                heads: Vec::new(),
                visibility: Vec::new(),
                operator_calls: std::collections::HashMap::new(),
                next_head: 0,
                commands: CommandQueue::default(),
                own_wake: false,
                own_job: false,
                handed_on: std::collections::VecDeque::new(),
                held_now: None,
                activity_now: None,
                filling_now: None,
                retry_now: None,
                closed: false,
                closing_reason: None,
                bell: None,
                answers: None,
                relays: HashMap::new(),
                escalation: None,
                secrets: HashMap::new(),
                next_secret: 0,
                tree_root: String::new(),
                screens: HashMap::new(),
                next_screen: 0,
                tap: Default::default(),
                queued_said: std::collections::BTreeSet::new(),
            }),
            cv: Condvar::new(),
            started_by_a_package: std::sync::atomic::AtomicBool::new(false),
            peers: Mutex::new(None),
            head_sink: Mutex::new(None),
            owner: std::sync::atomic::AtomicU8::new(0),
            promote: Arc::new(Mutex::new(None)),
            run_interrupt: Arc::new(Mutex::new(None)),
            activity: Mutex::new(crate::activity::Activity::Quiet),
            activity_source: Mutex::new(None),
            activity_refresh: Mutex::new(()),
            footprint_source: Mutex::new(None),
        })
    }

    /// Keep this session's queued operator prompts in `sink`, after putting back `stored` - the
    /// ones a dead daemon left. Returns how many were put back. Idempotent: a second call finds
    /// the journal set and does nothing.
    pub fn journal_prompts(
        &self,
        sink: Box<dyn PromptJournal>,
        stored: Vec<JournaledPrompt>,
    ) -> usize {
        let mut g = self.lock();
        if g.commands.journal.is_some() {
            return 0;
        }
        let at_seq = g.log.head_seq();
        // A prompt taken twice before a kill (taken, handed back, taken again) is saved once.
        let mut seen = std::collections::HashSet::new();
        let stored: Vec<JournaledPrompt> = stored
            .into_iter()
            .filter(|p| p.client_request_id.is_empty() || seen.insert(p.client_request_id.clone()))
            .collect();
        let n = stored.len();
        for p in &stored {
            g.commands.q.push_back(QueuedCommand {
                head_id: p.head_id.clone(),
                identity: p.identity.clone(),
                client_request_id: p.client_request_id.clone(),
                at_seq,
                enqueued_ms: p.enqueued_ms,
                kind: match &p.skill {
                    Some(name) => CommandKind::LoadSkill {
                        name: name.clone(),
                        then: p.text.clone(),
                    },
                    None => CommandKind::Prompt {
                        text: p.text.clone(),
                        attachments: p.attachments.clone(),
                        context: p.context.clone(),
                        from: p.from.clone(),
                        delivery: p.delivery,
                    },
                },
            });
        }
        let session_id = g.log.session_id().to_string();
        let (tx, rx) = std::sync::mpsc::channel();
        let saved = Arc::new((Mutex::new(0u64), Condvar::new()));
        let for_thread = saved.clone();
        let spawned = std::thread::Builder::new()
            .name("prompt-journal".into())
            .spawn(move || run_journal(sink, rx, for_thread, session_id));
        if spawned.is_err() {
            return n;
        }
        g.commands.journal = Some(Journal {
            tx,
            last: stored,
            sent: 0,
            saved,
        });
        // A prompt taken before the journal was set is saved now.
        g.commands.sync();
        drop(g);
        if n > 0 {
            self.cv.notify_all();
        }
        n
    }

    /// Keep this session's durable warnings in `sink`, after replaying `stored` - the ones a dead
    /// daemon kept, oldest first - into the view, so a head's snapshot holds them. Idempotent.
    pub fn journal_disclosures(
        &self,
        sink: Box<dyn DisclosureJournal>,
        stored: Vec<crate::view::Warned>,
    ) {
        let mut g = self.lock();
        if g.disclosures.is_some() {
            return;
        }
        g.view.restore_warnings(stored);
        let session_id = g.log.session_id().to_string();
        let (tx, rx) = std::sync::mpsc::channel();
        let saved = Arc::new((Mutex::new(0u64), Condvar::new()));
        let for_thread = saved.clone();
        let spawned = std::thread::Builder::new()
            .name("disclosures".into())
            .spawn(move || run_disclosures(sink, rx, for_thread, session_id));
        if spawned.is_ok() {
            g.disclosures = Some(Disclosures { tx, sent: 0, saved });
        }
    }

    /// Wait until every durable warning handed over is written, up to `within`. True when it is,
    /// or when there is no journal.
    pub fn disclosures_settled(&self, within: std::time::Duration) -> bool {
        let (want, saved) = {
            let g = self.lock();
            match &g.disclosures {
                Some(d) => (d.sent, d.saved.clone()),
                None => return true,
            }
        };
        let (n, cv) = &*saved;
        let g = n.lock().unwrap_or_else(|e| e.into_inner());
        let (g, _) = cv
            .wait_timeout_while(g, within, |done| *done < want)
            .unwrap_or_else(|e| e.into_inner());
        *g >= want
    }

    /// Wait until the journal has written every change handed to it, up to `within`. True when it
    /// has, or when there is no journal.
    pub fn journal_settled(&self, within: std::time::Duration) -> bool {
        let (want, saved) = {
            let g = self.lock();
            match &g.commands.journal {
                Some(j) => (j.sent, j.saved.clone()),
                None => return true,
            }
        };
        let (n, cv) = &*saved;
        let g = n.lock().unwrap_or_else(|e| e.into_inner());
        let (g, _) = cv
            .wait_timeout_while(g, within, |done| *done < want)
            .unwrap_or_else(|e| e.into_inner());
        *g >= want
    }

    /// Every row this session holds is stored, so the prompts taken before now are in the
    /// transcript and leave the journal, but for `held`: the request ids of prompts a refused
    /// round handed back. Called by the harness after a full persist.
    pub fn prompts_stored(&self, held: &[String]) {
        self.lock().commands.stored(held);
    }

    /// Mark this session as served by the thread that is opening it, not by the worker. See
    /// [`Owner`]. Called before the hub is adopted.
    pub fn owned_by_its_own_thread(&self) {
        self.owner.store(1, std::sync::atomic::Ordering::SeqCst);
    }

    /// Who runs this session's turns. See [`Owner`].
    pub fn owner(&self) -> Owner {
        match self.owner.load(std::sync::atomic::Ordering::SeqCst) {
            0 => Owner::Worker,
            _ => Owner::OwnThread,
        }
    }

    /// A head asked to move the running command to the background. Record who, so
    /// the outcome can attribute it. Consumed by the backend's `bash` wait loop.
    pub fn request_promote(&self, identity: impl Into<String>) {
        *self.promote.lock().unwrap_or_else(|e| e.into_inner()) = Some(identity.into());
    }

    /// Take the pending promote request, clearing it. `Some(identity)` when a head
    /// asked.
    pub fn take_promote_request(&self) -> Option<String> {
        self.promote
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
    }

    /// Resolve a head's identity and record the promote request, so the outcome can attribute
    /// who asked. `None` when the head is not attached.
    pub fn request_promote_from(&self, head_id: &str) -> Option<String> {
        let identity = self
            .lock()
            .heads
            .iter()
            .find(|h| h.id == head_id)
            .map(|h| h.identity.clone())?;
        self.request_promote(identity.clone());
        Some(identity)
    }

    /// Who a head is, by id: the identity the gate records in `human:<who>`. `None` for a head
    /// this hub is not holding, which is what a stopped head looks like.
    pub fn identity_of(&self, head_id: &str) -> Option<String> {
        self.lock()
            .heads
            .iter()
            .find(|h| h.id == head_id)
            .map(|h| h.identity.clone())
    }

    /// The kind a head attached as, by id: `tui` is a person at a terminal, `remote` a bridge and
    /// `acp` an editor's agent. `None` for a head this hub is not holding: a line queued by a
    /// connection that has gone is nobody waiting at it.
    pub fn kind_of(&self, head_id: &str) -> Option<String> {
        self.lock()
            .heads
            .iter()
            .find(|h| h.id == head_id)
            .map(|h| h.kind.clone())
    }

    /// The shared channel, for the daemon to hand to the exec backend.
    pub fn promote_channel(&self) -> Arc<Mutex<Option<String>>> {
        self.promote.clone()
    }

    /// A head asked for the operator's own `!` run `job` to stop ([`ClientFrame::InterruptShell`]).
    /// Recorded before the interrupt character is written, so a run that ends on that character
    /// finds the request already there when its wait loop wakes. Taken by the run's own `bash` wait
    /// loop through the backend, which owes the grace and the SIGKILL and the row that says how the
    /// run ended.
    pub fn request_run_interrupt(&self, job: &str) {
        *self.run_interrupt.lock().unwrap_or_else(|e| e.into_inner()) = Some(job.to_string());
    }

    /// The shared channel, for the daemon to hand to the exec backend.
    pub fn run_interrupt_channel(&self) -> Arc<Mutex<Option<String>>> {
        self.run_interrupt.clone()
    }

    /// Register this hub with a cross-session wake, so a worker serving several sessions blocks
    /// on one condition instead of polling.
    pub fn set_bell(&self, bell: Arc<crate::registry::Bell>) {
        self.lock().bell = Some(bell);
    }

    /// The daemon's hub list, so the card this session raises can reach a head attached to another
    /// session of the same daemon. Set once at open, by the daemon that owns the list.
    pub fn share_peers(&self, peers: Peers) {
        *self.peers.lock().unwrap_or_else(|e| e.into_inner()) = Some(peers);
    }

    /// The other sessions' hubs this daemon holds, alive ones only, nearest first.
    pub fn peer_hubs(&self) -> Vec<Arc<Hub>> {
        let list = self.peers.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let Some(list) = list else {
            return Vec::new();
        };
        list.lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .filter_map(|w| w.upgrade())
            .filter(|h| h.session_id() != self.session_id())
            .collect()
    }

    /// Install the answer sink, so a settled decision reaches whoever is blocked on it rather
    /// than the queue that whoever-is-blocked would have to drain.
    pub fn set_answer_sink(&self, sink: Arc<dyn AnswerSink>) {
        self.lock().answers = Some(sink);
    }

    /// Post a `DecisionRequested` that is another session's ask: a head answers it here like any
    /// card, and the answer goes to `sink` instead of this session's own. `false` for any other
    /// event, which is not posted.
    pub fn post_relayed(&self, event: SessionEvent, sink: Arc<dyn AnswerSink>) -> bool {
        let SessionEvent::DecisionRequested { req_id, .. } = &event else {
            return false;
        };
        self.lock().relays.insert(req_id.clone(), sink);
        self.publish(event);
        true
    }

    /// Take a relayed card off the heads' screens: its ask was settled or withdrawn elsewhere.
    /// `false` when no such card is open here.
    pub fn withdraw_relayed(&self, req_id: &str, basis: impl Into<String>) -> bool {
        if self.lock().relays.remove(req_id).is_none() {
            return false;
        }
        self.publish(SessionEvent::DecisionAnswered {
            req_id: req_id.to_string(),
            outcome: crate::event::DecisionOutcome::Cancelled,
            by: crate::event::Decider {
                kind: "relay".into(),
                identity: String::new(),
            },
            basis: basis.into(),
            late: false,
        });
        true
    }

    /// Take a relayed card off the heads' screens with the asker's own `close`. Unlike
    /// [`Hub::withdraw_relayed`] it closes a card already answered here, whose sink is gone, so the
    /// view never keeps a card whose ask is over. `false` when no such card is open.
    pub fn withdraw_relayed_with(&self, req_id: &str, close: SessionEvent) -> bool {
        let open = {
            let mut g = self.lock();
            let had = g.relays.remove(req_id).is_some();
            had || g.view.open_decisions().iter().any(|d| d.req_id == req_id)
        };
        if open {
            self.publish(close);
        }
        open
    }

    /// Send the cards no head here can decide to the daemon's pending set.
    pub fn set_escalation(&self, set: Arc<crate::pending_asks::PendingAsks>) {
        self.lock().escalation = Some(set);
    }

    /// The pending set this session's undecidable cards go to, when it has one.
    pub fn escalation(&self) -> Option<Arc<crate::pending_asks::PendingAsks>> {
        self.lock().escalation.clone()
    }

    /// The relayed cards open here, by `req_id`.
    pub fn relayed_ids(&self) -> Vec<String> {
        self.lock().relays.keys().cloned().collect()
    }

    /// `sudo` (or `ssh`, or `git`) wants a secret: raise it to every head, hand back the receiver
    /// the helper's connection waits on. `deadline` is when the helper gives up, so a head can
    /// show it.
    #[allow(clippy::type_complexity)] // the answer is a value and the keep the person chose
    pub fn request_secret(
        &self,
        want: &crate::vault::SecretWant,
        deadline_ms: u64,
    ) -> (
        String,
        std::sync::mpsc::Receiver<Option<(String, Option<std::time::Duration>)>>,
    ) {
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        let req_id = {
            let mut g = self.lock();
            g.next_secret += 1;
            let id = format!("secret-{}-{}", g.log.session_id(), g.next_secret);
            g.secrets.insert(
                id.clone(),
                OpenSecret {
                    want: want.clone(),
                    deadline: deadline_ms,
                    asked_ms: unix_ms(),
                    waiting: 1,
                    tx,
                },
            );
            id
        };
        self.publish(told(&req_id, want, deadline_ms, 1));
        (req_id, rx)
    }

    /// A second ask joined the card `req_id`: say how many waits this one card settles, so the
    /// person knows one password covers both. The card keeps its id, so a head replaces the fact
    /// and not what is being typed into it.
    pub fn announce_secret_waiting(&self, req_id: &str, waiting: u32) {
        let open = self.lock().secrets.get_mut(req_id).map(|s| {
            s.waiting = waiting;
            (s.want.clone(), s.deadline)
        });
        if let Some((want, deadline)) = open {
            self.publish(told(req_id, &want, deadline, waiting));
        }
    }

    /// The value asks open right now, oldest first: what a snapshot carries, so a card raised
    /// before a head attached is on its dock too. The value is in none of them.
    pub fn open_secret_asks(&self) -> Vec<crate::view::OpenSecretAsk> {
        secret_asks(&self.lock().secrets)
    }

    /// A head answered a secret request, and said how long the value may be kept. `true` when a
    /// helper was still waiting on it; the log records that it was answered and by whom, never
    /// what with.
    pub fn give_secret(
        &self,
        req_id: &str,
        secret: Option<String>,
        keep: Option<std::time::Duration>,
        by: &str,
    ) -> bool {
        let open = self.lock().secrets.remove(req_id);
        let Some(open) = open else {
            return false;
        };
        let given = secret.is_some();
        // A keep on a refusal is not a fact, and a keep longer than the daemon allows is the
        // head's mistake: both are dropped here rather than kept as a window nobody asked for.
        let keep = keep
            .filter(|_| given)
            .map(|k| k.min(crate::vault::KEEP_MOST));
        let delivered = open.tx.try_send(secret.map(|s| (s, keep))).is_ok();
        self.publish(SessionEvent::SecretSettled {
            req_id: req_id.to_string(),
            given: given && delivered,
            by: by.to_string(),
        });
        delivered
    }

    /// The session whose tree this one belongs to: what a kept secret is scoped by, so a subagent
    /// shares its parent's window and a stranger shares nothing. This session's own id until the
    /// daemon says otherwise.
    pub fn tree_root(&self) -> String {
        let g = self.lock();
        if g.tree_root.is_empty() {
            g.log.session_id().to_string()
        } else {
            g.tree_root.clone()
        }
    }

    /// Set at open by the daemon, from the session's own record of who spawned it.
    pub fn set_tree_root(&self, root: impl Into<String>) {
        self.lock().tree_root = root.into();
    }

    /// Ask every attached head to draw itself; the first head to answer wins. The daemon cannot
    /// answer this itself: it holds no screen.
    pub fn request_screen(
        &self,
    ) -> (
        String,
        std::sync::mpsc::Receiver<(usize, usize, Vec<String>)>,
    ) {
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        let req_id = {
            let mut g = self.lock();
            g.next_screen += 1;
            let id = format!("screen-{}-{}", g.log.session_id(), g.next_screen);
            g.screens.insert(id.clone(), tx);
            id
        };
        self.publish(SessionEvent::ScreenRequested {
            req_id: req_id.clone(),
        });
        (req_id, rx)
    }

    /// A head answered. `false` when nothing was waiting - the request timed out, or another
    /// head was faster, and neither is an error.
    pub fn give_screen(&self, req_id: &str, cols: usize, rows_n: usize, rows: Vec<String>) -> bool {
        let tx = self.lock().screens.remove(req_id);
        tx.is_some_and(|tx| tx.try_send((cols, rows_n, rows)).is_ok())
    }

    /// Nobody drew in time; forget it so a late answer finds nothing.
    pub fn abandon_screen(&self, req_id: &str) {
        self.lock().screens.remove(req_id);
    }

    /// The helper gave up (deadline, or its connection closed): forget the request.
    pub fn abandon_secret(&self, req_id: &str, by: &str) {
        if self.lock().secrets.remove(req_id).is_some() {
            self.publish(SessionEvent::SecretSettled {
                req_id: req_id.to_string(),
                given: false,
                by: by.to_string(),
            });
        }
    }

    /// Every password card raised for the operator's command `command` ([`SecretWant::command`] is
    /// the `!` line's own text) is settled with nothing given. For a run the operator is stopping:
    /// its asker is about to die with it, and a card left up would take a password from the person
    /// for a program that is gone. Settled through [`Hub::abandon_secret`] and not answered, so the
    /// card's `by` says what happened rather than *declined*. How many cards.
    pub fn settle_secrets_of(&self, command: &str, by: &str) -> usize {
        let cards: Vec<String> = self
            .lock()
            .secrets
            .iter()
            .filter(|(_, s)| s.want.command == command)
            .map(|(id, _)| id.clone())
            .collect();
        for card in &cards {
            self.abandon_secret(card, by);
        }
        cards.len()
    }

    /// Who can answer an open decision in this session, in the sink's own words.
    /// `None` when nothing is installed, which is a different fact from "nobody is
    /// attached".
    pub fn answer_sink_describes(&self) -> Option<String> {
        self.lock().answers.as_ref().map(|s| s.describe())
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        // A poisoned lock means a head thread panicked while holding it. The log is still
        // consistent - every mutation under this lock is infallible - so recovering is strictly
        // better than taking the whole session down with it.
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn session_id(&self) -> String {
        self.lock().log.session_id().to_string()
    }

    /// One row's body by its session ordinal, for a head reading a window of it: the view's, under
    /// the view's lock.
    pub fn row_body_at(&self, row: usize) -> Option<String> {
        self.lock().view.row_body_at(row)
    }

    /// One whole row by the same ordinal, for a head scrolling above its window.
    pub fn row_at(&self, row: usize) -> Option<crate::view::SnapshotItem> {
        self.lock().view.row_at(row)
    }

    pub fn head_seq(&self) -> u64 {
        self.lock().log.head_seq()
    }

    /// Where an operator's mark lands: the turn running (or the last one), its round and what it
    /// is doing; or, for a row they were not in, nothing.
    pub fn metrics_now(
        &self,
        item_id: Option<&str>,
    ) -> (crate::metrics_tap::Now, Option<(String, u32)>) {
        let g = self.lock();
        let row = item_id.and_then(|i| g.tap.item(i));
        (g.tap.now(), row)
    }

    pub fn dropped(&self) -> u64 {
        self.lock().log.dropped()
    }

    /// The one door for a warning: `(code, detail)` and nothing else, so every site says the same
    /// shape and a head's card, the store's line and the daemon's log cannot be told two ways.
    /// `warn_with` is the same door for the few that carry a compaction report.
    pub fn warn(&self, code: impl Into<String>, detail: impl Into<String>) -> Envelope {
        self.warn_with(code, detail, None)
    }

    /// [`Hub::warn`] for a warning that carries what a compaction did: one construction of the
    /// variant in this crate, so the three fields cannot be filled in two orders by two callers.
    /// A developer's diagnostic is drawn once per session and listed in `/notes`.
    pub fn warn_with(
        &self,
        code: impl Into<String>,
        detail: impl Into<String>,
        compaction: Option<Box<crate::event::CompactionReport>>,
    ) -> Envelope {
        let (code, detail) = (code.into(), detail.into());
        if let Some(line) = crate::warning::developer_log(&code, &detail) {
            eprintln!("{line}");
        }
        self.publish(SessionEvent::warning_with(code, detail, compaction))
    }

    /// Append an event and fan it out. Never blocks on a head.
    pub fn publish(&self, event: SessionEvent) -> Envelope {
        self.publish_at(event, None)
    }

    /// [`Self::publish`], stamped with when the event happened rather than now when `at` is given.
    fn publish_at(&self, event: SessionEvent, at: Option<u64>) -> Envelope {
        // What the session is waiting on is re-derived after anything that could have moved it,
        // and it costs nothing when nothing did: the comparison is against the last published value.
        let touches = event.touches_activity();
        // A round that ends the prompt is followed by the prompt's end, under the same lock, so
        // every door that publishes a last round says it without knowing to.
        let ended = match &event {
            SessionEvent::TurnFinished {
                turn_id,
                ends_turn: true,
                ..
            } => Some(turn_id.clone()),
            _ => None,
        };
        let env = {
            let mut g = self.lock();
            let env = g.append_and_fan_at(event, at);
            if let Some(turn_id) = ended {
                g.append_and_fan(SessionEvent::TurnEnded { turn_id });
            }
            env
        };
        self.cv.notify_all();
        if touches {
            self.refresh_activity();
        }
        env
    }

    /// What this session is waiting on, as it was last published - the same value a head has.
    pub fn activity(&self) -> crate::activity::Activity {
        self.activity
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Publish `ActivityChanged` if, and only if, the value changed: the one place that comparison
    /// happens, so no caller can flood a head with the same activity.
    pub fn set_activity(&self, now: crate::activity::Activity) -> bool {
        {
            let mut last = self.activity.lock().unwrap_or_else(|e| e.into_inner());
            if *last == now {
                return false;
            }
            *last = now.clone();
        }
        self.publish(SessionEvent::ActivityChanged { activity: now });
        true
    }

    /// Register how the daemon computes the value - see [`ActivitySource`]. Called once by
    /// whoever owns the session; a second call replaces the first, which a re-opened session
    /// needs.
    pub fn set_activity_source(&self, source: ActivitySource) {
        *self
            .activity_source
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some(source);
    }

    /// Re-derive the value and publish it if it moved: the daemon's own state is what the source
    /// reads, so this is how a change nothing announced still reaches a head.
    ///
    /// ONE refresh at a time, and the READ inside the guard: otherwise a reader that saw the queue
    /// non-empty can publish a stale `Busy(Delivery)` after the thread that published `Quiet`.
    /// Serialised, the last publish is always derived from the newest state.
    pub fn refresh_activity(&self) -> bool {
        let _one_at_a_time = self
            .activity_refresh
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let source = self
            .activity_source
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let Some(source) = source else {
            return false;
        };
        let now = source(self);
        self.set_activity(now)
    }

    /// A settlement, a monitor's firing, or a prompt is owed to this session's model. Both
    /// halves are the model's work, and a head shows them rather than acting on them.
    pub fn work_pending(&self) -> bool {
        let g = self.lock();
        !g.commands.is_empty() || g.own_wake
    }

    /// The turn and its calls as the view sees them right now: (a round is generating, a call of
    /// this round is still running). The two entries of [`crate::activity::Waiting`] that come
    /// from the hub's own state rather than from the daemon's watchers.
    pub fn turn_shape(&self) -> (bool, bool) {
        let g = self.lock();
        match g.view.turn() {
            Some(t) => match &t.state {
                crate::view::TurnState::Running => (true, false),
                crate::view::TurnState::Finished { .. } => (
                    false,
                    t.calls
                        .iter()
                        .any(|c| !matches!(c.state, crate::view::CallState::Finished { .. })),
                ),
                // Terminated, whatever its calls were left as - [`Hub::turn_in_flight`]'s rule.
                crate::view::TurnState::Interrupted { .. }
                | crate::view::TurnState::Parked { .. }
                | crate::view::TurnState::Failed { .. } => (false, false),
            },
            None => (false, false),
        }
    }

    /// The cards still owed an answer, oldest first - the one entry of
    /// [`crate::activity::Waiting`] that does not end by itself.
    pub fn open_ask_ids(&self) -> Vec<String> {
        self.lock()
            .view
            .open_decisions()
            .iter()
            .map(|d| d.req_id.clone())
            .collect()
    }

    /// The open cards, typed. A subagent's card names the child that asked, not this root.
    pub fn pending(&self) -> Vec<letibot_transcript::pending::Pending> {
        use letibot_transcript::pending::{Pending, PendingKind};
        let g = self.lock();
        let own = g.log.session_id().to_string();
        g.view
            .open_decisions()
            .iter()
            .map(|d| {
                let by = d
                    .subagent
                    .as_ref()
                    .map_or(own.as_str(), |s| s.handle.as_str());
                Pending::new(PendingKind::of_card(&d.kind), by, d.req_id.clone())
            })
            .collect()
    }

    /// A frame that is not the record, fanned out to every head of this session. It cannot be
    /// [`Hub::publish`]: an event is a row and this is a moment.
    pub fn push_frame(&self, frame: ServerFrame) {
        self.push_frame_where(frame, |_| true);
    }

    /// A frame to the heads a predicate names, the same door [`Hub::push_frame`] is. A card goes
    /// to every head that may decide it.
    pub fn push_frame_where(&self, frame: ServerFrame, want: impl Fn(&str) -> bool + Copy) {
        {
            let mut g = self.lock();
            for h in &mut g.heads {
                if !want(&h.id) {
                    continue;
                }
                side_push(&mut h.side, frame.clone());
            }
        }
        self.cv.notify_all();
    }

    /// A frame to ONE head, for the refusal that belongs to the head that asked: a `Rejected`
    /// carries no addressee, and sending one to every head would tell a person's screen about a
    /// machine's request.
    pub fn push_frame_to(&self, head_id: &str, frame: ServerFrame) {
        self.push_frame_where(frame, |id| id == head_id);
    }

    /// The heads that may answer a card, except the one that asked. Empty means nobody attached
    /// can answer, and the asking program is told that rather than waiting.
    pub fn deciding_heads_except(&self, except: &str) -> Vec<String> {
        self.deciding_heads_except_where(except, |_| true)
    }

    /// [`Hub::deciding_heads_except`], narrowed to the head KINDS `is` accepts. A card belongs to
    /// whoever may answer it, and for a mode confirmation that is a person: the bridge holds a
    /// `remote` head per session, so "every head that can decide" includes the very program that
    /// asked - and a second connection of it, which nobody is watching, is not a person either.
    pub fn deciding_heads_except_where(
        &self,
        except: &str,
        is: impl Fn(&str) -> bool,
    ) -> Vec<String> {
        self.lock()
            .heads
            .iter()
            .filter(|h| h.caps.can_decide && h.id != except && is(&h.kind))
            .map(|h| h.id.clone())
            .collect()
    }

    /// Attach content to an already-appended row the announcement could not carry. A row that
    /// rode its announcement is not stored again; a head that read no body is given
    /// `TranscriptContent` at send time (see [`for_head`]).
    pub fn record_item(&self, item_id: &str, item: TranscriptItem) {
        if self.lock().view.row_has_body(item_id) {
            return;
        }
        self.publish(SessionEvent::TranscriptContent {
            item_id: item_id.to_string(),
            item: Box::new(item),
        });
    }

    /// One row, announced and readable: the announcement carries the body when it fits, and
    /// [`Hub::record_item`] supplies it for a row that does not. Every door that publishes a row it
    /// already holds goes through here, so the bound cannot be applied twice and differently.
    pub fn append_row(&self, item_id: &str, kind: &str, ledger_head: &str, item: &TranscriptItem) {
        self.append_row_at(item_id, kind, ledger_head, item, None);
    }

    /// [`Self::append_row`] for a row that already happened: `at` is when it was written, so a
    /// resume re-announcing the conversation does not stamp every row with the resume's clock.
    pub fn append_row_at(
        &self,
        item_id: &str,
        kind: &str,
        ledger_head: &str,
        item: &TranscriptItem,
        at: Option<u64>,
    ) {
        self.publish_at(
            SessionEvent::TranscriptAppended {
                item_id: item_id.to_string(),
                kind: kind.to_string(),
                ledger_head: ledger_head.to_string(),
                item: rides_announcement(item).then(|| Box::new(item.clone())),
                body_bytes: item.bytes() as u64,
            },
            at.filter(|t| *t > 0),
        );
        self.record_item(item_id, item.clone());
    }

    /// Every event still in the scrollback, in seq order: the session as a record, which is what
    /// a replay consumes.
    pub fn retained(&self) -> Vec<Envelope> {
        self.lock().log.retained().cloned().collect()
    }

    /// The newest settled decision's request id: a mark for [`Hub::settled_after`].
    pub fn last_settled(&self) -> Option<String> {
        self.lock()
            .view
            .settled_decisions()
            .last()
            .map(|d| d.req_id.clone())
    }

    /// The newest decision about THIS session's `call_id` settled after `mark`. A call id repeats
    /// across rounds and across sessions - a subagent's card settles on the hub that has the head
    /// - so a decision about another session's call is not this session's answer, whatever its id.
    pub fn settled_after(&self, mark: Option<&str>, call_id: &str) -> Option<SettledDecision> {
        let own = self.session_id();
        let g = self.lock();
        let all = g.view.settled_decisions();
        // A mark bounded out of the view means everything held settled after it.
        let from = mark
            .and_then(|m| all.iter().position(|d| d.req_id == m))
            .map_or(0, |i| i + 1);
        all[from..]
            .iter()
            .rev()
            .find(|d| {
                d.call_id.as_deref() == Some(call_id)
                    && d.session.as_deref().is_none_or(|s| s == own)
            })
            .cloned()
    }

    /// The warnings this hub's view holds, oldest first - the durable ones a dead daemon kept and
    /// the ones said since. What a head's snapshot carries, for the daemon that has to know whether
    /// a provider-trouble notice is still standing before it lifts it.
    pub fn warnings(&self) -> Vec<crate::view::Warned> {
        self.lock().view.warnings().to_vec()
    }

    /// A snapshot of the current state, for a head that is not attached (a test, a
    /// `harnessctl status`).
    pub fn snapshot(&self) -> Snapshot {
        let g = self.lock();
        g.snapshot_with_secrets(g.log.head_seq(), g.log.dropped())
    }

    /// ATTACH: snapshot-or-gap, decided and delivered under one lock. The `HeadAttached` event is
    /// appended before the snapshot, so the head's own arrival is in the record.
    pub fn attach(
        &self,
        kind: impl Into<String>,
        identity: impl Into<String>,
        caps: Caps,
        since_seq: u64,
    ) -> Attached {
        let kind = kind.into();
        let role = crate::peer::Role::of(&kind);
        self.attach_as(kind, identity, caps, since_seq, role)
    }

    /// The same, with the role the door decided rather than the kind's own: the socket a
    /// connection came in on is the fact, and a frame may not talk its way out of it.
    pub fn attach_as(
        &self,
        kind: impl Into<String>,
        identity: impl Into<String>,
        caps: Caps,
        since_seq: u64,
        role: crate::peer::Role,
    ) -> Attached {
        let kind = kind.into();
        let identity = identity.into();
        // A card is answered by a person, and the role says whether this connection is one: a
        // peer that declares it may decide is still a peer.
        let caps = Caps {
            can_decide: caps.can_decide && role.is_operator(),
            ..caps
        };
        let out = {
            let mut g = self.lock();
            g.next_head += 1;
            let head_id = format!("h{}", g.next_head);

            // 1. Announce, into the log and to the heads that are already there.
            g.append_and_fan(SessionEvent::HeadAttached {
                head_id: head_id.clone(),
                kind: kind.clone(),
                identity: identity.clone(),
            });

            // 2. Decide snapshot or gap, against the log as it now stands.
            let at = g.log.head_seq();
            let dropped = g.log.dropped();
            let (snapshot, resumed_from, backlog, scrubbed) = if since_seq == 0 {
                (
                    Some(g.snapshot_with_secrets(at, dropped)),
                    None,
                    Vec::new(),
                    ScrubReport::default(),
                )
            } else {
                match g.log.since(since_seq) {
                    Some(gap) => {
                        // Everything replayed is scrubbed: live and stored are different
                        // artifacts of the same stream, and a resume is a replay.
                        let (kept, report) = scrub_replay(g.log.retained(), &gap);
                        let kept = kept.into_iter().flat_map(|e| for_head(&caps, e)).collect();
                        (None, Some(since_seq), kept, report)
                    }
                    // RESYNC. A normal outcome.
                    None => (
                        Some(g.snapshot_with_secrets(at, dropped)),
                        None,
                        Vec::new(),
                        ScrubReport::default(),
                    ),
                }
            };

            // 3. Register, with an empty queue: everything up to `at` has just been
            //    handed over, and anything after it will be pushed here. Its word about being
            //    looked at is the last one said under this identity - a chat page pinged it
            //    between completions, and this head is the same window seen again.
            let (visible, seen_ms) = g
                .visibility
                .iter()
                .find(|(who, _, _)| *who == identity)
                .map(|(_, vis, seen)| (Some(*vis), *seen))
                .unwrap_or((None, 0));
            g.heads.push(Head {
                id: head_id.clone(),
                kind,
                visible,
                seen_ms,
                identity,
                caps,
                queue: VecDeque::new(),
                side: VecDeque::new(),
                needs_resync: None,
                mark: ReadMark {
                    seq: since_seq.min(at),
                    ..ReadMark::default()
                },
            });

            // 4. The held counts, said again after the snapshot or the gap, so the new head's
            //    first event after either is the count as it stands now.
            if let Some(held) = g.held_now.clone() {
                g.append_and_fan(held);
            }
            // And what the session is waiting on, for the same reason: the event is ephemeral,
            // so a head that attached without it would draw a session idle that a turn is
            // running in.
            if let Some(activity) = g.activity_now.clone() {
                g.append_and_fan(activity);
            }
            // And the operation the session is in the middle of, when it announced one: the head
            // that attaches in that window is the one whose empty snapshot needs the sentence
            // most.
            if let Some(filling) = g.filling_now.clone() {
                g.append_and_fan(filling);
            }
            // And the retry series, when one is running: a head that attaches in that window would
            // otherwise draw a transcript with nothing wrong in it while the model is not answering.
            if let Some(retrying) = g.retry_now.clone() {
                g.append_and_fan(retrying);
            }

            Attached {
                head_id,
                dropped,
                snapshot,
                resumed_from,
                scrubbed,
                backlog,
            }
        };
        self.cv.notify_all();
        out
    }

    /// Wait for the next delivery for `head_id`, up to `max` events at a time. Blocks until there
    /// is something; a closed hub answers the backlog first and then ends.
    pub fn next_batch(&self, head_id: &str, max: usize) -> Delivery {
        let mut g = self.lock();
        loop {
            let at = g.log.head_seq();
            let dropped = g.log.dropped();
            let Some(idx) = g.heads.iter().position(|h| h.id == head_id) else {
                return Delivery::Closed;
            };
            if let Some(reason) = g.heads[idx].needs_resync.take() {
                let snapshot = g.snapshot_with_secrets(at, dropped);
                g.heads[idx].queue.clear();
                g.heads[idx].side.clear();
                g.heads[idx].mark.seq = at;
                // The held counts again, after the snapshot: the queue that may have carried the
                // last change was just thrown away.
                if let Some(held) = g.held_now.clone() {
                    g.append_and_fan(held);
                }
                // And the activity, for the reason the attach arm gives.
                if let Some(activity) = g.activity_now.clone() {
                    g.append_and_fan(activity);
                }
                // And the operation in flight, for the attach arm's third reason.
                if let Some(filling) = g.filling_now.clone() {
                    g.append_and_fan(filling);
                }
                // And the running retry series, for the attach arm's fourth.
                if let Some(retrying) = g.retry_now.clone() {
                    g.append_and_fan(retrying);
                }
                return Delivery::Resync {
                    reason,
                    dropped,
                    snapshot: Box::new(snapshot),
                    scrubbed: ScrubReport::default(),
                };
            }
            // The side channel first, so a screen's repaint is not stuck behind a batch of a
            // thousand deltas - see [`Delivery::Frames`].
            if !g.heads[idx].side.is_empty() {
                let frames: Vec<ServerFrame> = g.heads[idx].side.drain(..).collect();
                return Delivery::Frames(frames);
            }
            if !g.heads[idx].queue.is_empty() {
                let n = max.min(g.heads[idx].queue.len());
                let caps = g.heads[idx].caps.clone();
                let events: Vec<Envelope> = g.heads[idx]
                    .queue
                    .drain(..n)
                    .flat_map(|e| for_head(&caps, e))
                    .collect();
                return Delivery::Events(Batch::new(events));
            }
            // A CLOSED HUB STILL OWES THE HEAD WHAT WAS QUEUED FOR IT, so this check sits AFTER
            // the drains: at the top of the loop it won every race and dropped the queue, losing
            // the `daemon_stopping` sentence the shutdown path had just published.
            if g.closed {
                return Delivery::Closed;
            }
            g = self.cv.wait(g).unwrap_or_else(|e| e.into_inner());
        }
    }

    /// The head asked for a fresh snapshot. Demote it; the next `next_batch`
    /// delivers one.
    pub fn request_resync(&self, head_id: &str, reason: impl Into<String>) {
        {
            let mut g = self.lock();
            if let Some(h) = g.heads.iter_mut().find(|h| h.id == head_id) {
                h.queue.clear();
                // The pane's frames go too: a repaint from before the resync would be drawn as
                // the screen now, which is the one thing a resync exists to stop being true.
                h.side.clear();
                h.needs_resync = Some(reason.into());
            }
        }
        self.cv.notify_all();
    }

    /// Record a head's read mark. Called when the head's ack arrives - which is after it wrote
    /// the batch out, not when it received it.
    pub fn ack(&self, head_id: &str, ack: Ack) {
        let mut g = self.lock();
        if let Some(h) = g.heads.iter_mut().find(|h| h.id == head_id) {
            h.mark.apply(ack);
        }
    }

    /// Install what this session's harness holds. Called once by the harness at open, and never
    /// removed, so a census always has an answer.
    pub fn set_footprint(&self, source: FootprintSource) {
        *self
            .footprint_source
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some(source);
    }

    /// What this session's harness holds, now: all zeroes for a hub nobody registered a footprint
    /// on, which is a session with no harness.
    pub fn footprint(&self) -> Footprint {
        let source = self
            .footprint_source
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        source.map(|s| s()).unwrap_or_default()
    }

    /// See [`HubCensus`]. Takes the hub's lock for the count and nothing else, and reads the
    /// footprint after that lock is dropped.
    pub fn census(&self) -> HubCensus {
        let g = self.lock();
        let (log_events, log_bytes) = g.log.held();
        let bounds = g.log.bounds();
        let out = HubCensus {
            session_id: g.log.session_id().to_string(),
            log_events,
            log_bytes,
            log_bound_bytes: bounds.scrollback_bytes,
            view: g.view.census(),
            heads: g.heads.len(),
            head_queue_max: g.heads.iter().map(|h| h.queue.len()).max().unwrap_or(0),
            head_queue_bound: bounds.max_gap_events,
            head_side_max: g.heads.iter().map(|h| h.side.len()).max().unwrap_or(0),
            commands: g.commands.len(),
            operator_calls: g.operator_calls.len(),
            secrets: g.secrets.len(),
            screens: g.screens.len(),
            footprint: Footprint::default(),
        };
        drop(g);
        HubCensus {
            footprint: self.footprint(),
            ..out
        }
    }

    /// What a head has read, rendered and filtered. `None` if it is not attached.
    pub fn mark(&self, head_id: &str) -> Option<ReadMark> {
        self.lock()
            .heads
            .iter()
            .find(|h| h.id == head_id)
            .map(|h| h.mark)
    }

    /// Detach. Announced, and nothing else happens: no turn is cancelled, no work is reaped.
    pub fn detach(&self, head_id: &str) {
        let ev = {
            let mut g = self.lock();
            let Some(i) = g.heads.iter().position(|h| h.id == head_id) else {
                return;
            };
            let h = g.heads.remove(i);
            SessionEvent::HeadDetached {
                head_id: h.id,
                kind: h.kind,
                identity: h.identity,
            }
        };
        self.publish(ev);
        // And what that head left half-done. An operator's call is admitted on one frame and
        // reported on another, and the admission must not outlive the connection that made it.
        let orphans: Vec<(String, String, String)> = {
            let mut g = self.lock();
            let mine: Vec<String> = g
                .operator_calls
                .iter()
                .filter(|(_, (owner, _, _))| owner == head_id)
                .map(|(call_id, _)| call_id.clone())
                .collect();
            mine.into_iter()
                .filter_map(|c| g.operator_calls.remove(&c).map(|(_, n, w)| (c, n, w)))
                .collect()
        };
        for (call_id, name, who) in orphans {
            self.warn(
                "operator_call_abandoned",
                format!(
                    "`{who}` was admitted to run `{name}` themselves (call {call_id}) and the \
                     head that asked went away before reporting what it did. **The admission \
                     is on the record and the result is not** — so the corpus holds an \
                     `admit` for a call whose outcome nobody knows, and this sentence is the \
                     only thing that says so. Nothing by that name is pending any more."
                ),
            );
        }
    }

    /// Remember an admitted operator call until the head reports what it did, as `(owner head,
    /// name, who)` keyed by the head's own `call_id`. See [`Self::detach`] for why the window
    /// this covers is real.
    pub fn note_operator_call(&self, call_id: &str, head_id: &str, name: &str, who: &str) {
        self.lock().operator_calls.insert(
            call_id.to_string(),
            (head_id.to_string(), name.to_string(), who.to_string()),
        );
    }

    /// The operator's call came back. `None` when the daemon is not holding that `call_id`: a
    /// head reporting a call it never had admitted is refused by name rather than appended,
    /// because a row no admission stands behind is a row the conversation cannot justify.
    pub fn take_operator_call(&self, call_id: &str) -> Option<(String, String)> {
        self.lock()
            .operator_calls
            .remove(call_id)
            .map(|(_, name, who)| (name, who))
    }

    pub fn attached_heads(&self) -> usize {
        self.lock().heads.len()
    }

    /// Heads whose kind passes `is`: for a caller that cares who is attached, not how many.
    pub fn heads_where(&self, is: impl Fn(&str) -> bool) -> usize {
        self.lock().heads.iter().filter(|h| is(&h.kind)).count()
    }

    /// The heads whose kind passes `is`, each with its own word about being looked at. This is
    /// what `harnessd::waiting` reads to decide which queue this session's requests join.
    pub fn head_words_where(&self, is: impl Fn(&str) -> bool) -> Vec<HeadWord> {
        self.lock()
            .heads
            .iter()
            .filter(|h| is(&h.kind))
            .map(|h| HeadWord {
                visible: h.visible,
                seen_ms: h.seen_ms,
            })
            .collect()
    }

    /// A head's own word about whether a person can see it (`ClientFrame::HeadVisibility`).
    /// Nothing is appended and nothing is fanned: the frame decides a queue and no row. It is kept
    /// under the head's IDENTITY as well, because a chat page says it on a connection of its own
    /// and the completion it is about arrives as a different head.
    pub fn set_head_visible(&self, head_id: &str, visible: bool) {
        let at = crate::event::now_ms();
        let mut g = self.lock();
        let Some(h) = g.heads.iter_mut().find(|h| h.id == head_id) else {
            return;
        };
        // The grace runs from the last moment a person was known to be looking, so the report that
        // says they are not does not move it - a hidden page that pings again changes nothing.
        if visible {
            h.seen_ms = at;
        }
        h.visible = Some(visible);
        let (identity, seen) = (h.identity.clone(), h.seen_ms);
        g.visibility.retain(|(who, _, _)| *who != identity);
        g.visibility.push((identity, visible, seen));
        // A window outlives nobody's patience: the newest 32 identities are kept, which is every
        // window a person has this session in.
        if g.visibility.len() > 32 {
            let keep = g.visibility.len() - 32;
            g.visibility.drain(0..keep);
        }
    }

    /// A head said something that is a person's ACT - the prompt they typed - which is a sign
    /// somebody was looking at that window a moment ago whatever it last reported. Acks are not
    /// this: a head that is drawing a turn acks continually, and a hidden terminal that reads a
    /// turn must not keep its seat by keeping up with the stream.
    pub fn note_head_spoke(&self, head_id: &str) {
        let at = crate::event::now_ms();
        let mut g = self.lock();
        let Some(h) = g.heads.iter_mut().find(|h| h.id == head_id) else {
            return;
        };
        h.seen_ms = at;
        let identity = h.identity.clone();
        if let Some(e) = g.visibility.iter_mut().find(|(who, _, _)| *who == identity) {
            e.2 = at;
        }
    }

    /// Heads that said they will answer a decision, by identity. Not `attached_heads`: a connector
    /// attaches with `can_decide: false` and is not a person who may decide.
    pub fn deciding_heads(&self) -> Vec<String> {
        self.lock()
            .heads
            .iter()
            .filter(|h| h.caps.can_decide)
            .map(|h| h.identity.clone())
            .collect()
    }

    pub fn is_closed(&self) -> bool {
        self.lock().closed
    }

    /// What this hub said on the way out, when the daemon that closed it had something to say. The
    /// last frame a seated head gets is a `Bye` carrying this, so a head that arrived for a session
    /// this daemon could not open reads the reason and not merely that it went.
    pub fn closing_reason(&self) -> Option<String> {
        self.lock().closing_reason.clone()
    }

    /// Whether a package started this session's tree - see [`Hub::submit`]'s permission rule.
    pub fn started_by_a_package(&self) -> bool {
        self.started_by_a_package
            .load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Set from the session's origin by the registry, and inherited by a child from its parent.
    pub fn set_started_by_a_package(&self, yes: bool) {
        self.started_by_a_package
            .store(yes, std::sync::atomic::Ordering::SeqCst);
    }

    /// Validate and enqueue a mutating command. A prompt on a stale `expected_seq` is accepted
    /// with a note, because a second head's prompt must not be lost to a race.
    pub fn submit(
        &self,
        head_id: &str,
        client_request_id: impl Into<String>,
        expected_seq: u64,
        mut kind: CommandKind,
    ) -> ServerFrame {
        let client_request_id = client_request_id.into();
        let is_prompt = matches!(kind, CommandKind::Prompt { .. });
        // Declared, not initialised: every early return below leaves the function
        // without ringing, and `None` here would be a value nothing ever reads.
        let ring: Option<(Arc<crate::registry::Bell>, String)>;
        let cancellation: Option<(Arc<dyn AnswerSink>, String)>;
        let mut offered: Option<QueuedCommand> = None;
        // An answer that has a waiter comes out of the lock as `Err`, to be handed to the waiter
        // before anything is announced: the waiter's own word decides what the head is told.
        let frame = {
            let mut g = self.lock();
            let actual = g.log.head_seq();
            // The daemon is not a head, it is the thing that seats them. Requiring the caller to be
            // one of this session's heads stops a stray connection acting on a session it does not hold.
            let (identity, can_decide) = match g.heads.iter().find(|h| h.id == head_id) {
                Some(h) => {
                    // Only a chat head relays for people who may not hold an owner's token, and one
                    // that does not declare the owner's feature counts as such. Any other head's
                    // answer is the operator's own and is never bounded.
                    if let CommandKind::Answer {
                        reply: Reply::Permission { bounded, .. },
                        ..
                    } = &mut kind
                    {
                        *bounded = h.kind == crate::peer::CHAT_HEAD_KIND
                            && !h
                                .caps
                                .features
                                .iter()
                                .any(|f| f == crate::protocol::FEATURE_OWNER_TOKEN);
                    }
                    (h.identity.clone(), h.caps.can_decide)
                }
                None if head_id == DAEMON_SUBMITTER
                    && matches!(
                        kind,
                        CommandKind::Interrupt { .. } | CommandKind::Message { .. }
                    ) =>
                {
                    // A relayed message keeps its own author: the daemon is the caller, not the
                    // speaker, and being able to message a subagent is what the edge exists for.
                    let who = match &kind {
                        CommandKind::Message { from, .. } => from.clone(),
                        _ => DAEMON_SUBMITTER.to_string(),
                    };
                    (who, false)
                }
                None => {
                    return ServerFrame::Rejected {
                        client_request_id,
                        reason: "not attached".into(),
                        expected_seq,
                        actual_seq: actual,
                    };
                }
            };

            // A row's question and a mode's consent are answered only by somebody who may decide:
            // a watching head is not a person who may decide. Nor does it write the board.
            if matches!(
                kind,
                CommandKind::AnswerTodo { .. }
                    | CommandKind::ModeConsent { .. }
                    | CommandKind::DriverTodos { .. }
            ) && !can_decide
            {
                return ServerFrame::Rejected {
                    client_request_id,
                    reason: REJECT_READ_ONLY.into(),
                    expected_seq,
                    actual_seq: actual,
                };
            }
            if let CommandKind::Answer { req_id, reply } = &kind {
                if !can_decide {
                    return ServerFrame::Rejected {
                        client_request_id,
                        reason: REJECT_READ_ONLY.into(),
                        expected_seq,
                        actual_seq: actual,
                    };
                }
                // A program's answer to a permission is consent only on a tree a package started:
                // the operator's own sessions are decided by the operator.
                if matches!(reply, Reply::Permission { .. })
                    && crate::is_agent_identity(&identity)
                    && !self.started_by_a_package()
                {
                    return ServerFrame::Rejected {
                        client_request_id,
                        reason: crate::protocol::REJECT_NOT_A_PACKAGE.into(),
                        expected_seq,
                        actual_seq: actual,
                    };
                }
                let Some(open) = g.view.open_decisions().iter().find(|d| &d.req_id == req_id)
                else {
                    // Not open: settled, or never asked here. When the waiter let its deadline pass
                    // it says so, in the words a late answerer needs. Asked with the lock
                    // released: the sink takes its own.
                    let waiter = g.relays.get(req_id).cloned().or_else(|| g.answers.clone());
                    drop(g);
                    let reason = waiter
                        .and_then(|sink| sink.expired(req_id))
                        .unwrap_or_else(|| REJECT_UNKNOWN_DECISION.to_string());
                    return ServerFrame::Rejected {
                        client_request_id,
                        reason,
                        expected_seq,
                        actual_seq: actual,
                    };
                };
                // A malformed answer is refused HERE, before it reaches anything that would act on
                // it, and the question stays open rather than being settled wrongly.
                let is_question = open.kind == "question";
                let mismatch = match (reply, is_question) {
                    (Reply::Question(_), false) => Some(
                        "that request is a permission and this is a question's answer; \
                         a permission is settled by option id",
                    ),
                    (Reply::Permission { .. }, true) => Some(
                        "that request is a question and this is a permission's answer; \
                         a question is settled by a choice, a note or typed text",
                    ),
                    _ => None,
                };
                if let Some(why) = mismatch {
                    return ServerFrame::Rejected {
                        client_request_id,
                        reason: format!("{}: {why}", crate::question::REJECT_MALFORMED_ANSWER),
                        expected_seq,
                        actual_seq: actual,
                    };
                }
                // Against `choices`, not `options`: a question's options are its plain-text choices,
                // and `options` is the adjudication ladder.
                if let Reply::Question(a) = reply
                    && let Err(defect) = a.validate(open.choices.len())
                {
                    return ServerFrame::Rejected {
                        client_request_id,
                        reason: format!("{}: {defect}", crate::question::REJECT_MALFORMED_ANSWER),
                        expected_seq,
                        actual_seq: actual,
                    };
                }
            }

            let stale = expected_seq != 0 && expected_seq < actual;
            // A second load of a skill still queued would hand its body over twice.
            let collapsed = match &kind {
                CommandKind::LoadSkill { name, then } => g.commands.iter().any(|q| {
                    matches!(&q.kind, CommandKind::LoadSkill { name: n, then: t }
                        if n == name && (t == then || then.trim().is_empty()))
                }),
                _ => false,
            };
            // An asker taking back an ask that never left this queue - behind a running turn it
            // waits like any command - takes it off here, so it reaches no card at all. Under the
            // lock that pushed it: an ask the worker already took is the harness's to close, and
            // the withdraw goes on the queue for it below.
            let off_queue = match &kind {
                CommandKind::ModeWithdraw { ask } => {
                    let at = g.commands.iter().position(|q| {
                        q.head_id == head_id
                            && q.client_request_id == *ask
                            && matches!(q.kind, CommandKind::ModeConfirm { .. })
                    });
                    at.and_then(|at| g.commands.remove(at))
                }
                // The queue route's one-row take-back: the named row comes off if it is still
                // waiting. Named, not owned - the head that queued it may be gone - so an
                // attached head naming a queued prompt takes it back, and a row that already
                // started is refused below rather than queued for nothing.
                CommandKind::WithdrawPrompt { target } => {
                    let at = g.commands.iter().position(|q| {
                        q.client_request_id == *target
                            && matches!(q.kind, CommandKind::Prompt { .. })
                    });
                    at.and_then(|at| g.commands.remove(at))
                }
                _ => None,
            };
            // The named take-back says NO in its own frame: a row the worker already took,
            // one never queued here, or one already taken back is not a queue the head may
            // empty by accident.
            if let CommandKind::WithdrawPrompt { target } = &kind
                && off_queue.is_none()
            {
                return ServerFrame::Rejected {
                    client_request_id,
                    reason: format!(
                        "`{target}` is not queued: its turn started, it was taken back, or it \
                         was never queued here"
                    ),
                    expected_seq,
                    actual_seq: actual,
                };
            }
            let note = match (&kind, stale) {
                (CommandKind::LoadSkill { name, .. }, _) if collapsed => {
                    format!("`{name}` is already queued — this load is collapsed into it")
                }
                (CommandKind::Prompt { .. }, true) => {
                    format!("{REJECT_STALE_SEQ}: queued anyway as a follow-up user item")
                }
                (CommandKind::Prompt { .. }, false) => crate::protocol::NOTE_PROMPT_QUEUED.into(),
                (CommandKind::Compact, true) => {
                    format!("{REJECT_STALE_SEQ}: queued anyway")
                }
                (CommandKind::Compact, false) => crate::protocol::NOTE_COMPACT_QUEUED.into(),
                // Queued like a compaction, and stale-tolerant for the same reason:
                // a head that asked while the screen moved still meant it.
                (CommandKind::Reseat { .. }, true) => {
                    format!("{REJECT_STALE_SEQ}: queued anyway")
                }
                (CommandKind::Reseat { summarise }, false) => if *summarise {
                    "re-seat queued — summarising, so the conversation is replaced by it"
                } else {
                    "re-seat queued — the conversation is carried across as it is"
                }
                .into(),
                (CommandKind::ReseatAtCompaction, _) => {
                    "re-seat at next compaction requested".into()
                }
                (CommandKind::Interrupt { .. }, _) => "interrupt requested".into(),
                (CommandKind::Message { from, .. }, _) => {
                    format!("a message to this session from {from}")
                }
                (CommandKind::WithdrawPrompts, _) => "prompt take-back requested".into(),
                (CommandKind::WithdrawPrompt { target }, _) => {
                    format!("`{target}` was taken off the queue")
                }
                (CommandKind::SetOperatorTodos { items, moved }, _) => {
                    // The moves are counted too: a frame whose whole content is one state move is a
                    // frame the operator is owed an answer about, and "0 todo(s) sent" would read
                    // as *nothing happened*.
                    match (items.len(), moved.len()) {
                        (n, 0) => format!("the operator's {n} todo(s) sent"),
                        (0, m) => format!("the operator's {m} row(s) moved"),
                        (n, m) => format!("the operator's {n} todo(s) sent and {m} row(s) moved"),
                    }
                }
                (CommandKind::DriverTodos { from, rows }, _) => {
                    format!("{} row(s) from {from} sent", rows.len())
                }
                (CommandKind::Promote, _) => "background requested".into(),
                // The skill is named because the operator is about to read a long body:
                // "queued" alone would not say WHICH skill was handed over.
                (CommandKind::LoadSkill { name, .. }, true) => {
                    format!("{REJECT_STALE_SEQ}: `{name}` queued anyway")
                }
                (CommandKind::LoadSkill { name, .. }, false) => {
                    format!("`{name}` queued — its body is handed to the model in the next turn")
                }
                (CommandKind::Answer { reply, .. }, _) => {
                    format!("{} answered", reply.as_str())
                }
                (CommandKind::AnswerTodo { content, .. }, _) => {
                    format!("the operator answered the question on `{}`", content.trim())
                }
                // "requested" alone says nothing about when: a running turn takes it at its next
                // round boundary (`Harness::apply_queued_mode`), so the sentence is true in both
                // states.
                (CommandKind::Mode { name, consented }, _) => format!(
                    "mode `{name}` requested — it takes effect from the next call, \
                     whether or not a turn is running{}",
                    if *consented {
                        " — with the operator's confirmation that this box is the boundary"
                    } else {
                        ""
                    }
                ),
                // Stale-tolerant: neither is a mutation of its own. The ask puts a question in
                // front of somebody and the answer settles one whose identity is the `req_id`,
                // so a moved seq says nothing about which consent is still being waited for.
                (CommandKind::ModeConfirm { name, .. }, true) => {
                    format!("{REJECT_STALE_SEQ}: asked anyway — the `{name}` confirmation")
                }
                (CommandKind::ModeConfirm { name, .. }, false) => {
                    format!("asked for the `{name}` confirmation")
                }
                (CommandKind::ModeConsent { yes, .. }, _) => if *yes {
                    "the confirmation is answered"
                } else {
                    "the confirmation is refused"
                }
                .into(),
                (CommandKind::ModeWithdraw { .. }, _) if off_queue.is_some() => {
                    let name = match &off_queue.as_ref().expect("just checked").kind {
                        CommandKind::ModeConfirm { name, .. } => name.clone(),
                        _ => unreachable!("only a ModeConfirm is taken off for a ModeWithdraw"),
                    };
                    format!(
                        "the `{name}` confirmation was still queued behind a turn — it is taken off, so \
                         nobody is asked"
                    )
                }
                (CommandKind::ModeWithdraw { .. }, _) => {
                    "a confirmation this head asked for is taken back".into()
                }
                // Redacted, because this note is appended to the session log and read back by
                // every head: a `--key K` went into the log in plaintext once. The worker still
                // gets the line whole, since `CommandKind` is not persisted.
                (CommandKind::Slash { line }, _) => format!("/{}", redact_key_args(line)),
                // A read, not a mutation: a head that asked while the screen moved
                // still meant it, and nothing this command alters depends on the seq.
                (CommandKind::ReadJobOutput { job, .. }, _) => {
                    format!("reading output of job {job}")
                }
                // Stale-tolerant like a prompt: refusing here would make the door fail on a
                // busy session, which is the one state it exists for.
                (CommandKind::OperatorCall { name, .. }, true) => {
                    format!("{REJECT_STALE_SEQ}: admitted anyway — the operator's own {name} call")
                }
                (CommandKind::OperatorCall { name, .. }, false) => {
                    format!("admitted the operator's own {name} call")
                }
                (CommandKind::OperatorResult { call_id, .. }, _) => {
                    format!("result for the operator's call {call_id}")
                }
                // Stale-tolerant like the door beside it: the line's whole point is that the
                // daemon, not this head, runs it, and mid-turn it waits for the round boundary -
                // a queue, not a refusal.
                (CommandKind::OperatorShell { line, .. }, true) => format!(
                    "{REJECT_STALE_SEQ}: queued anyway — the operator's own shell line `{line}`"
                ),
                (CommandKind::OperatorShell { line, .. }, false) => {
                    format!("the operator's own shell line `{line}` queued for this session to run")
                }
                // Never submitted by a head: no frame produces this kind. It is the daemon's own
                // finished work coming back through its own door.
                (CommandKind::OperatorShellResult { call_id, .. }, _) => {
                    format!("the operator's shell run `{call_id}` finished")
                }
            };

            let verb = kind.verb();
            // An answer does not go on the command queue when anybody is waiting for one - see
            // [`AnswerSink`]. It leaves the lock as a [`ToWaiter`] and reaches the waiter before
            // anything is announced, because the waiter's own word decides the head's reply. A hub
            // with no sink queues it instead. A relayed card's answer belongs to the session that
            // asked, never to this one.
            let relayed = match &kind {
                CommandKind::Answer { req_id, .. } => g.relays.remove(req_id),
                _ => None,
            };
            let deliver = match (&kind, relayed.or_else(|| g.answers.clone())) {
                (CommandKind::Answer { req_id, reply }, Some(sink)) => {
                    Some((sink, req_id.clone(), reply.clone()))
                }
                _ => None,
            };
            // Taken here, rung *after* the lock is released: `Bell::ring` takes its
            // own mutex, and taking a second lock inside this one is how a lock
            // order gets invented by accident.
            ring = g.bell.clone().map(|b| (b, g.log.session_id().to_string()));
            // An interrupt cancels a decision being waited on. It still queues, and the sink is
            // told as well, because the thread blocked inside a tool call is not draining that
            // queue and would otherwise sit out its whole deadline.
            let cancel = match (&kind, g.answers.clone()) {
                (CommandKind::Interrupt { reason, .. }, Some(sink)) => Some((sink, reason.clone())),
                _ => None,
            };
            cancellation = cancel;
            if let Some((sink, req_id, reply)) = deliver {
                Err(ToWaiter {
                    sink,
                    req_id,
                    reply,
                    by: identity,
                    head_id: head_id.to_string(),
                    client_request_id: client_request_id.clone(),
                    expected_seq,
                    at_seq: actual,
                    note,
                    verb,
                })
            } else {
                // An ask the take-back found still queued is not queued in its place either.
                if !collapsed && off_queue.is_none() {
                    let q = QueuedCommand {
                        head_id: head_id.to_string(),
                        identity: identity.clone(),
                        client_request_id: client_request_id.clone(),
                        at_seq: actual,
                        enqueued_ms: crate::event::now_ms(),
                        kind,
                    };
                    if matches!(
                        &q.kind,
                        CommandKind::Slash { .. }
                            | CommandKind::Mode { .. }
                            | CommandKind::ModeConfirm { .. }
                    ) {
                        offered = Some(q.clone());
                    }
                    g.commands.push_back(q);
                }
                // Announced as an event, so both heads see it and who did it.
                let env = g.append_and_fan(SessionEvent::CommandIssued {
                    head_id: head_id.to_string(),
                    identity,
                    command: verb.to_string(),
                    client_request_id: client_request_id.clone(),
                    note: note.clone(),
                });
                Ok(ServerFrame::Accepted {
                    client_request_id,
                    seq: env.seq,
                    note,
                })
            }
        };
        self.cv.notify_all();
        if let Some(cmd) = offered
            && self.turn_in_flight()
        {
            let sink = self
                .head_sink
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone();
            if let Some(sink) = sink {
                sink.offer(&cmd);
            }
        }
        let frame = match frame {
            Ok(frame) => frame,
            Err(w) => {
                // Outside the lock: the waiter wakes on the sink's own condition and takes its own
                // mutex, and a relay reaches another hub - none of that under this lock.
                let took = w.sink.answer(&w.req_id, &w.by, &w.reply);
                self.cv.notify_all();
                if took {
                    let mut g = self.lock();
                    // Announced once it is true, so both heads see it and who did it.
                    let env = g.append_and_fan(SessionEvent::CommandIssued {
                        head_id: w.head_id,
                        identity: w.by,
                        command: w.verb.to_string(),
                        client_request_id: w.client_request_id.clone(),
                        note: w.note.clone(),
                    });
                    ServerFrame::Accepted {
                        client_request_id: w.client_request_id,
                        seq: env.seq,
                        note: w.note,
                    }
                } else {
                    // Nobody was waiting, so the answer settled nothing: refused to the head, in
                    // the waiter's own words when a deadline closed the ask first - never
                    // accepted-and-dropped, and never announced as made.
                    let reason = w.sink.expired(&w.req_id).unwrap_or_else(|| {
                        format!(
                            "{REJECT_UNKNOWN_DECISION}: nothing on this session is waiting for an \
                             answer to `{}`, so it settled nothing",
                            w.req_id
                        )
                    });
                    ServerFrame::Rejected {
                        client_request_id: w.client_request_id,
                        reason,
                        expected_seq: w.expected_seq,
                        actual_seq: w.at_seq,
                    }
                }
            }
        };
        if let Some((sink, reason)) = cancellation {
            sink.cancel(&reason);
        }
        if let Some((bell, id)) = ring {
            bell.ring(&id);
        }
        // A command waiting for the worker is a turn the model has not taken yet. Said here
        // because nothing else will: the queue is the only witness.
        self.refresh_activity();
        if is_prompt && !self.journal_settled(SUBMIT_SAVE_WAIT) {
            return self.not_saved(frame);
        }
        frame
    }

    /// An accepted prompt the journal has not saved: the head is told, so a restart that loses it
    /// is not a surprise.
    fn not_saved(&self, frame: ServerFrame) -> ServerFrame {
        let ServerFrame::Accepted {
            client_request_id,
            seq,
            note,
        } = frame
        else {
            return frame;
        };
        let said = format!(
            "this prompt is queued but not saved yet: the session store refused the save \
             within {}s. A daemon restart before it saves loses it.",
            SUBMIT_SAVE_WAIT.as_secs()
        );
        self.warn("prompt_not_saved", said.clone());
        ServerFrame::Accepted {
            client_request_id,
            seq,
            note: format!("{note}; {said}"),
        }
    }

    /// A command the daemon enqueues without a head behind it: the operator's finished shell run
    /// coming back from its own thread, and a settlement the daemon itself decided.
    pub fn submit_daemon(
        &self,
        identity: impl Into<String>,
        client_request_id: impl Into<String>,
        kind: CommandKind,
    ) -> bool {
        let ring = {
            let mut g = self.lock();
            if g.closed {
                return false;
            }
            // Read before the push: the seq is the log's head at the moment the result
            // was queued, which is what `at_seq` means on every other command.
            let at_seq = g.log.head_seq();
            g.commands.push_back(QueuedCommand {
                head_id: DAEMON_SUBMITTER.to_string(),
                identity: identity.into(),
                client_request_id: client_request_id.into(),
                at_seq,
                enqueued_ms: crate::event::now_ms(),
                kind,
            });
            self.cv.notify_all();
            g.bell.clone().map(|b| (b, g.log.session_id().to_string()))
        };
        // Outside the lock, for the reason `submit` rings outside it.
        if let Some((bell, id)) = ring {
            bell.ring(&id);
        }
        true
    }

    /// This session, as a row in a picker. One lock, one instant.
    pub fn status(&self) -> SessionStatus {
        let g = self.lock();
        SessionStatus {
            session_id: g.log.session_id().to_string(),
            seq: g.log.head_seq(),
            items: g.view.item_count(),
            heads: g.heads.len(),
            running: g.view.turn().is_some_and(|t| t.state.is_running()),
            model: g.view.turn().map(|t| t.model.clone()).unwrap_or_default(),
            last_ms: g.log.last_ts(),
            held_rooms: match &g.held_now {
                Some(SessionEvent::HeldResults { room, .. }) => *room,
                _ => 0,
            },
        }
    }

    /// Whether the answer has already started: a delta on any channel, a generation count, a call
    /// or an appended row. A prefill frame is not an answer, so a round waiting on it still counts
    /// as the first-byte wait a door holding its request creates.
    pub fn round_is_streaming(&self) -> bool {
        let g = self.lock();
        match g.view.turn() {
            Some(t) => {
                t.state.is_running()
                    && (t.tokens > 0
                        || !t.text.is_empty()
                        || !t.reasoning.is_empty()
                        || !t.raw_calls.is_empty()
                        || !t.calls.is_empty()
                        || !t.appended.is_empty())
            }
            None => false,
        }
    }

    /// Whether a TURN is in flight here, which is not what `SessionStatus::running` answers: that
    /// is the round-level flag, false for the whole of a round's tool calls.
    pub fn turn_in_flight(&self) -> bool {
        let g = self.lock();
        match g.view.turn() {
            Some(t) => match t.state {
                crate::view::TurnState::Running => true,
                // A round that did not end the prompt leaves it in flight, calls or not: the
                // daemon's `ends_turn` is the only word on it. An ending still waits on its calls.
                crate::view::TurnState::Finished { ends_turn, .. } => {
                    !ends_turn
                        || t.calls
                            .iter()
                            .any(|c| !matches!(c.state, crate::view::CallState::Finished { .. }))
                }
                // A turn that was interrupted or failed is over, whatever its calls were left as.
                crate::view::TurnState::Interrupted { .. }
                | crate::view::TurnState::Parked { .. }
                | crate::view::TurnState::Failed { .. } => false,
            },
            // Nothing has run here yet, or the turn in view is gone: no turn is in flight.
            None => false,
        }
    }

    /// Publish the prompt's end when its last round said the prompt goes on and nothing came after
    /// it (a loop that returned between rounds). Returns whether a frame was published.
    pub fn end_the_prompt(&self) -> bool {
        let turn_id = {
            let g = self.lock();
            match g.view.turn() {
                Some(t) => match &t.state {
                    crate::view::TurnState::Finished {
                        ends_turn: false, ..
                    } => Some(t.turn_id.clone()),
                    _ => None,
                },
                None => None,
            }
        };
        match turn_id {
            Some(turn_id) => {
                self.publish(SessionEvent::TurnEnded { turn_id });
                true
            }
            None => false,
        }
    }

    /// Take the next thing for the session's single reader. Blocks; `Closed` once the hub is. The
    /// reader is whoever runs this session's turns.
    pub fn take_own_work(&self) -> OwnWork {
        self.take_own_work_until(None)
    }

    /// `take_own_work` with a clock attached: give up at `deadline` and say so. The reader that
    /// needs it is a subagent's server thread, which also has to answer its parent.
    pub fn take_own_work_until(&self, deadline: Option<std::time::Instant>) -> OwnWork {
        // No activity refresh for a command, deliberately: a command leaving this queue is not the work
        // being over - the worker has it and the turn it makes has not started. `work_pending`
        // therefore stays true through that gap, and the turn's own `TurnStarted` ends it.
        self.pop_own_work_until(deadline)
    }

    fn pop_own_work_until(&self, deadline: Option<std::time::Instant>) -> OwnWork {
        let mut g = self.lock();
        loop {
            // A command first, because a command has a head behind it and a wake has nobody
            // waiting. The `Bell` keeps the same order between work and wakes. Which command is
            // `CommandQueue::pop_next`'s rule: a slash verb never waits behind a prompt.
            if let Some(c) = g.commands.pop_next() {
                return OwnWork::Command(c);
            }
            // A wake carries no turn of its own, so its end is said here: left published it read
            // as `delivery` with nothing owed.
            if g.own_wake {
                g.own_wake = false;
                drop(g);
                self.refresh_activity();
                return OwnWork::Wake;
            }
            // A posted job sits above `closed` and below a wake: the job the daemon posted may be
            // the one that ends this thread, and something is waiting on its answer either way.
            if g.own_job {
                g.own_job = false;
                return OwnWork::Job;
            }
            if g.closed {
                return OwnWork::Closed;
            }
            let Some(at) = deadline else {
                g = self.cv.wait(g).unwrap_or_else(|e| e.into_inner());
                continue;
            };
            let now = std::time::Instant::now();
            if now >= at {
                return OwnWork::TimedOut;
            }
            let (guard, _) = self
                .cv
                .wait_timeout(g, at - now)
                .unwrap_or_else(|e| e.into_inner());
            g = guard;
        }
    }

    /// A wake for the thread that owns this session's turn, rather than for the daemon's worker:
    /// the two readers are different threads and must be woken apart.
    pub fn wake_its_own_reader(&self) -> bool {
        self.hand_to_its_own_reader_with(None)
    }

    /// Nudge the thread that owns this session's turn to look at the daemon's job queue: work for
    /// the thread, nothing for the model. A bookkeeping job (a head asking what the idle exit
    /// would say, a clock being moved) must not walk the wake door - a wake there means a turn
    /// with nothing to deliver, and a turn with nothing to deliver is recorded as a delivery the
    /// session failed to make. See [`OwnWork::Job`].
    pub fn nudge_its_own_reader(&self) -> bool {
        {
            let mut g = self.lock();
            if g.closed {
                return false;
            }
            g.own_job = true;
        }
        // Outside the lock, for the reason `submit` rings outside it.
        self.cv.notify_all();
        true
    }

    /// A command the daemon took off this queue but must not run itself. The worker and a
    /// subagent's own thread take from one queue, so the taker must say which it is. The mode door is
    /// in the list for the same reason `/clear` is: the point it moves is a field of the harness the
    /// OWNING thread holds, which for a subagent is not the thread that took the command.
    pub fn give_back_to_its_own_reader(&self, cmd: QueuedCommand) -> bool {
        if !matches!(
            cmd.kind,
            CommandKind::Interrupt { .. }
                | CommandKind::Message { .. }
                | CommandKind::Slash { .. }
                | CommandKind::Mode { .. }
                | CommandKind::ModeConfirm { .. }
                | CommandKind::ModeConsent { .. }
                | CommandKind::ModeWithdraw { .. }
        ) {
            return false;
        }
        {
            let mut g = self.lock();
            if g.handed_on.contains(&cmd) {
                drop(g);
                self.warn(
                    "handed_on_twice",
                    format!(
                        "a {} command ({}) was handed to this session's own reader a second \
                         time. It is run where it was taken instead of being handed on again.",
                        cmd.kind.verb(),
                        cmd.client_request_id
                    ),
                );
                return false;
            }
            if g.handed_on.len() >= HANDED_ON_KEPT {
                g.handed_on.pop_front();
            }
            g.handed_on.push_back(cmd.clone());
        }
        self.hand_to_its_own_reader_with(Some(cmd))
    }

    /// Wake this hub's own condvar, with or without work attached: the one door the two
    /// functions above go through, so they cannot disagree about the lock.
    fn hand_to_its_own_reader_with(&self, cmd: Option<QueuedCommand>) -> bool {
        {
            let mut g = self.lock();
            if g.closed {
                return false;
            }
            match cmd {
                Some(cmd) => g.commands.push_back(cmd),
                None => g.own_wake = true,
            }
        }
        // Outside the lock, for the reason `submit` rings outside it: a waiter takes its own
        // mutex on the way out and must not be doing that while this one is held.
        self.cv.notify_all();
        // Work handed back to this session's own reader is a turn it owes again, the same fact
        // `submit` says for a command.
        self.refresh_activity();
        true
    }

    /// The worker's pop: non-blocking, for a worker that also has other things to do. `None` for
    /// a hub the worker does not own.
    pub fn try_command(&self) -> Option<QueuedCommand> {
        if self.owner() != Owner::Worker {
            return None;
        }
        // See `take_own_work_until`: a command taken is not a delivery finished. And the same
        // rule as the own reader's pop, so a slash verb waits behind no prompt on either path.
        self.lock().commands.pop_next()
    }

    /// The next command a running turn can act on, leaving the rest queued. Mid-turn steering may
    /// consume a prompt, an interrupt or a take-back, and nothing else.
    pub fn try_steering_command(&self) -> Option<QueuedCommand> {
        self.try_steering_command_of(|k| {
            matches!(
                k,
                CommandKind::Prompt {
                    delivery: crate::protocol::PromptDelivery::Steer,
                    ..
                } | CommandKind::Interrupt { .. }
                    | CommandKind::Message { .. }
                    | CommandKind::AnswerTodo { .. }
            )
        })
    }

    /// The first queued command `take` accepts, the rest left in order. A cheap turn takes
    /// only a stop and a row's answer, so a prompt waits for a full turn of its own.
    pub fn try_steering_command_of(
        &self,
        take: impl Fn(&CommandKind) -> bool,
    ) -> Option<QueuedCommand> {
        let mut g = self.lock();
        let i = (0..g.commands.len()).find(|&i| take(&g.commands[i].kind))?;
        g.commands.remove(i)
    }

    /// Is the operator waiting to say something, without taking it:
    /// [`Self::try_steering_command`] removes what it finds, and a reader that only asks must not.
    /// A prompt queued for after the turn is not waiting on this turn, so it does not count.
    pub fn has_queued_prompt(&self) -> bool {
        self.lock().commands.iter().any(|c| {
            matches!(
                c.kind,
                CommandKind::Prompt {
                    delivery: crate::protocol::PromptDelivery::Steer,
                    ..
                }
            )
        })
    }

    /// Whether a line of the operator's own waits to join the running turn, without taking it. A
    /// peer's line and one queued for after the turn do not count.
    pub fn has_queued_operator_line(&self) -> bool {
        self.lock().commands.iter().any(|c| {
            matches!(
                c.kind,
                CommandKind::Prompt {
                    delivery: crate::protocol::PromptDelivery::Steer,
                    ..
                }
            ) && c.peer().is_none()
        })
    }

    /// What is queued right now: the queue read's rows, prompts only, in the order they will
    /// run. A prompt the running turn or the worker has already taken is not in the queue and
    /// not here - the queue is what has not started.
    pub fn queued_prompts(&self) -> Vec<crate::protocol::QueuedPrompt> {
        let g = self.lock();
        g.commands
            .iter()
            .filter_map(|c| match &c.kind {
                CommandKind::Prompt { text, delivery, .. } => Some(crate::protocol::QueuedPrompt {
                    id: c.client_request_id.clone(),
                    head_id: c.head_id.clone(),
                    identity: c.identity.clone(),
                    text: text.clone(),
                    enqueued_ms: c.enqueued_ms,
                    delivery: *delivery,
                }),
                _ => None,
            })
            .collect()
    }

    /// Has the operator asked for a stop this turn has not taken yet, without taking it:
    /// [`Self::has_queued_prompt`]'s shape, for the interrupt.
    pub fn has_queued_interrupt(&self) -> bool {
        self.lock()
            .commands
            .iter()
            .any(|c| matches!(c.kind, CommandKind::Interrupt { .. }))
    }

    /// Take a queued stop, leaving every other command where it is - a wait a person ended must
    /// not eat the prompt they typed beside it. `None` when nobody asked for a stop.
    ///
    /// The reason and the CAUSE come back together, because a session that is stopped has to stop
    /// its own children with the cause that stopped it rather than with a parent's act of its own.
    /// The cause is the one the door stated (`CommandKind::Interrupt`'s `by`), not a reading of the
    /// request id beside it.
    pub fn take_queued_interrupt(&self) -> Option<(String, crate::stop::StopCause)> {
        let mut g = self.lock();
        let i = (0..g.commands.len())
            .find(|&i| matches!(g.commands[i].kind, CommandKind::Interrupt { .. }))?;
        let cmd = g.commands.remove(i)?;
        match cmd.kind {
            CommandKind::Interrupt { reason, by } => Some((reason, by)),
            _ => None,
        }
    }

    /// The next mode change a running turn can act on: `/mode` is what an operator reaches for
    /// while being asked, so it has to be reachable mid-turn.
    pub fn try_mode_command(&self) -> Option<QueuedCommand> {
        let mut g = self.lock();
        let i = (0..g.commands.len())
            .find(|&i| matches!(g.commands[i].kind, CommandKind::Mode { .. }))?;
        g.commands.remove(i)
    }

    /// The next operator's own call a running turn can act on. Its whole value is that it is
    /// issued while a turn is running.
    pub fn try_head_run_command(&self) -> Option<QueuedCommand> {
        let mut g = self.lock();
        let i = (0..g.commands.len()).find(|&i| {
            matches!(
                g.commands[i].kind,
                CommandKind::OperatorCall { execute: true, .. } | CommandKind::OperatorShell { .. }
            )
        })?;
        g.commands.remove(i)
    }

    /// The next queued command a running turn can act on, chosen by the turn: the only picker
    /// whose predicate is not a `CommandKind`.
    pub fn try_command_for_running_turn(
        &self,
        want: impl Fn(&CommandKind) -> bool,
    ) -> Option<QueuedCommand> {
        let mut g = self.lock();
        let i = (0..g.commands.len()).find(|&i| want(&g.commands[i].kind))?;
        g.commands.remove(i)
    }

    /// A copy of the queued commands `want` accepts, leaving the queue untouched: a reader
    /// that only needs to say what is waiting must not remove it.
    pub fn queued_commands_matching(
        &self,
        want: impl Fn(&CommandKind) -> bool,
    ) -> Vec<QueuedCommand> {
        let g = self.lock();
        g.commands
            .iter()
            .filter(|c| want(&c.kind))
            .cloned()
            .collect()
    }

    /// Mark a queued command as told it is waiting. True the first time only.
    pub fn mark_queued_said(&self, client_request_id: &str) -> bool {
        let mut g = self.lock();
        if g.queued_said.len() >= 1024 {
            g.queued_said.clear();
        }
        g.queued_said.insert(client_request_id.to_string())
    }

    /// Install the handler that answers head commands a running turn can take without the
    /// session reader. Set once by the session's harness at open.
    pub fn set_head_command_sink(&self, sink: Arc<dyn HeadCommandSink>) {
        *self.head_sink.lock().unwrap_or_else(|e| e.into_inner()) = Some(sink);
    }

    /// Remove one queued command by its request id, so the immediate handler and the reader
    /// cannot both answer it.
    pub fn take_command_by_id(&self, client_request_id: &str) -> Option<QueuedCommand> {
        let mut g = self.lock();
        let at = g
            .commands
            .iter()
            .position(|c| c.client_request_id == client_request_id)?;
        g.commands.remove(at)
    }

    /// The next take-back a running turn can act on, dropping the issuing head's still-queued
    /// prompts with it: a take-back recalls what that head queued and nothing else.
    pub fn try_withdraw_command(&self) -> bool {
        let mut g = self.lock();
        let Some(at) = (0..g.commands.len())
            .find(|&i| matches!(g.commands[i].kind, CommandKind::WithdrawPrompts))
        else {
            return false;
        };
        g.commands.withdraw_at(at);
        true
    }

    /// Every queued PROMPT, in order, leaving every other kind where it is. A session forked to
    /// continue this conversation takes them with it: left here they would run on the model that
    /// refused. Not `CommandQueue::taken`, because their rows are never written to this transcript.
    pub fn take_queued_prompts(&self) -> Vec<QueuedCommand> {
        self.take_queued_prompts_matching(|k| matches!(k, CommandKind::Prompt { .. }))
    }

    /// The queued prompts on the `steer` lane, in order, leaving the `queue` lane and every
    /// other kind where they are. These are the operator's own words typed while nothing could hear
    /// them - a re-ingest's carry, a turn still being got ready - and they belong ON TOP of the
    /// conversation being prefilled rather than behind it, opening a turn (and a second prefill)
    /// after. The `queue` lane is not taken: it says "as a turn of my own", and a carry has no turn
    /// to be beside.
    pub fn take_queued_steers(&self) -> Vec<QueuedCommand> {
        self.take_queued_prompts_matching(|k| {
            matches!(
                k,
                CommandKind::Prompt {
                    delivery: crate::protocol::PromptDelivery::Steer,
                    ..
                }
            )
        })
    }

    /// The queued prompts `take` accepts, in order, leaving everything else where it is - the body
    /// both prompt-taking doors above go through, so they cannot disagree about the lane.
    pub fn take_queued_prompts_matching(
        &self,
        take: impl Fn(&CommandKind) -> bool,
    ) -> Vec<QueuedCommand> {
        let mut g = self.lock();
        let mut took = Vec::new();
        let mut kept = VecDeque::with_capacity(g.commands.len());
        for c in std::mem::take(&mut g.commands.q) {
            if take(&c.kind) {
                took.push(c);
            } else {
                kept.push_back(c);
            }
        }
        g.commands.replace(kept);
        took
    }

    /// Prompts another hub handed over: back on this queue in their order, with the sender and the
    /// lane they were typed with. `at_seq` becomes this log's head, since theirs names another
    /// log. False when this hub is closed, and then the caller still holds them.
    pub fn adopt_prompts(&self, handed_over: Vec<QueuedCommand>) -> bool {
        if handed_over.is_empty() {
            return true;
        }
        let ring = {
            let mut g = self.lock();
            if g.closed {
                return false;
            }
            let at_seq = g.log.head_seq();
            for mut c in handed_over {
                c.at_seq = at_seq;
                g.commands.push_back(c);
            }
            self.cv.notify_all();
            g.bell.clone().map(|b| (b, g.log.session_id().to_string()))
        };
        if let Some((bell, id)) = ring {
            bell.ring(&id);
        }
        true
    }

    /// Shut the hub down. Every waiter wakes with [`Delivery::Closed`], and
    /// [`Hub::take_own_work`] returns [`OwnWork::Closed`].
    pub fn close(&self) {
        self.close_within(CLOSE_SAVE_WAIT);
    }

    /// Drop the sinks the session installed. They hold the session, which holds this hub, so
    /// a closed hub never drops until they go (`Registry::release`).
    pub fn release(&self) {
        let answers = self.lock().answers.take();
        drop(answers);
        self.head_sink
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        self.activity_source
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
    }

    /// [`Hub::close`] with a sentence for the heads rather than the default goodbye. Said BEFORE the
    /// close, so a head seated a moment later still reads it: a daemon's own start binds the socket
    /// before it opens the session, so the head is there when that open is refused.
    pub fn close_saying(&self, reason: impl Into<String>) {
        self.close_within_saying(CLOSE_SAVE_WAIT, reason)
    }

    /// Name the sentence the heads are owed at close, WITHOUT closing: for one reason said across
    /// every session of a daemon at once ([`Registry::close_for_restart_saying`]). A hub that has
    /// a reason of its own already keeps it — that one is the narrower fact about this session.
    pub fn say_closing(&self, reason: impl Into<String>) {
        let mut g = self.lock();
        if g.closing_reason.is_none() {
            g.closing_reason = Some(reason.into());
        }
    }

    /// [`Hub::close`] with this hub's share of one deadline a caller covering SEVERAL hubs keeps:
    /// [`Registry::close`] closes them all inside one [`CLOSE_SAVE_WAIT`], because the daemon's
    /// exit grace does not grow with the number of sessions it holds.
    pub fn close_within(&self, within: std::time::Duration) {
        self.close_within_saying(within, crate::protocol::bye::SHUTTING_DOWN)
    }

    /// [`Hub::close_within`] carrying WHICH ending this is, in the words of
    /// [`crate::protocol::bye`]. The reason is written before the close, so a head that attaches in
    /// the gap between the two still reads it rather than the fallback.
    ///
    /// The FIRST word is the goodbye: a hub closed for one named reason and then swept up by
    /// [`Registry::close`], which closes every hub it still holds with the shutdown sentence, must
    /// keep the reason that says what happened to IT. Relabelling it is the fallback defect again,
    /// and it was measured (held-fix5, 2027-01-01): a refused start said `held by the daemon of
    /// <folder>`, the shutdown overwrote that, and the head that attached in the gap read
    /// `daemon shutting down`.
    pub fn close_within_saying(&self, within: std::time::Duration, reason: impl Into<String>) {
        self.lock()
            .closing_reason
            .get_or_insert_with(|| reason.into());
        // The journal's last save first: the daemon exits right after its hubs close.
        if !self.journal_settled(within) {
            eprintln!(
                "  {} · queued prompts not saved at close",
                self.lock().log.session_id()
            );
        }
        let ring = {
            let mut g = self.lock();
            g.closed = true;
            g.bell.clone().map(|b| (b, g.log.session_id().to_string()))
        };
        self.cv.notify_all();
        // A closed hub is news for the cross-session worker too: it is blocked on
        // the bell, not on this condvar, and would otherwise sleep through a
        // shutdown that only concerns one of its sessions.
        if let Some((bell, id)) = ring {
            bell.ring(&id);
        }
    }

    /// Settled decisions, for a head that wants to check before it answers.
    pub fn settled(&self) -> StoredProjection {
        let g = self.lock();
        StoredProjection::of(g.log.retained())
    }
}

impl Inner {
    /// The view's snapshot, with the value asks this hub is holding added: a view never sees
    /// them, and a head that attaches after the ask was raised cannot derive it from a replay.
    fn snapshot_with_secrets(&self, at: u64, dropped: u64) -> Snapshot {
        let mut snap = self.view.snapshot(at, dropped);
        snap.open_secrets = secret_asks(&self.secrets);
        snap
    }

    /// Append, fold into the view, and push to every head. The whole of fan-out.
    fn append_and_fan(&mut self, event: SessionEvent) -> Envelope {
        self.append_and_fan_at(event, None)
    }

    fn append_and_fan_at(&mut self, event: SessionEvent, at: Option<u64>) -> Envelope {
        if matches!(event, SessionEvent::HeldResults { .. }) {
            self.held_now = Some(event.clone());
        }
        // The last activity, kept for the head that was not listening - see
        // [`Inner::activity_now`]. Recorded here, where every publish passes, rather than in
        // [`Hub::set_activity`], so a value replayed from a log read back into a hub is kept.
        if matches!(event, SessionEvent::ActivityChanged { .. }) {
            self.activity_now = Some(event.clone());
        }
        // The last fill, kept the same way: it is ephemeral, and the head that needs it most is
        // the one that was not attached when it was published.
        if let SessionEvent::Filling { done, total, .. } = &event {
            self.filling_now = (*done < *total).then(|| event.clone());
        }
        // And the retry line, which is `Filling`'s rule with the ending as the zero: a line that has
        // settled or gone is not in flight, so a head attaching now is not sent one it cannot end.
        if let SessionEvent::ModelRetry { ended, gone, .. } = &event {
            self.retry_now = (ended.is_none() && !*gone).then(|| event.clone());
        }
        self.tap.observe(self.log.session_id(), &event);
        let env = match at {
            Some(ts) => self.log.append_at(event, ts),
            None => self.log.append(event),
        };
        self.view.apply(&env);
        if let Some(d) = &mut self.disclosures
            && let Some((code, detail)) = crate::warning::warned_of(&env.event)
            && crate::warning::is_durable(&code)
        {
            d.sent += 1;
            let _ = d.tx.send(crate::view::Warned {
                code,
                detail,
                ts: env.ts,
            });
        }
        for h in &mut self.heads {
            if h.needs_resync.is_some() {
                // Already demoted; its queue is going to be thrown away.
                continue;
            }
            if h.queue.len() >= h.caps.queue.max(1) {
                // Demote, do not block and do not drop silently. The head is told,
                // by being handed a snapshot instead of a hole.
                h.queue.clear();
                h.needs_resync = Some(format!(
                    "queue of {} overflowed at seq {}",
                    h.caps.queue, env.seq
                ));
                continue;
            }
            h.queue.push_back(env.clone());
        }
        env
    }
}

/// What a head is sent for one logged event. A head that does not declare `row_bodies` reads no
/// body off an announcement, so it gets the announcement bare and the body as `TranscriptContent`
/// at the same seq; the log keeps the body once.
fn for_head(caps: &Caps, env: Envelope) -> Vec<Envelope> {
    if caps.row_bodies {
        return vec![env];
    }
    let Envelope {
        session_id,
        seq,
        ts,
        event,
    } = env;
    let make = |event| Envelope {
        session_id: session_id.clone(),
        seq,
        ts,
        event,
    };
    match event {
        SessionEvent::TranscriptAppended {
            item_id,
            kind,
            ledger_head,
            item: Some(item),
            body_bytes,
        } => vec![
            make(SessionEvent::TranscriptAppended {
                item_id: item_id.clone(),
                kind,
                ledger_head,
                item: None,
                body_bytes,
            }),
            make(SessionEvent::TranscriptContent { item_id, item }),
        ],
        event => vec![make(event)],
    }
}

#[cfg(test)]
#[cfg(test)]
mod tests;

#[cfg(test)]
mod mode_steering_tests {
    use super::*;

    /// A queued prompt is saved when accepted, unsaved when taken, and a new hub is handed it.
    #[test]
    fn a_queued_prompt_is_journaled_until_taken_and_put_back_by_a_new_hub() {
        use std::sync::{Arc, Mutex};
        struct Kept(Arc<Mutex<Vec<JournaledPrompt>>>);
        impl PromptJournal for Kept {
            fn save(&mut self, p: &[JournaledPrompt]) -> Result<(), String> {
                *self.0.lock().unwrap() = p.to_vec();
                Ok(())
            }
        }
        let kept = Arc::new(Mutex::new(Vec::new()));
        let hub = Hub::new("s-journal");
        assert_eq!(
            hub.journal_prompts(Box::new(Kept(kept.clone())), Vec::new()),
            0
        );
        let a = hub.attach("tui", "dead", Caps::default(), 0);
        hub.submit(
            &a.head_id,
            "c1",
            0,
            CommandKind::Prompt {
                text: "do the thing".into(),
                attachments: Vec::new(),
                context: None,
                from: None,
                delivery: Default::default(),
            },
        );
        assert!(hub.journal_settled(std::time::Duration::from_secs(5)));
        let saved = kept.lock().unwrap().clone();
        assert_eq!(saved.len(), 1, "an accepted prompt is saved");
        // The daemon is killed here. A new hub is handed what was saved.
        let again = Hub::new("s-journal");
        let n = again.journal_prompts(Box::new(Kept(Arc::new(Mutex::new(Vec::new())))), saved);
        assert_eq!(n, 1);
        match again.take_own_work() {
            OwnWork::Command(c) => assert!(
                matches!(&c.kind, CommandKind::Prompt { text, .. } if text == "do the thing"),
                "{c:?}"
            ),
            other => panic!("{other:?}"),
        }
        // Taking it keeps it saved until its row is stored, then the saved queue is empty.
        assert!(matches!(hub.take_own_work(), OwnWork::Command(_)));
        assert!(hub.journal_settled(std::time::Duration::from_secs(5)));
        assert_eq!(kept.lock().unwrap().len(), 1, "taken, not yet stored");
        hub.prompts_stored(&[]);
        assert!(hub.journal_settled(std::time::Duration::from_secs(5)));
        assert!(
            kept.lock().unwrap().is_empty(),
            "stored, so no longer saved"
        );
    }

    /// A journal whose store is locked by another process must not hold the session up: the
    /// prompt is accepted and taken at once, and saved when the store lets go.
    #[test]
    fn a_blocked_journal_holds_up_neither_the_submit_nor_the_take() {
        use std::sync::{Arc, Mutex, mpsc};
        use std::time::{Duration, Instant};
        struct Locked {
            gate: Arc<Mutex<mpsc::Receiver<()>>>,
            kept: Arc<Mutex<Vec<JournaledPrompt>>>,
        }
        impl PromptJournal for Locked {
            fn save(&mut self, p: &[JournaledPrompt]) -> Result<(), String> {
                let _ = self
                    .gate
                    .lock()
                    .unwrap()
                    .recv_timeout(Duration::from_secs(30));
                *self.kept.lock().unwrap() = p.to_vec();
                Ok(())
            }
        }
        let (release, gate) = mpsc::channel();
        let kept = Arc::new(Mutex::new(Vec::new()));
        let hub = Arc::new(Hub::new("s-journal-locked"));
        hub.journal_prompts(
            Box::new(Locked {
                gate: Arc::new(Mutex::new(gate)),
                kept: kept.clone(),
            }),
            Vec::new(),
        );
        let a = hub.attach("tui", "dead", Caps::default(), 0);
        let (done, finished) = mpsc::channel();
        let h = hub.clone();
        let head = a.head_id.clone();
        std::thread::spawn(move || {
            h.submit(
                &head,
                "c1",
                0,
                CommandKind::Prompt {
                    text: "tell me about it".into(),
                    attachments: Vec::new(),
                    context: None,
                    from: None,
                    delivery: Default::default(),
                },
            );
            let taken = matches!(
                h.take_own_work_until(Some(Instant::now() + Duration::from_secs(1))),
                OwnWork::Command(_)
            );
            let _ = done.send(taken);
        });
        let taken = finished.recv_timeout(Duration::from_secs(5));
        let _ = release.send(());
        let _ = release.send(());
        assert_eq!(
            taken,
            Ok(true),
            "the submit or the take waited on the journal's store write"
        );
        let _ = kept;
    }

    /// A prompt the journal could not save is not acked as kept: the daemon can exit before the
    /// save ever lands, so the head is told it is not saved rather than shown a queued prompt.
    #[test]
    fn a_prompt_accepted_during_a_failing_save_is_not_lost_at_close() {
        struct Failing;
        impl PromptJournal for Failing {
            fn save(&mut self, _: &[JournaledPrompt]) -> Result<(), String> {
                Err("database is locked".into())
            }
        }
        let hub = Hub::new("s-journal-failing");
        hub.journal_prompts(Box::new(Failing), Vec::new());
        let a = hub.attach("tui", "dead", Caps::default(), 0);
        let frame = hub.submit(
            &a.head_id,
            "c1",
            0,
            CommandKind::Prompt {
                text: "keep this".into(),
                attachments: Vec::new(),
                context: None,
                from: None,
                delivery: Default::default(),
            },
        );
        hub.close();
        drop(hub);
        let ServerFrame::Accepted { note, .. } = frame else {
            panic!("the prompt was refused: {frame:?}");
        };
        assert!(
            note.contains("not saved"),
            "the ack claims a prompt the store never held: {note:?}"
        );
    }

    /// Looking is not taking: `has_queued_prompt` exists so a round that backgrounded a job can
    /// decide to hand the floor back, and if it consumed what it found the operator's message
    /// would vanish from the worker's queue and be answered by nobody.
    #[test]
    fn peeking_at_a_queued_prompt_leaves_it_for_the_worker() {
        let hub = Hub::new("s-peek");
        let a = hub.attach("tui", "dead", Caps::default(), 0);
        assert!(!hub.has_queued_prompt(), "nothing queued yet");

        hub.submit(
            &a.head_id,
            "c1",
            0,
            CommandKind::Prompt {
                text: "stop and look at this".into(),
                attachments: Vec::new(),
                context: None,
                from: None,
                delivery: Default::default(),
            },
        );
        assert!(hub.has_queued_prompt());
        // Twice, because the whole point is that the first look changed nothing.
        assert!(hub.has_queued_prompt());
        assert!(
            matches!(
                hub.take_own_work(),
                OwnWork::Command(QueuedCommand {
                    kind: CommandKind::Prompt { .. },
                    ..
                })
            ),
            "the prompt must still be there for the worker"
        );
        assert!(!hub.has_queued_prompt(), "and gone once it is taken");
    }

    fn prompt_on(text: &str, delivery: crate::protocol::PromptDelivery) -> CommandKind {
        CommandKind::Prompt {
            text: text.into(),
            attachments: Vec::new(),
            context: None,
            from: None,
            delivery,
        }
    }

    fn text_of(c: &QueuedCommand) -> &str {
        match &c.kind {
            CommandKind::Prompt { text, .. } => text,
            other => panic!("not a prompt: {other:?}"),
        }
    }

    /// The two lanes mid-turn: a steer reaches the running turn, a queued prompt waits for the
    /// worker and opens the next turn, and neither is mistaken for the other.
    #[test]
    fn a_queued_prompt_waits_for_the_turn_and_a_steer_does_not() {
        use crate::protocol::PromptDelivery::{Queue, Steer};
        let hub = Hub::new("s-lanes");
        let a = hub.attach("tui", "dead", Caps::default(), 0);
        hub.submit(&a.head_id, "c0", 0, prompt_on("start", Steer));
        let OwnWork::Command(first) = hub.take_own_work() else {
            panic!("the worker takes the first prompt");
        };
        assert_eq!(text_of(&first), "start");

        // Mid-turn: queued first, steered second, so order alone would hand over the wrong one.
        hub.submit(&a.head_id, "c1", 0, prompt_on("after this", Queue));
        assert!(
            !hub.has_queued_prompt(),
            "a queued prompt is not waiting on this turn"
        );
        assert!(hub.try_steering_command().is_none());
        hub.submit(&a.head_id, "c2", 0, prompt_on("and also", Steer));
        assert!(hub.has_queued_prompt());
        let steer = hub
            .try_steering_command()
            .expect("the steer reaches the turn");
        assert_eq!(text_of(&steer), "and also");
        assert!(
            hub.try_steering_command().is_none(),
            "the queued one stays queued"
        );

        // The turn ends: the worker's next command is the queued prompt, a turn of its own.
        let OwnWork::Command(next) = hub.take_own_work() else {
            panic!("the queued prompt is the worker's next command");
        };
        assert_eq!(text_of(&next), "after this");
    }

    /// A queued prompt is taken back by the head's withdraw, as a steer is.
    #[test]
    fn a_queued_prompt_can_be_withdrawn_before_its_turn() {
        use crate::protocol::PromptDelivery::Queue;
        let hub = Hub::new("s-lanes-withdraw");
        let a = hub.attach("tui", "dead", Caps::default(), 0);
        hub.submit(&a.head_id, "c1", 0, prompt_on("never mind", Queue));
        hub.submit(&a.head_id, "c2", 0, CommandKind::WithdrawPrompts);
        assert!(hub.try_withdraw_command(), "the take-back was acted on");
        assert!(
            hub.try_command().is_none(),
            "nothing is left to open a turn"
        );
    }

    /// The queue read and the named take-back, the two doors the head-api opens: rows of both
    /// lanes are listed in the order they will run, another head may take a named row off -
    /// the queuing head may be gone - and a target that is not in the queue answers `Rejected`
    /// in its own frame rather than quietly doing nothing.
    #[test]
    fn a_named_row_comes_off_the_queue_and_an_unknown_one_is_refused() {
        use crate::protocol::{PromptDelivery::Queue, PromptDelivery::Steer, ServerFrame};
        let hub = Hub::new("s-queue-route");
        let a = hub.attach("tui", "dead", Caps::default(), 0);
        let b = hub.attach("librechat", "chat", Caps::default(), 0);
        hub.submit(&a.head_id, "c1", 0, prompt_on("wait for me", Queue));
        hub.submit(&a.head_id, "c2", 0, prompt_on("join the turn", Steer));
        let rows = hub.queued_prompts();
        assert_eq!(rows.len(), 2, "both lanes are on the queue read");
        assert_eq!((rows[0].id.as_str(), rows[0].delivery), ("c1", Queue));
        assert_eq!((rows[1].id.as_str(), rows[1].delivery), ("c2", Steer));
        assert_eq!(rows[0].head_id, a.head_id);
        assert_eq!(rows[0].text, "wait for me");

        // Not the head that queued it: the row is named, and any attached head may name it.
        let f = hub.submit(
            &b.head_id,
            "w1",
            0,
            CommandKind::WithdrawPrompt {
                target: "c1".into(),
            },
        );
        let ServerFrame::Accepted { note, .. } = f else {
            panic!("the named take-back was not accepted: {f:?}")
        };
        assert!(note.contains("c1"), "{note}");
        let rows = hub.queued_prompts();
        assert_eq!(rows.len(), 1, "only the named row came off");
        assert_eq!(rows[0].id, "c2");

        // The same target again: that row is already gone, and the answer says so.
        let f = hub.submit(
            &b.head_id,
            "w2",
            0,
            CommandKind::WithdrawPrompt {
                target: "c1".into(),
            },
        );
        let ServerFrame::Rejected { reason, .. } = f else {
            panic!("a second take-back of a gone row must be refused: {f:?}")
        };
        assert!(reason.contains("not queued"), "{reason}");
        // And the take-back itself never queues: the worker still has only the steer row.
        let OwnWork::Command(next) = hub.take_own_work() else {
            panic!("the steer row is the worker's next command");
        };
        assert_eq!(text_of(&next), "join the turn");
    }

    /// An ask the asker takes back while it is still queued behind a turn is taken off
    /// here, so it never reaches a card - and the take-back is not queued in its place.
    #[test]
    fn a_taken_back_ask_still_in_the_queue_never_reaches_a_card() {
        let hub = Hub::new("s-mode-withdraw");
        let a = hub.attach("tui", "dead", Caps::default(), 0);
        hub.submit(
            &a.head_id,
            "c1",
            0,
            CommandKind::ModeConfirm {
                name: "allow-all".into(),
                seat: String::new(),
            },
        );
        let f = hub.submit(
            &a.head_id,
            "w1",
            0,
            CommandKind::ModeWithdraw { ask: "c1".into() },
        );
        let crate::protocol::ServerFrame::Accepted { note, .. } = f else {
            panic!("the take-back was not accepted: {f:?}")
        };
        assert!(note.contains("taken off"), "{note}");
        assert!(
            hub.try_command().is_none(),
            "neither the ask nor its take-back is left on the queue"
        );
    }

    /// A take-back for an ask the worker already took is queued itself: that ask is the
    /// harness's to close, and only it knows whether it is open.
    #[test]
    fn a_take_back_for_an_ask_the_worker_took_is_queued_for_the_harness() {
        let hub = Hub::new("s-mode-withdraw-open");
        let a = hub.attach("tui", "dead", Caps::default(), 0);
        hub.submit(
            &a.head_id,
            "c1",
            0,
            CommandKind::ModeConfirm {
                name: "allow-all".into(),
                seat: String::new(),
            },
        );
        assert!(matches!(
            hub.try_command().expect("the worker took the ask").kind,
            CommandKind::ModeConfirm { .. }
        ));
        let f = hub.submit(
            &a.head_id,
            "w1",
            0,
            CommandKind::ModeWithdraw { ask: "c1".into() },
        );
        let crate::protocol::ServerFrame::Accepted { note, .. } = f else {
            panic!("the take-back was not accepted: {f:?}")
        };
        assert!(note.contains("taken back"), "{note}");
        assert!(matches!(
            hub.try_command().expect("the take-back is queued").kind,
            CommandKind::ModeWithdraw { ask } if ask == "c1"
        ));
    }

    /// A take-back names its own ask by its own id: another head's, or another id, takes nothing
    /// off the queue, and the ask stays ahead of both.
    #[test]
    fn a_take_back_names_its_own_ask_by_its_own_id() {
        let hub = Hub::new("s-mode-withdraw-id");
        let a = hub.attach("tui", "dead", Caps::default(), 0);
        let b = hub.attach("tui", "other", Caps::default(), 0);
        hub.submit(
            &a.head_id,
            "c1",
            0,
            CommandKind::ModeConfirm {
                name: "allow-all".into(),
                seat: String::new(),
            },
        );
        hub.submit(
            &b.head_id,
            "w1",
            0,
            CommandKind::ModeWithdraw { ask: "c1".into() },
        );
        hub.submit(
            &a.head_id,
            "w2",
            0,
            CommandKind::ModeWithdraw { ask: "c9".into() },
        );
        let kinds: Vec<CommandKind> = (0..3)
            .map(|_| hub.try_command().expect("three commands were queued").kind)
            .collect();
        assert!(
            matches!(kinds[0], CommandKind::ModeConfirm { .. }),
            "the ask was taken off by a take-back that was not its own: {kinds:?}"
        );
        assert!(
            kinds[1..]
                .iter()
                .all(|k| matches!(k, CommandKind::ModeWithdraw { .. })),
            "{kinds:?}"
        );
    }

    /// An interrupt is not a prompt: it stops the turn through its own path, and a
    /// yield that fired on it would end turns the operator only meant to cut short.
    #[test]
    fn an_interrupt_is_not_a_queued_prompt() {
        let hub = Hub::new("s-peek2");
        let a = hub.attach("tui", "dead", Caps::default(), 0);
        hub.submit(
            &a.head_id,
            "c1",
            0,
            CommandKind::Interrupt {
                reason: "esc".into(),
                by: crate::stop::StopCause::Person,
            },
        );
        assert!(!hub.has_queued_prompt());
    }

    /// The daemon may interrupt, may relay a parent's message, and nothing else. The door exists
    /// because killing a subagent should not also lose what it was told.
    #[test]
    fn the_daemon_may_interrupt_and_relay_and_nothing_else() {
        let hub = Hub::new("s-daemon-door");

        // A parent's correction to a subagent in flight, relayed by the daemon because the
        // parent is seated in another session's hub. It must not be recorded as the daemon: the
        // child's trail has to name which parent spoke, or the correction is advice from nowhere.
        let relay = hub.submit(
            DAEMON_SUBMITTER,
            "task_message-1",
            0,
            CommandKind::Message {
                from: "s-parent".into(),
                text: "stop and report what you have".into(),
                intent: None,
            },
        );
        assert!(
            matches!(relay, ServerFrame::Accepted { .. }),
            "the daemon's relay of a parent's message was refused: {relay:?}"
        );
        // Taken mid-turn, which is the only thing that makes it *live* correction: a message
        // that waits for the worker arrives after the turn it was meant to steer.
        let queued = hub
            .try_steering_command()
            .expect("a relayed message is not mid-turn steering, so it waited for the worker");
        assert_eq!(
            queued.identity, "s-parent",
            "the postman was recorded as the speaker: {queued:?}"
        );
        assert_eq!(queued.head_id, DAEMON_SUBMITTER);
        assert!(
            matches!(queued.kind, CommandKind::Message { .. }),
            "the wrong kind came back: {queued:?}"
        );

        // The thing the daemon actually needs: stop a turn in a session where none of our heads
        // is seated, which is every subagent from the parent's point of view.
        let ok = hub.submit(
            DAEMON_SUBMITTER,
            "job_kill-1",
            0,
            CommandKind::Interrupt {
                reason: "the parent asked for this turn to stop".into(),
                by: crate::stop::StopCause::Parent,
            },
        );
        assert!(
            matches!(ok, ServerFrame::Accepted { .. }),
            "the daemon's own interrupt was refused: {ok:?}"
        );

        // And nothing else. Each of these would be the daemon impersonating somebody.
        for (kind, what) in [
            (
                CommandKind::Prompt {
                    text: "speak as the operator".into(),
                    attachments: Vec::new(),
                    context: None,
                    from: None,
                    delivery: Default::default(),
                },
                "send a prompt",
            ),
            (CommandKind::Compact, "force a compaction"),
        ] {
            let r = hub.submit(DAEMON_SUBMITTER, "c2", 0, kind);
            match r {
                ServerFrame::Rejected { reason, .. } => {
                    assert_eq!(reason, "not attached", "the daemon was allowed to {what}")
                }
                other => panic!("the daemon was allowed to {what}: {other:?}"),
            }
        }

        // And the rule the door is an exception TO still holds: `not attached` is what a name
        // nobody minted gets, for an interrupt like anything else - an exception that swallowed
        // the rule would be worse than the bug it fixes.
        let r = hub.submit(
            "nobody",
            "c3",
            0,
            CommandKind::Interrupt {
                reason: "?".into(),
                by: crate::stop::StopCause::Unsaid,
            },
        );
        match r {
            ServerFrame::Rejected { reason, .. } => assert_eq!(reason, "not attached"),
            other => panic!("a name nobody minted was admitted: {other:?}"),
        }
    }

    /// A mode change reaches a running turn: left in the queue it moved nothing, and the turn
    /// went on asking under the old point until the model stopped.
    #[test]
    fn a_mode_command_is_taken_mid_turn_and_a_compaction_still_waits() {
        let hub = Hub::new("s1");
        let a = hub.attach("tui", "dead", Caps::default(), 0);

        hub.submit(&a.head_id, "c1", 0, CommandKind::Compact);
        hub.submit(
            &a.head_id,
            "c2",
            0,
            CommandKind::Mode {
                name: "allow-all".into(),
                consented: true,
            },
        );

        // The mode is taken now, from inside the turn.
        let got = hub.try_mode_command().expect("a mode command");
        match got.kind {
            CommandKind::Mode { name, consented } => {
                assert_eq!(name, "allow-all");
                assert!(consented, "the operator's confirmation travelled with it");
            }
            other => panic!("took the wrong command: {other:?}"),
        }
        // Once. A second poll finds nothing rather than re-applying it.
        assert!(hub.try_mode_command().is_none());

        // And the compaction queued in front of it is untouched: it belongs to the
        // worker, at the end of the turn, exactly as before.
        assert!(
            hub.try_steering_command().is_none(),
            "a compaction is not steering"
        );
        assert!(
            matches!(
                hub.take_own_work(),
                OwnWork::Command(QueuedCommand {
                    kind: CommandKind::Compact,
                    ..
                })
            ),
            "the compaction was eaten"
        );
    }

    /// A door call issued during a turn is taken by the turn: a door that only opened at idle
    /// would be worth a fraction of what it is for.
    #[test]
    fn a_door_call_issued_during_a_turn_is_taken_by_the_turn() {
        let hub = Hub::new("s");
        let head = hub.attach("tui", "dead", Caps::default(), 0);

        // A head with its own tool runtime: the daemon admits and the HEAD runs it.
        hub.submit(
            &head.head_id,
            "c1",
            0,
            CommandKind::OperatorCall {
                call_id: "h1-1".into(),
                name: "web_fetch".into(),
                arguments: r#"{"url":"http://example.invalid"}"#.into(),
                who: "dead".into(),
                execute: false,
            },
        );
        assert!(
            hub.try_head_run_command().is_none(),
            "a call the head runs itself is not the daemon's to run mid-turn"
        );

        // And one the daemon runs, which is the deposit.
        hub.submit(
            &head.head_id,
            "c2",
            0,
            CommandKind::OperatorCall {
                call_id: "h1-2".into(),
                name: "read".into(),
                arguments: r#"{"path":"crates/tui/src/app.rs"}"#.into(),
                who: "dead".into(),
                execute: true,
            },
        );
        let got = hub.try_head_run_command().expect("the daemon's own call");
        match got.kind {
            CommandKind::OperatorCall {
                call_id,
                name,
                who,
                execute,
                ..
            } => {
                assert_eq!(call_id, "h1-2");
                assert_eq!(name, "read");
                assert_eq!(
                    who, "dead",
                    "the identity the corpus records as `human:<who>`"
                );
                assert!(execute, "and the daemon is the one that runs it");
            }
            other => panic!("took the wrong command: {other:?}"),
        }
        // Once, and the head's own call is STILL THERE for the worker - not dropped, which
        // would leave its result arriving for a call nothing admitted.
        assert!(hub.try_head_run_command().is_none());
        let left = hub
            .try_command()
            .expect("the head's own call is still queued");
        assert!(
            matches!(left.kind, CommandKind::OperatorCall { execute: false, .. }),
            "{:?}",
            left.kind
        );
    }

    /// The turn's own picker takes what it asks for and nothing else: the door `/models` reaches
    /// a retrying turn through.
    #[test]
    fn the_turns_own_picker_takes_what_it_asks_for_and_leaves_the_rest() {
        let hub = Hub::new("s");
        let head = hub.attach("tui", "dead", Caps::default(), 0);

        // In front of the one the turn wants, and refused by its predicate.
        hub.submit(
            &head.head_id,
            "c1",
            0,
            CommandKind::Slash {
                line: "models dense78".into(),
            },
        );
        hub.submit(
            &head.head_id,
            "c2",
            0,
            CommandKind::Slash {
                line: "models glm/glm-4.6".into(),
            },
        );
        // And one behind it, for the same reason the mode test keeps one: the queue is
        // not drained by taking from the middle of it.
        hub.submit(&head.head_id, "c3", 0, CommandKind::Compact);

        let want = |k: &CommandKind| matches!(k, CommandKind::Slash { line } if line == "models glm/glm-4.6");
        let got = hub
            .try_command_for_running_turn(want)
            .expect("the switch the turn can apply");
        match got.kind {
            CommandKind::Slash { line } => assert_eq!(line, "models glm/glm-4.6"),
            other => panic!("took the wrong command: {other:?}"),
        }
        // Once.
        assert!(hub.try_command_for_running_turn(want).is_none());

        // The refused one is still there, and still first. Order is the promise a person reads
        // off the queue, and a picker that reordered it would apply their two switches backwards.
        let first = hub
            .try_command()
            .expect("the refused switch is still queued");
        match first.kind {
            CommandKind::Slash { line } => assert_eq!(line, "models dense78"),
            other => panic!("the queue was reordered: {other:?}"),
        }
        assert!(
            matches!(
                hub.take_own_work(),
                OwnWork::Command(QueuedCommand {
                    kind: CommandKind::Compact,
                    ..
                })
            ),
            "the compaction behind it was eaten"
        );
    }

    /// A closed hub still hands over what was queued for the head, ordered rather than raced.
    #[test]
    fn a_closed_hub_delivers_what_was_queued_before_it_says_closed() {
        let hub = Hub::new("ordered-shutdown");
        let head = hub.attach("h", "tui", Caps::default(), 0).head_id;

        // No drain first, and that is not an omission: a snapshot attach leaves this head's
        // queue empty and `next_batch` on an empty queue of an OPEN hub blocks on its condvar.
        // Publish, then close, then ask, so the first answer is the event.
        hub.publish(SessionEvent::Warning {
            code: "daemon_stopping".into(),
            detail: "`dead` asked this daemon to stop".into(),
            compaction: None,
        });
        hub.close();

        let first = hub.next_batch(&head, 256);
        match &first {
            Delivery::Events(b) => assert!(
                b.events().iter().any(|e| matches!(
                    &e.event,
                    SessionEvent::Warning { code, .. } if code == "daemon_stopping"
                )),
                "the event that WAS queued must be delivered, not dropped: {b:?}"
            ),
            other => panic!(
                "a closed hub with a queued event returned {other:?}; the head would \
                 never be told why the daemon went"
            ),
        }

        // And only now, with the queue empty, does it say closed.
        assert_eq!(
            hub.next_batch(&head, 256),
            Delivery::Closed,
            "the hub must still report Closed once it has delivered what it owed"
        );
    }
}

/// A slash line with its secret arguments masked: the value after `--key`, `--api-key` or
/// `--token`, or in `--key=VALUE`, becomes `•••`. For anything that persists or echoes a command line.
pub fn redact_key_args(line: &str) -> String {
    let mut out: Vec<String> = Vec::new();
    let mut mask_next = false;
    for word in line.split(' ') {
        if mask_next && !word.is_empty() {
            out.push("•••".into());
            mask_next = false;
            continue;
        }
        match word.split_once('=') {
            Some((flag @ ("--key" | "--api-key" | "--token"), _)) => {
                out.push(format!("{flag}=•••"))
            }
            _ => {
                if matches!(word, "--key" | "--api-key" | "--token") {
                    mask_next = true;
                }
                out.push(word.to_string());
            }
        }
    }
    out.join(" ")
}

#[cfg(test)]
mod redact_tests {
    use super::redact_key_args;

    #[test]
    fn a_key_argument_never_survives_into_the_note() {
        assert_eq!(
            redact_key_args("models deepseek --key sk-abc123"),
            "models deepseek --key •••"
        );
        assert_eq!(
            redact_key_args("models glm --api-key=xyz"),
            "models glm --api-key=•••"
        );
        assert_eq!(
            redact_key_args("models grok  --key  k"),
            "models grok  --key  •••"
        );
        assert_eq!(redact_key_args("models deepseek"), "models deepseek");
        assert!(!redact_key_args("models x --key sk-SECRET y").contains("SECRET"));
        assert_eq!(
            redact_key_args("flowy login seat --token tok-SECRET"),
            "flowy login seat --token •••"
        );
    }
}
