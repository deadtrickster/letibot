//! A daemon that ends in its first second leaves a record naming the cause, in its own log
//! directory: written before anything that can fail, and ended by whatever ends the daemon early.

use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

/// How long a daemon may take to write its record and, in the signal test, to end by one.
const PATIENCE: Duration = Duration::from_secs(60);

/// A scratch directory of this test's own, under the tree's short root.
fn scratch(tag: &str) -> PathBuf {
    let dir = letibot_sessionlog::testing::scratch(&format!("letibot-start-record-{tag}"));
    std::fs::create_dir_all(&dir).expect("a temp dir");
    dir
}

/// The real `harnessd`, with a home, a config directory, a data directory and a logs root of this
/// fixture's own: nothing it writes reaches the operator's, and its record is under `logs/`.
fn harnessd(dir: &Path) -> Command {
    let mut cmd = letibot_testenv::daemon(env!("CARGO_BIN_EXE_harnessd"));
    cmd.env("HOME", dir.join("home"))
        .env("XDG_CONFIG_HOME", dir.join("config"))
        .env("XDG_DATA_HOME", dir.join("data"))
        .env(letibot_paths::LOGS_ROOT, dir.join("logs"))
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    cmd
}

/// Run `harnessd` to its end: the pid it had, and what it said.
fn run(cmd: &mut Command) -> (u32, Output) {
    let child = cmd.spawn().expect("harnessd starts");
    let pid = child.id();
    let out = child.wait_with_output().expect("harnessd ends");
    (pid, out)
}

/// The record of `session`, or the panic that says it was never written: that absence is R410.
fn record(dir: &Path, session: &str) -> String {
    let at = dir
        .join("logs")
        .join(session)
        .join(letibot_paths::START_RECORD);
    std::fs::read_to_string(&at).unwrap_or_else(|e| {
        panic!(
            "no start record at {} ({e}): a daemon that ended in its first second left nothing to \
             read",
            at.display()
        )
    })
}

fn said(out: &Output) -> String {
    format!(
        "stdout: {}\nstderr: {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

/// The names under the fixture's logs root, sorted: what the run made.
fn made(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir.join("logs"))
        .expect("the logs root")
        .map(|e| e.expect("a row").file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

/// Refused at its own flags, before anything is loaded: the record is there anyway. It names the
/// pid, the session and the whole command line, and it ends with the refusal the daemon printed.
#[test]
fn a_daemon_refused_at_its_flags_leaves_a_record_naming_the_cause() {
    let dir = scratch("flags");
    let (pid, out) = run(harnessd(&dir).args(["--session", "s-r410-flags", "--no-such-flag"]));
    assert_eq!(
        out.status.code(),
        Some(1),
        "a refusal is exit 1:\n{}",
        said(&out)
    );
    let text = record(&dir, "s-r410-flags");
    assert!(
        text.contains(&format!("start: pid {pid},")),
        "the pid the process had:\n{text}"
    );
    assert!(
        text.contains("session s-r410-flags,"),
        "the session the line named:\n{text}"
    );
    assert!(
        text.contains("argv: ") && text.contains("--no-such-flag"),
        "the whole command line:\n{text}"
    );
    assert!(
        text.contains("exit 1 after") && text.contains("unknown argument --no-such-flag"),
        "and why it ended, in the daemon's own words:\n{text}"
    );
    // The daemon's own words went to stderr as before: the record is a second copy, for a daemon
    // whose stderr nobody captured.
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("unknown argument --no-such-flag"),
        "{}",
        said(&out)
    );
    // One directory, for the one session named, and nothing beside it.
    assert_eq!(made(&dir), ["s-r410-flags"]);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A line that names no session is recorded under the id the daemon mints for itself: the id is
/// minted with the record, so the directory is the session's own before the session exists. The
/// refusal here comes after the flags are read, which is where such a line's record begins.
#[test]
fn a_daemon_that_names_no_session_records_under_the_id_it_minted() {
    let dir = scratch("minted");
    let (_, out) = run(harnessd(&dir).args(["--one-shot-budget", "5s"]));
    assert_eq!(out.status.code(), Some(1), "{}", said(&out));
    let dirs = made(&dir);
    assert_eq!(
        dirs.len(),
        1,
        "one record, under the one id this daemon minted: {dirs:?}"
    );
    let id = dirs[0].as_str();
    assert!(
        id.starts_with("s-") && id.len() > 10,
        "minted the way every session id is: {id}"
    );
    let text = record(&dir, id);
    assert!(
        text.contains(&format!("session {id},")),
        "the record's directory is the session it names:\n{text}"
    );
    assert!(
        text.contains("exit 1 after") && text.contains("--one-shot-budget names the wall clock"),
        "the refusal:\n{text}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// A store query is no daemon: it answers and goes, and leaves no directory and no record behind.
/// Every `letibot --sessions` would otherwise make one under the operator's data directory.
#[test]
fn a_query_leaves_no_record() {
    let dir = scratch("query");
    let (_, out) = run(harnessd(&dir).args([
        "--store",
        &dir.join("none.db").display().to_string(),
        "--list-sessions",
    ]));
    assert!(
        !dir.join("logs").exists(),
        "a query made a logs root, and would make a record under it on a box that has one:\n{}\n{}",
        out.status,
        said(&out)
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// A daemon that panics in its first second: the cause is on the record, with where it panicked.
/// The seam is a debug build's (`start_record::SEAM`), which is what a test spawns.
#[test]
fn a_daemon_that_panics_at_its_start_leaves_the_cause_on_its_record() {
    let Some(_) = letibot_tokencore::apparatus::present(
        "the start-record panic seam, which this build compiles in only under debug assertions",
        cfg!(debug_assertions),
    ) else {
        return;
    };
    let dir = scratch("panic");
    let (pid, out) = run(harnessd(&dir)
        .args(["--session", "s-r410-panic"])
        .env(letibot_harnessd::start_record::SEAM, "1"));
    assert_eq!(
        out.status.code(),
        Some(101),
        "a panic is exit 101:\n{}",
        said(&out)
    );
    let text = record(&dir, "s-r410-panic");
    assert!(
        text.contains(&format!("start: pid {pid},")) && text.contains("session s-r410-panic,"),
        "written before the panic:\n{text}"
    );
    let line = text
        .lines()
        .find(|l| l.contains("panic: "))
        .unwrap_or_else(|| panic!("no panic line on the record:\n{text}"));
    assert!(
        line.contains(letibot_harnessd::start_record::SEAM_PANIC)
            && line.contains("start_record.rs"),
        "the message and where it was:\n{line}"
    );
    // The hook is the default one's equal on stderr: a panic nobody reads the record of is still
    // a panic on every log that captured the daemon.
    assert!(
        String::from_utf8_lossy(&out.stderr).contains(letibot_harnessd::start_record::SEAM_PANIC),
        "{}",
        said(&out)
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// SIGTERM finds the daemon wherever it is in its start. Before the stop handlers exist a signal
/// killed it with a word to nobody; now the record names the signal on either path - the early
/// one, which ends by the signal, and the orderly one the handlers run.
#[test]
fn a_sigterm_during_the_start_is_on_the_record() {
    let dir = scratch("sigterm");
    for d in ["home/logs", "config/letibot", "ws"] {
        std::fs::create_dir_all(dir.join(d)).expect("a fixture directory");
    }
    // Nothing listens on the discard port, so no request leaves loopback; the provider is only
    // what a daemon is started with (see `daemon_sigterm.rs`).
    std::fs::write(
        dir.join("config/letibot/providers.toml"),
        "[deepseek]\nkey = \"sk-not-used\"\nurl = \"http://127.0.0.1:9/v1/chat/completions\"\n",
    )
    .expect("providers.toml");
    let repo = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("the workspace root");
    let mut child = harnessd(&dir)
        .args([
            "--socket",
            &dir.join("sigterm.sock").display().to_string(),
            "--store",
            &dir.join("sessions.db").display().to_string(),
            "--workspace",
            &dir.join("ws").display().to_string(),
            "--session",
            "s-r410-sigterm",
            "--role",
            "leticode",
            "--provider",
            "deepseek",
        ])
        .current_dir(repo)
        .spawn()
        .expect("harnessd starts");
    let pid = child.id() as libc::pid_t;

    // The signal goes the moment the record exists, which is the daemon's first act.
    let at = dir
        .join("logs/s-r410-sigterm")
        .join(letibot_paths::START_RECORD);
    let deadline = Instant::now() + PATIENCE;
    while !at.exists() {
        assert!(
            Instant::now() < deadline,
            "the daemon never wrote its record"
        );
        std::thread::sleep(Duration::from_millis(1));
    }
    // SAFETY: SIGTERM to the pid this test started.
    assert_eq!(unsafe { libc::kill(pid, libc::SIGTERM) }, 0);
    let deadline = Instant::now() + PATIENCE;
    let status = loop {
        if let Some(status) = child.try_wait().expect("waited") {
            break status;
        }
        assert!(
            Instant::now() < deadline,
            "the daemon is still up {PATIENCE:?} after SIGTERM"
        );
        std::thread::sleep(Duration::from_millis(20));
    };
    let text = record(&dir, "s-r410-sigterm");
    if status.signal() == Some(libc::SIGTERM) {
        eprintln!("the signal landed before the stop handlers existed: {status}");
        assert!(
            text.contains("before the stop handlers were installed"),
            "the early path names itself:\n{text}"
        );
    } else {
        eprintln!("the stop handlers ran the orderly path: {status}");
        assert!(
            status.success() && text.contains("exit 0 after"),
            "an orderly stop closes its record:\n{text}"
        );
    }
    assert!(
        text.contains("SIGTERM"),
        "the record names the signal on either path:\n{text}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}
