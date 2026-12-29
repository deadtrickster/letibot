//! A self-hosted server's transient trouble costs a wait, not a turn: a request it closed mid-way
//! (`PeerClosed`, an SSE `error` event, a stream cut short) waits for the server and goes out
//! again, a `NoSlot` waits for a seat, and a real `400` is still a refusal. A model chosen while a
//! turn runs is where a limit on the old door moves the session, never a `[fallback]` name.
//!
//! Fake doors on loopback and a providers file per test; the operator's file is never read.

use std::io::Write;
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use letibot_harnessd::config::{Config, ProviderConfig, Seat};
use letibot_harnessd::harness::Harness;
use letibot_harnessd::turn_tail::{Bare, Door, run_turn};
use letibot_harnessd::{Dialect, Parts};
use letibot_sessionlog::SessionEvent;
use letibot_sessionlog::hub::{CommandKind, Hub};

mod support;

use support::stub::read_request;

const PROMPT: &str = "say hello";

/// What a fake door does with one round. The last entry repeats.
#[derive(Clone)]
enum Act {
    /// One text answer carrying this marker.
    Answer(&'static str),
    /// `200`, a first delta, then the router's in-band `PeerClosed`; the server is then down
    /// (connection refused) for this long and comes back.
    PeerClosedThenDown(Duration),
    /// `200`, a first delta, then `PeerClosed`; the server stays up.
    PeerClosed,
    /// `200` with the in-band `NoSlot`.
    NoSlot,
    /// `200`, prefill progress, then an SSE `error` event of type `server_error` and `[DONE]`:
    /// the stream's status cannot change once its headers are out.
    ServerErrorEvent,
    /// `200`, a first delta, then the stream closes with no ending.
    Cut,
    /// A `400` with this body.
    BadRequest(&'static str),
    /// A `429` with a reset an hour out, held long enough for a line to be queued meanwhile.
    Limit,
}

#[derive(Clone)]
struct Fake {
    port: u16,
    rounds: Arc<AtomicUsize>,
    /// When the last round was about to be answered.
    answered: Arc<Mutex<Option<Instant>>>,
}

impl Fake {
    fn rounds(&self) -> usize {
        self.rounds.load(Ordering::SeqCst)
    }
}

fn head(s: &mut TcpStream, status: &str, kind: &str, body: &str) {
    let _ = write!(
        s,
        "HTTP/1.1 {status}\r\nContent-Type: {kind}\r\nContent-Length: {}\r\n\
         Connection: close\r\n\r\n{body}",
        body.len()
    );
    let _ = s.flush();
}

fn delta(text: &str) -> String {
    format!("data: {{\"choices\":[{{\"delta\":{{\"content\":\"{text}\"}}}}]}}\n\n")
}

fn act_on(mut s: TcpStream, act: &Act) {
    match act {
        Act::Answer(marker) => {
            let body = format!(
                "{}data: {{\"choices\":[{{\"delta\":{{}},\"finish_reason\":\"stop\"}}]}}\n\n\
                 data: [DONE]\n\n",
                delta(marker)
            );
            head(&mut s, "200 OK", "text/event-stream", &body);
        }
        Act::PeerClosed | Act::PeerClosedThenDown(_) => {
            let body = format!(
                "{}data: {{\"error\":{{\"message\":\"PeerClosed\"}}}}\n\n",
                delta("half ")
            );
            head(&mut s, "200 OK", "text/event-stream", &body);
        }
        Act::NoSlot => head(
            &mut s,
            "200 OK",
            "text/event-stream",
            "data: {\"error\":{\"message\":\"NoSlot\"}}\n\n",
        ),
        Act::ServerErrorEvent => head(
            &mut s,
            "200 OK",
            "text/event-stream",
            concat!(
                "data: {\"prompt_progress\":{\"total\":100,\"cache\":0,",
                "\"processed\":40,\"time_ms\":5}}\n\n",
                "data: {\"prompt_progress\":{\"total\":100,\"cache\":0,",
                "\"processed\":100,\"time_ms\":9}}\n\n",
                "data: {\"error\":{\"message\":\"decode failed\",\"type\":\"server_error\"}}\n\n",
                "data: [DONE]\n\n",
            ),
        ),
        Act::Cut => head(&mut s, "200 OK", "text/event-stream", &delta("half ")),
        Act::BadRequest(body) => head(&mut s, "400 Bad Request", "application/json", body),
        Act::Limit => {
            std::thread::sleep(Duration::from_millis(900));
            let body = "{\"error\":{\"message\":\"Usage limit reached\"}}";
            let _ = write!(
                s,
                "HTTP/1.1 429 Too Many Requests\r\nRetry-After: 3600\r\nContent-Type: \
                 application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = s.flush();
        }
    }
}

/// A door on loopback. `asked` hears each round as it arrives, before it is answered.
fn door(script: Vec<Act>, asked: Option<Sender<usize>>) -> Fake {
    let first = TcpListener::bind("127.0.0.1:0").expect("an ephemeral port");
    let port = first.local_addr().unwrap().port();
    let rounds: Arc<AtomicUsize> = Default::default();
    let count = rounds.clone();
    let answered: Arc<Mutex<Option<Instant>>> = Default::default();
    let clock = answered.clone();
    std::thread::spawn(move || {
        let mut listener = Some(first);
        loop {
            let l = match listener.take() {
                Some(l) => l,
                None => TcpListener::bind(("127.0.0.1", port)).expect("the port rebinds"),
            };
            let mut down = None;
            for stream in l.incoming() {
                let Ok(mut s) = stream else { continue };
                let (line, body) = read_request(s.try_clone().expect("clone"));
                if body.is_empty() && line.starts_with("GET ") {
                    // The door's probes: `/health` and `/v1/models` say it is up, anything else
                    // (metrics, usage) is not served.
                    if line.starts_with("GET /health") || line.starts_with("GET /v1/models") {
                        head(&mut s, "200 OK", "application/json", "{}");
                    } else {
                        head(&mut s, "404 Not Found", "text/plain", "");
                    }
                    continue;
                }
                if line.starts_with("GET /props") {
                    head(&mut s, "200 OK", "application/json", "{}");
                    continue;
                }
                if !line.starts_with("POST /v1/chat/completions") {
                    head(&mut s, "404 Not Found", "text/plain", "");
                    continue;
                }
                let n = count.fetch_add(1, Ordering::SeqCst);
                if let Some(tx) = &asked {
                    let _ = tx.send(n);
                }
                let act = script[n.min(script.len() - 1)].clone();
                *clock.lock().unwrap() = Some(Instant::now());
                act_on(s, &act);
                if let Act::PeerClosedThenDown(d) = act {
                    down = Some(d);
                    break;
                }
            }
            drop(l);
            if let Some(d) = down {
                std::thread::sleep(d);
            }
        }
    });
    Fake {
        port,
        rounds,
        answered,
    }
}

fn providers(scratch: &std::path::Path, doors: &[(&str, u16, bool)]) {
    let dir = scratch.join("letibot");
    std::fs::create_dir_all(&dir).expect("config dir");
    let mut text = String::from(
        "# Written by selfhosted_transient.rs. Nothing here is the operator's file.\n",
    );
    for (name, port, own) in doors {
        text.push_str(&format!(
            "[provider.{name}]\nprotocol = \"chat-completions\"\nkey = \"sk-test\"\nmodel = \"m\"\n\
             window = 8000000\n{}url = \"http://127.0.0.1:{port}/v1/chat/completions\"\n\n",
            if *own { "hosting = \"self\"\n" } else { "" }
        ));
    }
    std::fs::write(dir.join("providers.toml"), text).expect("providers.toml");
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
    cfg.endpoint_waits = Vec::new();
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
    cfg.session_id = format!("selfhosted-transient-{tag}");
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

fn run(cfg: Config) -> (Result<String, String>, Arc<Hub>, Harness) {
    let parts = Parts::load(&cfg).expect("parts load");
    let hub = Hub::new(cfg.session_id.clone());
    let mut h = Harness::open(&parts, cfg, hub.clone()).expect("session opens");
    let out = run_turn(&mut h, &mut Bare, Door::Prompt, |h| {
        h.submit_operator(PROMPT).map(Some)
    })
    .expect("a turn runs");
    (out.map(|r| r.text).map_err(|e| e.to_string()), hub, h)
}

/// The operator-visible capability: a self-hosted server that restarts mid-turn costs a wait, not
/// a failed turn. The crash's shape: `http 200: PeerClosed`, the port refused for minutes, then
/// the server answers again.
#[test]
fn a_self_hosted_server_that_restarts_mid_turn_costs_a_wait_not_a_failed_turn() {
    let scratch = letibot_sessionlog::testing::scratch("letibot-selfhosted-restart-mid-turn");
    let mia = door(
        vec![
            Act::PeerClosedThenDown(Duration::from_secs(5)),
            Act::Answer("came-back"),
        ],
        None,
    );
    providers(&scratch, &[("mia", mia.port, true)]);
    let started = Instant::now();
    let (out, hub, _h) = run(config(&scratch, "restart", "mia"));
    let said = warnings(&hub);
    let text = out.unwrap_or_else(|e| {
        panic!("the restart ended the turn instead of costing a wait: {e}; warnings: {said:?}")
    });
    assert!(text.contains("came-back"), "{text}");
    assert!(
        started.elapsed() >= Duration::from_secs(4),
        "the round went out again before the server was back"
    );
    assert_eq!(mia.rounds(), 2, "one failed send and one that answered");
    assert_eq!(
        said.iter()
            .filter(|s| s.starts_with("self_door_waiting:"))
            .count(),
        1,
        "the wait is said once: {said:?}"
    );
    assert!(
        said.iter().any(|s| s.starts_with("self_door_back:")),
        "the lift is said: {said:?}"
    );
}

/// `PeerClosed` on a server that stays up: waited, sent again, answered.
#[test]
fn peer_closed_then_recovery_is_a_successful_turn_after_a_wait() {
    let scratch = letibot_sessionlog::testing::scratch("letibot-selfhosted-peer-closed");
    let mia = door(vec![Act::PeerClosed, Act::Answer("recovered")], None);
    providers(&scratch, &[("mia", mia.port, true)]);
    let started = Instant::now();
    let (out, hub, _h) = run(config(&scratch, "peer", "mia"));
    let said = warnings(&hub);
    let text = out.unwrap_or_else(|e| panic!("PeerClosed ended the turn: {e}; {said:?}"));
    assert!(text.contains("recovered"), "{text}");
    // A server that answers its health probe is sent the round again after the ladder's first
    // step and the probe, not after the doubling backoff a door that keeps refusing takes.
    assert!(
        started.elapsed() < Duration::from_secs(30),
        "the resend waited too long"
    );
    assert_eq!(mia.rounds(), 2);
}

/// An SSE `error` event after prefill progress, on a self door: a failed round, waited and sent
/// again, never a reply and never a refusal.
#[test]
fn an_sse_error_event_after_prompt_progress_is_waited_and_sent_again() {
    let scratch = letibot_sessionlog::testing::scratch("letibot-selfhosted-sse-error");
    let mia = door(
        vec![Act::ServerErrorEvent, Act::Answer("after-the-error")],
        None,
    );
    providers(&scratch, &[("mia", mia.port, true)]);
    let (out, hub, _h) = run(config(&scratch, "sse", "mia"));
    let said = warnings(&hub);
    let text = out.unwrap_or_else(|e| panic!("an SSE error event ended the turn: {e}; {said:?}"));
    assert!(text.contains("after-the-error"), "{text}");
    assert!(
        !text.contains("decode failed"),
        "the error became the reply: {text}"
    );
    assert_eq!(mia.rounds(), 2);
}

/// A stream that closes with no ending, on a self door: the same wait and the same answer.
#[test]
fn a_stream_cut_short_by_a_self_door_is_sent_again_after_a_wait() {
    let scratch = letibot_sessionlog::testing::scratch("letibot-selfhosted-cut");
    let mia = door(vec![Act::Cut, Act::Answer("whole")], None);
    providers(&scratch, &[("mia", mia.port, true)]);
    let (out, hub, _h) = run(config(&scratch, "cut", "mia"));
    let said = warnings(&hub);
    let text = out.unwrap_or_else(|e| panic!("a cut stream ended the turn: {e}; {said:?}"));
    assert!(text.contains("whole"), "{text}");
    assert!(
        said.iter().any(|s| s.starts_with("self_door_waiting:")),
        "the cut is the server's weather and is waited out: {said:?}"
    );
}

/// A server that closes this prompt every time is not closed on for ever, and the turn is not
/// failed either: what bounds the resends is the restart window, and a window spent on a door of
/// ours parks the turn so the session takes it up again by itself.
#[test]
fn a_door_that_closes_every_send_is_waited_out_and_then_parked_not_failed() {
    let scratch = letibot_sessionlog::testing::scratch("letibot-selfhosted-crash-loop");
    let mia = door(vec![Act::PeerClosed], None);
    providers(&scratch, &[("mia", mia.port, true)]);
    let mut cfg = config(&scratch, "loop", "mia");
    cfg.self_door_restart_budget = Duration::from_secs(5);
    let (out, hub, h) = run(cfg);
    let said = warnings(&hub);
    let err = out.expect_err("a door that never answers ends the turn");
    assert!(
        err.contains("is parked") && err.contains("goes on by itself"),
        "the window's end is a park the session resumes, not a failure: {err}; {said:?}"
    );
    assert!(
        h.limit_park().is_some(),
        "nothing will send the round again by itself: {said:?}"
    );
    assert!(
        mia.rounds() > 4,
        "the resends stopped at a count of cuts, not at the window: {} sends; {said:?}",
        mia.rounds()
    );
    assert!(!err.contains("a refusal is not retried"), "{err}");
}

/// `NoSlot`: every seat is working. The round waits for one, said once, and goes out again.
#[test]
fn no_slot_then_a_free_seat_is_a_successful_turn() {
    let scratch = letibot_sessionlog::testing::scratch("letibot-selfhosted-no-slot");
    let mia = door(vec![Act::NoSlot, Act::NoSlot, Act::Answer("seated")], None);
    providers(&scratch, &[("mia", mia.port, true)]);
    let (out, hub, _h) = run(config(&scratch, "noslot", "mia"));
    let said = warnings(&hub);
    let text = out.unwrap_or_else(|e| panic!("NoSlot ended the turn: {e}; {said:?}"));
    assert!(text.contains("seated"), "{text}");
    assert_eq!(mia.rounds(), 3);
    assert_eq!(
        said.iter()
            .filter(|s| s.starts_with("model_seat_wait:"))
            .count(),
        1,
        "the seat wait is said once: {said:?}"
    );
    assert!(
        !said.iter().any(|s| s.starts_with("self_door_waiting:")),
        "a busy server is not a down one: {said:?}"
    );
}

/// A real refusal from the same self door stays one: one call, no wait.
#[test]
fn a_real_400_refusal_from_a_self_door_is_not_retried() {
    let scratch = letibot_sessionlog::testing::scratch("letibot-selfhosted-400");
    let mia = door(
        vec![Act::BadRequest(
            "{\"error\":{\"message\":\"messages[3] is not a valid message\",\
             \"type\":\"invalid_request_error\"}}",
        )],
        None,
    );
    providers(&scratch, &[("mia", mia.port, true)]);
    let (out, hub, _h) = run(config(&scratch, "400", "mia"));
    // From the refusal: the session's open is no part of the wait this rules out.
    let after = mia.answered.lock().unwrap().expect("a round").elapsed();
    let said = warnings(&hub);
    assert!(out.is_err(), "a 400 is a refusal: {out:?}");
    assert_eq!(mia.rounds(), 1, "a refusal was sent again: {said:?}");
    assert!(after < Duration::from_secs(2), "a refusal waited {after:?}");
    assert!(
        !said
            .iter()
            .any(|s| s.starts_with("self_door_waiting:") || s.starts_with("model_seat_wait:")),
        "{said:?}"
    );
}

/// A model chosen while the turn ran is where a limit on the old door moves the session: the
/// `[fallback]` list does not replace the choice.
#[test]
fn an_explicit_switch_survives_a_limit_on_the_previous_door() {
    let scratch = letibot_sessionlog::testing::scratch("letibot-selfhosted-pick-wins");
    let (tx, rx) = channel();
    let coding = door(vec![Act::Limit], Some(tx));
    let ds41 = door(vec![Act::Answer("from-the-fallback")], None);
    let mia = door(vec![Act::Answer("from-the-choice")], None);
    providers(
        &scratch,
        &[
            ("coding", coding.port, false),
            ("ds41", ds41.port, true),
            ("mia", mia.port, true),
        ],
    );
    let mut cfg = config(&scratch, "pick", "coding");
    cfg.http_retries = 0;
    cfg.fallback = vec!["ds41/m".into()];
    cfg.on_limit = letibot_harnessd::leticode_config::OnLimit::Switch;
    cfg.wait_if_within = Duration::from_secs(60);
    let parts = Parts::load(&cfg).expect("parts load");
    let hub = Hub::new(cfg.session_id.clone());
    let mut h = Harness::open(&parts, cfg, hub.clone()).expect("session opens");
    // The operator's `/models mia/m`, typed while the round is on the old door.
    let line = hub.clone();
    let typed = Arc::new(Mutex::new(false));
    let done = typed.clone();
    std::thread::spawn(move || {
        if rx.recv_timeout(Duration::from_secs(30)).is_ok() {
            *done.lock().unwrap() = line.submit_daemon(
                "operator",
                "pick-mia",
                CommandKind::Slash {
                    line: "models mia/m".into(),
                },
            );
        }
    });
    let out = run_turn(&mut h, &mut Bare, Door::Prompt, |h| {
        h.submit_operator(PROMPT).map(Some)
    })
    .expect("a turn runs");
    let said = warnings(&hub);
    assert!(*typed.lock().unwrap(), "the line was queued mid-turn");
    let text = out
        .map(|r| r.text)
        .unwrap_or_else(|e| panic!("the turn failed: {e}; {said:?}"));
    assert!(
        text.contains("from-the-choice"),
        "the chosen model took the round: {text}; {said:?}"
    );
    assert_eq!(
        ds41.rounds(),
        0,
        "`[fallback]` replaced the operator's choice: {said:?}"
    );
    assert_eq!(h.model_name().to_string(), "mia/m", "{said:?}");
}
