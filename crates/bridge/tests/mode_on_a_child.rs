//! `leticode_mode` and `leticode_model` aimed at a CHILD the bridge can see.
//!
//! The operator's report: the subagent was idle and open in a head, and neither tool could move it.
//! The model tool never reached the daemon at all, because `set_model` asked for a session THIS
//! bridge started, and a child is started by its parent's turn. The daemon is real and in-process,
//! the child is a real `task` child and the tools are the real ones - a unit test of the command
//! mapping cannot see whether the head's wait is answered by a CHILD, which is what nothing had
//! ever proven.

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use letibot_bridge::tools::Bridge;
use letibot_harnessd::config::{Config, ProviderConfig, Seat};
use letibot_harnessd::modes::ModeStore;
use letibot_harnessd::{Daemon, Dialect, Parts, Sessions};
use letibot_sessionlog::SessionEvent;
use letibot_sessionlog::registry::Registry;
use serde_json::{Value, json};

/// The parent's brief, with the marker that says a request is the PARENT's.
const BRIEF: &str = "brief-marker: start one subagent, then stop and wait";
/// The subtask, on a second line carrying the child's marker: the parent's `task` CALL is replayed
/// in every later request, so the marker alone cannot tell the two prompts apart.
const SUBTASK: &str = "read one file and report\nchild-marker: this is the subagent's own task";
const CHILD_MARKER: &str = "child-marker: this is the subagent's own task";
const STARTED_ANSWER: &str = "started-answer-marker: the subagent is running";
const CHILD_ANSWER: &str = "child-answer-marker: the subagent finished";
/// The child answers quickly: this test is about a child that has PARKED, not one still working.
const CHILD_TAKES: Duration = Duration::from_millis(150);
/// Generous: every wait here is for something a correct build produces in seconds.
const PATIENCE: Duration = Duration::from_secs(90);

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> TempDir {
        let n = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let path = letibot_sessionlog::testing::scratch_root()
            .join(format!("letibot-mcp-{tag}-{}-{n}", std::process::id()));
        std::fs::create_dir_all(&path).expect("temp dir");
        TempDir(path)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// One answer the fake gives.
#[derive(Clone)]
enum Answer {
    /// A tool call the model proposes: the name and its arguments.
    Call(&'static str, Value),
    /// A sentence, which ends the turn it is said in.
    Say(&'static str),
}

/// A fake provider on loopback, routing by WHOSE request it is, as `wait_children.rs` does.
struct Fake {
    url: String,
}

impl Fake {
    fn serve(parent: Vec<Answer>, child: Vec<Answer>) -> Fake {
        let listener = TcpListener::bind("127.0.0.1:0").expect("a loopback port");
        let port = listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            let mut parent_turn = 0usize;
            let mut child_turn = 0usize;
            loop {
                let Ok((stream, _)) = listener.accept() else {
                    return;
                };
                let (line, body) = read_request(stream.try_clone().expect("clone the socket"));
                // `/props` is a window question, not a turn: a model line asks the NEW door's
                // `/props` before it applies, and a fake that spent an answer on it would hand the
                // next round the wrong one.
                if line.starts_with("GET ") {
                    let _ = write_props(stream);
                    return;
                }
                let is_child = body.contains(CHILD_MARKER) && !body.contains(BRIEF);
                let answer = if is_child {
                    let a = child
                        .get(child_turn)
                        .cloned()
                        .unwrap_or(Answer::Say("done"));
                    child_turn += 1;
                    std::thread::sleep(CHILD_TAKES);
                    a
                } else {
                    let a = parent
                        .get(parent_turn)
                        .cloned()
                        .unwrap_or(Answer::Say("done"));
                    parent_turn += 1;
                    a
                };
                let _ = write_sse(stream, &answer);
            }
        });
        Fake {
            url: format!("http://127.0.0.1:{port}/v1/chat/completions"),
        }
    }
}

/// Drain one HTTP request and hand back its request line and its body.
fn read_request(mut s: TcpStream) -> (String, String) {
    let mut acc: Vec<u8> = Vec::new();
    let mut buf = [0u8; 4096];
    let mut head_end = None;
    let mut want = 0usize;
    loop {
        match s.read(&mut buf) {
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Ok(0) | Err(_) => break,
            Ok(n) => acc.extend_from_slice(&buf[..n]),
        }
        if head_end.is_none()
            && let Some(at) = acc.windows(4).position(|w| w == b"\r\n\r\n")
        {
            head_end = Some(at);
            want = acc[..at]
                .split(|b| *b == b'\n')
                .find_map(|line| {
                    let line = String::from_utf8_lossy(line);
                    let (name, value) = line.split_once(':')?;
                    name.trim()
                        .eq_ignore_ascii_case("content-length")
                        .then(|| value.trim().parse::<usize>().ok())?
                })
                .unwrap_or(0);
        }
        if let Some(at) = head_end
            && acc.len() - (at + 4) >= want
        {
            break;
        }
        if acc.len() > (1 << 22) {
            break;
        }
    }
    let first = String::from_utf8_lossy(&acc)
        .lines()
        .next()
        .unwrap_or_default()
        .to_string();
    let body = match head_end {
        Some(at) => String::from_utf8_lossy(&acc[at + 4..]).into_owned(),
        None => String::from_utf8_lossy(&acc).into_owned(),
    };
    (first, body)
}

/// The answer a spawn's - and a model line's - window question gets: the server's own `/props`.
fn write_props(mut stream: TcpStream) -> std::io::Result<()> {
    const BODY: &str = "{\"default_generation_settings\":{\"n_ctx\":32768}}";
    write!(
        stream,
        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{BODY}",
        BODY.len()
    )?;
    stream.flush()
}

/// The provider's own frames: a delta (a call or a sentence), a finish reason, usage, and `[DONE]`.
fn write_sse(mut stream: TcpStream, answer: &Answer) -> std::io::Result<()> {
    let mut body = String::new();
    match answer {
        Answer::Call(name, arguments) => {
            body.push_str(&format!(
                "data: {}\n\n",
                json!({"choices":[{"delta":{"tool_calls":[{
                    "index": 0,
                    "id": "call_child_mode",
                    "function": { "name": name, "arguments": arguments.to_string() },
                }]}}]})
            ));
            body.push_str(&format!(
                "data: {}\n\n",
                json!({"choices":[{"delta":{},"finish_reason":"tool_calls"}]})
            ));
        }
        Answer::Say(text) => {
            body.push_str(&format!(
                "data: {}\n\n",
                json!({"choices":[{"delta":{"content": text}}]})
            ));
            body.push_str(&format!(
                "data: {}\n\n",
                json!({"choices":[{"delta":{},"finish_reason":"stop"}]})
            ));
        }
    }
    body.push_str(&format!(
        "data: {}\n\n",
        json!({"choices":[],"usage":{
            "prompt_tokens": 50,
            "completion_tokens": 9,
            "prompt_cache_hit_tokens": 20,
        }})
    ));
    body.push_str("data: [DONE]\n\n");
    write!(
        stream,
        "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )?;
    stream.flush()
}

/// The daemon, the fake provider and the config they share.
struct World {
    dir: TempDir,
    worktree: PathBuf,
    store: PathBuf,
    registry: Arc<Registry>,
    worker: Option<std::thread::JoinHandle<()>>,
}

impl World {
    fn start() -> World {
        let dir = TempDir::new("mode-on-a-child");
        let root = dir.path().to_path_buf();
        std::fs::create_dir_all(root.join("config/letibot")).expect("config dir");
        // SAFETY: this binary runs one test, and the variables are set before the daemon, any
        // thread that reads config, or the bridge exists.
        unsafe {
            std::env::set_var("XDG_CONFIG_HOME", root.join("config"));
            std::env::set_var("XDG_DATA_HOME", root.join("data"));
            std::env::set_var(
                "LETIBOT_ROOM_SHORT_DIR",
                letibot_sessionlog::testing::room_short_root(&root),
            );
            std::env::set_var("LETIBOT_STORE", root.join("sessions.db"));
            std::env::remove_var("DEEPSEEK_API_KEY");
            std::env::remove_var("GLM_API_KEY");
            std::env::remove_var("LETIBOT_MODE");
            std::env::remove_var("LETIBOT_SOCKET");
        }
        let worktree = root.join("worktree");
        std::fs::create_dir_all(&worktree).expect("worktree");
        let fake = Fake::serve(
            // The parent's turns: the `task` call, and the sentence that ends the turn.
            vec![
                Answer::Call("task", json!({"prompt": SUBTASK})),
                Answer::Say(STARTED_ANSWER),
            ],
            // And the child's: one answer, said shortly, so it PARKS.
            vec![Answer::Say(CHILD_ANSWER)],
        );
        // TWO doors at the one fake: the default the session opens with, and the model line's
        // target. A switch only happens if the target resolves, and it must resolve to something
        // the stub answers.
        std::fs::write(
            root.join("config/letibot/providers.toml"),
            format!(
                "# Written by crates/bridge/tests/mode_on_a_child.rs: a fake on loopback.\n\
                 [deepseek]\nkey = \"sk-test\"\nurl = \"{0}\"\n[glm]\nkey = \"sk-test\"\nurl = \"{0}\"\n",
                fake.url
            ),
        )
        .expect("providers.toml");

        let socket = root.join("daemon.sock");
        // SAFETY: as above, before anything opens a socket.
        unsafe { std::env::set_var("LETIBOT_SOCKET", &socket) };

        let mut cfg = Config::for_this_box(&worktree);
        cfg.dialect = Dialect::Qwen;
        cfg.seat = Seat::Leticode;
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
        cfg.http_retries = 0;
        cfg.context_window = Some(32_768);
        cfg.store = Some(root.join("sessions.db"));
        cfg.socket = socket.clone();
        cfg.session_id = "mcp-mode-on-a-child".into();

        let parts: &'static Parts = Box::leak(Box::new(
            Parts::load(&cfg).expect("a provider session opens on the byte vocabulary"),
        ));
        // The mode store `Parts::load` built is the one the test reads back, at `cfg.store_at()` with
        // XDG pointed at this temp root. Replacing it with a default drops those paths, and a point
        // set on a session would then live in memory only - never in the file this asserts on.

        let store = root.join("sessions.db");
        let registry = Registry::new();
        registry
            .create(cfg.session_id.clone(), "", Sessions::wiring(&cfg))
            .expect("a fresh registry takes the session");
        let daemon = Daemon::serve(registry.clone(), &socket).expect("the socket binds");
        // The record a joining bridge reads: without it `leticode_start` refuses to join.
        letibot_sessionlog::placement::write(&socket, "host").expect("the placement record");
        let worker_registry = registry.clone();
        let worker = std::thread::spawn(move || {
            let mut sessions = Sessions::open_first(parts, cfg, worker_registry)
                .expect("the daemon opens its first session");
            daemon.run(&mut sessions, |_, _| {});
            daemon.shutdown();
        });

        World {
            dir,
            worktree,
            store,
            registry,
            worker: Some(worker),
        }
    }
}

impl Drop for World {
    fn drop(&mut self) {
        self.registry.close();
        if let Some(w) = self.worker.take() {
            let _ = w.join();
        }
        let _ = &self.dir;
    }
}

/// Poll the PARENT's own transcript until one of its rows says `marker`. The parent's last message
/// is not what to wait for: its turn ends with the `task` call's answer and a settlement wake runs
/// after it, so by the time the child has parked the parent's last word is the next turn's.
fn settled_transcript(bridge: &Bridge, session: &str, marker: &str) -> Value {
    let deadline = Instant::now() + PATIENCE;
    loop {
        let rows = bridge
            .transcript(session, None, None, false)
            .unwrap_or_else(|e| panic!("reading {session}'s rows while waiting for {marker}: {e}"));
        if rows.to_string().contains(marker) {
            return rows;
        }
        assert!(
            Instant::now() < deadline,
            "waited {PATIENCE:?} for `{marker}` in {session}'s transcript; it says {rows}"
        );
        std::thread::sleep(Duration::from_millis(25));
    }
}

/// The child's id, from the store the daemon writes: the parent edge is what makes it a child, and
/// that id is what the operator reads off a head and aims the tools at.
fn child_of(store: &Path, parent: &str) -> String {
    let deadline = Instant::now() + PATIENCE;
    loop {
        let db = letibot_bridge::store::open_read(store, "session", None)
            .expect("opening the store to read the child");
        if let Ok(kids) = db.children_of(parent)
            && let Some(kid) = kids.first()
        {
            return kid.id.clone();
        }
        assert!(
            Instant::now() < deadline,
            "no child row for {parent} within {PATIENCE:?}"
        );
        std::thread::sleep(Duration::from_millis(25));
    }
}

/// Wait until the CHILD's own hub says it is quiet - the state the report is about: a subagent
/// sitting between turns, with a head looking at it and nothing running.
fn child_is_quiet(world: &World, child: &str) {
    let deadline = Instant::now() + PATIENCE;
    loop {
        if let Some(hub) = world.registry.get(child) {
            let quiet = hub.retained().iter().any(|e| match &e.event {
                SessionEvent::ActivityChanged { activity } => activity.is_quiet(),
                _ => false,
            });
            if quiet {
                // A beat for the serve loop to be back at its queue, not merely for the event to
                // have been published.
                std::thread::sleep(Duration::from_millis(250));
                return;
            }
        }
        assert!(
            Instant::now() < deadline,
            "the child {child} never said it was quiet"
        );
        std::thread::sleep(Duration::from_millis(25));
    }
}

#[test]
fn the_mode_and_model_tools_move_a_child_the_bridge_can_see() {
    let world = World::start();
    let bridge = Bridge::new();
    let tree = world.worktree.display().to_string();
    let started = bridge
        .start(
            &tree,
            BRIEF,
            None,
            "writes-allowed",
            None,
            Some(false),
            None,
        )
        .expect("the bridge starts a session");
    let session = started["session"]
        .as_str()
        .expect("a session id")
        .to_string();
    // The fixture's premise, checked before the tools are aimed: the child ran, answered, and its
    // parent has that answer in its own rows. `status` and `transcript` refuse a child (a bridge
    // reads only what it holds), so the parent is where the child's answer is visible.
    settled_transcript(&bridge, &session, CHILD_ANSWER);
    let child = child_of(&world.store, &session);
    child_is_quiet(&world, &child);
    let hub = world
        .registry
        .get(&child)
        .expect("the child is in the registry once its turn has ended");

    // 1. `leticode_mode`. A NARROWING needs no person, so the tool answers with its own `applied`
    // rather than waiting on a card - exactly as it does for a top-level session.
    let moved = bridge
        .set_mode(&child, "read-only")
        .expect("the mode tool moves a child the bridge can see");
    assert_eq!(
        moved["applied"], true,
        "the child's point did not move through the tool: {moved}"
    );
    // And the CHILD's own hub said it: the point moved on the thread that serves that session,
    // which is the half the bridge's `applied: true` cannot show on its own.
    assert!(
        hub.retained().iter().any(|e| matches!(
            &e.event,
            SessionEvent::Warning { code, detail, .. }
                if code == "mode_set" && detail.contains("read-only")
        )),
        "the child's own session never said the point moved: {:?}",
        hub.retained()
            .iter()
            .map(|e| e.event.clone())
            .collect::<Vec<_>>()
    );
    let rows = ModeStore::load(&world.store);
    assert_eq!(
        rows.session(&child).map(|(m, _)| m.name),
        Some("read-only"),
        "the child's own row does not say the point the tool set"
    );
    // The parent keeps its own point: the write is per session, and the line was aimed at the child.
    assert_ne!(
        rows.session(&session).map(|(m, _)| m.name),
        Some("read-only"),
        "a mode aimed at a child moved its parent too"
    );

    // 2. `leticode_model`. At base this never reached the daemon for a child at all, because it
    // asked for a session this bridge had started; now it goes through the child's own door, and
    // the head's wait is answered by the sentence the child's serve loop publishes.
    let switched = bridge
        .set_model(&child, "glm/glm-4.6", None)
        .expect("the model tool reaches a child the bridge can see");
    assert!(
        switched.to_string().contains("glm-4.6"),
        "the daemon's answer does not name the model it switched to: {switched}"
    );

    // And the child is still the live session it was: a mode line and a model line did not end it.
    assert!(
        !hub.is_closed(),
        "the child's hub closed under a mode and a model line"
    );
}
