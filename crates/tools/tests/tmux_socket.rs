//! A session's own tmux server: a bare `tmux` in a tool call reaches a server the session
//! started, and never the operator's.
//!
//! MEASURED 2026-12-02 on lab2x1: a subagent at `allow-all` ran `cd /tmp && tmux kill-server` and
//! took the operator's whole byobu server with it - every window, and the heads on it - because a
//! bare `tmux` resolves `/tmp/tmux-<uid>/default`, which is the operator's socket. An allow-all
//! session must not be able to reach it at all, so every session's commands carry `TMUX_TMPDIR`
//! into a directory of their own and no `TMUX`.

use letibot_tools::exec::{ProcessHost, tmux};
use letibot_tools::testing::{Harness, runner_harness};
use letibot_transcript::ToolOutcome;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

/// A tmux this box has, or the skip said out loud through `apparatus` - a green run on a box
/// without tmux would be a test that measured nothing.
fn a_tmux() -> bool {
    let there = Command::new("/bin/sh")
        .args(["-c", "command -v tmux"])
        .output()
        .is_ok_and(|o| o.status.success());
    letibot_tokencore::apparatus::present("a tmux on this box's PATH", there).is_some()
}

/// The runner harness, or the skip a box with no cgroup v2 subtree gets: `runner_harness` refuses
/// to exist without one, which is the same skip the tests around this file make.
fn a_runner(name: &str) -> Option<Harness> {
    match runner_harness() {
        Ok(h) => Some(h),
        Err(e) => {
            eprintln!("{name}: no cgroup v2 subtree here: {e}");
            letibot_tokencore::apparatus::absent("a cgroup v2 subtree this user may write");
            None
        }
    }
}

/// One tmux of our own, on a base of our own, as any client of that server would run it.
fn tmux_at(base: &Path, args: &[&str]) -> Output {
    Command::new("tmux")
        // The test process may itself be inside a tmux pane, and `TMUX` - a client's own socket
        // path - wins over `TMUX_TMPDIR`. Unset, or this measures the operator's server.
        .env_remove(tmux::CLIENT)
        .env(tmux::SOCKET_DIR, base)
        .args(args)
        .output()
        .expect("tmux runs")
}

fn said(out: &Output) -> String {
    format!(
        "{}\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

/// `tmux new-session -d` on `base`, answering the SERVER's own pid - the fact the survival
/// assertion is about.
fn a_server_on(base: &Path, name: &str) -> u32 {
    let start = tmux_at(base, &["new-session", "-d", "-s", name, "sleep 300"]);
    assert!(start.status.success(), "{}", said(&start));
    let pid = tmux_at(base, &["display-message", "-p", "-t", name, "#{pid}"]);
    assert!(pid.status.success(), "{}", said(&pid));
    String::from_utf8_lossy(&pid.stdout)
        .trim()
        .parse()
        .expect("tmux answers its server's pid")
}

/// Whether that pid is a live process. `kill -0` is the question, and it is asked of pid 1's
/// neighbour rather than by polling: a process that is gone answers ESRCH.
fn alive(pid: u32) -> bool {
    Command::new("/bin/sh")
        .args(["-c", &format!("kill -0 {pid} 2>/dev/null")])
        .status()
        .is_ok_and(|s| s.success())
}

/// The session's own directory, named the way a daemon names one: under ONE owner root, one per
/// session id (`<root>/<session>/tmp/spill`) - so two ids are two directories under the same root,
/// exactly as a parent's and its subagent's are.
fn session_spill(root: &Path, id: &str) -> PathBuf {
    root.join(id).join("tmp").join("spill")
}

fn wait_until(what: &str, mut done: impl FnMut() -> bool) {
    let start = std::time::Instant::now();
    while start.elapsed() < std::time::Duration::from_secs(20) {
        if done() {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(25));
    }
    panic!("timed out waiting for {what}");
}

/// The defect, in one test: `tmux kill-server` through the real `bash` tool ends the session's own
/// server and leaves a server it did not start - here, one on a second `TMUX_TMPDIR` standing for
/// the operator's - alive.
#[test]
fn a_kill_server_in_a_session_leaves_a_server_it_did_not_start_alone() {
    if !a_tmux() {
        return;
    }
    let Some(mut h) = a_runner("tmux-kill-server") else {
        return;
    };
    let host = h
        .processes
        .clone()
        .expect("the runner harness has a process host");
    let base = tmux::own_server(&session_spill(h.root(), "s-tmux"), None);
    host.set_tmux_env(base.clone());
    let own_base = PathBuf::from(&base[0].1);

    // The operator's, in its own directory: a second `TMUX_TMPDIR` is a second server.
    let theirs_dir = h.root().join("theirs");
    std::fs::create_dir_all(&theirs_dir).unwrap();
    let theirs = a_server_on(&theirs_dir, "theirs");
    // And the session's own, so the kill is seen to DO something rather than to be a command that
    // never ran.
    let own_pid = a_server_on(&own_base, "mine");
    assert_ne!(own_pid, theirs, "one server, measured twice");

    let r = h.call(
        "bash",
        &serde_json::json!({ "command": "tmux kill-server; echo rc=$?" }).to_string(),
    );
    assert!(
        matches!(r.outcome, ToolOutcome::Ok),
        "the command must run: {}",
        r.render()
    );
    assert!(r.render().contains("rc=0"), "{}", r.render());

    // The server the session started is gone: tmux answers no server on that base at all.
    let mine = tmux_at(&own_base, &["has-session", "-t", "mine"]);
    assert!(
        !mine.status.success(),
        "kill-server must end the session's OWN server: {}",
        said(&mine)
    );
    // The one it did not start is untouched, by pid.
    assert!(
        alive(theirs),
        "pid {theirs} was the operator's, and a session's `tmux kill-server` ended it"
    );
    let still = tmux_at(&theirs_dir, &["has-session", "-t", "theirs"]);
    assert!(still.status.success(), "{}", said(&still));

    let _ = tmux_at(&theirs_dir, &["kill-server"]);
}

/// The environment the process received - read inside it, not off a constant: `TMUX_TMPDIR` is
/// the directory this session was given, and `TMUX` is not there at all.
#[test]
fn a_commands_environment_names_the_sessions_own_directory_and_no_client() {
    if !a_tmux() {
        return;
    }
    let Some(mut h) = a_runner("own-tmux-env") else {
        return;
    };
    let host = h.processes.clone().expect("the process host");
    let base = tmux::own_server(&session_spill(h.root(), "s-env"), None);
    host.set_tmux_env(base.clone());
    let mine = base[0].1.clone();

    // A project `.env`, a perimeter pair or a call's own env naming the socket must not win: the
    // answer is this session's, and `TMUX` is nobody's to hand in.
    host.set_standing_env(vec![
        (
            tmux::CLIENT.to_string(),
            "/tmp/tmux-501/default,1,0".to_string(),
        ),
        (tmux::SOCKET_DIR.to_string(), "/tmp".to_string()),
    ]);

    let r = h.call(
        "bash",
        &serde_json::json!({
            "command": "printf 'tmpdir=[%s]\\nclient=[%s]\\n' \"$TMUX_TMPDIR\" \"${TMUX-unset}\""
        })
        .to_string(),
    );
    let body = r.render();
    assert!(body.contains(&format!("tmpdir=[{mine}]")), "{body}");
    assert!(
        body.contains("client=[unset]"),
        "`TMUX` is a socket path and it wins over `TMUX_TMPDIR`; nothing may put one back: {body}"
    );
    // The third door off this host: a monitor's `command` is spawned with exactly this list, and a
    // watch is a command a model wrote.
    let monitor = host.command_env().expect("the seat's pairs");
    assert!(
        monitor
            .iter()
            .any(|(k, v)| k == tmux::SOCKET_DIR && v == &mine),
        "a monitor's command must carry the session's own socket too: {monitor:?}"
    );
}

/// A background job is the same door: `bash` and a job are one spawn, and this is the assertion
/// that the env reaches the job too, read from the file the job wrote.
#[test]
fn a_background_job_carries_the_same_environment() {
    if !a_tmux() {
        return;
    }
    let Some(mut h) = a_runner("own-tmux-job") else {
        return;
    };
    let host = h.processes.clone().expect("the process host");
    let base = tmux::own_server(&session_spill(h.root(), "s-job"), None);
    host.set_tmux_env(base.clone());
    let mine = base[0].1.clone();

    let out = h.root().join("job-env.txt");
    let r = h.call(
        "bash",
        &serde_json::json!({
            "command": format!("printf '%s|%s' \"$TMUX_TMPDIR\" \"${{TMUX-unset}}\" > {}", out.display()),
            "background": true,
        })
        .to_string(),
    );
    assert!(
        matches!(r.outcome, ToolOutcome::Backgrounded { .. }),
        "{}",
        r.render()
    );
    wait_until("the job to write its environment", || {
        std::fs::read_to_string(&out).is_ok_and(|s| !s.is_empty())
    });
    assert_eq!(
        std::fs::read_to_string(&out).unwrap(),
        format!("{mine}|unset"),
        "a job's environment is the session's, or the door is two doors"
    );
}

/// A child session is another session: its `/tmp/spill` is its own, so its tmux server is its own,
/// and neither session's `kill-server` reaches the other's - in both directions, each through a
/// real tool call.
#[test]
fn a_childs_tool_call_reaches_only_its_own_socket() {
    if !a_tmux() {
        return;
    }
    let Some(mut parent) = a_runner("tmux-parent") else {
        return;
    };
    let Some(mut child) = a_runner("tmux-child") else {
        return;
    };
    // The two ids a `task` spawn writes, under ONE owner root as a daemon puts them.
    let parent_base = tmux::own_server(&session_spill(parent.root(), "s-parent"), None);
    let child_base = tmux::own_server(&session_spill(parent.root(), "s-parent-sub-1"), None);
    assert_ne!(
        parent_base[0].1, child_base[0].1,
        "two sessions, one socket"
    );
    parent
        .processes
        .clone()
        .expect("the parent's host")
        .set_tmux_env(parent_base.clone());
    child
        .processes
        .clone()
        .expect("the child's host")
        .set_tmux_env(child_base.clone());

    let parent_dir = PathBuf::from(&parent_base[0].1);
    let child_dir = PathBuf::from(&child_base[0].1);
    // A server another session started, standing for the operator's: it is the one that must
    // survive whatever a session's tool call does.
    let parent_server = a_server_on(&parent_dir, "parent-work");

    // The child's own call: it starts a server of its own and ends it, and neither is the parent's.
    let made = child.call(
        "bash",
        &serde_json::json!({ "command": "tmux new-session -d -s child-work 'sleep 60' && tmux kill-server" })
            .to_string(),
    );
    assert!(matches!(made.outcome, ToolOutcome::Ok), "{}", made.render());
    assert!(
        alive(parent_server),
        "pid {parent_server} was started outside the child, and the child's command ended it"
    );
    let kept = tmux_at(&parent_dir, &["has-session", "-t", "parent-work"]);
    assert!(kept.status.success(), "{}", said(&kept));
    // And the child's own server went with its command: the call reached a socket, not nothing.
    let gone = tmux_at(&child_dir, &["list-sessions"]);
    assert!(!gone.status.success(), "{}", said(&gone));

    // The other direction: a server the child started survives the parent's `kill-server`.
    let child_server = a_server_on(&child_dir, "child-work");
    let killed = parent.call(
        "bash",
        &serde_json::json!({ "command": "tmux kill-server" }).to_string(),
    );
    assert!(
        matches!(killed.outcome, ToolOutcome::Ok),
        "{}",
        killed.render()
    );
    assert!(
        alive(child_server),
        "pid {child_server} is the child's own server, and the parent's command ended it"
    );
    let still = tmux_at(&child_dir, &["has-session", "-t", "child-work"]);
    assert!(still.status.success(), "{}", said(&still));

    let _ = tmux_at(&child_dir, &["kill-server"]);
    let _ = tmux_at(&parent_dir, &["kill-server"]);
}
