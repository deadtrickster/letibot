//! What a model server says about its own seats, read the way the round check reads it:
//! through `seats`, which asks the server at most once per beat, and through `full_at`, which
//! decides whether a round may go.
//!
//! The busy count comes from `GET /metrics` and the capacity from `max_concurrent`, capped by
//! `/props` `parallel_max`: a `--parallel-max` server opens seats on demand, so its slot list shows
//! what exists now, never the maximum. `/slots` is read when `/metrics` is absent or unparsable.

use std::collections::BTreeMap;
use std::io::Write;
use std::net::TcpListener;
use std::sync::{Arc, Mutex};

use letibot_provider::seats::{self, Reading};

mod common;

/// What to answer each probe path with. `None` for `/metrics` or `/props` is the 404 a build that
/// does not have that endpoint — or a proxy in front of one — answers with.
#[derive(Clone)]
struct Answer {
    status: u16,
    body: String,
    metrics: Option<String>,
    props: Option<String>,
}

/// How many times each path was asked. The beat's cache is one request per PATH — a server with no
/// `/metrics` costs the gauges question and the `/slots` fallback, and no more than that per beat.
#[derive(Default)]
struct Asks(Mutex<BTreeMap<String, usize>>);

impl Asks {
    fn hit(&self, path: &str) {
        let mut held = self.0.lock().unwrap_or_else(|e| e.into_inner());
        *held.entry(path.to_string()).or_default() += 1;
    }

    fn times(&self, path: &str) -> usize {
        *self
            .0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(path)
            .unwrap_or(&0)
    }
}

/// A server that answers `GET /slots`, `GET /metrics` and `GET /props` with what it is told to and
/// counts the times each was asked. Any other path is a 404, as a server that is not llama.cpp
/// answers it.
fn slots_server() -> (String, Arc<Mutex<Answer>>, Arc<Asks>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/v1", listener.local_addr().unwrap());
    let answer = Arc::new(Mutex::new(Answer {
        status: 200,
        body: String::from("{\"slots\":[{\"id\":0,\"is_processing\":false}]}"),
        metrics: None,
        props: None,
    }));
    let asks = Arc::new(Asks::default());
    let (serving, counting) = (answer.clone(), asks.clone());
    std::thread::spawn(move || {
        for conn in listener.incoming() {
            let Ok(mut conn) = conn else { continue };
            let Ok(req) = common::read_request(&mut conn) else {
                continue;
            };
            let path = req.path().to_string();
            counting.hit(&path);
            let (status, body) = {
                let said = serving.lock().unwrap_or_else(|e| e.into_inner()).clone();
                match path.as_str() {
                    "/slots" => (said.status, said.body),
                    "/metrics" => match said.metrics {
                        Some(body) => (200, body),
                        None => (404, "not found".to_string()),
                    },
                    "/props" => match said.props {
                        Some(body) => (200, body),
                        None => (404, "not found".to_string()),
                    },
                    _ => (404, "not found".to_string()),
                }
            };
            let reason = if status == 200 { "OK" } else { "Not Found" };
            let head = format!(
                "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n",
                body.len()
            );
            let _ = conn.write_all(head.as_bytes());
            let _ = conn.write_all(body.as_bytes());
            common::finish(conn);
        }
    });
    (url, answer, asks)
}

fn say(answer: &Mutex<Answer>, body: &str) {
    let mut said = answer.lock().unwrap_or_else(|e| e.into_inner());
    said.status = 200;
    said.body = body.to_string();
}

fn refuse(answer: &Mutex<Answer>, status: u16, body: &str) {
    let mut said = answer.lock().unwrap_or_else(|e| e.into_inner());
    said.status = status;
    said.body = body.to_string();
}

/// What the server publishes at `/metrics` or `/props`.
fn publish(answer: &Mutex<Answer>, path: &str, body: &str) {
    let mut said = answer.lock().unwrap_or_else(|e| e.into_inner());
    match path {
        "/metrics" => said.metrics = Some(body.to_string()),
        "/props" => said.props = Some(body.to_string()),
        other => panic!("this stand-in does not publish {other}"),
    }
}

/// llama-server's `/metrics`: the two gauges in the server's own spelling, with the HELP and TYPE
/// comment lines a real body carries.
fn metrics(processing: u64, deferred: u64) -> String {
    format!(
        "# HELP llamacpp:requests_processing Number of requests processing\n\
         # TYPE llamacpp:requests_processing gauge\n\
         llamacpp:requests_processing {processing}\n\
         # HELP llamacpp:requests_deferred Number of requests deferred\n\
         # TYPE llamacpp:requests_deferred gauge\n\
         llamacpp:requests_deferred {deferred}\n"
    )
}

/// One seat, working or idle — what `--parallel 1` lists whatever else the box is doing.
fn one_slot(working: bool) -> String {
    format!(r#"{{"pool_size":399360,"slots":[{{"id":0,"is_processing":{working}}}]}}"#)
}

/// A door URL is asked at its origin: the `/v1` is not part of the slot list's path, and every
/// door naming the same server shares one reading.
#[test]
fn the_slot_list_is_asked_at_the_origin() {
    assert_eq!(
        seats::seats_url("http://192.168.1.169:18091/v1").as_deref(),
        Some("http://192.168.1.169:18091/slots")
    );
    assert_eq!(
        seats::seats_url("https://api.deepseek.com/chat/completions").as_deref(),
        Some("https://api.deepseek.com/slots")
    );
    // A door that is not http has no seat list to ask, which is not an error: it is no answer.
    assert_eq!(seats::seats_url("anthropic://x"), None);
    // The gauges and the properties are at the same origin, and the `/v1` is dropped there too.
    assert_eq!(
        seats::metrics_url("http://192.168.1.169:18091/v1").as_deref(),
        Some("http://192.168.1.169:18091/metrics")
    );
    assert_eq!(
        seats::props_url("http://192.168.1.169:18091/v1/chat/completions").as_deref(),
        Some("http://192.168.1.169:18091/props")
    );
    assert_eq!(seats::metrics_url("anthropic://x"), None);
}

/// Both shapes llama.cpp has served, and the two ways a slot says it is working.
#[test]
fn a_slot_list_is_read_whichever_shape_the_server_uses() {
    let full = r#"{"pool_size":399360,"slots":[
        {"id":0,"is_processing":true,"id_task":4917},
        {"id":1,"is_processing":true,"id_task":4918},
        {"id":2,"is_processing":false,"id_task":-1}]}"#;
    assert_eq!(
        seats::parse(full),
        Reading::Seats { busy: 2, slots: 3 },
        "the object shape"
    );
    // An older build answers a bare array and carries no `is_processing`: a slot holding a task
    // (-1 is the idle marker) is the one working.
    let old = r#"[{"id":0,"id_task":-1},{"id":1,"id_task":7}]"#;
    assert_eq!(
        seats::parse(old),
        Reading::Seats { busy: 1, slots: 2 },
        "the bare array"
    );
    // A server built with `-np 0` lists no slots and runs every request against one shared
    // context: that is not a statement about seats, and acting on it would park every round.
    assert_eq!(seats::parse(r#"{"slots":[]}"#), Reading::Unknown);
    assert_eq!(seats::parse("[]"), Reading::Unknown);
    // Anything that is not a slot list is no answer either, said as a value and not a failure.
    for body in [
        "",
        "not json",
        "{\"error\":\"no\"}",
        "{\"slots\":{}}",
        "<html>proxy</html>",
    ] {
        assert_eq!(seats::parse(body), Reading::Unknown, "{body}");
    }
}

/// The two gauges, out of the body a llama-server answers with, and out of the JSON shape a proxy
/// republishes them in. One gauge alone is an answer with the other at none; neither is not.
#[test]
fn the_gauges_are_read_out_of_the_metrics_body() {
    assert_eq!(seats::parse_metrics(&metrics(2, 1)), Some((2, 1)));
    assert_eq!(seats::parse_metrics(&metrics(0, 0)), Some((0, 0)));
    // A sample with labels is the same gauge.
    assert_eq!(
        seats::parse_metrics(
            "llamacpp:requests_processing{model=\"m\"} 3\nllamacpp:requests_deferred 0\n"
        ),
        Some((3, 0)),
        "labels are dropped"
    );
    // The JSON shape, with and without the `gauges` wrapper.
    assert_eq!(
        seats::parse_metrics(r#"{"gauges":{"requests_processing":1,"requests_deferred":4}}"#),
        Some((1, 4))
    );
    assert_eq!(
        seats::parse_metrics(r#"{"requests_processing":2}"#),
        Some((2, 0)),
        "one gauge is an answer with the other none"
    );
    // Nothing to read: an absent endpoint's HTML, an empty body, a JSON body that carries neither.
    for body in [
        "",
        "not metrics",
        "<html>proxy</html>",
        "{}",
        "{\"error\":\"no\"}",
    ] {
        assert_eq!(seats::parse_metrics(body), None, "{body}");
    }
}

/// `/props` `parallel_max` is the most seats the server will ever open. Its absence is the answer
/// every build before the fork that publishes it gives, and a 0 — which no server runs with, and
/// which read as a capacity would park every round — is no answer either.
#[test]
fn the_parallel_max_is_read_out_of_the_props_body() {
    assert_eq!(
        seats::parse_parallel_max(r#"{"model_path":"m.gguf","total_slots":1,"parallel_max":2}"#),
        Some(2)
    );
    assert_eq!(seats::parse_parallel_max(r#"{"total_slots":1}"#), None);
    assert_eq!(seats::parse_parallel_max(r#"{"parallel_max":0}"#), None);
    for body in ["", "not json", "<html>proxy</html>"] {
        assert_eq!(seats::parse_parallel_max(body), None, "{body}");
    }
}

/// The slot-list reading caps the key at the seats it lists: that is the FALLBACK's rule, and the
/// only case where the server's own count of seats is the capacity. Three sessions told to share a
/// one-slot box that says so is one seat and a queue, and the queue is what the key exists to avoid.
#[test]
fn the_slot_list_caps_the_key_when_it_is_all_the_server_answers() {
    let three = Reading::Seats { busy: 2, slots: 3 };
    assert!(!three.full_at(3), "two of three is a seat left");
    assert!(
        !three.full_at(5),
        "a key above the seats cannot make it fuller"
    );
    assert!(three.full_at(2), "at the key it is full");
    assert!(three.full_at(1), "and below it");
    let one = Reading::Seats { busy: 1, slots: 1 };
    assert!(one.full_at(3), "one busy slot is full under a key of 3");
    assert_eq!(one.numbers(3), Some((1, 1)), "the sentence says 1/1");
    assert_eq!(three.numbers(3), Some((2, 3)));
    // A question nobody answered is never full: a missing `/slots` does not stop a turn.
    assert!(!Reading::Unknown.full_at(1));
    assert_eq!(Reading::Unknown.numbers(3), None);
}

/// A box with `--parallel 1 --parallel-max 2`, told `max_concurrent = 2`. The slot
/// list shows the one seat that exists, the gauges say one request is working, and the second seat
/// is opened when the next request arrives — so the door is NOT full and the round goes.
#[test]
fn a_seat_the_server_has_not_opened_yet_is_still_a_seat() {
    let (url, answer, _) = slots_server();
    say(&answer, &one_slot(true));
    publish(&answer, "/metrics", &metrics(1, 0));
    let reading = seats::probe(&url);
    assert!(
        !reading.full_at(2),
        "one working of two, whatever the slot list says: {reading:?}"
    );
    assert_eq!(
        reading.numbers(2),
        Some((1, 2)),
        "the trouble line says 1/2, not 1/1"
    );
}

/// Two requests working is the box full even though its slot list still carries one entry — and
/// one working request on a box whose list carries one IDLE entry is not full either, which is the
/// same list read the other way.
#[test]
fn the_gauges_are_the_busy_count_and_not_the_slot_list() {
    let (url, answer, _) = slots_server();
    say(&answer, &one_slot(false));
    publish(&answer, "/metrics", &metrics(2, 0));
    let reading = seats::probe(&url);
    assert!(
        reading.full_at(2),
        "two working of two, though the list shows one idle slot: {reading:?}"
    );
    assert_eq!(reading.numbers(2), Some((2, 2)));
}

/// `requests_deferred` is the queue inside the server. A request waiting there holds no seat, and a
/// door with all seats working and one waiting is not a door to hand another round to.
#[test]
fn a_request_queued_inside_the_server_is_a_seat_taken() {
    let (url, answer, _) = slots_server();
    say(&answer, &one_slot(false));
    publish(&answer, "/metrics", &metrics(1, 1));
    let reading = seats::probe(&url);
    assert!(
        reading.full_at(2),
        "one working and one queued on a key of 2: {reading:?}"
    );
    assert_eq!(reading.numbers(2), Some((2, 2)));
    assert!(
        !reading.full_at(3),
        "a key of 3 has room for the queued one"
    );
}

/// `/props` `parallel_max` caps the key from above: `max_concurrent = 2` on a `--parallel-max 1`
/// box is one seat, because the server will never open the second one.
#[test]
fn a_stated_parallel_max_caps_the_key() {
    let (url, answer, _) = slots_server();
    say(&answer, &one_slot(false));
    publish(&answer, "/metrics", &metrics(1, 0));
    publish(&answer, "/props", r#"{"total_slots":1,"parallel_max":1}"#);
    let reading = seats::probe(&url);
    assert!(
        reading.full_at(2),
        "the server will never open a second seat: {reading:?}"
    );
    assert_eq!(reading.numbers(2), Some((1, 1)), "the sentence says 1/1");
    // The key still caps from below: a `parallel_max` of 8 does not make a key of 2 into 8 seats.
    // A second server answers that one, because a startup fact is remembered per server.
    let (wide_url, wide_answer, _) = slots_server();
    say(&wide_answer, &one_slot(false));
    publish(&wide_answer, "/metrics", &metrics(1, 0));
    publish(
        &wide_answer,
        "/props",
        r#"{"total_slots":1,"parallel_max":8}"#,
    );
    let wide = seats::probe(&wide_url);
    assert!(!wide.full_at(2), "one working of the key's two: {wide:?}");
    assert_eq!(wide.numbers(2), Some((1, 2)));
}

/// With no `/metrics` to read — every llama.cpp build that predates the gauges, and every proxy in
/// front of one — the reading is today's: the slot list, with the slot list's cap. And the absent
/// gauges do not buy a `/props` request: the cap only matters to a reading that has gauges.
#[test]
fn no_metrics_falls_back_to_the_slot_list() {
    let (url, answer, asks) = slots_server();
    say(&answer, &one_slot(true));
    assert_eq!(
        seats::probe(&url),
        Reading::Seats { busy: 1, slots: 1 },
        "the slot list, as it was before the gauges"
    );
    assert!(
        seats::probe(&url).full_at(2),
        "and the fallback's cap: the smaller of the key and the list"
    );
    assert_eq!(
        asks.times("/props"),
        0,
        "no gauges, no use for parallel_max"
    );
}

/// A `/metrics` that answers with something that is not gauges is the same absence: a proxy's page
/// on a port the server's own metrics would have been on must not read as an idle box.
#[test]
fn an_unparsable_metrics_body_falls_back_to_the_slot_list() {
    let (url, answer, _) = slots_server();
    say(&answer, &one_slot(true));
    publish(&answer, "/metrics", "<html>gateway</html>");
    assert_eq!(
        seats::probe(&url),
        Reading::Seats { busy: 1, slots: 1 },
        "unparsable gauges are no gauges"
    );
    // A 500 where the gauges should be is the same answer.
    refuse(&answer, 200, &one_slot(false));
    publish(&answer, "/metrics", "");
    assert_eq!(seats::probe(&url), Reading::Seats { busy: 0, slots: 1 });
}

/// The live read, in ONE test because the beat's cache is one per process: a test that went
/// through `seats` and counted the requests it spent would be unsettled by another test's
/// `forget`, so only this one does. It covers a full box, the gauges a box starts publishing, the
/// startup cap behind them, and a server that answers nothing at all: `seats` asks once per beat
/// and not once per round, the cap is asked once per server rather than once per beat, and the
/// sentence about a server that says nothing is said once.
#[test]
fn a_server_is_asked_once_per_beat_and_a_mute_one_is_said_once() {
    let (url, answer, asks) = slots_server();
    say(
        &answer,
        r#"{"slots":[{"id":0,"is_processing":true},{"id":1,"is_processing":true}]}"#,
    );
    assert_eq!(
        seats::seats(&url),
        Reading::Seats { busy: 2, slots: 2 },
        "a full box, read off the slot list while it answers no gauges"
    );
    assert_eq!(asks.times("/slots"), 1);
    // Asking again inside the beat spends no request: this is asked before every round of every
    // session on this box, and the server is one thing to ask.
    assert_eq!(seats::seats(&url), Reading::Seats { busy: 2, slots: 2 });
    assert_eq!(seats::seats(&url), Reading::Seats { busy: 2, slots: 2 });
    assert_eq!(asks.times("/slots"), 1, "the reading is cached");
    assert_eq!(
        asks.times("/metrics"),
        1,
        "the gauges are asked on the same beat and cached with the reading"
    );
    assert_eq!(asks.times("/props"), 0, "no gauges, no use for the cap");
    // Forgetting it — which is what the beat's expiry does — spends one request and reads the new
    // answer, so a seat freed is seen.
    seats::forget();
    say(
        &answer,
        r#"{"slots":[{"id":0,"is_processing":false},{"id":1,"is_processing":false}]}"#,
    );
    assert_eq!(
        seats::seats(&url),
        Reading::Seats { busy: 0, slots: 2 },
        "a seat freed"
    );
    assert_eq!(asks.times("/slots"), 2);
    // A second door naming the same server shares the reading: the `/v1` is dropped, so it costs
    // nothing and cannot disagree with the first.
    let other = format!(
        "http://{}",
        url.trim_start_matches("http://").trim_end_matches("/v1")
    );
    assert_eq!(seats::seats(&other), Reading::Seats { busy: 0, slots: 2 });
    assert_eq!(asks.times("/slots"), 2, "one server, one reading");
    // The box starts publishing its gauges. The reading that counts requests needs no list of
    // seats, so the slot list is not asked a second time, and the startup cap behind the gauges is
    // asked once for its own window rather than once per beat.
    seats::forget();
    publish(&answer, "/metrics", &metrics(1, 0));
    publish(&answer, "/props", r#"{"total_slots":1,"parallel_max":2}"#);
    assert_eq!(
        seats::seats(&url).numbers(2),
        Some((1, 2)),
        "one working of the two the key allows, though the list shows one seat"
    );
    assert_eq!(seats::seats(&url).numbers(2), Some((1, 2)));
    assert_eq!(asks.times("/metrics"), 3, "one gauge read per beat");
    assert_eq!(
        asks.times("/slots"),
        2,
        "a box with gauges is not asked its slots"
    );
    assert_eq!(
        asks.times("/props"),
        1,
        "one /props for the whole window, however many beats it covers"
    );
    // The next beat re-reads the gauges — a request that started in the meantime has to be seen —
    // and `forget` is a restart of all the asking, so the cap goes with the reading.
    seats::forget();
    publish(&answer, "/metrics", &metrics(2, 0));
    assert_eq!(
        seats::seats(&url).numbers(2),
        Some((2, 2)),
        "two working of two is the door full"
    );
    assert_eq!(asks.times("/metrics"), 4);
    assert_eq!(asks.times("/props"), 2);

    // A server that answers nothing is `Unknown`: a 404, a proxy's page, or no listener at all.
    // A fresh one, because the box above has been publishing its gauges since. Its absent `/props`
    // is remembered as an answer of its own: one request for the server, not one per round.
    let (mute, mute_answer, asked) = slots_server();
    refuse(&mute_answer, 404, "{\"error\":\"unknown endpoint\"}");
    assert_eq!(seats::probe(&mute), Reading::Unknown);
    assert_eq!(
        seats::parallel_max(&mute),
        None,
        "no /props answer is an answer"
    );
    assert_eq!(seats::parallel_max(&mute), None);
    assert_eq!(
        asked.times("/props"),
        1,
        "and it costs one request, not two"
    );
    // A gateway's HTML where a slot list should be is the same answer.
    say(&mute_answer, "<html>gateway</html>");
    assert_eq!(seats::probe(&mute), Reading::Unknown);
    assert!(seats::first_saying_unknown(&mute), "the first time is said");
    assert!(!seats::first_saying_unknown(&mute), "and not again");
    assert!(
        !seats::first_saying_unknown("anthropic://x"),
        "a door with no seat list to ask has nothing to say"
    );
    // A port nobody listens on is the same answer, not a failure.
    let dead = {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = l.local_addr().unwrap();
        drop(l);
        format!("http://{addr}/v1")
    };
    assert_eq!(seats::probe(&dead), Reading::Unknown);
    assert_eq!(seats::seats(&dead), Reading::Unknown);
    assert_eq!(seats::seats(&dead), Reading::Unknown, "and cached");
    // A new question - which is what the longer patience for an unanswered one is - may be said.
    seats::forget();
    assert!(
        seats::first_saying_unknown(&dead),
        "a new question may be said again"
    );
}

/// A door that is not http has no `/props` to ask, which is not an error: it is no answer.
#[test]
fn a_door_that_is_not_http_asks_nothing() {
    assert_eq!(seats::parallel_max("anthropic://x"), None);
}

/// The seats at work, for a head to draw: a queued request holds none, the server's own maximum
/// wins over the key, and gauges that count nothing are not an answer.
#[test]
fn the_working_seats_leave_the_line_out() {
    let gauges = |working, max| Reading::Metrics {
        working,
        queued: 2,
        max,
    };
    assert_eq!(gauges(4, Some(4)).working_of(None), Some((4, 4)));
    assert_eq!(gauges(4, Some(4)).working_of(Some(2)), Some((4, 4)));
    assert_eq!(gauges(3, None).working_of(Some(2)), Some((2, 2)));
    assert_eq!(gauges(3, None).working_of(None), None);
    assert_eq!(gauges(0, Some(4)).working_of(None), None);
    assert_eq!(
        Reading::Seats { busy: 1, slots: 2 }.working_of(None),
        Some((1, 2))
    );
    assert_eq!(Reading::Unknown.working_of(Some(4)), None);
}
