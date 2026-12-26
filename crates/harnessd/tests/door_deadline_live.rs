//! A door's deadlines follow `leticode.toml` under a running daemon: the file is edited between
//! two turns of one session, and the next round goes out under the new first-byte deadline. The
//! ending of a first-byte run names the deadline in force and the table that set it.

use std::io::Write;
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use letibot_harnessd::config::{Config, ProviderConfig, Seat};
use letibot_harnessd::{Daemon, Dialect, Parts, Sessions};
use letibot_sessionlog::SessionEvent;
use letibot_sessionlog::client::{HeadClient, Inbound, pump};
use letibot_sessionlog::protocol::{Caps, ServerFrame};
use letibot_sessionlog::registry::Registry;

mod support;

use support::stub::{answer_probe, is_probe, read_request};

#[derive(Clone, Copy)]
enum Act {
    /// Say nothing for far longer than any deadline here.
    Silent,
    /// Say nothing for this long, then answer.
    Late(Duration),
}

/// A loopback model with a script: the nth request takes the nth act, an empty script answers.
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
                if is_probe(&line, &body) {
                    let _ = answer_probe(s);
                    continue;
                }
                requests.fetch_add(1, Ordering::SeqCst);
                let act = {
                    let mut g = acts.lock().unwrap_or_else(|e| e.into_inner());
                    (!g.is_empty()).then(|| g.remove(0))
                };
                std::thread::spawn(move || match act {
                    Some(Act::Silent) => std::thread::sleep(Duration::from_secs(30)),
                    Some(Act::Late(d)) => {
                        std::thread::sleep(d);
                        answer(&mut s);
                    }
                    None => answer(&mut s),
                });
            }
        });
        Fake { port, script, seen }
    }

    fn url(&self) -> String {
        format!("http://127.0.0.1:{}/v1/chat/completions", self.port)
    }

    fn script(&self, acts: &[Act]) {
        let mut g = self.script.lock().unwrap_or_else(|e| e.into_inner());
        g.clear();
        g.extend_from_slice(acts);
    }

    fn requests(&self) -> u64 {
        self.seen.load(Ordering::SeqCst)
    }
}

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

#[derive(Default, Clone)]
struct Rec {
    failed: Vec<String>,
    finished: usize,
    said: Vec<String>,
    /// `FirstByte.deadline_ms`, in order.
    deadlines: Vec<Option<u64>>,
}

impl Rec {
    fn ended(&self) -> usize {
        self.failed.len() + self.finished
    }
}

fn fold(rec: &mut Rec, inb: Inbound) {
    match Inbound::frame(inb) {
        ServerFrame::Event(env) => match &env.event {
            SessionEvent::TurnFailed { error, .. } => rec.failed.push(error.clone()),
            SessionEvent::TurnFinished { .. } => rec.finished += 1,
            SessionEvent::FirstByte { deadline_ms, .. } => rec.deadlines.push(*deadline_ms),
            SessionEvent::Warning { code, detail, .. } => {
                rec.said.push(format!("{code}: {detail}"))
            }
            _ => {}
        },
        ServerFrame::Rejected { reason, .. } => panic!("the daemon refused a frame: {reason}"),
        _ => {}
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
    assert!(done(rec), "the turn never came back: {:?}", rec.said);
}

fn leticode(first_byte: u64) -> String {
    format!(
        "# Written by door_deadline_live.rs.\n\
         [provider.deepseek]\nfirst_byte_seconds = {first_byte}\n\
         answer_seconds = 30\nslow_notice_seconds = 60\n"
    )
}

#[test]
fn an_edited_first_byte_deadline_is_the_next_rounds() {
    let scratch = letibot_sessionlog::testing::scratch("letibot-door-deadline-live");
    let dir = scratch.join("letibot");
    std::fs::create_dir_all(&dir).expect("the scratch config dir");
    // SAFETY: this binary has one test; nothing reads the environment concurrently.
    unsafe {
        std::env::set_var("XDG_CONFIG_HOME", &scratch);
        std::env::set_var("XDG_DATA_HOME", &scratch);
        std::env::remove_var("DEEPSEEK_API_KEY");
    }
    let fake = Fake::serve();
    std::fs::write(
        dir.join("providers.toml"),
        format!("[deepseek]\nkey = \"sk-test\"\nurl = \"{}\"\n", fake.url()),
    )
    .expect("providers.toml");
    // The user file, at the path a daemon reads at start and follows afterwards.
    let file = dir.join("leticode.toml");
    std::fs::write(&file, leticode(1)).expect("leticode.toml");

    let ws = scratch.join("ws");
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
    cfg.provider_timeout = None;
    cfg.fallback = Vec::new();
    cfg.leticode = letibot_harnessd::leticode_config::LeticodeConfig::load_as(
        &file,
        letibot_harnessd::leticode_config::Level::User,
    )
    .expect("the scratch leticode.toml parses");
    cfg.store = Some(scratch.join("live.db"));
    cfg.socket = scratch.join("live.sock");
    cfg.session_id = "door-deadline-live".into();

    let parts = Parts::load(&cfg).expect("a provider session opens on the byte vocabulary");
    let session = cfg.session_id.clone();
    let registry = Registry::new();
    registry
        .create(session.clone(), "", Sessions::wiring(&cfg))
        .expect("a fresh registry");
    let daemon = Daemon::serve(registry.clone(), &cfg.socket).expect("the socket binds");
    let (client, _hello, reader) = HeadClient::attach(
        &cfg.socket,
        &session,
        0,
        "tui",
        "door-deadline-live",
        Caps::default(),
    )
    .expect("a head attaches");
    let (tx, rx) = channel();
    std::thread::spawn(move || pump(reader, tx));
    let mut sessions =
        Sessions::open_first(&parts, cfg.clone(), registry.clone()).expect("the session opens");

    let edited = file.clone();
    let door = fake.clone();
    let driver = {
        let registry = registry.clone();
        std::thread::spawn(move || {
            let ran = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let mut client = client;
                // Turn 1, under first_byte_seconds = 1: three silent sends, then the ending.
                door.script(&[Act::Silent; 3]);
                client
                    .prompt(0, "say hello")
                    .expect("the prompt is accepted");
                let mut one = Rec::default();
                watch(&rx, &mut one, |r| r.ended() >= 1);

                // The operator raises the deadline under the running daemon. Same length, so the
                // mtime is moved on as well: an edit is an edit whatever its size.
                std::fs::write(&edited, leticode(2)).expect("the edit");
                let later = SystemTime::now() + Duration::from_secs(5);
                std::fs::OpenOptions::new()
                    .write(true)
                    .open(&edited)
                    .and_then(|f| f.set_times(std::fs::FileTimes::new().set_modified(later)))
                    .expect("the mtime");

                // Turn 2: the door answers after 1.5 s, inside the new 2 s and outside the old 1 s.
                door.script(&[
                    Act::Late(Duration::from_millis(1500)),
                    Act::Silent,
                    Act::Silent,
                ]);
                let before = door.requests();
                client
                    .prompt(0, "say hello again")
                    .expect("the prompt is accepted");
                let mut two = Rec::default();
                watch(&rx, &mut two, |r| r.ended() >= 1);
                door.script(&[]);
                (one, two, door.requests() - before)
            }));
            registry.close();
            match ran {
                Ok(v) => v,
                Err(why) => std::panic::resume_unwind(why),
            }
        })
    };
    daemon.run(&mut sessions, |_, _| {});
    let (one, two, sent) = driver.join().expect("the driver thread");
    daemon.shutdown();

    assert_eq!(
        two.failed,
        Vec::<String>::new(),
        "the raised deadline lets the late answer through"
    );
    assert_eq!(
        two.deadlines.first().copied().flatten(),
        Some(2_000),
        "the first send after the edit is given the file's new 2s, not the 1s the daemon \
         started with: {:?}\nwarnings: {:?}",
        two.deadlines,
        two.said
    );
    assert_eq!(sent, 1, "one send, answered inside the new deadline");
    assert!(
        !two.said.iter().any(|s| s.starts_with("first_byte_retry:")),
        "no first-byte miss under the new deadline: {:?}",
        two.said
    );
    assert!(
        two.said
            .iter()
            .any(|s| s.starts_with("provider_deadlines_moved:") && s.contains("1s -> 2s")),
        "the move is said once, with both numbers: {:?}",
        two.said
    );
    let ending = one
        .failed
        .first()
        .expect("turn 1 ended on the first-byte bound");
    assert!(
        ending.contains("in force is 1s")
            && ending.contains("`[provider.deepseek] first_byte_seconds = 1`"),
        "the ending names the deadline in force and the table that set it: {ending}"
    );
}
