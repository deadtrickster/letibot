//! `program-pty`: run a program on a pty of its own in a terminal that answers the Program Status
//! Protocol's probe for it, and publish what the program then reports to a file.
//!
//! Under tmux the probe never reaches the outer terminal - tmux drops the OSC and answers the DA1
//! query behind it itself - and a program told "no reply, then DA1" speaks nothing. So the proxy is
//! the program's terminal: it answers the probe before the bytes behind it go on.

use std::io::{Read, Write};
use std::os::fd::RawFd;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use letibot_vt::program_status::{Event, Message, Records, Scanner, State};

use super::Pty;
use super::pty::controlling_terminal;
use super::shell::set_size;

/// The variable the program and its children find the published status at: a bridge is a child of
/// the program, and this is how it knows its own seat's program speaks.
pub const STATUS_ENV: &str = "LETIBOT_PROGRAM_STATUS";

/// The protocol itself, re-exported for a caller that holds no `letibot-vt` of its own: a bridge
/// reads the snapshot and words it exactly as the pane does.
pub use letibot_vt::program_status;

/// Set by SIGWINCH: the outer terminal moved, so the pty moves with it.
static WINCH: AtomicBool = AtomicBool::new(false);

extern "C" fn on_winch(_: libc::c_int) {
    WINCH.store(true, Ordering::SeqCst);
}

/// Run `command` as a program on its own pty, publishing its records under `dir`.
pub fn run(command: &[String], dir: &Path) -> i32 {
    run_on(command, dir, 0, 1)
}

/// [`run`] on given descriptors: the outer terminal's input and output. A test hands it a pty of
/// its own and plays the outer terminal.
pub fn run_on(command: &[String], dir: &Path, input: RawFd, output: RawFd) -> i32 {
    let Some(prog) = command.first() else {
        eprintln!("program-pty: a program to run, after `--`");
        return 2;
    };
    let pty = match Pty::open() {
        Ok(p) => p,
        Err(e) => {
            eprintln!("program-pty: no pty: {e}");
            return 125;
        }
    };
    // The outer terminal's rectangle, when there is one: a pipe has none, and the default stands.
    if let Ok(master) = pty.input() {
        let (cols, rows) = winsize(input).unwrap_or((80, 24));
        set_size(&master, cols, rows);
    }
    let status = dir.join(format!("{}.json", std::process::id()));
    if let Err(e) = std::fs::create_dir_all(dir) {
        eprintln!("program-pty: no status directory {}: {e}", dir.display());
    }
    let mut cmd = std::process::Command::new(prog);
    cmd.args(&command[1..]);
    cmd.env(STATUS_ENV, &status);
    let (a, b, c) = match (pty.stdio(), pty.stdio(), pty.stdio()) {
        (Ok(a), Ok(b), Ok(c)) => (a, b, c),
        _ => {
            eprintln!("program-pty: the pty's slave end");
            return 125;
        }
    };
    cmd.stdin(a).stdout(b).stderr(c);
    controlling_terminal(&mut cmd, pty.slave_fd());
    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            eprintln!("program-pty: {prog}: {e}");
            return 127;
        }
    };
    let pid = child.id() as i32;
    let master = pty.into_master();
    drop(cmd);
    let mut reader = match master.try_clone() {
        Ok(r) => r,
        Err(e) => {
            eprintln!("program-pty: the pty master: {e}");
            return 125;
        }
    };
    let _raw = Raw::arm(input);
    // SAFETY: `on_winch` stores into an atomic and calls nothing.
    unsafe { libc::signal(libc::SIGWINCH, on_winch as libc::sighandler_t) };
    let done = Arc::new(AtomicBool::new(false));
    let exit = Arc::new(AtomicI32::new(0));
    let thread = {
        let done = Arc::clone(&done);
        let exit = Arc::clone(&exit);
        let status = status.clone();
        std::thread::Builder::new()
            .name("program-pty".into())
            .spawn(move || {
                let mut scanner = Scanner::new();
                let mut records = Records::new();
                let mut since_ms = now_ms();
                let mut last: Option<(State, Option<program_status::Kind>, Option<String>)> = None;
                let mut buf = [0u8; 8192];
                loop {
                    let n = match reader.read(&mut buf) {
                        Ok(0) => break,
                        Ok(n) => n,
                        Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                        Err(_) => break,
                    };
                    let chunk = &buf[..n];
                    let events = scanner.feed(chunk);
                    // The reply goes to the program before the bytes behind the probe: a DA1 answer
                    // that arrives first is a program told the protocol is unsupported.
                    if events
                        .iter()
                        .any(|(_, e)| matches!(e, Event::Message(Message::Query)))
                    {
                        let _ = reader.write_all(program_status::query_reply());
                    }
                    if records.observe(&events) {
                        let root = records.root();
                        let now = root.as_ref().map(|r| (r.state, r.kind, r.msg.clone()));
                        if last.as_ref() != Some(&now) {
                            since_ms = now_ms();
                            last = Some(now);
                        }
                        publish(&status, &snapshot_json(&records, since_ms, now_ms()));
                    }
                    write_all(output, chunk);
                }
                records.end_program();
                publish(&status, &snapshot_json(&records, since_ms, now_ms()));
                exit.store(
                    child.wait().ok().and_then(|s| s.code()).unwrap_or(1),
                    Ordering::SeqCst,
                );
                done.store(true, Ordering::SeqCst);
            })
    };
    if thread.is_err() {
        eprintln!("program-pty: no thread for the pane");
        return 125;
    }
    let mut buf = [0u8; 8192];
    loop {
        if done.load(Ordering::SeqCst) {
            break;
        }
        if WINCH.swap(false, Ordering::SeqCst)
            && let Some((cols, rows)) = winsize(input)
        {
            set_size(&master, cols, rows);
            // SAFETY: our own child's pid, and SIGWINCH.
            unsafe { libc::kill(pid, libc::SIGWINCH) };
        }
        let mut pfd = libc::pollfd {
            fd: input,
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: one initialised pollfd and a timeout in milliseconds.
        let ready = unsafe { libc::poll(&mut pfd, 1, 100) };
        if ready <= 0 || pfd.revents & libc::POLLIN == 0 {
            continue;
        }
        // SAFETY: a read into a live buffer of its own length.
        let n = unsafe { libc::read(input, buf.as_mut_ptr().cast(), buf.len()) };
        if n <= 0 {
            // The outer terminal is gone: the pane is over, so the program goes with it.
            // SAFETY: our own child's pid, and SIGHUP.
            unsafe { libc::kill(pid, libc::SIGHUP) };
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
            while !done.load(Ordering::SeqCst) && std::time::Instant::now() < deadline {
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            if !done.load(Ordering::SeqCst) {
                // SAFETY: the same child, which did not go on SIGHUP.
                unsafe { libc::kill(pid, libc::SIGKILL) };
            }
            break;
        }
        let _ = master.write_all(&buf[..n as usize]);
    }
    let _ = thread.map(|t| t.join());
    let _ = std::fs::remove_file(&status);
    exit.load(Ordering::SeqCst)
}

/// The snapshot a reader parses: the root record's state, kind and message, when that state began,
/// when this was written, and the live children. One writer, one reader, one shape.
pub fn snapshot_json(records: &Records, since_ms: u64, at_ms: u64) -> String {
    let root = records.root();
    let mut v = serde_json::Map::new();
    // The proxy itself: a snapshot whose writer is gone is a crash's leftover, not a live seat.
    v.insert("pid".into(), serde_json::json!(std::process::id()));
    v.insert(
        "state".into(),
        serde_json::json!(root.as_ref().map(|r| r.state.word()).unwrap_or("clear")),
    );
    if let Some(kind) = root.as_ref().and_then(|r| r.kind) {
        v.insert("kind".into(), serde_json::json!(kind.word()));
    }
    if let Some(msg) = root.as_ref().and_then(|r| r.msg.clone()) {
        v.insert("msg".into(), serde_json::json!(msg));
    }
    if let Some(app) = root.as_ref().and_then(|r| r.app.clone()) {
        v.insert("app".into(), serde_json::json!(app));
    }
    v.insert("since_ms".into(), serde_json::json!(since_ms));
    v.insert("at_ms".into(), serde_json::json!(at_ms));
    let children: Vec<serde_json::Value> = records
        .children()
        .iter()
        .map(|c| {
            serde_json::json!({
                "id": c.id,
                "state": c.state.word(),
                "title": c.title,
                "msg": c.msg,
            })
        })
        .collect();
    v.insert("children".into(), serde_json::json!(children));
    serde_json::Value::Object(v).to_string()
}

/// Rewrite the file whole through a temporary: a reader sees one snapshot or the one before it.
fn publish(path: &Path, json: &str) {
    let tmp = path.with_extension("json.tmp");
    if std::fs::write(&tmp, json).is_ok() {
        let _ = std::fs::rename(&tmp, path);
    }
}

/// Every byte to `fd`, a partial write and an `EINTR` retried: a pty takes what it takes.
fn write_all(fd: RawFd, mut bytes: &[u8]) {
    while !bytes.is_empty() {
        // SAFETY: a write from a live slice of its own length.
        let n = unsafe { libc::write(fd, bytes.as_ptr().cast(), bytes.len()) };
        match n {
            n if n > 0 => bytes = &bytes[n as usize..],
            -1 if std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted => {}
            _ => return,
        }
    }
}

fn winsize(fd: RawFd) -> Option<(usize, usize)> {
    // SAFETY: a winsize the kernel fills for this descriptor.
    let mut ws: libc::winsize = unsafe { std::mem::zeroed() };
    if unsafe { libc::ioctl(fd, libc::TIOCGWINSZ, &mut ws) } != 0 {
        return None;
    }
    (ws.ws_col > 0 && ws.ws_row > 0).then(|| (usize::from(ws.ws_col), usize::from(ws.ws_row)))
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// The outer terminal in raw mode while the program has it: the line discipline eats neither the
/// escapes the program writes nor the reply written into it. Restored on drop.
struct Raw {
    fd: RawFd,
    saved: Option<libc::termios>,
}

impl Raw {
    fn arm(fd: RawFd) -> Raw {
        // SAFETY: a termios the kernel fills, and a copy of it kept.
        let mut t: libc::termios = unsafe { std::mem::zeroed() };
        if unsafe { libc::tcgetattr(fd, &mut t) } != 0 {
            return Raw { fd, saved: None };
        }
        let saved = t;
        // SAFETY: `t` is a termios the kernel just filled.
        unsafe {
            libc::cfmakeraw(&mut t);
            libc::tcsetattr(fd, libc::TCSANOW, &t);
        }
        Raw {
            fd,
            saved: Some(saved),
        }
    }
}

impl Drop for Raw {
    fn drop(&mut self) {
        if let Some(t) = self.saved {
            // SAFETY: the termios this process read before it changed it.
            unsafe { libc::tcsetattr(self.fd, libc::TCSANOW, &t) };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::fd::AsRawFd;
    use std::time::Duration;

    /// The proxy is the program's terminal: it answers the probe itself, so a reply arrives before
    /// the DA1 answer the real terminal (tmux) sends behind it, and the program speaks. What it
    /// reports lands in the file the program's children find in `LETIBOT_PROGRAM_STATUS`.
    #[test]
    fn the_proxy_answers_the_probe_before_the_da1_answer_and_publishes_the_record() {
        let dir = std::env::temp_dir().join(format!("letibot-program-pty-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        // The program asks the probe and DA1 in two writes, reads one reply off its tty, says it
        // back, then reports a blocked record - what `claude` does at a permission prompt.
        let speaks = format!(
            "stty raw -echo; printf '\\033]7501;?\\007'; printf '\\033[c'; \
             dd bs=4096 count=1 < /dev/tty > {d}/reply.bin 2>/dev/null; \
             printf 'REPLY:'; cat {d}/reply.bin; printf ':END'; \
             printf '\\033]7501;state=blocked:kind=permission:msg=aGVsbG8=\\007'; \
             sleep 1",
            d = dir.display()
        );
        let outer = Pty::open().expect("an outer pty");
        let input = outer.slave_fd();
        let output = outer.slave_fd();
        let mut terminal = outer.input().expect("the outer master");
        let command = vec!["sh".to_string(), "-c".to_string(), speaks];
        let running = std::thread::spawn({
            let dir = dir.clone();
            move || run_on(&command, &dir, input, output)
        });
        // The outer terminal: it reads what the proxy forwards, and answers DA1 the way tmux does
        // the moment it sees the query - after the reply the proxy wrote itself.
        let want = program_status::query_reply();
        let mut seen = Vec::new();
        let deadline = std::time::Instant::now() + Duration::from_secs(20);
        let mut buf = [0u8; 1024];
        while std::time::Instant::now() < deadline {
            let mut pfd = libc::pollfd {
                fd: terminal.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            };
            // SAFETY: one initialised pollfd and a timeout in milliseconds.
            if unsafe { libc::poll(&mut pfd, 1, 50) } <= 0 {
                continue;
            }
            let n = terminal.read(&mut buf).unwrap_or(0);
            if n == 0 {
                break;
            }
            seen.extend_from_slice(&buf[..n]);
            if seen.windows(9).any(|w| w == b"\x1b]7501;?")
                && !seen.windows(3).any(|w| w == b"\x1b[c")
            {
                let _ = terminal.write_all(b"\x1b[?1;2;4c");
            }
            if seen.windows(6).any(|w| w == b"REPLY:") && seen.windows(4).any(|w| w == b":END") {
                break;
            }
        }
        // The program read exactly the reply's bytes: the proxy's answer, not the DA1 bytes.
        assert!(
            seen.windows(6 + want.len())
                .any(|w| w.starts_with(b"REPLY:") && w[6..].iter().eq(want.iter())),
            "the program must read the protocol reply first, saw {:?}",
            String::from_utf8_lossy(&seen)
        );
        // The published snapshot, read the way the bridge reads it.
        let mut snapshot = None;
        while std::time::Instant::now() < deadline {
            let file = std::fs::read_dir(&dir).ok().and_then(|d| {
                d.flatten()
                    .map(|e| e.path())
                    .find(|p| p.extension().is_some_and(|e| e == "json"))
            });
            if let Some(text) = file.and_then(|f| std::fs::read_to_string(f).ok())
                && let Ok(v) = serde_json::from_str::<serde_json::Value>(&text)
                && v["state"] == "blocked"
            {
                snapshot = Some(v);
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        let snapshot = snapshot.expect("the blocked record, published");
        assert_eq!(snapshot["kind"], "permission");
        assert_eq!(snapshot["msg"], "hello");
        assert_eq!(snapshot["children"], serde_json::json!([]));
        // The program exits, and the proxy with it, leaving no status file behind.
        drop(terminal);
        let _ = running.join();
        let _ = std::fs::remove_dir_all(&dir);
    }
}
