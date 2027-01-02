//! A lease on the coordinator itself: one coordinator per box, held with the merge queue's
//! discipline, because two coordinators are two rooms with one name and no arbiter can settle
//! that. A file rather than a store row, because the room keeps no database.

use std::fmt;
use std::io;
use std::path::{Path, PathBuf};

/// Ninety seconds - the merge queue's own lease TTL, so a coordinator whose box slept or whose
/// process was stopped is replaced within a minute and a half, and one held up by a slow write is
/// not mistaken for a dead one.
pub const COORDINATOR_LEASE_TTL_MS: u64 = 90_000;

/// How often the holder says it is still here - nine beats to the TTL.
pub const LEASE_BEAT_EVERY_MS: u64 = 10_000;

/// How long one `acquire` waits for its turn at the decision. The act it guards is a read, a compare
/// and one `rename` - microseconds - so this is only ever spent when the process holding the lock has
/// stopped, and then the fall-through is deliberate.
pub const DECISION_WAIT_MS: u64 = 2_000;

/// A coordinator that holds the lease: who, and since when.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Holder {
    /// `host/pid/<ns>` - the queue lease's spelling, and per CLAIM rather than per process.
    pub owner: String,
    pub pid: u32,
    /// The last time the holder said it is alive.
    pub beat_ms: u64,
    /// When this claim was taken.
    pub started_ms: u64,
}

impl fmt::Display for Holder {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} (pid {})", self.owner, self.pid)
    }
}

/// Another coordinator is alive here. The refusal, with the words the daemon says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Held {
    pub holder: Holder,
    /// `now - beat_ms`: how long the holder has been beating.
    pub age_ms: u64,
    pub path: PathBuf,
}

impl Held {
    /// The sentence a second coordinator refuses with. It names the pid, the owner, the file and the
    /// age, because every one of those is a thing the operator needs to act on it.
    pub fn sentence(&self) -> String {
        format!(
            "another room coordinator is alive here: {} holds {} and beat {} ago. Two coordinators \
             are two rooms with one name, so this one will not start. Stop that one (pid {}), or \
             wait for its lease to go stale ({} after its last beat).",
            self.holder,
            self.path.display(),
            crate::item::duration(self.age_ms),
            self.holder.pid,
            crate::item::duration(COORDINATOR_LEASE_TTL_MS),
        )
    }
}

impl fmt::Display for Held {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.sentence())
    }
}

impl std::error::Error for Held {}

/// Why a stale lease was taken over - two different stories, told apart.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Takeover {
    /// Nobody beat inside the TTL.
    BeatStale { age_ms: u64 },
    /// The recorded pid is not running, whatever its beat says: the ordinary case after a crash or a
    /// `kill -9`, and the one that makes a takeover immediate instead of a minute and a half.
    PidGone { pid: u32 },
}

impl fmt::Display for Takeover {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Takeover::BeatStale { age_ms } => write!(
                f,
                "its beat had stopped — the last one was {} old",
                crate::item::duration(*age_ms)
            ),
            Takeover::PidGone { pid } => write!(f, "pid {pid} is not running"),
        }
    }
}

/// What an acquire did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Acquired {
    /// There was no lease: this is the first coordinator since the file was removed.
    Fresh,
    /// There was a dead one, and it was replaced.
    TookOver { from: Holder, why: Takeover },
}

/// The coordinator's lease on one box.
#[derive(Debug, Clone)]
pub struct CoordinatorLease {
    path: PathBuf,
    holder: Holder,
}

impl CoordinatorLease {
    /// A lease at `path`, owned by this process: `host/pid/<ns>`.
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self::owned_by(
            path,
            format!("{}/{}/{}", host_name(), std::process::id(), now_ns()),
        )
    }

    /// A lease at `path` with an owner the caller spells - the fixture's door, and the one a daemon
    /// that already has an identity (a restarted coordinator keeping its name) takes.
    pub fn owned_by(path: impl Into<PathBuf>, owner: impl Into<String>) -> Self {
        Self {
            path: path.into(),
            holder: Holder {
                owner: owner.into(),
                pid: std::process::id(),
                beat_ms: 0,
                started_ms: 0,
            },
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn owner(&self) -> &str {
        &self.holder.owner
    }

    pub fn pid(&self) -> u32 {
        self.holder.pid
    }

    /// What the file says, or `None` - missing, empty, or unreadable as a lease.
    pub fn read(&self) -> Option<Holder> {
        let text = std::fs::read_to_string(&self.path).ok()?;
        parse(&text)
    }

    /// Take the lease, or be refused by name. A live holder - a beat inside the TTL and a pid that
    /// is running - is named rather than waited for, because a second room is the failure.
    pub fn acquire(&self, now: u64) -> Result<Acquired, Held> {
        let _turn = self.decision_lock();
        let existing = self.read();
        let acquired = match &existing {
            None => Acquired::Fresh,
            Some(h) => {
                let age = now.saturating_sub(h.beat_ms);
                if age <= COORDINATOR_LEASE_TTL_MS && pid_alive(h.pid) {
                    return Err(Held {
                        holder: h.clone(),
                        age_ms: age,
                        path: self.path.clone(),
                    });
                }
                let why = if !pid_alive(h.pid) {
                    Takeover::PidGone { pid: h.pid }
                } else {
                    Takeover::BeatStale { age_ms: age }
                };
                Acquired::TookOver {
                    from: h.clone(),
                    why,
                }
            }
        };
        self.write(now).map_err(|_| Held {
            // A file we cannot write is a lease we cannot hold: answer the holder we read, so the
            // caller's sentence is about the room rather than about the filesystem.
            holder: existing.unwrap_or_else(|| self.holder.clone()),
            age_ms: 0,
            path: self.path.clone(),
        })?;
        Ok(acquired)
    }

    /// Say we are still here. Rewrites the beat and leaves `started_ms` where it was.
    pub fn beat(&self, now: u64) -> io::Result<()> {
        self.write(now)
    }

    /// Give it back - the coordinator stopping in an orderly way. A lease whose file is gone is
    /// nobody's, which is what makes the next start [`Acquired::Fresh`] rather than a takeover.
    pub fn release(&self) -> io::Result<()> {
        match std::fs::remove_file(&self.path) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(e),
        }
    }

    /// The lock one `acquire` holds while it reads, decides and writes. `File`'s locks are `flock`
    /// and belong to the process, so the decision is atomic without a second thing to hold.
    fn decision_lock(&self) -> Option<std::fs::File> {
        let path = self.path.with_extension("lease.lock");
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let file = std::fs::OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(false)
            .open(&path)
            .ok()?;
        let deadline =
            std::time::Instant::now() + std::time::Duration::from_millis(DECISION_WAIT_MS);
        loop {
            match file.try_lock() {
                Ok(()) => return Some(file),
                Err(std::fs::TryLockError::WouldBlock) if std::time::Instant::now() < deadline => {
                    std::thread::sleep(std::time::Duration::from_millis(1));
                }
                // Another `acquire` has been in there longer than the bound, or this filesystem
                // cannot lock at all. Decide unlocked rather than refuse to be a room.
                Err(_) => return None,
            }
        }
    }

    fn write(&self, now: u64) -> io::Result<()> {
        let started = match self.read() {
            Some(h) if h.owner == self.holder.owner => h.started_ms.max(1),
            _ => now.max(1),
        };
        if let Some(dir) = self.path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let line = format!(
            "{}\t{}\t{}\t{}\n",
            self.holder.owner, self.holder.pid, now, started
        );
        let tmp = self
            .path
            .with_extension(format!("lease-{}", std::process::id()));
        std::fs::write(&tmp, line)?;
        std::fs::rename(&tmp, &self.path)
    }
}

fn parse(text: &str) -> Option<Holder> {
    // `trim_end` and not `trim`: a leading tab is the FIRST FIELD being empty, which is a lease
    // nobody can read - and `trim` would eat it and read the pid as the owner.
    let line = text.lines().next()?.trim_end();
    let mut f = line.split('\t');
    let owner = f.next()?.trim();
    let pid: u32 = f.next()?.trim().parse().ok()?;
    let beat_ms: u64 = f.next()?.trim().parse().ok()?;
    let started_ms: u64 = f.next().unwrap_or("0").trim().parse().unwrap_or(beat_ms);
    if owner.is_empty() {
        return None;
    }
    Some(Holder {
        owner: owner.to_string(),
        pid,
        beat_ms,
        started_ms,
    })
}

/// Is `pid` a running process? `kill -0`, which asks the kernel and signals nothing. A pid we
/// may not signal answers nothing, which is a third state and not a death.
pub fn pid_alive(pid: u32) -> bool {
    if pid == 0 {
        return false;
    }
    std::process::Command::new("kill")
        .arg("-0")
        .arg(pid.to_string())
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

fn now_ns() -> u128 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0)
}

/// This box's name, as `uname -n` answers it - what a person comparing two boxes would type.
pub fn host_name() -> String {
    // A Mac's `uname -n` is what DHCP last handed it (`mbp-von-dead.fritz.box`, then
    // `mac.fritz.box`), and every new one was a new room beside the old. Its local host name is
    // the operator's own, and stays put.
    #[cfg(target_os = "macos")]
    if let Some(name) = std::process::Command::new("scutil")
        .args(["--get", "LocalHostName"])
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .filter(|s| !s.is_empty())
    {
        return name;
    }
    std::process::Command::new("uname")
        .arg("-n")
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .output()
        .ok()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .filter(|s| !s.is_empty())
        .or_else(|| std::env::var("HOSTNAME").ok())
        .unwrap_or_else(|| "localhost".to_string())
}

/// The key a room is named by on this box: the host's name made safe for a filename, with a
/// short hash so two hosts with one name do not share a socket.
pub fn host_key() -> String {
    host_key_of(&host_name())
}

/// The key, from the name: [`host_key`] without the `uname`, so a test can pin the answer and
/// the launcher can mirror it in shell.
pub fn host_key_of(raw: &str) -> String {
    let mut safe: String = raw
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect();
    safe.truncate(24);
    while safe.ends_with('-') {
        safe.pop();
    }
    if safe.is_empty() {
        safe.push_str("host");
    }
    format!("{safe}-{:08x}", fnv1a(raw.as_bytes()) as u32)
}

fn fnv1a(bytes: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in bytes {
        h ^= *b as u64;
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    h
}

/// The coordinator's own session id, derived and never invented: `s-room-<host key>`, so the
/// review queue and every picker can recognise it.
pub fn coordinator_session(host_key: &str) -> String {
    format!("s-room-{host_key}")
}

/// Whether an id is the coordinator's own (`s-room-<host key>`) or one of the agents it dials in
/// for a tag (`s-room-<host key>-<slug>`). These are the room's infrastructure: nobody started
/// them, and a listing of who is working hides them by default.
pub fn is_coordinator_session(session: &str) -> bool {
    session.starts_with("s-room-")
}

/// The id prefix of a project's review queue session, `s-gatekeeper-<project key>`, and of its
/// reviewers (`s-gatekeeper-<key>-sub-N`).
pub const GATEKEEPER_SESSION_PREFIX: &str = "s-gatekeeper-";

/// Whether an id is a review queue's own seat or one of the reviewers it runs. The queue started
/// these, not a person, and a person does not chat with them: they are room machinery in the same
/// sense as the coordinator's own sessions. [`crate::server`] keeps the key-extracting form
/// (`queue_seat_project`) because the queue also needs to know WHICH project a seat serves.
pub fn is_gatekeeper_session(session: &str) -> bool {
    session
        .strip_prefix(GATEKEEPER_SESSION_PREFIX)
        .is_some_and(|key| !key.is_empty())
}

/// The room's own machinery, in one question: the coordinator's session and the agents it dials in
/// for a tag, and the review queue's seats and reviewers. Nobody started any of these, nobody chats
/// with them, and every listing of who is working leaves them out by default - `all` answers them.
pub fn is_room_infrastructure(session: &str) -> bool {
    is_coordinator_session(session) || is_gatekeeper_session(session)
}

/// One tag's own agent, derived from the owner's id and the tag: `s-room-<host key>-<slug>`. The
/// slug is an escape and not a sanitisation, so `8 gb` and `8-gb` stay two agents.
pub fn tag_session(host_key: &str, tag: &str) -> Option<String> {
    let tag = crate::room::normalise_tag(tag).ok()?;
    let mut slug = String::new();
    for c in tag.chars() {
        if c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' {
            slug.push(c);
            continue;
        }
        if c == '_' {
            slug.push_str("__");
            continue;
        }
        let mut buf = [0u8; 4];
        for b in c.encode_utf8(&mut buf).as_bytes() {
            slug.push_str(&format!("_{b:02x}"));
        }
    }
    Some(format!("{}-{slug}", coordinator_session(host_key)))
}

/// The tag a session id belongs to, or `None` for a session that is not a tag's agent - the inverse
/// of [`tag_session`], and the question the daemon asks when a session opens (may it join the room as
/// a top-level speaker?) and when the room rings it (is this event its tag's?).
pub fn tag_of_session(host_key: &str, session: &str) -> Option<String> {
    let rest = session.strip_prefix(&format!("{}-", coordinator_session(host_key)))?;
    if rest.is_empty() {
        return None;
    }
    let bytes = rest.as_bytes();
    // Bytes, not chars: an escaped byte is one byte of a UTF-8 character, so `_d0_b4` is a Cyrillic
    // letter and only the whole run decodes. A `char` accumulator would write each byte as a character
    // of its own and the round trip below would refuse a tag that was spelled correctly.
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'_' => {
                // `__` is a literal underscore; `_hh` is one byte of a character. Anything else is a
                // name this function did not write, and it says so rather than guessing.
                if bytes.get(i + 1) == Some(&b'_') {
                    out.push(b'_');
                    i += 2;
                    continue;
                }
                let hex = rest.get(i + 1..i + 3)?;
                out.push(u8::from_str_radix(hex, 16).ok()?);
                i += 3;
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    let tag = String::from_utf8(out).ok()?;
    // Only a tag that derives back to itself. A hand-written id that happens to start with the prefix
    // is not an agent of the tag it names, and the round trip is what tells the two apart.
    (tag_session(host_key, &tag).as_deref() == Some(session)).then_some(tag)
}

/// The session a person named, when they named one by the two derived spellings: `host` for the
/// box's room, and a tag for that tag's agent.
pub fn named_session(host_key: &str, name: &str) -> Option<String> {
    let (head, tag) = match name.split_once(':') {
        Some((head, tag)) => (head, Some(tag)),
        None => (name, None),
    };
    if !head.eq_ignore_ascii_case("host") {
        return None;
    }
    match tag {
        None => Some(coordinator_session(host_key)),
        Some(tag) => tag_session(host_key, tag),
    }
}

/// The cap a filesystem socket path has on this platform: `sun_path` with the NUL that ends a C
/// string. Linux allows 108 bytes, macOS 104; a longer path `bind` refuses as `AF_UNIX path too
/// long` (`ENAMETOOLONG`).
pub const SUN_PATH_MAX: usize = if cfg!(target_os = "macos") { 104 } else { 108 };

/// Whether a socket at `path` fits this platform's `sun_path` - the path AND the NUL, so a path of
/// exactly [`SUN_PATH_MAX`] bytes does not.
pub fn socket_path_fits(path: &Path) -> bool {
    use std::os::unix::ffi::OsStrExt;
    path.as_os_str().as_bytes().len() < SUN_PATH_MAX
}

/// The root a room's short directory goes under when its data directory is too deep for the
/// socket path: `/tmp/letibot-<uid>`, which is short on every platform and per user, or
/// `$LETIBOT_ROOM_SHORT_DIR` - the door a test moves it with.
pub fn short_root() -> PathBuf {
    if let Some(p) = std::env::var_os("LETIBOT_ROOM_SHORT_DIR").filter(|v| !v.is_empty()) {
        return PathBuf::from(p);
    }
    // SAFETY: getuid cannot fail.
    let uid = unsafe { libc::getuid() };
    PathBuf::from(format!("/tmp/letibot-{uid}"))
}

/// A data directory's short name: the first twelve hex of its SHA-256, as `tree::project_key`
/// names a tree. Two data dirs that both fall back to the short root never share a directory, and
/// it is cut from the path AS GIVEN (never canonicalised), because `scripts/letibot` derives the
/// same twelve from the same `$XDG_DATA_HOME`. Pinned against the launcher's `room_dir_digest`.
pub fn dir_digest(runtime_dir: &Path) -> String {
    use sha2::Digest;
    use std::os::unix::ffi::OsStrExt;
    let digest = sha2::Sha256::digest(runtime_dir.as_os_str().as_bytes());
    digest.iter().take(6).map(|b| format!("{b:02x}")).collect()
}

/// The directory a box's room keeps its files in - socket, lease, chat - given the data directory
/// and the host key. That directory while `room-<host key>.sock` fits in `sun_path`; otherwise a
/// short directory of its own under [`short_root`], keyed by the data dir's hash, because the
/// kernel caps a socket path and a macOS `$TMPDIR` or a deep `$HOME` is not capped.
pub fn room_dir(runtime_dir: &Path, host_key: &str) -> PathBuf {
    let direct = runtime_dir.join(format!("room-{host_key}.sock"));
    if socket_path_fits(&direct) {
        return runtime_dir.to_path_buf();
    }
    short_root().join(dir_digest(runtime_dir))
}

/// Make the room's directory: mode 0700 and the user's own. When the data dir is too deep for the
/// socket path this is the short directory under `/tmp`, where a directory another user created
/// first would be theirs to replace the socket in - so it is checked by owner and refused by name,
/// with the path and the `sun_path` cap in the sentence.
pub fn ensure_room_dir(dir: &Path) -> Result<(), String> {
    use std::os::unix::fs::{DirBuilderExt, MetadataExt};
    // SAFETY: getuid cannot fail.
    let uid = unsafe { libc::getuid() };
    let mine = |m: &std::fs::Metadata| -> Result<(), String> {
        if m.is_dir() && m.uid() == uid {
            return Ok(());
        }
        let why = if m.is_dir() {
            format!("owned by uid {}, not {uid}", m.uid())
        } else {
            "not a directory".to_string()
        };
        Err(format!(
            "the room's directory {} is {why}. A room's socket path is capped by sun_path \
             ({SUN_PATH_MAX} bytes on this platform), so a data directory too deep for \
             `room-<host key>.sock` puts the socket under {}; a socket in another user's \
             directory would be theirs to replace. Remove it, or point LETIBOT_ROOM_SHORT_DIR \
             at a directory you own.",
            dir.display(),
            short_root().display()
        ))
    };
    match std::fs::metadata(dir) {
        Ok(m) => mine(&m),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            std::fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(dir)
                .map_err(|e| format!("creating the room's directory {}: {e}", dir.display()))?;
            let m = std::fs::metadata(dir)
                .map_err(|e| format!("reading the room's directory {}: {e}", dir.display()))?;
            mine(&m)
        }
        Err(e) => Err(format!("the room's directory {}: {e}", dir.display())),
    }
}

/// The file a box's coordinator lease lives in: beside the socket, which is the data directory
/// while the socket fits there and the short one [`room_dir`] picks when it does not.
pub fn lease_path(runtime_dir: &Path, host_key: &str) -> PathBuf {
    room_dir(runtime_dir, host_key).join(format!("room-{host_key}.lease"))
}

/// The socket a box's coordinator serves: the name is derived from the host key, so two boxes'
/// coordinators cannot collide, and the directory from [`room_dir`], so a data dir too deep for a
/// socket path still has one its coordinator can bind.
pub fn socket_path(runtime_dir: &Path, host_key: &str) -> PathBuf {
    room_dir(runtime_dir, host_key).join(format!("room-{host_key}.sock"))
}

/// The file the coordinator's operator token is kept in, derived from the SOCKET rather than from
/// the host key: a box whose socket is moved by `$LETIBOT_ROOM_SOCKET` moves the token with it, and
/// the two ends - the server that writes it and the seat that reads it - know one path, not two.
pub fn operator_token_path(socket: &Path) -> PathBuf {
    socket.with_extension("token")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir() -> tempdir::TempDir {
        tempdir::TempDir::new()
    }

    /// A temporary directory with no dependency: one `mkdir` under the test's own scratch.
    mod tempdir {
        use std::path::{Path, PathBuf};

        pub struct TempDir(PathBuf);

        impl TempDir {
            pub fn new() -> TempDir {
                use std::sync::atomic::{AtomicU64, Ordering};
                // A counter beside the clock: two tests can start inside one clock tick on this box,
                // and a shared directory would make one test's `Drop` another's mystery.
                static NEXT: AtomicU64 = AtomicU64::new(0);
                let n = NEXT.fetch_add(1, Ordering::SeqCst);
                let p = std::env::temp_dir()
                    .join(format!("letibot-room-lease-{}-{n}", std::process::id()));
                std::fs::create_dir_all(&p).expect("a scratch directory");
                TempDir(p)
            }

            pub fn path(&self) -> &Path {
                &self.0
            }
        }

        impl Drop for TempDir {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
    }

    fn a_lease(t: &tempdir::TempDir) -> CoordinatorLease {
        CoordinatorLease::owned_by(t.path().join("room.lease"), "box/1/100")
    }

    #[test]
    fn a_second_coordinator_is_refused_by_name_while_the_first_beats() {
        let t = dir();
        let first = a_lease(&t);
        assert_eq!(first.acquire(1_000), Ok(Acquired::Fresh));

        let second = CoordinatorLease::owned_by(t.path().join("room.lease"), "box/2/200");
        let held = second
            .acquire(1_000 + 1)
            .expect_err("a live holder refuses");
        assert_eq!(held.holder.owner, "box/1/100");
        assert_eq!(held.holder.pid, std::process::id());
        // The sentence is the point: it names the holder, the file and what to do.
        let said = held.sentence();
        for wanted in ["box/1/100", "room.lease", "Stop that one", "1m 30s"] {
            assert!(
                said.contains(wanted),
                "the refusal must say {wanted}: {said}"
            );
        }
    }

    #[test]
    fn a_beat_inside_the_ttl_holds_and_one_past_it_is_taken_over() {
        let t = dir();
        let first = a_lease(&t);
        first.acquire(1_000).unwrap();
        first.beat(1_000 + COORDINATOR_LEASE_TTL_MS).unwrap();

        // At the boundary it is still alive - the queue lease's own comparison.
        let second = CoordinatorLease::owned_by(t.path().join("room.lease"), "box/2/200");
        assert!(second.acquire(1_000 + COORDINATOR_LEASE_TTL_MS).is_err());

        // One millisecond later the beat is stale - but the pid is this test's, so it is the BEAT
        // that decides, and the takeover says which.
        let took = second
            .acquire(1_000 + COORDINATOR_LEASE_TTL_MS * 2 + 1)
            .expect("a stale beat is taken over");
        match took {
            Acquired::TookOver { from, why } => {
                assert_eq!(from.owner, "box/1/100");
                assert!(
                    matches!(why, Takeover::BeatStale { .. }),
                    "a live pid with a stale beat is BeatStale: {why:?}"
                );
                assert!(why.to_string().contains("beat had stopped"));
            }
            other => panic!("expected a takeover, got {other:?}"),
        }
        // And the file now names the new owner.
        assert_eq!(
            second.read().map(|h| h.owner),
            Some("box/2/200".to_string())
        );
    }

    #[test]
    fn a_dead_pid_is_taken_over_at_once_however_fresh_its_beat() {
        let t = dir();
        let path = t.path().join("room.lease");
        // A pid that is certainly not running: 0 is never a process, and `kill -0 0` would mean
        // "this process group", which is why `running` answers false for it by name.
        std::fs::write(&path, "box/9/999\t0\t5000\t1000\n").unwrap();
        let lease = CoordinatorLease::owned_by(&path, "box/1/100");
        match lease.acquire(5_001).expect("a dead holder does not refuse") {
            Acquired::TookOver { from, why } => {
                assert_eq!(from.pid, 0);
                assert_eq!(why, Takeover::PidGone { pid: 0 });
            }
            other => panic!("expected a takeover, got {other:?}"),
        }
    }

    #[test]
    fn a_released_lease_is_a_fresh_start_and_not_a_takeover() {
        let t = dir();
        let first = a_lease(&t);
        first.acquire(1_000).unwrap();
        first.release().unwrap();
        assert_eq!(first.read(), None);
        // The second one is FRESH, which is the difference the pane must be able to say: nothing
        // was taken over, there was simply nothing there.
        let second = CoordinatorLease::owned_by(t.path().join("room.lease"), "box/2/200");
        assert_eq!(second.acquire(1_001), Ok(Acquired::Fresh));
        // Releasing twice is not an error: a stop is a stop.
        first.release().unwrap();
        first.release().unwrap();
    }

    #[test]
    fn a_lease_file_nobody_can_read_is_no_lease_at_all() {
        let t = dir();
        let path = t.path().join("room.lease");
        for junk in ["", "\n", "not a lease", "owner\tnotapid\t1\t2", "\t1\t2\t3"] {
            std::fs::write(&path, junk).unwrap();
            let lease = CoordinatorLease::owned_by(&path, "box/1/100");
            assert_eq!(
                lease.read(),
                None,
                "junk must not read as a holder: {junk:?}"
            );
            assert_eq!(
                lease.acquire(10),
                Ok(Acquired::Fresh),
                "and it must not refuse a start either: {junk:?}"
            );
        }
    }

    #[test]
    fn a_beat_leaves_the_start_where_it_was() {
        let t = dir();
        let lease = a_lease(&t);
        lease.acquire(1_000).unwrap();
        lease.beat(2_000).unwrap();
        lease.beat(3_000).unwrap();
        let h = lease.read().unwrap();
        assert_eq!(h.beat_ms, 3_000);
        assert_eq!(h.started_ms, 1_000, "the claim started when it was taken");
    }

    #[test]
    fn the_host_key_is_stable_and_safe_for_a_path() {
        let key = host_key();
        assert_eq!(key, host_key(), "the same box must always be the same room");
        assert!(
            key.chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-'),
            "a socket path cannot hold this: {key}"
        );
        assert!(
            key.len() <= 33,
            "a unix socket path has a length limit: {key}"
        );
        assert_eq!(coordinator_session(&key), format!("s-room-{key}"));
    }

    /// The room's own session ids and nothing else: the coordinator's and the agents it dials in
    /// for a tag. A listing of who is working hides these by default; a person's session does not
    /// start with the prefix, whatever its title says.
    #[test]
    fn the_rooms_own_sessions_are_known_by_their_id() {
        assert!(is_coordinator_session("s-room-lab2x1-e666427d"));
        assert!(
            is_coordinator_session("s-room-lab2x1-e666427d-8-gb"),
            "a tag's agent is the room's, too"
        );
        assert!(!is_coordinator_session("s-1798570000000000001"));
        assert!(
            !is_coordinator_session("cc-2f0a"),
            "a bridge is somebody's seat"
        );
    }

    /// The table `scripts/letibot`'s `room_host_key` is pinned to as well. The launcher derives the
    /// socket's name in bash before it starts anything, so a key that disagreed means it checks a path
    /// no coordinator binds: a second coordinator on every run, refused by the lease, for ever.
    #[test]
    fn the_host_key_matches_what_the_launcher_derives() {
        for (raw, want) in [
            ("lab2x1", "lab2x1-e666427d"),
            ("MacBook-Pro", "macbook-pro-45a1c8db"),
            ("dead's box", "dead-s-box-5f45071c"),
            ("localhost", "localhost-03ad937a"),
        ] {
            assert_eq!(
                host_key_of(raw),
                want,
                "the launcher's `room_host_key {raw}` must answer the same key"
            );
        }
        // A name longer than a filename can carry is cut, and its dashes are not left hanging.
        let long = host_key_of(&"x".repeat(40));
        assert!(long.starts_with(&"x".repeat(24)), "{long}");
        assert_eq!(long.len(), 24 + 1 + 8, "{long}");
        assert_eq!(host_key_of("---"), format!("host-{:08x}", 0xde1b_3246u32));
    }

    /// The digest `scripts/letibot`'s `room_dir_digest` cuts as well: one data dir, one twelve-hex
    /// name. A disagreement would put the coordinator's socket and the launcher's look in two
    /// directories under /tmp, and the room would look dead to every session on the box.
    #[test]
    fn the_data_dir_digest_matches_what_the_launcher_cuts() {
        for (dir, want) in [
            ("/very/deep/data", "04fbf9bfe5a1"),
            ("/home/dead/.local/share/letibot", "4d6048105176"),
        ] {
            assert_eq!(
                dir_digest(Path::new(dir)),
                want,
                "the launcher's `room_dir_digest {dir}` must answer the same twelve hex"
            );
        }
        assert_eq!(dir_digest(Path::new("/very/deep/data")).len(), 12);
        assert_ne!(
            dir_digest(Path::new("/very/deep/data")),
            dir_digest(Path::new("/very/deep/data-2")),
            "two data dirs never share a short room directory"
        );
    }

    fn key() -> &'static str {
        "macbook-pro-45a1c8db"
    }

    fn deep(extra: &str) -> PathBuf {
        PathBuf::from(format!("/very/deep/{}", "d".repeat(80))).join(extra)
    }

    /// `sun_path` is 104 bytes on macOS and 108 on Linux, NUL included; a path at the cap does not
    /// fit, and one below it does.
    #[test]
    fn a_socket_path_fits_nothing_at_or_past_the_cap() {
        let at_cap = PathBuf::from("/".to_string() + &"x".repeat(SUN_PATH_MAX - 1));
        assert_eq!(at_cap.as_os_str().as_encoded_bytes().len(), SUN_PATH_MAX);
        assert!(
            !socket_path_fits(&at_cap),
            "the cap leaves no room for the NUL"
        );
        let under = PathBuf::from("/".to_string() + &"x".repeat(SUN_PATH_MAX - 2));
        assert!(socket_path_fits(&under));
    }

    /// A data dir shallow enough for the socket keeps every file where it always was: nothing
    /// moves on a box whose path fits, so the cap only ever changes the boxes it breaks today.
    #[test]
    fn a_short_data_dir_keeps_the_room_beside_the_socket() {
        let dir = PathBuf::from("/tmp/letibot-short-data");
        let sock = dir.join(format!("room-{}.sock", key()));
        assert!(socket_path_fits(&sock));
        assert_eq!(room_dir(&dir, key()), dir);
        assert_eq!(socket_path(&dir, key()), sock);
        assert_eq!(
            lease_path(&dir, key()),
            dir.join(format!("room-{}.lease", key()))
        );
    }

    /// A data dir too deep for `sun_path` - a macOS `$TMPDIR`, a deep `$HOME` - puts the room's
    /// socket and lease in a short directory of its own under the short root, keyed by the data
    /// dir's digest, so the coordinator can bind what the launcher and the bridge dial.
    #[test]
    fn a_deep_data_dir_moves_the_room_to_a_short_directory_of_its_own() {
        let dir = deep("one");
        let direct = dir.join(format!("room-{}.sock", key()));
        assert!(
            !socket_path_fits(&direct),
            "the fixture must be past the cap"
        );
        let sock = socket_path(&dir, key());
        assert!(
            socket_path_fits(&sock),
            "{} must fit sun_path",
            sock.display()
        );
        assert_eq!(
            sock,
            short_root()
                .join(dir_digest(&dir))
                .join(format!("room-{}.sock", key()))
        );
        assert_eq!(
            lease_path(&dir, key()),
            short_root()
                .join(dir_digest(&dir))
                .join(format!("room-{}.lease", key()))
        );
        // Stable: the same data dir twice is one room, and two data dirs are two.
        assert_eq!(room_dir(&dir, key()), room_dir(&dir, key()));
        assert_ne!(room_dir(&dir, key()), room_dir(&deep("two"), key()));
        // Even a uid of ten digits fits the cap with the longest host key.
        let worst = PathBuf::from(format!(
            "/tmp/letibot-{}/{}/room-{}.sock",
            u32::MAX,
            dir_digest(&dir),
            "x".repeat(24) + "-00000000"
        ));
        assert!(
            socket_path_fits(&worst),
            "{} must fit sun_path",
            worst.display()
        );
    }

    /// The short directory is mode 0700 and made on demand; one already there is taken as it is
    /// and anything that is not a directory of this user is refused by name.
    #[test]
    fn the_short_room_directory_is_private_and_made_on_demand() {
        use std::os::unix::fs::PermissionsExt;
        let t = dir();
        let short = t
            .path()
            .join("letibot-1000")
            .join(dir_digest(Path::new("/deep")));
        ensure_room_dir(&short).expect("a fresh directory is made");
        let mode = std::fs::metadata(&short).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o700, "the short directory is the user's alone");
        ensure_room_dir(&short).expect("an existing one is taken as it is");
        let file = t.path().join("not-a-dir");
        std::fs::write(&file, b"x").unwrap();
        let said = ensure_room_dir(&file).expect_err("a file is not a room directory");
        for wanted in [
            "not a directory",
            file.display().to_string().as_str(),
            "sun_path",
        ] {
            assert!(said.contains(wanted), "{said}");
        }
    }

    /// Two coordinators starting in the same instant: one room, and the loser is told who holds
    /// it. `scripts/letibot` starts one whenever none is serving, so the race is ordinary.
    #[test]
    fn a_race_for_the_lease_gives_one_coordinator_and_names_the_holder() {
        let t = dir();
        let path = t.path().join("room.lease");
        // Eight claimants, all released at once: a barrier rather than a sleep, because the defect
        // is a window of microseconds and a slow test would step around it.
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(8));
        let mut threads = Vec::new();
        for n in 0..8 {
            let path = path.clone();
            let barrier = std::sync::Arc::clone(&barrier);
            threads.push(std::thread::spawn(move || {
                let lease = CoordinatorLease::owned_by(&path, format!("box/{n}/100"));
                barrier.wait();
                lease.acquire(1_000).map(|_| format!("box/{n}/100"))
            }));
        }
        let outcomes: Vec<_> = threads.into_iter().map(|t| t.join().unwrap()).collect();
        let winners: Vec<&String> = outcomes.iter().filter_map(|o| o.as_ref().ok()).collect();
        assert_eq!(
            winners.len(),
            1,
            "one coordinator per box, whatever the race: {winners:?}"
        );
        let winner = winners[0].clone();
        for outcome in &outcomes {
            if let Err(held) = outcome {
                assert_eq!(
                    held.holder.owner, winner,
                    "the loser is told, by name, who holds the room"
                );
                assert!(
                    held.sentence().contains(&winner),
                    "and the sentence it refuses with says so: {}",
                    held.sentence()
                );
            }
        }
        // And the file names the winner, so the NEXT start is refused by the same name.
        let lease = CoordinatorLease::owned_by(&path, "box/9/100");
        assert_eq!(lease.read().map(|h| h.owner), Some(winner));
    }

    /// One tag, one agent, and the name runs both ways: *`host:ram` is reachable* rests on these two
    /// functions agreeing, and a tag that does not derive back to itself is an agent nobody can find.
    #[test]
    fn a_tag_session_is_the_owners_id_plus_the_tag_and_derives_back() {
        let key = "lab2x1-1a2b3c4d";
        for tag in [
            "ram",
            "RAM",
            " ram ",
            "ram-urgent",
            "merge_a",
            "8 gb",
            "8-gb",
            "диск",
            "a.b",
        ] {
            let session = tag_session(key, tag).unwrap_or_else(|| panic!("no agent for {tag}"));
            let normal = crate::room::normalise_tag(tag).unwrap();
            assert!(
                session.starts_with(&format!("{}-", coordinator_session(key))),
                "an agent is named from its owner: {session}"
            );
            assert_eq!(
                tag_of_session(key, &session).as_deref(),
                Some(normal.as_str()),
                "the derivation must run both ways for {tag:?} ({session})"
            );
            assert!(
                session
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_'),
                "a session id is also a filename here: {session}"
            );
        }
        // `RAM` and `ram` are one queue, so they are one agent: two agents for one tag would be two
        // sessions racing for one claim.
        assert_eq!(tag_session(key, "RAM"), tag_session(key, " ram "));
        // `8 gb` and `8-gb` are two tags, and a derivation that collapsed them would give one agent
        // two queues - which is why the suffix escapes rather than sanitises.
        assert_ne!(tag_session(key, "8 gb"), tag_session(key, "8-gb"));
        // A tag the room refuses has no agent at all.
        assert_eq!(tag_session(key, "   "), None);
    }

    /// The owner's own id is not a tag's, and neither is a name this derivation did not write.
    #[test]
    fn the_owner_and_a_hand_written_id_are_not_tag_agents() {
        let key = "lab2x1-1a2b3c4d";
        assert_eq!(tag_of_session(key, &coordinator_session(key)), None);
        assert_eq!(tag_of_session(key, "s-a"), None);
        // Uppercase is not how this function spells a tag, so a name carrying it is somebody
        // else's.
        assert_eq!(tag_of_session(key, "s-room-lab2x1-1a2b3c4d-RAM"), None);
        // A half-escape is not a name this function wrote: `_z` has no hex digits behind it.
        assert_eq!(tag_of_session(key, "s-room-lab2x1-1a2b3c4d-ram_z"), None);
        // And an id truncated to the prefix alone is the owner with a trailing dash, not a tag.
        assert_eq!(tag_of_session(key, "s-room-lab2x1-1a2b3c4d-"), None);
    }

    /// Two boxes never collide, whatever they call themselves - the host key carries a hash of the raw
    /// name for exactly the two boxes that both answer `localhost`.
    #[test]
    fn two_boxes_do_not_share_a_tag_agent() {
        let one = tag_session("localhost-0badf00d", "ram");
        let two = tag_session("localhost-5eed1234", "ram");
        assert_ne!(one, two);
        assert_ne!(
            tag_of_session("localhost-0badf00d", two.as_deref().unwrap()),
            Some("ram".to_string()),
            "the other box's name is not this box's tag"
        );
        // And the derived session carries the same host key the socket and the lease do, so one
        // `--session host:ram` reaches this box's agent and no other.
        assert_eq!(
            tag_session("localhost-0badf00d", "ram").as_deref(),
            Some("s-room-localhost-0badf00d-ram")
        );
    }

    /// `--session host` and `--session host:ram` are the two derived spellings, and anything else is an
    /// ordinary session id that must be passed through untouched.
    #[test]
    fn the_two_named_spellings_resolve_and_nothing_else_does() {
        let key = "lab2x1-1a2b3c4d";
        assert_eq!(
            named_session(key, "host").as_deref(),
            Some("s-room-lab2x1-1a2b3c4d")
        );
        assert_eq!(
            named_session(key, "HOST").as_deref(),
            Some("s-room-lab2x1-1a2b3c4d")
        );
        assert_eq!(
            named_session(key, "host:ram").as_deref(),
            Some("s-room-lab2x1-1a2b3c4d-ram")
        );
        assert_eq!(
            named_session(key, "host:RAM").as_deref(),
            Some("s-room-lab2x1-1a2b3c4d-ram"),
            "a tag is normalised before it is derived, or `host:RAM` would name nothing"
        );
        // An empty tag is not the owner: `host:` typed by mistake must not silently attach to the
        // arbiter. It resolves to nothing, and the caller passes the text through.
        assert_eq!(named_session(key, "host:"), None);
        // Everything else is a session id, and a colon in one is not this function's business.
        assert_eq!(named_session(key, "s-a"), None);
        assert_eq!(named_session(key, "s-room-x"), None);
        assert_eq!(named_session(key, "other:ram"), None);
    }
}
