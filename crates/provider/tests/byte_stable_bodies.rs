//! A door we host may match a request against the previous one by raw bytes, without parsing
//! JSON: the body before `messages` never changes within a conversation, and turn N+1's body
//! starts with turn N's bytes up to the end of turn N's last message.
//!
//! Each case builds consecutive turns of one conversation through the provider's own body
//! builder; the bytes compared are the bytes `complete` posts (`body.to_string()`).

use letibot_backend::TurnRequest;
use letibot_provider::openai::OpenAiProvider;
use letibot_provider::responses::ResponsesProvider;
use letibot_provider::{Credentials, MidSystem, Preset, Priority, Protocol, presets};
use letibot_transcript::{
    ReasoningField, Speaker, SystemOrigin, ToolCall, ToolOutcome, TranscriptItem, UserPart,
};
use serde_json::Value;

mod common;

/// A self-hosted chat-completions door as a `[provider.darwin]` entry builds one.
static DARWIN: Preset = Preset {
    name: "darwin-bytes-test",
    url: "http://127.0.0.1:9/v1/chat/completions",
    protocol: Protocol::ChatCompletions,
    ..presets::OPENAI
};

/// A self-hosted responses door.
static RESPONSES_SELF: Preset = Preset {
    name: "responses-bytes-test",
    url: "http://127.0.0.1:9/v1/responses",
    ..presets::OPENAI
};

fn creds() -> Credentials {
    Credentials {
        key: "none".into(),
        from: "test".into(),
        prices: Default::default(),
        url: None,
    }
}

const SYSTEM: &str = "You are a careful assistant.\n\n\x1eletibot-late\x1e\n\nseat: test, cwd: /w";
const PNG: &str = "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNk+M9QDwADhgGAWjR9awAAAABJRU5ErkJggg==";

fn tools() -> Vec<String> {
    vec![
        r#"{"type":"function","function":{"name":"read","description":"Read a file.","parameters":{"type":"object","properties":{"path":{"type":"string"},"limit":{"type":"number","default":2000.0}},"required":["path"]}}}"#.into(),
        r#"{"name":"bash","description":"Run a command.","parameters":{"type":"object","properties":{"command":{"type":"string"},"timeout_s":{"type":"integer","maximum":600}}}}"#.into(),
    ]
}

fn user(text: &str) -> TranscriptItem {
    TranscriptItem::User {
        speaker: Speaker::Operator,
        parts: vec![UserPart::Text { text: text.into() }],
    }
}

fn reasoning(text: &str) -> TranscriptItem {
    TranscriptItem::Reasoning {
        text: text.into(),
        field: ReasoningField::ReasoningContent,
        truncated: false,
    }
}

fn calls(text: &str, calls: &[(&str, &str, &str)]) -> TranscriptItem {
    TranscriptItem::Assistant {
        text: text.into(),
        tool_calls: calls
            .iter()
            .map(|(id, name, args)| ToolCall {
                id: (*id).into(),
                name: (*name).into(),
                arguments: (*args).into(),
            })
            .collect(),
        truncated: false,
    }
}

fn result(id: &str, name: &str, payload: &str) -> TranscriptItem {
    TranscriptItem::ToolResult {
        call_id: id.into(),
        name: name.into(),
        outcome: ToolOutcome::Ok,
        payload: payload.into(),
        edits: Vec::new(),
        origin: None,
        media: None,
        ran_ms: None,
        decision: None,
        blobs: Vec::new(),
    }
}

/// Three requests of one conversation: each turn's transcript is the previous one plus what the
/// model answered and what came back. Arguments keep the model's own spacing and number spelling.
fn turns() -> Vec<Vec<TranscriptItem>> {
    let t1 = vec![
        TranscriptItem::System {
            text: "Project notes: keep diffs small.".into(),
            origin: SystemOrigin::Update,
        },
        user("Read src/lib.rs and tell me what it does."),
    ];
    let mut t2 = t1.clone();
    t2.extend([
        reasoning("I should read the file."),
        calls(
            "",
            &[
                (
                    "call_a1",
                    "read",
                    r#"{"path": "src/lib.rs",  "limit": 1.50e3}"#,
                ),
                (
                    "call_a2",
                    "bash",
                    r#"{"command":"wc -l src/lib.rs","timeout_s":30}"#,
                ),
            ],
        ),
        result("call_a1", "read", "fn main() {}\n"),
        result("call_a2", "bash", ""),
    ]);
    let mut t3 = t2.clone();
    t3.extend([
        reasoning("It is a stub."),
        calls("It is an empty `main`.", &[]),
        TranscriptItem::User {
            speaker: Speaker::Operator,
            parts: vec![
                UserPart::Text {
                    text: "And this picture?".into(),
                },
                UserPart::Image {
                    media_type: "image/png".into(),
                    data_ref: PNG.into(),
                },
            ],
        },
    ]);
    let mut t4 = t3.clone();
    t4.extend([
        reasoning("A single pixel."),
        calls("", &[("call_b1", "bash", "{\n  \"command\": \"ls\"\n}")]),
        result("call_b1", "bash", "src\nCargo.toml\n"),
    ]);
    vec![t1, t2, t3, t4]
}

fn request<'a>(tools: &'a [String], items: &'a [TranscriptItem]) -> TurnRequest<'a> {
    TurnRequest {
        system: SYSTEM,
        tools_json: tools,
        items,
        tail: &[],
        max_output_tokens: Some(32000),
        thinking: None,
        json: false,
    }
}

/// Where the message list lives in a body's bytes: the offset of `[` after the list's key, and the
/// offset just past the last message (the closing `]`).
fn list_span(body: &Value, key: &str) -> (usize, usize) {
    let bytes = body.to_string();
    let marker = format!("\"{key}\":[");
    let open = bytes
        .find(&marker)
        .unwrap_or_else(|| panic!("no `{key}` in {bytes}"))
        + marker.len()
        - 1;
    let list = body[key].to_string();
    assert_eq!(
        &bytes[open..open + list.len()],
        list,
        "the list is embedded verbatim"
    );
    (open, open + list.len() - 1)
}

fn common_prefix(a: &[u8], b: &[u8]) -> usize {
    a.iter().zip(b).take_while(|(x, y)| x == y).count()
}

fn excerpt(s: &str, at: usize) -> String {
    let from = s.floor_char_boundary(at.saturating_sub(60));
    let to = s.ceil_char_boundary((at + 60).min(s.len()));
    s[from..to].to_string()
}

/// Every consecutive pair of bodies: the bytes before `key` are identical, and the later body
/// starts with the earlier one up to the end of its last message. Returns the prefix lengths.
fn assert_append_only(label: &str, bodies: &[Value], key: &str) -> Vec<usize> {
    let mut held = Vec::new();
    for (n, pair) in bodies.windows(2).enumerate() {
        let (a, b) = (pair[0].to_string(), pair[1].to_string());
        let (open_a, end_a) = list_span(&pair[0], key);
        let (open_b, _) = list_span(&pair[1], key);
        let same = common_prefix(a.as_bytes(), b.as_bytes());
        held.push(same);
        eprintln!(
            "{label}: turn {} -> {}: identical prefix {same} B, required {end_a} B, body {} B",
            n + 1,
            n + 2,
            a.len()
        );
        assert!(
            a[..open_a] == b[..open_b],
            "{label}: the bytes before `{key}` changed between turn {} and {}\n  {}\n  {}",
            n + 1,
            n + 2,
            &a[..open_a],
            &b[..open_b],
        );
        assert!(
            same >= end_a,
            "{label}: turn {} is not a byte prefix of turn {}: identical prefix {same} B of \
             {end_a} B required, first divergence at byte {same}\n  turn {}: ...{}...\n  turn {}: \
             ...{}...",
            n + 1,
            n + 2,
            n + 1,
            excerpt(&a, same),
            n + 2,
            excerpt(&b, same),
        );
    }
    held
}

/// The top-level keys in wire order.
fn keys(body: &Value) -> Vec<String> {
    body.as_object().unwrap().keys().cloned().collect()
}

fn darwin(mid: MidSystem) -> OpenAiProvider {
    let mut p = OpenAiProvider::new(&DARWIN, Some("darwin"), creds())
        .with_self_hosted(true)
        .with_mid_system(Some(mid))
        .with_session("s-1798290884326642252")
        .with_priority(Some(Priority::Batch));
    p.sampling = serde_json::json!({"temperature": 0.6, "top_p": 0.95, "max_tokens": 64000});
    p
}

#[test]
fn a_self_hosted_chat_body_is_append_only_across_turns() {
    let tools = tools();
    for mid in [MidSystem::AsUser, MidSystem::Native] {
        let p = darwin(mid);
        let bodies: Vec<Value> = turns()
            .iter()
            .map(|items| p.body(&request(&tools, items)).expect("the body builds"))
            .collect();
        assert_append_only(&format!("darwin/{mid:?}"), &bodies, "messages");
    }
}

#[test]
fn a_self_hosted_chat_body_puts_stable_fields_first_and_volatile_ones_last() {
    let tools = tools();
    let items = &turns()[1];
    let body = darwin(MidSystem::AsUser)
        .body(&request(&tools, items))
        .unwrap();
    assert_eq!(
        keys(&body),
        [
            "model",
            "tools",
            "messages",
            "stream",
            "stream_options",
            "return_progress",
            "priority",
            "prompt_cache_key",
            "temperature",
            "top_p",
            "max_tokens",
        ],
        "{body}"
    );
}

/// The model's own argument bytes go back as it wrote them, every turn.
#[test]
fn tool_call_arguments_are_replayed_byte_identical() {
    let tools = tools();
    let items = &turns()[3];
    let wire = darwin(MidSystem::AsUser)
        .body(&request(&tools, items))
        .unwrap()
        .to_string();
    for raw in [
        r#"{"path": "src/lib.rs",  "limit": 1.50e3}"#,
        "{\n  \"command\": \"ls\"\n}",
    ] {
        let quoted = serde_json::to_string(raw).unwrap();
        assert!(wire.contains(&quoted), "{quoted} not in {wire}");
    }
}

/// A door that requires reasoning on its history (DeepSeek's shape, Mia and ds41 on our boxes).
#[test]
fn a_self_hosted_reasoning_door_is_append_only_across_turns() {
    let tools = tools();
    for thinking in [None, Some(true)] {
        let p = OpenAiProvider::new(&presets::DEEPSEEK, Some("deepseek-flash"), creds())
            .with_self_hosted(true)
            .with_mid_system(Some(MidSystem::AsUser))
            .with_session("s-2");
        let bodies: Vec<Value> = turns()
            .iter()
            .map(|items| {
                let mut req = request(&tools, items);
                req.thinking = thinking;
                p.body(&req).expect("the body builds")
            })
            .collect();
        assert_append_only(&format!("deepseek/{thinking:?}"), &bodies, "messages");
    }
}

#[test]
fn a_responses_body_is_append_only_across_turns() {
    let tools = tools();
    let p = ResponsesProvider::new(&RESPONSES_SELF, Some("darwin"), creds());
    let bodies: Vec<Value> = turns()
        .iter()
        .map(|items| p.body(&request(&tools, items)).expect("the body builds"))
        .collect();
    let first = keys(&bodies[0]);
    let at = |k: &str| first.iter().position(|x| x == k).unwrap();
    assert!(
        at("model") < at("instructions") && at("instructions") < at("tools"),
        "{first:?}"
    );
    assert!(at("tools") < at("input"), "{first:?}");
    assert_eq!(first.last().map(String::as_str), Some("max_output_tokens"));
    assert_append_only("responses", &bodies, "input");
}

/// A door that requires reasoning while it thinks (Mia's `reasoning_required = "thinking"`), with
/// cheap rounds that do not think between ones that do, and an assistant turn with no recorded
/// thought: the history must not be re-shaped by the round's own switch.
#[test]
fn a_cheap_round_does_not_reshape_the_history_on_a_self_hosted_reasoning_door() {
    let tools = tools();
    let mut items = turns();
    // The third turn's answer arrived from a door that recorded no thought.
    for t in items.iter_mut().skip(2) {
        t.retain(
            |i| !matches!(i, TranscriptItem::Reasoning { text, .. } if text == "It is a stub."),
        );
    }
    let p = OpenAiProvider::new(&presets::DEEPSEEK, Some("deepseek-flash"), creds())
        .with_self_hosted(true)
        .with_mid_system(Some(MidSystem::AsUser))
        .with_session("s-3");
    let switches = [Some(true), Some(false), Some(true), Some(false)];
    let bodies: Vec<Value> = items
        .iter()
        .zip(switches)
        .map(|(items, thinking)| {
            let mut req = request(&tools, items);
            req.thinking = thinking;
            p.body(&req).expect("the body builds")
        })
        .collect();
    assert_append_only("deepseek/alternating", &bodies, "messages");
    for b in &bodies {
        for m in b["messages"].as_array().unwrap() {
            let k: Vec<&String> = m.as_object().unwrap().keys().collect();
            if m["role"] == "assistant" {
                assert_eq!(k[..2], ["role", "reasoning_content"], "{m}");
            }
        }
    }
}

/// Every top-level key whose value differs between two consecutive bodies, or is in only one of
/// them, sits after `messages` in both: a per-request field placed before the list would break
/// the server's byte match at that field.
fn assert_varying_fields_after_messages(label: &str, a: &Value, b: &Value) {
    let pos = |body: &Value, k: &str| keys(body).iter().position(|x| x == k);
    let (ma, mb) = (pos(a, "messages").unwrap(), pos(b, "messages").unwrap());
    let mut all = keys(a);
    all.extend(keys(b));
    for k in all {
        if k == "messages" || a.get(&k) == b.get(&k) {
            continue;
        }
        for (body, m) in [(a, ma), (b, mb)] {
            if let Some(i) = pos(body, &k) {
                assert!(
                    i > m,
                    "{label}: `{k}` varies and sits before `messages`: {body}"
                );
            }
        }
    }
}

/// Consecutive turns whose per-request settings all move - thinking on and off, the answer cap,
/// a JSON round - still share every byte up to the end of the earlier turn's messages, and each
/// field that moved comes after the list.
#[test]
fn per_request_fields_vary_only_after_messages() {
    let tools = tools();
    let deepseek = OpenAiProvider::new(&presets::DEEPSEEK, Some("deepseek-flash"), creds())
        .with_self_hosted(true)
        .with_mid_system(Some(MidSystem::AsUser))
        .with_session("s-4")
        .with_effort(Some("high"));
    for (label, p) in [
        ("darwin", darwin(MidSystem::AsUser)),
        ("deepseek", deepseek),
    ] {
        let knobs = [
            (Some(true), Some(32000), false),
            (Some(false), Some(64), true),
            (None, None, false),
            (Some(false), Some(4096), false),
        ];
        let bodies: Vec<Value> = turns()
            .iter()
            .zip(knobs)
            .map(|(items, (thinking, cap, json))| {
                let mut req = request(&tools, items);
                req.thinking = thinking;
                req.max_output_tokens = cap;
                req.json = json;
                p.body(&req).expect("the body builds")
            })
            .collect();
        assert_append_only(label, &bodies, "messages");
        for pair in bodies.windows(2) {
            assert_varying_fields_after_messages(label, &pair[0], &pair[1]);
        }
        assert_eq!(
            keys(&bodies[0])[..3],
            ["model", "tools", "messages"],
            "{label}"
        );
    }
}

/// The request a door we host is sent names its session in `X-Session-Id` and its length in
/// `Content-Length`, and is not chunked: the server's byte-prefix ingest needs all three.
#[test]
fn a_self_hosted_request_names_its_session_and_its_length() {
    use letibot_backend::{MessagesBackend, StreamFlow};
    use std::io::Write;
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!(
        "http://{}/v1/chat/completions",
        listener.local_addr().unwrap()
    );
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        for conn in listener.incoming() {
            let Ok(mut conn) = conn else { continue };
            let Ok(req) = common::read_request(&mut conn) else {
                continue;
            };
            let text = if req.line().starts_with("GET") {
                "{}".to_string()
            } else {
                "data: {\"choices\":[{\"delta\":{\"content\":\"ok\"},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n".to_string()
            };
            let _ = write!(
                conn,
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{text}",
                text.len()
            );
            let _ = conn.flush();
            if !req.line().starts_with("GET") {
                let _ = tx.send((req.head.to_ascii_lowercase(), req.body.len()));
            }
            common::finish(conn);
        }
    });
    let creds = Credentials {
        key: String::new(),
        from: "test".into(),
        prices: Default::default(),
        url: Some(url),
    };
    let p = OpenAiProvider::new(&DARWIN, Some("darwin"), creds)
        .with_catalogue(std::sync::Arc::new(
            letibot_provider::catalogue::Catalogue::default(),
        ))
        .with_self_hosted(true)
        .with_mid_system(Some(MidSystem::AsUser))
        .with_session("s-1798290884326642252");
    let tools = tools();
    let items = &turns()[1];
    p.complete(&request(&tools, items), &mut |_| StreamFlow::Continue)
        .expect("the turn is answered");
    let (head, len) = rx.recv_timeout(std::time::Duration::from_secs(10)).unwrap();
    assert!(
        head.contains("\r\nx-session-id: s-1798290884326642252\r\n"),
        "{head}"
    );
    assert!(
        head.contains(&format!("\r\ncontent-length: {len}\r\n")),
        "{head}"
    );
    assert!(!head.contains("transfer-encoding"), "{head}");
}
