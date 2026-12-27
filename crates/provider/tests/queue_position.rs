//! A door that reports where a request stands in its own queue. A moving line is waited for past
//! every deadline, a still one is reported as a stall and not sent again, and a door that says
//! none of it is read exactly as before.

use std::io::Write;
use std::net::TcpListener;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use letibot_backend::{BackendError, MessagesBackend, StreamFlow, TurnRequest};
use letibot_provider::openai::{Heard, OpenAiProvider};
use letibot_provider::queue_position as qp;
use letibot_provider::{Credentials, presets};
use letibot_transcript::{TranscriptItem, UserPart};

mod common;

#[derive(Clone, Copy)]
enum Step {
    Line(&'static str),
    Sleep(u64),
    /// `: queued <p>/<d>` for p from `from` down to 1, `every` ms apart.
    Moving {
        from: u64,
        depth: u64,
        every: u64,
    },
    /// The same comment `times` times, `every` ms apart: a line that never moves.
    Frozen {
        line: &'static str,
        times: u32,
        every: u64,
    },
}

const ANSWER: &[Step] = &[
    Step::Line("data: {\"choices\":[{\"delta\":{\"content\":\"hello\"}}]}"),
    Step::Line(""),
    Step::Line(
        "data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}],\"timings\":{\"queued_ms\":2500}}",
    ),
    Step::Line(""),
    Step::Line("data: [DONE]"),
    Step::Line(""),
];

struct Door {
    url: String,
    requests: Arc<AtomicU64>,
    /// Each request's head and body, lower-cased head.
    sent: Arc<Mutex<Vec<(String, String)>>>,
}

/// A loopback door that answers every request with `headers`, then plays `script`, then `tail`.
fn door(headers: &'static str, script: Vec<Step>, tail: &'static [Step]) -> Door {
    let listener = TcpListener::bind("127.0.0.1:0").expect("an ephemeral port");
    let url = format!(
        "http://{}/v1/chat/completions",
        listener.local_addr().unwrap()
    );
    let requests = Arc::new(AtomicU64::new(0));
    let seen = requests.clone();
    let sent: Arc<Mutex<Vec<(String, String)>>> = Default::default();
    let log = sent.clone();
    std::thread::spawn(move || {
        for conn in listener.incoming() {
            let Ok(mut conn) = conn else { continue };
            let Ok(req) = common::read_request(&mut conn) else {
                continue;
            };
            log.lock().unwrap().push((
                req.head.to_ascii_lowercase(),
                String::from_utf8_lossy(&req.body).into_owned(),
            ));
            seen.fetch_add(1, Ordering::SeqCst);
            let script = script.clone();
            std::thread::spawn(move || {
                let _ = write!(
                    conn,
                    "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n{headers}\
                     Connection: close\r\n\r\n"
                );
                let _ = conn.flush();
                let mut say = |l: &str| {
                    let _ = writeln!(conn, "{l}");
                    let _ = conn.flush();
                };
                for s in script.iter().chain(tail.iter()) {
                    match *s {
                        Step::Line(l) => say(l),
                        Step::Sleep(ms) => std::thread::sleep(Duration::from_millis(ms)),
                        Step::Moving { from, depth, every } => {
                            for p in (1..=from).rev() {
                                say(&format!(": queued {p}/{depth}"));
                                std::thread::sleep(Duration::from_millis(every));
                            }
                        }
                        Step::Frozen { line, times, every } => {
                            for _ in 0..times {
                                say(line);
                                std::thread::sleep(Duration::from_millis(every));
                            }
                        }
                    }
                }
                common::finish(conn);
            });
        }
    });
    Door {
        url,
        requests,
        sent,
    }
}

type Said = Arc<Mutex<Vec<Heard>>>;

/// Every deadline short, so a test that passes has waited past all of them.
fn provider(url: &str, said: &Said) -> OpenAiProvider {
    let sink = said.clone();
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
    .with_catalogue(Arc::new(letibot_provider::catalogue::Catalogue::default()))
    .with_notes(Arc::new(move |h, _| sink.lock().unwrap().push(h)))
    .with_first_byte(Duration::from_millis(400))
    .with_stream_silence(Duration::from_millis(800))
    .with_response_timeout(Duration::from_millis(1_000))
    .with_queue_stall(Duration::from_millis(700))
}

fn round(p: &OpenAiProvider) -> (Result<String, BackendError>, Duration) {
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

fn lines(said: &Said) -> Vec<String> {
    said.lock()
        .unwrap()
        .iter()
        .filter_map(|h| match h {
            Heard::Queue(p) => Some(p.seen.said()),
            _ => None,
        })
        .collect()
}

fn report(said: &Said) -> qp::Report {
    let all = said.lock().unwrap();
    let mut r = all.iter().filter_map(|h| match h {
        Heard::QueueWait(r) => Some(r.clone()),
        _ => None,
    });
    let one = r.next().expect("a queue wait leaves one report");
    assert!(r.next().is_none(), "one report per request");
    one
}

const ADMITTED: &str = "X-Llama-Queue-Position: 6\r\nX-Llama-Queue-Depth: 6\r\n";

#[test]
fn a_long_queue_that_keeps_moving_is_waited_out_and_sent_once() {
    // Three seconds in line: past the first byte, the stall bound and the answer's own budget.
    let d = door(
        ADMITTED,
        vec![
            Step::Moving {
                from: 6,
                depth: 6,
                every: 500,
            },
            Step::Line(": seated"),
        ],
        ANSWER,
    );
    let said = Said::default();
    let (done, took) = round(&provider(&d.url, &said));
    assert_eq!(
        done.expect("a moving queue is waited for"),
        "hello",
        "after {took:?}"
    );
    assert!(took >= Duration::from_millis(2_500), "{took:?}");
    assert_eq!(d.requests.load(Ordering::SeqCst), 1, "never sent again");
    // The server gives the early head and its comments only to a request that asks for SSE.
    let (head, body) = d.sent.lock().unwrap()[0].clone();
    assert!(head.contains("\r\naccept: text/event-stream\r\n"), "{head}");
    assert!(body.contains("\"stream\":true"), "{body}");
    let l = lines(&said);
    assert_eq!(
        l.first().map(String::as_str),
        Some("queued #6 of 6"),
        "{l:?}"
    );
    assert!(l.contains(&"queued #1 of 6".to_string()), "{l:?}");
    assert_eq!(l.last().map(String::as_str), Some("seated"), "{l:?}");
    let r = report(&said);
    assert_eq!(r.outcome, "answered");
    assert_eq!(r.max_position, 6);
    assert!(r.queued_ms >= 2_500, "{r:?}");
    assert!(r.seat_ms.is_some(), "{r:?}");
    assert_eq!(r.server_queued_ms, Some(2_500));
}

#[test]
fn a_frozen_position_is_a_stall_after_its_bound_and_not_a_timeout() {
    let d = door(
        ADMITTED,
        vec![Step::Frozen {
            line: ": queued 3/9",
            times: 40,
            every: 150,
        }],
        ANSWER,
    );
    let said = Said::default();
    let (done, took) = round(&provider(&d.url, &said));
    let err = done.expect_err("a queue that never moves is not waited on for ever");
    match &err {
        BackendError::Unreachable {
            kind: Some(k),
            message,
        } => {
            assert!(qp::is_stall(*k), "{err:?}");
            assert!(message.contains("#3 of 9"), "{message}");
        }
        other => panic!("a stall is its own kind: {other:?}"),
    }
    assert!(
        !err.timed_out(),
        "a timeout is re-sent by the ladder: {err:?}"
    );
    assert!(took >= Duration::from_millis(700), "{took:?}");
    assert!(took < Duration::from_secs(4), "{took:?}");
    assert_eq!(d.requests.load(Ordering::SeqCst), 1);
    assert_eq!(report(&said).outcome, "stalled");
}

#[test]
fn restoring_progress_is_said_and_counts_as_movement() {
    let d = door(
        "X-Llama-Queue-Position: 1\r\nX-Llama-Queue-Depth: 1\r\n",
        vec![
            Step::Line(": restoring disk 41000/137000 tokens"),
            Step::Sleep(500),
            Step::Line(": restoring disk 90000/137000 tokens"),
            Step::Sleep(500),
            Step::Line(": restoring disk 137000/137000 tokens"),
            Step::Sleep(500),
            Step::Line(": seated"),
        ],
        ANSWER,
    );
    let said = Said::default();
    let (done, _) = round(&provider(&d.url, &said));
    assert_eq!(done.expect("a restore that moves is waited for"), "hello");
    let l = lines(&said);
    assert!(
        l.contains(&"restoring 41k/137k tokens".to_string()),
        "{l:?}"
    );
    assert!(
        l.contains(&"restoring 90k/137k tokens".to_string()),
        "{l:?}"
    );
    let r = report(&said);
    assert!(r.restore_ms >= 1_000, "{r:?}");
    assert_eq!(r.tier.as_deref(), Some("disk"));
}

#[test]
fn a_seated_request_is_held_to_the_streams_silence_again() {
    let d = door(
        ADMITTED,
        vec![
            Step::Line(": seated"),
            Step::Frozen {
                line: ": seated",
                times: 40,
                every: 100,
            },
        ],
        ANSWER,
    );
    let said = Said::default();
    let (done, took) = round(&provider(&d.url, &said));
    let err = done.expect_err("a seat restated with no answer is a silent stream");
    assert!(err.timed_out(), "{err:?}");
    assert!(took < Duration::from_secs(3), "{took:?}");
}

#[test]
fn a_door_that_says_nothing_of_its_queue_is_read_as_before() {
    // Data for three seconds against a one second answer budget: the budget still ends it.
    let d = door(
        "",
        vec![Step::Frozen {
            line: "data: {\"choices\":[{\"delta\":{\"content\":\"a\"}}]}\n",
            times: 30,
            every: 100,
        }],
        ANSWER,
    );
    let said = Said::default();
    let (done, took) = round(&provider(&d.url, &said));
    let err = done.expect_err("the answer budget still holds without queue signals");
    match &err {
        BackendError::Unreachable { kind, message } => {
            assert!(!kind.is_some_and(qp::is_stall), "{err:?}");
            assert!(message.contains("mid-stream"), "{message}");
        }
        other => panic!("{other:?}"),
    }
    assert!(took < Duration::from_millis(2_000), "{took:?}");
    assert!(
        said.lock().unwrap().is_empty(),
        "nothing to say about a queue"
    );
    // And silence right after the head is today's silence bound, as a timeout.
    let quiet = door("", vec![Step::Sleep(5_000)], ANSWER);
    let (done, took) = round(&provider(&quiet.url, &said));
    let err = done.expect_err("a silent stream");
    assert!(err.timed_out(), "{err:?}");
    assert!(took < Duration::from_secs(3), "{took:?}");
    assert_eq!(quiet.requests.load(Ordering::SeqCst), 1);
}

#[test]
fn an_error_event_after_the_early_head_is_the_refusal_the_status_would_have_been() {
    let d = door(
        ADMITTED,
        vec![
            Step::Line(": queued 2/6"),
            Step::Line("event: error"),
            Step::Line(
                "data: {\"error\":{\"code\":503,\"message\":\"Loading model\",\"type\":\"unavailable_error\"}}",
            ),
            Step::Line(""),
        ],
        &[],
    );
    let said = Said::default();
    let (done, _) = round(&provider(&d.url, &said));
    match done {
        Err(BackendError::Refused { status, body, .. }) => {
            assert_eq!(status, 503);
            assert!(body.contains("Loading model"), "{body}");
        }
        other => panic!("an error event is the door's refusal: {other:?}"),
    }
    assert_eq!(d.requests.load(Ordering::SeqCst), 1);
}

/// How a door loses a request it had queued.
#[derive(Clone, Copy, Debug)]
enum Cut {
    /// A FIN with the stream's ending missing.
    Eof,
    /// A FIN inside a body whose length was promised.
    Truncated,
    /// A RST.
    Reset,
    /// An error event carrying a 5xx and no words.
    Event502,
    /// The status line itself, with an empty body.
    Status502,
}

/// A door that queues every request at #2 of 3 and then loses it.
fn cutting_door(cut: Cut) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").expect("an ephemeral port");
    let url = format!(
        "http://{}/v1/chat/completions",
        listener.local_addr().unwrap()
    );
    std::thread::spawn(move || {
        for conn in listener.incoming() {
            let Ok(mut conn) = conn else { continue };
            if matches!(cut, Cut::Reset) {
                // Request bytes left unread make the close a RST.
                let _ = std::io::Read::read(&mut conn, &mut [0u8; 16]);
            } else if common::read_request(&mut conn).is_err() {
                continue;
            }
            if matches!(cut, Cut::Status502) {
                let _ = write!(
                    conn,
                    "HTTP/1.1 502 Bad Gateway\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                );
                common::finish(conn);
                continue;
            }
            let length = match cut {
                Cut::Truncated => "Content-Length: 100000\r\n",
                _ => "",
            };
            let _ = write!(
                conn,
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n{length}\
                 X-Llama-Queue-Position: 2\r\nX-Llama-Queue-Depth: 3\r\n\
                 Connection: close\r\n\r\n: queued 2/3\n"
            );
            let _ = conn.flush();
            // The client reads the place before the connection goes.
            std::thread::sleep(Duration::from_millis(200));
            if matches!(cut, Cut::Event502) {
                let _ = write!(
                    conn,
                    "event: error\ndata: {{\"error\":{{\"code\":502}}}}\n\n"
                );
            }
            if !matches!(cut, Cut::Reset) {
                common::finish(conn);
            }
        }
    });
    url
}

#[test]
fn a_connection_cut_while_queued_is_a_failure_to_retry_and_not_a_stall() {
    for cut in [Cut::Eof, Cut::Truncated, Cut::Reset] {
        let said = Said::default();
        let (done, _) = round(&provider(&cutting_door(cut), &said));
        let err = done.expect_err("a cut request has no answer");
        match &err {
            BackendError::Unreachable { kind, message } => {
                assert!(!kind.is_some_and(qp::is_stall), "{cut:?}: {err:?}");
                assert!(!message.contains("nothing moved"), "{cut:?}: {message}");
                assert!(
                    message.contains("cut while the request was queued #2 of 3"),
                    "{cut:?}: {message}"
                );
            }
            other => panic!("{cut:?}: a cut is a transport failure: {other:?}"),
        }
        assert!(!err.timed_out(), "{cut:?}: {err:?}");
        assert_eq!(report(&said).outcome, "failed", "{cut:?}");
    }
}

#[test]
fn a_5xx_with_no_words_for_a_queued_request_keeps_its_status() {
    for cut in [Cut::Event502, Cut::Status502] {
        let (done, _) = round(&provider(&cutting_door(cut), &Said::default()));
        match done {
            Err(BackendError::Refused { status, .. }) => assert_eq!(status, 502, "{cut:?}"),
            other => panic!("{cut:?}: the ladder re-sends a 502 by its status: {other:?}"),
        }
    }
}

#[test]
fn a_stall_bound_below_the_first_byte_is_raised_to_it() {
    // Still for 1.2 s: past the 300 ms stall bound, inside the 2.5 s first byte.
    let d = door(
        ADMITTED,
        vec![
            Step::Frozen {
                line: ": queued 1/18",
                times: 12,
                every: 100,
            },
            Step::Line(": seated"),
        ],
        ANSWER,
    );
    let said = Said::default();
    let p = provider(&d.url, &said)
        .with_first_byte(Duration::from_millis(2_500))
        .with_response_timeout(Duration::from_millis(5_000))
        .with_queue_stall(Duration::from_millis(300));
    let (done, took) = round(&p);
    assert_eq!(
        done.expect("a queue head waits for its slot"),
        "hello",
        "after {took:?}"
    );
    assert_eq!(d.requests.load(Ordering::SeqCst), 1);
}

#[test]
fn a_queued_socket_with_no_bytes_is_held_to_the_stall_bound_and_not_the_streams_silence() {
    let quiet = |ms| vec![Step::Line(": queued 21/21"), Step::Sleep(ms)];
    let with = |url: &str, said: &Said| {
        provider(url, said)
            .with_stream_silence(Duration::from_millis(300))
            .with_queue_stall(Duration::from_millis(1_500))
    };
    // Quiet for 900 ms, three silences: answered once the seat comes.
    let mut script = quiet(900);
    script.push(Step::Line(": seated"));
    let d = door(ADMITTED, script, ANSWER);
    let (done, took) = round(&with(&d.url, &Said::default()));
    assert_eq!(
        done.expect("a quiet queue is waited for"),
        "hello",
        "{took:?}"
    );
    // Quiet past the stall bound: a stall, at the bound.
    let d = door(ADMITTED, quiet(6_000), ANSWER);
    let said = Said::default();
    let (done, took) = round(&with(&d.url, &said));
    match done {
        Err(BackendError::Unreachable { kind: Some(k), .. }) if qp::is_stall(k) => {}
        other => panic!("a queue still past its bound is a stall: {other:?}"),
    }
    assert!(took >= Duration::from_millis(1_500), "{took:?}");
    assert!(took < Duration::from_secs(4), "{took:?}");
    assert_eq!(report(&said).outcome, "stalled");
}

#[test]
fn a_stall_counts_from_the_last_movement() {
    let d = door(
        ADMITTED,
        vec![
            Step::Moving {
                from: 6,
                depth: 6,
                every: 300,
            },
            Step::Frozen {
                line: ": queued 1/6",
                times: 60,
                every: 100,
            },
        ],
        ANSWER,
    );
    let p = provider(&d.url, &Said::default()).with_queue_stall(Duration::from_millis(1_200));
    let (done, took) = round(&p);
    let err = done.expect_err("the line stopped at #1").to_string();
    // #1 is reached at 1.5 s, so the stall comes at 2.7 s and counts only the last 1.2 s.
    assert!(took >= Duration::from_millis(2_600), "{took:?}");
    assert!(err.contains("nothing moved for 1s"), "{err}");
}
