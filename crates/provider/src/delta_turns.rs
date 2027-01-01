//! Stateful delta turns on a door we host: the request names the previous response and carries
//! only the messages after it, and the server prefills only that tail from the state it kept.
//! The contract is the server's `docs/delta-turns.md` (llama.cpp fork); every wire name lives in
//! this module so a change to the draft is a change here. Design: `docs/delta-turns.md`.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};

/// Request fields a delta body adds.
pub const PREVIOUS_RESPONSE_ID: &str = "previous_response_id";
pub const CONVERSATION_HASH: &str = "conversation_hash";
/// The error code that asks for the full body. The client acts on this code only, whatever status
/// or framing carries it.
pub const RESEND_FULL: &str = "resend_full";
/// The extension field on the final chunk (or a non-streamed body).
pub const DELTA_STATE: &str = "delta_state";
/// Sent before the stream on every 200 of a server in delta mode: where the previous state was
/// found, or `full`. Absent on a delta's 200 means a server that ignored the delta.
pub const HIT_HEADER: &str = "x-llama-delta-hit";
/// The hit header's value on an answer that was not a delta.
pub const HIT_FULL: &str = "full";
/// `GET /props` must carry `delta_turns.enabled = true` before any delta is sent.
pub const PROPS_KEY: &str = "delta_turns";

/// Body fields after `messages` that change the rendered prompt. The server refuses a delta whose
/// values differ from the previous request's (`params_changed`), so a change goes out full.
const PROMPT_PARAMS: &[&str] = &[
    "tool_choice",
    "chat_template_kwargs",
    "reasoning_effort",
    "reasoning",
    "thinking",
    "enable_thinking",
    "response_format",
    "json_schema",
    "grammar",
];

/// How long a `/props` answer is trusted. Short, because a server restarted into an older build
/// ignores `previous_response_id` and would answer the tail as the whole conversation.
pub const PROPS_TTL: Duration = Duration::from_secs(10);

/// The session file a chain is kept in, under the session's logs directory.
pub const CHAIN_FILE: &str = "delta-chain.json";

/// What the previous answered request left for the next one to continue from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Link {
    pub door: String,
    pub model: String,
    pub url: String,
    /// The `id` the next delta names. Empty when the server kept no record for the response
    /// (`delta_state` said `response_id: null`, or named a `reason` beside the id), and then the
    /// next turn goes full.
    pub response_id: String,
    /// The contract's hash: the bytes that request SENT, up to its last message's closing `}`.
    pub wire_hash: String,
    /// Ours: the same span of the FULL body that request stood for, so a history rewritten since
    /// (fold, spill, new system prompt, tools) is seen before anything is sent.
    pub full_hash: String,
    /// How many messages that full body held.
    pub messages: usize,
    /// The prompt-shaping fields after `messages`, as sent.
    pub params: String,
    /// `delta_state.tier` and `age_s` as last reported.
    pub tier: Option<String>,
    pub age_s: Option<u64>,
    pub at_ms: u64,
}

/// A session's chain on disk, so a daemon restart can still try a delta.
#[derive(Debug, Clone)]
pub struct Chain {
    path: PathBuf,
}

impl Chain {
    pub fn at(path: impl Into<PathBuf>) -> Chain {
        Chain { path: path.into() }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn load(&self) -> Option<Link> {
        let text = std::fs::read_to_string(&self.path).ok()?;
        serde_json::from_str(&text).ok()
    }

    pub fn save(&self, link: &Link) {
        if let Some(dir) = self.path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let tmp = self.path.with_extension("json.tmp");
        let Ok(text) = serde_json::to_string(link) else {
            return;
        };
        if std::fs::write(&tmp, text).is_ok() {
            let _ = std::fs::rename(&tmp, &self.path);
        }
    }

    pub fn forget(&self) {
        forget(&self.path);
    }

    /// Whether the chain was reset by a fold, a rolling swap or `/compact` since the last answer.
    pub fn folded(&self) -> bool {
        std::fs::read_to_string(&self.path).is_ok_and(|t| t == FOLDED)
    }
}

/// What a fold leaves in place of the chain, so its one full send is counted as expected.
const FOLDED: &str = "{\"folded\":true}";

/// Drop a chain.
pub fn forget(path: &Path) {
    let _ = std::fs::remove_file(path);
}

/// Drop a chain because a fold, a rolling swap or `/compact` rewrote the history: the next turn
/// goes full as `full_after_swap`, which is not a miss and says nothing to a head.
pub fn forget_after_fold(path: &Path) {
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    if std::fs::write(path, FOLDED).is_err() {
        forget(path);
    }
}

/// How a turn went out.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    /// A delta, answered.
    Hit,
    /// A delta answered `resend_full`, then the full body went once.
    ResendFull,
    /// A delta answered 200 without the hit header: the server did not take it as a delta. The
    /// stream was dropped unread and the full body went once.
    NotHonoured,
    /// Full, and why no delta was tried.
    Full(Why),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Why {
    /// Nothing kept: the first turn.
    NoState,
    /// The first send after a fold, a rolling swap or `/compact`: expected, not a miss.
    AfterSwap,
    /// The kept link is another door's or model's.
    OtherDoor,
    /// The history the link stood for is no longer this body's prefix.
    PrefixChanged,
    /// A prompt-shaping field after `messages` changed.
    ParamsChanged,
    /// Nothing after the previous request's messages.
    NoTail,
    /// The new messages carry an image or a file, which the server never takes in a delta.
    Media,
    /// The previous response carried no `delta_state`, so the server kept nothing for it.
    Unconfirmed,
    /// The previous response's `delta_state.response_id` was null: no state to continue from.
    NoRecord,
    /// `/props` does not say `delta_turns.enabled`.
    NotEnabled,
    /// The body could not be cut at its message boundaries.
    Unsplittable,
}

impl Outcome {
    pub fn word(self) -> &'static str {
        match self {
            Outcome::Hit => "hit",
            Outcome::ResendFull => "resend_full",
            Outcome::NotHonoured => "not_honoured",
            Outcome::Full(w) => w.word(),
        }
    }

    /// Whether this turn re-prefilled a conversation the client expected the server to hold.
    pub fn paid_full_prefill(self) -> bool {
        matches!(
            self,
            Outcome::ResendFull
                | Outcome::NotHonoured
                | Outcome::Full(Why::PrefixChanged)
                | Outcome::Full(Why::ParamsChanged)
        )
    }
}

impl Why {
    pub fn word(self) -> &'static str {
        match self {
            Why::NoState => "no_state",
            Why::AfterSwap => "full_after_swap",
            Why::OtherDoor => "other_door",
            Why::PrefixChanged => "prefix_changed",
            Why::ParamsChanged => "params_changed",
            Why::NoTail => "no_tail",
            Why::Media => "media",
            Why::Unconfirmed => "unconfirmed",
            Why::NoRecord => "no_record",
            Why::NotEnabled => "not_enabled",
            Why::Unsplittable => "unsplittable",
        }
    }
}

/// `delta_state` as a response reported it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Reported {
    pub response_id: Option<String>,
    pub tier: Option<String>,
    pub age_s: Option<u64>,
    pub hit: Option<String>,
    pub prefilled: Option<u64>,
    pub reused: Option<u64>,
    /// Why the response has no record. A reason beside a non-null `response_id` still says NO
    /// record was kept: darwin at a media seam names the response's own id with
    /// `reason: "media_at_the_seam"` and stores nothing under it.
    pub reason: Option<String>,
}

impl Reported {
    pub fn of(v: &Value) -> Option<Reported> {
        let s = v.get(DELTA_STATE)?;
        if !s.is_object() {
            return None;
        }
        let text = |k: &str| s.get(k).and_then(Value::as_str).map(str::to_string);
        let num = |k: &str| s.get(k).and_then(Value::as_u64);
        Some(Reported {
            response_id: text("response_id"),
            tier: text("tier"),
            age_s: num("age_s"),
            hit: text("hit"),
            prefilled: num("prefilled"),
            reused: num("reused"),
            reason: text("reason"),
        })
    }

    /// Whether the answer says the server kept NO record for this response: `reason` names why,
    /// and a null or empty `response_id` names nothing to continue from. A reason beside an id is
    /// still no record - the id names a response nothing can be continued from, and a chain that
    /// keeps it pays a 409 on every later turn for it.
    pub fn no_record(&self) -> bool {
        self.reason.is_some() || self.response_id.as_deref().is_none_or(str::is_empty)
    }
}

/// One turn's row: what went, what it saved, what the server said about the state.
#[derive(Debug, Clone)]
pub struct Turn {
    pub door: String,
    pub model: String,
    pub outcome: Outcome,
    /// Bytes of the request that was answered (the delta on a hit).
    pub sent_bytes: usize,
    /// Bytes of the full body for the same turn.
    pub full_bytes: usize,
    /// Bytes a miss or a not-honoured delta cost before the full body went.
    pub wasted_bytes: usize,
    /// Messages in the full body.
    pub messages: usize,
    pub reported: Option<Reported>,
    /// The server's hit header, when one came.
    pub hit_header: Option<String>,
    /// The miss's `reason`, kept for the row only: the client acts on the code.
    pub miss_reason: Option<String>,
}

impl Turn {
    pub fn saved_bytes(&self) -> usize {
        match self.outcome {
            Outcome::Hit => self.full_bytes.saturating_sub(self.sent_bytes),
            _ => 0,
        }
    }
}

/// Where a turn's row goes: the daemon writes the metrics row. A closure so this crate stays
/// below the metrics writer.
pub type Sink = Arc<dyn Fn(&Turn) + Send + Sync>;

/// Delta turns for one session's own door.
#[derive(Clone)]
pub struct DeltaTurns {
    pub chain: Chain,
    pub sink: Option<Sink>,
    /// Whether a miss is answered by sending the full body in the same request. A shadow chain
    /// says no: its miss drops the chain and the request fails, so nothing is prefilled twice.
    pub resend_on_miss: bool,
}

/// A full body cut at its message boundaries.
pub struct Split {
    /// `{` through `"messages":[`.
    head: String,
    /// Each message's compact bytes.
    messages: Vec<String>,
    /// The prompt-shaping fields after `messages`.
    params: String,
}

impl Split {
    /// Cut `body` as `payload` (its serialization) lays it out, or `None` when the two disagree.
    pub fn of(body: &Value, payload: &str) -> Option<Split> {
        let obj = body.as_object()?;
        let list = obj.get("messages")?.as_array()?;
        let mut before = Map::new();
        for (k, v) in obj {
            if k == "messages" {
                break;
            }
            before.insert(k.clone(), v.clone());
        }
        let mut head = Value::Object(before).to_string();
        head.pop();
        if head.len() > 1 {
            head.push(',');
        }
        head.push_str("\"messages\":[");
        let messages: Vec<String> = list.iter().map(Value::to_string).collect();
        let mut params = Map::new();
        for k in PROMPT_PARAMS {
            if let Some(v) = obj.get(*k) {
                params.insert((*k).to_string(), v.clone());
            }
        }
        let split = Split {
            head,
            messages,
            params: Value::Object(params).to_string(),
        };
        let joined = split.messages.join(",");
        let rest = payload.strip_prefix(split.head.as_str())?;
        rest.strip_prefix(joined.as_str())?.strip_prefix(']')?;
        Some(split)
    }

    pub fn len(&self) -> usize {
        self.messages.len()
    }

    pub fn is_empty(&self) -> bool {
        self.messages.is_empty()
    }

    /// The contract's hash over this body's first `n` messages.
    pub fn hash(&self, n: usize) -> String {
        let mut h = Sha256::new();
        h.update(self.head.as_bytes());
        for (i, m) in self.messages[..n.min(self.messages.len())]
            .iter()
            .enumerate()
        {
            if i > 0 {
                h.update(b",");
            }
            h.update(m.as_bytes());
        }
        hex(&h.finalize())
    }

    pub fn params(&self) -> &str {
        &self.params
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// A delta that was not answered as one. The round that carries it sends the full body, so one
/// request never tries two deltas.
#[derive(Debug, Clone)]
pub struct Missed {
    pub outcome: Outcome,
    /// The `reason` the server gave.
    pub reason: Option<String>,
    /// Bytes the delta cost.
    pub wasted: usize,
    /// When the delta went, so the answer's wall time covers both requests.
    pub started: Instant,
}

/// The `resend_full` reasons that say the server holds NOTHING usable for the id named: no record
/// at all (`unknown_id`, `gone`), or a record the SAME delta fails again for the SAME reason
/// (`params_changed`, `hash_mismatch`). A reason about the REQUEST (`media`, `template_unsafe`,
/// `disabled`) or about our history no longer being the record's (`prefix_changed`) is not one.
pub const DEAD_RECORD_REASONS: &[&str] = &["unknown_id", "gone", "params_changed", "hash_mismatch"];

impl Missed {
    /// Whether the server has no usable record for the id the chain names: `resend_full` for one
    /// of [`DEAD_RECORD_REASONS`], or a 200 that took the delta as a whole conversation. Kept
    /// past this, the chain sends the dead id again on the next attempt - which costs a second
    /// miss whenever the full body this miss asks for does not come back whole.
    pub fn record_is_dead(&self) -> bool {
        match self.outcome {
            Outcome::NotHonoured => true,
            Outcome::ResendFull => self
                .reason
                .as_deref()
                .is_some_and(|r| DEAD_RECORD_REASONS.contains(&r)),
            _ => false,
        }
    }
}

/// What to send this turn.
pub enum Plan {
    Full(Why),
    Delta { body: Value, payload: String },
}

/// Decide between a delta and the full body. `enabled` is the door's `/props` answer, asked only
/// when everything else would allow a delta.
pub fn plan(
    body: &Value,
    split: Option<&Split>,
    link: Option<&Link>,
    folded: bool,
    door: (&str, &str, &str),
    enabled: impl FnOnce() -> bool,
) -> Plan {
    if folded {
        return Plan::Full(Why::AfterSwap);
    }
    let Some(split) = split else {
        return Plan::Full(Why::Unsplittable);
    };
    let Some(link) = link else {
        return Plan::Full(Why::NoState);
    };
    let (name, model, url) = door;
    if link.door != name || link.model != model || link.url != url {
        return Plan::Full(Why::OtherDoor);
    }
    if link.tier.is_none() {
        return Plan::Full(Why::Unconfirmed);
    }
    if link.response_id.is_empty() {
        return Plan::Full(Why::NoRecord);
    }
    if split.len() < link.messages || split.hash(link.messages) != link.full_hash {
        return Plan::Full(Why::PrefixChanged);
    }
    if split.params != link.params {
        return Plan::Full(Why::ParamsChanged);
    }
    if split.len() == link.messages {
        return Plan::Full(Why::NoTail);
    }
    let tail: Vec<Value> = body["messages"]
        .as_array()
        .map_or_else(Vec::new, |m| m[link.messages..].to_vec());
    if tail.iter().any(has_media) {
        return Plan::Full(Why::Media);
    }
    if !enabled() {
        return Plan::Full(Why::NotEnabled);
    }
    let mut delta = body.clone();
    delta["messages"] = Value::Array(tail);
    delta[PREVIOUS_RESPONSE_ID] = Value::String(link.response_id.clone());
    delta[CONVERSATION_HASH] = Value::String(link.wire_hash.clone());
    let payload = delta.to_string();
    Plan::Delta {
        body: delta,
        payload,
    }
}

/// Whether a message holds a part that is not text: the server's own test for a media tail.
fn has_media(message: &Value) -> bool {
    message
        .get("content")
        .and_then(Value::as_array)
        .is_some_and(|parts| {
            parts
                .iter()
                .any(|p| p.get("type").and_then(Value::as_str) != Some("text"))
        })
}

/// Whether an error body is the server asking for the full body. `code` only: never `reason`, and
/// never the status, which is 200 once the server has sent its early queue headers.
pub fn is_resend_full(body: &str) -> bool {
    serde_json::from_str::<Value>(body)
        .ok()
        .and_then(|v| {
            v.get("error")?
                .get("code")?
                .as_str()
                .map(|c| c == RESEND_FULL)
        })
        .unwrap_or(false)
}

/// A miss's `reason`, for the metrics row.
pub fn miss_reason(body: &str) -> Option<String> {
    serde_json::from_str::<Value>(body)
        .ok()?
        .get("error")?
        .get("reason")?
        .as_str()
        .map(str::to_string)
}

/// A delta answer that means the state the server kept cannot carry this conversation on, so the
/// full body is the ask instead of another tail: the server's own `resend_full`, or a refusal
/// naming a media part of the request as having no data. A picture's bytes go out once, inside the
/// kept prefix; a tail that makes the server re-render that prefix is answered the same empty
/// chunk every time, and the full body is the one that carries the picture again.
pub fn state_cannot_continue(body: &str) -> bool {
    is_resend_full(body) || letibot_http::retry::Policy::names_an_unreadable_media_chunk(body)
}

/// The chain's reason for a miss, for the metrics row and the sentence a head reads: the server's
/// `reason` for a `resend_full`, and for a refusal about a media part its own `message`.
pub fn chain_miss_reason(body: &str) -> Option<String> {
    miss_reason(body).or_else(|| {
        if !letibot_http::retry::Policy::names_an_unreadable_media_chunk(body) {
            return None;
        }
        serde_json::from_str::<Value>(body)
            .ok()
            .and_then(|v| {
                v.get("error")?
                    .get("message")?
                    .as_str()
                    .map(|m| m.to_string())
            })
            .or_else(|| Some("a media chunk to encode has no data".to_string()))
    })
}

/// Whether a 200 to a delta is the server taking it: the hit header names where the previous
/// state was found. Absent or `full`, the tail was answered as a whole conversation.
pub fn honoured(hit_header: Option<&str>) -> bool {
    hit_header.is_some_and(|h| !h.is_empty() && h != HIT_FULL)
}

/// The link the answered request leaves. `sent` is what went (the delta on a hit), `full` the full
/// body it stood for. `None` when the response named no id.
pub fn link_after(
    sent: &Split,
    full: &Split,
    door: (&str, &str, &str),
    response_id: Option<String>,
    reported: Option<&Reported>,
) -> Option<Link> {
    let response_id = match reported {
        // The server says it kept no record: whatever id the body names beside the reason, the
        // next turn must not try it. Darwin at a media seam answers with its own id, `tier:
        // "gone"` and `reason: "media_at_the_seam"`, and keeps nothing under it - a link naming
        // it eats a 409 on every later turn. The empty id is what the chain file remembers, so
        // the next turn goes full as `no_record` without the miss.
        Some(r) if r.no_record() => String::new(),
        Some(r) => r.response_id.clone().unwrap_or_default(),
        None => response_id?,
    };
    Some(Link {
        door: door.0.to_string(),
        model: door.1.to_string(),
        url: door.2.to_string(),
        response_id,
        wire_hash: sent.hash(sent.len()),
        full_hash: full.hash(full.len()),
        messages: full.len(),
        params: full.params.clone(),
        tier: reported.and_then(|r| r.tier.clone()),
        age_s: reported.and_then(|r| r.age_s),
        at_ms: SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0),
    })
}

/// Whether `props` (a `/props` answer) enables delta turns.
pub fn props_enable(props: &Value) -> bool {
    props
        .get(PROPS_KEY)
        .and_then(|d| d.get("enabled"))
        .and_then(Value::as_bool)
        .unwrap_or(false)
}

/// How long a server that answered a delta without taking it is not sent another, whatever its
/// `/props` says.
pub const DISTRUST: Duration = Duration::from_secs(600);

/// `/props` answers per URL: the answer, since when, and for how long.
type Cache = Mutex<HashMap<String, (bool, Instant, Duration)>>;

fn props_cache() -> &'static Cache {
    static CACHE: std::sync::OnceLock<Cache> = std::sync::OnceLock::new();
    CACHE.get_or_init(Default::default)
}

/// Whether the server at `props_url` takes delta turns, asking it when the cached answer is stale.
pub fn enabled(props_url: &str, ask: impl FnOnce() -> Option<Value>) -> bool {
    if let Some((on, at, ttl)) = props_cache()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(props_url)
        && at.elapsed() < *ttl
    {
        return *on;
    }
    // Only an ANSWER is cached. A probe that reached nobody - the door is restarting, which is
    // exactly when a round is about to be sent again - says nothing about what the door does with
    // `previous_response_id`, and caching it as "no deltas here" for `PROPS_TTL` makes the first
    // resend of a conversation the server still holds go out whole.
    let Some(props) = ask() else {
        return false;
    };
    let on = props_enable(&props);
    props_cache()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(props_url.to_string(), (on, Instant::now(), PROPS_TTL));
    on
}

/// No deltas to `props_url` for [`DISTRUST`]: it answered one without the hit header.
pub fn distrust(props_url: &str) {
    props_cache()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(props_url.to_string(), (false, Instant::now(), DISTRUST));
}

/// Drop the cached answer: the server missed or did not honour a delta, so it may have restarted.
pub fn reprobe(props_url: &str) {
    props_cache()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(props_url);
}

/// The sentence a head reads when a turn paid a full re-prefill.
pub fn said(t: &Turn, link: Option<&Link>) -> String {
    let why = match t.outcome {
        Outcome::ResendFull => format!(
            "the server could not continue from its saved state (resend_full, {})",
            t.miss_reason.as_deref().unwrap_or("no reason given")
        ),
        Outcome::NotHonoured => "the server answered the delta without taking it as one, so it \
                                 gets no delta for a while"
            .to_string(),
        Outcome::Full(Why::PrefixChanged) => {
            "the conversation's history changed since the last turn".to_string()
        }
        Outcome::Full(Why::ParamsChanged) => {
            "tools, template or reasoning settings changed since the last turn".to_string()
        }
        _ => "no delta was possible".to_string(),
    };
    let last = link
        .and_then(|l| l.tier.as_deref().map(|t| (t, l.age_s)))
        .map(|(tier, age)| match age {
            Some(s) => format!(" Its state was last reported in {tier}, {s} s old."),
            None => format!(" Its state was last reported in {tier}."),
        })
        .unwrap_or_default();
    format!(
        "{}: this turn sent the whole conversation again ({} bytes, {} messages) and pays its \
         prefill, because {why}.{last}",
        t.door, t.full_bytes, t.messages
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_refusal_that_a_media_chunk_has_no_data_breaks_the_chain() {
        // The measured refusal, verbatim. Left in the chain, one delta body was refused 34 times
        // over 57 minutes on one session and 21 times on another; the chain broke by luck once
        // (`resend_full`, `unknown_id`) and that turn went.
        let body = "{\"error\":{\"message\":\"failed to process mtmd chunk: a media chunk to \
                    encode has no data\",\"code\":500}}";
        assert!(
            state_cannot_continue(body),
            "a delta refused for an empty media chunk was left in the chain to be retried"
        );
        let reason = chain_miss_reason(body).expect("the miss carries no reason");
        assert!(
            reason.contains("a media chunk to encode has no data"),
            "the server's own sentence is not in the reason: {reason}"
        );
    }

    /// The server's own ask still breaks the chain, with its `reason` beside the metrics row -
    /// and an answer that is neither of them does not: a miss for some other reason is no cause
    /// to pay a full re-prefill on every turn.
    #[test]
    fn only_an_answer_saying_the_state_cannot_carry_on_breaks_it() {
        let ask = "{\"error\":{\"code\":\"resend_full\",\"reason\":\"unknown_id\"}}";
        assert!(state_cannot_continue(ask));
        assert_eq!(chain_miss_reason(ask).as_deref(), Some("unknown_id"));
        for body in [
            "",
            "{}",
            "{\"error\":{\"message\":\"server overloaded\"}}",
            "{\"error\":{\"message\":\"no data in the request\",\"code\":503}}",
        ] {
            assert!(!state_cannot_continue(body), "{body}");
            assert_eq!(chain_miss_reason(body), None, "{body}");
        }
    }

    /// The chain goes on a miss that says the id names nothing, and stays on one that is about the
    /// request: dropping it for a `media` tail would throw away a record the next turn can use. A
    /// reason the client has never heard of keeps the chain, being a claim about the request.
    #[test]
    fn only_a_miss_that_names_no_record_says_the_chain_is_dead() {
        let missed = |outcome, reason: Option<&str>| Missed {
            outcome,
            reason: reason.map(str::to_string),
            wasted: 0,
            started: Instant::now(),
        };
        for reason in ["unknown_id", "gone", "params_changed", "hash_mismatch"] {
            assert!(
                missed(Outcome::ResendFull, Some(reason)).record_is_dead(),
                "{reason}: the server says it holds nothing for that id"
            );
        }
        for reason in [
            "prefix_changed",
            "media",
            "template_unsafe",
            "disabled",
            "render_error",
            "verify_mismatch",
            "a_reason_invented_tomorrow",
        ] {
            assert!(
                !missed(Outcome::ResendFull, Some(reason)).record_is_dead(),
                "{reason}: the record is not said to be gone"
            );
        }
        assert!(
            !missed(Outcome::ResendFull, None).record_is_dead(),
            "a miss with no reason says nothing about the record"
        );
        assert!(
            missed(Outcome::NotHonoured, None).record_is_dead(),
            "a server that answered the tail as the whole conversation is not holding it as a delta"
        );
    }

    /// A `delta_state` that says nothing was kept, beside the id: darwin at a media seam answers
    /// with the response's own id, `tier: "gone"` and `reason: "media_at_the_seam"`. The id names
    /// a response with no record behind it, and a link that keeps it eats a 409 on every later
    /// turn. The link must name no id, so the next turn goes full as `no_record` without the miss.
    #[test]
    fn an_answer_saying_no_record_names_no_id_for_the_next_turn() {
        let body = serde_json::json!({
            "model": "darwin",
            "messages": [{"role": "user", "content": "look"}],
        });
        let payload = body.to_string();
        let split = Split::of(&body, &payload).expect("the body splits at its message boundaries");
        let reported = Reported {
            response_id: Some("chatcmpl-7".into()),
            tier: Some("gone".into()),
            age_s: Some(0),
            hit: Some("full".into()),
            prefilled: None,
            reused: None,
            reason: Some("media_at_the_seam".into()),
        };
        let link = link_after(
            &split,
            &split,
            ("darwin", "darwin", "http://x/v1/chat/completions"),
            Some("chatcmpl-7".into()),
            Some(&reported),
        )
        .expect("the response named an id");
        assert!(
            link.response_id.is_empty(),
            "a response that says it kept no record left {} to delta from",
            link.response_id
        );
        match plan(
            &body,
            Some(&split),
            Some(&link),
            false,
            ("darwin", "darwin", "http://x/v1/chat/completions"),
            || true,
        ) {
            Plan::Full(Why::NoRecord) => {}
            _ => panic!("the next turn tried the id the server said it kept no record for"),
        }
    }

    /// A `/props` that answered NOTHING is not an answer about the door. Caching it as "no deltas
    /// here" for `PROPS_TTL` is exactly the wrong fact at the wrong moment: the probe fails when
    /// the door is down, and the round that goes out next - the resend after the restart - then
    /// sends the whole conversation to a server that kept its state and answers a tail.
    #[test]
    fn a_props_probe_that_answered_nothing_is_not_an_answer() {
        let url = "http://props-no-answer.invalid/props";
        let takes = serde_json::json!({ "delta_turns": { "enabled": true } });
        reprobe(url);
        assert!(
            !enabled(url, || None),
            "a door that answered nothing is not a door that takes deltas"
        );
        assert!(
            enabled(url, || Some(takes.clone())),
            "the failed probe was cached as an answer, so this request never asked the door again"
        );
    }

    /// An ANSWER is cached, both ways: a door asked twice inside its TTL is asked once, and a
    /// door that says it takes no deltas is not asked again on every turn.
    #[test]
    fn a_props_answer_is_cached_for_its_ttl() {
        let url = "http://props-answered.invalid/props";
        reprobe(url);
        let mut asked = 0u32;
        let mut ask = || {
            asked += 1;
            Some(serde_json::json!({ "delta_turns": { "enabled": true } }))
        };
        assert!(enabled(url, &mut ask));
        assert!(enabled(url, &mut ask));
        assert_eq!(asked, 1, "the second look read the cached answer");
    }
}
