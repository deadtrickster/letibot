//! `GET /v1/term`: a terminal over one websocket - the operator's byobu, or the TUI on one session.
//!
//! Off unless head-api runs with `--term`, and owner tokens only. The command is fixed here; the
//! query only picks which of the two and names the session, so a client never chooses argv.
//!
//! Framing is flowy's (`internal/flowy/agent_ws.go`): every websocket message is binary, its first
//! byte names the stream and the rest is that stream's raw bytes.
//!
//! * `0x01` output, server to client, at most [`OUT_CHUNK`] bytes of what the pty wrote.
//! * `0x02` input, client to server, written to the pty as is.
//! * `0x03` control JSON, both ways: the server's `hello` first, the client's `resize`, the
//!   server's `mark` for every OSC 133 prompt mark in the output (`marks` in the hello), and
//!   the server's `exited` (with `why`, never omitted) before its close frame.
//!
//! A client message over [`MAX_MESSAGE`] bytes (tag included) is closed with 1009, so a paste is
//! sent in pieces.
//!
//! The control types a server may send grow; a client ignores the ones it does not know.

use std::collections::VecDeque;
use std::fs::File;
use std::io::{BufReader, Read, Write};
use std::net::{Shutdown, TcpStream};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use serde_json::{Value, json};
use sha1::{Digest, Sha1};

use crate::browser::http::Request;
use letibot_tools::exec::marks;

pub const PATH_TERM: &str = "/v1/term";

/// The semantic-mark scheme whose positions this server reports: FinalTerm's OSC 133. Named in
/// the `hello` so a client knows what the `mark` messages mean without being told out of band.
pub const MARK_SCHEME: &str = "133";

pub const STREAM_OUT: u8 = 0x01;
pub const STREAM_IN: u8 = 0x02;
pub const STREAM_CONTROL: u8 = 0x03;

/// The largest client message, tag included. Bounded because input goes straight to a pty.
pub const MAX_MESSAGE: usize = 64 * 1024;
/// The largest output chunk one frame carries.
pub const OUT_CHUNK: usize = 32 * 1024;
/// Output frames queued for one socket before the reader is judged too slow and dropped: one
/// stalled browser must not hold the pty still.
pub const OUT_QUEUE: usize = 256;
/// Between SIGHUP and SIGKILL when the socket goes first.
const HANGUP_GRACE: Duration = Duration::from_secs(2);
/// How long the writer waits for the client's close reply before it drops the connection.
const CLOSE_GRACE: Duration = Duration::from_secs(2);

const WS_GUID: &str = "258EAFA5-E914-47DA-95CA-C5AB0DC85B11";

const OP_CONT: u8 = 0x0;
const OP_TEXT: u8 = 0x1;
const OP_BINARY: u8 = 0x2;
const OP_CLOSE: u8 = 0x8;
const OP_PING: u8 = 0x9;
const OP_PONG: u8 = 0xA;

pub const CLOSE_NORMAL: u16 = 1000;
pub const CLOSE_PROTOCOL: u16 = 1002;
pub const CLOSE_POLICY: u16 = 1008;
pub const CLOSE_TOO_BIG: u16 = 1009;

/// What the terminal runs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Target {
    /// `byobu new-session -A -s NAME`: attach the named session, or make it.
    Byobu { name: String },
    /// `letibot --session ID`: the TUI head on one session.
    Tui { session: String },
}

impl Target {
    fn word(&self) -> &'static str {
        match self {
            Target::Byobu { .. } => "byobu",
            Target::Tui { .. } => "tui",
        }
    }

    fn what(&self) -> String {
        match self {
            Target::Byobu { name } => format!("name={name}"),
            Target::Tui { session } => format!("session={session}"),
        }
    }
}

/// A request that may be upgraded: its websocket key, what to run, and the first size.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Prepared {
    pub key: String,
    pub target: Target,
    pub rows: u16,
    pub cols: u16,
}

/// Why a request was not upgraded: the status, the api error code and the sentence.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refusal {
    pub status: u16,
    pub code: &'static str,
    pub message: String,
}

fn refusal(status: u16, code: &'static str, message: impl Into<String>) -> Refusal {
    Refusal {
        status,
        code,
        message: message.into(),
    }
}

/// Check the upgrade headers, then the query. Nothing is written to the stream here.
pub fn prepare(req: &Request) -> Result<Prepared, Refusal> {
    let upgrade = req
        .header("upgrade")
        .is_some_and(|v| v.eq_ignore_ascii_case("websocket"));
    let connection = req.header("connection").is_some_and(|v| {
        v.split(',')
            .any(|t| t.trim().eq_ignore_ascii_case("upgrade"))
    });
    let version = req.header("sec-websocket-version") == Some("13");
    let key = req.header("sec-websocket-key").unwrap_or("").trim();
    if !upgrade || !connection || !version || key.is_empty() {
        return Err(refusal(
            400,
            "not_websocket",
            "this route is a websocket: send `Upgrade: websocket`, `Connection: Upgrade`, \
             `Sec-WebSocket-Version: 13` and a `Sec-WebSocket-Key`",
        ));
    }
    let query = req.path.split_once('?').map(|(_, q)| q).unwrap_or("");
    let (target, rows, cols) = parse_query(query).map_err(|m| refusal(400, "invalid_query", m))?;
    Ok(Prepared {
        key: key.to_string(),
        target,
        rows,
        cols,
    })
}

fn valid_word(s: &str, extra: &[char]) -> bool {
    (1..=64).contains(&s.len())
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-' || extra.contains(&c))
}

fn clamp_dim(raw: Option<&str>, name: &str, max: u16, default: u16) -> Result<u16, String> {
    match raw {
        None => Ok(default),
        Some(v) => v
            .parse::<u32>()
            .map(|n| n.clamp(1, u32::from(max)) as u16)
            .map_err(|_| format!("`{name}` is a number, not `{v}`")),
    }
}

/// `target=byobu[&name=N]` or `target=tui&session=ID`, plus optional `rows` and `cols`.
pub fn parse_query(query: &str) -> Result<(Target, u16, u16), String> {
    let get = |want: &str| -> Option<String> {
        query.split('&').find_map(|pair| {
            let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
            (k == want).then(|| v.to_string())
        })
    };
    let target = match get("target").as_deref() {
        Some("byobu") => {
            let name = get("name").unwrap_or_else(|| "letichat".to_string());
            if !valid_word(&name, &[]) {
                return Err(format!(
                    "`name` is 1-64 of letters, digits, `_` and `-`, not `{name}`"
                ));
            }
            Target::Byobu { name }
        }
        Some("tui") => {
            let session = get("session").unwrap_or_default();
            if !valid_word(&session, &['.']) {
                return Err(format!(
                    "`target=tui` needs `session`: 1-64 of letters, digits, `_`, `-` and `.`, \
                     not `{session}`"
                ));
            }
            Target::Tui { session }
        }
        Some(other) => return Err(format!("`target` is `byobu` or `tui`, not `{other}`")),
        None => return Err("`target` is required: `byobu` or `tui`".into()),
    };
    let rows = clamp_dim(get("rows").as_deref(), "rows", 500, 24)?;
    let cols = clamp_dim(get("cols").as_deref(), "cols", 1000, 80)?;
    Ok((target, rows, cols))
}

/// `Sec-WebSocket-Accept` for a client key (RFC 6455 section 4.2.2).
pub fn accept_key(key: &str) -> String {
    let mut h = Sha1::new();
    h.update(key.trim().as_bytes());
    h.update(WS_GUID.as_bytes());
    base64(&h.finalize())
}

fn base64(bytes: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b = [
            chunk[0],
            *chunk.get(1).unwrap_or(&0),
            *chunk.get(2).unwrap_or(&0),
        ];
        let n = (u32::from(b[0]) << 16) | (u32::from(b[1]) << 8) | u32::from(b[2]);
        for i in 0..4 {
            if i <= chunk.len() {
                out.push(T[((n >> (18 - 6 * i)) & 63) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

fn which(name: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .map(|d| d.join(name))
        .find(|p| p.is_file())
}

fn home() -> PathBuf {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .unwrap_or_else(|| PathBuf::from("/"))
}

/// The fixed argv for a target. An error names what is missing on this box.
pub fn command_for(target: &Target) -> Result<Command, String> {
    match target {
        Target::Byobu { name } => {
            let bin = which("byobu")
                .or_else(|| which("tmux"))
                .ok_or("neither byobu nor tmux is on this box's PATH")?;
            let mut c = Command::new(bin);
            c.args(["new-session", "-A", "-s", name]);
            Ok(c)
        }
        Target::Tui { session } => {
            let local = home().join(".local/bin/letibot");
            let bin = which("letibot")
                .or_else(|| local.is_file().then_some(local))
                .ok_or("`letibot` is not on this box's PATH or in ~/.local/bin")?;
            let mut c = Command::new(bin);
            c.args(["--session", session]);
            Ok(c)
        }
    }
}

// ---- frames ----

/// One websocket frame as read off the wire, unmasked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Frame {
    pub fin: bool,
    pub opcode: u8,
    pub payload: Vec<u8>,
}

#[derive(Debug)]
pub enum FrameError {
    Io(std::io::Error),
    /// Broke the protocol; closed with 1002 and the sentence.
    Protocol(&'static str),
    /// Over [`MAX_MESSAGE`]; closed with 1009.
    TooBig,
}

impl From<std::io::Error> for FrameError {
    fn from(e: std::io::Error) -> Self {
        FrameError::Io(e)
    }
}

/// Read one client frame. Client frames must be masked (RFC 6455 section 5.1).
pub fn read_frame(r: &mut impl Read, max: usize) -> Result<Frame, FrameError> {
    let mut h = [0u8; 2];
    r.read_exact(&mut h)?;
    if h[0] & 0x70 != 0 {
        return Err(FrameError::Protocol("reserved bits set"));
    }
    let fin = h[0] & 0x80 != 0;
    let opcode = h[0] & 0x0F;
    if h[1] & 0x80 == 0 {
        return Err(FrameError::Protocol("client frames must be masked"));
    }
    let len = match h[1] & 0x7F {
        126 => {
            let mut b = [0u8; 2];
            r.read_exact(&mut b)?;
            u64::from(u16::from_be_bytes(b))
        }
        127 => {
            let mut b = [0u8; 8];
            r.read_exact(&mut b)?;
            u64::from_be_bytes(b)
        }
        n => u64::from(n),
    };
    if opcode >= 0x8 && (!fin || len > 125) {
        return Err(FrameError::Protocol(
            "a control frame is short and unfragmented",
        ));
    }
    if len > max as u64 {
        return Err(FrameError::TooBig);
    }
    let mut mask = [0u8; 4];
    r.read_exact(&mut mask)?;
    let mut payload = vec![0u8; len as usize];
    r.read_exact(&mut payload)?;
    for (i, b) in payload.iter_mut().enumerate() {
        *b ^= mask[i % 4];
    }
    Ok(Frame {
        fin,
        opcode,
        payload,
    })
}

/// One unmasked, unfragmented server frame.
pub fn encode_frame(opcode: u8, payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(payload.len() + 10);
    out.push(0x80 | opcode);
    match payload.len() {
        n if n < 126 => out.push(n as u8),
        n if n <= 0xFFFF => {
            out.push(126);
            out.extend_from_slice(&(n as u16).to_be_bytes());
        }
        n => {
            out.push(127);
            out.extend_from_slice(&(n as u64).to_be_bytes());
        }
    }
    out.extend_from_slice(payload);
    out
}

fn close_frame(code: u16, reason: &str) -> Vec<u8> {
    let mut p = code.to_be_bytes().to_vec();
    p.extend_from_slice(&reason.as_bytes()[..reason.len().min(120)]);
    encode_frame(OP_CLOSE, &p)
}

fn tagged(tag: u8, bytes: &[u8]) -> Vec<u8> {
    let mut p = Vec::with_capacity(bytes.len() + 1);
    p.push(tag);
    p.extend_from_slice(bytes);
    encode_frame(OP_BINARY, &p)
}

fn control(v: &Value) -> Vec<u8> {
    tagged(STREAM_CONTROL, v.to_string().as_bytes())
}

/// The `mark` message for one mark: which of the four, where its introducer sits in the output
/// stream, and the exit code when a `D` carried one. The mark itself stays in the bytes
/// untouched — the message is for a client that wants to jump to it, not for its terminal.
fn mark_frame(m: &marks::Located) -> Vec<u8> {
    let mut v = json!({ "type": "mark", "mark": m.mark.code(), "at": m.at });
    if let Some(code) = m.exit {
        v["exit"] = json!(code);
    }
    control(&v)
}

/// One read of the pty: the bytes go out exactly as they were read, and after them one message
/// per mark this read completed. One queue for both, so a mark never arrives ahead of the bytes
/// that carry it and a client can hold a jump until the stream reaches it.
fn queue_output(outbox: &Outbox, scanner: &mut marks::Scanner, bytes: &[u8]) -> bool {
    let found = scanner.push(bytes);
    if !outbox.output(tagged(STREAM_OUT, bytes)) {
        return false;
    }
    found.iter().all(|m| outbox.output(mark_frame(m)))
}

/// The `hello`: what the terminal runs, the first size, and what this socket publishes. A
/// client that does not read `marks` ignores the `mark` messages it does not know.
fn hello_for(p: &Prepared, host: &str) -> Value {
    let mut hello = json!({
        "type": "hello",
        "target": p.target.word(),
        "host": host,
        "rows": p.rows,
        "cols": p.cols,
        "marks": MARK_SCHEME,
    });
    match &p.target {
        Target::Byobu { name } => hello["name"] = json!(name),
        Target::Tui { session } => hello["session"] = json!(session),
    }
    hello
}

/// What the reader hands on after reassembling fragments.
#[derive(Debug, PartialEq, Eq)]
pub enum Message {
    Data(Vec<u8>),
    Ping(Vec<u8>),
    Close(u16),
    Pong,
}

/// Reassembles fragmented data messages; control frames pass between fragments.
#[derive(Default)]
pub struct Assembler {
    partial: Option<Vec<u8>>,
}

impl Assembler {
    pub fn next(&mut self, r: &mut impl Read) -> Result<Message, FrameError> {
        loop {
            let room = MAX_MESSAGE - self.partial.as_ref().map_or(0, Vec::len);
            let f = read_frame(r, room.max(125))?;
            match f.opcode {
                OP_PING => return Ok(Message::Ping(f.payload)),
                OP_PONG => return Ok(Message::Pong),
                OP_CLOSE => {
                    let code = match f.payload.as_slice() {
                        [a, b, ..] => u16::from_be_bytes([*a, *b]),
                        _ => CLOSE_NORMAL,
                    };
                    return Ok(Message::Close(code));
                }
                OP_TEXT | OP_BINARY => {
                    if self.partial.is_some() {
                        return Err(FrameError::Protocol(
                            "a new message inside a fragmented one",
                        ));
                    }
                    if f.payload.len() > MAX_MESSAGE {
                        return Err(FrameError::TooBig);
                    }
                    if f.fin {
                        return Ok(Message::Data(f.payload));
                    }
                    self.partial = Some(f.payload);
                }
                OP_CONT => {
                    let Some(mut buf) = self.partial.take() else {
                        return Err(FrameError::Protocol(
                            "a continuation with nothing to continue",
                        ));
                    };
                    if buf.len() + f.payload.len() > MAX_MESSAGE {
                        return Err(FrameError::TooBig);
                    }
                    buf.extend_from_slice(&f.payload);
                    if f.fin {
                        return Ok(Message::Data(buf));
                    }
                    self.partial = Some(buf);
                }
                _ => return Err(FrameError::Protocol("unknown opcode")),
            }
        }
    }
}

// ---- the send path ----

#[derive(Default)]
struct Queues {
    high: VecDeque<Vec<u8>>,
    low: VecDeque<Vec<u8>>,
    /// A close frame is queued: nothing more is accepted.
    closing: bool,
    reader_done: bool,
}

/// One send path, two queues: control drains before output.
#[derive(Default)]
struct Outbox {
    q: Mutex<Queues>,
    cv: Condvar,
}

impl Outbox {
    fn lock(&self) -> std::sync::MutexGuard<'_, Queues> {
        self.q.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn control(&self, frame: Vec<u8>) {
        let mut q = self.lock();
        if !q.closing {
            q.high.push_back(frame);
            self.cv.notify_all();
        }
    }

    /// False when the reader has fallen behind and the socket is being closed for it.
    fn output(&self, frame: Vec<u8>) -> bool {
        let mut q = self.lock();
        if q.closing {
            return false;
        }
        if q.low.len() >= OUT_QUEUE {
            drop(q);
            self.close_now(CLOSE_POLICY, Some("the reader fell behind"));
            return false;
        }
        q.low.push_back(frame);
        self.cv.notify_all();
        true
    }

    /// The process ended: its last output goes first, then `exited` and the close.
    fn close_after_output(&self, why: &str) {
        let mut q = self.lock();
        if q.closing {
            return;
        }
        q.low
            .push_back(control(&json!({ "type": "exited", "why": why })));
        q.low.push_back(close_frame(CLOSE_NORMAL, ""));
        q.closing = true;
        self.cv.notify_all();
    }

    /// Close ahead of queued output, which is dropped.
    fn close_now(&self, code: u16, exited: Option<&str>) {
        let mut q = self.lock();
        if q.closing {
            return;
        }
        q.low.clear();
        if let Some(why) = exited {
            q.high
                .push_back(control(&json!({ "type": "exited", "why": why })));
        }
        q.high.push_back(close_frame(code, exited.unwrap_or("")));
        q.closing = true;
        self.cv.notify_all();
    }

    fn reader_done(&self) {
        let mut q = self.lock();
        q.reader_done = true;
        q.closing = true;
        self.cv.notify_all();
    }

    /// The next frame to write; `None` once a close was written or the reader is gone.
    fn next(&self) -> Option<Vec<u8>> {
        let mut q = self.lock();
        loop {
            if let Some(f) = q.high.pop_front().or_else(|| q.low.pop_front()) {
                return Some(f);
            }
            if q.closing {
                return None;
            }
            q = self.cv.wait(q).unwrap_or_else(|e| e.into_inner());
        }
    }

    fn wait_reader(&self, patience: Duration) {
        let q = self.lock();
        let _ = self.cv.wait_timeout_while(q, patience, |q| !q.reader_done);
    }
}

fn writer_loop(mut out: TcpStream, outbox: Arc<Outbox>) {
    while let Some(frame) = outbox.next() {
        if out.write_all(&frame).is_err() {
            break;
        }
    }
    let _ = out.flush();
    outbox.wait_reader(CLOSE_GRACE);
    let _ = out.shutdown(Shutdown::Both);
}

// ---- the pty ----

struct Pty {
    master: File,
    slave: OwnedFd,
}

fn winsize(rows: u16, cols: u16) -> libc::winsize {
    libc::winsize {
        ws_row: rows,
        ws_col: cols,
        ws_xpixel: 0,
        ws_ypixel: 0,
    }
}

fn open_pty(rows: u16, cols: u16) -> std::io::Result<Pty> {
    let mut master: libc::c_int = -1;
    let mut slave: libc::c_int = -1;
    let mut ws = winsize(rows, cols);
    // SAFETY: both out-pointers are valid locals; name and termios are null, which openpty allows.
    let rc = unsafe {
        libc::openpty(
            &mut master,
            &mut slave,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            &raw mut ws,
        )
    };
    if rc != 0 {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: openpty succeeded, so both are fresh descriptors this function now owns.
    let (master, slave) = unsafe { (OwnedFd::from_raw_fd(master), OwnedFd::from_raw_fd(slave)) };
    // The child must not inherit the master, or it would hold its own terminal open.
    // SAFETY: fcntl on a descriptor we own.
    unsafe { libc::fcntl(master.as_raw_fd(), libc::F_SETFD, libc::FD_CLOEXEC) };
    Ok(Pty {
        master: File::from(master),
        slave,
    })
}

fn resize(master: &File, rows: u16, cols: u16) {
    let ws = winsize(rows, cols);
    // SAFETY: TIOCSWINSZ reads one winsize from a valid pointer.
    unsafe {
        libc::ioctl(
            master.as_raw_fd(),
            libc::TIOCSWINSZ as _,
            &ws as *const libc::winsize,
        )
    };
}

fn spawn_on(mut cmd: Command, slave: &OwnedFd) -> std::io::Result<std::process::Child> {
    let io = |fd: &OwnedFd| fd.try_clone().map(Stdio::from);
    cmd.stdin(io(slave)?)
        .stdout(io(slave)?)
        .stderr(io(slave)?)
        .env("TERM", "xterm-256color")
        .current_dir(home());
    // SAFETY: only async-signal-safe calls between fork and exec. setsid makes the child its own
    // group leader so a hangup reaches everything it started; TIOCSCTTY makes stdin its terminal.
    unsafe {
        cmd.pre_exec(|| {
            if libc::setsid() < 0 {
                return Err(std::io::Error::last_os_error());
            }
            if libc::ioctl(0, libc::TIOCSCTTY as _, 0) < 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    // Dropping `cmd` closes the parent's slave copies, so the master reads EOF when the child is gone.
    cmd.spawn()
}

fn exit_words(status: std::io::Result<std::process::ExitStatus>) -> String {
    use std::os::unix::process::ExitStatusExt;
    match status {
        Ok(s) => match (s.code(), s.signal()) {
            (Some(c), _) => format!("exited with status {c}"),
            (None, Some(sig)) => format!("killed by signal {sig}"),
            _ => "exited".to_string(),
        },
        Err(e) => format!("could not be waited for: {e}"),
    }
}

/// SIGHUP to the child's group, SIGKILL after the grace unless it was reaped.
fn hang_up(pid: i32, reaped: Arc<(Mutex<bool>, Condvar)>) {
    let signal = |sig| {
        let g = reaped.0.lock().unwrap_or_else(|e| e.into_inner());
        if !*g {
            // SAFETY: a negative pid addresses the group setsid made; nothing is dereferenced.
            unsafe { libc::kill(-pid, sig) };
        }
    };
    signal(libc::SIGHUP);
    let _ = std::thread::Builder::new()
        .name("head-api-term-kill".into())
        .spawn(move || {
            let g = reaped.0.lock().unwrap_or_else(|e| e.into_inner());
            let (g, _) = reaped
                .1
                .wait_timeout_while(g, HANGUP_GRACE, |done| !*done)
                .unwrap_or_else(|e| e.into_inner());
            if !*g {
                // SAFETY: as above.
                unsafe { libc::kill(-pid, libc::SIGKILL) };
            }
        });
}

/// Answer the upgrade and run the terminal until either side ends. `label` and `host` are for the
/// audit line and the hello.
pub fn serve(stream: TcpStream, p: Prepared, label: &str, host: &str, cmd: Command) {
    let what = format!(
        "label={label} target={} {}",
        p.target.word(),
        p.target.what()
    );
    let Ok(mut out) = stream.try_clone() else {
        return;
    };
    let pty = match open_pty(p.rows, p.cols) {
        Ok(pty) => pty,
        Err(e) => {
            return super::api_error(
                &mut out,
                500,
                "term_unavailable",
                &format!("no pty on this box: {e}"),
            );
        }
    };
    let child = match spawn_on(cmd, &pty.slave) {
        Ok(c) => c,
        Err(e) => {
            return super::api_error(
                &mut out,
                500,
                "term_unavailable",
                &format!("the command did not start: {e}"),
            );
        }
    };
    drop(pty.slave);
    let pid = child.id() as i32;
    let head = format!(
        "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n\
         Sec-WebSocket-Accept: {}\r\n\r\n",
        accept_key(&p.key)
    );
    let reaped = Arc::new((Mutex::new(false), Condvar::new()));
    if out.write_all(head.as_bytes()).is_err() {
        hang_up(pid, reaped);
        return;
    }
    eprintln!("letibot-mcp head-api: term open {what}");
    let outbox = Arc::new(Outbox::default());
    let hello = hello_for(&p, host);
    outbox.control(control(&hello));

    let writer = {
        let outbox = outbox.clone();
        std::thread::Builder::new()
            .name("head-api-term-write".into())
            .spawn(move || writer_loop(out, outbox))
    };
    let master = Arc::new(pty.master);
    let ended = Arc::new(AtomicBool::new(false));
    let pump = {
        let (outbox, master, reaped, ended) = (
            outbox.clone(),
            master.clone(),
            reaped.clone(),
            ended.clone(),
        );
        let mut child = child;
        std::thread::Builder::new()
            .name("head-api-term-pty".into())
            .spawn(move || {
                let mut buf = vec![0u8; OUT_CHUNK];
                let mut scanner = marks::Scanner::new();
                let mut fell_behind = false;
                loop {
                    match (&*master).read(&mut buf) {
                        Ok(0) => break,
                        Ok(n) => {
                            if !queue_output(&outbox, &mut scanner, &buf[..n]) {
                                fell_behind = true;
                                break;
                            }
                        }
                        Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                        // EIO is Linux's word for "every slave descriptor is closed".
                        Err(_) => break,
                    }
                }
                if fell_behind {
                    hang_up(pid, reaped.clone());
                }
                let why = exit_words(child.wait());
                {
                    let mut g = reaped.0.lock().unwrap_or_else(|e| e.into_inner());
                    *g = true;
                    reaped.1.notify_all();
                }
                ended.store(true, Ordering::SeqCst);
                outbox.close_after_output(&why);
                why
            })
    };

    let reader_why = read_loop(&stream, &outbox, &master);
    outbox.reader_done();
    let exited_first = ended.load(Ordering::SeqCst);
    if !exited_first {
        hang_up(pid, reaped);
    }
    let exit_why = pump.ok().and_then(|h| h.join().ok()).unwrap_or_default();
    let why_closed = if exited_first || reader_why.is_empty() {
        exit_why
    } else {
        reader_why
    };
    if let Ok(w) = writer {
        let _ = w.join();
    }
    eprintln!("letibot-mcp head-api: term close {what} why={why_closed}");
}

/// Read client messages until the socket ends. Returns why it ended, empty when the process did.
fn read_loop(stream: &TcpStream, outbox: &Outbox, master: &File) -> String {
    let mut r = BufReader::new(stream);
    let mut asm = Assembler::default();
    loop {
        match asm.next(&mut r) {
            Ok(Message::Data(d)) => match d.split_first() {
                Some((&STREAM_IN, bytes)) => {
                    if (&*master).write_all(bytes).is_err() {
                        return String::new();
                    }
                }
                Some((&STREAM_CONTROL, body)) => {
                    if let Ok(v) = serde_json::from_slice::<Value>(body)
                        && v.get("type").and_then(Value::as_str) == Some("resize")
                    {
                        let dim = |k: &str, max: u64| {
                            v.get(k)
                                .and_then(Value::as_u64)
                                .map(|n| n.clamp(1, max) as u16)
                        };
                        if let (Some(rows), Some(cols)) = (dim("rows", 500), dim("cols", 1000)) {
                            resize(master, rows, cols);
                        }
                    }
                }
                _ => {}
            },
            Ok(Message::Ping(p)) => outbox.control(encode_frame(OP_PONG, &p)),
            Ok(Message::Pong) => {}
            Ok(Message::Close(code)) => {
                outbox.close_now(code_to_echo(code), None);
                return "the client closed".into();
            }
            Err(FrameError::TooBig) => {
                outbox.close_now(CLOSE_TOO_BIG, None);
                return format!("a client message over {MAX_MESSAGE} bytes");
            }
            Err(FrameError::Protocol(m)) => {
                outbox.close_now(CLOSE_PROTOCOL, None);
                return format!("protocol: {m}");
            }
            Err(FrameError::Io(_)) => return "the connection dropped".into(),
        }
    }
}

/// The close code echoed back: the client's own, unless it is one a peer may not send.
fn code_to_echo(code: u16) -> u16 {
    match code {
        1000..=1003 | 1007..=1011 | 3000..=4999 => code,
        _ => CLOSE_NORMAL,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;

    fn masked(fin: bool, opcode: u8, payload: &[u8]) -> Vec<u8> {
        let mask = [0x11, 0x22, 0x33, 0x44];
        let mut out = vec![if fin { 0x80 } else { 0 } | opcode];
        match payload.len() {
            n if n < 126 => out.push(0x80 | n as u8),
            n if n <= 0xFFFF => {
                out.push(0x80 | 126);
                out.extend_from_slice(&(n as u16).to_be_bytes());
            }
            n => {
                out.push(0x80 | 127);
                out.extend_from_slice(&(n as u64).to_be_bytes());
            }
        }
        out.extend_from_slice(&mask);
        out.extend(payload.iter().enumerate().map(|(i, b)| b ^ mask[i % 4]));
        out
    }

    #[test]
    fn the_accept_key_is_the_rfc_example() {
        assert_eq!(
            accept_key("dGhlIHNhbXBsZSBub25jZQ=="),
            "s3pPLMBiTxaQ9kYGzzhZRbK+xOo="
        );
    }

    #[test]
    fn base64_pads() {
        assert_eq!(base64(b"f"), "Zg==");
        assert_eq!(base64(b"fo"), "Zm8=");
        assert_eq!(base64(b"foo"), "Zm9v");
    }

    #[test]
    fn a_masked_frame_reads_back_unmasked() {
        let bytes = masked(true, OP_BINARY, b"\x02hello");
        let f = read_frame(&mut bytes.as_slice(), MAX_MESSAGE).unwrap();
        assert_eq!(
            f,
            Frame {
                fin: true,
                opcode: OP_BINARY,
                payload: b"\x02hello".to_vec()
            }
        );
        let long = vec![7u8; 70_000];
        let bytes = masked(true, OP_BINARY, &long);
        let f = read_frame(&mut bytes.as_slice(), 100_000).unwrap();
        assert_eq!(f.payload, long);
    }

    #[test]
    fn an_unmasked_client_frame_is_a_protocol_error() {
        let bytes = encode_frame(OP_BINARY, b"x");
        assert!(matches!(
            read_frame(&mut bytes.as_slice(), MAX_MESSAGE),
            Err(FrameError::Protocol(_))
        ));
    }

    #[test]
    fn server_frames_pick_the_length_form() {
        assert_eq!(encode_frame(OP_BINARY, &[0; 125])[1], 125);
        assert_eq!(encode_frame(OP_BINARY, &[0; 126])[1], 126);
        assert_eq!(encode_frame(OP_BINARY, &[0; 70_000])[1], 127);
    }

    #[test]
    fn fragments_reassemble_around_a_ping() {
        let mut wire = masked(false, OP_BINARY, b"\x02ab");
        wire.extend(masked(true, OP_PING, b"p"));
        wire.extend(masked(false, OP_CONT, b"cd"));
        wire.extend(masked(true, OP_CONT, b"ef"));
        let mut r = wire.as_slice();
        let mut a = Assembler::default();
        assert_eq!(a.next(&mut r).unwrap(), Message::Ping(b"p".to_vec()));
        assert_eq!(
            a.next(&mut r).unwrap(),
            Message::Data(b"\x02abcdef".to_vec())
        );
    }

    #[test]
    fn an_oversize_message_is_refused_whole_or_in_pieces() {
        let big = vec![0u8; MAX_MESSAGE + 1];
        let wire = masked(true, OP_BINARY, &big);
        assert!(matches!(
            Assembler::default().next(&mut wire.as_slice()),
            Err(FrameError::TooBig)
        ));
        let half = vec![0u8; MAX_MESSAGE / 2 + 1];
        let mut wire = masked(false, OP_BINARY, &half);
        wire.extend(masked(true, OP_CONT, &half));
        assert!(matches!(
            Assembler::default().next(&mut wire.as_slice()),
            Err(FrameError::TooBig)
        ));
    }

    #[test]
    fn a_stray_continuation_is_a_protocol_error() {
        let wire = masked(true, OP_CONT, b"x");
        assert!(matches!(
            Assembler::default().next(&mut wire.as_slice()),
            Err(FrameError::Protocol(_))
        ));
    }

    #[test]
    fn the_query_names_one_of_two_targets() {
        assert_eq!(
            parse_query("target=byobu").unwrap(),
            (
                Target::Byobu {
                    name: "letichat".into()
                },
                24,
                80
            )
        );
        assert_eq!(
            parse_query("target=tui&session=s-123.x&rows=900&cols=0").unwrap(),
            (
                Target::Tui {
                    session: "s-123.x".into()
                },
                500,
                1
            )
        );
        assert!(parse_query("target=byobu&name=a;rm").is_err());
        assert!(parse_query("target=byobu&name=a.b").is_err());
        assert!(parse_query("target=tui").is_err());
        assert!(parse_query("target=sh").is_err());
        assert!(parse_query("").is_err());
        assert!(parse_query("target=byobu&rows=x").is_err());
        let long = "a".repeat(65);
        assert!(parse_query(&format!("target=byobu&name={long}")).is_err());
    }

    fn upgrade_request(path: &str, key: Option<&str>) -> Request {
        let mut headers = vec![
            ("upgrade".to_string(), "websocket".to_string()),
            ("connection".to_string(), "keep-alive, Upgrade".to_string()),
            ("sec-websocket-version".to_string(), "13".to_string()),
        ];
        if let Some(k) = key {
            headers.push(("sec-websocket-key".to_string(), k.to_string()));
        }
        Request {
            method: "GET".into(),
            path: path.into(),
            headers,
            body: Vec::new(),
        }
    }

    #[test]
    fn prepare_wants_an_upgrade_then_a_query() {
        let no_key = prepare(&upgrade_request("/v1/term?target=byobu", None)).unwrap_err();
        assert_eq!((no_key.status, no_key.code), (400, "not_websocket"));
        let bad = prepare(&upgrade_request("/v1/term?target=x", Some("k"))).unwrap_err();
        assert_eq!((bad.status, bad.code), (400, "invalid_query"));
        let ok = prepare(&upgrade_request("/v1/term?target=byobu&name=w", Some("k"))).unwrap();
        assert_eq!(ok.target, Target::Byobu { name: "w".into() });
    }

    /// Read server frames until the close, as (opcode, payload) pairs.
    fn server_frames(r: &mut impl Read) -> Vec<(u8, Vec<u8>)> {
        let mut out = Vec::new();
        loop {
            let mut h = [0u8; 2];
            if r.read_exact(&mut h).is_err() {
                return out;
            }
            let len = match h[1] & 0x7F {
                126 => {
                    let mut b = [0u8; 2];
                    r.read_exact(&mut b).unwrap();
                    u16::from_be_bytes(b) as usize
                }
                127 => {
                    let mut b = [0u8; 8];
                    r.read_exact(&mut b).unwrap();
                    u64::from_be_bytes(b) as usize
                }
                n => n as usize,
            };
            let mut p = vec![0u8; len];
            r.read_exact(&mut p).unwrap();
            let op = h[0] & 0x0F;
            out.push((op, p));
            if op == OP_CLOSE {
                return out;
            }
        }
    }

    fn open(cmd: Command) -> (TcpStream, std::thread::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            let (mut s, _) = listener.accept().unwrap();
            let req = crate::browser::http::read_request(&mut s, 1024).unwrap();
            let p = prepare(&req).unwrap();
            serve(s, p, "test", "box1", cmd);
        });
        let mut c = TcpStream::connect(addr).unwrap();
        c.set_read_timeout(Some(Duration::from_secs(20))).unwrap();
        write!(
            c,
            "GET /v1/term?target=byobu&name=t HTTP/1.1\r\nHost: x\r\nUpgrade: websocket\r\n\
             Connection: Upgrade\r\nSec-WebSocket-Version: 13\r\n\
             Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\r\n"
        )
        .unwrap();
        let mut head = Vec::new();
        let mut b = [0u8; 1];
        while !head.ends_with(b"\r\n\r\n") {
            c.read_exact(&mut b).unwrap();
            head.push(b[0]);
        }
        let head = String::from_utf8(head).unwrap();
        assert!(head.starts_with("HTTP/1.1 101"), "{head}");
        assert!(head.contains("s3pPLMBiTxaQ9kYGzzhZRbK+xOo="), "{head}");
        (c, server)
    }

    fn control_of(frames: &[(u8, Vec<u8>)]) -> Vec<Value> {
        frames
            .iter()
            .filter(|(op, p)| *op == OP_BINARY && p.first() == Some(&STREAM_CONTROL))
            .map(|(_, p)| serde_json::from_slice(&p[1..]).unwrap())
            .collect()
    }

    fn output_of(frames: &[(u8, Vec<u8>)]) -> String {
        frames
            .iter()
            .filter(|(op, p)| *op == OP_BINARY && p.first() == Some(&STREAM_OUT))
            .map(|(_, p)| String::from_utf8_lossy(&p[1..]).into_owned())
            .collect()
    }

    #[test]
    fn hello_then_output_then_exited_then_close() {
        let mut cmd = Command::new("sh");
        cmd.args(["-c", "echo hi; exit 3"]);
        let (mut c, server) = open(cmd);
        let frames = server_frames(&mut c);
        server.join().unwrap();
        let ctl = control_of(&frames);
        assert_eq!(ctl.first().unwrap()["type"], "hello");
        assert_eq!(ctl.first().unwrap()["name"], "t");
        assert_eq!(ctl.first().unwrap()["host"], "box1");
        let last = ctl.last().unwrap();
        assert_eq!(last["type"], "exited");
        assert_eq!(last["why"], "exited with status 3");
        assert!(output_of(&frames).contains("hi"));
        let hello_at = frames
            .iter()
            .position(|(_, p)| p.first() == Some(&STREAM_CONTROL))
            .unwrap();
        let out_at = frames
            .iter()
            .position(|(_, p)| p.first() == Some(&STREAM_OUT))
            .unwrap();
        assert!(hello_at < out_at);
        assert_eq!(frames.last().unwrap().0, OP_CLOSE);
    }

    #[test]
    fn input_reaches_the_pty_and_resize_is_seen() {
        let mut cmd = Command::new("sh");
        cmd.args(["-c", "read line; echo got-$line; stty size"]);
        let (mut c, server) = open(cmd);
        let resize = json!({"type":"resize","rows":33,"cols":101}).to_string();
        let mut msg = vec![STREAM_CONTROL];
        msg.extend_from_slice(resize.as_bytes());
        c.write_all(&masked(true, OP_BINARY, &msg)).unwrap();
        c.write_all(&masked(true, OP_BINARY, b"\x02ping\r"))
            .unwrap();
        let frames = server_frames(&mut c);
        server.join().unwrap();
        let out = output_of(&frames);
        assert!(out.contains("got-ping"), "{out}");
        assert!(out.contains("33 101"), "{out}");
    }

    #[test]
    fn a_client_close_hangs_up_the_process() {
        let (mut c, server) = open(Command::new("cat"));
        c.write_all(&masked(true, OP_CLOSE, &CLOSE_NORMAL.to_be_bytes()))
            .unwrap();
        let frames = server_frames(&mut c);
        server.join().unwrap();
        assert_eq!(frames.last().unwrap().0, OP_CLOSE);
        assert!(
            !control_of(&frames)
                .iter()
                .any(|v| v["type"] == "exited" && v["why"] == "the reader fell behind")
        );
    }

    #[test]
    fn an_oversize_client_message_closes_with_1009() {
        let (mut c, server) = open(Command::new("cat"));
        // The head alone: the length is refused before any payload is read.
        let mut head = vec![0x80 | OP_BINARY, 0x80 | 127];
        head.extend_from_slice(&((MAX_MESSAGE + 1) as u64).to_be_bytes());
        head.extend_from_slice(&[1, 2, 3, 4]);
        c.write_all(&head).unwrap();
        let frames = server_frames(&mut c);
        server.join().unwrap();
        let (op, p) = frames.last().unwrap();
        assert_eq!(*op, OP_CLOSE);
        assert_eq!(u16::from_be_bytes([p[0], p[1]]), CLOSE_TOO_BIG);
    }

    #[test]
    fn the_output_queue_is_bounded() {
        let o = Outbox::default();
        for _ in 0..OUT_QUEUE {
            assert!(o.output(vec![1]));
        }
        assert!(!o.output(vec![1]));
        let q = o.lock();
        assert!(q.closing && q.low.is_empty());
        let exited: Value = serde_json::from_slice(&q.high[0][3..]).unwrap();
        assert_eq!(exited["why"], "the reader fell behind");
    }

    /// The `hello` names the mark scheme it publishes, for both targets, and keeps what it said
    /// before: a client that read the old hello reads this one.
    #[test]
    fn the_hello_names_the_mark_scheme_it_publishes() {
        let byobu = hello_for(
            &Prepared {
                key: "k".into(),
                target: Target::Byobu {
                    name: "letichat".into(),
                },
                rows: 24,
                cols: 80,
            },
            "box1",
        );
        assert_eq!(byobu["marks"], MARK_SCHEME);
        assert_eq!(byobu["name"], "letichat");
        assert_eq!(byobu["host"], "box1");
        let tui = hello_for(
            &Prepared {
                key: "k".into(),
                target: Target::Tui {
                    session: "s-1.x".into(),
                },
                rows: 40,
                cols: 200,
            },
            "box1",
        );
        assert_eq!(tui["marks"], MARK_SCHEME);
        assert_eq!(tui["session"], "s-1.x");
    }

    /// The `mark` message: the mark's own letter, its byte offset, and an `exit` only when a
    /// `D` carried one — a `C` that claimed an exit code would be a second answer to a question
    /// nobody asked.
    #[test]
    fn a_mark_message_names_the_mark_its_place_and_an_ends_code() {
        let decode = |f: Vec<u8>| -> Value {
            assert_eq!(f[2], STREAM_CONTROL);
            serde_json::from_slice(&f[3..]).unwrap()
        };
        assert_eq!(
            decode(mark_frame(&marks::Located {
                mark: marks::Mark::Output,
                at: 41,
                exit: None,
            })),
            json!({ "type": "mark", "mark": "C", "at": 41 })
        );
        assert_eq!(
            decode(mark_frame(&marks::Located {
                mark: marks::Mark::End,
                at: 7,
                exit: Some(7),
            })),
            json!({ "type": "mark", "mark": "D", "at": 7, "exit": 7 })
        );
    }

    /// One read that completes two marks queues the bytes first and the two messages after them,
    /// on the OUTPUT queue. The control queue drains ahead of output, so a mark sent there
    /// could reach a client before the bytes it points into.
    #[test]
    fn a_reads_marks_are_queued_behind_its_bytes_and_not_ahead_of_them() {
        let o = Outbox::default();
        let mut s = marks::Scanner::new();
        assert!(queue_output(
            &o,
            &mut s,
            b"prompt \x1b]133;A\x07$ \x1b]133;B\x07"
        ));
        let got: Vec<Vec<u8>> = (0..3).map(|_| o.next().unwrap()).collect();
        assert_eq!(got[0][2], STREAM_OUT);
        assert_eq!(&got[0][3..], b"prompt \x1b]133;A\x07$ \x1b]133;B\x07");
        assert_eq!(got[1][2], STREAM_CONTROL);
        assert_eq!(got[2][2], STREAM_CONTROL);
        // The offsets count the whole output stream, not this read alone: `prompt ` is 7 bytes,
        // the `A` mark 8, `$ ` 2, so the `B` introducer sits at 17.
        assert_eq!(
            serde_json::from_slice::<Value>(&got[1][3..]).unwrap()["at"],
            7
        );
        assert_eq!(
            serde_json::from_slice::<Value>(&got[2][3..]).unwrap()["at"],
            17
        );
        // A read with no mark in it queues the bytes and nothing else.
        assert!(queue_output(&o, &mut s, b"plain output\n"));
        let next = o.next().unwrap();
        assert_eq!(next[2], STREAM_OUT);
    }

    /// The whole route, over a real pty and a real websocket: a program that writes the marks
    /// reaches the client as its own bytes, unchanged, with one `mark` message per mark, each at
    /// the place the received stream says it is.
    #[test]
    fn a_shells_marks_reach_the_client_after_the_bytes_that_carry_them() {
        let mut cmd = Command::new("sh");
        cmd.args([
            "-c",
            // The two prompt marks, a line, and an end that says `7`.
            "printf '%b' '\\033]133;A\\007lt$ \\033]133;B\\007one\\n\\033]133;D;7\\007'",
        ]);
        let (mut c, server) = open(cmd);
        let frames = server_frames(&mut c);
        server.join().unwrap();

        let ctl = control_of(&frames);
        assert_eq!(ctl.first().unwrap()["marks"], MARK_SCHEME);
        let marks: Vec<Value> = ctl
            .iter()
            .filter(|v| v["type"] == "mark")
            .cloned()
            .collect();
        let words: Vec<(&str, Option<i64>)> = marks
            .iter()
            .map(|v| {
                (
                    v["mark"].as_str().unwrap(),
                    v.get("exit").and_then(Value::as_i64),
                )
            })
            .collect();
        assert_eq!(
            words,
            vec![("A", None), ("B", None), ("D", Some(7))],
            "the marks the client was told about"
        );

        // The marks are the client's terminal's to act on: none of them was taken out.
        let stream = output_of(&frames);
        let bytes = stream.as_bytes();
        for m in &marks {
            let at = m["at"].as_u64().unwrap() as usize;
            assert_eq!(
                &bytes[at..at + 6],
                b"\x1b]133;",
                "the offset {at} is not a mark in the stream the client received"
            );
        }
        // And no mark is announced before the bytes that carry it have been sent. The opcode is
        // part of the read, not just the tag byte: a close frame's payload is a status code, and
        // 1000 starts with the same byte a control body is tagged with.
        let mut sent = 0usize;
        for (op, p) in &frames {
            if *op != OP_BINARY {
                continue;
            }
            match p.first() {
                Some(&STREAM_OUT) => sent += p.len() - 1,
                Some(&STREAM_CONTROL) => {
                    let v: Value = serde_json::from_slice(&p[1..]).unwrap();
                    if v["type"] == "mark" {
                        assert!(
                            (v["at"].as_u64().unwrap() as usize) < sent,
                            "a mark was announced before its bytes: {v}"
                        );
                    }
                }
                _ => {}
            }
        }
    }
}
