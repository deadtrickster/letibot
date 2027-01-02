//! The writer's tests: the rollout `codex resume <uuid>` finds, the Markdown beside it, and the
//! round trip through this crate's own reader — every turn once. Synthetic rows only.

use super::*;
use crate::{Event, Source};
use letibot_transcript::{
    ReasoningField, SegmentEdge, Speaker, SystemOrigin, ToolCall, ToolOutcome, TranscriptItem,
    UserPart,
};
use serde_json::Value;

const ID: &str = "019c1f5e-0f4c-7000-8000-0000000000aa";

fn scratch(tag: &str) -> PathBuf {
    use std::sync::atomic::{AtomicU32, Ordering};
    static N: AtomicU32 = AtomicU32::new(0);
    let p = std::env::temp_dir().join(format!(
        "letibot-codex-ho-{tag}-{}-{}",
        std::process::id(),
        N.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = std::fs::remove_dir_all(&p);
    std::fs::create_dir_all(&p).unwrap();
    p
}

fn meta() -> Meta {
    Meta {
        session_id: ID.to_string(),
        cwd: "/w/project".to_string(),
        git_branch: Some("main".to_string()),
        version: "letibot-0.7.2".to_string(),
    }
}

fn user(text: &str) -> TranscriptItem {
    TranscriptItem::User {
        parts: vec![UserPart::Text { text: text.into() }],
        speaker: Speaker::Operator,
    }
}

fn assistant(text: &str) -> TranscriptItem {
    TranscriptItem::Assistant {
        text: text.into(),
        tool_calls: vec![],
        truncated: false,
    }
}

fn result(call_id: &str, payload: &str) -> TranscriptItem {
    TranscriptItem::ToolResult {
        call_id: call_id.into(),
        name: "shell".into(),
        outcome: ToolOutcome::Ok,
        payload: payload.into(),
        edits: vec![],
        origin: None,
        media: None,
        blobs: vec![],
        ran_ms: None,
        decision: None,
    }
}

fn turns() -> Vec<(u64, TranscriptItem)> {
    vec![
        (1_000, user("make the tests pass")),
        (
            2_000,
            TranscriptItem::Reasoning {
                text: "weighing it".into(),
                field: ReasoningField::ReasoningContent,
                truncated: false,
            },
        ),
        (
            3_000,
            TranscriptItem::Assistant {
                text: "Running it.".into(),
                tool_calls: vec![ToolCall {
                    id: "call_1".into(),
                    name: "shell".into(),
                    arguments: r#"{"command":"cargo test"}"#.into(),
                }],
                truncated: false,
            },
        ),
        (
            4_000,
            result("call_1", "Process exited with code 0\nOutput:\nok\n"),
        ),
        (5_000, assistant("done")),
    ]
}

fn rollout_lines(path: &Path) -> Vec<Value> {
    std::fs::read_to_string(path)
        .expect("the rollout")
        .lines()
        .map(|l| serde_json::from_str::<Value>(l).expect("each line is JSON"))
        .collect()
}

#[test]
fn a_handover_writes_a_rollout_codex_resume_finds_by_uuid_and_the_markdown_beside_it() {
    let home = scratch("write");
    let w = write_handover(&turns(), &meta(), &home).expect("a handover");

    assert_eq!(w.session_id, ID);
    // `<home>/sessions/YYYY/MM/DD/rollout-<stamp>-<uuid>.jsonl`, the tree `codex resume` scans.
    let rel = w.rollout.strip_prefix(&home).unwrap().to_string_lossy();
    let parts: Vec<&str> = rel.split('/').collect();
    assert_eq!(parts.len(), 5, "{}", w.rollout.display());
    assert_eq!(parts[0], "sessions");
    assert_eq!((parts[1].len(), parts[2].len(), parts[3].len()), (4, 2, 2));
    let suffix = format!("-{ID}.jsonl");
    assert!(
        parts[4].starts_with("rollout-") && parts[4].ends_with(&suffix),
        "{}",
        parts[4]
    );
    let stamp = &parts[4]["rollout-".len()..parts[4].len() - suffix.len()];
    assert_eq!(stamp.len(), 19, "YYYY-MM-DDThh-mm-ss: {stamp}");
    assert_eq!(&stamp[10..11], "T", "{stamp}");
    assert_eq!(&stamp[13..14], "-", "{stamp}");
    assert!(w.rollout.exists());
    assert!(w.markdown.exists(), "{}", w.markdown.display());
    let md = std::fs::read_to_string(&w.markdown).unwrap();
    assert!(md.contains("handed to Codex") && md.contains(ID), "{md}");

    let lines = rollout_lines(&w.rollout);
    assert_eq!(w.lines as usize, lines.len(), "the count is the file's own");
    assert_eq!(lines.len(), 6, "session_meta + five rows");
    let first = &lines[0];
    assert_eq!(first["type"], "session_meta");
    assert_eq!(first["payload"]["session_id"], ID);
    assert_eq!(first["payload"]["id"], ID);
    assert_eq!(first["payload"]["cwd"], "/w/project");
    assert_eq!(first["payload"]["originator"], "letibot");
    assert_eq!(first["payload"]["cli_version"], "letibot-0.7.2");
    assert!(
        first["timestamp"].as_str().is_some(),
        "codex's reader needs the envelope's timestamp"
    );

    // The shapes a Codex 0.180.0 rollout carries for these rows.
    let items: Vec<&Value> = lines[1..].iter().map(|l| &l["payload"]).collect();
    assert_eq!(items[0]["type"], "message");
    assert_eq!(items[0]["role"], "user");
    assert_eq!(items[0]["content"][0]["type"], "input_text");
    assert_eq!(items[0]["content"][0]["text"], "make the tests pass");
    assert_eq!(items[1]["type"], "reasoning");
    assert_eq!(items[1]["content"][0]["type"], "reasoning_text");
    assert_eq!(items[1]["content"][0]["text"], "weighing it");
    assert_eq!(items[2]["type"], "message");
    assert_eq!(items[2]["role"], "assistant");
    assert_eq!(items[2]["content"][0]["type"], "output_text");
    assert_eq!(items[3]["type"], "function_call");
    assert_eq!(items[3]["name"], "exec_command");
    assert_eq!(items[3]["call_id"], "call_1");
    let args: Value = serde_json::from_str(items[3]["arguments"].as_str().unwrap()).unwrap();
    assert_eq!(args, serde_json::json!({"cmd": "cargo test"}));
    assert_eq!(items[4]["type"], "function_call_output");
    assert_eq!(items[4]["call_id"], "call_1");
    assert!(items[4]["output"].as_str().unwrap().contains("ok\n"));
    assert_eq!(items[5]["type"], "message");
    assert_eq!(items[5]["content"][0]["text"], "done");
    for l in &lines[1..] {
        assert!(
            l["timestamp"].as_str().is_some(),
            "every line carries the envelope timestamp codex's reader requires: {l}"
        );
        assert_eq!(l["type"], "response_item");
    }
    assert_eq!(
        w.skipped,
        Skipped::default(),
        "every row of this conversation was carried"
    );

    // And this crate's own reader finds it by the uuid and reads the same conversation back.
    let src = Source::open(&home).unwrap();
    let list = src.sessions().unwrap();
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].id, ID);
    assert_eq!(list[0].cwd.as_deref(), Some("/w/project"));
    assert_eq!(list[0].first, "make the tests pass");
    let mut rows = Vec::new();
    src.read(ID, &mut |e| {
        if let Event::Row(r) = e {
            rows.push(r.item);
        }
    })
    .unwrap();
    assert_eq!(
        rows.len(),
        6,
        "message, reasoning, message, call, result, message"
    );
    assert!(matches!(
        &rows[0],
        TranscriptItem::User {
            speaker: Speaker::Operator,
            ..
        }
    ));
    assert!(matches!(&rows[1], TranscriptItem::Reasoning { text, .. } if text == "weighing it"));
    match &rows[3] {
        TranscriptItem::Assistant { tool_calls, .. } => {
            assert_eq!(tool_calls[0].name, "shell");
            assert_eq!(
                tool_calls[0].arguments,
                serde_json::json!({"command": "cargo test"}).to_string()
            );
        }
        other => panic!("a call row: {other:?}"),
    }
    match &rows[4] {
        TranscriptItem::ToolResult { name, outcome, .. } => {
            assert_eq!(name, "shell");
            assert_eq!(outcome, &ToolOutcome::Ok);
        }
        other => panic!("a result row: {other:?}"),
    }
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn a_handover_says_what_it_did_not_carry_and_never_fakes_a_row() {
    let home = scratch("skip");
    let items = vec![
        (1_000, user("carried")),
        (
            2_000,
            TranscriptItem::System {
                text: "letibot's own system prompt".into(),
                origin: SystemOrigin::Bootstrap,
            },
        ),
        (
            3_000,
            TranscriptItem::SegmentMark {
                segment_id: "1".into(),
                label: "l".into(),
                kind: "k".into(),
                edge: SegmentEdge::Open,
            },
        ),
        (
            4_000,
            TranscriptItem::Assistant {
                text: String::new(),
                tool_calls: vec![],
                truncated: false,
            },
        ),
    ];
    let w = write_handover(&items, &meta(), &home).expect("a handover");
    assert_eq!(w.skipped.system, 1);
    assert_eq!(w.skipped.marks, 1);
    assert_eq!(w.skipped.empty, 1);
    let said = w.skipped.said();
    assert!(said.contains("system row"), "{said}");
    assert!(
        said.contains("marker row") && said.contains("not in it"),
        "the sentence says these were not carried: {said}"
    );
    assert_eq!(w.skipped.total(), 3);
    assert_eq!(
        rollout_lines(&w.rollout).len(),
        2,
        "session_meta + the one row"
    );
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn a_row_with_no_recorded_time_carries_the_rollouts_own_and_says_so() {
    let home = scratch("time");
    let items = vec![(0, user("no source time"))];
    let w = write_handover(&items, &meta(), &home).expect("a handover");
    assert_eq!(w.skipped.no_time, 1);
    assert!(
        w.skipped.said().contains("timestamp"),
        "{}",
        w.skipped.said()
    );
    let lines = rollout_lines(&w.rollout);
    assert!(
        lines[1]["timestamp"].as_str().is_some(),
        "codex's reader skips a response line with no timestamp, so one is written and the report says whose it is"
    );
    let src = Source::open(&home).unwrap();
    let mut rows = Vec::new();
    src.read(ID, &mut |e| {
        if let Event::Row(r) = e {
            rows.push(r.item);
        }
    })
    .unwrap();
    assert_eq!(rows.len(), 1);
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn a_handover_keeps_the_speaker_it_was_given() {
    let home = scratch("speaker");
    let items = vec![
        (
            1_000,
            TranscriptItem::User {
                parts: vec![UserPart::Text {
                    text: "a notice from the session".into(),
                }],
                speaker: Speaker::Agent,
            },
        ),
        (
            2_000,
            TranscriptItem::User {
                parts: vec![UserPart::Text {
                    text: "from another agent".into(),
                }],
                speaker: Speaker::Peer {
                    from: "cc@rano".into(),
                },
            },
        ),
    ];
    write_handover(&items, &meta(), &home).expect("a handover");
    let src = Source::open(&home).unwrap();
    let mut rows = Vec::new();
    src.read(ID, &mut |e| {
        if let Event::Row(r) = e {
            rows.push(r.item);
        }
    })
    .unwrap();
    assert_eq!(rows.len(), 2);
    assert!(matches!(
        &rows[0],
        TranscriptItem::User {
            speaker: Speaker::Agent,
            ..
        }
    ));
    assert!(matches!(
        &rows[1],
        TranscriptItem::User { speaker: Speaker::Peer { from }, .. } if from == "cc@rano"
    ));
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn the_return_trip_keeps_every_turn_once() {
    // A Codex rollout is imported, a turn is added on another model, the conversation is handed
    // back, and the handover is imported again: every row appears exactly once.
    let first_home = scratch("rt-first");
    let path = first_home.join(format!(
        "sessions/2026/12/26/rollout-2026-12-26T10-00-00-{ID}.jsonl"
    ));
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let lines = vec![
        serde_json::json!({"timestamp":"2026-12-26T10:00:00.000Z","type":"session_meta","payload":{
            "session_id": ID, "id": ID, "timestamp":"2026-12-26T10:00:00.000Z",
            "cwd": "/w/project", "originator":"codex_exec", "cli_version":"0.180.0",
            "source":"exec", "model_provider":"mock"}}),
        serde_json::json!({"timestamp":"2026-12-26T10:00:01.000Z","type":"turn_context","payload":{
            "cwd":"/w/project","model":"gpt-5.3-codex"}}),
        serde_json::json!({"timestamp":"2026-12-26T10:00:02.000Z","type":"response_item","payload":{
            "type":"message","id":"m1","role":"user",
            "content":[{"type":"input_text","text":"MARKER-QUESTION"}],
            "internal_chat_message_metadata_passthrough":{"content_item_metadata":[{"provenance":{"type":"user"}}]}}}),
        serde_json::json!({"timestamp":"2026-12-26T10:00:03.000Z","type":"response_item","payload":{
            "type":"reasoning","id":"r1","content":[{"type":"reasoning_text","text":"MARKER-THOUGHT"}]}}),
        serde_json::json!({"timestamp":"2026-12-26T10:00:04.000Z","type":"response_item","payload":{
            "type":"function_call","status":"completed","id":"f1","name":"exec_command",
            "arguments":"{\"cmd\": \"echo MARKER-TOOL\"}","call_id":"call_1"}}),
        serde_json::json!({"timestamp":"2026-12-26T10:00:05.000Z","type":"response_item","payload":{
            "type":"function_call_output","id":"o1","call_id":"call_1",
            "output":"Process exited with code 0\nOutput:\nMARKER-OUTPUT\n"}}),
        serde_json::json!({"timestamp":"2026-12-26T10:00:06.000Z","type":"response_item","payload":{
            "type":"message","id":"m2","role":"assistant",
            "content":[{"type":"output_text","text":"MARKER-ANSWER"}]}}),
    ];
    std::fs::write(
        &path,
        lines
            .iter()
            .map(Value::to_string)
            .collect::<Vec<_>>()
            .join("\n")
            + "\n",
    )
    .unwrap();

    let src = Source::open(&first_home).unwrap();
    let mut imported: Vec<(u64, TranscriptItem)> = Vec::new();
    src.read(ID, &mut |e| {
        if let Event::Row(r) = e {
            imported.push((r.ts_ms, r.item));
        }
    })
    .unwrap();
    assert_eq!(imported.len(), 5, "user, reasoning, call, result, answer");

    // A turn answered on another model joins the conversation letibot holds.
    imported.push((7_000, user("MARKER-OTHER-MODEL")));
    imported.push((8_000, assistant("MARKER-OTHER-ANSWER")));

    let second_home = scratch("rt-second");
    let w = write_handover(&imported, &meta(), &second_home).expect("a handover");
    assert_eq!(w.skipped.total(), 0, "{}", w.skipped.said());

    let again = Source::open(&second_home).unwrap();
    let mut rows: Vec<TranscriptItem> = Vec::new();
    again
        .read(ID, &mut |e| {
            if let Event::Row(r) = e {
                rows.push(r.item);
            }
        })
        .unwrap();
    let markers = |needle: &str| {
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
    assert_eq!(markers("MARKER-QUESTION"), 1, "{rows:?}");
    assert_eq!(markers("MARKER-THOUGHT"), 1, "{rows:?}");
    assert_eq!(markers("MARKER-ANSWER"), 1, "{rows:?}");
    assert_eq!(markers("MARKER-OUTPUT"), 1, "{rows:?}");
    assert_eq!(markers("MARKER-OTHER-MODEL"), 1, "{rows:?}");
    assert_eq!(markers("MARKER-OTHER-ANSWER"), 1, "{rows:?}");
    // The call is still one call paired with one result.
    let calls: Vec<&str> = rows
        .iter()
        .filter_map(|i| match i {
            TranscriptItem::Assistant { tool_calls, .. } => Some(tool_calls.as_slice()),
            _ => None,
        })
        .flatten()
        .map(|c| c.id.as_str())
        .collect();
    assert_eq!(calls, vec!["call_1"]);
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
    let _ = std::fs::remove_dir_all(&first_home);
    let _ = std::fs::remove_dir_all(&second_home);
}
