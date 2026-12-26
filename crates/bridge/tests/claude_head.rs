//! A session on Claude Code talked to from a head like any session: its process runs at the
//! permission mode the session's approval point maps to and follows `/mode`, a head sees the turn
//! running while Claude Code works and the reply when it ends, and closing the session ends its
//! `claude -p` at once rather than at the idle reaper.
//!
//! `claude` is a fake on PATH that speaks stream-json; nothing reaches a model.

#[path = "support/world.rs"]
mod world;

use letibot_bridge::tools::{self, Bridge};
use serde_json::{Value, json};
use std::path::Path;
use std::time::{Duration, Instant};
use world::World;

const FAKE: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../harnessd/src/claude_engine/fixtures/fake-claude"
);

fn until(what: &str, mut ok: impl FnMut() -> Option<String>) {
    let deadline = Instant::now() + Duration::from_secs(90);
    loop {
        let Some(last) = ok() else { return };
        assert!(Instant::now() < deadline, "{what}; last: {last}");
        std::thread::sleep(Duration::from_millis(200));
    }
}

fn read(p: &Path) -> String {
    std::fs::read_to_string(p).unwrap_or_default()
}

fn answers(bridge: &Bridge, session: &str) -> usize {
    bridge
        .transcript(session, None, None, false)
        .map(|v| v.to_string().matches("FAKE-CLAUDE-ANSWER").count())
        .unwrap_or(0)
}

fn turn(bridge: &Bridge, session: &str) -> Value {
    bridge
        .status(session)
        .map(|v| v["turn"].clone())
        .unwrap_or(Value::Null)
}

#[test]
fn a_head_talks_to_a_claude_session_like_any_other() {
    let bin = std::env::temp_dir().join(format!("claude-head-bin-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&bin);
    std::fs::create_dir_all(&bin).expect("the fake's directory");
    std::fs::copy(FAKE, bin.join("claude")).expect("the fake claude");
    let waiter = bin.join("letibot-mcp");
    std::fs::write(&waiter, "#!/bin/sh\nexec sleep 600\n").expect("the waiter stub");
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&waiter, std::fs::Permissions::from_mode(0o755))
            .expect("the stub runs");
    }
    let path = std::env::var_os("PATH").unwrap_or_default();
    let mut dirs = vec![bin.clone()];
    dirs.extend(std::env::split_paths(&path));
    // SAFETY: one test in this binary, before the world, the daemon or the bridge reads it.
    unsafe { std::env::set_var("PATH", std::env::join_paths(dirs).expect("a PATH")) };

    let world = World::start("claude-head");
    let bridge = Bridge::new();
    let started = tools::call(
        &bridge,
        "leticode_start",
        &json!({
            "worktree": world.worktree(),
            "brief": "BRIEF-MARKER",
            "model": "claude",
            "mode": "allow-all",
            "vm": false,
        }),
    )
    .expect("the session starts on Claude Code");
    let session = started["session"].as_str().expect("an id").to_string();
    until("the brief is answered", || {
        (answers(&bridge, &session) < 1 || turn(&bridge, &session) != json!("idle"))
            .then(|| format!("{:?}", bridge.status(&session)))
    });
    let argv = read(&bin.join("argv"));
    // allow-all on this box, outside a VM: auto mode with the deny list, never bypass.
    assert!(
        argv.contains("--permission-mode auto"),
        "allow-all here: {argv}"
    );

    // Narrowed at a head: the running process follows before the next words reach it.
    tools::call(
        &bridge,
        "leticode_mode",
        &json!({"session": session, "mode": "read-only"}),
    )
    .expect("a narrowing needs no consent");

    // A line from a head while Claude Code is slow: the head sees the turn running, then the reply.
    tools::call(
        &bridge,
        "leticode_send",
        &json!({"session": session, "text": "FAKE-SLOW second line"}),
    )
    .expect("the line is taken");
    until("the head sees the turn running", || {
        (turn(&bridge, &session) != json!("running")).then(|| turn(&bridge, &session).to_string())
    });
    let stdin = read(&bin.join("stdin"));
    let mode_at = stdin
        .find(r#""subtype":"set_permission_mode","mode":"plan""#)
        .unwrap_or_else(|| panic!("read-only is plan mode on the live process: {stdin}"));
    let words_at = stdin.find("FAKE-SLOW").expect("the line reached claude");
    assert!(
        mode_at < words_at,
        "the mode moves before the words: {stdin}"
    );
    std::fs::write(bin.join("release"), "").expect("let the fake answer");
    until("the reply lands and the turn ends", || {
        (answers(&bridge, &session) < 2 || turn(&bridge, &session) != json!("idle"))
            .then(|| format!("{:?}", bridge.status(&session)))
    });
    assert_eq!(read(&bin.join("argv")).lines().count(), 1, "one process");
    assert!(
        world.fake.requests().is_empty(),
        "no provider door was used"
    );

    // Closing the session ends its process now, not at the idle reaper.
    let pid: u32 = read(&bin.join("pids"))
        .lines()
        .next()
        .and_then(|l| l.trim().parse().ok())
        .expect("the fake's pid");
    tools::call(&bridge, "leticode_stop", &json!({"session": session})).expect("stopped");
    until("claude -p ends with its session", || {
        let stat = read(Path::new(&format!("/proc/{pid}/stat")));
        // A zombie is a process that ended; its parent reaps it.
        let gone = stat.is_empty() || stat.split(") ").nth(1).is_some_and(|s| s.starts_with('Z'));
        (!gone).then(|| stat.clone())
    });
    let _ = std::fs::remove_dir_all(&bin);
}
