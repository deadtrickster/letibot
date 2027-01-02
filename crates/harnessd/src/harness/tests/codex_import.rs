//! A Codex rollout becomes a letibot session: `codex-<uuid>` imports its history so a head shows
//! it, runs its turns on Codex resuming that same thread, and a second continue reopens that
//! session instead of importing again. A conversation imported, answered on another model and
//! handed back as a rollout is imported again with every turn kept once. Synthetic rollouts only,
//! in the fixture's own `CODEX_HOME`; no real Codex and never the operator's `~/.codex`.

use super::*;
use crate::claude_engine::Engine;
use letibot_tools::mode::Mode;

const FAKE: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/src/codex_engine/fixtures/fake-codex-app-server"
);

const ID: &str = "019c1f5e-0f4c-7000-8000-0000000000aa";

/// The fixture's box, with the fake as the first `codex` on PATH. The fake logs beside itself.
fn a_box_with_codex(tag: &str) -> (OwnBox, std::path::PathBuf) {
    let mut own = OwnBox::new(tag, "");
    let bin = own.workspace().join("bin");
    std::fs::create_dir_all(&bin).expect("the fake's directory");
    letibot_tools::testing::copy_exec(&bin.join("codex"), std::path::Path::new(FAKE));
    let path = std::env::var_os("PATH").unwrap_or_default();
    let mut dirs = vec![bin.clone()];
    dirs.extend(std::env::split_paths(&path));
    own.env().set(
        "PATH",
        std::env::join_paths(dirs).expect("a PATH from the fixture's directories"),
    );
    (own, bin)
}

fn a_cfg(own: &OwnBox, home: &std::path::Path) -> Config {
    let mut cfg = Config::for_this_box(own.workspace());
    cfg.mode = Mode::ALLOW_ALL_HERE;
    cfg.store = Some(own.workspace().join("sessions.db"));
    cfg.notes_home = Some(own.notes().to_path_buf());
    cfg.providers_file = Some(own.providers().to_path_buf());
    cfg.web_search = None;
    // The shared home, pointed at the fixture: a test never writes the operator's `~/.codex`.
    cfg.codex_home = Some(home.to_path_buf());
    cfg
}

fn open(cfg: &Config) -> Harness {
    let parts = Parts::load(cfg).expect("the byte vocabulary needs no file");
    Harness::open(
        &parts,
        cfg.clone(),
        letibot_sessionlog::Hub::new(&cfg.session_id),
    )
    .expect("the session opens")
}

fn said(h: &Harness, text: &str) -> usize {
    h.items()
        .iter()
        .filter(|i| match i {
            TranscriptItem::User { parts, .. } => parts
                .iter()
                .any(|p| matches!(p, UserPart::Text { text: t } if t.contains(text))),
            TranscriptItem::Assistant { text: t, .. } => t.contains(text),
            TranscriptItem::Reasoning { text: t, .. } => t.contains(text),
            TranscriptItem::ToolResult { payload, .. } => payload.contains(text),
            _ => false,
        })
        .count()
}

fn turn(h: &mut Harness, words: &str) -> Reply {
    h.session
        .append_items(
            &h.engine,
            &[TranscriptItem::User {
                speaker: letibot_transcript::Speaker::Operator,
                parts: vec![UserPart::Text { text: words.into() }],
            }],
            &mut letibot_turn::events::NullSink,
        )
        .expect("the words append");
    h.codex_rounds().expect("the fake answers the turn")
}

fn continue_target(cfg: &Config, word: &str) -> crate::cli::continue_foreign::Target {
    let Some(crate::cli::continue_foreign::Word::Codex(typed)) =
        crate::cli::continue_foreign::parse(word)
    else {
        panic!("`{word}` names a Codex rollout");
    };
    let home = cfg.codex_home.clone().expect("the fixture's CODEX_HOME");
    let list = letibot_codex::Source::open(&home)
        .and_then(|s| s.sessions())
        .expect("the rollouts list");
    let stored = letibot_tokencore::Store::open(cfg.store.as_ref().expect("a store"))
        .and_then(|s| s.list_sessions())
        .expect("the store lists");
    crate::cli::continue_foreign::codex_target(&list, &stored, typed, &home)
        .expect("the rollout is found")
}

/// A rollout with one question, one answer, and the metadata a picker row reads.
fn rollout(home: &std::path::Path, cwd: &str, lines: &[String]) {
    let day = home.join("sessions/2026/12/26");
    std::fs::create_dir_all(&day).expect("the rollout's date directory");
    let meta = serde_json::json!({
        "timestamp": "2026-12-26T10:00:00.000Z",
        "type": "session_meta",
        "payload": {
            "session_id": ID,
            "id": ID,
            "timestamp": "2026-12-26T10:00:00.000Z",
            "cwd": cwd,
            "originator": "codex_exec",
            "cli_version": "0.180.0",
            "source": "exec",
        }
    });
    let turn_context = serde_json::json!({
        "timestamp": "2026-12-26T10:00:00.500Z",
        "type": "turn_context",
        "payload": { "cwd": cwd, "model": "gpt-5.3-codex" }
    });
    let mut all = vec![meta.to_string(), turn_context.to_string()];
    all.extend(lines.iter().cloned());
    std::fs::write(
        day.join(format!("rollout-2026-12-26T10-00-00-{ID}.jsonl")),
        all.join("\n") + "\n",
    )
    .expect("the rollout");
}

fn user_message(text: &str) -> String {
    serde_json::json!({
        "timestamp": "2026-12-26T10:00:01.000Z",
        "type": "response_item",
        "payload": {
            "type": "message",
            "id": "m-user",
            "role": "user",
            "content": [{ "type": "input_text", "text": text }],
            "internal_chat_message_metadata_passthrough": {
                "content_item_kinds": ["user.text"],
                "content_item_metadata": [{ "provenance": { "type": "user" } }],
            },
        }
    })
    .to_string()
}

fn answer_message(text: &str) -> String {
    serde_json::json!({
        "timestamp": "2026-12-26T10:00:05.000Z",
        "type": "response_item",
        "payload": {
            "type": "message",
            "id": "m-answer",
            "role": "assistant",
            "content": [{ "type": "output_text", "text": text }],
        }
    })
    .to_string()
}

#[test]
fn continuing_a_codex_rollout_resumes_its_thread_and_reopens_the_session_after() {
    let (mut own, bin) = a_box_with_codex("codex-continue");
    let home = own.workspace().join("codex-home");
    let cwd = own.workspace().display().to_string();
    rollout(
        &home,
        &cwd,
        &[
            user_message("CX-HISTORY-QUESTION"),
            answer_message("CX-HISTORY-ANSWER"),
        ],
    );
    let mut cfg = a_cfg(&own, &home);
    letibot_tokencore::Store::open(cfg.store.as_ref().unwrap()).expect("an empty store");

    // First time: a prefix names the rollout, and nothing holds it yet.
    let first = continue_target(&cfg, "codex-019c1f5e");
    assert!(first.fresh, "{first:?}");
    assert_eq!(first.id, format!("codex-{ID}"));
    assert_eq!(first.folder, cwd, "the rollout's own cwd seats the session");
    assert_eq!(first.title, "CX-HISTORY-QUESTION");
    cfg.session_id = first.id.clone();

    let mut h = open(&cfg);
    assert_eq!(
        said(&h, "CX-HISTORY-QUESTION"),
        1,
        "the history is imported"
    );
    assert_eq!(said(&h, "CX-HISTORY-ANSWER"), 1, "{:?}", h.items());
    assert_eq!(h.config().engine, Engine::Codex);
    assert_eq!(h.config().codex.thread.as_deref(), Some(ID));
    let out = turn(&mut h, "carry on from codex");
    assert_eq!(out.text, "FAKE-CODEX-ANSWER");
    let stdin = std::fs::read_to_string(bin.join("stdin")).expect("codex was told");
    assert!(
        stdin.contains("thread/resume") && stdin.contains(ID),
        "the same thread is resumed by id: {stdin}"
    );
    assert!(
        !stdin.contains("CX-HISTORY-QUESTION"),
        "Codex holds its own history, so none is carried: {stdin}"
    );
    drop(h);
    crate::harness::release_codex(&cfg.session_id);

    // Second time, by the `cx-` spelling: the session that holds it is reopened and the engine
    // comes back from the row.
    let again = continue_target(&cfg, &format!("cx-{ID}"));
    assert_eq!((again.id.as_str(), again.fresh), (first.id.as_str(), false));
    let mut h = open(&cfg);
    let restored = h.restore_provider_choice();
    assert_eq!(restored.as_deref(), Some("restored on Codex"));
    assert_eq!(h.config().engine, Engine::Codex);
    assert_eq!(h.config().codex.thread.as_deref(), Some(ID));
    assert_eq!(
        said(&h, "CX-HISTORY-QUESTION"),
        1,
        "imported once, not twice"
    );
    turn(&mut h, "still there?");
    let stdin = std::fs::read_to_string(bin.join("stdin")).expect("codex was told");
    assert_eq!(
        stdin
            .lines()
            .filter(|l| l.contains("thread/resume"))
            .count(),
        2,
        "each turn resumed the thread by id: {stdin}"
    );
    drop(h);
    crate::harness::release_codex(&cfg.session_id);
    drop(own);
}

/// Import a rollout, answer on another model, hand the session back as a Codex rollout, and
/// import that again: every turn appears exactly once and a call stays paired with its result.
#[test]
fn a_conversation_answered_on_another_model_handed_to_codex_is_imported_again_once() {
    let own = OwnBox::new("codex-round-trip", "");
    let home = own.workspace().join("codex-home");
    let cwd = own.workspace().display().to_string();
    let rollout_rows = vec![
        user_message("RT-QUESTION"),
        serde_json::json!({
            "timestamp": "2026-12-26T10:00:02.000Z",
            "type": "response_item",
            "payload": {
                "type": "reasoning",
                "id": "rs_1",
                "summary": [{ "type": "summary_text", "text": "RT-THOUGHT" }],
                "content": [{ "type": "reasoning_text", "text": "RT-THOUGHT" }],
            }
        })
        .to_string(),
        serde_json::json!({
            "timestamp": "2026-12-26T10:00:03.000Z",
            "type": "response_item",
            "payload": {
                "type": "function_call",
                "status": "completed",
                "id": "fc_1",
                "name": "exec_command",
                "arguments": "{\"cmd\": \"echo RT-CALL\"}",
                "call_id": "call_1",
            }
        })
        .to_string(),
        serde_json::json!({
            "timestamp": "2026-12-26T10:00:04.000Z",
            "type": "response_item",
            "payload": {
                "type": "function_call_output",
                "id": "fco_1",
                "call_id": "call_1",
                "output": "Process exited with code 0\nOutput:\nRT-OUTPUT\n",
            }
        })
        .to_string(),
        answer_message("RT-ANSWER"),
    ];
    rollout(&home, &cwd, &rollout_rows);
    let mut cfg = a_cfg(&own, &home);
    cfg.session_id = format!("cx-{ID}");
    letibot_tokencore::Store::open(cfg.store.as_ref().unwrap()).expect("an empty store");

    let mut h = open(&cfg);
    for marker in ["RT-QUESTION", "RT-THOUGHT", "RT-OUTPUT", "RT-ANSWER"] {
        assert_eq!(said(&h, marker), 1, "{marker}: {:?}", h.items());
    }
    let arguments: Vec<&str> = h
        .items()
        .iter()
        .filter_map(|i| match i {
            TranscriptItem::Assistant { tool_calls, .. } => Some(tool_calls.as_slice()),
            _ => None,
        })
        .flatten()
        .map(|c| c.arguments.as_str())
        .collect();
    assert_eq!(arguments, vec![r#"{"command":"echo RT-CALL"}"#]);
    // A turn answered on this head's own model joins the conversation letibot holds.
    h.append_imported(&[
        TranscriptItem::User {
            speaker: letibot_transcript::Speaker::Operator,
            parts: vec![UserPart::Text {
                text: "RT-OTHER-MODEL".into(),
            }],
        },
        TranscriptItem::Assistant {
            text: "RT-OTHER-ANSWER".into(),
            tool_calls: Vec::new(),
            truncated: false,
        },
    ])
    .expect("the other model's turn lands");
    h.persist().expect("the rows reach the store");
    drop(h);
    crate::harness::release_codex(&cfg.session_id);

    // Handed back as a rollout `codex resume <uuid>` opens, then read by this crate's reader.
    let back = own.workspace().join("handed-back");
    let store = letibot_tokencore::Store::open(cfg.store.as_ref().unwrap()).expect("the store");
    assert_eq!(
        crate::cli::handover_codex(store, &cfg.session_id, &back).expect("the handover"),
        0
    );
    let src = letibot_codex::Source::open(&back).expect("the handover directory");
    let list = src.sessions().expect("the rollout it wrote");
    assert_eq!(list.len(), 1);
    let back_id = list[0].id.clone();
    let mut rows: Vec<TranscriptItem> = Vec::new();
    src.read(&back_id, &mut |e| {
        if let letibot_codex::Event::Row(r) = e {
            rows.push(r.item);
        }
    })
    .expect("the rollout reads back");
    let count = |needle: &str| {
        rows.iter()
            .filter(|i| match i {
                TranscriptItem::User { parts, .. } => parts
                    .iter()
                    .any(|p| matches!(p, UserPart::Text { text } if text.contains(needle))),
                TranscriptItem::Assistant { text, .. } => text.contains(needle),
                TranscriptItem::Reasoning { text, .. } => text.contains(needle),
                TranscriptItem::ToolResult { payload, .. } => payload.contains(needle),
                _ => false,
            })
            .count()
    };
    for marker in [
        "RT-QUESTION",
        "RT-THOUGHT",
        "RT-ANSWER",
        "RT-OUTPUT",
        "RT-OTHER-MODEL",
        "RT-OTHER-ANSWER",
    ] {
        assert_eq!(count(marker), 1, "{marker}: {rows:?}");
    }
    let calls: Vec<&str> = rows
        .iter()
        .filter_map(|i| match i {
            TranscriptItem::Assistant { tool_calls, .. } => Some(tool_calls.as_slice()),
            _ => None,
        })
        .flatten()
        .map(|c| c.id.as_str())
        .collect();
    assert_eq!(calls, vec!["call_1"], "one call: {rows:?}");
    let arguments: Vec<&str> = rows
        .iter()
        .filter_map(|i| match i {
            TranscriptItem::Assistant { tool_calls, .. } => Some(tool_calls.as_slice()),
            _ => None,
        })
        .flatten()
        .map(|c| c.arguments.as_str())
        .collect();
    assert_eq!(arguments, vec![r#"{"command":"echo RT-CALL"}"#], "{rows:?}");
    assert_eq!(
        rows.iter()
            .filter(
                |i| matches!(i, TranscriptItem::ToolResult { call_id, .. } if call_id == "call_1")
            )
            .count(),
        1
    );
    assert!(
        rows.iter()
            .any(|i| matches!(i, TranscriptItem::Reasoning { .. })),
        "the thought stayed a thought: {rows:?}"
    );
    drop(own);
}
