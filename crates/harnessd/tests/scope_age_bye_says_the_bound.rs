//! A daemon that leaves because its bounded scope is at its age says SO in the goodbye every head
//! is owed - "package age bound", with the scope's age and its bound - instead of the bare
//! "daemon shutting down" that made a reopened package indistinguishable from a crashed one.
//! The fixture sets process env: one test per binary.

use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use letibot_harnessd::config::{Config, Seat};
use letibot_harnessd::{Daemon, Dialect, Parts, Sessions};
use letibot_sessionlog::protocol::{Caps, ClientFrame, PROTOCOL_VERSION, ServerFrame};
use letibot_sessionlog::registry::{Registry, now_ms};
use letibot_sessionlog::testing::wait_for;
use letibot_sessionlog::wire::{FrameReader, FrameWriter};

const SESSION: &str = "s-scope-age-bye";
const DAY: u64 = 24 * 60 * 60 * 1000;
/// How long the session is kept speaking before the head is seated: the daemon must not leave
/// before it has somebody to tell.
const HOLD: Duration = Duration::from_secs(1);
/// Longer than the gap between two of the session's events, so the hold is real for that long
/// after the last one and the restart comes with the head seated.
const QUIET: &str = "2000";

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

/// The `Bye` a head seated on `socket` is owed. A daemon that went before the head arrived answers
/// `None`, and [`wait_for`] then says so rather than passing on a goodbye nobody read.
fn goodbye(socket: &Path) -> Option<String> {
    let stream = UnixStream::connect(socket).ok()?;
    stream
        .set_read_timeout(Some(Duration::from_secs(30)))
        .ok()?;
    let mut reader = FrameReader::new(stream.try_clone().ok()?);
    let mut writer = FrameWriter::new(stream);
    writer
        .write(&ClientFrame::Attach {
            protocol_version: PROTOCOL_VERSION,
            session_id: String::new(),
            since_seq: 0,
            kind: "tui".into(),
            identity: "bridge".into(),
            caps: Caps::default(),
        })
        .ok()?;
    loop {
        match reader.read::<ServerFrame>() {
            Ok(ServerFrame::Bye { reason }) => return Some(reason),
            Ok(ServerFrame::Rejected { reason, .. }) => {
                panic!("the daemon refused the head instead of seating it: {reason}")
            }
            Ok(_) => {}
            Err(_) => return None,
        }
    }
}

#[test]
fn a_daemon_that_leaves_for_its_scope_age_says_the_bound_in_its_goodbye() {
    let dir = TempDir::new("scope-age-bye");
    let root = dir.0.clone();
    std::fs::create_dir_all(root.join("worktree")).expect("worktree");
    // SAFETY: one test per binary, set before any daemon or config reader runs.
    unsafe {
        std::env::set_var("HOME", root.join("home"));
        std::env::set_var("XDG_CACHE_HOME", root.join("cache"));
        std::env::set_var("XDG_CONFIG_HOME", root.join("config"));
        std::env::set_var("XDG_DATA_HOME", root.join("data"));
        std::env::set_var("LETIBOT_STORE", root.join("sessions.db"));
        std::env::set_var("LETIBOT_REEXEC_QUIET_MS", QUIET);
    }

    // Its scope is a day and a minute old. The session keeps speaking until the head is seated,
    // and then the daemon takes the idle point it has been waiting for.
    let (old, worker) = start(&root, "old.sock", now_ms() - DAY - 60_000);
    let hub = old.get(SESSION).expect("the session's hub");
    let held = std::time::Instant::now();
    let mut ticks = 0;
    while held.elapsed() < HOLD {
        ticks += 1;
        hub.warn("age-hold", format!("the session is speaking: tick {ticks}"));
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(
        !worker.is_finished(),
        "the daemon left while its session was still speaking and before any head was seated"
    );

    let reason = wait_for("the aged daemon's goodbye to its head", || {
        goodbye(&root.join("old.sock"))
    });
    assert!(
        reason.contains("package age bound"),
        "the goodbye says WHY the daemon went: {reason}"
    );
    assert!(
        !reason.contains("daemon shutting down"),
        "the bare goodbye is the defect: {reason}"
    );
    assert!(
        old.is_restarting(),
        "the leave was not a restart, so its jobs were not kept"
    );
    worker.join().expect("the aged daemon's worker");
}
