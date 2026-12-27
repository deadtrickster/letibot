//! A door that states `max_concurrent` is not entered when the server behind it says every
//! seat is working. The count is read at the SERVER, so the sessions other hosts are running there
//! hold a seat in it too. the count is its `/metrics` gauges and the capacity is the key
//! capped by `/props` `parallel_max`, because a server run `--parallel 1 --parallel-max 2` lists
//! one seat until it opens the second for a request that needs one. The slot list is the fallback,
//! and there its own count still caps the key, so a `3` on a box that says it has one slot is one
//! seat. A door with no key is today's door, however busy its server, and a server that answers
//! neither `/metrics` nor `/slots` is said once and let through — a limit nobody will answer
//! questions about is not enforced.

use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::sync::{Arc, Mutex};

use super::*;

/// What the stand-in server answers `GET /slots` with, and the gauges it answers `GET /metrics`
/// with when it publishes them at all.
#[derive(Clone)]
struct Slots {
    status: u16,
    body: String,
    metrics: Option<String>,
}

/// A stand-in model server: `/slots` answers what it is told, every other path is a 404 as a server
/// that is not llama.cpp answers it.
fn slots_server(status: u16, body: &str) -> (String, Arc<Mutex<Slots>>) {
    slots_server_with_metrics(status, body, None)
}

/// The same, publishing `GET /metrics` with the given body: the box whose gauges are the only place
/// its real capacity shows.
fn slots_server_with_metrics(
    status: u16,
    body: &str,
    metrics: Option<&str>,
) -> (String, Arc<Mutex<Slots>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!(
        "http://{}/v1/chat/completions",
        listener.local_addr().unwrap()
    );
    let said = Arc::new(Mutex::new(Slots {
        status,
        body: body.to_string(),
        metrics: metrics.map(str::to_string),
    }));
    let serving = said.clone();
    std::thread::spawn(move || {
        for conn in listener.incoming() {
            let Ok(mut conn) = conn else { continue };
            let mut reader = BufReader::new(conn.try_clone().unwrap());
            let mut first = String::new();
            if reader.read_line(&mut first).is_err() {
                continue;
            }
            let asked = first.split_whitespace().nth(1).unwrap_or("").to_string();
            let (status, body) = {
                let s = serving.lock().unwrap_or_else(|e| e.into_inner()).clone();
                match asked.as_str() {
                    "/slots" => (s.status, s.body),
                    "/metrics" => match s.metrics {
                        Some(body) => (200, body),
                        None => (404, String::from("not found")),
                    },
                    _ => (404, String::from("not found")),
                }
            };
            let reason = if status == 200 { "OK" } else { "Not Found" };
            let head = format!(
                "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n",
                body.len()
            );
            let _ = conn.write_all(head.as_bytes());
            let _ = conn.write_all(body.as_bytes());
            let _ = conn.flush();
        }
    });
    (url, said)
}

/// `n` seats, `busy` of them working — the shape the live box answers with.
fn slot_list(n: usize, busy: usize) -> String {
    let slots: Vec<String> = (0..n)
        .map(|i| {
            format!(
                "{{\"id\":{i},\"n_ctx\":131072,\"is_processing\":{}}}",
                i < busy
            )
        })
        .collect();
    format!("{{\"pool_size\":399360,\"slots\":[{}]}}", slots.join(","))
}

/// Three doors on one server: `plain` and `spare` say nothing about seats, `capped` and `capped2`
/// promise `seats` of them — two names for one machine, which is what the fleet actually looks like.
fn doors(url: &str, seats: usize) -> String {
    format!(
        "[provider.plain]
protocol = \"chat-completions\"
url = \"{url}\"
key = \"k\"
model = \"m-plain\"

[provider.capped]
protocol = \"chat-completions\"
url = \"{url}\"
key = \"k\"
model = \"m-capped\"
max_concurrent = {seats}

[provider.capped2]
protocol = \"chat-completions\"
url = \"{url}\"
key = \"k\"
model = \"m-capped2\"
max_concurrent = {seats}

[provider.spare]
protocol = \"chat-completions\"
url = \"{url}\"
key = \"k\"
model = \"m-spare\"
"
    )
}

fn opened_on(tag: &str, table: &str) -> (Harness, OwnBox) {
    let bx = OwnBox::new(tag, table);
    let session = format!("{tag}-session");
    let mut cfg = Config::for_this_box(bx.workspace());
    cfg.session_id = session.clone();
    at_always_ask(&mut cfg);
    cfg.providers_file = Some(bx.providers().to_path_buf());
    cfg.web_search = None;
    let parts = Parts::load(&cfg).expect("the byte vocabulary needs no file");
    let mut h = Harness::open(&parts, cfg, Hub::new(&session)).expect("the session opens");
    // Every test below asks about a MOVE onto a door, so the session is stood on the unkeyed one
    // first: whatever the file's default door turned out to be, the switch under test is a move.
    h.set_provider(Some(on("plain")))
        .expect("a door that states no seats is entered however busy its server");
    (h, bx)
}

/// A `set_provider` argument for one of the fixture's doors.
fn on(name: &str) -> crate::config::ProviderConfig {
    crate::config::ProviderConfig {
        name: name.into(),
        model: Some(format!("m-{name}")),
        api_key: None,
        thinking: false,
    }
}

/// Every warning the hub kept under `code`, in order.
fn said(h: &Harness, code: &str) -> Vec<String> {
    h.hub
        .retained()
        .iter()
        .filter_map(|e| match &e.event {
            letibot_sessionlog::event::SessionEvent::Warning {
                code: c, detail, ..
            } if c == code => Some(detail.clone()),
            _ => None,
        })
        .collect()
}

/// The server says all three seats are working: the move onto the door is refused with the numbers,
/// and the session is left exactly where it was.
#[test]
fn a_full_door_is_not_switched_to_and_the_numbers_are_said() {
    let (url, _) = slots_server(200, &slot_list(3, 3));
    let (mut h, _bx) = opened_on("seat-full", &doors(&url, 3));
    let err = h
        .set_provider(Some(on("capped")))
        .expect_err("all three of its seats are working");
    let msg = err.to_string();
    assert!(
        msg.contains("capped") && msg.contains("3/3"),
        "the refusal names the door and the count it read: {msg}"
    );
    assert!(
        h.model_name().starts_with("plain"),
        "a refusal leaves the session where it was: {}",
        h.model_name()
    );
    let warnings = said(&h, "model_seat_full");
    assert_eq!(
        warnings.len(),
        1,
        "one line for one refused move: {warnings:?}"
    );
    assert!(
        warnings[0].contains("capped") && warnings[0].contains("3/3"),
        "the trouble line carries the numbers: {warnings:?}"
    );
}

/// Two of three seats working is one seat free: the move goes through.
#[test]
fn a_door_with_one_seat_free_is_switched_to() {
    let (url, _) = slots_server(200, &slot_list(3, 2));
    let (mut h, _bx) = opened_on("seat-free", &doors(&url, 3));
    h.set_provider(Some(on("capped")))
        .expect("one of three seats is free");
    assert!(h.model_name().starts_with("capped"));
    assert!(
        said(&h, "model_seat_full").is_empty(),
        "nothing was refused: {:?}",
        said(&h, "model_seat_full")
    );
}

/// A door with no key is today's door: its server is as busy as the one above and it is still
/// entered without a word. The key is what opts a door in.
#[test]
fn a_door_that_states_no_seats_is_entered_however_busy_its_server_is() {
    let (url, _) = slots_server(200, &slot_list(3, 3));
    let (mut h, _bx) = opened_on("seat-nokey", &doors(&url, 3));
    h.set_provider(Some(on("spare")))
        .expect("no key, so no seat question");
    assert!(h.model_name().starts_with("spare"));
    assert!(
        said(&h, "model_seat_full").is_empty(),
        "an unkeyed door is never refused: {:?}",
        said(&h, "model_seat_full")
    );
    assert!(
        said(&h, "model_seat_unknown").is_empty(),
        "an unkeyed door asks the server nothing: {:?}",
        said(&h, "model_seat_unknown")
    );
}

/// The server sets the capacity when it lists FEWER seats than the key — and only when its gauges
/// are what this box has to go on: a `3` on a box that answers with one working slot and no
/// `/metrics` is one seat, so the second session is refused at 1/1 rather than queued inside it.
#[test]
fn the_server_sets_the_capacity_when_it_lists_fewer_seats_than_the_key() {
    let (url, _) = slots_server(200, &slot_list(1, 1));
    let (mut h, _bx) = opened_on("seat-one-slot", &doors(&url, 3));
    let err = h
        .set_provider(Some(on("capped")))
        .expect_err("the box has one slot and it is working");
    assert!(
        err.to_string().contains("1/1"),
        "the refusal says one seat, not three: {err}"
    );
}

/// The two `/metrics` gauges in the server's own spelling.
fn gauges(processing: u64, deferred: u64) -> String {
    format!(
        "# TYPE llamacpp:requests_processing gauge\n\
         llamacpp:requests_processing {processing}\n\
         # TYPE llamacpp:requests_deferred gauge\n\
         llamacpp:requests_deferred {deferred}\n"
    )
}

/// `--parallel 1 --parallel-max 2` means `max_concurrent = 2`. The slot list carries the one
/// seat that exists and says it is working, and the gauges say one request is working. The
/// second seat opens when the next request arrives, so the door has room.
#[test]
fn a_door_that_opens_seats_on_demand_is_not_full_at_one_listed_slot() {
    let (url, _) = slots_server_with_metrics(200, &slot_list(1, 1), Some(&gauges(1, 0)));
    let (mut h, _bx) = opened_on("seat-ondemand", &doors(&url, 2));
    h.set_provider(Some(on("capped")))
        .expect("one working of the two the key allows");
    assert!(h.model_name().starts_with("capped"));
    assert!(
        said(&h, "model_seat_full").is_empty(),
        "the gauges are the count, not the one seat the list shows: {:?}",
        said(&h, "model_seat_full")
    );
}

/// The same box with both seats working: the refusal carries 2/2 — the key's two, counted from the
/// gauges — where the slot list still holds a single entry, and one request queued in the server is
/// the second seat taken. One fixture box: `letibot_testenv`'s env lock is not reentrant, so a test
/// that opened a second one here would wait on it forever.
#[test]
fn the_gauges_carry_the_numbers_a_full_door_is_refused_with() {
    let (url, answer) = slots_server_with_metrics(200, &slot_list(1, 1), Some(&gauges(2, 0)));
    let (mut h, _bx) = opened_on("seat-ondemand-full", &doors(&url, 2));
    let err = h
        .set_provider(Some(on("capped")))
        .expect_err("the gauges say both seats are working");
    assert!(
        err.to_string().contains("2/2"),
        "the refusal says the key's two, not the list's one: {err}"
    );
    // One working and one queued behind it is the same full door. The reading is allowed to go
    // stale-out first, so the next ask is the server's answer and not the cached one.
    *answer.lock().unwrap() = Slots {
        status: 200,
        body: slot_list(1, 1),
        metrics: Some(gauges(1, 1)),
    };
    std::thread::sleep(std::time::Duration::from_millis(2200));
    let err = h
        .set_provider(Some(on("capped")))
        .expect_err("a request queued inside the server takes the second seat");
    assert!(
        err.to_string().contains("2/2"),
        "one working and one queued is the door full: {err}"
    );
}

/// Rebuilding the door the session already sits on is not a move onto it: the same name goes
/// through even once its server is full, because refusing it would strand the session on a door it
/// is already in — the rule for the same shape.
#[test]
fn a_rebuild_of_the_door_already_on_is_not_a_move() {
    let (url, answer) = slots_server(200, &slot_list(3, 0));
    let (mut h, _bx) = opened_on("seat-rebuild", &doors(&url, 3));
    h.set_provider(Some(on("capped")))
        .expect("the server has three free seats at the move");
    // The box fills, and the reading is allowed to go stale-out: the wait's own beat is what
    // notices, and the rebuild never asks at all.
    *answer.lock().unwrap() = Slots {
        status: 200,
        body: slot_list(3, 3),
        metrics: None,
    };
    std::thread::sleep(std::time::Duration::from_millis(2200));
    let again = h.set_provider(Some(on("capped")));
    assert!(
        again.is_ok(),
        "the door already on is rebuilt, not refused: {again:?}"
    );
    assert!(
        said(&h, "model_seat_full").is_empty(),
        "a rebuild is not a move onto a full door: {:?}",
        said(&h, "model_seat_full")
    );
}

/// `[fallback]` walks past a candidate whose server is full and moves to the next name: a seat this
/// box cannot get is the same wait the fallback exists to escape, and the skip line carries the
/// numbers that say so.
#[test]
fn the_fallback_walks_past_a_full_door() {
    let (url, _) = slots_server(200, &slot_list(3, 3));
    let (mut h, _bx) = opened_on("seat-fallback", &doors(&url, 3));
    h.cfg.fallback = vec!["capped".to_string(), "spare".to_string()];
    let e = letibot_turn::HttpError::Status {
        code: 429,
        body: r#"{"error":{"message":"Too Many Requests","type":"rate_limit_error"}}"#.into(),
        retry_after: None,
    };
    let mut tried = Vec::new();
    let moved = h.fall_back_from(&e, &mut tried);
    let moved = moved.expect("the unkeyed spare door has a seat to spare");
    assert!(
        moved.starts_with("spare"),
        "the full name is walked past: {moved}"
    );
    assert_eq!(
        tried,
        vec!["spare".to_string()],
        "a name skipped for its seats is not marked tried — it may free"
    );
    let skips: Vec<String> = said(&h, "model_fallback_skip")
        .into_iter()
        .filter(|d| d.contains("`capped`"))
        .collect();
    assert_eq!(skips.len(), 1, "one skip line: {skips:?}");
    assert!(
        skips[0].contains("3/3") && skips[0].contains("seat"),
        "the skip says why, with the numbers: {skips:?}"
    );
}

/// A server that answers neither its gauges nor its `/slots` is not a reason to stop working: the
/// door is entered, and the fact is said ONCE for that address rather than every round.
#[test]
fn a_server_that_says_nothing_is_said_once_and_let_through() {
    let (url, _) = slots_server(404, "not found");
    let (mut h, _bx) = opened_on("seat-mute", &doors(&url, 3));
    h.set_provider(Some(on("capped")))
        .expect("a server that says nothing is not a full server");
    assert!(h.model_name().starts_with("capped"));
    // Asked again of the SAME server through another door — a second session's door, not exempt as
    // a rebuild — it stays quiet: one sentence per address, not one per round.
    assert!(h.no_seat_for(&on("capped2")).is_none());
    assert!(h.no_seat_for(&on("capped2")).is_none());
    let warnings = said(&h, "model_seat_unknown");
    assert_eq!(
        warnings.len(),
        1,
        "one sentence per address, not one per round: {warnings:?}"
    );
    assert!(
        warnings[0].contains("capped"),
        "it names the door: {warnings:?}"
    );
}

/// Fill the box behind a session that is already sitting on the door, and let the reading go stale:
/// the round's own check is what finds the door full, since nothing else asks in between.
fn on_a_door_that_filled(tag: &str) -> (Harness, OwnBox, Arc<Mutex<Slots>>) {
    let (url, answer) = slots_server(200, &slot_list(3, 0));
    let (mut h, bx) = opened_on(tag, &doors(&url, 3));
    h.set_provider(Some(on("capped")))
        .expect("the three seats are free at the move");
    *answer.lock().unwrap() = Slots {
        status: 200,
        body: slot_list(3, 3),
        metrics: None,
    };
    // Past the reading's fresh window, so what the wait reads is the server and not the move's
    // answer. The wait's own beat is longer than this window for the same reason.
    std::thread::sleep(std::time::Duration::from_millis(2200));
    (h, bx, answer)
}

/// A round that finds its own door full waits, says so with the numbers, and goes the moment a seat
/// frees. It does not fail, and it does not sit silently.
#[test]
fn a_round_waits_for_a_seat_and_goes_the_moment_one_frees() {
    let (mut h, _bx, answer) = on_a_door_that_filled("seat-wait-free");
    let freeing = answer.clone();
    std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(500));
        *freeing.lock().unwrap() = Slots {
            status: 200,
            body: slot_list(3, 2),
            metrics: None,
        };
    });
    assert_eq!(
        h.wait_for_a_seat().expect("the wait ends on a free seat"),
        crate::harness::seats::SeatWait::Free
    );
    let waits = said(&h, "model_seat_wait");
    assert_eq!(waits.len(), 1, "the wait is said once: {waits:?}");
    assert!(
        waits[0].contains("capped") && waits[0].contains("3/3"),
        "the trouble line names the door and its numbers: {waits:?}"
    );
}

/// The operator's stop ends the wait at once rather than being waited out: the round was never
/// sent, and what the caller gets back says so instead of a provider failure.
#[test]
fn a_stop_ends_the_wait_for_a_seat_at_once() {
    let (mut h, _bx, _answer) = on_a_door_that_filled("seat-wait-stop");
    h.hub.submit(
        letibot_sessionlog::hub::DAEMON_SUBMITTER,
        "stop-1",
        0,
        letibot_sessionlog::hub::CommandKind::Interrupt {
            reason: "the operator stopped this turn".into(),
            by: letibot_sessionlog::stop::StopCause::Person,
        },
    );
    let at = std::time::Instant::now();
    assert_eq!(
        h.wait_for_a_seat().expect("the stop ends the wait"),
        crate::harness::seats::SeatWait::Stopped
    );
    assert!(
        at.elapsed() < std::time::Duration::from_secs(2),
        "a stop is taken, not waited out: {:?}",
        at.elapsed()
    );
}

/// A person at a terminal on this session: what makes its next request claim `interactive`.
fn a_person_attaches(hub: &Hub) {
    hub.attach(
        "tui",
        "seat-limit-tui",
        letibot_sessionlog::protocol::Caps::default(),
        0,
    );
}

/// The cap is for batch rounds: with a person attached the round goes straight in, and nothing
/// says it waits. The seat frees later only to bound the test when the round does wait.
#[test]
fn an_interactive_round_does_not_wait_for_a_seat() {
    let (mut h, _bx, answer) = on_a_door_that_filled("seat-interactive");
    a_person_attaches(&h.hub);
    std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_secs(4));
        answer.lock().unwrap().body = slot_list(3, 0);
    });
    assert_eq!(
        h.wait_for_a_seat().expect("nothing to wait for"),
        crate::harness::seats::SeatWait::Free
    );
    let waits = said(&h, "model_seat_wait");
    assert!(waits.is_empty(), "an interactive round waited: {waits:?}");
}

/// A person who attaches while a batch round waits is not left behind the seats: the next beat
/// sends the round, although the door is as full as it was.
#[test]
fn a_person_attaching_ends_the_wait_for_a_seat() {
    let (mut h, _bx, answer) = on_a_door_that_filled("seat-attach");
    let hub = h.hub.clone();
    std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(500));
        a_person_attaches(&hub);
        std::thread::sleep(std::time::Duration::from_secs(20));
        answer.lock().unwrap().body = slot_list(3, 0);
    });
    let at = std::time::Instant::now();
    assert_eq!(
        h.wait_for_a_seat().expect("the wait ends"),
        crate::harness::seats::SeatWait::Free
    );
    assert!(
        at.elapsed() < std::time::Duration::from_secs(12),
        "the round waited for the seat and not for the person: {:?}",
        at.elapsed()
    );
}

/// A move is judged by the same rule as the round it leads to: a person attached is not refused a
/// door for the batch rounds on it.
#[test]
fn an_interactive_session_moves_onto_a_full_door() {
    let (url, _) = slots_server(200, &slot_list(3, 3));
    let (mut h, _bx) = opened_on("seat-interactive-move", &doors(&url, 3));
    a_person_attaches(&h.hub);
    h.set_provider(Some(on("capped")))
        .expect("the cap is not an interactive session's");
    assert!(h.model_name().starts_with("capped"));
}

/// The instant the limit scenarios start at, on a clock the test moves.
const T0: u64 = 1_794_000_000_000;

/// The reset the limited door names, past any `wait_if_within` below.
const RESET_SECS: u64 = 5 * 3_600;

/// A model server that takes rounds: its seats, and how many rounds it was sent.
struct ModelServer {
    url: String,
    busy: Arc<Mutex<u64>>,
    rounds: Arc<Mutex<usize>>,
}

impl ModelServer {
    /// `limited` answers every round with a usage limit; otherwise each round gets one answer.
    /// `GET /metrics` says `busy` requests are working.
    fn start(limited: bool, busy: u64) -> ModelServer {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!(
            "http://{}/v1/chat/completions",
            listener.local_addr().unwrap()
        );
        let busy = Arc::new(Mutex::new(busy));
        let rounds = Arc::new(Mutex::new(0));
        let (working, taken) = (busy.clone(), rounds.clone());
        std::thread::spawn(move || {
            for conn in listener.incoming() {
                let Ok(mut conn) = conn else { continue };
                let mut reader = BufReader::new(conn.try_clone().unwrap());
                let mut first = String::new();
                let mut length = 0usize;
                let _ = reader.read_line(&mut first);
                loop {
                    let mut line = String::new();
                    if reader.read_line(&mut line).unwrap_or(0) == 0 || line.trim().is_empty() {
                        break;
                    }
                    if let Some((name, value)) = line.split_once(':')
                        && name.eq_ignore_ascii_case("content-length")
                    {
                        length = value.trim().parse().unwrap_or(0);
                    }
                }
                let mut body = vec![0; length];
                let _ = std::io::Read::read_exact(&mut reader, &mut body);
                let answer = if first.starts_with("GET /metrics ") {
                    let body = gauges(*working.lock().unwrap(), 0);
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    )
                } else if !first.starts_with("POST ") {
                    "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                        .to_string()
                } else {
                    *taken.lock().unwrap() += 1;
                    if limited {
                        let body = r#"{"error":{"message":"Usage limit reached"}}"#;
                        format!(
                            "HTTP/1.1 429 Too Many Requests\r\nRetry-After: {RESET_SECS}\r\n\
                             Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
                            body.len()
                        )
                    } else {
                        "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n\
                         Connection: close\r\n\r\n\
                         data: {\"choices\":[{\"delta\":{\"content\":\"SEATED\"}}]}\n\n\
                         data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n\
                         data: {\"choices\":[],\"usage\":{\"prompt_tokens\":50,\"completion_tokens\":4}}\n\n\
                         data: [DONE]\n\n"
                            .to_string()
                    }
                };
                let _ = conn.write_all(answer.as_bytes());
                let _ = conn.flush();
            }
        });
        ModelServer { url, busy, rounds }
    }

    fn rounds(&self) -> usize {
        *self.rounds.lock().unwrap()
    }

    /// Say `busy` requests are working, and wait out the reading this process still holds.
    fn now_busy(&self, busy: u64) {
        *self.busy.lock().unwrap() = busy;
        std::thread::sleep(std::time::Duration::from_millis(2200));
    }
}

/// A batch session on a limited door whose `[fallback]` names `first` and then `second`, one seat
/// each.
struct Limited {
    h: Harness,
    _bx: OwnBox,
    clock: Arc<std::sync::atomic::AtomicU64>,
    limited: ModelServer,
    first: ModelServer,
    second: ModelServer,
}

impl Limited {
    /// One turn on an agent's line: nobody is waiting, so its rounds claim `batch`.
    fn say(&mut self, text: &str) -> Result<Reply, HarnessError> {
        self.h
            .submit_spoken(letibot_tools::authorise::Speaker::Agent, text)
    }
}

fn on_a_limited_door(tag: &str, first_busy: u64, second_busy: u64) -> Limited {
    let limited = ModelServer::start(true, 0);
    let first = ModelServer::start(false, first_busy);
    let second = ModelServer::start(false, second_busy);
    let door = |name: &str, at: &ModelServer, more: &str| {
        format!(
            "[provider.{name}]\nprotocol = \"chat-completions\"\nurl = \"{}\"\nkey = \"k\"\n\
             model = \"m-{name}\"\nwindow = 131072\n{more}\n",
            at.url
        )
    };
    let table = [
        door("plain", &limited, ""),
        door("first", &first, "max_concurrent = 1\n"),
        door("second", &second, "max_concurrent = 1\n"),
    ]
    .concat();
    let (mut h, bx) = opened_on(tag, &table);
    let (clock, handle) = crate::config::LimitClock::fixed(T0);
    h.cfg.limit_clock = clock;
    h.cfg.on_limit = crate::leticode_config::OnLimit::Switch;
    h.cfg.wait_if_within = std::time::Duration::ZERO;
    h.cfg.fallback = vec!["first/m-first".into(), "second/m-second".into()];
    h.cfg.fallback_for = Default::default();
    h.cfg.http_retries = 0;
    h.cfg.endpoint_waits = Vec::new();
    h.cfg.limit_probe = Vec::new();
    Limited {
        h,
        _bx: bx,
        clock: handle,
        limited,
        first,
        second,
    }
}

/// The idle pass both serving threads make.
fn idle_pass(h: &mut Harness) -> usize {
    h.resume_due_limits_with(|h, notice| Some(h.resume_after_limit(notice)))
}

/// The first fallback is full and the second is not: the round that met the limit is answered on
/// the second, in the same turn.
#[test]
fn a_limit_walks_past_a_full_fallback_to_the_next_name() {
    let mut l = on_a_limited_door("limit-walk", 1, 0);
    let out = l.say("say hello").expect("the second fallback took it");
    assert!(out.text.contains("SEATED"), "{}", out.text);
    assert_eq!(l.h.model_name(), "second/m-second");
    assert_eq!((l.first.rounds(), l.second.rounds()), (0, 1));
}

/// Every fallback is full: the session parks saying which seats it waits for, and an idle pass
/// moves it to the first that frees and takes the turn up there, long before the reset.
#[test]
fn a_limit_with_every_fallback_full_queues_for_the_first_seat_that_frees() {
    let mut l = on_a_limited_door("limit-queue", 1, 1);
    let said_so = l
        .say("say hello")
        .expect_err("nothing can take this turn yet")
        .to_string();
    assert!(
        said_so.starts_with("paused until ")
            && said_so.contains("a seat frees on")
            && said_so.contains("first/m-first")
            && said_so.contains("second/m-second"),
        "the park says what it waits for: {said_so}"
    );
    let reset = l.h.limit_park().expect("parked").reset_ms;

    l.clock.store(T0 + 60_000, Ordering::SeqCst);
    assert!(l.h.limit_due(), "the seats are asked before the reset");
    assert_eq!(idle_pass(&mut l.h), 0, "no seat, no turn");
    assert!(l.h.limit_park().is_some());
    assert!(
        !l.h.limit_due(),
        "the next ask is a beat away, or the idle loop spins"
    );
    assert_eq!(l.limited.rounds(), 1, "the limited door is not asked again");

    l.second.now_busy(0);
    l.clock.store(T0 + 120_000, Ordering::SeqCst);
    assert_eq!(idle_pass(&mut l.h), 1, "the freed seat took the turn");
    assert_eq!(l.h.model_name(), "second/m-second");
    assert!(l.h.limit_park().is_none());
    assert_eq!((l.first.rounds(), l.second.rounds()), (0, 1));
    assert_eq!(l.limited.rounds(), 1);
    assert_eq!(
        l.h.limit_return_at(),
        Some(reset),
        "the way back is owed at the reset"
    );
    let moved = said(&l.h, "model_fallback");
    assert!(
        moved.len() == 1 && moved[0].contains("second/m-second"),
        "the move is said once: {moved:?}"
    );
    let switched = l.h.hub.retained().iter().any(|e| {
        matches!(&e.event,
            letibot_sessionlog::event::SessionEvent::ProviderTrouble { switched_to: Some(to), .. }
                if to == "second/m-second")
    });
    assert!(switched, "a watcher told `limited` is told `switched` too");
}

/// A line that reaches the parked session once a seat is free moves it before the turn, rather
/// than waiting for the reset behind a door that is known to refuse.
#[test]
fn a_parked_session_moves_to_a_freed_seat_before_its_next_turn() {
    let mut l = on_a_limited_door("limit-next-turn", 1, 1);
    l.say("say hello").expect_err("parked");
    l.first.now_busy(0);
    let out = l.say("the check is green").expect("the seat is free");
    assert!(out.text.contains("SEATED"), "{}", out.text);
    assert_eq!(l.h.model_name(), "first/m-first");
    assert_eq!(l.limited.rounds(), 1);
}

/// A plan that still reports its window spent holds the park without a request, and that hold
/// keeps the place in line: the reset is hours away and the seat may be seconds.
#[test]
fn a_park_the_plan_holds_keeps_its_place_in_the_queue() {
    let mut l = on_a_limited_door("limit-plan-hold", 1, 1);
    l.say("say hello").expect_err("parked");
    let parked = l.h.limit_park().expect("parked").clone();
    l.h.hold_the_park_for_the_plan(&parked, parked.reset_ms);
    l.first.now_busy(0);
    l.clock.store(T0 + 60_000, Ordering::SeqCst);
    assert_eq!(idle_pass(&mut l.h), 1, "the freed seat took the turn");
    assert_eq!(l.h.model_name(), "first/m-first");
}

/// Once the reset has come the parked model is asked, not a fallback that has a seat by then.
#[test]
fn a_queued_park_past_its_reset_asks_its_own_model() {
    let mut l = on_a_limited_door("limit-queue-reset", 1, 1);
    l.say("say hello").expect_err("parked");
    let reset = l.h.limit_park().expect("parked").reset_ms;
    l.first.now_busy(0);
    l.clock.store(reset, Ordering::SeqCst);
    idle_pass(&mut l.h);
    assert_eq!((l.limited.rounds(), l.first.rounds()), (2, 1));
}
