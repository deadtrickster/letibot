//! A daemon started by a process that had the stop signals blocked still takes its stop.
//!
//! `letibot-mcp` blocks SIGTERM around the daemons it starts, and a signal MASK survives `exec`:
//! the daemon inherits it, every thread it spawns inherits it, and its SIGTERM stays pending for
//! ever - only SIGKILL takes it. Measured here: two `--parent-seat` daemons were still up 30s
//! after SIGTERM, with no `signal:` line, and `letibot --restart` spent its turn for nothing.
//!
//! `pre_exec` sets the mask, which is the state the bridge hands a daemon over.

use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Stdio};
use std::time::{Duration, Instant};

/// How long a live daemon may take to start and reach its worker.
const PATIENCE: Duration = Duration::from_secs(90);

/// How long a stop may take, and it is the daemon's own `SERVE_EXIT_GRACE` plus the drain.
const STOP_BUDGET: Duration = Duration::from_secs(45);

fn scratch(tag: &str) -> PathBuf {
    let dir = letibot_sessionlog::testing::scratch(&format!("letibot-blocked-signals-{tag}"));
    std::fs::create_dir_all(&dir).expect("temp dir");
    dir
}

/// A daemon dead whatever happens to the test: every failure here is a panic, and a plain `Child`
/// would leave the daemon on the box's temp space with its socket bound.
struct Daemon(Child);

impl std::ops::Deref for Daemon {
    type Target = Child;
    fn deref(&self) -> &Child {
        &self.0
    }
}

impl std::ops::DerefMut for Daemon {
    fn deref_mut(&mut self) -> &mut Child {
        &mut self.0
    }
}

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// The daemon, with SIGTERM and SIGHUP blocked across its `exec` when `blocked` - exactly what
/// `letibot-mcp` leaves in the mask of the daemon it starts.
fn start(
    dir: &Path,
    log: &Path,
    socket: &Path,
    store: &Path,
    session: &str,
    blocked: bool,
) -> Child {
    let out = std::fs::File::create(log).expect("the log file");
    let err = out.try_clone().expect("a second handle on the log");
    let repo = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(|p| p.parent())
        .expect("the workspace root");
    let home = dir.join("home");
    std::fs::create_dir_all(&home).expect("a home with no config in it");
    let mut cmd = letibot_testenv::daemon(env!("CARGO_BIN_EXE_harnessd"));
    cmd.arg("--socket")
        .arg(socket)
        .arg("--store")
        .arg(store)
        .arg("--workspace")
        .arg(dir)
        .arg("--session")
        .arg(session)
        .arg("--role")
        .arg("leticode")
        .arg("--bash")
        .arg("--adjudicator")
        .arg("console")
        .arg("--endpoint")
        .arg("127.0.0.1:1")
        .current_dir(repo)
        .env("HOME", &home)
        .env("LETIBOT_LANDING_ROOT", home.join("landing"))
        .env("LETIBOT_NOTES_REPO", home.join("notes"))
        .env("LETIBOT_LOGS_ROOT", home.join("logs"))
        .env("XDG_RUNTIME_DIR", dir)
        .stdin(Stdio::null())
        .stdout(Stdio::from(out))
        .stderr(Stdio::from(err));
    if blocked {
        // SAFETY: `pthread_sigmask` touches a `sigset_t` built on the stack of the child between
        // `fork` and `exec`; it allocates nothing and takes no lock.
        unsafe {
            cmd.pre_exec(|| {
                let mut set: libc::sigset_t = std::mem::zeroed();
                libc::sigemptyset(&mut set);
                libc::sigaddset(&mut set, libc::SIGTERM);
                libc::sigaddset(&mut set, libc::SIGHUP);
                libc::pthread_sigmask(libc::SIG_BLOCK, &set, std::ptr::null_mut());
                Ok(())
            });
        }
    }
    cmd.spawn().expect("harnessd starts")
}

/// The daemon is past its start and waiting for a head - the last line of its boot, printed after
/// `catch_signals` has armed the handlers the stop needs.
fn await_serving(socket: &Path, log: &Path, daemon: &mut Child) {
    let deadline = Instant::now() + PATIENCE;
    loop {
        let up = std::os::unix::net::UnixStream::connect(socket).is_ok();
        let said = std::fs::read_to_string(log).unwrap_or_default();
        if up && said.contains("waiting for a head") {
            return;
        }
        if Instant::now() > deadline {
            let _ = daemon.kill();
            panic!("the daemon never served {socket:?}; its own words were:\n{said}");
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// SIGTERM it and say whether it went inside `within`, with the log after the wait.
fn stops_on_signal(daemon: &mut Child, log: &Path, within: Duration) -> (bool, String) {
    let pid = i32::try_from(daemon.id()).expect("a pid fits in a c_int");
    // SAFETY: `kill` takes a pid this test spawned and a signal number.
    unsafe {
        libc::kill(pid, libc::SIGTERM);
    }
    let deadline = Instant::now() + within;
    loop {
        match daemon.try_wait() {
            Ok(Some(_)) => return (true, std::fs::read_to_string(log).unwrap_or_default()),
            Ok(None) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(100));
            }
            _ => return (false, std::fs::read_to_string(log).unwrap_or_default()),
        }
    }
}

/// The control: a daemon whose mask nobody touched takes the stop it always took. This is the case
/// `tests/launcher.sh` and every shell-started daemon rely on.
#[test]
fn a_daemon_started_with_no_mask_takes_its_stop() {
    let dir = scratch("plain");
    let log = dir.join("harnessd.stderr");
    let socket = dir.join("harnessd.sock");
    let store = dir.join("store");
    let mut daemon = Daemon(start(&dir, &log, &socket, &store, "blocked-plain", false));
    await_serving(&socket, &log, &mut daemon);
    let (gone, said) = stops_on_signal(&mut daemon, &log, STOP_BUDGET);
    assert!(gone, "a daemon must take SIGTERM; it said:\n{said}");
    assert!(
        said.contains("harnessd: SIGTERM"),
        "the stop must be the handler's, not a signal that ended the process:\n{said}"
    );
    assert!(
        said.contains("stopping: done"),
        "the stop must run to its end:\n{said}"
    );
}

/// The defect: a daemon inheriting `letibot-mcp`'s blocked mask never hears SIGTERM. Only SIGKILL
/// took it, so `letibot --stop` spent its thirty seconds and `--restart`'s second step never ran.
#[test]
fn a_daemon_started_with_sigterm_blocked_still_takes_it() {
    let dir = scratch("blocked");
    let log = dir.join("harnessd.stderr");
    let socket = dir.join("harnessd.sock");
    let store = dir.join("store");
    let mut daemon = Daemon(start(&dir, &log, &socket, &store, "blocked-mask", true));
    await_serving(&socket, &log, &mut daemon);
    let (gone, said) = stops_on_signal(&mut daemon, &log, STOP_BUDGET);
    assert!(
        gone,
        "a daemon whose parent blocked SIGTERM is still up {}s after it: the mask survived `exec` \
         and the stop was never heard. It said:\n{said}",
        STOP_BUDGET.as_secs()
    );
    assert!(
        said.contains("harnessd: SIGTERM"),
        "the stop must be the handler's, not a signal that ended the process:\n{said}"
    );
    assert!(
        said.contains("stopping: done"),
        "the stop must run to its end:\n{said}"
    );
}
