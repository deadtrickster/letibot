//! R412: whether the endpoint a session's turns run through still holds its prompt warm.
//!
//! A re-seat moves message 0, and moving message 0 re-prefills the whole conversation. That cost is
//! exactly what the automatic re-seat pays when a daemon comes back and finds the prompt moved
//! while it was down — and it is only a cost when nothing holds the old prompt any more. A metered
//! API's cache is not ours to ask about; a server the operator runs is, and it answers: [`Local`]
//! puts the conversation's own request body to `POST /v1/cache/probe`, which reads the KV cache and
//! touches nothing.
//!
//! **The body is the real one.** The probe is asked with exactly what the next round to that door
//! would post — the same `/v1/chat/completions` JSON, built by the same function that builds the
//! real request ([`letibot_backend::MessagesBackend::probe_body`]), not a hand-made copy of it. The
//! server counts THOSE bytes and answers about the replica the router would send them to, so a body
//! reconstructed here would report a cache nobody is going to hit. Its media is the one exception,
//! and it is the endpoint's own rule: a prompt that carries a picture is refused with a 400 there (a
//! picture's count depends on its own preprocessing), so a picture rides that body NAMED in place
//! and the answer is about the bytes up to the first one (R470). A newer endpoint does accept media
//! (R473 measured `media: true` on a probe that carried a picture), but its answer reports `media`
//! about the body it was GIVEN — no reply says in advance that a door would take one — so the only
//! way to learn it would be to post the bytes and be refused, which is the cost R470 took off a
//! restart's first turn. A picture therefore still rides named here.
//!
//! The rule the answer feeds: a warm prompt is NOT re-ingested on the daemon's own say-so. The
//! restart sentence goes out alone and the operator is asked whether to re-seat, because they are
//! the one who decides whether a stale prompt is worth more than a cold prefill. Gone — or a door
//! that cannot be asked — and the re-seat runs as it always did, folded into the same sentence.
//!
//! The probe is live: a router in front of the replicas answers `POST /v1/cache/probe`, so a reading
//! is the server's own answer about the prompt it was handed. The reply's `prompt_tokens` is the
//! prompt it tokenised, not a constant — R470 measured 208 for `hi`, 1408 for a 1.2 k-word message
//! and 59 130 for a 277 KB conversation, on this box's darwin — so the answer is only as good as the
//! body it is asked with. A door without the endpoint, one that refuses the body, or one that
//! answers something else, is `Unknown`; every probe logs the verdict or the cause either way.
//!
//! **R473: the answer is about the real launch path.** Beside `best` the endpoint now reports
//! `would_restore` (would the restore a launch would run find this prompt) with `reuse_tokens`,
//! `best_lcp_tokens` and `f_keep`, so the warm rule is that answer and a ratio of it rather than a
//! tier. A `disk` entry the server says it would restore is the cheap path: R469's vram/ram-only
//! restriction held only while the tier was all a reply could say. A reply with no `would_restore`
//! is an older server's and is still read by that tier rule, so both keep working.

use std::sync::Arc;
use std::time::Duration;

/// The probe, and the door it is asked at. `POST`, because the question carries a request body.
/// It is read-only on the server's side and asks nothing to be done.
pub const PROBE_PATH: &str = "/v1/cache/probe";

/// How patient the probe is. It is a question asked in the middle of a session's first turn after
/// a restart, not a request that may hold that turn open: a door that does not answer this fast
/// is a door that cannot be asked, and `Unknown` is an answer the session can act on.
const CONNECT_TIMEOUT: Duration = Duration::from_millis(500);
const READ_TIMEOUT: Duration = Duration::from_secs(2);

/// The share of the prompt the server must hold for KEEPING it to be the cheap path. Below it,
/// most of the conversation prefills either way, so the tie goes to the re-seat — which is what
/// the session did before this seam existed, and the answer that stops a prompt going stale for
/// nothing.
const WARM_SHARE_PER_MILLE: u64 = 750;

/// What the door says about the prompt a conversation is sitting on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Warmth {
    /// Nothing holds it: the cache went with whatever held it, so keeping the old prompt saves
    /// nothing and the re-seat runs.
    Gone,
    /// The endpoint still holds this conversation's prompt: `held` of the `asked` tokens the server
    /// counted in the body we sent, in `tier` — which is said to the operator with the question,
    /// because "it is warm" means one thing about a full vram hit and another about a disk restore.
    /// A re-seat is then a cold prefill bought for nothing, so the automatic one does not run.
    Warm { held: u64, asked: u64, tier: String },
    /// Nobody could say: a door with no probe endpoint (404), one that refused or did not answer,
    /// or a body that is not the reading the spec names. The action is the same as [`Warmth::Gone`]
    /// — the session does what it did before this seam existed — but it is a different fact, it is
    /// said as one, and [`Reading::cause`] names which.
    Unknown,
}

/// What the server itself reported, when it answered at all: the numbers a log line carries, kept
/// even under a `Gone` verdict so a re-seat that spent a cold prefill can be read against the answer
/// it was made on.
///
/// The last four are the newer answer's (R473) and are absent from an older server's reply, which is
/// what tells the two shapes apart: a reply that names no `would_restore` is read by the tier rule it
/// was written for.
#[derive(Debug, Clone, PartialEq)]
pub struct Heard {
    pub tier: String,
    pub tokens: u64,
    pub prompt_tokens: u64,
    /// The tokens a restore would actually reuse — the number the warm rule is a ratio of.
    pub reuse_tokens: Option<u64>,
    /// The longest common prefix the answering replica found, in tokens.
    pub best_lcp_tokens: Option<u64>,
    /// How much of the best entry a restore would keep.
    pub f_keep: Option<f64>,
    /// The server's own answer to the question this seam asks: would the launch path restore this
    /// prompt? `None` on a server that does not say.
    pub would_restore: Option<bool>,
}

/// A door's answer: what it said about the prompt, and WHICH of its replicas said it. A door behind
/// a router with prefix affinity answers about the replica the request would land on, so the row
/// that records a verdict names it — and nothing branches on it, because there is no second request
/// to route and a choice made here would be a guess about the router's next decision.
#[derive(Debug, Clone, PartialEq)]
pub struct Reading {
    pub warmth: Warmth,
    pub replica: Option<String>,
    /// The counts the server reported, when the body parsed far enough to hold them.
    pub heard: Option<Heard>,
    /// Why nobody could say, when `warmth` is `Unknown`: the status, the door that did not answer,
    /// or the body that was not a reading. Carried into [`Reading::said`], so the card, the restart
    /// sentence and the log name one fact rather than three readings of one silence.
    pub cause: Option<String>,
}

impl Reading {
    /// The one question the caller asks of it.
    pub fn is_warm(&self) -> bool {
        matches!(self.warmth, Warmth::Warm { .. })
    }

    /// Whether the door says the prompt is where the next request reads it without moving it again.
    ///
    /// An older server answers per tier, and only its own vram or ram counts (R469): a `disk` or
    /// `peer` hit has to be restored, and a restore can miss, so it is not the cheap path. A newer
    /// one answers for the real launch path — `would_restore` — and then its yes IS that path
    /// whatever tier it names (R473), so the tier stops deciding.
    pub fn held_resident(&self) -> bool {
        match &self.warmth {
            Warmth::Warm { tier, .. } => match self.heard.as_ref().and_then(|h| h.would_restore) {
                Some(yes) => yes,
                None => tier == "vram" || tier == "ram",
            },
            _ => false,
        }
    }

    /// Whether the answer says the prompt is not somewhere the next request reads it: `Gone`, or a
    /// hit that has to be restored first. `Unknown` is not cold — nobody said — and each caller
    /// decides what a silence means at the moment it asks.
    pub fn is_cold(&self) -> bool {
        match &self.warmth {
            Warmth::Gone => true,
            Warmth::Warm { .. } => !self.held_resident(),
            Warmth::Unknown => false,
        }
    }

    /// The one line the daemon logs per probe: the verdict with the numbers behind it, or the cause
    /// nothing could be read. A reading is only checkable against the request it predicted.
    pub fn log_line(&self, at: &str) -> String {
        let mut line = format!("{at}: ");
        match &self.warmth {
            Warmth::Unknown => {
                line.push_str("unknown — ");
                line.push_str(self.cause.as_deref().unwrap_or("no cause recorded"));
            }
            Warmth::Warm { .. } | Warmth::Gone => {
                line.push_str(if self.is_warm() { "warm" } else { "gone" });
                if let Some(h) = &self.heard {
                    line.push_str(&format!(
                        " — best.tier={} best.tokens={} prompt_tokens={}",
                        h.tier, h.tokens, h.prompt_tokens
                    ));
                    // R473: what a restore would do, when the server says. Absent from an older
                    // reply, and then not printed — the line stays what that server answered.
                    if let Some(n) = h.reuse_tokens {
                        line.push_str(&format!(" reuse_tokens={n}"));
                    }
                    if let Some(n) = h.best_lcp_tokens {
                        line.push_str(&format!(" best_lcp_tokens={n}"));
                    }
                    if let Some(f) = h.f_keep {
                        line.push_str(&format!(" f_keep={f}"));
                    }
                    if let Some(w) = h.would_restore {
                        line.push_str(&format!(" would_restore={w}"));
                    }
                }
            }
        }
        if let Some(r) = self.replica.as_deref().filter(|r| !r.is_empty()) {
            line.push_str(&format!(" (replica {r})"));
        }
        line
    }

    /// The answer, in the words a row carries: the verdict, why nobody could say, and the replica
    /// that gave it. Said, not branched on.
    pub fn said(&self) -> String {
        let verdict = match &self.warmth {
            Warmth::Gone => "nothing holds the prompt".to_string(),
            Warmth::Unknown => match &self.cause {
                Some(cause) => format!("the prompt cache could not be asked: {cause}"),
                None => "the prompt cache could not be asked".to_string(),
            },
            Warmth::Warm { held, asked, tier } => {
                format!("{held} of {asked} prompt tokens held in {tier}")
            }
        };
        match &self.replica {
            Some(r) if !r.is_empty() => format!("{verdict} (replica {r})"),
            _ => verdict,
        }
    }
}

/// The one question a session puts before it spends a cold prefill on its own behalf.
pub trait PrefixCache: Send + Sync {
    /// Whether a round posting exactly the body `body` builds — the request the next round would
    /// send, byte for byte — would find its prompt still held where this session's turns run.
    ///
    /// The body is asked for THROUGH a closure rather than handed in: building it means serialising
    /// the whole conversation, and a door that cannot use it must not make the session pay for it.
    /// A door that does not call `body` is saying it has no question to ask with those bytes.
    fn probe(&self, body: &mut dyn FnMut() -> Option<String>) -> Reading;

    /// The door, in the words an operator reads. The answer is only actionable with it.
    fn describe(&self) -> String;
}

/// A door we neither run nor can query: a metered provider API. Its cache is its own; there is no
/// endpoint we can put this question to, and nothing survives the connection for us to assume.
pub struct Remote;

impl PrefixCache for Remote {
    /// Gone, and the body is never asked for: there is nowhere to post it, so serialising the
    /// conversation would be a cost bought for a foregone conclusion.
    fn probe(&self, _body: &mut dyn FnMut() -> Option<String>) -> Reading {
        Reading {
            warmth: Warmth::Gone,
            replica: None,
            heard: None,
            cause: None,
        }
    }
    fn describe(&self) -> String {
        "a provider API, whose prompt cache is not ours to ask about".into()
    }
}

/// A server the operator runs — this box's daemon server, or a `hosting = "self"` door, or a router
/// in front of a fleet of them. It outlives the daemon that talks to it, so it CAN still hold the
/// conversation, and it says whether it does.
pub struct Local {
    /// The door's `HOST:PORT`, as every other read of this server takes it (`/slots`,
    /// `/metrics.json` — see `crate::harness::prefill_watch`).
    pub endpoint: letibot_http::Endpoint,
}

impl Local {
    pub fn new(endpoint: letibot_http::Endpoint) -> Local {
        Local { endpoint }
    }

    /// The probe's address, as the log line and a row write it.
    fn url(&self) -> String {
        format!("http://{}{}", self.endpoint.authority(), PROBE_PATH)
    }

    /// Put the question and read the answer. Every way of failing is its own `cause`: a door that
    /// answered nonsense and one that never answered are different facts about the session.
    fn ask(&self, body: &mut dyn FnMut() -> Option<String>) -> Reading {
        let Some(body) = body() else {
            // Nothing to ask with — no backend that can build a request. Not `Gone`: a question
            // never put is not an answer about the cache.
            return unknown("this door builds no request body to ask with");
        };
        if body.is_empty() {
            return unknown("the request body was empty");
        }
        let mut ep = self.endpoint.clone();
        ep.connect_timeout = CONNECT_TIMEOUT;
        ep.read_timeout = READ_TIMEOUT;
        match letibot_http::post_json(&ep, PROBE_PATH, &body) {
            Ok(b) => match b.read_to_string() {
                Ok(text) => verdict(&text),
                Err(e) => unknown(format!("the answer did not arrive: {e}")),
            },
            // A door with no probe endpoint (404), one that refused the question, or one that was
            // not there at all: none is an answer about the cache, and the short timeout is what
            // makes "was not there" cheap. Which of them it was is kept, not flattened.
            Err(e) => unknown(why_failed(&e)),
        }
    }
}

impl PrefixCache for Local {
    fn probe(&self, body: &mut dyn FnMut() -> Option<String>) -> Reading {
        let read = self.ask(body);
        // One line per probe: what it read, or why it could not. Without it a probe that answered
        // is indistinguishable from one that never reached the server.
        info(&read.log_line(&self.url()));
        read
    }

    fn describe(&self) -> String {
        format!(
            "the server at {} ({} probe)",
            self.endpoint.authority(),
            PROBE_PATH
        )
    }
}

/// A reading that says nobody was told, and why.
fn unknown(cause: impl Into<String>) -> Reading {
    unknown_at(None, cause)
}

/// The same, keeping the replica the body named before it stopped being a reading.
fn unknown_at(replica: Option<String>, cause: impl Into<String>) -> Reading {
    Reading {
        warmth: Warmth::Unknown,
        replica,
        heard: None,
        cause: Some(cause.into()),
    }
}

/// A probe's line, in the daemon's own log. The reading says it once and the log is where a person
/// checks an answer against the request it was meant to predict.
fn info(line: &str) {
    eprintln!("harnessd: prompt cache probe: {line}");
}

/// Why a request that was put did not answer, in words a log line can carry.
fn why_failed(e: &letibot_http::HttpError) -> String {
    use std::io::ErrorKind::{TimedOut, WouldBlock};
    match e {
        letibot_http::HttpError::Status { code, body, .. } if body.trim().is_empty() => {
            format!("http {code} with an empty body")
        }
        letibot_http::HttpError::Status { code, body, .. } => {
            format!("http {code}: {}", head(body))
        }
        letibot_http::HttpError::Io(e) if matches!(e.kind(), WouldBlock | TimedOut) => {
            format!("the door did not answer in time: {e}")
        }
        letibot_http::HttpError::Io(e) => format!("the connection failed: {e}"),
        letibot_http::HttpError::Malformed(m) => format!("the answer was not HTTP: {m}"),
    }
}

/// The first ~200 bytes of a body, one line, with anything key-shaped redacted: a probe answer can
/// echo a request, and a log line is kept.
fn head(body: &str) -> String {
    let cut: String = body.chars().take(200).collect();
    let flat: String = cut
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    let red = crate::harness::refusal::redact(&flat, &[]);
    if cut.len() < body.len() {
        format!("`{red}…`")
    } else {
        format!("`{red}`")
    }
}

/// The reading, decided from the reply alone so the verdict is testable without a server.
///
/// A reply that names `would_restore` is a newer server's: it has answered for the real launch path,
/// so warm is its yes AND a restore that would reuse at least [`WARM_SHARE_PER_MILLE`] of the prompt
/// the server counted (R473). A reply with no `would_restore` is an older server's and is read by the
/// tier rule it was written for: warm when the best tier is not `"none"` and its tokens cover the
/// prompt (R412, R469). Either way, gone when the server says most of the prompt prefills, and
/// unknown when the reply is not a reading at all — never `Gone`, because a door's silence must not
/// be read as "nothing holds it" and re-seat the conversation for nothing.
pub fn verdict(reply: &str) -> Reading {
    match serde_json::from_str::<serde_json::Value>(reply) {
        Ok(v) => verdict_of(&v, reply),
        Err(e) => unknown(format!("the body is not JSON ({e}): {}", head(reply))),
    }
}

/// [`verdict`] for a body already parsed. `reply` is only what a cause quotes back.
fn verdict_of(v: &serde_json::Value, reply: &str) -> Reading {
    let replica = v
        .get("replica")
        .and_then(|r| r.as_str())
        .map(|r| r.to_string())
        .filter(|r| !r.is_empty());
    // The prompt the server counted in the body it was given. Without it there is no denominator,
    // and a share with no denominator is a guess.
    let Some(asked) = v.get("prompt_tokens").and_then(|t| t.as_u64()) else {
        return unknown_at(
            replica,
            format!(
                "`prompt_tokens` is missing or not a whole number: {}",
                head(reply)
            ),
        );
    };
    if asked == 0 {
        return unknown_at(
            replica,
            format!(
                "`prompt_tokens` is 0, so there is no denominator: {}",
                head(reply)
            ),
        );
    }
    let Some(best) = v.get("best").filter(|b| b.is_object()) else {
        return unknown_at(replica, format!("no `best` object: {}", head(reply)));
    };
    // The two fields the spec names, both required: a `best` that names no tier, or names one with
    // no count, is not a reading — and the safe direction is `Unknown`, because the reply's silence
    // must not be read as "nothing holds it" and re-seat the conversation for nothing.
    let Some(tier) = best.get("tier").and_then(|t| t.as_str()) else {
        return unknown_at(replica, format!("`best.tier` is missing: {}", head(reply)));
    };
    let tier = tier.to_string();
    let Some(best_tokens) = best.get("tokens").and_then(|t| t.as_u64()) else {
        return unknown_at(
            replica,
            format!("`best.tokens` is missing: {}", head(reply)),
        );
    };
    // R473's fields. `would_restore` is required to be a boolean when it is there at all, and a
    // `reuse_tokens` of the wrong type is as unusable as a missing one; the other two are read for
    // the log line only, so a shape this build cannot read is left out rather than failing the
    // reading.
    let would_restore = match v.get("would_restore") {
        None => None,
        Some(w) => match w.as_bool() {
            Some(yes) => Some(yes),
            None => {
                return unknown_at(
                    replica,
                    format!("`would_restore` is not true/false: {}", head(reply)),
                );
            }
        },
    };
    let reuse_tokens = match v.get("reuse_tokens") {
        None => None,
        Some(r) => match r.as_u64() {
            Some(n) => Some(n),
            None => {
                return unknown_at(
                    replica,
                    format!("`reuse_tokens` is not a whole number: {}", head(reply)),
                );
            }
        },
    };
    let warmth = match would_restore {
        // The server answered for the real launch path: its yes is the fact, and the depth a
        // restore would reuse is the ratio's numerator (R473). The tier no longer decides.
        Some(true) => match reuse_tokens {
            Some(reuse) => warm_or_gone(reuse, asked, &tier),
            None => {
                return unknown_at(
                    replica,
                    format!(
                        "`would_restore` is true and `reuse_tokens` is missing: {}",
                        head(reply)
                    ),
                );
            }
        },
        Some(false) => Warmth::Gone,
        // An older server: the tier rule the reply was written for (R412, R469).
        None if tier == "none" || best_tokens == 0 => Warmth::Gone,
        None => warm_or_gone(best_tokens, asked, &tier),
    };
    let heard = Heard {
        tier: tier.clone(),
        tokens: best_tokens,
        prompt_tokens: asked,
        reuse_tokens,
        best_lcp_tokens: v.get("best_lcp_tokens").and_then(|t| t.as_u64()),
        f_keep: v.get("f_keep").and_then(|f| f.as_f64()),
        would_restore,
    };
    Reading {
        warmth,
        replica,
        heard: Some(heard),
        cause: None,
    }
}

/// `held * 1000 >= asked * WARM_SHARE_PER_MILLE` — the floor without a division that rounds a
/// near-miss either way.
fn over_the_floor(held: u64, asked: u64) -> bool {
    held.saturating_mul(1000) >= asked.saturating_mul(WARM_SHARE_PER_MILLE)
}

/// A held prompt, judged by the share of it that would not have to be prefilled again.
fn warm_or_gone(held: u64, asked: u64, tier: &str) -> Warmth {
    if over_the_floor(held, asked) {
        Warmth::Warm {
            held,
            asked,
            tier: tier.to_string(),
        }
    } else {
        Warmth::Gone
    }
}

/// The door a session's turns run through. One fact decides it — `Config::own_server`, hardware the
/// operator runs — and the address comes from the backend that is actually wired up, so a session
/// on a `hosting = "self"` door asks that door and not the daemon's own server.
pub fn for_session(
    cfg: &crate::config::Config,
    provider: Option<&dyn letibot_backend::MessagesBackend>,
) -> Arc<dyn PrefixCache> {
    if !cfg.own_server() {
        return Arc::new(Remote);
    }
    // `authority()` is the HOST:PORT the requests are actually posted to, read off the URL rather
    // than from a field that could drift from it. A backend that names nothing parseable is asked
    // at the daemon's own server, which is the door `own_server` means.
    let endpoint = provider
        .map(|p| p.authority())
        .filter(|a| !a.trim().is_empty())
        .and_then(|a| letibot_http::Endpoint::parse(&a).ok())
        .unwrap_or_else(|| cfg.endpoint.clone());
    Arc::new(Local::new(endpoint))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A door we do not run never holds a conversation: the re-seat goes ahead, which is what it
    /// did before this seam existed — and it is not handed the conversation to ask with.
    #[test]
    fn a_provider_door_says_gone() {
        let mut built = 0usize;
        let mut body = || {
            built += 1;
            Some("{\"messages\":[]}".to_string())
        };
        assert_eq!(Remote.probe(&mut body).warmth, Warmth::Gone);
        assert!(!Remote.probe(&mut body).is_warm());
        assert_eq!(
            built, 0,
            "a door with nowhere to post does not make the session serialise the \
            conversation for it"
        );
    }

    /// The verdict, per tier, at the numbers the probe returns.
    #[test]
    fn a_tier_that_holds_the_prompt_is_warm_and_none_is_gone() {
        for tier in ["vram", "ram", "disk", "peer"] {
            assert_eq!(
                verdict(&format!(
                    r#"{{"prompt_tokens":100,"best":{{"tier":"{tier}","tokens":100,"est_restore_ms":0}}}}"#
                ))
                .warmth,
                Warmth::Warm {
                    held: 100,
                    asked: 100,
                    tier: tier.into()
                },
                "`{tier}` holding every token is warm"
            );
        }
        assert_eq!(
            verdict(
                r#"{"prompt_tokens":100,"best":{"tier":"none","tokens":0,"est_restore_ms":0}}"#
            )
            .warmth,
            Warmth::Gone,
            "nothing holds it"
        );
        // A tier named but holding nothing is a cache miss, whatever it is called.
        assert_eq!(
            verdict(r#"{"prompt_tokens":100,"best":{"tier":"vram","tokens":0}}"#).warmth,
            Warmth::Gone
        );
    }

    /// Most of the prompt held is warm enough to be the cheap path; a fraction of it is not, and
    /// the tie goes to the re-seat.
    #[test]
    fn a_partial_reading_is_warm_only_where_keeping_is_the_cheap_path() {
        assert!(
            verdict(r#"{"prompt_tokens":100,"best":{"tier":"ram","tokens":75}}"#).is_warm(),
            "three quarters held is a warm prompt with a cold tail"
        );
        assert_eq!(
            verdict(r#"{"prompt_tokens":100,"best":{"tier":"ram","tokens":74}}"#).warmth,
            Warmth::Gone,
            "well short of it is a cold prefill either way"
        );
        // A reading longer than the question cannot be a partial hit.
        assert!(
            verdict(r#"{"prompt_tokens":100,"best":{"tier":"vram","tokens":500}}"#).is_warm(),
            "a door that holds more than was asked holds what was asked"
        );
    }

    /// The reading has to be checkable against the reply it came from, so the log line names the
    /// numbers the server gave. The reply is the one measured on this box's darwin
    /// (`rel-next 4bff87c2e`, R473) for a body the server counted as 208 tokens: 233 in its best
    /// entry, a 158-token longest common prefix, and a restore that would reuse those 158.
    #[test]
    fn the_measured_answer_reads_warm_and_the_line_names_what_a_restore_would_keep() {
        let live = r#"{"best":{"est_restore_ms":22.99,"tier":"disk","tokens":158},"best_entry_tokens":233,"best_lcp_tokens":158,"f_keep":0.678,"f_sim":0.760,"media":false,"per_tier":[{"tier":"vram","tokens":0},{"tier":"ram","tokens":0},{"tier":"disk","tokens":158},{"tier":"peer","tokens":0}],"prompt_tokens":208,"replica":"http://127.0.0.1:8180","reuse_tokens":158,"why":"least-busy","would_restore":true}"#;
        let read = verdict(live);
        assert_eq!(
            read.warmth,
            Warmth::Warm {
                held: 158,
                asked: 208,
                tier: "disk".into()
            },
            "158 of 208 is 76%, over the floor, and the server says it would restore: Warm"
        );
        assert_eq!(read.replica.as_deref(), Some("http://127.0.0.1:8180"));
        assert!(
            read.held_resident(),
            "the server answered for the real launch path: a disk entry it would restore is the \
             cheap path, which is the tier restriction R473 drops"
        );
        let line = read.log_line("http://127.0.0.1:8083/v1/cache/probe");
        for field in [
            "warm",
            "best.tier=disk",
            "best.tokens=158",
            "prompt_tokens=208",
            "reuse_tokens=158",
            "best_lcp_tokens=158",
            "f_keep=0.678",
            "would_restore=true",
        ] {
            assert!(line.contains(field), "`{field}` in {line}");
        }
    }

    /// The server's own answer outranks the depth: a prompt it says a launch would not restore is
    /// cold however much the entry holds, because the bytes have to be prefilled either way.
    #[test]
    fn a_restore_the_server_says_would_miss_is_gone() {
        let read = verdict(
            r#"{"prompt_tokens":208,"best":{"tier":"disk","tokens":208},"reuse_tokens":208,"would_restore":false}"#,
        );
        assert_eq!(read.warmth, Warmth::Gone, "no restore, no cheap path");
        assert!(!read.held_resident());
        let line = read.log_line("http://127.0.0.1:8083/v1/cache/probe");
        assert!(line.contains("would_restore=false"), "{line}");
        assert!(line.contains("reuse_tokens=208"), "{line}");
    }

    /// The ratio is `reuse_tokens` over `prompt_tokens`, not the size of the best entry: an entry
    /// that holds most of the conversation is not a restore that reuses it.
    #[test]
    fn a_restore_that_would_reuse_less_than_the_floor_is_gone() {
        assert_eq!(
            verdict(
                r#"{"prompt_tokens":1000,"best":{"tier":"disk","tokens":900},"reuse_tokens":700,"would_restore":true}"#
            )
            .warmth,
            Warmth::Gone,
            "70% reused is a cold tail of 300 tokens, under the floor"
        );
        assert!(
            verdict(
                r#"{"prompt_tokens":1000,"best":{"tier":"disk","tokens":700},"reuse_tokens":750,"would_restore":true}"#
            )
            .is_warm(),
            "and exactly three quarters is the floor itself"
        );
    }

    /// An older server says nothing about a restore, and is read by the rule it was written for:
    /// the tier and the entry's tokens, with only vram and ram counting as held where the next
    /// request reads it (R469). Both shapes keep working on one build.
    #[test]
    fn an_older_answer_is_read_by_the_tier_rule_it_was_written_for() {
        let resident = verdict(r#"{"prompt_tokens":208,"best":{"tier":"ram","tokens":158}}"#);
        assert_eq!(
            resident.warmth,
            Warmth::Warm {
                held: 158,
                asked: 208,
                tier: "ram".into()
            }
        );
        assert!(resident.held_resident(), "a ram hit needs no restore");
        let restorable = verdict(r#"{"prompt_tokens":208,"best":{"tier":"disk","tokens":158}}"#);
        assert!(restorable.is_warm(), "the old rule called a disk hit warm");
        assert!(
            !restorable.held_resident(),
            "and an old server does not say what a restore would keep, so the tier still decides"
        );
        assert_eq!(
            verdict(r#"{"prompt_tokens":208,"best":{"tier":"none","tokens":0}}"#).warmth,
            Warmth::Gone
        );
        // The newer line names the four fields; an older server's line is what it always was.
        let line = restorable.log_line("http://127.0.0.1:8083/v1/cache/probe");
        assert!(!line.contains("would_restore"), "{line}");
        assert!(!line.contains("reuse_tokens"), "{line}");
    }

    /// A newer answer whose `would_restore` is true but whose depth is missing has not said how much
    /// of the prompt a restore would reuse — and a reading nobody can compute is not a verdict.
    #[test]
    fn a_restore_with_no_depth_is_unknown() {
        for body in [
            r#"{"prompt_tokens":208,"best":{"tier":"disk","tokens":158},"would_restore":true}"#,
            r#"{"prompt_tokens":208,"best":{"tier":"disk","tokens":158},"would_restore":"yes","reuse_tokens":158}"#,
            r#"{"prompt_tokens":208,"best":{"tier":"disk","tokens":158},"would_restore":true,"reuse_tokens":"158"}"#,
        ] {
            assert_eq!(verdict(body).warmth, Warmth::Unknown, "`{body}`");
        }
    }

    /// A preamble match is not the prompt. The replica's own words for a 211 993-token request were
    /// "closest of 34 entries has 78 289 tokens, lcp 4 486": 4 486 of 211 993 is 2.1%, far under the
    /// 75% floor, so the ratio rule reads it `Gone` and the re-seat is the answer.
    #[test]
    fn a_shallow_preamble_match_is_gone() {
        assert_eq!(
            verdict(r#"{"prompt_tokens":211993,"best":{"tier":"ram","tokens":4486}}"#).warmth,
            Warmth::Gone,
            "2.1% held is a cold prefill either way"
        );
    }

    /// Only the answering replica's own memory is somewhere the next request reads without moving
    /// the bytes again — on a server that says nothing about a restore. A `disk` or `peer` hit has to
    /// be restored, and a restore can miss, so a hit there is not the cheap path a re-seat is weighed
    /// against (R469's rule, kept for that shape; R473 reads `would_restore` when it is there).
    #[test]
    fn only_a_resident_tier_is_held_where_the_next_request_reads_it() {
        let held = |tier: &str| {
            verdict(&format!(
                r#"{{"prompt_tokens":100,"best":{{"tier":"{tier}","tokens":100}}}}"#
            ))
        };
        assert!(held("vram").held_resident());
        assert!(held("ram").held_resident());
        assert!(!held("disk").held_resident());
        assert!(!held("peer").held_resident());
        assert!(
            !verdict(r#"{"prompt_tokens":100,"best":{"tier":"none","tokens":0}}"#).held_resident()
        );
        assert!(!unknown("the door did not answer").held_resident());
    }

    /// A body that is not the reading the spec names teaches nothing, and the seam says so rather
    /// than guessing: a wrong `Warm` is the one answer that silently leaves a session on a stale
    /// prompt, and a wrong `Gone` re-seats it for nothing.
    #[test]
    fn a_reply_that_is_not_a_reading_is_unknown() {
        for body in [
            "",
            "not json",
            "[]",
            "{}",
            r#"{"best":null}"#,
            r#"{"tier":"vram"}"#,
            // A tier and a count with no prompt counted: nothing to compare them against.
            r#"{"best":{"tier":"vram","tokens":90}}"#,
            r#"{"prompt_tokens":0,"best":{"tier":"vram","tokens":0}}"#,
            // A `best` that names no tier, or names one and no count: not a reading, and the
            // session must not read a door's silence as "nothing holds it".
            r#"{"prompt_tokens":100,"best":{}}"#,
            r#"{"prompt_tokens":100,"best":{"tier":"vram"}}"#,
            r#"{"prompt_tokens":100,"best":{"tokens":100}}"#,
        ] {
            assert_eq!(verdict(body).warmth, Warmth::Unknown, "`{body}`");
        }
    }

    /// Which replica answered is recorded with the verdict — a door behind a router answers about
    /// the replica the request lands on, so a row that gives a verdict without naming it cannot be
    /// read against the fleet. Every verdict carries it, including a gone one, and `said` prints
    /// it. Nothing else reads it.
    #[test]
    fn the_replica_that_answered_is_recorded_with_the_verdict() {
        let warm = verdict(
            r#"{"prompt_tokens":100,"best":{"tier":"vram","tokens":100},"replica":"darwin-3"}"#,
        );
        assert!(warm.is_warm());
        assert_eq!(warm.replica.as_deref(), Some("darwin-3"));
        assert_eq!(
            warm.said(),
            "100 of 100 prompt tokens held in vram (replica darwin-3)"
        );
        let gone = verdict(
            r#"{"prompt_tokens":100,"best":{"tier":"none","tokens":0},"replica":"darwin-1"}"#,
        );
        assert_eq!(gone.warmth, Warmth::Gone);
        assert_eq!(gone.replica.as_deref(), Some("darwin-1"));
        assert_eq!(gone.said(), "nothing holds the prompt (replica darwin-1)");
        // A door that does not name one says so by not naming it, and the row reads clean.
        let plain = verdict(r#"{"prompt_tokens":10,"best":{"tier":"vram","tokens":10}}"#);
        assert_eq!(plain.replica, None);
        assert_eq!(plain.said(), "10 of 10 prompt tokens held in vram");
        // A door that could not be asked has no replica either; `said` still reads as a verdict.
        assert_eq!(
            unknown("the door was not there").said(),
            "the prompt cache could not be asked: the door was not there"
        );
    }

    /// The door is chosen from the one fact that decides it: hardware the operator runs holds a
    /// cache that outlives the daemon and can be asked about; a metered API's is not ours.
    #[test]
    fn the_door_is_the_server_we_run_or_the_api_we_do_not() {
        // The two doors' descriptions say which one answered, because the answer is only
        // actionable with that.
        assert!(Remote.describe().contains("provider API"));
        assert!(
            Local::new(letibot_http::Endpoint::new("127.0.0.1", 8080))
                .describe()
                .contains(PROBE_PATH)
        );
    }

    /// A stub server that answers the probe with the next body, then 404 forever, recording the
    /// requests it was asked for. It reads the whole request before answering, because the probe
    /// carries a request body and a half-read body is a broken pipe on the caller's side.
    fn serve(replies: Vec<(u16, String)>) -> (String, Arc<std::sync::Mutex<Vec<String>>>) {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let at = l.local_addr().unwrap().to_string();
        let asked: Arc<std::sync::Mutex<Vec<String>>> = Default::default();
        let record = asked.clone();
        std::thread::spawn(move || {
            let mut replies = replies.into_iter();
            for c in l.incoming() {
                let Ok(mut c) = c else { return };
                use std::io::{Read, Write};
                let mut head = Vec::new();
                let mut byte = [0u8; 1];
                let mut content_length = 0usize;
                // Read to the end of the headers, then the body they promise.
                while c.read_exact(&mut byte).is_ok() {
                    head.push(byte[0]);
                    if head.ends_with(b"\r\n\r\n") {
                        let text = String::from_utf8_lossy(&head).into_owned();
                        content_length = text
                            .lines()
                            .find(|l| l.to_ascii_lowercase().starts_with("content-length:"))
                            .and_then(|l| l.split(':').nth(1))
                            .and_then(|v| v.trim().parse::<usize>().ok())
                            .unwrap_or(0);
                        break;
                    }
                }
                let mut body = vec![0u8; content_length];
                let _ = c.read_exact(&mut body);
                record
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .push(format!(
                        "{} {}",
                        String::from_utf8_lossy(&head).lines().next().unwrap_or(""),
                        String::from_utf8_lossy(&body)
                    ));
                let (code, payload) = replies.next().unwrap_or((404, String::new()));
                let reply = format!(
                    "HTTP/1.1 {code} {}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{payload}",
                    if code == 200 { "OK" } else { "Not Found" },
                    payload.len()
                );
                let _ = c.write_all(reply.as_bytes());
            }
        });
        (at, asked)
    }

    fn local(at: &str) -> Local {
        Local::new(letibot_http::Endpoint::parse(at).expect("the stub's address"))
    }

    /// A door that accepts the question and says nothing: a server that is up and stuck, and the
    /// only way to reach the read timeout without a refused connection.
    fn hold() -> String {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let at = l.local_addr().unwrap().to_string();
        std::thread::spawn(move || {
            if let Ok(c) = l.accept() {
                std::thread::sleep(Duration::from_secs(6));
                drop(c);
            }
        });
        at
    }

    /// The request body is posted UNCHANGED: the probe asks about the bytes the next round sends,
    /// and a probe that reshaped or re-serialised them would be asking about a different prompt
    /// than the one the router hashes.
    const BODY: &str = r#"{"model":"darwin-1","messages":[{"role":"system","content":"you are"},{"role":"user","content":"hi"}],"tools":[{"type":"function"}],"chat_template_kwargs":{"reasoning_effort":"high","thinking":{"type":"auto"}},"prompt_cache_key":"s-1"}"#;

    /// The door's own path, end to end: the question is the round's body verbatim, and each answer
    /// the server can give becomes the matching verdict.
    #[test]
    fn the_probe_posts_the_real_request_body_and_reads_the_answer() {
        let mut ask = || Some(BODY.to_string());
        let (at, asked) = serve(vec![
            (
                200,
                r#"{"prompt_tokens":40,"best":{"tier":"vram","tokens":40,"est_restore_ms":0},"replica":"r2"}"#
                    .into(),
            ),
            (
                200,
                r#"{"prompt_tokens":40,"best":{"tier":"none","tokens":0,"est_restore_ms":0}}"#.into(),
            ),
            (
                200,
                r#"{"prompt_tokens":40,"best":{"tier":"disk","tokens":1,"est_restore_ms":900}}"#.into(),
            ),
            (404, String::new()),
        ]);
        let read = local(&at).probe(&mut ask);
        assert!(read.is_warm(), "the vram hit: {:?}", read);
        assert_eq!(read.replica.as_deref(), Some("r2"), "which one answered");
        assert_eq!(local(&at).probe(&mut ask).warmth, Warmth::Gone, "the miss");
        assert_eq!(
            local(&at).probe(&mut ask).warmth,
            Warmth::Gone,
            "a token of forty is well short"
        );
        assert_eq!(
            local(&at).probe(&mut ask).warmth,
            Warmth::Unknown,
            "a door with no probe endpoint teaches nothing, and 404 is not an error the session \
             pays for"
        );
        let asked = asked.lock().unwrap().clone();
        assert_eq!(asked.len(), 4, "{asked:?}");
        assert!(
            asked[0].starts_with("POST /v1/cache/probe HTTP/1.1"),
            "{}",
            asked[0]
        );
        // Byte for byte the body that was handed in: same fields, same order, nothing added.
        assert!(
            asked[0].ends_with(BODY),
            "the probe is asked with the round's own body:\n{}\n---\nasked: {}",
            asked[0],
            BODY
        );
    }

    /// A door that is not there, and a door that answers nonsense, are both `Unknown` — and the
    /// session does not wait for either. The bound is generous: the timeouts are 500ms and 2s.
    #[test]
    fn a_door_that_does_not_answer_is_unknown_and_costs_seconds_not_minutes() {
        // Nothing is listening on this port: the bind gives one no stub took.
        let at = {
            let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            l.local_addr().unwrap().to_string()
        };
        let began = std::time::Instant::now();
        let mut ask = || Some(BODY.to_string());
        assert_eq!(local(&at).probe(&mut ask).warmth, Warmth::Unknown);
        assert!(
            began.elapsed() < Duration::from_secs(5),
            "{:?}",
            began.elapsed()
        );

        // A 200 whose body is not a reading.
        let (at, _) = serve(vec![(200, "<html>no</html>".into())]);
        assert_eq!(local(&at).probe(&mut ask).warmth, Warmth::Unknown);
        // Nothing to ask with is not an answer either: no request is put — neither a door with no
        // body to build nor one whose body is empty bytes.
        let (at, asked) = serve(vec![]);
        assert_eq!(local(&at).probe(&mut || None).warmth, Warmth::Unknown);
        assert_eq!(
            local(&at).probe(&mut || Some(String::new())).warmth,
            Warmth::Unknown
        );
        assert!(asked.lock().unwrap().is_empty(), "no body, no probe");
    }

    /// The five ways a probe comes back empty-handed are five different facts, and the line the
    /// daemon logs has to say which: a session left on a stale prompt is only explicable from it.
    #[test]
    fn every_unknown_cause_is_logged_apart() {
        let mut ask = || Some(BODY.to_string());
        let (no_endpoint, _) = serve(vec![(404, String::new())]);
        let (nonsense, _) = serve(vec![(200, "<html>no</html>".into())]);
        let (no_best, _) = serve(vec![(200, r#"{"prompt_tokens":100}"#.into())]);
        let silent = hold();
        // A door that is not there at all: the bind gives a port nothing is listening on.
        let nobody = {
            let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            l.local_addr().unwrap().to_string()
        };
        let mut lines = Vec::new();
        for (what, at) in [
            ("http 404", no_endpoint.as_str()),
            ("did not answer in time", silent.as_str()),
            ("is not JSON", nonsense.as_str()),
            ("no `best` object", no_best.as_str()),
            ("connection failed", nobody.as_str()),
        ] {
            let read = local(at).probe(&mut ask);
            assert_eq!(read.warmth, Warmth::Unknown, "{what}: {read:?}");
            let line = read.log_line(&format!("http://{at}{PROBE_PATH}"));
            assert!(line.contains(what), "`{what}` in {line}");
            assert!(line.contains(at), "the door is named: {line}");
            lines.push(line);
        }
        for (i, one) in lines.iter().enumerate() {
            for other in &lines[i + 1..] {
                assert_ne!(one, other, "two causes read the same: {one}");
            }
        }
    }
}
