//! Where this box's letibot config lives: one resolver for every reader, so the launcher, the
//! daemon, the head and the bridge cannot read different files.

mod private;
pub use private::{
    PRIVATE_DIR, PRIVATE_FILE, create_private, create_private_dir, make_private, mode_of,
    readable_by_others, write_private, write_with_mode,
};

use std::ffi::{OsStr, OsString};
use std::path::{Component, Path, PathBuf};

/// The variables the rule reads, taken once so a test names its own instead of setting the
/// process's, which is global.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Env {
    pub xdg_config_home: Option<OsString>,
    pub xdg_data_home: Option<OsString>,
    pub home: Option<OsString>,
}

impl Env {
    pub fn of_process() -> Env {
        Env {
            xdg_config_home: std::env::var_os("XDG_CONFIG_HOME"),
            xdg_data_home: std::env::var_os("XDG_DATA_HOME"),
            home: std::env::var_os("HOME"),
        }
    }
}

/// A variable as a base directory. Empty and relative values are unset, as the XDG spec has it:
/// a relative one would resolve against the cwd, which a workspace chooses.
pub fn absolute(value: Option<&OsString>) -> Option<PathBuf> {
    value.map(PathBuf::from).filter(|p| p.is_absolute())
}

/// `$XDG_CONFIG_HOME`, else `~/.config`.
pub fn config_home_in(env: &Env) -> Option<PathBuf> {
    absolute(env.xdg_config_home.as_ref())
        .or_else(|| absolute(env.home.as_ref()).map(|h| h.join(".config")))
}

pub fn config_home() -> Option<PathBuf> {
    config_home_in(&Env::of_process())
}

/// `$XDG_CONFIG_HOME/letibot`, else `~/.config/letibot`.
pub fn config_dir_in(env: &Env) -> Option<PathBuf> {
    config_home_in(env).map(|d| d.join("letibot"))
}

pub fn config_dir() -> Option<PathBuf> {
    config_dir_in(&Env::of_process())
}

/// The providers file under [`config_dir_in`].
pub fn providers_file_in(env: &Env) -> Option<PathBuf> {
    config_dir_in(env).map(|d| d.join("providers.toml"))
}

/// `$XDG_DATA_HOME`, else `~/.local/share` - where the store, the room and the landing roots live.
pub fn data_home_in(env: &Env) -> Option<PathBuf> {
    absolute(env.xdg_data_home.as_ref())
        .or_else(|| absolute(env.home.as_ref()).map(|h| h.join(".local/share")))
}

pub fn data_home() -> Option<PathBuf> {
    data_home_in(&Env::of_process())
}

/// `$XDG_DATA_HOME/letibot`, else `~/.local/share/letibot` - the one data directory: the store, the
/// room's socket record, the landing worktrees and a session's plugin scope.
pub fn data_dir_in(env: &Env) -> Option<PathBuf> {
    data_home_in(env).map(|d| d.join("letibot"))
}

pub fn data_dir() -> Option<PathBuf> {
    data_dir_in(&Env::of_process())
}

/// The variable that moves every session's logs: what a test that spawns a daemon sets, so it
/// never writes into the box's real data directory.
pub const LOGS_ROOT: &str = "LETIBOT_LOGS_ROOT";

/// `$LETIBOT_LOGS_ROOT`, else `<data dir>/logs`: under it each session keeps its own record
/// streams, `<root>/<session id>/`. One rule for the daemon and for a parent that captures a
/// daemon's output. `None` with no `$HOME` and no `XDG_DATA_HOME`.
pub fn logs_root_in(env: &Env, var: Option<&OsStr>) -> Option<PathBuf> {
    var.filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| data_dir_in(env).map(|d| d.join("logs")))
}

pub fn logs_root() -> Option<PathBuf> {
    logs_root_in(&Env::of_process(), std::env::var_os(LOGS_ROOT).as_deref())
}

/// [`logs_root`] under one session's id: that session's own log directory.
pub fn session_logs_dir(session: &str) -> Option<PathBuf> {
    logs_root().map(|root| root.join(session))
}

/// The runtime record `letibot-mcp head-api` leaves in the data directory when it starts: its
/// `listen` address, its `token_file` path and the `operator_secret` the operator-side routes
/// (pairing approval, links, revoke) require. Mode 0600, one spelling for both readers: the server
/// writes it and a local daemon's `/login chat` reads it.
pub const HEAD_API_STATE: &str = "head-api.json";

/// `<data dir>/head-api.json` ([`HEAD_API_STATE`]).
pub fn head_api_state_in(env: &Env) -> Option<PathBuf> {
    data_dir_in(env).map(|d| d.join(HEAD_API_STATE))
}

pub fn head_api_state() -> Option<PathBuf> {
    head_api_state_in(&Env::of_process())
}

/// The file a daemon writes its start record to, in its first session's log directory: its pid,
/// session and argv before anything that can fail, and how it ended whenever it ends early. The
/// bridge reads the same file to say why a daemon it started ended, so the name is one spelling.
pub const START_RECORD: &str = "daemon-start.log";

/// Where the daemon of `session` keeps its start record ([`START_RECORD`]).
pub fn start_record_at(session: &str) -> Option<PathBuf> {
    session_logs_dir(session).map(|dir| dir.join(START_RECORD))
}

/// Says whether a process under test refuses the default data directory. A debug build answers yes
/// on its own, because a debug build of this tree is a test or a debugging session - the daemon
/// and the head are installed as release bins - so an agent's `cargo test` needs no ceremony.
pub const REFUSE_DEFAULT_STORE: &str = "LETIBOT_REFUSE_DEFAULT_STORE";

/// Says this process has no Claude Code, whatever is on `PATH`: a list a test asserts on must not
/// carry the rows of the box it runs on. Unset, empty and `0` leave the answer to `PATH`.
pub const NO_CLAUDE_CODE: &str = "LETIBOT_NO_CLAUDE_CODE";

/// Does [`NO_CLAUDE_CODE`] turn Claude Code off here?
pub fn claude_code_is_off() -> bool {
    claude_code_is_off_given(std::env::var_os(NO_CLAUDE_CODE).as_deref())
}

/// [`claude_code_is_off`] with the reading handed in, so its test sets no variable.
fn claude_code_is_off_given(flag: Option<&std::ffi::OsStr>) -> bool {
    flag.is_some_and(|v| !v.is_empty() && v != "0")
}

/// May this process not fall back to the default data directory? Unset, a debug build says yes and
/// a release build no; `0` says no to both, so a debug run that means the operator's store says so
/// in one word, and `1` guards a release test run.
pub fn refuses_default_store() -> bool {
    refuses_default_store_given(std::env::var(REFUSE_DEFAULT_STORE).ok().as_deref())
}

/// [`refuses_default_store`] with the reading handed in rather than read - the seam its test
/// uses, so the test never sets a variable the run may have set for real.
fn refuses_default_store_given(flag: Option<&str>) -> bool {
    match flag {
        Some("0") => false,
        Some(v) if !v.is_empty() => true,
        _ => cfg!(debug_assertions),
    }
}

/// A runtime directory a run under test may resolve instead of the box's live one: a scratch of
/// this process's own, under the temp directory - the directory `letibot_testenv::runtime_scratch`
/// names and hands to every child it starts, so a daemon a test spawned and the test agree on one
/// path.
pub fn test_runtime_dir() -> PathBuf {
    std::env::temp_dir().join(format!("letibot-testenv-run-{}", std::process::id()))
}

/// This box's live per-user runtime dir, `/run/user/<uid>` - what a daemon resolves when nothing
/// sets `XDG_RUNTIME_DIR`. `getuid` is asked of the C library `std` links anyway, so this crate
/// keeps its empty dependency list.
pub fn live_runtime_base() -> PathBuf {
    unsafe extern "C" {
        fn getuid() -> u32;
    }
    // SAFETY: getuid cannot fail.
    PathBuf::from(format!("/run/user/{}", unsafe { getuid() }))
}

/// Is cargo the one running this process - a test binary, or a child a test started? `cargo test`
/// sets `CARGO_MANIFEST_DIR` for the binary it runs and for everything that binary spawns; an
/// installed binary has none.
pub fn cargo_is_running_us() -> bool {
    std::env::var_os("CARGO_MANIFEST_DIR").is_some()
}

/// The runtime base a process resolves, from the base its caller read: `runtime_base` itself,
/// except that a run under test ([`refuses_default_store`]) may never resolve the box's LIVE
/// per-user runtime dir, where a running daemon keeps its sockets and a seat its job logs. A test
/// of this tree once resolved it there and deleted a running seat's job log directory.
///
/// - `cargo` is running us (a test binary, or a child of one): [`test_runtime_dir`], made - so a
///   test that says nothing about its runtime directory still never names the live one.
/// - a person started a debug build by hand: a panic naming the variable, because that reader
///   chose the directory and only they can say which one they meant.
///
/// Both the base and the live one are handed in, with whether this run is under test and whether
/// cargo runs it: the callers resolve the uid, and this crate has no dependencies to ask the kernel.
pub fn runtime_base_for_test(
    runtime_base: &Path,
    live: &Path,
    refuses_default: bool,
    cargo: bool,
) -> PathBuf {
    if !refuses_default || runtime_base != live {
        return runtime_base.to_path_buf();
    }
    if cargo {
        let scratch = test_runtime_dir();
        let _ = std::fs::create_dir_all(&scratch);
        return scratch;
    }
    panic!(
        "runtime dir: this process is under test and resolves `{}` - the box's LIVE runtime dir, \
         where running seats keep their job logs. Give the test a runtime dir of its own \
         (`XDG_RUNTIME_DIR` through `letibot_testenv::isolate()` or `EnvGuard::lock().set(..)`), or \
         set {REFUSE_DEFAULT_STORE}=0 to drive the live daemon on purpose",
        runtime_base.display(),
    );
}

/// End the process when `path` is this process's default data directory or anything inside it, and
/// this run may not open the store there.
///
/// It ends the process rather than panicking, because a store is opened from watcher, link and
/// client threads nobody joins: there a panic is a test waiting for an answer that never comes.
pub fn refuse_the_default_store(path: &Path) {
    let Some(why) = refusal_at(path, data_dir().as_deref(), refuses_default_store()) else {
        return;
    };
    // Printed before the abort, since an abort has no hook to say anything of its own.
    eprintln!("\nletibot: {why}");
    std::process::abort();
}

/// The refusal [`refuse_the_default_store`] acts on, with the path, the default data directory and
/// the answer handed in: `None` means the open may go ahead. A path that does not exist yet is
/// compared as its parent resolves, because a store's first open is the one that creates it.
pub fn refusal_at(path: &Path, default: Option<&Path>, refuse: bool) -> Option<String> {
    if !refuse {
        return None;
    }
    let default = resolve(default?);
    let at = resolve(path);
    if at != default && !at.starts_with(&default) {
        return None;
    }
    Some(format!(
        "`{}` is the default data directory `{}`, which a process under test must not open the \
         store in: the rows would outlive the test and read as real ones. Give the test its own \
         data directory (a tempdir in `XDG_DATA_HOME`, or `--store`), or set \
         {REFUSE_DEFAULT_STORE}=0 to mean this directory.",
        path.display(),
        default.display()
    ))
}

/// `path` with its directory resolved where it exists: `..` and a symlinked parent cannot make the
/// operator's store look like somebody else's. The file itself is not canonicalised - a store
/// being opened for the first time is not there yet.
fn resolve(path: &Path) -> PathBuf {
    if let Ok(real) = std::fs::canonicalize(path) {
        return real;
    }
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    match (std::fs::canonicalize(parent), path.file_name()) {
        (Ok(dir), Some(name)) => dir.join(name),
        _ => path.to_path_buf(),
    }
}

/// The canonical key of a path, for every comparison between paths the caller may not have created
/// yet: `..` resolved, `.` and a trailing slash dropped, and a symlink followed as far as the path
/// exists - so a file a command wants to CREATE is keyed where it will really live. Two spellings of
/// one path share a key, and a path that only STARTS with another name - `/build-other` against
/// `/build` - does not.
///
/// One rule for every book in the tree that compares paths: `letibot_tools::view` re-exports it for
/// its grants and the plugin trust book keys its write records by it. The tail that does not exist
/// yet is the whole point: on a Mac `/var/folders/...` and `/private/var/folders/...` are one place,
/// and a caller that canonicalised only what is already there writes one file down twice.
pub fn key(path: &Path) -> PathBuf {
    let flat = lexical(path);
    // The deepest ancestor that is really there, so the tail that is not (yet) is joined onto the
    // resolved prefix rather than compared as the literal a caller spelled.
    let mut probe = flat.clone();
    let mut tail: Vec<OsString> = Vec::new();
    loop {
        if let Ok(real) = std::fs::canonicalize(&probe) {
            return tail.iter().rev().fold(real, |at, seg| at.join(seg));
        }
        match (probe.file_name().map(|n| n.to_os_string()), probe.parent()) {
            (Some(name), Some(parent)) => {
                tail.push(name);
                probe = parent.to_path_buf();
            }
            // Nothing of it is there: the lexical key is the honest answer.
            _ => return flat,
        }
    }
}

/// [`key`] without touching the filesystem: a grant is often made before the path exists.
fn lexical(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in path.components() {
        match c {
            Component::CurDir => {}
            // `pop` on the root answers `false` and leaves it, which is what `..` at the top
            // of an absolute path means.
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other),
        }
    }
    out
}

/// A span as the file writes it - `45m`, `1h30m`, `90s`, `2d`, or a bare `0` - or a refusal
/// naming the shape. A bare number other than `0` is refused: minutes and seconds both read it.
pub fn parse_span(s: &str) -> Result<std::time::Duration, String> {
    let t = s.trim();
    if t == "0" {
        return Ok(std::time::Duration::ZERO);
    }
    let refuse = || {
        format!(
            "\"{t}\" is not a span: write a number and a unit - `45m`, `1h30m`, `90s`, `2d` - \
             or `0`"
        )
    };
    let (mut secs, mut digits, mut any) = (0u64, String::new(), false);
    for c in t.chars() {
        if c.is_ascii_digit() {
            digits.push(c);
            continue;
        }
        let per = match c {
            's' => 1,
            'm' => 60,
            'h' => 3600,
            'd' => 86_400,
            _ => return Err(refuse()),
        };
        let n: u64 = digits.parse().map_err(|_| refuse())?;
        secs = n
            .checked_mul(per)
            .and_then(|x| secs.checked_add(x))
            .ok_or_else(refuse)?;
        digits.clear();
        any = true;
    }
    if !any || !digits.is_empty() {
        return Err(refuse());
    }
    Ok(std::time::Duration::from_secs(secs))
}

/// Where this process's executable stands, for a command line that names it. Linux appends
/// ` (deleted)` to the path of a replaced file, and that spelling is no program. `None` when no
/// file stands there.
pub fn own_exe() -> Option<PathBuf> {
    standing(std::env::current_exe().ok()?)
}

#[cfg(unix)]
fn standing(exe: PathBuf) -> Option<PathBuf> {
    use std::os::unix::ffi::OsStrExt;
    if exe.is_file() {
        return Some(exe);
    }
    let path = exe.as_os_str().as_bytes().strip_suffix(b" (deleted)")?;
    Some(PathBuf::from(OsStr::from_bytes(path))).filter(|p| p.is_file())
}

#[cfg(not(unix))]
fn standing(exe: PathBuf) -> Option<PathBuf> {
    exe.is_file().then_some(exe)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn a_replaced_executable_is_named_by_the_path_its_successor_stands_at() {
        let dir = std::env::temp_dir().join(format!("letibot-own-exe-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let exe = dir.join("harnessd");
        let marked = dir.join("harnessd (deleted)");
        assert_eq!(standing(marked.clone()), None, "nothing stands there");
        std::fs::write(&exe, "next").unwrap();
        assert_eq!(standing(marked.clone()), Some(exe.clone()));
        assert_eq!(standing(exe.clone()), Some(exe));
        std::fs::write(&marked, "a name of its own").unwrap();
        assert_eq!(standing(marked.clone()), Some(marked));
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn env(xdg: Option<&str>, home: Option<&str>) -> Env {
        Env {
            xdg_config_home: xdg.map(OsString::from),
            xdg_data_home: None,
            home: home.map(OsString::from),
        }
    }

    /// The rule exists for the file a command is about to CREATE: it has no inode to canonicalise,
    /// so a key that fell back to the literal spelling held two records for one place on a Mac
    /// (`/var/folders/...` and `/private/var/folders/...`). `key` resolves the deepest ancestor that
    /// is really there and joins the rest on, which is the same key the path takes once it exists.
    #[cfg(unix)]
    #[test]
    fn a_path_that_is_not_there_yet_is_keyed_under_its_real_directory() {
        let root = std::env::temp_dir().join(format!("letibot-key-{}", std::process::id()));
        let real = root.join("real");
        let link = root.join("link");
        std::fs::create_dir_all(&real).unwrap();
        let _ = std::fs::remove_file(&link);
        std::os::unix::fs::symlink(&real, &link).unwrap();
        // `key` of the directory is what the resolved prefix is: on a Mac this is the `/private/var`
        // spelling of the temp dir, which is the whole point.
        let at = key(&real);
        let through = link.join("src/lib.rs");
        assert_eq!(
            key(&through),
            at.join("src/lib.rs"),
            "the symlink is followed as far as the path exists"
        );
        // `..`, a `.` and a trailing slash are the same file, and none of them is on disk.
        assert_eq!(key(&real.join("src/../src/./lib.rs/")), key(&through));
        // Nothing of it is there: the root plus the literal tail, never a guess at a cwd.
        assert_eq!(
            key(Path::new("/no/such/place/at/all")),
            PathBuf::from("/no/such/place/at/all")
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn an_empty_xdg_config_home_is_unset() {
        for xdg in [Some(""), Some("relative/dir"), None] {
            assert_eq!(
                config_dir_in(&env(xdg, Some("/home/op"))),
                Some(PathBuf::from("/home/op/.config/letibot")),
                "XDG_CONFIG_HOME={xdg:?}"
            );
        }
        assert_eq!(
            providers_file_in(&env(Some("/x"), Some("/home/op"))),
            Some(PathBuf::from("/x/letibot/providers.toml"))
        );
    }

    #[test]
    fn no_home_and_no_xdg_is_no_config_dir() {
        assert_eq!(config_dir_in(&env(None, None)), None);
        assert_eq!(config_dir_in(&env(Some(""), Some(""))), None);
        assert_eq!(config_dir_in(&env(None, Some("rel"))), None);
    }

    /// The variable's when it is set and not empty, the data directory's otherwise, and nowhere
    /// with no `$HOME` and no `XDG_DATA_HOME`; one session's directory and record are under it.
    #[test]
    fn the_logs_root_is_the_variables_else_the_data_dirs() {
        let e = env(None, Some("/home/op"));
        assert_eq!(
            logs_root_in(&e, Some(OsStr::new("/tmp/a-test/logs"))),
            Some(PathBuf::from("/tmp/a-test/logs"))
        );
        for unset in [None, Some(OsStr::new(""))] {
            assert_eq!(
                logs_root_in(&e, unset),
                Some(PathBuf::from("/home/op/.local/share/letibot/logs")),
                "LETIBOT_LOGS_ROOT={unset:?}"
            );
        }
        let xdg = Env {
            xdg_config_home: None,
            xdg_data_home: Some(OsString::from("/xdg/data")),
            home: Some(OsString::from("/home/op")),
        };
        assert_eq!(
            logs_root_in(&xdg, None),
            Some(PathBuf::from("/xdg/data/letibot/logs")),
            "the data directory is `$XDG_DATA_HOME/letibot` before `~/.local/share/letibot`"
        );
        assert_eq!(logs_root_in(&env(None, None), None), None);
        assert_eq!(logs_root_in(&env(None, None), Some(OsStr::new(""))), None);
    }

    /// The head API's runtime record is one name under the data directory, and nowhere without one.
    #[test]
    fn the_head_api_state_is_in_the_data_directory() {
        let home = env(None, Some("/home/op"));
        assert_eq!(
            head_api_state_in(&home),
            Some(PathBuf::from("/home/op/.local/share/letibot/head-api.json"))
        );
        let xdg = Env {
            xdg_config_home: None,
            xdg_data_home: Some(OsString::from("/xdg/data")),
            home: Some(OsString::from("/home/op")),
        };
        assert_eq!(
            head_api_state_in(&xdg),
            Some(PathBuf::from("/xdg/data/letibot/head-api.json"))
        );
        assert_eq!(head_api_state_in(&env(None, None)), None);
    }

    /// The flag answers yes and no outright; with nothing said, the build profile answers - a debug
    /// build is a test or a debugging session, a release build is the installed product.
    #[test]
    fn the_flag_answers_outright_and_the_profile_answers_when_it_is_unset() {
        assert!(refuses_default_store_given(Some("1")));
        assert!(refuses_default_store_given(Some("true")));
        assert!(!refuses_default_store_given(Some("0")));
        assert_eq!(refuses_default_store_given(None), cfg!(debug_assertions));
        assert_eq!(
            refuses_default_store_given(Some("")),
            cfg!(debug_assertions)
        );
    }

    #[test]
    fn only_a_set_switch_turns_claude_code_off() {
        let off = |v: Option<&str>| claude_code_is_off_given(v.map(std::ffi::OsStr::new));
        assert!(off(Some("1")));
        assert!(off(Some("true")));
        assert!(!off(Some("0")));
        assert!(!off(Some("")));
        assert!(!off(None));
    }

    /// The store's own directory, a file of it and a project file under it are all refused; a
    /// scratch of the test's own - even one whose name starts the same - is not.
    #[test]
    fn the_default_data_directory_and_what_is_under_it_are_refused() {
        let default = Path::new("/home/op/.local/share/letibot");
        let cases: [&str; 4] = [
            "/home/op/.local/share/letibot",
            "/home/op/.local/share/letibot/sessions.db",
            "/home/op/.local/share/letibot/shared.db",
            "/home/op/.local/share/letibot/projects/abc123.db",
        ];
        for case in cases {
            let why = refusal_at(Path::new(case), Some(default), true)
                .unwrap_or_else(|| panic!("{case} is the default data directory"));
            assert!(why.contains(REFUSE_DEFAULT_STORE), "{why}");
            assert!(why.contains(case), "{why}");
        }
        for case in [
            "/home/op/.local/share/letibot-other/sessions.db",
            "/tmp/x/sessions.db",
        ] {
            assert_eq!(
                refusal_at(Path::new(case), Some(default), true),
                None,
                "{case}"
            );
        }
        // The same paths with the flag off: nothing is refused, which is how the operator's own
        // daemon opens the store it is meant to open.
        assert_eq!(refusal_at(default, Some(default), false), None);
        assert_eq!(
            refusal_at(
                Path::new("/home/op/.local/share/letibot/sessions.db"),
                Some(default),
                false
            ),
            None
        );
        // And nothing said about the default at all is nothing to refuse.
        assert_eq!(
            refusal_at(Path::new("/home/op/.local/share/letibot/x.db"), None, true),
            None
        );
    }

    /// A `..` or a symlinked parent cannot make the default directory look like someone else's.
    #[test]
    fn a_path_is_compared_with_its_directory_resolved() {
        let scratch = std::env::temp_dir().join(format!("letibot-paths-{}", std::process::id()));
        let store = scratch.join("real/letibot");
        std::fs::create_dir_all(&store).unwrap();
        std::fs::create_dir_all(scratch.join("real/letibot-other")).unwrap();
        let through_dots = scratch.join("real/letibot/../letibot/sessions.db");
        assert!(
            refusal_at(&through_dots, Some(&store), true).is_some(),
            "a `..` spelling of the default is refused"
        );
        assert_eq!(
            refusal_at(
                &scratch.join("real/letibot-other/sessions.db"),
                Some(&store),
                true
            ),
            None
        );
        let _ = std::fs::remove_dir_all(&scratch);
    }

    /// The door ENDS the process: a store is opened from threads a test never joins, and a refusal
    /// there has to be a failure of the run rather than a thread somebody waits on for ever. Run as
    /// a child of this binary, because an abort's only observable is how the process went.
    #[test]
    fn the_door_ends_the_process_rather_than_unwinding() {
        const CHILD: &str = "LETIBOT_PATHS_ABORT_CHILD";
        if std::env::var_os(CHILD).is_some() {
            // The child: `HOME` is the fixture, so the default data directory is the one below.
            let dir = data_dir().expect("a data directory in this child");
            refuse_the_default_store(&dir.join("shared.db"));
            unreachable!("the door ends the process");
        }
        let root = std::env::temp_dir().join(format!("letibot-paths-abort-{}", std::process::id()));
        let store = root.join(".local/share/letibot");
        std::fs::create_dir_all(&store).unwrap();
        let out = std::process::Command::new(std::env::current_exe().expect("this test binary"))
            .args([
                "--exact",
                "tests::the_door_ends_the_process_rather_than_unwinding",
                "--nocapture",
            ])
            .env(CHILD, "1")
            .env("HOME", &root)
            .env(REFUSE_DEFAULT_STORE, "1")
            .env_remove("XDG_DATA_HOME")
            .output()
            .expect("the child runs");
        let said = String::from_utf8_lossy(&out.stderr).into_owned();
        assert!(
            !out.status.success() && out.status.code().is_none(),
            "an abort, not an exit status: {:?} {said}",
            out.status
        );
        assert!(said.contains("must not open the store in"), "{said}");
        assert!(
            said.contains(&store.join("shared.db").display().to_string()),
            "{said}"
        );
        let _ = std::fs::remove_dir_all(&root);
    }
}
