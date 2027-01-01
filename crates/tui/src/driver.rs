//! The loop: frames in, screen out, ack after the screen is out.
//!
//! ```text
//!   1. drain every frame that has arrived, classifying each
//!   2. draw
//!   3. ack `batch.last_seq()` with (rendered, filtered)
//! ```
//!
//! Step 3 always follows step 2, so a crash costs a duplicate, never a silence. The seq acked is the last read, not the last
//! drawn: a head at `Terse` renders almost nothing and must still advance.
//!
//! A daemon goes away for ordinary reasons (restart, `--stop`), so [`Link`] owns the socket, the channel and the reader thread,
//! and marks the link down rather than ending the program:
//!
//! ```text
//!   a write fails        -> Link::tick tells the head; the head draws the line
//!   the pump goes away   -> same, from Disconnected
//!   Link::reconnect      -> a new socket, ATTACH with the seq we had
//! ```
//!
//! The `since_seq` is the whole recovery: the daemon answers a resume with the gap as events, or a `Resync` when the gap is larger
//! than it holds.

use std::os::unix::net::UnixStream;
use std::sync::mpsc::{Receiver, TryRecvError};
use std::thread::JoinHandle;

use letibot_metrics::now_ms;
use letibot_sessionlog::client::{ClientError, HeadClient, Inbound, pump};
use letibot_sessionlog::protocol::{Ack, Caps, ServerFrame};
use letibot_sessionlog::wire::FrameReader;

use crate::app::{Action, App, Disposition, ForceOutcome, ForceWhy, Key, WAY_OUT};
use crate::head::{ForceTarget, Signaller, force_stop, kill_signaller};

/// Where the terminal's caret belongs: `(row, column)`, zero-based, or nowhere.
pub type Caret = Option<(usize, usize)>;

/// What puts a frame on a screen. A closure, so the same loop serves a terminal
/// and a test that renders to a `Vec<String>`.
pub type Draw<'a> = dyn FnMut(&[String], Caret) + 'a;

/// A connection that can die and come back: the client, the channel the reader pushes frames into, and the
/// thread. Kept together so the recovery is a two-line act for the caller rather than four pieces of state
/// swapped in the right order.
pub struct Link {
    client: HeadClient,
    rx: Receiver<Inbound>,
    /// `None` only while [`Link::close`] is running. A test never sees it, and keeping
    /// it an `Option` is what lets `join` take the handle out of `self`.
    reader: Option<JoinHandle<()>>,
    /// The session this head is IN, not the one it was opened for: a reconnect that named what the launcher
    /// knew would resume into whatever the daemon calls current, since a `Switch` moves the default.
    session: String,
    kind: String,
    identity: String,
    /// The socket this connection is on, kept so a head that asked the daemon to stop can see the file go: the
    /// daemon unlinks it after it has joined its accept loop.
    socket_path: std::path::PathBuf,
    /// The process at the other end of this socket, from `SO_PEERCRED` - the daemon
    /// itself, not a number read out of a file that may be stale or belong to an older
    /// daemon with the same workspace. `None` when the kernel would not say.
    daemon_pid: Option<i32>,
    /// The force path, while it runs - `head::force_stop` on its own thread, its answer
    /// arriving here. `Some` from the moment the head takes the force path until the answer
    /// has been handed to the app.
    force: Option<Receiver<ForceOutcome>>,
    /// When the daemon the head is stopping started (`process_started`), read when the stop
    /// began: what the force path checks the pid against before every signal.
    stop_started: Option<u64>,
    /// How the force path sends a signal. `kill(2)`, unless a test stood something else in.
    signaller: Signaller,
    /// The frame last handed to the terminal, and the size it was composed at: a pass where nothing
    /// arrived, no key was pressed and the head's own timer moved nothing re-sends this instead of
    /// composing the session again. The screen has not changed, and the terminal writes nothing for
    /// an unchanged frame, so an idle head costs no lexing at all.
    frame: Vec<String>,
    frame_size: (usize, usize),
    /// The read mark a frame applied outside a tick (`Link::wait_frame`) left for the next ack.
    /// A tick takes it as its own, so a frame is acked exactly once.
    unacked_seq: u64,
    /// And that the screen is owed a pass: a frame applied outside a tick never reached the drain
    /// that sets `touched`, so the next tick builds the screen again rather than re-sending the
    /// frame already on the glass.
    pending: bool,
}

/// What one pass over the frames the pump read leaves behind: the two counters the `Ack` carries,
/// the read mark, and whether the screen is owed a pass. `Control` frames move neither counter.
#[derive(Default)]
struct Drained {
    rendered: u64,
    filtered: u64,
    last_seq: u64,
    touched: bool,
}

/// Which process is at the other end of this socket: `SO_PEERCRED`, filled in from the `connect`, so it is
/// the daemon this head is attached to and not a pid from a file. `None` on any failure, and the farewell says
/// *pid unknown* rather than filling in a zero.
#[cfg(target_os = "macos")]
fn peer_pid(s: &UnixStream) -> Option<i32> {
    use std::os::unix::io::AsRawFd;
    let mut pid: libc::pid_t = 0;
    let mut len = std::mem::size_of::<libc::pid_t>() as libc::socklen_t;
    let rc = unsafe {
        libc::getsockopt(
            s.as_raw_fd(),
            libc::SOL_LOCAL,
            libc::LOCAL_PEERPID,
            &mut pid as *mut _ as *mut libc::c_void,
            &mut len,
        )
    };
    (rc == 0 && pid > 0).then_some(pid)
}

#[cfg(not(target_os = "macos"))]
fn peer_pid(s: &UnixStream) -> Option<i32> {
    use std::os::unix::io::AsRawFd;
    let mut cred: libc::ucred = unsafe { std::mem::zeroed() };
    let mut len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
    let rc = unsafe {
        libc::getsockopt(
            s.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            &mut cred as *mut _ as *mut libc::c_void,
            &mut len,
        )
    };
    (rc == 0 && cred.pid > 0).then_some(cred.pid)
}

/// Where the process this head is watching came from. The daemon is a child of the head, and a child that
/// exits is a zombie holding its `/proc` entry until its parent waits, so *is it alive* was wrong about every
/// daemon that had stopped properly.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Parentage {
    /// A direct child of this head. The head owes it a wait, and until that wait happens
    /// the child is a zombie that `/proc` still lists. A `waitpid` is the only test that
    /// answers correctly here.
    Ours,
    /// Somebody else's process. Its own parent or init reaps it, so a dead one is gone
    /// from `/proc` and the wrapper's test is the right one - which is what an attached head
    /// that did not spawn the daemon is looking at.
    NotOurs,
}

/// Which of the two it is, read from `/proc` rather than assumed from how this head was launched: a head that
/// inherited its daemon through an `exec` never called `spawn`, so the kernel answers *is it mine* and not
/// *did I start it*. macOS cannot describe a zombie, so such a pid goes to the targeted `waitpid`.
#[cfg(target_os = "macos")]
fn parentage(pid: i32) -> Parentage {
    match bsdinfo(pid) {
        Ok((ppid, _)) if ppid == std::process::id() => Parentage::Ours,
        Ok(_) => Parentage::NotOurs,
        Err(libc::ESRCH) => Parentage::Ours,
        Err(_) => Parentage::NotOurs,
    }
}

/// `PROC_PIDTBSDINFO` - macOS's `/proc/<pid>/stat` - as `(ppid, status)`, or the errno:
/// `ESRCH` for a pid that is gone or a zombie, `EPERM` for another user's process.
#[cfg(target_os = "macos")]
fn bsdinfo(pid: i32) -> Result<(u32, u32), i32> {
    let mut bi: libc::proc_bsdinfo = unsafe { std::mem::zeroed() };
    let size = std::mem::size_of::<libc::proc_bsdinfo>() as libc::c_int;
    let got = unsafe {
        libc::proc_pidinfo(
            pid,
            libc::PROC_PIDTBSDINFO,
            0,
            &mut bi as *mut _ as *mut libc::c_void,
            size,
        )
    };
    if got == size {
        Ok((bi.pbi_ppid, bi.pbi_status))
    } else {
        Err(std::io::Error::last_os_error().raw_os_error().unwrap_or(0))
    }
}

#[cfg(not(target_os = "macos"))]
fn parentage(pid: i32) -> Parentage {
    match std::fs::read_to_string(format!("/proc/{pid}/stat")) {
        Ok(stat) => match stat_ppid(&stat) {
            Some(ppid) if ppid == std::process::id() as i32 => Parentage::Ours,
            _ => Parentage::NotOurs,
        },
        // Gone, or unreadable: not something this head is the parent of, and the `/proc`
        // test below is the honest one either way.
        Err(_) => Parentage::NotOurs,
    }
}

/// The `ppid` out of one `/proc/<pid>/stat` line: field 4, read from the LAST `)`, since field 2 is the
/// executable's name and may contain spaces and brackets.
#[cfg(any(not(target_os = "macos"), test))]
fn stat_ppid(stat: &str) -> Option<i32> {
    let after = &stat[stat.rfind(')')? + 1..];
    let mut fields = after.split_whitespace();
    fields.next()?; // state
    fields.next()?.parse().ok()
}

/// The state char out of one `/proc/<pid>/stat` line - `R` running, `S` sleeping, `Z` a
/// zombie, `X` dead.
#[cfg(any(not(target_os = "macos"), test))]
fn stat_state(stat: &str) -> Option<char> {
    let after = &stat[stat.rfind(')')? + 1..];
    after.split_whitespace().next()?.chars().next()
}

/// Has that process gone, asked the way the relationship makes true. `Some(true)` lets the head leave early,
/// `Some(false)` is still there, and `None` is cannot tell, where the deadline decides. The four facts stay
/// four: nothing here touches `sent`, `acked` or `closed`.
pub(crate) fn process_gone(pid: i32) -> Option<bool> {
    match parentage(pid) {
        Parentage::Ours => match reap_own_child(pid) {
            Some(gone) => Some(gone),
            // `ECHILD`: the kernel says this is not our child after all - or somebody has
            // already reaped it, which is the same answer as reaping it here. Ask `/proc`.
            None => process_gone_by_proc(pid),
        },
        Parentage::NotOurs => process_gone_by_proc(pid),
    }
}

/// When that process started, the same for one process for its whole life and different for the next process
/// given the same pid, which is what the force path needs before it signals a pid read earlier. `None` when the
/// process is gone, and the caller then sends nothing.
#[cfg(not(target_os = "macos"))]
pub(crate) fn process_started(pid: i32) -> Option<u64> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    stat_starttime(&stat)
}

#[cfg(target_os = "macos")]
pub(crate) fn process_started(pid: i32) -> Option<u64> {
    let mut bi: libc::proc_bsdinfo = unsafe { std::mem::zeroed() };
    let size = std::mem::size_of::<libc::proc_bsdinfo>() as libc::c_int;
    let got = unsafe {
        libc::proc_pidinfo(
            pid,
            libc::PROC_PIDTBSDINFO,
            0,
            &mut bi as *mut _ as *mut libc::c_void,
            size,
        )
    };
    (got == size).then(|| bi.pbi_start_tvsec * 1_000_000 + bi.pbi_start_tvusec)
}

/// Field 22 (`starttime`) of one `/proc/<pid>/stat` line: the 20th field after the last `)`.
#[cfg(any(not(target_os = "macos"), test))]
fn stat_starttime(stat: &str) -> Option<u64> {
    let after = &stat[stat.rfind(')')? + 1..];
    after.split_whitespace().nth(19)?.parse().ok()
}

/// Reap our own child if it has exited, and answer whether it is gone: `waitpid(pid, WNOHANG)` and never
/// `waitpid(-1, …)`, since a head that reaped another child's exit would be corrupting a process table it does
/// not own. An unreaped zombie is a leak either way, so this runs every tick.
fn reap_own_child(pid: i32) -> Option<bool> {
    let mut status: libc::c_int = 0;
    let r = unsafe { libc::waitpid(pid, &mut status, libc::WNOHANG) };
    if r == pid {
        // It had exited, and it is reaped now - the zombie this whole function exists for.
        Some(true)
    } else if r == 0 {
        // Our child, and still running. `0` is the only answer that means that.
        Some(false)
    } else {
        None
    }
}

/// The `/proc` test, for a process this head is not the parent of and for the fallback: a zombie counts as
/// gone, and macOS has no `/proc`, so `PROC_PIDTBSDINFO` is asked instead. With the parent's `waitpid` this is
/// what answers when the kernel declines to.
#[cfg(target_os = "macos")]
fn process_gone_by_proc(pid: i32) -> Option<bool> {
    match bsdinfo(pid) {
        Ok(_) => Some(false),
        Err(libc::ESRCH) => Some(true),
        Err(libc::EPERM) => Some(false),
        Err(_) => None,
    }
}

#[cfg(not(target_os = "macos"))]
fn process_gone_by_proc(pid: i32) -> Option<bool> {
    match std::fs::read_to_string(format!("/proc/{pid}/stat")) {
        Ok(stat) => match stat_state(&stat) {
            Some('Z') | Some('X') => Some(true),
            Some(_) => Some(false),
            None => None,
        },
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Some(true),
        // PermissionDenied means the entry IS there; anything else is a `/proc` that cannot
        // answer, which is not the same fact.
        Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => Some(false),
        Err(_) => None,
    }
}

impl Link {
    /// Connect and send the `ATTACH`. The `Hello` arrives on [`Link::frames`] like any
    /// other frame - which is also what makes a reconnect look like the first attach.
    pub fn open(
        path: impl AsRef<std::path::Path>,
        session: &str,
        since_seq: u64,
        kind: &str,
        identity: &str,
    ) -> Result<Link, ClientError> {
        let socket_path = path.as_ref().to_path_buf();
        let (client, reader) = HeadClient::start_attach(
            path,
            session,
            since_seq,
            kind,
            identity,
            Caps::drawing_rows(),
        )?;
        Ok(Link::spawn(
            client,
            reader,
            session.to_string(),
            kind.to_string(),
            identity.to_string(),
            socket_path,
        ))
    }

    fn spawn(
        mut client: HeadClient,
        reader: FrameReader<UnixStream>,
        session: String,
        kind: String,
        identity: String,
        socket_path: std::path::PathBuf,
    ) -> Link {
        let (tx, rx) = std::sync::mpsc::channel();
        // Read once, at connect. `SO_PEERCRED` answers for the socket, so it cannot
        // go stale while the connection is up, and a reconnect is a new connection to
        // whatever daemon is there now - see `Link::reconnect`.
        let daemon_pid = peer_pid(client.socket());
        Link {
            client,
            rx,
            reader: Some(std::thread::spawn(move || pump(reader, tx))),
            session,
            kind,
            identity,
            socket_path,
            daemon_pid,
            force: None,
            stop_started: None,
            signaller: kill_signaller(),
            frame: Vec::new(),
            frame_size: (0, 0),
            unacked_seq: 0,
            pending: false,
        }
    }

    /// Stand in how the force path signals. For a test that needs a daemon which
    /// survives SIGTERM and SIGKILL - the one case the head's last farewell is for - and
    /// cannot have one from the kernel. Kept across [`Link::reconnect`].
    pub fn set_signaller(&mut self, signaller: Signaller) {
        self.signaller = signaller;
    }

    /// Take the force path - once - on its own thread, against the pid the HEAD holds.
    fn start_force(&mut self, pid: Option<i32>) {
        if self.force.is_some() {
            return;
        }
        let target = ForceTarget {
            socket: self.socket_path.clone(),
            pid,
            started: self.stop_started,
        };
        let signal = self.signaller.clone();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(force_stop(&target, &signal));
        });
        self.force = Some(rx);
    }

    /// The process at the other end of this socket, or `None`. Read once by the caller that opened the
    /// connection and handed to the head, so this is the seed and not a second home for the fact.
    pub fn daemon_pid(&self) -> Option<i32> {
        self.daemon_pid
    }

    /// The frames, in order, as the reader hands them over.
    pub fn frames(&self) -> &Receiver<Inbound> {
        &self.rx
    }

    /// Take the seat the daemon named in a `Hello` this caller read itself: the first attach of a head that
    /// has not been through [`Link::tick`], since a refused attach must never claim the screen. The session
    /// comes with it, since the daemon may have seated the connection somewhere else.
    pub fn seated_by(&mut self, hello: &ServerFrame) {
        self.note_seating(hello);
    }

    /// Everything a `Hello` states about THIS connection, from the frame that says so: which session the
    /// head is in (the mark a reconnect sends), which head id the daemon seated it with (what every later
    /// `Ack` is under) and which protocol the daemon at the other end speaks (the gate on every frame that
    /// names a version). Called with every frame; only a `Hello` says anything.
    ///
    /// All three belong to the CONNECTION and none of them survives [`Link::reconnect`], which is why the
    /// drain takes them and not only the id: a head that went on believing its daemon spoke protocol 0
    /// sent nothing the gate holds for the life of the process - the visibility report and the shared
    /// selection among them - whatever its terminal did afterwards.
    fn note_seating(&mut self, frame: &ServerFrame) {
        if let ServerFrame::Hello { session_id, .. } = frame {
            self.session = session_id.clone();
        }
        self.client.seated_by(frame);
    }

    /// The session this connection is for.
    pub fn session(&self) -> &str {
        &self.session
    }

    /// Aim a later RECONNECT at another session: a head seated in a CLOSED CHILD view must not come
    /// back into the session that ended, but into the parent it can still be given back to.
    /// Idempotent; the `Hello` that lands writes [`Link::session`] by the ordinary path.
    pub fn aim_at(&mut self, session: &str) {
        if !session.is_empty() && self.session != session {
            self.session = session.to_string();
        }
    }

    /// Drop the dead socket and try for a new one, resuming where this head got to. `since_seq` is passed in
    /// because the read mark belongs to the head that read the frames. The old connection goes first, since its
    /// reader thread is blocked in a `read` and only a channel with no receiver ends it.
    pub fn reconnect(
        &mut self,
        path: impl AsRef<std::path::Path>,
        since_seq: u64,
    ) -> Result<(), ClientError> {
        self.close();
        // `self.session` is the session this head is in, so the retry resumes the same conversation rather
        // than attaching to the daemon's current one, and `since_seq` is a mark in that log and no other.
        let (client, reader) = HeadClient::start_attach(
            path,
            &self.session,
            since_seq,
            &self.kind,
            &self.identity,
            Caps::drawing_rows(),
        )?;
        let (session, kind, identity) = (
            self.session.clone(),
            self.kind.clone(),
            self.identity.clone(),
        );
        // The force path is the head's, not the connection's: a stop in flight keeps its
        // thread, its answer and the identity it checks across a new socket.
        let signaller = self.signaller.clone();
        let force = self.force.take();
        let stop_started = self.stop_started;
        *self = Link::spawn(
            client,
            reader,
            session,
            kind,
            identity,
            self.socket_path.clone(),
        );
        self.signaller = signaller;
        self.force = force;
        self.stop_started = stop_started;
        Ok(())
    }

    /// A `Bye` is final and a dropped socket is not, so this is the caller's way of saying goodbye when it is
    /// leaving: send the `Detach` if the socket is still there, then stop the reader. Best effort throughout.
    pub fn detach(&mut self) {
        let _ = self.client.detach();
        self.close();
    }

    /// Stop reading and wait for the reader to actually stop. The channel ends a reader that is awake, since
    /// the next `send` fails; the socket ends one that is asleep in `read`. Neither is enough alone.
    fn close(&mut self) {
        let (tx, rx) = std::sync::mpsc::channel();
        drop(tx);
        drop(std::mem::replace(&mut self.rx, rx));
        let _ = self.client.shut_down();
        if let Some(t) = self.reader.take() {
            let _ = t.join();
        }
    }

    /// One thing the pump read off the socket, applied where a drain applies it: the seating a
    /// `Hello` names, the read mark an `Event` carries, the frame itself, and what the app filed
    /// it as. The counters an ack carries are gathered in `out`.
    fn take(&mut self, app: &mut App, inbound: Inbound, out: &mut Drained) {
        match inbound {
            Inbound::Frame(frame) => {
                out.touched = true;
                if let ServerFrame::Event(env) = &frame {
                    // The read mark, taken from what was *read*. There is no "last rendered seq"
                    // variable here, on purpose.
                    out.last_seq = env.seq;
                    self.unacked_seq = env.seq;
                }
                // And where this head is, and what the daemon at the other end speaks: both from the
                // frame that says so. See [`Link::note_seating`] for what leaving the version out cost.
                self.note_seating(&frame);
                match app.apply(frame) {
                    Disposition::Rendered => out.rendered += 1,
                    Disposition::Filtered => out.filtered += 1,
                    Disposition::Control => {}
                }
            }
            // A frame this head cannot read is said, counted and stepped over: it carries no seq, so
            // it moves neither counter the `Ack` carries. It reaches the transcript and the
            // `unreadable` counter, which is what makes a daemon this head cannot read
            // distinguishable from a quiet one.
            Inbound::Unreadable(u) => {
                out.touched = true;
                app.unreadable(u);
            }
        }
    }

    /// Wait up to `slice` for the next thing the pump read, and apply it as a drain does; `true`
    /// when one arrived. A caller waiting for the daemon's answer waits on the daemon's own words
    /// this way instead of asking the screen again: the frame is applied, never dropped, so the
    /// `tick` that follows draws and acks it.
    pub fn wait_frame(&mut self, app: &mut App, slice: std::time::Duration) -> bool {
        match self.rx.recv_timeout(slice) {
            Ok(inbound) => {
                let mut out = Drained::default();
                self.take(app, inbound, &mut out);
                self.pending |= out.touched;
                true
            }
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => false,
            // The pump is gone: the link is down and the next tick draws that, not this wait.
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                app.link_down("the daemon closed the connection");
                false
            }
        }
    }

    /// One pass: drain, draw, ack, with every way the socket can fail turned into a fact the head draws rather
    /// than an error it dies of. It returns nothing, which is the requirement stated as a type: no failure of
    /// the connection is a failure of this loop.
    pub fn tick(
        &mut self,
        app: &mut App,
        size: (usize, usize),
        keys: &[Key],
        raw: &[u8],
        draw: &mut Draw<'_>,
    ) {
        // The head's own timer, and the answer this pass needs: no frame arrived for what follows,
        // so time is the only thing that can have moved the screen. A turn in flight or a fold says
        // yes every pass, which is what makes the spinner and the clock tick while the daemon is
        // silent; an idle head says no and costs no lexing below.
        let animated = app.tick(now_ms());
        // The workspace's branch, read from the loop and never from a paint: it spawns a process, and a
        // measurement never runs where the frame is drawn. Two seconds between readings keeps the rate low.
        app.refresh_git();
        // The composer's `@` file list is a walk's, and a walk of a large tree is not a keypress's:
        // the loop asks for it here, so the first `@` of a session already has files to offer.
        app.warm_at_files();
        app.refresh_github_refs();
        app.refresh_fleet();
        // And the model check a held message waits on (`app::reach`) - collected here for the
        // same reason: a probe is a network round trip, and the loop never waits on one.
        app.poll_reach();
        // And the clipboard a press asked for (`app::attachments`) - a subprocess against the
        // desktop, read on its own thread; collected here so the chip lands without a keypress.
        app.poll_clipboard();

        // 1. Drain. Nothing is sent in this phase.
        let mut drained = Drained::default();
        // A frame applied outside a tick - `Link::wait_frame` waiting for a daemon's answer - is
        // acked by the tick that follows: the read mark is the link's until it is said.
        let mut last_seq = std::mem::take(&mut self.unacked_seq);
        let mut rendered = 0u64;
        let mut filtered = 0u64;
        loop {
            match self.rx.try_recv() {
                Ok(inbound) => {
                    self.take(app, inbound, &mut drained);
                    rendered += drained.rendered;
                    filtered += drained.filtered;
                    drained.rendered = 0;
                    drained.filtered = 0;
                    last_seq = drained.last_seq.max(last_seq);
                }
                Err(TryRecvError::Empty) => break,
                // The reader is gone, and that is how a clean death is noticed: a daemon killed with a signal
                // closes the socket, the pump reads EOF and the sender is dropped, with nothing failing to write.
                // Without this arm the loop would tick for ever over a dead channel.
                Err(TryRecvError::Disconnected) => {
                    drained.touched = true;
                    app.link_down("the daemon closed the connection");
                    break;
                }
            }
        }
        // Anything read off the socket - a frame, a frame this build cannot read, the link going
        // down - is a reason to compose the screen again. Tracked rather than inferred from the two
        // counters, which count what reached the TRANSCRIPT and not what reached the head.
        let touched = drained.touched || std::mem::take(&mut self.pending);

        // A `Hello` in the drain above may have seated this connection as a different
        // head - that is what a session switch is - and a client still acking under the
        // old id would ack into a session it has left, which the hub ignores in silence.
        // The id and the daemon's version came with the frame (`note_seating`); what the seating
        // still owes is the head's word about whether a person can see it, said again. A `Hello`
        // is a new attach as far as the hub is concerned - a switch, a reconnect, a daemon that came
        // back without the fact - and the daemon decides with it which server queue this session's
        // requests join. The two reports the head holds are the terminal's own memory, so what is
        // re-said is the CURRENT state and not a fresh `None`: `None` until either has reported is
        // the reading the daemon holds for a silent head.
        if app.take_seated().is_some() {
            let _ = self.client.head_visible(app.head_visible());
        }

        // Actions a *frame* produced, not a key: the switch that follows a session
        // being created. Ahead of the key actions, because they are the answer to
        // something the operator already asked for.
        let mut actions = app.take_actions();
        // The pane owns the keyboard while it is open, and this is where that is decided: `raw` is what the
        // program gets and the `Key`s are this head's reading, so the two paths are exclusive rather than
        // layered - with one exception, the terminal's reports about its OWN window, which are the head's
        // whichever way the keystrokes went. `App::pane_keys` finds the way out in the bytes before
        // anything is forwarded.
        if app.pane_open() {
            // `?1004` focus and the mode 2033 surface report say where the person is, and the daemon
            // decides with that which of its queues this session's next request joins. A head parked
            // on a pane is exactly the head a person walks away from, and dropping the reading of
            // this read left it saying nothing at all. Whether the same bytes go DOWN to the
            // program is a separate decision, made by that program's own `?1004` in
            // `TermPane::route`.
            actions.extend(app.terminal_reports(keys));
            actions.extend(app.pane_keys(raw));
        } else {
            for k in keys {
                // Cloned rather than copied: `Key::Paste` carries the paste, because the
                // point of bracketed paste is that a 3 KB stack trace is one key.
                if let Some(a) = app.key(k.clone()) {
                    actions.push(a);
                }
            }
            // The same read can carry the keystroke that opens the pane and the way out of it, and `app::key_of`
            // maps `0x1c` to nothing, so without this arm the pane would open with no way out at all.
            if app.pane_open()
                && let Some(at) = raw.iter().position(|b| *b == WAY_OUT)
            {
                actions.extend(app.pane_keys(&raw[at..]));
            }
        }
        // The pane's rectangle is not asked for here: `compose_screen` resizes it, being the only layer that
        // knows how many rows it got, and the frame it queues is sent on the next tick. Asking here would send
        // the terminal's size as the pane's.

        // 2. Draw. A frame the head read, a key the person pressed, a terminal that changed size and
        //    a tick that moved something on its own all mean the screen has to be built again;
        //    anything else re-sends the frame already on the glass, for which the terminal writes
        //    nothing. Whether a frame reaches the terminal is still `Terminal::draw`'s business.
        let arrived = touched
            || !keys.is_empty()
            || !raw.is_empty()
            || !actions.is_empty()
            || app.editor_dirty();
        if arrived || animated || self.frame_size != size || self.frame.is_empty() {
            self.frame = app.screen(size.0, size.1);
            self.frame_size = size;
        }
        draw(&self.frame, app.cursor());

        // Answer with what was actually drawn: this is the only place that knows what the person is looking at,
        // since it is the place that put the bytes on the terminal at this head's real size. A failure here is
        // the socket, reported like every other write.
        for req_id in app.take_screen_requests() {
            if let Err(e) = self
                .client
                .screen(&req_id, size.0, size.1, self.frame.clone())
            {
                app.link_down(&e.to_string());
            }
        }

        // 3. Ack - after the frame is out, and only when a frame was read. An idle
        //    tick has no seq and must not invent one.
        if last_seq > 0
            && !app.detached()
            && let Err(e) = self.client.ack(Ack {
                seq: last_seq,
                rendered,
                filtered,
            })
        {
            app.link_down(&e.to_string());
        }

        let mut said_locked = false;
        for a in actions {
            // A link opens whether or not the daemon is there: the URL is the person's desktop and this head is
            // the process that has it. Taken ahead of the link-down and read-only arms, since neither has
            // anything to say about a URL.
            if let Action::OpenUrl(url) = &a {
                if let Err(why) = open_url(url) {
                    app.say(&why);
                }
                continue;
            }
            // Nothing leaves a head whose link is down, and it says so once rather
            // than failing once per action. Every write below would fail the same way,
            // and a batch of them would bury the one sentence that matters.
            if app.detached() {
                // A pane whose open never left is not a pane: the link can go down between the keystroke and
                // this send, leaving a rectangle with no program in it and no ending coming. See
                // [`App::drop_pane`].
                app.drop_pane();
                app.refused_while_detached();
                break;
            }
            // Nothing leaves a read-only attach either, and this is the floor under it: the arm makes *nothing
            // the person types can kill the session* true for the keys that do not pass through `App::submit`,
            // a decision card's answer and a pane's bytes among them. Say once, send nothing, keep reading.
            if matches!(a, Action::StopDaemon)
                && let Some(daemon) = app.daemon_protocol()
                && daemon < letibot_sessionlog::protocol::PROTOCOL_VERSION
            {
                let who = self.client.identity().to_string();
                let pid = app.daemon_pid();
                self.stop_started = pid.and_then(process_started);
                app.force_stop_began(
                    &who,
                    pid,
                    ForceWhy::OlderDaemon {
                        daemon,
                        head: letibot_sessionlog::protocol::PROTOCOL_VERSION,
                    },
                    now_ms(),
                );
                self.start_force(pid);
                continue;
            }
            // Say it once a tick and send nothing, but keep walking: an action queued ahead of
            // the operator's own answer must not swallow the answer behind it. `StopDaemon` is
            // handled above this check and is the head's own act, never a word to the daemon.
            if app.skew_locked() {
                if !said_locked {
                    app.refused_while_locked();
                    said_locked = true;
                }
                continue;
            }
            // The whole match is one `Result` so that the *only* thing a failed write
            // does is tell the head. Each arm ends in `?` otherwise, which would propagate out
            // of this loop and out of `main`.
            let sent = (|| -> Result<(), ClientError> {
                match a {
                    // `expected_seq` is what this head was looking at when the operator
                    // acted. The daemon decides what that means per command; the head's
                    // job is to report it honestly.
                    Action::Prompt(p) => {
                        self.client.prompt_delivered(
                            app.seq,
                            &p.text,
                            p.attachments,
                            p.context,
                            None,
                            p.delivery,
                        )?;
                    }
                    Action::WithdrawPrompts => {
                        self.client.withdraw_prompts(app.seq)?;
                    }
                    // A snapshot announced a row it never filled, or the reader has scrolled past the
                    // window: the head asks for whole rows by ordinal, and the page joins the window
                    // where it ends. The one door for rows.
                    Action::FetchRows {
                        session,
                        transcript,
                        from,
                        count,
                    } => {
                        self.client
                            .fetch_rows(&session, transcript.as_deref(), from, count)?;
                    }
                    // A conversation search, over this session or the whole project: the one
                    // frame the find bar and the project's result list both ride.
                    Action::Search {
                        query,
                        session,
                        all,
                        from,
                        count,
                    } => {
                        self.client
                            .search(&query, session.as_deref(), all, from, count)?;
                    }
                    // The person's half of the board, on its way out: the head sends the WHOLE list, since
                    // there is no per-row frame and no delta, so a head cannot accumulate a difference between
                    // its copy and the store. A state move for the model's rows rides the same frame.
                    Action::SetOperatorTodos { items, moved } => {
                        self.client.set_operator_todos(app.seq, items, moved)?;
                    }
                    Action::Interrupt(reason) => {
                        self.client.interrupt(app.seq, &reason)?;
                    }
                    Action::Promote => {
                        self.client.promote(app.seq)?;
                    }
                    // Esc on a `!` run: off the queue and named by job, so the run's own thread takes it.
                    Action::InterruptShell { job } => {
                        self.client.interrupt_shell(&job)?;
                    }
                    Action::Answer {
                        req_id,
                        option_id,
                        pattern,
                        note,
                    } => {
                        let request = self.client.answer_with(
                            &req_id,
                            &option_id,
                            pattern.as_deref(),
                            note.as_deref(),
                        )?;
                        app.answer_sent(&req_id, request);
                    }
                    // The frame this head had no way to send. `Answer`
                    // above grants a permission; this answers a question, and the
                    // client method has existed since protocol 5 with no caller.
                    Action::AnswerQuestion { req_id, answer } => {
                        let request = self.client.answer_question(&req_id, answer)?;
                        app.answer_sent(&req_id, request);
                    }
                    Action::AnswerTodo {
                        content,
                        question,
                        answer,
                    } => {
                        self.client.answer_todo(&content, &question, answer)?;
                    }
                    Action::Resync => {
                        self.client.request_resync()?;
                    }
                    // The head's word about whether a person can see it, for the queue this
                    // session's model requests join: focus and, where the terminal speaks it, mode
                    // 2033. The daemon answers nothing, and a daemon below protocol 95 is not sent
                    // it at all.
                    Action::HeadVisibility { visible } => {
                        self.client.head_visible(visible)?;
                    }
                    Action::ListSessions => {
                        self.client.list_sessions()?;
                    }
                    Action::ListJobs => {
                        self.client.list_jobs()?;
                    }
                    Action::RoomChat { op, id } => {
                        self.client.room_chat(id, op)?;
                    }
                    // The standing-notes pane's bootstrap read. The jobs pane's shape: a read
                    // whose answer arrives as a `StandingNotes` frame on the pump, and the
                    // head draws what comes back rather than deciding what is in it.
                    Action::ListNotes => {
                        self.client.list_notes()?;
                    }
                    // The skills pane's bootstrap read - rows of names, never bodies.
                    Action::ListSkills => {
                        self.client.list_skills()?;
                    }
                    // The operator hands the session a skill. Stale-tolerant like a prompt:
                    // somebody who asked while the screen moved still meant it.
                    Action::LoadSkill { name, then } => {
                        self.client.load_skill(app.seq, &name, &then)?;
                    }
                    Action::ListTodos => {
                        self.client.list_todos()?;
                    }
                    Action::GetSelection => {
                        self.client.get_selection()?;
                    }
                    Action::SetSelection {
                        id,
                        base_rev,
                        selection,
                    } => {
                        self.client
                            .set_selection(Some(id), Some(base_rev), selection)?;
                    }
                    // The queue pane's bootstrap read, the same shape as the two above: the answer arrives as a
                    // `MergeQueue` frame on the pump. It is the one ask not scoped to this session, since there
                    // is one queue, which is the daemon's business.
                    Action::ListMergeQueue => {
                        self.client.list_merge_queue()?;
                    }
                    Action::NewSession(title) => {
                        // The head's own working directory, read here rather than carried
                        // through `App`: the app is the same object under `--replay`, where
                        // there is no daemon and no session to make.
                        let cwd = std::env::current_dir()
                            .map(|p| p.display().to_string())
                            .unwrap_or_default();
                        self.client.new_session(&title, &cwd)?;
                    }
                    // The answer is a second `Hello` on the pump, applied like the first. Nothing is torn down
                    // here: the switch happens inside the daemon on this same socket.
                    Action::Switch(id) => {
                        self.client.switch(&id, 0)?;
                    }
                    Action::PaneOpen { pane, w, h } => {
                        self.client.pane_open(&pane, w, h)?;
                    }
                    // The pane left the screen: the daemon takes it off its refresh clock,
                    // so a closed dashboard stops reading files every `every_s`. Silent in
                    // answer - the head that closed it is the one that said so.
                    Action::PaneClose { pane } => {
                        self.client.pane_close(&pane)?;
                    }
                    // A stop's action, back to the pane that drew it - the same shape the
                    // open has: a read the daemon answers with a new view on the log, not a
                    // command queued behind a turn.
                    Action::PaneAction { pane, item, action } => {
                        self.client.pane_action(&pane, &item, &action)?;
                    }
                    Action::Settings => {
                        self.client.settings()?;
                    }
                    Action::PollUsage => {
                        self.client.poll_usage()?;
                    }
                    // A read, not a move: the answer arrives as a `Peeked` frame and the pane is built from it,
                    // so nothing changes which session this connection is in and nothing is read until the
                    // person asked. A child is a session, so its pane is drawn by the rows renderer.
                    Action::Peek(id) => {
                        self.client
                            .peek(&id, letibot_sessionlog::protocol::PeekShape::Rows)?;
                    }
                    // The same shape as `Peek`: a read that comes back as an event on the log, with the
                    // `client_request_id` dropped since the answer is addressed to the session, not to the ask.
                    Action::ReadJobOutput { job, offset } => {
                        self.client.read_job_output(&job, offset)?;
                    }
                    // A seat's job, by its seat: the answer is a `SeatJobOutput` event or a warning
                    // naming why the daemon would not read the file.
                    Action::ReadSeatJobOutput {
                        seat,
                        handle,
                        offset,
                    } => {
                        self.client.read_seat_job_output(&seat, &handle, offset)?;
                    }
                    // Same shape as `NewSession`: the daemon answers with `Sessions` naming it as `created`,
                    // and `App::apply` turns that into the switch. One path for going to a session that was not
                    // here a moment ago, minted or restored.
                    Action::ResumeSession(id) => {
                        self.client.resume_session(&id)?;
                    }
                    Action::Rename { session_id, title } => {
                        self.client.rename_session(&session_id, &title)?;
                    }
                    // Out of sight, and kept. The answer is a `Sessions` frame, which is what takes
                    // the row off the tree and puts it in the archived group - the head keeps no
                    // list of its own to undo.
                    Action::Archive { session_id, reason } => {
                        self.client.archive_session(&session_id, &reason)?;
                    }
                    Action::Unarchive { session_id } => {
                        self.client.unarchive_session(&session_id)?;
                    }
                    // Let go of it without hiding it: the daemon drops the session, the row stays.
                    Action::Close { session_id } => {
                        self.client.close_named(
                            &session_id,
                            app.head_id(),
                            "closed from the head",
                        )?;
                    }
                    // The compaction itself is disclosed on the session's own log: the
                    // summary turn streams like any turn, and the forked transcript's
                    // first item says what replaced the history. Nothing to apply here.
                    Action::Compact => {
                        self.client.compact(app.seq)?;
                    }
                    // A restart ends in a NEW PROCESS here, not in a reconnect: the daemon is the
                    // build on disk, so the head must be too. The head's own goodbye on that path is
                    // read as the waiting-for-the-new-daemon, and the handover happens in the loop.
                    Action::RestartDaemon { workspace } => {
                        app.restart_asked();
                        let session = app.session_id().to_string();
                        if let Err(why) = restart_daemon(&workspace, &session) {
                            app.restart_fell_back(&why);
                        }
                    }
                    Action::Reseat { summarise } => {
                        self.client.reseat(app.seq, summarise)?;
                    }
                    Action::ReseatAtCompaction => {
                        self.client.reseat_at_compaction(app.seq)?;
                    }
                    Action::Mode { name, consented } => {
                        self.client.set_mode(app.seq, &name, consented)?;
                    }
                    Action::ModeConsent { req_id, yes } => {
                        self.client.mode_consent(app.seq, &req_id, yes)?;
                    }
                    Action::Slash { line } => {
                        self.client.slash(app.seq, &line)?;
                    }
                    Action::Feedback {
                        at_ms,
                        polarity,
                        note,
                        item_id,
                    } => {
                        self.client
                            .feedback(at_ms, &polarity, &note, item_id.as_deref())?;
                    }
                    // The person's own call through the door: one frame, since `execute: true` means the
                    // daemon runs it and appends the row, so there is no result to hand back. The permission to
                    // go is still `OperatorCallAllowed`.
                    Action::HeadRun { name, arguments } => {
                        let n = app.next_head_run();
                        let call_id = format!("{}-{n}", app.head_id());
                        let _ = self
                            .client
                            .operator_call(app.seq, &call_id, &name, &arguments, true)?;
                    }
                    // The person's own shell line: no `call_id` and no result frame, since the daemon owns the
                    // run and the rows. The echo is retired by the `User` row the daemon appends.
                    Action::OperatorShell { line } => {
                        self.client.operator_shell(app.seq, &line)?;
                    }
                    // Taken above, before the link-down and read-only arms - a URL is not
                    // the daemon's and the write that carries it never happens. Listed here
                    // because this match is exhaustive over `Action`.
                    Action::OpenUrl(_) => {}
                    // `!term <command>`, opened with the terminal's own rectangle: this is the one action that
                    // carries a size and it comes from `tick`'s argument rather than from `App`, since the driver
                    // read it. Sending 80x24 and resizing would make every program lay out twice.
                    Action::TermOpen { line } => {
                        self.client.term_open(&line, size.0, size.1)?;
                    }
                    // The keys, verbatim. No `client_request_id` and nothing to wait for:
                    // a keystroke has no answer, and the pane's next `TermOutput` is the
                    // program's reply to whatever it did with it.
                    Action::TermInput { pane, bytes } => {
                        self.client.term_input(pane, &bytes)?;
                    }
                    Action::TermResize { pane, cols, rows } => {
                        self.client.term_resize(pane, cols, rows)?;
                    }
                    Action::TermClose { pane } => {
                        self.client.term_close(pane)?;
                    }
                    // The read behind a head's own line about a program it is not drawing: asked on attach and
                    // before a `!term close` the head cannot answer, and answered as `TermStatus` on the reader.
                    Action::TermStatus => {
                        self.client.term_status()?;
                    }
                    // The model's half of the `!` completion, asked when the history has no match or its cycle
                    // is exhausted. The `client_request_id` is the head's and is passed through, since the answer
                    // comes back on the pump and must be matched to the prefix and position it asked about.
                    Action::SuggestShell {
                        prefix,
                        client_request_id,
                    } => {
                        self.client
                            .suggest_shell(app.seq, &client_request_id, &prefix)?;
                    }
                    Action::Secret {
                        req_id,
                        secret,
                        keep_ms,
                    } => {
                        self.client.secret_keeping(&req_id, secret, keep_ms)?;
                    }
                    // The person's answer to a command that asked them something: off the queue and on this
                    // socket, since the worker is blocked inside the very command that is asking. Nothing to wait
                    // for, since the run's own output is the reply.
                    Action::PromptAnswer { req_id, line } => {
                        self.client.prompt_answer(&req_id, &line)?;
                    }
                    // The manual way in: `!send`, one line to whatever this session is running. No card and no
                    // request id, which is what makes it the floor under the card.
                    Action::SendLine { line } => {
                        self.client.send_line(&line)?;
                    }
                    // Leaving on purpose: a detach that fails is the socket that was
                    // already gone, which the loop is about to notice anyway. Not sent
                    // while a stop is in flight - see `App::wants_detach`.
                    Action::Quit => {
                        if app.wants_detach() {
                            let _ = self.client.detach();
                        }
                    }
                    // Ask, then stay until you know: the daemon announces the stop to every other head before
                    // it goes, so the request has to reach it while this head is still attached, and whether the
                    // frame reached the socket was a race against this head's own detach.
                    Action::StopDaemon => {
                        let who = self.client.identity().to_string();
                        // The pid comes off the head and not off this link: `main` seeds `App::daemon_pid` from
                        // `SO_PEERCRED`, and the head is what `/status` reads. A second copy here is how the two
                        // come to disagree about which process the person is sent to `ps` for.
                        let pid = app.daemon_pid();
                        // Which process that pid is, read now while it is certainly the
                        // daemon: the force path re-reads it before every signal and sends
                        // nothing to a pid that has since been handed to something else.
                        self.stop_started = pid.and_then(process_started);
                        let sent = self.client.stop(app.seq, &who);
                        // A failed write is not a failed stop - the socket may already be
                        // gone because the daemon is going - so it is recorded as *not
                        // sent* and the wait runs anyway. What it changes is the sentence.
                        app.stop_began(&who, sent.is_ok(), pid, now_ms());
                        // And this head does not detach. The connection is what the
                        // wait is reading: `detach()` closes the reader, and the daemon's
                        // socket closing is one of the facts being watched for.
                    }
                }
                Ok(())
            })();
            if let Err(e) = sent {
                // The write failed with the socket still open as far as this head knew:
                // the daemon is gone. Said, and the loop carries on to draw the line.
                app.link_down(&e.to_string());
            }
        }
        // A child this head is the parent of is reaped every tick, not only while a stop is in flight: an
        // unreaped zombie holds a pid, a task slot and a `/proc` entry, and this process is the only one that can
        // clear it. One `waitpid(WNOHANG)` per tick, on a pid the head already holds.
        if let Some(p) = app.daemon_pid()
            && parentage(p) == Parentage::Ours
        {
            let _ = reap_own_child(p);
        }
        // Last, every tick, and after the drawing. Nothing here sends anything:
        // it reads the four things that answer the question the operator asked.
        self.watch_stop(app);
    }

    /// Has the daemon this head asked to stop actually gone? Asked once a tick and a watcher rather
    /// than a wait, so the loop keeps drawing while it runs; a `recv_timeout` loop here would be the
    /// freeze. The ack, the close, the process and the deadline are four different answers.
    pub fn watch_stop(&mut self, app: &mut App) {
        let now = now_ms();
        // Read the state out before touching it: `App::stopping` borrows the app and every write below is also
        // on the app, and a preview in one borrow and a write in the next keeps this one function. The force
        // path's answer comes first, since a force that saw the process go is still owed its line.
        if let Some(rx) = &self.force {
            match rx.try_recv() {
                Ok(outcome) => {
                    self.force = None;
                    app.force_stop_finished(outcome);
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => {}
                // The thread died without answering - a panic in it. Said rather than
                // waited on for ever.
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    self.force = None;
                    app.force_stop_finished(ForceOutcome {
                        gone: false,
                        said: "the force path ended without an answer".into(),
                    });
                }
            }
        }
        let Some((closed, gone, pid, deadline, since, forced)) = app.stopping().map(|s| {
            (
                s.closed,
                s.gone,
                s.pid,
                s.deadline_ms,
                s.since_ms,
                s.forced.is_some(),
            )
        }) else {
            return;
        };
        if gone {
            return;
        }
        let mut next_closed = closed;
        let mut next_gone = gone;
        // The socket file. `exists` on a unix socket is a `stat` on the directory entry,
        // which is exactly the fact `shutdown`'s `remove_file` publishes.
        if !closed && !self.socket_path.exists() {
            next_closed = true;
        }
        // The process, and only while the pid is known: `Some(true)` ends the wait early and an unanswerable
        // one leaves the deadline to decide, which is the direction to be wrong in. Which test applies depends
        // on the relationship, since a child is a zombie the moment it exits.
        if let Some(p) = pid
            && process_gone(p) == Some(true)
        {
            next_gone = true;
        }
        if (next_closed != closed || next_gone != gone)
            && let Some(s) = app.stopping_mut()
        {
            s.closed = next_closed;
            s.gone = next_gone;
        }
        // The ordinary stop did not finish: escalate, once. Only when the deadline passed and the process is
        // still there, and the pid is the one the head holds, checked again before each signal. A force path
        // that failed is not escalated again; it is said in the farewell with the verb to run.
        if !next_gone && !forced && now >= deadline {
            app.force_stop_escalated(
                ForceWhy::DidNotStop {
                    waited_ms: deadline.saturating_sub(since),
                },
                now,
            );
            self.start_force(pid);
        }
    }
}

impl Drop for Link {
    /// No reader thread outlives the connection it was reading: replacing or dropping the receiver is what ends
    /// it, and a head that exited with a thread blocked in `read` on a socket nobody closes is a process that
    /// will not die.
    fn drop(&mut self) {
        if self.reader.is_some() {
            self.close();
        }
    }
}

/// The platform's opener for a link the person clicked: `open` on macOS, `xdg-open` on Linux. Waited for
/// rather than spawned and forgotten, since a child nobody reaps is a pid this head keeps. A box with neither
/// program is owed the sentence rather than a link that looks broken.
fn open_url(url: &str) -> Result<(), String> {
    let program = if cfg!(target_os = "macos") {
        "open"
    } else {
        "xdg-open"
    };
    match std::process::Command::new(program)
        .arg(url)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
    {
        Ok(s) if s.success() => Ok(()),
        Ok(s) => Err(format!("`{program}` refused `{url}` ({s})")),
        Err(e) => Err(format!(
            "no `{program}` on this box, so `{url}` was not opened: {e}"
        )),
    }
}

/// `letibot --restart` from the session's folder, detached: the launcher stops the daemon so that
/// its host jobs survive and starts the new one. No head is started by the launcher
/// (`LETIBOT_NO_HEAD`), and what it prints goes to a file beside the daemon's logs, since this
/// head's screen is not its terminal. `Err` is this head owning that the restart never began.
fn restart_launcher(
    launcher: std::path::PathBuf,
    workspace: &str,
    session: &str,
) -> std::process::Command {
    use std::os::unix::process::CommandExt;
    let mut cmd = std::process::Command::new(launcher);
    cmd.arg("--restart")
        .current_dir(workspace)
        .env("LETIBOT_NO_HEAD", "1")
        // The restart carries the session and its folder explicitly: a retargeted open left the
        // shell in another directory, and cwd must never decide what reopens.
        .env("LETIBOT_WORKSPACE", workspace)
        .env("LETIBOT_RESTART_SESSION", session)
        .env("LETIBOT_RESTART_WORKSPACE", workspace)
        .stdin(std::process::Stdio::null())
        .process_group(0);
    cmd
}

/// The shell launcher this head's `/restart` runs, or why there is none. Always the bash script
/// (`scripts/letibot`): the Rust `letibot` binary refuses `--restart`. The candidate beside the
/// INVOKED path wins over the canonical exe's, because an install's `bin/letibot-tui` is a symlink.
fn find_launcher() -> Result<std::path::PathBuf, String> {
    let invoked = std::env::args_os().next().map(std::path::PathBuf::from);
    let from_env = std::env::var_os("LETIBOT_LAUNCHER")
        .filter(|v| !v.is_empty())
        .map(std::path::PathBuf::from);
    let path = std::env::var_os("PATH");
    pick_launcher(
        invoked.as_deref(),
        from_env,
        path.as_deref(),
        &launcher_speaks_restart,
    )
}

/// Does this candidate answer as the shell launcher: `--help` succeeds and names `--restart`?
/// The multi-role binary's help has verbs called `restart`, never the flag, so this tells the two
/// apart without reading the file's bytes, which a script installed through a wrapper need not
/// look like.
fn launcher_speaks_restart(path: &std::path::Path) -> bool {
    use std::process::Stdio;
    let Ok(out) = std::process::Command::new(path)
        .arg("--help")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .output()
    else {
        return false;
    };
    out.status.success() && String::from_utf8_lossy(&out.stdout).contains("--restart")
}

/// The candidate order and the refusal, split from the environment so a test can hand a fake tree
/// in without changing this process's `argv` or `PATH`.
fn pick_launcher(
    invoked_as: Option<&std::path::Path>,
    from_env: Option<std::path::PathBuf>,
    path_var: Option<&std::ffi::OsStr>,
    is_launcher: &dyn Fn(&std::path::Path) -> bool,
) -> Result<std::path::PathBuf, String> {
    let mut candidates: Vec<std::path::PathBuf> = Vec::new();
    if let Some(p) = from_env {
        candidates.push(p);
    }
    if let Some(dir) = invoked_as
        .and_then(|p| p.parent())
        .filter(|d| !d.as_os_str().is_empty())
    {
        candidates.push(dir.join("letibot"));
    }
    if let Some(path_var) = path_var {
        for dir in std::env::split_paths(path_var) {
            if !dir.as_os_str().is_empty() {
                candidates.push(dir.join("letibot"));
            }
        }
    }
    let mut tried: Vec<std::path::PathBuf> = Vec::new();
    for candidate in candidates {
        if tried.contains(&candidate) {
            continue;
        }
        tried.push(candidate.clone());
        if is_launcher(&candidate) {
            return Ok(candidate);
        }
    }
    let looked = if tried.is_empty() {
        "no candidate path".to_string()
    } else {
        format!(
            "tried {}",
            tried
                .iter()
                .map(|p| p.display().to_string())
                .collect::<Vec<_>>()
                .join(", ")
        )
    };
    Err(format!(
        "no shell launcher `letibot` was found ({looked}): a `letibot` there is not the launcher \
         script - the Rust multi-role binary answers `--restart` with `no such role: --restart`. \
         Set $LETIBOT_LAUNCHER to the scripts/letibot script this head was started from"
    ))
}

fn restart_daemon(workspace: &str, session: &str) -> Result<(), String> {
    let launcher = find_launcher()?;
    let log = std::env::temp_dir().join("letibot-restart.log");
    let out = std::fs::File::create(&log).ok();
    let mut cmd = restart_launcher(launcher, workspace, session);
    match out.and_then(|f| f.try_clone().ok().map(|g| (f, g))) {
        Some((o, e)) => {
            cmd.stdout(o).stderr(e);
        }
        None => {
            cmd.stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null());
        }
    }
    match cmd.spawn() {
        Ok(mut child) => {
            // Reaped on a thread of its own, so the launcher leaves no zombie behind this head.
            std::thread::spawn(move || {
                let _ = child.wait();
            });
            Ok(())
        }
        Err(e) => Err(format!(
            "`{}` --restart could not start: {e}",
            cmd.get_program().to_string_lossy()
        )),
    }
}

/// What `/restart` hands this head's process to: the SAME program on disk - this head's own path,
/// or the launcher's `letibot-tui` beside it - attaching to the socket this head is on and resuming
/// the session it is in. A restart puts a new daemon in front of this head, so the binary talking to
/// it has to be the new one too, and the only way to be it is to `exec` it.
///
/// Nothing else is carried: no scroll, no seq. The conversation is the daemon's, and the new
/// process reads it from the `Hello` like any other attach.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RestartExec {
    /// The program to become: this head's own path, else `letibot-tui` beside it.
    pub program: std::path::PathBuf,
    /// The socket this head is attached to, which the new daemon answers on.
    pub socket: std::path::PathBuf,
    /// The session this head is in, resumed rather than left to the daemon's current one.
    pub session: String,
    /// The folder the head was wired to, when the daemon said: the new process runs there, so a
    /// relative path it is handed means the same thing.
    pub workspace: Option<std::path::PathBuf>,
}

impl RestartExec {
    /// What this head would become on this socket, in this session, in this folder.
    pub fn of(socket: &std::path::Path, session: &str, workspace: &str) -> RestartExec {
        let own = std::env::current_exe().ok();
        let program = own
            .as_ref()
            .filter(|p| p.exists())
            .cloned()
            .or_else(|| {
                own.as_ref()
                    .and_then(|p| p.parent())
                    .map(|d| d.join("letibot-tui"))
                    .filter(|p| p.exists())
            })
            .unwrap_or_else(|| std::path::PathBuf::from("letibot-tui"));
        RestartExec {
            program,
            socket: socket.to_path_buf(),
            session: session.to_string(),
            workspace: (!workspace.is_empty()).then(|| std::path::PathBuf::from(workspace)),
        }
    }

    /// The words this head becomes, `program` first: `letibot-tui --socket PATH --resume ID`.
    /// `--resume` and not `--session`, because that is the spelling that asks a LIVE daemon to
    /// switch: the session this head was in is one the new daemon has open.
    pub fn argv(&self) -> Vec<std::ffi::OsString> {
        vec![
            self.program.clone().into_os_string(),
            "--socket".into(),
            self.socket.clone().into_os_string(),
            "--resume".into(),
            self.session.clone().into(),
        ]
    }
}

/// Replace this process with the program `plan` names. A successful `exec` does not return, so the
/// `io::Error` this answers with IS the outcome that nothing was replaced - which is what the head
/// falls back from.
pub fn exec_head(plan: &RestartExec) -> std::io::Error {
    use std::os::unix::process::CommandExt;
    let argv = plan.argv();
    let mut cmd = std::process::Command::new(&argv[0]);
    cmd.args(&argv[1..]);
    if let Some(dir) = &plan.workspace {
        cmd.current_dir(dir);
    }
    cmd.exec()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `ppid` and the state char come off the LAST `)`: `/proc/<pid>/stat` puts the executable's name in
    /// parentheses as field 2, unbounded and free to contain spaces and brackets, so splitting from the left
    /// reads the wrong field for exactly the processes somebody would name that way.
    #[test]
    fn the_stat_line_is_parsed_from_the_last_bracket() {
        // A plain one: pid (comm) state ppid …
        assert_eq!(stat_state("42 (harnessd) S 7 42 42 0"), Some('S'));
        assert_eq!(stat_ppid("42 (harnessd) S 7 42 42 0"), Some(7));
        // A comm with a space, a `)`, and more parentheses inside it.
        let nasty = "9067 (my ) weird (program)) Z 1 9067 0";
        assert_eq!(stat_state(nasty), Some('Z'));
        assert_eq!(stat_ppid(nasty), Some(1));
        // Truncated or nonsense lines answer nothing rather than guessing.
        assert_eq!(stat_state("nonsense with no bracket"), None);
        assert_eq!(stat_ppid("42 (x) S"), None);
        assert_eq!(stat_ppid("42 (x) S not-a-number 1"), None);
    }

    /// `starttime` is field 22, read from the last `)` - the number the force path checks
    /// a pid against before it signals, so a pid handed on to another process is not signalled.
    #[test]
    fn the_start_time_is_field_22_and_names_one_process() {
        let line = "42 (my ) odd) S 1 42 42 0 -1 4194560 10 0 0 0 1 2 0 0 20 0 3 0 777123 0 0";
        assert_eq!(stat_starttime(line), Some(777123));
        assert_eq!(stat_starttime("42 (x) S 1"), None);
        // This process: one answer, read twice.
        let me = std::process::id() as i32;
        assert!(process_started(me).is_some());
        assert_eq!(process_started(me), process_started(me));
        assert_eq!(
            process_started(i32::MAX),
            None,
            "a pid that is not there has none"
        );
    }

    /// A zombie is gone, reproduced against a real one: the daemon had stopped and `/proc` still listed it,
    /// because it was this process's unreaped child. So this spawns a real child, lets it exit without waiting,
    /// and asks the question, which is the only test that reproduces the mechanism rather than describing it.
    #[test]
    fn an_unreaped_child_that_has_exited_is_gone() {
        use std::process::Command;
        let mut child = Command::new("true") // on PATH: `/bin/true` on Linux, `/usr/bin/true` on macOS
            .spawn()
            .expect("`true` starts");
        let pid = child.id() as i32;
        // It is ours, and the kernel says so - which is what decides which test runs.
        assert_eq!(
            parentage(pid),
            Parentage::Ours,
            "a process this test spawned is not seen as this process's child"
        );
        // It exits without being waited for. The state under test has an observation of its own -
        // the kernel lists a pid whose process is gone - so the wait is for that, not for a pause.
        let exited = || {
            #[cfg(not(target_os = "macos"))]
            {
                let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).unwrap_or_default();
                stat_state(&stat) == Some('Z')
            }
            #[cfg(target_os = "macos")]
            {
                let alive = unsafe { libc::kill(pid, 0) } == 0;
                alive && bsdinfo(pid) == Err(libc::ESRCH)
            }
        };
        assert!(
            letibot_sessionlog::testing::wait_within(std::time::Duration::from_secs(60), exited),
            "the child never became an unreaped exit"
        );
        // It is a zombie, and `/proc` says so - the observation the old test read as
        // `alive`. Asserted directly, so this test fails loudly rather than silently turning
        // into a test of something else if the timing below ever changes.
        #[cfg(not(target_os = "macos"))]
        {
            let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).unwrap_or_default();
            assert_eq!(
                stat_state(&stat),
                Some('Z'),
                "the child exited but is not a zombie — this test is not testing what it says: {stat:?}"
            );
        }
        // macOS will not describe a zombie, so the same fact is read as "the kernel still
        // has the pid (`kill 0` succeeds) and libproc says `ESRCH`".
        #[cfg(target_os = "macos")]
        assert!(
            unsafe { libc::kill(pid, 0) } == 0 && bsdinfo(pid) == Err(libc::ESRCH),
            "the child exited but is not a zombie — this test is not testing what it says"
        );
        // And the answer is GONE, which the old `fs::metadata` could not give: the
        // directory is there for a zombie.
        assert_eq!(
            process_gone(pid),
            Some(true),
            "an exited child was reported as still running, which is the defect"
        );
        // And the reap really happened: a second ask finds no `/proc` entry at all, because
        // this process has now collected it.
        assert_eq!(process_gone(pid), Some(true));
        let _ = child.wait();
    }

    /// A live child is still there - the negative, without which the test above would pass
    /// on a function that answered `gone` to everything.
    #[test]
    fn a_running_child_is_not_gone() {
        use std::process::Command;
        let mut child = Command::new("/bin/sleep")
            .arg("5")
            .spawn()
            .expect("`/bin/sleep` starts");
        let pid = child.id() as i32;
        assert_eq!(parentage(pid), Parentage::Ours);
        assert_eq!(
            process_gone(pid),
            Some(false),
            "a running child read as gone"
        );
        // And asking did not kill it - `WNOHANG` returns without waiting, and a version
        // that blocked here would hang the turn for five seconds while looking healthy.
        assert_eq!(process_gone(pid), Some(false));
        let _ = child.kill();
        let _ = child.wait();
        assert_eq!(
            process_gone(pid),
            Some(true),
            "a killed child is gone once reaped"
        );
    }

    /// A process this head is not the parent of is answered by `/proc`, and a pid that never
    /// existed is gone. The second is the wrapper's own case, and it must not have been
    /// broken by routeing the child case through `waitpid`.
    #[test]
    fn a_pid_that_is_not_this_processs_child_is_answered_from_proc() {
        // PID 1 is nobody's child, so this takes the `/proc` path - and it is running, so
        // the answer is *not gone*.
        assert_eq!(parentage(1), Parentage::NotOurs);
        assert_eq!(process_gone(1), Some(false), "init read as gone");
        // A pid that cannot exist: `i32::MAX` is above every `pid_max` on Linux, so this asks about a process
        // that was never there, which is what `letibot --stop` saw a moment after the head exited. On macOS the
        // pid goes to `waitpid` first, so only the answer is shared.
        #[cfg(not(target_os = "macos"))]
        assert_eq!(parentage(i32::MAX), Parentage::NotOurs);
        assert_eq!(process_gone(i32::MAX), Some(true), "an absent pid is gone");
    }

    /// `/restart` hands this process to the head ON DISK, and what it becomes is decided here: the
    /// program is this head's own path (a `/restart` exists to pick up a new build of it), and the
    /// argv names the socket this head is on and the session it is in, in the folder the daemon
    /// wired it to. Pinned as words, because the process on the other side of a successful `exec`
    /// never comes back to be asked.
    #[test]
    fn the_restart_exec_names_the_socket_the_session_and_the_folder() {
        let plan = RestartExec::of(
            std::path::Path::new("/run/user/1000/letibot/abc.sock"),
            "s-1791",
            "/work/arangodb",
        );
        assert_eq!(
            plan.program,
            std::env::current_exe().expect("this test knows what it is"),
            "the new head is the binary at this head's own path"
        );
        assert_eq!(
            plan.argv()[1..],
            [
                std::ffi::OsString::from("--socket"),
                "/run/user/1000/letibot/abc.sock".into(),
                "--resume".into(),
                "s-1791".into(),
            ],
            "the socket and the session, and nothing else"
        );
        assert_eq!(
            plan.workspace.as_deref(),
            Some(std::path::Path::new("/work/arangodb")),
            "the folder the head was wired to, so a relative path means what it did"
        );
        // A head the daemon has told no folder runs where it is: an empty workspace is not a path.
        let bare = RestartExec::of(std::path::Path::new("/x.sock"), "s-1", "");
        assert_eq!(bare.workspace, None);
        assert_eq!(
            bare.argv()[3..],
            [std::ffi::OsString::from("--resume"), "s-1".into()]
        );
    }

    /// An `exec` that cannot happen says so and replaces nothing. This is the whole of the head's
    /// fallback: the sentence it draws is `App::restart_fell_back`, and it is reachable only because
    /// a failed `exec` RETURNS.
    #[test]
    fn an_exec_that_cannot_happen_says_why_and_replaces_nothing() {
        let plan = RestartExec {
            program: std::path::PathBuf::from("/nonexistent/letibot-tui"),
            socket: std::path::PathBuf::from("/run/x.sock"),
            session: "s-1".into(),
            workspace: None,
        };
        let err = exec_head(&plan);
        assert_eq!(
            err.kind(),
            std::io::ErrorKind::NotFound,
            "nothing was replaced, and the reason is the one the head says: {err}"
        );
    }

    /// The `/restart` launcher call carries the session and its folder explicitly, so a head
    /// opened from another cwd (a retargeted open) cannot restart the wrong folder.
    #[test]
    fn a_restart_command_names_the_session_and_its_folder() {
        let cmd = restart_launcher(std::path::PathBuf::from("/x/letibot"), "/work/b", "s-b");
        assert_eq!(cmd.get_args().collect::<Vec<_>>(), ["--restart"]);
        assert_eq!(
            cmd.get_current_dir(),
            Some(std::path::Path::new("/work/b")),
            "the launched folder is the session's"
        );
        let env = |key: &str| {
            cmd.get_envs()
                .find(|(k, _)| *k == key)
                .and_then(|(_, v)| v)
                .map(|v| v.to_string_lossy().into_owned())
        };
        assert_eq!(env("LETIBOT_RESTART_SESSION").as_deref(), Some("s-b"));
        assert_eq!(env("LETIBOT_RESTART_WORKSPACE").as_deref(), Some("/work/b"));
        assert_eq!(env("LETIBOT_WORKSPACE").as_deref(), Some("/work/b"));
        assert_eq!(env("LETIBOT_NO_HEAD").as_deref(), Some("1"));
    }

    /// The fake tree: `bin/letibot` is the launcher script, `bin/letibot-tui` a symlink into a
    /// build directory whose own `letibot` is the Rust multi-role binary (it answers `--help`
    /// without `--restart`). Returns `(root, bin_launcher, rust_binary, invoked)`, and the test
    /// removes `root`. This is the install the operator had: `/proc/self/exe` is the build's
    /// `letibot-tui`, so the old resolution ran the Rust binary beside it.
    #[cfg(unix)]
    fn launcher_tree(
        tag: &str,
    ) -> (
        std::path::PathBuf,
        std::path::PathBuf,
        std::path::PathBuf,
        std::path::PathBuf,
    ) {
        let root =
            std::env::temp_dir().join(format!("letibot-launcher-{}-{tag}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let bin = root.join("bin");
        let target = root.join("target");
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::create_dir_all(&target).unwrap();
        // Each of these is exec'd by `launcher_speaks_restart`, which is the code under test, so the
        // stubs are installed execable before the call rather than raced with it.
        let script = |path: &std::path::Path, body: &str| {
            letibot_tools::testing::write_stub(path, body);
        };
        let launcher = bin.join("letibot");
        script(
            &launcher,
            "#!/bin/sh\nif [ \"${1:-}\" = --help ]; then\n  echo '  letibot --restart           restart it on a new build'\n  exit 0\nfi\nexit 0\n",
        );
        let rust_bin = target.join("letibot");
        script(
            &rust_bin,
            "#!/bin/sh\necho 'letibot 0.6.0 — one binary, several roles'\necho '  browser [VERB]  install, start, stop, restart'\nexit 0\n",
        );
        script(&target.join("letibot-tui"), "#!/bin/sh\nexit 0\n");
        std::os::unix::fs::symlink(target.join("letibot-tui"), bin.join("letibot-tui")).unwrap();
        (root, launcher, rust_bin, bin.join("letibot-tui"))
    }

    /// A head invoked as `bin/letibot-tui`, a symlink into `target/`, picks `bin/letibot` (the
    /// launcher script) over `target/letibot` (the Rust binary beside the canonical exe), and the
    /// verification is what tells them apart.
    #[cfg(unix)]
    #[test]
    fn the_launcher_beside_the_invoked_path_beats_the_binary_beside_the_canonical_exe() {
        let (root, launcher, rust_bin, invoked) = launcher_tree("symlink");
        // The test's own premise: the exe resolves into the target directory, where `letibot` is
        // the multi-role binary the old resolution ran.
        assert_eq!(
            std::fs::canonicalize(&invoked).unwrap(),
            std::fs::canonicalize(root.join("target/letibot-tui")).unwrap()
        );
        assert!(
            std::fs::canonicalize(&invoked)
                .unwrap()
                .parent()
                .unwrap()
                .join("letibot")
                == rust_bin
        );
        assert!(
            launcher_speaks_restart(&launcher),
            "the script answers --help with --restart"
        );
        assert!(
            !launcher_speaks_restart(&rust_bin),
            "the multi-role binary does not know --restart"
        );
        let path = std::env::join_paths([root.join("target")]).unwrap();
        let got = pick_launcher(Some(&invoked), None, Some(&path), &launcher_speaks_restart)
            .expect("the script beside the invoked path is the launcher");
        assert_eq!(
            got, launcher,
            "not the Rust binary beside the canonical exe"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    /// `$LETIBOT_LAUNCHER` is the launcher's own answer (the script exports it before it execs
    /// the head), and it wins over a candidate beside `argv[0]` or on PATH.
    #[cfg(unix)]
    #[test]
    fn the_env_launcher_is_preferred_and_a_binary_is_never_it() {
        let (root, launcher, rust_bin, invoked) = launcher_tree("env");
        let path = std::env::join_paths([root.join("target")]).unwrap();
        let got = pick_launcher(
            Some(&rust_bin),
            Some(launcher.clone()),
            Some(&path),
            &launcher_speaks_restart,
        )
        .expect("$LETIBOT_LAUNCHER is the launcher");
        assert_eq!(got, launcher, "$LETIBOT_LAUNCHER wins");
        // Without the env: the sibling of the invoked path is the Rust binary, so the PATH's
        // script is the one that answers, not the binary.
        let bin_path = std::env::join_paths([root.join("bin")]).unwrap();
        let got = pick_launcher(
            Some(&root.join("target/letibot-tui")),
            None,
            Some(&bin_path),
            &launcher_speaks_restart,
        )
        .expect("the PATH's script");
        assert_eq!(got, root.join("bin/letibot"), "the PATH's script");
        // And with only the binary anywhere, there is no launcher: the head says exactly that
        // rather than handing the Rust binary `--restart`.
        let err = pick_launcher(Some(&invoked), None, Some(&path), &launcher_speaks_restart);
        // This tree HAS `bin/letibot`, so it is found here; the refusal is the sibling-only tree.
        assert_eq!(err.unwrap(), root.join("bin/letibot"));
        let err = pick_launcher(
            Some(&root.join("target/letibot-tui")),
            None,
            Some(&path),
            &launcher_speaks_restart,
        )
        .expect_err("only the Rust binary is here");
        assert!(err.contains("no shell launcher"), "{err}");
        assert!(err.contains("LETIBOT_LAUNCHER"), "{err}");
        let _ = std::fs::remove_dir_all(&root);
    }
}
