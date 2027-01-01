//! A seat's verb (`/retry` through `leticode_send`, `leticode_model`) that the daemon took and
//! has not answered is QUEUED, said at once: the line applies in arrival order when the session's
//! worker takes it, and the seat is not held for the minutes a busy worker can take. No worker is
//! started here, so the hub queues every frame and nothing answers.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use letibot_bridge::tools::{self, Bridge};
use letibot_sessionlog::hub::CommandKind;
use letibot_sessionlog::registry::{Registry, SessionWiring};
use letibot_sessionlog::server::serve_registry;
use serde_json::json;

/// A scratch directory that removes itself.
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

/// The session the daemon holds and nothing serves.
const SESSION: &str = "s-daemons-own";

/// Well under the old 120 s wait and over the short one.
const PROMPT_ENOUGH: Duration = Duration::from_secs(20);

#[test]
fn a_verb_the_session_has_not_answered_is_queued_at_once() {
    let dir = TempDir::new("seat-verb-queued");
    let root = dir.path().to_path_buf();
    std::fs::create_dir_all(root.join("config")).expect("config dir");
    std::fs::create_dir_all(root.join("data")).expect("data dir");
    let worktree = root.join("worktree");
    std::fs::create_dir_all(&worktree).expect("worktree");
    let socket = root.join("daemon.sock");
    // SAFETY: this file runs one test, and these are set before the socket or a head exists.
    unsafe {
        std::env::set_var("XDG_CONFIG_HOME", root.join("config"));
        std::env::set_var("XDG_DATA_HOME", root.join("data"));
        std::env::set_var(
            "LETIBOT_ROOM_SHORT_DIR",
            letibot_sessionlog::testing::room_short_root(&root),
        );
        std::env::set_var("LETIBOT_SOCKET", &socket);
        std::env::set_var("LETIBOT_STORE", root.join("sessions.db"));
        std::env::remove_var("LETIBOT_HOSTS");
    }
    let registry = Registry::new();
    registry
        .create(SESSION, "", SessionWiring::default())
        .expect("a fresh registry takes a session");
    let _server = serve_registry(registry.clone(), &socket).expect("the socket binds");
    letibot_sessionlog::placement::write(&socket, "host").expect("the placement record");
    let bridge = Bridge::new();
    // Driven, not watched: the seat's verbs need a head that may write.
    bridge
        .attach(&worktree.display().to_string(), SESSION, false)
        .expect("an attach to the daemon's own session");
    let session = SESSION.to_string();

    let began = Instant::now();
    let retry = tools::call(
        &bridge,
        "leticode_send",
        &json!({ "session": session, "text": "/retry" }),
    )
    .expect("a delivered /retry is not a failure");
    assert!(
        began.elapsed() < PROMPT_ENOUGH,
        "the seat was held {:?} for a line the daemon took",
        began.elapsed()
    );
    assert_eq!(retry["queued"], json!(true), "{retry}");
    assert_eq!(retry["said"], json!(tools::QUEUED_SAID), "{retry}");

    let began = Instant::now();
    let model = tools::call(
        &bridge,
        "leticode_model",
        &json!({ "session": session, "model": "deepseek/deepseek-chat" }),
    )
    .expect("a delivered switch is not a failure");
    assert!(
        began.elapsed() < PROMPT_ENOUGH,
        "the seat was held {:?} for a switch the daemon took",
        began.elapsed()
    );
    assert_eq!(model["queued"], json!(true), "{model}");

    // Both lines reached the session's queue, in the order they were sent.
    let hub = registry.get(&session).expect("the session");
    let mut lines: Vec<String> = Vec::new();
    while let Some(cmd) = hub.try_command() {
        if let CommandKind::Slash { line } = cmd.kind {
            lines.push(line);
        }
    }
    assert_eq!(
        lines,
        vec![
            "retry".to_string(),
            "models deepseek/deepseek-chat turn-end".to_string()
        ],
        "the queued lines"
    );
}
