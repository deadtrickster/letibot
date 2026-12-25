//! A rolling fold's pass of one exchange, refused by the door for length. The pass has no smaller
//! plan, so before the fix the refusal ended the fold; planned again under the door's own numbers
//! it is a smaller request where more of its bodies stand as stubs, and that request lands. Where
//! the re-plan is the request just refused, the fold ends with the numbers instead of asking again.
//!
//! On the byte vocabulary, where a ledger unit is a byte and the door counts the request's own, so
//! the arithmetic below is the one the fold makes.

mod support {
    pub mod chatml;
}

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use letibot_backend::{
    BackendCaps, BackendError, Completion, Delta, Finish, MessagesBackend, Meter, StreamFlow,
    TurnCost, TurnRequest,
};
use letibot_dialect::{DialectSpec, StablePrefix};
use letibot_tokencore::Vocab;
use letibot_transcript::{Speaker, ToolCall, ToolOutcome, TranscriptItem, UserPart};
use letibot_turn::compaction::Answerer;
use letibot_turn::{
    Endpoint, Harvest, PromptRenderer, RecordingSink, RollingDoor, RollingFailure, RollingFold,
    RollingSay, TurnEngine, fold_rolling,
};

use support::chatml::{ChatMlParser, ChatMlRenderer};

/// The first `evict::stub_of` word: a body that stood as a stub in a request.
const STUB: &str = "[evicted before this record was written";

/// The prefix as the plan counts it, in ledger bytes.
const PREFIX: u64 = 6_880;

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
    TurnEngine::new(
        byte_vocab(renderer.spec()),
        Arc::new(renderer),
        Arc::new(ChatMlParser),
        Endpoint::new("127.0.0.1", 1),
        BackendCaps::OWN_SERVER,
        "chatml",
        serde_json::json!({}),
    )
    .expect("the fixture resolves against a byte vocabulary")
}

/// One request the door took, as it counted it.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Ask {
    prompt: u64,
    cap: u64,
    refused: bool,
    /// The bodies in it that stood as stubs.
    stubs: usize,
    /// The quarter tags it carried.
    tags: Vec<String>,
}

/// A door with a window, counting a request in its own bytes: prompt and cap together over the
/// window is refused with the two numbers. `refusals` names the windows to refuse with, in order,
/// while any last; then the door's own window decides. An answered request gets the record of the
/// quarter tags its prompt carried.
struct Door {
    window: u64,
    refusals: Mutex<VecDeque<u64>>,
    seen: Mutex<Vec<Ask>>,
}

impl Door {
    fn new(window: u64, refusals: &[u64]) -> Door {
        Door {
            window,
            refusals: Mutex::new(refusals.iter().copied().collect()),
            seen: Mutex::new(Vec::new()),
        }
    }

    fn asks(&self) -> Vec<Ask> {
        self.seen.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }
}

fn tags_of(items: &[TranscriptItem]) -> Vec<String> {
    let mut tags = Vec::new();
    for item in items {
        let text = match item {
            TranscriptItem::User { parts, .. } => parts
                .iter()
                .filter_map(|p| match p {
                    UserPart::Text { text } => Some(text.as_str()),
                    _ => None,
                })
                .collect::<Vec<_>>()
                .join(" "),
            TranscriptItem::ToolResult { payload, .. } => payload.clone(),
            TranscriptItem::Assistant { text, .. } => text.clone(),
            _ => String::new(),
        };
        for word in text.split_whitespace() {
            let tag = word.trim_matches(|c: char| !c.is_ascii_alphanumeric() && c != '-');
            if tag.starts_with("QUARTER-") && !tags.iter().any(|t| t == tag) {
                tags.push(tag.to_string());
            }
        }
    }
    tags
}

impl MessagesBackend for Door {
    fn caps(&self) -> BackendCaps {
        BackendCaps::METERED_API
    }
    fn name(&self) -> &str {
        "byte-door"
    }
    fn model(&self) -> &str {
        "byte-door"
    }
    fn authority(&self) -> String {
        "127.0.0.1".into()
    }
    fn complete(
        &self,
        req: &TurnRequest<'_>,
        on_delta: &mut dyn FnMut(&Delta) -> StreamFlow,
    ) -> Result<Completion, BackendError> {
        let bytes = |items: &[TranscriptItem]| -> u64 {
            items
                .iter()
                .map(|i| {
                    serde_json::to_string(i)
                        .map(|s| s.len() as u64)
                        .unwrap_or(0)
                })
                .sum()
        };
        let prompt = req.system.len() as u64 + bytes(req.items) + bytes(req.tail);
        let cap = u64::from(req.max_output_tokens.unwrap_or(0));
        let stubs = req
            .items
            .iter()
            .filter(|i| matches!(i, TranscriptItem::ToolResult { payload, .. } if payload.starts_with(STUB)))
            .count();
        let tags = tags_of(req.items);
        let limit = self
            .refusals
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .pop_front()
            .unwrap_or(self.window);
        let refused = prompt + cap > limit;
        self.seen
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(Ask {
                prompt,
                cap,
                refused,
                stubs,
                tags: tags.clone(),
            });
        if refused {
            return Err(BackendError::Refused {
                status: 400,
                body: format!(
                    "This model's maximum context length is {limit} tokens. However, you requested \
                     {} tokens ({prompt} in the messages, {cap} in the completion). Please reduce \
                     the length of the messages or completion.",
                    prompt + cap
                ),
                retry_after: None,
            });
        }
        let mut text = String::from("## Objective\n");
        for tag in &tags {
            text.push_str(&format!("- {tag}\n"));
        }
        let _ = on_delta(&Delta::Text(text.clone()));
        Ok(Completion {
            text,
            reasoning: String::new(),
            tool_calls: Vec::new(),
            finish: Finish::Stop,
            cost: TurnCost {
                meter: Meter::Metered,
                prompt_tokens: prompt,
                cached_tokens: 0,
                generated_tokens: 12,
                wall_ms: 5,
                micros_usd: None,
            },
            raw_usage: None,
            thoughts: Vec::new(),
        })
    }
}

/// The spill store: every body is kept under one id.
struct Kept;

impl letibot_turn::evict::BodyStore for Kept {
    fn keep(&self, _tool: &str, _body: &[u8]) -> Option<String> {
        Some("u0".into())
    }
}

fn calling(ids: &[String], text: usize) -> TranscriptItem {
    TranscriptItem::Assistant {
        text: "x".repeat(text),
        tool_calls: ids
            .iter()
            .map(|id| ToolCall {
                id: id.clone(),
                name: "read".into(),
                arguments: format!(r#"{{"path":"{id}.txt"}}"#),
            })
            .collect(),
        truncated: false,
    }
}

fn result(id: &str, body: &str) -> TranscriptItem {
    TranscriptItem::ToolResult {
        call_id: id.into(),
        name: "read".into(),
        outcome: ToolOutcome::Ok,
        payload: body.into(),
        edits: Vec::new(),
        origin: None,
        media: None,
        ran_ms: None,
        decision: None,
        blobs: Vec::new(),
    }
}

fn user(text: &str) -> TranscriptItem {
    TranscriptItem::User {
        speaker: Speaker::Operator,
        parts: vec![UserPart::Text { text: text.into() }],
    }
}

/// One exchange - a call for eleven reads, six of them large and five of them under the first
/// plan's ceiling, its row carrying `text` bytes of its own - followed by a line that closes the
/// history. The exchange alone is larger than the room the fold believes it has, so it goes as one
/// pass; the call's own text is no body to clip, so a large one stays in every plan of the pass.
fn history(text: usize) -> Vec<TranscriptItem> {
    let ids: Vec<String> = (0..11).map(|n| format!("c{n}")).collect();
    let mut items = vec![calling(&ids, text)];
    for (n, id) in ids.iter().enumerate() {
        let body = if n < 6 {
            format!("QUARTER-1 big read {n} {}", "b".repeat(21_000))
        } else {
            format!("QUARTER-1 small read {n} {}", "s".repeat(13_000))
        };
        items.push(result(id, &body));
    }
    items.push(user("QUARTER-2 the end"));
    items
}

fn per_item(items: &[TranscriptItem]) -> Vec<u64> {
    items
        .iter()
        .map(|i| {
            serde_json::to_string(i)
                .map(|s| s.len() as u64)
                .unwrap_or(0)
        })
        .collect()
}

/// The fold, planned against a door `believed` wide that is really `door`'s: what it answered, what
/// it said as it went, and every request the door took. The history is costed as the ledger would.
fn fold(
    items: &[TranscriptItem],
    door: &Door,
    believed: u64,
) -> (Result<Harvest, RollingFailure>, Vec<RollingSay>, Vec<Ask>) {
    let per_item = per_item(items);
    fold_costed(items, &per_item, door, believed)
}

/// [`fold`] with the costs handed in, for a caller that hands the fold the wrong ones.
fn fold_costed(
    items: &[TranscriptItem],
    per_item: &[u64],
    door: &Door,
    believed: u64,
) -> (Result<Harvest, RollingFailure>, Vec<RollingSay>, Vec<Ask>) {
    let mut engine = engine();
    let answerer = Answerer::Provider {
        backend: door,
        system: "be terse",
        tools_json: &[],
    };
    let mut sink = RecordingSink::new();
    let mut ladder = letibot_http::retry::Ladder::new(letibot_http::retry::Policy::new(0));
    let mut said = Vec::new();
    let out = fold_rolling(
        &mut engine,
        &StablePrefix {
            system: "be terse".into(),
            tools_json: vec![],
        },
        RollingFold {
            scratch_id: "rolling#overrun",
            items,
            per_item,
            door: RollingDoor {
                window: believed,
                ledger_per_door: (1, 1),
                prefix_tokens: PREFIX,
            },
            halves: 2,
            rows: &[],
            ceiling: usize::MAX,
        },
        &Kept,
        &mut sink,
        &answerer,
        None,
        &mut ladder,
        &mut |say| said.push(say),
    );
    (out, said, door.asks())
}

/// The door the fixture sizes everything against: a reserve of 34,000 door tokens per pass, so a
/// window of 80,000 leaves a slice 39,120 bytes, and the fold opens believing 200,000.
const WINDOW: u64 = 80_000;
const BELIEVED: u64 = 200_000;

/// Refused once, the pass is planned again under the door's numbers: the window it named leaves a
/// smaller room, the smaller ceiling stands the five reads that survived the first clip as stubs
/// too, and THAT request the door answers. The passes before it are kept and the history is read
/// once each.
#[test]
fn a_refused_pass_of_one_exchange_is_planned_again_under_the_doors_numbers_and_lands() {
    let items = history(0);
    let door = Door::new(WINDOW, &[]);
    let (out, said, asks) = fold(&items, &door, BELIEVED);

    let harvest = out.unwrap_or_else(|e| panic!("the pass lands on the second plan: {e:?}"));
    assert_eq!(
        asks.len(),
        3,
        "the pass asked twice, then the closing line: {asks:?}"
    );
    assert!(
        asks[0].refused,
        "the first plan is wider than the door: {asks:?}"
    );
    assert_eq!(
        (asks[0].stubs, asks[1].stubs),
        (6, 11),
        "the first clip took the six large reads; the door's numbers took the five small ones too"
    );
    assert!(
        !asks[1].refused && !asks[2].refused,
        "nothing after the refusal was refused: {asks:?}"
    );
    for ask in asks.iter().skip(1) {
        assert!(
            ask.prompt + ask.cap <= WINDOW,
            "an answered request fits the door: {} + {} against {WINDOW}",
            ask.prompt,
            ask.cap
        );
    }
    assert_eq!(
        asks[2].tags,
        vec!["QUARTER-2".to_string()],
        "the closing line is its own pass, behind the record the first one wrote: {:?}",
        asks[2]
    );
    assert!(
        asks[1].tags.is_empty() && asks[0].tags == vec!["QUARTER-1".to_string()],
        "the re-plan read the exchange's bodies as stubs, and the closing line not yet: {:?}",
        asks
    );
    let refused: Vec<u32> = said
        .iter()
        .filter_map(|s| match s {
            RollingSay::Refused { replans, .. } => Some(*replans),
            RollingSay::Measured { .. } => None,
        })
        .collect();
    assert_eq!(refused, vec![1], "one refusal, said once: {said:?}");
    assert!(
        said.iter()
            .filter(|s| matches!(s, RollingSay::Measured { pass: 1, .. }))
            .count()
            == 1,
        "pass 1 answered once, and its count is the door's: {said:?}"
    );
    assert!(
        asks[1].stubs == 11 && asks[2].stubs == 0,
        "the re-plan stubbed every body of the exchange, and the closing line has none"
    );
    assert!(
        harvest.summary.contains("QUARTER-2"),
        "the last pass's record stands for the fold: {}",
        harvest.summary
    );
}

/// A door refusing the re-plan too, because the pass carries a body no ceiling reaches: the second
/// refusal names the window the re-plan was already made under, so the plan it makes now is the
/// request just refused. The fold ends there with the door's numbers, and asks nothing a third time.
#[test]
fn a_replan_that_is_the_same_request_ends_the_fold_with_the_numbers() {
    let items = history(60_000);
    let door = Door::new(WINDOW, &[]);
    let (out, said, asks) = fold(&items, &door, BELIEVED);

    match out {
        Err(RollingFailure::Refused {
            pass,
            single,
            replans,
            limit,
            ..
        }) => {
            assert_eq!((pass, single, replans), (1, true, 2));
            assert_eq!(limit, Some(WINDOW), "the window the door last named");
        }
        other => panic!("a door refusing the re-plan refuses the fold: {other:?}"),
    }
    assert_eq!(
        asks.len(),
        2,
        "the first plan, its re-plan, and no third: {asks:?}"
    );
    assert!(asks.iter().all(|a| a.refused), "{asks:?}");
    assert_eq!(
        (asks[0].stubs, asks[1].stubs),
        (6, 11),
        "the re-plan stood the small reads as stubs; a lower ceiling still stands the same eleven"
    );
    assert_eq!(
        said.iter()
            .filter(|s| matches!(s, RollingSay::Refused { .. }))
            .count(),
        2,
        "each refusal is said: {said:?}"
    );
}

/// A history and a list of costs that do not line up is not a fold: the fold refuses before the door
/// is asked, naming both lengths, rather than reading the history over the first few costs and
/// landing a record of a conversation nobody sized.
#[test]
fn a_history_and_costs_that_do_not_line_up_refuse_the_fold_before_asking() {
    let items = history(0);
    let door = Door::new(WINDOW, &[]);
    let per_item = per_item(&items);
    let (out, said, asks) = fold_costed(&items, &per_item[..3], &door, BELIEVED);
    assert!(
        matches!(
            out,
            Err(RollingFailure::Mismatch {
                items: 13,
                sized: 3
            })
        ),
        "the fold names what it was handed: {out:?}"
    );
    assert!(
        asks.is_empty() && said.is_empty(),
        "and asked nothing: {asks:?} {said:?}"
    );
}
