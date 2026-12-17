//! A running daemon changes its own log level over the socket, live: `warn` prints the periodic
//! memwatch reading not at all, `/log-level debug` makes the NEXT one print, and `/log-level warn`
//! makes the one after it stop. The switch is the daemon's process acting on itself - no restart,
//! no session opened, no second daemon - which is the whole claim this test is for.
//!
//! The observable is the daemon's own stderr (its log): memwatch's per-minute line is the `debug`
//! class, so it is absent at the default `warn`, appears within a tick or two of switching to
//! `debug`, and goes quiet again on switching back. `LETIBOT_MEMWATCH_SECS=1` makes a tick one
//! second so the test waits seconds, not minutes.

use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use letibot_sessionlog::event::SessionEvent;
use letibot_sessionlog::protocol::{Caps, ClientFrame, PROTOCOL_VERSION, ServerFrame};
use letibot_sessionlog::testing::scratch_root;
use letibot_sessionlog::wire::{FrameReader, FrameWriter};

/// The session the daemon opens for itself. Its name is incidental: the log level is a fact of the
/// daemon, not of the session, so any session the slash lands on answers for the whole process.
const SESSION: &str = "s-loglevel";

/// A daemon, killed and reaped on the way out however the test ends.
struct Daemon(std::process::Child);

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn scratch() -> PathBuf {
    static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let d = scratch_root().join(format!(
        "lb-log-level-{}-{}",
        std::process::id(),
        SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ));
    let _ = std::fs::remove_dir_all(&d);
    for sub in ["ws", ".config/letibot", "run"] {
        std::fs::create_dir_all(d.join(sub)).expect("a fixture directory");
    }
    d
}

/// The daemon, started the way the launcher starts one for a folder, with memwatch ticking every
/// second so the test waits seconds. Its stderr is the log this test reads.
fn start(home: &Path) -> Daemon {
    let socket = home.join("d.sock");
    let _ = std::fs::remove_file(&socket);
    let child = letibot_testenv::daemon(env!("CARGO_BIN_EXE_harnessd"))
        .args([
            "--provider",
            "deepseek",
            "--model",
            "deepseek-flash",
            "--role",
            "leticode",
            "--no-queue",
        ])
        .args(["--session", SESSION, "--workspace"])
        .arg(home.join("ws"))
        // A throwaway store directory: `shared.db` and this folder's own project file land here.
        .arg("--store")
        .arg(home.join("store"))
        .arg("--socket")
        .arg(&socket)
        .env("HOME", home)
        .env("LETIBOT_LANDING_ROOT", home.join("landing"))
        .env("LETIBOT_NOTES_REPO", home.join("notes"))
        .env("LETIBOT_LOGS_ROOT", home.join("logs"))
        .env("XDG_CONFIG_HOME", home.join(".config"))
        .env("XDG_RUNTIME_DIR", home.join("run"))
        // One second a tick, so a switch shows in the log within the test's patience.
        .env("LETIBOT_MEMWATCH_SECS", "1")
        // The metrics writer beside the store records one `mem.sample` every fifth memwatch tick:
        // the test's proof that ticks happened while the level was quiet, without a sleep.
        .env("LETIBOT_METRICS_DB", home.join("metrics.db"))
        .env_remove("DEEPSEEK_API_KEY")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::fs::File::create(home.join("daemon.log")).expect("the daemon's log"))
        .spawn()
        .expect("harnessd starts");
    let daemon = Daemon(child);
    let deadline = Instant::now() + PATIENCE;
    while !socket.exists() {
        assert!(
            Instant::now() < deadline,
            "the daemon never bound its socket"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
    daemon
}

/// Attach as a head would (a bare attach, which lands on the daemon's own session) and hand back
/// the pair that speaks the wire. The socket is bound before the session is opened, so a connect
/// can be reset while the daemon is still starting: retry until it seats us, within the test's
/// patience. The read timeout is the test's patience: a daemon that stops answering ends the
/// test rather than hanging it.
fn attach(socket: &Path) -> (FrameWriter<UnixStream>, FrameReader<UnixStream>) {
    let deadline = Instant::now() + PATIENCE;
    loop {
        match attach_once(socket) {
            Ok(pair) => return pair,
            Err(why) => {
                assert!(Instant::now() < deadline, "{why}");
                std::thread::sleep(Duration::from_millis(20));
            }
        }
    }
}

/// One attempt at the attach: the pair, or the error that says the daemon was not ready yet.
fn attach_once(
    socket: &Path,
) -> Result<(FrameWriter<UnixStream>, FrameReader<UnixStream>), String> {
    let stream = UnixStream::connect(socket).map_err(|e| e.to_string())?;
    stream
        .set_read_timeout(Some(PATIENCE))
        .map_err(|e| e.to_string())?;
    let mut reader = FrameReader::new(stream.try_clone().map_err(|e| e.to_string())?);
    let mut writer = FrameWriter::new(stream);
    writer
        .write(&ClientFrame::Attach {
            protocol_version: PROTOCOL_VERSION,
            // A bare attach: the daemon's own session, whichever it is.
            session_id: String::new(),
            since_seq: 0,
            kind: "tui".into(),
            identity: "dead".into(),
            caps: Caps::default(),
        })
        .map_err(|e| e.to_string())?;
    match reader.read::<ServerFrame>() {
        Ok(ServerFrame::Hello { .. }) => Ok((writer, reader)),
        Ok(ServerFrame::Bye { reason }) => panic!("the daemon would not seat this head: {reason}"),
        Ok(other) => panic!("the daemon answered the attach with {other:?}, not a Hello"),
        Err(e) => Err(format!("the attach could not be read: {e}")),
    }
}

/// Send one `/log-level` line and the daemon's answer to it: the `SessionEvent::Warning` whose
/// detail echoes the line, the same frame a head draws. Everything else on the stream - the
/// submit's ack, any live event - is passed over.
fn slash(
    reader: &mut FrameReader<UnixStream>,
    writer: &mut FrameWriter<UnixStream>,
    line: &str,
) -> String {
    writer
        .write(&ClientFrame::Slash {
            client_request_id: format!("req-{line}"),
            expected_seq: 0,
            line: line.to_string(),
        })
        .expect("the slash is sent");
    let echo = format!("/{}", line);
    let deadline = Instant::now() + PATIENCE;
    loop {
        assert!(
            Instant::now() < deadline,
            "the daemon never answered `{line}`"
        );
        match reader.read::<ServerFrame>() {
            Ok(ServerFrame::Event(env)) => {
                if let SessionEvent::Warning { code, detail, .. } = env.event
                    && code.starts_with("slash")
                    && detail.starts_with(&echo)
                {
                    return detail;
                }
            }
            Ok(ServerFrame::Bye { reason }) => panic!("the daemon closed the connection: {reason}"),
            // The submit's ack, and any live event: not the answer, so passed over.
            Ok(_) => {}
            Err(e) => panic!("the answer to `{line}` could not be read: {e}"),
        }
    }
}

/// The daemon's log as bytes, lossily: a line half-written while this reads must not fail the test.
fn log_text(path: &Path) -> String {
    std::fs::read(path)
        .map(|b| String::from_utf8_lossy(&b).into_owned())
        .unwrap_or_default()
}

/// How many periodic `memwatch: rss ...` readings the log holds - the debug class this test
/// watches. The alarm lines (`MEMORY CREEP`, `BOUND BROKEN`, `CENSUS`) print at every level and
/// are a fact about the box, not the reading this switch silences.
fn memwatch_lines(text: &str) -> usize {
    text.lines()
        .filter(|l| l.starts_with("memwatch: rss "))
        .count()
}

/// How many `mem.sample` rows the daemon's metrics writer has stored, or 0 before the file or
/// table exists. A memwatch tick writes one every fifth tick regardless of the log level, so a
/// rise is a tick that happened even while nothing printed.
fn mem_samples(db: &Path) -> i64 {
    let Ok(conn) = letibot_metrics::store::rusqlite::Connection::open_with_flags(
        db,
        letibot_metrics::store::rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    ) else {
        return 0;
    };
    let _ = conn.busy_timeout(Duration::from_millis(2000));
    conn.query_row(
        "SELECT COUNT(*) FROM event WHERE kind = 'mem.sample'",
        [],
        |row| row.get(0),
    )
    .unwrap_or(0)
}

/// How long a test waits for a fact that should arrive: a loaded box stretches a tick by seconds.
const PATIENCE: Duration = Duration::from_secs(120);

/// Wait until `cond` holds, failing by name at the deadline rather than spinning for ever.
fn wait_for(what: &str, cond: impl Fn() -> bool) {
    let started = Instant::now();
    loop {
        if cond() {
            return;
        }
        assert!(
            started.elapsed() < PATIENCE,
            "waited {PATIENCE:?} for {what}"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn a_running_daemon_moves_its_log_level_live_and_the_log_follows() {
    let home = scratch();
    std::fs::write(
        home.join(".config/letibot/providers.toml"),
        // A door on loopback with a key: this test never runs a turn, and no listener is needed.
        "[deepseek]\nkey = \"sk-test\"\nurl = \"http://127.0.0.1:9/v1/chat/completions\"\n",
    )
    .expect("providers.toml");

    let socket = home.join("d.sock");
    let mut daemon = start(&home);
    let log = home.join("daemon.log");
    let (mut writer, mut reader) = attach(&socket);

    // The default is `warn`, and `warn` is quiet: wait for a tick to be recorded (the metrics
    // sample) and memwatch's reading - the line that took a box's log to 20 MB - is not there.
    // This is the baseline the switch is measured against, so a daemon that printed it at the
    // default would fail here, not below.
    let metrics = home.join("metrics.db");
    wait_for("memwatch's first tick at `warn`", || {
        mem_samples(&metrics) >= 1
    });
    assert_eq!(
        memwatch_lines(&log_text(&log)),
        0,
        "the default `warn` level prints no memwatch reading; the log had one:\n{}",
        log_text(&log)
    );

    // Switch to `debug` over the socket. The answer names the move, and the daemon's own log says
    // it at the warn class so the change is never silent.
    let answer = slash(&mut reader, &mut writer, "log-level debug");
    assert!(
        answer.contains("log level is now `debug`") && answer.contains("(was `warn`)"),
        "the daemon said the level moved from warn to debug: {answer}"
    );

    // The next readings print: wait for the log to gain one.
    wait_for("memwatch's reading after switching to `debug`", || {
        memwatch_lines(&log_text(&log)) > 0
    });
    let after_debug = memwatch_lines(&log_text(&log));
    assert!(
        after_debug > 0,
        "switching to `debug` made memwatch's reading print, and none appeared"
    );

    // Switch back to `warn`. A reading already in flight is written before the next recorded
    // sample; take the count there, then wait for another sample - five more ticks that must
    // print nothing at all.
    let answer = slash(&mut reader, &mut writer, "log-level warn");
    assert!(
        answer.contains("log level is now `warn`") && answer.contains("(was `debug`)"),
        "the daemon said the level moved from debug back to warn: {answer}"
    );
    let samples = mem_samples(&metrics);
    wait_for("a memwatch sample after switching to `warn`", || {
        mem_samples(&metrics) > samples
    });
    let before = memwatch_lines(&log_text(&log));
    let samples = mem_samples(&metrics);
    wait_for("the next memwatch sample at `warn`", || {
        mem_samples(&metrics) > samples
    });
    let after = memwatch_lines(&log_text(&log));
    assert_eq!(
        after, before,
        "switching back to `warn` silenced memwatch, but {after} readings are in the log where \
         {before} were"
    );

    // The read form reports the level now, and a word that is not a level is refused by name -
    // both over the same socket, with no restart between any of it.
    let answer = slash(&mut reader, &mut writer, "log-level");
    assert!(
        answer.contains("this daemon's log level is `warn`"),
        "the read form reports the current level: {answer}"
    );
    let answer = slash(&mut reader, &mut writer, "log-level verbose");
    assert!(
        answer.contains("`verbose` is not a level"),
        "a word that is not a level is refused by name: {answer}"
    );

    // The switch lived in the process: the daemon is still up and still serving, which is the
    // point - a level change is not a restart.
    assert!(
        daemon.0.try_wait().ok().flatten().is_none(),
        "the daemon exited; a log-level switch must not end it"
    );
}
