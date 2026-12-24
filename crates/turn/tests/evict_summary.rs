//! What the summary turn is shown, R615: the live conversation's own items verbatim with the
//! instruction appended, never a span rewritten with `[evicted ...]` stubs. A long fake
//! conversation of finished calls, and a backend that records the items it was handed; the
//! eviction decision is still made, reported and addressable off the harvest.

mod support {
    pub mod canned;
    pub mod chatml;
}

use std::sync::{Mutex, MutexGuard, OnceLock};

use letibot_backend::{BackendCaps, BackendError, Completion, Delta, StreamFlow, TurnRequest};
use letibot_dialect::StablePrefix;
use letibot_tokencore::Vocab;
use letibot_transcript::{Speaker, SystemOrigin, ToolCall, ToolOutcome, TranscriptItem, UserPart};
use letibot_turn::compaction::Answerer;
use letibot_turn::{NullSink, TurnEngine};

use support::canned::Canned;
use support::chatml::{ChatMlParser, ChatMlRenderer};

/// One body in the fake conversation, in KiB: long enough that the bytes are the point.
const BODY: usize = 8;

fn vocab() -> std::sync::Arc<Vocab> {
    static VOCAB: OnceLock<std::sync::Arc<Vocab>> = OnceLock::new();
    VOCAB
        .get_or_init(|| {
            let p = letibot_tokencore::apparatus::gguf_path();
            assert!(p.is_file(), "no vocabulary GGUF at {}", p.display());
            std::sync::Arc::new(letibot_llama::load(&p).expect("the vocabulary must load"))
        })
        .clone()
}

fn serial() -> MutexGuard<'static, ()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(()))
        .lock()
        .unwrap_or_else(|e| e.into_inner())
}

fn engine() -> TurnEngine {
    // The summary goes to the provider, so the local endpoint is never asked; a server that
    // serves nothing refuses anything that reaches it.
    let idle = Canned::serve(Vec::new(), 0);
    TurnEngine::new(
        vocab(),
        std::sync::Arc::new(ChatMlRenderer::default()),
        std::sync::Arc::new(ChatMlParser),
        idle.endpoint.clone(),
        BackendCaps::OWN_SERVER,
        "canned",
        serde_json::json!({}),
    )
    .expect("the fixture dialect resolves against Qwen's vocabulary")
}

/// A provider that answers with one line and records the items each request carried.
struct Recorder {
    seen: Mutex<Vec<Vec<TranscriptItem>>>,
}

impl Recorder {
    fn new() -> Recorder {
        Recorder {
            seen: Mutex::new(Vec::new()),
        }
    }

    /// The items of the last request the provider was handed.
    fn asked(&self) -> Vec<TranscriptItem> {
        self.seen
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .last()
            .cloned()
            .expect("the provider was never asked for a record")
    }
}

impl letibot_backend::MessagesBackend for Recorder {
    fn caps(&self) -> BackendCaps {
        BackendCaps::METERED_API
    }
    fn name(&self) -> &str {
        "deepseek"
    }
    fn model(&self) -> &str {
        "deepseek-chat"
    }
    fn authority(&self) -> String {
        "api.deepseek.com".into()
    }
    fn complete(
        &self,
        req: &TurnRequest<'_>,
        on_delta: &mut dyn FnMut(&Delta) -> StreamFlow,
    ) -> Result<Completion, BackendError> {
        self.seen
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(req.items.to_vec());
        let text = "## Objective\n- evict what the record does not need\n";
        let _ = on_delta(&Delta::Text(text.into()));
        Ok(Completion {
            text: text.into(),
            reasoning: String::new(),
            tool_calls: Vec::new(),
            finish: letibot_backend::Finish::Stop,
            cost: letibot_backend::TurnCost {
                meter: letibot_backend::Meter::Metered,
                prompt_tokens: 100,
                cached_tokens: 0,
                generated_tokens: 12,
                wall_ms: 5,
                micros_usd: Some(3),
            },
            raw_usage: None,
            thoughts: Vec::new(),
        })
    }
}

fn user(text: &str) -> TranscriptItem {
    TranscriptItem::User {
        speaker: Speaker::Operator,
        parts: vec![UserPart::Text { text: text.into() }],
    }
}

/// A body of [`BODY`] KiB, marked so a test can say whether it reached the summary turn.
fn body(mark: &str) -> String {
    let mut s = format!("{mark}\n");
    while s.len() < BODY * 1024 {
        s.push_str("the quick brown fox jumps over the lazy dog, and again, and again\n");
    }
    s
}

fn call(id: &str, name: &str, arguments: &str) -> TranscriptItem {
    TranscriptItem::Assistant {
        text: String::new(),
        tool_calls: vec![ToolCall {
            id: id.into(),
            name: name.into(),
            arguments: arguments.into(),
        }],
        truncated: false,
    }
}

fn result(id: &str, name: &str, outcome: ToolOutcome, payload: String) -> TranscriptItem {
    TranscriptItem::ToolResult {
        call_id: id.into(),
        name: name.into(),
        outcome,
        payload,
        edits: Vec::new(),
        origin: None,
        media: None,
        ran_ms: None,
        decision: None,
        blobs: Vec::new(),
    }
}

fn read(id: &str, path: &str, mark: &str) -> [TranscriptItem; 2] {
    [
        call(id, "read", &format!(r#"{{"path":"{path}"}}"#)),
        result(id, "read", ToolOutcome::Ok, body(mark)),
    ]
}

fn bash(id: &str, command: &str, mark: &str) -> [TranscriptItem; 2] {
    [
        call(id, "bash", &format!(r#"{{"command":"{command}"}}"#)),
        result(id, "bash", ToolOutcome::Ok, body(mark)),
    ]
}

fn task_result(id: &str, child: &str, mark: &str) -> [TranscriptItem; 2] {
    [
        call(id, "task_result", &format!(r#"{{"task":"{child}"}}"#)),
        result(id, "task_result", ToolOutcome::Ok, body(mark)),
    ]
}

/// What the summary turn was shown for one call, cut to something a failure message can print.
fn shown(items: &[TranscriptItem], id: &str) -> String {
    let payload = items
        .iter()
        .find_map(|i| match i {
            TranscriptItem::ToolResult {
                call_id, payload, ..
            } if call_id == id => Some(payload.as_str()),
            _ => None,
        })
        .unwrap_or("<no such call>");
    let head: String = payload.chars().take(240).collect();
    format!("{head:?} ({} byte(s))", payload.len())
}

fn bytes(items: &[TranscriptItem]) -> usize {
    items.iter().map(TranscriptItem::bytes).sum()
}

/// The plan rows the session is working from, as the fold is handed them. `src/b.rs` is named by
/// one of them, so that read is the one the eviction may not touch.
fn plan() -> Vec<String> {
    vec![
        "finish src/b.rs and land it".to_string(),
        "keep the record's sections in order".to_string(),
    ]
}

/// A long conversation where most of the bytes are bodies: two windows of one file, a command run
/// twice, a subagent that answered, a failure whose body is the evidence, a file the plan still
/// names, and the exchange in hand.
fn conversation() -> Vec<TranscriptItem> {
    let mut items = vec![user("read the tree and tell me what is wrong")];
    items.extend(read("c1", "src/a.rs", "FIRST-READ-OF-A"));
    items.extend(read("c2", "src/a.rs", "SECOND-READ-OF-A"));
    items.extend(bash("c3", "cargo test", "FIRST-CARGO-TEST"));
    items.extend(bash("c4", "cargo test", "SECOND-CARGO-TEST"));
    items.extend(task_result("c5", "s-abc", "THE-SUBAGENT-REPORT"));
    items.extend([
        call("c8", "bash", r#"{"command":"cargo build"}"#),
        result(
            "c8",
            "bash",
            ToolOutcome::Failed {
                reason: "exit 101".into(),
            },
            body("THE-BUILD-ERROR"),
        ),
    ]);
    items.push(user("get the subagent's answer and look at b"));
    items.extend(read("c6", "src/b.rs", "READ-OF-B"));
    items.push(user("now write it up"));
    items.extend(read("c7", "src/b.rs", "READ-OF-B-IN-HAND"));
    items
}

/// The store the summary turn's evictions land in: ids of its own minting, so a test can ask which
/// body went under the id a unit carries.
#[derive(Default)]
struct Kept(std::sync::Mutex<std::collections::BTreeMap<String, String>>);

impl letibot_turn::evict::BodyStore for Kept {
    fn keep(&self, _tool: &str, body: &[u8]) -> Option<String> {
        let mut held = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let id = format!("u{}", held.len());
        held.insert(id.clone(), String::from_utf8_lossy(body).into_owned());
        Some(id)
    }
}

impl Kept {
    fn of(&self, id: &str) -> Option<String> {
        self.0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(id)
            .cloned()
    }
}

/// The summary turn over the whole conversation, with the plan beside it.
fn summarise(
    items: &[TranscriptItem],
    rows: &[String],
    tag: &str,
) -> (Recorder, letibot_turn::Harvest, Kept) {
    let mut engine = engine();
    let prefix = StablePrefix {
        system: "be terse".into(),
        tools_json: vec![],
    };
    let recorder = Recorder::new();
    let answerer = Answerer::Provider {
        backend: &recorder,
        system: "be terse",
        tools_json: &[],
    };
    let mut sink = NullSink;
    let kept = Kept::default();
    let harvest = letibot_turn::summarise_first_half(
        &mut engine,
        &prefix,
        &format!("{tag}#scratch"),
        items,
        items.len(),
        rows,
        &kept,
        &mut sink,
        &answerer,
        // No measured pair: this test asks what the record holds, not what the row says.
        None,
        usize::MAX,
    )
    .expect("the summary turn answers");
    (recorder, harvest, kept)
}

/// R615: the summary turn is handed the live conversation's own items with the instruction
/// appended, not a span rewritten with stubs - and the eviction decision is still made and
/// reported, addressable off the harvest.
#[test]
fn the_summary_turn_is_shown_the_evicted_span() {
    let _lock = serial();
    let Some(_) = letibot_llama::apparatus::present_gguf() else {
        return;
    };
    let items = conversation();
    let before = bytes(&items);
    let (recorder, harvest, kept) = summarise(&items, &plan(), "evict-the-span");
    assert!(!harvest.summary.is_empty(), "a record came back");
    let asked = recorder.asked();

    // R615: the request is the live span's own items, in order, with the instruction at the end.
    // A server-rendered door caches the conversation, so any rewrite before the instruction
    // re-prefills the whole history cold.
    assert_eq!(
        asked.len(),
        items.len() + 1,
        "the fold is the live conversation plus one instruction"
    );
    assert_eq!(
        &asked[..items.len()],
        &items[..],
        "every message before the instruction is the live conversation's own bytes"
    );
    match asked.last() {
        Some(TranscriptItem::System { text, origin }) => {
            assert_eq!(
                text,
                letibot_turn::SUMMARY_INSTRUCTION,
                "the fold ends with the summary instruction"
            );
            assert_eq!(
                *origin,
                SystemOrigin::Update,
                "the instruction is appended, not a new head"
            );
        }
        other => panic!("the fold's last item is its instruction, got {other:?}"),
    }

    // R615: a read of the same file twice keeps both bodies in the request - it is the live
    // bytes - and no stub stands where the superseded one was.
    assert!(
        shown(&asked, "c1").contains("FIRST-READ-OF-A"),
        "the superseded read's body is part of the live bytes: {}",
        shown(&asked, "c1")
    );
    assert!(
        !shown(&asked, "c1").contains("[evicted"),
        "no evicted stub rewrites the live request: {}",
        shown(&asked, "c1")
    );
    // A command run twice: the earlier output is in the live bytes too.
    assert!(
        shown(&asked, "c3").contains("FIRST-CARGO-TEST"),
        "a command's earlier output is part of the live bytes: {}",
        shown(&asked, "c3")
    );
    // A subagent that answered: its report is in the live bytes, and the call's own arguments
    // still say which child it was.
    assert!(
        shown(&asked, "c5").contains("THE-SUBAGENT-REPORT"),
        "a settled subagent's report is part of the live bytes: {}",
        shown(&asked, "c5")
    );
    assert!(
        asked.iter().any(|i| matches!(
            i,
            TranscriptItem::Assistant { tool_calls, .. }
                if tool_calls.iter().any(|c| c.id == "c5" && c.arguments.contains("s-abc"))
        )),
        "the call's own arguments name the child"
    );
    // A body nothing superseded is in the live bytes too.
    assert!(
        shown(&asked, "c2").contains("SECOND-READ-OF-A"),
        "a finished call's body is part of the live bytes: {}",
        shown(&asked, "c2")
    );
    // What the plan names is never evicted, even when a later call would supersede it.
    assert!(
        shown(&asked, "c6").contains("READ-OF-B"),
        "a file a plan row names still has its body: {}",
        shown(&asked, "c6")
    );
    assert!(
        harvest.units.iter().all(|u| u.call_id != "c6"),
        "the plan row keeps the read of b out of the eviction: {:?}",
        harvest.units.iter().map(|u| &u.call_id).collect::<Vec<_>>()
    );
    // A failure's body is the evidence an error string is: it stays.
    assert!(
        shown(&asked, "c8").contains("THE-BUILD-ERROR"),
        "a failure's body is what the record cannot re-derive: {}",
        shown(&asked, "c8")
    );
    // And the exchange the session is inside keeps everything it has.
    assert!(
        shown(&asked, "c7").contains("READ-OF-B-IN-HAND"),
        "the exchange in hand: {}",
        shown(&asked, "c7")
    );

    // The numbers, off the harvest: the eviction decision, whatever the prompt carries.
    assert_eq!(harvest.evicted, 5, "c1, c2, c3, c4 and c5 go");
    assert!(
        harvest.gone >= 5 * (BODY * 1024 - 400),
        "the units account for the bodies that leave the record: {} byte(s)",
        harvest.gone
    );

    // And what the caller is handed is addressable: every unit's id resolves in the store the
    // span was reduced into, to that unit's body exactly. That is what the map and `recall` stand on.
    assert_eq!(harvest.units.len(), harvest.evicted);
    for unit in &harvest.units {
        let body = kept
            .of(&unit.id)
            .unwrap_or_else(|| panic!("`{}` is in the map and not in the store", unit.id));
        assert_eq!(
            body.len(),
            unit.bytes,
            "the body under `{}` is whole",
            unit.id
        );
        assert!(!unit.named.is_empty(), "a map line names what it was about");
    }

    // R615: the prompt is not smaller - the fold carries the live span's own bytes plus its
    // instruction, and reusing the door's cached conversation is what pays for the fold.
    let after = bytes(&asked);
    assert_eq!(
        after,
        before + bytes(&asked[items.len()..]),
        "the request is the live span plus the instruction and nothing else"
    );
    assert!(
        after > before,
        "the summary turn was handed {after} byte(s) of a {before}-byte span"
    );
    // The caller's own items are a value, not a buffer.
    assert_eq!(bytes(&items), before);
}

/// A plan that names nothing evicts more: the difference is the plan's, not a coincidence of the
/// conversation's shape. R615: what the plan changes is the harvest's eviction, not the request's
/// bytes, which are the live span under either plan.
#[test]
fn an_empty_plan_evicts_what_a_plan_row_would_have_kept() {
    let _lock = serial();
    let Some(_) = letibot_llama::apparatus::present_gguf() else {
        return;
    };
    let items = conversation();
    let (recorder, harvest, _kept) = summarise(&items, &[], "evict-the-span-empty");
    let asked = recorder.asked();
    // R615: the read of b is in the request under either plan, because the request is the live
    // span's own bytes.
    assert!(
        shown(&asked, "c6").contains("READ-OF-B"),
        "the live read of b is in the request whatever the plan: {}",
        shown(&asked, "c6")
    );
    assert_eq!(
        &asked[..items.len()],
        &items[..],
        "with no plan the fold is still the live span verbatim, plus the instruction"
    );
    // What the empty plan changes is the eviction decision: the read of b is one of its units.
    assert!(
        harvest.units.iter().any(|u| u.call_id == "c6"),
        "with no plan, the read of b is a unit the eviction names: {:?}",
        harvest.units.iter().map(|u| &u.call_id).collect::<Vec<_>>()
    );
    assert_eq!(
        harvest.evicted, 6,
        "the read of b joins them, and the failure and the exchange in hand do not"
    );
    assert!(
        shown(&asked, "c7").contains("READ-OF-B-IN-HAND"),
        "the exchange in hand is still the exception: {}",
        shown(&asked, "c7")
    );
    assert!(
        shown(&asked, "c8").contains("THE-BUILD-ERROR"),
        "and a failure's body is still the evidence: {}",
        shown(&asked, "c8")
    );
}
