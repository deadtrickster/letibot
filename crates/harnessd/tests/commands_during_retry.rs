//! Head commands during a turn's retry ladder: they act at once, not after it gives up.
//!
//! A canned provider answers 502 forever, so the turn sits in its retry wait. A head's `/models`,
//! `/mode`, `/tools` and interrupt must land while that ladder is still running.

use std::io::Write;
use std::net::TcpListener;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use letibot_harnessd::config::{Config, ProviderConfig, Seat};
use letibot_harnessd::{Daemon, Dialect, Parts, Sessions};
use letibot_sessionlog::client::{HeadClient, Inbound, pump};
use letibot_sessionlog::event::SessionEvent;
use letibot_sessionlog::hub::Hub;
use letibot_sessionlog::protocol::{Caps, ServerFrame};
use letibot_sessionlog::question::QuestionAnswer;
use letibot_sessionlog::registry::Registry;
use letibot_transcript::TranscriptItem;

mod support;

use support::stub::{answer_probe, is_probe, read_request};

const PROMPT: &str = "say hello";
const ANSWER: &str = "the-glm-answer";

/// Env is process-global; these tests run one at a time.
static ENV: Mutex<()> = Mutex::new(());

fn lock_env() -> std::sync::MutexGuard<'static, ()> {
    ENV.lock().unwrap_or_else(|e| e.into_inner())
}

struct Fake502 {
    url: String,
    seen: Arc<AtomicUsize>,
}

impl Fake502 {
    fn serve() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("a loopback port");
        let url = format!(
            "http://127.0.0.1:{}/v1/chat/completions",
            listener.local_addr().unwrap().port()
        );
        let seen = Arc::new(AtomicUsize::new(0));
        let count = seen.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut conn) = stream else { continue };
                let (line, body) = read_request(conn.try_clone().expect("clone"));
                if is_probe(&line, &body) {
                    let _ = answer_probe(conn);
                    continue;
                }
                count.fetch_add(1, Ordering::SeqCst);
                let said = "the provider is down";
                let _ = write!(
                    conn,
                    "HTTP/1.1 502 Bad Gateway\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    said.len(),
                    said
                );
                let _ = conn.flush();
            }
        });
        Self { url, seen }
    }
    fn seen(&self) -> usize {
        self.seen.load(Ordering::SeqCst)
    }
}

struct FakeOk {
    url: String,
    bodies: Arc<Mutex<Vec<String>>>,
}

impl FakeOk {
    fn serve() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("a loopback port");
        let url = format!(
            "http://127.0.0.1:{}/v1/chat/completions",
            listener.local_addr().unwrap().port()
        );
        let bodies = Arc::new(Mutex::new(Vec::new()));
        let rec = bodies.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut conn) = stream else { continue };
                let (line, body) = read_request(conn.try_clone().expect("clone"));
                if is_probe(&line, &body) {
                    let _ = answer_probe(conn);
                    continue;
                }
                rec.lock().unwrap_or_else(|e| e.into_inner()).push(body);
                let mut sse = String::new();
                sse.push_str(&format!(
                    "data: {}\n\n",
                    serde_json::json!({"choices":[{"delta":{"content":ANSWER}}]})
                ));
                sse.push_str(&format!(
                    "data: {}\n\n",
                    serde_json::json!({"choices":[{"delta":{},"finish_reason":"stop"}]})
                ));
                sse.push_str(&format!(
                    "data: {}\n\n",
                    serde_json::json!({"choices":[],"usage":{"prompt_tokens":50,"completion_tokens":9}})
                ));
                sse.push_str("data: [DONE]\n\n");
                let _ = write!(
                    conn,
                    "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n\
                     Content-Length: {}\r\nConnection: close\r\n\r\n{sse}",
                    sse.len()
                );
                let _ = conn.flush();
            }
        });
        Self { url, bodies }
    }
    fn bodies(&self) -> Vec<String> {
        self.bodies
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }
}

/// A model whose first request asks for one tool call, and every later one answers.
struct FakeTool {
    url: String,
    bodies: Arc<Mutex<Vec<String>>>,
}

impl FakeTool {
    fn serve(tool: &str, arguments: serde_json::Value) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("a loopback port");
        let url = format!(
            "http://127.0.0.1:{}/v1/chat/completions",
            listener.local_addr().unwrap().port()
        );
        let bodies = Arc::new(Mutex::new(Vec::new()));
        let rec = bodies.clone();
        let args = arguments.to_string();
        let tool = tool.to_string();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut conn) = stream else { continue };
                let (line, body) = read_request(conn.try_clone().expect("clone"));
                if is_probe(&line, &body) {
                    let _ = answer_probe(conn);
                    continue;
                }
                let n = {
                    let mut b = rec.lock().unwrap_or_else(|e| e.into_inner());
                    b.push(body);
                    b.len()
                };
                let sse = if n == 1 {
                    let call = serde_json::json!({
                        "choices": [{"delta": {"tool_calls": [{
                            "index": 0,
                            "id": "call_1",
                            "function": {"name": tool, "arguments": args}
                        }]}}]
                    });
                    let end = serde_json::json!({
                        "choices": [{"delta": {}, "finish_reason": "tool_calls"}]
                    });
                    format!("data: {call}\n\ndata: {end}\n\ndata: [DONE]\n\n")
                } else {
                    let text = serde_json::json!({
                        "choices": [{"delta": {"content": ANSWER}}]
                    });
                    let end = serde_json::json!({
                        "choices": [{"delta": {}, "finish_reason": "stop"}]
                    });
                    let usage = serde_json::json!({
                        "choices": [], "usage": {"prompt_tokens": 50, "completion_tokens": 9}
                    });
                    format!("data: {text}\n\ndata: {end}\n\ndata: {usage}\n\ndata: [DONE]\n\n")
                };
                let _ = write!(
                    conn,
                    "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n\
                     Content-Length: {}\r\nConnection: close\r\n\r\n{sse}",
                    sse.len()
                );
                let _ = conn.flush();
            }
        });
        Self { url, bodies }
    }

    fn seen(&self) -> usize {
        self.bodies.lock().unwrap_or_else(|e| e.into_inner()).len()
    }
}

#[derive(Debug, Clone)]
struct Card {
    req_id: String,
    choices: Vec<String>,
}

#[derive(Default)]
struct Rec {
    warnings: Vec<(String, String)>,
    card: Option<Card>,
    permission: Option<String>,
    failures: Vec<String>,
    interrupted: Vec<String>,
}

fn fold(rec: &mut Rec, frame: ServerFrame) {
    if let ServerFrame::Event(env) = frame {
        match env.event {
            SessionEvent::Warning { code, detail, .. } => rec.warnings.push((code, detail)),
            SessionEvent::DecisionRequested {
                req_id,
                kind,
                choices,
                ..
            } if kind == "question" => {
                rec.card = Some(Card { req_id, choices });
            }
            SessionEvent::DecisionRequested { req_id, kind, .. } if kind == "permission" => {
                rec.permission = Some(req_id);
            }
            SessionEvent::TurnFailed { error, .. } => rec.failures.push(error),
            SessionEvent::TurnInterrupted { reason, .. } => rec.interrupted.push(reason),
            _ => {}
        }
    }
}

fn pump_until(
    rx: &Receiver<Inbound>,
    rec: &mut Rec,
    within: Duration,
    done: impl Fn(&Rec) -> bool,
) -> bool {
    let deadline = Instant::now() + within;
    while Instant::now() < deadline {
        if done(rec) {
            return true;
        }
        match rx.recv_timeout(Duration::from_millis(30)) {
            Ok(inb) => fold(rec, inb.frame()),
            Err(RecvTimeoutError::Timeout) => {}
            Err(_) => break,
        }
    }
    done(rec)
}

fn wait_for(within: Duration, what: &str, cond: impl Fn() -> bool) {
    let deadline = Instant::now() + within;
    while Instant::now() < deadline {
        if cond() {
            return;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    panic!("waited {within:?} for {what}");
}

fn model_of(body: &str) -> String {
    let v: serde_json::Value = serde_json::from_str(body).unwrap_or(serde_json::Value::Null);
    v["model"].as_str().unwrap_or_default().to_string()
}

fn answered(hub: &Hub) -> bool {
    hub.snapshot()
        .items
        .iter()
        .filter_map(|i| i.item.as_ref())
        .any(|i| matches!(i, TranscriptItem::Assistant { text, .. } if text.contains(ANSWER)))
}

fn drive<F>(tag: &str, ds: &Fake502, target: &FakeOk, body: F) -> (Rec, Arc<Hub>)
where
    F: FnOnce(&mut HeadClient, &Receiver<Inbound>, &Arc<Hub>, &mut Rec) + Send + 'static,
{
    drive_with(tag, &ds.url, &target.url, |_| {}, body)
}

fn drive_with<F>(
    tag: &str,
    ds_url: &str,
    target_url: &str,
    setup: impl FnOnce(&std::path::Path),
    body: F,
) -> (Rec, Arc<Hub>)
where
    F: FnOnce(&mut HeadClient, &Receiver<Inbound>, &Arc<Hub>, &mut Rec) + Send + 'static,
{
    let scratch = letibot_sessionlog::testing::scratch_root().join(format!(
        "commands-during-retry-{tag}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(scratch.join("config/letibot")).expect("config dir");
    // SAFETY: this binary's tests hold ENV for the whole run.
    unsafe {
        std::env::set_var("XDG_CONFIG_HOME", scratch.join("config"));
        std::env::set_var("XDG_DATA_HOME", scratch.join("data"));
        std::env::remove_var("DEEPSEEK_API_KEY");
        std::env::remove_var("GLM_API_KEY");
    }
    let providers = scratch.join("config/letibot/providers.toml");
    std::fs::write(
        &providers,
        format!(
            "[deepseek]\nkey = \"sk-test\"\nurl = \"{}\"\n\n\
             [glm]\nkey = \"sk-test\"\nurl = \"{}\"\n",
            ds_url, target_url
        ),
    )
    .expect("providers.toml");
    let ws = scratch.join("ws");
    std::fs::create_dir_all(&ws).expect("workspace");
    setup(&ws);
    let mut cfg = Config::for_this_box(&ws);
    cfg.web_search = None;
    cfg.permission = Vec::new();
    cfg.dialect = Dialect::Qwen;
    cfg.seat = Seat::Leticode;
    cfg.vocab_gguf = None;
    cfg.session_id = format!("cr-{tag}-{}", std::process::id());
    cfg.socket = scratch.join(format!("{tag}.sock"));
    cfg.store = Some(scratch.join(format!("{tag}.db")));
    cfg.providers_file = Some(providers);
    cfg.provider = Some(ProviderConfig {
        name: "deepseek".into(),
        model: Some("deepseek-chat".into()),
        api_key: None,
        thinking: false,
    });
    cfg.http_retries = 1;
    cfg.endpoint_waits = vec![Duration::from_secs(30)];
    cfg.limit_retry_rounds = 0;
    cfg.fallback = Vec::new();
    let parts = Parts::load(&cfg).expect("byte vocabulary");
    *parts.mode_store.write().unwrap() = letibot_harnessd::modes::ModeStore::default();

    let session = cfg.session_id.clone();
    let registry = Registry::new();
    registry
        .create(session.clone(), "", Sessions::wiring(&cfg))
        .expect("fresh registry");
    let daemon = Daemon::serve(registry.clone(), &cfg.socket).expect("socket");
    let (client, _hello, reader) = HeadClient::attach(
        &cfg.socket,
        &session,
        0,
        "tui",
        "commands-during-retry",
        Caps::default(),
    )
    .expect("head attaches");
    let (tx, rx) = channel();
    std::thread::spawn(move || pump(reader, tx));
    let hub = registry.get(&session).expect("session held");
    let mut sessions =
        Sessions::open_first(&parts, cfg.clone(), registry.clone()).expect("session opens");
    let driver = {
        let registry = registry.clone();
        let hub = hub.clone();
        std::thread::spawn(move || {
            let mut client = client;
            let mut rec = Rec::default();
            let ran = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                body(&mut client, &rx, &hub, &mut rec);
            }));
            registry.close();
            if let Err(why) = ran {
                std::panic::resume_unwind(why);
            }
            rec
        })
    };
    daemon.run(&mut sessions, |_, _| {});
    let rec = driver.join().expect("driver thread");
    daemon.shutdown();
    (rec, hub)
}

#[test]
fn a_model_switch_during_the_retry_ladder_poses_the_card_and_now_reasks_at_once() {
    let _env = lock_env();
    let ds = Fake502::serve();
    let target = FakeOk::serve();
    let (rec, _hub) = drive("switch", &ds, &target, {
        let ds = Fake502 {
            url: ds.url.clone(),
            seen: ds.seen.clone(),
        };
        let target = FakeOk {
            url: target.url.clone(),
            bodies: target.bodies.clone(),
        };
        move |client, rx, hub, rec| {
            client.prompt(0, PROMPT).expect("prompt accepted");
            wait_for(Duration::from_secs(5), "the first 502", || ds.seen() >= 1);
            client
                .slash(0, "models glm/glm-4.6")
                .expect("models line accepted");
            assert!(
                pump_until(rx, rec, Duration::from_secs(4), |r| r.card.is_some()),
                "no WHEN card while the ladder was still running: warnings {:?}",
                rec.warnings
            );
            let card = rec.card.clone().expect("the card");
            assert_eq!(card.choices.len(), 5, "{:?}", card.choices);
            assert!(
                card.choices[2].starts_with("now, abort the current call"),
                "{:?}",
                card.choices
            );
            client
                .answer_question(&card.req_id, QuestionAnswer::choosing(2))
                .expect("answer accepted");
            assert!(
                pump_until(rx, rec, Duration::from_secs(4), |_| {
                    target.bodies().iter().any(|b| model_of(b) == "glm-4.6")
                }),
                "the next request did not go to glm/glm-4.6: target {:?}, warnings {:?}",
                target
                    .bodies()
                    .iter()
                    .map(|b| model_of(b))
                    .collect::<Vec<_>>(),
                rec.warnings
            );
            pump_until(rx, rec, Duration::from_secs(4), |_| answered(hub));
        }
    });
    assert!(
        target.bodies().iter().any(|b| model_of(b) == "glm-4.6"),
        "the new door was never asked: {:?}",
        target
            .bodies()
            .iter()
            .map(|b| model_of(b))
            .collect::<Vec<_>>()
    );
    assert!(
        rec.warnings
            .iter()
            .any(|(c, _)| c == "model_switch_applied"),
        "the switch was not applied: {:?}",
        rec.warnings
    );
}

#[test]
fn a_read_only_verb_answers_during_the_retry_ladder() {
    let _env = lock_env();
    let ds = Fake502::serve();
    let target = FakeOk::serve();
    let (rec, _hub) = drive("read", &ds, &target, {
        let ds = Fake502 {
            url: ds.url.clone(),
            seen: ds.seen.clone(),
        };
        move |client, rx, _hub, rec| {
            client.prompt(0, PROMPT).expect("prompt accepted");
            wait_for(Duration::from_secs(5), "the first 502", || ds.seen() >= 1);
            for (line, needle) in [
                ("tools", "tool(s) seated"),
                ("boundary", "boundary"),
                ("models", "now answering"),
            ] {
                client.slash(0, line).expect("slash accepted");
                let prefix = format!("/{line}");
                let is_answer = |c: &str, d: &str| {
                    matches!(c, "slash" | "slash_listing") && d.starts_with(&prefix)
                };
                assert!(
                    pump_until(rx, rec, Duration::from_secs(4), |r| {
                        r.warnings.iter().any(|(c, d)| is_answer(c, d))
                    }),
                    "`/{line}` was not answered while the ladder ran: {:?}",
                    rec.warnings
                );
                let detail = rec
                    .warnings
                    .iter()
                    .find(|(c, d)| is_answer(c, d))
                    .map(|(_, d)| d.clone())
                    .unwrap_or_default();
                assert!(
                    detail.contains(needle),
                    "`/{line}` answer did not carry `{needle}`: {detail}"
                );
            }
        }
    });
    assert!(
        rec.warnings.iter().any(
            |(c, d)| matches!(c.as_str(), "slash" | "slash_listing") && d.starts_with("/tools")
        ),
        "{:?}",
        rec.warnings
    );
}

#[test]
fn a_mode_change_applies_during_the_retry_ladder() {
    let _env = lock_env();
    let ds = Fake502::serve();
    let target = FakeOk::serve();
    let (rec, _hub) = drive("mode", &ds, &target, {
        let ds = Fake502 {
            url: ds.url.clone(),
            seen: ds.seen.clone(),
        };
        move |client, rx, _hub, rec| {
            client.prompt(0, PROMPT).expect("prompt accepted");
            wait_for(Duration::from_secs(5), "the first 502", || ds.seen() >= 1);
            client
                .set_mode(0, "writes-allowed", false)
                .expect("mode accepted");
            assert!(
                pump_until(rx, rec, Duration::from_secs(4), |r| {
                    r.warnings
                        .iter()
                        .any(|(c, d)| c == "mode_set" && d.contains("writes allowed"))
                }),
                "the mode change waited for the ladder: {:?}",
                rec.warnings
            );
        }
    });
    assert!(
        rec.warnings
            .iter()
            .any(|(c, d)| c == "mode_set" && d.contains("writes allowed")),
        "{:?}",
        rec.warnings
    );
}

#[test]
fn an_interrupt_stops_the_retry_ladder_at_once() {
    let _env = lock_env();
    let ds = Fake502::serve();
    let target = FakeOk::serve();
    let (rec, _hub) = drive("interrupt", &ds, &target, {
        let ds = Fake502 {
            url: ds.url.clone(),
            seen: ds.seen.clone(),
        };
        move |client, rx, _hub, rec| {
            client.prompt(0, PROMPT).expect("prompt accepted");
            wait_for(Duration::from_secs(5), "the first 502", || ds.seen() >= 1);
            client
                .interrupt(0, "operator stopped this turn")
                .expect("interrupt accepted");
            assert!(
                pump_until(rx, rec, Duration::from_secs(4), |r| {
                    r.failures
                        .iter()
                        .chain(r.interrupted.iter())
                        .any(|s| s.contains("stopped while the retry was waiting"))
                }),
                "the stop did not end the retry wait: failures {:?} interrupted {:?}",
                rec.failures,
                rec.interrupted
            );
        }
    });
    assert!(
        rec.failures
            .iter()
            .chain(rec.interrupted.iter())
            .any(|s| s.contains("stopped while the retry was waiting")),
        "{:?} {:?}",
        rec.failures,
        rec.interrupted
    );
}

#[test]
fn commands_act_while_a_tool_call_blocks() {
    let _env = lock_env();
    let tool = FakeTool::serve("read", serde_json::json!({"path": "blocked.txt"}));
    let target = FakeOk::serve();
    let tool_url = tool.url.clone();
    let target_url = target.url.clone();
    let fifo = Arc::new(Mutex::new(Option::<std::path::PathBuf>::None));
    let setup_fifo = fifo.clone();
    let body_fifo = fifo.clone();
    let (rec, _hub) = drive_with(
        "tool",
        &tool_url,
        &target_url,
        move |ws| {
            let path = ws.join("blocked.txt");
            let c = std::ffi::CString::new(path.to_string_lossy().as_ref()).expect("path");
            // SAFETY: `c` is a valid NUL-terminated path for the call's duration.
            assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0, "mkfifo");
            *setup_fifo.lock().unwrap_or_else(|e| e.into_inner()) = Some(path);
        },
        move |client, rx, _hub, rec| {
            client.prompt(0, PROMPT).expect("prompt accepted");
            wait_for(Duration::from_secs(5), "the tool-call request", || {
                tool.seen() >= 1
            });
            // The read tool blocks on the FIFO now; both commands must still be answered.
            client.slash(0, "tools").expect("tools accepted");
            assert!(
                pump_until(rx, rec, Duration::from_secs(4), |r| {
                    r.warnings.iter().any(|(c, d)| {
                        matches!(c.as_str(), "slash" | "slash_listing") && d.starts_with("/tools")
                    })
                }),
                "`/tools` waited for the blocked tool call: {:?}",
                rec.warnings
            );
            client
                .set_mode(0, "read-only", false)
                .expect("mode accepted");
            assert!(
                pump_until(rx, rec, Duration::from_secs(4), |r| {
                    r.warnings
                        .iter()
                        .any(|(c, d)| c == "mode_set" && d.contains("read-only"))
                }),
                "the mode change waited for the blocked tool call: {:?}",
                rec.warnings
            );
            client
                .slash(0, "models glm/glm-4.6")
                .expect("models accepted");
            assert!(
                pump_until(rx, rec, Duration::from_secs(4), |r| r.card.is_some()),
                "no WHEN card while the tool call was blocked: {:?}",
                rec.warnings
            );
            let card = rec.card.clone().expect("card");
            assert_eq!(card.choices.len(), 5, "{:?}", card.choices);
            assert!(
                !rec.warnings
                    .iter()
                    .any(|(c, _)| c == "model_switch_applied"),
                "the switch landed before the answer: {:?}",
                rec.warnings
            );
            assert!(
                target
                    .bodies
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .is_empty(),
                "the switch moved before the card was answered"
            );
            let path = body_fifo
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone()
                .expect("the fifo path");
            // Let the blocked read finish so the turn can end cleanly; a writer with no reader
            // is left on its own thread rather than holding the driver.
            std::thread::spawn(move || {
                let _ = std::fs::write(path, "unblocked\n");
            });
            let finished = pump_until(rx, rec, Duration::from_secs(4), |_| tool.seen() >= 2);
            assert!(
                finished,
                "the tool call did not finish after the FIFO was unblocked: seen {} permission {:?} warnings {:?} failures {:?}",
                tool.seen(),
                rec.permission,
                rec.warnings,
                rec.failures
            );
        },
    );
    assert!(
        rec.warnings.iter().any(|(c, d)| {
            matches!(c.as_str(), "slash" | "slash_listing") && d.starts_with("/tools")
        }),
        "{:?}",
        rec.warnings
    );
}

#[test]
fn commands_act_while_adjudication_is_pending() {
    let _env = lock_env();
    let tool = FakeTool::serve(
        "write",
        serde_json::json!({"path": "out.txt", "content": "x"}),
    );
    let target = FakeOk::serve();
    let tool_url = tool.url.clone();
    let target_url = target.url.clone();
    let (rec, _hub) = drive_with(
        "adjudicate",
        &tool_url,
        &target_url,
        |_| {},
        move |client, rx, _hub, rec| {
            client.prompt(0, PROMPT).expect("prompt accepted");
            assert!(
                pump_until(rx, rec, Duration::from_secs(5), |r| r.permission.is_some()),
                "the permission card never arrived: warnings {:?}",
                rec.warnings
            );
            let perm = rec.permission.clone().expect("permission req id");
            client.slash(0, "tools").expect("tools accepted");
            assert!(
                pump_until(rx, rec, Duration::from_secs(4), |r| {
                    r.warnings.iter().any(|(c, d)| {
                        matches!(c.as_str(), "slash" | "slash_listing") && d.starts_with("/tools")
                    })
                }),
                "`/tools` waited for the pending adjudication: {:?}",
                rec.warnings
            );
            client
                .set_mode(0, "read-only", false)
                .expect("mode accepted");
            assert!(
                pump_until(rx, rec, Duration::from_secs(4), |r| {
                    r.warnings.iter().any(|(c, d)| {
                        (c == "mode_set" && d.contains("read-only"))
                            || (c == "slash" && d.contains("queued behind the running turn"))
                    })
                }),
                "the mode line got no answer while adjudication was pending: {:?}",
                rec.warnings
            );
            client
                .slash(0, "models glm/glm-4.6")
                .expect("models accepted");
            assert!(
                pump_until(rx, rec, Duration::from_secs(4), |r| r.card.is_some()),
                "no WHEN card while adjudication was pending: {:?}",
                rec.warnings
            );
            assert!(
                !rec.warnings
                    .iter()
                    .any(|(c, _)| c == "model_switch_applied"),
                "the switch landed before the answer: {:?}",
                rec.warnings
            );
            assert!(
                target
                    .bodies
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .is_empty(),
                "the switch moved before the card was answered"
            );
            client
                .answer(&perm, "reject_once")
                .expect("refusal accepted");
        },
    );
    assert!(rec.permission.is_some(), "no permission card was recorded");
    assert!(rec.card.is_some(), "no WHEN card was shown");
}

#[test]
fn a_verb_that_must_wait_says_so_at_once_during_the_ladder() {
    let _env = lock_env();
    let ds = Fake502::serve();
    let target = FakeOk::serve();
    let (rec, _hub) = drive("queued", &ds, &target, {
        let ds = Fake502 {
            url: ds.url.clone(),
            seen: ds.seen.clone(),
        };
        move |client, rx, _hub, rec| {
            client.prompt(0, PROMPT).expect("prompt accepted");
            wait_for(Duration::from_secs(5), "the first 502", || ds.seen() >= 1);
            client.slash(0, "clear").expect("slash accepted");
            assert!(
                pump_until(rx, rec, Duration::from_secs(4), |r| {
                    r.warnings
                        .iter()
                        .any(|(c, d)| c == "slash" && d.contains("queued behind the running turn"))
                }),
                "`/clear` waited in silence: {:?}",
                rec.warnings
            );
        }
    });
    assert!(
        rec.warnings
            .iter()
            .any(|(c, d)| c == "slash" && d.contains("queued behind the running turn")),
        "{:?}",
        rec.warnings
    );
}

/// `/retry` sent while a turn runs (a plan check's turn on an idle session is one) waits for the
/// court and says so at once, in the reply shape a seat's wait reads. The turn must not take the
/// line and drop it.
#[test]
fn a_retry_during_a_turn_is_queued_and_said() {
    let _env = lock_env();
    let ds = Fake502::serve();
    let target = FakeOk::serve();
    let (rec, _hub) = drive("retry-queued", &ds, &target, {
        let ds = Fake502 {
            url: ds.url.clone(),
            seen: ds.seen.clone(),
        };
        move |client, rx, _hub, rec| {
            client.prompt(0, PROMPT).expect("prompt accepted");
            wait_for(Duration::from_secs(5), "the first 502", || ds.seen() >= 1);
            client.slash(0, "retry").expect("slash accepted");
            assert!(
                pump_until(rx, rec, Duration::from_secs(4), |r| {
                    r.warnings.iter().any(|(c, d)| {
                        c == "slash" && d.starts_with("/retry\nqueued behind the running turn")
                    })
                }),
                "`/retry` got no answer while the turn ran: {:?}",
                rec.warnings
            );
        }
    });
    assert!(
        rec.warnings
            .iter()
            .any(|(c, d)| c == "slash" && d.starts_with("/retry\nqueued behind the running turn")),
        "{:?}",
        rec.warnings
    );
}
