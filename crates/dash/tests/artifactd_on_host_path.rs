//! The supervisor finds artifactd where the operator's tools live: this box's `path` from
//! `hosts.toml`, not only the daemon's own `PATH`. A publish that keeps failing is logged once.
//!
//! Driven as a box drives it: `letibot-dash once` with a bare unit-like `PATH` and a fixture `$HOME`.

use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::json;

fn scratch(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "letibot-dash-path-{tag}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));
    std::fs::create_dir_all(&dir).expect("a temp dir");
    dir
}

/// A box with one dashboard, `hosts.toml` naming this box with `path`, and nothing else.
fn fixture(root: &Path, path: &str) -> PathBuf {
    let home = root.join("home");
    for d in [home.join("tools"), home.join(".config/letibot")] {
        std::fs::create_dir_all(d).unwrap();
    }
    std::fs::write(
        home.join(".config/letibot/hosts.toml"),
        format!("[host.{}]\npath = {path}\n", letibot_room::host_name()),
    )
    .unwrap();
    let log = root.join("job.log");
    std::fs::write(&log, "  1,000  10%  1.00MB/s  0:01:00\r").unwrap();
    let spec = json!({
        "id": "p1-rsync", "title": "P1",
        "sources": {"log": {"kind": "file", "path": log, "parse": "rsync-progress2", "expect_s": 15}},
        "min_publish_s": 0,
        "doc": {"type": "dashboard", "id": "dash", "title": "P1", "tiles": [
            {"type": "progress", "id": "copy", "label": "Copied", "max": 100,
             "bind": {"value": "log.percent"}}]}
    });
    letibot_dash::store(&root.join("dashboards"), &spec).expect("a valid spec");
    home
}

fn once(root: &Path, home: &Path, artifactd: &str) -> String {
    let out: std::process::Output = letibot_testenv::command(env!("CARGO_BIN_EXE_letibot-dash"))
        .arg("once")
        .current_dir(root)
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", home)
        .env("XDG_DATA_HOME", home.join(".local/share"))
        .env("XDG_CONFIG_HOME", home.join(".config"))
        .env("LETIBOT_DASH_DIR", root.join("dashboards"))
        .env("LETIBOT_STORE", root.join("store"))
        .env("LETIBOT_ARTIFACTD", artifactd)
        .output()
        .expect("letibot-dash runs");
    let said = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(out.status.success(), "{said}");
    said
}

#[test]
fn a_bare_artifactd_resolves_through_the_hosts_path() {
    let root = scratch("found");
    let home = fixture(&root, "[\"~/tools\"]");
    let probe = home.join("tools/letibot-dash-probe-artifactd");
    // `write_exec` and not `write_stub`: the probe's run publishes, and the publication the test
    // reads has to be the one `letibot-dash` made from the host's path.
    letibot_tools::testing::write_exec(&probe, b"#!/bin/sh\necho \"$@\" > \"$HOME/published\"\n");
    // Not on /usr/bin:/bin, so only the host's path can find it.
    assert!(
        Command::new("/bin/sh")
            .args([
                "-c",
                "PATH=/usr/bin:/bin command -v letibot-dash-probe-artifactd"
            ])
            .output()
            .unwrap()
            .stdout
            .is_empty()
    );

    let said = once(&root, &home, "letibot-dash-probe-artifactd");
    let published = std::fs::read_to_string(home.join("published")).unwrap_or_default();
    assert!(
        published.starts_with("publish ") && published.contains("--id p1-rsync"),
        "artifactd was not run from the host's path: {said}"
    );
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn a_publish_that_keeps_failing_is_logged_once() {
    let root = scratch("missing");
    let home = fixture(&root, "[\"~/tools\"]");
    for _ in 0..3 {
        once(&root, &home, "letibot-dash-no-such-artifactd");
    }
    let log = std::fs::read_to_string(root.join("dashboards/dash.log")).unwrap_or_default();
    let lines: Vec<&str> = log
        .lines()
        .filter(|l| l.contains("letibot-dash-no-such-artifactd"))
        .collect();
    assert_eq!(lines.len(), 1, "one line per distinct error:\n{log}");
    let _ = std::fs::remove_dir_all(&root);
}
