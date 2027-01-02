//! The reader's tests, on a hand-written rollout fixture: a file and not a mock, because the
//! listing's facts (bytes, mtime, cwd) are the file's own and the rows prove their times.
//! Nothing here reads the operator's `~/.codex`: every fixture is a directory in the temp dir.

use super::*;
use letibot_transcript::{ReasoningField, ToolOutcome};
use serde_json::{Value, json};

const UUID: &str = "019c1f5e-0f4c-7000-8000-000000000001";
const OTHER: &str = "019c1f5e-0f4c-7000-8000-0000000000ff";

/// A throwaway Codex home with the date directories a rollout lives in.
fn scratch(tag: &str) -> PathBuf {
    use std::sync::atomic::{AtomicU32, Ordering};
    static N: AtomicU32 = AtomicU32::new(0);
    let p = std::env::temp_dir().join(format!(
        "letibot-codex-{tag}-{}-{}",
        std::process::id(),
        N.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = std::fs::remove_dir_all(&p);
    std::fs::create_dir_all(p.join("sessions/2026/12/26")).unwrap();
    p
}

fn rollout_path(home: &Path, id: &str) -> PathBuf {
    home.join("sessions/2026/12/26")
        .join(format!("rollout-2026-12-26T10-00-00-{id}.jsonl"))
}

fn write_lines(path: &Path, lines: &[Value]) {
    let body: Vec<String> = lines.iter().map(Value::to_string).collect();
    std::fs::write(path, body.join("\n") + "\n").unwrap();
}

fn kinds(rows: &[Row]) -> Vec<&'static str> {
    rows.iter()
        .map(|r| match &r.item {
            TranscriptItem::User { .. } => "user",
            TranscriptItem::Assistant { tool_calls, .. } if !tool_calls.is_empty() => "call",
            TranscriptItem::Assistant { .. } => "assistant",
            TranscriptItem::Reasoning { .. } => "reasoning",
            TranscriptItem::ToolResult { .. } => "tool_result",
            TranscriptItem::Notice { .. } => "notice",
            TranscriptItem::SegmentMark { .. } => "mark",
            TranscriptItem::Offer { .. } => "offer",
            TranscriptItem::System { .. } => "system",
        })
        .collect()
}

/// One rollout of the shapes Codex 0.180.0 writes (verified against the pinned CLI's own file):
/// the metadata lines, the developer and environment context it injects, the operator's words, a
/// thought, a shell call and its paired output, the answer, a second turn whose command failed,
/// and two lines this build does not read.
fn fixture(home: &Path) -> PathBuf {
    let path = rollout_path(home, UUID);
    let lines = vec![
        json!({"timestamp":"2026-12-26T10:00:00.000Z","ordinal":0,"type":"session_meta","payload":{
            "session_id": UUID, "id": UUID, "timestamp":"2026-12-26T10:00:00.000Z",
            "cwd": "/w/project", "originator":"codex_exec", "cli_version":"0.180.0",
            "source":"exec", "model_provider":"mock"
        }}),
        json!({"timestamp":"2026-12-26T10:00:00.500Z","type":"turn_context","payload":{
            "turn_id":"t1","cwd":"/w/project","model":"gpt-5.3-codex","approval_policy":"never"
        }}),
        json!({"timestamp":"2026-12-26T10:00:00.600Z","type":"response_item","payload":{
            "type":"message","id":"msg_dev","role":"developer",
            "content":[{"type":"input_text","text":"<skills_instructions>codex own"}]}}),
        json!({"timestamp":"2026-12-26T10:00:00.700Z","type":"response_item","payload":{
            "type":"message","id":"msg_env","role":"user",
            "content":[{"type":"input_text","text":"<environment_context>\n<cwd>/w/project</cwd></environment_context>"}],
            "internal_chat_message_metadata_passthrough":{
                "content_item_metadata":[{"provenance":{"type":"harness"}}]}}}),
        json!({"timestamp":"2026-12-26T10:00:01.000Z","type":"response_item","payload":{
            "type":"message","id":"msg_u1","role":"user",
            "content":[{"type":"input_text","text":"make the tests pass"}],
            "internal_chat_message_metadata_passthrough":{
                "content_item_metadata":[{"provenance":{"type":"user"}}]}}}),
        json!({"timestamp":"2026-12-26T10:00:02.000Z","type":"response_item","payload":{
            "type":"reasoning","id":"rs_1",
            "summary":[{"type":"summary_text","text":"need a shell"}],
            "content":[{"type":"reasoning_text","text":"I should run cargo test."}],
            "encrypted_content":"ENC"}}),
        json!({"timestamp":"2026-12-26T10:00:03.000Z","type":"response_item","payload":{
            "type":"function_call","status":"completed","id":"fc_1","name":"exec_command",
            "arguments":"{\"cmd\": \"cargo test\"}","call_id":"call_1"}}),
        json!({"timestamp":"2026-12-26T10:00:04.000Z","type":"response_item","payload":{
            "type":"function_call_output","id":"fco_1","call_id":"call_1",
            "output":"Process exited with code 0\nOutput:\nok\n"}}),
        json!({"timestamp":"2026-12-26T10:00:05.000Z","type":"response_item","payload":{
            "type":"message","id":"msg_a1","role":"assistant",
            "content":[{"type":"output_text","text":"Running the suite done."}]}}),
        json!({"timestamp":"2026-12-26T10:00:06.000Z","type":"event_msg","payload":{
            "type":"user_message","message":"make the tests pass"}}),
        json!({"timestamp":"2026-12-26T10:00:07.000Z","type":"token_usage_record","payload":{
            "model":"gpt-5.3-codex","usage":{
                "input_tokens":100,"cached_input_tokens":30,"cache_write_input_tokens":7,
                "output_tokens":20,"reasoning_output_tokens":5,"total_tokens":162}}}),
        json!({"timestamp":"2026-12-26T10:00:08.000Z","type":"response_item","payload":{
            "type":"message","id":"msg_u2","role":"user",
            "content":[{"type":"input_text","text":"again"}],
            "internal_chat_message_metadata_passthrough":{
                "content_item_metadata":[{"provenance":{"type":"user"}}]}}}),
        json!({"timestamp":"2026-12-26T10:00:09.000Z","type":"response_item","payload":{
            "type":"function_call","status":"completed","id":"fc_2","name":"exec_command",
            "arguments":"{\"cmd\": \"false\"}","call_id":"call_2"}}),
        json!({"timestamp":"2026-12-26T10:00:10.000Z","type":"response_item","payload":{
            "type":"function_call_output","id":"fco_2","call_id":"call_2",
            "output":"Process exited with code 1\nOutput:\n"}}),
        json!({"timestamp":"2026-12-26T10:00:11.000Z","type":"something-new","payload":{}}),
        json!({"timestamp":"2026-12-26T10:00:12.000Z","type":"response_item","payload":{
            "type":"mystery","id":"my_1"}}),
    ];
    write_lines(&path, &lines);
    path
}

#[test]
fn every_shape_maps_in_order_with_its_own_time_and_the_harness_context_is_counted() {
    let home = scratch("map");
    fixture(&home);
    let src = Source::open(&home).unwrap();

    let mut rows: Vec<Row> = Vec::new();
    let mut scraps: Vec<Scrap> = Vec::new();
    let mut progress: Vec<(u64, u64)> = Vec::new();
    let report = src
        .read(UUID, &mut |e| match e {
            Event::Progress { bytes, total } => progress.push((bytes, total)),
            Event::Row(r) => rows.push(r),
            Event::Scrap(s) => scraps.push(s),
        })
        .unwrap();

    // The operator's rows and the model's, in the file's order; the developer instructions and
    // the environment context Codex injects are not conversation rows.
    assert_eq!(
        kinds(&rows),
        vec![
            "user",
            "reasoning",
            "call",
            "tool_result",
            "assistant",
            "user",
            "call",
            "tool_result",
        ],
        "one or two rows per line, in the file's order: {rows:?}"
    );
    let ts = |s: &str| letibot_claude::parse_ts(s).unwrap();
    assert_eq!(rows[0].ts_ms, ts("2026-12-26T10:00:01.000Z"));
    assert_eq!(rows[1].ts_ms, ts("2026-12-26T10:00:02.000Z"));
    assert_eq!(rows[4].ts_ms, ts("2026-12-26T10:00:05.000Z"));
    assert_eq!(rows[6].ts_ms, ts("2026-12-26T10:00:09.000Z"));

    match &rows[1].item {
        TranscriptItem::Reasoning { text, field, .. } => {
            assert_eq!(
                text, "I should run cargo test.",
                "reasoning stays reasoning, with the model-visible content"
            );
            assert_eq!(field, &ReasoningField::ReasoningContent);
        }
        other => panic!("a reasoning row: {other:?}"),
    }
    match &rows[2].item {
        TranscriptItem::Assistant { tool_calls, .. } => {
            assert_eq!(tool_calls.len(), 1);
            assert_eq!(tool_calls[0].id, "call_1");
            assert_eq!(tool_calls[0].name, "shell");
            assert_eq!(
                tool_calls[0].arguments,
                json!({"command": "cargo test"}).to_string()
            );
        }
        other => panic!("a call row: {other:?}"),
    }
    match &rows[3].item {
        TranscriptItem::ToolResult {
            call_id,
            name,
            outcome,
            payload,
            ..
        } => {
            assert_eq!(call_id, "call_1");
            assert_eq!(name, "shell", "paired by the call id the call named");
            assert_eq!(outcome, &ToolOutcome::Ok);
            assert!(payload.contains("ok\n"), "{payload:?}");
        }
        other => panic!("a tool result row: {other:?}"),
    }
    match &rows[7].item {
        TranscriptItem::ToolResult { outcome, .. } => assert_eq!(
            outcome,
            &ToolOutcome::Failed {
                reason: "exit code 1".into()
            },
            "the exit code the output names is the outcome"
        ),
        other => panic!("a failed result row: {other:?}"),
    }

    assert_eq!(report.rows, 8);
    assert_eq!(
        report.injected, 2,
        "developer instructions and the environment context are Codex's own context"
    );
    assert_eq!(report.reasoning, 1);
    assert_eq!(report.unpaired_results, 0);
    assert_eq!(report.malformed, 0);
    assert_eq!(
        report.tokens.total(),
        162,
        "the model's own token record, in its units"
    );
    assert_eq!(report.unknown_types.get("something-new"), Some(&1));
    assert_eq!(report.unknown_types.get("response_item:mystery"), Some(&1));
    assert!(
        !scraps.is_empty(),
        "the unknown lines were said, not dropped"
    );
    assert_eq!(
        progress
            .last()
            .map(|(done, total)| done == total && *total > 0),
        Some(true),
        "the progress counter ends at the file's size"
    );
    assert!(
        report.summary().contains("imported 8 row(s)"),
        "{}",
        report.summary()
    );
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn the_listing_names_the_id_the_model_the_cwd_and_the_first_operator_line() {
    let home = scratch("list");
    let path = fixture(&home);
    let src = Source::open(&home).unwrap();
    let list = src.sessions().unwrap();
    assert_eq!(list.len(), 1);
    let m = &list[0];
    assert_eq!(m.id, UUID);
    assert_eq!(m.cwd.as_deref(), Some("/w/project"));
    assert_eq!(m.model.as_deref(), Some("gpt-5.3-codex"));
    assert_eq!(m.version.as_deref(), Some("0.180.0"));
    assert_eq!(m.first, "make the tests pass");
    assert_eq!(m.bytes, std::fs::metadata(&path).unwrap().len());
    assert!(m.mtime_ms > 0, "the file's own mtime, not a clock read");
    assert!(m.origin().contains("imported from Codex"), "{}", m.origin());
    assert!(m.origin().contains(UUID));
    assert!(m.origin().contains("gpt-5.3-codex"));
    assert!(m.line().starts_with(&format!("cx-{UUID}")), "{}", m.line());
    assert!(m.tsv().starts_with(&format!("cx-{UUID}\t")), "{}", m.tsv());
    assert_eq!(src.locate(UUID).unwrap(), path);
    assert_eq!(src.directory(UUID).unwrap(), "/w/project");
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn an_absent_home_and_an_unknown_id_are_said_as_themselves() {
    let home = scratch("errors");
    let absent = home.join("not-there");
    let err = Source::open(&absent)
        .err()
        .expect("no directory")
        .to_string();
    assert!(err.contains("no Codex sessions directory"), "{err}");
    assert!(
        err.contains("not-there"),
        "the sentence names the path: {err}"
    );
    let src = Source::open(&home).unwrap();
    let err = src.tree(OTHER).err().expect("no rollout").to_string();
    assert!(err.contains("Codex has no rollout"), "{err}");
    assert!(err.contains(OTHER), "{err}");
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn a_result_whose_call_this_build_never_saw_is_counted_and_named_tool() {
    let home = scratch("unpaired");
    let path = rollout_path(&home, UUID);
    write_lines(
        &path,
        &[
            json!({"timestamp":"2026-12-26T10:00:01.000Z","type":"response_item","payload":{
            "type":"function_call_output","id":"fco_1","call_id":"call_gone","output":"orphan"}}),
        ],
    );
    let src = Source::open(&home).unwrap();
    let mut rows = Vec::new();
    let report = src
        .read(UUID, &mut |e| {
            if let Event::Row(r) = e {
                rows.push(r);
            }
        })
        .unwrap();
    assert_eq!(report.unpaired_results, 1);
    match &rows[0].item {
        TranscriptItem::ToolResult { name, .. } => assert_eq!(name, "tool"),
        other => panic!("a tool result: {other:?}"),
    }
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn the_import_rule_reads_cx_and_continues_codex_and_never_on_a_resume() {
    assert_eq!(import_target(false, &format!("cx-{UUID}")), Some(UUID));
    assert_eq!(import_target(false, &format!("codex-{UUID}")), Some(UUID));
    assert_eq!(import_target(true, &format!("cx-{UUID}")), None);
    assert!(import_target(false, "cx-").is_none());
    assert!(import_target(false, "s-1798").is_none());
    assert_eq!(continued(&format!("codex-{UUID}")), Some(UUID));
    assert!(continued("codex-not-a-uuid").is_none());
    assert!(continued("cx-019c1f5e-0f4c-7000-8000-000000000001").is_none());
    assert!(is_session_id(UUID));
    assert!(!is_session_id("../etc"));
}
