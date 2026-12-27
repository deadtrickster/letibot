//! A session placed in a VM is told how its work leaves the VM, and the host files its brief names
//! are in the guest, read-only, before the model reads the brief.
//!
//! The fake `firecode` runs each guest command here with the host's home rewritten to a folder of
//! the guest's own, so what crossed is a file this test can read.

use std::os::unix::fs::PermissionsExt;
use std::path::Path;

use letibot_harnessd::config::Config;
use letibot_harnessd::{Dialect, Harness, Parts};
use letibot_sessionlog::hub::Hub;
use letibot_testenv::{EnvGuard, TempDir};
use letibot_tools::builtins::task::Placement;

const FIRECODE: &str = r#"#!/bin/bash
# A firecode whose guest is a folder of this host.
set -u
verb=${1:-}
case "$verb" in
in)
  cmd=${!#}
  bash -c "${cmd//$FAKE_HOME/$FAKE_GUEST}"
  exit $?
  ;;
info) echo '{"run":"r1"}' ;;
down)
  root=$(cd "$(dirname "$0")/.." && pwd)
  mkdir -p "$root/runs/r1"
  echo none > "$root/runs/r1/copy_out"
  ;;
esac
exit 0
"#;

fn write(at: &Path, body: &str) {
    std::fs::create_dir_all(at.parent().expect("a parent")).expect("the folder");
    std::fs::write(at, body).expect("the file");
}

fn git(dir: &Path, args: &[&str]) {
    assert!(
        letibot_tools::testing::git(dir)
            .args(args)
            .status()
            .expect("git runs")
            .success(),
        "git {args:?}"
    );
}

#[test]
fn a_vm_session_has_the_files_its_brief_names_and_knows_how_its_work_leaves() {
    letibot_testenv::isolate();
    let dir = TempDir::new("vm-brief");
    let home = dir.path().join("home");
    let guest = dir.path().join("guest");
    std::fs::create_dir_all(&guest).expect("the guest");
    write(&home.join("letibot-build/design/rules.md"), "the rules\n");
    write(&home.join("elsewhere/plan.md"), "not under a root\n");
    let repo = home.join("repo");
    write(&repo.join("docs/plan.md"), "the plan\n");
    git(&repo, &["init", "-q", "-b", "main"]);
    letibot_tools::testing::repo_config(&repo);
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-q", "-m", "base"]);
    let bin = dir.path().join("fc/bin/firecode");
    std::fs::create_dir_all(bin.parent().expect("bin")).expect("the fake's folder");
    letibot_tools::testing::write_stub(&bin, FIRECODE);
    let mut env = EnvGuard::lock();
    env.set("HOME", &home)
        .set("FAKE_HOME", &home)
        .set("FAKE_GUEST", &guest)
        .set("FIRECODE_BIN", &bin);

    let mut cfg = Config::for_this_box(&repo);
    cfg.dialect = Dialect::Qwen;
    cfg.vocab_gguf = None;
    // Nothing listens there: the turn fails after its row went in, which is all this needs.
    cfg.endpoint = letibot_turn::Endpoint::new("127.0.0.1", 1);
    cfg.http_retries = 0;
    cfg.endpoint_waits = Vec::new();
    cfg.store = Some(dir.path().join("sessions.db"));
    cfg.session_id = "s-vm-brief".into();
    cfg.web_search = None;
    cfg.permission = Vec::new();
    cfg.placement = Placement::Firecode;
    // A reader's seat: the files it is told to read cross although it may write nothing.
    cfg.downgrade =
        letibot_tools::schema::Downgrade::parse("no-write,no-exec").expect("a downgrade");
    let parts = Parts::load(&cfg).expect("the byte vocabulary loads");
    let mut h =
        Harness::open(&parts, cfg, Hub::new("s-vm-brief")).expect("the session opens in its VM");

    let told = h.late_system().to_string();
    for part in ["Commit here", "collects and pushes them", "its own `cargo`"] {
        assert!(told.contains(part), "the VM note lacks {part:?}: {told}");
    }

    let _ = h.submit_operator(
        "Rules: ~/letibot-build/design/rules.md (read first). Plan: ~/repo/docs/plan.md. Not \
         here: ~/elsewhere/plan.md",
    );
    let rules = guest.join("letibot-build/design/rules.md");
    assert_eq!(
        std::fs::read_to_string(&rules).expect("the rules are in the guest"),
        "the rules\n"
    );
    let mode = std::fs::metadata(&rules).expect("its mode").permissions();
    assert_eq!(mode.mode() & 0o777, 0o444, "read-only in the guest");
    assert_eq!(
        std::fs::read_to_string(guest.join("repo/docs/plan.md"))
            .expect("the repository's host path is the session's copy"),
        "the plan\n"
    );
    assert!(
        !guest.join("elsewhere").exists(),
        "a file outside the roots crossed"
    );
}
