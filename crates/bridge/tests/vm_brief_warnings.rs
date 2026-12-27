//! `leticode_start` on a VM names each host path of the brief that will not be in the guest.

use letibot_bridge::tools::{self, Bridge};
use letibot_sessionlog::registry::{Registry, SessionWiring};
use letibot_sessionlog::server::serve_registry;
use letibot_testenv::{EnvGuard, TempDir};
use serde_json::json;

#[test]
fn a_vm_start_names_the_host_paths_that_will_not_cross() {
    letibot_testenv::isolate();
    let dir = TempDir::new("vm-brief-warn");
    let home = dir.path().join("home");
    for file in ["letibot-build/design/rules.md", "notes/plan.md"] {
        let at = home.join(file);
        std::fs::create_dir_all(at.parent().expect("a parent")).expect("the folder");
        std::fs::write(&at, "text").expect("the file");
    }
    let worktree = dir.path().join("worktree");
    std::fs::create_dir_all(&worktree).expect("worktree");
    let socket = dir.path().join("d.sock");
    let mut env = EnvGuard::lock();
    env.set("HOME", &home)
        .set("LETIBOT_SOCKET", &socket)
        .set("LETIBOT_STORE", dir.path().join("sessions.db"));
    let registry = Registry::new();
    registry
        .create("s-daemons-own", "", SessionWiring::default())
        .expect("a fresh registry takes a session");
    let _server = serve_registry(registry, &socket).expect("the socket binds");
    letibot_sessionlog::placement::write(&socket, "firecode").expect("the placement record");

    let started = tools::call(
        &Bridge::new(),
        "leticode_start",
        &json!({
            "worktree": worktree.display().to_string(),
            "brief": "Rules: ~/letibot-build/design/rules.md. Plan: ~/notes/plan.md.",
            "vm": true,
        }),
    )
    .expect("a start on a placed session");
    let said: Vec<&str> = started["warnings"]
        .as_array()
        .map(|w| w.iter().filter_map(|w| w["said"].as_str()).collect())
        .unwrap_or_default();
    let plan = home.join("notes/plan.md").display().to_string();
    let about = said.iter().find(|s| s.contains(&plan));
    let about = about.unwrap_or_else(|| panic!("`{plan}` is not named: {started}"));
    assert!(
        !about.contains("rules.md"),
        "a file that is copied in is reported as staying: {about}"
    );
}
