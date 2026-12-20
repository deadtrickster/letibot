//! R631: `letibot-mcp head-api` - LibreChat as a head of a letibot session.
//!
//! A real daemon in this process over a scripted fake provider; the head-api server in another
//! thread on loopback. What is asserted: auth, `/v1/models` exposes only `/remote-control on`
//! sessions, one completion sends only the last user message and streams text, reasoning and
//! compact tool lines in order then `[DONE]`, a disconnect leaves the turn running, `/stop`
//! interrupts, a card streams its numbered options and the next message answers it (both a
//! choice and the `Reply…` free row), `allow_always` is shown but not answerable from the API,
//! and `/remote-control` survives a daemon restart.

#[path = "support/world_scripted.rs"]
mod world;

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use letibot_bridge::head_api;
use letibot_sessionlog::protocol::{Caps, ServerFrame};
use letibot_tokencore::store::Store;
use serde_json::{Value, json};
use world::{Gate, Script, World};

/// Env is process-global; the tests in this file run one at a time.
static ENV: Mutex<()> = Mutex::new(());

fn lock_env() -> std::sync::MutexGuard<'static, ()> {
    ENV.lock().unwrap_or_else(|e| e.into_inner())
}

const HOST: &str = "testbox";
const TOKEN_A: &str = "tok-alice-not-a-real-one";
const TOKEN_B: &str = "tok-phone-not-a-real-one";

fn start_server(world: &World) -> SocketAddr {
    let path = world.dir.path().join("tokens");
    std::fs::write(&path, format!("alice {TOKEN_A}\nphone {TOKEN_B}\n")).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    }
    let tokens = head_api::read_tokens(&path).expect("two tokens");
    let server = Arc::new(head_api::Server::new(
        tokens,
        world.store_path.clone(),
        world.rundir.clone(),
        HOST.into(),
    ));
    let listener = TcpListener::bind("127.0.0.1:0").expect("a loopback port");
    let addr = listener.local_addr().unwrap();
    std::thread::spawn(move || head_api::serve(listener, server));
    addr
}

fn expose(world: &World) {
    // The daemon opens the session on its worker thread a moment after the socket binds.
    let deadline = std::time::Instant::now() + Duration::from_secs(20);
    loop {
        if Store::open(&world.store_path)
            .ok()
            .and_then(|s| s.session(&world.session).ok().flatten())
            .is_some()
        {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "the daemon never wrote the session row to its store"
        );
        std::thread::sleep(Duration::from_millis(25));
    }
    Store::open(&world.store_path)
        .expect("the store")
        .set_remote_control(&world.session, true)
        .expect("expose the session");
}

fn model_id(world: &World) -> String {
    format!(
        "{}@{HOST}",
        letibot_sessionlog::registry::short_id(&world.session)
    )
}

fn request(
    addr: SocketAddr,
    method: &str,
    path: &str,
    token: Option<&str>,
    body: Option<&str>,
) -> TcpStream {
    let mut s = TcpStream::connect(addr).expect("connect");
    s.set_read_timeout(Some(Duration::from_secs(60))).unwrap();
    let mut head = format!("{method} {path} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n");
    if let Some(t) = token {
        head.push_str(&format!("Authorization: Bearer {t}\r\n"));
    }
    if let Some(b) = body {
        head.push_str("Content-Type: application/json\r\n");
        head.push_str(&format!("Content-Length: {}\r\n", b.len()));
    }
    head.push_str("\r\n");
    s.write_all(head.as_bytes()).expect("write head");
    if let Some(b) = body {
        s.write_all(b.as_bytes()).expect("write body");
    }
    s.flush().expect("flush");
    s
}

fn read_all(mut s: TcpStream) -> (u16, String) {
    let mut raw = Vec::new();
    s.read_to_end(&mut raw).expect("read answer");
    let text = String::from_utf8(raw).expect("utf-8");
    let (head, body) = text.split_once("\r\n\r\n").unwrap_or(("", &text));
    let status = head
        .split_whitespace()
        .nth(1)
        .and_then(|c| c.parse().ok())
        .unwrap_or(0);
    (status, body.to_string())
}

fn call(
    addr: SocketAddr,
    method: &str,
    path: &str,
    token: Option<&str>,
    body: Option<&str>,
) -> (u16, String) {
    read_all(request(addr, method, path, token, body))
}

fn read_until(s: &mut TcpStream, needle: &str) -> String {
    let mut acc = String::new();
    let mut buf = [0u8; 4096];
    loop {
        match s.read(&mut buf) {
            Ok(0) | Err(_) => return acc,
            Ok(n) => acc.push_str(&String::from_utf8_lossy(&buf[..n])),
        }
        if acc.contains(needle) {
            return acc;
        }
    }
}

fn sse_chunks(body: &str) -> Vec<Value> {
    body.lines()
        .filter_map(|l| l.strip_prefix("data: "))
        .filter(|l| *l != "[DONE]")
        .map(|l| serde_json::from_str(l).unwrap_or_else(|e| panic!("{e}: {l}")))
        .collect()
}

fn delta_field(chunk: &Value, field: &str) -> Option<String> {
    chunk["choices"][0]["delta"][field]
        .as_str()
        .map(str::to_string)
}

fn streamed_content(chunks: &[Value]) -> String {
    chunks
        .iter()
        .filter_map(|c| delta_field(c, "content"))
        .collect()
}

fn streamed_reasoning(chunks: &[Value]) -> String {
    chunks
        .iter()
        .filter_map(|c| delta_field(c, "reasoning_content"))
        .collect()
}

/// The JSON body of the first fenced `letibot-<tag>` block in a message.
fn fence_json(body: &str, tag: &str) -> Option<Value> {
    let open = format!("```letibot-{tag}");
    let mut lines = body.lines();
    while let Some(line) = lines.next() {
        if line.trim() != open {
            continue;
        }
        let mut json = String::new();
        for inner in lines.by_ref() {
            if inner.trim() == "```" {
                return serde_json::from_str(&json).ok();
            }
            json.push_str(inner);
            json.push('\n');
        }
        return None;
    }
    None
}

fn chat(addr: SocketAddr, model: &str, text: &str) -> (u16, String) {
    let body = json!({
        "model": model,
        "stream": true,
        "messages": [{ "role": "user", "content": text }],
    })
    .to_string();
    call(addr, "POST", PATH_CHAT, Some(TOKEN_A), Some(&body))
}

const PATH_CHAT: &str = "/v1/chat/completions";

fn option_number_for(block: &str, needle: &str) -> Option<usize> {
    block.lines().find_map(|line| {
        if !line.contains(needle) {
            return None;
        }
        line.trim()
            .split_once('.')
            .and_then(|(n, _)| n.trim().parse::<usize>().ok())
    })
}

#[test]
fn wrong_or_missing_token_is_401() {
    let _env = lock_env();
    let dir = std::env::temp_dir().join(format!("head-api-auth-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("tokens");
    std::fs::write(&path, format!("alice {TOKEN_A}\n")).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    }
    let tokens = head_api::read_tokens(&path).unwrap();
    let server = Arc::new(head_api::Server::new(
        tokens,
        dir.join("no-store"),
        dir.join("no-run"),
        HOST.into(),
    ));
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    std::thread::spawn(move || head_api::serve(listener, server));

    let (status, body) = call(addr, "GET", "/v1/models", None, None);
    assert_eq!(status, 401, "{body}");
    let (status, _) = call(addr, "GET", "/v1/models", Some("wrong-token"), None);
    assert_eq!(status, 401);
    let (status, _) = call(
        addr,
        "POST",
        PATH_CHAT,
        Some("wrong-token"),
        Some(r#"{"model":"x","messages":[]}"#),
    );
    assert_eq!(status, 401);
    let (status, body) = call(addr, "GET", "/v1/models", Some(TOKEN_A), None);
    assert_eq!(status, 200, "{body}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn models_lists_only_the_sessions_with_remote_control_on() {
    let _env = lock_env();
    let world = World::start("models", vec![Script::Text("ok".into())]);
    let addr = start_server(&world);
    let expected = model_id(&world);

    let (status, body) = call(addr, "GET", "/v1/models", Some(TOKEN_A), None);
    assert_eq!(status, 200, "{body}");
    let v: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(v["data"].as_array().unwrap().len(), 0, "{body}");

    expose(&world);
    let (status, body) = call(addr, "GET", "/v1/models", Some(TOKEN_B), None);
    assert_eq!(status, 200, "{body}");
    let v: Value = serde_json::from_str(&body).unwrap();
    let data = v["data"].as_array().unwrap();
    assert_eq!(data.len(), 1, "{body}");
    assert_eq!(data[0]["id"], expected, "{body}");
    assert_eq!(data[0]["object"], "model");
    assert_eq!(data[0]["session_id"], world.session, "{body}");
}

#[test]
fn a_non_streaming_completion_answers_one_json() {
    let _env = lock_env();
    let world = World::start("oneshot", vec![Script::Text("one-shot-marker".into())]);
    expose(&world);
    let addr = start_server(&world);
    let model = model_id(&world);
    let body = json!({
        "model": model,
        "stream": false,
        "messages": [{"role": "user", "content": "say hi"}],
    })
    .to_string();
    let (status, body) = call(addr, "POST", PATH_CHAT, Some(TOKEN_A), Some(&body));
    assert_eq!(status, 200, "{body}");
    let v: Value = serde_json::from_str(&body).unwrap_or_else(|e| panic!("{e}: {body}"));
    assert_eq!(v["object"], "chat.completion", "{body}");
    assert_eq!(v["choices"][0]["message"]["role"], "assistant");
    assert_eq!(v["choices"][0]["message"]["content"], "one-shot-marker");
    assert_eq!(v["choices"][0]["finish_reason"], "stop");
}

#[test]
fn a_completion_sends_only_the_last_message_and_streams_text_reasoning_tools_in_order() {
    let _env = lock_env();
    let script = vec![
        Script::Chunks(vec![
            json!({"choices":[{"delta":{"reasoning_content":"thinking-marker"}}]}),
            json!({"choices":[{"delta":{"content":"checking-marker: "}}]}),
            json!({"choices":[{"delta":{"tool_calls":[{
                "index": 0,
                "id": "call_read_1",
                "function": { "name": "read", "arguments": "{\"path\":\"notes.txt\"}" },
            }]}}]}),
            json!({"choices":[{"delta":{},"finish_reason":"tool_calls"}]}),
            json!({"choices":[],"usage":{"prompt_tokens":50,"completion_tokens":9}}),
        ]),
        Script::Text("done-marker".into()),
    ];
    let world = World::start("stream", script);
    std::fs::write(world.worktree.join("notes.txt"), "412 passed\n").unwrap();
    expose(&world);
    let addr = start_server(&world);

    let model = model_id(&world);
    let body = json!({
        "model": model,
        "stream": true,
        "messages": [
            {"role": "user", "content": "OLD-HISTORY-MARKER must never reach the session"},
            {"role": "assistant", "content": "old reply"},
            {"role": "user", "content": "read the notes"},
        ],
    })
    .to_string();
    let (status, body) = call(addr, "POST", PATH_CHAT, Some(TOKEN_A), Some(&body));
    assert_eq!(status, 200, "{body}");
    assert!(body.contains("data: [DONE]"), "{body}");
    let chunks = sse_chunks(&body);

    // What LibreChat sent as history is not in the model request: only the last user line.
    let requests = world.fake.requests();
    assert_eq!(requests.len(), 2, "one round before the tool, one after");
    assert!(requests[0].contains("read the notes"), "{}", requests[0]);
    assert!(
        !requests[0].contains("OLD-HISTORY-MARKER"),
        "the history LibreChat resends must not reach the model: {}",
        requests[0]
    );

    // Text, reasoning and the tool line come out in the order the session produced them.
    let mut seen: Vec<String> = Vec::new();
    for c in &chunks {
        if let Some(r) = delta_field(c, "reasoning_content") {
            seen.push(format!("reasoning:{r}"));
        }
        if let Some(t) = delta_field(c, "content") {
            if t.contains("> read: notes.txt - ok") {
                seen.push("tool:read".into());
            } else if !t.trim().is_empty() {
                seen.push(format!("content:{t}"));
            }
        }
    }
    let content = streamed_content(&chunks);
    let tool = fence_json(&content, "tool").expect("a letibot-tool fence");
    assert_eq!(tool["version"], 1, "{tool}");
    assert_eq!(tool["name"], "read", "{tool}");
    assert_eq!(tool["target"], "notes.txt", "{tool}");
    assert_eq!(tool["outcome"], "ok", "{tool}");
    assert_eq!(tool["summary"], "1| 412 passed", "{tool}");
    assert!(
        tool["output"]
            .as_str()
            .is_some_and(|o| o.contains("412 passed")),
        "the tool output travels in the fence: {tool}"
    );
    assert!(
        content.contains("> read: notes.txt - ok, 1| 412 passed"),
        "the plain-text fallback line stays: {content}"
    );
    let reasoning_at = seen
        .iter()
        .position(|s| s == "reasoning:thinking-marker")
        .unwrap_or_else(|| panic!("no reasoning chunk: {seen:?}\n{body}"));
    let text_at = seen
        .iter()
        .position(|s| s == "content:checking-marker: ")
        .unwrap_or_else(|| panic!("no text chunk: {seen:?}\n{body}"));
    let tool_at = seen
        .iter()
        .position(|s| s == "tool:read")
        .unwrap_or_else(|| panic!("no compact tool line: {seen:?}\n{body}"));
    let done_at = seen
        .iter()
        .position(|s| s == "content:done-marker")
        .unwrap_or_else(|| panic!("no final text: {seen:?}\n{body}"));
    assert!(
        reasoning_at < text_at && text_at < tool_at && tool_at < done_at,
        "wrong order: {seen:?}"
    );
    assert_eq!(streamed_reasoning(&chunks), "thinking-marker");
    assert!(streamed_content(&chunks).ends_with("done-marker"));
    let last = chunks.last().expect("a final chunk");
    assert_eq!(last["choices"][0]["finish_reason"], "stop", "{last}");

    // The record row is the operator's own, exactly what was sent.
    let hub = world.registry.get(&world.session).expect("the hub");
    let snap = hub.snapshot();
    let row = snap
        .items
        .iter()
        .find_map(|i| match &i.item {
            Some(letibot_transcript::TranscriptItem::User { parts, speaker }) => {
                let text = parts
                    .iter()
                    .filter_map(|p| match p {
                        letibot_transcript::UserPart::Text { text } => Some(text.as_str()),
                        _ => None,
                    })
                    .collect::<Vec<_>>()
                    .join("\n");
                (text == "read the notes").then(|| speaker.clone())
            }
            _ => None,
        })
        .expect("the prompt row on the record");
    assert_eq!(
        row,
        letibot_transcript::Speaker::Operator,
        "a LibreChat message is the operator's row, not an agent's"
    );
}

#[test]
fn a_tool_fence_bounds_a_large_output() {
    let _env = lock_env();
    let script = vec![
        Script::Chunks(vec![
            json!({"choices":[{"delta":{"tool_calls":[{
                "index": 0,
                "id": "call_read_big",
                "function": { "name": "read", "arguments": "{\"path\":\"big.txt\"}" },
            }]}}]}),
            json!({"choices":[{"delta":{},"finish_reason":"tool_calls"}]}),
        ]),
        Script::Text("done-marker".into()),
    ];
    let world = World::start("bound", script);
    let big: String = (1..=100)
        .map(|_| format!("{}\n", "x".repeat(100)))
        .collect();
    std::fs::write(world.worktree.join("big.txt"), big).unwrap();
    expose(&world);
    let addr = start_server(&world);
    let model = model_id(&world);
    let body = json!({
        "model": model,
        "stream": true,
        "messages": [{"role": "user", "content": "read the big file"}],
    })
    .to_string();
    let (status, body) = call(addr, "POST", PATH_CHAT, Some(TOKEN_A), Some(&body));
    assert_eq!(status, 200, "{body}");
    let content = streamed_content(&sse_chunks(&body));
    let tool = fence_json(&content, "tool").expect("a letibot-tool fence");
    let output = tool["output"].as_str().expect("bounded output");
    assert!(
        output.len() <= 4100,
        "the fence output is bounded, got {} chars",
        output.len()
    );
    assert!(
        output.contains("truncated"),
        "the bound is visible: {output}"
    );
    assert!(
        tool["summary"].as_str().is_some(),
        "the summary is the first line: {tool}"
    );
}

#[test]
fn the_first_delta_reaches_the_client_before_the_turn_ends() {
    let _env = lock_env();
    let gate = Gate::new();
    let script = vec![Script::HoldAfterFirst {
        first: "first-marker".into(),
        rest: vec![
            json!({"choices":[{"delta":{"content":"finished-marker"}}]}),
            json!({"choices":[{"delta":{},"finish_reason":"stop"}]}),
        ],
        gate: gate.clone(),
    }];
    let world = World::start("ttft", script);
    expose(&world);
    let addr = start_server(&world);
    let model = model_id(&world);
    let body = json!({
        "model": model,
        "stream": true,
        "messages": [{"role": "user", "content": "start a long turn"}],
    })
    .to_string();
    let started = std::time::Instant::now();
    let mut stream = request(addr, "POST", PATH_CHAT, Some(TOKEN_A), Some(&body));
    let head = read_until(&mut stream, "first-marker");
    let elapsed = started.elapsed();
    assert!(head.contains("first-marker"), "{head}");
    assert!(
        elapsed < Duration::from_secs(5),
        "the first delta took {elapsed:?}: the stream is buffered until the turn ends"
    );
    gate.release();
    let tail = read_until(&mut stream, "finished-marker");
    assert!(tail.contains("finished-marker"), "{tail}");
}

#[test]
fn a_client_disconnect_mid_turn_leaves_the_turn_running() {
    let _env = lock_env();
    let gate = Gate::new();
    let script = vec![Script::HoldAfterFirst {
        first: "first-marker".into(),
        rest: vec![
            json!({"choices":[{"delta":{"content":"finished-marker"}}]}),
            json!({"choices":[{"delta":{},"finish_reason":"stop"}]}),
        ],
        gate: gate.clone(),
    }];
    let world = World::start("disconnect", script);
    expose(&world);
    let addr = start_server(&world);
    let model = model_id(&world);
    let body = json!({
        "model": model,
        "stream": true,
        "messages": [{"role": "user", "content": "start a long turn"}],
    })
    .to_string();
    let mut stream = request(addr, "POST", PATH_CHAT, Some(TOKEN_A), Some(&body));
    let head = read_until(&mut stream, "first-marker");
    assert!(head.contains("first-marker"), "{head}");
    // The phone drops the connection mid-turn.
    drop(stream);
    gate.release();
    // The turn carries on to its end: the answer's row is on the record.
    let hub = world.registry.get(&world.session).expect("the hub");
    let deadline = std::time::Instant::now() + Duration::from_secs(30);
    loop {
        let answered = hub.snapshot().items.iter().any(|i| {
            matches!(
                &i.item,
                Some(letibot_transcript::TranscriptItem::Assistant { text, .. })
                    if text.contains("finished-marker")
            )
        });
        if answered {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "the turn did not finish after the client left: {:?}",
            hub.snapshot().items
        );
        std::thread::sleep(Duration::from_millis(50));
    }
    let running = |snap: &letibot_sessionlog::view::Snapshot| {
        snap.turn.as_ref().is_some_and(|t| t.state.is_running())
    };
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while running(&hub.snapshot()) && std::time::Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(25));
    }
    let snap = hub.snapshot();
    assert!(
        !running(&snap),
        "the turn ended on its own, not interrupted: {:?}",
        snap.turn
    );
    assert!(
        snap.turn.as_ref().is_some_and(|t| matches!(
            &t.state,
            letibot_sessionlog::view::TurnState::Finished { .. }
        )),
        "the turn finished naturally after the client left: {:?}",
        snap.turn
    );
}

#[test]
fn a_message_that_is_stop_interrupts_the_running_turn() {
    let _env = lock_env();
    let gate = Gate::new();
    let script = vec![Script::HoldAfterFirst {
        first: "working-marker".into(),
        rest: vec![
            json!({"choices":[{"delta":{"content":"never-marker"}}]}),
            json!({"choices":[{"delta":{},"finish_reason":"stop"}]}),
        ],
        gate: gate.clone(),
    }];
    let world = World::start("stop", script);
    expose(&world);
    let addr = start_server(&world);
    let model = model_id(&world);
    let body = json!({
        "model": model,
        "stream": true,
        "messages": [{"role": "user", "content": "start a long turn"}],
    })
    .to_string();
    let mut stream = request(addr, "POST", PATH_CHAT, Some(TOKEN_A), Some(&body));
    let head = read_until(&mut stream, "working-marker");
    assert!(head.contains("working-marker"), "{head}");

    let (status, said) = chat(addr, &model, "/stop");
    assert_eq!(status, 200, "{said}");
    assert!(
        streamed_content(&sse_chunks(&said)).contains("stopped"),
        "{said}"
    );

    let hub = world.registry.get(&world.session).expect("the hub");
    let deadline = std::time::Instant::now() + Duration::from_secs(30);
    loop {
        let snap = hub.snapshot();
        let still_running = snap.turn.as_ref().is_some_and(|t| t.state.is_running());
        if !still_running {
            assert!(
                snap.turn.as_ref().is_some_and(|t| matches!(
                    &t.state,
                    letibot_sessionlog::view::TurnState::Interrupted { .. }
                        | letibot_sessionlog::view::TurnState::Failed { .. }
                )),
                "the turn ended for some other reason: {:?}",
                snap.turn
            );
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "the running turn was not interrupted by /stop: {:?}",
            snap.turn
        );
        std::thread::sleep(Duration::from_millis(50));
    }
    gate.release();
    let never = hub.snapshot().items.iter().any(|i| {
        matches!(
            &i.item,
            Some(letibot_transcript::TranscriptItem::Assistant { text, .. })
                if text.contains("never-marker")
        )
    });
    assert!(!never, "the interrupted turn produced the held answer");
}

#[test]
fn a_card_streams_numbered_options_and_the_next_message_answers_it() {
    let _env = lock_env();
    let script = vec![
        Script::ToolCall {
            id: "call_ask_1".into(),
            name: "ask_user_question".into(),
            arguments: json!({
                "question": "which database should the migration target?",
                "options": ["postgres", "sqlite"],
                "because": "the schema depends on it",
            }),
        },
        Script::Text("using-sqlite-marker".into()),
        Script::ToolCall {
            id: "call_ask_2".into(),
            name: "ask_user_question".into(),
            arguments: json!({
                "question": "pick a name",
                "options": ["alpha", "beta"],
            }),
        },
        Script::Text("custom-answer-marker".into()),
    ];
    let world = World::start("card", script);
    expose(&world);
    let addr = start_server(&world);
    let model = model_id(&world);

    // First turn raises a question card: the stream shows numbered options and ends.
    let (status, first) = chat(addr, &model, "start a question");
    assert_eq!(status, 200, "{first}");
    let content = streamed_content(&sse_chunks(&first));
    assert!(content.contains("which database"), "{content}");
    assert!(content.contains("1. postgres"), "{content}");
    assert!(content.contains("2. sqlite"), "{content}");
    assert!(content.contains("Reply…"), "{content}");
    let card = fence_json(&content, "card").expect("a letibot-card fence");
    assert_eq!(card["version"], 1, "{card}");
    assert_eq!(card["kind"], "question", "{card}");
    assert_eq!(card["title"], "The session asks a question", "{card}");
    assert_eq!(
        card["body"], "which database should the migration target?",
        "{card}"
    );
    assert_eq!(card["because"], "the schema depends on it", "{card}");
    assert_eq!(card["settled"], false, "{card}");
    assert_eq!(card["reply"], true, "{card}");
    assert_eq!(card["free_text"], true, "{card}");
    assert_eq!(card["options"][0]["number"], 1, "{card}");
    assert_eq!(card["options"][0]["label"], "postgres", "{card}");
    assert_eq!(card["options"][1]["label"], "sqlite", "{card}");
    assert_eq!(card["options"][0]["disabled"], false, "{card}");
    assert!(
        content.find("```letibot-card").unwrap()
            < content.find("**The session asks a question**").unwrap(),
        "the contract fence comes before the markdown fallback: {content}"
    );
    assert!(first.contains("data: [DONE]"), "{first}");

    // The next message is the option label: it answers the card through the head's own frame.
    let (status, second) = chat(addr, &model, "2");
    assert_eq!(status, 200, "{second}");
    let content = streamed_content(&sse_chunks(&second));
    assert!(content.contains("using-sqlite-marker"), "{content}");
    let requests = world.fake.requests();
    assert_eq!(
        requests.len(),
        2,
        "the tool's result reached a second round"
    );
    assert!(
        requests[1].contains("sqlite"),
        "the choice reached the model: {}",
        requests[1]
    );

    // A second card, answered with text that is none of the options: R616's Reply… row, the
    // person's own words, no option index.
    let (status, third) = chat(addr, &model, "ask again");
    assert_eq!(status, 200, "{third}");
    let content = streamed_content(&sse_chunks(&third));
    assert!(content.contains("1. alpha"), "{content}");
    let (status, fourth) = chat(addr, &model, "neither, call it gamma");
    assert_eq!(status, 200, "{fourth}");
    let content = streamed_content(&sse_chunks(&fourth));
    assert!(content.contains("custom-answer-marker"), "{content}");
    let requests = world.fake.requests();
    assert_eq!(requests.len(), 4);
    assert!(
        requests[3].contains("neither, call it gamma"),
        "Reply… reached the model as the person's own words: {}",
        requests[3]
    );
}

#[test]
fn allow_always_is_shown_but_not_answerable_from_the_api() {
    let _env = lock_env();
    let script = vec![
        Script::ToolCall {
            id: "call_write_1".into(),
            name: "write".into(),
            arguments: json!({"path": "out.txt", "content": "hello\n"}),
        },
        Script::Text("after-answer-marker".into()),
    ];
    let world = World::start("always", script);
    expose(&world);
    let addr = start_server(&world);
    let model = model_id(&world);

    let (status, first) = chat(addr, &model, "write the file");
    assert_eq!(status, 200, "{first}");
    let card = streamed_content(&sse_chunks(&first));
    assert!(card.contains("Always allow"), "{card}");
    assert!(
        card.contains("only answerable from a TUI head"),
        "the card says the rung is the operator's: {card}"
    );
    let fence = fence_json(&card, "card").expect("a letibot-card fence");
    assert_eq!(fence["kind"], "permission", "{fence}");
    assert_eq!(fence["title"], "The session needs permission", "{fence}");
    assert_eq!(fence["free_text"], false, "{fence}");
    assert_eq!(fence["reply"], false, "{fence}");
    assert_eq!(fence["options"][0]["option_id"], "allow_once", "{fence}");
    assert_eq!(fence["options"][1]["option_id"], "allow_always", "{fence}");
    assert_eq!(fence["options"][1]["disabled"], true, "{fence}");
    assert_eq!(fence["options"][2]["option_id"], "deny", "{fence}");
    assert_eq!(fence["options"][2]["kind"], "reject_once", "{fence}");
    assert_eq!(fence["options"][2]["disabled"], false, "{fence}");
    let n = option_number_for(&card, "Always allow").expect("the always-allow option is numbered");
    assert_eq!(
        world.fake.requests().len(),
        1,
        "the permission card is up and the model has not run a second round"
    );

    // Choosing allow_always is refused here and no Answer frame is sent: the card stays open.
    let (status, refused) = chat(addr, &model, &n.to_string());
    assert_eq!(status, 200, "{refused}");
    let said = streamed_content(&sse_chunks(&refused));
    assert!(
        said.contains("can only be answered from a TUI head"),
        "the API refuses allow_always: {said}"
    );
    assert_eq!(
        world.fake.requests().len(),
        1,
        "no answer was sent and the card is still waiting"
    );

    // The card is still open: allow_once answers it and the turn carries on.
    let (status, second) = chat(addr, &model, "1");
    assert_eq!(status, 200, "{second}");
    let content = streamed_content(&sse_chunks(&second));
    assert!(content.contains("after-answer-marker"), "{content}");
    assert_eq!(world.fake.requests().len(), 2);
}

#[test]
fn remote_control_toggle_persists_across_a_daemon_restart() {
    use letibot_sessionlog::client::HeadClient;

    let _env = lock_env();
    let mut world = World::start("toggle", vec![Script::Text("ok".into())]);

    // Wait until the daemon has opened the session and published its settings rows.
    let (mut client, _hello, mut reader) = HeadClient::attach(
        &world.socket,
        &world.session,
        0,
        "remote",
        "test-head",
        Caps::default(),
    )
    .expect("attach");
    client.settings().expect("ask for settings");
    let deadline = std::time::Instant::now() + Duration::from_secs(20);
    let mut opened = false;
    while std::time::Instant::now() < deadline {
        if let Ok(ServerFrame::Settings { rows }) = reader.read::<ServerFrame>()
            && rows
                .iter()
                .any(|r| r.key == letibot_sessionlog::protocol::REMOTE_CONTROL_KEY)
        {
            opened = true;
            break;
        }
    }
    assert!(opened, "the daemon published its settings rows");

    // A head types `/remote-control on`, through the daemon's own slash door.
    client.slash(0, "remote-control on").expect("slash frame");
    let deadline = std::time::Instant::now() + Duration::from_secs(20);
    loop {
        let on = Store::open(&world.store_path)
            .and_then(|s| s.remote_control(&world.session))
            .unwrap_or(false);
        if on {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "the slash did not persist remote_control on the session row"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
    // Bare `/remote-control` toggles it: off, then on again.
    for want in [false, true] {
        client.slash(0, "remote-control").expect("toggle frame");
        let deadline = std::time::Instant::now() + Duration::from_secs(20);
        loop {
            let now = Store::open(&world.store_path)
                .and_then(|s| s.remote_control(&world.session))
                .unwrap_or(false);
            if now == want {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "bare `/remote-control` did not toggle the row to {want}"
            );
            std::thread::sleep(Duration::from_millis(50));
        }
    }
    drop(client);

    // A fresh daemon over the same store opens the session with the flag still on, and the
    // settings row a head draws the status mark from says so.
    world.restart();
    let (mut client, _hello, mut reader) = HeadClient::attach(
        &world.socket,
        &world.session,
        0,
        "remote",
        "test-head",
        Caps::default(),
    )
    .expect("attach after restart");
    client.settings().expect("ask for settings");
    let mut on_row = false;
    let deadline = std::time::Instant::now() + Duration::from_secs(20);
    while std::time::Instant::now() < deadline {
        match reader.read::<ServerFrame>() {
            Ok(ServerFrame::Settings { rows }) => {
                if rows.iter().any(|r| {
                    r.key == letibot_sessionlog::protocol::REMOTE_CONTROL_KEY && r.value == "on"
                }) {
                    on_row = true;
                    break;
                }
            }
            Ok(_) => {}
            Err(_) => break,
        }
    }
    assert!(
        on_row,
        "after the restart the session's settings row still says remote_control on"
    );
}

// ---------------------------------------------------------------------------
// R652: a card raised while no completion request is attached reaches LibreChat
// ---------------------------------------------------------------------------

use std::sync::atomic::{AtomicU16, Ordering};

#[derive(Debug, Clone)]
struct Captured {
    method: String,
    path: String,
    headers: Vec<(String, String)>,
    body: Value,
}

/// The LibreChat side's stub: records every notify POST and answers the status set on it.
struct NotifyStub {
    url: String,
    seen: Arc<Mutex<Vec<Captured>>>,
}

impl NotifyStub {
    fn start() -> NotifyStub {
        let listener = TcpListener::bind("127.0.0.1:0").expect("a loopback port");
        let port = listener.local_addr().unwrap().port();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let status = Arc::new(AtomicU16::new(200));
        let (rec, st) = (seen.clone(), status.clone());
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let mut stream = stream;
                let (first, headers, body) = read_http(&mut stream);
                let mut parts = first.split_whitespace();
                let method = parts.next().unwrap_or_default().to_string();
                let path = parts.next().unwrap_or_default().to_string();
                let parsed = serde_json::from_str(&body).unwrap_or(Value::Null);
                rec.lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .push(Captured {
                        method,
                        path,
                        headers,
                        body: parsed,
                    });
                let code = st.load(Ordering::SeqCst);
                let payload = r#"{"ok":true}"#;
                let answer = format!(
                    "HTTP/1.1 {code} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{payload}",
                    payload.len()
                );
                let _ = stream.write_all(answer.as_bytes());
                let _ = stream.flush();
            }
        });
        NotifyStub {
            url: format!("http://127.0.0.1:{port}/api/letibot/notify"),
            seen,
        }
    }

    fn seen(&self) -> Vec<Captured> {
        self.seen.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }
}

fn read_http(s: &mut TcpStream) -> (String, Vec<(String, String)>, String) {
    let mut acc: Vec<u8> = Vec::new();
    let mut buf = [0u8; 4096];
    let mut head: Option<(usize, String)> = None;
    let mut want = 0usize;
    loop {
        match s.read(&mut buf) {
            Ok(0) | Err(_) => break,
            Ok(n) => acc.extend_from_slice(&buf[..n]),
        }
        if head.is_none()
            && let Some(at) = acc.windows(4).position(|w| w == b"\r\n\r\n")
        {
            let text = String::from_utf8_lossy(&acc[..at]).into_owned();
            want = text
                .lines()
                .find_map(|l| {
                    let (n, v) = l.split_once(':')?;
                    n.trim()
                        .eq_ignore_ascii_case("content-length")
                        .then(|| v.trim().parse::<usize>().ok())?
                })
                .unwrap_or(0);
            head = Some((at, text));
        }
        if let Some((at, _)) = &head
            && acc.len() - (at + 4) >= want
        {
            break;
        }
        if acc.len() > (1 << 20) {
            break;
        }
    }
    let Some((at, text)) = head else {
        return (
            String::from_utf8_lossy(&acc).into_owned(),
            Vec::new(),
            String::new(),
        );
    };
    let mut lines = text.lines();
    let first = lines.next().unwrap_or_default().to_string();
    let headers: Vec<(String, String)> = lines
        .filter_map(|l| {
            let (k, v) = l.split_once(':')?;
            Some((k.trim().to_ascii_lowercase(), v.trim().to_string()))
        })
        .collect();
    let body = String::from_utf8_lossy(&acc[at + 4..]).into_owned();
    (first, headers, body)
}

fn chmod600(path: &std::path::Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)).unwrap();
    }
    let _ = path;
}

/// Starts head-api notifying `stub`, with the given token file contents and secret.
fn start_server_notifying(
    world: &World,
    stub: &NotifyStub,
    tokens_text: &str,
    secret: &str,
) -> SocketAddr {
    let tokens_path = world.dir.path().join("tokens");
    std::fs::write(&tokens_path, tokens_text).unwrap();
    chmod600(&tokens_path);
    let tokens = head_api::read_tokens(&tokens_path).expect("tokens");
    let secret_path = world.dir.path().join("notify.token");
    std::fs::write(&secret_path, format!("{secret}\n")).unwrap();
    chmod600(&secret_path);
    let secret_read = head_api::read_notify_token(&secret_path).expect("the notify secret");
    let notify = head_api::Notifier::new(&stub.url, &secret_read)
        .expect("a notify url")
        .with_backoff(Duration::from_millis(20));
    let server = Arc::new(
        head_api::Server::new(
            tokens,
            world.store_path.clone(),
            world.rundir.clone(),
            HOST.into(),
        )
        .with_notify(notify),
    );
    let listener = TcpListener::bind("127.0.0.1:0").expect("a loopback port");
    let addr = listener.local_addr().unwrap();
    std::thread::spawn(move || head_api::serve(listener, server));
    addr
}

/// The model id `/v1/models` names this session by right now (it changes when the session titles).
fn current_model_id(world: &World) -> String {
    head_api::exposed(&world.store_path, &world.rundir, HOST)
        .expect("the exposed rows")
        .into_iter()
        .find(|r| r.session_id == world.session)
        .map(|r| r.model_id)
        .expect("the session is exposed")
}

fn wait_until(what: &str, mut cond: impl FnMut() -> bool) {
    let deadline = std::time::Instant::now() + Duration::from_secs(30);
    while std::time::Instant::now() < deadline {
        if cond() {
            return;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    panic!("timed out waiting for {what}");
}

fn watch_attached(world: &World) -> bool {
    world
        .registry
        .get(&world.session)
        .map(|h| {
            h.snapshot()
                .heads
                .iter()
                .any(|p| p.identity == head_api::WATCH_IDENTITY)
        })
        .unwrap_or(false)
}

fn ask_tool_call() -> Script {
    Script::ToolCall {
        id: "call_ask_notify".into(),
        name: "ask_user_question".into(),
        arguments: json!({
            "question": "which database should the migration target?",
            "options": ["postgres", "sqlite"],
            "because": "the schema depends on it",
        }),
    }
}

#[test]
fn a_card_raised_with_no_completion_attached_is_notified_once() {
    use letibot_sessionlog::client::HeadClient;
    use letibot_sessionlog::protocol::PromptDelivery;

    let _env = lock_env();
    let world = World::start(
        "notify1",
        vec![ask_tool_call(), Script::Text("after".into())],
    );
    expose(&world);
    let stub = NotifyStub::start();
    let secret = "notify-secret-one";
    start_server_notifying(&world, &stub, &format!("alice {TOKEN_A}\n"), secret);
    wait_until("the watch head attaches", || watch_attached(&world));

    // The turn is driven by a TUI head: no completion request is attached to the session.
    let (mut tui, _hello, _reader) = HeadClient::attach(
        &world.socket,
        &world.session,
        0,
        "tui",
        "tui-r652",
        Caps::default(),
    )
    .expect("tui attach");
    tui.prompt_delivered(
        0,
        "start a question",
        Vec::new(),
        None,
        None,
        PromptDelivery::Queue,
    )
    .expect("prompt");

    wait_until("one notify POST", || stub.seen().len() == 1);
    let got = stub.seen().remove(0);
    assert_eq!(got.method, "POST");
    assert_eq!(got.path, "/api/letibot/notify");
    assert_eq!(got.body["type"], "card", "{}", got.body);
    assert_eq!(got.body["label"], "alice", "{}", got.body);
    assert_eq!(
        got.body["session_id"],
        world.session.as_str(),
        "{}",
        got.body
    );
    let current = current_model_id(&world);
    assert_eq!(got.body["model_id"], current.as_str(), "{}", got.body);
    assert_eq!(
        got.body["title"],
        current.split('@').next().unwrap_or_default(),
        "{}",
        got.body
    );
    assert!(
        got.body["decision_id"]
            .as_str()
            .is_some_and(|d| !d.is_empty()),
        "{}",
        got.body
    );
    let markdown = got.body["markdown"].as_str().expect("card markdown");
    assert!(
        markdown.contains("**The session asks a question**")
            && markdown.contains("1. postgres")
            && markdown.contains("2. sqlite")
            && markdown.contains("Reply…"),
        "the card markdown is the completion stream's own: {markdown}"
    );
    let card = fence_json(markdown, "card").expect("a letibot-card fence in the notice");
    assert_eq!(card["kind"], "question", "{card}");
    assert_eq!(card["options"][0]["label"], "postgres", "{card}");
    assert_eq!(card["settled"], false, "{card}");
    let auth = got
        .headers
        .iter()
        .find(|(k, _)| k == "authorization")
        .map(|(_, v)| v.clone())
        .unwrap_or_default();
    assert_eq!(auth, format!("Bearer {secret}"));
    assert!(
        !got.body.to_string().contains(secret),
        "the shared secret travels only in the Authorization header"
    );

    // The same decision seen by a fresh watch (exposure toggled off and on) is not announced again.
    Store::open(&world.store_path)
        .unwrap()
        .set_remote_control(&world.session, false)
        .unwrap();
    wait_until("the watch detaches", || !watch_attached(&world));
    Store::open(&world.store_path)
        .unwrap()
        .set_remote_control(&world.session, true)
        .unwrap();
    wait_until("the watch reattaches", || watch_attached(&world));
    std::thread::sleep(Duration::from_millis(800));
    assert_eq!(
        stub.seen().len(),
        1,
        "one decision is announced once: {:?}",
        stub.seen()
    );
}

#[test]
fn a_card_delivered_by_a_completion_request_is_not_notified() {
    let _env = lock_env();
    let world = World::start(
        "attach",
        vec![ask_tool_call(), Script::Text("using-sqlite-marker".into())],
    );
    expose(&world);
    let stub = NotifyStub::start();
    let addr = start_server_notifying(
        &world,
        &stub,
        &format!("alice {TOKEN_A}\n"),
        "notify-secret-two",
    );
    wait_until("the watch head attaches", || watch_attached(&world));

    let (status, first) = chat(addr, &model_id(&world), "start a question");
    assert_eq!(status, 200, "{first}");
    let content = streamed_content(&sse_chunks(&first));
    assert!(content.contains("1. postgres"), "{content}");
    std::thread::sleep(Duration::from_millis(800));
    assert!(
        stub.seen().is_empty(),
        "the attached completion request delivered the card, so nothing is posted: {:?}",
        stub.seen()
    );
}

#[test]
fn a_card_answered_at_a_tui_head_sends_a_resolved_notice() {
    use letibot_sessionlog::client::HeadClient;
    use letibot_sessionlog::protocol::PromptDelivery;
    use letibot_sessionlog::question::QuestionAnswer;

    let _env = lock_env();
    let world = World::start(
        "answer",
        vec![ask_tool_call(), Script::Text("after-answer".into())],
    );
    expose(&world);
    let stub = NotifyStub::start();
    start_server_notifying(
        &world,
        &stub,
        &format!("alice {TOKEN_A}\n"),
        "notify-secret-three",
    );
    wait_until("the watch head attaches", || watch_attached(&world));

    let (mut tui, _hello, _reader) = HeadClient::attach(
        &world.socket,
        &world.session,
        0,
        "tui",
        "tui-r652",
        Caps::default(),
    )
    .expect("tui attach");
    tui.prompt_delivered(
        0,
        "start a question",
        Vec::new(),
        None,
        None,
        PromptDelivery::Queue,
    )
    .expect("prompt");
    wait_until("the card notice", || stub.seen().len() == 1);
    let card = stub.seen().remove(0);
    let decision_id = card.body["decision_id"]
        .as_str()
        .expect("a decision id")
        .to_string();

    // The same answer arrives at the terminal head, not in the chat.
    tui.answer_question(&decision_id, QuestionAnswer::choosing(1))
        .expect("answer from the TUI head");
    wait_until("the resolved notice", || stub.seen().len() == 2);
    let resolved = stub.seen().remove(1);
    assert_eq!(resolved.body["type"], "resolved", "{}", resolved.body);
    assert_eq!(resolved.body["label"], "alice", "{}", resolved.body);
    assert_eq!(
        resolved.body["session_id"],
        world.session.as_str(),
        "{}",
        resolved.body
    );
    assert_eq!(
        resolved.body["model_id"],
        current_model_id(&world).as_str(),
        "{}",
        resolved.body
    );
    assert_eq!(resolved.body["decision_id"], decision_id.as_str());
    assert_eq!(
        resolved.body["note"], "answered in a terminal head",
        "{}",
        resolved.body
    );
}

#[test]
fn a_notified_card_is_answered_by_the_next_message_in_the_chat() {
    use letibot_sessionlog::client::HeadClient;
    use letibot_sessionlog::protocol::PromptDelivery;

    let _env = lock_env();
    let world = World::start(
        "chatans",
        vec![ask_tool_call(), Script::Text("using-sqlite-marker".into())],
    );
    expose(&world);
    let stub = NotifyStub::start();
    let addr = start_server_notifying(
        &world,
        &stub,
        &format!("alice {TOKEN_A}\n"),
        "notify-secret-five",
    );
    wait_until("the watch head attaches", || watch_attached(&world));

    let (mut tui, _hello, _reader) = HeadClient::attach(
        &world.socket,
        &world.session,
        0,
        "tui",
        "tui-r652",
        Caps::default(),
    )
    .expect("tui attach");
    tui.prompt_delivered(
        0,
        "start a question",
        Vec::new(),
        None,
        None,
        PromptDelivery::Queue,
    )
    .expect("prompt");
    wait_until("the card notice", || stub.seen().len() == 1);

    // The notification's message is in the chat; the next message answers the open card through
    // the same head-api path the streamed card used.
    let (status, said) = chat(addr, &current_model_id(&world), "2");
    assert_eq!(status, 200, "{said}");
    let content = streamed_content(&sse_chunks(&said));
    assert!(content.contains("using-sqlite-marker"), "{content}");
    let requests = world.fake.requests();
    assert_eq!(requests.len(), 2, "the choice reached a second round");
    assert!(requests[1].contains("sqlite"), "{}", requests[1]);
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(
        stub.seen().len(),
        1,
        "an answer from that LibreChat account sends no resolved notice: {:?}",
        stub.seen()
    );
}

#[test]
fn the_last_librechat_account_gets_the_card_when_two_tokens_exist() {
    use letibot_sessionlog::client::HeadClient;
    use letibot_sessionlog::protocol::PromptDelivery;

    let _env = lock_env();
    let world = World::start(
        "label",
        vec![
            Script::Text("first-answer".into()),
            ask_tool_call(),
            Script::Text("after".into()),
        ],
    );
    expose(&world);
    let stub = NotifyStub::start();
    let addr = start_server_notifying(
        &world,
        &stub,
        &format!("alice {TOKEN_A}\nphone {TOKEN_B}\n"),
        "notify-secret-four",
    );
    wait_until("the watch head attaches", || watch_attached(&world));

    // Alice's account drives one completion; the session now belongs to that label.
    let (status, said) = chat(addr, &model_id(&world), "hello");
    assert_eq!(status, 200, "{said}");

    let (mut tui, _hello, _reader) = HeadClient::attach(
        &world.socket,
        &world.session,
        0,
        "tui",
        "tui-r652",
        Caps::default(),
    )
    .expect("tui attach");
    tui.prompt_delivered(
        0,
        "start a question",
        Vec::new(),
        None,
        None,
        PromptDelivery::Queue,
    )
    .expect("prompt");
    wait_until("one notify POST", || stub.seen().len() == 1);
    std::thread::sleep(Duration::from_millis(400));
    let seen = stub.seen();
    assert_eq!(
        seen.len(),
        1,
        "only the account that drove the session: {seen:?}"
    );
    assert_eq!(seen[0].body["label"], "alice", "{}", seen[0].body);
}

// ---------------------------------------------------------------------------
// R673: device-code pairing
// ---------------------------------------------------------------------------

const OP_SECRET: &str = "operator-secret-not-a-real-one";

static PAIR_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

/// A head-api on loopback over a real token file and an operator secret: no daemon, no session.
fn pairing_server(ttl: Option<Duration>) -> (SocketAddr, std::path::PathBuf) {
    let n = PAIR_SEQ.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!("head-api-pair-{}-{n}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("tokens");
    std::fs::write(&path, format!("alice {TOKEN_A}\n")).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    }
    let tokens = head_api::read_tokens(&path).expect("one token");
    let mut server = head_api::Server::new(
        tokens,
        dir.join("sessions.db"),
        dir.join("run"),
        HOST.into(),
    )
    .with_token_file(&path)
    .with_operator_secret(OP_SECRET);
    if let Some(ttl) = ttl {
        server = server.with_pair_ttl(ttl);
    }
    let listener = TcpListener::bind("127.0.0.1:0").expect("a loopback port");
    let addr = listener.local_addr().unwrap();
    std::thread::spawn(move || head_api::serve(listener, Arc::new(server)));
    (addr, path)
}

fn json_of(body: &str) -> Value {
    serde_json::from_str(body).unwrap_or_else(|e| panic!("{e}: {body}"))
}

fn pair_start(addr: SocketAddr, hint: Option<&str>) -> (u16, Value) {
    let body = match hint {
        Some(h) => json!({ "client": "librechat", "account_hint": h }).to_string(),
        None => json!({ "client": "librechat" }).to_string(),
    };
    let (status, said) = call(addr, "POST", "/v1/pair/start", None, Some(&body));
    (status, json_of(&said))
}

fn pair_poll(addr: SocketAddr, secret: &str) -> (u16, Value) {
    let body = json!({ "device_secret": secret }).to_string();
    let (status, said) = call(addr, "POST", "/v1/pair/poll", None, Some(&body));
    (status, json_of(&said))
}

fn operator(addr: SocketAddr, method: &str, path: &str, body: Option<&str>) -> (u16, Value) {
    let (status, said) = call(addr, method, path, Some(OP_SECRET), body);
    (status, json_of(&said))
}

/// R673: a LibreChat account starts a pairing, a person approves the code in a letibot head
/// (the operator routes), the poller gets its token exactly once, the token works without a
/// restart, and revoking its label stops it at once.
#[test]
fn pairing_links_a_librechat_account_and_the_token_works_once() {
    let (addr, path) = pairing_server(None);

    let (status, started) = pair_start(addr, Some("alex"));
    assert_eq!(status, 200, "{started}");
    let code = started["code"].as_str().expect("a code").to_string();
    let secret = started["device_secret"]
        .as_str()
        .expect("the device secret")
        .to_string();
    assert!(code.contains('-'), "{code}");
    assert_eq!(started["expires_in"], 300);
    assert_eq!(started["interval"], 2);

    let (status, polled) = pair_poll(addr, &secret);
    assert_eq!(status, 200, "{polled}");
    assert_eq!(polled["state"], "pending");
    assert_eq!(polled["interval"], 2);

    // The operator routes refuse without the secret and with a token-file bearer.
    let (status, _) = call(
        addr,
        "POST",
        "/v1/operator/pair/lookup",
        None,
        Some(&json!({"code": code}).to_string()),
    );
    assert_eq!(status, 401, "an operator route answered without its secret");
    let (status, _) = call(
        addr,
        "POST",
        "/v1/operator/pair/lookup",
        Some(TOKEN_A),
        Some(&json!({ "code": code }).to_string()),
    );
    assert_eq!(status, 401, "a head-api token is not the operator secret");

    let (status, looked) = operator(
        addr,
        "POST",
        "/v1/operator/pair/lookup",
        Some(&json!({"code": code}).to_string()),
    );
    assert_eq!(status, 200, "{looked}");
    assert_eq!(looked["account_hint"], "alex");
    assert_eq!(looked["state"], "pending");
    assert!(looked["expires_in"].as_u64().unwrap_or(0) > 0);

    // Approve it: the token file gains one labelled line and the server needs no restart.
    let (status, approved) = operator(
        addr,
        "POST",
        "/v1/operator/pair/approve",
        Some(&json!({"code": code}).to_string()),
    );
    assert_eq!(status, 200, "{approved}");
    assert_eq!(approved["label"], "librechat:alex");
    let created = approved["created"].as_str().expect("a date").to_string();
    assert_eq!(created.len(), 10, "{created}");
    let text = std::fs::read_to_string(&path).unwrap();
    assert!(text.contains("librechat:alex "), "{text}");
    assert!(text.contains(&created), "{text}");

    // The poller gets the token once, and the token authenticates with no restart.
    let (status, polled) = pair_poll(addr, &secret);
    assert_eq!(status, 200, "{polled}");
    assert_eq!(polled["state"], "approved");
    assert_eq!(polled["label"], "librechat:alex");
    let token = polled["token"].as_str().expect("the token").to_string();
    assert!(!token.is_empty());
    let (status, _) = call(addr, "GET", "/v1/models", Some(&token), None);
    assert_eq!(
        status, 200,
        "the approved token must work without a restart"
    );

    // Single-use: the second poll hears denied and never the token again.
    let (status, again) = pair_poll(addr, &secret);
    assert_eq!(status, 200, "{again}");
    assert_eq!(again["state"], "denied");
    assert!(again.get("token").is_none(), "{again}");

    // The listing names the linked label and its date.
    let (status, links) = operator(addr, "GET", "/v1/operator/links", None);
    assert_eq!(status, 200, "{links}");
    assert!(
        links["links"]
            .as_array()
            .expect("links")
            .iter()
            .any(|l| l["label"] == "librechat:alex" && l["created"] == created.as_str()),
        "{links}"
    );

    // Revoking the label takes the token out at once; the original token still works.
    let (status, revoked) = operator(
        addr,
        "POST",
        "/v1/operator/revoke",
        Some(&json!({"label": "librechat:alex"}).to_string()),
    );
    assert_eq!(status, 200, "{revoked}");
    assert_eq!(revoked["revoked"], 1);
    let (status, _) = call(addr, "GET", "/v1/models", Some(&token), None);
    assert_eq!(status, 401, "a revoked token must stop working at once");
    let (status, _) = call(addr, "GET", "/v1/models", Some(TOKEN_A), None);
    assert_eq!(status, 200, "the other token is untouched");
}

/// R673: a code that waits past its life answers expired to the poll and refuses approval.
#[test]
fn an_expired_code_never_approves() {
    let (addr, _) = pairing_server(Some(Duration::from_secs(1)));
    let (status, started) = pair_start(addr, Some("alex"));
    assert_eq!(status, 200, "{started}");
    let code = started["code"].as_str().unwrap().to_string();
    let secret = started["device_secret"].as_str().unwrap().to_string();
    std::thread::sleep(Duration::from_millis(1300));
    let (status, polled) = pair_poll(addr, &secret);
    assert_eq!(status, 200, "{polled}");
    assert_eq!(polled["state"], "expired");
    let (status, refused) = operator(
        addr,
        "POST",
        "/v1/operator/pair/approve",
        Some(&json!({"code": code}).to_string()),
    );
    assert_eq!(status, 410, "{refused}");
    assert!(
        refused["error"]["message"]
            .as_str()
            .unwrap()
            .contains("expired"),
        "{refused}"
    );
}

/// R673: a client cancel or an operator deny is heard by the next poll, and an approved code
/// cannot be approved again.
#[test]
fn cancel_deny_and_reuse_are_refused_by_name() {
    let (addr, _) = pairing_server(None);

    // Client cancel.
    let (_, started) = pair_start(addr, Some("alex"));
    let secret = started["device_secret"].as_str().unwrap().to_string();
    let (status, cancelled) = call(
        addr,
        "POST",
        "/v1/pair/cancel",
        None,
        Some(&json!({ "device_secret": secret }).to_string()),
    );
    assert_eq!(status, 200);
    assert_eq!(json_of(&cancelled)["state"], "denied");
    let (_, polled) = pair_poll(addr, &secret);
    assert_eq!(polled["state"], "denied");
    let code = started["code"].as_str().unwrap().to_string();
    let (status, refused) = operator(
        addr,
        "POST",
        "/v1/operator/pair/approve",
        Some(&json!({"code": code}).to_string()),
    );
    assert_eq!(status, 410, "{refused}");

    // Operator deny.
    let (_, started) = pair_start(addr, Some("sam"));
    let code = started["code"].as_str().unwrap().to_string();
    let secret = started["device_secret"].as_str().unwrap().to_string();
    let (status, denied) = operator(
        addr,
        "POST",
        "/v1/operator/pair/deny",
        Some(&json!({"code": code}).to_string()),
    );
    assert_eq!(status, 200, "{denied}");
    assert_eq!(denied["state"], "denied");
    let (_, polled) = pair_poll(addr, &secret);
    assert_eq!(polled["state"], "denied");

    // Approved once, never twice: a second approve before the poll is refused as already
    // approved, and after the one poll consumed the code as already used.
    let (_, started) = pair_start(addr, Some("lee"));
    let code = started["code"].as_str().unwrap().to_string();
    let secret = started["device_secret"].as_str().unwrap().to_string();
    let (status, _) = operator(
        addr,
        "POST",
        "/v1/operator/pair/approve",
        Some(&json!({"code": code}).to_string()),
    );
    assert_eq!(status, 200);
    let (status, again) = operator(
        addr,
        "POST",
        "/v1/operator/pair/approve",
        Some(&json!({"code": code}).to_string()),
    );
    assert_eq!(status, 409, "{again}");
    assert!(
        again["error"]["message"]
            .as_str()
            .unwrap()
            .contains("already approved"),
        "{again}"
    );
    let (status, polled) = pair_poll(addr, &secret);
    assert_eq!(status, 200, "{polled}");
    assert_eq!(polled["state"], "approved");
    let (status, again) = operator(
        addr,
        "POST",
        "/v1/operator/pair/approve",
        Some(&json!({"code": code}).to_string()),
    );
    assert_eq!(status, 410, "{again}");
    assert!(
        again["error"]["message"]
            .as_str()
            .unwrap()
            .contains("already used"),
        "{again}"
    );
}

/// R673: unknown codes and secrets are 404, bad bodies 400, and starts are rate-limited.
#[test]
fn bad_pairing_requests_are_refused() {
    let (addr, _) = pairing_server(None);
    let (status, polled) = pair_poll(addr, "not-a-device-secret");
    assert_eq!(status, 404, "{polled}");
    let (status, _) = pair_poll(addr, "");
    assert_eq!(status, 400);
    let (status, looked) = operator(
        addr,
        "POST",
        "/v1/operator/pair/lookup",
        Some(&json!({"code": "ZZZ-ZZZ"}).to_string()),
    );
    assert_eq!(status, 404, "{looked}");

    let (status, bad) = pair_start(addr, None);
    assert_eq!(status, 200, "no hint is allowed: {bad}");
    let (status, refused) = call(
        addr,
        "POST",
        "/v1/pair/start",
        None,
        Some(&json!({ "client": "libre chat" }).to_string()),
    );
    assert_eq!(status, 400, "{refused}");

    // Six starts per address inside a minute, and the seventh is answered 429.
    let mut limited = 0u16;
    for _ in 0..7 {
        let (status, _) = pair_start(addr, Some("alex"));
        limited = status;
    }
    assert_eq!(limited, 429, "the start route is not rate-limited");
}
