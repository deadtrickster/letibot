//! A door that reports where a request stands in its own queue. The line is waited for past every
//! deadline, moving or still, and a door that says none of it is read exactly as before.
//!
//! Every scripted door drives a fake clock the test owns, and waits for the provider to have
//! observed one step before it moves the clock to the next: the same facts happen in the same order
//! at any load, and nothing here sleeps or polls for a verdict.

use std::io::Write;
use std::net::TcpListener;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use letibot_backend::{BackendError, Delta, MessagesBackend, StreamFlow, TurnRequest};
use letibot_provider::clock::Clock;
use letibot_provider::openai::{Heard, OpenAiProvider};
use letibot_provider::queue_position as qp;
use letibot_provider::{Credentials, presets};
use letibot_transcript::{TranscriptItem, UserPart};

mod common;

/// How long a scripted door waits for a fact the provider should publish. A hang guard, not a
/// verdict: the fact it waits for is one the provider sends over a channel.
const PATIENCE: Duration = Duration::from_secs(60);

/// What the provider has said so far, with a condition variable a scripted door waits on. Every
/// note the provider makes lands here from its own thread, so "the provider has seen place #N" is
/// an event rather than a moment guessed by a sleep.
#[derive(Default)]
struct Gate {
    heard: Mutex<Vec<Heard>>,
    changed: Condvar,
}

impl Gate {
    fn push(&self, h: Heard) {
        self.heard.lock().unwrap_or_else(|e| e.into_inner()).push(h);
        self.changed.notify_all();
    }

    fn heard(&self) -> Vec<Heard> {
        self.heard.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// Wait until `pred` holds over everything heard so far.
    fn until(&self, what: &str, pred: impl Fn(&[Heard]) -> bool) {
        let mut h = self.heard.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            if pred(&h) {
                return;
            }
            let (next, waited) = self
                .changed
                .wait_timeout(h, PATIENCE)
                .unwrap_or_else(|e| e.into_inner());
            h = next;
            assert!(!waited.timed_out(), "waited {PATIENCE:?} for {what}");
        }
    }

    fn places(h: &[Heard]) -> usize {
        h.iter().filter(|x| matches!(x, Heard::Queue(_))).count()
    }

    /// The head lines the provider said, in order.
    fn lines(&self) -> Vec<String> {
        self.heard()
            .iter()
            .filter_map(|h| match h {
                Heard::Queue(p) => Some(p.seen.said()),
                _ => None,
            })
            .collect()
    }

    /// The estimate each place carried, in the order the door said them.
    fn etas(&self) -> Vec<Option<u64>> {
        self.heard()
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

    /// The round's queue record.
    fn report(&self) -> qp::Report {
        let all = self.heard();
        let mut r = all.iter().filter_map(|h| match h {
            Heard::QueueWait(r) => Some(r.clone()),
            _ => None,
        });
        let one = r.next().expect("a queue wait leaves one report");
        assert!(r.next().is_none(), "one report per request");
        one
    }
}

type Said = Arc<Gate>;

/// One step of a door's script. The clock is the test's: `Advance` moves it and no thread waits.
#[derive(Clone)]
enum Step {
    Line(String),
    /// Move the fake clock on by this many milliseconds.
    Advance(u64),
    /// Wait until the provider has reported this many places in all.
    AwaitPlaces(usize),
    /// Hold the connection open until the test says the round is over.
    Hold,
    /// Release the script only once this many connections have reached the same step.
    WaitAll(usize),
}

fn line(l: &str) -> Step {
    Step::Line(l.to_string())
}

fn advance(ms: u64) -> Step {
    Step::Advance(ms)
}

fn seen(places: usize) -> Step {
    Step::AwaitPlaces(places)
}

fn hold() -> Step {
    Step::Hold
}

fn wait_all(n: usize) -> Step {
    Step::WaitAll(n)
}

/// The answered round a door ends with.
fn answer() -> Vec<Step> {
    vec![
        line("data: {\"choices\":[{\"delta\":{\"content\":\"hello\"}}]}"),
        line(""),
        line(
            "data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}],\"timings\":{\"queued_ms\":2500}}",
        ),
        line(""),
        line("data: [DONE]"),
        line(""),
    ]
}

/// `: queued {from}..1 of {depth}`, `every` fake ms apart. With `places`, each line waits for the
/// provider to have observed its place before the clock moves to the next, so the order of facts is
/// the same at any load; a door several rounds share passes `None` and skips the wait.
fn moving(from: u64, depth: u64, every: u64, mut places: Option<usize>) -> Vec<Step> {
    let mut out = Vec::new();
    for p in (1..=from).rev() {
        out.push(advance(every));
        out.push(line(&format!(": queued {p}/{depth}")));
        if let Some(n) = places.as_mut() {
            *n += 1;
            out.push(seen(*n));
        }
    }
    out
}

/// A line that stands still at `position`, restated `turns` times `every` fake ms apart. The depth
/// alternates so every restatement is a place change the provider reports - the seat the script
/// waits on to know that step was read.
fn still(
    position: u64,
    depth: u64,
    turns: u32,
    every: u64,
    suffix: &str,
    mut places: Option<usize>,
) -> Vec<Step> {
    let mut out = Vec::new();
    for i in 0..turns {
        let d = if i % 2 == 0 { depth - 1 } else { depth };
        out.push(advance(every));
        out.push(line(&format!(": queued {position}/{d}{suffix}")));
        if let Some(n) = places.as_mut() {
            *n += 1;
            out.push(seen(*n));
        }
    }
    out
}

struct Door {
    url: String,
    /// Every ROUND the door took: a chat request. A health probe, a property read and an estimate
    /// ask are reads, not rounds, and are not counted.
    requests: Arc<AtomicU64>,
    /// Each request's head and body, lower-cased head.
    sent: Arc<Mutex<Vec<(String, String)>>>,
    /// What `/health` answers. A probe is not counted as a request.
    healthy: Arc<AtomicBool>,
    /// Every `GET /sched/eta`, in order, with when it came on the test's clock.
    eta_asks: Arc<(Mutex<Vec<EtaAsk>>, Condvar)>,
    /// Whether the door has the route at all. `false` answers 404, which is how a door that has
    /// never learned this endpoint says so.
    has_eta: Arc<AtomicBool>,
    /// What the route answers with, in ms, until it moves: `eta_moves_after_the_second_ask` is how
    /// a test moves it.
    eta_next: Arc<Mutex<u64>>,
    /// Everything the provider has said, and the condition variable a script waits on.
    said: Said,
    /// The fake clock every round on this door reads.
    clock: Clock,
    /// Whether a `: seated` line has been written, so a test can prove a stop was heard in the
    /// queue and not when the seat arrived.
    seated: Arc<AtomicBool>,
    /// Set by the test when the round is over, releasing every `Hold`.
    release: Arc<(Mutex<bool>, Condvar)>,
}

/// One `GET /sched/eta`: the path it carried (query included) and ms since the first ask, on the
/// test's clock.
#[derive(Debug, Clone)]
struct EtaAsk {
    at_ms: u64,
    path: String,
}

/// A loopback door that answers every request with `headers`, then plays `script`, then `tail`.
fn door(headers: &'static str, script: Vec<Step>, tail: Vec<Step>) -> Door {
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
    let eta_asks: Arc<(Mutex<Vec<EtaAsk>>, Condvar)> = Default::default();
    let asks = eta_asks.clone();
    let has_eta = Arc::new(AtomicBool::new(true));
    let gate = has_eta.clone();
    // The number the route answers with, and what it moves to: a door nobody moved answers every
    // ask the same.
    let eta = Arc::new(Mutex::new(12_000_u64));
    let eta_next: Arc<Mutex<u64>> = Arc::new(Mutex::new(12_000_u64));
    let next = eta_next.clone();
    let said: Said = Default::default();
    let clock = Clock::driven();
    let since = clock.now();
    let seated = Arc::new(AtomicBool::new(false));
    let release: Arc<(Mutex<bool>, Condvar)> = Default::default();
    let arrived: Arc<(Mutex<usize>, Condvar)> = Default::default();
    let (said_t, clock_t) = (said.clone(), clock.clone());
    let (seated_t, release_t, arrived_t) = (seated.clone(), release.clone(), arrived.clone());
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
                    let mut a = asks.0.lock().unwrap();
                    a.push(EtaAsk {
                        at_ms: clock_t.now().saturating_duration_since(since).as_millis() as u64,
                        path: req.path().to_string(),
                    });
                    a.len()
                };
                asks.1.notify_all();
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
            let tail = tail.clone();
            let (said, clock) = (said_t.clone(), clock_t.clone());
            let (seated, release, arrived) =
                (seated_t.clone(), release_t.clone(), arrived_t.clone());
            std::thread::spawn(move || {
                let _ = write!(
                    conn,
                    "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n{headers}\
                     Connection: close\r\n\r\n"
                );
                let _ = conn.flush();
                for s in script.iter().chain(tail.iter()) {
                    match s.clone() {
                        Step::Line(l) => {
                            if l == ": seated" {
                                seated.store(true, Ordering::SeqCst);
                            }
                            let _ = writeln!(conn, "{l}");
                            let _ = conn.flush();
                        }
                        Step::Advance(ms) => clock.advance(ms),
                        Step::AwaitPlaces(n) => said
                            .until(&format!("the provider to see place #{n}"), |h| {
                                Gate::places(h) >= n
                            }),
                        Step::Hold => {
                            let (lock, cv) = &*release;
                            let mut open = lock.lock().unwrap_or_else(|e| e.into_inner());
                            while !*open {
                                let (next, waited) = cv
                                    .wait_timeout(open, PATIENCE)
                                    .unwrap_or_else(|e| e.into_inner());
                                open = next;
                                assert!(!waited.timed_out(), "waited for the round to end");
                            }
                        }
                        Step::WaitAll(n) => {
                            let (lock, cv) = &*arrived;
                            let mut c = lock.lock().unwrap_or_else(|e| e.into_inner());
                            *c += 1;
                            cv.notify_all();
                            while *c < n {
                                let (next, waited) = cv
                                    .wait_timeout(c, PATIENCE)
                                    .unwrap_or_else(|e| e.into_inner());
                                c = next;
                                assert!(!waited.timed_out(), "waited for {n} connections");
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
        said,
        clock,
        seated,
        release,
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
        self.eta_asks.0.lock().unwrap().clone()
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

    fn said(&self) -> Said {
        self.said.clone()
    }

    fn clock(&self) -> Clock {
        self.clock.clone()
    }

    /// Whether the door ever wrote its `: seated` line.
    fn seated(&self) -> bool {
        self.seated.load(Ordering::SeqCst)
    }

    /// Let every `Hold` end; the round it was holding the connection for is over.
    fn release(&self) {
        let (lock, cv) = &*self.release;
        *lock.lock().unwrap_or_else(|e| e.into_inner()) = true;
        cv.notify_all();
    }

    /// This door's provider: same address, notes into this door's gate, on this door's clock.
    fn provider(&self) -> OpenAiProvider {
        provider_at(&self.url, &self.said, self.clock())
    }

    fn requests(&self) -> u64 {
        self.requests.load(Ordering::SeqCst)
    }
}

/// A provider on `url` whose notes land in `said` and every deadline reads `clock`.
fn provider_at(url: &str, said: &Said, clock: Clock) -> OpenAiProvider {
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
    .with_notes(Arc::new(move |h, _| sink.push(h)))
    .with_first_byte(Duration::from_millis(400))
    .with_stream_silence(Duration::from_millis(800))
    .with_response_timeout(Duration::from_millis(1_000))
    .with_clock(clock)
}

/// One round, with the caller's own answer at every beat the door gives it.
fn round_answered(
    p: &OpenAiProvider,
    on_delta: &mut dyn FnMut(&Delta) -> StreamFlow,
) -> Result<String, BackendError> {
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
    p.complete(&req, on_delta).map(|c| c.text)
}

fn round(p: &OpenAiProvider) -> Result<String, BackendError> {
    round_answered(p, &mut |_| StreamFlow::Continue)
}

const ADMITTED: &str = "X-Llama-Queue-Position: 6\r\nX-Llama-Queue-Depth: 6\r\n";
const ONE: &str = "X-Llama-Queue-Position: 1\r\nX-Llama-Queue-Depth: 1\r\n";
const THREE: &str = "X-Llama-Queue-Position: 3\r\nX-Llama-Queue-Depth: 9\r\n";
const DEEP: &str = "X-Llama-Queue-Position: 19\r\nX-Llama-Queue-Depth: 19\r\n";

#[test]
fn a_long_queue_that_keeps_moving_is_waited_out_and_sent_once() {
    // Three seconds in line on the test's clock: past the first byte, the silence bound and the
    // answer's own budget.
    let mut script = vec![seen(1)];
    script.extend(moving(5, 6, 600, Some(1)));
    script.push(line(": seated"));
    script.push(seen(7));
    script.extend(answer());
    let d = door(ADMITTED, script, vec![]);
    let said = d.said();
    let done = round(&d.provider());
    assert_eq!(done.expect("a moving queue is waited for"), "hello");
    assert_eq!(d.requests(), 1, "never sent again");
    // The server gives the early head and its comments only to a request that asks for SSE.
    let (head, body) = d.sent.lock().unwrap()[0].clone();
    assert!(head.contains("\r\naccept: text/event-stream\r\n"), "{head}");
    assert!(body.contains("\"stream\":true"), "{body}");
    let l = said.lines();
    assert_eq!(
        l.first().map(String::as_str),
        Some("queued #6 of 6"),
        "{l:?}"
    );
    assert!(l.contains(&"queued #1 of 6".to_string()), "{l:?}");
    assert_eq!(l.last().map(String::as_str), Some("seated"), "{l:?}");
    let r = said.report();
    assert_eq!(r.outcome, "answered");
    assert_eq!(r.max_position, 6);
    assert!(r.queued_ms >= 2_500, "{r:?}");
    assert!(r.seat_ms.is_some_and(|ms| ms >= 2_500), "{r:?}");
    assert_eq!(r.server_queued_ms, Some(2_500));
}

#[test]
fn a_position_that_stands_still_is_waited_out_and_sent_once() {
    // Four seconds at one place on the test's clock: past every deadline this provider has.
    let mut script = vec![seen(1)];
    script.extend(still(3, 9, 40, 100, "", Some(1)));
    script.push(line(": seated"));
    script.push(seen(42));
    script.extend(answer());
    let d = door(THREE, script, vec![]);
    let done = round(&d.provider());
    assert_eq!(done.expect("a still queue is waited for"), "hello");
    assert_eq!(d.requests(), 1);
    let r = d.said().report();
    assert_eq!(r.outcome, "answered");
    assert!(r.queued_ms >= 4_000, "the still line was waited out: {r:?}");
}

/// A door we host that answers `GET /sched/eta` is asked while the request stands in its line, and
/// the estimate rides to the head with the place it belongs to. One ask per `ETA_ASK`, and the wait
/// itself is still waited out.
#[test]
fn the_door_is_asked_how_long_the_wait_runs_while_the_request_stands_in_its_line() {
    // Six seconds at one place, 100 ms beats on the fake clock.
    let mut script = vec![seen(1)];
    script.extend(still(3, 9, 60, 100, "", Some(1)));
    script.push(line(": seated"));
    script.push(seen(62));
    script.extend(answer());
    let d = door(THREE, script, vec![]);
    let done = round(&d.provider().with_self_hosted(true));
    assert_eq!(
        done.expect("a wait with an estimate is still a wait"),
        "hello"
    );
    assert_eq!(d.requests(), 1, "never sent again: {:?}", d.sent_heads());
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
    assert!(asks.len() <= 4, "{asks:?}");
    let e = d.said().etas();
    assert!(
        e.contains(&Some(12_000)),
        "the door's number reached the head: {e:?}"
    );
    assert!(
        d.said().lines().contains(&"queued #3 of 9".to_string()),
        "the place still reads as it did: {:?}",
        d.said().lines()
    );
}

/// A door with no such route answers 404, and that is a fact about the door: asked once, it is not
/// asked again for the rest of the process, whatever the waits.
#[test]
fn a_door_with_no_eta_route_is_asked_once_and_never_again() {
    let mut script = vec![
        seen(1),
        line(": queued 5/6"),
        seen(2),
        line(": seated"),
        seen(3),
    ];
    script.extend(answer());
    let d = door(ADMITTED, script, vec![]);
    d.without_eta_route();
    let p = d.provider().with_self_hosted(true);
    for _ in 0..2 {
        let done = round(&p);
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
        d.said().etas().iter().all(|e| e.is_none()),
        "no estimate is invented: {:?}",
        d.said().etas()
    );
}

/// A door that puts the estimate on the queued comment it already sends is never asked: nothing is
/// polled, and the number arrives with every restatement of the place. The spelling is the server's
/// own (`server-context.cpp`, s9).
#[test]
fn a_door_that_says_the_estimate_on_its_queued_line_is_never_asked() {
    let mut script = vec![
        line(": queued 3/9 eta_ms=12000"),
        seen(2),
        line(": seated"),
        seen(3),
    ];
    script.extend(answer());
    let d = door(ADMITTED, script, vec![]);
    let done = round(&d.provider().with_self_hosted(true));
    assert_eq!(done.expect("the line carries the estimate"), "hello");
    assert!(
        d.eta_asks().is_empty(),
        "the line it already sends carries it: {:?}",
        d.eta_asks()
    );
    let e = d.said().etas();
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
    let mut script = vec![seen(1)];
    script.extend(still(3, 9, 40, 100, " eta_ms=-1", Some(1)));
    script.push(line(": seated"));
    script.push(seen(42));
    script.extend(answer());
    let d = door(ADMITTED, script, vec![]);
    let done = round(&d.provider().with_self_hosted(true));
    assert_eq!(
        done.expect("a door that guesses nothing is still a queue"),
        "hello"
    );
    assert!(
        !d.eta_asks().is_empty(),
        "a comment that says nothing does not switch the ask off: {:?}",
        d.eta_asks()
    );
    let e = d.said().etas();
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
    let mut script = vec![seen(1)];
    script.extend(still(3, 9, 40, 100, "", Some(1)));
    script.push(line(": seated"));
    script.push(seen(42));
    script.extend(answer());
    let d = door(ADMITTED, script, vec![]);
    d.eta_moves_after_the_second_ask(45_000);
    let done = round(&d.provider().with_self_hosted(true));
    assert_eq!(
        done.expect("a wait whose estimate moves is still a wait"),
        "hello"
    );
    let asks = d.eta_asks();
    assert!(asks.len() >= 2, "the ask runs on its own beat: {asks:?}");
    let e = d.said().etas();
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
    // The door restates its place and never seats: the only thing that can end the round is the
    // caller's stop, and it is heard while the request still stands in the queue.
    let d = door(ADMITTED, vec![line(": queued 5/6"), hold()], vec![]);
    // From the moment the door says the request stands in its line the caller's answer is STOP. The
    // POST half has its own beats, covered elsewhere; what is in question is the wait for a seat.
    let in_line: Arc<AtomicBool> = Default::default();
    let told = in_line.clone();
    let sink = d.said();
    let p = d.provider().with_notes(Arc::new(move |h, _| {
        if matches!(h, Heard::Queue(_)) {
            told.store(true, Ordering::SeqCst);
        }
        sink.push(h);
    }));
    let asked = Arc::new(AtomicU64::new(0));
    let counted = asked.clone();
    let err = round_answered(&p, &mut |_| {
        if !in_line.load(Ordering::SeqCst) {
            return StreamFlow::Continue;
        }
        counted.fetch_add(1, Ordering::SeqCst);
        StreamFlow::Stop
    })
    .expect_err("the caller said stop while the door was still in its line");
    assert!(matches!(err, BackendError::Aborted), "{err:?}");
    assert!(
        asked.load(Ordering::SeqCst) >= 1,
        "the caller is asked while the door restates its place"
    );
    assert!(
        !d.seated(),
        "the stop is heard in the queue, not when the door seats the request"
    );
    assert_eq!(d.requests(), 1, "the round was not sent again");
    d.release();
}

#[test]
fn restoring_progress_is_said_and_counts_as_movement() {
    let mut script = vec![
        seen(1),
        advance(500),
        line(": restoring disk 41000/137000 tokens"),
        seen(2),
        advance(500),
        line(": restoring disk 90000/137000 tokens"),
        seen(3),
        advance(500),
        line(": restoring disk 137000/137000 tokens"),
        seen(4),
        advance(500),
        line(": seated"),
        seen(5),
    ];
    script.extend(answer());
    let d = door(ONE, script, vec![]);
    let done = round(&d.provider());
    assert_eq!(done.expect("a restore that moves is waited for"), "hello");
    let l = d.said().lines();
    assert!(
        l.contains(&"restoring 41k/137k tokens".to_string()),
        "{l:?}"
    );
    assert!(
        l.contains(&"restoring 90k/137k tokens".to_string()),
        "{l:?}"
    );
    let r = d.said().report();
    assert!(r.restore_ms >= 1_000, "{r:?}");
    assert_eq!(r.tier.as_deref(), Some("disk"));
}

#[test]
fn a_seated_request_is_held_to_the_streams_silence_again() {
    // A seat, then the stream says nothing for the silence bound on the test's clock: the round
    // fails with the silence the door's silence is, not with any wall-clock duration.
    let script = vec![
        line(": queued 5/6"),
        seen(2),
        line(": seated"),
        seen(3),
        advance(800),
        hold(),
    ];
    let d = door(ADMITTED, script, vec![]);
    let err = round(&d.provider()).expect_err("a seat with no answer is a silent stream");
    assert!(err.timed_out(), "{err:?}");
    match &err {
        BackendError::Unreachable { message, .. } => assert!(
            message.contains("went silent for 800 ms after the door seated"),
            "{message}"
        ),
        other => panic!("{other:?}"),
    }
    d.release();
}

#[test]
fn a_door_that_says_nothing_of_its_queue_is_read_as_before() {
    // Three seconds of keepalives on the fake clock against a one second answer budget: the budget
    // still ends it.
    let mut script = Vec::new();
    for _ in 0..30 {
        script.push(line(": keep-alive"));
        script.push(advance(100));
    }
    script.push(hold());
    let d = door("", script, vec![]);
    let said = d.said();
    let err =
        round(&d.provider()).expect_err("the answer budget still holds without queue signals");
    match &err {
        BackendError::Unreachable { kind, message } => {
            assert!(!kind.is_some_and(qp::is_lost), "{err:?}");
            assert!(message.contains("mid-stream"), "{message}");
        }
        other => panic!("{other:?}"),
    }
    assert!(said.heard().is_empty(), "nothing to say about a queue");
    d.release();
    // And silence right after the head is today's silence bound, as a timeout.
    let quiet = door("", vec![advance(5_000), hold()], vec![]);
    let err = round(&quiet.provider()).expect_err("a silent stream");
    assert!(err.timed_out(), "{err:?}");
    assert_eq!(quiet.requests(), 1);
    quiet.release();
}

#[test]
fn an_error_event_after_the_early_head_is_the_refusal_the_status_would_have_been() {
    let script = vec![
        line(": queued 2/6"),
        line("event: error"),
        line(
            "data: {\"error\":{\"code\":503,\"message\":\"Loading model\",\"type\":\"unavailable_error\"}}",
        ),
        line(""),
    ];
    let d = door(ADMITTED, script, vec![]);
    let done = round(&d.provider());
    match done {
        Err(BackendError::Refused { status, body, .. }) => {
            assert_eq!(status, 503);
            assert!(body.contains("Loading model"), "{body}");
        }
        other => panic!("an error event is the door's refusal: {other:?}"),
    }
    assert_eq!(d.requests(), 1);
}

/// Nineteen requests in one line, each on its own connection, as the fleet's sessions are.
fn nineteen(d: &Door) -> Vec<Result<String, BackendError>> {
    std::thread::scope(|s| {
        let asks: Vec<_> = (0..19)
            .map(|_| {
                let p = d.provider();
                s.spawn(move || round(&p))
            })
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
    assert_eq!(d.requests(), 19, "each sent once");
}

#[test]
fn a_door_that_goes_quiet_for_ten_seconds_at_nineteen_deep_fails_nobody() {
    let mut script = vec![line(": queued 18/19"), advance(10_000)];
    script.extend(moving(17, 19, 20, None));
    // All nineteen reach the seat together, so the shared clock is still while any of them reads
    // its answer: no round can be judged silent by another round's advance.
    script.push(wait_all(19));
    script.push(line(": seated"));
    script.extend(answer());
    let d = door(DEEP, script, vec![]);
    all_answered(&d, nineteen(&d));
}

#[test]
fn a_line_that_stands_still_past_the_base_bound_at_nineteen_deep_fails_nobody() {
    // The door goes on restating the place, so only the still line is in question.
    let mut script = still(18, 19, 40, 250, "", None);
    script.push(wait_all(19));
    script.push(line(": seated"));
    script.extend(answer());
    let d = door(DEEP, script, vec![]);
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
        vec![line("d\r\n: queued 5/6\n\r"), seen(2)],
        vec![],
    );
    let said = cut.said();
    let message = lost(round(&cut.provider()));
    assert!(message.contains("#5 of 6"), "{message}");
    assert_eq!(said.report().outcome, "lost");
    // And a body that ends cleanly, still queued.
    let ended = door(ADMITTED, vec![line(": queued 5/6")], vec![]);
    lost(round(&ended.provider()));
}

#[test]
fn a_quiet_door_whose_health_fails_is_given_up_long_before_the_stall_bound() {
    // The door says its place once and then never speaks; its health fails, and that is the reason
    // the round ends - not the thirty-second stall bound. This one runs on the wall clock: the
    // health probe is the fact under test, and it is the one bound a test does not fake.
    let d = door(ADMITTED, vec![line(": queued 5/6"), hold()], vec![]);
    d.healthy.store(false, Ordering::SeqCst);
    let p = provider_at(&d.url, &d.said, Clock::wall())
        .with_first_byte(Duration::from_secs(30))
        .with_response_timeout(Duration::from_secs(30));
    let err = round(&p).expect_err("a quiet door whose health fails is given up");
    match &err {
        BackendError::Unreachable { kind, message } => {
            assert_eq!(*kind, Some(qp::LOST_KIND), "{message}");
            assert!(message.contains("health check fails"), "{message}");
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(d.requests(), 1);
    d.release();
}
