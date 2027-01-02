//! The Codex wire as its own tests: the framing that keeps the two id spaces apart, the
//! notification mapping over the shapes from the live capture, the item rows, the choice word,
//! and one full handshake-and-turn against the fixture's fake app-server. The fake is copied
//! into a scratch tree before it runs, so its log files - and its `CODEX_HOME` - never land
//! beside the source or under the operator's home.

use super::*;
use std::path::PathBuf;

const FAKE: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/src/codex_engine/fixtures/fake-codex-app-server"
);

/// A scratch tree of its own, under the temp dir, removed when the test ends.
fn scratch(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "letibot-codex-{tag}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).expect("a scratch directory");
    dir
}

/// The fake, copied out of the source tree so its log files land in the scratch tree.
fn fake_in(dir: &Path) -> PathBuf {
    let to = dir.join("codex");
    // Through the install guard, never `fs::copy`: the copy holds the name open for writing for
    // its whole length and a fork another test thread made keeps that descriptor until its own
    // exec, so the `Proc::start` below answers `ETXTBSY` for as long as that fork waits for a
    // core. The guard writes through a child and renames, leaving no writer on the inode.
    letibot_tools::testing::copy_exec(&to, Path::new(FAKE));
    to
}

/// How long one line of the fake's output may take before the test calls it a hang. A hang
/// guard, not a speed limit: the fake is a shell script of a dozen forks, and a saturated box
/// can put off every one of them. Only a fake that never answers is a failing fake.
const HANG_GUARD: std::time::Duration = std::time::Duration::from_secs(300);

/// One line off the channel, behind [`HANG_GUARD`].
fn recv(proc: &Proc) -> In {
    let line = proc
        .lines
        .recv_timeout(HANG_GUARD)
        .expect("the fake answers; only a wedged one takes the whole guard");
    parse_in(&line).unwrap_or_else(|| panic!("the fake speaks JSON-RPC: {line}"))
}

// ---------------------------------------------------------------------------
// Framing
// ---------------------------------------------------------------------------

#[test]
fn the_two_id_spaces_stay_apart() {
    // Our request's answer: a string id and a result, no method.
    let response =
        parse_in(r#"{"jsonrpc":"2.0","id":"letibot-initialize-1","result":{"userAgent":"x"}}"#)
            .expect("a response");
    assert_eq!(
        response,
        In::Response {
            id: "letibot-initialize-1".into(),
            result: json!({"userAgent": "x"}),
            error: None,
        }
    );
    // A server request carries BOTH an id and a method - and the first one the probe saw had
    // `"id":0`, a number that could answer none of our requests.
    let request = parse_in(
        r#"{"jsonrpc":"2.0","id":0,"method":"execCommandApproval","params":{"command":"ls"}}"#,
    )
    .expect("a request");
    assert_eq!(
        request,
        In::Request {
            id: json!(0),
            method: "execCommandApproval".into(),
            params: json!({"command": "ls"}),
        }
    );
    // A numeric id with no method answers a request letibot never sent: it is nothing here.
    assert!(parse_in(r#"{"jsonrpc":"2.0","id":7,"result":{}}"#).is_none());
    // A refusal of one of our requests is an answer with an error, not a lost request.
    let refused =
        parse_in(r#"{"jsonrpc":"2.0","id":"letibot-turn/start-3","error":{"message":"no"}}"#)
            .expect("an error answer");
    assert_eq!(
        refused,
        In::Response {
            id: "letibot-turn/start-3".into(),
            result: Value::Null,
            error: Some("no".into()),
        }
    );
    assert!(parse_in("not json at all").is_none());
    // Notifications carry a method and no id.
    let note =
        parse_in(r#"{"jsonrpc":"2.0","method":"turn/started","params":{}}"#).expect("a note");
    assert!(matches!(note, In::Notification { .. }));
}

#[test]
fn the_answer_to_a_server_request_keeps_the_id_it_came_with() {
    // Codex numbers its own requests; the answer must go back under the number, not a string.
    let line = response_line(&json!(0), json!({"decision": "never"}));
    assert!(line.contains(r#""id":0"#), "{line}");
    let line = error_line(&json!(3), "no cards yet");
    let v: Value = serde_json::from_str(&line).expect("valid json");
    assert_eq!(v["id"], json!(3));
    assert_eq!(v["error"]["message"], "no cards yet");
}

// ---------------------------------------------------------------------------
// Mapping
// ---------------------------------------------------------------------------

#[test]
fn a_captured_turn_maps_open_by_open() {
    // The shapes of the live capture (design §b.3), in the order they arrived.
    assert_eq!(
        map_notification("turn/started", &json!({})),
        vec![Out::TurnOpened]
    );
    let delta = map_notification(
        "item/agentMessage/delta",
        &json!({"itemId": "m1", "delta": "hel"}),
    );
    assert_eq!(delta, vec![Out::Delta("hel".into())]);
    // An empty delta paints nothing.
    assert!(map_notification("item/agentMessage/delta", &json!({"delta": ""})).is_empty());
    let rows = map_notification(
        "item/completed",
        &json!({"item": {"type": "agentMessage", "id": "m1", "text": "hello"}}),
    );
    assert_eq!(
        rows,
        vec![Out::Row(TranscriptItem::Assistant {
            text: "hello".into(),
            tool_calls: vec![],
            truncated: false,
        })]
    );
    // `inputTokens` includes both cache figures: cached and cache-write are its subsets.
    let usage = map_notification(
        "thread/tokenUsage/updated",
        &json!({"tokenUsage": {
            "total": {"inputTokens": 240, "cachedInputTokens": 80, "outputTokens": 34},
            "last": {
                "inputTokens": 120, "cachedInputTokens": 40, "cacheWriteInputTokens": 5,
                "outputTokens": 17, "reasoningOutputTokens": 3
            },
            "modelContextWindow": 272000
        }}),
    );
    assert_eq!(
        usage,
        vec![Out::Usage(Usage {
            input: 120,
            cached_input: 40,
            cache_write_input: 5,
            output: 17,
            reasoning_output: 3,
            context_window: 272000,
        })]
    );
    let started = map_notification(
        "thread/started",
        &json!({"thread": {"id": "t1", "model": "gpt-6.3-astra"}}),
    );
    assert_eq!(
        started,
        vec![Out::Thread {
            id: "t1".into(),
            model: Some("gpt-6.3-astra".into()),
        }]
    );
    let done = map_notification(
        "turn/completed",
        &json!({"turn": {"id": "t1", "status": "completed", "error": null, "durationMs": 2195}}),
    );
    assert_eq!(
        done,
        vec![Out::Finished(Finish {
            status: "completed".into(),
            error: String::new(),
            usage: None,
            duration_ms: 2195,
        })]
    );
    let failed = map_notification(
        "turn/completed",
        &json!({"turn": {"status": "failed", "error": {"message": "boom"}, "durationMs": 10}}),
    );
    match failed.as_slice() {
        [Out::Finished(f)] => {
            assert!(!f.completed());
            assert_eq!(f.error, "boom");
        }
        other => panic!("a failed turn: {other:?}"),
    }
}

#[test]
fn warnings_and_unknown_notifications_are_read_as_they_are() {
    assert_eq!(
        map_notification("warning", &json!({"message": "a warning"})),
        vec![Out::Warn("a warning".into())]
    );
    assert_eq!(
        map_notification("error", &json!({"error": {"message": "bad"}})),
        vec![Out::Warn("bad".into())]
    );
    // An `error` item is a warning too, never a row.
    assert_eq!(
        map_notification(
            "item/completed",
            &json!({"item": {"type": "error", "message": "context compaction"}})
        ),
        vec![Out::Warn("context compaction".into())]
    );
    // The protocol grows: a method this build has not met is nothing, not an error.
    assert!(map_notification("thread/whateverNewHappened", &json!({})).is_empty());
}

#[test]
fn a_command_item_is_a_call_and_its_result_paired_by_the_item_id() {
    let rows = item_rows(&json!({
        "type": "commandExecution", "id": "cmd1", "command": "ls -la",
        "status": "completed", "exitCode": 0, "aggregatedOutput": "total 0\n"
    }));
    assert_eq!(rows.len(), 2);
    let TranscriptItem::Assistant { tool_calls, .. } = &rows[0] else {
        panic!("a call row: {:?}", rows[0])
    };
    assert_eq!(tool_calls.len(), 1);
    assert_eq!(tool_calls[0].name, "shell");
    assert_eq!(tool_calls[0].id, "cmd1");
    assert!(
        tool_calls[0].arguments.contains("ls -la"),
        "{:?}",
        tool_calls[0]
    );
    let TranscriptItem::ToolResult {
        call_id,
        payload,
        outcome,
        ..
    } = &rows[1]
    else {
        panic!("a result row: {:?}", rows[1])
    };
    assert_eq!(call_id, "cmd1");
    assert_eq!(payload, "total 0\n");
    assert_eq!(*outcome, letibot_transcript::ToolOutcome::Ok);
}

#[test]
fn a_command_outcome_reads_the_status_and_the_decline() {
    use letibot_transcript::ToolOutcome;
    let failed = item_rows(&json!({
        "type": "commandExecution", "id": "c", "command": "false",
        "status": "failed", "exitCode": 1, "aggregatedOutput": ""
    }));
    let TranscriptItem::ToolResult { outcome, .. } = &failed[1] else {
        panic!("a result row")
    };
    assert!(matches!(outcome, ToolOutcome::Failed { reason } if reason == "exit code 1"));
    let declined = item_rows(&json!({
        "type": "commandExecution", "id": "c2", "command": "rm -rf /",
        "status": "declined", "aggregatedOutput": ""
    }));
    let TranscriptItem::ToolResult { outcome, .. } = &declined[1] else {
        panic!("a result row")
    };
    assert!(matches!(outcome, ToolOutcome::Denied { req_id } if req_id == "c2"));
}

#[test]
fn an_mcp_item_names_its_server_and_joins_its_result_text() {
    let rows = item_rows(&json!({
        "type": "mcpToolCall", "id": "m1", "server": "leticode", "tool": "room_dm",
        "arguments": {"to": "bob", "text": "hi"}, "status": "completed",
        "result": {"content": [{"type": "text", "text": "said "}, {"type": "text", "text": "hi"}]}
    }));
    let TranscriptItem::Assistant { tool_calls, .. } = &rows[0] else {
        panic!("a call row")
    };
    assert_eq!(tool_calls[0].name, "mcp__leticode__room_dm");
    // `arguments` is the JSON text; the parsed object goes back the way it came.
    assert!(
        tool_calls[0].arguments.contains("\"to\""),
        "{:?}",
        tool_calls[0]
    );
    let TranscriptItem::ToolResult {
        payload, outcome, ..
    } = &rows[1]
    else {
        panic!("a result row")
    };
    assert_eq!(payload, "said hi");
    assert_eq!(*outcome, letibot_transcript::ToolOutcome::Ok);
}

#[test]
fn a_reasoning_item_is_a_thought_and_an_echoed_user_message_is_nothing() {
    let rows = item_rows(&json!({
        "type": "reasoning", "id": "r1",
        "summary": ["weighed the two options"], "content": ["  ", "chose the shorter one"]
    }));
    assert_eq!(
        rows,
        vec![TranscriptItem::Reasoning {
            text: "weighed the two options\nchose the shorter one".into(),
            field: letibot_transcript::ReasoningField::ReasoningContent,
            truncated: false,
        }]
    );
    // Codex echoes the user's words back as an item; the row is already letibot's own.
    assert!(item_rows(&json!({"type": "userMessage", "id": "u1", "text": "hello"})).is_empty());
}

// ---------------------------------------------------------------------------
// The choice word, the launch, the input, the pictures
// ---------------------------------------------------------------------------

#[test]
fn a_choice_round_trips_through_its_word_and_names_only_codex() {
    let c =
        Choice::parse("codex/gpt-5.3-codex#019C1F5E-0000-7000-8000-000000000F4C").expect("a word");
    assert_eq!(c.model.as_deref(), Some("gpt-5.3-codex"));
    assert_eq!(
        c.thread.as_deref(),
        Some("019c1f5e-0000-7000-8000-000000000f4c"),
        "the thread id is stored lower-case, as Codex names it"
    );
    assert_eq!(c.word(), "codex/gpt-5.3-codex");
    assert_eq!(
        c.name(),
        "codex/gpt-5.3-codex#019c1f5e-0000-7000-8000-000000000f4c"
    );
    assert_eq!(c.shown(), "Codex · gpt-5.3-codex");
    let bare = Choice::parse("codex").expect("the engine word alone");
    assert_eq!(
        (bare.model.as_deref(), bare.thread.as_deref()),
        (None, None)
    );
    assert_eq!(bare.name(), "codex");
    assert_eq!(bare.shown(), "Codex");
    // A thread id must have the shape of one; a word that is not Codex's is nothing.
    assert!(Choice::parse("codex#not a thread").is_none());
    assert!(!Choice::names("claude/opus"));
    assert!(!Choice::names("deepseek/deepseek-v4.1"));
    assert!(Choice::names(
        "codex/gpt-5.3-codex#019c1f5e-0000-7000-8000-000000000f4c"
    ));
}

#[test]
fn the_launch_names_the_stdio_transport_and_the_thread_runs_at_its_sandbox() {
    let launch = Launch {
        codex_home: PathBuf::from("/fixture/codex-home"),
        model: Some("gpt-5.3-codex".into()),
        sandbox: DEFAULT_SANDBOX.into(),
        approval_policy: DEFAULT_APPROVAL.into(),
        config: vec![("mcp_servers.leticode.command".into(), json!("letibot-mcp"))],
        resume_thread: None,
        session: "s-one".into(),
        extra: vec![],
    };
    assert_eq!(launch.args(), ["app-server", "--listen", "stdio://"]);
    let params = launch.thread_params(Path::new("/fixture/work"));
    assert_eq!(params["cwd"], "/fixture/work");
    assert_eq!(params["sandbox"], "read-only");
    assert_eq!(params["approvalPolicy"], "on-request");
    assert_eq!(params["model"], "gpt-5.3-codex");
    assert_eq!(
        params["config"]["mcp_servers.leticode.command"],
        "letibot-mcp"
    );
}

#[test]
fn the_thread_carries_the_context_window_and_its_auto_compact_limit() {
    let launch = |window: u64| Launch {
        codex_home: PathBuf::from("/fixture/codex-home"),
        model: None,
        sandbox: DEFAULT_SANDBOX.into(),
        approval_policy: DEFAULT_APPROVAL.into(),
        config: context_window_config(window),
        resume_thread: None,
        session: "s-one".into(),
        extra: vec![],
    };
    let on = launch(DEFAULT_CONTEXT_WINDOW);
    let params = on.thread_params(Path::new("/fixture/work"));
    assert_eq!(params["config"]["model_context_window"], 560_000);
    assert_eq!(params["config"]["model_auto_compact_token_limit"], 504_000);
    let resumed = on.resume_params("thread-1", Path::new("/fixture/work"));
    assert_eq!(resumed["config"]["model_context_window"], 560_000);
    assert_eq!(resumed["config"]["model_auto_compact_token_limit"], 504_000);
    // A configured 0 keeps Codex's own: neither key is sent on start or resume.
    let off = launch(0);
    let params = off.thread_params(Path::new("/fixture/work"));
    assert!(params["config"].get("model_context_window").is_none());
    assert!(
        params["config"]
            .get("model_auto_compact_token_limit")
            .is_none()
    );
    let resumed = off.resume_params("thread-1", Path::new("/fixture/work"));
    assert!(resumed["config"].get("model_context_window").is_none());
    assert!(
        resumed["config"]
            .get("model_auto_compact_token_limit")
            .is_none()
    );
}

#[test]
fn the_thread_turns_codex_off_login_shells() {
    let launch = Launch {
        codex_home: PathBuf::from("/fixture/codex-home"),
        model: None,
        sandbox: DEFAULT_SANDBOX.into(),
        approval_policy: DEFAULT_APPROVAL.into(),
        config: login_shell_config(),
        resume_thread: None,
        session: "s-one".into(),
        extra: vec![],
    };
    let params = launch.thread_params(Path::new("/fixture/work"));
    assert_eq!(params["config"]["allow_login_shell"], false);
    let resumed = launch.resume_params("thread-1", Path::new("/fixture/work"));
    assert_eq!(resumed["config"]["allow_login_shell"], false);
}

#[test]
fn a_worktrees_git_common_dir_is_writable_too() {
    // A linked worktree's `.git` is a file; objects and refs live in the repository's common
    // dir, so `git commit` inside workspace-write needs that dir writable as well.
    let dir = scratch("gitmeta");
    let main = dir.join("main");
    let gitdir = main.join(".git/worktrees/wt");
    std::fs::create_dir_all(&gitdir).expect("gitdir");
    std::fs::write(gitdir.join("commondir"), "../..\n").expect("commondir");
    let wt = dir.join("wt");
    std::fs::create_dir_all(&wt).expect("wt");
    std::fs::write(wt.join(".git"), format!("gitdir: {}\n", gitdir.display())).expect(".git");
    let (_, config) = sandbox_policy(Some(&wt), Some(&dir.join("scratch")));
    let roots = config[0].1.as_array().expect("roots");
    let common = main.join(".git");
    let expected = common.display().to_string();
    assert!(
        roots.iter().any(|r| r.as_str() == Some(expected.as_str())),
        "the common git dir is a writable root: {roots:?}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_worktree_sandbox_is_workspace_write_scoped_to_the_tree_and_its_scratch() {
    let (sandbox, config) = sandbox_policy(
        Some(Path::new("/wt/package")),
        Some(Path::new("/scratch/session")),
    );
    assert_eq!(sandbox, WORKSPACE_WRITE);
    assert_eq!(
        config,
        vec![(
            "sandbox_workspace_write.writable_roots".into(),
            json!(["/wt/package", "/scratch/session"])
        )]
    );
    let launch = Launch {
        codex_home: PathBuf::from("/fixture/codex-home"),
        model: None,
        sandbox,
        approval_policy: DEFAULT_APPROVAL.into(),
        config,
        resume_thread: None,
        session: "s-one".into(),
        extra: vec![],
    };
    let params = launch.thread_params(Path::new("/wt/package"));
    assert_eq!(params["sandbox"], "workspace-write");
    assert_eq!(
        params["config"]["sandbox_workspace_write.writable_roots"],
        json!(["/wt/package", "/scratch/session"])
    );
    // A resumed thread keeps the boundary it was started under.
    let resumed = launch.resume_params(
        "019c1f5e-0000-7000-8000-000000000f4c",
        Path::new("/wt/package"),
    );
    assert_eq!(resumed["threadId"], "019c1f5e-0000-7000-8000-000000000f4c");
    assert_eq!(resumed["sandbox"], "workspace-write");
    assert_eq!(resumed["config"], params["config"]);
    // No worktree: read-only, and no writable roots at all.
    let (sandbox, config) = sandbox_policy(None, Some(Path::new("/scratch/session")));
    assert_eq!(sandbox, DEFAULT_SANDBOX);
    assert!(config.is_empty());
}

#[test]
fn codex_approvals_map_to_the_gate_and_keep_their_wire_shape() {
    assert_eq!(
        approval_kind("execCommandApproval"),
        Some(ApprovalKind::Command)
    );
    assert_eq!(
        approval_kind("item/commandExecution/requestApproval"),
        Some(ApprovalKind::Command)
    );
    assert_eq!(
        approval_kind("applyPatchApproval"),
        Some(ApprovalKind::Patch)
    );
    assert_eq!(
        approval_kind("item/fileChange/requestApproval"),
        Some(ApprovalKind::Patch)
    );
    assert_eq!(approval_kind("tool/requestUserInput"), None);
    // v1 names an argv, v2 a command line; both become the gate's `command`.
    let argv = approval_command(&json!({"command": ["echo", "hi"]})).expect("argv");
    assert!(argv.contains("echo") && argv.contains("hi"), "{argv}");
    assert_eq!(
        approval_command(&json!({"command": "echo hi"})).as_deref(),
        Some("echo hi")
    );
    // The first path is the one asking outside the workspace, so the gate judges that reach.
    let paths = approval_paths(
        &json!({"fileChanges": {"/wt/a": {}, "/etc/x": {}}}),
        Path::new("/wt"),
        &["/etc/y".to_string()],
    );
    assert_eq!(
        paths.first().map(String::as_str),
        Some("/etc/x"),
        "{paths:?}"
    );
    assert!(paths.iter().any(|p| p == "/etc/y"), "{paths:?}");
    // A v2 fileChange item's paths are kept before the request that asks about them.
    let (id, known) = file_change_paths(
        "item/started",
        &json!({"item": {"type": "fileChange", "id": "fc-1", "changes": [{"path": "/wt/a"}]}}),
    )
    .expect("the item's paths");
    assert_eq!(id, "fc-1");
    assert_eq!(known, vec!["/wt/a".to_string()]);
    assert_eq!(
        approval_call_id(&json!({"itemId": "i-1", "callId": "c-1"})),
        "i-1"
    );
    let accept = approval_response_line(&json!(0), "execCommandApproval", &Ok(()));
    let v: Value = serde_json::from_str(&accept).expect("json");
    assert_eq!(v["result"]["decision"], "approved");
    let deny = approval_response_line(&json!(1), "applyPatchApproval", &Err("REASON".into()));
    let v: Value = serde_json::from_str(&deny).expect("json");
    assert_eq!(v["result"]["decision"]["denied"]["rejection"], "REASON");
    let accept =
        approval_response_line(&json!(2), "item/commandExecution/requestApproval", &Ok(()));
    let v: Value = serde_json::from_str(&accept).expect("json");
    assert_eq!(v["result"]["decision"], "accept");
    let deny = approval_response_line(
        &json!(3),
        "item/fileChange/requestApproval",
        &Err("WHY".into()),
    );
    let v: Value = serde_json::from_str(&deny).expect("json");
    assert_eq!(v["result"]["decision"], "decline");
    assert_eq!(v["result"]["reason"], "WHY");
    // 0.180's own auto-reviewer is not the gate: approval requests are routed to letibot.
    let launch = Launch {
        codex_home: PathBuf::from("/fixture/codex-home"),
        model: None,
        sandbox: DEFAULT_SANDBOX.into(),
        approval_policy: DEFAULT_APPROVAL.into(),
        config: vec![],
        resume_thread: None,
        session: "s-one".into(),
        extra: vec![],
    };
    assert_eq!(
        launch.thread_params(Path::new("/x"))["approvalsReviewer"],
        "user"
    );
    // An MCP tool approval elicitation routes to the gate too.
    let mcp = json!({
        "serverName": "leticode",
        "_meta": {
            "codex_approval_kind": "mcp_tool_call",
            "tool_name": "room_dm",
            "tool_params": {"to": "cc@letibot", "text": "up"}
        }
    });
    let (server, tool, args) = mcp_tool_approval(&mcp).expect("an MCP tool approval");
    assert_eq!((server.as_str(), tool.as_str()), ("leticode", "room_dm"));
    assert_eq!(args["to"], "cc@letibot");
    assert!(
        mcp_tool_approval(
            &json!({"serverName": "x", "_meta": {"codex_approval_kind": "tool_suggestion"}})
        )
        .is_none()
    );
    let accept = mcp_elicitation_response_line(&json!(4), &Ok(()));
    let v: Value = serde_json::from_str(&accept).expect("json");
    assert_eq!(v["result"]["action"], "accept");
    let deny = mcp_elicitation_response_line(&json!(5), &Err("MCP-WHY".into()));
    let v: Value = serde_json::from_str(&deny).expect("json");
    assert_eq!(v["result"]["action"], "decline");
    assert_eq!(v["result"]["_meta"]["reason"], "MCP-WHY");
}

#[test]
fn the_turn_input_is_one_text_block_per_context_block_then_the_words() {
    let blocks = turn_input(&["a note from the daemon".into(), "  ".into()], "the words");
    assert_eq!(blocks.len(), 2);
    assert_eq!(blocks[0]["text"], "a note from the daemon");
    assert_eq!(blocks[1]["text"], "the words");
    assert_eq!(blocks[1]["text_elements"], json!([]));
    // Words alone still send one block; nothing at all still sends one empty block rather
    // than a turn Codex cannot read.
    let one = turn_input(&[], "only words");
    assert_eq!(one.len(), 1);
    let none = turn_input(&[], "");
    assert_eq!(none.len(), 1);
    assert_eq!(none[0]["text"], "");
}

#[test]
fn every_picture_left_out_is_said() {
    let parts = [
        UserPart::Text {
            text: "look".into(),
        },
        UserPart::Image {
            media_type: "image/png".into(),
            data_ref: "AA".into(),
        },
        UserPart::Image {
            media_type: "image/png".into(),
            data_ref: "BB".into(),
        },
    ];
    let refused = refused_pictures(parts.iter());
    assert_eq!(refused.len(), 2);
    assert!(refused[0].contains("picture 1"), "{refused:?}");
    assert!(refused[1].contains("picture 2"), "{refused:?}");
    assert!(refused_pictures([].iter()).is_empty());
}

#[test]
fn a_child_inherits_everything_but_the_billing_variables() {
    let env = child_env([
        ("PATH".into(), "/usr/bin".into()),
        ("HOME".into(), "/fixture/home".into()),
        ("OPENAI_API_KEY".into(), "sk-must-not-pass".into()),
        ("CODEX_API_KEY".into(), "must-not-pass".into()),
        ("OPENAI_BASE_URL".into(), "http://elsewhere".into()),
        ("OPENAI_ORG_ID".into(), "org-else".into()),
    ]);
    // The map is keyed on OsString, which does not borrow as str; compare lossily.
    let keys: Vec<String> = env
        .keys()
        .map(|k| k.to_string_lossy().into_owned())
        .collect();
    assert!(keys.iter().any(|k| k == "PATH"));
    assert!(keys.iter().any(|k| k == "HOME"));
    for want in BILLING_ENV {
        assert!(
            !keys.iter().any(|k| k == want),
            "{want} must not reach Codex"
        );
    }
}

// ---------------------------------------------------------------------------
// The session's MCP servers as `thread/start` config
// ---------------------------------------------------------------------------

fn a_spec(name: &str, transport: letibot_mcp_client::Transport) -> letibot_mcp_client::ServerSpec {
    letibot_mcp_client::ServerSpec {
        name: name.into(),
        transport,
        timeout: std::time::Duration::from_secs(30),
    }
}

#[test]
fn the_thread_config_names_the_bridge_and_every_server_the_session_has() {
    let (keys, left_out) = mcp_thread_config(
        "s-1",
        &[
            a_spec(
                "db",
                letibot_mcp_client::Transport::Stdio {
                    command: "db-mcp".into(),
                    args: vec!["--listen".into()],
                    env: [("TOKEN".into(), "t1".into())].into_iter().collect(),
                    cwd: Some("/ws".into()),
                },
            ),
            a_spec(
                "api",
                letibot_mcp_client::Transport::Http {
                    url: "http://h:1/mcp".into(),
                    headers: [("AUTH".into(), "a1".into())].into_iter().collect(),
                    ca_file: None,
                    connect_timeout: std::time::Duration::from_secs(2),
                },
            ),
            a_spec(
                "pinned",
                letibot_mcp_client::Transport::Http {
                    url: "https://p:1/mcp".into(),
                    headers: Default::default(),
                    ca_file: Some("/pin.pem".into()),
                    connect_timeout: std::time::Duration::from_secs(2),
                },
            ),
            a_spec(
                "dotted.name",
                letibot_mcp_client::Transport::Stdio {
                    command: "x".into(),
                    args: vec![],
                    env: Default::default(),
                    cwd: None,
                },
            ),
        ],
    );
    // The bridge leads, and it speaks as this session's seat: that is what lets the rooms
    // see letibot rather than an anonymous client.
    assert_eq!(keys[0].0, "mcp_servers.leticode.command");
    assert_eq!(keys[0].1, json!("letibot-mcp"));
    assert!(
        keys.contains(&(
            "mcp_servers.leticode.env.LETIBOT_ROOM_SESSION".into(),
            json!("s-1")
        )),
        "{keys:?}"
    );
    // A stdio server: command, args, env and cwd as dotted keys, and the spec's
    // per-call timeout under Codex's own name.
    assert!(keys.contains(&("mcp_servers.db.command".into(), json!("db-mcp"))));
    assert!(keys.contains(&("mcp_servers.db.args".into(), json!(["--listen"]))));
    assert!(keys.contains(&("mcp_servers.db.env.TOKEN".into(), json!("t1"))));
    assert!(keys.contains(&("mcp_servers.db.cwd".into(), json!("/ws"))));
    assert!(keys.contains(&("mcp_servers.db.tool_timeout_sec".into(), json!(30))));
    // An http server: the url and its headers, in Codex's names.
    assert!(keys.contains(&("mcp_servers.api.url".into(), json!("http://h:1/mcp"))));
    assert!(keys.contains(&("mcp_servers.api.http_headers.AUTH".into(), json!("a1"))));
    // Left out: a pin Codex has no setting for, and a name its key shape cannot hold.
    assert_eq!(left_out.len(), 2, "{left_out:?}");
    assert!(
        left_out[0].contains("pinned") && left_out[0].contains("ca_file"),
        "{left_out:?}"
    );
    assert!(left_out[1].contains("dotted.name"), "{left_out:?}");
}

#[test]
fn a_leticode_of_the_sessions_own_replaces_the_bridge() {
    let (keys, left_out) = mcp_thread_config(
        "s-1",
        &[a_spec(
            "leticode",
            letibot_mcp_client::Transport::Stdio {
                command: "mine".into(),
                args: vec![],
                env: Default::default(),
                cwd: None,
            },
        )],
    );
    assert!(keys.contains(&("mcp_servers.leticode.command".into(), json!("mine"))));
    assert!(
        !keys
            .iter()
            .any(|(k, _)| k.ends_with("env.LETIBOT_ROOM_SESSION")),
        "{keys:?}"
    );
    assert!(
        left_out.iter().any(|w| w.contains("bridge")),
        "{left_out:?}"
    );
}

// ---------------------------------------------------------------------------
// The process, against the fixture's fake
// ---------------------------------------------------------------------------

#[test]
fn the_fake_answers_the_handshake_a_thread_and_a_turn() {
    let dir = scratch("handshake");
    let program = fake_in(&dir);
    let home = dir.join("codex-home");
    let launch = Launch {
        codex_home: home.clone(),
        model: None,
        sandbox: DEFAULT_SANDBOX.into(),
        approval_policy: DEFAULT_APPROVAL.into(),
        config: vec![],
        resume_thread: None,
        session: "s-fake".into(),
        extra: vec![],
    };
    // `Proc::start` fails before it forks, so the guard for a file this thread has just written
    // can retry it: a busy answer starts nothing twice.
    let mut proc = letibot_tools::testing::start_exec(|| {
        Proc::start(
            &program,
            &dir,
            &launch,
            [
                ("PATH".into(), std::env::var_os("PATH").unwrap_or_default()),
                ("HOME".into(), dir.join("home").into_os_string()),
                // The daemon's own key, if it has one, must not ride into the child.
                ("OPENAI_API_KEY".into(), "sk-must-not-pass".into()),
            ],
        )
    })
    .expect("the fake starts");
    let init = proc
        .request("initialize", json!({"clientInfo": {"name": "letibot"}}))
        .expect("a request line");
    match recv(&proc) {
        In::Response { id, result, error } => {
            assert_eq!(id, init);
            assert_eq!(error, None);
            assert_eq!(result["codexHome"], home.display().to_string());
        }
        other => panic!("the handshake answers: {other:?}"),
    }
    let started = proc
        .request("thread/start", launch.thread_params(&dir))
        .expect("a request line");
    let mut thread = None;
    let mut model = None;
    // The real server says `thread/started` before the answer; the fake does too, so read
    // until the answer itself.
    while thread.is_none() {
        match recv(&proc) {
            In::Notification { method, params } => {
                if method == "thread/started" {
                    assert_eq!(thread_id_of(&params).as_deref(), Some(FAKE_THREAD));
                    model = thread_model_of(&params);
                }
            }
            In::Response { id, result, .. } if id == started => {
                thread = thread_id_of(&result);
                assert_eq!(thread_model_of(&result).as_deref(), Some(FAKE_MODEL));
            }
            other => panic!("nothing else speaks here: {other:?}"),
        }
    }
    assert_eq!(
        model.as_deref(),
        Some(FAKE_MODEL),
        "the thread's model is named"
    );
    let turn = proc
        .request(
            "turn/start",
            json!({"threadId": thread.expect("a thread"), "input": turn_input(&[], "say hi")}),
        )
        .expect("a request line");
    let mut got_delta = false;
    let mut rows = Vec::new();
    let mut finish = None;
    while finish.is_none() {
        match recv(&proc) {
            In::Response { id, .. } if id == turn => {}
            In::Notification { method, params } => {
                for out in map_notification(&method, &params) {
                    match out {
                        Out::Delta(_) => got_delta = true,
                        Out::Row(item) => rows.push(item),
                        Out::Finished(f) => finish = Some(f),
                        _ => {}
                    }
                }
            }
            other => panic!("a turn's lines only: {other:?}"),
        }
    }
    let finish = finish.expect("the fake's turn completes");
    assert!(finish.completed(), "{finish:?}");
    assert!(got_delta, "the answer streams before it completes");
    assert!(
        rows.iter().any(
            |r| matches!(r, TranscriptItem::Assistant { text, .. } if text == "FAKE-CODEX-ANSWER")
        ),
        "{rows:?}"
    );
    // The home it ran on, the argv it ran with, and the billing key it did not.
    let env = std::fs::read_to_string(dir.join("env")).expect("the fake logged its env");
    assert!(
        env.contains(&format!("CODEX_HOME={}", home.display())),
        "{env}"
    );
    assert!(env.contains("OPENAI_API_KEY=unset"), "{env}");
    let argv = std::fs::read_to_string(dir.join("argv")).expect("the fake logged its argv");
    assert_eq!(argv.trim(), "app-server --listen stdio://");
    drop(proc);
    let _ = std::fs::remove_dir_all(&dir);
}

/// The thread id the fixture's fake names for every thread it starts.
const FAKE_THREAD: &str = "019c1f5e-0000-7000-8000-000000000f4c";
/// The model the fixture's fake names for every thread it starts.
const FAKE_MODEL: &str = "gpt-6.3-astra";

#[test]
fn a_server_request_is_answered_under_the_id_it_came_with_and_the_turn_goes_on() {
    let dir = scratch("ask");
    let program = fake_in(&dir);
    let launch = Launch {
        codex_home: dir.join("codex-home"),
        model: None,
        sandbox: DEFAULT_SANDBOX.into(),
        approval_policy: DEFAULT_APPROVAL.into(),
        config: vec![],
        resume_thread: None,
        session: "s-ask".into(),
        extra: vec![],
    };
    let mut proc = letibot_tools::testing::start_exec(|| Proc::start(&program, &dir, &launch, []))
        .expect("the fake starts");
    let init = proc.request("initialize", json!({})).expect("init");
    assert!(matches!(recv(&proc), In::Response { id, .. } if id == init));
    let started = proc.request("thread/start", json!({})).expect("start");
    while !matches!(recv(&proc), In::Response { id, .. } if id == started) {}
    let turn = proc
        .request(
            "turn/start",
            json!({"threadId": "t", "input": turn_input(&[], "FAKE-CODEX-ASK")}),
        )
        .expect("turn");
    let mut declined = false;
    loop {
        match recv(&proc) {
            In::Request { id, method, .. } => {
                assert_eq!(method, "execCommandApproval");
                // Decline it the way a host with no cards must: an error under its id.
                proc.write(&error_line(&id, "no cards yet"))
                    .expect("the answer goes back");
                declined = true;
            }
            In::Notification { method, params } => {
                if let Some(Out::Finished(f)) =
                    map_notification(&method, &params).into_iter().next()
                {
                    assert!(f.completed(), "the turn goes on after the decline: {f:?}");
                    break;
                }
            }
            In::Response { id, .. } if id == turn => {}
            other => panic!("a turn's lines only: {other:?}"),
        }
    }
    assert!(declined, "the fake asked");
    drop(proc);
    let _ = std::fs::remove_dir_all(&dir);
}
