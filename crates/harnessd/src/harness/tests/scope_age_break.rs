//! A daemon whose bounded scope is at its age asks its turns to end at their OWN round boundary
//! (`Sessions::ask_turns_to_break_for_age` → `Registry::ask_to_break_at_the_boundary`). A turn that
//! is working reaches one in minutes and the daemon is restarted with its rows kept; a turn nobody
//! asked runs all of its rounds. The field shape this stands against is a package daemon whose
//! systemd scope reached `RuntimeMaxSec` mid-round: the SIGTERM cut the turn in half, and the only
//! thing the head was told was "daemon shutting down".

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use letibot_tools::runtime::{Invocation, InvokeCtx};
use letibot_tools::schema::{Access, ToolSchema};
use serde_json::Value;

use super::*;
use letibot_sessionlog::registry::Registry;

/// Why the daemon asked, in the sentence the turn ends with and every head's `Bye` carries.
const BOUND: &str =
    "package age bound: its scope is 1486 min old against a bound of about 1500 min";

/// The read a round proposes. Read-class, so the always-ask point admits it with nobody asked and
/// the round reaches its end the way a working round does.
struct Probe;

impl Tool for Probe {
    fn schema(&self) -> ToolSchema {
        ToolSchema::new(
            "age_probe",
            "Read one thing, for a round that must finish before the boundary.",
            serde_json::json!({"type": "object", "properties": {}}),
            Access::Read,
        )
    }

    fn invoke(&self, _ctx: &mut InvokeCtx<'_>, _args: &Value) -> Invocation {
        Invocation::ok("the read ran")
    }
}

/// A door whose FIRST round asks for one read and whose later rounds answer. When `leave` is set it
/// asks the daemon's leave inside its first call, which is the field's ordering: the forcing point
/// passes while a round is in flight, not between turns.
struct TwoRounds {
    /// How many times the door was asked. The test holds its own handle, so "the turn ended at a
    /// round boundary" is a number and not a reading of the rows.
    asked: Arc<AtomicUsize>,
    leave: Option<(Arc<Registry>, Arc<AtomicBool>)>,
}

fn a_door(leave: Option<(Arc<Registry>, Arc<AtomicBool>)>) -> (TwoRounds, Arc<AtomicUsize>) {
    let asked = Arc::new(AtomicUsize::new(0));
    (
        TwoRounds {
            asked: asked.clone(),
            leave,
        },
        asked,
    )
}

impl letibot_backend::MessagesBackend for TwoRounds {
    fn caps(&self) -> letibot_backend::BackendCaps {
        letibot_backend::BackendCaps::METERED_API
    }
    fn name(&self) -> &str {
        "fleet"
    }
    fn model(&self) -> &str {
        "fleet-180b"
    }
    fn authority(&self) -> String {
        "a fake provider".into()
    }

    fn complete(
        &self,
        _req: &letibot_backend::TurnRequest<'_>,
        _on_delta: &mut dyn FnMut(&letibot_backend::Delta) -> letibot_backend::StreamFlow,
    ) -> Result<letibot_backend::Completion, letibot_backend::BackendError> {
        let n = self.asked.fetch_add(1, Ordering::SeqCst) + 1;
        if n == 1
            && let Some((registry, mid_round)) = &self.leave
        {
            // Mid-round 0: the first round is in flight, and the daemon's forcing point comes.
            registry.ask_to_break_at_the_boundary(BOUND);
            mid_round.store(true, Ordering::SeqCst);
        }
        Ok(letibot_backend::Completion {
            text: if n == 1 { String::new() } else { "done".into() },
            reasoning: String::new(),
            tool_calls: if n == 1 {
                vec![letibot_transcript::ToolCall {
                    id: "c1".into(),
                    name: "age_probe".into(),
                    arguments: "{}".into(),
                }]
            } else {
                Vec::new()
            },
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
        })
    }
}

/// One session of its own, its hub in a registry the test holds, on the byte vocabulary. The door
/// is the caller's to hang, because it needs the registry this returns.
fn a_session(tag: &str) -> (Harness, Arc<Registry>) {
    let dir = letibot_sessionlog::testing::scratch_root().join(format!(
        "scope-age-{tag}-{}-{}",
        std::process::id(),
        letibot_sessionlog::registry::now_ms()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let mut cfg = Config::for_this_box(&dir);
    cfg.dialect = crate::Dialect::Qwen;
    cfg.session_id = format!("s-age-{tag}");
    at_always_ask(&mut cfg);
    cfg.vocab_gguf = None;
    cfg.web_search = None;
    cfg.http_retries = 0;
    cfg.endpoint_waits = Vec::new();
    cfg.auto_compact = false;
    cfg.store = Some(dir.join("sessions.db"));
    cfg.logs_root = Some(dir.join("logs"));
    let parts = Parts::load(&cfg).expect("the byte vocabulary loads");
    *parts.mode_store.write().unwrap() = crate::modes::ModeStore::default();
    let hub = Hub::new(&cfg.session_id);
    let registry = Registry::of(hub.clone());
    // The registry the door is asked through is the one the round loop reads: `open_with_registry`
    // seats it as the session's own, where `Harness::open` would make a registry of its own.
    let h = Harness::open_with_registry(
        &parts,
        cfg,
        hub.clone(),
        None,
        Some(Box::new(Probe)),
        registry.clone(),
    )
    .expect("the session opens");
    // A head, so the turn has somewhere to go: this is a package with the bridge holding it.
    let _head = hub.attach(
        "tui",
        "bridge",
        letibot_sessionlog::protocol::Caps::default(),
        0,
    );
    (h, registry)
}

/// The turn that is WORKING when the forcing point comes: round 0 finishes, its read runs and its
/// row is written, and the turn ends at the boundary before round 1 rather than under the bound.
/// This is the bug: before, nothing ended the turn and the scope's `RuntimeMaxSec` took it mid-round.
#[test]
fn a_turn_asked_mid_round_to_break_ends_at_the_next_boundary_with_its_round_kept() {
    let (mut h, registry) = a_session("mid-round");
    let mid_round = Arc::new(AtomicBool::new(false));
    let (door, asked) = a_door(Some((registry.clone(), mid_round.clone())));
    h.provider = Some(Box::new(door));

    let out = h.submit_operator("read one thing and answer");
    let err = out.expect_err("a turn the daemon asked to break does not answer");
    assert!(
        err.to_string().contains("package age bound"),
        "the turn's own ending names the bound: {err}"
    );
    assert_eq!(
        asked.load(Ordering::SeqCst),
        1,
        "the round that was in flight finished, and the next one never asked the door"
    );
    assert!(
        mid_round.load(Ordering::SeqCst),
        "the ask came while round 0 was running, which is the ordering this is about"
    );
    let kept = h.items().iter().any(|i| {
        matches!(
            i,
            TranscriptItem::ToolResult { call_id, .. } if call_id == "c1"
        )
    });
    assert!(
        kept,
        "the round the turn ran is in the ledger, so the work it did is not lost"
    );
}

/// And a prompt that arrives once the daemon has asked starts no round at all: the daemon is
/// leaving, and a round begun here is one the bound may cut in half. The sentence is the answer,
/// and the bridge reopens the session in a fresh scope seconds later.
#[test]
fn a_prompt_that_arrives_after_the_ask_starts_no_round_and_says_the_bound() {
    let (mut h, registry) = a_session("after-ask");
    let (door, asked) = a_door(None);
    h.provider = Some(Box::new(door));
    registry.ask_to_break_at_the_boundary(BOUND);

    let out = h.submit_operator("read one thing and answer");
    let err = out.expect_err("no round is started once the daemon asked to break");
    assert!(
        err.to_string().contains("package age bound"),
        "the refusal says why: {err}"
    );
    assert_eq!(
        asked.load(Ordering::SeqCst),
        0,
        "the daemon is leaving: it asks nothing of the door"
    );
}

/// The guard: with no ask, the same door runs both of its rounds and answers. The break is not
/// eager and costs no round of an ordinary turn.
#[test]
fn a_turn_nobody_asked_to_break_runs_every_round_and_answers() {
    let (mut h, _registry) = a_session("ordinary");
    let (door, asked) = a_door(None);
    h.provider = Some(Box::new(door));

    h.submit_operator("read one thing and answer")
        .expect("an ordinary turn answers");
    assert_eq!(
        asked.load(Ordering::SeqCst),
        2,
        "one round for the read, one for the answer"
    );
}
