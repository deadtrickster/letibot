//! The head server: a Unix socket per folder, mode 0600, filesystem permissions as the whole
//! auth. One connection per head; every frame answers one connection or is fanned out by the
//! hub. The protocol version is compared here before a head is seated.

use std::io;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;

use crate::SessionEvent;
use crate::hub::{CommandKind, Delivery, Hub, Reply};
use crate::origin::SessionOrigin;
use crate::protocol::{
    ClientFrame, HEAD_RUN_TOOLS, PROTOCOL_VERSION, PeekShape, REJECT_NOT_IN_STORE,
    REJECT_UNKNOWN_SESSION, ServerFrame,
};
use crate::registry::{Registry, SessionWiring};
use crate::wire::{FrameReader, FrameWriter, MAX_DAEMON_FRAME_BYTES, WireError};

/// Answer a `Settings` request: `rows` is called under the lock that writes the frame. The
/// pump and this answer both write rows, so a read outside the lock could land after a newer
/// row set and leave the head on old rows.
fn answer_settings<W: std::io::Write, F: FnOnce() -> Vec<crate::protocol::SettingRow>>(
    writer: &Mutex<FrameWriter<W>>,
    rows: F,
) -> Result<(), WireError> {
    let mut w = writer.lock().unwrap();
    w.write(&ServerFrame::Settings { rows: rows() })
}

/// The default socket path. Falls back to `/tmp` when `XDG_RUNTIME_DIR` is unset, which
/// is the case in a bare test environment.
pub fn default_socket_path() -> PathBuf {
    match std::env::var_os("XDG_RUNTIME_DIR") {
        Some(d) => PathBuf::from(d).join("harnessd.sock"),
        None => PathBuf::from(format!("/tmp/harnessd-{}.sock", libc_getuid())),
    }
}

/// The socket beside the heads' one: `$KEY.sock` -> `$KEY-peer.sock`. Every command and every
/// peer is given this one, so the socket a person's head attaches to is reached by nothing else.
pub fn peer_socket_path(head: &Path) -> PathBuf {
    let stem = head
        .file_stem()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| "harnessd".into());
    head.with_file_name(format!("{stem}-peer.sock"))
}

/// The socket that serves the password ask and nothing else: `$KEY.sock` -> `$KEY-ask.sock`.
///
/// It exists for the machine on the other end of an `ssh -R` forward (a session whose tools run
/// on a host): a forwarded connection arrives from a process this daemon cannot claim as its own
/// tree, so it must not be able to reach the seats the visible socket's own peers reach. The
/// frame it accepts is `Askpass`, it holds no seat, and every other frame is refused by name.
pub fn askpass_socket_path(head: &Path) -> PathBuf {
    let stem = head
        .file_stem()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| "harnessd".into());
    head.with_file_name(format!("{stem}-ask.sock"))
}

fn libc_getuid() -> u32 {
    // No `libc` dependency in a crate that otherwise has none: `getuid` is in the C library
    // every target links, and declaring it works on Linux and macOS alike. The uid only
    // keeps two users' `/tmp` fallback sockets apart.
    // SAFETY: the declaration matches the C library's `uid_t getuid(void)`.
    unsafe extern "C" {
        fn getuid() -> u32;
    }
    // SAFETY: getuid cannot fail.
    unsafe { getuid() }
}

/// A running server. Dropping it does not stop the session: see
/// [`ServerHandle::shutdown`].
pub struct ServerHandle {
    path: PathBuf,
    registry: Arc<Registry>,
    accept: Option<JoinHandle<()>>,
    /// (dev, ino) of the socket this daemon bound, so going away removes its own file and
    /// never whatever is at that path by then. See [`unlink_if_ours`].
    socket_id: Option<(u64, u64)>,
    /// The visible socket beside it, which serves peers and the password ask and no operator
    /// door: a command is given this one, so the heads' socket is reached by nothing else.
    visible: Option<PathBuf>,
    visible_id: Option<(u64, u64)>,
    visible_accept: Option<JoinHandle<()>>,
    /// The password-ask-only socket, which an `ssh -R` forward reaches: no seat, one frame.
    askpass: Option<PathBuf>,
    askpass_id: Option<(u64, u64)>,
    askpass_accept: Option<JoinHandle<()>>,
    /// The claim on this folder, held for the process's life. Dropped LAST (declaration
    /// order), after the socket file is gone, so no daemon can slip in between.
    claim: Option<FolderClaim>,
}

/// The lock that says a folder has a daemon, because a filename cannot: a stopping daemon
/// unlinks the socket file while a new one binds, so the file is not the fact.
struct FolderClaim {
    /// Held, never read: the lock lives in this open file description and dropping it
    /// releases the claim. The `_` prefix tells the compiler the absent reader is the design.
    _file: std::fs::File,
    path: PathBuf,
}

impl FolderClaim {
    /// The lock file that belongs beside a socket: `$KEY.sock` -> `$KEY.lock`.
    fn path_for(socket: &Path) -> PathBuf {
        socket.with_extension("lock")
    }

    /// Take the claim, or say who has it.
    fn take(socket: &Path) -> Result<FolderClaim, ClaimRefusal> {
        let path = Self::path_for(socket);
        let file = match std::fs::OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(false)
            .open(&path)
        {
            Ok(f) => f,
            Err(e) => return Err(ClaimRefusal::Unavailable { why: e.to_string() }),
        };
        match file.try_lock() {
            Ok(()) => {}
            Err(std::fs::TryLockError::WouldBlock) => {
                return Err(ClaimRefusal::Live {
                    pid: Self::holder_pid(&path),
                });
            }
            // Not a held lock but a filesystem that cannot lock at all: said out loud and
            // fallen back on, because refusing to start a daemon is worse than failing to
            // catch a second one, and silence here is the failure mode itself.
            Err(std::fs::TryLockError::Error(e)) => {
                return Err(ClaimRefusal::Unavailable { why: e.to_string() });
            }
        }
        // Our pid inside it so a refusal can name somebody. Not the source of truth - the
        // lock is - but a refusal that only says a daemon is live is one nobody can act on.
        if let Err(e) = Self::write_pid(&file) {
            eprintln!(
                "could not write the claiming pid into {}: {e}. The claim itself is held, so \
                 a second daemon is still refused; only the line naming it will be empty.",
                path.display()
            );
        }
        // The claim is a fact about a folder, not a secret; 0600 keeps it the same as the
        // socket beside it and keeps another user's stray files out of the way.
        let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
        Ok(FolderClaim { _file: file, path })
    }

    fn write_pid(file: &std::fs::File) -> io::Result<()> {
        use std::io::{Seek, SeekFrom, Write};
        let mut f = file;
        f.set_len(0)?;
        f.seek(SeekFrom::Start(0))?;
        writeln!(f, "{}", std::process::id())?;
        f.flush()
    }

    /// The pid the holder wrote, or `None` when the file is empty - a holder that took the
    /// lock and died between the lock and the write, which the caller words as unknown
    /// rather than inventing a number.
    fn holder_pid(path: &Path) -> Option<u32> {
        std::fs::read_to_string(path)
            .ok()
            .and_then(|s| s.trim().parse().ok())
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

/// Why a claim was not taken: somebody else is serving this folder, or the filesystem
/// cannot hold the claim at all.
enum ClaimRefusal {
    /// Somebody else is serving this folder, and here is who.
    Live { pid: Option<u32> },
    /// This filesystem cannot hold the claim (no writable directory, an exotic mount). The
    /// caller falls back to the socket-file probe.
    Unavailable { why: String },
}

/// Remove a socket file only if the path still names OUR socket. The path is shared state, so
/// a plain removal deletes the socket of the daemon that replaced this one.
fn unlink_if_ours(path: &Path, id: (u64, u64)) {
    match std::fs::metadata(path) {
        Ok(m) if (m.dev(), m.ino()) == id => {
            let _ = std::fs::remove_file(path);
        }
        // Somebody else's socket is at our path now. It is not ours to remove.
        Ok(_) => {}
        // Already gone. `ENOENT` on a removal that has nothing to do is the ordinary case.
        Err(_) => {}
    }
}

/// How long the orderly stop waits for an accept loop to leave: the bell is already closed and
/// every loop polls it, so this bounds a thread that wedged for its own reason. A daemon that
/// cannot be stopped is worse than one thread left behind at exit.
const ACCEPT_EXIT_GRACE: std::time::Duration = std::time::Duration::from_secs(5);

/// `join` with a deadline: the thread is left to end on its own when it outlives the grace.
fn join_within(handle: std::thread::JoinHandle<()>, within: std::time::Duration) {
    let began = std::time::Instant::now();
    while !handle.is_finished() && began.elapsed() < within {
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    if handle.is_finished() {
        let _ = handle.join();
    }
}

impl ServerHandle {
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Where this daemon's claim lives, for a caller that wants to say so - the launcher
    /// names it in the refusal it prints when a socket file has gone missing under a live
    /// daemon, which is the state a person has to clean up by hand.
    pub fn claim_path(&self) -> Option<&Path> {
        self.claim.as_ref().map(FolderClaim::path)
    }

    pub fn registry(&self) -> &Arc<Registry> {
        &self.registry
    }

    /// The session a bare attach lands on. `None` for a registry with nothing in it, which is
    /// a daemon that has not opened one yet - not an error, and not a reason to invent one.
    pub fn default_hub(&self) -> Option<Arc<Hub>> {
        self.registry.resolve("")
    }

    /// Stop accepting, wake every head with `Closed`, remove the socket.
    ///
    /// A daemon shutdown is an abort, as against a head detaching, which is not.
    pub fn shutdown(mut self) {
        self.registry.close();
        // Unblock the accept loops by connecting to them once. Both poll, and this makes the
        // heads' one wake now rather than at its next tick.
        let _ = UnixStream::connect(&self.path);
        if let Some(v) = self.visible.clone() {
            let _ = UnixStream::connect(&v);
        }
        if let Some(a) = self.askpass.clone() {
            let _ = UnixStream::connect(&a);
        }
        if let Some(h) = self.accept.take() {
            join_within(h, ACCEPT_EXIT_GRACE);
        }
        if let Some(h) = self.visible_accept.take() {
            join_within(h, ACCEPT_EXIT_GRACE);
        }
        if let Some(h) = self.askpass_accept.take() {
            join_within(h, ACCEPT_EXIT_GRACE);
        }
        // Our own files, and only ours - see [`unlink_if_ours`]. The accept threads remove them
        // when they end too, and removing one twice is an ignored `ENOENT`.
        if let Some(id) = self.socket_id {
            unlink_if_ours(&self.path, id);
        }
        if let (Some(v), Some(id)) = (self.visible.as_ref(), self.visible_id) {
            unlink_if_ours(v, id);
        }
        if let (Some(a), Some(id)) = (self.askpass.as_ref(), self.askpass_id) {
            unlink_if_ours(a, id);
        }
        // `self.claim` is dropped here, last, after the paths are clear: the lock is released
        // only once this daemon's sockets are gone, so a start that slots in behind us cannot
        // have its file removed by us on the way out.
    }
}

impl Drop for ServerHandle {
    fn drop(&mut self) {
        // Best effort only. An abandoned handle leaves the socket, which is recoverable; taking
        // the session down on a drop would not be.
        if let Some(id) = self.socket_id {
            unlink_if_ours(&self.path, id);
        }
        if let (Some(v), Some(id)) = (self.visible.as_ref(), self.visible_id) {
            unlink_if_ours(v, id);
        }
        if let (Some(a), Some(id)) = (self.askpass.as_ref(), self.askpass_id) {
            unlink_if_ours(a, id);
        }
    }
}

/// `EMFILE` and `ENFILE`. Named here rather than pulled from `libc`, which this
/// crate does not depend on, for two integers that are stable on Linux.
const EMFILE: i32 = 24;
const ENFILE: i32 = 23;

/// Can this `accept` error be retried? `ConnectionAborted` is a client that went away between
/// `connect` and `accept`, which is ordinary.
fn is_transient(e: &io::Error) -> bool {
    matches!(
        e.kind(),
        io::ErrorKind::ConnectionAborted
            | io::ErrorKind::Interrupted
            | io::ErrorKind::WouldBlock
            | io::ErrorKind::TimedOut
    ) || matches!(e.raw_os_error(), Some(EMFILE) | Some(ENFILE))
}

/// The sentence the daemon puts on the frame the `askpass` helper reads, saying nobody gave a
/// password, and why not.
fn no_password_sentence(heads: usize) -> String {
    if heads == 0 {
        "no head was attached to this session, so no card could reach anybody".to_string()
    } else {
        format!(
            "a head was attached and nothing was answered before the deadline ({heads} attached)"
        )
    }
}

/// How many live ids a refusal names before it counts the rest. Ten is what a person reads in a
/// one-line error; the list itself is one `Sessions` frame away.
const REFUSAL_NAMES: usize = 10;

/// Why an attach landed on no session. Only what this daemon holds live is named: `list()` merges
/// the store's index, which is every project's, and the head asked this daemon.
fn refusal_for(session_id: &str, live: &[String]) -> String {
    if live.is_empty() {
        return format!("{REJECT_UNKNOWN_SESSION}: this daemon holds none live");
    }
    let named: Vec<&str> = live
        .iter()
        .take(REFUSAL_NAMES)
        .map(String::as_str)
        .collect();
    let more = live.len() - named.len();
    let rest = if more == 0 {
        String::new()
    } else {
        format!(", and {more} more")
    };
    format!(
        "{REJECT_UNKNOWN_SESSION} {session_id:?}; it holds {}{rest}",
        named.join(", ")
    )
}

/// Serve one connection on the askpass-only socket: the password ask, and nothing else.
///
/// The forward from a remote host is the reason this socket exists, and it is the reason the
/// door is this narrow. The connection arrives from a process this daemon cannot claim as its own
/// tree (the ssh client's forward), so the visible socket's rule - *a peer from inside the tree
/// gets the password ask* - cannot classify it. Here there is nothing to classify: the frame
/// `Askpass` is answered, every other frame is refused by name, and no seat, snapshot, event or
/// vote is ever handed out.
fn serve_askpass_on(registry: Arc<Registry>, stream: UnixStream) -> Result<(), WireError> {
    let mut reader = FrameReader::with_limit(stream.try_clone()?, MAX_DAEMON_FRAME_BYTES);
    let mut writer = FrameWriter::new(stream);
    loop {
        match reader.read::<ClientFrame>() {
            Ok(ClientFrame::Askpass {
                prompt,
                command,
                for_what,
                key,
                keep_ms,
                host,
                session,
            }) => {
                // A session is NAMED here, because this connection holds none. The ask is
                // scoped to that session's tree, and a session this daemon does not hold is a
                // refusal rather than a guess at the default one.
                let hub = registry.get(&session);
                let Some(hub) = hub else {
                    writer.write(&ServerFrame::Secret {
                        secret: None,
                        why: Some(format!(
                            "this daemon holds no session {session:?}: the askpass socket asks \
                             in the session the caller names, and nothing was shown"
                        )),
                    })?;
                    return Ok(());
                };
                const PATIENCE: std::time::Duration = std::time::Duration::from_secs(120);
                let want = crate::vault::SecretWant {
                    prompt,
                    command,
                    for_what,
                    key,
                    keep: keep_ms.map(std::time::Duration::from_millis),
                    host,
                };
                let heads = hub.attached_heads();
                let (secret, why) = match crate::vault::obtain(&registry, &hub, want, PATIENCE) {
                    crate::vault::Answered::Value(v) => (Some(v), None),
                    crate::vault::Answered::Refused => (
                        None,
                        Some("a head was shown the card and the person declined it".to_string()),
                    ),
                    crate::vault::Answered::TimedOut => (None, Some(no_password_sentence(heads))),
                };
                writer.write(&ServerFrame::Secret { secret, why })?;
            }
            // A head going away says nothing.
            Err(WireError::Eof) => return Ok(()),
            Ok(_) => {
                let reason =
                    ("this socket serves the password ask and nothing else, and the frame this \
                     connection sent is not one. A session's commands reach the daemon on its \
                     visible socket; this one is opened only so a program on another machine \
                     can raise a card.")
                        .to_string();
                writer.write(&ServerFrame::Bye { reason })?;
                return Ok(());
            }
            Err(e) => {
                let reason = format!(
                    "this connection sent a frame this daemon could not read ({e}). This \
                     daemon speaks protocol {PROTOCOL_VERSION}."
                );
                let _ = writer.write(&ServerFrame::Bye { reason });
                return Err(e);
            }
        }
    }
}

/// Answer a pre-attach [`ClientFrame::SessionBriefs`] and end the connection: what this daemon
/// holds, exactly as an attach's `Hello` carries it, with this daemon's protocol so a reader can
/// call out a build that has been replaced. Nothing is seated, so the session's head count does not
/// move (which is what decides a session's interactive priority and its idle clock), no snapshot is
/// built, and no attach is recorded as an operator's act. The two refusals are the ones an attach
/// makes of the same read: a connection out of a tool tree is not a head, and neither is one on the
/// visible socket.
fn answer_session_briefs(
    registry: Arc<Registry>,
    writer: Arc<Mutex<FrameWriter<UnixStream>>>,
    peer: crate::peer::Peer,
    door: crate::peer::Role,
) -> Result<(), WireError> {
    let refused = if peer.inside {
        Some(
            "reading the session list without a seat is a head's act, and this connection came \
             from inside a session's tool tree"
                .to_string(),
        )
    } else if !door.is_operator() {
        Some(
            "reading the session list without a seat is a head's act, and this connection is on \
             the visible socket: only a head on the daemon's own socket has it"
                .to_string(),
        )
    } else {
        None
    };
    if let Some(reason) = refused {
        return writer.lock().unwrap().write(&ServerFrame::Bye { reason });
    }
    writer.lock().unwrap().write(&ServerFrame::SessionBriefs {
        sessions: registry.list(),
        protocol_version: PROTOCOL_VERSION,
    })
}

/// Serve a connection to a daemon that holds no live session. It has no seat: there is no hub to
/// be a head in, so it gets no backlog, no pump and no vote, and the only frames it may send are
/// the ones a sessionless daemon can answer - make a session, list them, stop the daemon, detach.
/// A head's socket still belongs to its session from frame one; this one is not a head's socket,
/// and everything else is refused by name rather than done.
fn control_seat(
    registry: Arc<Registry>,
    mut reader: FrameReader<UnixStream>,
    writer: Arc<Mutex<FrameWriter<UnixStream>>>,
    kind: String,
    identity: String,
) -> Result<(), WireError> {
    eprintln!(
        "head {identity:?} (kind {kind:?}) attached to a daemon holding no live session: serving \
         the bare attach as a control seat so it can make one (R178)"
    );
    writer.lock().unwrap().write(&ServerFrame::Hello {
        protocol_version: PROTOCOL_VERSION,
        // No session and no head: a head id names a seat inside some session's hub.
        session_id: String::new(),
        head_id: String::new(),
        dropped: 0,
        snapshot: None,
        resumed_from: None,
        scrubbed: Default::default(),
        // There is no session to copy the wiring from, and a session made here is opened by the
        // daemon from its own command line: the head's tree is the one fact the frame brings.
        wiring: SessionWiring::default(),
        sessions: registry.list(),
    })?;
    loop {
        let answer = match reader.read::<ClientFrame>() {
            Ok(ClientFrame::Detach) => return Ok(()),
            Ok(ClientFrame::ListSessions) => ServerFrame::Sessions {
                sessions: registry.list(),
                current: String::new(),
                created: None,
                archived: registry.list_archived(),
            },
            Ok(ClientFrame::NewSession {
                client_request_id,
                title,
                workspace,
                id,
                parent_session_id,
            }) => {
                let id = match named_id(id, &registry) {
                    Ok(id) => id,
                    Err(why) => {
                        writer.lock().unwrap().write(&ServerFrame::Rejected {
                            client_request_id,
                            reason: why,
                            expected_seq: 0,
                            actual_seq: 0,
                        })?;
                        continue;
                    }
                };
                // A name a person typed is refused HERE, before the session exists, so the head
                // that asked reads why instead of a row that comes back unnamed a turn later. A
                // derived name (a package's, a bridge's) is the caller's to dash before it asks.
                if let Err(why) = registry.name_ok(&id, &workspace, &title) {
                    writer.lock().unwrap().write(&ServerFrame::Rejected {
                        client_request_id,
                        reason: why,
                        expected_seq: 0,
                        actual_seq: 0,
                    })?;
                    continue;
                }
                let wiring = SessionWiring {
                    workspace,
                    ..SessionWiring::default()
                };
                // WHO ASKED, as on a seated connection: a session's own row cannot say. And that
                // is the session this one is under, when the head named it.
                match registry.create_as(
                    &id,
                    title,
                    wiring,
                    parent_session_id,
                    SessionOrigin::of_opener(&kind, &identity),
                ) {
                    Ok(_) => ServerFrame::Sessions {
                        sessions: registry.list(),
                        current: String::new(),
                        created: Some(id),
                        archived: registry.list_archived(),
                    },
                    Err(e) => ServerFrame::Rejected {
                        client_request_id,
                        reason: e.to_string(),
                        expected_seq: 0,
                        actual_seq: 0,
                    },
                }
            }
            // The daemon's own stop: an act on the PROCESS, which therefore needs no session to
            // act in. The caller that needs it is a launcher moving this folder onto a build that
            // has since been installed, and the daemon it must stop is exactly this one - up, and
            // holding nothing, so reachable only over a control seat.
            Ok(ClientFrame::Stop {
                client_request_id,
                expected_seq: _,
                who,
            }) => {
                eprintln!(
                    "  head {identity:?} asked this daemon, holding no live session, to stop \
                     (on the word of {who:?})"
                );
                writer.lock().unwrap().write(&ServerFrame::Accepted {
                    client_request_id,
                    seq: 0,
                    note: crate::protocol::NOTE_STOPPING.into(),
                })?;
                // Acked before the close, as on a seated connection: after it there is no socket
                // left to ack on, and a head waiting for one would wait for ever.
                registry.close();
                return Ok(());
            }
            Ok(frame) => {
                let (client_request_id, expected_seq) = crate::peer::request_of(&frame);
                ServerFrame::Rejected {
                    client_request_id,
                    reason: "this connection holds no session: the daemon holds none live, so \
                             there is nothing here to act on. Ask for a new session, list them, \
                             or detach and attach again naming one"
                        .to_string(),
                    expected_seq,
                    actual_seq: 0,
                }
            }
            // A head going away says nothing; a frame that cannot be read is said before it goes,
            // exactly as on a seated connection.
            Err(WireError::Eof) => return Ok(()),
            Err(e) => {
                let reason = format!(
                    "this connection sent a frame this daemon could not read ({e}). This daemon \
                     speaks protocol {PROTOCOL_VERSION}; a head built against a newer one will do \
                     this on the first frame the two do not share."
                );
                if let Ok(mut w) = writer.lock() {
                    let _ = w.write(&ServerFrame::Bye { reason });
                }
                return Err(e);
            }
        };
        writer.lock().unwrap().write(&answer)?;
    }
}

#[cfg(test)]
mod settings_answer_tests {
    use super::*;

    /// The rows are read under the lock that writes them. The pump and this answer both reach one
    /// socket, so a read outside the lock could be written after a newer row set. The seam is the
    /// closure, so the order is assertable without a race.
    #[test]
    fn a_settings_answer_reads_its_rows_under_the_lock_that_writes_them() {
        let writer = Mutex::new(FrameWriter::new(Vec::<u8>::new()));
        let read = || {
            assert!(
                writer.try_lock().is_err(),
                "the rows were read with the writer unlocked, so a pushed frame could land \
                 between the read and the write and the head would keep the old rows"
            );
            Vec::new()
        };
        answer_settings(&writer, read).expect("the answer is written");
    }
}

#[cfg(test)]
mod no_password_tests {
    use super::no_password_sentence;

    /// The two silences are two sentences, and neither claims a person refused: no head attached
    /// is a bug, and a head that closed the card is a refusal.
    #[test]
    fn no_password_says_which_silence_it_was() {
        let nobody = no_password_sentence(0);
        let nobody_answered = no_password_sentence(2);
        assert!(nobody.contains("no head was attached"), "{nobody}");
        assert!(!nobody.contains("deadline"), "{nobody}");
        assert!(nobody_answered.contains("attached"), "{nobody_answered}");
        assert!(nobody_answered.contains("deadline"), "{nobody_answered}");
        assert_ne!(nobody, nobody_answered);
        for s in [&nobody, &nobody_answered] {
            assert!(
                !s.contains("refused"),
                "a refusal is a decision and has its own sentence: {s}"
            );
        }
    }
}

/// Bind and start accepting for a single session: most of the workspace has one hub and does
/// not want to know about a registry.
pub fn serve(hub: Arc<Hub>, path: impl AsRef<Path>) -> io::Result<ServerHandle> {
    serve_registry(Registry::of(hub), path)
}

/// The most bytes one `FetchRow` may return, whatever the head asked for: the cap is the
/// daemon's, because the memory is the daemon's.
pub const MAX_FETCH_ROW: usize = 64 * 1024;

/// The most rows one `FetchRows` may answer, whatever the head asked for: a page is a screen or
/// two of scrollback, and the cap is the daemon's because the rows are read in the daemon.
pub const MAX_FETCH_ROWS: usize = 256;

/// The most bytes of row text one `FetchRows` may answer, whatever the head asked for - the same
/// reason [`MAX_FETCH_ROW`] has one, one frame up: a page of 256 rows of a megabyte each is a
/// quarter-gigabyte frame, and the memory it is built in is the daemon's.
pub const MAX_FETCH_BYTES: usize = 1024 * 1024;

/// The most hits one `Search` may answer, whatever the head asked for. The scan itself is bounded
/// by the store (`ROWS_SCAN_MAX` there); this bound is the frame's, and a result list a person
/// reads is smaller than a screenful of rows.
pub const SEARCH_HITS_MAX: usize = 60;

/// The nearest character boundary at or below `at`, for slicing a body: a byte window can land
/// inside a multi-byte character.
fn clamp_char(s: &str, at: usize) -> usize {
    let mut at = at.min(s.len());
    while at > 0 && !s.is_char_boundary(at) {
        at -= 1;
    }
    at
}

/// Bind and start accepting for every session in `registry`. The daemon is this process, so a
/// connection from inside this process's tree is a tool call.
pub fn serve_registry(registry: Arc<Registry>, path: impl AsRef<Path>) -> io::Result<ServerHandle> {
    serve_registry_rooted(registry, path, std::process::id() as i32)
}

/// As [`serve_registry`], judging descent against `tree_root` instead of this process. For a test
/// that serves in-process and runs a head as its own child: production never calls this.
pub fn serve_registry_rooted(
    registry: Arc<Registry>,
    path: impl AsRef<Path>,
    tree_root: i32,
) -> io::Result<ServerHandle> {
    let path = path.as_ref().to_path_buf();
    // THE CLAIM COMES FIRST, AND IT DOES NOT ASK WHETHER THE FILE IS THERE. The check below is
    // gated on `path.exists()`, which a racing binder makes true and stale.
    let claim = match FolderClaim::take(&path) {
        Ok(c) => Some(c),
        Err(ClaimRefusal::Live { pid }) => {
            return Err(io::Error::new(
                io::ErrorKind::AddrInUse,
                match pid {
                    Some(pid) => format!(
                        "{} is already served by a live daemon (pid {pid}). This refusal is the \
                         lock beside the socket, not the socket file: a daemon that was asked to \
                         stop unlinks that file while it is still listening, so its absence \
                         proves nothing. Two daemons for one folder interleave rows into one \
                         transcript and the store refuses them all — stop the one named here \
                         (`letibot --stop`) and start again.",
                        path.display()
                    ),
                    None => format!(
                        "{} is already served by a live daemon (its pid could not be read from \
                         {}). Stop it and start again: letibot --stop.",
                        path.display(),
                        FolderClaim::path_for(&path).display()
                    ),
                },
            ));
        }
        // A filesystem that cannot hold the claim does not stop a daemon starting: the probe
        // below is still the belt, and this is said out loud rather than swallowed, because
        // silence is the shape of the bug.
        Err(ClaimRefusal::Unavailable { why }) => {
            eprintln!(
                "sessionlog: cannot take the folder claim on {} ({why}). Starting anyway, with \
                 the socket-file probe as the only guard, so a second daemon for this folder \
                 could go unnoticed.",
                FolderClaim::path_for(&path).display()
            );
            None
        }
    };
    // The belt, still worn: it catches what the lock cannot, a daemon from an older build, and
    // any other program that binds this path.
    if path.exists() {
        match UnixStream::connect(&path) {
            Ok(_) => {
                return Err(io::Error::new(
                    io::ErrorKind::AddrInUse,
                    format!(
                        "{} is already served by a live daemon (it does not hold the folder \
                         lock, so it is an older build or another program)",
                        path.display()
                    ),
                ));
            }
            Err(_) => {
                let _ = std::fs::remove_file(&path);
            }
        }
    }
    let listener = UnixListener::bind(&path)?;
    // Filesystem permissions are the auth: no ceremony beyond the protocol version.
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))?;
    // THE ACCEPT LOOP MUST BE WAKABLE WITHOUT THE SOCKET FILE EXISTING: `shutdown` unblocks it
    // by connecting, and a path a racing daemon unlinked would leave it blocked for ever.
    let _ = listener.set_nonblocking(true);
    // What we bound, so going away can remove this and not somebody else's socket. Read off
    // the path immediately after the bind, before any other start can look at the same name.
    let socket_id = std::fs::metadata(&path).ok().map(|m| (m.dev(), m.ino()));

    let r = registry.clone();
    let deaf_path = path.clone();
    let deaf_id = socket_id;
    let accept = std::thread::Builder::new()
        .name("head-accept".into())
        .spawn(move || {
            // A failed `accept` is almost never a reason to stop accepting: `Err(_) => break` left a
            // daemon alive and deaf.
            let mut transient = 0u32;
            loop {
                if r.is_closed() {
                    break;
                }
                match listener.accept() {
                    Ok((s, _)) => {
                        // A blocking stream, explicitly: Linux does not pass the listener's
                        // non-blocking flag on to an accepted socket, and a daemon whose reads
                        // are blocking by design should not rely on the platform being kind.
                        let _ = s.set_nonblocking(false);
                        transient = 0;
                        if r.is_closed() {
                            break;
                        }
                        let r2 = r.clone();
                        let _ =
                            std::thread::Builder::new()
                                .name("head-conn".into())
                                .spawn(move || {
                                    if let Err(e) =
                                        serve_conn_on(r2, s, tree_root, crate::peer::Role::Operator)
                                    {
                                        // A head going away is the normal case and not
                                        // worth a line; anything else is.
                                        if !matches!(e, WireError::Eof) {
                                            eprintln!("head connection ended: {e}");
                                        }
                                    }
                                });
                    }
                    // Idle, and not an error: this is what makes `shutdown` able to stop a
                    // daemon whose socket file is gone. Silent on purpose - a line every poll
                    // from a healthy daemon is noise that hides the lines that matter.
                    Err(ref e) if e.kind() == io::ErrorKind::WouldBlock => {
                        std::thread::sleep(std::time::Duration::from_millis(20));
                    }
                    Err(e) if is_transient(&e) => {
                        // A client that vanished before it was picked up costs nothing; running out of
                        // descriptors is worth a line and a pause.
                        transient = transient.saturating_add(1);
                        if e.kind() != io::ErrorKind::ConnectionAborted {
                            eprintln!(
                                "head accept: {e} (transient, retrying; {transient} in a row)"
                            );
                            std::thread::sleep(std::time::Duration::from_millis(50));
                        }
                    }
                    Err(e) => {
                        // Nothing here is recoverable - a listener that is not a listener any
                        // more. Say which errno, because the last time this happened nobody
                        // could name it.
                        eprintln!(
                            "head accept failed and cannot continue: {e} ({:?}). This daemon \
                             can no longer be reached, so it is stopping rather than \
                             running on deaf.",
                            e.kind()
                        );
                        break;
                    }
                }
            }
            // The socket file goes when the listener does, if it is still ours: the path must stop
            // advertising a door, so a head does not connect to nothing.
            if let Some(id) = deaf_id {
                unlink_if_ours(&deaf_path, id);
            }
            // And the daemon comes down with it, gracefully: every head wakes with `Bye`,
            // every worker falls out of `next_command`, and closing twice is idempotent.
            r.close();
        })?;

    // The visible socket, beside the heads' one: what every command and every peer is given. It
    // serves a peer's words and the password ask, and no operator door, so what a tool tree reaches
    // is not what the person at the keyboard has.
    let visible_path = peer_socket_path(&path);
    // A visible socket left by a predecessor is ours to clear: the claim above says this folder
    // has one daemon and it is this one, so nothing else can be listening on that path.
    let _ = std::fs::remove_file(&visible_path);
    let visible_listener = UnixListener::bind(&visible_path)?;
    std::fs::set_permissions(&visible_path, std::fs::Permissions::from_mode(0o600))?;
    let _ = visible_listener.set_nonblocking(true);
    let visible_id = std::fs::metadata(&visible_path)
        .ok()
        .map(|m| (m.dev(), m.ino()));
    let vr = registry.clone();
    let vpath = visible_path.clone();
    let vid = visible_id;
    let visible_accept = std::thread::Builder::new()
        .name("peer-accept".into())
        .spawn(move || {
            loop {
                if vr.is_closed() {
                    break;
                }
                match visible_listener.accept() {
                    Ok((s, _)) => {
                        let _ = s.set_nonblocking(false);
                        if vr.is_closed() {
                            break;
                        }
                        let r2 = vr.clone();
                        let _ =
                            std::thread::Builder::new()
                                .name("peer-conn".into())
                                .spawn(move || {
                                    if let Err(e) =
                                        serve_conn_on(r2, s, tree_root, crate::peer::Role::Peer)
                                        && !matches!(e, WireError::Eof)
                                    {
                                        eprintln!("peer connection ended: {e}");
                                    }
                                });
                    }
                    Err(ref e) if e.kind() == io::ErrorKind::WouldBlock => {
                        std::thread::sleep(std::time::Duration::from_millis(20));
                    }
                    Err(e) if is_transient(&e) => {
                        std::thread::sleep(std::time::Duration::from_millis(50));
                    }
                    // Nothing here is recoverable: commands and peers have no door on this daemon
                    // until it is restarted, which is worth a line rather than a silent loop.
                    Err(e) => {
                        eprintln!(
                            "peer accept failed and cannot continue: {e} ({:?}). Commands and \
                             peers have no door on this daemon until it is restarted.",
                            e.kind()
                        );
                        break;
                    }
                }
            }
            if let Some(id) = vid {
                unlink_if_ours(&vpath, id);
            }
        })?;

    // And the socket that serves the password ask and nothing else, for the machine on the far
    // end of an `ssh -R` forward: no seat is taken on it, so a connection this daemon cannot
    // claim as its own tree reaches exactly one door.
    let ask_path = askpass_socket_path(&path);
    let _ = std::fs::remove_file(&ask_path);
    let ask_listener = UnixListener::bind(&ask_path)?;
    std::fs::set_permissions(&ask_path, std::fs::Permissions::from_mode(0o600))?;
    let _ = ask_listener.set_nonblocking(true);
    let ask_id = std::fs::metadata(&ask_path)
        .ok()
        .map(|m| (m.dev(), m.ino()));
    let ar = registry.clone();
    let apath = ask_path.clone();
    let aid = ask_id;
    let ask_accept = std::thread::Builder::new()
        .name("ask-accept".into())
        .spawn(move || {
            loop {
                if ar.is_closed() {
                    break;
                }
                match ask_listener.accept() {
                    Ok((s, _)) => {
                        let _ = s.set_nonblocking(false);
                        if ar.is_closed() {
                            break;
                        }
                        let r2 = ar.clone();
                        let _ =
                            std::thread::Builder::new()
                                .name("ask-conn".into())
                                .spawn(move || {
                                    if let Err(e) = serve_askpass_on(r2, s)
                                        && !matches!(e, WireError::Eof)
                                    {
                                        eprintln!("askpass connection ended: {e}");
                                    }
                                });
                    }
                    Err(ref e) if e.kind() == io::ErrorKind::WouldBlock => {
                        std::thread::sleep(std::time::Duration::from_millis(20));
                    }
                    Err(e) if is_transient(&e) => {
                        std::thread::sleep(std::time::Duration::from_millis(50));
                    }
                    Err(e) => {
                        eprintln!(
                            "askpass accept failed and cannot continue: {e} ({:?}). A remote \
                             session's `sudo` has no door until this daemon is restarted.",
                            e.kind()
                        );
                        break;
                    }
                }
            }
            if let Some(id) = aid {
                unlink_if_ours(&apath, id);
            }
        })?;

    Ok(ServerHandle {
        path,
        registry,
        accept: Some(accept),
        socket_id,
        visible: Some(visible_path),
        visible_id,
        visible_accept: Some(visible_accept),
        askpass: Some(ask_path),
        askpass_id: ask_id,
        askpass_accept: Some(ask_accept),
        claim,
    })
}

/// One connection's chat worker: answers `RoomChat` frames for `head` on its own thread, in
/// arrival order, and retires the head's chat state when the reader loop ends and the channel
/// goes quiet. The thread is the reader loop's to keep reading while a request is out.
fn spawn_room_chat_worker(
    registry: Arc<Registry>,
    writer: Arc<Mutex<FrameWriter<UnixStream>>>,
    head: String,
) -> std::sync::mpsc::Sender<(String, serde_json::Value)> {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::Builder::new()
        .name("room-chat".into())
        .spawn(move || {
            // A head is one that has chatted from here: the daemon pushes to exactly this set, and
            // the sink is this connection's own writer so a push can never outlive its socket.
            registry.chat_head(&head, {
                let writer = Arc::clone(&writer);
                Arc::new(move |message: serde_json::Value, names_you: bool| {
                    let f = ServerFrame::RoomChatPushed { message, names_you };
                    let mut w = writer.lock().unwrap_or_else(|e| e.into_inner());
                    let _ = w.write(&f);
                })
            });
            registry.chat_marks_head(&head, {
                let writer = Arc::clone(&writer);
                Arc::new(move |room: String, seq: u64, marks: serde_json::Value| {
                    let f = ServerFrame::RoomChatMarkMoved { room, seq, marks };
                    let mut w = writer.lock().unwrap_or_else(|e| e.into_inner());
                    let _ = w.write(&f);
                })
            });
            while let Ok((client_request_id, op)) = rx.recv() {
                let f = ServerFrame::RoomChat {
                    client_request_id,
                    reply: registry.room_chat(&head, op),
                };
                let mut w = writer.lock().unwrap_or_else(|e| e.into_inner());
                if w.write(&f).is_err() {
                    break;
                }
            }
            registry.room_chat_gone(&head);
        })
        .expect("a thread for a head that chats");
    tx
}

/// One head's attachment to one session: the hub, the id it has there, and the
/// flag that tells its pump the difference between a shutdown and a move.
struct Seat {
    hub: Arc<Hub>,
    head_id: String,
    /// Set before the reader detaches this head so it can move. The pump wakes with
    /// [`Delivery::Closed`] either way.
    switching: Arc<AtomicBool>,
    pump: Option<JoinHandle<()>>,
}

/// A seat is detached however the connection ends: the loop below returns through an error arm
/// in forty-odd places, and a head left registered would be counted for ever.
impl Drop for Seat {
    fn drop(&mut self) {
        self.hub.detach(&self.head_id);
    }
}

/// One connection, from ATTACH to detach - through however many sessions.
pub fn serve_conn(registry: Arc<Registry>, stream: UnixStream) -> Result<(), WireError> {
    serve_conn_on(
        registry,
        stream,
        std::process::id() as i32,
        crate::peer::Role::Operator,
    )
}

/// As [`serve_conn`], judging descent against `tree_root`.
pub fn serve_conn_rooted(
    registry: Arc<Registry>,
    stream: UnixStream,
    tree_root: i32,
) -> Result<(), WireError> {
    serve_conn_on(registry, stream, tree_root, crate::peer::Role::Operator)
}

/// One connection, on a socket whose role is `door`: the heads' socket lets the kind decide, and
/// the visible one serves peers only, whatever a frame claims.
pub fn serve_conn_on(
    registry: Arc<Registry>,
    stream: UnixStream,
    tree_root: i32,
    door: crate::peer::Role,
) -> Result<(), WireError> {
    let out = stream.try_clone()?;
    // Read before the stream is handed to the reader, because the peer is a fact about the
    // connection the kernel filled in at `connect` and nothing later can be asked about it.
    let peer = crate::peer::Peer::of(&stream, tree_root);
    let mut reader = FrameReader::new(stream);
    let writer = Arc::new(Mutex::new(FrameWriter::new(out)));

    let first: ClientFrame = match reader.read() {
        Ok(f) => f,
        // Said before the socket goes, so a peer past the limit learns which limit.
        Err(e @ WireError::TooLong { .. }) => {
            let reason = format!("the first frame was refused: {e}");
            let _ = writer.lock().unwrap().write(&ServerFrame::Bye { reason });
            return Err(e);
        }
        Err(e) => return Err(e),
    };
    // The seatless session read, and the only frame served before a seat: a listing of the box's
    // sessions is a question about the daemons, not a head arriving in somebody's session. It is
    // first-frame only, so nothing else is reachable through it.
    if let ClientFrame::SessionBriefs = first {
        return answer_session_briefs(registry, writer, peer, door);
    }
    let ClientFrame::Attach {
        protocol_version,
        session_id,
        since_seq,
        kind,
        identity,
        caps,
    } = first
    else {
        let mut w = writer.lock().unwrap();
        w.write(&ServerFrame::Bye {
            reason: "the first frame must be ATTACH".into(),
        })?;
        return Ok(());
    };

    // What this connection is, decided once here and never by a frame: the kind is the only claim
    // read, and a socket that is not a head's overrides even that.
    let role = match door {
        crate::peer::Role::Operator => crate::peer::Role::of(&kind),
        crate::peer::Role::Peer => crate::peer::Role::Peer,
    };
    // And WHO the acts arriving on this connection are, decided with it: the two causes a frame
    // from here can carry. A request id cannot say this (`Client::next_id` mints `h1-7`, so the
    // head's own id names no door), the frame's `from` is a claim and not a fact, and the SOCKET's
    // role alone is not enough either: a bridge's head is the operator's on the socket and still
    // not a person ([`crate::stop::a_persons_head`]).
    let by_this_head = crate::stop::StopCause::at_a_head(role, &kind);

    // Below the oldest head `compat` translates for, the Hello itself would fail the head's
    // decoder, so the refusal is said instead, naming both builds.
    if protocol_version < crate::compat::OLDEST_HEAD {
        let mut w = writer.lock().unwrap();
        w.write(&ServerFrame::Bye {
            reason: format!(
                "this head speaks protocol {protocol_version} and this daemon speaks \
                 {PROTOCOL_VERSION}; the oldest head it can serve is {} ({} is not \
                 translated for older heads). Restart the head from the same build as the \
                 daemon.",
                crate::compat::OLDEST_HEAD,
                crate::compat::floor_change(),
            ),
        })?;
        return Ok(());
    }

    // Any other differing version is accepted and said: `compat` sends an older head what it
    // can decode, and a newer head judges the skew itself. It is said INSIDE `seat_in`, before the
    // `Hello` goes out - see the note there.

    // A seat is a head's. An inside peer may take one only to reach `sudo`'s askpass door.
    if peer.inside && kind != crate::peer::ASKPASS_KIND {
        let mut w = writer.lock().unwrap();
        w.write(&ServerFrame::Bye {
            reason: format!(
                "attaching as {kind:?} is a head's act, and this connection came from inside a                  session's tool tree; only kind {:?} may attach from there",
                crate::peer::ASKPASS_KIND
            ),
        })?;
        return Ok(());
    }

    let Some(hub) = registry.resolve(&session_id) else {
        // A daemon that holds nothing live is still reachable, or it is one nothing can come back
        // to: a session is made by `NewSession`, and that needs a connection. The bare
        // attach is served as a control seat, which holds no session and asks for none - and it is
        // a head's, so the visible socket is refused it like every other operator door.
        if session_id.is_empty() && registry.is_empty() && !peer.inside && door.is_operator() {
            return control_seat(registry, reader, writer, kind, identity);
        }
        let mut w = writer.lock().unwrap();
        w.write(&ServerFrame::Bye {
            reason: refusal_for(&session_id, &registry.live_ids()),
        })?;
        return Ok(());
    };

    registry.note_attach(&hub.session_id(), &kind, &identity);

    let mut seat = seat_in(
        &registry,
        hub,
        peer,
        since_seq,
        protocol_version,
        &kind,
        &identity,
        &caps,
        role,
        &writer,
    )?;

    // The skew was said inside `seat_in`, before the `Hello`: a head that is told it is attached
    // before it is told the two builds differ can act on the attach for that moment.

    // The connection's chat answers, handed to a worker on the first `RoomChat` frame: `None`
    // until a head chats, so a connection that never opens the rooms view pays no thread.
    let mut chat: Option<std::sync::mpsc::Sender<(String, serde_json::Value)>> = None;

    // The reader loop. Ends on Detach or on the peer closing - and a TCP close is detach,
    // never abort: nothing below cancels a turn.
    let result = loop {
        match reader.read::<ClientFrame>() {
            // A connection on the visible socket is nobody's head: it is served its own words and
            // the password ask, and no operator door. What a head can do is not what its tree can.
            Ok(frame)
                if door == crate::peer::Role::Peer
                    && crate::peer::peer_refuses(&frame).is_some() =>
            {
                let which = crate::peer::peer_refuses(&frame).expect("the guard said there is one");
                let (client_request_id, expected_seq) = crate::peer::request_of(&frame);
                let f = ServerFrame::Rejected {
                    client_request_id,
                    reason: format!(
                        "{which} is the operator's own act, and this connection is on the visible \
                         socket: only a person's head, attached to the daemon's own socket, has it. \
                         A prompt from here is served as this seat's words, and `sudo`'s password \
                         ask is the one door this socket opens."
                    ),
                    expected_seq,
                    actual_seq: seat.hub.head_seq(),
                };
                writer.lock().unwrap().write(&f)?;
            }
            // Who connected decides what it may reach. A command this daemon started carries
            // `LETIBOT_SOCKET` for `sudo` and is not the operator, so askpass is the only door it gets.
            // First arm, so it sees every frame before a door does.
            Ok(frame) if peer.refuses(&frame).is_some() => {
                let door = peer.refuses(&frame).expect("the guard said there is one");
                let (client_request_id, expected_seq) = crate::peer::request_of(&frame);
                // Which fact it was rests on the pid: a named one is a process this daemon started,
                // and an unnamed one is read as the same because a head cannot be ruled out.
                let (who, what) = match peer.pid {
                    Some(p) => (
                        format!("pid {p}"),
                        "is a process this daemon started, in its own tree or its cgroup",
                    ),
                    None => (
                        "the process".to_string(),
                        "could not be named by the kernel, which is read the same way",
                    ),
                };
                let f = ServerFrame::Rejected {
                    client_request_id,
                    reason: format!(
                        "{door} is the operator's own act, and this connection came from inside \
                         a session's tool tree: {who} on the other end of the socket {what}, so \
                         nothing of it was done. The one door served to a tool call is the \
                         password ask `sudo` needs."
                    ),
                    expected_seq,
                    actual_seq: seat.hub.head_seq(),
                };
                writer.lock().unwrap().write(&f)?;
            }
            Ok(ClientFrame::Ack(ack)) => seat.hub.ack(&seat.head_id, ack),
            Ok(ClientFrame::Resync) => seat
                .hub
                .request_resync(&seat.head_id, "requested by the head"),
            Ok(ClientFrame::Detach) => break Ok(()),
            Ok(ClientFrame::Attach { .. }) => {
                let mut w = writer.lock().unwrap();
                w.write(&ServerFrame::Bye {
                    reason: "already attached; use Switch to change session".into(),
                })?;
                break Ok(());
            }
            Ok(ClientFrame::Askpass {
                prompt,
                command,
                for_what,
                key,
                keep_ms,
                host,
                session,
            }) => {
                // A program in this session wants a secret. Raise it (or answer it from the
                // vault) and wait here: this connection is the helper's, and it sends nothing
                // else. The whole rule - the cache, the merge, the masking - is `vault::obtain`.
                const PATIENCE: std::time::Duration = std::time::Duration::from_secs(120);
                // A seated connection names no session, or names its own: naming ANOTHER one
                // would be a command raising a card in a session it does not speak for.
                if !session.is_empty() && session != seat.hub.session_id() {
                    seat.hub.warn(
                        "secret_wrong_session",
                        format!(
                            "a helper asked for a secret in {session} from a connection seated in \
                             {}: refused, and nothing was shown",
                            seat.hub.session_id()
                        ),
                    );
                    writer.lock().unwrap().write(&ServerFrame::Secret {
                        secret: None,
                        why: Some(
                            "this helper is attached to another session and may not raise a \
                             card here"
                                .to_string(),
                        ),
                    })?;
                    return Ok(());
                }
                let want = crate::vault::SecretWant {
                    prompt,
                    command,
                    for_what,
                    key,
                    keep: keep_ms.map(std::time::Duration::from_millis),
                    host,
                };
                let heads = seat.hub.attached_heads();
                let (secret, why) = match crate::vault::obtain(&registry, &seat.hub, want, PATIENCE)
                {
                    crate::vault::Answered::Value(v) => (Some(v), None),
                    // A head answered the card and declined it. That is a decision, and the
                    // helper must not report it as a timeout.
                    crate::vault::Answered::Refused => (
                        None,
                        Some("a head was shown the card and the person declined it".to_string()),
                    ),
                    // The deadline - and WHICH silence, which the one sentence cannot carry.
                    crate::vault::Answered::TimedOut => (None, Some(no_password_sentence(heads))),
                };
                writer
                    .lock()
                    .unwrap()
                    .write(&ServerFrame::Secret { secret, why })?;
            }
            Ok(ClientFrame::Secret {
                req_id,
                secret,
                keep_ms,
            }) => {
                // A head's answer. Not a command: it is never queued, announced or
                // logged with its payload. `give_secret` publishes the settlement.
                if !seat.hub.give_secret(
                    &req_id,
                    secret,
                    keep_ms.map(std::time::Duration::from_millis),
                    &identity,
                ) {
                    seat.hub.warn(
                        "secret_late",
                        format!(
                            "{}: nothing was waiting on {req_id} — the helper had given up, \
                             or another head answered first",
                            identity
                        ),
                    );
                }
            }
            Ok(ClientFrame::Screen {
                req_id,
                cols,
                rows_n,
                rows,
            }) => {
                // Not a command: it answers a request already in flight, and
                // queueing it behind a running turn would guarantee it arrives
                // after the tool call that asked has given up.
                seat.hub.give_screen(&req_id, cols, rows_n, rows);
            }
            // The operator answered a command that asked them something: off the queue, because the
            // thread that would drain it is the one blocked on the answer.
            Ok(ClientFrame::PromptAnswer { req_id, line }) => {
                let session = seat.hub.session_id().to_string();
                match registry.prompt(&session) {
                    None => {
                        seat.hub.warn(
                            "nothing_to_send_to",
                            format!(
                                "{identity}: this daemon has no way to reach a running \
                                 command's stdin, so `{line}` was not sent. Nothing of yours \
                                 is running."
                            ),
                        );
                    }
                    Some(driver) => match driver.send(&session, Some(&req_id), &line) {
                        // A card was up and this settled it. The line is nowhere on the log -
                        // the settlement is the record, exactly as `SecretSettled` is for a
                        // password.
                        Ok(settled) => {
                            if let Some(id) = settled {
                                seat.hub.publish(crate::event::SessionEvent::PromptSettled {
                                    req_id: id,
                                    sent: true,
                                    by: identity.clone(),
                                });
                            }
                        }
                        // Late, and said rather than refused: the command ended, or another
                        // head answered first, so nothing was written. Worth a red line - the
                        // person typed an answer and the command did not get it.
                        Err(why) => {
                            seat.hub.warn("prompt_late", format!("{identity}: {why}"));
                        }
                    },
                }
            }
            // One line to the running command, on demand - the manual floor under the card.
            // Off the queue for the reason above, and with no `req_id`: it addresses whatever
            // operator command this session is running right now.
            Ok(ClientFrame::SendLine { line }) => {
                let session = seat.hub.session_id().to_string();
                match registry.prompt(&session) {
                    None => {
                        seat.hub.warn(
                            "nothing_to_send_to",
                            format!(
                                "{identity}: this daemon has no way to reach a running \
                                 command's stdin, so `{line}` was not sent."
                            ),
                        );
                    }
                    Some(driver) => match driver.send(&session, None, &line) {
                        Ok(settled) => {
                            // A card was up and this answered it, so the card comes down for
                            // every head - the same settlement the card's own field would have
                            // produced.
                            if let Some(id) = settled {
                                seat.hub.publish(crate::event::SessionEvent::PromptSettled {
                                    req_id: id,
                                    sent: true,
                                    by: identity.clone(),
                                });
                            }
                        }
                        // Nothing of yours is running, or its stdin is gone. A refusal and not
                        // a failure: the act had nothing to act on.
                        Err(why) => {
                            seat.hub
                                .warn("nothing_to_send_to", format!("{identity}: {why}"));
                        }
                    },
                }
            }
            // Esc at a head, on the operator's own `!` run. Off the queue like the two above: the
            // thread that would drain it is never the one holding the run, and the run's own thread
            // takes the request through the hub's channel. The daemon's answer is the run's rows.
            // The model's own running command, named by its call: the run's wait loop takes it.
            Ok(ClientFrame::InterruptShell { job }) if job.starts_with("call:") => {
                seat.hub.request_run_interrupt(&job);
                eprintln!(
                    "  {} · {identity}: the command of {job} is being stopped",
                    seat.hub.session_id()
                );
            }
            Ok(ClientFrame::InterruptShell { job }) => {
                let session = seat.hub.session_id().to_string();
                match registry.prompt(&session) {
                    None => {
                        seat.hub.warn(
                            "nothing_to_interrupt",
                            format!(
                                "{identity}: this daemon holds no command of yours, so there was \
                                 nothing to stop"
                            ),
                        );
                    }
                    Some(driver) => match driver.interrupt(&job) {
                        // Said on the log, not as a row: what ends the run is its own rows, and a
                        // head that asked draws the run `interrupting` until they land.
                        Ok(said) => eprintln!("  {session} · {identity}: {said}"),
                        Err(why) => {
                            seat.hub
                                .warn("nothing_to_interrupt", format!("{identity}: {why}"));
                        }
                    },
                }
            }
            Ok(ClientFrame::ListSessions) => {
                let f = ServerFrame::Sessions {
                    sessions: registry.list(),
                    current: seat.hub.session_id(),
                    created: None,
                    archived: registry.list_archived(),
                };
                writer.lock().unwrap().write(&f)?;
            }
            Ok(ClientFrame::ListJobs) => {
                // Answered here and now, off the registry, rather than queued as a command: a
                // pane that opens must answer while it is open, and a queued answer arrives
                // after the turn it was asked during.
                // Read before the table, so the stamp can only be older than the list.
                let seq = seat.hub.head_seq();
                let f = ServerFrame::Jobs {
                    seq,
                    session_id: seat.hub.session_id().to_string(),
                    jobs: registry.jobs(&seat.hub.session_id()),
                    monitors: registry.monitors(&seat.hub.session_id()),
                };
                writer.lock().unwrap().write(&f)?;
            }
            Ok(ClientFrame::ListQueuedPrompts) => {
                // Answered here and now off the hub, like `ListJobs`: a queue read is a read,
                // not a mutation, and a queued answer would arrive after the turn it was
                // asked during - which for this read is the whole point of asking.
                let f = ServerFrame::QueuedPrompts {
                    session_id: seat.hub.session_id(),
                    queued: seat.hub.queued_prompts(),
                };
                writer.lock().unwrap().write(&f)?;
            }
            Ok(ClientFrame::GetSelection) => {
                let row = registry.selection(&seat.hub.session_id());
                let f = selection_frame(seat.hub.session_id(), row, None, false);
                writer.lock().unwrap().write(&f)?;
            }
            Ok(ClientFrame::SetSelection {
                client_request_id,
                base_rev,
                selection,
            }) => {
                // Written on the connection thread like a read: a selection is the heads' state,
                // not the worker's, and a write that waited behind a turn would land stale.
                let session = seat.hub.session_id();
                let by = seat.hub.identity_of(&seat.head_id).unwrap_or_default();
                match registry.set_selection(&session, base_rev, selection.as_deref(), &by) {
                    Ok(row) => seat.hub.push_frame(selection_frame(
                        session,
                        row,
                        Some(client_request_id),
                        false,
                    )),
                    Err(row) => {
                        let f = selection_frame(session, row, Some(client_request_id), true);
                        writer.lock().unwrap().write(&f)?;
                    }
                }
            }
            Ok(ClientFrame::HeadVisibility { visible }) => {
                // A head's own word about whether a person can see it. Nothing is written, nothing
                // is fanned and nothing is answered: it decides which of the operator's server
                // queues this session's next model request joins, and a report a terminal
                // sends because a window changed does not deserve a round trip.
                seat.hub.set_head_visible(&seat.head_id, visible);
            }
            // The standing-notes pane's bootstrap read: the rows are published into the registry
            // wherever the section can have changed.
            Ok(ClientFrame::ListNotes) => {
                let f = ServerFrame::StandingNotes {
                    session_id: seat.hub.session_id().to_string(),
                    notes: registry.notes(&seat.hub.session_id()),
                    dir: registry.notes_dir(&seat.hub.session_id()),
                };
                writer.lock().unwrap().write(&f)?;
            }
            // The skills pane's bootstrap read - the rows the index names, and never a body:
            // the body travels when somebody presses Enter (`ClientFrame::LoadSkill`), which is
            // also the only door a fabric skill's body could come through.
            Ok(ClientFrame::ListSkills) => {
                let f = ServerFrame::Skills {
                    session_id: seat.hub.session_id().to_string(),
                    skills: registry.skills(&seat.hub.session_id()),
                };
                writer.lock().unwrap().write(&f)?;
            }
            // The operator hands this session one skill - `/skills NAME rest`, and the pane's
            // Enter. Queued like `OperatorShell`: it is the operator's own line, and a turn
            // already running reads it at its next round boundary.
            Ok(ClientFrame::LoadSkill {
                client_request_id,
                expected_seq,
                name,
                then,
            }) => {
                if name.trim().is_empty() {
                    let f = ServerFrame::Rejected {
                        client_request_id,
                        reason: "a skill to load needs a name: `/skills NAME`, with NAME one of \
                                 the rows the pane lists. Nothing was loaded."
                            .into(),
                        expected_seq,
                        actual_seq: seat.hub.head_seq(),
                    };
                    writer.lock().unwrap().write(&f)?;
                } else {
                    let f = seat.hub.submit(
                        &seat.head_id,
                        client_request_id,
                        expected_seq,
                        CommandKind::LoadSkill { name, then },
                    );
                    writer.lock().unwrap().write(&f)?;
                }
            }
            Ok(ClientFrame::ListTodos) => {
                // The bootstrap read: the snapshot carries items, not events, so a head
                // attaching fresh has nothing to replay. From here the `TodosUpdated` events
                // carry every change.
                let mut todos = registry.todos(&seat.hub.session_id());
                crate::compat::todos_for(protocol_version, &mut todos);
                let mut seats = registry.seat_boards();
                for board in &mut seats {
                    crate::compat::todos_for(protocol_version, &mut board.todos);
                }
                let f = ServerFrame::Todos {
                    session_id: seat.hub.session_id().to_string(),
                    todos,
                    // The seats' boards are the store's, not this connection's: a seat is not a
                    // session (`docs/seat-todo.md`), so the daemon answers them with the same read.
                    seats,
                };
                writer.lock().unwrap().write(&f)?;
            }
            Ok(ClientFrame::ListMergeQueue) => {
                // The bootstrap read, answered here and now off the registry: a pane that opens must
                // answer without a turn.
                let f = ServerFrame::Queues {
                    snapshot: registry.queues_for(&seat.hub.session_id()),
                };
                writer.lock().unwrap().write(&f)?;
            }
            Ok(ClientFrame::Github {
                client_request_id,
                op,
            }) => {
                // The seat is the daemon's, so the answer is the registry's: `letibot attach github
                // <scope>` reaches here, and so does the pane's own read. A daemon given no seat
                // refuses by name rather than drawing an empty one.
                let reply = match registry.github() {
                    Some(github) => github.request(&op),
                    None => serde_json::json!({
                        "error": "this daemon holds no GitHub reviewer seat"
                    }),
                };
                writer.lock().unwrap().write(&ServerFrame::Github {
                    client_request_id,
                    reply,
                })?;
            }
            Ok(ClientFrame::RoomChat {
                client_request_id,
                op,
            }) => {
                // Answered off the reader loop, on the connection's own worker: the
                // coordinator can hold a request for seconds, and the head's Interrupts
                // must be read while it waits. One worker keeps the replies in order.
                if chat.is_none() {
                    chat = Some(spawn_room_chat_worker(
                        Arc::clone(&registry),
                        Arc::clone(&writer),
                        seat.head_id.clone(),
                    ));
                }
                let sent = chat
                    .as_ref()
                    .is_some_and(|tx| tx.send((client_request_id.clone(), op)).is_ok());
                if !sent {
                    // The worker only ends when its own write failed, which means this socket
                    // is going; say so rather than drop the frame unheard.
                    let f = ServerFrame::RoomChat {
                        client_request_id,
                        reply: serde_json::json!({
                            "error": "the chat worker has stopped; reconnecting restarts it"
                        }),
                    };
                    writer.lock().unwrap().write(&f)?;
                }
            }
            Ok(ClientFrame::NewSession {
                client_request_id,
                title,
                workspace,
                id,
                parent_session_id,
            }) => {
                // The id is the daemon's to mint unless the caller has already written it down -
                // a package's owner row and branch are named by it. A name collision is refused
                // by that caller's own error, in words, rather than half-created.
                let id = match named_id(id, &registry) {
                    Ok(id) => id,
                    Err(why) => {
                        let f = ServerFrame::Rejected {
                            client_request_id,
                            reason: why,
                            expected_seq: 0,
                            actual_seq: seat.hub.head_seq(),
                        };
                        writer.lock().unwrap().write(&f)?;
                        continue;
                    }
                };
                let mut wiring = registry.wiring(&seat.hub.session_id());
                // The head's tree, when it named one. The model, dialect and endpoint stay the
                // daemon's: those are what it is talking to, and a head does not get to change
                // them by asking for a session.
                if !workspace.is_empty() {
                    wiring.workspace = workspace;
                }
                // The name a head typed is refused HERE, before the session exists, so the head
                // reads why instead of a row that comes back unnamed a turn later - the store's
                // rule, word for word (`SessionSource::name_taken`).
                if let Err(why) = registry.name_ok(&id, &wiring.workspace, &title) {
                    let f = ServerFrame::Rejected {
                        client_request_id,
                        reason: why,
                        expected_seq: 0,
                        actual_seq: seat.hub.head_seq(),
                    };
                    writer.lock().unwrap().write(&f)?;
                    continue;
                }
                // WHO ASKED, which a session's row cannot otherwise say: a terminal and a package
                // make the same shape of row. And WHOSE WORK IT IS, when the head named the session
                // that asked - a session made to serve another belongs to it.
                let f = match registry.create_as(
                    &id,
                    title,
                    wiring,
                    parent_session_id,
                    SessionOrigin::of_opener(&kind, &identity),
                ) {
                    Ok(_) => ServerFrame::Sessions {
                        sessions: registry.list(),
                        current: seat.hub.session_id(),
                        created: Some(id),
                        archived: registry.list_archived(),
                    },
                    Err(e) => ServerFrame::Rejected {
                        client_request_id,
                        reason: e.to_string(),
                        expected_seq: 0,
                        actual_seq: seat.hub.head_seq(),
                    },
                };
                writer.lock().unwrap().write(&f)?;
            }
            // Bring a stored session into this daemon: idempotent, and refused by name when nothing
            // anywhere has heard of the id.
            Ok(ClientFrame::ResumeSession {
                client_request_id,
                session_id,
            }) => {
                let f = if registry.get(&session_id).is_some() {
                    ServerFrame::Sessions {
                        sessions: registry.list(),
                        current: seat.hub.session_id(),
                        created: Some(session_id),
                        archived: registry.list_archived(),
                    }
                } else {
                    match registry.resumable(&session_id) {
                        // An `oc-` or `claude-` id is imported, not resumed: it marks an opencode or
                        // Claude Code conversation, and nothing is in the store to restore one.
                        None if ["oc-", "claude-"].iter().any(|p| session_id.starts_with(p)) => {
                            match registry.create(&session_id, "", SessionWiring::default()) {
                                Ok(_) => ServerFrame::Sessions {
                                    sessions: registry.list(),
                                    current: seat.hub.session_id(),
                                    created: Some(session_id),
                                    archived: registry.list_archived(),
                                },
                                Err(e) => ServerFrame::Rejected {
                                    client_request_id,
                                    reason: e.to_string(),
                                    expected_seq: 0,
                                    actual_seq: seat.hub.head_seq(),
                                },
                            }
                        }
                        None => ServerFrame::Rejected {
                            client_request_id,
                            reason: format!("{REJECT_NOT_IN_STORE}: {session_id:?}"),
                            expected_seq: 0,
                            actual_seq: seat.hub.head_seq(),
                        },
                        Some(brief) => match registry.holder_of(&session_id) {
                            // ANOTHER LIVE PROCESS HOLDS IT: this daemon cannot write it, and a hub made here
                            // would announce a restore the worker refuses a moment later - a wait with no
                            // end. Refused at the door, naming the holder: nothing is registered, nothing
                            // is announced.
                            Some(holder) => ServerFrame::Rejected {
                                client_request_id,
                                reason: crate::registry::held_elsewhere(
                                    &session_id,
                                    &brief.title,
                                    &holder,
                                ),
                                expected_seq: 0,
                                actual_seq: seat.hub.head_seq(),
                            },
                            None => {
                                // The session's own wiring, from the store and not from this connection: a resumed
                                // conversation belongs to the workspace it was held in.
                                let parent = registry.parent_for(
                                    &session_id,
                                    None,
                                    brief.parent_session_id.as_deref(),
                                );
                                // Who it is for, from its own row: a session resumed after a restart comes back
                                // knowing whether a package or a one-shot made it.
                                match registry.create_as(
                                    &session_id,
                                    &brief.title,
                                    brief.wiring,
                                    parent,
                                    brief.origin,
                                ) {
                                    Ok(hub) => {
                                        // THE RESTORE IS ANNOUNCED HERE, BEFORE IT CAN START: a session is registered
                                        // when a head asks for it and opened later, so the wait has to be visible.
                                        if brief.items > 0 {
                                            hub.publish(SessionEvent::Filling {
                                                what: crate::RESTORING_ROWS.into(),
                                                unit: "rows".into(),
                                                done: 0,
                                                total: brief.items as u64,
                                            });
                                        }
                                        ServerFrame::Sessions {
                                            sessions: registry.list(),
                                            current: seat.hub.session_id(),
                                            created: Some(session_id),
                                            archived: registry.list_archived(),
                                        }
                                    }
                                    Err(e) => ServerFrame::Rejected {
                                        client_request_id,
                                        reason: e.to_string(),
                                        expected_seq: 0,
                                        actual_seq: seat.hub.head_seq(),
                                    },
                                }
                            }
                        },
                    }
                };
                writer.lock().unwrap().write(&f)?;
            }
            // Naming a session the daemon holds. A session that is only in the store is refused here
            // rather than renamed behind a resume.
            Ok(ClientFrame::RenameSession {
                client_request_id,
                session_id,
                title,
            }) => {
                let f = if registry.get(&session_id).is_none() {
                    ServerFrame::Rejected {
                        client_request_id,
                        reason: format!("{REJECT_UNKNOWN_SESSION} {session_id:?}"),
                        expected_seq: 0,
                        actual_seq: seat.hub.head_seq(),
                    }
                } else {
                    match registry.rename(&session_id, &title) {
                        Err(e) => ServerFrame::Rejected {
                            client_request_id,
                            reason: format!("not renamed: {e}"),
                            expected_seq: 0,
                            actual_seq: seat.hub.head_seq(),
                        },
                        Ok(()) => {
                            // On the renamed session's own log, so that every head watching *it*
                            // is told - not only the head that asked, and not only the session
                            // this connection is sitting in.
                            if let Some(hub) = registry.get(&session_id) {
                                hub.publish(crate::SessionEvent::SessionRenamed {
                                    title: title.clone(),
                                });
                            }
                            ServerFrame::Sessions {
                                sessions: registry.list(),
                                current: seat.hub.session_id(),
                                created: None,
                                archived: registry.list_archived(),
                            }
                        }
                    }
                };
                writer.lock().unwrap().write(&f)?;
            }
            // Out of sight, and kept. Unlike a rename this does NOT require the session to be live:
            // the session a picker wants to put away is usually not the one the head is in, and the
            // write is the store's. A live one is closed by `archive` as part of the act.
            Ok(ClientFrame::ArchiveSession {
                client_request_id,
                session_id,
                reason,
            }) => {
                let f = match registry.archive(&session_id, &reason, by_this_head.clone()) {
                    Err(e) => ServerFrame::Rejected {
                        client_request_id,
                        reason: format!("not archived: {e}"),
                        expected_seq: 0,
                        actual_seq: seat.hub.head_seq(),
                    },
                    Ok(()) => ServerFrame::Sessions {
                        sessions: registry.list(),
                        current: seat.hub.session_id(),
                        created: None,
                        archived: registry.list_archived(),
                    },
                };
                writer.lock().unwrap().write(&f)?;
            }
            Ok(ClientFrame::UnarchiveSession {
                client_request_id,
                session_id,
            }) => {
                let f = match registry.unarchive(&session_id) {
                    Err(e) => ServerFrame::Rejected {
                        client_request_id,
                        reason: format!("not unarchived: {e}"),
                        expected_seq: 0,
                        actual_seq: seat.hub.head_seq(),
                    },
                    Ok(()) => ServerFrame::Sessions {
                        sessions: registry.list(),
                        current: seat.hub.session_id(),
                        created: None,
                        archived: registry.list_archived(),
                    },
                };
                writer.lock().unwrap().write(&f)?;
            }
            Ok(ClientFrame::Switch {
                session_id,
                since_seq,
            }) => {
                match registry.resolve(&session_id) {
                    None => {
                        // Refused, and the connection stays where it is: a switch that
                        // half-happened would leave a head attached to nothing, which the
                        // mid-turn attach machinery cannot recover from.
                        let f = ServerFrame::Rejected {
                            client_request_id: format!("switch:{session_id}"),
                            reason: format!("{REJECT_UNKNOWN_SESSION} {session_id:?}"),
                            expected_seq: since_seq,
                            actual_seq: seat.hub.head_seq(),
                        };
                        writer.lock().unwrap().write(&f)?;
                    }
                    Some(next) if next.session_id() == seat.hub.session_id() => {
                        // Already here. Answered rather than ignored: "I pressed the key and
                        // nothing happened" is the report this avoids.
                        let f = ServerFrame::Sessions {
                            sessions: registry.list(),
                            current: seat.hub.session_id(),
                            created: None,
                            archived: registry.list_archived(),
                        };
                        writer.lock().unwrap().write(&f)?;
                    }
                    Some(next) => {
                        leave(&mut seat);
                        registry.set_default(&next.session_id());
                        seat = seat_in(
                            &registry,
                            next,
                            peer,
                            since_seq,
                            protocol_version,
                            &kind,
                            &identity,
                            &caps,
                            role,
                            &writer,
                        )?;
                    }
                }
            }
            // The operator's own call, admitted before it runs. The allowlist is enforced HERE, on
            // the connection's thread, before the worker sees the frame.
            Ok(ClientFrame::OperatorCall {
                client_request_id,
                expected_seq,
                call_id,
                name,
                arguments,
                execute,
            }) => {
                if !HEAD_RUN_TOOLS.contains(&name.as_str()) {
                    let f = ServerFrame::Rejected {
                        client_request_id,
                        reason: format!(
                            "`{name}` is not a call this door runs for the operator. It records \
                             what was run, and the names it accepts are {}. `bash` and `write` \
                             behind a composer's chord would put a shell one keystroke from \
                             where the operator is typing, and a corpus row could no longer \
                             say whether that was the guard's answer, the operator's act, or \
                             a shell. Nothing ran.",
                            HEAD_RUN_TOOLS.join(", ")
                        ),
                        expected_seq,
                        actual_seq: seat.hub.head_seq(),
                    };
                    writer.lock().unwrap().write(&f)?;
                } else {
                    // The identity, not the head id: the gate records `human:<who>`, and
                    // the row's `CallOrigin` carries the same string, so the two records
                    // name the actor the same way.
                    let who = seat
                        .hub
                        .identity_of(&seat.head_id)
                        .unwrap_or_else(|| seat.head_id.clone());
                    let f = seat.hub.submit(
                        &seat.head_id,
                        client_request_id,
                        expected_seq,
                        CommandKind::OperatorCall {
                            call_id,
                            name,
                            arguments,
                            who,
                            execute,
                        },
                    );
                    writer.lock().unwrap().write(&f)?;
                }
            }
            // What the operator's call produced. No `expected_seq`: this frame does not move the
            // session, it hands over a fact.
            Ok(ClientFrame::OperatorResult {
                call_id,
                outcome,
                payload,
            }) => {
                let f = seat.hub.submit(
                    &seat.head_id,
                    String::new(),
                    0,
                    CommandKind::OperatorResult {
                        call_id,
                        outcome,
                        payload,
                    },
                );
                writer.lock().unwrap().write(&f)?;
            }
            // The operator's own shell line: a `!` command the DAEMON runs. No allowlist, because
            // there is no tool name to check: the daemon mints the call itself.
            Ok(ClientFrame::OperatorShell {
                client_request_id,
                expected_seq,
                line,
            }) => {
                if crate::operator_shell_command(&line).is_none() {
                    let f = ServerFrame::Rejected {
                        client_request_id,
                        reason: format!(
                            "`{line}` is not a `!` command: the bang has to be the first \
                             character and something has to follow it. A line that does not \
                             start with `!` is a prompt. Nothing ran."
                        ),
                        expected_seq,
                        actual_seq: seat.hub.head_seq(),
                    };
                    writer.lock().unwrap().write(&f)?;
                } else {
                    // The identity, not the head id - the row's `CallOrigin` and the door's
                    // records name the actor the same way.
                    let who = seat
                        .hub
                        .identity_of(&seat.head_id)
                        .unwrap_or_else(|| seat.head_id.clone());
                    let f = seat.hub.submit(
                        &seat.head_id,
                        client_request_id,
                        expected_seq,
                        CommandKind::OperatorShell { line, who },
                    );
                    writer.lock().unwrap().write(&f)?;
                }
            }
            // The model's half of `!` completion, for a prefix the history has no match for: answered
            // here and now, off the queue.
            Ok(ClientFrame::SuggestShell {
                client_request_id,
                expected_seq: _,
                prefix,
            }) => {
                let lines = match registry.suggester() {
                    Some(s) => s.suggest(
                        &seat.hub,
                        &registry.wiring(&seat.hub.session_id()).workspace,
                        &prefix,
                    ),
                    None => Vec::new(),
                };
                let f = ServerFrame::ShellSuggestions {
                    client_request_id,
                    prefix,
                    lines,
                };
                writer.lock().unwrap().write(&f)?;
            }
            // A program that owns the screen, in a pane the daemon owns (`!term`). Not a command: it
            // appends no row and moves no transcript.
            Ok(ClientFrame::TermOpen { line, cols, rows }) => {
                let said = match crate::term_line(&line) {
                    // Not this verb at all. A head that sent one is a head this daemon does
                    // not understand, so it is told rather than ignored.
                    None => Err(format!(
                        "`{line}` is not a `!term` line: the verb is `!term`, and it has to be \
                         followed by whitespace. Nothing ran."
                    )),
                    // The verb with no command is ATTACH: the pane is the session's, so a person whose head
                    // lost the rectangle still has the program.
                    Some(crate::TermLine::Attach(pane)) => match registry.terminal() {
                        None => Err("this daemon has no terminal driver, so there is no pane \
                                     to attach to. Nothing was attached."
                            .to_string()),
                        Some(driver) => driver
                            .attach(&seat.hub.session_id(), pane, &seat.hub, cols, rows)
                            .map(drop),
                    },
                    // `!term close` is the ending, and it is the head's act: the head asks the operator to
                    // confirm and then sends this.
                    Some(crate::TermLine::Close(_)) => Err(
                        "`!term close` is not a command to run: it is how a pane is ENDED, and \
                         the head sends that as its own act (after asking). Nothing ran — a \
                         program called `close` is `!term command close`."
                            .to_string(),
                    ),
                    Some(crate::TermLine::Run(command)) => match registry.terminal() {
                        None => Err("this daemon has no terminal driver, so there is no pty to \
                                     run a screen program on. Nothing ran."
                            .to_string()),
                        Some(driver) => driver
                            .open(&seat.hub.session_id(), &seat.hub, command, cols, rows)
                            .map(drop),
                    },
                };
                if let Err(reason) = said {
                    writer
                        .lock()
                        .unwrap()
                        .write(&ServerFrame::TermEnded { pane: None, reason })?;
                }
            }
            // The operator's keys, verbatim. Not a command either, and for a sharper reason
            // than the pane's: a keystroke that queued behind a running turn would be a key that
            // arrives after the thing it was answering.
            Ok(ClientFrame::TermInput { pane, bytes }) => {
                if let Some(driver) = registry.terminal() {
                    // A failed write is the pty's far end being gone, which the pane's own
                    // reader thread is about to report with a better sentence than this arm
                    // could - so it is dropped here rather than turned into a second ending.
                    let _ = driver.input(&seat.hub.session_id(), pane, &bytes);
                }
            }
            // The pane's rectangle moved - the head's fact, since the daemon has no screen.
            // `TIOCSWINSZ` on the pty, and the kernel raises `SIGWINCH` for the program's
            // foreground process group by itself.
            Ok(ClientFrame::TermResize { pane, cols, rows }) => {
                if let Some(driver) = registry.terminal() {
                    let _ = driver.resize(&seat.hub.session_id(), pane, cols, rows);
                }
            }
            // The operator left. Idempotent and quiet when there is no pane: stop cannot be wrong about
            // anything.
            Ok(ClientFrame::TermClose { pane }) => {
                if let Some(driver) = registry.terminal() {
                    let _ = driver.close(&seat.hub.session_id(), pane);
                }
            }
            // What this session's pane is running, or nothing: a read, answered on this connection like
            // every other pane frame.
            Ok(ClientFrame::TermStatus) => {
                let panes = registry
                    .terminal()
                    .map(|driver| driver.status(&seat.hub.session_id()))
                    .unwrap_or_default();
                writer
                    .lock()
                    .unwrap()
                    .write(&ServerFrame::TermStatus { panes })?;
            }
            // A head names one decision and one half of its exchange; the daemon answers with the
            // bytes or with not recorded.
            Ok(ClientFrame::FetchDiagnostic { request_id, kind }) => {
                let body = registry.diagnostic(&request_id, kind);
                let total = body.as_ref().map(|b| b.len()).unwrap_or(0);
                let f = ServerFrame::Diagnostic {
                    request_id,
                    kind,
                    body,
                    total,
                };
                writer.lock().unwrap().write(&f)?;
            }
            Ok(ClientFrame::Settings) => {
                let hub = &seat.hub;
                // The rows are built from the box's files, which move under a running daemon. The
                // session is asked first, and a file that moved is pushed a moment after this answer.
                registry.follow_settings(&hub.session_id());
                answer_settings(&writer, || registry.settings(&hub.session_id()))?;
            }
            Ok(ClientFrame::PollUsage) => {
                let session_id = seat.hub.session_id();
                registry.follow_settings(&session_id);
                registry.poll_usage(&session_id);
            }
            Ok(ClientFrame::Peek { session_id, shape }) => {
                // A read, not a move: the seat, its acks and its live events are untouched, and the
                // answer is the session's scrollback.
                match registry.resolve(&session_id) {
                    Some(hub) => {
                        let head = protocol_version;
                        let (events, snapshot) = match shape {
                            PeekShape::Rows => (
                                Vec::new(),
                                Some(Box::new(crate::compat::snapshot_for(head, hub.snapshot()))),
                            ),
                            PeekShape::Events => {
                                let retained = hub.retained();
                                let (kept, _) =
                                    crate::scrub::scrub_replay(retained.iter(), &retained);
                                let kept = kept
                                    .iter()
                                    .map(|e| crate::compat::event_for(head, e).into_owned())
                                    .collect();
                                (kept, None)
                            }
                        };
                        let f = ServerFrame::Peeked {
                            session_id: hub.session_id(),
                            dropped: hub.dropped(),
                            events,
                            snapshot,
                        };
                        writer.lock().unwrap().write(&f)?;
                    }
                    None => {
                        // A stored session this daemon does not hold is still readable when the
                        // head asked for rows: the store is the read-only half Peek's contract
                        // promises, and nothing is opened or woken by it.
                        if let (PeekShape::Rows, Some(snapshot)) =
                            (shape, registry.stored_snapshot(&session_id))
                        {
                            let head = protocol_version;
                            let f = ServerFrame::Peeked {
                                session_id,
                                dropped: 0,
                                events: Vec::new(),
                                snapshot: Some(Box::new(crate::compat::snapshot_for(
                                    head, snapshot,
                                ))),
                            };
                            writer.lock().unwrap().write(&f)?;
                        } else {
                            let f = ServerFrame::Rejected {
                                client_request_id: format!("peek:{session_id}"),
                                reason: format!("{REJECT_UNKNOWN_SESSION} {session_id:?}"),
                                expected_seq: 0,
                                actual_seq: seat.hub.head_seq(),
                            };
                            writer.lock().unwrap().write(&f)?;
                        }
                    }
                }
            }
            Ok(ClientFrame::FetchRow {
                session_id,
                row,
                at,
                len,
            }) => {
                // A read, not a move, the same contract `Peek` keeps: both live in this arm of the match
                // rather than on the queue.
                let Some(hub) = registry.resolve(&session_id) else {
                    let f = ServerFrame::Rejected {
                        client_request_id: format!("fetchrow:{session_id}/{row}"),
                        reason: format!("{REJECT_UNKNOWN_SESSION} {session_id:?}"),
                        expected_seq: 0,
                        actual_seq: seat.hub.head_seq(),
                    };
                    writer.lock().unwrap().write(&f)?;
                    continue;
                };
                // The view first, then the store: the view is one lock and a `Vec` index, so it is the
                // fast path for a row this daemon already holds.
                let full = hub
                    .row_body_at(row)
                    .or_else(|| registry.row_body_from_store(&session_id, row));
                let (body, total, at) = match full {
                    Some(full) => {
                        let total = full.len();
                        let start = clamp_char(&full, at.min(total));
                        let want = len.min(MAX_FETCH_ROW);
                        let end = clamp_char(&full, (start + want).min(total));
                        (Some(full[start..end].to_string()), total, start)
                    }
                    // Nowhere holds it: past the end of the session, or a store this daemon
                    // cannot reach. `None` rather than an empty string, because "nobody has it"
                    // and "it is empty" must not look alike.
                    None => (None, 0, 0),
                };
                let f = ServerFrame::RowFetched {
                    session_id,
                    row,
                    at,
                    body,
                    total,
                };
                writer.lock().unwrap().write(&f)?;
            }
            Ok(ClientFrame::FetchRows {
                session_id,
                from,
                count,
                transcript,
            }) => {
                let Some(hub) = registry.resolve(&session_id) else {
                    let f = ServerFrame::Rejected {
                        client_request_id: format!("fetchrows:{session_id}/{from}"),
                        reason: format!("{REJECT_UNKNOWN_SESSION} {session_id:?}"),
                        expected_seq: 0,
                        actual_seq: seat.hub.head_seq(),
                    };
                    writer.lock().unwrap().write(&f)?;
                    continue;
                };
                let want = count.min(MAX_FETCH_ROWS);
                let mut rows: Vec<(usize, crate::view::SnapshotItem)> = Vec::new();
                // A page of an EARLIER transcript - the rows a fork did not carry, which a head keeps
                // on the screen as history - is the store's alone: the daemon's view is the transcript
                // the session speaks now, and its ordinals name that one. Asked by name, so no ordinal
                // of one transcript can be read as a row of another.
                if let Some(earlier) = &transcript {
                    rows = registry.rows_from_store_in(earlier, from, want);
                } else {
                    let mut row = from;
                    while rows.len() < want {
                        let Some(item) = hub.row_at(row) else {
                            // The first ordinal the view cannot answer, so the rest of the page is
                            // the store's: one read for the page rather than one per row.
                            rows.extend(registry.rows_from_store(
                                &session_id,
                                row,
                                want - rows.len(),
                            ));
                            break;
                        };
                        rows.push((row, item));
                        row += 1;
                    }
                }
                // The page is bounded in BYTES as well as rows, and it gives up its OLDEST rows.
                // The rows nearest the window are the ones the reader scrolling up is next to, and a
                // page that kept its head would no longer join the window it was asked for.
                let mut bytes = 0;
                let mut keep = 0;
                for (_, it) in rows.iter().rev() {
                    let b = it.item.as_ref().map_or(0, |i| i.bytes());
                    if keep > 0 && bytes + b > MAX_FETCH_BYTES {
                        break;
                    }
                    bytes += b;
                    keep += 1;
                }
                rows.drain(..rows.len().saturating_sub(keep));
                // The ordinal the page really starts at: a source that could not hand over its first
                // row answered from a later one, and the head places a page by what it is told here.
                let starts = rows.first().map(|(at, _)| *at).unwrap_or(from);
                let mut rows: Vec<_> = rows.into_iter().map(|(_, r)| r).collect();
                crate::compat::rows_for(protocol_version, &mut rows);
                let f = ServerFrame::RowsFetched {
                    session_id: hub.session_id(),
                    from: starts,
                    rows,
                    transcript,
                };
                writer.lock().unwrap().write(&f)?;
            }
            Ok(ClientFrame::Search {
                query,
                session,
                all,
                from,
                count,
            }) => {
                // A project's search is the ASKING session's project: the head asked from the
                // conversation it has open, and a folder it never mentioned is not one to search.
                let workspace = registry.wiring(&seat.hub.session_id()).workspace;
                let answer = registry.search(
                    &workspace,
                    session.as_deref(),
                    &query,
                    all,
                    from,
                    count.min(SEARCH_HITS_MAX),
                );
                let f = match answer {
                    Some(a) => ServerFrame::Searched {
                        query,
                        session,
                        from,
                        hits: a.hits,
                        more: a.more,
                        scanned: a.scanned,
                        sessions: a.sessions,
                        why: None,
                    },
                    // Said, not silently empty: a count of zero is a different answer from
                    // *this daemon cannot search at all*.
                    None => ServerFrame::Searched {
                        query,
                        session,
                        from,
                        hits: Vec::new(),
                        more: false,
                        scanned: 0,
                        sessions: 0,
                        why: Some(
                            "this daemon has no session store, so it has no conversations to search"
                                .into(),
                        ),
                    },
                };
                writer.lock().unwrap().write(&f)?;
            }
            Ok(ClientFrame::Prompt {
                client_request_id,
                expected_seq,
                text,
                attachments,
                context,
                from,
                delivery,
            }) => {
                // A prompt is somebody at that window: it is the other half of the sign a head
                // gives that a person is looking, and it refreshes the grace even for a
                // terminal that said it lost focus a moment ago. An ack is NOT this - a head keeps
                // up with the stream whether or not anyone is reading it.
                seat.hub.note_head_spoke(&seat.head_id);
                let f = seat.hub.submit(
                    &seat.head_id,
                    client_request_id,
                    expected_seq,
                    CommandKind::Prompt {
                        text,
                        attachments,
                        context,
                        from: crate::peer::resolve_from(role, &identity, from),
                        delivery,
                    },
                );
                writer.lock().unwrap().write(&f)?;
            }
            Ok(ClientFrame::SetOperatorTodos {
                client_request_id,
                expected_seq,
                items,
                moved,
            }) => {
                // Not gated and not a decision: the operator's own list is their own authoring,
                // the same trust as a prompt. `moved` is the same act one row over - a state on
                // a row they did not write, never a membership, so no row is added or reworded.
                let f = seat.hub.submit(
                    &seat.head_id,
                    client_request_id,
                    expected_seq,
                    CommandKind::SetOperatorTodos { items, moved },
                );
                writer.lock().unwrap().write(&f)?;
            }
            Ok(ClientFrame::DriverTodos {
                client_request_id,
                expected_seq,
                from,
                rows,
            }) => {
                // The handle the head declared, else its identity: a row always has an author.
                let from = if from.trim().is_empty() {
                    seat.hub
                        .identity_of(&seat.head_id)
                        .unwrap_or_else(|| seat.head_id.clone())
                } else {
                    from
                };
                let f = seat.hub.submit(
                    &seat.head_id,
                    client_request_id,
                    expected_seq,
                    CommandKind::DriverTodos { from, rows },
                );
                writer.lock().unwrap().write(&f)?;
            }
            Ok(ClientFrame::WithdrawPrompts {
                client_request_id,
                expected_seq,
            }) => {
                let f = seat.hub.submit(
                    &seat.head_id,
                    client_request_id,
                    expected_seq,
                    CommandKind::WithdrawPrompts,
                );
                writer.lock().unwrap().write(&f)?;
            }
            Ok(ClientFrame::WithdrawPrompt {
                client_request_id,
                expected_seq,
                target,
            }) => {
                let f = seat.hub.submit(
                    &seat.head_id,
                    client_request_id,
                    expected_seq,
                    CommandKind::WithdrawPrompt { target },
                );
                writer.lock().unwrap().write(&f)?;
            }
            // Closing ONE session does not go through the command queue either, for `Stop`'s reason:
            // the worker may be inside a turn.
            Ok(ClientFrame::CloseSession {
                client_request_id,
                expected_seq: _,
                who,
                reason,
                session_id,
            }) => {
                // The seat's own session unless the frame names another: a head's `/close ID` is an
                // act on a row it is looking at, and every other caller means where it stands.
                let named = !session_id.trim().is_empty();
                let session = match named {
                    false => seat.hub.session_id(),
                    true => session_id.trim().to_string(),
                };
                let Some(hub) = registry.get(&session) else {
                    let f = ServerFrame::Rejected {
                        client_request_id,
                        reason: format!(
                            "{session} is not a session this daemon holds, so there is nothing here \
                             to close. A session already closed is in the store: `letibot \
                             --sessions --archived` lists what is out of sight."
                        ),
                        expected_seq: 0,
                        actual_seq: seat.hub.head_seq(),
                    };
                    writer.lock().unwrap().write(&f)?;
                    continue;
                };
                // The caller's own reason, because there are two callers and they mean different
                // things: a migration carries the rows elsewhere, a bridge's stop settles a
                // placement. A head reading the log is owed the one that is true.
                let why = match reason.trim().trim_end_matches('.') {
                    "" => String::new(),
                    words => format!(" because {words}"),
                };
                // On the closed session's own log, so the heads WATCHING it are told too - not only
                // the connection that asked, which for a named close is usually another session.
                hub.warn(
                    "session_closed",
                    format!(
                        "`{who}` closed this session{why}. Nothing here is deleted: the rows stay \
                         in the store, so `letibot --session <id>` reopens it, and what a \
                         placement committed comes home as its branch. A head left attached is \
                         detached — a conversation that has moved on is not one to keep typing \
                         into."
                    ),
                );
                // Closed before it is acked: `--migrate` copies the session the moment it reads
                // `Accepted`, so the answer has to mean the rows are already written.
                let seq = seat.hub.head_seq();
                // WHO closed it, from the role the socket decided at ATTACH: a person's close ends
                // the work under the session, while the reaper's own close is asked for by nobody
                // and leaves its children resumable. `Role::of` admits the bridge's `remote` head
                // as an operator's, so a seat's `leticode_stop` is a person's act.
                let held = registry.close_session(&session, by_this_head.clone());
                // And then whatever the close left that the worker may never reach: a turn inside a
                // tool call holds the harness, and the VM that tool was using goes with this answer
                // rather than with a `Work::Close` the worker cannot serve while it is stuck.
                if held && let Some(settler) = registry.close_settler() {
                    settler.closed(&session);
                }
                let f = match named {
                    // A named close changes which sessions are LIVE, and the head that asked is
                    // looking at a list: answered with the list, so its row stops saying held.
                    true => ServerFrame::Sessions {
                        sessions: registry.list(),
                        current: seat.hub.session_id(),
                        created: None,
                        archived: registry.list_archived(),
                    },
                    false => crate::protocol::ServerFrame::Accepted {
                        client_request_id,
                        seq,
                        note: crate::protocol::NOTE_SESSION_CLOSED.into(),
                    },
                };
                writer.lock().unwrap().write(&f)?;
            }
            // The stop does NOT go through the command queue: one worker drains that queue and a
            // running turn owns it, so a stop queued behind a turn never arrives.
            Ok(ClientFrame::Stop {
                client_request_id,
                expected_seq: _,
                who,
            }) => {
                for brief in registry.list() {
                    if let Some(hub) = registry.get(&brief.session_id) {
                        hub.warn(
                            "daemon_stopping",
                            format!(
                                "`{who}` asked this daemon to stop. Every head detaches, \
                                 the socket goes, and the session is on disk — `letibot \
                                 --continue` reopens it. A turn already generating is \
                                 INTERRUPTED rather than waited for — it ends at its next \
                                 token, its partial output is kept, and nothing new is \
                                 started."
                            ),
                        );
                    }
                }
                // What this stop is about to end is SAID FIRST, before the ack: the sentence a head
                // needs is what the daemon killed, not what it was asked to.
                registry.announce_runs_ending();
                // Acked before the close, because after it there is no socket to ack on and a
                // head waiting for one would wait forever.
                let f = crate::protocol::ServerFrame::Accepted {
                    client_request_id,
                    seq: seat.hub.head_seq(),
                    note: crate::protocol::NOTE_STOPPING.into(),
                };
                writer.lock().unwrap().write(&f)?;
                registry.close();
                return Ok(());
            }
            Ok(ClientFrame::Interrupt {
                client_request_id,
                expected_seq,
                reason,
            }) => {
                // The launcher interrupts every turn before its SIGTERM: the stop starts here, or
                // the children it stops read as stopped by a hand nobody stood behind. Its cause
                // is the daemon's own going, so what it stops stays resumable.
                let by = if identity == crate::registry::STOP_FORCE_OPENER {
                    registry.begin_stop();
                    crate::stop::StopCause::DaemonStop
                } else {
                    by_this_head.clone()
                };
                let f = seat.hub.submit(
                    &seat.head_id,
                    client_request_id,
                    expected_seq,
                    CommandKind::Interrupt { reason, by },
                );
                writer.lock().unwrap().write(&f)?;
            }
            Ok(ClientFrame::Promote {
                client_request_id,
                expected_seq,
            }) => {
                // Two halves: the flag the `bash` wait loop honours mid-turn, and the queued command
                // that announces the between-turn interrupt.
                seat.hub.request_promote_from(&seat.head_id);
                let f = seat.hub.submit(
                    &seat.head_id,
                    client_request_id,
                    expected_seq,
                    CommandKind::Promote,
                );
                writer.lock().unwrap().write(&f)?;
            }
            Ok(ClientFrame::CompactSession {
                client_request_id,
                expected_seq,
            }) => {
                let f = seat.hub.submit(
                    &seat.head_id,
                    client_request_id,
                    expected_seq,
                    CommandKind::Compact,
                );
                writer.lock().unwrap().write(&f)?;
            }
            Ok(ClientFrame::ReseatSession {
                client_request_id,
                expected_seq,
                summarise,
                at_compaction,
            }) => {
                let kind = match at_compaction {
                    true => CommandKind::ReseatAtCompaction,
                    false => CommandKind::Reseat { summarise },
                };
                let f = seat
                    .hub
                    .submit(&seat.head_id, client_request_id, expected_seq, kind);
                writer.lock().unwrap().write(&f)?;
            }
            Ok(ClientFrame::Mode {
                client_request_id,
                expected_seq,
                name,
                consented,
            }) => {
                let f = seat.hub.submit(
                    &seat.head_id,
                    client_request_id,
                    expected_seq,
                    CommandKind::Mode { name, consented },
                );
                writer.lock().unwrap().write(&f)?;
            }
            // The ASK and the person's answer to it both ride the command queue like `Mode` does: the
            // worker is the one writer of a session's transcript.
            Ok(ClientFrame::ModeConfirm {
                client_request_id,
                expected_seq,
                name,
                // Named apart: `seat` is the connection's own struct everywhere in this arm, and the
                // frame's field is a string saying WHO is asking.
                seat: from_seat,
            }) => {
                let f = seat.hub.submit(
                    &seat.head_id,
                    client_request_id,
                    expected_seq,
                    CommandKind::ModeConfirm {
                        name,
                        seat: from_seat,
                    },
                );
                writer.lock().unwrap().write(&f)?;
            }
            Ok(ClientFrame::ModeConsent {
                client_request_id,
                expected_seq,
                req_id,
                yes,
            }) => {
                let f = seat.hub.submit(
                    &seat.head_id,
                    client_request_id,
                    expected_seq,
                    CommandKind::ModeConsent { req_id, yes },
                );
                writer.lock().unwrap().write(&f)?;
            }
            // The asker's take-back rides the queue too, for the ask the worker already took; one
            // still on the queue is taken off at `submit`, before it reaches anybody.
            Ok(ClientFrame::ModeWithdraw {
                client_request_id,
                expected_seq,
                ask,
            }) => {
                let f = seat.hub.submit(
                    &seat.head_id,
                    client_request_id,
                    expected_seq,
                    CommandKind::ModeWithdraw { ask },
                );
                writer.lock().unwrap().write(&f)?;
            }
            Ok(ClientFrame::ReadJobOutput {
                client_request_id,
                job,
                offset,
            }) => {
                // Answered here and now, off the queue, for `ListJobs`'s reason, when the session's
                // host still holds the job.
                if let Some(event) = registry.job_output(&seat.hub.session_id(), &job, offset) {
                    seat.hub.publish(event);
                    continue;
                }
                let f = seat.hub.submit(
                    &seat.head_id,
                    client_request_id,
                    seat.hub.head_seq(),
                    CommandKind::ReadJobOutput { job, offset },
                );
                writer.lock().unwrap().write(&f)?;
            }
            Ok(ClientFrame::ReadSeatJobOutput {
                client_request_id: _,
                seat: seat_key,
                handle,
                offset,
            }) => {
                // A Claude Code seat's job is no session's to queue for: its row and its log are
                // the daemon's own store and run directory, so the read is answered here and now
                // (`docs/seat-job-output.md`). A refusal is a `Warning` with the code naming the
                // read, as a refused session job output is.
                match registry.seat_job_output(&seat_key, &handle, offset) {
                    Some(event) => {
                        seat.hub.publish(event);
                    }
                    None => {
                        let why = format!(
                            "no job {handle} in seat {seat_key}, or its log is not a file under the \
                             daemon's own run directory"
                        );
                        seat.hub.warn("seat_job_refused", why);
                    }
                }
                continue;
            }
            Ok(ClientFrame::Slash {
                client_request_id,
                expected_seq,
                line,
            }) => {
                let f = seat.hub.submit(
                    &seat.head_id,
                    client_request_id,
                    expected_seq,
                    CommandKind::Slash { line },
                );
                writer.lock().unwrap().write(&f)?;
            }
            // An operator's mark: answered HERE, on this thread, and never queued - the worker
            // may be pinned, and a mark that waits lands on the wrong turn.
            Ok(ClientFrame::Feedback {
                at_ms,
                polarity,
                note,
                item_id,
            }) => {
                crate::metrics_tap::mark(
                    &seat.hub,
                    &kind,
                    &identity,
                    at_ms,
                    &polarity,
                    &note,
                    item_id.as_deref(),
                );
            }
            Ok(ClientFrame::Answer {
                client_request_id,
                req_id,
                option_id,
                pattern,
                note,
            }) => {
                let f = seat.hub.submit(
                    &seat.head_id,
                    client_request_id,
                    0,
                    CommandKind::Answer {
                        req_id,
                        reply: Reply::Permission {
                            option_id,
                            pattern,
                            note,
                            // The hub decides it from the head that sent it.
                            bounded: false,
                        },
                    },
                );
                writer.lock().unwrap().write(&f)?;
            }
            // A question's answer, not a permission's. Same command, same `req_id`, different
            // payload - and `Hub::submit` refuses a malformed one by name rather than letting it
            // settle the question.
            Ok(ClientFrame::AnswerQuestion {
                client_request_id,
                req_id,
                answer,
            }) => {
                let f = seat.hub.submit(
                    &seat.head_id,
                    client_request_id,
                    0,
                    CommandKind::Answer {
                        req_id,
                        reply: Reply::Question(answer),
                    },
                );
                writer.lock().unwrap().write(&f)?;
            }
            // A todo row's question, answered. A command and not a sink delivery: nothing is
            // blocked waiting for it, and the board it changes is the worker's (or, mid-turn,
            // the steering poll's).
            Ok(ClientFrame::AnswerTodo {
                client_request_id,
                content,
                question,
                answer,
            }) => {
                let f = seat.hub.submit(
                    &seat.head_id,
                    client_request_id,
                    0,
                    CommandKind::AnswerTodo {
                        content,
                        question,
                        answer,
                    },
                );
                writer.lock().unwrap().write(&f)?;
            }
            // A plugin pane, opened or keyed: the daemon half of the stack is the layers, the looks
            // and the gate, and all three are the harness's.
            Ok(ClientFrame::PaneOpen { pane, w, h }) => {
                let session_id = seat.hub.session_id();
                if let Some(driver) = registry.pane_driver(&session_id) {
                    driver.open(&session_id, &seat.hub, &pane, (w, h));
                }
            }
            // The head closed the pane: the daemon drops it from the refresh clock. Nothing is
            // answered - the head that stopped drawing it is the one that said so - and a pane
            // this session never had is not an error.
            Ok(ClientFrame::PaneClose { pane }) => {
                let session_id = seat.hub.session_id();
                if let Some(driver) = registry.pane_driver(&session_id) {
                    driver.close(&session_id, &pane);
                }
            }
            Ok(ClientFrame::PaneAction { pane, item, action }) => {
                let session_id = seat.hub.session_id();
                if let Some(driver) = registry.pane_driver(&session_id) {
                    driver.action(&session_id, &seat.hub, &pane, &item, &action);
                }
            }
            // The seatless read is a connection's first frame and nothing else. This connection has
            // a seat, and a seated connection already answers the same list with `ListSessions`.
            Ok(ClientFrame::SessionBriefs) => {
                let f = ServerFrame::Rejected {
                    client_request_id: String::new(),
                    reason: "the session list read without a seat is a connection's first frame: \
                             this connection holds a seat, so `ListSessions` answers it"
                        .to_string(),
                    expected_seq: 0,
                    actual_seq: seat.hub.head_seq(),
                };
                writer.lock().unwrap().write(&f)?;
            }
            // A head going away is the normal case and says nothing.
            Err(WireError::Eof) => break Ok(()),
            // Anything else is said before the connection goes: hanging up in silence is how a
            // version skew presents itself.
            Err(e) => {
                let reason = format!(
                    "this connection sent a frame this daemon could not read ({e}). \
                     This daemon speaks protocol {PROTOCOL_VERSION}; a head built \
                     against a newer one will do this on the first frame the two do \
                     not share. Restart the daemon so both halves are the same build.",
                );
                if let Ok(mut w) = writer.lock() {
                    let _ = w.write(&ServerFrame::Bye { reason });
                }
                break Err(e);
            }
        }
    };

    seat.hub.detach(&seat.head_id);
    if let Some(p) = seat.pump.take() {
        let _ = p.join();
    }
    result
}

fn selection_frame(
    session_id: String,
    row: crate::registry::SelectionRow,
    client_request_id: Option<String>,
    stale: bool,
) -> ServerFrame {
    ServerFrame::Selection {
        session_id,
        rev: row.rev,
        selection: row.json,
        by: row.by,
        client_request_id,
        stale,
    }
}

/// Attach to `hub`, send the `Hello`, hand over the backlog and start the pump: the whole of
/// *you are now in this session*, in one place.
#[allow(clippy::too_many_arguments)]
fn seat_in(
    registry: &Arc<Registry>,
    hub: Arc<Hub>,
    peer: crate::peer::Peer,
    since_seq: u64,
    head_protocol: u32,
    kind: &str,
    identity: &str,
    caps: &crate::protocol::Caps,
    role: crate::peer::Role,
    writer: &Arc<Mutex<FrameWriter<UnixStream>>>,
) -> Result<Seat, WireError> {
    // A tool call's command attaches only to reach `sudo`'s askpass door, and a seat is the way
    // there. The rest of a head's estate is not the password's business: no snapshot, no session
    // list, no wiring, no events and no vote.
    let inside = peer.inside;
    let mut held = caps.clone();
    if inside {
        held.can_decide = false;
    }
    // The asks no other head could answer go on the main session first, so its snapshot has them.
    registry.pending_asks().deliver(&hub);
    let a = hub.attach_as(kind, identity, held, since_seq, role);
    let head_id = a.head_id.clone();
    let mut older = crate::compat::OlderHead::new(head_protocol, a.snapshot.as_ref());
    let session_id = hub.session_id();
    // What this session's harness found about its frozen prefix, said NOW: the comparison is
    // made when the harness opens, and this is the one moment to say it.
    if let Some(said) = registry.stale_prefix(&session_id) {
        hub.warn("prefix_stale", said);
    }
    if registry.reseat_at_compaction(&session_id) {
        hub.warn(
            crate::registry::RESEAT_AT_COMPACTION,
            crate::registry::RESEAT_AT_COMPACTION_SAID,
        );
    }
    // And that this daemon's binary is older than the store it is serving. The store's floor is
    // the other half of that, said at the door.
    if let Some(said) = registry.store_older() {
        hub.warn("store_newer", said);
    }
    // The protocol skew, said HERE - before the `Hello` is written - because the `Hello` is what a
    // head reads as "attached". Said after it, the warning is appended to the hub only once this
    // thread is scheduled again, and a head that had already read the `Hello` can say whatever it
    // says first; the fact then arrives after the thing it qualifies, or is beaten to the stream
    // entirely. Before the write, the append cannot lose: the head cannot react to bytes that have
    // not gone out. Once per head, like the three above it.
    if head_protocol != PROTOCOL_VERSION && registry.first_skew_for(&session_id, identity) {
        let which = if head_protocol > PROTOCOL_VERSION {
            "newer"
        } else {
            "older"
        };
        hub.warn(
            "protocol_skew",
            format!(
                "a head attached speaking protocol {head_protocol}, {which} than this daemon's \
                 {PROTOCOL_VERSION}, and was served rather than refused: the two builds are not \
                 the same install. Frames the other half cannot read are reported as they arrive \
                 and skipped, and the rest of the stream is unaffected. Restart both halves from \
                 one build (`letibot --stop`, then `letibot`) to make them agree."
            ),
        );
    }
    {
        let mut w = writer.lock().unwrap();
        // A head this daemon registered but could not tell it is here must not stay registered: the
        // `Hello` and the backlog go out, and a failure detaches.
        let wrote = w
            .write(&ServerFrame::Hello {
                protocol_version: PROTOCOL_VERSION,
                session_id: session_id.clone(),
                head_id: head_id.clone(),
                dropped: a.dropped,
                snapshot: if inside {
                    None
                } else {
                    a.snapshot
                        .map(|s| Box::new(crate::compat::snapshot_for(head_protocol, s)))
                },
                resumed_from: a.resumed_from,
                scrubbed: a.scrubbed,
                wiring: if inside {
                    Default::default()
                } else {
                    registry.wiring(&session_id)
                },
                sessions: if inside { Vec::new() } else { registry.list() },
            })
            .and_then(|()| {
                // A tool call is handed no backlog: it is not a head, so there is no history for it.
                if inside {
                    return Ok(());
                }
                let mut out = Ok(());
                for env in a.backlog.iter().filter_map(|e| older.translate(e)) {
                    out = w.write(&ServerFrame::Event(env.into_owned()));
                    if out.is_err() {
                        break;
                    }
                }
                // Not sent below the frame's own version, which the head cannot decode, nor to a
                // head that asked for nothing. A head that asked waits for the answer, so an empty
                // `accepted` is sent too: it is how "none of those" is said.
                let accepted = crate::protocol::accepted_features(&caps.features);
                if out.is_ok()
                    && head_protocol >= crate::protocol::QUEUE_PROMPT_SINCE
                    && !caps.features.is_empty()
                {
                    out = w.write(&ServerFrame::Features { accepted });
                }
                out
            });
        if let Err(e) = wrote {
            hub.detach(&head_id);
            return Err(e);
        }
    }

    // And the panes this session has, so a head that has just arrived has a list with titles
    // before anybody opens one.
    if let Some(driver) = registry.pane_driver(&session_id) {
        driver.attach(&session_id, &hub);
    }

    let switching = Arc::new(AtomicBool::new(false));
    // A tool call gets no pump: every event here belongs to a head, and this seat is not one.
    let pump = if inside {
        None
    } else {
        let hub = hub.clone();
        let writer = writer.clone();
        let head_id = head_id.clone();
        let switching = switching.clone();
        std::thread::Builder::new()
            .name("head-pump".into())
            .spawn(move || {
                loop {
                    let d = hub.next_batch(&head_id, 256);
                    let mut w = match writer.lock() {
                        Ok(w) => w,
                        Err(p) => p.into_inner(),
                    };
                    let r = match d {
                        Delivery::Frames(frames) => {
                            // Frames that are not the record: the pane's byte stream. They go ahead of the
                            // events because a terminal that falls behind is a terminal that is wrong.
                            let mut r = Ok(());
                            for f in frames {
                                if matches!(f, ServerFrame::Selection { .. })
                                    && head_protocol < crate::protocol::SELECTION_SINCE
                                {
                                    continue;
                                }
                                r = w.write(&f);
                                if r.is_err() {
                                    break;
                                }
                            }
                            r
                        }
                        Delivery::Events(b) => {
                            let sent: Vec<_> = b
                                .events()
                                .iter()
                                .filter_map(|e| older.translate(e))
                                .collect();
                            w.write_all(sent.iter().map(|e| EventOut::Event(e)))
                        }
                        Delivery::Resync {
                            reason,
                            dropped,
                            snapshot,
                            scrubbed,
                        } => {
                            older.seed(Some(&snapshot));
                            w.write(&ServerFrame::Resync {
                                reason,
                                dropped,
                                snapshot: Box::new(crate::compat::snapshot_for(
                                    head_protocol,
                                    *snapshot,
                                )),
                                scrubbed,
                            })
                        }
                        Delivery::Closed => {
                            // Two very different things arrive here: the daemon is going away, or
                            // this head has left for another session. Only the first is a `Bye`.
                            if !switching.load(Ordering::SeqCst) {
                                // And the hub may have a reason of its own: a daemon that was
                                // started for a session it could not open says which process holds
                                // it, where, and how to open it there - not "shutting down".
                                let reason = hub
                                    .closing_reason()
                                    .unwrap_or_else(|| "daemon shutting down".to_string());
                                let _ = w.write(&ServerFrame::Bye { reason });
                            }
                            return;
                        }
                    };
                    if r.is_err() {
                        return;
                    }
                }
            })
            .ok()
    };

    Ok(Seat {
        hub,
        head_id,
        switching,
        pump,
    })
}

/// [`ServerFrame::Event`] by reference: the same bytes on the wire without a clone of the event.
#[derive(serde::Serialize)]
#[serde(tag = "frame", rename_all = "snake_case")]
enum EventOut<'a> {
    Event(&'a crate::event::Envelope),
}

#[cfg(test)]
mod event_out_tests {
    use super::*;

    #[test]
    fn the_borrowed_event_frame_is_the_owned_one() {
        let env = crate::event::Envelope {
            session_id: "s-1".into(),
            seq: 7,
            ts: 1234,
            event: crate::testing::warn("w"),
        };
        assert_eq!(
            serde_json::to_string(&EventOut::Event(&env)).unwrap(),
            serde_json::to_string(&ServerFrame::Event(env.clone())).unwrap()
        );
    }
}

/// Detach from the session this seat is in, and stop its pump, without telling the head the
/// daemon is going away.
fn leave(seat: &mut Seat) {
    seat.switching.store(true, Ordering::SeqCst);
    // `detach` is what wakes the pump: `next_batch` returns `Closed` for a head id that is no
    // longer registered.
    seat.hub.detach(&seat.head_id);
    if let Some(p) = seat.pump.take() {
        let _ = p.join();
    }
}

/// The id a `NewSession` asked for, or a fresh one. A caller that names an id has already written
/// something down under it (a package's owner row, its worktree, the branch `pk/<sid8>/<name>`),
/// so a taken id is refused rather than quietly replaced.
fn named_id(want: Option<String>, registry: &Arc<Registry>) -> Result<String, String> {
    match want.map(|w| w.trim().to_string()).filter(|w| !w.is_empty()) {
        Some(id) => {
            if registry.get(&id).is_some() {
                return Err(format!(
                    "`{id}` is already a session of this daemon: an id another session holds is \
                     not one a second can be opened on"
                ));
            }
            if !id.starts_with("s-") || id.len() > 64 {
                return Err(format!(
                    "`{id}` is not a session id: ids are `s-` and then their mint, and a caller \
                     that names one is taken at its word"
                ));
            }
            Ok(id)
        }
        None => Ok(mint_session_id(registry)),
    }
}

/// A new session id, unique in this registry: monotonic wall-clock nanos, with a counter behind
/// them for the case where the clock does not move.
fn mint_session_id(registry: &Arc<Registry>) -> String {
    let base = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let mut id = format!("s-{base}");
    let mut n = 0;
    while registry.get(&id).is_some() {
        n += 1;
        id = format!("s-{base}-{n}");
    }
    id
}

#[cfg(test)]
mod room_push_tests {
    use super::*;
    use crate::protocol::{Caps, ClientFrame, PROTOCOL_VERSION, ServerFrame};
    use crate::registry::{RoomChatFanout, RoomChatSeat};
    use std::time::{Duration, Instant};

    /// A daemon with one session and a chat seat that keeps the fan-out it is handed, the way the
    /// operator's seat keeps it: the push path is the seat's, and this is the shortest way to reach
    /// the same one without a coordinator.
    fn daemon() -> (Arc<Registry>, Arc<Mutex<Option<RoomChatFanout>>>) {
        let registry = Registry::new();
        registry
            .create(
                "s-1",
                "one",
                SessionWiring {
                    model: "qwen3-4b".into(),
                    dialect: "qwen".into(),
                    endpoint: "127.0.0.1:8080".into(),
                    workspace: "/tmp/ws".into(),
                },
            )
            .expect("create");
        let held: Arc<Mutex<Option<RoomChatFanout>>> = Arc::default();
        let seat = {
            let slot = Arc::clone(&held);
            let ask: crate::registry::RoomChatAsk = Arc::new(
                |_head: &str, _op: serde_json::Value| serde_json::json!({"type": "rooms"}),
            );
            let gone: crate::registry::RoomChatGone = Arc::new(|_head: &str| {});
            RoomChatSeat {
                ask,
                gone,
                attach: Arc::new(move |fanout: RoomChatFanout| {
                    *slot.lock().unwrap() = Some(fanout);
                }),
                attach_marks: Arc::new(|_| {}),
            }
        };
        registry.set_room_chat(seat);
        (registry, held)
    }

    /// One head attached to the daemon, its reader left on a timeout so "nothing came" is a fact a
    /// test can wait for rather than a hang.
    fn attach(registry: &Arc<Registry>) -> (FrameWriter<UnixStream>, FrameReader<UnixStream>) {
        let (a, b) = UnixStream::pair().expect("pair");
        let reg = Arc::clone(registry);
        std::thread::spawn(move || {
            let _ = serve_conn(reg, a);
        });
        let mut w = FrameWriter::new(b.try_clone().expect("clone"));
        w.write(&ClientFrame::Attach {
            protocol_version: PROTOCOL_VERSION,
            session_id: "s-1".into(),
            since_seq: 0,
            kind: "tui".into(),
            identity: "test".into(),
            caps: Caps::default(),
        })
        .expect("attach");
        b.set_read_timeout(Some(Duration::from_millis(200)))
            .expect("a read deadline");
        let mut r = FrameReader::new(b);
        // The hello is the connection's promise, and the frames after it are the daemon's session
        // list: read past them so the first thing a test sees is what the test caused.
        loop {
            match r.read::<ServerFrame>() {
                Ok(ServerFrame::Hello { .. }) => break,
                Ok(_) => {}
                Err(e) => panic!("no hello on an attached head: {e}"),
            }
        }
        (w, r)
    }

    /// Every push at `reader`, until 300 ms pass with nothing on the wire. A head that may not be
    /// pushed is a head whose socket stays silent, and silence is read as a timeout, not as a fail.
    fn pushed(reader: &mut FrameReader<UnixStream>) -> Vec<ServerFrame> {
        let mut out = Vec::new();
        let deadline = Instant::now() + Duration::from_millis(300);
        while Instant::now() < deadline {
            match reader.read::<ServerFrame>() {
                Ok(f @ ServerFrame::RoomChatPushed { .. }) => out.push(f),
                Ok(_) => {}
                Err(_) => {}
            }
        }
        out
    }

    /// The daemon pushes to the heads that CHATTED and to no others: a head that only watches a
    /// session is not woken by a message it never asked to read.
    #[test]
    fn a_head_that_never_chatted_gets_no_push() {
        let (registry, fanout) = daemon();
        let fanout = fanout
            .lock()
            .unwrap()
            .clone()
            .expect("the seat was handed a fan-out");
        let (watcher, mut watching) = attach(&registry);
        let (mut chatter, mut chatting) = attach(&registry);
        // The second head asks the room something, which is what makes it a head that chats; the
        // first only attached.
        chatter
            .write(&ClientFrame::RoomChat {
                client_request_id: "c1".into(),
                op: serde_json::json!({"type": "rooms"}),
            })
            .expect("ask");
        let mut asked = false;
        let deadline = Instant::now() + Duration::from_secs(2);
        while !asked && Instant::now() < deadline {
            if let Ok(ServerFrame::RoomChat { .. }) = chatting.read::<ServerFrame>() {
                asked = true;
            }
        }
        assert!(asked, "the head's chat was never answered");

        fanout(
            None,
            serde_json::json!({"seq": 7, "room": "host", "author": "s-2", "text": "live"}),
            false,
        );
        let heard = pushed(&mut chatting);
        assert_eq!(heard.len(), 1, "the head that chatted is pushed: {heard:?}");
        let ServerFrame::RoomChatPushed { message, .. } = &heard[0] else {
            unreachable!("filtered above")
        };
        assert_eq!(message["text"], "live");
        let missed = pushed(&mut watching);
        assert!(
            missed.is_empty(),
            "a head that never chatted was pushed: {missed:?}"
        );
        drop(watcher);
    }
}

#[cfg(test)]
mod accept_tests {
    use super::*;

    /// The errnos that must not take a daemon's ears off: `ECONNABORTED` is the most ordinary accept
    /// error there is.
    #[test]
    fn an_aborted_client_and_a_full_table_are_both_retryable() {
        for (kind, why) in [
            (io::ErrorKind::ConnectionAborted, "a client that went away"),
            (io::ErrorKind::Interrupted, "a signal"),
            (io::ErrorKind::WouldBlock, "nothing ready yet"),
        ] {
            assert!(
                is_transient(&io::Error::new(kind, "x")),
                "{kind:?} is {why} and must be retried"
            );
        }
        for errno in [EMFILE, ENFILE] {
            assert!(
                is_transient(&io::Error::from_raw_os_error(errno)),
                "errno {errno} is descriptors, which other threads are already freeing"
            );
        }
    }

    /// And the other half: a listener that is genuinely broken must NOT be
    /// retried, or the loop spins forever on an fd that will never accept again.
    /// `EBADF` is that case, and it is the one the retry must not swallow.
    #[test]
    fn a_broken_listener_is_not_retryable() {
        const EBADF: i32 = 9;
        assert!(!is_transient(&io::Error::from_raw_os_error(EBADF)));
        assert!(!is_transient(&io::Error::new(
            io::ErrorKind::PermissionDenied,
            "x"
        )));
    }
}
