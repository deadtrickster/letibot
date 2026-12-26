//! A session's own tmux server: the two variables that decide which socket a bare `tmux` reaches.
//!
//! On 2026-12-02 a subagent at `allow-all`, on lab2x1, ran `tmux kill-server` and took down the
//! operator's whole byobu server: a bare `tmux` resolves `/tmp/tmux-<uid>/default`, and that socket
//! is the operator's. A session has no business on it, at any mode, so every exec door of a session
//! points `TMUX_TMPDIR` at a directory of its own and drops `TMUX`.

use std::path::{Path, PathBuf};

/// The variable a tmux client resolves its server's socket directory under, when `TMUX` names no
/// socket. Unset, it is `$TMPDIR` and then `/tmp` — where the operator's server lives.
pub const SOCKET_DIR: &str = "TMUX_TMPDIR";

/// The variable a client running INSIDE a server's pane carries: that server's socket path. A tmux
/// that finds it connects there whatever [`SOCKET_DIR`] says, so it must not cross into a session.
pub const CLIENT: &str = "TMUX";

/// Whether `name` is a variable a session's own environment decides for itself. A project `.env`, a
/// perimeter pair or a call's own env naming one of these is dropped: the answer is not theirs.
pub fn reserved(name: &str) -> bool {
    name == SOCKET_DIR || name == CLIENT
}

/// The longest socket path a tmux client can name. `sockaddr_un`'s `sun_path` is 108 bytes and the
/// terminator is one, and macOS has 104. Measured on 2026-12-02: a base one byte too far answers
/// `error connecting to <path> (File name too long)` and NOTHING runs, so the budget is checked.
const SUN_PATH_MAX: usize = 104;

/// The deepest base a [`socket_path`] can be made from. A socket is `<base>/tmux-<uid>/default`,
/// and a uid is 20 digits at its widest, so 104 - 1 - 5 - 20 - 1 - 7 = 70 is the base's own bound.
const BASE_MAX: usize = 70;

/// `<base>/tmux-<uid>/default`: the path tmux really opens, so the length rule is about this and
/// not about the directory it is made from.
pub fn socket_path(base: &Path) -> PathBuf {
    base.join(format!("tmux-{}", uid())).join("default")
}

fn uid() -> u32 {
    // SAFETY: `getuid` takes no arguments, cannot fail, and touches no memory.
    unsafe { libc::getuid() }
}

/// Whether a base is short enough that tmux can name the socket under it. Both halves of the
/// budget, because the uid's own width is a fact of the box and the socket's is the truth.
pub fn fits(base: &Path) -> bool {
    base.as_os_str().len() <= BASE_MAX && socket_path(base).as_os_str().len() < SUN_PATH_MAX
}

/// The directory a session's tmux sockets live in, made 0700 if it is not there; the base may not
/// be the session's own directory, see [`own_server`].
///
/// A base that does not exist is not an error tmux reports: measured on 2026-12-02, a `TMUX_TMPDIR`
/// pointing nowhere let `tmux new-session` answer 0 and put the session on `/tmp/tmux-<uid>/default`
/// — the operator's socket, silently. So the directory is made before any command of the session
/// runs, and `create_dir_all` here is load-bearing, not tidiness.
pub fn own_server(dir: &Path, session_tmp: Option<&Path>) -> Vec<(String, String)> {
    let base = own_server_dir(dir, session_tmp);
    vec![(SOCKET_DIR.to_string(), base.display().to_string())]
}

/// The base [`own_server`] named, made 0700.
///
/// The session's own directory is the first choice. A daemon whose per-session path is deep cannot
/// use it — this box's `/Users/dead/.cache/letibot/gc/…/tmp/spill/tmux` is 104 bytes before the
/// socket's own name — so a short hashed name under `/tmp` stands in. That is the same directory
/// every time for a given session (the hash is of its path), so a restart reuses its server's
/// socket, and it is nobody else's: the name is the session's, and `/tmp` is not the socket
/// DIRECTORY, so `/tmp/tmux-<uid>/default` is still out of reach.
pub fn own_server_dir(dir: &Path, session_tmp: Option<&Path>) -> PathBuf {
    let own = dir.join("tmux");
    let fell_back = !fits(&own);
    let base = if !fell_back {
        own
    } else {
        let hash = crate::spill::content_hash(dir.as_os_str().as_encoded_bytes());
        let short = PathBuf::from("/tmp").join(format!("letibot-tmux-{}", &hash[..12]));
        // The confined view's `/tmp` is bound to the session's own, so the same NAME has to exist
        // there too or the base is absent inside the view — and an absent base is the silent
        // fall-back to the operator's socket.
        if let Some(tmp) = session_tmp
            && let Some(name) = short.file_name()
        {
            make_0700(&tmp.join(name));
        }
        short
    };
    make_0700(&base);
    if fell_back {
        own_by(&base, dir);
    }
    base
}

/// The file in a short base that names the session directory it stands in for.
const OWNER: &str = ".owner";

/// Write down whose short base this is, and sweep the short bases whose session directory is gone,
/// once per process since `/tmp` can hold many. A base nobody's directory names is a server nobody
/// can reach again, and every session would otherwise leave one behind for good.
fn own_by(base: &Path, dir: &Path) {
    static SWEPT: std::sync::Once = std::sync::Once::new();
    SWEPT.call_once(|| sweep_orphans(Path::new("/tmp")));
    let file = base.join(OWNER);
    if std::fs::read(&file).ok().as_deref() != Some(dir.as_os_str().as_encoded_bytes()) {
        let _ = std::fs::write(&file, dir.as_os_str().as_encoded_bytes());
    }
}

/// Remove every `letibot-tmux-*` under `tmp` whose [`OWNER`] names a directory that no longer
/// exists. A base with no owner file is left: nothing says whose it is.
fn sweep_orphans(tmp: &Path) {
    use std::os::unix::ffi::OsStrExt;
    for entry in std::fs::read_dir(tmp).into_iter().flatten().flatten() {
        if !entry.file_name().as_bytes().starts_with(b"letibot-tmux-") {
            continue;
        }
        let Ok(owner) = std::fs::read(entry.path().join(OWNER)) else {
            continue;
        };
        let owner = Path::new(std::ffi::OsStr::from_bytes(&owner));
        if owner.is_absolute() && !owner.exists() {
            let _ = std::fs::remove_dir_all(entry.path());
        }
    }
}

fn make_0700(dir: &Path) {
    use std::os::unix::fs::DirBuilderExt;
    let made = std::fs::DirBuilder::new()
        .mode(0o700)
        .recursive(true)
        .create(dir);
    if let Err(e) = made
        && e.kind() != std::io::ErrorKind::AlreadyExists
    {
        // A tmux whose base cannot be made falls back to the default socket silently, which is the
        // defect this module exists for; nothing here can refuse a session's whole exec path over
        // it, so it is said where an operator reads it.
        eprintln!(
            "letibot: this session's tmux directory {}: {e}",
            dir.display()
        );
    }
}

/// The pairs a session's OWN environment carries, with [`reserved`] names dropped: the base is
/// ours and `TMUX` never crosses, so a shell the model starts inside a tmux pane cannot hand one
/// back in.
pub fn without_reserved(pairs: Vec<(String, String)>) -> Vec<(String, String)> {
    pairs.into_iter().filter(|(k, _)| !reserved(k)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The base rule is the socket's own length, and it is a hard limit: measured, a base one byte
    /// over answers `File name too long` and the command never starts.
    #[test]
    fn a_deep_session_directory_falls_back_to_a_short_name_and_a_shallow_one_does_not() {
        let shallow = Path::new("/run/user/1000/letibot/8d14980a6726/tmp/spill");
        assert_eq!(own_server_dir(shallow, None), shallow.join("tmux"));

        let deep = Path::new(
            "/Users/dead/.cache/letibot/gc/this-box/s-1793291906601242000-sub-1796238971201029000/tmp/spill",
        );
        let base = own_server_dir(deep, None);
        assert!(base.starts_with("/tmp"), "{}", base.display());
        assert!(
            fits(&base),
            "{} is {} bytes",
            base.display(),
            socket_path(&base).as_os_str().len()
        );
        // The same session answers the same name every time, so a restart reuses its socket.
        assert_eq!(base, own_server_dir(deep, None));
        // And two sessions never share one.
        assert_ne!(base, own_server_dir(&deep.join("sub"), None));
    }

    /// A short base names the session directory it stands in for, and the sweep removes the bases
    /// whose directory is gone and keeps the rest - including one nothing names.
    #[test]
    fn a_short_base_whose_session_directory_is_gone_is_swept() {
        let tmp = std::env::temp_dir().join(format!("tmux-sweep-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        let live = tmp.join("live-session");
        std::fs::create_dir_all(&live).unwrap();
        let base = |name: &str, owner: Option<&Path>| {
            let b = tmp.join(format!("letibot-tmux-{name}"));
            std::fs::create_dir_all(&b).unwrap();
            if let Some(o) = owner {
                std::fs::write(b.join(OWNER), o.as_os_str().as_encoded_bytes()).unwrap();
            }
            b
        };
        let kept = base("live", Some(&live));
        let gone = base("gone", Some(&tmp.join("a-session-that-ended")));
        let unnamed = base("unnamed", None);
        sweep_orphans(&tmp);
        assert!(kept.exists(), "a live session's base is kept");
        assert!(
            !gone.exists(),
            "a base whose session directory is gone is swept"
        );
        assert!(unnamed.exists(), "a base nothing names is left alone");
        let _ = std::fs::remove_dir_all(&tmp);
    }

    /// `TMUX` is a client's own socket path, and it wins over `TMUX_TMPDIR`; nothing a project file
    /// or a call says may put one back.
    #[test]
    fn a_pair_naming_the_socket_or_the_client_is_dropped() {
        let kept = without_reserved(vec![
            (CLIENT.to_string(), "/tmp/tmux-501/default,1,0".to_string()),
            (SOCKET_DIR.to_string(), "/tmp".to_string()),
            ("TERM".to_string(), "xterm".to_string()),
        ]);
        assert_eq!(kept, vec![("TERM".to_string(), "xterm".to_string())]);
        assert!(reserved(CLIENT) && reserved(SOCKET_DIR) && !reserved("TMUX_PANE"));
    }
}
