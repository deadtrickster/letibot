//! The last session a package daemon holds is stopped → the daemon leaves.
//!
//! Measured on 2026-12-28 22:40: `leticode_stop` closed the session and the worktree's daemon
//! stayed up on its OLD build. The next `leticode_start` on that worktree reattached to it
//! (`daemon_started: false`), so stop + start could not move a package onto a newly installed
//! build, and the seat had to SIGTERM the daemon by pid. The daemon holds nothing once its last
//! session is closed and it was started for that package, so the idle window is not worth
//! waiting out: the close is the moment to go.
//!
//! The window here is ten minutes, so nothing but the close can end the daemon: a run that fails
//! the rule is a daemon that is still serving at the end of the test.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use letibot_sessionlog::client::HeadClient;
use letibot_sessionlog::protocol::{Caps, NOTE_SESSION_CLOSED, ServerFrame};

mod support;

use support::stub::{answer_probe, is_probe};

/// The one session this daemon is started with, and the daemon's own.
const ONLY: &str = "s-only";

/// How long this daemon says it stays up with nothing to do. Long on purpose: the test measures
/// the close ending it, not the window.
const IDLE_EXIT_SECS: &str = "600";

/// A fake provider on loopback answering every request with one short message, counting them.
fn fake() -> (String, Arc<Mutex<usize>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!(
        "http://{}/v1/chat/completions",
        listener.local_addr().unwrap()
    );
    let n = Arc::new(Mutex::new(0usize));
    let seen = n.clone();
    std::thread::spawn(move || {
        for conn in listener.incoming() {
            let Ok(conn) = conn else { continue };
            let seen = seen.clone();
            std::thread::spawn(move || {
                let _ = answer(conn, &seen);
            });
        }
    });
    (url, n)
}

fn answer(mut conn: std::net::TcpStream, seen: &Mutex<usize>) -> std::io::Result<()> {
    let mut reader = BufReader::new(conn.try_clone()?);
    let mut line = String::new();
    if reader.read_line(&mut line)? == 0 {
        return Ok(());
    }
    let mut len = 0usize;
    loop {
        let mut h = String::new();
        if reader.read_line(&mut h)? == 0 {
            return Ok(());
        }
        let h = h.trim_end();
        if h.is_empty() {
            break;
        }
        if let Some(v) = h.to_ascii_lowercase().strip_prefix("content-length:") {
            len = v.trim().parse().unwrap_or(0);
        }
    }
    let mut body = vec![0u8; len];
    reader.read_exact(&mut body)?;
    if is_probe(&line, &String::from_utf8_lossy(&body)) {
        return answer_probe(conn);
    }
    *seen.lock().unwrap_or_else(|e| e.into_inner()) += 1;
    let mut sse = String::new();
    for e in [
        r#"{"choices":[{"index":0,"delta":{"role":"assistant","content":"ok"}}]}"#,
        r#"{"choices":[{"index":0,"delta":{},"finish_reason":"stop"}]}"#,
        r#"{"choices":[],"usage":{"prompt_tokens":10,"completion_tokens":1}}"#,
    ] {
        sse.push_str(&format!("data: {e}\n\n"));
    }
    sse.push_str("data: [DONE]\n\n");
    write!(
        conn,
        "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{sse}",
        sse.len()
    )
}

struct Daemon(std::process::Child);

impl Daemon {
    /// Whether this daemon has left, and how. `None` while it is still on the process table.
    fn ended(&mut self) -> Option<std::process::ExitStatus> {
        self.0
            .try_wait()
            .expect("`try_wait` on a child of this test")
    }
}

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn start(home: &Path) -> Daemon {
    let socket = home.join("d.sock");
    let _ = std::fs::remove_file(&socket);
    let mut child = letibot_testenv::daemon(env!("CARGO_BIN_EXE_harnessd"))
        .args([
            "--provider",
            "deepseek",
            "--model",
            "deepseek-flash",
            "--role",
            "leticode",
            // No queue and no gatekeeper session: the daemon holds exactly the package's own
            // sessions, which is the shape the failure was found in.
            "--no-queue",
        ])
        .args(["--idle-exit", IDLE_EXIT_SECS])
        .args(["--session", ONLY, "--workspace"])
        .arg(home.join("ws"))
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
        .env_remove("DEEPSEEK_API_KEY")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::fs::File::create(home.join("daemon.log")).expect("the daemon's log"))
        .spawn()
        .expect("harnessd starts");
    let deadline = Instant::now() + Duration::from_secs(60);
    while !socket.exists() {
        assert!(
            Instant::now() < deadline,
            "the daemon never bound its socket"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
    // The socket is bound BEFORE the session opens, and a head that reaches it in that gap is
    // closing a session whose open is still running. That is not the moment this test is about:
    // on a loaded box, where the vocabulary takes seconds, it is a race with the boot rather than
    // a look at the leave. So wait for the daemon's own word that the session it was started for
    // is open - the precondition, stated by the daemon itself.
    let opened = format!("harnessd: session {ONLY}");
    let deadline = Instant::now() + Duration::from_secs(60);
    while !log(home).contains(&opened) {
        if let Ok(Some(status)) = child.try_wait() {
            panic!(
                "the daemon left before it opened the session it was started for: {status}\n{}",
                log(home)
            );
        }
        assert!(
            Instant::now() < deadline,
            "the daemon bound its socket but never opened the session it was started for;\n{}",
            log(home)
        );
        std::thread::sleep(Duration::from_millis(50));
    }
    Daemon(child)
}

fn scratch(tag: &str, url: &str) -> PathBuf {
    static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let d = letibot_sessionlog::testing::scratch_root().join(format!(
        "lb-stop-ends-{}-{}-{}",
        tag,
        std::process::id(),
        SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(d.join("ws")).unwrap();
    std::fs::create_dir_all(d.join(".config/letibot")).unwrap();
    std::fs::create_dir_all(d.join("run")).unwrap();
    std::fs::write(
        d.join(".config/letibot/providers.toml"),
        format!(
            "# Written by crates/harnessd/tests/stop_ends_the_daemon.rs — a fake on loopback.\n\
             [deepseek]\nkey = \"sk-test\"\nurl = \"{url}\"\n"
        ),
    )
    .unwrap();
    d
}

fn caps() -> Caps {
    Caps {
        can_decide: true,
        ..Caps::default()
    }
}

fn log(home: &Path) -> String {
    std::fs::read_to_string(home.join("daemon.log")).unwrap_or_default()
}

/// Attach, retrying for a moment. A session the daemon has just created is answered with its id
/// before its harness is open, and an attach to one that is not open yet is refused - which is a
/// wait, not a verdict, in a test about what the daemon does LATER.
fn attached(home: &Path, session: &str) -> bool {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if let Ok(head) = HeadClient::attach(
            home.join("d.sock"),
            session,
            0,
            "remote",
            "leticode",
            caps(),
        ) {
            drop(head);
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// The close `leticode_stop` sends, and the wait for its ack: the daemon has taken the session by
/// the answer, which is the point after which it holds nothing.
fn close_session(home: &Path, session: &str) {
    let (mut head, _hello, mut reader) = HeadClient::attach(
        home.join("d.sock"),
        session,
        0,
        "remote",
        "leticode",
        caps(),
    )
    .expect("a head holds the session to close it");
    head.close_session(0, "leticode", "the package is done")
        .expect("the close is sent");
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        assert!(
            Instant::now() < deadline,
            "the close was never acked; the daemon said:\n{}",
            log(home)
        );
        match reader.read::<ServerFrame>() {
            Ok(ServerFrame::Accepted { note, .. }) if note == NOTE_SESSION_CLOSED => break,
            Ok(_) => {}
            Err(e) => panic!("the close was answered with no ack: {e}"),
        }
    }
    // The head goes too, as `Head::stop` does it: a head still attached is a hold, and this test
    // is about the daemon that holds nothing.
    let _ = head.detach();
}

/// A second session, made over the control connection the way a bridge makes a package.
fn new_session(home: &Path, workspace: &Path) -> String {
    let (mut control, _hello, mut reader) =
        HeadClient::attach(home.join("d.sock"), "", 0, "remote", "leticode", caps())
            .expect("the bare attach");
    control
        .new_session("the next package", &workspace.display().to_string())
        .expect("the new-session frame goes");
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        assert!(
            Instant::now() < deadline,
            "the daemon never answered the new-session frame"
        );
        match reader.read::<ServerFrame>() {
            Ok(ServerFrame::Sessions {
                created: Some(id), ..
            }) => return id,
            Ok(_) => {}
            Err(e) => panic!("the new-session frame went unanswered: {e}"),
        }
    }
}

/// The package's session is the last thing the daemon holds. Closing it ends the daemon: it was
/// started for this package, and the next `leticode_start` on the worktree must not join it.
#[test]
fn the_last_session_closed_ends_the_package_daemon() {
    let (url, _seen) = fake();
    let home = scratch("last", &url);
    let mut daemon = start(&home);

    close_session(&home, ONLY);

    let deadline = Instant::now() + Duration::from_secs(30);
    let end = loop {
        if let Some(end) = daemon.ended() {
            break end;
        }
        assert!(
            Instant::now() < deadline,
            "the daemon is still up with nothing in it after its last session closed; it said:\n{}",
            log(&home)
        );
        std::thread::sleep(Duration::from_millis(50));
    };
    let said = log(&home);
    assert!(
        end.success(),
        "the daemon left, but not as an exit it chose: {end}\n{said}"
    );
    assert!(
        said.contains("last session"),
        "the daemon must say WHY it left, or the next reader has only the silence: {said}"
    );
    assert!(
        !said.contains(&format!("idle for {} min", 600 / 60)),
        "it left because the package closed, not because its {}s window ran out: {said}",
        IDLE_EXIT_SECS
    );
    let _ = std::fs::remove_dir_all(&home);
}

/// A daemon still holding a session is not a package that finished: closing one of two leaves it
/// serving the other. Without this the first test could be green about a daemon that quits on any
/// close at all.
#[test]
fn a_daemon_holding_another_session_takes_one_close_and_stays() {
    let (url, _seen) = fake();
    let home = scratch("two", &url);
    let mut daemon = start(&home);
    let second = new_session(&home, &home.join("ws"));
    assert_ne!(second, ONLY);
    // It is live before anything is closed, so a daemon still serving it below is the same fact
    // measured twice rather than a session that never opened.
    assert!(
        attached(&home, &second),
        "the second session never became attachable; the daemon said:\n{}",
        log(&home)
    );

    close_session(&home, ONLY);

    // The other session is the hold. A pass is due well inside this, so the wait is the measure.
    std::thread::sleep(Duration::from_secs(3));
    assert!(
        daemon.ended().is_none(),
        "the daemon left while it still holds `{second}`; it said:\n{}",
        log(&home)
    );
    assert!(
        attached(&home, &second),
        "the session it still holds is still served; it said:\n{}",
        log(&home)
    );

    // And when that one goes too, the daemon goes with it.
    close_session(&home, &second);
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        if daemon.ended().is_some() {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "the daemon is still up with nothing in it after its last session closed; it said:\n{}",
            log(&home)
        );
        std::thread::sleep(Duration::from_millis(50));
    }
    let _ = std::fs::remove_dir_all(&home);
}
