//! R568: a `hosting = "self"` door that refuses a connection is usually our own server restarting,
//! so a refused connection is retried briefly (R683: three tries over five seconds) and answers
//! when the door comes back inside that bound. A cloud door keeps the fail-fast.
//!
//! R737: the self door's brief bound became a restart ladder - 2 s doubling, capped at 30 s per
//! wait, up to four minutes in total - and the waiting is said once as a notice, not per attempt.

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
            .any(|s| s.starts_with("endpoint_refused:"))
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
        said.iter().any(|s| s.starts_with("endpoint_refused:")),
        "the head was not told the connection was refused: {said:?}"
    );
    assert!(
        !said.iter().any(|s| s.starts_with("endpoint_wait:")),
        "a self door with nothing behind it sat on the minute endpoint waits (R683): {said:?}"
    );
}

/// R737: the server refuses for twenty seconds - far past R683's five - then answers. The turn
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
        .filter(|s| s.starts_with("self_door_restart:"))
        .collect();
    assert_eq!(
        restarts.len(),
        1,
        "the restart notice must be said once, not once per attempt: {said:?}"
    );
    assert!(
        restarts[0].contains("restarting") && restarts[0].contains("4m00s"),
        "the notice names the restart and the bound it will wait: {said:?}"
    );
}

/// R737: refused past the whole budget, the turn fails with R683's sentence carrying this ladder's
/// own count and waited time. The budget is shortened here so the test does not wait four minutes;
/// the waits are still the real 2 s doubling.
#[test]
fn a_self_door_refused_past_the_budget_fails_with_todays_sentence_and_the_waited_time() {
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
    // 2 s + 4 s of waits, then the ending: today's sentence, with this ladder's own numbers.
    assert!(
        err.contains("connection refused - the model server is not running")
            && err.contains("tried 3 times over 6s, then gave up"),
        "the ending is R683's sentence with the restart ladder's count and waiting: {err}"
    );
    assert!(
        took >= Duration::from_secs(6),
        "the turn gave up before the waits it counted: {took:?}"
    );
    let restarts: Vec<&String> = said
        .iter()
        .filter(|s| s.starts_with("self_door_restart:"))
        .collect();
    assert_eq!(restarts.len(), 1, "the notice is said once: {said:?}");
    assert!(
        restarts[0].contains("6s"),
        "the notice carries the bound in force: {said:?}"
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
