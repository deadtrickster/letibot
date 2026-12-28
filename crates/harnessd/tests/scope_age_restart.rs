//! A package daemon's scope has a wall-clock bound. Past its age, the daemon restarts at an idle
//! point, with a held head attached and a plugin pane redrawing, so the bridge reopens the session
//! in a fresh scope. A daemon in a fresh scope keeps running. The fixture sets process env: one test per binary.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use letibot_harnessd::config::{Config, Seat};
use letibot_harnessd::{Daemon, Dialect, Parts, Sessions};
use letibot_sessionlog::event::SessionEvent;
use letibot_sessionlog::protocol::Caps;
use letibot_sessionlog::registry::{Registry, now_ms};

const SESSION: &str = "s-scope-age";
const PATIENCE: Duration = Duration::from_secs(60);
const DAY: u64 = 24 * 60 * 60 * 1000;

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> TempDir {
        let path = letibot_sessionlog::testing::scratch_root().join(format!(
            "{tag}-{}-{}",
            std::process::id(),
            now_ms()
        ));
        std::fs::create_dir_all(&path).expect("temp dir");
        TempDir(path)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// One daemon on `socket` over the shared store, its scope made at `scope_started_ms`.
fn start(
    root: &Path,
    socket: &str,
    scope_started_ms: u64,
) -> (Arc<Registry>, std::thread::JoinHandle<()>) {
    let mut cfg = Config::for_this_box(root.join("worktree"));
    cfg.dialect = Dialect::Qwen;
    cfg.seat = Seat::Leticode;
    cfg.vocab_gguf = None;
    cfg.provider = None;
    cfg.endpoint = letibot_turn::Endpoint::new("127.0.0.1", 1);
    cfg.http_retries = 0;
    cfg.web_search = None;
    cfg.permission = Vec::new();
    cfg.store = Some(root.join("sessions.db"));
    cfg.socket = root.join(socket);
    cfg.session_id = SESSION.into();
    cfg.scope_started_ms = Some(scope_started_ms);
    cfg.restart_after = Some(Duration::from_millis(DAY));
    let parts: &'static Parts = Box::leak(Box::new(
        Parts::load(&cfg).expect("a session opens on the byte vocabulary"),
    ));
    *parts.mode_store.write().unwrap() = letibot_harnessd::modes::ModeStore::default();
    let registry = Registry::new();
    registry
        .create(SESSION, "", Sessions::wiring(&cfg))
        .expect("the registry takes the session");
    let daemon = Daemon::serve(registry.clone(), &cfg.socket).expect("the socket binds");
    let worker_registry = registry.clone();
    let worker = std::thread::spawn(move || {
        let mut sessions =
            Sessions::open_first(parts, cfg, worker_registry).expect("the session opens");
        daemon.run(&mut sessions, |_, _| {});
        daemon.shutdown();
    });
    (registry, worker)
}

#[test]
fn a_daemon_past_its_scope_age_restarts_at_an_idle_point_and_the_session_continues() {
    let dir = TempDir::new("scope-age");
    let root = dir.0.clone();
    std::fs::create_dir_all(root.join("worktree")).expect("worktree");
    // SAFETY: one test per binary, set before any daemon or config reader runs.
    unsafe {
        std::env::set_var("HOME", root.join("home"));
        std::env::set_var("XDG_CACHE_HOME", root.join("cache"));
        std::env::set_var("XDG_CONFIG_HOME", root.join("config"));
        std::env::set_var("XDG_DATA_HOME", root.join("data"));
        std::env::set_var("LETIBOT_STORE", root.join("sessions.db"));
        // Longer than the gap between two pane redraws below, so a redraw that counted as the
        // session's event would hold the restart for good.
        std::env::set_var("LETIBOT_REEXEC_QUIET_MS", "2000");
    }

    // Its scope was made a day and a minute ago, and the bridge holds a head on its session.
    let (old, worker) = start(&root, "old.sock", now_ms() - DAY - 60_000);
    let hub = old.get(SESSION).expect("the session's hub");
    let _held = hub.attach("tui", "bridge", Caps::default(), 0);
    let began = Instant::now();
    let mut redraws = 0;
    while !worker.is_finished() {
        redraws += 1;
        hub.publish(SessionEvent::PluginPane {
            pane: "irc/nicks".into(),
            view: serde_json::json!({ "redraw": redraws }),
        });
        assert!(
            began.elapsed() < PATIENCE,
            "a daemon past its scope's age, idle with a held head, never restarted"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    worker.join().expect("the old daemon's worker");
    assert!(
        old.is_restarting(),
        "the stop was not a restart, so its jobs were not kept"
    );

    // The bridge's reopen: a daemon in a fresh scope opens the same session from the store.
    let (new, worker) = start(&root, "new.sock", now_ms());
    let hub = new.get(SESSION).expect("the session again");
    let _held = hub.attach("tui", "bridge", Caps::default(), 0);
    // A negative check: it can pass falsely under load, never fail falsely.
    std::thread::sleep(Duration::from_secs(2));
    assert!(
        !worker.is_finished(),
        "a daemon in a fresh scope restarted or stopped"
    );
    new.close();
    worker.join().expect("the new daemon's worker");
}
