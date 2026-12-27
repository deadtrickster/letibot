//! Rolling compaction, level 1: chunk summaries written at batch priority in a session's pauses,
//! and beside a running turn on a door with a batch lane and a seat to spare, and a wall that
//! composes its base from them with no summary turn. Off unless `[rolling_compaction]` or
//! `LETIBOT_ROLLING_COMPACTION` says on; the fold at the wall is today's whenever no chunk is stored.
//!
//! The base a swap leaves is `segments + facts + tail`. Segments the transcript already opens with
//! are carried byte for byte and new ones appended, so the door re-prefills from the first new
//! segment on (`letibot_turn::chunks`).

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use letibot_backend::{MessagesBackend, StreamFlow, TurnRequest};
use letibot_tokencore::store::FoldChunk;
use letibot_transcript::{Speaker, TranscriptItem, UserPart};
use letibot_turn::chunks::{self, Chunk};
use sha2::{Digest, Sha256};

use super::wall::{CompactReport, Cut, ForkTail, Judged, counted, fold_budget};
use super::*;

pub(crate) mod shadow;

/// The shortest idle that counts as a pause: shorter gaps are tool calls.
pub(crate) const PAUSE: Duration = Duration::from_secs(20);

/// How soon a piece in flight is looked for again when no other clock wakes the worker.
const COLLECT_EVERY: Duration = Duration::from_secs(5);

/// How long a refused chunk waits before it is asked again.
pub(crate) const REFUSED_RETRY: Duration = Duration::from_secs(3600);

/// How long a chunk whose request failed waits before it is asked again.
const FAILED_RETRY: Duration = Duration::from_secs(600);

/// Samples of time per generated token kept per door, and how many a prediction needs before it
/// replaces the arithmetic.
const RATE_SAMPLES: usize = 50;
const RATE_TRUSTED: usize = 10;

/// The decode rate a door is assumed to have until it has been measured: a shared self-hosted seat.
const ASSUMED_MS_PER_TOKEN: u64 = 40;

/// `LETIBOT_ROLLING_COMPACTION` in this daemon's environment: `Some` when it forces the switch
/// either way over `leticode.toml`.
pub(crate) fn env_override(value: Option<&str>) -> Option<bool> {
    match value.map(str::trim) {
        Some("1" | "on" | "true" | "yes") => Some(true),
        Some("0" | "off" | "false" | "no") => Some(false),
        _ => None,
    }
}

/// Whether rolling compaction runs: a test's own switch, then the environment, then the user's
/// `[rolling_compaction]` table for this door. Off when none says on.
pub(crate) fn decide(
    forced: Option<bool>,
    env: Option<&str>,
    table: &crate::leticode_config::RollingKeys,
    door: Option<&str>,
) -> bool {
    forced
        .or_else(|| env_override(env))
        .unwrap_or_else(|| door.is_some_and(|d| table.on_for(d)))
}

/// The doors a background piece is running on, box-wide in this process: one piece per door.
fn busy_doors() -> &'static Mutex<HashSet<String>> {
    static BUSY: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();
    BUSY.get_or_init(Default::default)
}

/// Milliseconds per generated token of the last summary pieces, per door.
fn door_rates() -> &'static Mutex<HashMap<String, VecDeque<u64>>> {
    static RATES: OnceLock<Mutex<HashMap<String, VecDeque<u64>>>> = OnceLock::new();
    RATES.get_or_init(Default::default)
}

fn note_rate(door: &str, wall_ms: u64, generated: u64) {
    if generated == 0 {
        return;
    }
    let mut rates = door_rates().lock().unwrap_or_else(|e| e.into_inner());
    let q = rates.entry(door.to_string()).or_default();
    q.push_back(wall_ms / generated);
    while q.len() > RATE_SAMPLES {
        q.pop_front();
    }
}

/// How long a piece with this output cap is expected to take on this door: the p90 of the measured
/// time per token times the cap, or the assumed rate until the door has enough samples.
pub(crate) fn predicted_ms(door: &str, cap: u32) -> u64 {
    let rates = door_rates().lock().unwrap_or_else(|e| e.into_inner());
    let per_token = match rates.get(door) {
        Some(q) if q.len() >= RATE_TRUSTED => {
            let mut v: Vec<u64> = q.iter().copied().collect();
            v.sort_unstable();
            v[(v.len() * 9 / 10).min(v.len() - 1)]
        }
        _ => ASSUMED_MS_PER_TOKEN,
    };
    per_token.saturating_mul(u64::from(cap))
}

/// Whether a piece predicted to take `predicted` fits a pause that has lasted `idle`: of the past
/// pauses that got this far, at least half went on for the piece's length. Fewer than four pauses
/// on record are not judged, and a pause longer than all of them is taken.
pub(crate) fn hideable(gaps: &[Duration], idle: Duration, predicted: Duration) -> bool {
    if gaps.len() < 4 {
        return true;
    }
    let got_here = gaps.iter().filter(|g| **g > idle).count();
    let went_on = gaps.iter().filter(|g| **g > idle + predicted).count();
    went_on * 2 >= got_here
}

/// The chunk items' fingerprint: a later fork that renumbers items cannot reuse a record.
pub(crate) fn items_hash(items: &[TranscriptItem]) -> String {
    let mut h = Sha256::new();
    for item in items {
        h.update(serde_json::to_vec(item).unwrap_or_default());
        h.update([0u8]);
    }
    format!("{:x}", h.finalize())
}

fn text_hash(text: &str) -> String {
    format!("{:x}", Sha256::digest(text.as_bytes()))
}

/// How many rounds after a swap its row waits for, counting re-reads and repeated calls.
pub(crate) const WATCH_ROUNDS: usize = 10;

/// A swap whose row is held until the rounds after it show whether the record hid something: a
/// file read again that was read before, a call made again exactly as before.
struct SwapWatch {
    transcript_id: String,
    at: usize,
    files: HashSet<String>,
    calls: HashSet<String>,
    counts: (usize, usize, usize),
    before: u64,
    after: u64,
    tail: u64,
    chunks: usize,
    /// What the swap did with the shadow, and the first token of the round after it.
    shadow: shadow::Swapped,
    ttft_ms: Option<u64>,
    /// The first round's prompt not served from cache: what the swap cost the door.
    tail_tokens: Option<u64>,
}

/// Rounds, re-reads and repeated calls in `after`, up to [`WATCH_ROUNDS`] rounds. A re-read is a
/// read of a file read before the swap; a repeat is a call identical to one made before it.
pub(crate) fn watch_counts(
    after: &[TranscriptItem],
    files: &HashSet<String>,
    calls: &HashSet<String>,
) -> (usize, usize, usize) {
    let (mut rounds, mut rereads, mut repeats) = (0usize, 0usize, 0usize);
    for item in after {
        let TranscriptItem::Assistant { tool_calls, .. } = item else {
            continue;
        };
        if rounds == WATCH_ROUNDS {
            break;
        }
        rounds += 1;
        for c in tool_calls {
            if calls.contains(&format!("{}\u{0}{}", c.name, c.arguments)) {
                repeats += 1;
            }
            let args: serde_json::Value = serde_json::from_str(&c.arguments).unwrap_or_default();
            let path = ["path", "file_path", "file"]
                .iter()
                .find_map(|k| args.get(*k).and_then(|v| v.as_str()));
            let reads = c.name.contains("read") || c.name.contains("view");
            let shell_read = args
                .get("command")
                .and_then(|v| v.as_str())
                .filter(|cmd| {
                    let first = cmd.split_whitespace().next().unwrap_or("");
                    matches!(
                        first,
                        "cat" | "head" | "tail" | "sed" | "less" | "grep" | "rg"
                    )
                })
                .is_some_and(|cmd| files.iter().any(|f| cmd.contains(f.as_str())));
            if (reads && path.is_some_and(|p| files.contains(p))) || shell_read {
                rereads += 1;
            }
        }
    }
    (rounds, rereads, repeats)
}

/// The harness's rolling state: the piece in flight, the session's pauses, and what was refused.
#[derive(Default)]
pub(crate) struct Rolling {
    running: Option<Running>,
    /// A second ask for a record the gate sent back, waiting for the next pause.
    reask: Option<Job>,
    /// When the session last went idle; `None` while a turn runs.
    idle_since: Option<Instant>,
    /// When the worker must look again: a session with no other clock is not looked at otherwise.
    look_at: Option<Instant>,
    /// The session's pauses of at least [`PAUSE`], newest last.
    gaps: VecDeque<Duration>,
    /// Chunks (`transcript`, `item_from`) whose request failed, and when.
    failed: HashMap<(String, usize), Instant>,
    /// How many times in a row a chunk's piece was stopped by a turn.
    preempted: HashMap<(String, usize), u32>,
    /// The door a test or the benchmark runs pieces on, instead of one built from the config.
    pub(crate) door: Option<Arc<dyn MessagesBackend>>,
    /// The switch for this harness alone, over the daemon's: tests and the benchmark.
    pub(crate) forced: Option<bool>,
    /// The last swap, until its row is written.
    watch: Option<SwapWatch>,
    /// The shadow lineage the next swap continues from.
    pub(crate) shadow: shadow::Shadow,
}

struct Running {
    job: Job,
    cancel: Arc<AtomicBool>,
    slot: Arc<Mutex<Option<Answer>>>,
}

impl Drop for Running {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::SeqCst);
    }
}

/// One chunk summary request, owned so it can run off the session's thread.
#[derive(Clone)]
pub(crate) struct Job {
    pub transcript_id: String,
    pub chunk: Chunk,
    pub part: u64,
    pub hash: String,
    pub budget: u64,
    pub cap: u32,
    pub system: String,
    pub tools_json: Vec<String>,
    /// The conversation the summary is asked over: the session's items when it went out.
    pub items: Vec<TranscriptItem>,
    pub instruction: String,
    /// The harness facts the composed base carries beside the segments: what the gate may count
    /// as named without the model writing it.
    pub facts: String,
    /// The record the gate sent back and the sentence naming its gap, on a second ask.
    pub reask: Option<(String, String)>,
    pub attempt: u32,
    pub thinking: Option<bool>,
    pub door: String,
    pub predicted_ms: u64,
    pub preempted: u32,
    /// A turn ran while the piece did, so its time is the door's queue and not its speed.
    pub beside: bool,
}

/// What a piece came back with.
#[derive(Debug, Clone, Default)]
pub(crate) struct Answer {
    pub text: String,
    pub prompt_tokens: u64,
    pub cached_tokens: u64,
    pub generated_tokens: u64,
    pub wall_ms: u64,
    pub error: Option<String>,
    pub cancelled: bool,
}

fn agent_line(text: &str) -> TranscriptItem {
    TranscriptItem::User {
        parts: vec![UserPart::Text { text: text.into() }],
        speaker: Speaker::Agent,
    }
}

/// The request a piece sends: the session's own prompt, items unchanged, so the door's cache holds
/// everything up to the instruction, which rides in `tail` and is committed nowhere.
pub(crate) fn request_tail(job: &Job) -> Vec<TranscriptItem> {
    let mut tail = vec![agent_line(&job.instruction)];
    if let Some((record, gap)) = &job.reask {
        tail.push(TranscriptItem::Assistant {
            text: record.clone(),
            tool_calls: Vec::new(),
            truncated: false,
        });
        tail.push(agent_line(gap));
    }
    tail
}

/// Run one piece to its end, or until `cancel` is set.
pub(crate) fn run_job(job: &Job, door: &dyn MessagesBackend, cancel: &AtomicBool) -> Answer {
    let items = letibot_transcript::blob::hydrated(&job.items);
    let tail = request_tail(job);
    let req = TurnRequest {
        system: &job.system,
        tools_json: &job.tools_json,
        items: &items,
        tail: &tail,
        max_output_tokens: Some(job.cap),
        thinking: job.thinking,
        json: false,
    };
    let started = Instant::now();
    let out = door.complete(&req, &mut |_| {
        if cancel.load(Ordering::SeqCst) {
            StreamFlow::Stop
        } else {
            StreamFlow::Continue
        }
    });
    let wall_ms = started.elapsed().as_millis() as u64;
    if cancel.load(Ordering::SeqCst) {
        return Answer {
            cancelled: true,
            wall_ms,
            ..Default::default()
        };
    }
    match out {
        Ok(c) if !c.tool_calls.is_empty() => Answer {
            error: Some(format!(
                "the summary proposed {} tool call(s)",
                c.tool_calls.len()
            )),
            wall_ms,
            ..Default::default()
        },
        Ok(c) => Answer {
            text: c.text,
            prompt_tokens: c.cost.prompt_tokens,
            cached_tokens: c.cost.cached_tokens,
            generated_tokens: c.cost.generated_tokens,
            wall_ms,
            ..Default::default()
        },
        Err(e) => Answer {
            error: Some(e.to_string()),
            wall_ms,
            ..Default::default()
        },
    }
}

/// What a synchronous catch-up did: the benchmark's "pauses happened" arm.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct CatchUp {
    pub written: usize,
    pub refused: usize,
    pub failed: usize,
    pub requests: usize,
    pub wall_ms: u64,
    pub generated_tokens: u64,
    pub prompt_tokens: u64,
    pub cached_tokens: u64,
}

/// The chunk records a composed base stands on, and the raw tail after them.
struct Composed {
    leads: Vec<TranscriptItem>,
    new_segments: String,
    tail_from: usize,
    chunks: usize,
}

impl Harness {
    /// A turn is starting: the pause it ends is recorded, and a piece in flight is stopped unless
    /// the door parks batch work for the turn.
    pub(crate) fn rolling_turn_starts(&mut self) {
        self.rolling.look_at = None;
        self.shadow_turn_starts();
        if !(self.rolling_on() && self.has_batch_lane()) {
            self.rolling_stop_piece();
        } else if let Some(r) = self.rolling.running.as_mut() {
            r.job.beside = true;
        }
        if let Some(since) = self.rolling.idle_since.take() {
            let gap = since.elapsed();
            if gap >= PAUSE {
                self.rolling.gaps.push_back(gap);
                while self.rolling.gaps.len() > 50 {
                    self.rolling.gaps.pop_front();
                }
            }
        }
    }

    /// Stop the piece in flight, counted against its chunk. False when none holds a seat.
    pub(crate) fn rolling_stop_piece(&mut self) -> bool {
        let working = |r: &mut Running| r.slot.lock().unwrap_or_else(|e| e.into_inner()).is_none();
        let Some(r) = self.rolling.running.take_if(working) else {
            return false;
        };
        let key = (r.job.transcript_id.clone(), r.job.chunk.from);
        *self.rolling.preempted.entry(key).or_insert(0) += 1;
        // Dropping it sets the flag; the thread frees the door when the request returns.
        true
    }

    /// The turn tail is done: the session is idle from now, unless no turn started and the pause
    /// before it goes on.
    pub(crate) fn rolling_turn_ends(&mut self) {
        if self.rolling.idle_since.is_some() {
            return;
        }
        let now = Instant::now();
        self.rolling.idle_since = Some(now);
        self.rolling.look_at = self.rolling_on().then(|| now + PAUSE);
        self.rolling_watch_tick(false);
    }

    /// Count the rounds since the last swap, and write its row once it has [`WATCH_ROUNDS`] of
    /// them, the conversation moved to another transcript, or `done` says so.
    pub(crate) fn rolling_watch_tick(&mut self, done: bool) {
        let Some(mut w) = self.rolling.watch.take() else {
            return;
        };
        let same = w.transcript_id == self.transcript_id;
        if same {
            let after = self.session.items.get(w.at..).unwrap_or_default();
            w.counts = watch_counts(after, &w.files, &w.calls);
        }
        if !done && same && w.counts.0 < WATCH_ROUNDS {
            self.rolling.watch = Some(w);
            return;
        }
        self.meter_swap(
            "cold",
            (w.before, w.after, w.tail),
            w.chunks,
            None,
            Some((w.counts, &w.shadow, w.ttft_ms, w.tail_tokens)),
        );
    }

    /// A live round ended: the first one after a swap gives the swap its first-token time.
    pub(crate) fn rolling_note_round(&mut self, m: &letibot_turn::metrics::TurnMetrics) {
        let Some(w) = self.rolling.watch.as_mut() else {
            return;
        };
        if w.ttft_ms.is_some() || (m.predicted_tokens == 0 && m.first_byte_ms.is_none()) {
            return;
        }
        w.ttft_ms = Some(m.first_byte_ms.unwrap_or(m.wall_ms));
        w.tail_tokens = Some(m.prompt_tokens.saturating_sub(m.cached_tokens));
    }

    /// Whether rolling compaction runs for this session.
    pub(crate) fn rolling_on(&self) -> bool {
        // Claude Code keeps the context on the claude engine: nothing rolls, whatever the switch.
        !self.context_is_claudes()
            && decide(
                self.rolling.forced,
                std::env::var("LETIBOT_ROLLING_COMPACTION").ok().as_deref(),
                &self.cfg.leticode.rolling_compaction,
                self.cfg.provider.as_ref().map(|p| p.name.as_str()),
            )
    }

    /// Whether rolling compaction is on for this session now, `leticode.toml` read again first:
    /// what the next pause decides by.
    pub fn rolling_compaction_now(&mut self) -> bool {
        self.follow_leticode();
        self.rolling_on()
    }

    /// Turn rolling compaction on or off for this session alone, whatever the daemon's switch says.
    pub(crate) fn rolling_force(&mut self, on: bool) {
        self.rolling.forced = Some(on);
    }

    /// Back-date the session's idle clock, as if it had been in a pause for `d`.
    #[cfg(test)]
    pub(crate) fn rolling_idle_for(&mut self, d: Duration) {
        self.rolling.idle_since = Instant::now().checked_sub(d);
    }

    /// Give the session a history of pauses.
    #[cfg(test)]
    pub(crate) fn rolling_paused_for(&mut self, secs: &[u64]) {
        self.rolling.gaps = secs.iter().map(|s| Duration::from_secs(*s)).collect();
    }

    /// When the worker must look at this session's pause again, or `None` when it owes no look.
    pub(crate) fn rolling_next_at(&self) -> Option<Instant> {
        self.rolling.look_at
    }

    /// How many times the piece for the chunk starting at `from` was stopped by a turn.
    #[cfg(test)]
    pub(crate) fn rolling_preempted(&self, from: usize) -> u32 {
        self.rolling
            .preempted
            .get(&(self.transcript_id.clone(), from))
            .copied()
            .unwrap_or(0)
    }

    /// Whether a piece is in flight.
    #[cfg(test)]
    pub(crate) fn rolling_running(&self) -> bool {
        self.rolling.running.is_some()
    }

    /// Run on the bench's or a test's door instead of one built from the config.
    pub(crate) fn rolling_set_door(&mut self, door: Arc<dyn MessagesBackend>) {
        self.rolling.door = Some(door);
    }

    /// The door a piece goes to: a fresh build of the session's provider, claimed as background
    /// work, so its header and body say `batch` / `"priority": "background"`.
    fn rolling_door(&self) -> Option<Arc<dyn MessagesBackend>> {
        if let Some(d) = &self.rolling.door {
            return Some(d.clone());
        }
        let pc = self.cfg.provider.as_ref()?;
        let built = crate::harness::open::build_provider(
            pc,
            self.cfg.providers_file.as_deref(),
            crate::harness::open::provider_notes(&self.hub),
            self.cfg.deadlines_for(Some(pc)),
            self.cfg.effort.as_deref(),
            Some(crate::harness::open::provider_refusals(&self.cfg)),
            self.cfg.image_budget_for(Some(pc)),
            Some(self.cfg.session_id.as_str()),
            Some("compact"),
            letibot_provider::priority::Waiting::nobody(),
            None,
        )
        .ok()?;
        Some(Arc::from(built))
    }

    /// The written chunk records this transcript's raw part starts with, in order, each checked
    /// against the items it was written from.
    fn stored_chunks(&self) -> (chunks::Head, Vec<FoldChunk>, Option<FoldChunk>) {
        let items = &self.session.items;
        let head = chunks::head(items);
        let Some(store) = self.store.as_ref() else {
            return (head, Vec::new(), None);
        };
        let rows = store.fold_chunks(&self.transcript_id).unwrap_or_default();
        let mut from = head.raw_from;
        let mut written = Vec::new();
        let mut refused = None;
        for row in rows {
            if row.item_from as usize != from || row.item_to as usize > items.len() {
                continue;
            }
            if items_hash(&items[from..row.item_to as usize]) != row.ledger_hash {
                break;
            }
            if row.state == "written" {
                from = row.item_to as usize;
                written.push(row);
            } else {
                refused = Some(row);
                break;
            }
        }
        (head, written, refused)
    }

    /// [`chunks::CHUNK_TOKENS`] in the ledger's units.
    fn chunk_cap_in_ledger(&self) -> u64 {
        match self.cfg.scale() {
            Some((ledger, door)) if ledger > 0 && door > 0 => chunks::CHUNK_TOKENS * ledger / door,
            _ => {
                chunks::CHUNK_TOKENS
                    * crate::config::ledger_ids_a_token(self.engine.vocab().is_bytes())
            }
        }
    }

    /// Ledger units back to door tokens, for a budget the model reads.
    fn ledger_to_door(&self, n: u64) -> u64 {
        match self.cfg.scale() {
            Some((ledger, door)) if ledger > 0 && door > 0 => n * door / ledger,
            _ => n / crate::config::ledger_ids_a_token(self.engine.vocab().is_bytes()).max(1),
        }
    }

    /// The next chunk to summarise, as a request ready to go, or `None`. `as_of_eligibility` asks
    /// it over the conversation as it stood when the chunk became eligible (the benchmark's replay)
    /// rather than as it stands now.
    pub(crate) fn rolling_next_job(&self, as_of_eligibility: bool) -> Option<Job> {
        let window = fold_budget(&self.cfg);
        let items = &self.session.items;
        let (head, written, refused) = self.stored_chunks();
        let from = written
            .last()
            .map(|r| r.item_to as usize)
            .unwrap_or(head.raw_from);
        if let Some(r) = &refused {
            let age = now_ms().saturating_sub(r.created_ms);
            if (age as u64) < REFUSED_RETRY.as_millis() as u64 {
                return None;
            }
        }
        if let Some(at) = self.rolling.failed.get(&(self.transcript_id.clone(), from))
            && at.elapsed() < FAILED_RETRY
        {
            return None;
        }
        let sizes = self.fold_sizes(items);
        let size = chunks::chunk_size(window, self.chunk_cap_in_ledger());
        let chunk = chunks::next_chunk(items, &sizes, from, size)?;
        let beside = self.prompt_in_flight.load(Ordering::SeqCst);
        let old_enough = if beside {
            chunks::eligible_in_turn(items, &chunk)
        } else {
            chunks::eligible(items, &chunk)
        };
        if !old_enough {
            return None;
        }
        let upto = if as_of_eligibility {
            let next = chunks::next_exchanges(items, chunk.to, chunks::EXCHANGES_AFTER);
            chunk.to + next.len()
        } else if beside {
            // The last round's own prompt, which the door has read: the piece prefills no history.
            items
                .iter()
                .rposition(|i| matches!(i, TranscriptItem::Assistant { .. }))
                .map_or(items.len(), |at| at.max(chunk.to))
        } else {
            items.len()
        };
        let part = (head.segments + written.len()) as u64 + 1;
        let budget = chunks::chunk_budget(self.ledger_to_door(chunk.tokens));
        let superseded = chunks::superseded(&items[..upto], &chunk);
        let door = self.model_name();
        let cap = chunks::chunk_output_cap(budget);
        let reshapes = self
            .provider
            .as_ref()
            .is_some_and(|p| p.thinking_off_reshapes_the_prompt());
        Some(Job {
            transcript_id: self.transcript_id.clone(),
            chunk,
            part,
            hash: items_hash(&items[chunk.from..chunk.to]),
            budget,
            cap,
            system: self.provider_system(),
            tools_json: self.prefix.tools_json.clone(),
            items: items[..upto].to_vec(),
            instruction: chunks::instruction(part, items, &chunk, budget, &superseded),
            facts: self.harness_facts(),
            reask: None,
            attempt: 1,
            // Reasoning off where it does not change the prompt's head; else the session's own.
            thinking: if reshapes {
                self.engine.thinking
            } else {
                Some(false)
            },
            predicted_ms: predicted_ms(&door, cap),
            preempted: self
                .rolling
                .preempted
                .get(&(self.transcript_id.clone(), chunk.from))
                .copied()
                .unwrap_or(0),
            beside,
            door,
        })
    }

    /// The worker pass: take in a finished piece, and start the next one when the session is in a
    /// pause long enough to hide it. Answers whether a piece was started.
    pub(crate) fn rolling_due(&mut self) -> bool {
        self.rolling.look_at = None;
        // An edit to `[rolling_compaction]` applies here, at the next pause.
        if !self.rolling_compaction_now() {
            return false;
        }
        self.rolling_collect();
        self.shadow_collect();
        if self.rolling.running.is_some() || self.shadow_running_now() {
            self.rolling.look_at = Some(Instant::now() + COLLECT_EVERY);
            return false;
        }
        if self.turn_open || self.compacting || self.prompt_in_flight.load(Ordering::SeqCst) {
            return false;
        }
        let since = *self.rolling.idle_since.get_or_insert_with(Instant::now);
        let idle = since.elapsed();
        if idle < PAUSE {
            self.rolling.look_at = Some(since + PAUSE);
            return false;
        }
        // Below the soft line nothing is summarised: a short session costs nothing.
        if !self.past_the_soft_line() {
            return false;
        }
        let job = match self.rolling.reask.take() {
            Some(j) => Some(j),
            None => self.rolling_next_job(false),
        };
        let Some(job) = job else {
            // Every record is written: bring the shadow up to them.
            let started = self.shadow_extend();
            self.rolling.look_at = started.then(|| Instant::now() + COLLECT_EVERY);
            return started;
        };
        // Whatever holds the piece back now (a short pause so far, a busy door) may pass.
        self.rolling.look_at = Some(Instant::now() + PAUSE);
        let predicted = Duration::from_millis(job.predicted_ms);
        let gaps: Vec<Duration> = self.rolling.gaps.iter().copied().collect();
        // Stopped twice in a row: wait for a pause as long as the piece, not the floor.
        if (job.preempted >= 2 && idle < predicted) || !hideable(&gaps, idle, predicted) {
            self.rolling.reask = job.reask.is_some().then_some(job);
            return false;
        }
        self.rolling_send(job)
    }

    /// Whether the conversation is long enough for its chunks to be summarised.
    fn past_the_soft_line(&self) -> bool {
        self.sent_len() * 1000 >= fold_budget(&self.cfg) * chunks::SOFT_LINE_PER_MILLE
    }

    /// Between two rounds of a running turn: take in a finished piece, and start the next one when
    /// the door has a batch lane and a seat neither the turn nor anybody else needs.
    pub(crate) fn rolling_beside_turn(&mut self) {
        if self.compacting || !self.rolling_on() {
            return;
        }
        self.rolling_collect();
        if self.rolling.running.is_some() || !self.has_batch_lane() || !self.past_the_soft_line() {
            return;
        }
        let job = match self.rolling.reask.take() {
            Some(j) => Some(j),
            None => self.rolling_next_job(false),
        };
        let Some(job) = job else {
            return;
        };
        // Asked last: it is the one question that costs a request.
        if self.has_a_seat_beside_the_turn() {
            self.rolling_send(job);
        } else {
            self.rolling.reask = job.reask.is_some().then_some(job);
        }
    }

    /// Send one piece off this thread, unless another piece is on its door.
    fn rolling_send(&mut self, job: Job) -> bool {
        let Some(door) = self.rolling_door() else {
            return false;
        };
        {
            let mut busy = busy_doors().lock().unwrap_or_else(|e| e.into_inner());
            if !busy.insert(job.door.clone()) {
                self.rolling.reask = job.reask.is_some().then_some(job);
                return false;
            }
        }
        let cancel = Arc::new(AtomicBool::new(false));
        let slot: Arc<Mutex<Option<Answer>>> = Arc::new(Mutex::new(None));
        let (flag, out, run, door_name) =
            (cancel.clone(), slot.clone(), job.clone(), job.door.clone());
        std::thread::spawn(move || {
            let answer = run_job(&run, door.as_ref(), &flag);
            busy_doors()
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(&door_name);
            *out.lock().unwrap_or_else(|e| e.into_inner()) = Some(answer);
        });
        self.rolling.running = Some(Running { job, cancel, slot });
        self.rolling.look_at = Some(Instant::now() + COLLECT_EVERY);
        true
    }

    /// Take in a piece that finished in the background.
    pub(crate) fn rolling_collect(&mut self) {
        let done = self
            .rolling
            .running
            .as_ref()
            .and_then(|r| r.slot.lock().unwrap_or_else(|e| e.into_inner()).take());
        if let Some(answer) = done
            && let Some(r) = self.rolling.running.take()
        {
            // The thread is done, so the flag its drop sets reaches nobody.
            let job = r.job.clone();
            drop(r);
            self.rolling_accept(job, answer);
        }
    }

    /// Judge an answer and store it: a passing record is written and frozen, a failing first one is
    /// asked once more with its gap named, a failing second one is stored as refused.
    pub(crate) fn rolling_accept(&mut self, job: Job, answer: Answer) {
        let key = (job.transcript_id.clone(), job.chunk.from);
        if answer.cancelled {
            *self.rolling.preempted.entry(key).or_insert(0) += 1;
            return;
        }
        let ok_request = answer.error.is_none();
        if ok_request && !job.beside {
            note_rate(&job.door, answer.wall_ms, answer.generated_tokens);
        }
        // The conversation moved under the piece (a fork, an undo): its record describes nothing.
        let current = job.transcript_id == self.transcript_id
            && self.session.items.len() >= job.chunk.to
            && items_hash(&self.session.items[job.chunk.from..job.chunk.to]) == job.hash;
        if let Some(e) = &answer.error {
            self.rolling.failed.insert(key, Instant::now());
            self.meter_chunk(&job, &answer, "failed", None);
            eprintln!(
                "  {}: chunk summary part {} failed: {e}",
                self.cfg.session_id, job.part
            );
            return;
        }
        if !current {
            return;
        }
        self.rolling.preempted.remove(&key);
        let part = &job.items[job.chunk.from..job.chunk.to];
        let operator = chunks::operator_said(part, job.budget as usize);
        let calls = chunks::call_map(part, job.budget as usize * 2);
        let summary = answer.text.trim().to_string();
        let rendered = chunks::render_segment(job.part, &summary, &operator, &calls);
        // The base carries the facts item beside the segment, so the gate reads both.
        let verdict = chunks::judge(&job.items, &job.chunk, &job.system, &rendered, &job.facts);
        let passed = verdict.passed() && !summary.is_empty();
        if !passed {
            let some = |v: &[String]| v.iter().take(5).cloned().collect::<Vec<_>>().join(", ");
            eprintln!(
                "  {}: chunk part {} (items {}..{}) failed the gate on ask {}: {}; introduced [{}]; \
                 used later and missing [{}]; contradicted [{}]",
                self.cfg.session_id,
                job.part,
                job.chunk.from,
                job.chunk.to,
                job.attempt,
                verdict.fidelity.line(),
                some(&verdict.fidelity.introduced),
                some(&verdict.forward_misses),
                some(&verdict.contradictions),
            );
        }
        if !passed && job.attempt == 1 {
            let gap = verdict
                .ask_again()
                .unwrap_or_else(|| "That record is empty. Write it now.".into());
            self.meter_chunk(&job, &answer, "reask", Some(&verdict));
            self.rolling.reask = Some(Job {
                reask: Some((summary, gap)),
                attempt: 2,
                ..job
            });
            return;
        }
        // After the second ask only a wrong fact is refused. A gap is patched in: the names later
        // turns used are appended to the record by the harness, with no model call.
        let keep = passed || (!summary.is_empty() && !verdict.refuses());
        let patch: &[String] = if keep && !passed {
            &verdict.forward_misses
        } else {
            &[]
        };
        let rendered = if patch.is_empty() {
            rendered
        } else {
            let patched = format!("{summary}\n\n{}", chunks::patch_line(patch));
            chunks::render_segment(job.part, &patched, &operator, &calls)
        };
        let outcome = match (keep, patch.is_empty()) {
            (false, _) => "refused",
            (true, false) => "patched",
            (true, true) => "written",
        };
        let state = if keep { "written" } else { "refused" };
        self.meter_chunk(&job, &answer, outcome, Some(&verdict));
        let row = FoldChunk {
            transcript_id: job.transcript_id.clone(),
            item_from: job.chunk.from as u64,
            item_to: job.chunk.to as u64,
            session_id: self.cfg.session_id.clone(),
            part: job.part,
            ledger_hash: job.hash.clone(),
            state: state.into(),
            summary_text: summary,
            render_hash: text_hash(&rendered),
            rendered: if keep { rendered } else { String::new() },
            chunk_tokens: job.chunk.tokens,
            fidelity: verdict.fidelity.line(),
            door: job.door.clone(),
            model: job.door.clone(),
            prompt_tokens: answer.prompt_tokens,
            cached_tokens: answer.cached_tokens,
            generated_tokens: answer.generated_tokens,
            wall_ms: answer.wall_ms,
            preempted: u64::from(job.preempted),
            attempts: u64::from(job.attempt),
            created_ms: now_ms(),
        };
        if let Some(store) = self.store.as_ref()
            && let Err(e) = store.put_fold_chunk(&row)
        {
            eprintln!(
                "  {}: storing chunk part {}: {e}",
                self.cfg.session_id, job.part
            );
        }
    }

    fn meter_chunk(
        &self,
        job: &Job,
        answer: &Answer,
        outcome: &str,
        verdict: Option<&chunks::Verdict>,
    ) {
        if !letibot_metrics::enabled() {
            return;
        }
        let chunk_door = self.ledger_to_door(job.chunk.tokens).max(1);
        let mut e = letibot_metrics::Event::new(letibot_metrics::kind::CHUNK_SUMMARY)
            .session(&self.cfg.session_id)
            .dur(answer.wall_ms)
            .name(job.door.clone())
            .outcome(outcome)
            .n1(answer.prompt_tokens)
            .n2(answer.generated_tokens)
            .n3(chunk_door)
            .attr("chunk", job.part)
            .attr(
                "realized_per_mille",
                answer.generated_tokens * 1000 / chunk_door,
            )
            .attr("reused_tokens", answer.cached_tokens)
            .attr("predicted_ms", job.predicted_ms)
            .attr("preemptions", job.preempted)
            .attr("attempt", job.attempt)
            .attr("beside_turn", job.beside);
        if let Some(v) = verdict {
            let per_cent = |name: &str| v.fidelity.level(name).map(|l| l.per_cent());
            e = e
                .attr(
                    "fidelity",
                    serde_json::json!({
                        "files": per_cent("files"),
                        "commands": per_cent("commands"),
                        "decisions": per_cent("decisions"),
                    }),
                )
                .attr("forward_misses", v.forward_misses.len() as u64)
                .attr("status_misses", v.unconfirmed as u64)
                .attr("contradictions", v.contradictions.len() as u64)
                .attr("introduced", v.fidelity.introduced.len() as u64);
            if outcome == "patched" {
                e = e.attr("patched", v.forward_misses.len() as u64);
            }
        }
        if let Some(err) = &answer.error {
            e = e.attr("error", err.clone());
        }
        e.emit();
    }

    /// Summarise every eligible chunk now, one after another, on the rolling door: what the pauses
    /// would have done before this point. The benchmark's L1 arm and the tests.
    pub(crate) fn rolling_catch_up(&mut self) -> CatchUp {
        let mut out = CatchUp::default();
        let Some(door) = self.rolling_door() else {
            return out;
        };
        let started = Instant::now();
        let never = AtomicBool::new(false);
        loop {
            let job = match self.rolling.reask.take() {
                Some(j) => j,
                None => match self.rolling_next_job(true) {
                    Some(j) => j,
                    None => break,
                },
            };
            let answer = run_job(&job, door.as_ref(), &never);
            out.requests += 1;
            out.generated_tokens += answer.generated_tokens;
            out.prompt_tokens += answer.prompt_tokens;
            out.cached_tokens += answer.cached_tokens;
            let failed = answer.error.is_some();
            self.rolling_accept(job, answer);
            if failed {
                out.failed += 1;
                break;
            }
        }
        let (_, written, refused) = self.stored_chunks();
        out.written = written.len();
        out.refused = usize::from(refused.is_some());
        out.wall_ms = started.elapsed().as_millis() as u64;
        out
    }

    /// The base the stored chunks make: the transcript's frozen segments byte for byte, the new
    /// segments after them, the facts item, then the raw tail.
    fn compose(&self) -> Option<Composed> {
        let (head, written, _) = self.stored_chunks();
        if written.is_empty() {
            return None;
        }
        let items = &self.session.items;
        let mut leads: Vec<TranscriptItem> = items[..head.segments].to_vec();
        let mut new_segments = String::new();
        for row in &written {
            leads.push(chunks::segment_item(&row.rendered));
            new_segments.push_str(&row.rendered);
            new_segments.push_str("\n\n");
        }
        let facts = self.harness_facts();
        if !facts.is_empty() {
            leads.push(chunks::facts_item(&facts));
        }
        Some(Composed {
            leads,
            new_segments,
            tail_from: written.last().map(|r| r.item_to as usize)?,
            chunks: written.len(),
        })
    }

    /// The fold at the wall, from stored chunk records and with no summary turn. `Ok(None)` when
    /// there is nothing to compose from or the composed base would not free enough: the caller
    /// folds as today.
    pub(crate) fn compose_from_chunks(
        &mut self,
        reseat: Option<(StablePrefix, String)>,
        prefix_tokens: u64,
    ) -> Result<Option<CompactReport>, HarnessError> {
        if !self.rolling_on() {
            return Ok(None);
        }
        self.rolling_collect();
        self.rolling.running = None;
        let started = Instant::now();
        // A swap still being watched is over: this one replaces it.
        self.rolling_watch_tick(true);
        let Some(c) = self.compose() else {
            return Ok(None);
        };
        let window = fold_budget(&self.cfg);
        let headroom = crate::config::headroom_of(window);
        let target = window.saturating_sub(headroom);
        let items = self.session.items.clone();
        let sizes = self.fold_sizes(&items);
        let vocab = self.engine.vocab();
        let leads: u64 = c
            .leads
            .iter()
            .map(|i| match i {
                TranscriptItem::System { text, .. } => counted(vocab, text),
                _ => 0,
            })
            .sum();
        let tail: u64 = sizes[c.tail_from..].iter().sum();
        let before = prefix_tokens + sizes.iter().sum::<u64>();
        let base = prefix_tokens + leads + tail;
        let shrinks = before.saturating_sub(base) * 1000 >= before * chunks::MIN_SHRINK_PER_MILLE;
        // Nothing a record names that the conversation never held, checked over every new segment.
        let mut held = letibot_turn::Facts::of(&items);
        held.hold(&self.provider_system());
        let introduced = held.introduced(&c.new_segments);
        if base > target || !shrinks || !introduced.is_empty() {
            let why = if !introduced.is_empty() {
                "introduced"
            } else if base > target {
                "over_target"
            } else {
                "small_shrink"
            };
            eprintln!(
                "  {}: rolling swap not taken ({why}): {} chunk record(s), prefix {prefix_tokens} + \
                 segments and facts {leads} + tail {tail} = {base} against {before} before and a \
                 target of {target}; introduced [{}]",
                self.cfg.session_id,
                c.chunks,
                introduced
                    .iter()
                    .take(5)
                    .cloned()
                    .collect::<Vec<_>>()
                    .join(", ")
            );
            self.meter_swap(
                "fold-fallback",
                (before, base, tail),
                c.chunks,
                Some(why),
                None,
            );
            return Ok(None);
        }
        self.hub.warn(
            "compacting",
            format!(
                "at the wall: the base is composed from {} stored chunk record(s) and the newest \
                 {} item(s) verbatim; no summary turn.",
                c.chunks,
                items.len() - c.tail_from
            ),
        );
        let outcome = CompactionOutcome {
            turn_id: format!("{}#rolling", self.transcript_id),
            summary: c.new_segments.clone(),
            tool_calls: 0,
            truncated: false,
            cached_tokens: 0,
            reusable: 0,
            generated_tokens: 0,
            budget: None,
            fidelity: None,
        };
        let tail_items = items[c.tail_from..].to_vec();
        let mut fork = self.fork_onto(
            &outcome,
            reseat.as_ref().map(|(p, _)| p),
            reseat.as_ref().map(|(_, id)| id.as_str()),
            ForkTail {
                items: &tail_items,
                split: None,
                because: "",
            },
            c.leads,
        )?;
        fork.judged = Some(Judged {
            base: self.session.prompt_len() as u64,
            target,
            cut: Cut::default(),
        });
        let (gained, lost) = self.adopt_reseat(reseat);
        let after = self.sent_len();
        let shadow = self.shadow_swap();
        let summarised = &items[..c.tail_from];
        let mut calls = HashSet::new();
        for item in summarised {
            if let TranscriptItem::Assistant { tool_calls, .. } = item {
                for t in tool_calls {
                    calls.insert(format!("{}\u{0}{}", t.name, t.arguments));
                }
            }
        }
        self.rolling.watch = Some(SwapWatch {
            transcript_id: self.transcript_id.clone(),
            at: self.session.items.len(),
            files: letibot_turn::Facts::of(summarised)
                .files
                .into_iter()
                .collect(),
            calls,
            counts: (0, 0, 0),
            before,
            after,
            tail,
            chunks: c.chunks,
            shadow,
            ttft_ms: None,
            tail_tokens: None,
        });
        eprintln!(
            "  {}: rolling swap: {} chunk record(s), {} -> {} in {} ms",
            self.cfg.session_id,
            c.chunks,
            before,
            after,
            started.elapsed().as_millis()
        );
        Ok(Some(CompactReport {
            fork,
            summary_turn: outcome,
            gained,
            lost,
            summary_was_streamed: false,
            summary_cost_micros: None,
        }))
    }

    fn meter_swap(
        &self,
        outcome: &str,
        (before, after, tail): (u64, u64, u64),
        chunks: usize,
        why: Option<&'static str>,
        watched: Option<Watched<'_>>,
    ) {
        if !letibot_metrics::enabled() {
            return;
        }
        let mut e = letibot_metrics::Event::new(letibot_metrics::kind::SWAP)
            .session(&self.cfg.session_id)
            .name(self.model_name())
            .outcome(outcome)
            .n1(self.ledger_to_door(before))
            .n2(self.ledger_to_door(after))
            .n3(self.ledger_to_door(tail))
            .attr("chunks", chunks as u64)
            .attr("unit", self.token_unit());
        if let Some(why) = why {
            e = e.attr("why", why);
        }
        if let Some(((rounds, rereads, repeats), shadow, ttft, tail_tokens)) = watched {
            e = e
                .attr("rounds", rounds as u64)
                .attr("rereads", rereads as u64)
                .attr("repeat_calls", repeats as u64)
                .attr("shadow", shadow.kind)
                .attr("shadow_lag_tokens", shadow.lag_tokens)
                .attr_opt("tail_tokens", tail_tokens)
                .attr_opt("swap_ttft_ms", ttft);
        }
        e.emit();
    }
}

/// What a swap row carries once its rounds are counted: rounds, re-reads and repeats, the
/// shadow's part, and the first token after the swap.
type Watched<'a> = (
    (usize, usize, usize),
    &'a shadow::Swapped,
    Option<u64>,
    Option<u64>,
);

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}
