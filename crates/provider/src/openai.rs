//! The OpenAI-shaped chat-completions client, streaming.

use std::time::{Duration, Instant};

use letibot_backend::{
    BackendCaps, BackendError, Completion, Delta, Finish, MessagesBackend, Meter, StreamFlow,
    TurnCost, TurnRequest,
};
use letibot_transcript::{ToolCall, call_markup};
use serde_json::{Value, json};

use crate::beat::{BEAT, lines_off_thread, off_thread, silent_body};
use crate::keys::Credentials;
use crate::presets::{Preset, ThinkingOff};

/// How long a provider may take to send its first byte: SSE headers go out with the first chunk,
/// so a provider that says nothing at all is caught here and not at the answer's budget.
pub const DEFAULT_FIRST_BYTE: Duration = Duration::from_secs(60);

/// The budget for the whole stream once bytes are arriving: a long answer is progress, not a hang.
pub const DEFAULT_ANSWER_TIMEOUT: Duration = Duration::from_secs(600);

/// How long an OPEN stream may go without a byte. Its own number, deliberately not
/// [`DEFAULT_FIRST_BYTE`]: a door we host may take minutes to answer the first time and still be
/// dead a minute into its answer.
pub const DEFAULT_STREAM_SILENCE: Duration = Duration::from_secs(60);

/// Request-JSON bytes per token of prompt, for sizing a cold prefill: a chat body is close to its
/// text, and the whole prompt is the COLD case - a warm prefix only answers sooner.
const PROMPT_BYTES_PER_TOKEN: u64 = 4;

/// Tokens a door we host is assumed to prefill at when its first byte is bounded. Well under what
/// the fastest box measured (~1.4k tok/s), because the bound has to cover a slower box, a queued
/// request behind another's prefill, and a swap of KV cache - and a door reading a prompt it was
/// given is slow, not dead.
const LOCAL_PREFILL_TPS: u64 = 400;

/// The words a picture carries in a body built for the prompt-cache probe instead of in the body
/// itself: the probe's endpoint measures text and refuses a prompt that carries media. A constant,
/// like every other reason a picture is named — these bytes are prompt prefix, and a sentence that
/// moved between requests would re-prefill what the probe was asked about.
const PROBE_WITHHOLDS_PICTURES: &str =
    "the cache probe measures the text of a prompt, not its media";

/// One provider, one model, one key.
pub struct OpenAiProvider {
    preset: &'static Preset,
    model: String,
    url: String,
    creds: Credentials,
    agent: ureq::Agent,
    /// The two deadlines `agent` was built from, kept so setting one never resets the other.
    first_byte: Duration,
    answer: Duration,
    /// The gap an OPEN stream may go quiet for - a third deadline, not the first byte's: on a door
    /// we host the wait for a first byte is minutes and a stalled answer is a minute.
    stream_silence: Duration,
    /// Ask the provider to think out loud, where it has a switch for it.
    pub thinking: bool,
    /// `temperature` and friends, passed through verbatim.
    pub sampling: Value,
    /// The catalogue this provider looks a model up in: the box's by default, and a
    /// caller's own when a test must not read the machine's files. A shelf rather than the
    /// catalogue, so a cache refreshed mid-session is what the next request reads.
    catalogue: crate::catalogue::Shelf,
    /// Where a fact the operator must read is said: the daemon's hub, one crate up. A closure
    /// rather than a hub, because this crate stays below the session log and who hears it is the
    /// caller's business.
    notes: Option<Notes>,
    /// `prompt_cache_key` for a METERED door whose preset asks for one: Kimi's implicit cache, keyed
    /// on this instance. A miss there is billed, and no session id reaches that key - see
    /// [`OpenAiProvider::prompt_cache_key`] for the half a door the operator hosts sends instead.
    instance_key: Option<String>,
    /// The session this provider serves, by id. What a `hosting = "self"` door keys its cache on:
    /// the conversation's own name, which a restart, a compaction, a reseat and a model switch all
    /// keep, and which a child's own id is and its parent's is not.
    session: Option<String>,
    /// `--effort` as this door's level, after the clamp; `None` leaves the model's default.
    effort: Option<crate::effort::Effort>,
    /// What the clamp changed, said through `notes` on the first request and never again.
    effort_note: Option<String>,
    effort_said: std::sync::atomic::AtomicBool,
    /// Where a refusal's whole answer - status, headers, every byte of the body - is kept: the
    /// session's log, one crate up. `None` keeps it on stderr only, which is what a fixture wants.
    refusals: Option<crate::refusals::RefusalLog>,
    /// How many pictures one request may carry: the door's own, over the operator's `[provider]
    /// max_images`, over none at all.
    budget: crate::budget::Budget,
    /// The operator runs this door (`hosting = "self"` in providers.toml). The one thing it changes
    /// here is progress: a server on this box is asked for it on the stream (`return_progress`),
    /// which costs a request nobody makes and a poll nobody sends.
    self_hosted: bool,
    /// What `[provider.<name>] mid_system` said, when it said anything: whether a system item
    /// that is not the first may go as a `system` turn. `None` reads the default from the
    /// protocol, and from this door's own `/props` chat template when it is one we host.
    mid_system: Option<crate::mid_system::MidSystem>,
    /// What kind of request this door carries, said to a router as `x-request-class`. `None` says
    /// nothing, which is what a bare door (and every fixture) did before this existed.
    class: Option<String>,
    /// Whether a person is waiting on this door's requests, read at every request: `X-Llama-Priority`
    /// is `interactive` while one is and `batch` while none is. `None` claims nothing at all, which
    /// is what a bare door (and every fixture) did before this existed.
    waiting: Option<crate::priority::Waiting>,
    /// `[provider.<name>] priority`: the operator's fixed claim for this door, over `waiting`.
    pinned: Option<crate::priority::Priority>,
}

/// What a provider learned that a person has to read. The KIND is here rather than in the
/// sentence because the daemon owns the warning table and its codes: this crate says which FACT,
/// the daemon says what it is called and how loud it is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Heard {
    /// A picture, a PDF or a model that takes no picture: filed as `model_refused_images`.
    RefusedImages,
    /// A system message after the conversation's start, which this door's own template refuses -
    /// filed as `model_refused_mid_system`, said once, when the door is flipped to `as_user`.
    MidSystem,
    /// A history whose assistant messages carried no `reasoning_content`, which this door requires -
    /// filed as `model_refused_reasoning`: the re-rendered shape is sent from then on.
    Reasoning,
}

/// How much of the history is sent the empty `reasoning_content` field it has no thought for, for
/// one attempt. `Door` is the door's own rule (`Compat::fills_absent_thoughts`); `All` is the
/// re-render a refusal of the shape earned, which carries the field on every assistant turn.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Thoughts {
    Door,
    All,
}

/// Where a provider says something a person has to read. `Arc<dyn Fn>` because the
/// provider is `Send + Sync` and cloned into a `Box<dyn MessagesBackend>`.
pub type Notes = std::sync::Arc<dyn Fn(Heard, String) + Send + Sync>;

impl OpenAiProvider {
    pub fn new(preset: &'static Preset, model: Option<&str>, creds: Credentials) -> Self {
        let url = creds.url.clone().unwrap_or_else(|| preset.url.to_string());
        let catalogue = crate::catalogue::Catalogue::load();
        OpenAiProvider {
            preset,
            // The catalogue's pick when the operator named no model, else this
            // build's frozen fallback. Read here rather than passed in, so every
            // route that builds a provider gets the same answer.
            model: model
                .map(str::to_string)
                .unwrap_or_else(|| preset.default_model(&catalogue)),
            url,
            creds,
            // The model above is the pick of THIS construction; the facts below are read per
            // request, so a refreshed cache reaches a session that outlives its provider.
            catalogue: crate::catalogue::Shelf::Current,
            agent: Self::agent(DEFAULT_FIRST_BYTE, DEFAULT_ANSWER_TIMEOUT),
            first_byte: DEFAULT_FIRST_BYTE,
            answer: DEFAULT_ANSWER_TIMEOUT,
            stream_silence: DEFAULT_STREAM_SILENCE,
            thinking: false,
            sampling: json!({}),
            notes: None,
            // Minted only when somebody asked for it: on a door we host the key is the session's,
            // and the operator's `cache_key = false` mints nothing at all.
            instance_key: match preset.compat.cache_key {
                Some(true) => Some(crate::kimi::cache_key()),
                _ => None,
            },
            session: None,
            effort: None,
            effort_note: None,
            effort_said: std::sync::atomic::AtomicBool::new(false),
            refusals: None,
            budget: preset.budget,
            self_hosted: false,
            mid_system: None,
            // Until a caller says what kind of request this is, the request says nothing: the
            // router's journal keeps `class` absent rather than guessing `agent` for a door a
            // guard is being asked through.
            class: None,
            waiting: None,
            pinned: None,
        }
    }

    /// Mark this door as one the operator runs (`hosting = "self"`): its request asks for
    /// `return_progress`, so the server puts its prompt-processing counters on the stream itself,
    /// and its `prompt_cache_key` is the SESSION's - see [`Self::with_session`].
    pub fn with_self_hosted(mut self, self_hosted: bool) -> Self {
        self.self_hosted = self_hosted;
        self
    }

    /// What kind of request this door carries, said to a router as `x-request-class`: `agent` for a
    /// session's own turn, `guard` / `judge` / `suggest` for the calls made about a session rather
    /// than in it. The router journals it (`llama-router/src/proxy.rs`, and `reqlog` writes it as
    /// `class`) and places nothing by it, so this is attribution only - but it is the ONE fact that
    /// lets an operator tell, from the journal, which of a session's rows are the conversation and
    /// which are the side calls that landed beside it.
    pub fn with_class(mut self, class: impl Into<String>) -> Self {
        let c = class.into();
        self.class = (!c.is_empty()).then_some(c);
        self
    }

    /// Whether a person is waiting on this door's requests - see [`crate::priority::Waiting`], which
    /// is read at every request because both halves of the answer move.
    pub fn with_waiting(mut self, waiting: crate::priority::Waiting) -> Self {
        self.waiting = Some(waiting);
        self
    }

    /// The operator's fixed claim for this door (`priority` in providers.toml). It wins over the
    /// per-request reading on any door, because the operator stated it.
    pub fn with_priority(mut self, pinned: Option<crate::priority::Priority>) -> Self {
        self.pinned = pinned;
        self
    }

    /// What a request to this door claims from a fleet of the same weights, if anything. Only a door
    /// the operator runs has replicas to choose between - a remote API has one queue and would only
    /// be handed a header it does not read. And a call made ABOUT a session (a guard, a judge) is
    /// never one a person is waiting on, whatever that session is doing.
    ///
    /// On such a door the answer is never `None`: the router's scheduler reads an ABSENT header as
    /// `interactive` (`llama-router`, `rt-sched`), so saying nothing is what puts a headless child's
    /// turn and a side call in the front queue. A door we host says which queue it joins on every
    /// request, and `batch` is what it says whenever the reading is not interactive - including
    /// when nobody ever installed a reading, which is the same thing as nobody waiting.
    pub fn priority_claim(&self) -> Option<crate::priority::Priority> {
        if self.pinned.is_some() {
            return self.pinned;
        }
        if !self.self_hosted {
            return None;
        }
        match self.class.as_deref() {
            Some("agent") | None => Some(
                self.waiting
                    .as_ref()
                    .map(crate::priority::Waiting::read)
                    .unwrap_or(crate::priority::Priority::Batch),
            ),
            Some(_) => Some(crate::priority::Priority::Batch),
        }
    }

    /// The session this provider serves, by id - a child's own, never its parent's.
    ///
    /// On a door the operator hosts this is the `prompt_cache_key` the request carries, so the
    /// conversation is routed to the instance holding its prefix on every turn: the id is the
    /// session's row, so a restart, a compaction, a reseat and a model switch all leave it alone,
    /// where a per-instance name changes on each of them.
    pub fn with_session(mut self, session: impl Into<String>) -> Self {
        self.session = Some(session.into());
        self
    }

    /// [`Self::with_session`] for a caller that may not know one: a `/models` spelling judged
    /// out of band has no session, and then there is no key to send rather than a made-up one.
    pub fn with_session_if_named(self, session: Option<&str>) -> Self {
        match session {
            Some(id) => self.with_session(id),
            None => self,
        }
    }

    /// The `prompt_cache_key` this door's request carries, if any.
    ///
    /// Three answers, and which one it is is the door's: `cache_key = false` sends nothing anywhere;
    /// a door the operator hosts (`hosting = "self"`, the [`Self::with_self_hosted`] flag) sends the
    /// session's id, because the same weights answering the same conversation is what makes a cache
    /// hit - and on such a door a miss costs prefill time on the operator's own hardware, so the key
    /// is on unless somebody turns it off; a metered door sends the per-instance value its preset
    /// asked for (Kimi's implicit cache), and nothing when it did not.
    pub fn prompt_cache_key_value(&self) -> Option<&str> {
        match (self.self_hosted, self.preset.compat.cache_key) {
            (_, Some(false)) => None,
            // An empty id is not a key. The router that balances the fleet drops an empty one
            // (`llama-router/src/prefix.rs`, `session_key`: `.filter(|k| !k.is_empty())`), so a body
            // carrying `""` is placed by round-robin while still claiming to be keyed - which is the
            // worst of both, because nothing on the wire says the turn went unidentified. `None` is
            // the honest answer, and the header below then says the same thing.
            (true, _) => self.session.as_deref().filter(|s| !s.is_empty()),
            (false, Some(true)) => self.instance_key.as_deref(),
            (false, None) => None,
        }
    }

    /// Whether this door's requests name their session to a router - in the body's
    /// `prompt_cache_key` and in the `X-Session-Id` header. True only for a door the operator hosts
    /// with a non-empty key, which is the condition the router can actually place a conversation on.
    pub fn session_keyed(&self) -> bool {
        self.self_hosted && self.prompt_cache_key_value().is_some()
    }

    /// The `X-Session-Id` every request to this door carries: the session's id on a door the
    /// operator runs, and nothing anywhere else.
    ///
    /// Deliberately NOT [`Self::prompt_cache_key_value`]. That one answers what the BODY keys its
    /// cache on, and `cache_key = false` turns it off - a conversation with no cached prefix is
    /// still one conversation's request, and the header is the half a proxy that rewrites the body
    /// cannot lose. A cloud door is told nothing: its key is a per-instance name, and the session's
    /// id is not a fact a third-party API was ever given here.
    pub fn session_header_value(&self) -> Option<&str> {
        if self.self_hosted {
            self.session.as_deref().filter(|s| !s.is_empty())
        } else {
            None
        }
    }

    /// What `[provider.<name>] mid_system` said, when it said anything - see
    /// [`crate::mid_system`]. `None` leaves the door's own default in force.
    pub fn with_mid_system(mut self, mid: Option<crate::mid_system::MidSystem>) -> Self {
        self.mid_system = mid;
        self
    }

    /// The picture budget this door's requests run under: the operator's, which is where a number
    /// comes from at all - no door in this tree has a documented limit to default to.
    pub fn with_image_budget(mut self, budget: crate::budget::Budget) -> Self {
        self.budget = budget;
        self
    }

    /// Install where a refusal is recorded: the daemon appends it to the session's own log, and a
    /// refusal nobody can read the answer to is a limit nobody can find.
    pub fn with_refusal_log(mut self, sink: crate::refusals::RefusalLog) -> Self {
        self.refusals = Some(sink);
        self
    }

    /// The HTTP agent, with the two numbers that decide when a provider that has said nothing is a
    /// failure rather than a hang: the first byte's deadline, and the stream's own budget.
    fn agent(first_byte: Duration, answer: Duration) -> ureq::Agent {
        let config = ureq::Agent::config_builder()
            // A 4xx/5xx is an answer to read, not an error to unwrap.
            .http_status_as_error(false)
            .timeout_connect(Some(Duration::from_secs(20)))
            // The response headers, on their own clock: a model API sends them with its first
            // token, so this is the silence a person waits through, and it is the short deadline.
            .timeout_recv_response(Some(first_byte))
            // No global timeout: a long answer streams for minutes and is
            // progress. `timeout_recv_body` is the stream's whole budget.
            .timeout_global(None)
            .timeout_recv_body(Some(answer))
            .build();
        crate::agent::build(config)
    }

    /// How long this provider may take to answer at all, over the default of
    /// [`DEFAULT_ANSWER_TIMEOUT`]. A caller that must react to a model API timeout sets its own
    /// patience here rather than waiting ten minutes for a deadline nobody chose.
    pub fn with_response_timeout(mut self, answer: Duration) -> Self {
        self.answer = answer;
        self.agent = Self::agent(self.first_byte.min(answer), answer);
        self
    }

    /// How long this provider may stay silent before its first byte, over the default of
    /// [`DEFAULT_FIRST_BYTE`]. Separate from the answer budget: a provider that says nothing is a
    /// failure in a minute, and an answer still streaming at that point is not.
    pub fn with_first_byte(mut self, first_byte: Duration) -> Self {
        self.first_byte = first_byte;
        self.agent = Self::agent(first_byte.min(self.answer), self.answer);
        self
    }

    /// How long an OPEN stream may go without a byte, over the default of
    /// [`DEFAULT_STREAM_SILENCE`]. Its own knob: widening the wait for a first byte - what a door
    /// we host needs for a cold prefill - must not widen the patience for a stalled answer.
    pub fn with_stream_silence(mut self, silence: Duration) -> Self {
        self.stream_silence = silence;
        self
    }

    /// The response-head deadline for THIS request. On a door we host it grows with the prompt the
    /// body carries: a cold prefill cannot answer before it has read it, and a door reading a
    /// prompt it was given is slow rather than dead. Never below the configured first byte, never
    /// above the answer budget.
    fn head_deadline(&self, prompt_bytes: usize) -> Duration {
        let base = self.first_byte.min(self.answer);
        if !self.self_hosted {
            return base;
        }
        let tokens = (prompt_bytes as u64) / PROMPT_BYTES_PER_TOKEN;
        base.max(Duration::from_secs(tokens / LOCAL_PREFILL_TPS))
            .min(self.answer)
    }

    /// The first-byte and answer deadlines in force.
    pub fn deadlines(&self) -> (Duration, Duration) {
        (self.first_byte.min(self.answer), self.answer)
    }

    /// The catalogue this provider reads, instead of the box's, so a test's answer is about
    /// this code and not about which files the machine running it happens to have.
    pub fn with_catalogue(
        mut self,
        catalogue: std::sync::Arc<crate::catalogue::Catalogue>,
    ) -> Self {
        self.catalogue = crate::catalogue::Shelf::pinned(catalogue);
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

    /// Install the way this provider tells a person something - see [`Notes`].
    pub fn with_notes(mut self, notes: Notes) -> Self {
        self.notes = Some(notes);
        self
    }

    /// Whether a system item that is not the first may go as a `system` turn on this door, decided
    /// in the order the facts arrive: a refusal that named the template rule (the server proved
    /// it), then the operator's `mid_system`, then this door's own `/props` chat template - read
    /// ONCE for the daemon's life, and only on a door the operator hosts.
    ///
    /// A door whose server reports a chat template is `as_user`: the template places the leading
    /// system block and the tool definitions the server attaches to it, and the server pins its
    /// preamble cache checkpoint at the end of that block. The harness's own lines - the
    /// session-volatile late block, a summary's record, a /models update - travel in a user turn,
    /// which every template renders after the tools, so the leading block is the shared prefix.
    pub fn mid_system(&self) -> crate::mid_system::MidSystem {
        use crate::mid_system::MidSystem;
        if crate::mid_system::flipped(self.preset.name) {
            return MidSystem::AsUser;
        }
        if let Some(stated) = self.mid_system {
            return stated;
        }
        if let Some(read) = crate::mid_system::recall(self.preset.name) {
            return read;
        }
        let probed = if self.self_hosted {
            match self.props_chat_template() {
                Some(_template) => MidSystem::AsUser,
                None => MidSystem::default_for(self.preset.protocol),
            }
        } else {
            MidSystem::default_for(self.preset.protocol)
        };
        crate::mid_system::remember(self.preset.name, probed)
    }

    /// The chat template the server renders with, from its `/props`, or `None` when it does not
    /// answer one - a proxy, an older build, or a door that is not llama.cpp at all. A door that
    /// says nothing keeps its protocol's default rather than being guessed at.
    fn props_chat_template(&self) -> Option<String> {
        let props = origin_of(&self.url).map(|o| format!("{o}/props"))?;
        let resp = crate::agent::build(
            ureq::Agent::config_builder()
                .http_status_as_error(false)
                // A `/props` is a small local answer: seconds, not the turn's own patience. A
                // server too slow to say is not evidence about its template.
                .timeout_connect(Some(Duration::from_secs(5)))
                .timeout_global(Some(Duration::from_secs(10)))
                .build(),
        )
        .get(&props)
        .call()
        .ok()?;
        if !(200..300).contains(&resp.status().as_u16()) {
            return None;
        }
        let text = resp.into_body().read_to_string().ok()?;
        let v: Value = serde_json::from_str(&text).ok()?;
        v.get("chat_template")?.as_str().map(str::to_string)
    }

    /// Pictures as the catalogue says, and a PDF as a document only when it lists `pdf` input for
    /// this model and no provider has refused one. Absent is a NO: a `file` part a door cannot take
    /// refuses the turn, where the document's text is always readable.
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
            self.senses(req),
            crate::messages::Withheld::nothing(),
            self.budget,
            Thoughts::Door,
        )
    }

    /// The same body, with what the model gets pictures as given rather than decided: the retry
    /// after a refusal is the one caller, and it must not re-ask a question it has just answered.
    /// `withheld` is the other half, the pictures a retry tries without and does not record, and
    /// `budget` is how many pictures this request may carry at all.
    fn body_for(
        &self,
        req: &TurnRequest<'_>,
        senses: crate::messages::Senses<'_>,
        withheld: crate::messages::Withheld<'_>,
        budget: crate::budget::Budget,
        thoughts: Thoughts,
    ) -> Result<Value, BackendError> {
        // `tools` is built first because it is part of the request, and whether it is empty is one
        // of the two facts the reasoning rules below are read with - the other is whether this
        // round thinks, which a door that requires the field on its whole history cares about and
        // the tools do not tell.
        let mut tools = crate::messages::tools(req.tools_json).map_err(BackendError::Malformed)?;
        if self.preset.compat.tool_schema == crate::presets::ToolSchema::TypedEnum {
            tools.iter_mut().for_each(crate::messages::type_enums);
        }
        let carries_tools = !tools.is_empty();
        // An effort level is a request to think, and `off` one not to; the request's own word
        // wins over both. Read here because the echo and the fill below are the door's answer to
        // the SAME question - whether THIS round thinks - and not to whether it carries tools.
        let level = self.effort;
        let off = crate::effort::Effort::Off;
        let asked = req.thinking.or(level.map(|l| l != off));
        let thinking = asked.unwrap_or(self.thinking);
        let echo = self.preset.compat.echoes_reasoning(carries_tools, thinking);
        let mut body = json!({
            "model": self.model,
            "messages": crate::messages::convert_with_tail(
                req.system,
                self.mid_system(),
                req.items,
                req.tail,
                echo,
                senses,
                withheld,
                budget,
            ),
            "stream": true,
            "stream_options": {"include_usage": true},
        });
        if carries_tools {
            body["tools"] = Value::Array(tools);
        }
        // A server we run reports the prompt being processed on the stream itself - llama.cpp's
        // `prompt_progress`, ignored by a door that does not know the field. A metered door is not
        // asked: the field means nothing there, and a strict one may refuse a body it did not expect.
        if self.self_hosted {
            body["return_progress"] = json!(true);
        }
        // The router's hint, and nothing more: a miss costs a re-prefill on a door we host and a
        // bill on a metered one. Which value it is - the session's or the instance's - is
        // [`Self::prompt_cache_key_value`]'s to say.
        if let Some(key) = self.prompt_cache_key_value() {
            body["prompt_cache_key"] = json!(key);
        }
        // A `thinking_locked` model (Kimi's K3.1 Pro) answers `disabled` with a 400, so there the
        // field is left out and the model's own default stands.
        if let Some(field) = self.preset.thinking_field
            && thinking
        {
            body[field] = json!({"type": "enabled"});
        } else if asked == Some(false) && self.preset.compat.may_switch_thinking_off(&self.model) {
            match self.preset.compat.thinking_off {
                ThinkingOff::Object => {
                    if let Some(field) = self.preset.thinking_field {
                        body[field] = json!({"type": "disabled"});
                    }
                }
                // Merged, never replaced: a request may already carry template kwargs from the
                // operator's sampling, and a second key must not throw the first away.
                ThinkingOff::TemplateKwarg(key) => {
                    let mut kwargs = body
                        .get("chat_template_kwargs")
                        .filter(|v| v.is_object())
                        .cloned()
                        .unwrap_or_else(|| json!({}));
                    kwargs[key] = json!(false);
                    body["chat_template_kwargs"] = kwargs;
                }
                ThinkingOff::Nothing => {}
            }
        }
        if req.json && self.preset.json_object() {
            body["response_format"] = json!({"type": "json_object"});
        }
        // On a budget door the level is a number the server applies after rendering, so the prompt
        // is the same at every level and `/effort` costs no re-prefill (R424). No level word goes
        // out unless the door pins one, and a pinned one never changes.
        if let Some(b) = self.preset.compat.effort_budget {
            if let (Some(l), Some(field)) = (b.pinned, self.preset.effort.and_then(|e| e.field)) {
                body[field] = json!(l.word());
            }
            if let Some(n) = self.preset.compat.effort_budget_tokens(asked, level) {
                body[crate::presets::REASONING_BUDGET_FIELD] = json!(n);
            }
        } else if thinking
            // A turn that switched thinking off has no effort to spend.
            && let Some(l) = level.filter(|l| *l != off)
            && let Some(field) = self.preset.effort.and_then(|e| e.field)
        {
            body[field] = json!(l.word());
        }
        if let Some(obj) = self.sampling.as_object() {
            for (k, v) in obj {
                body[k] = v.clone();
            }
        }
        // The request's cap is a ceiling the operator's sampling cannot lift: a cheap turn's
        // whole point is that it cannot run long.
        if let Some(n) = req.max_output_tokens {
            let set = body["max_tokens"].as_u64().unwrap_or(u64::MAX);
            body["max_tokens"] = json!(set.min(u64::from(n)));
        }
        let cap_field = self.preset.compat.max_tokens_field;
        if cap_field != "max_tokens"
            && let Some(cap) = body.as_object_mut().and_then(|o| o.remove("max_tokens"))
        {
            body[cap_field] = cap;
        }
        // Last, because it repairs the messages the conversion above produced: a door that requires
        // the field refuses a history in which an assistant message carries none - Kimi on every
        // call it must parse, DeepSeek on every turn while it thinks. Its own client's answer, and
        // this one's, is the empty string. A door that has TAUGHT us the rule with a 400 - a history
        // that arrived from another door - gets the field on every assistant turn from then on.
        let learned = thoughts == Thoughts::All
            || crate::messages::known_absent_thoughts(self.preset.name, &self.model);
        match self.preset.compat.fills_absent_thoughts(thinking) {
            _ if learned => crate::kimi::fill_every_absent_thought(&mut body),
            crate::presets::AbsentThoughts::EveryAssistant => {
                crate::kimi::fill_every_absent_thought(&mut body)
            }
            crate::presets::AbsentThoughts::ToolCalls => {
                crate::kimi::fill_absent_thoughts(&mut body)
            }
            crate::presets::AbsentThoughts::Nothing => {}
        }
        Ok(body)
    }
}

/// The origin of an endpoint address - `http://127.0.0.1:8080/v1/chat/completions` becomes
/// `http://127.0.0.1:8080` - which is where a llama-server's `/props` lives. `None` for anything
/// without a scheme and an authority, which is a door whose `/props` nobody can ask for.
pub(crate) fn origin_of(url: &str) -> Option<&str> {
    let (scheme, rest) = url.split_once("://")?;
    if scheme.is_empty() || !matches!(scheme, "http" | "https") {
        return None;
    }
    let end = rest.find('/').unwrap_or(rest.len());
    let authority = &rest[..end];
    if authority.is_empty() {
        return None;
    }
    Some(&url[..scheme.len() + 3 + end])
}

/// The SHAPE of a request that was refused: roles in order, which fields each message carries, and
/// how long they are. Never the content, because a log that quoted the conversation would be a
/// second copy of the transcript and every diagnosis this is for is answerable from the shape.
fn shape(body: &Value, bytes: usize) -> String {
    let mut out = String::new();
    let n_tools = body
        .get("tools")
        .and_then(Value::as_array)
        .map_or(0, Vec::len);
    out.push_str(&format!(
        "    {bytes} bytes, model={} tools={n_tools} stream={} top-level-keys=[{}]",
        body.get("model").and_then(Value::as_str).unwrap_or("?"),
        body.get("stream").and_then(Value::as_bool).unwrap_or(false),
        body.as_object()
            .map(|o| o.keys().cloned().collect::<Vec<_>>().join(" "))
            .unwrap_or_default(),
    ));
    let none: Vec<Value> = Vec::new();
    let msgs = body
        .get("messages")
        .and_then(Value::as_array)
        .unwrap_or(&none);
    out.push_str(&format!("\n    {} message(s):", msgs.len()));
    for (i, m) in msgs.iter().enumerate() {
        out.push_str(&format!("\n      [{i}] {}", one_message(m)));
    }
    out
}

/// The io failure under a transport error, when there is one: a deadline must stay a deadline for
/// a caller that branches on it, and a sentence is what it must not have to read.
fn io_kind(err: &ureq::Error) -> Option<std::io::ErrorKind> {
    match err {
        ureq::Error::Timeout(_) => Some(std::io::ErrorKind::TimedOut),
        ureq::Error::Io(e) => Some(e.kind()),
        _ => None,
    }
}

/// Whether an interrupted send is asked again. One retry covers the daemon's own Ctrl-C, and
/// a loop that never gives up re-posts the whole history once per interruption: billed, and none
/// of those streams is ever read, because the first answer ends the loop.
fn ask_again(err: &ureq::Error, retried: &mut u32) -> bool {
    if let ureq::Error::Io(e) = err
        && e.kind() == std::io::ErrorKind::Interrupted
        && *retried == 0
    {
        *retried = 1;
        return true;
    }
    false
}

/// One message of a [`shape`] dump. `absent` and `null` are different answers.
fn one_message(m: &Value) -> String {
    let mut bits = vec![format!(
        "{:<9}",
        m.get("role").and_then(Value::as_str).unwrap_or("?")
    )];
    for key in ["content", "reasoning_content"] {
        bits.push(match m.get(key) {
            None => format!("{key}=absent"),
            Some(Value::Null) => format!("{key}=null"),
            Some(Value::String(s)) => format!("{key}={}ch", s.chars().count()),
            // An array is the other shape `content` takes (multi-part); its length is
            // the fact, and its parts are content.
            Some(Value::Array(a)) => format!("{key}=array({})", a.len()),
            Some(_) => format!("{key}=?"),
        });
    }
    match m.get("tool_calls").and_then(Value::as_array) {
        None => bits.push("tool_calls=absent".into()),
        Some(calls) => {
            let ids: Vec<String> = calls
                .iter()
                .map(|c| {
                    c.get("id")
                        .and_then(Value::as_str)
                        .map(|s| s.chars().take(8).collect::<String>())
                        .unwrap_or_else(|| "no-id".into())
                })
                .collect();
            bits.push(format!("tool_calls={}[{}]", calls.len(), ids.join(" ")));
        }
    }
    if let Some(id) = m.get("tool_call_id").and_then(Value::as_str) {
        bits.push(format!(
            "tool_call_id={}",
            id.chars().take(8).collect::<String>()
        ));
    }
    bits.join(" ")
}

impl MessagesBackend for OpenAiProvider {
    fn caps(&self) -> BackendCaps {
        BackendCaps::METERED_API
    }

    fn name(&self) -> &str {
        self.preset.name
    }

    fn model(&self) -> &str {
        &self.model
    }

    /// The host the request goes to, derived from `self.url` itself, which is the very string
    /// the post uses, so this cannot name a host the request did not reach. No URL crate: every
    /// producer of this string writes `scheme://host[:port]/path`.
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

    fn progress_on_the_stream(&self) -> bool {
        self.self_hosted
    }

    fn answers_now(&self) -> bool {
        crate::reach::answers_now(&self.url)
    }

    /// The number [`Self::agent`] puts on the wire, clamp included.
    fn first_byte_deadline(&self) -> Option<Duration> {
        Some(self.first_byte.min(self.answer))
    }

    /// Double it and rebuild the agent, so the next post waits twice as long for a first byte:
    /// never shorter than the deadline that just expired, never past the answer budget or the
    /// ceiling the caller names.
    fn widen_first_byte(&mut self, at_most: Duration) -> Option<Duration> {
        let now = self.first_byte.min(self.answer);
        self.first_byte = now.saturating_mul(2).min(self.answer).min(at_most).max(now);
        self.agent = Self::agent(self.first_byte, self.answer);
        Some(self.first_byte)
    }

    /// A template kwarg is rendered by the server's chat template, and the darwin template prints
    /// its reasoning instructions at the top of the system block only while thinking is on.
    /// A budget door says false: its word for "do not think" is `reasoning_budget_tokens: 0`, which
    /// the server applies after rendering, so the prompt is unchanged and the cheap wake stays on.
    fn thinking_off_reshapes_the_prompt(&self) -> bool {
        matches!(
            self.preset.compat.thinking_off,
            crate::presets::ThinkingOff::TemplateKwarg(_)
        )
    }

    /// The body [`Self::complete`] would post, from [`Self::body_for`] — the same builder, with the
    /// arguments a first attempt uses. This is what R412's cache probe is asked with, and the whole
    /// point is that it is not a reconstruction: `messages`, `tools`, the reasoning-effort kwargs
    /// and the router's `prompt_cache_key` all decide which replica answers and how much of the
    /// prompt it still holds, so a body that drifted would report a cache nobody is going to hit.
    ///
    /// **One difference, and it is the server's own rule.** `POST /v1/cache/probe` refuses a prompt
    /// that carries media with a 400 (a picture's token count depends on its own preprocessing, so a
    /// count would be a guess — `docs/HARNESS-HINTS.md` in the llama.cpp fork). A conversation with
    /// one picture in it therefore had no answer at all: the probe 400'd and the session read
    /// `Unknown` on every restart (R470 — mac1, where the request and the probe were the same body
    /// but only the request was served). The probe is asked with that body with each picture NAMED
    /// in place, the way a door that cannot see pictures is told, so the bytes are the round's own up
    /// to its first picture — which is the deepest prefix a restore could reuse anyway, since the
    /// real prompt diverges there too.
    fn probe_body(&self, req: &TurnRequest<'_>) -> Option<String> {
        let withheld = crate::messages::withholds(
            req.items.iter().chain(req.tail.iter()),
            PROBE_WITHHOLDS_PICTURES,
        );
        self.body_for(
            req,
            self.senses(req),
            crate::messages::Withheld::because(&withheld),
            self.budget,
            Thoughts::Door,
        )
        .ok()
        .map(|v| v.to_string())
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
            eprintln!("  {note}");
            if let Some(notes) = &self.notes {
                notes(Heard::RefusedImages, note.clone());
            }
        }
        let senses = self.senses(req);
        let eyes = senses.eyes;
        // What this request may carry: the operator's cap (`[provider] max_images`), narrowed to the
        // ceiling this session has already learned this door answers at. Without that, every turn
        // met the same refusal with the same 51 pictures and only the retry dropped to 25.
        let budget = self.budget.tightened(crate::messages::learned_picture_cap(
            self.preset.name,
            &self.model,
        ));
        let first = self.round(
            req,
            on_delta,
            senses,
            crate::messages::Withheld::nothing(),
            budget,
            Thoughts::Door,
        );
        // A refusal is read off the wire, never assumed: the status is 400 and the request ACTUALLY
        // carried a picture. Two different refusals answer that shape and they are two different
        // facts. The compaction takes these paths too, which is why they exist.
        let Err(BackendError::Refused {
            status: 400,
            body: why,
            ..
        }) = &first
        else {
            return first;
        };
        // A refusal that names `reasoning_content` is the door refusing the CONVERSATION's shape, and
        // it is the one refusal a switch between doors earns: the history was built where that field
        // was not this door's business, so on every later turn the assistant messages carry it - the
        // thought where this session has it, the empty string where it does not. The re-render is the
        // point: the same call through `body_for` with the rule learned, once, and said.
        if crate::messages::reasoning_refusal(why)
            && !crate::messages::known_absent_thoughts(self.preset.name, &self.model)
        {
            // Kept, so this door renders that shape from the next request on; a thread with no
            // session's marks remembers nothing, and the retry happens from the flag either way.
            crate::messages::mark_absent_thoughts(self.preset.name, &self.model);
            let said = format!(
                "{} refused this conversation's shape (the provider said: {why}). The history was \
                 built on another door, so every assistant message now carries \
                 `reasoning_content` - empty where this session recorded no thought - and the \
                 round went again once. This daemon sends this model that shape from now on.",
                self.model
            );
            eprintln!("  {said}");
            if let Some(notes) = &self.notes {
                notes(Heard::Reasoning, said);
            }
            return self.round(
                req,
                on_delta,
                senses,
                crate::messages::Withheld::nothing(),
                budget,
                Thoughts::All,
            );
        }
        // A refused DOCUMENT is its own fact and comes next: the model may see perfectly well and
        // simply take no PDF, and the retry that answers it sends the same file's text instead.
        if senses.takes_pdfs()
            && crate::messages::carries_documents(req.items.iter().chain(req.tail.iter()))
            && crate::messages::document_refusal(why)
        {
            if crate::messages::mark_no_pdf(self.preset.name, &self.model) {
                let said = format!(
                    "{} refused a PDF (the provider said: {why}). Documents are now sent to it as \
                     their extracted text, and this daemon will not send this model another \
                     document.",
                    self.model
                );
                eprintln!("  {said}");
                if let Some(notes) = &self.notes {
                    notes(Heard::RefusedImages, said);
                }
            }
            // One retry, never a ladder: a second refusal is the answer, and it comes back from
            // this call as the first one did.
            let text_only = crate::messages::Senses {
                eyes,
                pdf_why: Some("the provider refused a PDF for this model"),
            };
            return self.round(
                req,
                on_delta,
                text_only,
                crate::messages::Withheld::nothing(),
                budget,
                Thoughts::Door,
            );
        }
        let carried = crate::messages::carries_pictures(req.items.iter().chain(req.tail.iter()));
        if !eyes.takes_images() || !carried {
            return first;
        }
        // The first refusal: the MODEL takes text only. The model is marked for the rest of this
        // daemon, the operator is told once, and the same request goes again with placeholders.
        // One retry, never a ladder: a second refusal is the answer.
        if crate::messages::text_only_refusal(why) {
            if crate::messages::mark_text_only(self.preset.name, &self.model) {
                let said = format!(
                    "{} refused an image; images are now sent to it as placeholders (the provider \
                     said: {why}). The request went again without them, and this daemon will not \
                     send this model another picture.",
                    self.model
                );
                // The daemon's log first: a session may have no head attached, and this is the
                // line that says why every later request carries placeholders.
                eprintln!("  {said}");
                if let Some(notes) = &self.notes {
                    notes(Heard::RefusedImages, said);
                }
            }
            return self.round(
                req,
                on_delta,
                crate::messages::Senses::of(crate::messages::Eyes::TextOnly(&self.model)),
                crate::messages::Withheld::nothing(),
                budget,
                Thoughts::Door,
            );
        }
        // The pictures this request actually carried: the one number a picture refusal is about.
        let sent = crate::messages::sent_pictures(req.items.iter().chain(req.tail.iter()), budget);
        // A refusal that NAMES the count it stops at - a llama.cpp server over its
        // `--vision-max-images`, which rejects the WHOLE request rather than dropping what does not
        // fit - carries its own fix. The door has said the number, so this is not a guess: keep it
        // for this session, say it once, and go again once at exactly that many.
        if let Some(cap) = crate::messages::picture_cap_refusal(why)
            && sent > cap as usize
        {
            let said = format!(
                "{} refused a request carrying {sent} picture(s): it takes at most {cap}. The \
                 provider said: {why}. This daemon sends this model at most {cap} pictures a request \
                 from now on, naming the older ones instead of sending them; this request went again \
                 once with the newest {cap}.",
                self.model
            );
            eprintln!("  {said}");
            if let Some(notes) = &self.notes {
                notes(Heard::RefusedImages, said);
            }
            crate::messages::mark_picture_cap(self.preset.name, &self.model, cap);
            return self.round(
                req,
                on_delta,
                senses,
                crate::messages::Withheld::nothing(),
                budget.tightened(Some(cap)),
                Thoughts::Door,
            );
        }
        // A code that names no field, on a request carrying pictures: the one guess left is that the
        // pictures are what it would not take. One retry at HALF of what went - the only number the
        // refusal could be about - and if that is answered, the number is KEPT for this session, so
        // the next turn starts there instead of sending the refused count again.
        if crate::messages::generic_parameter_refusal(why) && sent > 0 {
            let tighter = budget.half_of(sent);
            let kept = tighter.images.unwrap_or_default();
            let said = format!(
                "{} refused the request with a generic parameter error (the provider said: {why}), \
                 and it carried {sent} picture(s). That names no field, so this is a GUESS: it goes \
                 again once with {kept} - the newest - and the other {} named instead of sent. The \
                 refusal's own body is in this session's `model-refusals.jsonl`.",
                self.model,
                sent.saturating_sub(kept)
            );
            eprintln!("  {said}");
            if let Some(notes) = &self.notes {
                notes(Heard::RefusedImages, said);
            }
            let second = self.round(
                req,
                on_delta,
                senses,
                crate::messages::Withheld::nothing(),
                tighter,
                Thoughts::Door,
            );
            // Answered at the smaller number: that is the ceiling this session keeps, so the NEXT
            // turn starts there instead of sending the refused count again and halving once more.
            if second.is_ok()
                && let Some(n) = tighter.images
                && crate::messages::mark_picture_cap(self.preset.name, &self.model, n as u32)
            {
                let kept_said = format!(
                    "{} answered the retry with {n} picture(s), so this session sends it at most \
                     {n} from now on and names the rest.",
                    self.model
                );
                eprintln!("  {kept_said}");
                if let Some(notes) = &self.notes {
                    notes(Heard::RefusedImages, kept_said);
                }
            }
            return second;
        }
        // The second refusal is a different fact: the PICTURE is what it would not take. Answering
        // it with a text-only mark would withhold every picture this model was sent, so the marks go
        // against the pictures and nothing is recorded until the retry answers.
        if !crate::messages::picture_refusal(why) {
            return first;
        }
        let pictures: Vec<String> =
            crate::messages::pictures(req.items.iter().chain(req.tail.iter()))
                .into_iter()
                .map(String::from)
                .collect();
        if pictures.is_empty() {
            return first;
        }
        let trying: Vec<(String, String)> = pictures
            .iter()
            .map(|d| (crate::messages::picture_key(d), why.clone()))
            .collect();
        let second = self.round(
            req,
            on_delta,
            senses,
            crate::messages::Withheld::trying(&trying),
            budget,
            Thoughts::Door,
        );
        let said = match &second {
            Ok(_) => {
                // Learned: every picture the refused request carried is recorded against its own
                // bytes, so no later turn earns this 400 again. The unit is the request, because a
                // good picture beside a bad one is withheld with it, which is the smaller loss.
                let mut fresh = 0;
                for d in &pictures {
                    if crate::messages::mark_bad_picture(d, why) {
                        fresh += 1;
                    }
                }
                format!(
                    "{} refused {} picture(s) (the provider said: {why}). The request went again \
                     with them named instead of sent and was answered; this daemon will not send \
                     those bytes again{}. The pictures themselves are unchanged on disk.",
                    self.model,
                    pictures.len(),
                    if fresh == 0 {
                        " — they were already known"
                    } else {
                        ""
                    }
                )
            }
            Err(BackendError::Refused { body, .. }) => format!(
                "{} refused a picture (the provider said: {why}), and refused the request again \
                 with every picture in it withheld (the provider said: {body}). Nothing has been \
                 recorded against the pictures: the second refusal may be about something else, \
                 and the next turn will try them again.",
                self.model
            ),
            Err(e) => format!(
                "{} refused a picture (the provider said: {why}), and the retry without pictures \
                 failed before the provider answered: {e}",
                self.model
            ),
        };
        // One notice, on both paths, and it says what actually happened rather than what was
        // attempted. The daemon's log first: a session may have no head attached.
        eprintln!("  {said}");
        if let Some(notes) = &self.notes {
            notes(Heard::RefusedImages, said);
        }
        second
    }
}

impl OpenAiProvider {
    /// One attempt at the wire: build the body for `eyes`, post it, stream the answer. Split out
    /// because the refusal path takes the round again, and a non-2xx status returns before a byte
    /// of the body is read as a stream, which is what makes the retry safe.
    fn round(
        &self,
        req: &TurnRequest<'_>,
        on_delta: &mut dyn FnMut(&Delta) -> StreamFlow,
        senses: crate::messages::Senses<'_>,
        withheld: crate::messages::Withheld<'_>,
        budget: crate::budget::Budget,
        thoughts: Thoughts,
    ) -> Result<Completion, BackendError> {
        let body = self.body_for(req, senses, withheld, budget, thoughts)?;
        // Serialised once and kept, so a refusal can say how large the request was
        // without paying for a second pass over a body that may be megabytes.
        let payload = body.to_string();
        let started = Instant::now();
        // A signal is not the provider failing: the answer bound makes this wait a timed read,
        // and a timed read ends with `EINTR` when the daemon's own Ctrl-C arrives. Nothing of the
        // answer has been read, so ask again rather than report a signal as an unreachable model.
        // The exchange runs on a thread of its own, and this one waits in beats: a server that says
        // nothing for minutes must not leave the round deaf to a stop or a `/models now`.
        let (agent, url) = (self.agent.clone(), self.url.clone());
        // A door the operator runs may carry no key at all: then no authorization header goes,
        // because an empty `Bearer` is still a header a proxy in front of the server reads.
        let auth = self
            .creds
            .has_key()
            .then(|| format!("Bearer {}", self.creds.key));
        let client_gate = self.preset.compat.client_gate;
        // A router in front of a fleet of the same weights reads the session from EITHER half of the
        // wire - its `session_key` takes the `x-session-id` header first and the body's
        // `prompt_cache_key` second - and a body a proxy rewrites keeps its headers. The header is
        // the door's own answer ([`Self::session_header_value`]), not the body's: a door we host
        // names itself on every request, even one whose cache key the operator turned off, and a
        // door we do not host says nothing. Without the header a conversation whose body key was
        // lost is placed by round-robin, and the turn lands on a replica that holds none of its
        // prefix: a full re-prefill of a prompt the other replica already had warm.
        let session_id = self.session_header_value().map(str::to_string);
        let cls = self.class.clone();
        // Read once per request, so a retry carries the claim it began with: which of a replica's
        // queues this joins - a person is waiting on it, or nobody is.
        let claim = self.priority_claim();
        // A door we host may need far longer for its first byte than the number `agent` was built
        // with, and the request says so itself: the server can be reading a prompt it has taken.
        let agent_head = self.first_byte.min(self.answer);
        let head = self.head_deadline(payload.len());
        let sent = payload.clone();
        let resp = off_thread(on_delta, move || {
            let mut retried = 0u32;
            loop {
                let mut posted = agent
                    .post(&url)
                    .header("Content-Type", "application/json")
                    .header("Accept", "text/event-stream");
                if let Some(a) = &auth {
                    posted = posted.header("Authorization", a);
                }
                // An endpoint that admits clients by name must be told ours, and never another
                // agent's: Moonshot documents a rewritten User-Agent as a violation.
                if client_gate {
                    posted = posted.header("User-Agent", crate::kimi::USER_AGENT);
                }
                if let Some(id) = &session_id {
                    posted = posted.header("X-Session-Id", id.as_str());
                }
                // `x-request-class` is the journal's `class` field on the far side
                // (`llama-router/src/proxy.rs`): the only way an operator can tell a session's own
                // turn from a guard or a suggestion after the fact, and until now nothing in this
                // tree ever sent it, so every row of that journal was anonymous.
                if let Some(c) = &cls {
                    posted = posted.header("x-request-class", c.as_str());
                }
                // `X-Llama-Priority`: the replica's queues, not its journal. A request with no header
                // counts as interactive on the server, so a side call has to say `batch` out loud.
                if let Some(p) = claim {
                    posted = posted.header("X-Llama-Priority", p.word());
                }
                // The one case a request carries its own deadline: a cold prefill of a long prompt
                // is slow, and expiring on it re-posts the prompt and starts that work again.
                let posted = if head > agent_head {
                    posted.config().timeout_recv_response(Some(head)).build()
                } else {
                    posted
                };
                match posted.send(sent.as_bytes()) {
                    Ok(resp) => break Ok(resp),
                    Err(e) if ask_again(&e, &mut retried) => {}
                    Err(e) => {
                        break Err(BackendError::unreachable(e.to_string(), io_kind(&e)));
                    }
                }
            }
        })??;
        let status = resp.status().as_u16();
        // Every header the answer carried, read before the body consumes the response: the
        // provider's own `Retry-After` is one of them, and a refusal's record keeps them all.
        let headers = crate::refusals::headers_of(resp.headers());
        // The provider's own `Retry-After`, the only form of *when may I come back* a caller may
        // sleep on: seconds, and nothing to parse in a prose answer.
        let retry_after = headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case("retry-after"))
            .and_then(|(_, v)| v.trim().parse::<u64>().ok());
        if !(200..300).contains(&status) {
            let text = resp
                .into_body()
                .read_to_string()
                .unwrap_or_else(|e| format!("(unreadable body: {e})"));
            let parsed: Option<Value> = serde_json::from_str(&text).ok();
            let message = parsed
                .as_ref()
                .and_then(|v| {
                    v.get("error")
                        .and_then(|e| e.get("message").or(Some(e)))
                        .map(|m| {
                            m.as_str()
                                .map(String::from)
                                .unwrap_or_else(|| m.to_string())
                        })
                })
                .unwrap_or_else(|| text.clone());
            // The provider's own CODE, kept beside its message: taking only the message throws away
            // the one machine-readable word in the refusal, so a 429 whose code names an unpaid
            // account reaches the retry policy as prose that matches nothing in its money list.
            let message = match parsed
                .as_ref()
                .and_then(|v| v.get("error").and_then(|e| code_text(e.get("code")?)))
            {
                Some(code) if !message.contains(&code) => format!("{message} ({code})"),
                _ => message,
            };
            // What a 403 from the coding plan most often is, said where the operator reads the
            // refusal: the body may name nothing at all.
            let message = match crate::kimi::explain_a_403(&self.preset.compat, status) {
                Some(note) => format!("{message} — {note}"),
                None => message,
            };
            // The refusal as the wire gave it, kept before the projection above loses it: a
            // provider's code names no field, so the body is the only thing that says which
            // parameter was objected to. What was SENT goes as its shape, never as its content.
            let what_was_sent = shape(&body, payload.len());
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
                    shape: Some(what_was_sent),
                    budget,
                },
            );
            // A 500 whose body is the server's own template refusing the conversation's shape is a
            // fact about THIS DOOR, not about this request: nothing in it will change by being sent
            // again. The door is flipped to `as_user` for the rest of the daemon's life - the next
            // request on it puts a system message after the first into a user turn - and the
            // operator is told ONCE, in the server's own words. `flip` answers whether this call is
            // what learned it, which is what makes it once.
            if (500..600).contains(&status)
                && letibot_http::retry::Policy::names_a_template_exception(&message)
                && crate::mid_system::flip(self.preset.name)
                && let Some(note) = &self.notes
            {
                note(
                    Heard::MidSystem,
                    format!(
                        "{} refused a system message after the start of the conversation ({status}: \
                         {message}). Until this daemon restarts, a later system message on this \
                         door goes as a user turn instead - the shape its own chat template takes \
                         - and the request is not sent again as it was: the same conversation \
                         renders the same way every time. Set mid_system in [provider.{}] to say \
                         this in the file rather than wait for a refusal.",
                        self.preset.name, self.preset.name
                    ),
                );
            }
            return Err(BackendError::Refused {
                status,
                body: message,
                retry_after,
            });
        }
        // An OPEN stream's own silence bound, not the first byte's: the wait for a first byte on a
        // door we host is minutes, and a stream that stopped mid-answer is dead in a minute.
        let lines = lines_off_thread(silent_body(
            resp.into_body().into_reader(),
            self.stream_silence.min(self.answer),
        ));
        let mut acc = Accumulator::default();
        let mut aborted = false;
        // The last `completion_tokens` a chunk carried: the exact count, said once per change.
        let mut usage_tokens: Option<u64> = None;
        // Whether the provider said the stream was over. A socket that closes cleanly after half an
        // answer looks exactly like a finished one, so the absence of this has to be a failure.
        let mut ended = false;
        loop {
            let line = match lines.recv_timeout(BEAT) {
                Ok(Some(line)) => line,
                Ok(None) | Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                    if on_delta(&Delta::Idle) == StreamFlow::Stop {
                        aborted = true;
                        break;
                    }
                    continue;
                }
            };
            let line = line.map_err(|e| {
                BackendError::unreachable(format!("mid-stream: {e}"), Some(e.kind()))
            })?;
            let Some(data) = line.strip_prefix("data:") else {
                continue;
            };
            let data = data.trim();
            if data == "[DONE]" {
                ended = true;
                break;
            }
            let chunk: Value = serde_json::from_str(data)
                .map_err(|e| BackendError::Malformed(format!("{e} in chunk {data}")))?;
            // The headers carried a 200 before this byte, so an `{"error":…}` chunk is the only
            // place a mid-stream refusal can arrive; dropped, it left a half answer standing.
            if let Some(refusal) = in_band_refusal(&chunk, status, retry_after) {
                return Err(refusal);
            }
            let mut deltas = acc.absorb(&chunk);
            // Read outside `absorb`: its callers count deltas, and a usage count is not a delta.
            if let Some(n) = usage_generated(&chunk)
                && usage_tokens != Some(n)
            {
                usage_tokens = Some(n);
                deltas.push(Delta::Usage { generated: n });
            }
            for d in deltas {
                if on_delta(&d) == StreamFlow::Stop {
                    aborted = true;
                    break;
                }
            }
            if aborted {
                break;
            }
        }
        if aborted {
            return Err(BackendError::Aborted);
        }
        if !ended && acc.finish.is_none() {
            // A half answer is not an answer: recorded as `Stop` with zero usage it was billed as
            // nothing and shown as if the model had finished the thought.
            return Err(BackendError::unreachable(
                format!(
                    "the stream closed without `[DONE]` or a finish_reason after {} character(s) of \
                     answer and {} tool call(s), so what arrived is a fragment",
                    acc.text.chars().count() + acc.reasoning.chars().count(),
                    acc.calls.len()
                ),
                None,
            ));
        }
        if let Some(d) = acc.flush()
            && on_delta(&d) == StreamFlow::Stop
        {
            return Err(BackendError::Aborted);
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
}

/// A stream chunk's `completion_tokens` from its own usage object: at the top level, or inside a
/// choice as Kimi sends it. `None` when no usage reached this chunk.
fn usage_generated(chunk: &Value) -> Option<u64> {
    let n = |u: &Value| u.get("completion_tokens").and_then(Value::as_u64);
    if let Some(n) = chunk.get("usage").filter(|u| !u.is_null()).and_then(n) {
        return Some(n);
    }
    chunk
        .get("choices")
        .and_then(Value::as_array)?
        .iter()
        .find_map(|c| c.get("usage").filter(|u| !u.is_null()).and_then(n))
}

/// The refusal a provider sends INSIDE its stream, which has no status of its own: the response's
/// is `200` because the headers went out first. `None` for a chunk that is not an error.
/// A refusal's `code`, string or number: GLM writes `"1302"`, and a number must not be dropped.
fn code_text(c: &Value) -> Option<String> {
    c.as_str()
        .map(str::to_string)
        .or_else(|| c.as_u64().map(|n| n.to_string()))
}

fn in_band_refusal(chunk: &Value, status: u16, retry_after: Option<u64>) -> Option<BackendError> {
    let err = chunk.get("error")?;
    let message = err
        .as_str()
        .map(String::from)
        .or_else(|| {
            err.get("message")
                .map(|m| m.as_str().map_or_else(|| m.to_string(), String::from))
        })
        .unwrap_or_else(|| err.to_string());
    // The provider's own code, for the reason the non-2xx arm keeps it: it is the one
    // machine-readable word in a refusal, and a quota is read off it.
    let message = match err.get("code").and_then(code_text) {
        Some(code) if !message.contains(&code) => format!("{message} ({code})"),
        _ => message,
    };
    // The status the chunk names when it names one, and the response's otherwise. Both are the
    // provider's own numbers; neither is invented here.
    let code = err
        .get("code")
        .and_then(Value::as_u64)
        .or_else(|| err.get("status").and_then(Value::as_u64))
        .and_then(|n| u16::try_from(n).ok())
        .filter(|n| (400..600).contains(n))
        .unwrap_or(status);
    Some(BackendError::Refused {
        status: code,
        body: message,
        retry_after,
    })
}

/// What the deltas build up, and the last chunk's usage.
#[derive(Default)]
struct Accumulator {
    text: String,
    /// Bytes of `text` already sent as `Delta::Text`. The rest may be call markup, held until
    /// the stream says whether calls came with it.
    shown: usize,
    reasoning: String,
    calls: Vec<(String, String, String)>, // (id, name, arguments) by index
    finish: Option<Finish>,
    usage: Option<Value>,
    /// The model the provider says it used, read off the stream. Names may be aliases, so the
    /// request name is a wish and this is the fact that cost is priced by. `None` when the
    /// provider sends no `model` field, and then the requested name is used.
    model: Option<String>,
}

impl Accumulator {
    /// One SSE chunk → the deltas it carries, in order.
    fn absorb(&mut self, chunk: &Value) -> Vec<Delta> {
        let mut out = Vec::new();
        // Before the `choices` check below, deliberately: the served model rides on every chunk,
        // including the usage-only one that carries no choices, so reading it after that `return`
        // would miss exactly the chunk that matters most.
        if let Some(m) = chunk.get("model").and_then(|v| v.as_str())
            && !m.is_empty()
        {
            self.model = Some(m.to_string());
        }
        if let Some(u) = chunk.get("usage").filter(|u| !u.is_null()) {
            self.usage = Some(u.clone());
        }
        // A server we run answers `return_progress` with the prompt's own counters on the stream
        // (`{total, cache, processed, time_ms}`), on a chunk that carries no text at all. Read
        // before the choices loop because it is a fact about the CHUNK, not about one choice.
        if let Some(p) = chunk.get("prompt_progress").filter(|p| !p.is_null()) {
            let n = |k: &str| p.get(k).and_then(Value::as_u64).unwrap_or(0);
            out.push(Delta::Progress {
                total: n("total"),
                cache: n("cache"),
                processed: n("processed"),
            });
        }
        let Some(choices) = chunk.get("choices").and_then(|c| c.as_array()) else {
            return out;
        };
        for choice in choices {
            // Kimi may put the whole usage object inside a CHOICE of its last chunk rather than at
            // the top level, and a reader that looks only above `choices` bills that turn as free.
            if let Some(u) = choice.get("usage").filter(|u| !u.is_null()) {
                self.usage = Some(u.clone());
            }
            if let Some(fr) = choice.get("finish_reason").and_then(|f| f.as_str()) {
                self.finish = Some(match fr {
                    "stop" => Finish::Stop,
                    "length" => Finish::Length,
                    "tool_calls" => Finish::ToolCalls,
                    other => Finish::Other(other.to_string()),
                });
            }
            let Some(delta) = choice.get("delta") else {
                continue;
            };
            // One `let` chain rather than `if let` inside `if`: edition 2024 allows it, and the
            // nested shape is `clippy::collapsible_if`, which would fail the gate.
            if let Some(t) = delta.get("reasoning_content").and_then(|v| v.as_str())
                && !t.is_empty()
            {
                self.reasoning.push_str(t);
                out.push(Delta::Reasoning(t.to_string()));
            }
            if let Some(t) = delta.get("content").and_then(|v| v.as_str())
                && !t.is_empty()
            {
                self.text.push_str(t);
                let held = call_markup::start(&self.text[self.shown..])
                    .map_or(self.text.len(), |at| self.shown + at);
                if held > self.shown {
                    out.push(Delta::Text(self.text[self.shown..held].to_string()));
                    self.shown = held;
                }
            }
            if let Some(calls) = delta.get("tool_calls").and_then(|v| v.as_array()) {
                for c in calls {
                    let index = c.get("index").and_then(|i| i.as_u64()).unwrap_or(0) as usize;
                    while self.calls.len() <= index {
                        self.calls
                            .push((String::new(), String::new(), String::new()));
                    }
                    let id = c.get("id").and_then(|v| v.as_str()).map(String::from);
                    let name = c
                        .get("function")
                        .and_then(|f| f.get("name"))
                        .and_then(|v| v.as_str())
                        .map(String::from);
                    let args = c
                        .get("function")
                        .and_then(|f| f.get("arguments"))
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_string();
                    let slot = &mut self.calls[index];
                    if let Some(id) = &id {
                        slot.0 = id.clone();
                    }
                    if let Some(name) = &name {
                        slot.1.push_str(name);
                    }
                    slot.2.push_str(&args);
                    out.push(Delta::ToolCall {
                        index,
                        id,
                        name,
                        arguments: args,
                    });
                }
            }
        }
        out
    }

    fn has_calls(&self) -> bool {
        self.calls.iter().any(|(_, name, _)| !name.is_empty())
    }

    /// The held tail as one last delta when no call came: then it was prose after all.
    fn flush(&mut self) -> Option<Delta> {
        if self.has_calls() || self.shown == self.text.len() {
            return None;
        }
        let rest = self.text[self.shown..].to_string();
        self.shown = self.text.len();
        Some(Delta::Text(rest))
    }

    fn finish(
        self,
        model: &str,
        creds: &Credentials,
        wall_ms: u64,
        preset: &'static crate::presets::Preset,
        catalogue: &crate::catalogue::Catalogue,
    ) -> Completion {
        let u = self.usage.as_ref();
        let get = |k: &str| {
            u.and_then(|u| u.get(k))
                .and_then(|v| v.as_u64())
                .unwrap_or(0)
        };
        let prompt_tokens = get("prompt_tokens");
        let generated_tokens = get("completion_tokens");
        // DeepSeek: prompt_cache_hit_tokens; OpenAI-shaped: prompt_tokens_details.cached_tokens.
        let cached_tokens = u
            .and_then(|u| u.get("prompt_cache_hit_tokens"))
            .and_then(|v| v.as_u64())
            .or_else(|| {
                u.and_then(|u| u.get("prompt_tokens_details"))
                    .and_then(|d| d.get("cached_tokens"))
                    .and_then(|v| v.as_u64())
            })
            .unwrap_or(0);
        // The operator's file first, then the catalogue, and the key is the SERVER's name: asking
        // for one model can be answered by another, so pricing the request bills the wrong rates.
        // Unpriced stays the answer when neither has it, since unpriced and free are different.
        let billed = self.model.as_deref().unwrap_or(model);
        let micros_usd = creds
            .prices
            .get(billed)
            .copied()
            .or_else(|| {
                catalogue
                    .model(preset.catalogue_id, billed)
                    .and_then(|m| m.prices)
            })
            .map(|p| p.micros(prompt_tokens, cached_tokens, generated_tokens));
        let tool_calls: Vec<ToolCall> = self
            .calls
            .into_iter()
            .filter(|(_, name, _)| !name.is_empty())
            .map(|(id, name, arguments)| ToolCall {
                // A server that named the call is echoed back by that name; one that did not gets a
                // minted id, so two turns cannot both claim `call_0`.
                id: if id.is_empty() {
                    letibot_transcript::mint_call_id()
                } else {
                    id
                },
                name,
                arguments,
            })
            .collect();
        // The server's echo of the calls it parsed is not words the model said: kept, it is
        // re-sent as content beside the same calls.
        let text = if tool_calls.is_empty() {
            self.text
        } else {
            call_markup::strip(&self.text).to_string()
        };
        Completion {
            text,
            reasoning: self.reasoning,
            tool_calls,
            finish: self.finish.unwrap_or(Finish::Stop),
            cost: TurnCost {
                meter: Meter::Metered,
                prompt_tokens,
                cached_tokens,
                generated_tokens,
                wall_ms,
                micros_usd,
            },
            raw_usage: u.map(|u| u.to_string()),
            // Plain text: this API signs nothing, so its reasoning is all the row needs.
            thoughts: Vec::new(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One interruption is asked again and the second is not. A loop with no counter sends the
    /// whole prompt again for every signal that lands, so a held Ctrl-C bills N completions whose
    /// streams nobody reads. The rule is the whole of the bound, so the rule is what is asserted.
    #[test]
    fn an_interrupted_send_is_asked_again_once() {
        let interrupted = ureq::Error::Io(std::io::Error::new(
            std::io::ErrorKind::Interrupted,
            "EINTR",
        ));
        let mut retried = 0;
        assert!(
            ask_again(&interrupted, &mut retried),
            "the daemon's own Ctrl-C is not the provider failing"
        );
        assert!(
            !ask_again(&interrupted, &mut retried),
            "a second interruption is a storm, and re-posting for it is a duplicate completion"
        );
        // Any other transport failure is the provider being unreachable on the first attempt.
        let down = ureq::Error::Io(std::io::Error::other("connection refused"));
        let mut fresh = 0;
        assert!(!ask_again(&down, &mut fresh));
    }

    /// A door with the given hosting and nowhere to call: this is about the bound, not a request.
    fn door(hosted: bool) -> OpenAiProvider {
        OpenAiProvider::new(
            &crate::presets::OPENAI,
            Some("darwin-180b"),
            Credentials {
                key: "k".into(),
                from: "test".into(),
                prices: Default::default(),
                url: None,
            },
        )
        .with_self_hosted(hosted)
        .with_first_byte(Duration::from_secs(60))
    }

    /// The head bound for a door we host grows with the prompt the request carries, is capped by
    /// the answer's budget, and is the operator's number and nothing else on a metered door.
    #[test]
    fn a_cold_prefill_on_a_door_we_host_is_bounded_by_its_prompt() {
        let hosted = door(true);
        let cold = hosted.head_deadline(92_000 * PROMPT_BYTES_PER_TOKEN as usize);
        assert!(
            cold >= Duration::from_secs(200) && cold <= Duration::from_secs(240),
            "a 92k-token prompt on a door we host is bounded at {cold:?}: that is minutes, and a \
             cold prefill measured tonight is 65 s of it"
        );
        assert_eq!(
            hosted.head_deadline(1024),
            Duration::from_secs(60),
            "a short prompt keeps the configured first byte - the bound only ever grows"
        );
        assert_eq!(
            hosted.head_deadline(4_000_000),
            Duration::from_secs(600),
            "and never past the answer's own budget"
        );
        assert_eq!(
            door(false).head_deadline(4_000_000),
            Duration::from_secs(60),
            "a door we do not host is not held to our box's speed"
        );
    }

    /// The refused-request dump says what a diagnosis needs and leaks nothing: the distinctions a
    /// theory turns on (absent against present-and-null, character counts, role order, truncated
    /// call ids) and never the conversation.
    #[test]
    fn the_refused_request_shape_says_what_is_needed_and_leaks_nothing() {
        let body = json!({
            "model": "deepseek-flash",
            "stream": true,
            "messages": [
                {"role": "system", "content": "SECRET-SYSTEM-TEXT"},
                {"role": "user", "content": "SECRET-OPERATOR-WORDS"},
                {"role": "assistant", "content": Value::Null,
                 "reasoning_content": "SECRET-THINKING",
                 "tool_calls": [{"id": "call_abcdefghijkl", "type": "function",
                                 "function": {"name": "read", "arguments": "{}"}}]},
                {"role": "tool", "tool_call_id": "call_abcdefghijkl", "content": "SECRET-PAYLOAD"},
                // No reasoning_content key at all, which is NOT the same as an empty one.
                {"role": "assistant", "content": "ok"},
            ],
        });
        let dump = shape(&body, 4242);

        // The size, and the top-level facts.
        assert!(dump.contains("4242 bytes"), "{dump}");
        assert!(dump.contains("tools=0"), "{dump}");
        assert!(dump.contains("5 message(s)"), "{dump}");

        // Roles, in order.
        for (i, role) in ["system", "user", "assistant", "tool", "assistant"]
            .iter()
            .enumerate()
        {
            assert!(
                dump.contains(&format!("[{i}] {role}")),
                "message {i} should be a {role}: {dump}"
            );
        }

        // Absent, null and an exact length are three different answers, and the difference is why
        // this is not a summary. The figures are counted from the literals above rather than
        // guessed: a length assertion loose enough to pass for the wrong string is not one.
        assert!(dump.contains("content=null"), "a null content: {dump}");
        assert!(
            dump.contains("reasoning_content=absent"),
            "a missing key: {dump}"
        );
        assert!(dump.contains("content=18ch"), "the system text: {dump}");
        assert!(
            dump.contains("content=21ch"),
            "the operator's words: {dump}"
        );
        assert!(
            dump.contains("reasoning_content=15ch"),
            "the thinking: {dump}"
        );
        assert!(dump.contains("content=14ch"), "the payload: {dump}");
        assert!(dump.contains("content=2ch"), "the short one: {dump}");

        // The call, truncated, and the result that answers it.
        assert!(dump.contains("tool_calls=1[call_abc]"), "{dump}");
        assert!(dump.contains("tool_call_id=call_abc"), "{dump}");

        // And nothing else. Every secret above is absent.
        for secret in [
            "SECRET-SYSTEM-TEXT",
            "SECRET-OPERATOR-WORDS",
            "SECRET-THINKING",
            "SECRET-PAYLOAD",
        ] {
            assert!(
                !dump.contains(secret),
                "the dump quoted content ({secret}): {dump}"
            );
        }
    }

    /// A server that echoes the DSML block as `content` beside the `tool_calls` it parsed: the
    /// stream never shows the markup, the opener split across chunks included, and the row keeps
    /// only the words before it.
    #[test]
    fn dsml_echoed_beside_calls_is_held_and_dropped() {
        let creds = Credentials {
            key: "k".into(),
            from: "test".into(),
            prices: Default::default(),
            url: None,
        };
        let mut a = Accumulator::default();
        let mut shown = String::new();
        for piece in [
            "Checking.\n\n<",
            "｜DS",
            "ML｜ calls>\n<｜DSML｜ invoke name=\"bash\">",
            "</｜DSML｜ invoke>\n</｜DSML｜ calls>",
        ] {
            for d in a.absorb(&json!({"choices": [{"delta": {"content": piece}}]})) {
                if let Delta::Text(t) = d {
                    shown.push_str(&t);
                }
            }
        }
        let call = json!({"index": 0, "id": "c1", "function": {"name": "bash", "arguments": "{}"}});
        a.absorb(&json!({"choices": [{"delta": {"tool_calls": [call]}}]}));
        assert!(a.flush().is_none(), "the held markup was sent");
        assert_eq!(shown, "Checking.\n\n");
        let c = a.finish(
            "m",
            &creds,
            1,
            &crate::presets::DEEPSEEK,
            &crate::catalogue::Catalogue::default(),
        );
        assert_eq!(c.text, "Checking.");
        assert_eq!(c.tool_calls.len(), 1);
    }

    /// A held `<` with no call after it was prose, and reaches the stream at the end.
    #[test]
    fn a_held_tail_without_calls_is_flushed() {
        let mut a = Accumulator::default();
        let shown: Vec<_> = a.absorb(&json!({"choices": [{"delta": {"content": "a <"}}]}));
        assert!(matches!(shown.as_slice(), [Delta::Text(t)] if t == "a "));
        assert!(matches!(a.flush(), Some(Delta::Text(t)) if t == "<"));
        assert!(a.flush().is_none());
    }

    /// A reply that names no call gets an id no other turn holds. The positional `call_{i}` named
    /// the first call of EVERY turn `call_0`, which is one id for a whole session; a name the server
    /// does give is still the one carried.
    #[test]
    fn two_replies_without_call_ids_mint_different_ones() {
        let creds = Credentials {
            key: "k".into(),
            from: "test".into(),
            prices: Default::default(),
            url: None,
        };
        let id_of = |named: Option<&str>, creds: &Credentials| {
            let mut a = Accumulator::default();
            let call = match named {
                Some(id) => {
                    json!({"index": 0, "id": id, "function": {"name": "read", "arguments": "{}"}})
                }
                None => json!({"index": 0, "function": {"name": "read", "arguments": "{}"}}),
            };
            a.absorb(&json!({"choices": [{"delta": {"tool_calls": [call]}}]}));
            a.finish(
                "m",
                creds,
                1,
                &crate::presets::DEEPSEEK,
                &crate::catalogue::Catalogue::default(),
            )
            .tool_calls
            .into_iter()
            .next()
            .expect("one call")
            .id
        };
        let first = id_of(None, &creds);
        let second = id_of(None, &creds);
        assert_ne!(first, second, "the same id in two turns");
        assert_eq!(
            id_of(Some("call_srv_1"), &creds),
            "call_srv_1",
            "a server's own id is kept: the next request echoes it"
        );
    }

    #[test]
    fn deltas_accumulate_into_text_reasoning_calls_and_usage() {
        let mut a = Accumulator::default();
        let chunks = [
            json!({"choices":[{"delta":{"reasoning_content":"hm"}}]}),
            json!({"choices":[{"delta":{"content":"Hel"}}]}),
            json!({"choices":[{"delta":{"content":"lo"}}]}),
            json!({"choices":[{"delta":{"tool_calls":[{"index":0,"id":"call_1","function":{"name":"read","arguments":"{\"pa"}}]}}]}),
            json!({"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"arguments":"th\":\"a\"}"}}]}}]}),
            json!({"choices":[{"delta":{},"finish_reason":"tool_calls"}]}),
            json!({"choices":[],"usage":{"prompt_tokens":100,"completion_tokens":7,"prompt_cache_hit_tokens":60}}),
        ];
        let mut n = 0;
        for c in &chunks {
            n += a.absorb(c).len();
        }
        assert_eq!(n, 5);
        let mut creds = Credentials {
            key: "k".into(),
            from: "test".into(),
            prices: Default::default(),
            url: None,
        };
        creds.prices.insert(
            "m".into(),
            crate::presets::Prices {
                input: 1.0,
                cached: 0.1,
                output: 2.0,
            },
        );
        let done = a.finish(
            "m",
            &creds,
            12,
            &crate::presets::DEEPSEEK,
            &crate::catalogue::Catalogue::default(),
        );
        assert_eq!(done.text, "Hello");
        assert_eq!(done.reasoning, "hm");
        assert_eq!(done.tool_calls.len(), 1);
        assert_eq!(done.tool_calls[0].id, "call_1");
        assert_eq!(done.tool_calls[0].arguments, "{\"path\":\"a\"}");
        assert_eq!(done.finish, Finish::ToolCalls);
        assert_eq!(done.cost.prompt_tokens, 100);
        assert_eq!(done.cost.cached_tokens, 60);
        // 40*1 + 60*0.1 + 7*2 = 60 micro-USD.
        assert_eq!(done.cost.micros_usd, Some(60));
        // Unpriced is None, not zero.
        let creds2 = Credentials {
            key: "k".into(),
            from: "test".into(),
            prices: Default::default(),
            url: None,
        };
        assert_eq!(
            Accumulator::default()
                .finish(
                    "m",
                    &creds2,
                    0,
                    &crate::presets::DEEPSEEK,
                    &crate::catalogue::Catalogue::default()
                )
                .cost
                .micros_usd,
            None
        );
    }

    /// Kimi's last chunk may carry the usage inside its choice rather than beside `choices`, and a
    /// reader that looked only above that key billed the turn as nothing.
    #[test]
    fn a_usage_inside_a_choice_is_read_rather_than_dropped() {
        let mut a = Accumulator::default();
        a.absorb(&json!({"choices":[{"delta":{"content":"hi"}}]}));
        a.absorb(&json!({"choices":[{"delta":{},"finish_reason":"stop",
                                      "usage":{"prompt_tokens":30,"completion_tokens":4,
                                                "prompt_tokens_details":{"cached_tokens":10}}}]}));
        let creds = Credentials {
            key: "k".into(),
            from: "test".into(),
            prices: Default::default(),
            url: None,
        };
        let done = a.finish(
            "k3",
            &creds,
            5,
            &crate::presets::KIMI_CODE,
            &crate::catalogue::Catalogue::default(),
        );
        assert_eq!(done.cost.prompt_tokens, 30);
        assert_eq!(done.cost.cached_tokens, 10);
        assert_eq!(done.cost.generated_tokens, 4);
        assert_eq!(done.text, "hi");
    }

    /// The authority is the host the request actually goes to, including when the operator's key
    /// file moved it: `creds.url` wins over the preset, so a version that read the preset would
    /// name DeepSeek while the request went to a proxy.
    #[test]
    fn the_authority_is_the_host_the_request_goes_to() {
        let plain = Credentials {
            key: "k".into(),
            from: "test".into(),
            prices: Default::default(),
            url: None,
        };
        let p = OpenAiProvider::new(&crate::presets::DEEPSEEK, Some("m"), plain);
        assert_eq!(p.authority(), "api.deepseek.com");

        // The key file's own URL wins, port and all, and it is what is reported.
        let moved = Credentials {
            key: "k".into(),
            from: "test".into(),
            prices: Default::default(),
            url: Some("http://10.0.0.7:8443/v1/chat/completions".into()),
        };
        let p = OpenAiProvider::new(&crate::presets::DEEPSEEK, Some("m"), moved);
        assert_eq!(p.authority(), "10.0.0.7:8443");
    }

    /// The provider's own `model` field is what gets billed, not the name we asked for: a request
    /// for one model can be answered by a stream naming another, and nothing fails because an alias
    /// is supposed to resolve.
    #[test]
    fn the_served_model_is_what_gets_priced_not_the_requested_one() {
        let mut creds = Credentials {
            key: "k".into(),
            from: "test".into(),
            prices: Default::default(),
            url: None,
        };
        // The name we ASK for - a retired alias, priced by the operator's old table.
        creds.prices.insert(
            "deepseek-chat".into(),
            crate::presets::Prices {
                input: 10.0,
                cached: 1.0,
                output: 20.0,
            },
        );
        // The name the provider ANSWERS with.
        creds.prices.insert(
            "deepseek-flash".into(),
            crate::presets::Prices {
                input: 1.0,
                cached: 0.1,
                output: 2.0,
            },
        );

        let mut a = Accumulator::default();
        // The shape of the real stream: the served name rides on every chunk.
        a.absorb(&json!({"model": "deepseek-flash", "choices": [{"delta": {"content": "hi"}}]}));
        a.absorb(&json!({"model": "deepseek-flash", "choices": [],
                         "usage": {"prompt_tokens": 1000, "completion_tokens": 100,
                                   "prompt_cache_hit_tokens": 600}}));
        let done = a.finish(
            "deepseek-chat",
            &creds,
            12,
            &crate::presets::DEEPSEEK,
            &crate::catalogue::Catalogue::default(),
        );
        assert_eq!(
            done.cost.micros_usd,
            Some(660),
            "the turn was priced from the model we asked for, not the one that served it"
        );

        // And the control: with no `model` field at all, the request name is all
        // there is to price by - so this must not have become "always unpriced".
        let mut b = Accumulator::default();
        b.absorb(&json!({"choices": [],
                         "usage": {"prompt_tokens": 1000, "completion_tokens": 100,
                                   "prompt_cache_hit_tokens": 600}}));
        let done = b.finish(
            "deepseek-chat",
            &creds,
            12,
            &crate::presets::DEEPSEEK,
            &crate::catalogue::Catalogue::default(),
        );
        assert_eq!(
            done.cost.micros_usd,
            Some(6600),
            "a silent provider still prices"
        );
    }

    /// The request the API receives carries the reasoning back, because `body` is where the
    /// tools/reasoning coupling is decided: the end-to-end half `convert`'s own tests cannot see.
    #[test]
    fn a_request_with_tools_passes_the_reasoning_back_and_one_without_does_not() {
        use letibot_transcript::{ReasoningField, SystemOrigin, TranscriptItem, UserPart};
        let items = vec![
            TranscriptItem::System {
                text: "be terse".into(),
                origin: SystemOrigin::Bootstrap,
            },
            TranscriptItem::User {
                speaker: Default::default(),
                parts: vec![UserPart::Text {
                    text: "what is the date?".into(),
                }],
            },
            TranscriptItem::Reasoning {
                text: "I should call get_date.".into(),
                field: ReasoningField::ReasoningContent,
                truncated: false,
            },
            TranscriptItem::Assistant {
                text: String::new(),
                tool_calls: vec![letibot_transcript::ToolCall {
                    id: "c1".into(),
                    name: "get_date".into(),
                    arguments: "{}".into(),
                }],
                truncated: false,
            },
        ];
        let creds = Credentials {
            key: "k".into(),
            from: "test".into(),
            prices: Default::default(),
            url: None,
        };
        let p = OpenAiProvider::new(&crate::presets::DEEPSEEK, Some("deepseek-flash"), creds);

        let tools = vec![
            r#"{"type":"function","function":{"name":"get_date","description":"today","parameters":{"type":"object","properties":{}}}}"#
                .to_string(),
        ];
        let with = p
            .body(&TurnRequest {
                system: "be terse",
                tools_json: &tools,
                items: &items,
                tail: &[],
                max_output_tokens: None,
                thinking: None,
                json: false,
            })
            .expect("the body builds");
        assert!(
            with["tools"].is_array(),
            "the request must carry tools: {with:#?}"
        );
        let a = with["messages"]
            .as_array()
            .unwrap()
            .iter()
            .find(|m| m["role"] == "assistant")
            .unwrap();
        assert_eq!(
            a["reasoning_content"], "I should call get_date.",
            "a request carrying tools MUST pass the reasoning back or DeepSeek \
             answers 400 — this is the defect that wedged a head at 94% context"
        );

        let without = p
            .body(&TurnRequest {
                system: "be terse",
                tools_json: &[],
                items: &items,
                tail: &[],
                max_output_tokens: None,
                thinking: None,
                json: false,
            })
            .expect("the body builds");
        assert!(without.get("tools").is_none(), "{without:#?}");
        let a2 = without["messages"]
            .as_array()
            .unwrap()
            .iter()
            .find(|m| m["role"] == "assistant")
            .unwrap();
        assert!(
            a2.get("reasoning_content").is_none(),
            "without tools the field is not sent: {a2:#?}"
        );

        // R528: a door that requires the field while it thinks does not want the thought dropped
        // either - and on a round that thinks the tools are not what decides. The history this
        // request carries has the reasoning, so it goes back even though nothing is being called.
        let thinking = p
            .body(&TurnRequest {
                system: "be terse",
                tools_json: &[],
                items: &items,
                tail: &[],
                max_output_tokens: None,
                thinking: Some(true),
                json: false,
            })
            .expect("the body builds");
        let a3 = thinking["messages"]
            .as_array()
            .unwrap()
            .iter()
            .find(|m| m["role"] == "assistant")
            .unwrap();
        assert_eq!(
            a3["reasoning_content"], "I should call get_date.",
            "a thinking round passes back the reasoning it has, tools or none: {a3:#?}"
        );
    }

    /// R415: glm wrote one call's arguments as `{"memory": 8G}` and the transcript kept that text,
    /// and llama-server parses every past `tool_calls[].function.arguments` — so the whole request
    /// answers 500 and the session is dead on that door. One malformed call must cost its own
    /// arguments, not the request; a well-formed one must not move a byte.
    #[test]
    fn one_malformed_tool_call_in_history_does_not_poison_the_request() {
        use letibot_transcript::{SystemOrigin, TranscriptItem, UserPart};
        let bad = r#"{"memory": 8G}"#;
        let good = r#"{"pattern": "crates/*"}"#;
        let items = vec![
            TranscriptItem::System {
                text: "be terse".into(),
                origin: SystemOrigin::Bootstrap,
            },
            TranscriptItem::User {
                speaker: Default::default(),
                parts: vec![UserPart::Text {
                    text: "build it".into(),
                }],
            },
            TranscriptItem::Assistant {
                text: String::new(),
                tool_calls: vec![
                    letibot_transcript::ToolCall {
                        id: "c1".into(),
                        name: "bash".into(),
                        arguments: bad.into(),
                    },
                    letibot_transcript::ToolCall {
                        id: "c2".into(),
                        name: "glob".into(),
                        arguments: good.into(),
                    },
                ],
                truncated: false,
            },
        ];
        let creds = Credentials {
            key: "k".into(),
            from: "test".into(),
            prices: Default::default(),
            url: None,
        };
        let p = OpenAiProvider::new(&crate::presets::OPENAI, Some("darwin-180b"), creds)
            .with_self_hosted(true);
        let req = TurnRequest {
            system: "be terse",
            tools_json: &[],
            items: &items,
            tail: &[],
            max_output_tokens: None,
            thinking: None,
            json: false,
        };
        let body = p.body(&req).expect("the body builds");

        let mut seen = 0usize;
        for m in body["messages"].as_array().unwrap() {
            for c in m["tool_calls"].as_array().into_iter().flatten() {
                let args = c["function"]["arguments"].as_str().expect("a string");
                let parsed: Value = serde_json::from_str(args)
                    .unwrap_or_else(|e| panic!("{args:?} does not parse: {e}"));
                // An OBJECT, not a string that happens to be valid JSON: the template walks the
                // arguments and raises on anything it cannot read as one.
                let obj = parsed
                    .as_object()
                    .unwrap_or_else(|| panic!("{args:?} is not an object"));
                seen += 1;
                if c["id"] == "c1" {
                    assert_eq!(obj.get("_raw").and_then(Value::as_str), Some(bad), "{args}");
                } else {
                    // Byte-identical to the stored text: a re-serialised call is a re-prefilled
                    // prefix, which is the other half of why this fix must not be a rewrite.
                    assert_eq!(args, good);
                }
            }
        }
        assert_eq!(seen, 2, "both calls reached the body: {body:#?}");
        // Deterministic: the same transcript gives the same bytes, so the prefix cache holds.
        assert_eq!(
            serde_json::to_string(&body).unwrap(),
            serde_json::to_string(&p.body(&req).unwrap()).unwrap()
        );
        // The transcript itself is untouched: the row keeps what the model wrote.
        let TranscriptItem::Assistant { tool_calls, .. } = &items[2] else {
            unreachable!()
        };
        assert_eq!(tool_calls[0].arguments, bad);
    }

    /// A self-hosted door is asked for its progress on the stream, and a metered one is not: the
    /// field means nothing to a cloud API, and a strict one may refuse a body it did not expect.
    #[test]
    fn a_self_hosted_door_is_asked_for_the_progress_and_a_metered_one_is_not() {
        let creds = Credentials {
            key: "k".into(),
            from: "test".into(),
            prices: Default::default(),
            url: None,
        };
        let req = TurnRequest {
            system: "be terse",
            tools_json: &[],
            items: &[],
            tail: &[],
            max_output_tokens: None,
            thinking: None,
            json: false,
        };
        let cloud = OpenAiProvider::new(
            &crate::presets::DEEPSEEK,
            Some("deepseek-flash"),
            creds.clone(),
        );
        let body = cloud.body(&req).expect("the body builds");
        assert!(
            body.get("return_progress").is_none(),
            "a metered door is not asked for a llama.cpp field: {body:#?}"
        );
        assert!(!MessagesBackend::progress_on_the_stream(&cloud));

        let self_hosted =
            OpenAiProvider::new(&crate::presets::DEEPSEEK, Some("deepseek-flash"), creds)
                .with_self_hosted(true);
        let body = self_hosted.body(&req).expect("the body builds");
        assert_eq!(
            body["return_progress"], true,
            "a server on this box puts the prefill on the stream: {body:#?}"
        );
        assert!(
            MessagesBackend::progress_on_the_stream(&self_hosted),
            "and the daemon must not poll an endpoint for it"
        );
    }

    /// R412/R470: the cache probe is asked with the request the NEXT round would post, built by the
    /// same builder `complete` posts from — not a reconstruction of it. Which replica a router sends
    /// a request to, and how much of its prompt that replica still holds, is decided by `messages`,
    /// `tools` and the template kwargs; a body assembled separately would report the cache of a
    /// prompt nobody sends, and the session would keep or drop a prompt on the strength of the wrong
    /// bytes. The conversation here is the shape a real one has — a seated prompt, tools, assistant
    /// text, a tool call with its result, and a turn of more than one text part — so the two bodies
    /// are compared over the fields the answer is about, not over two empty ones agreeing.
    #[test]
    fn the_probe_body_is_the_body_the_round_posts() {
        use letibot_transcript::{Speaker, ToolOutcome, TranscriptItem, UserPart};
        let creds = Credentials {
            key: "k".into(),
            from: "test".into(),
            prices: Default::default(),
            url: None,
        };
        let items = vec![
            TranscriptItem::User {
                speaker: Speaker::Operator,
                parts: vec![UserPart::Text {
                    text: "what is the date?".into(),
                }],
            },
            TranscriptItem::Assistant {
                text: "let me look".into(),
                tool_calls: vec![letibot_transcript::ToolCall {
                    id: "call-1".into(),
                    name: "get_date".into(),
                    arguments: "{}".into(),
                }],
                truncated: false,
            },
            TranscriptItem::ToolResult {
                call_id: "call-1".into(),
                name: "get_date".into(),
                outcome: ToolOutcome::Ok,
                payload: "2026-12-09".into(),
                edits: Vec::new(),
                origin: None,
                media: None,
                ran_ms: None,
                decision: None,
                blobs: Vec::new(),
            },
            // One turn of more than one part: its content is a PARTS shape, not a bare string.
            TranscriptItem::User {
                speaker: Speaker::Operator,
                parts: vec![
                    UserPart::Text {
                        text: "and the time".into(),
                    },
                    UserPart::Text {
                        text: "in UTC, please".into(),
                    },
                ],
            },
        ];
        let tools = vec![
            r#"{"type":"function","function":{"name":"get_date","parameters":{"type":"object"}}}"#
                .to_string(),
        ];
        let req = TurnRequest {
            system: "the prompt this conversation is seated on",
            tools_json: &tools,
            items: &items,
            tail: &[],
            max_output_tokens: None,
            thinking: Some(true),
            json: false,
        };
        // The door the probe is asked at: one of ours, behind the router.
        let door = OpenAiProvider::new(&crate::presets::DEEPSEEK, Some("deepseek-flash"), creds)
            .with_self_hosted(true);
        let probe = MessagesBackend::probe_body(&door, &req).expect("the probe body builds");
        let round = door.body(&req).expect("the body builds");
        assert_eq!(
            probe,
            round.to_string(),
            "the probe is asked with the round's own bytes"
        );
        // Key by key, in the words the probe's answer is computed from.
        let probe: Value = serde_json::from_str(&probe).expect("the probe body is JSON");
        assert_eq!(
            probe["messages"], round["messages"],
            "the messages are the round's own"
        );
        assert_eq!(probe["tools"], round["tools"], "and so are the tools");
        let messages = probe["messages"].as_array().expect("an array");
        assert_eq!(
            messages.len(),
            5,
            "system + tool call + two turns: {probe:#?}"
        );
        assert_eq!(messages[0]["role"], "system");
        assert_eq!(
            messages[0]["content"],
            "the prompt this conversation is seated on"
        );
        assert_eq!(messages[1]["role"], "user");
        assert_eq!(messages[2]["role"], "assistant");
        assert_eq!(messages[2]["tool_calls"][0]["id"], "call-1");
        assert_eq!(messages[3]["role"], "tool");
        assert_eq!(messages[3]["content"], "2026-12-09");
        // The multi-part turn keeps both texts: this tree joins text-only parts into ONE string
        // (an array where a string was sent re-prefills the cache), and the probe keeps that shape.
        assert_eq!(
            messages[4]["content"], "and the time\n\nin UTC, please",
            "both parts of the turn, in the shape the round sends them: {probe:#?}"
        );
        // A door that cannot build a body says so rather than guessing: the caller reads `None` as
        // "nobody could say", which is not an answer about the cache.
        assert!(MessagesBackend::probe_body(&ResponsesLike, &req).is_none());
    }

    /// R470: a conversation that carries a picture has ONE body the round may post and another the
    /// probe must post. The probe's endpoint refuses a prompt with media in it (400, by its own
    /// documented rule), so the picture goes as the sentence a door that cannot see gets — and every
    /// other part of the body stays the round's own, because the answer is about those bytes.
    #[test]
    fn a_probe_names_a_picture_instead_of_sending_media_it_cannot_measure() {
        use letibot_transcript::{Speaker, TranscriptItem, UserPart};
        let creds = Credentials {
            key: "k".into(),
            from: "test".into(),
            prices: Default::default(),
            url: None,
        };
        // One pixel of PNG: the data-reference shape is what matters, not the picture.
        let png = "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhKmMIQAAAABJRU5ErkJggg==";
        let items = vec![
            TranscriptItem::User {
                speaker: Speaker::Operator,
                parts: vec![UserPart::Text {
                    text: "what is wrong with this screenshot?".into(),
                }],
            },
            TranscriptItem::User {
                speaker: Speaker::Operator,
                parts: vec![
                    UserPart::Text {
                        text: "look at this".into(),
                    },
                    UserPart::Image {
                        media_type: "image/png".into(),
                        data_ref: png.into(),
                    },
                ],
            },
        ];
        let req = TurnRequest {
            system: "a seated prompt",
            tools_json: &[],
            items: &items,
            tail: &[],
            max_output_tokens: None,
            thinking: None,
            json: false,
        };
        let door = OpenAiProvider::new(&crate::presets::DEEPSEEK, Some("deepseek-flash"), creds)
            .with_self_hosted(true);
        let round = door.body(&req).expect("the body builds");
        let probe: Value =
            serde_json::from_str(&MessagesBackend::probe_body(&door, &req).expect("built"))
                .expect("JSON");
        // The round carries the picture; the probe cannot, and says what it left out.
        assert!(
            round.to_string().contains("image_url") && round.to_string().contains(png),
            "the round sends the picture: {round:#?}"
        );
        assert!(
            !probe.to_string().contains("image_url") && !probe.to_string().contains(png),
            "a probe that carried the bytes would be refused with a 400: {probe:#?}"
        );
        let said = probe["messages"][2]["content"].to_string();
        assert!(
            said.contains("look at this")
                && said.contains(
                    "not sent: the cache probe measures the text of a prompt, not its media"
                ),
            "the picture is named, in place, with the request's own reason: {said}"
        );
        // Everything that is not the picture is the round's own body, key for key. The turn that
        // carried the picture goes out as a parts ARRAY on the round and as one text string on the
        // probe (the tree joins a message whose parts are all text) — the same prompt either way.
        assert_eq!(
            probe["messages"][0], round["messages"][0],
            "the system turn"
        );
        assert_eq!(
            probe["messages"][1], round["messages"][1],
            "the turn before it"
        );
        assert_eq!(
            round["messages"][2]["content"][1]["type"], "image_url",
            "the round hands the door the bytes: {round:#?}"
        );
        for key in ["model", "stream", "stream_options", "return_progress"] {
            assert_eq!(probe[key], round[key], "`{key}` is the round's: {probe:#?}");
        }
    }

    /// A backend that never overrides the default — which is what every non-chat-completions door
    /// is today: no probe body, and no claim about a cache it did not ask about.
    struct ResponsesLike;

    impl MessagesBackend for ResponsesLike {
        fn caps(&self) -> BackendCaps {
            BackendCaps::METERED_API
        }
        fn name(&self) -> &str {
            "responses-like"
        }
        fn model(&self) -> &str {
            "not-called"
        }
        fn authority(&self) -> String {
            "nowhere:0".into()
        }
        fn complete(
            &self,
            _req: &TurnRequest<'_>,
            _on_delta: &mut dyn FnMut(&Delta) -> StreamFlow,
        ) -> Result<Completion, BackendError> {
            unreachable!("the probe body is asked without a round")
        }
    }

    /// `llama.cpp`'s `prompt_progress` chunk, verbatim in shape from its own unit test
    /// (`tools/server/tests/unit/test_chat_completion.py`): a chunk with no text at all, whose
    /// counters are the prefill bar.
    #[test]
    fn a_prompt_progress_chunk_is_a_progress_delta_and_no_text() {
        let mut acc = Accumulator::default();
        let deltas = acc.absorb(&json!({
            "choices": [{"index": 0, "finish_reason": null,
                         "delta": {"role": "assistant", "content": null}}],
            "prompt_progress": {"total": 4000, "cache": 100, "processed": 1024, "time_ms": 71},
        }));
        assert_eq!(
            deltas,
            vec![Delta::Progress {
                total: 4000,
                cache: 100,
                processed: 1024,
            }]
        );
        assert!(acc.text.is_empty(), "the bar is not the answer");

        // The last frame of a prefill is processed == total, which is what takes the bar down.
        let deltas = acc.absorb(&json!({
            "choices": [{"index": 0, "finish_reason": null, "delta": {"content": null}}],
            "prompt_progress": {"total": 4000, "cache": 100, "processed": 4000, "time_ms": 900},
        }));
        assert_eq!(
            deltas,
            vec![Delta::Progress {
                total: 4000,
                cache: 100,
                processed: 4000,
            }]
        );
        // A chunk that carries both keeps the two apart: the text is the answer, the counters
        // are the wait.
        let deltas = acc.absorb(&json!({
            "choices": [{"index": 0, "delta": {"content": "hi"}}],
            "prompt_progress": {"total": 4000, "cache": 0, "processed": 4000, "time_ms": 900},
        }));
        assert!(deltas.contains(&Delta::Text("hi".into())), "{deltas:?}");
    }

    /// A cheap request turns thinking off where the preset can say so, and its cap is a ceiling
    /// the operator's sampling cannot lift. `None` keeps the provider's own setting.
    #[test]
    fn a_request_can_turn_thinking_off_and_cap_the_answer() {
        let creds = Credentials {
            key: "k".into(),
            from: "test".into(),
            prices: Default::default(),
            url: None,
        };
        let mut p = OpenAiProvider::new(&crate::presets::GLM, Some("glm-5.3"), creds);
        p.thinking = true;
        p.sampling = json!({"max_tokens": 8000});
        let req = |thinking, max_output_tokens| TurnRequest {
            system: "",
            tools_json: &[],
            items: &[],
            tail: &[],
            max_output_tokens,
            thinking,
            json: false,
        };
        let usual = p.body(&req(None, None)).expect("a body");
        assert_eq!(usual["thinking"], json!({"type": "enabled"}));
        assert_eq!(usual["max_tokens"], 8000);
        let cheap = p.body(&req(Some(false), Some(256))).expect("a body");
        assert_eq!(cheap["thinking"], json!({"type": "disabled"}));
        assert_eq!(cheap["max_tokens"], 256, "the cap wins over sampling");
        p.thinking = false;
        let plain = p.body(&req(None, None)).expect("a body");
        assert!(plain.get("thinking").is_none(), "{plain}");
    }

    /// A verdict call on DeepSeek turns its default thinking off and asks for a JSON object; an
    /// ordinary turn sends neither, so the operator's sessions are untouched.
    #[test]
    fn a_verdict_call_on_deepseek_switches_thinking_off_and_asks_for_json() {
        let creds = Credentials {
            key: "k".into(),
            from: "test".into(),
            prices: Default::default(),
            url: None,
        };
        let p = OpenAiProvider::new(&crate::presets::DEEPSEEK, Some("deepseek-flash"), creds);
        let req = |thinking, json| TurnRequest {
            system: "",
            tools_json: &[],
            items: &[],
            tail: &[],
            max_output_tokens: None,
            thinking,
            json,
        };
        let verdict = p.body(&req(Some(false), true)).expect("a body");
        assert_eq!(verdict["thinking"], json!({"type": "disabled"}));
        assert_eq!(verdict["response_format"], json!({"type": "json_object"}));
        let usual = p.body(&req(None, false)).expect("a body");
        assert!(usual.get("thinking").is_none(), "{usual}");
        assert!(usual.get("response_format").is_none(), "{usual}");
    }

    /// The plan's `reasoning_effort` carries `--effort` in its own words; a door with no such
    /// field sends nothing, and a turn with thinking off spends no effort.
    #[test]
    fn effort_reaches_the_kimi_body_as_reasoning_effort() {
        let creds = Credentials {
            key: "k".into(),
            from: "test".into(),
            prices: Default::default(),
            url: None,
        };
        let items = vec![letibot_transcript::TranscriptItem::User {
            speaker: Default::default(),
            parts: vec![letibot_transcript::UserPart::Text { text: "hi".into() }],
        }];
        let req = |thinking| TurnRequest {
            system: "",
            tools_json: &[],
            items: &items,
            tail: &[],
            max_output_tokens: None,
            thinking,
            json: false,
        };
        let kimi = OpenAiProvider::new(
            &crate::presets::KIMI_CODE_GLOBAL,
            Some("k3.1-pro"),
            creds.clone(),
        )
        .with_effort(Some("xhigh"));
        let body = kimi.body(&req(None)).expect("a body");
        assert_eq!(body["reasoning_effort"], "max", "{body}");
        assert_eq!(body["model"], "k3.1-pro");
        let off = kimi.body(&req(Some(false))).expect("a body");
        assert!(off.get("reasoning_effort").is_none(), "{off}");
        let glm = OpenAiProvider::new(&crate::presets::GLM, Some("glm-5.3"), creds)
            .with_effort(Some("high"));
        let body = glm.body(&req(None)).expect("a body");
        assert!(body.get("reasoning_effort").is_none(), "{body}");
    }

    /// K3.1 Pro answers `thinking: {"type": "disabled"}` with a 400, so a cheap turn on it asks
    /// for silence by leaving the field out: absent is the server's default, and a refusal would
    /// cost the turn. Its cache key and its empty thought ride the same body.
    #[test]
    fn a_cheap_turn_on_a_model_that_refuses_disabled_leaves_the_switch_out() {
        use letibot_transcript::{ToolCall, TranscriptItem, UserPart};
        let creds = Credentials {
            key: "k".into(),
            from: "test".into(),
            prices: Default::default(),
            url: None,
        };
        let items = vec![
            TranscriptItem::User {
                speaker: Default::default(),
                parts: vec![UserPart::Text { text: "hi".into() }],
            },
            TranscriptItem::Assistant {
                text: String::new(),
                tool_calls: vec![ToolCall {
                    id: "c1".into(),
                    name: "read".into(),
                    arguments: "{}".into(),
                }],
                truncated: false,
            },
        ];
        let cheap = |model: &str| {
            let p = OpenAiProvider::new(&crate::presets::KIMI_CODE, Some(model), creds.clone());
            p.body(&TurnRequest {
                system: "",
                tools_json: &[],
                items: &items,
                tail: &[],
                max_output_tokens: Some(128),
                thinking: Some(false),
                json: false,
            })
            .expect("a body")
        };
        let pro = cheap("k3.1-pro");
        assert!(
            pro.get("thinking").is_none(),
            "K3.1 Pro refuses `disabled`: {pro}"
        );
        assert_eq!(pro["messages"][1]["reasoning_content"], "");
        assert!(pro["prompt_cache_key"].is_string(), "{pro}");

        let k3 = cheap("k3");
        assert_eq!(k3["thinking"], json!({"type": "disabled"}));

        // And another door is untouched: no cache key, no empty thought, the plain GLM body.
        let glm = OpenAiProvider::new(&crate::presets::GLM, Some("glm-5.3"), creds.clone());
        let body = glm
            .body(&TurnRequest {
                system: "",
                tools_json: &[],
                items: &items,
                tail: &[],
                max_output_tokens: None,
                thinking: Some(false),
                json: false,
            })
            .expect("a body");
        assert!(body.get("prompt_cache_key").is_none(), "{body}");
        assert_eq!(body["thinking"], json!({"type": "disabled"}));
        assert!(
            body["messages"][1].get("reasoning_content").is_none(),
            "{body}"
        );
    }

    /// GLM's code reaches the retry policy whether the vendor wrote it as a string or a number.
    #[test]
    fn a_glm_code_is_kept_beside_the_message_as_a_string_or_a_number() {
        for code in [json!("1302"), json!(1302)] {
            let chunk =
                json!({"error": {"code": code, "message": "Rate limit reached for requests"}});
            let Some(BackendError::Refused { status, body, .. }) =
                in_band_refusal(&chunk, 200, None)
            else {
                panic!("an error chunk is a refusal");
            };
            assert_eq!(body, "Rate limit reached for requests (1302)");
            assert_eq!(status, 200, "a business code is not an HTTP status");
        }
    }

    /// The one scale on each preset's wire: DeepSeek thinking plus `reasoning_effort`, GLM
    /// thinking on or off and no level, Kimi `reasoning_effort`, Grok nothing.
    #[test]
    fn each_preset_spends_the_effort_scale_in_its_own_fields() {
        let creds = Credentials {
            key: "k".into(),
            from: "test".into(),
            prices: Default::default(),
            url: None,
        };
        let req = TurnRequest {
            system: "",
            tools_json: &[],
            items: &[],
            tail: &[],
            max_output_tokens: None,
            thinking: None,
            json: false,
        };
        let body = |preset: &'static crate::presets::Preset, model: &str, effort: &str| {
            let p =
                OpenAiProvider::new(preset, Some(model), creds.clone()).with_effort(Some(effort));
            (
                p.body(&req).expect("a body"),
                p.effort_notice().map(str::to_string),
            )
        };
        let on = json!({"type": "enabled"});
        let off = json!({"type": "disabled"});

        let (b, note) = body(&crate::presets::DEEPSEEK, "deepseek-flash", "high");
        assert_eq!(
            (&b["thinking"], &b["reasoning_effort"]),
            (&on, &json!("high"))
        );
        assert_eq!(note, None);
        let (b, note) = body(&crate::presets::DEEPSEEK, "deepseek-flash", "medium");
        assert_eq!(b["reasoning_effort"], "high");
        assert!(note.unwrap().contains("`medium` is sent as `high`"));
        let (b, _) = body(&crate::presets::DEEPSEEK, "deepseek-flash", "off");
        assert_eq!(b["thinking"], off);
        assert!(b.get("reasoning_effort").is_none(), "{b}");

        let (b, note) = body(&crate::presets::GLM, "glm-5.3", "off");
        assert_eq!(b["thinking"], off);
        assert_eq!(note, None);
        let (b, note) = body(&crate::presets::GLM, "glm-5.3", "high");
        assert_eq!(b["thinking"], on);
        assert!(b.get("reasoning_effort").is_none(), "{b}");
        assert!(note.unwrap().contains("`high` is sent as `max`"));

        let (b, _) = body(&crate::presets::KIMI_CODE, "k3", "max");
        assert_eq!(
            (&b["thinking"], &b["reasoning_effort"]),
            (&on, &json!("max"))
        );
        let (b, _) = body(&crate::presets::KIMI_CODE, "k3", "off");
        assert_eq!(b["thinking"], off);
        assert!(b.get("reasoning_effort").is_none(), "{b}");

        let (b, note) = body(&crate::presets::GROK, "grok-4.3", "high");
        assert!(b.get("thinking").is_none() && b.get("reasoning_effort").is_none());
        assert!(note.unwrap().contains("no effort switch"));

        let (_, note) = body(&crate::presets::DEEPSEEK, "deepseek-flash", "heroic");
        assert!(note.unwrap().contains("off, low, medium, high, max"));
    }

    /// R446. A session with no name sent `prompt_cache_key: ""`, a router filters an empty key out,
    /// and an unkeyed request is placed by round-robin - so a 130k-token turn landed on the replica
    /// that did not hold its prefix and re-prefilled from token zero, every turn. An unnamed session
    /// asks for no key at all now, and a named one is keyed on the body and the header alike.
    #[test]
    fn a_nameless_session_asks_unkeyed_and_a_named_one_asks_keyed() {
        let creds = Credentials {
            key: "k".into(),
            from: "test".into(),
            prices: Default::default(),
            url: None,
        };
        let door = OpenAiProvider::new(
            &crate::presets::DEEPSEEK,
            Some("deepseek-flash"),
            creds.clone(),
        )
        .with_self_hosted(true);
        assert_eq!(
            door.prompt_cache_key_value(),
            None,
            "no name means no key, not an empty one"
        );
        assert!(!door.session_keyed(), "nothing for a router to pin on");

        let named = door.with_session("s-1796718519415309998");
        assert_eq!(
            named.prompt_cache_key_value(),
            Some("s-1796718519415309998")
        );
        assert!(named.session_keyed());

        // A metered door keeps its own instance key, and a session's name never reaches it: Kimi's
        // implicit cache is the account's bucket, not a router seat.
        let kimi = OpenAiProvider::new(&crate::presets::KIMI_CODE, Some("k3"), creds)
            .with_session("s-anything");
        let metered = kimi.prompt_cache_key_value().expect("a metered door keys");
        assert!(metered.starts_with("letibot"), "{metered}");
        assert_ne!(metered, "s-anything", "no session id on a metered door");
        assert!(!kimi.session_keyed(), "a metered door is not a router seat");
    }
}
