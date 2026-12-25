//! The fake `harnessd` must not outlive the case that started it. A case killed outright - a
//! harness timeout, a `cargo test` interrupted - runs no `Drop` and no `kill`, so the fixture polls
//! the pid in `LBT_OWNER` and leaves. Nothing here signals the fake itself.

use std::io::BufRead;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// How long a wait for a CONDITION may take, and never a rate: the fake is python3 on a shared box.
const PATIENCE: Duration = Duration::from_secs(20);

/// A temp directory of this test's own.
fn scratch(tag: &str) -> PathBuf {
    let dir = letibot_sessionlog::testing::scratch_root().join(format!(
        "letibot-fake-daemon-{tag}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));
    std::fs::create_dir_all(&dir).expect("a temp dir");
    dir
}

/// Is `program` on this box's `PATH`?
fn on_path(program: &str) -> bool {
    std::env::var_os("PATH")
        .map(|p| std::env::split_paths(&p).any(|d| d.join(program).is_file()))
        .unwrap_or(false)
}

/// Whether a pid is still on the process table. Linux answers from `/proc`, where a zombie has an
/// entry too: one that exited and was not reaped is not a daemon still listening on a socket.
fn alive(pid: i32) -> bool {
    if let Ok(s) = std::fs::read_to_string(format!("/proc/{pid}/stat")) {
        let rest = &s[s.rfind(')').map_or(0, |i| i + 1)..];
        return !matches!(rest.trim_start().chars().next(), Some('Z' | 'X'));
    }
    if Path::new("/proc/self/stat").exists() {
        return false; // no entry in a `/proc` that is there: the pid is gone
    }
    // SAFETY: signal 0 asks whether a pid exists and sends nothing.
    unsafe { libc::kill(pid, 0) == 0 }
}

/// The death no guard is standing in for. The owner is a child of this test so the test can end
/// it the rude way, and the fake is the stub the bridge's own tests write, so what is proved here
/// is the fixture they start and not a copy of it.
#[test]
fn a_fake_daemon_leaves_when_the_run_that_started_it_is_killed() {
    let Some(_) = letibot_tokencore::apparatus::present(
        "python3, which the fake daemon binds its socket with",
        on_path("python3"),
    ) else {
        return;
    };
    let dir = scratch("owner");
    let bin = dir.join("bin");
    std::fs::create_dir_all(&bin).expect("a fixture directory");
    let stub = bin.join("harnessd");
    letibot_tools::testing::write_fake_harnessd(&stub);
    let socket = dir.join("harnessd.sock");

    let mut owner = Command::new("bash")
        .arg("-c")
        .arg(format!(
            "LBT_OWNER=$$; export LBT_OWNER\n\
             '{}' --socket '{}' >/dev/null 2>&1 &\n\
             echo \"$$ $!\"\n\
             wait",
            stub.display(),
            socket.display()
        ))
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("the owner starts");
    let mut line = String::new();
    std::io::BufReader::new(owner.stdout.take().expect("the owner's stdout"))
        .read_line(&mut line)
        .expect("the owner names itself and the fake");
    let mut pids = line.split_whitespace();
    let owner_pid: i32 = pids
        .next()
        .expect("the owner's pid")
        .parse()
        .expect("a pid");
    let fake_pid: i32 = pids.next().expect("the fake's pid").parse().expect("a pid");

    let deadline = Instant::now() + PATIENCE;
    while UnixStream::connect(&socket).is_err() {
        assert!(Instant::now() < deadline, "the fake never listened: {line}");
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(
        alive(fake_pid),
        "the fake is up while its owner lives: pid {fake_pid}"
    );

    // The owner, not the fake: this is the death nothing in the test can run a kill for.
    // SAFETY: SIGKILL to a pid this test started.
    assert_eq!(unsafe { libc::kill(owner_pid, libc::SIGKILL) }, 0);
    let _ = owner.wait();
    let deadline = Instant::now() + PATIENCE;
    while alive(fake_pid) {
        assert!(
            Instant::now() < deadline,
            "the fake outlived the owner that started it: pid {fake_pid}"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
    let _ = std::fs::remove_dir_all(&dir);
}
