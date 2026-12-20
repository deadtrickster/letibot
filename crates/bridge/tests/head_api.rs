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
