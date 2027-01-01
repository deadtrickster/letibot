//! `leticode_start` with `mode: allow-all` on a daemon that was already running applies the
//! mode at the session's start (the seat owns the parent edge and the session has no prompt yet),
//! `leticode_mode allow-all` then restores it with no head, and a failed mode ask leaves no
//! refusal that can hold a stop up.

use std::path::{Path, PathBuf};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use letibot_bridge::tools::Bridge;
use letibot_harnessd::config::{Config, Seat};
use letibot_harnessd::modes::ModeStore;
use letibot_harnessd::{Daemon, Dialect, Parts, Sessions};
use letibot_sessionlog::client::{HeadClient, Inbound, pump};
use letibot_sessionlog::protocol::{Caps, ServerFrame};
use letibot_sessionlog::registry::Registry;
use serde_json::json;

const CONSENTED: &str = "allow-all (this box, consented)";
const PATIENCE: Duration = Duration::from_secs(60);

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

struct World {
    dir: TempDir,
    worktree: PathBuf,
    socket: PathBuf,
    db: PathBuf,
    registry: Arc<Registry>,
    worker: Option<std::thread::JoinHandle<()>>,
}

impl World {
    fn start() -> World {
        let dir = TempDir::new("start-mode-shared");
        let root = dir.path();
        std::fs::create_dir_all(root.join("config/letibot")).expect("config dir");
        // SAFETY: this binary runs one test, set before any daemon or bridge exists.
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
        std::fs::create_dir_all(root.join("cache/letibot")).expect("cache dir");
        std::fs::write(root.join("cache/letibot/models.json"), "{}").expect("models.json");
        std::fs::write(
            root.join("config/letibot/providers.toml"),
            "# Written by crates/bridge/tests/start_mode_shared_daemon.rs — no providers.\n",
        )
        .expect("providers.toml");
        std::fs::write(
            root.join("config/letibot/hosts.toml"),
            "# Written by crates/bridge/tests/start_mode_shared_daemon.rs — no hosts.\n",
        )
        .expect("hosts.toml");
        unsafe { std::env::set_var("LETIBOT_HOSTS", root.join("config/letibot/hosts.toml")) };

        let socket = root.join("daemon.sock");
        unsafe { std::env::set_var("LETIBOT_SOCKET", &socket) };

        let mut cfg = Config::for_this_box(&worktree);
        cfg.dialect = Dialect::Qwen;
        cfg.seat = Seat::Leticode;
        cfg.allow_bash = false;
        cfg.vocab_gguf = None;
        cfg.provider = None;
        cfg.web_search = None;
        cfg.permission = Vec::new();
        cfg.http_retries = 0;
        cfg.context_window = Some(200_000);
        cfg.store = Some(root.join("sessions.db"));
        cfg.socket = socket.clone();
        cfg.session_id = "mode-daemon-session".into();

        let parts: &'static Parts = Box::leak(Box::new(
            Parts::load(&cfg).expect("a session with a byte vocabulary and no model"),
        ));
        *parts.mode_store.write().unwrap() = ModeStore::load(&root.join("sessions.db"));

        let session = cfg.session_id.clone();
        let registry = Registry::new();
        registry
            .create(session, "", Sessions::wiring(&cfg))
            .expect("a fresh registry takes the session");
        let daemon = Daemon::serve(registry.clone(), &socket).expect("the socket binds");
        letibot_sessionlog::placement::write(&socket, "host").expect("the record");
        let worker_registry = registry.clone();
        let worker = std::thread::spawn(move || {
            let mut sessions = Sessions::open_first(parts, cfg, worker_registry)
                .expect("the daemon opens its first session");
            daemon.run(&mut sessions, |_, _| {});
            daemon.shutdown();
        });

        World {
            db: root.join("sessions.db"),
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

/// What the daemon says this session's point is, read through a watching head.
fn mode_of(socket: &Path, session: &str) -> String {
    let (mut client, _hello, reader) = HeadClient::attach(
        socket,
        session,
        0,
        "probe",
        "settings-probe",
        Caps {
            can_decide: false,
            ..Caps::default()
        },
    )
    .expect("a watching head attaches");
    let (tx, frames) = mpsc::channel();
    std::thread::spawn(move || pump(reader, tx));
    let deadline = Instant::now() + PATIENCE;
    let mode = loop {
        client.settings().expect("the settings are asked for");
        let left = deadline.saturating_duration_since(Instant::now());
        assert!(!left.is_zero(), "the daemon never answered Settings");
        match frames.recv_timeout(left) {
            Ok(Inbound::Frame(ServerFrame::Settings { rows, .. })) => {
                if let Some(row) = rows.into_iter().find(|r| r.key == "mode") {
                    break row.value;
                }
                std::thread::sleep(Duration::from_millis(25));
            }
            Ok(_) => continue,
            Err(e) => panic!("the probe heard nothing more: {e}"),
        }
    };
    let _ = client.detach();
    mode
}

fn mode_reaches(socket: &Path, session: &str, want: &str) -> String {
    let deadline = Instant::now() + PATIENCE;
    loop {
        let now = mode_of(socket, session);
        if now == want || Instant::now() >= deadline {
            return now;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// Wait until the brief's user row is on the session, so "changing the mode" is no longer the
/// session's start.
fn brief_landed(bridge: &Bridge, session: &str) {
    let deadline = Instant::now() + PATIENCE;
    loop {
        let rows = bridge
            .transcript(session, None, None, false)
            .expect("the transcript reads");
        if rows["rows"]
            .as_array()
            .is_some_and(|r| r.iter().any(|row| row["kind"] == json!("user")))
        {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "the brief never landed on `{session}`: {rows}"
        );
        std::thread::sleep(Duration::from_millis(25));
    }
}

#[test]
fn a_start_on_a_running_daemon_applies_allow_all_and_restores_without_a_head() {
    let world = World::start();
    let bridge = Bridge::new().with_seat_id("lab2x1/cc-r625-start");
    let worktree = world.worktree.display().to_string();

    let before = ModeStore::load(&world.db);
    let before_project = before.for_project(&world.worktree).name;
    let before_at = before.project_set_at(&world.worktree);

    let started = bridge
        .start(
            &worktree,
            "mode-marker: start allow-all on a daemon already running",
            None,
            "allow-all",
            None,
            Some(false),
            None,
        )
        .expect("the bridge starts the session");
    let session = started["session"]
        .as_str()
        .expect("a session id")
        .to_string();
    assert_eq!(started["session_opened"], json!("new"), "{started}");
    assert_eq!(
        mode_reaches(&world.socket, &session, CONSENTED),
        CONSENTED,
        "the queued start mode is the point the session runs at, not the daemon's default: {started}"
    );
    let rows = ModeStore::load(&world.db);
    assert_eq!(
        rows.session(&session).map(|(m, _)| m),
        Some(letibot_tools::mode::Mode::ALLOW_ALL),
        "the session's own row records the start point"
    );
    assert_eq!(
        rows.for_project(&world.worktree).name,
        before_project,
        "the start mode is the session's own, not the project's standing point"
    );
    assert_eq!(
        rows.project_set_at(&world.worktree),
        before_at,
        "and the project's row was not rewritten"
    );

    brief_landed(&bridge, &session);
    let again = bridge
        .set_mode(&session, "allow-all")
        .expect("a session this seat owns restores allow-all with no head");
    assert_eq!(again["applied"], json!(true), "{again}");
    assert_eq!(again["answer"], json!("restored"), "{again}");
    assert_eq!(again["mode"], json!(CONSENTED), "{again}");

    // And a failed mode ask leaves nothing that can hold a stop up.
    let other = bridge
        .start(
            &worktree,
            "mode-marker: start writes-allowed then ask allow-all with no head",
            None,
            "writes-allowed",
            None,
            Some(false),
            None,
        )
        .expect("a second session starts")["session"]
        .as_str()
        .expect("a session id")
        .to_string();
    brief_landed(&bridge, &other);
    let refused = bridge
        .set_mode(&other, "allow-all")
        .expect_err("a first allow-all on a prompted session needs a head");
    assert!(
        refused.contains("no head to confirm on"),
        "the refusal names the head it needed: {refused}"
    );
    bridge
        .stop(&other)
        .expect("the failed mode ask does not refuse the stop");
}
