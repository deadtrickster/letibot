//! The Anthropic Messages client. `anthropic-version: 2023-06-01`, the last that keeps `temperature`,
//! `top_p`, `top_k`. Thinking is asked as `adaptive` and retried once as `enabled` on a 400; a turn
//! that must not think sends no `thinking`. A rejected signed thinking block is stripped and retried.

pub mod request;
pub mod stream;

#[cfg(test)]
mod tests;

use std::time::{Duration, Instant};

use letibot_backend::{
    BackendCaps, BackendError, Completion, Delta, MessagesBackend, StreamFlow, TurnRequest,
};
use serde_json::{Value, json};

use crate::beat::{
    BEAT, Progress, error_text, lines_off_thread, off_thread, silence_bound, silent_body,
};
use crate::catalogue::Catalogue;
use crate::keys::Credentials;
use crate::messages::Withheld;
use crate::openai::{
    DEFAULT_ANSWER_TIMEOUT, DEFAULT_FIRST_BYTE, DEFAULT_STREAM_SILENCE, Heard, Notes,
};
use crate::presets::Preset;

/// The version every model and every compatible endpoint reads, and the last one where the
/// operator's `temperature`/`top_p`/`top_k` are still fields: `2026-10-21` removes them.
pub const API_VERSION: &str = "2023-06-01";

/// `max_tokens` is REQUIRED and has no default of its own. This is the number a request gets when
/// neither the turn nor the operator's sampling names one, and it has to leave room for thinking:
/// thinking tokens are counted against `max_tokens`.
pub const DEFAULT_MAX_TOKENS: u32 = 8192;

/// The smallest `budget_tokens` the manual thinking mode accepts.
const MIN_BUDGET: u32 = 1024;

/// How a turn asked for thinking, in the three states this API has.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Thinking {
    /// Not asked for: the field is omitted and the model does what it does by default.
    Off,
    /// `{"type": "adaptive"}` - the model decides how much to think.
    Adaptive,
    /// `{"type": "enabled", "budget_tokens": N}` - the mode models before 4.7 have, and the mode
    /// the API asks for by name when it refuses `adaptive`.
    Manual,
}

/// One provider, one model, one key.
pub struct AnthropicProvider {
    preset: &'static Preset,
    model: String,
    url: String,
    creds: Credentials,
    agent: ureq::Agent,
    /// The two deadlines `agent` was built from, kept so setting one never resets the other.
    first_byte: Duration,
    answer: Duration,
    /// The gap an OPEN stream may go quiet for - the third deadline, and not the first byte's.
    stream_silence: Duration,
    /// Ask the provider to think out loud, where it has a switch for it.
    pub thinking: bool,
    /// `temperature` and friends, passed through where the API still has the field.
    pub sampling: Value,
    /// The catalogue this provider looks a model up in: the box's by default, and a caller's
    /// own when a test must not read the machine's files. A shelf rather than the catalogue, so a
    /// cache refreshed mid-session is what the next request reads.
    catalogue: crate::catalogue::Shelf,
    /// Where a fact the operator must read is said: the daemon's hub, through the same closure
    /// the OpenAI client uses.
    notes: Option<Notes>,
    /// `--effort` after the door's clamp; `None` leaves the model's default.
    effort: Option<crate::effort::Effort>,
    effort_note: Option<String>,
    effort_said: std::sync::atomic::AtomicBool,
    /// Where a refusal's whole answer is kept; see [`crate::refusals::RefusalLog`].
    refusals: Option<crate::refusals::RefusalLog>,
}

impl AnthropicProvider {
    pub fn new(preset: &'static Preset, model: Option<&str>, creds: Credentials) -> Self {
        let url = creds.url.clone().unwrap_or_else(|| preset.url.to_string());
        let catalogue = Catalogue::load();
        AnthropicProvider {
            preset,
            model: model
                .map(str::to_string)
                .unwrap_or_else(|| preset.default_model(&catalogue)),
            url,
            creds,
            catalogue: crate::catalogue::Shelf::Current,
            agent: Self::agent(DEFAULT_FIRST_BYTE),
            first_byte: DEFAULT_FIRST_BYTE,
            answer: DEFAULT_ANSWER_TIMEOUT,
            stream_silence: DEFAULT_STREAM_SILENCE,
            thinking: false,
            sampling: json!({}),
            notes: None,
            effort: None,
            effort_note: None,
            effort_said: std::sync::atomic::AtomicBool::new(false),
            refusals: None,
        }
    }

    /// Install where a refusal is recorded: the same sink every client takes, because a protocol
    /// with no record is a protocol whose refusals are diagnosed by guesswork.
    pub fn with_refusal_log(mut self, sink: crate::refusals::RefusalLog) -> Self {
        self.refusals = Some(sink);
        self
    }

    /// The operator's `--effort`, clamped to the levels this door takes
    /// ([`crate::presets::Preset::effort_level`]).
    pub fn with_effort(mut self, effort: Option<&str>) -> Self {
        (self.effort, self.effort_note) = match effort.map(crate::effort::Effort::parse) {
            None => (None, None),
            Some(Ok(asked)) => self.preset.effort_level(asked),
            Some(Err(why)) => (None, Some(format!("effort: {why}; nothing is sent"))),
        };
        self
    }

    /// The sentence the effort clamp owes the operator, if any.
    pub fn effort_notice(&self) -> Option<&str> {
        self.effort_note.as_deref()
    }

    /// The HTTP agent, with the two numbers that decide when a provider that has said nothing is a
    /// failure rather than a hang - the same pair the OpenAI client uses, for the same reason.
    fn agent(first_byte: Duration) -> ureq::Agent {
        let config = ureq::Agent::config_builder()
            .http_status_as_error(false)
            .timeout_connect(Some(Duration::from_secs(20)))
            .timeout_recv_response(Some(first_byte))
            // No total on the body: a long answer is progress, and [`Progress`] bounds the rest.
            .timeout_global(None)
            .build();
        crate::agent::build(config)
    }

    /// How long an answer may go without progress, over the default of
    /// [`DEFAULT_ANSWER_TIMEOUT`].
    pub fn with_response_timeout(mut self, answer: Duration) -> Self {
        self.answer = answer;
        self.agent = Self::agent(self.first_byte.min(answer));
        self
    }

    /// How long this provider may stay silent before its first byte.
    pub fn with_first_byte(mut self, first_byte: Duration) -> Self {
        self.first_byte = first_byte;
        self.agent = Self::agent(first_byte.min(self.answer));
        self
    }

    /// How long an OPEN stream may go without a byte. Its own knob, so widening the wait for a
    /// first byte does not widen the patience for a stalled answer.
    pub fn with_stream_silence(mut self, silence: Duration) -> Self {
        self.stream_silence = silence;
        self
    }

    /// The catalogue this provider reads, instead of the box's.
    pub fn with_catalogue(mut self, catalogue: std::sync::Arc<Catalogue>) -> Self {
        self.catalogue = crate::catalogue::Shelf::pinned(catalogue);
        self
    }

    /// Install the way this provider tells a person something - see [`Notes`].
    pub fn with_notes(mut self, notes: Notes) -> Self {
        self.notes = Some(notes);
        self
    }

    /// What one request may carry, from the one place that reads the catalogue.
    fn senses(&self, req: &TurnRequest<'_>) -> crate::messages::Senses<'_> {
        crate::messages::senses_for(
            &self.catalogue.get(),
            self.preset,
            &self.model,
            crate::messages::carries_pictures(req.items.iter().chain(req.tail.iter())),
        )
    }

    /// The request body, for a test to look at.
    pub fn body(&self, req: &TurnRequest<'_>) -> Result<Value, BackendError> {
        self.body_for(
            req,
            request::Policy {
                senses: self.senses(req),
                withheld: Withheld::nothing(),
                replay_thoughts: true,
            },
            self.thinking_mode(req),
        )
    }

    /// Which thinking mode this request asks for - see [`Thinking`].
    fn thinking_mode(&self, req: &TurnRequest<'_>) -> Thinking {
        // An effort level is a request to think and `off` one not to; the turn's own word wins.
        let by_effort = self.effort.map(|l| l != crate::effort::Effort::Off);
        match req.thinking.or(by_effort).unwrap_or(self.thinking) {
            true => Thinking::Adaptive,
            false => Thinking::Off,
        }
    }

    fn body_for(
        &self,
        req: &TurnRequest<'_>,
        policy: request::Policy<'_>,
        thinking: Thinking,
    ) -> Result<Value, BackendError> {
        let tools = request::tools(req.tools_json).map_err(BackendError::Malformed)?;
        let mut body = json!({
            "model": self.model,
            "max_tokens": self.max_tokens(req),
            "stream": true,
            "messages": request::messages(req.items, req.tail, policy),
        });
        if let Some(system) = request::system(req.system, req.items, true) {
            body["system"] = system;
        }
        if !tools.is_empty() {
            body["tools"] = Value::Array(tools);
        }
        let max_tokens = body["max_tokens"]
            .as_u64()
            .unwrap_or(u64::from(DEFAULT_MAX_TOKENS)) as u32;
        match thinking {
            Thinking::Off => {}
            // `disabled` is a 400 where thinking is always on, so not asking is the request every
            // model reads. `summarized` is the display that still gives a head something to draw.
            Thinking::Adaptive => {
                body["thinking"] = json!({"type": "adaptive", "display": "summarized"})
            }
            Thinking::Manual => {
                // `budget_tokens` must be at least 1024 and less than `max_tokens`, and a request
                // that cannot satisfy both cannot think in this mode at all.
                if max_tokens > MIN_BUDGET {
                    let budget = (max_tokens / 2).max(MIN_BUDGET).min(max_tokens - 1);
                    body["thinking"] = json!({"type": "enabled", "budget_tokens": budget});
                }
            }
        }
        // Manual mode is the older models', several of which refuse `output_config.effort`.
        if thinking == Thinking::Adaptive
            && let Some(l) = self.effort.filter(|l| *l != crate::effort::Effort::Off)
            && let Some(field) = self.preset.effort.and_then(|e| e.field)
        {
            set_path(&mut body, field, json!(l.word()));
        }
        // The operator's sampling, narrowed to the fields this API has. Anything else - or a
        // `temperature` under a version that removed it - would refuse the whole request for a
        // knob this tree merely stores.
        if let Some(obj) = self.sampling.as_object() {
            for k in ["temperature", "top_p", "top_k", "stop_sequences"] {
                if let Some(v) = obj.get(k) {
                    body[k] = v.clone();
                }
            }
        }
        Ok(body)
    }

    /// The output cap: the turn's own, then the operator's, then the default. Thinking counts
    /// against this number, so it is a ceiling on the whole answer rather than on its text.
    fn max_tokens(&self, req: &TurnRequest<'_>) -> u32 {
        let asked = self
            .sampling
            .get("max_tokens")
            .and_then(Value::as_u64)
            .map(|n| n.min(u64::from(u32::MAX)) as u32);
        match (req.max_output_tokens, asked) {
            (Some(turn), Some(set)) => turn.min(set),
            (Some(turn), None) => turn,
            (None, Some(set)) => set,
            (None, None) => DEFAULT_MAX_TOKENS,
        }
    }

    /// One attempt at the wire: post the body, stream the answer. Split out because a refusal the
    /// API documents a remedy for takes the round again, and a non-2xx status returns before a byte
    /// of the body is read as a stream, which is what makes the retry safe.
    fn round(
        &self,
        req: &TurnRequest<'_>,
        on_delta: &mut dyn FnMut(&Delta) -> StreamFlow,
        policy: request::Policy<'_>,
        thinking: Thinking,
    ) -> Result<Completion, BackendError> {
        let body = self.body_for(req, policy, thinking)?;
        let payload = body.to_string();
        let started = Instant::now();
        // `ANTHROPIC_AUTH_TOKEN` is a bearer token: a proxy reached by base URL reads that header.
        let bearer = (self.creds.from == "$ANTHROPIC_AUTH_TOKEN")
            .then(|| format!("Bearer {}", self.creds.key));
        // The post goes on a thread of its own and this one waits in beats - see [`crate::beat`]. A
        // door that is holding the request for a slot answers in minutes, and a round that sat in
        // `send` heard nothing at all in between: no interrupt, no `/models --abort now`, no line
        // typed while the person waited.
        let (agent, url, key, sent) = (
            self.agent.clone(),
            self.url.clone(),
            self.creds.has_key().then(|| self.creds.key.clone()),
            payload.clone(),
        );
        // No dead-connection bound: this client does not ask a door to talk while it works, so a
        // silence here proves nothing about the connection.
        let resp = off_thread(
            on_delta,
            None,
            None,
            crate::clock::Clock::wall(),
            move || {
                // A signal is not the provider failing: the same one retry the OpenAI client takes.
                let mut interrupted = false;
                loop {
                    let mut post = agent.post(&url);
                    if let Some(b) = &bearer {
                        post = post.header("Authorization", b);
                    }
                    // A door the operator runs may carry no key: an empty `x-api-key` is still a header.
                    if let Some(k) = &key {
                        post = post.header("x-api-key", k);
                    }
                    match post
                        .header("anthropic-version", API_VERSION)
                        .header("Content-Type", "application/json")
                        .header("Accept", "text/event-stream")
                        // Kimi's plan admits coding clients by this header (`kimi-coding` is a Messages
                        // door to it), and our own name is the honest one on every other door.
                        .header("User-Agent", crate::kimi::USER_AGENT)
                        .send(sent.as_bytes())
                    {
                        Ok(resp) => break Ok(resp),
                        Err(ureq::Error::Io(e))
                            if e.kind() == std::io::ErrorKind::Interrupted && !interrupted =>
                        {
                            interrupted = true;
                        }
                        Err(e) => {
                            break Err(BackendError::unreachable(e.to_string(), io_kind(&e)));
                        }
                    }
                }
            },
        )??;
        let status = resp.status().as_u16();
        // Every header the answer carried, read before the body consumes the response.
        let headers = crate::refusals::headers_of(resp.headers());
        // The provider's own `Retry-After`, the only form of *when may I come back* a caller may
        // sleep on (<https://platform.claude.com/docs/en/api/rate-limits>), read before the body
        // consumes the response.
        let retry_after = resp
            .headers()
            .get("retry-after")
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.trim().parse::<u64>().ok());
        // Every response carries one, and an error body is what support asks for by it
        // (<https://platform.claude.com/docs/en/api/errors>).
        let request_id = resp
            .headers()
            .get("request-id")
            .and_then(|v| v.to_str().ok())
            .map(str::to_string);
        if !(200..300).contains(&status) {
            let text = error_text(
                resp.into_body(),
                silence_bound(self.stream_silence, self.answer),
            );
            let mut body = refusal_text(&text, request_id.as_deref());
            if let Some(note) = crate::kimi::explain_a_403(&self.preset.compat, status) {
                body = format!("{body} - {note}");
            }
            // The refusal as the wire gave it, kept before the projection above loses it: the
            // message a caller reads names no field, and the body is where a field is named.
            let (kept, body_bytes) = crate::refusals::body_of(text);
            crate::refusals::record(
                self.refusals.as_ref(),
                &crate::refusals::Refusal {
                    provider: self.preset.name.to_string(),
                    model: self.model.clone(),
                    status,
                    headers,
                    body: kept,
                    body_bytes,
                    request_bytes: payload.len(),
                    shape: None,
                    // This door assembles no picture budget: the cap is the chat-completions one.
                    budget: crate::budget::Budget::NONE,
                },
            );
            return Err(BackendError::Refused {
                status,
                body,
                retry_after,
            });
        }
        // The lines come off a thread of their own for the same reason as the post: a door that has
        // sent its headers and is thinking sends no line at all, and the beat is the only place the
        // round can hear a stop while that goes on. An open stream has its own silence bound,
        // which is not the wait for the first byte's.
        let lines = lines_off_thread(silent_body(
            resp.into_body().into_reader(),
            silence_bound(self.stream_silence, self.answer),
        ));
        let mut acc = stream::Accumulator::default();
        let mut aborted = false;
        let mut progress = Progress::new(self.answer, crate::clock::Clock::wall());
        loop {
            let line = match lines.recv_timeout(BEAT) {
                Ok(Some(line)) => line,
                Ok(None) | Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                    if on_delta(&Delta::Idle) == StreamFlow::Stop {
                        aborted = true;
                        break;
                    }
                    progress.check()?;
                    continue;
                }
            };
            let line = line.map_err(|e| {
                BackendError::unreachable(format!("mid-stream: {e}"), Some(e.kind()))
            })?;
            // The name on the `event:` line repeats the payload's own `type`, so the payload is
            // the one place this reader looks, and a name it does not know is not a failure.
            let Some(data) = line.trim_end().strip_prefix("data:") else {
                progress.check()?;
                continue;
            };
            let data = data.trim();
            if data.is_empty() {
                continue;
            }
            let event: Value = serde_json::from_str(data)
                .map_err(|e| BackendError::Malformed(format!("{e} in event {data}")))?;
            // The headers carried a 200 before this byte, so an `error` event is the only place a
            // mid-stream refusal can arrive; dropped, it left a half answer standing.
            if let Some(refusal) = in_band_refusal(&event, retry_after) {
                return Err(refusal);
            }
            let stopping = event.get("type").and_then(Value::as_str) == Some("message_stop");
            for d in acc.absorb(&event) {
                if on_delta(&d) == StreamFlow::Stop {
                    aborted = true;
                    break;
                }
            }
            if aborted || stopping {
                break;
            }
            progress.saw(&event)?;
        }
        if aborted {
            return Err(BackendError::Aborted);
        }
        if !acc.ended() {
            // A half answer is not an answer: recorded as a stop with zero usage it was billed as
            // nothing and shown as if the model had finished the thought.
            return Err(BackendError::unreachable(
                "the stream closed without `message_stop`, so what arrived is a fragment"
                    .to_string(),
                None,
            ));
        }
        let wall_ms = started.elapsed().as_millis() as u64;
        Ok(acc.finish(
            &self.model,
            &self.creds,
            wall_ms,
            self.preset,
            &self.catalogue.get(),
        ))
    }

    /// Tell the operator something, the daemon's log first: a session may have no head attached.
    fn note(&self, said: String) {
        eprintln!("  {said}");
        if let Some(notes) = &self.notes {
            notes(Heard::RefusedImages, said);
        }
    }

    /// The body of a 400 that says the model has no adaptive thinking, in the words the API uses.
    fn adaptive_refused(body: &str) -> bool {
        let b = body.to_ascii_lowercase();
        b.contains("adaptive thinking") && b.contains("not supported")
    }

    /// The body of a 400 that says a thinking block cannot be replayed: modified, unsigned, or
    /// signed against a different conversation. The documented remedy for all three is to strip
    /// the block and every one after it, which for this request is every block it carries.
    fn thoughts_refused(body: &str) -> bool {
        let b = body.to_ascii_lowercase();
        b.contains("thinking")
            && (b.contains("cannot be modified")
                || b.contains("invalid `signature`")
                || b.contains("bound to a different conversation"))
    }
}

/// The io failure under a transport error, when there is one: a deadline must stay a deadline for
/// a caller that branches on it.
fn io_kind(err: &ureq::Error) -> Option<std::io::ErrorKind> {
    match err {
        ureq::Error::Timeout(_) => Some(std::io::ErrorKind::TimedOut),
        ureq::Error::Io(e) => Some(e.kind()),
        _ => None,
    }
}

/// The API's error body as one sentence, with the machine-readable type beside it, as the OpenAI
/// client does with `error.code`: a caller classifies on the word, a person reads the sentence.
/// `request_id` is kept for a report to the vendor.
fn refusal_text(text: &str, request_id: Option<&str>) -> String {
    let parsed: Option<Value> = serde_json::from_str(text).ok();
    let err = parsed.as_ref().and_then(|v| v.get("error"));
    let message = err
        .and_then(|e| e.get("message"))
        .and_then(Value::as_str)
        .map(str::to_string)
        .unwrap_or_else(|| text.to_string());
    let said = match err.and_then(|e| e.get("type")).and_then(Value::as_str) {
        Some(kind) if !message.contains(kind) => format!("{message} ({kind})"),
        _ => message,
    };
    match request_id {
        Some(id) if !id.is_empty() => format!("{said} [request-id {id}]"),
        _ => said,
    }
}

/// Set `value` at a dotted `path` (`output_config.effort`), making the objects on the way.
fn set_path(body: &mut Value, path: &str, value: Value) {
    let mut at = body;
    let mut parts = path.split('.').peekable();
    while let Some(key) = parts.next() {
        if !at.get(key).is_some_and(Value::is_object) && parts.peek().is_some() {
            at[key] = json!({});
        }
        if parts.peek().is_none() {
            at[key] = value;
            return;
        }
        at = &mut at[key];
    }
}

/// A refusal sent inside the stream, whose response status is `200` because the headers went first.
/// Each error type maps to the status the errors page names: `overloaded_error` 529,
/// `rate_limit_error` 429 (<https://platform.claude.com/docs/en/api/errors>).
fn in_band_refusal(event: &Value, retry_after: Option<u64>) -> Option<BackendError> {
    if event.get("type").and_then(Value::as_str) != Some("error") {
        return None;
    }
    let err = event.get("error").unwrap_or(event);
    let message = err
        .get("message")
        .and_then(Value::as_str)
        .map(str::to_string)
        .unwrap_or_else(|| err.to_string());
    let kind = err.get("type").and_then(Value::as_str).unwrap_or_default();
    let body = if kind.is_empty() || message.contains(kind) {
        message
    } else {
        format!("{message} ({kind})")
    };
    Some(BackendError::Refused {
        status: status_of(kind),
        body,
        retry_after,
    })
}

/// The HTTP status an error type stands for. A type this build does not know is a 500: the provider
/// failed, and `Policy::trouble` has nothing to say about a number it does not recognise either.
fn status_of(kind: &str) -> u16 {
    match kind {
        "invalid_request_error" => 400,
        "authentication_error" => 401,
        "billing_error" => 402,
        "permission_error" => 403,
        "not_found_error" => 404,
        "conflict_error" => 409,
        "request_too_large" => 413,
        "rate_limit_error" => 429,
        "api_error" => 500,
        "timeout_error" => 504,
        "overloaded_error" => 529,
        _ => 500,
    }
}

impl MessagesBackend for AnthropicProvider {
    fn caps(&self) -> BackendCaps {
        BackendCaps::METERED_API
    }

    fn name(&self) -> &str {
        self.preset.name
    }

    fn model(&self) -> &str {
        &self.model
    }

    /// The host the request goes to, derived from the very string the post uses, so this cannot
    /// name a host the request did not reach.
    fn authority(&self) -> String {
        self.url
            .split_once("://")
            .map(|(_, rest)| rest)
            .unwrap_or(&self.url)
            .split('/')
            .next()
            .unwrap_or(&self.url)
            .to_string()
    }

    /// The number [`Self::agent`] puts on the wire, clamp included.
    fn first_byte_deadline(&self) -> Option<Duration> {
        Some(self.first_byte.min(self.answer))
    }

    fn answers_now(&self) -> bool {
        crate::reach::answers_now(&self.url)
    }

    /// Double it and rebuild the agent, so the next post waits twice as long for a first byte:
    /// never shorter than the deadline that just expired, never past the answer budget or the
    /// ceiling the caller names.
    fn widen_first_byte(&mut self, at_most: Duration) -> Option<Duration> {
        let now = self.first_byte.min(self.answer);
        self.first_byte = now.saturating_mul(2).min(self.answer).min(at_most).max(now);
        self.agent = Self::agent(self.first_byte);
        Some(self.first_byte)
    }

    fn complete(
        &self,
        req: &TurnRequest<'_>,
        on_delta: &mut dyn FnMut(&Delta) -> StreamFlow,
    ) -> Result<Completion, BackendError> {
        if let Some(note) = &self.effort_note
            && !self
                .effort_said
                .swap(true, std::sync::atomic::Ordering::Relaxed)
        {
            self.note(note.clone());
        }
        let mut senses = self.senses(req);
        let mut thinking = self.thinking_mode(req);
        let mut replay_thoughts = true;
        let mut tried_manual = thinking != Thinking::Adaptive;
        let mut tried_without_thoughts = false;
        let mut tried_without_documents = false;
        loop {
            let policy = request::Policy {
                senses,
                withheld: Withheld::nothing(),
                replay_thoughts,
            };
            let outcome = self.round(req, on_delta, policy, thinking);
            let Err(BackendError::Refused {
                status: 400, body, ..
            }) = &outcome
            else {
                return outcome;
            };
            // One retry each, never a ladder: a second refusal is the answer. All are 400s, so
            // nothing of an answer has been read and the same bytes may go again.
            // A refused DOCUMENT first: the model may be fine with everything else and take no PDF,
            // and the retry sends the same file's extracted text instead.
            if !tried_without_documents
                && senses.takes_pdfs()
                && crate::messages::carries_documents(req.items.iter().chain(req.tail.iter()))
                && crate::messages::document_refusal(body)
            {
                tried_without_documents = true;
                if crate::messages::mark_no_pdf(self.preset.name, &self.model) {
                    self.note(format!(
                        "{} refused a PDF (the provider said: {body}). Documents are now sent to it \
                         as their extracted text, and this daemon will not send this model another \
                         document.",
                        self.model
                    ));
                }
                senses.pdf_why = Some("the provider refused a PDF for this model");
                continue;
            }
            if !tried_manual && Self::adaptive_refused(body) {
                tried_manual = true;
                thinking = Thinking::Manual;
                continue;
            }
            if !tried_without_thoughts && replay_thoughts && Self::thoughts_refused(body) {
                tried_without_thoughts = true;
                replay_thoughts = false;
                self.note(format!(
                    "{} refused a signed thinking block (the provider said: {body}). The request \
                     went again with this conversation's thinking blocks left out, which costs \
                     reasoning continuity and is the API's own remedy; nothing else was changed.",
                    self.model
                ));
                continue;
            }
            return outcome;
        }
    }
}
