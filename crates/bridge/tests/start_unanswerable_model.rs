//! A `leticode_start` whose model this box cannot answer to is refused BEFORE the session is
//! opened. The old path opened the session, then failed to set its model, and left that session
//! open with no brief behind it - an orphan the operator only knew about because the refusal
//! named the id it had just minted.

use std::path::{Path, PathBuf};

use letibot_bridge::tools::Bridge;
use letibot_sessionlog::registry::{Registry, SessionWiring};
use letibot_sessionlog::server::serve_registry;

/// The daemon's own session: the one row that exists before the start is asked for anything.
const DAEMON_SESSION: &str = "s-01abcdef";
/// A model name no door, and no `[model."…"]` block, answers to here.
const UNANSWERABLE: &str = "qwen-3.9-99b";

/// A directory that removes itself: a leaked store per run fills the disk.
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

/// A head may not be attached from a tool call's process group (`peer::in_daemon_tree`), and a
/// fixture run from inside a session is in one. A session of its own is the guard's own escape,
/// so this measures the start rather than the group it was run in.
fn leave_the_tools_process_group() {
    // SAFETY: `setsid` takes no arguments and returns -1 where it cannot; a failure leaves this
    // process where it was, and the start then says whatever the daemon thinks of it.
    unsafe {
        libc::setsid();
    }
}

#[test]
fn a_start_whose_model_cannot_be_resolved_leaves_no_session() {
    leave_the_tools_process_group();
    let dir = TempDir::new("unanswerable-model");
    let root = dir.path();
    std::fs::create_dir_all(root.join("config/letibot")).expect("config dir");
    std::fs::create_dir_all(root.join("data")).expect("data dir");
    let worktree = root.join("worktree");
    std::fs::create_dir_all(&worktree).expect("worktree");
    // One declared entry, so the refusal's fleet list is a real one rather than an empty one.
    std::fs::write(
        root.join("config/letibot/providers.toml"),
        "[model.\"local.qwe-flash\"]\nurl = \"http://127.0.0.1:9\"\n\
         model = \"qwen-3.8-flash-next\"\n",
    )
    .expect("providers.toml");
    let socket = root.join("daemon.sock");
    // The one lock a test binary holds to write the environment (AGENTS.md), held to the end of
    // this test; it puts every variable back when it drops.
    let mut env = letibot_testenv::EnvGuard::lock();
    env.set("XDG_CONFIG_HOME", root.join("config"))
        .set("XDG_DATA_HOME", root.join("data"))
        .set(
            "LETIBOT_ROOM_SHORT_DIR",
            letibot_sessionlog::testing::room_short_root(&root),
        )
        .set("LETIBOT_STORE", root.join("sessions.db"))
        .set("LETIBOT_SOCKET", &socket);

    // A daemon that could take this start: the registry, the socket, and the placement record a
    // joining bridge reads. The refusal must come before any of it is reached.
    let registry = Registry::new();
    registry
        .create(
            DAEMON_SESSION.to_string(),
            "the daemon's own",
            SessionWiring::default(),
        )
        .expect("a fresh registry takes the session");
    let _server = serve_registry(registry.clone(), &socket).expect("the socket binds");
    // The record a joining bridge reads: without it the daemon is placed nowhere it can see.
    letibot_sessionlog::placement::write(&socket, "host").expect("the placement record");
    assert_eq!(
        registry.list().len(),
        1,
        "one session exists before anything is asked"
    );

    let bridge = Bridge::new();
    let refused = bridge
        .start(
            &worktree.display().to_string(),
            "brief-marker: say the one line",
            Some(UNANSWERABLE),
            "writes-allowed",
            None,
            Some(false),
            None,
        )
        .expect_err("a model nothing here answers to is refused");
    assert!(
        refused.contains(UNANSWERABLE) && refused.contains("not a provider this box knows"),
        "the refusal is the resolution's own sentence: {refused}"
    );
    assert!(
        refused.contains("nothing was started and no brief was sent"),
        "it says nothing was started: {refused}"
    );
    assert!(
        refused.contains("this fleet declares: local.qwe-flash"),
        "and it names what this box does have: {refused}"
    );
    assert!(
        !refused.contains("was opened"),
        "not the old refusal, which named the session it had just orphaned: {refused}"
    );
    assert_eq!(
        registry.list().len(),
        1,
        "a refused model leaves no session behind: {:?}",
        registry
            .list()
            .iter()
            .map(|s| s.session_id.clone())
            .collect::<Vec<_>>()
    );
}
