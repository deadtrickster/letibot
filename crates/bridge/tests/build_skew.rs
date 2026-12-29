//! A folder's daemon running a build that is not the installed one is replaced, not joined.
//!
//! Measured 2026-12-28 22:40: `leticode_stop` closed the session, the worktree's daemon stayed up
//! on the binary it started with, and the next start reattached to it (`daemon_started: false`),
//! so no amount of stop-and-start moved a package onto a newly installed build. The socket cannot
//! say which binary is behind it, so the daemon now writes its build beside it
//! (`letibot_sessionlog::placement`) and a start that finds another one installed stops the quiet
//! daemon and starts the installed one.
//!
//! The fake daemon is the real wire: `serve_registry` with an empty registry answers the bare
//! control attach exactly as a daemon holding none does. The fake `harnessd` writes down the
//! arguments it was started with and exits, which is how `reopen.rs` measures a start.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use letibot_bridge::tools::Bridge;
use letibot_sessionlog::placement;
use letibot_sessionlog::registry::{Registry, SessionWiring};
use letibot_sessionlog::server::serve_registry;
use letibot_tokencore::migrate_split::project_key;
use letibot_tokencore::store::{SessionRecord, Store};

/// The build the running daemon's record names.
const RUNNING: &str = "v0.9.1+1111111111111111111111111111111111111111";

/// The build the `harnessd` in `$LETIBOT_BIN` carries - the installed one, and a different one.
const INSTALLED: &str = "v0.9.2+2222222222222222222222222222222222222222";

/// The session the store has for the folder, which is what lets an attach start a daemon on it.
const SESSION: &str = "s-1";

/// A directory that removes itself.
struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> TempDir {
        let n = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let path = letibot_sessionlog::testing::scratch_root().join(format!(
            "letibot-build-skew-{tag}-{}-{n}",
            std::process::id()
        ));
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

/// Serve `registry` on `socket` and take it down when it is asked to stop: the fake's half of what
/// a real daemon does with a `Stop`, which is to close and let the socket go. The handle is what
/// holds the socket, so the thread owns the daemon's whole life.
fn serve_and_leave(registry: Arc<Registry>, socket: PathBuf) -> std::thread::JoinHandle<()> {
    let handle = serve_registry(registry.clone(), &socket).expect("the fake daemon serves");
    std::thread::spawn(move || {
        let deadline = Instant::now() + Duration::from_secs(60);
        while !registry.is_closed() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        handle.shutdown();
    })
}

/// The record a daemon writes after its bind, here naming the build it is running.
fn record(socket: &Path, build: &str) {
    placement::write_with_build(socket, "host", Some(build)).expect("the placement record");
}

fn waited(path: &Path, said: &str) -> bool {
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        if std::fs::read_to_string(path).is_ok_and(|t| t.contains(said)) {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn a_daemon_up_on_another_build_is_stopped_and_the_start_is_the_installed_one() {
    let dir = TempDir::new("skew");
    let root = dir.path();
    let (home, rundir, bin, data) = (
        root.join("home"),
        root.join("run"),
        root.join("bin"),
        root.join("data"),
    );
    let worktree = root.join("worktree");
    for d in [&home, &rundir, &bin, &data, &worktree] {
        std::fs::create_dir_all(d).expect("a fixture directory");
    }
    let worktree = std::fs::canonicalize(&worktree).expect("canonical");
    let args = root.join("args");
    // The stub is the installed build: it carries the stamp a launcher reads off the file without
    // running it, and it writes down what it was started with.
    letibot_tools::testing::write_stub(
        &bin.join("harnessd"),
        &format!(
            "#!/bin/sh\n# LETIBOT_BUILD_STAMP=[{INSTALLED}];\n[ $# -eq 0 ] && exit 0\n\
             echo \"$@\" > {}\nexit 1\n",
            args.display()
        ),
    );
    let room = bin.join("room");
    letibot_tools::testing::write_stub(&room, "#!/bin/sh\nexit 0\n");
    let store = Store::open_set(&data, &project_key(&worktree.to_string_lossy())).expect("a set");
    store
        .put_session(&SessionRecord {
            id: SESSION.into(),
            title: None,
            model_id: "m".into(),
            dialect_sha: "d".into(),
            workspace_root: worktree.display().to_string(),
            owner: "op".into(),
            approvers: vec![],
            role: None,
            parent_session_id: None,
        })
        .expect("the stored session");
    let socket = root.join("daemon.sock");
    let _ = std::fs::remove_file(&socket);
    // SAFETY: this binary runs one test, and these are set before the socket or a bridge exists.
    unsafe {
        std::env::set_var("HOME", &home);
        std::env::remove_var("XDG_CONFIG_HOME");
        std::env::set_var("XDG_RUNTIME_DIR", &rundir);
        std::env::set_var("LETIBOT_BIN", &bin);
        std::env::set_var("LETIBOT_ROOM_SUPERVISOR", &room);
        std::env::set_var("LETIBOT_STORE", &data);
        std::env::set_var("LETIBOT_LOG", root.join("daemon.log"));
        std::env::set_var("LETIBOT_SOCKET", &socket);
    }
    let wt = worktree.display().to_string();

    // A daemon up, holding nothing, on the build its record names.
    let registry = Registry::new();
    let watcher = serve_and_leave(registry.clone(), socket.clone());
    record(&socket, RUNNING);

    // The fake exits at once, so the attach fails after the start; what is measured is the start.
    let _ = Bridge::new().attach(&wt, SESSION, true);

    assert!(
        waited(&args, &format!("--session {SESSION}")),
        "the daemon on the older build was not replaced: a stub harnessd was never started with \
         the session this call names; the record said {RUNNING} and the installed build is \
         {INSTALLED}"
    );
    let deadline = Instant::now() + Duration::from_secs(15);
    while !registry.is_closed() {
        assert!(
            Instant::now() < deadline,
            "the old daemon is still serving after the start: it held nothing, and the whole point \
             is that a start does not join it"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    let _ = watcher.join();

    // The other half: a daemon on the older build that HOLDS a live session is joined, not
    // stopped. Stopping it would end a turn to move a build one commit forward.
    std::fs::remove_file(&args).expect("the first start's arguments");
    let held = Registry::new();
    held.create(SESSION, "a session in flight", SessionWiring::default())
        .expect("a fresh registry takes the session");
    let watcher = serve_and_leave(held.clone(), socket.clone());
    record(&socket, RUNNING);

    let joined = Bridge::new().attach(&wt, SESSION, true);
    assert!(
        joined.is_ok(),
        "the call did not join the daemon that was up: {}",
        joined.err().unwrap_or_default()
    );
    std::thread::sleep(Duration::from_secs(2));
    assert!(
        !args.exists(),
        "a daemon holding a live session was stopped so a build could move: the stub harnessd was \
         started anyway"
    );
    assert!(
        !held.is_closed(),
        "the daemon holding a session was stopped; joining it on the older build is the answer \
         that keeps its work"
    );
    held.close();
    let _ = watcher.join();
}
