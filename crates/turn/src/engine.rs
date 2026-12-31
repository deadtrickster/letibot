//! The turn engine: render, tokenize, append, submit, stream, parse, append. The generation prompt
//! is submitted but committed only once the turn produces something, so `render_incremental ≡
//! render` holds. Ledger rows are cut from the streamed ids; a failed turn leaves the region unchanged.

use std::sync::Arc;
use std::time::Instant;

use letibot_backend::BackendCaps;
use letibot_dialect::{
    ControlRole, DialectSpec, Parser, ReasoningField, RenderSpan, RenderState, StablePrefix,
    TokenDecoder,
};
use letibot_tokencore::{
    ControlMap, TokenId, TokenLedger, Vocab, VocabDecoder, resolve, resolve_stops, tokenize_spans,
};
use letibot_transcript::TranscriptItem;
use serde_json::Value;

use crate::capture::FrameCapture;
use crate::completion::{Chunk, CompletionRequest, FinishReason};
use crate::events::{DeltaTarget, EventSink, TurnEvent, args_digest, head_hex};
use crate::guards::{GuardSet, TextRepeat, Trip};
use crate::http::{self, Endpoint, Flow, HttpError};
use crate::items::{self};
use crate::length::{self, EmptyReason, LengthVerdict, SalvageBudget, TurnShape};
use crate::metrics::{TurnMetrics, cost_from};
use crate::prefix::{self, PrefixCheck, PrefixWitness};
use crate::renderer::PromptRenderer;
use crate::steering::{NoSteering, PREFILL_STEERED, Pending, SteeringSource};
use crate::stream::{AbortCause, IdAccumulator, StreamError, StreamOutcome};

#[derive(Debug)]
pub enum EngineError {
    /// A control token or stop literal the vocabulary does not have as one entry.
    /// Raised at construction, which is the only moment it is cheap: a stop that is
    /// silently a multi-token sequence never fires, and the turn runs to `n_ctx`.
    Control(letibot_tokencore::ControlResolveError),
    Tokenize(String),
    Ledger(String),
}

impl std::fmt::Display for EngineError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            EngineError::Control(e) => write!(f, "{e}"),
            EngineError::Tokenize(m) | EngineError::Ledger(m) => write!(f, "{m}"),
        }
    }
}

impl std::error::Error for EngineError {}

/// Why a turn did not produce a recordable result.
#[derive(Debug)]
pub enum TurnFailure {
    /// The two hard-fail cases. Never a success, under any policy value.
    EmptyLength {
        turn_id: String,
        reason: EmptyReason,
        metrics: Box<TurnMetrics>,
    },
    /// Any truncated argument fails the whole batch. The notices are what
    /// the model must be told, in tool results, not in a log.
    BatchTruncated {
        turn_id: String,
        truncated: Vec<String>,
        notices: Vec<String>,
        metrics: Box<TurnMetrics>,
    },
    /// The turn stopped with the reasoning block still open and committed no assistant
    /// content. Never an empty success: the loop's answer is steering, not a hard stop.
    UnfinishedReasoning {
        turn_id: String,
        metrics: Box<TurnMetrics>,
    },
    /// The salvage cap is spent (the bounded retry).
    SalvageExhausted {
        turn_id: String,
        streak: u32,
    },
    /// A summary turn finished on the length limit twice, which no third attempt improves: the
    /// record could not be written inside the budget it was given, and the retry's budget was
    /// raised by what the first one spent on thinking. The compaction refuses it rather than
    /// folding the conversation onto half a record.
    SummaryCutOff {
        turn_id: String,
        /// The caps the two attempts were given, in the door's own tokens.
        cap: u32,
        raised: u32,
        /// Tokens the last attempt generated, reasoning included, and the thinking's share of them
        /// as [`crate::compaction::reasoning_spent`] estimates it.
        generated: u64,
        reasoning: u64,
        /// Characters of record the last attempt wrote, and the record's own room in characters.
        wrote: usize,
        asked: u64,
    },
    /// The guard fired.
    Guard {
        turn_id: String,
        trip: Trip,
    },
    /// The caller's cancel flag was set, so the turn was abandoned and nothing was committed.
    Cancelled,
    Http(HttpError),
    Stream(StreamError),
    Engine(EngineError),
}

impl std::fmt::Display for TurnFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            TurnFailure::EmptyLength { reason, .. } => write!(
                f,
                "the turn hit the output limit having produced nothing usable ({}). \
                 This is a failed turn, not a short one.",
                reason.as_str()
            ),
            TurnFailure::BatchTruncated { truncated, .. } => write!(
                f,
                "the turn hit the output limit with {} truncated tool argument(s); the \
                 whole batch was refused",
                truncated.len()
            ),
            TurnFailure::UnfinishedReasoning { .. } => write!(
                f,
                "the turn stopped inside its own reasoning block and said nothing; \
                 this is a failed turn, not an empty one"
            ),
            TurnFailure::SalvageExhausted { streak, .. } => {
                write!(f, "{streak} consecutive length salvages; the cap is spent")
            }
            TurnFailure::SummaryCutOff {
                cap,
                raised,
                generated,
                reasoning,
                wrote,
                asked,
                ..
            } => write!(
                f,
                "the summary turn finished on the model's length limit twice: it was given \
                 {cap} tokens, then {raised} with the thinking it spent accounted for, and it \
                 generated {generated} tokens, {reasoning} of those on reasoning, and wrote {wrote} \
                 characters of a record it was asked for {asked} of. A third attempt would spend \
                 the room the same way, so nothing was compacted and the conversation is whole. \
                 Compact again with a larger window, or on a door that can turn thinking off."
            ),
            TurnFailure::Guard { trip, .. } => write!(f, "{}: {}", trip.code, trip.detail),
            TurnFailure::Cancelled => write!(
                f,
                "the compaction was cancelled before it landed and nothing was committed; the \
                 fold will run again on the next turn"
            ),
            TurnFailure::Http(e) => write!(f, "{e}"),
            TurnFailure::Stream(e) => write!(f, "{e}"),
            TurnFailure::Engine(e) => write!(f, "{e}"),
        }
    }
}

impl std::error::Error for TurnFailure {}

impl From<HttpError> for TurnFailure {
    fn from(e: HttpError) -> Self {
        TurnFailure::Http(e)
    }
}

impl From<StreamError> for TurnFailure {
    fn from(e: StreamError) -> Self {
        TurnFailure::Stream(e)
    }
}

impl From<EngineError> for TurnFailure {
    fn from(e: EngineError) -> Self {
        TurnFailure::Engine(e)
    }
}

/// A turn that may be recorded.
///
/// No public constructor: [`TurnOk::new`] is private and asserts the verdict.
#[derive(Debug, Clone)]
pub struct TurnOk {
    pub turn_id: String,
    pub items: Vec<TranscriptItem>,
    pub metrics: TurnMetrics,
    pub verdict: LengthVerdict,
    /// The output was cut short but is usable. Surfaced, never swallowed:
    /// "a truncated turn is never reported as a completed one" is this field plus
    /// the `TurnFinished` event's `finish_reason`.
    pub truncated: bool,
    /// Steering messages injected at this turn's step boundary.
    pub steering_applied: Vec<TranscriptItem>,
    /// Steering waiting when this generation began, appended before the prompt was built.
    ///
    /// Kept apart from [`Self::steering_applied`]: the caller reconciles ids positionally.
    pub steering_before: Vec<TranscriptItem>,
}

impl TurnOk {
    fn new(
        turn_id: String,
        items: Vec<TranscriptItem>,
        metrics: TurnMetrics,
        verdict: LengthVerdict,
        interrupted: bool,
        steering_applied: Vec<TranscriptItem>,
        steering_before: Vec<TranscriptItem>,
    ) -> TurnOk {
        assert!(
            verdict.may_record_as_success(),
            "BUG: a verdict of {verdict:?} reached TurnOk. §5.7 says this turn failed; \
             constructing it as a success is the defect this type exists to prevent."
        );
        TurnOk {
            // Two ways to be cut short and both must show: the `length`, and an
            // urgent steering message that stopped generation. A kept partial reported
            // as a complete turn is the same defect as a swallowed `finish_reason`.
            truncated: interrupted || matches!(verdict, LengthVerdict::TruncatedText),
            turn_id,
            items,
            metrics,
            verdict,
            steering_applied,
            steering_before,
        }
    }
}

/// One provider round's outcome, from the round itself: an answer, or the round said NOTHING and
/// committed nothing, so the caller may ask the very same request again.
///
/// A cut reply needs no third case: it IS an answer - the partial, kept as a row with
/// `truncated: true`, as it has always been kept - and [`TurnOk::verdict`] is what says it was cut.
/// [`TurnEngine::run_turn_messages_with_tail`] is the one that decides whether to ask for the rest.
pub enum RoundOutcome {
    /// Boxed, as `TurnEvent` boxes its own big payloads: the other arm is a word, and an
    /// unboxed one makes every `Result<RoundOutcome, _>` the size of a `TurnOk`.
    Answer(Box<TurnOk>),
    /// A `finish_reason=stop` whose `content` was empty and which proposed no call: not an answer,
    /// and NOTHING was appended, so the request asked again is byte-identical to the one just sent.
    SaidNothing,
}

/// Whether a round's rows carry something a reader could read: text that says something, or a
/// call. The empty-reply warning asks THIS rather than the finish reason, because the round that
/// ends the turn is the one whose rows are here - and a `stop` is what an empty answer arrives on.
fn round_said_something(ok: &TurnOk) -> bool {
    ok.items.iter().any(|item| match item {
        TranscriptItem::Assistant {
            text, tool_calls, ..
        } => !letibot_transcript::says_nothing(text) || !tool_calls.is_empty(),
        _ => false,
    })
}

/// What the harness says when it asks a round again because the answer said nothing: one line, in
/// the harness's own voice (`Speaker::Agent`, the shape every harness notice has), naming what came
/// back and the two moves that answer it. A row rather than a `tail` item because it is an event the
/// model is sent, and the conversation keeps one row per event. The row is read by the person too,
/// verbatim, so it says it is a re-ask: the 12-24 sweep read the old opening - *Your reply said
/// nothing* - as the reply having failed, on turns that went on to answer in full.
fn continuation_nudge() -> TranscriptItem {
    TranscriptItem::User {
        speaker: letibot_transcript::Speaker::Agent,
        parts: vec![letibot_transcript::UserPart::Text {
            text: "That reply came back with nothing in it (no content, no tool call), so this is \
                   the same request sent once more. Continue where you stopped: make the next tool \
                   call, or give the answer."
                .into(),
        }],
    }
}

/// Everything about the model that does not change between turns.
///
/// It owns its model facts by `Arc`, so a session can switch vocabulary and renderer.
pub struct TurnEngine {
    vocab: Arc<Vocab>,
    control: ControlMap,
    stop_ids: Vec<TokenId>,
    client_stop_ids: Vec<TokenId>,
    renderer: Arc<dyn PromptRenderer>,
    parser: Arc<dyn Parser>,
    spec: DialectSpec,
    pub endpoint: Endpoint,
    pub caps: BackendCaps,
    pub model: String,
    pub sampling: Value,
    pub salvage: SalvageBudget,
    /// The server's own media marker, from `/props` at startup, or `None` for an endpoint
    /// that takes no images. Never a dialect's vision tokens.
    pub media_marker: Option<String>,
    /// Where a refused frame and its neighbours are written. On by default;
    /// see [`FrameCapture`] for why the default is on rather than off.
    pub frame_capture: FrameCapture,
    /// The whole turn's start in Unix ms, if the caller knows it.
    ///
    /// The engine runs one round, so whoever runs the rounds stamps this.
    pub turn_began_ms: Option<u64>,
    /// Hand the next turn a lead with reasoning already closed.
    ///
    /// A property of ONE turn, set by the compaction and cleared however it ends.
    suppress_reasoning: bool,
    /// `Some(false)` runs the next rounds without thinking, on both paths; `None` is the
    /// backend's own setting. Set per turn by whoever runs the rounds.
    pub thinking: Option<bool>,
    /// The turn was opened by a sentence that allows an empty reply (a restart's), so an answer
    /// that says nothing IS that reply and is not made a row: a row nobody would read is still a
    /// row the model meets in its next prompt and the head draws as a "no reply" line.
    pub quiet_end: bool,
    /// This round is WORK, so an answer that never arrived is a defect and not an ending: on the
    /// provider path a reply cut short by `finish_reason=length` is asked for AGAIN until it stops
    /// on its own (a few times, then the turn says it is incomplete), and a reply that says nothing
    /// and asks for nothing is asked for again ONCE.
    ///
    /// Off by default, because an empty answer is the right answer more than once: a [`Self::quiet_end`]
    /// turn was opened by a sentence that allows it, a cheap wake's round is capped by design, and a
    /// compaction summary's cap IS its budget - continuing it would write a record larger than the
    /// room it was sized for. Whoever runs the rounds sets it for the turns where the answer is owed,
    /// and clears it again. It covers a turn cut mid-sentence at the door's token cap, and a round
    /// carrying only `reasoning_content` with `content` empty, right after a tool result.
    pub expect_an_answer: bool,
    /// How many times this turn asks a reply cut by `finish_reason=length` for the rest of ITSELF.
    /// The bound is a door's and a session's, not the engine's: a small cap wants more askings, a
    /// talkative door fewer, and `0` means never continue. Set beside [`Self::expect_an_answer`]
    /// wherever a turn is opened; the default is [`Self::MAX_LENGTH_CONTINUATIONS`].
    pub length_continuations: u32,
    /// The session these turns belong to, as its id - carried on every `/completion` request as
    /// `X-Session-Id` and as the body's `prompt_cache_key`, for a router balancing a fleet of the
    /// same weights. Empty for an engine no session owns (a fit probe), which sends neither. Set by
    /// [`TurnEngine::with_session`], and again on every reseat, because the id is the session's and
    /// not the engine's.
    pub session: String,
    /// The turn id a `/retry` round reuses for the failed turn it continues; taken by the
    /// first round and absent for every other turn.
    pub reuse_turn_id: Option<String>,
    /// Set by a compaction's caller so a stop or `/restart` abandons the summary promptly.
    pub cancel: Option<http::Cancel>,
    /// Raised beside `cancel` when what cancelled a blocked prefill is a person's line and not a
    /// stop: the round then ends as [`PREFILL_STEERED`] rather than as an interrupt.
    pub cut_for_a_line: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
}

impl TurnEngine {
    /// Run `f` with the next turn's lead closing the reasoning block, and its request asking not
    /// to think: on both paths, since the lead is the local server's switch and `thinking` is the
    /// provider's. The summary turn is the one turn that is not work, and a thinking model drafts
    /// the record in its reasoning and then writes it out again.
    ///
    /// Scoped, so neither flag can outlive the turn - including when that turn fails.
    pub fn without_reasoning<T>(&mut self, f: impl FnOnce(&mut Self) -> T) -> T {
        self.without_reasoning_if(true, f)
    }

    /// [`TurnEngine::without_reasoning`] when `on`, and `f` as the engine stands otherwise.
    pub fn without_reasoning_if<T>(&mut self, on: bool, f: impl FnOnce(&mut Self) -> T) -> T {
        if !on {
            return f(self);
        }
        let was = (self.suppress_reasoning, self.thinking);
        self.suppress_reasoning = true;
        self.thinking = Some(false);
        let out = f(self);
        (self.suppress_reasoning, self.thinking) = was;
        out
    }

    /// The session these turns belong to: what a router keyed on the conversation reads. A reseat
    /// onto other weights moves the endpoint, not the conversation, so every engine built for a
    /// session is told its id again - see the field.
    pub fn with_session(mut self, session: impl Into<String>) -> Self {
        self.session = session.into();
        self
    }

    /// Whether this turn's caller asked it to stop.
    pub fn cancel_requested(&self) -> bool {
        self.cancel.as_ref().is_some_and(http::Cancel::is_cancelled)
    }

    /// How a cancelled read ends: a line's cut is a trip the caller asks again after, and anything
    /// else is the stop it always was.
    fn cancelled_as(&self) -> (AbortCause, Option<Trip>) {
        let line = self
            .cut_for_a_line
            .as_ref()
            .is_some_and(|f| f.load(std::sync::atomic::Ordering::SeqCst));
        if line {
            (
                AbortCause::Guard(PREFILL_STEERED.into()),
                Some(prefill_steered()),
            )
        } else {
            (AbortCause::Steering("cancelled".into()), None)
        }
    }

    /// Take the next round's turn id, or the one a `/retry` kept for the turn it continues.
    fn next_turn_id(&mut self, session: &mut Session) -> String {
        session.turn_seq += 1;
        self.reuse_turn_id
            .take()
            .unwrap_or_else(|| format!("{}#{}", session.transcript_id, session.turn_seq))
    }

    /// The DEFAULT bound on how many times a reply cut by `finish_reason=length` is asked for the
    /// rest of ITSELF, before the turn keeps what it has and says the answer is incomplete; a
    /// session sets its own bound in [`TurnEngine::length_continuations`].
    ///
    /// Two. Each asking multiplies the round's cap (see `Config::round_output_cap`), and a door
    /// that answers at its cap every time would never end the turn, so the bound is low.
    pub const MAX_LENGTH_CONTINUATIONS: u32 = 2;
}

/// Whether diagnostic-only verdicts are wanted this run: `LETIBOT_DEBUG=1`.
///
/// An env var, not a config field: it decides what is PRINTED, and is read once.
fn debug_warnings() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        matches!(
            std::env::var("LETIBOT_DEBUG").ok().as_deref(),
            Some("1") | Some("true")
        )
    })
}

impl TurnEngine {
    /// Resolve the dialect against the vocabulary and fail now if it does not fit.
    ///
    /// Seven arguments and no builder: every one is a fact the engine cannot invent.
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        vocab: Arc<Vocab>,
        renderer: Arc<dyn PromptRenderer>,
        parser: Arc<dyn Parser>,
        endpoint: Endpoint,
        caps: BackendCaps,
        model: impl Into<String>,
        sampling: Value,
    ) -> Result<Self, EngineError> {
        let spec = renderer.spec().clone();
        let control = resolve(&vocab, &spec.control_tokens).map_err(EngineError::Control)?;
        let stop_ids = resolve_stops(&vocab, &spec.stop_tokens).map_err(EngineError::Control)?;
        // A stop the vocabulary marks end-of-generation is one the *server* stops on;
        // enforcing it here too would close the socket a frame early and lose the
        // terminal frame's `timings`. A non-EOG stop is the half worth enforcing.
        let client_stop_ids = stop_ids
            .iter()
            .copied()
            .filter(|id| !vocab.is_eog(*id))
            .collect();
        Ok(TurnEngine {
            vocab,
            control,
            stop_ids,
            client_stop_ids,
            renderer,
            parser,
            spec,
            endpoint,
            caps,
            model: model.into(),
            sampling,
            salvage: SalvageBudget::default(),
            // Set by whoever knows the endpoint's `/props`; `None` means no images. See the field.
            media_marker: None,
            frame_capture: FrameCapture::default(),
            // Every turn reasons unless one asks not to; see `without_reasoning`.
            suppress_reasoning: false,
            thinking: None,
            turn_began_ms: None,
            // A talkative turn unless the door that opens it says otherwise; see the field.
            quiet_end: false,
            expect_an_answer: false,
            length_continuations: Self::MAX_LENGTH_CONTINUATIONS,
            // Nobody's session yet: see `with_session`, which every opener calls.
            session: String::new(),
            reuse_turn_id: None,
            cancel: None,
            cut_for_a_line: None,
        })
    }

    /// The vocabulary this engine tokenizes with - a GGUF's, or the byte one.
    ///
    /// Borrowed from the `Arc` the engine owns, so it can be replaced at runtime.
    pub fn vocab(&self) -> &Vocab {
        self.vocab.as_ref()
    }

    pub fn spec(&self) -> &DialectSpec {
        &self.spec
    }

    pub fn control(&self) -> &ControlMap {
        &self.control
    }

    pub fn stop_ids(&self) -> &[TokenId] {
        &self.stop_ids
    }

    /// The subset this engine halts on itself, because the server will not.
    pub fn client_stop_ids(&self) -> &[TokenId] {
        &self.client_stop_ids
    }

    /// The prompt as the text a server tokenizes itself, with `marker` where each image sits.
    ///
    /// Walked out of the ids about to be submitted, never re-rendered, so the two agree.
    /// `slots` is the transcript's pictures in the same order: a marker is placed only where
    /// there are bytes to put in it, and a picture with none leaves its sentence instead. A
    /// marker with no payload behind it is what a server answers `a media chunk to encode has no
    /// data` for, and the turn cannot be had back by asking again.
    fn prompt_as_text(
        &self,
        tokens: &[TokenId],
        marker: &str,
        slots: &[letibot_transcript::media::MediaSlot],
    ) -> Option<(String, usize)> {
        let decoder = self.decoder();
        let mut out = String::new();
        let mut run: Vec<TokenId> = Vec::new();
        let mut images = 0usize;
        // A picture the transcript holds but nothing here can read. Counted, because a prompt
        // that said so in text is a different prompt from the bare ids and must go as text.
        let mut missing = 0usize;
        let mut at = 0usize;
        let flush = |run: &mut Vec<TokenId>, out: &mut String| {
            if !run.is_empty() {
                out.push_str(&decoder.decode(run));
                run.clear();
            }
        };
        for &id in tokens {
            match decoder.control_role(id) {
                // One image is ONE marker: the server emits the three tokens itself once it has the
                // picture, so the opening role places the marker and the other two are swallowed.
                Some(ControlRole::ImageOpen) => {
                    flush(&mut run, &mut out);
                    match slots.get(at) {
                        // No slot for this marker is the renderer's own business, not the
                        // picture's: the count check below turns the whole turn back to ids.
                        Some(letibot_transcript::media::MediaSlot {
                            payload: None,
                            said,
                        }) => {
                            out.push_str(said);
                            missing += 1;
                        }
                        _ => {
                            out.push_str(marker);
                            images += 1;
                        }
                    }
                    at += 1;
                }
                Some(ControlRole::Image) | Some(ControlRole::ImageClose) => {
                    flush(&mut run, &mut out);
                }
                _ => run.push(id),
            }
        }
        flush(&mut run, &mut out);
        (images > 0 || missing > 0).then_some((out, images))
    }

    fn decoder(&self) -> VocabDecoder<'_> {
        VocabDecoder::new(&self.vocab, &self.control)
    }

    /// The literal a control id spells, so a live stream can cut it out of the text.
    ///
    /// By id through the dialect's own table, never by scanning the text for a boundary.
    fn control_literal(&self, id: TokenId) -> Option<&str> {
        self.spec
            .control_tokens
            .iter()
            .find(|c| self.control.id(&c.literal) == Some(id))
            .map(|c| c.literal.as_ref())
    }

    fn tokenize(&self, spans: &[RenderSpan]) -> Result<Vec<TokenId>, EngineError> {
        tokenize_spans(&self.vocab, &self.control, spans)
            .map_err(|e| EngineError::Tokenize(e.to_string()))
    }

    /// Open a session over a stable prefix.
    pub fn open(&self, transcript_id: &str, prefix: &StablePrefix) -> Result<Session, EngineError> {
        let spans = self.renderer.render(prefix, &[]);
        let tokens = self.tokenize(&spans)?;
        let ledger = TokenLedger::new(transcript_id, &tokens)
            .map_err(|e| EngineError::Ledger(e.to_string()))?;
        Ok(Session {
            transcript_id: transcript_id.to_string(),
            ledger,
            items: Vec::new(),
            late: Vec::new(),
            late_tokens: Vec::new(),
            witness: None,
            turn_seq: 0,
            render_state: (0, RenderState::default()),
        })
    }
}

/// One transcript, its token region, and what the last turn left for the next one
/// to check.
pub struct Session {
    pub transcript_id: String,
    pub ledger: TokenLedger,
    pub items: Vec<TranscriptItem>,
    /// Tier-3 session-volatile items, rendered after the shared prefix + tools and before the
    /// transcript. Not ledger rows: they stay outside the content-addressed stable prefix.
    late: Vec<TranscriptItem>,
    late_tokens: Vec<TokenId>,
    witness: Option<PrefixWitness>,
    turn_seq: u64,
    /// The renderer's boundary state at the end of `items`, with the item count it was taken at.
    /// A token from any other length is not trusted: a turn's rows are committed as streamed ids
    /// that no render produced, and a fold rolls items back, so a stale token would move a boundary.
    render_state: (usize, RenderState),
}

impl Session {
    /// Install the session-volatile (tier 3) items. They render after the shared prefix and its
    /// tool schemas, outside the ledger's prefix so two sessions with the same tiers 1 and 2
    /// still address one stable prefix.
    pub fn set_late(
        &mut self,
        engine: &TurnEngine,
        items: Vec<TranscriptItem>,
    ) -> Result<(), EngineError> {
        let spans = engine.renderer.render_incremental(&[], &items);
        self.late_tokens = engine.tokenize(&spans)?;
        self.late = items;
        self.render_state = (0, RenderState::default());
        Ok(())
    }

    /// The late items, as the model reads them after the shared prefix.
    pub fn late_items(&self) -> &[TranscriptItem] {
        &self.late
    }

    /// The late block's tokens, which sit between the shared prefix and the item rows.
    pub fn late_tokens(&self) -> &[TokenId] {
        &self.late_tokens
    }

    /// The full prompt length: shared prefix, late block and item rows together.
    pub fn prompt_len(&self) -> usize {
        self.ledger.len() + self.late_tokens.len()
    }

    /// The prefix as the model sees it: shared stable prefix plus the late block.
    pub fn prompt_prefix_len(&self) -> usize {
        self.ledger.prefix_len() as usize + self.late_tokens.len()
    }

    /// The ledger's tokens with the late block spliced in after the shared prefix.
    pub fn prompt_tokens(&self) -> Vec<TokenId> {
        let ledger = self.ledger.tokens();
        let prefix = self.ledger.prefix_len() as usize;
        let mut out = Vec::with_capacity(ledger.len() + self.late_tokens.len());
        out.extend_from_slice(&ledger[..prefix]);
        out.extend_from_slice(&self.late_tokens);
        out.extend_from_slice(&ledger[prefix..]);
        out
    }

    /// The history the renderer replays: late items first, then the transcript.
    fn render_history(&self, extra: &[TranscriptItem]) -> Vec<TranscriptItem> {
        let mut out = Vec::with_capacity(self.late.len() + self.items.len() + extra.len());
        out.extend_from_slice(&self.late);
        out.extend_from_slice(&self.items);
        out.extend_from_slice(extra);
        out
    }

    /// Seat a session over a ledger that was rebuilt from the store.
    ///
    /// `pub(crate)`: `restore_parts` is the only way in, and it verified the chain.
    pub(crate) fn from_restored(
        transcript_id: String,
        ledger: TokenLedger,
        items: Vec<TranscriptItem>,
    ) -> Session {
        let turn_seq = items.len() as u64;
        Session {
            transcript_id,
            ledger,
            items,
            late: Vec::new(),
            late_tokens: Vec::new(),
            witness: None,
            turn_seq,
            render_state: (0, RenderState::default()),
        }
    }

    /// Append items rendered from the transcript - user turns, tool results, steering.
    ///
    /// One ledger row per item, each rendered against the history as it stood before it.
    pub fn append_items(
        &mut self,
        engine: &TurnEngine,
        new_items: &[TranscriptItem],
        sink: &mut dyn EventSink,
    ) -> Result<(), EngineError> {
        self.append_items_reporting(engine, new_items, sink, &mut |_, _| {})
    }

    /// [`Session::append_items`], reporting `progress(done, total)` after each item. The batch is
    /// rendered in one pass and cut at the renderer's seams, so a dialect that merges a run of
    /// items into one message gets the merge while the ledger keeps one row per item.
    pub fn append_items_reporting(
        &mut self,
        engine: &TurnEngine,
        new_items: &[TranscriptItem],
        sink: &mut dyn EventSink,
        progress: &mut dyn FnMut(u64, u64),
    ) -> Result<(), EngineError> {
        let total = new_items.len() as u64;
        // The token is taken out and only put back when the whole batch lands. A partial append
        // would leave a state describing rows the transcript does not hold, and a length check
        // cannot see that when the item that failed was the batch's first.
        let history_len = self.late.len() + self.items.len();
        let mut state = if self.render_state.0 == history_len {
            std::mem::take(&mut self.render_state.1)
        } else {
            RenderState::default()
        };
        let history = self.render_history(&[]);
        let (spans, ends) = engine
            .renderer
            .render_incremental_from(&history, &mut state, new_items);
        if ends.len() != new_items.len() {
            // A renderer that answers the wrong number of seams cannot be trusted to have put the
            // items in the order it was handed, so the ledger would record the wrong text.
            return Err(EngineError::Ledger(format!(
                "the renderer answered {} seam(s) for {} item(s)",
                ends.len(),
                new_items.len()
            )));
        }
        let mut from = 0usize;
        for (done, item) in new_items.iter().enumerate() {
            let to = ends[done];
            let tokens = engine.tokenize(&spans[from..to])?;
            from = to;
            let item_id = format!("{}.{}", self.transcript_id, self.items.len());
            let row = self
                .ledger
                .append(&item_id, &tokens)
                .map_err(|e| EngineError::Ledger(e.to_string()))?;
            let kind = letibot_tokencore::store::item_kind(item);
            let head = head_hex(&row.h_k);
            let n = row.tok_len;
            self.items.push(item.clone());
            sink.emit(TurnEvent::TranscriptAppended {
                item_id,
                kind,
                ledger_head: head,
                tokens: n,
                item: Box::new(item.clone()),
            });
            progress(done as u64 + 1, total);
        }
        self.render_state = (self.late.len() + self.items.len(), state);
        Ok(())
    }

    pub fn ledger_head(&self) -> String {
        head_hex(&self.ledger.head())
    }

    /// What the last turn recorded for the prefix check. `None` before the first.
    pub fn witness(&self) -> Option<&PrefixWitness> {
        self.witness.as_ref()
    }

    /// Put the witness back where a turn's rows are taken back: it describes a prompt and a
    /// generation the ledger no longer holds, and the next turn reads that as a divergence.
    pub fn restore_witness(&mut self, witness: Option<PrefixWitness>) {
        self.witness = witness;
    }
}

impl TurnEngine {
    /// Run one turn with no steering source.
    pub fn run_turn(
        &mut self,
        session: &mut Session,
        sink: &mut dyn EventSink,
    ) -> Result<TurnOk, TurnFailure> {
        self.run_turn_steered(session, sink, &mut NoSteering)
    }

    /// Run one turn, injecting steering at the step boundary.
    pub fn run_turn_steered(
        &mut self,
        session: &mut Session,
        sink: &mut dyn EventSink,
        steering: &mut dyn SteeringSource,
    ) -> Result<TurnOk, TurnFailure> {
        self.run_turn_steered_with_tail(session, sink, steering, &[])
    }

    /// The same round, with items the request carries and the log does not.
    ///
    /// `tail` is committed nowhere: a row cannot be un-said, an assembly can be recomposed.
    pub fn run_turn_steered_with_tail(
        &mut self,
        session: &mut Session,
        sink: &mut dyn EventSink,
        steering: &mut dyn SteeringSource,
        tail: &[TranscriptItem],
    ) -> Result<TurnOk, TurnFailure> {
        // The byte vocabulary's ids mean nothing to a llama-server, and this path sends
        // token ids as numbers - so a session on it is refused here, before anything is
        // sent.
        if self.vocab.is_bytes() {
            return Err(TurnFailure::Engine(EngineError::Tokenize(
                "this session has no model vocabulary (it was opened for a cloud provider, \
                 whose turns need none), and a local llama-server reads token ids: start a \
                 daemon with --vocab <the served model's GGUF> to run on a local model"
                    .into(),
            )));
        }
        let turn_id = self.next_turn_id(session);
        if self.cancel_requested() {
            return Err(TurnFailure::Cancelled);
        }
        let started = Instant::now();

        sink.emit(TurnEvent::TurnStarted {
            turn_id: turn_id.clone(),
            model: self.model.clone(),
            ledger_head: session.ledger_head(),
            // The engine sees ONE round, so it cannot know when the turn began; the emitter
            // stamps it. See `began_ms`. (`None` here is the honest answer from a caller that
            // has nothing to stamp with - a test, or a round with no prompt above it.)
            began_ms: self.turn_began_ms,
        });

        // Shared with the stream loop: a non-urgent message that arrives mid-turn is
        // absorbed there and injected here. Two `Pending`s would mean the correction is
        // silently dropped.
        let mut pending = Pending::new();
        // Take the operator's words before spending a prompt, not after: anything
        // waiting when a generation begins goes in FIRST, so the model reads it in this
        // prompt. An urgent message is held for the stream loop's first poll.
        steering.at_a_step_boundary();
        if let Some(u) = pending.absorb(steering) {
            pending.hold_urgent(u);
        }
        let steering_before = pending.take_items();
        if !steering_before.is_empty() {
            session.append_items(self, &steering_before, sink)?;
        }
        // Which lead this turn gets; only the summary gets the other one. A summary runs
        // when the window is nearly full, and a lead that opens `<think>` spends what is
        // left before it writes a word.
        let lead = self.tokenize(
            &if self.suppress_reasoning || self.thinking == Some(false) {
                self.renderer.generation_prompt_closing_reasoning()
            } else {
                self.renderer.generation_prompt()
            },
        )?;
        let mut prompt = session.prompt_tokens();
        // The round's tail, rendered by the transcript's renderer and appended after everything the
        // ledger holds. The token is COPIED, not moved: nothing of the tail is written, so the state
        // the transcript stands at must not move with it - and without it every round replays all.
        if !tail.is_empty() {
            let history_len = session.late.len() + session.items.len();
            let mut state = if session.render_state.0 == history_len {
                session.render_state.1.clone()
            } else {
                RenderState::default()
            };
            let history = session.render_history(&[]);
            let (spans, _) = self
                .renderer
                .render_incremental_from(&history, &mut state, tail);
            prompt.extend_from_slice(&self.tokenize(&spans)?);
        }
        prompt.extend_from_slice(&lead);
        let prompt_tokens = prompt.len() as u64;

        // Which channel the model starts on, read off the dialect's own generation prompt -
        // the tokens about to be submitted - not assumed. Seeding it from a *generated*
        // `ThinkOpen` told every head that reasoning was assistant text.
        let opens_in_reasoning = items::lead_opens_reasoning(&lead, &self.decoder());
        // The same prompt as TEXT, when it carries a picture. Built from the ids about to be
        // submitted, so the two cannot describe different prompts; media is taken in item
        // order, which is the order the markers appear. A picture with no readable bytes is not
        // sent: the sentence goes where its marker would have been.
        let multimodal = self.media_marker.as_deref().and_then(|marker| {
            let slots = letibot_transcript::media::media_slots(&session.items);
            let (string, images) = self.prompt_as_text(&prompt, marker, &slots)?;
            let media: Vec<String> = slots.iter().filter_map(|s| s.payload.clone()).collect();
            if images != media.len() {
                // Fail safe, and loudly: a mismatch means the renderer placed a different
                // number of images than the transcript holds, which would substitute a
                // picture into the wrong place. The ids path is taken instead.
                eprintln!(
                    "turn: {images} image marker(s) against {} attachment(s) — sending no images \
                     rather than the wrong ones",
                    media.len()
                );
                return None;
            }
            // And the row is told the bytes went out: a picture the daemon dropped and one
            // the model ignored read identically on a transcript that does not say which,
            // and only one of those is the operator's to fix. So a picture that could not be
            // read stays marked undelivered: it is the dropped one, and it is still missing.
            letibot_transcript::media::mark_delivered(&mut session.items);
            Some((string, media))
        });
        let (outcome, guard_trip) = match self.stream_turn(
            &turn_id,
            prompt.clone(),
            multimodal,
            opens_in_reasoning,
            sink,
            steering,
            &mut pending,
        ) {
            Ok(x) => x,
            Err(e) => {
                // A failed turn commits nothing; the operator's words are
                // input, not output, and `absorb` already took them out of the source,
                // so they go back rather than being appended.
                pending.give_back(steering);
                return Err(e);
            }
        };
        let wall_ms = started.elapsed().as_millis() as u64;

        if let Some(trip) = guard_trip {
            // A line that cut the prefill interrupts nothing: the caller asks again in this turn.
            if trip.code != PREFILL_STEERED {
                sink.emit(TurnEvent::Warning {
                    code: trip.code,
                    detail: trip.detail.clone(),
                });
                sink.emit(TurnEvent::TurnInterrupted {
                    turn_id: turn_id.clone(),
                    reason: trip.code.to_string(),
                    // Nothing was committed: the generation-prompt tail was never part
                    // of the region, so the transcript is exactly where it was.
                    partial_kept: false,
                });
            }
            sink.emit(TurnEvent::TurnFinished {
                turn_id: turn_id.clone(),
                finish_reason: FinishReason::Aborted,
                proposed_calls: false,
                metrics: Box::new(
                    self.metrics_for(
                        &turn_id,
                        session,
                        &outcome,
                        prompt_tokens,
                        wall_ms,
                        FinishReason::Aborted,
                        PrefixCheck::Skipped {
                            reason: "SKIPPED I1: the turn was aborted by a guard, so no items \
                                 were committed and there is no new prefix to check. This \
                                 did not run and it is not a pass."
                                .into(),
                        },
                    ),
                ),
            });
            // A failed turn commits nothing; the operator's words are input,
            // not output, and `absorb` already took them out of the source, so they go
            // back rather than being appended.
            pending.give_back(steering);
            return Err(TurnFailure::Guard { turn_id, trip });
        }

        let decoder = self.decoder();
        let reasoning_field = match self.spec.reasoning_field {
            ReasoningField::ReasoningContent => {
                letibot_transcript::ReasoningField::ReasoningContent
            }
            ReasoningField::Inline => letibot_transcript::ReasoningField::Inline,
        };
        let mut produced = items::produce(
            &lead,
            &outcome.ids,
            &self.stop_ids,
            self.parser.as_ref(),
            &decoder,
            reasoning_field,
        );
        if let Err(gap) = items::rows_cover_every_token(&produced) {
            // Not recoverable by guessing: a token with no row is a token the next
            // prompt will re-send, and the cache diverges on it.
            sink.emit(TurnEvent::Warning {
                code: "row_coverage_gap",
                detail: gap.clone(),
            });
            // A failed turn commits nothing; the operator's words are input,
            // not output, and `absorb` already took them out of the source, so they go
            // back rather than being appended.
            pending.give_back(steering);
            return Err(TurnFailure::Stream(StreamError::Protocol(format!(
                "the turn's tokens do not tile its items: {gap}"
            ))));
        }

        let calls = produced.tool_calls();
        for call in &calls {
            sink.emit(TurnEvent::ToolCallProposed {
                turn_id: turn_id.clone(),
                call_id: call.id.clone(),
                name: call.name.clone(),
                args_digest: args_digest(&call.arguments),
                // The digest is a correlation key, useless on a screen; these are what a
                // person reads while the call runs. They go no further than the in-process
                // sink, which cuts them to a bounded label.
                arguments: call.arguments.clone(),
            });
        }

        let hit_length = outcome.final_chunk.finish_reason == FinishReason::Length;
        let verdict = length::classify(
            hit_length,
            TurnShape {
                visible_text: &produced.visible_text,
                reasoning_text: &produced.reasoning_text,
                tool_calls: &calls,
            },
        );

        if !verdict.may_record_as_success() {
            // Nothing is committed. This is a failed turn,
            // and the region must not carry a turn that failed.
            let metrics = self.metrics_for(
                &turn_id,
                session,
                &outcome,
                prompt_tokens,
                wall_ms,
                outcome.final_chunk.finish_reason,
                PrefixCheck::Skipped {
                    reason: "SKIPPED I1: the turn failed under §5.7 and committed no items, \
                             so there is no new prefix to check. This did not run and it is \
                             not a pass."
                        .into(),
                },
            );
            sink.emit(TurnEvent::TurnFinished {
                turn_id: turn_id.clone(),
                finish_reason: outcome.final_chunk.finish_reason,
                proposed_calls: false,
                metrics: Box::new(metrics.clone()),
            });
            // A failed turn commits nothing; the operator's words are input, not
            // output, and `absorb` already took them out of the source, so they go back. One
            // call here covers every exit of the match below.
            pending.give_back(steering);
            return Err(match verdict {
                LengthVerdict::HardFail(reason) => {
                    sink.emit(TurnEvent::Warning {
                        code: "length_empty_turn",
                        detail: format!(
                            "finish_reason=length with {} — the turn produced nothing \
                             recordable and is failed, not shortened",
                            reason.as_str()
                        ),
                    });
                    if !self.salvage.salvaged() {
                        return Err(TurnFailure::SalvageExhausted {
                            turn_id,
                            streak: self.salvage.streak(),
                        });
                    }
                    TurnFailure::EmptyLength {
                        turn_id,
                        reason,
                        metrics: Box::new(metrics),
                    }
                }
                LengthVerdict::ToolCallsTruncated { truncated } => {
                    let notices = calls
                        .iter()
                        .map(|c| length::batch_failed_notice(&c.name))
                        .collect();
                    sink.emit(TurnEvent::Warning {
                        code: "length_batch_refused",
                        detail: format!(
                            "{} truncated argument(s); none of the {} call(s) were executed",
                            truncated.len(),
                            calls.len()
                        ),
                    });
                    if !self.salvage.salvaged() {
                        return Err(TurnFailure::SalvageExhausted {
                            turn_id,
                            streak: self.salvage.streak(),
                        });
                    }
                    TurnFailure::BatchTruncated {
                        turn_id,
                        truncated,
                        notices,
                        metrics: Box::new(metrics),
                    }
                }
                other => unreachable!("{other:?} may be recorded as a success"),
            });
        }

        // Turn-boundary check. The length gate only speaks on `finish_reason == length`;
        // on a normal `stop` nothing else looks, so an unterminated reasoning block would
        // commit as an ordinary empty turn. The fallback item does not count as content.
        let has_content =
            !produced.visible_text.trim().is_empty() || !produced.tool_calls().is_empty();
        if outcome.aborted.is_none() && produced.ended_in_reasoning && !has_content {
            let metrics = self.metrics_for(
                &turn_id,
                session,
                &outcome,
                prompt_tokens,
                wall_ms,
                outcome.final_chunk.finish_reason,
                PrefixCheck::Skipped {
                    reason: "SKIPPED I1: the turn ended inside a reasoning block with no \
                             assistant content and committed no items, so there is no new \
                             prefix to check. This did not run and it is not a pass."
                        .into(),
                },
            );
            sink.emit(TurnEvent::Warning {
                code: "ended_in_reasoning",
                detail: format!(
                    "the turn stopped with the reasoning block still open and {} chars \
                     of unterminated reasoning but no visible text and no tool call; \
                     failed as UnfinishedReasoning, not recorded as success",
                    produced.reasoning_text.len()
                ),
            });
            sink.emit(TurnEvent::TurnFinished {
                turn_id: turn_id.clone(),
                finish_reason: outcome.final_chunk.finish_reason,
                proposed_calls: false,
                metrics: Box::new(metrics.clone()),
            });
            // A failed turn commits nothing; the operator's words are input,
            // not output, and `absorb` already took them out of the source, so they go
            // back rather than being appended. One call here covers both exits below.
            pending.give_back(steering);
            if !self.salvage.salvaged() {
                return Err(TurnFailure::SalvageExhausted {
                    turn_id,
                    streak: self.salvage.streak(),
                });
            }
            return Err(TurnFailure::UnfinishedReasoning {
                turn_id,
                metrics: Box::new(metrics),
            });
        }
        self.salvage.cleared();

        // The escape hatch fired: generation stopped at the next token and the partial
        // output was kept, announced as an interruption. A bad frame arrives through the same door:
        // the ids before the bad frame were checked, so the head is kept and the seam marked.
        let interrupt_reason = match &outcome.aborted {
            Some(AbortCause::Steering(_)) => Some("steering_urgent".to_string()),
            // Two faults, one prefix: `frame_mismatch` stays the prefix so a grep sees one
            // kind of event, and the clause after it says which of the two, because the first
            // thing to check differs.
            Some(AbortCause::FrameMismatch {
                n_decoded,
                previous,
                ids,
                reading,
            }) => Some(match reading {
                // The word `withheld` is load-bearing: it is the reading's name, it is
                // what an operator greps a session log for, and the other arm deliberately
                // does NOT contain it - so a hit is the UTF-8 gate and nothing else.
                crate::stream::Mismatch::Withheld => format!(
                    "frame_mismatch: the server withheld {} of the {} token(s) it counted \
                     (tokens_predicted {previous} -> {n_decoded}, {ids} id(s) sent) — the \
                     shape of a token whose bytes end mid-character, which is llama.cpp \
                     before `d10f94713` (branch `leti`). Check the server's build; the \
                     frames are in the capture below.",
                    n_decoded - previous - *ids as u64,
                    n_decoded - previous
                ),
                crate::stream::Mismatch::OverSent => format!(
                    "frame_mismatch: the server sent {ids} id(s) for {} counted \
                     (tokens_predicted {previous} -> {n_decoded}) — MORE than it counted, \
                     which suppression cannot explain (it only ever removes ids), so this is \
                     not the UTF-8 gate. Read the frames in the capture below.",
                    n_decoded - previous
                ),
            }),
            _ => None,
        };
        // The same two ways `TurnOk::truncated` counts - the kept text and
        // the kept partial. Stamped onto the rows before they are committed so
        // the transcript and the turn record answer the question identically.
        produced.mark_truncated(
            interrupt_reason.is_some() || matches!(verdict, LengthVerdict::TruncatedText),
        );

        // Commit. The rows are cut out of the id array the server streamed; nothing is
        // re-rendered and nothing re-tokenized - with one exception, below, the only place
        // where the ledger stops being byte-identical to what the model produced.
        let mut appended = Vec::new();
        for (n, produced_item) in produced.items.iter().enumerate() {
            let item_id = format!("{turn_id}.{n}");

            // An abandoned thought is committed as the sentence that replaces it, not as
            // the thought: the next turn's prompt is the ledger, and replaying an abandoned
            // loop makes the model resume it. `item_json` keeps the whole text.
            let elided;
            let ids: &[TokenId] = if matches!(
                &produced_item.item,
                TranscriptItem::Reasoning {
                    truncated: true,
                    ..
                }
            ) {
                // Rendered against the history as it stands before this item,
                // which is `render_incremental`'s contract and the same one
                // `Session::append_items` renders under.
                let history = session.render_history(&[]);
                let spans = self
                    .renderer
                    .render_incremental(&history, std::slice::from_ref(&produced_item.item));
                elided = match self.tokenize(&spans) {
                    Ok(x) => x,
                    Err(e) => {
                        // A failed turn commits nothing; the operator's words
                        // are input, not output, and `absorb` already took them out of
                        // the source, so they go back rather than being appended.
                        pending.give_back(steering);
                        return Err(e.into());
                    }
                };
                &elided
            } else {
                &produced.tokens[produced_item.range.clone()]
            };
            let row = match session
                .ledger
                .append(&item_id, ids)
                .map_err(|e| TurnFailure::Engine(EngineError::Ledger(e.to_string())))
            {
                Ok(x) => x,
                Err(e) => {
                    // The operator's words are input, not output, and `absorb` already
                    // took them out of the source; this exit commits no steering, so
                    // they go back rather than being appended.
                    pending.give_back(steering);
                    return Err(e);
                }
            };
            let head = head_hex(&row.h_k);
            let tokens = row.tok_len;
            let kind = letibot_tokencore::store::item_kind(&produced_item.item);
            session.items.push(produced_item.item.clone());
            appended.push(produced_item.item.clone());
            sink.emit(TurnEvent::TranscriptAppended {
                item_id,
                kind,
                ledger_head: head,
                tokens,
                item: Box::new(produced_item.item.clone()),
            });
        }

        // Post-flight, against the turn that came before this one. The check is
        // over the submitted prompt, which is the thing the invariant is about,
        // rather than over the region it was built from.
        let check = prefix::check(
            &self.caps,
            session.witness.as_ref(),
            &prompt,
            outcome.final_chunk.timings.cache_n,
        );
        if let Some((code, detail)) = check.warning() {
            // A verdict the operator cannot act on goes to the debug channel, not their
            // screen. The measurement still happens; what changes is whether a line nobody
            // can act on competes for attention with our own defects.
            if !check.diagnostic_only() || debug_warnings() {
                sink.emit(TurnEvent::Warning { code, detail });
            }
        }
        // Independently, the chain must still agree with the tokens.
        // Cheap next to a prefill, and it is what turns "append-only by
        // construction" back into a measurement.
        if let Err(e) = session.ledger.verify_chain() {
            sink.emit(TurnEvent::Warning {
                code: "ledger_chain_mismatch",
                detail: e.to_string(),
            });
        }

        // Over the ledger the turn committed, which is what the next prompt begins with: the tail
        // rides on this round and is committed nowhere, so hashing the prompt makes every round that
        // carries one end the NEXT turn as a divergence.
        let covered = session.prompt_tokens();
        session.witness = Some(PrefixWitness::record_committed(
            prompt_tokens,
            (produced.tokens.len() - lead.len()) as u64,
            &covered,
        ));

        let metrics = self.metrics_for(
            &turn_id,
            session,
            &outcome,
            prompt_tokens,
            wall_ms,
            outcome.final_chunk.finish_reason,
            check,
        );

        let interrupted = interrupt_reason.is_some();
        if let Some(reason) = interrupt_reason {
            sink.emit(TurnEvent::TurnInterrupted {
                turn_id: turn_id.clone(),
                reason,
                partial_kept: !appended.is_empty(),
            });
        }

        sink.emit(TurnEvent::TurnFinished {
            turn_id: turn_id.clone(),
            finish_reason: outcome.final_chunk.finish_reason,
            proposed_calls: !calls.is_empty(),
            metrics: Box::new(metrics.clone()),
        });

        // The step boundary: the generation is complete, so anything that arrived
        // during it goes in now as a plain user append. An urgent returned by `absorb`
        // is held for the next poll, never dropped - dropping it is silence.
        steering.at_a_step_boundary();
        if let Some(u) = pending.absorb(steering) {
            pending.hold_urgent(u);
        }
        // The drain is what makes handing back at the failure sites safe: `take_items`
        // empties `queued`, so the operator's words are in `steering_items`, not `pending`.
        let steering_items = pending.take_items();
        if !steering_items.is_empty() {
            // The operator's words are already out of `pending` (in `steering_items`),
            // so only a held urgent could still be lost here; give it back rather
            // than dropping it.
            if let Err(e) = session.append_items(self, &steering_items, sink) {
                pending.give_back(steering);
                return Err(e.into());
            }
        }
        // On success too: the `absorb` above may have taken an urgent and held it, and
        // `pending` does not outlive the return. Back to the source it goes, where the next
        // round's greedy poll finds it.
        pending.give_back(steering);

        Ok(TurnOk::new(
            turn_id,
            appended,
            metrics,
            verdict,
            interrupted,
            steering_items,
            steering_before,
        ))
    }

    /// A turn over a `messages` backend - a cloud provider - instead of the local
    /// `/completion`. The event stream, the verdicts, steering and the ledger are the
    /// same; the prompt that reached the model was messages, and the cache is coarse.
    #[allow(clippy::too_many_arguments)] // a turn's own facts: session, sink, steering and backend are one argument each
    pub fn run_turn_messages(
        &mut self,
        session: &mut Session,
        sink: &mut dyn EventSink,
        steering: &mut dyn SteeringSource,
        backend: &dyn letibot_backend::MessagesBackend,
        system: &str,
        tools_json: &[String],
        max_output_tokens: Option<u32>,
    ) -> Result<TurnOk, TurnFailure> {
        self.run_turn_messages_with_tail(
            session,
            sink,
            steering,
            backend,
            system,
            tools_json,
            &[],
            max_output_tokens,
        )
    }

    /// The same round on a provider, with items the request carries and the log
    /// does not - see [`TurnEngine::run_turn_steered_with_tail`], which is the
    /// same argument on the local path and the place it is written down.
    ///
    /// Two answers that are not answers are asked for again here rather than ended on, when the
    /// turn was told it owes one ([`TurnEngine::expect_an_answer`]):
    ///
    /// * `finish_reason=length` with real text in it is a CUT. The partial is kept (marked
    ///   truncated) and the round is sent again, bounded at [`TurnEngine::length_continuations`];
    ///   past that the turn keeps what it has and says it is incomplete, never silently.
    /// * `finish_reason=stop` with empty `content` and no call is retried ONCE, with one line
    ///   appended first: the harness's own "your reply said nothing; continue". A byte-identical
    ///   retry gets the same empty answer, hence the line. Retried and empty again, the turn ends
    ///   on it and says so, naming the reply and the door that gave it.
    ///
    /// Each asking is a round of its own: its `TurnStarted`, its stream, its `TurnFinished`, as a
    /// head already sees for the second round of a tool loop.
    #[allow(clippy::too_many_arguments)]
    pub fn run_turn_messages_with_tail(
        &mut self,
        session: &mut Session,
        sink: &mut dyn EventSink,
        steering: &mut dyn SteeringSource,
        backend: &dyn letibot_backend::MessagesBackend,
        system: &str,
        tools_json: &[String],
        tail: &[TranscriptItem],
        max_output_tokens: Option<u32>,
    ) -> Result<TurnOk, TurnFailure> {
        let mut cuts = 0u32;
        let mut empty_asked_again = false;
        let door = format!("{}/{}", backend.name(), backend.model());
        loop {
            let outcome = self.provider_round(
                session,
                sink,
                steering,
                backend,
                system,
                tools_json,
                tail,
                max_output_tokens,
                self.expect_an_answer && !empty_asked_again,
            )?;
            let ok = match outcome {
                RoundOutcome::SaidNothing => {
                    // Reached at most once per turn: this flag is what tells the next round not to
                    // report `SaidNothing` at all, so one empty answer buys one nudge and one more
                    // ask, never a loop.
                    empty_asked_again = true;
                    sink.emit(TurnEvent::Warning {
                        code: "empty_reply_reasked",
                        detail: format!(
                            "{door} answered with nothing in it (no content, no tool call); the \
                             round is asked again with a line saying so",
                        ),
                    });
                    // The line is a ROW, not a tail: it is an event the model is sent, and the
                    // record keeps one row per event. Appended after the empty round's
                    // `TurnFinished`, so a head sees the deltas settle, then the notice, then the
                    // round that answers - the order a harness notice and `RoundEnd::Again` already
                    // make for a salvaged batch.
                    if let Err(e) = session.append_items(self, &[continuation_nudge()], sink) {
                        return Err(e.into());
                    }
                    continue;
                }
                RoundOutcome::Answer(ok) => *ok,
            };
            if !self.expect_an_answer {
                return Ok(ok);
            }
            if matches!(ok.verdict, LengthVerdict::TruncatedText) {
                if cuts < self.length_continuations {
                    cuts += 1;
                    // Said on the way round, so a continuation is never silent: the answer keeps
                    // going, and the person watching learns that the door cut it and that this
                    // turn is being continued rather than restarted.
                    sink.emit(TurnEvent::Warning {
                        code: "length_cut_continued",
                        detail: format!(
                            "the door cut the reply at its cap; asking it for the rest of itself \
                             ({cuts} of {}){}",
                            self.length_continuations,
                            match max_output_tokens {
                                Some(n) => format!(", at {n} tokens a round"),
                                None => String::new(),
                            }
                        ),
                    });
                    continue;
                }
                // With the bound at zero the turn never asked at all, and a line that counts the
                // askings as zero teaches the wrong thing: it names the key that did it.
                let asked = if cuts == 0 {
                    "never asked for its rest (length_continuations = 0)".to_string()
                } else {
                    format!("asked for its rest {cuts} time(s)")
                };
                sink.emit(TurnEvent::Warning {
                    code: "length_cut_unfinished",
                    detail: format!(
                        "the reply was cut at the door's cap, {asked}, and the rest never came; \
                         what was written is kept and the answer is INCOMPLETE{}",
                        match max_output_tokens {
                            Some(n) => format!(" (the request asked for {n} tokens)"),
                            None => String::new(),
                        }
                    ),
                });
            }
            if empty_asked_again && !round_said_something(&ok) {
                sink.emit(TurnEvent::Warning {
                    code: "empty_reply_kept",
                    detail: format!(
                        "{door} answered a second time with nothing in it (no content, no tool \
                         call), even after the nudge; the turn ends on that empty reply"
                    ),
                });
            }
            return Ok(ok);
        }
    }

    /// One round against a `messages` backend: the request, the stream, the verdict, the rows.
    /// [`TurnEngine::run_turn_messages_with_tail`] is the loop over it.
    ///
    /// `retry_empty` is the round's own instruction about one answer: a `finish_reason=stop` whose
    /// `content` says nothing and which proposes no call is NOT written down - the round reports
    /// [`RoundOutcome::SaidNothing`] instead, having appended nothing, so the request the caller
    /// sends again is byte-identical to the one just sent. The turn is still ended, because the
    /// deltas already streamed to heads have to be answered by something.
    #[allow(clippy::too_many_arguments)]
    fn provider_round(
        &mut self,
        session: &mut Session,
        sink: &mut dyn EventSink,
        steering: &mut dyn SteeringSource,
        backend: &dyn letibot_backend::MessagesBackend,
        system: &str,
        tools_json: &[String],
        tail: &[TranscriptItem],
        max_output_tokens: Option<u32>,
        retry_empty: bool,
    ) -> Result<RoundOutcome, TurnFailure> {
        use letibot_backend::{BackendError, Delta, Finish, StreamFlow, TurnRequest};

        let turn_id = self.next_turn_id(session);
        if self.cancel_requested() {
            return Err(TurnFailure::Cancelled);
        }
        let started = Instant::now();
        let model = format!("{}/{}", backend.name(), backend.model());
        sink.emit(TurnEvent::TurnStarted {
            turn_id: turn_id.clone(),
            model: model.clone(),
            ledger_head: session.ledger_head(),
            began_ms: self.turn_began_ms,
        });

        let mut pending = Pending::new();
        // Greedy, for the same reason as the local path: whatever was typed while the last
        // tool ran is in THIS request. An urgent `absorb` returns is held for the stream
        // loop's first poll, never dropped.
        steering.at_a_step_boundary();
        if let Some(u) = pending.absorb(steering) {
            pending.hold_urgent(u);
        }
        let steering_before = pending.take_items();
        if !steering_before.is_empty() {
            session.append_items(self, &steering_before, sink)?;
        }
        // A picture the row names by blob id goes out as bytes; the row itself stays a reference.
        let items = letibot_transcript::blob::hydrated(&session.items);
        let tail = letibot_transcript::blob::hydrated(tail);
        let req = TurnRequest {
            system,
            tools_json,
            items: &items,
            tail: &tail,
            max_output_tokens,
            thinking: self.thinking,
            json: false,
        };
        let mut urgent: Option<String> = None;
        // The first-token clock: the first delta of any kind, against the turn's start.
        let mut first_byte_ms: Option<u64> = None;
        // Generated tokens so far: reasoning and content deltas counted together, or the
        // provider's own `completion_tokens` when a usage chunk reports it.
        let mut generated_tokens: u64 = 0;
        // A provider stream has no token ids for `GuardSet`, so its loops are caught as text.
        let mut text_guard = TextRepeat::new("text");
        let mut reasoning_guard = TextRepeat::new("reasoning");
        let mut call_guard = TextRepeat::for_calls();
        let mut guard_trip: Option<Trip> = None;
        // Whether the round has produced anything, and whether a person's line cut it before it had.
        // An empty delta is a server opening its stream, not output.
        let mut produced = false;
        let mut steered = false;
        let cancel = self.cancel.clone();
        let mut on_delta = |d: &Delta| -> StreamFlow {
            if cancel.as_ref().is_some_and(http::Cancel::is_cancelled) {
                urgent = Some("the compaction was cancelled".into());
                return StreamFlow::Stop;
            }
            // A silent beat: nothing to show, but the escape hatch is still checked, so an urgent
            // message stops a round whose server has said nothing yet.
            if matches!(d, Delta::Idle) {
                if let Some(u) = pending.absorb(steering) {
                    urgent = Some(u.text);
                    return StreamFlow::Stop;
                }
                if !produced && pending.cuts_a_prefill(steering) {
                    steered = true;
                    return StreamFlow::Stop;
                }
                return StreamFlow::Continue;
            }
            // A server we run reports the prompt it is processing on the stream (`return_progress`).
            // It is the prefill bar and nothing else: not the round speaking, so neither the
            // first-token clock nor a text loop has anything to say about it.
            if let Delta::Progress {
                total,
                cache,
                processed,
            } = d
            {
                sink.emit(TurnEvent::PromptProgress {
                    turn_id: turn_id.clone(),
                    progress: crate::completion::PromptProgress {
                        total: *total,
                        cache: *cache,
                        processed: *processed,
                        time_ms: started.elapsed().as_millis() as u64,
                    },
                });
                if let Some(u) = pending.absorb(steering) {
                    urgent = Some(u.text);
                    return StreamFlow::Stop;
                }
                if !produced && pending.cuts_a_prefill(steering) {
                    steered = true;
                    return StreamFlow::Stop;
                }
                return StreamFlow::Continue;
            }
            if first_byte_ms.is_none() {
                first_byte_ms = Some(started.elapsed().as_millis() as u64);
            }
            produced |= match d {
                Delta::Text(t) | Delta::Reasoning(t) => !t.is_empty(),
                Delta::ToolCall { .. } => true,
                _ => false,
            };
            let tripped = match d {
                Delta::Text(t) => {
                    sink.emit(TurnEvent::Delta {
                        turn_id: turn_id.clone(),
                        target: DeltaTarget::Text,
                        text: t.clone(),
                    });
                    if !t.is_empty() {
                        generated_tokens += 1;
                        sink.emit(TurnEvent::TokensGenerated {
                            turn_id: turn_id.clone(),
                            tokens: generated_tokens,
                        });
                    }
                    text_guard.observe(t)
                }
                Delta::Reasoning(t) => {
                    sink.emit(TurnEvent::Delta {
                        turn_id: turn_id.clone(),
                        target: DeltaTarget::Reasoning,
                        text: t.clone(),
                    });
                    if !t.is_empty() {
                        generated_tokens += 1;
                        sink.emit(TurnEvent::TokensGenerated {
                            turn_id: turn_id.clone(),
                            tokens: generated_tokens,
                        });
                    }
                    reasoning_guard.observe(t)
                }
                // Said on the call channel, so a head can show a call being written rather than a
                // silent round, and guarded, because a model can loop inside a call's JSON too.
                Delta::ToolCall { arguments, .. } => {
                    sink.emit(TurnEvent::Delta {
                        turn_id: turn_id.clone(),
                        target: DeltaTarget::ToolCall,
                        text: arguments.clone(),
                    });
                    call_guard.observe(arguments)
                }
                Delta::Usage { generated } => {
                    if *generated > generated_tokens {
                        generated_tokens = *generated;
                        sink.emit(TurnEvent::TokensGenerated {
                            turn_id: turn_id.clone(),
                            tokens: generated_tokens,
                        });
                    }
                    None
                }
                Delta::Progress { .. } | Delta::Idle => None,
            };
            if let Some(t) = tripped {
                guard_trip = Some(t);
                return StreamFlow::Stop;
            }
            // The escape hatch, checked once per delta: an urgent message
            // closes the connection; the rest queue for the boundary.
            if let Some(u) = pending.absorb(steering) {
                urgent = Some(u.text);
                return StreamFlow::Stop;
            }
            StreamFlow::Continue
        };
        let failed = backend.complete(&req, &mut on_delta);
        // Not an interrupt: the turn goes on, so the attempt ends as a retried one does and the
        // line goes back to the source for the next attempt's first poll.
        if steered {
            pending.give_back(steering);
            self.end_a_failed_attempt(
                sink,
                &turn_id,
                &model,
                session,
                started.elapsed().as_millis() as u64,
                backend,
            );
            return Err(TurnFailure::Guard {
                turn_id,
                trip: prefill_steered(),
            });
        }
        // Whatever the stream returned after the stop, the round ends the way a local guard
        // trip ends it: a named warning, an interrupt, nothing committed.
        if let Some(trip) = guard_trip {
            sink.emit(TurnEvent::Warning {
                code: trip.code,
                detail: trip.detail.clone(),
            });
            sink.emit(TurnEvent::TurnInterrupted {
                turn_id: turn_id.clone(),
                reason: trip.code.to_string(),
                partial_kept: false,
            });
            let mut metrics = self.messages_metrics(
                &turn_id,
                &model,
                session,
                failed.as_ref().ok(),
                started.elapsed().as_millis() as u64,
                FinishReason::Aborted,
                backend,
            );
            metrics.first_byte_ms = first_byte_ms;
            sink.emit(TurnEvent::TurnFinished {
                turn_id: turn_id.clone(),
                finish_reason: FinishReason::Aborted,
                proposed_calls: false,
                metrics: Box::new(metrics),
            });
            pending.give_back(steering);
            return Err(TurnFailure::Guard { turn_id, trip });
        }
        // A round that produced nothing has nothing to interrupt, so a deadline is the first moment
        // an urgent steer can be heard: it closes the round, and the failure is the interrupt the
        // operator asked for rather than the provider's silence.
        let failed = match failed {
            Err(e) if e.timed_out() && first_byte_ms.is_none() => match pending.absorb(steering) {
                Some(u) => {
                    urgent = Some(u.text.clone());
                    // Held back, so the failed round hands it to the source rather than eating it.
                    pending.hold_urgent(u);
                    Err(BackendError::Aborted)
                }
                None => Err(e),
            },
            other => other,
        };
        let done = match failed {
            Ok(d) => d,
            Err(BackendError::Aborted) => {
                let reason = urgent.unwrap_or_else(|| "aborted".into());
                sink.emit(TurnEvent::TurnInterrupted {
                    turn_id: turn_id.clone(),
                    reason: "steering_urgent".into(),
                    partial_kept: false,
                });
                sink.emit(TurnEvent::TurnFinished {
                    turn_id: turn_id.clone(),
                    finish_reason: FinishReason::Aborted,
                    proposed_calls: false,
                    metrics: Box::new(self.messages_metrics(
                        &turn_id,
                        &model,
                        session,
                        None,
                        started.elapsed().as_millis() as u64,
                        FinishReason::Aborted,
                        backend,
                    )),
                });
                // A failed turn commits nothing; the operator's words are
                // input, not output, and `absorb` already took them out of the source,
                // so they go back rather than being appended.
                pending.give_back(steering);
                return Err(TurnFailure::Guard {
                    turn_id,
                    trip: crate::guards::Trip {
                        code: "steering_urgent",
                        detail: reason,
                    },
                });
            }
            // A refusal keeps its status: flattening every `BackendError` into `Malformed`
            // threw away the one bit the retry needs - whether taking the round again could
            // help.
            Err(letibot_backend::BackendError::Refused {
                status,
                body,
                retry_after,
            }) => {
                // A failed turn commits nothing; the operator's words are
                // input, not output, and `absorb` already took them out of the source,
                // so they go back rather than being appended.
                pending.give_back(steering);
                self.end_a_failed_attempt(
                    sink,
                    &turn_id,
                    &model,
                    session,
                    started.elapsed().as_millis() as u64,
                    backend,
                );
                return Err(TurnFailure::Http(HttpError::Status {
                    code: status,
                    body,
                    retry_after,
                }));
            }
            // An unreachable provider is not a malformed answer, and telling a reader it is
            // sends them to debug the wrong end. `HttpError::Io` is true of it - the transport
            // failed - and the retry policy takes the round again for it.
            Err(letibot_backend::BackendError::Unreachable { message, kind }) => {
                // A failed turn commits nothing; the operator's words are
                // input, not output, and `absorb` already took them out of the source,
                // so they go back rather than being appended.
                pending.give_back(steering);
                // The kind is the provider's own, not a reading of its sentence: a model API
                // timeout is the one thing an automation has to tell from another transport
                // failure, and prose is not where that fact lives.
                let kind = kind.unwrap_or(std::io::ErrorKind::Other);
                self.end_a_failed_attempt(
                    sink,
                    &turn_id,
                    &model,
                    session,
                    started.elapsed().as_millis() as u64,
                    backend,
                );
                return Err(TurnFailure::Http(HttpError::Io(std::io::Error::new(
                    kind,
                    format!("provider unreachable: {message}"),
                ))));
            }
            Err(e) => {
                // A failed turn commits nothing; the operator's words are
                // input, not output, and `absorb` already took them out of the source,
                // so they go back rather than being appended.
                pending.give_back(steering);
                self.end_a_failed_attempt(
                    sink,
                    &turn_id,
                    &model,
                    session,
                    started.elapsed().as_millis() as u64,
                    backend,
                );
                return Err(TurnFailure::Http(HttpError::Malformed(e.to_string())));
            }
        };
        let wall_ms = started.elapsed().as_millis() as u64;
        // The completed answer's usage is the exact count; say it before the ending if it moved.
        if done.cost.generated_tokens > generated_tokens {
            sink.emit(TurnEvent::TokensGenerated {
                turn_id: turn_id.clone(),
                tokens: done.cost.generated_tokens,
            });
        }

        for call in &done.tool_calls {
            sink.emit(TurnEvent::ToolCallProposed {
                turn_id: turn_id.clone(),
                call_id: call.id.clone(),
                name: call.name.clone(),
                args_digest: args_digest(&call.arguments),
                arguments: call.arguments.clone(),
            });
        }

        // `ToolCalls` folds into `Eos` on purpose: a head's `finish_reason` is what the model
        // stopped ON, and *this round asked for calls* travels as `proposed_calls` instead - the
        // one fact a head needs to know an ending is a round's and not the prompt's.
        let finish_reason = match done.finish {
            Finish::Length => FinishReason::Length,
            Finish::Stop | Finish::ToolCalls | Finish::Other(_) => FinishReason::Eos,
        };
        let verdict = length::classify(
            finish_reason == FinishReason::Length,
            TurnShape {
                visible_text: &done.text,
                reasoning_text: &done.reasoning,
                tool_calls: &done.tool_calls,
            },
        );
        if !verdict.may_record_as_success() {
            let mut metrics = self.messages_metrics(
                &turn_id,
                &model,
                session,
                Some(&done),
                wall_ms,
                finish_reason,
                backend,
            );
            metrics.first_byte_ms = first_byte_ms;
            sink.emit(TurnEvent::TurnFinished {
                turn_id: turn_id.clone(),
                finish_reason,
                proposed_calls: false,
                metrics: Box::new(metrics.clone()),
            });
            // A failed turn commits nothing; the operator's words are input, not
            // output, and `absorb` already took them out of the source, so they go back. One
            // call here covers every exit of the match below.
            pending.give_back(steering);
            return Err(match verdict {
                LengthVerdict::HardFail(reason) => {
                    sink.emit(TurnEvent::Warning {
                        code: "length_empty_turn",
                        detail: format!(
                            "finish_reason=length with {} — the turn produced nothing \
                             recordable and is failed, not shortened",
                            reason.as_str()
                        ),
                    });
                    if !self.salvage.salvaged() {
                        return Err(TurnFailure::SalvageExhausted {
                            turn_id,
                            streak: self.salvage.streak(),
                        });
                    }
                    TurnFailure::EmptyLength {
                        turn_id,
                        reason,
                        metrics: Box::new(metrics),
                    }
                }
                LengthVerdict::ToolCallsTruncated { truncated } => {
                    let notices = done
                        .tool_calls
                        .iter()
                        .map(|c| length::batch_failed_notice(&c.name))
                        .collect();
                    if !self.salvage.salvaged() {
                        return Err(TurnFailure::SalvageExhausted {
                            turn_id,
                            streak: self.salvage.streak(),
                        });
                    }
                    TurnFailure::BatchTruncated {
                        turn_id,
                        truncated,
                        notices,
                        metrics: Box::new(metrics),
                    }
                }
                other => unreachable!("{other:?} may be recorded as a success"),
            });
        }
        self.salvage.cleared();

        // A `finish_reason=stop` whose content says nothing and which proposes no call is not an
        // answer; it is asked for again. THIS round commits nothing, not the reasoning either, and
        // the turn is ended here because the deltas that reached a head need an answer.
        //
        // `retry_empty` is the caller's yes, and `quiet_end` is a turn whose empty answer IS the
        // reply; a round opened by such a sentence is never asked twice.
        if retry_empty
            && !self.quiet_end
            && done.tool_calls.is_empty()
            && letibot_transcript::says_nothing(&done.text)
        {
            let mut metrics = self.messages_metrics(
                &turn_id,
                &model,
                session,
                Some(&done),
                wall_ms,
                finish_reason,
                backend,
            );
            metrics.first_byte_ms = first_byte_ms;
            sink.emit(TurnEvent::TurnFinished {
                turn_id: turn_id.clone(),
                finish_reason,
                proposed_calls: false,
                metrics: Box::new(metrics),
            });
            // Nothing was committed, so the operator's words go back to the source rather than
            // being appended behind an answer that was never written.
            pending.give_back(steering);
            return Ok(RoundOutcome::SaidNothing);
        }

        // Thinking first, then the answer with its calls, as the local dialects produce them. A
        // signing provider's blocks each get a row for replay; a plain-text provider gets one row.
        let mut produced = Vec::new();
        if done.thoughts.is_empty() {
            if !done.reasoning.is_empty() {
                produced.push(TranscriptItem::Reasoning {
                    text: done.reasoning.clone(),
                    field: letibot_transcript::ReasoningField::ReasoningContent,
                    truncated: false,
                });
            }
        } else {
            for thought in &done.thoughts {
                produced.push(TranscriptItem::Reasoning {
                    text: thought.text.clone(),
                    field: thought.field.clone(),
                    truncated: false,
                });
            }
        }
        // A turn the harness opened by allowing an empty reply: an answer that says nothing IS
        // that reply, so no row is written for it. It renders as nothing either way - what changes
        // is that the model does not meet a "no reply" line in every prompt after it.
        let silent = self.quiet_end
            && done.tool_calls.is_empty()
            && letibot_transcript::says_nothing(&done.text);
        if !silent {
            produced.push(TranscriptItem::Assistant {
                text: done.text.clone(),
                tool_calls: done.tool_calls.clone(),
                truncated: matches!(verdict, LengthVerdict::TruncatedText),
            });
        }
        // The operator's words are input, not output, and `absorb` already took them
        // out of the source; this exit commits no steering, so they go back rather
        // than being appended.
        if let Err(e) = session.append_items(self, &produced, sink) {
            pending.give_back(steering);
            return Err(e.into());
        }

        let mut metrics = self.messages_metrics(
            &turn_id,
            &model,
            session,
            Some(&done),
            wall_ms,
            finish_reason,
            backend,
        );
        metrics.first_byte_ms = first_byte_ms;
        sink.emit(TurnEvent::TurnFinished {
            turn_id: turn_id.clone(),
            finish_reason,
            proposed_calls: !done.tool_calls.is_empty(),
            metrics: Box::new(metrics.clone()),
        });

        // A held urgent is held, not dropped: `absorb` returns it rather than queueing it,
        // and this site ignored the return, so an interrupt with no generation to stop was
        // discarded. Dropping it turns an interrupt into silence.
        steering.at_a_step_boundary();
        if let Some(u) = pending.absorb(steering) {
            pending.hold_urgent(u);
        }
        // The drain is what makes handing back at the failure sites safe: `take_items`
        // empties `queued`, so the operator's words are in `steering_items`, not `pending`.
        let steering_items = pending.take_items();
        if !steering_items.is_empty() {
            // The operator's words are already out of `pending` (in `steering_items`),
            // so only a held urgent could still be lost here; give it back rather
            // than dropping it.
            if let Err(e) = session.append_items(self, &steering_items, sink) {
                pending.give_back(steering);
                return Err(e.into());
            }
        }
        // On success too: the `absorb` above may have taken an urgent and held it, and
        // `pending` does not outlive the return. Back to the source it goes, where the next
        // round's greedy poll finds it.
        pending.give_back(steering);
        Ok(RoundOutcome::Answer(Box::new(TurnOk::new(
            turn_id,
            produced,
            metrics,
            verdict,
            false,
            steering_items,
            steering_before,
        ))))
    }

    /// End the attempt that failed. Without this the deltas it streamed hang off a `TurnStarted`
    /// nothing answers, and a head cannot settle the rows it drew. `Aborted` is the honest reason
    /// here: the model gave no finish reason of its own, and the daemon says what went wrong.
    fn end_a_failed_attempt(
        &self,
        sink: &mut dyn EventSink,
        turn_id: &str,
        model: &str,
        session: &Session,
        wall_ms: u64,
        backend: &dyn letibot_backend::MessagesBackend,
    ) {
        sink.emit(TurnEvent::TurnFinished {
            turn_id: turn_id.to_string(),
            finish_reason: FinishReason::Aborted,
            proposed_calls: false,
            metrics: Box::new(self.messages_metrics(
                turn_id,
                model,
                session,
                None,
                wall_ms,
                FinishReason::Aborted,
                backend,
            )),
        });
    }

    /// Metrics for a messages turn: the provider's figures where it gave them,
    /// zero where the field is a llama.cpp fact that has no cloud counterpart,
    /// and a prefix check that says it did not run.
    #[allow(clippy::too_many_arguments)] // one argument per figure the metrics row carries
    fn messages_metrics(
        &self,
        turn_id: &str,
        model: &str,
        session: &Session,
        done: Option<&letibot_backend::Completion>,
        wall_ms: u64,
        finish_reason: FinishReason,
        backend: &dyn letibot_backend::MessagesBackend,
    ) -> TurnMetrics {
        let cost = done.map(|d| d.cost).unwrap_or(letibot_backend::TurnCost {
            meter: backend.caps().meter,
            prompt_tokens: 0,
            cached_tokens: 0,
            generated_tokens: 0,
            wall_ms,
            micros_usd: None,
        });
        TurnMetrics {
            turn_id: turn_id.to_string(),
            model: model.to_string(),
            dialect_template_sha: hex32(&self.spec.template_sha),
            ledger_head_sent: session.ledger_head(),
            prompt_tokens: cost.prompt_tokens,
            cached_tokens: cost.cached_tokens,
            predicted_tokens: cost.generated_tokens,
            prompt_tokens_server: cost.prompt_tokens,
            prompt_processed: cost.prompt_tokens.saturating_sub(cost.cached_tokens),
            finish_reason,
            prompt_ms: 0.0,
            predicted_ms: wall_ms as f64,
            draft_n: 0,
            draft_n_accepted: 0,
            id_slot: -1,
            n_busy_slots: None,
            prefix_check: PrefixCheck::Skipped {
                reason: backend.caps().skip_reason("I1").unwrap_or_else(|| {
                    "SKIPPED I1: a messages backend sends the transcript, not the ledger's \
                     tokens, so there is no prefix to check. This did not run and it is not \
                     a pass."
                        .into()
                }),
            },
            cost,
            lifetime_cost_micros_usd: None,
            wall_ms,
            first_byte_ms: None,
        }
    }

    /// The terminal frame for a generation this side closed: no server frame said why, so this
    /// does, and the accumulator's own count and text are what the round kept.
    fn aborted_final_chunk(acc: &IdAccumulator) -> crate::completion::FinalChunk {
        crate::completion::FinalChunk {
            id_slot: -1,
            finish_reason: FinishReason::Aborted,
            stopping_word: String::new(),
            prompt_truncated: false,
            n_prompt_tokens: 0,
            n_decoded: acc.ids().len() as u64,
            slot_tokens_after: 0,
            timings: acc.last_timings().unwrap_or_default(),
            ids: Vec::new(),
            text: acc.text().to_string(),
        }
    }

    #[allow(clippy::too_many_arguments)] // the prompt rides in two forms by construction; the rest is one argument per fact
    fn stream_turn(
        &self,
        turn_id: &str,
        prompt: Vec<TokenId>,
        // The string form, when this prompt carries an image: `(prompt_string, base64 payloads)`.
        // Built by the caller because the spans it comes from are the caller's, and passed here
        // rather than recomputed so the ids and the string cannot describe two different prompts.
        multimodal: Option<(String, Vec<String>)>,
        opens_in_reasoning: bool,
        sink: &mut dyn EventSink,
        steering: &mut dyn SteeringSource,
        pending: &mut Pending,
    ) -> Result<(StreamOutcome, Option<Trip>), TurnFailure> {
        // A turn with a picture in it travels as text - see [`Prompt`]: llama.cpp honours
        // `multimodal_data` only for a `prompt_string`, so the server tokenizes it. `multimodal` is
        // `None` for every turn that carries no image, which is almost all of them.
        let request = match multimodal {
            Some((prompt_string, media)) => {
                CompletionRequest::with_media(prompt_string, media, self.sampling.clone())
            }
            None => CompletionRequest::new(prompt, self.sampling.clone()),
        };
        // The conversation this turn belongs to, on both halves of the wire: a router balancing a
        // fleet of these weights keeps the conversation on the instance that holds its prefix, and
        // the id survives a restart, a compaction and a reseat, which a connection's name does not.
        let request = request.for_session(&self.session);
        // The first-token clock: from the request, so a queue at the server is in it.
        let posted = Instant::now();
        let mut first_byte_ms: Option<u64> = None;
        let endpoint = match &self.cancel {
            Some(c) => self.endpoint.clone().with_cancel(c.clone()),
            None => self.endpoint.clone(),
        };
        let body = if self.session.is_empty() {
            http::post_json(&endpoint, "/completion", &request.to_json())
        } else {
            http::post_json_with(
                &endpoint,
                "/completion",
                &request.to_json(),
                &[("X-Session-Id", self.session.as_str())],
            )
        };

        let mut acc = IdAccumulator::new();
        let mut guards = GuardSet::new(&self.spec.guards);
        let mut in_reasoning = opens_in_reasoning;
        // The third channel, decided by id exactly as the second one is. A turn
        // never opens inside a call: the generation prompt ends in `<think>` or in
        // nothing, never in `<tool_call>`.
        let mut in_call = false;
        let mut trip: Option<Trip> = None;
        let mut abort: Option<AbortCause> = None;
        let mut final_chunk = None;
        let mut stream_err: Option<StreamError> = None;
        let mut capture = self.frame_capture.begin(turn_id);
        let cancel = self.cancel.clone();
        // A stop raised before the server answered is the caller's ending, not a transport failure:
        // as `Http(Io)` the retry ladder would take the round again behind the stop, which is an
        // operator's Esc arriving as a fresh prefill. The turn ends as an interrupt with
        // what the round has - at this point, nothing.
        let body = match body {
            Ok(body) => body,
            Err(_) if cancel.as_ref().is_some_and(http::Cancel::is_cancelled) => {
                let (cause, cut) = self.cancelled_as();
                abort = Some(cause);
                trip = cut;
                report_capture(&capture, sink);
                let chunk = Self::aborted_final_chunk(&acc);
                let mut outcome = acc.finish(chunk, abort)?;
                outcome.first_byte_ms = first_byte_ms;
                return Ok((outcome, trip));
            }
            Err(e) => return Err(e.into()),
        };

        let streamed = body.for_each_event(|payload| {
            if cancel.as_ref().is_some_and(http::Cancel::is_cancelled) {
                let (cause, cut) = self.cancelled_as();
                abort = Some(cause);
                trip = cut;
                return Ok(Flow::Stop);
            }
            // Unconditional, and before anything classifies it: by the time a frame
            // is recognised as unaccountable, the frames that explain it have
            // already gone past.
            capture.observe(payload);
            if capture.is_armed() {
                // A frame was refused. Nothing more reaches the accumulator - the
                // guard has not moved - but a few more frames are read so the
                // capture can say whether the missing id turns up late.
                return Ok(if capture.trail_complete() {
                    Flow::Stop
                } else {
                    Flow::Continue
                });
            }

            let chunk = match crate::completion::classify(payload) {
                Ok(c) => c,
                Err(e) => {
                    capture.arm(e.clone());
                    stream_err = Some(StreamError::Protocol(e));
                    return Ok(Flow::Stop);
                }
            };

            if let Chunk::Progress { progress, .. } = &chunk {
                sink.emit(TurnEvent::PromptProgress {
                    turn_id: turn_id.to_string(),
                    progress: *progress,
                });
            }

            let before = acc.n_decoded();
            let fresh = match acc.push(&chunk) {
                Ok(ids) => ids.to_vec(),
                // This frame's ids are refused, and everything after it. The ids already
                // accounted for are kept, so the operator gets an interrupted turn with a partial answer.
                Err(e @ StreamError::FrameMismatch { .. }) => {
                    capture.arm(e.to_string());
                    let StreamError::FrameMismatch {
                        n_decoded,
                        previous,
                        ids,
                        reading,
                    } = e
                    else {
                        unreachable!("matched above")
                    };
                    abort = Some(AbortCause::FrameMismatch {
                        n_decoded,
                        previous,
                        ids,
                        reading,
                    });
                    return Ok(if capture.trail_complete() {
                        Flow::Stop
                    } else {
                        Flow::Continue
                    });
                }
                Err(e) => {
                    capture.arm(e.to_string());
                    stream_err = Some(e);
                    return Ok(Flow::Stop);
                }
            };

            // The server's own counter, one event per frame that advanced it. A head tells a
            // hang from a model still emitting by whether this moves - the case a long
            // tool-call write is, where no visible text moves at all.
            if acc.n_decoded() > before {
                sink.emit(TurnEvent::TokensGenerated {
                    turn_id: turn_id.to_string(),
                    tokens: acc.n_decoded(),
                });
            }

            // The text this chunk carries, consumed left to right as its ids are walked.
            // Never re-derived from the ids: the server buffers an incomplete UTF-8 character
            // across frames, and the ids only decide where it is cut and which channel.
            let mut rest: &str = match &chunk {
                Chunk::Token { text, .. } => text.as_str(),
                _ => "",
            };
            let mut halt = false;
            if first_byte_ms.is_none() && !fresh.is_empty() {
                first_byte_ms = Some(posted.elapsed().as_millis() as u64);
            }

            for id in fresh {
                let role = self.control.role_of(id);
                if role.is_some()
                    && let Some(literal) = self.control_literal(id)
                    && let Some(at) = rest.find(literal)
                {
                    // Everything before the boundary belongs to the channel that was open when
                    // it was generated; the boundary's own literal belongs to neither, and the
                    // parser drops it from the committed row. The first occurrence is cut.
                    emit_delta(sink, turn_id, channel(in_reasoning, in_call), &rest[..at]);
                    rest = &rest[at + literal.len()..];
                }
                match role {
                    Some(ControlRole::ThinkOpen) => in_reasoning = true,
                    Some(ControlRole::ThinkClose) => in_reasoning = false,
                    Some(ControlRole::ToolCallOpen) => in_call = true,
                    Some(ControlRole::ToolCallClose) => in_call = false,
                    _ => {}
                }
                if let Some(t) = guards.observe(id, role) {
                    trip = Some(t.clone());
                    abort = Some(AbortCause::Guard(t.code.to_string()));
                    halt = true;
                    break;
                }
                if self.client_stop_ids.contains(&id) {
                    // A stop enforced by id, not by matching decoded text - and
                    // only for stops the server will not act on itself.
                    abort = Some(AbortCause::StopToken(id));
                    halt = true;
                    break;
                }
            }
            // Flushed on the way out too, so aborting mid-chunk cannot drop characters a head
            // would have been shown. What a head does with an aborted turn's tail is settled by
            // `TurnInterrupted{partial_kept}`, not by withholding deltas.
            emit_delta(sink, turn_id, channel(in_reasoning, in_call), rest);
            if halt {
                return Ok(Flow::Stop);
            }

            // The escape hatch, checked once per frame: an urgent message
            // interrupts at the next token rather than at the step boundary.
            if let Some(urgent) = pending.absorb(steering) {
                abort = Some(AbortCause::Steering(urgent.text));
                return Ok(Flow::Stop);
            }
            // Nothing generated yet, so a person's line goes into this prompt and not behind its
            // answer.
            if acc.n_decoded() == 0
                && !matches!(chunk, Chunk::Final(_))
                && pending.cuts_a_prefill(steering)
            {
                trip = Some(prefill_steered());
                abort = Some(AbortCause::Guard(PREFILL_STEERED.into()));
                return Ok(Flow::Stop);
            }

            if let Chunk::Final(f) = chunk {
                final_chunk = Some(*f);
                return Ok(Flow::Stop);
            }
            Ok(Flow::Continue)
        });
        // Before the `?`: a socket that died mid-frame is one of the things the
        // capture exists for, so it must survive the transport error.
        report_capture(&capture, sink);
        // A read abandoned for the same reason is the same ending: the ids so far are the answer,
        // exactly as when a frame aborts the loop, and the ladder must not take the round again.
        let streamed = match streamed {
            Err(_) if cancel.as_ref().is_some_and(http::Cancel::is_cancelled) => {
                let (cause, cut) = self.cancelled_as();
                abort = Some(cause);
                trip = cut;
                Ok(())
            }
            other => other,
        };
        streamed?;

        if let Some(e) = stream_err {
            return Err(TurnFailure::Stream(e));
        }
        let final_chunk = match final_chunk {
            Some(f) => f,
            None if abort.is_some() => Self::aborted_final_chunk(&acc),
            None => return Err(TurnFailure::Stream(StreamError::NoFinalChunk)),
        };

        let mut outcome = acc.finish(final_chunk, abort)?;
        outcome.first_byte_ms = first_byte_ms;
        Ok((outcome, trip))
    }

    #[allow(clippy::too_many_arguments)]
    fn metrics_for(
        &self,
        turn_id: &str,
        session: &Session,
        outcome: &StreamOutcome,
        prompt_tokens: u64,
        wall_ms: u64,
        finish_reason: FinishReason,
        prefix_check: PrefixCheck,
    ) -> TurnMetrics {
        let t = &outcome.final_chunk.timings;
        TurnMetrics {
            turn_id: turn_id.to_string(),
            model: self.model.clone(),
            dialect_template_sha: hex32(&self.spec.template_sha),
            ledger_head_sent: session.ledger_head(),
            prompt_tokens,
            cached_tokens: t.cache_n,
            predicted_tokens: outcome.ids.len() as u64,
            // The server's own two numbers, kept so C10 is a comparison rather
            // than a tautology. See `TurnMetrics::prompt_tokens_server`.
            prompt_tokens_server: outcome.final_chunk.n_prompt_tokens,
            prompt_processed: t.prompt_n,
            finish_reason,
            prompt_ms: t.prompt_ms,
            predicted_ms: t.predicted_ms,
            draft_n: t.draft_n,
            draft_n_accepted: t.draft_n_accepted,
            id_slot: outcome.final_chunk.id_slot,
            // "a tok/s number without its concurrency is not a number." The engine does
            // not read `/slots` on the turn path, so this is absent rather than an invented 1,
            // and a rate computed from these metrics must say so.
            n_busy_slots: None,
            prefix_check,
            cost: cost_from(self.caps.meter, t, prompt_tokens, wall_ms),
            lifetime_cost_micros_usd: None,
            wall_ms,
            first_byte_ms: outcome.first_byte_ms,
        }
    }
}

/// The trip of a round a person's line cut before it produced anything.
fn prefill_steered() -> Trip {
    Trip {
        code: PREFILL_STEERED,
        detail: "a line arrived before any output: the round is asked again with it".into(),
    }
}

/// One `Delta`, on a channel that has already been decided.
///
/// Free-standing, taking the channel as a value: the channel is computed before the call.
fn emit_delta(sink: &mut dyn EventSink, turn_id: &str, target: DeltaTarget, text: &str) {
    if text.is_empty() {
        return;
    }
    sink.emit(TurnEvent::Delta {
        turn_id: turn_id.to_string(),
        target,
        text: text.to_string(),
    });
}

/// Flush a frame capture and say where it went.
///
/// A capture nobody is told about is a file nobody looks in; a failed write is a warning.
fn report_capture(capture: &crate::capture::CaptureSession, sink: &mut dyn EventSink) {
    if !capture.is_armed() {
        return;
    }
    match capture.write() {
        Ok(Some(path)) => sink.emit(TurnEvent::Warning {
            code: "frame_capture_written",
            detail: format!(
                "the refused frame and its neighbours were written to {}",
                path.display()
            ),
        }),
        Ok(None) => sink.emit(TurnEvent::Warning {
            code: "frame_capture_disabled",
            detail: "a frame was refused and frame capture is switched off, so the \
                     evidence that would identify it was not kept"
                .into(),
        }),
        Err(e) => sink.emit(TurnEvent::Warning {
            code: "frame_capture_failed",
            detail: format!("a frame was refused but the capture could not be written: {e}"),
        }),
    }
}

/// The channel a delta belongs on, from the two boundary flags.
///
/// A call inside reasoning is still a call: the markup is never prose, wherever written.
fn channel(in_reasoning: bool, in_call: bool) -> DeltaTarget {
    match (in_call, in_reasoning) {
        (true, _) => DeltaTarget::ToolCall,
        (false, true) => DeltaTarget::Reasoning,
        (false, false) => DeltaTarget::Text,
    }
}

fn hex32(bytes: &[u8; 32]) -> String {
    let mut s = String::with_capacity(64);
    for b in bytes {
        s.push_str(&format!("{b:02x}"));
    }
    s
}

/// The decoder a caller needs to read a session's tokens back.
pub fn decode_tokens(vocab: &Vocab, control: &ControlMap, tokens: &[TokenId]) -> String {
    VocabDecoder::new(vocab, control).decode(tokens)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::length::EmptyReason;

    /// The type-level half of "an empty length turn cannot be a success".
    #[test]
    #[should_panic(expected = "§5.7 says this turn failed")]
    fn a_hard_fail_verdict_cannot_be_constructed_as_a_recorded_turn() {
        let metrics = TurnMetrics {
            turn_id: "t".into(),
            model: "m".into(),
            dialect_template_sha: String::new(),
            ledger_head_sent: String::new(),
            prompt_tokens: 1,
            cached_tokens: 0,
            predicted_tokens: 0,
            prompt_tokens_server: 1,
            prompt_processed: 1,
            finish_reason: FinishReason::Length,
            prompt_ms: 0.0,
            predicted_ms: 0.0,
            draft_n: 0,
            draft_n_accepted: 0,
            id_slot: -1,
            n_busy_slots: None,
            prefix_check: PrefixCheck::FirstTurn,
            cost: cost_from(letibot_backend::Meter::WallClock, &Default::default(), 1, 0),
            lifetime_cost_micros_usd: None,
            wall_ms: 0,
            first_byte_ms: None,
        };
        let _ = TurnOk::new(
            "t".into(),
            vec![],
            metrics,
            LengthVerdict::HardFail(EmptyReason::ReasoningOnly),
            false,
            vec![],
            vec![],
        );
    }
}
