//! The folder whose package closed is served again, over the real daemon.
//!
//! The rule this measures changed on 2026-12-29: the daemon that closed its LAST session leaves
//! (`crates/harnessd/tests/stop_ends_the_daemon.rs`), because a daemon that stays up on the build
//! it started with is a daemon the next `leticode_start` joins instead of the one since installed.
//! So the promise belongs to the FOLDER and not to the process: the close ends that daemon, and the
//! next start on the same socket and store opens the next package and runs it.
//!
//! What this test used to assert - ONE daemon closing its only session and then minting the next one
//! over a bare attach - is the behaviour that fix removes. A control seat is what a daemon that was
//! ALREADY up and holds none answers with (the bridge's `create_after_close.rs`, a queue daemon that
//! is never the one that leaves); a package daemon that has closed its last session is gone, and a
//! start that starts the daemon takes the session the daemon opens from its own command line
//! (`start_on`'s `d.started` branch), it does not mint one. The leave cannot race a start: it is
//! armed by a `close`, and a daemon that has not opened its first session has closed none.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use letibot_sessionlog::client::HeadClient;
use letibot_sessionlog::protocol::{Caps, NOTE_SESSION_CLOSED, ServerFrame};

mod support;

use support::stub::{answer_probe, is_probe};

/// The session the first daemon is started with, and the one it closes.
const ONLY: &str = "s-only";

/// The session the folder's next daemon is started with: the next package, on the same socket and
/// the same store, on a daemon the close of `ONLY` did not end because it was not running yet.
const NEXT: &str = "s-next-package";

/// A fake provider on loopback answering every request with one short message, counting them.
/// A thread per connection, and a bad connection is skipped: one that stalls or resets must not
/// stop the requests after it from being served and counted.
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

/// One request read and answered, counted once its body is in.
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
    // The daemon's probe of the door is no round: answered, and never counted.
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

/// A daemon on this folder's socket and store, holding `session` as its own. Called twice in one
/// test: the second call is the start a person makes after the first daemon has left.
fn start(home: &Path, session: &str) -> Daemon {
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
            // No queue, so no review pass and no gatekeeper session: the daemon holds exactly the
            // package's own sessions, which is the state the failure was found in.
            "--no-queue",
        ])
        .args(["--session", session, "--workspace"])
        .arg(home.join("ws"))
        // A throwaway store directory: `shared.db` and this folder's own project file land here.
        .arg("--store")
        .arg(home.join("store"))
        .arg("--socket")
        .arg(&socket)
        .env("HOME", home)
        // The landing root, never the box's real `~/.local/share/letibot` (an inherited
        // `XDG_DATA_HOME` would reach it past the `HOME` above).
        .env("LETIBOT_LANDING_ROOT", home.join("landing"))
        .env("LETIBOT_NOTES_REPO", home.join("notes"))
        .env("LETIBOT_LOGS_ROOT", home.join("logs"))
        .env("XDG_CONFIG_HOME", home.join(".config"))
        // The daemon's records and locks, never the box's `/run/user/<uid>/letibot`.
        .env("XDG_RUNTIME_DIR", home.join("run"))
        .env_remove("DEEPSEEK_API_KEY")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::fs::File::create(home.join(format!("daemon-{session}.log"))).expect("log"))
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
    Daemon(child)
}

fn log(home: &Path, session: &str) -> String {
    std::fs::read_to_string(home.join(format!("daemon-{session}.log"))).unwrap_or_default()
}

fn scratch() -> PathBuf {
    static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let d = letibot_sessionlog::testing::scratch_root().join(format!(
        "lb-new-session-{}-{}",
        std::process::id(),
        SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(d.join("ws")).unwrap();
    std::fs::create_dir_all(d.join(".config/letibot")).unwrap();
    std::fs::create_dir_all(d.join("run")).unwrap();
    d
}

fn caps() -> Caps {
    Caps {
        can_decide: true,
        ..Caps::default()
    }
}

/// The close `leticode_stop` sends. `true` for the ack, `false` for a connection that ended first,
/// which is the same service seen from the other side: the daemon took the session and left.
fn close_session(home: &Path, session: &str) -> bool {
    let socket = home.join("d.sock");
    let Ok((mut head, _hello, mut reader)) =
        HeadClient::attach(&socket, session, 0, "tui", "dead", caps())
    else {
        return false;
    };
    head.close_session(0, "dead", "the package is done")
        .expect("the close is sent");
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        assert!(
            Instant::now() < deadline,
            "the close was neither acked nor answered by the connection ending; the daemon said:\n{}",
            log(home, session)
        );
        match reader.read::<ServerFrame>() {
            Ok(ServerFrame::Accepted { note, .. }) => {
                assert_eq!(note, NOTE_SESSION_CLOSED);
                let _ = head.detach();
                return true;
            }
            Ok(_) => {}
            Err(_) => {
                let _ = head.detach();
                return false;
            }
        }
    }
}

#[test]
fn a_folder_whose_package_closed_takes_the_next_one_and_runs_it() {
    let (url, seen) = fake();
    let home = scratch();
    std::fs::write(
        home.join(".config/letibot/providers.toml"),
        format!(
            "# Written by crates/harnessd/tests/daemon_takes_a_new_session.rs — a fake on loopback.\n\
             [deepseek]\nkey = \"sk-test\"\nurl = \"{url}\"\n"
        ),
    )
    .unwrap();
    let socket = home.join("d.sock");
    let mut first = start(&home, ONLY);

    // The package session ends - the close `leticode_stop` sends, served by the daemon.
    close_session(&home, ONLY);

    // And the daemon that held it is gone: it holds nothing, and a daemon holding nothing is one
    // the next start must not join. The window is the default hour, so only the close can do this.
    let deadline = Instant::now() + Duration::from_secs(30);
    let end = loop {
        if let Some(end) = first.ended() {
            break end;
        }
        assert!(
            Instant::now() < deadline,
            "the daemon is still up an hour short of its idle exit, holding nothing; it said:\n{}",
            log(&home, ONLY)
        );
        std::thread::sleep(Duration::from_millis(50));
    };
    let said = log(&home, ONLY);
    assert!(
        end.success(),
        "the daemon left, but not as an exit it chose: {end}\n{said}"
    );
    assert!(
        said.contains("last session"),
        "the daemon must say why it left: {said}"
    );

    // The folder takes the next package: a daemon on the same socket and the same store, which is
    // what `leticode_start` starts once the old one has left. It opens the session its command line
    // names - `--session` is how a package's id is known before the session exists - so there is no
    // control seat here, and the assertion is that the folder is servable again, not that one
    // process served both packages.
    let second = start(&home, NEXT);
    let (mut head, hello, _reader) = HeadClient::attach(&socket, NEXT, 0, "tui", "dead", caps())
        .expect("a head holds the next package");
    assert!(
        matches!(&hello, ServerFrame::Hello { session_id, .. } if session_id == NEXT),
        "the daemon started for the folder opened the session it was named: {hello:?}"
    );

    // And it RUNS: a prompt reaches the model, which is what says the session opened rather than
    // only being named. The frames it sends back are not this test's subject - the provider's
    // own count is.
    let before = *seen.lock().unwrap();
    head.prompt(0, "are you there").expect("the prompt goes");
    let deadline = Instant::now() + Duration::from_secs(60);
    while *seen.lock().unwrap() == before {
        assert!(
            Instant::now() < deadline,
            "the next package never ran a turn, so it never opened; the daemon said:\n{}",
            log(&home, NEXT)
        );
        std::thread::sleep(Duration::from_millis(50));
    }
    let _ = head.detach();
    // The second daemon has a session of its own, so it is not the one that leaves on a close.
    drop(second);
    let _ = std::fs::remove_dir_all(&home);
}
