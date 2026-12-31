//! Metrics and operator feedback: the event row and the one way to send one.
//! One append-only row per observation goes into `metrics.db`, never the shared store.
//! `emit` never blocks or touches SQL: a bounded channel, and a full one drops and counts.

use std::cell::RefCell;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, SyncSender, TrySendError, sync_channel};

pub use serde_json::Value;

#[cfg(feature = "store")]
pub mod stats;
#[cfg(feature = "store")]
pub mod store;

/// Every kind this tree writes - `docs/metrics.md` vocabulary, dotted.
pub mod kind {
    /// A turn began. Written with the turn's end (see the harness's `instruments`), stamped
    /// with the moment it began. `name` = the door; n1/n2/n3 = fill tokens, window, rounds.
    pub const TURN_START: &str = "turn.start";
    /// A turn ended. `name` = model; `outcome` = how; n = prompt / cached / output tokens.
    pub const TURN_END: &str = "turn.end";
    /// One model request. `name` = model; `outcome` = finish reason; n = prompt / cached /
    /// output; `attrs.ttfb_ms` the time to the first token.
    pub const ROUND: &str = "round";
    /// A background warm-up of a door's prompt cache after a switch: `name` = model;
    /// `outcome` = warm / cancelled / failed; n = prompt / cached / output tokens.
    pub const WARM: &str = "warm";
    /// One tool call. `name` = tool; n = inline bytes / full bytes / memory peak KiB.
    pub const TOOL_CALL: &str = "tool.call";
    /// One call to a search source behind `web_search`. `name` = source (`brave` or
    /// `deepseek`); `outcome` = `ok` / `empty` / `refused` / `transport`; n1 = hits,
    /// n2 = considered; `attrs.cost_micros_usd` where the source bills per call.
    pub const SEARCH_CALL: &str = "search.call";
    /// A job's or a child's end reaching the model. `name` = what; `outcome` = how.
    pub const DELIVERY: &str = "delivery";
    /// A between-turns wake. `name` = the first cause; `outcome` = `ran` / `empty`.
    pub const WAKE: &str = "wake";
    /// A plan check sent. `attrs.row` names the row; the follow-up says if it was touched.
    pub const NAG: &str = "nag";
    /// Whether the turn after a nag touched the row it named - a second, small row, keyed by
    /// the nag's turn, because the answer is only known a turn later.
    pub const NAG_FOLLOWUP: &str = "nag.followup";
    /// A compaction. n = before / after (shown unit); `attrs` carry the ledger unit, the two sent
    /// lengths, and the six parts of the prompt that sum to `sent_after`.
    pub const COMPACTION: &str = "compaction";
    /// The wait from a session's context wall to the token that answered it: `name` = the door,
    /// `outcome` = `answered` / `unanswered`; n1 = ms from the wall to the first token (or the
    /// turn's end), n2 = ms folding, n3 = the answering round's own time to first token.
    pub const WINDOW_FULL_TTFT: &str = "window_full.ttft";
    /// One summarised chunk of a rolling fold. Reserved for L1 and written by tests only now:
    /// `name` = the door; `outcome` = `ok` / `failed`; n = prompt / generated / chunk tokens.
    pub const CHUNK_SUMMARY: &str = "chunk_summary";
    /// A cache-preserving swap of the resident history. Reserved for L1 and written by tests only
    /// now: `name` = the door; `outcome` = `warm` / `cold` / `fold-fallback`; n = resident before /
    /// after / delta tokens.
    pub const SWAP: &str = "swap";
    /// One model endpoint's outage, once its ladder is over: `name` = the host, `outcome` =
    /// `answered` / `gave_up` / `moved` - the last is the session going to another door while this
    /// one was still being retried, which is not this host's failure to answer - n1 = the failed
    /// attempts, `dur_ms` = how long it was out. The line that counts a retry is withdrawn from the
    /// screen, so this is where the count lives.
    /// A delta-turn door's request: hit, resend_full, or full and why.
    pub const DELTA_TURN: &str = "delta.turn";
    /// A request a door held in its own queue. `name` = the door; `outcome` = answered / stalled /
    /// failed; n = queued ms / restore ms / max position; `attrs.seat_ms` from head to seat.
    pub const QUEUE_WAIT: &str = "queue.wait";
    pub const RETRY: &str = "model.retry";
    /// A turn stopped at the context wall. n = resident / window / rounds.
    pub const WALL: &str = "wall";
    /// The "my context is full", judged. n = resident / window / score×1000.
    pub const CONTEXT_CLAIM: &str = "context.claim";
    /// A command's wait on the worker. n1 = queued ms, n2 = queue depth.
    pub const WORKER_CMD: &str = "worker.cmd";
    /// An idle pass on the worker that took more than 250 ms.
    pub const WORKER_PASS: &str = "worker.pass";
    /// The daemon's memory. n = rss MiB / heap live MiB / heap peak MiB.
    pub const MEM_SAMPLE: &str = "mem.sample";
    /// A hub warning, by code. `outcome` = its class.
    pub const WARNING: &str = "warning";
    /// An operator's command, as the hub saw it issued.
    pub const OPERATOR_ACTION: &str = "operator.action";
    /// A subagent's state change, as the hub saw it.
    pub const SUBAGENT: &str = "subagent";
    /// A background job settled, as the hub saw it.
    pub const JOB: &str = "job";
    /// A decision answered (operator, oracle, timeout).
    pub const DECISION_ANSWER: &str = "decision.answer";
    /// A queue entry moved (pointer; `queue_transition` in the store stays the record).
    pub const QUEUE_MOVE: &str = "queue.move";
    /// The operator's mark. `name` = `good` / `bad` / `note`.
    pub const FEEDBACK: &str = "operator.feedback";
    /// A `web_fetch` fallback call to DeepSeek's Fetch API: `name` = `deepseek`, `outcome` =
    /// `ok` / `failed`; n1 = 1 per call; attrs `cost_micros_usd` on a successful fetch.
    pub const WEB_FETCH_FALLBACK: &str = "web_fetch.fallback";
    /// The writer's own health: events dropped on a full channel since the last report.
    pub const DROPPED: &str = "metrics.dropped";
    /// A key the writer is holding back: one repeating event over its per-second budget.
    /// `name` is the suppressed kind, n1 the events held back in that second, n2 the
    /// events seen in it; `attrs.key` is `session|kind|name|outcome`.
    pub const SUPPRESSED: &str = "metrics.suppressed";
}

/// The wall clock, in milliseconds - the unit of `ts_ms`.
pub fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// This image's start, in nanoseconds since the epoch, read once per process. What an id counts
/// from when it has to stay unique for longer than the process that minted it: head-api files the
/// cards it has answered by `(session, req_id)` and outlives the daemon that raised them, so an id
/// built off a counter that restarts at 1 reads as one already answered and the person is never
/// asked. A later daemon reads a later start, so its numbers begin above the earlier one's; a
/// re-exec is a new image and reads its own. The two families that count from here are the gate's
/// `adj-` request ids and a question's `q-` ids.
pub fn start_ns() -> u64 {
    static START_NS: OnceLock<u64> = OnceLock::new();
    *START_NS.get_or_init(|| {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos() as u64)
            .unwrap_or(0)
    })
}

/// One observation, a row of `event` before it is written. `daemon` and `build` are the
/// writer's, filled once per row from what `store::start` was given; `root_id` may be
/// `None`, and the writer fills it from the tree `session_parent` taught it.
#[derive(Debug, Clone, PartialEq)]
pub struct Event {
    /// The moment of the observation, not of the write - a batch lands up to a second later.
    pub ts_ms: u64,
    pub dur_ms: Option<u64>,
    pub session_id: Option<String>,
    pub root_id: Option<String>,
    pub transcript_id: Option<String>,
    pub turn_id: Option<String>,
    pub round: Option<u32>,
    pub kind: &'static str,
    pub name: Option<String>,
    pub outcome: Option<String>,
    /// The kind's three headline numbers - `SUM`-able without parsing JSON.
    pub n: [Option<i64>; 3],
    /// The rest of the kind's fields. Small, and no content unless the kind is named in
    /// `[metrics] snippets` (then `snippet` survives the writer; otherwise it is stripped).
    pub attrs: Vec<(&'static str, Value)>,
}

impl Event {
    /// A row of `kind`, stamped now.
    pub fn new(kind: &'static str) -> Event {
        Event {
            ts_ms: now_ms(),
            dur_ms: None,
            session_id: None,
            root_id: None,
            transcript_id: None,
            turn_id: None,
            round: None,
            kind,
            name: None,
            outcome: None,
            n: [None; 3],
            attrs: Vec::new(),
        }
    }

    pub fn at(mut self, ts_ms: u64) -> Event {
        self.ts_ms = ts_ms;
        self
    }

    pub fn dur(mut self, ms: u64) -> Event {
        self.dur_ms = Some(ms);
        self
    }

    /// The session, when there is one. An empty id is no id.
    pub fn session(mut self, id: &str) -> Event {
        self.session_id = (!id.is_empty()).then(|| id.to_string());
        self
    }

    pub fn transcript(mut self, id: &str) -> Event {
        self.transcript_id = (!id.is_empty()).then(|| id.to_string());
        self
    }

    /// The turn and the 0-based round within it. An empty turn id is no turn.
    pub fn turn(mut self, id: &str, round: Option<u32>) -> Event {
        self.turn_id = (!id.is_empty()).then(|| id.to_string());
        self.round = round;
        self
    }

    pub fn name(mut self, name: impl Into<String>) -> Event {
        self.name = Some(name.into());
        self
    }

    pub fn outcome(mut self, outcome: impl Into<String>) -> Event {
        self.outcome = Some(outcome.into());
        self
    }

    pub fn n1(mut self, v: u64) -> Event {
        self.n[0] = Some(v as i64);
        self
    }

    pub fn n2(mut self, v: u64) -> Event {
        self.n[1] = Some(v as i64);
        self
    }

    pub fn n3(mut self, v: u64) -> Event {
        self.n[2] = Some(v as i64);
        self
    }

    pub fn attr(mut self, key: &'static str, v: impl Into<Value>) -> Event {
        self.attrs.push((key, v.into()));
        self
    }

    /// An attribute only when there is one - so a site never writes `null`s it would have to
    /// explain.
    pub fn attr_opt<V: Into<Value>>(self, key: &'static str, v: Option<V>) -> Event {
        match v {
            Some(v) => self.attr(key, v),
            None => self,
        }
    }

    /// The attribute named `key`, if this event has one. For tests and for the writer.
    pub fn get(&self, key: &str) -> Option<&Value> {
        self.attrs.iter().find(|(k, _)| *k == key).map(|(_, v)| v)
    }

    /// [`emit`] this event. The spelling every site uses, so a site is one line.
    pub fn emit(self) {
        emit(self);
    }
}

/// The two shapes rolling compaction reserves for L1. No daemon site calls them yet: they are
/// written by tests only, so the row each one lands as is pinned before the fold that emits it.
pub mod rolling {
    use crate::{Event, Value, kind};

    /// Part of a whole in per-mille, or 0 when the whole is nothing.
    fn per_mille(part: u64, whole: u64) -> u64 {
        part.saturating_mul(1000).checked_div(whole).unwrap_or(0)
    }

    /// Per-cent per level - files, commands, decisions - of what a chunk's summary kept.
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
    pub struct Fidelity {
        pub files: u32,
        pub commands: u32,
        pub decisions: u32,
    }

    impl Fidelity {
        fn value(&self) -> Value {
            let pairs = [
                ("files", self.files),
                ("commands", self.commands),
                ("decisions", self.decisions),
            ];
            Value::Object(
                pairs
                    .into_iter()
                    .map(|(k, n)| (k.to_string(), n.into()))
                    .collect(),
            )
        }
    }

    /// One chunk of a rolling fold, summed and re-read: what it was asked, what it generated, what
    /// the prediction was and what of the chunk's own facts survived the summary.
    #[derive(Debug, Clone, PartialEq)]
    pub struct ChunkSummary {
        pub session: String,
        /// The 0-based chunk's index within the fold.
        pub chunk: u32,
        /// The door that wrote the summary.
        pub door: String,
        pub prompt_tokens: u64,
        pub generated_tokens: u64,
        /// The chunk's own size, the denominator of `realized_per_mille`.
        pub chunk_tokens: u64,
        pub reused_tokens: u64,
        pub wall_ms: u64,
        pub predicted_ms: u64,
        pub preemptions: u32,
        pub fidelity: Fidelity,
        pub forward_misses: u32,
        pub status_misses: u32,
        pub ok: bool,
    }

    impl ChunkSummary {
        /// The row: `chunk_summary`, `name` = door, `outcome` = `ok` / `failed`, n = prompt /
        /// generated / chunk tokens.
        pub fn event(&self) -> Event {
            Event::new(kind::CHUNK_SUMMARY)
                .session(&self.session)
                .dur(self.wall_ms)
                .name(self.door.as_str())
                .outcome(if self.ok { "ok" } else { "failed" })
                .n1(self.prompt_tokens)
                .n2(self.generated_tokens)
                .n3(self.chunk_tokens)
                .attr("chunk", self.chunk)
                .attr(
                    "realized_per_mille",
                    per_mille(self.generated_tokens, self.chunk_tokens),
                )
                .attr("reused_tokens", self.reused_tokens)
                .attr("predicted_ms", self.predicted_ms)
                .attr("preemptions", self.preemptions)
                .attr("fidelity", self.fidelity.value())
                .attr("forward_misses", self.forward_misses)
                .attr("status_misses", self.status_misses)
        }
    }

    /// Which swap the row records: a warm door, a cold door, or the fold it fell back to.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum SwapKind {
        Warm,
        Cold,
        FoldFallback,
    }

    impl SwapKind {
        /// The word the row's `outcome` carries.
        pub fn word(&self) -> &'static str {
            match self {
                SwapKind::Warm => "warm",
                SwapKind::Cold => "cold",
                SwapKind::FoldFallback => "fold-fallback",
            }
        }
    }

    /// A cache-preserving swap of the resident history: what it held before and after, how long the
    /// next first token took against what was predicted, and what it had to re-read or repeat.
    #[derive(Debug, Clone, PartialEq)]
    pub struct Swap {
        pub session: String,
        pub kind: SwapKind,
        pub door: String,
        pub resident_before: u64,
        pub resident_after: u64,
        pub delta_tokens: u64,
        pub ttft_ms: Option<u64>,
        pub predicted_ttft_ms: Option<u64>,
        pub reused_tokens: Option<u64>,
        pub rounds: u32,
        pub rereads: u32,
        pub repeat_calls: u32,
        pub chunks: u32,
    }

    impl Swap {
        /// The row: `swap`, `name` = door, `outcome` = kind, n = resident before / after / delta.
        pub fn event(&self) -> Event {
            Event::new(kind::SWAP)
                .session(&self.session)
                .name(self.door.as_str())
                .outcome(self.kind.word())
                .n1(self.resident_before)
                .n2(self.resident_after)
                .n3(self.delta_tokens)
                .attr_opt("ttft_ms", self.ttft_ms)
                .attr_opt("predicted_ttft_ms", self.predicted_ttft_ms)
                .attr(
                    "realized_per_mille",
                    per_mille(self.resident_after, self.resident_before),
                )
                .attr_opt("reused_tokens", self.reused_tokens)
                .attr("rounds", self.rounds)
                .attr("rereads", self.rereads)
                .attr("repeat_calls", self.repeat_calls)
                .attr("chunks", self.chunks)
        }
    }
}

/// What travels on the channel: a row, or something the writer needs to know.
#[derive(Debug)]
pub enum Msg {
    Event(Box<Event>),
    /// `session`'s parent (`None` for a root), so the writer can fill `root_id`.
    Parent {
        session: String,
        parent: Option<String>,
    },
    /// Write everything before this, then answer - for a test, and for a clean shutdown.
    Flush(SyncSender<()>),
}

/// The bounded channel and its drop counter, the whole of the emitting side. Its own type
/// rather than two statics so the never-blocks property can be tested on a channel nobody
/// drains, without installing anything process-wide.
#[derive(Debug)]
pub struct Emitter {
    tx: SyncSender<Msg>,
    dropped: AtomicU64,
}

/// The size: 8,192 rows is two minutes of a busy daemon's ~60 rows a turn - a writer that
/// has fallen that far behind is not coming back by waiting, and the count says so.
pub const CHANNEL: usize = 8192;

impl Emitter {
    pub fn new(capacity: usize) -> (Emitter, Receiver<Msg>) {
        let (tx, rx) = sync_channel(capacity);
        (
            Emitter {
                tx,
                dropped: AtomicU64::new(0),
            },
            rx,
        )
    }

    /// `try_send`, and a count when it did not go. Never blocks.
    pub fn send(&self, m: Msg) -> bool {
        match self.tx.try_send(m) {
            Ok(()) => true,
            Err(TrySendError::Full(_)) | Err(TrySendError::Disconnected(_)) => {
                self.dropped.fetch_add(1, Ordering::Relaxed);
                false
            }
        }
    }

    pub fn dropped(&self) -> u64 {
        self.dropped.load(Ordering::Relaxed)
    }

    /// Ask the writer to write what it holds, and wait at most `timeout` for it.
    pub fn flush(&self, timeout: std::time::Duration) -> bool {
        let (tx, rx) = sync_channel(1);
        // A flush may wait for room: it is never sent from a hot path.
        if self.tx.send(Msg::Flush(tx)).is_err() {
            return false;
        }
        rx.recv_timeout(timeout).is_ok()
    }
}

static GLOBAL: OnceLock<Emitter> = OnceLock::new();

thread_local! {
    /// A test's capture of what THIS thread emits - see [`capture`].
    static CAPTURE: RefCell<Option<Vec<Event>>> = const { RefCell::new(None) };
}

/// Install the process's emitter. Once: a second call is refused (`false`), because two
/// writers would be two files' worth of one daemon. [`store::start`] is the caller.
pub fn install(e: Emitter) -> bool {
    GLOBAL.set(e).is_ok()
}

/// Is anything listening - a writer, or a test's capture on this thread? A site whose event is
/// costly to build asks first; most do not need to.
pub fn enabled() -> bool {
    GLOBAL.get().is_some() || CAPTURE.with(|c| c.borrow().is_some())
}

/// Send one event. Never blocks, never fails, never writes. See the module header.
pub fn emit(e: Event) {
    let e = CAPTURE.with(|c| match c.borrow_mut().as_mut() {
        Some(v) => {
            v.push(e);
            None
        }
        None => Some(e),
    });
    if let (Some(e), Some(g)) = (e, GLOBAL.get()) {
        g.send(Msg::Event(Box::new(e)));
    }
}

/// Tell the writer whose child a session is, so its rows get the tree's root. Called once
/// per session, where the registry records the parent.
pub fn session_parent(session: &str, parent: Option<&str>) {
    if let Some(g) = GLOBAL.get() {
        g.send(Msg::Parent {
            session: session.to_string(),
            parent: parent.map(str::to_string),
        });
    }
}

/// Events dropped on a full channel since the process started.
pub fn dropped() -> u64 {
    GLOBAL.get().map(Emitter::dropped).unwrap_or(0)
}

/// Write what the writer holds and wait for it, at most `timeout`. `false` when nothing is
/// installed or the writer did not answer in time.
pub fn flush(timeout: std::time::Duration) -> bool {
    GLOBAL.get().is_some_and(|g| g.flush(timeout))
}

/// Run `f` and return what it emitted on this thread - the instruments' tests. Nested
/// captures are not supported; the inner one would steal the outer's events.
pub fn capture<R>(f: impl FnOnce() -> R) -> (R, Vec<Event>) {
    CAPTURE.with(|c| *c.borrow_mut() = Some(Vec::new()));
    let r = f();
    let got = CAPTURE.with(|c| c.borrow_mut().take()).unwrap_or_default();
    (r, got)
}

/// The `#words` in an operator's note - the tags, free vocabulary, counted as written.
/// Lower-cased, trailing punctuation dropped, a bare `#` ignored.
pub fn tags(note: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for w in note.split_whitespace() {
        let Some(t) = w.strip_prefix('#') else {
            continue;
        };
        let t = t
            .trim_end_matches(|c: char| !(c.is_alphanumeric() || c == '-' || c == '_'))
            .to_lowercase();
        if !t.is_empty() && !out.contains(&t) {
            out.push(t);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    /// The emitter never blocks - the never-block rule, asserted on a channel nobody drains:
    /// past its capacity every send returns at once, and each one it could not take is counted.
    #[test]
    fn a_full_channel_drops_and_counts_and_never_blocks() {
        let (e, _rx) = Emitter::new(4);
        let started = Instant::now();
        let sent = (0..1000)
            .filter(|_| e.send(Msg::Event(Box::new(Event::new(kind::ROUND)))))
            .count();
        assert_eq!(sent, 4, "the channel holds exactly its capacity");
        assert_eq!(e.dropped(), 996);
        assert!(
            started.elapsed() < Duration::from_millis(500),
            "a thousand sends into a full channel took {:?} — something waited",
            started.elapsed()
        );
    }

    #[test]
    fn a_closed_writer_is_a_drop_and_not_a_panic() {
        let (e, rx) = Emitter::new(4);
        drop(rx);
        assert!(!e.send(Msg::Event(Box::new(Event::new(kind::ROUND)))));
        assert_eq!(e.dropped(), 1);
    }

    #[test]
    fn a_capture_takes_this_threads_events_and_nothing_else() {
        let ((), got) = capture(|| {
            Event::new(kind::WAKE).name("job").n1(2).emit();
            std::thread::spawn(|| Event::new(kind::WAKE).name("other-thread").emit())
                .join()
                .unwrap();
        });
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].name.as_deref(), Some("job"));
        assert_eq!(got[0].n, [Some(2), None, None]);
        assert!(!CAPTURE.with(|c| c.borrow().is_some()), "the capture ends");
    }

    #[test]
    fn tags_are_the_hash_words_lowercased_once_each() {
        assert_eq!(
            tags("got pulled off by j975 #Distracted, #loop #loop # #slow."),
            vec!["distracted", "loop", "slow"]
        );
        assert!(tags("no tags here").is_empty());
    }

    #[test]
    fn an_empty_id_is_no_id() {
        let e = Event::new(kind::ROUND).session("").turn("", Some(0));
        assert_eq!(e.session_id, None);
        assert_eq!(e.turn_id, None);
    }

    /// The `chunk_summary` shape L1 reserves: every field lands in the slot the view names, the
    /// realized tokens are per-mille of the chunk, and the fidelity is one object per level.
    #[test]
    fn a_chunk_summary_row_pins_every_field() {
        let row = rolling::ChunkSummary {
            session: "s-chunk".into(),
            chunk: 2,
            door: "glm/glm-5.3".into(),
            prompt_tokens: 30_000,
            generated_tokens: 1_500,
            chunk_tokens: 40_000,
            reused_tokens: 25_000,
            wall_ms: 4_200,
            predicted_ms: 3_900,
            preemptions: 1,
            fidelity: rolling::Fidelity {
                files: 92,
                commands: 85,
                decisions: 100,
            },
            forward_misses: 3,
            status_misses: 1,
            ok: true,
        }
        .event();
        assert_eq!(row.kind, kind::CHUNK_SUMMARY);
        assert_eq!(row.name.as_deref(), Some("glm/glm-5.3"));
        assert_eq!(row.outcome.as_deref(), Some("ok"));
        assert_eq!(row.dur_ms, Some(4_200));
        assert_eq!(row.session_id.as_deref(), Some("s-chunk"));
        assert_eq!(row.n, [Some(30_000), Some(1_500), Some(40_000)]);
        assert_eq!(row.get("chunk"), Some(&Value::from(2u64)));
        assert_eq!(row.get("realized_per_mille"), Some(&Value::from(37u64)));
        assert_eq!(row.get("reused_tokens"), Some(&Value::from(25_000u64)));
        assert_eq!(row.get("predicted_ms"), Some(&Value::from(3_900u64)));
        assert_eq!(row.get("preemptions"), Some(&Value::from(1u64)));
        assert_eq!(
            row.get("fidelity"),
            Some(&serde_json::json!({
                "files": 92,
                "commands": 85,
                "decisions": 100,
            }))
        );
        assert_eq!(row.get("forward_misses"), Some(&Value::from(3u64)));
        assert_eq!(row.get("status_misses"), Some(&Value::from(1u64)));

        let failed = rolling::ChunkSummary {
            session: "s-chunk".into(),
            chunk: 0,
            door: "glm/glm-5.3".into(),
            prompt_tokens: 0,
            generated_tokens: 0,
            chunk_tokens: 0,
            reused_tokens: 0,
            wall_ms: 0,
            predicted_ms: 0,
            preemptions: 0,
            fidelity: rolling::Fidelity::default(),
            forward_misses: 0,
            status_misses: 0,
            ok: false,
        }
        .event();
        assert_eq!(failed.outcome.as_deref(), Some("failed"));
        assert_eq!(
            failed.get("realized_per_mille"),
            Some(&Value::from(0u64)),
            "a chunk of nothing divides by nothing"
        );
    }

    /// The `swap` shape L1 reserves: the three resident counts in `n`, the outcome is the kind's
    /// word, and the optional facts are absent rather than invented when there are none.
    #[test]
    fn a_swap_row_pins_every_field() {
        let row = rolling::Swap {
            session: "s-swap".into(),
            kind: rolling::SwapKind::FoldFallback,
            door: "deepseek/deepseek-flash".into(),
            resident_before: 120_000,
            resident_after: 40_000,
            delta_tokens: 80_000,
            ttft_ms: Some(900),
            predicted_ttft_ms: Some(700),
            reused_tokens: Some(300),
            rounds: 4,
            rereads: 1,
            repeat_calls: 2,
            chunks: 3,
        }
        .event();
        assert_eq!(row.kind, kind::SWAP);
        assert_eq!(row.name.as_deref(), Some("deepseek/deepseek-flash"));
        assert_eq!(row.outcome.as_deref(), Some("fold-fallback"));
        assert_eq!(row.session_id.as_deref(), Some("s-swap"));
        assert_eq!(
            row.n,
            [Some(120_000), Some(40_000), Some(80_000)],
            "before, after, delta"
        );
        assert_eq!(row.get("ttft_ms"), Some(&Value::from(900u64)));
        assert_eq!(row.get("predicted_ttft_ms"), Some(&Value::from(700u64)));
        assert_eq!(row.get("realized_per_mille"), Some(&Value::from(333u64)));
        assert_eq!(row.get("reused_tokens"), Some(&Value::from(300u64)));
        assert_eq!(row.get("rounds"), Some(&Value::from(4u64)));
        assert_eq!(row.get("rereads"), Some(&Value::from(1u64)));
        assert_eq!(row.get("repeat_calls"), Some(&Value::from(2u64)));
        assert_eq!(row.get("chunks"), Some(&Value::from(3u64)));

        let words: Vec<&str> = [
            rolling::SwapKind::Warm,
            rolling::SwapKind::Cold,
            rolling::SwapKind::FoldFallback,
        ]
        .iter()
        .map(|k| k.word())
        .collect();
        assert_eq!(words, ["warm", "cold", "fold-fallback"]);
        let bare = rolling::Swap {
            session: "s-swap".into(),
            kind: rolling::SwapKind::Warm,
            door: "glm/glm-5.3".into(),
            resident_before: 0,
            resident_after: 0,
            delta_tokens: 0,
            ttft_ms: None,
            predicted_ttft_ms: None,
            reused_tokens: None,
            rounds: 0,
            rereads: 0,
            repeat_calls: 0,
            chunks: 0,
        }
        .event();
        assert_eq!(bare.outcome.as_deref(), Some("warm"));
        assert_eq!(bare.get("ttft_ms"), None, "an absent fact is absent");
        assert_eq!(bare.get("predicted_ttft_ms"), None);
        assert_eq!(bare.get("reused_tokens"), None);
        assert_eq!(bare.get("realized_per_mille"), Some(&Value::from(0u64)));
    }
}
