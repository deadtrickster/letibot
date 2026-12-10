//! R509: a provider that says the account cannot pay is not a rate limit, and the session does not
//! spend a second call on it.
//!
//! Two loopback stubs: the pay-as-you-go door answers `429` with Zhipu's own sentence and the code
//! that is the diagnosis, and the coding plan answers. A session on the first moves to the SAME
//! model on the second, inside its own turn, and says so; a session that opens afterwards - the same
//! daemon, so the door is still marked - is not sent a request at all.
//!
//! A real daemon, a real head, and the byte vocabulary, so nothing here needs a GGUF or a model file.

use std::io::Write;
use std::net::TcpListener;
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

/// The answer the live stub streams. A marker, so the row can be found.
const ANSWER: &str = "the-plan-can-pay";

/// The prompt. Nothing tool-shaped in it: where a round is sent is this file's subject.
const PROMPT: &str = "say hello";

/// The refusal the operator met, verbatim in shape: the vendor's message and, in the parenthesis the
/// code table reads, the business code. `1113` is *balance exhausted / no resource package*.
const NO_BALANCE: &str = "余额不足或无可用资源包,请充值 (1113)";

// ---------------------------------------------------------------------------
// The stubs
// ---------------------------------------------------------------------------

/// One loopback model: the door that cannot pay answers `429` and the GLM code, the other answers.
/// `seen` is the evidence - how many requests it was sent, probes excluded.
#[derive(Clone)]
struct Stub {
    port: u16,
    seen: Arc<AtomicUsize>,
}

impl Stub {
    fn count(&self) -> usize {
        self.seen.load(Ordering::SeqCst)
    }
}

fn stub(refused: bool) -> Stub {
    let listener = TcpListener::bind("127.0.0.1:0").expect("an ephemeral port");
    let port = listener.local_addr().unwrap().port();
    let seen: Arc<AtomicUsize> = Arc::new(AtomicUsize::new(0));
    let counter = seen.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut conn) = stream else { continue };
            let (line, body) = read_request(conn.try_clone().expect("clone the socket"));
            // The daemon's probe of the door is no round: answered, never counted, never a refusal.
            if is_probe(&line, &body) {
                let _ = answer_probe(conn);
                continue;
            }
            counter.fetch_add(1, Ordering::SeqCst);
            if refused {
                let body = format!("{{\"error\":{{\"message\":\"{NO_BALANCE}\"}}}}");
                let _ = write!(
                    conn,
                    "HTTP/1.1 429 Too Many Requests\r\nContent-Type: application/json\r\n\
                     Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = conn.flush();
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
    Stub { port, seen }
}

// ---------------------------------------------------------------------------
// What one head was told
// ---------------------------------------------------------------------------

#[derive(Default)]
struct Rec {
    /// Every `turn_failed` sentence, in order - what the operator read under `FAILED - `.
    failed: Vec<String>,
    /// Every warning as `code: detail`, which is how a head draws the row.
    said: Vec<String>,
}

impl Rec {
    /// Every `model_fallback` row, in order: ONE per move, and the only row a move is worth.
    fn moves(&self) -> Vec<&String> {
        self.said
            .iter()
            .filter(|s| s.starts_with("model_fallback:"))
            .collect()
    }
}

fn fold(rec: &mut Rec, inb: Inbound) {
    if let ServerFrame::Event(env) = Inbound::frame(inb) {
        match &env.event {
            letibot_sessionlog::event::SessionEvent::TurnFailed { error, .. } => {
                rec.failed.push(error.clone());
            }
            letibot_sessionlog::event::SessionEvent::Warning { code, detail, .. } => {
                rec.said.push(format!("{code}: {detail}"));
            }
            _ => {}
        }
    }
}

/// How many of the live stub's answers are rows yet - read off the daemon's own snapshot rather
/// than off an event tally, so this is the turn having ENDED and not a frame having arrived.
fn answers(hub: &letibot_sessionlog::hub::Hub) -> usize {
    hub.snapshot()
        .items
        .iter()
        .filter_map(|i| i.item.as_ref())
        .filter(|i| matches!(i, TranscriptItem::Assistant { text, .. } if text.contains(ANSWER)))
        .count()
}

/// Pump until the live stub's answer is a ROW: the turn that moved (or the one that never needed to)
/// has ended, which is what the assertions after it are about.
fn until_answered(rx: &Receiver<Inbound>, rec: &mut Rec, hub: &letibot_sessionlog::hub::Hub) {
    let deadline = Instant::now() + Duration::from_secs(60);
    while Instant::now() < deadline && answers(hub) == 0 {
        match rx.recv_timeout(Duration::from_millis(100)) {
            Ok(inb) => fold(rec, inb),
            Err(RecvTimeoutError::Timeout) => {}
            Err(e) => panic!("the head's pump died: {e}"),
        }
    }
    assert!(
        answers(hub) > 0,
        "no answer became a row: moves {:?}, failures {:?}",
        rec.moves(),
        rec.failed
    );
}

/// A config for one session of this file: the byte vocabulary, and the door it names.
fn config(scratch: &std::path::Path, tag: &str, door: &str) -> Config {
    let ws = scratch.join(format!("ws-{tag}"));
    std::fs::create_dir_all(&ws).expect("the workspace");
    let mut cfg = Config::for_this_box(&ws);
    cfg.endpoint_waits = Vec::new();
    cfg.web_search = None;
    cfg.permission = Vec::new();
    cfg.dialect = Dialect::Qwen;
    // The byte vocabulary: a session whose turns go to a provider needs no GGUF.
    cfg.vocab_gguf = None;
    cfg.session_id = format!("billing-{tag}");
    cfg.socket = scratch.join(format!("{tag}.sock"));
    cfg.store = Some(scratch.join(format!("{tag}.db")));
    cfg.provider = Some(ProviderConfig {
        name: door.to_string(),
        model: Some("glm-5.4".to_string()),
        api_key: None,
        thinking: false,
    });
    cfg.context_window = None;
    // The ladder is this file's subject only as a count: a money refusal is not retried at all, and
    // if it were, the rungs would be five calls to the same empty wallet.
    cfg.http_retries = 2;
    // No `[fallback]` anywhere in this file: what moves the session is the sibling DOOR, and a list
    // of other models would hide that behind the operator's own configuration.
    cfg.fallback = Vec::new();
    cfg
}

/// One session, one daemon, one head - `model_outage.rs`'s arrangement: the driver on a thread of
/// its own and the worker loop on this one.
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
        // A SEAT's head, not a person's: `waiting::a_persons_head` counts `tui` and `acp`, and a
        // program's line is the one a door known to be out of money refuses without sending. That is
        // also the shape of the operator's own report - four `task` spawns from a bridged seat.
        "remote",
        "billing-refusal-test",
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
            // `daemon.run` blocked on a bell nobody rings, and a regression would read as a hung test.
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

/// The whole of the rule, measured once, in one process: the first turn moves and says why, and the
/// second - on the same daemon, after the mark - is not sent a request at all.
#[test]
fn a_balance_refusal_moves_the_same_model_to_a_door_that_can_pay_and_is_not_asked_again() {
    // The operator's `providers.toml` must not be touched.
    let scratch = letibot_sessionlog::testing::scratch("letibot-billing-refusal");
    std::fs::create_dir_all(scratch.join("letibot")).expect("the scratch config dir");
    // SAFETY: this test binary has one test, and everything below runs in sequence on this thread
    // or on threads it starts afterwards; nothing reads the environment concurrently.
    unsafe {
        std::env::set_var("XDG_CONFIG_HOME", &scratch);
        std::env::set_var("XDG_DATA_HOME", &scratch);
        std::env::remove_var("GLM_API_KEY");
        std::env::remove_var("ZHIPU_API_KEY");
        std::env::remove_var("ZAI_API_KEY");
    }
    // A daemon starts knowing nothing about any account.
    letibot_harnessd::harness::forget_daemon_wide_limits();

    let spent = stub(true);
    let live = stub(false);
    // Two doors of one vendor, on two hosts: `glm` is the pay-as-you-go key and `glm-coding` the
    // coding plan, and `Preset::account` is the host, so these are two wallets.
    std::fs::write(
        scratch.join("letibot/providers.toml"),
        format!(
            "# Written by billing_refusal.rs. Nothing here is the operator's file.\n\
             [glm]\nkey = \"sk-test\"\nurl = \"http://127.0.0.1:{}/v1/chat/completions\"\n\n\
             [glm-coding]\nkey = \"sk-test\"\nurl = \"http://127.0.0.1:{}/v1/chat/completions\"\n",
            spent.port, live.port
        ),
    )
    .expect("the config file");

    let first = config(&scratch, "probe", "glm");
    // `metrics.db` is where a retry is answerable at all, so the writer the CLI would start is here.
    letibot_harnessd::instruments::start_writer(&first);
    let parts = Parts::load(&first).expect("the byte vocabulary needs no model file");
    *parts.mode_store.write().unwrap() = letibot_harnessd::modes::ModeStore::default();

    // ── A. The refusal is met ONCE, and the session moves to the same model on the other door ──
    let met = spent.count();
    let answered = live.count();
    let cfg = config(&scratch, "moves", "glm");
    let rec = drive(&parts, cfg, |client, rx, hub, rec| {
        client.prompt(0, PROMPT).expect("the prompt is accepted");
        until_answered(rx, rec, hub);
    });
    assert_eq!(
        spent.count() - met,
        1,
        "a balance is not retried: the ladder sent the prompt to the empty wallet ONCE"
    );
    assert!(
        live.count() > answered,
        "the session never reached the door that can pay: {:?}",
        rec.moves()
    );
    assert!(
        rec.failed.len() == 1,
        "the refused turn is the one a continuation replaces - the tree's own shape for a \
         `[fallback]` move, which this reuses: {:?}",
        rec.failed
    );
    let moves = rec.moves();
    assert_eq!(moves.len(), 1, "one move is one row: {moves:?}");
    let row = moves[0];
    assert!(
        row.contains("glm-coding/glm-5.4"),
        "the move is to the SAME model on the other door: {row}"
    );
    assert!(
        row.contains("balance exhausted / no resource package - top up"),
        "and the vendor's message reaches the reader in English: {row}"
    );
    assert!(
        row.contains("1113"),
        "with the code that is the whole diagnosis: {row}"
    );

    // ── B. A second session on the door the daemon has been told about: no call at all ──
    let met = spent.count();
    let answered = live.count();
    let cfg = config(&scratch, "spent", "glm");
    let rec = drive(&parts, cfg, |client, rx, hub, rec| {
        client.prompt(0, PROMPT).expect("the prompt is accepted");
        until_answered(rx, rec, hub);
    });
    assert_eq!(
        spent.count(),
        met,
        "the door is marked for the daemon's life, so this turn is not sent to it at all - this is \
         the defect the row was filed for, and the count is the whole of the proof"
    );
    assert!(live.count() > answered, "the work still went on");
    assert!(
        rec.failed.is_empty(),
        "the round was not sent to the marked door and was asked again in THIS turn, so nothing \
         failed: {:?}",
        rec.failed
    );
    let moves = rec.moves();
    assert_eq!(moves.len(), 1, "one move is one row: {moves:?}");
    let row = moves[0];
    assert!(
        row.contains("not sent to it at all"),
        "the row says the round was never sent, so nobody goes looking for a call: {row}"
    );
    assert!(
        row.contains("glm-coding/glm-5.4") && row.contains("glm"),
        "and where it went instead: {row}"
    );
    assert!(
        row.contains("balance exhausted / no resource package - top up"),
        "with the vendor's message in English: {row}"
    );
}
