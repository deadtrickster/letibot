//! `leticode_start` with `model: "claude/opus"` - the door a seat, head-api's start and a scheduled
//! prompt share - opens a session on Claude Code: the word reaches the session's `/models` as the
//! engine and never as the metered `anthropic` door the resolver reads `claude` as. No `vm` is
//! given, so the seat default's VM would apply to any other model.
//!
//! `claude` is a fake on PATH that answers each line with one stream-json turn.

#[path = "support/stdin_wait.rs"]
mod stdin_wait;
#[path = "support/world.rs"]
mod world;

use letibot_bridge::tools::{self, Bridge};
use serde_json::{Value, json};
use std::time::{Duration, Instant};
use world::World;

const FAKE: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../harnessd/src/claude_engine/fixtures/fake-claude"
);

fn wait_for_idle(bridge: &Bridge, session: &str) -> Value {
    let deadline = Instant::now() + Duration::from_secs(120);
    loop {
        let reading = bridge.status(session);
        if let Ok(v) = &reading
            && v["turn"] == json!("idle")
            && v["model"] == json!("claude/opus")
        {
            return v.clone();
        }
        assert!(
            Instant::now() < deadline,
            "the session did not settle on Claude Code; last reading {reading:?}"
        );
        std::thread::sleep(Duration::from_millis(250));
    }
}

#[test]
fn a_start_on_claude_runs_its_brief_on_claude_code_here() {
    let bin = std::env::temp_dir().join(format!("claude-start-bin-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&bin);
    std::fs::create_dir_all(&bin).expect("the fake's directory");
    letibot_tools::testing::copy_exec(&bin.join("claude"), std::path::Path::new(FAKE));
    // The room waiter Claude Code's session runs: held, so no real room is joined. Installed by
    // `write_exec`, since a probe run of it would wait the six hundred seconds itself.
    let waiter = bin.join("letibot-mcp");
    letibot_tools::testing::write_exec(&waiter, b"#!/bin/sh\nexec sleep 600\n");
    let path = std::env::var_os("PATH").unwrap_or_default();
    let mut dirs = vec![bin.clone()];
    dirs.extend(std::env::split_paths(&path));
    // SAFETY: one test in this binary, before the world, the daemon or the bridge reads it.
    unsafe { std::env::set_var("PATH", std::env::join_paths(dirs).expect("a PATH")) };

    let world = World::start("claude-start");
    let bridge = Bridge::new();
    let started = tools::call(
        &bridge,
        "leticode_start",
        &json!({
            "worktree": world.worktree(),
            "brief": "BRIEF-MARKER: say one line",
            "model": "claude/opus",
            "mode": "allow-all",
        }),
    )
    .expect("the session starts on Claude Code");
    assert_eq!(started["model"], json!("claude/opus"), "{started}");
    assert_eq!(started["placement"], json!("host"), "{started}");
    let session = started["session"].as_str().expect("an id").to_string();
    let settled = wait_for_idle(&bridge, &session);
    assert_eq!(settled["model"], json!("claude/opus"), "{settled}");

    // The fake logs each stdin line as it reads it, so the file is there from the `initialize`
    // frame onward and the brief lands a beat later: the wait is for the marker, and what is left
    // of the seconds is a wedge bound - past `daemon::START_PATIENCE` (300 s), the widest bound this
    // path carries inside the app, so a busy box takes longer and never fails a correct start.
    let stdin = stdin_wait::wait_for_stdin(&bin, "BRIEF-MARKER", Duration::from_secs(300));
    let argv = std::fs::read_to_string(bin.join("argv")).expect("claude was started");
    assert!(argv.contains("--model opus"), "{argv}");
    assert!(stdin.contains("BRIEF-MARKER"), "{stdin}");
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        let rows = bridge.transcript(&session, None, None, false);
        if rows
            .as_ref()
            .is_ok_and(|v| v.to_string().contains("FAKE-CLAUDE-ANSWER"))
        {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "Claude Code's answer is not the session's: {rows:?}"
        );
        std::thread::sleep(Duration::from_millis(250));
    }
    assert!(
        world.fake.requests().is_empty(),
        "nothing went to a provider door: {:?}",
        world.fake.requests()
    );

    let vm = tools::call(
        &bridge,
        "leticode_start",
        &json!({
            "worktree": world.worktree(),
            "brief": "x",
            "model": "claude",
            "vm": true,
        }),
    )
    .expect_err("Claude Code cannot be placed in a VM");
    assert!(vm.contains("in a VM"), "{vm}");
    let _ = std::fs::remove_dir_all(&bin);
}
