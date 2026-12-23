//! R567: after a switch lands while no turn runs, warm the new door's prompt cache in the
//! background with the session's current prefix and transcript, generation capped at one token.
//! A prompt arriving meanwhile cancels it; a metered cloud door is not warmed by default.
//!
//! R742 sends the SAME request for a different reason: to hold a door's cache open across a gap the
//! session is idle in, when the keeps needed to bridge it cost less at the cached rate than the one
//! re-prefill they replace. The gate for that is [`keep_warm_gap`], and it is arithmetic on the
//! door's own record (`letibot_provider::cache_rules`), never a guess about a provider.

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

/// R742: whether to hold a door's cache open for a session that is idle with a wake scheduled past
/// the door's TTL, and how long to wait between the keeps. Pure, because the whole decision is
/// arithmetic a test can pin: the door's record, what `providers.toml` and the environment say about
/// keep-warming, and how far off the wake is.
///
/// `None` is "do not hold it": there is no rule to price the door by, no TTL to time the keeps by,
/// the operator has said this door is not kept warm, or - the case the brief's example is about -
/// the keeps needed to bridge the gap cost MORE at the cached rate than the one re-prefill they
/// replace. Kimi's five-minute tier, at a tenth of the uncached rate, is that case for any gap past
/// about fifty minutes, which is why this is arithmetic and not a per-vendor flag. A written
/// `keep_warm = true` outranks the arithmetic and nothing else outranks it.
///
/// Otherwise the keep goes a little inside the TTL, and repeats for as long as the wake stays
/// scheduled: a wake that moves out is re-priced at each keep, so a gap that grows past the point
/// where the arithmetic stops paying stops itself.
pub(crate) fn keep_warm_gap(
    rule: Option<&letibot_provider::cache_rules::CacheRule>,
    stated: Option<bool>,
    wake_in: Option<Duration>,
    env: &dyn Fn(&str) -> Option<String>,
) -> Option<Duration> {
    let rule = rule?;
    // `keep_warm = false` in the file ends the question. `keep_warm = true` is the operator's word
    // that this door is worth holding open even where the numbers say otherwise - the door they pay
    // for a warm answer on, and the only way to hold a self-run door nobody priced. With neither,
    // the environment decides who is eligible and the arithmetic decides each gap.
    if stated == Some(false)
        || (stated != Some(true) && !letibot_provider::cache_rules::keep_warm_enabled(rule, env))
    {
        return None;
    }
    let wake_in = wake_in?;
    // A door that does not say its TTL is not keep-warmed: without a period there is no moment to
    // send a keep at, and neither is one whose TTL has already gone by - the next turn pays the
    // re-prefill either way. `keep_warm = true` does not lift this: it is a yes about cost, not a
    // clock.
    let ttl = rule.ttl_s?;
    if wake_in.as_secs() <= ttl {
        return None;
    }
    if stated != Some(true) && !rule.keep_warm_is_cheaper(0, wake_in.as_millis() as u64) {
        return None;
    }
    // 90% of the TTL, so the keep lands before the entry ages out rather than on its boundary.
    Some(Duration::from_secs(ttl.saturating_mul(9) / 10))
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
    /// keep-warm goes. `None` is "do not": no rule for the door, no wake with a known instant, or a
    /// bridge the door's own numbers price above the re-prefill they would save.
    pub(crate) fn keep_warm_check(&self) -> Option<Duration> {
        let pc = self.cfg.provider.as_ref()?;
        let reg = letibot_provider::registry::Registry::read(self.cfg.providers_file.as_deref());
        keep_warm_gap(
            pc.cache_rule(&reg).as_ref(),
            reg.keep_warm(&pc.name),
            self.nag_next(),
            &|k| std::env::var(k).ok(),
        )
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
