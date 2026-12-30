//! A door that reports where a request stands in its own queue. The line is waited for past every
//! deadline, moving or still, and a door that says none of it is read exactly as before.

use std::io::Write;
use std::net::TcpListener;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use letibot_backend::{BackendError, Delta, MessagesBackend, StreamFlow, TurnRequest};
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
    /// Every ROUND the door took: a chat request. A health probe, a property read and an estimate
    /// ask are reads, not rounds, and are not counted.
    requests: Arc<AtomicU64>,
    /// Each request's head and body, lower-cased head.
    sent: Arc<Mutex<Vec<(String, String)>>>,
    /// What `/health` answers. A probe is not counted as a request.
    healthy: Arc<AtomicBool>,
    /// Every `GET /sched/eta`, in order, with when it came. A read, not a round: it is not
    /// counted as a request.
    eta_asks: Arc<Mutex<Vec<EtaAsk>>>,
    /// Whether the door has the route at all. `false` answers 404, which is how a door that has
    /// never learned this endpoint says so.
    has_eta: Arc<AtomicBool>,
    /// What the route answers with, in ms, until it moves: `eta_moves_after_the_second_ask` is how
    /// a test moves it.
    eta_next: Arc<Mutex<u64>>,
}

/// One `GET /sched/eta`: the path it carried (query included) and ms since the first ask.
#[derive(Debug, Clone)]
struct EtaAsk {
    at_ms: u64,
    path: String,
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
    let healthy = Arc::new(AtomicBool::new(true));
    let health = healthy.clone();
    let eta_asks: Arc<Mutex<Vec<EtaAsk>>> = Default::default();
    let asks = eta_asks.clone();
    let has_eta = Arc::new(AtomicBool::new(true));
    let gate = has_eta.clone();
    // The number the route answers with, and what it moves to: a door nobody moved answers every
    // ask the same.
    let eta = Arc::new(Mutex::new(12_000_u64));
    let eta_next: Arc<Mutex<u64>> = Arc::new(Mutex::new(12_000_u64));
    let next = eta_next.clone();
    let since = std::time::Instant::now();
    std::thread::spawn(move || {
        for conn in listener.incoming() {
            let Ok(mut conn) = conn else { continue };
            let Ok(req) = common::read_request(&mut conn) else {
                continue;
            };
            if req.path() == "/health" {
                let status = match health.load(Ordering::SeqCst) {
                    true => "200 OK",
                    false => "503 Service Unavailable",
                };
                let _ = write!(
                    conn,
                    "HTTP/1.1 {status}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                );
                common::finish(conn);
                continue;
            }
            if req.path().starts_with("/sched/eta") {
                let n = {
                    let mut a = asks.lock().unwrap();
                    a.push(EtaAsk {
                        at_ms: since.elapsed().as_millis() as u64,
                        path: req.path().to_string(),
                    });
                    a.len()
                };
                // A door whose estimate has moved answers the next ask with the new number.
                if n >= 2 {
                    *eta.lock().unwrap() = *next.lock().unwrap();
                }
                let ms = *eta.lock().unwrap();
                let body = match gate.load(Ordering::SeqCst) {
                    true => format!(
                        "{{\"known\":true,\"eta_ms\":{ms},\"wait_ms\":{ms},\"wait_seat_ms\":{ms},\
                         \"wait_cells_ms\":0,\"restore_ms\":0,\"prefill_ms\":0,\"fixed_ms\":385,\
                         \"ahead\":2,\"n\":0,\"d\":0,\"src\":\"none\",\"seats\":6,\"running\":5,\
                         \"waiting\":2,\"gate\":0,\"cells_free\":166369,\"prefill_tps\":560.5,\
                         \"restore_tps\":68312.4,\"turn_ms\":73761,\"age_ms\":102}}"
                    ),
                    false => "{{\"error\":{{\"message\":\"File Not Found\"}}}}".to_string(),
                };
                let status = match gate.load(Ordering::SeqCst) {
                    true => "200 OK",
                    false => "404 Not Found",
                };
                let _ = write!(
                    conn,
                    "HTTP/1.1 {status}\r\nContent-Type: application/json\r\n\
                     Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                common::finish(conn);
                continue;
            }
            // A door we host reads its properties before it is sent anything: `GET /props`. A read,
            // like the health probe, and not a round. Nothing in it enables delta turns.
            if req.path().starts_with("/props") {
                let body = "{}";
                let _ = write!(
                    conn,
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\n\
                     Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                common::finish(conn);
                continue;
            }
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
        healthy,
        eta_asks,
        has_eta,
        eta_next,
    }
}

impl Door {
    /// The door has no `GET /sched/eta`: it answers 404, as a server that never learned the
    /// endpoint does.
    fn without_eta_route(&self) {
        self.has_eta.store(false, Ordering::SeqCst);
    }

    /// Every ask the door saw, in order.
    fn eta_asks(&self) -> Vec<EtaAsk> {
        self.eta_asks.lock().unwrap().clone()
    }

    /// The request line of every round the door took: what a `never sent again` failure has to
    /// name, since a retried round and a stray request look the same as a count.
    fn sent_heads(&self) -> Vec<String> {
        self.sent
            .lock()
            .unwrap()
            .iter()
            .map(|(head, _)| head.lines().next().unwrap_or("").to_string())
            .collect()
    }

    /// The door's own estimate moves to `ms` between its second and third ask: the number a head
    /// must be told twice, because it changed.
    fn eta_moves_after_the_second_ask(&self, ms: u64) {
        *self.eta_next.lock().unwrap() = ms;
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
}

/// One round, with the caller's own answer at every beat the door gives it.
fn round_answered(
    p: &OpenAiProvider,
    on_delta: &mut dyn FnMut(&Delta) -> StreamFlow,
) -> (Result<String, BackendError>, Duration) {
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
    let done = p.complete(&req, on_delta).map(|c| c.text);
    (done, started.elapsed())
}

fn round(p: &OpenAiProvider) -> (Result<String, BackendError>, Duration) {
    round_answered(p, &mut |_| StreamFlow::Continue)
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

/// The estimate each place carried, in the order the door said them.
fn etas(said: &Said) -> Vec<Option<u64>> {
    said.lock()
        .unwrap()
        .iter()
        .filter_map(|h| match h {
            Heard::Queue(p) => match p.seen {
                qp::Seen::Queued { eta_ms, .. } => Some(eta_ms),
                _ => None,
            },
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
    // Three seconds in line: past the first byte, the silence bound and the answer's own budget.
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
fn a_position_that_stands_still_is_waited_out_and_sent_once() {
    // Four seconds at one place: past every deadline this provider has.
    let d = door(
        ADMITTED,
        vec![
            Step::Frozen {
                line: ": queued 3/9",
                times: 40,
                every: 100,
            },
            Step::Line(": seated"),
        ],
        ANSWER,
    );
    let said = Said::default();
    let (done, took) = round(&provider(&d.url, &said));
    assert_eq!(done.expect("a still queue is waited for"), "hello");
    assert!(took >= Duration::from_secs(4), "{took:?}");
    assert_eq!(d.requests.load(Ordering::SeqCst), 1);
    assert_eq!(report(&said).outcome, "answered");
}

/// A door we host that answers `GET /sched/eta` is asked while the request stands in its line, and
/// the estimate rides to the head with the place it belongs to. One ask at a time, the next no
/// sooner than `ETA_ASK`, and the wait itself is still waited out.
#[test]
fn the_door_is_asked_how_long_the_wait_runs_while_the_request_stands_in_its_line() {
    // Six seconds at one place, 100 ms beats: the ask's own bound is what paces the reads.
    let d = door(
        ADMITTED,
        vec![
            Step::Frozen {
                line: ": queued 3/9",
                times: 60,
                every: 100,
            },
            Step::Line(": seated"),
        ],
        ANSWER,
    );
    let said = Said::default();
    let (done, took) = round(&provider(&d.url, &said).with_self_hosted(true));
    assert_eq!(
        done.expect("a wait with an estimate is still a wait"),
        "hello"
    );
    assert!(took >= Duration::from_secs(6), "{took:?}");
    assert_eq!(
        d.requests.load(Ordering::SeqCst),
        1,
        "never sent again: {:?}",
        d.sent_heads()
    );
    let asks = d.eta_asks();
    assert!(!asks.is_empty(), "a door we host is asked for its estimate");
    // The ask names the prompt the wait should be estimated for, in tokens.
    assert!(asks[0].path.starts_with("/sched/eta?n="), "{asks:?}");
    for pair in asks.windows(2) {
        assert!(
            pair[1].at_ms.saturating_sub(pair[0].at_ms) >= 2_700,
            "one ask per few seconds, not one per beat: {asks:?}"
        );
    }
    assert!(asks.len() <= 4, "{asks:?} in {took:?}");
    let e = etas(&said);
    assert!(
        e.contains(&Some(12_000)),
        "the door's number reached the head: {e:?}"
    );
    assert!(
        lines(&said).contains(&"queued #3 of 9".to_string()),
        "the place still reads as it did: {:?}",
        lines(&said)
    );
}

/// A door with no such route answers 404, and that is a fact about the door: asked once, it is not
/// asked again for the rest of the process, whatever the waits.
#[test]
fn a_door_with_no_eta_route_is_asked_once_and_never_again() {
    let d = door(
        ADMITTED,
        vec![
            Step::Frozen {
                line: ": queued 3/9",
                times: 20,
                every: 100,
            },
            Step::Line(": seated"),
        ],
        ANSWER,
    );
    d.without_eta_route();
    let said = Said::default();
    let p = provider(&d.url, &said).with_self_hosted(true);
    for _ in 0..2 {
        let (done, _) = round(&p);
        assert_eq!(
            done.expect("a queue that estimates nothing is still a queue"),
            "hello"
        );
    }
    assert_eq!(
        d.eta_asks().len(),
        1,
        "the 404 stands for the process: {:?}",
        d.eta_asks()
    );
    assert!(
        etas(&said).iter().all(|e| e.is_none()),
        "no estimate is invented: {:?}",
        etas(&said)
    );
}

/// A door that puts the estimate on the queued comment it already sends is never asked: nothing is
/// polled, and the number arrives with every restatement of the place. The spelling is the server's
/// own (`server-context.cpp`, s9).
#[test]
fn a_door_that_says_the_estimate_on_its_queued_line_is_never_asked() {
    let d = door(
        ADMITTED,
        vec![
            Step::Frozen {
                line: ": queued 3/9 eta_ms=12000",
                times: 20,
                every: 100,
            },
            Step::Line(": seated"),
        ],
        ANSWER,
    );
    let said = Said::default();
    let (done, _) = round(&provider(&d.url, &said).with_self_hosted(true));
    assert_eq!(done.expect("the line carries the estimate"), "hello");
    assert!(
        d.eta_asks().is_empty(),
        "the line it already sends carries it: {:?}",
        d.eta_asks()
    );
    let e = etas(&said);
    assert_eq!(e.first().copied(), Some(None), "the headers say a place");
    assert!(
        e.iter().skip(1).all(|e| *e == Some(12_000)),
        "and every comment the estimate: {e:?}"
    );
}

/// `-1` is the door's word for "I have no estimate", so its comment is not an answer: the fallback
/// ask stays on, and the number it brings is what reaches the head. A minus one never does.
#[test]
fn a_door_that_says_minus_one_on_its_line_is_still_asked_for_its_estimate() {
    let d = door(
        ADMITTED,
        vec![
            Step::Frozen {
                line: ": queued 3/9 eta_ms=-1",
                times: 40,
                every: 100,
            },
            Step::Line(": seated"),
        ],
        ANSWER,
    );
    let said = Said::default();
    let (done, _) = round(&provider(&d.url, &said).with_self_hosted(true));
    assert_eq!(
        done.expect("a door that guesses nothing is still a queue"),
        "hello"
    );
    assert!(
        !d.eta_asks().is_empty(),
        "a comment that says nothing does not switch the ask off: {:?}",
        d.eta_asks()
    );
    let e = etas(&said);
    assert!(
        e.contains(&Some(12_000)),
        "the asked number reached the head: {e:?}"
    );
    assert!(
        e.iter().all(|e| e.is_none() || *e == Some(12_000)),
        "a door's minus one is never a wait: {e:?}"
    );
}

/// The door's own number moving while the request stands in the line is a fact twice told: one ask
/// per `ETA_ASK`, and the head hears the first number and the moved one.
#[test]
fn the_doors_estimate_moving_while_the_request_waits_is_told_again() {
    let d = door(
        ADMITTED,
        vec![
            Step::Frozen {
                line: ": queued 3/9",
                times: 50,
                every: 100,
            },
            Step::Line(": seated"),
        ],
        ANSWER,
    );
    d.eta_moves_after_the_second_ask(45_000);
    let said = Said::default();
    let (done, _) = round(&provider(&d.url, &said).with_self_hosted(true));
    assert_eq!(
        done.expect("a wait whose estimate moves is still a wait"),
        "hello"
    );
    let asks = d.eta_asks();
    assert!(asks.len() >= 2, "the ask runs on its own beat: {asks:?}");
    let e = etas(&said);
    assert!(
        e.contains(&Some(12_000)),
        "the first number reached the head: {e:?}"
    );
    assert!(e.contains(&Some(45_000)), "and so did the moved one: {e:?}");
}

/// A door that is in its queue says so constantly, and the caller is still asked whether to stop.
/// A `now` model switch IS that ask: not asked, the round sits in the line the switch was meant to
/// take it out of until that line drains.
#[test]
fn a_stop_is_heard_while_the_door_restates_its_place() {
    // One place restated every 100 ms for six seconds: the door speaks the whole time and answers
    // nothing, so the only silence in this round is the answer's.
    let d = door(
        ADMITTED,
        vec![
            Step::Frozen {
                line: ": queued 3/9",
                times: 60,
                every: 100,
            },
            Step::Line(": seated"),
        ],
        ANSWER,
    );
    let said = Said::default();
    // From the moment the door says the request stands in its line the caller's answer is STOP. The
    // POST half has its own beats, covered elsewhere; what is in question is the wait for a seat.
    let in_line: Arc<AtomicBool> = Default::default();
    let told = in_line.clone();
    let sink = said.clone();
    let p = provider(&d.url, &said).with_notes(Arc::new(move |h, _| {
        if matches!(h, Heard::Queue(_)) {
            told.store(true, Ordering::SeqCst);
        }
        sink.lock().unwrap().push(h);
    }));
    let asked = Arc::new(AtomicU64::new(0));
    let counted = asked.clone();
    let (done, took) = round_answered(&p, &mut |_| {
        if !in_line.load(Ordering::SeqCst) {
            return StreamFlow::Continue;
        }
        counted.fetch_add(1, Ordering::SeqCst);
        StreamFlow::Stop
    });
    let err = done.expect_err("the caller said stop while the door was still in its line");
    assert!(matches!(err, BackendError::Aborted), "{err:?}");
    assert!(
        took < Duration::from_secs(2),
        "the stop is heard in the queue, not when the door seats the request: {took:?}"
    );
    assert!(
        asked.load(Ordering::SeqCst) >= 1,
        "the caller is asked while the door restates its place"
    );
    assert_eq!(
        d.requests.load(Ordering::SeqCst),
        1,
        "the round was not sent again"
    );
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
    // Three seconds of keepalives against a one second answer budget: the budget still ends it.
    let d = door(
        "",
        vec![Step::Frozen {
            line: ": keep-alive",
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
            assert!(!kind.is_some_and(qp::is_lost), "{err:?}");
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

/// Nineteen requests in one line, each on its own connection, as the fleet's sessions are.
fn nineteen(d: &Door) -> Vec<Result<String, BackendError>> {
    std::thread::scope(|s| {
        let asks: Vec<_> = (0..19)
            .map(|_| s.spawn(|| round(&provider(&d.url, &Said::default())).0))
            .collect();
        asks.into_iter().map(|a| a.join().unwrap()).collect()
    })
}

fn all_answered(d: &Door, done: Vec<Result<String, BackendError>>) {
    let failed: Vec<_> = done.iter().filter_map(|r| r.as_ref().err()).collect();
    assert!(
        failed.is_empty(),
        "{} of 19 failed: {}",
        failed.len(),
        failed[0]
    );
    assert_eq!(d.requests.load(Ordering::SeqCst), 19, "each sent once");
}

const DEEP: &str = "X-Llama-Queue-Position: 19\r\nX-Llama-Queue-Depth: 19\r\n";

const RESUMED: [Step; 2] = [
    Step::Moving {
        from: 17,
        depth: 19,
        every: 20,
    },
    Step::Line(": seated"),
];

#[test]
fn a_door_that_goes_quiet_for_ten_seconds_at_nineteen_deep_fails_nobody() {
    let mut script = vec![Step::Line(": queued 18/19"), Step::Sleep(10_000)];
    script.extend(RESUMED);
    let d = door(DEEP, script, ANSWER);
    all_answered(&d, nineteen(&d));
}

#[test]
fn a_line_that_stands_still_past_the_base_bound_at_nineteen_deep_fails_nobody() {
    // The door goes on restating the place, so only the still line is in question.
    let mut script = vec![Step::Frozen {
        line: ": queued 18/19",
        times: 40,
        every: 250,
    }];
    script.extend(RESUMED);
    let d = door(DEEP, script, ANSWER);
    all_answered(&d, nineteen(&d));
}

/// The kind of a lost connection, and its message.
fn lost(done: Result<String, BackendError>) -> String {
    match done.expect_err("the connection is gone") {
        BackendError::Unreachable { kind, message } => {
            assert_eq!(
                kind,
                Some(std::io::ErrorKind::ConnectionAborted),
                "{message}"
            );
            assert!(!message.contains("nothing moved"), "{message}");
            message
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_connection_cut_in_the_queue_is_a_lost_place_and_not_a_stall() {
    // A chunked body without its last chunk, as a proxy leaves when its backend restarts.
    let cut = door(
        "X-Llama-Queue-Position: 6\r\nX-Llama-Queue-Depth: 6\r\nTransfer-Encoding: chunked\r\n",
        vec![Step::Line("d\r\n: queued 5/6\n\r"), Step::Sleep(300)],
        &[],
    );
    let said = Said::default();
    let message = lost(round(&provider(&cut.url, &said)).0);
    assert!(message.contains("#5 of 6"), "{message}");
    assert_eq!(report(&said).outcome, "lost");
    // And a body that ends cleanly, still queued.
    let ended = door(ADMITTED, vec![Step::Line(": queued 5/6")], &[]);
    lost(round(&provider(&ended.url, &Said::default())).0);
}

#[test]
fn a_quiet_door_whose_health_fails_is_given_up_long_before_the_stall_bound() {
    let d = door(
        ADMITTED,
        vec![Step::Line(": queued 5/6"), Step::Sleep(30_000)],
        ANSWER,
    );
    d.healthy.store(false, Ordering::SeqCst);
    let p = provider(&d.url, &Said::default());
    let (done, took) = round(&p);
    lost(done);
    assert!(took < Duration::from_secs(10), "{took:?}");
}
