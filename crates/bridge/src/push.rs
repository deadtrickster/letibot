//! A held session's events as channel notifications, so a Claude Code session needs no waiter of its
//! own. A notification is recorded in a per-session outbox and leaves it only when a client takes it,
//! and each is offered to the `push_channel` layer first - an `ask` and a `failed` are never silenced.

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Condvar, Mutex, Weak};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use letibot_plugin::push::{self, Decision, Input, Native};
use letibot_plugins::{Refusal, Stack};

use crate::head::{Ask, Attention, Entry, Head, LimitNews};
use crate::refusals::refuse as refused;

/// How long one `wait` blocks before the watcher looks again. It must outlast
/// [`crate::head::START_GRACE`]: a `wait` that starts on a session which is already quiet answers
/// `Timeout` until that grace is over, so a shorter tick would never report a turn end at all.
const TICK: Duration = Duration::from_secs(4);

/// How long a head that is over is kept for its watcher's last pass: a pass resting out a tick,
/// then the one that records the end.
pub const LAST_PASS: Duration = Duration::from_secs(12);

/// How many keys the outbox remembers as said. A key is what stops the same fact being said
/// twice; past this many the oldest fall off, and only a client away for longer than this many
/// distinct events can be told one of them a second time.
const SAID_KEEP: usize = 256;

/// Most ring entries one pass reads: a backlog drains over the next passes instead of firing a
/// burst at one turn.
const PER_PASS: usize = 32;

/// The shortest pass a watcher makes. Doubled for each pass in a row that learned nothing, up to
/// [`TICK`], so a `wait` that answers early for any reason costs a few passes a tick, not a core.
const MIN_PASS: Duration = Duration::from_millis(250);

/// Longest turn-end text a notification carries; `leticode_transcript` has the rest.
const MAX_MESSAGE: usize = 1500;

/// One notification waiting for the client: the key that makes it news, and the frame.
#[derive(Debug, Clone, PartialEq)]
struct Record {
    seq: u64,
    key: String,
    note: Value,
}

/// What one session's channel knows: the keys it has said, the records a client has not taken,
/// and how far it has been told. In memory for this run and on disk so a bridge restarted on the
/// same folder resumes instead of repeating itself or falling silent.
#[derive(Debug, Default)]
struct Kept {
    next: u64,
    /// The `seq` of the last record a client took: the cursor this channel is a follower of.
    cursor: u64,
    said: VecDeque<String>,
    pending: VecDeque<Record>,
}

/// A held session's channel: the records, the client they go to, and the place they are kept. One per
/// session and not one per client: a watcher records whether or not anybody is reading, which is how an
/// event that happens during a reconnect survives - the record waits, and a client is handed it.
#[derive(Debug)]
pub struct Outbox {
    path: PathBuf,
    kept: Mutex<Kept>,
    sink: Mutex<Option<Sender<Value>>>,
    /// Whether an unkeepable file has been said once, so it is not said every pass.
    told: AtomicBool,
    /// Set when this outbox's watcher returns, so a head is not dropped under its last pass.
    ended: Mutex<bool>,
    ended_bell: Condvar,
    /// Passes its watcher has made: the instrument a spin shows up on.
    passes: AtomicU64,
}

impl Outbox {
    /// The channel kept at `path`, picking up whatever a previous run left there.
    pub fn at(path: impl Into<PathBuf>) -> Arc<Outbox> {
        let path = path.into();
        let kept = read(&path);
        Arc::new(Outbox {
            path,
            kept: Mutex::new(kept),
            sink: Mutex::new(None),
            told: AtomicBool::new(false),
            ended: Mutex::new(false),
            ended_bell: Condvar::new(),
            passes: AtomicU64::new(0),
        })
    }

    /// Record `note` as this event, `false` when the key has already been said or is waiting.
    /// The identity is the key, not the frame: a state re-read on the next pass is not news.
    pub fn record(&self, key: impl Into<String>, note: Value) -> bool {
        let key = key.into();
        let fresh = {
            let mut g = self.kept.lock().unwrap_or_else(|e| e.into_inner());
            if g.said.contains(&key) {
                false
            } else {
                g.next += 1;
                let seq = g.next;
                g.said.push_back(key.clone());
                while g.said.len() > SAID_KEEP {
                    g.said.pop_front();
                }
                g.pending.push_back(Record { seq, key, note });
                self.keep(&g);
                true
            }
        };
        if fresh {
            self.deliver();
        }
        fresh
    }

    /// Point the channel at a client. Nothing leaves before this, and whatever was recorded
    /// while there was nobody goes now, oldest first.
    pub fn attach(&self, tx: Sender<Value>) {
        *self.sink.lock().unwrap_or_else(|e| e.into_inner()) = Some(tx);
        self.deliver();
    }

    /// How far the client has been told: the `seq` of the last record it took.
    pub fn cursor(&self) -> u64 {
        self.kept.lock().unwrap_or_else(|e| e.into_inner()).cursor
    }

    /// Records recorded and not yet taken: what a client that reconnects is owed.
    pub fn waiting(&self) -> usize {
        self.kept
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .pending
            .len()
    }

    /// Block until this outbox's watcher has returned, or `patience` passes; `true` when it has.
    pub fn wait_ended(&self, patience: Duration) -> bool {
        let g = self.ended.lock().unwrap_or_else(|e| e.into_inner());
        let (g, _) = self
            .ended_bell
            .wait_timeout_while(g, patience, |ended| !*ended)
            .unwrap_or_else(|e| e.into_inner());
        *g
    }

    /// How many passes this outbox's watcher has made.
    pub fn passes(&self) -> u64 {
        self.passes.load(Ordering::Relaxed)
    }

    fn end(&self) {
        *self.ended.lock().unwrap_or_else(|e| e.into_inner()) = true;
        self.ended_bell.notify_all();
    }

    /// Hand the client every record it is owed, and stop at the first it cannot take.
    fn deliver(&self) {
        let mut sink = self.sink.lock().unwrap_or_else(|e| e.into_inner());
        let Some(tx) = sink.clone() else { return };
        let mut g = self.kept.lock().unwrap_or_else(|e| e.into_inner());
        while let Some(front) = g.pending.front() {
            if tx.send(front.note.clone()).is_err() {
                // The client is gone. The record stays for the next one and the watcher goes on
                // recording, which is what makes a reconnect say what it missed.
                *sink = None;
                return;
            }
            g.cursor = front.seq;
            g.pending.pop_front();
            self.keep(&g);
        }
    }

    /// Move the place on in the file. A place this process cannot keep costs a restart its
    /// memory of what it said and nothing else, so it is said once and never retried per pass.
    fn keep(&self, g: &Kept) {
        if write(&self.path, g) || self.told.swap(true, Ordering::Relaxed) {
            return;
        }
        eprintln!(
            "  push: {} cannot be written, so a restart of this bridge may repeat what it said",
            self.path.display()
        );
    }
}

/// Watch `head`, returning the outbox its events are recorded in; the caller attaches the client
/// it has. One watcher per session: a client that attaches again calls [`Outbox::attach`], because
/// a second watcher on one head would record every event twice.
pub fn watch(head: &Arc<Head>, rules: Arc<Rules>) -> Arc<Outbox> {
    let outbox = Outbox::at(outbox_path(head));
    let weak = Arc::downgrade(head);
    let recording = outbox.clone();
    let _ = std::thread::Builder::new()
        .name(format!("leticode-push-{}", head.session))
        .spawn(move || {
            run(weak, recording.clone(), rules);
            recording.end();
        });
    outbox
}

/// The push rule: the `push_channel` layer of this folder's stack, and the bridge's own answer when
/// there is nobody to ask. A layer that traps, answers something unreadable or passes is the bridge's
/// rule, said once on stderr - a channel that goes quiet because a layer broke is a session nobody hears.
pub struct Rules {
    stack: Option<Arc<Stack>>,
}

/// The facts one push is decided on. `native` is what the bridge would do with no layer, and it is
/// the fallback a silent, trapping or unreadable answer falls to.
pub struct At<'a> {
    pub event: &'a str,
    pub session: &'a str,
    pub room: Option<&'a str>,
    pub to: Option<&'a str>,
    pub text: &'a str,
    pub native: bool,
}

impl Rules {
    /// No layer: every push is what the bridge itself decided.
    pub fn none() -> Rules {
        Rules { stack: None }
    }

    /// This folder's stack.
    pub fn with(stack: Arc<Stack>) -> Rules {
        Rules { stack: Some(stack) }
    }

    /// Offer one push to the stack, and answer what reaches the client.
    pub fn decide(&self, at: &At<'_>) -> Decision {
        let input = Input {
            v: letibot_plugin::V,
            event: at.event.to_string(),
            session: at.session.to_string(),
            room: at.room.map(str::to_string),
            to: at.to.map(str::to_string),
            text: at.text.to_string(),
            native: Native { push: at.native },
        };
        let Some(stack) = self.stack.as_deref() else {
            return Decision::native(&input);
        };
        let Ok(asked) = serde_json::to_value(&input) else {
            return Decision::native(&input);
        };
        let resolved = stack.call(push::HOOK, &asked);
        let answered = resolved
            .answer
            .as_ref()
            .map(|answer| push::read(answer).and_then(|out| out.decide(&input)));
        if let Some(Err(why)) = &answered {
            // An answer the contract refuses: the stack read it fine, so there is no failure record
            // to key on - the layer that answered and the reason it gave are the identity.
            let layer = resolved.by.clone().unwrap_or_default();
            refused(
                Refusal::new(layer, Some(push::HOOK), why.clone()),
                format!(
                    "a push layer was refused, so the bridge's own rule decides this one: {why}"
                ),
            );
        }
        match answered {
            Some(Ok(decision)) => decision,
            // No layer answered, every one passed, or the answer was refused: today's rule stands,
            // and a trap is said once so a broken layer is not a silence nobody can explain.
            _ => {
                for failure in &resolved.failures {
                    refused(
                        Refusal::of(failure),
                        format!(
                            "a push layer was refused, so the bridge's own rule decides this one: \
                             {failure}"
                        ),
                    );
                }
                Decision::native(&input)
            }
        }
    }
}

/// A room line through the same rule: what the message asks of its readers is the event, the sentence
/// the client would read is the text, and today's `to_me` filter is the bridge's own answer.
pub fn room_push(rules: &Rules, m: &Value, names_you: bool) -> Decision {
    let me = crate::rooms::handle();
    rules.decide(&At {
        event: crate::rooms::reach(m, names_you),
        session: &me,
        room: m["room"].as_str(),
        to: m["to"].as_str(),
        text: &crate::rooms::delivered(m, names_you),
        native: crate::rooms::Attention::ToMe.passes(m, names_you),
    })
}

/// One already-built notification through the rule: `None` when a layer silenced it, and the note with
/// the layer's words when it reworded one.
pub fn offer(rules: &Rules, session: &str, note: (String, Value)) -> Option<(String, Value)> {
    let (key, mut note) = note;
    let event = note["params"]["meta"]["event"]
        .as_str()
        .unwrap_or_default()
        .to_string();
    let text = note["params"]["content"]
        .as_str()
        .unwrap_or_default()
        .to_string();
    let decision = rules.decide(&At {
        event: &event,
        session,
        room: None,
        to: None,
        text: &text,
        // Every event this watcher records is one the bridge pushed before there was a hook.
        native: true,
    });
    if !decision.push {
        return None;
    }
    note["params"]["content"] = Value::String(decision.text);
    Some((key, note))
}

/// Where a session's channel is kept: one file per folder and session, so a bridge restarted on
/// the same folder finds what its client has been told. Named by the folder for `queue`'s
/// reason - a restart of that folder's bridge is the one that has to find it.
pub fn outbox_path(head: &Head) -> PathBuf {
    crate::daemon::rundir().join(format!(
        "{}.push-{}",
        crate::daemon::key(&head.worktree),
        head.session
    ))
}

fn run(weak: Weak<Head>, outbox: Arc<Outbox>, rules: Arc<Rules>) {
    // The ring's head at the first pass: a job that settled before this bridge held the session
    // is history, and `leticode_events` is where history is read.
    let mut job_cursor = match weak.upgrade() {
        Some(head) => head.events(0, crate::head::RING).next,
        None => return,
    };
    let mut last_limit = 0u64;
    let mut last_key: Option<String> = None;
    let mut unchanged = 0u32;
    // The seat this bridge speaks for. A card asked OF ANOTHER SEAT is not this
    // channel's news - see [`ask_routes_here`].
    let own_seat = crate::rooms::seat();
    // The last turn-end that was pushed: its words and the open work as it stood then.
    // The same words over unchanged open work, with nothing else newly recorded between,
    // is the seat waiting again and not news again.
    let mut last_end: Option<(String, Vec<String>, usize)> = None;
    let mut said_since_end = false;
    loop {
        let Some(head) = weak.upgrade() else {
            return;
        };
        outbox.passes.fetch_add(1, Ordering::Relaxed);
        let began = Instant::now();
        let deadline = began + TICK;
        let attention = head.wait(deadline);
        // A relayed seat ask rides the hub of the session hosting its asker, so every
        // bridge holding that session folds it: a card asked of another seat is not this
        // channel's news, and it must not starve this seat's own cards either - when the
        // first open card is somebody else's, the first card addressed HERE is the one
        // this channel has to report.
        let attention = match attention {
            Attention::Ask(ref a) if !ask_routes_here(a, &own_seat) => head
                .asks()
                .into_iter()
                .find(|a| ask_routes_here(a, &own_seat))
                .map(|a| Attention::Ask(Box::new(a)))
                .unwrap_or(Attention::Timeout),
            a => a,
        };
        let over = head.is_over();
        let word = head.word();
        let (jobs, rows) = head.open_work();
        let page = head.events(job_cursor, PER_PASS);
        // The limit is reported before the attention, and from its own counter: a session that
        // was parked and resumed is quiet, and a `wait` would answer with the turn rather than
        // with the provider's clock - `limited until X`, `switched to Y`, `resumed`.
        let (limits, news) = crate::head::limit_news(&head);
        let limit = news
            .filter(|_| limits != last_limit)
            .map(|n| limit_event(&head, &n));
        last_limit = limits;
        // A turn that only re-armed the same wait is not news again: the same words the
        // channel already said, the same open work, and nothing else newly recorded since
        // (the report: three in a row of "still waiting on j113").
        let event = match &attention {
            Attention::TurnEnded { message }
                if rewaits(
                    last_end.as_ref(),
                    said_since_end,
                    &end_words(&cut(message.trim(), MAX_MESSAGE)),
                    &jobs,
                    rows,
                ) =>
            {
                None
            }
            a => event(&head, a),
        };
        match &attention {
            Attention::TurnEnded { message } => {
                if event.is_some() {
                    last_end = Some((
                        end_words(&cut(message.trim(), MAX_MESSAGE)),
                        jobs.clone(),
                        rows,
                    ));
                    said_since_end = false;
                }
            }
            // Anything else the channel has to say is a fact the next turn-end sits on:
            // it is news even when the words come back the same.
            _ => {
                if event.is_some() {
                    said_since_end = true;
                }
            }
        }
        let key = event.as_ref().map(|(key, _)| key.clone());
        // What this session is parked on, read before the head is dropped: a job's end is news to
        // a package sitting on it, and to nobody else (see the ring loop below).
        let parked = head.parked_on_jobs();
        let who = format!("leticode `{}` ({})", head.session, head.worktree.display());
        let session = head.session.clone();
        drop(head);
        if let Some(note) = limit.and_then(|note| offer(&rules, &session, note)) {
            // The provider's clock moved: the next turn-end is news whatever it says.
            said_since_end = true;
            outbox.record(note.0, note.1);
            continue;
        }
        let mut news = false;
        if let Some((key, note)) = event {
            // A limit event is reported instead of this pass's event, so it `continue`s above.
            if let Some((key, note)) = offer(&rules, &session, (key, note)) {
                news |= outbox.record(key, note);
            }
        }
        job_cursor = page.next;
        // A ring entry that fell off before this pass is not said: `leticode_events` is where a
        // reader asks for a hole's shape, and one notification per lost line is a flood.
        for e in page
            .entries
            .iter()
            .filter(|e| e.kind == "job" && e.state == "ended")
        {
            // A package reads its own job results, so one `job_ended` per job of every held package
            // is the seat's noise: it is pushed only to a package parked on that job - a session whose
            // turn ended waiting on a job that then stuck.
            if word != "idle" || !parked.iter().any(|handle| handle == &e.name) {
                continue;
            }
            let (key, note) = job_event(&who, &session, e);
            if let Some((key, note)) = offer(&rules, &session, (key, note))
                // A job settled: the next turn-end is said whatever it says.
                && outbox.record(key, note)
            {
                news = true;
                said_since_end = true;
            }
        }
        // Between turns with work still open is the state an orchestrator has no other event
        // for: the turn ended, the jobs did not, and nothing will wake `wait` again.
        if word == "idle"
            && let Some((key, note)) = idle_event(&who, &session, &jobs, rows)
            && let Some((key, note)) = offer(&rules, &session, (key, note))
        {
            // Open work changed, and the channel said so: the next turn-end is news.
            if outbox.record(key, note) {
                said_since_end = true;
            }
        }
        // A closed head answers `wait` at once forever, and so does an ask nobody answers: the
        // first ends the watcher, the second rests out the tick instead of re-deciding it.
        if over {
            return;
        }
        if let Some(rest) = rest(
            last_key.as_deref(),
            key.as_deref(),
            deadline,
            Instant::now(),
        ) {
            std::thread::sleep(rest);
        }
        unchanged = if news || key != last_key {
            0
        } else {
            unchanged.saturating_add(1)
        };
        if let Some(pause) = floor(unchanged, began.elapsed()) {
            std::thread::sleep(pause);
        }
        last_key = key;
    }
}

/// What a pass that took `spent` still sleeps: [`MIN_PASS`], doubled for each of `unchanged`
/// passes in a row that learned nothing, capped at [`TICK`].
pub fn floor(unchanged: u32, spent: Duration) -> Option<Duration> {
    let min = MIN_PASS
        .checked_mul(1u32 << unchanged.min(8))
        .map_or(TICK, |d| d.min(TICK));
    min.checked_sub(spent).filter(|d| !d.is_zero())
}

/// How long a pass that learned nothing new sleeps: the rest of its tick when `wait` answered
/// early with the key the previous pass already had, and nothing otherwise.
pub fn rest(
    last: Option<&str>,
    key: Option<&str>,
    deadline: Instant,
    now: Instant,
) -> Option<Duration> {
    let key = key?;
    if last != Some(key) || now >= deadline {
        return None;
    }
    Some(deadline - now)
}

/// A limit's channel notification: `limited until X`, `switched to Y`, or the daemon's own words
/// for a resume. Keyed by the fact itself, so one park is one message.
pub fn limit_event(head: &Head, news: &LimitNews) -> (String, Value) {
    let who = format!("leticode `{}` ({})", head.session, head.worktree.display());
    let line = news.line();
    let key = format!("limit:{}:{line}", news.kind);
    let content = match news.kind {
        "resumed" => format!("{who} resumed: {line}"),
        _ => format!("{who} {line}"),
    };
    let meta = json!({
        "source": "leticode",
        "session": head.session,
        "event": news.kind,
    });
    (key, notification(content, meta))
}

/// A session between turns with work still open: the jobs the daemon still lists and how many
/// todo rows nobody has closed. Keyed by that work, so the same work is said once and a change
/// to it - a job ending, a row written - is said again, which is the whole of "once per change".
pub fn idle_event(
    who: &str,
    session: &str,
    jobs: &[String],
    rows: usize,
) -> Option<(String, Value)> {
    if jobs.is_empty() && rows == 0 {
        return None;
    }
    let mut said = String::new();
    if !jobs.is_empty() {
        said.push_str(&format!(
            "job{} {}",
            if jobs.len() == 1 { "" } else { "s" },
            jobs.join(", ")
        ));
    }
    if rows > 0 {
        if !said.is_empty() {
            said.push_str("; ");
        }
        said.push_str(&format!(
            "{rows} open todo row{}",
            if rows == 1 { "" } else { "s" }
        ));
    }
    let key = format!("idle:{}:{rows}", jobs.join(","));
    let meta = json!({
        "source": "leticode",
        "session": session,
        "event": "idle_with_work",
        "jobs": jobs,
        "rows": rows,
    });
    Some((
        key,
        notification(format!("{who} is idle with work open: {said}"), meta),
    ))
}

/// A held job's exit: the state the daemon settled it with and how long it ran. Keyed by the job
/// and its state, so one settlement is one message however often the ring is re-read.
pub fn job_event(who: &str, session: &str, e: &Entry) -> (String, Value) {
    let state = if e.text.is_empty() {
        "settled".to_string()
    } else {
        e.text.clone()
    };
    let ran = match e.ms {
        Some(ms) => format!(" after {}", span(ms)),
        None => String::new(),
    };
    let key = format!("job-end:{}:{state}", e.name);
    let meta = json!({
        "source": "leticode",
        "session": session,
        "event": "job_ended",
        "job": e.name,
        "state": state,
    });
    // A kill ends the work and not the output. The settlement's own notice says so too
    // (`deliveries::completion_notice`); one sentence, read by both, because a channel reader
    // is as likely as the model to take *killed* for *finished*.
    let partial = match letibot_tools::exec::partial_of(&state) {
        Some(p) => format!("\n  {p}"),
        None => String::new(),
    };
    (
        key,
        notification(
            format!("{who}'s job `{}` ended: {state}{ran}{partial}", e.name),
            meta,
        ),
    )
}

/// A seat's own job ending (`seat_job_start`): the same frame a held session's job change uses,
/// with `source: seat` so one client reads one kind of event and `meta.event` says which. Keyed by
/// the job and its state, so one settlement is one message.
pub fn seat_job_event(seat: &str, job: &letibot_tokencore::store::SeatJob) -> (String, Value) {
    let state = if job.state.is_empty() {
        "settled".to_string()
    } else {
        job.state.clone()
    };
    let ran = match job.elapsed_ms {
        0 => String::new(),
        ms => format!(" after {}", span(ms)),
    };
    let key = format!("seat-job-end:{}:{state}", job.handle);
    let meta = json!({
        "source": "seat",
        "event": "job_ended",
        "seat": seat,
        "job": job.handle,
        "state": state,
        "log": job.log,
    });
    (
        key,
        notification(
            format!("your job `{}` ended: {state}{ran}", job.handle),
            meta,
        ),
    )
}

/// `40m 12s`, `9s`, `4h 3m`: how long a job ran, in the two units a reader cares about.
fn span(ms: u64) -> String {
    let secs = ms / 1000;
    let (h, m, s) = (secs / 3600, (secs / 60) % 60, secs % 60);
    if h > 0 {
        format!("{h}h {m}m")
    } else if m > 0 {
        format!("{m}m {s}s")
    } else {
        format!("{s}s")
    }
}

/// Whether an open card is this seat's channel's business. A relayed seat ask carries the
/// addressee's seat in `from` - `host/cc-<claude session>`, one of the two shapes a seat id
/// takes (`/`, and a person's `name@box`); a subagent's, a queue's or the session's own card
/// never does (child handles are `s-…-agent-…`, session ids `s-…`), and those are pushed as
/// ever. A card with no `from` is the session's own: everybody holding it may answer it.
pub fn ask_routes_here(a: &Ask, own_seat: &str) -> bool {
    match a.from.as_deref() {
        // A seat-shaped `from` names ONE seat: only that seat's bridge speaks of the card.
        Some(f) if f.contains('/') || f.contains('@') => f == own_seat,
        _ => true,
    }
}

/// The words a turn ended with, folded for the re-wait comparison: the same sentence typed
/// twice with different spacing is one sentence, and anything else is news.
pub fn end_words(message: &str) -> String {
    message.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Whether a turn ending with `words` over the open work (`jobs`, `rows`) is the same wait
/// said again: [`Outbox`]'s turn keys cannot catch it - every turn has its own id - so the
/// reading is made here, from the last pushed turn-end and whether anything else was
/// recorded since it.
pub fn rewaits(
    last_end: Option<&(String, Vec<String>, usize)>,
    said_since_end: bool,
    words: &str,
    jobs: &[String],
    rows: usize,
) -> bool {
    !said_since_end && last_end.is_some_and(|(last, j, r)| last == words && j == jobs && *r == rows)
}

/// The event's identity (what makes it news) and its notification. `None` for a timeout.
pub fn event(head: &Head, attention: &Attention) -> Option<(String, Value)> {
    // `leticode_stop` closes the session through the daemon, and the goodbye that arrives behind
    // its ack is that close: the bridge's own act, not a failure of the session's to report.
    if head.stopped_by_bridge()
        && let Attention::Failed { why } = attention
        && why.starts_with("the daemon closed this connection")
    {
        return None;
    }
    let who = format!("leticode `{}` ({})", head.session, head.worktree.display());
    let (kind, key, content) = match attention {
        Attention::Timeout => return None,
        Attention::TurnEnded { message } => (
            "turn_ended",
            // The turn's own id, so two turns that ended with the same words are two events and a
            // head that re-attached re-derives one. A daemon that minted none falls back to the
            // words, which is what the channel said before there was an id to read.
            match head.turn_id() {
                id if id.is_empty() => format!("end:{message}"),
                id => format!("end:{id}"),
            },
            format!(
                "{who} ended its turn:\n{}",
                cut(message.trim(), MAX_MESSAGE)
            ),
        ),
        Attention::Ask(a) => (
            "ask",
            format!("ask:{}", a.req_id),
            format!(
                "{who} asks ({}){}: {} {} - answer with `leticode_answer`; `leticode_asks` lists \
                 the options.",
                a.kind,
                a.from
                    .as_deref()
                    .map(|f| format!(" for `{f}`"))
                    .unwrap_or_default(),
                a.tool,
                a.summary
            ),
        ),
        Attention::Failed { why } => (
            "failed",
            format!("failed:{why}"),
            // The key is the failure's own words; the text also says how the daemon ended.
            format!(
                "{who} failed: {}",
                crate::daemon::saying_how_it_ended(&head.socket, why.clone())
            ),
        ),
        Attention::Trouble(t) => (
            "trouble",
            format!("trouble:{}:{}:{:?}", t.kind, t.count, t.reset_ms),
            // A limit with an instant on it is not a failure and not weather: the session acts
            // again at that time, or has already moved to another model until it.
            match (t.reset_ms, t.switched_to.as_deref()) {
                (Some(at), Some(to)) => format!(
                    "{who} is limited on {} until {}, and switched to {to}: {}",
                    t.model,
                    crate::head::utc_clock(at),
                    t.detail
                ),
                (Some(at), None) => format!(
                    "{who} is limited on {} until {}, and resumes by itself: {}",
                    t.model,
                    crate::head::utc_clock(at),
                    t.detail
                ),
                (None, _) => format!(
                    "{who} is stuck on its provider ({} on {}, {} in a row): {}",
                    t.kind, t.model, t.count, t.detail
                ),
            },
        ),
        // The daemon was replaced under this session and the head sat back in the one that took it
        // over. The session is open and drivable; the build is the news, and it is the SAME news for
        // every session a deploy touched - which is why `said_update` gates the whole process here
        // rather than the one head, and why the line says nothing failed.
        Attention::Updated { build } => match build.as_deref() {
            Some(build) if said_update(build) => return None,
            Some(build) => (
                "updated",
                format!("updated:{build}"),
                format!(
                    "{who} is still open: its daemon was replaced by {build} and this bridge sat \
                     back in it."
                ),
            ),
            // A handover that named no build is only distinguishable per session, so it stays
            // per session: a holder with six packages learns six times, and each line is true.
            None => (
                "updated",
                format!("updated:{}:restart", head.session),
                format!(
                    "{who} is still open: its daemon restarted and this bridge sat back in it."
                ),
            ),
        },
        // A session that closed or was archived ended by design. Nothing failed, and every verb that
        // asks about the session already says it is gone; pushing a `failed:` line for one of these
        // is what this whole distinction exists to stop.
        Attention::Closed { .. } => return None,
    };

    let meta = json!({
        "source": "leticode",
        "session": head.session,
        "event": kind,
    });
    Some((key, notification(content, meta)))
}

/// Whether this process has already told its holder that a daemon was replaced by `build`. One
/// deploy re-execs every package daemon, and every held head relinks, so the per-session outbox
/// would hand a holder six lines about one install; the install is one fact and is said once. A
/// bridge that outlives the build says it again for the next one, because the key is the build.
fn said_update(build: &str) -> bool {
    static SAID: std::sync::OnceLock<std::sync::Mutex<std::collections::HashSet<String>>> =
        std::sync::OnceLock::new();
    let said = SAID.get_or_init(Default::default);
    let mut said = said.lock().unwrap_or_else(|e| e.into_inner());
    // `insert` is true when the build was NOT there, which is the first saying and not a repeat.
    !said.insert(build.to_string())
}

/// One channel notification: the sentence a client reads, and the meta it sorts by.
fn notification(content: String, meta: Value) -> Value {
    json!({
        "jsonrpc": "2.0",
        "method": "notifications/claude/channel",
        "params": { "content": content, "meta": meta },
    })
}

/// `s` cut to at most `max` bytes on a char boundary, saying that it was cut.
fn cut(s: &str, max: usize) -> String {
    if s.len() <= max {
        return s.to_string();
    }
    let mut end = max;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    format!(
        "{} ... (cut; `leticode_transcript` has the rest)",
        &s[..end]
    )
}

/// What a previous run of this bridge left at `path`, `Kept::default()` when there is nothing
/// readable there: a channel with no memory says what it sees and repeats nothing it cannot
/// know about.
fn read(path: &Path) -> Kept {
    let Ok(text) = std::fs::read_to_string(path) else {
        return Kept::default();
    };
    let Ok(doc) = serde_json::from_str::<Value>(&text) else {
        return Kept::default();
    };
    let mut kept = Kept {
        next: doc["next"].as_u64().unwrap_or(0),
        cursor: doc["cursor"].as_u64().unwrap_or(0),
        ..Kept::default()
    };
    for key in doc["said"].as_array().into_iter().flatten() {
        if let Some(key) = key.as_str() {
            kept.said.push_back(key.to_string());
        }
    }
    for r in doc["pending"].as_array().into_iter().flatten() {
        let seq = r["seq"].as_u64().unwrap_or(0);
        // A record at or below the cursor was taken before whatever killed the last run: the
        // file was written after the send, and a replay of it would be the duplicate to avoid.
        if seq <= kept.cursor {
            continue;
        }
        kept.next = kept.next.max(seq);
        kept.pending.push_back(Record {
            seq,
            key: r["key"].as_str().unwrap_or_default().to_string(),
            note: r["note"].clone(),
        });
    }
    kept
}

/// Write the place through a temp name and a rename, so a bridge killed mid-write leaves the old
/// one rather than half of a new one. `false` is a place this process could not keep.
fn write(path: &Path, g: &Kept) -> bool {
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let doc = json!({
        "next": g.next,
        "cursor": g.cursor,
        "said": g.said.iter().collect::<Vec<_>>(),
        "pending": g.pending.iter().map(|r| json!({
            "seq": r.seq,
            "key": r.key,
            "note": r.note,
        })).collect::<Vec<_>>(),
    });
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let tmp = path.with_file_name(format!("{name}.tmp{}", std::process::id()));
    if std::fs::write(&tmp, doc.to_string()).is_err() {
        return false;
    }
    if std::fs::rename(&tmp, path).is_err() {
        let _ = std::fs::remove_file(&tmp);
        return false;
    }
    true
}

/// The push rule's own tests: a layer on a table (so no engine is built), and the binary's built-in
/// layer through the real one - the two halves of *the rule is a layer* and *with no layer it is
/// today's*.
#[cfg(test)]
mod rules_tests {
    use super::*;
    use crate::plugins::testing::Answers;
    use std::collections::BTreeMap;
    use std::path::PathBuf;

    /// A directory of its own per test, removed when it ends.
    struct Dir(PathBuf);

    impl Dir {
        fn new(tag: &str) -> Dir {
            let p = std::env::temp_dir()
                .join(format!("letibot-bridge-rule-{tag}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&p);
            std::fs::create_dir_all(&p).unwrap();
            Dir(p)
        }
    }

    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// One layer answering `push_channel` with `answer`, loaded by a table instead of an engine.
    fn layer(dir: &Dir, answer: Option<&str>) -> Arc<Stack> {
        let one = dir.0.join("push");
        std::fs::create_dir_all(&one).unwrap();
        std::fs::write(
            one.join("plugin.toml"),
            "name = \"push\"\npurpose = \"a test's push rule\"\nhooks = [\"push_channel\"]\n\
             capabilities = []\ncontract = 1\n",
        )
        .unwrap();
        std::fs::write(one.join("plugin.wasm"), b"a table, not a module").unwrap();
        let mut table = BTreeMap::new();
        table.insert("push_channel".to_string(), answer.map(str::to_string));
        let stack = Stack::discover(
            Some(&dir.0),
            None,
            None,
            Arc::new(Answers {
                table,
                traps: false,
            }),
        );
        assert!(stack.failures().is_empty(), "{:?}", stack.failures());
        Arc::new(stack)
    }

    /// The rule this hook exists for. A layer may reword an ask and a failure and may not take either
    /// away - the refusal is the contract's, and the notification goes in the bridge's own words.
    #[test]
    fn a_push_layer_cannot_suppress_an_ask() {
        let dir = Dir::new("ask");
        let rules = Rules::with(layer(&dir, Some("{\"push\":false}")));
        for event in ["ask", "failed"] {
            let at = At {
                event,
                session: "s-1",
                room: None,
                to: None,
                text: "leticode `s-1` asks (bash): run the suite",
                native: true,
            };
            let decision = rules.decide(&at);
            assert!(decision.push, "a `{event}` is not a layer's to silence");
            assert_eq!(decision.text, at.text, "the bridge's own words stand");
            // The same event with words of the layer's: pushed, and saying them.
            let reworded = Rules::with(layer(&dir, Some("{\"push\":true,\"text\":\"read me\"}")));
            let said = reworded.decide(&At { event, ..at });
            assert_eq!(said.text, "read me");
        }
        // And every other event that layer silences is silenced: it is a rule, not a broken layer.
        let quiet = rules.decide(&At {
            event: "turn_ended",
            session: "s-1",
            room: None,
            to: None,
            text: "leticode `s-1` ended its turn",
            native: true,
        });
        assert!(!quiet.push);
    }

    /// The same layer, trapping every call - the fail-closed half of the contract, and the one a
    /// bridge must say something about.
    fn trapping(dir: &Dir) -> Arc<Stack> {
        let one = dir.0.join("push");
        std::fs::create_dir_all(&one).unwrap();
        std::fs::write(
            one.join("plugin.toml"),
            "name = \"push\"\npurpose = \"a test's push rule\"\nhooks = [\"push_channel\"]\n\
             capabilities = []\ncontract = 1\n",
        )
        .unwrap();
        std::fs::write(one.join("plugin.wasm"), b"a table, not a module").unwrap();
        let stack = Stack::discover(
            Some(&dir.0),
            None,
            None,
            Arc::new(Answers {
                table: BTreeMap::from([("push_channel".to_string(), None)]),
                traps: true,
            }),
        );
        assert!(stack.failures().is_empty(), "{:?}", stack.failures());
        Arc::new(stack)
    }

    /// One broken layer is one line however many events meet it, since stderr is a client's log.
    /// The identity is the layer, the hook and the reason, so a different reason is news again.
    #[test]
    fn the_bridge_says_a_repeated_refusal_once() {
        let dir = Dir::new("repeated");
        let rules = Rules::with(trapping(&dir));
        let at = At {
            event: "turn_ended",
            session: "s-1",
            room: None,
            to: None,
            text: "leticode `s-1` ended its turn",
            native: true,
        };
        for _ in 0..3 {
            assert!(
                rules.decide(&at).push,
                "a broken layer loses no push, however many times it breaks"
            );
        }
        // This test's own fixture and no other: the queue is the process's, and the tests beside
        // this one break layers of their own.
        let mine: Vec<String> = crate::refusals::said()
            .into_iter()
            .filter(|said| said.contains("letibot-bridge-rule-repeated-"))
            .collect();
        assert_eq!(mine.len(), 1, "said once, not once per push: {mine:?}");
        assert!(mine[0].contains("`push_channel`"), "{}", mine[0]);
        assert!(mine[0].contains("trapped"), "and why: {}", mine[0]);
    }

    /// A layer that passes, traps or answers nonsense is the bridge's own rule: a channel that goes
    /// quiet because a layer broke is a session nobody hears.
    #[test]
    fn a_broken_layer_loses_no_push() {
        let dir = Dir::new("broken");
        for rules in [
            Rules::with(layer(&dir, None)),
            Rules::with(layer(&dir, Some("not json at all"))),
            Rules::with(layer(&dir, Some("{}"))),
        ] {
            let at = At {
                event: "turn_ended",
                session: "s-1",
                room: None,
                to: None,
                text: "leticode `s-1` ended its turn",
                native: true,
            };
            let decision = rules.decide(&at);
            assert!(decision.push);
            assert_eq!(decision.text, at.text);
        }
    }

    /// The binary's own push layer, through the real engine - one module, not the whole table: what
    /// `install` does for all of them, for the one layer this rule is.
    fn builtin_push() -> Arc<Stack> {
        let mut stack = Stack::discover(None, None, None, Arc::new(crate::plugins::RanoLoader));
        let layer = letibot_builtins::table()
            .iter()
            .find(|b| b.name == "push")
            .expect("the binary carries a push layer");
        stack
            .register_builtin_bytes(layer.name, layer.manifest, layer.wasm)
            .expect("the built-in push layer loads");
        Arc::new(stack)
    }

    /// Only the addressed ones, as the rule it became: the built-in layer says the bridge's own
    /// answer, and a bridge with no layer at all says the same two things.
    #[test]
    fn addressed_only_is_a_push_rule() {
        let me = crate::rooms::handle();
        let frame = |to: Option<&str>, text: &str| json!({"seq": 1, "room": "host", "kind": "session", "author": "s-a", "to": to, "text": text, "refs": []});
        let passing = frame(Some("s-b"), "the gate is red on wait_jobs");
        let mine = frame(Some(&me), "build is green");
        let mention = frame(None, &format!("@{me} have a look"));

        let rules = Rules::with(builtin_push());
        assert!(
            !room_push(&rules, &passing, false).push,
            "a line that names somebody else is not a wake"
        );
        let pushed = room_push(&rules, &mine, true);
        assert!(pushed.push);
        assert!(pushed.text.contains("build is green"), "{}", pushed.text);
        assert!(
            room_push(&rules, &mention, true).push,
            "an @-mention names the seat"
        );

        // Installing the built-in moves nothing: no layer and the built-in agree, which is what a
        // bottom of the stack that is today's behaviour means.
        let native = Rules::none();
        for (m, names_you) in [(&passing, false), (&mine, true), (&mention, true)] {
            assert_eq!(
                room_push(&native, m, names_you).push,
                room_push(&rules, m, names_you).push,
                "{}",
                m["text"]
            );
        }
    }

    /// A note that names the seat is addressed, not passing. The room crate's `Message::reach` is
    /// the one rule: `Fyi` is passing only when it names nobody.
    #[test]
    fn a_named_fyi_reaches_a_push_layer_as_addressed() {
        let me = crate::rooms::handle();
        let note = |text: &str| {
            json!({"seq": 1, "ts": 0, "room": "host", "kind": "session", "author": "s-a",
                   "to": null, "text": text, "refs": [{"kind": "say", "id": "fyi"}]})
        };
        let mine = note(&format!("@{me} the deploy moves to friday"));
        let other = note("the deploy moves to friday");

        // The word the layer decides on.
        assert_eq!(crate::rooms::reach(&mine, true), "addressed");
        assert_eq!(crate::rooms::reach(&other, false), "passing");

        let rules = Rules::with(builtin_push());
        let pushed = room_push(&rules, &mine, true);
        assert!(
            pushed.push,
            "a named fyi reaches a push layer as addressed, and the layer pushes it"
        );
        assert!(
            pushed.text.contains("the deploy moves to friday"),
            "{}",
            pushed.text
        );
        assert!(
            !room_push(&rules, &other, false).push,
            "an fyi that names nobody still passes by"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::sync::mpsc::{Receiver, channel};

    /// A directory of its own per test, removed when it ends.
    struct TempDir(PathBuf);

    impl TempDir {
        fn new(tag: &str) -> TempDir {
            let p = std::env::temp_dir().join(format!("letibot-push-{tag}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&p);
            std::fs::create_dir_all(&p).unwrap();
            TempDir(p)
        }
        fn file(&self) -> PathBuf {
            self.0.join("s-test.push")
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn note(text: &str) -> Value {
        json!({ "params": { "content": text } })
    }

    /// Everything the channel has for the client, and nothing after a quiet second.
    fn took(rx: &Receiver<Value>) -> Vec<String> {
        let mut out = Vec::new();
        while let Ok(v) = rx.recv_timeout(Duration::from_millis(300)) {
            out.push(v["params"]["content"].as_str().unwrap_or("").to_string());
        }
        out
    }

    #[test]
    fn a_repeated_early_answer_rests_out_its_tick() {
        let now = Instant::now();
        let deadline = now + TICK;
        // The ask nobody answers: `wait` returns it at once on every pass.
        assert_eq!(
            rest(Some("ask:7"), Some("ask:7"), deadline, now),
            Some(TICK)
        );
        // News, a timeout, or a pass that already used its tick goes straight on.
        assert_eq!(rest(Some("ask:7"), Some("ask:8"), deadline, now), None);
        assert_eq!(rest(None, Some("ask:7"), deadline, now), None);
        assert_eq!(rest(Some("ask:7"), None, deadline, now), None);
        assert_eq!(rest(Some("ask:7"), Some("ask:7"), deadline, deadline), None);
    }

    #[test]
    fn a_pass_that_learns_nothing_backs_off_to_a_tick() {
        let none = Duration::ZERO;
        assert_eq!(floor(0, none), Some(MIN_PASS));
        assert_eq!(floor(1, none), Some(MIN_PASS * 2));
        assert_eq!(floor(2, none), Some(MIN_PASS * 4));
        assert_eq!(floor(4, none), Some(TICK));
        assert_eq!(floor(u32::MAX, none), Some(TICK));
        // A pass that already took its floor, by waiting or by resting, goes straight on.
        assert_eq!(floor(0, MIN_PASS), None);
        assert_eq!(floor(9, TICK), None);
        assert_eq!(floor(0, MIN_PASS / 2), Some(MIN_PASS / 2));
    }

    #[test]
    fn one_event_is_one_message_and_the_same_key_again_is_silent() {
        let dir = TempDir::new("once");
        let out = Outbox::at(dir.file());
        let (tx, rx) = channel();
        out.attach(tx);
        assert!(out.record("end:a", note("first")));
        assert!(!out.record("end:a", note("first")));
        assert_eq!(took(&rx), vec!["first".to_string()]);
        assert_eq!(out.cursor(), 1, "the client took the one record");
        assert_eq!(out.waiting(), 0);
    }

    #[test]
    fn what_happens_while_no_client_reads_is_said_once_when_one_comes_back() {
        let dir = TempDir::new("down");
        let out = Outbox::at(dir.file());
        assert!(out.record("end:a", note("first")));
        assert!(out.record("idle::1", note("second")));
        assert_eq!(out.waiting(), 2, "nothing was handed to anybody yet");
        let (tx, rx) = channel();
        out.attach(tx);
        assert_eq!(
            took(&rx),
            vec!["first".to_string(), "second".to_string()],
            "the backlog goes oldest first"
        );
        assert_eq!(out.waiting(), 0);
    }

    #[test]
    fn a_client_that_went_away_keeps_what_it_did_not_take() {
        let dir = TempDir::new("gone");
        let out = Outbox::at(dir.file());
        let (tx, rx) = channel();
        out.attach(tx);
        drop(rx);
        assert!(out.record("end:a", note("first")));
        assert_eq!(out.waiting(), 1, "a send into a closed channel keeps it");
        let (tx, rx) = channel();
        out.attach(tx);
        assert_eq!(took(&rx), vec!["first".to_string()]);
        assert_eq!(out.waiting(), 0);
    }

    #[test]
    fn a_restart_says_nothing_it_already_said() {
        let dir = TempDir::new("restart");
        let first = Outbox::at(dir.file());
        let (tx, rx) = channel();
        first.attach(tx);
        assert!(first.record("end:a", note("first")));
        assert_eq!(took(&rx), vec!["first".to_string()]);
        drop(first);

        let second = Outbox::at(dir.file());
        assert!(
            !second.record("end:a", note("first")),
            "the file remembers the key"
        );
        let (tx, rx) = channel();
        second.attach(tx);
        assert!(took(&rx).is_empty(), "a restart re-pushed what it said");
        assert_eq!(second.cursor(), 1, "and it resumes where it stopped");
    }

    #[test]
    fn a_restart_owes_what_it_never_delivered() {
        let dir = TempDir::new("owed");
        let first = Outbox::at(dir.file());
        assert!(first.record("end:a", note("first")));
        drop(first);

        let second = Outbox::at(dir.file());
        let (tx, rx) = channel();
        second.attach(tx);
        assert_eq!(
            took(&rx),
            vec!["first".to_string()],
            "the record a killed bridge never handed over is still owed"
        );
    }

    #[test]
    fn work_open_is_named_and_its_change_is_a_second_event() {
        let jobs = vec!["j1".to_string(), "j2".to_string()];
        let (key, note) = idle_event("leticode `s` (/w)", "s", &jobs, 3).expect("work open");
        assert_eq!(key, "idle:j1,j2:3");
        let content = note["params"]["content"].as_str().unwrap_or("");
        assert!(
            content.contains("j1, j2") && content.contains("3 open todo rows"),
            "{content}"
        );
        assert_eq!(note["params"]["meta"]["event"], "idle_with_work");
        assert_eq!(note["params"]["meta"]["jobs"][1], "j2");
        assert!(
            idle_event("w", "s", &[], 0).is_none(),
            "a session with nothing open is not news"
        );
        let (changed, _) = idle_event("w", "s", &jobs[..1], 3).expect("one job left");
        assert_ne!(changed, key, "a job ending changes what is open");
    }

    #[test]
    fn a_job_end_names_the_job_its_state_and_when() {
        let e = Entry {
            cursor: 7,
            kind: "job",
            state: "ended",
            name: "j9".into(),
            code: String::new(),
            text: "exited 0".into(),
            ms: Some(41_000),
            reset_ms: None,
        };
        let (key, note) = job_event("leticode `s` (/w)", "s", &e);
        assert_eq!(key, "job-end:j9:exited 0");
        assert_eq!(note["params"]["meta"]["event"], "job_ended");
        assert_eq!(note["params"]["meta"]["session"], "s");
        assert_eq!(note["params"]["meta"]["job"], "j9");
        assert_eq!(note["params"]["meta"]["state"], "exited 0");
        let content = note["params"]["content"].as_str().unwrap_or("");
        assert!(
            content.contains("j9") && content.contains("41s"),
            "{content}"
        );
    }

    /// A held job that was killed did not finish. The channel's notice says so, because a reader of the
    /// channel reads `killed by …` the way the model read it: as an ending.
    #[test]
    fn a_killed_jobs_channel_notice_says_its_output_is_partial() {
        let with = |state: &str| Entry {
            cursor: 7,
            kind: "job",
            state: "ended",
            name: "j83627".into(),
            code: String::new(),
            text: state.into(),
            ms: Some(600_000),
            reset_ms: None,
        };
        for state in [
            "killed by its deadline",
            "killed by the dead check — no output and no CPU progress",
        ] {
            let (_, note) = job_event("leticode `s` (/w)", "s", &with(state));
            let content = note["params"]["content"].as_str().unwrap_or("");
            assert!(content.contains("j83627"), "{content}");
            assert!(
                content.contains("its output is partial"),
                "`{state}` is not a finish: {content}"
            );
            assert!(content.contains("job_extend"), "{content}");
        }
        // And a job that really ended says nothing of the kind.
        let (_, done) = job_event("leticode `s` (/w)", "s", &with("exited 0"));
        let content = done["params"]["content"].as_str().unwrap_or("");
        assert!(!content.contains("its output is partial"), "{content}");
    }
}

/// The routing rule of `run`: a card asked of another seat is not this channel's news.
#[cfg(test)]
mod seat_route_tests {
    use super::*;

    fn ask_from(from: Option<&str>) -> Ask {
        Ask {
            req_id: "seat-ask:lab2x1/cc-x:1".into(),
            kind: "question".into(),
            call_id: None,
            tool: String::new(),
            summary: "which name for the pane?".into(),
            target: String::new(),
            access: String::new(),
            options: Vec::new(),
            options_note: String::new(),
            choices: vec!["pane".into()],
            deadline: None,
            from: from.map(str::to_string),
        }
    }

    /// The relayed seat ask names its addressee: it reaches that seat's bridge and no
    /// other. A person-shaped `from` is one seat too.
    #[test]
    fn a_seat_ask_reaches_only_the_seat_it_was_asked_of() {
        assert!(ask_routes_here(
            &ask_from(Some("lab2x1/cc-mine")),
            "lab2x1/cc-mine"
        ));
        assert!(!ask_routes_here(
            &ask_from(Some("lab2x1/cc-someone-else")),
            "lab2x1/cc-mine"
        ));
        assert!(!ask_routes_here(
            &ask_from(Some("pk@lab2x1")),
            "lab2x1/cc-mine"
        ));
    }

    /// A child's card, a session id, and a card with no `from` at all: none of them names
    /// a seat, so every head holding the session is still told - the shape of every ask
    /// that worked before the relay existed, and the shape the report was not about.
    #[test]
    fn a_card_that_names_no_seat_still_reaches_every_seat_holding_it() {
        assert!(ask_routes_here(
            &ask_from(Some("s-1798-agent-3")),
            "lab2x1/cc-mine"
        ));
        assert!(ask_routes_here(&ask_from(Some("s-1798")), "lab2x1/cc-mine"));
        assert!(ask_routes_here(&ask_from(None), "lab2x1/cc-mine"));
    }
}

/// The quiet rule of `run`: a turn that only re-armed the same wait is not said twice.
#[cfg(test)]
mod rewait_tests {
    use super::*;

    /// The same sentence typed twice with different spacing is one sentence; a word
    /// moved is news.
    #[test]
    fn the_rewait_folding_keeps_words_and_drops_spacing() {
        assert_eq!(
            end_words("Still  waiting\n on j113."),
            end_words("Still waiting on j113.")
        );
        assert_ne!(
            end_words("Still waiting on j113."),
            end_words("j113 ended.")
        );
    }

    /// The re-wait reading: the same words over the same open work, with nothing said
    /// between, is the same wait said again. Any of the three changing is news.
    #[test]
    fn the_same_turn_end_over_unchanged_work_is_the_same_wait() {
        let jobs: Vec<String> = Vec::new();
        let last = (end_words("Still waiting on j113."), jobs.clone(), 0usize);
        let words = end_words("Still waiting on j113.");
        assert!(rewaits(Some(&last), false, &words, &jobs, 0));
        // The first turn-end has nothing to be a repeat of.
        assert!(!rewaits(None, false, &words, &jobs, 0));
        // A word changed: news.
        assert!(!rewaits(
            Some(&last),
            false,
            &end_words("j113 ended."),
            &jobs,
            0
        ));
        // The open work moved since the last said turn-end: news, in either shape.
        assert!(!rewaits(
            Some(&last),
            false,
            &words,
            &["j113".to_string()],
            0
        ));
        assert!(!rewaits(Some(&last), false, &words, &jobs, 3));
        // And anything else the channel said in between makes the next end news, whatever
        // it says.
        assert!(!rewaits(Some(&last), true, &words, &jobs, 0));
    }
}
