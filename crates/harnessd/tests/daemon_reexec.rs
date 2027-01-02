//! A daemon whose executable is replaced by another build re-executes itself onto it - not while
//! a turn runs, and at the first idle moment after - keeping its pid, its session, the session's
//! exposure and mode, and telling the session which build it now runs.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use letibot_sessionlog::client::HeadClient;
use letibot_sessionlog::protocol::{Caps, ServerFrame};
use letibot_tokencore::migrate_split::project_key;
use letibot_tokencore::store::Store;

mod support;

use support::stub::{answer_probe, is_probe};

const SESSION: &str = "s-reexec";

/// A fake provider whose answers wait while `hold` is set: the turn it serves stays in flight.
/// `answered` counts the answers actually written, so a test can name the moment a turn ended
/// instead of guessing at it from a pause.
struct Fake {
    url: String,
    hold: Arc<AtomicBool>,
    seen: Arc<AtomicUsize>,
    answered: Arc<AtomicUsize>,
}

fn fake() -> Fake {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!(
        "http://{}/v1/chat/completions",
        listener.local_addr().unwrap()
    );
    let hold = Arc::new(AtomicBool::new(false));
    let seen = Arc::new(AtomicUsize::new(0));
    let answered = Arc::new(AtomicUsize::new(0));
    let (h, n, a) = (hold.clone(), seen.clone(), answered.clone());
    std::thread::spawn(move || {
        for conn in listener.incoming() {
            let Ok(conn) = conn else { continue };
            let (h, n, a) = (h.clone(), n.clone(), a.clone());
            std::thread::spawn(move || {
                let _ = answer(conn, &h, &n, &a);
            });
        }
    });
    Fake {
        url,
        hold,
        seen,
        answered,
    }
}

fn answer(
    mut conn: std::net::TcpStream,
    hold: &AtomicBool,
    seen: &AtomicUsize,
    answered: &AtomicUsize,
) -> std::io::Result<()> {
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
    seen.fetch_add(1, Ordering::SeqCst);
    while hold.load(Ordering::SeqCst) {
        std::thread::sleep(Duration::from_millis(20));
    }
    let mut sse = String::new();
    for e in [
        r#"{"choices":[{"index":0,"delta":{"role":"assistant","content":"ok"}}]}"#,
        r#"{"choices":[{"index":0,"delta":{},"finish_reason":"stop"}]}"#,
        r#"{"choices":[],"usage":{"prompt_tokens":10,"completion_tokens":1}}"#,
    ] {
        sse.push_str(&format!("data: {e}\n\n"));
    }
    sse.push_str("data: [DONE]\n\n");
    let written = write!(
        conn,
        "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{sse}",
        sse.len()
    );
    // The turn is over for the fake the moment its answer is out, and that moment is the event a
    // re-exec is measured against: nothing may take a new build up before it.
    if written.is_ok() {
        answered.fetch_add(1, Ordering::SeqCst);
    }
    written
}

struct Daemon(std::process::Child);
impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn scratch() -> PathBuf {
    // One home per TEST, not one per binary. Keying this on the process id alone made every test in
    // this file share a socket, a store, a log and a `bin/harnessd`, and each one wipes the
    // directory on entry: run together they deleted each other's tree, the second daemon refused
    // the socket the first was serving, and a test then read back the OTHER test's log — which is
    // why these two passed alone and failed in parallel.
    static N: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let n = N.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    let d = letibot_sessionlog::testing::scratch_root()
        .join(format!("lb-reexec-{}-{n}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    for sub in ["ws", ".config/letibot", "run", "bin"] {
        std::fs::create_dir_all(d.join(sub)).unwrap();
    }
    d
}

/// Copy `from` to `to` with every record of this build's stamp replaced by `stamp`, streamed: a
/// debug binary is a gigabyte.
fn copy_restamped(from: &Path, to: &Path, stamp: Option<&str>) {
    let mine = letibot_harnessd::exe_stamp::RECORD.as_bytes();
    let theirs = stamp.map(|s| format!("LETIBOT_BUILD_STAMP=[{s}];").into_bytes());
    if let Some(t) = &theirs {
        assert_eq!(
            t.len(),
            mine.len(),
            "a same-length record keeps every offset"
        );
    }
    let mut src = std::fs::File::open(from).expect("the built daemon");
    // Streamed to the install's temp name and renamed in at the end: the target name appears whole
    // and executable, never as a gigabyte of half-written binary some fork could exec.
    let tmp = letibot_tools::testing::exec_temp_name(to);
    let mut dst = std::fs::File::create(&tmp).expect("the copy");
    let mut carry: Vec<u8> = Vec::new();
    let mut buf = vec![0u8; 1 << 22];
    let mut swapped = 0;
    loop {
        let n = src.read(&mut buf).unwrap();
        carry.extend_from_slice(&buf[..n]);
        if let Some(t) = &theirs {
            let mut at = 0;
            while let Some(i) = carry[at..].windows(mine.len()).position(|w| w == mine) {
                let i = at + i;
                carry[i..i + mine.len()].copy_from_slice(t);
                swapped += 1;
                at = i + mine.len();
            }
        }
        if n == 0 {
            dst.write_all(&carry).unwrap();
            break;
        }
        let keep = mine.len().min(carry.len());
        let cut = carry.len() - keep;
        dst.write_all(&carry[..cut]).unwrap();
        carry.drain(..cut);
    }
    if theirs.is_some() {
        assert!(swapped > 0, "the daemon carries its build record");
    }
    use std::os::unix::fs::PermissionsExt;
    dst.sync_all().expect("the copy is on the file");
    dst.set_permissions(std::fs::Permissions::from_mode(0o755))
        .expect("its mode");
    drop(dst);
    letibot_tools::testing::rename_exec(&tmp, to);
}

/// Another build's stamp, the same length as this one's.
fn another_stamp() -> String {
    let mine = letibot_harnessd::exe_stamp::mine();
    let (version, commit) = mine.split_once('+').expect("v+commit");
    let flipped: String = commit
        .chars()
        .map(|c| match c {
            '0'..='8' | 'a'..='e' => (c as u8 + 1) as char,
            '9' => '0',
            'f' => 'a',
            other => other,
        })
        .collect();
    format!("{version}+{flipped}")
}

fn start(home: &Path, exe: &Path, url: &str) -> Daemon {
    start_with(home, exe, url, None)
}

/// [`start`], with the launcher's exported `$LETIBOT_BIN` when the test stands in for one.
fn start_with(home: &Path, exe: &Path, url: &str, bin: Option<&Path>) -> Daemon {
    std::fs::write(
        home.join(".config/letibot/providers.toml"),
        format!(
            "# Written by crates/harnessd/tests/daemon_reexec.rs - a fake on loopback.\n\
             [deepseek]\nkey = \"sk-test\"\nurl = \"{url}\"\n"
        ),
    )
    .unwrap();
    let socket = home.join("d.sock");
    let mut cmd = letibot_testenv::daemon(exe);
    cmd.args([
        "--provider",
        "deepseek",
        "--model",
        "deepseek-flash",
        "--role",
        "leticode",
        "--no-queue",
        "--session",
        SESSION,
        "--workspace",
    ])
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
    .env("LETIBOT_REEXEC_CHECK_MS", "100")
    .env("LETIBOT_REEXEC_QUIET_MS", "500")
    .env_remove("DEEPSEEK_API_KEY");
    match bin {
        Some(dir) => cmd.env("LETIBOT_BIN", dir),
        None => cmd.env_remove("LETIBOT_BIN"),
    };
    let child = cmd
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
    Daemon(child)
}

fn exe_of(pid: u32) -> String {
    std::fs::read_link(format!("/proc/{pid}/exe"))
        .map(|p| p.display().to_string())
        .unwrap_or_default()
}

/// Watches one fact while the test waits for something else: whether the daemon's executable stops
/// being the deleted file. `/proc/<pid>/exe` follows an `exec`, so that change IS the re-exec, and
/// sampling it across a whole interval is what proves a re-exec did not happen DURING it — a pause
/// followed by one look proves nothing about the time it slept through. The watch runs between two
/// events the test controls and ends on either of them; a daemon that is simply gone answers "not
/// re-executed", which is the same reading `exe_of` gives elsewhere here.
struct ExeWatch {
    stop: Arc<AtomicBool>,
    saw: Arc<std::sync::Mutex<Option<String>>>,
    thread: Option<std::thread::JoinHandle<()>>,
}

/// The sampler's loop, between two events the test controls: end on the test's word, end when the
/// pid is gone (the process the box handed that number to is not our daemon), and record the first
/// executable that is not the deleted file.
fn sample_exe(pid: u32, stop: Arc<AtomicBool>, saw: Arc<std::sync::Mutex<Option<String>>>) {
    loop {
        if stop.load(Ordering::SeqCst) || !std::path::Path::new(&format!("/proc/{pid}")).exists() {
            return;
        }
        let now = exe_of(pid);
        if !now.is_empty() && !now.ends_with("(deleted)") {
            *saw.lock().unwrap_or_else(|e| e.into_inner()) = Some(now);
            return;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

impl ExeWatch {
    fn start(pid: u32) -> ExeWatch {
        let stop = Arc::new(AtomicBool::new(false));
        let saw = Arc::new(std::sync::Mutex::new(None));
        let (s, w) = (stop.clone(), saw.clone());
        let thread = std::thread::spawn(move || sample_exe(pid, s, w));
        ExeWatch {
            stop,
            saw,
            thread: Some(thread),
        }
    }

    /// Stop, join, and say what crossed: `Some(path)` is a re-exec the test did not expect.
    fn into_violation(mut self) -> Option<String> {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
        self.saw.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }
}

impl Drop for ExeWatch {
    /// A panic on the way out must not leave the sampler spinning on a pid that is nobody's.
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
    }
}

fn log(home: &Path) -> String {
    std::fs::read_to_string(home.join("daemon.log")).unwrap_or_default()
}

fn caps() -> Caps {
    Caps {
        can_decide: true,
        ..Caps::default()
    }
}

/// Attach until the daemon answers with its session live, through the gap an exec leaves.
fn attach_live(socket: &Path) -> (HeadClient, ServerFrame) {
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        if let Ok((head, hello, _reader)) =
            HeadClient::attach(socket, SESSION, 0, "tui", "dead", caps())
            && let ServerFrame::Hello { sessions, .. } = &hello
            && sessions.iter().any(|b| b.session_id == SESSION && b.live)
        {
            return (head, hello);
        }
        assert!(
            Instant::now() < deadline,
            "the session never came back live"
        );
        std::thread::sleep(Duration::from_millis(100));
    }
}

fn wait_for(what: &str, home: &Path, mut cond: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(120);
    while !cond() {
        assert!(
            Instant::now() < deadline,
            "{what} never happened; the daemon said:\n{}",
            log(home)
        );
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn a_replaced_build_is_taken_up_when_idle_and_the_session_keeps_its_exposure_and_mode() {
    let fake = fake();
    let home = scratch();
    let exe = home.join("bin/harnessd");
    copy_restamped(Path::new(env!("CARGO_BIN_EXE_harnessd")), &exe, None);
    let socket = home.join("d.sock");
    let mut daemon = start(&home, &exe, &fake.url);
    let pid = daemon.0.id();

    // The session is exposed, in a mode of its own, and has a turn behind it.
    let (mut head, _hello) = attach_live(&socket);
    head.slash(0, "remote-control on").expect("expose");
    head.set_mode(0, "allow-all", true).expect("the mode");
    head.prompt(0, "first").expect("a prompt");
    wait_for("the first turn", &home, || {
        fake.seen.load(Ordering::SeqCst) >= 1
    });
    let store = || {
        Store::open_set(
            &home.join("store"),
            &project_key(&home.join("ws").display().to_string()),
        )
        .expect("the store")
    };
    wait_for("the exposure and the mode in the store", &home, || {
        store().remote_control(SESSION).unwrap_or(false)
            && store().session_mode(SESSION).ok().flatten().is_some()
    });
    let mode = store().session_mode(SESSION).unwrap().map(|(m, _)| m);

    // A turn in flight holds the re-exec off, whatever the file now holds.
    fake.hold.store(true, Ordering::SeqCst);
    let held_at = fake.seen.load(Ordering::SeqCst);
    head.prompt(0, "second").expect("a prompt");
    wait_for("the held turn", &home, || {
        fake.seen.load(Ordering::SeqCst) > held_at
    });
    let build = another_stamp();
    let next = home.join("bin/harnessd.next");
    copy_restamped(
        Path::new(env!("CARGO_BIN_EXE_harnessd")),
        &next,
        Some(&build),
    );
    let answered_at = fake.answered.load(Ordering::SeqCst);
    let watch = ExeWatch::start(pid);
    std::fs::rename(&next, &exe).unwrap();
    // The daemon's own look is the event: it read the file, found another build, and refused it
    // because the turn runs. Asserting at that moment says nothing about the looks after it, so
    // the interval is watched rather than slept through.
    wait_for("the busy daemon saying it waits", &home, || {
        log(&home).contains("re-exec waits")
    });
    // The turn ends and the fake writes its answer. Everything between the install and that answer
    // is a turn in flight, so the proof is an ORDER — no re-exec before the turn is over — rather
    // than a pause that happened to be longer than the check period.
    fake.hold.store(false, Ordering::SeqCst);
    wait_for("the held turn's answer", &home, || {
        fake.answered.load(Ordering::SeqCst) > answered_at
    });
    if let Some(now) = watch.into_violation() {
        panic!(
            "a daemon re-executed while its turn was in flight: {now}\n{}",
            log(&home)
        );
    }

    // The turn is over: the daemon takes the new build up, in the same process.
    wait_for("the re-exec", &home, || {
        let now = exe_of(pid);
        !now.is_empty() && !now.ends_with("(deleted)")
    });
    assert!(
        daemon.0.try_wait().expect("the child").is_none(),
        "the daemon's process ended instead of re-executing:\n{}",
        log(&home)
    );
    let _ = head.detach();

    let (head, hello) = attach_live(&socket);
    let ServerFrame::Hello { snapshot, .. } = &hello else {
        panic!("{hello:?}")
    };
    let said = format!("daemon updated to {build}");
    let told = |s: &Option<Box<letibot_sessionlog::view::Snapshot>>| {
        s.as_ref().is_some_and(|s| {
            s.warnings
                .iter()
                .any(|w| w.code == "daemon_updated" && w.detail == said)
        })
    };
    if !told(snapshot) {
        // The notice may land after the first attach; a second look reads the session's view.
        wait_for("the update notice", &home, || {
            HeadClient::attach(&socket, SESSION, 0, "tui", "dead", caps())
                .ok()
                .is_some_and(|(_, h, _)| match &h {
                    ServerFrame::Hello { snapshot, .. } => told(snapshot),
                    _ => false,
                })
        });
    }
    assert!(
        store().remote_control(SESSION).unwrap(),
        "the exposure is kept"
    );
    assert_eq!(
        store().session_mode(SESSION).unwrap().map(|(m, _)| m),
        mode,
        "the mode is kept"
    );
    assert!(
        log(&home).contains(&format!(
            "updated from build {}",
            letibot_harnessd::exe_stamp::mine()
        )),
        "{}",
        log(&home)
    );
    // The session still runs turns on the new build.
    let before = fake.seen.load(Ordering::SeqCst);
    let mut head = head;
    head.prompt(0, "third").expect("a prompt");
    wait_for("a turn after the re-exec", &home, || {
        fake.seen.load(Ordering::SeqCst) > before
    });
    let _ = head.detach();
    drop(daemon);
    let _ = std::fs::remove_dir_all(&home);
}

/// How long this test waits for one thing to happen. A gate box running several checks at once
/// made the two re-exec tests time out at `wait_for`'s two minutes while the same two passed in
/// ~25 s each alone (lab1x1, load 314, 2026-12-31). What is asserted is WHICH goodbye a head is
/// given, not how fast it arrives, so the wait is the box's problem rather than the test's.
const PATIENCE: Duration = Duration::from_secs(300);

fn wait_up_to(what: &str, home: &Path, patience: Duration, mut cond: impl FnMut() -> bool) {
    let deadline = Instant::now() + patience;
    while !cond() {
        assert!(
            Instant::now() < deadline,
            "{what} never happened; the daemon said:\n{}",
            log(home)
        );
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// The goodbye a re-exec leaves a seated head with is the sentence the session is told in its own
/// transcript, so a holder reading it can tell a handover onto a build from a daemon that died. The
/// measured cause of `failed: the daemon closed this connection: daemon shutting down` on every
/// package a deploy touched (2026-12-31, three sessions in one night): the close carried no reason,
/// and the socket's fallback was the only sentence there was.
#[test]
fn the_goodbye_a_re_exec_leaves_its_head_with_names_the_build() {
    use letibot_sessionlog::protocol::bye;

    let fake = fake();
    let home = scratch();
    let exe = home.join("bin/harnessd");
    copy_restamped(Path::new(env!("CARGO_BIN_EXE_harnessd")), &exe, None);
    let socket = home.join("d.sock");
    let mut daemon = start(&home, &exe, &fake.url);
    let pid = daemon.0.id();

    // One turn behind the head, so the daemon is idle-and-quiet rather than never-having-run.
    let (mut head, _hello, mut reader) =
        HeadClient::attach(&socket, SESSION, 0, "tui", "dead", caps()).expect("a seated head");
    head.prompt(0, "first").expect("a prompt");
    wait_up_to("the first turn", &home, PATIENCE, || {
        fake.seen.load(Ordering::SeqCst) >= 1
    });

    let build = another_stamp();
    let next = home.join("bin/harnessd.next");
    copy_restamped(
        Path::new(env!("CARGO_BIN_EXE_harnessd")),
        &next,
        Some(&build),
    );
    std::fs::rename(&next, &exe).unwrap();

    // The head is owed the goodbye before the socket closes, whatever else the session had queued.
    let deadline = Instant::now() + PATIENCE;
    let said = loop {
        assert!(
            Instant::now() < deadline,
            "the daemon re-executed without saying goodbye to its head; it said:\n{}",
            log(&home)
        );
        let frame: ServerFrame = reader.read().expect("a frame before the socket closes");
        if let ServerFrame::Bye { reason } = frame {
            break reason;
        }
    };
    assert_eq!(
        said,
        bye::updated(&build),
        "a head holding a session through an update is told the build it is being handed to, in \
         the words a head reads a handover from"
    );
    assert_eq!(
        bye::handover(&said),
        Some(build.clone()),
        "and the build comes back out of the sentence, which is the half the bridge acts on"
    );

    wait_up_to("the re-exec", &home, PATIENCE, || {
        let now = exe_of(pid);
        !now.is_empty() && !now.ends_with("(deleted)")
    });
    assert!(
        daemon.0.try_wait().expect("the child").is_none(),
        "the goodbye was said by a daemon that exited instead of re-executing:\n{}",
        log(&home)
    );
    let _ = head.detach();
    drop(daemon);
    let _ = std::fs::remove_dir_all(&home);
}

/// A deploy replaces the harnessd a launcher starts from, not the checkout's own `target/release`
/// file a daemon may have been started from - and that file can be gone by then. The daemon takes
/// the installed binary up, whatever path it was started from.
#[test]
fn the_installed_binary_is_taken_up_over_the_path_the_daemon_started_from() {
    let fake = fake();
    let home = scratch();
    let started_from = home.join("co/target/release/harnessd");
    let inst_dir = home.join("inst");
    let installed = inst_dir.join("harnessd");
    std::fs::create_dir_all(started_from.parent().unwrap()).unwrap();
    std::fs::create_dir_all(&inst_dir).unwrap();
    copy_restamped(
        Path::new(env!("CARGO_BIN_EXE_harnessd")),
        &started_from,
        None,
    );
    // The installed one starts as the same build: one inode, two names.
    std::fs::hard_link(&started_from, &installed).unwrap();
    let socket = home.join("d.sock");
    let mut daemon = start_with(&home, &started_from, &fake.url, Some(&inst_dir));
    let pid = daemon.0.id();
    let (mut head, _hello) = attach_live(&socket);
    let _ = head.detach();

    // The deploy installs another build where the launcher starts from; the file this daemon was
    // started from is deleted, which is what `(deleted)` in `/proc/<pid>/exe` is.
    let build = another_stamp();
    let next = inst_dir.join("harnessd.next");
    copy_restamped(
        Path::new(env!("CARGO_BIN_EXE_harnessd")),
        &next,
        Some(&build),
    );
    std::fs::rename(&next, &installed).unwrap();
    std::fs::remove_file(&started_from).unwrap();

    wait_up_to(
        "the re-exec onto the installed binary",
        &home,
        PATIENCE,
        || {
            let now = exe_of(pid);
            installed.as_path() == Path::new(&now)
        },
    );
    assert!(
        daemon.0.try_wait().expect("the child").is_none(),
        "the daemon ended instead of re-executing onto the installed build:\n{}",
        log(&home)
    );
    assert!(
        log(&home).contains(&format!("re-executing onto build {build}")),
        "the build taken up was the installed one:\n{}",
        log(&home)
    );
    let (_head, _hello) = attach_live(&socket);
    drop(daemon);
    let _ = std::fs::remove_dir_all(&home);
}
