//! `leticode_mode` on a RUNNING SUBAGENT, over a real daemon and a real seat.
//!
//! R402: a probe session started one subagent and the seat narrowed it. The ask reached the
//! daemon, but the child's own loop left `ModeConfirm` as a door a child does not own, so no
//! `ModeSettled` ever came back and the seat answered "the confirmation was put in front of the
//! session's heads and nobody answered within 120 seconds" — about the one move that asks nobody.
//! Narrowing a child applies, with `answer: nobody`, exactly as on a root; and nothing but that
//! child's own row is written: the project's standing point is `/mode` typed in a head to record.
//!
//! One test per binary: the fixture sets process-global variables before the daemon exists.

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use letibot_bridge::tools::Bridge;
use letibot_harnessd::config::{Config, ProviderConfig, Seat};
use letibot_harnessd::{Daemon, Dialect, Parts, Sessions};
use letibot_sessionlog::client::{HeadClient, Inbound, pump};
use letibot_sessionlog::protocol::{Caps, ServerFrame};
use letibot_sessionlog::registry::Registry;
use serde_json::{Value, json};
use std::sync::mpsc;

/// The parent's brief. The marker says WHICH turn ended, and its absence is what tells the fake
/// that a request is the CHILD's and not the parent's replaying the same `task` call.
const BRIEF: &str = "mode-child-brief-marker: start the audit";
const STARTED_ANSWER: &str = "mode-started-marker: holding the report until the audit answers";
/// The subtask the parent's `task` call hands the child, marker on the second line: `task`'s
/// result quotes the first into the parent, so only the child's request carries the marker.
const SUBTASK: &str = "read the code and report what is wrong\nmode-child-task-marker: the audit";
const CHILD_MARKER: &str = "mode-child-task-marker: the audit";
const CHILD_ANSWER: &str = "mode-child-answer-marker: three things are wrong";
/// How long the child's turn takes. Generous on purpose: it is what makes *the child is still
/// running* a state the seat's call stands in, which is the report's own situation.
const CHILD_TAKES: Duration = Duration::from_secs(10);
/// The ceiling on the narrowing. The bridge's own patience is 120 s, and the R402 failure is that
/// call waiting all of it; anything under this is the child answering its own door.
const NARROW_PATIENCE: Duration = Duration::from_secs(60);
/// Generous for everything else: a correct build produces each of these states in seconds.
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

/// A fake provider on loopback, routing by WHOSE request it is: the child's prompt carries the
/// marker, and a parent's turn never does. Each side has its own list, taken in order.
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
                // One thread per connection: the child's turn is ANSWERED SLOWLY, and a server that
                // took its connections one at a time would hold the socket the parent's next round
                // needs.
                let (line, body) = read_request(stream.try_clone().expect("clone the socket"));
                // `/props` is not a turn and takes no answer: a spawn asks for the parent's own
                // window, which is a fact about the spawn path and not about the model.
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

/// The answer a spawn's window question gets: the server's own `/props`.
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
                    "id": "call_mode_child",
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
    socket: PathBuf,
    registry: Arc<Registry>,
    worker: Option<std::thread::JoinHandle<()>>,
}

impl World {
    fn start() -> World {
        let dir = TempDir::new("child-mode");
        let root = dir.path().to_path_buf();
        std::fs::create_dir_all(root.join("config/letibot")).expect("config dir");
        // SAFETY: this binary runs one test, and the variables are set before the daemon, any
        // thread that reads config, or the bridge exists.
        unsafe {
            std::env::set_var("XDG_CONFIG_HOME", root.join("config"));
            std::env::set_var("XDG_DATA_HOME", root.join("data"));
            std::env::set_var("LETIBOT_STORE", root.join("sessions.db"));
            std::env::remove_var("DEEPSEEK_API_KEY");
            std::env::remove_var("GLM_API_KEY");
            std::env::remove_var("LETIBOT_MODE");
            std::env::remove_var("LETIBOT_SOCKET");
        }
        let worktree = root.join("worktree");
        std::fs::create_dir_all(&worktree).expect("worktree");
        // The parent's turns: the brief's `task` call, and the answer that ends the turn with the
        // child still running. The child's: one answer, said slowly.
        let fake = Fake::serve(
            vec![
                Answer::Call("task", json!({"prompt": SUBTASK})),
                Answer::Say(STARTED_ANSWER),
            ],
            vec![Answer::Say(CHILD_ANSWER)],
        );
        std::fs::write(
            root.join("config/letibot/providers.toml"),
            format!(
                "# Written by crates/bridge/tests/child_mode.rs: a fake on loopback.\n\
                 [deepseek]\nkey = \"sk-test\"\nurl = \"{}\"\n",
                fake.url
            ),
        )
        .expect("providers.toml");

        let socket = root.join("daemon.sock");
        // SAFETY: as above, before anything opens a socket.
        unsafe { std::env::set_var("LETIBOT_SOCKET", &socket) };

        let mut cfg = Config::for_this_box(&worktree);
        cfg.dialect = Dialect::Qwen;
        // `leticode`: unconfined, and it names `task`. The child re-seats to `coder` and inherits
        // this session's whole-host standing from its own row, which is what keeps the spawn from
        // asking for a confined backend this box may not have.
        cfg.seat = Seat::Leticode;
        cfg.allow_bash = false;
        // The byte vocabulary: a session whose turns go to a provider needs no GGUF.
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
        // A window, because a child is planned against one - a spawn with none is refused by name.
        cfg.context_window = Some(32_768);
        cfg.store = Some(root.join("sessions.db"));
        cfg.socket = socket.clone();
        cfg.session_id = "mcp-child-mode".into();

        let parts: &'static Parts = Box::leak(Box::new(
            Parts::load(&cfg).expect("a provider session opens on the byte vocabulary"),
        ));
        // The store over THIS test's own fresh db, so it starts empty and still writes. Not
        // `ModeStore::default()`, which holds no db at all: a move through it writes no row anywhere,
        // and the whole point below is WHICH row the narrowing leaves behind.
        *parts.mode_store.write().unwrap() =
            letibot_harnessd::modes::ModeStore::load(&root.join("sessions.db"));

        let registry = Registry::new();
        registry
            .create(cfg.session_id.clone(), "", Sessions::wiring(&cfg))
            .expect("a fresh registry takes the session");
        let daemon = Daemon::serve(registry.clone(), &socket).expect("the socket binds");
        // The record a joining bridge reads: without it the daemon is placed nowhere it can see.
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
            socket,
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

/// The child the parent started, from the store's own parent edge. That edge is what makes a child
/// this seat's: `leticode_mode` on a `…-sub-…` id is refused unless the store says which session
/// started it, and the session the report named is found the same way.
fn started_child(world: &World, parent: &str) -> String {
    let db = world.dir.path().join("sessions.db");
    let deadline = Instant::now() + PATIENCE;
    loop {
        let kids = letibot_tokencore::Store::open_reader(&db)
            .expect("the store opens for reading")
            .children_of(parent)
            .expect("the children of the session the bridge started");
        if let Some(kid) = kids.into_iter().next() {
            return kid.id;
        }
        assert!(
            Instant::now() < deadline,
            "{parent} never started a child: no row hangs off it in {db:?}"
        );
        std::thread::sleep(Duration::from_millis(25));
    }
}

#[test]
fn narrowing_a_running_subagent_applies_with_nobody_asked_and_writes_one_row() {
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
    let parent = started["session"]
        .as_str()
        .expect("a session id")
        .to_string();
    let child = started_child(&world, &parent);
    assert!(
        child.contains("-sub-"),
        "the session the store hangs off {parent} does not read like a subagent: {child}"
    );

    // A head that COULD answer a confirmation, attached to the child before the seat's call: the
    // narrowing must not put one in front of it, and this is what says none was raised.
    //
    // The child's store row lands while its harness is still OPENING, and the daemon adopts the
    // child into its registry only once the open has succeeded (harness/children.rs: open, then
    // adopt) - so a head that attaches the moment the store names the child is refused "no such
    // session" for that window. Attach until the child is really attachable: the claim this test
    // makes is that a head CAN be attached before the narrowing, not that the first frame is the
    // one that gets in.
    let deadline = Instant::now() + PATIENCE;
    let attached = loop {
        match HeadClient::attach(
            &world.socket,
            &child,
            0,
            "tui",
            "dead@lab2x1",
            Caps::default(),
        ) {
            Ok(pair) => break pair,
            Err(e) => {
                assert!(
                    Instant::now() < deadline,
                    "a person's head attaches to the child: {e}"
                );
                std::thread::sleep(Duration::from_millis(50));
            }
        }
    };
    let (_person, _hello, reader) = attached;
    let (tx, frames) = mpsc::channel();
    std::thread::spawn(move || pump(reader, tx));

    // The project's row as it stands BEFORE the seat's call. It is not empty — the parent's own
    // START wrote it — so the claim is exact rather than a bare "no row": the seat's narrowing
    // leaves the project's point and its moment alone.
    let before = letibot_harnessd::modes::ModeStore::load(&world.dir.path().join("sessions.db"));

    // The narrowing. It asks nobody — `answer: nobody` is the assertion that no confirmation was
    // raised — and it applies. The child is inside its turn, so the command is taken when that turn
    // releases the harness; what the R402 build could not do at all was answer it, and the seat's
    // call sat out the bridge's 120-second patience and said so.
    let began = Instant::now();
    let moved = bridge
        .set_mode(&child, "read-only")
        .unwrap_or_else(|e| panic!("narrowing a running subagent was refused: {e}"));
    let took = began.elapsed();
    assert!(
        took < NARROW_PATIENCE,
        "the seat waited {took:?} on a door its own subagent does not answer: {moved}"
    );
    assert_eq!(moved["session"], json!(child), "{moved}");
    assert_eq!(moved["applied"], json!(true), "{moved}");
    assert_eq!(
        moved["answer"],
        json!("nobody"),
        "a narrowing put a confirmation in front of somebody: {moved}"
    );
    assert_eq!(moved["mode"], json!("read-only"), "{moved}");
    assert_eq!(
        moved["scope"],
        json!("session"),
        "the answer says which point it moved: {moved}"
    );
    println!("narrowing `{child}` applied after {took:?}: {moved}");

    // And the store: one row, the child's. The project's standing point is what every LATER session
    // in this checkout opens at, and it is `/mode` typed in a head to write — the report's second
    // half is a seat's call moving it as a side effect.
    let rows = letibot_harnessd::modes::ModeStore::load(&world.dir.path().join("sessions.db"));
    assert_eq!(
        rows.session(&child).map(|(m, _)| m.name.to_string()),
        Some("read-only".to_string()),
        "the child's own row is what a resume reads back"
    );
    assert_eq!(
        rows.for_project(&world.worktree).name,
        before.for_project(&world.worktree).name,
        "a seat narrowed ONE running child and the project's standing point moved with it"
    );
    assert_eq!(
        rows.project_set_at(&world.worktree),
        before.project_set_at(&world.worktree),
        "a seat narrowed ONE running child and rewrote the project's row: {:?} vs {:?}",
        before.project_set_at(&world.worktree),
        rows.project_set_at(&world.worktree)
    );
    assert!(
        rows.session(&parent).map(|(m, _)| m.name) != Some("read-only"),
        "the parent's point moved too — the ask was answered by the wrong session: {:?}",
        rows.session(&parent)
    );

    // Nothing was put in front of the deciding head while all of that happened.
    let mut card = None;
    while let Ok(Inbound::Frame(f)) = frames.recv_timeout(Duration::from_millis(250)) {
        if let ServerFrame::ModeConfirm { name, .. } = f {
            card = Some(name);
            break;
        }
    }
    assert!(
        card.is_none(),
        "a seat narrowing one subagent put a confirmation in front of a deciding head: {card:?}"
    );
}
