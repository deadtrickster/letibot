//! A daemon that ends in its first second leaves a record, and the bridge's refusal quotes the
//! status it ended with and that record's last lines. One test in this binary: a start reads the
//! environment, so the fixture sets it once, before any thread that reads it exists.

use std::path::{Path, PathBuf};

use letibot_bridge::daemon;
use letibot_tools::builtins::task::Placement;

fn scratch(tag: &str) -> PathBuf {
    let dir = letibot_sessionlog::testing::scratch(&format!("letibot-death-record-{tag}"));
    std::fs::create_dir_all(&dir).expect("a temp dir");
    dir
}

/// A `harnessd` that ends in its first second: it writes its start record where the daemon writes
/// it (`<logs>/<session>/daemon-start.log`: pid, session, argv), says `why` on stderr, then exits
/// `code` - or, with `signal` instead of a code, kills itself with a word to nobody. Never binds.
fn dying_daemon(at: &Path, logs: &Path, why: &str, end: &str) {
    letibot_tools::testing::write_stub(
        at,
        &format!(
            r#"#!/bin/sh
[ $# -eq 0 ] && exit 0
argv="$*"
sess=""
while [ $# -gt 0 ]; do
  case "$1" in
    --session) sess="$2"; shift 2 ;;
    *) shift ;;
  esac
done
dir="{logs}/$sess"
mkdir -p "$dir"
{{ echo "2026-12-04T00:02:31Z start: pid $$, session $sess, argv: $argv"
  echo "2026-12-04T00:02:32Z step: binding the socket"; }} > "$dir/{record}"
echo "{why}" >&2
{end}
"#,
            logs = logs.display(),
            record = letibot_paths::START_RECORD,
        ),
    );
}

#[test]
fn a_daemon_that_ends_in_its_first_second_is_quoted_from_its_record() {
    let dir = scratch("quoted");
    let (home, rundir, bin, worktree, logs) = (
        dir.join("home"),
        dir.join("run"),
        dir.join("bin"),
        dir.join("ws"),
        dir.join("logs"),
    );
    for d in [&home, &rundir, &bin, &worktree] {
        std::fs::create_dir_all(d).expect("a fixture directory");
    }
    let exits = bin.join("exits");
    dying_daemon(
        &exits,
        &logs,
        "harnessd: said on stderr before it went",
        "exit 3",
    );
    let killed = bin.join("killed");
    dying_daemon(&killed, &logs, "", "kill -9 $$");
    // `ensure` runs `letibot --room` first (see `daemon_record.rs`).
    let room = bin.join("room");
    letibot_tools::testing::write_stub(&room, "#!/bin/sh\nexit 0\n");
    // SAFETY: one test in this binary, set before any thread reads the environment. `$HOME` is the
    // fixture's, so nothing here can reach the operator's store, log or runtime directory, and
    // `$LETIBOT_LOGS_ROOT` is where the daemon - and so its record - is put.
    unsafe {
        std::env::set_var("HOME", &home);
        std::env::remove_var("XDG_CONFIG_HOME");
        std::env::set_var("XDG_RUNTIME_DIR", &rundir);
        std::env::set_var("LETIBOT_BIN", &bin);
        std::env::set_var("LETIBOT_ROOM_SUPERVISOR", &room);
        std::env::set_var(letibot_paths::LOGS_ROOT, &logs);
        std::env::remove_var("LETIBOT_SOCKET");
        std::env::remove_var("LETIBOT_LOG");
        std::env::remove_var("LETIBOT_STORE");
    }

    // It ended by a status, having said why: the refusal has the status, its own words, and the
    // record's last lines.
    std::fs::copy(&exits, bin.join("harnessd")).expect("the stub is the daemon");
    let e = daemon::ensure_with(
        &worktree,
        None,
        "writes-allowed",
        &Placement::Host,
        Some("s-r410-exited"),
    )
    .expect_err("the stub never binds: nothing accepts on the socket");
    assert!(e.contains("with exit status 3"), "{e}");
    assert!(
        e.contains("said on stderr before it went"),
        "the daemon's own words:\n{e}"
    );
    assert!(
        e.contains("start: pid ") && e.contains("session s-r410-exited,"),
        "the record's first line, pid and session:\n{e}"
    );
    assert!(e.contains("step: binding the socket"), "and its last:\n{e}");
    // The scope's stderr went beside the record, in the session's own log directory: a crash
    // before any logging is set up is still recorded there, and the per-folder log is not this
    // daemon's any more.
    let out = logs.join("s-r410-exited/daemon.log");
    assert_eq!(
        std::fs::read_to_string(&out).unwrap_or_default().trim(),
        "harnessd: said on stderr before it went",
        "the daemon's stderr, captured beside its record"
    );
    assert!(
        !home.join("logs").exists(),
        "nothing of a session's daemon went to ~/logs, the per-folder log"
    );

    // Killed, with a word to nobody: the status says so, and the record the daemon wrote before
    // it died is what the refusal has to go on.
    std::fs::copy(&killed, bin.join("harnessd")).expect("the stub is the daemon");
    let e = daemon::ensure_with(
        &worktree,
        None,
        "writes-allowed",
        &Placement::Host,
        Some("s-r410-killed"),
    )
    .expect_err("the stub never binds");
    assert!(
        e.contains("killed by signal 9 (SIGKILL)"),
        "a daemon that said nothing still has a status:\n{e}"
    );
    assert!(
        e.contains("start: pid ") && e.contains("session s-r410-killed,"),
        "and its record:\n{e}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}
