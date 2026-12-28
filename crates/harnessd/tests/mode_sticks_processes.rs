//! `allow-all` over the deaths of a real daemon process: a stop, a `kill -9`, the command line a
//! re-exec builds, and a daemon that opens the session beside its own first one. The paths inside
//! one process are `mode_sticks.rs`'s.

use std::path::{Path, PathBuf};
use std::process::{Child, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use letibot_harnessd::reexec;
use letibot_sessionlog::client::{HeadClient, Inbound, pump};
use letibot_sessionlog::protocol::{Caps, ServerFrame};

const SESSION: &str = "s-sticks-process";
const PATIENCE: Duration = Duration::from_secs(60);
const ALLOW_ALL: &str = "allow-all";

struct Daemon(Child);

impl Daemon {
    fn term(mut self) {
        // SAFETY: a signal to the child this test spawned and has not reaped.
        unsafe { libc::kill(self.0.id() as i32, libc::SIGTERM) };
        let _ = self.0.wait();
    }

    fn kill9(mut self) {
        self.0.kill().expect("SIGKILL");
        let _ = self.0.wait();
    }
}

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

struct Home {
    dir: PathBuf,
    ups: std::cell::Cell<usize>,
}

impl Home {
    fn new() -> Home {
        let dir = letibot_sessionlog::testing::scratch("sticks-p");
        for sub in ["ws", ".config/letibot", "run"] {
            std::fs::create_dir_all(dir.join(sub)).expect("the fixture's dirs");
        }
        // No turn runs here, so the door is never asked.
        std::fs::write(
            dir.join(".config/letibot/providers.toml"),
            "[deepseek]\nkey = \"sk-test\"\nurl = \"http://127.0.0.1:1/v1/chat/completions\"\n",
        )
        .expect("providers.toml");
        Home {
            dir,
            ups: Default::default(),
        }
    }

    fn socket(&self) -> PathBuf {
        self.dir.join(format!("{}.sock", self.ups.get()))
    }

    /// The daemon's flags but its socket and store, for a start at `mode` by `seat`.
    fn args(&self, mode: &str, seat: Option<&str>) -> Vec<String> {
        let mut a: Vec<String> = [
            "--provider",
            "deepseek",
            "--role",
            "leticode",
            "--no-queue",
            "--mode",
            mode,
            "--workspace",
        ]
        .map(String::from)
        .to_vec();
        a.push(self.dir.join("ws").display().to_string());
        if let Some(seat) = seat {
            a.extend(["--parent-seat".into(), seat.into()]);
        }
        a
    }

    fn up(&self, args: &[String]) -> Daemon {
        self.ups.set(self.ups.get() + 1);
        let socket = self.socket();
        let log = self.dir.join("daemon.log");
        let child = letibot_testenv::command(env!("CARGO_BIN_EXE_harnessd"))
            .args(args)
            .arg("--store")
            .arg(self.dir.join("store"))
            .arg("--socket")
            .arg(&socket)
            .env("HOME", &self.dir)
            .env("LETIBOT_LANDING_ROOT", self.dir.join("landing"))
            .env("LETIBOT_NOTES_REPO", self.dir.join("notes"))
            .env("LETIBOT_LOGS_ROOT", self.dir.join("logs"))
            .env("XDG_CONFIG_HOME", self.dir.join(".config"))
            .env("XDG_RUNTIME_DIR", self.dir.join("run"))
            .env_remove("DEEPSEEK_API_KEY")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(std::fs::File::create(&log).expect("the daemon's log"))
            .spawn()
            .expect("harnessd starts");
        let d = Daemon(child);
        let deadline = Instant::now() + PATIENCE;
        while !socket.exists() {
            assert!(
                Instant::now() < deadline,
                "the daemon never bound its socket:\n{}",
                std::fs::read_to_string(&log).unwrap_or_default()
            );
            std::thread::sleep(Duration::from_millis(50));
        }
        d
    }
}

impl Drop for Home {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// The mode the daemon says the session is at, and the confirmation cards the asking head saw.
fn mode_of(socket: &Path) -> (String, usize) {
    let deadline = Instant::now() + PATIENCE;
    let mut cards = 0;
    while Instant::now() < deadline {
        let caps = Caps {
            can_decide: true,
            ..Caps::default()
        };
        let Ok((mut head, _hello, reader)) =
            HeadClient::attach(socket, SESSION, 0, "tui", "dead", caps)
        else {
            std::thread::sleep(Duration::from_millis(100));
            continue;
        };
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || pump(reader, tx));
        head.settings().expect("the settings are asked for");
        let until = Instant::now() + Duration::from_secs(2);
        while Instant::now() < until {
            match rx.recv_timeout(Duration::from_millis(200)) {
                Ok(Inbound::Frame(ServerFrame::ModeConfirm { .. })) => cards += 1,
                Ok(Inbound::Frame(ServerFrame::Settings { rows, .. })) => {
                    if let Some(row) = rows.into_iter().find(|r| r.key == "mode") {
                        let _ = head.detach();
                        return (row.value, cards);
                    }
                }
                _ => {}
            }
        }
        let _ = head.detach();
    }
    panic!("the daemon never said the session's mode");
}

/// Both start kinds over one path: `next` ends the first daemon and answers the next one's flags.
fn row(path: &str, next: impl Fn(&Home, Daemon, Vec<String>, Option<&str>) -> Vec<String>) {
    let mut lost = Vec::new();
    for seat in [None, Some("box/cc-starter")] {
        let who = if seat.is_some() {
            "Package"
        } else {
            "PersonFlag"
        };
        let home = Home::new();
        let mut first = home.args(ALLOW_ALL, seat);
        first.extend(["--session".into(), SESSION.into()]);
        let daemon = home.up(&first);
        let (began, _) = mode_of(&home.socket());
        assert!(began.starts_with(ALLOW_ALL), "{who} started at `{began}`");
        let args = next(&home, daemon, first, seat);
        let _daemon = home.up(&args);
        let (now, cards) = mode_of(&home.socket());
        let green = now.starts_with(ALLOW_ALL) && cards == 0;
        eprintln!(
            "MATRIX | {path} | {who} | allow-all | {}",
            if green { "green" } else { "RED" }
        );
        if !green {
            lost.push(format!("{who}: came back at `{now}`, {cards} card(s)"));
        }
    }
    assert!(lost.is_empty(), "{path}:\n  {}", lost.join("\n  "));
}

fn reopened(home: &Home, seat: Option<&str>) -> Vec<String> {
    let mut args = home.args("writes-allowed", seat);
    args.extend(["--session".into(), SESSION.into()]);
    args
}

#[test]
fn over_a_stop_and_a_start() {
    row("letibot --stop, then start", |home, daemon, _, seat| {
        daemon.term();
        reopened(home, seat)
    });
}

#[test]
fn over_a_kill_9() {
    row("kill -9, then resume", |home, daemon, _, seat| {
        daemon.kill9();
        reopened(home, seat)
    });
}

/// The next image's command line, from the function a re-exec builds it with. The exec itself is
/// `daemon_reexec.rs`'s.
#[test]
fn over_a_reexec() {
    row("re-exec on update", |_, daemon, first, _| {
        daemon.term();
        reexec::argv(&first, SESSION, &[], "v0+aa").expect("a daemon's command line")
    });
}

/// A daemon started for another session of the folder, holding this one beside it.
#[test]
fn over_a_reopen_beside_another_session() {
    row("reopen beside another session", |home, daemon, _, _| {
        daemon.term();
        let mut args = home.args("writes-allowed", None);
        args.extend(["--session", "s-first", "--also-session", SESSION].map(String::from));
        args
    });
}
