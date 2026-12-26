//! A fold of a history longer than two windows: the pass plan, what each pass is sent, and the
//! progress line's count. The middle two quarters of a four-window history are what the two-half
//! plan dropped, so the test that matters tags every quarter and asks where the tag ended up.

mod support {
    pub mod canned;
    pub mod chatml;
}

use std::sync::{Mutex, MutexGuard, OnceLock};

use letibot_backend::{BackendCaps, BackendError, Completion, Delta, MessagesBackend, StreamFlow};
use letibot_backend::{Finish, Meter, TurnCost, TurnRequest};
use letibot_dialect::StablePrefix;
use letibot_tokencore::Vocab;
use letibot_transcript::{Speaker, TranscriptItem, UserPart};
use letibot_turn::compaction::Answerer;
use letibot_turn::{OverrunPlan, RecordingSink, TurnEngine, TurnEvent};

use support::canned::Canned;
use support::chatml::{ChatMlParser, ChatMlRenderer};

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
    // The summary goes to the provider, so the local endpoint is never asked; a server that serves
    // nothing refuses anything that does reach it.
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

/// A provider that answers with every quarter tag its prompt carried, and keeps every request: with
/// a model that carries its facts forward, a test can ask where an item's text ended up rather than
/// only whether it was sent.
struct Echo {
    seen: Mutex<Vec<Vec<TranscriptItem>>>,
}

impl Echo {
    fn new() -> Echo {
        Echo {
            seen: Mutex::new(Vec::new()),
        }
    }

    fn requests(&self) -> Vec<Vec<TranscriptItem>> {
        self.seen.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }
}

impl MessagesBackend for Echo {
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
        let mut tags = Vec::new();
        for item in req.items {
            for tag in quarters_in(item) {
                if !tags.contains(&tag) {
                    tags.push(tag);
                }
            }
        }
        let mut text = String::from("## Objective\n");
        for tag in &tags {
            text.push_str(&format!("- {tag}\n"));
        }
        let _ = on_delta(&Delta::Text(text.clone()));
        Ok(Completion {
            // The field is a `String`, so this is the value itself: `.into()` on it is a copy
            // clippy calls useless and `-D warnings` refuses.
            text,
            reasoning: String::new(),
            tool_calls: Vec::new(),
            finish: Finish::Stop,
            cost: TurnCost {
                meter: Meter::Metered,
                // No count: the fold re-plans by the door's count, and a made-up one would shrink
                // the plan these tests compare against.
                prompt_tokens: 0,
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

/// A provider that answers like a door with a window: a request whose prompt plus the `max_tokens`
/// it is handed would not fit is REFUSED, which is what a metered provider does and what a local
/// server approximates by cutting the record short at `n_ctx`. Its own answer is the quarter tags
/// its prompt carried - a few tokens, well inside any cap - so a pass that fits lands whole and a
/// pass that does not is a fold that fails.
struct Budgeted {
    window: u64,
    seen: Mutex<Vec<(u64, u32)>>,
}

impl Budgeted {
    fn new(window: u64) -> Budgeted {
        Budgeted {
            window,
            seen: Mutex::new(Vec::new()),
        }
    }

    /// What each request was measured at, as `(prompt tokens, cap)`.
    fn seen(&self) -> Vec<(u64, u32)> {
        self.seen.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }
}

/// In the vocabulary's own count, as a door counts it: the prefix's system prompt, the tools it
/// declares and every message.
fn text_tokens(text: &str) -> u64 {
    vocab()
        .tokenize_text(text)
        .map(|ids| ids.len() as u64)
        .unwrap_or(1)
}

fn prompt_tokens(req: &TurnRequest<'_>) -> u64 {
    let mut n = text_tokens(req.system);
    for tool in req.tools_json {
        n += text_tokens(tool);
    }
    for item in req.items.iter().chain(req.tail.iter()) {
        n += tokens(item);
    }
    n
}

impl MessagesBackend for Budgeted {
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
        let prompt = prompt_tokens(req);
        let cap = req.max_output_tokens.unwrap_or(u32::MAX);
        self.seen
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push((prompt, cap));
        if prompt + u64::from(cap) > self.window {
            return Err(BackendError::Refused {
                status: 400,
                body: format!(
                    "This model's maximum context length is {} tokens. However, your messages \
                     resulted in {} tokens ({} in the messages, {} in the completion).",
                    self.window,
                    prompt + u64::from(cap),
                    prompt,
                    cap
                ),
                retry_after: None,
            });
        }
        let mut tags = Vec::new();
        for item in req.items {
            for tag in quarters_in(item) {
                if !tags.contains(&tag) {
                    tags.push(tag);
                }
            }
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
                micros_usd: Some(3),
            },
            raw_usage: None,
            thoughts: Vec::new(),
        })
    }
}

/// Every `QUARTER-<n>` marker one item carries.
fn quarters_in(item: &TranscriptItem) -> Vec<String> {
    let mut text = String::new();
    match item {
        TranscriptItem::User { parts, .. } => {
            for part in parts {
                if let UserPart::Text { text: t } = part {
                    text.push_str(t);
                }
            }
        }
        TranscriptItem::Assistant { text: t, .. } => text.push_str(t),
        TranscriptItem::Notice { text: t, .. } => text.push_str(t),
        _ => {}
    }
    text.split_whitespace()
        .filter(|w| w.starts_with("QUARTER-"))
        .map(|w| {
            w.trim_matches(|c: char| !c.is_ascii_alphanumeric() && c != '-')
                .to_string()
        })
        .collect()
}

fn user(text: &str) -> TranscriptItem {
    TranscriptItem::User {
        speaker: Speaker::Operator,
        parts: vec![UserPart::Text { text: text.into() }],
    }
}

fn answered(text: &str) -> TranscriptItem {
    TranscriptItem::Assistant {
        text: text.into(),
        tool_calls: Vec::new(),
        truncated: false,
    }
}

/// An assistant row that ASKED for a call, the way a model's round leaves one.
fn calling(text: &str, id: &str) -> TranscriptItem {
    TranscriptItem::Assistant {
        text: text.into(),
        tool_calls: vec![letibot_transcript::ToolCall {
            id: id.into(),
            name: "bash".into(),
            arguments: "{}".into(),
        }],
        truncated: false,
    }
}

/// What that call answered.
fn a_result(id: &str, payload: &str) -> TranscriptItem {
    TranscriptItem::ToolResult {
        call_id: id.into(),
        name: "bash".into(),
        outcome: letibot_transcript::ToolOutcome::Ok,
        payload: payload.into(),
        edits: Vec::new(),
        origin: None,
        media: None,
        ran_ms: None,
        decision: None,
        blobs: Vec::new(),
    }
}

/// One item's cost in the ledger's own count, which is what the plan is made in.
fn tokens(item: &TranscriptItem) -> u64 {
    let text = match item {
        TranscriptItem::User { parts, .. } => parts
            .iter()
            .map(|p| match p {
                UserPart::Text { text } => text.clone(),
                _ => String::new(),
            })
            .collect::<String>(),
        TranscriptItem::Assistant {
            text, tool_calls, ..
        } => {
            let mut s = text.clone();
            for call in tool_calls {
                s.push_str(&call.arguments);
            }
            s
        }
        TranscriptItem::ToolResult { payload, .. } => payload.clone(),
        TranscriptItem::Reasoning { text, .. } => text.clone(),
        _ => String::new(),
    };
    vocab()
        .tokenize_text(&text)
        .map(|ids| ids.len() as u64)
        .unwrap_or(1)
}

/// A history of `four` quarters, each item tagged with the quarter it belongs to: an operator's
/// line and the answer to it, each long enough that a quarter is a window's worth of text on its
/// own.
fn four_quarters(window: u64) -> Vec<TranscriptItem> {
    let mut items = Vec::new();
    for q in 1..=4 {
        let filler: String =
            std::iter::repeat_n("the quick brown fox jumps over the lazy dog ", 200).collect();
        let mut spent = 0u64;
        while spent < window {
            let q1 = format!("QUARTER-{q} operator line {spent}: {filler}");
            let a1 = format!("QUARTER-{q} answer {spent}: {filler}");
            spent += tokens(&user(&q1)) + tokens(&answered(&a1));
            items.push(user(&q1));
            items.push(answered(&a1));
        }
    }
    items
}

fn per_item(items: &[TranscriptItem]) -> Vec<u64> {
    items.iter().map(tokens).collect()
}

fn prefix() -> StablePrefix {
    StablePrefix {
        system: "be terse".into(),
        tools_json: vec![],
    }
}

/// The window this history needs four of: the total, divided by four, and never so small that the
/// prompt leaves a pass no room - a plan needs a slice, and a window that leaves none is no plan.
fn four_windows(items: &[TranscriptItem]) -> u64 {
    let total: u64 = per_item(items).iter().sum();
    let quarter = total / 4;
    let prompt = 6_880;
    let floor = prompt
        + letibot_turn::CARRY_ROOM
        + letibot_turn::compaction::ASK_ROOM
        + u64::from(letibot_turn::rolling_output_tokens())
        + 1_000;
    quarter.max(floor)
}

/// Where a pass's evicted bodies land: this fixture has none to keep, and the store is still the
/// store the summary turn is handed.
#[derive(Default)]
struct SpilledAt;

impl letibot_turn::evict::BodyStore for SpilledAt {
    fn keep(&self, _tool: &str, _body: &[u8]) -> Option<String> {
        Some("u0".into())
    }
}

fn fold(
    items: &[TranscriptItem],
    window: u64,
) -> (
    RecordingSink,
    letibot_turn::Harvest,
    Vec<Vec<TranscriptItem>>,
) {
    let echo = Echo::new();
    let (sink, harvest) = fold_with(items, window, &echo);
    (sink, harvest, echo.requests())
}

/// The same fold, answered by a door the caller names.
fn fold_with<B: MessagesBackend>(
    items: &[TranscriptItem],
    window: u64,
    backend: &B,
) -> (RecordingSink, letibot_turn::Harvest) {
    let mut engine = engine();
    let prefix = prefix();
    let per_item = per_item(items);
    let plan = letibot_turn::plan_rolling(items, &per_item, 6_880, window)
        .expect("a four-window history has a plan");
    let answerer = Answerer::Provider {
        backend,
        system: "be terse",
        tools_json: &[],
    };
    let mut sink = RecordingSink::new();
    let kept = SpilledAt;
    let mut ladder = letibot_http::retry::Ladder::new(letibot_http::retry::Policy::new(0));
    let harvest = letibot_turn::fold_rolling(
        &mut engine,
        &prefix,
        letibot_turn::RollingFold {
            scratch_id: "rolling#overrun",
            items,
            per_item: &per_item,
            // The door counts the vocabulary's tokens one for one, as `Budgeted` does.
            door: letibot_turn::RollingDoor {
                window,
                ledger_per_door: (1, 1),
                prefix_tokens: 6_880,
            },
            halves: plan.n(),
            rows: &[],
            ceiling: usize::MAX,
        },
        &kept,
        &mut sink,
        &answerer,
        None,
        &mut ladder,
        &mut |_| {},
    )
    .expect("every pass answers");
    (sink, harvest)
}

/// The window is the whole room one pass has: the record carried in front of it, the slice it
/// reads, the ask that closes it, and the `max_tokens` its own record is written in. A pass that is
/// sent the window and a cap on top of it is refused by a metered door and cut short by a local
/// one, so a history of more than three windows could not be folded at all - and every history
/// longer than two windows reaches this path, because that is where the two-half plan runs out.
#[test]
fn every_pass_of_a_fold_over_three_windows_fits_the_window_it_is_sent_in() {
    let _lock = serial();
    if letibot_llama::apparatus::present_gguf().is_none() {
        return;
    }
    let items = four_quarters(60_000);
    let window = four_windows(&items);
    let plan =
        letibot_turn::plan_rolling(&items, &per_item(&items), 6_880, window).expect("a plan");
    assert!(
        plan.n() > 3,
        "a history of four windows is read in more than three passes: {}",
        plan.n()
    );

    let budgeted = Budgeted::new(window);
    let (_, harvest) = fold_with(&items, window, &budgeted);

    // Every pass fitted the window it was sent in: the door refused none of them.
    let seen = budgeted.seen();
    assert_eq!(seen.len(), plan.n() as usize, "one request per pass");
    for (i, (prompt, cap)) in seen.iter().enumerate() {
        assert!(
            prompt + u64::from(*cap) <= window,
            "pass {} was sent {prompt} token(s) of prompt and a cap of {cap}, which is {} of a \
             {window}-token window",
            i + 1,
            prompt + u64::from(*cap)
        );
    }

    // And the fold reads the whole history: every quarter is in the record the last pass wrote.
    for q in 1..=4 {
        let tag = format!("QUARTER-{q}");
        assert!(
            harvest.summary.contains(&tag),
            "`{tag}` never reached the record, which is\n{}",
            harvest.summary
        );
    }
}

/// The reading the operator handed over, reproduced: a history of four windows leaves the old plan
/// reading two of them and no summary ever seeing the other two. This is the defect, pinned as
/// arithmetic before the fold that fixes it is asked anything.
#[test]
fn the_two_half_plan_reads_two_windows_of_a_four_window_history() {
    let _lock = serial();
    if letibot_llama::apparatus::present_gguf().is_none() {
        return;
    }
    let items = four_quarters(60_000);
    let per_item = per_item(&items);
    let total: u64 = per_item.iter().sum();
    let window = total / 4;
    let prefix_tokens = 6_880;
    let OverrunPlan::Cut {
        cut,
        tail_from,
        old_tokens,
        tail_tokens,
    } = letibot_turn::plan_cut(&per_item, prefix_tokens, window)
    else {
        panic!("a four-window history is over any one window");
    };
    let middle: u64 = per_item[cut..tail_from].iter().sum();
    assert!(
        middle > 0,
        "the two halves abut, so nothing is lost: {cut}..{tail_from}"
    );
    assert!(
        middle >= total / 3,
        "the middle the old plan never read is {middle} of {total} tokens, i.e. more than a \
         quarter of the history: cut {cut} ends at {old_tokens}, the tail starts at {tail_from} \
         and is {tail_tokens}"
    );
    // And the rolling plan reads all of it.
    let plan =
        letibot_turn::plan_rolling(&items, &per_item, prefix_tokens, window).expect("a plan");
    assert!(
        plan.reads_every_item(items.len()),
        "the plan must cover every item once: {:?} of {}",
        plan.passes(),
        items.len()
    );
    assert!(
        plan.n() >= 4,
        "four windows cannot be read in fewer than four passes, got {}",
        plan.n()
    );
}

/// A history of four windows: every quarter's text reaches a summary, and the two middle quarters
/// are the ones the two-half plan dropped. The summary checked is the fold's own - the record the
/// last pass wrote, which is what the new conversation will hold.
#[test]
fn a_four_window_history_reaches_a_summary_in_every_quarter() {
    let _lock = serial();
    if letibot_llama::apparatus::present_gguf().is_none() {
        return;
    }
    let items = four_quarters(60_000);
    let window = four_windows(&items);
    let (sink, harvest, requests) = fold(&items, window);

    for q in 1..=4 {
        let tag = format!("QUARTER-{q}");
        assert!(
            harvest.summary.contains(&tag),
            "`{tag}` never reached the record: the fold read {} request(s) and the record is\n{}",
            requests.len(),
            harvest.summary
        );
    }
    // Every pass is on the progress line, and none of them is a guess: the count is the plan's.
    let said: Vec<(u64, u64)> = sink
        .events
        .iter()
        .filter_map(|e| match e {
            TurnEvent::CompactionProgress { half, halves, .. } => Some((*half, *halves)),
            _ => None,
        })
        .collect();
    let n = letibot_turn::plan_rolling(&items, &per_item(&items), 6_880, window)
        .expect("a plan")
        .n();
    assert_eq!(
        said.iter()
            .map(|(_, h)| *h)
            .collect::<std::collections::BTreeSet<_>>(),
        std::collections::BTreeSet::from([n]),
        "every frame names the plan's own count"
    );
}

/// What the head shows: `half i of n` with the real n, one after the other, and the last one is
/// `n of n` - not `1 of 1`, and not an estimate.
#[test]
fn every_pass_is_said_with_its_real_count() {
    let _lock = serial();
    if letibot_llama::apparatus::present_gguf().is_none() {
        return;
    }
    let items = four_quarters(60_000);
    let window = four_windows(&items);
    let n = letibot_turn::plan_rolling(&items, &per_item(&items), 6_880, window)
        .expect("a plan")
        .n();
    assert!(n > 1, "a four-window history is more than one pass: {n}");
    let (sink, _, _) = fold(&items, window);
    let mut halves: Vec<u64> = sink
        .events
        .iter()
        .filter_map(|e| match e {
            TurnEvent::CompactionProgress { half, halves, .. } => {
                assert_eq!(*halves, n, "the count on the line is the plan's");
                Some(*half)
            }
            _ => None,
        })
        .collect();
    halves.dedup();
    assert_eq!(
        halves,
        (1..=n).collect::<Vec<_>>(),
        "the passes are said in order, each with its own number, and the last is {n} of {n}"
    );
}

/// A rolling fold carries the record forward: the second pass's request holds what the first pass
/// answered, and no item is sent to two passes.
#[test]
fn a_rolling_fold_carries_the_summary_so_far_into_the_next_pass() {
    let _lock = serial();
    if letibot_llama::apparatus::present_gguf().is_none() {
        return;
    }
    let items = four_quarters(60_000);
    let window = four_windows(&items);
    let plan =
        letibot_turn::plan_rolling(&items, &per_item(&items), 6_880, window).expect("a plan");
    let (_, harvest, requests) = fold(&items, window);
    assert_eq!(
        requests.len(),
        plan.n() as usize,
        "one request per pass, and no more"
    );

    // The record the first pass wrote is in front of the second pass's slice.
    let second = &requests[1];
    let carried = second
        .iter()
        .find(|i| match i {
            TranscriptItem::User { parts, .. } => parts.iter().any(|p| match p {
                UserPart::Text { text } => text.starts_with(letibot_turn::CARRIED_RECORD_LEAD),
                _ => false,
            }),
            _ => false,
        })
        .unwrap_or_else(|| {
            panic!("the second pass was sent no record in front of its slice: {second:#?}")
        });
    let carried = match carried {
        TranscriptItem::User { parts, .. } => parts
            .iter()
            .filter_map(|p| match p {
                UserPart::Text { text } => Some(text.clone()),
                _ => None,
            })
            .collect::<String>(),
        _ => unreachable!(),
    };
    assert!(
        carried.contains("QUARTER-1"),
        "the second pass carries the first pass's record, which named the first quarter: {carried}"
    );
    assert!(
        !carried.contains("QUARTER-2"),
        "and not the quarter it is about to read: {carried}"
    );

    // Every item is read exactly once: the slices taken together are the history, and the record
    // handed forward and the ask that closes the prompt are the only other rows in a request.
    let mut read = 0usize;
    for (i, request) in requests.iter().enumerate() {
        let sliced: Vec<&TranscriptItem> = request
            .iter()
            .filter(|item| match item {
                // The ask, which closes every pass's prompt.
                TranscriptItem::System { .. } => false,
                // The record carried in from the pass before.
                TranscriptItem::User { parts, .. } => !parts.iter().any(|p| match p {
                    UserPart::Text { text } => text.starts_with(letibot_turn::CARRIED_RECORD_LEAD),
                    _ => false,
                }),
                _ => true,
            })
            .collect();
        let pass = plan.passes()[i];
        assert_eq!(
            sliced.len(),
            pass.to - pass.from,
            "pass {} was sent its own slice and nothing else",
            i + 1
        );
        read += sliced.len();
    }
    assert_eq!(read, items.len(), "every item was read once");
    assert!(
        harvest.summary.contains("QUARTER-4"),
        "the last pass's record stands for all of them"
    );
}

/// A history of `four` quarters of TOOL work: an operator's line, then rounds of an assistant that
/// asked for a call and the result it was given, each round tagged with its quarter - so a seam
/// between a call and its result drops a body from both passes rather than from one.
fn tool_quarters(window: u64) -> Vec<TranscriptItem> {
    let mut items = Vec::new();
    for q in 1..=4 {
        let filler: String =
            std::iter::repeat_n("the quick brown fox jumps over the lazy dog ", 200).collect();
        let mut spent = 0u64;
        let mut n = 0usize;
        while spent < window {
            let line = user(&format!("QUARTER-{q} operator line {n}"));
            let call = calling(&format!("QUARTER-{q} call {n}"), &format!("c{q}-{n}"));
            let result = a_result(&format!("c{q}-{n}"), &format!("QUARTER-{q} {filler}"));
            spent += tokens(&line) + tokens(&call) + tokens(&result);
            items.push(line);
            items.push(call);
            items.push(result);
            n += 1;
        }
    }
    items
}

/// A tool call and the results it asked for are one message to a model: a provider repairs a seam
/// through them by dropping the orphan result and filling the unanswered call, so a result body
/// left at the front of a pass is read by NEITHER pass. The plan cuts at seams, and the request each
/// pass is sent is where that is checked - the plan's own arithmetic cannot be wrong alone.
#[test]
fn no_pass_is_sent_a_result_whose_call_is_behind_it() {
    let _lock = serial();
    if letibot_llama::apparatus::present_gguf().is_none() {
        return;
    }
    let items = tool_quarters(60_000);
    let window = four_windows(&items);
    let plan = letibot_turn::plan_rolling(&items, &per_item(&items), 6_880, window)
        .expect("a three-and-a-bit window history has a plan");
    assert!(
        plan.n() > 3,
        "this history is read in more than three passes: {}",
        plan.n()
    );
    let seams = letibot_turn::fold_seams(&items);
    for pass in plan.passes() {
        assert!(
            seams.contains(&pass.from),
            "pass {pass:?} begins away from a seam: {:?}",
            plan.passes()
        );
    }

    let (_, harvest, requests) = fold(&items, window);
    for (i, request) in requests.iter().enumerate() {
        // The pass's slice is what the request holds besides the record carried in and the ask.
        let first = request
            .iter()
            .find(|item| match item {
                TranscriptItem::System { .. } => false,
                TranscriptItem::User { parts, .. } => !parts.iter().any(|p| match p {
                    UserPart::Text { text } => text.starts_with(letibot_turn::CARRIED_RECORD_LEAD),
                    _ => false,
                }),
                _ => true,
            })
            .unwrap_or_else(|| panic!("pass {} was sent nothing to read: {request:#?}", i + 1));
        assert!(
            !matches!(first, TranscriptItem::ToolResult { .. }),
            "pass {} opens on a result whose call is in the pass before it: {first:#?}",
            i + 1
        );
    }
    // And the whole history still reaches the record: a seam that keeps a result with its call must
    // not cost a quarter its place in the summary.
    for q in 1..=4 {
        let tag = format!("QUARTER-{q}");
        assert!(
            harvest.summary.contains(&tag),
            "`{tag}` never reached the record, which is\n{}",
            harvest.summary
        );
    }
}
