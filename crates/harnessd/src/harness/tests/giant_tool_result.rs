//! R732: a giant tool result — 16 MB, the size measured in the field — can neither put the wall at
//! its stored size nor make a compaction refuse. A store written before the write-side cap holds
//! such a row whole; the request path carries its bounded form, the wall counts what will be SENT,
//! and the fold clips it to a stub before it plans or builds a prompt.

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
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).unwrap();
        Scratch(p)
    }

    fn path(&self) -> &std::path::Path {
        &self.0
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// The window the session is judged against, and the body an old store holds whole.
const WINDOW: u64 = 262_144;
const GIANT: usize = 16 * 1024 * 1024;

/// What one provider round was handed.
#[derive(Clone)]
struct Asked {
    items: Vec<TranscriptItem>,
}

#[derive(Clone, Default)]
struct Recorded(Arc<Mutex<Vec<Asked>>>);

impl Recorded {
    fn asked(&self) -> Vec<Asked> {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }
}

impl letibot_backend::MessagesBackend for Recorded {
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
        req: &letibot_backend::TurnRequest<'_>,
        _on_delta: &mut dyn FnMut(&letibot_backend::Delta) -> letibot_backend::StreamFlow,
    ) -> Result<letibot_backend::Completion, letibot_backend::BackendError> {
        self.0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(Asked {
                items: req.items.to_vec(),
            });
        Ok(letibot_backend::Completion {
            text: "## Objective\n- a record of the work so far\n".into(),
            reasoning: String::new(),
            tool_calls: Vec::new(),
            finish: letibot_backend::Finish::Stop,
            cost: letibot_backend::TurnCost {
                meter: letibot_backend::Meter::Metered,
                prompt_tokens: 10,
                cached_tokens: 0,
                generated_tokens: 3,
                wall_ms: 1,
                micros_usd: None,
            },
            raw_usage: None,
            thoughts: Vec::new(),
        })
    }
}

/// A `providers.toml` entry for a door the operator runs: self-hosted, so the fold stays on the
/// session and rolls its history off to one side instead of cutting it in half.
fn a_self_hosted_door(dir: &std::path::Path) -> PathBuf {
    let file = dir.join("providers.toml");
    std::fs::write(
        &file,
        "[provider.fleet]\nprotocol = \"chat-completions\"\n\
         url = \"http://127.0.0.1:9/v1/chat/completions\"\n\
         model = \"fleet-180b\"\nwindow = 262144\nhosting = \"self\"\n",
    )
    .expect("the fixture's providers");
    file
}

/// A session on a 262144-token door, its provider the stub above.
fn a_session(dir: &Scratch, id: &str) -> (Harness, Recorded) {
    let mut cfg = Config::for_this_box(dir.path());
    at_always_ask(&mut cfg);
    cfg.dialect = crate::Dialect::Qwen;
    cfg.session_id = id.into();
    cfg.vocab_gguf = None;
    cfg.seat = crate::config::Seat::Coder;
    cfg.seat_overlay = Some(crate::config::SeatOverlay::default());
    cfg.unconfined = true;
    cfg.web_search = None;
    cfg.permission = Vec::new();
    cfg.http_retries = 0;
    cfg.endpoint_waits = Vec::new();
    cfg.auto_compact = false;
    cfg.store = Some(dir.path().join("sessions.db"));
    cfg.logs_root = Some(dir.path().join("logs"));
    let notes = dir.path().join("notes");
    std::fs::create_dir_all(&notes).unwrap();
    cfg.notes_home = Some(notes);
    cfg.providers_file = Some(a_self_hosted_door(dir.path()));
    cfg.provider = Some(crate::config::ProviderConfig {
        name: "fleet".into(),
        model: Some("fleet-180b".into()),
        api_key: None,
        thinking: false,
    });
    cfg.context_window = Some(WINDOW);
    let parts = Parts::load(&cfg).expect("the byte vocabulary loads");
    *parts.mode_store.write().unwrap() = crate::modes::ModeStore::default();
    let hub = Hub::new(&cfg.session_id);
    let mut h = Harness::open(&parts, cfg, hub).expect("the session opens");
    let recorder = Recorded::default();
    h.provider = Some(Box::new(recorder.clone()));
    (h, recorder)
}

fn user_said(text: &str) -> TranscriptItem {
    TranscriptItem::User {
        speaker: letibot_transcript::Speaker::Operator,
        parts: vec![UserPart::Text { text: text.into() }],
    }
}

fn assistant_said(text: &str) -> TranscriptItem {
    TranscriptItem::Assistant {
        text: text.into(),
        tool_calls: Vec::new(),
        truncated: false,
    }
}

fn a_call(id: &str, name: &str, arguments: &str) -> TranscriptItem {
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

fn a_result(call_id: &str, name: &str, payload: &str) -> TranscriptItem {
    TranscriptItem::ToolResult {
        call_id: call_id.into(),
        name: name.into(),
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

/// ~60k of ordinary conversation, then the 16 MB body an old store holds whole, appended the way a
/// resumed store would: straight into the session, past the write-side cap.
fn an_old_store_with_a_giant_row(h: &mut Harness) {
    let mut rows: Vec<TranscriptItem> = Vec::new();
    for i in 0..30 {
        rows.push(user_said(&format!("question {i}: {}", "q".repeat(1_000))));
        rows.push(assistant_said(&format!(
            "answer {i}: {}",
            "a".repeat(1_000)
        )));
    }
    rows.push(user_said("read the big log"));
    rows.push(a_call("c-big", "bash", "{\"command\":\"cat big.log\"}"));
    rows.push(a_result("c-big", "bash", &"x".repeat(GIANT)));
    h.session
        .append_items(&h.engine, &rows, &mut letibot_turn::events::NullSink)
        .expect("the old rows append");
}

/// Invariant 3: the wall counts what the next request will SEND. The stored row is 16 MB; the
/// request carries its bounded form, so the session is nowhere near the wall and the count a head
/// prints is the same one the wall judges.
#[test]
fn the_wall_counts_a_giant_row_as_the_request_will_send_it() {
    let dir = Scratch::new("giant-wall");
    let (mut h, _recorder) = a_session(&dir, "giant-wall");
    an_old_store_with_a_giant_row(&mut h);

    let stored = h.session.prompt_len() as u64;
    assert!(
        stored > GIANT as u64,
        "the fixture must hold the giant row whole: {stored} ledger units"
    );
    assert!(
        h.wall_count(stored) > WINDOW,
        "the stored row's own size is past the window, which is the bug: {} token(s)",
        h.wall_count(stored)
    );

    let sent = h.sent_len();
    let at = h
        .session
        .items
        .iter()
        .position(|i| matches!(i, TranscriptItem::ToolResult { call_id, .. } if call_id == "c-big"))
        .expect("the giant row is in the ledger");
    let giant_row = sent - h.sent_len_at(at);
    assert!(
        giant_row < 100_000,
        "the giant row costs its bounded form, not 16 MB: {giant_row} ledger units ({sent} whole)"
    );
    assert!(
        sent < 400_000,
        "the request carries the bounded form, not 16 MB: {sent} ledger units"
    );
    let resident = h.measure_resident();
    assert!(
        resident.tokens + crate::config::headroom_of(WINDOW) < WINDOW,
        "the wall is judged on what will be sent: {} token(s) of {WINDOW}",
        resident.tokens
    );
    assert_eq!(
        h.shown_ledger_tokens(),
        h.wall_count(sent),
        "the line a head prints is the count the wall judges"
    );
}

/// Invariant 2: compaction never refuses. The fold clips the giant row to a stub before it plans
/// or builds a prompt, so the summary turn reads the stub, lands, and the new base is small.
#[test]
fn a_fold_over_a_giant_row_clips_it_and_lands() {
    let dir = Scratch::new("giant-fold");
    let (mut h, recorder) = a_session(&dir, "giant-fold");
    an_old_store_with_a_giant_row(&mut h);

    let report = h.compact().expect("the fold over a giant row lands");
    assert!(
        !h.hub
            .retained()
            .iter()
            .any(|e| matches!(&e.event, SessionEvent::Warning { code, .. } if code == "fold_refused_no_room")),
        "the fold must never refuse for room: {:?}",
        h.hub.retained().len()
    );
    assert!(!report.fork.transcript_id.is_empty(), "a fork landed");

    let asked = recorder.asked();
    assert!(!asked.is_empty(), "the summary turn was asked");
    let ceiling = letibot_turn::fold_item_ceiling(WINDOW);
    for a in &asked {
        let mut total = 0usize;
        for item in &a.items {
            let body = letibot_sessionlog::view::body_of(item);
            total += body.len();
            if let TranscriptItem::ToolResult {
                call_id, payload, ..
            } = item
                && call_id == "c-big"
            {
                assert!(
                    payload.len() <= ceiling,
                    "the fold's prompt carries the clipped row: {} byte(s)",
                    payload.len()
                );
                assert!(
                    payload.contains("evicted before this record was written"),
                    "the row stands as the stub `recall` reaches it by: {payload}"
                );
            }
        }
        assert!(
            total < 1_000_000,
            "no pass of the fold carries 16 MB: {total} byte(s) of items"
        );
    }
    assert!(
        (h.session.prompt_len() as u64) < 1_000_000,
        "the base the fold landed on is small: {} ledger units",
        h.session.prompt_len()
    );
}

/// Invariant 1: the write path bounds a 16 MB result before it enters the ledger, and the whole of
/// it stays reachable by the pointer the row carries.
#[test]
fn a_giant_tool_result_is_bounded_before_it_enters_the_ledger() {
    let dir = Scratch::new("giant-write");
    let (mut h, _recorder) = a_session(&dir, "giant-write");
    let giant = "x".repeat(GIANT);
    let rows = [
        user_said("read the big log"),
        a_call("c-write", "bash", "{\"command\":\"cat big.log\"}"),
        a_result("c-write", "bash", &giant),
    ];
    h.session
        .append_items(&h.engine, &rows[..2], &mut letibot_turn::events::NullSink)
        .expect("the call appends");
    h.append_results(vec![rows[2].clone()])
        .expect("the result appends");

    let at = h
        .session
        .items
        .iter()
        .position(
            |i| matches!(i, TranscriptItem::ToolResult { call_id, .. } if call_id == "c-write"),
        )
        .expect("the result is in the ledger");
    let TranscriptItem::ToolResult { payload, .. } = &h.session.items[at] else {
        panic!("the row is a tool result");
    };
    let cap = letibot_transcript::stored::cap_for("bash");
    assert!(
        payload.len() <= cap,
        "{} byte(s) in the ledger row, cap {cap}",
        payload.len()
    );
    assert!(
        payload.contains("read_blob id="),
        "the row points at the whole body: {payload}"
    );
    assert!(
        h.session.prompt_len() < GIANT,
        "the ledger holds the bounded form: {} ledger units",
        h.session.prompt_len()
    );
}
