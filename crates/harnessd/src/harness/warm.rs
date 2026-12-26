//! R567: after a switch lands while no turn runs, warm the new door's prompt cache in the
//! background with the session's current prefix and transcript, generation capped at one token.
//! A prompt arriving meanwhile cancels it; a metered cloud door is not warmed by default.
//!
//! R742 sends the SAME request for a different reason: to hold a door's cache open across a gap the
//! session is idle in, when the keeps needed to bridge it cost less at the cached rate than the one
//! re-prefill they replace. The gate for that is [`keep_warm_plan`], and it is arithmetic on the
//! door's own record (`letibot_provider::cache_rules`), never a guess about a provider. Where the
//! keeps cannot pay for the gap, [`CacheGap::LeftToLapse`] hands it to [`Harness::cold_wake_fold`]:
//! fold the transcript now, while the server still holds the prefix, instead of reading it cold at
//! the wake.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use letibot_backend::{Delta, StreamFlow, TurnRequest};
use letibot_sessionlog::SessionEvent;
use letibot_transcript::TranscriptItem;

use super::*;
use crate::instruments;

/// The background warm-up a switch started. Dropping it cancels the request.
pub(crate) struct WarmUp {
    cancel: Arc<AtomicBool>,
    what: String,
}

/// Why a one-token background request is going out. The request is identical; what differs is who
/// decided to send it, and the word the instrument row and the session's line carry - so "how many
/// warm-ups, and how many of them keep-warms" is one query on one kind.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WarmKind {
    /// R567: the door a switch just landed on.
    Switch,
    /// R742: the door's own TTL, about to lapse with a wake scheduled past it.
    Keep,
}

impl WarmKind {
    fn what(&self, door: &str) -> String {
        match self {
            WarmKind::Switch => format!("warming {door}"),
            WarmKind::Keep => format!("keeping {door} warm"),
        }
    }

    fn outcome(&self) -> &'static str {
        match self {
            WarmKind::Switch => "warm",
            WarmKind::Keep => "keep-warm",
        }
    }

    fn said(&self) -> &'static str {
        match self {
            WarmKind::Switch => "the new door holds this session's prompt: warm",
            WarmKind::Keep => "this session's prompt is held on the door: keep-warm",
        }
    }
}

impl Drop for WarmUp {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::SeqCst);
    }
}

/// The request one door is warmed with, kept owned so it can run off this session's thread.
enum Job {
    Provider(ProviderWarm),
    Local(LocalWarm),
}

struct ProviderWarm {
    backend: Box<dyn letibot_backend::MessagesBackend>,
    system: String,
    tools_json: Vec<String>,
    items: Vec<TranscriptItem>,
    thinking: Option<bool>,
}

struct LocalWarm {
    endpoint: Endpoint,
    sampling: serde_json::Value,
    prompt: Vec<u32>,
    session_id: String,
}

enum Outcome {
    Warmed {
        prompt: u64,
        cached: u64,
        generated: u64,
        micros: Option<u64>,
    },
    Failed(String),
}

impl Outcome {
    fn tokens(&self) -> (u64, u64, u64, Option<u64>) {
        match self {
            Outcome::Warmed {
                prompt,
                cached,
                generated,
                micros,
            } => (*prompt, *cached, *generated, *micros),
            Outcome::Failed(_) => (0, 0, 0, None),
        }
    }
}

/// Whether a switch to this door warms at all. Only a self-hosted door does, unless
/// `LETIBOT_WARM_ON_SWITCH=all|cloud` opts a metered one in (or `off` turns the feature out).
fn warm_enabled(self_hosted: bool) -> bool {
    match std::env::var("LETIBOT_WARM_ON_SWITCH").ok().as_deref() {
        Some("0" | "off" | "false" | "no") => false,
        Some("1" | "on" | "true" | "yes" | "all" | "cloud") => true,
        _ => self_hosted,
    }
}

fn warming_total(h: &Harness) -> u64 {
    (h.session.ledger.len() as u64).max(1)
}

/// R742: what the cache clock answers for one idle session. Three answers because there are two
/// actions and one is the other's fallback: a gap the keeps cannot pay for is exactly the gap worth
/// folding, and a gap nobody was asked about is neither.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CacheGap {
    /// Hold the door open: send a keep-warm in this long, and again at each lapse after it.
    Hold(Duration),
    /// The cache will lapse before the wake and the keeps needed to bridge it cost more than the one
    /// re-prefill they replace. [`Harness::cold_wake_fold`] is the other action on this answer.
    LeftToLapse { ttl: Duration, wake_in: Duration },
    /// Nothing to act on: no rule for the door, no TTL to time anything by, no wake at a known
    /// instant, the wake lands inside one TTL, or the operator asked for no background requests on
    /// this door - which rules out the fold as much as the keep.
    Nothing,
}

/// R742: the resident size from which a cold re-prefill is worth folding to avoid. The operator's
/// number. Below it the wake's cold read is the smaller of the two costs, and a fold would spend a
/// summary turn and the detail it drops to save less than that. Above it the same transcript is read
/// cold twice - once by the fold the session meets at the context wall eventually anyway, once by
/// the wake - and doing the fold while the prefix is still cached is the cheaper of the two orders.
pub const COLD_WAKE_FOLD_TOKENS: u64 = 300_000;

/// `LETIBOT_COLD_WAKE_FOLD_TOKENS` moves the bound; `off` or `0` turns the fold out and leaves the
/// keep-warm alone. A value that does not parse is the default and not zero: a typo in the
/// environment should not fold every idle session on the box.
pub(crate) fn cold_wake_fold_bound(env: &dyn Fn(&str) -> Option<String>) -> u64 {
    match env("LETIBOT_COLD_WAKE_FOLD_TOKENS")
        .as_deref()
        .map(str::trim)
    {
        None => COLD_WAKE_FOLD_TOKENS,
        Some("off" | "0") => 0,
        Some(n) => n.parse().unwrap_or(COLD_WAKE_FOLD_TOKENS),
    }
}

/// R742: what to do about a door's cache for a session that is idle with a wake scheduled past the
/// door's TTL. Pure, because the whole decision is arithmetic a test can pin: the door's record,
/// what `providers.toml` and the environment say about keep-warming, and how far off the wake is.
///
/// The keep is sent when the keeps needed to bridge the gap cost less at the cached rate than the
/// one re-prefill they replace. Kimi's five-minute tier, at a tenth of the uncached rate, is the
/// case where that stops being true past about fifty minutes, which is why this is arithmetic and
/// not a per-vendor flag - and where it stops being true the answer is [`CacheGap::LeftToLapse`],
/// not silence. A written `keep_warm = true` outranks the arithmetic and nothing else outranks it.
///
/// Otherwise the keep goes a little inside the TTL, and repeats for as long as the wake stays
/// scheduled: a wake that moves out is re-priced at each keep, so a gap that grows past the point
/// where the arithmetic stops paying stops itself.
pub(crate) fn keep_warm_plan(
    rule: Option<&letibot_provider::cache_rules::CacheRule>,
    stated: Option<bool>,
    wake_in: Option<Duration>,
    env: &dyn Fn(&str) -> Option<String>,
) -> CacheGap {
    let Some(rule) = rule else {
        return CacheGap::Nothing;
    };
    // `keep_warm = false` in the file ends the question for this door, both actions. `keep_warm =
    // true` is the operator's word that this door is worth holding open even where the numbers say
    // otherwise - the door they pay for a warm answer on, and the only way to hold a self-run door
    // nobody priced. With neither, the environment decides who is eligible and the arithmetic
    // decides each gap.
    if stated == Some(false)
        || (stated != Some(true) && !letibot_provider::cache_rules::keep_warm_enabled(rule, env))
    {
        return CacheGap::Nothing;
    }
    let Some(wake_in) = wake_in else {
        return CacheGap::Nothing;
    };
    // A door that does not say its TTL gives no period to act on: no moment to send a keep at, and
    // no instant at which the cache is known to be gone. `keep_warm = true` does not lift this: it
    // is a yes about cost, not a clock.
    let Some(ttl) = rule.ttl_s else {
        return CacheGap::Nothing;
    };
    let (ttl, wake_ms) = (Duration::from_secs(ttl), wake_in.as_millis() as u64);
    if wake_in <= ttl {
        return CacheGap::Nothing;
    }
    if stated != Some(true) && !rule.keep_warm_is_cheaper(0, wake_ms) {
        return CacheGap::LeftToLapse { ttl, wake_in };
    }
    // 90% of the TTL, so the keep lands before the entry ages out rather than on its boundary.
    CacheGap::Hold(Duration::from_secs(ttl.as_secs().saturating_mul(9) / 10))
}

impl Harness {
    /// Cancel a warm-up still running: a prompt is going out now, or another switch replaced it.
    pub(crate) fn cancel_warm_up(&mut self) {
        if let Some(w) = self.warm.take() {
            w.cancel.store(true, Ordering::SeqCst);
            self.hub.publish(SessionEvent::Filling {
                what: w.what.clone(),
                unit: "tokens".into(),
                done: 0,
                total: 0,
            });
        }
    }

    /// Start a background warm-up for the door a switch just landed on. Nothing starts while a
    /// turn runs, and a metered cloud door is skipped unless the knob says otherwise.
    pub(crate) fn start_warm_up(&mut self) {
        self.cancel_warm_up();
        if self.prompt_in_flight.load(Ordering::SeqCst) || self.turn_open {
            return;
        }
        let Some(pc) = self.cfg.provider.clone() else {
            self.start_local_warm_up();
            return;
        };
        let self_hosted = pc.self_hosted(self.cfg.providers_file.as_deref());
        if !warm_enabled(self_hosted) {
            return;
        }
        if let Some(job) = self.provider_warm_job(&pc) {
            self.spawn_warm_as(job, WarmKind::Switch);
        }
    }

    /// R742: hold this door's cache open. The caller (`Sessions::keep_warms_due`) already asked
    /// [`keep_warm_check`] and got an instant; this is the send, and it refuses while a prompt is in
    /// flight or a turn is open, because a turn refreshes the cache by itself and better.
    pub(crate) fn keep_warm_now(&mut self) -> bool {
        if self.prompt_in_flight.load(Ordering::SeqCst) || self.turn_open {
            return false;
        }
        // A session on the daemon's own server is not on this path: its warmth is answered by the
        // probe (`prefix_cache`), not by a TTL a page published. A `hosting = "self"` door written
        // in providers.toml has a provider entry and is reached here like any other.
        let Some(pc) = self.cfg.provider.clone() else {
            return false;
        };
        let Some(job) = self.provider_warm_job(&pc) else {
            return false;
        };
        self.spawn_warm_as(job, WarmKind::Keep);
        true
    }

    /// Whether this session should hold its door's cache open, and how long from now the next
    /// keep-warm goes. See [`keep_warm_plan`]; `CacheGap::Nothing` is "do not".
    pub(crate) fn keep_warm_check(&self) -> CacheGap {
        let Some(pc) = self.cfg.provider.as_ref() else {
            return CacheGap::Nothing;
        };
        let reg = letibot_provider::registry::Registry::read(self.cfg.providers_file.as_deref());
        keep_warm_plan(
            pc.cache_rule(&reg).as_ref(),
            reg.keep_warm(&pc.name),
            self.nag_next(),
            &|k| std::env::var(k).ok(),
        )
    }

    /// R742: fold the transcript now, while the door still holds this session's prefix, because its
    /// cache is going to lapse before the next scheduled wake and the conversation is large enough
    /// that the wake would read the whole of it cold. The fold's own ask reads what the server
    /// already holds, so it goes out at the cached rate; asked at the wake it would cost a cold
    /// prefill of everything, and the fold would then be paid for on top of that.
    ///
    /// Refuses while a prompt is in flight or a turn is open (a turn refreshes the cache better, and
    /// a fold under one would race it), while a fold is already running, when the no-progress guard
    /// has stood automatic compaction down (a fold that did not help once is not going to help
    /// here), when no window is known to plan a fold inside, and under `bound`.
    pub(crate) fn cold_wake_fold(&mut self, bound: u64, ttl: Duration, wake_in: Duration) -> bool {
        if bound == 0
            || self.prompt_in_flight.load(Ordering::SeqCst)
            || self.turn_open
            || self.compacting
            || !self.cfg.auto_compact
            || self.no_window_to_fold_in().is_some()
        {
            return false;
        }
        let now = self.measure_resident();
        if now.tokens < bound {
            return false;
        }
        let (w, h) = self.cfg.shown_wall();
        let unit = self.token_unit();
        let basis = now.basis();
        // The sent prompt, late block included: the count `meter_compaction` reads after the fold,
        // so a fold that failed reads as the same ledger twice and not as a small one.
        let ledger_before = self.sent_len();
        eprintln!(
            "  {}: cold wake: {} {} resident{basis}, this door holds a cached prefix for {} and the \
             next wake is in {} - folding now rather than reading it cold then",
            self.cfg.session_id,
            now.tokens,
            unit,
            crate::restart::span(ttl),
            crate::restart::span(wake_in),
        );
        self.hub.warn(
            "compacting",
            format!(
                "{r} {unit} resident{basis}. This door holds a cached prefix for {ttl} and the \
                 next scheduled wake is in {wake}, so the fold is done NOW, while the server still \
                 holds the prefix, instead of the wake paying a cold prefill of the whole \
                 conversation. This is a cost decision, not a judgement about the conversation.",
                r = now.tokens,
                ttl = crate::restart::span(ttl),
                wake = crate::restart::span(wake_in),
            ),
        );
        let started = Instant::now();
        let sent_before = self.sent_len();
        // A fold between two turns is a wall the session is waiting out; the next turn's first token
        // answers it, or that turn's end closes it unanswered.
        self.hit_the_wall("cold-wake", 0, now.tokens, w, unit.clone());
        let out = self.compact_with(crate::wall::Fold::Ordinary);
        let ok = out.is_ok();
        let stopped = out
            .as_ref()
            .err()
            .map(crate::harness::wall::compaction_failed_because);
        match out {
            Ok(report) => self.report_the_fold(report, now.tokens, w, h, unit),
            Err(e) => {
                eprintln!("  {}: cold-wake fold FAILED: {e}", self.cfg.session_id);
                self.hub.warn(
                    "auto_compact_failed",
                    format!(
                        "the fold meant to spare this session a cold prefill at its next wake did \
                         not run: {e}. Nothing changed; the wake reads what is there, and \
                         `/compact` runs the fold again."
                    ),
                );
            }
        }
        self.meter_compaction(
            "cold-wake",
            ok,
            started,
            (now.tokens, ledger_before, sent_before),
            stopped,
        );
        ok
    }

    /// The request a background warm-up carries for this door: the system prefix, the tool
    /// definitions and the transcript as they stand. `None` when the door cannot be built at all.
    fn provider_warm_job(&self, pc: &crate::config::ProviderConfig) -> Option<Job> {
        let built = crate::harness::open::build_provider(
            pc,
            self.cfg.providers_file.as_deref(),
            crate::harness::open::provider_notes(&self.hub),
            self.cfg.deadlines_for(Some(pc)),
            self.cfg.effort.as_deref(),
            Some(crate::harness::open::provider_refusals(&self.cfg)),
            self.cfg.image_budget_for(Some(pc)),
            Some(self.cfg.session_id.as_str()),
            Some("warm"),
            letibot_provider::priority::Waiting::nobody(),
        )
        .ok()?;
        let backend = crate::harness::open::scoped_provider(
            built,
            self.picture_marks.clone(),
            Some(crate::harness::open::persist_marks(
                self.cfg.store_at(),
                self.cfg.session_id.clone(),
            )),
        );
        Some(Job::Provider(ProviderWarm {
            backend,
            system: self.provider_system(),
            tools_json: self.prefix.tools_json.clone(),
            items: self.session.items.clone(),
            thinking: self.engine.thinking,
        }))
    }

    fn start_local_warm_up(&mut self) {
        if !warm_enabled(true) || self.engine.vocab().is_bytes() {
            return;
        }
        let prompt = self.session.prompt_tokens();
        if prompt.is_empty()
            || !letibot_transcript::media::media_in_order(&self.session.items).is_empty()
        {
            return;
        }
        self.spawn_warm(Job::Local(LocalWarm {
            endpoint: self.engine.endpoint.clone(),
            sampling: self.engine.sampling.clone(),
            prompt,
            session_id: self.cfg.session_id.clone(),
        }));
    }

    fn spawn_warm(&mut self, job: Job) {
        self.spawn_warm_as(job, WarmKind::Switch);
    }

    fn spawn_warm_as(&mut self, job: Job, kind: WarmKind) {
        let door = self.model_name();
        let model = if self.cfg.provider.is_none() && !self.engine.model.is_empty() {
            self.engine.model.clone()
        } else {
            door.clone()
        };
        let what = kind.what(&door);
        let cancel = Arc::new(AtomicBool::new(false));
        let hub = self.hub.clone();
        let session_id = self.cfg.session_id.clone();
        let transcript = self.transcript_id.clone();
        let total = warming_total(self);
        hub.publish(SessionEvent::Filling {
            what: what.clone(),
            unit: "tokens".into(),
            done: 0,
            total,
        });
        let flag = cancel.clone();
        self.warm = Some(WarmUp {
            cancel,
            what: what.clone(),
        });
        std::thread::spawn(move || {
            let started = Instant::now();
            let outcome = match job {
                Job::Provider(p) => warm_provider(p, &hub, &flag, &what),
                Job::Local(l) => warm_local(l, &hub, &flag, &what),
            };
            let wall_ms = started.elapsed().as_millis() as u64;
            let (prompt, cached, generated, micros) = outcome.tokens();
            if flag.load(Ordering::SeqCst) {
                instruments::warm_up(
                    &session_id,
                    &transcript,
                    &model,
                    "cancelled",
                    prompt,
                    cached,
                    generated,
                    micros,
                    wall_ms,
                );
                return;
            }
            hub.publish(SessionEvent::Filling {
                what: what.clone(),
                unit: "tokens".into(),
                done: 0,
                total: 0,
            });
            match outcome {
                Outcome::Warmed { .. } => {
                    instruments::warm_up(
                        &session_id,
                        &transcript,
                        &model,
                        kind.outcome(),
                        prompt,
                        cached,
                        generated,
                        micros,
                        wall_ms,
                    );
                    eprintln!(
                        "harnessd: {} {model}: {prompt} prompt, {cached} cached, \
                         {generated} generated in {wall_ms} ms",
                        match kind {
                            WarmKind::Switch => "warm",
                            WarmKind::Keep => "keep-warm",
                        }
                    );
                    hub.warn("model_warm", kind.said());
                }
                Outcome::Failed(why) => {
                    instruments::warm_up(
                        &session_id,
                        &transcript,
                        &model,
                        "failed",
                        0,
                        0,
                        0,
                        None,
                        wall_ms,
                    );
                    eprintln!("harnessd: warm {model} failed: {why}");
                }
            }
        });
    }
}

fn warm_provider(job: ProviderWarm, hub: &Hub, cancel: &AtomicBool, what: &str) -> Outcome {
    let ProviderWarm {
        backend,
        system,
        tools_json,
        items,
        thinking,
    } = job;
    // The same bytes the round will send, or the warmed prefix is not the one it reads.
    let items = letibot_transcript::blob::hydrated(&items);
    let req = TurnRequest {
        system: &system,
        tools_json: &tools_json,
        items: &items,
        tail: &[],
        max_output_tokens: Some(1),
        thinking,
        json: false,
    };
    let mut last: Option<(u64, u64)> = None;
    let mut on_delta = |d: &Delta| -> StreamFlow {
        if cancel.load(Ordering::SeqCst) {
            return StreamFlow::Stop;
        }
        if let Delta::Progress {
            total, processed, ..
        } = d
            && *total > 0
            && last != Some((*processed, *total))
        {
            last = Some((*processed, *total));
            hub.publish(SessionEvent::Filling {
                what: what.to_string(),
                unit: "tokens".into(),
                done: *processed,
                total: *total,
            });
        }
        StreamFlow::Continue
    };
    match backend.complete(&req, &mut on_delta) {
        Ok(done) => Outcome::Warmed {
            prompt: done.cost.prompt_tokens,
            cached: done.cost.cached_tokens,
            generated: done.cost.generated_tokens,
            micros: done.cost.micros_usd,
        },
        Err(letibot_backend::BackendError::Aborted) => Outcome::Failed("aborted".into()),
        Err(e) => Outcome::Failed(e.to_string()),
    }
}

fn warm_local(job: LocalWarm, hub: &Hub, cancel: &AtomicBool, what: &str) -> Outcome {
    let LocalWarm {
        endpoint,
        sampling,
        prompt,
        session_id,
    } = job;
    let mut body = serde_json::json!({
        "prompt": prompt,
        "cache_prompt": true,
        "return_progress": true,
        "timings_per_token": true,
        "return_tokens": false,
        "stream": true,
        "n_predict": 1,
    });
    if let Some(obj) = sampling.as_object() {
        for (k, v) in obj {
            body[k] = v.clone();
        }
    }
    // These are the warm-up's own contract, so sampling cannot replace them.
    body["n_predict"] = serde_json::json!(1);
    body["cache_prompt"] = serde_json::json!(true);
    if !session_id.is_empty() {
        body["prompt_cache_key"] = serde_json::json!(session_id);
    }
    let text = body.to_string();
    let posted = if session_id.is_empty() {
        letibot_http::post_json(&endpoint, "/completion", &text)
    } else {
        letibot_http::post_json_with(
            &endpoint,
            "/completion",
            &text,
            &[("X-Session-Id", session_id.as_str())],
        )
    };
    let resp = match posted {
        Ok(b) => b,
        Err(e) => return Outcome::Failed(e.to_string()),
    };
    let mut last: Option<(u64, u64)> = None;
    let mut final_tokens: Option<(u64, u64, u64)> = None;
    let read = resp.for_each_event(|payload| {
        if cancel.load(Ordering::SeqCst) {
            return Ok(letibot_http::Flow::Stop);
        }
        match letibot_turn::completion::classify(payload) {
            Ok(letibot_turn::Chunk::Progress { progress, .. }) => {
                let seen = (progress.processed, progress.total);
                if progress.total > 0 && last != Some(seen) {
                    last = Some(seen);
                    hub.publish(SessionEvent::Filling {
                        what: what.to_string(),
                        unit: "tokens".into(),
                        done: progress.processed,
                        total: progress.total,
                    });
                }
            }
            Ok(letibot_turn::Chunk::Final(f)) => {
                let prompt = if f.n_prompt_tokens > 0 {
                    f.n_prompt_tokens
                } else {
                    f.timings.prompt_n
                };
                final_tokens = Some((prompt, f.timings.cache_n, f.n_decoded));
                return Ok(letibot_http::Flow::Stop);
            }
            Ok(letibot_turn::Chunk::Token { .. }) => {}
            Err(_) => {}
        }
        Ok(letibot_http::Flow::Continue)
    });
    if let Err(e) = read {
        return Outcome::Failed(e.to_string());
    }
    match final_tokens {
        Some((prompt, cached, generated)) => Outcome::Warmed {
            prompt,
            cached,
            generated,
            micros: None,
        },
        None if cancel.load(Ordering::SeqCst) => Outcome::Failed("cancelled".into()),
        None => Outcome::Failed("the door closed without a final frame".into()),
    }
}
