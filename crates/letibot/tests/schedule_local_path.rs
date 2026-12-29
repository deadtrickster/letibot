//! A scheduled command on the box the scheduler runs on finds its program on the host's `path`
//! from `hosts.toml`, the same list a remote box's run puts in front of `PATH`.
//!
//! Driven as the coordinator drives it: `letibot-multi schedule exec <run dir>` with a bare
//! daemon-like `PATH` and a fixture `$HOME`.

use std::path::PathBuf;

fn scratch() -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "letibot-sched-path-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));
    std::fs::create_dir_all(&dir).expect("a temp dir");
    dir
}

#[test]
fn a_local_scheduled_command_resolves_through_the_hosts_path() {
    let root = scratch();
    let home = root.join("home");
    let tools = home.join("tools");
    let project = root.join("project");
    let run = root.join("run");
    for d in [&tools, &project, &run, &home.join(".config/letibot")] {
        std::fs::create_dir_all(d).unwrap();
    }
    std::fs::write(
        home.join(".config/letibot/hosts.toml"),
        "[host.hub]\npath = [\"~/tools\"]\n",
    )
    .unwrap();
    let probe = tools.join("letibot-sched-probe");
    // `write_exec` and not `write_stub`: the probe's run touches the mark the test looks for, so a
    // run of its own would be the touch that proves nothing.
    letibot_tools::testing::write_exec(&probe, b"#!/bin/sh\ntouch ran-here\n");

    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64;
    let spec = serde_json::json!({
        "run": "p.s-1",
        "schedule": "p/s",
        "project": "p",
        "action": {"kind": "command", "argv": ["letibot-sched-probe"], "boxes": ["hub"]},
        "folders": {"hub": project.display().to_string()},
        "here": "hub",
        "started_ms": now,
        "deadline_ms": now + 120_000,
        "owner": "cc@test",
    });
    std::fs::write(run.join("spec.json"), spec.to_string()).unwrap();

    let out = letibot_testenv::command(env!("CARGO_BIN_EXE_letibot-multi"))
        .args(["schedule", "exec"])
        .arg(&run)
        .current_dir(&root)
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", &home)
        .env("XDG_DATA_HOME", home.join(".local/share"))
        .env("XDG_CONFIG_HOME", home.join(".config"))
        .output()
        .expect("the runner runs");
    let said = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(out.status.success(), "{said}");
    assert!(project.join("ran-here").is_file(), "{said}");
    let _ = std::fs::remove_dir_all(&root);
}
