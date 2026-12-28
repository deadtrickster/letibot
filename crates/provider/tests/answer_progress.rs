//! The answer budget is a bound on NO PROGRESS: a stream that goes on answering, or reading its
//! prompt, outlives it on every client, and one that only keeps its socket warm does not.

use std::io::Write;
use std::net::TcpListener;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use letibot_backend::{BackendError, MessagesBackend, StreamFlow, TurnRequest};
use letibot_provider::catalogue::Catalogue;
use letibot_provider::gemini::GeminiProvider;
use letibot_provider::{
    AnthropicProvider, Credentials, OpenAiProvider, ResponsesProvider, presets,
};
use letibot_transcript::{TranscriptItem, UserPart};

mod common;

const BUDGET: Duration = Duration::from_millis(1_000);
const SILENCE: Duration = Duration::from_millis(700);
/// The gap between two events, and how many make a stream three budgets long.
const EVERY: Duration = Duration::from_millis(100);
const LONG: usize = 30;

struct Door {
    base: String,
    requests: Arc<AtomicU64>,
}

/// A loopback door that streams `events` one [`EVERY`] apart, then holds the socket for `hold`.
fn door(events: Vec<String>, hold: Duration) -> Door {
    let listener = TcpListener::bind("127.0.0.1:0").expect("an ephemeral port");
    let base = format!("http://{}", listener.local_addr().unwrap());
    let requests = Arc::new(AtomicU64::new(0));
    let seen = requests.clone();
    std::thread::spawn(move || {
        for conn in listener.incoming() {
            let Ok(mut conn) = conn else { continue };
            if common::read_request(&mut conn).is_err() {
                continue;
            }
            seen.fetch_add(1, Ordering::SeqCst);
            let events = events.clone();
            std::thread::spawn(move || {
                let _ = write!(
                    conn,
                    "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n\
                     Connection: close\r\n\r\n"
                );
                for e in events {
                    if write!(conn, "{e}\n\n").and_then(|()| conn.flush()).is_err() {
                        return;
                    }
                    std::thread::sleep(EVERY);
                }
                std::thread::sleep(hold);
                common::finish(conn);
            });
        }
    });
    Door { base, requests }
}

fn creds(url: String) -> Credentials {
    Credentials {
        key: "sk-test".into(),
        from: "test".into(),
        prices: Default::default(),
        url: Some(url),
    }
}

/// One client, and its protocol's events.
struct Client {
    name: &'static str,
    make: fn(&str) -> Box<dyn MessagesBackend>,
    head: &'static [&'static str],
    /// One more character of the answer.
    word: &'static str,
    tail: &'static [&'static str],
    /// What the protocol sends to keep a socket open.
    keepalive: &'static str,
}

fn openai(base: &str) -> Box<dyn MessagesBackend> {
    let url = format!("{base}/v1/chat/completions");
    Box::new(
        OpenAiProvider::new(&presets::DEEPSEEK, Some("deepseek-chat"), creds(url))
            .with_catalogue(Arc::new(Catalogue::default()))
            .with_stream_silence(SILENCE)
            .with_response_timeout(BUDGET),
    )
}

fn anthropic(base: &str) -> Box<dyn MessagesBackend> {
    let url = format!("{base}/v1/messages");
    Box::new(
        AnthropicProvider::new(&presets::ANTHROPIC, Some("claude-opus-5-5"), creds(url))
            .with_catalogue(Arc::new(Catalogue::default()))
            .with_stream_silence(SILENCE)
            .with_response_timeout(BUDGET),
    )
}

fn gemini(base: &str) -> Box<dyn MessagesBackend> {
    let url = format!("{base}/v1beta");
    Box::new(
        GeminiProvider::new(&presets::GEMINI, Some("gemini-4-hydrogen"), creds(url))
            .with_catalogue(Arc::new(Catalogue::default()))
            .with_stream_silence(SILENCE)
            .with_response_timeout(BUDGET),
    )
}

fn responses(base: &str) -> Box<dyn MessagesBackend> {
    let url = format!("{base}/v1/responses");
    Box::new(
        ResponsesProvider::new(&presets::OPENAI, Some("gpt-6-astra"), creds(url))
            .with_catalogue(Arc::new(Catalogue::default()))
            .with_stream_silence(SILENCE)
            .with_response_timeout(BUDGET),
    )
}

const OPENAI: Client = Client {
    name: "openai",
    make: openai,
    head: &[],
    word: r#"data: {"choices":[{"delta":{"content":"a"}}]}"#,
    tail: &[
        r#"data: {"choices":[{"delta":{},"finish_reason":"stop"}]}"#,
        "data: [DONE]",
    ],
    keepalive: ": keep-alive",
};

const CLIENTS: [Client; 4] = [
    OPENAI,
    Client {
        name: "anthropic",
        make: anthropic,
        head: &[
            r#"data: {"type":"message_start","message":{"model":"m","usage":{"input_tokens":1}}}"#,
            r#"data: {"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}"#,
        ],
        word: r#"data: {"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"a"}}"#,
        tail: &[
            r#"data: {"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":1}}"#,
            r#"data: {"type":"message_stop"}"#,
        ],
        keepalive: "event: ping\ndata: {\"type\":\"ping\"}",
    },
    Client {
        name: "gemini",
        make: gemini,
        head: &[],
        word: r#"data: {"candidates":[{"content":{"role":"model","parts":[{"text":"a"}]}}]}"#,
        tail: &[
            r#"data: {"candidates":[{"content":{"role":"model","parts":[]},"finishReason":"STOP"}]}"#,
        ],
        keepalive: ": keep-alive",
    },
    Client {
        name: "responses",
        make: responses,
        head: &[],
        word: r#"data: {"type":"response.output_text.delta","output_index":0,"delta":"a"}"#,
        tail: &[
            r#"data: {"type":"response.completed","response":{"status":"completed","model":"m","output":[]}}"#,
        ],
        keepalive: r#"data: {"type":"keepalive","sequence_number":1}"#,
    },
];

fn round(p: &dyn MessagesBackend) -> (Result<String, BackendError>, Duration) {
    let items = [TranscriptItem::User {
        speaker: Default::default(),
        parts: vec![UserPart::Text {
            text: "hello".into(),
        }],
    }];
    let req = TurnRequest {
        system: "be terse",
        tools_json: &[],
        items: &items,
        tail: &[],
        max_output_tokens: Some(64),
        thinking: None,
        json: false,
    };
    let started = Instant::now();
    let done = p
        .complete(&req, &mut |_| StreamFlow::Continue)
        .map(|c| c.text);
    (done, started.elapsed())
}

fn owned(lines: &[&str]) -> Vec<String> {
    lines.iter().map(|l| l.to_string()).collect()
}

/// A stream three budgets long, whose every event is progress, is read to its end and sent once.
fn outlives_the_budget(c: &Client, middle: Vec<String>, answer: &str) {
    let mut events = owned(c.head);
    events.extend(middle);
    events.extend(owned(c.tail));
    let d = door(events, Duration::ZERO);
    let (done, took) = round(&*(c.make)(&d.base));
    match done {
        Ok(text) => assert_eq!(text, answer, "{}", c.name),
        Err(e) => panic!("{}: cut after {took:?} while it was working: {e}", c.name),
    }
    assert!(took > BUDGET * 2, "{}: {took:?}", c.name);
    assert_eq!(d.requests.load(Ordering::SeqCst), 1, "{}", c.name);
}

/// The round ends as a timeout, near the budget and long before the stream does.
fn is_cut(name: &str, p: &dyn MessagesBackend) {
    let (done, took) = round(p);
    let err = done.expect_err(name);
    assert!(err.timed_out(), "{name}: {err:?}");
    assert!(took < BUDGET * 2, "{name}: {took:?}");
}

fn streams_on(c: &Client) {
    outlives_the_budget(c, vec![c.word.to_string(); LONG], &"a".repeat(LONG));
}

#[test]
fn an_openai_answer_longer_than_the_budget_is_not_cut() {
    streams_on(&CLIENTS[0]);
}

#[test]
fn an_anthropic_answer_longer_than_the_budget_is_not_cut() {
    streams_on(&CLIENTS[1]);
}

#[test]
fn a_gemini_answer_longer_than_the_budget_is_not_cut() {
    streams_on(&CLIENTS[2]);
}

#[test]
fn a_responses_answer_longer_than_the_budget_is_not_cut() {
    streams_on(&CLIENTS[3]);
}

#[test]
fn a_seated_answer_longer_than_the_budget_is_not_cut() {
    let mut middle = owned(&[": queued 2/2", ": seated"]);
    middle.extend(vec![OPENAI.word.to_string(); LONG]);
    outlives_the_budget(&OPENAI, middle, &"a".repeat(LONG));
}

/// One `prompt_progress` frame, `processed` tokens in.
fn prefill(processed: usize) -> String {
    format!(
        "data: {{\"choices\":[{{\"delta\":{{\"content\":null}}}}],\"prompt_progress\":\
         {{\"total\":4000,\"cache\":0,\"processed\":{processed},\"time_ms\":1}}}}"
    )
}

#[test]
fn a_prefill_that_advances_past_the_budget_is_not_cut() {
    let mut middle: Vec<String> = (1..=LONG).map(|i| prefill(i * 100)).collect();
    middle.push(OPENAI.word.to_string());
    outlives_the_budget(&OPENAI, middle, "a");
}

#[test]
fn a_prefill_that_stands_still_is_cut_at_the_budget() {
    let d = door(vec![prefill(100); 60], Duration::ZERO);
    is_cut("a frozen prefill", &*openai(&d.base));
}

#[test]
fn a_stream_of_keepalives_is_cut_at_the_budget() {
    for c in &CLIENTS {
        let d = door(vec![c.keepalive.to_string(); 60], Duration::ZERO);
        is_cut(c.name, &*(c.make)(&d.base));
    }
}

#[test]
fn a_silent_stream_is_still_cut() {
    for c in &CLIENTS {
        let mut events = owned(c.head);
        events.push(c.word.to_string());
        let d = door(events, Duration::from_secs(10));
        is_cut(c.name, &*(c.make)(&d.base));
    }
}

/// A door that sends an error's head and never its body holds the round no longer than a stream.
#[test]
fn an_error_body_that_never_comes_does_not_hold_the_round() {
    for c in &CLIENTS {
        let listener = TcpListener::bind("127.0.0.1:0").expect("an ephemeral port");
        let base = format!("http://{}", listener.local_addr().unwrap());
        std::thread::spawn(move || {
            let mut held = Vec::new();
            for conn in listener.incoming() {
                let Ok(mut conn) = conn else { continue };
                if common::read_request(&mut conn).is_ok() {
                    let _ = write!(
                        conn,
                        "HTTP/1.1 500 X\r\nContent-Length: 100\r\nConnection: close\r\n\r\n"
                    );
                    held.push(conn);
                }
            }
        });
        let (done, took) = round(&*(c.make)(&base));
        assert!(
            matches!(done, Err(BackendError::Refused { status: 500, .. })),
            "{}: {done:?}",
            c.name
        );
        assert!(took < BUDGET * 3, "{}: {took:?}", c.name);
    }
}
