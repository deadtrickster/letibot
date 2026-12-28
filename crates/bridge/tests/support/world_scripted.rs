//! A real daemon in this process over a SCRIPTED fake provider, for the head-api tests. The
//! provider answers each round from a queue, so a test can script a tool call, a question, a
//! held stream or an answer after a card. The socket sits at the standard keyed rundir path so
//! the head-api server finds it the way it finds every daemon's; [`short_rundir`] keeps that path
//! bindable under any temp dir.
#![allow(dead_code)]

use std::collections::VecDeque;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex};

use letibot_harnessd::config::{Config, ProviderConfig, Seat, SpillStorage};
use letibot_harnessd::{Daemon, Dialect, Parts, Sessions};
use letibot_sessionlog::registry::Registry;
use letibot_tokencore::store::Store;
use serde_json::{Value, json};

/// A gate one scripted answer waits on: the test holds a stream open, or releases the rest of it.
#[derive(Clone, Default)]
pub struct Gate(Arc<(Mutex<bool>, Condvar)>);

impl Gate {
    pub fn new() -> Gate {
        Gate(Arc::new((Mutex::new(false), Condvar::new())))
    }

    pub fn release(&self) {
        let (open, bell) = &*self.0;
        *open.lock().unwrap_or_else(|e| e.into_inner()) = true;
        bell.notify_all();
    }

    pub fn wait(&self) {
        let (open, bell) = &*self.0;
        let mut open = open.lock().unwrap_or_else(|e| e.into_inner());
        while !*open {
            open = bell.wait(open).unwrap_or_else(|e| e.into_inner());
        }
    }
}

/// One model round's answer.
#[derive(Clone)]
pub enum Script {
    /// A plain text answer, then `[DONE]`.
    Text(String),
    /// Raw SSE chunks, each a `data: {json}` line, then `[DONE]`.
    Chunks(Vec<Value>),
    /// One tool call, finish_reason `tool_calls`.
    ToolCall {
        id: String,
        name: String,
        arguments: Value,
    },
    /// Send the first delta, wait on the gate, then send the rest. The turn stays in its round
    /// while the gate is shut, which is what makes mid-turn disconnect and `/stop` observable.
    HoldAfterFirst {
        first: String,
        rest: Vec<Value>,
        gate: Gate,
    },
    /// Refuse the request outright with `status` and `body`.
    Fail { status: u16, body: String },
    /// Hold the connection open and say nothing until the gate opens - a model endpoint
    /// that never answers.
    Silent(Gate),
}

/// A directory that removes itself.
pub struct TempDir(PathBuf);

impl TempDir {
    pub fn new(tag: &str) -> TempDir {
        let n = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let path = letibot_sessionlog::testing::scratch_root()
            .join(format!("letibot-head-api-{tag}-{}-{n}", std::process::id()));
        std::fs::create_dir_all(&path).expect("temp dir");
        TempDir(path)
    }

    pub fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// The scripted fake provider on loopback: one answer per request, every request body kept.
pub struct Fake {
    pub url: String,
    port: u16,
    stop: Arc<std::sync::atomic::AtomicBool>,
    seen: Arc<Mutex<Vec<String>>>,
    script: Arc<Mutex<VecDeque<Script>>>,
}

impl Drop for Fake {
    fn drop(&mut self) {
        self.stop.store(true, std::sync::atomic::Ordering::SeqCst);
        let _ = TcpStream::connect(("127.0.0.1", self.port));
    }
}

impl Fake {
    fn serve(script: Vec<Script>) -> Fake {
        let listener = TcpListener::bind("127.0.0.1:0").expect("a loopback port");
        let port = listener.local_addr().unwrap().port();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let script = Arc::new(Mutex::new(VecDeque::from(script)));
        let (rec, queue) = (seen.clone(), script.clone());
        let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let stopped = stop.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                if stopped.load(std::sync::atomic::Ordering::SeqCst) {
                    return;
                }
                let body = read_request(stream.try_clone().expect("clone the socket"));
                rec.lock().unwrap_or_else(|e| e.into_inner()).push(body);
                let next = queue
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .pop_front()
                    .unwrap_or_else(|| Script::Text("no-script-answer".into()));
                let _ = answer(stream, next);
            }
        });
        Fake {
            url: format!("http://127.0.0.1:{port}/v1/chat/completions"),
            port,
            stop,
            seen,
            script,
        }
    }

    pub fn requests(&self) -> Vec<String> {
        self.seen.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    pub fn push(&self, s: Script) {
        self.script
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push_back(s);
    }
}

fn read_request(mut s: TcpStream) -> String {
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
    match head_end {
        Some(at) => String::from_utf8_lossy(&acc[at + 4..]).into_owned(),
        None => String::from_utf8_lossy(&acc).into_owned(),
    }
}

fn sse_chunks(chunks: &[Value]) -> String {
    let mut body = String::new();
    for chunk in chunks {
        body.push_str(&format!("data: {chunk}\n\n"));
    }
    body.push_str("data: [DONE]\n\n");
    body
}

fn finish(chunks: &mut Vec<Value>, reason: &str) {
    chunks.push(json!({"choices":[{"delta":{},"finish_reason":reason}]}));
    chunks.push(json!({"choices":[],"usage":{"prompt_tokens":50,"completion_tokens":9}}));
}

fn answer(mut stream: TcpStream, script: Script) -> std::io::Result<()> {
    match script {
        Script::Text(text) => {
            let mut chunks = vec![json!({"choices":[{"delta":{"content": text}}]})];
            finish(&mut chunks, "stop");
            let body = sse_chunks(&chunks);
            write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            )?;
            stream.flush()
        }
        Script::Chunks(chunks) => {
            let body = sse_chunks(&chunks);
            write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            )?;
            stream.flush()
        }
        Script::ToolCall {
            id,
            name,
            arguments,
        } => {
            let mut chunks = vec![json!({"choices":[{"delta":{"tool_calls":[{
                "index": 0,
                "id": id,
                "function": { "name": name, "arguments": arguments.to_string() },
            }]}}]})];
            finish(&mut chunks, "tool_calls");
            let body = sse_chunks(&chunks);
            write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            )?;
            stream.flush()
        }
        Script::HoldAfterFirst { first, rest, gate } => {
            write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n"
            )?;
            stream.flush()?;
            let one = format!(
                "data: {}\n\n",
                json!({"choices":[{"delta":{"content": first}}]})
            );
            write!(stream, "{:X}\r\n{one}\r\n", one.len())?;
            stream.flush()?;
            gate.wait();
            let mut tail = String::new();
            for chunk in &rest {
                tail.push_str(&format!("data: {chunk}\n\n"));
            }
            tail.push_str("data: [DONE]\n\n");
            let _ = write!(stream, "{:X}\r\n{tail}\r\n0\r\n\r\n", tail.len());
            stream.flush()
        }
        Script::Fail { status, body } => {
            write!(
                stream,
                "HTTP/1.1 {status} Error\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            )?;
            stream.flush()
        }
        Script::Silent(gate) => {
            gate.wait();
            Ok(())
        }
    }
}

/// `<root>/run/letibot`, reached through a short link when a socket in it would not fit
/// `sun_path`. The room asked for is the longest name a daemon binds there: `<key>-peer.sock`.
fn short_rundir(root: &Path) -> PathBuf {
    let head = format!("letibot/{}.sock", letibot_bridge::daemon::key(root));
    let longest = letibot_sessionlog::server::peer_socket_path(Path::new(&head));
    letibot_sessionlog::testing::socket_path(&root.join("run"), &longest.to_string_lossy())
        .parent()
        .expect("the socket is in a directory")
        .to_path_buf()
}

/// The daemon, the fake provider, the store and the paths they share.
pub struct World {
    pub dir: TempDir,
    pub worktree: PathBuf,
    pub socket: PathBuf,
    pub store_path: PathBuf,
    pub rundir: PathBuf,
    pub session: String,
    pub registry: Arc<Registry>,
    pub fake: Fake,
    /// The `permission` ruleset the session started with, so a `restart` opens the same one.
    rules: letibot_tools::permission::Ruleset,
    /// The inline cap this world's daemon spills over, when the test asked for one.
    spill_inline: Option<usize>,
    worker: Option<std::thread::JoinHandle<()>>,
    /// What a test started against this world and must end before the daemon does.
    teardown: Mutex<Vec<Box<dyn FnOnce() + Send>>>,
}

impl World {
    pub fn start(tag: &str, script: Vec<Script>) -> World {
        World::start_with(tag, script, None, Vec::new(), None, "")
    }

    /// The same, with extra lines in the `providers.toml` it writes. `{url}` in them is this
    /// world's fake, so a test can declare a second door: one whose window is smaller than the
    /// conversation, to watch a switch refuse itself before anything moves.
    pub fn start_with_providers(tag: &str, script: Vec<Script>, providers: &str) -> World {
        World::start_with(tag, script, None, Vec::new(), None, providers)
    }

    /// The same, over a session whose `permission` ruleset starts as `rules`. A test whose tool
    /// call must RUN - a file edit whose diff the head renders - needs an `allow` rule: with no
    /// rule at all the call raises a permission card and the stream ends there.
    pub fn start_with_rules(
        tag: &str,
        script: Vec<Script>,
        rules: letibot_tools::permission::Ruleset,
    ) -> World {
        World::start_with(tag, script, None, rules, None, "")
    }

    /// The same, over a store that already holds `seat`'s board: the daemon's first idle
    /// pass relays its operator question onto the main session as a `seat-ask:` card
    /// (`seat_asks`), whose answer settles the row where it was asked.
    pub fn start_with_seat_board(
        tag: &str,
        script: Vec<Script>,
        seat: &str,
        todos: Vec<letibot_tokencore::store::TodoItem>,
    ) -> World {
        World::start_with(tag, script, Some((seat, todos)), Vec::new(), None, "")
    }

    /// The same world with a low inline cap on tool results, so a large output SPILLS: the row
    /// carries a seam and the whole text goes to the project's spill directory on disk — the
    /// directory the real daemon's `for_the_daemon` uses — where a reader outside the daemon
    /// (`read_spill`, the head-api tool route) can find it.
    pub fn start_with_spill_cap(tag: &str, script: Vec<Script>, inline_bytes: usize) -> World {
        World::start_with(tag, script, None, Vec::new(), Some(inline_bytes), "")
    }

    fn start_with(
        tag: &str,
        script: Vec<Script>,
        seat_board: Option<(&str, Vec<letibot_tokencore::store::TodoItem>)>,
        rules: letibot_tools::permission::Ruleset,
        spill_inline: Option<usize>,
        providers: &str,
    ) -> World {
        let dir = TempDir::new(tag);
        let root = dir.path().to_path_buf();
        std::fs::create_dir_all(root.join("config/letibot")).expect("config dir");
        std::fs::create_dir_all(root.join("run/letibot")).expect("rundir");
        let rundir = short_rundir(&root);
        // Every door's key variable is named `*_API_KEY` (preset `key_env` and `alt_envs` alike).
        // A scripted world knows no door but the one it writes: a key from the runner's shell would
        // add that door to the daemon's picker, and the golden of that list along with it.
        let keys: Vec<String> = std::env::vars_os()
            .map(|(k, _)| k.to_string_lossy().to_string())
            .filter(|k| k.contains("API_KEY"))
            .collect();
        // SAFETY: tests in this binary hold one lock and this runs before any thread reads env.
        unsafe {
            std::env::set_var("XDG_CONFIG_HOME", root.join("config"));
            std::env::set_var("XDG_DATA_HOME", root.join("data"));
            std::env::set_var("XDG_RUNTIME_DIR", rundir.parent().expect("its base"));
            std::env::set_var("LETIBOT_STORE", root.join("sessions.db"));
            for k in keys {
                std::env::remove_var(&k);
            }
            std::env::remove_var("LETIBOT_MODE");
        }
        let worktree = root.join("worktree");
        std::fs::create_dir_all(&worktree).expect("worktree");
        let fake = Fake::serve(script);
        std::fs::write(
            root.join("config/letibot/providers.toml"),
            format!(
                "# Written by crates/bridge/tests/support/world_scripted.rs: a fake on loopback.\n\
                 [glm]\nkey = \"sk-test\"\nurl = \"{url}\"\n{}",
                providers.replace("{url}", &fake.url),
                url = fake.url,
            ),
        )
        .expect("providers.toml");
        let hosts = root.join("config/letibot/hosts.toml");
        std::fs::write(
            &hosts,
            "[host.lab2x1]\nhostname = \"lab2x1\"\n\n[host.lab3x1]\nhostname = \"lab3x1\"\n",
        )
        .expect("hosts.toml");
        // SAFETY: tests in this binary hold one lock and this runs before any thread reads env.
        unsafe {
            std::env::set_var("LETIBOT_HOSTS", &hosts);
        }
        let socket = rundir.join(format!("{}.sock", letibot_bridge::daemon::key(&worktree)));
        // SAFETY: as above. The hash is taken from the folder as given, and `daemon::resolve`
        // canonicalises the path first, so a bridge that resolves this folder would look for
        // another socket and start a real daemon; `$LETIBOT_SOCKET` is the override that names it.
        unsafe { std::env::set_var("LETIBOT_SOCKET", &socket) };
        let store_path = root.join("sessions.db");
        let session = format!("s-head-{tag}");
        // The seat's board before the daemon opens, as the bridge's `todo_write` leaves it in the
        // store; the daemon then opens the same file.
        if let Some((seat, todos)) = seat_board {
            Store::open(&store_path)
                .expect("the store, as a first start makes it")
                .put_seat_todos(seat, &todos)
                .expect("the seat's board");
        }
        let registry = Registry::new();
        let cfg = world_cfg(
            &worktree,
            &socket,
            &store_path,
            &session,
            &rules,
            spill_inline,
        );
        registry
            .create(session.clone(), "", Sessions::wiring(&cfg))
            .expect("a fresh registry takes the session");
        // What is on disk, so `ResumeSession` finds a stored session and `briefs` lists it as
        // stored rather than live - what harnessd's own `cli` sets on a daemon with a store.
        let cfg = world_cfg(
            &worktree,
            &socket,
            &store_path,
            &session,
            &rules,
            spill_inline,
        );
        if let Some(src) = letibot_harnessd::sessions::StoreSessions::open(&cfg) {
            // The row source too, because that is what harnessd's `cli` sets: a `Peek` of a session
            // the daemon is not holding answers from the store's ROWS, not only from the listing.
            registry.set_row_source(src.clone());
            registry.set_source(src);
        }
        let daemon = Daemon::serve(registry.clone(), &socket).expect("the socket binds");
        letibot_sessionlog::placement::write(&socket, "host").expect("the placement record");
        let worker_registry = registry.clone();
        let cfg = world_cfg(
            &worktree,
            &socket,
            &store_path,
            &session,
            &rules,
            spill_inline,
        );
        let worker = std::thread::spawn(move || {
            let parts: &'static Parts = Box::leak(Box::new(
                Parts::load(&cfg).expect("a provider session opens on the byte vocabulary"),
            ));
            *parts.mode_store.write().unwrap() = letibot_harnessd::modes::ModeStore::default();
            let mut sessions = Sessions::open_first(parts, cfg, worker_registry)
                .expect("the daemon opens a session");
            daemon.run(&mut sessions, |_, _| {});
            daemon.shutdown();
        });
        World {
            dir,
            worktree,
            socket,
            store_path,
            rundir,
            session,
            registry,
            fake,
            rules,
            spill_inline,
            worker: Some(worker),
            teardown: Mutex::new(Vec::new()),
        }
    }

    /// Stop the daemon and start a fresh one over the same store and socket: the restart a
    /// persisted session fact has to survive.
    pub fn restart(&mut self) {
        // SAFETY: under the binary's env lock, which every test in it holds for its whole run.
        unsafe { std::env::set_var("LETIBOT_SOCKET", &self.socket) };
        self.registry.close();
        if let Some(w) = self.worker.take() {
            let _ = w.join();
        }
        self.registry.release();
        let _ = std::fs::remove_file(&self.socket);
        let registry = Registry::new();
        let cfg = world_cfg(
            &self.worktree,
            &self.socket,
            &self.store_path,
            &self.session,
            &self.rules,
            self.spill_inline,
        );
        registry
            .create(self.session.clone(), "", Sessions::wiring(&cfg))
            .expect("a fresh registry takes the session");
        if let Some(src) = letibot_harnessd::sessions::StoreSessions::open(&cfg) {
            registry.set_row_source(src.clone());
            registry.set_source(src);
        }
        let daemon = Daemon::serve(registry.clone(), &self.socket).expect("the socket binds");
        let _ = letibot_sessionlog::placement::write(&self.socket, "host");
        let worker_registry = registry.clone();
        let worker = std::thread::spawn(move || {
            let parts: &'static Parts = Box::leak(Box::new(
                Parts::load(&cfg).expect("a provider session opens on the byte vocabulary"),
            ));
            *parts.mode_store.write().unwrap() = letibot_harnessd::modes::ModeStore::default();
            let mut sessions = Sessions::open_first(parts, cfg, worker_registry)
                .expect("the daemon opens a session");
            daemon.run(&mut sessions, |_, _| {});
            daemon.shutdown();
        });
        self.registry = registry;
        self.worker = Some(worker);
    }

    /// Run `f` when this world is dropped, before its daemon stops.
    pub fn on_drop(&self, f: impl FnOnce() + Send + 'static) {
        self.teardown
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(Box::new(f));
    }

    pub fn worktree(&self) -> String {
        self.worktree.display().to_string()
    }
}

fn world_cfg(
    worktree: &Path,
    socket: &Path,
    store: &Path,
    session: &str,
    rules: &letibot_tools::permission::Ruleset,
    spill_inline: Option<usize>,
) -> Config {
    let mut cfg = Config::for_this_box(worktree);
    cfg.dialect = Dialect::Qwen;
    cfg.seat = Seat::Leticode;
    cfg.unconfined = true;
    cfg.allow_bash = false;
    cfg.vocab_gguf = None;
    cfg.provider = Some(ProviderConfig {
        name: "glm".into(),
        model: None,
        api_key: None,
        thinking: false,
    });
    cfg.web_search = None;
    cfg.permission = rules.clone();
    cfg.http_retries = 0;
    cfg.context_window = Some(32_768);
    cfg.store = Some(store.to_path_buf());
    cfg.socket = socket.to_path_buf();
    cfg.session_id = session.to_string();
    // `for_this_box` keeps spills in memory; the daemon a real session runs on spills into the
    // box's data directory. A test that reads a spill file needs that same directory.
    if let Some(data) = letibot_paths::data_dir() {
        cfg.spill_storage = SpillStorage::Dir(data.join(letibot_tools::spill::SPILLS_DIR));
    }
    if let Some(bytes) = spill_inline {
        cfg.spill.bytes = Some(bytes);
    }
    cfg
}

impl Drop for World {
    fn drop(&mut self) {
        let teardown =
            std::mem::take(&mut *self.teardown.lock().unwrap_or_else(|e| e.into_inner()));
        for f in teardown {
            f();
        }
        self.registry.close();
        if let Some(w) = self.worker.take() {
            let _ = w.join();
        }
        // A daemon in this process never exits, so its sessions, store and threads go only here.
        self.registry.release();
        // `short_rundir`'s link, when it made one; a real `run` goes with the world's directory.
        if let Some(run) = self.rundir.parent()
            && run.is_symlink()
        {
            let _ = std::fs::remove_file(run);
        }
    }
}
