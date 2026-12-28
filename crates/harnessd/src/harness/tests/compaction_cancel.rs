//! A compaction abandoned mid-summary leaves the conversation unchanged: `/interrupt` and a
//! daemon stop must not wait for the summary turn and never commit a partial record.

use super::*;

use letibot_backend::{
    BackendCaps, BackendError, Completion, Delta, Finish, MessagesBackend, StreamFlow, TurnCost,
    TurnRequest,
};
use letibot_sessionlog::registry::Registry;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// A provider whose summary turn stops when the compaction's cancel flag fires, and otherwise
/// answers with a partial record after a bounded wait, failing any test that expects the stop.
struct Blocking {
    hub: Arc<Hub>,
    head: String,
    /// Set to stop the daemon the way `letibot --restart` does, instead of interrupting by hand.
    restart: Option<Arc<Registry>>,
    interrupts: Arc<Mutex<u32>>,
    summaries: Arc<AtomicUsize>,
}

impl MessagesBackend for Blocking {
    fn caps(&self) -> BackendCaps {
        BackendCaps::METERED_API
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
    ) -> Result<Completion, BackendError> {
        let summary = req
            .items
            .iter()
            .any(|i| letibot_sessionlog::view::body_of(i).contains("## Objective"));
        if summary {
            self.summaries.fetch_add(1, Ordering::SeqCst);
            let mut sent = self.interrupts.lock().unwrap_or_else(|e| e.into_inner());
            if *sent == 0 {
                *sent = 1;
                if let Some(registry) = &self.restart {
                    registry.close_for_restart();
                } else {
                    self.hub.submit(
                        &self.head,
                        "req-interrupt",
                        0,
                        letibot_sessionlog::hub::CommandKind::Interrupt {
                            reason: "operator typed /interrupt".into(),
                            by: letibot_sessionlog::stop::StopCause::Person,
                        },
                    );
                }
            }
            drop(sent);
            let until = Instant::now() + Duration::from_secs(2);
            while Instant::now() < until {
                if on_delta(&Delta::Idle) == StreamFlow::Stop {
                    return Err(BackendError::Aborted);
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            return Ok(Completion {
                text: "## Objective\n- a partial record".into(),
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
            });
        }
        Ok(Completion {
            text: "noted".into(),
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

/// One opened session whose summary turn is held in `Blocking`.
struct Case {
    h: Harness,
    hub: Arc<Hub>,
    summaries: Arc<AtomicUsize>,
    root: PathBuf,
}

fn open_case(tag: &str, restart: bool) -> Case {
    let root = letibot_sessionlog::testing::scratch_root().join(format!(
        "compaction-cancel-{tag}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&root).expect("scratch dir");
    let mut cfg = Config::for_this_box(&root);
    cfg.dialect = crate::Dialect::Qwen;
    cfg.store = Some(root.join("sessions.db"));
    cfg.logs_root = Some(root.join("logs"));
    cfg.session_id = format!("compaction-cancel-{tag}");
    cfg.vocab_gguf = None;
    cfg.http_retries = 0;
    cfg.endpoint_waits = Vec::new();
    at_always_ask(&mut cfg);
    let parts = Parts::load(&cfg).expect("the byte vocabulary loads");
    *parts.mode_store.write().unwrap() = crate::modes::ModeStore::default();
    let hub = Hub::new(&cfg.session_id);
    let registry = Registry::of(hub.clone());
    let mut h = Harness::open_with_registry(&parts, cfg, hub.clone(), None, None, registry.clone())
        .expect("the session opens");
    let head = hub.attach(
        "tui",
        "tester",
        letibot_sessionlog::protocol::Caps::default(),
        0,
    );
    let summaries = Arc::new(AtomicUsize::new(0));
    h.provider = Some(Box::new(Blocking {
        hub: hub.clone(),
        head: head.head_id.clone(),
        restart: restart.then_some(registry),
        interrupts: Arc::new(Mutex::new(0)),
        summaries: summaries.clone(),
    }));
    Case {
        h,
        hub,
        summaries,
        root,
    }
}

fn assert_abandoned(mut case: Case) {
    case.h
        .submit_operator("remember the number forty-two")
        .expect("the warm turn answers");
    let before_items = case.h.items().to_vec();
    let before_transcript = case.h.transcript_id().to_string();
    let before_ledger = case.h.ledger_len();

    let started = Instant::now();
    let out = case.h.compact();
    let elapsed = started.elapsed();

    let err = out.expect_err("the interrupted compaction must not land");
    assert!(
        err.to_string().contains("cancelled"),
        "the refusal names the cancellation: {err}"
    );
    assert!(
        elapsed < Duration::from_secs(1),
        "the compaction was not abandoned promptly: {elapsed:?}"
    );
    assert_eq!(
        case.summaries.load(Ordering::SeqCst),
        1,
        "one summary attempt"
    );
    assert_eq!(
        case.h.items(),
        &before_items[..],
        "no instruction or partial summary row was committed"
    );
    assert_eq!(
        case.h.transcript_id(),
        before_transcript,
        "no fork was made"
    );
    assert_eq!(
        case.h.ledger_len(),
        before_ledger,
        "the ledger is unchanged"
    );
    assert!(
        !case.hub.has_queued_interrupt(),
        "the interrupt that stopped the fold was consumed"
    );
    let warned: Vec<String> = case
        .hub
        .retained()
        .iter()
        .filter_map(|e| match &e.event {
            letibot_sessionlog::SessionEvent::Warning { code, .. } => Some(code.clone()),
            _ => None,
        })
        .collect();
    assert!(
        !warned.contains(&"compacted".to_string()),
        "a partial summary was committed as compacted: {warned:?}"
    );
    let _ = std::fs::remove_dir_all(&case.root);
}

#[test]
fn an_interrupt_during_a_compaction_abandons_it_without_committing_a_partial_summary() {
    assert_abandoned(open_case("interrupt", false));
}

#[test]
fn a_restart_during_a_compaction_abandons_it_without_committing_a_partial_summary() {
    assert_abandoned(open_case("restart", true));
}
