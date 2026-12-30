//! Which model this daemon speaks, as a table. Two dialects are wired: GLM-5.3-Flash, whose
//! renderer is 139/139 against the training runtime, and Qwen3.8, whose renderer is 56/56
//! on its own corpus and covers both Qwen targets.

use std::sync::{Arc, OnceLock};

use letibot_dialect::{DialectSpec, Parser, RenderSpan, RenderState, StablePrefix};
use letibot_provider::effort::Effort;
use letibot_transcript::TranscriptItem;
use letibot_turn::PromptRenderer;
use serde_json::Value;

/// A model this daemon can drive.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Dialect {
    /// `glm-5.3-flash`. Fidelity-gated at 139/139 (`tests/fidelity/run_gate.py`).
    Glm,
    /// `qwen3.8` - Flash-Next and 27B, one byte-identical template.
    /// Checked at 56/56 on its own corpus (`crates/dialect-qwen/fidelity.py`)
    /// with one declared divergence.
    Qwen,
}

impl Dialect {
    pub fn parse(name: &str) -> Option<Dialect> {
        match name {
            "glm" | "glm-5.3-flash" => Some(Dialect::Glm),
            "qwen"
            | "qwen3.8"
            | "qwen-3.8-flash-next"
            | "qwen3.8-27b"
            | "qwen4"
            | "qwen4-35b-a3b" => Some(Dialect::Qwen),
            _ => None,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Dialect::Glm => "glm-5.3-flash",
            Dialect::Qwen => "qwen3.8",
        }
    }

    /// The family name a `[model.<family>]` block is written under, which is the short one
    /// `providers.toml` documents `[model.qwen]` and `[model.glm]`, and [`Dialect::name`]
    /// answers `qwen3.8` - the served name, not the section name.
    pub fn family(self) -> &'static str {
        match self {
            Dialect::Glm => "glm",
            Dialect::Qwen => "qwen",
        }
    }

    /// The literals this dialect's OWN template writes, in declaration order and once: the
    /// boundaries it renders turns with. Measured off the shipped bytes, so a token the template
    /// never emits is not demanded of a server's - qwen declares its tool-call and tool-result
    /// pairs, and writes those words as text inside its tools block instead.
    fn template_literals(self) -> &'static [&'static str] {
        static QWEN: OnceLock<Vec<&'static str>> = OnceLock::new();
        static GLM: OnceLock<Vec<&'static str>> = OnceLock::new();
        let (tokens, template, once) = match self {
            Dialect::Qwen => (
                letibot_dialect_qwen::QWEN_TOKENS,
                letibot_dialect_qwen::TEMPLATE,
                &QWEN,
            ),
            Dialect::Glm => (
                letibot_dialect_glm::GLM_TOKENS,
                letibot_dialect_glm::TEMPLATE,
                &GLM,
            ),
        };
        once.get_or_init(|| {
            tokens
                .iter()
                .filter(|t| template.contains(t.literal.as_ref()))
                .map(|t| t.literal.as_ref())
                .collect()
        })
    }

    /// Does this dialect drive the template a server reports? Every boundary literal this
    /// dialect's own template writes must appear in it - what a renderer needs, not the prose
    /// around it. A template edited in its text still matches (darwin moved the effort line
    /// after the last message, and every boundary stayed), while another family's template is
    /// missing the boundaries this renderer writes turns with.
    pub fn drives_template(self, served: &str) -> bool {
        self.template_literals().iter().all(|l| served.contains(l))
    }

    /// Everything the engine needs, boxed so the daemon can hold it by value.
    pub fn wiring(self, effort: Option<&str>) -> Wiring {
        match self {
            Dialect::Glm => {
                use letibot_dialect_glm::ReasoningEffort as G;
                let effort = match local_effort(effort, &[Effort::Low, Effort::High, Effort::Max]) {
                    Some(Effort::Low) => G::Low,
                    Some(Effort::High) => G::High,
                    _ => G::Max,
                };
                Wiring {
                    dialect: self,
                    renderer: Arc::new(GlmAdapter {
                        renderer: letibot_dialect_glm::GlmRenderer::new().with_effort(effort),
                        spec: letibot_dialect_glm::glm_spec(),
                    }),
                    parser: Arc::new(letibot_dialect_glm::GlmParser),
                }
            }
            Dialect::Qwen => {
                use letibot_dialect_qwen::ReasoningEffort as Q;
                let effort = match local_effort(effort, &[Effort::Low, Effort::Medium, Effort::Max])
                {
                    Some(Effort::Low) => Q::Low,
                    Some(Effort::Medium) => Q::Medium,
                    Some(_) => Q::Xhigh,
                    None => Q::default(),
                };
                Wiring {
                    dialect: self,
                    renderer: Arc::new(QwenAdapter {
                        renderer: letibot_dialect_qwen::QwenRenderer::new().with_effort(effort),
                        spec: letibot_dialect_qwen::qwen_spec(),
                    }),
                    parser: Arc::new(letibot_dialect_qwen::QwenParser),
                }
            }
        }
    }
}

/// `--effort` on the scale, clamped to the rungs a template renders. A template has no `off`,
/// so `off` is its lowest rung; an unknown word leaves the template's default.
fn local_effort(effort: Option<&str>, have: &[Effort]) -> Option<Effort> {
    Effort::parse(effort?).ok()?.clamp_to(have)
}

/// A renderer and a parser, owned.
pub struct Wiring {
    pub dialect: Dialect,
    /// `Arc`, not `Box`: an engine CLONES these out, and after the switch to a declared local
    /// model one session's engine can be built from another dialect's wiring than its daemon
    /// opened with.
    pub renderer: Arc<dyn PromptRenderer>,
    pub parser: Arc<dyn Parser>,
}

/// The tools seated on the ordinary seats, in the order the prompt lists them first: their
/// descriptions are invariant, so optional tools follow without splitting the shared bytes.
pub(crate) const CORE_TOOLS: &[&str] = &[
    "read",
    "write",
    "edit",
    "grep",
    "glob",
    "bash",
    "notes",
    "todo_write",
    "todo_read",
    "skill",
    "lsp",
    "job_list",
    "job_output",
    "job_wait",
    "job_kill",
    "job_extend",
    "job_resume",
    "monitor",
    "pkill",
    "ps",
    "screen",
    "fanout",
    "scenario",
    "room",
    "harness",
    "host_changelog",
    "host_config",
    "config",
    "decisions",
    "merge_gate",
    "queue",
    "plugin",
    "plugin_hooks",
    "ask_user_question",
    "reseat_self",
    "compact_self",
    "nag_pause_self",
];

/// Capability-conditional tools, in a fixed order after the core; unknown tools sort by name
/// between these and the box-specific pair.
const OPTIONAL_TOOLS: &[&str] = &[
    "task_result",
    "task_message",
    "task_model",
    "task_resume",
    "hosts",
    "digest",
    "transcript",
    "host",
    "web_search",
    "web_fetch",
    "ask_code",
    "ask_corpus",
    "read_blob",
    "recall",
    "outline",
    "todo",
    "goal",
    "write_plan",
    "exit_plan_mode",
    "review_verdict",
];

/// `task`'s description carries the box's doors and `task_start`'s the seat's roles, so the
/// box-specific pair goes last, after the shared core and the optional tools.
const BOX_TOOLS: &[&str] = &["task_start", "task"];

/// Core first, then optional, then unknown alphabetically, then the box-specific tail.
fn tool_order(name: &str) -> (u8, usize, &str) {
    if let Some(i) = CORE_TOOLS.iter().position(|n| *n == name) {
        return (0, i, name);
    }
    if let Some(i) = OPTIONAL_TOOLS.iter().position(|n| *n == name) {
        return (1, i, name);
    }
    if let Some(i) = BOX_TOOLS.iter().position(|n| *n == name) {
        return (3, i, name);
    }
    (2, 0, name)
}

impl Wiring {
    pub fn spec(&self) -> &DialectSpec {
        self.renderer.spec()
    }

    /// `StablePrefix::tools_json`, from the registry's OpenAI-shaped schemas.
    ///
    /// See the module header for why this is not `registry.tools_json`.
    pub fn tools_json(&self, schemas: &[letibot_tools::ToolSchema]) -> Vec<String> {
        let mut ordered: Vec<&letibot_tools::ToolSchema> = schemas.iter().collect();
        ordered.sort_by(|a, b| tool_order(&a.name).cmp(&tool_order(&b.name)));
        ordered
            .into_iter()
            .map(|s| {
                let v: Value = serde_json::from_str(&s.prompt_json())
                    .expect("a schema built from Values round-trips");
                match self.dialect {
                    Dialect::Glm => letibot_dialect_glm::glm_tool_json(&v),
                    Dialect::Qwen => letibot_dialect_qwen::qwen_tool_json(&v),
                }
            })
            .collect()
    }

    /// The system update, in the form this dialect can actually render. GLM takes a real
    /// `System { origin: Update }` item; Qwen's template raises on a mid-history system
    /// message, so it takes a user turn with a fixed envelope.
    pub fn system_update(&self, seq: u64, text: &str) -> TranscriptItem {
        match self.dialect {
            Dialect::Glm => TranscriptItem::System {
                text: text.to_string(),
                origin: letibot_transcript::SystemOrigin::Update,
            },
            Dialect::Qwen => letibot_dialect_qwen::system_update_item(seq, text),
        }
    }
}

/// Hex sha-256 of a served template's bytes: the fact a refusal and a warning name when they
/// matched no dialect, so the operator can find the file the server is actually running from.
pub fn template_sha_hex(served: &str) -> String {
    use sha2::{Digest, Sha256};
    letibot_tokencore::ledger::hex(&Sha256::digest(served.as_bytes()).into())
}

/// The dialect a switch target's evidence settled, and how it got there.
pub(crate) struct DialectChoice {
    pub dialect: Dialect,
    /// `Some` when the template the server reported matched no dialect and the vocabulary's
    /// family decided instead: the hex sha-256 of the bytes that matched nothing. The switch
    /// files a warning with it, because a guess that works is still a guess.
    pub unmatched_template_sha: Option<String>,
}

impl DialectChoice {
    /// A dialect the evidence settled outright - nothing to warn about.
    pub(crate) fn settled(dialect: Dialect) -> Self {
        Self {
            dialect,
            unmatched_template_sha: None,
        }
    }
}

struct GlmAdapter {
    renderer: letibot_dialect_glm::GlmRenderer,
    spec: DialectSpec,
}

impl PromptRenderer for GlmAdapter {
    fn spec(&self) -> &DialectSpec {
        &self.spec
    }
    fn render(&self, prefix: &StablePrefix, items: &[TranscriptItem]) -> Vec<RenderSpan> {
        self.renderer.render(prefix, items)
    }
    fn render_incremental(
        &self,
        history: &[TranscriptItem],
        new_items: &[TranscriptItem],
    ) -> Vec<RenderSpan> {
        self.renderer.render_incremental(history, new_items)
    }
    /// GLM merges nothing, so one pass over the batch cuts at exactly the item seams - which is
    /// what the trait's default, one replay per item, buys at a quadratic price.
    fn render_incremental_by_item(
        &self,
        history: &[TranscriptItem],
        new_items: &[TranscriptItem],
    ) -> (Vec<RenderSpan>, Vec<usize>) {
        self.renderer.render_incremental_by_item(history, new_items)
    }
    fn render_incremental_from(
        &self,
        history: &[TranscriptItem],
        state: &mut RenderState,
        new_items: &[TranscriptItem],
    ) -> (Vec<RenderSpan>, Vec<usize>) {
        self.renderer
            .render_incremental_from(history, state, new_items)
    }
    fn generation_prompt(&self) -> Vec<RenderSpan> {
        letibot_dialect_glm::generation_prompt()
    }
    fn generation_prompt_closing_reasoning(&self) -> Vec<RenderSpan> {
        letibot_dialect_glm::generation_prompt_closing_reasoning()
    }
}

struct QwenAdapter {
    renderer: letibot_dialect_qwen::QwenRenderer,
    spec: DialectSpec,
}

impl PromptRenderer for QwenAdapter {
    fn spec(&self) -> &DialectSpec {
        &self.spec
    }
    fn render(&self, prefix: &StablePrefix, items: &[TranscriptItem]) -> Vec<RenderSpan> {
        self.renderer.render(prefix, items)
    }
    fn render_incremental(
        &self,
        history: &[TranscriptItem],
        new_items: &[TranscriptItem],
    ) -> Vec<RenderSpan> {
        self.renderer.render_incremental(history, new_items)
    }
    /// The override that matters: a run of consecutive tool results is ONE user turn and only the
    /// batch knows where the run ends. See `QwenRenderer::render_incremental_by_item`.
    fn render_incremental_by_item(
        &self,
        history: &[TranscriptItem],
        new_items: &[TranscriptItem],
    ) -> (Vec<RenderSpan>, Vec<usize>) {
        self.renderer.render_incremental_by_item(history, new_items)
    }
    fn render_incremental_from(
        &self,
        history: &[TranscriptItem],
        state: &mut RenderState,
        new_items: &[TranscriptItem],
    ) -> (Vec<RenderSpan>, Vec<usize>) {
        self.renderer
            .render_incremental_from(history, state, new_items)
    }
    fn generation_prompt(&self) -> Vec<RenderSpan> {
        letibot_dialect_qwen::generation_prompt()
    }
    fn generation_prompt_closing_reasoning(&self) -> Vec<RenderSpan> {
        letibot_dialect_qwen::generation_prompt_closing_reasoning()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use letibot_dialect::spans_to_string;

    /// The five words land on the rungs each template renders; `off` is the lowest rung.
    #[test]
    fn the_scale_clamps_onto_the_template_rungs() {
        let glm = [Effort::Low, Effort::High, Effort::Max];
        let qwen = [Effort::Low, Effort::Medium, Effort::Max];
        assert_eq!(local_effort(Some("off"), &glm), Some(Effort::Low));
        assert_eq!(local_effort(Some("medium"), &glm), Some(Effort::High));
        assert_eq!(local_effort(Some("xhigh"), &glm), Some(Effort::Max));
        assert_eq!(local_effort(Some("high"), &qwen), Some(Effort::Max));
        assert_eq!(local_effort(Some("bogus"), &qwen), None);
    }

    #[test]
    fn both_dialects_wire_and_agree_with_themselves() {
        for d in [Dialect::Glm, Dialect::Qwen] {
            let w = d.wiring(None);
            let prefix = StablePrefix {
                system: "be terse".into(),
                tools_json: vec![],
            };
            let items = vec![TranscriptItem::User {
                speaker: Default::default(),
                parts: vec![letibot_transcript::UserPart::Text {
                    text: "hello".into(),
                }],
            }];
            let whole = spans_to_string(&w.renderer.render(&prefix, &items));
            let head = spans_to_string(&w.renderer.render(&prefix, &[]));
            let tail = spans_to_string(&w.renderer.render_incremental(&[], &items));
            assert_eq!(whole, format!("{head}{tail}"), "{}", d.name());
            assert!(!spans_to_string(&w.renderer.generation_prompt()).is_empty());
        }
    }

    #[test]
    fn the_registry_bytes_are_not_the_prompt_bytes() {
        // The seam this module exists to close. If this ever starts passing as equality
        // `Registry::tools_json` became prompt-ready and this indirection can go - but until
        // then, using it directly is a cold prefill on every turn.
        let reg = letibot_tools::read_only_tools(std::sync::Arc::new(
            letibot_tools::builtins::retrieval::Unavailable,
        ))
        .unwrap();
        let raw = reg.tools_json();
        for d in [Dialect::Glm, Dialect::Qwen] {
            let ours = d.wiring(None).tools_json(&reg.schemas());
            assert_eq!(ours.len(), raw.len());
            assert_ne!(
                ours[0],
                raw[0],
                "{}: the registry's separators already match the template's",
                d.name()
            );
            assert!(ours[0].contains(r#""name": "read""#), "{}", ours[0]);
        }
    }

    /// `ToolRuntime::transcript_item` already renders the `NO_RESULT` envelope into
    /// `payload`, so a renderer that wrapped it again would hand the model two. Both dialects
    /// emit `payload` verbatim, and the marker appears once in what they emit.
    #[test]
    fn a_tool_result_is_wrapped_exactly_once() {
        let payload = "NO_RESULT\noutcome: abstained\nreason: nothing to read";
        let item = TranscriptItem::ToolResult {
            call_id: "c1".into(),
            name: "read".into(),
            outcome: letibot_transcript::ToolOutcome::Abstained {
                reason: "nothing to read".into(),
            },
            payload: payload.into(),
            edits: Vec::new(),
            origin: None,
            media: None,
            ran_ms: None,
            decision: None,
            blobs: Vec::new(),
        };
        let prefix = StablePrefix {
            system: "be terse".into(),
            tools_json: vec![],
        };
        for d in [Dialect::Glm, Dialect::Qwen] {
            let got = spans_to_string(
                &d.wiring(None)
                    .renderer
                    .render(&prefix, std::slice::from_ref(&item)),
            );
            assert_eq!(
                got.matches("NO_RESULT").count(),
                1,
                "{}: the envelope is rendered twice, so the model reads two: {got}",
                d.name()
            );
            assert!(got.contains(payload), "{}: {got}", d.name());
        }
    }

    /// The same fact on the pair that matters: the payload comes from `ToolRuntime`, not from a
    /// fixture, and it is the model's bytes whole and once. A renderer that wrapped it again
    /// would put one envelope around another.
    #[test]
    fn the_model_reads_the_runtime_s_payload_once() {
        let result = letibot_tools::ToolResult::new(
            "call-7",
            "bash",
            letibot_transcript::ToolOutcome::Failed {
                reason: "exit 2".into(),
            },
        )
        .with_payload("ls: /nope: No such file or directory");
        let item = letibot_tools::ToolRuntime::transcript_item(&result);
        let TranscriptItem::ToolResult { payload, .. } = &item else {
            unreachable!("transcript_item builds a tool result")
        };
        let prefix = StablePrefix {
            system: "be terse".into(),
            tools_json: vec![],
        };
        for d in [Dialect::Glm, Dialect::Qwen] {
            let got = spans_to_string(
                &d.wiring(None)
                    .renderer
                    .render(&prefix, std::slice::from_ref(&item)),
            );
            assert_eq!(
                got.matches(payload.as_str()).count(),
                1,
                "{}: the runtime's payload is not the model's bytes once: {got}",
                d.name()
            );
            assert!(
                !got.contains("NO_RESULT"),
                "{}: a second envelope was wrapped around the payload: {got}",
                d.name()
            );
        }
    }

    #[test]
    fn a_system_update_is_renderable_on_both() {
        // On Qwen a `System` item past position 0 makes the shipped template raise.
        // The daemon must never build one, and this is where that is decided.
        let qwen = Dialect::Qwen.wiring(None);
        assert!(matches!(
            qwen.system_update(1, "now in Russian"),
            TranscriptItem::User { .. }
        ));
        let glm = Dialect::Glm.wiring(None);
        assert!(matches!(
            glm.system_update(1, "now in Russian"),
            TranscriptItem::System { .. }
        ));
    }

    /// `Session::append_items` seam: the ledger keeps one row per tool result, while the prompt those rows build is the template's one user turn for the run.
    /// A byte vocabulary makes the check exact: every id decodes to its tokenized byte, so the ledger text compares against the template's bytes.
    #[test]
    fn the_ledger_keeps_a_row_per_result_under_one_user_turn() {
        use letibot_tokencore::Vocab;
        use letibot_turn::events::NullSink;

        let w = Dialect::Qwen.wiring(None);
        let spec = w.spec().clone();
        let literals: Vec<String> = spec
            .control_tokens
            .iter()
            .map(|t| t.literal.to_string())
            .collect();
        let eog: Vec<String> = spec
            .stop_tokens
            .iter()
            .map(|t| t.literal.to_string())
            .collect();
        let vocab = std::sync::Arc::new(Vocab::bytes(
            literals.iter().map(String::as_str),
            eog.iter().map(String::as_str),
        ));
        let engine = letibot_turn::TurnEngine::new(
            vocab.clone(),
            w.renderer.clone(),
            w.parser.clone(),
            letibot_http::Endpoint::new("127.0.0.1", 1),
            letibot_backend::BackendCaps::OWN_SERVER,
            "qwen",
            serde_json::json!({}),
        )
        .expect("the fixture resolves against a byte vocabulary");
        let prefix = StablePrefix {
            system: "be terse".into(),
            tools_json: vec![],
        };
        let mut session = engine.open("t20", &prefix).expect("a session");
        let mut sink = NullSink;

        // The assistant asks for two reads in one message.
        let ask = TranscriptItem::Assistant {
            text: String::new(),
            tool_calls: vec![
                letibot_transcript::ToolCall {
                    id: "c1".into(),
                    name: "read".into(),
                    arguments: r#"{"path":"a"}"#.into(),
                },
                letibot_transcript::ToolCall {
                    id: "c2".into(),
                    name: "read".into(),
                    arguments: r#"{"path":"b"}"#.into(),
                },
            ],
            truncated: false,
        };
        session
            .append_items(&engine, std::slice::from_ref(&ask), &mut sink)
            .expect("the ask lands");
        let before_rows = session.ledger.rows().len();
        let before = vocab
            .detokenize(session.ledger.tokens(), true)
            .expect("the fixture's own bytes");

        // Both results arrive in ONE round, which is the batch `append_items` is handed.
        let results: Vec<TranscriptItem> = [("c1", "A"), ("c2", "B")]
            .into_iter()
            .map(|(call_id, payload)| TranscriptItem::ToolResult {
                call_id: call_id.into(),
                name: "read".into(),
                outcome: letibot_transcript::ToolOutcome::Ok,
                payload: payload.into(),
                edits: Vec::new(),
                origin: None,
                media: None,
                ran_ms: None,
                decision: None,
                blobs: Vec::new(),
            })
            .collect();
        session
            .append_items(&engine, &results, &mut sink)
            .expect("the results land");

        // One row per item...
        assert_eq!(
            session.ledger.rows().len(),
            before_rows + 2,
            "the ledger is append-only and takes one row per item"
        );
        // ...and ONE user turn carrying both results in the prompt.
        let after = vocab
            .detokenize(session.ledger.tokens(), true)
            .expect("the fixture's own bytes");
        let added = after
            .strip_prefix(&before)
            .expect("appending only ever extends the ledger");
        assert_eq!(
            added,
            "<|im_end|>\n<|im_start|>user\n<tool_response>\nA\n</tool_response>\n<tool_response>\nB\n</tool_response><|im_end|>\n",
            "the assistant's turn closes, then the template's one user turn"
        );
        assert_eq!(
            added.matches("<|im_start|>user").count(),
            1,
            "the two results must not open a turn each: {added}"
        );
    }

    /// Measured rather than assumed. What a dialect needs from a served template is the
    /// boundaries its OWN renderer writes: the set must be non-empty (a filter that matched nothing
    /// would let every template match every dialect), each dialect must drive its own shipped
    /// template, and neither may claim the other's. That exclusivity is what lets a template edited
    /// in its text still be recognised instead of refused.
    #[test]
    fn each_dialect_is_claimed_by_what_its_own_template_writes() {
        for d in [Dialect::Glm, Dialect::Qwen] {
            let other = match d {
                Dialect::Glm => Dialect::Qwen,
                Dialect::Qwen => Dialect::Glm,
            };
            let lits = d.template_literals();
            // Byte lengths only: these literals are control tokens, and a literal written into a
            // log line or a prompt is tokenised as one by the server rather than read as text.
            let lens: Vec<usize> = lits.iter().map(|l| l.len()).collect();
            assert!(
                !lits.is_empty(),
                "{:?}: nothing was measured, so ANY template would match it",
                d
            );
            assert!(
                d.drives_template(d.wiring(None).spec().template.as_ref()),
                "{:?}: its own shipped template does not drive it, so the set is wrong: {lens:?}",
                d
            );
            assert!(
                !d.drives_template(other.wiring(None).spec().template.as_ref()),
                "{:?} claims the {:?} template as well; its boundary set is {} literals of {:?} bytes",
                d,
                other,
                lits.len(),
                lens
            );
        }
    }

    /// The fix's whole claim, measured on the server's own bytes: both versions of the live darwin
    /// template are qwen, and neither is GLM. v2 is the edit that refused every `local.darwin`
    /// start when detection compared the shipped bytes instead.
    #[test]
    fn the_live_darwin_template_is_qwen_in_both_versions() {
        for (body, tag) in [
            (
                include_str!("../tests/fixtures/darwin-template-v1.jinja"),
                "v1",
            ),
            (
                include_str!("../tests/fixtures/darwin-template-v2.jinja"),
                "v2",
            ),
        ] {
            assert!(
                Dialect::Qwen.drives_template(body),
                "{tag}: every qwen boundary is present, so qwen drives it"
            );
            assert!(
                !Dialect::Glm.drives_template(body),
                "{tag}: the darwin template is not GLM's, and must not be claimed by it"
            );
        }
    }

    /// The qwen4 door's alias names the Qwen dialect: a live test run against it sets
    /// `LETIBOT_MODEL_ALIAS=qwen4-35b-a3b` and must tokenize with Qwen's template.
    #[test]
    fn the_qwen4_alias_parses_as_the_qwen_dialect() {
        assert_eq!(Dialect::parse("qwen4"), Some(Dialect::Qwen));
        assert_eq!(Dialect::parse("qwen4-35b-a3b"), Some(Dialect::Qwen));
        assert_eq!(Dialect::parse("qwen-3.8-flash-next"), Some(Dialect::Qwen));
        assert_eq!(Dialect::parse("glm-5.3-flash"), Some(Dialect::Glm));
        assert_eq!(Dialect::parse("no-such-model"), None);
    }
}
