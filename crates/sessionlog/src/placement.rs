//! Where a daemon's tools run, written beside its socket. A record names the socket's
//! `(dev, ino)` and `ctime`; if either differs it is stale and answers `None`. It is a fact
//! of the daemon, not the wire.

use std::path::{Path, PathBuf};

/// `<socket>.placement` - beside the socket and beside its `.lock`, named after the same key.
pub fn path(socket: &Path) -> PathBuf {
    socket.with_extension("placement")
}

/// Record where this daemon's tools run, as the spelling `Placement::parse` reads back. Called
/// after the bind, so only the serving daemon writes here; written to a sibling and renamed so a
/// reader never sees half a record.
pub fn write(socket: &Path, spelling: &str) -> std::io::Result<()> {
    write_with_build(socket, spelling, None)
}

/// The same record, with one more fact: the build the daemon is, as `exe_stamp` keeps it in the
/// binary. A launcher compares it with the stamp of the binary it would start, and restarts a
/// daemon running another one. `None` writes nothing, which `build` reads back as *unknown* -
/// never as *the same*.
pub fn write_with_build(socket: &Path, spelling: &str, build: Option<&str>) -> std::io::Result<()> {
    let ((dev, ino), (secs, nsec)) = socket_identity(socket)?;
    let target = path(socket);
    let mut tmp = target.clone();
    tmp.set_extension("placement.tmp");
    let mut record = format!(
        "socket {dev}:{ino}\nstamp {secs}.{nsec}\nplacement {}\nprotocol {}\n",
        spelling.trim(),
        crate::protocol::PROTOCOL_VERSION
    );
    if let Some(build) = build.map(str::trim).filter(|b| !b.is_empty()) {
        record.push_str(&format!("build {build}\n"));
    }
    std::fs::write(&tmp, record)?;
    std::fs::rename(&tmp, &target)
}

/// What the daemon beside this socket says it speaks, or `None` when there is no record or it is
/// not this socket's. The daemon's own statement: a head cannot read it off a refusal's prose,
/// which says nothing about a version the daemon accepts and serves.
pub fn protocol(socket: &Path) -> Option<u32> {
    let (_, protocol, _) = parse(socket)?;
    protocol
}

/// Where the daemon holding this socket says its tools run, or `None` when there is no record or
/// the record is not this socket's. `None` is *nothing is known*, never *local*: a caller that has to
/// decide something from this must fail closed on it.
pub fn read(socket: &Path) -> Option<String> {
    let (spelling, _, _) = parse(socket)?;
    spelling
}

/// Which build the daemon beside this socket says it is, or `None` when there is no record, the
/// record is not this socket's, or the daemon predates the field. `None` is *nothing is known*:
/// a launcher that restarts a daemon over it must fail closed on it, the way `read` asks.
pub fn build(socket: &Path) -> Option<String> {
    let (_, _, build) = parse(socket)?;
    build
}

/// The record at this socket, when it is this socket's: the placement spelling and the protocol.
fn parse(socket: &Path) -> Option<(Option<String>, Option<u32>, Option<String>)> {
    let text = std::fs::read_to_string(path(socket)).ok()?;
    let mut recorded: Option<(u64, u64)> = None;
    let mut stamp: Option<(i64, u64)> = None;
    let mut spelling: Option<String> = None;
    let mut protocol: Option<u32> = None;
    let mut build: Option<String> = None;
    for line in text.lines() {
        let Some((key, value)) = line.split_once(' ') else {
            continue;
        };
        match key {
            "socket" => {
                recorded = value
                    .trim()
                    .split_once(':')
                    .and_then(|(d, i)| Some((d.parse().ok()?, i.parse().ok()?)));
            }
            "stamp" => {
                stamp = value
                    .trim()
                    .split_once('.')
                    .and_then(|(s, n)| Some((s.parse().ok()?, n.parse().ok()?)));
            }
            "placement" => {
                let value = value.trim();
                if !value.is_empty() {
                    spelling = Some(value.to_string());
                }
            }
            "protocol" => protocol = value.trim().parse().ok(),
            "build" => {
                let value = value.trim();
                if !value.is_empty() {
                    build = Some(value.to_string());
                }
            }
            // A key this build does not know is not a fault: the record is a fact of the build
            // that wrote it, and a reader that refused the whole file over a line it does not
            // use would break on the next field added.
            _ => {}
        }
    }
    let recorded = recorded?;
    // The identity check: a record whose socket is not the socket at this path belongs to a
    // daemon that is gone (see this module's doc). The stamp is the half a reused inode
    // cannot fake: a rebind that takes the inode back still binds later than the record.
    let stamp = stamp?;
    (socket_identity(socket).ok()? == (recorded, stamp)).then_some((spelling, protocol, build))
}

/// The identity of a socket: `(dev, ino)` - the pair that says *this file, not another one at the
/// same name* - and the `ctime` pair that says *this binding of it*. A stat and not a connect: the
/// caller has already established that something is listening.
fn socket_identity(path: &Path) -> std::io::Result<((u64, u64), (i64, u64))> {
    use std::os::unix::fs::MetadataExt;
    let m = std::fs::metadata(path)?;
    Ok(((m.dev(), m.ino()), (m.ctime(), m.ctime_nsec() as u64)))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A socket path in a scratch directory, with a real socket file at it - the record is about a
    /// socket's identity, so a test beside a name that is not a socket would be testing a file. The
    /// listener is kept alive by the caller, and the scratch root is short because `SUN_LEN` is.
    fn a_socket(tag: &str) -> (PathBuf, std::os::unix::net::UnixListener) {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir = crate::testing::scratch_root().join(format!(
            "letibot-placement-{tag}-{}-{nanos}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).expect("a scratch directory");
        let path = dir.join("daemon.sock");
        let l = std::os::unix::net::UnixListener::bind(&path).expect("a socket binds");
        (path, l)
    }

    /// The round trip: what the daemon wrote is what a head reads, at the same spelling.
    #[test]
    fn what_the_daemon_recorded_is_what_a_reader_gets() {
        let (socket, _l) = a_socket("round-trip");
        assert_eq!(read(&socket), None, "nothing has been written yet");
        write(&socket, "host:lab2x1").expect("the record is written");
        assert_eq!(read(&socket).as_deref(), Some("host:lab2x1"));
        // And a daemon on this box records `host`, which is a placement and not an absence.
        write(&socket, "host").expect("the record is rewritten");
        assert_eq!(read(&socket).as_deref(), Some("host"));
        // And the number it speaks, which is what a launcher compares before it attaches.
        assert_eq!(
            protocol(&socket),
            Some(crate::protocol::PROTOCOL_VERSION),
            "the daemon's own protocol, beside its own socket"
        );
        let _ = std::fs::remove_dir_all(socket.parent().expect("a parent"));
    }

    /// The build line, and its absence. A record written by a daemon that predates the field reads
    /// as *unknown*, which is what keeps a launcher from restarting a healthy daemon over a line
    /// that was never written.
    #[test]
    fn a_record_names_the_build_or_it_names_nothing() {
        let (socket, _l) = a_socket("build");
        write(&socket, "host").expect("the record is written");
        assert_eq!(
            build(&socket),
            None,
            "a record with no build line knows nothing about the build"
        );
        write_with_build(&socket, "host", Some("2026-12-29T00:00:00Z abc1234"))
            .expect("the record is rewritten with its build");
        assert_eq!(
            build(&socket).as_deref(),
            Some("2026-12-29T00:00:00Z abc1234"),
            "the build the daemon wrote is the build a reader gets"
        );
        assert_eq!(
            read(&socket).as_deref(),
            Some("host"),
            "and the placement is still there: the build line is one more fact, not a new record"
        );
        write_with_build(&socket, "host", Some("   ")).expect("an empty build writes nothing");
        assert_eq!(
            build(&socket),
            None,
            "a blank build is not a build someone can compare"
        );
        let _ = std::fs::remove_dir_all(socket.parent().expect("a parent"));
    }

    /// A record from a daemon that is gone is not this daemon's answer: the socket at the path is
    /// a new file and the record still names the old one. The successor takes the name by a rename,
    /// because a rebind at the path can be handed the same inode back on ext4.
    #[test]
    fn a_record_of_a_socket_that_is_gone_is_not_an_answer() {
        use std::os::unix::fs::FileTypeExt;

        let (socket, first) = a_socket("replaced");
        write(&socket, "host:lab2x1").expect("the record is written");
        assert_eq!(read(&socket).as_deref(), Some("host:lab2x1"));
        let gone = socket_identity(&socket)
            .expect("the socket the record names")
            .0;
        // The daemon goes, and a new one takes the same path: same name, a different file.
        let successor = socket.with_file_name("successor.sock");
        let _second =
            std::os::unix::net::UnixListener::bind(&successor).expect("a new socket binds");
        drop(first);
        std::fs::rename(&successor, &socket).expect("the new socket takes the old name");
        assert!(
            std::fs::metadata(&socket)
                .expect("the new socket")
                .file_type()
                .is_socket(),
            "the fixture needs a real socket at the path, not a file that took its name"
        );
        assert_ne!(
            socket_identity(&socket).expect("the new socket").0,
            gone,
            "the fixture needs a different file at the path for this to be about identity"
        );
        assert_eq!(
            read(&socket),
            None,
            "the record names the socket that is gone, so nothing is known about this one"
        );
        let _ = std::fs::remove_dir_all(socket.parent().expect("a parent"));
    }

    /// A rebind that takes the recorded inode back is still not this daemon's answer: only the
    /// ctime tells the two apart, and a `chmod` stages exactly that state without betting on the
    /// allocator.
    #[test]
    fn a_rebind_that_takes_the_same_inode_back_is_not_an_answer() {
        use std::os::unix::fs::PermissionsExt;

        let (socket, _l) = a_socket("reused-inode");
        write(&socket, "host:lab2x1").expect("the record is written");
        assert_eq!(read(&socket).as_deref(), Some("host:lab2x1"));
        let recorded = socket_identity(&socket).expect("the socket the record names");
        let mut perms = std::fs::metadata(&socket)
            .expect("the socket")
            .permissions();
        perms.set_mode(perms.mode() | 0o1);
        std::fs::set_permissions(&socket, perms).expect("the socket's ctime moves");
        assert_eq!(
            socket_identity(&socket).expect("the same file").0,
            recorded.0,
            "the fixture needs the inode to stay, or it is only the other test again"
        );
        assert_eq!(
            read(&socket),
            None,
            "same inode, another binding: the record cannot name this socket"
        );
        let _ = std::fs::remove_dir_all(socket.parent().expect("a parent"));
    }

    /// A record from a build that wrote no stamp is not this socket's answer: it cannot prove
    /// which binding it names, so a reader that accepted it would take the inode as the whole check.
    #[test]
    fn a_record_from_a_build_without_the_stamp_is_not_an_answer() {
        use std::os::unix::fs::MetadataExt;

        let (socket, _l) = a_socket("unstamped");
        let m = std::fs::metadata(&socket).expect("the socket");
        std::fs::write(
            path(&socket),
            format!("socket {}:{}\nplacement host:lab2x1\n", m.dev(), m.ino()),
        )
        .expect("the old build's record");
        assert_eq!(
            read(&socket),
            None,
            "a record that cannot name a binding is not this socket's answer"
        );
        let _ = std::fs::remove_dir_all(socket.parent().expect("a parent"));
    }
}
