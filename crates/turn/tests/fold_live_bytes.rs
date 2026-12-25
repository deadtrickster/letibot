//! R615: a fold is the live conversation's own bytes with the summary instruction appended. A
//! server-rendered template caches from the first token, so any re-rendered or reduced message
//! before the instruction re-prefills the whole history cold.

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
use letibot_transcript::{Speaker, ToolCall, ToolOutcome, TranscriptItem, UserPart};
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

fn tool_call(id: &str, name: &str, args: &str) -> TranscriptItem {
    TranscriptItem::Assistant {
        text: String::new(),
        tool_calls: vec![ToolCall {
            id: id.into(),
            name: name.into(),
            arguments: args.into(),
        }],
        truncated: false,
    }
}

fn tool_result(id: &str, name: &str, payload: &str) -> TranscriptItem {
    TranscriptItem::ToolResult {
        call_id: id.into(),
        name: name.into(),
        outcome: ToolOutcome::Ok,
        payload: payload.into(),
        edits: Vec::new(),
        origin: None,
        media: None,
        ran_ms: None,
        decision: None,
        blobs: Vec::new(),
    }
}

fn assistant(text: &str) -> TranscriptItem {
    TranscriptItem::Assistant {
        text: text.into(),
        tool_calls: Vec::new(),
        truncated: false,
    }
}

/// The deepseek41 door as the daemon builds it: a self-hosted chat-completions entry whose
/// template takes a later system message as a user turn.
fn template_kwarg_door() -> &'static letibot_provider::Preset {
    static DOOR: std::sync::OnceLock<&'static letibot_provider::Preset> =
        std::sync::OnceLock::new();
    DOOR.get_or_init(|| {
        let dir = std::env::temp_dir().join(format!(
            "letibot-fold-live-bytes-{}-door",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("providers.toml");
        std::fs::write(
            &file,
            "[provider.deepseek41r615]\nprotocol = \"chat-completions\"\n\
             url = \"http://127.0.0.1:1/v1/chat/completions\"\n\
             model = \"deepseek-v4.1-flash\"\nkey = \"none\"\nhosting = \"self\"\nwindow = 262144\n",
        )
        .unwrap();
        let p = letibot_provider::registry::lookup("deepseek41r615", Some(&file))
            .unwrap_or_else(|e| panic!("the door entry was refused: {e}"));
        assert!(
            matches!(
                p.compat.thinking_off,
                letibot_provider::presets::ThinkingOff::TemplateKwarg(_)
            ),
            "the fixture door must be a template-switch door, got {:?}",
            p.compat.thinking_off
        );
        p
    })
}

fn door_provider() -> letibot_provider::OpenAiProvider {
    let preset = template_kwarg_door();
    let creds = letibot_provider::Credentials {
        key: "none".into(),
        from: "test".into(),
        prices: Default::default(),
        url: Some("http://127.0.0.1:1/v1/chat/completions".into()),
    };
    letibot_provider::OpenAiProvider::new(preset, Some("deepseek-v4.1-flash"), creds)
        .with_self_hosted(true)
        .with_mid_system(Some(letibot_provider::MidSystem::AsUser))
        .with_session("s-r615")
}

struct RecordingDoor {
    provider: letibot_provider::OpenAiProvider,
    bodies: Mutex<Vec<serde_json::Value>>,
}

impl RecordingDoor {
    fn new() -> Self {
        RecordingDoor {
            provider: door_provider(),
            bodies: Mutex::new(Vec::new()),
        }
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
        let body = self
            .provider
            .body(req)
            .map_err(|e| BackendError::Malformed(e.to_string()))?;
        self.bodies
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(body);
        let text = "## Objective\n- the record";
        let _ = on_delta(&Delta::Text(text.to_string()));
        Ok(Completion {
            text: text.to_string(),
            reasoning: String::new(),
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

/// A spill store that keeps every body it is handed: the harness's own spills do, and that is what
/// made `evict::reduce` rewrite old tool results in the fold's request.
struct Bodies(Mutex<Vec<String>>);

impl letibot_turn::evict::BodyStore for Bodies {
    fn keep(&self, _tool: &str, _body: &[u8]) -> Option<String> {
        let mut g = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let id = format!("body-{}", g.len());
        g.push(id.clone());
        Some(id)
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

/// The late tier a real seat carries: seat working sentences and standing notes.
const LATE: &str = "How work runs here:\n- A skill whose BODY is here was declared by whoever started this session, and its text arrives whole for the same reason the notes do.\n- The harness manages your context and compacts it when it must.\n\n### AGENTS.md\nnote-one: a note about the work\n";

fn live_system(prefix: &StablePrefix) -> String {
    format!(
        "{}{}{}",
        prefix.system,
        letibot_transcript::LATE_SYSTEM_MARK,
        LATE
    )
}

/// A history with tool calls and results: two complete exchanges and the exchange in flight.
fn history() -> Vec<TranscriptItem> {
    let big = "x".repeat(800);
    vec![
        user("first question"),
        tool_call("c1", "read", r#"{"path":"a.rs"}"#),
        tool_result("c1", "read", &big),
        assistant("the first answer"),
        user("second question"),
        tool_call("c2", "bash", r#"{"cmd":"ls"}"#),
        tool_result("c2", "bash", &big),
        assistant("the second answer"),
        user("third question"),
        tool_call("c3", "read", r#"{"path":"b.rs"}"#),
        tool_result("c3", "read", &big),
    ]
}

/// The live turn's body and the body (or bodies) any fold of the same history sends. `tight`
/// shrinks a rolling fold's room so the plan takes more than one pass.
fn bodies_of(
    items: &[TranscriptItem],
    rolling: bool,
    tight: bool,
) -> (serde_json::Value, Vec<serde_json::Value>) {
    let mut engine = engine();
    let prefix = prefix();
    let door = RecordingDoor::new();
    let mut sink = RecordingSink::new();
    let system = live_system(&prefix);

    let mut session = engine.open("s-r615", &prefix).unwrap();
    session.append_items(&engine, items, &mut sink).unwrap();
    engine
        .run_turn_messages(
            &mut session,
            &mut sink,
            &mut NoSteering,
            &door,
            &system,
            &prefix.tools_json,
            None,
        )
        .expect("the live turn is answered");

    let answerer = Answerer::Provider {
        backend: &door,
        system: &system,
        tools_json: &prefix.tools_json,
    };
    let mut quiet = RecordingSink::new();
    let store = Bodies(Mutex::new(Vec::new()));
    if rolling {
        let per_item: Vec<u64> = items
            .iter()
            .map(|i| match i {
                TranscriptItem::ToolResult { payload, .. } => payload.len() as u64 / 4 + 10,
                _ => 20,
            })
            .collect();
        let total: u64 = per_item.iter().sum();
        let wide = 1_000_000u64;
        let window = if tight {
            // The prefix, one pass's reserve and room for half the history: more than one pass.
            // At this size the reserve is its floor, not the window's margin, so it solves for itself.
            let w = 100 + letibot_turn::pass_reserve(0) + (total / 2).max(1);
            assert_eq!(
                letibot_turn::pass_reserve(w),
                letibot_turn::pass_reserve(0),
                "the reserve at a tight window is the floor"
            );
            w
        } else {
            wide
        };
        let plan = letibot_turn::plan_rolling(items, &per_item, 100, window).expect("a plan");
        let mut ladder = letibot_http::retry::Ladder::new(letibot_http::retry::Policy::new(0));
        let _ = letibot_turn::fold_rolling(
            &mut engine,
            &prefix,
            letibot_turn::RollingFold {
                scratch_id: "s-r615#overrun",
                items,
                per_item: &per_item,
                door: letibot_turn::RollingDoor {
                    window,
                    ledger_per_door: (1, 1),
                    prefix_tokens: 100,
                },
                halves: plan.n(),
                rows: &[],
                ceiling: letibot_turn::fold_item_ceiling(1_000_000),
            },
            &store,
            &mut quiet,
            &answerer,
            None,
            &mut ladder,
            &mut |_| {},
        )
        .expect("the fold is answered");
    } else {
        let split = items.len() / 2;
        let _ = letibot_turn::summarise_first_half(
            &mut engine,
            &prefix,
            "s-r615#overrun",
            items,
            split,
            &[],
            &store,
            &mut quiet,
            &answerer,
            None,
            letibot_turn::fold_item_ceiling(1_000_000),
        )
        .expect("the fold is answered");
    }

    let bodies = door.bodies();
    let live = bodies[0]["messages"].clone();
    let folds = bodies[1..].iter().map(|b| b["messages"].clone()).collect();
    (live, folds)
}

fn show_diff(live: &serde_json::Value, fold: &serde_json::Value) {
    let l = live.as_array().unwrap();
    let f = fold.as_array().unwrap();
    eprintln!("live {} messages, fold {} messages", l.len(), f.len());
    for i in 0..l.len().min(f.len()) {
        let a = serde_json::to_string(&l[i]).unwrap();
        let b = serde_json::to_string(&f[i]).unwrap();
        if a != b {
            eprintln!("first differing message {i}:");
            let at = a
                .bytes()
                .zip(b.bytes())
                .position(|(x, y)| x != y)
                .unwrap_or(a.len().min(b.len()));
            eprintln!(
                "  live={:?}",
                &a[at.saturating_sub(80)..a.len().min(at + 200)]
            );
            eprintln!(
                "  fold={:?}",
                &b[at.saturating_sub(80)..b.len().min(at + 200)]
            );
            break;
        }
    }
}

fn assert_fold_prefix(live: &serde_json::Value, fold: &serde_json::Value, what: &str) {
    let l = live.as_array().unwrap();
    let f = fold.as_array().unwrap();
    assert!(
        f.len() >= 2,
        "{what}: the fold carries at least the system and late turns"
    );
    let kept = f.len() - 1;
    assert!(
        kept <= l.len(),
        "{what}: the fold's history is not longer than the live history"
    );
    if serde_json::to_string(&f[..kept]).unwrap() != serde_json::to_string(&l[..kept]).unwrap() {
        show_diff(live, fold);
    }
    assert_eq!(
        serde_json::to_string(&f[..kept]).unwrap(),
        serde_json::to_string(&l[..kept]).unwrap(),
        "{what}: every message before the instruction must be the live turn's own bytes"
    );
    let instruction = f.last().unwrap()["content"].as_str().unwrap_or_default();
    assert!(
        instruction.contains("this record stands in for"),
        "{what}: the fold ends with its instruction, got {instruction:?}"
    );
}

#[test]
fn a_rolling_fold_sends_the_live_turns_messages_then_the_instruction() {
    let items = history();
    let (live, folds) = bodies_of(&items, true, false);
    assert_eq!(folds.len(), 1, "one pass over the whole history");
    let fold = &folds[0];
    assert_fold_prefix(&live, fold, "rolling fold");
    let l = live.as_array().unwrap();
    let f = fold.as_array().unwrap();
    assert_eq!(
        f.len(),
        l.len() + 1,
        "the rolling fold over the whole history is the live turn plus its instruction"
    );
}

#[test]
fn a_first_half_fold_prefix_matches_the_live_turn_up_to_its_slice() {
    let items = history();
    let (live, folds) = bodies_of(&items, false, false);
    assert_eq!(folds.len(), 1, "one half");
    assert_fold_prefix(&live, &folds[0], "first-half fold");
}

#[test]
fn every_pass_of_a_rolling_fold_sends_its_slice_verbatim() {
    let items = history();
    let (live, folds) = bodies_of(&items, true, true);
    assert!(
        folds.len() > 1,
        "a tight window takes more than one pass: {}",
        folds.len()
    );
    assert_fold_prefix(&live, &folds[0], "rolling fold's first pass");
    let full = "x".repeat(800);
    for (at, fold) in folds.iter().enumerate() {
        let f = fold.as_array().unwrap();
        let instruction = f.last().unwrap()["content"].as_str().unwrap_or_default();
        assert!(
            instruction.contains("this record stands in for"),
            "pass {} ends with its instruction: {instruction:?}",
            at + 1
        );
        for m in f.iter().filter(|m| m["role"] == "tool") {
            assert_eq!(
                m["content"].as_str().unwrap_or_default(),
                full,
                "pass {} must send the tool result body the live turn sent, not a stub",
                at + 1
            );
        }
    }
}
