//! A connection that dies without closing: no FIN, no RST, so no reset ever arrives, and the door
//! still answers its health - a router whose backend is gone looks exactly like this. On a door
//! that puts bytes on the stream while it has no answer yet, a connection from which nothing at all
//! arrives is a dead one, and it is told as lost: the ending a self door's turn is sent again on. A
//! queued request takes the sharper fact - a door that RESTATES its place owes it a byte.
//!
//! The bound is not for every door. One that never speaks before its answer is only ever silent,
//! and one that queues quietly waits as long as its queue says: the third and sixth tests.

use std::io::{Read as _, Write as _};
use std::net::TcpListener;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use letibot_backend::{BackendError, MessagesBackend as _, StreamFlow, TurnRequest};
use letibot_provider::openai::OpenAiProvider;
use letibot_provider::{Credentials, presets};
use letibot_transcript::{TranscriptItem, UserPart};

/// A held connection's silence: longer than any bound in these tests. The process ends first.
const HOLD: Duration = Duration::from_secs(120);

/// The head of a stream, sent and left open: what a door that took the request sends first.
const HEAD: &str = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n\r\n";

const ANSWER: &str = "data: {\"choices\":[{\"delta\":{\"content\":\"whole\"}}]}\n\n\
                      data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n\
                      data: [DONE]\n\n";

fn progress(processed: u32) -> String {
    format!(
        "data: {{\"prompt_progress\":{{\"total\":100,\"cache\":0,\"processed\":{processed},\
         \"time_ms\":5}}}}\n\n"
    )
}

/// What a door does with one round. The last entry repeats.
#[derive(Clone, Copy)]
enum Act {
    /// Takes the request and sends nothing at all, holding the connection open.
    Silent,
    /// The head and one progress frame, then nothing at all.
    ProgressThenSilent,
    /// The head, then a progress frame every 400 ms, then a whole answer: a door that talks while
    /// it works, which is what llama.cpp does on `return_progress`.
    Talks,
    /// The head and TWO `: queued 1/4` comments 300 ms apart, then nothing at all: a door that
    /// keeps its queued requests posted, losing the connection mid-wait.
    QueuedThenSilent,
    /// The head and ONE `: queued 1/4`, three seconds of quiet, then a whole answer: a door that
    /// queues quietly, whose wait has no bound of ours.
    QueuedOnceThenAnswer,
}

/// One door on loopback. `/health` is answered the whole time, which is what makes a silent round
/// a fact about the connection rather than about the box.
fn door(script: &'static [Act]) -> String {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/v1/chat/completions", l.local_addr().unwrap());
    let count = Arc::new(AtomicUsize::new(0));
    std::thread::spawn(move || {
        loop {
            let Ok((mut s, _)) = l.accept() else { continue };
            let mut buf = [0u8; 65536];
            let n = s.read(&mut buf).unwrap_or(0);
            if buf[..n].starts_with(b"GET ") {
                let _ = write!(
                    s,
                    "HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                );
                continue;
            }
            let i = count.fetch_add(1, Ordering::SeqCst);
            let act = script[i.min(script.len() - 1)];
            std::thread::spawn(move || match act {
                Act::Silent => std::thread::sleep(HOLD),
                Act::ProgressThenSilent => {
                    let _ = s.write_all(HEAD.as_bytes());
                    let _ = s.write_all(progress(40).as_bytes());
                    let _ = s.flush();
                    std::thread::sleep(HOLD);
                }
                Act::Talks => {
                    let _ = s.write_all(HEAD.as_bytes());
                    let _ = s.flush();
                    for processed in (40..100).step_by(20) {
                        std::thread::sleep(Duration::from_millis(400));
                        let _ = s.write_all(progress(processed).as_bytes());
                        let _ = s.flush();
                    }
                    let _ = s.write_all(ANSWER.as_bytes());
                    let _ = s.flush();
                }
                Act::QueuedThenSilent => {
                    let _ = s.write_all(HEAD.as_bytes());
                    let _ = s.flush();
                    for _ in 0..2 {
                        let _ = writeln!(s, ": queued 1/4");
                        let _ = s.flush();
                        std::thread::sleep(Duration::from_millis(300));
                    }
                    std::thread::sleep(HOLD);
                }
                Act::QueuedOnceThenAnswer => {
                    let _ = s.write_all(HEAD.as_bytes());
                    let _ = writeln!(s, ": queued 1/4");
                    let _ = s.flush();
                    std::thread::sleep(Duration::from_secs(3));
                    let _ = s.write_all(ANSWER.as_bytes());
                    let _ = s.flush();
                }
            });
        }
    });
    url
}

fn round(
    url: &str,
    first_byte: Duration,
    dead: Duration,
) -> (Result<String, BackendError>, Duration) {
    let p = OpenAiProvider::new(
        &presets::DEEPSEEK,
        Some("deepseek-chat"),
        Credentials {
            key: "sk-test".into(),
            from: "test".into(),
            prices: Default::default(),
            url: Some(url.into()),
        },
    )
    .with_catalogue(Arc::new(letibot_provider::catalogue::Catalogue::default()))
    .with_self_hosted(true)
    .with_first_byte(first_byte)
    .with_stream_silence(Duration::from_secs(30))
    .with_response_timeout(Duration::from_secs(60))
    .with_dead_connection(dead);
    let items = [TranscriptItem::User {
        speaker: Default::default(),
        parts: vec![UserPart::Text { text: "hi".into() }],
    }];
    let req = TurnRequest {
        system: "",
        tools_json: &[],
        items: &items,
        tail: &[],
        max_output_tokens: Some(64),
        thinking: None,
        json: false,
    };
    let began = Instant::now();
    let out = p.complete(&req, &mut |_| StreamFlow::Continue);
    (out.map(|c| c.text), began.elapsed())
}

fn is_lost(e: &BackendError) -> bool {
    matches!(e, BackendError::Unreachable { kind: Some(k), .. }
        if letibot_provider::queue_position::is_lost(*k))
}

/// The door is up, its health answers, and the connection carries nothing. The round that
/// established the door as one that talks while it works is what makes this knowable.
#[test]
fn a_connection_that_went_silent_before_its_first_byte_is_cut() {
    let url = door(&[Act::Talks, Act::Silent]);
    let (out, _) = round(&url, Duration::from_secs(30), Duration::from_secs(2));
    assert_eq!(out.expect("the round that talks, answers"), "whole");
    let (out, took) = round(&url, Duration::from_secs(30), Duration::from_secs(2));
    let e = out.expect_err("nothing came back on the dead connection");
    assert!(is_lost(&e), "{e}");
    assert!(took < Duration::from_secs(8), "cut only after {took:?}");
}

/// The bound counts bytes, not answers: a door that keeps talking while it works is never cut,
/// however long its answer takes to start.
#[test]
fn a_door_that_keeps_talking_while_it_works_is_not_cut() {
    let (out, took) = round(
        &door(&[Act::Talks]),
        Duration::from_secs(30),
        Duration::from_secs(2),
    );
    assert_eq!(out.expect("the slow door answers"), "whole");
    assert!(took < Duration::from_secs(20), "{took:?}");
}

/// A door nobody has heard put a byte on the stream while it has no answer is only ever silent:
/// its silence proves nothing, and the first byte's own deadline stays the judge. This is the
/// long prefill the tree waits out on purpose.
#[test]
fn a_door_nobody_heard_while_it_works_keeps_its_first_byte_deadline() {
    let (out, took) = round(
        &door(&[Act::Silent]),
        Duration::from_secs(3),
        Duration::from_secs(1),
    );
    let e = out.expect_err("nothing came back");
    assert!(!is_lost(&e), "{e}");
    assert!(took >= Duration::from_secs(3), "{took:?}");
}

/// The head arrived and one progress frame with it, then the connection said nothing at all: the
/// byte that proves the door talks while it works is also the byte that makes its silence mean
/// something, so the cut comes in this round and not at the stream's silence bound.
#[test]
fn a_connection_that_went_silent_after_its_progress_frame_is_cut() {
    let (out, took) = round(
        &door(&[Act::ProgressThenSilent]),
        Duration::from_secs(30),
        Duration::from_secs(2),
    );
    let e = out.expect_err("the stream stopped after one frame");
    assert!(is_lost(&e), "{e}");
    assert!(took < Duration::from_secs(8), "cut only after {took:?}");
}

/// A queued request is silent by design, so what binds it is the RESTATEMENT: a door that has said
/// its place twice keeps its queued streams posted, and one that then stops sending anything has
/// lost the connection. Told as lost, with the queue in the sentence, so the turn goes out again.
#[test]
fn a_queued_connection_that_stopped_restating_its_place_is_cut() {
    let (out, took) = round(
        &door(&[Act::QueuedThenSilent]),
        Duration::from_secs(30),
        Duration::from_secs(2),
    );
    let e = out.expect_err("the queue went silent");
    assert!(is_lost(&e), "{e}");
    assert!(
        format!("{e}").contains("queue"),
        "a cut in the queue says so: {e}"
    );
    assert!(took < Duration::from_secs(8), "cut only after {took:?}");
}

/// The other half of the same fact: a door that states its place once and waits quietly keeps the
/// queue wait, which has no bound of ours. Three quiet seconds on a one-second bound must not cut
/// it, or every long line at a quiet door would be resent from the start.
#[test]
fn a_queued_door_that_never_restated_its_place_keeps_the_queue_wait() {
    let (out, took) = round(
        &door(&[Act::QueuedOnceThenAnswer]),
        Duration::from_secs(30),
        Duration::from_secs(1),
    );
    assert_eq!(out.expect("the quiet queue answers"), "whole");
    assert!(took >= Duration::from_secs(3), "{took:?}");
}
