//! What is retryable, and for how long - measured through a real daemon, a real head and a
//! loopback stub, because the question is *how many times the provider was asked* and
//! nothing short of counting the stub's connections can say.

use std::io::Write;
use std::net::{TcpListener, TcpStream};
use std::sync::mpsc::{Receiver, RecvTimeoutError, channel};
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};
use std::time::{Duration, Instant};

use letibot_harnessd::config::{Config, ProviderConfig};
use letibot_harnessd::{Daemon, Dialect, Parts, Sessions};
use letibot_sessionlog::client::{HeadClient, Inbound, pump};
use letibot_sessionlog::protocol::{Caps, ServerFrame};
use letibot_sessionlog::registry::Registry;
use letibot_transcript::TranscriptItem;

mod support;

use support::stub::{answer_probe, is_probe, read_request};

/// The answer the stub streams when it is not refusing. A marker, so the row can be found.
const ANSWER: &str = "the-provider-answered";

/// The prompt. Nothing tool-shaped in it: this file is about the endpoint, not the work.
const PROMPT: &str = "say hello";

/// The provider's own sentence in a `503`'s body - the words a sentence must keep behind the click
/// because that is what gets pasted into a bug report.
const UNAVAILABLE: &str = "the endpoint is having a bad minute";

/// What a `429` that names money says, in OpenAI's own shape.
const NO_CREDIT: &str =
    r#"{"error":{"code":"insufficient_quota","message":"You exceeded your current quota"}}"#;

/// What a self-hosted instance mid-drain answers, in the words it actually used (R479, measured
/// 2026-12-09): the headers went out before the drain was noticed, so this arrives as **HTTP 200**
/// with the error inside the stream. `in_band_refusal` (crates/provider/src/openai.rs) gives that
/// chunk the response's status, which is how a server asking to be asked again somewhere else used
/// to end a turn: `Class::Refused`, `a refusal is not retried (1 call, no waiting)`.
const DRAINING: &str = "this instance is draining; retry against the next instance";

// ---------------------------------------------------------------------------
// The stub endpoint
// ---------------------------------------------------------------------------

/// What the stub does to a call, chosen per scenario.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Refusal {
    /// Accept the connection and hang up without a byte of answer - a transport failure, which is the
    /// class a DNS lookup failure and a refused connection both land in.
    HangUp = 0,
    /// `503 Service Unavailable`, the status a server reloading a model answers.
    Unavailable = 1,
    /// `401 Unauthorized` - a key the provider refused.
    Unauthorized = 2,
    /// `429` whose body says the account cannot pay.
    NoCredit = 3,
    /// **HTTP 200** whose stream carries `{"error":{…}}` naming a drain: the in-band refusal an
    /// instance on its way out answers with.
    Draining = 4,
}

impl Refusal {
    fn of(n: usize) -> Refusal {
        match n {
            1 => Refusal::Unavailable,
            2 => Refusal::Unauthorized,
            3 => Refusal::NoCredit,
            4 => Refusal::Draining,
            _ => Refusal::HangUp,
        }
    }
}

#[derive(Clone)]
struct Endpoint {
    port: u16,
    /// How many refusals are still owed, and what kind.
    left: Arc<AtomicUsize>,
    how: Arc<AtomicUsize>,
    /// How many calls this endpoint has been sent since the process started.
    seen: Arc<AtomicUsize>,
}

impl Endpoint {
    fn seen(&self) -> usize {
        self.seen.load(Ordering::SeqCst)
    }

    /// Refuse the next `n` calls in `how`, then answer.
    fn refuse(&self, n: usize, how: Refusal) {
        self.how.store(how as usize, Ordering::SeqCst);
        self.left.store(n, Ordering::SeqCst);
    }
}

fn endpoint() -> Endpoint {
    let listener = TcpListener::bind("127.0.0.1:0").expect("an ephemeral port");
    let port = listener.local_addr().unwrap().port();
    let left: Arc<AtomicUsize> = Arc::new(AtomicUsize::new(0));
    let how: Arc<AtomicUsize> = Arc::new(AtomicUsize::new(0));
    let seen: Arc<AtomicUsize> = Arc::new(AtomicUsize::new(0));
    let (l, h, s) = (left.clone(), how.clone(), seen.clone());
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut conn) = stream else { continue };
            let (line, body) = read_request(conn.try_clone().expect("clone the socket"));
            // The daemon's probe of the door is no round: answered, never counted, never a refusal.
            if is_probe(&line, &body) {
                let _ = answer_probe(conn);
                continue;
            }
            s.fetch_add(1, Ordering::SeqCst);
            // One connection at a time, so a load-then-subtract is a count. The accept loop is
            // this thread; the provider sends one request and waits for its answer.
            let owed = l.load(Ordering::SeqCst);
            if owed > 0 {
                l.store(owed - 1, Ordering::SeqCst);
                match Refusal::of(h.load(Ordering::SeqCst)) {
                    // Not a status at all: the connection goes away with nothing written, which is
                    // what a resolver that could not answer, or a server that is restarting, looks
                    // like from here.
                    Refusal::HangUp => {
                        let _ = conn.shutdown(std::net::Shutdown::Both);
                        continue;
                    }
                    Refusal::Unavailable => {
                        answer(&mut conn, 503, "Service Unavailable", UNAVAILABLE)
                    }
                    Refusal::Unauthorized => {
                        answer(&mut conn, 401, "Unauthorized", "invalid api key")
                    }
                    Refusal::NoCredit => answer(&mut conn, 429, "Too Many Requests", NO_CREDIT),
                    // The drain: a 200, because the status line was already sent, and the error in
                    // the body of the stream. Byte-for-byte the shape the door answered with.
                    Refusal::Draining => {
                        let body =
                            format!("data: {{\"error\":{{\"message\":\"{DRAINING}\"}}}}\n\n");
                        let _ = write!(
                            conn,
                            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n\
                             Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
                            body.len()
                        );
                        let _ = conn.flush();
                    }
                }
                continue;
            }
            let body = format!(
                "data: {{\"choices\":[{{\"delta\":{{\"content\":\"{ANSWER}\"}}}}]}}\n\n\
                 data: {{\"choices\":[{{\"delta\":{{}},\"finish_reason\":\"stop\"}}]}}\n\n\
                 data: {{\"choices\":[],\"usage\":{{\"prompt_tokens\":50,\"completion_tokens\":4}}}}\n\n\
                 data: [DONE]\n\n"
            );
            let _ = write!(
                conn,
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n\
                 Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = conn.flush();
        }
    });
    Endpoint {
        port,
        left,
        how,
        seen,
    }
}

/// One non-2xx answer, with the body the provider's own words live in.
fn answer(conn: &mut TcpStream, code: u16, why: &str, body: &str) {
    let _ = write!(
        conn,
        "HTTP/1.1 {code} {why}\r\nContent-Type: application/json\r\n\
         Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let _ = conn.flush();
}

// ---------------------------------------------------------------------------
// What one head saw
// ---------------------------------------------------------------------------

/// Everything one head was told, folded to the facts this file asserts on.
#[derive(Default)]
struct Rec {
    /// Every `turn_failed` sentence, in order - what the operator read under `FAILED - `.
    failed: Vec<String>,
    /// Every warning, as `code: detail` - which is how a head draws the row.
    said: Vec<String>,
}

impl Rec {
    /// The notice that says `[fallback]` moved this session, if one was said.
    fn fell_back(&self) -> Option<&String> {
        self.said.iter().find(|s| s.starts_with("model_fallback:"))
    }
}

fn fold(rec: &mut Rec, inb: Inbound) {
    if let ServerFrame::Event(env) = Inbound::frame(inb) {
        match &env.event {
            letibot_sessionlog::event::SessionEvent::TurnFailed { error, .. } => {
                rec.failed.push(error.clone());
            }
            // A move is a warning, and it is the row R479's scenarios read: `model_fallback` is
            // what the head draws when the session goes somewhere else.
            letibot_sessionlog::event::SessionEvent::Warning { code, detail, .. } => {
                rec.said.push(format!("{code}: {detail}"));
            }
            _ => {}
        }
    }
}

/// Pump until `done`, folding every frame in. The deadline is generous - it exists so a regression
/// reads as its missing fact rather than as a hung test.
fn watch(rx: &Receiver<Inbound>, rec: &mut Rec, done: impl Fn(&Rec) -> bool) {
    let deadline = Instant::now() + Duration::from_secs(90);
    while Instant::now() < deadline && !done(rec) {
        match rx.recv_timeout(Duration::from_millis(250)) {
            Ok(inb) => fold(rec, inb),
            Err(RecvTimeoutError::Timeout) => {}
            Err(e) => panic!("the head's pump died: {e}"),
        }
    }
}

/// How many of the stub's answers are rows yet - read off the daemon's own snapshot rather than
/// off an event tally, so this is the turn having ENDED and not a frame having arrived.
fn answers(hub: &letibot_sessionlog::hub::Hub) -> usize {
    hub.snapshot()
        .items
        .iter()
        .filter_map(|i| i.item.as_ref())
        .filter(|i| matches!(i, TranscriptItem::Assistant { text, .. } if text.contains(ANSWER)))
        .count()
}

/// A config for one session of this file, on the byte vocabulary and a loopback provider - so
/// nothing here needs a GGUF, a llama.cpp or a model file of any kind.
fn config(scratch: &std::path::Path, tag: &str, retries: u32) -> Config {
    let ws = scratch.join("ws");
    std::fs::create_dir_all(&ws).expect("the workspace");
    let mut cfg = Config::for_this_box(&ws);
    // These scenarios are about the retries themselves: the long waits after them are off.
    cfg.endpoint_waits = Vec::new();
    // Not this box's configuration: no web search, no permission file.
    cfg.web_search = None;
    cfg.permission = Vec::new();
    cfg.dialect = Dialect::Qwen;
    // The byte vocabulary: a session whose turns go to a provider needs no GGUF.
    cfg.vocab_gguf = None;
    cfg.session_id = format!("retry-policy-{tag}");
    cfg.socket = scratch.join(format!("{tag}.sock"));
    cfg.store = Some(scratch.join(format!("{tag}.db")));
    cfg.provider = Some(ProviderConfig {
        name: "deepseek".to_string(),
        model: Some("deepseek-chat".to_string()),
        // A key the session may not replace. The 401 arm asks the operator for a new key before
        // the ladder is consulted, and a card nobody can answer is a second subject in a file about
        // the retry rule.
        api_key: Some("sk-test".to_string()),
        thinking: false,
    });
    // No window, so no wall. The ledger is byte tokens here (one id per byte of the rendered
    // text), a large number for a prompt this small, and a compaction door firing in the middle of an
    // outage would be a second subject.
    cfg.context_window = None;
    // The ladder this file measures: the policy's own waits, so a scenario's cost is the policy's
    // and not a fixture's.
    cfg.http_retries = retries;
    // No `[fallback]`, so an exhausted ladder ends the turn rather than moving the session.
    cfg.fallback = Vec::new();
    cfg
}

/// One session, one daemon, one head - the driver on a thread of its own and the worker loop on
/// this one.
fn drive<F>(parts: &Parts, cfg: Config, body: F) -> Rec
where
    F: FnOnce(&mut HeadClient, &Receiver<Inbound>, &letibot_sessionlog::hub::Hub, &mut Rec)
        + Send
        + 'static,
{
    let session = cfg.session_id.clone();
    let registry = Registry::new();
    registry
        .create(session.clone(), "", Sessions::wiring(&cfg))
        .expect("a fresh registry has no session by that name");
    let daemon = Daemon::serve(registry.clone(), &cfg.socket).expect("the socket binds");
    let (client, _hello, reader) = HeadClient::attach(
        &cfg.socket,
        &session,
        0,
        "tui",
        "retry-policy-test",
        Caps::default(),
    )
    .expect("a head attaches");
    let (tx, rx) = channel();
    std::thread::spawn(move || pump(reader, tx));
    let hub = registry
        .get(&session)
        .expect("the session is in the registry");
    let mut sessions =
        Sessions::open_first(parts, cfg.clone(), registry.clone()).expect("the session opens");

    let driver = {
        let registry = registry.clone();
        let hub = hub.clone();
        std::thread::spawn(move || {
            let mut client = client;
            let mut rec = Rec::default();
            // The registry is closed even if the driver panics: a panic here would otherwise leave
            // `daemon.run` blocked on a bell nobody rings, and a regression would read as a hung test
            // rather than as the missing fact it is.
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
    let rec = driver.join().expect("the driver thread");
    daemon.shutdown();
    rec
}

// ---------------------------------------------------------------------------
// The test
// ---------------------------------------------------------------------------

/// The whole of the rule, measured once, in one process - five scenarios, five sessions.
#[test]
fn what_is_retryable_and_what_the_operator_is_told() {
    // The operator's `providers.toml` must not be touched: point the config home at a scratch
    // directory for this process, and take the keys this file writes out of anybody else's reach.
    let scratch = letibot_sessionlog::testing::scratch("letibot-retry-policy");
    std::fs::create_dir_all(scratch.join("letibot")).expect("the scratch config dir");
    // SAFETY: this test binary has one test, and everything below runs in sequence on this thread
    // or on threads it starts afterwards; nothing reads the environment concurrently.
    unsafe {
        std::env::set_var("XDG_CONFIG_HOME", &scratch);
        std::env::set_var("XDG_DATA_HOME", &scratch);
        std::env::remove_var("DEEPSEEK_API_KEY");
    }

    // The second door is the `[fallback]`: it answers every call, so a scenario that reaches it is a
    // scenario that moved the session, and one that does not left it alone. Bound in one `let`, since
    // the name `endpoint` is the constructor until this line takes it.
    let (endpoint, spare) = (endpoint(), endpoint());
    std::fs::write(
        scratch.join("letibot/providers.toml"),
        format!(
            "# Written by retry_policy.rs. Nothing here is the operator's file.\n\
             [deepseek]\nkey = \"sk-test\"\n\
             url = \"http://127.0.0.1:{deepseek}/v1/chat/completions\"\n\n\
             [glm]\nkey = \"sk-test\"\n\
             url = \"http://127.0.0.1:{glm}/v1/chat/completions\"\n\n\
             [fallback]\nmodels = [\"glm/glm-4.6\"]\n",
            deepseek = endpoint.port,
            glm = spare.port
        ),
    )
    .expect("the config file");

    let first = config(&scratch, "probe", 1);
    let parts = Parts::load(&first).expect("the byte vocabulary needs no model file");
    // The operator's per-project mode is not this test's business.
    *parts.mode_store.write().unwrap() = letibot_harnessd::modes::ModeStore::default();

    // ── A. A transport failure is retried, and the turn survives ─────────────────────────
    // The stub hangs up on the first call and answers on the second. This is the class a DNS
    // lookup failure lands in, and the assertion that matters is the stub's own count
    endpoint.refuse(1, Refusal::HangUp);
    let before = endpoint.seen();
    let cfg = config(&scratch, "transport", 1);
    let rec = drive(&parts, cfg, |client, rx, hub, rec| {
        client.prompt(0, PROMPT).expect("the prompt is accepted");
        watch(rx, rec, |_| answers(hub) >= 1);
    });
    assert_eq!(
        endpoint.seen() - before,
        2,
        "a call that never reached an answer was not tried again"
    );
    assert!(
        rec.failed.is_empty(),
        "the second call answered, so nothing failed: {:?}",
        rec.failed
    );

    // ── B. A 503 is retried ───────────────────────────────────────────────────────────── The
    // status a server reloading a model answers, which is the whole reason the ladder is
    // longer than one wait.
    endpoint.refuse(1, Refusal::Unavailable);
    let before = endpoint.seen();
    let cfg = config(&scratch, "unavailable", 1);
    let rec = drive(&parts, cfg, |client, rx, hub, rec| {
        client.prompt(0, PROMPT).expect("the prompt is accepted");
        watch(rx, rec, |_| answers(hub) >= 1);
    });
    assert_eq!(
        endpoint.seen() - before,
        2,
        "a 503 was not waited out: the ladder exists for this status"
    );
    assert!(rec.failed.is_empty(), "{:?}", rec.failed);

    // ── C. A 401 is not retried, and reads as itself ─────────────────────────────────────
    endpoint.refuse(100, Refusal::Unauthorized);
    let before = endpoint.seen();
    let cfg = config(&scratch, "unauthorized", 5);
    let rec = drive(&parts, cfg, |client, rx, _hub, rec| {
        client.prompt(0, PROMPT).expect("the prompt is accepted");
        watch(rx, rec, |rec| !rec.failed.is_empty());
    });
    assert_eq!(
        endpoint.seen() - before,
        1,
        "a credential the provider refused was asked for again"
    );
    let said = &rec.failed[0];
    assert!(
        said.starts_with("http 401: "),
        "the status reads as itself: {said}"
    );
    assert!(
        said.contains("a refusal is not retried (1 call, no waiting)"),
        "and the sentence says there were no attempts: {said}"
    );

    // ── D. A 429 that names money is not retried: the six-times case ─────────────────────
    // This is the case the old build would have taken six times: the status alone says *not
    // yet* and only the body says *not ever until somebody tops up*.
    endpoint.refuse(100, Refusal::NoCredit);
    let before = endpoint.seen();
    let cfg = config(&scratch, "no-credit", 5);
    let rec = drive(&parts, cfg, |client, rx, _hub, rec| {
        client.prompt(0, PROMPT).expect("the prompt is accepted");
        watch(rx, rec, |rec| !rec.failed.is_empty());
    });
    assert_eq!(
        endpoint.seen() - before,
        1,
        "a billing refusal was taken again: no retry can top up an account"
    );
    let said = &rec.failed[0];
    assert!(said.starts_with("http 429: "), "{said}");
    assert!(
        said.contains("cannot pay"),
        "the sentence says what the body said: {said}"
    );

    // ── E. The ladder runs out, and the sentence names the attempts ──────────────────────
    // One retry: two calls, about a second of waiting, and the ending says both - which is the
    // fact `FAILED - http io: …` never carried.
    endpoint.refuse(100, Refusal::Unavailable);
    let before = endpoint.seen();
    let cfg = config(&scratch, "gives-up", 1);
    let rec = drive(&parts, cfg, |client, rx, _hub, rec| {
        client.prompt(0, PROMPT).expect("the prompt is accepted");
        watch(rx, rec, |rec| !rec.failed.is_empty());
    });
    assert_eq!(
        endpoint.seen() - before,
        2,
        "the ladder did not take the round twice, so this scenario measured nothing"
    );
    let said = &rec.failed[0];
    // The one second is jittered by a fifth either way, so it reads as 0s or 1s.
    assert!(
        said.starts_with("tried 2 times over 1s, then gave up: ")
            || said.starts_with("tried 2 times over 0s, then gave up: "),
        "the ending names the attempts and the waiting: {said}"
    );
    assert!(
        said.contains("the provider said to try again"),
        "and the class, in words: {said}"
    );
    assert!(
        said.contains(UNAVAILABLE),
        "and the provider's own sentence, for the bug report: {said}"
    );

    // F. A stop during a retry's wait ends the turn at once. The interrupt lands during the second wait, and the turn ends saying a stop ended it, not that the endpoint gave up.
    endpoint.refuse(100, Refusal::Unavailable);
    let stub = endpoint.clone();
    let before = endpoint.seen();
    let cfg = config(&scratch, "stopped-in-the-wait", 5);
    let rec = drive(&parts, cfg, move |client, rx, _hub, rec| {
        client.prompt(0, PROMPT).expect("the prompt is accepted");
        // Two calls means the ladder's second wait (2s) is the one running.
        let deadline = Instant::now() + Duration::from_secs(30);
        while stub.seen() - before < 2 && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(
            stub.seen() - before,
            2,
            "the ladder never took the round twice"
        );
        let pressed = Instant::now();
        client
            .interrupt(0, "the operator stopped it")
            .expect("the interrupt is accepted");
        watch(rx, rec, |rec| !rec.failed.is_empty());
        let took = pressed.elapsed();
        assert!(
            took < Duration::from_secs(60),
            "the turn never came back after the interrupt: {took:?}"
        );
    });
    let said = &rec.failed[0];
    assert!(
        said.contains("stopped") && said.contains("the operator stopped it"),
        "the ending says the stop ended it, and whose words they were: {said}"
    );
    assert!(
        !said.contains("gave up"),
        "the ladder was not exhausted, so it must not claim to have given up: {said}"
    );

    // ── G. An instance that is draining is an outage, and `[fallback]` is where the turn goes ──
    // The measured shape (R479): **HTTP 200** with `data: {"error":{…}}` naming a drain. The
    // provider turns that chunk into a refusal wearing the response's status, and a 200 is no
    // verdict on the prompt, so the turn retries, moves to the name in `[fallback]`, and the head
    // is told - where before it ended in ONE call reading `a refusal is not retried`, over a
    // server whose own sentence asked to be asked again somewhere else.
    endpoint.refuse(100, Refusal::Draining);
    let before = endpoint.seen();
    let spare_before = spare.seen();
    let mut cfg = config(&scratch, "draining-moves", 1);
    cfg.fallback = vec!["glm/glm-4.6".to_string()];
    let rec = drive(&parts, cfg, |client, rx, hub, rec| {
        client.prompt(0, PROMPT).expect("the prompt is accepted");
        // The daemon's own continuation turn is what answers here, so the wait is for the answer
        // AND for the failure that earned it - one frame each, in that order.
        watch(rx, rec, |r| answers(hub) >= 1 && !r.failed.is_empty());
    });
    // The ladder ran on the drain (one retry at `retries = 1`), then handed the turn over.
    assert_eq!(
        endpoint.seen() - before,
        2,
        "a drain was not retried on the ladder before the session moved: {:?}",
        rec.said
    );
    assert_eq!(
        spare.seen() - spare_before,
        1,
        "the turn never reached the `[fallback]` model: {:?}",
        rec.said
    );
    let moved = rec
        .fell_back()
        .unwrap_or_else(|| {
            panic!(
                "the door was draining and nothing said the session moved: {:?}",
                rec.said
            )
        })
        .clone();
    assert!(
        moved.contains("glm/glm-4.6") && moved.contains("[fallback]"),
        "the row names where it went and where that came from: {moved}"
    );
    assert!(
        moved.contains(DRAINING),
        "and carries the server's own sentence, which is the whole diagnosis: {moved}"
    );
    let said = &rec.failed[0];
    assert!(
        !said.contains("a refusal is not retried"),
        "a turn the server asked to re-send must not be reported as a refusal: {said}"
    );
    assert!(
        said.contains("the server is draining"),
        "the ending names the outage: {said}"
    );

    // ── H. The same drain with nothing to move to: retried, and the turn goes on ─────────────
    // The other half of the ruling. A session with no `[fallback]` gets the ladder and no switch,
    // and the instance that is NOT going away answers the second call.
    endpoint.refuse(1, Refusal::Draining);
    let before = endpoint.seen();
    let spare_before = spare.seen();
    let cfg = config(&scratch, "draining-recovered", 1);
    let rec = drive(&parts, cfg, |client, rx, hub, rec| {
        client.prompt(0, PROMPT).expect("the prompt is accepted");
        watch(rx, rec, |_| answers(hub) >= 1);
    });
    assert_eq!(
        endpoint.seen() - before,
        2,
        "a drain that stopped draining was not asked again: {:?}",
        rec.said
    );
    assert!(
        rec.failed.is_empty(),
        "the second call answered, so nothing failed: {:?}",
        rec.failed
    );
    assert!(
        rec.fell_back().is_none(),
        "and a session with no `[fallback]` says no move: {:?}",
        rec.said
    );
    assert_eq!(
        spare.seen() - spare_before,
        0,
        "a turn that answered on its own door went somewhere else anyway"
    );

    // ── I. A drain that never ends, with no `[fallback]`: the sentence says draining ────────
    // Not a refusal, and nowhere to move: the ladder runs out and says what it was waiting for.
    // This is the row that used to read `http 200 … — the provider refused it, and a refusal is
    // not retried (1 call, no waiting)` - one call, and a diagnosis pointing at the prompt.
    endpoint.refuse(100, Refusal::Draining);
    let before = endpoint.seen();
    let cfg = config(&scratch, "draining-gives-up", 1);
    let rec = drive(&parts, cfg, |client, rx, _hub, rec| {
        client.prompt(0, PROMPT).expect("the prompt is accepted");
        watch(rx, rec, |r| !r.failed.is_empty());
    });
    assert_eq!(
        endpoint.seen() - before,
        2,
        "a drain ended the turn on the first call: {:?}",
        rec.said
    );
    let said = &rec.failed[0];
    assert!(
        said.contains("the server is draining"),
        "the ending names the outage: {said}"
    );
    assert!(
        said.contains(DRAINING),
        "and the provider's own words, for the bug report: {said}"
    );
    assert!(
        !said.contains("a refusal is not retried"),
        "and no longer claims a refusal ended it: {said}"
    );
    // The outage's own row, which is what a head shows while it is happening and after.
    let row = rec
        .said
        .iter()
        .find(|s| s.starts_with("model_endpoint_retry:"))
        .unwrap_or_else(|| panic!("the outage left no row: {:?}", rec.said));
    assert!(
        row.contains(DRAINING),
        "and the row carries the server's sentence: {row}"
    );
}
