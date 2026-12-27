//! The daemon's metrics instruments - TODO phase 1, `docs/metrics.md`. Every site
//! in the daemon that records a measurement calls ONE function here, on one line, so a
//! merge that moves the site moves one line and the arithmetic stays put.

use std::cell::RefCell;
use std::collections::HashMap;
use std::time::Instant;

use letibot_metrics::{Event, kind};
use letibot_sessionlog::QueuedCommand;
use letibot_tools::ToolResult;
use letibot_turn::metrics::TurnMetrics;

use crate::harness::window_full::WallHit;
use crate::harness::{HarnessError, Reply};

thread_local! {
    /// Which turn each session on THIS thread is in, and how many rounds it has run - for
    /// a site that has no harness in hand. A session's turns run on one
    /// thread (the worker for a root, its own thread for a child), so this needs no lock.
    static NOW: RefCell<HashMap<String, (Option<String>, u32)>> = RefCell::new(HashMap::new());
}

fn now_of(session: &str) -> Option<(Option<String>, u32)> {
    NOW.with(|n| n.borrow().get(session).cloned())
}

/// The word a finish reason is recorded as.
pub fn finish_word(f: &letibot_turn::completion::FinishReason) -> String {
    use letibot_turn::completion::FinishReason as F;
    match f {
        F::Eos => "eos".into(),
        F::Word => "word".into(),
        F::Length => "length".into(),
        F::Aborted => "aborted".into(),
        F::Other(s) => s.to_string(),
    }
}

/// A row that died before it was named a nag is not a nag a later turn can touch.
#[derive(Debug, Clone)]
struct PendingNag {
    row: String,
    status: Option<String>,
}

/// One turn's running numbers - on the harness, begun and closed by the turn tail.
#[derive(Debug, Default)]
pub struct TurnMeter {
    began_ms: Option<u64>,
    began: Option<Instant>,
    door: String,
    cause: Option<String>,
    fill: Option<(u64, u64)>,
    turn_id: Option<String>,
    rounds: u32,
    tool_calls: u32,
    tool_errors: u32,
    /// Failed attempts on model endpoints this turn - [`TurnMeter::retry`]'s sum, and the number
    /// `turn.end` carries: a retry leaves no row, so this is where the count is.
    retries: u32,
    ttfb_ms: Option<u64>,
    model: String,
    finish: Option<String>,
    tokens: [u64; 3],
    /// Milliseconds spent GENERATING across the turn's rounds, and the tokens they produced: the
    /// two halves of the decode rate the placement log carries. The first byte is in neither
    /// - that is `ttfb_ms`, and a queue at the server belongs to it and not to the rate.
    decode_ms: f64,
    decode_tokens: u64,
    cost: Option<u64>,
    nag: Option<PendingNag>,
}

impl TurnMeter {
    /// A turn begins - `turn_tail::run_turn`, beside `begin_turn_clock`. `fill` is the
    /// resident count and the window, both in the unit the operator reads.
    pub fn begin(&mut self, session: &str, door: &str, began_ms: u64, fill: Option<(u64, u64)>) {
        let cause = std::mem::take(&mut self.cause);
        *self = TurnMeter {
            began_ms: Some(began_ms),
            began: Some(Instant::now()),
            door: door.to_string(),
            cause,
            fill,
            ..TurnMeter::default()
        };
        NOW.with(|n| n.borrow_mut().insert(session.to_string(), (None, 0)));
    }

    /// The wake's cause, said before the turn it causes begins ([`wake`]).
    pub fn cause(&mut self, cause: &str) {
        self.cause = Some(cause.to_string());
    }

    /// The turn this meter is in, once its first round has named it.
    pub fn turn_id(&self) -> &str {
        self.turn_id.as_deref().unwrap_or("")
    }

    /// Whether a turn is open in this meter at all. [`TurnMeter::end`] says no row for a door that
    /// found nothing to say, and the placement log keeps the same rule.
    pub(crate) fn turn_ran(&self) -> bool {
        self.began_ms.is_some()
    }

    /// One model round - `run_rounds`, where the round's `TurnMetrics` is kept.
    /// `ledger` is the box's own count of the prompt the provider counted as
    /// `m.prompt_tokens`.
    pub fn round(
        &mut self,
        session: &str,
        transcript: &str,
        m: &TurnMetrics,
        ledger: u64,
        provider: Option<&str>,
    ) {
        if self.turn_id.is_none() {
            self.turn_id = Some(m.turn_id.clone());
            self.ttfb_ms = m.first_byte_ms;
        }
        let round = self.rounds;
        self.rounds += 1;
        self.model = m.model.clone();
        self.finish = Some(finish_word(&m.finish_reason));
        self.tokens[0] += m.prompt_tokens;
        self.tokens[1] += m.cached_tokens;
        self.tokens[2] += m.predicted_tokens;
        self.decode_ms += m.predicted_ms;
        self.decode_tokens += m.predicted_tokens;
        if let Some(c) = m.cost.micros_usd {
            *self.cost.get_or_insert(0) += c;
        }
        NOW.with(|n| {
            n.borrow_mut()
                .insert(session.to_string(), (self.turn_id.clone(), self.rounds))
        });
        if !letibot_metrics::enabled() {
            return;
        }
        Event::new(kind::ROUND)
            .session(session)
            .transcript(transcript)
            .turn(self.turn_id(), Some(round))
            .dur(m.wall_ms)
            .name(m.model.as_str())
            .outcome(finish_word(&m.finish_reason))
            .n1(m.prompt_tokens)
            .n2(m.cached_tokens)
            .n3(m.predicted_tokens)
            .attr_opt("ttfb_ms", m.first_byte_ms)
            .attr("prompt_ms", m.prompt_ms.round() as u64)
            .attr("predicted_ms", m.predicted_ms.round() as u64)
            .attr("ledger_tokens", ledger)
            .attr("server_prompt_tokens", m.prompt_tokens_server)
            .attr("id_slot", m.id_slot)
            .attr("round_turn_id", m.turn_id.as_str())
            .attr_opt("provider", provider)
            .attr_opt("cost_micros_usd", m.cost.micros_usd)
            .emit();
    }

    /// One tool call - the round loop, around `runtime.invoke`. The memory is what the
    /// call left on this thread (`bash`'s foreground job), taken here so it cannot be read by
    /// the next call.
    pub fn tool(&mut self, session: &str, r: &ToolResult, started: Instant) {
        let mem = letibot_tools::exec::scope::take_memory();
        let ok = matches!(r.outcome, letibot_transcript::ToolOutcome::Ok);
        self.tool_calls += 1;
        if !ok {
            self.tool_errors += 1;
        }
        if !letibot_metrics::enabled() {
            return;
        }
        let inline = r.payload.len() as u64;
        let full = r
            .spill
            .as_ref()
            .map(|s| s.full_bytes as u64)
            .unwrap_or(inline);
        Event::new(kind::TOOL_CALL)
            .session(session)
            .turn(self.turn_id(), Some(self.rounds.saturating_sub(1)))
            .dur(started.elapsed().as_millis() as u64)
            .name(r.name.as_str())
            .outcome(outcome_word(&r.outcome))
            .n1(inline)
            .n2(full)
            .n3(mem.map(|m| m.peak / 1024).unwrap_or(0))
            .attr_opt("cap_kib", mem.and_then(|m| m.cap).map(|c| c / 1024))
            .attr_opt("oom_kills", mem.map(|m| m.oom_kills).filter(|n| *n > 0))
            .attr("repairs", r.repairs.len())
            .attr("edit", !r.edits.is_empty())
            .attr("spilled", r.spill.is_some())
            .emit();
    }

    /// A plan check was delivered as this turn - `Harness::nag_turn`. `row` is the row it
    /// named and `status` that row's status as the check saw it; [`TurnMeter::end`] says whether
    /// the turn the check opened moved it.
    pub fn nag(
        &mut self,
        session: &str,
        row: Option<&str>,
        status: Option<String>,
        operator_row: bool,
    ) {
        if let Some(r) = row {
            self.nag = Some(PendingNag {
                row: r.to_string(),
                status: status.clone(),
            });
        }
        if !letibot_metrics::enabled() {
            return;
        }
        Event::new(kind::NAG)
            .session(session)
            .name("plan-check")
            .outcome("sent")
            .attr_opt("row", row)
            .attr_opt("row_status", status)
            .attr("operator_row", operator_row)
            .emit();
    }

    /// A plan check that named no act was said FOR THE RECORD and opened no turn. The same
    /// kind as [`Self::nag`] with a different outcome, so "how many checks, how many of them
    /// without a model" is one query and a quiet check is never counted as a sent one.
    pub fn nag_quiet(&mut self, session: &str) {
        if !letibot_metrics::enabled() {
            return;
        }
        Event::new(kind::NAG)
            .session(session)
            .name("plan-check")
            .outcome("quiet")
            .emit();
    }

    /// One model endpoint's outage, once its ladder is over - `Harness::settle_outage`. The record a
    /// recovered retry would have been, as a number: the line that counted it is withdrawn, so this
    /// row and `turn.end`'s `retries` are where the ladder is answerable at all. `outcome` is the
    /// word for HOW it ended - a host the session left is not a host that gave up.
    pub fn retry(
        &mut self,
        session: &str,
        host: &str,
        attempts: u32,
        began_ms: u64,
        last_ms: u64,
        outcome: &str,
    ) {
        self.retries += attempts;
        if !letibot_metrics::enabled() {
            return;
        }
        Event::new(kind::RETRY)
            .session(session)
            .name(host)
            .outcome(outcome)
            .dur(last_ms.saturating_sub(began_ms))
            .n1(attempts as u64)
            .attr("turn", self.turn_id())
            .emit();
    }

    /// The turn is over - `turn_tail::run_turn`, beside `end_turn_clock`. `board` reads the
    /// named row's status now, for a nag's follow-up. One `turn.start` (stamped when it began)
    /// and one `turn.end`.
    pub fn end(
        &mut self,
        session: &str,
        transcript: &str,
        out: Option<&Result<Reply, HarnessError>>,
        board: impl Fn(&str) -> Option<String>,
    ) {
        NOW.with(|n| n.borrow_mut().remove(session));
        let Some(began_ms) = self.began_ms.take() else {
            return;
        };
        // A door that found nothing to say ran no turn: no rows.
        let Some(out) = out else {
            self.nag = None;
            return;
        };
        let nag = self.nag.take();
        if !letibot_metrics::enabled() {
            return;
        }
        let turn = self.turn_id().to_string();
        if let Some(n) = nag {
            let now = board(&n.row);
            Event::new(kind::NAG_FOLLOWUP)
                .session(session)
                .turn(&turn, None)
                .name("plan-check")
                .outcome(if now != n.status {
                    "touched"
                } else {
                    "untouched"
                })
                .attr("row", n.row)
                .attr_opt("status_before", n.status)
                .attr_opt("status_after", now)
                .emit();
        }
        let outcome = turn_ending(out, self.finish.as_deref()).0;
        let (fill, window) = self.fill.unwrap_or((0, 0));
        let dur = self
            .began
            .map(|b| b.elapsed().as_millis() as u64)
            .unwrap_or(0);
        Event::new(kind::TURN_START)
            .at(began_ms)
            .session(session)
            .transcript(transcript)
            .turn(&turn, None)
            .name(self.door.as_str())
            .n1(fill)
            .n2(window)
            .n3(self.rounds as u64)
            .attr("model", self.model.as_str())
            .attr_opt("cause", self.cause.take())
            .emit();
        Event::new(kind::TURN_END)
            .session(session)
            .transcript(transcript)
            .turn(&turn, None)
            .dur(dur)
            .name(self.model.as_str())
            .outcome(outcome)
            .n1(self.tokens[0])
            .n2(self.tokens[1])
            .n3(self.tokens[2])
            .attr("door", self.door.as_str())
            .attr("rounds", self.rounds)
            .attr("tool_calls", self.tool_calls)
            .attr("tool_errors", self.tool_errors)
            .attr("retries", self.retries)
            .attr_opt("ttfb_ms", self.ttfb_ms)
            .attr_opt("cost_micros_usd", self.cost)
            .emit();
    }

    /// The numbers the placement log keeps for a turn as it closes - the ones the `turn.end`
    /// row carries, plus the decode rate those numbers are the quotient of. Said here because this
    /// struct owns the arithmetic; the log never re-adds a turn.
    pub(crate) fn placement_numbers(&self) -> crate::placement::TurnNumbers {
        // Tokens per second of GENERATING time, not of the turn: a turn that queued for a minute
        // and decoded at forty is a forty-per-second door with a queue in front of it.
        let decode_tps = (self.decode_ms > 0.0)
            .then(|| self.decode_tokens as f64 / (self.decode_ms / 1000.0))
            .filter(|v| v.is_finite());
        crate::placement::TurnNumbers {
            ttft_ms: self.ttfb_ms,
            decode_tps,
            prompt_tokens: self.tokens[0],
            cached_tokens: self.tokens[1],
            output_tokens: self.tokens[2],
            retries: self.retries,
            finish: self.finish.clone(),
        }
    }
}

/// The ending words that mean the turn did not end the way it meant to. A whitelist, not a
/// blacklist: `finish_word` also returns the provider's own string for `FinishReason::Other`, and
/// `stop` and `tool_calls` — what an OpenAI-compatible door answers with on every clean turn, a tool
/// call included — are clean endings. Listing the failures keeps a server that invents a new
/// `finish_reason` from reading as a failing turn.
pub(crate) const FAIL_WORDS: [&str; 6] = [
    "length",
    "wall",
    "stalled",
    "loop-bound",
    "failed",
    "aborted",
];

/// A turn's ending, twice over: the word `turn.end` records, and the failure code the placement log
/// records (`None` when the turn ended the way it meant to). One mapping for both readers, so one
/// turn is never described as ending two different ways in two files.
pub(crate) fn turn_ending(
    out: &Result<Reply, HarnessError>,
    finish: Option<&str>,
) -> (String, Option<String>) {
    match out {
        Ok(r) if r.truncated => ("length".to_string(), Some("length".to_string())),
        Ok(_) => (
            finish.unwrap_or("eos").to_string(),
            finish
                .filter(|f| FAIL_WORDS.contains(f))
                .map(str::to_string),
        ),
        Err(HarnessError::ContextWall { .. }) => ("wall".into(), Some("wall".into())),
        Err(HarnessError::NoProgress { .. }) => ("stalled".into(), Some("stalled".into())),
        Err(HarnessError::LoopBound { .. }) => ("loop-bound".into(), Some("loop-bound".into())),
        Err(_) => ("failed".into(), Some("failed".into())),
    }
}

/// A switch's background warm-up, recorded under its own kind so it never counts as a turn.
#[allow(clippy::too_many_arguments)]
pub fn warm_up(
    session: &str,
    transcript: &str,
    door: &str,
    outcome: &str,
    prompt: u64,
    cached: u64,
    generated: u64,
    cost_micros: Option<u64>,
    wall_ms: u64,
) {
    if !letibot_metrics::enabled() {
        return;
    }
    Event::new(kind::WARM)
        .session(session)
        .transcript(transcript)
        .dur(wall_ms)
        .name(door)
        .outcome(outcome)
        .n1(prompt)
        .n2(cached)
        .n3(generated)
        .attr("door", door)
        .attr_opt("cost_micros_usd", cost_micros)
        .emit();
}

/// Start this daemon's metrics writer - `metrics.db` beside the store (so on the
/// operator's box `~/.local/share/letibot/metrics.db`, and a test's temp store gets a temp
/// file), under the `[metrics]` section of `providers.toml` (on by default).
pub fn start_writer(cfg: &crate::config::Config) {
    let Some(store) = cfg.store_at().map(|at| at.path("session")) else {
        return;
    };
    let raw = letibot_provider::keys::metrics(None);
    let settings = letibot_metrics::store::Settings::from_raw(
        raw.enabled.as_deref(),
        raw.keep_days.as_deref(),
        raw.snippets.as_deref(),
        raw.rate_per_sec.as_deref(),
        raw.max_mb.as_deref(),
    );
    if !settings.enabled {
        eprintln!("  metrics: off ([metrics] enabled = false)");
        return;
    }
    let path = letibot_metrics::store::path_beside(&store);
    let me = crate::mergequeue::lease::this_daemon();
    let id = letibot_metrics::store::Identity {
        daemon: me.owner.clone(),
        build: me.build.clone(),
    };
    match letibot_metrics::store::start(&path, id, settings) {
        Ok(Some(_)) => eprintln!("  metrics: {}", path.display()),
        Ok(None) => {}
        Err(e) => eprintln!(
            "  metrics: {} did not open ({e}); this daemon records no metrics",
            path.display()
        ),
    }
}

/// The reader a head's `ClientFrame::Usage` is answered from: the one `letibot_metrics::usage`
/// reader over the file [`start_writer`] opened, the sessions index beside it for a folder. A
/// daemon with no store installs none, and its `/usage` then says so through the registry.
pub fn set_usage_reader(registry: &letibot_sessionlog::Registry, cfg: &crate::config::Config) {
    use letibot_metrics::usage::{By, read};
    let Some(index) = cfg.store_at().map(|at| at.path("session")) else {
        return;
    };
    let metrics = letibot_metrics::store::path_beside(&index);
    registry.set_usage_reader(std::sync::Arc::new(move |since: &str, by: By| {
        let span = if since.trim().is_empty() {
            "24h"
        } else {
            since.trim()
        };
        let back = letibot_metrics::stats::parse_since(span)?;
        let sessions = index.is_file().then(|| index.clone());
        let c = read::open(&metrics, sessions.as_deref())?;
        let since_ms = letibot_metrics::stats::floor(letibot_metrics::now_ms(), back);
        read::read(&c, since_ms, by)
    }));
}

/// The turn tail's two lines - `turn_tail::run_turn`, beside the turn clock.
pub fn turn_begins(h: &mut crate::harness::Harness, door: &str) {
    let fill = letibot_metrics::enabled().then(|| {
        let resident = h.measure_resident().tokens;
        (resident, h.config().shown_wall().0)
    });
    let session = h.config().session_id.clone();
    let began = letibot_sessionlog::event::now_ms();
    h.meter.begin(&session, door, began, fill);
}

/// See [`turn_begins`]. `out` is `None` for a door that ran no turn; `walls` how many times
/// the tail continued past the wall - a turn that ENDS at the wall gets a `wall` row.
pub fn turn_ends(
    h: &mut crate::harness::Harness,
    out: Option<&Result<Reply, HarnessError>>,
    walls: usize,
) {
    let session = h.config().session_id.clone();
    let transcript = h.transcript_id().to_string();
    if let Some(Err(e)) = out {
        wall(&session, h.meter.turn_id(), e, walls);
    }
    // A wall hit no round answered before the turn ended: the session was blocked that long and no
    // token came, which is a different row from the one the answering round closes it with.
    let turn = h.meter.turn_id().to_string();
    h.miss_the_wall_hit(&turn);
    let rows: Vec<(String, String)> = if letibot_metrics::enabled() {
        h.todo_snapshot_words()
    } else {
        Vec::new()
    };
    let board = |row: &str| rows.iter().find(|(c, _)| c == row).map(|(_, s)| s.clone());
    // The placement log's outcome row, read before the meter closes: the same numbers, a different
    // reader.
    h.placement_turn_end(out);
    h.meter.end(&session, &transcript, out, board);
}

fn outcome_word(o: &letibot_transcript::ToolOutcome) -> String {
    // The outcome's own serde tag (`ok`, `abstained`, `backgrounded`, …), so the word in the
    // file is the word on the wire and no list here can fall behind the enum.
    serde_json::to_value(o)
        .ok()
        .and_then(|v| {
            v.get("outcome")
                .and_then(|k| k.as_str())
                .map(str::to_string)
        })
        .unwrap_or_else(|| "other".into())
}

/// One command's wait on the worker, and its run - `Daemon::run`, around
/// `sessions.dispatch`. n1 is from the head's submit to the dequeue; `dur` the dispatch.
/// The queue depth the design names (n2) is not read in phase 1
#[derive(Debug, Clone, Copy)]
pub struct Clock {
    pub ms: u64,
    pub at: Instant,
}

impl Clock {
    pub fn now() -> Clock {
        Clock {
            ms: letibot_metrics::now_ms(),
            at: Instant::now(),
        }
    }
}

pub fn outcome_of(o: &crate::sessions::Outcome) -> &'static str {
    use crate::sessions::Outcome;
    match o {
        Outcome::Replied(_) => "ok",
        Outcome::Compacted(_) => "compacted",
        Outcome::Failed(_) => "failed",
        Outcome::Ignored => "ignored",
        Outcome::HandedOn => "handed-on",
    }
}

#[allow(clippy::too_many_arguments)]
pub fn worker_cmd(
    session: &str,
    cmd: &QueuedCommand,
    at: Clock,
    outcome: &crate::sessions::Outcome,
) {
    if !letibot_metrics::enabled() {
        return;
    }
    let (started_ms, started) = (at.ms, at.at);
    let outcome = outcome_of(outcome);
    Event::new(kind::WORKER_CMD)
        .at(started_ms)
        .session(session)
        .dur(started.elapsed().as_millis() as u64)
        .name(cmd.kind.verb())
        .outcome(outcome)
        .n1(started_ms.saturating_sub(cmd.enqueued_ms))
        .attr("identity", cmd.identity.as_str())
        .emit();
}

/// An idle pass on the worker that took long enough to matter (> 250 ms) - the sweep, the
/// plan checks, the parking, the reviews. Under the floor it is not a row: a pass a second is
/// the idle arm's normal rate.
pub fn worker_pass(name: &str, started: Instant, touched: usize) {
    let ms = started.elapsed().as_millis() as u64;
    if ms <= 250 || !letibot_metrics::enabled() {
        return;
    }
    Event::new(kind::WORKER_PASS)
        .dur(ms)
        .name(name)
        .n1(touched as u64)
        .emit();
}

/// A between-turns wake, and what woke it - `Harness::wake`. `causes` is each cause's
/// count of notices, in the order they were gathered; `ran` whether it became a turn, whose
/// `turn.start` then carries the first cause.
pub fn wake(meter: &mut TurnMeter, session: &str, causes: &[(&str, usize)], ran: bool) {
    let first = causes
        .iter()
        .find(|(_, n)| *n > 0)
        .map(|(c, _)| *c)
        .unwrap_or("none");
    if ran {
        meter.cause(first);
    }
    if !letibot_metrics::enabled() {
        return;
    }
    let items: usize = causes.iter().map(|(_, n)| n).sum();
    let all: serde_json::Map<String, serde_json::Value> = causes
        .iter()
        .filter(|(_, n)| *n > 0)
        .map(|(c, n)| (c.to_string(), (*n).into()))
        .collect();
    Event::new(kind::WAKE)
        .session(session)
        .name(first)
        .outcome(if ran { "ran" } else { "empty" })
        .n1(items as u64)
        .attr("causes", serde_json::Value::Object(all))
        .emit();
}

/// A result reaching the model - the one call in `DeliveryLog::record`, 's single
/// record site, so every rule and door it has reaches this file. Mid-turn when the session's
/// current turn has already run a round: a delivery at a turn's start is not an interruption.
pub fn delivered_all(session: &str, rows: &[crate::delivery::Delivered<'_>]) {
    rows.iter().for_each(|d| delivered(session, d));
}

/// One of [`delivered_all`]'s rows.
pub fn delivered(session: &str, d: &crate::delivery::Delivered<'_>) {
    if !letibot_metrics::enabled() {
        return;
    }
    let (turn, rounds) = now_of(session).unwrap_or((None, 0));
    let waited = d
        .delivered
        .duration_since(d.arrived)
        .unwrap_or_default()
        .as_millis() as u64;
    let rule = d.rule.word();
    let how = match rule.split(':').next().unwrap_or("") {
        "immediate" => "immediate",
        "starvation" => "starved",
        // Never held: it arrived while nothing was running.
        "idle" => "idle",
        _ => "batched",
    };
    Event::new(kind::DELIVERY)
        .session(session)
        .turn(
            turn.as_deref().unwrap_or(""),
            (rounds > 0).then(|| rounds - 1),
        )
        .dur(waited)
        .name(d.kind.word())
        .outcome(how)
        .n1(d.batch as u64)
        .n2(rounds as u64)
        .attr("rule", rule)
        .attr("handle", d.handle)
        .attr("mid_turn", rounds > 0)
        .attr("door", if rounds > 0 { "steer" } else { "turn-start" })
        .emit();
}

/// The prompt's own parts in ledger tokens, on the basis the next request SENDS it: `system`,
/// `tools` and `template` split the stable prefix, `summary` and `tail` split the rows, and `late`
/// is the late block. The six sum to the prompt's sent length exactly.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SentParts {
    pub system: u64,
    pub tools: u64,
    pub template: u64,
    pub summary: u64,
    pub tail: u64,
    pub late: u64,
}

impl SentParts {
    /// The whole prompt as the next request sends it - the compaction row's `sent_after`.
    pub fn total(&self) -> u64 {
        self.system + self.tools + self.template + self.summary + self.tail + self.late
    }
}

/// A compaction - automatic (`pre-wall` / `refused-door` / `cold-wake`) or the operator's. `before`
/// and `after` in the unit the operator reads; the ledger pair beside them; and the two sent lengths
/// with the six parts of the prompt after the row's moment, which sum to `sent_after` exactly. `why` labels a fold that did not land by what stopped it
/// (`crate::harness::wall::compaction_failed_because`), so failures can be counted by cause.
#[allow(clippy::too_many_arguments)]
pub fn compaction(
    session: &str,
    door: &str,
    outcome: &str,
    started: Instant,
    (before, after): (u64, u64),
    ledger: (u64, u64),
    (sent_before, parts): (u64, SentParts),
    unit: &str,
    why: Option<&'static str>,
) {
    if !letibot_metrics::enabled() {
        return;
    }
    let turn = now_of(session).and_then(|(t, _)| t).unwrap_or_default();
    let event = Event::new(kind::COMPACTION)
        .session(session)
        .turn(&turn, None)
        .dur(started.elapsed().as_millis() as u64)
        .name(door)
        .outcome(outcome)
        .n1(before)
        .n2(after)
        .attr("before_ledger", ledger.0)
        .attr("after_ledger", ledger.1)
        .attr("unit", unit)
        .attr("sent_before", sent_before)
        .attr("sent_after", parts.total())
        .attr("system", parts.system)
        .attr("tools", parts.tools)
        .attr("template", parts.template)
        .attr("summary", parts.summary)
        .attr("tail", parts.tail)
        .attr("late", parts.late);
    let event = match why {
        Some(why) => event.attr("why", why),
        None => event,
    };
    event.emit();
}

/// The wall's wait: from the hit to the first token a live round answered with, or to the turn's
/// end when no token came. `n3` is the round's own time to first token; `first_token` says when that
/// is only its wall time (`round-end`).
#[allow(clippy::too_many_arguments)]
pub(crate) fn window_full_ttft(
    session: &str,
    hit: &WallHit,
    outcome: &str,
    turn: &str,
    round: Option<u32>,
    n1: u64,
    n3: Option<u64>,
    first_token: Option<&'static str>,
    provider: &str,
    model: &str,
) {
    if !letibot_metrics::enabled() {
        return;
    }
    let door = format!("{provider}/{model}");
    let mut e = Event::new(kind::WINDOW_FULL_TTFT)
        .at(hit.ts_ms)
        .dur(n1)
        .session(session)
        .turn(turn, round)
        .name(door)
        .outcome(outcome)
        .n1(n1)
        .n2(hit.fold_ms)
        .attr("provider", provider)
        .attr("model", model)
        .attr("how", hit.how)
        .attr("rounds", hit.round)
        .attr("folds_ok", hit.folds_ok)
        .attr("folds_failed", hit.folds_failed)
        .attr("resident", hit.resident)
        .attr("window", hit.window)
        .attr("unit", hit.unit.as_str());
    if let Some(ms) = n3 {
        e = e.n3(ms);
    }
    if let Some(what) = first_token {
        e = e.attr("first_token", what);
    }
    e.emit();
}

/// [`compaction`] for the operator's `/compact` (`Sessions::compact`), measured off the harness.
pub fn operator_compaction(
    h: &crate::harness::Harness,
    before: u64,
    sent_before: u64,
    started: Instant,
    ok: bool,
) {
    let after = h.ledger_len() as u64;
    let c = h.config();
    let parts = h.sent_parts();
    compaction(
        &c.session_id,
        "operator",
        if ok { "ok" } else { "failed" },
        started,
        (h.wall_count(before), h.wall_count(after)),
        (before, after),
        (sent_before, parts),
        &h.token_unit(),
        None,
    );
}

/// A turn stopped at the context wall - the turn tail, which every wall reaches through.
pub fn wall(session: &str, turn: &str, e: &HarnessError, continues: usize) {
    let HarnessError::ContextWall {
        rounds,
        resident,
        window,
        unit,
        ledger,
        ..
    } = e
    else {
        return;
    };
    if !letibot_metrics::enabled() {
        return;
    }
    Event::new(kind::WALL)
        .session(session)
        .turn(turn, None)
        .outcome("stopped")
        .n1(*resident)
        .n2(*window)
        .n3(*rounds as u64)
        .attr("unit", unit.as_str())
        .attr("ledger_resident", ledger.0)
        .attr("ledger_window", ledger.1)
        .attr("continues", continues)
        .emit();
}

/// A wall controller transition (`crate::wall`) - the judgement a fold is given once a
/// count is Same kind as [`wall`] (the turn stop), told apart by `outcome`
/// `helped`, `escalated`, `stuck`, `released`.
pub fn wall_change(session: &str, c: &crate::wall::Change, window: u64, unit: &str) {
    if !letibot_metrics::enabled() {
        return;
    }
    use crate::wall::Change;
    let (outcome, fold, next, before, measured) = match *c {
        Change::Helped {
            fold,
            before,
            measured,
            ..
        } => ("helped", fold.name(), "", before, measured),
        Change::Escalated {
            fold,
            next,
            before,
            measured,
            ..
        } => ("escalated", fold.name(), next.name(), before, measured),
        Change::Stuck { before, measured } => ("stuck", "sliced", "", before, measured),
        Change::Released { measured } => ("released", "", "", 0, measured),
    };
    let turn = now_of(session).and_then(|(t, _)| t).unwrap_or_default();
    Event::new(kind::WALL)
        .session(session)
        .turn(&turn, None)
        .outcome(outcome)
        .n1(before)
        .n2(measured)
        .n3(window)
        .attr("fold", fold)
        .attr("next", next)
        .attr("unit", unit)
        .emit();
}

/// A context claim, judged - beside the jsonl line. The sentence travels as the `snippet`, which
/// the writer keeps for this kind by default and strips if `[metrics] snippets` says otherwise.
pub fn context_claim(session: &str, f: &crate::context_claim::Finding) {
    if !letibot_metrics::enabled() {
        return;
    }
    use crate::context_claim::Verdict;
    let (turn, rounds) = now_of(session).unwrap_or((None, 0));
    let outcome = match (&f.verdict, f.fill) {
        (Verdict::Slap(_), _) => "slapped",
        (Verdict::Repeated(_), _) => "repeated",
        (Verdict::Quiet, Some(fill)) if fill.at_wall => "at-wall",
        (Verdict::Quiet, Some(_)) => "true-report",
        (Verdict::Quiet, None) => "unmeasured",
    };
    Event::new(kind::CONTEXT_CLAIM)
        .session(session)
        .turn(turn.as_deref().unwrap_or(""), rounds.checked_sub(1))
        .outcome(outcome)
        .n1(f.fill.map(|x| x.resident).unwrap_or(0))
        .n2(f.fill.map(|x| x.window).unwrap_or(0))
        .n3((f.claim.score * 1000.0).round().max(0.0) as u64)
        .attr(
            "snippet",
            f.claim.sentence.chars().take(200).collect::<String>(),
        )
        .emit();
}

/// The daemon's memory - memwatch, every fifth tick and at every census step.
pub fn mem_sample(
    rss: u64,
    live: usize,
    peak: usize,
    threads: usize,
    census: &[(letibot_sessionlog::hub::HubCensus, usize)],
) {
    if !letibot_metrics::enabled() {
        return;
    }
    let sessions = census.len();
    let heads: usize = census.iter().map(|(c, _)| c.heads).sum();
    // The term was about, on the series: what the HARNESSES hold, which the hub's own
    // numbers (a log, a view, a queue) do not include. A `mem.sample` without it charts a
    // daemon's resident memory beside counts that never explain it.
    let harness: usize = census.iter().map(|(c, _)| c.footprint.total()).sum();
    const MIB: u64 = 1 << 20;
    Event::new(kind::MEM_SAMPLE)
        .n1(rss / MIB)
        .n2(live as u64 / MIB)
        .n3(peak as u64 / MIB)
        .attr("threads", threads)
        .attr("sessions", sessions)
        .attr("heads", heads)
        .attr("harness_mib", harness / MIB as usize)
        .emit();
}

/// One delta-turn door's request: how it went out, the bytes it saved, and the state the server
/// reported.
pub fn delta_turn(session: &str, t: &letibot_provider::delta_turns::Turn) {
    if !letibot_metrics::enabled() {
        return;
    }
    let turn = now_of(session).and_then(|(t, _)| t).unwrap_or_default();
    let r = t.reported.as_ref();
    Event::new(kind::DELTA_TURN)
        .session(session)
        .turn(&turn, None)
        .name(t.door.as_str())
        .outcome(t.outcome.word())
        .n1(t.sent_bytes as u64)
        .n2(t.full_bytes as u64)
        .n3(t.saved_bytes() as u64)
        .attr("model", t.model.as_str())
        .attr("messages", t.messages as u64)
        .attr("wasted_bytes", t.wasted_bytes as u64)
        .attr_opt(
            "hit",
            r.and_then(|r| r.hit.clone()).or(t.hit_header.clone()),
        )
        .attr_opt("tier", r.and_then(|r| r.tier.clone()))
        .attr_opt("age_s", r.and_then(|r| r.age_s))
        .attr_opt("prefilled", r.and_then(|r| r.prefilled))
        .attr_opt("reused", r.and_then(|r| r.reused))
        .attr_opt("miss_reason", t.miss_reason.clone())
        .attr_opt("no_record", r.and_then(|r| r.reason.clone()))
        .emit();
}

/// One request's wait in a door's own queue.
pub fn queue_wait(session: &str, r: &letibot_provider::queue_position::Report) {
    if !letibot_metrics::enabled() {
        return;
    }
    let turn = now_of(session).and_then(|(t, _)| t).unwrap_or_default();
    Event::new(kind::QUEUE_WAIT)
        .session(session)
        .turn(&turn, None)
        .name(r.host.as_str())
        .outcome(r.outcome)
        .n1(r.queued_ms)
        .n2(r.restore_ms)
        .n3(r.max_position)
        .attr_opt("seat_ms", r.seat_ms)
        .attr_opt("tier", r.tier.clone())
        .attr_opt("server_queued_ms", r.server_queued_ms)
        .emit();
}

#[cfg(test)]
mod tests {
    use super::*;
    use letibot_sessionlog::CommandKind;

    fn reply() -> Reply {
        Reply {
            text: String::new(),
            metrics: Vec::new(),
            rounds: 1,
            tool_calls: 0,
            truncated: false,
        }
    }

    /// c12d044 as a number: the wait is dequeue minus the head's submit, the run is the
    /// dispatch, and the verb is the command's own.
    #[test]
    fn a_worker_command_row_is_its_wait_and_its_run() {
        let cmd = QueuedCommand {
            head_id: "h1".into(),
            identity: "dead".into(),
            client_request_id: "c1".into(),
            at_seq: 0,
            enqueued_ms: 1_000,
            kind: CommandKind::Prompt {
                text: "hi".into(),
                attachments: Vec::new(),
                context: None,
                from: None,
                delivery: Default::default(),
            },
        };
        let ((), got) = letibot_metrics::capture(|| {
            let at = Clock {
                ms: 30_000,
                at: Instant::now(),
            };
            worker_cmd("s-1", &cmd, at, &crate::sessions::Outcome::Ignored);
        });
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].kind, kind::WORKER_CMD);
        assert_eq!(got[0].name.as_deref(), Some("prompt"));
        assert_eq!(got[0].n[0], Some(29_000), "29 s in the queue");
        assert_eq!(got[0].ts_ms, 30_000, "stamped at the dequeue");
    }

    /// The record is the delivery row - mid-turn when the session's turn has run a round, at the
    /// turn's start otherwise; the wait, the rule and the batch carried over.
    #[test]
    fn a_delivery_row_knows_whether_it_interrupted_a_turn() {
        use crate::delivery::{Delivered, ResultKind, Rule, Why};
        let at = std::time::UNIX_EPOCH + std::time::Duration::from_secs(100);
        let d = Delivered {
            handle: "j7",
            kind: ResultKind::Job,
            arrived: at,
            delivered: at + std::time::Duration::from_millis(4_500),
            rule: Rule::Immediate(Why::Needed),
            batch: 2,
        };
        let mut meter = TurnMeter::default();
        let ((), got) = letibot_metrics::capture(|| {
            meter.begin("s-d", "prompt", 0, None);
            delivered("s-d", &d);
            NOW.with(|n| n.borrow_mut().insert("s-d".into(), (Some("t#1".into()), 2)));
            delivered("s-d", &d);
        });
        assert_eq!(got.len(), 2);
        assert_eq!(got[0].get("mid_turn"), Some(&false.into()));
        assert_eq!(got[0].get("door"), Some(&"turn-start".into()));
        assert_eq!(got[1].get("mid_turn"), Some(&true.into()));
        assert_eq!(got[1].turn_id.as_deref(), Some("t#1"));
        assert_eq!(got[1].round, Some(1));
        assert_eq!(got[1].dur_ms, Some(4_500), "arrived → delivered");
        assert_eq!(got[1].outcome.as_deref(), Some("immediate"));
        assert_eq!(got[1].get("rule"), Some(&"immediate:needed".into()));
        assert_eq!(got[1].n[0], Some(2), "the batch");
    }

    /// A wake says what woke it, and the turn it starts carries the cause.
    #[test]
    fn a_wake_row_names_its_first_cause_and_the_turn_carries_it() {
        let mut meter = TurnMeter::default();
        let ((), got) = letibot_metrics::capture(|| {
            meter.begin("s-w", "wake", 5, Some((10, 100)));
            wake(
                &mut meter,
                "s-w",
                &[("queue", 0), ("monitor", 0), ("result", 2), ("due", 1)],
                true,
            );
            meter.end("s-w", "tr", Some(&Ok(reply())), |_| None);
        });
        let w = got.iter().find(|e| e.kind == kind::WAKE).unwrap();
        assert_eq!(w.name.as_deref(), Some("result"));
        assert_eq!(w.outcome.as_deref(), Some("ran"));
        assert_eq!(w.n[0], Some(3));
        let s = got.iter().find(|e| e.kind == kind::TURN_START).unwrap();
        assert_eq!(s.name.as_deref(), Some("wake"));
        assert_eq!(s.get("cause"), Some(&"result".into()));
        assert_eq!(s.ts_ms, 5, "stamped when it began");
        assert_eq!((s.n[0], s.n[1]), (Some(10), Some(100)), "fill and window");
    }

    /// Did the turn a check opened touch the row it named?
    #[test]
    fn a_nag_follow_up_says_whether_the_named_row_moved() {
        for (after, want) in [
            (Some("completed"), "touched"),
            (Some("pending"), "untouched"),
        ] {
            let mut meter = TurnMeter::default();
            let ((), got) = letibot_metrics::capture(|| {
                meter.begin("s-n", "nag", 0, None);
                meter.nag(
                    "s-n",
                    Some("finish the migration"),
                    Some("pending".into()),
                    true,
                );
                meter.end("s-n", "tr", Some(&Ok(reply())), |row| {
                    assert_eq!(row, "finish the migration");
                    after.map(str::to_string)
                });
            });
            let nag = got.iter().find(|e| e.kind == kind::NAG).unwrap();
            assert_eq!(nag.get("operator_row"), Some(&true.into()));
            let f = got.iter().find(|e| e.kind == kind::NAG_FOLLOWUP).unwrap();
            assert_eq!(f.outcome.as_deref(), Some(want));
        }
    }

    #[test]
    fn a_door_that_ran_no_turn_writes_no_turn_rows() {
        let mut meter = TurnMeter::default();
        let ((), got) = letibot_metrics::capture(|| {
            meter.begin("s-e", "wake", 0, None);
            meter.end("s-e", "tr", None, |_| None);
        });
        assert!(got.is_empty(), "{got:#?}");
    }

    #[test]
    fn a_wall_row_carries_both_units() {
        let e = HarnessError::ContextWall {
            rounds: 3,
            resident: 990_000,
            window: 1_000_000,
            unit: "deepseek tokens".into(),
            ledger: (3_400_000, 3_500_000),
            work: crate::harness::Worktree::Clean,
        };
        let ((), got) = letibot_metrics::capture(|| wall("s", "t#1", &e, 1));
        assert_eq!(got[0].n, [Some(990_000), Some(1_000_000), Some(3)]);
        assert_eq!(got[0].get("ledger_resident"), Some(&3_400_000u64.into()));
        assert_eq!(got[0].get("continues"), Some(&1.into()));
    }

    /// An OpenAI-compatible door answers `stop` on a clean turn and `tool_calls` on a clean turn that
    /// used a tool, and both arrive as `FinishReason::Other` — so both are the provider's own words in
    /// `finish_word`. A tool-using turn logs `fail: null`: it is a turn that worked, and a placement
    /// policy must not be taught that every tool call is a failure.
    #[test]
    fn a_clean_tool_using_turn_ends_with_no_failure() {
        for finish in [
            "stop",
            "tool_calls",
            "eos",
            "word",
            "end_turn",
            "unrecognised",
        ] {
            assert_eq!(
                turn_ending(&Ok(reply()), Some(finish)),
                (finish.to_string(), None),
                "{finish} is a clean ending"
            );
        }
        // A turn that ran out of output fails at the length word, and a door that calls its ending
        // `length` fails the same way without the flag.
        assert_eq!(
            turn_ending(
                &Ok(Reply {
                    truncated: true,
                    ..reply()
                }),
                Some("length"),
            ),
            ("length".into(), Some("length".into()))
        );
        for word in FAIL_WORDS {
            assert_eq!(
                turn_ending(&Ok(reply()), Some(word)).1,
                Some(word.to_string()),
                "{word} is on the list"
            );
        }
        // No finish word at all: the turn ended, and nothing failed.
        assert_eq!(turn_ending(&Ok(reply()), None), ("eos".into(), None));
    }
}
