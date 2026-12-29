//! The seam between the turn engine and whatever runs the model.
//! A backend declares what it cannot guarantee so tests skip loudly.
//! Depends on `letibot-transcript` alone, so a provider backend does not link the rendering stack.

use letibot_transcript::TranscriptItem;
use std::time::Duration;

/// What a backend can actually promise. Every field is a fact about the backend,
/// not a preference, and every one of them changes what a test may assert.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BackendCaps {
    /// We render the prompt and submit tokens. False for any provider API.
    pub renders_locally: bool,
    /// `/completion` with a token array. False means `messages` only.
    pub accepts_token_ids: bool,
    /// Per-request cache accounting good enough for `EXPLAIN` to attribute a
    /// prefill. A provider reporting only `cached_tokens` is `Coarse`.
    pub cache_reporting: CacheReporting,
    /// What a token costs, which decides whether compaction is a latency
    /// optimisation or a spend control.
    pub meter: Meter,
    pub prefix: PrefixGuarantee,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CacheReporting {
    /// Per-stage counters: which prefix matched, where it diverged, what that cost.
    /// Only obtainable from a server we run.
    PerStage,
    /// A single `cached_tokens`-shaped number.
    Coarse,
    None,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Meter {
    /// Tokens cost wall clock. Local, and our own cloud compute - the operator's
    /// point is that renting the hardware makes these the same case, because you
    /// pay for time either way.
    WallClock,
    /// Tokens cost money. Compaction stops being a latency optimisation.
    Metered,
}

/// How strongly the append-only prompt invariant holds. The claim that a prefix
/// violation is blocked holds only for token ids over memory we own; it does not
/// survive a `messages` API.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum PrefixGuarantee {
    /// Violation is unrepresentable. Assert the region property directly.
    Structural,
    /// We send messages; the provider renders. We can only check afterwards that
    /// its cache behaved as though the prefix was stable - a weaker, statistical
    /// claim about the past.
    Asserted,
    /// Nothing to check. A suite reaching this must skip and say so.
    None,
}

/// What a turn cost, in the unit that backend actually charges.
///
/// One type with an explicit meter, so a report cannot add milliseconds to dollars.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TurnCost {
    pub meter: Meter,
    pub prompt_tokens: u64,
    pub cached_tokens: u64,
    pub generated_tokens: u64,
    pub wall_ms: u64,
    /// Only meaningful when `meter == Metered`. `None` under `WallClock` - not
    /// zero, because zero is a number somebody will sum.
    pub micros_usd: Option<u64>,
}

/// One turn's work, in terms a local and a remote backend can both realise. It
/// carries the transcript, not a rendered prompt: realisation is the backend's
/// job, and a rendered string would force every backend through the render stack.
#[derive(Debug, Clone)]
pub struct TurnRequest<'a> {
    pub system: &'a str,
    pub tools_json: &'a [String],
    pub items: &'a [TranscriptItem],
    /// Items this request carries and the transcript does not: rendered after
    /// `items`, committed nowhere, so the next request's cached prefix is exactly
    /// `items`. Never a `System` item - the provider refuses a trailing one.
    pub tail: &'a [TranscriptItem],
    pub max_output_tokens: Option<u32>,
    /// `None` keeps the backend's own setting. `Some(false)` asks this one request not to think:
    /// a cheap turn whose expected end is silence.
    pub thinking: Option<bool>,
    /// Ask for a JSON object reply, where the door has a switch for it. A verdict call's schema
    /// is a JSON object, and an answer in prose is a void.
    pub json: bool,
}

pub trait Backend {
    fn caps(&self) -> BackendCaps;

    /// Human-readable, for `EXPLAIN` and for test skip messages. A skip that does
    /// not say which backend caused it wastes the reader's time.
    fn name(&self) -> &str;
}

/// One piece of a streamed answer, as a `messages` API hands it over. The
/// turn engine forwards these to its event sink the way it forwards a local
/// server's token deltas, so a head draws a cloud turn and a local one alike.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Delta {
    Text(String),
    /// `reasoning_content` (DeepSeek, GLM, Grok) - the thinking, kept apart from
    /// the answer by the API rather than by a parser.
    Reasoning(String),
    /// A fragment of a tool call. The first fragment for an `index` carries the
    /// id and the name; every fragment appends to the arguments.
    ToolCall {
        index: usize,
        id: Option<String>,
        name: Option<String>,
        arguments: String,
    },
    /// The prompt being processed, as a server we run publishes it on the stream itself
    /// (`return_progress: true`, llama.cpp's `prompt_progress`). Not text: it says nothing about
    /// the answer, and no head draws it as one.
    Progress {
        total: u64,
        cache: u64,
        processed: u64,
    },
    /// The provider's own generated-token count, when a stream chunk carried `usage`:
    /// `completion_tokens` is exact where counting deltas is only a proxy.
    Usage {
        generated: u64,
    },
    /// Nothing arrived for a beat. Not from the wire: a backend says it while the server is silent,
    /// so the caller can still be stopped - a `Stop` answer ends the round at once.
    Idle,
}

/// Why the answer stopped, in the API's own terms.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Finish {
    Stop,
    Length,
    ToolCalls,
    /// The API said something this crate does not model; kept verbatim.
    Other(String),
}

/// A finished answer: everything the deltas built, plus what it cost.
#[derive(Debug, Clone, PartialEq)]
pub struct Completion {
    pub text: String,
    pub reasoning: String,
    pub tool_calls: Vec<letibot_transcript::ToolCall>,
    pub finish: Finish,
    pub cost: TurnCost,
    /// The provider's `usage` object verbatim, for a metrics row somebody reads
    /// later without this crate's model of it.
    pub raw_usage: Option<String>,
    /// The same thinking as `reasoning`, as the signed blocks that produced it, since replay needs
    /// the opaque signature. Empty for plain-text thinking; `reasoning` stays the concatenation.
    pub thoughts: Vec<Thought>,
}

/// One thinking block a provider returned, with the field that very provider needs back.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Thought {
    /// The thinking text, exactly as the provider returned it - a summary, when it summarizes.
    pub text: String,
    /// How it must be replayed to the provider that produced it.
    pub field: letibot_transcript::ReasoningField,
}

/// Whether to keep streaming.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StreamFlow {
    Continue,
    /// Close the connection now - an urgent steering message, a guard.
    Stop,
}

#[derive(Debug)]
pub enum BackendError {
    /// The provider could not be reached, or the connection died mid-answer. `kind` is the io
    /// failure underneath when there was one, so a deadline stays a deadline for the caller's retry
    /// rule instead of being read back out of the sentence.
    Unreachable {
        message: String,
        kind: Option<std::io::ErrorKind>,
    },
    /// The provider answered and said no: a bad key, a bad model, a quota.
    Refused {
        status: u16,
        body: String,
        /// `Retry-After` in seconds, when the provider sent one: the only form of *when may I come
        /// back* a caller may sleep on.
        retry_after: Option<u64>,
    },
    /// 2xx, but not the shape expected.
    Malformed(String),
    /// The caller asked to stop; nothing is recorded as a finished answer.
    Aborted,
}

impl BackendError {
    /// A transport failure, with the io kind under it when there is one.
    pub fn unreachable(message: impl Into<String>, kind: Option<std::io::ErrorKind>) -> Self {
        BackendError::Unreachable {
            message: message.into(),
            kind,
        }
    }

    /// Whether this was a deadline rather than a reset: one `io::ErrorKind`, never a substring.
    pub fn timed_out(&self) -> bool {
        matches!(
            self,
            BackendError::Unreachable {
                kind: Some(std::io::ErrorKind::TimedOut),
                ..
            }
        )
    }
}

impl std::fmt::Display for BackendError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            BackendError::Unreachable { message, .. } => {
                write!(f, "provider unreachable: {message}")
            }
            BackendError::Refused { status, body, .. } => {
                write!(f, "provider refused ({status}): {body}")
            }
            BackendError::Malformed(m) => write!(f, "provider answered something unexpected: {m}"),
            BackendError::Aborted => write!(f, "the turn was aborted by its caller"),
        }
    }
}

impl std::error::Error for BackendError {}

/// A backend that takes the transcript and answers with a completion. The turn
/// engine keeps its token ledger as the local record, tokenised with the session's
/// own vocabulary and never sent anywhere.
pub trait MessagesBackend: Send + Sync {
    fn caps(&self) -> BackendCaps;

    /// `deepseek`, `glm`, `grok` - the preset's name.
    fn name(&self) -> &str;

    /// The model id sent on the wire.
    fn model(&self) -> &str;

    /// `HOST:PORT` of the thing this backend actually talks to, for a message that
    /// has to name it: read from the URL the request is posted to, not stored
    /// beside it where it could drift away from the daemon's configuration.
    fn authority(&self) -> String;

    /// Whether this backend asked its door for progress ON THE STREAM (`return_progress`), so
    /// nothing has to poll an endpoint for it. A wrapper must forward this answer: the daemon
    /// reads it to decide whether a round reports progress of its own.
    fn progress_on_the_stream(&self) -> bool {
        false
    }

    /// Whether asking this door not to think changes the prompt it renders, not only the answer:
    /// a chat-template kwarg is read by the template, which may put different words at the head
    /// of the system block. A wrapper must forward it: the summary turn reads it to keep the
    /// conversation's prompt byte for byte, or a prefix cache reuses nothing.
    fn thinking_off_reshapes_the_prompt(&self) -> bool {
        false
    }

    /// [`Self::complete`] for a request whose answer must not be spent on thinking, on a door where
    /// [`Self::thinking_off_reshapes_the_prompt`]: the thought is capped after the prompt is
    /// rendered, so the prompt stays the conversation's. The default thinks as the door does.
    /// A wrapper must forward it.
    fn complete_thoughtless(
        &self,
        req: &TurnRequest<'_>,
        on_delta: &mut dyn FnMut(&Delta) -> StreamFlow,
    ) -> Result<Completion, BackendError> {
        self.complete(req, on_delta)
    }

    /// The body a round on this door WOULD post, built by the same function the real round calls —
    /// not a copy of it. R412 puts these exact bytes to a server's prompt-cache probe
    /// (`POST <base>/v1/cache/probe`), and a probe asked with a hand-made body is a question about
    /// bytes nobody intends to send: the answer would be about a different prefix from the one the
    /// router hashes and the cache holds. `None` is a door with no builder to ask — a backend whose
    /// request we do not shape, or one whose cache is not ours to query — and the caller then says
    /// "nobody can say" instead of guessing from a body it invented.
    ///
    /// The probe's own endpoint refuses a prompt that carries MEDIA (a picture's count depends on its
    /// own preprocessing), so a door whose round body may carry a picture names it in the body it
    /// answers here, in the place the picture would be. The body is then the round's own up to its
    /// first picture — and that is the limit of what the answer means: the picture is where these
    /// bytes part company with the request they describe (R470).
    fn probe_body(&self, _req: &TurnRequest<'_>) -> Option<String> {
        None
    }

    /// How long this door is given for its first byte, as the deadline in force right now. `None`
    /// for a backend with no first-byte knob of its own — every door that makes the tokens here,
    /// where there is no silence to outwait. The daemon reads it to say, in the sentence about a
    /// round that never answered, how long it actually waited: a deadline that was widened three
    /// rounds ago is not the one the configuration names.
    fn first_byte_deadline(&self) -> Option<Duration> {
        None
    }

    /// Give this door a longer first-byte deadline, in place, and answer with the one now in
    /// force, or `None` when there is no knob. `at_most` is the ceiling the caller sets — the
    /// answer budget, the deadline a round that HAS started answering is given — and a backend
    /// clamps itself to it, as it already clamps the first-byte deadline to the answer deadline.
    ///
    /// The caller is sending the SAME request again because the door said NOTHING, and a server
    /// still working through a long prompt answers LATER, not inside the same silence again: the
    /// work is already half done on its side. A retry held at the deadline that just expired is a
    /// retry designed to expire, so the widening is the part of the retry that can succeed.
    fn widen_first_byte(&mut self, _at_most: Duration) -> Option<Duration> {
        None
    }

    /// A cheap check that the door answers again, used while a self-hosted door is out: the
    /// daemon probes this before re-sending a whole prompt and to take a parked turn up again. The
    /// default says no for a backend that is not an HTTP door.
    fn answers_now(&self) -> bool {
        false
    }

    /// One completion over the request, streaming deltas to `on_delta` as they
    /// arrive. `StreamFlow::Stop` from the callback closes the connection and
    /// the result is `Err(BackendError::Aborted)`.
    fn complete(
        &self,
        req: &TurnRequest<'_>,
        on_delta: &mut dyn FnMut(&Delta) -> StreamFlow,
    ) -> Result<Completion, BackendError>;
}

impl BackendCaps {
    /// The shape of a llama.cpp server we run ourselves - local or rented, the
    /// operator's distinction being that rented compute is still billed by time.
    pub const OWN_SERVER: BackendCaps = BackendCaps {
        renders_locally: true,
        accepts_token_ids: true,
        cache_reporting: CacheReporting::PerStage,
        meter: Meter::WallClock,
        prefix: PrefixGuarantee::Structural,
    };

    /// The shape of a token-metered provider API. Not implemented; reserved so the
    /// tests that must weaken against it can be written now.
    pub const METERED_API: BackendCaps = BackendCaps {
        renders_locally: false,
        accepts_token_ids: false,
        cache_reporting: CacheReporting::Coarse,
        meter: Meter::Metered,
        prefix: PrefixGuarantee::Asserted,
    };

    /// Whether an invariant suite may assert the structural prefix property, or
    /// must weaken or skip. Call this instead of testing fields ad hoc, so the
    /// decision is made in one place.
    pub fn may_assert_structural_prefix(&self) -> bool {
        self.prefix == PrefixGuarantee::Structural
    }

    /// The message a suite must print when it cannot check what it was written to
    /// check. Returning a message rather than a bool is deliberate: it makes the
    /// silent-skip harder to write than the loud one.
    pub fn skip_reason(&self, what: &str) -> Option<String> {
        match self.prefix {
            PrefixGuarantee::Structural => None,
            g => Some(format!(
                "SKIPPED {what}: this backend guarantees {g:?}, not Structural. \
                 The check did not run and this is not a pass."
            )),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_metered_api_cannot_claim_the_structural_invariant() {
        assert!(BackendCaps::OWN_SERVER.may_assert_structural_prefix());
        assert!(!BackendCaps::METERED_API.may_assert_structural_prefix());
    }

    #[test]
    fn skipping_produces_a_reason_that_denies_it_is_a_pass() {
        assert!(BackendCaps::OWN_SERVER.skip_reason("I1").is_none());
        let r = BackendCaps::METERED_API.skip_reason("I1").unwrap();
        assert!(r.contains("did not run"), "{r}");
        assert!(r.contains("not a pass"), "{r}");
    }

    #[test]
    fn wall_clock_cost_carries_no_money_figure() {
        // zero dollars is a number somebody will sum into a total; absent is not
        let c = TurnCost {
            meter: Meter::WallClock,
            prompt_tokens: 10,
            cached_tokens: 8,
            generated_tokens: 4,
            wall_ms: 120,
            micros_usd: None,
        };
        assert!(c.micros_usd.is_none());
    }

    #[test]
    fn guarantees_are_ordered_so_a_suite_can_compare_them() {
        assert!(PrefixGuarantee::Structural < PrefixGuarantee::Asserted);
        assert!(PrefixGuarantee::Asserted < PrefixGuarantee::None);
    }
}
