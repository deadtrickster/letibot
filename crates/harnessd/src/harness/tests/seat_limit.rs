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
    let bx = OwnBox::reading(tag, table);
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

/// The server says all three seats are working: an unasked move (a `[fallback]`'s, a limit's way
/// home) onto the door is refused with the numbers, and the session is left exactly where it was.
#[test]
fn a_full_door_is_not_switched_to_and_the_numbers_are_said() {
    let (url, _) = slots_server(200, &slot_list(3, 3));
    let (mut h, _bx) = opened_on("seat-full", &doors(&url, 3));
    let err = h
        .set_provider_unasked(Some(on("capped")))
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
        .set_provider_unasked(Some(on("capped")))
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
        .set_provider_unasked(Some(on("capped")))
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
        .set_provider_unasked(Some(on("capped")))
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

/// The same door answering rounds as well as probes: every completion is held open for `hold`,
/// and the server counts the requests it holds at once — the number the trouble line said `7/4`
/// for. `/slots` says its seats are all free: the requests this box itself is holding are the
/// one part of that count no reading of the server can be trusted to carry.
fn idle_llama(hold: std::time::Duration) -> (String, Arc<Mutex<(usize, usize)>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!(
        "http://{}/v1/chat/completions",
        listener.local_addr().unwrap()
    );
    // (in flight now, peak held at once)
    let live = Arc::new(Mutex::new((0usize, 0usize)));
    let serving = live.clone();
    std::thread::spawn(move || {
        for conn in listener.incoming() {
            let Ok(conn) = conn else { continue };
            let live = serving.clone();
            std::thread::spawn(move || {
                let mut conn = conn;
                let mut reader = BufReader::new(conn.try_clone().unwrap());
                let mut first = String::new();
                if reader.read_line(&mut first).is_err() {
                    return;
                }
                let asked = first.split_whitespace().nth(1).unwrap_or("").to_string();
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
                // The whole request is read before any answer: a socket closed with unread
                // bytes reaches the client as a reset, not as a refusal to count.
                let mut body = vec![0u8; length];
                if std::io::Read::read_exact(&mut reader, &mut body).is_err() {
                    return;
                }
                let (status, reason, ctype, answer) = match asked.as_str() {
                    "/slots" => (200, "OK", "application/json", slot_list(4, 0)),
                    "/v1/chat/completions" => {
                        {
                            let mut n = live.lock().unwrap_or_else(|e| e.into_inner());
                            n.0 += 1;
                            n.1 = n.1.max(n.0);
                        }
                        std::thread::sleep(hold);
                        {
                            let mut n = live.lock().unwrap_or_else(|e| e.into_inner());
                            n.0 -= 1;
                        }
                        (
                            200,
                            "OK",
                            "text/event-stream",
                            "data: {\"choices\":[{\"delta\":{\"content\":\"ok\"}}]}\n\n\
                             data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n\
                             data: [DONE]\n\n"
                                .to_string(),
                        )
                    }
                    _ => (404, "Not Found", "text/plain", "not found".to_string()),
                };
                let head = format!(
                    "HTTP/1.1 {status} {reason}\r\nContent-Type: {ctype}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    answer.len()
                );
                let _ = conn.write_all(head.as_bytes());
                let _ = conn.write_all(answer.as_bytes());
                let _ = conn.flush();
            });
        }
    });
    (url, live)
}

/// One round of the fixture's capped door against the stand-in: the six threads of the test
/// below are six sessions, six chunk pieces, whatever — a door's requests are its requests.
/// The door's address rides in the providers file, as it does for every real session.
fn one_round(providers: &std::path::Path, tag: &str) {
    let hub = Hub::new(tag);
    let pc = crate::config::ProviderConfig {
        name: "capped".into(),
        model: Some("m-capped".into()),
        api_key: Some("k".into()),
        thinking: false,
    };
    let p = crate::harness::open::build_provider(
        &pc,
        Some(providers),
        crate::harness::open::provider_notes(&hub),
        crate::leticode_config::Deadlines {
            slow_notice: std::time::Duration::from_secs(15),
            first_byte: std::time::Duration::from_secs(60),
            stream_silence: std::time::Duration::from_secs(60),
            answer: std::time::Duration::from_secs(600),
            prefill_poll: std::time::Duration::from_secs(1),
        },
        None,
        None,
        letibot_provider::budget::Budget::NONE,
        Some(tag),
        None,
        letibot_provider::priority::Waiting::nobody(),
        None,
    )
    .expect("the capped door builds");
    let items = [letibot_transcript::TranscriptItem::User {
        speaker: Default::default(),
        parts: vec![letibot_transcript::UserPart::Text { text: "hi".into() }],
    }];
    let req = letibot_backend::TurnRequest {
        system: "",
        tools_json: &[],
        items: &items,
        tail: &[],
        max_output_tokens: None,
        thinking: None,
        json: false,
    };
    p.complete(&req, &mut |_| letibot_backend::StreamFlow::Continue)
        .expect("the stub answers the round");
}

/// 7/4, this box's own doing: a door whose key says four seats and whose server says none of
/// them are working. Six requests leave this daemon at once — six sessions' rounds, six chunk
/// pieces, resends, whatever they are — and the server holds six, because the round check reads
/// the SERVER's count and nothing here tied this box's own sends to its key. `max_concurrent`
/// is how many rounds THIS box lets run on the door at once: it may never hold more of its own
/// requests there than the number it states, resends and chunk pieces counted.
#[test]
fn the_box_never_holds_more_of_its_own_requests_on_a_capped_door_than_the_key_allows() {
    let (url, live) = idle_llama(std::time::Duration::from_millis(800));
    let (_h, bx) = opened_on("seat-own-overrun", &doors(&url, 4));
    let providers = bx.providers().to_path_buf();
    let mut rounds = Vec::new();
    for i in 0..6 {
        let providers = providers.clone();
        rounds.push(std::thread::spawn(move || {
            one_round(&providers, &format!("seat-own-overrun-{i}"))
        }));
    }
    for r in rounds {
        r.join().expect("every round ends");
    }
    let (_now, peak) = *live.lock().unwrap_or_else(|e| e.into_inner());
    assert!(
        peak <= 4,
        "the box put {peak} requests on a door whose key allows four at once"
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

/// The server says three seats and none of them working, and the round still waits: the box
/// itself holds all three as its own open requests — the 7/4 trouble line with the 7 accounted
/// for. The reading is the fleet's and up to two seconds stale; the box's own count is the part
/// of it that cannot lie about this box, and the wait reads the larger of the two.
#[test]
fn a_round_waits_when_this_box_holds_every_seat_its_key_allows() {
    let (url, _) = slots_server(200, &slot_list(3, 0));
    let (mut h, _bx) = opened_on("seat-own-wait", &doors(&url, 3));
    h.set_provider(Some(on("capped")))
        .expect("three free seats at the move");
    let mut held: Vec<letibot_provider::seats::Hold> = (0..3)
        .map(|_| letibot_provider::seats::take(&url, Some(3)).expect("a seat under the key"))
        .collect();
    let last = held.pop().expect("three seats were taken");
    let freeing = std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(500));
        drop(last);
    });
    assert_eq!(
        h.wait_for_a_seat()
            .expect("the wait ends when one of the box's own requests comes back"),
        crate::harness::seats::SeatWait::Free
    );
    freeing.join().expect("the release ran");
    let waits = said(&h, "model_seat_wait");
    assert_eq!(waits.len(), 1, "the wait is said once: {waits:?}");
    assert!(
        waits[0].contains("capped") && waits[0].contains("3/3"),
        "the trouble line carries the box's own numbers: {waits:?}"
    );
}

/// A MOVE onto a door this box has filled with its own requests is refused with the numbers,
/// though the server's reading still calls every seat free: the key bounds this box's rounds
/// on the door, and an unasked move that would add a fifth is the same overrun in another shape.
#[test]
fn a_move_onto_a_door_this_box_itself_has_filled_is_refused() {
    let (url, _) = slots_server(200, &slot_list(3, 0));
    let (mut h, _bx) = opened_on("seat-own-move", &doors(&url, 3));
    let _held: Vec<_> = (0..3)
        .map(|_| letibot_provider::seats::take(&url, Some(3)).expect("a seat under the key"))
        .collect();
    let err = h
        .set_provider_unasked(Some(on("capped")))
        .expect_err("all three seats are this box's own open requests");
    let msg = err.to_string();
    assert!(
        msg.contains("capped") && msg.contains("3/3"),
        "the refusal names the door and the box's own count: {msg}"
    );
    assert!(
        h.model_name().starts_with("plain"),
        "a refusal leaves the session where it was: {}",
        h.model_name()
    );
}
