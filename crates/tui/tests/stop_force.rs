//! An exit-and-stop the ordinary stop cannot finish is finished by the head itself, the forced way,
//! and the head says so. The force path signals a pid, and a head may signal only the process at the
//! other end of its socket, so the daemon here is this executable run again as `fixture_daemon`.

use std::io::BufRead;
use std::os::unix::net::{UnixListener, UnixStream};
use std::os::unix::process::CommandExt as _;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use letibot_sessionlog::protocol::{ClientFrame, PROTOCOL_VERSION, ServerFrame};
use letibot_sessionlog::registry::{Registry, SessionWiring};
use letibot_sessionlog::server::serve_registry;
use letibot_sessionlog::testing::wait_until;
use letibot_sessionlog::wire::{FrameReader, FrameWriter};
use letibot_tui::app::{App, Key, STOP_DEADLINE_MS};
use letibot_tui::driver::Link;
use letibot_tui::ui::render::RenderConfig;

const SESSION: &str = "s-stop-force";
const FIXTURE_MODE: &str = "LETIBOT_TEST_STOP_FORCE_MODE";
const FIXTURE_SOCKET: &str = "LETIBOT_TEST_STOP_FORCE_SOCKET";
/// The protocol the `older` fixture claims: two behind this build, the operator's 45-vs-47.
const OLDER: u32 = PROTOCOL_VERSION - 2;
/// How long a wait for a CONDITION may take, and never a rate: the fixture here is a fork of this
/// test binary on a shared box, so what a stop costs in wall time is the box's fact.
const PATIENCE: Duration = Duration::from_secs(60);
/// How long a fixture daemon may live whatever its test is doing. Nothing here needs minutes: it
/// is the bound that keeps a daemon whose owner died by a means the guards cannot see - a harness
/// that kills the test process outright - off the box for good.
const FIXTURE_MAX_LIFE: Duration = Duration::from_secs(600);

// ---------------------------------------------------------------------------
// The fixture daemon - this executable, run again
// ---------------------------------------------------------------------------

/// The daemon process. A no-op in an ordinary test run; the daemon when this executable is
/// started by [`spawn_daemon`] with the fixture's environment. It never returns in that case:
/// it exits, or it is killed.
#[test]
fn fixture_daemon() {
    let Ok(mode) = std::env::var(FIXTURE_MODE) else {
        return;
    };
    watch_owner();
    let socket = PathBuf::from(std::env::var(FIXTURE_SOCKET).expect("the fixture's socket"));
    let registry = Registry::new();
    registry
        .create(SESSION, "stop force", SessionWiring::default())
        .expect("a session to attach to");
    match mode.as_str() {
        "orderly" => {
            let server = serve_registry(registry.clone(), &socket).expect("bind");
            wait_closed(&registry);
            server.shutdown();
            std::process::exit(0);
        }
        "wedged" => {
            // SAFETY: setting a signal's disposition to ignore is async-signal-safe and touches
            // no Rust state.
            unsafe {
                libc::signal(libc::SIGTERM, libc::SIG_IGN);
            }
            let _server = serve_registry(registry.clone(), &socket).expect("bind");
            loop {
                std::thread::sleep(Duration::from_secs(1));
            }
        }
        "older" => {
            // Through `socket_path` too: `harnessd.inner` is one byte longer than the
            // socket the head was given, so beside a socket that JUST fit it does not, and
            // this failed `bind` about half the time under a long `TMPDIR`, by the pid's width.
            let inner = letibot_sessionlog::testing::socket_path(
                socket.parent().expect("the socket is in a dir"),
                "harnessd.inner",
            );
            let server = serve_registry(registry.clone(), &inner).expect("bind");
            relay(&socket, inner);
            wait_closed(&registry);
            server.shutdown();
            std::process::exit(0);
        }
        other => panic!("no fixture mode {other}"),
    }
}

fn wait_closed(registry: &Registry) {
    wait_until("the registry to close", || registry.is_closed());
}

/// The fixture's own way out, for the case no guard reaches: a harness that kills the test process
/// outright - which is what nextest does on a timeout, `.config/nextest.toml` asking for no process
/// group - runs no `Drop`, and `wedged` ignores the polite kill. So the daemon bounds itself: parent
/// gone, or life up. The parent here, where `tests/support/lbt_stub.py` polls the run's pid instead:
/// this fixture is a direct child of its test and is never handed off, so its parent leaving IS its
/// own leaving.
fn watch_owner() {
    // SAFETY: getppid reads the kernel's fact and touches no Rust state.
    let owner = unsafe { libc::getppid() };
    let born = Instant::now();
    std::thread::spawn(move || {
        loop {
            std::thread::sleep(Duration::from_millis(250));
            // SAFETY: as above.
            if unsafe { libc::getppid() } != owner || born.elapsed() >= FIXTURE_MAX_LIFE {
                std::process::exit(0);
            }
        }
    });
}

/// The process group a pid belongs to: field 5 of its stat line, counted from after the comm,
/// which may itself hold brackets and spaces.
fn pgid(pid: i32) -> Option<i32> {
    let s = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    s[s.rfind(')')? + 1..]
        .split_whitespace()
        .nth(2)
        .and_then(|f| f.parse().ok())
}

/// An older build, as far as a head can tell: every `Hello` names [`OLDER`], and a `Stop`
/// is never delivered. Everything else passes through to the real server untouched.
fn relay(outer: &Path, inner: PathBuf) {
    let listener = UnixListener::bind(outer).expect("bind the relay");
    std::thread::spawn(move || {
        for conn in listener.incoming() {
            let Ok(head) = conn else { return };
            let inner = inner.clone();
            std::thread::spawn(move || {
                let Ok(daemon) = UnixStream::connect(&inner) else {
                    return;
                };
                let mut up_r = FrameReader::new(head.try_clone().expect("clone"));
                let mut up_w = FrameWriter::new(daemon.try_clone().expect("clone"));
                std::thread::spawn(move || {
                    while let Ok(f) = up_r.read::<ClientFrame>() {
                        if matches!(f, ClientFrame::Stop { .. }) {
                            continue;
                        }
                        if up_w.write(&f).is_err() {
                            break;
                        }
                    }
                    let _ = up_w.get_mut().shutdown(std::net::Shutdown::Both);
                });
                let mut down_r = FrameReader::new(daemon);
                let mut down_w = FrameWriter::new(head);
                while let Ok(mut f) = down_r.read::<ServerFrame>() {
                    if let ServerFrame::Hello {
                        protocol_version, ..
                    } = &mut f
                    {
                        *protocol_version = OLDER;
                    }
                    if down_w.write(&f).is_err() {
                        break;
                    }
                }
                let _ = down_w.get_mut().shutdown(std::net::Shutdown::Both);
            });
        }
    });
}

// ---------------------------------------------------------------------------
// The head's side
// ---------------------------------------------------------------------------

fn scratch(tag: &str) -> PathBuf {
    let n = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = letibot_sessionlog::testing::scratch_root().join(format!(
        "letibot-stop-force-{tag}-{}-{n}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).expect("scratch dir");
    dir
}

/// The fixture daemon, killed even when the test never reaches its `wait`: Rust does not kill on
/// `Drop`, so a panic would leave a daemon behind. `SIGKILL`, not `SIGTERM`, because `wedged`
/// ignores `SIGTERM` on purpose - a polite kill would leak exactly the daemon most likely to be.
struct FixtureDaemon(Child);

impl FixtureDaemon {
    fn id(&self) -> u32 {
        self.0.id()
    }

    fn wait(&mut self) -> std::io::Result<std::process::ExitStatus> {
        self.0.wait()
    }
}

impl Drop for FixtureDaemon {
    fn drop(&mut self) {
        if matches!(self.0.try_wait(), Ok(None)) {
            let pid = self.0.id() as i32;
            // The whole group when the fixture leads it, which is how `spawn_daemon` starts it: a
            // fixture that forked then leaves nothing behind. Only a leader's own group is safe
            // to signal - any other group would be this test's.
            if pgid(pid) == Some(pid) {
                let _ = unsafe { libc::kill(-pid, libc::SIGKILL) };
            }
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
}

/// Start the fixture daemon and wait for its socket to answer.
fn spawn_daemon(mode: &str, dir: &Path) -> (FixtureDaemon, PathBuf) {
    let socket = letibot_sessionlog::testing::socket_path(dir, "harnessd.sock");
    let child = Command::new(std::env::current_exe().expect("this test executable"))
        .args([
            "--exact",
            "fixture_daemon",
            "--nocapture",
            "--test-threads=1",
        ])
        .env(FIXTURE_MODE, mode)
        .env(FIXTURE_SOCKET, &socket)
        // Its own process group, so one signal from the guard covers whatever it grows into.
        .process_group(0)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("the fixture daemon starts");
    let mut daemon = FixtureDaemon(child);
    let deadline = Instant::now() + PATIENCE;
    while UnixStream::connect(&socket).is_err() {
        assert!(
            Instant::now() < deadline,
            "the fixture daemon never listened ({:?})",
            daemon.0.try_wait()
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    (daemon, socket)
}

/// The guard itself, proved: a fixture daemon whose test never reaches `wait` is a process that is
/// gone once the handle drops, and the proof is the pid leaving `/proc`. Without the guard this
/// test is a leak of exactly the kind the guard was written for.
#[test]
fn a_fixture_daemon_that_the_test_did_not_wait_for_is_killed() {
    let dir = scratch("guard");
    let (daemon, _socket) = spawn_daemon("orderly", &dir);
    let pid = daemon.id() as i32;
    assert!(
        Path::new(&format!("/proc/{pid}")).exists(),
        "the fixture daemon was running when the handle dropped"
    );
    assert_eq!(
        pgid(pid),
        Some(pid),
        "the fixture leads its own process group, so the guard's one signal covers anything it grows"
    );
    drop(daemon);
    let deadline = Instant::now() + PATIENCE;
    while Path::new(&format!("/proc/{pid}")).exists() {
        assert!(
            Instant::now() < deadline,
            "the fixture daemon outlived the guard: pid {pid}"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// The same guard seen from the failure that needs it: a test that panics mid-way. Unwinding runs
/// `Drop`, and that is what keeps a `wedged` fixture - deaf to `SIGTERM` on purpose - out of the
/// pile of daemons no one owns. The panic is caught so this test passes; what it asserts is that
/// the daemon did not outlive the unwind.
#[test]
fn a_panicking_test_leaks_no_fixture_daemon() {
    let dir = scratch("panic");
    let daemon = spawn_daemon("wedged", &dir).0;
    let pid = daemon.id() as i32;
    let unwound = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _daemon = daemon;
        panic!("the test failed on an assert of its own");
    }));
    assert!(unwound.is_err(), "the inner test really did panic");
    let deadline = Instant::now() + PATIENCE;
    while !is_gone(pid) {
        assert!(
            Instant::now() < deadline,
            "the deaf fixture outlived the panic that ended its test: pid {pid}"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// The case `Drop` cannot reach: the owner process is killed outright - a harness timeout does
/// exactly that - so nothing is left to signal the fixture, and the daemon's own bound is what ends
/// it. The intermediate `bash` is that owner here so this test can end it the rude way, and the
/// fixture is `wedged`, so nothing polite would have done the job either.
#[test]
fn a_fixture_whose_owner_is_killed_leaves_on_its_own() {
    let dir = scratch("owner");
    let socket = letibot_sessionlog::testing::socket_path(&dir, "harnessd.sock");
    let exe = std::env::current_exe()
        .expect("this test executable")
        .to_string_lossy()
        .into_owned();
    let mut owner = Command::new("bash")
        .arg("-c")
        .arg(format!(
            "{FIXTURE_MODE}=wedged {FIXTURE_SOCKET}='{}' '{exe}' --exact fixture_daemon \
             --nocapture --test-threads=1 </dev/null >/dev/null 2>&1 & echo \"$$ $!\"; wait",
            socket.display(),
        ))
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("the intermediate owner starts");
    let mut line = String::new();
    std::io::BufReader::new(owner.stdout.take().expect("the owner's stdout"))
        .read_line(&mut line)
        .expect("the owner names itself and the fixture");
    let mut pids = line.split_whitespace();
    let owner_pid: i32 = pids
        .next()
        .expect("the owner's pid")
        .parse()
        .expect("a pid");
    let pid: i32 = pids
        .next()
        .expect("the fixture's pid")
        .parse()
        .expect("a pid");

    let deadline = Instant::now() + PATIENCE;
    while UnixStream::connect(&socket).is_err() {
        assert!(
            Instant::now() < deadline,
            "the fixture never listened: {line}"
        );
        std::thread::sleep(Duration::from_millis(20));
    }

    // The owner, not the fixture: this is the death no guard is standing in for.
    let _ = unsafe { libc::kill(owner_pid, libc::SIGKILL) };
    let _ = owner.wait();
    let deadline = Instant::now() + PATIENCE;
    while !is_gone(pid) {
        assert!(
            Instant::now() < deadline,
            "the fixture outlived the owner that started it: pid {pid}"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
    let _ = std::fs::remove_dir_all(&dir);
}

fn app() -> App {
    App::new(RenderConfig {
        width: 100,
        color: false,
        ..RenderConfig::default()
    })
}

fn step(link: &mut Link, a: &mut App) {
    let mut sink = |_lines: &[String], _cursor| {};
    link.tick(a, (100, 30), &[], &[], &mut sink);
}

/// Attach exactly as the binary does: open, take the `Hello`, and seed the head's pid from
/// `SO_PEERCRED` on this very connection - the fixture's pid, read off the socket.
fn attach(socket: &Path) -> (Link, App) {
    let mut link = Link::open(socket, SESSION, 0, "tui", "test").expect("attach");
    let mut a = app();
    a.set_daemon_pid(link.daemon_pid());
    let deadline = Instant::now() + PATIENCE;
    while a.daemon_protocol().is_none() {
        assert!(Instant::now() < deadline, "no Hello");
        step(&mut link, &mut a);
        std::thread::sleep(Duration::from_millis(10));
    }
    (link, a)
}

/// The quit card's *exit, and stop the daemon too*: two ctrl-c's and the second row.
fn choose_stop(link: &mut Link, a: &mut App) {
    let mut sink = |_lines: &[String], _cursor| {};
    link.tick(
        a,
        (100, 30),
        // The digit MARKS the row; Enter answers it: a digit is a move now, and the
        // answer is one deliberate Enter.
        &[Key::CtrlC, Key::CtrlC, Key::Char('2'), Key::Enter],
        &[],
        &mut sink,
    );
}

/// Tick as the real loop does until the head would leave, reading the screen on the way;
/// returns every distinct screen it drew from the waiting line on, as one run of words.
fn run_to_quit(link: &mut Link, a: &mut App, budget: Duration) -> Vec<String> {
    let deadline = Instant::now() + budget;
    let mut seen: Vec<String> = Vec::new();
    while !a.should_quit() {
        assert!(
            Instant::now() < deadline,
            "the head never finished the stop: {:?}",
            a.stopping()
        );
        step(link, a);
        // The line wraps, so the screen is read as one run of words.
        let screen = a
            .screen(100, 30)
            .join(" ")
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        if screen.contains("stopping the daemon") {
            let from = screen.find("stopping the daemon").unwrap();
            let l = screen[from..].to_string();
            if !seen.contains(&l) {
                seen.push(l);
            }
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    seen
}

fn is_gone(pid: i32) -> bool {
    match std::fs::read_to_string(format!("/proc/{pid}/stat")) {
        Err(_) => true,
        Ok(s) => s[s.rfind(')').unwrap() + 1..]
            .trim_start()
            .starts_with(['Z', 'X']),
    }
}

/// (a) An ordinary stop on a same-version daemon is not escalated. The real server takes
/// the stop, the process exits, and the head leaves with nothing forced and nothing to say.
#[test]
fn an_orderly_stop_is_not_forced() {
    let dir = scratch("orderly");
    let (mut child, socket) = spawn_daemon("orderly", &dir);
    let (mut link, mut a) = attach(&socket);
    assert_eq!(
        a.daemon_pid(),
        Some(child.id() as i32),
        "SO_PEERCRED names the fixture"
    );
    assert_eq!(a.daemon_protocol(), Some(PROTOCOL_VERSION));

    choose_stop(&mut link, &mut a);
    run_to_quit(&mut link, &mut a, PATIENCE);

    let s = a.stopping().expect("a stop was asked for");
    assert!(s.sent && s.gone, "asked, and the process went: {s:?}");
    assert!(
        s.forced.is_none(),
        "a daemon that stopped is never forced: {s:?}"
    );
    // No clock here: a span that began before the fixture attached, held to the app's deadline,
    // fails on a loaded box. The assertion above is the one wanted.
    assert_eq!(a.stop_farewell(), None, "it went; nothing to report");
    let _ = child.wait();
    let _ = std::fs::remove_dir_all(&dir);
}

/// A daemon that hears the stop and does not go is forced once, and its process ends. The real
/// deadline is waited out - fifteen seconds, then the force path's five between SIGTERM and
/// SIGKILL - because that number is what the operator reads.
#[test]
fn a_daemon_that_does_not_go_is_forced_after_the_deadline() {
    let dir = scratch("wedged");
    let (mut child, socket) = spawn_daemon("wedged", &dir);
    let pid = child.id() as i32;
    let (mut link, mut a) = attach(&socket);
    assert_eq!(a.daemon_pid(), Some(pid));

    choose_stop(&mut link, &mut a);
    let lines = run_to_quit(&mut link, &mut a, PATIENCE);

    let secs = STOP_DEADLINE_MS / 1000;
    let escalated = format!("the daemon did not stop within {secs}s — stopping it the forced way");
    assert!(
        lines.iter().any(|l| l.contains(&escalated)),
        "the screen says it is forcing, and why, while it does: {lines:#?}"
    );
    let s = a.stopping().expect("a stop was asked for");
    assert!(s.sent, "the ordinary stop went out first: {s:?}");
    assert!(
        s.gone,
        "the forced way ended the process — the fixture ignores SIGTERM, so SIGKILL: {s:?}"
    );
    assert!(is_gone(pid), "and it really is gone");
    let said = a.stop_farewell().expect("a forced stop is said");
    assert!(said.contains(&escalated), "{said}");
    assert!(said.contains("SIGKILL ended it"), "what ended it: {said}");
    assert!(
        !said.contains("letibot --stop --force"),
        "it worked, so the operator is not sent to run the verb: {said}"
    );
    let _ = child.wait();
    let _ = std::fs::remove_dir_all(&dir);
}

/// (c) An older daemon is forced directly, with the line saying why. No stop frame (the
/// relay would have swallowed it, as a build that cannot read it does), no fifteen-second
/// wait, and the process ends on SIGTERM after the interrupt half has asked it about its turns.
#[test]
fn an_older_daemon_is_forced_directly() {
    let dir = scratch("older");
    let (mut child, socket) = spawn_daemon("older", &dir);
    let pid = child.id() as i32;
    let (mut link, mut a) = attach(&socket);
    assert_eq!(a.daemon_pid(), Some(pid));
    assert_eq!(a.daemon_protocol(), Some(OLDER), "the relay's Hello");

    choose_stop(&mut link, &mut a);
    let lines = run_to_quit(&mut link, &mut a, PATIENCE);

    let why = format!(
        "the daemon is an older build (protocol {OLDER}, this head speaks {PROTOCOL_VERSION}) \
         — stopping it the forced way: in-flight turns are interrupted first"
    );
    assert!(
        lines.iter().any(|l| l.contains(&why)),
        "the line is on the screen while it waits: {lines:#?}"
    );
    let s = a.stopping().expect("a stop was asked for");
    assert!(!s.sent, "no stop frame to an older daemon: {s:?}");
    assert!(s.gone, "{s:?}");
    assert!(is_gone(pid));
    // No clock here either: an `elapsed()` over the fixture's own attach would time the machine.
    // That the escalation did not wait the deadline out is the assertion above.
    let said = a.stop_farewell().expect("a forced stop is said");
    assert!(said.contains(&why), "and in the farewell: {said}");
    assert!(
        said.contains("no turns were in flight"),
        "the interrupt half reached the old daemon and asked: {said}"
    );
    assert!(said.contains("SIGTERM ended it"), "{said}");
    assert!(!said.contains("did not stop within"), "{said}");
    let _ = child.wait();
    let _ = std::fs::remove_dir_all(&dir);
}

/// The operator's night: exit with the stop, then open the session again from another folder,
/// which starts a new daemon on the same socket, then exit with the stop again. The second stop
/// reaches the second daemon.
#[test]
fn a_second_stop_reaches_the_daemon_started_after_the_first() {
    let dir = scratch("again");
    let (mut first, socket) = spawn_daemon("orderly", &dir);
    let (mut link, mut a) = attach(&socket);
    choose_stop(&mut link, &mut a);
    run_to_quit(&mut link, &mut a, PATIENCE);
    assert!(a.stopping().is_some_and(|s| s.gone), "{:?}", a.stopping());
    let _ = first.wait();

    let (mut second, again) = spawn_daemon("orderly", &dir);
    assert_eq!(again, socket, "the folder's socket, again");
    let pid = second.id() as i32;
    let (mut link, mut a) = attach(&socket);
    assert_eq!(
        a.daemon_pid(),
        Some(pid),
        "the new head names the new daemon"
    );
    choose_stop(&mut link, &mut a);
    run_to_quit(&mut link, &mut a, PATIENCE);
    let s = a.stopping().expect("a stop was asked for");
    assert!(s.sent && s.gone, "the second daemon went: {s:?}");
    assert!(is_gone(pid));
    let _ = second.wait();
    let _ = std::fs::remove_dir_all(&dir);
}
