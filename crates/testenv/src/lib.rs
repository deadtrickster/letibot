//! Tests kept off the box they run on: a session's `LETIBOT_*` doors reach every command it spawns,
//! so a `cargo test` inherits the operator's live daemon. [`command`] spawns without them,
//! [`isolate`] clears this process, and [`EnvGuard`] is the one reader-writer lock over it: tests
//! that change the env hold it alone, tests that read env-dependent state hold it shared.

use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{OnceLock, RwLock, RwLockReadGuard, RwLockWriteGuard};

/// The `LETIBOT_*` variables a test keeps: read-only apparatus the tests measure against, and the
/// gate's own switches. Every other `LETIBOT_*` is a door to something live.
pub const KEPT: &[&str] = &[
    "LETIBOT_VOCAB_GGUF",
    "LETIBOT_GLM_GGUF",
    "LETIBOT_CALIBRATION",
    "LETIBOT_LLAMA_DIR",
    "LETIBOT_LLAMA_LIB",
    "LETIBOT_REQUIRE_APPARATUS",
    "LETIBOT_APPARATUS_REFUSALS",
    "LETIBOT_CHECK_REAL_STORE",
    // Kept so a child a test starts is under test too: the store doors refuse the default data
    // directory while it is set, and a spawned daemon is the process most able to leak a row.
    letibot_paths::REFUSE_DEFAULT_STORE,
    // Kept for the same child: a daemon it starts must not list the box's own Claude Code.
    letibot_paths::NO_CLAUDE_CODE,
];

/// Whether `name` is a door: a `LETIBOT_*` variable not in [`KEPT`].
pub fn is_door(name: &OsStr) -> bool {
    let Some(name) = name.to_str() else {
        return false;
    };
    name.starts_with("LETIBOT_") && !KEPT.contains(&name)
}

/// The doors in this process's environment now.
pub fn doors() -> Vec<OsString> {
    std::env::vars_os()
        .map(|(k, _)| k)
        .filter(|k| is_door(k))
        .collect()
}

/// `Command::new(program)` with every door removed. A variable the test sets on the command
/// afterwards wins, so a test that means to reach its own daemon says so with `.env(..)`.
pub fn command(program: impl AsRef<OsStr>) -> Command {
    let mut cmd = Command::new(program);
    for d in doors() {
        cmd.env_remove(d);
    }
    // The child is under test too: it resolves the runtime dir its parent uses, a scratch of the
    // harness's own and never the box's live one, which a debug binary refuses outright
    // (`letibot_paths::refuse_live_runtime_dir`).
    cmd.env("XDG_RUNTIME_DIR", isolate_runtime());
    cmd
}

/// The daemon a fixture drives, at the point a fixture stands at: a project nobody configured is
/// `automode` since 2026-11-18, and it refuses to open without an authorisation oracle. Every test
/// here opens in a scratch folder with no mode row and no oracle, so it names the older default.
pub fn daemon(program: impl AsRef<OsStr>) -> Command {
    let mut cmd = command(program);
    cmd.arg("--mode").arg("always-ask");
    cmd
}

/// The identity a fixture repository commits under. It is stated per command rather than read
/// from the box, because whose name a test commit carries is an answer the box must not give.
pub const FIXTURE_IDENTITY: (&str, &str) = ("letibot fixture", "fixture@letibot.invalid");

/// The four variables that hold a box's git configuration out of a spawn, as pairs, for the places
/// that assemble an environment instead of a [`Command`]: a fixture daemon's env, or a confined
/// child's. The identity is NOT here - a caller that asserts whose name a commit carries says its
/// own. [`git_off_box`] is the shape that adds it.
pub const GIT_OFF_BOX_ENV: [(&str, &str); 4] = [
    ("GIT_CONFIG_GLOBAL", "/dev/null"),
    // `/dev/null` is this tree's only spelling for "no config": every box it builds on is a unix.
    // `GIT_CONFIG_NOSYSTEM` is the same request in git's own words, for a git that honours one and
    // not the other.
    ("GIT_CONFIG_SYSTEM", "/dev/null"),
    ("GIT_CONFIG_NOSYSTEM", "1"),
    // A credential question in a test is a hang; this turns it into a failure that names itself.
    ("GIT_TERMINAL_PROMPT", "0"),
];

/// Hold a box's git configuration out of a `git` this crate did not build, and give it an identity.
/// [`git`] and [`git_in`] are the shape a fixture wants; this is for a [`Command`] assembled
/// elsewhere.
///
/// The reason is a measured one: a developer's global `commit.gpgsign = true` (on `xmg`) makes
/// every fixture commit die with "gpg failed to sign the data" on a box whose gpg holds no key, so
/// the test fails on the machine and not on the code. A global `user.name` is the same class of
/// fact. `GIT_TERMINAL_PROMPT=0` turns a credential question into a failure instead of a hang.
///
/// Deliberately absent: `-c commit.gpgsign=false`. A fixture that means to test signing says so in
/// the repository's own config, and a command-line override outranks that and judges nothing.
pub fn git_off_box(cmd: &mut Command) -> &mut Command {
    let (name, email) = FIXTURE_IDENTITY;
    cmd.envs(GIT_OFF_BOX_ENV)
        .env("GIT_AUTHOR_NAME", name)
        .env("GIT_AUTHOR_EMAIL", email)
        .env("GIT_COMMITTER_NAME", name)
        .env("GIT_COMMITTER_EMAIL", email)
}

/// `git` for a test: the doors off, and none of the box's git configuration. See
/// [`git_off_box`].
pub fn git() -> Command {
    let mut cmd = command("git");
    git_off_box(&mut cmd);
    cmd
}

/// [`git`], run in `dir` - the shape almost every fixture wants.
pub fn git_in(dir: impl AsRef<Path>) -> Command {
    let mut cmd = git();
    cmd.current_dir(dir);
    cmd
}

/// The identity and signing policy a fixture repository states in its OWN config.
///
/// [`git`] cannot reach a commit made by code under test: that code inherits the daemon's
/// environment, not the test's, so on a box that signs every commit a landing rebase inside a
/// fixture repository fails however the test spawned its own git. What the repository says about
/// itself is the only thing both paths read.
pub fn repo_config(repo: &Path) {
    for (key, value) in [
        ("user.name", FIXTURE_IDENTITY.0),
        ("user.email", FIXTURE_IDENTITY.1),
        ("commit.gpgsign", "false"),
        ("tag.gpgSign", "false"),
    ] {
        let out = git_in(repo)
            .args(["config", key, value])
            .output()
            .expect("git config runs");
        assert!(
            out.status.success(),
            "`git config {key} {value}` in {}: {}",
            repo.display(),
            String::from_utf8_lossy(&out.stderr)
        );
    }
}

static ENV: RwLock<()> = RwLock::new(());

/// The environment, held for writing: every test in a binary that sets or removes a variable takes
/// this one lock, and the variables it changed are put back when it drops. Not reentrant:
/// [`isolate`] takes it too.
///
/// The lock is a reader-writer one. A test that only READS env-dependent state — opens a confined
/// session (bwrap binds `$HOME/.gitconfig`, the gc dir under `$XDG_CACHE_HOME`), or resolves a
/// config through `$HOME` — takes [`EnvGuard::read`] instead: readers overlap with each other and
/// still exclude every writer, which is what a reader needs while an `OwnBox` test of the same
/// binary moves the directories out from under it.
pub struct EnvGuard {
    saved: Vec<(OsString, Option<OsString>)>,
    _lock: RwLockWriteGuard<'static, ()>,
}

impl EnvGuard {
    pub fn lock() -> EnvGuard {
        EnvGuard {
            saved: Vec::new(),
            _lock: ENV.write().unwrap_or_else(|e| e.into_inner()),
        }
    }

    /// The shared side of the one env lock, for a test that reads `HOME`/`XDG_*`-dependent state
    /// and changes nothing. Readers are never exclusive; a writer waits for all of them to drop.
    /// Not reentrant and not upgradable: a holder must not take [`EnvGuard::lock`] or call
    /// [`isolate`] or [`isolate_data`], which do.
    ///
    /// On Linux the standard lock is write-preferring: a reader that arrives while a writer WAITS
    /// blocks behind it (the standard library promises no policy, so assume this one everywhere).
    /// A test that holds the read side across a wait of its own must therefore be the lock's only
    /// user meanwhile - a sibling test's writer would pin that reader, and through it the test
    /// waiting on the reader (this is how `env.rs` hung on lab1x1). Hold a serial mutex for the
    /// file while it does, and take the side through [`Self::read_within`] so a regression fails
    /// instead of hanging.
    pub fn read() -> EnvRead {
        EnvRead {
            _lock: ENV.read().unwrap_or_else(|e| e.into_inner()),
        }
    }

    /// [`EnvGuard::lock`] that gives up after `within` and answers `None`: for a test whose failure
    /// mode is a deadlock, so it fails in seconds naming the lock instead of hanging until the
    /// harness kills the binary. [`Self::read_within`] is the read side's.
    pub fn lock_within(within: std::time::Duration) -> Option<EnvGuard> {
        try_until(within, || match ENV.try_write() {
            Ok(held) => Some(held),
            Err(std::sync::TryLockError::Poisoned(p)) => Some(p.into_inner()),
            Err(std::sync::TryLockError::WouldBlock) => None,
        })
        .map(|_lock| EnvGuard {
            saved: Vec::new(),
            _lock,
        })
    }

    /// [`EnvGuard::read`] that gives up after `within` and answers `None`. As [`Self::lock_within`].
    pub fn read_within(within: std::time::Duration) -> Option<EnvRead> {
        try_until(within, || match ENV.try_read() {
            Ok(held) => Some(held),
            Err(std::sync::TryLockError::Poisoned(p)) => Some(p.into_inner()),
            Err(std::sync::TryLockError::WouldBlock) => None,
        })
        .map(|_lock| EnvRead { _lock })
    }

    fn save(&mut self, key: &OsStr) {
        if !self.saved.iter().any(|(k, _)| k == key) {
            self.saved.push((key.to_owned(), std::env::var_os(key)));
        }
    }

    pub fn set(&mut self, key: impl AsRef<OsStr>, value: impl AsRef<OsStr>) -> &mut Self {
        self.save(key.as_ref());
        // SAFETY: under ENV, which every test of this binary that writes the environment holds.
        unsafe { std::env::set_var(key, value) };
        self
    }

    pub fn remove(&mut self, key: impl AsRef<OsStr>) -> &mut Self {
        self.save(key.as_ref());
        // SAFETY: as in `set`.
        unsafe { std::env::remove_var(key) };
        self
    }
}

impl Drop for EnvGuard {
    fn drop(&mut self) {
        for (k, v) in self.saved.drain(..).rev() {
            // SAFETY: the lock is still held; `_lock` drops after this body.
            unsafe {
                match v {
                    Some(v) => std::env::set_var(&k, v),
                    None => std::env::remove_var(&k),
                }
            }
        }
    }
}

/// The shared side of the one env lock: held by a reader of env-dependent state, dropped when the
/// reader is done. Takes and restores nothing — reading moves nothing. See [`EnvGuard::read`].
pub struct EnvRead {
    _lock: RwLockReadGuard<'static, ()>,
}

/// Ask `attempt` every couple of milliseconds until it answers `Some`, or `within` has passed. The
/// bounded shape of [`EnvGuard::lock`] and [`EnvGuard::read`]; a lock that is never free is a
/// deadlock, and `None` says so where a blocking call would hang.
fn try_until<T>(within: std::time::Duration, mut attempt: impl FnMut() -> Option<T>) -> Option<T> {
    let deadline = std::time::Instant::now() + within;
    loop {
        if let Some(held) = attempt() {
            return Some(held);
        }
        if std::time::Instant::now() >= deadline {
            return None;
        }
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
}

/// Take the doors off this process and point its XDG dirs at a scratch of its own, once per test
/// binary; answers the scratch. `HOME` stays, so read-only apparatus under it is found. For spawns
/// this crate cannot reach (a tool, a shell, a library) and for config read through XDG.
///
/// [`isolate_data`] is the half that matters for the store, alone, for a test that means to read
/// the operator's config.
pub fn isolate() -> &'static Path {
    static DIR: OnceLock<PathBuf> = OnceLock::new();
    DIR.get_or_init(|| {
        let dir = std::env::temp_dir().join(format!("letibot-testenv-{}", std::process::id()));
        let inherited = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from);
        let mut g = EnvGuard::lock();
        for d in doors() {
            g.remove(d);
        }
        keep_the_user_bus(&mut g, inherited.as_deref());
        for (var, sub) in [
            ("XDG_CONFIG_HOME", "config"),
            ("XDG_DATA_HOME", "data"),
            ("XDG_STATE_HOME", "state"),
            ("XDG_CACHE_HOME", "cache"),
        ] {
            let p = dir.join(sub);
            std::fs::create_dir_all(&p).expect("the scratch XDG dir");
            g.set(var, &p);
        }
        g.set("XDG_RUNTIME_DIR", runtime_scratch());
        // Belt and braces: the XDG dirs above already keep a store out of the operator's data
        // directory, and a child spawned with an emptied environment would otherwise not know.
        g.set(letibot_paths::REFUSE_DEFAULT_STORE, "1");
        // Kept for the life of the process: the guard would put the doors back.
        g.saved.clear();
        dir
    })
}

/// `$XDG_RUNTIME_DIR` at a scratch of this binary's own, once per process, shared by [`isolate`] and
/// [`isolate_data`] so a socket written under one is found under the other. A test that resolves
/// the box's LIVE `/run/user/<uid>` - where a running daemon keeps its sockets and a seat its jobs'
/// logs - is refused by `letibot_paths::refuse_live_runtime_dir`, and one test of this tree that did
/// resolve it there wrote into and deleted a running seat's job log directory.
///
/// The box's own runtime dir holds the user bus, which `XDG_RUNTIME_DIR` is how a `systemd-run
/// --user` (a test's memory-capped scope) finds: [`keep_the_user_bus`] names it before the scratch
/// dir hides it.
fn runtime_scratch() -> &'static Path {
    static RUN: OnceLock<PathBuf> = OnceLock::new();
    RUN.get_or_init(|| {
        let p = std::env::temp_dir().join(format!("letibot-testenv-run-{}", std::process::id()));
        std::fs::create_dir_all(&p).expect("the scratch runtime dir");
        p
    })
}

/// Give this process a runtime dir of its own, once, and answer it - the harness half of
/// `letibot_paths::refuse_live_runtime_dir` for a crate whose own unit tests reach its `rundir()`:
/// under `#[cfg(test)]` that resolution asks here first, so a unit test of this tree gets a
/// scratch dir and never the box's live one, where a running seat keeps its job logs. An
/// integration test is another crate and says its own `XDG_RUNTIME_DIR`; a binary is not under
/// test at all.
pub fn isolate_runtime() -> &'static Path {
    static DONE: OnceLock<()> = OnceLock::new();
    DONE.get_or_init(|| {
        let inherited = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from);
        let mut g = EnvGuard::lock();
        keep_the_user_bus(&mut g, inherited.as_deref());
        g.set("XDG_RUNTIME_DIR", runtime_scratch());
        // Kept for the life of the process: the guard would put the inherited dir back.
        g.saved.clear();
    });
    runtime_scratch()
}

/// Keep the user bus reachable once `$XDG_RUNTIME_DIR` is a scratch dir: with
/// `DBUS_SESSION_BUS_ADDRESS` unset, a client looks for `$XDG_RUNTIME_DIR/bus`, so the address the
/// box's own bus answers on is named. Called before the scratch dir is set, with the runtime dir
/// the process inherited.
fn keep_the_user_bus(g: &mut EnvGuard, inherited_runtime_dir: Option<&Path>) {
    if std::env::var_os("DBUS_SESSION_BUS_ADDRESS").is_some() {
        return;
    }
    let Some(bus) = inherited_runtime_dir.map(|r| r.join("bus")) else {
        return;
    };
    if bus.exists() {
        g.set(
            "DBUS_SESSION_BUS_ADDRESS",
            format!("unix:path={}", bus.display()),
        );
    }
}

/// `$XDG_DATA_HOME` at a scratch of this binary's own, once per process, and the store doors saying
/// they are under test; answers the scratch. The store, a room's marks and a daemon's socket key
/// are all resolved from it, so a test that forgot it opens the operator's directory.
///
/// `XDG_CONFIG_HOME` is left alone on purpose: a test that reads the user's config means it.
pub fn isolate_data() -> &'static Path {
    static DIR: OnceLock<PathBuf> = OnceLock::new();
    DIR.get_or_init(|| {
        let dir = std::env::temp_dir().join(format!("letibot-testenv-data-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("the scratch XDG data dir");
        let inherited = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from);
        let mut g = EnvGuard::lock();
        keep_the_user_bus(&mut g, inherited.as_deref());
        g.set("XDG_DATA_HOME", &dir);
        g.set("XDG_RUNTIME_DIR", runtime_scratch());
        // A child spawned from here is under test too, and a release test build needs the word the
        // debug profile answers by itself.
        g.set(letibot_paths::REFUSE_DEFAULT_STORE, "1");
        g.saved.clear();
        dir
    })
}

/// A test's own directory under the temp dir, removed when the guard drops - on a panic too, since
/// unwinding runs it. Read-only entries a fixture left (a Go module cache, a `chmod 0444` probe) are
/// made writable first, or `remove_dir_all` stops at them and the tree stays.
pub struct TempDir(PathBuf);

impl TempDir {
    /// `<temp>/<prefix>-<pid>-<n>`, made empty. The counter keeps two guards of one process apart,
    /// and a pid reused by a later run finds its old name cleared.
    pub fn new(prefix: &str) -> TempDir {
        static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        TempDir::at(std::env::temp_dir().join(format!("{prefix}-{}-{n}", std::process::id())))
    }

    /// A guard over `path`, which is cleared and made: for a fixture whose name is already decided.
    pub fn at(path: impl Into<PathBuf>) -> TempDir {
        let path = path.into();
        remove_tree(&path);
        std::fs::create_dir_all(&path)
            .unwrap_or_else(|e| panic!("the test directory {}: {e}", path.display()));
        TempDir(path)
    }

    pub fn path(&self) -> &Path {
        &self.0
    }
}

impl std::ops::Deref for TempDir {
    type Target = Path;
    fn deref(&self) -> &Path {
        &self.0
    }
}

impl AsRef<Path> for TempDir {
    fn as_ref(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        remove_tree(&self.0);
    }
}

/// `remove_dir_all`, after giving the owner write permission on every directory it walks, which is
/// what removing a read-only entry needs. Errors are dropped: a cleanup must not fail a test.
pub fn remove_tree(path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    if std::fs::remove_dir_all(path).is_ok() || !path.exists() {
        return;
    }
    fn writable(dir: &Path) {
        let Ok(meta) = std::fs::symlink_metadata(dir) else {
            return;
        };
        if !meta.is_dir() {
            return;
        }
        let mut perms = meta.permissions();
        perms.set_mode(perms.mode() | 0o700);
        let _ = std::fs::set_permissions(dir, perms);
        for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
            writable(&entry.path());
        }
    }
    writable(path);
    let _ = std::fs::remove_dir_all(path);
}
