//! A model switch taken while the door holds its first byte must pose the WHEN card at
//! once and `now` must cancel the waiting request and ask the new door. Both the typed line and
//! the picker's line (`models NAME when`) are the same question mid-turn.

use std::io::Write;
use std::net::TcpListener;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use letibot_harnessd::config::{Config, ProviderConfig, Seat};
use letibot_harnessd::{Daemon, Dialect, Parts, Sessions};
use letibot_sessionlog::client::{HeadClient, Inbound, pump};
use letibot_sessionlog::event::SessionEvent;
use letibot_sessionlog::protocol::{Caps, ServerFrame};
use letibot_sessionlog::question::QuestionAnswer;
use letibot_sessionlog::registry::Registry;

mod support;

use support::stub::{answer_probe, is_probe, read_request};

const PROMPT: &str = "say hello";
const ANSWER: &str = "the-new-door-answered";

/// Env is process-global; these tests run one at a time.
static ENV: Mutex<()> = Mutex::new(());

fn lock_env() -> std::sync::MutexGuard<'static, ()> {
    ENV.lock().unwrap_or_else(|e| e.into_inner())
}

/// A canned door that accepts the request and then holds the first byte for far longer than the
/// test: the wait row shows attempt 1 of 3 against a deadline it will not reach.
struct Held {
    url: String,
    seen: Arc<AtomicU64>,
}

impl Held {
    fn serve() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("a loopback port");
        let url = format!(
            "http://127.0.0.1:{}/v1/chat/completions",
            listener.local_addr().unwrap().port()
        );
        let seen = Arc::new(AtomicU64::new(0));
        let count = seen.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(conn) = stream else { continue };
                let clone = conn.try_clone().expect("clone");
                let (line, body) = read_request(clone);
                if is_probe(&line, &body) {
                    let _ = answer_probe(conn);
                    continue;
                }
                count.fetch_add(1, Ordering::SeqCst);
                // Hold the socket with nothing written: no status line, no headers, no byte.
                std::thread::spawn(move || {
                    std::thread::sleep(Duration::from_secs(120));
                    drop(conn);
                });
            }
        });
        Self { url, seen }
    }
}

/// The new door: answers at once, and records every request body it was sent.
#[derive(Clone)]
struct Target {
    url: String,
    bodies: Arc<Mutex<Vec<String>>>,
}

impl Target {
    fn serve() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("a loopback port");
        let url = format!(
            "http://127.0.0.1:{}/v1/chat/completions",
            listener.local_addr().unwrap().port()
        );
        let bodies: Arc<Mutex<Vec<String>>> = Default::default();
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
    fn models(&self) -> Vec<String> {
        self.bodies
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .map(|b| {
                let v: serde_json::Value =
                    serde_json::from_str(b).unwrap_or(serde_json::Value::Null);
                v["model"].as_str().unwrap_or_default().to_string()
            })
            .collect()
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

fn drive<F>(tag: &str, held: &Held, target: &Target, body: F) -> Rec
where
    F: FnOnce(&mut HeadClient, &Receiver<Inbound>, &Arc<letibot_sessionlog::hub::Hub>, &mut Rec)
        + Send
        + 'static,
{
    let scratch = letibot_sessionlog::testing::scratch_root().join(format!(
        "model-switch-first-byte-{tag}-{}-{}",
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
            held.url, target.url
        ),
    )
    .expect("providers.toml");
    std::fs::write(
        scratch.join("leticode.toml"),
        "# Written by model_switch_first_byte.rs.\n\
         [provider.deepseek]\nfirst_byte_seconds = 60\nanswer_seconds = 600\n\
         slow_notice_seconds = 600\n",
    )
    .expect("leticode.toml");
    let ws = scratch.join("ws");
    std::fs::create_dir_all(&ws).expect("workspace");
    let mut cfg = Config::for_this_box(&ws);
    cfg.web_search = None;
    cfg.permission = Vec::new();
    cfg.dialect = Dialect::Qwen;
    cfg.seat = Seat::Leticode;
    cfg.vocab_gguf = None;
    cfg.session_id = format!("msfb-{tag}-{}", std::process::id());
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
    cfg.endpoint_waits = Vec::new();
    cfg.limit_retry_rounds = 0;
    cfg.fallback = Vec::new();
    cfg.provider_timeout = None;
    cfg.leticode =
        letibot_harnessd::leticode_config::LeticodeConfig::load(&scratch.join("leticode.toml"))
            .expect("the scratch leticode.toml parses");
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
        "model-switch-first-byte-test",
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
    rec
}

fn run_switch(tag: &str, line: &str) {
    let held = Held::serve();
    let target = Target::serve();
    let held_seen = held.seen.clone();
    let line = line.to_string();
    let seen_by_driver = target.clone();
    let rec = drive(tag, &held, &target, move |client, rx, hub, rec| {
        client.prompt(0, PROMPT).expect("prompt accepted");
        wait_for(Duration::from_secs(5), "the held request", || {
            held_seen.load(Ordering::SeqCst) >= 1
        });
        client.slash(0, &line).expect("models line accepted");
        assert!(
            pump_until(rx, rec, Duration::from_secs(4), |r| r.card.is_some()),
            "no WHEN card before the first byte: warnings {:?}",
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
            pump_until(rx, rec, Duration::from_secs(5), |_| {
                seen_by_driver.models().iter().any(|m| m == "glm-4.6")
            }),
            "the waiting request was not re-asked on glm/glm-4.6: sent {:?}, warnings {:?}, \
             failures {:?}, interrupted {:?}",
            seen_by_driver.models(),
            rec.warnings,
            rec.failures,
            rec.interrupted
        );
        let answered = |hub: &letibot_sessionlog::hub::Hub| {
            hub.snapshot().items.iter().any(|i| {
                i.item.as_ref().is_some_and(|i| {
                    matches!(i, letibot_transcript::TranscriptItem::Assistant { text, .. }
                        if text.contains(ANSWER))
                })
            })
        };
        assert!(
            pump_until(rx, rec, Duration::from_secs(5), |_| answered(hub)),
            "the turn did not answer on the new door: warnings {:?}, failures {:?}",
            rec.warnings,
            rec.failures
        );
    });
    assert!(
        target.models().iter().any(|m| m == "glm-4.6"),
        "the new door was never asked: {:?}",
        target.models()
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
fn a_typed_models_line_during_a_held_first_byte_poses_the_card_and_now_reasks() {
    let _env = lock_env();
    run_switch("typed", "models glm/glm-4.6");
}

#[test]
fn a_picker_line_during_a_held_first_byte_poses_the_card_and_now_reasks() {
    let _env = lock_env();
    run_switch("picker", "models glm/glm-4.6 when");
}
