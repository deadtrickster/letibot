//! A head whose terminal is gone leaves. It does not draw for nobody.
//!
//! A shot or tap driver starts `letibot-tui --replay FILE.jsonl` on a pty, looks at it, and dies
//! without killing it. The head survives with a descriptor that reads EOF, answers every write
//! with `EIO` and reports `POLLHUP`, and the loop it is left in renders a whole frame per pass:
//! 51 of these held lab2x1 at load ~95 on 2026-12-31 and voided a production model gate. The
//! kernel's own ending is no help — `SIGHUP` goes to the terminal's foreground group and to the
//! session that holds the line as *controlling*, and a head a driver started in the background is
//! in neither — so the head is the only one who can notice. Both loops are asked here: `--replay`,
//! which needs nothing else, and the live one, against a daemon that answers and holds nothing,
//! because a head with a healthy link and no glass is the same orphan with an excuse.

use std::ffi::OsStr;
use std::io::{Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::net::UnixListener;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use letibot_sessionlog::ScrubReport;
use letibot_sessionlog::event::Envelope;
use letibot_sessionlog::protocol::{ClientFrame, PROTOCOL_VERSION, ServerFrame};
use letibot_sessionlog::registry::SessionWiring;
use letibot_sessionlog::testing;
use letibot_sessionlog::wire::{FrameReader, FrameWriter};

/// How long the head gets to notice. Its own read is paced at ~100 ms (`VTIME=1`), so a loop
/// still in it sees the hangup on the pass it is in; anything past this is a head nothing is
/// waiting for and nobody is looking at.
const EXIT_WITHIN: Duration = Duration::from_secs(2);

/// What the head may spend between the terminal going and the exit. A head that leaves renders
/// its way out in milliseconds; one that spins paints a 100x30 screen every pass and burns a
/// core — 60-95% each was the measurement this test exists to keep down. A small fraction of what
/// a spin piles up in this window, and roomy for a loaded check box.
const CPU_BUDGET_MS: u64 = 250;

/// How long the head is given to draw its first frame before the terminal is taken away: the bug
/// is a head that was working and lost its glass, not one that never started.
const START_WITHIN: Duration = Duration::from_secs(10);

/// And the longest the settle waits once it has seen anything: a frame that never goes quiet is a
/// head in its loop as much as a quiet one is.
const SETTLED_AT_MOST: Duration = Duration::from_secs(3);

/// A scratch directory that survives the test's own failure, so a stuck run leaves its state.
fn scratch(tag: &str) -> PathBuf {
    let mut p = testing::scratch_root();
    p.push(format!("letibot-gonetty-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&p);
    std::fs::create_dir_all(&p).expect("a scratch dir");
    p
}

/// The log the head replays: the recorded session `--demo` draws, in the one-`Envelope`-per-line
/// form `--replay` reads. Generated rather than checked in, so the fixture cannot drift from the
/// events the head knows how to draw.
fn replay_log(dir: &Path) -> PathBuf {
    let path = dir.join("replay.jsonl");
    let mut f = std::fs::File::create(&path).expect("the replay log is writable");
    for (i, event) in testing::recorded_session().into_iter().enumerate() {
        let env = Envelope {
            session_id: "s-gone".into(),
            seq: i as u64 + 1,
            ts: 0,
            event,
        };
        writeln!(
            f,
            "{}",
            serde_json::to_string(&env).expect("an envelope writes itself")
        )
        .expect("the replay log takes a line");
    }
    path
}

/// The head on a pty the way a driver has it: fds 0,1,2 on the slave, the master held here.
///
/// Deliberately **not** the child's controlling terminal. A driver that starts a head in the
/// background and dies leaves exactly this, and it is why the head is still there to be asked:
/// the kernel's hang-up signal goes to the foreground group of the terminal's session, and a head
/// with no controlling terminal belongs to neither. Making it controlling would have the kernel
/// kill the head, and the test would pass for the wrong reason.
fn start_head(
    home: &Path,
    run: &Path,
    head_args: &[&OsStr],
) -> (std::process::Child, std::fs::File) {
    let pty = letibot_tools::exec::pty::Pty::open().expect("a pty");
    let ws = libc::winsize {
        ws_row: 30,
        ws_col: 100,
        ws_xpixel: 0,
        ws_ypixel: 0,
    };
    assert_eq!(
        unsafe { libc::ioctl(pty.slave_fd(), libc::TIOCSWINSZ, &ws) },
        0,
        "the pty takes a window size"
    );
    let mut cmd = letibot_testenv::command(env!("CARGO_BIN_EXE_letibot-tui"));
    cmd.args(head_args)
        // Prefs and config are read from `HOME`, and a daemon's socket from the runtime dir:
        // both are this run's, never the box's. The other XDG dirs come from `isolate`.
        .env("HOME", home)
        .env("XDG_RUNTIME_DIR", run)
        .env("TERM", "xterm-256color")
        .env("USER", "letibot-test")
        .current_dir(home)
        .stdin(pty.stdio().expect("stdin on the pty"))
        .stdout(pty.stdio().expect("stdout on the pty"))
        .stderr(pty.stdio().expect("stderr on the pty"));
    let child = cmd.spawn().expect("the head starts");
    let master = pty.into_master();
    // Readable now: the drain below is what keeps the head's output queue from filling while it
    // paints its first frames, so a full queue is never what makes it wait.
    let flags = unsafe { libc::fcntl(master.as_raw_fd(), libc::F_GETFL) };
    assert!(flags >= 0, "the master's flags read");
    assert_eq!(
        unsafe { libc::fcntl(master.as_raw_fd(), libc::F_SETFL, flags | libc::O_NONBLOCK) },
        0,
        "the master takes O_NONBLOCK"
    );
    (child, master)
}

/// Everything the master will give right now, and nothing when it has nothing.
fn drain(master: &mut std::fs::File) -> usize {
    let mut buf = [0u8; 16 * 1024];
    let mut got = 0;
    while let Ok(n) = master.read(&mut buf) {
        if n == 0 {
            break;
        }
        got += n;
    }
    got
}

/// The process's own CPU in milliseconds, off its `/proc` row: `utime` and `stime`, in clock
/// ticks. `None` once it is gone, and on a box with no `/proc` — the CPU half of the measurement
/// is Linux's; the exit half is asked of every box.
fn cpu_ms(pid: u32) -> Option<u64> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    // The command name is field 2 and may hold spaces and parentheses: the numbered fields
    // resume after the last `)`, and the first word there is field 3. `utime` is field 14.
    let mut fields = stat.rsplit_once(')')?.1.split_whitespace();
    let utime = fields.nth(11)?.parse::<u64>().ok()?;
    let stime = fields.next()?.parse::<u64>().ok()?;
    let hz = unsafe { libc::sysconf(libc::_SC_CLK_TCK) };
    let hz = if hz > 0 { hz as u64 } else { 100 };
    Some((utime + stime).saturating_mul(1000) / hz)
}

/// Let the head draw. The first frame is thousands of bytes, so a head that has written some and
/// then gone quiet for 200 ms has finished a pass and is in the loop this is about. A head that
/// wrote nothing inside `START_WITHIN` is closed on anyway: a driver that dies before the first
/// frame leaves the same orphan, and this returns how many bytes it did draw for the report.
fn let_it_draw(child: &mut std::process::Child, master: &mut std::fs::File) -> usize {
    let began = Instant::now();
    let mut wrote = 0usize;
    let mut quiet = Duration::ZERO;
    while began.elapsed() < START_WITHIN {
        let got = drain(master);
        if got > 0 {
            wrote += got;
            quiet = Duration::ZERO;
        } else {
            quiet += Duration::from_millis(20);
        }
        if wrote > 0 && quiet >= Duration::from_millis(200) {
            break;
        }
        // A head whose frame never goes quiet — a clock in its status line, a stream still
        // pacing — is in its loop too. Three seconds of drawing is proof enough, and the test
        // has no business waiting longer for one.
        if wrote > 0 && began.elapsed() >= SETTLED_AT_MOST {
            break;
        }
        if let Ok(Some(status)) = child.try_wait() {
            panic!(
                "the head left on its own ({status}) after {wrote} bytes, before anything closed \
                 its terminal: this test has no way to know the loop was ever running, and the \
                 reason it left is the reason to look at first."
            );
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    wrote
}

/// The driver dies: every master descriptor this side holds goes, which is what makes the head's
/// terminal a hung-up one rather than an idle one. Then the two questions the bug is about — did
/// the head leave, and what did leaving cost — are answered from the process itself.
///
/// The exit CODE is not asked about: a live head prints the session it served on its way out, and
/// that print fails on a dead stdout, which is the launcher's business and not this one. What is
/// asked is that the head ended by itself rather than on a signal — an exit through a terminal
/// that answers every write with `EIO` must be an exit.
fn expect_a_quick_exit(child: &mut std::process::Child, master: std::fs::File, drew: usize) {
    let pid = child.id();
    let before = cpu_ms(pid);
    drop(master);

    let closed_at = Instant::now();
    let mut spent_ms = 0u64;
    let outcome = loop {
        if let (Some(now), Some(before)) = (cpu_ms(pid), before) {
            spent_ms = spent_ms.max(now.saturating_sub(before));
        }
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) => {}
            Err(e) => panic!("the head cannot be waited for: {e}"),
        }
        if closed_at.elapsed() >= EXIT_WITHIN {
            break None;
        }
        std::thread::sleep(Duration::from_millis(20));
    };

    let Some(status) = outcome else {
        // Never leave behind the orphan this test is about, whatever else it has to say.
        let _ = child.kill();
        let _ = child.wait();
        panic!(
            "the head was still running {EXIT_WITHIN:?} after the last master descriptor closed \
             (it had drawn {drew} bytes first) and had burned {spent_ms} ms of CPU in that window. \
             A head whose terminal is gone has nobody to draw for and nothing to read: its loop \
             must end. See `head::terminal_is_gone`."
        );
    };
    if before.is_some() {
        assert!(
            spent_ms <= CPU_BUDGET_MS,
            "the head left, but it spent {spent_ms} ms of CPU on the way out (budget \
             {CPU_BUDGET_MS} ms): that is the spin, told slowly"
        );
    }
    assert!(
        status.code().is_some(),
        "the head did not leave so much as die on a signal ({status}): a head whose terminal is \
         gone is asked to END, not to crash on the first write that comes back `EIO`"
    );
}

/// The run's own HOME and runtime dir, so nothing a head reads or makes is the box's.
fn isolated_dirs(tag: &str) -> (PathBuf, PathBuf) {
    letibot_testenv::isolate();
    let work = scratch(tag);
    let home = work.join("home");
    let run = work.join("run");
    std::fs::create_dir_all(&home).expect("a home");
    std::fs::create_dir_all(&run).expect("a runtime dir");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&run, std::fs::Permissions::from_mode(0o700))
            .expect("the runtime dir is this user's alone");
    }
    (home, run)
}

#[test]
fn a_replay_head_whose_terminal_closed_exits_and_burns_nothing() {
    let (home, run) = isolated_dirs("replay");
    let replay = replay_log(&home);
    let (mut child, mut master) =
        start_head(&home, &run, &[OsStr::new("--replay"), replay.as_os_str()]);

    let drew = let_it_draw(&mut child, &mut master);
    expect_a_quick_exit(&mut child, master, drew);
}

/// A daemon that says hello to one head and then holds the connection open, saying nothing: the
/// live loop's best case, so the only reason this head has to leave is its terminal.
fn hello_daemon(path: &Path) -> std::thread::JoinHandle<()> {
    let listener = UnixListener::bind(path).expect("the socket binds");
    std::thread::spawn(move || {
        let Ok((stream, _)) = listener.accept() else {
            return;
        };
        let mut r = FrameReader::new(stream.try_clone().unwrap());
        let mut w = FrameWriter::new(stream);
        // A named session: an empty one is the daemon's way of saying "nothing to attach to", and
        // a head that left because of THAT would be leaving for the wrong reason.
        let hello = ServerFrame::Hello {
            protocol_version: PROTOCOL_VERSION,
            session_id: "s-live".into(),
            head_id: "h-gone".into(),
            dropped: 0,
            snapshot: None,
            resumed_from: None,
            scrubbed: ScrubReport::default(),
            wiring: SessionWiring::default(),
            sessions: Vec::new(),
        };
        if w.write(&hello).is_err() {
            return;
        }
        // Read to the end so the head's frames never fill a socket buffer it is not watching.
        while r.read::<ClientFrame>().is_ok() {}
    })
}

#[test]
fn a_live_head_whose_terminal_closed_leaves_though_the_daemon_holds_the_link() {
    let (home, run) = isolated_dirs("live");
    let socket = run.join("harnessd.sock");
    let daemon = hello_daemon(&socket);

    let (mut child, mut master) =
        start_head(&home, &run, &[OsStr::new("--socket"), socket.as_os_str()]);
    let drew = let_it_draw(&mut child, &mut master);
    expect_a_quick_exit(&mut child, master, drew);

    // The daemon's reader ends when the head's socket does, which it has by now.
    let _ = daemon.join();
}
