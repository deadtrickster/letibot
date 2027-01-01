//! A daemon with nothing to say must not burn a core. Stopped sessions once spun because
//! `Sessions::dispatch` handed the `Interrupt` to the thread that owns the session, itself.
//! CPU is `getrusage(RUSAGE_SELF)`; one test per binary, windows open on a condition, not a clock.

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use letibot_bridge::tools::Bridge;
use letibot_harnessd::config::{Config, ProviderConfig, Seat};
use letibot_harnessd::{Daemon, Dialect, Parts, Sessions};
use letibot_sessionlog::registry::Registry;
use serde_json::json;

/// The brief the first session is started with - the marker is how the test knows the turn it
/// waited for is the one the model answered.
const BRIEF: &str = "brief-marker: a daemon with nothing to do";
const ANSWER: &str = "answer-marker: done";

/// Generous on purpose: every wait here is for something a correct build produces in
/// milliseconds, and the assertion is what happened, not how fast.
const PATIENCE: Duration = Duration::from_secs(60);

/// How long each phase is measured over: long enough that a full core shows as seconds, not
/// rounding. Seven windows are 21 s of sleep, each opened by two settles of at least [`cpu::SPAN`]
/// around a [`TICK`], so 56 s is the floor.
const WINDOW: Duration = Duration::from_secs(3);

/// Longer than the daemon's idle tick (`plugins::POLL_EVERY`, 2 s), so whatever a tick starts has
/// started before the second settle.
const TICK: Duration = Duration::from_secs(3);

/// What counts as idle. A spinning session thread spends about WINDOW of CPU; a waiting
/// daemon spends a few milliseconds, its accept loop polling every 20 ms. A tenth of the window
/// is the line between *asleep* and *working*, and it is far from both.
fn idle_budget() -> Duration {
    WINDOW / 10
}

/// The instrument: this process's own `utime + stime`, and the settle that opens a window on a
/// condition rather than on a clock. See [`cpu`] and its own doc for the two numbers this file
/// was measured with.
#[path = "support/cpu.rs"]
mod cpu;

/// A directory that removes itself - a test that leaks a store per run fills the disk, and the
/// run that finds out is not this one.
struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> TempDir {
        let n = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let path = letibot_sessionlog::testing::scratch_root()
            .join(format!("letibot-nospin-{tag}-{}-{n}", std::process::id()));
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

// ---------------------------------------------------------------------------
// The CPU clock
// ---------------------------------------------------------------------------

/// How much CPU this process burns while nothing is asked of it, once it has stopped being
/// busy - [`WINDOW`] of wall clock, with the rate asserted against [`idle_budget`]. Two numbers
/// are reported: how long it took to go quiet (the box's) and what it then spent (the daemon's).
fn assert_idle(what: &str) -> Duration {
    // Settle, wait out one idle tick, settle again: work a tick starts (the built-in panes'
    // compile after a head attaches) is the daemon's one-off, not a loop, and must not land in
    // the window.
    cpu::wait_until_idle(what);
    std::thread::sleep(TICK);
    let settled = cpu::wait_until_idle(what);
    let before = cpu::this_process();
    std::thread::sleep(WINDOW);
    let spent = cpu::this_process().saturating_sub(before);
    println!("  {what}: {spent:?} of CPU over {WINDOW:?} (quiet after {settled:?})");
    let budget = idle_budget();
    assert!(
        spent < budget,
        "{what}: the process spent {spent:?} of CPU over a {WINDOW:?} window with nothing to do \
         (the budget is {budget:?}), having already been quiet for one {:?} span {settled:?} after \
         the last thing it was asked to do. That is a session thread looping rather than \
         blocking: `court_main` takes a command off its session's queue and dispatches it, so a \
         dispatch path that puts the command back on that same queue takes it again at once, for \
         ever.",
        cpu::SPAN,
    );
    spent
}

// ---------------------------------------------------------------------------
// The model: a loopback server answering the provider's own frames
// ---------------------------------------------------------------------------

/// A fake provider on a loopback port, saying [`ANSWER`] to everything.
struct Fake {
    url: String,
}

impl Fake {
    fn serve() -> Fake {
        let listener = TcpListener::bind("127.0.0.1:0").expect("a loopback port");
        let port = listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(stream) = stream else {
                    return;
                };
                let _ = read_request(stream.try_clone().expect("clone the socket"));
                let _ = write_sse(stream);
            }
        });
        Fake {
            url: format!("http://127.0.0.1:{port}/v1/chat/completions"),
        }
    }
}

/// Drain one HTTP request, so the provider's own reader does not see a half-sent body.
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

/// The provider's frames: one delta, a finish reason, the usage block, and `[DONE]`.
fn write_sse(mut stream: TcpStream) -> std::io::Result<()> {
    let body = format!(
        "data: {}\n\ndata: {}\n\ndata: {}\n\ndata: [DONE]\n\n",
        json!({"choices":[{"delta":{"content": ANSWER}}]}),
        json!({"choices":[{"delta":{},"finish_reason":"stop"}]}),
        json!({"choices":[],"usage":{"prompt_tokens": 50,"completion_tokens": 9}}),
    );
    write!(
        stream,
        "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )?;
    stream.flush()
}

// ---------------------------------------------------------------------------
// The daemon, and the worktree it serves
// ---------------------------------------------------------------------------

/// A git repository with one commit - the bridge resolves a daemon by the workspace's hash, and
/// `workspace_of` asks git for the toplevel.
fn a_repository(at: &Path) {
    let run = |args: &[&str]| {
        let out = letibot_tools::testing::git(at)
            .args(args)
            .output()
            .expect("git runs");
        assert!(
            out.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    };
    run(&["init", "-q", "--initial-branch=main"]);
    std::fs::write(at.join("README.md"), "the base\n").expect("write");
    run(&["add", "."]);
    run(&["commit", "-q", "-m", "the base commit"]);
}

/// The daemon, the fake model and the config they share.
struct World {
    dir: TempDir,
    worktree: PathBuf,
    socket: PathBuf,
    registry: Arc<Registry>,
    worker: Option<std::thread::JoinHandle<()>>,
}

impl World {
    fn start() -> World {
        let dir = TempDir::new("e2e");
        let root = dir.path();
        // Nothing of the operator's may reach this session: a key in their `providers.toml`
        // would decide what answers, a mode row in their store the approval point, and the
        // models catalogue in their `~/.cache` what a turn COSTS. All three are pointed at scratch.
        std::fs::create_dir_all(root.join("config/letibot")).expect("config dir");
        // SAFETY: this test binary runs one test, and the variables are set before the
        // daemon, any thread that reads config, or the bridge exists.
        unsafe {
            std::env::set_var("HOME", root);
            std::env::set_var("XDG_CONFIG_HOME", root.join("config"));
            std::env::set_var("XDG_CACHE_HOME", root.join("cache"));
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
        a_repository(&worktree);
        // An empty catalogue: the models table is the host's cache unless it is a fixture.
        std::fs::create_dir_all(root.join("cache/letibot")).expect("cache dir");
        std::fs::write(root.join("cache/letibot/models.json"), "{}").expect("models.json");

        let fake = Fake::serve();
        std::fs::write(
            root.join("config/letibot/providers.toml"),
            format!(
                "# Written by crates/bridge/tests/no_spin.rs — a fake on loopback.\n\
                 [deepseek]\nkey = \"sk-test\"\nurl = \"{}\"\n",
                fake.url
            ),
        )
        .expect("providers.toml");

        let socket = root.join("daemon.sock");
        // The bridge finds a folder's daemon by the workspace's hash, so `$LETIBOT_SOCKET`
        // names this one - the same override the shell honours, and the only way a test can
        // be sure it is talking to the socket it started.
        unsafe { std::env::set_var("LETIBOT_SOCKET", &socket) };

        let mut cfg = Config::for_this_box(&worktree);
        cfg.dialect = Dialect::Qwen;
        cfg.seat = Seat::Leticode;
        cfg.allow_bash = true;
        // The byte vocabulary: a session whose turns go to a provider needs no GGUF, which
        // is what keeps llama.cpp - and every model file on this box - out of this test.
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
        // Room for the review queue's own prompt (~31k tokens): at 32k every reopen of that
        // session ran two folds that could not succeed, inside whichever window it landed in.
        cfg.context_window = Some(131_072);
        cfg.store = Some(root.join("sessions.db"));
        cfg.socket = socket.clone();
        cfg.session_id = "nospin-daemon-session".into();

        let parts: &'static Parts = Box::leak(Box::new(
            Parts::load(&cfg).expect("a provider session opens on the byte vocabulary"),
        ));
        // The operator's per-project mode rows are not this test's business.
        *parts.mode_store.write().unwrap() = letibot_harnessd::modes::ModeStore::default();

        let session = cfg.session_id.clone();
        let registry = Registry::new();
        registry
            .create(session.clone(), "", Sessions::wiring(&cfg))
            .expect("a fresh registry takes the session");
        // Bound HERE rather than on the worker thread: the bridge decides whether to start a
        // daemon by connecting, and a socket that appears a moment later would be a race
        // between the test's first `start` and its own fixture.
        let daemon = Daemon::serve(registry.clone(), &socket).expect("the socket binds");
        // Where this daemon's tools run, as harnessd writes it at its own start - the
        // fixture's job because the fixture is the daemon: without the record, a `leticode_start`
        // asking for this box refuses to join a daemon it cannot place (`daemon::ensure`).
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

    /// One session the field's way: `leticode_start` with a brief, and the turn it runs
    /// waited for by its answer - so the session a phase stops has really turned.
    fn a_session(&self, bridge: &Bridge, worktree: &str) -> String {
        let started = bridge
            .start(
                worktree,
                BRIEF,
                Some("deepseek/deepseek-chat"),
                "writes-allowed",
                // The daemon this world builds is on this box, and its record says so
                // (`crates/bridge/tests/end_to_end.rs`'s fixture writes one the same way).
                None,
                Some(false),
                None,
            )
            .expect("the bridge starts a session");
        let session = started["session"]
            .as_str()
            .expect("a session id")
            .to_string();
        self.until(bridge, &session, "the brief's turn to end", |v| {
            v["state"].as_str() == Some("idle")
                && v["last_message"]
                    .as_str()
                    .unwrap_or_default()
                    .contains(ANSWER)
        });
        session
    }

    /// Wait for the daemon to reopen its review queue's session after a stop. The review pass
    /// does that on its own 30 s clock, and an open is work: left to chance it landed inside
    /// whichever window was being measured.
    fn reopened(&self, session: &str) {
        let deadline = Instant::now() + PATIENCE;
        for (gone, what) in [(true, "closed"), (false, "reopened")] {
            while self.registry.get(session).is_none() != gone {
                assert!(
                    Instant::now() < deadline,
                    "waited {PATIENCE:?} for the review queue's session to be {what}"
                );
                std::thread::sleep(Duration::from_millis(25));
            }
        }
    }

    /// Poll `status` until it says what we are waiting for, or the patience runs out.
    fn until(
        &self,
        bridge: &Bridge,
        session: &str,
        what: &str,
        ready: impl Fn(&serde_json::Value) -> bool,
    ) -> serde_json::Value {
        let deadline = Instant::now() + PATIENCE;
        loop {
            let last = bridge
                .status(session)
                .unwrap_or_else(|e| panic!("status failed while waiting for {what}: {e}"));
            if ready(&last) {
                return last;
            }
            assert!(
                Instant::now() < deadline,
                "waited {PATIENCE:?} for {what}; the session says {last}"
            );
            std::thread::sleep(Duration::from_millis(25));
        }
    }
}

impl Drop for World {
    fn drop(&mut self) {
        // The registry's close is what ends `Daemon::run`, so this is the orderly stop and
        // not a kill: every head wakes with Closed and the last turn's rows are written.
        self.registry.close();
        if let Some(w) = self.worker.take() {
            let _ = w.join();
        }
        let _ = &self.dir;
    }
}

// ---------------------------------------------------------------------------
// The run
// ---------------------------------------------------------------------------

/// Four shapes the field produced, and the CPU each of them burns. One test rather than four,
/// because the measurement is the whole process's and two of these running beside each other
/// would be measuring one another.
#[test]
fn a_daemon_with_nothing_to_do_does_not_burn_a_core() {
    // The daemon this test measures runs commands, so a delegated cgroup v2 subtree (on macOS,
    // its process groups) is the apparatus it needs. Absent apparatus is not a failed assertion
    // (AGENTS.md), so it is announced and skipped; the merge gate has it.
    let Some(_) = letibot_tokencore::apparatus::present(
        "a process-lifetime tree (cgroup v2; process groups on macOS)",
        letibot_tools::host_tree().is_ok(),
    ) else {
        return;
    };
    let world = World::start();
    assert!(
        letibot_sessionlog::client::HeadClient::attach(
            &world.socket,
            "nospin-daemon-session",
            0,
            "remote",
            "probe",
            Default::default(),
        )
        .is_ok(),
        "the daemon must be serving before the bridge is asked to start anything"
    );
    let bridge = Bridge::new();
    let worktree = world.worktree.display().to_string();

    // --- 1. a daemon nobody has attached to --------------------------------
    // The first session, and the review queue's, are both courts already, so this phase would
    // catch a spin with no head in it. `quiet after` below is the box's number, not the daemon's.
    let cold = assert_idle("a fresh daemon with no head");

    // --- 2. a session stopped after a turn ---------------------------------
    // The field's shape exactly: `leticode_start`, a turn, `leticode_stop`.
    let first = world.a_session(&bridge, &worktree);
    bridge.stop(&first).expect("the bridge stops the session");
    // The head's detach reaches the daemon on its own connection's thread, and ending a session
    // is work - so the settle, not a fixed pause, is what says it is over.
    let stopped = assert_idle("a session stopped after a turn");

    // --- 3. two sessions, ONE of them stopped ------------------------------
    // The 200% observation: a daemon holding two sessions spun on two cores. The stopped one
    // must cost nothing beside a running one, and then neither may cost anything.
    let second = world.a_session(&bridge, &worktree);
    let one_of_two = assert_idle("one of two sessions stopped, the other held by a head");
    bridge.stop(&second).expect("the second session stops too");
    let two_stopped = assert_idle("both sessions of the daemon stopped");

    // --- 4. the same stop again -------------------------------------------
    // The bridge no longer holds the session, so this is the refusal - and a refused stop is a
    // path the field took too (a package stopping its own session twice).
    let again = bridge.stop(&first);
    assert!(again.is_err(), "the bridge no longer holds it: {again:?}");
    let twice = assert_idle("a second stop of the same session");

    // --- 5. a stop of a session that never ran a turn ----------------------
    // The review queue's session: the daemon opens it on its first idle pass and it stays
    // idle until a row arrives, which on this workspace is never.
    let held = bridge
        .attach(&worktree, "gatekeeper", false)
        .expect("the review queue's session is a session a head can drive");
    let idle_session = held["session"].as_str().expect("a session id").to_string();
    bridge
        .stop(&idle_session)
        .expect("a session with nothing running is stopped like any other");
    world.reopened(&idle_session);
    let idle = assert_idle("a stop of a session that never ran a turn");

    // And the daemon as a whole, one last window, after everything above. `assert_idle` returns
    // what the window SPENT, so every value below is the same quantity - the seventh is not a
    // settle's duration, and the count is the array's length rather than a number kept by hand.
    let daemon_wide = assert_idle("the daemon once every head is gone");

    // The numbers, in one line, for whoever reads the gate's log: every window's spend, all of
    // them under a budget that is a tenth of the window. A spin reads a whole `WINDOW` here.
    let spends = [
        cold,
        stopped,
        one_of_two,
        two_stopped,
        twice,
        idle,
        daemon_wide,
    ];
    println!(
        "  {} windows of {WINDOW:?}, the CPU each spent: {spends:?} (the budget is {:?} per window)",
        spends.len(),
        idle_budget()
    );
}
