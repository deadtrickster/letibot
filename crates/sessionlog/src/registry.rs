//! Many sessions behind one socket: a `Hub` per session, and the management over them.
//!
//! ```text
//!            ┌─────────── Registry ───────────┐
//!   head ────┤  "s-1" → Hub ─┐                │
//!   head ────┤  "s-2" → Hub ─┼── Bell ────────┼──> a reader per session
//!   head ────┤  "s-3" → Hub ─┘                │    (harnessd's `sessions::Court`)
//!            └────────────────────────────────┘
//! ```
//!
//! `Hub` stays per-session by construction, and nothing here reaches inside one: the ledger, the
//! region and the prefix invariant are per session, and the registry only decides which hub exists,
//! which one a bare attach lands on, and which are waiting for their own reader.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Instant;

use crate::fleet::{FleetRow, FleetState};
use crate::hub::{CommandKind, DAEMON_SUBMITTER, Hub, QueuedCommand, SessionStatus};
use crate::log::LogBounds;
use crate::origin::SessionOrigin;
use crate::protocol::{REJECT_HELD_ELSEWHERE, bye};
use crate::stop::StopCause;
use crate::view::ViewBounds;

/// A wake shared by every session in a registry. Not a channel: a channel needs the hub to own a
/// `Sender`, and a hub that owns one cannot be moved away.
#[derive(Debug, Default)]
pub struct Bell {
    inner: Mutex<BellInner>,
    cv: Condvar,
}

#[derive(Debug, Default)]
struct BellInner {
    pending: VecDeque<String>,
    /// Sessions that exist and have not been opened yet. A separate queue, because `pending`
    /// is arrival order across sessions and a create put in it makes a session's first command
    /// jump ahead of one submitted before it.
    opens: VecDeque<String>,
    /// Sessions something inside the daemon woke, with no command behind it. A third queue because
    /// a wake has no head and no `client_request_id` to be fair to. Each entry carries what rung it,
    /// because one kind can be taken back and the others cannot.
    wakes: VecDeque<(String, Wake)>,
    /// Sessions something asked to be closed. A fourth queue because the session is already out of
    /// the registry by then, and the worker must still hear it.
    closes: VecDeque<(String, StopCause)>,
    /// Wakes served in a row while the caller's clock was already due. See
    /// [`WAKES_AHEAD_OF_A_DUE_CLOCK`].
    wakes_while_due: usize,
    closed: bool,
}

/// How many wakes a due clock waits behind before the worker is answered `Idle`. Not zero: a
/// clock that jumped every wake would run a session nobody asked to run.
pub const WAKES_AHEAD_OF_A_DUE_CLOCK: usize = 8;

/// What a wake was rung for, as far as the drop goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Wake {
    /// A background job or a subagent settled. The settlement is still in its queue, so a turn
    /// stopped or failed can take this wake back: the next turn takes the settlement.
    Settlement,
    /// Anything else - a monitor's firing, a queue notice, a room question, a session put back to
    /// work. Nothing queues a second copy of those, so one taken back is a fact nobody hears.
    Other,
}

/// What a wake was about.
enum Ring {
    Open(String),
    Command(String),
    Woken(String),
    /// Let go of a session, with the cause its children's rows keep: a person's close and the idle
    /// reaper's are the same act on the session and not the same fact about its subtree.
    Close(String, StopCause),
}

impl Bell {
    pub fn new() -> Arc<Bell> {
        Arc::new(Bell::default())
    }

    /// Say that `session_id` has something for the worker.
    pub fn ring(&self, session_id: &str) {
        {
            let mut g = self.lock();
            g.pending.push_back(session_id.to_string());
        }
        self.cv.notify_all();
    }

    /// Say that something inside the daemon woke this session, with no command behind it: a ring
    /// with no command is swallowed by the worker's own door. Rung as [`Wake::Other`], because that
    /// is what every caller but a settlement's ring is: a fact nothing queues twice.
    pub fn ring_wake(&self, session_id: &str) {
        self.ring_wake_for(session_id, Wake::Other);
    }

    /// A settlement rang: a job or a subagent ended, and its completion is in the session's queue.
    /// The one wake a stopped or failed turn takes back - see [`Bell::drop_wakes`].
    pub fn ring_settlement_wake(&self, session_id: &str) {
        self.ring_wake_for(session_id, Wake::Settlement);
    }

    /// One entry per session, and the second ring of a different kind upgrades it: only a
    /// settlement's can be taken back, so the entry keeps the answer the drop has to give.
    fn ring_wake_for(&self, session_id: &str, why: Wake) {
        {
            let mut g = self.lock();
            if let Some(i) = g.wakes.iter().position(|(w, _)| w == session_id) {
                if why == Wake::Other {
                    g.wakes[i].1 = Wake::Other;
                }
                return;
            }
            g.wakes.push_back((session_id.to_string(), why));
        }
        self.cv.notify_all();
    }

    /// Take back a settlement's wake this session has not been served: a turn that was stopped or
    /// failed must not be followed by one the settlement started. What it was rung for stays
    /// queued, for the next turn. Any other wake stays too - nothing else holds a copy of it.
    pub fn drop_wakes(&self, session_id: &str) {
        self.lock()
            .wakes
            .retain(|(w, why)| w != session_id || *why != Wake::Settlement);
    }

    /// Say that `session_id` exists and nothing has opened it yet.
    pub fn ring_open(&self, session_id: &str) {
        {
            let mut g = self.lock();
            g.opens.push_back(session_id.to_string());
        }
        self.cv.notify_all();
    }

    /// Say that `session_id` is to be let go of - see [`BellInner::closes`] - and by whom.
    pub fn ring_close(&self, session_id: &str, by: StopCause) {
        {
            let mut g = self.lock();
            g.closes.push_back((session_id.to_string(), by));
        }
        self.cv.notify_all();
    }

    /// Wake every waiter, for good. `next` then returns `None`.
    pub fn close(&self) {
        self.lock().closed = true;
        self.cv.notify_all();
    }

    pub fn is_closed(&self) -> bool {
        self.lock().closed
    }

    /// Block until `session_id` has a wake queued, or until `deadline` passes: `false` at the
    /// deadline, and `true` when one was taken off the queue for the caller.
    ///
    /// Any kind of wake for that session is taken, not only a settlement's, because the queue holds
    /// one entry per session and a later settlement's ring is dropped while another kind sits there
    /// (`ring_wake_for`'s dedupe). Nothing is lost by taking it: the settlement behind a wake is in
    /// the harness's own queue, and the turn a wake opens reads that queue. The one caller is a
    /// one-shot's own loop - it has no worker to leave the other kinds for and nothing else to do
    /// while a job it started runs - so a condvar wait here is a wake ARRIVING, never a poll.
    pub fn wait_wake(&self, session_id: &str, deadline: Option<Instant>) -> bool {
        let mut g = self.lock();
        loop {
            if let Some(i) = g.wakes.iter().position(|(w, _)| w == session_id) {
                g.wakes.remove(i);
                return true;
            }
            if g.closed {
                return false;
            }
            let left = deadline.map(|d| d.saturating_duration_since(Instant::now()));
            if left == Some(std::time::Duration::ZERO) {
                return false;
            }
            g = match left {
                Some(d) => {
                    let (guard, out) = self
                        .cv
                        .wait_timeout(g, d)
                        .unwrap_or_else(|e| e.into_inner());
                    if out.timed_out() {
                        return false;
                    }
                    guard
                }
                None => self.cv.wait(g).unwrap_or_else(|e| e.into_inner()),
            };
        }
    }

    /// Block until some session has been rung. `None` once the bell is closed and drained: a
    /// shutdown does not discard a command already accepted and announced on the log, because a
    /// head was told `Accepted` and the announcement is in the transcript.
    pub fn next(&self) -> Option<String> {
        let mut g = self.lock();
        loop {
            if let Some(id) = g.pending.pop_front() {
                return Some(id);
            }
            if g.closed {
                return None;
            }
            g = self.cv.wait(g).unwrap_or_else(|e| e.into_inner());
        }
    }

    /// Block until there is either a session to open or a session to serve, giving up at
    /// `deadline`. Opens first: a session not open cannot be served.
    fn next_any_until(&self, deadline: Option<Instant>) -> RingWait {
        let mut g = self.lock();
        loop {
            // A close comes first: the session it is about no longer exists, so every other
            // queue's entry for it would be dropped and the harness stays held for ever.
            if let Some((id, by)) = g.closes.pop_front() {
                return RingWait::Ring(Ring::Close(id, by));
            }
            if let Some(id) = g.opens.pop_front() {
                return RingWait::Ring(Ring::Open(id));
            }
            if let Some(id) = g.pending.pop_front() {
                return RingWait::Ring(Ring::Command(id));
            }
            // A due clock waits behind at most [`WAKES_AHEAD_OF_A_DUE_CLOCK`] wakes: looking at
            // the deadline only when every queue was empty meant a steady stream of wakes kept
            // `Idle` from ever coming. A head's command still outranks the clock.
            let due = deadline.is_some_and(|d| Instant::now() >= d);
            if due && !g.wakes.is_empty() && g.wakes_while_due >= WAKES_AHEAD_OF_A_DUE_CLOCK {
                g.wakes_while_due = 0;
                return RingWait::Idle;
            }
            // Last, and deliberately: a wake has nobody waiting on it, and draining wakes first
            // would let a chatty monitor put itself in front of the operator.
            if let Some((id, _)) = g.wakes.pop_front() {
                g.wakes_while_due = if due { g.wakes_while_due + 1 } else { 0 };
                return RingWait::Ring(Ring::Woken(id));
            }
            if g.closed {
                return RingWait::Closed;
            }
            // Every queue above is empty, so this is where the clock is allowed in.
            let timed_out = match deadline {
                Some(d) => {
                    let now = Instant::now();
                    if now >= d {
                        return RingWait::Idle;
                    }
                    let (guard, out) = self
                        .cv
                        .wait_timeout(g, d - now)
                        .unwrap_or_else(|e| e.into_inner());
                    g = guard;
                    out.timed_out()
                }
                None => {
                    g = self.cv.wait(g).unwrap_or_else(|e| e.into_inner());
                    false
                }
            };
            if timed_out {
                return RingWait::Idle;
            }
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, BellInner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// What the worker found: work, the clock, or the bell closing. `Idle` is not an error: it is
/// the deadline passing with nothing to do.
#[allow(clippy::large_enum_variant)] // a thin wrapper over Work; the size is Work's, allowed once there
pub enum WorkOrIdle {
    Work(Work),
    Idle,
    Closed,
}

/// The bell's answer when it is allowed to give up on the clock. Three and not two: `Option`
/// cannot say nothing to do, for now, distinctly from there is nothing at all.
enum RingWait {
    Ring(Ring),
    Idle,
    Closed,
}

/// What the daemon knows about a session that the log does not: its title, when it was made, and
/// what it is talking to. A picker is drawn from this.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct SessionBrief {
    pub session_id: String,
    /// A human name. Empty until it has one, and a head shows a short id then. Set once, and then
    /// only on purpose, by `--title` or `/rename`.
    pub title: String,
    /// Unix millis when the daemon created it.
    pub created_ms: u64,
    /// Everything the log knows, cut in one lock. All zeroes for a session only in the store, which
    /// has no hub to cut.
    pub status: SessionStatus,
    /// What this session is talking to.
    pub wiring: SessionWiring,
    /// Whether this daemon holds a hub for it. `false` means it is on disk and has to
    /// be resumed ([`crate::protocol::ClientFrame::ResumeSession`]) before it can be
    /// switched to.
    pub live: bool,
    /// Transcript rows the store holds. Zero for a live session in a daemon with no store, which
    /// is a real state and not a missing measurement.
    pub stored_items: u32,
    /// The session that spawned this one as a subagent, or `None` for a top-level
    /// session. A head draws a subagent tree from this without reaching the store.
    pub parent_session_id: Option<String>,
    /// The last turn's prompt tokens, from the session's own row, or `None` before a turn has
    /// finished. A head that attaches after a daemon restart shows the context from this: the
    /// snapshot's turn state is ephemeral and a rebuilt view has none.
    pub context_tokens: Option<u64>,
    /// The last turn's cached tokens, for the cache %. `None` with `context_tokens`.
    pub context_cached: Option<u64>,
    /// How the stored conversation's last turn ended, off its last row, or `None` for a session
    /// with no rows: the one fact a head cannot get from the live view.
    #[serde(default)]
    pub stored_end: Option<StoredEnd>,
    /// This session's idle plan-check is paused, and until when. Live sessions only: a pause
    /// never outlives the daemon holding it.
    #[serde(default)]
    pub nags_paused: Option<NagPause>,
    /// How many questions this session's board is waiting on the OPERATOR for: rows with an open
    /// `TodoNeed::Operator` edge. The picker marks it.
    #[serde(default)]
    pub waits_on_operator: usize,
    /// Every ask this session is blocked on, typed: its open cards and its board's operator rows.
    /// The mark and the state a reader draws come from this, never from words.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pending: Vec<letibot_transcript::pending::Pending>,
    /// A subagent's name, its slug, or empty for a session nobody named: every root, and a child
    /// spawned before children had slugs.
    #[serde(default)]
    pub slug: String,
    /// Who this session is for: the operator's own conversation, or one of the kinds a harness
    /// makes for itself. See [`crate::SessionOrigin`].
    #[serde(default)]
    pub origin: SessionOrigin,
    /// When this session last MOVED: its last transcript row's time, or its creation when it has
    /// none. `created_ms` never changes and answers a different question.
    #[serde(default)]
    pub moved_ms: u64,
    /// The role this session was seated as - a profile's name (`explore`, `reviewer`), or the seat
    /// it was seated on. For a live session the daemon writes it at open; for one on disk it is the
    /// profile its run record names, else the seat the row kept. Empty for a row older than either.
    #[serde(default)]
    pub role: String,
    /// This session's shadow, when it has one running: what the operator reads on the watched
    /// session's bar and on the shadow's own row. Live only, so `None` for a row on disk.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shadow: Option<ShadowBrief>,
    /// The session this one was forked from (`/fork`), or `None` for the one that started the
    /// conversation. NOT `parent_session_id`: a fork is nobody's subagent, so the reaper and the
    /// queue must not read it as a child - this is the row a head draws it under, and nothing else.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub forked_from: Option<String>,
}

/// A running shadow as a head draws it: its session, its jobs, its model, its breaker and the
/// last thing it said. Published by the watched session's harness.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ShadowBrief {
    /// The shadow's own stored session, `<watched>-shadow`.
    pub session_id: String,
    /// Each job that is on, with its mode: `turn_end on`, `during paused`.
    pub jobs: Vec<String>,
    /// The model the jobs ask.
    pub model: String,
    /// `true` while any breaker has a job paused or the answering of reads tripped.
    pub tripped: bool,
    /// The newest verdict, e.g. `turn_end: done`, or `None` before the first.
    #[serde(default)]
    pub last_verdict: Option<String>,
    /// How many disagreements the answering breaker counted: the number in `tripped after N`. The
    /// count is what distinguishes the operator's trip from a job that paused itself, and a person
    /// reading `tripped` is owed it.
    #[serde(default)]
    pub disagreements: u32,
    /// The last disagreement's words, as the breaker recorded them. `/shadow arm` clears the count,
    /// not this: it is what happened, and the reason a trip is a trip rather than a mystery.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub why: Option<String>,
    /// The breaker's store, when it could not be READ: its error. Not a trip - nothing disagreed -
    /// so `/shadow arm` is no remedy for it and the row says the fault instead.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unreadable: Option<String>,
}

impl ShadowBrief {
    /// The breaker as one word: `armed` or `tripped`.
    pub fn breaker(&self) -> &'static str {
        if self.tripped { "tripped" } else { "armed" }
    }

    /// The breaker as the sentence a person reads: why it is not armed, and what clears it - a word
    /// alone is a fact with no reason and no remedy in it. An unreadable store is said as itself,
    /// because nobody disagreed and arming a trip is not the answer to an I/O fault.
    pub fn breaker_why(&self) -> String {
        if let Some(e) = &self.unreadable {
            return format!(
                "the breaker store could not be read: {e}; nothing answers until it can be"
            );
        }
        if !self.tripped {
            return "armed".to_string();
        }
        let n = self.disagreements;
        let count = format!("after {n} disagreement{}", if n == 1 { "" } else { "s" });
        match (&self.why, n) {
            (Some(why), _) => format!("tripped {count} · /shadow arm · the last: {why}"),
            // A count without the words is a store an older build wrote; the remedy still holds.
            (None, 1..) => format!("tripped {count} · /shadow arm"),
            // No count at all is not the answering breaker: a JOB paused itself, and which one is
            // in `jobs` beside this word.
            (None, 0) => "tripped".to_string(),
        }
    }
}

/// A row this daemon does not hold, as a head reads it: from the store alone, which is all there
/// is for a session nobody has opened - a stored one in the list, and every archived one.
fn unheld(d: StoredBrief) -> SessionBrief {
    SessionBrief {
        session_id: d.session_id,
        title: d.title,
        created_ms: d.last_activity_ms,
        status: SessionStatus::default(),
        wiring: d.wiring,
        live: false,
        stored_items: d.items,
        parent_session_id: d.parent_session_id,
        context_tokens: d.context_tokens,
        context_cached: d.context_cached,
        stored_end: d.stored_end,
        // A pause ends with the daemon that held it: this row opens with nags on.
        nags_paused: None,
        waits_on_operator: d.waits_on_operator,
        pending: d.pending,
        slug: d.slug,
        origin: d.origin,
        moved_ms: d.last_activity_ms,
        role: d.role,
        shadow: None,
        forked_from: d.forked_from,
    }
}

/// How long a session's idle plan-check is paused. Wall-clock and not a duration, because the
/// session can be closed and opened again within one daemon's life.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum NagPause {
    /// Until `/nag resume`.
    UntilResumed,
    /// Until this unix millisecond, or `/nag resume` before it.
    Until { ms: u64 },
}

impl NagPause {
    /// The store's spelling - `0` is until resumed, anything else the unix ms it ends at. The
    /// mapping lives on this side because the column's owner (`letibot-tokencore`) is a crate
    /// this one does not depend on.
    pub fn from_stored(v: i64) -> NagPause {
        if v <= 0 {
            NagPause::UntilResumed
        } else {
            NagPause::Until { ms: v as u64 }
        }
    }

    pub fn to_stored(self) -> i64 {
        match self {
            NagPause::UntilResumed => 0,
            NagPause::Until { ms } => ms as i64,
        }
    }

    /// Is the pause over as of `now_ms`? Never, for one the operator ends by hand.
    pub fn over_at(self, now_ms: u64) -> bool {
        matches!(self, NagPause::Until { ms } if ms <= now_ms)
    }
}

/// How a stored conversation's last turn ended, as its last row tells it. Two words and no
/// third, because a row can only say an answer or work that had not finished.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum StoredEnd {
    /// The last row is an answer: its first line, as the pane's subtitle.
    Answered { first_line: String },
    /// The last row is anything else: the turn was cut, or is still in flight.
    MidTurn,
}

/// What a session is attached to: the daemon's own command line, which is the only place these
/// four facts exist. Empty strings when it was started without them.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct SessionWiring {
    pub model: String,
    pub dialect: String,
    pub endpoint: String,
    pub workspace: String,
}

/// The `model` row's value, for the one setting that has to reach a head unprompted.
fn model_row(rows: &[crate::protocol::SettingRow]) -> Option<String> {
    rows.iter()
        .find(|r| r.key == crate::protocol::MODEL_KEY)
        .map(|r| r.value.clone())
}

/// A fresh [`Registry::instance`]: pid, wall clock in nanoseconds, and a per-process counter.
fn mint_instance() -> String {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    format!(
        "d-{}-{nanos}-{}",
        std::process::id(),
        NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    )
}

/// A fresh session id in the shape every id here has: `s-<unix nanos>`. Minting one OUTSIDE the
/// daemon is what lets a caller write an owner row, and the worktree and branch named by it, before
/// the session exists - a package. The daemon takes an id it is handed and
/// refuses one already in use, so uniqueness is still the registry's.
pub fn new_id() -> String {
    let base = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    format!("s-{base}")
}

/// The last eight characters of a session id, with a leading ellipsis. Ids are minted `s-<nanos>`,
/// so two made the same afternoon share a prefix. The rule lives in the plugin SDK, because the
/// `sessions` layer draws the same id and a guest cannot call this crate.
pub fn short_id(id: &str) -> String {
    letibot_plugin::sessions::short_id(id)
}

/// A session that exists somewhere the registry cannot see, on disk. The registry holds hubs,
/// and a hub is a live thing; this is the row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredBrief {
    pub session_id: String,
    pub title: String,
    pub items: u32,
    pub last_activity_ms: u64,
    pub wiring: SessionWiring,
    /// The session that spawned this one as a subagent, or `None` for a top-level
    /// session.
    pub parent_session_id: Option<String>,
    /// The last turn's prompt tokens, from the session's row. `None` before a turn
    /// has finished (or on a row that predates the column).
    pub context_tokens: Option<u64>,
    /// The last turn's cached tokens, for the cache %. `None` with `context_tokens`.
    pub context_cached: Option<u64>,
    /// How the stored conversation's last turn ended, read off its last row - see
    /// [`SessionBrief::stored_end`]. The one fact about a settled child that survives the daemon.
    pub stored_end: Option<StoredEnd>,
    /// The operator's pause of the idle plan-check, off the session's row - see
    /// [`SessionBrief::nags_paused`]. A pause whose end has already passed is `None` here: it is
    /// over, whether or not a daemon has yet been there to say so.
    pub nags_paused: Option<NagPause>,
    /// Open questions the session's board waits on the operator for - see
    /// [`SessionBrief::waits_on_operator`].
    pub waits_on_operator: usize,
    /// The board's operator asks, typed - see [`SessionBrief::pending`].
    pub pending: Vec<letibot_transcript::pending::Pending>,
    /// A subagent's name, from its record - see [`SessionBrief::slug`]. Empty for a session
    /// nobody named.
    pub slug: String,
    /// Who this session is for, off its own row - see [`SessionBrief::origin`]. `Operator` for a
    /// row written before the column existed, which is what every row was then.
    pub origin: SessionOrigin,
    /// The role the daemon seated it as, when the row is a CHILD's and its record still says - see
    /// [`SessionBrief::role`].
    pub role: String,
    /// The session this one was forked from - see [`SessionBrief::forked_from`].
    pub forked_from: Option<String>,
}

/// A live entry as `Registry::assemble` needs it. A named type rather than a seven-tuple: a
/// reader that miscounted would take a title for a session id.
type LiveRow = (
    String,
    String,
    u64,
    Arc<Hub>,
    SessionWiring,
    Option<String>,
    SessionOrigin,
);

/// Who holds a session open in another process, as the resume door refuses it. The writer's claim
/// is the store's one fact about who appends, and a live claim is a daemon that will not give the
/// session up. `workspace` is the holder daemon's folder when a runtime record names its pid, and
/// `None` when none does - a one-shot, or a daemon no launcher started.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionHolder {
    pub pid: u32,
    pub host: String,
    pub workspace: Option<String>,
}

/// The one sentence a refused resume answers with for a session held elsewhere: who holds it, why
/// nothing here was opened, and the command that reaches it through its own daemon - the fleet's
/// own spelling of that command, so the two cannot drift.
pub fn held_elsewhere(session_id: &str, title: &str, holder: &SessionHolder) -> String {
    // The folder first after the code: on a 100-column terminal the status row cuts a long notice at
    // the edge, and whose it is must be ahead of the cut.
    let who = match &holder.workspace {
        Some(ws) => format!("{ws} (pid {}, on {})", holder.pid, holder.host),
        None => format!(
            "pid {} on {}, which no runtime record names a folder for",
            holder.pid, holder.host
        ),
    };
    let way_in = match &holder.workspace {
        Some(ws) => FleetRow {
            id: session_id.into(),
            title: title.into(),
            workspace: ws.clone(),
            model: String::new(),
            placement: None,
            state: FleetState::Idle,
        }
        .attach_command(),
        None => format!("`letibot --session {session_id}` from the folder it was started in"),
    };
    format!(
        "{REJECT_HELD_ELSEWHERE} — {who} holds session {session_id} open; two daemons cannot both \
         write one transcript, so this one opened nothing. Open it there: {way_in}"
    )
}

/// One session this daemon holds a name for but has not stored yet: a head's new session lives in
/// the registry until it opens, and its name is as real as any row's. What the name rule needs of
/// it - who it is, what it is called, and the folder that name is unique in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HeldName {
    pub id: String,
    pub title: String,
    pub workspace: String,
}

/// Where a registry can find sessions it is not already holding. A trait and not a `Store`: a
/// dependency on the store crate here would put SQL in the daemon's session list.
/// A session's shared selection as the daemon keeps it: the rev every write bumps, the heads' own
/// JSON (`None` once cleared, or never written) and the identity of the head that wrote it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SelectionRow {
    pub rev: u64,
    pub json: Option<String>,
    pub by: String,
}

pub trait SessionSource: Send + Sync {
    /// Every session on disk, newest activity first.
    fn list(&self) -> Vec<StoredBrief>;
    /// The sessions on disk that are put out of sight, newest activity first - the other half of
    /// [`SessionSource::list`], which leaves them out. Empty for a source that keeps no archive,
    /// which is why it is defaulted rather than required.
    fn list_archived(&self) -> Vec<StoredBrief> {
        Vec::new()
    }
    /// One session, or `None` if nothing anywhere has heard of it.
    fn lookup(&self, session_id: &str) -> Option<StoredBrief> {
        self.list().into_iter().find(|s| s.session_id == session_id)
    }
    /// The sessions on disk whose parent is `parent_id`. The default filters [`SessionSource::list`];
    /// a source with an index overrides it so a session's kin never costs a walk of the store.
    fn children_of(&self, parent_id: &str) -> Vec<StoredBrief> {
        self.list()
            .into_iter()
            .filter(|s| s.parent_session_id.as_deref() == Some(parent_id))
            .collect()
    }
    /// `(session, the seat that started it)` for every session on disk that records one. A session's
    /// starter is the one trace a seat's SUBTREE hangs from when the parent edge names no session
    /// (a daemon's own first session under `--parent-seat` has no edge at all), so the room's roster
    /// reads them in one call rather than one per row. The default is empty: a source that keeps
    /// none says so instead of costing a walk.
    fn starters(&self) -> Vec<(String, String)> {
        Vec::new()
    }
    /// Make the name durable. An empty title clears it. The default refuses, and refusing is the
    /// point: a registry with no source has nowhere to write it.
    fn set_title(&self, _session_id: &str, _title: &str) -> Result<(), String> {
        Err("this daemon has no store, so a name would not survive it".into())
    }
    /// The live process holding `session_id`'s transcript open, when a resume of it would be
    /// refused for that reason. `None` for a session nobody holds, and for a source that cannot
    /// see the claims: the open decides then, as it always did.
    fn holder_of(&self, _session_id: &str) -> Option<SessionHolder> {
        None
    }
    /// Is `title` one this session's folder would take, for a name a person typed - an address
    /// rather than a name, or another session's? `Err` is the sentence the head is owed, and it
    /// names the holder. A source with no store has no names to clash and answers `Ok`.
    ///
    /// `held` is the sessions THIS daemon created and has not stored yet - a head's new session
    /// has a name in the registry and no row until it opens, and a check that read only the store
    /// would let the second one take that name.
    fn name_taken(
        &self,
        _id: &str,
        _workspace: &str,
        _title: &str,
        _held: &[HeldName],
    ) -> Result<(), String> {
        Ok(())
    }
    /// Make it durable who this session is for. A no-op rather than a refusal, because the answer
    /// is already on the row that created it.
    fn set_origin(&self, _session_id: &str, _origin: SessionOrigin) {}
    /// Who this session is for, off its own row. `None` for a source that cannot read one, and for
    /// a row written before the column: the caller's own default stands for both.
    fn origin_of(&self, _session_id: &str) -> Option<SessionOrigin> {
        None
    }
    /// Put a session out of sight, or bring it back, on its row. The default refuses for
    /// [`SessionSource::set_title`]'s reason: a registry with no store has nowhere to write it.
    fn set_archived(
        &self,
        _session_id: &str,
        _archived: bool,
        _reason: &str,
    ) -> Result<(), String> {
        Err("this daemon has no store, so an archive would not survive it".into())
    }
    /// The session's shared selection, or `None` for a source that keeps none: the registry
    /// keeps it in memory then.
    fn selection(&self, _session_id: &str) -> Option<SelectionRow> {
        None
    }
    /// Replace the session's shared selection - see [`Registry::set_selection`]. `None` for a
    /// source that keeps none; `Some(Err(row))` is a stale `base_rev`, with what is stored.
    fn set_selection(
        &self,
        _session_id: &str,
        _base_rev: Option<u64>,
        _json: Option<&str>,
        _by: &str,
    ) -> Option<Result<SelectionRow, SelectionRow>> {
        None
    }
    /// One session's todo list, for a head's bootstrap read. Empty rather than an error: a source
    /// with no store has no list.
    fn todos(&self, _session_id: &str) -> Vec<crate::event::TodoEntry> {
        Vec::new()
    }
    /// The boards this daemon's store keeps for Claude Code seats (`docs/seat-todo.md`), for the
    /// same bootstrap read. Empty for a source with no store, and for one from before the table.
    fn seat_boards(&self) -> Vec<crate::event::SeatBoard> {
        Vec::new()
    }
    /// The review queue and the merge queue, whole, for a head's bootstrap read. The default SAYS
    /// it has no store rather than answering an empty queue.
    fn queues(&self) -> crate::event::QueueSnapshot {
        crate::event::QueueSnapshot {
            unreadable: Some("this daemon has no session store, so it has no queues".into()),
            ..Default::default()
        }
    }
    /// Which repository `session_id` is a session of - the daemon's own identity rule, so a head
    /// scopes its queue pane and edge to its project. `None` is a source that cannot say.
    fn queue_here(&self, _session_id: &str) -> Option<crate::event::QueueHere> {
        None
    }
    /// Search conversation rows: `session` names one conversation, `None` is the project's
    /// sessions in `workspace`, and `all` takes the ones that are not the operator's own as well.
    /// Default none - a daemon with no store has no conversations to search, which the head draws
    /// as a sentence rather than as a count of zero.
    fn search(
        &self,
        _workspace: &str,
        _session: Option<&str>,
        _query: &str,
        _all: bool,
        _from: usize,
        _count: usize,
    ) -> Option<crate::protocol::SearchAnswer> {
        None
    }
}

struct Entry {
    jobs: Vec<crate::protocol::JobEntry>,
    /// The session's monitors, published beside its jobs (`Registry::set_jobs`).
    monitors: Vec<crate::protocol::MonitorEntry>,
    hub: Arc<Hub>,
    title: String,
    created_ms: u64,
    wiring: SessionWiring,
    /// The session that spawned this one as a subagent, or `None` for a top-level
    /// session. Live, alongside the stored copy, so a head's tree is drawn from the
    /// registry rather than from the store.
    parent_session_id: Option<String>,
    /// The settings this session runs under, as its harness last published them. A mailbox
    /// because the server thread answers `Settings` and cannot reach the harness; a change is
    /// also fanned out to the attached heads, so a head reads what is running.
    settings: Vec<crate::protocol::SettingRow>,
    /// What this session's harness said about its frozen prefix, or `None` when it had nothing to
    /// say. The sentence and not a flag: only the harness can judge it.
    stale_prefix: Option<String>,
    /// The same finding in the model's own voice: the head's sentence names the session and its
    /// clock, which a model can act on neither of. Set and cleared with `stale_prefix`.
    stale_for_model: Option<String>,
    /// The operator chose to wait for the next compaction to move the stale prompt.
    reseat_at_compaction: bool,
    /// Who this session is for. Set by the door that knows: a head's `NewSession`, the daemon's
    /// queue, or a one-shot.
    origin: SessionOrigin,
    /// The role this session was seated as - a profile's name, or its seat's own. Set by the daemon
    /// once the session is open: a role is what a daemon seated, and nothing about a hub.
    role: String,
    /// This session's shadow as its harness last published it.
    shadow: Option<ShadowBrief>,
    /// The switch that put this session on the model it answers on, and where it landed.
    model_taken: Option<ModelTaken>,
}

/// A model switch that has LANDED, as the registry holds it: the model, the moment's word it was
/// taken at (the card's four, or `between turns` for one made with nothing in flight), and the clock
/// it was taken at. The session's own harness writes it; a parent reads it back without a store write.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelTaken {
    pub model: String,
    pub when: String,
    pub at_ms: u64,
}

struct Inner {
    /// Every session, in the order it arrived - the order `list` and `broadcast` walk. Pushed
    /// only through [`Inner::push`] and taken only through [`Inner::take`], which keep
    /// [`Inner::index`] in step.
    entries: Vec<(String, Entry)>,
    /// A session id's position in `entries`, because a linear scan here would run on every hub's
    /// publish path and every head's frame, over a table that only grows. [`Inner::take`] is the one
    /// removal, and it rewrites the positions it shifts.
    index: HashMap<String, usize>,
    /// The session a head that names none gets. The last one anybody *used*, not
    /// the last one created: a head that reattaches after a crash wants the session
    /// it was in.
    default_id: String,
    log_bounds: LogBounds,
    view_bounds: ViewBounds,
    /// Sessions this daemon has SPAWNED and is still opening - see [`Registry::announce_spawn`].
    /// Not entries: a spawning session has no hub, so nothing can attach to it and no command can
    /// reach it; the only question it answers is *is this one alive or has it gone*.
    spawning: HashSet<String>,
    /// Bumped by every change a roster is cut from: a session added, removed, renamed or given
    /// an origin. A cache keyed on it is rebuilt only when the tree can have moved.
    roster_changes: u64,
}

/// Where a registry can read one row's body without holding it. The other half of
/// [`SessionSource`], and a trait for the same reason: no store in the daemon's session path.
pub trait RowSource: Send + Sync {
    /// The body of `row` (a session ordinal) for `session_id`, or `None` when nothing holds it.
    /// Not an empty string for a row that exists and is empty - the two must not look alike.
    fn row_body(&self, session_id: &str, row: usize) -> Option<String>;

    /// Whole rows from `from`, at most `count`, each with the ordinal it was read at, stopping at
    /// the first ordinal this source cannot answer. The ordinal travels with the row because a
    /// source may skip one. Default none, so a registry with no store answers an empty page.
    fn row_items(
        &self,
        _session_id: &str,
        _from: usize,
        _count: usize,
    ) -> Vec<(usize, crate::view::SnapshotItem)> {
        Vec::new()
    }

    /// The same page from a NAMED transcript - one the session has left, whose rows a head holds as
    /// history after a fork. Default none: a source that knows only the session's current transcript
    /// answers nothing, and a head reads an empty page as *the record begins here*.
    fn row_items_in(
        &self,
        _transcript_id: &str,
        _from: usize,
        _count: usize,
    ) -> Vec<(usize, crate::view::SnapshotItem)> {
        Vec::new()
    }
}

/// Where the oracle's exchange for one decision can be read. A second trait and not a method on
/// [`RowSource`], because the two are read by different halves of a head.
pub trait DiagnosticSource: Send + Sync {
    fn diagnostic(&self, request_id: &str, kind: crate::protocol::DiagnosticKind)
    -> Option<String>;
}

/// Who proposes `!` completions when the history has none. A trait and not a method, for
/// [`SessionSource`]'s reason: the proposer may be a model and the registry has no key.
pub trait ShellSuggester: Send + Sync {
    /// The candidate lines for `prefix` in this session, `!` first, or none. `hub` is the log the
    /// prompt is built from, and `workspace` is where the completion would run.
    fn suggest(&self, hub: &Hub, workspace: &str, prefix: &str) -> Vec<String>;
}

/// The daemon's GitHub reviewer seat, as the wire and the panes reach it. A trait for
/// [`SessionSource`]'s reason: the seat is the harness's, and this crate holds only the door.
pub trait GithubSeat: Send + Sync {
    /// One request - `{"verb": "attach", "scope": "stroppy-io"}` - answered with the snapshot the
    /// seat's pane would be drawn from, or `{"error": …}` when the verb or the scope is refused.
    fn request(&self, op: &serde_json::Value) -> serde_json::Value;

    /// The seat's snapshot as a pane's `github` feed, or `None` when nobody has attached a scope:
    /// a pane handed no key says so, which is a different fact from an empty scope.
    fn feed(&self) -> Option<serde_json::Value>;

    /// Run one poll pass if one is due, on a thread of its own: a review can take minutes and the
    /// daemon's own pass is not where that waits. `false` when nothing was started, which is what a
    /// test's seat answers.
    fn poll_due(&self, _now_ms: u64) -> bool {
        false
    }
}

/// The daemon's `review_verdict` floor (K5), as the GitHub panel asks it: a pull request is judged
/// by the same policy a branch is, and a floor that parks a branch parks a pull request. Words in
/// and a word out, because this crate holds the door and knows neither the tools nor the plugin SDK.
pub trait ReviewFloor: Send + Sync {
    /// The rung a layer requires of `decision` (one of `accept`, `reject`, `needs_human`), or `None`
    /// when no layer answers - which is the verdict unchanged.
    fn floor(&self, decision: &str) -> Option<String>;
}

/// What a close leaves behind that the worker may not be able to reach. A session closed while its
/// turn is inside a tool call still holds whatever that tool was using - for a VM placement, a
/// running guest - and a VM nobody brings down is a machine the next session cannot boot on. The
/// close is served off the worker for that reason, and this is the door it is handed.
pub trait CloseSettler: Send + Sync {
    /// The session is closed here. Called on the connection's thread, once per close: it must not
    /// block, and the work it starts says its own end.
    fn closed(&self, session_id: &str);
}

/// Who answers a plugin pane's questions and lists the panes a head needs before it can open
/// one. A trait for [`SessionSource`]'s reason: the stack belongs to the harness, not here.
pub trait PaneDriver: Send + Sync {
    /// A head attached: say which panes this session has. Called after the `Hello` and the backlog,
    /// so a head that has just arrived is told.
    fn attach(&self, session_id: &str, hub: &Arc<Hub>);

    /// Run this pane now, because a head opened it: the answer is a `PluginPane` event on the
    /// session's log, never a reply to this call.
    fn open(&self, session_id: &str, hub: &Arc<Hub>, pane: &str, size: (u32, u32));

    /// Stop refreshing this pane - the head is no longer drawing it, and this is the only thing
    /// that says so. Idempotent and quiet: a pane this session never had is not an error.
    fn close(&self, session_id: &str, pane: &str);

    /// One key of one stop, back to the pane that drew it - the action word its `event` named, or
    /// `look` to re-run the look. Answered like [`Self::open`].
    fn action(&self, session_id: &str, hub: &Arc<Hub>, pane: &str, item: &str, action: &str);
}

/// Who owns a pane's pty: the program that owns the screen in `!term`. A trait for
/// [`SessionSource`]'s reason, and because a session with no pane answers every call quietly.
pub trait TerminalDriver: Send + Sync {
    /// Start the program in a pty this daemon owns. `command` is the shell line the operator typed
    /// after the verb, `cols`/`rows` the pane's size.
    fn open(
        &self,
        session_id: &str,
        hub: &Arc<Hub>,
        command: &str,
        cols: usize,
        rows: usize,
    ) -> Result<u32, String>;
    /// Give this head the pane the session already has, for a bare `!term`. The screen has to be
    /// the daemon's: a person who closes the pane and reattaches expects their program still there.
    fn attach(
        &self,
        session_id: &str,
        pane: Option<u32>,
        hub: &Arc<Hub>,
        cols: usize,
        rows: usize,
    ) -> Result<u32, String>;
    /// What this session's panes are running, by number, empty for no live pane. A read and not a
    /// notification, because a head that has attached late must be able to ask.
    fn status(&self, session_id: &str) -> Vec<crate::protocol::PaneBrief>;
    /// The operator's keys, verbatim, for one pane. Quietly ignored when there is no such pane.
    fn input(&self, session_id: &str, pane: u32, bytes: &[u8]) -> Result<(), String>;
    /// One pane's rectangle moved.
    fn resize(&self, session_id: &str, pane: u32, cols: usize, rows: usize) -> Result<(), String>;
    /// End the pane: ends its scope, which kills the program and everything it started. Quiet when
    /// there is no pane, because stop is not a request that can fail.
    fn close(&self, session_id: &str, pane: u32) -> Result<(), String>;
    /// End every pane this session holds, and answer how many programs were still running in one.
    /// A pane is that session's work, so its close and its park both come here: a program drawing
    /// into a pane nobody can open is a process nobody can end. `0` for a driver that holds none.
    fn end_session(&self, _session_id: &str) -> usize {
        0
    }
}

/// Who can write to a running command's stdin: the answer to `PromptAnswer` and to `!send`. A
/// trait on the registry for [`Terminal`]'s reason.
pub trait PromptDriver: Send + Sync {
    /// Write one line to this session's own running command. `req` is the id of a card the daemon
    /// raised, and `None` is a line a person typed into the pane.
    fn send(
        &self,
        session_id: &str,
        req: Option<&str>,
        line: &str,
    ) -> Result<Option<String>, String>;

    /// The run this session has in flight, if any: its handle and the command as the person typed
    /// it. A second witness of what the job table holds.
    fn in_flight(&self) -> Option<(String, String)> {
        None
    }

    /// The operator asked for their own run in flight to stop ([`crate::protocol::ClientFrame::InterruptShell`]):
    /// `job` is the handle it was announced under, or empty for whatever is in flight. The driver
    /// records the request where the run's own wait loop takes it and puts the interrupt character
    /// down the run's terminal; the loop owes the SIGINT, the grace and the SIGKILL, and the run's
    /// rows say how it ended. A sentence for the log on `Ok`, why nothing was signalled on `Err`.
    fn interrupt(&self, job: &str) -> Result<String, String> {
        let _ = job;
        Err("this seat's runs are not held here, so a head cannot stop them".into())
    }
}

/// What a session must do when this daemon is asked to stop. A boxed closure rather than a trait,
/// and that is the layering: the harness supplies it and the registry only rings it.
pub type RunEnder = Arc<dyn Fn() + Send + Sync>;

/// The runs a session has in flight, NAMED AND NOT ENDED: the pure half of the ender, for the
/// announcement a stop makes before it kills anything.
pub type RunNames = Arc<dyn Fn() -> Vec<String> + Send + Sync>;

/// The boundary a session's `!term` pane runs inside: given the pane's working directory and
/// environment, the argv that goes in front of the operator's line.
pub type PaneBoundary =
    Arc<dyn Fn(&std::path::Path, &[(String, String)]) -> Result<Vec<String>, String> + Send + Sync>;

/// The sentence a head is told when a session that was speaking a stale prompt is moved onto the
/// one this daemon seats. A head that draws the reseat card takes the CODE as the signal; the
/// sentence is for the one that does not.
pub const PREFIX_CURRENT: &str = "this session now speaks the prompt this daemon seats; the \
                                  stale-prompt notice no longer applies";

/// The warning a head draws as the status line's pending state while the operator waits for the
/// next compaction to re-seat a stale prompt.
pub const RESEAT_AT_COMPACTION: &str = "reseat_at_compaction";
pub const RESEAT_AT_COMPACTION_SAID: &str = "reseat at next compaction";

/// Why a stop interrupts the turns it holds - the reason recorded on the turn it ends, named once
/// because it lands in three reachable places and three copies would be three answers to *why did
/// my turn end*.
pub const STOPPING_TURN_REASON: &str = "the daemon is stopping";

/// The identity `letibot-tui --interrupt-all` attaches under: the launcher's stop, which
/// interrupts every turn before it signals. See [`Registry::begin_stop`].
pub const STOP_FORCE_OPENER: &str = "stop-force";

/// How long [`Registry::begin_stop`] holds without the close that should follow it: the
/// launcher's interrupt wait plus its signal. A stop that never came does not refuse turns for good.
const STOP_BEGUN_HOLD_MS: u64 = 120_000;

/// How long [`Registry::begin_stop`] waits for the journals, over every hub together.
const STOP_SAVE_WAIT: std::time::Duration = std::time::Duration::from_secs(2);

/// A session's standing notes, as rows, computed where the vocabulary is. A closure rather than
/// a mailbox, because the FORM each note takes depends on the budget at the moment of asking.
pub type NotesSource = Arc<dyn Fn() -> Vec<crate::protocol::NoteEntry> + Send + Sync>;

/// A session's skills, as the pane's rows - the same shape and the same reasons as
/// [`NotesSource`]: read on the ask, and a corpus that cannot be read is no rows.
pub type SkillsSource = Arc<dyn Fn() -> Vec<crate::protocol::SkillRow> + Send + Sync>;

/// The operator's chat seat, as ONE HEAD's request reaches it. The head names whose read cursor the
/// request moves: every head speaks as `operator`, so the per-head state is the seat's to hold. See
/// [`Registry::set_room_chat`].
pub type RoomChatAsk = Arc<dyn Fn(&str, serde_json::Value) -> serde_json::Value + Send + Sync>;

/// A head's connection ended, so its per-head chat state may go. See [`RoomChatSeat`].
pub type RoomChatGone = Arc<dyn Fn(&str) + Send + Sync>;

/// One head's connection as the chat fan-out writes to it: the message and whether it names that
/// reader. Held by the connection's own chat worker, so a write cannot outlive its socket.
pub type RoomChatSink = Arc<dyn Fn(serde_json::Value, bool) + Send + Sync>;

/// The daemon's fan-out to the heads that have chatted: `None` is every one of them, `Some(head)`
/// is every one but that head - the author of a message already has its own words.
pub type RoomChatFanout = Arc<dyn Fn(Option<&str>, serde_json::Value, bool) + Send + Sync>;

/// How the daemon hands the fan-out to the seat when it installs it: pushed chat lands at the
/// seat, and the heads' connections are the daemon's, so the two are joined here.
pub type RoomChatAttach = Arc<dyn Fn(RoomChatFanout) + Send + Sync>;

/// One head's connection as the mark fan-out writes to it: the room, the line and its marks as
/// they stand. Held by the connection's own chat worker, so a write cannot outlive its socket.
pub type RoomMarkSink = Arc<dyn Fn(String, u64, serde_json::Value) + Send + Sync>;

/// The daemon's fan-out of a moved mark to every head that has chatted: a pin or a reaction made
/// by any connection but the maker's own (the room skips the maker, so the seat does not have to).
pub type RoomMarkFanout = Arc<dyn Fn(String, u64, serde_json::Value) + Send + Sync>;

/// How the daemon hands the mark fan-out to the seat when it installs it. See [`RoomChatAttach`].
pub type RoomMarkAttach = Arc<dyn Fn(RoomMarkFanout) + Send + Sync>;

/// The operator's chat seat: `ask` answers one head's request, `gone` retires one head. Both
/// halves arrive together because a head that asks is a head that can leave.
#[derive(Clone)]
pub struct RoomChatSeat {
    pub ask: RoomChatAsk,
    pub gone: RoomChatGone,
    /// Called once, by [`Registry::set_room_chat`].
    pub attach: RoomChatAttach,
    /// Called once, beside `attach`: a mark that moved on a line reaches the heads that chat.
    pub attach_marks: RoomMarkAttach,
}

impl RoomChatSeat {
    /// A seat for a daemon with no heads to push to: a fixture, or a test of the ask alone.
    pub fn new(ask: RoomChatAsk, gone: RoomChatGone) -> RoomChatSeat {
        RoomChatSeat {
            ask,
            gone,
            attach: Arc::new(|_| {}),
            attach_marks: Arc::new(|_| {}),
        }
    }
}

/// See [`Registry::set_broadcast_observer`].
pub type BroadcastObserver = Arc<dyn Fn(&crate::event::SessionEvent) + Send + Sync>;

/// Rows a session's harness builds at read time rather than publishes: facts that change without
/// the session doing anything, like another door's usage. Called with no registry lock held.
pub type LiveRowsSource = Arc<dyn Fn() -> Vec<crate::protocol::SettingRow> + Send + Sync>;

/// What a session's harness does when a head's model picker opens: poll the usage endpoints that
/// hold no fresh reading. Must return at once; the polling is its own thread's.
pub type UsagePollSource = Arc<dyn Fn() + Send + Sync>;

/// What a session's harness does when a head is about to read rows built from the box's files -
/// the settings request and the picker's poll: bring the rows up to date with the file. Must
/// return at once; the republishing is the thread that owns the harness's.
pub type SettingsFollowSource = Arc<dyn Fn() + Send + Sync>;

pub type JobOutputSource = Arc<dyn Fn(&str, u64) -> Option<crate::SessionEvent> + Send + Sync>;

/// A session's job table read at the moment a head asks. The mailbox trails the job events, and a
/// head that asked in between kept the old table until the next event.
pub type JobListSource = Arc<dyn Fn() -> Vec<crate::protocol::JobEntry> + Send + Sync>;

/// What happens to a value the person gave, for one session tree: the daemon's masker, handed the
/// tree and the value. Installed once at startup - see [`Registry::set_secret_kept`] - because the
/// masking belongs to the process host and this crate has none.
pub type SecretKept = Arc<dyn Fn(&str, &str) + Send + Sync>;

/// The settings row that says what holds the daemon's idle exit.
pub const IDLE_EXIT_KEY: &str = "idle exit";

pub struct Registry {
    inner: Mutex<Inner>,
    bell: Arc<Bell>,
    /// One per session, installed by the daemon at open beside [`Registry::prompts`]. See
    /// [`RunEnder`] for why a stop has to reach the runs and why the daemon owns them.
    runs: Mutex<std::collections::HashMap<String, RunEnder>>,
    /// One per session that has a process host, installed beside [`Registry::runs`]: the same
    /// runs, named and not ended, for the announcement a stop makes before it ends them.
    run_names: Mutex<std::collections::HashMap<String, RunNames>>,
    /// Whether this stop has already said what it is about to end - see
    /// [`Registry::announce_runs_ending`]. One sentence per stop, whichever thread says it.
    announced: std::sync::atomic::AtomicBool,
    /// Set by the first attach this daemon serves, which is the one that opens its eager session.
    first_attach: std::sync::atomic::AtomicBool,
    /// One per session that has a process host, installed by its harness at open beside
    /// [`Registry::runs`]. See [`PaneBoundary`].
    panes: Mutex<std::collections::HashMap<String, PaneBoundary>>,
    /// One per session, installed by the session's own harness at open - the half that owns the
    /// token counter - and removed with the session ([`Registry::remove`]). See [`NotesSource`].
    notes: Mutex<std::collections::HashMap<String, NotesSource>>,
    /// Each session's project notes directory, for the pane to watch while it holds no note.
    notes_dirs: Mutex<std::collections::HashMap<String, String>>,
    /// The `/skills` pane's rows, one source per session - see [`SkillsSource`].
    skills: Mutex<std::collections::HashMap<String, SkillsSource>>,
    /// One per session that has a process host, installed by its harness at open beside
    /// [`Registry::notes`] and removed with the session. See [`JobOutputSource`].
    job_output: Mutex<std::collections::HashMap<String, JobOutputSource>>,
    /// Removed with the session, like `job_output`. See [`LiveRowsSource`].
    live_rows: Mutex<std::collections::HashMap<String, LiveRowsSource>>,
    /// Removed with the session, like `job_output`. See [`UsagePollSource`].
    usage_poll: Mutex<std::collections::HashMap<String, UsagePollSource>>,
    /// Removed with the session, like `job_output`. See [`SettingsFollowSource`].
    settings_follow: Mutex<std::collections::HashMap<String, SettingsFollowSource>>,
    /// Removed with the session, like `job_output`. See [`JobListSource`].
    job_list: Mutex<std::collections::HashMap<String, JobListSource>>,
    room_chat: Mutex<Option<RoomChatSeat>>,
    /// The heads whose connection has chatted, and how to write a pushed message to each. A head
    /// that never chatted is absent, which is what keeps a passing reader from being woken.
    chatting: Mutex<std::collections::BTreeMap<String, RoomChatSink>>,
    /// The same heads, as a moved mark is written to them: one set, so a head that chats is a head
    /// that hears a pin move, and a head that left is in neither.
    marking: Mutex<std::collections::BTreeMap<String, RoomMarkSink>>,
    broadcast_observer: Mutex<Option<BroadcastObserver>>,
    /// What keeps this daemon from its idle exit, as its last look found it: `None` before the
    /// first look or on a daemon that never idles out, `Some("")` when nothing holds it.
    idle_hold: Mutex<Option<String>>,
    /// The close runs ONCE and every other caller waits for it to finish: the `Stop` frame,
    /// `catch_signals` and a head's own exit all arrive here.
    close_once: std::sync::Once,
    /// Set once at startup by the daemon. `None` in every head and every test that has no store,
    /// and the registry then lists only what it holds.
    source: Mutex<Option<Arc<dyn SessionSource>>>,
    /// Set once at startup by the daemon, beside [`Registry::source`]. See [`RowSource`].
    rows: Mutex<Option<Arc<dyn RowSource>>>,
    /// Set once at startup, beside [`Registry::rows`]. See [`DiagnosticSource`].
    diagnostics: Mutex<Option<Arc<dyn DiagnosticSource>>>,
    /// Set once at startup, beside [`Registry::diagnostics`]. See [`ShellSuggester`]. `None` means
    /// a `SuggestShell` answers with an empty list.
    suggester: Mutex<Option<Arc<dyn ShellSuggester>>>,
    /// Set once at startup by the daemon, beside [`Registry::suggester`]. See [`TerminalDriver`].
    /// `None` means a `TermOpen` answers with a pane that is over and the reason it is.
    terminal: Mutex<Option<Arc<dyn TerminalDriver>>>,
    /// The GitHub reviewer seat, set once at startup by the daemon. See [`GithubSeat`].
    /// `None` means a `Github` frame is refused by name and the pane is handed no `github` feed.
    github: Mutex<Option<Arc<dyn GithubSeat>>>,
    /// Set once at startup by the daemon. See [`CloseSettler`]: a closed session's placement, which
    /// may have to be settled without the worker that owns its harness.
    close_settler: Mutex<Option<Arc<dyn CloseSettler>>>,
    /// The daemon's pending asks, delivered to a head attaching to the main session.
    pending_asks: Arc<crate::pending_asks::PendingAsks>,
    /// The daemon's `review_verdict` floor (K5), filled when the review queue's session opens: the
    /// seat is the daemon's and the stack is a session's, so the panel is handed one by a slot.
    /// `None` is a daemon whose panel judges exactly as it did before the hook existed.
    review_floor: Mutex<Option<Arc<dyn ReviewFloor>>>,
    /// One per session, installed by the session's own harness at open and removed with the
    /// session ([`Registry::remove`]). See [`PromptDriver`] for why it is keyed by session.
    prompts: Mutex<std::collections::HashMap<String, Arc<dyn PromptDriver>>>,
    /// One per session that has layers, installed by the daemon at open and removed with the
    /// session. See [`PaneDriver`] for why a plugin pane's questions are answered here.
    pane_drivers: Mutex<std::collections::HashMap<String, Arc<dyn PaneDriver>>>,
    /// Which daemon this is - minted once per registry, and a daemon has exactly one. See
    /// [`Registry::instance`].
    instance: String,
    /// When this registry, and so this daemon, came up, in ms since the epoch.
    started_ms: u64,
    /// See [`Registry::is_stopping`].
    stopping: std::sync::atomic::AtomicBool,
    /// When [`Registry::begin_stop`] marked the stop, in ms; `0` for never.
    stop_begun_ms: std::sync::atomic::AtomicU64,
    /// See [`Registry::is_restarting`].
    restarting: std::sync::atomic::AtomicBool,
    /// Why this daemon is leaving soon enough that a turn should end at its own round boundary
    /// rather than under the stop ([`Registry::ask_to_break_at_the_boundary`]); `None` while it is
    /// not leaving.
    boundary_break: Mutex<Option<String>>,
    /// The names of the subagents this daemon spawned, by session id - see
    /// [`Registry::set_slug`].
    slugs: Mutex<std::collections::HashMap<String, String>>,
    /// Children another program runs - Claude Code's subagents - that are working now. They have
    /// no hub here to say so.
    foreign_children: Mutex<std::collections::HashSet<String>>,
    /// The sentence this daemon owes every head because its binary is older than the store it
    /// serves, or `None` - the ordinary case. A fact about the PROCESS, so it is set once at
    /// startup and said on every attach: a head that arrives later was not there for the once.
    store_older: Mutex<Option<String>>,
    /// Selections kept here when there is no source to keep them: a daemon with no store still
    /// lets its heads share one, for as long as it runs.
    selections: Mutex<HashMap<String, SelectionRow>>,
    /// Which `(session, identity)` pairs have already been told their daemon is on another
    /// protocol. A skew is a fact about a head's own connection, so one attachment says it once:
    /// a head that reconnects on every keystroke must not fill the transcript with it.
    skew_said: Mutex<std::collections::BTreeSet<String>>,
    /// The secrets the person has given this daemon, by session tree and key. In memory only: a
    /// value here is one a command may be answered from, never one that can be read back.
    /// See [`crate::vault`].
    vault: crate::vault::SecretVault,
    /// Where a given value goes so it cannot come back out through a tool's output. Installed by
    /// the daemon at startup, because the masking is the process host's and this crate has no
    /// process host. `None` in a test, whose outputs are its own.
    secret_kept: Mutex<Option<SecretKept>>,
}

/// What the worker was woken for. A second variant rather than a second loop:
/// [`Registry::next_command`] blocks, so a session to OPEN must reach the same wait.
#[allow(clippy::large_enum_variant)] // one queued command per item by value; the small variants are the common case
pub enum Work {
    /// Open this session before anything else happens in it.
    Open(String),
    /// Run this command against this session.
    Command(String, QueuedCommand),
    /// Something inside the daemon woke this session and no head asked for it. A third variant
    /// rather than a synthetic command, because there is no frame to invent.
    Woken(String),
    /// Let go of this session's harness: `CloseSession`, served after the session itself is
    /// already gone, so the worker still has something to do. The cause is the door's - the reaper
    /// closing an idle session is not a person closing one, and each child's row keeps the word.
    Close(String, StopCause),
}

/// Why a session could not be created.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CreateError {
    /// A session with that id is already here. Not silently returned instead: a
    /// caller who asked to *create* and got somebody else's session would write
    /// into it.
    Exists(String),
    /// The registry is shutting down.
    Closed,
}

impl std::fmt::Display for CreateError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            CreateError::Exists(id) => write!(f, "session {id} already exists"),
            CreateError::Closed => write!(f, "the daemon is shutting down"),
        }
    }
}

impl Inner {
    /// The entry for `id`, by the index.
    fn entry(&self, id: &str) -> Option<&Entry> {
        self.index.get(id).map(|&i| &self.entries[i].1)
    }

    /// A child is in its parent's tree, so it inherits whether a package started that tree.
    fn started_by_a_package(&self, parent: Option<&str>) -> bool {
        parent
            .and_then(|p| self.entry(p))
            .is_some_and(|e| e.hub.started_by_a_package())
    }

    fn entry_mut(&mut self, id: &str) -> Option<&mut Entry> {
        match self.index.get(id) {
            Some(&i) => Some(&mut self.entries[i].1),
            None => None,
        }
    }

    fn has(&self, id: &str) -> bool {
        self.index.contains_key(id)
    }

    /// The one way into `entries`, so the index cannot drift from it.
    fn push(&mut self, id: String, entry: Entry) {
        // The metrics writer fills a row's tree root from this: one message per session.
        letibot_metrics::session_parent(&id, entry.parent_session_id.as_deref());
        // The announcement is spent here: a session with an entry is one `get` answers for.
        self.spawning.remove(&id);
        self.roster_changes += 1;
        self.index.insert(id.clone(), self.entries.len());
        self.entries.push((id, entry));
    }

    /// The one way out of `entries`, and the second thing the index has to update. `Vec::remove`
    /// and not `swap_remove`, because the ordinal a head was given must keep its place.
    fn take(&mut self, id: &str) -> Option<Entry> {
        let at = self.index.remove(id)?;
        self.roster_changes += 1;
        let (_, entry) = self.entries.remove(at);
        for (i, (later, _)) in self.entries.iter().enumerate().skip(at) {
            self.index.insert(later.clone(), i);
        }
        if self.default_id == id {
            // The session a bare attach lands on is gone: the most recent one left is the
            // honest successor, and none is the empty id every head already handles.
            self.default_id = self
                .entries
                .last()
                .map(|(id, _)| id.clone())
                .unwrap_or_default();
        }
        Some(entry)
    }
}

impl Registry {
    /// The daemon's pending asks. See [`crate::pending_asks`].
    pub fn pending_asks(&self) -> Arc<crate::pending_asks::PendingAsks> {
        self.pending_asks.clone()
    }

    pub fn new() -> Arc<Registry> {
        Registry::with_bounds(LogBounds::default(), ViewBounds::default())
    }

    pub fn with_bounds(log_bounds: LogBounds, view_bounds: ViewBounds) -> Arc<Registry> {
        Arc::new(Registry {
            inner: Mutex::new(Inner {
                entries: Vec::new(),
                index: HashMap::new(),
                default_id: String::new(),
                log_bounds,
                view_bounds,
                spawning: HashSet::new(),
                roster_changes: 0,
            }),
            bell: Bell::new(),
            runs: Mutex::new(std::collections::HashMap::new()),
            idle_hold: Mutex::new(None),
            run_names: Mutex::new(std::collections::HashMap::new()),
            announced: std::sync::atomic::AtomicBool::new(false),
            first_attach: std::sync::atomic::AtomicBool::new(false),
            panes: Mutex::new(std::collections::HashMap::new()),
            notes: Mutex::new(std::collections::HashMap::new()),
            notes_dirs: Mutex::new(std::collections::HashMap::new()),
            skills: Mutex::new(std::collections::HashMap::new()),
            job_output: Mutex::new(std::collections::HashMap::new()),
            live_rows: Mutex::new(std::collections::HashMap::new()),
            usage_poll: Mutex::new(std::collections::HashMap::new()),
            settings_follow: Mutex::new(std::collections::HashMap::new()),
            job_list: Mutex::new(std::collections::HashMap::new()),
            room_chat: Mutex::new(None),
            chatting: Mutex::new(std::collections::BTreeMap::new()),
            marking: Mutex::new(std::collections::BTreeMap::new()),
            broadcast_observer: Mutex::new(None),
            close_once: std::sync::Once::new(),
            source: Mutex::new(None),
            rows: Mutex::new(None),
            diagnostics: Mutex::new(None),
            suggester: Mutex::new(None),
            terminal: Mutex::new(None),
            github: Mutex::new(None),
            close_settler: Mutex::new(None),
            pending_asks: crate::pending_asks::PendingAsks::new(),
            review_floor: Mutex::new(None),
            prompts: Mutex::new(std::collections::HashMap::new()),
            pane_drivers: Mutex::new(std::collections::HashMap::new()),
            instance: mint_instance(),
            started_ms: now_ms(),
            stopping: std::sync::atomic::AtomicBool::new(false),
            stop_begun_ms: std::sync::atomic::AtomicU64::new(0),
            restarting: std::sync::atomic::AtomicBool::new(false),
            boundary_break: Mutex::new(None),
            slugs: Mutex::new(std::collections::HashMap::new()),
            foreign_children: Mutex::new(std::collections::HashSet::new()),
            store_older: Mutex::new(None),
            selections: Mutex::new(HashMap::new()),
            skew_said: Mutex::new(std::collections::BTreeSet::new()),
            vault: crate::vault::SecretVault::new(),
            secret_kept: Mutex::new(None),
        })
    }

    /// The secrets the person has given this daemon. See [`crate::vault`].
    pub fn vault(&self) -> &crate::vault::SecretVault {
        &self.vault
    }

    /// Install what happens to a value the person gave: every command of the session tree it was
    /// given in must not be able to show it. Called by the daemon at startup with its process
    /// host's masker, and by nothing else - the masking is a fact about a running command, which
    /// this crate does not have.
    pub fn set_secret_kept(&self, kept: SecretKept) {
        *self.secret_kept.lock().unwrap_or_else(|e| e.into_inner()) = Some(kept);
    }

    /// A value was given in `tree`: hand it to the masker, or to nothing when no daemon installed
    /// one. Never logged, and never stored: the callback is the only copy that outlives this call.
    pub fn secret_given(&self, tree: &str, value: &str) {
        let kept = self
            .secret_kept
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        if let Some(kept) = kept {
            kept(tree, value);
        }
    }

    /// A subagent's name, recorded by the runner that spawned it: what the brief carries for a
    /// session this daemon holds.
    pub fn set_slug(&self, session_id: &str, slug: &str) {
        let mut g = self.slugs.lock().unwrap_or_else(|e| e.into_inner());
        if slug.trim().is_empty() {
            g.remove(session_id);
        } else {
            g.insert(session_id.to_string(), slug.to_string());
        }
    }

    /// Whether a child with no hub here, run inside another program, is working now.
    pub fn set_child_running(&self, session_id: &str, running: bool) {
        let mut g = self
            .foreign_children
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if running {
            g.insert(session_id.to_string());
        } else {
            g.remove(session_id);
        }
    }

    /// The name [`Registry::set_slug`] recorded for a session, if any.
    pub fn slug(&self, session_id: &str) -> Option<String> {
        self.slugs
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(session_id)
            .cloned()
    }

    /// This daemon's instance id, distinct for every registry ever built, across processes and
    /// within one. It answers whether a stop this daemon heard was its own.
    pub fn instance(&self) -> &str {
        &self.instance
    }

    /// When this daemon came up - the end of a previous daemon's down time.
    pub fn started_ms(&self) -> u64 {
        self.started_ms
    }

    /// A registry holding one hub that already exists. The single-session case, which is what
    /// every test that predates this module takes.
    pub fn of(hub: Arc<Hub>) -> Arc<Registry> {
        let r = Registry::new();
        let id = hub.session_id();
        hub.set_bell(r.bell.clone());
        {
            let mut g = r.lock();
            g.default_id = id.clone();
            g.push(
                id,
                Entry {
                    jobs: Vec::new(),
                    monitors: Vec::new(),
                    hub,
                    title: String::new(),
                    created_ms: now_ms(),
                    wiring: SessionWiring::default(),
                    parent_session_id: None,
                    settings: Vec::new(),
                    stale_prefix: None,
                    stale_for_model: None,
                    reseat_at_compaction: false,
                    origin: SessionOrigin::Operator,
                    role: String::new(),
                    shadow: None,
                    model_taken: None,
                },
            );
        }
        r
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn bell(&self) -> &Arc<Bell> {
        &self.bell
    }

    /// Make a session and hand back its hub. The hub is bound to the bell before it is published
    /// in `entries`, so no wake can arrive for a session nothing can serve.
    pub fn create(
        &self,
        session_id: impl Into<String>,
        title: impl Into<String>,
        wiring: SessionWiring,
    ) -> Result<Arc<Hub>, CreateError> {
        self.create_under(session_id, title, wiring, None)
    }

    /// As [`Registry::create`], recording the session that spawned this one. `parent`
    /// is `None` for a top-level session and `Some(id)` for a subagent, so the tree
    /// is a fact of the registry and not an id convention.
    pub fn create_under(
        &self,
        session_id: impl Into<String>,
        title: impl Into<String>,
        wiring: SessionWiring,
        parent: Option<String>,
    ) -> Result<Arc<Hub>, CreateError> {
        self.create_inner(session_id.into(), title.into(), wiring, parent, None)
    }

    /// As [`Registry::create_under`], with who the session is for written before the worker is
    /// rung: the open reads the origin, and a write after the ring would race it.
    pub fn create_as(
        &self,
        session_id: impl Into<String>,
        title: impl Into<String>,
        wiring: SessionWiring,
        parent: Option<String>,
        origin: SessionOrigin,
    ) -> Result<Arc<Hub>, CreateError> {
        self.create_inner(
            session_id.into(),
            title.into(),
            wiring,
            parent,
            Some(origin),
        )
    }

    fn create_inner(
        &self,
        id: String,
        title: String,
        wiring: SessionWiring,
        parent: Option<String>,
        origin: Option<SessionOrigin>,
    ) -> Result<Arc<Hub>, CreateError> {
        let mut g = self.lock();
        if self.bell.is_closed() {
            return Err(CreateError::Closed);
        }
        if g.has(&id) {
            return Err(CreateError::Exists(id));
        }
        let hub = Hub::with_bounds(id.clone(), g.log_bounds, g.view_bounds);
        hub.set_bell(self.bell.clone());
        hub.set_started_by_a_package(g.started_by_a_package(parent.as_deref()));
        if g.default_id.is_empty() {
            g.default_id = id.clone();
        }
        g.push(
            id.clone(),
            Entry {
                jobs: Vec::new(),
                monitors: Vec::new(),
                hub: hub.clone(),
                title,
                created_ms: now_ms(),
                wiring,
                parent_session_id: parent,
                settings: Vec::new(),
                stale_prefix: None,
                stale_for_model: None,
                reseat_at_compaction: false,
                origin: SessionOrigin::Operator,
                role: String::new(),
                shadow: None,
                model_taken: None,
            },
        );
        drop(g);
        if let Some(origin) = origin {
            self.record_origin(&id, origin);
        }
        // Wake the worker so it opens this session *now* rather than on the first prompt into
        // it. On the bell's own `opens` queue, so a caller that reads only the command stream
        // sees what it always did, unpolluted by creations.
        self.bell.ring_open(&id);
        Ok(hub)
    }

    /// A hub built exactly as `create_under` builds one and NOT registered, for a session whose
    /// owner opens it itself.
    pub fn new_hub(&self, session_id: impl Into<String>) -> Arc<Hub> {
        let g = self.lock();
        let hub = Hub::with_bounds(session_id.into(), g.log_bounds, g.view_bounds);
        hub.set_bell(self.bell.clone());
        hub
    }

    /// Register a hub that is already open - see [`Registry::new_hub`]. The same refusals as
    /// `create_under`, and no `ring_open`: the owner opened it, and a worker told to open it again
    /// would build a second harness on it.
    pub fn adopt(
        &self,
        hub: Arc<Hub>,
        title: impl Into<String>,
        wiring: SessionWiring,
        parent: Option<String>,
    ) -> Result<(), CreateError> {
        let id = hub.session_id().to_string();
        let mut g = self.lock();
        if self.bell.is_closed() {
            return Err(CreateError::Closed);
        }
        if g.has(&id) {
            return Err(CreateError::Exists(id));
        }
        hub.set_started_by_a_package(g.started_by_a_package(parent.as_deref()));
        if g.default_id.is_empty() {
            g.default_id = id.clone();
        }
        g.push(
            id,
            Entry {
                jobs: Vec::new(),
                monitors: Vec::new(),
                hub,
                title: title.into(),
                created_ms: now_ms(),
                wiring,
                parent_session_id: parent,
                settings: Vec::new(),
                stale_prefix: None,
                stale_for_model: None,
                reseat_at_compaction: false,
                origin: SessionOrigin::Operator,
                role: String::new(),
                shadow: None,
                model_taken: None,
            },
        );
        Ok(())
    }

    /// Where to find sessions this registry is not holding. See [`SessionSource`].
    pub fn set_source(&self, source: Arc<dyn SessionSource>) {
        *self.source.lock().unwrap_or_else(|e| e.into_inner()) = Some(source);
    }

    /// Where to find one row's body that this registry's own view no longer holds. See
    /// [`RowSource`]. `None` in every head and every test that predates it, in which case a
    /// `FetchRow` for a trimmed ordinal answers `None`.
    pub fn set_row_source(&self, rows: Arc<dyn RowSource>) {
        *self.rows.lock().unwrap_or_else(|e| e.into_inner()) = Some(rows);
    }

    /// Called once for every daemon-level broadcast, before it reaches the sessions' logs.
    pub fn set_broadcast_observer(&self, observer: BroadcastObserver) {
        *self
            .broadcast_observer
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some(observer);
    }

    /// The operator's chat seat: answers a head's `RoomChat` request. `None` on a daemon with no
    /// host coordinator, in which case the reply says so. The seat is handed this daemon's
    /// fan-out before it is installed, because the heads it writes to are the server's.
    pub fn set_room_chat(self: &Arc<Self>, seat: RoomChatSeat) {
        let me = Arc::clone(self);
        (seat.attach)(Arc::new(move |except, message, names_you| {
            me.room_chat_pushed(except, message, names_you)
        }));
        let me = Arc::clone(self);
        (seat.attach_marks)(Arc::new(move |room, seq, marks| {
            me.room_chat_mark_moved(room, seq, marks)
        }));
        *self.room_chat.lock().unwrap_or_else(|e| e.into_inner()) = Some(seat);
    }

    /// A head's connection began chatting: from here a pushed message reaches it.
    pub fn chat_head(&self, head: &str, sink: RoomChatSink) {
        self.chatting
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(head.to_string(), sink);
    }

    /// The same head, as a moved mark is written to it. Registered beside [`Registry::chat_head`]
    /// by the connection's own chat worker.
    pub fn chat_marks_head(&self, head: &str, sink: RoomMarkSink) {
        self.marking
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(head.to_string(), sink);
    }

    /// A pin or a reaction moved on a line the operator's room view draws: every head that chats
    /// hears it, so the line's marks change in place instead of at the next poll.
    pub fn room_chat_mark_moved(&self, room: String, seq: u64, marks: serde_json::Value) {
        let sinks: Vec<RoomMarkSink> = self
            .marking
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .values()
            .map(Arc::clone)
            .collect();
        for sink in sinks {
            sink(room.clone(), seq, marks.clone());
        }
    }

    /// One message the coordinator pushed to the operator's seat, to every head that has chatted.
    /// The sinks are collected under the lock and called without it: a head's socket is not the
    /// registry's to hold while the others wait.
    pub fn room_chat_pushed(
        &self,
        except: Option<&str>,
        message: serde_json::Value,
        names_you: bool,
    ) {
        let sinks: Vec<RoomChatSink> = self
            .chatting
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .filter(|(head, _)| except != Some(head.as_str()))
            .map(|(_, sink)| Arc::clone(sink))
            .collect();
        for sink in sinks {
            sink(message.clone(), names_you);
        }
    }

    /// Run one operator chat request for `head` through the seat, or say there is none.
    pub fn room_chat(&self, head: &str, op: serde_json::Value) -> serde_json::Value {
        let seat = self
            .room_chat
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        match seat {
            Some(s) => (s.ask)(head, op),
            None => serde_json::json!({"error": "this daemon has no room chat seat"}),
        }
    }

    /// A head's connection ended: the seat drops whatever it held for it. Called from the
    /// connection's own chat worker, which outlives the reader loop by exactly its last reply.
    pub fn room_chat_gone(&self, head: &str) {
        self.chatting
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(head);
        self.marking
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(head);
        if let Some(seat) = self
            .room_chat
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
        {
            (seat.gone)(head);
        }
    }

    /// Where the oracle's exchange can be read. See [`DiagnosticSource`].
    pub fn set_diagnostic_source(&self, diagnostics: Arc<dyn DiagnosticSource>) {
        *self.diagnostics.lock().unwrap_or_else(|e| e.into_inner()) = Some(diagnostics);
    }

    /// Who proposes `!` completions when the history has none. See [`ShellSuggester`]. `None`
    /// means a `SuggestShell` answers with an empty list, which the head reads as no suggestion.
    pub fn set_suggester(&self, suggester: Arc<dyn ShellSuggester>) {
        *self.suggester.lock().unwrap_or_else(|e| e.into_inner()) = Some(suggester);
    }

    /// The suggester this registry was given, or `None` when it was not.
    pub fn suggester(&self) -> Option<Arc<dyn ShellSuggester>> {
        self.suggester
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Who owns a pane's pty. See [`TerminalDriver`]. `None` means a `TermOpen` answers with a
    /// pane that is over and the sentence saying there is no driver, rather than with silence.
    pub fn set_terminal(&self, driver: Arc<dyn TerminalDriver>) {
        *self.terminal.lock().unwrap_or_else(|e| e.into_inner()) = Some(driver);
    }

    /// The pane's driver, or `None` when this registry was given none.
    pub fn terminal(&self) -> Option<Arc<dyn TerminalDriver>> {
        self.terminal
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Who holds the GitHub reviewer seat. See [`GithubSeat`]. Installed once, by the daemon.
    pub fn set_github(&self, seat: Arc<dyn GithubSeat>) {
        *self.github.lock().unwrap_or_else(|e| e.into_inner()) = Some(seat);
    }

    /// The GitHub reviewer seat, or `None` on a daemon that was given none.
    pub fn github(&self) -> Option<Arc<dyn GithubSeat>> {
        self.github
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Who settles a close here. See [`CloseSettler`]. Installed once, by the daemon.
    pub fn set_close_settler(&self, settler: Arc<dyn CloseSettler>) {
        *self.close_settler.lock().unwrap_or_else(|e| e.into_inner()) = Some(settler);
    }

    /// What settles a close here, or `None` for a registry nobody gave one.
    pub fn close_settler(&self) -> Option<Arc<dyn CloseSettler>> {
        self.close_settler
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Install the `review_verdict` floor the daemon's layers require, which the GitHub panel asks
    /// before it writes a review. Called where the review queue's stack comes into force.
    pub fn set_review_floor(&self, floor: Arc<dyn ReviewFloor>) {
        *self.review_floor.lock().unwrap_or_else(|e| e.into_inner()) = Some(floor);
    }

    /// The floor this daemon was given, or `None` when no layer answers `review_verdict`.
    pub fn review_floor(&self) -> Option<Arc<dyn ReviewFloor>> {
        self.review_floor
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Install a session's stdin driver. Called by the session's own harness at open - it is the
    /// half that owns the exec host, so it is the half that has the pipe - and never removed: a
    /// session this registry holds lives for the daemon's life. See [`PromptDriver`].
    pub fn set_prompt(&self, session_id: &str, driver: Arc<dyn PromptDriver>) {
        self.prompts
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(session_id.to_string(), driver);
    }

    /// Install this session's plugin-pane driver. Called by the daemon at open - it is the half
    /// that discovers the layers - and removed with the session ([`Registry::remove`]).
    pub fn set_pane_driver(&self, session_id: &str, driver: Arc<dyn PaneDriver>) {
        self.pane_drivers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(session_id.to_string(), driver);
    }

    /// This session's plugin-pane driver, or `None` for a session with no layers. A `PaneOpen`
    /// then answers nothing, which is what `/pane NAME` already knows how to say.
    pub fn pane_driver(&self, session_id: &str) -> Option<Arc<dyn PaneDriver>> {
        self.pane_drivers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(session_id)
            .cloned()
    }

    /// This session's stdin driver, or `None` for a session that has none. A `PromptAnswer` or a
    /// `SendLine` then answers with a sentence naming the absence rather than silence, which is
    /// `terminal`'s own rule one verb over.
    pub fn prompt(&self, session_id: &str) -> Option<Arc<dyn PromptDriver>> {
        self.prompts
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(session_id)
            .cloned()
    }

    /// One half of one decision's exchange, or `None` when there is no source or no record.
    pub fn diagnostic(
        &self,
        request_id: &str,
        kind: crate::protocol::DiagnosticKind,
    ) -> Option<String> {
        // Cloned out before the call, so the lock is not held across a SQLite read - the same
        // rule `row_body_from_store` keeps one screen up.
        let source = self
            .diagnostics
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()?;
        source.diagnostic(request_id, kind)
    }

    /// The body of a session ordinal, from the store, or `None` when there is no source or it does
    /// not hold that row. A separate door because it reads past the hub.
    pub fn row_body_from_store(&self, session_id: &str, row: usize) -> Option<String> {
        // The Arc is cloned out before the call, so the lock is not held across a SQLite
        // read: a head paging a trimmed row must not be able to block a listing.
        let source = self
            .rows
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()?;
        source.row_body(session_id, row)
    }

    /// A page of whole rows from the store, in ordinal order: what a head asks for when it has
    /// scrolled above its own window. Empty when nothing can answer.
    pub fn rows_from_store(
        &self,
        session_id: &str,
        from: usize,
        count: usize,
    ) -> Vec<(usize, crate::view::SnapshotItem)> {
        // Cloned out for `row_body_from_store`'s reason: no lock is held across a SQLite read.
        let source = self.rows.lock().unwrap_or_else(|e| e.into_inner()).clone();
        source
            .map(|s| s.row_items(session_id, from, count))
            .unwrap_or_default()
    }

    /// The stored rows of a session this daemon does not hold, shaped as the snapshot a read-only
    /// `Peek` answers with. `None` when the store knows no such session - the answer is a refusal,
    /// not an empty transcript.
    pub fn stored_snapshot(&self, session_id: &str) -> Option<crate::view::Snapshot> {
        let brief = self.source()?.lookup(session_id)?;
        let max = crate::view::ViewBounds::default().items;
        let mut items = Vec::new();
        while items.len() < max {
            let want = (max - items.len()).min(256);
            let page = self.rows_from_store(session_id, items.len(), want);
            if page.is_empty() {
                break;
            }
            let mut stopped = false;
            for (at, item) in page {
                if at != items.len() {
                    stopped = true;
                    break;
                }
                items.push(item);
            }
            if stopped {
                break;
            }
        }
        Some(crate::view::Snapshot {
            session_id: session_id.to_string(),
            seq: 0,
            dropped: 0,
            items_dropped: u64::from(brief.items.saturating_sub(items.len() as u32)),
            items_lead: 0,
            items,
            turn: None,
            open_decisions: Vec::new(),
            open_secrets: Vec::new(),
            settled_decisions: Vec::new(),
            warnings: Vec::new(),
            heads: Vec::new(),
            subagents: Vec::new(),
            activity: Default::default(),
            context_after: None,
        })
    }

    /// Conversation search, through the source that has the store. `None` is a daemon with no
    /// store: the caller says so in the answer rather than drawing an empty result list.
    pub fn search(
        &self,
        workspace: &str,
        session: Option<&str>,
        query: &str,
        all: bool,
        from: usize,
        count: usize,
    ) -> Option<crate::protocol::SearchAnswer> {
        let source = self.source()?;
        source.search(workspace, session, query, all, from, count)
    }

    /// [`Registry::rows_from_store`] for a transcript the session has LEFT: the rows a fork did not
    /// carry, which a head keeps on the screen as history. Named by transcript and not by session,
    /// because an ordinal names a row of one transcript and the session speaks only the newest.
    pub fn rows_from_store_in(
        &self,
        transcript_id: &str,
        from: usize,
        count: usize,
    ) -> Vec<(usize, crate::view::SnapshotItem)> {
        let source = self.rows.lock().unwrap_or_else(|e| e.into_inner()).clone();
        source
            .map(|s| s.row_items_in(transcript_id, from, count))
            .unwrap_or_default()
    }

    /// Who this session is for, as its STORE row says it. Not [`Registry::origin_of`], which is
    /// what this process knows: the store is the only memory of a session nothing here opened.
    pub fn stored_origin(&self, session_id: &str) -> Option<SessionOrigin> {
        self.source()?.origin_of(session_id)
    }

    fn source(&self) -> Option<Arc<dyn SessionSource>> {
        self.source
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// A session that is on disk and not in this daemon, or `None`. `None` for a session that IS
    /// live, deliberately: the caller asks this to decide whether to reopen or to switch.
    pub fn resumable(&self, session_id: &str) -> Option<StoredBrief> {
        if self.get(session_id).is_some() || self.opening(session_id) {
            return None;
        }
        self.source()?.lookup(session_id)
    }

    /// Who holds `session_id` open elsewhere, from the source's claims - see
    /// [`SessionSource::holder_of`]. The resume door asks before it announces a restore.
    pub fn holder_of(&self, session_id: &str) -> Option<SessionHolder> {
        self.source()?.holder_of(session_id)
    }

    /// Every session this registry holds a hub for, live ones only - the store's are not here.
    pub fn ids(&self) -> Vec<String> {
        self.lock()
            .entries
            .iter()
            .map(|(id, _)| id.clone())
            .collect()
    }

    pub fn get(&self, session_id: &str) -> Option<Arc<Hub>> {
        self.lock().entry(session_id).map(|e| e.hub.clone())
    }

    /// Say that this daemon has just SPAWNED `session_id`, whose session does not exist yet.
    /// Withdrawn by `spawn_settle` when the open finishes or fails.
    pub fn announce_spawn(&self, session_id: &str) {
        self.lock().spawning.insert(session_id.to_string());
    }

    /// The spawn is over and left no session - the child failed to open, or its thread ended.
    /// Idempotent, and a no-op for one [`Registry::adopt`] has already spent: an announcement that
    /// outlived its spawn would keep a session that does not exist looking alive for ever.
    pub fn spawn_settled(&self, session_id: &str) {
        self.lock().spawning.remove(session_id);
    }

    /// Whether `session_id` is a session this daemon is still opening - see
    /// [`Registry::announce_spawn`]. `false` for one it holds: ask [`Registry::get`] for that.
    pub fn opening(&self, session_id: &str) -> bool {
        self.lock().spawning.contains(session_id)
    }

    /// Resolve what a head asked to attach to. An empty id means whatever this daemon calls
    /// current, which is what a head with no session in mind asks for.
    pub fn resolve(&self, session_id: &str) -> Option<Arc<Hub>> {
        let g = self.lock();
        let want = if session_id.is_empty() {
            g.default_id.clone()
        } else {
            session_id.to_string()
        };
        g.entry(&want).map(|e| e.hub.clone())
    }

    /// Remember that this is the session a bare attach should land on.
    pub fn set_default(&self, session_id: &str) {
        let mut g = self.lock();
        if g.has(session_id) {
            g.default_id = session_id.to_string();
        }
    }

    pub fn default_id(&self) -> String {
        self.lock().default_id.clone()
    }

    /// One session, as a picker row. `None` if it is not here.
    pub fn brief(&self, session_id: &str) -> Option<SessionBrief> {
        let rows = self.live_rows(|id, _| id == session_id);
        let stored = self
            .source()
            .and_then(|s| s.lookup(session_id))
            .into_iter()
            .collect();
        self.assemble(rows, stored)
            .into_iter()
            .find(|b| b.session_id == session_id)
    }

    /// The children of `session_id` and its `parent`, as picker rows, from keyed reads: the cost
    /// follows the number of kin, never the number of sessions in the store.
    pub fn kin(&self, session_id: &str, parent: Option<&str>) -> Vec<SessionBrief> {
        let mut stored: Vec<StoredBrief> = Vec::new();
        if let Some(src) = self.source() {
            stored.extend(src.children_of(session_id));
            if let Some(p) = parent
                && let Some(row) = src.lookup(p)
            {
                stored.push(row);
            }
        }
        // A live child the store names as one counts too, so it is not listed as unheld.
        let rows = self.live_rows(|id, p| {
            p == Some(session_id) || Some(id) == parent || stored.iter().any(|d| d.session_id == id)
        });
        self.assemble(rows, stored)
    }

    /// The model this session is seated on now. The wiring is written at open from the daemon's
    /// default, and a resume or a switch reseats the session after that.
    pub fn set_model(&self, session_id: &str, model: &str) {
        let mut g = self.lock();
        let Some(e) = g.entry_mut(session_id) else {
            return;
        };
        if e.wiring.model == model {
            return;
        }
        e.wiring.model = model.to_string();
        g.roster_changes += 1;
    }

    /// The folder this session is actually rooted in, after a resume moved it to the row's own
    /// workspace. A head reads the wiring for `/restart`, which must follow the session.
    pub fn set_workspace(&self, session_id: &str, workspace: &str) {
        let mut g = self.lock();
        let changed = match g.entry_mut(session_id) {
            Some(e) if e.wiring.workspace != workspace => {
                e.wiring.workspace = workspace.to_string();
                true
            }
            _ => false,
        };
        if changed {
            g.roster_changes += 1;
        }
    }

    /// Record that a switch LANDED here: the model it landed on, the moment's word it was taken at,
    /// and now. Its own harness calls this where a queued switch is applied; a parent's `task_result`
    /// reads it back through [`Registry::model_taken`], which is the only way a fact taken inside one
    /// session's turn reaches a reader of another.
    pub fn note_model_taken(&self, session_id: &str, model: &str, when: &str) {
        let mut g = self.lock();
        let Some(e) = g.entry_mut(session_id) else {
            return;
        };
        e.model_taken = Some(ModelTaken {
            model: model.to_string(),
            when: when.to_string(),
            at_ms: now_ms(),
        });
    }

    /// The switch that put this session on the model it answers on, or `None` for a session that has
    /// never switched under this daemon.
    pub fn model_taken(&self, session_id: &str) -> Option<ModelTaken> {
        self.lock()
            .entry(session_id)
            .and_then(|e| e.model_taken.clone())
    }

    /// What a session is attached to. Empty for a session nobody registered.
    pub fn wiring(&self, session_id: &str) -> SessionWiring {
        self.lock()
            .entry(session_id)
            .map(|e| e.wiring.clone())
            .unwrap_or_default()
    }

    /// The session that spawned this one, from this registry's own entry: `None` for a top-level
    /// session and for one this registry does not hold.
    pub fn parent_of(&self, session_id: &str) -> Option<String> {
        self.lock()
            .entry(session_id)
            .and_then(|e| e.parent_session_id.clone())
    }

    /// A session a session started has that session as its parent: the rule, in the one place it
    /// is decided for every door a session can arrive through.
    pub fn parent_for(
        &self,
        session_id: &str,
        said: Option<String>,
        on_disk: Option<&str>,
    ) -> Option<String> {
        said.or_else(|| self.parent_of(session_id))
            .or_else(|| on_disk.map(str::to_string))
    }

    /// The ids of the sessions this registry holds, and nothing else - no store read (the store's
    /// listing is [`Registry::list`]'s, and it costs a scan). For the merge queue, which rings the
    /// root sessions of a repository whose target went red.
    pub fn held_ids(&self) -> Vec<String> {
        self.lock()
            .entries
            .iter()
            .map(|(id, _)| id.clone())
            .collect()
    }

    /// Whether this registry holds the session at all - the other half of `parent_of`'s `None`, for
    /// a caller that must tell *top-level* from *not here*.
    pub fn holds(&self, session_id: &str) -> bool {
        self.lock().has(session_id)
    }

    /// Who this session is for, as this registry knows it: the entry's own answer, and
    /// [`crate::SessionOrigin::Operator`] for a session with no entry.
    pub fn origin_of(&self, session_id: &str) -> SessionOrigin {
        self.lock()
            .entry(session_id)
            .map(|e| e.origin)
            .unwrap_or_default()
    }

    /// The first attach a daemon serves lands on the session it opened eagerly, which was recorded
    /// as the operator's before anybody asked for it. Whoever opens it is who it is for.
    pub fn note_attach(&self, session_id: &str, kind: &str, identity: &str) {
        let first = !self
            .first_attach
            .swap(true, std::sync::atomic::Ordering::SeqCst);
        if first && self.default_id() == session_id {
            self.record_origin(session_id, SessionOrigin::of_opener(kind, identity));
        }
    }

    /// Write down who this session is for: the one door for the fact, in memory and on disk. Two
    /// places because the two questions - what is live and what will come back - are different.
    pub fn record_origin(&self, session_id: &str, origin: SessionOrigin) {
        {
            let mut g = self.lock();
            g.roster_changes += 1;
            if let Some(e) = g.entry_mut(session_id) {
                e.origin = origin;
                e.hub
                    .set_started_by_a_package(origin == SessionOrigin::Package);
            }
        }
        if let Some(src) = self.source() {
            src.set_origin(session_id, origin);
        }
    }

    /// The role a session was seated as, as a row shows it: a profile's name, or its seat's own.
    /// Written by the daemon once the session is OPEN, since a child is adopted after its own open.
    /// A session on disk reads the store's half, filled from the child's run record.
    pub fn set_role(&self, session_id: &str, role: &str) {
        let mut g = self.lock();
        if let Some(e) = g.entry_mut(session_id) {
            e.role = role.to_string();
            g.roster_changes += 1;
        }
    }

    /// The watched session's shadow, as its harness sees it now. Counted as a roster change only
    /// when it moved, so a list is not rebuilt for an unchanged publish.
    pub fn set_shadow(&self, session_id: &str, shadow: Option<ShadowBrief>) {
        let mut g = self.lock();
        if let Some(e) = g.entry_mut(session_id)
            && e.shadow != shadow
        {
            e.shadow = shadow;
            g.roster_changes += 1;
        }
    }

    /// What [`Registry::set_shadow`] was given last.
    pub fn shadow_of(&self, session_id: &str) -> Option<ShadowBrief> {
        self.lock().entry(session_id).and_then(|e| e.shadow.clone())
    }

    /// What [`Registry::set_role`] was given: empty for a session nobody has seated yet, and for
    /// one on disk - see the method for why the store is not asked.
    pub fn role_of(&self, session_id: &str) -> String {
        self.lock()
            .entry(session_id)
            .map(|e| e.role.clone())
            .unwrap_or_default()
    }

    /// The session's title as this registry holds it: the name it was created or adopted with, or
    /// the last one `set_title` wrote.
    pub fn title_of(&self, session_id: &str) -> Option<String> {
        self.lock().entry(session_id).map(|e| e.title.clone())
    }

    /// Drop every session and every source this registry holds. The sources reach back into
    /// the sessions that hold this registry, so without it a closed registry never drops: for a
    /// daemon run inside another process, whose teardown has to close its store and sockets.
    pub fn release(&self) {
        for id in self.ids() {
            if let Some(hub) = self.remove(&id) {
                hub.release();
            }
        }
        fn clear<T>(m: &Mutex<Option<T>>) {
            m.lock().unwrap_or_else(|e| e.into_inner()).take();
        }
        fn clear_map<K, V>(m: &Mutex<std::collections::HashMap<K, V>>) {
            m.lock().unwrap_or_else(|e| e.into_inner()).clear();
        }
        clear_map(&self.runs);
        clear_map(&self.run_names);
        clear_map(&self.panes);
        clear_map(&self.notes);
        clear_map(&self.skills);
        clear_map(&self.job_output);
        clear_map(&self.live_rows);
        clear_map(&self.usage_poll);
        clear_map(&self.settings_follow);
        clear_map(&self.job_list);
        clear_map(&self.prompts);
        clear_map(&self.pane_drivers);
        self.chatting
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
        clear(&self.room_chat);
        clear(&self.broadcast_observer);
        clear(&self.source);
        clear(&self.rows);
        clear(&self.diagnostics);
        clear(&self.suggester);
        clear(&self.terminal);
        clear(&self.github);
        clear(&self.close_settler);
        clear(&self.review_floor);
        clear(&self.secret_kept);
    }

    /// Forget a session: its entry, its run ender, its prompt driver and its notes source, and
    /// close its hub. The hub is closed first, so no reader sees a half-forgotten session.
    pub fn remove(&self, session_id: &str) -> Option<Arc<Hub>> {
        self.remove_saying(session_id, bye::SESSION_CLOSED)
    }

    /// [`Registry::remove`] with the sentence the heads of this session are given: which ending
    /// this is. A forgotten session is not the daemon going away, and a holder told otherwise
    /// reports a death that happened to nobody.
    pub fn remove_saying(&self, session_id: &str, reason: &str) -> Option<Arc<Hub>> {
        // The hub is CLOSED before the session stops being visible: `take` is the instant `get`
        // starts answering `None`, and everything that races it must already be closed.
        let hub = self.get(session_id)?;
        hub.close_saying(reason);
        let entry = {
            let mut g = self.lock();
            // A session removed before its open finished is not *still opening*: the spawn that
            // announced it is over, whatever the reason.
            g.spawning.remove(session_id);
            g.take(session_id)?
        };
        // Each map under its own lock, never under the registry's - the ordering `close` keeps.
        let ender = self
            .runs
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(session_id);
        let names = self
            .run_names
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(session_id);
        let prompt = self
            .prompts
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(session_id);
        let notes = self
            .notes
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(session_id);
        self.notes_dirs
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(session_id);
        let skills = self
            .skills
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(session_id);
        let boundary = self
            .panes
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(session_id);
        let job_output = self
            .job_output
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(session_id);
        let pane_driver = self
            .pane_drivers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(session_id);
        let job_list = self
            .job_list
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(session_id);
        let live_rows = self
            .live_rows
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(session_id);
        let usage_poll = self
            .usage_poll
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(session_id);
        let settings_follow = self
            .settings_follow
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(session_id);
        // Dropped outside every lock: a closure's captures can run arbitrary `Drop`s (a
        // `HostProcesses` ends its deadline thread), and none of them may run under a registry
        // mutex another thread is waiting on.
        drop((
            ender,
            names,
            prompt,
            notes,
            skills,
            boundary,
            job_output,
            pane_driver,
            job_list,
            live_rows,
            usage_poll,
            settings_follow,
        ));
        Some(entry.hub)
    }

    /// When this daemon opened this session, or `None` for one it does not hold. An entry lookup
    /// and not `brief`, which builds a whole record to answer one number.
    pub fn created_ms(&self, session_id: &str) -> Option<u64> {
        self.lock().entry(session_id).map(|e| e.created_ms)
    }

    /// Publish the settings a session runs under. See `Entry::settings`.
    /// A changed set is pushed to attached heads. A `model` row that moved is also a warning,
    /// which is history a later head reads.
    pub fn set_settings(&self, session_id: &str, rows: Vec<crate::protocol::SettingRow>) {
        let now = model_row(&rows);
        let (hub, changed, moved) = {
            let mut g = self.lock();
            let Some(e) = g.entry_mut(session_id) else {
                return;
            };
            let was = model_row(&e.settings);
            let changed = e.settings != rows;
            if changed {
                e.settings = rows.clone();
            }
            // The first publish is what a head reads on attaching; only a move is news.
            let moved = match (was, now) {
                (Some(was), Some(now)) if was != now => Some(now),
                _ => None,
            };
            (e.hub.clone(), changed, moved)
        };
        // Only a CHANGE: a flush that republishes what a head already draws must not redraw it.
        if changed {
            let rows = self.with_live_rows(session_id, rows);
            hub.push_frame(crate::protocol::ServerFrame::Settings { rows });
        }
        let Some(moved) = moved else {
            return;
        };
        // Nobody to tell, and the publish is what would make the row history.
        if hub.attached_heads() == 0 {
            return;
        }
        hub.warn(crate::protocol::MODEL_SET, moved);
    }

    /// Publish what this session's harness found about its frozen prefix: the sentence an
    /// attaching head is handed, once, and never a flag. `for_model` is the same finding in the
    /// voice the model can act on - it is set and cleared here so the two cannot disagree.
    pub fn set_stale_prefix(
        &self,
        session_id: &str,
        said: Option<String>,
        for_model: Option<String>,
    ) {
        let (hub, was) = {
            let mut g = self.lock();
            match g.entry_mut(session_id) {
                Some(e) => {
                    let was = std::mem::replace(&mut e.stale_prefix, said.clone());
                    e.stale_for_model = for_model;
                    (e.hub.clone(), was)
                }
                None => return,
            }
        };
        if hub.attached_heads() == 0 {
            return;
        }
        match (said, was) {
            (Some(said), _) => {
                hub.warn("prefix_stale", said);
            }
            (None, Some(_)) => {
                hub.warn("prefix_current", PREFIX_CURRENT);
            }
            (None, None) => {}
        }
    }

    /// The sentence an attaching head should be told, or `None` for silence. See
    /// [`Registry::set_stale_prefix`].
    pub fn stale_prefix(&self, session_id: &str) -> Option<String> {
        let g = self.lock();
        g.entry(session_id).and_then(|e| e.stale_prefix.clone())
    }

    /// The same finding as the MODEL is told it: what it can and cannot call, and whose decision
    /// the fix is. `None` with [`Registry::stale_prefix`].
    pub fn stale_for_model(&self, session_id: &str) -> Option<String> {
        let g = self.lock();
        g.entry(session_id).and_then(|e| e.stale_for_model.clone())
    }

    /// Record whether the operator chose to wait for the next compaction to re-seat, and tell
    /// attached heads when the choice turns on. A fresh head is told in `server::seat_in`.
    pub fn set_reseat_at_compaction(&self, session_id: &str, on: bool) {
        let (hub, changed) = {
            let mut g = self.lock();
            match g.entry_mut(session_id) {
                Some(e) => {
                    let changed = std::mem::replace(&mut e.reseat_at_compaction, on) != on;
                    (e.hub.clone(), changed)
                }
                None => return,
            }
        };
        if changed && on && hub.attached_heads() > 0 {
            hub.warn(RESEAT_AT_COMPACTION, RESEAT_AT_COMPACTION_SAID);
        }
    }

    /// Whether this session's operator chose to re-seat at the next compaction.
    pub fn reseat_at_compaction(&self, session_id: &str) -> bool {
        let g = self.lock();
        g.entry(session_id).is_some_and(|e| e.reseat_at_compaction)
    }

    /// Say that this daemon's binary is older than the store it serves: the sentence every head is
    /// told on attach, or `None` when there is nothing to say.
    pub fn set_store_older(&self, said: Option<String>) {
        *self.store_older.lock().unwrap_or_else(|e| e.into_inner()) = said;
    }

    /// What an attaching head must be told, or `None`. See [`Registry::set_store_older`].
    pub fn store_older(&self) -> Option<String> {
        self.store_older
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Whether this `(session, identity)` still owes its protocol skew: `true` the first time, and
    /// `false` on every later attachment of the same head.
    pub fn first_skew_for(&self, session_id: &str, identity: &str) -> bool {
        self.skew_said
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(format!("{session_id}\0{identity}"))
    }

    /// The jobs a session's harness last published: the answer for a session that installed no
    /// [`JobListSource`].
    pub fn set_jobs(&self, session_id: &str, jobs: Vec<crate::protocol::JobEntry>) {
        let mut g = self.lock();
        if let Some(e) = g.entry_mut(session_id) {
            e.jobs = jobs;
        }
    }

    /// The monitors a session's harness last published - the job table's mailbox, for the same
    /// reason. Answered beside the jobs, on the same frame.
    pub fn set_monitors(&self, session_id: &str, monitors: Vec<crate::protocol::MonitorEntry>) {
        let mut g = self.lock();
        if let Some(e) = g.entry_mut(session_id) {
            e.monitors = monitors;
        }
    }

    pub fn monitors(&self, session_id: &str) -> Vec<crate::protocol::MonitorEntry> {
        let g = self.lock();
        g.entry(session_id)
            .map(|e| e.monitors.clone())
            .unwrap_or_default()
    }

    /// The session's jobs: read live when its harness installed a source, else the mailbox.
    pub fn jobs(&self, session_id: &str) -> Vec<crate::protocol::JobEntry> {
        // Cloned out before it is called, so the lock is not held across the host's own.
        let source = self
            .job_list
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(session_id)
            .cloned();
        if let Some(source) = source {
            return source();
        }
        let g = self.lock();
        g.entry(session_id)
            .map(|e| e.jobs.clone())
            .unwrap_or_default()
    }

    /// Install a session's standing-notes source. Called by the session's own harness at open - it
    /// is the half that owns the token counter, which decides the form each note has - and removed
    /// with the session ([`Registry::remove`]). See [`NotesSource`].
    pub fn set_notes_source(&self, session_id: &str, source: NotesSource) {
        self.notes
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(session_id.to_string(), source);
    }

    /// The `/skills` pane's rows, read NOW from this session's source. Empty when the harness has
    /// not opened, which the pane says rather than hides.
    pub fn skills(&self, session_id: &str) -> Vec<crate::protocol::SkillRow> {
        let source = self
            .skills
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(session_id)
            .cloned();
        source.map(|s| s()).unwrap_or_default()
    }

    /// Install a session's skills source - the `/skills` pane's rows, read on the ask. Called by the
    /// session's own harness at open ([`Registry::set_notes_source`]'s shape and reasons).
    pub fn set_skills_source(&self, session_id: &str, source: SkillsSource) {
        self.skills
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(session_id.to_string(), source);
    }

    /// Set the directory this session's notes tool writes into. See [`Registry::notes_dir`].
    pub fn set_notes_dir(&self, session_id: &str, dir: String) {
        self.notes_dirs
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(session_id.to_string(), dir);
    }

    /// The session's project notes directory, `None` when it has none.
    pub fn notes_dir(&self, session_id: &str) -> Option<String> {
        self.notes_dirs
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(session_id)
            .cloned()
    }

    /// The standing notes a session's harness reads, one row each, read NOW. A read and not a
    /// mailbox, unlike `jobs`: the notes are the harness's own answer at the moment of asking.
    pub fn notes(&self, session_id: &str) -> Vec<crate::protocol::NoteEntry> {
        // The closure is cloned out before it is called, so the lock is not held across a
        // readdir, a file read and a pass of token counting - the same rule
        // `row_body_from_store` keeps one screen up.
        let source = self
            .notes
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(session_id)
            .cloned();
        source.map(|s| s()).unwrap_or_default()
    }

    /// Install a session's live job-list read. See [`JobListSource`].
    pub fn set_job_list_source(&self, session_id: &str, source: JobListSource) {
        self.job_list
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(session_id.to_string(), source);
    }

    /// Install a session's read-time rows. See [`LiveRowsSource`].
    pub fn set_live_rows_source(&self, session_id: &str, source: LiveRowsSource) {
        self.live_rows
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(session_id.to_string(), source);
    }

    /// Install what a picker opening asks this session's harness for. See [`UsagePollSource`].
    pub fn set_usage_poll_source(&self, session_id: &str, source: UsagePollSource) {
        self.usage_poll
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(session_id.to_string(), source);
    }

    /// Install what a head about to read this session's rows asks its harness for. See
    /// [`SettingsFollowSource`].
    pub fn set_settings_follow_source(&self, session_id: &str, source: SettingsFollowSource) {
        self.settings_follow
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(session_id.to_string(), source);
    }

    /// A head is about to read this session's rows: ask its harness to bring them up to date with
    /// the box's files. `false` when no harness installed the door, and the rows are answered as
    /// they stand.
    pub fn follow_settings(&self, session_id: &str) -> bool {
        let source = self
            .settings_follow
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(session_id)
            .cloned();
        let Some(source) = source else {
            return false;
        };
        source();
        true
    }

    /// A head's picker opened on this session. `false` when no harness installed a poll.
    pub fn poll_usage(&self, session_id: &str) -> bool {
        let source = self
            .usage_poll
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(session_id)
            .cloned();
        source.map(|s| s()).is_some()
    }

    /// Push the session's rows to its heads as a read would answer them: for read-time rows that
    /// moved with nothing published.
    pub fn push_settings(&self, session_id: &str) -> bool {
        let (hub, rows) = {
            let g = self.lock();
            let Some(e) = g.entry(session_id) else {
                return false;
            };
            (e.hub.clone(), e.settings.clone())
        };
        let rows = self.with_live_rows(session_id, rows);
        hub.push_frame(crate::protocol::ServerFrame::Settings { rows });
        true
    }

    /// One row of a session's settings, in place of the row stored under its key, and pushed: the
    /// door for a fact a turn knows AT THE MOMENT IT TAKES IT, before the owner's next full
    /// publish. `false` when this registry has no such session.
    pub fn merge_setting(&self, session_id: &str, row: crate::protocol::SettingRow) -> bool {
        let (hub, rows) = {
            let mut g = self.lock();
            let Some(e) = g.entry_mut(session_id) else {
                return false;
            };
            let mut rows = e.settings.clone();
            match rows.iter_mut().find(|r| r.key == row.key) {
                Some(had) if *had == row => return true,
                Some(had) => *had = row,
                None => rows.push(row),
            }
            e.settings = rows.clone();
            (e.hub.clone(), rows)
        };
        let rows = self.with_live_rows(session_id, rows);
        hub.push_frame(crate::protocol::ServerFrame::Settings { rows });
        true
    }

    /// Take one settings row out and push what is left - the other half of [`Self::merge_setting`],
    /// for the moment the fact stops being true. `false` when this registry has no such session.
    pub fn drop_setting(&self, session_id: &str, key: &str) -> bool {
        let (hub, rows) = {
            let mut g = self.lock();
            let Some(e) = g.entry_mut(session_id) else {
                return false;
            };
            if !e.settings.iter().any(|r| r.key == key) {
                return true;
            }
            e.settings.retain(|r| r.key != key);
            (e.hub.clone(), e.settings.clone())
        };
        let rows = self.with_live_rows(session_id, rows);
        hub.push_frame(crate::protocol::ServerFrame::Settings { rows });
        true
    }

    /// `rows` with the session's read-time rows in place of any stored under the same keys.
    fn with_live_rows(
        &self,
        session_id: &str,
        mut rows: Vec<crate::protocol::SettingRow>,
    ) -> Vec<crate::protocol::SettingRow> {
        let source = self
            .live_rows
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(session_id)
            .cloned();
        if let Some(source) = source {
            let live = source();
            rows.retain(|r| !live.iter().any(|l| l.key == r.key));
            rows.extend(live);
        }
        rows
    }

    /// Install a session's live job-output read. Called by the session's own harness at open, when
    /// it has a process host. See [`JobOutputSource`].
    pub fn set_job_output_source(&self, session_id: &str, source: JobOutputSource) {
        self.job_output
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(session_id.to_string(), source);
    }

    /// One job's output window, read NOW, off the worker - or `None` when this session has no live
    /// source or its host does not hold the job, and the read must be queued for the worker to
    /// answer from the store. See [`JobOutputSource`].
    pub fn job_output(
        &self,
        session_id: &str,
        job: &str,
        offset: u64,
    ) -> Option<crate::SessionEvent> {
        // Cloned out before it is called, so the lock is not held across the host's own.
        let source = self
            .job_output
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(session_id)
            .cloned()?;
        source(job, offset)
    }

    /// Replace the one row keyed `row.key` (or add it) in what the session last published, and push
    /// it to the heads when that changed it. For a reading that lands between publishes. `false`
    /// when the session is gone.
    pub fn put_setting(&self, session_id: &str, row: crate::protocol::SettingRow) -> bool {
        let (hub, rows) = {
            let mut g = self.lock();
            let Some(e) = g.entry_mut(session_id) else {
                return false;
            };
            match e.settings.iter_mut().find(|r| r.key == row.key) {
                Some(r) if *r == row => return true,
                Some(r) => *r = row,
                None => e.settings.push(row),
            }
            (e.hub.clone(), e.settings.clone())
        };
        let rows = self.with_live_rows(session_id, rows);
        hub.push_frame(crate::protocol::ServerFrame::Settings { rows });
        true
    }

    /// What a session's harness last published. Empty for a session whose
    /// harness has not opened, which the head says rather than hides.
    pub fn settings(&self, session_id: &str) -> Vec<crate::protocol::SettingRow> {
        let rows = {
            let g = self.lock();
            g.entry(session_id)
                .map(|e| e.settings.clone())
                .unwrap_or_default()
        };
        let mut rows = self.with_live_rows(session_id, rows);
        if let Some(why) = self.idle_hold() {
            rows.push(crate::protocol::SettingRow {
                key: IDLE_EXIT_KEY.into(),
                value: if why.is_empty() {
                    "nothing holds it".into()
                } else {
                    format!("held: {why}")
                },
                source: "daemon".into(),
                editable: String::new(),
                choices: Vec::new(),
                tools: Vec::new(),
            });
        }
        rows
    }

    /// Record what holds the idle exit, `""` for nothing. The daemon's idle look writes it.
    pub fn set_idle_hold(&self, why: Option<String>) {
        *self.idle_hold.lock().unwrap_or_else(|e| e.into_inner()) = Some(why.unwrap_or_default());
    }

    /// What holds the idle exit, as [`Registry::set_idle_hold`] last recorded it.
    pub fn idle_hold(&self) -> Option<String> {
        self.idle_hold
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Name a session. Empty is allowed and means "no name"; a head then shows the id, which is
    /// the honest fallback.
    pub fn set_title(&self, session_id: &str, title: impl Into<String>) {
        let mut g = self.lock();
        // Counted even when no entry is live: a stored session's name changed too.
        g.roster_changes += 1;
        if let Some(e) = g.entry_mut(session_id) {
            e.title = title.into();
        }
    }

    /// A number that moves whenever a session is added, removed, renamed or re-originated here.
    /// Changes made to the shared store by another daemon do not move it.
    pub fn roster_version(&self) -> u64 {
        self.lock().roster_changes
    }

    /// Name a session and make it durable, through the source: both halves or neither, because
    /// the in-memory title is what a head shows and the row is what survives.
    pub fn rename(&self, session_id: &str, title: &str) -> Result<(), String> {
        let Some(src) = self.source() else {
            return Err("this daemon has no store, so a name would not survive it".into());
        };
        src.set_title(session_id, title)?;
        self.set_title(session_id, title);
        Ok(())
    }

    /// Would `title` be refused for a session about to be created in `workspace`? Asked BEFORE
    /// the session exists, so a head that typed a name another session holds is told so by the
    /// frame that asked, not by a row that came back unnamed a turn later. The source owns the
    /// rule; the registry contributes what it holds and has not written down yet.
    pub fn name_ok(&self, id: &str, workspace: &str, title: &str) -> Result<(), String> {
        let held: Vec<HeldName> = {
            let g = self.lock();
            g.entries
                .iter()
                .filter(|(other, e)| other != id && !e.title.trim().is_empty())
                // A child's title is not an address, so it holds no name - the same rule the
                // store's index keeps.
                .filter(|(_, e)| e.parent_session_id.is_none())
                .map(|(other, e)| HeldName {
                    id: other.clone(),
                    title: e.title.clone(),
                    workspace: e.wiring.workspace.clone(),
                })
                .collect()
        };
        match self.source() {
            Some(src) => src.name_taken(id, workspace, title, &held),
            None => Ok(()),
        }
    }

    /// Put a session out of sight, or bring it back, on its row - through the source, because the
    /// registry's roster is what a head draws and the row is what the next daemon's listing reads.
    /// Archiving CLOSES a live session first, and the warn is sent before the close so the heads
    /// attached to it read why instead of a bare `Bye`.
    ///
    /// `by` is the door's own cause, carried to the close: an archive is a head's act, so the work
    /// under the session ends with it rather than coming back on a resume.
    pub fn archive(&self, session_id: &str, reason: &str, by: StopCause) -> Result<(), String> {
        let Some(src) = self.source() else {
            return Err("this daemon has no store, so an archive would not survive it".into());
        };
        // Written before the close: a row that cannot be written leaves the session running, and
        // there is nothing to un-close.
        src.set_archived(session_id, true, reason)?;
        if let Some(hub) = self.get(session_id) {
            hub.warn(
                "session_archived",
                format!(
                    "this session was put out of sight{}. Nothing is deleted: the rows stay in \
                     the store, `letibot --sessions --archived` lists it, and `letibot --session \
                     {session_id}` opens it again (which takes it back into the list).",
                    match reason.trim() {
                        "" => String::new(),
                        words => format!(" because {words}"),
                    }
                ),
            );
            self.close_session_saying(session_id, by, bye::SESSION_ARCHIVED);
        }
        Ok(())
    }

    /// The other direction. A session that is not live is simply back in the list; there is
    /// nothing to reopen, because opening it is what a head does next.
    pub fn unarchive(&self, session_id: &str) -> Result<(), String> {
        let Some(src) = self.source() else {
            return Err("this daemon has no store, so an archive would not survive it".into());
        };
        src.set_archived(session_id, false, "")
    }

    /// The session's shared selection: the source's, else what this registry kept.
    pub fn selection(&self, session_id: &str) -> SelectionRow {
        if let Some(row) = self.source().and_then(|s| s.selection(session_id)) {
            return row;
        }
        self.selections
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(session_id)
            .cloned()
            .unwrap_or_default()
    }

    /// Replace the session's shared selection whole. A `base_rev` that is not the stored rev is
    /// refused with what is stored (`Err`); no `base_rev` writes over it.
    pub fn set_selection(
        &self,
        session_id: &str,
        base_rev: Option<u64>,
        json: Option<&str>,
        by: &str,
    ) -> Result<SelectionRow, SelectionRow> {
        if let Some(out) = self
            .source()
            .and_then(|s| s.set_selection(session_id, base_rev, json, by))
        {
            return out;
        }
        let mut g = self.selections.lock().unwrap_or_else(|e| e.into_inner());
        let row = g.entry(session_id.to_string()).or_default();
        if base_rev.is_some_and(|b| b != row.rev) {
            return Err(row.clone());
        }
        *row = SelectionRow {
            rev: row.rev + 1,
            json: json.map(str::to_string),
            by: by.to_string(),
        };
        Ok(row.clone())
    }

    /// One session's todo list, from the source. Empty when there is no source or no list - see
    /// [`SessionSource::todos`].
    pub fn todos(&self, session_id: &str) -> Vec<crate::event::TodoEntry> {
        self.source()
            .map(|s| s.todos(session_id))
            .unwrap_or_default()
    }

    /// Every Claude Code seat's board the store holds, for the same read - see
    /// [`SessionSource::seat_boards`]. A registry with no source has none, which is what a head
    /// with nothing to draw says.
    pub fn seat_boards(&self) -> Vec<crate::event::SeatBoard> {
        self.source().map(|s| s.seat_boards()).unwrap_or_default()
    }

    /// The queues' snapshot, for a head's pane - see [`SessionSource::queues`]. A registry with no
    /// source says so in the snapshot rather than answering an empty queue.
    pub fn queues(&self) -> crate::event::QueueSnapshot {
        self.source()
            .map(|s| s.queues())
            .unwrap_or_else(|| crate::event::QueueSnapshot {
                unreadable: Some("this daemon has no session store, so it has no queues".into()),
                ..Default::default()
            })
    }

    /// The queues' snapshot for one asking session - [`Registry::queues`] with
    /// [`crate::event::QueueSnapshot::here`] filled from the source, so the head can scope what it
    /// draws to its own repository.
    pub fn queues_for(&self, session_id: &str) -> crate::event::QueueSnapshot {
        let mut snap = self.queues();
        snap.here = self.source().and_then(|s| s.queue_here(session_id));
        snap
    }

    /// Every session's hub, counted, plus the jobs row the registry keeps beside it - for the
    /// daemon's memory census. Collected under the registry lock and counted outside it, in
    /// [`Registry::broadcast`]'s order.
    pub fn census(&self) -> Vec<(crate::hub::HubCensus, usize)> {
        let hubs: Vec<(Arc<Hub>, usize)> = {
            let g = self.lock();
            g.entries
                .iter()
                .map(|(_, e)| (e.hub.clone(), e.jobs.len()))
                .collect()
        };
        hubs.into_iter()
            .map(|(h, jobs)| (h.census(), jobs))
            .collect()
    }

    /// Publish one event to EVERY session's log: the door a daemon-level fact takes. Every other
    /// publish goes to one session's hub.
    pub fn broadcast(&self, event: crate::event::SessionEvent) -> usize {
        // The hubs are collected under the registry lock and published outside it - the ordering
        // `list` and `get` follow: the registry lock is never held while a hub lock is taken, and a
        // publish that blocked a session would otherwise block the whole registry.
        let hubs: Vec<Arc<Hub>> = {
            let g = self.lock();
            g.entries.iter().map(|(_, e)| e.hub.clone()).collect()
        };
        let observer = self
            .broadcast_observer
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        if let Some(observe) = observer {
            observe(&event);
        }
        let mut reached = 0;
        for hub in hubs {
            hub.publish(event.clone());
            reached += 1;
        }
        reached
    }

    /// The ids this daemon holds live, in creation order. What a refusal may name, and never
    /// the store's index: a head that asked for a session is owed this daemon's own answer, and
    /// that index is every project's.
    pub fn live_ids(&self) -> Vec<String> {
        let g = self.lock();
        g.entries.iter().map(|(id, _)| id.clone()).collect()
    }

    /// Every session, in creation order, each cut under its own hub's lock. The hubs are cloned
    /// out from under the registry lock first, so a slow session cannot hold the list.
    pub fn list(&self) -> Vec<SessionBrief> {
        let rows = self.live_rows(|_, _| true);
        let stored: Vec<StoredBrief> = self.source().map(|s| s.list()).unwrap_or_default();
        self.assemble(rows, stored)
    }

    /// `(session, the seat that started it)` for the store's rows, in one read - what tells the open
    /// that a session is a PACKAGE, whose room is its project's. Empty for a registry with no store,
    /// and for a store whose rows record no starter (a session this build's daemons did not open).
    pub fn starters(&self) -> Vec<(String, String)> {
        self.source().map(|s| s.starters()).unwrap_or_default()
    }

    /// The live entries `keep` accepts (called with the id and the entry's parent), cloned out
    /// under one lock.
    fn live_rows(&self, keep: impl Fn(&str, Option<&str>) -> bool) -> Vec<LiveRow> {
        let g = self.lock();
        g.entries
            .iter()
            .filter(|(id, e)| keep(id, e.parent_session_id.as_deref()))
            .map(|(id, e)| {
                (
                    id.clone(),
                    e.title.clone(),
                    e.created_ms,
                    e.hub.clone(),
                    e.wiring.clone(),
                    e.parent_session_id.clone(),
                    e.origin,
                )
            })
            .collect()
    }

    /// Join live rows with the stored rows read for them, then append the stored rows no live
    /// entry holds.
    fn assemble(&self, rows: Vec<LiveRow>, stored: Vec<StoredBrief>) -> Vec<SessionBrief> {
        // Keyed once: a scan per row is quadratic in the store's size.
        let by_id: HashMap<&str, &StoredBrief> =
            stored.iter().map(|d| (d.session_id.as_str(), d)).collect();
        let live_ids: HashSet<String> = rows.iter().map(|r| r.0.clone()).collect();
        let mut out: Vec<SessionBrief> = rows
            .into_iter()
            .map(
                |(session_id, title, created_ms, hub, wiring, parent, origin)| {
                    let on_disk = by_id.get(session_id.as_str()).copied();
                    SessionBrief {
                        // A daemon started with `--title` and a store that already names the session must
                        // not disagree with itself: the store wins for a session it already has.
                        title: on_disk
                            .map(|d| d.title.clone())
                            .filter(|t| !t.is_empty())
                            .unwrap_or(title),
                        stored_items: on_disk.map(|d| d.items).unwrap_or(0),
                        created_ms,
                        status: hub.status(),
                        wiring,
                        live: true,
                        // The registry's own record wins over the store's for a live
                        // session; the store's is what remains after a restart.
                        parent_session_id: parent
                            .or_else(|| on_disk.and_then(|d| d.parent_session_id.clone())),
                        // The store's row is the only place the number survives a restart, so it
                        // is the source for a live session too: the hub's view has the same number
                        // while the daemon holds it, and a head gets the same fact either way.
                        context_tokens: on_disk.and_then(|d| d.context_tokens),
                        context_cached: on_disk.and_then(|d| d.context_cached),
                        stored_end: on_disk.and_then(|d| d.stored_end.clone()),
                        // The row is the pause's one home, live or not - the harness writes it the
                        // moment the verb lands, so the store is never behind the session here.
                        nags_paused: on_disk.and_then(|d| d.nags_paused),
                        waits_on_operator: on_disk.map(|d| d.waits_on_operator).unwrap_or(0),
                        // The live cards first, then the board's rows: a card holds a call now.
                        pending: hub
                            .pending()
                            .into_iter()
                            .chain(on_disk.map(|d| d.pending.clone()).unwrap_or_default())
                            .collect(),
                        // The runner's own record for a child it is running, then the store's for
                        // one a restart brought back.
                        slug: self
                            .slug(&session_id)
                            .or_else(|| on_disk.map(|d| d.slug.clone()))
                            .unwrap_or_default(),
                        // The store wins when both have an answer, the rule `title` above follows
                        // and for the same reason: a session's own row is what survives the daemon
                        // that wrote it.
                        origin: on_disk.map(|d| d.origin).unwrap_or(origin),
                        // When it last moved, off the row - and the creation time only for a
                        // session no store knows about yet, which has moved nowhere.
                        moved_ms: on_disk.map(|d| d.last_activity_ms).unwrap_or(created_ms),
                        // The role this daemon seated, off its own entry - never the store's: a
                        // role is a live seating and the store keeps the seat.
                        role: self.role_of(&session_id),
                        shadow: self.shadow_of(&session_id),
                        // The store's row is the one place a fork's source survives a restart, and
                        // a session's history is written as it goes, so it answers for both.
                        forked_from: on_disk.and_then(|d| d.forked_from.clone()),
                        session_id,
                    }
                },
            )
            .collect();
        // Then everything on disk this daemon is not holding, appended rather than interleaved by
        // time: the live ones are the ones a switch should reach first.
        for d in stored {
            if live_ids.contains(&d.session_id) {
                continue;
            }
            let mut brief = unheld(d);
            if self
                .foreign_children
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .contains(&brief.session_id)
            {
                brief.status.running = true;
                brief.status.model = brief.wiring.model.clone();
            }
            if brief.slug.is_empty() {
                brief.slug = self.slug(&brief.session_id).unwrap_or_default();
            }
            out.push(brief);
        }
        out
    }

    /// The sessions put out of sight: a head draws them as a group of their own, so it needs them
    /// beside the list and not in it. None of them is live - an archive closes what it puts away -
    /// which is why a stored row is all there is to build one from.
    pub fn list_archived(&self) -> Vec<SessionBrief> {
        self.source()
            .map(|s| s.list_archived())
            .unwrap_or_default()
            .into_iter()
            .map(unheld)
            .collect()
    }

    pub fn len(&self) -> usize {
        self.lock().entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// The next thing for the worker to do. Blocks. An open is drained before the command that
    /// woke the same session, because the session must exist before it can be served.
    pub fn next_work(&self) -> Option<Work> {
        match self.next_work_until(None) {
            WorkOrIdle::Work(w) => Some(w),
            // Unreachable without a deadline (see `next_any`), and `Closed` is the
            // `None` this has always returned.
            WorkOrIdle::Idle | WorkOrIdle::Closed => None,
        }
    }

    /// The next thing for the worker to do, giving up at `deadline` and saying so: the worker's
    /// one blocking call that also carries the clock.
    pub fn next_work_until(&self, deadline: Option<Instant>) -> WorkOrIdle {
        loop {
            match self.bell.next_any_until(deadline) {
                RingWait::Closed => return WorkOrIdle::Closed,
                RingWait::Idle => return WorkOrIdle::Idle,
                RingWait::Ring(Ring::Open(id)) => return WorkOrIdle::Work(Work::Open(id)),
                // Not filtered on the registry holding it, unlike the two arms below: the whole
                // point of a close is that it does not any more, and dropping the ring here would
                // drop the harness the worker still owns.
                RingWait::Ring(Ring::Close(id, by)) => {
                    return WorkOrIdle::Work(Work::Close(id, by));
                }
                // A wake for a session this registry does not hold is dropped, the same way a command
                // for one is, and it is SAID, because a ring dropped in silence looks like a stuck session.
                RingWait::Ring(Ring::Woken(id)) => {
                    if self.get(&id).is_some() {
                        return WorkOrIdle::Work(Work::Woken(id));
                    }
                    eprintln!(
                        "  {id} · a wake was dropped: no session of that id is held here. A \
                         settlement behind it is still a row with `delivered = 0`, and the \
                         session's next open says it."
                    );
                }
                RingWait::Ring(Ring::Command(id)) => {
                    let Some(hub) = self.get(&id) else { continue };
                    if let Some(cmd) = hub.try_command() {
                        self.set_default(&id);
                        return WorkOrIdle::Work(Work::Command(id, cmd));
                    }
                }
            }
        }
    }

    /// Close this session here and let go of it: the registry's half of `CloseSession`. Two acts
    /// in this order, and the order is the whole of it.
    ///
    /// `by` is the door's own cause, and it is what the session's children are stopped with: a
    /// person closing a planner ends the work under it, while the idle reaper closing the same
    /// session for its own reasons leaves every child resumable.
    pub fn close_session(&self, session_id: &str, by: StopCause) -> bool {
        self.close_session_saying(session_id, by, bye::SESSION_CLOSED)
    }

    /// [`Registry::close_session`] saying what the heads of this session are to read.
    pub fn close_session_saying(&self, session_id: &str, by: StopCause, reason: &str) -> bool {
        let held = self.remove_saying(session_id, reason).is_some();
        self.bell.ring_close(session_id, by);
        held
    }

    /// The next command for the worker, and which session it belongs to. Blocks. A ring whose
    /// command is already drained is skipped rather than answered.
    pub fn next_command(&self) -> Option<(String, QueuedCommand)> {
        loop {
            let id = self.bell.next()?;
            let Some(hub) = self.get(&id) else { continue };
            if let Some(cmd) = hub.try_command() {
                self.set_default(&id);
                return Some((id, cmd));
            }
        }
    }

    /// Install what this session must end when the daemon stops. Set once per session, at open,
    /// beside the other seams.
    pub fn watch_runs(&self, session: &str, ender: RunEnder) {
        self.runs
            .lock()
            .expect("run enders")
            .insert(session.to_string(), ender);
    }

    /// Install what this session can NAME as in flight, beside its ender and for the announcement.
    /// See [`RunNames`]: the same table read without a kill.
    pub fn name_runs(&self, session: &str, names: RunNames) {
        self.run_names
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(session.to_string(), names);
    }

    /// Every run this daemon is about to end, in sentences - the pure read behind the announcement,
    /// from the two tables that know one: the process host's and `PromptDriver`'s. Neither is a
    /// superset of the other, which is why both are asked.
    pub fn runs_ending(&self) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        let reporters: Vec<RunNames> = self
            .run_names
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .values()
            .cloned()
            .collect();
        for names in &reporters {
            out.extend(names());
        }
        let drivers: Vec<Arc<dyn PromptDriver>> = self
            .prompts
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .values()
            .cloned()
            .collect();
        for driver in &drivers {
            if let Some((job, command)) = driver.in_flight() {
                out.push(format!("`{command}` (`{job}`)"));
            }
        }
        out
    }

    /// Say what this stop is about to end, before it ends it, and once. `false` when the sentence
    /// has already gone out - the `Stop` frame's thread says it and then `close` does not - or when
    /// nothing is running.
    pub fn announce_runs_ending(&self) -> bool {
        if self
            .announced
            .swap(true, std::sync::atomic::Ordering::SeqCst)
        {
            return false;
        }
        let named = self.runs_ending();
        if named.is_empty() {
            return false;
        }
        let hubs: Vec<Arc<Hub>> = self
            .lock()
            .entries
            .iter()
            .map(|(_, e)| e.hub.clone())
            .collect();
        for hub in &hubs {
            for name in &named {
                hub.warn(
                    "daemon_stopping_runs",
                    format!(
                        "the daemon was asked to stop while {name} was running, so it is being \
                         ended with it"
                    ),
                );
            }
        }
        true
    }

    /// Install the boundary this session's `!term` panes run inside. See [`PaneBoundary`]. A second
    /// install replaces the first, as [`Registry::watch_runs`] does: one process host, one boundary.
    pub fn bound_panes(&self, session: &str, boundary: PaneBoundary) {
        self.panes
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(session.to_string(), boundary);
    }

    /// This session's pane boundary, or `None` for a session that installed none.
    pub fn pane_boundary(&self, session: &str) -> Option<PaneBoundary> {
        self.panes
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(session)
            .cloned()
    }

    /// Close every session and the bell: every head wakes with `Bye`, every worker falls out of
    /// `next_command`. Every run still in flight is interrupted first, and named.
    pub fn close(&self) {
        self.close_saying(bye::SHUTTING_DOWN)
    }

    /// [`Registry::close`] saying WHICH ending this is, in the words of [`bye`]. The sentence is
    /// what a head branches on: a daemon going for good and one handing its sessions to the next
    /// build are opposite facts to a holder, and the socket cannot tell them apart.
    pub fn close_saying(&self, reason: impl Into<String>) {
        let reason = reason.into();
        // Said first, before any turn is interrupted: a subagent whose turn the interrupts below
        // end must be able to tell its daemon's stop from a person's (`is_stopping`).
        self.stopping
            .store(true, std::sync::atomic::Ordering::SeqCst);
        // The order this must keep is one closer's to keep: every run it ends is named before any
        // hub says `Bye`, and a caller that merely waits cannot break that. See the field.
        self.close_once
            .call_once(|| self.close_hubs_and_runs_saying(&reason));
    }

    /// The launcher's stop has begun: it interrupts every turn, then signals. Marked before any
    /// interrupt, so an interrupted child stays resumable and a wake in the gap opens no turn; then
    /// the journals are flushed, as a close does.
    pub fn begin_stop(&self) {
        self.stop_begun_ms
            .store(now_ms().max(1), std::sync::atomic::Ordering::SeqCst);
        let hubs: Vec<Arc<Hub>> = self
            .lock()
            .entries
            .iter()
            .map(|(_, e)| e.hub.clone())
            .collect();
        let by = std::time::Instant::now() + STOP_SAVE_WAIT;
        for h in hubs {
            let left = by.saturating_duration_since(std::time::Instant::now());
            if !h.journal_settled(left) {
                eprintln!(
                    "  {} · queued prompts not saved as the stop began",
                    h.session_id()
                );
            }
        }
    }

    /// [`Registry::close`] for a restart: each session's run ender keeps the host jobs that can
    /// outlive this daemon, for the next one to take back.
    pub fn close_for_restart(&self) {
        self.close_for_restart_saying(bye::RESTARTING)
    }

    /// [`Registry::close_for_restart`] naming the build the sessions are handed to, when there is
    /// one: a daemon re-executing onto an installed build says `daemon updated to <build>` so the
    /// holder of a session it reopened can be told the build rather than a failure.
    pub fn close_for_restart_saying(&self, reason: impl Into<String>) {
        self.restarting
            .store(true, std::sync::atomic::Ordering::SeqCst);
        self.close_saying(reason);
    }

    /// This stop is a restart ([`Registry::close_for_restart`]).
    pub fn is_restarting(&self) -> bool {
        self.restarting.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Ask every session of this daemon to end its turn at its OWN next round boundary instead of
    /// under the stop, with the sentence the turn says and the `Bye` carries. A round that never
    /// ends — a server that says nothing, a call that never returns — is not held by this and
    /// reaches no boundary: the wall-clock bound stays the answer to that, which is what keeps a
    /// wedged daemon from running for ever.
    ///
    /// The first reason asked stands. The request is not spent: a turn started after it is asked
    /// at its first boundary too, because the daemon is leaving and a round already in flight is
    /// the only work it may still finish.
    pub fn ask_to_break_at_the_boundary(&self, why: impl Into<String>) {
        let mut asked = self
            .boundary_break
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if asked.is_none() {
            *asked = Some(why.into());
        }
    }

    /// Why this daemon asked its turns to end at a round boundary, or `None` while it has not
    /// asked. Read by the round loop, which is the only place that knows a boundary has come.
    pub fn boundary_break(&self) -> Option<String> {
        self.boundary_break
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// The body of [`Registry::close`], run by exactly one thread; every other caller waits for it
    /// here and then returns. Every hub's `Bye` carries `reason`, so no head reads a fallback about
    /// an ending the daemon knew better than that.
    fn close_hubs_and_runs_saying(&self, reason: &str) {
        // THE BELL FIRST: everything waiting on this stop (the daemon's `next_work_until`, each
        // accept loop, a second `close`) is woken by it and by nothing else, so a hub or a run
        // ender that wedges must not be able to keep the whole daemon from stopping.
        self.bell.close();
        let hubs: Vec<Arc<Hub>> = self
            .lock()
            .entries
            .iter()
            .map(|(_, e)| e.hub.clone())
            .collect();
        {
            // THE TURNS FIRST, THE RUNS SECOND. A stop queued after the run enders arrives too late:
            // the enders kill the command the turn is in, and the turn then has nothing to report.
            for h in &hubs {
                if h.turn_in_flight() {
                    h.submit(
                        DAEMON_SUBMITTER,
                        "daemon-stopping",
                        // No expectation: this is not a head following the stream, and a seq
                        // check here could only refuse the stop.
                        0,
                        CommandKind::Interrupt {
                            reason: STOPPING_TURN_REASON.to_string(),
                            // The daemon's own going, so what this stops stays resumable: a stop
                            // the daemon made for itself is not an act anybody asked for.
                            by: StopCause::DaemonStop,
                        },
                    );
                }
            }
            // Every run this stop is about to end is NAMED FIRST, before a single kill: the enders
            // answer only once they have killed, and a kill that waits on a name has already lost it.
            self.announce_runs_ending();
            let enders: Vec<(String, RunEnder)> =
                self.runs.lock().expect("run enders").drain().collect();
            for (_session, ender) in &enders {
                // The return value is the runs it ended, which the announcement above has
                // already named: one row per run, before the row could not be sent.
                ender();
            }
        }
        // ONE deadline for every hub, as `begin_stop` has it: each hub's journal save is waited
        // for inside the daemon's exit grace, and N sessions cannot spend it N times.
        let by = std::time::Instant::now() + crate::hub::CLOSE_SAVE_WAIT;
        for h in hubs {
            h.close_within_saying(
                by.saturating_duration_since(std::time::Instant::now()),
                reason,
            );
        }
    }

    pub fn is_closed(&self) -> bool {
        self.bell.is_closed()
    }

    /// `close` has begun. Unlike [`Registry::is_stopping`] it never lapses: a background loop that
    /// ends on it must not end on a launcher's stop that was never followed by a signal.
    pub fn is_closing(&self) -> bool {
        self.stopping.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// This daemon has begun to stop: set at the very start of `close`, or by the launcher's
    /// interrupt ([`Registry::begin_stop`]), before the turns in flight are interrupted.
    pub fn is_stopping(&self) -> bool {
        if self.is_closing() {
            return true;
        }
        let begun = self.stop_begun_ms.load(std::sync::atomic::Ordering::SeqCst);
        begun != 0 && now_ms().saturating_sub(begun) < STOP_BEGUN_HOLD_MS
    }
}

/// Unix millis now, through the tree's one clock: re-exported so this module's callers keep
/// the path they have always used.
pub use letibot_metrics::now_ms;

#[cfg(test)]
#[cfg(test)]
mod tests;

#[cfg(test)]
mod stored_end_wire {
    use super::*;

    /// A brief from a daemon that predates `stored_end` still decodes, as `None` - which is why the
    /// field needed no protocol bump.
    #[test]
    fn a_brief_without_stored_end_decodes_as_not_told() {
        let b = SessionBrief {
            session_id: "s".into(),
            title: String::new(),
            created_ms: 0,
            status: SessionStatus::default(),
            wiring: SessionWiring::default(),
            live: false,
            stored_items: 0,
            parent_session_id: None,
            context_tokens: None,
            context_cached: None,
            stored_end: Some(StoredEnd::Answered {
                first_line: "done".into(),
            }),
            nags_paused: None,
            waits_on_operator: 0,
            pending: Vec::new(),
            slug: String::new(),
            origin: crate::SessionOrigin::Operator,
            moved_ms: 0,
            role: String::new(),
            shadow: None,
            forked_from: None,
        };
        let mut v = serde_json::to_value(&b).unwrap();
        assert_eq!(
            serde_json::from_value::<SessionBrief>(v.clone()).unwrap(),
            b,
            "round trip"
        );
        v.as_object_mut().unwrap().remove("stored_end");
        assert_eq!(
            serde_json::from_value::<SessionBrief>(v)
                .unwrap()
                .stored_end,
            None
        );
    }

    /// A child's name rides the list - the runner's record for a session this daemon holds - and a
    /// brief from a daemon that predates the field decodes with no name.
    #[test]
    fn a_childs_slug_is_on_its_brief_and_an_old_brief_has_none() {
        let r = Registry::new();
        let hub = r.new_hub("s-1-sub-1".to_string());
        r.adopt(
            hub,
            "s-1-sub-1".to_string(),
            SessionWiring::default(),
            Some("s-1".into()),
        )
        .unwrap();
        r.set_slug("s-1-sub-1", "fix-login");
        let b = r
            .list()
            .into_iter()
            .find(|b| b.session_id == "s-1-sub-1")
            .unwrap();
        assert_eq!(b.slug, "fix-login");
        r.set_slug("s-1-sub-1", "");
        assert_eq!(r.slug("s-1-sub-1"), None, "an empty name is no name");

        let mut v = serde_json::to_value(&b).unwrap();
        v.as_object_mut().unwrap().remove("slug");
        assert_eq!(serde_json::from_value::<SessionBrief>(v).unwrap().slug, "");
    }
}
