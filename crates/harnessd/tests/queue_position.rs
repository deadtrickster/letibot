//! A door that reports the request's place in its own queue. Under saturation darwin sent nothing
//! until a seat freed, the first-byte deadline closed the connection mid-queue, and the ladder sent
//! the prompt again from the start. With the place on the wire the daemon waits however long the
//! line stands still, and sends the round again when the door cuts it.
//!
//! One test, three scenarios in sequence: `XDG_CONFIG_HOME` is process-global.

use std::io::Write;
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use letibot_harnessd::config::{Config, ProviderConfig, Seat};
use letibot_harnessd::{Daemon, Dialect, Parts, Sessions};
use letibot_sessionlog::client::{HeadClient, Inbound, pump};
use letibot_sessionlog::protocol::{Caps, ServerFrame};
use letibot_sessionlog::registry::Registry;
use letibot_sessionlog::{DoorPlace, SessionEvent};

mod support;

use support::stub::{answer_probe, is_probe, read_request};

#[derive(Clone, Copy)]
enum Act {
    /// `: queued p/8` from 8 down to 1, 400 ms apart, then seated and answered: about 3.5 s,
    /// past the first byte (1 s) and the answer budget (2 s).
    Moving,
    /// `: queued p/8 eta <ms>` with the estimate falling as the line drains: the door says the
    /// wait itself, on the comment it already sends.
    MovingWithEta,
    /// `: queued 3/8` every 200 ms for 5 s, then seated and answered.
    Still,
    /// The same still line, and then the door closes the connection with no seat given.
    StillThenCut,
}

#[derive(Clone)]
struct Fake {
    port: u16,
    act: Arc<Mutex<Act>>,
    seen: Arc<AtomicU64>,
}

impl Fake {
    fn serve() -> Fake {
        let listener = TcpListener::bind("127.0.0.1:0").expect("an ephemeral port");
        let port = listener.local_addr().unwrap().port();
        let act = Arc::new(Mutex::new(Act::Moving));
        let seen: Arc<AtomicU64> = Default::default();
        let (a, requests) = (act.clone(), seen.clone());
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut s) = stream else { continue };
                let (line, body) = read_request(s.try_clone().expect("clone the socket"));
                if is_probe(&line, &body) {
                    let _ = answer_probe(s);
                    continue;
                }
                requests.fetch_add(1, Ordering::SeqCst);
                let act = {
                    let mut now = a.lock().unwrap_or_else(|e| e.into_inner());
                    let act = *now;
                    // One cut per restart: the request sent again finds a line that moves.
                    if matches!(act, Act::StillThenCut) {
                        *now = Act::Moving;
                    }
                    act
                };
                std::thread::spawn(move || play(&mut s, act));
            }
        });
        Fake { port, act, seen }
    }

    fn url(&self) -> String {
        format!("http://127.0.0.1:{}/v1/chat/completions", self.port)
    }

    fn set(&self, act: Act) {
        *self.act.lock().unwrap_or_else(|e| e.into_inner()) = act;
    }

    fn requests(&self) -> u64 {
        self.seen.load(Ordering::SeqCst)
    }
}

fn play(s: &mut TcpStream, act: Act) {
    let _ = write!(
        s,
        "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n\
         X-Llama-Queue-Position: 8\r\nX-Llama-Queue-Depth: 8\r\nConnection: close\r\n\r\n"
    );
    let mut say = |l: &str| {
        let _ = writeln!(s, "{l}");
        let _ = s.flush();
    };
    match act {
        Act::Moving => {
            for p in (1..=8).rev() {
                say(&format!(": queued {p}/8"));
                std::thread::sleep(Duration::from_millis(400));
            }
        }
        Act::MovingWithEta => {
            for p in (1..=8).rev() {
                // The server's own spelling, `-1` being its word for "no estimate for this line".
                let eta = if p == 8 { -1 } else { i64::from(p) * 1_000 };
                say(&format!(": queued {p}/8 eta_ms={eta}"));
                std::thread::sleep(Duration::from_millis(400));
            }
        }
        Act::Still | Act::StillThenCut => {
            for _ in 0..25 {
                say(": queued 3/8");
                std::thread::sleep(Duration::from_millis(200));
            }
        }
    }
    if !matches!(act, Act::StillThenCut) {
        say(": seated");
        say("data: {\"choices\":[{\"delta\":{\"content\":\"hello\"}}]}\n");
        say("data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}\n");
        say("data: [DONE]\n");
    }
    let _ = s.shutdown(std::net::Shutdown::Write);
}

#[derive(Default)]
struct Rec {
    failed: Vec<String>,
    ended: usize,
    said: Vec<String>,
    places: Vec<DoorPlace>,
}

fn fold(rec: &mut Rec, inb: Inbound) {
    if let ServerFrame::Event(env) = Inbound::frame(inb) {
        match &env.event {
            SessionEvent::TurnFailed { error, .. } => {
                rec.failed.push(error.clone());
                rec.ended += 1;
            }
            SessionEvent::TurnFinished { .. } => rec.ended += 1,
            SessionEvent::Warning { code, detail, .. } => {
                rec.said.push(format!("{code}: {detail}"))
            }
            SessionEvent::DoorQueue { place: Some(p), .. } => rec.places.push(p.clone()),
            _ => {}
        }
    }
}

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

/// `http_retries` and one `endpoint_waits` rung: a door not marked as ours walks this ladder.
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
    cfg.http_retries = 2;
    cfg.endpoint_waits = vec![Duration::from_millis(200)];
    cfg.context_window = Some(32_768);
    cfg.provider_timeout = None;
    cfg.leticode =
        letibot_harnessd::leticode_config::LeticodeConfig::load(&scratch.join("leticode.toml"))
            .expect("the scratch leticode.toml parses");
    cfg.store = Some(scratch.join(format!("{tag}.db")));
    cfg.socket = scratch.join(format!("{tag}.sock"));
    cfg.session_id = format!("queue-position-{tag}");
    cfg
}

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
        "queue-position-test",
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
fn a_queue_is_waited_out_moving_or_still_and_a_cut_one_is_sent_again() {
    let scratch = letibot_sessionlog::testing::scratch("letibot-queue-position");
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
            "# Written by queue_position.rs.\n[deepseek]\nkey = \"sk-test\"\nurl = \"{}\"\n",
            fake.url()
        ),
    )
    .expect("providers.toml");
    std::fs::write(
        scratch.join("leticode.toml"),
        "# Written by queue_position.rs.\n[provider.deepseek]\nfirst_byte_seconds = 1\n\
         stream_silence_seconds = 2\nanswer_seconds = 2\nqueue_stall_seconds = 1\n\
         slow_notice_seconds = 60\n",
    )
    .expect("leticode.toml");
    let parts = Parts::load(&config(&scratch, "probe")).expect("a provider session opens");

    // Scenario 1: eight places in about 3.5 s. Answered on the one send.
    fake.set(Act::Moving);
    let before = fake.requests();
    let rec = drive(&parts, config(&scratch, "moving"), |client, rx| {
        client
            .prompt(0, "say hello")
            .expect("the prompt is accepted");
        let mut rec = Rec::default();
        watch(rx, &mut rec, |rec| rec.ended >= 1);
        rec
    });
    assert_eq!(rec.failed, Vec::<String>::new(), "warnings: {:?}", rec.said);
    assert_eq!(fake.requests() - before, 1, "warnings: {:?}", rec.said);
    assert_eq!(
        rec.places.first(),
        Some(&DoorPlace::Queued {
            position: 8,
            depth: Some(8),
            eta_ms: None
        }),
        "{:?}",
        rec.places
    );
    assert!(
        rec.places.contains(&DoorPlace::Queued {
            position: 1,
            depth: Some(8),
            eta_ms: None
        }),
        "{:?}",
        rec.places
    );

    // Scenario 1b: the same line, and the door says on each comment how long the wait runs. The
    // number reaches the head on the place, which is what puts it beside `queued #N of M`.
    fake.set(Act::MovingWithEta);
    let rec = drive(&parts, config(&scratch, "eta"), |client, rx| {
        client
            .prompt(0, "say hello")
            .expect("the prompt is accepted");
        let mut rec = Rec::default();
        watch(rx, &mut rec, |rec| rec.ended >= 1);
        rec
    });
    assert_eq!(rec.failed, Vec::<String>::new(), "warnings: {:?}", rec.said);
    assert!(
        rec.places.iter().any(|p| matches!(
            p,
            DoorPlace::Queued {
                eta_ms: Some(3_000),
                ..
            }
        )),
        "the door's estimate reached the head: {:?}",
        rec.places
    );
    assert!(
        rec.places.iter().any(|p| matches!(
            p,
            DoorPlace::Queued {
                position: 1,
                eta_ms: Some(1_000),
                ..
            }
        )),
        "and moves with the line: {:?}",
        rec.places
    );
    assert!(
        rec.places.iter().any(|p| matches!(
            p,
            DoorPlace::Queued {
                position: 8,
                eta_ms: None,
                ..
            }
        )),
        "-1 is the door saying it knows nothing, not a wait of minus one ms: {:?}",
        rec.places
    );

    // Scenarios 2 and 3: the line stands still for five times `queue_stall_seconds`, which older
    // files still carry. It is waited out, and a cut after it is sent again.
    for (act, tag, sends) in [(Act::Still, "still", 1), (Act::StillThenCut, "cut", 2)] {
        fake.set(act);
        let before = fake.requests();
        let rec = drive(&parts, config(&scratch, tag), |client, rx| {
            client
                .prompt(0, "say hello")
                .expect("the prompt is accepted");
            let mut rec = Rec::default();
            watch(rx, &mut rec, |rec| rec.ended >= 1);
            rec
        });
        assert_eq!(
            rec.failed,
            Vec::<String>::new(),
            "{tag}, warnings: {:?}",
            rec.said
        );
        assert_eq!(
            fake.requests() - before,
            sends,
            "{tag}, warnings: {:?}",
            rec.said
        );
        assert!(
            rec.places.contains(&DoorPlace::Queued {
                position: 3,
                depth: Some(8),
                eta_ms: None
            }),
            "{tag}: {:?}",
            rec.places
        );
    }
}
