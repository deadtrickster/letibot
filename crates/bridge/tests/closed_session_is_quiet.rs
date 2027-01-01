//! A session that was closed or archived ended BY DESIGN, and the holder is told it ended - not
//! that its daemon failed. `failed:` is the line that sends an orchestrator off to investigate a
//! dead session and a package that was shut down on purpose is not one. The daemon's own `Bye` says
//! which ending it is (`protocol::bye`); this is what a head does with the session-ending kinds.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use letibot_bridge::daemon;
use letibot_bridge::head::Head;
use letibot_bridge::push;
use letibot_sessionlog::protocol::bye;
use letibot_sessionlog::registry::{Registry, SessionWiring};
use letibot_sessionlog::server::serve_registry;
use letibot_sessionlog::stop::StopCause;

const SESSION: &str = "s-closed-is-quiet";

/// Longer than the head needs to fold a goodbye it has already been sent.
const QUIET: Duration = Duration::from_secs(6);

const PATIENCE: Duration = Duration::from_secs(20);

struct TempDir(PathBuf);

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn until(what: &str, cond: impl Fn() -> bool) {
    let deadline = Instant::now() + PATIENCE;
    while !cond() {
        assert!(
            Instant::now() < deadline,
            "waited {PATIENCE:?} for {what}, and it did not happen"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn a_session_the_daemon_closed_says_it_ended_and_never_that_the_daemon_failed() {
    let root = letibot_sessionlog::testing::scratch_root()
        .join(format!("letibot-mcp-closed-quiet-{}", std::process::id()));
    let _dir = TempDir(root.clone());
    for d in ["config", "data", "worktree", "run"] {
        std::fs::create_dir_all(root.join(d)).expect("dir");
    }
    let socket = root.join("daemon.sock");
    // SAFETY: this binary runs one test, and these are set before the socket or the head exists.
    unsafe {
        std::env::set_var("XDG_CONFIG_HOME", root.join("config"));
        std::env::set_var("XDG_DATA_HOME", root.join("data"));
        std::env::set_var("XDG_RUNTIME_DIR", root.join("run"));
        std::env::set_var(
            "LETIBOT_ROOM_SHORT_DIR",
            letibot_sessionlog::testing::room_short_root(&root),
        );
        std::env::set_var("LETIBOT_SOCKET", &socket);
        std::env::remove_var("LETIBOT_STORE");
    }
    let registry = Registry::new();
    registry
        .create(SESSION, "", SessionWiring::default())
        .expect("a fresh registry takes the session");
    let _server = serve_registry(registry.clone(), &socket).expect("the socket binds");
    let head = Arc::new(
        Head::attach(
            &daemon::resolve(&root.join("worktree")).expect("the daemon resolves"),
            SESSION,
        )
        .expect("the head attaches"),
    );
    let (tx, rx) = mpsc::channel();
    let _outbox = push::watch(&head, Arc::new(push::Rules::none()));
    _outbox.attach(tx);

    // A person closing the session: the daemon keeps serving, and this one session ends.
    assert!(
        registry.close_session(SESSION, StopCause::Person),
        "the session was not held to close it"
    );
    until("the head to take the goodbye", || {
        head.snapshot().closed.is_some()
    });
    let snap = head.snapshot();
    assert_eq!(
        snap.closed.as_deref(),
        Some(bye::SESSION_CLOSED),
        "the head holds the daemon's own words"
    );
    assert!(
        snap.ends_session,
        "a session-ending goodbye is not a link that broke: {snap:?}"
    );

    // And nothing is pushed for it. Every verb that asks about the session says it is gone; a
    // `failed:` line is news a holder would investigate.
    if let Ok(note) = rx.recv_timeout(QUIET) {
        panic!("a session closed on purpose was pushed as a failure: {note}");
    }
    let why = head
        .prompt("anything at all")
        .expect_err("a closed session takes no prompt");
    assert!(
        why.contains("the session is closed"),
        "the caller is told the session ended, not that something broke: {why}"
    );
    assert!(!why.contains("daemon"), "{why}");
}
