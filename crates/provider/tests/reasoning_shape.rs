//! A conversation built on one door, replayed to another: DeepSeek's thinking mode refuses a
//! history whose assistant messages carry no `reasoning_content`, and a refusal that names the
//! shape must cost one re-rendered request rather than the turn.
//!
//! The stub here is the door's documented rule and nothing else: while a request thinks, every
//! assistant message carries the field — the text where this session has it, the empty string
//! where it does not. No call leaves this box.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::sync::{Arc, Mutex};

use letibot_backend::{Finish, MessagesBackend, StreamFlow, TurnRequest};
use letibot_provider::keys::Credentials;
use letibot_provider::openai::OpenAiProvider;
use letibot_provider::presets::{DEEPSEEK, GLM};
use letibot_transcript::{ReasoningField, ToolCall, ToolOutcome, TranscriptItem, UserPart};

const ANSWER: &str = "data: {\"choices\":[{\"delta\":{\"content\":\"the file says hi\"}}]}\n\n\
data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n\
data: [DONE]\n\n";

/// DeepSeek's own words for the rule.
const REFUSAL: &str = "{\"error\":{\"code\":\"invalid_request_error\",\"message\":\"reasoning_content in \
                       thinking mode must be passed back\",\"type\":\"invalid_request_error\"}}";

type Seen = Arc<Mutex<Vec<serde_json::Value>>>;

/// A chat-completions door that enforces one rule: while the request thinks, every assistant
/// message must carry `reasoning_content`. A request that breaks it is answered 400 in the
/// door's own words; a request that keeps it streams an answer.
fn strict_deepseek() -> (String, Seen) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/chat/completions", listener.local_addr().unwrap());
    let seen: Seen = Arc::new(Mutex::new(Vec::new()));
    let recorded = seen.clone();
    std::thread::spawn(move || {
        for conn in listener.incoming() {
            let Ok(mut conn) = conn else { continue };
            let mut reader = BufReader::new(conn.try_clone().unwrap());
            let mut first = String::new();
            reader.read_line(&mut first).unwrap();
            let mut length = 0usize;
            loop {
                let mut h = String::new();
                if reader.read_line(&mut h).unwrap_or(0) == 0 || h.trim().is_empty() {
                    break;
                }
                if let Some(v) = h.to_ascii_lowercase().strip_prefix("content-length:") {
                    length = v.trim().parse().unwrap_or(0);
                }
            }
            let mut body = vec![0u8; length];
            reader.read_exact(&mut body).unwrap();
            let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
            recorded.lock().unwrap().push(json.clone());
            if a_thought_missing(&json).is_some() {
                let _ = write!(
                    conn,
                    "HTTP/1.1 400 Bad Request\r\nContent-Type: application/json\r\n\
                     Content-Length: {}\r\nConnection: close\r\n\r\n{REFUSAL}",
                    REFUSAL.len(),
                );
                let _ = conn.flush();
                continue;
            }
            let _ = write!(
                conn,
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n\
                 Content-Length: {}\r\nConnection: close\r\n\r\n{ANSWER}",
                ANSWER.len()
            );
            let _ = conn.flush();
        }
    });
    (url, seen)
}

/// The index of the first assistant message with no thought, on a request that thinks.
fn a_thought_missing(body: &serde_json::Value) -> Option<usize> {
    let thinking = body
        .get("thinking")
        .and_then(|t| t.get("type"))
        .and_then(|t| t.as_str())
        != Some("disabled");
    if !thinking {
        return None;
    }
    body["messages"]
        .as_array()?
        .iter()
        .position(|m| m["role"] == "assistant" && !m["reasoning_content"].is_string())
}

fn provider(url: &str, preset: &'static letibot_provider::presets::Preset) -> OpenAiProvider {
    let creds = Credentials {
        key: "sk-test".into(),
        from: "test".into(),
        prices: Default::default(),
        url: Some(url.into()),
    };
    let mut p = OpenAiProvider::new(preset, Some("deepseek-flash"), creds);
    p.thinking = true;
    p
}

const TOOLS: &[&str] = &[
    r#"{"type":"function","function":{"name":"read","description":"read a file","parameters":{"type":"object","properties":{"path":{"type":"string"}}}}}"#,
];

fn a_call(id: &str) -> TranscriptItem {
    TranscriptItem::Assistant {
        text: String::new(),
        tool_calls: vec![ToolCall {
            id: id.into(),
            name: "read".into(),
            arguments: "{\"path\":\"a.txt\"}".into(),
        }],
        truncated: false,
    }
}

/// What a conversation built on another door looks like when it arrives here: one assistant turn
/// whose thought was recorded, and one whose was not. Kimi's own client fills the second with the
/// empty string on the wire, and this transcript is where that fill does not survive.
fn a_history_from_another_door() -> Vec<TranscriptItem> {
    vec![
        TranscriptItem::User {
            speaker: Default::default(),
            parts: vec![UserPart::Text {
                text: "read a.txt".into(),
            }],
        },
        TranscriptItem::Reasoning {
            text: "I should look first.".into(),
            field: ReasoningField::ReasoningContent,
            truncated: false,
        },
        a_call("c1"),
        TranscriptItem::ToolResult {
            call_id: "c1".into(),
            name: "read".into(),
            outcome: ToolOutcome::Ok,
            payload: "hi".into(),
            edits: Vec::new(),
            origin: None,
            media: None,
            ran_ms: None,
            decision: None,
            blobs: Vec::new(),
        },
        a_call("c2"),
        TranscriptItem::ToolResult {
            call_id: "c2".into(),
            name: "read".into(),
            outcome: ToolOutcome::Ok,
            payload: "again".into(),
            edits: Vec::new(),
            origin: None,
            media: None,
            ran_ms: None,
            decision: None,
            blobs: Vec::new(),
        },
    ]
}

fn request<'a>(tools: &'a [String], items: &'a [TranscriptItem]) -> TurnRequest<'a> {
    TurnRequest {
        system: "be terse",
        tools_json: tools,
        items,
        tail: &[],
        max_output_tokens: None,
        thinking: None,
        json: false,
    }
}

/// The reported failure: a history another door built is replayed to DeepSeek, which refuses the
/// assistant turn whose thought was never recorded. The door's shape is the door's to declare, so
/// the request carries the field and the round is answered the first time.
#[test]
fn a_history_built_on_another_door_is_replayed_in_deepseeks_shape() {
    let (url, seen) = strict_deepseek();
    let p = provider(&url, &DEEPSEEK);
    let tools: Vec<String> = TOOLS.iter().map(|t| t.to_string()).collect();
    let items = a_history_from_another_door();
    let done = p
        .complete(&request(&tools, &items), &mut |_| StreamFlow::Continue)
        .expect("every assistant turn carries the field the door requires");
    assert_eq!(done.text, "the file says hi");
    assert_eq!(done.finish, Finish::Stop);
    let seen = seen.lock().unwrap();
    assert_eq!(seen.len(), 1, "the request was refused and asked again");
    let bodies = &seen[0]["messages"].as_array().unwrap();
    let calls: Vec<&serde_json::Value> = bodies
        .iter()
        .filter(|m| m["tool_calls"].is_array())
        .collect();
    assert_eq!(calls.len(), 2, "{bodies:#?}");
    assert_eq!(
        calls[0]["reasoning_content"], "I should look first.",
        "the thought this session has goes back: {:#?}",
        calls[0]
    );
    assert_eq!(
        calls[1]["reasoning_content"], "",
        "the thought it does not have goes back as the empty string, which is the shape the \
         door accepts: {:#?}",
        calls[1]
    );
}

/// A door that has not declared the rule still teaches it: the refusal names the shape, so the
/// conversation is re-rendered once, answered, and the operator is told. `GLM` stands in for any
/// door whose own compat says nothing about this field.
#[test]
fn a_shape_refusal_is_asked_again_once_with_the_field_filled_and_said() {
    let (url, seen) = strict_deepseek();
    let p = provider(&url, &GLM);
    let said: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let heard = said.clone();
    let p = p.with_notes(Arc::new(move |_, sentence: String| {
        heard.lock().unwrap().push(sentence)
    }));
    let tools: Vec<String> = TOOLS.iter().map(|t| t.to_string()).collect();
    let items = a_history_from_another_door();
    let done = p
        .complete(&request(&tools, &items), &mut |_| StreamFlow::Continue)
        .expect("the second request carries the field");
    assert_eq!(done.text, "the file says hi");
    let seen = seen.lock().unwrap();
    assert_eq!(seen.len(), 2, "one refusal, one re-rendered request");
    assert!(
        a_thought_missing(&seen[0]).is_some(),
        "the first request is the one the door refused: {:#?}",
        seen[0]
    );
    assert_eq!(
        a_thought_missing(&seen[1]),
        None,
        "the retry is the re-rendered history: {:#?}",
        seen[1]
    );
    let said = said.lock().unwrap();
    assert_eq!(said.len(), 1, "said once: {said:?}");
    assert!(
        said[0].contains("reasoning_content"),
        "the sentence names the field the door wanted: {:?}",
        said[0]
    );
}

/// What a refusal taught is kept for the session, so the next round sends the field up front and
/// no second turn pays for the same 400.
#[test]
fn the_shape_learned_from_a_refusal_is_sent_up_front_by_the_next_round() {
    let (url, seen) = strict_deepseek();
    let p = provider(&url, &GLM);
    let marks = Arc::new(Mutex::new(letibot_provider::marks::Marks::new()));
    let tools: Vec<String> = TOOLS.iter().map(|t| t.to_string()).collect();
    let items = a_history_from_another_door();
    {
        let _entered = letibot_provider::marks::enter(marks.clone());
        p.complete(&request(&tools, &items), &mut |_| StreamFlow::Continue)
            .expect("the refusal is answered by a re-rendered request");
        let before = seen.lock().unwrap().len();
        assert_eq!(before, 2, "the first round paid the refusal");
        p.complete(&request(&tools, &items), &mut |_| StreamFlow::Continue)
            .expect("the second round is answered first time");
        assert_eq!(
            seen.lock().unwrap().len(),
            before + 1,
            "the learned shape is not learned twice"
        );
    }
}
