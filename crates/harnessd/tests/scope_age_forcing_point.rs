//! A package daemon's scope has a wall-clock bound, and a daemon that is still WORKING is the one
//! the bound used to kill mid-round: past the forcing point it waits for a turn and for nothing
//! else, so a session that had an event a moment ago, a card, a pane or queue work no longer holds
//! the restart into the bound. The fixture sets process env: one test per binary.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use letibot_harnessd::config::{Config, Seat};
use letibot_harnessd::{Daemon, Dialect, Parts, Sessions};
use letibot_sessionlog::registry::{Registry, now_ms};

const SESSION: &str = "s-scope-age-forcing";
const DAY: u64 = 24 * 60 * 60 * 1000;
/// How far past its `restart_after` the scope is made: past the forcing point, and still a quarter
/// of the hour short of the bound the scope itself carries.
const PAST_FORCING: u64 = 46 * 60 * 1000;
/// Longer than any gap in the loop below, so a session that had an event is held by it for good
/// under the old rule and by nothing under the new one.
const QUIET: &str = "60000";
const PATIENCE: Duration = Duration::from_secs(60);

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
fn a_daemon_past_the_forcing_point_is_held_by_a_turn_and_by_nothing_else() {
    let dir = TempDir::new("scope-age-forcing");
    let root = dir.0.clone();
    std::fs::create_dir_all(root.join("worktree")).expect("worktree");
    // SAFETY: one test per binary, set before any daemon or config reader runs.
    unsafe {
        std::env::set_var("HOME", root.join("home"));
        std::env::set_var("XDG_CACHE_HOME", root.join("cache"));
        std::env::set_var("XDG_CONFIG_HOME", root.join("config"));
        std::env::set_var("XDG_DATA_HOME", root.join("data"));
        std::env::set_var("LETIBOT_STORE", root.join("sessions.db"));
        // A session whose last row is a minute old is "recent activity" for a whole minute: the
        // hold the bound used to lose over.
        std::env::set_var("LETIBOT_REEXEC_QUIET_MS", QUIET);
    }

    // Its scope is a day and forty-six minutes old: past the forcing point, a quarter of the hour
    // short of the bound its scope carries.
    let (old, worker) = start(&root, "old.sock", now_ms() - DAY - PAST_FORCING);
    let hub = old.get(SESSION).expect("the session's hub");
    let began = Instant::now();
    let mut ticks = 0;
    while !worker.is_finished() {
        // The session is not idle: it said something a moment ago, and will again. Under the old
        // rule this alone holds the restart for good, and the scope's bound kills the daemon.
        ticks += 1;
        hub.warn("age-hold", format!("the session is speaking: tick {ticks}"));
        assert!(
            began.elapsed() < PATIENCE,
            "a daemon past its forcing point waited {PATIENCE:?} for an idle point that a busy \
             session never reaches; it is the bound's own job to stop a daemon, not the reason to \
             kill one that is working"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    worker.join().expect("the aged daemon's worker");
    assert!(
        old.is_restarting(),
        "the leave was not a restart, so its jobs were not kept"
    );
    assert!(
        ticks > 1,
        "the session was still speaking when the daemon left: {ticks} tick(s)"
    );
}
