//! A line the operator types before a round has produced anything cuts the request, and the round is
//! asked again at once with it. After the first output the line waits for the step boundary.

use super::*;

use letibot_backend::{Completion, Delta, Finish, StreamFlow, TurnCost, TurnRequest};
use letibot_sessionlog::event::SessionEvent;
use letibot_sessionlog::{CommandKind, PromptDelivery};
use std::sync::atomic::{AtomicUsize, Ordering};

const FIRST: &str = "count the crates";
const LINE: &str = "and name the largest";

/// What one request carried: every row's text, and the reply cap it named.
struct Asked {
    rows: Vec<String>,
    cap: Option<u32>,
    /// What the hub still held as queued when the request arrived.
    queued: usize,
}

/// A door whose first request is answered only after a line has been typed into it, and which
/// streams `opens_with` before that.
struct TypedInto {
    hub: Arc<Hub>,
    head: String,
    opens_with: Option<Delta>,
    delivery: PromptDelivery,
    from: Option<String>,
    asked: Arc<Mutex<Vec<Asked>>>,
    cut: Arc<AtomicUsize>,
}

impl letibot_backend::MessagesBackend for TypedInto {
    fn caps(&self) -> letibot_backend::BackendCaps {
        letibot_backend::BackendCaps::METERED_API
    }
    fn name(&self) -> &str {
        "glm"
    }
    fn model(&self) -> &str {
        "glm-5.3"
    }
    fn authority(&self) -> String {
        "a fake provider".into()
    }
    fn complete(
        &self,
        req: &TurnRequest<'_>,
        on_delta: &mut dyn FnMut(&Delta) -> StreamFlow,
    ) -> Result<Completion, letibot_backend::BackendError> {
        let nth = {
            let mut asked = self.asked.lock().unwrap();
            asked.push(Asked {
                rows: req
                    .items
                    .iter()
                    .map(letibot_sessionlog::view::body_of)
                    .collect(),
                cap: req.max_output_tokens,
                queued: self.hub.queued_prompts().len(),
            });
            asked.len()
        };
        if nth == 1 {
            if let Some(d) = &self.opens_with {
                assert_eq!(on_delta(d), StreamFlow::Continue, "nothing was typed yet");
            }
            self.hub.submit(
                &self.head,
                "c-line",
                0,
                CommandKind::Prompt {
                    text: LINE.into(),
                    attachments: Vec::new(),
                    context: None,
                    from: self.from.clone(),
                    delivery: self.delivery,
                },
            );
            for _ in 0..5 {
                let beat = Delta::Progress {
                    total: 1000,
                    cache: 0,
                    processed: 310,
                };
                if on_delta(&Delta::Idle) == StreamFlow::Stop || on_delta(&beat) == StreamFlow::Stop
                {
                    self.cut.fetch_add(1, Ordering::SeqCst);
                    return Err(letibot_backend::BackendError::Aborted);
                }
            }
        }
        Ok(Completion {
            text: format!("answer {nth}"),
            reasoning: String::new(),
            tool_calls: Vec::new(),
            finish: Finish::Stop,
            cost: TurnCost {
                meter: letibot_backend::Meter::Metered,
                prompt_tokens: 10,
                cached_tokens: 0,
                generated_tokens: 1,
                wall_ms: 1,
                micros_usd: None,
            },
            raw_usage: None,
            thoughts: Vec::new(),
        })
    }
}

struct Case {
    h: Harness,
    asked: Arc<Mutex<Vec<Asked>>>,
    cut: Arc<AtomicUsize>,
    head: String,
    root: std::path::PathBuf,
}

fn open(
    tag: &str,
    opens_with: Option<Delta>,
    delivery: PromptDelivery,
    from: Option<&str>,
) -> Case {
    let root = letibot_sessionlog::testing::scratch(&format!("prefill-steer-{tag}"));
    std::fs::create_dir_all(&root).expect("scratch dir");
    let mut cfg = Config::for_this_box(&root);
    cfg.dialect = crate::Dialect::Qwen;
    cfg.session_id = format!("prefill-steer-{tag}");
    cfg.vocab_gguf = None;
    cfg.http_retries = 0;
    cfg.endpoint_waits = Vec::new();
    at_always_ask(&mut cfg);
    let parts = Parts::load(&cfg).expect("the byte vocabulary loads");
    let hub = Hub::new(&cfg.session_id);
    let mut h = Harness::open(&parts, cfg, hub.clone()).expect("the session opens");
    let head = hub.attach(
        "tui",
        "dead@lab2x1",
        letibot_sessionlog::protocol::Caps::default(),
        0,
    );
    let asked: Arc<Mutex<Vec<Asked>>> = Arc::default();
    let cut = Arc::new(AtomicUsize::new(0));
    h.provider = Some(Box::new(TypedInto {
        hub,
        head: head.head_id.clone(),
        opens_with,
        delivery,
        from: from.map(str::to_string),
        asked: asked.clone(),
        cut: cut.clone(),
    }));
    Case {
        h,
        asked,
        cut,
        head: head.head_id,
        root,
    }
}

fn at(rows: &[String], needle: &str) -> Option<usize> {
    rows.iter().position(|r| r.contains(needle))
}

#[test]
fn a_line_typed_in_the_prefill_is_asked_at_once_beside_the_first() {
    let mut case = open("cut", None, PromptDelivery::Steer, None);
    let reply = case.h.submit_operator(FIRST).expect("the turn answers");
    assert_eq!(reply.text, "answer 2", "the re-asked round is the answer");
    assert_eq!(case.cut.load(Ordering::SeqCst), 1, "the request was cut");
    let asked = case.asked.lock().unwrap();
    assert_eq!(asked.len(), 2, "cut once and asked again once");
    assert!(at(&asked[0].rows, LINE).is_none());
    let (first, line) = (at(&asked[1].rows, FIRST), at(&asked[1].rows, LINE));
    assert!(first.is_some() && first < line, "{:?}", asked[1].rows);
    assert!(
        at(&asked[1].rows, "answer").is_none(),
        "nothing of the cut round was committed: {:?}",
        asked[1].rows
    );
    assert_eq!(asked[1].queued, 0, "the line is in the request, not queued");
    let said: Vec<&'static str> = case
        .h
        .hub
        .retained()
        .iter()
        .map(|e| e.event.kind())
        .collect();
    assert!(
        !said.contains(&"TurnInterrupted") && !said.contains(&"TurnFailed"),
        "the turn went on, so no head is told it stopped: {said:?}"
    );
    let _ = std::fs::remove_dir_all(&case.root);
}

/// Each kind of first output closes the window: the line then waits for the step boundary.
#[test]
fn a_line_typed_after_the_first_output_waits_for_the_boundary() {
    for (tag, d) in [
        ("text", Delta::Text("so".into())),
        ("reasoning", Delta::Reasoning("so".into())),
    ] {
        let mut case = open(tag, Some(d), PromptDelivery::Steer, None);
        case.h.submit_operator(FIRST).expect("the turn answers");
        assert_eq!(case.cut.load(Ordering::SeqCst), 0, "{tag}: cut");
        let asked = case.asked.lock().unwrap();
        assert_eq!(asked.len(), 2, "{tag}: the boundary buys one more round");
        let (answer, line) = (at(&asked[1].rows, "answer 1"), at(&asked[1].rows, LINE));
        assert!(
            answer.is_some() && answer < line,
            "{tag}: {:?}",
            asked[1].rows
        );
        let _ = std::fs::remove_dir_all(&case.root);
    }
}

/// An empty first delta is a server opening its stream, not output.
#[test]
fn an_empty_delta_does_not_close_the_window() {
    let opens = Some(Delta::Text(String::new()));
    let mut case = open("empty", opens, PromptDelivery::Steer, None);
    case.h.submit_operator(FIRST).expect("the turn answers");
    assert_eq!(case.cut.load(Ordering::SeqCst), 1);
    let _ = std::fs::remove_dir_all(&case.root);
}

/// The queue lane is a person asking for `after this turn`, and a peer's line is not a person's.
#[test]
fn a_queued_line_and_a_peers_line_do_not_cut_a_prefill() {
    for (tag, delivery, from) in [
        ("lane", PromptDelivery::Queue, None),
        ("peer", PromptDelivery::Steer, Some("cc@rano")),
    ] {
        let mut case = open(tag, None, delivery, from);
        case.h.submit_operator(FIRST).expect("the turn answers");
        assert_eq!(case.cut.load(Ordering::SeqCst), 0, "{tag}");
        let _ = std::fs::remove_dir_all(&case.root);
    }
}

/// A cheap wake leaves the operator's line for a full turn, so in its prefill it ends unsaid and the
/// line is still there for the worker.
#[test]
fn a_cheap_wake_yields_its_prefill_to_the_operators_line() {
    let mut case = open("cheap", None, PromptDelivery::Steer, None);
    let me = case.h.cfg.session_id.clone();
    crate::room::wake::push_chat(
        &me,
        0,
        letibot_room::chat::Reach::Passing,
        "#3 [host] from s-b (session) to all, passing by\n> build is red".into(),
    );
    let reply = case
        .h
        .wake()
        .expect("the wake is no error")
        .expect("a turn");
    assert_eq!(reply.text, "");
    assert_eq!(case.cut.load(Ordering::SeqCst), 1);
    {
        let asked = case.asked.lock().unwrap();
        assert_eq!(asked.len(), 1, "the cheap round is not asked again");
        assert_eq!(asked[0].cap, Some(super::super::turns::CHEAP_WAKE_TOKENS));
    }
    assert_eq!(
        case.h.hub.queued_prompts().len(),
        1,
        "the line opens the next turn"
    );
    assert!(
        !case.h.hub.retained().iter().any(|e| matches!(
            &e.event,
            SessionEvent::TurnFinished {
                finish_reason: letibot_sessionlog::event::FinishReason::Aborted,
                ..
            }
        )),
        "a yielded wake is not drawn as an aborted turn"
    );
    let _ = std::fs::remove_dir_all(&case.root);
}

/// The local server's prefill is a blocked read, so the watcher is what cuts it.
#[test]
fn the_watcher_raises_a_line_and_leaves_a_stop_alone() {
    let mut case = open("watch", None, PromptDelivery::Steer, None);
    let flag = || Arc::new(std::sync::atomic::AtomicBool::new(false));
    let watch = case.h.watch_the_prefill_for_a_stop(flag(), flag(), true);
    case.h.hub.submit(
        &case.head,
        "c-line",
        0,
        CommandKind::Prompt {
            text: LINE.into(),
            attachments: Vec::new(),
            context: None,
            from: None,
            delivery: PromptDelivery::Steer,
        },
    );
    letibot_sessionlog::testing::wait_until("the read to be cancelled", || {
        case.h.engine.cancel_requested()
    });
    let cut = case.h.engine.cut_for_a_line.clone().expect("armed");
    assert!(cut.load(Ordering::SeqCst), "cut for the line, not a stop");
    case.h.end_the_prefill_watch(watch);
    assert!(!case.h.engine.cancel_requested());
    assert_eq!(case.h.hub.queued_prompts().len(), 1, "taken by the re-ask");
    let _ = std::fs::remove_dir_all(&case.root);
}
