//! The box's own seat count: what one daemon holds on one door, bounded by that door's
//! `max_concurrent` whatever the server's reading says or is two seconds from saying. This is
//! the half the fleet's gauges cannot carry — the requests THIS process has open — and the
//! reason one daemon came to show `7/4 busy` on a four-seat door: six senders checked a cached
//! reading that said three of four, and all six posted.

use std::io::Write;
use std::net::TcpListener;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use letibot_backend::{MessagesBackend, StreamFlow, TurnRequest};
use letibot_provider::openai::OpenAiProvider;
use letibot_provider::seats::{self, Hold};
use letibot_transcript::{TranscriptItem, UserPart};

mod common;

const ANSWER: &str = "data: {\"choices\":[{\"delta\":{\"content\":\"it says hi\"}}]}\n\n\
data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n\
data: [DONE]\n\n";

/// A stand-in llama: an idle `/slots`, no `parallel_max` to say, and a
/// `/v1/chat/completions` answered after `hold` — counting every request it takes at once and
/// every request that reached it at all. A request the daemon holds at its gate never shows up
/// in `posts`, which is the half of the test below that matters.
fn llama(hold: Duration) -> (String, Arc<AtomicUsize>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!(
        "http://{}/v1/chat/completions",
        listener.local_addr().unwrap()
    );
    let posts = Arc::new(AtomicUsize::new(0));
    let serving = posts.clone();
    std::thread::spawn(move || {
        for conn in listener.incoming() {
            let Ok(mut conn) = conn else { continue };
            let posts = serving.clone();
            std::thread::spawn(move || {
                let Ok(req) = common::read_request(&mut conn) else {
                    return;
                };
                let (status, body) = match req.path() {
                    "/slots" => (
                        200,
                        String::from("{\"slots\":[{\"id\":0,\"is_processing\":false}]}"),
                    ),
                    "/v1/chat/completions" => {
                        posts.fetch_add(1, Ordering::SeqCst);
                        std::thread::sleep(hold);
                        (200, ANSWER.to_string())
                    }
                    _ => (404, String::from("not found")),
                };
                let ctype = if req.path() == "/v1/chat/completions" {
                    "text/event-stream"
                } else {
                    "application/json"
                };
                let reason = if status == 200 { "OK" } else { "Not Found" };
                let head = format!(
                    "HTTP/1.1 {status} {reason}\r\nContent-Type: {ctype}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = conn.write_all(head.as_bytes());
                let _ = conn.write_all(body.as_bytes());
                let _ = conn.flush();
            });
        }
    });
    (url, posts)
}

/// The capped door of the fixture, as a client: the address and the key ride in the file, as
/// they do for every real session.
fn capped_door(url: &str, tag: &str, seats: usize) -> OpenAiProvider {
    let dir = std::env::temp_dir().join(format!("letibot-seat-cap-{tag}"));
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("providers.toml");
    std::fs::write(
        &file,
        format!(
            "[provider.capped]\nprotocol = \"chat-completions\"\nurl = \"{url}\"\n\
             key = \"k\"\nmodel = \"m\"\nmax_concurrent = {seats}\n"
        ),
    )
    .unwrap();
    let preset = letibot_provider::registry::lookup("capped", Some(&file)).expect("the door");
    let creds =
        letibot_provider::keys::resolve(preset, None, Some(&file)).expect("the door's inline key");
    OpenAiProvider::new(preset, Some("m"), creds).with_seat("capped", Some(&file))
}

/// One completion of "hi". The error is a `String`, not a `Box<dyn Error>`: the wire test
/// below posts this from another thread, and a bare `dyn Error` is not `Send`.
fn ask(p: &dyn MessagesBackend) -> Result<(), String> {
    let items = [TranscriptItem::User {
        speaker: Default::default(),
        parts: vec![UserPart::Text { text: "hi".into() }],
    }];
    let req = TurnRequest {
        system: "",
        tools_json: &[],
        items: &items,
        tail: &[],
        max_output_tokens: None,
        thinking: None,
        json: false,
    };
    p.complete(&req, &mut |_| StreamFlow::Continue)
        .map(|_| ())
        .map_err(|e| e.to_string())
}

/// The ledger itself: `take` counts against the cap, the cap holds, and the seat comes back
/// when the holder drops it — which is what a finished round, a failed round and an unwound
/// one all do.
#[test]
fn take_counts_holds_and_returns() {
    let (url, _posts) = llama(Duration::from_millis(10));
    let a = seats::take(&url, Some(2)).expect("the first seat");
    let b = seats::take(&url, Some(2)).expect("the second seat");
    assert_eq!(seats::held(&url), 2, "both seats are counted");

    // The third asks while both are held: it waits, and the count never passes the cap.
    let (tx, rx) = std::sync::mpsc::channel::<usize>();
    let door = url.clone();
    let waiter = std::thread::spawn(move || {
        let _c = seats::take(&door, Some(2));
        let held = seats::held(&door);
        let _ = tx.send(held);
    });
    assert!(
        rx.recv_timeout(Duration::from_millis(400)).is_err(),
        "the cap holds: the third request is waiting, not posted"
    );
    drop(a);
    let held = rx
        .recv_timeout(Duration::from_secs(5))
        .expect("a free seat wakes it");
    assert_eq!(
        held, 2,
        "the count passed from the dropped seat to the woken one"
    );
    waiter.join().expect("the waiter ended");
    drop(b);
    assert_eq!(seats::held(&url), 0, "every seat came back");
}

/// A door with no key and a door that is not http gate nothing and count nothing: today's
/// request, exactly.
#[test]
fn a_door_without_a_limit_counts_nothing() {
    let (url, _posts) = llama(Duration::from_millis(10));
    assert!(seats::take(&url, None).is_none());
    assert!(seats::take("not-a-url", Some(2)).is_none());
    assert_eq!(seats::held(&url), 0);
}

/// The completion is the unit of the seat: while the box holds its last seat on the door, a
/// request that would overrun the cap does not reach the wire at all — and goes the moment the
/// seat returns. This is the chunk summary, the fold pass and the resend: every one of them
/// posts through `complete`, so every one of them is bounded.
#[test]
fn a_request_waits_for_its_seat_before_it_touches_the_wire() {
    let (url, posts) = llama(Duration::from_millis(10));
    let p = capped_door(&url, "wire", 1);
    let fill: Hold = seats::take(&url, Some(1)).expect("the one seat the key allows");

    let t = std::thread::spawn(move || ask(&p));
    // Long enough for an ungated request to have posted and been answered.
    std::thread::sleep(Duration::from_millis(400));
    assert_eq!(
        posts.load(Ordering::SeqCst),
        0,
        "the box holds its cap: the request waits at the gate, unseen by the server"
    );
    drop(fill);
    let started = Instant::now();
    t.join().expect("the round ends").expect("the stub answers");
    assert!(
        started.elapsed() < Duration::from_secs(10),
        "the seat came back and the request went"
    );
    assert_eq!(
        posts.load(Ordering::SeqCst),
        1,
        "exactly one request went out"
    );
    assert_eq!(
        seats::held(&url),
        0,
        "and its seat came back with the answer"
    );
}

/// A seat is one request's, not one connection's: a second completion — the retry ladder's
/// resend, the next round, the next chunk piece — asks for its own seat and gets the same one
/// the first returned. Two serial rounds on a one-seat door are two posts, never a deadlock.
#[test]
fn the_seat_is_asked_again_by_every_request_and_leaks_none() {
    let (url, posts) = llama(Duration::from_millis(10));
    let p = capped_door(&url, "resend", 1);
    ask(&p).expect("the first round");
    ask(&p).expect("the second round goes on the seat the first returned");
    assert_eq!(posts.load(Ordering::SeqCst), 2);
    assert_eq!(
        seats::held(&url),
        0,
        "nothing is left held after the answers"
    );
}
