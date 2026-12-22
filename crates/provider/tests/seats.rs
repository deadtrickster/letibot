//! What a model server's `/slots` says about its seats (R711), read the way the round check reads
//! it: through `seats`, which asks the server at most once per beat, and through `full_at`, which
//! decides whether a round may go.

use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use letibot_provider::seats::{self, Reading};

/// What to answer with, and how: a slot-list body, or a status that is not an answer.
#[derive(Clone)]
struct Answer {
    status: u16,
    body: String,
}

/// A server that answers `GET /slots` with what it is told to and counts the times it was asked.
/// Any other path is a 404, as a server that is not llama.cpp answers it.
fn slots_server() -> (String, Arc<Mutex<Answer>>, Arc<AtomicUsize>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/v1", listener.local_addr().unwrap());
    let answer = Arc::new(Mutex::new(Answer {
        status: 200,
        body: String::from("{\"slots\":[{\"id\":0,\"is_processing\":false}]}"),
    }));
    let asked = Arc::new(AtomicUsize::new(0));
    let (serving, counting) = (answer.clone(), asked.clone());
    std::thread::spawn(move || {
        for conn in listener.incoming() {
            let Ok(mut conn) = conn else { continue };
            let mut reader = BufReader::new(conn.try_clone().unwrap());
            let mut first = String::new();
            if reader.read_line(&mut first).is_err() {
                continue;
            }
            counting.fetch_add(1, Ordering::SeqCst);
            let (status, body) = {
                let said = serving.lock().unwrap_or_else(|e| e.into_inner()).clone();
                if first.split_whitespace().nth(1) == Some("/slots") {
                    (said.status, said.body)
                } else {
                    (404, "not found".to_string())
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
    (url, answer, asked)
}

fn say(answer: &Mutex<Answer>, body: &str) {
    *answer.lock().unwrap_or_else(|e| e.into_inner()) = Answer {
        status: 200,
        body: body.to_string(),
    };
}

fn refuse(answer: &Mutex<Answer>, status: u16, body: &str) {
    *answer.lock().unwrap_or_else(|e| e.into_inner()) = Answer {
        status,
        body: body.to_string(),
    };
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

/// The capacity is the SMALLER of the key and the seats the server lists: three sessions told to
/// share a one-slot box is one seat and a queue, and the queue is what the key exists to avoid.
#[test]
fn a_full_door_is_the_smaller_of_the_key_and_the_seats() {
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

/// The live read, in one test because the beat's cache is one per process: a server that says it
/// is full, then one with a seat free, then one that answers nothing at all. `seats` asks once per
/// beat and not once per round, two doors naming one server share the reading, and the sentence
/// about a server that says nothing is said once.
#[test]
fn a_server_is_asked_once_per_beat_and_a_mute_one_is_said_once() {
    let (url, answer, asked) = slots_server();
    seats::forget();
    say(
        &answer,
        r#"{"slots":[{"id":0,"is_processing":true},{"id":1,"is_processing":true}]}"#,
    );
    assert_eq!(
        seats::seats(&url),
        Reading::Seats { busy: 2, slots: 2 },
        "a full box"
    );
    assert_eq!(asked.load(Ordering::SeqCst), 1);
    // Asking again inside the beat spends no request: this is asked before every round of every
    // session on this box, and the server is one thing to ask.
    assert_eq!(seats::seats(&url), Reading::Seats { busy: 2, slots: 2 });
    assert_eq!(seats::seats(&url), Reading::Seats { busy: 2, slots: 2 });
    assert_eq!(asked.load(Ordering::SeqCst), 1, "the reading is cached");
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
    assert_eq!(asked.load(Ordering::SeqCst), 2);
    // A second door naming the same server shares the reading: the `/v1` is dropped, so it costs
    // nothing and cannot disagree with the first.
    let other = format!(
        "http://{}",
        url.trim_start_matches("http://").trim_end_matches("/v1")
    );
    assert_eq!(seats::seats(&other), Reading::Seats { busy: 0, slots: 2 });
    assert_eq!(asked.load(Ordering::SeqCst), 2, "one server, one reading");

    // A server that answers nothing is `Unknown`: a 404, a proxy's page, or no listener at all.
    refuse(&answer, 404, "{\"error\":\"unknown endpoint\"}");
    assert_eq!(seats::probe(&url), Reading::Unknown);
    // A gateway's HTML where a slot list should be is the same answer.
    say(&answer, "<html>gateway</html>");
    assert_eq!(seats::probe(&url), Reading::Unknown);
    assert!(seats::first_saying_unknown(&url), "the first time is said");
    assert!(!seats::first_saying_unknown(&url), "and not again");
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
