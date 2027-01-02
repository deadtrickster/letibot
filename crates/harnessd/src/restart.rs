//! A daemon restart - what a session was running when its daemon stopped, brought back or reminded
//! when a daemon opens it again.
//!
//! Only a daemon stop triggers it. Every record is stamped with the instance that wrote it
//! (`Registry::instance`), so a session opened by the daemon that already holds its records (a head
//! attaching, a `/resume`, a parked child) finds nothing of its own. Each record acted on is
//! re-stamped or closed.
//!
//! The down time comes from the previous daemon's `daemon_life` row ([`Lifeline`]): an orderly stop
//! wrote its exact time, and after a crash the last heartbeat is the latest moment it is known to
//! have been alive, so the down time can be up to one [`BEAT`] too long and the notice says so. It is
//! measured from the stop to the session's open, not to the daemon's start, so a session opened
//! hours later does not resume children on a stale tree. With no life row the stop is
//! [`Stopped::Unknown`] and said to be, never "down 0s".
//!
//! Under the threshold (`Config::restore_within`): mid-task subagents are resumed
//! (`crate::subagent_record`), monitors are declared again with the call that declared them (one that
//! cannot be is reported, not dropped), and jobs are not re-run, because running a command twice can
//! do harm - the model is reminded of each ([`job_line`]). Over it, or with an unknown down time,
//! nothing is restored and the model gets one reminder turn with the call that brings each thing
//! back. The warning is `restart_restored` or `restart_reminded` ([`Outcome`]).
//!
//! A restart with nothing running is said too, once per (session, restart), as a clock
//! ([`nothing_running`]): filed into the session and read at the next turn, never a turn of its own.
//! The exception is a session that owes work ([`Owed`]) or whose last words promised to act after a
//! restart ([`promises_a_restart`]): it gets a turn with the work named, one instruction, and
//! [`QUIET_END`] - an empty reply that renders nothing and leaves the session idle when there is
//! nothing to do after all ([`nothing_running_but`]).

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use letibot_sessionlog::registry::Registry;
use letibot_tokencore::store::{
    JobRecord, Store, StoredMonitor, TodoCondition, TodoItem, TodoNeed, TodoStatus,
};
use letibot_transcript::{Speaker, TranscriptItem};

/// How often a daemon writes its heartbeat - the bound on how wrong a crash's down time can be.
pub const BEAT: Duration = Duration::from_secs(30);

/// The default restore threshold.
pub const RESTORE_WITHIN: Duration = Duration::from_secs(3600);

/// The close a session comes back from, when a stop closed it and this open is the first since.
///
/// A close settles what the session was running - `Sessions::close` ends its children, jobs and
/// monitors - and `crate::close_settle` writes the owner row `closed` for it. That row is what this
/// reads, and it is readable only before the harness's own open flips it back to `live`, which is
/// why the fact is taken at the open and carried, not looked up in the restore body. A session in
/// that state was not interrupted by a daemon dying: what its rows still show as running was ended
/// on purpose, so a daemon that starts later has nothing of the gone one's to bring back. The
/// reaper writes the same state for an owner whose compute it has reaped, and for this decision the
/// two agree - the work was ended and written down by somebody, not cut short by a death.
///
/// Reopening is a different act and stays open to the person (`letibot --session <id>`): the
/// transcript comes back and their own prompt runs. What a close cancels is the automatic restore -
/// the notice, the resumed children, the re-armed monitors, and the wake that would start a turn.
pub fn closed_by_a_stop(store: &Store, session_id: &str) -> Option<String> {
    let owner = store.owner(session_id).ok()??;
    if !owner.state.compute_gone() {
        return None;
    }
    Some(match owner.closed_why.as_deref() {
        Some(why) if !why.trim().is_empty() => why.to_string(),
        _ => "its compute is gone and its rows were settled".to_string(),
    })
}

/// Who else writes `workspace` in this registry: a live non-shadow session of this daemon whose
/// folder is the same tree, by id. A close alone decides whether a restart reopens a session; this
/// is who owns the branch, so the skip can name the holder rather than guess at it. A shadow
/// watches its session's folder by design, so it never holds one and is never the answer.
pub fn worktree_held_by(registry: &Registry, session_id: &str, workspace: &str) -> Option<String> {
    let here = letibot_tokencore::store::canonical_folder(workspace);
    if here.is_empty() || session_id.ends_with(crate::shadow::SUFFIX) {
        return None;
    }
    registry.ids().into_iter().find(|other| {
        other != session_id
            && !other.ends_with(crate::shadow::SUFFIX)
            && letibot_tokencore::store::canonical_folder(&registry.wiring(other).workspace) == here
    })
}

/// A hub's queued operator prompts, kept in the session store.
pub struct StoreJournal {
    at: crate::config::StoreAt,
    session_id: String,
    store: Option<Store>,
}

impl StoreJournal {
    /// Attach `hub` to the store at `at`: put back the prompts a dead daemon left queued, and
    /// keep the queue saved from here on. Returns how many were put back.
    pub fn attach(hub: &letibot_sessionlog::Hub, at: impl Into<crate::config::StoreAt>) -> usize {
        let at = at.into();
        let session_id = hub.session_id();
        let store = at.open_existing().ok();
        let stored = store
            .as_ref()
            .and_then(|s| s.queued_prompts(&session_id).ok())
            .unwrap_or_default()
            .into_iter()
            .map(|p| letibot_sessionlog::JournaledPrompt {
                enqueued_ms: p.enqueued_ms,
                head_id: p.head_id,
                identity: p.identity,
                client_request_id: p.client_request_id,
                text: p.text,
                attachments: serde_json::from_str(&p.attachments_json).unwrap_or_default(),
                // Empty is how a prompt queued before the column says it carried no context, and a
                // document this build cannot read is the same answer rather than a lost prompt.
                context: (!p.context_json.is_empty())
                    .then(|| serde_json::from_str(&p.context_json).ok())
                    .flatten(),
                from: (!p.from_who.is_empty()).then_some(p.from_who),
                // Empty is a row written before the column: the steer every prompt then was.
                delivery: match p.delivery.as_str() {
                    "queue" => letibot_sessionlog::protocol::PromptDelivery::Queue,
                    _ => letibot_sessionlog::protocol::PromptDelivery::Steer,
                },
                skill: (!p.skill.is_empty()).then_some(p.skill),
            })
            .collect();
        let journal = StoreJournal {
            at,
            session_id,
            store,
        };
        hub.journal_prompts(Box::new(journal), stored)
    }
}

impl letibot_sessionlog::PromptJournal for StoreJournal {
    fn save(&mut self, prompts: &[letibot_sessionlog::JournaledPrompt]) -> Result<(), String> {
        if self.store.is_none() {
            self.store = Some(self.at.open_existing().map_err(|e| e.to_string())?);
        }
        let rows: Vec<_> = prompts
            .iter()
            .map(|p| letibot_tokencore::store::QueuedPrompt {
                enqueued_ms: p.enqueued_ms,
                head_id: p.head_id.clone(),
                identity: p.identity.clone(),
                client_request_id: p.client_request_id.clone(),
                text: p.text.clone(),
                attachments_json: serde_json::to_string(&p.attachments)
                    .unwrap_or_else(|_| "[]".into()),
                context_json: p
                    .context
                    .as_ref()
                    .and_then(|c| serde_json::to_string(c).ok())
                    .unwrap_or_default(),
                from_who: p.from.clone().unwrap_or_default(),
                delivery: match p.delivery {
                    letibot_sessionlog::protocol::PromptDelivery::Queue => "queue".into(),
                    letibot_sessionlog::protocol::PromptDelivery::Steer => "steer".into(),
                },
                skill: p.skill.clone().unwrap_or_default(),
            })
            .collect();
        self.store
            .as_ref()
            .ok_or_else(|| "no store".to_string())?
            .replace_queued_prompts(&self.session_id, &rows)
            .map_err(|e| e.to_string())
    }
}

/// A hub's durable warnings (`warning::is_durable`), kept in the session store.
pub struct StoreDisclosures {
    at: crate::config::StoreAt,
    session_id: String,
    store: Option<Store>,
}

impl StoreDisclosures {
    /// Attach `hub` to the store at `at`: replay the warnings a dead daemon kept into its view, and
    /// keep each durable one said from here on.
    pub fn attach(hub: &letibot_sessionlog::Hub, at: impl Into<crate::config::StoreAt>) {
        let at = at.into();
        let session_id = hub.session_id();
        let store = at.open_existing().ok();
        let last = letibot_sessionlog::ViewBounds::default().warnings;
        let stored = store
            .as_ref()
            .and_then(|s| s.disclosures(&session_id, last).ok())
            .unwrap_or_default()
            .into_iter()
            .map(|d| letibot_sessionlog::view::Warned {
                code: d.code,
                detail: d.detail,
                ts: d.ts_ms,
            })
            .collect();
        let journal = StoreDisclosures {
            at,
            session_id,
            store,
        };
        hub.journal_disclosures(Box::new(journal), stored);
    }
}

impl letibot_sessionlog::DisclosureJournal for StoreDisclosures {
    fn append(&mut self, w: &letibot_sessionlog::view::Warned) -> Result<(), String> {
        if self.store.is_none() {
            self.store = Some(self.at.open_existing().map_err(|e| e.to_string())?);
        }
        self.store
            .as_ref()
            .ok_or_else(|| "no store".to_string())?
            .append_disclosure(
                &self.session_id,
                &letibot_tokencore::store::Disclosure {
                    ts_ms: w.ts,
                    code: w.code.clone(),
                    detail: w.detail.clone(),
                },
            )
            .map_err(|e| e.to_string())
    }
}

/// This daemon's life, written down - the start, a heartbeat every [`BEAT`], and the stop.
/// The stop goes through a connection opened at the START, never a fresh one
pub struct Lifeline {
    store: Option<Store>,
    registry: Arc<Registry>,
    started: Arc<Mutex<bool>>,
}

impl Lifeline {
    pub fn start(
        at: Option<impl Into<crate::config::StoreAt>>,
        registry: Arc<Registry>,
    ) -> Lifeline {
        let at = at.map(Into::into);
        let started = Arc::new(Mutex::new(false));
        let mut store = None;
        if let Some(at) = &at {
            // The daemon's very first store call, so a fresh data directory's two files are made
            // here. The row itself is written off the boot path: a busy shared file held the
            // start for 30-40 s on a row nothing at boot reads.
            match at.open() {
                Ok(s) => {
                    // A second HANDLE on the same connection, moved to the heartbeat's thread
                    // `Store::open` shares, so this opens no descriptor of its own.
                    let beating = at.open().ok().and_then(|beat| {
                        let reg = registry.clone();
                        let gate = started.clone();
                        std::thread::Builder::new()
                            .name("daemon-heartbeat".into())
                            .spawn(move || {
                                record_start(&gate, &beat, &reg);
                                heartbeat(beat, reg)
                            })
                            .ok()
                    });
                    if beating.is_none() {
                        record_start(&started, &s, &registry);
                    }
                    store = Some(s);
                }
                Err(e) => eprintln!(
                    "  this daemon's start was not recorded ({e}); a restart after it cannot \
                     say how long it was down"
                ),
            }
        }
        Lifeline {
            store,
            registry,
            started,
        }
    }

    /// The orderly stop, said with its exact time.
    pub fn stopped(&self) {
        let Some(store) = &self.store else {
            return;
        };
        // After the start, never before it: a start written later would clear this stop.
        record_start(&self.started, store, &self.registry);
        let now = letibot_sessionlog::registry::now_ms();
        if let Err(e) = store.life_stopped(self.registry.instance(), now) {
            eprintln!("  this daemon's stop was not recorded ({e})");
        }
    }
}

/// Write the start row once, whichever of the heartbeat and the stop gets here first. The lock is
/// held across the write so the stop cannot slip in between.
fn record_start(gate: &Mutex<bool>, store: &Store, registry: &Registry) {
    let mut done = gate.lock().unwrap_or_else(|e| e.into_inner());
    if *done {
        return;
    }
    *done = true;
    if let Err(e) = store.life_started(registry.instance(), registry.started_ms()) {
        eprintln!(
            "  this daemon's start was not recorded ({e}); a restart after it cannot say how \
             long it was down"
        );
    }
}

/// A beat every [`BEAT`] while the daemon serves - and the stop, the moment it stops
/// serving.
fn heartbeat(store: Store, registry: Arc<Registry>) {
    let mut last = std::time::Instant::now();
    while !registry.is_closed() {
        std::thread::sleep(Duration::from_millis(500));
        if last.elapsed() >= BEAT {
            last = std::time::Instant::now();
            let _ = store.life_beat(registry.instance(), letibot_sessionlog::registry::now_ms());
        }
    }
    let said = store
        .life(registry.instance())
        .ok()
        .flatten()
        .is_some_and(|l| l.stopped_ms.is_some());
    if !said {
        let _ = store.life_stopped(registry.instance(), letibot_sessionlog::registry::now_ms());
    }
}

/// When the previous daemon stopped: a fact, an estimate, or not known at all.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Stopped {
    At {
        at_ms: u64,
        /// `None` for an orderly stop's own time; otherwise what the time was estimated from.
        estimated_from: Option<&'static str>,
    },
    /// No record says when - the daemon kept no life row. `seen_ms` is the latest moment one
    /// of its records was written (`0` for none): a lower bound, used only to close a monitor whose
    /// TTL ran out before it, never to state a down time.
    Unknown { seen_ms: u64 },
}

impl Stopped {
    /// The stop's time, when it is known (exactly or as an estimate).
    pub fn at_ms(&self) -> Option<u64> {
        match self {
            Stopped::At { at_ms, .. } => Some(*at_ms),
            Stopped::Unknown { .. } => None,
        }
    }

    /// The latest moment the previous daemon is known to have been alive - the stop when it is
    /// known, the last record otherwise.
    pub fn no_earlier_than_ms(&self) -> u64 {
        match self {
            Stopped::At { at_ms, .. } => *at_ms,
            Stopped::Unknown { seen_ms } => *seen_ms,
        }
    }

    /// Whether what it was running is restored - under `threshold` from the stop to
    /// `opened_ms`, the moment the session is being opened and not the daemon's return the harm
    /// the threshold prevents is a stale tree, and that is measured from the stop to the
    pub fn restores(&self, opened_ms: u64, threshold: Duration) -> bool {
        self.at_ms()
            .is_some_and(|at| Duration::from_millis(opened_ms.saturating_sub(at)) < threshold)
    }

    /// The stop of the daemon that went last, among several - the latest known stop, unless
    /// a daemon with no record was seen alive after it (then the last stop is unknown too).
    pub fn latest(stops: impl IntoIterator<Item = Stopped>) -> Stopped {
        let mut known: Option<Stopped> = None;
        let mut seen: Option<u64> = None;
        for s in stops {
            match s {
                Stopped::At { at_ms, .. } => {
                    if known
                        .as_ref()
                        .and_then(Stopped::at_ms)
                        .is_none_or(|k| at_ms > k)
                    {
                        known = Some(s);
                    }
                }
                Stopped::Unknown { seen_ms } => {
                    seen = Some(seen.map_or(seen_ms, |m| m.max(seen_ms)))
                }
            }
        }
        match (known, seen) {
            (Some(k), Some(seen_ms)) if seen_ms > k.no_earlier_than_ms() => {
                Stopped::Unknown { seen_ms }
            }
            (Some(k), _) => k,
            (None, seen) => Stopped::Unknown {
                seen_ms: seen.unwrap_or(0),
            },
        }
    }
}

/// The stop of `instance`, read from its life row; [`Stopped::Unknown`] when it has none
/// `seen_ms` being the latest write among its records.
pub fn stop_of(store: &Store, instance: &str, seen_ms: u64) -> Stopped {
    match store.life(instance).ok().flatten() {
        Some(l) => match l.stopped_ms {
            Some(at) => Stopped::At {
                at_ms: at,
                estimated_from: None,
            },
            None => Stopped::At {
                at_ms: l.beat_ms,
                estimated_from: Some("its last heartbeat (it did not stop in an orderly way)"),
            },
        },
        None => Stopped::Unknown { seen_ms },
    }
}

/// How stale another daemon's heartbeat may be before its records are a gone daemon's: two beats,
/// so one missed beat is not a death and a crashed daemon's rows are not held for long.
pub const ALIVE_WITHIN: Duration = Duration::from_secs(2 * BEAT.as_secs());

/// Whether the daemon that wrote `instance` is still running: no stop recorded, a heartbeat inside
/// [`ALIVE_WITHIN`], and - when the instance names it - a pid that is a live process. A store is
/// shared by every daemon on the box, so another instance's records are not a stop's.
pub fn is_running(store: &Store, instance: &str, now_ms: u64) -> bool {
    let Some(life) = store.life(instance).ok().flatten() else {
        return false;
    };
    if life.stopped_ms.is_some()
        || now_ms.saturating_sub(life.beat_ms) >= ALIVE_WITHIN.as_millis() as u64
    {
        return false;
    }
    match pid_of(instance) {
        // A pid that is gone, or is a zombie, means the record outlived the daemon whatever the
        // clock says - so a crash is not read as a daemon that is still working.
        Some(pid) => letibot_tools::exec::procs::read(pid).is_some_and(|p| p.state != 'Z'),
        None => true,
    }
}

/// The pid an instance was minted with (`d-<pid>-<nanos>-<n>`), when its name carries one.
fn pid_of(instance: &str) -> Option<u32> {
    instance.strip_prefix("d-")?.split('-').next()?.parse().ok()
}

/// What a restart did, which decides the notice's first line and the warning's code.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    /// Under the threshold, and at least one thing was brought back.
    Restored,
    /// Under the threshold, but nothing could be or needed to be brought back - only jobs, which
    /// are never re-run, or monitors that could not be re-armed.
    NothingRestorable,
    /// Over the threshold, or the down time is unknown: nothing was even tried.
    Reminded,
    /// There was nothing to try - no subagent, monitor or job was running at the stop. The
    /// sentence is [`nothing_running`]'s, and it is said for the clock alone.
    Nothing,
}

impl Outcome {
    /// The hub warning this outcome is raised as.
    pub fn code(self) -> &'static str {
        match self {
            Outcome::Restored => "restart_restored",
            Outcome::NothingRestorable | Outcome::Reminded => "restart_reminded",
            // Its own word, because it is its own sentence: a head that read this as
            // `restart_reminded` would be told "reminded" about a list that does not exist.
            Outcome::Nothing => "restart_nothing",
        }
    }
}

/// A duration as a person reads it: `3h12m`, `4m05s`, `12s`.
pub fn span(d: Duration) -> String {
    let s = d.as_secs();
    if s >= 3600 {
        format!("{}h{:02}m", s / 3600, (s % 3600) / 60)
    } else if s >= 60 {
        format!("{}m{:02}s", s / 60, s % 60)
    } else {
        format!("{s}s")
    }
}

/// A session opened this long after its daemon came back is told so - otherwise a session
/// nobody looked at for hours reads "the daemon was down for 5m" as the whole of the gap.
pub const OPENED_LATE_MS: u64 = 60_000;

/// The first line of every restart notice: how long the daemon was down (or that nobody
/// knows), against which threshold, and what that meant.
pub fn header(
    stop: &Stopped,
    back_ms: u64,
    opened_ms: u64,
    threshold: Duration,
    outcome: Outcome,
) -> String {
    // The empty restart is its own sentence, not this one with an empty list: there is no
    // threshold clause to make, and the one thing it has to say is when the daemon came back.
    if outcome == Outcome::Nothing {
        return nothing_running(stop, back_ms);
    }
    let (at_ms, estimated_from) = match stop {
        Stopped::At {
            at_ms,
            estimated_from,
        } => (*at_ms, *estimated_from),
        Stopped::Unknown { .. } => {
            return "[restart] The daemon restarted (stop time unknown). Nothing was restored \
                    automatically; this is what you were running when it stopped — bring back \
                    only what still matters:"
                .to_string();
        }
    };
    let down = Duration::from_millis(back_ms.saturating_sub(at_ms));
    // what happened leads, and the clock is one bracket - the sentence a reader needs is
    // the same whether the daemon can name its stop time or not. `~` is an inference from a
    // heartbeat rather than a recorded stop.
    let est = if estimated_from.is_some() { "~" } else { "" };
    match outcome {
        Outcome::Restored => format!(
            "[restart] The daemon restarted (down {est}{}). Restored:",
            span(down)
        ),
        Outcome::NothingRestorable => format!(
            "[restart] The daemon restarted (down {est}{}). Nothing could be restored; this is \
             what you were running:",
            span(down)
        ),
        // A late open is the one case whose cause is invisible without the threshold, so the
        // sentence names the window and the gap the session was opened over.
        Outcome::Reminded => format!(
            "[restart] The daemon restarted (down {est}{}). Nothing was restored automatically: a \
             session is restored only within {} of the stop, and this one was opened {} after it. \
             This is what you were running when it stopped — bring back only what still matters:",
            span(down),
            span(threshold),
            span(Duration::from_millis(opened_ms.saturating_sub(at_ms)))
        ),
        // Unreachable - the empty restart returned above - and written out rather than as an
        // `unreachable!` so that a later arm cannot make this function lie.
        Outcome::Nothing => nothing_running(stop, back_ms),
    }
}

/// A restart that had nothing to restore, said anyway: the down time, and that there was nothing to
/// bring back.
pub fn nothing_running(stop: &Stopped, back_ms: u64) -> String {
    format!(
        "[restart] The daemon restarted ({}). Nothing was running.",
        down_span(stop, back_ms)
    )
}

/// Whether `text` is [`wake_text`]'s quiet sentence alone: a restart that owed nothing and
/// asked for no turn. A layer's `say` or an owed clause makes it something else.
pub fn is_bare_restart(text: &str) -> bool {
    let Some(rest) = text.strip_prefix("[restart] The daemon restarted (") else {
        return false;
    };
    let Some((_, after)) = rest.split_once(')') else {
        return false;
    };
    let Some(tail) = after.strip_prefix(". Nothing was running.") else {
        return false;
    };
    tail.is_empty()
        || tail
            .strip_prefix(" The stop is older than the ")
            .is_some_and(|w| w.ends_with(" restore window.") && !w.contains(". "))
}

/// `down 1s`, `down ~1m05s`, `stop time unknown` - the bracket every restart sentence carries,
/// so the two doors cannot date one stop differently.
fn down_span(stop: &Stopped, back_ms: u64) -> String {
    match stop {
        Stopped::At {
            at_ms,
            estimated_from,
        } => format!(
            "down {}{}",
            if estimated_from.is_some() { "~" } else { "" },
            span(Duration::from_millis(back_ms.saturating_sub(*at_ms)))
        ),
        // Not "down 0s": nobody knows when it stopped, and a restart with nothing running is
        // exactly the one with no record to read it from - see the module docs.
        Stopped::Unknown { .. } => "stop time unknown".to_string(),
    }
}

/// Whether a session's rows stop mid-turn, read as a turn's own state rather than as its last row:
/// a turn is open from the row that starts it until the answer that ends it, and rows filed
/// between turns say nothing about it.
///
/// A prompt, a peer's line or a delivered room message starts a turn; an `Assistant` with no call ends it; anything the
/// model produced or was handed inside one leaves it open. A `Notice`, a `System` boundary and a
/// `User` row in this session's own voice change nothing, or every restart would wake a session
/// for work it had already done.
pub fn mid_turn(items: &[TranscriptItem]) -> bool {
    cut_off(items).is_some()
}

/// The turn a stop cut off: what it began with, and whose words those were. A restart notice that
/// only says "a turn was in flight" leaves the model to guess what was lost - and the operator to
/// find it in the scrollback.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cut {
    /// The opening row's words, one line, cut to [`CUT_WORDS`].
    pub said: String,
    /// The operator's own words (or a peer's), as against a row the harness wrote for itself.
    pub theirs: bool,
}

/// How much of a cut turn's opening row a sentence quotes.
pub const CUT_WORDS: usize = 160;

/// The turn the rows stop in, named by its opening row, `None` when no turn is open.
pub fn cut_off(items: &[TranscriptItem]) -> Option<Cut> {
    let began = open_turn_began(items)?;
    let at = items.get(began)?;
    let (said, theirs) = match at {
        TranscriptItem::User { parts, speaker } => (
            words_of(parts),
            matches!(speaker, Speaker::Operator | Speaker::Peer { .. }),
        ),
        TranscriptItem::Notice { text, .. } => (text.clone(), false),
        TranscriptItem::Assistant { text, .. } => (text.clone(), false),
        TranscriptItem::ToolResult { name, .. } => (format!("the {name} call"), false),
        TranscriptItem::Reasoning { text, .. } => (text.clone(), false),
        TranscriptItem::System { text, .. } => (text.clone(), false),
        TranscriptItem::Offer { title, .. } => (title.clone(), false),
        TranscriptItem::SegmentMark { label, .. } => (label.clone(), false),
    };
    Some(Cut {
        said: one_line(&said, CUT_WORDS),
        theirs,
    })
}

/// The text a `User` row carries: its words joined, and anything that is not text named as what it
/// was, since a cut turn that was a picture has no sentence to send again.
fn words_of(parts: &[letibot_transcript::UserPart]) -> String {
    let mut said: Vec<String> = Vec::new();
    for part in parts {
        match part {
            letibot_transcript::UserPart::Text { text } => said.push(text.clone()),
            letibot_transcript::UserPart::Image { .. } => said.push("(a picture)".to_string()),
            letibot_transcript::UserPart::Document { filename, .. } => {
                said.push(format!("(the document {filename})"))
            }
            letibot_transcript::UserPart::FileRef { path, .. } => {
                said.push(format!("(the file {path})"))
            }
        }
    }
    said.join(" ")
}

/// One line of at most `most` characters, on a character boundary, with an ellipsis when it was
/// cut: a notice is a sentence, and a prompt is a paragraph.
pub fn one_line(text: &str, most: usize) -> String {
    let flat = text.split_whitespace().collect::<Vec<_>>().join(" ");
    match flat.char_indices().nth(most) {
        Some((at, _)) => format!("{}…", &flat[..at]),
        None => flat,
    }
}

/// Where the turn the rows stop in BEGAN: the index of the row that opened it, `None` when no turn
/// is open. A restart that cut a turn off is measured from this row - the jobs live at that
/// interruption are what the session was running, and one that ended before the row is history.
pub fn open_turn_began(items: &[TranscriptItem]) -> Option<usize> {
    let mut open = false;
    let mut began = None;
    for (i, item) in items.iter().enumerate() {
        // Display-only rows never reach the model, so no reader of the turn can see them either.
        if display_only(item) {
            continue;
        }
        let was = open;
        open = match item {
            TranscriptItem::User { speaker, .. } => match speaker {
                Speaker::Operator | Speaker::Peer { .. } => true,
                // A park's notice re-opens the turn it was refused in; the Esc that ends the park
                // closes it. Every other harness row is said between turns.
                Speaker::Agent if a_parks_resume(item) => true,
                Speaker::Agent if ends_a_park(item) => false,
                // Stored only by the turn that reads it, so with nothing after it that turn was cut.
                Speaker::Agent if carries_a_message(item) => true,
                Speaker::Agent => open,
            },
            TranscriptItem::Assistant { tool_calls, .. } => !tool_calls.is_empty(),
            TranscriptItem::ToolResult { .. } | TranscriptItem::Reasoning { .. } => true,
            TranscriptItem::Notice { .. } | TranscriptItem::System { .. } => open,
            TranscriptItem::Offer { .. } | TranscriptItem::SegmentMark { .. } => open,
        };
        if open && !was {
            began = Some(i);
        }
    }
    open.then_some(began).flatten()
}

/// Whether a row hands the session a room message or a dm it answers for.
fn carries_a_message(item: &TranscriptItem) -> bool {
    let TranscriptItem::User { parts, .. } = item else {
        return false;
    };
    parts.iter().any(|p| {
        matches!(p, letibot_transcript::UserPart::Text { text }
            if letibot_room::chat::carries_an_addressed_message(text))
    })
}

/// Whether a row is the harness's own sentence ending the turn a park left parked - the operator's
/// Esc, which is a turn's end and not a row to read past.
fn ends_a_park(item: &TranscriptItem) -> bool {
    let TranscriptItem::User {
        speaker: Speaker::Agent,
        parts,
    } = item
    else {
        return false;
    };
    parts.iter().any(|p| {
        matches!(p, letibot_transcript::UserPart::Text { text }
            if text.starts_with(PARK_INTERRUPTED))
    })
}

/// How the harness's row ending a parked turn on Esc begins. Every other `[limit]` row re-opens
/// the parked turn.
pub const PARK_INTERRUPTED: &str = "[limit] the operator interrupted this turn";

/// How the harness's row ENDING a limit episode begins: the turn was parked on a refusal that named
/// no reset, and this says the provider took the work. Like the Esc, it is a row said after the
/// turn, not one that re-opens it - it is written once the answer has landed, and a row that read
/// as re-opening the turn would make a finished session look mid-turn to every reader of this.
pub const LIMIT_EPISODE_OVER: &str = "[limit] the usage limit that parked this turn is over:";

/// Whether a row is the harness's notice re-opening a parked turn, refused or not.
pub fn a_parks_resume(item: &TranscriptItem) -> bool {
    let TranscriptItem::User {
        speaker: Speaker::Agent,
        parts,
    } = item
    else {
        return false;
    };
    parts.iter().any(|p| {
        matches!(p, letibot_transcript::UserPart::Text { text }
            if text.starts_with("[limit] ")
                && !text.starts_with(PARK_INTERRUPTED)
                && !text.starts_with(LIMIT_EPISODE_OVER))
    })
}

/// A row the model never reads, filed by the harness for the operator. The one decision is
/// [`TranscriptItem::reaches_model`]; this name stays because it reads as the question callers
/// ask.
pub fn display_only(item: &TranscriptItem) -> bool {
    !item.reaches_model()
}

/// How many of a board's rows one sentence names before it counts the rest.
const NAMED_ROWS: usize = 3;

/// What one row's words are cut to in a sentence: a row is the model's own paragraph, and three of
/// them at full length is no longer a sentence.
const NAMED_CHARS: usize = 80;

/// The rows a restart turn is about, by their own words - what the model wrote on the board, so the
/// sentence says *finish the migration* rather than *2 rows*.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Rows {
    /// The first [`NAMED_ROWS`] of them, each cut to [`NAMED_CHARS`].
    pub named: Vec<String>,
    /// How many there are - longer than `named` when the board holds more than it names.
    pub total: usize,
}

impl Rows {
    /// `contents` as one sentence can hold them.
    pub fn of<'a>(contents: impl Iterator<Item = &'a str>) -> Rows {
        let mut named: Vec<String> = Vec::new();
        let mut total = 0;
        for content in contents {
            total += 1;
            if named.len() < NAMED_ROWS {
                named.push(cut(content));
            }
        }
        Rows { named, total }
    }

    /// Whether the board holds none of them - half of what decides the door.
    pub fn is_empty(&self) -> bool {
        self.total == 0
    }

    /// `finish the migration and report; then update the notes`, and past the cap `, and 2 more`.
    fn said(&self) -> String {
        let mut said = self.named.join("; ");
        let rest = self.total.saturating_sub(self.named.len());
        if rest > 0 {
            said.push_str(&format!(", and {rest} more"));
        }
        said
    }
}

/// One row's words as a clause: its first line, cut at [`NAMED_CHARS`] on a character boundary -
/// a row's markdown does not belong in the middle of a sentence.
fn cut(content: &str) -> String {
    let line = content.lines().next().unwrap_or("").trim();
    match line.char_indices().nth(NAMED_CHARS) {
        Some((at, _)) => format!("{}…", line[..at].trim_end()),
        None => line.to_string(),
    }
}

/// What a session still owes when its daemon comes back - the reason an empty restart is a TURN
/// and not a row. Every arm is a fact in the store or on the board. None of them is prose.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Owed {
    /// The turn that was in flight when the rows stopped, with the words it began with -
    /// [`cut_off`]. `None` for a session between turns: a notice filed after a finished turn is
    /// not one.
    pub mid_turn: Option<Cut>,
    /// Settlements this daemon wrote and nobody has been told about - a child that answered
    /// or a job that ended, into a session nobody was holding
    /// (`Harness::deliver_settlements_left_undelivered`).
    pub settlements: usize,
    /// Rows whose condition the world now meets - the board says the work is due
    /// (`Harness::due_todo_rows`).
    pub due: Rows,
    /// Rows still owed - the plan the model wrote, `Pending` or `InProgress`. A row the
    /// operator postponed or struck off is not owed, and a completed one is not either.
    pub plan: Rows,
    /// The session's last message promised to carry on after a restart ([`promises_a_restart`]).
    /// Being merely ACTIVE before the stop is not this and is not owed: the model was owed
    /// nothing, and a turn spent finding that out is a generation nobody asked for.
    pub promise: bool,
    /// The last turn's final answer announced work and nothing ran after it - the same check
    /// and per-model switch as the turn-end nudge.
    pub announced: Option<String>,
}

impl Owed {
    /// Whether there is anything at all - the one question the door is chosen on.
    pub fn any(&self) -> bool {
        self.mid_turn.is_some()
            || self.promise
            || self.announced.is_some()
            || self.settlements > 0
            || !self.due.is_empty()
            || !self.plan.is_empty()
    }

    /// Why this restart is a turn, as the sentence says it - every arm that holds, in the
    /// model's own reading order: the turn it was in, then what the daemon could not deliver
    /// then what the board says, named by its own words.
    pub fn clause(&self) -> String {
        fn rows(n: usize, one: &str, many: &str) -> String {
            match n {
                1 => format!("1 {one}"),
                n => format!("{n} {many}"),
            }
        }
        let mut parts: Vec<String> = Vec::new();
        if self.mid_turn.is_some() {
            // The cut's own words are a SENTENCE of their own (`nothing_running_but`): the arms
            // here are fixed words a head reads by prefix, and a prompt is not.
            parts.push("a turn was in flight when the rows stopped".into());
        }
        if let Some(said) = &self.announced {
            parts.push(format!(
                "your last turn ended saying \"{said}\" and ran nothing after it"
            ));
        }
        if self.settlements > 0 {
            parts.push(rows(
                self.settlements,
                "a settlement nobody has been told about",
                "settlements nobody has been told about",
            ));
        }
        if !self.due.is_empty() {
            parts.push(format!(
                "{}: {}",
                rows(
                    self.due.total,
                    "a todo row whose condition is met",
                    "todo rows whose condition is met"
                ),
                self.due.said()
            ));
        }
        if !self.plan.is_empty() {
            parts.push(format!(
                "{}: {}",
                rows(
                    self.plan.total,
                    "a todo row still owed",
                    "todo rows still owed"
                ),
                self.plan.said()
            ));
        }
        parts.join(", ")
    }
}

/// The quiet end of a restart turn, said in the sentence so the model need not work out that
/// answering nothing is allowed. An empty reply records an `Assistant` row that renders no lines
/// and leaves the session idle.
pub const QUIET_END: &str = "If there is nothing left to do after all, answer with an empty reply \
     — no words at all — and this session goes idle.";

/// A restart with nothing running that still owes work - the clock of [`nothing_running`], with what
/// it owes named and one instruction after it, so the model knows why it was woken and does not
/// spend its thinking deciding to say nothing.
pub fn nothing_running_but(stop: &Stopped, back_ms: u64, owed: &Owed) -> String {
    let clock = format!(
        "[restart] The daemon restarted ({}).",
        down_span(stop, back_ms)
    );
    let work = owed.clause();
    if work.is_empty() {
        // Nothing recorded: the promise is the whole reason, and it is the one thing to do.
        return format!(
            "{clock} Nothing was running. This turn is what you told the operator you would do \
             once they restarted; a restart is not the answer to a question you asked, so an open \
             one stays open. Do that one thing now, and report it. {QUIET_END}"
        );
    }
    let promise = if owed.promise {
        ", including what you told the operator you would do once they restarted,"
    } else {
        ""
    };
    // The turn a stop cut off is the one thing here that is NOT on the board, so it says how to
    // get it back: the operator's words are theirs to send again, and a row the harness wrote is
    // work that this turn is already for.
    let cut = match &owed.mid_turn {
        Some(cut) if cut.theirs => format!(
            " The turn that was cut off began with the operator's words \"{}\" - nothing of it \
             carried over, so send it again if it is still wanted.",
            cut.said
        ),
        _ => String::new(),
    };
    format!(
        "{clock} Nothing was running. This session owes work — {work}.{cut} Carry on with that \
         work now{promise} and report it. {QUIET_END}"
    )
}

/// The restart's own sentence, with a `lifecycle_restart` layer's `say` where one answered. A layer
/// can reword what a restart means but cannot cancel the wake or the instruction the sentence ends
/// with. Only a sentence: rows, monitors and room messages belong to `open`, `reseat` and `close`.
pub fn wake_text(
    host: Option<&crate::plugins::PluginHost>,
    hub: &std::sync::Arc<letibot_sessionlog::hub::Hub>,
    session: &str,
    stop: &Stopped,
    back_ms: u64,
    owed: &Owed,
    restore_within: std::time::Duration,
) -> String {
    let mut text = match owed.any() {
        true => nothing_running_but(stop, back_ms, owed),
        false => {
            let now = letibot_sessionlog::event::now_ms();
            let mut text = header(stop, back_ms, now, restore_within, Outcome::Nothing);
            if stop.at_ms().is_some() && !stop.restores(now, restore_within) {
                text.push_str(&format!(
                    " The stop is older than the {} restore window.",
                    span(restore_within)
                ));
            }
            text
        }
    };
    let Some(host) = host else {
        return text;
    };
    let input = letibot_plugin::lifecycle::Input {
        v: letibot_plugin::V,
        event: "restart".into(),
        session: session.into(),
        stale: Default::default(),
        rows: Vec::new(),
        now_ms: Some(letibot_sessionlog::event::now_ms()),
    };
    let Ok(input) = serde_json::to_value(&input) else {
        return text;
    };
    for (verb, args) in host.lifecycle(hub, "restart", &input).acts {
        if verb != "say" {
            continue;
        }
        let said = args
            .get("text")
            .and_then(|t| t.as_str())
            .unwrap_or("")
            .trim();
        if !said.is_empty() {
            // Before the release's own words, never instead of them: what owed a turn is this
            // session's fact, and a layer's sentence is what it wants said about it.
            text = format!("{said} {text}");
        }
    }
    text
}

/// What a model says when it has put work off until the operator restarts something. A last
/// message that reads like one of these is waiting on this restart, whatever its age.
pub const RESTART_PROMISES: &[&str] = &[
    "after you restart I will verify the fix",
    "once the daemon is back I will check it",
    "when you restart letibot I'll continue from here",
    "ping me after the rebuild and the restart",
    "after the restart I will run the tests again",
    "restart the daemon and tell me, then I will confirm",
    "I will pick this up when letibot is back up",
    "waiting for you to restart before I carry on",
];

/// The score a sentence has to reach against a probe. Lexical-only scores on the fixture sit
/// 0.48 and up for promises and 0.25 and below for unrelated text; the floor is between, nearer
/// the promises so a stray mention of "restart" does not wake a session.
pub const PROMISE_FLOOR: f64 = 0.4;

/// Words a sentence must hold to be about a restart before it is scored. A tier's cosine is
/// meaning in general, so the words decide what is a candidate and the score only ranks it.
const RESTART_WORDS: &[&str] = &["restart", "rebuil", "relaunch", "reboot"];
const BACK_PHRASES: &[&str] = &[
    "back up",
    "is back",
    "are back",
    "comes back",
    "come back",
    "be back",
];

fn about_a_restart(sentence: &str) -> bool {
    let lower = sentence.to_lowercase();
    let words: Vec<&str> = lower
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .collect();
    let joined = words.join(" ");
    words
        .iter()
        .any(|w| RESTART_WORDS.iter().any(|r| w.starts_with(r)))
        || BACK_PHRASES.iter().any(|p| joined.contains(p))
}

/// `text` cut into sentences, each with whether it ends on a question mark. A `?` inside a word
/// or a URL does not end one.
fn sentences(text: &str) -> Vec<(&str, bool)> {
    let mut out = Vec::new();
    let mut start = 0;
    let mut chars = text.char_indices().peekable();
    while let Some((at, c)) = chars.next() {
        let next_is_space = chars.peek().is_none_or(|(_, n)| n.is_whitespace());
        let ends = match c {
            '\n' => true,
            '.' | '!' | '?' => next_is_space,
            _ => false,
        };
        if ends {
            out.push((text[start..at].trim(), c == '?'));
            start = at + c.len_utf8();
        }
    }
    out.push((text[start..].trim(), false));
    out.retain(|(s, _)| !s.is_empty());
    out
}

/// Whether `text` reads as waiting on a restart: its best sentence about a restart against
/// [`RESTART_PROMISES`], with the box's second tier when it has one. A message that asks the
/// operator something waits on their answer, which a restart is not.
pub fn promises_a_restart(text: &str, tier: Option<&letibot_embeddings::Tier>) -> bool {
    use letibot_tools::similarity::Corpus;
    let sentences = sentences(text);
    if sentences.iter().any(|(_, asked)| *asked) {
        return false;
    }
    let candidates: Vec<&str> = sentences
        .iter()
        .map(|(s, _)| *s)
        .filter(|s| about_a_restart(s))
        .collect();
    if candidates.is_empty() {
        return false;
    }
    let probes: Vec<(PathBuf, String)> = RESTART_PROMISES
        .iter()
        .enumerate()
        .map(|(i, p)| (PathBuf::from(format!("probe-{i}")), (*p).to_string()))
        .collect();
    let corpus = Corpus::of_texts(&probes);
    let _ = corpus.fill(tier);
    candidates.iter().any(|s| {
        corpus
            .best_with(s, tier)
            .is_some_and(|(_, score)| score >= PROMISE_FLOOR)
    })
}

/// The call that declares a monitor again, as the model would write it.
pub fn monitor_call(m: &StoredMonitor) -> String {
    format!("`monitor {}`", m.args_json)
}

/// A monitor re-armed under the threshold, as the model is told.
pub fn monitor_rearmed_line(m: &StoredMonitor) -> String {
    format!(
        "- monitor `{}` was re-armed with the call that declared it ({}); its TTL starts again \
         from now.",
        m.name,
        monitor_call(m)
    )
}

/// A monitor whose re-arming was refused (`why`), as the model is told.
pub fn monitor_not_rearmed_line(m: &StoredMonitor, why: &str) -> String {
    format!(
        "- monitor `{}` could NOT be re-armed — {why}. It was declared with {}; what it watched \
         may be gone.",
        m.name,
        monitor_call(m)
    )
}

/// The named scope a monitor was owned by, when it was - not `turn`, not `session`, not left to
/// the default. Such a scope is something the model set up, and only the stopped daemon knew what
/// it was for or whether anything in it still runs.
pub fn named_owner(m: &StoredMonitor) -> Option<String> {
    let v: serde_json::Value = serde_json::from_str(&m.args_json).ok()?;
    let owner = v.get("owner")?.as_str()?.trim();
    (!owner.is_empty() && owner != "turn" && owner != "session").then(|| owner.to_string())
}

/// A monitor owned by a named scope, as the model is told - never re-armed on its own, because
/// nobody knows whether it is still relevant.
pub fn monitor_scoped_line(m: &StoredMonitor, scope: &str) -> String {
    format!(
        "- monitor `{}` was owned by the scope `{scope}`, which the stopped daemon held — it was \
         NOT re-armed: what that scope was set up for, and whether anything in it still runs, is \
         yours to check (`job_list`). If it still matters, re-arm it with {}, naming an owner \
         that exists now or leaving `owner` out for this session.",
        m.name,
        monitor_call(m)
    )
}

/// A monitor over the threshold, as the model is told.
pub fn monitor_reminded_line(m: &StoredMonitor) -> String {
    format!(
        "- monitor `{}` was watching; re-arm it with {} if it still matters.",
        m.name,
        monitor_call(m)
    )
}

/// The notice the model gets: the header, a line per thing that was running, and - when
/// nothing was brought back - the one sentence of what to do about it.
pub fn notice(header: &str, lines: &[String], outcome: Outcome) -> String {
    // One sentence, and nothing after it: there is no list, and the closing "nothing above is
    // running now" would be a sentence about a list that is not there.
    if outcome == Outcome::Nothing {
        return header.to_string();
    }
    let mut text = header.to_string();
    if !lines.is_empty() {
        text.push('\n');
        text.push_str(&lines.join("\n"));
    }
    // a restored restart still leaves every background job dead - its process was the
    // old daemon's - so a job line means the closing is owed whatever the outcome says.
    let any_job = lines.iter().any(|l| l.starts_with("- job "));
    if outcome != Outcome::Restored || any_job {
        text.push_str(
            "\nNothing above is running now. Bring back only what still matters: \
             `task_resume` for a subagent, `monitor` for a watch, `bash` for a job.",
        );
    }
    text
}

/// The hub warning's detail - the notice's first line and one line per thing ([`said`]).
/// The TUI's `restart_card` reads it as one line.
pub fn warning_detail(notice: &str, said: &[String]) -> String {
    let head = notice.lines().next().unwrap_or("");
    // A restart with nothing in it is one line - no trailing newline, because there is no
    // second line to end.
    if said.is_empty() {
        return head.to_string();
    }
    format!(
        "{head}\n{}",
        said.iter()
            .map(|l| format!("  - {l}"))
            .collect::<Vec<_>>()
            .join("\n")
    )
}

/// What the operator's warning says of each thing - one line each, the daemon's log too.
pub mod said {
    pub fn resumed(name: &str) -> String {
        format!("subagent {name}: resumed")
    }

    pub fn delivering(name: &str) -> String {
        format!("subagent {name}: had finished, its result not yet delivered — delivering it")
    }

    pub fn not_resumed(name: &str, why: &str) -> String {
        format!("subagent {name}: NOT resumed — {why}")
    }

    pub fn subagent_reminded(name: &str) -> String {
        format!("subagent {name}: reminded, not resumed")
    }

    pub fn rearmed(name: &str) -> String {
        format!("monitor `{name}`: re-armed")
    }

    pub fn not_rearmed(name: &str, why: &str) -> String {
        format!("monitor `{name}`: NOT re-armed — {why}")
    }

    pub fn monitor_reminded(name: &str) -> String {
        format!("monitor `{name}`: reminded, not re-armed")
    }

    pub fn monitor_scoped(name: &str, scope: &str) -> String {
        format!("monitor `{name}`: not re-armed — owned by the scope `{scope}`; the model is told")
    }

    pub fn job_reattached(handle: &str) -> String {
        format!("job `{handle}`: still running, reattached")
    }

    pub fn job_ended_detached(handle: &str) -> String {
        format!("job `{handle}`: ended while detached, its result delivered")
    }

    pub fn job_lost(handle: &str) -> String {
        format!("job `{handle}`: lost, nothing proves what became of it")
    }

    pub fn job_settled(handle: &str) -> String {
        format!("job `{handle}`: had ended, its result not yet delivered — said now")
    }

    pub fn jobs_backlog(n: usize) -> String {
        format!("{n} older job result(s) never delivered: listed once as a record")
    }

    pub fn job(handle: &str, waiting: usize) -> String {
        if waiting == 0 {
            format!("job `{handle}`: reminded (not re-run)")
        } else {
            format!("job `{handle}`: reminded (not re-run), {waiting} waiting row(s) released")
        }
    }
}

/// What a job row reads when the old daemon's orderly stop ended it - `Registry::close` runs
/// every session's `end_running("the daemon stopping")` before the process exits. Such a job was
/// running at the stop as surely as one a crash left `running`, and is reminded the same way.
pub const STOPPED_WITH_THE_DAEMON: &str = "killed by the daemon stopping";

/// One background job that was running at the stop, as the model is reminded of it.
/// `ran_ms` is how long it had run when the daemon stopped. `waiting` is the open rows that
/// waited on it - named, with what happened to their wait.
pub fn job_line(
    job: &JobRecord,
    slug: Option<&str>,
    cwd: Option<&str>,
    ran_ms: Option<u64>,
    waiting: &[String],
    spill: Option<&std::path::Path>,
) -> String {
    let mut about: Vec<String> = Vec::new();
    if let Some(s) = slug {
        about.push(format!("slug `{s}`"));
    }
    if let Some(ms) = ran_ms {
        about.push(format!(
            "had run {} when the daemon stopped",
            span(Duration::from_millis(ms))
        ));
    }
    let mut line = format!("- job `{}`", job.handle);
    if !about.is_empty() {
        line.push_str(&format!(" ({})", about.join(", ")));
    }
    // One sentence of why, and the command said once - in the call that runs it again.
    if job.state == STOPPED_WITH_THE_DAEMON {
        // The orderly stop ended it: there is nothing left running to look for.
        line.push_str(
            ": ENDED by the old daemon's orderly stop, unfinished, and NOT run again — its \
             process was the old daemon's.",
        );
    } else {
        line.push_str(
            ": NOT run again — its process was the old daemon's, and a crash may have left it \
             running (check with `pkill` pattern=\"<a fragment of its command>\" \
             action=\"list\", which kills nothing).",
        );
    }
    // Where its output went, read out of the command as well: an older record's `redirect` may
    // be empty for a running row.
    let files = output_files(job, spill);
    if files.is_empty() {
        line.push_str(" Its output was in the old daemon's memory and is gone.");
    } else {
        let named = files
            .iter()
            .map(|f| format!("`{f}`"))
            .collect::<Vec<_>>()
            .join(", ");
        let survives = if files.len() == 1 {
            "survives — read that"
        } else {
            "survive — read those"
        };
        line.push_str(&format!(" Its output went to {named}, which {survives}."));
    }
    if job.command.is_empty() {
        line.push_str(" Its command was not recorded.");
    } else {
        let mut call = serde_json::json!({"command": job.command, "background": true});
        if let Some(cwd) = cwd {
            call["cwd"] = serde_json::Value::String(cwd.to_string());
        }
        if let Some(s) = slug {
            call["slug"] = serde_json::Value::String(s.to_string());
        }
        line.push_str(&format!(" To run it again: `bash {call}`."));
    }
    if !waiting.is_empty() {
        line.push_str(&format!(
            "\n  Rows that waited on it: {}. Their wait is RELEASED — a job this daemon never ran \
             reads as ended, so they are no longer blocked on it; if they still need its result, \
             run it again and set `wait_on` on the row to the new handle with `todo_write`.",
            waiting.join("; ")
        ));
    }
    line
}

/// Where a job's output can still be read: the redirect its command names, and - when neither
/// names one - the spill file the session's own host wrote, `<scratch>/job-<handle>.out`. The file
/// is checked, not assumed: a notice may say an output is gone only when nothing holds it.
pub fn output_files(job: &JobRecord, spill: Option<&std::path::Path>) -> Vec<String> {
    let mut files: Vec<String> = job.redirect.iter().cloned().collect();
    for f in letibot_tools::builtins::output_redirect_paths(&job.command) {
        if !files.contains(&f) {
            files.push(f);
        }
    }
    if files.is_empty()
        && let Some(dir) = spill
    {
        // `HostProcesses::spill_output` names it `job-<id>.out` in the session's scratch
        // directory, and `exec::detach` puts `.raw` and `.status` beside a detached job's.
        for suffix in ["out", "raw"] {
            let path = dir.join(format!("job-{}.{suffix}", job.handle));
            if path.is_file() {
                files.push(path.display().to_string());
                break;
            }
        }
    }
    files
}

/// What [`backlog_jobs_line`] opens with, and what [`backlog_only`] reads back.
pub const BACKLOG_ROW: &str = "- job results never delivered, ";

/// Ended jobs the session ran a whole turn past without being told, said as one row: a record
/// of what happened, not news to act on. Each entry names how it ended, how long ago, and where
/// its output is.
pub fn backlog_jobs_line(
    jobs: &[(&JobRecord, u64)],
    now_ms: u64,
    spill: Option<&std::path::Path>,
) -> String {
    let mut line = format!(
        "{BACKLOG_ROW}{} of them. Each ended before your last finished turn, \
         so this is a record, not news - act on one only if it still matters:",
        jobs.len()
    );
    for (job, ended_ms) in jobs {
        let ago = span(Duration::from_millis(now_ms.saturating_sub(*ended_ms)));
        let files = output_files(job, spill);
        let output = if files.is_empty() {
            "output gone with the old daemon".to_string()
        } else {
            let named: Vec<String> = files.iter().map(|f| format!("`{f}`")).collect();
            format!("output: read {}", named.join(", "))
        };
        line.push_str(&format!(
            "\n  - `{}` {}, ended {ago} ago, {output}",
            job.handle, job.state
        ));
    }
    line
}

/// Whether a restart report's ONLY news is the record of endings older than the last finished
/// turn: that one row, nothing restored, nothing owed. Such a report is filed as a transcript row
/// the model reads at its next real turn, and is not the opening line of a turn of its own - on
/// a long session that turn is a whole prefill spent saying no action is needed.
pub fn nothing_to_act_on(
    lines: &[String],
    kept_block: bool,
    restored_any: bool,
    owed: bool,
) -> bool {
    !kept_block && !restored_any && !owed && lines.len() == 1 && lines[0].starts_with(BACKLOG_ROW)
}

/// Whether a job's recorded end is the RESTART's doing: the daemon's own stop, or a scope the stop
/// ended under it (`end_scope` writes `killed by the <kind> scope ending`). A job that ended on its
/// own says `exited N`, `signalled N` or `gone …`, never one of these - and saying "it had ended
/// before the stop" about it is a lie the model would act on.
pub fn stopped_by_the_restart(state: &str) -> bool {
    state
        .strip_prefix("killed by ")
        .is_some_and(|by| by == crate::kept_jobs::BY_THE_STOP || by.ends_with(" scope ending"))
}

/// One background job that was running at the stop and whose end never reached the model - held
/// under while a turn ran, or queued, when the daemon went down. The row's own record is all that is
/// left. A job the restart itself killed says so; only one that ended on its own says it had ended.
pub fn settled_job_line(
    job: &JobRecord,
    slug: Option<&str>,
    spill: Option<&std::path::Path>,
) -> String {
    let mut line = format!("- job `{}`", job.handle);
    if let Some(s) = slug {
        line.push_str(&format!(" (slug `{s}`)"));
    }
    if stopped_by_the_restart(&job.state) {
        line.push_str(&format!(
            " was STOPPED BY this restart — {} — so its work is unfinished, {} byte(s) of output, \
             after {} — and its result never reached you.",
            job.state,
            job.produced,
            span(Duration::from_millis(job.elapsed_ms))
        ));
    } else {
        line.push_str(&format!(
            " had ENDED before the stop — {}, {} byte(s) of output, after {} — and its result never \
             reached you.",
            job.state,
            job.produced,
            span(Duration::from_millis(job.elapsed_ms))
        ));
    }
    let files = output_files(job, spill);
    if files.is_empty() {
        line.push_str(" Its output was in the old daemon's memory and is gone.");
    } else {
        let named = files
            .iter()
            .map(|f| format!("`{f}`"))
            .collect::<Vec<_>>()
            .join(", ");
        line.push_str(&format!(" Its output went to {named} — read that."));
    }
    if !job.command.is_empty() {
        line.push_str(&format!(" It ran: `{}`.", job.command));
    }
    line
}

/// The open rows of a board that wait on `handle` (or its slug) - by `when: job` or by a
/// `wait_on` edge - as the reminder names them.
pub fn rows_waiting_on(rows: &[TodoItem], handle: &str, slug: Option<&str>) -> Vec<String> {
    let names = |h: &str| h == handle || slug.is_some_and(|s| s == h);
    rows.iter()
        .filter(|r| matches!(r.status, TodoStatus::Pending | TodoStatus::InProgress))
        .filter(|r| {
            matches!(&r.when, Some(TodoCondition::Job { handle }) if names(handle))
                || r.needs
                    .iter()
                    .any(|n| matches!(n, TodoNeed::Job { handle } if names(handle)))
        })
        .map(|r| format!("`{}`", r.content))
        .collect()
}

/// Wire the store to the monitors' ENDINGS: a watch that is over - it fired,
/// broke, expired, was retired, or lost its owner - leaves the restore set the moment it stops
/// watching, so a restart cannot re-arm it. A continuous monitor that re-armed is still live in
/// the table and keeps its row.
///
/// The daemon's half of [`letibot_tools::exec::monitor::Monitors::set_settle_sink`]: the tools
/// crate has no store, and this is where the session's store is known.
pub fn record_monitor_ends(
    monitors: &std::sync::Arc<letibot_tools::exec::monitor::Monitors>,
    at: Option<crate::config::StoreAt>,
    session_id: &str,
) {
    let Some(at) = at else {
        return;
    };
    let weak = std::sync::Arc::downgrade(monitors);
    let sid = session_id.to_string();
    monitors.set_settle_sink(std::sync::Arc::new(
        move |f: &letibot_tools::exec::monitor::Firing| {
            // Still watching: a continuous monitor that re-armed. Its row stays.
            if weak.upgrade().is_some_and(|m| m.get(&f.name).is_some()) {
                return;
            }
            if let Ok(store) = at.open_existing() {
                let _ = store.end_monitor(&sid, &f.name);
            }
        },
    ));
}

/// A monitor declaration as the harness records it - the `monitor` tool, wrapped so a
/// successful declaration is written down with its own arguments, a renewal moves its TTL, and a
/// retirement closes it. Everything else is the tool's own.
pub struct RecordingMonitor {
    pub inner: letibot_tools::builtins::monitor::Monitor,
    pub at: Option<crate::config::StoreAt>,
    pub session_id: String,
    pub instance: String,
}

impl letibot_tools::Tool for RecordingMonitor {
    fn schema(&self) -> letibot_tools::schema::ToolSchema {
        self.inner.schema()
    }

    fn access_for(&self, args: &serde_json::Value) -> Option<letibot_tools::schema::Access> {
        self.inner.access_for(args)
    }

    fn invoke(
        &self,
        ctx: &mut letibot_tools::runtime::InvokeCtx<'_>,
        args: &serde_json::Value,
    ) -> letibot_tools::runtime::Invocation {
        let out = self.inner.invoke(ctx, args);
        if out.outcome != letibot_transcript::ToolOutcome::Ok {
            return out;
        }
        let (Some(at), Some(name)) = (&self.at, args.get("name").and_then(|v| v.as_str())) else {
            return out;
        };
        let action = args
            .get("action")
            .and_then(|v| v.as_str())
            .unwrap_or("watch");
        let wrote = at.open_existing().and_then(|s| match action {
            "retire" => s.end_monitor(&self.session_id, name),
            "renew" => {
                let ttl = ttl_of(args);
                let known = s
                    .monitors_of(&self.session_id)?
                    .into_iter()
                    .find(|m| m.name == name);
                match known {
                    Some(m) => {
                        let mut a: serde_json::Value =
                            serde_json::from_str(&m.args_json).unwrap_or_default();
                        a["ttl_ms"] = serde_json::json!(ttl);
                        s.put_monitor(&self.session_id, name, &a.to_string(), &self.instance, ttl)
                    }
                    None => Ok(()),
                }
            }
            _ => s.put_monitor(
                &self.session_id,
                name,
                &args.to_string(),
                &self.instance,
                ttl_of(args),
            ),
        });
        if let Err(e) = wrote {
            eprintln!(
                "  {} · monitor `{name}` was not recorded ({e}); a restart will not re-arm it",
                self.session_id
            );
        }
        out
    }
}

fn ttl_of(args: &serde_json::Value) -> u64 {
    // A GitHub watch's default is a day, not a monitor's five minutes - recorded as five, a
    // restart would close a live watch as one that had already run out.
    let default = if args.get("github").is_some() {
        letibot_tools::exec::github::GITHUB_DEFAULT_TTL
    } else {
        letibot_tools::exec::monitor::DEFAULT_TTL
    };
    args.get("ttl_ms")
        .and_then(|v| v.as_u64())
        .unwrap_or(default.as_millis() as u64)
}

#[cfg(test)]
mod tests {
    /// A report whose only content is the backlog row is a record, not work: it is filed as a row
    /// and starts no turn, which would spend a whole prefill saying nothing.
    #[test]
    fn a_report_of_nothing_but_old_job_results_is_nothing_to_act_on() {
        let backlog = format!("{}2 of them. …", super::BACKLOG_ROW);
        assert!(super::nothing_to_act_on(
            std::slice::from_ref(&backlog),
            false,
            false,
            false
        ));
        // Anything else in the report, or owed, is a turn's own business.
        assert!(!super::nothing_to_act_on(
            std::slice::from_ref(&backlog),
            false,
            false,
            true
        ));
        assert!(!super::nothing_to_act_on(
            std::slice::from_ref(&backlog),
            false,
            true,
            false
        ));
        assert!(!super::nothing_to_act_on(
            std::slice::from_ref(&backlog),
            true,
            false,
            false
        ));
        assert!(!super::nothing_to_act_on(
            &[backlog.clone(), "- monitor `build` is not running".into()],
            false,
            false,
            false
        ));
        // A report with no line at all is the quiet path's, not this one's.
        assert!(!super::nothing_to_act_on(&[], false, false, false));
        // And a row that is not the backlog row - a settlement the model has to act on.
        assert!(!super::nothing_to_act_on(
            &["- `j7` exited 0, ended 3min ago".into()],
            false,
            false,
            false
        ));
    }

    #[test]
    fn restart_promises_match_and_other_text_does_not() {
        use super::promises_a_restart;
        for t in [
            "After you restart the daemon I'll verify the migration landed.",
            "Fixed it. Once the daemon is back, ping me and I will rerun the suite",
        ] {
            assert!(promises_a_restart(t, None), "{t}");
        }
        for t in [
            "I fixed the parser bug and added tests for the lexer.",
            "The restart of the cache is not needed here",
            "Done. The branch is merged and the todo list is clear.",
        ] {
            assert!(!promises_a_restart(t, None), "{t}");
        }
    }

    /// The last words of sessions woken by mistake, and plain reports like them. A question waits
    /// on the operator's answer, and a report names no restart.
    const NOT_PROMISES: &[&str] = &[
        "It works now — saved as emacs-macos-input-loss-after-sleep.md, with the SIGUSR2 recovery \
         and the warning that a normal idle spindump does not imply a Lisp loop or large buffer list.",
        "Can you paste the error you saw, or tell me which provider it was? The \
         model_endpoint_retry warnings we built would have named the provider and the attempt \
         count if the daemon was running when it happened.",
        "Landed and pushed: the parser fix is on main and the gate is green.",
        "Both fixed and verified on the box, and the todo list is clear.",
        "After you restart the daemon, does the head still show the old title?",
    ];

    /// A tier that calls every sentence alike, as a tier whose cosines sit high does.
    fn a_tier_that_finds_everything_alike(tag: &str) -> letibot_embeddings::Tier {
        let data =
            std::env::temp_dir().join(format!("restart-promise-{tag}-{}", std::process::id()));
        letibot_embeddings::testing::planted(
            &data,
            &[&[
                "i", "you", "it", "the", "me", "and", "daemon", "fixed", "works", "landed",
            ]],
        )
    }

    #[test]
    fn reports_and_questions_are_not_restart_promises() {
        use super::promises_a_restart;
        let tier = a_tier_that_finds_everything_alike("reports");
        for t in NOT_PROMISES {
            assert!(!promises_a_restart(t, None), "lexical: {t}");
            assert!(!promises_a_restart(t, Some(&tier)), "with a tier: {t}");
        }
    }

    /// The tier alone would have woken them: without the restart words every report crosses the
    /// floor, so the words are what holds.
    #[test]
    fn the_tier_alone_crosses_the_floor_on_a_report() {
        use letibot_tools::similarity::Corpus;
        let tier = a_tier_that_finds_everything_alike("floor");
        let probes: Vec<(PathBuf, String)> = super::RESTART_PROMISES
            .iter()
            .map(|p| (PathBuf::from(*p), (*p).to_string()))
            .collect();
        let corpus = Corpus::of_texts(&probes);
        corpus.fill(Some(&tier)).expect("the planted tier fills");
        let report = "Both fixed and verified on the box, and the todo list is clear";
        let (_, score) = corpus.best_with(report, Some(&tier)).expect("a score");
        assert!(score >= super::PROMISE_FLOOR, "{score:.3}");
    }

    #[test]
    fn every_probe_is_a_promise_with_and_without_a_tier() {
        use super::{RESTART_PROMISES, promises_a_restart};
        let tier = a_tier_that_finds_everything_alike("probes");
        for p in RESTART_PROMISES {
            assert!(promises_a_restart(p, None), "lexical: {p}");
            assert!(promises_a_restart(p, Some(&tier)), "with a tier: {p}");
        }
    }

    /// A park's resume notice re-opens the turn before it; the Esc that ends a park closes it.
    #[test]
    fn a_parks_resume_notice_is_read_past_and_its_interrupt_is_not() {
        use letibot_transcript::{Speaker, TranscriptItem, UserPart};
        let said = |text: &str| TranscriptItem::User {
            speaker: Speaker::Agent,
            parts: vec![UserPart::Text { text: text.into() }],
        };
        let prompt = TranscriptItem::User {
            speaker: Speaker::Operator,
            parts: vec![UserPart::Text {
                text: "say hello".into(),
            }],
        };
        let resume = said("[limit] glm is limited until 01:20:02 UTC and this turn is asked again");
        assert!(super::mid_turn(&[prompt.clone(), resume.clone()]));
        let esc = said(&format!(
            "{} while it was parked on glm's usage limit",
            super::PARK_INTERRUPTED
        ));
        assert!(!super::mid_turn(&[prompt, resume, esc]));
    }

    /// An offer card is filed after the answer it follows. It is not a turn still going.
    #[test]
    fn a_display_only_row_after_an_answer_is_not_mid_turn() {
        use letibot_transcript::{OfferKind, TranscriptItem};
        let answer = TranscriptItem::Assistant {
            text: "Can you paste the error you saw?".into(),
            tool_calls: Vec::new(),
            truncated: false,
        };
        let offer = TranscriptItem::Offer {
            kind: OfferKind::Note,
            title: "note offered".into(),
            body: String::new(),
        };
        assert!(!super::mid_turn(&[answer.clone(), offer.clone()]));
        assert!(!super::mid_turn(&[
            answer.clone(),
            offer.clone(),
            offer.clone()
        ]));
        // A room digest delivered after the answer is the harness's row, offer card or not.
        let digest = TranscriptItem::User {
            speaker: letibot_transcript::Speaker::Agent,
            parts: vec![letibot_transcript::UserPart::Text {
                text: "#7 [host] digest\nask #1 was withdrawn by s-1793291906601242000".into(),
            }],
        };
        assert!(!super::mid_turn(&[answer.clone(), digest.clone()]));
        assert!(!super::mid_turn(&[answer, digest, offer.clone()]));
        let call = TranscriptItem::Assistant {
            text: String::new(),
            tool_calls: vec![letibot_transcript::ToolCall {
                id: "c".into(),
                name: "bash".into(),
                arguments: "{}".into(),
            }],
            truncated: false,
        };
        assert!(super::mid_turn(&[call, offer.clone()]));
        assert!(!super::mid_turn(&[offer]));
    }

    /// The rano sequence: a turn that deleted a branch, its answer, and then the monitor's notice
    /// about that deletion. The notice is filed after the turn and is not a turn still going, or a
    /// restart wakes the session for work it had already finished.
    #[test]
    fn a_monitor_notice_filed_after_the_answer_is_not_a_turn_in_flight() {
        use letibot_transcript::{NoticeKind, Speaker, ToolOutcome, TranscriptItem, UserPart};
        let prompt = TranscriptItem::User {
            speaker: Speaker::Operator,
            parts: vec![UserPart::Text {
                text: "clean up the stale branches".into(),
            }],
        };
        let call = TranscriptItem::Assistant {
            text: String::new(),
            tool_calls: vec![letibot_transcript::ToolCall {
                id: "call-b".into(),
                name: "bash".into(),
                arguments: r#"{"command":"git branch -D stale"}"#.into(),
            }],
            truncated: false,
        };
        let result = TranscriptItem::ToolResult {
            call_id: "call-b".into(),
            name: "bash".into(),
            outcome: ToolOutcome::Ok,
            payload: "Deleted branch stale".into(),
            edits: Vec::new(),
            origin: None,
            media: None,
            ran_ms: None,
            decision: None,
            blobs: Vec::new(),
        };
        let answer = TranscriptItem::Assistant {
            text: "Deleted the stale branch.".into(),
            tool_calls: Vec::new(),
            truncated: false,
        };
        let notice = TranscriptItem::Notice {
            kind: NoticeKind::Monitor,
            text: "[monitor] beyond the ask: deleted a branch: git branch -D stale".into(),
            facts: None,
        };
        // The call and its result leave the turn open; the answer closes it; the notice says
        // nothing about it.
        assert!(super::mid_turn(&[prompt.clone(), call.clone()]));
        assert!(super::mid_turn(&[
            prompt.clone(),
            call.clone(),
            result.clone()
        ]));
        assert!(!super::mid_turn(&[
            prompt.clone(),
            call,
            result,
            answer.clone()
        ]));
        assert!(!super::mid_turn(&[prompt, answer.clone(), notice.clone()]));
        // A notice inside a turn does not end it, and a system boundary after one is not a turn.
        assert!(super::mid_turn(&[
            answer.clone(),
            TranscriptItem::User {
                speaker: Speaker::Operator,
                parts: vec![UserPart::Text {
                    text: "and the tags".into()
                }],
            },
            notice.clone(),
        ]));
        assert!(!super::mid_turn(&[
            answer,
            notice,
            TranscriptItem::System {
                text: "forked from s-1".into(),
                origin: letibot_transcript::SystemOrigin::Update,
            },
        ]));
    }

    /// A GitHub watch is recorded with its own default life, so a restart inside it re-arms it.
    #[test]
    fn a_github_watch_is_recorded_for_a_day() {
        assert_eq!(
            super::ttl_of(&serde_json::json!({"github": {"url": "u", "until": "checks"}})),
            24 * 3600 * 1000
        );
        assert_eq!(super::ttl_of(&serde_json::json!({"timer_ms": 5})), 300_000);
    }

    /// Only a scope the model named is a named owner - `turn`, `session` and no owner at all
    /// are the daemon's own lifetimes, and a monitor on them is re-armed as before.
    #[test]
    fn a_named_owner_is_the_models_own_scope() {
        let m = |args: &str| StoredMonitor {
            session_id: "s".into(),
            name: "m".into(),
            args_json: args.into(),
            instance: "i".into(),
            ttl_ms: 1,
            live: true,
            declared_ms: 0,
            updated_ms: 0,
        };
        assert_eq!(
            named_owner(&m(r#"{"name":"m","owner":"lubuntu2-soak"}"#)).as_deref(),
            Some("lubuntu2-soak")
        );
        for plain in [
            r#"{"name":"m"}"#,
            r#"{"name":"m","owner":"session"}"#,
            r#"{"name":"m","owner":"turn"}"#,
            r#"{"name":"m","owner":""}"#,
        ] {
            assert_eq!(named_owner(&m(plain)), None, "{plain}");
        }
        let line = monitor_scoped_line(&m(r#"{"name":"m","owner":"x"}"#), "x");
        assert!(
            line.contains("NOT re-armed") && line.contains("`job_list`"),
            "{line}"
        );
    }

    use super::*;

    const AT: u64 = 1_791_806_400_000;

    /// A restart with nothing running is said anyway. The whole sentence is pinned: what
    /// happened and the one clock, and nothing about how it stopped.
    #[test]
    fn an_empty_restart_says_the_daemon_restarted_and_nothing_was_running() {
        let back = AT + 1_000;
        let orderly = Stopped::At {
            at_ms: AT,
            estimated_from: None,
        };
        assert_eq!(
            nothing_running(&orderly, back),
            "[restart] The daemon restarted (down 1s). Nothing was running."
        );
        // A crash: the time is the last heartbeat, and the `~` says so rather than claiming an
        // orderly stop.
        let crash = Stopped::At {
            at_ms: AT,
            estimated_from: Some("its last heartbeat (it did not stop in an orderly way)"),
        };
        assert_eq!(
            nothing_running(&crash, back),
            "[restart] The daemon restarted (down ~1s). Nothing was running."
        );
        // And a stop nobody dated is still said to be unknown - not `down 0s`.
        assert_eq!(
            nothing_running(&Stopped::Unknown { seen_ms: 0 }, back),
            "[restart] The daemon restarted (stop time unknown). Nothing was running."
        );
    }

    /// Only the quiet sentence is bare: an owed clause or a layer's words in front are not.
    #[test]
    fn a_bare_restart_is_the_quiet_sentence_alone() {
        let stop = Stopped::At {
            at_ms: AT,
            estimated_from: None,
        };
        let back = AT + 1_000;
        assert!(is_bare_restart(&nothing_running(&stop, back)));
        assert!(is_bare_restart(&nothing_running(
            &Stopped::Unknown { seen_ms: 0 },
            back
        )));
        assert!(is_bare_restart(&format!(
            "{} The stop is older than the 30m00s restore window.",
            nothing_running(&stop, back)
        )));
        let owed = Owed {
            promise: true,
            ..Owed::default()
        };
        assert!(!is_bare_restart(&nothing_running_but(&stop, back, &owed)));
        assert!(!is_bare_restart(&format!(
            "A layer speaks. {}",
            nothing_running(&stop, back)
        )));
        assert!(!is_bare_restart(
            "[restart] The daemon restarted (down 4s). Restored:"
        ));
    }

    /// The empty case is one sentence and nothing else - no list, and none of the closing
    /// "nothing above is running now" the reminded notice ends with, because there is no list
    /// for it to be about. Its header comes from `header`, so the two entry points cannot drift.
    #[test]
    fn an_empty_restart_is_one_sentence_with_nothing_after_it() {
        let stop = Stopped::At {
            at_ms: AT,
            estimated_from: None,
        };
        let back = AT + 1_000;
        let text = notice(
            &header(&stop, back, back, RESTORE_WITHIN, Outcome::Nothing),
            &[],
            Outcome::Nothing,
        );
        assert_eq!(text, nothing_running(&stop, back));
        assert_eq!(text.lines().count(), 1, "{text}");
        assert!(!text.contains("Nothing above is running now"), "{text}");
        assert!(!text.contains("threshold"), "{text}");
        // And the warning's detail is that one line, with no empty second line under it.
        assert_eq!(warning_detail(&text, &[]), text);
        assert_eq!(Outcome::Nothing.code(), "restart_nothing");
    }

    /// The turn's sentence, whole: the clock, the work named by its own words, ONE instruction, and
    /// the defined quiet end. Pinned because it is what a model reads before it decides anything.
    #[test]
    fn a_restart_that_owes_work_names_it_and_ends_in_one_instruction() {
        let stop = Stopped::At {
            at_ms: AT,
            estimated_from: None,
        };
        let mut owed = Owed::default();
        assert!(!owed.any(), "nothing owed is not a turn");
        assert_eq!(owed.clause(), "");
        owed.plan = Rows::of(["finish the migration", "then update the notes"].into_iter());
        assert!(owed.any());
        assert_eq!(
            owed.clause(),
            "2 todo rows still owed: finish the migration; then update the notes"
        );
        assert_eq!(
            nothing_running_but(&stop, AT + 1_000, &owed),
            "[restart] The daemon restarted (down 1s). Nothing was running. This session owes work \
             — 2 todo rows still owed: finish the migration; then update the notes. Carry on with \
             that work now and report it. If there is nothing left to do after all, answer with an \
             empty reply — no words at all — and this session goes idle."
        );
    }

    /// An unkept announcement is owed work, quoted, so a restart wakes the turn it never ran.
    #[test]
    fn an_unkept_announcement_is_owed_and_quoted() {
        let stop = Stopped::At {
            at_ms: AT,
            estimated_from: None,
        };
        let owed = Owed {
            announced: Some("Fixing it properly: the ptys are drained on Editor::tick.".into()),
            ..Owed::default()
        };
        assert!(owed.any(), "an announcement is a turn on its own");
        assert_eq!(
            nothing_running_but(&stop, AT + 1_000, &owed),
            "[restart] The daemon restarted (down 1s). Nothing was running. This session owes work \
             — your last turn ended saying \"Fixing it properly: the ptys are drained on \
             Editor::tick.\" and ran nothing after it. Carry on with that work now and report it. \
             If there is nothing left to do after all, answer with an empty reply — no words at \
             all — and this session goes idle."
        );
    }

    /// A plan longer than the sentence names is COUNTED rather than quoted, and a row that is a
    /// paragraph is cut - three of them is already the most one line can carry.
    #[test]
    fn a_long_plan_is_counted_and_a_long_row_is_cut() {
        let rows = Rows::of(std::iter::repeat_n("a long row", 5));
        assert_eq!(
            rows.said(),
            "a long row; a long row; a long row, and 2 more"
        );
        assert_eq!(rows.total, 5);
        let paragraph = format!("port the picker {}\nand then the rest", "x".repeat(200));
        let cut = Rows::of(std::iter::once(paragraph.as_str()));
        assert_eq!(cut.named.len(), 1);
        assert!(
            cut.named[0].starts_with("port the picker "),
            "{}",
            cut.named[0]
        );
        assert!(cut.named[0].ends_with('…'), "{}", cut.named[0]);
        assert!(
            cut.named[0].chars().count() <= NAMED_CHARS + 1,
            "{}",
            cut.named[0]
        );
        // The first line, not the whole paragraph: a row's markdown does not go in a sentence.
        assert!(
            !cut.named[0].contains("and then the rest"),
            "{}",
            cut.named[0]
        );
    }

    /// A promise with nothing recorded is its own sentence: what it said it would do, one
    /// instruction, and the quiet end - never the work clause, which would be an empty list.
    #[test]
    fn a_promise_with_nothing_recorded_is_said_as_the_promise() {
        let stop = Stopped::At {
            at_ms: AT,
            estimated_from: None,
        };
        let owed = Owed {
            promise: true,
            ..Owed::default()
        };
        assert!(owed.any(), "a promise is a turn on its own");
        let text = nothing_running_but(&stop, AT + 1_000, &owed);
        assert!(
            text.contains(
                "This turn is what you told the operator you would do once they \
                           restarted"
            ),
            "{text}"
        );
        assert!(
            text.contains("Do that one thing now, and report it."),
            "{text}"
        );
        assert!(text.ends_with(QUIET_END), "{text}");
    }

    /// The case with records: what happened first, the clock in one bracket, and the list.
    #[test]
    fn a_restart_with_records_keeps_its_own_sentence() {
        let stop = Stopped::At {
            at_ms: AT,
            estimated_from: None,
        };
        let back = AT + 4_000;
        let h = header(
            &stop,
            back,
            back,
            RESTORE_WITHIN,
            Outcome::NothingRestorable,
        );
        assert_eq!(
            h,
            "[restart] The daemon restarted (down 4s). Nothing could be restored; this is what \
             you were running:"
        );
        let text = notice(
            &h,
            &["- job `j9` was reminded".into()],
            Outcome::NothingRestorable,
        );
        assert!(text.ends_with("`bash` for a job."), "{text}");
    }

    #[test]
    fn the_header_says_what_happened_and_how_long_it_was_down() {
        let stop = Stopped::At {
            at_ms: AT,
            estimated_from: None,
        };
        let back = AT + 5 * 60_000;
        assert!(stop.restores(back, RESTORE_WITHIN));
        let h = header(&stop, back, back, RESTORE_WITHIN, Outcome::Restored);
        assert_eq!(h, "[restart] The daemon restarted (down 5m00s). Restored:");
        let crash = Stopped::At {
            at_ms: AT,
            estimated_from: Some("its last heartbeat (it did not stop in an orderly way)"),
        };
        let late = AT + 2 * 3_600_000;
        assert!(!crash.restores(late, RESTORE_WITHIN));
        let h = header(&crash, late, late, RESTORE_WITHIN, Outcome::Reminded);
        assert!(
            h.starts_with("[restart] The daemon restarted (down ~2h00m)."),
            "{h}"
        );
        assert!(h.contains("Nothing was restored automatically"), "{h}");
        // The threshold decides the outcome; it is not a clause in every sentence.
        assert!(!h.contains("threshold"), "{h}");
    }

    /// The threshold is measured to the OPEN, not to the daemon's return - the session's gap,
    /// not the daemon's - and a reminded notice names the window and the gap it was opened over.
    #[test]
    fn a_session_opened_hours_after_the_stop_is_measured_from_the_open() {
        let stop = Stopped::At {
            at_ms: AT,
            estimated_from: None,
        };
        let back = AT + 5 * 60_000;
        let opened = AT + 4 * 3_600_000;
        assert!(
            stop.restores(back, RESTORE_WITHIN),
            "the daemon's own downtime"
        );
        assert!(
            !stop.restores(opened, RESTORE_WITHIN),
            "the session was opened four hours after the stop, so nothing is restored"
        );
        let h = header(&stop, back, opened, RESTORE_WITHIN, Outcome::Reminded);
        assert_eq!(
            h,
            "[restart] The daemon restarted (down 5m00s). Nothing was restored automatically: a \
             session is restored only within 1h00m of the stop, and this one was opened 4h00m \
             after it. This is what you were running when it stopped — bring back only what still \
             matters:"
        );
        // A late open still under the threshold restores, and says the same thing.
        let soon = AT + 20 * 60_000;
        assert!(stop.restores(soon, RESTORE_WITHIN));
        let h = header(&stop, back, soon, RESTORE_WITHIN, Outcome::Restored);
        assert_eq!(h, "[restart] The daemon restarted (down 5m00s). Restored:");
    }

    /// The window the sentence names is the one in force, not the default: a daemon configured
    /// to 15m says 15m, and the gap is measured to the open.
    #[test]
    fn a_reminded_notice_names_the_configured_window_and_the_gap() {
        let stop = Stopped::At {
            at_ms: AT,
            estimated_from: None,
        };
        let window = Duration::from_secs(15 * 60);
        let h = header(
            &stop,
            AT + 4_000,
            AT + 2 * 3_600_000,
            window,
            Outcome::Reminded,
        );
        assert!(h.contains("only within 15m00s of the stop"), "{h}");
        assert!(h.contains("opened 2h00m after it"), "{h}");
        assert!(
            h.starts_with("[restart] The daemon restarted (down 4s)."),
            "{h}"
        );
    }

    /// No record of the stop is said as no record, never "down 0s". An unknown down time restores
    /// nothing: it counts as over the threshold.
    #[test]
    fn an_unknown_stop_is_said_to_be_unknown_and_restores_nothing() {
        let stop = Stopped::Unknown { seen_ms: 0 };
        let back = AT;
        assert!(!stop.restores(back, RESTORE_WITHIN));
        assert!(!stop.restores(back, Duration::from_secs(u64::MAX / 2_000)));
        assert_eq!(stop.at_ms(), None);
        let h = header(&stop, back, back, RESTORE_WITHIN, Outcome::Reminded);
        assert_eq!(
            h,
            "[restart] The daemon restarted (stop time unknown). Nothing was restored \
             automatically; this is what you were running when it stopped — bring back only what \
             still matters:"
        );
        for wrong in [
            "down for",
            "0s",
            "estimated from nothing",
            "no record said when",
        ] {
            assert!(!h.contains(wrong), "`{wrong}` in {h}");
        }
    }

    /// The latest stop among several daemons - and a daemon with no record seen alive after
    /// the latest known stop makes the stop unknown.
    #[test]
    fn the_latest_stop_is_known_only_when_no_unrecorded_daemon_outlived_it() {
        let at = |ms| Stopped::At {
            at_ms: ms,
            estimated_from: None,
        };
        assert_eq!(Stopped::latest([at(5), at(9), at(7)]), at(9));
        assert_eq!(
            Stopped::latest([at(9), Stopped::Unknown { seen_ms: 3 }]),
            at(9)
        );
        assert_eq!(
            Stopped::latest([at(9), Stopped::Unknown { seen_ms: 12 }]),
            Stopped::Unknown { seen_ms: 12 }
        );
        assert_eq!(
            Stopped::latest(std::iter::empty()),
            Stopped::Unknown { seen_ms: 0 }
        );
    }

    /// Restored is said only when something was: a restart under the threshold whose only record
    /// is a job restores nothing and is not `restart_restored`.
    #[test]
    fn under_the_threshold_with_nothing_restored_the_notice_says_so() {
        let stop = Stopped::At {
            at_ms: AT,
            estimated_from: None,
        };
        let h = header(
            &stop,
            AT + 4_000,
            AT + 4_000,
            RESTORE_WITHIN,
            Outcome::NothingRestorable,
        );
        assert!(h.contains("down 4s"), "{h}");
        assert!(h.contains("Nothing could be restored"), "{h}");
        assert!(!h.contains("has been restored"), "{h}");
        assert_eq!(Outcome::NothingRestorable.code(), "restart_reminded");
        assert_eq!(Outcome::Reminded.code(), "restart_reminded");
        assert_eq!(Outcome::Restored.code(), "restart_restored");
    }

    fn job(command: &str, redirect: Option<&str>) -> JobRecord {
        JobRecord {
            handle: "j7".into(),
            command: command.into(),
            how: String::new(),
            state: "running".into(),
            produced: 0,
            elapsed_ms: 0,
            redirect: redirect.map(str::to_string),
        }
    }

    #[test]
    fn a_job_reminder_names_the_rerun_call_and_where_its_output_went() {
        let line = job_line(
            &job("cargo test > /tmp/t.log", Some("/tmp/t.log")),
            Some("tests"),
            Some("/w"),
            Some(125_000),
            &["`ship it`".into()],
            None,
        );
        assert!(line.contains("had run 2m05s"), "{line}");
        assert!(
            line.contains("Its output went to `/tmp/t.log`, which survives"),
            "{line}"
        );
        assert!(
            line.contains(
                r#"`bash {"command":"cargo test > /tmp/t.log","background":true,"cwd":"/w","slug":"tests"}`"#
            ),
            "{line}"
        );
        assert!(line.contains("Their wait is RELEASED"), "{line}");
        // Said once - the command is in the call that runs it again, not repeated before it.
        assert_eq!(line.matches("cargo test").count(), 1, "{line}");
    }

    /// A job the old daemon's orderly stop ended is said to have been ended, not to be
    /// possibly still running - pg-noop's `slt-sweep`, `killed by the daemon stopping`.
    #[test]
    fn a_job_the_stop_ended_is_said_to_be_ended() {
        let mut j = job("bash criterion-slt.sh > run0/out.txt 2>&1", None);
        j.state = STOPPED_WITH_THE_DAEMON.into();
        let line = job_line(&j, Some("slt-sweep"), Some("/w"), Some(468_000), &[], None);
        assert!(
            line.contains("ENDED by the old daemon's orderly stop"),
            "{line}"
        );
        assert!(!line.contains("may have left it running"), "{line}");
        assert!(line.contains("`run0/out.txt`, which survives"), "{line}");
        assert!(line.contains("To run it again: `bash {"), "{line}");
    }

    /// A job whose record has no redirect: the reminder reads the redirect out of the command
    /// itself.
    #[test]
    fn a_job_reminder_finds_the_redirect_in_a_compound_command() {
        let cmd = "cd /tmp/letibot-scratch-1023699/harness && LETIDB_MODE=memory ./run_acceptance.sh > /tmp/acceptance-child.log 2>&1; echo \"exit=$?\"";
        let line = job_line(&job(cmd, None), None, None, None, &[], None);
        assert!(
            line.contains("Its output went to `/tmp/acceptance-child.log`, which survives"),
            "{line}"
        );
        assert!(!line.contains("no file"), "{line}");
        assert!(!line.contains("is gone"), "{line}");

        let two = job_line(
            &job("a > x.log && b >> y.log", None),
            None,
            None,
            None,
            &[],
            None,
        );
        assert!(
            two.contains("Its output went to `x.log`, `y.log`, which survive"),
            "{two}"
        );

        let none = job_line(&job("cargo test", None), None, None, None, &[], None);
        assert!(
            none.contains("Its output was in the old daemon's memory and is gone."),
            "{none}"
        );
    }

    /// A store in a scratch directory that removes itself.
    struct Scratch(PathBuf);

    impl Scratch {
        fn new(tag: &str) -> Scratch {
            let p = letibot_sessionlog::testing::scratch_root().join(format!(
                "{tag}-{}-{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
            std::fs::create_dir_all(&p).unwrap();
            Scratch(p)
        }

        fn store(&self) -> PathBuf {
            self.0.join("sessions.db")
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// Another daemon is running while its life row says so: no stop, a heartbeat inside
    /// two beats, and a pid that is a live process. A stop, a stale beat and a pid that is gone all
    /// make it a gone daemon - the last one so a crash is not read as a daemon still working.
    #[test]
    fn a_daemon_is_running_only_while_it_stops_beating() {
        let dir = Scratch::new("restart-running");
        let store = Store::open(&dir.store()).unwrap();
        let now = letibot_sessionlog::registry::now_ms();
        // A live daemon: this test's own pid, a heartbeat a moment ago.
        let live = format!("d-{}-1-0", std::process::id());
        store.life_started(&live, now - 90_000).unwrap();
        store.life_beat(&live, now - 1_000).unwrap();
        assert!(
            super::is_running(&store, &live, now),
            "a beating daemon was read as gone, so its children are resumed twice"
        );
        // Its orderly stop: gone, whatever the beat says.
        let stopped = format!("d-{}-2-0", std::process::id());
        store.life_started(&stopped, now - 90_000).unwrap();
        store.life_stopped(&stopped, now - 60_000).unwrap();
        assert!(!super::is_running(&store, &stopped, now));
        // A crash: no stop, and the beat is older than two beats.
        store.life_started(&live, now - 600_000).unwrap();
        store.life_beat(&live, now - 61_000).unwrap();
        assert!(
            !super::is_running(&store, &live, now),
            "a daemon that stopped beating is gone"
        );
        // A beat that is fresh but a pid that is gone - killed hard, and the clock left behind. Pid
        // 0 is nobody's, so this is the one instance whose process cannot be read.
        let dead = "d-0-3-0";
        store.life_started(dead, now - 90_000).unwrap();
        store.life_beat(dead, now).unwrap();
        assert!(!super::is_running(&store, dead, now));
        // No life row at all: nothing says it is running.
        assert!(!super::is_running(&store, "no-instance-at-all", now));
    }

    /// The orderly stop is recorded although a newer build migrated the store meanwhile - the
    /// shared store moved past this build while it ran, and the stop goes through the
    /// connection the start opened, which still writes.
    #[test]
    fn the_stop_is_recorded_after_a_newer_build_migrated_the_store() {
        let dir = Scratch::new("lifeline-newer-schema");
        let registry = Registry::new();
        let life = Lifeline::start(Some(dir.store()), registry.clone());
        let reader = Store::open(&dir.store()).unwrap();
        // A newer daemon, started beside this one, migrates the shared file.
        reader
            .connection()
            .execute(
                "UPDATE schema_version SET version = ?1",
                [letibot_tokencore::store::SCHEMA_VERSION + 1],
            )
            .unwrap();
        reader
            .connection()
            .execute(
                "UPDATE schema_reader_floor SET min_reader = ?1 WHERE only_row = 1",
                [letibot_tokencore::store::SCHEMA_VERSION + 1],
            )
            .unwrap();
        // `open_private`, because a fresh open has to be a fresh CONNECTION: `Store::open`
        // hands back the handle `reader` is writing through, and a shared one never runs `migrate`.
        assert!(
            Store::open_private(&dir.store()).is_err(),
            "a fresh open refuses a store whose floor is past this build — the stop must not \
             depend on one"
        );
        registry.close();
        life.stopped();
        let l = reader
            .life(registry.instance())
            .unwrap()
            .expect("a life row");
        assert!(l.stopped_ms.is_some(), "the stop was not recorded: {l:?}");
    }

    /// The start row is written off the boot path: another daemon holding the store's write lock
    /// does not hold this daemon's boot, and the row lands once the lock goes.
    #[test]
    fn the_start_does_not_wait_for_another_daemons_write_lock() {
        let dir = Scratch::new("lifeline-busy");
        // Held, as a daemon's registry holds it by now: the lifeline shares this connection.
        let _daemons = Store::open(&dir.store()).unwrap();
        let other = letibot_tokencore::rusqlite::Connection::open(dir.store()).unwrap();
        other.execute_batch("BEGIN IMMEDIATE").unwrap();
        let registry = Registry::new();
        let t = std::time::Instant::now();
        let life = Lifeline::start(Some(dir.store()), registry.clone());
        let boot = t.elapsed();
        // The lock is still held, so a start that writes inline waits out the whole busy ladder
        // (90 s). The bound leaves room for other tests' opens, which share one registry lock.
        assert!(
            boot < Duration::from_secs(30),
            "the boot waited {boot:?} on another daemon's lock for its own life row"
        );
        std::thread::sleep(Duration::from_millis(500));
        other.execute_batch("COMMIT").unwrap();
        let reader = Store::open(&dir.store()).unwrap();
        let began = std::time::Instant::now();
        while reader.life(registry.instance()).unwrap().is_none() {
            assert!(
                began.elapsed() < Duration::from_secs(30),
                "the start row never landed"
            );
            std::thread::sleep(Duration::from_millis(50));
        }
        registry.close();
        life.stopped();
    }

    /// A stop the force path cuts short is still a stop - the registry closes first on every
    /// stop asked for (a signal, a head's `Stop`), and a SIGKILL during the drain that follows
    /// never reaches [`Lifeline::stopped`]. The heartbeat writes the stop when it sees the close.
    #[test]
    fn the_stop_is_recorded_when_the_registry_closes_even_if_the_end_never_comes() {
        let dir = Scratch::new("lifeline-close");
        let registry = Registry::new();
        let life = Lifeline::start(Some(dir.store()), registry.clone());
        let reader = Store::open(&dir.store()).unwrap();
        let before = letibot_sessionlog::registry::now_ms();
        registry.close();
        let began = std::time::Instant::now();
        let stopped = loop {
            // The start row is the heartbeat's to write, so it may not be there yet.
            let l = reader.life(registry.instance()).unwrap();
            if let Some(at) = l.and_then(|l| l.stopped_ms) {
                break at;
            }
            assert!(
                began.elapsed() < Duration::from_secs(10),
                "the close was never written as the stop"
            );
            std::thread::sleep(Duration::from_millis(50));
        };
        assert!(stopped >= before, "{stopped} < {before}");
        assert_eq!(
            stop_of(&reader, registry.instance(), 0).at_ms(),
            Some(stopped),
            "the next daemon reads an orderly stop, not a heartbeat estimate"
        );
        // The orderly end, when it does come, says the exact time over it.
        std::thread::sleep(Duration::from_millis(5));
        life.stopped();
        let end = reader
            .life(registry.instance())
            .unwrap()
            .and_then(|l| l.stopped_ms)
            .unwrap();
        assert!(end >= stopped, "{end} < {stopped}");
    }
}

#[cfg(test)]
mod journal_tests {
    use super::*;
    use letibot_sessionlog::hub::OwnWork;
    use letibot_sessionlog::{CommandKind, Hub};

    /// A prompt accepted and not started survives a daemon kill: a new hub on the same store gets
    /// it back, and once taken it is not put back a second time.
    #[test]
    fn a_queued_prompt_survives_a_killed_daemon() {
        let dir = std::env::temp_dir().join(format!("letibot-journal-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("sessions.db");
        let first = Hub::new("s-killed");
        assert_eq!(StoreJournal::attach(&first, &path), 0);
        let head = first.attach("tui", "dead", Default::default(), 0);
        first.submit(
            &head.head_id,
            "c1",
            0,
            CommandKind::Prompt {
                text: "carry on after the restart".into(),
                attachments: Vec::new(),
                context: None,
                from: None,
                delivery: Default::default(),
            },
        );
        assert!(first.journal_settled(std::time::Duration::from_secs(30)));
        // kill -9: the first hub is simply gone.
        drop(first);
        let second = Hub::new("s-killed");
        assert_eq!(StoreJournal::attach(&second, &path), 1);
        let OwnWork::Command(c) = second.take_own_work() else {
            panic!("the prompt was not put back");
        };
        assert!(
            matches!(&c.kind, CommandKind::Prompt { text, .. } if text == "carry on after the restart"),
            "{c:?}"
        );
        second.prompts_stored(&[]);
        assert!(second.journal_settled(std::time::Duration::from_secs(30)));
        let third = Hub::new("s-killed");
        assert_eq!(
            StoreJournal::attach(&third, &path),
            0,
            "taken and stored, so not put back again"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A failure that says how to recover is still in `/notes` after a restart: the new daemon's
    /// snapshot holds it with its own detail and clock, and a routine note is not kept.
    #[test]
    fn a_warning_detail_survives_restart() {
        let dir = std::env::temp_dir().join(format!("letibot-disclosure-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("sessions.db");
        letibot_tokencore::store::Store::open(&path).unwrap();
        let first = Hub::new("s-warned");
        StoreDisclosures::attach(&first, &path);
        let said = first.warn(
            "operator_shell_failed",
            "`cargo build` ran and its 3 rows were not recorded: database is locked",
        );
        first.warn("compacted", "routine, and not kept");
        assert!(first.disclosures_settled(std::time::Duration::from_secs(30)));
        drop(first);
        let second = Hub::new("s-warned");
        StoreDisclosures::attach(&second, &path);
        let kept: Vec<_> = second.snapshot().warnings;
        assert_eq!(
            kept,
            vec![letibot_sessionlog::view::Warned {
                code: "operator_shell_failed".into(),
                detail: "`cargo build` ran and its 3 rows were not recorded: database is locked"
                    .into(),
                ts: said.ts,
            }],
            "the detail did not survive the restart"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Where Codex folded its thread is recorded nowhere else, so its notice outlives the daemon.
    #[test]
    fn a_codex_compactions_notice_survives_restart() {
        let dir =
            std::env::temp_dir().join(format!("letibot-codex-compacted-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("sessions.db");
        letibot_tokencore::store::Store::open(&path).unwrap();
        let first = Hub::new("s-codex-compacted");
        StoreDisclosures::attach(&first, &path);
        let said = first.warn("compacted:codex", "where Codex folded its thread");
        assert!(first.disclosures_settled(std::time::Duration::from_secs(30)));
        drop(first);
        let second = Hub::new("s-codex-compacted");
        StoreDisclosures::attach(&second, &path);
        assert_eq!(
            second.snapshot().warnings,
            vec![letibot_sessionlog::view::Warned {
                code: "compacted:codex".into(),
                detail: "where Codex folded its thread".into(),
                ts: said.ts,
            }]
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A prompt the worker took is still journaled until its row is stored: a daemon killed
    /// between the take and the persist (a busy store holds the persist for up to half an hour)
    /// must find the prompt again.
    #[test]
    fn a_taken_prompt_survives_a_kill_before_persist() {
        let dir =
            std::env::temp_dir().join(format!("letibot-journal-taken-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("sessions.db");
        let first = Hub::new("s-taken");
        assert_eq!(StoreJournal::attach(&first, &path), 0);
        let head = first.attach("tui", "dead", Default::default(), 0);
        first.submit(
            &head.head_id,
            "c1",
            0,
            CommandKind::Prompt {
                text: "taken, never stored".into(),
                attachments: Vec::new(),
                context: None,
                from: None,
                delivery: Default::default(),
            },
        );
        let OwnWork::Command(_) = first.take_own_work() else {
            panic!("the worker takes the prompt");
        };
        assert!(first.journal_settled(std::time::Duration::from_secs(30)));
        // kill -9 before the turn's persist.
        drop(first);
        let kept = letibot_tokencore::store::Store::open(&path)
            .unwrap()
            .queued_prompts("s-taken")
            .unwrap();
        assert_eq!(
            kept.iter().map(|p| p.text.as_str()).collect::<Vec<_>>(),
            vec!["taken, never stored"],
            "the prompt is in neither the journal nor the transcript"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A Tab-queued prompt from a peer comes back queued and signed: restored as a steer, it would
    /// be drained into the first turn that runs, and as the operator's, it would speak for them.
    #[test]
    fn a_queued_prompt_keeps_its_lane_and_sender_across_restart() {
        use letibot_sessionlog::protocol::PromptDelivery;
        let dir = std::env::temp_dir().join(format!("letibot-journal-lane-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("sessions.db");
        let first = Hub::new("s-lane");
        assert_eq!(StoreJournal::attach(&first, &path), 0);
        let head = first.attach("tui", "dead", Default::default(), 0);
        for (crid, text, from) in [
            ("c1", "after this turn", None),
            ("c2", "from a peer", Some("cc@rano")),
        ] {
            first.submit(
                &head.head_id,
                crid,
                0,
                CommandKind::Prompt {
                    text: text.into(),
                    attachments: Vec::new(),
                    context: None,
                    from: from.map(str::to_string),
                    delivery: PromptDelivery::Queue,
                },
            );
        }
        assert!(first.journal_settled(std::time::Duration::from_secs(30)));
        drop(first);
        let second = Hub::new("s-lane");
        assert_eq!(StoreJournal::attach(&second, &path), 2);
        let mut got = Vec::new();
        for _ in 0..2 {
            let OwnWork::Command(c) = second.take_own_work() else {
                panic!("the prompt was not put back");
            };
            let CommandKind::Prompt { from, delivery, .. } = c.kind else {
                panic!("not a prompt: {c:?}");
            };
            got.push((from, delivery));
        }
        assert_eq!(
            got,
            vec![
                (None, PromptDelivery::Queue),
                (Some("cc@rano".to_string()), PromptDelivery::Queue),
            ],
            "the lane and the sender are restored"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A skill load queued behind a running turn survives a daemon kill, with the words after it,
    /// and a repeat load of it still collapses into the restored one.
    #[test]
    fn a_queued_skill_load_survives_a_killed_daemon() {
        let dir =
            std::env::temp_dir().join(format!("letibot-journal-skill-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("sessions.db");
        let first = Hub::new("s-skill");
        assert_eq!(StoreJournal::attach(&first, &path), 0);
        let head = first.attach("tui", "dead", Default::default(), 0);
        first.submit(
            &head.head_id,
            "c1",
            0,
            CommandKind::LoadSkill {
                name: "pane-screenshot".into(),
                then: "look at the pane".into(),
            },
        );
        assert!(first.journal_settled(std::time::Duration::from_secs(30)));
        drop(first);
        let second = Hub::new("s-skill");
        assert_eq!(StoreJournal::attach(&second, &path), 1);
        let head = second.attach("tui", "dead", Default::default(), 0);
        second.submit(
            &head.head_id,
            "c2",
            0,
            CommandKind::LoadSkill {
                name: "pane-screenshot".into(),
                then: String::new(),
            },
        );
        let OwnWork::Command(c) = second.take_own_work() else {
            panic!("the skill load was not put back");
        };
        assert_eq!(
            c.kind,
            CommandKind::LoadSkill {
                name: "pane-screenshot".into(),
                then: "look at the pane".into(),
            }
        );
        assert!(
            second.try_command_for_running_turn(|_| true).is_none(),
            "the repeat load was queued beside the restored one"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// a monitor that has ENDED - fired, broke, expired, retired, owner gone -
    /// leaves the restore set at the moment it stops watching, so a restart does not re-arm it;
    /// a continuous monitor that re-armed is still live and keeps its row. Measured before this:
    /// nothing but the restart path ever closed a row, so a dead command monitor came back on
    /// every restart (`00:17:02`, `00:19:43`) and fired again each time.
    #[test]
    fn a_monitor_that_ended_leaves_the_restore_set_and_a_continuous_one_keeps_its_row() {
        use super::record_monitor_ends;
        use letibot_tools::exec::monitor::{DEFAULT_TTL, Monitors, Watch};
        use letibot_tools::exec::scope::{ScopeId, ScopeKind};
        use std::io::Write as _;

        let dir = std::env::temp_dir().join(format!("r458-monitor-ends-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let db = dir.join("sessions.db");
        let store = Store::open(&db).expect("a store");
        let sid = "s-ends";
        for name in ["one-shot", "continuous", "retired"] {
            store
                .put_monitor(sid, name, r#"{"name":"x"}"#, "d-1", 60_000)
                .unwrap();
        }
        let ms = std::sync::Arc::new(Monitors::new());
        record_monitor_ends(&ms, Some(crate::config::StoreAt::File(db.clone())), sid);
        let scope = ScopeId {
            kind: ScopeKind::Session,
            name: "t".into(),
            path: dir.clone(),
        };
        let log = dir.join("watched.log");
        std::fs::write(&log, b"").unwrap();
        for (name, repeat) in [
            ("one-shot", false),
            ("continuous", true),
            ("retired", false),
        ] {
            ms.declare(
                name,
                scope.clone(),
                Watch::Path(log.clone()),
                None,
                "t-1",
                DEFAULT_TTL,
                repeat,
            )
            .unwrap();
        }
        // Retired while the daemon runs: `retire` is the other settling path, and the row
        // closes there too. (The tool's own `retire` arm closes it as well; this is the door
        // that has no tool behind it - a scope ending, a pane's retire.)
        ms.retire("retired", "the test");
        // The watched file changes: the one-shot fires once and ends; the continuous one fires
        // and re-arms, so it is still watching.
        std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&log)
            .unwrap()
            .write_all(b"change\n")
            .unwrap();
        ms.tick();
        let rows = store.monitors_of(sid).unwrap();
        let one = rows.iter().find(|m| m.name == "one-shot").unwrap();
        assert!(
            !one.live,
            "a monitor that fired left the restore set: {one:?}"
        );
        let cont = rows.iter().find(|m| m.name == "continuous").unwrap();
        assert!(
            cont.live,
            "a continuous monitor is still watching and keeps its row: {cont:?}"
        );
        let retired = rows.iter().find(|m| m.name == "retired").unwrap();
        assert!(
            !retired.live,
            "a retired monitor left the restore set: {retired:?}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A job whose output is still on disk is never said to be gone: the spill file the session's
    /// own host wrote is named, so the model can read it rather than being told the bytes died with
    /// the daemon. Measured on, where both jobs the notice called gone still had
    /// `tmp/spill/job-<id>.out`.
    #[test]
    fn a_spilled_jobs_notice_names_its_file_and_never_says_gone() {
        use letibot_tokencore::store::JobRecord;
        let dir = std::env::temp_dir().join(format!("restart-spill-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let job = JobRecord {
            handle: "j9".into(),
            command: "make".into(),
            how: String::new(),
            state: "exited 1".into(),
            produced: 40,
            elapsed_ms: 1_000,
            redirect: None,
        };
        let spill = dir.join("job-j9.out");
        std::fs::write(&spill, b"a line\n").unwrap();
        let named = spill.display().to_string();
        let settled = super::settled_job_line(&job, None, Some(&dir));
        assert!(settled.contains(&named), "{settled}");
        assert!(!settled.contains("gone"), "{settled}");
        let backlog = super::backlog_jobs_line(&[(&job, 0)], 60_000, Some(&dir));
        assert!(backlog.contains(&named), "{backlog}");
        assert!(!backlog.contains("gone"), "{backlog}");
        let running = super::job_line(&job, None, None, None, &[], Some(&dir));
        assert!(running.contains(&named), "{running}");
        assert!(!running.contains("gone"), "{running}");
        // And with no file there the old sentence stands: an output nothing can name is gone.
        std::fs::remove_file(&spill).unwrap();
        let settled = super::settled_job_line(&job, None, Some(&dir));
        assert!(settled.contains("is gone"), "{settled}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A job the restart itself killed was neither ended before it nor finished: the notice says
    /// the stop is what killed it, in the record's own words. Measured on, where three
    /// of a child's jobs were listed as `had ENDED before the stop - killed by the session scope
    /// ending`, which is the restart's own kill dressed as the job's own end.
    #[test]
    fn a_job_the_restart_killed_is_said_to_be_stopped_by_it_and_never_to_have_ended() {
        use letibot_tokencore::store::JobRecord;
        let job = JobRecord {
            handle: "j21".into(),
            command: "land1b.sh".into(),
            how: String::new(),
            state: String::new(),
            produced: 512,
            elapsed_ms: 90_000,
            redirect: None,
        };
        for state in [
            "killed by the session scope ending",
            "killed by the daemon stopping",
        ] {
            let mut job = job.clone();
            job.state = state.into();
            let line = super::settled_job_line(&job, None, None);
            assert!(line.contains("STOPPED BY this restart"), "{state}: {line}");
            assert!(
                line.contains(state),
                "the record's own words: {state}: {line}"
            );
            assert!(
                !line.contains("had ENDED before the stop"),
                "{state} is the restart's kill, not the job's end: {line}"
            );
        }
        // A job that ended on its own keeps the old sentence, and a `job_kill` of the model's own
        // is neither: only the restart's kills are the restart's to own.
        for state in ["exited 0", "signalled 15", "killed by job_kill"] {
            let mut job = job.clone();
            job.state = state.into();
            let line = super::settled_job_line(&job, None, None);
            assert!(!line.contains("STOPPED BY this restart"), "{state}: {line}");
        }
    }
}
