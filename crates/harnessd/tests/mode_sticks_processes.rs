//! `allow-all` over the deaths of a real daemon process: a stop, a `kill -9`, the command line a
//! re-exec builds, and a daemon that opens the session beside its own first one. The paths inside
//! one process are `mode_sticks.rs`'s.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Child, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use letibot_harnessd::reexec;
use letibot_sessionlog::client::{HeadClient, Inbound, pump};
use letibot_sessionlog::protocol::{Caps, ServerFrame};

mod support;

use support::stub::{answer_probe, is_probe, read_request, write_props};
use support::wait::{PATIENCE, wait_until};

const SESSION: &str = "s-sticks-process";
const SEAT: &str = "box/cc-starter";
/// Far under a seat's own 120 s, and far over what an answer nobody has to give takes.
const ASK_PATIENCE: Duration = Duration::from_secs(20);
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
    /// A box whose door is never asked, because no turn runs.
    fn new() -> Home {
        Home::with_door(1)
    }

    fn with_door(port: u16) -> Home {
        let dir = letibot_sessionlog::testing::scratch("sticks-p");
        for sub in ["ws", ".config/letibot", "run"] {
            std::fs::create_dir_all(dir.join(sub)).expect("the fixture's dirs");
        }
        std::fs::write(
            dir.join(".config/letibot/providers.toml"),
            format!(
                "[deepseek]\nkey = \"sk-test\"\nurl = \"http://127.0.0.1:{port}/v1/chat/completions\"\n\
                 [default]\nprovider = \"deepseek\"\n\
                 [provider.capped]\nprotocol = \"chat-completions\"\nkey = \"sk-test\"\n\
                 url = \"http://127.0.0.1:{port}/v1/chat/completions\"\nmodel = \"m-capped\"\n\
                 max_concurrent = 1\n"
            ),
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
    setting_of(socket, "mode")
}

fn setting_of(socket: &Path, key: &str) -> (String, usize) {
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
                    if let Some(row) = rows.into_iter().find(|r| r.key == key) {
                        let _ = head.detach();
                        return (row.value, cards);
                    }
                }
                _ => {}
            }
        }
        let _ = head.detach();
    }
    panic!("the daemon never said the session's {key}");
}

/// Both start kinds over one path: `next` ends the first daemon and answers the next one's flags.
fn row(path: &str, next: impl Fn(&Home, Daemon, Vec<String>, Option<&str>) -> Vec<String>) {
    let mut lost = Vec::new();
    for seat in [None, Some(SEAT)] {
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

/// A model that takes every request and never answers, so a turn on it stays in flight. The count
/// is the requests it has taken; `busy` is what it says of its one seat.
fn a_silent_door(busy: bool) -> (u16, Arc<AtomicUsize>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("an ephemeral port");
    let port = listener.local_addr().expect("its address").port();
    let taken = Arc::new(AtomicUsize::new(0));
    let count = taken.clone();
    std::thread::spawn(move || {
        for conn in listener.incoming() {
            let Ok(mut conn) = conn else { continue };
            let count = count.clone();
            std::thread::spawn(move || {
                let (line, body) = read_request(conn.try_clone().expect("clone the socket"));
                if line.starts_with("GET /slots ") {
                    let said = format!("{{\"slots\":[{{\"id\":0,\"is_processing\":{busy}}}]}}");
                    let _ = write!(
                        conn,
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\n\
                         Content-Length: {}\r\nConnection: close\r\n\r\n{said}",
                        said.len()
                    );
                } else if is_probe(&line, &body) {
                    let _ = answer_probe(conn);
                } else if line.starts_with("GET ") {
                    let _ = write_props(conn);
                } else {
                    count.fetch_add(1, Ordering::SeqCst);
                    // Held until the daemon hangs up.
                    let _ = conn.read(&mut [0u8; 1]);
                }
            });
        }
    });
    (port, taken)
}

fn attach(socket: &Path, kind: &str, who: &str) -> (HeadClient, mpsc::Receiver<Inbound>) {
    let deadline = Instant::now() + PATIENCE;
    loop {
        let caps = Caps {
            can_decide: true,
            ..Caps::default()
        };
        match HeadClient::attach(socket, SESSION, 0, kind, who, caps) {
            Ok((head, _hello, reader)) => {
                let (tx, rx) = mpsc::channel();
                std::thread::spawn(move || pump(reader, tx));
                return (head, rx);
            }
            Err(e) => assert!(Instant::now() < deadline, "no head attaches: {e}"),
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// `leticode_mode allow-all` from the starting seat, a person's head watching: how the ask was
/// settled, if it was, and the cards the person saw.
fn a_seats_ask(socket: &Path) -> (Option<(bool, String)>, usize) {
    let (_person, seen) = attach(socket, "tui", "dead");
    let (mut seat, answers) = attach(socket, "remote", "letibot-mcp");
    let ask = seat.mode_confirm(0, ALLOW_ALL, SEAT).expect("the ask");
    let deadline = Instant::now() + ASK_PATIENCE;
    let mut settled = None;
    while settled.is_none() && Instant::now() < deadline {
        if let Ok(Inbound::Frame(ServerFrame::ModeSettled {
            client_request_id,
            applied,
            name,
            ..
        })) = answers.recv_timeout(Duration::from_millis(200))
            && client_request_id == ask
        {
            settled = Some((applied, name));
        }
    }
    let cards = seen
        .try_iter()
        .filter(|i| matches!(i, Inbound::Frame(ServerFrame::ModeConfirm { .. })))
        .count();
    (settled, cards)
}

/// A daemon that ends inside a turn re-runs that turn when it is reopened, so the seat that
/// attaches and asks for the mode finds a turn in flight. `next` is [`row`]'s.
fn mid_turn_row(
    path: &str,
    next: impl Fn(&Home, Daemon, Vec<String>, Option<&str>) -> Vec<String>,
) {
    let mut lost = Vec::new();
    for seat in [None, Some(SEAT)] {
        let who = if seat.is_some() {
            "Package"
        } else {
            "PersonFlag"
        };
        let (port, taken) = a_silent_door(false);
        let home = Home::with_door(port);
        let mut first = home.args(ALLOW_ALL, seat);
        first.extend(["--session".into(), SESSION.into()]);
        let daemon = home.up(&first);
        let (mut head, _frames) = attach(&home.socket(), "tui", "dead");
        head.prompt(0, "say hello").expect("a prompt");
        assert!(
            wait_until(PATIENCE, || taken.load(Ordering::SeqCst) > 0),
            "{who}: the turn never reached the door"
        );
        let args = next(&home, daemon, first, seat);
        let before = taken.load(Ordering::SeqCst);
        let _daemon = home.up(&args);
        // Whatever the restart owes, this session has a turn in flight.
        let (mut head, _frames) = attach(&home.socket(), "tui", "dead");
        head.prompt(0, "go on").expect("a prompt");
        assert!(
            wait_until(PATIENCE, || taken.load(Ordering::SeqCst) > before),
            "{who}: no turn runs after the reopen"
        );
        let (settled, cards) = a_seats_ask(&home.socket());
        let (now, _) = mode_of(&home.socket());
        let green = settled
            .as_ref()
            .is_some_and(|(applied, name)| *applied && name.starts_with(ALLOW_ALL))
            && now.starts_with(ALLOW_ALL)
            && cards == 0;
        eprintln!(
            "MATRIX | {path} | {who} | allow-all | {}",
            if green { "green" } else { "RED" }
        );
        if !green {
            lost.push(format!(
                "{who}: at `{now}`, the seat's ask settled as {settled:?}, {cards} card(s)"
            ));
        }
    }
    assert!(lost.is_empty(), "{path}:\n  {}", lost.join("\n  "));
}

#[test]
fn over_a_stop_mid_turn_and_a_seats_attach() {
    mid_turn_row(
        "SIGTERM mid-turn, seat attaches",
        |home, daemon, _, seat| {
            daemon.term();
            reopened(home, seat)
        },
    );
}

#[test]
fn over_a_kill_9_mid_turn_and_a_seats_attach() {
    mid_turn_row(
        "kill -9 mid-turn, seat attaches",
        |home, daemon, _, seat| {
            daemon.kill9();
            reopened(home, seat)
        },
    );
}

#[test]
fn over_an_update_mid_turn_and_a_seats_attach() {
    mid_turn_row("update mid-turn, seat attaches", |_, daemon, first, _| {
        daemon.term();
        reexec::argv(&first, SESSION, &[], "v0+aa").expect("a daemon's command line")
    });
}

/// The door a session was started on, by the flag its first daemon had. An attach names no model,
/// so the reopen reads it off the session's row, whether or not that door has a seat free.
fn model_row(path: &str, next: impl Fn(&Home, Daemon, Vec<String>, Option<&str>) -> Vec<String>) {
    const MODEL: &str = "capped/m-capped";
    let mut lost = Vec::new();
    for busy in [false, true] {
        for seat in [None, Some(SEAT)] {
            let who = if seat.is_some() {
                "Package"
            } else {
                "PersonFlag"
            };
            let door = if busy { "full" } else { "free" };
            let (port, _) = a_silent_door(busy);
            let home = Home::with_door(port);
            let mut first = without_a_model(home.args(ALLOW_ALL, seat));
            first.extend(
                [
                    "--provider",
                    "capped",
                    "--model",
                    "m-capped",
                    "--session",
                    SESSION,
                ]
                .map(String::from),
            );
            let daemon = home.up(&first);
            let on = |home: &Home| {
                let mut now = String::new();
                wait_until(ASK_PATIENCE, || {
                    now = setting_of(&home.socket(), "model").0;
                    now.contains(MODEL)
                });
                now
            };
            let began = on(&home);
            assert!(began.contains(MODEL), "{who} started on `{began}`");
            let args = next(&home, daemon, first, seat);
            let _daemon = home.up(&args);
            let now = on(&home);
            let green = now.contains(MODEL);
            eprintln!(
                "MATRIX | {path}, door {door} | {who} | model | {}",
                if green { "green" } else { "RED" }
            );
            if !green {
                lost.push(format!("{who}, door {door}: came back on `{now}`"));
            }
        }
    }
    assert!(lost.is_empty(), "{path}:\n  {}", lost.join("\n  "));
}

/// The flags of an attach, which names no provider.
fn without_a_model(mut args: Vec<String>) -> Vec<String> {
    let at = args
        .iter()
        .position(|a| a == "--provider")
        .expect("the flag");
    args.drain(at..at + 2);
    args
}

#[test]
fn the_model_is_kept_over_a_stop_and_an_attach() {
    model_row("SIGTERM, seat attaches", |home, daemon, _, seat| {
        daemon.term();
        without_a_model(reopened(home, seat))
    });
}

#[test]
fn the_model_is_kept_over_a_kill_9_and_an_attach() {
    model_row("kill -9, seat attaches", |home, daemon, _, seat| {
        daemon.kill9();
        without_a_model(reopened(home, seat))
    });
}

/// The updated daemon comes up by its re-exec's command line, stops, and the seat attaches.
#[test]
fn the_model_is_kept_over_an_update_and_an_attach() {
    model_row("update, seat attaches", |home, daemon, first, seat| {
        daemon.term();
        let args = reexec::argv(&first, SESSION, &[], "v0+aa").expect("a daemon's command line");
        let updated = home.up(&args);
        let _ = mode_of(&home.socket());
        updated.term();
        without_a_model(reopened(home, seat))
    });
}
