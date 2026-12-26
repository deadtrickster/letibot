//! The wait a session spends at its context wall - `window_full.ttft` - and the compaction row's
//! split of the prompt it sent. No GGUF: the byte vocabulary and a fake door that can refuse for
//! length, fail the summary turn, or answer with a first byte.

use super::*;

use std::sync::{Arc, Mutex};

/// A scratch directory that removes itself.
struct Scratch(PathBuf);

impl Scratch {
    fn new(tag: &str) -> Self {
        let p = letibot_sessionlog::testing::scratch_root().join(format!(
            "{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&p).unwrap();
        Scratch(p)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// What the fake door does on the next call: how many live rounds refuse for length, and whether
/// the summary turn fails.
#[derive(Debug, Clone, Copy, Default)]
struct Parley {
    refuse_rounds: u32,
    fails_summary: bool,
}

/// A provider that answers a live round with `done` and one first byte, refuses a named count of
/// them for length first, and answers or fails the fold's summary turn.
struct Talking {
    state: Arc<Mutex<Parley>>,
}

fn completion(text: &str) -> letibot_backend::Completion {
    letibot_backend::Completion {
        text: text.into(),
        reasoning: String::new(),
        tool_calls: Vec::new(),
        finish: letibot_backend::Finish::Stop,
        cost: letibot_backend::TurnCost {
            meter: letibot_backend::Meter::Metered,
            prompt_tokens: 10,
            cached_tokens: 0,
            generated_tokens: 1,
            wall_ms: 1,
            micros_usd: None,
        },
        raw_usage: None,
        thoughts: Vec::new(),
    }
}

impl letibot_backend::MessagesBackend for Talking {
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
        req: &letibot_backend::TurnRequest<'_>,
        on_delta: &mut dyn FnMut(&letibot_backend::Delta) -> letibot_backend::StreamFlow,
    ) -> Result<letibot_backend::Completion, letibot_backend::BackendError> {
        // The fold's own instruction, never the record a previous fold left in the transcript.
        let summary = req
            .items
            .iter()
            .any(|i| letibot_sessionlog::view::body_of(i).contains("Do not call tools"));
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if summary {
            if state.fails_summary {
                return Err(letibot_backend::BackendError::unreachable(
                    "the summary turn never answered",
                    None,
                ));
            }
            return Ok(completion("## Objective\n- a record of the work so far\n"));
        }
        if state.refuse_rounds > 0 {
            state.refuse_rounds -= 1;
            return Err(letibot_backend::BackendError::Refused {
                status: 400,
                body: r#"{"error":{"code":"context_length_exceeded","message":"This model's maximum context length is 32768 tokens. However, you requested 40000 tokens."}}"#.into(),
                retry_after: None,
            });
        }
        drop(state);
        on_delta(&letibot_backend::Delta::Text("x".into()));
        Ok(completion("done"))
    }
}

/// A session on `dir`'s store whose door is [`Talking`].
fn talking(dir: &Scratch, id: &str, parley: Parley) -> Harness {
    let mut cfg = Config::for_this_box(&dir.0);
    cfg.dialect = crate::Dialect::Qwen;
    cfg.store = Some(dir.0.join("sessions.db"));
    cfg.logs_root = Some(dir.0.join("logs"));
    cfg.session_id = id.into();
    cfg.vocab_gguf = None;
    // No retry ladder: a refusal and a failed summary are deterministic in this fixture's bytes.
    cfg.http_retries = 0;
    at_always_ask(&mut cfg);
    let parts = Parts::load(&cfg).expect("the byte vocabulary loads");
    *parts.mode_store.write().unwrap() = crate::modes::ModeStore::default();
    let hub = Hub::new(id);
    let registry = letibot_sessionlog::registry::Registry::of(hub.clone());
    let mut h = Harness::open_with_registry(&parts, cfg, hub, None, None, registry)
        .expect("the session opens");
    h.provider = Some(Box::new(Talking {
        state: Arc::new(Mutex::new(parley)),
    }));
    h
}

fn attr_u64(e: &letibot_metrics::Event, key: &str) -> u64 {
    e.get(key)
        .and_then(|v| v.as_u64())
        .unwrap_or_else(|| panic!("{key} is not a number: {:?}", e.attrs))
}

/// The pre-emptive fold at a turn's start writes the compaction row with the prompt's two sent
/// lengths and the six parts that sum to the after, and the waiting session's first token closes
/// the wait as answered from `pre-turn`.
#[test]
fn a_pre_wall_fold_says_what_it_sent_and_how_long_the_wait_was() {
    let dir = Scratch::new("wf-pre");
    let sid = "s-wf-pre";
    let mut h = talking(&dir, sid, Parley::default());
    h.cfg.context_window = Some(65_536);
    // Over the wall on the round's own measurement, with nothing folding while the big prompt lands.
    h.cfg.auto_compact = false;
    let big = "the quick brown fox jumps over the lazy dog. ".repeat(22_000);
    h.submit_as_a_normal_session(Speaker::Operator, &big)
        .expect("the first turn runs");
    assert!(h.wall_hit.is_none(), "no wall was hit while it stood down");
    h.cfg.auto_compact = true;
    let ((), got) = letibot_metrics::capture(|| {
        h.submit_as_a_normal_session(Speaker::Operator, "second")
            .expect("the pre-turn fold lands and the turn runs");
    });

    let folds: Vec<_> = got
        .iter()
        .filter(|e| e.kind == letibot_metrics::kind::COMPACTION)
        .collect();
    assert_eq!(folds.len(), 1, "one pre-wall fold: {folds:#?}");
    let c = folds[0];
    assert_eq!(c.name.as_deref(), Some("pre-wall"));
    assert_eq!(c.outcome.as_deref(), Some("ok"));
    let before = attr_u64(c, "sent_before");
    let after = attr_u64(c, "sent_after");
    assert!(
        before > after,
        "the fold shrank the prompt: {before} -> {after}"
    );
    let mut sum = 0;
    for part in ["system", "tools", "template", "summary", "tail", "late"] {
        sum += attr_u64(c, part);
    }
    assert_eq!(sum, after, "the six parts sum to sent_after exactly");
    assert!(attr_u64(c, "system") > 0, "the system text is counted");
    assert!(attr_u64(c, "summary") > 0, "the record row leads the base");
    assert!(
        attr_u64(c, "system") + attr_u64(c, "tools") + attr_u64(c, "template") > 0,
        "the stable prefix is split across its three parts"
    );

    let waits: Vec<_> = got
        .iter()
        .filter(|e| e.kind == letibot_metrics::kind::WINDOW_FULL_TTFT)
        .collect();
    assert_eq!(waits.len(), 1, "one wait row: {waits:#?}");
    let w = waits[0];
    assert_eq!(w.outcome.as_deref(), Some("answered"));
    assert_eq!(w.get("how"), Some(&"pre-turn".into()));
    assert_eq!(w.name.as_deref(), Some("glm/glm-5.3"));
    assert_eq!(w.get("provider"), Some(&"glm".into()));
    assert_eq!(w.get("model"), Some(&"glm-5.3".into()));
    assert_eq!(w.session_id.as_deref(), Some(sid));
    let n1 = w.n[0].expect("the wait") as u64;
    let n2 = w.n[1].expect("the fold time") as u64;
    assert!(n1 >= n2, "the wait holds the fold: {n1} vs {n2}");
    assert!(w.n[2].is_some(), "and the grading round's own ttft: {w:#?}");
    assert_eq!(w.get("folds_ok"), Some(&1.into()));
    assert_eq!(w.get("folds_failed"), Some(&0.into()));
    assert!(w.get("first_token").is_none(), "the first byte was timed");
    let answered = got
        .iter()
        .rev()
        .find(|e| e.kind == letibot_metrics::kind::ROUND)
        .expect("the answering round");
    assert_eq!(
        w.turn_id, answered.turn_id,
        "the row belongs to the turn whose round answered"
    );
}

/// A round the provider refused for length is the wall too: the fold answers it and the
/// continuation's first token closes the wait, how `refused`.
#[test]
fn a_refused_round_is_answered_by_the_continuation_s_first_token() {
    let dir = Scratch::new("wf-refused");
    let sid = "s-wf-refused";
    let mut h = talking(
        &dir,
        sid,
        Parley {
            refuse_rounds: 1,
            fails_summary: false,
        },
    );
    h.cfg.context_window = Some(262_144);
    let ((), got) = letibot_metrics::capture(|| {
        h.submit_as_a_normal_session(Speaker::Operator, "first")
            .expect("the refused turn folds and continues");
    });
    let waits: Vec<_> = got
        .iter()
        .filter(|e| e.kind == letibot_metrics::kind::WINDOW_FULL_TTFT)
        .collect();
    assert_eq!(waits.len(), 1, "one wait row: {waits:#?}");
    let w = waits[0];
    assert_eq!(w.outcome.as_deref(), Some("answered"));
    assert_eq!(w.get("how"), Some(&"refused".into()));
    assert_eq!(w.get("folds_ok"), Some(&1.into()));
    assert!(w.n[0].is_some(), "the wait was measured");
    assert!(
        w.n[2].is_some(),
        "the continuation's round timed a first byte"
    );
    assert_eq!(w.name.as_deref(), Some("glm/glm-5.3"));
    let answered = got
        .iter()
        .rev()
        .find(|e| e.kind == letibot_metrics::kind::ROUND)
        .expect("the answering round");
    assert_eq!(w.turn_id, answered.turn_id);
}

/// A fold that does not land leaves the session blocked: the turn ends, and the wait is closed
/// `unanswered` with the failed fold counted.
#[test]
fn a_fold_that_fails_leaves_the_wait_unanswered() {
    let dir = Scratch::new("wf-failed");
    let sid = "s-wf-failed";
    let mut h = talking(
        &dir,
        sid,
        Parley {
            refuse_rounds: u32::MAX,
            fails_summary: true,
        },
    );
    h.cfg.context_window = Some(262_144);
    let ((), got) = letibot_metrics::capture(|| {
        let out = h.submit_as_a_normal_session(Speaker::Operator, "first");
        assert!(out.is_err(), "nothing answered the refused round");
    });
    let waits: Vec<_> = got
        .iter()
        .filter(|e| e.kind == letibot_metrics::kind::WINDOW_FULL_TTFT)
        .collect();
    assert_eq!(waits.len(), 1, "one wait row: {waits:#?}");
    let w = waits[0];
    assert_eq!(w.outcome.as_deref(), Some("unanswered"));
    assert_eq!(w.get("how"), Some(&"refused".into()));
    assert_eq!(w.get("folds_failed"), Some(&1.into()));
    assert_eq!(w.get("folds_ok"), Some(&0.into()));
    assert!(w.n[2].is_none(), "no token came: {w:#?}");
    assert!(
        w.get("first_token").is_none(),
        "and nothing was an upper bound"
    );
    let n1 = w.n[0].expect("the wait to the turn's end") as u64;
    let n2 = w.n[1].expect("the fold time") as u64;
    assert!(n1 >= n2, "the wait holds the failed fold: {n1} vs {n2}");
    let folds: Vec<_> = got
        .iter()
        .filter(|e| e.kind == letibot_metrics::kind::COMPACTION)
        .collect();
    assert_eq!(folds.len(), 1, "one failed fold: {folds:#?}");
    assert_eq!(folds[0].outcome.as_deref(), Some("failed"));
    assert_eq!(folds[0].name.as_deref(), Some("refused-door"));
    assert_eq!(
        attr_u64(folds[0], "sent_before"),
        attr_u64(folds[0], "sent_after"),
        "a fold that failed changed nothing"
    );
    let mut sum = 0;
    for part in ["system", "tools", "template", "summary", "tail", "late"] {
        sum += attr_u64(folds[0], part);
    }
    assert_eq!(sum, attr_u64(folds[0], "sent_after"));
    assert_eq!(
        attr_u64(folds[0], "sent_after"),
        h.sent_len(),
        "and the six sum to the prompt's sent length"
    );
}
