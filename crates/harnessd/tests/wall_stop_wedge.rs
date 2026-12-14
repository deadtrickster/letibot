//! A session stopped at the context wall must not take the daemon with it.
//!
//! The wedge this is the regression guard for: the wall asks for a compaction, the compaction's
//! summary turn is a model call, and the operator stops the session while it is inside it. The
//! stop is served on the daemon's ONE worker, which used to wait on that session's own thread with
//! no bound - so every later duty (a new session's open, its `/models`, the idle exit, the stop)
//! stood still behind a turn that answers when, or if, the model does.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use letibot_harnessd::config::{Config, ProviderConfig, Seat};
use letibot_harnessd::{Daemon, Dialect, Parts, Sessions};
use letibot_sessionlog::hub::{Attached, CommandKind};
use letibot_sessionlog::protocol::Caps;
use letibot_sessionlog::registry::Registry;

mod support;

use support::stub::{answer_probe, is_probe, read_request};

/// The session that reaches the wall and is stopped there.
const SLOW: &str = "s-wall-stop";
/// The session somebody starts afterwards. Nothing about it is wrong; it is simply behind.
const SECOND: &str = "s-after-stop";

/// How long anything here may take. The daemon's own close grace for one session's thread is
/// shorter than this, and the model call that never answers is longer, so a pass is the daemon
/// moving on and a failure is the daemon standing still.
const BOUND: Duration = Duration::from_secs(30);

/// The measured OpenAI-shaped refusal, verbatim: the provider owns the window and says so, which
/// is the wall (`context_length_refusal` reads this shape). Not a 200 with an error in it.
const WALL: &str = "This model's maximum context length is 1048576 tokens. However, you requested \
                    1463497 tokens (1463497 in the messages, 0 in the completion). Please reduce \
                    the length of the messages or completion. (request_id: \
                    8a448ce7-fabf-4ffa-b350-16e6ddeed6ac)";

#[test]
fn a_session_stopped_at_the_wall_does_not_wedge_the_daemon() {
    let dir = TempDir::new("wall-stop-wedge");
    let root = dir.path();
    std::fs::create_dir_all(root.join("config/letibot")).expect("config dir");
    // SAFETY: this binary is one test, and these are set before any config is read or any thread
    // that reads it exists.
    unsafe {
        std::env::set_var("XDG_CONFIG_HOME", root.join("config"));
        std::env::set_var("XDG_DATA_HOME", root.join("data"));
        std::env::remove_var("DEEPSEEK_API_KEY");
        std::env::remove_var("GLM_API_KEY");
        std::env::remove_var("LETIBOT_MODE");
        std::env::remove_var("LETIBOT_MODEL");
        std::env::remove_var("LETIBOT_ENDPOINT");
    }
    let fake = Fake::serve();
    std::fs::write(
        root.join("config/letibot/providers.toml"),
        format!(
            "[deepseek]\nkey = \"sk-not-used\"\nurl = \"{}\"\n",
            fake.url
        ),
    )
    .expect("providers.toml");

    let workspace = root.join("ws");
    std::fs::create_dir_all(&workspace).expect("workspace");
    let mut cfg = Config::for_this_box(&workspace);
    cfg.dialect = Dialect::Qwen;
    cfg.seat = Seat::Leticode;
    // No ladder: the refusal is deterministic in the bytes, and the wait it would answer is the
    // first-byte budget this test needs to be LONGER than the daemon's own patience.
    cfg.http_retries = 0;
    cfg.session_id = SLOW.into();
    // The byte vocabulary and a door, so this runs on a box with no model file at all.
    cfg.vocab_gguf = None;
    cfg.store = Some(root.join("sessions.db"));
    cfg.context_window = Some(200_000);
    cfg.provider = Some(ProviderConfig {
        name: "deepseek".into(),
        model: Some("deepseek-chat".into()),
        api_key: None,
        thinking: false,
    });
    let parts: &'static Parts = Box::leak(Box::new(
        Parts::load(&cfg).expect("the byte vocabulary needs no model file"),
    ));

    let registry = Registry::new();
    registry
        .create(SLOW.to_string(), "", Sessions::wiring(&cfg))
        .expect("the first session");
    let socket = letibot_sessionlog::testing::socket_path(root, "harnessd.sock");
    let daemon = Daemon::serve(registry.clone(), &socket).expect("the socket binds");

    // The daemon, running as `cli.rs` runs it: `open_first`, the loop, and the stop after it.
    let worker = {
        let cfg = cfg.clone();
        let registry = registry.clone();
        std::thread::spawn(move || {
            let mut sessions =
                Sessions::open_first(parts, cfg, registry).expect("the daemon opens its session");
            daemon.run(&mut sessions, |_, _| {});
            daemon.shutdown();
            sessions.drain_subagents(Duration::from_secs(2));
        })
    };

    let slow = registry.get(SLOW).expect("the first session's hub");
    let slow_head = slow.attach("tui", "tester", Caps::default(), 0);
    // One round the model answers, so the session has a measured base to be judged on.
    prompt(&slow, &slow_head, "req-warm", "say hello");
    assert!(
        fake.wait_arrived(1, BOUND),
        "the first round never reached the model"
    );
    assert!(
        wait_until(BOUND, || !slow.turn_in_flight()),
        "the first turn never ended"
    );

    // The wall, and the compaction it asks for: the summary turn reaches the model and stays there.
    prompt(
        &slow,
        &slow_head,
        "req-wall",
        &"the quick brown fox jumps over the lazy dog. ".repeat(400),
    );
    assert!(
        fake.wait_arrived(3, BOUND),
        "the compaction's summary turn never reached the model: {} request(s), {:?}",
        fake.arrived(),
        warnings(&slow)
    );
    // An interrupt lands at a round boundary, which a call that never answers does not reach: the
    // session stays inside its turn, which is the state the operator stopped it in.
    slow.submit(
        &slow_head.head_id,
        "req-stop",
        0,
        CommandKind::Interrupt {
            reason: "the operator stopped this session".into(),
            by: letibot_sessionlog::stop::StopCause::Person,
        },
    );
    assert!(
        slow.turn_in_flight(),
        "the stop ended the turn at once, so the daemon was never asked to close a session that is \
         inside a model call"
    );

    // ---- the stop, and the two duties it must not take with it ---------------------------
    // `ClientFrame::CloseSession`'s own door: the registry entry goes on the connection's thread and
    // the worker is told to let the rest go.
    let closing = Instant::now();
    assert!(
        probe(Duration::from_secs(10), {
            let registry = registry.clone();
            move || registry.close_session(SLOW, letibot_sessionlog::stop::StopCause::DaemonClose)
        })
        .is_some(),
        "the close of the stopped session never returned"
    );
    // A session somebody starts next: its open is the worker's, so it is behind whatever the
    // worker is waiting for. `/models` is the head's own test of that - a switch it never hears
    // about is the 120 s silence the operator saw.
    let second = probe(BOUND, {
        let registry = registry.clone();
        let cfg = cfg.clone();
        move || {
            registry
                .create(SECOND.to_string(), "", Sessions::wiring(&cfg))
                .ok()
        }
    })
    .unwrap_or_else(|| {
        panic!(
            "the daemon never accepted a second session, {:?} after the stop",
            closing.elapsed()
        )
    })
    .expect("the second session was created");
    let second_head = second.attach("tui", "tester", Caps::default(), 0);
    let asked = Instant::now();
    second.submit(
        &second_head.head_id,
        "req-models",
        0,
        CommandKind::Slash {
            line: "models local".into(),
        },
    );
    let answered = probe(BOUND, {
        let second = second.clone();
        move || {
            wait_until(BOUND, || {
                second.retained().iter().any(|e| {
                    matches!(&e.event, letibot_sessionlog::SessionEvent::Warning { code, .. }
                        if code.starts_with("slash"))
                })
            })
        }
    });
    assert_eq!(
        answered,
        Some(true),
        "the second session's `/models` was never answered: {:?} after the stop, and {:?} after \
         the switch itself",
        closing.elapsed(),
        asked.elapsed()
    );

    // And the stop of the daemon itself: what a SIGTERM spends, and it must not spend it waiting.
    let stopping = Instant::now();
    let closed = probe(BOUND, {
        let registry = registry.clone();
        move || registry.close()
    });
    let left = probe(BOUND, move || {
        let _ = worker.join();
    });
    assert!(
        closed.is_some(),
        "the daemon's close never returned: {:?}",
        stopping.elapsed()
    );
    assert!(
        left.is_some(),
        "the daemon's worker never left its stop: {:?}",
        stopping.elapsed()
    );
}

/// A provider on a loopback port with a script: answer the first round, refuse the second for
/// length, and never answer anything after it. One thread per connection, because the held call
/// must not block the next one.
struct Fake {
    url: String,
    state: Arc<State>,
}

struct State {
    /// Every request body that arrived, in order - what the script is indexed by.
    seen: Mutex<Vec<String>>,
}

impl Fake {
    fn serve() -> Fake {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("a loopback port");
        let url = format!(
            "http://127.0.0.1:{}/v1/chat/completions",
            listener.local_addr().unwrap().port()
        );
        let state = Arc::new(State {
            seen: Mutex::new(Vec::new()),
        });
        let for_thread = state.clone();
        std::thread::spawn(move || {
            for conn in listener.incoming() {
                let Ok(conn) = conn else { continue };
                let state = for_thread.clone();
                std::thread::spawn(move || {
                    let (line, body) = read_request(conn.try_clone().expect("clone the socket"));
                    // The daemon asking ABOUT the door is no round: answered, and never one of
                    // the seen.
                    if is_probe(&line, &body) {
                        let _ = answer_probe(conn);
                        return;
                    }
                    let n = {
                        let mut seen = state.seen.lock().unwrap_or_else(|e| e.into_inner());
                        seen.push(body);
                        seen.len()
                    };
                    match n {
                        1 => {
                            let _ = write_sse(conn, "answer");
                        }
                        2 => write_refusal(conn),
                        // The compaction's summary turn: the model never answers, and nothing
                        // this process does - least of all a stop - ends that read.
                        _ => std::thread::sleep(Duration::from_secs(600)),
                    }
                });
            }
        });
        Fake { url, state }
    }

    fn arrived(&self) -> usize {
        self.state
            .seen
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .len()
    }

    fn wait_arrived(&self, n: usize, within: Duration) -> bool {
        wait_until(within, || self.arrived() >= n)
    }
}

fn write_refusal(mut stream: std::net::TcpStream) {
    use std::io::Write;
    let _ = write!(
        stream,
        "HTTP/1.1 400 Bad Request\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\
         Connection: close\r\n\r\n{}",
        WALL.len(),
        WALL
    );
    let _ = stream.flush();
}

fn write_sse(mut stream: std::net::TcpStream, text: &str) -> std::io::Result<()> {
    use std::io::Write;
    let mut body = String::new();
    body.push_str(&format!(
        "data: {}\n\n",
        serde_json::json!({"choices":[{"delta":{"content": text}}]})
    ));
    body.push_str(&format!(
        "data: {}\n\n",
        serde_json::json!({"choices":[{"delta":{},"finish_reason":"stop"}]})
    ));
    body.push_str(&format!(
        "data: {}\n\n",
        serde_json::json!({"choices":[],"usage":{
            "prompt_tokens": 50,
            "completion_tokens": 9,
            "prompt_cache_hit_tokens": 20,
        }})
    ));
    body.push_str("data: [DONE]\n\n");
    write!(
        stream,
        "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\n\
         Connection: close\r\n\r\n{body}",
        body.len()
    )?;
    stream.flush()
}

/// Run `f` on a thread of its own and give up on it at `within`: a wait that never ends is this
/// test's failure to report, not a hang to sit in until the harness kills the run.
fn probe<T: Send + 'static>(within: Duration, f: impl FnOnce() -> T + Send + 'static) -> Option<T> {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(f());
    });
    rx.recv_timeout(within).ok()
}

fn wait_until(within: Duration, mut cond: impl FnMut() -> bool) -> bool {
    let until = Instant::now() + within;
    loop {
        if cond() {
            return true;
        }
        if Instant::now() >= until {
            return cond();
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn warnings(hub: &Arc<letibot_sessionlog::Hub>) -> Vec<(String, String)> {
    hub.retained()
        .iter()
        .filter_map(|e| match &e.event {
            letibot_sessionlog::SessionEvent::Warning { code, detail, .. } => {
                Some((code.clone(), detail.clone()))
            }
            _ => None,
        })
        .collect()
}

/// Submit one prompt the way a head does - the hub's own door, which is the one a session's
/// thread takes its commands from.
fn prompt(hub: &Arc<letibot_sessionlog::Hub>, head: &Attached, request: &str, text: &str) {
    let frame = hub.submit(
        &head.head_id,
        request,
        0,
        CommandKind::Prompt {
            text: text.into(),
            attachments: Vec::new(),
            context: None,
            from: None,
            delivery: Default::default(),
        },
    );
    assert!(
        !matches!(frame, letibot_sessionlog::ServerFrame::Rejected { .. }),
        "{request} was not accepted: {frame:?}"
    );
}

/// A directory that removes itself, because a test that leaks a store per run eventually fills the
/// disk and the run that finds out is not this one.
struct TempDir(std::path::PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        let path = letibot_sessionlog::testing::scratch(tag);
        std::fs::create_dir_all(&path).expect("the temp dir");
        Self(path)
    }
    fn path(&self) -> &std::path::Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}
