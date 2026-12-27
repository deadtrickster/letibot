//! `/retry` continues a failed turn by re-asking the exact request it last sent - no new
//! user row, no notice row, no steering text - and the failure line names it.

use std::io::Write;
use std::net::TcpListener;
use std::sync::mpsc::{Receiver, RecvTimeoutError, channel};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, AtomicUsize, Ordering},
};
use std::time::{Duration, Instant};

use letibot_harnessd::config::{Config, ProviderConfig, Seat};
use letibot_harnessd::{Daemon, Dialect, Parts, Sessions};
use letibot_sessionlog::client::{HeadClient, Inbound, pump};
use letibot_sessionlog::event::SessionEvent as Ev;
use letibot_sessionlog::protocol::{Caps, ServerFrame};
use letibot_sessionlog::registry::Registry;
use letibot_transcript::TranscriptItem;

mod support;

use support::stub::{answer_probe, is_probe, read_request};

const PROMPT: &str = "say hello";
const ANSWER: &str = "the-provider-answered";

#[derive(Clone)]
struct Endpoint {
    port: u16,
    refuse: Arc<AtomicUsize>,
    bodies: Arc<Mutex<Vec<String>>>,
    /// While set, a completion is answered only once it is cleared: the turn stays in its round.
    hold: Arc<AtomicBool>,
}

impl Endpoint {
    fn start() -> Endpoint {
        let listener = TcpListener::bind("127.0.0.1:0").expect("an ephemeral port");
        let port = listener.local_addr().unwrap().port();
        let refuse = Arc::new(AtomicUsize::new(2));
        let bodies: Arc<Mutex<Vec<String>>> = Default::default();
        let hold = Arc::new(AtomicBool::new(false));
        let (r, b, held) = (refuse.clone(), bodies.clone(), hold.clone());
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut conn) = stream else { continue };
                let (line, body) = read_request(conn.try_clone().expect("clone"));
                if is_probe(&line, &body) {
                    let _ = answer_probe(conn);
                    continue;
                }
                if line.starts_with("GET /props") {
                    let _ = conn.write_all(
                        b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 2\r\n\r\n{}",
                    );
                    let _ = conn.flush();
                    continue;
                }
                if !body.is_empty() {
                    b.lock().unwrap_or_else(|e| e.into_inner()).push(body);
                }
                let owed = r.load(Ordering::SeqCst);
                if owed > 0 {
                    r.store(owed - 1, Ordering::SeqCst);
                    let out = json_refusal();
                    let _ = write!(
                        conn,
                        "HTTP/1.1 503 Service Unavailable\r\nContent-Type: application/json\r\n\
                         Content-Length: {}\r\nConnection: close\r\n\r\n{out}",
                        out.len()
                    );
                    let _ = conn.flush();
                    continue;
                }
                let held = held.clone();
                std::thread::spawn(move || {
                    while held.load(Ordering::SeqCst) {
                        std::thread::sleep(Duration::from_millis(20));
                    }
                    let body = format!(
                        "data: {{\"choices\":[{{\"delta\":{{\"content\":\"{ANSWER}\"}}}}]}}\n\n\
                         data: {{\"choices\":[{{\"delta\":{{}},\"finish_reason\":\"stop\"}}]}}\n\n\
                         data: [DONE]\n\n"
                    );
                    let _ = write!(
                        conn,
                        "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n\
                         Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = conn.flush();
                });
            }
        });
        Endpoint {
            port,
            refuse,
            bodies,
            hold,
        }
    }
    fn bodies(&self) -> Vec<String> {
        self.bodies
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }
}

fn json_refusal() -> &'static str {
    r#"{"error":{"message":"the endpoint is having a bad minute"}}"#
}

#[derive(Default)]
struct Rec {
    failed: Vec<String>,
    items: Vec<TranscriptItem>,
    answerm: usize,
    said: Vec<String>,
}

fn fold(rec: &mut Rec, inb: Inbound) {
    match Inbound::frame(inb) {
        ServerFrame::Event(env) => match &env.event {
            Ev::TurnFailed { error, .. } => rec.failed.push(error.clone()),
            Ev::TranscriptAppended {
                item: Some(item), ..
            }
            | Ev::TranscriptContent { item, .. } => {
                if matches!(item.as_ref(), TranscriptItem::Assistant { text, .. } if text.contains(ANSWER))
                {
                    rec.answerm += 1;
                }
                rec.items.push(item.as_ref().clone());
            }
            Ev::Warning { code, detail, .. } => rec.said.push(format!("{code}: {detail}")),
            _ => {}
        },
        ServerFrame::Rejected { reason, .. } => panic!("refused frame: {reason}"),
        _ => {}
    }
}

fn watch(rx: &Receiver<Inbound>, rec: &mut Rec, done: impl Fn(&Rec) -> bool) {
    let deadline = Instant::now() + Duration::from_secs(60);
    while Instant::now() < deadline && !done(rec) {
        match rx.recv_timeout(Duration::from_millis(100)) {
            Ok(inb) => fold(rec, inb),
            Err(RecvTimeoutError::Timeout) => {}
            Err(e) => panic!("head pump died: {e}"),
        }
    }
    assert!(
        done(rec),
        "deadline passed; rec failed={:?} said={:?}",
        rec.failed,
        rec.said
    );
}

fn config(scratch: &std::path::Path, endpoint: &Endpoint) -> Config {
    let ws = scratch.join("ws");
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
        name: "deepseek".into(),
        model: Some("deepseek-chat".into()),
        api_key: Some("sk-test".into()),
        thinking: false,
    });
    cfg.leticode =
        letibot_harnessd::leticode_config::LeticodeConfig::load(&scratch.join("leticode.toml"))
            .expect("scratch leticode.toml parses");
    cfg.store = Some(scratch.join("retry.db"));
    cfg.socket = scratch.join("retry.sock");
    cfg.session_id = "retry-failed-turn".into();
    std::fs::create_dir_all(scratch.join("letibot")).expect("config dir");
    std::fs::write(
        scratch.join("letibot/providers.toml"),
        format!(
            "# Written by retry_failed_turn.rs.\n\
             [deepseek]\nkey = \"sk-test\"\nurl = \"http://127.0.0.1:{}/v1/chat/completions\"\n",
            endpoint.port
        ),
    )
    .expect("providers.toml");
    cfg.providers_file = Some(scratch.join("letibot/providers.toml"));
    cfg
}

#[test]
fn retry_re_sends_the_same_request_with_no_new_user_row() {
    let scratch = letibot_sessionlog::testing::scratch("letibot-retry-failed-turn");
    let endpoint = Endpoint::start();
    let cfg = config(&scratch, &endpoint);
    let parts = Parts::load(&cfg).expect("parts load");
    let session = cfg.session_id.clone();
    let registry = Registry::new();
    registry
        .create(session.clone(), "", Sessions::wiring(&cfg))
        .expect("session created");
    let daemon = Daemon::serve(registry.clone(), &cfg.socket).expect("socket binds");
    let (mut client, _hello, reader) = HeadClient::attach(
        &cfg.socket,
        &session,
        0,
        "tui",
        "retry-test",
        Caps::default(),
    )
    .expect("head attaches");
    let (tx, rx) = channel();
    std::thread::spawn(move || pump(reader, tx));
    let hub = registry.get(&session).expect("hub");
    let mut sessions = Sessions::open_first(&parts, cfg.clone(), registry.clone()).expect("opens");

    let driver = {
        let registry = registry.clone();
        std::thread::spawn(move || {
            let ran = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let mut rec = Rec::default();
                client.prompt(0, PROMPT).expect("prompt accepted");
                watch(&rx, &mut rec, |r| !r.failed.is_empty());
                assert!(
                    rec.failed[0].contains("/retry asks again"),
                    "the failure line does not name /retry: {}",
                    rec.failed[0]
                );
                let failed_bodies = endpoint.bodies();
                assert!(
                    failed_bodies.len() >= 2,
                    "the ladder did not ask twice: {failed_bodies:?}"
                );
                endpoint.refuse.store(0, Ordering::SeqCst);
                client.slash(0, "retry").expect("slash accepted");
                watch(&rx, &mut rec, |r| r.answerm >= 1);
                let after = endpoint.bodies();
                assert_eq!(
                    after.last().expect("retry request"),
                    failed_bodies.last().expect("failed request"),
                    "the retry request is not byte-identical to the failed one"
                );
                rec.items.clear();
                for it in hub.snapshot().items {
                    if let Some(item) = it.item {
                        rec.items.push(item);
                    }
                }
                rec
            }));
            registry.close();
            match ran {
                Ok(rec) => rec,
                Err(why) => std::panic::resume_unwind(why),
            }
        })
    };
    daemon.run(&mut sessions, |_, _| {});
    let rec = driver.join().expect("driver joins");
    daemon.shutdown();
    assert_eq!(
        rec.failed.len(),
        1,
        "one failed turn before /retry: {:?}",
        rec.failed
    );
    let users: Vec<String> = rec
        .items
        .iter()
        .filter_map(|i| match i {
            TranscriptItem::User { parts, .. } => Some(
                parts
                    .iter()
                    .filter_map(|p| match p {
                        letibot_transcript::UserPart::Text { text } => Some(text.clone()),
                        _ => None,
                    })
                    .collect::<Vec<_>>()
                    .join("\n"),
            ),
            _ => None,
        })
        .collect();
    assert_eq!(
        users,
        vec![PROMPT.to_string()],
        "a new user row was added: {:?}",
        rec.items
    );
    assert!(
        !rec.items
            .iter()
            .any(|i| matches!(i, TranscriptItem::Notice { .. })),
        "a notice row was added: {:?}",
        rec.items.len()
    );
    let answers: Vec<&String> = rec
        .items
        .iter()
        .filter_map(|i| match i {
            TranscriptItem::Assistant { text, .. } => Some(text),
            _ => None,
        })
        .collect();
    assert_eq!(
        answers.len(),
        1,
        "expected only the answer: {:?}",
        rec.items
    );
    assert!(answers[0].contains(ANSWER), "answer missing: {:?}", answers);
}

#[test]
fn a_prompt_queued_behind_a_failed_turn_still_runs() {
    let scratch = letibot_sessionlog::testing::scratch("letibot-queue-after-fail");
    let endpoint = Endpoint::start();
    let cfg = config(&scratch, &endpoint);
    let parts = Parts::load(&cfg).expect("parts load");
    let session = cfg.session_id.clone();
    let registry = Registry::new();
    registry
        .create(session.clone(), "", Sessions::wiring(&cfg))
        .expect("session created");
    let daemon = Daemon::serve(registry.clone(), &cfg.socket).expect("socket binds");
    let (mut client, _hello, reader) = HeadClient::attach(
        &cfg.socket,
        &session,
        0,
        "tui",
        "queue-after-fail-test",
        Caps::default(),
    )
    .expect("head attaches");
    let (tx, rx) = channel();
    std::thread::spawn(move || pump(reader, tx));
    let hub = registry.get(&session).expect("hub");
    let mut sessions = Sessions::open_first(&parts, cfg.clone(), registry.clone()).expect("opens");

    let driver = {
        let registry = registry.clone();
        std::thread::spawn(move || {
            let ran = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let mut rec = Rec::default();
                client.prompt(0, PROMPT).expect("prompt accepted");
                let deadline = Instant::now() + Duration::from_secs(30);
                while endpoint.bodies().is_empty() && Instant::now() < deadline {
                    if let Ok(inb) = rx.recv_timeout(Duration::from_millis(20)) {
                        fold(&mut rec, inb);
                    }
                }
                assert!(
                    !endpoint.bodies().is_empty(),
                    "the first turn never reached the endpoint"
                );
                client
                    .prompt_delivered(
                        0,
                        "second question",
                        Vec::new(),
                        None,
                        None,
                        letibot_sessionlog::PromptDelivery::Queue,
                    )
                    .expect("queued prompt accepted");
                watch(&rx, &mut rec, |r| r.answerm >= 1);
                rec.items.clear();
                for it in hub.snapshot().items {
                    if let Some(item) = it.item {
                        rec.items.push(item);
                    }
                }
                assert!(!hub.has_queued_prompt(), "the queue did not drain");
                rec
            }));
            registry.close();
            match ran {
                Ok(rec) => rec,
                Err(why) => std::panic::resume_unwind(why),
            }
        })
    };
    daemon.run(&mut sessions, |_, _| {});
    let rec = driver.join().expect("driver joins");
    daemon.shutdown();
    assert!(
        rec.failed.len() == 1,
        "the first turn failed once: {:?}",
        rec.failed
    );
    let texts: Vec<String> = rec
        .items
        .iter()
        .filter_map(|i| match i {
            TranscriptItem::User { parts, .. } => Some(
                parts
                    .iter()
                    .filter_map(|p| match p {
                        letibot_transcript::UserPart::Text { text } => Some(text.clone()),
                        _ => None,
                    })
                    .collect::<Vec<_>>()
                    .join("\n"),
            ),
            _ => None,
        })
        .collect();
    assert!(
        texts.iter().any(|t| t == "second question"),
        "the queued prompt never ran: {texts:?}"
    );
    assert!(
        rec.items
            .iter()
            .any(|i| matches!(i, TranscriptItem::Assistant { text, .. } if text.contains(ANSWER))),
        "the queued prompt was not answered: {:?}",
        rec.items
    );
}

/// `/retry` runs a whole turn, and its answer is said when the turn is taken: a seat waiting on
/// the reply is not held for the turn. Here the retried request is held at the endpoint, so a
/// reply said only at the turn's end never arrives while the test watches.
#[test]
fn retry_is_answered_when_the_turn_is_taken_not_when_it_ends() {
    let scratch = letibot_sessionlog::testing::scratch("letibot-retry-answered-early");
    let endpoint = Endpoint::start();
    let cfg = config(&scratch, &endpoint);
    let parts = Parts::load(&cfg).expect("parts load");
    let session = cfg.session_id.clone();
    let registry = Registry::new();
    registry
        .create(session.clone(), "", Sessions::wiring(&cfg))
        .expect("session created");
    let daemon = Daemon::serve(registry.clone(), &cfg.socket).expect("socket binds");
    let (mut client, _hello, reader) = HeadClient::attach(
        &cfg.socket,
        &session,
        0,
        "tui",
        "retry-early-test",
        Caps::default(),
    )
    .expect("head attaches");
    let (tx, rx) = channel();
    std::thread::spawn(move || pump(reader, tx));
    let mut sessions = Sessions::open_first(&parts, cfg.clone(), registry.clone()).expect("opens");

    let driver = {
        let registry = registry.clone();
        std::thread::spawn(move || {
            let ran = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let mut rec = Rec::default();
                client.prompt(0, PROMPT).expect("prompt accepted");
                watch(&rx, &mut rec, |r| !r.failed.is_empty());
                endpoint.refuse.store(0, Ordering::SeqCst);
                endpoint.hold.store(true, Ordering::SeqCst);
                let before = endpoint.bodies().len();
                client.slash(0, "retry").expect("slash accepted");
                let answered = |r: &Rec| {
                    r.said
                        .iter()
                        .any(|s| s.starts_with("slash: /retry\n") && s.contains("asked again"))
                };
                let deadline = Instant::now() + Duration::from_secs(15);
                while Instant::now() < deadline && !answered(&rec) {
                    if let Ok(inb) = rx.recv_timeout(Duration::from_millis(100)) {
                        fold(&mut rec, inb);
                    }
                }
                let early = answered(&rec);
                let deadline = Instant::now() + Duration::from_secs(15);
                while Instant::now() < deadline && endpoint.bodies().len() <= before {
                    std::thread::sleep(Duration::from_millis(20));
                }
                let reached = endpoint.bodies().len() > before;
                endpoint.hold.store(false, Ordering::SeqCst);
                watch(&rx, &mut rec, |r| r.answerm >= 1);
                (early, reached, rec)
            }));
            registry.close();
            match ran {
                Ok(out) => out,
                Err(why) => std::panic::resume_unwind(why),
            }
        })
    };
    daemon.run(&mut sessions, |_, _| {});
    let (early, reached, rec) = driver.join().expect("driver joins");
    daemon.shutdown();
    assert!(reached, "the retried request never reached the endpoint");
    assert!(
        early,
        "/retry was not answered while its turn ran: {:?}",
        rec.said
    );
    let answers = rec
        .said
        .iter()
        .filter(|s| s.starts_with("slash: /retry"))
        .count();
    assert_eq!(answers, 1, "/retry answered once: {:?}", rec.said);
}
