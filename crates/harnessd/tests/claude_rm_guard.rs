//! A deploy replaces the daemon's executable while it runs. The Claude Code session it starts
//! after that still gets an rm guard its shell can run.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

use letibot_sessionlog::client::HeadClient;
use letibot_sessionlog::protocol::Caps;
use serde_json::{Value, json};

const FAKE: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/src/claude_engine/fixtures/fake-claude"
);
const SESSION: &str = "s-rm-guard";

struct Daemon(std::process::Child);
impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn wait_for<T>(what: &str, home: &Path, mut ready: impl FnMut() -> Option<T>) -> T {
    let deadline = Instant::now() + Duration::from_secs(120);
    loop {
        if let Some(t) = ready() {
            return t;
        }
        assert!(
            Instant::now() < deadline,
            "{what} never happened; the daemon said:\n{}",
            std::fs::read_to_string(home.join("daemon.log")).unwrap_or_default()
        );
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn executable(path: &Path, body: &[u8]) {
    letibot_tools::testing::write_exec(path, body);
}

fn start(home: &Path, exe: &Path) -> Daemon {
    let bin = home.join("bin");
    let mut path = vec![bin];
    path.extend(std::env::split_paths(
        &std::env::var_os("PATH").unwrap_or_default(),
    ));
    let child = letibot_testenv::daemon(exe)
        .args(["--engine", "claude", "--role", "leticode", "--no-queue"])
        .args(["--session", SESSION, "--workspace"])
        .arg(home.join("ws"))
        .arg("--store")
        .arg(home.join("store"))
        .arg("--socket")
        .arg(home.join("d.sock"))
        .env("PATH", std::env::join_paths(path).expect("a PATH"))
        .env("HOME", home)
        .env("LETIBOT_LANDING_ROOT", home.join("landing"))
        .env("LETIBOT_NOTES_REPO", home.join("notes"))
        .env("LETIBOT_LOGS_ROOT", home.join("logs"))
        .env("XDG_CONFIG_HOME", home.join(".config"))
        .env("XDG_DATA_HOME", home.join("data"))
        .env("XDG_RUNTIME_DIR", home.join("run"))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(std::fs::File::create(home.join("daemon.log")).expect("the daemon's log"))
        .spawn()
        .expect("harnessd starts");
    Daemon(child)
}

/// The hook's command as Claude Code was handed it, out of the fake's argv log.
fn hook_command(argv: &str) -> Option<String> {
    let (_, rest) = argv.split_once("--settings ")?;
    let settings: Value = serde_json::Deserializer::from_str(rest)
        .into_iter()
        .next()?
        .ok()?;
    settings["hooks"]["PreToolUse"][0]["hooks"][0]["command"]
        .as_str()
        .map(String::from)
}

/// The hook as Claude Code runs it: the command through `sh -c`, the call on stdin.
fn run_hook(hook: &str, bash: &str, cwd: &Path) -> Output {
    let mut child = Command::new("sh")
        .args(["-c", hook])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("sh");
    // A shell that refuses the command never reads this, which is the exit code's to say.
    let _ = child.stdin.take().expect("stdin").write_all(
        json!({"cwd": cwd, "tool_input": {"command": bash}})
            .to_string()
            .as_bytes(),
    );
    child.wait_with_output().expect("the hook ends")
}

/// Start a daemon from a path only a quoted word survives, do `deploy` to its executable, start
/// a Claude Code session, and hold its hook to both answers.
fn the_hook_runs_after(tag: &str, deploy: impl Fn(&Path)) {
    let home: PathBuf = letibot_sessionlog::testing::scratch_root()
        .join(format!("lb-rmg-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&home);
    for sub in ["ws", ".config/letibot", "run", "bin", "it's (here)"] {
        std::fs::create_dir_all(home.join(sub)).expect("the box");
    }
    letibot_tools::testing::copy_exec(&home.join("bin/claude"), Path::new(FAKE));
    executable(
        &home.join("bin/letibot-mcp"),
        b"#!/bin/sh\nexec sleep 600\n",
    );
    let exe = home.join("it's (here)/harnessd");
    letibot_tools::testing::copy_exec(&exe, Path::new(env!("CARGO_BIN_EXE_harnessd")));

    let daemon = start(&home, &exe);
    let caps = || Caps {
        can_decide: true,
        ..Caps::default()
    };
    let (mut head, _hello, _reader) = wait_for("the attach", &home, || {
        HeadClient::attach(home.join("d.sock"), SESSION, 0, "tui", "dead", caps()).ok()
    });
    deploy(&exe);
    head.prompt(0, "hello").expect("a prompt");
    let hook = wait_for("the Claude Code start", &home, || {
        hook_command(&std::fs::read_to_string(home.join("bin/argv")).ok()?)
    });

    let ws = home.join("ws");
    let lets = run_hook(&hook, "ls", &ws);
    assert_eq!(lets.status.code(), Some(0), "`{hook}` refused ls: {lets:?}");
    let refuses = run_hook(&hook, "rm -rf /etc/hosts", &ws);
    assert_eq!(refuses.status.code(), Some(2), "`{hook}`: {refuses:?}");
    let why = String::from_utf8_lossy(&refuses.stderr).into_owned();
    assert!(why.contains("refused by letibot"), "`{hook}`: {why}");

    let _ = head.detach();
    drop(daemon);
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn the_rm_guard_runs_after_a_deploy_replaced_the_daemons_binary() {
    the_hook_runs_after("new", |exe| {
        let next = exe.with_extension("next");
        // Installed under a temp name, then renamed onto the running binary: the deploy stays a
        // rename, and nothing holds the new build open for writing on its way there.
        letibot_tools::testing::copy_exec(&next, Path::new(env!("CARGO_BIN_EXE_harnessd")));
        std::fs::rename(&next, exe).expect("the deploy");
    });
}

/// With no file at the path, only the running image is left to run.
#[cfg(target_os = "linux")]
#[test]
fn the_rm_guard_runs_after_the_daemons_binary_was_removed() {
    the_hook_runs_after("gone", |exe| {
        std::fs::remove_file(exe).expect("the binary goes");
    });
}
