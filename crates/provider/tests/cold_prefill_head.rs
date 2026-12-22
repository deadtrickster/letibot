//! A cold prefill on a door we host: slow, and not dead.
//!
//! `timeout_recv_response` is what expires on a server that is still reading its prompt: with SSE,
//! nothing at all goes out — headers included — until there is a first token to send. Sixty seconds
//! of that on a metered door means it is not answering. On a door the operator hosts it means the
//! prompt is big: 92k tokens at the ~1.4k tok/s the box measured is 65 s before the head arrives,
//! and expiring on it re-posts the prompt, so the server starts that work again from nothing.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::Arc;
use std::time::{Duration, Instant};

use letibot_backend::{BackendError, MessagesBackend, StreamFlow, TurnRequest};
use letibot_provider::openai::OpenAiProvider;
use letibot_provider::{Credentials, presets};
use letibot_transcript::{TranscriptItem, UserPart};

/// A prompt of at least `bytes`: the head bound is sized from the request body, so this is the test
/// saying how long a prefill the door is being asked for.
fn prompt(bytes: usize) -> String {
    "filler ".repeat(bytes.div_ceil(7))
}

/// A whole answer, for the door that is merely slow.
const ANSWER: &str = "data: {\"choices\":[{\"delta\":{\"content\":\"ok\"}}]}\n\n\
     data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n\
     data: [DONE]\n\n";

/// A chat-completions door on loopback that holds its response HEAD for `slow` and then answers:
/// a server mid-prefill sends no headers, so this is that, and not a stream that stalled.
fn door(slow: Duration) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").expect("an ephemeral port");
    let addr = listener.local_addr().unwrap();
    std::thread::spawn(move || {
        for conn in listener.incoming() {
            let Ok(mut conn) = conn else { continue };
            let mut buf = [0u8; 4096];
            // Read the request out before answering, so the door is a server and not a pipe.
            loop {
                match conn.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => {
                        if buf[..n].windows(4).any(|w| w == b"\r\n\r\n") {
                            break;
                        }
                    }
                    Err(_) => break,
                }
            }
            std::thread::sleep(slow);
            let _ = write!(
                conn,
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\n\r\n{ANSWER}",
                ANSWER.len()
            );
            let _ = conn.flush();
            drop(conn);
        }
    });
    format!("http://{addr}/v1/chat/completions")
}

/// One second for the first byte and a minute for the answer. `hosted` is the whole question: a
/// door we host reads the prompt it was given, a metered one is expected to answer.
fn provider(url: &str, hosted: bool) -> OpenAiProvider {
    OpenAiProvider::new(
        &presets::DEEPSEEK,
        Some("deepseek-chat"),
        Credentials {
            key: "sk-test".into(),
            from: "test".into(),
            prices: Default::default(),
            url: Some(url.into()),
        },
    )
    // A box with no catalogue: a price read off the machine would make this an assertion about
    // the machine.
    .with_catalogue(Arc::new(letibot_provider::catalogue::Catalogue::default()))
    .with_first_byte(Duration::from_secs(1))
    .with_response_timeout(Duration::from_secs(60))
    .with_self_hosted(hosted)
}

/// One round of a prompt of `bytes`, and how long it took.
fn round(url: &str, hosted: bool, bytes: usize) -> (Result<(), BackendError>, Duration) {
    let text = prompt(bytes);
    let p = provider(url, hosted);
    let items = [TranscriptItem::User {
        speaker: Default::default(),
        parts: vec![UserPart::Text { text }],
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
    let done = p.complete(&req, &mut |_| StreamFlow::Continue).map(|_| ());
    (done, started.elapsed())
}

/// Eight thousand bytes is two thousand tokens, which at the rate a door we host is held to is five
/// seconds of prefill. The door takes three and answers inside the bound it was given.
#[test]
fn a_door_we_host_waits_for_its_prefill_and_not_for_the_first_byte_default() {
    let (done, took) = round(&door(Duration::from_secs(3)), true, 8_000);
    if let Err(e) = done {
        panic!(
            "a door still reading its 8 KB prompt was expired at {took:?}: {e} - the head bound \
             did not grow with the prompt"
        );
    }
    assert!(
        took >= Duration::from_millis(2_500),
        "the door held its head for 3 s; a round that finished in {took:?} did not wait for it"
    );
}

/// The same door on a metered route keeps the operator's number: the bound grows with the prompt
/// where WE host the server, and nowhere else.
#[test]
fn a_metered_door_is_still_expired_at_the_first_byte_it_was_given() {
    let (done, took) = round(&door(Duration::from_secs(3)), false, 8_000);
    let err = match done {
        Ok(()) => panic!("a metered door that says nothing for 3 s answered, on a 1 s bound"),
        Err(e) => e,
    };
    assert!(
        matches!(err, BackendError::Unreachable { .. }),
        "a door that never sent its head is unreachable: {err:?}"
    );
    assert!(err.timed_out(), "and it stays a timeout: {err:?}");
    assert!(
        took < Duration::from_secs(2),
        "a metered door was waited out for {took:?}: the prompt's size reached a door we do not host"
    );
}
