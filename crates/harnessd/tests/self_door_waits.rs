//! A `hosting = "self"` door that refuses a connection is usually our own server restarting,
//! so a refused connection is retried briefly (three tries over five seconds) and answers
//! when the door comes back inside that bound. A cloud door keeps the fail-fast.
//!
//! An outage is probed quickly at first and then every few seconds, up to half an hour in total,
//! and the waiting is said once as a notice, not per attempt. The round is sent again only once the
//! door answers its probe.

use std::io::Write;
use std::net::{TcpListener, TcpStream};
use std::time::{Duration, Instant};

use letibot_harnessd::config::{Config, ProviderConfig, Seat};
use letibot_harnessd::harness::Harness;
use letibot_harnessd::turn_tail::{Bare, Door, run_turn};
use letibot_harnessd::{Dialect, Parts};
use letibot_sessionlog::SessionEvent;
use letibot_sessionlog::hub::Hub;

mod support;

use support::stub::{answer_probe, is_probe, read_request};

const PROMPT: &str = "say hello";
const ANSWER: &str = "the-self-door-answered";

fn answer(mut s: TcpStream) {
    let body = format!(
        "data: {{\"choices\":[{{\"delta\":{{\"content\":\"{ANSWER}\"}}}}]}}\n\n\
         data: {{\"choices\":[{{\"delta\":{{}},\"finish_reason\":\"stop\"}}]}}\n\n\
         data: [DONE]\n\n"
    );
    let _ = write!(
        s,
        "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\n\
         Connection: close\r\n\r\n{body}",
        body.len()
    );
    let _ = s.flush();
}

fn serve_on(port: u16) {
    let listener = TcpListener::bind(("127.0.0.1", port)).expect("the port rebinds");
    for stream in listener.incoming() {
        let Ok(mut s) = stream else { continue };
        let (line, body) = read_request(s.try_clone().expect("clone"));
        // The restart watch's cheap probe: the door answers again, so the round goes out again.
        if line.starts_with("GET /health") || line.starts_with("GET /v1/models") {
            let _ = s.write_all(
                b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 2\r\n\r\n{}",
            );
            let _ = s.flush();
            continue;
        }
        if is_probe(&line, &body) {
            let _ = answer_probe(s);
            continue;
        }
        if line.starts_with("GET /props") {
            let _ = s.write_all(
                b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 2\r\n\r\n{}",
            );
            let _ = s.flush();
            continue;
        }
        std::thread::spawn(move || answer(s));
    }
}

fn dead_port() -> u16 {
    let l = TcpListener::bind("127.0.0.1:0").expect("an ephemeral port");
    let port = l.local_addr().unwrap().port();
    drop(l);
    port
}

fn config(scratch: &std::path::Path, tag: &str, door: &str) -> Config {
    let ws = scratch.join(format!("ws-{tag}"));
    std::fs::create_dir_all(&ws).expect("workspace");
    let mut cfg = Config::for_this_box(&ws);
    cfg.dialect = Dialect::Qwen;
    cfg.seat = Seat::Leticode;
    cfg.unconfined = true;
    cfg.allow_bash = false;
    cfg.vocab_gguf = None;
    cfg.web_search = None;
    cfg.permission = Vec::new();
    cfg.auto_compact = false;
    cfg.context_window = Some(8_000_000);
    cfg.http_retries = 1;
    cfg.endpoint_waits = vec![Duration::from_secs(2)];
    cfg.provider = Some(ProviderConfig {
        name: door.to_string(),
        model: Some("m".into()),
        api_key: Some("sk-test".into()),
        thinking: false,
    });
    cfg.providers_file = Some(scratch.join("letibot/providers.toml"));
    cfg.leticode =
        letibot_harnessd::leticode_config::LeticodeConfig::load(&scratch.join("leticode.toml"))
            .expect("the scratch leticode.toml parses");
    cfg.store = Some(scratch.join(format!("{tag}.db")));
    cfg.session_id = format!("self-door-waits-{tag}");
    cfg
}

fn warnings(hub: &Hub) -> Vec<String> {
    hub.retained()
        .into_iter()
        .filter_map(|e| match &e.event {
            SessionEvent::Warning { code, detail, .. } => Some(format!("{code}: {detail}")),
            _ => None,
        })
        .collect()
}

#[test]
fn a_self_door_that_refuses_for_longer_than_the_short_ladder_waits_and_answers() {
    let scratch = letibot_sessionlog::testing::scratch("letibot-self-door-waits");
    let dir = scratch.join("letibot");
    std::fs::create_dir_all(&dir).expect("config dir");
    let port = dead_port();
    std::fs::write(
        dir.join("providers.toml"),
        format!(
            "# Written by self_door_waits.rs. Nothing here is the operator's file.\n\
             [provider.selfy]\nprotocol = \"chat-completions\"\nkey = \"sk-test\"\n\
             model = \"m\"\nwindow = 32768\nhosting = \"self\"\n\
             url = \"http://127.0.0.1:{port}/v1/chat/completions\"\n"
        ),
    )
    .expect("providers.toml");
    let cfg = config(&scratch, "self", "selfy");
    let hub = Hub::new(cfg.session_id.clone());
    // The door comes up once the head has been told it refused, so the refusal is seen however
    // long the session takes to open. The retry after it lands inside the restart budget.
    let budget = cfg.self_door_restart_budget;
    let watch = hub.clone();
    std::thread::spawn(move || {
        let start = Instant::now();
        while !warnings(&watch)
            .iter()
            .any(|s| s.starts_with("self_door_waiting:"))
        {
            if start.elapsed() > budget {
                return;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        serve_on(port);
    });

    let parts = Parts::load(&cfg).expect("parts load");
    let mut h = Harness::open(&parts, cfg, hub.clone()).expect("session opens");
    let out = run_turn(&mut h, &mut Bare, Door::Prompt, |h| {
        h.submit_operator(PROMPT).map(Some)
    })
    .expect("a turn runs");
    let said = warnings(&hub);
    assert!(
        out.is_ok(),
        "a self-hosted door that was restarting ended the turn instead of waiting: {out:?}; \
         warnings: {said:?}"
    );
    assert!(
        said.iter().any(|s| s.starts_with("self_door_waiting:")),
        "the head was not told the door is being waited for: {said:?}"
    );
    assert!(
        !said.iter().any(|s| s.starts_with("endpoint_refused:")),
        "the red refusal notice stood over a door that was coming back: {said:?}"
    );
    assert!(
        !said.iter().any(|s| s.starts_with("endpoint_wait:")),
        "a self door with nothing behind it sat on the minute endpoint waits (R683): {said:?}"
    );
}

/// The server refuses for twenty seconds - past the quick-retry window - then answers. The turn
/// waits the restart out and completes, and the waiting is said once.
#[test]
fn a_self_door_that_refuses_for_twenty_seconds_then_answers() {
    let scratch = letibot_sessionlog::testing::scratch("letibot-self-door-restart");
    let dir = scratch.join("letibot");
    std::fs::create_dir_all(&dir).expect("config dir");
    let port = dead_port();
    std::fs::write(
        dir.join("providers.toml"),
        format!(
            "# Written by self_door_waits.rs. Nothing here is the operator's file.\n\
             [provider.selfy]\nprotocol = \"chat-completions\"\nkey = \"sk-test\"\n\
             model = \"m\"\nwindow = 32768\nhosting = \"self\"\n\
             url = \"http://127.0.0.1:{port}/v1/chat/completions\"\n"
        ),
    )
    .expect("providers.toml");
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_secs(20));
        serve_on(port);
    });

    let cfg = config(&scratch, "restart20", "selfy");
    let parts = Parts::load(&cfg).expect("parts load");
    let hub = Hub::new(cfg.session_id.clone());
    let mut h = Harness::open(&parts, cfg, hub.clone()).expect("session opens");
    let out = run_turn(&mut h, &mut Bare, Door::Prompt, |h| {
        h.submit_operator(PROMPT).map(Some)
    })
    .expect("a turn runs");
    let said = warnings(&hub);
    assert!(
        out.is_ok(),
        "a self-hosted door restarting for 20s ended the turn instead of waiting it out: \
         {out:?}; warnings: {said:?}"
    );
    let restarts: Vec<&String> = said
        .iter()
        .filter(|s| s.starts_with("self_door_waiting:"))
        .collect();
    assert_eq!(
        restarts.len(),
        1,
        "the restart notice must be said once, not once per attempt: {said:?}"
    );
    assert!(
        restarts[0].contains("waiting for it to come back") && restarts[0].contains("30m"),
        "the notice names the wait and the bound it will wait: {said:?}"
    );
    assert!(
        said.iter().any(|s| s.starts_with("self_door_back:")),
        "the lift was not said when the door answered: {said:?}"
    );
}

/// Refused past the whole budget, the turn is parked with an ending that names the window and says
/// it goes on by itself. The budget is shortened here; the probes between are the real ones.
#[test]
fn a_self_door_refused_past_the_budget_parks_and_says_the_waited_time() {
    let scratch = letibot_sessionlog::testing::scratch("letibot-self-door-over-budget");
    let dir = scratch.join("letibot");
    std::fs::create_dir_all(&dir).expect("config dir");
    let port = dead_port();
    std::fs::write(
        dir.join("providers.toml"),
        format!(
            "# Written by self_door_waits.rs. Nothing here is the operator's file.\n\
             [provider.selfy]\nprotocol = \"chat-completions\"\nkey = \"sk-test\"\n\
             model = \"m\"\nwindow = 32768\nhosting = \"self\"\n\
             url = \"http://127.0.0.1:{port}/v1/chat/completions\"\n"
        ),
    )
    .expect("providers.toml");

    let mut cfg = config(&scratch, "overbudget", "selfy");
    cfg.self_door_restart_budget = Duration::from_secs(6);
    let parts = Parts::load(&cfg).expect("parts load");
    let hub = Hub::new(cfg.session_id.clone());
    let mut h = Harness::open(&parts, cfg, hub.clone()).expect("session opens");
    let started = Instant::now();
    let out = run_turn(&mut h, &mut Bare, Door::Prompt, |h| {
        h.submit_operator(PROMPT).map(Some)
    })
    .expect("a turn runs");
    let took = started.elapsed();
    let said = warnings(&hub);
    let err = out.err().map(|e| e.to_string()).unwrap_or_default();
    assert!(
        err.contains("connection refused - the model server is not running")
            && err.contains("waited 6s (1 send), so the turn is parked")
            && err.contains("goes on by itself when it is back"),
        "the ending names the cause, the window and what happens next: {err}"
    );
    assert!(
        took >= Duration::from_secs(6),
        "the turn gave up before the waits it counted: {took:?}"
    );
    let restarts: Vec<&String> = said
        .iter()
        .filter(|s| s.starts_with("self_door_waiting:"))
        .collect();
    assert_eq!(restarts.len(), 1, "the notice is said once: {said:?}");
    assert!(
        restarts[0].contains("6s"),
        "the notice carries the bound in force: {said:?}"
    );
    let downs: Vec<&String> = said
        .iter()
        .filter(|s| s.starts_with("self_door_down:"))
        .collect();
    assert_eq!(downs.len(), 1, "one ending notice: {said:?}");
    assert!(
        !said.iter().any(|s| s.starts_with("endpoint_refused:")),
        "the red refusal notice stood over the door's own wait: {said:?}"
    );
}

#[test]
fn a_cloud_door_that_refuses_still_fails_fast() {
    let scratch = letibot_sessionlog::testing::scratch("letibot-cloud-door-refused");
    let dir = scratch.join("letibot");
    std::fs::create_dir_all(&dir).expect("config dir");
    let port = dead_port();
    std::fs::write(
        dir.join("providers.toml"),
        format!(
            "# Written by self_door_waits.rs. Nothing here is the operator's file.\n\
             [provider.deepseek]\nprotocol = \"chat-completions\"\nkey = \"sk-test\"\n\
             model = \"deepseek-chat\"\nurl = \"http://127.0.0.1:{port}/v1/chat/completions\"\n"
        ),
    )
    .expect("providers.toml");
    let mut cfg = config(&scratch, "cloud", "deepseek");
    cfg.endpoint_waits = vec![Duration::from_secs(5)];
    let parts = Parts::load(&cfg).expect("parts load");
    let hub = Hub::new(cfg.session_id.clone());
    let mut h = Harness::open(&parts, cfg, hub.clone()).expect("session opens");
    let started = Instant::now();
    let out = run_turn(&mut h, &mut Bare, Door::Prompt, |h| {
        h.submit_operator(PROMPT).map(Some)
    })
    .expect("a turn runs");
    let took = started.elapsed();
    let said = warnings(&hub);
    assert!(
        out.is_err(),
        "a cloud door with nothing listening must fail: {out:?}"
    );
    assert!(
        !said.iter().any(|s| s.starts_with("endpoint_wait:")),
        "a cloud door took the self-door wait: {said:?}"
    );
    assert!(
        took < Duration::from_secs(3),
        "a cloud door sat {took:?} on a refused connection: {said:?}"
    );
}

/// What a cut door says of the place before it closes, as one chunk with no last chunk after it.
fn cut_at(mut s: TcpStream, place: &str) {
    let line = format!(": queued {place}\n");
    let _ = write!(
        s,
        "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n\
         X-Llama-Queue-Position: 19\r\nX-Llama-Queue-Depth: 19\r\n\
         Transfer-Encoding: chunked\r\n\r\n{:x}\r\n{line}\r\n",
        line.len()
    );
    let _ = s.flush();
    std::thread::sleep(Duration::from_millis(300));
}

/// Run one turn at a self door that cuts the first `cuts.len()` sends in its queue, each at its
/// place, and answers the next. The sends counted, and what was said.
fn cut_in_the_queue(tag: &str, cuts: &'static [&'static str]) -> (u64, Vec<String>) {
    let scratch = letibot_sessionlog::testing::scratch(&format!("letibot-self-door-{tag}"));
    let dir = scratch.join("letibot");
    std::fs::create_dir_all(&dir).expect("config dir");
    let listener = TcpListener::bind("127.0.0.1:0").expect("an ephemeral port");
    let port = listener.local_addr().unwrap().port();
    std::fs::write(
        dir.join("providers.toml"),
        format!(
            "# Written by self_door_waits.rs. Nothing here is the operator's file.\n\
             [provider.selfy]\nprotocol = \"chat-completions\"\nkey = \"sk-test\"\n\
             model = \"m\"\nwindow = 32768\nhosting = \"self\"\n\
             url = \"http://127.0.0.1:{port}/v1/chat/completions\"\n"
        ),
    )
    .expect("providers.toml");
    let sends = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
    let seen = sends.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut s) = stream else { continue };
            let (line, body) = read_request(s.try_clone().expect("clone"));
            if line.starts_with("GET ") {
                let _ = s.write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 2\r\n\
                      Connection: close\r\n\r\n{}",
                );
                continue;
            }
            // A side call the session makes on its own must not take the cut meant for the turn.
            if !line.starts_with("POST /v1/chat/completions") || !body.contains(PROMPT) {
                let _ = answer_probe(s);
                continue;
            }
            let n = seen.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            match cuts.get(n as usize) {
                Some(place) => cut_at(s, place),
                None => answer(s),
            }
        }
    });

    let mut cfg = config(&scratch, tag, "selfy");
    // Only the door's own wait may carry the turn, not a long wait after a spent ladder.
    cfg.endpoint_waits = Vec::new();
    let parts = Parts::load(&cfg).expect("parts load");
    let hub = Hub::new(cfg.session_id.clone());
    let mut h = Harness::open(&parts, cfg, hub.clone()).expect("session opens");
    let out = run_turn(&mut h, &mut Bare, Door::Prompt, |h| {
        h.submit_operator(PROMPT).map(Some)
    })
    .expect("a turn runs");
    let said = warnings(&hub);
    assert!(out.is_ok(), "{out:?}; warnings: {said:?}");
    (sends.load(std::sync::atomic::Ordering::SeqCst), said)
}

/// The server restarts while the request waits in its queue: the body ends before a seat, so the
/// round is sent again and the turn is answered.
#[test]
fn a_self_door_that_cuts_a_queued_request_is_asked_again_and_the_turn_answers() {
    assert_eq!(cut_in_the_queue("queuecut", &["18/19"]).0, 2);
}

/// A router reloaded over and over under one queued request, once while it held the seat at #0.
/// No seat was given, so this prompt broke nothing and no count of cuts ends the turn.
#[test]
fn a_self_door_that_cuts_the_queue_again_and_again_never_fails_the_turn() {
    let (sends, said) = cut_in_the_queue(
        "queuecuts",
        &["18/19", "0/6", "5/6", "4/6", "3/6", "2/6", "1/6"],
    );
    assert_eq!(sends, 8, "{said:?}");
    let waits = said
        .iter()
        .filter(|s| s.starts_with("self_door_waiting:"))
        .count();
    assert_eq!(waits, 1, "the wait is said once: {said:?}");
}
