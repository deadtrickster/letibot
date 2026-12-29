//! A fold's summary request must carry the SAME head as the live turn it folds, because a
//! server-rendered template (llama-server) hashes and caches from the first token: a template
//! switch that differs at the head re-prefills the whole conversation cold.

mod support {
    pub mod chatml;
}

use std::sync::{Arc, Mutex};

use letibot_backend::{
    BackendCaps, BackendError, Completion, Delta, Finish, MessagesBackend, Meter, StreamFlow,
    TurnCost, TurnRequest,
};
use letibot_dialect::{DialectSpec, StablePrefix};
use letibot_tokencore::Vocab;
use letibot_transcript::{Speaker, TranscriptItem, UserPart};
use letibot_turn::compaction::Answerer;
use letibot_turn::{Endpoint, NoSteering, PromptRenderer, RecordingSink, TurnEngine};

use support::chatml::{ChatMlParser, ChatMlRenderer};

fn byte_vocab(spec: &DialectSpec) -> Arc<Vocab> {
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
    Arc::new(Vocab::bytes(
        literals.iter().map(String::as_str),
        eog.iter().map(String::as_str),
    ))
}

fn engine() -> TurnEngine {
    let renderer = ChatMlRenderer::default();
    let vocab = byte_vocab(renderer.spec());
    TurnEngine::new(
        vocab,
        Arc::new(renderer),
        Arc::new(ChatMlParser),
        Endpoint::new("127.0.0.1", 1),
        BackendCaps::OWN_SERVER,
        "chatml",
        serde_json::json!({}),
    )
    .expect("the fixture resolves against a byte vocabulary")
}

fn user(text: &str) -> TranscriptItem {
    TranscriptItem::User {
        speaker: Speaker::Operator,
        parts: vec![UserPart::Text { text: text.into() }],
    }
}

/// A self-hosted chat-completions door as the operator's `deepseek41` entry is built: no vendor
/// fields, so the registry gives it the template kwarg (`enable_thinking`) as its thinking switch.
fn template_kwarg_door() -> &'static letibot_provider::Preset {
    // Once: the tests share the file, and one rewriting it is another reading it empty.
    static DOOR: std::sync::OnceLock<&'static letibot_provider::Preset> =
        std::sync::OnceLock::new();
    DOOR.get_or_init(write_template_kwarg_door)
}

fn write_template_kwarg_door() -> &'static letibot_provider::Preset {
    let dir = std::env::temp_dir().join(format!(
        "letibot-fold-head-{}-{}",
        std::process::id(),
        "door"
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("providers.toml");
    std::fs::write(
        &file,
        "[provider.r599-fold]\nprotocol = \"chat-completions\"\n\
         url = \"http://127.0.0.1:1/v1/chat/completions\"\n\
         model = \"deepseek-v4.1-flash\"\nkey = \"none\"\nhosting = \"self\"\nwindow = 262144\n",
    )
    .unwrap();
    let preset = letibot_provider::registry::lookup("r599-fold", Some(&file))
        .unwrap_or_else(|e| panic!("the door entry was refused: {e}"));
    assert!(
        matches!(
            preset.compat.thinking_off,
            letibot_provider::presets::ThinkingOff::TemplateKwarg(_)
        ),
        "the fixture door must be a template-switch door, got {:?}",
        preset.compat.thinking_off
    );
    preset
}

fn door_provider() -> letibot_provider::OpenAiProvider {
    let preset = template_kwarg_door();
    let creds = letibot_provider::Credentials {
        key: "none".into(),
        from: "test".into(),
        prices: Default::default(),
        url: Some("http://127.0.0.1:1/v1/chat/completions".into()),
    };
    let provider =
        letibot_provider::OpenAiProvider::new(preset, Some("deepseek-v4.1-flash"), creds)
            .with_self_hosted(true)
            // What the daemon learns from `/props`: a template-rendered server takes a later system
            // message as a user turn, and this fixture must not touch the network to ask.
            .with_mid_system(Some(letibot_provider::MidSystem::AsUser))
            .with_session("s-r599");
    assert!(
        provider.thinking_off_reshapes_the_prompt(),
        "the fixture door's thinking switch is rendered by its template"
    );
    provider
}

/// A door that records the exact chat-completions JSON it would post, and answers with a short
/// record. No network: the body is built by the provider's own builder.
struct RecordingDoor {
    provider: letibot_provider::OpenAiProvider,
    bodies: Mutex<Vec<serde_json::Value>>,
    /// `(thinking, text)` per answer, in order; past its end every answer is the short record.
    script: Mutex<std::collections::VecDeque<(String, String)>>,
}

impl RecordingDoor {
    fn new() -> Self {
        RecordingDoor {
            provider: door_provider(),
            bodies: Mutex::new(Vec::new()),
            script: Mutex::default(),
        }
    }

    fn answering(script: &[(&str, &str)]) -> Self {
        let door = Self::new();
        *door.script.lock().unwrap_or_else(|e| e.into_inner()) = script
            .iter()
            .map(|(thought, text)| (thought.to_string(), text.to_string()))
            .collect();
        door
    }

    fn bodies(&self) -> Vec<serde_json::Value> {
        self.bodies
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }
}

impl MessagesBackend for RecordingDoor {
    fn caps(&self) -> BackendCaps {
        MessagesBackend::caps(&self.provider)
    }
    fn name(&self) -> &str {
        MessagesBackend::name(&self.provider)
    }
    fn model(&self) -> &str {
        MessagesBackend::model(&self.provider)
    }
    fn authority(&self) -> String {
        MessagesBackend::authority(&self.provider)
    }
    fn progress_on_the_stream(&self) -> bool {
        MessagesBackend::progress_on_the_stream(&self.provider)
    }
    fn thinking_off_reshapes_the_prompt(&self) -> bool {
        MessagesBackend::thinking_off_reshapes_the_prompt(&self.provider)
    }
    fn complete(
        &self,
        req: &TurnRequest<'_>,
        on_delta: &mut dyn FnMut(&Delta) -> StreamFlow,
    ) -> Result<Completion, BackendError> {
        self.answer(self.provider.body(req)?, on_delta)
    }
}

impl RecordingDoor {
    fn answer(
        &self,
        body: serde_json::Value,
        on_delta: &mut dyn FnMut(&Delta) -> StreamFlow,
    ) -> Result<Completion, BackendError> {
        self.bodies
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(body);
        let (reasoning, text) = self
            .script
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .pop_front()
            .unwrap_or_else(|| (String::new(), "## Objective\n- the record".into()));
        if !reasoning.is_empty() {
            let _ = on_delta(&Delta::Reasoning(reasoning.clone()));
        }
        if !text.is_empty() {
            let _ = on_delta(&Delta::Text(text.clone()));
        }
        Ok(Completion {
            text,
            reasoning,
            tool_calls: Vec::new(),
            finish: Finish::Stop,
            cost: TurnCost {
                meter: Meter::Metered,
                prompt_tokens: 100,
                cached_tokens: 0,
                generated_tokens: 4,
                wall_ms: 1,
                micros_usd: None,
            },
            raw_usage: None,
            thoughts: Vec::new(),
        })
    }
}

struct NoBodies;

impl letibot_turn::evict::BodyStore for NoBodies {
    fn keep(&self, _tool: &str, _body: &[u8]) -> Option<String> {
        None
    }
}

fn tools() -> Vec<String> {
    vec![
        r#"{"type":"function","function":{"name":"read","description":"read a file","parameters":{"type":"object","properties":{"path":{"type":"string"}},"required":["path"]}}}"#.to_string(),
        r#"{"type":"function","function":{"name":"bash","description":"run a command","parameters":{"type":"object","properties":{"cmd":{"type":"string"}},"required":["cmd"]}}}"#.to_string(),
    ]
}

fn prefix() -> StablePrefix {
    StablePrefix {
        system: "You are a terse coding agent.".into(),
        tools_json: tools(),
    }
}

/// The fold's summary request and the live turn of one session must send the same head: the same
/// system message and tool schemas, and the same request fields a server-rendered template reads
/// to place its preamble. A difference in any of them starts the server's LCP at token 0 or thereabouts,
/// and the summary of a 200k conversation prefills all of it cold.
#[test]
fn a_folds_summary_request_carries_the_same_head_as_the_live_turn() {
    let mut engine = engine();
    let prefix = prefix();
    let door = RecordingDoor::new();
    let mut sink = RecordingSink::new();

    // The live turn: a session opened on the prefix, one operator turn answered by the door.
    let mut session = engine.open("s-r599", &prefix).unwrap();
    session
        .append_items(&engine, &[user("the operator's question")], &mut sink)
        .unwrap();
    engine
        .run_turn_messages(
            &mut session,
            &mut sink,
            &mut NoSteering,
            &door,
            &prefix.system,
            &prefix.tools_json,
            None,
        )
        .expect("the live turn is answered");

    // The fold of the same session: a scratch summary over its items, provider-answered.
    let items = vec![
        user("the operator's question"),
        TranscriptItem::Assistant {
            text: "the first answer".into(),
            tool_calls: vec![],
            truncated: false,
        },
        user("a follow-up"),
        TranscriptItem::Assistant {
            text: "the second answer".into(),
            tool_calls: vec![],
            truncated: false,
        },
    ];
    let answerer = Answerer::Provider {
        backend: &door,
        system: &prefix.system,
        tools_json: &prefix.tools_json,
    };
    let mut quiet = RecordingSink::new();
    let _harvest = letibot_turn::summarise_first_half(
        &mut engine,
        &prefix,
        "s-r599#overrun",
        &items,
        2,
        &[],
        &NoBodies,
        &mut quiet,
        &answerer,
        None,
        usize::MAX,
    )
    .expect("the fold's summary is answered");

    let bodies = door.bodies();
    assert_eq!(bodies.len(), 2, "one live request and one fold request");
    let live = &bodies[0];
    let fold = &bodies[1];

    assert_eq!(
        live["messages"][0], fold["messages"][0],
        "the system message must be byte-identical:\nlive {}\nfold {}",
        live["messages"][0], fold["messages"][0]
    );
    assert_eq!(
        live["tools"], fold["tools"],
        "the tools JSON must be byte-identical:\nlive {}\nfold {}",
        live["tools"], fold["tools"]
    );
    // Every top-level field the server renders into its preamble: the template kwargs (the fold
    // must not ask a template-switch door to think differently), the thinking object, the model
    // and the prompt cache key. Only `messages` (the slice itself) and `max_tokens` (the fold's
    // own cap) may differ.
    let key_set = |b: &serde_json::Value| -> std::collections::BTreeSet<String> {
        b.as_object()
            .expect("a request object")
            .keys()
            .filter(|k| !matches!(k.as_str(), "messages" | "max_tokens"))
            .cloned()
            .collect()
    };
    let mut keys = key_set(live);
    keys.extend(key_set(fold));
    for key in keys {
        assert_eq!(
            live.get(&key),
            fold.get(&key),
            "request field `{key}` differs between the live turn and the fold's summary:\n\
             live {}\nfold {}",
            live.get(&key).unwrap_or(&serde_json::Value::Null),
            fold.get(&key).unwrap_or(&serde_json::Value::Null)
        );
    }
}

/// A thought that never reaches a record: `finish_reason: stop`, and `content` empty.
const PONDERED: &str = "I should name every file. Let me check which ones were read.";

/// Darwin's answer to a real fold: `finish_reason: stop`, `content` empty, and the whole record in
/// `reasoning_content`.
fn drafted() -> String {
    let mut record = String::from(
        "## Objective\n- carry the work across\n\n## Important Details\n- (none)\n\n\
         ## Work State\n\n### Completed\n- the reads\n\n### Active\n- (none)\n\n\
         ### Blocked\n- (none)\n\n## Next Move\n1. write the fix\n\n## Relevant Files",
    );
    for i in 0..40 {
        record.push_str(&format!("\n- crates/turn/src/file_{i}.rs: read"));
    }
    record
}

/// Forty files read, so a record that names one of them is sent back for its gaps.
fn forty_files() -> Vec<TranscriptItem> {
    let mut items = vec![user("read them all")];
    for i in 0..40 {
        items.push(TranscriptItem::Assistant {
            text: String::new(),
            tool_calls: vec![letibot_transcript::ToolCall {
                id: format!("r{i}"),
                name: "read".into(),
                arguments: format!(r#"{{"path":"crates/turn/src/file_{i}.rs"}}"#),
            }],
            truncated: false,
        });
        items.push(TranscriptItem::ToolResult {
            call_id: format!("r{i}"),
            name: "read".into(),
            outcome: letibot_transcript::ToolOutcome::Ok,
            payload: "the file's body".into(),
            edits: Vec::new(),
            origin: None,
            media: None,
            ran_ms: None,
            decision: None,
            blobs: Vec::new(),
        });
    }
    items
}

/// One in-place summary turn over [`forty_files`], and the rows the session holds after it.
fn summarise(
    door: &RecordingDoor,
) -> (
    Result<letibot_turn::CompactionOutcome, letibot_turn::TurnFailure>,
    Vec<TranscriptItem>,
) {
    let mut engine = engine();
    let prefix = prefix();
    let mut session = engine.open("s-r599", &prefix).unwrap();
    let mut sink = RecordingSink::new();
    session
        .append_items(&engine, &forty_files(), &mut sink)
        .unwrap();
    let ask = letibot_turn::SummaryAsk {
        budget: letibot_turn::summary_budget(262_144, 6_880, 16_384, 200_000),
        carried: "",
        template: None,
    };
    let out = letibot_turn::run_compaction(
        &mut engine,
        &mut session,
        &mut sink,
        &Answerer::Provider {
            backend: door,
            system: &prefix.system,
            tools_json: &prefix.tools_json,
        },
        &mut letibot_http::retry::Ladder::new(letibot_http::retry::Policy::none()),
        Some(&ask),
    );
    (out, session.items.clone())
}

const THIN: &str = "## Objective\n- carry the work across\n## Relevant Files\n\
                    - crates/turn/src/file_0.rs: read";

#[test]
fn a_record_written_in_the_thought_is_the_folds() {
    let door = RecordingDoor::answering(&[(&drafted(), "")]);
    let out = summarise(&door).0.expect("the record is in the thought");
    assert_eq!(out.summary, drafted());
    let bodies = door.bodies();
    assert_eq!(bodies.len(), 1, "nothing is asked twice");
    assert!(bodies[0].get("reasoning_budget_tokens").is_none());
}

/// Text is the answer whenever there is any: a draft in the thought does not replace it.
#[test]
fn a_record_in_the_text_is_taken_before_the_thoughts_draft() {
    let door = RecordingDoor::answering(&[(&drafted(), THIN), (&drafted(), THIN)]);
    assert_eq!(summarise(&door).0.unwrap().summary, THIN);
}

/// A thought alone, a record with gaps, a thought alone: the record in hand is the fold's.
#[test]
fn a_record_sent_back_for_its_gaps_stands_when_the_second_ask_only_thinks() {
    let door = RecordingDoor::answering(&[(PONDERED, ""), ("", THIN), (PONDERED, "")]);
    let (out, items) = summarise(&door);
    let out = out.expect("the first record is kept");
    assert_eq!(out.summary, THIN);
    assert!(out.fidelity.is_some_and(|f| !f.passed()));
    assert_eq!(door.bodies().len(), 3);
    assert!(
        matches!(items.last(), Some(TranscriptItem::Assistant { text, .. }) if text == THIN),
        "the failed second ask leaves no rows: {:?}",
        items.last()
    );
}

/// A real fold's second pass, shortened: the whole record in the thought after a first pass that
/// kept nothing. It was read as no record, and a third pass was asked for one.
const SECOND_PASS: &str = "\
## Objective
- One fix, one package: the harnessd tests in `stop_ends_the_daemon` fail on a loaded box.

## Important Details
- Operator leans to fixing the product, not the bound: \"a daemon that stays up 150 s after its last session for no reason is a real cost\".

## Work State
### Completed
- Read the rule and both tests; established the ack-before-close timing.

### Active
- Test file change not yet written: wait for `harnessd: session s-only` before `close_session`.

### Blocked
- The exact symptom (\"still up with nothing in it\") has NOT been reproduced at load 25 or 46-70.

## Next Move
1. Finish the three remaining sessions.rs edits.
2. `sh scripts/check-fmt.sh origin/main`, then push the branch only.

## Relevant Files
- crates/harnessd/src/cli.rs \u{2014} boot order: `registry.create_under` 1702-1709, socket bind 1715.
- spill/{push-build.sh,repro-loop.sh} \u{2014} the build and the load loops.";

#[test]
fn a_second_pass_that_answers_in_its_thought_is_a_record() {
    let door = RecordingDoor::answering(&[(PONDERED, ""), (SECOND_PASS, ""), (PONDERED, "")]);
    let out = summarise(&door).0.expect("the second pass is the record");
    assert_eq!(out.summary, SECOND_PASS);
}

#[test]
fn a_fuller_second_record_still_replaces_the_first() {
    let fuller = format!("{THIN}\n- crates/turn/src/file_1.rs: read");
    let door = RecordingDoor::answering(&[("", THIN), ("", &fuller)]);
    assert_eq!(summarise(&door).0.unwrap().summary, fuller);
    assert_eq!(door.bodies().len(), 2);
}

#[test]
fn a_summary_that_only_ever_thinks_has_no_text() {
    let door = RecordingDoor::answering(&[(PONDERED, ""), (PONDERED, ""), (PONDERED, "")]);
    assert_eq!(summarise(&door).0.unwrap().summary, "");
    assert_eq!(door.bodies().len(), 3);
}
