//! A door that opened its stream, sent a few tokens and then stopped sending: the stall is SAID
//! while it is happening, and the round ENDS rather than waiting out the stream's whole budget.
//!
//! Watching stopped at the first delta, and the instrument meant to cover what followed was ureq's
//! `timeout_recv_body` — the body's whole budget, arriving as `io::ErrorKind::Other`, which is no
//! trouble to a ladder that reads a timeout off the kind.
//!
//! One test, one scenario: `XDG_CONFIG_HOME` is process-global.

use std::io::Write;
use std::net::TcpListener;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, channel};
use std::time::{Duration, Instant};

use letibot_harnessd::config::{Config, ProviderConfig, Seat};
use letibot_harnessd::{Daemon, Dialect, Parts, Sessions};
use letibot_sessionlog::SessionEvent;
use letibot_sessionlog::client::{HeadClient, Inbound, pump};
use letibot_sessionlog::protocol::{Caps, ServerFrame};
use letibot_sessionlog::registry::Registry;

mod support;

use support::stub::{answer_probe, is_probe, read_request};

/// The question the session asks.
const PROMPT: &str = "say hello";

/// The door's silence on an OPEN stream: 2 s, its own key. The wait for a first byte stays at its
/// default, so a round that ends at 2 s is bounded by the gap and one that ends at the stream's
/// whole budget (`answer_seconds`) is the bug this file reports.
const SILENCE_SECS: u64 = 2;

/// What the door sends before it stops: two chunks of a longer answer, and no `[DONE]`.
const HEAD: &str = "data: {\"choices\":[{\"delta\":{\"content\":\"Hel\"}}]}\n\n\
     data: {\"choices\":[{\"delta\":{\"content\":\"lo\"}}]}\n\n";

/// The rest of the answer, never sent. Counted only, so `Content-Length` promises more than goes
/// out: a door that stopped, not one that finished.
const REST: &str = "data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n\
     data: [DONE]\n\n";

/// A loopback model whose rounds open a stream and then go quiet, holding the socket open.
#[derive(Clone)]
struct Fake {
    port: u16,
    seen: Arc<AtomicU64>,
}

impl Fake {
    fn serve() -> Fake {
        let listener = TcpListener::bind("127.0.0.1:0").expect("an ephemeral port");
        let port = listener.local_addr().unwrap().port();
        let seen: Arc<AtomicU64> = Default::default();
        let requests = seen.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut s) = stream else { continue };
                let (line, body) = read_request(s.try_clone().expect("clone the socket"));
                if is_probe(&line, &body) {
                    let _ = answer_probe(s);
                    continue;
                }
                requests.fetch_add(1, Ordering::SeqCst);
                // One thread per connection: a held socket must not block the accept loop, or the
                // retry this test asserts never reaches the door.
                std::thread::spawn(move || {
                    let _ = write!(
                        s,
                        "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: \
                         {}\r\n\r\n{HEAD}",
                        HEAD.len() + REST.len()
                    );
                    let _ = s.flush();
                    // Far longer than any deadline this file sets: the DEADLINE ends the round.
                    std::thread::sleep(Duration::from_secs(120));
                });
            }
        });
        Fake { port, seen }
    }

    fn url(&self) -> String {
        format!("http://127.0.0.1:{}/v1/chat/completions", self.port)
    }

    fn requests(&self) -> u64 {
        self.seen.load(Ordering::SeqCst)
    }
}

/// What one head saw, folded to the facts this file asserts on.
#[derive(Default, Clone)]
struct Rec {
    /// Every `ProviderTrouble`, in the order they arrived, as `kind: detail`.
    troubles: Vec<(String, String)>,
    /// `TurnFailed.error`, in order: the turn's ending, in the daemon's own words.
    failed: Vec<String>,
    /// How long the turn ran, once it ended.
    took: Option<Duration>,
}

fn fold(rec: &mut Rec, inb: Inbound) {
    match Inbound::frame(inb) {
        ServerFrame::Event(env) => match &env.event {
            SessionEvent::ProviderTrouble { kind, detail, .. } => {
                rec.troubles.push((kind.clone(), detail.clone()))
            }
            SessionEvent::TurnFailed { error, .. } => rec.failed.push(error.clone()),
            _ => {}
        },
        ServerFrame::Rejected { reason, .. } => {
            panic!("the daemon refused a frame this test depends on: {reason}")
        }
        _ => {}
    }
}

/// Pump until the turn ends, folding every frame in, and say how long it took. Generous on
/// purpose: a regression should read as the fact it is missing, not as a hung test — but the
/// bound is asserted too, and it is the whole point.
fn watch(rx: &Receiver<Inbound>, rec: &mut Rec) {
    let started = Instant::now();
    let deadline = started + Duration::from_secs(120);
    while Instant::now() < deadline && rec.failed.is_empty() {
        match rx.recv_timeout(Duration::from_millis(100)) {
            Ok(inb) => fold(rec, inb),
            Err(RecvTimeoutError::Timeout) => {}
            Err(e) => panic!("the head's pump died: {e}"),
        }
    }
    rec.took = Some(started.elapsed());
    assert!(
        !rec.failed.is_empty(),
        "the turn never came back within the deadline: {:?}",
        rec.troubles
    );
}

/// A provider session with the door's silence on an open stream given [`SILENCE_SECS`], its
/// stream's whole budget given a minute, and the silence notice given a second, so the stall is
/// read while the round is still waiting.
fn config(scratch: &std::path::Path, tag: &str) -> Config {
    let ws = scratch.join(format!("ws-{tag}"));
    std::fs::create_dir_all(&ws).expect("the workspace");
    let mut cfg = Config::for_this_box(&ws);
    cfg.dialect = Dialect::Qwen;
    cfg.seat = Seat::Leticode;
    cfg.unconfined = true;
    cfg.allow_bash = false;
    cfg.vocab_gguf = None;
    cfg.provider = Some(ProviderConfig {
        name: "deepseek".into(),
        model: Some("deepseek-chat".into()),
        api_key: None,
        thinking: false,
    });
    cfg.web_search = None;
    cfg.permission = Vec::new();
    // One retry: the ladder is what a mid-stream stall is asked of, and two sends prove it went.
    cfg.http_retries = 1;
    cfg.endpoint_waits = vec![Duration::from_millis(200)];
    cfg.context_window = Some(32_768);
    cfg.provider_timeout = None;
    cfg.leticode =
        letibot_harnessd::leticode_config::LeticodeConfig::load(&scratch.join("leticode.toml"))
            .expect("the scratch leticode.toml parses");
    cfg.store = Some(scratch.join(format!("{tag}.db")));
    cfg.socket = scratch.join(format!("{tag}.sock"));
    cfg.session_id = format!("mid-stream-stall-{tag}");
    cfg
}

/// One session, one daemon, one head, with `body` on a thread of its own. Closing the registry ends
/// `daemon.run`, and it is closed even when `body` panics.
fn drive<F>(parts: &Parts, cfg: Config, body: F) -> Rec
where
    F: FnOnce(&mut HeadClient, &Receiver<Inbound>) -> Rec + Send + 'static,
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
        "mid-stream-stall-test",
        Caps::default(),
    )
    .expect("a head attaches");
    let (tx, rx) = channel();
    std::thread::spawn(move || pump(reader, tx));
    let mut sessions =
        Sessions::open_first(parts, cfg.clone(), registry.clone()).expect("the session opens");

    let driver = {
        let registry = registry.clone();
        std::thread::spawn(move || {
            let mut client = client;
            let ran =
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| body(&mut client, &rx)));
            registry.close();
            match ran {
                Ok(rec) => rec,
                Err(why) => std::panic::resume_unwind(why),
            }
        })
    };

    daemon.run(&mut sessions, |_, _| {});
    let rec = driver.join().expect("the driver thread");
    daemon.shutdown();
    rec
}

#[test]
fn a_door_that_goes_quiet_mid_stream_is_said_as_a_stall_and_the_round_ends() {
    let scratch = letibot_sessionlog::testing::scratch("letibot-mid-stream-stall");
    std::fs::create_dir_all(scratch.join("letibot")).expect("the scratch config dir");
    // SAFETY: this binary has one test, and everything below runs in sequence on this thread or on
    // threads it starts afterwards; nothing reads the environment concurrently with these calls.
    unsafe {
        std::env::set_var("XDG_CONFIG_HOME", &scratch);
        std::env::set_var("XDG_DATA_HOME", &scratch);
        std::env::remove_var("DEEPSEEK_API_KEY");
    }

    let fake = Fake::serve();
    std::fs::write(
        scratch.join("letibot/providers.toml"),
        format!(
            "# Written by mid_stream_stall.rs. Nothing here is the operator's file.\n\
             [deepseek]\nkey = \"sk-test\"\nurl = \"{url}\"\n",
            url = fake.url()
        ),
    )
    .expect("providers.toml");
    std::fs::write(
        scratch.join("leticode.toml"),
        format!(
            "# Written by mid_stream_stall.rs. The silence on an OPEN stream is the subject.\n\
             [provider.deepseek]\nstream_silence_seconds = {SILENCE_SECS}\n\
             answer_seconds = 60\nslow_notice_seconds = 1\n"
        ),
    )
    .expect("leticode.toml");

    let probe = config(&scratch, "stall");
    let parts = Parts::load(&probe).expect("a provider session opens on the byte vocabulary");
    let before = fake.requests();
    let rec = drive(&parts, config(&scratch, "quiet"), |client, rx| {
        client.prompt(0, PROMPT).expect("the prompt is accepted");
        let mut rec = Rec::default();
        watch(rx, &mut rec);
        rec
    });
    let sent = fake.requests() - before;
    let took = rec.took.expect("the turn ended");

    // 1. The stall is REPORTED while the round is still open, as the trouble kind an automation
    // branches on. This is what a seat's `wait --until attention` rides on.
    let stalls: Vec<&String> = rec
        .troubles
        .iter()
        .filter(|(kind, _)| kind == "stall")
        .map(|(_, detail)| detail)
        .collect();
    assert!(
        !stalls.is_empty(),
        "a round that went quiet after its first token published no stall: {:?}",
        rec.troubles
    );
    assert!(
        stalls[0].contains("127.0.0.1:") && stalls[0].contains(&format!("{}", fake.port)),
        "the stall names the door that stopped sending: {}",
        stalls[0]
    );
    // The round produced SOMETHING, so the sentence is not the one for a door that never started.
    assert!(
        !stalls[0].contains("has produced nothing"),
        "the mid-stream notice must not claim the round produced nothing: {}",
        stalls[0]
    );

    // 2. The round ENDS. Six attempts of the whole answer budget is the hour this file reports;
    // two sends of two seconds each is the bound. `answer_seconds` is 60, so anything near it is
    // the body budget doing the work and not the silence deadline.
    assert!(
        took < Duration::from_secs(30),
        "the turn took {took:?}: a door silent mid-stream was waited out past its silence \
         deadline (stream_silence_seconds = {SILENCE_SECS}, answer_seconds = 60)"
    );
    assert!(
        sent >= 2,
        "a mid-stream timeout is a transport failure, so the ladder takes the round again: the \
         door was sent to {sent} time(s)\ntroubles: {:?}",
        rec.troubles
    );

    // 3. The turn's ending names what stopped: the stream, not the door's first byte.
    let said = rec.failed.first().expect("the turn ended in a failure");
    assert!(
        said.contains("mid-stream"),
        "the ending says the stream went quiet, and where: {said}"
    );
    // And the trouble a spent ladder publishes is a `timeout`, which is what the seat's wait exits
    // 40 on. A `stall` alone is ridden out by design — a slow round may still answer.
    assert!(
        rec.troubles.iter().any(|(kind, _)| kind == "timeout"),
        "a spent ladder on a silent stream publishes the timeout it is: {:?}",
        rec.troubles
    );
}
