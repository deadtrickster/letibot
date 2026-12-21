//! R451: a door that never sends a first byte is retried a bounded number of times, each retry
//! said once, with a deadline that WIDENS — and then the turn ends naming `first_byte_seconds`
//! instead of sending the same doomed prompt forever.
//!
//! Measured on the arangodb session (212k context, `darwin/darwin-180b`, `first_byte_seconds` 60):
//! a first-byte timeout is `io::ErrorKind::TimedOut`, which the retry ladder classifies as a
//! transport failure and retries, and every long `endpoint_waits` rung after a spent ladder builds
//! a FRESH ladder — so one prompt went out 48 times over nearly an hour, each send landing inside
//! the same 60 s of silence and each one discarding the server's half-done prefill (a cold prefill
//! of that prompt takes ~93 s).
//!
//! One test, two scenarios in sequence: `XDG_CONFIG_HOME` is process-global.

use std::io::Write;
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use letibot_harnessd::config::{Config, ProviderConfig, Seat};
use letibot_harnessd::{Daemon, Dialect, Parts, Sessions};
use letibot_sessionlog::SessionEvent;
use letibot_sessionlog::client::{HeadClient, Inbound, pump};
use letibot_sessionlog::protocol::{Caps, ServerFrame};
use letibot_sessionlog::registry::Registry;

mod support;

use support::stub::{answer_probe, is_probe, read_request};
use support::wait::wait_until;

/// The question both scenarios ask.
const PROMPT: &str = "say hello";

/// The door's first byte is given this much in the config file both scenarios load, so the retry's
/// widening is readable in the sentences: 1 s, then 2 s, then 4 s.
const FIRST_BYTE_SECS: u64 = 1;

/// What the scripted provider does with one request.
#[derive(Clone, Copy)]
enum Act {
    /// Read the request, then say nothing for far longer than the daemon's first-byte deadline.
    Silent,
    /// Say nothing for `secs`, then answer: a server that was working through the prompt.
    Late(Duration),
    /// One plain answer, at once.
    Answer,
}

/// A loopback model with a script: the nth request takes the nth act, and an empty script answers.
#[derive(Clone)]
struct Fake {
    port: u16,
    script: Arc<Mutex<Vec<Act>>>,
    seen: Arc<AtomicU64>,
}

impl Fake {
    fn serve() -> Fake {
        let listener = TcpListener::bind("127.0.0.1:0").expect("an ephemeral port");
        let port = listener.local_addr().unwrap().port();
        let script: Arc<Mutex<Vec<Act>>> = Default::default();
        let seen: Arc<AtomicU64> = Default::default();
        let acts = script.clone();
        let requests = seen.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut s) = stream else { continue };
                let (line, body) = read_request(s.try_clone().expect("clone the socket"));
                // The daemon's probe of the door is no round: answered, never a slot of the script.
                if is_probe(&line, &body) {
                    let _ = answer_probe(s);
                    continue;
                }
                requests.fetch_add(1, Ordering::SeqCst);
                let act = {
                    let mut g = acts.lock().unwrap_or_else(|e| e.into_inner());
                    if g.is_empty() {
                        Act::Answer
                    } else {
                        g.remove(0)
                    }
                };
                // One thread per connection, taken in arrival order: a silent request that held the
                // accept loop would make the request AFTER it time out too, and the fixture would
                // be measuring itself instead of the daemon.
                std::thread::spawn(move || match act {
                    // Far longer than any deadline this file sets, so the DEADLINE ends the round
                    // and not the socket closing under it.
                    Act::Silent => std::thread::sleep(Duration::from_secs(30)),
                    Act::Late(secs) => {
                        std::thread::sleep(secs);
                        answer(&mut s);
                    }
                    Act::Answer => answer(&mut s),
                });
            }
        });
        Fake { port, script, seen }
    }

    fn url(&self) -> String {
        format!("http://127.0.0.1:{}/v1/chat/completions", self.port)
    }

    /// The next `acts` this provider takes, in order. A queue, not a repeat.
    fn script(&self, acts: &[Act]) {
        let mut g = self.script.lock().unwrap_or_else(|e| e.into_inner());
        g.clear();
        g.extend_from_slice(acts);
    }

    fn requests(&self) -> u64 {
        self.seen.load(Ordering::SeqCst)
    }
}

/// One plain answer, in the provider's own frame shape.
fn answer(s: &mut TcpStream) {
    let body = "data: {\"choices\":[{\"delta\":{\"content\":\"hello\"}}]}\n\n\
                data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n\
                data: [DONE]\n\n";
    let _ = write!(
        s,
        "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\n\
         Connection: close\r\n\r\n{body}",
        body.len()
    );
    let _ = s.flush();
}

/// What one head saw, folded to the facts this file asserts on.
#[derive(Default, Clone)]
struct Rec {
    /// `TurnFailed.error`, in order: the turn's ending, in the daemon's own words.
    failed: Vec<String>,
    /// A turn that ended in anything: the end of one scenario's wait.
    ended: usize,
    /// Every warning the daemon raised, as `code: detail`.
    said: Vec<String>,
    /// Every `FirstByte`, in order: the row a head draws while the door says nothing (R514).
    waits: Vec<Wait>,
}

/// One `FirstByte` as the row reads it: which send of the ladder, the silence it is given, and
/// whether the door had ever been sent this session's prompt.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Wait {
    model: String,
    host: String,
    cold: bool,
    attempt: u32,
    of: u32,
    deadline_ms: Option<u64>,
}

fn fold(rec: &mut Rec, inb: Inbound) {
    match Inbound::frame(inb) {
        ServerFrame::Event(env) => match &env.event {
            SessionEvent::TurnFailed { error, .. } => {
                rec.failed.push(error.clone());
                rec.ended += 1;
            }
            SessionEvent::FirstByte {
                model,
                host,
                cold,
                attempt,
                of,
                deadline_ms,
                ..
            } => rec.waits.push(Wait {
                model: model.clone(),
                host: host.clone(),
                cold: *cold,
                attempt: *attempt,
                of: *of,
                deadline_ms: *deadline_ms,
            }),
            SessionEvent::TurnFinished { .. } => rec.ended += 1,
            SessionEvent::Warning { code, detail, .. } => {
                rec.said.push(format!("{code}: {detail}"))
            }
            _ => {}
        },
        ServerFrame::Rejected { reason, .. } => {
            panic!("the daemon refused a frame this test depends on: {reason}")
        }
        _ => {}
    }
}

/// Pump until `done`, folding every frame in. Generous: a regression should read as its missing
/// fact, not as a hung test.
fn watch(rx: &Receiver<Inbound>, rec: &mut Rec, done: impl Fn(&Rec) -> bool) {
    let deadline = Instant::now() + Duration::from_secs(120);
    while Instant::now() < deadline && !done(rec) {
        match rx.recv_timeout(Duration::from_millis(100)) {
            Ok(inb) => fold(rec, inb),
            Err(RecvTimeoutError::Timeout) => {}
            Err(e) => panic!("the head's pump died: {e}"),
        }
    }
    assert!(done(rec), "the turn never came back within the deadline");
}

/// A provider session on the byte vocabulary, with the first byte given [`FIRST_BYTE_SECS`] and the
/// answer given room, so a widened deadline has somewhere to go.
///
/// `http_retries` is NOT zero — with the ladder off a daemon retries nothing at all, and the bound
/// follows it (see `FIRST_BYTE_ATTEMPTS`). `endpoint_waits` has one rung: that rung is the loop
/// this file is about, since each wait builds a fresh ladder.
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
    cfg.http_retries = 1;
    cfg.endpoint_waits = vec![Duration::from_millis(200)];
    cfg.context_window = Some(32_768);
    // NOT `provider_timeout`: that sets the answer budget and cuts the first byte to it, and then a
    // widened first-byte deadline has nowhere to widen to. The file is the only way to give the two
    // numbers apart, which is exactly the knob the turn's ending names.
    cfg.provider_timeout = None;
    cfg.leticode =
        letibot_harnessd::leticode_config::LeticodeConfig::load(&scratch.join("leticode.toml"))
            .expect("the scratch leticode.toml parses");
    cfg.store = Some(scratch.join(format!("{tag}.db")));
    cfg.socket = scratch.join(format!("{tag}.sock"));
    cfg.session_id = format!("first-byte-retry-{tag}");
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
        "first-byte-retry-test",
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
fn a_door_that_never_sends_a_first_byte_is_bounded_widened_and_then_said() {
    let scratch = letibot_sessionlog::testing::scratch("letibot-first-byte-retry");
    std::fs::create_dir_all(scratch.join("letibot")).expect("the scratch config dir");
    // SAFETY: this binary has one test, and everything below runs in sequence on this thread or on
    // threads it starts afterwards; nothing reads the environment concurrently with these calls.
    unsafe {
        std::env::set_var("XDG_CONFIG_HOME", &scratch);
        std::env::set_var("XDG_DATA_HOME", &scratch);
        std::env::remove_var("DEEPSEEK_API_KEY");
    }

    let fake = Fake::serve();
    // The `[fallback]` door, which always answers. Scenario 3 asks whether a bounded first-byte run
    // reaches it; scenarios 1 and 2 never name a fallback, so they never see this one.
    let spare = Fake::serve();
    // R542: a port nothing listens on. Binding and dropping the listener is the only way to be
    // sure a port is closed on this box and stays closed for the length of the test.
    let dead = {
        let l = TcpListener::bind("127.0.0.1:0").expect("an ephemeral port");
        l.local_addr().unwrap().port()
    };
    std::fs::write(
        scratch.join("letibot/providers.toml"),
        format!(
            "# Written by first_byte_retry.rs. Nothing here is the operator's file.\n\
             [deepseek]\nkey = \"sk-test\"\nurl = \"{url}\"\n\n\
             [glm]\nkey = \"sk-test\"\nurl = \"{spare}\"\n\n\
             [grok]\nkey = \"sk-test\"\nurl = \"http://127.0.0.1:{dead}/v1/chat/completions\"\n\n\
             [fallback]\nmodels = [\"glm/glm-4.6\"]\n",
            url = fake.url(),
            spare = spare.url()
        ),
    )
    .expect("providers.toml");
    std::fs::write(
        scratch.join("leticode.toml"),
        format!(
            "# Written by first_byte_retry.rs. The first byte's deadline is the subject.\n\
             [provider.deepseek]\nfirst_byte_seconds = {FIRST_BYTE_SECS}\n\
             answer_seconds = 30\nslow_notice_seconds = 60\n"
        ),
    )
    .expect("leticode.toml");

    let probe = config(&scratch, "probe");
    let parts = Parts::load(&probe).expect("a provider session opens on the byte vocabulary");

    // ── Scenario 1: the door never answers. Three sends, two retries said, then the turn ends
    // naming the setting — and no endpoint wait, which is what used to start the ladder again.
    fake.script(&[Act::Silent; 8]);
    let before = fake.requests();
    let rec = drive(&parts, config(&scratch, "silent"), |client, rx| {
        client.prompt(0, PROMPT).expect("the prompt is accepted");
        let mut rec = Rec::default();
        watch(rx, &mut rec, |rec| !rec.failed.is_empty());
        rec
    });
    let sent = fake.requests() - before;

    // The bound. Without R451 this is `1 + http_retries` sends, then a fresh ladder after the one
    // `endpoint_waits` rung: SIX sends of the same prompt, of which the daemon said nothing about
    // any being a first byte.
    assert_eq!(
        sent, 3,
        "a door that never sends a first byte is sent to {} times and no more; it got {sent}\n\
         warnings: {:?}",
        3, rec.said
    );

    // Each retry said once, in order, with the deadline that expired and the one after it.
    let retries: Vec<&String> = rec
        .said
        .iter()
        .filter(|s| s.starts_with("first_byte_retry:"))
        .collect();
    assert_eq!(
        retries.len(),
        2,
        "two retries of three, each said once: {:?}",
        rec.said
    );
    assert!(
        retries[0].contains("no first byte from deepseek/deepseek-chat in 1s, retry 2 of 3"),
        "the first retry names the model, the silence that expired and its number: {}",
        retries[0]
    );
    assert!(
        retries[0].contains("given 2s"),
        "and the widened deadline the next attempt is given: {}",
        retries[0]
    );
    assert!(
        retries[1].contains("no first byte from deepseek/deepseek-chat in 2s, retry 3 of 3"),
        "the second retry is measured off the WIDENED deadline, not the configured one: {}",
        retries[1]
    );

    // The loop that never ended: the long wait after a spent ladder is not taken for this failure.
    assert!(
        !rec.said.iter().any(|s| s.starts_with("endpoint_wait")),
        "an endpoint wait builds a fresh ladder, which is how one prompt reached 48 sends: {:?}",
        rec.said
    );

    // R514: EVERY send is announced before it goes out, so a head says what it is waiting for instead
    // of `Responding`. One per attempt, with the silence that attempt is given and the one fact this
    // daemon holds about a cache: the first send is cold, and the two after it are not, because the
    // door has been sent this session's prompt by then.
    let ladder: Vec<(u32, u32, Option<u64>, bool)> = rec
        .waits
        .iter()
        .map(|w| (w.attempt, w.of, w.deadline_ms, w.cold))
        .collect();
    assert_eq!(
        ladder,
        vec![
            (1, 3, Some(1_000), true),
            (2, 3, Some(2_000), false),
            (3, 3, Some(4_000), false),
        ],
        "three sends of one round: the first given the configured 1s and cold, then the widened 2s \
         and 4s, with the door's having been sent this prompt said exactly once: {:?}",
        rec.waits
    );
    assert!(
        rec.waits
            .iter()
            .all(|w| w.model == "deepseek/deepseek-chat"
                && w.host == format!("127.0.0.1:{}", fake.port)),
        "each one names the model and the DOOR the attempt goes to: {:?}",
        rec.waits
    );

    // The turn's ending: why it stopped, and the setting to change.
    let said = rec.failed.first().expect("the turn ended in a failure");
    assert!(
        said.contains("no first byte"),
        "the ending says what never arrived: {said}"
    );
    assert!(
        said.contains("first_byte_seconds") && said.contains("leticode.toml"),
        "and names the setting the operator can raise: {said}"
    );
    assert!(said.contains("deepseek"), "for this provider: {said}");
    assert!(
        said.contains("1s up to 4s"),
        "the widening is in the account of it: {said}"
    );

    // ── Scenario 2: the door answers on the second attempt, later than the first attempt's
    // deadline. The widened deadline is what lets that answer through, and the turn goes on. The
    // Silents behind it are there so the build WITHOUT the fix cannot pass by falling through to
    // the script's default answer: every attempt it makes is at the un-widened 1 s deadline, so
    // this turn fails there and completes here.
    fake.script(&[
        Act::Silent,
        Act::Late(Duration::from_millis(1600)),
        Act::Silent,
        Act::Silent,
    ]);
    let before = fake.requests();
    let rec = drive(&parts, config(&scratch, "late"), |client, rx| {
        client.prompt(0, PROMPT).expect("the prompt is accepted");
        let mut rec = Rec::default();
        watch(rx, &mut rec, |rec| rec.ended >= 1);
        rec
    });
    let sent = fake.requests() - before;
    // Nothing after this turn may find a `Silent` waiting: any request the daemon makes once the
    // turn is over is answered, so a leftover act cannot turn a pass into a 30 s stall.
    fake.script(&[]);

    assert_eq!(
        rec.failed,
        Vec::<String>::new(),
        "the widened second attempt answered, so the turn is not a failure: {:?}",
        rec.failed
    );
    assert_eq!(sent, 2, "the silence, then the answer: {sent} sends");
    assert_eq!(
        rec.said
            .iter()
            .filter(|s| s.starts_with("first_byte_retry:"))
            .count(),
        1,
        "one retry, said once: {:?}",
        rec.said
    );

    // ── Scenario 3 (R479): the bound is spent AND `[fallback]` names a lane that answers. The
    // turn moves there rather than ending on the door that has just refused this prompt three
    // times. Measured on the operator's darwin fork (2026-12-09): three sends, each restarting the
    // same cold 100k+ prefill from nothing on the lane that had just timed out three times, and a
    // failed turn while `[fallback]` named darwin@8083. The bound already forbids a fourth send; the
    // only thing left to decide was whether the session goes somewhere else, and it was saying no.
    fake.script(&[Act::Silent; 8]);
    let before = fake.requests();
    let spare_before = spare.requests();
    let mut cfg = config(&scratch, "moves");
    cfg.fallback = vec!["glm/glm-4.6".to_string()];
    let moved_to = spare.clone();
    let rec = drive(&parts, cfg, move |client, rx| {
        client.prompt(0, PROMPT).expect("the prompt is accepted");
        // The refused turn ends the SAME way with or without the move - the bound is spent either
        // way - so this waits for the failure first, and then asks the question the scenario is
        // about: did the session go anywhere. Waiting on the answer alone would read a missing move
        // as a hung test, which is the red this file must not spend two minutes on.
        let mut rec = Rec::default();
        watch(rx, &mut rec, |rec| !rec.failed.is_empty());
        assert!(
            wait_until(Duration::from_secs(20), || moved_to.requests() > 0),
            "the door had stopped answering inside its first-byte deadline and `[fallback]` named \
             one that answers, and the session simply failed where it stood: {:?}",
            rec.said
        );
        // And the continuation turn finishes, so what follows can count both turns.
        watch(rx, &mut rec, |rec| rec.ended >= 2);
        rec
    });
    // Nothing further may find a `Silent`: a request the daemon makes after the turn is answered.
    fake.script(&[]);

    // The bound holds with a fallback on the table: three sends of this prompt and no fourth. The
    // move is what follows the bound, not a way around it.
    assert_eq!(
        fake.requests() - before,
        3,
        "a bounded first-byte run sent the same prompt {} times: {:?}",
        fake.requests() - before,
        rec.said
    );
    let said = rec
        .said
        .iter()
        .find(|s| s.starts_with("model_fallback:"))
        .unwrap_or_else(|| {
            panic!(
                "the door had stopped answering inside its first-byte deadline, `[fallback]` named \
                 one that answers, and the turn simply failed: {:?}",
                rec.said
            )
        })
        .clone();
    assert!(
        said.contains("glm/glm-4.6") && said.contains("[fallback]"),
        "the row names where it went and where that came from: {said}"
    );
    assert!(
        said.contains("first-byte deadline"),
        "and what ran out - R451's bound, which the ladder counted none of: {said}"
    );
    assert!(
        !said.contains("retry ladder has nothing left to wait for"),
        "the ladder made none of those sends, so it is not what ended the round: {said}"
    );
    assert_eq!(
        spare.requests() - spare_before,
        1,
        "the continuation is the only thing the fallback lane saw: {:?}",
        rec.said
    );
    assert_eq!(
        rec.failed.len(),
        1,
        "the refused turn is one failure, and the continuation is not another: {:?}",
        rec.failed
    );

    // ── Scenario 4 (R542): the door's address has NOTHING behind it. A refused connection is not
    // a slow first byte: it is said in the door's own words and address, it is not counted against
    // the first-byte deadline, and the daemon does not sit on `endpoint_waits` for a server nobody
    // is going to start. mac1 #4565: `waiting for darwin/darwin-180b · attempt 1 of 3 · 27s of
    // 5m00s` against a closed port.
    let mut cfg = config(&scratch, "dead");
    cfg.provider = Some(ProviderConfig {
        name: "grok".into(),
        model: Some("grok-4".into()),
        api_key: None,
        thinking: false,
    });
    // `[fallback]` is in the providers.toml every scenario shares, and this door must be allowed to
    // fail on its own: the file's live list is not the daemon's until `run` reads it, and a config
    // built by `for_this_box` has none.
    cfg.fallback = Vec::new();
    let started = Instant::now();
    let rec = drive(&parts, cfg, |client, rx| {
        client.prompt(0, PROMPT).expect("the prompt is accepted");
        let mut rec = Rec::default();
        watch(rx, &mut rec, |rec| !rec.failed.is_empty());
        rec
    });
    let took = started.elapsed();

    let addr = format!("127.0.0.1:{dead}");
    let refused: Vec<&String> = rec
        .said
        .iter()
        .filter(|s| s.starts_with("endpoint_refused:"))
        .collect();
    assert!(
        !refused.is_empty(),
        "a refused connection was not said at all: {:?}",
        rec.said
    );
    for r in &refused {
        assert!(
            r.contains(&format!(
                "grok/grok-4 refused the connection at {addr} — nothing listens there"
            )),
            "the sentence names the door, the address and the reason: {r}"
        );
    }
    assert!(
        !rec.said
            .iter()
            .any(|s| s.starts_with("first_byte_retry") || s.starts_with("endpoint_wait")),
        "a refused connect is not a first-byte miss and does not sit on the minute waits: {:?}",
        rec.said
    );
    let said = rec.failed.first().expect("the turn ended in a failure");
    assert!(
        said.contains(&format!(
            "grok/grok-4 at {addr}: connection refused - the model server is not running"
        )),
        "the ending names the address and the cause too: {said}"
    );
    assert!(
        !said.contains("first_byte_seconds"),
        "a refused connection is not the first-byte deadline's ending: {said}"
    );
    assert!(
        took < Duration::from_secs(30),
        "the turn sat {took:?} on an address with nothing behind it: {:?}",
        rec.said
    );
}
