//! A canned chat-completions stream: reasoning_content deltas must reach the head while the
//! round is still streaming, and the token count must grow with them. No model is loaded: the
//! server is a loopback socket that writes one SSE chunk, waits, and writes the rest.

mod support {
    pub mod chatml;
}

use std::io::{BufRead, BufReader, Read, Write};
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

use letibot_backend::BackendCaps;
use letibot_dialect::{DialectSpec, StablePrefix};
use letibot_tokencore::Vocab;
use letibot_transcript::{TranscriptItem, UserPart};
use letibot_turn::{
    DeltaTarget, Endpoint, EventSink, NoSteering, PromptRenderer, Session, TurnEngine, TurnEvent,
};

use support::chatml::{ChatMlParser, ChatMlRenderer};

fn byte_vocab(spec: &DialectSpec) -> Arc<Vocab> {
    let literals: Vec<String> = spec
        .control_tokens
        .iter()
        .map(|t| t.literal.to_string())
        .collect();
    let eog: Vec<String> = spec
        .stop_tokens
        .iter()
        .map(|t| t.literal.to_string())
        .collect();
    Arc::new(Vocab::bytes(
        literals.iter().map(String::as_str),
        eog.iter().map(String::as_str),
    ))
}

fn engine() -> TurnEngine {
    let renderer = ChatMlRenderer::default();
    let vocab = byte_vocab(renderer.spec());
    TurnEngine::new(
        vocab,
        Arc::new(renderer),
        Arc::new(ChatMlParser),
        Endpoint::new("127.0.0.1", 1),
        BackendCaps::OWN_SERVER,
        "chatml",
        serde_json::json!({}),
    )
    .expect("the fixture resolves against a byte vocabulary")
}

fn user(text: &str) -> TranscriptItem {
    TranscriptItem::User {
        speaker: Default::default(),
        parts: vec![UserPart::Text { text: text.into() }],
    }
}

#[derive(Clone, Default)]
struct SharedSink(Arc<Mutex<Vec<TurnEvent>>>);

impl EventSink for SharedSink {
    fn emit(&mut self, event: TurnEvent) {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).push(event);
    }
}

fn data(delta: serde_json::Value) -> String {
    format!(
        "data: {}\n\n",
        serde_json::json!({"choices": [{"index": 0, "delta": delta}]})
    )
}

fn write_chunk(conn: &mut std::net::TcpStream, text: &str) {
    let _ = write!(conn, "{:x}\r\n{text}\r\n", text.len());
    let _ = conn.flush();
}

/// A chat-completions door whose stream pauses after its first reasoning delta until the test has
/// read the event from the head's sink.
fn gated_door() -> (String, mpsc::Receiver<()>, mpsc::Sender<()>) {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!(
        "http://{}/v1/chat/completions",
        listener.local_addr().unwrap()
    );
    let (first_tx, first_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    std::thread::spawn(move || {
        for conn in listener.incoming() {
            let Ok(mut conn) = conn else {
                return;
            };
            let mut reader = BufReader::new(conn.try_clone().unwrap());
            let mut request = String::new();
            let _ = reader.read_line(&mut request);
            let path = request.split(' ').nth(1).unwrap_or("");
            let mut length = 0usize;
            loop {
                let mut h = String::new();
                if reader.read_line(&mut h).unwrap_or(0) == 0 {
                    break;
                }
                let h = h.trim_end().to_ascii_lowercase();
                if h.is_empty() {
                    break;
                }
                if let Some(v) = h.strip_prefix("content-length:") {
                    length = v.trim().parse().unwrap_or(0);
                }
            }
            let mut body = vec![0u8; length];
            let _ = reader.read_exact(&mut body);
            if path != "/v1/chat/completions" {
                let _ = write!(
                    conn,
                    "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                );
                continue;
            }
            let _ = write!(
                conn,
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n\
                 Transfer-Encoding: chunked\r\nConnection: close\r\n\r\n"
            );
            write_chunk(
                &mut conn,
                &data(serde_json::json!({"reasoning_content": "thinking"})),
            );
            let _ = first_tx.send(());
            let _ = release_rx.recv_timeout(Duration::from_secs(5));
            write_chunk(
                &mut conn,
                &data(serde_json::json!({"reasoning_content": " still thinking"})),
            );
            write_chunk(
                &mut conn,
                &data(serde_json::json!({"reasoning_content": " done"})),
            );
            write_chunk(
                &mut conn,
                "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":10,\"completion_tokens\":7}}\n\n",
            );
            write_chunk(
                &mut conn,
                "data: {\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n",
            );
            write_chunk(&mut conn, "data: [DONE]\n\n");
            let _ = write!(conn, "0\r\n\r\n");
            let _ = conn.flush();
        }
    });
    (url, first_rx, release_tx)
}

fn door(url: &str) -> letibot_provider::OpenAiProvider {
    let creds = letibot_provider::Credentials {
        key: "sk-test".into(),
        from: "test".into(),
        prices: Default::default(),
        url: Some(url.into()),
    };
    letibot_provider::OpenAiProvider::new(
        &letibot_provider::presets::DEEPSEEK,
        Some("deepseek-v4.1-flash"),
        creds,
    )
    .with_catalogue(Arc::new(letibot_provider::catalogue::Catalogue::default()))
    .with_self_hosted(true)
}

/// The reported shape: a chat-completions door sends only `reasoning_content` for a while. The
/// head sees the reasoning text and a growing token count before the stream ends, not only when
/// the round commits its rows.
#[test]
fn reasoning_content_deltas_and_tokens_are_live_before_the_round_completes() {
    let (url, first, release) = gated_door();
    let mut engine = engine();
    let prefix = StablePrefix {
        system: "be terse".into(),
        tools_json: vec![],
    };
    let mut session: Session = engine.open("provider-live", &prefix).unwrap();
    let sink = SharedSink::default();
    let mut append = sink.clone();
    session
        .append_items(
            &engine,
            &[user("read a.rs then say what it does")],
            &mut append,
        )
        .unwrap();
    let door = door(&url);
    let worker_sink = sink.clone();
    let worker = std::thread::spawn(move || {
        let mut sink = worker_sink;
        engine.run_turn_messages(
            &mut session,
            &mut sink,
            &mut NoSteering,
            &door,
            "be terse",
            &[],
            None,
        )
    });
    first
        .recv_timeout(Duration::from_secs(2))
        .expect("first chunk written");
    let deadline = std::time::Instant::now() + Duration::from_secs(2);
    loop {
        let seen = sink
            .0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .any(|e| {
                matches!(e, TurnEvent::Delta { target: DeltaTarget::Reasoning, text, .. }
                if text == "thinking")
            });
        if seen || std::time::Instant::now() > deadline {
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    // Snapshot while the door is still holding the rest of the stream: every fact here was live.
    let live = sink.0.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let _ = release.send(());
    let out = worker.join().expect("the round thread");
    out.expect("the round finished");

    let reasoning: String = live
        .iter()
        .filter_map(|e| match e {
            TurnEvent::Delta {
                target: DeltaTarget::Reasoning,
                text,
                ..
            } => Some(text.as_str()),
            _ => None,
        })
        .collect();
    assert!(
        reasoning.contains("thinking"),
        "reasoning_content was not published while the round streamed: {reasoning:?}"
    );
    assert!(
        !live
            .iter()
            .any(|e| matches!(e, TurnEvent::TurnFinished { .. })),
        "the snapshot was taken after the round ended, so it proves nothing about live delivery"
    );
    let live_tokens: Vec<u64> = live
        .iter()
        .filter_map(|e| match e {
            TurnEvent::TokensGenerated { tokens, .. } => Some(*tokens),
            _ => None,
        })
        .collect();
    assert!(
        live_tokens.iter().any(|n| *n >= 1),
        "no live token count arrived with the reasoning: {live_tokens:?}"
    );

    let all = sink.0.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let final_tokens = all.iter().filter_map(|e| match e {
        TurnEvent::TokensGenerated { tokens, .. } => Some(*tokens),
        _ => None,
    });
    assert!(
        final_tokens.clone().any(|n| n >= 7),
        "the usage chunk's own count was not published: {:?}",
        final_tokens.collect::<Vec<_>>()
    );
}
