//! A door that opened its stream and then stopped sending: the round must end, and as a timeout.
//!
//! `timeout_recv_body` is the body's whole budget, not a per-read one, and ureq flattens the
//! `Error::Timeout` it does fire into `io::Error::other` — so a gap mid-stream came back as
//! `ErrorKind::Other`, which is no trouble at all to a ladder that reads a timeout off the kind.

use std::io::Write;
use std::net::TcpListener;
use std::sync::Arc;
use std::time::{Duration, Instant};

use letibot_backend::{BackendError, MessagesBackend, StreamFlow, TurnRequest};
use letibot_provider::openai::OpenAiProvider;
use letibot_provider::{Credentials, presets};
use letibot_transcript::{TranscriptItem, UserPart};

mod common;

/// What the door sends before it stops: two chunks of a three-chunk answer.
const HEAD: &str = "data: {\"choices\":[{\"delta\":{\"content\":\"Hel\"}}]}\n\n\
     data: {\"choices\":[{\"delta\":{\"content\":\"lo\"}}]}\n\n";

/// The rest of the answer, which the door never sends. It is only ever counted, so that
/// `Content-Length` promises a body longer than what goes out.
const REST: &str = "data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n\
     data: [DONE]\n\n";

/// A chat-completions door on loopback that answers with `HEAD` and then stops: `hold` keeps the
/// socket open in silence, `false` closes it under the reader. The declared `Content-Length`
/// covers the whole answer in both cases, so the silent door is one that stopped sending and not
/// one that finished.
fn door(hold: bool) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").expect("an ephemeral port");
    let url = format!(
        "http://{}/v1/chat/completions",
        listener.local_addr().unwrap()
    );
    std::thread::spawn(move || {
        for conn in listener.incoming() {
            let Ok(mut conn) = conn else { continue };
            if common::read_request(&mut conn).is_err() {
                continue;
            }
            let _ = write!(
                conn,
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\n\r\n{HEAD}",
                HEAD.len() + REST.len()
            );
            let _ = conn.flush();
            if hold {
                // Held open, and for far longer than any deadline this file sets: the DEADLINE ends
                // the round, not the socket going away under it.
                std::thread::sleep(Duration::from_secs(60));
            }
            common::finish(conn);
        }
    });
    url
}

/// The door's silence on an open stream given 600 ms and the stream's whole budget ten times that:
/// a round that ends at the first is the bound working, and one that ends at the second is the bug.
/// The gap is its own number, not the wait for the first byte's - which is the other half of what
/// this file pins.
fn provider(url: &str) -> OpenAiProvider {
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
    .with_first_byte(Duration::from_millis(600))
    .with_stream_silence(Duration::from_millis(600))
    .with_response_timeout(Duration::from_secs(30))
}

/// One round on this provider, and how long it took.
fn round_with(p: OpenAiProvider) -> (Result<(), BackendError>, Duration) {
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
    let done = p.complete(&req, &mut |_| StreamFlow::Continue).map(|_| ());
    (done, started.elapsed())
}

/// One round, and how long it took.
fn round(url: &str) -> (Result<(), BackendError>, Duration) {
    round_with(provider(url))
}

#[test]
fn a_door_that_goes_quiet_mid_stream_ends_the_round_at_its_silence_deadline() {
    let (done, took) = round(&door(true));
    let err = match done {
        Ok(()) => panic!("a door that stopped sending answered as if it had finished"),
        Err(e) => e,
    };
    assert!(
        matches!(err, BackendError::Unreachable { .. }),
        "a door that stopped sending is unreachable, not a refusal: {err:?}"
    );
    // The kind is the whole instrument downstream: `Policy::trouble` reads a `timeout` off it, and
    // a `ErrorKind::Other` is no trouble at all to the ladder or to a seat waiting on one. ureq
    // flattens its own `Error::Timeout` into `io::Error::other` on a body read, so this only holds
    // if the reader names the deadline itself.
    assert!(
        err.timed_out(),
        "the silence deadline must survive as a deadline: {err:?}"
    );
    assert!(
        took < Duration::from_secs(10),
        "a door silent mid-stream was waited out for {took:?}: the round is bounded by the \
         stream's whole budget, not by the silence deadline the door was given"
    );
    let said = err.to_string();
    assert!(
        said.contains("mid-stream") && (said.contains("quiet") || said.contains("silent")),
        "the sentence says what stopped and when it stopped: {said}"
    );
}

/// The other half of a stream that does not finish: the socket closes under the reader. That one
/// was already a failure — a half answer is not an answer — and it must stay a fast one.
#[test]
fn a_door_that_closes_the_socket_mid_stream_fails_without_waiting() {
    let (done, took) = round(&door(false));
    assert!(
        took < Duration::from_secs(10),
        "a closed socket was waited on for {took:?}"
    );
    let err = match done {
        Ok(()) => panic!("a stream that closed after a fragment was read as a finished answer"),
        Err(e) => e,
    };
    assert!(
        matches!(err, BackendError::Unreachable { .. }),
        "a fragment is not an answer: {err:?}"
    );
    assert!(
        err.to_string().contains("mid-stream") || err.to_string().contains("[DONE]"),
        "and it says where the stream ended: {err}"
    );
}

/// A door we host is given longer for its first byte by the prompt it carries, and that generosity
/// stops at the headers: a stream that went quiet mid-answer is dead at its own bound, however
/// patient the wait for its first byte was.
#[test]
fn a_generous_first_byte_does_not_widen_the_gap_bound() {
    let p = provider(&door(true))
        .with_first_byte(Duration::from_secs(30))
        .with_stream_silence(Duration::from_millis(600));
    let (done, took) = round_with(p);
    assert!(
        done.is_err(),
        "a door that stopped sending answered as if it had finished"
    );
    assert!(
        took < Duration::from_secs(10),
        "the gap bound took the 30 s first byte's number instead of its own: {took:?}"
    );
}
