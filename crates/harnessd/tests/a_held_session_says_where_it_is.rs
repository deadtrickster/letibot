//! A daemon started for a session another live process holds says WHICH process holds it, WHERE
//! that process's folder is, and the command that opens the session there — over the socket, to
//! the head that came for it — instead of the bare "daemon shutting down".
//!
//! The report this is for: `--continue s-<id>` from a folder that only CONTAINS the session's own
//! folder started a daemon there, which found the writer row held and went — and all the head
//! printed was "the daemon ended this head — daemon shutting down", the reason being in the log.

use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::time::Duration;

use letibot_sessionlog::protocol::{Caps, ClientFrame, PROTOCOL_VERSION, ServerFrame};
use letibot_sessionlog::testing::{scratch_root, wait_for};
use letibot_sessionlog::wire::{FrameReader, FrameWriter};
use letibot_tokencore::store::{SessionRecord, Store};

/// The session the operator asked for: theirs, in a folder of its own.
const SESSION: &str = "s-1796282022052650166";

/// A child process this test owns, killed when the test ends however it ends: the writer row's
/// holder has to be a process that is really running, and a leaked `sleep` outlives the run.
struct Live(Child);

impl Drop for Live {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// A daemon, killed and reaped on the way out.
struct Daemon(Child);

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn scratch(tag: &str) -> PathBuf {
    static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let d = scratch_root().join(format!(
        "lb-held-{tag}-{}-{}",
        std::process::id(),
        SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ));
    let _ = std::fs::remove_dir_all(&d);
    for sub in ["ws", "ws/llama.cpp-cachetier", ".config/letibot", "run"] {
        std::fs::create_dir_all(d.join(sub)).expect("a fixture directory");
    }
    d
}

/// The daemon, started the way the launcher starts one for a folder: the same flags, a socket of
/// its own, and its records under this test's runtime dir rather than the box's.
fn start(home: &Path, ws: &Path, db: &Path, socket: &Path) -> Daemon {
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
        .arg(ws)
        .arg("--store")
        .arg(db)
        .arg("--socket")
        .arg(socket)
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
    Daemon(child)
}

#[test]
fn a_daemon_started_for_a_held_session_names_the_daemon_that_holds_it_and_the_way_in() {
    let home = scratch("elsewhere");
    let ws = home.join("ws");
    let far = ws.join("llama.cpp-cachetier");
    std::fs::write(
        home.join(".config/letibot/providers.toml"),
        // A door on loopback with a key: this test never runs a turn, and no listener is needed.
        "[deepseek]\nkey = \"sk-test\"\nurl = \"http://127.0.0.1:9/v1/chat/completions\"\n",
    )
    .expect("providers.toml");

    // The session is a row in the store, in its own folder — the folder that is NOT the one this
    // daemon is being started for.
    let db = home.join("sessions.db");
    let store = Store::open(&db).expect("the store opens");
    store
        .put_session(&SessionRecord {
            id: SESSION.into(),
            title: Some("cachetier".into()),
            model_id: "deepseek-flash".into(),
            dialect_sha: "d".into(),
            workspace_root: far.display().to_string(),
            owner: "op".into(),
            role: None,
            approvers: vec![],
            parent_session_id: None,
        })
        .expect("the session's row");

    // And a live process holds its writer row: in the report that process was the daemon of the
    // session's own folder, and any running process stands in for it here (the row is the whole
    // fact `held` reads).
    let holder = Live(
        Command::new("/bin/sleep")
            .arg("60")
            .spawn()
            .expect("a holder"),
    );
    let pid = holder.0.id();
    store
        .claim_session_writer(
            SESSION,
            &format!("elsewhere/{pid}/1"),
            pid,
            &letibot_harnessd::mergequeue::lease::this_daemon().host,
            letibot_sessionlog::registry::now_ms(),
            0,
        )
        .expect("the claim writes");

    // The record a launcher writes beside its socket, which is what names the holder's folder:
    // without it the sentence could only name the process.
    let rundir = home.join("run/letibot");
    std::fs::create_dir_all(&rundir).expect("the runtime dir");
    std::fs::write(
        rundir.join(format!("test-{pid}.json")),
        serde_json::json!({
            "workspace": far.display().to_string(),
            "socket": home.join("far.sock").display().to_string(),
            "pid": pid,
            "role": "leticode",
        })
        .to_string(),
    )
    .expect("the daemon record");

    let socket = home.join("d.sock");
    let _daemon = start(&home, &ws, &db, &socket);

    // The head the launcher would exec: it attaches, and the last thing it is owed is the reason.
    // A bare attach — no `--resume` — because that is what a head does when the launcher started
    // the daemon for it.
    let reason = wait_for("the daemon's goodbye to the head", || goodbye(&socket));

    let sentence = format!("cd {} && letibot --session {SESSION}", far.display());
    assert!(
        reason.contains(&format!("held by the daemon of {}", far.display())),
        "the goodbye names the holder's FOLDER, which is the thing the head could not work out: \
         {reason}"
    );
    assert!(
        reason.contains(&format!("pid {pid}")),
        "and the process holding it, so a person can find it: {reason}"
    );
    assert!(
        reason.contains(&sentence),
        "and the way in, spelled out: {reason}"
    );
    assert!(
        !reason.contains("daemon shutting down"),
        "the bare goodbye is the defect: {reason}"
    );
}

/// The `Bye` a head seated on `socket` is owed, or `None` while the daemon has not bound it yet.
/// A daemon that has gone before the head arrives answers `None` for ever, and [`wait_for`] fails
/// the test saying so rather than passing on a goodbye nobody read.
fn goodbye(socket: &Path) -> Option<String> {
    let stream = UnixStream::connect(socket).ok()?;
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .ok()?;
    let mut reader = FrameReader::new(stream.try_clone().ok()?);
    let mut writer = FrameWriter::new(stream);
    writer
        .write(&ClientFrame::Attach {
            protocol_version: PROTOCOL_VERSION,
            // What a head the launcher started sends: the daemon's own session, whichever it is.
            session_id: String::new(),
            since_seq: 0,
            kind: "tui".into(),
            identity: "dead".into(),
            caps: Caps::default(),
        })
        .ok()?;
    loop {
        match reader.read::<ServerFrame>() {
            Ok(ServerFrame::Bye { reason }) => return Some(reason),
            // A refusal is an ANSWER, and the wrong one: the head came for a session this daemon
            // holds, so a `Rejected` is a defect and not a reason to look again.
            Ok(ServerFrame::Rejected { reason, .. }) => {
                panic!("the daemon refused the head instead of seating it: {reason}")
            }
            // A seated head's stream: a snapshot, a warning, a fill. None of them is the answer.
            Ok(_) => {}
            Err(_) => return None,
        }
    }
}
