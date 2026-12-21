//! R683: a session whose model endpoint has nothing behind it fails fast, says why, and moves to
//! its `[fallback]` when one is configured.
//!
//! Before this, a refused connect on a `hosting = "self"` door sat on the minute endpoint waits
//! (R568) for over eight minutes with no error, and no `[fallback]` ever fired for it because a
//! connection refused was not "the model refused".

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
const ANSWER: &str = "the-spare-door-answered";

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

/// A live door on its own port, answering one plain turn - the `[fallback]` target.
fn live_port() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").expect("an ephemeral port");
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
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
    });
    port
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
    // The shipped policy: five retries over 31 s, and minute endpoint waits for a self-hosted
    // door. Neither may be spent on an empty port.
    cfg.http_retries = 5;
    cfg.endpoint_waits = vec![Duration::from_secs(60); 3];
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
    cfg.session_id = format!("dead-endpoint-{tag}");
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

fn failed_turns(hub: &Hub) -> Vec<String> {
    hub.retained()
        .into_iter()
        .filter_map(|e| match &e.event {
            SessionEvent::TurnFailed { error, .. } => Some(error.clone()),
            _ => None,
        })
        .collect()
}

fn retry_lines(hub: &Hub) -> Vec<(u32, String, bool)> {
    hub.retained()
        .into_iter()
        .filter_map(|e| match &e.event {
            SessionEvent::ModelRetry {
                attempts,
                said,
                gone,
                ..
            } => Some((*attempts, said.clone(), *gone)),
            _ => None,
        })
        .collect()
}

/// R683: a self-hosted door with nothing behind it is three tries over five seconds, then the
/// turn fails naming the model, the address and the cause - never the minute endpoint waits, and
/// never silent: the head sees a `provider unreachable, retry n/N` line while it tries.
#[test]
fn a_dead_endpoint_fails_fast_naming_the_cause_and_the_head_sees_the_retries() {
    let scratch = letibot_sessionlog::testing::scratch("letibot-dead-endpoint-fail");
    let dir = scratch.join("letibot");
    std::fs::create_dir_all(&dir).expect("config dir");
    let port = dead_port();
    std::fs::write(
        dir.join("providers.toml"),
        format!(
            "# Written by dead_endpoint.rs. Nothing here is the operator's file.\n\
             [provider.dead]\nprotocol = \"chat-completions\"\nkey = \"sk-test\"\n\
             model = \"m\"\nwindow = 32768\nhosting = \"self\"\n\
             url = \"http://127.0.0.1:{port}/v1/chat/completions\"\n"
        ),
    )
    .expect("providers.toml");

    let cfg = config(&scratch, "dead", "dead");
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
    let failures = failed_turns(&hub);
    let lines = retry_lines(&hub);

    assert!(
        out.is_err(),
        "a dead endpoint answered a turn: {out:?}; warnings: {said:?}"
    );
    let out_err = out.err().map(|e| e.to_string()).unwrap_or_default();
    let want =
        format!("dead/m at 127.0.0.1:{port}: connection refused - the model server is not running");
    assert!(
        out_err.contains(&want),
        "the failure names the model, the address and the cause ({want}): {out_err}"
    );
    assert_eq!(failures.len(), 1, "one failed turn: {failures:?}");
    assert!(
        failures[0].contains(&want),
        "the head's TurnFailed carries the same sentence: {failures:?}"
    );
    assert!(
        !said.iter().any(|s| s.starts_with("endpoint_wait:")),
        "a dead address took the minute endpoint waits: {said:?}"
    );
    assert!(
        said.iter().any(|s| s.starts_with("endpoint_refused:")),
        "the refused connect was not said: {said:?}"
    );
    assert!(
        took < Duration::from_secs(15),
        "the turn sat {took:?} on an address with nothing behind it: {said:?}"
    );
    assert!(
        lines
            .iter()
            .any(|(_, said, gone)| !gone && said.starts_with("provider unreachable, retry 1/3")),
        "the head was not told `provider unreachable, retry 1/3` while it tried: {lines:?}"
    );
    assert!(
        lines
            .iter()
            .any(|(_, said, gone)| !gone && said.starts_with("provider unreachable, retry 2/3")),
        "and then `retry 2/3`: {lines:?}"
    );
    assert!(
        lines.last().is_some_and(|(_, _, gone)| *gone),
        "and the line was withdrawn when the turn ended: {lines:?}"
    );
}

/// R683: with a `[fallback]` for the model, the dead endpoint moves the session instead of failing
/// the work, and the notice says where it went and why.
#[test]
fn a_dead_endpoint_moves_to_the_fallback_and_says_so() {
    let scratch = letibot_sessionlog::testing::scratch("letibot-dead-endpoint-fallback");
    let dir = scratch.join("letibot");
    std::fs::create_dir_all(&dir).expect("config dir");
    let dead = dead_port();
    let live = live_port();
    std::fs::write(
        dir.join("providers.toml"),
        format!(
            "# Written by dead_endpoint.rs. Nothing here is the operator's file.\n\
             [provider.dead]\nprotocol = \"chat-completions\"\nkey = \"sk-test\"\n\
             model = \"m\"\nwindow = 32768\nhosting = \"self\"\n\
             url = \"http://127.0.0.1:{dead}/v1/chat/completions\"\n\n\
             [provider.spare]\nprotocol = \"chat-completions\"\nkey = \"sk-test\"\n\
             model = \"m2\"\nwindow = 32768\n\
             url = \"http://127.0.0.1:{live}/v1/chat/completions\"\n"
        ),
    )
    .expect("providers.toml");

    let mut cfg = config(&scratch, "fallback", "dead");
    cfg.fallback = vec!["spare/m2".to_string()];
    let parts = Parts::load(&cfg).expect("parts load");
    let hub = Hub::new(cfg.session_id.clone());
    let mut h = Harness::open(&parts, cfg, hub.clone()).expect("session opens");
    let out = run_turn(&mut h, &mut Bare, Door::Prompt, |h| {
        h.submit_operator(PROMPT).map(Some)
    })
    .expect("a turn runs");
    let said = warnings(&hub);
    let failures = failed_turns(&hub);

    let reply = out.unwrap_or_else(|e| {
        panic!("the fallback lane answered, so the work was not lost: {e}; warnings: {said:?}")
    });
    assert!(
        reply.text.contains(ANSWER),
        "the answer came from the spare door: {reply:?}"
    );
    let moved = said
        .iter()
        .find(|s| s.starts_with("model_fallback:"))
        .unwrap_or_else(|| panic!("no model_fallback notice: {said:?}"));
    assert!(
        moved.contains("spare/m2"),
        "it names where it went: {moved}"
    );
    assert!(
        moved.contains(&format!("dead/m at 127.0.0.1:{dead}"))
            && moved.contains("connection refused - the model server is not running"),
        "and the dead endpoint and the cause: {moved}"
    );
    assert_eq!(
        failures.len(),
        1,
        "the dead round is one failed turn, and the continuation is not another: {failures:?}"
    );
    assert!(
        failures[0].contains("connection refused - the model server is not running"),
        "the failed turn names the cause: {failures:?}"
    );
}
